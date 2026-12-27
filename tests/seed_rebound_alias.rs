//! A copied effect binding keeps its declaration seed, but it still consumes a
//! let binding index: a later `let d = noise()` that shadows the copy draws
//! under the next key, not the copy's.

use noisemaker_cpu::{ParamValue, RenderStep, compile_dsl};

fn final_seed(label: &str, middle: &str) -> i32 {
    let source = format!(
        "search synth\n\
         seed 7\n\
         let a = noise()\n\
         {middle}\
         let d = noise()\n\
         d().write(o0)\n\
         render(o0)\n"
    );
    let plan = compile_dsl(&source, label).unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "{label}: unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let steps = &plan.chains.last().expect("statement chain").steps;
    assert_eq!(steps.len(), 2, "{label}: expected noise and write steps");
    let RenderStep::Effect {
        effect_id, params, ..
    } = &steps[0]
    else {
        panic!("{label}: expected effect step");
    };
    assert!(effect_id.ends_with("noise"), "{label}: {effect_id}");
    match params.get("seed") {
        Some(ParamValue::Int(seed)) => *seed,
        other => panic!("{label}: expected int seed, got {other:?}"),
    }
}

#[test]
fn shadowed_copy_keeps_the_new_effect_seed() {
    let cases: [(&str, &str, i32); 4] = [
        ("empty", "", 71),
        ("one copy", "let d = a\n", 47),
        ("two copies", "let d = a\nlet d = a\n", 79),
        ("one shadow", "let d = noise()\n", 50),
    ];
    for (label, middle, expected) in cases {
        assert_eq!(final_seed(label, middle), expected, "{label}");
    }
}
