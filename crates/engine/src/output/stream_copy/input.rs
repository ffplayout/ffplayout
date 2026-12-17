use std::{collections::VecDeque, ptr};

use anyhow::{Context, Result, ensure};
use ffmpeg_next::{Packet, Rational, Rescale, ffi, format, rescale};

use crate::output::forwarding::{annex_b_headers, replace_extradata};

use super::Track;

const SAMPLE_RATES: [i32; 13] = [
    96000, 88200, 64000, 48000, 44100, 32000, 24000, 22050, 16000, 12000, 11025, 8000, 7350,
];

pub(super) struct PacketInput {
    input: format::context::Input,
    prefix: VecDeque<Packet>,
    adts: Option<Adts>,
}

impl PacketInput {
    pub(super) fn prepare(
        mut input: format::context::Input,
        video: &mut Track,
        audio: Option<&mut Track>,
        seek: f64,
    ) -> Result<(Self, i64)> {
        // SAFETY: the demuxer owns the source and its codec parameters.
        let (mut start, mut need_video) = unsafe {
            let video = &*video.parameters.as_ptr();

            (
                (*input.as_ptr()).start_time,
                video.width <= 0 || video.height <= 0,
            )
        };
        let mut pending_audio = audio.filter(|track| {
            // SAFETY: the track owns its codec parameters.
            let audio = unsafe { &*track.parameters.as_ptr() };
            audio.codec_id == ffi::AVCodecID::AV_CODEC_ID_AAC
                && (audio.sample_rate <= 0 || audio.extradata_size == 0)
        });
        let mut prefix = VecDeque::new();
        let mut adts = None;
        let mut bytes = 0usize;

        while need_video || pending_audio.is_some() {
            let mut packet = Packet::empty();

            packet
                .read(&mut input)
                .context("probing compressed copy packets")?;
            bytes = bytes.saturating_add(packet.size());

            ensure!(
                prefix.len() < 512 && bytes <= 16 * 1024 * 1024,
                "copy input did not provide codec parameters within its packet probe budget"
            );

            if packet.stream() == video.index && packet.is_key() {
                if need_video {
                    need_video = !video_parameters(video, &packet)?;
                }

                if start == ffi::AV_NOPTS_VALUE {
                    start = packet
                        .pts()
                        .map(|pts| pts.rescale(video.time_base, rescale::TIME_BASE))
                        .unwrap_or(start);
                }
            }

            if let Some(audio) = &mut pending_audio
                && packet.stream() == audio.index
            {
                adts = Some(Adts::from_packet(audio, &packet)?);
                pending_audio = None;
            }

            prefix.push_back(packet);
        }

        let start = if start == ffi::AV_NOPTS_VALUE {
            0
        } else {
            start
        };

        if seek > 0.0 {
            let requested = start.saturating_add((seek * 1_000_000.0).round() as i64);

            input
                .seek(requested, ..requested)
                .context("seeking copy input")?;
            prefix.clear();
        }

        Ok((
            Self {
                input,
                prefix,
                adts,
            },
            start,
        ))
    }

    pub(super) fn read(&mut self, packet: &mut Packet) -> Result<bool> {
        if let Some(buffered) = self.prefix.pop_front() {
            *packet = buffered;
        } else {
            match packet.read(&mut self.input) {
                Ok(()) => {}
                Err(ffmpeg_next::Error::Eof) => return Ok(false),
                Err(error) => return Err(error.into()),
            }
        }

        if let Some(adts) = &mut self.adts
            && packet.stream() == adts.index
        {
            adts.normalize(packet)?;
        }

        Ok(true)
    }
}

