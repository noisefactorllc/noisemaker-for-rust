use noisemaker_cpu::{
    FilterMode, Surface, TextureFormat, quantize_texture, sample_bilinear, sample_nearest,
};

const TOP_LEFT: [f32; 4] = [0.0, 0.25, 0.5, 1.0];
const TOP_RIGHT: [f32; 4] = [0.25, 0.5, 1.0, 0.0];
const BOTTOM_LEFT: [f32; 4] = [0.5, 1.0, 0.0, 0.25];
const BOTTOM_RIGHT: [f32; 4] = [1.0, 0.0, 0.25, 0.5];

fn corners() -> Surface {
    Surface::from_f32(
        2,
        2,
        [TOP_LEFT, TOP_RIGHT, BOTTOM_LEFT, BOTTOM_RIGHT].concat(),
    )
    .unwrap()
}

#[test]
fn nearest_reads_top_down_storage_with_glsl_bottom_left_coordinates() {
    let surface = corners();

    assert_eq!(sample_nearest(&surface, 0.25, 0.25), BOTTOM_LEFT);
    assert_eq!(sample_nearest(&surface, 0.75, 0.25), BOTTOM_RIGHT);
    assert_eq!(sample_nearest(&surface, 0.25, 0.75), TOP_LEFT);
    assert_eq!(sample_nearest(&surface, 0.75, 0.75), TOP_RIGHT);
}

#[test]
fn nearest_clamps_out_of_range_uvs_without_wrapping() {
    let surface = corners();

    assert_eq!(sample_nearest(&surface, -100.0, -100.0), BOTTOM_LEFT);
    assert_eq!(sample_nearest(&surface, 100.0, -100.0), BOTTOM_RIGHT);
    assert_eq!(sample_nearest(&surface, -100.0, 100.0), TOP_LEFT);
    assert_eq!(sample_nearest(&surface, 100.0, 100.0), TOP_RIGHT);
}

#[test]
fn bilinear_uses_bottom_left_texel_centers_and_averages_the_center() {
    let surface = corners();

    assert_eq!(sample_bilinear(&surface, 0.25, 0.25), BOTTOM_LEFT);
    assert_eq!(sample_bilinear(&surface, 0.75, 0.25), BOTTOM_RIGHT);
    assert_eq!(sample_bilinear(&surface, 0.25, 0.75), TOP_LEFT);
    assert_eq!(sample_bilinear(&surface, 0.75, 0.75), TOP_RIGHT);
    assert_eq!(
        sample_bilinear(&surface, 0.5, 0.5),
        [0.4375, 0.4375, 0.4375, 0.4375]
    );
}

#[test]
fn bilinear_clamps_to_edge_texels() {
    let surface = corners();

    assert_eq!(sample_bilinear(&surface, -10.0, -10.0), BOTTOM_LEFT);
    assert_eq!(sample_bilinear(&surface, 10.0, 10.0), TOP_RIGHT);
}

#[test]
fn samplers_map_non_finite_uvs_to_stable_clamped_edges() {
    let surface = corners();

    // The pinned capture records NaN u/v selecting the last texel of each axis
    // (special41x3: 2143289344 -> column 40, row 2), so NaN is not clamped low.
    assert_eq!(sample_nearest(&surface, f32::NAN, f32::NAN), TOP_RIGHT);
    assert_eq!(
        sample_nearest(&surface, f32::INFINITY, f32::INFINITY),
        TOP_RIGHT
    );
    assert_eq!(
        sample_nearest(&surface, f32::NEG_INFINITY, f32::NEG_INFINITY),
        BOTTOM_LEFT
    );
    assert_eq!(sample_bilinear(&surface, f32::NAN, f32::NAN), BOTTOM_LEFT);
    assert_eq!(
        sample_bilinear(&surface, f32::INFINITY, f32::INFINITY),
        TOP_RIGHT
    );
    assert_eq!(
        sample_bilinear(&surface, f32::NEG_INFINITY, f32::NEG_INFINITY),
        BOTTOM_LEFT
    );
}

fn column_fixture(size: u32) -> Surface {
    let pixels = (0..size)
        .flat_map(|x| [x as f32, 0.0, 0.0, 1.0])
        .collect::<Vec<f32>>();
    Surface::from_f32(size, 1, pixels).unwrap()
}

/// The pinned M4 capture records the column WebGL2 NEAREST CLAMP_TO_EDGE
/// selects for each u. `sample_nearest` is the CPU stand-in for that texture
/// lookup, so it must agree at every recorded boundary, including the ones
/// where the texel product rounds up to the next integer in binary32.
#[test]
fn nearest_matches_every_pinned_gpu_texel_boundary() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("fixtures/cpu-sync/nearest-texel-m4.json")).unwrap();
    let boundaries = fixture["boundaries"].as_array().unwrap();
    assert_eq!(boundaries.len(), 62);

    let mut surfaces = std::collections::BTreeMap::new();
    for case in boundaries {
        let size = case[0].as_u64().unwrap() as u32;
        let u = f32::from_bits(case[1].as_u64().unwrap() as u32);
        let expected = case[2].as_u64().unwrap() as f32;
        let surface = surfaces.entry(size).or_insert_with(|| column_fixture(size));
        assert_eq!(sample_nearest(surface, u, 0.5)[0], expected, "{case}");
    }
}

