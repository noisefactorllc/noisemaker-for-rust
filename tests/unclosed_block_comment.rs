//! An unterminated `/*` block comment must fail closed: the tokenizer returns
//! one `DslError` anchored at the opening `/*`, the parser and compiler
//! propagate it unchanged, and no `Ok` path silently drops the rest of the
//! program. The scan must never panic or hang at EOF.

use noisemaker_cpu::{TokenKind, compile_dsl, parse_dsl, tokenize_dsl};

fn assert_unclosed(source: &str, line: usize, column: usize, index: usize) {
    let error =
        tokenize_dsl(source, "unclosed.dsl").expect_err(&format!("{source:?} must not tokenize"));
    assert!(
        error.message.contains("Unterminated block comment"),
        "{source:?}: {error}"
    );
    assert_eq!(
        (error.line, error.column, error.index),
        (line, column, index),
        "{source:?}: {error}"
    );
    // The opener is the anchor, so a second scan reports the same error.
    assert_eq!(
        tokenize_dsl(source, "unclosed.dsl").unwrap_err(),
        error,
        "{source:?} is not deterministic"
    );
    assert_eq!(
        parse_dsl(source, "unclosed.dsl").expect_err("parse must fail"),
        error,
        "{source:?} parse diagnostic"
    );
    assert_eq!(
        compile_dsl(source, "unclosed.dsl").expect_err("compile must fail"),
        error,
        "{source:?} compile diagnostic"
    );
}

#[test]
fn unclosed_block_comment_after_a_statement_is_located() {
    // The statement before the comment tokenizes; only the comment fails.
    let source = "search dsl\nnoise() /* unclosed";
    assert_unclosed(source, 2, 9, 19);
    assert_eq!(
        tokenize_dsl(source, "unclosed.dsl")
            .unwrap_err()
            .to_string(),
        "unclosed.dsl:2:9: L003: Unterminated block comment"
    );
}

#[test]
fn unclosed_block_comment_alone_is_located() {
    assert_unclosed("/* unclosed", 1, 1, 0);
}

#[test]
fn unclosed_multiline_block_comment_points_at_its_opener() {
    // The scan crosses the line break and still reports the `/*` line.
    assert_unclosed("/* multi\nline", 1, 1, 0);
    assert_unclosed("search dsl\nnoise()\n  /* tail\nmore\n", 3, 3, 21);
}

#[test]
fn eof_right_after_the_opener_is_an_error_not_an_empty_program() {
    for (source, line, column, index) in [
        ("/*", 1, 1, 0),
        ("a/*", 1, 2, 1),
        ("noise()/*", 1, 8, 7),
        ("search dsl\nnoise()/*", 2, 8, 18),
        ("/*/", 1, 1, 0),
        ("/**", 1, 1, 0),
    ] {
        // Failing closed means no token stream at all, so a closed-comment
        // EOF token can never stand in for the missing `*/`.
        assert_unclosed(source, line, column, index);
    }
}

#[test]
fn closed_block_comment_followed_by_valid_code_still_compiles() {
    let plan = compile_dsl(
        "search synth, filter\nnoise(seed: 1)/*c*/.feedback()/*d*/.write(o0)\nrender(o0)\n",
        "closed.dsl",
    )
    .expect("closed comments compile");
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);

    // After a closed comment the next token keeps its true position, and a
    // multi-line closed comment advances the line counter.
    let render = |source: &str| {
        tokenize_dsl(source, "closed.dsl")
            .expect("tokenizes")
            .into_iter()
            .find(|token| token.lexeme == "render")
            .expect("render token")
    };
    let token = render("noise()/*x*/render(o0)");
    assert_eq!((token.line, token.column, token.index), (1, 13, 12));
    let token = render("noise()\n/*x\n*/render(o0)");
    assert_eq!((token.line, token.column), (3, 3));

    // A comment closing exactly at end of input is complete: the stream still
    // ends with an EOF token rather than being read as unterminated.
    let tokens = tokenize_dsl("noise()/*x*/", "closed.dsl").expect("tokenizes");
    assert_eq!(tokens.last().unwrap().kind, TokenKind::Eof);
}
