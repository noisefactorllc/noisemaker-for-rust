//! 2.x DSL header directives: `seed`, `gamut` and `shaders`.
//!
//! All three are program headers that follow `search` and precede every chain,
//! `let`, `part` and `render` statement, in any order among themselves. Each
//! records one field on the AST (`seed`, `gamut`, `shaders`) and is accepted at
//! most once. A misplaced header is `P011` for `seed`, `P012` for `gamut` and
//! `P014` for `shaders`; the same codes report a duplicate or an invalid value.
//!
//! The canonical 2.x parser (parser.js:774-915) checks, in this order,
//! duplicate, "after other statements", "before search", value. It does *not*
//! require a header's value to sit on the header's own line: only `shaders`
//! pins the version to its line and rejects same-line trailing tokens.

use crate::dsl::{compile_dsl, parse_dsl};

fn error_message(source: &str) -> String {
    parse_dsl(source, "<test>")
        .map(|_| String::from("<parsed>"))
        .unwrap_or_else(|error| error.message)
}

fn parse(source: &str) -> crate::dsl::DslProgram {
    parse_dsl(source, "<test>").unwrap_or_else(|error| panic!("{source:?}: {}", error.message))
}

#[test]
fn headers_in_any_valid_order_record_their_fields() {
    // Every ordering of the three headers is legal as long as they follow
    // `search` and precede the chain, so each field is set independently of
    // the source position of its directive.
    for headers in [
        "seed 3\ngamut p3\nshaders 1",
        "seed 3\nshaders 1\ngamut p3",
        "gamut p3\nseed 3\nshaders 1",
        "gamut p3\nshaders 1\nseed 3",
        "shaders 1\nseed 3\ngamut p3",
        "shaders 1\ngamut p3\nseed 3",
    ] {
        let source = format!("search synth\n{headers}\nnoise().write(o0)\nrender(o0)\n");
        let program = parse(&source);
        assert_eq!(program.seed, Some(3), "{headers:?}");
        assert_eq!(program.gamut, Some("p3"), "{headers:?}");
        assert_eq!(
            program.shaders.as_ref().map(|p| p.version.as_str()),
            Some("1"),
            "{headers:?}"
        );
        assert_eq!(program.search, ["synth"], "{headers:?}");
        assert_eq!(program.chains.len(), 1, "{headers:?}");
    }
}

#[test]
fn headers_may_be_separated_by_semicolons_on_one_line() {
    // A `;` terminates a header just as a line break does, so one line can
    // carry the whole header block without reordering it.
    let program = parse("search synth\nseed 4294967295; gamut p3; shaders 1\nnoise().write(o0)\n");
    assert_eq!(program.seed, Some(u32::MAX));
    assert_eq!(program.gamut, Some("p3"));
    assert_eq!(
        program.shaders.as_ref().map(|p| p.version.as_str()),
        Some("1")
    );
}

#[test]
fn headers_map_into_the_compiled_plan() {
    let source = "search synth\nseed 7\ngamut p3\nshaders 1\nnoise().write(o0)\nrender(o0)\n";
    let plan = compile_dsl(source, "<test>").expect(source);
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
    assert_eq!(plan.ast.seed, Some(7));
    assert_eq!(plan.ast.gamut, Some("p3"));
    assert_eq!(
        plan.ast.shaders.as_ref().map(|p| p.version.as_str()),
        Some("1")
    );
    // A `shaders` header selects a bundled 1.x edition; without one the plan
    // compiles against the 2.x catalog.
    assert!(plan.shaders.is_some(), "{:?}", plan.shaders);
    assert!(plan.edition.is_some(), "{:?}", plan.edition);

    let plain = compile_dsl("search synth\nseed 7\nnoise().write(o0)\n", "<test>").expect("plain");
    assert_eq!(plain.ast.seed, Some(7));
    assert_eq!(plain.ast.gamut, None);
    assert!(plain.shaders.is_none());
    assert!(plain.edition.is_none());
}

#[test]
fn header_precision_follows_the_version_parts() {
    for (version, precision) in [("1", "major"), ("1.0", "minor"), ("1.0.353", "patch")] {
        let source = format!("search synth\nshaders {version}\nnoise().write(o0)\n");
        let program = parse(&source);
        let pragma = program.shaders.expect("shaders recorded");
        assert_eq!(pragma.version, version);
        assert_eq!(pragma.precision, precision, "{version:?}");
    }
}

