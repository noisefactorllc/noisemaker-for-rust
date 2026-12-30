//! Phase 2 scene transparency (`material(... .blend(mode:, opacity:))`) and the
//! non-solid draws of 2.x (`billboard`, `sprite`, `line`, `ribbon`, and
//! `.wireframe(width:)`) in the 2.x grammar.
//!
//! The reference walks these as an *oracle* against the JS pipeline. They reach
//! the parser as ordinary chains, so nothing here is a special case in
//! `parse.rs`: `mesh("sphere").material(solid(color: [1, 0.5, 0.2]).blend(mode:
//! "alpha", opacity: 0.5))` is a call whose one positional argument is another
//! chain, and each non-solid effect is a call with named arguments. These tests
//! pin that the generic chain parser keeps them whole rather than adding syntax:
//! argument names and order, the `[r, g, b]` colour array, a `points` list that
//! is an array of three-component arrays, and the `.blend()`/`.wireframe()`
//! links that follow another call in the same chain.
//!
//! Sources are the reference text unchanged (no reformatting), so a lexer or
//! parser change shows up here rather than only in the renderer.

use super::parse::{DslCall, DslChain, DslChainElement, DslValue};
use super::{DslError, parse_dsl, unparse_dsl};

// The six reference statements, one per line, between the two directives.
const CANONICAL: &str = concat!(
    "search synth\n",
    "mesh(\"sphere\").material(solid(color: [1, 0.5, 0.2]).blend(mode: \"alpha\", opacity: 0.5))\n",
    "billboard(width: 0.5, height: 0.5)\n",
    "sprite(size: 0.3)\n",
    "line(points: [[0,0,0],[1,1,0]], width: 2)\n",
    "ribbon(points: [[0,0,0],[1,0,0],[2,1,0]], width: 0.2)\n",
    "mesh(\"box\").wireframe(width: 1.5)\n",
    "render(o0)\n",
);

fn program(body: &str) -> String {
    format!("search synth\n{body}\nrender(o0)\n")
}

fn parse_body(body: &str) -> DslChain {
    parse_dsl(&program(body), "scene_solid.dsl")
        .unwrap_or_else(|error| panic!("{body}: {error}"))
        .chains
        .into_iter()
        .next()
        .expect("one chain")
}

fn chain_calls(chain: &DslChain) -> Vec<&DslCall> {
    chain
        .calls
        .iter()
        .map(|element| match element {
            DslChainElement::Call(call) => call,
            other => panic!("expected a call, got {other:?}"),
        })
        .collect()
}

fn names(chain: &DslChain) -> Vec<String> {
    chain_calls(chain)
        .iter()
        .map(|call| call.name.clone())
        .collect()
}

fn arg_names(call: &DslCall) -> Vec<&str> {
    call.args
        .iter()
        .map(|argument| argument.name.as_deref().expect("a named argument"))
        .collect()
}

// A named argument's value, so an argument's position is not what is asserted.
fn arg<'a>(call: &'a DslCall, name: &str) -> &'a DslValue {
    &call
        .args
        .iter()
        .find(|argument| argument.name.as_deref() == Some(name))
        .unwrap_or_else(|| panic!("{} has no `{name}:` argument: {call:?}", call.name))
        .value
}

fn number(value: &DslValue) -> f64 {
    match value {
        DslValue::Number(number) => *number,
        // A signed literal stays a unary node: the parser keeps the sign as
        // syntax and the value grammar, not the lexer, folds it.
        DslValue::Unary {
            operator, argument, ..
        } if operator == "-" => -number(argument),
        other => panic!("expected a number, got {other:?}"),
    }
}

// An array as its flat list of numbers, which is what a colour or a point is.
fn numbers(value: &DslValue) -> Vec<f64> {
    match value {
        DslValue::Array { values, .. } => values.iter().map(number).collect(),
        other => panic!("expected an array, got {other:?}"),
    }
}

// The reported column must hold the byte the diagnostic names, so a location
// cannot drift while the numbers appear unchanged.
fn assert_column(body: &str, error: &DslError, target: char) {
    let line = program(body).lines().nth(1).expect("body line").to_string();
    assert_eq!(line.chars().nth(error.column - 1), Some(target), "{error}");
}

