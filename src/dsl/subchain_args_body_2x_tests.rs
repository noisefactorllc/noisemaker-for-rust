//! `subchain()` argument shape and body diagnostics in the 2.x DSL.
//!
//! A positional name is a bare string (`subchain("n") { .a() }`) and takes no
//! trailing comma, while keyword `name:`/`id:` arguments may close with one.
//! Comments are trivia around `:`, `,` and body elements. A non-string value, an
//! empty body, a body element without its `.`, or a `{` that never closes are
//! hard errors; an unknown key, a repeated key (last one wins) and a missing
//! comma between keys are tolerated. The body may not hold `write()`/`write3d()`
//! or a nested `subchain()`.

use super::compile_dsl;
use super::parse::{DslChainElement, DslSubchain, parse_dsl};

// Fixed two-line header, so the subchain always sits on line 3.
const HEAD: &str = "search synth, filter\nseed 3\nnoise(seed: 1)";

// The subchain is the last line and the source ends there, so an end-of-input
// error is reported one column past that line rather than on a blank line 4.
fn source(call: &str) -> String {
    format!("{HEAD}{call}")
}

// The single subchain of the parsed program, plus its position in the chain.
fn subchain(call: &str) -> (DslSubchain, usize) {
    let program = parse_dsl(&source(call), "subchain.dsl").expect("program parses");
    let calls = &program.chains[0].calls;
    let index = calls
        .iter()
        .position(|element| matches!(element, DslChainElement::Subchain(_)))
        .expect("subchain element is present");
    match &calls[index] {
        DslChainElement::Subchain(block) => (block.clone(), index),
        other => panic!("expected a subchain, got {other:?}"),
    }
}

fn body_names(block: &DslSubchain) -> Vec<String> {
    block.body.iter().map(|call| call.name.clone()).collect()
}

// The character a reported column points at, so an off-by-one column shows up
// as a mismatch with the token named in the assertion message.
fn at(call: &str, column: usize) -> Option<char> {
    format!("{HEAD}{call}")
        .lines()
        .nth(2)
        .and_then(|line| line.chars().nth(column - 1))
}

