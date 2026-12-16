use std::{collections::BTreeMap, ffi::CString, ptr};

use anyhow::Context;
use ffmpeg_next::ffi;
use ffmpeg_next::{Dictionary, Error as FfmpegError, format};

/// Timeout for blocking network I/O (`rw_timeout` is in microseconds). Without
/// it a stalled TCP connection blocks the playout worker indefinitely; the
/// skip/abort flags are only checked between packets and never reach a thread
/// that is stuck inside a single read or write syscall.
const NETWORK_IO_TIMEOUT_US: &str = "10000000";

pub fn even(value: u32) -> u32 {
    value & !1
}

pub(crate) fn is_network_url(path: &str) -> bool {
    path.split_once("://")
        .is_some_and(|(scheme, _)| !scheme.eq_ignore_ascii_case("file"))
}

/// Returns whether an input URL is an unbounded live transport rather than a
/// seekable media resource. HTTP(S) deliberately remains excluded because it
/// may refer to either VOD or a live manifest and needs demuxer-level handling.
pub fn is_live_input(path: &str) -> bool {
    let Some((scheme, _)) = path.split_once("://") else {
        return false;
    };

    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "rtmp" | "rtmps" | "rtp" | "rtsp" | "srt" | "udp" | "tcp" | "rist"
    )
}

pub(crate) fn network_io_options() -> Dictionary<'static> {
    network_output_options(&BTreeMap::new())
}

/// Builds an AVIO option dictionary while retaining ownership of operational
/// timeouts. Validation happens before this function is called; setting the
/// timeout last also provides defence in depth against accidental overrides.
pub(crate) fn network_output_options(
    protocol_options: &BTreeMap<String, String>,
) -> Dictionary<'static> {
    let mut options = Dictionary::new();

    for (key, value) in protocol_options {
        options.set(key, value);
    }
    options.set("rw_timeout", NETWORK_IO_TIMEOUT_US);
    options
}

/// Default the UDP datagram payload to 1316 bytes, the size of seven
/// 188-byte MPEG-TS packets. FFmpeg's 1472-byte default can split TS packets
/// across datagrams. Explicit protocol options and URL overrides still apply.
fn resolved_output_options(
    path: &str,
    protocol_options: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut resolved = protocol_options.clone();

    if path
        .get(..6)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("udp://"))
        && !resolved.contains_key("pkt_size")
    {
        resolved.insert("pkt_size".to_string(), "1316".to_string());
    }

    resolved
}

/// Opens AVIO separately so unused user options are checked and every failure
/// frees both the output context and any opened connection.
#[cfg(test)]
pub(crate) fn open_network_output(
    path: &str,
    muxer: Option<&str>,
    options: &BTreeMap<String, String>,
) -> anyhow::Result<format::context::Output> {
    open_network_output_interruptible(path, muxer, options, None)
}

/// If supplied, the interrupt callback must remain valid until the output is dropped.
pub(crate) unsafe fn open_network_output_with_callback(
    path: &str,
    muxer: Option<&str>,
    options: &BTreeMap<String, String>,
    interrupt: ffi::AVIOInterruptCB,
) -> anyhow::Result<format::context::Output> {
    open_network_output_interruptible(path, muxer, options, Some(interrupt))
}

fn open_network_output_interruptible(
    path: &str,
    muxer: Option<&str>,
    options: &BTreeMap<String, String>,
    interrupt: Option<ffi::AVIOInterruptCB>,
) -> anyhow::Result<format::context::Output> {
    let options = &resolved_output_options(path, options);
    let path = CString::new(path)?;
    let muxer = muxer.map(CString::new).transpose()?;
    // Defence in depth for callers bypassing configuration validation.
    for (key, value) in options {
        CString::new(key.as_str())?;
        CString::new(value.as_str())?;
    }
    unsafe {
        let mut context = ptr::null_mut();
        let result = ffi::avformat_alloc_output_context2(
            &mut context,
            ptr::null_mut(),
            muxer.as_ref().map_or(ptr::null(), |v| v.as_ptr()),
            path.as_ptr(),
        );

        if result < 0 || context.is_null() {
            if !context.is_null() {
                ffi::avformat_free_context(context);
            }
            anyhow::bail!("failed to allocate network output context");
        }
        // From this point the RAII wrapper closes pb and frees the context,
        // including on an avio_open2 failure or unused-option error.
        let output = format::context::Output::wrap(context);
        if let Some(interrupt) = interrupt {
            (*context).interrupt_callback = interrupt;
        }
        // Connection runs before the first media write.
        let callback = interrupt
            .as_ref()
            .map_or(ptr::null(), |value| value as *const _);
        let mut dictionary = network_output_options(options).disown();
        let result = ffi::avio_open2(
            &mut (*context).pb,
            path.as_ptr(),
            ffi::AVIO_FLAG_WRITE,
            callback,
            &mut dictionary,
        );
        let remaining = Dictionary::own(dictionary);

        if result < 0 {
            return Err(FfmpegError::from(result).into());
        }

        let unused: Vec<_> = remaining
            .iter()
            .filter(|(key, _)| options.contains_key(*key))
            .map(|(key, _)| key)
            .collect();
        if !unused.is_empty() {
            anyhow::bail!("unused output protocol options: {}", unused.join(", "));
        }

        Ok(output)
    }
}

