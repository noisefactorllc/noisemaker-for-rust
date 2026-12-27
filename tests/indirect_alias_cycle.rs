//! A copied alias that walks back to the name being declared re-enters that
//! name's first declaration: `let a = noise` then `let noise = a` is a cycle
//! through `noise`, even when no later call uses it. Distinct-name copies keep
//! drawing, and the first declaration stays a valid alias.

use noisemaker_cpu::{ParamValue, RenderStep, compile_dsl};

const HEAD: &str = "search synth, mixer\nseed 7\n";

fn compile(body: &str) -> Result<noisemaker_cpu::RenderPlan, noisemaker_cpu::DslError> {
    compile_dsl(
        &format!("{HEAD}{body}\nrender(o0)\n"),
        "indirect_alias_cycle.dsl",
    )
}

fn assert_cycle_for(effect: &str, body: &str) {
    let error = compile(body).expect_err("an alias copy back to its own name must be refused");
    assert_eq!(
        error.message,
        format!("S001: Automation cycle detected: {effect} -> a -> {effect}"),
        "unexpected diagnostic for {body:?}"
    );
    // `search synth, mixer` and `seed 7` are the first two lines, so the
    // shadowing declaration is the fourth.
    assert_eq!(
        error.line, 4,
        "the cycle must be reported at its declaration"
    );
}

fn assert_cycle(body: &str) {
    assert_cycle_for("noise", body);
}

#[test]
fn a_perlin_copy_back_to_its_own_name_is_a_cycle() {
    assert_cycle_for(
        "perlin",
        "let a = perlin\nlet perlin = a\nperlin().write(o0)\n",
    );
}

#[test]
fn perlin_cycles_are_reported_at_the_first_declaration() {
    // No later use of the shadowed name at all.
    assert_cycle_for("perlin", "let a = perlin\nlet perlin = a\n");
    // Repeated later uses must not change which declaration is blamed.
    assert_cycle_for(
        "perlin",
        "let a = perlin\nlet perlin = a\nperlin().write(o0)\nperlin().write(o1)\n",
    );
    // An intermediate alias hop still returns to the declared name, and the
    // report names the hop that closed the loop.
    let error = compile("let a = perlin\nlet b = a\nlet perlin = b\nperlin().write(o0)\n")
        .expect_err("a two-hop copy back must be refused");
    assert_eq!(
        error.message, "S001: Automation cycle detected: perlin -> b -> perlin",
        "two-hop perlin cycle"
    );
    assert_eq!(error.line, 5, "two-hop perlin cycle line");
}

#[test]
fn a_used_perlin_alias_still_draws() {
    let plan = compile("let a = perlin\na().write(o0)\n")
        .unwrap_or_else(|error| panic!("perlin alias: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "perlin alias: got {:?}",
        plan.diagnostics
    );
    let RenderStep::Effect { effect_id, .. } =
        &plan.chains.last().expect("statement chain").steps[0]
    else {
        panic!("perlin alias: expected an effect step");
    };
    assert_eq!(effect_id, "synth/perlin", "perlin alias effect id");
}

#[test]
fn copied_alias_back_to_its_own_name_is_a_cycle() {
    assert_cycle("let a = noise\nlet noise = a\nnoise().write(o0)\n");
}

#[test]
fn the_cycle_is_reported_without_any_later_use() {
    assert_cycle("let a = noise\nlet noise = a\nnoise().write(o0)\nnoise().write(o1)\n");
    assert_cycle("let a = noise\nlet noise = a\n");
}

#[test]
fn distinct_name_copies_keep_drawing() {
    let plan = compile("let a = noise\nlet b = a\nb().write(o0)\n")
        .unwrap_or_else(|error| panic!("distinct-name copy: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "distinct-name copy: got {:?}",
        plan.diagnostics
    );
    let RenderStep::Effect {
        effect_id, params, ..
    } = &plan.chains.last().expect("statement chain").steps[0]
    else {
        panic!("distinct-name copy: expected an effect step");
    };
    assert_eq!(effect_id, "synth/noise", "distinct-name copy effect id");
    assert!(matches!(params.get("seed"), Some(ParamValue::Int(_))));
}

#[test]
fn the_first_declaration_keeps_its_value() {
    let plan = compile("let a = noise\na().write(o0)\n")
        .unwrap_or_else(|error| panic!("first declaration: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "first declaration: got {:?}",
        plan.diagnostics
    );
    let RenderStep::Effect { effect_id, .. } =
        &plan.chains.last().expect("statement chain").steps[0]
    else {
        panic!("first declaration: expected an effect step");
    };
    assert_eq!(effect_id, "synth/noise", "first declaration effect id");
}
