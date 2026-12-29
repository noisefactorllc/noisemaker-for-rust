//! A saved draw passed bare to a partial `blendMode` call
//! (`let d = blendMode(blendTex: c)`) must keep the producer that `c` captured
//! at save time, even after the callee name it was copied from is rebound.

use super::{RenderStep, compile_dsl};

const HEADER: &str = "search synth, mixer\nseed 7\n";

// Effect ids plus the effect ids of every chain argument, in order. Saved-draw
// resolution shows up here: an unresolved bare call re-expands the rebound name
// (or is refused outright), while the captured draw keeps its single producer.
fn signature(body: &str) -> Vec<String> {
    let source = format!("{HEADER}{body}\nrender(o0)\n");
    let plan = compile_dsl(&source, "<partial-blend-test>")
        .unwrap_or_else(|error| panic!("{body:?}: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "{body:?}: {:?}",
        plan.diagnostics
    );
    let mut out = Vec::new();
    for chain in &plan.chains {
        for step in &chain.steps {
            if let RenderStep::Effect {
                effect_id,
                inline_chains,
                ..
            } = step
            {
                out.push(effect_id.clone());
                for inline in inline_chains {
                    for step in &inline.chain.steps {
                        if let RenderStep::Effect { effect_id, .. } = step {
                            out.push(format!("arg:{effect_id}"));
                        }
                    }
                }
            }
        }
    }
    out
}

#[test]
fn partial_blend_accepts_a_saved_draw_after_the_callee_is_rebound() {
    let head = "let a = noise().noise()\nlet c = a()\n";
    let tail = "let d = blendMode(blendTex: {tex})\nsolid().d().write(o0)";
    let control = format!(
        "{head}let t = c\nlet a = noise\n{}",
        tail.replace("{tex}", "t")
    );
    let saved = format!("{head}let a = noise\n{}", tail.replace("{tex}", "c"));
    let control = signature(&control);
    let plan = signature(&saved);
    assert_eq!(
        control,
        vec!["synth/solid", "mixer/blendMode", "arg:synth/noise"]
    );
    assert_eq!(
        plan, control,
        "blendTex: c must draw like the let t = c copy"
    );

    // Without the rebind the captured callee is still unknown, so the bare copy
    // is refused exactly like the unrenamed control: the rebind is what makes
    // the saved draw nameable, not a blanket acceptance of bare arguments.
    for body in [
        format!("{head}{}", tail.replace("{tex}", "c")),
        format!("{head}let t = c\n{}", tail.replace("{tex}", "t")),
    ] {
        let source = format!("{HEADER}{body}\nrender(o0)\n");
        let error = compile_dsl(&source, "<partial-blend-test>")
            .expect_err("an unbound callee must stay an unknown effect");
        assert_eq!(
            error.message, "Unknown effect \"a\" in search namespaces synth, mixer",
            "{body:?}"
        );
    }
}
