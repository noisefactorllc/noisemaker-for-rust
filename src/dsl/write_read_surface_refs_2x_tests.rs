//! Write/read surface-ref parity for the Rust 2.x DSL.
//!
//! `o0` through `o7` and the literal `none` are the only accepted write or read
//! targets, and every refusal is anchored on the offending token. These refusals
//! carry no code prefix: only directive errors (`P004`, `P011`-`P014`) and lexer
//! errors (`L001`-`L003`) are prefixed, and `P005`/`L004` are not assigned
//! anywhere in this crate. The assertions below therefore match the plain
//! messages the compiler emits.

use super::{TokenKind, compile_dsl, parse_dsl, tokenize_dsl};

const OUTPUTS: [&str; 8] = ["o0", "o1", "o2", "o3", "o4", "o5", "o6", "o7"];

fn compiled_surface(source: &str) -> String {
    let plan = compile_dsl(source, "<test>")
        .unwrap_or_else(|error| panic!("{source:?}: {}", error.message));
    assert!(
        plan.diagnostics.is_empty(),
        "{source:?}: {:?}",
        plan.diagnostics
    );
    plan.render_surface
}

fn compile_error(source: &str) -> (String, usize, usize) {
    let error = compile_dsl(source, "<test>").expect_err(source);
    (error.message, error.line, error.column)
}

fn token_kinds(source: &str) -> Vec<(TokenKind, String)> {
    tokenize_dsl(source, "<test>")
        .unwrap_or_else(|error| panic!("{source:?}: {}", error.message))
        .into_iter()
        .filter(|token| token.kind != TokenKind::Eof)
        .map(|token| (token.kind, token.lexeme))
        .collect()
}

// A write target keeps exactly the name the source used -- including `o0` and
// `o7` at the ends of the range -- so no later target can shift or collapse it.
#[test]
fn write_accepts_every_output_as_its_own_name() {
    for surface in OUTPUTS {
        let source = format!("search synth\nnoise().write({surface})\nrender({surface})\n");
        assert_eq!(compiled_surface(&source), surface, "{source:?}");
    }

    let chained = "search synth\nnoise().write(o0)\nnoise().write(o7)\nrender(o7)\n";
    assert_eq!(compiled_surface(chained), "o7");
}

// `none` is a literal write destination in 2.x: it compiles as itself, and a
// same-named binding does not turn it into a surface.
#[test]
fn write_none_is_a_literal_destination() {
    assert_eq!(
        compiled_surface("search synth\nnoise().write(none)\n"),
        "none"
    );
    assert_eq!(
        compiled_surface("search synth\nlet none = o1\nnoise().write(none)\n"),
        "none"
    );
}

// A read starts a chain from a surface and passes that surface through to a
// following write; `o0` and `o7` are accepted, everything else is refused.
#[test]
fn read_accepts_output_refs_and_refuses_other_names() {
    let from_o0 = "search synth\nnoise().write(o0)\nread(o0).write(o1)\nrender(o1)\n";
    assert_eq!(compiled_surface(from_o0), "o1");

    let from_o7 = "search synth\nnoise().write(o7)\nread(o7).write(o0)\nrender(o0)\n";
    assert_eq!(compiled_surface(from_o7), "o0");

    for target in ["s0", "s8"] {
        let source =
            format!("search synth\nnoise().write(o0)\nread({target}).write(o1)\nrender(o1)\n");
        let (message, line, column) = compile_error(&source);
        assert_eq!(
            message, "read(surface) requires a surface reference o0 through o7",
            "{source:?}"
        );
        assert_eq!((line, column), (3, 1), "{source:?}");
    }

    let empty = "search synth\nnoise().write(o0)\nread().write(o1)\nrender(o1)\n";
    assert_eq!(
        compile_error(empty),
        (
            "read(surface) requires a surface reference o0 through o7".to_owned(),
            3,
            1
        )
    );
}