pub(super) fn video_parameters(track: &mut Track, packet: &Packet) -> Result<bool> {
    let data = packet.data().context("missing copy video packet data")?;
    let id = track.parameters.id();
    let Some(headers) = annex_b_headers(data, id) else {
        return Ok(false);
    };

    // SAFETY: FFmpeg's parser reads padded AVPacket storage. The codec
    // context is parser scratch space; it is never opened as a decoder.
    unsafe {
        let codec_id = ffi::AVCodecID::from(id);
        // Older FFmpeg headers take an int here. Newer headers take AVCodecID.
        let parser = ffi::av_parser_init(codec_id as _);
        ensure!(!parser.is_null(), "no packet parser for copy video");

        let mut context = ffi::avcodec_alloc_context3(ptr::null());
        if context.is_null() {
            ffi::av_parser_close(parser);
            anyhow::bail!("could not allocate copy parser context");
        }

        (*context).codec_id = codec_id;
        (*parser).flags |= ffi::PARSER_FLAG_COMPLETE_FRAMES;
        let mut data_address = ptr::null_mut();
        let mut size = 0;
        let parsed = ffi::av_parser_parse2(
            parser,
            context,
            &mut data_address,
            &mut size,
            data.as_ptr(),
            i32::try_from(data.len()).unwrap_or(i32::MAX),
            ffi::AV_NOPTS_VALUE,
            ffi::AV_NOPTS_VALUE,
            -1,
        );
        let width = (*parser).width.max((*context).width);
        let height = (*parser).height.max((*context).height);
        let raw = &mut *track.parameters.as_mut_ptr();
        if parsed >= 0 && width > 0 && height > 0 {
            raw.width = width;
            raw.height = height;
            raw.profile = (*context).profile;
            raw.level = (*context).level;
            raw.format = (*parser).format;
        }

        ffi::av_parser_close(parser);
        ffi::avcodec_free_context(&mut context);

        if parsed < 0 || width <= 0 || height <= 0 {
            return Ok(false);
        }
    }

    ensure!(
        replace_extradata(&mut track.parameters, &headers),
        "could not retain copy video initialization"
    );

    Ok(true)
}

pub(super) struct Adts {
    index: usize,
    time_base: Rational,
    sample_base: Rational,
    config: [u8; 2],
    anchor: Option<i64>,
    samples: i64,
}

impl Adts {
    fn header(data: &[u8]) -> Result<([u8; 2], usize)> {
        ensure!(
            data.len() >= 7 && data[0] == 0xff && data[1] & 0xf6 == 0xf0,
            "copy AAC source is missing AudioSpecificConfig and an ADTS header"
        );

        let object = (data[2] >> 6) + 1;
        let rate = (data[2] >> 2) & 15;
        let layout = ((data[2] & 1) << 2) | (data[3] >> 6);
        let header_len = if data[1] & 1 == 1 { 7 } else { 9 };
        let size = (usize::from(data[3] & 3) << 11)
            | (usize::from(data[4]) << 3)
            | usize::from(data[5] >> 5);

        ensure!(
            data.len() == size && size > header_len && data[6] & 3 == 0,
            "copy AAC requires a single ADTS access unit per packet"
        );

        Ok((
            [(object << 3) | (rate >> 1), (rate << 7) | (layout << 3)],
            header_len,
        ))
    }

    pub(super) fn from_packet(track: &mut Track, packet: &Packet) -> Result<Self> {
        let (config, _) = Self::header(packet.data().context("copy AAC packet is empty")?)?;
        let rate = ((config[0] & 7) << 1) | (config[1] >> 7);
        let layout = (config[1] >> 3) & 15;
        let sample_rate = *SAMPLE_RATES
            .get(usize::from(rate))
            .context("unsupported ADTS sample rate")?;
        let channels = match layout {
            1..=6 => i32::from(layout),
            7 => 8,
            _ => anyhow::bail!("unsupported ADTS channel configuration"),
        };

        // SAFETY: this track owns its codec parameters.
        unsafe {
            let raw = &mut *track.parameters.as_mut_ptr();

            raw.sample_rate = sample_rate;
            raw.frame_size = 1024;
            raw.profile = i32::from(config[0] >> 3) - 1;
            ffi::av_channel_layout_uninit(&mut raw.ch_layout);
            ffi::av_channel_layout_default(&mut raw.ch_layout, channels);
        }

        ensure!(
            replace_extradata(&mut track.parameters, &config),
            "could not retain copy AAC initialization"
        );

        Ok(Self {
            index: track.index,
            time_base: track.time_base,
            sample_base: Rational(1, sample_rate),
            config,
            anchor: None,
            samples: 0,
        })
    }

