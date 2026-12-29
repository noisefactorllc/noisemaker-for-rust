//! Focused 2.x contract tests for control flow, `let`, and mid-program
//! `search`, pinned to the behaviour the port's parser actually exhibits.

use crate::dsl::{
    DslChainElement, DslControl, DslProgram, DslValue, PartItem, parse_dsl, unparse_dsl,
};

fn parse(source: &str) -> DslProgram {
    parse_dsl(source, "<test>").unwrap_or_else(|error| panic!("{source:?}: {error:?}"))
}

fn error_message(source: &str) -> String {
    parse_dsl(source, "<test>")
        .err()
        .unwrap_or_else(|| panic!("{source:?} parsed, expected an error"))
        .message
}

fn top_level_controls(program: &DslProgram) -> Vec<&DslControl> {
    program
        .chains
        .iter()
        .flat_map(|chain| chain.calls.iter())
        .filter_map(|element| match element {
            DslChainElement::Control(control) => Some(control),
            _ => None,
        })
        .collect()
}

fn block_controls(items: &[PartItem]) -> Vec<&DslControl> {
    items
        .iter()
        .flat_map(|item| match item {
            PartItem::Chain(chain) => chain.calls.iter(),
            _ => [].iter(),
        })
        .filter_map(|element| match element {
            DslChainElement::Control(control) => Some(control),
            _ => None,
        })
        .collect()
}

const BODY: &str = "search synth\nif (1) {\n  noise().write(o0)\n}\nrender(o0)\n";

#[test]
fn if_parses_into_a_single_conditional_branch() {
    let program = parse(BODY);
    let controls = top_level_controls(&program);
    assert_eq!(controls.len(), 1);
    let DslControl::If(branches) = controls[0] else {
        panic!("expected If, got {:?}", controls[0]);
    };
    assert_eq!(branches.len(), 1);
    assert_eq!(format!("{:?}", branches[0].condition), "Some(Number(1.0))");
    assert_eq!(branches[0].body.len(), 1);
}

#[test]
fn elif_and_else_extend_the_same_if_node() {
    let program = parse(
        "search synth\nif (1) {\n  noise().write(o0)\n} elif (0) {\n  noise().write(o1)\n} else {\n  noise().write(o2)\n}\nrender(o0)\n",
    );
    let controls = top_level_controls(&program);
    assert_eq!(controls.len(), 1, "elif/else must not add top-level nodes");
    let DslControl::If(branches) = controls[0] else {
        panic!("expected If, got {:?}", controls[0]);
    };
    assert_eq!(branches.len(), 3);
    assert!(branches[1].condition.is_some());
    assert!(branches[2].condition.is_none(), "else has no condition");
}

#[test]
fn elif_or_else_without_a_preceding_if_is_rejected() {
    // `elif`/`else` only ever extend the `if` parsed just before them, so on
    // their own they leave a token no statement can open.
    for source in [
        "search synth\nelif (1) {\n  noise().write(o0)\n}\nrender(o0)\n",
        "search synth\nelse {\n  noise().write(o0)\n}\nrender(o0)\n",
    ] {
        let error = parse_dsl(source, "<test>").unwrap_err();
        assert!(!error.message.is_empty(), "{source:?}");
        assert_eq!(error.line, 2, "{source:?}");
        assert!(error.column >= 1, "{source:?}");
    }
}

#[test]
fn comments_around_the_condition_and_block_are_accepted() {
    for source in [
        "search synth\nif /*c*/ (1) {\n  noise().write(o0)\n}\nrender(o0)\n",
        "search synth\nif (/*c*/1) {\n  noise().write(o0)\n}\nrender(o0)\n",
        "search synth\nif (1/*c*/) {\n  noise().write(o0)\n}\nrender(o0)\n",
        "search synth\nif (1) /*c*/ {\n  noise().write(o0)\n}\nrender(o0)\n",
        "search synth\nif (1) {\n  noise().write(o0)\n} else /*c*/ {\n  noise().write(o1)\n}\nrender(o0)\n",
        "search synth\nif (1) {\n  noise().write(o0)\n}\n/*c*/ elif (0) {\n  noise().write(o1)\n}\nrender(o0)\n",
    ] {
        let program = parse(source);
        assert_eq!(top_level_controls(&program).len(), 1, "{source:?}");
    }
}

#[test]
fn trailing_comment_does_not_create_an_else_branch() {
    let program = parse(
        "search synth\nif (1) {\n  noise().write(o0)\n} /*trail*/\nsolid(color: #369).write(o1)\nrender(o0)\n",
    );
    let controls = top_level_controls(&program);
    assert_eq!(controls.len(), 1);
    let DslControl::If(branches) = controls[0] else {
        panic!("expected If, got {:?}", controls[0]);
    };
    assert_eq!(branches.len(), 1, "a trailing comment adds no else");
    assert_eq!(program.chains.len(), 2, "the next statement stays separate");
}

#[test]
fn if_without_parenthesis_is_rejected_at_the_stray_token() {
    let error = parse_dsl(
        "search synth\nif 1 {\n  noise().write(o0)\n}\nrender(o0)\n",
        "<test>",
    )
    .unwrap_err();
    assert!(!error.message.is_empty());
    assert_eq!(
        (error.line, error.column),
        (2, 4),
        "blames the `1`, not `if`"
    );
}

