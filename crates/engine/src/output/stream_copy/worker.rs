use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow, ensure};
use ffmpeg_next::{Packet, rescale};

use crate::{PlaybackControl, utils::ffmpeg::monotonic_mux_dts};

use super::{CopyTracks, Destination, NetworkShutdown, Track, Writer};

const MAX_PENDING_PACKETS: usize = 1024;
const MAX_PENDING_BYTES: usize = 32 * 1024 * 1024;

pub(super) enum Message {
    Packet(Packet),
    Configuration(i64, [Track; 2], CopyTracks),
    LadderConfiguration(i64, Vec<Track>),
    Selection(CopyTracks),
    Boundary(i64),
}

impl Message {
    fn bytes(&self) -> usize {
        match self {
            Self::Packet(packet) => packet.size(),
            Self::Configuration(..)
            | Self::LadderConfiguration(..)
            | Self::Selection(_)
            | Self::Boundary(_) => 0,
        }
    }
}

pub(super) struct CopyWorker {
    sender: Option<SyncSender<Message>>,
    pending: Arc<AtomicUsize>,
    abort: Arc<AtomicBool>,
    network: Arc<NetworkShutdown>,
    worker: Option<JoinHandle<Result<()>>>,
}

impl CopyWorker {
    pub(super) fn start(
        destination: &Destination,
        tracks: [Track; 2],
        selection: CopyTracks,
        control: PlaybackControl,
    ) -> Result<Self> {
        Self::start_with(
            destination,
            Some(selection),
            control,
            move |target, network| target.open(&tracks, network),
        )
    }

    pub(super) fn start_with(
        destination: &Destination,
        selection: Option<CopyTracks>,
        control: PlaybackControl,
        open: impl FnOnce(&Destination, &Arc<NetworkShutdown>) -> Result<Writer> + Send + 'static,
    ) -> Result<Self> {
        let (sender, receiver) = mpsc::sync_channel::<Message>(MAX_PENDING_PACKETS);
        let pending = Arc::new(AtomicUsize::new(0));
        let abort = Arc::new(AtomicBool::new(false));
        let network = Arc::new(NetworkShutdown::during_open(move || {
            control.copy_output_open_interrupted()
        }));
        let target = Destination {
            id: destination.id,
            target: destination.target.clone(),
            config: destination.config.clone(),
            worker: None,
            retired: false,
        };
        let queue_bytes = pending.clone();
        let aborted = abort.clone();
        let cancellation = network.clone();
        let worker = thread::Builder::new().name(format!("copy-output-{}", target.id)).spawn(move || {
            let status = &target.config.output_status;
            let run = || -> Result<()> {
                let mut writer = open(&target, &cancellation)?;
                let mut last_dts = [None; 2];
                let mut running = false;

                cancellation.mark_opened();
                if let Some(selection) = selection {
                    status.set_copy_tracks(target.id, selection);
                }

                while let Ok(message) = receiver.recv() {
                    if aborted.load(Ordering::Acquire) {
                        return Ok(());
                    }

                    queue_bytes.fetch_sub(message.bytes(), Ordering::AcqRel);

                    match message {
                        Message::Packet(mut packet) => {
                            let video = packet.stream() == 0;
                            match &mut writer {
                                Writer::Hls { output, .. } => output.write(&packet)?,
                                Writer::Stream(output) => {
                                    let index = packet.stream();
                                    let time_base = output.stream(index).context("copy output track missing")?.time_base();

                                    packet.rescale_ts(rescale::TIME_BASE, time_base);

                                    let dts = packet.dts().context("copy output packet has no DTS")?;
                                    let adjusted = monotonic_mux_dts(dts, last_dts[index])?;

                                    if adjusted != dts {
                                        packet.set_dts(Some(adjusted));
                                        packet.set_pts(packet.pts().map(|pts| pts.max(adjusted)));
                                    }

                                    packet.write_interleaved(output)?;
                                    last_dts[index] = Some(adjusted);
                                }
                            }

                            let delivered = match &writer {
                                Writer::Hls { output, .. } => output.has_delivered(),
                                Writer::Stream(_) => true,
                            };

                            if video {
                                status.mark_program_frame();
                            }

                            if delivered && !running && !aborted.load(Ordering::Acquire) {
                                status.set(target.id, "running", None);
                                running = true;
                            }
                        }
                        Message::Configuration(boundary, [video, audio], selection) => {
                            let Writer::Hls { output, .. } = &mut writer else {
                                return Err(anyhow!("copy stream cannot change track configuration"));
                            };

                            output.set_copy_parameters(boundary, video.parameters, audio.parameters)?;
                            status.set_copy_tracks(target.id, selection);
                        }
                        Message::LadderConfiguration(boundary, tracks) => {
                            let Writer::Hls { output, .. } = &mut writer else {
                                return Err(anyhow!("copy stream cannot change variant configuration"));
                            };
                            let mut tracks = tracks.into_iter();
                            let parameters = std::iter::from_fn(|| {
                                let video = tracks.next()?;
                                let audio = tracks.next().expect("paired copy ladder tracks");
                                Some([video.parameters, audio.parameters])
                            }).collect();

                            output.set_copy_ladder_parameters(boundary, parameters)?;
                        }
                        Message::Boundary(boundary) => {
                            let Writer::Hls { output, .. } = &mut writer else {
                                return Err(anyhow!("copy stream cannot change playlist boundaries"));
                            };

                            output.cut_copy(boundary)?;
                        }
                        Message::Selection(selection) => {
                            status.set_copy_tracks(target.id, selection);
                        }
                    }
                }

                if !aborted.load(Ordering::Acquire) {
                    match &mut writer {
                        Writer::Hls { output, .. } => output.finish()?,
                        Writer::Stream(output) => output.write_trailer()?,
                    }
                }

                Ok(())
            };
            let result = run();

            if !aborted.load(Ordering::Acquire) {
                match &result {
                    Ok(()) => status.set(target.id, "stopped", None),
                    Err(error) => {
                        status.fail(target.id, error);
                        log::warn!(channel = target.config.channel_id.unwrap_or_default(); "Copy output {}: {error:#}", target.id);
                    }
                }
            }

            result
        })?;

        Ok(Self {
            sender: Some(sender),
            pending,
            abort,
            network,
            worker: Some(worker),
        })
    }

