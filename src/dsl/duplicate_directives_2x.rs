//! 2.x top-level directives appear at most once and before the chain.
//!
//! These tests pin the diagnostics for the mistakes that come from repeating
//! or misplacing a top-level directive: a second `search`, a second `seed`, a
//! second `render(...)`, and a directive written after the chain has started.
//! Each case is checked through both `parse_dsl` and `compile_dsl`, twice in a
//! row, so the outcome is a located error rather than a silently overwritten
//! field and the same error is reported on every run.

use crate::dsl::{DslError, DslProgram, compile_dsl, parse_dsl};

const DUPLICATE_SEARCH: &str = "P004: Only one search directive is allowed per program";
const DUPLICATE_SEED: &str = "P011: Only one seed directive is allowed per program";
const END_OF_INPUT: &str = "Expected end of input";

/// Parse `source` twice and require the two attempts to agree, then return the
/// (necessarily shared) error. A repeated directive must never be accepted.
fn stable_error(source: &str) -> DslError {
    let first = parse_dsl(source, "directives.dsl").expect_err(source);
    let second = parse_dsl(source, "directives.dsl").expect_err(source);
    assert_eq!(first, second, "{source:?} is not deterministic");
    first
}

fn parse(source: &str) -> DslProgram {
    parse_dsl(source, "directives.dsl").unwrap_or_else(|error| panic!("{source:?}: {error}"))
}

/// The compiler must report the parser's diagnostic unchanged, so a duplicate
/// never degrades into a later, less specific failure.
fn assert_parser_and_compiler_agree(source: &str, message: &str) {
    let parsed = stable_error(source);
    assert_eq!(parsed.message, message, "{source:?}");
    let compiled = compile_dsl(source, "directives.dsl").expect_err(source);
    assert_eq!(
        (compiled.message.as_str(), compiled.line, compiled.column),
        (parsed.message.as_str(), parsed.line, parsed.column),
        "{source:?}"
    );
}

#[test]
fn duplicate_directives_2x_search_repeat_is_named_where_it_stands() {
    // The second `search` is reported at its own keyword, whatever separates
    // the two directives: a line break, semicolons, or a comment.
    for (source, line, column) in [
        ("search synth\nsearch filter\nnoise().write(o0)\n", 2, 1),
        ("search synth\n\n;;\nsearch filter\n", 4, 1),
        ("search synth // first\nsearch filter\n", 2, 1),
        ("search synth seed 1 search filter\n", 1, 21),
        (
            "search synth\nseed 1\nsearch filter\nnoise().write(o0)\n",
            3,
            1,
        ),
    ] {
        let error = stable_error(source);
        assert_eq!(error.message, DUPLICATE_SEARCH, "{source:?}");
        assert_eq!((error.line, error.column), (line, column), "{source:?}");
        assert_parser_and_compiler_agree(source, DUPLICATE_SEARCH);
    }
}

#[test]
fn duplicate_directives_2x_search_repeat_keeps_the_first_namespace_list() {
    // The first directive is the one on record: the error is not a compile
    // failure over the second list, and the first list parses on its own.
    assert_eq!(
        parse("search synth, filter\nnoise().write(o0)\n").search,
        ["synth", "filter"]
    );
    for source in [
        "search synth, filter\nsearch mixer\nnoise().write(o0)\n",
        "search synth\nsearch mixer, synth\nnoise().write(o0)\n",
    ] {
        assert_parser_and_compiler_agree(source, DUPLICATE_SEARCH);
    }
}

#[test]
fn duplicate_directives_2x_seed_repeat_is_p011() {
    for (source, line, column) in [
        ("search synth\nseed 1\nseed 2\nnoise().write(o0)\n", 3, 1),
        ("search synth\nseed 1;;\nseed 2\nnoise().write(o0)\n", 3, 1),
        ("search synth\nseed 1 seed 2\nnoise().write(o0)\n", 2, 8),
        ("search synth\nseed\n1\nseed\n2\nnoise().write(o0)\n", 4, 1),
        ("search synth\nseed 1 /* c */ seed 2\n", 2, 16),
        ("search synth\nseed 0\n// c\nseed 0\n", 4, 1),
    ] {
        let error = stable_error(source);
        assert_eq!(error.message, DUPLICATE_SEED, "{source:?}");
        assert_eq!((error.line, error.column), (line, column), "{source:?}");
        assert_parser_and_compiler_agree(source, DUPLICATE_SEED);
    }
}

