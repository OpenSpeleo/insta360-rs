use ffmpeg_next::frame::Video;

/// Iterate over the packed, visible rows in FFmpeg's native plane order.
pub fn visible_rows(frame: &Video) -> impl Iterator<Item = &[u8]> {
    (0..frame.planes()).flat_map(move |plane| {
        // av_image_get_linesize handles both interleaved and high-depth formats.
        let width = unsafe {
            ffmpeg_next::ffi::av_image_get_linesize(
                frame.format().into(),
                frame.width() as i32,
                plane as i32,
            )
        };
        assert!(width > 0, "public preview pixels must be CPU-readable");
        frame
            .data(plane)
            .chunks_exact(frame.stride(plane))
            .take(frame.plane_height(plane) as usize)
            .map(move |row| &row[..width as usize])
    })
}

pub fn assert_same_selected_pair(
    actual: &insta360_rs::FramePair,
    expected: &insta360_rs::FramePair,
) {
    assert_eq!(actual.identity(), expected.identity());
    assert_eq!(actual.timestamp_micros, expected.timestamp_micros);
    for (actual, expected) in [(&actual.a, &expected.a), (&actual.b, &expected.b)] {
        assert_eq!(
            (actual.width(), actual.height()),
            (expected.width(), expected.height())
        );
        assert_eq!(actual.format(), expected.format());
        assert_eq!(actual.color_space(), expected.color_space());
        assert_eq!(actual.color_range(), expected.color_range());
        assert_eq!(actual.planes(), expected.planes());
        assert_eq!(actual.color_primaries(), expected.color_primaries());
        assert_eq!(
            actual.color_transfer_characteristic(),
            expected.color_transfer_characteristic()
        );
        for (actual, expected) in visible_rows(actual).zip(visible_rows(expected)) {
            assert_eq!(actual, expected);
        }
    }
}
