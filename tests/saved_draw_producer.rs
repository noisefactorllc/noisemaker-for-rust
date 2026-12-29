//! A saved call handed straight to a texture slot (`blendTex: c`, with no copy
//! in between) must compile in both of its saved forms and must draw the
//! *linked* producer under its own saved seed (32),
//! not the outer element's draw re-used under a new one. Both forms are pinned
//! here: the direct argument, where the outer element's own draw must stay 61
//! while the linked texture draws 32, and the saved partial, where the saved
//! `blendMode` carries the linked texture alone and the element applying it
//! stays plain. Producer identity is checked structurally (the blend holds
//! exactly one inline chain, that chain is a single step, `blendTex` binds that
//! chain's own surface, the step carries no new element id) so a re-seeded or
//! redirected inner chain cannot pass on the seed list alone.
//!
//! The extra-copy spellings (`let t = c` first) are kept apart below as
//! controls only: they already compile at this head, so they say nothing about
//! the bare forms above.
//!
//! The resolver correction at this head resolves the callee saved from an alias
//! chain (`let c = a()`), so both bare forms compile here and both are required
//! to pass. Nothing below catches, skips or softens a refusal: a regression
//! fails with the head's own line, column and message.

use noisemaker_cpu::dsl::{compile_dsl, RenderPlan, RenderStep};
use noisemaker_cpu::ParamValue;

const HEAD: &str = "search synth, mixer\nseed 7\n";
const REBIND: &str = "let a = noise().noise()\nlet c = a()\nlet a = noise\n";

const BARE_DIRECT: &str = "noise().blendMode(blendTex: c).write(o0)\nrender(o0)\n";
const BARE_PARTIAL: &str = "let d = blendMode(blendTex: c)\nsolid().d().write(o0)\nrender(o0)\n";

// The extra-copy controls: the same saved call, captured once in `t` first.
const COPY_DIRECT: &str = "let t = c\nnoise().blendMode(blendTex: t).write(o0)\nrender(o0)\n";
const COPY_PARTIAL: &str =
    "let t = c\nlet d = blendMode(blendTex: t)\nsolid().d().write(o0)\nrender(o0)\n";

fn seed_of(step: &RenderStep) -> Option<i32> {
    match step {
        RenderStep::Effect { params, .. } => match params.get("seed") {
            Some(ParamValue::Int(seed)) => Some(*seed),
            _ => None,
        },
        _ => None,
    }
}

fn effect_id(step: &RenderStep) -> Option<&str> {
    match step {
        RenderStep::Effect { effect_id, .. } => Some(effect_id.as_str()),
        _ => None,
    }
}

// Depth-first walk that keeps the nesting, so the outer element's draw and the
// linked producer's draw can be told apart rather than flattened together.
fn walk<'a>(steps: &'a [RenderStep], depth: usize, out: &mut Vec<(usize, &'a RenderStep)>) {
    for step in steps {
        out.push((depth, step));
        if let RenderStep::Effect { inline_chains, .. } = step {
            for inline in inline_chains {
                walk(&inline.chain.steps, depth + 1, out);
            }
        }
    }
}

// Compiles the program and requires the draw to exist: a refusal is a failure
// of this test, reported with the head's own location and message.
fn plan_of(body: &str, label: &str) -> RenderPlan {
    let source = format!("{HEAD}{REBIND}{body}");
    let plan = match compile_dsl(&source, label) {
        Ok(plan) => plan,
        Err(error) => panic!(
            "{label}: the linked texture must compile, refused at {}:{}: {}",
            error.line, error.column, error.message
        ),
    };
    assert!(
        plan.diagnostics.is_empty(),
        "{label}: unexpected diagnostics {:?}",
        plan.diagnostics
    );
    assert_eq!(plan.chains.len(), 1, "{label}: one output chain");
    plan
}

fn top_level<'a>(label: &str, plan: &'a RenderPlan) -> &'a [RenderStep] {
    let steps = &plan.chains[0].steps;
    let effects = steps
        .iter()
        .filter(|step| effect_id(step).is_some())
        .count();
    assert_eq!(
        effects, 2,
        "{label}: exactly the element and the blend, no inserted copy: {steps:#?}"
    );
    steps
}

// The blend must hold exactly one inline chain: the linked producer, alone,
// with no shim step copied in ahead of it, and `blendTex` must bind that
// chain's own surface rather than some other surface.
fn linked_producer<'a>(steps: &'a [RenderStep], label: &str) -> &'a RenderStep {
    let blend = steps
        .iter()
        .find(|step| effect_id(step) == Some("mixer/blendMode"))
        .unwrap_or_else(|| panic!("{label}: no blend step: {steps:#?}"));
    let RenderStep::Effect {
        inline_chains,
        surface_params,
        ..
    } = blend
    else {
        unreachable!("the blend step matched as an effect")
    };
    assert_eq!(
        inline_chains.len(),
        1,
        "{label}: blend holds exactly one inline chain: {inline_chains:#?}"
    );
    assert_eq!(
        surface_params.get("blendTex"),
        Some(&noisemaker_cpu::dsl::SurfaceBinding::Surface(
            inline_chains[0].surface.clone()
        )),
        "{label}: blendTex binds the linked chain's own surface"
    );
    let inner = &inline_chains[0].chain.steps;
    assert_eq!(
        inner.len(),
        1,
        "{label}: the linked chain is the producer alone, no inserted copy: {inner:#?}"
    );
    &inner[0]
}

