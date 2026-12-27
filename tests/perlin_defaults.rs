//! Bare `perlin()` output must match the catalog's declared defaults exactly.
//!
//! The defaults are read from the embedded catalog metadata at test time, so no
//! scale/octaves values are pinned here. A distinct explicit parameter set must
//! still produce visibly different pixels, proving the comparison is sensitive.

use noisemaker_cpu::{CpuRenderer, RenderOptions, Surface, catalog::effect_catalog};

fn options() -> RenderOptions {
    RenderOptions {
        width: 8,
        height: 8,
        time: 0.25,
        seed: 1,
        ..RenderOptions::default()
    }
}

fn render(dsl: &str) -> Surface {
    CpuRenderer::new()
        .unwrap()
        .render(dsl, &options())
        .unwrap()
        .surface
}

fn program(call: &str) -> String {
    format!("search synth\n{call}.write(o0)\nrender(o0)")
}

#[test]
fn bare_perlin_matches_explicit_catalog_defaults() {
    let catalog = effect_catalog().unwrap();
    let params = &catalog.effects["synth/perlin"].params;

    let scale = params["scale"]
        .default
        .as_f64()
        .expect("scale default is numeric");
    let octaves = params["octaves"]
        .default
        .as_i64()
        .expect("octaves default is an integer");
    let max_scale = params["scale"].metadata["max"]
        .as_f64()
        .expect("scale max is numeric");
    let max_octaves = params["octaves"].metadata["max"]
        .as_i64()
        .expect("octaves max is an integer");

    let bare = render(&program("perlin()"));
    let explicit_default = render(&program(&format!(
        "perlin(scale: {scale}, octaves: {octaves})"
    )));
    let alternate = render(&program(&format!(
        "perlin(scale: {max_scale}, octaves: {max_octaves})"
    )));

    assert_eq!(
        bare.to_rgba8(),
        explicit_default.to_rgba8(),
        "bare perlin() must equal explicit scale={scale}, octaves={octaves}"
    );

    let differing = explicit_default
        .to_rgba8()
        .chunks_exact(4)
        .zip(alternate.to_rgba8().chunks_exact(4))
        .filter(|(a, b)| a != b)
        .count();
    assert!(
        differing >= 8,
        "alternate scale={max_scale}, octaves={max_octaves} must visibly differ, \
         only {differing}/64 pixels changed"
    );
}
