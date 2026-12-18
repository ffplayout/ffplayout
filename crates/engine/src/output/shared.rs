//! Destination-free encoding shared by compatible outputs, with isolated mux workers.
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::Instant,
};

use anyhow::{Context, Result, anyhow, ensure};
use ffmpeg_next::{Rescale, codec, frame, rescale};

use crate::{
    AudioOutputMode, EncodingConfig, OutputConfig,
    utils::{
        ffmpeg::reference_packet,
        pipeline_queue::{PipelineControl, PipelineQueue, QueueLimits},
    },
};

use super::{
    diagnostics::EncodingProgress,
    encoded::EncodedOutput,
    encoding::{
        EncodedPacket, EncodingProfile, RenditionParameters,
        video::{VideoGop, hls_gop_seconds},
    },
    parallel::{Message, OutputDestination, OutputStatus, OutputTarget, QueuedAudio},
    recording::{RecordingMuxer, RecordingReopen, RecordingRetry},
};

/// Sources are resolved by the application; each group owns exactly one set of renditions.
pub(super) fn groups(destinations: &[OutputDestination]) -> Result<Vec<Vec<OutputDestination>>> {
    let mut groups = BTreeMap::<i32, Vec<OutputDestination>>::new();
    let mut ids = BTreeSet::new();
    for destination in destinations {
        ensure!(ids.insert(destination.id), "duplicate output ID");
        ensure!(
            !destination.config.encode_destination_audio
                || (destination.config.stream_endpoint.is_some()
                    && destination.config.encoding_source.is_some()),
            "destination audio encoding requires a native output borrowing video"
        );

        if matches!(destination.target, OutputTarget::Device { .. }) {
            ensure!(
                destination.config.encoding_source.is_none(),
                "device outputs require raw program media"
            );
        }
        if destination.config.encoding_source.is_none() {
            if destination.config.audio_output_mode != AudioOutputMode::default() {
                let (_, format) = super::parallel::destination_mux(destination)?;

                ensure!(
                    destination.config.stream_endpoint.is_none()
                        && (matches!(format, super::encoded::EncodedFormat::Stream { ref muxer } if muxer == "mpegts")
                            || (matches!(format, super::encoded::EncodedFormat::Hls { .. })
                                && destination.config.audio_output_mode
                                    == AudioOutputMode::StereoAndSurround51
                                && destination
                                    .config
                                    .muxer_options
                                    .get("ffplayout_packager")
                                    .is_some_and(|value| value == "native"))),
                    "non-stereo audio requires MPEG-TS streaming or native HLS with stereo"
                );
            }
            groups.insert(destination.id, vec![destination.clone()]);
        }
    }
    for destination in destinations {
        if let Some((source, rendition)) = destination.config.encoding_source {
            let group = groups
                .get_mut(&source)
                .context("encoding source must be an owning output")?;
            ensure!(
                destination.config.audio_output_mode == AudioOutputMode::default()
                    && (destination.config.encode_destination_audio
                        || group[0].config.audio_output_mode.layouts().next()
                            == Some(crate::ProgramAudioLayout::Stereo)),
                "borrowed encodings require a stereo primary audio track"
            );
            ensure!(
                !matches!(group[0].target, OutputTarget::Device { .. }),
                "device outputs do not provide encoded packets"
            );
            let count = match &group[0].target {
                OutputTarget::Hls { variants, .. } => variants.len().max(1),
                _ => 1,
            };
            ensure!(
                rendition < count,
                "encoding source rendition is unavailable"
            );
            group.push(destination.clone());
        }
    }

    Ok(groups.into_values().collect())
}

pub(super) enum Delivery {
    Packet(EncodedPacket),
    Audio(Arc<frame::Audio>),
    Control(Message),
    #[cfg(test)]
    CheckConnected(std::sync::mpsc::SyncSender<bool>),
}

impl Delivery {
    pub(super) fn is_media(&self) -> bool {
        matches!(self, Self::Packet(_) | Self::Audio(_))
    }
}

