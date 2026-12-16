use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use ff_engine::{
    AsyncPlayout, ClipPlaybackOptions, EncodedFrame, EncodedStream, HlsSubtitle, HlsVariant,
    OutputConfig, OutputDestination, OutputEndpoint, OutputTarget, PacketSink, Playout, StreamType,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
};

type Uploads = Arc<Mutex<Vec<(String, Vec<u8>)>>>;
type Published = Arc<Mutex<HashMap<String, Vec<u8>>>>;

// Record the complete HTTP body before attempting to respond.
async fn receive(
    stream: TcpStream,
    uploads: Uploads,
    published: Option<Published>,
    reject: impl FnOnce(&str, &[(String, Vec<u8>)]) -> bool,
) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    let mut line = String::new();

    stream.read_line(&mut line).await?;
    let mut request = line.split_whitespace();
    let get = request.next() == Some("GET");
    let Some(path) = request.next().map(str::to_owned) else {
        return Ok(());
    };
    let mut content_length = 0;
    let mut chunked = false;

    loop {
        line.clear();
        if stream.read_line(&mut line).await? == 0 || line == "\r\n" {
            break;
        }
        let lower = line.to_ascii_lowercase();

        if let Some(value) = lower.strip_prefix("content-length:") {
            content_length = value.trim().parse().unwrap();
        }
        chunked |= lower.trim() == "transfer-encoding: chunked";
    }

    if get {
        let body = published
            .as_ref()
            .and_then(|files| files.lock().unwrap().get(&path).cloned());
        let status = match (&body, &published) {
            (Some(_), _) => "200 OK",
            (None, Some(_)) => "404 Not Found",
            (None, None) => "405 Method Not Allowed",
        };
        let body = body.unwrap_or_default();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );

        stream.write_all(response.as_bytes()).await?;
        return stream.write_all(&body).await;
    }

    let mut body = Vec::new();
    if chunked {
        loop {
            line.clear();
            stream.read_line(&mut line).await?;
            let size = usize::from_str_radix(line.trim(), 16).unwrap();

            if size == 0 {
                stream.read_exact(&mut [0; 2]).await?;
                break;
            }

            let start = body.len();
            body.resize(start + size, 0);
            stream.read_exact(&mut body[start..]).await?;
            stream.read_exact(&mut [0; 2]).await?;
        }
    } else {
        body.resize(content_length, 0);
        stream.read_exact(&mut body).await?;
    }

    let reject = {
        let mut uploads = uploads.lock().unwrap();
        let reject = reject(&path, &uploads);

        if !reject && let Some(published) = &published {
            published.lock().unwrap().insert(path.clone(), body.clone());
        }
        uploads.push((path, body));
        reject
    };
    let status = if reject {
        "503 Service Unavailable"
    } else {
        "204 No Content"
    };
    let response = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");

    stream.write_all(response.as_bytes()).await
}

async fn origin(
    uploads: Uploads,
    reject: impl Fn(&str, &[(String, Vec<u8>)]) -> bool + Clone + Send + 'static,
) -> (String, tokio::task::JoinHandle<()>) {
    test_origin(uploads, None, reject).await
}

async fn test_origin(
    uploads: Uploads,
    published: Option<Published>,
    reject: impl Fn(&str, &[(String, Vec<u8>)]) -> bool + Clone + Send + 'static,
) -> (String, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(receive(
                stream,
                uploads.clone(),
                published.clone(),
                reject.clone(),
            ));
        }
    });

    (address, task)
}

fn uploaded_media(files: &[(String, Vec<u8>)], layout: &str, name: &str, extension: &str) -> bool {
    let path = format!("/{layout}/{name}.m3u8");
    let Some((_, playlist)) = files.iter().rfind(|(uri, _)| *uri == path) else {
        return false;
    };
    let playlist = std::str::from_utf8(playlist).unwrap();
    let mut segments = playlist
        .lines()
        .filter(|line| line.ends_with(extension))
        .peekable();

    let received = |name| {
        let path = format!("/{layout}/{name}");

        files
            .iter()
            .any(|(uri, body)| *uri == path && !body.is_empty())
    };
    let initialization = playlist
        .lines()
        .filter_map(|line| line.strip_prefix("#EXT-X-MAP:URI=\"")?.strip_suffix('"'));

    segments.peek().is_some() && segments.all(received) && initialization.into_iter().all(received)
}

fn master_media_uris(body: &[u8]) -> Vec<&str> {
    std::str::from_utf8(body)
        .unwrap()
        .lines()
        .filter_map(|line| {
            if line.starts_with("#EXT-X-MEDIA:") {
                line.split_once(",URI=\"")?.1.strip_suffix('"')
            } else {
                (!line.starts_with('#') && line.ends_with(".m3u8")).then_some(line)
            }
        })
        .collect()
}