#[test]
fn seed_and_gamut_accept_a_value_on_the_following_line() {
    // Canonical parser.js reads each of these values without a same-line gate:
    // `seed` (785-793) and `gamut` (816-823) take the next token whatever line
    // it starts on, and `migration` (849-857) behaves the same way.
    for (source, expected_seed) in [
        ("search synth\nseed\n3\nnoise().write(o0)\n", Some(3)),
        (
            "search synth\nseed\n4294967295\nnoise().write(o0)\n",
            Some(u32::MAX),
        ),
        ("search synth\nseed\n0\nnoise().write(o0)\n", Some(0)),
    ] {
        let program = parse(source);
        assert_eq!(program.seed, expected_seed, "{source:?}");
        // The value token is consumed by the header, not parsed as a statement.
        assert_eq!(program.chains.len(), 1, "{source:?}");
    }

    for source in [
        "search synth\ngamut\np3\nnoise().write(o0)\n",
        "search synth\nmigration\n2\nnoise().write(o0)\n",
    ] {
        let program = parse(source);
        assert_eq!(program.chains.len(), 1, "{source:?}");
    }
    assert_eq!(parse("search synth\ngamut\np3\n").gamut, Some("p3"));
    assert_eq!(parse("search synth\nmigration\n2\n").migration, Some(2));
}

#[test]
fn seed_gamut_and_migration_accept_a_same_line_trailer() {
    // There is no `reject_header_trailer` rule for these three directives:
    // canonical parser.js advances past the value token and lets the next
    // directive or statement begin on the same line.
    let program = parse("search synth\nseed 3 gamut p3\nnoise().write(o0)\n");
    assert_eq!(program.seed, Some(3));
    assert_eq!(program.gamut, Some("p3"));
    assert_eq!(program.chains.len(), 1);

    let program = parse("search synth\nseed 7 noise().write(o0)\n");
    assert_eq!(program.seed, Some(7));
    assert_eq!(program.chains.len(), 1);

    let program = parse("search synth\nmigration 2 seed 3 gamut p3\nnoise().write(o0)\n");
    assert_eq!(program.migration, Some(2));
    assert_eq!(program.seed, Some(3));
    assert_eq!(program.gamut, Some("p3"));
    assert_eq!(program.chains.len(), 1);
}

#[test]
fn shaders_requires_its_version_on_the_directive_line() {
    // Only `shaders` enforces `first.line === start.line`, so a version on the
    // following line is P014 rather than accepted.
    for source in [
        "search synth\nshaders\n1.0\nnoise().write(o0)\n",
        "search synth\nshaders\n1\nnoise().write(o0)\n",
        "search synth\nshaders\nnoise().write(o0)\n",
    ] {
        let message = error_message(source);
        assert!(message.contains("P014"), "{source:?}: {message}");
        assert!(message.contains("1.x version"), "{source:?}: {message}");
    }
}

#[test]
fn shaders_dotted_segments_must_touch_each_other() {
    // `1.0.353` tokenizes as `1.0` then `.353`; canonical joins the pieces only
    // when the next token starts exactly where the previous one ended.
    let program = parse("search synth\nshaders 1.0.353\nnoise().write(o0)\n");
    let pragma = program.shaders.expect("shaders recorded");
    assert_eq!(pragma.version, "1.0.353");
    assert_eq!(pragma.precision, "patch");

    for (source, token) in [
        ("search synth\nshaders 1 .0\nnoise().write(o0)\n", ".0"),
        (
            "search synth\nshaders 1.0 .353\nnoise().write(o0)\n",
            ".353",
        ),
    ] {
        let message = error_message(source);
        assert!(message.contains("P014"), "{source:?}: {message}");
        assert!(
            message.contains(&format!("Unexpected token '{token}' in shaders directive")),
            "{source:?}: {message}"
        );
    }
}

#[test]
fn shaders_rejects_same_line_trailing_tokens() {
    for token in ["extra", "1", "p3"] {
        let source = format!("search synth\nshaders 1.0 {token}\nnoise().write(o0)\n");
        let message = error_message(&source);
        assert!(message.contains("P014"), "{source:?}: {message}");
        assert!(
            message.contains(&format!("Unexpected token '{token}' in shaders directive")),
            "{source:?}: {message}"
        );
    }
    // A semicolon or a comment is not a trailing token, and the next line is
    // free to hold another directive.
    let program = parse("search synth\nshaders 1.0; seed 3\nnoise().write(o0)\n");
    assert_eq!(program.seed, Some(3));
    let program = parse("search synth\nshaders 1.0 // bundled\nseed 3\nnoise().write(o0)\n");
    assert_eq!(program.seed, Some(3));
    assert_eq!(
        program.shaders.as_ref().map(|p| p.version.as_str()),
        Some("1.0")
    );
}

#[test]
fn header_guard_order_is_duplicate_then_body_then_search_then_value() {
    // (1) duplicate wins over the body-order check.
    let message = error_message("search synth\nseed 1\nnoise().write(o0)\nseed 2\n");
    assert!(message.contains("P011"), "{message}");
    assert!(message.contains("Only one seed directive"), "{message}");
    let message = error_message("search synth\nshaders 1\nnoise().write(o0)\nshaders 99\n");
    assert!(message.contains("Only one shaders directive"), "{message}");

    // (2) body-order wins over search-order: statements without a `search`
    // still report "must appear before other statements" first.
    for (header, code) in [
        ("seed 3", "P011"),
        ("gamut p3", "P012"),
        ("shaders 1", "P014"),
    ] {
        let source = format!("noise().write(o0)\n{header}\nsearch synth\n");
        let message = error_message(&source);
        assert!(message.contains(code), "{source:?}: {message}");
        assert!(
            message.contains("must appear before other statements"),
            "{source:?}: {message}"
        );
    }

    // (3) search-order wins over value validation.
    for (header, code) in [
        ("seed x", "P011"),
        ("gamut srgb", "P012"),
        ("shaders 9", "P014"),
    ] {
        let source = format!("{header}\nsearch synth\n");
        let message = error_message(&source);
        assert!(message.contains(code), "{source:?}: {message}");
        assert!(
            message.contains("must follow the search directive"),
            "{source:?}: {message}"
        );
    }
}

