//! Arrow-function bodies in the 2.x DSL: `() => ...` keeps nested delimiters,
//! quoted strings and comments opaque, and ends at the first top-level `,` /
//! `;` / newline / the argument's closing `)`.
//!
//! Expectations below were transcribed from probes of this crate's tokenizer
//! and compiler. This crate has no dedicated function token: `()`, `=>` and the
//! body are ordinary tokens and `parse.rs` (`DslValue::Function`) decides where
//! the body ends, so the lexing claims are pinned as "the tokens after `=>` up
//! to the enclosing `)`", not as one token.
//!
//! The card asks for `L001` refusals. `L001` in this crate is only the
//! invalid-`#`-literal diagnostic (`tokenize.rs`); unterminated literals and
//! block comments are `L002`/`L003`, and a refused body is the parser's
//! `Expected ...` line. Both facts are asserted, so a future move of the code
//! to `L001` cannot pass silently.

use super::{DslChainElement, DslValue, ScalarExpression, compile_dsl, parse_dsl, tokenize_dsl};

// `scaleX`'s value starts at line 2 column 21.
fn program(body: &str) -> String {
    format!("search synth\nnoise(scaleX: {body}).write(o0)\nrender(o0)\n")
}

// Lexemes of every token in source order.
fn lexemes(source: &str) -> Vec<String> {
    tokenize_dsl(source, "<test>")
        .expect("source tokenizes")
        .iter()
        .map(|token| token.lexeme.clone())
        .collect()
}

// (name, value) for each argument of the first call, so a body that wrongly
// swallows a following named argument cannot pass unnoticed.
fn arguments(source: &str) -> Vec<(Option<String>, DslValue)> {
    let parsed = parse_dsl(source, "<test>").expect("source parses");
    let DslChainElement::Call(call) = &parsed.chains[0].calls[0] else {
        panic!("first element is not a call");
    };
    call.args
        .iter()
        .map(|argument| (argument.name.clone(), argument.value.clone()))
        .collect()
}

// The single arrow argument's scalar body.
fn function_body(source: &str) -> ScalarExpression {
    let parsed_arguments = arguments(source);
    assert_eq!(parsed_arguments.len(), 1, "{parsed_arguments:?}");
    let DslValue::Function(body) = &parsed_arguments[0].1 else {
        panic!("argument is not a function: {parsed_arguments:?}");
    };
    (**body).clone()
}

// (message, line, column) of the compile diagnostic.
fn error(source: &str) -> (String, usize, usize) {
    let error = compile_dsl(source, "<test>").expect_err("source is rejected");
    (error.message, error.line, error.column)
}

// (message, line, column) of the lexer diagnostic.
fn lex_error(source: &str) -> (String, usize, usize) {
    let error = tokenize_dsl(source, "<test>").expect_err("source is rejected");
    (error.message, error.line, error.column)
}

// Tokens from just after the first `=>` through the `)` that closes the
// enclosing argument, so a comparison cannot leak the rest of the chain.
fn body_run(source: &str) -> Vec<String> {
    let tokens = lexemes(source);
    let arrow = tokens
        .iter()
        .position(|lexeme| lexeme == "=>")
        .expect("source has an arrow");
    let mut depth = 0usize;
    let mut run = Vec::new();
    for lexeme in &tokens[arrow + 1..] {
        if lexeme == ")" && depth == 0 {
            run.push(lexeme.clone());
            break;
        }
        match lexeme.as_str() {
            "(" | "[" => depth += 1,
            ")" | "]" => depth = depth.saturating_sub(1),
            _ => {}
        }
        run.push(lexeme.clone());
    }
    run
}