#[test]
fn legacy_hls_rejects_an_http_target() {
    for packager in [None, Some("ffmpeg")] {
        let mut config = OutputConfig::new(160, 90, 25, 48_000);

        if let Some(packager) = packager {
            config
                .muxer_options
                .insert("ffplayout_packager".into(), packager.into());
        }

        let opened = Playout::open_hls(
            "http://127.0.0.1:1/live/stream.m3u8",
            config,
            1.0,
            &[],
            None,
            1,
            3,
        );

        assert!(
            matches!(opened, Err(error) if error.to_string().contains("requires the native HLS packager"))
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_packager_puts_hls_segments_and_playlists_directly() {
    let uploads = Uploads::default();
    let (origin, server) = origin(uploads.clone(), |path, _| {
        path.starts_with("/reject-") && path.ends_with(".ts")
    })
    .await;
    let mut before_restart = None;

    for (layout, fragmented) in [
        ("native-ts", false),
        ("native-fmp4", true),
        ("native-restart", false),
        ("native-restart", false),
        ("reject-native", false),
    ] {
        let path = format!("{origin}/{layout}/stream.m3u8");

        let stream_manifest = format!("/{layout}/stream.m3u8");
        let previous_uploads = uploads.lock().unwrap().len();
        let result = tokio::task::spawn_blocking(move || {
            let mut config = OutputConfig::new(160, 90, 25, 48_000);
            let mut variants = Vec::new();

            config
                .video_options
                .insert("preset".into(), "ultrafast".into());
            config
                .muxer_options
                .insert("ffplayout_packager".into(), "native".into());
            if fragmented {
                config
                    .muxer_options
                    .insert("hls_segment_type".into(), "fmp4".into());
                config
                    .muxer_options
                    .insert("hls_shared_audio".into(), "1".into());

                for name in ["base", "low"] {
                    variants.push(HlsVariant {
                        name: name.into(),
                        width: 160,
                        height: 90,
                        video_bitrate: 256_000,
                        audio_bitrate: 96_000,
                        format: Default::default(),
                    });
                }
            }

            let subtitle = fragmented.then(|| HlsSubtitle {
                name: "Captions".into(),
                language: "en".into(),
                default: true,
            });
            let mut playout =
                Playout::open_hls(&path, config, 1.0, &variants, subtitle, 1, 3).unwrap();

            playout.play_clip(
                "",
                ClipPlaybackOptions {
                    duration_seconds: Some(if layout == "native-restart" { 4.2 } else { 1.2 }),
                    ..Default::default()
                },
                &mut None,
            )?;
            playout.finish()
        })
        .await
        .unwrap();
        if layout.starts_with("reject-") {
            let error = result.unwrap_err();
            let received = uploads.lock().unwrap();

            assert!(format!("{error:#}").contains("503"), "{error:#}");
            assert!(
                received
                    .iter()
                    .any(|(uri, body)| uri.starts_with(&format!("/{layout}/"))
                        && uri.ends_with(".ts")
                        && !body.is_empty())
            );
            assert!(!received.iter().any(|(uri, _)| uri == &stream_manifest));
            continue;
        }
        result.unwrap();

        if layout == "native-restart" {
            let received = uploads.lock().unwrap();
            let sequences: Vec<u64> = received[previous_uploads..]
                .iter()
                .filter(|(uri, _)| uri == &stream_manifest)
                .map(|(_, body)| {
                    std::str::from_utf8(body)
                        .unwrap()
                        .lines()
                        .find_map(|line| line.strip_prefix("#EXT-X-DISCONTINUITY-SEQUENCE:"))
                        .unwrap()
                        .parse()
                        .unwrap()
                })
                .collect();

            if let Some(previous) = before_restart {
                assert!(sequences[0] > previous, "{sequences:?} after {previous}");
            } else {
                assert!(sequences.last().unwrap() > &sequences[0]);
                before_restart = sequences.last().copied();
            }
        }

        let received = uploads.lock().unwrap();
        let files = &received[previous_uploads..];

        if fragmented {
            let (master, (_, body)) = files
                .iter()
                .enumerate()
                .find(|(_, (uri, _))| uri == "/native-fmp4/master.m3u8")
                .unwrap();
            let media = master_media_uris(body);

            assert_eq!(media.len(), 4);
            for rendition in ["base", "low", "audio", "base_vtt"] {
                let playlist = media
                    .iter()
                    .find(|uri| uri.starts_with(&format!("{rendition}-")))
                    .unwrap();
                let extension = if rendition == "base_vtt" {
                    ".vtt"
                } else {
                    ".m4s"
                };

                assert!(uploaded_media(
                    &files[..master],
                    layout,
                    playlist.strip_suffix(".m3u8").unwrap(),
                    extension
                ));
            }
            assert!(files[..master].iter().any(|(uri, body)| {
                uri.starts_with("/native-fmp4/")
                    && uri.ends_with(".init.mp4")
                    && body.get(4..8) == Some(b"ftyp")
            }));
        } else {
            assert!(uploaded_media(files, layout, "stream", ".ts"));
        }
    }

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn failed_replacement_playlist_keeps_the_previous_master_and_renditions() {
    let uploads = Uploads::default();
    let reject_video = Arc::new(AtomicBool::new(false));
    let reject_at_origin = reject_video.clone();
    let (address, server) = origin(uploads.clone(), move |path, _| {
        reject_at_origin.load(Ordering::Relaxed)
            && path.starts_with("/live/base-")
            && path.ends_with(".m3u8")
    })
    .await;
    let mut previous_uploads = 0;
    let mut previous_uris = Vec::new();

    for rejected in [false, true, false] {
        reject_video.store(rejected, Ordering::Relaxed);
        let playlist = format!("{address}/live/base.m3u8");
        let result = tokio::task::spawn_blocking(move || {
            let mut cfg = OutputConfig::new(160, 90, 25, 48_000);
            cfg.muxer_options
                .insert("ffplayout_packager".into(), "native".into());
            cfg.muxer_options
                .insert("hls_shared_audio".into(), "1".into());
            cfg.video_options
                .insert("preset".into(), "ultrafast".into());
            let variant = HlsVariant {
                name: "base".into(),
                width: 160,
                height: 90,
                video_bitrate: 256_000,
                audio_bitrate: 96_000,
                format: Default::default(),
            };
            let mut playout =
                Playout::open_hls(&playlist, cfg, 1.0, &[variant], None, 1, 3).unwrap();

            playout.play_clip(
                "",
                ClipPlaybackOptions {
                    duration_seconds: Some(1.2),
                    ..Default::default()
                },
                &mut None,
            )?;
            playout.finish()
        })
        .await
        .unwrap();

        let received = uploads.lock().unwrap();
        let current = &received[previous_uploads..];
        let mut masters = current.iter().filter(|(uri, _)| uri == "/live/master.m3u8");

        if rejected {
            assert!(format!("{:#}", result.unwrap_err()).contains("503"));
            assert_eq!(masters.count(), 0);
            assert!(
                current
                    .iter()
                    .any(|(uri, _)| uri.starts_with("/live/audio-") && uri.ends_with(".m3u8"))
            );
            assert!(current.iter().all(|(uri, _)| !previous_uris.contains(uri)));
        } else {
            result.unwrap();
            let (_, master) = masters.next_back().unwrap();
            let uris = master_media_uris(master)
                .into_iter()
                .map(|name| format!("/live/{name}"))
                .collect::<Vec<_>>();

            assert_eq!(uris.len(), 2);
            assert!(uris.iter().all(|uri| !previous_uris.contains(uri)));
            assert!(
                uris.iter()
                    .all(|uri| current.iter().any(|(path, _)| path == uri))
            );
            previous_uris = uris;
        }
        previous_uploads = received.len();
    }

    server.abort();
}

fn media_sequence(playlist: &str) -> u64 {
    playlist
        .lines()
        .find_map(|line| line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:"))
        .unwrap()
        .parse()
        .unwrap()
}

#[derive(Clone, Debug, Default)]
struct VideoProbe(Arc<Mutex<Vec<i64>>>);

impl OutputEndpoint for VideoProbe {
    fn connect_packets(&self, _: &[EncodedStream]) -> anyhow::Result<Box<dyn PacketSink>> {
        Ok(Box::new(self.clone()))
    }
}

impl PacketSink for VideoProbe {
    fn write(&mut self, frame: EncodedFrame<'_>) -> anyhow::Result<()> {
        if frame.stream == 0 {
            self.0.lock().unwrap().push(frame.pts_us);
        }

        Ok(())
    }

    fn finish(&mut self) -> anyhow::Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn parallel_hls_upload_recovers_without_interrupting_another_destination() {
    let uploads = Uploads::default();
    let reject_segments = Arc::new(AtomicBool::new(true));
    let reject_on_server = reject_segments.clone();
    let (address, server) = origin(uploads.clone(), move |path, files| {
        reject_on_server.load(Ordering::Relaxed)
            && path.ends_with(".ts")
            && files.iter().any(|(uri, _)| uri == "/native/stream.m3u8")
    })
    .await;
    let mut config = OutputConfig::new(160, 90, 25, 48_000);
    let status = config.output_status.clone();
    let continuous = VideoProbe::default();

    config
        .video_options
        .insert("preset".into(), "ultrafast".into());
    config
        .video_options
        .insert("tune".into(), "zerolatency".into());

    let mut healthy = config.clone();

    healthy.stream_type = StreamType::Custom;
    healthy.stream_endpoint = Some(Arc::new(continuous.clone()));
    let mut hls = config.clone();

    hls.encoding_source = Some((1, 0));
    hls.muxer_options
        .insert("ffplayout_packager".into(), "native".into());
    config.destinations = vec![
        OutputDestination {
            id: 1,
            config: healthy,
            target: OutputTarget::Stream { url: String::new() },
        },
        OutputDestination {
            id: 2,
            config: hls,
            target: OutputTarget::Hls {
                playlist: format!("{address}/native/stream.m3u8"),
                variants: Vec::new(),
                subtitle: None,
                segment_seconds: 1,
                list_size: 3,
            },
        },
    ];
    let auth_error = "HLS credential variable names must start with FFPLAYOUT_HLS_1_";
    let mut invalid_auth = config.destinations[1].clone();

    invalid_auth.id = 3;
    invalid_auth.config.hls_http_auth = Err(auth_error.into());
    if let OutputTarget::Hls { playlist, .. } = &mut invalid_auth.target {
        *playlist = "https://127.0.0.1:1/other/stream.m3u8".into();
    }
    config.destinations.push(invalid_auth);

    let playout = AsyncPlayout::open_parallel(config, 1.0).await.unwrap();
    playout
        .play_clip(
            "",
            ClipPlaybackOptions {
                duration_seconds: Some(0.4),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert!(uploads.lock().unwrap().is_empty());
    assert_ne!(
        status.snapshot().get(&2).map(|state| state.phase),
        Some("running")
    );

    let play = || {
        playout.play_clip(
            "",
            ClipPlaybackOptions {
                duration_seconds: Some(1.0),
                ..Default::default()
            },
        )
    };

    tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            play().await.unwrap();

            let states = status.snapshot();
            if states
                .get(&2)
                .and_then(|state| state.error.as_deref())
                .is_some_and(|error| error.contains("503"))
                && states
                    .get(&3)
                    .and_then(|state| state.error.as_deref())
                    .is_some_and(|error| error.contains(auth_error))
            {
                break;
            }
        }
    })
    .await
    .expect("the HLS worker should report the failed segment PUT");

    let (refused, previous) = {
        let files = uploads.lock().unwrap();
        let manifests: Vec<_> = files
            .iter()
            .filter(|(uri, _)| uri == "/native/stream.m3u8")
            .collect();
        let refused = files.last().unwrap().0.clone();

        assert_eq!(manifests.len(), 1, "the last good playlist was replaced");
        assert!(uploaded_media(&files, "native", "stream", ".ts"));
        assert!(refused.ends_with(".ts"));

        (
            refused,
            media_sequence(std::str::from_utf8(&manifests[0].1).unwrap()),
        )
    };
    let count_at_failure = continuous.0.lock().unwrap().len();

    tokio::time::timeout(Duration::from_secs(3), async {
        while continuous.0.lock().unwrap().len() <= count_at_failure {
            play().await.unwrap();
        }
    })
    .await
    .expect("the healthy output should deliver video during the outage");
    reject_segments.store(false, Ordering::Relaxed);

    tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            play().await.unwrap();

            let recovered = {
                let files = uploads.lock().unwrap();

                let playlist = files
                    .iter()
                    .filter(|(uri, _)| uri == "/native/stream.m3u8")
                    .map(|(_, body)| std::str::from_utf8(body).unwrap())
                    .find(|playlist| media_sequence(playlist) > previous);

                playlist.is_some_and(|playlist| {
                    assert!(playlist.lines().any(|line| line == "#EXT-X-DISCONTINUITY"));
                    assert!(!playlist.contains(refused.rsplit('/').next().unwrap()));
                    assert_eq!(files.iter().filter(|(uri, _)| uri == &refused).count(), 1);
                    uploaded_media(&files, "native", "stream", ".ts")
                })
            };

            if recovered {
                break;
            }
        }
    })
    .await
    .expect("the HLS output should reconnect through normal retry");

    playout.finish().await.unwrap();
    server.abort();

    let pts = continuous.0.lock().unwrap();

    assert!(pts.windows(2).all(|pair| pair[1] - pair[0] == 40_000));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_resume_preserves_media_urls_and_appends_to_the_published_window() {
    let uploads = Uploads::default();
    let published = Published::default();
    let (address, server) =
        test_origin(uploads.clone(), Some(published.clone()), |_, _| false).await;

    for fragmented in [false, true] {
        let directory = if fragmented { "fmp4" } else { "ts" };
        let mut previous: HashMap<String, String> = HashMap::new();

        for _ in 0..2 {
            let path = format!("{address}/{directory}/base.m3u8");

            let child = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "remote_resume_subprocess"])
                .env("FFPLAYOUT_TEST_HLS_RESUME_URL", path)
                .env(
                    "FFPLAYOUT_TEST_HLS_RESUME_FMP4",
                    if fragmented { "1" } else { "0" },
                )
                .output()
                .await
                .unwrap();

            assert!(
                child.status.success(),
                "{}",
                String::from_utf8_lossy(&child.stdout)
            );

            let files = published.lock().unwrap();
            let uris = if fragmented {
                master_media_uris(&files["/fmp4/master.m3u8"])
            } else {
                vec!["base.m3u8"]
            };
            assert_eq!(uris.len(), if fragmented { 4 } else { 1 });
            let current: HashMap<_, _> = uris
                .into_iter()
                .map(|name| {
                    let uri = format!("/{directory}/{name}");
                    let body = std::str::from_utf8(&files[&uri]).unwrap();

                    (uri, body.to_owned())
                })
                .collect();

            for (name, old) in &previous {
                let current = &current[name];
                let entries = |text: &str| {
                    text.lines()
                        .filter(|line| !line.is_empty() && !line.starts_with('#'))
                        .map(str::to_owned)
                        .collect::<Vec<_>>()
                };
                let previous_entries = entries(old);
                let current_entries = entries(current);

                assert_eq!(media_sequence(old), media_sequence(current));
                assert!(current_entries.starts_with(&previous_entries));
                assert!(current_entries.len() > previous_entries.len());
                assert_eq!(
                    current
                        .lines()
                        .filter(|line| *line == "#EXT-X-DISCONTINUITY")
                        .count(),
                    2
                );
            }
            previous = current;
        }
    }

    server.abort();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_resume_replaces_unreadable_playlists() {
    let uploads = Uploads::default();
    let published = Published::default();
    let (address, server) =
        test_origin(uploads.clone(), Some(published.clone()), |_, _| false).await;

    for (directory, body) in [
        ("invalid-utf8", b"#EXTM3U\n\xff".to_vec()),
        ("oversized", vec![b'x'; 4 * 1024 * 1024 + 1]),
    ] {
        let playlist = format!("/{directory}/base.m3u8");
        let target = format!("{address}{playlist}");

        published.lock().unwrap().insert(playlist, body);
        tokio::task::spawn_blocking(move || publish_resume_window(&target, false))
            .await
            .unwrap();

        assert!(uploaded_media(
            &uploads.lock().unwrap(),
            directory,
            "base",
            ".ts"
        ));
    }

    server.abort();
}

#[test]
fn remote_resume_subprocess() {
    let Ok(path) = std::env::var("FFPLAYOUT_TEST_HLS_RESUME_URL") else {
        return;
    };
    let fragmented = std::env::var("FFPLAYOUT_TEST_HLS_RESUME_FMP4").as_deref() == Ok("1");

    publish_resume_window(&path, fragmented);
}

fn publish_resume_window(path: &str, fragmented: bool) {
    let mut config = OutputConfig::new(160, 90, 25, 48_000);
    let mut variants = Vec::new();

    config
        .muxer_options
        .insert("ffplayout_packager".into(), "native".into());
    config
        .video_options
        .insert("preset".into(), "ultrafast".into());
    if fragmented {
        config
            .muxer_options
            .insert("hls_segment_type".into(), "fmp4".into());
        config
            .muxer_options
            .insert("hls_shared_audio".into(), "1".into());
        variants.extend(["base", "low"].map(|name| HlsVariant {
            name: name.into(),
            width: 160,
            height: 90,
            video_bitrate: 256_000,
            audio_bitrate: 96_000,
            format: Default::default(),
        }));
    }

    let subtitle = fragmented.then(|| HlsSubtitle {
        name: "Captions".into(),
        language: "en".into(),
        default: true,
    });
    let mut playout = Playout::open_hls(path, config, 1.0, &variants, subtitle, 1, 6).unwrap();

    playout
        .play_clip(
            "",
            ClipPlaybackOptions {
                duration_seconds: Some(1.2),
                ..Default::default()
            },
            &mut None,
        )
        .unwrap();
    playout.finish().unwrap();
}
