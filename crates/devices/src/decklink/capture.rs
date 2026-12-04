use std::{
    ffi::{CStr, CString, c_char, c_void},
    ptr::{self, NonNull},
    sync::mpsc::{self, Receiver, SyncSender},
    time::Duration,
};

use anyhow::{Context, Result};
use ffmpeg_next::{
    ChannelLayout, Rational,
    format::{Pixel, Sample, sample::Type},
    frame,
};

use crate::{
    DECKLINK_MODES,
    capture::{CapturedFrame, packed_video},
};

unsafe extern "C" {
    fn ff_decklink_capture_open(
        path: *const c_char,
        identifier: *const c_char,
        mode: u32,
        context: *const c_void,
        frame: extern "C" fn(*const c_void, i32, i64, *const u8, i32, i32),
        handle: *mut *mut c_void,
    ) -> *const c_char;
    fn ff_decklink_capture_close(handle: *mut c_void);
}

pub(crate) struct DeckLinkCapture {
    handle: NonNull<c_void>,
    _context: Box<SyncSender<CapturedFrame>>,
    receiver: Receiver<CapturedFrame>,
}

impl DeckLinkCapture {
    pub(crate) fn open(identifier: &str, rate: Rational) -> Result<Self> {
        let (_, mode) = DECKLINK_MODES
            .iter()
            .find(|(fps, _)| *fps == rate)
            .context("DeckLink capture requires a supported progressive 1080 SDI frame rate")?;
        let path = super::runtime_path()?;
        let identifier = CString::new(identifier)?;
        let (sender, receiver) = mpsc::sync_channel(12);
        let context = Box::new(sender);
        let mut handle = ptr::null_mut();
        // SAFETY: strings live through the call and the callback context is pinned
        // by the box until close has detached the callback.
        super::check(unsafe {
            ff_decklink_capture_open(
                path.as_deref().map_or(ptr::null(), CStr::as_ptr),
                identifier.as_ptr(),
                *mode,
                ptr::from_ref(context.as_ref()).cast(),
                capture_frame,
                &mut handle,
            )
        })?;

        Ok(Self {
            handle: NonNull::new(handle).context("missing DeckLink capture handle")?,
            _context: context,
            receiver,
        })
    }

    pub(crate) fn receive(&self, timeout: Duration) -> Result<Option<CapturedFrame>> {
        match self.receiver.recv_timeout(timeout) {
            Ok(frame) => Ok(Some(frame)),
            Err(mpsc::RecvTimeoutError::Timeout) => Ok(None),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for DeckLinkCapture {
    fn drop(&mut self) {
        // SAFETY: this handle is owned by this receiver and closed on the COM opening thread.
        unsafe { ff_decklink_capture_close(self.handle.as_ptr()) };
    }
}

extern "C" fn capture_frame(
    context: *const c_void,
    kind: i32,
    pts: i64,
    data: *const u8,
    size: i32,
    height: i32,
) {
    // SAFETY: the C++ bridge keeps the callback attached only while the context
    // is alive and holds the SDK buffer readable for the duration of this call.
    let sender = unsafe { &*context.cast::<SyncSender<CapturedFrame>>() };
    let frame = if kind == 0 {
        let bytes = unsafe { std::slice::from_raw_parts(data, size as usize * height as usize) };
        let Ok(frame) = packed_video(
            Pixel::UYVY422,
            1920,
            height as u32,
            3840,
            bytes.chunks_exact(size as usize),
        ) else {
            return;
        };
        CapturedFrame::Video(pts, frame)
    } else {
        let mut frame = frame::Audio::new(
            Sample::I16(Type::Packed),
            size as usize,
            ChannelLayout::STEREO,
        );
        if frame.planes() == 0 {
            return;
        }
        frame.set_rate(48_000);
        let bytes = unsafe { std::slice::from_raw_parts(data, size as usize * 4) };
        let Some(target) = frame.data_mut(0).get_mut(..bytes.len()) else {
            return;
        };
        target.copy_from_slice(bytes);
        CapturedFrame::Audio(pts, frame)
    };
    let _ = sender.try_send(frame);
}

pub(crate) fn discover() -> Result<Vec<(String, String)>> {
    unsafe extern "C" {
        fn ff_decklink_capture_devices(
            path: *const c_char,
            context: *mut c_void,
            callback: extern "C" fn(*mut c_void, *const c_char, *const c_char),
        ) -> *const c_char;
    }

    extern "C" fn device(context: *mut c_void, id: *const c_char, name: *const c_char) {
        // SAFETY: the synchronous enumeration supplies the vector and valid SDK strings.
        unsafe {
            let devices = &mut *context.cast::<Vec<(String, String)>>();
            devices.push((
                CStr::from_ptr(id).to_string_lossy().into_owned(),
                CStr::from_ptr(name).to_string_lossy().into_owned(),
            ));
        }
    }

    let path = super::runtime_path()?;
    let mut devices = Vec::new();
    // SAFETY: all pointers remain valid through the synchronous enumeration.
    super::check(unsafe {
        ff_decklink_capture_devices(
            path.as_deref().map_or(ptr::null(), CStr::as_ptr),
            ptr::from_mut(&mut devices).cast(),
            device,
        )
    })?;
    Ok(devices)
}
