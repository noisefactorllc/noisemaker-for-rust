use noisemaker_cpu::ParamValue;
use noisemaker_cpu::dsl::{RenderStep, compile_dsl};

// A `let`-authored `_id:` names one element, so using the partial (directly or
// through `let b = a`) more than once reports S011 at the declaration's own
// `_id:` string, not at a use site.
const DECLARED: &str = "search synth\nseed 7\nlet a = noise(_id: \"k\")\nlet b = a\n";

#[test]
fn alias_and_direct_reuse_both_report_s011_at_the_declaration() {
    for (label, body) in [
        (
            "aliased let partial",
            "a().write(o1)\nb().write(o0)\nrender(o0)\n",
        ),
        (
            "direct let partial",
            "a().write(o0)\na().write(o1)\nrender(o0)\n",
        ),
    ] {
        let source = format!("{DECLARED}{body}");
        let error = compile_dsl(&source, label).unwrap_err();
        assert!(
            error.message.contains("S011"),
            "{label}: expected S011, got: {}",
            error.message
        );
        assert_eq!(
            (error.line, error.column),
            (3, 20),
            "{label}: expected the declaration label 3:20, got {}:{} ({})",
            error.line,
            error.column,
            error.message
        );
    }
}

// The label belongs to `b`. The labelled call `b` takes one occurrence of
// `noise`, so `c`, saved after it without a label, takes the next one and draws
// 66. Without `b` it draws 32.
const LABELLED: &str = "search synth, mixer\nseed 7\nlet a = noise().noise()\nlet b = a(_id: \"q\")\nlet c = a()\nlet a = noise\nlet d = c\n";

// The label belongs to `c`, a separate call saved twice: `d` and `e` are both
// copies of it, so drawing both reports S011 at the written `_id:` string.
const LABEL_SAVED_TWICE: &str = "search synth, mixer\nseed 7\nlet a = noise().noise()\nlet c = a(_id: \"q\")\nlet a = noise\nlet d = c\nlet e = c\n";

fn noise_seed(source: &str, label: &str) -> i32 {
    let plan = compile_dsl(source, label).expect("source must compile");
    assert!(
        plan.diagnostics.is_empty(),
        "{label}: unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let RenderStep::Effect {
        effect_id, params, ..
    } = &plan.chains[0].steps[0]
    else {
        panic!("{label}: expected a leading effect step");
    };
    assert!(effect_id.ends_with("noise"), "{label}: {effect_id}");
    match params["seed"] {
        ParamValue::Int(seed) => seed,
        ref other => panic!("{label}: unexpected seed {other:?}"),
    }
}

#[test]
fn copy_saved_after_a_labelled_call_takes_the_next_occurrence() {
    let source = format!("{LABELLED}d().write(o0)\nrender(o0)\n");
    assert_eq!(noise_seed(&source, "copy after a labelled call"), 66);
}

#[test]
fn copy_without_the_labelled_call_draws_32() {
    let unlabelled = "search synth, mixer\nseed 7\nlet a = noise().noise()\nlet c = a()\nlet a = noise\nlet d = c\n";
    let source = format!("{unlabelled}d().write(o0)\nrender(o0)\n");
    assert_eq!(noise_seed(&source, "copy without the labelled call"), 32);
}

#[test]
fn two_copies_of_one_saved_call_draw_the_same_seed() {
    let source = format!("{LABELLED}let e = c\nd().write(o0)\ne().write(o1)\nrender(o0)\n");
    let plan =
        compile_dsl(&source, "two copies of one saved call").expect("both copies must compile");
    assert!(
        plan.diagnostics.is_empty(),
        "unexpected diagnostics {:?}",
        plan.diagnostics
    );
    assert_eq!(plan.chains.len(), 2, "expected two output chains");
    for chain in &plan.chains {
        let RenderStep::Effect { params, .. } = &chain.steps[0] else {
            panic!("expected a leading effect step");
        };
        assert_eq!(params["seed"], ParamValue::Int(66));
    }
}

#[test]
fn two_copies_of_a_labelled_call_report_s011_at_the_written_label() {
    let source = format!("{LABEL_SAVED_TWICE}d().write(o0)\ne().write(o1)\nrender(o0)\n");
    let error = compile_dsl(&source, "two copies of a labelled call").unwrap_err();
    assert!(
        error.message.contains("S011"),
        "expected S011, got: {}",
        error.message
    );
    assert_eq!(
        (error.line, error.column),
        (4, 16),
        "expected the written label 4:16, got {}:{} ({})",
        error.line,
        error.column,
        error.message
    );
}

#[test]
fn one_copy_of_a_labelled_call_draws_93() {
    let source = format!("{LABEL_SAVED_TWICE}d().write(o0)\nrender(o0)\n");
    assert_eq!(noise_seed(&source, "one copy of a labelled call"), 93);
}

#[test]
fn single_use_of_the_aliased_partial_keeps_the_declaration_seed() {
    let source = format!("{DECLARED}b().write(o0)\nrender(o0)\n");
    let plan = compile_dsl(&source, "single use").expect("single use must compile");
    assert!(
        plan.diagnostics.is_empty(),
        "unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let RenderStep::Effect {
        effect_id, params, ..
    } = &plan.chains[0].steps[0]
    else {
        panic!("expected a leading effect step");
    };
    assert!(effect_id.ends_with("noise"), "{effect_id}");
    assert_eq!(params["seed"], ParamValue::Int(28));
}
