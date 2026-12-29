use std::collections::BTreeMap;

use noisemaker_cpu::automation::{
    AutomationField, AutomationSpec, AutomationValue, math_round, resolve_automation_uniform,
};
use noisemaker_cpu::dsl::{
    RenderStep, ShadersPragma, SurfaceBinding, compile_dsl, parse_dsl, state_key_for_step,
};
use noisemaker_cpu::legacy_1x;
use noisemaker_cpu::param::{
    DISCRETE_INT_LIMIT, ParamValue, coerce_discrete_int, resolve_effect_automation_for_edition,
};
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
        coerce_discrete_int("speed", -2.5, Some(-10.0), Some(10.0), true, false),
        Ok(-2)
    );
    assert_eq!(
        coerce_discrete_int("speed", 2.5, Some(-10.0), Some(10.0), true, false),
        Ok(3)
    );
    assert_eq!(
        coerce_discrete_int(
            "speed",
            0.499_999_999_999_999_94,
            Some(-10.0),
            Some(10.0),
            true,
            false
        ),
        Ok(0)
    );
    assert_eq!(
        coerce_discrete_int("speed", -0.0, Some(-10.0), Some(10.0), true, false),
        Ok(0)
    );
    assert_eq!(
        coerce_discrete_int("speed", 25.4, Some(-10.0), Some(10.0), true, false),
        Ok(10)
    );
    assert_eq!(
        coerce_discrete_int("speed", -25.4, Some(-10.0), Some(10.0), true, false),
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
            coerce_discrete_int("seed", bad, None, None, true, false).is_err(),
            "expected error for {bad}"
        );
    }

    // Real DSL compilation path rounds fractional int params via coerce_discrete_int
    // and refuses |raw| >= 2^24 or |round(raw)| >= 2^24.
    let plan = compile_dsl(
        "search synth\nnoise(octaves: 2.5, seed: 1.5).write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect("compile fractional discrete ints");
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
        panic!("expected effect step");
    };
    assert_eq!(params["octaves"], ParamValue::Int(3));
    assert_eq!(params["seed"], ParamValue::Int(2));

    // Upstream reports an unusable integer argument as an S016 error
    // diagnostic and stops compilation (lang/validator.js:
    // `pushDiag('S016', ...)`; runtime/compiler.js: `ERR_COMPILATION_FAILED`).
    for bad_dsl in [
        "search synth\nnoise(seed: 16777216).write(o0)\nrender(o0)\n",
        "search synth\nnoise(seed: 16777215.5).write(o0)\nrender(o0)\n",
        "search synth\nnoise(seed: -16777216).write(o0)\nrender(o0)\n",
    ] {
        let error = compile_dsl(bad_dsl, "<test>")
            .expect_err(&format!("expected an S016 failure for {bad_dsl}"));
        assert!(
            error
                .message
                .contains("Integer parameter 'seed' in noise()"),
            "expected an S016 failure for {bad_dsl}: {}",
            error.message
        );
    }

    // Edition-aware automation: 2.x rounds non-choice ints via math_round; 1.x truncates.
    let noise_def = &noisemaker_cpu::catalog::effect_catalog().unwrap().effects["synth/noise"];
    let osc_mid = AutomationValue::Oscillator {
        osc_type: 0,
        min: AutomationField::Number(0.0),
        max: AutomationField::Number(1.0),
        speed: AutomationField::Number(1.0),
        offset: AutomationField::Number(0.0),
        seed: AutomationField::Number(1.0),
    };
    // octaves has range [1, 8]; at t=0.25 sine=0.5 -> 1 + 0.5*7 = 4.5.
    // 2.x rounds 4.5 -> 5; 1.x truncates 4.5 -> 4.
    let auto_params = BTreeMap::from([("octaves".to_string(), ParamValue::Automation(osc_mid))]);
    let resolved_2x = resolve_effect_automation_for_edition(noise_def, &auto_params, 0.25, false);
    let resolved_1x = resolve_effect_automation_for_edition(noise_def, &auto_params, 0.25, true);
    assert_eq!(resolved_2x["octaves"], ParamValue::Int(5));
    assert_eq!(resolved_1x["octaves"], ParamValue::Int(4));
}