    pub(super) fn send(&self, mut message: Message, wait_for_capacity: bool) -> Result<()> {
        let sender = self.sender.as_ref().context("copy output is closed")?;
        let bytes = message.bytes();
        let deadline = Instant::now() + Duration::from_secs(10);

        loop {
            let reserved = self
                .pending
                .try_update(Ordering::AcqRel, Ordering::Acquire, |current| {
                    current
                        .checked_add(bytes)
                        .filter(|total| *total <= MAX_PENDING_BYTES)
                })
                .is_ok();

            if reserved {
                match sender.try_send(message) {
                    Ok(()) => return Ok(()),
                    Err(TrySendError::Full(returned)) => {
                        self.pending.fetch_sub(bytes, Ordering::AcqRel);
                        message = returned;
                    }
                    Err(TrySendError::Disconnected(_)) => {
                        self.pending.fetch_sub(bytes, Ordering::AcqRel);

                        return Err(anyhow!("copy output worker disconnected"));
                    }
                }
            }

            ensure!(
                wait_for_capacity
                    && bytes <= MAX_PENDING_BYTES
                    && Instant::now() < deadline
                    && self
                        .worker
                        .as_ref()
                        .is_some_and(|worker| !worker.is_finished()),
                "copy output queue exceeded its capacity"
            );

            thread::sleep(Duration::from_millis(1));
        }
    }

    pub(super) fn close(&mut self) {
        self.network.begin_draining();
        self.sender.take();
    }

    pub(super) fn abort(&mut self) {
        self.abort.store(true, Ordering::Release);
        self.network.cancel();
        self.sender.take();
    }

    pub(super) fn join(mut self) -> Result<()> {
        self.worker
            .take()
            .context("copy worker missing")?
            .join()
            .map_err(|_| anyhow!("copy output worker panicked"))?
    }
}

impl Drop for CopyWorker {
    fn drop(&mut self) {
        self.abort();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantized_dts_advances_in_the_muxer_time_base() {
        assert_eq!(monotonic_mux_dts(900, Some(900)).unwrap(), 901);
        assert_eq!(monotonic_mux_dts(920, Some(900)).unwrap(), 920);
    }
}