#[test]
fn headers_after_a_statement_keep_their_code() {
    // One chain, one `let` and one `part` each close the header block, and the
    // reported code is the one that belongs to the misplaced directive.
    for (statement, code, header) in [
        ("noise().write(o0)\n", "P011", "seed 3"),
        ("noise().write(o0)\n", "P012", "gamut p3"),
        ("noise().write(o0)\n", "P014", "shaders 1"),
        ("let a = 1\n", "P011", "seed 3"),
        ("let a = 1\n", "P012", "gamut p3"),
        ("let a = 1\n", "P014", "shaders 1"),
        ("part p {noise()}\n", "P011", "seed 3"),
        ("part p {noise()}\n", "P012", "gamut p3"),
        ("part p {noise()}\n", "P014", "shaders 1"),
    ] {
        let source = format!("search synth\n{statement}{header}\n");
        let message = error_message(&source);
        assert!(message.contains(code), "{source:?}: {message}");
        assert!(
            message.contains("must appear before other statements"),
            "{source:?}: {message}"
        );
    }
}

#[test]
fn duplicate_headers_are_rejected_with_their_code() {
    for (source, code, name) in [
        (
            "search synth\nseed 1\nseed 2\nnoise().write(o0)\n",
            "P011",
            "seed",
        ),
        ("search synth\nseed 0\nseed 0\n", "P011", "seed"),
        ("search synth\ngamut p3\ngamut p3\n", "P012", "gamut"),
        (
            "search synth\nshaders 1\nshaders 1\nnoise().write(o0)\n",
            "P014",
            "shaders",
        ),
        (
            "search synth\nshaders 1.0\nshaders 1.0.353\n",
            "P014",
            "shaders",
        ),
    ] {
        let message = error_message(source);
        assert!(message.contains(code), "{source:?}: {message}");
        assert!(
            message.contains(&format!("Only one {name} directive is allowed per program")),
            "{source:?}: {message}"
        );
    }
}

#[test]
fn invalid_seed_values_are_p011() {
    for source in [
        "search synth\nseed\nnoise().write(o0)\n",
        "search synth\nseed 1.5\nnoise().write(o0)\n",
        "search synth\nseed -1\nnoise().write(o0)\n",
        "search synth\nseed +3\nnoise().write(o0)\n",
        "search synth\nseed 4294967296\nnoise().write(o0)\n",
        "search synth\nseed \"3\"\nnoise().write(o0)\n",
    ] {
        let message = error_message(source);
        assert!(message.contains("P011"), "{source:?}: {message}");
        assert!(
            message.contains("whole number from 0 to 4294967295"),
            "{source:?}: {message}"
        );
    }
    // Both ends of the u32 range are accepted.
    for (source, expected) in [
        ("search synth\nseed 0\nnoise().write(o0)\n", 0),
        (
            "search synth\nseed 4294967295\nnoise().write(o0)\n",
            u32::MAX,
        ),
    ] {
        assert_eq!(parse(source).seed, Some(expected), "{source:?}");
    }
}

#[test]
fn invalid_gamut_values_are_p012() {
    for source in [
        "search synth\ngamut\nnoise().write(o0)\n",
        "search synth\ngamut srgb\nnoise().write(o0)\n",
        "search synth\ngamut \"p3\"\nnoise().write(o0)\n",
        "search synth\ngamut 3\nnoise().write(o0)\n",
        // Only the documented name is accepted: the gamut is not case-folded.
        "search synth\ngamut P3\nnoise().write(o0)\n",
    ] {
        let message = error_message(source);
        assert!(message.contains("P012"), "{source:?}: {message}");
        assert!(message.contains("must be p3"), "{source:?}: {message}");
    }
}

#[test]
fn invalid_shaders_versions_are_p014() {
    for source in [
        "search synth\nshaders 2\nnoise().write(o0)\n",
        "search synth\nshaders 0.9\nnoise().write(o0)\n",
        "search synth\nshaders 1.00\nnoise().write(o0)\n",
        "search synth\nshaders 01\nnoise().write(o0)\n",
        "search synth\nshaders 1.0.353.1\nnoise().write(o0)\n",
        "search synth\nshaders \"1\"\nnoise().write(o0)\n",
    ] {
        let message = error_message(source);
        assert!(message.contains("P014"), "{source:?}: {message}");
        assert!(message.contains("1.x version"), "{source:?}: {message}");
    }
}
