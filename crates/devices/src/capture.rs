use std::time::Duration;

use anyhow::Result;
use ffmpeg_next::{Rational, frame};

use crate::DeviceBackend;

pub enum CapturedFrame {
    Video(i64, frame::Video),
    Audio(i64, frame::Audio),
}

/// Both tracks use the source's common clock, expressed in microseconds.
pub struct Capture(Backend);

enum Backend {
    #[cfg(feature = "ndi-output")]
    Ndi(Box<crate::ndi::capture::NdiCapture>),
    #[cfg(ffplayout_decklink)]
    DeckLink(crate::decklink::capture::DeckLinkCapture),
}

impl Capture {
    pub fn open(backend: DeviceBackend, _identifier: &str, _rate: Rational) -> Result<Self> {
        match backend {
            #[cfg(feature = "ndi-output")]
            DeviceBackend::Ndi => Ok(Self(Backend::Ndi(Box::new(
                crate::ndi::capture::NdiCapture::open(_identifier)?,
            )))),
            #[cfg(ffplayout_decklink)]
            DeviceBackend::DeckLink => Ok(Self(Backend::DeckLink(
                crate::decklink::capture::DeckLinkCapture::open(_identifier, _rate)?,
            ))),
            #[allow(unreachable_patterns)]
            _ => anyhow::bail!("capture backend is unavailable in this build"),
        }
    }

    pub fn receive(&mut self, _timeout: Duration) -> Result<Option<CapturedFrame>> {
        match &mut self.0 {
            #[cfg(feature = "ndi-output")]
            Backend::Ndi(input) => input.receive(_timeout),
            #[cfg(ffplayout_decklink)]
            Backend::DeckLink(input) => input.receive(_timeout),
            #[cfg(not(any(ffplayout_decklink, feature = "ndi-output")))]
            _ => unreachable!(),
        }
    }
}

#[cfg(any(feature = "ndi-output", ffplayout_decklink))]
pub(crate) fn packed_video<'a>(
    pixel: ffmpeg_next::format::Pixel,
    width: u32,
    height: u32,
    row_bytes: usize,
    rows: impl Iterator<Item = &'a [u8]>,
) -> Result<frame::Video> {
    anyhow::ensure!(
        (1..=4096).contains(&width) && (1..=2160).contains(&height),
        "unsupported capture dimensions {width}x{height}"
    );
    let mut frame = frame::Video::new(pixel, width, height);
    anyhow::ensure!(frame.planes() > 0, "could not allocate capture frame");
    let stride = frame.stride(0);
    anyhow::ensure!(stride >= row_bytes, "could not allocate capture frame");
    let mut rows = rows;
    for dst in frame.data_mut(0).chunks_mut(stride).take(height as usize) {
        let src = rows
            .next()
            .ok_or_else(|| anyhow::anyhow!("missing capture row"))?;
        anyhow::ensure!(src.len() >= row_bytes, "short capture row");
        dst[..row_bytes].copy_from_slice(&src[..row_bytes]);
    }

    Ok(frame)
}

pub fn discover(backend: DeviceBackend) -> Result<Vec<(String, String)>> {
    match backend {
        #[cfg(feature = "ndi-output")]
        DeviceBackend::Ndi => crate::ndi::capture::discover(),
        #[cfg(ffplayout_decklink)]
        DeviceBackend::DeckLink => crate::decklink::capture::discover(),
        #[allow(unreachable_patterns)]
        _ => anyhow::bail!("capture backend is unavailable in this build"),
    }
}

#[cfg(all(test, ffplayout_decklink))]
#[test]
#[ignore = "requires FFPLAYOUT_TEST_DECKLINK_INPUT and an active progressive SDI source"]
fn decklink_delivers_video_and_audio_on_one_clock() {
    let source = std::env::var("FFPLAYOUT_TEST_DECKLINK_INPUT").unwrap();
    check_source(DeviceBackend::DeckLink, &source);
}

#[cfg(all(test, feature = "ndi-output"))]
#[test]
#[ignore = "requires FFPLAYOUT_TEST_NDI_INPUT and an active NDI source"]
fn ndi_delivers_video_and_audio_on_one_clock() {
    let source = std::env::var("FFPLAYOUT_TEST_NDI_INPUT").unwrap();
    check_source(DeviceBackend::Ndi, &source);
}

#[cfg(all(test, any(ffplayout_decklink, feature = "ndi-output")))]
fn check_source(backend: DeviceBackend, source: &str) {
    use std::time::Instant;

    ffmpeg_next::init().unwrap();
    assert!(
        discover(backend)
            .unwrap()
            .iter()
            .any(|(id, name)| id == source || name == source)
    );
    let mut capture = Capture::open(backend, source, Rational(25, 1)).unwrap();
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut first_video = None;
    let mut first_audio = None;
    let mut last_video = None;
    while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
        match capture
            .receive(remaining.min(Duration::from_millis(100)))
            .unwrap()
        {
            Some(CapturedFrame::Video(pts, frame)) => {
                assert!(frame.width() > 0 && frame.height() > 0);
                assert!(last_video.is_none_or(|last| pts > last));
                first_video.get_or_insert(pts);
                last_video = Some(pts);
            }
            Some(CapturedFrame::Audio(pts, frame)) => {
                assert!(frame.samples() > 0);
                first_audio.get_or_insert(pts);
            }
            None => {}
        }
        if let (Some(video), Some(audio), Some(last)) = (first_video, first_audio, last_video)
            && last > video
        {
            assert!(
                video.abs_diff(audio) < 500_000,
                "{video} and {audio} use different clocks"
            );
            return;
        }
    }
    panic!("capture did not deliver both tracks");
}