#[test]
fn shaders_pragma_parses_all_three_1x_precisions_and_rejects_invalid() {
    for (pragma, expected_version, expected_precision, expected_edition) in [
        ("shaders 1", "1", "major", "1.5.48"),
        ("shaders 1.0", "1.0", "minor", "1.0.359"),
        ("shaders 1.0.353", "1.0.353", "patch", "1.0.353"),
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
        assert_eq!(plan.edition.as_deref(), Some(expected_edition));
    }

    // Unbundled 1.x editions fail closed at compile time instead of falling back to rolling 2.x.
    for unbundled in ["shaders 1.0.999", "shaders 1.9"] {
        let src = format!("search synth\n{unbundled}\nsolid().write(o0)\nrender(o0)\n");
        let err = compile_dsl(&src, "<test>").expect_err("unbundled 1.x edition must fail closed");
        assert!(
            err.message.contains("not bundled"),
            "unexpected error for {unbundled}: {}",
            err.message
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
fn shaders_directive_errors_all_report_p014() {
    let cases = [
        (
            "search synth\nshaders 1\nshaders 1.0\nsolid().write(o0)\nrender(o0)\n",
            3,
            1,
            "P014: Only one shaders directive",
        ),
        (
            "search synth\nsolid().write(o0)\nshaders 1\nrender(o0)\n",
            3,
            1,
            "P014: 'shaders' directive must appear before",
        ),
        (
            "shaders 1\nsearch synth\nsolid().write(o0)\nrender(o0)\n",
            1,
            1,
            "P014: 'shaders' directive must follow the search directive",
        ),
        (
            "search synth\nshaders two\nsolid().write(o0)\nrender(o0)\n",
            2,
            9,
            "P014: The shaders version must be a 1.x version",
        ),
        (
            "search synth\nshaders 99\nsolid().write(o0)\nrender(o0)\n",
            2,
            9,
            "P014: The shaders version '99'",
        ),
        (
            "search synth\nshaders 1 1\nsolid().write(o0)\nrender(o0)\n",
            2,
            11,
            "P014: Unexpected token '1' in shaders directive",
        ),
    ];
    for (src, line, column, prefix) in cases {
        let err = parse_dsl(src, "<test>")
            .err()
            .unwrap_or_else(|| panic!("expected shaders directive error for {src:?}"));
        assert_eq!(
            (err.line, err.column),
            (line, column),
            "position for {src:?}: {}",
            err.message
        );
        assert!(
            err.message.starts_with(prefix),
            "P014 diagnostic for {src:?}: {}",
            err.message
        );
    }
    let unsupported = parse_dsl(
        "search synth\nshaders 99\nsolid().write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect_err("shaders 99 must be rejected by parse_dsl");
    assert_eq!(
        (unsupported.line, unsupported.column),
        (2, 9),
        "shaders 99 must point at its own token, not the 2:1 directive: {}",
        unsupported.message
    );
}

#[test]
fn legacy_1x_editions_are_distinct_and_render_distinct_non_square_landscape_pixels() {
    let ed_1 = legacy_1x::edition("1").expect("edition 1");
    let ed_10 = legacy_1x::edition("1.0").expect("edition 1.0");
    let ed_10353 = legacy_1x::edition("1.0.353").expect("edition 1.0.353");

    assert_eq!(ed_1.version, "1.5.48");
    assert_eq!(ed_10.version, "1.0.359");
    assert_eq!(ed_10353.version, "1.0.353");

    assert_ne!(ed_1.revision, ed_10.revision);
    assert_ne!(ed_10.revision, ed_10353.revision);
    assert_ne!(ed_1.content_digest, ed_10.content_digest);
    assert_ne!(ed_10.content_digest, ed_10353.content_digest);

    // Real catalog difference: render/render3d params/passes differ across 1.x releases.
    assert_ne!(
        ed_10.shaders.programs["render/renderLandscape3d:landscape"].source_sha256,
        ed_10353.shaders.programs["render/renderLandscape3d:landscape"].source_sha256
    );
    assert!(legacy_1x::edition("1.0.999").is_err());

    // Non-square 16x8 heightmap3d + renderLandscape3d renders distinct RGBA output
    // between shaders 1.0 (v1.0.359) and shaders 1.0.353 (v1.0.353).
    let mut renderer = CpuRenderer::new().expect("renderer");
    let options = RenderOptions {
        width: 16,
        height: 8,
        seed: 7,
        time: 0.0,
        ..RenderOptions::default()
    };
    let prog_10 = "search synth, synth3d, render\nshaders 1.0\nnoise(seed: 7).write(o1)\nheightmap3d(heightTex: read(o1), volumeSize: 8).renderLandscape3d().write(o0)\nrender(o0)\n";
    let prog_10353 = "search synth, synth3d, render\nshaders 1.0.353\nnoise(seed: 7).write(o1)\nheightmap3d(heightTex: read(o1), volumeSize: 8).renderLandscape3d().write(o0)\nrender(o0)\n";
    let img_10 = renderer
        .render(prog_10, &options)
        .expect("render shaders 1.0 landscape")
        .surface
        .to_rgba8();
    let img_10353 = renderer
        .render(prog_10353, &options)
        .expect("render shaders 1.0.353 landscape")
        .surface
        .to_rgba8();
    assert_ne!(
        img_10, img_10353,
        "shaders 1.0 and shaders 1.0.353 must execute distinct immutable 1.x kernels"
    );
}

#[test]
fn element_id_grammar_duplicate_s010_warning_and_dot_form_keying() {
    let plan = compile_dsl(
        "search synth\nnoise(_id: \"main_noise\").write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect("compile with valid _id");
    assert!(plan.diagnostics.is_empty());
    let RenderStep::Effect {
        effect_id,
        element_id,
        ..
    } = &plan.chains[0].steps[0]
    else {
        panic!("expected effect step");
    };
    assert_eq!(element_id.as_deref(), Some("main_noise"));
    assert_eq!(
        state_key_for_step(0, element_id.as_deref(), Some(effect_id.as_str())),
        "id_main_noise@synth.noise"
    );
    assert_eq!(state_key_for_step(3, None, Some("synth/noise")), "node_3");

    // Invalid _id grammar fails closed with S001.
    for bad_id in [
        "\"\"",
        "\"1bad\"",
        "\"a-b\"",
        "\"a b\"",
        "\"_leading\"",
        "42",
    ] {
        let src = format!("search synth\nnoise(_id: {bad_id}).write(o0)\nrender(o0)\n");
        let err = compile_dsl(&src, "<test>").expect_err("invalid _id must fail");
        assert!(
            err.message.contains("S001"),
            "bad _id {bad_id}: {}",
            err.message
        );
    }

    // Duplicate _id emits S010 warning, falls back to positional state key, and still compiles.
    let dup_plan = compile_dsl(
        "search synth, filter\nnoise(_id: \"dup1\").invert(_id: \"dup1\").write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect("duplicate _id must warn and compile");
    assert_eq!(dup_plan.diagnostics.len(), 1);
    assert_eq!(dup_plan.diagnostics[0].code, "S010");
    assert_eq!(dup_plan.diagnostics[0].severity, "warning");
    let RenderStep::Effect {
        element_id: first_id,
        ..
    } = &dup_plan.chains[0].steps[0]
    else {
        panic!("expected first effect step");
    };
    let RenderStep::Effect {
        element_id: second_id,
        ..
    } = &dup_plan.chains[0].steps[1]
    else {
        panic!("expected second effect step");
    };
    assert_eq!(first_id.as_deref(), Some("dup1"));
    assert_eq!(second_id.as_deref(), None);
}

#[test]
fn let_duplicate_id_s011_and_s010_s001_distinction() {
    // Reusing a let-authored `_id:` more than once fails closed with S011.
    for (label, src, expected_line, expected_col) in [
        (
            "let partial reused twice",
            "search synth\nlet n = noise(_id: \"a\")\nn().write(o0)\nn().write(o1)\nrender(o0)\n",
            2,
            20,
        ),
        (
            "let partial reused inline twice",
            "search synth, mixer\nlet a = noise(_id: \"x\")\nsolid().blendMode(blendTex: a).write(o0)\nsolid().blendMode(blendTex: a).write(o1)\nrender(o0)\n",
            2,
            20,
        ),
        (
            "let chain reused twice",
            "search synth, filter, mixer\nlet v = noise(_id: \"a\").blur()\nsolid().blendMode(blendTex: v).write(o0)\nsolid().blendMode(blendTex: v).write(o1)\nrender(o0)\n",
            2,
            20,
        ),
        (
            "aliased let partial reused twice",
            "search synth\nlet a = noise(_id: \"x\")\nlet b = a\nb().write(o0)\nb().write(o1)\nrender(o0)\n",
            2,
            20,
        ),
        (
            "derived let chain and original partial both used",
            "search synth, filter, mixer\nlet a = noise(_id: \"x\")\nlet b = a().blur()\na().write(o0)\nsolid().blendMode(blendTex: b).write(o1)\nrender(o1)\n",
            2,
            20,
        ),
        (
            "derived let partial and original partial both used",
            "search synth\nlet a = noise(_id: \"x\")\nlet b = a(octaves: 2)\na().write(o0)\nb().write(o1)\nrender(o0)\n",
            2,
            20,
        ),
        (
            "nested effect _id inside partial argument reused twice",
            "search synth, mixer\nlet m = blendMode(blendTex: noise(_id: \"x\"))\nsolid().m().write(o0)\nsolid().m().write(o1)\nrender(o0)\n",
            2,
            40,
        ),
        (
            "nested effect _id inside chain argument reused twice",
            "search synth, mixer\nlet m = solid().blendMode(blendTex: noise(_id: \"x\"))\nsolid().blendMode(blendTex: m).write(o0)\nsolid().blendMode(blendTex: m).write(o1)\nrender(o0)\n",
            2,
            48,
        ),
        (
            "outer let _id used across two part invocations",
            "search synth\nlet n = noise(_id: \"a\")\npart p {\n  n().write(o0)\n}\nuse(p, _id: \"u1\")\nuse(p, _id: \"u2\")\nrender(o0)\n",
            2,
            20,
        ),
        (
            "outer let _id passed as part override twice",
            "search synth\nlet n = noise(_id: \"a\")\npart p { let x = solid(); x().write(o0) }\nuse(p, _id: \"u1\", x: n)\nuse(p, _id: \"u2\", x: n)\nrender(o0)\n",
            2,
            20,
        ),
        (
            "untaken maybe(0) branch still consumes let _id origin",
            "search synth\nseed 5\nlet n = noise(_id: \"a\")\nmaybe(0) { n().write(o0) }\nn().write(o1)\nrender(o1)\n",
            3,
            20,
        ),
        (
            "derived let overriding _id reused twice",
            "search synth\nlet a = noise(_id: \"x\")\nlet b = a(_id: \"y\")\nb().write(o0)\nb().write(o1)\nrender(o0)\n",
            3,
            16,
        ),
    ] {
        let err = compile_dsl(src, "<test>").expect_err(&format!("{label}: expected S011 error"));
        assert!(
            err.message.contains("S011"),
            "{label}: expected S011 in error message, got: {}",
            err.message
        );
        assert_eq!(
            (err.line, err.column),
            (expected_line, expected_col),
            "{label}: unexpected error location ({}:{}): {}",
            err.line,
            err.column,
            err.message
        );
    }

    // Distinct S010 warnings (NOT S011): compiles, first keeps element_id, second falls back.
    for (label, src) in [
        (
            "let used once plus direct duplicate _id",
            "search synth\nlet a = noise(_id: \"x\")\na().write(o0)\nnoise(_id: \"x\").write(o1)\nrender(o0)\n",
        ),
        (
            "call-site _id overrides let _id twice with same name",
            "search synth\nlet a = noise(_id: \"y\")\na(_id: \"y\").write(o0)\na(_id: \"y\").write(o1)\nrender(o0)\n",
        ),
        (
            "redeclared let with same _id each used once",
            "search synth\nlet n = noise(_id: \"a\")\nn().write(o0)\nlet n = noise(_id: \"a\")\nn().write(o1)\nrender(o0)\n",
        ),
    ] {
        let plan = compile_dsl(src, "<test>")
            .unwrap_or_else(|e| panic!("{label}: expected S010 warning, got error: {e}"));
        let s010: Vec<_> = plan
            .diagnostics
            .iter()
            .filter(|d| d.code == "S010")
            .collect();
        assert_eq!(
            s010.len(),
            1,
            "{label}: expected 1 S010 diagnostic: {:?}",
            plan.diagnostics
        );
        assert_eq!(s010[0].severity, "warning", "{label}");
        let RenderStep::Effect {
            element_id: first_id,
            ..
        } = &plan.chains[0].steps[0]
        else {
            panic!("{label}: expected first effect step");
        };
        let RenderStep::Effect {
            element_id: second_id,
            ..
        } = &plan.chains[1].steps[0]
        else {
            panic!("{label}: expected second effect step");
        };
        assert!(first_id.is_some(), "{label}: first element must keep _id");
        assert_eq!(
            second_id.as_deref(),
            None,
            "{label}: duplicate must drop _id"
        );
    }

    // Inline chain _id colliding with enclosing effect step: inline compiles first and keeps _id;
    // enclosing step emits S010 and falls back to positional state key.
    let inline_dup = compile_dsl(
        "search synth, mixer\nsolid().blendMode(_id: \"a\", blendTex: noise(_id: \"a\")).write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect("inline vs parent duplicate _id must warn S010 and compile");
    assert_eq!(inline_dup.diagnostics.len(), 1);
    assert_eq!(inline_dup.diagnostics[0].code, "S010");
    assert_eq!(inline_dup.diagnostics[0].severity, "warning");
    let RenderStep::Effect {
        element_id: parent_id,
        inline_chains,
        ..
    } = &inline_dup.chains[0].steps[1]
    else {
        panic!("expected blendMode effect step");
    };
    let RenderStep::Effect {
        element_id: inline_id,
        ..
    } = &inline_chains[0].chain.steps[0]
    else {
        panic!("expected inline noise step");
    };
    assert_eq!(inline_id.as_deref(), Some("a"));
    assert_eq!(parent_id.as_deref(), None);

    // Direct read()/write() _id collides with a later effect _id via S010.
    for (label, src, effect_chain_idx) in [
        (
            "read() _id then effect _id",
            "search synth\nsolid().write(o0)\nread(o0, _id: \"x\").write(o1)\nnoise(_id: \"x\").write(o2)\nrender(o2)\n",
            2usize,
        ),
        (
            "write() _id then effect _id",
            "search synth\nnoise().write(o0, _id: \"x\")\nnoise(_id: \"x\").write(o1)\nrender(o1)\n",
            1usize,
        ),
    ] {
        let plan = compile_dsl(src, "<test>")
            .unwrap_or_else(|e| panic!("{label}: expected S010 warning, got error: {e}"));
        assert!(
            plan.diagnostics
                .iter()
                .any(|d| d.code == "S010" && d.severity == "warning"),
            "{label}: expected S010 warning, got {:?}",
            plan.diagnostics
        );
        let RenderStep::Effect { element_id, .. } = &plan.chains[effect_chain_idx].steps[0] else {
            panic!("{label}: expected noise effect step");
        };
        assert_eq!(
            element_id.as_deref(),
            None,
            "{label}: duplicate effect must drop _id"
        );
    }

    // Valid non-duplicate _id usages produce 0 diagnostics.
    for (label, src, expected_ids) in [
        (
            "let _id unused",
            "search synth\nlet n = noise(_id: \"a\")\nnoise().write(o0)\nrender(o0)\n",
            vec![None],
        ),
        (
            "let _id used once",
            "search synth\nlet n = noise(_id: \"a\")\nn().write(o0)\nrender(o0)\n",
            vec![Some("a")],
        ),
        (
            "call-site _id override before single let _id use",
            "search synth\nlet n = noise(_id: \"a\")\nn(_id: \"b\").write(o0)\nn().write(o1)\nrender(o0)\n",
            vec![Some("b"), Some("a")],
        ),
        (
            "call-site _id override after single let _id use",
            "search synth\nlet n = noise(_id: \"a\")\nn().write(o0)\nn(_id: \"b\").write(o1)\nrender(o0)\n",
            vec![Some("a"), Some("b")],
        ),
        (
            "derived let overriding _id used alongside original",
            "search synth\nlet a = noise(_id: \"x\")\nlet b = a(_id: \"y\")\na().write(o0)\nb().write(o1)\nrender(o0)\n",
            vec![Some("x"), Some("y")],
        ),
        (
            "inner part let _id instantiated across two keyed uses",
            "search synth\npart p {\n  let n = noise(_id: \"a\")\n  n().write(o0)\n}\nuse(p, _id: \"u1\")\nuse(p, _id: \"u2\")\nrender(o0)\n",
            vec![Some("u1/a"), Some("u2/a")],
        ),
    ] {
        let plan = compile_dsl(src, "<test>")
            .unwrap_or_else(|e| panic!("{label}: expected valid compile, got: {e}"));
        assert!(
            plan.diagnostics.is_empty(),
            "{label}: expected 0 diagnostics, got {:?}",
            plan.diagnostics
        );
        let actual_ids: Vec<Option<&str>> = plan
            .chains
            .iter()
            .map(|chain| match &chain.steps[0] {
                RenderStep::Effect { element_id, .. } => element_id.as_deref(),
                _ => panic!("{label}: expected effect step"),
            })
            .collect();
        assert_eq!(actual_ids, expected_ids, "{label}");
    }

    // S001 bad _id cases: variable reference, call-site invalid override, and read() _id in param position.
    for (label, src, expected_line, expected_col) in [
        (
            "variable string passed to _id:",
            "search synth\nlet k = \"a\"\nnoise(_id: k).write(o0)\nrender(o0)\n",
            3,
            12,
        ),
        (
            "call-site non-string _id overriding let",
            "search synth\nlet n = noise(_id: \"a\")\nn(_id: 5).write(o0)\nrender(o0)\n",
            3,
            8,
        ),
        (
            "read() with _id in parameter value position",
            "search synth, mixer\nsolid().write(o0)\nsolid().blendMode(blendTex: read(o0, _id: \"r\")).write(o1)\nrender(o1)\n",
            3,
            43,
        ),
        (
            "let read() with _id passed in parameter value position",
            "search synth, mixer\nsolid().write(o0)\nlet r = read(o0, _id: \"r\")\nsolid().blendMode(blendTex: r).write(o1)\nrender(o1)\n",
            3,
            23,
        ),
    ] {
        let err = compile_dsl(src, "<test>").expect_err(&format!("{label}: expected S001 error"));
        assert!(
            err.message.contains("S001"),
            "{label}: expected S001 in error message, got: {}",
            err.message
        );
        assert_eq!(
            (err.line, err.column),
            (expected_line, expected_col),
            "{label}: unexpected S001 error location ({}:{}): {}",
            err.line,
            err.column,
            err.message
        );
    }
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
fn inline_3d_volume_generator_isolates_volume_size_on_2x() {
    let mut renderer = CpuRenderer::new().expect("renderer");
    let options = RenderOptions {
        width: 8,
        height: 8,
        seed: 3,
        time: 0.0,
        ..RenderOptions::default()
    };
    let inline = renderer
        .render(
            "search synth3d, render\nnoise3d(seed: 1, volumeSize: 8).cell3d(seed: 3, volumeSize: 4).render3d().write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render inline 3D generator");
    let standalone = renderer
        .render(
            "search synth3d, render\ncell3d(seed: 3, volumeSize: 4).render3d().write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render standalone 3D generator");
    assert_eq!(
        inline.surface.to_rgba8(),
        standalone.surface.to_rgba8(),
        "inline 2.x volume-generator must not inherit upstream volumeSize"
    );
}

#[test]
fn portable_v2_admission_accepts_v2_and_legacy_and_refuses_v1_and_future() {
    assert_eq!(SUPPORTED_PORTABLE_FORMAT, "noisemaker-portable-effect");
    assert_eq!(SUPPORTED_PORTABLE_VERSIONS, [2]);
    assert!(
        assert_supported_portable_definition(
            &json!({ "format": "noisemaker-portable-effect", "version": 1 }),
            "synth/a"
        )
        .is_err()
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
            &json!({ "name": "LegacyWithVersion", "version": 1 }),
            "synth/d"
        )
        .is_ok()
    );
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

    // Authoritative tiling-spec and loopLevel validation.
    assert!(
        assert_supported_portable_definition(
            &json!({
                "format": "noisemaker-portable-effect",
                "version": 2,
                "tiling": "overlap",
                "samplingRadius": {
                    "max": [
                        { "px": 4, "renderScale": true },
                        { "param": "radius", "scale": 1.5, "add": 1, "min": 0, "max": 16, "abs": true, "renderScale": true }
                    ]
                },
                "loopLevel": "noise",
                "globals": { "radius": { "type": "float", "default": 2 } }
            }),
            "user/ok_overlap"
        )
        .is_ok()
    );
    assert!(
        assert_supported_portable_definition(
            &json!({
                "format": "noisemaker-portable-effect",
                "version": 2,
                "tiling": "none",
                "tilingReason": "stateful",
                "loopLevel": "exact"
            }),
            "user/ok_none"
        )
        .is_ok()
    );
    for bad in [
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "seamless" }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "overlap" }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "overlap", "samplingRadius": 1, "tilingReason": "nope" }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "overlap", "samplingRadius": -1 }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "overlap", "samplingRadius": {} }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "overlap", "globals": { "r": { "type": "float" } }, "samplingRadius": { "px": 2, "param": "r" } }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "overlap", "globals": { "r": { "type": "float" } }, "samplingRadius": { "param": "missing" } }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "overlap", "globals": { "r": { "type": "float" } }, "samplingRadius": { "param": "r", "min": 5, "max": 2 } }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "overlap", "samplingRadius": { "max": [] } }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "exact", "samplingRadius": 2 }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "exact", "tilingReason": "nope" }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "none" }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "tiling": "none", "tilingReason": "stateful", "samplingRadius": 1 }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "samplingRadius": 1 }),
        json!({ "format": "noisemaker-portable-effect", "version": 2, "loopLevel": "frame" }),
    ] {
        assert!(
            assert_supported_portable_definition(&bad, "user/bad_tiling").is_err(),
            "expected refusal for {bad}"
        );
    }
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

