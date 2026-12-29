use noisemaker_cpu::{MAX_SURFACE_PIXELS, Surface, SurfaceError};

#[test]
fn surface_rejects_the_first_dimension_over_the_shared_pixel_cap() {
    let error = Surface::new(4097, 4096).unwrap_err();
    assert_eq!(
        error.to_string(),
        "surface has 16781312 pixels; maximum is 16777216"
    );
    assert!(matches!(
        error,
        SurfaceError::PixelLimitExceeded {
            pixels: 16_781_312,
            maximum: 16_777_216,
        }
    ));
}

#[test]
fn rgba8_conversion_is_top_down_clamped_rounded_and_finite() {
    let surface = Surface::from_f32(
        1,
        2,
        vec![1.2, -0.1, f32::NAN, 0.5, 0.0, 0.25, 0.75, f32::INFINITY],
    )
    .unwrap();
    assert_eq!(surface.to_rgba8(), vec![255, 0, 0, 128, 0, 64, 191, 0]);
}

#[test]
fn surface_rejects_zero_dimensions_with_stable_typed_errors() {
    assert_eq!(
        Surface::new(0, 1).unwrap_err(),
        SurfaceError::ZeroDimension { dimension: "width" }
    );
    assert_eq!(
        Surface::new(1, 0).unwrap_err(),
        SurfaceError::ZeroDimension {
            dimension: "height"
        }
    );
}

#[test]
fn surface_rejects_mismatched_float_and_byte_lengths() {
    assert_eq!(
        Surface::from_f32(1, 1, vec![0.0; 3]).unwrap_err(),
        SurfaceError::LengthMismatch {
            kind: "float data",
            expected: 4,
            actual: 3,
        }
    );
    assert_eq!(
        Surface::from_rgba8(1, 1, &[0; 3]).unwrap_err(),
        SurfaceError::LengthMismatch {
            kind: "RGBA8 data",
            expected: 4,
            actual: 3,
        }
    );
}

#[test]
fn rgba8_conversion_round_trips_and_surface_accessors_are_consistent() {
    let bytes = [0, 127, 128, 255, 255, 64, 32, 0];
    let mut surface = Surface::from_rgba8(2, 1, &bytes).unwrap();

    assert_eq!(surface.width(), 2);
    assert_eq!(surface.height(), 1);
    assert_eq!(surface.data().len(), 8);
    assert_eq!(surface.to_rgba8(), bytes);

    surface.data_mut()[0] = 0.5;
    assert_eq!(surface.to_rgba8()[0], 128);
}

#[test]
fn rgba8_conversion_round_trips_every_byte_through_f32_storage() {
    // The 1/255 multiply scale and the *255 quantizer are exact inverses for
    // all 256 codes; its stored bit pattern also matches the divide form for
    // 130 codes and differs for 126, so the multiply is the byte-exact target.
    let bytes: Vec<u8> = (0..=255).collect();
    let surface = Surface::from_rgba8(64, 1, &bytes).unwrap();
    assert_eq!(surface.to_rgba8(), bytes);

    // Non-finite and out-of-range lanes saturate at the ends, never wrap.
    let extreme =
        Surface::from_f32(1, 1, vec![f32::NEG_INFINITY, -1.0e30, 1.0e30, f32::NAN]).unwrap();
    assert_eq!(extreme.to_rgba8(), vec![0, 0, 255, 0]);

    // 0.0 and -0.0 both floor to 0; a stored hint of a code is not rounded up,
    // while the next value below 1.0 still rounds up to full white.
    let zeros = Surface::from_f32(1, 1, vec![0.0, -0.0, 1.0 / 255.0, 0.0]).unwrap();
    assert_eq!(zeros.to_rgba8(), vec![0, 0, 1, 0]);
    let near_one = Surface::from_f32(1, 1, vec![1.0 - f32::EPSILON / 2.0, 1.0, 0.0, 0.0]).unwrap();
    assert_eq!(near_one.to_rgba8(), vec![255, 255, 0, 0]);
}

#[test]
fn surface_dimension_cap_is_shared_and_exact_at_the_boundary() {
    // The cap itself is accepted, and one pixel over it is rejected with the
    // exact count, so callers cannot slip a degenerate allocation through.
    assert_eq!(MAX_SURFACE_PIXELS, 16_777_216);
    let at_cap = Surface::new(4096, 4096).unwrap();
    assert_eq!(at_cap.width(), 4096);
    assert_eq!(at_cap.height(), 4096);
    assert_eq!(at_cap.data().len(), 16_777_216 * 4);
    assert_eq!(
        at_cap.to_rgba8().len(),
        16_777_216 * 4,
        "every lane encodes to one byte"
    );

    // A tall, thin surface over the cap is still the pixel product, not the
    // larger dimension alone.
    let error = Surface::new(1, 16_777_217).unwrap_err();
    assert_eq!(
        error,
        SurfaceError::PixelLimitExceeded {
            pixels: 16_777_217,
            maximum: MAX_SURFACE_PIXELS,
        }
    );

    // Zero wins over the cap check and names the offending axis.
    assert_eq!(
        Surface::new(0, u32::MAX).unwrap_err(),
        SurfaceError::ZeroDimension { dimension: "width" }
    );
}

#[test]
fn clone_and_clear_are_independent() {
    let original = Surface::from_rgba8(1, 1, &[255, 128, 0, 64]).unwrap();
    let mut copy = original.clone();
    copy.clear([0.25, 0.5, 0.75, 1.0]);

    assert_eq!(original.to_rgba8(), [255, 128, 0, 64]);
    assert_eq!(copy.to_rgba8(), [64, 128, 191, 255]);
}
