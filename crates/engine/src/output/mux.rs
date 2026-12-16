use std::{
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use ffmpeg_next::{Packet, Rational, Rescale, ffi, format, rescale};

use crate::{
    HlsHealth, OwnedEncodedFrame, PacketSink,
    clock::{PlayoutClock, SharedPlayoutClock},
    utils::ffmpeg::reference_packet,
    utils::pipeline_queue::PipelineActivity,
};

use super::hls_native::NativeHls;

// Bound compressed packet storage without confusing encoder latency with backlog.
const MAX_PACKETS: usize = 512;
const MAX_BYTES: usize = 32 * 1024 * 1024;
const IDLE_DRAIN: Duration = Duration::from_millis(20);

const NETWORK_SHUTDOWN_GRACE: Duration = Duration::from_secs(10);

#[derive(Default)]
pub(super) struct NetworkShutdown {
    abort: AtomicBool,
    deadline: OnceLock<Instant>,
    opened: AtomicBool,
    cancel_open: Option<Box<dyn Fn() -> bool + Send + Sync>>,
}

impl NetworkShutdown {
    pub(super) fn during_open(cancel_open: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self {
            cancel_open: Some(Box::new(cancel_open)),
            ..Self::default()
        }
    }

    pub(super) fn mark_opening(&self) {
        self.opened.store(false, Ordering::Release);
    }

    pub(super) fn mark_opened(&self) {
        self.opened.store(true, Ordering::Release);
    }

    pub(super) fn cancel(&self) {
        self.abort.store(true, Ordering::Release);
    }

    pub(super) fn begin_draining(&self) {
        self.deadline
            .get_or_init(|| Instant::now() + NETWORK_SHUTDOWN_GRACE);
    }

    pub(super) fn callback(&self) -> ffi::AVIOInterruptCB {
        ffi::AVIOInterruptCB {
            callback: Some(interrupt_network_shutdown),
            opaque: std::ptr::from_ref(self).cast_mut().cast(),
        }
    }

    pub(super) fn interrupted(&self) -> bool {
        self.abort.load(Ordering::Acquire)
            || (!self.opened.load(Ordering::Acquire)
                && self.cancel_open.as_ref().is_some_and(|cancel| cancel()))
            || self
                .deadline
                .get()
                .is_some_and(|deadline| Instant::now() >= *deadline)
    }
}

unsafe extern "C" fn interrupt_network_shutdown(opaque: *mut std::ffi::c_void) -> std::ffi::c_int {
    // SAFETY: the encoded output retains the state until AVIO has closed.
    i32::from(unsafe { &*opaque.cast::<NetworkShutdown>() }.interrupted())
}

enum PacketWriter {
    Container(format::context::Output, Option<Box<super::hls::StagedHls>>),
    Native(Box<dyn PacketSink>),
    Hls(Box<NativeHls>),
}

impl PacketWriter {
    fn has_delivered(&self) -> bool {
        match self {
            Self::Hls(output) => output.has_delivered(),
            _ => true,
        }
    }

    fn write(&mut self, packet: Packet) -> Result<()> {
        match self {
            Self::Hls(output) => output.write(&packet),
            Self::Container(output, staged) => {
                packet.write_interleaved(output)?;
                if let Some(staged) = staged {
                    staged.publish(false)?;
                }
                Ok(())
            }
            Self::Native(sink) => sink.write_owned(OwnedEncodedFrame::from_packet(packet)?),
        }
    }

    fn finish(&mut self) -> Result<()> {
        match self {
            Self::Hls(output) => output.finish(),
            Self::Container(output, staged) => {
                output.write_trailer()?;
                if let Some(staged) = staged {
                    staged.publish(true)?;
                }
                Ok(())
            }
            Self::Native(sink) => sink.finish(),
        }
    }
}

struct PendingPacket {
    packet: Packet,
    timestamp_us: i64,
    rate: f64,
    enqueued: Option<Instant>,
}

struct Queue {
    packets: Vec<PendingPacket>,
    bytes: usize,
    last_input: Instant,
    finished: bool,
    finish_deadline: Option<Instant>,
    aborted: bool,
    error: Option<String>,
    delivered: bool,
    #[cfg(test)]
    emitted: Vec<(usize, i64, Instant)>,
    #[cfg(test)]
    first_write_delay: Duration,
}

struct Shared {
    pace_packets: bool,
    queue: Mutex<Queue>,
    changed: Condvar,
    activity: OnceLock<Arc<PipelineActivity>>,
}

/// Owns the single destination's mux context. Encoding hands immutable packet
/// references to a bounded queue; only this worker owns output pacing and I/O.
/// HLS drains available packets without per-packet waits; its clock still bounds
/// file reading. Recording retains its direct, unpaced sink.
pub(super) struct MuxOutput {
    direct: Option<format::context::Output>,
    staged_hls: Option<Box<super::hls::StagedHls>>,
    native_hls: Option<Box<NativeHls>>,
    direct_delivered: bool,
    time_bases: Vec<Rational>,
    #[cfg(test)]
    pub(super) stream_bitrates: Vec<i64>,
    shared: Option<Arc<Shared>>,
    worker: Option<JoinHandle<Result<()>>>,
    rate: f64,
    health: Option<HlsHealth>,
    clock: SharedPlayoutClock,
    pub(super) network_shutdown: Option<Arc<NetworkShutdown>>,
}

impl MuxOutput {
    pub(super) fn new(
        output: format::context::Output,
        threaded: bool,
        health: Option<HlsHealth>,
        channel: Option<i32>,
    ) -> Result<Self> {
        Self::new_with_staging(output, threaded, health, channel, None)
    }

    pub(super) fn new_with_staging(
        output: format::context::Output,
        threaded: bool,
        health: Option<HlsHealth>,
        channel: Option<i32>,
        staged_hls: Option<super::hls::StagedHls>,
    ) -> Result<Self> {
        let time_bases = output.streams().map(|stream| stream.time_base()).collect();
        #[cfg(test)]
        let stream_bitrates = output
            .streams()
            .map(|stream| stream.parameters().bit_rate())
            .collect();
        let mut mux = Self {
            direct: Some(output),
            staged_hls: staged_hls.map(Box::new),
            native_hls: None,
            direct_delivered: false,
            time_bases,
            #[cfg(test)]
            stream_bitrates,
            shared: None,
            worker: None,
            rate: 1.0,
            health,
            clock: Arc::new(Mutex::new(PlayoutClock::new())),
            network_shutdown: None,
        };

        if threaded {
            let pace_packets = mux
                .direct
                .as_ref()
                .context("mux context missing")?
                .format()
                .name()
                != "hls";
            let output = mux.direct.take().context("mux context missing")?;
            let active_streams = output
                .streams()
                .filter(|stream| {
                    matches!(
                        stream.parameters().medium(),
                        ffmpeg_next::media::Type::Video | ffmpeg_next::media::Type::Audio
                    )
                })
                .map(|stream| stream.index())
                .collect();
            let staged = mux.staged_hls.take();
            mux.start(
                PacketWriter::Container(output, staged),
                active_streams,
                pace_packets,
                channel,
            )?;
        }

        Ok(mux)
    }

    pub(super) fn packets(
        sink: Box<dyn PacketSink>,
        streams: usize,
        channel: Option<i32>,
    ) -> Result<Self> {
        let mut mux = Self {
            direct: None,
            staged_hls: None,
            native_hls: None,
            direct_delivered: false,
            time_bases: vec![rescale::TIME_BASE; streams],
            #[cfg(test)]
            stream_bitrates: vec![0; streams],
            shared: None,
            worker: None,
            rate: 1.0,
            health: None,
            clock: Arc::new(Mutex::new(PlayoutClock::new())),
            network_shutdown: None,
        };
        mux.start(
            PacketWriter::Native(sink),
            (0..streams).collect(),
            true,
            channel,
        )?;

        Ok(mux)
    }

    pub(super) fn native_hls(
        template: format::context::Output,
        packager: NativeHls,
        threaded: bool,
        health: Option<HlsHealth>,
        channel: Option<i32>,
    ) -> Result<Self> {
        let active_streams = template
            .streams()
            .filter(|stream| stream.parameters().medium() != ffmpeg_next::media::Type::Subtitle)
            .map(|stream| stream.index())
            .collect();
        let mut mux = Self::new(template, false, health, channel)?;

        mux.direct = None;

        if threaded {
            mux.start(
                PacketWriter::Hls(Box::new(packager)),
                active_streams,
                false,
                channel,
            )?;
        } else {
            mux.native_hls = Some(Box::new(packager));
        }

        Ok(mux)
    }

    fn start(
        &mut self,
        output: PacketWriter,
        active_streams: Vec<usize>,
        pace_packets: bool,
        channel: Option<i32>,
    ) -> Result<()> {
        let shared = Arc::new(Shared {
            activity: OnceLock::new(),
            // The program/input clock already limits production. HLS files
            // may catch up immediately; network destinations stay paced.
            pace_packets,
            queue: Mutex::new(Queue {
                packets: Vec::new(),
                bytes: 0,
                last_input: Instant::now(),
                finished: false,
                finish_deadline: None,
                aborted: false,
                error: None,
                delivered: false,
                #[cfg(test)]
                emitted: Vec::new(),
                #[cfg(test)]
                first_write_delay: Duration::ZERO,
            }),
            changed: Condvar::new(),
        });
        let worker_shared = shared.clone();
        let health = self.health.clone();
        let clock = self.clock.clone();
        let stream_count = self.time_bases.len();
        self.worker = Some(
            thread::Builder::new()
                .name("playout-mux".into())
                .spawn(move || {
                    let result = run(
                        output,
                        &worker_shared,
                        health,
                        channel,
                        clock,
                        active_streams,
                        stream_count,
                    );
                    let mut queue = worker_shared
                        .queue
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    if let Err(error) = &result {
                        queue.error = Some(format!("{error:#}"));
                    }
                    queue.finished = true;
                    worker_shared.changed.notify_all();
                    if let Some(activity) = worker_shared.activity.get() {
                        activity.notify();
                    }

                    result
                })
                .context("starting playout mux worker")?,
        );
        self.shared = Some(shared);

        Ok(())
    }

    pub(super) fn clock(&self) -> Option<SharedPlayoutClock> {
        self.shared.as_ref().map(|_| self.clock.clone())
    }

    pub(super) fn observe_delivery(&self, activity: Arc<PipelineActivity>) {
        if let Some(shared) = &self.shared {
            let _ = shared.activity.set(activity);
        }
    }

    pub(super) fn time_base(&self, index: usize) -> Result<Rational> {
        self.time_bases
            .get(index)
            .copied()
            .context("output stream missing")
    }

    pub(super) fn set_rate(&mut self, rate: f64) {
        self.rate = rate;

        if self.shared.is_some() {
            let mut clock = self.clock.lock().unwrap_or_else(PoisonError::into_inner);

            if clock.media_time_us().is_none() {
                clock.set_rate(rate);
            }
        }
    }

    pub(super) fn write(&mut self, packet: &mut Packet) -> Result<()> {
        let Some(shared) = &self.shared else {
            if let Some(packager) = &mut self.native_hls {
                packager.write(packet)?;
                self.direct_delivered = packager.has_delivered();
            } else {
                packet.write_interleaved(self.direct.as_mut().context("mux context missing")?)?;
                if let Some(staged) = &mut self.staged_hls {
                    staged.publish(false)?;
                }
                self.direct_delivered = true;
            }
            if let Some(health) = &self.health {
                health.mark_muxed();
            }

            return Ok(());
        };
        let time_base = self.time_base(packet.stream())?;
        let timestamp_us = packet
            .dts()
            .or_else(|| packet.pts())
            .unwrap_or(0)
            .rescale(time_base, rescale::TIME_BASE);
        let bytes = packet.size();
        if bytes > MAX_BYTES {
            return Err(anyhow!("encoded packet exceeds output queue byte limit"));
        }

        let mut queue = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);

        loop {
            if let Some(error) = &queue.error {
                return Err(anyhow!("output mux worker failed: {error}"));
            }
            if queue.finished || queue.aborted {
                return Err(anyhow!("output mux worker stopped"));
            }
            // Encoder lookahead can span seconds even for a handful of packets.
            // Keep hard memory/count budgets instead of bounding media skew.
            let full = queue.packets.len() >= MAX_PACKETS
                || (!queue.packets.is_empty() && queue.bytes.saturating_add(bytes) > MAX_BYTES);
            if !full {
                break;
            }
            queue = shared
                .changed
                .wait(queue)
                .unwrap_or_else(PoisonError::into_inner);
        }
        queue.packets.push(PendingPacket {
            packet: reference_packet(packet)?,
            timestamp_us,
            rate: self.rate,
            enqueued: (shared.pace_packets && log::log_enabled!(log::Level::Trace))
                .then(Instant::now),
        });
        queue.bytes += bytes;
        queue.last_input = Instant::now();
        shared.changed.notify_all();

        Ok(())
    }

    pub(super) fn delivery_state(&self) -> (bool, Option<String>) {
        let Some(shared) = &self.shared else {
            return (self.direct_delivered, None);
        };
        let queue = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);

        (queue.delivered, queue.error.clone())
    }

    pub(super) fn finish(&mut self) -> Result<()> {
        let deadline = self.network_shutdown.as_ref().map(|shutdown| {
            *shutdown
                .deadline
                .get_or_init(|| Instant::now() + NETWORK_SHUTDOWN_GRACE)
        });

        if let Some(shared) = &self.shared {
            let mut queue = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);

            queue.finished = true;
            queue.finish_deadline = deadline;
            shared.changed.notify_all();
        }

        if let Some(worker) = self.worker.take() {
            worker
                .join()
                .map_err(|_| anyhow!("output mux worker panicked"))??;
        }
        if let Some(output) = &mut self.direct {
            output.write_trailer()?;
            if let Some(staged) = &mut self.staged_hls {
                staged.publish(true)?;
            }
        }

        if let Some(packager) = &mut self.native_hls {
            packager.finish()?;
        }

        Ok(())
    }
}

