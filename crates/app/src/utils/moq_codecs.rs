//! Validated MoQ codec combinations, independent of encoder names.
// Direct publishing also has parsers for other codecs. Advertise those only after
// verifying their encoder initialization and browser playback end to end.
pub(crate) fn supports_video(codec_id: &str) -> bool {
    matches!(codec_id, "h264" | "hevc" | "av1")
}

fn supports_audio(codec_id: &str) -> bool {
    matches!(codec_id, "aac" | "opus")
}

pub(crate) fn supports_audio_encoder(codec: &ff_engine::FfmpegCodec) -> bool {
    codec.media_type == ff_engine::FfmpegMediaType::Audio
        && !codec.hardware
        && !codec.experimental
        && supports_audio(&codec.codec_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publisher_capabilities_are_codec_ids_not_encoder_names() {
        assert!(supports_video("h264"));
        assert!(supports_video("hevc"));
        assert!(supports_video("av1"));
        assert!(!supports_video("vp9"));
        assert!(supports_audio("aac"));
        assert!(supports_audio("opus"));
        assert!(!supports_audio("mp3"));
        assert!(!supports_audio("libfdk_aac"));
    }
}