struct Sink {
    id: i32,
    queue: Arc<PipelineQueue<Delivery>>,
    control: Arc<PipelineControl>,
    status: OutputStatus,
    worker: Option<JoinHandle<()>>,
    interrupted: Arc<AtomicBool>,
    revision: String,
    subtitles: bool,
    shared_hls_audio: bool,
    encode_audio: bool,
}

impl Sink {
    fn start(
        mut destination: OutputDestination,
        parameters: Vec<RenditionParameters>,
        previous: Option<JoinHandle<()>>,
    ) -> Result<Self> {
        let control = Arc::new(PipelineControl::default());
        let queue = PipelineQueue::new(
            QueueLimits {
                items: 512,
                bytes: 32 * 1024 * 1024,
                // Encoded timestamps include codec lookahead. A media-span
                // limit mistakes that delay for backlog; count and bytes bound
                // this destination independently of the encoder's latency.
                duration_us: i64::MAX,
            },
            control.clone(),
        );
        let worker_queue = queue.clone();
        let worker_control = control.clone();
        let id = destination.id;
        let status = destination.config.output_status.scoped(id);
        destination.config.output_status = status.clone();
        let revision = destination.config.destination_revision.clone();
        let subtitles = destination.writes_subtitles();
        let config = &destination.config;
        let encode_audio = config.encode_destination_audio;
        let shared_hls_audio = matches!(destination.target, OutputTarget::Hls { .. })
            && config
                .muxer_options
                .get("ffplayout_packager")
                .is_some_and(|value| value == "native")
            && (config.audio_output_mode == AudioOutputMode::StereoAndSurround51
                || config
                    .muxer_options
                    .get("hls_shared_audio")
                    .is_some_and(|value| value == "1"));
        let delivery_lock = status.delivery_lock(id);
        let worker_status = status.clone();
        let channel = destination.config.channel_id.unwrap_or_default();
        let interrupted = Arc::new(AtomicBool::new(false));
        let worker_interrupted = interrupted.clone();
        let worker = thread::Builder::new()
            .name(format!("playout-delivery-{id}"))
            .spawn(move || {
                // Serialize replacements of the same file/network endpoint while
                // other destinations continue to receive shared encoded packets.
                if let Some(previous) = previous {
                    let _ = previous.join();
                }
                let _delivery = delivery_lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                if worker_control.cancelled() {
                    return;
                }
                worker_status.set(id, "starting", None);
                worker_status.reconnectable(id, true);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    super::delivery::deliver(
                        destination,
                        parameters,
                        &worker_queue,
                        &worker_control,
                        &worker_interrupted,
                    )
                }))
                .unwrap_or_else(|_| Err(anyhow!("output delivery worker panicked")));
                worker_status.reconnectable(id, false);
                match result {
                    Ok(()) if !worker_control.cancelled() => {
                        let previous = worker_status.snapshot().remove(&id);
                        if let Some(previous) =
                            previous.filter(|state| matches!(state.phase, "failed" | "retrying"))
                        {
                            worker_status.set(id, "failed", previous.error);
                        } else {
                            worker_status.set(id, "stopped", None);
                        }
                    }
                    Ok(()) => {}
                    Err(error) if !worker_control.cancelled() => {
                        log::warn!(channel = channel; "Output {id} stopped: {error:#}");
                        worker_status.set(id, "failed", Some(format!("{error:#}")));
                        worker_control.fail(error);
                    }
                    Err(_) => {}
                }
            })?;

        Ok(Self {
            id,
            queue,
            control,
            status,
            worker: Some(worker),
            interrupted,
            revision,
            subtitles,
            shared_hls_audio,
            encode_audio,
        })
    }

    fn send(&self, message: Delivery, bytes: usize, timestamp: Option<i64>) {
        if self.control.cancelled() {
            return;
        }
        match self.queue.try_send(message, bytes, timestamp) {
            Ok(None) => {}
            result => {
                // A blocked muxer must resume from a fresh keyframe, never a damaged GOP.
                self.interrupted.store(true, Ordering::Release);
                self.queue.discard_where(Delivery::is_media);
                if let Ok(Some(message @ Delivery::Control(_))) = result {
                    let _ = self.queue.try_send(message, bytes, timestamp);
                }
            }
        }
    }

    fn stop(mut self) -> Option<JoinHandle<()>> {
        self.status.set(self.id, "stopped", None);
        self.control.cancel();
        self.queue.close();

        self.worker.take()
    }

    fn finish(&mut self) {
        self.queue.close();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for Sink {
    fn drop(&mut self) {
        self.control.cancel();
        self.status.reconnectable(self.id, false);
        self.finish();
    }
}

#[derive(Default)]
struct DeliveryContext {
    rate: Option<f64>,
    subtitles: Option<(String, i64, i64, Option<i64>)>,
    position: Option<i64>,
}

impl DeliveryContext {
    fn restore(&self, sink: &Sink) {
        sink.send(
            Delivery::Control(Message::Rate(self.rate.unwrap_or(1.0))),
            0,
            None,
        );
        if sink.subtitles
            && let Some((path, start, source, end)) = &self.subtitles
        {
            let position = self.position.unwrap_or(*start).max(*start);
            let source = source.saturating_add(position.saturating_sub(*start));
            sink.send(
                Delivery::Control(Message::Subtitles(path.clone(), position, source, *end)),
                path.len(),
                None,
            );
        }
    }
}

fn update_sinks(
    sinks: &mut Vec<(Sink, Option<usize>)>,
    retired: &mut BTreeMap<i32, JoinHandle<()>>,
    destinations: Vec<OutputDestination>,
    parameters: &[RenditionParameters],
    context: &DeliveryContext,
) -> Result<()> {
    retired.retain(|_, worker| !worker.is_finished());
    let mut previous = std::mem::take(sinks);
    for mut destination in destinations {
        if !destination.config.delivery_enabled {
            continue;
        }
        destination.config.recording = None;
        let rendition = destination.config.encoding_source.map(|(_, index)| index);
        let existing = previous
            .iter()
            .position(|(sink, _)| sink.id == destination.id);
        if let Some(index) = existing {
            let (sink, old_rendition) = previous.remove(index);
            if sink.revision == destination.config.destination_revision
                && old_rendition == rendition
            {
                sinks.push((sink, rendition));
                continue;
            }
            let id = sink.id;
            if let Some(worker) = sink.stop() {
                retired.insert(id, worker);
            }
        }
        let codecs = rendition.map_or_else(
            || parameters.to_vec(),
            |index| {
                let mut selected = parameters[index].clone();
                selected.audio.truncate(1);

                vec![selected]
            },
        );
        let previous = retired.remove(&destination.id);
        let sink = Sink::start(destination, codecs, previous)?;
        context.restore(&sink);
        sinks.push((sink, rendition));
    }
    for (sink, _) in previous {
        let id = sink.id;
        if let Some(worker) = sink.stop() {
            retired.insert(id, worker);
        }
    }

    Ok(())
}

pub(super) fn gop_seconds(destinations: &[OutputDestination]) -> Result<u32> {
    destinations
        .iter()
        .map(|destination| match &destination.target {
            OutputTarget::Hls {
                segment_seconds, ..
            } => hls_gop_seconds(*segment_seconds),
            _ => 2,
        })
        .min()
        .context("encoding group is empty")
}

/// A recording that copies the encoded packets of one rendition.
struct CopyRecording {
    rendition: usize,
    audio_rendition: usize,
    audio_stream: usize,
    config: crate::RecordingConfig,
    video: codec::Parameters,
    audio: codec::Parameters,
    mux: Option<RecordingMuxer>,
    retry: RecordingRetry,
    reopen: RecordingReopen<RecordingMuxer>,
    // Only the first failure of an outage is an error; retries stay quiet.
    reported: bool,
}

impl CopyRecording {
    fn open(&mut self, program: &OutputConfig, channel: i32) -> bool {
        match RecordingMuxer::open_parameters(
            &self.config,
            (self.video.clone(), program.video_time_base),
            (self.audio.clone(), program.audio_time_base),
        ) {
            Ok(mux) => {
                self.mux = Some(mux);
                self.reported = false;

                true
            }
            Err(error) => {
                self.retry.failed(Instant::now());

                if std::mem::replace(&mut self.reported, true) {
                    log::debug!(channel = channel; "Recording still disabled: {error:#}");
                } else {
                    log::error!(channel = channel; "Recording disabled: {error:#}");
                }

                false
            }
        }
    }

    fn write(&mut self, program: &OutputConfig, channel: i32, packet: &EncodedPacket) {
        // Pick up the reopened muxer only at a video keyframe.
        if self.mux.is_none() && packet.stream == 0 && packet.packet.is_key() {
            match self.reopen.poll(&self.retry, || {
                let config = self.config.clone();
                let video = (self.video.clone(), program.video_time_base);
                let audio = (self.audio.clone(), program.audio_time_base);

                move || RecordingMuxer::open_parameters(&config, video, audio)
            }) {
                Ok(Some(mux)) => {
                    log::info!(channel = channel; "Recording resumed");
                    self.mux = Some(mux);
                    self.reported = false;
                }
                Ok(None) => {}
                Err(error) => {
                    self.retry.failed(Instant::now());
                    log::debug!(channel = channel; "Recording still disabled: {error:#}");
                }
            }
        }

        let Some(mux) = &mut self.mux else {
            return;
        };
        let result = if packet.stream == 0 {
            mux.write_video(&packet.packet, packet.time_base)
        } else {
            mux.write_audio(&packet.packet, packet.time_base)
        };

        if let Err(error) = result {
            log::error!(channel = channel; "Recording disabled: {error:#}");
            self.reported = true;
            self.retry.failed(Instant::now());

            if let Some(mux) = self.mux.take() {
                let _ = mux.finish();
            }
        }
    }
}

pub(super) fn run(
    destinations: Vec<OutputDestination>,
    program: &OutputConfig,
    queue: &PipelineQueue<Message>,
    control: &PipelineControl,
    progress: Option<&EncodingProgress>,
    recording_only: bool,
) -> Result<()> {
    control.check()?;
    let root = &destinations[0];
    let config = &root.config;
    let audio_mode = config.audio_output_mode;
    let composition_resolution = root.composition_resolution();
    let variants = match &root.target {
        OutputTarget::Hls { variants, .. } => variants.as_slice(),
        _ => &[],
    };
    let surround_hls = matches!(root.target, OutputTarget::Hls { .. })
        && audio_mode == AudioOutputMode::StereoAndSurround51;
    let gop = VideoGop::ProgramSeconds(gop_seconds(&destinations)?);
    let mut profiles = Vec::new();
    let mut parameters: Vec<RenditionParameters> = Vec::new();
    let mut audio_owners = Vec::new();
    let mut audio_bitrates = Vec::new();

    let is_device = matches!(root.target, OutputTarget::Device { .. });
    let mut device = if recording_only {
        None
    } else {
        super::device::Device::open(root, program, control)?
    };
    let rendition_count = if is_device { 0 } else { variants.len().max(1) };

    for index in 0..rendition_count {
        let variant = variants.get(index);
        let mut video_options = config.video_options.clone();
        if let Some(variant) = variant {
            video_options.insert("maxrate".into(), (variant.video_bitrate / 1000).to_string());
        }
        let encode = EncodingConfig {
            width: variant.map_or(config.width, |variant| variant.width),
            height: variant.map_or(config.height, |variant| variant.height),
            video_codec: config.video_codec.clone(),
            video_options,
            audio_codec: config.audio_codec.clone(),
            audio_options: config.audio_options.clone(),
            audio_bitrate: variant.map_or(config.audio_bitrate, |variant| variant.audio_bitrate),
        };
        // Codec, options, sample rate and time base are common to this group.
        // Only the per-rendition bitrate can require another audio encoder.
        let owner = audio_bitrates
            .iter()
            .position(|bitrate| *bitrate == encode.audio_bitrate)
            .map_or(index, |previous| audio_owners[previous]);
        let shared_audio = (owner != index).then(|| vec![parameters[owner].audio[0].clone()]);
        let mode = if surround_hls && index > 0 {
            AudioOutputMode::default()
        } else {
            audio_mode
        };
        let (profile, codecs) = EncodingProfile::open_shared(
            program,
            &encode,
            gop,
            mode,
            &config.audio_track_settings,
            shared_audio,
        )?;

        audio_bitrates.push(encode.audio_bitrate);
        audio_owners.push(owner);
        profiles.push(profile);
        parameters.push(codecs);
    }
    let channel = program.channel_id.unwrap_or_default();
    // Recording errors disable the recording, never the encoding group. The
    // configuration is kept so that it can be opened again later.
    let recording_config = destinations
        .iter()
        .filter_map(|destination| destination.config.recording.as_ref())
        .find(|recording| recording.encode.is_some())
        .cloned();
    let mut recording_retry = RecordingRetry::default();
    let mut recording_reopen = RecordingReopen::default();
    let mut recording = recording_config.as_ref().and_then(|config| {
        match EncodedOutput::open_recording(program, config) {
            Ok(output) => Some(output),
            Err(error) => {
                recording_retry.failed(Instant::now());
                log::error!(channel = channel; "Recording disabled: {error:#}");
                None
            }
        }
    });
    // Packet-copy recording belongs to the encoding group, not a network session.
    let mut copies = Vec::new();
    for destination in &destinations {
        if let Some(recording) = destination
            .config
            .recording
            .as_ref()
            .filter(|r| r.encode.is_none())
        {
            let index = destination
                .config
                .encoding_source
                .map_or(recording.video_stream_index, |(_, index)| index);
            let codecs = parameters
                .get(index)
                .context("recording rendition is unavailable")?;
            let surround =
                recording.surround_audio && audio_mode == AudioOutputMode::StereoAndSurround51;
            let audio_rendition = if surround { 0 } else { index };
            let audio_stream = if surround { 2 } else { 1 };
            let mut copy = CopyRecording {
                rendition: index,
                audio_rendition,
                audio_stream,
                config: recording.clone(),
                video: codecs.video.clone(),
                audio: parameters[audio_rendition].audio[audio_stream - 1].clone(),
                mux: None,
                retry: RecordingRetry::default(),
                reopen: RecordingReopen::default(),
                reported: false,
            };

            copy.open(program, channel);
            copies.push(copy);
        }
    }
    let sinks = RefCell::new(Vec::new());
    let mut retired = BTreeMap::new();
    let mut context = DeliveryContext::default();
    if !is_device {
        update_sinks(
            &mut sinks.borrow_mut(),
            &mut retired,
            destinations,
            &parameters,
            &context,
        )?;
    }
    let recorded_audio_renditions: BTreeSet<_> =
        copies.iter().map(|copy| copy.audio_rendition).collect();
    let mut deliver =
        |index: usize, packet: EncodedPacket, variant_audio_only: bool| -> Result<()> {
            let _stage = progress.map(|progress| progress.enter("packet_handoff", Some(index)));
            for copy in &mut copies {
                if (packet.stream == 0 && copy.rendition == index)
                    || (packet.stream == copy.audio_stream && copy.audio_rendition == index)
                {
                    copy.write(program, channel, &packet);
                }
            }
            let bytes = packet.packet.size();
            let timestamp = packet
                .packet
                .dts()
                .or_else(|| packet.packet.pts())
                .map(|pts| pts.rescale(packet.time_base, rescale::TIME_BASE));
            let sinks = sinks.borrow();
            let primary_track = packet.stream < 2;
            let video = packet.stream == 0;
            let mut targets = sinks
                .iter()
                .filter(|(sink, rendition)| {
                    !sink.control.cancelled()
                        && rendition.is_none_or(|rendition| rendition == index)
                        && (rendition.is_none() || primary_track)
                        && (!sink.encode_audio || video)
                        && (!variant_audio_only || !sink.shared_hls_audio)
                })
                .peekable();
            let mut packet = Some(packet);
            while let Some((sink, rendition)) = targets.next() {
                // Transfer the original packet to the last consumer. Only additional
                // destinations need another FFmpeg packet header/buffer reference.
                let mut next = if targets.peek().is_none() {
                    packet.take().context("encoded packet already delivered")?
                } else {
                    let packet = packet
                        .as_ref()
                        .context("encoded packet already delivered")?;
                    EncodedPacket {
                        packet: reference_packet(&packet.packet)?,
                        stream: packet.stream,
                        time_base: packet.time_base,
                    }
                };
                if rendition.is_none() {
                    next.stream = if surround_hls && next.stream == 2 {
                        parameters.len() * 2
                    } else {
                        next.stream + index * 2
                    };
                }
                sink.send(Delivery::Packet(next), bytes, timestamp);
            }
            Ok(())
        };
    // Fan out compressed audio, including delayed packets drained by video
    // submissions or shutdown. Each rendition keeps its existing stream layout.
    let mut emit = |index: usize, packet: EncodedPacket| -> Result<()> {
        if packet.stream != 1 {
            return deliver(index, packet, false);
        }

        for (rendition, owner) in audio_owners.iter().enumerate() {
            if *owner == index && rendition != index {
                if !recorded_audio_renditions.contains(&rendition)
                    && !sinks.borrow().iter().any(|(sink, selected)| {
                        !sink.shared_hls_audio
                            && !sink.encode_audio
                            && selected.is_none_or(|selected| selected == rendition)
                            && !sink.control.cancelled()
                    })
                {
                    continue;
                }

                deliver(
                    rendition,
                    EncodedPacket {
                        packet: reference_packet(&packet.packet)?,
                        stream: packet.stream,
                        time_base: packet.time_base,
                    },
                    true,
                )?;
            }
        }

        deliver(index, packet, false)
    };

    loop {
        let message = {
            let _stage = progress.map(|progress| progress.enter("waiting_for_frame", None));
            queue.recv()?
        };
        let Some(message) = message else { break };
        let _stage = progress.map(|progress| progress.enter("control_update", None));
        control.check()?;
        retired.retain(|_, worker| !worker.is_finished());
        match message {
            Message::Destinations(destinations) => {
                if is_device {
                    device =
                        super::device::Device::update(device, &destinations[0], program, control)?;
                    if let Some(device) = &device {
                        device.set_playout_rate(context.rate.unwrap_or(1.0))?;
                    }
                } else {
                    update_sinks(
                        &mut sinks.borrow_mut(),
                        &mut retired,
                        destinations,
                        &parameters,
                        &context,
                    )?;
                }
            }
            Message::Video(frame) => {
                let _stage = progress.map(|progress| {
                    progress.frame(
                        true,
                        frame
                            .source
                            .pts()
                            .map(|pts| pts.rescale(program.video_time_base, rescale::TIME_BASE)),
                    );
                    progress.enter("video_composition_or_recording", None)
                });
                context.position = frame.source.pts().map(|pts| {
                    pts.rescale(program.video_time_base, ffmpeg_next::Rational(1, 1_000))
                });
                if recording.is_none()
                    && let Some(config) = &recording_config
                {
                    match recording_reopen.poll(&recording_retry, || {
                        let config = config.clone();
                        let program = program.clone();

                        move || EncodedOutput::open_recording(&program, &config)
                    }) {
                        Ok(Some(output)) => {
                            log::info!(channel = channel; "Recording resumed");
                            recording = Some(output);
                        }
                        Ok(None) => {}
                        Err(error) => {
                            recording_retry.failed(Instant::now());
                            log::debug!(channel = channel; "Recording still disabled: {error:#}");
                        }
                    }
                }

                if let Some(output) = &mut recording {
                    if let Err(error) = frame
                        .frame(program.width, program.height)
                        .and_then(|frame| output.encode_video(&frame))
                    {
                        log::error!(channel = channel; "Recording disabled: {error:#}");
                        recording_retry.failed(Instant::now());
                        recording = None;
                    }
                } else if recording_only {
                    frame.retire_graphics(program.width, program.height);
                }

                if recording_only {
                    continue;
                }

                // All renditions scale the same composited image. Compositing
                // separately at each rendition would enlarge the logo relative
                // to the picture whenever the player selects a smaller one.
                let prepared = if frame.has_visible_graphics() {
                    Some(frame.frame(composition_resolution.0, composition_resolution.1)?)
                } else {
                    frame.retire_graphics(composition_resolution.0, composition_resolution.1);
                    None
                };
                let video = prepared.as_ref().unwrap_or(&frame.source);
                if let Some(device) = &mut device {
                    device.video(video, control)?;
                }
                for (index, profile) in profiles.iter_mut().enumerate() {
                    let _stage =
                        progress.map(|progress| progress.enter("video_submit", Some(index)));
                    profile.video_frame(video, |packet| emit(index, packet))?;
                }
            }
            Message::Audio {
                frame,
                known_finite,
            } => {
                let audio = frame.frame();
                let _stage = progress.map(|progress| {
                    progress.frame(
                        false,
                        audio
                            .pts()
                            .map(|pts| pts.rescale(program.audio_time_base, rescale::TIME_BASE)),
                    );
                    progress.enter("audio_recording", None)
                });
                if let Some(output) = &mut recording
                    && let Err(error) = output.encode_audio(audio)
                {
                    log::error!(channel = channel; "Recording disabled: {error:#}");
                    recording_retry.failed(Instant::now());
                    recording = None;
                }
                if let Some(device) = &mut device {
                    device.audio(audio, control)?;
                }
                for (index, profile) in profiles.iter_mut().enumerate() {
                    let _stage =
                        progress.map(|progress| progress.enter("audio_submit", Some(index)));
                    profile.audio(audio, known_finite, |packet| emit(index, packet))?;
                }

                let sinks = sinks.borrow();
                let mut targets = sinks
                    .iter()
                    .filter(|(sink, _)| sink.encode_audio && !sink.control.cancelled())
                    .peekable();

                if targets.peek().is_some() {
                    let bytes = audio.samples() * usize::from(audio.channels()) * size_of::<f32>();
                    let timestamp = audio
                        .pts()
                        .map(|pts| pts.rescale(program.audio_time_base, rescale::TIME_BASE));
                    let audio = match frame {
                        QueuedAudio::Single(frame) => Arc::new(frame),
                        QueuedAudio::Shared(frame) => frame,
                    };

                    for (sink, _) in targets {
                        sink.send(Delivery::Audio(audio.clone()), bytes, timestamp);
                    }
                }
            }
            Message::Rate(rate) => {
                context.rate = Some(rate);
                if let Some(device) = &device {
                    device.set_playout_rate(rate)?;
                }
                for (sink, _) in sinks.borrow().iter() {
                    sink.send(Delivery::Control(Message::Rate(rate)), 0, None);
                }
            }
            Message::Subtitles(path, start, source, end) => {
                context.subtitles = Some((path.clone(), start, source, end));
                context.position = Some(start);
                for (sink, _) in sinks.borrow().iter().filter(|(sink, _)| sink.subtitles) {
                    sink.send(
                        Delivery::Control(Message::Subtitles(path.clone(), start, source, end)),
                        path.len(),
                        None,
                    );
                }
            }
            Message::ClearSubtitles => {
                context.subtitles = None;
                context.position = None;
                for (sink, _) in sinks.borrow().iter().filter(|(sink, _)| sink.subtitles) {
                    sink.send(Delivery::Control(Message::ClearSubtitles), 0, None);
                }
            }
            Message::AdvanceSubtitles(position) => {
                context.position = Some(position);
                for (sink, _) in sinks.borrow().iter().filter(|(sink, _)| sink.subtitles) {
                    sink.send(
                        Delivery::Control(Message::AdvanceSubtitles(position)),
                        0,
                        None,
                    );
                }
            }
        }
    }
    for (index, profile) in profiles.into_iter().enumerate() {
        profile.finish(|packet| emit(index, packet))?;
    }
    for copy in copies {
        if let Some(mux) = copy.mux
            && let Err(error) = mux.finish()
        {
            log::error!(channel = program.channel_id.unwrap_or_default(); "Recording drain failed: {error:#}");
        }
    }
    if let Some(output) = recording
        && let Err(error) = output.finish()
    {
        log::error!(channel = program.channel_id.unwrap_or_default(); "Recording drain failed: {error:#}");
    }
    for (sink, _) in sinks.borrow().iter() {
        sink.queue.close();
    }
    for (sink, _) in sinks.borrow_mut().iter_mut() {
        sink.finish();
    }
    for (_, worker) in retired {
        let _ = worker.join();
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn destination(id: i32) -> OutputDestination {
        let mut config = OutputConfig::new(320, 240, 25, 48_000);
        config.stream_type = crate::StreamType::Custom;
        config.stream_format = "mpegts".into();
        OutputDestination {
            id,
            config,
            target: OutputTarget::Stream {
                url: format!("output-{id}.ts"),
            },
        }
    }

    #[test]
    fn own_encoding_stays_separate_and_explicit_sources_share() {
        let first = destination(1);
        let mut second = destination(2);
        assert_eq!(groups(&[first.clone(), second.clone()]).unwrap().len(), 2);
        second.config.encoding_source = Some((1, 0));
        second.config.width = 160; // A follower's stale own settings must not select another encoder.
        let groups = groups(&[second, first]).unwrap();
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0][0].id, 1);
    }

    #[test]
    fn rejects_missing_owners_and_invalid_renditions() {
        let first = destination(1);
        let mut second = destination(2);
        second.config.encoding_source = Some((9, 0));
        assert!(groups(&[first.clone(), second.clone()]).is_err());
        second.config.encoding_source = Some((1, 1));
        assert!(groups(&[first, second]).is_err());
    }

    #[test]
    fn a_blocked_shared_delivery_does_not_cancel_another_delivery() {
        let status = OutputStatus::default();
        let make_sink = |id| {
            let control = Arc::new(PipelineControl::default());
            Sink {
                id,
                queue: PipelineQueue::new(
                    QueueLimits {
                        items: 1,
                        bytes: 1024,
                        duration_us: 1_000_000,
                    },
                    control.clone(),
                ),
                control,
                status: status.clone(),
                worker: None,
                interrupted: Arc::new(AtomicBool::new(false)),
                revision: String::new(),
                subtitles: false,
                shared_hls_audio: false,
                encode_audio: false,
            }
        };
        let blocked = make_sink(1);
        let healthy = make_sink(2);
        blocked.send(Delivery::Control(Message::Rate(1.0)), 0, None);
        blocked.send(Delivery::Control(Message::Rate(1.0)), 0, None);
        healthy.send(Delivery::Control(Message::Rate(1.0)), 0, None);
        assert!(!blocked.control.cancelled());
        assert!(blocked.interrupted.load(Ordering::Acquire));
        assert!(!healthy.control.cancelled());
        assert!(healthy.queue.try_recv().unwrap().is_some());
        assert!(!healthy.interrupted.load(Ordering::Acquire));
    }
}
