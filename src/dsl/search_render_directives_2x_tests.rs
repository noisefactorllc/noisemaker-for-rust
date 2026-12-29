//! 2.x DSL `search` directive ordering and `render(...)` argument edges.
//!
//! `search` is a program header: it names the effect namespaces a program
//! resolves against, in source order, and it may appear exactly once, before
//! any chain, `let`, `part` or `render` statement. `render(...)` takes a single
//! output reference (o0 through o7) and closes the program.

use crate::dsl::{compile_dsl, parse_dsl};

fn program_search(source: &str) -> Vec<String> {
    parse_dsl(source, "<test>")
        .unwrap_or_else(|error| panic!("{source:?}: {}", error.message))
        .search
}

fn error_message(source: &str) -> String {
    parse_dsl(source, "<test>")
        .map(|_| String::from("<parsed>"))
        .unwrap_or_else(|error| error.message)
}

#[test]
fn search_directive_keeps_multi_namespace_order() {
    let source = "search synth, filter, mixer\nsolid(color: #369).write(o0)\nrender(o0)\n";
    assert_eq!(program_search(source), ["synth", "filter", "mixer"]);
    // The compiled plan carries the same list, in the same order, so a later
    // statement cannot reorder or drop a namespace.
    let plan = compile_dsl(source, "<test>").expect(source);
    assert_eq!(plan.search, ["synth", "filter", "mixer"]);
    // Reversing the source list reverses the plan list instead of sorting it.
    let reversed = "search mixer, filter, synth\nsolid(color: #369).write(o0)\nrender(o0)\n";
    assert_eq!(program_search(reversed), ["mixer", "filter", "synth"]);
    assert_eq!(
        compile_dsl(reversed, "<test>").expect(reversed).search,
        ["mixer", "filter", "synth"]
    );
}

#[test]
fn search_accepts_every_catalog_namespace() {
    // The directive's accepted set is pinned to the catalog the compiler
    // resolves against, so a namespace added to the catalog cannot be refused
    // here and one dropped from it cannot linger.
    let catalog = crate::catalog::effect_catalog().expect("embedded catalog");
    let mut namespaces: Vec<String> = catalog
        .effects
        .values()
        .map(|effect| effect.namespace.clone())
        .collect();
    namespaces.sort();
    namespaces.dedup();
    let source = format!(
        "search {}\nsolid(color: #369).write(o0)\nrender(o0)\n",
        namespaces.join(", ")
    );
    assert_eq!(program_search(&source), namespaces);
}

#[test]
fn duplicate_search_directive_is_rejected() {
    for source in [
        "search synth\nsearch filter\nsolid(color: #369).write(o0)\nrender(o0)\n",
        "search synth, filter\nsearch mixer\nsolid(color: #369).write(o0)\nrender(o0)\n",
    ] {
        let message = error_message(source);
        assert_eq!(
            message, "P004: Only one search directive is allowed per program",
            "{source:?}"
        );
        // compile_dsl reports the same diagnostic, not a fallback parse error.
        let compiled = compile_dsl(source, "<test>").expect_err(source);
        assert_eq!(compiled.message, message, "{source:?}");
    }
}

#[test]
fn out_of_order_search_directive_is_rejected() {
    for source in [
        "solid(color: #369).write(o0)\nsearch filter\nrender(o0)\n",
        "let tint = 3\nsearch filter\nnoise(seed: tint).write(o0)\nrender(o0)\n",
    ] {
        let message = error_message(source);
        assert_eq!(
            message, "P004: search directive must appear before other statements",
            "{source:?}"
        );
    }
}

#[test]
fn trailing_comma_or_empty_search_is_rejected() {
    // Each source names the token the empty slot lands on: the list is one
    // line, so `noise` on the next line is reported as a namespace instead of
    // being adopted as one, and a name outside the catalog namespaces is
    // refused where it is written.
    for (source, offending) in [
        (
            "search synth,\nsolid(color: #369).write(o0)\nrender(o0)\n",
            "solid",
        ),
        (
            "search synth, filter,\nsolid(color: #369).write(o0)\nrender(o0)\n",
            "solid",
        ),
        (
            "search\nsolid(color: #369).write(o0)\nrender(o0)\n",
            "solid",
        ),
        ("search synth,\nnoise().write(o0)\nrender(o0)\n", "noise"),
        (
            "search synth, bogus\nsolid(color: #369).write(o0)\nrender(o0)\n",
            "bogus",
        ),
    ] {
        let message = error_message(source);
        assert_eq!(
            message,
            format!("P004: Invalid namespace '{offending}' in search directive"),
            "{source:?}"
        );
        // Nothing is admitted: the program neither parses with a truncated or
        // padded namespace list nor compiles.
        assert!(
            parse_dsl(source, "<test>").is_err(),
            "{source:?} adopted a namespace"
        );
        assert!(
            compile_dsl(source, "<test>").is_err(),
            "{source:?} compiled"
        );
    }
}

#[test]
fn render_takes_one_output_reference() {
    let source = "search synth\nsolid(color: #369).write(o7)\nrender(o7)\n";
    let program = parse_dsl(source, "<test>").expect(source);
    assert_eq!(
        program.render.as_ref().map(|render| render.name.as_str()),
        Some("o7")
    );
    let plan = compile_dsl(source, "<test>").expect(source);
    assert_eq!(plan.render_surface, "o7");
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);

    // A name that is not an output reference, and a missing argument, are both
    // reported as a missing output reference.
    for bad in [
        "search synth\nsolid(color: #369).write(o0)\nrender(foo)\n",
        "search synth\nsolid(color: #369).write(o0)\nrender()\n",
    ] {
        assert_eq!(error_message(bad), "Expected surface reference", "{bad:?}");
    }

    // A second argument leaves its comma where the parser wants the ')'.
    let extra = "search synth\nsolid(color: #369).write(o0)\nrender(o0, o1)\n";
    assert_eq!(error_message(extra), "Expected \")\"", "{extra:?}");
}
