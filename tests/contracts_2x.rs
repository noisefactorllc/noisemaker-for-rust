use noisemaker_cpu::automation::{
    AutomationField, AutomationSpec, AutomationValue, math_round, resolve_automation_uniform,
};
use noisemaker_cpu::dsl::{RenderStep, ShadersPragma, compile_dsl, parse_dsl, state_key_for_step};
use noisemaker_cpu::param::{DISCRETE_INT_LIMIT, coerce_discrete_int};
use noisemaker_cpu::portable::{
    SUPPORTED_PORTABLE_FORMAT, SUPPORTED_PORTABLE_VERSIONS, assert_supported_portable_definition,
};
use noisemaker_cpu::{CpuRenderer, RenderOptions};
use serde_json::json;

#[test]
fn math_round_matches_js_half_toward_positive_infinity_and_edge_binary64() {
    assert_eq!(math_round(-2.5), -2.0);
    assert_eq!(math_round(-1.5), -1.0);
    assert_eq!(math_round(-0.5), 0.0);
    assert_eq!(math_round(0.499_999_999_999_999_94), 0.0);
    assert_eq!(math_round(0.5), 1.0);
    assert_eq!(math_round(2.5), 3.0);
    assert!(!math_round(-0.4).is_sign_negative());
    assert!(!math_round(-0.0).is_sign_negative());
}

#[test]
fn resolve_automation_uniform_rounds_negative_half_toward_positive_infinity() {
    // At t = 0.25 with sine wave: (1 - cos(PI/2)) * 0.5 = 0.5 -> midpoint of [-3.0, -2.0] = -2.5 -> JS Math.round(-2.5) == -2.0.
    let osc = AutomationValue::Oscillator {
        osc_type: 0,
        min: AutomationField::Number(0.0),
        max: AutomationField::Number(1.0),
        speed: AutomationField::Number(1.0),
        offset: AutomationField::Number(0.0),
        seed: AutomationField::Number(1.0),
    };
    let resolved = resolve_automation_uniform(
        &osc,
        0.25,
        Some(AutomationSpec {
            range: Some((-3.0, -2.0)),
            round: true,
        }),
    );
    assert_eq!(resolved, -2.0);
}

#[test]
fn coerce_discrete_int_enforces_2_24_bound_and_math_round_before_clamp() {
    assert_eq!(DISCRETE_INT_LIMIT, 16_777_216.0);
    assert_eq!(
        coerce_discrete_int("speed", -2.5, Some(-10.0), Some(10.0), true),
        Ok(-2)
    );
    assert_eq!(
        coerce_discrete_int("speed", 2.5, Some(-10.0), Some(10.0), true),
        Ok(3)
    );
    assert_eq!(
        coerce_discrete_int(
            "speed",
            0.499_999_999_999_999_94,
            Some(-10.0),
            Some(10.0),
            true
        ),
        Ok(0)
    );
    assert_eq!(
        coerce_discrete_int("speed", -0.0, Some(-10.0), Some(10.0), true),
        Ok(0)
    );
    assert_eq!(
        coerce_discrete_int("speed", 25.4, Some(-10.0), Some(10.0), true),
        Ok(10)
    );
    assert_eq!(
        coerce_discrete_int("speed", -25.4, Some(-10.0), Some(10.0), true),
        Ok(-10)
    );

    for bad in [
        16_777_216.0,
        -16_777_216.0,
        16_777_215.5,
        -16_777_216.1,
        f64::NAN,
        f64::INFINITY,
    ] {
        assert!(
            coerce_discrete_int("seed", bad, None, None, true).is_err(),
            "expected error for {bad}"
        );
    }
}

#[test]
fn shaders_pragma_parses_all_three_1x_precisions_and_rejects_invalid() {
    for (pragma, expected_version, expected_precision) in [
        ("shaders 1", "1", "major"),
        ("shaders 1.0", "1.0", "minor"),
        ("shaders 1.0.353", "1.0.353", "patch"),
    ] {
        let src = format!("search synth\n{pragma}\nsolid().write(o0)\nrender(o0)\n");
        let ast = parse_dsl(&src, "<test>").expect("parse shaders pragma");
        assert_eq!(
            ast.shaders,
            Some(ShadersPragma {
                version: expected_version.into(),
                precision: expected_precision.into(),
                loc: ast.shaders.as_ref().unwrap().loc.clone(),
            })
        );
        let plan = compile_dsl(&src, "<test>").expect("compile shaders pragma");
        assert_eq!(
            plan.shaders.as_ref().map(|p| p.version.as_str()),
            Some(expected_version)
        );
    }

    for bad in [
        "shaders 1\nsearch synth\nsolid().write(o0)\nrender(o0)\n",
        "search synth\nshaders 2\nsolid().write(o0)\nrender(o0)\n",
        "search synth\nshaders 1.01\nsolid().write(o0)\nrender(o0)\n",
        "search synth\nshaders 1.0 .353\nsolid().write(o0)\nrender(o0)\n",
        "search synth\nshaders 1\nshaders 1.0\nsolid().write(o0)\nrender(o0)\n",
        "search synth\nsolid().write(o0)\nshaders 1\nrender(o0)\n",
    ] {
        assert!(
            parse_dsl(bad, "<test>").is_err(),
            "expected invalid shaders pragma to fail: {bad}"
        );
    }
}

