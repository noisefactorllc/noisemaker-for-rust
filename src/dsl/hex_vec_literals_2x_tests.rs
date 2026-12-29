//! Canonical noisemaker 2.x literal edge cases: hex color literals and the
//! `vec2(...)`/`vec3(...)`/`vec4(...)` constructors.
//!
//! Upstream's `lexer.js` accepts a hex color only as `#` plus 3, 6 or 8 hex
//! digits, and only when the run does not end on an identifier character.
//! Everything else is `L001` anchored on the `#`. Upstream's parser builds a
//! `vecN(...)` node from a plain parenthesised value list; the arity is checked
//! when the constructor is applied to a parameter, which is where a wrong width
//! is reported instead of aborting evaluation.

use super::{DslValue, RenderStep, TokenKind, compile_dsl, parse_dsl, tokenize_dsl};
use crate::ParamValue;

fn program(body: &str) -> String {
    format!("search synth\nseed 3\n{body}\nrender(o0)\n")
}

fn color_tokens(source: &str) -> Vec<String> {
    tokenize_dsl(source, "<test>")
        .expect("source tokenizes")
        .into_iter()
        .filter(|token| token.kind == TokenKind::Color)
        .map(|token| token.lexeme)
        .collect()
}

fn components(value: &DslValue) -> Vec<f64> {
    match value {
        DslValue::Array { values, .. } => values
            .iter()
            .map(|value| match value {
                DslValue::Number(number) => *number,
                other => panic!("non-numeric color component: {other:?}"),
            })
            .collect(),
        other => panic!("expected a color array, got {other:?}"),
    }
}

fn bound_value(literal: &str) -> DslValue {
    let source = program(&format!("let v = {literal}\nnoise(scaleX: 1)"));
    let ast = parse_dsl(&source, "p.dsl").expect("value parses");
    ast.bindings[0].value.clone()
}

fn compile_error(body: &str) -> String {
    compile_dsl(&program(body), "p.dsl")
        .expect_err(body)
        .message
}

fn color_param(body: &str) -> Vec<f32> {
    let plan = compile_dsl(&program(body), "p.dsl").expect("program compiles");
    let params = match &plan.chains[0].steps[0] {
        RenderStep::Effect { params, .. } => params,
        other => panic!("expected an effect step, got {other:?}"),
    };
    match params.get("color") {
        Some(ParamValue::Vector(values)) => values.clone(),
        other => panic!("expected a color vector, got {other:?}"),
    }
}

mod hex_color_literal_2x_tests {
    use super::*;

    #[test]
    fn rgb_rrggbb_rrggbbaa_are_single_color_tokens_of_exact_width() {
        for literal in ["#fff", "#123456", "#12345678"] {
            let tokens = tokenize_dsl(literal, "<test>").expect("literal tokenizes");
            assert_eq!(tokens.len(), 2, "{literal}: one color plus EOF");
            assert_eq!(
                (tokens[0].kind, tokens[0].lexeme.as_str()),
                (TokenKind::Color, literal),
                "{literal}"
            );
            assert_eq!(
                (tokens[0].line, tokens[0].column, tokens[0].index),
                (1, 1, 0),
                "{literal}"
            );
            assert_eq!(color_tokens(literal), vec![literal.to_string()]);
        }
    }

    #[test]
    fn mixed_case_is_preserved_in_the_lexeme_and_normalized_in_the_value() {
        assert_eq!(
            color_tokens("#aBc #AbCdEf09"),
            vec!["#aBc".to_string(), "#AbCdEf09".to_string()]
        );
        assert_eq!(bound_value("#aBc"), bound_value("#abc"), "so is its value");
        assert_eq!(
            bound_value("#AbCdEf09"),
            bound_value("#abcdef09"),
            "so is its value"
        );
    }