#[test]
fn arrow_body_nested_delimiters_stay_inside_the_run() {
    for (body, run) in [
        (
            "() => (time * 2 + Math.sin(time))",
            vec![
                "(", "time", "*", "2", "+", "Math", ".", "sin", "(", "time", ")", ")", ")",
            ],
        ),
        ("() => ((time))", vec!["(", "(", "time", ")", ")", ")"]),
        (
            "() => (time) * (2 + 1)",
            vec!["(", "time", ")", "*", "(", "2", "+", "1", ")", ")"],
        ),
        (
            "() => Math.sin(Math.max(time, 2))",
            vec![
                "Math", ".", "sin", "(", "Math", ".", "max", "(", "time", ",", "2", ")", ")", ")",
            ],
        ),
    ] {
        let source = program(body);
        assert_eq!(body_run(&source), run, "{body}");
        assert!(
            compile_dsl(&source, "<test>").is_ok(),
            "{body}: body is a scalar expression"
        );
    }

    // The whole nested body is the function argument, and the sibling
    // `Math.sin` call keeps its argument.
    assert_eq!(
        function_body(&program("() => (time * 2 + Math.sin(time))")),
        ScalarExpression::Binary(
            "+".to_owned(),
            Box::new(ScalarExpression::Binary(
                "*".to_owned(),
                Box::new(ScalarExpression::State("time".to_owned())),
                Box::new(ScalarExpression::Number(2.0)),
            )),
            Box::new(ScalarExpression::Math(
                "sin".to_owned(),
                vec![ScalarExpression::State("time".to_owned())],
            )),
        )
    );
}

#[test]
fn arrow_body_bracketed_expr_lexes_as_one_run() {
    // `[1, 2][0]` keeps its inner comma and brackets inside the run: the comma
    // after `]` is the only top-level separator, so the body is bounded before
    // `seed: 2` rather than split at the comma inside the brackets.
    let source = program("() => [1, 2][0], seed: 2");
    assert_eq!(
        body_run(&source),
        [
            "[", "1", ",", "2", "]", "[", "0", "]", ",", "seed", ":", "2", ")"
        ]
    );
    // This crate's scalar grammar has no array literal, so the bracketed body
    // is refused at its start. That is a parser gap (out of scope for the
    // lexer card) and is pinned here as current behaviour, not endorsed.
    assert_eq!(
        error(&source),
        ("Expected a scalar function expression".to_owned(), 2, 21)
    );
}

#[test]
fn arrow_body_stops_at_a_top_level_comma() {
    // The comma after `1` closes the body: `seed: 2` stays a separate argument.
    let source = program("() => time + 1, seed: 2");
    assert_eq!(
        body_run(&source),
        ["time", "+", "1", ",", "seed", ":", "2", ")"]
    );
    let parsed_arguments = arguments(&source);
    assert_eq!(parsed_arguments.len(), 2, "{parsed_arguments:?}");
    assert_eq!(parsed_arguments[0].0.as_deref(), Some("scaleX"));
    assert_eq!(
        parsed_arguments[0].1,
        DslValue::Function(Box::new(ScalarExpression::Binary(
            "+".to_owned(),
            Box::new(ScalarExpression::State("time".to_owned())),
            Box::new(ScalarExpression::Number(1.0)),
        ))),
        "{parsed_arguments:?}"
    );
    assert_eq!(
        (parsed_arguments[1].0.as_deref(), &parsed_arguments[1].1),
        (Some("seed"), &DslValue::Number(2.0))
    );

    // A comma inside the nested parens is not top level, so the body survives
    // and `seed: 3` is still a second argument.
    let nested = program("() => Math.max(time, 2), seed: 3");
    assert_eq!(
        body_run(&nested),
        [
            "Math", ".", "max", "(", "time", ",", "2", ")", ",", "seed", ":", "3", ")"
        ]
    );
    assert_eq!(arguments(&nested).len(), 2);
}

#[test]
fn arrow_body_stops_at_a_top_level_semicolon() {
    // `noise(...)` sits inside an argument list, so the body ends at the
    // argument's `)` and the trailing `;` is a statement end: the call is
    // rejected for lacking the paren, exactly at the `;`.
    let source = program("() => time;");
    assert_eq!(body_run(&source), ["time", ";", ")"]);
    assert_eq!(
        error(&source),
        ("Expected \")\"".to_owned(), 2, 25),
        "semicolon is not part of the body"
    );
}

#[test]
fn arrow_body_newline_does_not_terminate() {
    // A newline is whitespace inside a body: the expression continues and the
    // body ends at the comma on the next line.
    let continued = program("() => time\n  + 1");
    assert_eq!(body_run(&continued), ["time", "+", "1", ")"]);
    assert!(compile_dsl(&continued, "<test>").is_ok(), "continuation");

    let comma_later = program("() => time\n, seed: 2");
    assert_eq!(
        body_run(&comma_later),
        ["time", ",", "seed", ":", "2", ")"],
        "comma on the following line still ends the body"
    );
    assert_eq!(arguments(&comma_later).len(), 2);
}