#[test]
fn element_id_argument_compiles_and_keys_step_state() {
    let plan = compile_dsl(
        "search synth\nnoise(_id: \"main_noise\").write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect("compile with _id");
    let RenderStep::Effect { element_id, .. } = &plan.chains[0].steps[0] else {
        panic!("expected effect step");
    };
    assert_eq!(element_id.as_deref(), Some("main_noise"));
    assert_eq!(
        state_key_for_step(0, element_id.as_deref()),
        "id_main_noise"
    );
    assert_eq!(state_key_for_step(3, None), "node_3");
}

#[test]
fn inline_starter_compiles_on_2x_and_rejects_under_shaders_1x() {
    let plan = compile_dsl(
        "search synth, filter\nnoise().blur().solid(color: #ff0000).write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect("2.x inline starter compiles");
    let RenderStep::Effect {
        effect_id,
        inline_starter,
        ..
    } = &plan.chains[0].steps[2]
    else {
        panic!("expected effect step");
    };
    assert_eq!(effect_id, "synth/solid");
    assert!(*inline_starter);

    for pragma in ["shaders 1", "shaders 1.0", "shaders 1.0.353"] {
        let src = format!(
            "search synth, filter\n{pragma}\nnoise().blur().solid(color: #ff0000).write(o0)\nrender(o0)\n"
        );
        let err = compile_dsl(&src, "<test>").expect_err("shaders 1.x must reject inline starter");
        assert!(
            err.message.contains("must begin a chain"),
            "got: {}",
            err.message
        );
    }
}

#[test]
fn portable_v2_admission_accepts_v1_v2_and_refuses_unsupported_versions() {
    assert_eq!(SUPPORTED_PORTABLE_FORMAT, "noisemaker-portable-effect");
    assert_eq!(SUPPORTED_PORTABLE_VERSIONS, [1, 2]);
    assert!(
        assert_supported_portable_definition(
            &json!({ "format": "noisemaker-portable-effect", "version": 1 }),
            "synth/a"
        )
        .is_ok()
    );
    assert!(
        assert_supported_portable_definition(
            &json!({ "format": "noisemaker-portable-effect", "version": 2 }),
            "synth/b"
        )
        .is_ok()
    );
    assert!(assert_supported_portable_definition(&json!({ "name": "Legacy" }), "synth/c").is_ok());
    assert!(
        assert_supported_portable_definition(
            &json!({ "format": "noisemaker-portable-effect", "version": 3 }),
            "synth/future"
        )
        .is_err()
    );
    assert!(
        assert_supported_portable_definition(
            &json!({ "format": "unknown-format", "version": 2 }),
            "synth/bad"
        )
        .is_err()
    );
}

#[test]
fn inline_starter_renders_replacement_and_fills_first_unset_surface_input() {
    let mut renderer = CpuRenderer::new().expect("renderer");
    let options = RenderOptions {
        width: 16,
        height: 16,
        seed: 1,
        time: 0.0,
        ..RenderOptions::default()
    };

    // Starter with no surface input replaces the chain's image.
    let replaced = renderer
        .render(
            "search synth\nsolid(color: #0000ff).solid(color: #ff0000).write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render inline solid replacement");
    let px = replaced.surface.to_rgba8();
    assert_eq!(&px[0..4], &[255, 0, 0, 255]);

    // Starter with an unset surface input receives the chained image in its first unset surface param.
    let implicit_subdivide = renderer
        .render(
            "search synth\nsolid(color: #00ff00).subdivide(seed: 1).write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render inline subdivide with implicit tex");
    let explicit_subdivide = renderer
        .render(
            "search synth\nsolid(color: #00ff00).write(o1)\nsubdivide(seed: 1, tex: read(o1)).write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render explicit subdivide");
    assert_eq!(
        implicit_subdivide.surface.to_rgba8(),
        explicit_subdivide.surface.to_rgba8(),
        "inline starter must fill first unset surface input with the chained image"
    );

    // Explicitly set surface input on an inline starter is never replaced by the chained image.
    let preserved = renderer
        .render(
            "search synth\nsolid(color: #00ff00).write(o1)\nsolid(color: #ff0000).subdivide(seed: 1, tex: read(o1)).write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render inline subdivide with explicit tex");
    assert_eq!(
        preserved.surface.to_rgba8(),
        explicit_subdivide.surface.to_rgba8(),
        "explicitly bound surface param on an inline starter must not be overwritten"
    );
}
