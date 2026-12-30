//! The two `scatter` spellings in the 2.x grammar: the 2D `filter/scatter`
//! chain member `.scatter(...)` and the scene node
//! `scatter(layout: ..., count: ..., mesh(...)...)`.
//!
//! Both sit in different grammar positions: a chain member in the first case, a
//! named option list with one trailing positional child in the second. The
//! canonical 2.x oracle `5464496c4640 scatter-filter.dsl` writes both in one
//! program, so these tests pin that the pair coexists. The trailing child is not
//! a general relaxation: it belongs to `scatter` only as the value its enclosing
//! `scene(...)` member list starts with, plus the existing `echo`/`iterate`
//! subject rule, so unrelated named/positional mixes still fail.

use crate::dsl::{DslChainElement, DslValue, parse_dsl, unparse_dsl};

fn program(body: &str) -> String {
    format!("search render, synth3d, filter\nseed 3\n{body}\nrender(o0)\n")
}

fn parse(body: &str) -> crate::dsl::DslProgram {
    parse_dsl(&program(body), "scatter-filter.dsl").expect(body)
}

fn chain_names(chain: &crate::dsl::DslChain) -> Vec<String> {
    chain
        .calls
        .iter()
        .filter_map(|element| match element {
            DslChainElement::Call(call) => Some(call.name.clone()),
            _ => None,
        })
        .collect()
}

fn member(body: &str) -> crate::dsl::DslCall {
    let ast = parse(body);
    let DslChainElement::Call(scene) = &ast.chains[0].calls[0] else {
        panic!("scene is the first element: {body}");
    };
    let DslValue::Chain(inner) = &scene.args[0].value else {
        panic!("{body}: scene member is a chain");
    };
    let DslChainElement::Call(node) = &inner.calls[0] else {
        panic!("{body}: member chain element is a call");
    };
    node.clone()
}

fn names(call: &crate::dsl::DslCall) -> Vec<Option<String>> {
    call.args.iter().map(|a| a.name.clone()).collect()
}

const ORACLE: &str = "gradient().scatter(radius: 2).write(o1)\n\
     scene(scatter(layout: \"cloud\", count: 3, mesh(\"box\").material(surface(o1)))).write(o0)";

#[test]
fn scatter_2x_filter_member_and_scene_node_parse_in_one_program() {
    let ast = parse(ORACLE);
    assert_eq!(ast.chains.len(), 2, "two statements");
    assert_eq!(
        chain_names(&ast.chains[0]),
        ["gradient", "scatter", "write"]
    );
    assert_eq!(chain_names(&ast.chains[1]), ["scene", "write"]);
    let text = unparse_dsl(&ast);
    assert!(
        text.contains("gradient().scatter(radius: 2.0).write(o1)"),
        "{text}"
    );
    assert!(
        text.contains(
            "scene(scatter(layout: \"cloud\", count: 3.0, "
                .to_string()
                .as_str()
        ),
        "{text}"
    );
}

#[test]
fn scatter_2x_filter_member_keeps_its_named_and_positional_radius() {
    for body in [
        "gradient().scatter(radius: 2).write(o1)",
        "gradient().scatter(2).write(o1)",
    ] {
        let ast = parse(body);
        let DslChainElement::Call(scatter) = &ast.chains[0].calls[1] else {
            panic!("second element is the scatter call: {body}");
        };
        assert_eq!(scatter.name, "scatter", "{body}");
        assert_eq!(scatter.args.len(), 1, "{body}: one radius argument");
        assert_eq!(scatter.args[0].value, DslValue::Number(2.0), "{body}");
    }
}

#[test]
fn scatter_2x_scene_node_takes_named_options_then_one_child_chain() {
    let node = member(
        "scene(scatter(layout: \"cloud\", count: 3, mesh(\"box\").material(surface(o0)))).write(o0)",
    );
    assert_eq!(node.name, "scatter");
    assert_eq!(
        names(&node),
        [Some("layout".into()), Some("count".into()), None],
        "named options, then the child chain"
    );
    assert_eq!(node.arg_mode.as_deref(), Some("mixed"));
    let DslValue::Chain(child) = &node.args[2].value else {
        panic!("third argument is the mesh chain");
    };
    assert_eq!(chain_names(child), ["mesh", "material"]);
}

