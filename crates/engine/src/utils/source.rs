use std::collections::BTreeMap;
use std::ffi::CString;

use anyhow::Result;
use ffmpeg_next::{Dictionary, ffi, format};
use serde::{Deserialize, Serialize};

use super::{
    helper::{
        is_network_url, network_input_options, open_configured_input, open_media_input,
        open_playback_input,
    },
    protocol::{validate_native_option_for, validate_option_class},
};

const MAX_UDP_FIFO_PACKETS: i64 = 16 * 1024 * 1024 / 188;

/// Options for the main media input of a scheduled clip.
#[derive(Clone, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct SourceInputOptions {
    pub protocol_options: BTreeMap<String, String>,
    pub demuxer_options: BTreeMap<String, String>,
}

impl SourceInputOptions {
    pub fn is_empty(&self) -> bool {
        self.protocol_options.is_empty() && self.demuxer_options.is_empty()
    }

    pub fn validate_defaults(&self) -> Result<(), String> {
        self.validate(false)
    }

    fn validate(&self, allow_format: bool) -> Result<(), String> {
        if self.protocol_options.len() > 32 || self.demuxer_options.len() > 32 {
            return Err("at most 32 source options per layer are supported".into());
        }

        for (name, value) in self.protocol_options.iter().chain(&self.demuxer_options) {
            if name.is_empty()
                || name.trim() != name
                || name.len() > 128
                || value.trim().is_empty()
                || value.len() > 2048
                || value.contains('\0')
            {
                return Err("invalid source option name or value".into());
            }
        }

        for (name, value) in &self.protocol_options {
            let Some(protocol) = protocol_for_option(name) else {
                return Err(format!("unsupported source protocol option {name:?}"));
            };
            let number =
                validate_native_option_for(protocol, name, value, ffi::AV_OPT_FLAG_DECODING_PARAM)?;
            if name == "fifo_size"
                && !number.is_some_and(|size| (0..=MAX_UDP_FIFO_PACKETS).contains(&size))
            {
                return Err(format!(
                    "UDP fifo_size must be between 0 and {MAX_UDP_FIFO_PACKETS} packets"
                ));
            }
        }

        for (name, value) in &self.demuxer_options {
            if name == "format" {
                if allow_format && value == "mpegts" {
                    continue;
                }

                return Err("only a clip can explicitly select format=mpegts".into());
            }

            let class = match demuxer_for_option(name) {
                Some("") => unsafe { ffi::avformat_get_class() },
                Some(demuxer) => {
                    let name = CString::new(demuxer).expect("static demuxer name");
                    let format = unsafe { ffi::av_find_input_format(name.as_ptr()) };
                    if format.is_null() {
                        return Err(format!("FFmpeg demuxer {demuxer:?} is unavailable"));
                    }
                    unsafe { (*format).priv_class }
                }
                None => return Err(format!("unsupported source demuxer option {name:?}")),
            };
            if name == "rtsp_transport" && !matches!(value.as_str(), "tcp" | "udp") {
                return Err("rtsp_transport must be tcp or udp".into());
            }
            let number =
                validate_option_class(class, name, value, ffi::AV_OPT_FLAG_DECODING_PARAM)?;
            let maximum = match name.as_str() {
                "probesize" => 64 * 1024 * 1024,
                "analyzeduration" => 30_000_000,
                "max_probe_packets" => 25_000,
                _ => continue,
            };
            if !number.is_some_and(|number| number <= maximum) {
                return Err(format!(
                    "source demuxer option {name:?} must be at most {maximum}"
                ));
            }
        }

        Ok(())
    }

