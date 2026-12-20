/// Compare unit vectors and quaternions from the Studio ARM64 reference.
pub(super) fn assert_components<const N: usize>(
    actual: [f64; N],
    expected: [f64; N],
    context: std::fmt::Arguments<'_>,
) {
    // The reference uses Darwin math. Rounding in platform trigonometry
    // accumulates through mount construction, rotation and pose interpolation.
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        assert_eq!(
            actual.map(f64::to_bits),
            expected.map(f64::to_bits),
            "{context}"
        );
    } else {
        assert!(
            actual
                .into_iter()
                .zip(expected)
                .all(|(a, b)| (a - b).abs() <= 16.0 * f64::EPSILON),
            "{context}: got {actual:?}, expected {expected:?}"
        );
    }
}
