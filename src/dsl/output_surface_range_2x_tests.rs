//! Output-surface range parity for spellings that are not a bare `o<digits>`.
//!
//! `write_read_surface_refs_2x_tests` pins every `o0`-`o7` target and the
//! refusal of a bare out-of-range reference in the read, write and render
//! positions. The two spellings below reach those same positions without ever
//! being a surface reference: an output-shaped member of a dotted path
//! (`foo.o99`) reads as one identifier, and `s99`, `vol99`, `geo99`, `xyz99`,
//! `vel99`, `rgba99` and `mesh99` are plain identifiers at every width. Both
//! are measured through the real lexer, parser and compiler, so a widened
//! `o0`-`o7` guard surfaces here as a changed message or location.

use super::{
    DslChainElement, DslProgram, DslValue, TokenKind, compile_dsl, parse_dsl, tokenize_dsl,
};

const NON_OUTPUT: [&str; 7] = [
    "s99", "vol99", "geo99", "xyz99", "vel99", "rgba99", "mesh99",
];

// The name and location of the first `let` value. The programs below carry a
// one-line header, so the value starts at line 2 column 9.
fn bound_identifier(source: &str) -> (String, usize, usize) {
    let program =
        parse_dsl(source, "<test>").unwrap_or_else(|error| panic!("{source:?}: {}", error.message));
    match &program.bindings[0].value {
        DslValue::Identifier { name, loc } => (name.clone(), loc.line, loc.column),
        other => panic!("{source:?}: expected an identifier, found {other:?}"),
    }
}

fn compile_error(source: &str) -> (String, usize, usize) {
    let error = compile_dsl(source, "<test>").expect_err(source);
    (error.message, error.line, error.column)
}

fn compiled_surface(source: &str) -> String {
    let plan = compile_dsl(source, "<test>")
        .unwrap_or_else(|error| panic!("{source:?}: {}", error.message));
    assert_eq!(plan.diagnostics, Vec::new(), "{source:?}");
    plan.render_surface
}

// The names and locations of the two `write3d` slots, in source order.
fn write3d_arguments(program: &DslProgram) -> Vec<(String, usize, usize)> {
    let call = program
        .chains
        .iter()
        .flat_map(|chain| chain.calls.iter())
        .find_map(|element| match element {
            DslChainElement::Call(call) if call.name == "write3d" => Some(call),
            _ => None,
        })
        .expect("a write3d call");
    call.args
        .iter()
        .map(|argument| match &argument.value {
            DslValue::Identifier { name, loc } => (name.clone(), loc.line, loc.column),
            other => panic!("expected an identifier slot, found {other:?}"),
        })
        .collect()
}

// A member segment shaped like an output is member access, not a surface, so
// the whole path survives as one identifier and the range check never sees it.
#[test]
fn member_output_segments_stay_member_access() {
    for segment in ["o0", "o7", "o8", "o99"] {
        // The joined name is the canonical one: spaces around the dot are
        // dropped, and the segment keeps its digits either way.
        for (written, joined) in [
            (format!("foo.{segment}"), format!("foo.{segment}")),
            (format!("foo.bar.{segment}"), format!("foo.bar.{segment}")),
            (format!("foo . {segment}"), format!("foo.{segment}")),
        ] {
            let source = format!("search synth\nlet x = {written}\nnoise().write(o0)\n");
            assert_eq!(bound_identifier(&source), (joined, 2, 9), "{source:?}");
            assert_eq!(compiled_surface(&source), "o0", "{source:?}");
        }
    }
}

// The same member paths are refused in the surface positions, and each refusal
// is the one a non-surface name gets -- never the range message.
#[test]
fn member_output_segments_are_refused_in_surface_positions() {
    for (source, message, line, column) in [
        (
            "search synth\nnoise().write(foo.o0)\nrender(o0)\n",
            "write(surface) requires a surface reference o0 through o7",
            2,
            9,
        ),
        (
            "search synth\nnoise().write(o0)\nread(foo.o99).write(o1)\nrender(o1)\n",
            "read(surface) requires a surface reference o0 through o7",
            3,
            1,
        ),
        (
            "search synth\nnoise().write(o0)\nrender(foo.o7)\n",
            "Expected surface reference",
            3,
            8,
        ),
    ] {
        assert_eq!(
            compile_error(source),
            (message.to_owned(), line, column),
            "{source:?}"
        );
    }
    // The read slot is checked for each in-range and out-of-range segment, so a
    // member is never refused by the range guard whatever its digits are.
    for segment in ["o0", "o7", "o8", "o99"] {
        let source =
            format!("search synth\nnoise().write(o0)\nread(foo.{segment}).write(o1)\nrender(o1)\n");
        assert_eq!(
            compile_error(&source),
            (
                "read(surface) requires a surface reference o0 through o7".to_owned(),
                3,
                1
            ),
            "{source:?}"
        );
    }
}

