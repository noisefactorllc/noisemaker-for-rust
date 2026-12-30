//! `%` modulo parity in the 2.x DSL value grammar.
//!
//! `%` is a multiplicative operator, so it binds at the precedence of `*` and
//! `/` and folds left-to-right (`10 % 6 % 3` is `(10 % 6) % 3`). The remainder
//! is the truncating binary64 one: the sign follows the dividend
//! (`-7 % 3 == -1`, `7 % -3 == 1`), a fractional dividend keeps its fraction
//! (`5.5 % 2 == 1.5`), and a zero divisor is NaN rather than a panic. The
//! arrow-function scalar grammar shares the operator table, so an arrow body
//! must agree with the same expression written as a plain value.

use std::collections::BTreeMap;

use super::parse::{DslChainElement, parse_dsl};
use super::state::Frame;
use super::{DslValue, RenderPlan, RenderStep, ScalarExpression, StateParameter, compile_dsl};
use crate::catalog::{EffectDefinition, ParameterSpec};
use crate::{ParamValue, RenderOptions, Value};

fn program(body: &str) -> String {
    format!("search synth\n{body}.write(o0)\nrender(o0)\n")
}

fn plan(body: &str) -> RenderPlan {
    compile_dsl(&program(body), "modulo.dsl").expect("program compiles")
}

fn param(plan: &RenderPlan, effect_id: &str, name: &str) -> ParamValue {
    plan.chains
        .iter()
        .flat_map(|chain| chain.steps.iter())
        .find_map(|step| match step {
            RenderStep::Effect {
                effect_id: id,
                params,
                ..
            } if id == effect_id => Some(params[name].clone()),
            _ => None,
        })
        .unwrap_or_else(|| panic!("expected a {effect_id} step"))
}

// `hueRotation` is an unbounded float on `synth/noise`, so it keeps the raw
// remainder instead of an integer coercion hiding it.
fn float_value(expression: &str) -> f32 {
    let source = format!("noise(hueRotation: {expression})");
    match param(&plan(&source), "synth/noise", "hueRotation") {
        ParamValue::Float(value) => value,
        other => panic!("expected a float, got {other:?}"),
    }
}

fn int_speed(expression: &str) -> i32 {
    let source = format!("noise(speed: {expression})");
    match param(&plan(&source), "synth/noise", "speed") {
        ParamValue::Int(value) => value,
        other => panic!("expected an int, got {other:?}"),
    }
}

fn first_call_value(expression: &str, name: &str) -> DslValue {
    let source = format!("noise({name}: {expression})");
    let parsed = parse_dsl(&program(&source), "modulo.dsl").expect("program parses");
    let chain = parsed.chains.into_iter().next().expect("one chain");
    match chain.calls.into_iter().next().expect("one call") {
        DslChainElement::Call(call) => {
            call.args
                .into_iter()
                .find(|arg| arg.name.as_deref() == Some(name))
                .unwrap_or_else(|| panic!("no argument {name}"))
                .value
        }
        other => panic!("expected a call, got {other:?}"),
    }
}

// `(operator, left, right)` of a binary node, so precedence and associativity
// are pinned on the tree instead of only on the folded number.
fn binary(value: &DslValue) -> (&str, &DslValue, &DslValue) {
    match value {
        DslValue::Binary {
            operator,
            left,
            right,
            ..
        } => (operator.as_str(), left.as_ref(), right.as_ref()),
        other => panic!("expected a binary node, got {other:?}"),
    }
}

fn number(value: &DslValue) -> f64 {
    match value {
        DslValue::Number(value) => *value,
        other => panic!("expected a number, got {other:?}"),
    }
}

fn arrow_expression(expression: &str, name: &str) -> ScalarExpression {
    match first_call_value(expression, name) {
        DslValue::Function(expr) => *expr,
        other => panic!("expected an arrow function, got {other:?}"),
    }
}

fn definition() -> &'static EffectDefinition {
    crate::catalog::effect_catalog()
        .expect("embedded catalog")
        .effects
        .get("synth/noise")
        .expect("synth/noise is in the catalog")
}

// Unbounded specs, so `resolve` reports the raw value: an int spec only adds
// the discrete-int rounding and the finiteness check.
fn spec(parameter_type: &str) -> ParameterSpec {
    ParameterSpec {
        parameter_type: parameter_type.to_owned(),
        default: serde_json::Value::Null,
        uniform: None,
        define: None,
        metadata: BTreeMap::new(),
    }
}

fn resolve(
    expression: ScalarExpression,
    spec: &ParameterSpec,
) -> Result<Value, crate::RenderError> {
    let options = RenderOptions::default();
    StateParameter {
        expression,
        call_seed: 7,
    }
    .resolve(Frame::new(&options, false), definition(), "probe", spec)
}