impl Drop for MuxOutput {
    fn drop(&mut self) {
        if let Some(shutdown) = &self.network_shutdown {
            shutdown.abort.store(true, Ordering::Release);
        }

        if let Some(shared) = &self.shared {
            shared
                .queue
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .aborted = true;
            shared.changed.notify_all();
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn run(
    mut output: PacketWriter,
    shared: &Shared,
    health: Option<HlsHealth>,
    channel: Option<i32>,
    clock: SharedPlayoutClock,
    active_streams: Vec<usize>,
    stream_count: usize,
) -> Result<()> {
    // HLS write timing is no longer collected. Retain the optional diagnostics
    // for paced network destinations without adding measurements to HLS.
    let mut timing = (shared.pace_packets && log::log_enabled!(log::Level::Trace))
        .then(|| MuxTiming::new(stream_count, channel));

    loop {
        let pending = {
            let mut queue = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
            loop {
                if queue.aborted {
                    return Ok(());
                }
                if queue
                    .finish_deadline
                    .is_some_and(|deadline| Instant::now() >= deadline)
                {
                    anyhow::bail!("timed out finishing network mux output");
                }

                if let Some((index, first)) = queue
                    .packets
                    .iter()
                    .enumerate()
                    .min_by_key(|(_, p)| p.timestamp_us)
                {
                    // Every active track has supplied a packet at or after
                    // this DTS. No fixed media-duration hold is needed: the
                    // input governor already provides bounded read-ahead.
                    let ready = active_streams.iter().all(|stream| {
                        queue.packets.iter().any(|pending| {
                            pending.packet.stream() == *stream
                                && pending.timestamp_us >= first.timestamp_us
                        })
                    });
                    if queue.finished
                        || ready
                        || queue.last_input.elapsed() >= IDLE_DRAIN
                        || queue.packets.len() >= MAX_PACKETS
                        || queue.bytes >= MAX_BYTES
                    {
                        // Leave the selected packet charged to the queue while
                        // pacing. Producers cannot fill its reserved capacity,
                        // and each wakeup reconsiders newly arrived earlier DTS.
                        // Sparse subtitle timestamps do not advance the clock.
                        let delay = if active_streams.contains(&first.packet.stream()) {
                            let mut clock = clock.lock().unwrap_or_else(PoisonError::into_inner);
                            clock.set_rate(first.rate);
                            clock.delay_until(Some(first.timestamp_us), rescale::TIME_BASE)
                        } else {
                            Duration::ZERO
                        };
                        if shared.pace_packets && !delay.is_zero() {
                            let delay = queue.finish_deadline.map_or(delay, |deadline| {
                                delay.min(deadline.saturating_duration_since(Instant::now()))
                            });

                            let (next, _) = shared
                                .changed
                                .wait_timeout(queue, delay)
                                .unwrap_or_else(PoisonError::into_inner);
                            queue = next;
                            continue;
                        }
                        let pending = queue.packets.remove(index);
                        queue.bytes -= pending.packet.size();
                        shared.changed.notify_all();
                        break pending;
                    }
                } else if queue.finished {
                    drop(queue);
                    output.finish()?;

                    return Ok(());
                }
                let (next, _) = shared
                    .changed
                    .wait_timeout(queue, IDLE_DRAIN)
                    .unwrap_or_else(PoisonError::into_inner);
                queue = next;
            }
        };
        let packet = pending.packet;
        let stream_index = packet.stream();
        #[cfg(test)]
        {
            let delay = std::mem::take(&mut shared.queue.lock().unwrap().first_write_delay);
            thread::sleep(delay);
        }
        let started = timing.as_ref().map(|_| Instant::now());
        output
            .write(packet)
            .context("muxing queued output packet")?;
        if let (Some(timing), Some(started)) = (&mut timing, started) {
            timing.record(
                stream_index,
                pending.timestamp_us,
                pending.enqueued.unwrap_or(started),
                started,
            );
        }
        #[cfg(test)]
        shared
            .queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .emitted
            .push((stream_index, pending.timestamp_us, Instant::now()));
        let mut queue = shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if !queue.delivered && output.has_delivered() {
            queue.delivered = true;
            if let Some(activity) = shared.activity.get() {
                activity.notify();
            }
        }
        drop(queue);
        if let Some(health) = &health {
            health.mark_muxed();
        }
    }
}

struct MuxTiming {
    channel: i32,
    tracks: Vec<MuxTrack>,
    reported: Instant,
}

#[derive(Default)]
struct MuxTrack {
    anchor: Option<(Instant, i64)>,
    last: Option<Instant>,
    packets: usize,
    gap_max: Duration,
    residence_max: Duration,
    mux_max: Duration,
    drift_ms: f64,
}

impl MuxTiming {
    fn new(streams: usize, channel: Option<i32>) -> Self {
        Self {
            channel: channel.unwrap_or_default(),
            tracks: (0..streams).map(|_| MuxTrack::default()).collect(),
            reported: Instant::now(),
        }
    }

    fn record(&mut self, stream: usize, pts_us: i64, enqueued: Instant, started: Instant) {
        if !log::log_enabled!(log::Level::Trace) {
            return;
        }
        let now = Instant::now();
        let track = &mut self.tracks[stream];
        let (wall, media) = *track.anchor.get_or_insert((now, pts_us));
        track.drift_ms =
            now.duration_since(wall).as_secs_f64() * 1000.0 - (pts_us - media) as f64 / 1000.0;
        if let Some(last) = track.last {
            track.gap_max = track.gap_max.max(now.duration_since(last));
        }
        track.last = Some(now);
        track.packets += 1;
        track.residence_max = track.residence_max.max(started.duration_since(enqueued));
        track.mux_max = track.mux_max.max(now.duration_since(started));
        if self.reported.elapsed() < Duration::from_secs(5) {
            return;
        }
        for (index, track) in self.tracks.iter_mut().enumerate() {
            log::trace!(channel = self.channel;
                "[Output Timing] stage=mux track={index} packets={} gap_max_ms={:.3} drift_ms={:.3} residence_max_ms={:.3} mux_call_max_ms={:.3}",
                track.packets,
                track.gap_max.as_secs_f64() * 1000.0,
                track.drift_ms,
                track.residence_max.as_secs_f64() * 1000.0,
                track.mux_max.as_secs_f64() * 1000.0
            );
            track.packets = 0;
            track.gap_max = Duration::ZERO;
            track.residence_max = Duration::ZERO;
            track.mux_max = Duration::ZERO;
        }
        self.reported = now;
    }
}

#[cfg(test)]
mod tests {
    use ffmpeg_next::codec;

    use bytes::Bytes;

    use crate::{EncodedFrame, utils::ffmpeg::unopened_output};

    use super::*;

    #[test]
    fn network_shutdown_interrupts_a_stalled_tcp_write() {
        use std::{collections::BTreeMap, net::TcpListener, sync::mpsc};

        use crate::utils::helper::open_network_output_with_callback;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("tcp://{}", listener.local_addr().unwrap());
        let shutdown = Arc::new(NetworkShutdown::default());
        let writer_shutdown = shutdown.clone();
        let (writing, started) = mpsc::channel();

        let writer = thread::spawn(move || {
            // SAFETY: the state stays alive until the context closes.
            let mut output = unsafe {
                open_network_output_with_callback(
                    &url,
                    Some("mpegts"),
                    &BTreeMap::new(),
                    writer_shutdown.callback(),
                )
            }
            .unwrap();
            let data = vec![0_u8; 64 * 1024];

            writing.send(()).unwrap();

            // SAFETY: this thread exclusively owns the open AVIO context.
            unsafe {
                let io = (*output.as_mut_ptr()).pb;

                for _ in 0..512 {
                    ffi::avio_write(io, data.as_ptr(), data.len() as i32);
                    ffi::avio_flush(io);

                    if (*io).error < 0 {
                        return (*io).error;
                    }
                }
            }

            0
        });
        started.recv_timeout(Duration::from_secs(2)).unwrap();
        let (peer, _) = listener.accept().unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(!writer.is_finished());

        let started = Instant::now();

        shutdown.abort.store(true, Ordering::Release);
        let error = writer.join().unwrap();

        assert_eq!(error, ffi::AVERROR_EXIT);
        assert!(started.elapsed() < Duration::from_secs(3));
        drop(peer);
    }

    #[test]
    fn native_sink_can_keep_the_original_payload_after_mux_shutdown() {
        struct Sink(Arc<Mutex<Option<Bytes>>>);

        impl PacketSink for Sink {
            fn write(&mut self, _: EncodedFrame<'_>) -> Result<()> {
                anyhow::bail!("expected owned delivery");
            }

            fn write_owned(&mut self, frame: OwnedEncodedFrame) -> Result<()> {
                *self.0.lock().unwrap() = Some(frame.into_data());

                Ok(())
            }

            fn finish(&mut self) -> Result<()> {
                Ok(())
            }
        }

        let received = Arc::new(Mutex::new(None));
        let mut mux = MuxOutput::packets(Box::new(Sink(received.clone())), 1, None).unwrap();
        let mut packet = Packet::copy(&[1, 2, 3, 4]);
        let address = packet.data().unwrap().as_ptr();

        packet.set_pts(Some(0));
        packet.set_dts(Some(0));
        mux.write(&mut packet).unwrap();
        drop(packet);
        mux.finish().unwrap();

        let data = received.lock().unwrap().take().unwrap();

        assert_eq!(data.as_ptr(), address);
        assert_eq!(data.as_ref(), &[1, 2, 3, 4]);
    }

    #[test]
    fn native_packets_retain_dts_order_pacing_and_drain_without_a_container() {
        struct Sink(
            Arc<Mutex<Vec<(usize, i64)>>>,
            Arc<std::sync::atomic::AtomicBool>,
        );
        impl PacketSink for Sink {
            fn write(&mut self, frame: EncodedFrame<'_>) -> Result<()> {
                assert_eq!(frame.data, &[0; 16]);
                self.0.lock().unwrap().push((frame.stream, frame.dts_us));
                Ok(())
            }
            fn finish(&mut self) -> Result<()> {
                self.1.store(true, std::sync::atomic::Ordering::Release);
                Ok(())
            }
        }
        let received = Arc::new(Mutex::new(Vec::new()));
        let finished = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let mut mux =
            MuxOutput::packets(Box::new(Sink(received.clone(), finished.clone())), 2, None)
                .unwrap();
        let start = Instant::now();
        for timestamp in [0, 40_000, 80_000, 120_000] {
            send(&mut mux, 0, timestamp);
        }
        for timestamp in [0, 20_000, 60_000, 100_000] {
            send(&mut mux, 1, timestamp);
        }
        mux.finish().unwrap();
        let received = received.lock().unwrap();
        assert_eq!(received.len(), 8);
        assert!(received.windows(2).all(|pair| pair[0].1 <= pair[1].1));
        assert!(start.elapsed() >= Duration::from_millis(100));
        assert!(finished.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(mux.delivery_state(), (true, None));
    }

    fn sink() -> MuxOutput {
        sink_with_subtitles(false)
    }

    fn sink_with_subtitles(subtitles: bool) -> MuxOutput {
        ffmpeg_next::init().unwrap();
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_filler/filler_0.mp4");
        let input = format::input(&fixture).unwrap();
        let mut output =
            format::output_as(if cfg!(windows) { "NUL" } else { "/dev/null" }, "null").unwrap();
        for source in input.streams() {
            let mut stream = output.add_stream(codec::Id::None).unwrap();
            stream.set_parameters(source.parameters());
            stream.set_time_base(Rational(1, 1_000_000));
        }
        if subtitles {
            let mut stream = output.add_stream(codec::Id::WEBVTT).unwrap();
            let mut parameters = codec::Parameters::new();
            parameters.set_medium(ffmpeg_next::media::Type::Subtitle);
            parameters.set_id(codec::Id::WEBVTT);
            stream.set_parameters(parameters);
            stream.set_time_base(Rational(1, 1_000_000));
        }

        output.write_header().unwrap();

        MuxOutput::new(output, true, None, None).unwrap()
    }

    fn send(mux: &mut MuxOutput, stream: usize, timestamp_us: i64) {
        let mut packet = Packet::copy(&[0; 16]);
        packet.set_stream(stream);
        let timestamp = timestamp_us.rescale(rescale::TIME_BASE, mux.time_base(stream).unwrap());
        packet.set_pts(Some(timestamp));
        packet.set_dts(Some(timestamp));
        mux.write(&mut packet).unwrap();
    }

    #[test]
    fn a_subtitle_before_the_first_video_does_not_anchor_the_media_clock() {
        let mut mux = sink_with_subtitles(true);
        let shared = mux.shared.clone().unwrap();
        send(&mut mux, 2, -5_000_000);
        let deadline = Instant::now() + Duration::from_secs(1);

        while shared.queue.lock().unwrap().emitted.is_empty() {
            assert!(Instant::now() < deadline, "subtitle was not released");
            thread::sleep(Duration::from_millis(5));
        }

        assert!(mux.clock.lock().unwrap().media_time_us().is_none());
        let started = Instant::now();
        send(&mut mux, 0, 10_000_000);
        send(&mut mux, 1, 10_000_000);
        mux.finish().unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn hls_drains_available_packets_without_waiting_for_media_deadlines() {
        ffmpeg_next::init().unwrap();
        let directory = std::env::temp_dir().join(format!(
            "hls-catchup-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let fixture = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_filler/filler_0.mp4");
        let mut input = format::input(&fixture).unwrap();
        let playlist = directory.join("index.m3u8");
        let mut output = unopened_output(playlist.to_str().unwrap(), c"hls").unwrap();
        for source in input.streams() {
            let mut stream = output.add_stream(codec::Id::None).unwrap();
            stream.set_parameters(source.parameters());
            stream.set_time_base(source.time_base());
        }
        output.write_header().unwrap();
        let mut packets = [None, None];
        for (stream, packet) in input.packets() {
            if stream.index() < 2 && packets[stream.index()].is_none() {
                packets[stream.index()] = Some(packet);
            }
            if packets.iter().all(Option::is_some) {
                break;
            }
        }
        let mut mux = MuxOutput::new(output, true, None, None).unwrap();
        assert!(!mux.shared.as_ref().unwrap().pace_packets);
        mux.shared
            .as_ref()
            .unwrap()
            .queue
            .lock()
            .unwrap()
            .first_write_delay = Duration::from_millis(300);
        let clock = mux.clock().unwrap();
        let started = Instant::now();
        // Simulate a backlog that already exists after a slow write. The HLS
        // worker must drain it rather than enforce another realtime schedule.
        for timestamp_us in [0, 10_000_000] {
            for (index, source) in packets.iter().enumerate() {
                let mut packet = reference_packet(source.as_ref().unwrap()).unwrap();
                packet.set_stream(index);
                let timestamp =
                    timestamp_us.rescale(rescale::TIME_BASE, mux.time_base(index).unwrap());
                packet.set_pts(Some(timestamp));
                packet.set_dts(Some(timestamp));
                mux.write(&mut packet).unwrap();
            }
        }
        mux.finish().unwrap();
        assert!(started.elapsed() >= Duration::from_millis(300));
        assert!(started.elapsed() < Duration::from_secs(2));
        assert!(
            clock.lock().unwrap().media_time_us().is_some(),
            "input read governor still needs a continuous realtime clock"
        );
        assert!(directory.join("index.m3u8").exists());
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn half_second_av_chunks_are_emitted_evenly_in_dts_order() {
        let mut mux = sink();
        let shared = mux.shared.clone().unwrap();
        let start = Instant::now();
        for chunk in 0..10 {
            // Reproduce MP4 demux order: twelve video frames followed by audio.
            for frame in 0..12 {
                send(&mut mux, 0, chunk * 480_000 + frame * 40_000);
            }
            for frame in 0..24 {
                send(&mut mux, 1, chunk * 480_000 + frame * 20_000);
            }
        }
        mux.finish().unwrap();
        let queue = shared.queue.lock().unwrap();
        assert_eq!(queue.emitted.len(), 360);
        assert!(queue.emitted.windows(2).all(|pair| pair[0].1 <= pair[1].1));
        for stream in 0..2 {
            let times: Vec<_> = queue
                .emitted
                .iter()
                .filter(|event| event.0 == stream)
                .collect();
            let max_gap = times
                .windows(2)
                .map(|p| p[1].2.duration_since(p[0].2))
                .max()
                .unwrap();
            assert!(
                max_gap < Duration::from_millis(120),
                "stream {stream}: {max_gap:?}"
            );
        }
        assert!(start.elapsed() >= Duration::from_millis(4_700));
        assert!(start.elapsed() < Duration::from_millis(5_500));
    }

    #[test]
    fn repeated_short_clips_do_not_accumulate_opening_delays() {
        let mut config = crate::OutputConfig::new(160, 90, 25, 48_000);
        config.stream_type = crate::StreamType::Custom;
        config.stream_format = "null".into();
        let mut playout = crate::Playout::open_stream(
            if cfg!(windows) { "NUL" } else { "/dev/null" },
            config,
            1.0,
        )
        .unwrap();
        let start = Instant::now();
        for _ in 0..30 {
            playout
                .play_with_timing_and_logo_fade(
                    concat!(
                        env!("CARGO_MANIFEST_DIR"),
                        "/../../tests_assets/storage/media_filler/filler_0.mp4"
                    ),
                    None,
                    Some(0.2),
                    Default::default(),
                )
                .unwrap();
            // Opening/probing the next source must fit into the read-ahead
            // reserve rather than resetting the output clock on every clip.
            thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(playout.timeline.video_pts(), 150);
        playout.finish().unwrap();
        let elapsed = start.elapsed();
        assert!(elapsed >= Duration::from_millis(5_900), "{elapsed:?}");
        assert!(elapsed < Duration::from_millis(6_500), "{elapsed:?}");
    }

    #[test]
    fn finishing_short_input_drains_all_packets() {
        let mut mux = sink();
        let shared = mux.shared.clone().unwrap();
        send(&mut mux, 0, 0);
        send(&mut mux, 1, 0);
        send(&mut mux, 0, 40_000);
        mux.finish().unwrap();
        assert_eq!(shared.queue.lock().unwrap().emitted.len(), 3);
    }

    #[test]
    fn paced_packets_remain_within_count_and_byte_budgets() {
        for (packets, size) in [(MAX_PACKETS, 16), (2, MAX_BYTES / 2)] {
            let mut mux = sink();
            let shared = mux.shared.clone().unwrap();
            send(&mut mux, 0, 0);
            let deadline = Instant::now() + Duration::from_secs(2);
            while shared.queue.lock().unwrap().emitted.is_empty() {
                assert!(Instant::now() < deadline);
                thread::sleep(Duration::from_millis(2));
            }
            let make_packet = move || {
                let mut packet = Packet::new(size);
                packet.set_stream(0);
                packet.set_pts(Some(60_000_000));
                packet.set_dts(Some(60_000_000));
                packet
            };
            for _ in 0..packets {
                mux.write(&mut make_packet()).unwrap();
            }
            // Give the worker time to enter its future-deadline wait. The
            // selected packet must still count against the producer's budget.
            thread::sleep(Duration::from_millis(40));
            {
                let queue = shared.queue.lock().unwrap();
                assert_eq!(queue.packets.len(), packets);
                assert_eq!(queue.bytes, packets * size);
            }
            let (finished, result) = std::sync::mpsc::channel();
            let producer = thread::spawn(move || {
                let result = mux.write(&mut make_packet());
                finished.send(result.is_err()).unwrap();
            });
            assert!(result.recv_timeout(Duration::from_millis(40)).is_err());
            shared.queue.lock().unwrap().aborted = true;
            shared.changed.notify_all();
            assert!(result.recv_timeout(Duration::from_secs(2)).unwrap());
            producer.join().unwrap();
        }
    }

    #[test]
    fn earlier_video_preempts_a_future_audio_pacing_wait() {
        let mut mux = sink();
        let shared = mux.shared.clone().unwrap();
        send(&mut mux, 0, 0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while shared.queue.lock().unwrap().emitted.is_empty() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
        send(&mut mux, 1, 800_000);
        thread::sleep(Duration::from_millis(60));
        send(&mut mux, 0, 80_000);
        let deadline = Instant::now() + Duration::from_millis(200);
        loop {
            if shared
                .queue
                .lock()
                .unwrap()
                .emitted
                .iter()
                .any(|event| event.0 == 0 && event.1 == 80_000)
            {
                break;
            }
            assert!(
                Instant::now() < deadline,
                "video blocked behind future audio"
            );
            thread::sleep(Duration::from_millis(2));
        }
        drop(mux);
    }

    #[test]
    fn dropping_interrupts_a_far_future_deadline() {
        let mut mux = sink();
        let shared = mux.shared.clone().unwrap();
        send(&mut mux, 0, 0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while shared.queue.lock().unwrap().emitted.is_empty() {
            assert!(Instant::now() < deadline);
            thread::sleep(Duration::from_millis(5));
        }
        send(&mut mux, 0, 60_000_000);
        thread::sleep(Duration::from_millis(50));
        let start = Instant::now();
        drop(mux);
        assert!(start.elapsed() < Duration::from_millis(200));
        assert_eq!(shared.queue.lock().unwrap().emitted.len(), 1);
    }
}