#[test]
fn transparency_keeps_solid_then_blend_inside_material() {
    let chain = parse_body(
        "mesh(\"sphere\").material(solid(color: [1, 0.5, 0.2]).blend(mode: \"alpha\", opacity: 0.5))",
    );
    let calls = chain_calls(&chain);
    assert_eq!(names(&chain), ["mesh", "material"]);
    assert_eq!(calls[0].args.len(), 1);
    assert_eq!(calls[0].args[0].name, None);
    assert_eq!(
        calls[0].args[0].value,
        DslValue::String("sphere".to_string()),
        "the mesh name is a positional string"
    );

    // `material(...)` holds one positional chain argument, not a bare call: the
    // solid draw is followed by .blend() in the same inner chain.
    let material = calls[1];
    assert_eq!(
        material.arg_mode.as_deref(),
        Some("positional"),
        "material() holds its chain as a positional argument"
    );
    assert_eq!(material.args.len(), 1);
    assert_eq!(material.args[0].name, None);
    let DslValue::Chain(inner) = &material.args[0].value else {
        panic!("expected the inner chain, got {:?}", material.args[0].value);
    };
    assert_eq!(names(inner), ["solid", "blend"]);
    let inner = chain_calls(inner);

    assert_eq!(arg_names(inner[0]), ["color"]);
    assert_eq!(numbers(arg(inner[0], "color")), vec![1.0, 0.5, 0.2]);
    assert_eq!(
        arg(inner[1], "mode"),
        &DslValue::String("alpha".to_string())
    );
    assert_eq!(number(arg(inner[1], "opacity")), 0.5);
    assert_eq!(inner[1].arg_mode.as_deref(), Some("named"));
}

#[test]
fn blend_takes_mode_and_opacity_as_named_arguments() {
    let chain = parse_body("blend(mode: \"add\", opacity: 0.5)");
    let calls = chain_calls(&chain);
    assert_eq!(names(&chain), ["blend"]);
    assert_eq!(calls[0].arg_mode.as_deref(), Some("named"));
    assert_eq!(arg_names(calls[0]), ["mode", "opacity"]);
    assert_eq!(arg(calls[0], "mode"), &DslValue::String("add".to_string()));
    assert_eq!(number(arg(calls[0], "opacity")), 0.5);

    // A mode is a value, not an enum keyword the parser resolves: an unquoted
    // identifier and a partial list (only one of the two arguments) both parse,
    // and the compiler, not the parser, is what knows the modes.
    let bare = parse_body("blend(mode: alpha)");
    let calls = chain_calls(&bare);
    match arg(calls[0], "mode") {
        DslValue::Identifier { name, .. } => assert_eq!(name, "alpha"),
        other => panic!("a bare mode word is an identifier, got {other:?}"),
    }
    assert_eq!(calls[0].args.len(), 1);

    let opacity_only = parse_body("blend(opacity: 0.25)");
    let calls = chain_calls(&opacity_only);
    assert_eq!(arg_names(calls[0]), ["opacity"]);
}

#[test]
fn billboard_and_sprite_take_named_scalars() {
    let billboard = parse_body("billboard(width: 0.5, height: 0.5)");
    let calls = chain_calls(&billboard);
    assert_eq!(names(&billboard), ["billboard"]);
    assert_eq!(calls[0].arg_mode.as_deref(), Some("named"));
    assert_eq!(arg_names(calls[0]), ["width", "height"]);
    assert_eq!(number(arg(calls[0], "width")), 0.5);
    assert_eq!(number(arg(calls[0], "height")), 0.5);

    let sprite = parse_body("sprite(size: 0.3)");
    let calls = chain_calls(&sprite);
    assert_eq!(names(&sprite), ["sprite"]);
    assert_eq!(arg_names(calls[0]), ["size"]);
    assert_eq!(number(arg(calls[0], "size")), 0.3);

    // Both are usable with no arguments at all, which is the default-size form.
    for body in ["billboard()", "sprite()"] {
        let chain = parse_body(body);
        let calls = chain_calls(&chain);
        assert_eq!(calls.len(), 1, "{body}");
        assert_eq!(calls[0].args.len(), 0, "{body}");
        assert_eq!(calls[0].arg_mode, None, "{body}");
    }
}

