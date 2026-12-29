//! Array literals and the `]` diagnostics of the 2.x value grammar.
//!
//! Upstream's literal production is `'[' (Value (',' Value)* ','?)? ']'`, so a
//! comma may close the list, comments are trivia at every position, and the
//! element loop breaks on `]` only — never on end of input. A literal that never
//! closes, or whose elements are not comma-separated, names the `]` it wanted;
//! a slot that holds no value at all (`[`, `[1, 2,`, `[,]`) names the value.

use super::parse::{DslCall, DslChainElement, DslValue, parse_dsl};
use super::{DslError, compile_dsl, unparse_dsl};

// The fixed program whose second line holds the body, so line is always 2.
fn program(body: &str) -> String {
    format!("search synth\n{body}\nrender(o0)\n")
}

fn first_call(body: &str) -> DslCall {
    let parsed =
        parse_dsl(&program(body), "arrays.dsl").unwrap_or_else(|error| panic!("{body}: {error}"));
    let chain = parsed.chains.into_iter().next().expect("one chain");
    match chain.calls.into_iter().next().expect("one call") {
        DslChainElement::Call(call) => call,
        other => panic!("expected a call, got {other:?}"),
    }
}

// The value of the named argument of the first call.
fn value_of(body: &str, name: &str) -> DslValue {
    first_call(body)
        .args
        .into_iter()
        .find(|arg| arg.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("no argument {name} in {body}"))
        .value
}

// The elements of an array literal, ignoring its location.
fn elements(value: &DslValue) -> Vec<DslValue> {
    let DslValue::Array { values, .. } = value else {
        panic!("an array literal, got {value:?}");
    };
    values.clone()
}

fn numbers(values: &[f64]) -> Vec<DslValue> {
    values.iter().copied().map(DslValue::Number).collect()
}

fn error(body: &str) -> DslError {
    parse_dsl(&program(body), "arrays.dsl").expect_err(body)
}

#[test]
fn array_literal_empty_and_flat_lists_parse() {
    // `[]` holds no values but is still one argument, opened at its `[`.
    let value = value_of("noise(scale: [])", "scale");
    assert!(elements(&value).is_empty(), "{value:?}");
    let DslValue::Array { loc, .. } = &value else {
        panic!("an array, got {value:?}");
    };
    assert_eq!((loc.line, loc.column), (2, 14), "the '[' opens the literal");
    assert_eq!(first_call("noise(scale: [])").args.len(), 1);
    // One, two and three elements keep source order.
    for (body, expected) in [
        ("noise(scale: [1])", numbers(&[1.0])),
        ("noise(scale: [1, 2])", numbers(&[1.0, 2.0])),
        ("noise(scale: [1, 2, 3])", numbers(&[1.0, 2.0, 3.0])),
    ] {
        assert_eq!(elements(&value_of(body, "scale")), expected, "{body}");
    }
    // The empty literal is data, not a dropped argument, so it reprints.
    let empty = parse_dsl(&program("noise(scale: [])"), "arrays.dsl").unwrap();
    assert!(unparse_dsl(&empty).contains("scale: []"));
}

#[test]
fn array_literal_trailing_comma_closes_the_list_at_every_depth() {
    // A trailing comma adds no element and swallows nothing after it.
    for (body, expected) in [
        ("noise(scale: [1,])", numbers(&[1.0])),
        ("noise(scale: [1, 2,])", numbers(&[1.0, 2.0])),
        ("noise(scale: [1, 2, ])", numbers(&[1.0, 2.0])),
        ("noise(scale: [1,\n2,])", numbers(&[1.0, 2.0])),
    ] {
        assert_eq!(elements(&value_of(body, "scale")), expected, "{body}");
    }
    // The inner literal's own comma, and the outer one, both close their list.
    let nested = elements(&value_of("noise(scale: [[1, 2],])", "scale"));
    assert_eq!(nested.len(), 1, "{nested:?}");
    assert_eq!(elements(&nested[0]), numbers(&[1.0, 2.0]));
    let both = elements(&value_of("noise(scale: [[1,], [2,],])", "scale"));
    assert_eq!(both.len(), 2, "{both:?}");
    assert_eq!(elements(&both[0]), numbers(&[1.0]));
    assert_eq!(elements(&both[1]), numbers(&[2.0]));
    // The list drops the comma, so the reprint is the plain array.
    let text = unparse_dsl(&parse_dsl(&program("noise(scale: [1, 2,])"), "arrays.dsl").unwrap());
    assert!(text.contains("scale: [1.0, 2.0]"), "{text}");
}

#[test]
fn array_literal_nests_to_any_shape() {
    let values = elements(&value_of("noise(scale: [[1, 2], [3, 4]])", "scale"));
    assert_eq!(values.len(), 2, "{values:?}");
    assert_eq!(elements(&values[0]), numbers(&[1.0, 2.0]));
    assert_eq!(elements(&values[1]), numbers(&[3.0, 4.0]));
    // Each inner literal carries the column of its own '[': 15 and 23.
    let (DslValue::Array { loc: first, .. }, DslValue::Array { loc: second, .. }) =
        (&values[0], &values[1])
    else {
        panic!("both elements are arrays");
    };
    assert_eq!((first.column, second.column), (15, 23), "inner literals");
    // Empty literals nest, and a mixed depth keeps order.
    let empties = elements(&value_of("noise(scale: [[], []])", "scale"));
    assert_eq!(empties.len(), 2);
    assert!(elements(&empties[0]).is_empty() && elements(&empties[1]).is_empty());
    let mixed = elements(&value_of("noise(scale: [1, [2, [3, 4]], 5])", "scale"));
    assert_eq!(mixed.len(), 3, "{mixed:?}");
    assert_eq!(mixed[0], DslValue::Number(1.0));
    assert_eq!(mixed[2], DslValue::Number(5.0));
    let inner = elements(&mixed[1]);
    assert_eq!(inner[0], DslValue::Number(2.0));
    assert_eq!(elements(&inner[1]), numbers(&[3.0, 4.0]));
}

