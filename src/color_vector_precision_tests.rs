//! Color precision contract from the shipped 2.x authority: `vec3(...)` /
//! `vec4(...)` and HDR color arguments reach compiled uniforms as f32 numbers
//! and are never round-tripped through 8-bit hex quantization (which would turn
//! `0.1` into `26 / 255 == 0.101_960_78`).
use std::collections::BTreeMap;

use crate::catalog::effect_catalog;
use crate::dsl::{RenderStep, compile_dsl};
use crate::param::normalize_parameters;
use crate::{ParamValue, Value};

// The 8-bit hex round trip the contract forbids: `0x1a / 255`.
const HEX_ROUNDED_TENTH: f32 = 26.0 / 255.0;

fn effect_params(source: &str) -> (String, BTreeMap<String, ParamValue>) {
    let plan = compile_dsl(source, "color_precision").expect("source compiles");
    assert!(
        plan.diagnostics.is_empty(),
        "unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let chain = plan.chains.last().expect("statement chain");
    let RenderStep::Effect {
        effect_id, params, ..
    } = &chain.steps[0]
    else {
        panic!("expected an effect step, got {:?}", chain.steps[0]);
    };
    (effect_id.clone(), params.clone())
}

fn uniforms(effect_id: &str, params: &BTreeMap<String, ParamValue>) -> BTreeMap<String, Value> {
    let effect = &effect_catalog().expect("catalog").effects[effect_id];
    normalize_parameters(effect, params, 1)
        .expect("parameters normalize")
        .uniforms
}

fn vec_uniform(uniforms: &BTreeMap<String, Value>, name: &str, width: usize) -> Vec<f32> {
    match uniforms.get(name) {
        Some(Value::Vec(values)) => {
            assert_eq!(values.len(), width, "uniform {name} width");
            values.clone()
        }
        other => panic!("expected a {width}-lane vector uniform, got {other:?}"),
    }
}

// Precision survives both the compiled parameter and the resolved uniform, and
// the value is not the 8-bit hex rounding of the same literal.
fn assert_precise(actual: f32, expected: f32) {
    // Non-vacuity guard: the hex-rounded sentinel must differ from the expected
    // literal, otherwise the negative assertion below could never fire.
    assert_ne!(
        expected.to_bits(),
        HEX_ROUNDED_TENTH.to_bits(),
        "sentinel {expected:?} collides with the 8-bit hex rounding"
    );
    assert_eq!(
        actual.to_bits(),
        expected.to_bits(),
        "{actual:?} is not bit-exact {expected:?}"
    );
    assert_ne!(actual, HEX_ROUNDED_TENTH, "value was 8-bit hex quantized");
}

#[test]
fn color_vector_precision_vec3_keeps_fractional_components() {
    let (effect_id, params) =
        effect_params("search synth\nsolid(color: vec3(0.1, 0.25, 0.75)).write(o0)");
    assert_eq!(
        params.get("color"),
        Some(&ParamValue::Vector(vec![0.1, 0.25, 0.75]))
    );
    let uniforms = uniforms(&effect_id, &params);
    let color = vec_uniform(&uniforms, "color", 3);
    assert_precise(color[0], 0.1);
    assert_precise(color[1], 0.25);
    assert_precise(color[2], 0.75);
}

#[test]
fn color_vector_precision_vec4_keeps_fractional_components() {
    let (effect_id, params) =
        effect_params("search synth\nremap(zone0_bounds: vec4(0.1, 0.25, 0.75, 0.5)).write(o0)");
    assert_eq!(
        params.get("zone0_bounds"),
        Some(&ParamValue::Vector(vec![0.1, 0.25, 0.75, 0.5]))
    );
    let uniforms = uniforms(&effect_id, &params);
    let bounds = vec_uniform(&uniforms, "zone0_bounds", 4);
    assert_precise(bounds[0], 0.1);
    assert_precise(bounds[1], 0.25);
    assert_precise(bounds[2], 0.75);
    assert_precise(bounds[3], 0.5);
}

#[test]
fn color_vector_precision_hdr_color_keeps_values_above_one() {
    let (effect_id, params) =
        effect_params("search synth\nsolid(color: vec3(1.5, 2.25, 0.75)).write(o0)");
    assert_eq!(
        params.get("color"),
        Some(&ParamValue::Vector(vec![1.5, 2.25, 0.75]))
    );
    let uniforms = uniforms(&effect_id, &params);
    let color = vec_uniform(&uniforms, "color", 3);
    assert_precise(color[0], 1.5);
    assert_precise(color[1], 2.25);
    assert_precise(color[2], 0.75);
    assert!(color[0] > 1.0 && color[1] > 1.0, "HDR values clamped");
}
