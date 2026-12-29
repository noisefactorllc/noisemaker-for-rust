//! S004 parity: a `let` whose value is the bare `null` or `undefined` literal is
//! rejected wherever it is declared; S003 pending reads and clean lets keep
//! their existing behaviour.

use super::{RenderStep, compile_dsl};
use crate::ParamValue;

const HEADER: &str = "search synth\n";

fn message(source: &str) -> (String, usize, usize) {
    let error = compile_dsl(source, "<test>").expect_err(source);
    (error.message, error.line, error.column)
}

#[test]
fn s004_rejects_null_and_undefined_at_top_level_with_its_location() {
    for word in ["null", "undefined"] {
        let (message, line, column) = message(&format!("{HEADER}let x = {word}\n"));
        assert_eq!(message, "Cannot assign null or undefined", "{word}");
        assert_eq!((line, column), (2, 9), "{word}");
    }
}

#[test]
fn s004_rejects_null_and_undefined_inside_a_part() {
    for word in ["null", "undefined"] {
        let source = format!(
            "{HEADER}part p {{\nlet y = {word}\nnoise(scaleX: 1).write(o0)\n}}\nuse(p)\nnoise(scaleX: 2).write(o1)\n"
        );
        let (message, line, column) = message(&source);
        assert_eq!(message, "Cannot assign null or undefined", "{word}");
        assert_eq!((line, column), (3, 9), "{word}");
    }
}

#[test]
fn s004_location_is_the_value_not_the_let_keyword() {
    let source = format!("{HEADER}let spaced =   undefined\n");
    let (_, line, column) = message(&source);
    // Column 16 is the `u` of `undefined`, not the `l` of `let` (column 1).
    assert_eq!((line, column), (2, 16));
    assert_eq!(&source.lines().nth(1).unwrap()[15..], "undefined");
}

#[test]
fn s003_still_reports_a_pending_read_and_a_clean_let_still_compiles() {
    let (message, _, _) = message(&format!("{HEADER}noise(scaleX: x).write(o0)\nlet x = 20\n"));
    assert_eq!(message, "S003: Variable used before assignment: 'x'");

    let plan = compile_dsl(
        &format!("{HEADER}let x = 10\nnoise(scaleX: x).write(o0)\n"),
        "<test>",
    )
    .expect("clean let compiles");
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
        panic!("expected an effect step");
    };
    assert_eq!(params["scaleX"], ParamValue::Float(10.0));
}
