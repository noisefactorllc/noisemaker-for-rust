//! Unary minus/plus and nested call arguments in the 2.x value grammar.
//!
//! A sign is its own operator token, so a signed literal is a `Unary` node over
//! a positive number, signs stack left-to-right (`--1`), and every nested
//! argument position (vector literals, call arguments, parentheses) follows the
//! same rule. There is no exponent grammar, so `-1e-3` is a located parse error
//! rather than a mis-tokenized number or a panic.

use super::parse::{DslChainElement, parse_dsl};
use super::{DslValue, compile_dsl};

fn program(body: &str) -> String {
    format!("search synth\nseed 3\n{body}\nrender(o0)\n")
}

fn first_call(body: &str) -> super::parse::DslCall {
    let parsed = parse_dsl(&program(body), "unary.dsl").expect("program parses");
    let chain = parsed.chains.into_iter().next().expect("one chain");
    match chain.calls.into_iter().next().expect("one call") {
        DslChainElement::Call(call) => call,
        other => panic!("expected a call, got {other:?}"),
    }
}

fn value_of(body: &str, name: &str) -> DslValue {
    first_call(body)
        .args
        .into_iter()
        .find(|arg| arg.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no argument {name} in {body}"))
        .value
}

fn messages(body: &str) -> Vec<String> {
    compile_dsl(&program(body), "unary.dsl")
        .expect("program compiles")
        .diagnostics
        .into_iter()
        .map(|diagnostic| diagnostic.message)
        .collect()
}

// The operator of a unary node and the value it applies to.
fn applied(value: &DslValue) -> (&str, &DslValue) {
    match value {
        DslValue::Unary {
            operator, argument, ..
        } => (operator.as_str(), argument.as_ref()),
        other => panic!("expected a unary node, got {other:?}"),
    }
}

fn number(value: &DslValue) -> f64 {
    match value {
        DslValue::Number(value) => *value,
        other => panic!("expected a number, got {other:?}"),
    }
}

#[test]
fn unary_nested_negative_and_positive_literals_keep_their_sign() {
    // `-0.5` is a minus token plus the positive literal 0.5, and `+2.0` keeps
    // the explicit plus rather than folding it away.
    let negative = value_of("noise(scaleX: -0.5).write(o0)", "scaleX");
    let (operator, operand) = applied(&negative);
    assert_eq!(operator, "-");
    assert_eq!(number(operand), 0.5);
    let positive = value_of("noise(scaleX: +2.0).write(o0)", "scaleX");
    let (operator, operand) = applied(&positive);
    assert_eq!(operator, "+");
    assert_eq!(number(operand), 2.0);
    // The sign survives into compilation: the clamp diagnostic keeps it.
    assert_eq!(
        messages("noise(scaleX: -0.5).write(o0)"),
        vec!["Argument out of range for 'scaleX' in noise() (got -0.5, clamped to 1)".to_string()]
    );
    // A value inside the accepted range compiles with no diagnostic at all.
    assert!(messages("noise(scaleX: +2.0).write(o0)").is_empty());
}

#[test]
fn unary_nested_stacked_signs_apply_innermost_first() {
    // `--1` nests two unary nodes, so it evaluates to 1 and stays in range.
    let outer = value_of("noise(scaleX: --1).write(o0)", "scaleX");
    let (operator, operand) = applied(&outer);
    assert_eq!(operator, "-");
    let (inner_operator, innermost) = applied(operand);
    assert_eq!(inner_operator, "-");
    assert_eq!(number(innermost), 1.0);
    assert!(messages("noise(scaleX: --1).write(o0)").is_empty());
    // `--0.5` cancels to 0.5, which the clamp diagnostic reports without signs.
    assert_eq!(
        messages("noise(scaleX: --0.5).write(o0)"),
        vec!["Argument out of range for 'scaleX' in noise() (got 0.5, clamped to 1)".to_string()]
    );
    // Three signs nest three deep and evaluate to -2.
    let triple = value_of("noise(scaleX: -(-(-2))).write(o0)", "scaleX");
    let (operator, operand) = applied(&triple);
    assert_eq!(operator, "-");
    let (operator, operand) = applied(operand);
    assert_eq!(operator, "-");
    let (operator, operand) = applied(operand);
    assert_eq!(operator, "-");
    assert_eq!(number(operand), 2.0);
    assert_eq!(
        messages("noise(scaleX: -(-(-2))).write(o0)"),
        vec!["Argument out of range for 'scaleX' in noise() (got -2, clamped to 1)".to_string()]
    );
}

#[test]
fn unary_nested_negative_vector_components_stay_signed() {
    // Signed components inside `vec2(...)` are unary nodes, not negative
    // literals, and the vector keeps its width and order.
    let vector = value_of("noise(scaleX: vec2(-1, -0.5)).write(o0)", "scaleX");
    let DslValue::Vector { width, values, .. } = &vector else {
        panic!("expected a vector, got {vector:?}");
    };
    assert_eq!(*width, 2);
    assert_eq!(values.len(), 2);
    let (operator, operand) = applied(&values[0]);
    assert_eq!(operator, "-");
    assert_eq!(number(operand), 1.0);
    let (operator, operand) = applied(&values[1]);
    assert_eq!(operator, "-");
    assert_eq!(number(operand), 0.5);
}

#[test]
fn unary_nested_call_arguments_keep_signs_at_every_depth() {
    // A signed argument of a nested call is a unary node.
    let outer = value_of("noise(scaleX: pick(1, -0.5)).write(o0)", "scaleX");
    let DslValue::Call(outer) = &outer else {
        panic!("expected a call, got {outer:?}");
    };
    assert_eq!(outer.name, "pick");
    assert_eq!(number(&outer.args[0].value), 1.0);
    let (operator, operand) = applied(&outer.args[1].value);
    assert_eq!(operator, "-");
    assert_eq!(number(operand), 0.5);
    // `pick(1, pick(2, -0.5))` nests two argument lists deep.
    let deepest = value_of("noise(scaleX: pick(1, pick(2, -0.5))).write(o0)", "scaleX");
    let DslValue::Call(deepest) = &deepest else {
        panic!("expected a call, got {deepest:?}");
    };
    let DslValue::Call(inner) = &deepest.args[1].value else {
        panic!("expected a nested call");
    };
    assert_eq!(inner.name, "pick");
    assert_eq!(number(&inner.args[0].value), 2.0);
    let (operator, operand) = applied(&inner.args[1].value);
    assert_eq!(operator, "-");
    assert_eq!(number(operand), 0.5);
}

#[test]
fn unary_nested_parenthesized_expressions_bind_tighter_than_binary_operators() {
    // `1 - -0.5` is a subtraction whose right operand is unary minus.
    let difference = value_of("noise(scaleX: 1 - -0.5).write(o0)", "scaleX");
    let DslValue::Binary {
        operator,
        left,
        right,
        ..
    } = &difference
    else {
        panic!("expected a binary node, got {difference:?}");
    };
    assert_eq!(operator, "-");
    assert_eq!(number(left), 1.0);
    let (operator, operand) = applied(right);
    assert_eq!(operator, "-");
    assert_eq!(number(operand), 0.5);
    // `-(1 + 2) * -2` negates the parenthesized sum, then multiplies by -2.
    let product = value_of("noise(scaleX: -(1 + 2) * -2).write(o0)", "scaleX");
    let DslValue::Binary {
        operator,
        left,
        right,
        ..
    } = &product
    else {
        panic!("expected a binary node, got {product:?}");
    };
    assert_eq!(operator, "*");
    let (operator, grouped) = applied(left);
    assert_eq!(operator, "-");
    let DslValue::Binary {
        operator,
        left,
        right: sum_right,
        ..
    } = grouped
    else {
        panic!("expected a parenthesized sum");
    };
    assert_eq!(operator, "+");
    assert_eq!(number(left), 1.0);
    assert_eq!(number(sum_right), 2.0);
    let (operator, operand) = applied(right);
    assert_eq!(operator, "-");
    assert_eq!(number(operand), 2.0);
    assert!(messages("noise(scaleX: -(1 + 2) * -2).write(o0)").is_empty());
}

#[test]
fn unary_nested_exponent_spellings_error_at_the_stray_identifier() {
    // With no exponent grammar `-1e-3` lexes as `-`, `1`, `e`, `-`, `3`; the
    // parser reports the stray identifier at its own column and never panics.
    for body in [
        "noise(scaleX: -1e-3).write(o0)",
        "noise(scaleX: +1e-3).write(o0)",
    ] {
        let error = parse_dsl(&program(body), "unary.dsl").unwrap_err();
        assert_eq!(
            (error.line, error.column, error.message.as_str()),
            (3, 17, "Expected \")\""),
            "{body}"
        );
        assert!(
            compile_dsl(&program(body), "unary.dsl").is_err(),
            "{body}: the parser rejects it, so nothing reaches the compiler"
        );
    }
    // The decimal spelling of the same value parses and keeps its sign.
    let decimal = value_of("noise(scaleX: -0.001).write(o0)", "scaleX");
    let (operator, operand) = applied(&decimal);
    assert_eq!(operator, "-");
    assert_eq!(number(operand), 0.001);
}

// A run of signs is bounded at 512 by the 2.x reference: 512 signs parse at the
// top level of a statement and 513 are rejected, while inside a call (one
// enclosing argument context) 511 signs parse and 512 are rejected. The check
// counts the enclosing call arguments, so the reported location is the sign that
// exceeds the budget, and each independent expression starts fresh.
const UNARY_LIMIT: usize = 512;

fn signs(count: usize, sign: &str) -> String {
    format!("{}1", sign.repeat(count))
}

fn unary_error(body: &str) -> (String, usize, usize) {
    match parse_dsl(&program(body), "unary.dsl") {
        Ok(_) => panic!("{body} unexpectedly parses"),
        Err(error) => (error.message, error.line, error.column),
    }
}

#[test]
fn unary_run_limit_at_top_level() {
    assert!(
        parse_dsl(
            &program(&format!("let a = {}", signs(UNARY_LIMIT, "-"))),
            "u.dsl"
        )
        .is_ok()
    );
    assert!(
        parse_dsl(
            &program(&format!("let a = {}", signs(UNARY_LIMIT, "+"))),
            "u.dsl"
        )
        .is_ok()
    );
    let (message, line, column) = unary_error(&format!("let a = {}", signs(UNARY_LIMIT + 1, "-")));
    assert_eq!(message, "Maximum nesting of 512 exceeded");
    // Two header lines put the body on line 3, so the rejected sign is the
    // 513th '-' of the body.
    assert_eq!((line, column), (3, 8 + UNARY_LIMIT + 1));
    // A 1000-sign run fails at the sign that exceeds the budget, not later.
    let (message, line, column) = unary_error(&format!("let a = {}", signs(1000, "-")));
    assert_eq!(message, "Maximum nesting of 512 exceeded");
    assert_eq!((line, column), (3, 8 + UNARY_LIMIT + 1));
}

#[test]
fn unary_run_limit_inside_a_call() {
    assert!(
        parse_dsl(
            &program(&format!("noise({})", signs(UNARY_LIMIT - 1, "-"))),
            "u.dsl"
        )
        .is_ok()
    );
    let (message, line, column) = unary_error(&format!("noise({})", signs(UNARY_LIMIT, "-")));
    assert_eq!(message, "Maximum nesting of 512 exceeded");
    assert_eq!((line, column), (3, 6 + UNARY_LIMIT));
    let plus = unary_error(&format!("noise({})", signs(UNARY_LIMIT, "+")));
    assert_eq!(plus.0, "Maximum nesting of 512 exceeded");
}

#[test]
fn unary_run_limit_inside_a_vector_literal() {
    // `vec2(...)` is an enclosing call context like any other, so its argument
    // slots leave one sign fewer than a statement-level expression.
    for width in 2..=4 {
        let name = format!("vec{width}");
        let filler = vec!["0"; width - 1].join(", ");
        assert!(
            parse_dsl(
                &program(&format!(
                    "let a = {name}({}, {filler})",
                    signs(UNARY_LIMIT - 1, "-")
                )),
                "u.dsl"
            )
            .is_ok()
        );
        let (message, line, column) = unary_error(&format!(
            "let a = {name}({}, {filler})",
            signs(UNARY_LIMIT, "-")
        ));
        assert_eq!(message, "Maximum nesting of 512 exceeded", "{name}");
        assert_eq!((line, column), (3, 13 + UNARY_LIMIT), "{name}");
    }
    // A vector literal inside a vector literal adds a second context.
    assert!(
        parse_dsl(
            &program(&format!(
                "let a = vec2(vec2({}, 0), 0)",
                signs(UNARY_LIMIT - 2, "-")
            )),
            "u.dsl"
        )
        .is_ok()
    );
    assert_eq!(
        unary_error(&format!(
            "let a = vec2(vec2({}, 0), 0)",
            signs(UNARY_LIMIT - 1, "-")
        ))
        .0,
        "Maximum nesting of 512 exceeded"
    );
    // Each slot starts over, and an empty literal leaves the count where it was.
    assert!(
        parse_dsl(
            &program(&format!(
                "let a = vec2({}, {})",
                signs(UNARY_LIMIT - 1, "-"),
                signs(UNARY_LIMIT - 1, "-")
            )),
            "u.dsl"
        )
        .is_ok()
    );
    assert!(parse_dsl(&program("let a = vec2()"), "u.dsl").is_ok());
    assert_eq!(
        unary_error(&format!(
            "let a = vec2({}, {})",
            signs(UNARY_LIMIT, "-"),
            signs(1, "-")
        ))
        .0,
        "Maximum nesting of 512 exceeded"
    );
}

#[test]
fn unary_limit_counts_nested_contexts_and_resets() {
    // Each enclosing call is one context, so a call inside a call argument
    // leaves 510 signs rather than 511.
    assert!(
        parse_dsl(
            &program(&format!("noise(outer({}, 1))", signs(UNARY_LIMIT - 2, "-"))),
            "u.dsl"
        )
        .is_ok()
    );
    assert_eq!(
        unary_error(&format!("noise(outer({}, 1))", signs(UNARY_LIMIT - 1, "-"))).0,
        "Maximum nesting of 512 exceeded"
    );
    // The same budget applies to a call reached through a chain step.
    assert_eq!(
        unary_error(&format!(
            "noise(2).blur(amount: {})",
            signs(UNARY_LIMIT, "-")
        ))
        .0,
        "Maximum nesting of 512 exceeded"
    );
    // Independent expressions each get the whole budget.
    let both = format!(
        "let a = {}\nlet b = {}",
        signs(UNARY_LIMIT, "-"),
        signs(UNARY_LIMIT, "-")
    );
    assert!(parse_dsl(&program(&both), "u.dsl").is_ok());
    assert!(
        parse_dsl(
            &program(&format!(
                "noise({}, {})",
                signs(UNARY_LIMIT - 1, "-"),
                signs(UNARY_LIMIT - 1, "-")
            )),
            "u.dsl"
        )
        .is_ok()
    );
}

#[test]
fn short_runs_keep_the_unary_tree() {
    // Normal signs and flat chains are untouched: a sign still folds to a
    // `Unary` node over the next sign's value.
    let value = first_call("noise(---1)")
        .args
        .into_iter()
        .next()
        .expect("one argument")
        .value;
    assert!(matches!(value, DslValue::Unary { .. }));
    assert!(parse_dsl(&program("noise(a: 1 - 1, b: 2 + 3)"), "u.dsl").is_ok());
}
