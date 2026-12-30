//! Phase 2 scene `mesh(...).deform(...)` in the 2.x grammar: the six deform
//! modes of the reference oracle (`twist`, `bend`, `taper`, `wave`, `noise`,
//! `heightMap`) with its named arguments, and the `iterate(deform: N)` binder
//! that repeats a deformed mesh.
//!
//! `.deform()` is not a special case in `parse.rs`: it reaches the parser as one
//! more link in an ordinary chain, so its arguments go through the same named
//! argument list as `.blend()` and `.wireframe()`. `heightMap: o1` is a surface
//! reference in an argument position, which the lexer tags as a `Surface` token
//! and `parse_value_primary` turns into `DslValue::Surface` — so the mode name
//! `"heightMap"` (a string) and the argument name `heightMap` (an identifier)
//! never meet. These tests pin that the generic chain parser keeps each of the
//! six modes whole: call order, argument names and order, the numeric values as
//! written, the surface argument, and the `.iterate(deform: N)` link that
//! follows. Nothing here adds a deform grammar to the parser.
//!
//! Sources are the reference text unchanged (no reformatting), so a lexer or
//! parser change shows up here rather than only in the renderer.
//!
//! `mesh` is outside this port's effect catalog (the compile step reports
//! `Unknown effect "mesh"`), so every assertion is about the parse tree and its
//! reprint; no test compiles a scene program.

use super::parse::{DslArgument, DslCall, DslChain, DslChainElement, DslValue};
use super::{DslError, parse_dsl, unparse_dsl};

// The six reference statements, one per line, between the two directives.
const CANONICAL: &str = concat!(
    "search synth\n",
    "mesh(\"box\").deform(mode: \"twist\", strength: 0.5)\n",
    "mesh(\"plane\").deform(mode: \"bend\", strength: 0.35, axis: \"y\")\n",
    "mesh(\"plane\").deform(mode: \"taper\", strength: 0.4)\n",
    "mesh(\"plane\").deform(mode: \"wave\", strength: 0.2, frequency: 3, phase: 1.5)\n",
    "mesh(\"sphere\").deform(mode: \"noise\", strength: 0.15, frequency: 2, seed: 42)\n",
    "mesh(\"plane\").deform(mode: \"heightMap\", strength: 0.5, frequency: 1, heightMap: o1)\n",
    "render(o0)\n",
);

fn program(body: &str) -> String {
    format!("search synth\n{body}\nrender(o0)\n")
}

fn canonical() -> super::DslProgram {
    parse_dsl(CANONICAL, "deform.dsl").expect("the six deform statements parse")
}

// The chain of one body line, so a test names only its own statement.
fn chain(body: &str) -> DslChain {
    let parsed = parse_dsl(&program(body), "deform.dsl").expect("body parses");
    assert_eq!(parsed.chains.len(), 1, "{body}");
    parsed.chains.into_iter().next().unwrap()
}

fn calls(chain: &DslChain) -> Vec<&DslCall> {
    chain
        .calls
        .iter()
        .map(|element| match element {
            DslChainElement::Call(call) => call,
            other => panic!("expected a call, got {other:?}"),
        })
        .collect()
}

fn names(chain: &DslChain) -> Vec<&str> {
    calls(chain).iter().map(|call| call.name.as_str()).collect()
}

// Argument names in source order, `None` for a positional slot.
fn arg_names(call: &DslCall) -> Vec<Option<&str>> {
    call.args.iter().map(|arg| arg.name.as_deref()).collect()
}

// Every deform argument in the reference is named, so this list is the names.
fn all_named(call: &DslCall) -> Vec<&str> {
    call.args
        .iter()
        .map(|arg| arg.name.as_deref().expect("a named argument"))
        .collect()
}

// The named argument, which every deform argument in the reference is.
fn named<'a>(call: &'a DslCall, name: &str) -> &'a DslArgument {
    call.args
        .iter()
        .find(|arg| arg.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("{}() has no {name} argument: {:?}", call.name, call.args))
}