    pub fn resolve(&self, path: &str, overrides: &Self) -> Result<Self, String> {
        if self.is_empty() && overrides.is_empty() {
            return Ok(Self::default());
        }
        self.validate_defaults()?;
        overrides.validate(true)?;

        let scheme = path
            .split_once("://")
            .map_or_else(String::new, |(scheme, _)| scheme.to_ascii_lowercase());
        let protocol = if scheme == "https" { "http" } else { &scheme };
        let forced_format = overrides.demuxer_options.contains_key("format");
        if forced_format
            && !matches!(
                scheme.as_str(),
                "" | "file" | "http" | "https" | "srt" | "udp" | "tcp"
            )
        {
            return Err("format=mpegts is incompatible with this source URL".into());
        }

        let source_path = if scheme.is_empty() {
            path
        } else {
            path.split(['?', '#']).next().unwrap_or(path)
        }
        .to_ascii_lowercase();
        let demuxer = if scheme == "rtsp" {
            "rtsp"
        } else if forced_format
            || (matches!(scheme.as_str(), "" | "file" | "http" | "https")
                && [".ts", ".mts", ".m2ts"]
                    .iter()
                    .any(|extension| source_path.ends_with(extension)))
        {
            "mpegts"
        } else {
            ""
        };
        let protocol_applies = |name: &str| protocol_for_option(name) == Some(protocol);
        let demuxer_applies = |name: &str| {
            name == "format"
                || demuxer_for_option(name)
                    .is_some_and(|format| format.is_empty() || format == demuxer)
        };

        let mut protocol_options = merge_options(
            &self.protocol_options,
            &overrides.protocol_options,
            protocol_applies,
        )?;
        if matches!(protocol, "srt" | "udp")
            && let Some((_, query)) = path.split_once('?')
        {
            for pair in query.split('&') {
                let Some((name, value)) = pair.split_once('=') else {
                    continue;
                };

                if overrides
                    .protocol_options
                    .get(name)
                    .is_some_and(|configured| configured != value)
                {
                    return Err(format!(
                        "conflicting source protocol option {name:?} in URL"
                    ));
                }

                // FFmpeg reads these options from the URL itself. A source
                // with an explicit URL value does not inherit that default.
                protocol_options.remove(name);
            }
        }

        Ok(Self {
            protocol_options,
            demuxer_options: merge_options(
                &self.demuxer_options,
                &overrides.demuxer_options,
                demuxer_applies,
            )?,
        })
    }

    pub(crate) fn open(
        &self,
        path: &str,
        control: Option<&crate::PlaybackControl>,
    ) -> Result<format::context::Input> {
        if self.is_empty() {
            return Ok(match control {
                Some(control) => open_playback_input(path, control)?,
                None => open_media_input(path)?,
            });
        }

        // Public engine callers may supply options directly, without app resolution.
        let resolved = Self::default()
            .resolve(path, self)
            .map_err(anyhow::Error::msg)?;
        let control = control.cloned();

        resolved.open_validated(path, true, move || {
            control
                .as_ref()
                .is_some_and(crate::PlaybackControl::playback_input_interrupted)
        })
    }

    pub(crate) fn open_with_interrupt(
        &self,
        path: &str,
        interrupt: impl FnMut() -> bool + Send + 'static,
    ) -> Result<format::context::Input> {
        Self::default()
            .resolve(path, self)
            .map_err(anyhow::Error::msg)?
            .open_validated(path, true, interrupt)
    }

    pub(crate) fn open_packets(
        &self,
        path: &str,
        interrupt: impl FnMut() -> bool + Send + 'static,
    ) -> Result<format::context::Input> {
        Self::default()
            .resolve(path, self)
            .map_err(anyhow::Error::msg)?
            .open_validated(path, false, interrupt)
    }

    pub(crate) fn read_http_playlist(
        &self,
        path: &str,
        limit: usize,
        interrupted: impl FnMut() -> bool + Send + 'static,
    ) -> Result<(String, url::Url)> {
        let options = Self::default()
            .resolve(path, self)
            .map_err(anyhow::Error::msg)?;
        let base = url::Url::parse(path)?;
        anyhow::ensure!(
            matches!(base.scheme(), "http" | "https"),
            "invalid HLS playlist protocol"
        );
        let url = CString::new(path)?;
        let interrupt = ffmpeg_next::util::interrupt::new(Box::new(interrupted));
        let mut dictionary = network_input_options(path);
        dictionary.set("protocol_whitelist", "http,https,tcp,tls");
        for (name, value) in &options.protocol_options {
            dictionary.set(name, value);
        }

        // SAFETY: the AVIO context and options are owned here. The interrupt
        // guard outlives every read and avio_closep.
        unsafe {
            let mut input = std::ptr::null_mut();
            let mut raw = dictionary.disown();
            let result = ffi::avio_open2(
                &mut input,
                url.as_ptr(),
                ffi::AVIO_FLAG_READ,
                &interrupt.interrupt,
                &mut raw,
            );
            drop(Dictionary::own(raw));
            if result < 0 {
                return Err(ffmpeg_next::Error::from(result).into());
            }

            let result = (|| {
                let mut location = std::ptr::null_mut();
                let status = ffi::av_opt_get(
                    input.cast(),
                    c"location".as_ptr(),
                    ffi::AV_OPT_SEARCH_CHILDREN,
                    &mut location,
                );
                let effective_url = if status >= 0 && !location.is_null() {
                    let bytes = std::ffi::CStr::from_ptr(location.cast()).to_bytes();
                    let parsed = std::str::from_utf8(bytes)
                        .map_err(anyhow::Error::from)
                        .and_then(|location| base.join(location).map_err(Into::into));
                    ffi::av_free(location.cast());
                    parsed?
                } else {
                    base
                };
                anyhow::ensure!(
                    matches!(effective_url.scheme(), "http" | "https"),
                    "invalid redirected HLS playlist protocol"
                );
                let mut text = Vec::new();
                let mut buffer = [0; 8192];

                loop {
                    let size = ffi::avio_read(input, buffer.as_mut_ptr(), buffer.len() as i32);
                    if size < 0 {
                        let error = ffmpeg_next::Error::from(size);
                        if error == ffmpeg_next::Error::Eof {
                            break;
                        }
                        return Err(error.into());
                    }
                    if size == 0 {
                        break;
                    }
                    anyhow::ensure!(
                        text.len() + size as usize <= limit,
                        "oversized HLS master source"
                    );
                    text.extend_from_slice(&buffer[..size as usize]);
                }

                Ok((String::from_utf8(text)?, effective_url))
            })();
            ffi::avio_closep(&mut input);

            result
        }
    }