#[test]
fn positive_negative_and_fractional_remainders() {
    assert_eq!(float_value("7 % 3"), 1.0);
    assert_eq!(float_value("7 % -3"), 1.0);
    assert_eq!(float_value("5.5 % 2"), 1.5);
    // Every catalog float here is non-negative, so the negative dividend is
    // pinned on an unbounded spec in `arrow_body_modulo_matches_the_value_path`.
    assert_eq!(int_speed("7 % 3"), 1);
    assert_eq!(int_speed("7 % -3"), 1);
    // A negative remainder is clamped by this catalog parameter's own bound,
    // so the sign is pinned on the float path and on the unbounded int spec
    // in `arrow_body_modulo_matches_the_value_path`.
    assert_eq!(float_value("7 % 3"), int_speed("7 % 3") as f32);
}

#[test]
fn modulo_folds_with_multiplicative_precedence() {
    assert_eq!(float_value("1 + 7 % 3 * 2"), 3.0);
    assert_eq!(float_value("10 % 6 % 3"), 1.0);
}

#[test]
fn modulo_tree_groups_like_multiplication_and_stays_left_associative() {
    // `1 + 7 % 3 * 2` is `1 + ((7 % 3) * 2)`.
    let tree = first_call_value("1 + 7 % 3 * 2", "hueRotation");
    let (operator, left, right) = binary(&tree);
    assert_eq!(operator, "+");
    assert_eq!(number(left), 1.0);
    let (operator, inner_left, inner_right) = binary(right);
    assert_eq!(operator, "*");
    assert_eq!(number(inner_right), 2.0);
    let (operator, remainder_left, remainder_right) = binary(inner_left);
    assert_eq!(operator, "%");
    assert_eq!(number(remainder_left), 7.0);
    assert_eq!(number(remainder_right), 3.0);

    // `10 % 6 % 3` is `(10 % 6) % 3`, not `10 % (6 % 3)`.
    let tree = first_call_value("10 % 6 % 3", "hueRotation");
    let (operator, left, right) = binary(&tree);
    assert_eq!(operator, "%");
    assert_eq!(number(right), 3.0);
    let (operator, inner_left, inner_right) = binary(left);
    assert_eq!(operator, "%");
    assert_eq!(number(inner_left), 10.0);
    assert_eq!(number(inner_right), 6.0);
}

#[test]
fn division_stays_real_and_does_not_fall_into_modulo() {
    assert_eq!(float_value("1 / 4"), 0.25);
    let tree = first_call_value("1 / 4", "hueRotation");
    let (operator, left, right) = binary(&tree);
    assert_eq!(operator, "/");
    assert_eq!(number(left), 1.0);
    assert_eq!(number(right), 4.0);
}

#[test]
fn zero_divisor_is_a_diagnostic_not_a_panic() {
    // `7 % 0` reaches the float parameter as NaN and is reported, not trapped.
    let diagnostics = plan("noise(scaleX: 7 % 0)").diagnostics;
    assert!(
        diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("NaN")),
        "{diagnostics:?}"
    );
    // The same expression on an int parameter reaches the scalar path and is a
    // finite-number error there.
    let expression = arrow_expression("() => 7 % 0", "speed");
    let error = resolve(expression, &spec("int")).expect_err("a NaN cannot become an int");
    assert!(error.to_string().contains("finite"), "{error}");
}

#[test]
fn arrow_body_modulo_matches_the_value_path() {
    // `7 % 3 + 1` is `(7 % 3) + 1` in the value grammar...
    assert_eq!(float_value("7 % 3 + 1"), 2.0);
    // ...and the arrow grammar builds the same shape and evaluates the same.
    let arrow = arrow_expression("() => 7 % 3 + 1", "hueRotation");
    assert!(matches!(&arrow, ScalarExpression::Binary(op, ..) if op == "+"));
    assert_eq!(
        resolve(arrow, &spec("float")).expect("arrow resolves"),
        Value::Float(2.0)
    );

    // Sign and fraction survive the scalar evaluator too.
    for (expression, expected) in [("-7 % 3", -1.0), ("7 % -3", 1.0), ("5.5 % 2", 1.5)] {
        let arrow = arrow_expression(&format!("() => {expression}"), "hueRotation");
        assert_eq!(
            resolve(arrow, &spec("float")).expect("arrow resolves"),
            Value::Float(expected),
            "{expression}"
        );
    }
    // Integer arrow states truncate through the discrete-int coercion.
    for (expression, expected) in [("7 % 3", 1), ("-7 % 3", -1)] {
        let arrow = arrow_expression(&format!("() => {expression}"), "speed");
        assert_eq!(
            resolve(arrow, &spec("int")).expect("arrow resolves"),
            Value::Int(expected),
            "{expression}"
        );
    }
}

#[test]
fn modulo_folds_as_a_literal_seed_and_a_zero_divisor_is_s012() {
    // `_seed` reduces literal value expressions through `local_seed`, so `%`
    // must fold there too: `1 + 7 % 3` is the whole number 2.
    plan("noise(scaleX: 1, _seed: 1 + 7 % 3)");
    plan("noise(scaleX: 1, _seed: 10 % 6 % 3)");
    let error = compile_dsl(&program("noise(scaleX: 1, _seed: 7 % 0)"), "modulo.dsl")
        .expect_err("a zero remainder has no whole-number seed");
    assert!(error.message.contains("S012"), "{}", error.message);
}
