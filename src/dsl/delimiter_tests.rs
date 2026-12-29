//! Nested delimiters and unmatched-delimiter diagnostics in the 2.x value grammar.
//!
//! `(`, `[` and a call's argument list each recurse through the same value
//! parser, so nesting must be transparent: a group node is not kept, a call in
//! an argument slot stays a chain, and an array element may itself be an array.
//!
//! The rejection cases pin the token that the parser asked for, which is what
//! the 2.x reference reports: a group that is not closed before the `.` names
//! that `.`; a stray `)` closes the argument list early, so the chain cannot
//! start; an array closed by `)` names the `)` where `]` was expected.
//!
//! Codes: this port's delimiter refusals carry no `P001`/`P002` prefix. The
//! only code-bearing parse message on these paths is `P002: Expect ')' at
//! line … col …` for a write's trailing comma (`parse_write_id`). Reporting
//! the reference's `P001`/`P002` labels for the three refusals below would mean
//! changing a public message, which this port keeps verbatim; the tests assert
//! the exact message text and the exact line/column instead, so a later
//! re-coding shows up as a diff.

use super::parse::{DslCall, DslChainElement, DslValue};
use super::{DslError, parse_dsl, unparse_dsl};

// The fixed program whose second line holds the body, so line is always 2.
fn program(body: &str) -> String {
    format!("search synth\n{body}\nrender(o0)\n")
}

fn parse_body(body: &str) -> DslValue {
    let parsed = parse_dsl(&program(body), "delimiters.dsl")
        .unwrap_or_else(|error| panic!("{body}: {error}"));
    let chain = parsed.chains.into_iter().next().expect("one chain");
    match chain.calls.into_iter().next().expect("one call") {
        DslChainElement::Call(call) => call.args.into_iter().next().expect("one argument").value,
        other => panic!("expected a call, got {other:?}"),
    }
}

fn rejection(body: &str) -> DslError {
    parse_dsl(&program(body), "delimiters.dsl").expect_err(body)
}

// The column the error reports must hold the byte the message names, so a
// location cannot drift while the numbers appear to be unchanged.
fn assert_column_holds(body: &str, error: &DslError, target: char) {
    assert_eq!(error.line, 2, "{error}");
    let line = program(body)
        .lines()
        .nth(1)
        .expect("second line")
        .to_string();
    assert_eq!(line.chars().nth(error.column - 1), Some(target), "{error}");
}

// A call in the first argument slot of the first call, with its chain wrapper.
fn first_inner_call(value: &DslValue) -> DslCall {
    let DslValue::Chain(chain) = value else {
        panic!("expected a chain, got {value:?}");
    };
    match chain.calls.first().expect("inner call") {
        DslChainElement::Call(call) => call.clone(),
        other => panic!("expected a call, got {other:?}"),
    }
}

#[test]
fn nested_group_parens_keep_the_expression_and_add_no_node() {
    let grouped = parse_body("noise(scale: (((((1 + 2)))) )).write(o0)");
    let DslValue::Binary {
        operator,
        left,
        right,
        ..
    } = &grouped
    else {
        panic!("expected a binary value, got {grouped:?}");
    };
    assert_eq!(operator, "+");
    assert_eq!(**left, DslValue::Number(1.0));
    assert_eq!(**right, DslValue::Number(2.0));
    // Grouping is not a node, so the reprinted program is the bare sum.
    assert_eq!(
        unparse_dsl(&parse_dsl(&program("noise(scale: (((((1 + 2)))) )).write(o0)"), "d").unwrap()),
        unparse_dsl(&parse_dsl(&program("noise(scale: 1 + 2).write(o0)"), "d").unwrap())
    );
}

#[test]
fn nested_calls_keep_each_inner_call_in_its_argument_slot() {
    let parsed = parse_dsl(
        &program(
            "blend(a: noise(octaves: 2), b: solid(color: vec4(0.1, 0.2, 0.3, 1.0))).write(o0)",
        ),
        "delimiters.dsl",
    )
    .expect("nested calls");
    let DslChainElement::Call(blend) = &parsed.chains[0].calls[0] else {
        panic!(
            "expected the blend call, got {:?}",
            parsed.chains[0].calls[0]
        );
    };
    assert_eq!(blend.name, "blend");
    assert_eq!(blend.args.len(), 2);

    let noise = first_inner_call(&blend.args[0].value);
    assert_eq!(noise.name, "noise");
    assert_eq!(noise.args[0].name.as_deref(), Some("octaves"));
    assert_eq!(noise.args[0].value, DslValue::Number(2.0));

    let solid = first_inner_call(&blend.args[1].value);
    assert_eq!(solid.name, "solid");
    // `vec4(...)` is the value grammar's vector literal, not a call: the nested
    // parentheses are its argument list and keep four component slots.
    let DslValue::Vector { width, values, .. } = &solid.args[0].value else {
        panic!("expected a vector, got {:?}", solid.args[0].value);
    };
    assert_eq!((*width, values.len()), (4, 4));
    assert_eq!(values[3], DslValue::Number(1.0));
}

#[test]
fn nested_arrays_keep_three_levels() {
    let arrays = parse_body("noise(points: [[1, 2], [3, [4, 5]]]).write(o0)");
    let DslValue::Array { values, .. } = &arrays else {
        panic!("expected an array, got {arrays:?}");
    };
    assert_eq!(values.len(), 2);
    assert!(
        matches!(&values[0], DslValue::Array { values, .. }
            if values == &[DslValue::Number(1.0), DslValue::Number(2.0)]),
        "expected [[1, 2], …], got {:?}",
        values[0]
    );
    let DslValue::Array { values: second, .. } = &values[1] else {
        panic!("expected a nested array, got {:?}", values[1]);
    };
    assert_eq!(second.len(), 2);
    assert_eq!(second[0], DslValue::Number(3.0));
    let DslValue::Array { values: third, .. } = &second[1] else {
        panic!("expected a third level, got {:?}", second[1]);
    };
    assert_eq!(third, &[DslValue::Number(4.0), DslValue::Number(5.0)]);
}

#[test]
fn unclosed_group_names_the_dot_that_should_have_closed_it() {
    let body = "noise(scale: (1 + 2).write(o0))";
    let error = rejection(body);
    assert_eq!((error.line, error.column), (2, 21), "{error}");
    assert_eq!(error.message, "Expected \")\"");
    // Column 21 is the `.` of `.write`, the token seen where `)` was required.
    assert_column_holds(body, &error, '.');
}

#[test]
fn extra_close_paren_ends_the_argument_list_before_the_chain() {
    let body = "noise(scale: 1)).write(o0)";
    let error = rejection(body);
    assert_eq!((error.line, error.column), (2, 16), "{error}");
    assert_eq!(error.message, "Expected effect or IO function name");
    // Column 16 is the second `)`, which starts a chain where a name was needed.
    assert_column_holds(body, &error, ')');
}

#[test]
fn unclosed_array_bracket_names_the_paren_where_bracket_was_required() {
    let body = "noise(color: [1, 2).write(o0)";
    let error = rejection(body);
    assert_eq!((error.line, error.column), (2, 19), "{error}");
    assert_eq!(error.message, "Expected \"]\"");
    // Column 19 is the `)`, the token seen where `]` was required.
    assert_column_holds(body, &error, ')');
    // A body that also repeats the trailing `)` ends at the same token.
    let with_trailing = rejection("noise(color: [1, 2).write(o0))");
    assert_eq!(
        (with_trailing.line, with_trailing.column),
        (2, 19),
        "{with_trailing}"
    );
    assert_eq!(with_trailing.message, "Expected \"]\"");
}
