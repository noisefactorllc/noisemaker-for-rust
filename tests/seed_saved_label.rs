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