    fn open_validated(
        &self,
        path: &str,
        discover_stream_info: bool,
        interrupt: impl FnMut() -> bool + Send + 'static,
    ) -> Result<format::context::Input> {
        let mut dictionary = if is_network_url(path) {
            network_input_options(path)
        } else {
            Dictionary::new()
        };

        let pairs = self.protocol_options.iter().chain(
            self.demuxer_options
                .iter()
                .filter(|(name, _)| name.as_str() != "format"),
        );
        for (name, value) in pairs.clone() {
            dictionary.set(name, value);
        }

        open_configured_input(
            path,
            interrupt,
            dictionary,
            self.demuxer_options.get("format").map(String::as_str),
            pairs.map(|(name, _)| name),
            discover_stream_info,
        )
    }
}

fn merge_options(
    defaults: &BTreeMap<String, String>,
    overrides: &BTreeMap<String, String>,
    applies: impl Fn(&str) -> bool,
) -> Result<BTreeMap<String, String>, String> {
    let mut resolved = defaults
        .iter()
        .filter(|(name, _)| applies(name))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect::<BTreeMap<_, _>>();

    for (name, value) in overrides {
        if !applies(name) {
            return Err(format!(
                "source option {name:?} does not apply to this input"
            ));
        }
        resolved.insert(name.clone(), value.clone());
    }

    Ok(resolved)
}

fn protocol_for_option(name: &str) -> Option<&'static str> {
    match name {
        "reconnect"
        | "reconnect_on_network_error"
        | "reconnect_delay_max"
        | "reconnect_max_retries" => Some("http"),
        "buffer_size" | "fifo_size" | "overrun_nonfatal" => Some("udp"),
        "latency" | "rcvlatency" | "peerlatency" | "tlpktdrop" => Some("srt"),
        _ => None,
    }
}