fn string(value: &DslValue) -> &str {
    match value {
        DslValue::String(text) => text,
        other => panic!("expected a string, got {other:?}"),
    }
}

fn number(value: &DslValue) -> f64 {
    match value {
        DslValue::Number(value) => *value,
        other => panic!("expected a number, got {other:?}"),
    }
}

// The reported column must hold the byte the diagnostic names, so a location
// cannot drift while the text appears unchanged.
fn assert_column(body: &str, error: &DslError, target: char) {
    let line = program(body).lines().nth(1).expect("body line").to_string();
    assert_eq!(line.chars().nth(error.column - 1), Some(target), "{error}");
}

// The six canonical statements, as the (mode, argument-name) shape they parse to.
const MODES: [(&str, &[&str]); 6] = [
    ("twist", &["mode", "strength"]),
    ("bend", &["mode", "strength", "axis"]),
    ("taper", &["mode", "strength"]),
    ("wave", &["mode", "strength", "frequency", "phase"]),
    ("noise", &["mode", "strength", "frequency", "seed"]),
    ("heightMap", &["mode", "strength", "frequency", "heightMap"]),
];

#[test]
fn every_deform_mode_is_a_second_call_in_a_mesh_chain() {
    let parsed = canonical();
    assert_eq!(parsed.chains.len(), 6, "one chain per statement");

    for (chain, (mode, argument_names)) in parsed.chains.iter().zip(MODES) {
        // The chain is exactly `mesh(...)` then `.deform(...)`: the deform link
        // is a sibling call, not an argument of `mesh()`.
        assert_eq!(names(chain), ["mesh", "deform"], "{mode}");
        let [mesh, deform] = calls(chain)[..] else {
            panic!("{mode}: expected two calls");
        };
        assert_eq!(mesh.args.len(), 1, "{mode}: mesh takes its name alone");
        assert_eq!(mesh.args[0].name, None, "{mode}");
        assert!(
            matches!(&mesh.args[0].value, DslValue::String(_)),
            "{mode}: the mesh name is a positional string"
        );
        // Named arguments only, in reference order, and the mode is the string
        // that names the deformation rather than an identifier.
        assert_eq!(deform.arg_mode.as_deref(), Some("named"), "{mode}");
        assert_eq!(all_named(deform), argument_names, "{mode}");
        assert_eq!(string(&named(deform, "mode").value), mode, "{mode}");
    }
}

#[test]
fn deform_arguments_keep_the_reference_values_and_order() {
    let parsed = canonical();
    let strengths: Vec<f64> = parsed
        .chains
        .iter()
        .map(|chain| number(&named(calls(chain)[1], "strength").value))
        .collect();
    assert_eq!(strengths, [0.5, 0.35, 0.4, 0.2, 0.15, 0.5]);

    let wave = calls(&parsed.chains[3])[1];
    assert_eq!(number(&named(wave, "frequency").value), 3.0);
    assert_eq!(number(&named(wave, "phase").value), 1.5);

    let noise = calls(&parsed.chains[4])[1];
    assert_eq!(number(&named(noise, "frequency").value), 2.0);
    assert_eq!(number(&named(noise, "seed").value), 42.0);

    let bend = calls(&parsed.chains[1])[1];
    assert_eq!(string(&named(bend, "axis").value), "y");
}

#[test]
fn height_map_takes_a_surface_reference_as_its_value() {
    // The argument name `heightMap` and the mode `"heightMap"` are different
    // tokens in different roles: one is an identifier before `:`, the other a
    // string value. The value `o1` is a surface reference, not an identifier.
    let chain = chain(
        "mesh(\"plane\").deform(mode: \"heightMap\", strength: 0.5, frequency: 1, heightMap: o1)",
    );
    let deform = calls(&chain)[1];
    assert_eq!(deform.args.len(), 4);
    let surface = &named(deform, "heightMap").value;
    match surface {
        DslValue::Surface(reference) => {
            assert_eq!(reference.name, "o1");
            // The reference starts where `o1` is written on line 2.
            assert_eq!((reference.loc.line, reference.loc.column), (2, 81));
        }
        other => panic!("expected a surface reference, got {other:?}"),
    }
}

