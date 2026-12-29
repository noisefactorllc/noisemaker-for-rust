//! Lexing boundary of surface references, identifier shape and `L001`.
//!
//! The reference 2.x lexer only accepts a surface spelling when the character
//! after it cannot continue an identifier, so `o0_foo` and `o8_custom` are one
//! identifier while a bare `o8` stays one surface token for the range check.
//! Reserved words and surface prefixes are lowercase-only, and a character
//! outside the DSL alphabet is `L001` at its own line and column.
//!
//! Two namespaces differ from the reference on purpose. Only `o` carries the
//! `Surface` kind here: `s0`, `vol0`, `geo0`, `xyz0`, `vel0`, `rgba0` and
//! `mesh0` are ordinary identifiers (the volume and geometry slots of `write3d`
//! are identifiers), so for those seven prefixes the assertions pin the
//! trailing-character boundary only. And the out-of-range refusal is spelled
//! "Surface reference must be o0 through o7" rather than the reference lexer's
//! `L004` prefix, matching the other refusals in this port.

use super::{DslError, DslValue, TokenKind, compile_dsl, parse_dsl, tokenize_dsl};

fn parts(source: &str) -> Vec<(TokenKind, String)> {
    tokenize_dsl(source, "<test>")
        .unwrap_or_else(|error| panic!("{source:?}: {error}"))
        .into_iter()
        .filter(|token| token.kind != TokenKind::Eof)
        .map(|token| (token.kind, token.lexeme))
        .collect()
}

fn one_identifier(identifier: &str) {
    assert_eq!(
        parts(identifier),
        vec![(TokenKind::Identifier, identifier.to_string())],
        "{identifier}"
    );
}

const PREFIXES: [&str; 8] = ["o", "s", "vol", "geo", "xyz", "vel", "rgba", "mesh"];

#[test]
fn surface_ref_boundary_2x_glued_suffix_is_one_identifier() {
    // Every prefix range 0..=7 keeps its reference spelling when the next
    // character cannot continue an identifier, and collapses to one identifier
    // as soon as a letter or underscore follows.
    for prefix in PREFIXES {
        for index in 0..8 {
            let reference = format!("{prefix}{index}");
            let kind = if prefix == "o" {
                TokenKind::Surface
            } else {
                TokenKind::Identifier
            };
            assert_eq!(
                parts(&reference),
                vec![(kind, reference.clone())],
                "{reference}"
            );
            for suffix in ["a", "_x", "_"] {
                let glued = format!("{reference}{suffix}");
                assert_eq!(
                    parts(&glued),
                    vec![(TokenKind::Identifier, glued.clone())],
                    "{glued}"
                );
            }
            // A digit does not end the shape: it joins the digit run, so the
            // token stays a single one and keeps its prefix's kind.
            let padded = format!("{reference}0");
            assert_eq!(parts(&padded), vec![(kind, padded.clone())], "{padded}");
        }
    }
    // Glued surface-prefix identifiers remain plain identifiers.
    for glued in [
        "o0_foo", "o0a", "s1_copy", "vol0_tmp", "geo1x", "xyz0_pos", "vel2_in", "rgba0_bg",
        "mesh0_hi",
    ] {
        one_identifier(glued);
    }
}

#[test]
fn surface_ref_boundary_2x_out_of_range_refs_are_surface_tokens() {
    // `o` plus digits is a surface token at any width, so the range refusal is
    // raised by the surface positions and not by a fallback identifier.
    for reference in ["o8", "o9", "o10", "o00", "o99"] {
        assert_eq!(
            parts(reference),
            vec![(TokenKind::Surface, reference.to_string())],
            "{reference}"
        );
    }
    // A glued suffix never becomes a surface, including an out-of-range one.
    for glued in ["o8_custom", "o8a", "o10x", "o007_"] {
        one_identifier(glued);
    }
    // Case is significant: `O8` is not a surface prefix.
    for identifier in ["O0", "O8", "S0"] {
        one_identifier(identifier);
    }
}

#[test]
fn surface_ref_boundary_2x_underscore_and_uppercase_start_are_identifiers() {
    for identifier in ["_", "_a", "_0", "_x9", "Let", "True", "Render", "Search"] {
        one_identifier(identifier);
    }
    // The lowercase keywords stay keywords.
    for keyword in ["let", "true", "render", "search", "false", "subchain"] {
        assert_eq!(
            parts(keyword),
            vec![(TokenKind::Keyword, keyword.to_string())],
            "{keyword}"
        );
    }
    // `write`, `if` and friends are recognized by lexeme elsewhere and stay
    // identifiers here.
    for identifier in ["write", "if", "else", "return"] {
        one_identifier(identifier);
    }
}

