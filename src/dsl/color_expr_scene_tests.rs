//! Canonical W26 color expressions (`hsl(...)`, `colorMix(...)`) in a `scene`
//! call in the 2.x DSL: the lexer keeps every number, bracket and string whole,
//! the parser keeps `hsl`'s arguments named and `colorMix`'s positional, and
//! the reprint reads back as the same program.
use crate::dsl::{
    DslArgument, DslCall, DslChainElement, DslProgram, DslValue, TokenKind, parse_dsl,
    tokenize_dsl, unparse_dsl,
};

const HSL: &str = "hsl(h: 0.5, s: 0.8, l: 0.55)";
const MIX: &str = "colorMix([1, 0, 0], [0, 0, 1], 0.5, \"hsl\")";

fn program(body: &str) -> String {
    format!("search render, synth3d\nseed 3\n{body}\nrender(o0)\n")
}

fn ast(body: &str) -> DslProgram {
    parse_dsl(&program(body), "scene.dsl").expect(body)
}

// The arguments of the first call of the first chain.
fn args(body: &str) -> Vec<DslArgument> {
    match &ast(body).chains[0].calls[0] {
        DslChainElement::Call(call) => call.args.clone(),
        other => panic!("first element is not a call: {other:?}"),
    }
}

fn single_call(value: &DslValue) -> &DslCall {
    match value {
        DslValue::Chain(chain) => match chain.calls.as_slice() {
            [DslChainElement::Call(call)] => call,
            other => panic!("chain is not a single call: {other:?}"),
        },
        other => panic!("value is not a chain: {other:?}"),
    }
}

#[test]
fn scene_color_2x_hsl_keeps_named_unit_arguments() {
    let values = args(&format!("scene(color: {HSL}).write(o0)"));
    assert_eq!(values.len(), 1, "scene takes only its color member here");
    assert_eq!(
        values[0].name.as_deref(),
        Some("color"),
        "scene member name"
    );
    let hsl = single_call(&values[0].value);
    assert_eq!(hsl.name, "hsl", "member name");
    assert_eq!(
        hsl.args
            .iter()
            .map(|argument| (argument.name.as_deref(), &argument.value))
            .collect::<Vec<_>>(),
        vec![
            (Some("h"), &DslValue::Number(0.5)),
            (Some("s"), &DslValue::Number(0.8)),
            (Some("l"), &DslValue::Number(0.55)),
        ],
        "hsl keeps h, s and l as numbers"
    );
}

#[test]
fn scene_color_2x_color_mix_keeps_positional_arrays_and_mode_string() {
    let values = args(&format!("scene(color: {MIX}).write(o0)"));
    assert_eq!(
        values[0].name.as_deref(),
        Some("color"),
        "scene member name"
    );
    let mix = single_call(&values[0].value);
    assert_eq!(mix.name, "colorMix", "member name");
    assert!(
        mix.args.iter().all(|argument| argument.name.is_none()),
        "colorMix arguments stay positional"
    );
    assert_eq!(
        &mix.args[0].value,
        &DslValue::Array {
            values: vec![
                DslValue::Number(1.0),
                DslValue::Number(0.0),
                DslValue::Number(0.0)
            ],
            loc: mix.args[0].loc.clone(),
        },
        "first color is a three-number array"
    );
    assert_eq!(
        mix.args[3].value,
        DslValue::String("hsl".to_string()),
        "the mix mode is the string \"hsl\""
    );
}

#[test]
fn scene_color_2x_expressions_reprint_and_read_back() {
    for body in [
        format!("scene(color: {HSL}).write(o0)"),
        format!("scene(color: {MIX}).write(o0)"),
        "scene(color: hsl(h: 0.5, s: 0.8, l: 0.55), fog: fog(mode: \"exp\")).write(o0)"
            .to_string(),
        "scene(\n  color: hsl(\n    h: 0.5,\n    s: 0.8,\n    l: 0.55\n  )\n).write(o0)".to_string(),
        "scene(color: colorMix([1, 0, 0], colorMix([0, 0, 1], [0, 1, 0], 0.5, \"rgb\"), 0.5, \"hsl\")).write(o0)"
            .to_string(),
    ] {
        let text = unparse_dsl(&ast(&body));
        assert!(
            text.contains("hsl(") || text.contains("colorMix("),
            "{body} reprints as:\n{text}"
        );
        let reparsed = parse_dsl(&text, "scene.dsl").expect("reprint parses");
        assert_eq!(unparse_dsl(&reparsed), text, "{body} is stable");
    }
}

#[test]
fn scene_color_2x_lexemes_stay_whole_inside_the_call() {
    assert_eq!(
        tokenize_dsl(&format!("scene(color: {MIX})"), "tok.dsl")
            .expect("canonical colorMix tokenizes")
            .iter()
            .map(|token| token.lexeme.as_str())
            .collect::<Vec<_>>(),
        vec![
            "scene", "(", "color", ":", "colorMix", "(", "[", "1", ",", "0", ",", "0", "]", ",",
            "[", "0", ",", "0", ",", "1", "]", ",", "0.5", ",", "\"hsl\"", ")", ")", ""
        ],
        "token lexemes"
    );
    // `hsl`, `s` and `l` are identifiers, not keywords, so their tokens are
    // names the parser reads as argument names.
    assert_eq!(
        tokenize_dsl(&format!("scene(color: {HSL})"), "tok.dsl")
            .expect("canonical hsl tokenizes")
            .iter()
            .filter(|token| token.kind == TokenKind::Identifier)
            .map(|token| token.lexeme.as_str())
            .collect::<Vec<_>>(),
        vec!["scene", "color", "hsl", "h", "s", "l"],
        "identifiers"
    );
}