fn assert_producer(step: &RenderStep, label: &str) {
    let RenderStep::Effect {
        effect_id,
        params,
        element_id,
        inline_chains,
        ..
    } = step
    else {
        panic!("{label}: linked producer is not an effect: {step:#?}");
    };
    assert_eq!(effect_id, "synth/noise", "{label}: producer op");
    assert_eq!(
        params.get("seed"),
        Some(&ParamValue::Int(32)),
        "{label}: producer draws the saved seed"
    );
    assert_eq!(
        *element_id, None,
        "{label}: producer carries the saved declaration, no new element id"
    );
    assert!(
        inline_chains.is_empty(),
        "{label}: the linked producer has no chain of its own: {inline_chains:#?}"
    );
}

fn assert_outer(steps: &[RenderStep], label: &str) {
    let outer = steps
        .iter()
        .find(|step| effect_id(step) == Some("synth/noise"))
        .unwrap_or_else(|| panic!("{label}: no outer noise: {steps:#?}"));
    let mut recorded = Vec::new();
    walk(std::slice::from_ref(outer), 0, &mut recorded);
    assert_eq!(
        seed_of(outer),
        Some(61),
        "{label}: outer noise draws seed 61"
    );
    assert_eq!(
        recorded.len(),
        1,
        "{label}: outer noise has no inline chain of its own"
    );
}

fn seeds_of(steps: &[RenderStep]) -> Vec<i32> {
    let mut drawn = Vec::new();
    walk(steps, 0, &mut drawn);
    drawn
        .iter()
        .filter_map(|(_, step)| seed_of(step))
        .collect::<Vec<_>>()
}

fn nested_count(steps: &[RenderStep]) -> usize {
    let mut drawn = Vec::new();
    walk(steps, 0, &mut drawn);
    drawn.iter().filter(|(depth, _)| *depth > 0).count()
}

// A saved partial applied to a plain element: the element itself stays plain
// and the blend still holds only the linked producer.
fn assert_plain_element(steps: &[RenderStep], label: &str) {
    let element = steps
        .iter()
        .find(|step| effect_id(step) == Some("synth/solid"))
        .unwrap_or_else(|| panic!("{label}: no solid element: {steps:#?}"));
    let RenderStep::Effect {
        element_id,
        inline_chains,
        ..
    } = element
    else {
        unreachable!("the solid step matched as an effect")
    };
    assert_eq!(*element_id, None, "{label}: solid has no element id");
    assert!(
        inline_chains.is_empty(),
        "{label}: the solid element itself stays plain: {inline_chains:#?}"
    );
}

#[test]
fn direct_texture_slot_links_the_saved_producer() {
    let plan = plan_of(BARE_DIRECT, "bare-direct");
    let steps = top_level("bare-direct", &plan);
    assert_outer(steps, "bare-direct");
    assert_producer(linked_producer(steps, "bare-direct"), "bare-direct");

    assert_eq!(
        seeds_of(steps),
        vec![61, 32],
        "bare-direct: the outer element draws 61, the linked texture 32"
    );
    assert_eq!(
        nested_count(steps),
        1,
        "bare-direct: exactly one inline step, no second copy"
    );
}

#[test]
fn saved_blend_partial_links_the_saved_producer() {
    let plan = plan_of(BARE_PARTIAL, "bare-partial");
    let steps = top_level("bare-partial", &plan);
    assert_plain_element(steps, "bare-partial");
    assert_producer(linked_producer(steps, "bare-partial"), "bare-partial");

    assert_eq!(
        seeds_of(steps),
        vec![32],
        "bare-partial: only the linked texture draws"
    );
    assert_eq!(
        nested_count(steps),
        1,
        "bare-partial: exactly one inline step, no second copy"
    );
}

// Controls: the extra-copy spelling of the same two programs, which already
// compiles at this head. They are here to show the linked producer is the same
// draw either way, not to stand in for the bare forms above.
#[test]
fn extra_copy_direct_control_keeps_the_saved_producer() {
    let plan = plan_of(COPY_DIRECT, "copy-direct");
    let steps = top_level("copy-direct", &plan);
    assert_outer(steps, "copy-direct");
    assert_producer(linked_producer(steps, "copy-direct"), "copy-direct");

    assert_eq!(
        seeds_of(steps),
        vec![61, 32],
        "copy-direct: the outer element draws 61, the saved texture 32"
    );
    assert_eq!(
        nested_count(steps),
        1,
        "copy-direct: exactly one inline step, no second copy"
    );
}

#[test]
fn extra_copy_partial_control_keeps_the_saved_producer() {
    let plan = plan_of(COPY_PARTIAL, "copy-partial");
    let steps = top_level("copy-partial", &plan);
    assert_plain_element(steps, "copy-partial");
    assert_producer(linked_producer(steps, "copy-partial"), "copy-partial");

    assert_eq!(
        seeds_of(steps),
        vec![32],
        "copy-partial: only the saved texture draws"
    );
    assert_eq!(
        nested_count(steps),
        1,
        "copy-partial: exactly one inline step, no second copy"
    );
}
