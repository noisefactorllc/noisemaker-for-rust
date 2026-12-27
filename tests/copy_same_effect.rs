//! A saved call named after its own effect stays a distinct element through a
//! second Rust copy. `let noise = noise()` binds the effect under its own name,
//! and `let d = noise` copies that binding: the copy's call must draw as its own
//! element, not as the declaration and not as `noise()` at the call site.
//!
//! `search synth, mixer` and `seed 7`: a bare `noise()` draws 8, while the
//! declaration used by name (`let noise = noise()` then `noise()`) draws 21.
//! The copy `d()` of that declaration draws 50, and copying the copy
//! (`let e = d`, `e()`) draws 20. Naming the declaration `_id: "q"` keeps the
//! copy distinct: `d()` draws 83.
//!
//! Every program is self-contained and ends with `.write(o0)` then `render(o0)`.

use noisemaker_cpu::ParamValue;
use noisemaker_cpu::dsl::{RenderStep, compile_dsl};

const HEAD: &str = "search synth, mixer\nseed 7\n";

fn seed_of(label: &str, body: &str) -> (String, i32) {
    let source = format!("{HEAD}{body}render(o0)\n");
    let plan = compile_dsl(&source, label).unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "{label}: unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let steps = &plan.chains.last().expect("{label}: statement chain").steps;
    assert_eq!(steps.len(), 2, "{label}: expected effect and write steps");
    let RenderStep::Effect {
        effect_id, params, ..
    } = &steps[0]
    else {
        panic!("{label}: expected effect step");
    };
    assert!(
        matches!(steps[1], RenderStep::Write { .. }),
        "{label}: effect must feed write(o0)"
    );
    assert!(effect_id.ends_with("noise"), "{label}: {effect_id}");
    let seed = match params.get("seed") {
        Some(ParamValue::Int(seed)) => *seed,
        other => panic!("{label}: expected int seed, got {other:?}"),
    };
    (effect_id.clone(), seed)
}

#[test]
fn bare_call_and_self_named_declaration_are_independent_controls() {
    let bare = seed_of("bare", "noise().write(o0)\n");
    let declared = seed_of("declared", "let noise = noise()\nnoise().write(o0)\n");

    assert_eq!(bare.0, "synth/noise", "bare effect id");
    assert_eq!(bare.1, 8, "bare noise() seed");
    assert_eq!(declared.0, "synth/noise", "declared effect id");
    assert_eq!(declared.1, 21, "self-named declaration used by name");
    assert_ne!(
        bare.1, declared.1,
        "declaration must not reuse the bare call"
    );
}

#[test]
fn self_named_saved_call_stays_distinct_through_a_copy() {
    let direct = "let noise = noise()\nnoise().write(o0)\n";
    let copied = "let noise = noise()\nlet d = noise\nd().write(o0)\n";
    let recopied = "let noise = noise()\nlet d = noise\nlet e = d\ne().write(o0)\n";

    let (direct_id, direct_seed) = seed_of("direct", direct);
    let (copied_id, copied_seed) = seed_of("copied", copied);
    let (recopied_id, recopied_seed) = seed_of("recopied", recopied);

    assert_eq!(direct_id, "synth/noise", "direct effect id");
    assert_eq!(direct_seed, 21, "declaration used directly");
    assert_eq!(copied_id, "synth/noise", "copied effect id");
    assert_eq!(copied_seed, 50, "self-named copy d() seed");
    assert_eq!(recopied_id, "synth/noise", "recopied effect id");
    assert_eq!(recopied_seed, 20, "copy of the copy e() seed");
    assert_ne!(
        copied_seed, direct_seed,
        "copy must not draw as the declaration"
    );
    assert_ne!(recopied_seed, copied_seed, "copy of the copy must differ");
}

#[test]
fn self_named_saved_call_with_id_keeps_the_copy_distinct() {
    let body = "let noise = noise(_id: \"q\")\nlet d = noise\nd().write(o0)\n";
    let (effect_id, seed) = seed_of("named id copy", body);
    assert_eq!(effect_id, "synth/noise", "named id copy effect id");
    assert_eq!(seed, 83, "named id copy d() seed");
}