fn demuxer_for_option(name: &str) -> Option<&'static str> {
    match name {
        "probesize" | "analyzeduration" | "max_probe_packets" => Some(""),
        "rtsp_transport" => Some("rtsp"),
        "scan_all_pmts" => Some("mpegts"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn probe_budgets_are_bounded_for_defaults_and_clip_overrides() {
        for (name, maximum) in [
            ("probesize", 64 * 1024 * 1024),
            ("analyzeduration", 30_000_000),
            ("max_probe_packets", 25_000),
        ] {
            let options = |value: i64| SourceInputOptions {
                demuxer_options: BTreeMap::from([(name.into(), value.to_string())]),
                ..Default::default()
            };
            let allowed = options(maximum);
            let excessive = options(maximum + 1);

            assert!(allowed.validate_defaults().is_ok());
            assert!(
                SourceInputOptions::default()
                    .resolve("clip.mp4", &allowed)
                    .is_ok()
            );
            assert!(excessive.validate_defaults().is_err());
            assert!(
                SourceInputOptions::default()
                    .resolve("clip.mp4", &excessive)
                    .is_err()
            );
        }
    }

    #[test]
    fn source_url_options_take_precedence_over_inherited_values() {
        for (url, name, inherited, explicit) in [
            ("udp://127.0.0.1:5000", "fifo_size", "4096", "8192"),
            ("srt://example.test:9000", "latency", "120000", "240000"),
        ] {
            let defaults = SourceInputOptions {
                protocol_options: BTreeMap::from([(name.into(), inherited.into())]),
                ..Default::default()
            };
            let url = format!("{url}?{name}={explicit}");

            assert!(
                defaults
                    .resolve(&url, &Default::default())
                    .unwrap()
                    .is_empty()
            );
            assert!(defaults.resolve(&url, &defaults).is_err());

            let clip = SourceInputOptions {
                protocol_options: BTreeMap::from([(name.into(), explicit.into())]),
                ..Default::default()
            };

            assert!(defaults.resolve(&url, &clip).unwrap().is_empty());
        }
    }

    #[test]
    fn udp_fifo_size_has_an_application_limit() {
        let options = |size| SourceInputOptions {
            protocol_options: BTreeMap::from([("fifo_size".into(), size)]),
            ..Default::default()
        };

        assert!(
            options(MAX_UDP_FIFO_PACKETS.to_string())
                .validate_defaults()
                .is_ok()
        );
        assert!(
            options((MAX_UDP_FIFO_PACKETS + 1).to_string())
                .validate_defaults()
                .is_err()
        );
    }

    #[test]
    fn source_overrides_are_scoped_and_validated() {
        let defaults = SourceInputOptions {
            protocol_options: BTreeMap::from([("reconnect".into(), "1".into())]),
            demuxer_options: BTreeMap::from([
                ("rtsp_transport".into(), "tcp".into()),
                ("probesize".into(), "5000000".into()),
            ]),
        };
        let mut clip = SourceInputOptions {
            demuxer_options: BTreeMap::from([("probesize".into(), "8000000".into())]),
            ..Default::default()
        };
        let http = defaults
            .resolve("https://example.test/clip.mp4", &clip)
            .unwrap();
        let rtsp = defaults.resolve("rtsp://example.test/live", &clip).unwrap();
        let local = defaults.resolve("clip.mp4", &clip).unwrap();

        assert_eq!(http.protocol_options["reconnect"], "1");
        assert!(!http.demuxer_options.contains_key("rtsp_transport"));
        assert!(rtsp.protocol_options.is_empty());
        assert_eq!(rtsp.demuxer_options["rtsp_transport"], "tcp");
        assert!(local.protocol_options.is_empty());
        assert_eq!(local.demuxer_options["probesize"], "8000000");

        clip.protocol_options.insert("reconnect".into(), "0".into());
        assert!(defaults.resolve("clip.mp4", &clip).is_err());
        assert_eq!(
            defaults
                .resolve("http://example.test/clip.mp4", &clip)
                .unwrap()
                .protocol_options["reconnect"],
            "0"
        );

        clip.protocol_options
            .insert("rw_timeout".into(), "0".into());
        assert!(
            defaults
                .resolve("http://example.test/clip.mp4", &clip)
                .is_err()
        );
        assert!(
            SourceInputOptions {
                demuxer_options: BTreeMap::from([("probesize".into(), "invalid".into())]),
                ..Default::default()
            }
            .validate_defaults()
            .is_err()
        );
    }

    #[test]
    fn configured_http_options_are_consumed_when_probing_network_media() {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
            thread,
            time::{Duration, Instant},
        };

        let media = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4"),
        )
        .unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/clip.mp4", listener.local_addr().unwrap());
        listener.set_nonblocking(true).unwrap();

        let server = thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut socket = loop {
                match listener.accept() {
                    Ok((socket, _)) => break socket,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "FFmpeg did not connect");
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("{error}"),
                }
            };
            socket.set_nonblocking(false).unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut request = BufReader::new(&mut socket);

            loop {
                let mut line = String::new();
                if request.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
            }

            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                media.len()
            )
            .unwrap();
            socket.write_all(&media).unwrap();
        });
        let options = SourceInputOptions {
            protocol_options: BTreeMap::from([("reconnect".into(), "0".into())]),
            ..Default::default()
        };
        let probe = crate::probe_media_with_options(&url, &options).unwrap();

        server.join().unwrap();
        assert!(!probe.video.is_empty());
    }

    #[test]
    fn playout_applies_demuxer_override_before_decoding() {
        use crate::{ClipPlaybackOptions, ClipResult, OutputConfig, Playout};

        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_sorted/DarkGray_00-00-10.mp4");
        let mut playout =
            Playout::open_parallel(OutputConfig::new(64, 64, 25, 48_000), 0.2).unwrap();
        let mut options = ClipPlaybackOptions {
            seek_seconds: Some(0.5),
            duration_seconds: Some(0.2),
            ..Default::default()
        };
        let path = path.to_str().unwrap();
        let normal = playout
            .play_clip(
                path,
                ClipPlaybackOptions {
                    seek_seconds: options.seek_seconds,
                    duration_seconds: options.duration_seconds,
                    ..Default::default()
                },
                &mut None,
            )
            .unwrap();

        assert_eq!(normal, ClipResult::Played);

        options
            .input_options
            .demuxer_options
            .insert("format".into(), "mpegts".into());
        let forced = playout.play_clip(path, options, &mut None).unwrap();

        assert!(matches!(forced, ClipResult::Fallback { .. }));
        playout.finish().unwrap();
    }

    #[test]
    fn configured_demuxer_options_are_consumed_when_probing_local_media() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests_assets/storage/media_sorted/Cyan_00-00-30.mp4");
        let options = SourceInputOptions {
            demuxer_options: BTreeMap::from([("probesize".into(), "1000000".into())]),
            ..Default::default()
        };
        let probe = crate::probe_media_with_options(path.to_str().unwrap(), &options).unwrap();

        assert!(!probe.video.is_empty());
    }
}
