use ffmpeg_next::{Packet, Rational, codec};

use crate::output::hls_native::is_aac_lc;

use super::{Track, codec_headers};

pub(super) struct Silence {
    pub(super) packet: Packet,
    pub(super) samples: i64,
    pub(super) time_base: Rational,
}

impl Silence {
    pub(super) fn from_track(track: &Track) -> Option<Self> {
        // SAFETY: the track owns the inspected parameters.
        let parameters = unsafe { &*track.parameters.as_ptr() };
        let headers = if parameters.extradata_size > 0 {
            // SAFETY: the demuxer owns the codec configuration.
            unsafe { codec_headers(parameters) }
        } else {
            &[]
        };
        let channels = parameters.ch_layout.nb_channels;

        // Raw silent access units from FFmpeg AAC and libopus. Match the
        // decoder configuration before reusing them on the existing track.
        let (payload, samples): (&[u8], i64) = match track.parameters.id() {
            codec::Id::AAC
                if headers.len() >= 2
                    && headers[0] >> 3 == 2
                    && headers[1] & 7 == 0
                    && is_aac_lc(&track.parameters) =>
            {
                let rate = ((headers[0] & 7) << 1) | (headers[1] >> 7);
                let layout = (headers[1] >> 3) & 15;

                if !matches!((rate, parameters.sample_rate), (3, 48000) | (4, 44100))
                    || i32::from(layout) != channels
                {
                    return None;
                }

                let payload: &[u8] = match channels {
                    1 => &[0x00, 0x00, 0x20, 0x07],
                    2 => &[0x21, 0x10, 0x00, 0x00, 0x00, 0x1c],
                    6 => &[
                        0x00, 0x00, 0x20, 0x01, 0x08, 0x80, 0x00, 0x00, 0x00, 0x23, 0x10, 0x00,
                        0x00, 0x00, 0x0c, 0x00, 0x00, 0x00, 0xe0,
                    ],
                    _ => return None,
                };

                (payload, 1024)
            }
            codec::Id::OPUS
                if parameters.sample_rate == 48000
                    && headers.starts_with(b"OpusHead")
                    && headers.get(18) == Some(&0) =>
            {
                match (channels, headers.get(9)) {
                    (1, Some(1)) => (&[0xf8, 0xff, 0xfe], 960),
                    (2, Some(2)) => (&[0xfc, 0xff, 0xfe], 960),
                    _ => return None,
                }
            }
            _ => return None,
        };

        Some(Self {
            packet: Packet::copy(payload),
            samples,
            time_base: Rational(1, parameters.sample_rate),
        })
    }
}