/// UDP and RTSP have their own receive timeout; `rw_timeout` alone does not
/// cover their input wait paths. Do not set this option on other protocols:
/// for RTMP, for example, `timeout` also enables listener mode.
pub(crate) fn network_input_options(path: &str) -> Dictionary<'static> {
    let mut options = network_io_options();

    if path.split_once("://").is_some_and(|(scheme, _)| {
        scheme.eq_ignore_ascii_case("udp") || scheme.eq_ignore_ascii_case("rtsp")
    }) {
        options.set("timeout", NETWORK_IO_TIMEOUT_US);
    }

    options
}

/// Opens a media input, applying a read timeout for network sources so a
/// stalled remote server cannot hang the playout thread forever.
pub(crate) fn open_media_input(path: &str) -> Result<format::context::Input, FfmpegError> {
    if is_network_url(path) {
        format::input_with_dictionary(&path, network_input_options(path))
    } else {
        format::input(&path)
    }
}

/// Playback-owned network inputs also observe restart while FFmpeg is blocked.
pub(crate) fn open_playback_input(
    path: &str,
    control: &crate::PlaybackControl,
) -> Result<format::context::Input, FfmpegError> {
    if !is_network_url(path) && !control.is_copy_input() {
        return open_media_input(path);
    }

    let options = if is_network_url(path) {
        network_input_options(path)
    } else {
        Dictionary::new()
    };
    let control = control.clone();

    format::input_with_interrupt_and_dictionary(
        &path,
        move || control.playback_input_interrupted(),
        options,
    )
}

pub(crate) fn open_configured_input<F, K>(
    url: &str,
    interrupt_callback: F,
    options: Dictionary,
    format_name: Option<&str>,
    required_options: impl IntoIterator<Item = K>,
    discover_stream_info: bool,
) -> anyhow::Result<format::context::Input>
where
    F: FnMut() -> bool + Send + 'static,
    K: AsRef<str>,
{
    let url = CString::new(url).context("input URL contains a null byte")?;
    let format_name = format_name
        .map(CString::new)
        .transpose()
        .context("input demuxer format contains a null byte")?;
    let input_format = format_name.as_ref().map_or(ptr::null_mut(), |name| unsafe {
        ffi::av_find_input_format(name.as_ptr()).cast_mut()
    });
    anyhow::ensure!(
        format_name.is_none() || !input_format.is_null(),
        "configured input demuxer is unavailable"
    );

    // Mirror ffmpeg-next's interrupt-aware input opening while allowing an
    // explicit AVInputFormat. Keep the guard alive inside the returned Input.
    unsafe {
        let mut context = ffi::avformat_alloc_context();
        anyhow::ensure!(!context.is_null(), "failed to allocate input context");
        let interrupt = ffmpeg_next::util::interrupt::new(Box::new(interrupt_callback));
        (*context).interrupt_callback = interrupt.interrupt;
        let mut raw_options = options.disown();
        let result =
            ffi::avformat_open_input(&mut context, url.as_ptr(), input_format, &mut raw_options);
        let unused = Dictionary::own(raw_options);

        if result < 0 {
            if !context.is_null() {
                ffi::avformat_close_input(&mut context);
            }

            return Err(ffmpeg_next::Error::from(result).into());
        }

        if let Some(name) = required_options
            .into_iter()
            .find(|name| unused.get(name.as_ref()).is_some())
        {
            ffi::avformat_close_input(&mut context);

            anyhow::bail!(
                "input option {:?} was not consumed by FFmpeg",
                name.as_ref()
            );
        }

        // Stream discovery may open decoders. Packet-only callers use demuxer
        // headers and packet parsers instead.
        if discover_stream_info {
            let result = ffi::avformat_find_stream_info(context, ptr::null_mut());

            if result < 0 {
                ffi::avformat_close_input(&mut context);

                return Err(ffmpeg_next::Error::from(result).into());
            }
        }

        Ok(format::context::Input::wrap_with_interrupt(
            context,
            interrupt.guard,
        ))
    }
}

