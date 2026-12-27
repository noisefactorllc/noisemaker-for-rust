//! A let that copies a saved chain call must draw its seed from the copy's own
//! binding index, not from the index the chain already took when declared.
//! `held::copy` re-declares a keyless partial through `partial()`, which counts
//! the new name once with `let_key(name, true)`.

use noisemaker_cpu::{ParamValue, RenderStep, compile_dsl};

fn seeds(steps: &[RenderStep], out: &mut Vec<i32>) {
    for step in steps {
        if let RenderStep::Effect {
            params,
            inline_chains,
            ..
        } = step
        {
            if let Some(ParamValue::Int(seed)) = params.get("seed") {
                out.push(*seed);
            }
            for inline in inline_chains {
                seeds(&inline.chain.steps, out);
            }
        }
    }
}

fn probe(label: &str, body: &str) -> Result<Vec<i32>, String> {
    let source = format!("search synth, mixer\nseed 7\n{body}");
    let plan = compile_dsl(&source, label).map_err(|error| error.message)?;
    assert!(
        plan.diagnostics.is_empty(),
        "{label}: unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let mut out = Vec::new();
    for chain in &plan.chains {
        seeds(&chain.steps, &mut out);
    }
    Ok(out)
}

fn rendered(label: &str, body: &str) -> Vec<i32> {
    probe(label, body).unwrap_or_else(|error| panic!("{label}: {error}"))
}

const CHAIN: &str = "let a = blendMode(blendTex: noise()).noise()\n";
const TAIL: &str = "let b = noise()\nb().write(o0)\nrender(o0)\n";

#[test]
fn no_middle_binding_draws_the_next_seed() {
    let body = format!("{CHAIN}{TAIL}");
    assert_eq!(rendered("none", &body), vec![2]);
}

#[test]
fn a_reassigned_binding_keeps_the_saved_chain_seed() {
    let cases = [
        ("alias", "let b = a\n"),
        ("call", "let b = a()\n"),
        ("argument", "let b = a(seed:5)\n"),
    ];
    for (label, middle) in cases {
        let body = format!("{CHAIN}{middle}{TAIL}");
        assert_eq!(rendered(label, &body), vec![82], "{label}");
    }
}

#[test]
fn a_called_partial_copies_into_the_next_binding_index() {
    let body = format!("{CHAIN}let c = a()\nlet b = c()\n{TAIL}");
    assert_eq!(rendered("once", &body), vec![82]);
    let body = format!("{CHAIN}let c = a()\nlet b = c()\nlet b = c()\n{TAIL}");
    assert_eq!(rendered("twice", &body), vec![33]);
}

#[test]
fn a_rebound_chain_alias_keeps_the_copied_seed() {
    let body =
        format!("{CHAIN}let c = a()\nlet a = noise()\nlet d = c\nd().write(o0)\nrender(o0)\n");
    assert_eq!(rendered("rebound", &body), vec![60]);
}

#[test]
fn calling_a_compound_chain_without_rebinding_still_fails() {
    let body = format!("{CHAIN}let b = a()\nb().write(o0)\nrender(o0)\n");
    let error = probe("unrebound", &body).expect_err("a compound chain is not callable");
    assert!(error.contains("Unknown effect"), "{error}");
}
