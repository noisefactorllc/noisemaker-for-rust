//! Nested dict/object literals and duplicate keys, checked against the 2.x
//! grammar this parser ports. `{` never opens an object value — only a
//! `subchain(...)` body — so a brace in value position is a missing value at
//! any nesting depth. A repeated key is accepted, kept in source order, and the
//! last occurrence is the one in effect.

use super::parse::{DslChainElement, DslSubchain, parse_dsl};
use super::{DslValue, compile_dsl};

fn program(body: &str) -> String {
    format!("search synth, filter\nseed 3\n{body}\nrender(o0)\n")
}

fn messages(body: &str) -> Vec<String> {
    compile_dsl(&program(body), "objects.dsl")
        .expect("program compiles")
        .diagnostics
        .into_iter()
        .map(|diagnostic| diagnostic.message)
        .collect()
}

// The first call of the single chain a one-statement program defines.
fn first_call(body: &str) -> super::parse::DslCall {
    let parsed = parse_dsl(&program(body), "objects.dsl").expect("program parses");
    let chain = parsed.chains.into_iter().next().expect("one chain");
    match chain.calls.into_iter().next().expect("one call") {
        DslChainElement::Call(call) => call,
        other => panic!("expected a call, got {other:?}"),
    }
}

fn only_subchain(body: &str) -> DslSubchain {
    let parsed = parse_dsl(&program(body), "objects.dsl").expect("program parses");
    parsed
        .chains
        .iter()
        .flat_map(|chain| chain.calls.iter())
        .find_map(|element| match element {
            DslChainElement::Subchain(subchain) => Some(subchain.clone()),
            _ => None,
        })
        .expect("a subchain element")
}

#[test]
fn object_literals_are_not_a_value_at_any_depth() {
    // A brace in a value position has no object form in 2.x, so the value
    // parser reports a missing value instead of inventing a dict. Flat, nested,
    // inside a nested call's argument list, inside an array and in a `let` all
    // fail the same way.
    for body in [
        "noise(options: { scale: 2, seed: 1 }).write(o0)",
        "noise(options: { nested: { inner: 1 } }).write(o0)",
        "noise(tex: solid(color: { r: 1, g: 2 })).write(o0)",
        "noise(scaleX: [{ a: 1 }]).write(o0)",
        "noise(scaleX: [[{ a: 1 }]]).write(o0)",
        "let v = { a: { b: 1 } }\nnoise(seed: 1).write(o0)",
    ] {
        let error = parse_dsl(&program(body), "objects.dsl")
            .err()
            .unwrap_or_else(|| panic!("{body} must not parse"));
        assert_eq!(error.message, "Expected DSL value", "{body}: {error:?}");
        assert_eq!(
            compile_dsl(&program(body), "objects.dsl")
                .err()
                .map(|e| e.message),
            Some("Expected DSL value".to_string()),
            "{body}"
        );
    }
    // The same braces are legal as a subchain body, the only `{` construct 2.x
    // defines, so the rejections above are about position and not about `{`.
    let subchain = only_subchain("noise(seed: 1).subchain(name: \"a\") { .invert() }.write(o0)");
    assert_eq!(subchain.name.as_deref(), Some("a"));
    assert_eq!(subchain.body.len(), 1, "{subchain:?}");
}

#[test]
fn array_literals_nest_but_never_hold_objects() {
    // `[1, [2, 3]]` parses as nested arrays, so the limit under test is the
    // object form and not the brackets.
    let call = first_call("noise(scaleX: [1, [2, 3]])");
    let DslValue::Array { values, .. } = &call.args[0].value else {
        panic!("expected an array literal, got {:?}", call.args[0].value);
    };
    assert_eq!(values.len(), 2);
    let DslValue::Array { values: inner, .. } = &values[1] else {
        panic!("expected a nested array, got {:?}", values[1]);
    };
    assert_eq!(inner.len(), 2, "{inner:?}");
}

#[test]
fn a_duplicate_named_argument_is_kept_and_the_last_value_wins() {
    // Both arguments survive parsing, in source order, and the compiler applies
    // them in that order, so the final duplicate is the value in effect. The
    // range diagnostic quotes the value it received, which makes the winner
    // observable. `noise`'s `scaleX` spans 1..=100, so 250 is out of range in
    // either position and 0.001 clamps up to 1.
    let call = first_call("noise(scaleX: 0.001, scaleX: 250)");
    let names: Vec<_> = call.args.iter().map(|arg| arg.name.as_deref()).collect();
    assert_eq!(names, vec![Some("scaleX"), Some("scaleX")]);
    assert_eq!(
        messages("noise(scaleX: 0.001, scaleX: 250).write(o0)"),
        vec!["Argument out of range for 'scaleX' in noise() (got 250, clamped to 100)".to_string()]
    );
    assert_eq!(
        messages("noise(scaleX: 250, scaleX: 0.001).write(o0)"),
        vec!["Argument out of range for 'scaleX' in noise() (got 0.001, clamped to 1)".to_string()]
    );
    // A duplicate that is never out of range compiles silently.
    assert!(messages("noise(seed: 1, seed: 2).write(o0)").is_empty());
}

#[test]
fn duplicate_subchain_keys_keep_the_last_value_and_drop_unknown_keys() {
    // 2.x accepts a subchain key list with a repeated key, an unknown key, a
    // missing comma and a trailing comma (upstream P008-P010 are warnings): the
    // last duplicate wins and an unknown key's value is discarded.
    let repeated = only_subchain("noise(seed: 1).subchain(name: \"a\", name: \"b\") { .invert() }");
    assert_eq!(repeated.name.as_deref(), Some("b"), "{repeated:?}");
    let repeated_id = only_subchain("noise(seed: 1).subchain(id: \"a\", id: \"b\") { .invert() }");
    assert_eq!(repeated_id.id.as_deref(), Some("b"), "{repeated_id:?}");
    let unknown =
        only_subchain("noise(seed: 1).subchain(name: \"a\", color: \"red\") { .invert() }");
    assert_eq!(unknown.name.as_deref(), Some("a"), "{unknown:?}");
    let missing_comma =
        only_subchain("noise(seed: 1).subchain(name: \"a\" id: \"b\") { .invert() }");
    assert_eq!(
        missing_comma.name.as_deref(),
        Some("a"),
        "{missing_comma:?}"
    );
    let trailing = only_subchain("noise(seed: 1).subchain(name: \"a\",) { .invert() }");
    assert_eq!(trailing.name.as_deref(), Some("a"), "{trailing:?}");
    for body in [
        "noise(seed: 1).subchain(name: \"a\", name: \"b\") { .invert() }.write(o0)",
        "noise(seed: 1).subchain(name: \"a\", color: \"red\") { .invert() }.write(o0)",
    ] {
        assert!(messages(body).is_empty(), "{body}: {:?}", messages(body));
    }
    // A non-string key value has no object form to fall back on, so the
    // arguments end at the value and the closing ')' is missing.
    let error = parse_dsl(
        &program("noise(seed: 1).subchain(name: 2) { .invert() }.write(o0)"),
        "objects.dsl",
    )
    .expect_err("a non-string subchain key must not parse");
    assert_eq!(error.message, "Expected \")\"", "{error:?}");
}