#[test]
fn dsl_2x_rounds_and_clamps_finite_int_literals_on_real_noise_and_preserves_1x_and_precision_refusal()
 {
    let compile_octaves = |src: &str| {
        let plan = compile_dsl(src, "<test>").expect("expected 2.x DSL compile to succeed");
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected effect step");
        };
        params.get("octaves").cloned()
    };

    // Real synth/noise octaves bounds are [1, 8].
    assert_eq!(
        compile_octaves("search synth\nnoise(octaves: 9).write(o0)\nrender(o0)\n"),
        Some(ParamValue::Int(8))
    );
    assert_eq!(
        compile_octaves("search synth\nnoise(octaves: 100.4).write(o0)\nrender(o0)\n"),
        Some(ParamValue::Int(8))
    );
    assert_eq!(
        compile_octaves("search synth\nnoise(octaves: 0).write(o0)\nrender(o0)\n"),
        Some(ParamValue::Int(1))
    );
    assert_eq!(
        compile_octaves("search synth\nnoise(octaves: -5.2).write(o0)\nrender(o0)\n"),
        Some(ParamValue::Int(1))
    );
    assert_eq!(
        compile_octaves("search synth\nnoise(octaves: 2.5).write(o0)\nrender(o0)\n"),
        Some(ParamValue::Int(3))
    );
    assert_eq!(
        compile_octaves("search synth\nnoise(octaves: 2.4).write(o0)\nrender(o0)\n"),
        Some(ParamValue::Int(2))
    );

    // Magnitudes reaching 2^24 fail with an S016 error, as upstream's
    // validator and compiler do.
    for bad in [
        "search synth\nnoise(octaves: 16777216).write(o0)\nrender(o0)\n",
        "search synth\nnoise(octaves: -16777216).write(o0)\nrender(o0)\n",
        "search synth\nnoise(octaves: 16777215.6).write(o0)\nrender(o0)\n",
    ] {
        let error =
            compile_dsl(bad, "<test>").expect_err(&format!("expected an S016 failure for {bad}"));
        assert!(
            error
                .message
                .contains("Integer parameter 'octaves' in noise()"),
            "expected an S016 failure for {bad}: {}",
            error.message
        );
    }

    // Legacy 1.x edition preserves out-of-range and non-integer refusal.
    for legacy_bad in [
        "search synth\nshaders 1\nnoise(octaves: 9).write(o0)\nrender(o0)\n",
        "search synth\nshaders 1\nnoise(octaves: 0).write(o0)\nrender(o0)\n",
        "search synth\nshaders 1\nnoise(octaves: 2.5).write(o0)\nrender(o0)\n",
    ] {
        assert!(
            compile_dsl(legacy_bad, "<test>").is_err(),
            "expected shaders 1 refusal for {legacy_bad}"
        );
    }
}

