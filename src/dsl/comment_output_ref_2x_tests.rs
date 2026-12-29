//! `L003` unterminated block comments and out-of-range output surface refs.
//!
//! Canonical noisemaker 2.x scans `/* ... */` across line breaks, advances the
//! line/column cursor with it, and reports an unclosed opener as `L003` at its
//! own `/*` with a span to EOF. An output reference is the `o<digits>` shape:
//! `o0`..`o7` name a surface, and `o8`/`o9`/`o10`/`o99` are refused at the
//! reference. A name that continues into an identifier character (`o8x`,
//! `o10_foo`) is a plain identifier, and a segment after `.` -- with or without
//! an intervening comment -- is a member name, never a reference.
//!
//! The port keeps the canonical anchor and acceptance for the range refusal, but
//! the crate spells that refusal in its own voice ("Surface reference must be o0
//! through o7") instead of the `L004:` prefix that only the lexer errors
//! `L001`-`L003` carry here.

use super::{TokenKind, compile_dsl, parse_dsl, tokenize_dsl};

const OUT_OF_RANGE: &str = "Surface reference must be o0 through o7";

fn tokens(source: &str) -> Vec<(TokenKind, String, usize, usize)> {
    tokenize_dsl(source, "<test>")
        .unwrap_or_else(|error| panic!("{source:?}: {}", error.message))
        .into_iter()
        .filter(|token| token.kind != TokenKind::Eof)
        .map(|token| (token.kind, token.lexeme, token.line, token.column))
        .collect()
}

fn lex_error(source: &str) -> (String, usize, usize, usize) {
    let error = tokenize_dsl(source, "<test>").expect_err(source);
    (error.message, error.line, error.column, error.index)
}

fn compile_error(source: &str) -> (String, usize, usize) {
    let error = compile_dsl(source, "<test>").expect_err(source);
    (error.message, error.line, error.column)
}

// A closed block comment is one cursor advance: the token after it starts on
// the line and column where the comment ended, and every line break inside it
// is crossed, not swallowed.
#[test]
fn block_comments_advance_the_cursor_across_their_lines() {
    for (source, lexeme, line, column) in [
        ("/* one */noise", "noise", 1, 10),
        ("/* a\nb\nc */noise", "noise", 3, 5),
        ("/*\n\n*/noise", "noise", 3, 3),
        ("noise()/* x\ny */\nnoise", "noise", 3, 1),
    ] {
        let got = tokens(source);
        assert_eq!(
            got.last().map(|token| (&token.1, token.2, token.3)),
            Some((&lexeme.to_owned(), line, column)),
            "{source:?}"
        );
        // The comment itself never becomes a token.
        assert!(
            got.iter().all(|token| !token.1.contains("/*")),
            "{source:?}: {got:?}"
        );
    }
}

// `L003` is anchored on the `/*` that opened the comment, even when the scan
// crossed lines, and its index is that opener's byte offset, so the span runs
// from the opener to EOF rather than to the end of the last full line.
#[test]
fn unterminated_block_comments_are_l003_at_the_opener() {
    for (source, line, column, index) in [
        ("/* open", 1, 1, 0),
        ("x/*", 1, 2, 1),
        ("noise(1, /* open", 1, 10, 9),
        ("search synth\nnoise() /* open", 2, 9, 21),
        ("/* a\nb\nc", 1, 1, 0),
        ("search synth\n/* a\nb", 2, 1, 13),
    ] {
        let (message, got_line, got_column, got_index) = lex_error(source);
        assert_eq!(message, "L003: Unterminated block comment", "{source:?}");
        assert_eq!(
            (got_line, got_column, got_index),
            (line, column, index),
            "{source:?}"
        );
        // The anchor is the opener itself: the reported byte offset starts the
        // `/*` and everything from there to the end of the source is the span.
        let opener = source.find("/*").expect("opener");
        assert_eq!(
            (got_index, got_index + 2),
            (opener, opener + 2),
            "{source:?}"
        );
        assert_eq!(&source[got_index..got_index + 2], "/*", "{source:?}");
        // The parser and the compiler surface the same lexer error untouched.
        let parsed = parse_dsl(source, "<test>").expect_err(source);
        assert_eq!(
            (
                parsed.message.as_str(),
                parsed.line,
                parsed.column,
                parsed.index
            ),
            (message.as_str(), line, column, index),
            "{source:?}"
        );
        let compiled = compile_dsl(source, "<test>").expect_err(source);
        assert_eq!(
            (compiled.message.as_str(), compiled.line, compiled.column),
            (message.as_str(), line, column),
            "{source:?}"
        );
    }
    // A comment closed only after the opener still tokenizes: the refusal is
    // for the missing `*/`, not for the multi-line scan.
    assert_eq!(
        tokens("/* a\nb */noise")
            .last()
            .map(|token| (token.1.as_str(), token.2, token.3)),
        Some(("noise", 2, 5))
    );
}

// The in-range references lex as surface tokens and compile as the surface they
// name, including both ends of the range.
#[test]
fn in_range_output_refs_lex_as_surfaces() {
    assert_eq!(
        tokens("o0 o7"),
        vec![
            (TokenKind::Surface, "o0".to_owned(), 1, 1),
            (TokenKind::Surface, "o7".to_owned(), 1, 4),
        ]
    );
    for surface in ["o0", "o7"] {
        let source = format!("search synth\nnoise().write({surface})\nrender({surface})\n");
        assert_eq!(
            compile_dsl(&source, "<test>")
                .expect("in range")
                .render_surface,
            surface
        );
    }
}