#[test]
fn a_height_map_of_any_output_reference_parses() {
    // o0 through o7 are accepted in this position; o8 is out of range and is
    // refused by the surface parser where the reference starts, which is the
    // `o` of `o8`, not the digit that is out of range.
    for name in ["o0", "o1", "o7"] {
        let chain = chain(&format!(
            "mesh(\"plane\").deform(mode: \"heightMap\", heightMap: {name})"
        ));
        match &named(calls(&chain)[1], "heightMap").value {
            DslValue::Surface(reference) => assert_eq!(reference.name, name),
            other => panic!("{name}: expected a surface reference, got {other:?}"),
        }
    }
    let body = "mesh(\"plane\").deform(mode: \"heightMap\", heightMap: o8)";
    let error = parse_dsl(&program(body), "deform.dsl").expect_err("o8 is out of range");
    assert_eq!(error.message, "Surface reference must be o0 through o7");
    assert_column(body, &error, 'o');
}

#[test]
fn iterate_keeps_the_deform_binder_and_the_deformed_link() {
    // `iterate(deform: 3)` repeats the deformation; the binder is a named
    // argument of `iterate()`, and it can follow `.deform()` in one chain.
    let deformed =
        chain("mesh(\"plane\").deform(mode: \"twist\", strength: 0.5).iterate(deform: 3)");
    assert_eq!(names(&deformed), ["mesh", "deform", "iterate"]);
    let iterate = calls(&deformed)[2];
    assert_eq!(arg_names(iterate), [Some("deform")]);
    assert_eq!(number(&named(iterate, "deform").value), 3.0);

    // On its own, `iterate(deform: 3)` is still one chain over `mesh`.
    let alone = chain("mesh(\"box\").iterate(deform: 3)");
    assert_eq!(names(&alone), ["mesh", "iterate"]);
    assert_eq!(number(&named(calls(&alone)[1], "deform").value), 3.0);
}

#[test]
fn deform_sources_round_trip_through_the_unparser() {
    // The reprint is the canonical spelling: every canonical statement reads
    // back as the same program, and the reprint parses again to the same tree.
    let first = canonical();
    let printed = unparse_dsl(&first);
    assert!(printed.contains(".deform(mode: \"heightMap\""), "{printed}");
    assert!(printed.contains("heightMap: o1"), "{printed}");
    let second = parse_dsl(&printed, "deform.dsl").expect("the reprint parses");
    assert_eq!(unparse_dsl(&second), printed);
}

#[test]
fn a_deform_argument_list_rejects_a_missing_comma() {
    // Named arguments must be comma separated: the parser stops where the next
    // name stands and reports the `)` it wanted at that byte.
    let body = "mesh(\"sphere\").deform(mode: \"twist\" strength: 0.5)";
    let error = parse_dsl(&program(body), "deform.dsl").expect_err(body);
    assert_eq!(error.message, "Expected \")\"", "{error}");
    assert_eq!(error.line, 2);
    assert_column(body, &error, 's');
}

#[test]
fn a_deform_call_takes_named_arguments_only() {
    // `.deform()` is written with names in the reference, so a positional value
    // followed by a named one in the same list is refused.
    let body = "mesh(\"sphere\").deform(\"twist\", strength: 0.5)";
    let error = parse_dsl(&program(body), "deform.dsl").expect_err(body);
    assert_eq!(error.message, "Cannot mix positional and named arguments");
    assert_column(body, &error, 's');
}