    #[test]
    fn short_form_expands_each_digit_and_scales_to_unit_range() {
        assert_eq!(components(&bound_value("#fff")), vec![1.0, 1.0, 1.0]);
        let six = components(&bound_value("#123456"));
        assert_eq!(six.len(), 3, "six digits are three components");
        let alpha = components(&bound_value("#12345678"));
        assert_eq!(alpha.len(), 4, "eight digits are four components");
        assert_eq!(&alpha[..3], &six[..], "the alpha form keeps its RGB prefix");
        assert!((alpha[3] - 0.47058823529411764).abs() < 1e-12);
        assert!(
            matches!(bound_value("#fff"), DslValue::Array { .. }),
            "hex colors parse to an array, not a vector"
        );
    }

    #[test]
    fn the_value_is_anchored_on_the_color_token() {
        let value = bound_value("#fff");
        let loc = match value {
            DslValue::Array { loc, .. } => loc,
            other => panic!("expected a color array, got {other:?}"),
        };
        assert_eq!((loc.line, loc.column, loc.index), (3, 9, 28));
    }

    #[test]
    fn a_terminating_character_never_joins_the_literal() {
        assert_eq!(color_tokens("#fff;"), vec!["#fff".to_string()]);
        assert_eq!(color_tokens("#fff)"), vec!["#fff".to_string()]);
        let tokens = tokenize_dsl("#fff;", "<test>").expect("tokens");
        assert_eq!(tokens[1].kind, TokenKind::Punctuation);
        assert_eq!(tokens[1].lexeme, ";");
    }

    #[test]
    fn invalid_forms_raise_l001_on_the_hash() {
        for source in [
            "#",
            "#1",
            "#12",
            "#1234",
            "#12345",
            "#1234567",
            "#123456789",
            "#ggg",
            "#12345g",
            "#abc_",
        ] {
            let error = tokenize_dsl(source, "<test>").expect_err(source);
            assert_eq!(
                error.message, "L001: Unexpected character '#' at line 1 col 1",
                "{source:?}"
            );
            assert_eq!(
                (
                    error.source_name.as_str(),
                    error.line,
                    error.column,
                    error.index
                ),
                ("<test>", 1, 1, 0),
                "{source:?}"
            );
        }
    }

    #[test]
    fn colors_reach_parameters_as_unit_range_vectors() {
        assert_eq!(color_param("solid(color: #fff).write(o0)"), vec![1.0; 3]);
        let six = color_param("solid(color: #123456).write(o0)");
        assert_eq!(six.len(), 3);
        assert!((six[1] - 0.203_921_57).abs() < 1e-6, "{six:?}");
        let eight = color_param("solid(color: #12345678).write(o0)");
        assert_eq!(eight.len(), 4);
    }
}

mod vector_literal_2x_tests {
    use super::*;

    #[test]
    fn each_constructor_parses_to_a_vector_of_its_own_width() {
        for (literal, width) in [
            ("vec2(1, 2)", 2usize),
            ("vec3(1, 2, 3)", 3),
            ("vec4(1, 2, 3, 4)", 4),
        ] {
            match bound_value(literal) {
                DslValue::Vector {
                    width: got, values, ..
                } => {
                    assert_eq!(got, width, "{literal}");
                    assert_eq!(values.len(), width, "{literal}");
                }
                other => panic!("{literal}: expected a vector, got {other:?}"),
            }
        }
    }

    #[test]
    fn whitespace_and_signed_components_do_not_change_the_shape() {
        assert_eq!(bound_value("vec2( 1 ,  2 )"), bound_value("vec2(1,2)"));
        match bound_value("vec3(-1, .5, 2)") {
            DslValue::Vector { width, values, .. } => {
                assert_eq!(width, 3);
                assert!(matches!(values[0], DslValue::Unary { .. }));
                assert_eq!(values[1], DslValue::Number(0.5));
            }
            other => panic!("expected a vector, got {other:?}"),
        }
    }

