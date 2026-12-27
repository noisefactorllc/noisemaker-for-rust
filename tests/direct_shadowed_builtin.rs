//! A `let` may reuse a built-in effect's name for the chain it stores
//! (`let solid = noise().noise()`). The saved chain shadows the name only where
//! a chain is used as a value: a direct call of that name still resolves to the
//! built-in effect, exactly as the pinned validator does. It is not
//! `S001: Unknown effect` just because a `let` took the name.

use noisemaker_cpu::{ParamValue, RenderPlan, RenderStep, compile_dsl};

const HEAD: &str = "search synth, mixer\nseed 7\n";
const SHADOWED: &str = "let solid = noise().noise()\nlet c = solid()\nlet d = c\n";

fn compile(label: &str, body: &str) -> Result<RenderPlan, noisemaker_cpu::DslError> {
    compile_dsl(&format!("{HEAD}{body}"), label)
}

fn effect(plan: &RenderPlan) -> (&str, usize, usize) {
    assert!(
        plan.diagnostics.is_empty(),
        "unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let chain = plan.chains.last().expect("statement chain");
    let RenderStep::Effect { effect_id, loc, .. } = &chain.steps[0] else {
        panic!("expected an effect step, got {:?}", chain.steps[0]);
    };
    (effect_id.as_str(), loc.line, loc.column)
}

fn params(plan: &RenderPlan) -> &std::collections::BTreeMap<String, ParamValue> {
    let RenderStep::Effect { params, .. } = &plan.chains.last().unwrap().steps[0] else {
        panic!("expected an effect step");
    };
    params
}

#[test]
fn a_direct_call_under_a_saved_chain_name_is_the_built_in_effect() {
    let plan = compile(
        "direct",
        &format!("{SHADOWED}solid().write(o0)\nrender(o0)\n"),
    )
    .unwrap_or_else(|error| panic!("direct call: {error}"));
    // The direct call sits on line 6 of the source, first column.
    assert_eq!(effect(&plan), ("synth/solid", 6, 1), "direct call");
}

#[test]
fn the_direct_call_keeps_the_built_in_defaults() {
    let shadowed = compile(
        "shadowed",
        &format!("{SHADOWED}solid().write(o0)\nrender(o0)\n"),
    )
    .expect("shadowed direct call");
    let baseline = compile("baseline", "solid().write(o0)\nrender(o0)\n").expect("baseline");
    assert_eq!(
        params(&shadowed),
        params(&baseline),
        "the let leaves the direct call's parameters untouched"
    );
}

#[test]
fn a_copied_saved_chain_still_draws_the_effect_it_holds() {
    let plan = compile("copy", &format!("{SHADOWED}d().write(o0)\nrender(o0)\n"))
        .unwrap_or_else(|error| panic!("copied chain: {error}"));
    assert_eq!(effect(&plan), ("synth/solid", 6, 1), "copied chain call");
}

#[test]
fn a_saved_chain_under_a_name_that_is_no_effect_stays_unknown() {
    let error = compile(
        "unknown",
        "let a = noise().noise()\na().write(o0)\nrender(o0)\n",
    )
    .expect_err("a compound chain is not callable");
    assert_eq!(
        error.message, "S001: Unknown effect: 'a'",
        "unexpected diagnostic"
    );
    assert_eq!((error.line, error.column), (4, 1), "diagnostic location");
}

#[test]
fn a_single_call_saved_chain_still_stands_in_for_its_effect() {
    let plan = compile("single", "let b = noise()\nb().write(o0)\nrender(o0)\n")
        .expect("single call chain");
    assert_eq!(effect(&plan), ("synth/noise", 4, 1), "single call chain");
}
