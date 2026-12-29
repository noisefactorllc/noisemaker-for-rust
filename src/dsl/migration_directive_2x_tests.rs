//! 2.x DSL `migration` header directive: recognition, revision bounds and
//! `P013` guard order.
//!
//! `migration <revision>` is a header when `migration` is not followed by `(`
//! or `.`, so `migration()` and `migration.foo` stay ordinary statements rather
//! than being misread as a directive. A valid revision is a whole integer from
//! 1 through 4294967295; trailing semicolons are allowed and comments may sit
//! between the word and its revision.
//!
//! The canonical 2.x parser checks, in this order, duplicate, "after other
//! statements", "before search", then the revision itself — so a misplaced
//! directive reports its placement, never its value. Each guard is asserted
//! with a deliberately invalid revision so the reported message identifies the
//! guard that fired rather than the value.

use crate::dsl::{compile_dsl, parse_dsl};

fn error_message(source: &str) -> String {
    parse_dsl(source, "<test>")
        .map(|_| String::from("<parsed>"))
        .unwrap_or_else(|error| error.message)
}

fn parse(source: &str) -> crate::dsl::DslProgram {
    parse_dsl(source, "<test>").unwrap_or_else(|error| panic!("{source:?}: {}", error.message))
}

const REVISION: &str = "The migration revision must be a whole number from 1 to 4294967295";

#[test]
fn migration_accepts_every_revision_from_one_to_u32_max() {
    for (revision, expected) in [
        ("1", 1u32),
        ("42", 42),
        ("65535", 65535),
        ("4294967294", 4294967294),
        ("4294967295", u32::MAX),
    ] {
        let source = format!("search synth\nmigration {revision}\nnoise().write(o0)\n");
        let program = parse(&source);
        assert_eq!(program.migration, Some(expected), "{revision:?}");
        // The revision belongs to the header, so it starts no statement.
        assert_eq!(program.chains.len(), 1, "{revision:?}");
    }
}

#[test]
fn migration_survives_trailing_semicolons_and_interleaved_comments() {
    // A `;` closes the header the way the next line does.
    for revision in ["1", "4294967295"] {
        let source = format!("search synth\nmigration {revision};;;\nnoise().write(o0)\n");
        let program = parse(&source);
        assert_eq!(
            program.migration,
            Some(revision.parse::<u32>().expect("revision")),
            "{revision:?}"
        );
        assert_eq!(program.chains.len(), 1, "{revision:?}");
    }

    // A comment between the word and its revision is trivia, never the value,
    // and it may sit on the same line or carry the revision to the next one.
    for source in [
        "search synth\nmigration /*c*/ 2\nnoise().write(o0)\n",
        "search synth\nmigration /* c */ 2;\nnoise().write(o0)\n",
        "search synth\nmigration // why\n2\nnoise().write(o0)\n",
        "search synth\nmigration /*c*/\n2\nnoise().write(o0)\n",
    ] {
        let program = parse(source);
        assert_eq!(program.migration, Some(2), "{source:?}");
        assert_eq!(program.chains.len(), 1, "{source:?}");
    }
}

#[test]
fn migration_coexists_with_the_other_headers_in_any_order() {
    for headers in [
        "migration 2\nseed 1\ngamut p3",
        "seed 1\nmigration 2\ngamut p3",
        "seed 1\ngamut p3\nmigration 2",
        "gamut p3\nmigration 2\nseed 1",
    ] {
        let source = format!("search synth\n{headers}\nnoise().write(o0)\n");
        let program = parse(&source);
        assert_eq!(program.migration, Some(2), "{headers:?}");
        assert_eq!(program.seed, Some(1), "{headers:?}");
        assert_eq!(program.gamut, Some("p3"), "{headers:?}");
        assert_eq!(program.chains.len(), 1, "{headers:?}");
    }
}

#[test]
fn migration_call_and_member_forms_are_not_directives() {
    // `migration(` names a binding, so it parses like the same statement under
    // any other identifier and leaves the header unset.
    let program = parse("search synth\nmigration()\nnoise().write(o0)\n");
    assert_eq!(program.migration, None);
    assert_eq!(program.chains.len(), 2);
    assert_eq!(
        program.chains.len(),
        parse("search synth\nzzz()\nnoise().write(o0)\n")
            .chains
            .len()
    );

    // `migration.` opens a member access, which is not a statement start, so it
    // fails with the same plain message an unrelated name gets and never
    // reaches a P013 guard.
    for (source, other) in [
        (
            "search synth\nmigration.foo\nnoise().write(o0)\n",
            "search synth\nzzz.foo\nnoise().write(o0)\n",
        ),
        (
            "search synth\nmigration.foo(1)\nnoise().write(o0)\n",
            "search synth\nzzz.foo(1)\nnoise().write(o0)\n",
        ),
    ] {
        let message = error_message(source);
        assert_eq!(message, error_message(other), "{source:?}");
        assert!(!message.contains("P013"), "{source:?}: {message}");
    }
}

