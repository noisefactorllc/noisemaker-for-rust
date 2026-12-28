//! W26 `fog()` and `camera()` are ordinary catalog calls in this DSL: their
//! modes, distances and projection arrive as `String` values and their bounds
//! as numbers, and a `scene(...)` wrapper is a call whose arguments are other
//! calls. These tests pin that the canonical spellings parse with those exact
//! values, that the argument shape survives a reprint, and that the lexer's
//! token list is unaffected by the mode words.
use crate::dsl::{
    DslArgument, DslCall, DslChainElement, DslProgram, DslValue, TokenKind, parse_dsl,
    tokenize_dsl, unparse_dsl,
};

fn program(body: &str) -> String {
    format!("search render, synth3d\nseed 3\n{body}\nrender(o0)\n")
}

fn ast(body: &str) -> DslProgram {
    parse_dsl(&program(body), "scene.dsl").expect(body)
}

fn first_call(body: &str) -> DslCall {
    let ast = ast(body);
    match ast.chains.first().and_then(|chain| chain.calls.first()) {
        Some(DslChainElement::Call(call)) => call.clone(),
        other => panic!("expected a top-level call, got {other:?}"),
    }
}

fn args(call: &DslCall) -> Vec<(&str, &DslValue)> {
    call.args
        .iter()
        .map(|argument: &DslArgument| {
            (
                argument.name.as_deref().expect("named argument"),
                &argument.value,
            )
        })
        .collect()
}

fn string(value: &DslValue) -> &str {
    match value {
        DslValue::String(text) => text,
        other => panic!("expected a string value, got {other:?}"),
    }
}

fn number(value: &DslValue) -> f64 {
    match value {
        DslValue::Number(value) => *value,
        other => panic!("expected a number value, got {other:?}"),
    }
}

/// A negative literal keeps the grammar's unary node; the compiler folds it,
/// so the parser is right to hand `-1.5` back as `-` over `1.5`.
fn signed_number(value: &DslValue) -> f64 {
    match value {
        DslValue::Number(value) => *value,
        DslValue::Unary {
            operator, argument, ..
        } => {
            let magnitude = number(argument);
            match operator.as_str() {
                "-" => -magnitude,
                "+" => magnitude,
                other => panic!("unexpected unary operator {other:?}"),
            }
        }
        other => panic!("expected a number value, got {other:?}"),
    }
}

/// A call in a value position parses as a one-element chain (upstream
/// `Expr ::= Chain`), so a `scene(...)` member is a chain holding one call.
fn single_call(value: &DslValue) -> &DslCall {
    match value {
        DslValue::Call(call) => call,
        DslValue::Chain(chain) if chain.calls.len() == 1 => match &chain.calls[0] {
            DslChainElement::Call(call) => call,
            other => panic!("expected a single call element, got {other:?}"),
        },
        other => panic!("expected a call or one-call chain, got {other:?}"),
    }
}

const CANONICAL_FOG: &str =
    "fog(mode: \"linear\", distance: \"radial\", near: 2, far: 12, density: 0.15).write(o0)";

#[test]
fn fog_modes_2x_every_mode_and_distance_parses_with_its_literal_values() {
    for mode in ["linear", "exp", "exp2"] {
        for distance in ["radial", "plane", "planeAbs"] {
            let body = format!(
                "fog(mode: \"{mode}\", distance: \"{distance}\", near: 2, far: 12, density: 0.15).write(o0)"
            );
            let call = first_call(&body);
            assert_eq!(call.name, "fog", "{body}");
            assert_eq!(
                args(&call),
                vec![
                    ("mode", &DslValue::String(mode.to_string())),
                    ("distance", &DslValue::String(distance.to_string())),
                    ("near", &DslValue::Number(2.0)),
                    ("far", &DslValue::Number(12.0)),
                    ("density", &DslValue::Number(0.15)),
                ],
                "{body}"
            );
            assert_eq!(call.args.len(), 5, "{body}: exactly five parameters");
        }
    }
}

#[test]
fn fog_modes_2x_mode_and_distance_read_back_as_written() {
    let call = first_call(CANONICAL_FOG);
    let values = args(&call);
    for (index, expected) in [(0, "linear"), (1, "radial")] {
        assert_eq!(string(values[index].1), expected, "{}", values[index].0);
    }
    // The quoted spelling keeps its case: `planeAbs` is not folded.
    let case = first_call("fog(mode: \"exp2\", distance: \"planeAbs\")");
    assert_eq!(
        string(args(&case)[1].1),
        "planeAbs",
        "planeAbs keeps its capital A"
    );
}

#[test]
fn fog_modes_2x_negative_and_fractional_bounds_keep_their_values() {
    let call =
        first_call("fog(mode: \"exp2\", distance: \"plane\", near: -1.5, far: 12.5, density: 0)");
    let values = args(&call);
    assert_eq!(signed_number(values[2].1), -1.5, "near keeps its sign");
    assert_eq!(number(values[3].1), 12.5, "far keeps its fraction");
    assert_eq!(number(values[4].1), 0.0, "density accepts zero");
}