#[test]
fn line_and_ribbon_points_are_arrays_of_three_component_arrays() {
    let line = parse_body("line(points: [[0,0,0],[1,1,0]], width: 2)");
    let calls = chain_calls(&line);
    assert_eq!(names(&line), ["line"]);
    let DslValue::Array { values, .. } = arg(calls[0], "points") else {
        panic!("points must be an array: {:?}", calls[0].args);
    };
    assert_eq!(values.len(), 2);
    assert_eq!(numbers(&values[0]), vec![0.0, 0.0, 0.0]);
    assert_eq!(numbers(&values[1]), vec![1.0, 1.0, 0.0]);
    assert_eq!(number(arg(calls[0], "width")), 2.0);

    let ribbon = parse_body("ribbon(points: [[0,0,0],[1,0,0],[2,1,0]], width: 0.2)");
    let calls = chain_calls(&ribbon);
    assert_eq!(names(&ribbon), ["ribbon"]);
    let DslValue::Array { values, .. } = arg(calls[0], "points") else {
        panic!("points must be an array: {:?}", calls[0].args);
    };
    assert_eq!(values.len(), 3, "ribbon keeps all three points");
    assert_eq!(numbers(&values[2]), vec![2.0, 1.0, 0.0]);
    assert_eq!(number(arg(calls[0], "width")), 0.2);
}

#[test]
fn a_point_list_keeps_negative_components_and_a_trailing_comma() {
    // 2.x allows the trailing comma in a literal, so `[[-1, 0, -2],]` is still
    // one point, and a negative component keeps its sign into the array.
    let chain = parse_body("ribbon(points: [[-1, 0, -2],], width: 0.2,)");
    let calls = chain_calls(&chain);
    assert_eq!(arg_names(calls[0]), ["points", "width"]);
    let DslValue::Array { values, .. } = arg(calls[0], "points") else {
        panic!("points must be an array");
    };
    assert_eq!(values.len(), 1);
    assert_eq!(numbers(&values[0]), vec![-1.0, 0.0, -2.0]);
    assert_eq!(number(arg(calls[0], "width")), 0.2);
}

#[test]
fn wireframe_extends_a_mesh_chain_in_either_position() {
    let chained = parse_body("mesh(\"box\").wireframe(width: 1.5)");
    let calls = chain_calls(&chained);
    assert_eq!(names(&chained), ["mesh", "wireframe"]);
    assert_eq!(calls[0].args[0].value, DslValue::String("box".to_string()));
    assert_eq!(arg_names(calls[1]), ["width"]);
    assert_eq!(number(arg(calls[1], "width")), 1.5);

    // The default-thickness form, and a three-link chain: wireframe() closes a
    // chain that started at a mesh whose geometry came from material().
    let bare = parse_body("mesh(\"box\").wireframe()");
    assert_eq!(names(&bare), ["mesh", "wireframe"]);
    assert_eq!(chain_calls(&bare)[1].args.len(), 0);
    let three = parse_body(
        "mesh(\"sphere\").material(solid(color: [1, 0.5, 0.2]).blend(mode: \"alpha\", opacity: 0.5)).wireframe(width: 2)",
    );
    assert_eq!(names(&three), ["mesh", "material", "wireframe"]);
    assert_eq!(number(arg(chain_calls(&three)[2], "width")), 2.0);
}

#[test]
fn a_non_solid_chain_may_continue_on_the_next_line() {
    // Reformatting the reference statement across lines must not split the
    // chain: the leading `.` continues it, and the indent is not syntax.
    let chain = parse_body(
        "mesh(\"sphere\")\n  .material(solid(color: [1, 0.5, 0.2]).blend(mode: \"alpha\", opacity: 0.5))\n  .wireframe(width: 2)",
    );
    assert_eq!(names(&chain), ["mesh", "material", "wireframe"]);
}