#[test]
fn subchain_2x_accepts_positional_and_keyword_names() {
    for (call, name, id) in [
        (r#".subchain("look") { .invert() }"#, Some("look"), None),
        (
            r#".subchain(name: "look") { .invert() }"#,
            Some("look"),
            None,
        ),
        (r#".subchain(id: "sc1") { .invert() }"#, None, Some("sc1")),
        (
            r#".subchain(name: "look", id: "sc1") { .invert() }"#,
            Some("look"),
            Some("sc1"),
        ),
        // A trailing comma closes a keyword list.
        (
            r#".subchain(name: "look",) { .invert() }"#,
            Some("look"),
            None,
        ),
        (
            r#".subchain(name: "a", id: "b",) { .invert() }"#,
            Some("a"),
            Some("b"),
        ),
        // Spacing before `(` and before `{` is irrelevant.
        (r#".subchain ("look"){ .invert() }"#, Some("look"), None),
    ] {
        let (block, index) = subchain(call);
        assert_eq!(block.name.as_deref(), name, "{call}");
        assert_eq!(block.id.as_deref(), id, "{call}");
        assert_eq!(body_names(&block), ["invert"], "{call}");
        assert_eq!(index, 1, "the subchain follows the noise call: {call}");
    }
}

// A positional name takes no trailing comma: the comma is not a separator of an
// argument list, so it is refused where the closing `)` belongs.
#[test]
fn subchain_2x_positional_name_rejects_a_trailing_comma() {
    let call = r#".subchain("look",) { .invert() }"#;
    let error = parse_dsl(&source(call), "comma.dsl").unwrap_err();
    assert_eq!(error.message, "Expected \")\"");
    assert_eq!((error.line, error.column), (3, 31));
    assert_eq!(at(call, 31), Some(','));
    // The keyword spelling of the same list parses.
    assert!(
        parse_dsl(
            &source(r#".subchain(name: "look",) { .invert() }"#),
            "ok.dsl"
        )
        .is_ok()
    );
}

#[test]
fn subchain_2x_comments_around_separators_and_in_body_are_ignored() {
    let spread = r#".subchain /*a*/ ( /*b*/ name /*c*/ : /*d*/ "look" /*e*/ , /*f*/ id /*g*/ : /*h*/ "sc1" /*i*/ ) /*j*/ { /*k*/ .invert() /*l*/ .posterize(levels: 4) /*m*/ }"#;
    let (block, index) = subchain(spread);
    assert_eq!(block.name.as_deref(), Some("look"));
    assert_eq!(block.id.as_deref(), Some("sc1"));
    assert_eq!(body_names(&block), ["invert", "posterize"]);
    assert_eq!(index, 1, "subchain follows the noise call");

    // A line comment between keyword arguments, with a trailing comma.
    let lined = ".subchain(\n  name: \"look\",\n  // between\n  id: \"sc1\",\n) { .invert() }";
    let (block, _) = subchain(lined);
    assert_eq!(block.name.as_deref(), Some("look"));
    assert_eq!(block.id.as_deref(), Some("sc1"));
    assert_eq!(body_names(&block), ["invert"]);
}

// A `}` inside a body string or comment never closes the block early, so no
// error is raised and the body holds every element written.
#[test]
fn subchain_2x_braces_inside_body_strings_do_not_close_the_block() {
    for (call, names) in [
        (
            r#".subchain("look") { .power(src: "}{ ") }"#,
            &["power"][..],
        ),
        (
            r#".subchain("look") { .power(src: "}") .invert() }"#,
            &["power", "invert"][..],
        ),
        (
            r#".subchain("look") { .invert() /* } */ .posterize(levels: 4) }"#,
            &["invert", "posterize"][..],
        ),
        (
            ".subchain(\"look\") { .invert() // } trailing\n }",
            &["invert"][..],
        ),
    ] {
        let (block, _) = subchain(call);
        assert_eq!(body_names(&block), names, "{call}");
    }
}

// Chaining after a block continues the same chain in order, and two blocks in
// one chain stay separate elements.
#[test]
fn subchain_2x_chains_after_the_block() {
    let program = parse_dsl(
        &source(
            r#".subchain("a") { .invert() }.subchain(id: "b") { .posterize(levels: 4) }.write(o0)"#,
        ),
        "chain.dsl",
    )
    .expect("program parses");
    let names: Vec<String> = program.chains[0]
        .calls
        .iter()
        .map(|element| match element {
            DslChainElement::Call(call) => call.name.clone(),
            DslChainElement::Subchain(block) => format!(
                "subchain({:?},{:?}):{}",
                block.name,
                block.id,
                block.body.len()
            ),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        names,
        [
            "noise",
            "subchain(Some(\"a\"),None):1",
            "subchain(None,Some(\"b\")):1",
            "write",
        ]
    );
    // A plain effect after the block is one more element of the same chain.
    let (_, index) = subchain(r#".subchain("a") { .invert() }.invert()"#);
    assert_eq!(index, 1);
}

// A body holds at least one element and every element needs its leading `.`,
// so an empty body or a bare call name fails on the `.`.
#[test]
fn subchain_2x_empty_body_or_missing_dot_is_a_hard_error() {
    for (call, column, offending) in [
        (r#".subchain("n") { }"#, 32, '}'),
        (r#".subchain("n") {   }"#, 34, '}'),
        (r#".subchain("n") { bloom() }"#, 32, 'b'),
        // After one good element the miss still points at the bare call.
        (r#".subchain("n") { .invert() bloom() }"#, 42, 'b'),
    ] {
        let error = parse_dsl(&source(call), "body.dsl").unwrap_err();
        assert_eq!(error.message, "Expected \".\"", "{call}");
        assert_eq!((error.line, error.column), (3, column), "{call}");
        assert_eq!(at(call, column), Some(offending), "{call}");
    }
}

// An unclosed `{` is reported one column past the last character, whether the
// body ends with an element, a bare `{`, or a comment.
#[test]
fn subchain_2x_unclosed_block_reports_at_end_of_input() {
    // The source ends without a newline, so the end of input is the end of
    // line 3 and the reported column is one past the last character.
    for (call, column) in [
        (r#".subchain("n") { .bloom()"#, 40),
        (r#".subchain("n") {"#, 31),
        (r#".subchain("n") { .bloom() // tail"#, 48),
    ] {
        let error = parse_dsl(&source(call), "eof.dsl").unwrap_err();
        assert_eq!(error.message, "Expected \".\"", "{call}");
        assert_eq!((error.line, error.column), (3, column), "{call}");
        let width = format!("{HEAD}{call}")
            .lines()
            .nth(2)
            .unwrap()
            .chars()
            .count();
        assert_eq!(column, width + 1, "{call}");
    }
}

// A value that is not a string, or no value at all, is refused where the closing
// `)` belongs; the key is never silently dropped.
#[test]
fn subchain_2x_non_string_or_missing_value_is_a_hard_error() {
    for (call, column, offending) in [
        (r#".subchain(name: 123) { .invert() }"#, 31, '1'),
        (r#".subchain(id: 5) { .invert() }"#, 29, '5'),
        (r#".subchain(look) { .invert() }"#, 25, 'l'),
        (r#".subchain(name: ) { .invert() }"#, 31, ')'),
        (r#".subchain(id: ) { .invert() }"#, 29, ')'),
        (r#".subchain(name: , id: "i") { .invert() }"#, 31, ','),
    ] {
        let error = parse_dsl(&source(call), "value.dsl").unwrap_err();
        assert_eq!(error.message, "Expected \")\"", "{call}");
        assert_eq!((error.line, error.column), (3, column), "{call}");
        assert_eq!(at(call, column), Some(offending), "{call}");
    }
}

// An unclosed `(`, a missing opening `{`, and a doubled separator report at the
// token that should have closed or opened the block.
#[test]
fn subchain_2x_unclosed_paren_and_missing_open_brace_report_at_token() {
    // `.subchain(name: "n"` at EOF: the `)` is missing past the last column.
    let call = r#".subchain(name: "n""#;
    let paren = parse_dsl(&format!("{HEAD}{call}"), "paren.dsl").unwrap_err();
    assert_eq!(paren.message, "Expected \")\"");
    assert_eq!((paren.line, paren.column), (3, 34));
    assert_eq!(
        format!("{HEAD}{call}")
            .lines()
            .nth(2)
            .unwrap()
            .chars()
            .count()
            + 1,
        34
    );

    // `subchain() .invert()`: the block's `{` is missing, reported at the `.`.
    let brace = parse_dsl(&source(r#".subchain() .invert()"#), "brace.dsl").unwrap_err();
    assert_eq!(brace.message, "Expected \"{\"");
    assert_eq!((brace.line, brace.column), (3, 27));
    assert_eq!(at(r#".subchain() .invert()"#, 27), Some('.'));

    // A doubled separator inside the keyword list is the same `)` error.
    let doubled = r#".subchain(name: "a",, id: "b") { .invert() }"#;
    let double = parse_dsl(&source(doubled), "double.dsl").unwrap_err();
    assert_eq!(double.message, "Expected \")\"");
    assert_eq!((double.line, double.column), (3, 35));
    assert_eq!(at(doubled, 35), Some(','));
}

// The tolerated argument diagnostics keep the last value for a repeated key and
// discard an unknown key, so the block still parses with its body.
#[test]
fn subchain_2x_unknown_and_duplicate_keys_keep_last_value() {
    let (block, _) = subchain(r#".subchain(name: "look", color: "red") { .invert() }"#);
    assert_eq!(block.name.as_deref(), Some("look"));
    assert_eq!(block.id, None);
    assert_eq!(body_names(&block), ["invert"]);

    let (block, _) = subchain(r#".subchain(name: "a", name: "b", id: "c", id: "d") { .invert() }"#);
    assert_eq!(block.name.as_deref(), Some("b"));
    assert_eq!(block.id.as_deref(), Some("d"));

    // A missing comma between keyword arguments still parses.
    let (block, _) = subchain(r#".subchain(name: "a" id: "b") { .invert() }"#);
    assert_eq!(block.name.as_deref(), Some("a"));
    assert_eq!(block.id.as_deref(), Some("b"));
}

// A block plus a following `write` compiles to a chain with no diagnostics.
#[test]
fn subchain_2x_block_compiles_end_to_end() {
    let call =
        r#".subchain("a") { .invert() }.subchain(id: "b") { .posterize(levels: 4) }.write(o0)"#;
    let plan = compile_dsl(&source(call), "chain.dsl").expect("program compiles");
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
}
