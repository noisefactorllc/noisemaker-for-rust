//! A bare effect name saved into a let stays a distinct occurrence: `let d = a`
//! is not the same as `let d = a()` and not the same as `let d = noise()`.
//!
//! `let a = noise`, seed 7: `let d = a()` draws 50, `let d = noise()` draws 50,
//! `let d = a` draws 8 (its own occurrence), and `let d = a` followed by
//! `let d = noise()` draws 50. Separately, `let a = noise()` then
//! `let d = noise` then `let d = noise()` draws 71.

use noisemaker_cpu::{ParamValue, RenderStep, compile_dsl};

fn seed_of(label: &str, source: &str) -> (String, i32) {
    let plan = compile_dsl(source, label).unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "{label}: unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let steps = &plan.chains.last().expect("statement chain").steps;
    assert_eq!(steps.len(), 2, "{label}: expected effect and write steps");
    let RenderStep::Effect {
        effect_id, params, ..
    } = &steps[0]
    else {
        panic!("{label}: expected effect step");
    };
    assert!(effect_id.ends_with("noise"), "{label}: {effect_id}");
    let seed = match params.get("seed") {
        Some(ParamValue::Int(seed)) => *seed,
        other => panic!("{label}: expected int seed, got {other:?}"),
    };
    (effect_id.clone(), seed)
}

const HEAD: &str = "search synth\nseed 7\nlet a = noise\n";

#[test]
fn saved_bare_call_draws_like_the_call() {
    let source = format!("{HEAD}let d = a()\nd().write(o0)\nrender(o0)\n");
    let (effect_id, seed) = seed_of("bare call", &source);
    assert_eq!(effect_id, "synth/noise", "bare call effect id");
    assert_eq!(seed, 50, "bare call seed");
}

#[test]
fn saved_partial_draws_the_same_seed() {
    let source = format!("{HEAD}let d = noise()\nd().write(o0)\nrender(o0)\n");
    let (effect_id, seed) = seed_of("partial", &source);
    assert_eq!(effect_id, "synth/noise", "partial effect id");
    assert_eq!(seed, 50, "partial seed");
}

#[test]
fn saved_bare_name_without_parentheses_draws_the_effect() {
    let source = format!("{HEAD}let d = a\nd().write(o0)\nrender(o0)\n");
    let (effect_id, seed) = seed_of("bare name", &source);
    assert_eq!(effect_id, "synth/noise", "bare name effect id");
    assert_eq!(seed, 8, "bare name seed");
}

#[test]
fn bare_name_then_partial_shadow_draws_the_partial_seed() {
    let source = format!("{HEAD}let d = a\nlet d = noise()\nd().write(o0)\nrender(o0)\n");
    let (effect_id, seed) = seed_of("bare then partial", &source);
    assert_eq!(effect_id, "synth/noise", "bare then partial effect id");
    assert_eq!(seed, 50, "bare then partial seed");
}

#[test]
fn bare_name_is_not_a_declared_partial() {
    let source = format!("{HEAD}let d = a\nd().write(o0)\nd().write(o1)\nrender(o0)\n");
    let plan = compile_dsl(&source, "bare name reuse")
        .unwrap_or_else(|error| panic!("bare name reuse: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "bare name reuse: got {:?}",
        plan.diagnostics
    );
}

#[test]
fn bare_name_then_partial_copy_draws_the_next_seed() {
    let source = "search synth\nseed 7\nlet a = noise()\nlet d = noise\nlet d = noise()\nd().write(o0)\nrender(o0)\n";
    let (effect_id, seed) = seed_of("bare then partial copy", source);
    assert_eq!(effect_id, "synth/noise", "bare then partial copy effect id");
    assert_eq!(seed, 71, "bare then partial copy seed");
}
