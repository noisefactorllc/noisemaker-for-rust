//! Degenerate buffer and atlas sizes (zero, negative, NaN, infinity) must fail
//! with a deterministic typed error, never a panic, a `usize` wraparound, or a
//! degenerate allocation.

use std::collections::BTreeMap;

use serde_json::json;

use crate::error::SurfaceError;
use crate::param::ParamValue;
use crate::pass_runner::texture_dimensions;
use crate::renderer::{CpuRenderer, OneShot, RenderError, RenderOptions, render_effect};
use crate::surface::Surface;
use crate::value::Value;

fn options(width: u32, height: u32) -> RenderOptions {
    RenderOptions {
        width,
        height,
        one_shot: OneShot::Ready,
        ..RenderOptions::default()
    }
}

fn is_zero_dimension(error: &RenderError) -> bool {
    matches!(
        error,
        RenderError::Surface(SurfaceError::ZeroDimension { .. })
    )
}

#[test]
fn zero_dim_frame_is_rejected_by_the_renderer() {
    for (width, height) in [(0, 8), (8, 0), (0, 0)] {
        let error = CpuRenderer::new()
            .unwrap()
            .render(
                "search synth\nsolid().write(o0)\nrender(o0)\n",
                &options(width, height),
            )
            .expect_err("a zero-dimension frame must be rejected");
        assert!(
            is_zero_dimension(&error),
            "{width}x{height} produced {error:?}"
        );
    }
}

#[test]
fn zero_dim_frame_is_rejected_by_render_effect() {
    for (width, height) in [(0, 4), (4, 0), (0, 0)] {
        let error = render_effect(
            "synth/solid",
            &BTreeMap::new(),
            &BTreeMap::new(),
            &options(width, height),
        )
        .expect_err("a zero-dimension frame must be rejected");
        assert!(
            is_zero_dimension(&error),
            "{width}x{height} produced {error:?}"
        );
    }
}

#[test]
fn zero_dim_oversized_texture_size_is_rejected() {
    // A finite but out-of-range dimension, and the same reached through a
    // scaled parameter, must be a typed error rather than a truncated u32.
    let resources = BTreeMap::new();
    let mut params = BTreeMap::new();
    params.insert("scale".to_string(), Value::Float(1e30));
    for spec in [
        json!({ "width": 1e12_f64, "height": 8 }),
        json!({ "width": { "scale": 1e30_f64 }, "height": 8 }),
        json!({ "width": { "param": "scale", "default": 8.0 }, "height": 8 }),
    ] {
        let error = texture_dimensions(&spec, &params, 8, 8, &resources)
            .expect_err("an oversized texture dimension must be rejected");
        assert!(
            matches!(error, RenderError::InvalidGraph { .. }),
            "{spec} produced {error:?}"
        );
    }
}

#[test]
fn zero_dim_negative_texture_size_clamps_to_one_pixel() {
    let params = BTreeMap::new();
    let resources = BTreeMap::new();
    for value in [-0.0_f64, -64.0, -0.5] {
        let spec = json!({ "width": value, "height": 8 });
        let (width, height) = texture_dimensions(&spec, &params, 8, 8, &resources)
            .expect("a negative texture size clamps instead of wrapping");
        assert_eq!((width, height), (1, 8), "{value} produced {width}x{height}");
    }
}

#[test]
fn zero_dim_volume_size_never_allocates_a_degenerate_atlas() {
    for bad in [
        ParamValue::Int(0),
        ParamValue::Int(-4),
        ParamValue::Float(f32::NAN),
        ParamValue::Float(f32::INFINITY),
    ] {
        let params = BTreeMap::from([("volumeSize".to_string(), bad)]);
        let result = render_effect("synth3d/noise3d", &params, &BTreeMap::new(), &options(4, 4));
        match result {
            Ok(surface) => {
                assert!(surface.width() > 0, "degenerate atlas width");
                assert!(surface.height() > 0, "degenerate atlas height");
            }
            Err(error) => assert!(
                !error.to_string().is_empty(),
                "a rejection must carry a deterministic message"
            ),
        }
    }
}

#[test]
fn zero_dim_surface_construction_reports_the_offending_dimension() {
    assert_eq!(
        Surface::new(0, 4).unwrap_err(),
        SurfaceError::ZeroDimension { dimension: "width" }
    );
    assert_eq!(
        Surface::new(4, 0).unwrap_err(),
        SurfaceError::ZeroDimension {
            dimension: "height"
        }
    );
}