#[test]
fn surface_ref_boundary_2x_punctuation_closes_a_reference() {
    assert_eq!(
        parts("o8.o9"),
        vec![
            (TokenKind::Surface, "o8".to_string()),
            (TokenKind::Punctuation, ".".to_string()),
            (TokenKind::Surface, "o9".to_string()),
        ]
    );
    assert_eq!(
        parts("o0 o0_ o0a"),
        vec![
            (TokenKind::Surface, "o0".to_string()),
            (TokenKind::Identifier, "o0_".to_string()),
            (TokenKind::Identifier, "o0a".to_string()),
        ]
    );
    // The continuation set is ASCII only, so a non-ASCII letter ends the
    // reference rather than gluing onto it, and is then an unexpected
    // character in its own right.
    for source in ["o0é", "s1é", "o0 §"] {
        let error = tokenize_dsl(source, "<test>").expect_err(source);
        assert!(
            error.message.starts_with("L001: Unexpected character "),
            "{source:?}: {error}"
        );
    }
    assert_eq!(
        (
            tokenize_dsl("o0é", "<test>").unwrap_err().line,
            tokenize_dsl("o0é", "<test>").unwrap_err().column
        ),
        (1, 3)
    );
}

#[test]
fn surface_ref_boundary_2x_unexpected_symbols_are_l001_with_location() {
    for (source, line, column, symbol) in [
        ("@", 1, 1, '@'),
        ("noise()\n  ~ x", 2, 3, '~'),
        ("search synth\n\t$", 2, 2, '$'),
        ("let x = 1 § 2", 1, 11, '§'),
        // A non-ASCII character before the stray symbol advances the column by
        // one character, not by its UTF-8 width.
        ("let s = \"é\" @\n", 1, 13, '@'),
        // A block comment that spans lines leaves the later line accurate.
        ("/* a\n b */ $", 2, 7, '$'),
    ] {
        let error = tokenize_dsl(source, "sym.dsl").expect_err(source);
        assert_eq!(
            error.message,
            format!("L001: Unexpected character '{symbol}' at line {line} col {column}"),
            "{source:?}"
        );
        // The column is 1-based and counts characters; the index is the byte
        // offset of the same character.
        assert_eq!(
            (
                error.source_name.as_str(),
                error.line,
                error.column,
                error.index
            ),
            (
                "sym.dsl",
                line,
                column,
                source.find(symbol).expect("symbol")
            ),
            "{source:?}"
        );
    }
    // The same characters are content inside a string or a comment.
    for source in [
        "let s = \"@ $ ~ §\"",
        "'@'",
        "// @ $ ~ §\nlet s = 1",
        "/* @ $ ~ § */ let s = 1",
    ] {
        tokenize_dsl(source, "<test>").unwrap_or_else(|error| panic!("{source:?}: {error}"));
    }
}

#[test]
fn surface_ref_boundary_2x_parse_refuses_standalone_out_of_range_only() {
    let out_of_range = "Surface reference must be o0 through o7";
    // A standalone `o8` in a surface position is refused at the reference.
    for (source, line, column) in [
        ("search synth\nnoise().write(o8)\nrender(o0)\n", 2, 15),
        ("search synth\nnoise().write(o9)\nrender(o0)\n", 2, 15),
        ("search synth\nnoise().write(o10)\nrender(o0)\n", 2, 15),
        ("search synth\nnoise().write(o0)\nrender(o8)\n", 3, 8),
        ("search synth\nnoise().write(o0)\nrender(o10)\n", 3, 8),
    ] {
        let error: DslError = parse_dsl(source, "<test>").expect_err(source);
        assert_eq!(error.message, out_of_range, "{source:?}");
        assert_eq!((error.line, error.column), (line, column), "{source:?}");
    }
    // `o8_custom` is an identifier, so it takes the call-level non-surface
    // refusal and no range message; `Mode.o8` is a member access and parses
    // cleanly. The parser leaves a bare identifier in `write` for the compiler.
    let glued = compile_dsl(
        "search synth\nnoise().write(o8_custom)\nrender(o0)\n",
        "<test>",
    )
    .expect_err("a name is not a surface");
    assert_eq!(
        glued.message, "write(surface) requires a surface reference o0 through o7",
        "{glued}"
    );
    assert_eq!((glued.line, glued.column), (2, 9), "{glued}");

    let member = parse_dsl(
        "search synth\nlet m = Mode.o8\nnoise().write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect("a member access is not a surface");
    match &member.bindings[0].value {
        DslValue::Identifier { name, .. } => assert_eq!(name, "Mode.o8"),
        other => panic!("expected an identifier binding, got {other:?}"),
    }
}
