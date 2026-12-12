//! Runtime codec capabilities shared by media hosts and paired preview decoders.

use ffmpeg_next as ffmpeg;

/// Whether automatic decoding should try opening this FFmpeg device.
/// Set `INSTA360_RS_DISABLE_CUDA_DECODE=1` to skip CUDA driver initialization.
pub fn should_probe_decoder_device(
    context: &ffmpeg::codec::context::Context,
    device: ffmpeg::ffi::AVHWDeviceType,
) -> bool {
    use ffmpeg::ffi::AVHWDeviceType::*;
    match device {
        AV_HWDEVICE_TYPE_CUDA => {
            std::env::var("INSTA360_RS_DISABLE_CUDA_DECODE").as_deref() != Ok("1")
        }
        AV_HWDEVICE_TYPE_VIDEOTOOLBOX => {
            // SAFETY: the borrowed decoder context owns the live codec parameters.
            let tag = unsafe { (*context.as_ptr()).codec_tag };
            videotoolbox_decode_supported(context.id(), tag)
        }
        _ => true,
    }
}

/// Whether this host supports VideoToolbox hardware decoding for the codec.
///
/// `codec_tag` is FFmpeg's little-endian container tag (used for ProRes variants).
/// Unknown codecs and non-macOS hosts return false. A true result is a preflight,
/// not a guarantee that a particular stream or available resources can decode;
/// callers must retain their software fallback.
pub fn videotoolbox_decode_supported(codec: ffmpeg::codec::Id, codec_tag: u32) -> bool {
    #[cfg(target_os = "macos")]
    {
        videotoolbox_codec_type(codec, codec_tag).is_some_and(|codec_type| {
            // SAFETY: this read-only API takes a codec value, not a pointer.
            unsafe { VTIsHardwareDecodeSupported(codec_type) != 0 }
        })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (codec, codec_tag);
        false
    }
}

#[cfg(target_os = "macos")]
#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    // Apple's Boolean is unsigned char, and CMVideoCodecType is UInt32.
    fn VTIsHardwareDecodeSupported(codec_type: u32) -> u8;
}

#[cfg(any(target_os = "macos", test))]
fn videotoolbox_codec_type(codec: ffmpeg::codec::Id, codec_tag: u32) -> Option<u32> {
    use ffmpeg::codec::Id;
    // Use codec IDs rather than container aliases such as avc3/hev1. FFmpeg's
    // ProRes tags are little-endian; Apple's codec constants are big-endian.
    let tag = match codec {
        Id::H263 => *b"h263",
        Id::H264 => *b"avc1",
        Id::HEVC => *b"hvc1",
        Id::MPEG1VIDEO => *b"mp1v",
        Id::MPEG2VIDEO => *b"mp2v",
        Id::MPEG4 => *b"mp4v",
        Id::VP9 => *b"vp09",
        Id::AV1 => *b"av01",
        Id::PRORES => match &codec_tag.to_le_bytes() {
            tag @ (b"apco" | b"apcs" | b"apcn" | b"apch" | b"ap4h" | b"ap4x") => *tag,
            _ => return None,
        },
        Id::PRORES_RAW => match &codec_tag.to_le_bytes() {
            tag @ (b"aprn" | b"aprh") => *tag,
            _ => return None,
        },
        _ => return None,
    };
    Some(u32::from_be_bytes(tag))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cuda_decode_opt_out_preserves_other_device_candidates() {
        use ffmpeg::ffi::AVHWDeviceType::*;
        let context = ffmpeg::codec::context::Context::new();
        let disabled =
            std::env::var_os("INSTA360_RS_DISABLE_CUDA_DECODE").is_some_and(|value| value == "1");
        assert_eq!(
            should_probe_decoder_device(&context, AV_HWDEVICE_TYPE_CUDA),
            !disabled
        );
        for device in [
            AV_HWDEVICE_TYPE_D3D11VA,
            AV_HWDEVICE_TYPE_VAAPI,
            AV_HWDEVICE_TYPE_QSV,
        ] {
            assert!(should_probe_decoder_device(&context, device));
        }
    }

    #[test]
    fn videotoolbox_checks_runtime_support_with_canonical_codec_types() {
        use ffmpeg::codec::Id;
        for (codec, alias, canonical) in [
            (Id::MPEG4, *b"mp4v", *b"mp4v"),
            (Id::H264, *b"avc3", *b"avc1"),
            (Id::HEVC, *b"hev1", *b"hvc1"),
            (Id::H263, *b"h263", *b"h263"),
            (Id::MPEG1VIDEO, *b"mp1v", *b"mp1v"),
            (Id::MPEG2VIDEO, *b"mp2v", *b"mp2v"),
            (Id::VP9, *b"vp09", *b"vp09"),
            (Id::AV1, *b"av01", *b"av01"),
        ] {
            let tag = u32::from_le_bytes(alias);
            let expected = u32::from_be_bytes(canonical);
            assert_eq!(videotoolbox_codec_type(codec, tag), Some(expected));
            #[cfg(target_os = "macos")]
            // SAFETY: this is a CoreMedia FourCC value passed by value.
            let supported = unsafe { VTIsHardwareDecodeSupported(expected) } != 0;
            #[cfg(not(target_os = "macos"))]
            let supported = false;
            assert_eq!(videotoolbox_decode_supported(codec, tag), supported);
        }
        assert_eq!(videotoolbox_codec_type(Id::FFV1, 0), None);
        assert!(!videotoolbox_decode_supported(Id::FFV1, 0));
    }

    #[test]
    fn videotoolbox_validates_and_converts_prores_container_tags() {
        use ffmpeg::codec::Id;
        for (codec, tags) in [
            (
                Id::PRORES,
                [*b"apco", *b"apcs", *b"apcn", *b"apch", *b"ap4h", *b"ap4x"].as_slice(),
            ),
            (Id::PRORES_RAW, [*b"aprn", *b"aprh"].as_slice()),
        ] {
            for tag in tags {
                assert_eq!(
                    videotoolbox_codec_type(codec, u32::from_le_bytes(*tag)),
                    Some(u32::from_be_bytes(*tag))
                );
            }
            assert_eq!(videotoolbox_codec_type(codec, 0), None);
            assert!(!videotoolbox_decode_supported(codec, 0));
        }
    }
}