#[test]
fn unclosed_block_reports_an_error() {
    assert!(!error_message("search synth\nif (1) {\n  noise().write(o0)\nrender(o0)\n").is_empty());
}

#[test]
fn break_continue_and_bare_return_parse_inside_a_block() {
    for (source, expected) in [
        ("break", "Break"),
        ("continue", "Continue"),
        ("return", "Return(None)"),
    ] {
        let program = parse(&format!(
            "search synth\nif (1) {{\n  noise().write(o0)\n  {source}\n}}\nrender(o0)\n"
        ));
        let controls = top_level_controls(&program);
        let DslControl::If(branches) = controls[0] else {
            panic!("expected If, got {:?}", controls[0]);
        };
        let inner = block_controls(&branches[0].body);
        assert_eq!(format!("{:?}", inner[0]), expected, "{source}");
    }
}

#[test]
fn return_with_a_value_keeps_the_expression() {
    let program =
        parse("search synth\nif (1) {\n  noise().write(o0)\n  return 2 + 3\n}\nrender(o0)\n");
    let controls = top_level_controls(&program);
    let DslControl::If(branches) = controls[0] else {
        panic!("expected If, got {:?}", controls[0]);
    };
    let inner = block_controls(&branches[0].body);
    assert!(
        format!("{:?}", inner[0]).starts_with("Return(Some(Binary"),
        "{:?}",
        inner[0]
    );
    assert!(unparse_dsl(&program).contains("return (2.0 + 3.0)"));
}

#[test]
fn let_parses_into_a_binding() {
    let program = parse("search synth\nlet x = 1\nnoise(seed: x).write(o0)\nrender(o0)\n");
    assert_eq!(program.bindings.len(), 1);
    assert_eq!(program.bindings[0].name, "x");
}

#[test]
fn let_accepts_a_multiline_boolean_right_hand_side() {
    for (source, expected) in [
        ("search synth\nlet flag =\ntrue\nrender(o0)\n", true),
        ("search synth\nlet flag =\nfalse\nrender(o0)\n", false),
    ] {
        let program = parse(source);
        assert_eq!(program.bindings.len(), 1, "{source:?}");
        assert_eq!(program.bindings[0].name, "flag", "{source:?}");
        assert_eq!(
            program.bindings[0].value,
            DslValue::Bool(expected),
            "{source:?}"
        );
    }
}

#[test]
fn let_without_a_right_hand_side_is_rejected_at_the_next_token() {
    // `let flag =\nrender(o0)` has no value, so the error sits on the token
    // that opens the next statement rather than on the `=`.
    let error = parse_dsl("search synth\nlet x =\nrender(o0)\n", "<test>").unwrap_err();
    assert_eq!(error.message, "Expected DSL value");
    assert_eq!((error.line, error.column), (3, 1));
}

#[test]
fn second_search_directive_is_rejected_with_p004() {
    assert_eq!(
        error_message("search synth\nnoise().write(o0)\nsearch filter\nrender(o0)\n"),
        "P004: Only one search directive is allowed per program"
    );
    assert_eq!(
        error_message(
            "search synth\nif (1) {\n  noise().write(o0)\n}\nsearch filter\nrender(o0)\n"
        ),
        "P004: Only one search directive is allowed per program"
    );
}

#[test]
fn search_after_other_statements_is_rejected_with_p004() {
    assert_eq!(
        error_message("noise().write(o0)\nsearch filter\nrender(o0)\n"),
        "P004: search directive must appear before other statements"
    );
}

#[test]
fn nested_if_else_inside_a_block_stays_inside_that_block() {
    let program = parse(
        "search synth\nif (1) {\n  if (0) {\n    noise().write(o0)\n  } else {\n    noise().write(o1)\n  }\n}\nrender(o0)\n",
    );
    let controls = top_level_controls(&program);
    assert_eq!(controls.len(), 1, "the inner if is not top-level");
    let DslControl::If(outer) = controls[0] else {
        panic!("expected If, got {:?}", controls[0]);
    };
    assert_eq!(outer.len(), 1);
    let inner = block_controls(&outer[0].body);
    assert_eq!(inner.len(), 1, "{inner:?}");
    let DslControl::If(branches) = inner[0] else {
        panic!("expected a nested If, got {:?}", inner[0]);
    };
    assert_eq!(branches.len(), 2);
    assert!(
        branches[1].condition.is_none(),
        "the inner else has no condition"
    );
}

#[test]
fn if_elif_else_survives_an_unparse_round_trip() {
    let source = "search synth\nif (1) {\n  noise().write(o0)\n} elif (0) {\n  noise().write(o1)\n} else {\n  noise().write(o2)\n}\nrender(o0)\n";
    let program = parse(source);
    let text = unparse_dsl(&program);
    let controls = top_level_controls(&program);
    let DslControl::If(branches) = controls[0] else {
        panic!("expected If, got {:?}", controls[0]);
    };
    assert_eq!(
        controls.len(),
        1,
        "unparse wrote {text:?} with extra top-level nodes"
    );
    assert_eq!(branches.len(), 3, "unparse wrote {text:?}");
    assert_eq!(unparse_dsl(&parse(&text)), text);
}