#[test]
fn array_literal_comments_before_between_and_after_elements_are_trivia() {
    // Comments add no tokens, so each array equals its uncommented form.
    for (body, expected) in [
        ("noise(scale: [/* lead */ 1, 2])", numbers(&[1.0, 2.0])),
        (
            "noise(scale: [1, // one\n2 /* two */, 3])",
            numbers(&[1.0, 2.0, 3.0]),
        ),
        ("noise(scale: [1, 2 /* end */])", numbers(&[1.0, 2.0])),
        ("noise(scale: [1, 2, // end\n])", numbers(&[1.0, 2.0])),
        ("noise(scale: [ // nothing\n])", Vec::new()),
    ] {
        assert_eq!(elements(&value_of(body, "scale")), expected, "{body}");
    }
    // A nested literal keeps its shape across comments too.
    let nested = elements(&value_of("noise(scale: [[1, /* mid */ [2, 3]]])", "scale"));
    assert_eq!(nested.len(), 1, "{nested:?}");
    let inner = elements(&nested[0]);
    assert_eq!(inner[0], DslValue::Number(1.0));
    assert_eq!(elements(&inner[1]), numbers(&[2.0, 3.0]));
}

#[test]
fn array_literal_unclosed_bracket_reports_the_token_that_should_close_it() {
    // `noise(scale: [1, 2)` — the ')' sits where the ']' belongs, at column 19.
    let flat = error("noise(scale: [1, 2).write(o0)");
    assert_eq!(flat.message, "Expected \"]\"", "{flat}");
    assert_eq!((flat.line, flat.column), (2, 19), "{flat}");
    assert!(compile_dsl(&program("noise(scale: [1, 2).write(o0)"), "arrays.dsl").is_err());
    // `noise(scale: [[1, 2])` — the inner literal closes, the outer never does,
    // so the ')' at column 21 is blamed.
    let outer = error("noise(scale: [[1, 2]).write(o0)");
    assert_eq!(outer.message, "Expected \"]\"", "{outer}");
    assert_eq!((outer.line, outer.column), (2, 21), "{outer}");
    assert!(compile_dsl(&program("noise(scale: [[1, 2]).write(o0)"), "arrays.dsl").is_err());
    // A missing comma blames the element that needed the separator (column 17),
    // and a literal following a nested one blames its '[' (column 22).
    let missing = error("noise(scale: [1 2]).write(o0)");
    assert_eq!(missing.message, "Expected \"]\"", "{missing}");
    assert_eq!((missing.line, missing.column), (2, 17), "{missing}");
    let after_nested = error("noise(scale: [[1, 2] [3]]).write(o0)");
    assert_eq!(after_nested.message, "Expected \"]\"", "{after_nested}");
    assert_eq!((after_nested.line, after_nested.column), (2, 22));
    // End of input before the `]`: `[1, 2` consumes both values and then meets
    // the EOF token, so the missing bracket is blamed there — the scanner's EOF
    // sits just past the last byte (column 19 and 21 of the one-line source).
    for (source, column) in [("noise(scale: [1, 2", 19), ("noise(scale: [[1, 2]", 21)] {
        let error = parse_dsl(source, "arrays.dsl").expect_err(source);
        assert_eq!(error.message, "Expected \"]\"", "{source}: {error}");
        assert_eq!((error.line, error.column), (1, column), "{source}: {error}");
    }
    // The same source reports the same place twice: no hidden cursor state.
    let again = error("noise(scale: [1, 2).write(o0)");
    assert_eq!(
        (again.message, again.line, again.column),
        (flat.message, flat.line, flat.column)
    );
}

#[test]
fn array_literal_missing_value_reports_the_value_not_the_bracket() {
    // `[,]` and `[1,,2]`: the slot has no value, so the value is what is named.
    for (body, column) in [
        ("noise(scale: [,])", 15),
        ("noise(scale: [1,,2])", 17),
        ("noise(scale: [1, ,2])", 18),
    ] {
        let error = error(body);
        assert_eq!(error.message, "Expected DSL value", "{body}: {error}");
        assert_eq!((error.line, error.column), (2, column), "{body}: {error}");
    }
    // End of input after the `[` or a trailing comma leaves the element that
    // the `[`/`,` announced unread, so the missing value is reported — upstream's
    // `parseArg()` throws on EOF here rather than naming the bracket. That is the
    // one case where the `]` is never blamed, and the message differs from it.
    for (source, column) in [("noise(scale: [", 15), ("noise(scale: [1, 2,", 20)] {
        let error = parse_dsl(source, "arrays.dsl").expect_err(source);
        assert_eq!(error.message, "Expected DSL value", "{source}: {error}");
        assert_eq!((error.line, error.column), (1, column), "{source}: {error}");
        assert_ne!(error.message, "Expected \"]\"", "{source}: {error}");
        assert!(compile_dsl(source, "arrays.dsl").is_err(), "{source}");
    }
}