// A non-surface or out-of-range write target is refused at the call. A bare
// identifier reaches the call-level check; `o8` and `o08` are lexed as surface
// references and are refused by the parser on the reference itself.
#[test]
fn write_refuses_non_surface_and_out_of_range_targets() {
    for (source, line, column) in [
        ("search synth\nnoise().write(foo)\nrender(o0)\n", 2, 9),
        ("search synth\nnoise().write(s0)\nrender(o0)\n", 2, 9),
        ("search synth\nnoise().write(s8)\nrender(o0)\n", 2, 9),
        ("search synth\nnoise().write()\nrender(o0)\n", 2, 9),
    ] {
        let (message, actual_line, actual_column) = compile_error(source);
        assert_eq!(
            message, "write(surface) requires a surface reference o0 through o7",
            "{source:?}"
        );
        assert_eq!((actual_line, actual_column), (line, column), "{source:?}");
    }

    for target in ["o8", "o08", "o99"] {
        let source = format!("search synth\nnoise().write({target})\nrender(o0)\n");
        let (message, line, column) = compile_error(&source);
        assert_eq!(
            message, "Surface reference must be o0 through o7",
            "{source:?}"
        );
        assert_eq!((line, column), (2, 15), "{source:?}");

        // The parser reports the same refusal without compiling.
        let parsed = parse_dsl(&source, "<test>").expect_err(source.as_str());
        assert_eq!(parsed.message, "Surface reference must be o0 through o7");
        assert_eq!((parsed.line, parsed.column), (2, 15), "{source:?}");
    }
}

// Out-of-range references are refused in every position: a mid-chain read and a
// render target both report the reference, not the call.
#[test]
fn out_of_range_refs_are_refused_in_read_and_render_positions() {
    for (source, line, column) in [
        (
            "search synth\nnoise().write(o0)\nread(o8).write(o1)\nrender(o1)\n",
            3,
            6,
        ),
        (
            "search synth\nnoise().write(o0)\nread(o99).write(o1)\nrender(o1)\n",
            3,
            6,
        ),
        ("search synth\nnoise().write(o0)\nrender(o8)\n", 3, 8),
        ("search synth\nnoise().write(o0)\nrender(o99)\n", 3, 8),
    ] {
        let (message, actual_line, actual_column) = compile_error(source);
        assert_eq!(
            message, "Surface reference must be o0 through o7",
            "{source:?}"
        );
        assert_eq!((actual_line, actual_column), (line, column), "{source:?}");
    }

    // `s8` is not a surface reference at all, so the render grammar reports the
    // missing reference rather than a range violation.
    let render_s8 = "search synth\nnoise().write(o0)\nrender(s8)\n";
    assert_eq!(
        compile_error(render_s8),
        ("Expected surface reference".to_owned(), 3, 8)
    );
    let parsed = parse_dsl(render_s8, "<test>").expect_err("render(s8) is a parse error");
    assert_eq!(parsed.message, "Expected surface reference");
    assert_eq!((parsed.line, parsed.column), (3, 8));
}

// The surface ref is a lexer token in the `o<digits>` shape; the 0..7 range is a
// parser check. Names in the `s<digit>` shape are plain identifiers, which is
// why `write(s0)` reaches the call-level message while `write(o8)` does not.
#[test]
fn surface_refs_lex_as_surface_tokens_outside_the_range_too() {
    let tokens = token_kinds("o0 o7 o8 o99 s0 s8 none foo");
    let expected: Vec<(TokenKind, String)> = [
        ("o0", TokenKind::Surface),
        ("o7", TokenKind::Surface),
        ("o8", TokenKind::Surface),
        ("o99", TokenKind::Surface),
        ("s0", TokenKind::Identifier),
        ("s8", TokenKind::Identifier),
        ("none", TokenKind::Identifier),
        ("foo", TokenKind::Identifier),
    ]
    .into_iter()
    .map(|(lexeme, kind)| (kind, lexeme.to_owned()))
    .collect();
    assert_eq!(tokens, expected);

    // Lexer diagnostics do exist, but none of them is `L004`.
    let lexer_error = tokenize_dsl("search synth\nnoise().write(#)\n", "<test>")
        .expect_err("a bare # does not lex");
    assert!(
        lexer_error.message.starts_with("L001:"),
        "{}",
        lexer_error.message
    );
}