    #[test]
    fn a_nested_constructor_keeps_its_own_width() {
        match bound_value("vec4(vec2(1, 2), 3, 4)") {
            DslValue::Vector { width, values, .. } => {
                assert_eq!(width, 4);
                assert_eq!(values.len(), 3);
                assert!(matches!(values[0], DslValue::Vector { width: 2, .. }));
            }
            other => panic!("expected a vector, got {other:?}"),
        }
    }

    #[test]
    fn a_trailing_comma_closes_the_list_without_adding_a_component() {
        for (with_comma, without) in [
            ("vec2(1, 2,)", "vec2(1, 2)"),
            ("vec3(1, 2, 3,)", "vec3(1, 2, 3)"),
            ("vec4(1, 2, 3, 4,)", "vec4(1, 2, 3, 4)"),
        ] {
            assert_eq!(
                bound_value(with_comma),
                bound_value(without),
                "{with_comma}"
            );
        }
        let plan = compile_dsl(
            &program("media(imageSize: vec2(1, 0.5,)).write(o0)"),
            "p.dsl",
        )
        .expect("a trailing comma compiles");
        match &plan.chains[0].steps[0] {
            RenderStep::Effect { params, .. } => {
                assert_eq!(
                    params.get("imageSize"),
                    Some(&ParamValue::Vector(vec![1.0, 0.5]))
                )
            }
            other => panic!("expected an effect step, got {other:?}"),
        }
    }

    #[test]
    fn an_unclosed_constructor_names_the_paren_at_end_of_input() {
        let error = parse_dsl(&program("let v = vec3(1, 2"), "p.dsl").expect_err("unclosed");
        assert_eq!(error.message, "Expected \")\"");
        // The program ends with a newline, so EOF is one line past the last one.
        assert_eq!(
            (error.line, error.column),
            (4, 1),
            "anchored on end of input"
        );
    }

    #[test]
    fn an_empty_or_short_constructor_is_an_arity_error_not_a_panic() {
        for (body, expected) in [
            (
                "media(imageSize: vec2()).write(o0)",
                "vec2 requires 2 numeric values",
            ),
            (
                "media(imageSize: vec2(1)).write(o0)",
                "vec2 requires 2 numeric values",
            ),
            (
                "media(imageSize: vec2(1, 2, 3)).write(o0)",
                "vec2 requires 2 numeric values",
            ),
            (
                "remap(zone0_bounds: vec4(0, 0, 1)).write(o0)",
                "vec4 requires 4 numeric values",
            ),
        ] {
            assert_eq!(compile_error(body), expected, "{body}");
        }
    }

    #[test]
    fn a_well_formed_constructor_is_applied_at_the_observed_width() {
        let plan = compile_dsl(
            &program("media(imageSize: vec2(1, 0.5)).write(o0)"),
            "p.dsl",
        )
        .expect("program compiles");
        let step = &plan.chains[0].steps[0];
        let params = match step {
            RenderStep::Effect { params, .. } => params,
            other => panic!("expected an effect step, got {other:?}"),
        };
        match params.get("imageSize") {
            Some(ParamValue::Vector(values)) => assert_eq!(values, &vec![1.0f32, 0.5]),
            other => panic!("expected a vec2 parameter, got {other:?}"),
        }
    }

    #[test]
    fn a_constructor_of_the_wrong_width_is_rejected_by_the_parameter() {
        // A `vec3(...)` handed to a `vec2` parameter is a width mismatch, and
        // the diagnostic names the parameter rather than the constructor.
        assert_eq!(
            compile_error("media(imageSize: vec3(1, 2, 3)).write(o0)"),
            "Parameter \"imageSize\" must be a finite vec2"
        );
        assert_eq!(
            compile_error("remap(zone0_bounds: vec3(0, 0, 1)).write(o0)"),
            "Parameter \"zone0_bounds\" must be a finite vec4"
        );
    }
}
