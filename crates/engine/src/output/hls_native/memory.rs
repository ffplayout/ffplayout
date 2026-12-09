use std::{ffi::CStr, ptr, slice};

use anyhow::{Result, ensure};
use bytes::Bytes;
use ffmpeg_next::{ffi, format};

use crate::utils::ffmpeg::unopened_output;

pub(super) struct MemoryOutput {
    pub output: format::context::Output,
}

impl MemoryOutput {
    pub fn new(format: &CStr) -> Result<Self> {
        let mut output = unopened_output("", format)?;

        // SAFETY: the exclusively owned context has an empty pb field.
        let result = unsafe { ffi::avio_open_dyn_buf(&mut (*output.as_mut_ptr()).pb) };

        if result < 0 {
            return Err(ffmpeg_next::Error::from(result).into());
        }

        Ok(Self { output })
    }

    pub fn finish(mut self) -> Result<Bytes> {
        // SAFETY: this wrapper owns the live dynamic AVIO context.
        unsafe {
            take_buffer(std::mem::replace(
                &mut (*self.output.as_mut_ptr()).pb,
                ptr::null_mut(),
            ))
        }
    }
}

/// Detach the bytes and release the dynamic AVIO context opened by FFmpeg.
/// The caller must exclusively own pb and clear every owning pointer to it.
unsafe fn take_buffer(pb: *mut ffi::AVIOContext) -> Result<Bytes> {
    let mut bytes = ptr::null_mut();
    // SAFETY: the caller transferred exclusive ownership of the dynamic context.
    let error = unsafe { (*pb).error };
    let length = unsafe { ffi::avio_close_dyn_buf(pb, &mut bytes) };
    let buffer = Buffer {
        bytes,
        length: usize::try_from(length).unwrap_or_default(),
    };

    if error < 0 {
        return Err(ffmpeg_next::Error::from(error).into());
    }
    ensure!(
        length > 0 && !buffer.bytes.is_null(),
        "empty or failed HLS resource"
    );

    Ok(Bytes::from_owner(buffer))
}

impl Drop for MemoryOutput {
    fn drop(&mut self) {
        // SAFETY: this wrapper owns pb until finish takes it.
        unsafe {
            let pb = std::mem::replace(&mut (*self.output.as_mut_ptr()).pb, ptr::null_mut());
            if !pb.is_null() {
                let _ = take_buffer(pb);
            }
        }
    }
}

struct Buffer {
    bytes: *mut u8,
    length: usize,
}

// SAFETY: after avio_close_dyn_buf, this owner has exclusive responsibility
// for the allocation. Its bytes are immutable and av_free is thread-safe.
unsafe impl Send for Buffer {}

impl AsRef<[u8]> for Buffer {
    fn as_ref(&self) -> &[u8] {
        // SAFETY: only non-null successful buffers are converted to Bytes.
        unsafe { slice::from_raw_parts(self.bytes, self.length) }
    }
}

impl Drop for Buffer {
    fn drop(&mut self) {
        // SAFETY: the detached buffer is owned by this value.
        unsafe { ffi::av_free(self.bytes.cast()) };
    }
}