// The seven non-output families keep the identifier kind and a multi-digit
// index, so they can be declared and used as names at any width.
#[test]
fn non_output_families_are_identifiers_at_multi_digit_widths() {
    for name in NON_OUTPUT {
        let scanned: Vec<(TokenKind, String)> = tokenize_dsl(name, "<test>")
            .unwrap_or_else(|error| panic!("{name}: {}", error.message))
            .into_iter()
            .filter(|token| token.kind != TokenKind::Eof)
            .map(|token| (token.kind, token.lexeme))
            .collect();
        assert_eq!(
            scanned,
            vec![(TokenKind::Identifier, name.to_owned())],
            "{name}"
        );

        // Declared, it is an ordinary binding and the program compiles.
        let declared = format!("search synth\nlet {name} = 1\nnoise().write(o0)\nrender(o0)\n");
        assert_eq!(compiled_surface(&declared), "o0", "{declared:?}");

        // Unbound, it is resolved as a name at its own location, whereas the
        // surface `o8` in the same slot is refused by the range guard.
        let unbound = format!("search synth\nlet x = {name}\nnoise().write(o0)\n");
        assert_eq!(
            compile_error(&unbound),
            (
                format!("S003: Variable used before assignment: '{name}'"),
                2,
                9,
            ),
            "{unbound:?}"
        );
    }
    for surface in ["o8", "o99"] {
        let source = format!("search synth\nlet x = {surface}\nnoise().write(o0)\n");
        assert_eq!(
            compile_error(&source),
            ("Surface reference must be o0 through o7".to_owned(), 2, 9),
            "{source:?}"
        );
    }
}

// In the write and render positions a non-output family is not a surface, so
// the message is the call-level or grammar-level one, not the range refusal.
#[test]
fn non_output_families_are_refused_in_surface_positions() {
    for name in NON_OUTPUT {
        let write = format!("search synth\nnoise().write({name})\nrender(o0)\n");
        assert_eq!(
            compile_error(&write),
            (
                "write(surface) requires a surface reference o0 through o7".to_owned(),
                2,
                9
            ),
            "{write:?}"
        );
        let render = format!("search synth\nnoise().write(o0)\nrender({name})\n");
        assert_eq!(
            compile_error(&render),
            ("Expected surface reference".to_owned(), 3, 8),
            "{render:?}"
        );
    }
}

// The two `write3d` slots read a volume and a geometry name, so a multi-digit
// family compiles there while `o0`/`o7` stay the only accepted surfaces.
#[test]
fn write3d_slots_take_family_names_and_only_the_output_range() {
    for (volume, geometry) in [
        ("s99", "geo99"),
        ("vol99", "vol0"),
        ("o0", "o7"),
        ("vol0", "geo0"),
    ] {
        let source = format!("search synth\nnoise().write3d({volume}, {geometry})\nrender(o0)\n");
        assert_eq!(compiled_surface(&source), "o0", "{source:?}");
    }
    for (source, column) in [
        ("search synth\nnoise().write3d(o8, geo0)\nrender(o0)\n", 17),
        ("search synth\nnoise().write3d(vol0, o8)\nrender(o0)\n", 23),
    ] {
        assert_eq!(
            compile_error(source),
            (
                "Surface reference must be o0 through o7".to_owned(),
                2,
                column
            ),
            "{source:?}"
        );
    }
    // Each slot keeps the family name and its own column, so swapping volume and
    // geometry, or shifting the second slot, shows up as a changed tuple.
    for volume in NON_OUTPUT {
        for geometry in NON_OUTPUT {
            let source =
                format!("search synth\nnoise().write3d({volume}, {geometry})\nrender(o0)\n");
            let program = parse_dsl(&source, "<test>").expect("source parses");
            let arguments = write3d_arguments(&program);
            assert_eq!(
                arguments,
                vec![
                    (String::from(volume), 2, 17),
                    (String::from(geometry), 2, 19 + volume.len()),
                ],
                "{source:?}"
            );
            assert_eq!(compiled_surface(&source), "o0", "{source:?}");
        }
    }
}

// The accepted boundaries keep their own source location, so a shifted ref
// shows up as a wrong line and column even though the name is right.
#[test]
fn accepted_boundaries_keep_their_source_location() {
    for surface in ["o0", "o7"] {
        let source = format!("search synth\nlet x = {surface}\nnoise().write(o0)\n");
        let program = parse_dsl(&source, "<test>").expect("source parses");
        match &program.bindings[0].value {
            DslValue::Surface(reference) => assert_eq!(
                (&reference.name, reference.loc.line, reference.loc.column),
                (&surface.to_owned(), 2, 9),
                "{source:?}"
            ),
            other => panic!("{source:?}: expected a surface, found {other:?}"),
        }
    }
}

// The read slot is checked for every family too: `read(o8)` is the range
// refusal, `read(s99)` the call-level one, and neither message ever names a
// family as a surface.
#[test]
fn non_output_families_are_refused_in_the_read_position() {
    for name in NON_OUTPUT {
        let source =
            format!("search synth\nnoise().write(o0)\nread({name}).write(o1)\nrender(o1)\n");
        assert_eq!(
            compile_error(&source),
            (
                "read(surface) requires a surface reference o0 through o7".to_owned(),
                3,
                1
            ),
            "{source:?}"
        );
    }
    for surface in ["o8", "o99"] {
        let source = format!("search synth\nnoise().write(o0)\nread({surface}).write(o1)\n");
        assert_eq!(
            compile_error(&source),
            ("Surface reference must be o0 through o7".to_owned(), 3, 6),
            "{source:?}"
        );
    }
}