#[test]
fn scatter_2x_scene_node_keeps_option_order() {
    for body in [
        "scene(scatter(layout: \"cloud\", count: 3, mesh(\"box\"))).write(o0)",
        "scene(scatter(count: 3, layout: \"cloud\", mesh(\"box\"))).write(o0)",
    ] {
        let node = member(body);
        assert_eq!(node.args.len(), 3, "{body}");
        assert!(node.args[0].name.is_some(), "{body}");
        assert!(
            matches!(node.args[2].value, DslValue::Chain(_)),
            "{body}: child chain is the trailing positional argument"
        );
    }
}

#[test]
fn scatter_2x_unrelated_mixes_still_fail() {
    for body in [
        // A non-scene callee keeps the plain rule even with a call-valued second
        // argument, which is the shape the node relaxation must not leak to.
        "noise(scaleX: 2, mesh(\"box\")).write(o0)",
        "noise(scaleX: 2, grain(amount: 1)).write(o0)",
        // The scatter node form needs `scene(...)`: a bare call is the mixed
        // list it was, since the same name is the 2D filter member elsewhere.
        "scatter(layout: \"cloud\", count: 3, mesh(\"box\")).write(o0)",
        // A child chain before the named options stays refused.
        "scene(scatter(mesh(\"box\"), layout: \"cloud\")).write(o0)",
        // Only one trailing child: a second positional call is a mix.
        "scene(scatter(layout: \"cloud\", count: 3, mesh(\"box\"), mesh(\"sphere\"))).write(o0)",
        // A scalar in the trailing slot is not a child call.
        "scene(scatter(layout: \"cloud\", count: 3, 4)).write(o0)",
    ] {
        let error = parse_dsl(&program(body), "scatter-filter.dsl")
            .expect_err(&format!("{body} must be refused"));
        assert_eq!(
            error.message, "Cannot mix positional and named arguments",
            "{body}"
        );
    }
}

#[test]
fn scatter_2x_node_mark_does_not_leak_to_a_deeper_call() {
    // The mark is the token index the member value starts at, so a call nested
    // inside that value keeps the plain rule.
    for body in [
        "scene(depth(foo(bar: 1, mesh(\"box\")))).write(o0)",
        "scene(group(foo(bar: 1, mesh(\"box\")))).write(o0)",
    ] {
        let error = parse_dsl(&program(body), "scatter-filter.dsl")
            .expect_err(&format!("{body} must be refused"));
        assert_eq!(
            error.message, "Cannot mix positional and named arguments",
            "{body}"
        );
    }
    // Control: the same node call at the marked position parses.
    assert_eq!(
        names(&member(
            "scene(scatter(layout: \"cloud\", count: 3, mesh(\"box\"))).write(o0)"
        )),
        [Some("layout".into()), Some("count".into()), None]
    );
}

#[test]
fn scatter_2x_iterate_scatter_repeat_parses_beside_scene_node() {
    for body in [
        "iterate(scatter: 3, mesh(\"box\")).write(o0)",
        "scene(iterate(scatter: 3, mesh(\"box\"))).write(o0)",
    ] {
        let ast = parse(body);
        let call = match &ast.chains[0].calls[0] {
            DslChainElement::Call(call) if call.name == "iterate" => call.clone(),
            DslChainElement::Call(scene) => {
                let DslValue::Chain(inner) = &scene.args[0].value else {
                    panic!("{body}: scene member is a chain");
                };
                let DslChainElement::Call(call) = &inner.calls[0] else {
                    panic!("{body}: member is a call");
                };
                call.clone()
            }
            other => panic!("{body}: unexpected start {other:?}"),
        };
        assert_eq!(call.name, "iterate", "{body}");
        assert_eq!(names(&call), [Some("scatter".into()), None], "{body}");
        assert!(
            matches!(call.args[1].value, DslValue::Chain(_)),
            "{body}: the trailing subject is a child chain"
        );
    }
}