#[test]
fn arrow_body_strings_do_not_end_the_arrow() {
    // A comma and a paren inside a quoted literal are literal text, so the
    // literal survives whole and the argument list still closes correctly.
    for (body, literal) in [
        ("() => \"a, b)\"", "\"a, b)\""),
        ("() => 'a, )b'", "'a, )b'"),
        ("() => \"a\\\", )b\"", "\"a\\\", )b\""),
        ("() => \"\"\"a, )\"\"\"", "\"\"\"a, )\"\"\""),
    ] {
        let source = program(body);
        assert_eq!(body_run(&source), [literal, ")"], "{body}");
        // A literal is not a scalar expression, so the body is refused at its
        // start; the point is that it stays one token.
        assert_eq!(
            error(&source),
            ("Expected a scalar function expression".to_owned(), 2, 21),
            "{body}"
        );
    }

    // An unterminated literal is the lexer's `L002` at the opening quote, so a
    // quote that runs past the body never becomes a delimiter.
    assert_eq!(
        lex_error(&program("() => \"a, )")),
        ("L002: Unterminated string".to_owned(), 2, 21)
    );
}

#[test]
fn arrow_body_comments_do_not_end_the_arrow() {
    // A block comment hides `,` and `)`; a line comment hides the rest of its
    // line, including the comma that would otherwise close the body.
    let block = program("() => time /* , ) */");
    assert_eq!(body_run(&block), ["time", ")"], "block comment");
    assert!(compile_dsl(&block, "<test>").is_ok());

    let multiline_block = program("() => time /* ,\n) */ + 1");
    assert_eq!(
        body_run(&multiline_block),
        ["time", "+", "1", ")"],
        "multi-line block comment"
    );
    assert!(compile_dsl(&multiline_block, "<test>").is_ok());

    let line = program("() => time // , )\n, seed: 2");
    assert_eq!(
        body_run(&line),
        ["time", ",", "seed", ":", "2", ")"],
        "line comment"
    );
    assert_eq!(arguments(&line).len(), 2);

    // A quote inside a comment is comment text, not a literal opener.
    let quoted = program("() => time /* \" ) */");
    assert_eq!(body_run(&quoted), ["time", ")"], "quote in comment");
    assert!(compile_dsl(&quoted, "<test>").is_ok());

    // An open block comment is the lexer's `L003` at its opener.
    assert_eq!(
        lex_error(&program("() => time /* , )")),
        ("L003: Unterminated block comment".to_owned(), 2, 26)
    );
}

#[test]
fn arrow_body_empty_is_rejected_at_the_body_start() {
    assert_eq!(
        error(&program("() => ")),
        ("Expected a scalar function expression".to_owned(), 2, 21)
    );
    // No space after the arrow: the closing paren itself is the body start.
    assert_eq!(
        error(&program("() =>")),
        ("Expected a scalar function expression".to_owned(), 2, 20)
    );
    // An argument separator arrives where the body should start.
    assert_eq!(
        error(&program("() => , seed: 2")),
        ("Expected a scalar function expression".to_owned(), 2, 21)
    );
}

#[test]
fn arrow_body_unbalanced_delimiters_are_rejected() {
    // An unclosed group runs to the argument's `)` and complains there.
    assert_eq!(
        error(&program("() => (time + 1")),
        ("Expected \")\"".to_owned(), 2, 31)
    );
    assert_eq!(
        error(&program("() => ((time)")),
        ("Expected \")\"".to_owned(), 2, 29)
    );
    // A mismatched closer is not taken as the group's end.
    assert_eq!(
        error(&program("() => (time]")),
        ("Expected ')'".to_owned(), 2, 26)
    );
    assert_eq!(
        error(&program("() => (time, 2)")),
        ("Expected ')'".to_owned(), 2, 26)
    );
}

#[test]
fn arrow_body_l001_is_the_invalid_hex_literal() {
    // `L001` is emitted only for a malformed `#` literal, including one inside
    // an arrow body, and it is anchored on the `#` at the body start. No
    // delimiter refusal below is `L001`.
    for body in ["() => #1", "() => #1234"] {
        assert_eq!(
            lex_error(&program(body)),
            (
                "L001: Unexpected character '#' at line 2 col 21".to_owned(),
                2,
                21
            ),
            "{body}"
        );
    }
    for body in ["() => ", "() => (time + 1", "() => (time]"] {
        assert!(
            !error(&program(body)).0.starts_with("L001"),
            "{body} is not an L001 refusal: {:?}",
            error(&program(body))
        );
    }
}