#[test]
fn camera_projection_2x_orthographic_height_is_a_number() {
    let call = first_call("camera(projection: \"orthographic\", height: 4).write(o0)");
    assert_eq!(call.name, "camera", "call name");
    assert_eq!(
        args(&call),
        vec![
            ("projection", &DslValue::String("orthographic".to_string())),
            ("height", &DslValue::Number(4.0)),
        ],
        "orthographic camera"
    );
}

#[test]
fn scene_wrapper_2x_camera_and_fog_nest_as_call_arguments() {
    let call = first_call(
        "scene(camera: camera(projection: \"orthographic\", height: 4), \
         fog: fog(mode: \"linear\", distance: \"radial\", near: 2, far: 12, density: 0.15)).write(o0)",
    );
    assert_eq!(call.name, "scene", "wrapper name");
    let values = args(&call);
    assert_eq!(values.len(), 2, "two scene members");
    let camera = single_call(values[0].1);
    let fog = single_call(values[1].1);
    assert_eq!((camera.name.as_str(), fog.name.as_str()), ("camera", "fog"));
    assert_eq!(
        camera
            .args
            .iter()
            .map(|argument| argument.name.as_deref())
            .collect::<Vec<_>>(),
        vec![Some("projection"), Some("height")],
        "camera argument names"
    );
    assert_eq!(
        fog.args
            .iter()
            .map(|argument| argument.name.as_deref())
            .collect::<Vec<_>>(),
        vec![
            Some("mode"),
            Some("distance"),
            Some("near"),
            Some("far"),
            Some("density")
        ],
        "fog argument names"
    );
}

#[test]
fn scene_wrapper_2x_positional_camera_and_fog_members_parse() {
    let call = first_call(
        "scene(camera(projection: \"orthographic\", height: 4), \
         fog(mode: \"exp\", distance: \"planeAbs\"))",
    );
    assert_eq!(call.name, "scene", "wrapper name");
    assert_eq!(call.args.len(), 2, "two scene members");
    assert!(
        call.args.iter().all(|argument| argument.name.is_none()),
        "positional members stay unnamed"
    );
    for argument in &call.args {
        let member = single_call(&argument.value);
        assert!(
            member.args.iter().all(|argument| argument.name.is_some()),
            "{} keeps named parameters",
            member.name
        );
    }
}

#[test]
fn fog_camera_2x_reprint_is_stable_and_keeps_modes_as_strings() {
    for (body, expected) in [
        (CANONICAL_FOG, "mode: \"linear\""),
        (
            "fog(mode: \"exp\", distance: \"plane\", near: 2, far: 12, density: 0.15).write(o0)",
            "distance: \"plane\"",
        ),
        (
            "fog(mode: \"exp2\", distance: \"planeAbs\", near: 2, far: 12, density: 0.15).write(o0)",
            "distance: \"planeAbs\"",
        ),
        (
            "camera(projection: \"orthographic\", height: 4).write(o0)",
            "projection: \"orthographic\"",
        ),
        (
            "scene(camera(projection: \"orthographic\", height: 4), \
             fog(mode: \"linear\", distance: \"radial\")).write(o0)",
            "mode: \"linear\"",
        ),
    ] {
        let text = unparse_dsl(&ast(body));
        assert!(text.contains(expected), "{body} reprints as:\n{text}");
        let reparsed = parse_dsl(&text, "scene.dsl").expect(body);
        assert_eq!(unparse_dsl(&reparsed), text, "{body} is stable");
    }
}

#[test]
fn fog_camera_2x_mode_words_are_single_string_tokens() {
    // The mode words are quoted strings, so no lexeme is split and the
    // argument list is the flat sequence the parser reads.
    let tokens = tokenize_dsl(
        "fog(mode: \"exp2\", distance: \"planeAbs\", near: 2, far: 12, density: 0.15)",
        "tok.dsl",
    )
    .expect("canonical fog tokenizes");
    assert_eq!(
        tokens
            .iter()
            .map(|token| token.lexeme.as_str())
            .collect::<Vec<_>>(),
        vec![
            "fog",
            "(",
            "mode",
            ":",
            "\"exp2\"",
            ",",
            "distance",
            ":",
            "\"planeAbs\"",
            ",",
            "near",
            ":",
            "2",
            ",",
            "far",
            ":",
            "12",
            ",",
            "density",
            ":",
            "0.15",
            ")",
            ""
        ],
        "token lexemes"
    );
    assert_eq!(
        tokens
            .iter()
            .filter(|token| token.kind == TokenKind::String)
            .map(|token| token.string_value.as_deref().unwrap_or(""))
            .collect::<Vec<_>>(),
        vec!["exp2", "planeAbs"],
        "mode words decode as strings"
    );
}