/// Clamp-only is the whole contract: no u outside [0, 1] may wrap or mirror.
#[test]
fn nearest_and_bilinear_never_wrap_or_mirror_outside_the_unit_range() {
    let surface = column_fixture(41);
    let last = 40.0;

    for &u in &[-2.0, -1.0, -0.5, 0.0, 0.5, 1.0, 1.5, 2.0] {
        let nearest = sample_nearest(&surface, u, 0.5)[0];
        let bilinear = sample_bilinear(&surface, u, 0.5)[0];
        assert!((0.0..=last).contains(&nearest), "u={u} nearest={nearest}");
        assert!(
            (0.0..=last).contains(&bilinear),
            "u={u} bilinear={bilinear}"
        );
    }
    // A mirror would fold u=-0.25 onto column 10 and u=1.25 onto column 30.
    assert_eq!(sample_nearest(&surface, -0.25, 0.5)[0], 0.0);
    assert_eq!(sample_nearest(&surface, 1.25, 0.5)[0], last);
    assert_eq!(sample_bilinear(&surface, -0.25, 0.5)[0], 0.0);
    assert_eq!(sample_bilinear(&surface, 1.25, 0.5)[0], last);
}

/// Bilinear reduces to the nearest texel at texel centers within binary32
/// rounding, including both end columns, where the half-texel offset clamps
/// instead of wrapping.
#[test]
fn bilinear_reduces_to_nearest_at_texel_centers() {
    let surface = column_fixture(41);
    for column in 0..41 {
        let u = (column as f32 + 0.5) / 41.0;
        let sampled = sample_bilinear(&surface, u, 0.5)[0];
        assert!(
            (sampled - column as f32).abs() < 1e-4,
            "u={u} sampled={sampled} column={column}"
        );
    }
    assert_eq!(sample_bilinear(&surface, 0.0, 0.5)[0], 0.0);
    assert_eq!(sample_bilinear(&surface, 1.0, 0.5)[0], 40.0);
}

#[test]
fn surfaces_default_to_nearest_filtering_and_can_request_linear_filtering() {
    let mut surface = corners();
    assert_eq!(surface.filter_mode(), FilterMode::Nearest);
    surface.set_filter_mode(FilterMode::Linear);
    assert_eq!(surface.filter_mode(), FilterMode::Linear);
}

#[test]
#[allow(clippy::excessive_precision)] // Preserve the sibling's exact binary16 fixture literals.
fn rgba16f_quantization_matches_reference_webgl_attachment_truncation() {
    let mut surface = Surface::from_f32(1, 1, vec![0.1, 0.3333, 1.5, -0.25]).unwrap();
    quantize_texture(&mut surface, TextureFormat::Rgba16f);
    assert_eq!(
        surface.data(),
        [0.0999755859375, 0.333251953125, 1.5, -0.25]
    );

    let mut signed = Surface::from_f32(1, 1, vec![-0.1, 65_504.0, 70_000.0, 0.0]).unwrap();
    quantize_texture(&mut signed, TextureFormat::Rgba16f);
    assert_eq!(signed.data(), [-0.0999755859375, 65_504.0, 65_504.0, 0.0]);
}

#[test]
fn rgba16f_quantization_preserves_special_values_and_truncates_subnormals() {
    let mut special =
        Surface::from_f32(1, 1, vec![f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -0.0]).unwrap();
    quantize_texture(&mut special, TextureFormat::Rgba16f);
    assert!(special.data()[0].is_nan());
    assert_eq!(special.data()[1], f32::INFINITY);
    assert_eq!(special.data()[2], f32::NEG_INFINITY);
    assert_eq!(special.data()[3].to_bits(), (-0.0_f32).to_bits());

    let half_subnormal = 2.0_f32.powi(-20);
    let below_half_subnormal = 2.0_f32.powi(-25);
    let mut subnormal = Surface::from_f32(
        1,
        1,
        vec![
            half_subnormal,
            -half_subnormal,
            below_half_subnormal,
            -below_half_subnormal,
        ],
    )
    .unwrap();
    quantize_texture(&mut subnormal, TextureFormat::Rgba16f);
    assert_eq!(subnormal.data()[0], half_subnormal);
    assert_eq!(subnormal.data()[1], -half_subnormal);
    assert_eq!(subnormal.data()[2].to_bits(), 0.0_f32.to_bits());
    assert_eq!(subnormal.data()[3].to_bits(), (-0.0_f32).to_bits());
}

#[test]
fn rgba8_quantization_clamps_rounds_and_round_trips_as_bytes() {
    let mut surface = Surface::from_f32(1, 1, vec![0.1, 0.5, 2.0, -1.0]).unwrap();
    quantize_texture(&mut surface, TextureFormat::Rgba8);
    assert_eq!(surface.to_rgba8(), [26, 128, 255, 0]);
}

#[test]
fn rgba32f_quantization_is_an_explicit_no_op() {
    let mut surface = Surface::from_f32(1, 1, vec![0.00001, 0.3333, 1.5, -0.25]).unwrap();
    let before = surface.clone();
    quantize_texture(&mut surface, TextureFormat::Rgba32f);
    assert_eq!(surface, before);
}