#[cfg(test)]
mod tests {
    use std::{
        collections::BTreeMap,
        env,
        net::{TcpListener, UdpSocket},
        path::Path,
        process::Command,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    use ffmpeg_next::{Rescale, rescale};

    use super::{
        is_live_input, is_network_url, network_input_options, network_output_options,
        open_media_input, resolved_output_options,
    };

    #[test]
    fn playback_restart_interrupts_a_stalled_http_input() {
        use std::io::{ErrorKind, Read};

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/clip.mp4", listener.local_addr().unwrap());
        let control = crate::PlaybackControl::default();
        let input_control = control.clone();

        listener.set_nonblocking(true).unwrap();

        let input = thread::spawn(move || {
            super::open_playback_input(&url, &input_control)
                .err()
                .expect("stalled input must fail")
        });
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut peer = loop {
            match listener.accept() {
                Ok((peer, _)) => break peer,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "HTTP input did not connect");
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("{error}"),
            }
        };

        peer.set_nonblocking(false).unwrap();
        peer.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        peer.read_exact(&mut [0]).unwrap();

        let interrupted_at = Instant::now();

        control.restart_playout();
        assert_eq!(input.join().unwrap(), ffmpeg_next::Error::Exit);
        assert!(interrupted_at.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn input_receive_timeout_is_only_set_for_udp_and_rtsp() {
        for path in [
            "udp://127.0.0.1:5000",
            "UDP://239.1.1.2:5000",
            "rtsp://localhost/live",
            "RTSP://localhost/live",
        ] {
            let options = network_input_options(path);

            assert_eq!(options.get("timeout"), Some(super::NETWORK_IO_TIMEOUT_US));
            assert_eq!(
                options.get("rw_timeout"),
                Some(super::NETWORK_IO_TIMEOUT_US)
            );
        }

        for path in [
            "rtmp://localhost/live",
            "srt://localhost:5000",
            "http://localhost/video.ts",
            "https://localhost/video.ts",
        ] {
            let options = network_input_options(path);

            assert_eq!(options.get("timeout"), None);
            assert_eq!(
                options.get("rw_timeout"),
                Some(super::NETWORK_IO_TIMEOUT_US)
            );
        }
    }

    // Run blocking FFmpeg calls in a child so a regression cannot hang CI.
    fn run_timeout_test_in_child(test_name: &str, limit: Duration) -> bool {
        if env::var("FFPLAYOUT_TEST_TIMEOUT_CHILD").as_deref() == Ok(test_name) {
            return false;
        }

        let mut child = Command::new(env::current_exe().unwrap())
            .args(["--exact", test_name, "--nocapture"])
            .env("FFPLAYOUT_TEST_TIMEOUT_CHILD", test_name)
            .spawn()
            .unwrap();
        let deadline = Instant::now() + limit;

        loop {
            if let Some(status) = child.try_wait().unwrap() {
                assert!(status.success(), "timeout test failed: {test_name}");

                return true;
            }

            if Instant::now() >= deadline {
                child.kill().unwrap();
                child.wait().unwrap();
                panic!("timeout test exceeded its deadline: {test_name}");
            }

            thread::sleep(Duration::from_millis(50));
        }
    }

    fn check_silent_input_timeout(protocol: &str, test_name: &str) {
        if run_timeout_test_in_child(test_name, Duration::from_secs(25)) {
            return;
        }

        let (done, receiver) = mpsc::channel::<()>();
        let (url, server) = if protocol == "udp" {
            let reservation = UdpSocket::bind("127.0.0.1:0").unwrap();
            let address = reservation.local_addr().unwrap();

            drop(reservation);
            (format!("udp://{address}"), None)
        } else {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let address = listener.local_addr().unwrap();
            let server = thread::spawn(move || {
                let (_connection, _) = listener.accept().unwrap();

                let _ = receiver.recv_timeout(Duration::from_secs(20));
            });

            (format!("rtsp://{address}/silent"), Some(server))
        };
        let started = Instant::now();
        let result = open_media_input(&url);
        let elapsed = started.elapsed();

        drop(done);

        if let Some(server) = server {
            server.join().unwrap();
        }

        assert!(result.is_err(), "silent input unexpectedly opened");
        assert!(
            elapsed >= Duration::from_secs(8),
            "input failed before the receive timeout: {elapsed:?}"
        );
        assert!(
            elapsed < Duration::from_secs(20),
            "receive timeout took {elapsed:?}"
        );
    }

    #[test]
    fn silent_udp_input_times_out() {
        check_silent_input_timeout("udp", "utils::helper::tests::silent_udp_input_times_out");
    }

    #[test]
    fn silent_rtsp_input_times_out() {
        check_silent_input_timeout("rtsp", "utils::helper::tests::silent_rtsp_input_times_out");
    }

    #[test]
    fn udp_input_times_out_after_the_sender_stops() {
        if run_timeout_test_in_child(
            "utils::helper::tests::udp_input_times_out_after_the_sender_stops",
            Duration::from_secs(40),
        ) {
            return;
        }

        ffmpeg_next::init().unwrap();

        let reservation = UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        let url = format!("udp://{address}");
        let sender_url = url.clone();
        let (stop, stopped) = mpsc::channel::<()>();

        drop(reservation);

        let sender = thread::spawn(move || {
            let source = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests_assets/storage/media_mix/av_sync.mp4");
            let mut input = ffmpeg_next::format::input(&source).unwrap();
            let mut output =
                super::open_network_output(&sender_url, Some("mpegts"), &BTreeMap::new()).unwrap();

            for stream in input.streams() {
                let mut target = output.add_stream(ffmpeg_next::codec::Id::None).unwrap();

                target.set_parameters(stream.parameters());
                target.set_time_base(stream.time_base());
            }

            output.write_header().unwrap();

            let started = Instant::now();
            let mut origin = None;

            for (stream, mut packet) in input.packets() {
                let timestamp = packet
                    .dts()
                    .or(packet.pts())
                    .unwrap()
                    .rescale(stream.time_base(), rescale::TIME_BASE);
                let origin = *origin.get_or_insert(timestamp);
                let due = Duration::from_micros(timestamp.saturating_sub(origin).max(0) as u64);

                if stopped.recv_timeout(due.saturating_sub(started.elapsed()))
                    != Err(mpsc::RecvTimeoutError::Timeout)
                {
                    break;
                }

                packet.rescale_ts(
                    stream.time_base(),
                    output.stream(stream.index()).unwrap().time_base(),
                );
                packet.set_position(-1);
                packet.write_interleaved(&mut output).unwrap();
            }

            output.write_trailer().unwrap();
        });
        let mut input = open_media_input(&url).unwrap();

        for _ in 0..25 {
            let mut packet = ffmpeg_next::Packet::empty();

            packet.read(&mut input).unwrap();
            assert!(packet.size() > 0);
        }

        stop.send(()).unwrap();
        sender.join().unwrap();

        let started = Instant::now();
        let error = loop {
            let mut packet = ffmpeg_next::Packet::empty();

            if let Err(error) = packet.read(&mut input) {
                break error;
            }
        };
        let elapsed = started.elapsed();

        assert_ne!(error, ffmpeg_next::Error::Eof, "UDP silence is not an EOF");
        assert!(
            elapsed >= Duration::from_secs(8),
            "read failed too early: {elapsed:?}: {error}"
        );
        assert!(
            elapsed < Duration::from_secs(20),
            "read remained blocked: {elapsed:?}: {error}"
        );
        eprintln!("UDP input timed out after sender stopped: {elapsed:?}: {error}");
    }

    #[test]
    fn udp_open_consumes_packet_size_and_rejects_unused_options() {
        let receiver = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        receiver
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let url = format!("udp://{}", receiver.local_addr().unwrap());
        let url_override = format!("{url}?pkt_size=376");
        let data = [0x47u8; 2 * 1316];
        let mut packet = [0u8; 1472];

        for (destination, options, packet_size) in [
            (url.as_str(), BTreeMap::new(), 1316),
            (
                url.as_str(),
                BTreeMap::from([("pkt_size".to_string(), "188".to_string())]),
                188,
            ),
            (url_override.as_str(), BTreeMap::new(), 376),
        ] {
            let mut output =
                super::open_network_output(destination, Some("mpegts"), &options).unwrap();

            unsafe {
                let pb = (*output.as_mut_ptr()).pb;

                assert_eq!((*pb).max_packet_size, packet_size);
                ffmpeg_next::ffi::avio_write(pb, data.as_ptr(), packet_size * 2);
                ffmpeg_next::ffi::avio_flush(pb);
            }

            assert_eq!(receiver.recv(&mut packet).unwrap(), packet_size as usize);
            assert_eq!(receiver.recv(&mut packet).unwrap(), packet_size as usize);
        }

        for key in ["pkt_size ", "not_an_option"] {
            let options = BTreeMap::from([(key.to_string(), "188".to_string())]);
            let error = super::open_network_output(&url, Some("mpegts"), &options)
                .err()
                .expect("unused option must fail");
            assert!(error.to_string().contains("unused output protocol options"));
        }
    }

    #[test]
    fn srt_open_consumes_latency_and_delivers_data() {
        use ffmpeg_next::ffi;
        use std::{
            ffi::CString,
            ptr, thread,
            time::{Duration, Instant},
        };
        // Reserve an ephemeral loopback port until the listener thread starts.
        let reservation = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
        let address = reservation.local_addr().unwrap();
        let listener = thread::spawn(move || {
            let url = CString::new(format!("srt://{address}?mode=listener")).unwrap();
            let mut options = super::network_io_options();
            options.set("listen_timeout", "3000000");
            let mut options = unsafe { options.disown() };
            let mut pb = ptr::null_mut();
            drop(reservation);
            unsafe {
                let result = ffi::avio_open2(
                    &mut pb,
                    url.as_ptr(),
                    ffi::AVIO_FLAG_READ,
                    ptr::null(),
                    &mut options,
                );
                drop(ffmpeg_next::Dictionary::own(options));

                if result < 0 {
                    return Err(ffmpeg_next::Error::from(result));
                }

                let mut data = [0u8; 188];
                let result = ffi::avio_read(pb, data.as_mut_ptr(), data.len() as i32);
                ffi::avio_closep(&mut pb);

                if result < 0 {
                    return Err(ffmpeg_next::Error::from(result));
                }

                Ok((result, data))
            }
        });
        let options = BTreeMap::from([
            ("latency".to_string(), "20000".to_string()),
            ("connect_timeout".to_string(), "2000".to_string()),
        ]);
        let url = format!("srt://{address}");
        let deadline = Instant::now() + Duration::from_secs(2);
        let output = loop {
            let result = super::open_network_output(&url, Some("mpegts"), &options);

            if result.is_ok() || listener.is_finished() || Instant::now() >= deadline {
                break result;
            }

            // The caller can reach the port before the listener has bound it.
            thread::sleep(Duration::from_millis(50));
        };

        if let Ok(mut output) = output {
            unsafe {
                let data = [0x47u8; 188];
                let pb = (*output.as_mut_ptr()).pb;
                ffi::avio_write(pb, data.as_ptr(), data.len() as i32);
                ffi::avio_flush(pb);
            }
            // Keep the connection alive until the peer has received the data.
            assert_eq!(listener.join().unwrap().unwrap(), (188, [0x47u8; 188]));
        } else {
            let _ = listener.join();
            panic!("SRT output failed to open: {:?}", output.err());
        }
    }

    #[test]
    fn output_options_merge_user_values_with_enforced_timeout() {
        let options = network_output_options(&BTreeMap::from([
            ("latency".to_string(), "2000000".to_string()),
            ("rw_timeout".to_string(), "0".to_string()),
        ]));

        assert_eq!(options.get("latency"), Some("2000000"));
        assert_eq!(options.get("rw_timeout"), Some("10000000"));
    }

    #[test]
    fn udp_outputs_default_to_mtu_sized_packets() {
        let resolved = resolved_output_options("udp://127.0.0.1:5000", &BTreeMap::new());
        assert_eq!(resolved.get("pkt_size").map(String::as_str), Some("1316"));

        let custom = resolved_output_options(
            "udp://239.0.0.1:1234",
            &BTreeMap::from([("pkt_size".to_string(), "188".to_string())]),
        );
        assert_eq!(custom.get("pkt_size").map(String::as_str), Some("188"));

        let other = resolved_output_options("rtmp://127.0.0.1/live/stream", &BTreeMap::new());
        assert!(!other.contains_key("pkt_size"));
    }

    #[test]
    fn classifies_network_urls() {
        assert!(is_network_url("rtmp://example.com/live/stream"));
        assert!(is_network_url("http://example.com/video.mp4"));
        assert!(!is_network_url("/var/lib/media/clip.mp4"));
        assert!(!is_network_url("file:///var/lib/media/clip.mp4"));
        assert!(!is_network_url("clip.mp4"));
    }

    #[test]
    fn identifies_unseekable_live_input_transports() {
        for input in [
            "rtmp://example.com/live/stream",
            "rtmps://example.com/live/stream",
            "rtsp://example.com/live",
            "rtp://239.0.0.1:5004",
            "srt://example.com:9000",
            "udp://239.0.0.1:1234",
            "tcp://example.com:9000",
            "rist://example.com:8193",
        ] {
            assert!(is_live_input(input), "{input}");
        }
        assert!(!is_live_input("https://example.com/vod.mp4"));
        assert!(!is_live_input("/var/lib/media/clip.mp4"));
    }
}