#[test]
fn a_whole_word_in_its_own_case_is_required() {
    // A joined prefix and an upper-case spelling are ordinary identifiers, so
    // neither is a directive and neither reports P013.
    for source in [
        "search synth\nmigration1 2\n",
        "search synth\nmigration_2\n",
        "search synth\nMIGRATION 2\n",
        "search synth\nMigration 2\n",
    ] {
        let message = error_message(source);
        assert!(!message.contains("P013"), "{source:?}: {message}");
    }
}

#[test]
fn invalid_migration_revisions_are_p013() {
    for revision in [
        "0",
        "-1",
        "4294967296",
        "1.5",
        "99999999999999999999",
        "\"2\"",
        "\"\"",
        "p3",
        "true",
        "0x10",
        "+2",
    ] {
        let source = format!("search synth\nmigration {revision}\nnoise().write(o0)\n");
        let message = error_message(&source);
        assert!(message.contains("P013"), "{revision:?}: {message}");
        assert!(message.contains(REVISION), "{revision:?}: {message}");
    }

    // A bare word with no revision at all, at end of input and before a
    // statement.
    for source in [
        "search synth\nmigration\n",
        "search synth\nmigration\nnoise().write(o0)\n",
        "search synth\nmigration;\nnoise().write(o0)\n",
    ] {
        let message = error_message(source);
        assert!(message.contains("P013"), "{source:?}: {message}");
        assert!(message.contains(REVISION), "{source:?}: {message}");
    }
}

#[test]
fn migration_guard_order_is_duplicate_then_body_then_search_then_value() {
    // (1) A duplicate beats an invalid revision on the repeated directive.
    for source in [
        "search synth\nmigration 1\nmigration 0\nnoise().write(o0)\n",
        "search synth\nmigration 1\nmigration 2\nnoise().write(o0)\n",
        "search synth\nmigration 1\nmigration 1.5\n",
        "search synth\nmigration 1\nseed 2\nmigration 3\n",
        // A repeat after a body statement is still a duplicate: guard (1) is
        // checked before guard (2), so placement never speaks for it.
        "search synth\nmigration 1\nnoise().write(o0)\nmigration 0\n",
    ] {
        let message = error_message(source);
        assert!(message.contains("P013"), "{source:?}: {message}");
        assert!(
            message.contains("Only one migration directive is allowed per program"),
            "{source:?}: {message}"
        );
    }

    // (2) Body placement beats both the missing `search` and the value, so a
    // misplaced directive with an invalid revision still reports placement.
    for source in [
        "search synth\nnoise().write(o0)\nmigration 0\n",
        "noise().write(o0)\nmigration 2\nsearch synth\n",
        "noise().write(o0)\nmigration 0\n",
    ] {
        let message = error_message(source);
        assert!(message.contains("P013"), "{source:?}: {message}");
        assert!(
            message.contains("'migration' directive must appear before other statements"),
            "{source:?}: {message}"
        );
    }

    // Each kind of statement closes the header block, whether or not the
    // revision is valid.
    for statement in ["noise().write(o0)\n", "let a = 1\n", "part p {noise()}\n"] {
        for revision in ["0", "2"] {
            let source = format!("search synth\n{statement}migration {revision}\n");
            let message = error_message(&source);
            assert!(
                message.contains("must appear before other statements"),
                "{source:?}: {message}"
            );
        }
    }

    // (3) With no preceding statement, the search guard wins over the value.
    for source in [
        "migration 0\nsearch synth\n",
        "migration\nsearch synth\n",
        "migration 1.5\nsearch synth\n",
        "migration 2\nsearch synth\n",
        "migration 1\nmigration 0\nsearch synth\n",
    ] {
        let message = error_message(source);
        assert!(message.contains("P013"), "{source:?}: {message}");
        assert!(
            message.contains("'migration' directive must follow the search directive"),
            "{source:?}: {message}"
        );
    }

    // (4) Only a well-placed, single directive with a bad revision reaches the
    // value check.
    let message = error_message("search synth\nmigration 0\nnoise().write(o0)\n");
    assert_eq!(message, format!("P013: {REVISION}"));
}

#[test]
fn a_valid_migration_reaches_the_compiled_plan() {
    let source = "search synth\nmigration 2\nnoise().write(o0)\nrender(o0)\n";
    let plan = compile_dsl(source, "<test>").expect(source);
    assert_eq!(plan.ast.migration, Some(2));
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
    // Without the directive the field stays unset and nothing else changes.
    let plain =
        compile_dsl("search synth\nnoise().write(o0)\nrender(o0)\n", "<test>").expect("plain");
    assert_eq!(plain.ast.migration, None);
    assert!(plain.diagnostics.is_empty(), "{:?}", plain.diagnostics);
}