// An out-of-range reference keeps the `o<digits>` token shape, so the refusal
// is anchored on the reference itself in write, read and argument positions.
#[test]
fn out_of_range_output_refs_are_refused_at_the_reference() {
    for reference in ["o8", "o9", "o10", "o99"] {
        assert_eq!(
            tokens(reference)
                .iter()
                .map(|token| token.1.as_str())
                .collect::<Vec<_>>(),
            vec![reference]
        );
        for (source, line, column) in [
            (
                format!("search synth\nnoise().write({reference})\nrender(o0)\n"),
                2,
                15,
            ),
            (
                format!(
                    "search synth\nnoise().write(o0)\nread({reference}).write(o1)\nrender(o1)\n"
                ),
                3,
                6,
            ),
            (
                format!("search synth\nnoise(scaleX: {reference}).write(o0)\nrender(o0)\n"),
                2,
                15,
            ),
        ] {
            assert_eq!(
                compile_error(&source),
                (OUT_OF_RANGE.to_owned(), line, column),
                "{source:?}"
            );
            let parsed = parse_dsl(&source, "<test>").expect_err(source.as_str());
            assert_eq!(parsed.message, OUT_OF_RANGE);
            assert_eq!((parsed.line, parsed.column), (line, column), "{source:?}");
        }
    }
}

// A render target is checked as a reference before any call-level check, so the
// range refusal wins there; `s8` is not a reference at all and reports the
// grammar instead.
#[test]
fn out_of_range_refs_are_anchored_before_the_call_check() {
    let parsed = parse_dsl("search synth\nnoise().write(o0)\nrender(o8)\n", "<test>")
        .expect_err("render target is out of range");
    assert_eq!(parsed.message, OUT_OF_RANGE);
    assert_eq!((parsed.line, parsed.column), (3, 8));
    let other = parse_dsl("search synth\nnoise().write(o0)\nrender(s8)\n", "<test>")
        .expect_err("render(s8) is not a reference");
    assert_eq!(other.message, "Expected surface reference");
    assert_eq!((other.line, other.column), (3, 8));
}

// A name that continues into an identifier character is one identifier: it is
// neither a surface token nor a range violation.
#[test]
fn identifier_continuing_names_are_not_output_references() {
    for source in ["o8x", "o10_foo", "o8_", "o0x", "o99x"] {
        assert_eq!(
            tokens(source),
            vec![(TokenKind::Identifier, source.to_owned(), 1, 1)],
            "{source:?}"
        );
    }
    // In a write slot the plain identifier reaches the call-level message, not
    // the range refusal.
    assert_eq!(
        compile_error("search synth\nnoise().write(o8x)\nrender(o0)\n"),
        (
            "write(surface) requires a surface reference o0 through o7".to_owned(),
            2,
            9
        )
    );
}

// A segment after `.` is a member name, so an out-of-range spelling there is
// never a range violation -- with or without a comment between the dot and the
// name. Every source is one LF template with only the separator swapped, so a
// difference can only come from the separator, and the member keeps the line
// and column it has when nothing sits in front of it.
#[test]
fn member_segments_after_a_dot_are_not_output_references() {
    let template = "search synth\nlet x = foo.{sep}o8\nnoise().write(o0)\nrender(o0)\n";
    for separator in ["", "/*c*/", "/* a\nb */"] {
        let source = template.replace("{sep}", separator);
        let plan = compile_dsl(&source, "<test>")
            .unwrap_or_else(|error| panic!("{source:?}: {}", error.message));
        assert!(
            plan.diagnostics
                .iter()
                .all(|diagnostic| diagnostic.message != OUT_OF_RANGE),
            "{source:?}: {:?}",
            plan.diagnostics
        );
        let member = tokens(&source)
            .into_iter()
            .find(|token| token.1 == "o8")
            .expect("member token");
        // A comment crosses lines rather than consuming the member's own, so
        // only the separator's inner line breaks change anything after it. The
        // member's column follows the same rule: the separator's own text sits
        // after the dot on its line, so a same-line comment shifts the member
        // and every line break returns the column to the start of its line.
        let line = 2 + separator.matches('\n').count();
        assert_eq!(
            (member.2, member.0),
            (line, TokenKind::Surface),
            "{source:?}"
        );
        // Column is 1-based, so `o8` starts one past its prefix length on that
        // line; the prefix is `let x = foo.` plus whatever follows its last
        // line break.
        let prefix = format!("let x = foo.{separator}");
        let column = prefix
            .rsplit('\n')
            .next()
            .expect("last line")
            .chars()
            .count()
            + 1;
        assert_eq!(member.3, column, "{source:?}");
    }
    // The member still lexes as a surface token, so the dot is what exempts it.
    assert_eq!(
        tokens("foo.o8")
            .iter()
            .map(|token| (token.0, token.1.as_str()))
            .collect::<Vec<_>>(),
        vec![
            (TokenKind::Identifier, "foo"),
            (TokenKind::Punctuation, "."),
            (TokenKind::Surface, "o8"),
        ]
    );
}