#[test]
fn duplicate_directives_2x_seed_repeat_beats_a_later_statement() {
    // A repeat is a duplicate even when the chain has started, so the code
    // names the repeated header rather than its placement.
    for source in [
        "search synth\nseed 1\nlet a = 1\nseed 2\na().write(o0)\n",
        "search synth\nseed 1\nnoise().write(o0)\nseed 2\n",
        "search synth\nseed 1\nshaders 1.0\nseed 2\nnoise().write(o0)\n",
    ] {
        let error = stable_error(source);
        assert_eq!(error.message, DUPLICATE_SEED, "{source:?}");
    }
    // An out-of-range value is reported as a bad value before it can be
    // recorded, so the repeat never gets the chance to overwrite it.
    let error = stable_error("search synth\nseed 4294967296\nseed 1\n");
    assert_eq!(
        error.message,
        "P011: The seed must be a whole number from 0 to 4294967295"
    );
    assert_eq!((error.line, error.column), (2, 6));
}

#[test]
fn duplicate_directives_2x_render_closes_the_program_once() {
    // `render(...)` is the last statement, so a second call is refused at the
    // token that follows the first one, not silently replacing its surface.
    for (source, line, column) in [
        (
            "search synth\nnoise().write(o0)\nrender(o0)\nrender(o1)\n",
            4,
            1,
        ),
        (
            "search synth\nnoise().write(o0)\nrender(o0) render(o1)\n",
            3,
            12,
        ),
        ("search synth\nrender(o0);\n;render(o1)\n", 3, 2),
        ("search synth\nrender(o0)\n/* c */\nrender(o1)\n", 4, 1),
        ("search synth\nrender(o0)\nsearch filter\n", 3, 1),
        ("search synth\nrender(o0)\nseed 1\n", 3, 1),
    ] {
        let error = stable_error(source);
        assert_eq!(error.message, END_OF_INPUT, "{source:?}");
        assert_eq!((error.line, error.column), (line, column), "{source:?}");
        assert_parser_and_compiler_agree(source, END_OF_INPUT);
    }
    // Trailing semicolons and a single call stay accepted, and the recorded
    // surface is the written one.
    let program = parse("search synth\nrender(o0);;\n");
    assert_eq!(program.render.as_ref().map(|s| s.name.as_str()), Some("o0"));
    assert_eq!(program.chains.len(), 0);
}

#[test]
fn duplicate_directives_2x_directives_after_the_chain_keep_their_code() {
    // Once a chain, a binding or a part has been written, every remaining
    // top-level directive is misplaced: each keeps its own prefix and names
    // the placement rule instead of the duplicate rule.
    for (directive, message) in [
        (
            "seed 1",
            "P011: 'seed' directive must appear before other statements",
        ),
        (
            "gamut p3",
            "P012: 'gamut' directive must appear before other statements",
        ),
        (
            "migration 1",
            "P013: 'migration' directive must appear before other statements",
        ),
        (
            "shaders 1.0",
            "P014: 'shaders' directive must appear before other statements",
        ),
    ] {
        for body in ["noise().write(o0)", "let a = 1", "part p { noise() }"] {
            let source = format!("search synth\n{body}\n{directive}\n");
            let error = stable_error(&source);
            assert_eq!(error.message, message, "{source:?}");
            assert_eq!((error.line, error.column), (3, 1), "{source:?}");
            assert_parser_and_compiler_agree(&source, message);
        }
    }
    // `search` still carries its own code when it is written late.
    let late_search = "search synth\nnoise().write(o0)\nsearch filter\n";
    let error = stable_error(late_search);
    assert_eq!(error.message, DUPLICATE_SEARCH);
    assert_eq!((error.line, error.column), (3, 1));
}

#[test]
fn duplicate_directives_2x_misordered_headers_stay_legal() {
    // Repeating is the mistake; reordering is not. These sources must keep
    // compiling so the duplicate diagnostics above stay the only difference.
    for source in [
        "search synth\nseed 1\ngamut p3\nmigration 1\nnoise().write(o0)\n",
        "search synth\nmigration 1\ngamut p3\nseed 1\nshaders 1.0\nnoise().write(o0)\n",
        "search synth\nseed 1; gamut p3; migration 1\nnoise().write(o0)\n",
    ] {
        let plan =
            compile_dsl(source, "directives.dsl").unwrap_or_else(|e| panic!("{source:?}: {e}"));
        assert!(plan.diagnostics.is_empty(), "{source:?}");
        assert_eq!(plan.ast.seed, Some(1), "{source:?}");
        assert_eq!(plan.ast.migration, Some(1), "{source:?}");
        assert_eq!(parse(source).chains.len(), 1, "{source:?}");
    }
}