#[test]
fn the_canonical_program_round_trips_through_unparse() {
    let parsed = parse_dsl(CANONICAL, "scene_solid.dsl").expect("the reference program parses");
    assert_eq!(parsed.chains.len(), 6, "one chain per statement");

    let text = unparse_dsl(&parsed);
    let again = parse_dsl(&text, "scene_solid.dsl").expect("the reprinted program parses");
    assert_eq!(
        unparse_dsl(&again),
        text,
        "unparsing is stable after one round trip: {text}"
    );
    // Numbers print with their fraction, so the names, the blend mode and the
    // point structure are what make the reprinted text comparable.
    for fragment in [
        ".material(solid(color: [1.0, 0.5, 0.2]).blend(mode: \"alpha\", opacity: 0.5))",
        "billboard(width: 0.5, height: 0.5)",
        "sprite(size: 0.3)",
        "line(points: [[0.0, 0.0, 0.0], [1.0, 1.0, 0.0]], width: 2.0)",
        "ribbon(points: [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 1.0, 0.0]], width: 0.2)",
        "mesh(\"box\").wireframe(width: 1.5)",
    ] {
        assert!(text.contains(fragment), "missing {fragment:?} in {text}");
    }
}

#[test]
fn a_non_solid_argument_list_rejects_a_missing_comma() {
    // Named arguments must be comma separated: the parser stops where the next
    // name stands and reports the `)` it wanted at that byte, which is the name
    // (`h`, `o`, `w` below), not the value before it.
    for (body, target) in [
        ("billboard(width: 0.5 height: 0.5)", 'h'),
        ("mesh(\"box\").wireframe(width: 1.5 opacity: 0.5)", 'o'),
        ("line(points: [[0,0,0],[1,1,0]] width: 2)", 'w'),
    ] {
        let error = parse_dsl(&program(body), "scene_solid.dsl").expect_err(body);
        assert_eq!(error.line, 2, "{body}: {error}");
        assert_eq!(error.message, "Expected \")\"", "{body}: {error}");
        assert_column(body, &error, target);
    }
}

#[test]
fn point_lists_reject_a_slot_with_no_value() {
    // A glyph where a value belongs is a missing value, not an empty point.
    for (body, target) in [
        ("line(points: [[0,0,0],,], width: 2)", ','),
        ("ribbon(points: [,], width: 0.2)", ','),
        ("line(points: [,0,0], width: 2)", ','),
    ] {
        let error = parse_dsl(&program(body), "scene_solid.dsl").expect_err(body);
        assert_eq!(error.message, "Expected DSL value", "{body}: {error}");
        assert_eq!(error.line, 2, "{body}: {error}");
        assert_column(body, &error, target);
    }
}

#[test]
fn non_solid_calls_take_named_arguments_only() {
    // A positional value followed by a named one in the same list is refused;
    // these effects are written with names in the reference.
    let body = "line([[0,0,0],[1,1,0]], width: 2)";
    let error = parse_dsl(&program(body), "scene_solid.dsl").expect_err(body);
    assert_eq!(error.message, "Cannot mix positional and named arguments");
    assert_column(body, &error, 'w');
}

#[test]
fn an_unterminated_non_solid_call_names_the_parenthesis_it_wanted() {
    // End of input is outside the argument list, so the missing `)` is reported
    // at the end rather than at the last argument's column.
    let error = parse_dsl("search synth\nbillboard(width: 0.5\n", "scene_solid.dsl")
        .expect_err("unterminated call");
    assert_eq!(error.message, "Expected \")\"", "{error}");
    assert_eq!((error.line, error.column), (3, 1), "{error}");

    let error = parse_dsl(
        "search synth\nline(points: [[0,0,0],[1,1,0]\n",
        "scene_solid.dsl",
    )
    .expect_err("unterminated point list");
    assert_eq!(error.message, "Expected \"]\"", "{error}");
    assert_eq!((error.line, error.column), (3, 1), "{error}");
}