#[test]
fn dsl_2x_half_step_int_refusal_precedes_clamp_and_negative_half_step_stays_bounded() {
    // A half-step magnitude below 2^24 still round-trips to 2^24, so the S016
    // refusal must run on the authored value before octaves' [1, 8] clamp.
    // Clamping first would reduce it to 8 and let the program compile.
    let error = compile_dsl(
        "search synth\nnoise(octaves: 16777215.5).write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect_err("expected an S016 refusal for the positive half-step");
    assert!(
        error.message.contains(
            "Integer parameter 'octaves' in noise() must round to an exact integer within |value| < 16777216"
        ),
        "expected an S016 refusal: {}",
        error.message
    );
    // The refused value is the authored half-step, not a clamped one.
    assert!(
        error.message.ends_with("(got 16777215.5)"),
        "refusal must precede the clamp: {}",
        error.message
    );

    // The negative half-step stays below the limit and rounds toward positive
    // infinity to -16777215, which the bound then clamps without a precision
    // failure.
    assert_eq!(math_round(-16777215.5), -16777215.0);
    let plan = compile_dsl(
        "search synth\nnoise(octaves: -16777215.5).write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect("negative half-step must compile as a bounded value");
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
        panic!("expected effect step");
    };
    assert_eq!(params["octaves"], ParamValue::Int(1));
    assert!(
        plan.diagnostics.iter().all(|d| d.severity != "error"),
        "negative half-step must not fail compilation: {:?}",
        plan.diagnostics
    );
    assert_eq!(plan.diagnostics.len(), 1, "{:?}", plan.diagnostics);
    assert_eq!(plan.diagnostics[0].code, "S002");
    assert_eq!(plan.diagnostics[0].severity, "warning");
    assert_eq!(
        plan.diagnostics[0].message,
        "Argument out of range for 'octaves' in noise() (got -16777215, clamped to 1)"
    );

    // Just below the boundary the rounded value stays representable, so the
    // same statement clamps instead of refusing: the failure is specific to
    // the half-step that rounds onto 2^24, not to all large magnitudes.
    let clamped = compile_dsl(
        "search synth\nnoise(octaves: 16777215.4).write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect("a magnitude that rounds below 2^24 must clamp, not refuse");
    let RenderStep::Effect { params, .. } = &clamped.chains[0].steps[0] else {
        panic!("expected effect step");
    };
    assert_eq!(params["octaves"], ParamValue::Int(8));
    assert_eq!(clamped.diagnostics.len(), 1, "{:?}", clamped.diagnostics);
    assert_eq!(clamped.diagnostics[0].code, "S002");
    assert_eq!(clamped.diagnostics[0].severity, "warning");
}

#[test]
fn non_pipeline_effects_compile_as_starters_and_inline_starters() {
    for (namespace, func, expected_id, first_surface) in [
        ("mixer", "mashup", "mixer/mashup", Some("baseTex")),
        (
            "mixer",
            "channelCombine",
            "mixer/channelCombine",
            Some("rTex"),
        ),
        (
            "classicNoisedeck",
            "shapes3d",
            "classicNoisedeck/shapes3d",
            Some("tex"),
        ),
        ("render", "meshLoader", "render/meshLoader", None),
    ] {
        // Chain start with no arguments compiles as a starter.
        let start_src = format!("search {namespace}\n{func}().write(o0)\nrender(o0)\n");
        let start_plan = compile_dsl(&start_src, "<test>")
            .unwrap_or_else(|err| panic!("expected {expected_id} to start a chain: {err}"));
        let RenderStep::Effect {
            effect_id,
            inline_starter,
            surface_params,
            ..
        } = &start_plan.chains[0].steps[0]
        else {
            panic!("expected effect step for {expected_id}");
        };
        assert_eq!(effect_id, expected_id);
        assert!(!*inline_starter, "{expected_id} at chain start");
        assert!(
            surface_params.is_empty(),
            "{expected_id} at chain start should bind no surfaces"
        );

        // Inline on 2.x compiles as an inline starter and binds only the first unset surface.
        let inline_src =
            format!("search synth, {namespace}\nnoise().{func}().write(o0)\nrender(o0)\n");
        let inline_plan = compile_dsl(&inline_src, "<test>")
            .unwrap_or_else(|err| panic!("expected inline {expected_id} to compile on 2.x: {err}"));
        let RenderStep::Effect {
            effect_id,
            inline_starter,
            surface_params,
            ..
        } = &inline_plan.chains[0].steps[1]
        else {
            panic!("expected inline effect step for {expected_id}");
        };
        assert_eq!(effect_id, expected_id);
        assert!(
            *inline_starter,
            "inline {expected_id} must set inline_starter"
        );
        match first_surface {
            Some(name) => {
                assert_eq!(surface_params.len(), 1, "{expected_id}: {surface_params:?}");
                assert_eq!(surface_params.get(name), Some(&SurfaceBinding::Current));
            }
            None => assert!(
                surface_params.is_empty(),
                "{expected_id}: {surface_params:?}"
            ),
        }

        // Legacy shaders 1 rejects inline starters.
        let legacy_src = format!(
            "search synth, {namespace}\nshaders 1\nnoise().{func}().write(o0)\nrender(o0)\n"
        );
        let err = compile_dsl(&legacy_src, "<test>")
            .expect_err(&format!("shaders 1 must reject inline {expected_id}"));
        assert!(
            err.message.contains("must begin a chain"),
            "{expected_id} shaders 1 error: {}",
            err.message
        );
    }
}

#[test]
fn inline_starter_remap_binds_only_zone0_and_leaves_zone1_unbound() {
    let mut renderer = CpuRenderer::new().expect("renderer");
    let options = RenderOptions {
        width: 16,
        height: 16,
        seed: 1,
        time: 0.0,
        ..RenderOptions::default()
    };
    let remap_args = "\
        zoneCount: 2, \
        bgColor: #0000ff, \
        smoothEdge: 0, \
        zone0_count: 3, \
        zone0_v0: vec4(0, 0, 0.5, 0), \
        zone0_v1: vec4(0, 1, 0, 0), \
        zone1_count: 3, \
        zone1_v0: vec4(0.5, 0, 1, 0), \
        zone1_v1: vec4(1, 1, 0, 0)";
    let inline = renderer
        .render(
            &format!("search synth\nnoise(seed: 1).remap({remap_args}).write(o0)\nrender(o0)\n"),
            &options,
        )
        .expect("render inline remap");
    let explicit = renderer
        .render(
            &format!(
                "search synth\nnoise(seed: 1).write(o1)\nremap(zone0Tex: read(o1), {remap_args}).write(o0)\nrender(o0)\n"
            ),
            &options,
        )
        .expect("render explicit remap");
    let inline_px = inline.surface.to_rgba8();
    assert_eq!(
        inline_px,
        explicit.surface.to_rgba8(),
        "inline remap must bind only zone0Tex and leave zone1Tex unbound"
    );
    // Pixels strictly inside zone 1 (top-right triangle) must stay bgColor (#0000ff).
    let probe_row = 1usize;
    let zone1_probe = (probe_row * 16 + 14) * 4;
    assert_eq!(
        &inline_px[zone1_probe..zone1_probe + 4],
        &[0, 0, 255, 255],
        "unwired zone 1 must stay background blue"
    );
    // Pixels strictly inside zone 0 (top-left triangle) must render noise(), not bgColor.
    let zone0_probe = (probe_row * 16 + 1) * 4;
    assert_ne!(
        &inline_px[zone0_probe..zone0_probe + 4],
        &[0, 0, 255, 255],
        "zone 0 must receive the chained noise() image"
    );
}

#[test]
fn inline_starter_channel_combine_mashup_and_shapes3d_bind_only_first_unset_surface() {
    let mut renderer = CpuRenderer::new().expect("renderer");
    let options = RenderOptions {
        width: 16,
        height: 16,
        seed: 1,
        time: 0.0,
        ..RenderOptions::default()
    };

    // noise().channelCombine() binds only rTex, leaving gTex and bTex unbound.
    let inline_cc = renderer
        .render(
            "search synth, mixer\nnoise(seed: 1).channelCombine().write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render inline noise().channelCombine()");
    let explicit_cc = renderer
        .render(
            "search synth, mixer\nnoise(seed: 1).write(o1)\nchannelCombine(rTex: read(o1)).write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render explicit channelCombine(rTex: read(o1))");
    let cc_px = inline_cc.surface.to_rgba8();
    assert_eq!(cc_px, explicit_cc.surface.to_rgba8());
    assert!(
        cc_px.chunks_exact(4).all(|px| px[1] == 0 && px[2] == 0),
        "inline channelCombine must leave gTex and bTex unbound"
    );
    assert!(
        cc_px.chunks_exact(4).any(|px| px[0] > 0),
        "inline channelCombine must populate rTex from the chained image"
    );

    // Explicit `rTex: none` shifts the inline image to gTex only, leaving bTex unbound.
    let skipped_r = renderer
        .render(
            "search synth, mixer\nsolid(color: #ffffff).channelCombine(rTex: none).write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render inline channelCombine(rTex: none)");
    assert_eq!(&skipped_r.surface.to_rgba8()[0..4], &[0, 255, 0, 255]);

    // Inline mashup binds baseTex only and leaves layer0Tex unbound.
    let inline_mashup = renderer
        .render(
            "search synth, mixer\nsolid(color: #00ff00).write(o1)\nsolid(color: #ff0000).write(o2)\nread(o1).mashup(layer1Tex: read(o2), smoothness: 0).write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render inline mashup");
    let explicit_mashup = renderer
        .render(
            "search synth, mixer\nsolid(color: #00ff00).write(o1)\nsolid(color: #ff0000).write(o2)\nmashup(baseTex: read(o1), layer1Tex: read(o2), smoothness: 0).write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render explicit mashup");
    assert_eq!(
        inline_mashup.surface.to_rgba8(),
        explicit_mashup.surface.to_rgba8(),
        "inline mashup must bind only baseTex and leave layer0Tex unbound"
    );
    assert_eq!(&inline_mashup.surface.to_rgba8()[0..4], &[0, 255, 0, 255]);

    // Inline shapes3d binds tex to the chained image.
    let inline_shapes = renderer
        .render(
            "search synth, classicNoisedeck\nsolid(color: #ff0000).shapes3d().write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render inline shapes3d");
    let explicit_shapes = renderer
        .render(
            "search synth, classicNoisedeck\nsolid(color: #ff0000).write(o1)\nshapes3d(tex: read(o1)).write(o0)\nrender(o0)\n",
            &options,
        )
        .expect("render explicit shapes3d");
    assert_eq!(
        inline_shapes.surface.to_rgba8(),
        explicit_shapes.surface.to_rgba8(),
        "inline shapes3d must bind tex from the chained image"
    );
}

#[test]
fn write_metadata_is_limited_to_one_element_id() {
    for target in ["write(o0", "write3d(vol0, geo0"] {
        for suffix in ["", ", _id: \"one\""] {
            let src = format!("search synth\nnoise().{target}{suffix})\nrender(o0)\n");
            compile_dsl(&src, "<test>").unwrap();
        }
    }
    for (output, column) in [
        ("write(o0, _id: \"one\", _id: \"two\")", 29),
        ("write3d(vol0, geo0, _id: \"one\", _id: \"two\")", 39),
        ("write(o0, _seed: 2)", 17),
        ("write3d(vol0, geo0, _seed: 2)", 27),
        ("write(o0, _id: \"one\", _seed: 1)", 29),
        ("write3d(vol0, geo0, _id: \"one\", _seed: 1)", 39),
    ] {
        let src = format!("search synth\nnoise().{output}\nrender(o0)\n");
        let err = parse_dsl(&src, "<test>").expect_err(output);
        assert_eq!(
            err.message,
            format!("P002: Expect ')' at line 2 col {column}")
        );
        assert_eq!((err.line, err.column), (2, column));
        assert_eq!(src.as_bytes()[err.index], b',');
    }
}

#[test]
fn read_chains_in_effect_arguments_report_the_start_of_the_chain() {
    for (body, line, column) in [
        (
            "noise().write(o1).blendMode(blendTex: read(o1).invert()).write(o0)",
            2,
            39,
        ),
        (
            "noise(seed: 1).write(o1).blendMode(tex: read(o1).invert(), mode: screen).write(o0)",
            2,
            41,
        ),
        (
            "noise().write(o1).blendMode(read(o1).invert()).write(o0)",
            2,
            29,
        ),
        (
            "noise().write(o1).blendMode(blendTex: read3d(vol0, geo0).invert()).write(o0)",
            2,
            39,
        ),
        (
            "noise().write(o1).blendMode(blendTex: solid().read(o1).invert()).write(o0)",
            2,
            39,
        ),
        (
            "noise().write(o1)\nlet r = read(o1).invert()\nsolid().blendMode(blendTex: r).write(o0)",
            3,
            9,
        ),
        (
            "noise().write(o1).blendMode(blendTex:\n    read(o1).invert()).write(o0)",
            3,
            5,
        ),
    ] {
        let src = format!("search synth, filter, mixer\n{body}\nrender(o0)\n");
        let err = compile_dsl(&src, "<test>").expect_err(body);
        assert_eq!(
            err.message,
            "S001: Chain for argument 'blendTex' in blendMode() may contain only effect calls"
        );
        assert_eq!((err.line, err.column), (line, column), "{body}");
    }
    for body in [
        "read(o1).invert().write(o0)",
        "solid().blendMode(blendTex: read(o1)).write(o0)",
        "noise().blendMode(tex: read3d(vol0, geo0)).write(o0)",
        "solid().blendMode(blendTex: solid().invert()).write(o0)",
        "let r = read(o1)\nsolid().blendMode(blendTex: r).write(o0)",
    ] {
        let src = format!("search synth, filter, mixer\nnoise().write(o1)\n{body}\nrender(o0)\n");
        compile_dsl(&src, "<test>").unwrap();
    }
}

#[test]
fn s003_unassigned_read_diagnostic_carries_its_code_at_every_site() {
    // Every path that reports an unassigned read emits the same coded message:
    // a chain reading a later let, a bare `let` value naming a later let, a
    // `let` value naming nothing resolvable, and a `pick()` of an unknown name.
    for (label, src, line, column) in [
        (
            "chain reads a later let",
            "search synth\nnoise(scaleX: x).write(o0)\nlet x = 20\n",
            2,
            15,
        ),
        (
            "bare let names a later let",
            "search synth\nlet a = b\nlet b = 5\nnoise(scaleX: a).write(o0)\n",
            2,
            9,
        ),
        (
            "bare let names nothing",
            "search synth\nlet y = x\nnoise().write(o0)\n",
            2,
            9,
        ),
        (
            "pick of an unknown name",
            "search synth, filter, mixer\nlet k = pick(perlin, simplex)\nnoise(scaleX: k).write(o0)\n",
            2,
            1,
        ),
    ] {
        let err = compile_dsl(src, "<test>").unwrap_err();
        assert!(
            err.message.starts_with("S003: "),
            "{label}: unassigned read must carry the S003 code: {}",
            err.message
        );
        assert_eq!(
            (err.line, err.column),
            (line, column),
            "{label}: {}",
            err.message
        );
    }
    // A later let still resolves, so only the pending read reports S003.
    let plan = compile_dsl(
        "search synth\nlet a = b + 1\nlet b = 5\nnoise(scaleX: a).write(o0)\n",
        "<test>",
    )
    .expect("forward let reference resolves");
    assert!(plan.diagnostics.is_empty());
}