    pub(super) fn normalize(&mut self, packet: &mut Packet) -> Result<()> {
        let data = packet.data().context("copy AAC packet is empty")?;
        let (config, header) = Self::header(data)?;

        ensure!(
            config == self.config,
            "ADTS configuration changed inside a copy clip"
        );

        // SAFETY: the parsed header is inside this packet's ref-counted
        // buffer. Advancing its data pointer leaves its allocation, payload
        // end and FFmpeg padding intact.
        unsafe {
            use ffmpeg_next::packet::Mut;

            let raw = &mut *packet.as_mut_ptr();
            raw.data = raw.data.add(header);
            raw.size -= header as i32;
        }

        if let Some(timestamp) = packet.pts().or_else(|| packet.dts()) {
            self.anchor = Some(timestamp);
            self.samples = 0;
        }

        let anchor = self
            .anchor
            .context("ADTS stream has no initial timestamp")?;
        let start = self.samples.rescale(self.sample_base, self.time_base);
        self.samples += 1024;
        let end = self.samples.rescale(self.sample_base, self.time_base);

        packet.set_pts(Some(anchor + start));
        packet.set_dts(Some(anchor + start));
        packet.set_duration(end - start);

        Ok(())
    }
}

/// Resolve uneven demux interleaving before deciding that a track has a gap.
/// Keep decode order within each track, including reordered video pictures.
#[derive(Default)]
pub(super) struct Interleave {
    packets: [VecDeque<Packet>; 2],
    bytes: usize,
    eof: bool,
}

impl Interleave {
    pub(super) fn video_exhausted(&self) -> bool {
        self.eof && !self.has_queued_video()
    }

    pub(super) fn has_queued_video(&self) -> bool {
        !self.packets[0].is_empty()
    }

    pub(super) fn next(
        &mut self,
        input: &mut PacketInput,
        tracks: &[Track; 2],
        passed_cut: [bool; 2],
    ) -> Result<Option<(usize, Packet)>> {
        fn timestamp(packet: &Packet) -> i64 {
            packet.dts().or_else(|| packet.pts()).unwrap_or(i64::MIN)
        }

        for (index, cut) in passed_cut.into_iter().enumerate() {
            if cut {
                self.bytes -= self.packets[index]
                    .drain(..)
                    .map(|p| p.size())
                    .sum::<usize>();
            }
        }

        while !self.eof {
            let ready = self
                .packets
                .iter()
                .enumerate()
                .all(|(i, packets)| passed_cut[i] || !packets.is_empty());
            // With no queued video, read ahead within the packet and byte
            // limits to distinguish a real audio tail from uneven interleaving.
            let waiting_for_video = !passed_cut[0] && self.packets[0].is_empty();
            let window_full = self.packets.iter().any(|queue| {
                queue.len() >= 512
                    || (!waiting_for_video
                        && queue
                            .front()
                            .zip(queue.back())
                            .is_some_and(|(first, last)| {
                                timestamp(last).saturating_sub(timestamp(first)) >= 500_000
                            }))
            });

            if ready || window_full || self.bytes >= 16 * 1024 * 1024 {
                break;
            }

            let mut packet = Packet::empty();
            if !input.read(&mut packet)? {
                self.eof = true;
                break;
            }

            if let Some(index) = tracks
                .iter()
                .position(|track| track.index == packet.stream())
                && !passed_cut[index]
            {
                let time_base = tracks[index].time_base;
                ensure!(
                    time_base.numerator() > 0 && time_base.denominator() > 0,
                    "invalid copy input time base"
                );
                packet.rescale_ts(time_base, rescale::TIME_BASE);
                self.bytes += packet.size();
                self.packets[index].push_back(packet);
            }
        }

        let Some(index) = self
            .packets
            .iter()
            .enumerate()
            .filter_map(|(i, queue)| queue.front().map(|packet| (i, timestamp(packet))))
            .min_by_key(|&(_, timestamp)| timestamp)
            .map(|(i, _)| i)
        else {
            return Ok(None);
        };

        let packet = self.packets[index]
            .pop_front()
            .expect("selected nonempty queue");
        self.bytes -= packet.size();
        Ok(Some((index, packet)))
    }
}
