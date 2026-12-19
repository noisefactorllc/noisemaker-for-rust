use std::collections::BTreeMap;

use noisemaker_cpu::{
    AutomationField, CompiledStatement, CpuRenderer, DslChainElement, DslValue, ParamValue,
    RenderOptions, RenderStep, SurfaceBinding, TokenKind, catalog::effect_catalog, compile_dsl,
    parse_dsl, tokenize_dsl,
};

fn first_call(ast: &noisemaker_cpu::DslProgram) -> &noisemaker_cpu::DslCall {
    let noisemaker_cpu::DslStatement::Chain(chain) = &ast.statements[0] else {
        panic!("expected a top-level chain");
    };
    match &chain.calls[0] {
        DslChainElement::Call(call) => call,
        DslChainElement::Subchain(_) => panic!("expected a top-level call"),
    }
}

#[test]
fn tokenizer_tracks_locations_comments_strings_and_numbers() {
    let tokens = tokenize_dsl(
        "  // first\n/* block */ let x = \"a\\nb\\t!\"; let y=.5e+2",
        "sample.dsl",
    )
    .unwrap();
    assert_eq!(tokens[0].lexeme, "let");
    assert_eq!(
        (tokens[0].line, tokens[0].column, tokens[0].index),
        (2, 13, 23)
    );
    let string = tokens
        .iter()
        .find(|token| token.kind == TokenKind::String)
        .unwrap();
    assert_eq!(string.lexeme, "\"a\\nb\\t!\"");
    assert_eq!(string.string_value.as_deref(), Some("a\nb\t!"));
    let number = tokens.iter().find(|token| token.lexeme == ".5e+2").unwrap();
    assert_eq!(number.number_value, Some(50.0));
    assert_eq!(tokens.last().unwrap().kind, TokenKind::Eof);
}

#[test]
fn tokenizer_failures_are_located_and_fail_closed() {
    for (source, message) in [
        ("@", "Unexpected character"),
        ("\"open", "Unterminated string"),
        ("/* open", "Unterminated block comment"),
        ("#12", "Colors must use"),
        ("1e+", "Invalid number"),
    ] {
        let error = tokenize_dsl(source, "bad.dsl").unwrap_err();
        assert_eq!(
            (
                error.source_name.as_str(),
                error.line,
                error.column,
                error.index
            ),
            ("bad.dsl", 1, 1, 0)
        );
        assert!(error.message.contains(message), "{source}: {error}");
        assert!(error.to_string().starts_with("bad.dsl:1:1:"));
    }
    assert!(
        tokenize_dsl("@", "bad.dsl")
            .unwrap_err()
            .message
            .contains("\"@\"")
    );
}

#[test]
fn parser_decodes_colors_and_composite_values() {
    let ast = parse_dsl(
        "search synth; solid(color:#f80).write(o0); render(o0)",
        "color.dsl",
    )
    .unwrap();
    let color = &first_call(&ast).args[0].value;
    let DslValue::Array { values, .. } = color else {
        panic!("expected color array")
    };
    assert_eq!(
        values,
        &[
            DslValue::Number(1.0),
            DslValue::Number(136.0 / 255.0),
            DslValue::Number(0.0),
        ]
    );
    for (literal, expected) in [
        (
            "#112233",
            vec![
                0x11 as f64 / 255.0,
                0x22 as f64 / 255.0,
                0x33 as f64 / 255.0,
            ],
        ),
        (
            "#11223344",
            vec![
                0x11 as f64 / 255.0,
                0x22 as f64 / 255.0,
                0x33 as f64 / 255.0,
                0x44 as f64 / 255.0,
            ],
        ),
    ] {
        let ast = parse_dsl(
            &format!("search synth solid(color:{literal}).write(o0)"),
            "color.dsl",
        )
        .unwrap();
        let DslValue::Array { values, .. } = &first_call(&ast).args[0].value else {
            panic!("expected color array")
        };
        assert_eq!(
            values,
            &expected
                .into_iter()
                .map(DslValue::Number)
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn compiler_normalizes_catalog_hex_color_defaults_like_supplied_colors() {
    let plan = compile_dsl(
        "search synth,filter; solid().text().write(o0)",
        "default-color.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &plan.chain(0).steps[1] else {
        panic!("expected text effect")
    };
    assert_eq!(params["color"], ParamValue::Vector(vec![1.0, 1.0, 1.0]));
}

#[test]
fn parser_preserves_search_order_render_namespace_and_optional_semicolons() {
    let ast = parse_dsl(
        "search mixer, render, synth\nsolid().write(o0)\nrender(o0)",
        "order.dsl",
    )
    .unwrap();
    assert_eq!(ast.search, ["mixer", "render", "synth"]);
    assert_eq!(ast.render.as_ref().unwrap().name, "o0");
    let error = parse_dsl(
        "search synth; solid().write(o0); render(o0); render(o1)",
        "dup.dsl",
    )
    .unwrap_err();
    assert!(error.message.contains("only declare one render"));
    let late_search = parse_dsl("solid().write(o0); search synth", "late-search.dsl").unwrap_err();
    assert_eq!((late_search.line, late_search.column), (1, 20));
    assert!(
        late_search
            .message
            .contains("Expected effect or IO function name")
    );
}

#[test]
fn parser_accepts_mixed_arguments_and_tracks_the_call_mode() {
    let mixed = compile_dsl(
        "search synth\nnoise(4, seed: 2).write(o0)\nrender(o0)",
        "mixed.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &mixed.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    assert_eq!(params["type"], ParamValue::Int(4));
    assert_eq!(params["seed"], ParamValue::Int(2));
    let positional = parse_dsl("search synth; solid(#fff, .5).write(o0)", "ok.dsl").unwrap();
    assert_eq!(
        first_call(&positional).arg_mode.as_deref(),
        Some("positional")
    );
}

#[test]
fn parser_builds_precedence_unary_arrays_vectors_booleans_and_enum_paths() {
    let ast = parse_dsl(
        "search synth; let x = -1 + 2 * (3 + 4); test([true, \"x\"], vec3(1,2,3), Mode.multiply).write(o0)",
        "values.dsl",
    )
    .unwrap();
    // Upstream's parser folds arithmetic at parse time (GAP-060), so the
    // binding holds the folded number instead of a binary node.
    assert!(matches!(ast.bindings[0].value, DslValue::Number(value) if value == 13.0));
    let args = &first_call(&ast).args;
    assert!(matches!(args[0].value, DslValue::Array { .. }));
    assert!(matches!(args[1].value, DslValue::Vector { width: 3, .. }));
    assert!(
        matches!(args[2].value, DslValue::Identifier { ref name, .. } if name == "Mode.multiply")
    );
}

#[test]
fn read_value_forms_reduce_to_surface_and_bad_name_is_rejected() {
    for expression in ["o3", "(read(o3))", "(read(surface:o3))", "(read(tex:o3))"] {
        let ast = parse_dsl(
            &format!("search mixer; let x={expression}; read(o0).blendMode(tex:x).write(o1)"),
            "read.dsl",
        )
        .unwrap();
        assert!(
            matches!(ast.bindings[0].value, DslValue::Surface(ref surface) if surface.name == "o3")
        );
    }
    let error = parse_dsl(
        "search mixer; let x=(read(image:o3)); read(o0).blendMode(tex:x).write(o1)",
        "read.dsl",
    )
    .unwrap_err();
    assert!(error.message.contains("must be named"));
}

#[test]
fn surfaces_are_exactly_o0_through_o7() {
    for surface in ["o0", "o7"] {
        parse_dsl(
            &format!("search synth; solid().write({surface})"),
            "surface.dsl",
        )
        .unwrap();
    }
    for surface in ["o8", "o9", "o01", "o123"] {
        let error = parse_dsl(
            &format!("search synth; solid().write({surface})"),
            "surface.dsl",
        )
        .unwrap_err();
        assert!(
            error.message.contains("o0 through o7"),
            "{surface}: {error}"
        );
    }
}

fn effect_step(source: &str) -> RenderStep {
    compile_dsl(source, "compile.dsl")
        .unwrap()
        .chains()
        .into_iter()
        .flat_map(|chain| chain.steps.clone())
        .find(|step| matches!(step, RenderStep::Effect { .. }))
        .unwrap()
}

#[test]
fn compiler_requires_search_resolves_in_order_and_reports_unknown_effects() {
    let missing = compile_dsl("solid().write(o0)", "missing.dsl").unwrap_err();
    assert!(missing.message.contains("Missing required search"));
    let step = effect_step("search synth, classicNoisedeck; noise().write(o0)");
    assert!(matches!(step, RenderStep::Effect { ref effect_id, .. } if effect_id == "synth/noise"));
    let unknown =
        compile_dsl("search synth, filter; notReal().write(o0)", "unknown.dsl").unwrap_err();
    assert!(unknown.message.contains("notReal") && unknown.message.contains("synth, filter"));
}

#[test]
fn compiler_evaluates_values_and_partial_bindings_in_declaration_order() {
    let expanded = compile_dsl(
        "search synth; solid(color:#369, alpha:.5).write(o0)",
        "expanded.dsl",
    )
    .unwrap();
    let partial = compile_dsl(
        "search synth; let a=.25*2; let base=solid(color:#369); base(alpha:a).write(o0)",
        "partial.dsl",
    )
    .unwrap();
    let [
        RenderStep::Effect {
            params: expanded_params,
            ..
        },
        _,
    ] = &expanded.chain(0).steps[..]
    else {
        panic!("expanded shape")
    };
    let [
        RenderStep::Effect {
            params: partial_params,
            ..
        },
        _,
    ] = &partial.chain(0).steps[..]
    else {
        panic!("partial shape")
    };
    assert_eq!(expanded_params, partial_params);
    // Statement order (upstream 9cc041d0): a later `let` of the same name
    // reassigns it for later statements, so a duplicate name is not an error.
    let reassigned = compile_dsl(
        "search synth; let x=1; let x=2; solid(color:vec3(x,0,0)).write(o0)",
        "reassign.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &reassigned.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    assert_eq!(params["color"], ParamValue::Vector(vec![2.0, 0.0, 0.0]));
    for source in [
        "search synth; let x=1; x().write(o0)",
        "search synth; let p=solid(); solid(color:p).write(o0)",
    ] {
        assert!(compile_dsl(source, "binding.dsl").is_err(), "{source}");
    }
    let forward = compile_dsl(
        "search synth; let first=later; let later=1; solid(color:first).write(o0)",
        "forward.dsl",
    );
    assert!(forward.is_err());
}

#[test]
fn compiler_merges_named_and_positional_partials_by_slot() {
    let named =
        effect_step("search synth; let p=solid(color:#f00, alpha:.25); p(alpha:.75).write(o0)");
    assert!(
        matches!(named, RenderStep::Effect { ref params, ref explicit_params, .. }
        if params["alpha"] == ParamValue::Float(0.75)
        && explicit_params == &["color", "alpha"])
    );
    let positional = effect_step("search synth; let p=solid(#f00); p(.5).write(o0)");
    assert!(matches!(positional, RenderStep::Effect { ref params, .. }
        if params["color"] == ParamValue::Vector(vec![1.0,0.0,0.0])
        && params["alpha"] == ParamValue::Float(0.5)));
    let overridden = effect_step("search synth; let p=solid(color:#f00); p(.5).write(o0)");
    assert!(
        matches!(overridden, RenderStep::Effect { ref params, ref explicit_params, .. }
        if params["color"] == ParamValue::Vector(vec![1.0, 0.0, 0.0]) && explicit_params.as_slice() == ["color"])
    );
    let empty_stored =
        effect_step("search synth; let p=solid(); p(color:#0f0, alpha:.5).write(o0)");
    assert!(matches!(empty_stored, RenderStep::Effect { ref params, .. }
        if params["color"] == ParamValue::Vector(vec![0.0,1.0,0.0])
        && params["alpha"] == ParamValue::Float(0.5)));
    let empty_invocation =
        effect_step("search synth; let p=solid(color:#00f, alpha:.25); p().write(o0)");
    assert!(
        matches!(empty_invocation, RenderStep::Effect { ref params, .. }
        if params["color"] == ParamValue::Vector(vec![0.0,0.0,1.0])
        && params["alpha"] == ParamValue::Float(0.25))
    );
}

#[test]
fn compiler_uses_canonical_positional_order_and_rejects_aliases() {
    let solid = effect_step("search synth; solid(#123456, .5).write(o0)");
    assert!(matches!(solid, RenderStep::Effect { ref params, .. }
        if params["color"] == ParamValue::Vector(vec![0x12 as f32/255.0,0x34 as f32/255.0,0x56 as f32/255.0])
        && params["alpha"] == ParamValue::Float(0.5)));
    let noise = effect_step("search synth; noise(scaleX:20, scaleY:30, type:linear).write(o0)");
    assert!(
        matches!(noise, RenderStep::Effect { ref params, ref explicit_params, .. }
        if params["scaleX"] == ParamValue::Float(20.0)
        && params["scaleY"] == ParamValue::Float(30.0)
        && params["type"] == ParamValue::Int(1)
        && explicit_params == &["scaleX", "scaleY", "type"])
    );
    let osc = effect_step("search synth; osc2d(freq:25).write(o0)");
    assert!(matches!(osc, RenderStep::Effect { ref params, .. }
        if params["freq"] == ParamValue::Int(25)));
    let error = compile_dsl(
        "search synth; noise(noiseType:linear).write(o0)",
        "retired-alias.dsl",
    )
    .unwrap_err();
    assert!(
        error.message.contains("Unknown parameter \"noiseType\""),
        "unexpected error: {error}"
    );
}

#[test]
fn compiler_strictly_coerces_enums_bools_colors_vectors_ranges_and_finiteness() {
    let valid =
        effect_step("search synth; noise(type:Noise.linear, ridges:true, scaleX:25).write(o0)");
    assert!(matches!(valid, RenderStep::Effect { ref params, .. }
        if params["type"] == ParamValue::Int(1)
        && params["ridges"] == ParamValue::Bool(true)));
    for source in [
        "search synth; noise(scaleX:0).write(o0)",
        "search synth; noise(octaves:1.5).write(o0)",
        "search synth; solid(alpha:2).write(o0)",
        "search synth; solid(nope:1).write(o0)",
    ] {
        assert!(compile_dsl(source, "strict.dsl").is_err(), "{source}");
    }
    // A non-finite numeric result and a vector constructor on a color
    // parameter report S002 and take the declared default instead of failing.
    for (source, effect_id, param, expected) in [
        (
            "search synth; noise(scaleX:1/0).write(o0)",
            "synth/noise",
            "scaleX",
            75.0,
        ),
        (
            "search synth; solid(color:vec2(1,0)).write(o0)",
            "synth/solid",
            "color",
            0.0,
        ),
    ] {
        let plan = compile_dsl(source, "strict.dsl").unwrap();
        assert_eq!(
            plan.diagnostics
                .iter()
                .map(|entry| entry.code)
                .collect::<Vec<_>>(),
            ["S002"],
            "{source}"
        );
        let value = nonfinite_param(source, effect_id, param);
        if param == "color" {
            assert!(
                matches!(value, ParamValue::Vector(ref lanes) if lanes.len() >= 3),
                "{source}: {value:?}"
            );
        } else {
            assert_eq!(value, ParamValue::Float(expected), "{source}");
        }
    }
}

#[test]
fn compiler_rejects_finite_f64_that_overflows_the_f32_parameter_boundary() {
    let error = compile_dsl(
        "search filter; read(o0).palette(rotation:1e100).write(o1)",
        "f32-overflow.dsl",
    )
    .unwrap_err();
    assert!(error.message.contains("representable as a finite f32"));
}

#[test]
fn compiler_separates_surface_edges_and_accepts_surface_value_forms() {
    for value in ["o1", "read(o1)"] {
        let step = effect_step(&format!(
            "search mixer; read(o0).blendMode(tex:{value}, mode:multiply).write(o2)"
        ));
        assert!(
            matches!(step, RenderStep::Effect { ref surface_params, ref params, .. }
            if surface_params["tex"] == SurfaceBinding::Surface("o1".into())
            && !params.contains_key("tex"))
        );
    }
    let none = effect_step("search mixer; read(o0).blendMode(tex:none).write(o2)");
    assert!(
        matches!(none, RenderStep::Effect { ref surface_params, .. } if surface_params.is_empty())
    );
    let current = effect_step("search mixer; read(o0).blendMode(tex:inputTex).write(o2)");
    assert!(
        matches!(current, RenderStep::Effect { ref surface_params, .. }
        if surface_params["tex"] == SurfaceBinding::Current)
    );
}

#[test]
fn compiler_enforces_image_chain_and_render_target_rules() {
    compile_dsl(
        "search synth,filter; solid().invert().write(o0)",
        "image.dsl",
    )
    .unwrap();
    for source in [
        "search synth; solid()",
        "search filter; invert().write(o0)",
        "search synth; read(o0).solid().write(o1)",
        "search synth; write(o0)",
        "search synth; solid(); render(o0)",
    ] {
        assert!(compile_dsl(source, "chain.dsl").is_err(), "{source}");
    }
    let plan = compile_dsl(
        "search synth; solid(color:#f00).write(o0); solid(color:#0f0).write(o1)",
        "render.dsl",
    )
    .unwrap();
    assert_eq!(plan.render_surface.as_deref(), Some("o1"));
    let explicit = compile_dsl(
        "search synth; solid().write(o0); solid().write(o1); render(o0)",
        "render.dsl",
    )
    .unwrap();
    assert_eq!(explicit.render_surface.as_deref(), Some("o0"));
    assert!(compile_dsl("search synth", "empty.dsl").is_err());
    let unwritten = compile_dsl("search synth; render(o7)", "unwritten.dsl").unwrap();
    assert_eq!(unwritten.render_surface.as_deref(), Some("o7"));
}

#[test]
fn compiler_allows_surface_only_mixer_to_begin_a_chain() {
    let plan = compile_dsl(
        "search mixer; channelCombine(rTex:o0, gTex:o1, bTex:o2).write(o3)",
        "surface-only.dsl",
    )
    .unwrap();
    let RenderStep::Effect { surface_params, .. } = &plan.chain(0).steps[0] else {
        panic!("expected surface-only mixer")
    };
    assert_eq!(surface_params.len(), 3);
    assert_eq!(surface_params["rTex"], SurfaceBinding::Surface("o0".into()));
    // These passes start without inputTex. Their optional samplers may
    // remain unbound, as in the project's authored cellNoise and shapes3d cases.
    for source in [
        "search mixer; channelCombine().write(o3)",
        "search classicNoisedeck; cellNoise(colorMode:palette).write(o0)",
        "search classicNoisedeck; shapes3d(colorMode:depth,spin:30,flip:20).write(o0)",
    ] {
        let step = effect_step(source);
        assert!(
            matches!(step, RenderStep::Effect { surface_params, .. } if surface_params.is_empty()),
            "{source}"
        );
    }
    // External-input mesh effects begin a chain with no surface binding: their
    // pass inputs are host-fed data textures, not surface parameters.
    compile_dsl("search render; meshLoader().write(o0)", "mesh-loader.dsl").unwrap();
}

#[test]
fn compiler_validates_volume_and_loop_domains_without_executing_them() {
    compile_dsl(
        "search synth3d,filter3d,render; noise3d().flow3d().render3d().write(o0)",
        "volume.dsl",
    )
    .unwrap();
    compile_dsl(
        "search synth,render; solid().loopBegin().loopEnd().write(o0)",
        "loop.dsl",
    )
    .unwrap();
    for source in [
        "search filter3d,render; flow3d().render3d().write(o0)",
        "search synth,render; solid().render3d().write(o0)",
        "search synth3d; noise3d().write(o0)",
        "search synth,render; solid().loopEnd().write(o0)",
        "search synth,render; solid().loopBegin().loopBegin().loopEnd().write(o0)",
        "search synth,render; solid().loopBegin().write(o0)",
    ] {
        assert!(compile_dsl(source, "domain.dsl").is_err(), "{source}");
    }
}

// --- GAP-038: float parameter choice names -----------------------------------

// Each program sets `rotation` on one of the five effects with inline float
// choices (none: 0, fwd: 1, back: -1). `%` is replaced with the rotation value.
const FLOAT_CHOICE_PROGRAMS: [(&str, &str); 5] = [
    (
        "filter/palette",
        "search filter, synth\nnoise(seed: 1, ridges: true).palette(rotation: %).write(o0)\nrender(o0)\n",
    ),
    (
        "filter/historicPalette",
        "search filter, synth\nnoise(seed: 1, ridges: true, colorMode: mono).historicPalette(rotation: %).write(o0)\nrender(o0)\n",
    ),
    (
        "filter/tetraColorArray",
        "search filter, synth\nnoise(seed: 1).tetraColorArray(smoothness: 0, rotation: %).write(o0)\nrender(o0)\n",
    ),
    (
        "filter/tetraCosine",
        "search filter, synth\nnoise(seed: 1).tetraCosine(rotation: %).write(o0)\nrender(o0)\n",
    ),
    (
        "filter3d/palette3d",
        "search synth3d, filter3d, render\nnoise3d(seed: 3, volumeSize: 8).palette3d(rotation: %).render3d().write(o0)\nrender(o0)\n",
    ),
];

#[test]
fn float_choice_names_compile_to_their_numeric_choice_values() {
    let catalog = effect_catalog().unwrap();
    let mut float_choice_params = Vec::new();
    for (effect_id, definition) in &catalog.effects {
        for (name, spec) in &definition.params {
            if spec.parameter_type == "float" && spec.metadata.contains_key("choices") {
                float_choice_params.push((effect_id.clone(), name.clone(), spec));
            }
        }
    }
    assert_eq!(float_choice_params.len(), 5);
    for (effect_id, name, spec) in &float_choice_params {
        assert_eq!(name, "rotation");
        let choices = spec.metadata["choices"].as_object().unwrap();
        assert_eq!(
            choices
                .iter()
                .map(|(key, value)| (key.as_str(), value.as_f64()))
                .collect::<BTreeMap<_, _>>(),
            BTreeMap::from([
                ("none", Some(0.0)),
                ("fwd", Some(1.0)),
                ("back", Some(-1.0))
            ])
        );
        let program = FLOAT_CHOICE_PROGRAMS
            .iter()
            .find(|(id, _)| id == effect_id)
            .unwrap()
            .1;
        for (choice, value) in choices {
            if value.is_null() {
                continue;
            }
            let plan = compile_dsl(&program.replace('%', choice), "choices.dsl").unwrap();
            let RenderStep::Effect { params, .. } = &plan.chain(0).steps[1] else {
                panic!("expected the {} effect step", effect_id);
            };
            let ParamValue::Float(resolved) = params[name] else {
                panic!("expected a float param for {effect_id}");
            };
            assert_eq!(
                f64::from(resolved),
                value.as_f64().unwrap(),
                "{effect_id}: {choice}"
            );
        }
    }
}

#[test]
fn a_name_that_is_not_a_float_choice_fails_and_names_the_parameter() {
    for (_, program) in FLOAT_CHOICE_PROGRAMS {
        let error = compile_dsl(&program.replace('%', "wobble"), "choices.dsl").unwrap_err();
        assert!(error.message.contains("rotation"), "{}", error.message);
    }
}

#[test]
fn a_named_palette_compiles_to_its_numeric_choice_value() {
    let catalog = effect_catalog().unwrap();
    let spec = &catalog.effects["classicNoisedeck/cellNoise"].params["palette"];
    let choices = spec.metadata["choices"].as_object().unwrap();
    let expected = choices["fiveG"].as_i64().unwrap();
    let plan = compile_dsl(
        "search synth, classicNoisedeck; solid(color: #58c).cellNoise(palette: fiveG).write(o0)",
        "palette.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &plan.chain(0).steps[1] else {
        panic!("expected the cellNoise effect step");
    };
    let resolved = match &params["palette"] {
        ParamValue::Int(value) => i64::from(*value),
        ParamValue::Float(value) => f64::from(*value) as i64,
        other => panic!("expected a numeric palette value, got {other:?}"),
    };
    assert_eq!(resolved, expected);
}

// --- GAP-044: midi() and audio() real-time input -------------------------------

// MIDI and audio input are unsupported in CPU ports. Their value calls warn and
// resolve to nothing: the consumer parameter keeps its declared offline default,
// and no live automation value reaches the renderer.
#[test]
fn midi_and_audio_calls_compile_but_leave_the_offline_parameter_default() {
    let baseline = compile_dsl(
        "search synth\nnoise(seed: 1).write(o0)\nrender(o0)\n",
        "baseline.dsl",
    )
    .unwrap();
    let RenderStep::Effect {
        params: baseline_params,
        ..
    } = &baseline.chain(0).steps[0]
    else {
        panic!("expected an effect step");
    };
    for call in [
        "midi(channel: 1, min: 0.8)",
        "audio(band: audioBand.low, min: 0.8)",
    ] {
        for source in [
            format!("search synth\nnoise(seed: 1, scaleX: {call}).write(o0)\nrender(o0)\n"),
            format!("search synth\nlet rate = {call}\nnoise(scaleX: rate).write(o0)\nrender(o0)\n"),
        ] {
            let plan = compile_dsl(&source, "midi.dsl").unwrap();
            let RenderStep::Effect { params, .. } = &plan.chain(0).steps[0] else {
                panic!("expected an effect step for {call}");
            };
            assert_eq!(params["scaleX"], baseline_params["scaleX"], "{call}");
            assert!(
                !matches!(params["scaleX"], ParamValue::Automation(_)),
                "{call} must not create live automation"
            );
        }
    }
}

// An audio() field of an osc() warns and takes the field's fallback, so the
// oscillator itself still compiles to a live automation value.
#[test]
fn unsupported_input_inside_oscillator_fields_takes_the_field_fallback() {
    let plan = compile_dsl(
        "search synth\nnoise(scaleX: osc(type: sine, speed: audio(band: low))).write(o0)\nrender(o0)\n",
        "osc-field.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &plan.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    let ParamValue::Automation(noisemaker_cpu::AutomationValue::Oscillator {
        osc_type, speed, ..
    }) = &params["scaleX"]
    else {
        panic!("expected an oscillator automation value");
    };
    assert_eq!(*osc_type, 0);
    assert_eq!(speed, &AutomationField::Number(1.0));
}

// --- upstream 9cc041d0: statement-order lets ----------------------------------

// A chain sees only the lets declared at or before its own statement index, a
// later let of the same name reassigns it for later statements, and reading a
// pending name reports S003. Lets may still refer to each other in any order.
#[test]
fn a_chain_uses_the_latest_let_declared_before_it_and_reassignment_is_allowed() {
    let plan = compile_dsl(
        "search synth\nlet x = 10\nnoise(scaleX: x).write(o0)\nlet x = 90\nnoise(scaleX: x).write(o1)\n",
        "let-order.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params: first, .. } = &plan.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    let RenderStep::Effect { params: second, .. } = &plan.chain(1).steps[0] else {
        panic!("expected an effect step");
    };
    assert_eq!(first["scaleX"], ParamValue::Float(10.0));
    assert_eq!(second["scaleX"], ParamValue::Float(90.0));
}

#[test]
fn a_chain_reading_a_let_declared_by_a_later_statement_reports_s003() {
    let error = compile_dsl(
        "search synth\nnoise(scaleX: x).write(o0)\nlet x = 20\n",
        "let-order.dsl",
    )
    .unwrap_err();
    assert!(
        error
            .message
            .contains("Variable used before assignment: 'x'")
    );
}

#[test]
fn a_let_may_reference_a_later_let_inside_its_value_expression() {
    let plan = compile_dsl(
        "search synth\nlet a = osc(type: oscKind.sine, speed: b)\nlet b = 5\nnoise(scaleX: a).write(o0)\n",
        "let-order.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &plan.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    // Arithmetic no longer resolves let names at parse time, so the value
    // expression carries the reference through an automation value instead.
    let ParamValue::Automation(noisemaker_cpu::AutomationValue::Oscillator { speed, .. }) =
        &params["scaleX"]
    else {
        panic!("expected an oscillator automation value");
    };
    assert_eq!(*speed, AutomationField::Number(5.0));
}

#[test]
fn a_bare_identifier_naming_a_later_let_reports_s003_at_declaration() {
    let error = compile_dsl(
        "search synth\nlet a = b\nlet b = 5\nnoise(scaleX: a).write(o0)\n",
        "let-order.dsl",
    )
    .unwrap_err();
    assert!(
        error
            .message
            .contains("Variable used before assignment: 'b'")
    );
}

#[test]
fn a_value_call_may_reference_a_later_let_in_its_arguments() {
    let plan = compile_dsl(
        "search synth\nlet outer = osc(type: oscKind.sine, speed: inner)\nlet inner = osc(type: oscKind.tri, speed: 2)\nnoise(scaleX: outer).write(o0)\n",
        "let-order.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &plan.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    let ParamValue::Automation(noisemaker_cpu::AutomationValue::Oscillator {
        osc_type, speed, ..
    }) = &params["scaleX"]
    else {
        panic!("expected an oscillator automation value");
    };
    assert_eq!(*osc_type, 0);
    let AutomationField::Ref(nested) = speed else {
        panic!("expected a nested oscillator in the speed field");
    };
    let noisemaker_cpu::AutomationValue::Oscillator {
        osc_type: nested_type,
        speed: nested_speed,
        ..
    } = nested.as_ref();
    assert_eq!(*nested_type, 1);
    assert_eq!(nested_speed, &AutomationField::Number(2.0));
}

#[test]
fn a_cyclic_let_set_fails_with_a_cycle_report() {
    let error = compile_dsl(
        "search synth\nlet a = osc(type: oscKind.sine, speed: b)\nlet b = osc(type: oscKind.tri, speed: a)\nnoise(scaleX: a).write(o0)\n",
        "let-order.dsl",
    )
    .unwrap_err();
    assert!(
        error
            .message
            .contains("Automation cycle detected: a -> b -> a")
    );
}

#[test]
fn a_let_whose_bare_identifier_names_nothing_resolvable_reports_s003_at_declaration() {
    let error = compile_dsl(
        "search synth\nlet y = x\nnoise().write(o0)\n",
        "let-order.dsl",
    )
    .unwrap_err();
    assert!(
        error
            .message
            .contains("Variable used before assignment: 'x'")
    );
}

#[test]
fn arithmetic_refuses_let_names_and_non_numeric_operands_while_literal_arithmetic_compiles() {
    for body in [
        "let n = 2\nnoise(scaleX: n + 1).write(o0)",
        "let n = 2\nlet m = n + 1\nnoise(scaleX: m).write(o0)",
        "let n = 2\nnoise(scaleX: 1 + n).write(o0)",
        "let n = 2\nnoise(scaleX: -n).write(o0)",
        "noise(scaleX: true + 1).write(o0)",
    ] {
        let error = compile_dsl(
            &format!("search synth, filter\n{body}\nrender(o0)"),
            "arithmetic.dsl",
        )
        .unwrap_err();
        assert!(error.message.contains("Expected number"), "{body}");
    }

    for (body, expected) in [
        (
            "search synth\nnoise(scaleX: 2 + 1).write(o0)\nrender(o0)",
            3.0,
        ),
        (
            "search synth\nlet m = 2 * 3 - 1\nnoise(scaleX: m).write(o0)\nrender(o0)",
            5.0,
        ),
        (
            "search synth\nlet n = 2\nnoise(scaleX: +n).write(o0)\nrender(o0)",
            2.0,
        ),
    ] {
        let plan = compile_dsl(body, "arithmetic.dsl").unwrap();
        let RenderStep::Effect { params, .. } = &plan.chain(0).steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(params["scaleX"], ParamValue::Float(expected), "{body}");
    }
}

fn cycle_program(body: &str) -> String {
    format!("search synth, filter, mixer\n{body}\nnoise().write(o0)\nrender(o0)\n")
}

#[test]
fn partial_and_call_lets_refuse_declaration_time_self_references_and_indirect_cycles() {
    let cyclic = [
        ("let a = pick(noise(scaleX: a), solid())", "a -> a"),
        ("let a = pick(noise(scaleX: a).tint(), solid())", "a -> a"),
        ("let a = pick(solid(), noise(scaleX: a))", "a -> a"),
        (
            "let a = 3\nlet a = pick(noise(scaleX: a), solid())",
            "a -> a",
        ),
        (
            "let a = #ff0000\nlet a = pick(noise(scaleX: a), solid())",
            "a -> a",
        ),
        ("let a = noise(scaleX: a)", "a -> a"),
        ("let a = 3\nlet a = noise(scaleX: a)", "a -> a"),
        ("let a = noise(scaleX: 2)\nlet a = a(scaleY: a)", "a -> a"),
        (
            "let a = pick(noise().tint(color: vec3(a, 1, 1)), solid())",
            "a -> a",
        ),
        (
            "let a = pick(noise(scaleX: osc(min: a)), solid())",
            "a -> a",
        ),
        (
            "let a = pick(noise(scaleX: midi(1, min: a)), solid())",
            "a -> a",
        ),
        (
            "let a = pick(noise(scaleX: audio(a, band: 0)), solid())",
            "a -> a",
        ),
        ("let a = pick(noise(scaleX: pick(a, 2)), solid())", "a -> a"),
        (
            "let x = noise\nlet a = pick(x(scaleX: a), solid())",
            "a -> a",
        ),
        (
            "let b = noise(scaleX: a)\nlet a = pick(b, solid())",
            "a -> b -> a",
        ),
        (
            "let b = noise(scaleX: a)\nlet a = pick(solid().blendMode(tex: b), solid())",
            "a -> b -> a",
        ),
        (
            "let b = osc(min: a)\nlet a = pick(noise(scaleX: b), solid())",
            "a -> b -> a",
        ),
        (
            "let b = vec3(a, 1, 1)\nlet a = pick(noise().tint(color: b), solid())",
            "a -> b -> a",
        ),
        (
            "let b = noise(scaleX: a)\nlet c = b(scaleY: 2)\nlet a = pick(c, solid())",
            "a -> c -> a",
        ),
        (
            "let b = noise(scaleX: a)\nlet c = b\nlet a = pick(c, solid())",
            "a -> c -> a",
        ),
        (
            "let b = noise(scaleX: a)\nlet c = noise(scaleX: b)\nlet a = pick(c, solid())",
            "a -> c -> a",
        ),
        (
            "let a = pick(noise(scaleX: b), solid())\nlet b = noise(scaleX: c)\nlet c = noise(scaleX: a)",
            "c -> a -> b -> c",
        ),
        (
            "noise().write(o0)\nlet a = pick(noise(scaleX: a), solid())",
            "a -> a",
        ),
    ];
    for (body, cycle) in cyclic {
        let error = compile_dsl(&cycle_program(body), "cycles.dsl").unwrap_err();
        assert_eq!(error.code, Some("S001"), "{body}");
        assert!(
            error
                .message
                .contains(&format!("Automation cycle detected: {cycle}")),
            "{body}: {}",
            error.message
        );
    }
}

#[test]
fn non_cyclic_partial_lets_shadowed_rebindings_overridden_kwargs_and_array_literals_stay_accepted()
{
    let accepted = [
        "let a = pick(noise(scaleX: 3), solid())",
        "let a = pick(noise(scaleX: 3).tint(), solid())",
        "let a = pick(noise(scaleX: a, scaleX: 3), solid())",
        "let a = pick(noise().tint(color: [a, 1, 1]), solid())",
        "let b = blendMode(tex: noise(scaleX: a))\nlet a = pick(solid().b(), solid())",
        "let a = noise(scaleX: 2)\nlet a = a(scaleY: 4)",
        "let a = 1\nlet b = noise(scaleX: a)\nlet a = pick(b, solid())",
        "let a = #ff0000\nlet b = noise(scaleX: a)\nlet c = b(scaleY: 2)\nlet a = pick(c, solid())",
        "let b = noise(scaleX: a)\nlet c = b(scaleX: 3)\nlet a = pick(c, solid())",
        "let b = noise(scaleX: a)\nlet a = 1\nlet c = b\nlet a = pick(c, solid())",
        "let a = pick(noise().subchain() { .tint(amount: a) }, solid())",
    ];
    for body in accepted {
        if let Err(error) = compile_dsl(&cycle_program(body), "cycles.dsl") {
            panic!("{body}: {error}");
        }
    }
}

// --- GAP-045: subchain blocks -------------------------------------------------

fn step_ids(plan: &noisemaker_cpu::RenderPlan) -> Vec<String> {
    plan.chains()
        .into_iter()
        .flat_map(|chain| &chain.steps)
        .map(|step| match step {
            RenderStep::Read { .. } => "read".into(),
            RenderStep::Write { .. } => "write".into(),
            RenderStep::Read3d { .. } => "read3d".into(),
            RenderStep::Write3d { .. } => "write3d".into(),
            RenderStep::Effect { effect_id, .. } => effect_id.clone(),
        })
        .collect()
}

#[test]
fn a_subchain_block_compiles_to_the_steps_of_its_flattened_chain() {
    let flat = "search synth, filter\nnoise(seed: 1).invert().posterize(levels: 4).write(o0)\nrender(o0)\n";
    // Each accepted program renders the same bytes as FLAT (renderer test).
    let accepted = [
        "search synth, filter\nnoise(seed: 1).subchain(name: \"look\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain(\"look\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain(id: \"sc1\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain(name: \"look\", id: \"sc1\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain() { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        // Two blocks in one chain, and a block between ordinary elements.
        "search synth, filter\nnoise(seed: 1).subchain(name: \"a\") { .invert() }.subchain(name: \"b\") { .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).invert().subchain() { .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        // The text that the pinned authority unparser writes for the first program.
        "search synth, filter\n\nnoise()\n  .subchain(name: \"look\") {\n    .invert()\n    .posterize(levels: 4)\n  }\n  .write(o0)\n\nrender(o0)",
        // Comments between body elements.
        "search synth, filter\nnoise(seed: 1)\n  .subchain(name: \"look\") {\n    // grade\n    .invert()\n    /* steps */ .posterize(levels: 4)\n  }\n  .write(o0)\nrender(o0)\n",
        // Upstream reports these subchain arguments as warnings (P008, P009, P010)
        // and accepts the program: an unknown key, a duplicate key, a missing
        // comma and a trailing comma.
        "search synth, filter\nnoise(seed: 1).subchain(name: \"look\", color: \"red\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain(name: \"a\", name: \"b\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain(name: \"a\" id: \"b\") { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise(seed: 1).subchain(name: \"a\",) { .invert() .posterize(levels: 4) }.write(o0)\nrender(o0)\n",
    ];
    let expected = step_ids(&compile_dsl(flat, "flat.dsl").unwrap());
    for source in accepted {
        assert_eq!(
            step_ids(&compile_dsl(source, "subchain.dsl").unwrap()),
            expected,
            "{source}"
        );
    }
}

#[test]
fn a_subchain_that_the_authority_rejects_still_fails() {
    for (source, expected) in [
        (
            "search synth, filter\nnoise(seed: 1).subchain(name: \"x\") { }.write(o0)\nrender(o0)\n",
            "Expected \".\"",
        ),
        (
            "search synth, filter\nsubchain(name: \"x\") { .invert() }.write(o0)\nrender(o0)\n",
            "Expected effect or IO function name",
        ),
        (
            "search synth, filter\nnoise(seed: 1).subchain() { .noise() }.write(o0)\nrender(o0)\n",
            "Generator synth/noise must begin a chain",
        ),
        (
            "search synth, filter\nnoise(seed: 1).write(o1)\nread(o1).subchain() { .read(o1) }.write(o0)\nrender(o0)\n",
            "read(surface) must begin a chain",
        ),
        (
            "search synth, filter\nnoise(seed: 1).subchain() { .invert().write(o1) }.write(o0)\nrender(o0)\n",
            "Expected effect or IO function name",
        ),
        (
            "search synth, filter\nnoise(seed: 1).subchain() { .write(o1) }.write(o0)\nrender(o0)\n",
            "Expected effect or IO function name",
        ),
        (
            "search synth, filter\nnoise(seed: 1).subchain() { .subchain() { .invert() } }.write(o0)\nrender(o0)\n",
            "Expected effect or IO function name",
        ),
        (
            "search synth, filter\nnoise(seed: 1).subchain() { invert() }.write(o0)\nrender(o0)\n",
            "Expected \".\"",
        ),
        (
            "search synth, filter\nnoise(seed: 1).subchain(name: 5) { .invert() }.write(o0)\nrender(o0)\n",
            "Expected \")\"",
        ),
        (
            "search synth, filter\nnoise(seed: 1).subchain(\"look\", id: \"sc1\") { .invert() }.write(o0)\nrender(o0)\n",
            "Expected \")\"",
        ),
        (
            "search synth, filter\nnoise(seed: 1).subchain(look) { .invert() }.write(o0)\nrender(o0)\n",
            "Expected \")\"",
        ),
        (
            "search synth, filter\nnoise(seed: 1).subchain() .invert().write(o0)\nrender(o0)\n",
            "Expected \"{\"",
        ),
        (
            "search synth, filter\nnoise(seed: 1).subchain() { .invert()\n",
            "Expected \".\"",
        ),
    ] {
        let error = compile_dsl(source, "subchain.dsl").unwrap_err();
        assert!(
            error.message.contains(expected),
            "{source}: {}",
            error.message
        );
    }
}

// --- GAP-047: grammar forms ---------------------------------------------------

#[test]
fn write3d_and_read3d_store_and_restore_the_volume_and_geometry_surfaces() {
    let source = "search synth3d, render\nnoise3d(seed: 1, volumeSize: 8).write3d(vol0, geo0)\nread3d(vol0, geo0).render3d().write(o0)\nrender(o0)\n";
    let plan = compile_dsl(source, "volume-io.dsl").unwrap();
    assert_eq!(
        step_ids(&plan),
        vec![
            "synth3d/noise3d".to_string(),
            "write3d".to_string(),
            "read3d".to_string(),
            "render/render3d".to_string(),
            "write".to_string(),
        ]
    );
    let RenderStep::Write3d {
        volume, geometry, ..
    } = &plan.chain(0).steps[1]
    else {
        panic!("expected a write3d step");
    };
    assert_eq!((volume.as_str(), geometry.as_str()), ("vol0", "geo0"));
    // A one-argument read3d(vol) names a volume (or geometry) for a parameter.
    let named = |source: &str| {
        let plan = compile_dsl(source, "read3d.dsl").unwrap();
        let RenderStep::Effect { params, .. } = &plan.chain(0).steps[0] else {
            panic!("expected an effect step");
        };
        params.clone()
    };
    let value_form = named(
        "search synth3d, render\ncellularAutomata3d(source: read3d(vol1), geoSource: read3d(geo1), volumeSize: x16).render3d().write(o0)\nrender(o0)\n",
    );
    let plain = named(
        "search synth3d, render\ncellularAutomata3d(source: vol1, geoSource: geo1, volumeSize: x16).render3d().write(o0)\nrender(o0)\n",
    );
    assert_eq!(value_form["source"], plain["source"]);
    assert_eq!(value_form["geoSource"], plain["geoSource"]);
    assert_eq!(value_form["source"], ParamValue::String("vol1".into()));
    assert_eq!(value_form["geoSource"], ParamValue::String("geo1".into()));
}

#[test]
fn a_triple_quoted_string_keeps_its_raw_content_newlines_and_quotes_included() {
    let text = |literal: &str| {
        let source = format!(
            "search synth, filter\nsolid(color: #000).text(text: {literal}).write(o0)\nrender(o0)\n"
        );
        let plan = compile_dsl(&source, "text.dsl").unwrap();
        let RenderStep::Effect { params, .. } = &plan.chain(0).steps[1] else {
            panic!("expected the text effect step");
        };
        let ParamValue::String(value) = &params["text"] else {
            panic!("expected a string param");
        };
        value.clone()
    };
    assert_eq!(text("\"\"\"hi\"\"\""), "hi");
    assert_eq!(text("\"\"\"Hello\nWorld\"\"\""), "Hello\nWorld");
    assert_eq!(text("\"\"\"say \"hi\" now\"\"\""), "say \"hi\" now");
    assert_eq!(text("\"\"\"\"\"\""), "");
    // Upstream's lexer keeps a triple-quoted string's content raw.
    assert_eq!(text("\"\"\"a\\tb\"\"\""), "a\\tb");
    // A string whose content is punctuation is a string, in the first position too.
    let punctuation = |literal: &str| {
        let source = format!(
            "search synth, filter\nsolid(color: #000).text({literal}).write(o0)\nrender(o0)\n"
        );
        let plan = compile_dsl(&source, "text.dsl").unwrap();
        let RenderStep::Effect { params, .. } = &plan.chain(0).steps[1] else {
            panic!("expected the text effect step");
        };
        let ParamValue::String(value) = &params["text"] else {
            panic!("expected a string param");
        };
        value.clone()
    };
    assert_eq!(punctuation("\")\""), ")");
    assert_eq!(punctuation("\"\"\")\"\"\""), ")");
}

#[test]
fn forms_that_the_authority_rejects_still_fail() {
    for (source, expected) in [
        (
            "search synth\nnoise(seed: 1, scaleX: Math.E).write(o0)\nrender(o0)\n",
            "Parameter \"scaleX\" must be a finite number",
        ),
        (
            "search synth\nnoise(seed: 1, scaleX: Math.PI()).write(o0)\nrender(o0)\n",
            "Expected \")\"",
        ),
        (
            "search synth, filter\nsolid(color: #000).text(text: \"\"\"open\n",
            "Unterminated string",
        ),
        (
            "search synth\nlet pattern = wobble\npattern().write(o0)\nrender(o0)\n",
            "Variable used before assignment: 'wobble'",
        ),
        (
            "search synth\nlet pattern = noise\nnoise(seed: 1, scaleX: pattern).write(o0)\nrender(o0)\n",
            "Parameter \"scaleX\" must be a finite number",
        ),
        (
            "search synth3d, render\nnoise3d(seed: 1, volumeSize: x16).write3d(vol0)\nrender(o0)\n",
            "Expected \",\"",
        ),
        (
            "search synth3d, render\nnoise3d(seed: 1, volumeSize: x16).write3d(tex3d: vol0, geo: geo0)\nrender(o0)\n",
            "Expected \",\"",
        ),
        (
            "search synth3d, render\nnoise3d(seed: 1, volumeSize: x16).write3d(5, geo0)\nrender(o0)\n",
            "Expected surface reference",
        ),
        (
            "search synth3d, render\nnoise3d(seed: 1, volumeSize: x16).write3d(vol0, geo0)\nnoise3d(seed: 2).read3d(vol0, geo0).render3d().write(o0)\nrender(o0)\n",
            "Unknown effect \"read3d\" in search namespaces synth3d, render",
        ),
        (
            "search synth3d, render\nwrite3d(vol0, geo0)\nrender(o0)\n",
            "Expected effect or IO function name",
        ),
        (
            "search synth3d, render\nnoise3d(seed: 1, volumeSize: x16).write3d(vol0, geo0)\nread3d(vol0).render3d().write(o0)\nrender(o0)\n",
            "Unknown effect \"read3d\"",
        ),
        (
            "search synth, filter\nfrom(ns: classicNoisedeck, call: noise(seed: 3)).write(o0)\nrender(o0)\n",
            "Unknown effect \"from\" in search namespaces synth, filter",
        ),
        (
            "search synth, filter\nfrom(classicNoisedeck).write(o0)\nrender(o0)\n",
            "Unknown effect \"from\" in search namespaces synth, filter",
        ),
        (
            "search synth, filter\nfrom(\"classicNoisedeck\", noise(seed: 3)).write(o0)\nrender(o0)\n",
            "Unknown effect \"from\" in search namespaces synth, filter",
        ),
        (
            "search synth, filter\nfrom(classicNoisedeck, noise).write(o0)\nrender(o0)\n",
            "Unknown effect \"from\" in search namespaces synth, filter",
        ),
        (
            "search synth, filter\nfrom(classicNoisedeck, noise(seed: 3).invert()).write(o0)\nrender(o0)\n",
            "Unknown effect \"from\" in search namespaces synth, filter",
        ),
        (
            "search synth, filter\nfrom(filter, noise(seed: 3)).write(o0)\nrender(o0)\n",
            "Unknown effect \"noise\" in search namespaces filter",
        ),
    ] {
        let error = compile_dsl(source, "forms.dsl").unwrap_err();
        assert!(
            error.message.contains(expected),
            "{source}: {}",
            error.message
        );
    }
}

// --- GAP-046: chain arguments -------------------------------------------------

#[test]
fn a_chain_argument_that_the_authority_rejects_still_fails() {
    for (source, expected) in [
        // write() is only allowed in statement context.
        (
            "search synth, mixer\nnoise(seed: 1).blendMode(tex: solid(color: #ff0000).write(o1), mode: screen).write(o0)\nrender(o0)\n",
            "Expected effect or IO function name",
        ),
        // A chain argument must start with a generator or read().
        (
            "search filter, mixer, synth\nnoise(seed: 1).blendMode(tex: invert(), mode: screen).write(o0)\nrender(o0)\n",
            "filter/invert requires an input",
        ),
        // An effect that the search order does not resolve.
        (
            "search synth, mixer\nnoise(seed: 1).blendMode(tex: wobble(), mode: screen).write(o0)\nrender(o0)\n",
            "Unknown effect \"wobble\"",
        ),
    ] {
        let error = compile_dsl(source, "inline.dsl").unwrap_err();
        assert!(
            error.message.contains(expected),
            "{source}: {}",
            error.message
        );
    }
}

#[test]
fn a_chain_argument_compiles_to_a_hidden_inline_chain_on_the_consuming_step() {
    let source = "search synth, mixer\nnoise(seed: 1).blendMode(tex: solid(color: #ff0000), mode: screen).write(o0)\nrender(o0)\n";
    let plan = compile_dsl(source, "inline.dsl").unwrap();
    let RenderStep::Effect { inline_chains, .. } = &plan.chain(0).steps[1] else {
        panic!("expected an effect step");
    };
    assert_eq!(inline_chains.len(), 1);
    assert_eq!(inline_chains[0].surface, "inline:0");
    assert_eq!(
        step_ids(&noisemaker_cpu::RenderPlan {
            search: Vec::new(),
            statements: vec![noisemaker_cpu::CompiledStatement::Chain(
                inline_chains[0].chain.clone(),
            )],
            render_surface: Some("inline:0".into()),
            diagnostics: Vec::new(),
            ast: plan.ast.clone(),
        }),
        vec!["synth/solid".to_string()]
    );
}

#[test]
fn math_pi_evaluates_to_the_same_number_as_the_authority_parser_folds() {
    let plan = compile_dsl(
        "search synth\nnoise(seed: 1, scaleX: Math.PI * 4).write(o0)\nrender(o0)\n",
        "pi.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &plan.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    let ParamValue::Float(scale_x) = params["scaleX"] else {
        panic!("expected a float param");
    };
    // Step params are stored as f32 uniform values in this port; the authority
    // folds Math.PI * 4 in f64 and the uniform upload rounds it to the same f32.
    assert_eq!(
        f64::from(scale_x),
        f64::from((std::f64::consts::PI * 4.0) as f32)
    );
}

#[test]
fn saved_element_ids_survive_partials_inline_chains_and_io() {
    let source = "search synth, synth3d, filter, mixer, render
let n = noise(_id: 'base_2', seed: 1)
n().subchain(id: 'block') { .invert(_id: 'flip') }.write(o1, _id: 'w')
read(tex: o1, _skip: true, _id: 'r').blendMode(tex: n(_id: 'over')).write(o0)
noise3d().write3d(vol0, geo0, _id: 'w3')
read3d(_skip: true, _id: 'r3', tex3d: vol0, geo: geo0).render3d().write(o3)
read3d(vol0, geo0, _id: 'v',).render3d().write(o4)
n().write(o5)";
    let plan = compile_dsl(source, "saved.dsl").unwrap();
    let id = |step: &RenderStep| match step {
        RenderStep::Effect { id, .. }
        | RenderStep::Read { id, .. }
        | RenderStep::Write { id, .. }
        | RenderStep::Read3d { id, .. }
        | RenderStep::Write3d { id, .. } => id.clone(),
    };
    let expected: &[&[Option<&str>]] = &[
        &[Some("base_2"), Some("flip"), Some("w")],
        &[Some("r"), None, None],
        &[None, Some("w3")],
        &[Some("r3"), None, None],
        &[Some("v"), None, None],
        &[Some("base_2"), None],
    ];
    for (chain, ids) in plan.chains().into_iter().zip(expected) {
        assert_eq!(
            chain.steps.iter().map(id).collect::<Vec<_>>(),
            ids.iter().map(|v| v.map(str::to_owned)).collect::<Vec<_>>()
        );
    }
    assert!(
        matches!(&plan.chain(1).steps[0], RenderStep::Read { skip: true, surface, .. } if surface == "o1")
    );
    assert!(matches!(
        &plan.chain(3).steps[0],
        RenderStep::Read3d { skip: true, .. }
    ));
    let RenderStep::Effect { inline_chains, .. } = &plan.chain(1).steps[1] else {
        unreachable!()
    };
    assert!(
        matches!(&inline_chains[0].chain.steps[0], RenderStep::Effect { id: Some(id), params, explicit_params, .. }
        if id == "over" && !params.contains_key("_id") && explicit_params.as_slice() == ["seed"])
    );
}

#[test]
fn invalid_ids_are_discarded_without_evaluating_their_values() {
    for value in [
        "''", "'9a'", "'_a'", "'a-b'", "'Å'", "false", "alias", "bogus()",
    ] {
        let source = format!(
            "search synth; let alias='valid'; let n=noise(_id:'base'); n(_id:{value}).write(o1,_id:{value}); read(o1,_id:{value}).write(o0)"
        );
        let plan = compile_dsl(&source, "id.dsl").unwrap();
        assert!(matches!(
            plan.chain(0).steps[0],
            RenderStep::Effect { id: None, .. }
        ));
        assert!(matches!(
            plan.chain(0).steps[1],
            RenderStep::Write { id: None, .. }
        ));
        assert!(matches!(
            plan.chain(1).steps[0],
            RenderStep::Read {
                id: None,
                skip: false,
                ..
            }
        ));
    }
    for call in [
        "noise().write(o0,)",
        "noise().write(o0,_id:'w',)",
        "noise().write(surface:o0,_id:'w')",
        "noise().write(o0,other:1)",
        "noise().write(o0,_id:'w',other:1)",
        "read(o0,other:1).write(o0)",
        "noise3d().write3d(vol0,geo0,other:1)",
        "noise3d().write3d(vol0,geo0,_id:'w',)",
        "read3d(vol0,geo0,other:1).render3d().write(o0)",
    ] {
        assert!(
            compile_dsl(&format!("search synth,synth3d,render; {call}"), "io.dsl").is_err(),
            "{call}"
        );
    }
    // A _id keyword mixed with positionals stays element metadata: the call
    // keeps its authored argument order and the trailing or leading _id binds
    // no parameter slot (upstream 'only the trailing id metadata may follow
    // positional I/O targets').
    for call in ["noise(1,_id:'n').write(o0)", "noise(_id:'n',1).write(o0)"] {
        let plan = compile_dsl(&format!("search synth; {call}"), "io.dsl").unwrap();
        let RenderStep::Effect { id, params, .. } = &plan.chain(0).steps[0] else {
            panic!("expected an effect step for {call}");
        };
        assert_eq!(id.as_deref(), Some("n"), "{call}");
        assert_eq!(params["type"], ParamValue::Int(1), "{call}");
    }
    let plan = compile_dsl(
        "search synth,mixer; noise().blendMode(tex:read(_id:'r',tex:o1,_skip:true)).write(o0)",
        "read.dsl",
    )
    .unwrap();
    assert!(
        matches!(&plan.chain(0).steps[1], RenderStep::Effect { surface_params, .. } if surface_params["tex"] == SurfaceBinding::Surface("o1".into()))
    );
}

#[test]
fn trailing_commas_and_partial_arguments_keep_their_original_slots() {
    for call in [
        "solid(color: [1,0.25,0.5,],)",
        "solid([1,0.25,0.5,/*end*/],)",
        "solid(color: vec3(1,0.25,0.5,),)",
    ] {
        let step = effect_step(&format!("search synth; {call}.write(o0)"));
        assert!(
            matches!(step, RenderStep::Effect { params, .. } if params["color"] == ParamValue::Vector(vec![1.0,0.25,0.5]))
        );
    }
    for call in [
        "solid([1,,0])",
        "solid([,1])",
        "solid([1,0,,])",
        "noise(,)",
        "noise(12,,)",
        "noise(scaleX:,)",
        "noise({seed:7})",
    ] {
        assert!(
            compile_dsl(&format!("search synth; {call}.write(o0)"), "list.dsl").is_err(),
            "{call}"
        );
    }
    // Stable calls accept mixed positional and named arguments.
    for call in ["noise(12,seed:7)", "noise(seed:7,12)"] {
        let step = effect_step(&format!("search synth; {call}.write(o0)"));
        assert!(
            matches!(&step, RenderStep::Effect { params, explicit_params, .. }
                if params["type"] == ParamValue::Int(12) && params["seed"] == ParamValue::Int(7)
                    && explicit_params.as_slice() == ["type", "seed"]),
            "{call}"
        );
    }
    for (source, expected) in [
        ("let t=noise(seed:7); t(3,4,)", [3, 4, 7]),
        ("let t=noise(3,4); t(seed:7,)", [3, 4, 7]),
        ("let t=noise(type:11); let u=t; u(bogus(),4)", [11, 4, 1]),
        ("let t=noise(3,4); t(type:11)", [11, 4, 1]),
    ] {
        let step = effect_step(&format!("search synth; {source}.write(o0)"));
        let RenderStep::Effect {
            params,
            inline_chains,
            ..
        } = step
        else {
            unreachable!()
        };
        assert!(inline_chains.is_empty());
        for (name, want) in ["type", "octaves", "seed"].into_iter().zip(expected) {
            assert_eq!(params[name], ParamValue::Int(want), "{source}");
        }
    }
    let plan = compile_dsl(
        "search synth,points; let t=flow(fieldTex:o1,stride:1); noise().t(heightTex:o2).write(o0)",
        "alias.dsl",
    )
    .unwrap();
    assert!(
        matches!(&plan.chain(0).steps[1], RenderStep::Effect { explicit_params, surface_params, .. }
        if explicit_params.as_slice() == ["heightTex","stride"] && surface_params["heightTex"] == SurfaceBinding::Surface("o2".into()))
    );
    for source in [
        "solid(#fff,1,2)",
        "solid(#f00,1,bogus())",
        "let t=solid(#f00); t(1,noise())",
    ] {
        let step = effect_step(&format!("search synth; {source}.write(o0)"));
        assert!(
            matches!(step, RenderStep::Effect { inline_chains, explicit_params, .. } if inline_chains.is_empty() && explicit_params.as_slice() == ["color","alpha"])
        );
    }
}

#[test]
fn a_partial_captures_hex_colors_inside_its_inline_chain() {
    let source = "search synth,filter,mixer
let base=#f00
let c=base
let t=blendMode(tex:solid(color:c).invert())
let u=t(mix:.5)
let base=#0f0
let c=#00f
noise().u(_id:'mix').write(o0)";
    let plan = compile_dsl(source, "capture.dsl").unwrap();
    let RenderStep::Effect {
        inline_chains,
        params,
        ..
    } = &plan.chain(0).steps[1]
    else {
        unreachable!()
    };
    assert_eq!(params["mix"], ParamValue::Float(0.5));
    assert!(
        matches!(&inline_chains[0].chain.steps[0], RenderStep::Effect { params, .. } if params["color"] == ParamValue::Vector(vec![1.0,0.0,0.0]))
    );
}

#[test]
fn invalid_inline_chains_name_the_parameter_and_original_source_location() {
    for (prefix, expr, suffix) in [
        (
            "noise().blendMode(tex: ",
            "read(o1).invert()",
            ").write(o0)",
        ),
        ("noise().blendMode(", "read(o1).invert()", ").write(o0)"),
        (
            "noise().blendMode(tex: ",
            "noise().subchain('x') { .invert() }",
            ").write(o0)",
        ),
        (
            "let t=blendMode(tex: ",
            "read(o1).invert()",
            "); noise().t().write(o0)",
        ),
        (
            "noise().blendMode(tex: ",
            "read3d(vol0,geo0).render3d()",
            ").write(o0)",
        ),
        (
            "let layer = ",
            "read(o1).invert()",
            "; noise().blendMode(tex:layer).write(o0)",
        ),
    ] {
        let source = format!("search synth,synth3d,filter,mixer,render\n{prefix}{expr}{suffix}");
        let error = compile_dsl(&source, "bad.dsl").unwrap_err();
        assert_eq!(
            (error.code, error.line, error.column),
            (Some("S001"), 2, prefix.len() + 1),
            "{source}"
        );
        assert_eq!(
            error.message,
            "Chain for argument 'tex' in blendMode() may contain only effect calls"
        );
    }
}

#[test]
fn remap_semantic_uniforms_preserve_authored_precision_and_packed_values_round_to_f32() {
    use noisemaker_cpu::{Value, pass_runner::normalize_parameters};
    let step = effect_step(
        "search synth; remap(bgAlpha: 0.499999999,zone7_bounds: vec4(0.499999999,0.2,0.7,1,)).write(o0)",
    );
    let RenderStep::Effect { params, .. } = step else {
        unreachable!()
    };
    let definition = &effect_catalog().unwrap().effects["synth/remap"];
    let normalized = normalize_parameters(definition, &params, 1).unwrap();
    assert_eq!(normalized.uniforms["bgAlpha"], Value::Float(0.499999999));
    assert_eq!(normalized.values["bgAlpha"], Value::Float(0.5));
    assert_eq!(
        normalized.uniforms["zone7_bounds"],
        Value::Array(
            [0.499999999, 0.2, 0.7, 1.0]
                .into_iter()
                .map(Value::Float)
                .collect()
        )
    );
    assert_eq!(
        normalized.values["zone7_bounds"],
        Value::Vec(vec![0.5, 0.2, 0.7, 1.0])
    );
}

// --- non-finite numeric arguments (upstream 00264f0c, 3b2a880) ---------------

fn nonfinite_param(source: &str, effect_id: &str, param: &str) -> ParamValue {
    let plan = compile_dsl(source, "nonfinite.dsl").unwrap();
    for chain in plan.chains() {
        for step in &chain.steps {
            if let RenderStep::Effect {
                effect_id: step_effect,
                params,
                ..
            } = step
            {
                if step_effect == effect_id {
                    if let Some(value) = params.get(param) {
                        return value.clone();
                    }
                }
            }
        }
    }
    panic!("no {effect_id} step with parameter {param:?} in {source}");
}

// The oracle's case programs: direct and let-bound 1/0, -1/0 and 0/0 on the
// bool, member and palette parameters the upstream regression covers.
fn nonfinite_template(effect: &str) -> (&str, &str, &str) {
    match effect {
        "noise" => (
            "synth/noise",
            "ridges",
            "search synth\nnoise(ridges: V).write(o0)\nrender(o0)",
        ),
        "curl" => (
            "synth/curl",
            "ridges",
            "search synth, filter\ncurl(ridges: V).write(o0)\nrender(o0)",
        ),
        "channel" => (
            "filter/channel",
            "channel",
            "search synth, filter\nnoise().channel(channel: V).write(o0)\nrender(o0)",
        ),
        "osc2d" => (
            "synth/osc2d",
            "oscType",
            "search synth\nosc2d(oscType: V).write(o0)\nrender(o0)",
        ),
        "palette" => (
            "filter/palette",
            "index",
            "search synth, filter\nnoise().palette(index: V).write(o0)\nrender(o0)",
        ),
        "palette3d" => (
            "filter3d/palette3d",
            "index",
            "search synth3d, filter3d, render\nnoise3d(seed: 1).palette3d(index: V).render3d().write(o0)\nrender(o0)",
        ),
        other => unreachable!("unknown case {other}"),
    }
}

fn nonfinite_program(effect: &str, bound: bool, value: &str) -> (String, String, String) {
    let (effect_id, param, template) = nonfinite_template(effect);
    let source = if bound {
        let (head, tail) = template.split_once('\n').unwrap();
        format!("{head}\nlet x = {value}\n{}", tail.replace('V', "x"))
    } else {
        template.replace('V', value)
    };
    (source, effect_id.to_owned(), param.to_owned())
}

#[test]
fn compiler_coerces_nonfinite_bool_arguments_with_value_not_zero() {
    for (effect, bound, value) in [
        ("noise", false, "1 / 0"),
        ("curl", false, "1 / 0"),
        ("noise", true, "0 / 0"),
        ("curl", true, "0 / 0"),
        ("noise", false, "0"),
        ("noise", false, "2"),
    ] {
        let (source, effect_id, param) = nonfinite_program(effect, bound, value);
        let expected = ParamValue::Bool(value != "0");
        assert_eq!(
            nonfinite_param(&source, &effect_id, &param),
            expected,
            "{source}"
        );
    }
}

#[test]
fn compiler_passes_nonfinite_member_numbers_and_keeps_let_bound_ones() {
    for effect in ["channel", "osc2d", "palette", "palette3d"] {
        for (value, expected) in [
            ("1 / 0", f64::INFINITY),
            ("-1 / 0", f64::NEG_INFINITY),
            ("0 / 0", f64::NAN),
        ] {
            let (source, effect_id, param) = nonfinite_program(effect, false, value);
            let ParamValue::NonFinite(actual) = nonfinite_param(&source, &effect_id, &param) else {
                panic!("{effect}: direct {value} must pass validation, got {source}");
            };
            assert_eq!(actual.is_nan(), expected.is_nan(), "{effect}: {value}");
            if !expected.is_nan() {
                assert_eq!(actual, expected, "{effect}: {value}");
            }
            let (bound_source, effect_id, param) = nonfinite_program(effect, true, value);
            let ParamValue::NonFinite(actual) = nonfinite_param(&bound_source, &effect_id, &param)
            else {
                panic!("{effect}: let-bound {value} must pass validation, got {bound_source}");
            };
            assert_eq!(
                actual.is_nan(),
                expected.is_nan(),
                "{effect}: let x = {value}"
            );
            if !expected.is_nan() {
                assert_eq!(actual, expected, "{effect}: let x = {value}");
            }
        }
    }
    // A -0 argument is an exact integer for an integer parameter, and the
    // pinned reference compiler keeps the Number it was given, so -0 stays
    // negative zero for a direct argument and a let-bound one alike.
    for effect in ["channel", "palette"] {
        for bound in [false, true] {
            let (source, effect_id, param) = nonfinite_program(effect, bound, "-0");
            let ParamValue::Float(actual) = nonfinite_param(&source, &effect_id, &param) else {
                panic!("{source}: a -0 argument must keep its number");
            };
            assert!(
                actual == 0.0 && actual.is_sign_negative(),
                "{source}: expected -0.0, got {actual}"
            );
        }
    }
    for source in [
        "search synth\nbitwise(offsetX: -0).write(o0)\nrender(o0)",
        "search synth\nlet x = -0\nbitwise(offsetX: x).write(o0)\nrender(o0)",
    ] {
        let ParamValue::Float(actual) = nonfinite_param(source, "synth/bitwise", "offsetX") else {
            panic!("{source}: a -0 argument must keep its number");
        };
        assert!(
            actual == 0.0 && actual.is_sign_negative(),
            "{source}: expected -0.0, got {actual}"
        );
    }
}

#[test]
fn compiler_keeps_let_bound_negative_zero_on_a_float_parameter() {
    let source =
        "search synth, filter\nlet x = -0\nnoise().channel(scale: x).write(o0)\nrender(o0)";
    let ParamValue::Float(actual) = nonfinite_param(source, "filter/channel", "scale") else {
        panic!("{source}: a float parameter must take the let-bound -0");
    };
    assert!(
        actual == 0.0 && actual.is_sign_negative(),
        "{source}: expected -0.0, got {actual}"
    );
}

#[test]
fn a_vector_parameter_takes_its_default_from_an_automation_argument() {
    // An osc()/midi() value is not an array, so the vec2, vec4 and color
    // branches report S002 and keep the declared default.
    for (body, effect_id, param, default) in [
        (
            "media(imageSize: osc(sine))",
            "synth/media",
            "imageSize",
            ParamValue::Vector(vec![1024.0, 1024.0]),
        ),
        (
            "remap(zone7_bounds: osc(sine))",
            "synth/remap",
            "zone7_bounds",
            ParamValue::Vector64(vec![0.0, 0.0, 1.0, 1.0]),
        ),
        (
            "remap(bgColor: osc(sine))",
            "synth/remap",
            "bgColor",
            ParamValue::Vector64(vec![0.0, 0.0, 0.0]),
        ),
    ] {
        let source = format!("search synth\n{body}.write(o0)\nrender(o0)");
        let plan = compile_dsl(&source, "automation.dsl").unwrap();
        assert_eq!(
            plan.diagnostics
                .iter()
                .map(|entry| entry.code)
                .collect::<Vec<_>>(),
            ["S002"],
            "{body}"
        );
        assert_eq!(
            nonfinite_param(&source, effect_id, param),
            default,
            "{body}"
        );
    }
}

#[test]
fn a_let_bound_number_stays_a_number_on_a_scalar_parameter() {
    // Only an array literal takes the array path; a let-bound scalar reaches
    // the numeric branch as a number.
    let source = "search synth\nlet x = 2\nnoise(scaleX: x).write(o0)\nrender(o0)";
    assert_eq!(
        nonfinite_param(source, "synth/noise", "scaleX"),
        ParamValue::Float(2.0)
    );
    let source = "search synth\nlet x = 2\nnoise(octaves: x).write(o0)\nrender(o0)";
    assert_eq!(
        nonfinite_param(source, "synth/noise", "octaves"),
        ParamValue::Int(2)
    );
}

#[test]
fn identifiers_beginning_with_a_surface_reference_prefix_lex_as_one_identifier() {
    for name in [
        "o0_mix",
        "s1_scale",
        "s2d",
        "vol1_thresh",
        "geo0_scale",
        "xyz0_pos",
        "vel0_damp",
        "rgba0_tint",
        "mesh0_rot",
        "o8_val",
    ] {
        let tokens = tokenize_dsl(name, "prefix.dsl").unwrap();
        assert_eq!(tokens[0].kind, TokenKind::Identifier, "{name}");
        assert_eq!(tokens[0].lexeme, name, "{name}");
        assert_eq!((tokens[0].line, tokens[0].column), (1, 1), "{name}");
        assert_eq!(tokens[1].kind, TokenKind::Eof, "{name}");
        let source =
            format!("search synth\nlet {name} = 2\nnoise(scaleX: {name}).write(o0)\nrender(o0)");
        assert_eq!(
            nonfinite_param(&source, "synth/noise", "scaleX"),
            ParamValue::Float(2.0),
            "{name}"
        );
    }
}

#[test]
fn a_vector_argument_of_the_wrong_width_falls_back_across_partial_merges() {
    // The authority's vec2 branch accepts only a matching constructor: a
    // direct, let-bound or partial-supplied vec3 reports S002 and the
    // parameter takes its declared default [1024, 1024].
    for source in [
        "search synth\nlet v = vec3(1,2,3)\nmedia(imageSize: v).write(o0)\nrender(o0)",
        "search synth\nmedia(imageSize: vec3(1,2,3)).write(o0)\nrender(o0)",
        "search synth\nlet m = media(imageSize: vec3(1,2,3))\nm().write(o0)\nrender(o0)",
    ] {
        let plan = compile_dsl(source, "vec2.dsl").unwrap();
        assert_eq!(
            plan.diagnostics
                .iter()
                .map(|entry| entry.code)
                .collect::<Vec<_>>(),
            ["S002"],
            "{source}"
        );
        assert_eq!(
            nonfinite_param(source, "synth/media", "imageSize"),
            ParamValue::Vector(vec![1024.0, 1024.0]),
            "{source}"
        );
    }
    let plan = compile_dsl(
        "search synth\nlet m = media(imageSize: vec3(1,2,3))\nm(imageSize: vec2(1,2)).write(o0)\nrender(o0)",
        "vec2.dsl",
    )
    .unwrap();
    assert!(plan.diagnostics.is_empty());
    assert_eq!(
        nonfinite_param(
            "search synth\nlet m = media(imageSize: vec3(1,2,3))\nm(imageSize: vec2(1,2)).write(o0)\nrender(o0)",
            "synth/media",
            "imageSize"
        ),
        ParamValue::Vector(vec![1.0, 2.0])
    );
}

#[test]
fn an_array_literal_keeps_its_components_on_a_scalar_parameter() {
    // The authority's array-literal branch precedes the numeric branches, so a
    // scalar parameter keeps the array and a non-number element becomes 0.
    assert_eq!(
        nonfinite_param(
            "search synth\nnoise(scaleX: [1, 2]).write(o0)\nrender(o0)",
            "synth/noise",
            "scaleX"
        ),
        ParamValue::Vector(vec![1.0, 2.0])
    );
    let plan = compile_dsl(
        "search synth\nnoise(scaleX: ['x']).write(o0)\nrender(o0)",
        "array.dsl",
    )
    .unwrap();
    assert_eq!(
        plan.diagnostics
            .iter()
            .map(|entry| entry.code)
            .collect::<Vec<_>>(),
        ["S002"]
    );
    assert_eq!(
        nonfinite_param(
            "search synth\nnoise(scaleX: ['x']).write(o0)\nrender(o0)",
            "synth/noise",
            "scaleX"
        ),
        ParamValue::Vector(vec![0.0])
    );
}

#[test]
fn compiler_falls_back_to_the_declared_default_for_non_finite_numeric_arguments() {
    // A let-bound or direct non-finite number reports S002 and the numeric
    // parameter takes its declared default; an int parameter keeps strict
    // integer validation for a finite non-integer value.
    for (source, param, expected) in [
        (
            "search synth\nlet x = 1 / 0\nnoise(scaleX: x).write(o0)\nrender(o0)",
            "scaleX",
            ParamValue::Float(75.0),
        ),
        (
            "search synth\nnoise(octaves: 1 / 0).write(o0)\nrender(o0)",
            "octaves",
            ParamValue::Int(2),
        ),
    ] {
        let plan = compile_dsl(source, "strict.dsl").unwrap();
        assert_eq!(
            plan.diagnostics
                .iter()
                .map(|entry| entry.code)
                .collect::<Vec<_>>(),
            ["S002"],
            "{source}"
        );
        assert_eq!(
            nonfinite_param(source, "synth/noise", param),
            expected,
            "{source}"
        );
    }
    assert!(
        compile_dsl(
            "search synth\nnoise(octaves: 1.5).write(o0)\nrender(o0)",
            "strict.dsl"
        )
        .is_err()
    );
}

#[test]
fn runtime_renders_nonfinite_and_null_member_and_palette_values_without_throwing() {
    use noisemaker_cpu::{CpuRenderer, RenderOptions};
    let mut renderer = CpuRenderer::new().unwrap();
    let options = RenderOptions {
        width: 8,
        height: 8,
        time: 0.25,
        seed: 1,
        ..RenderOptions::default()
    };
    for value in ["1 / 0", "-1 / 0", "0 / 0"] {
        for bound in [false, true] {
            for effect in ["noise", "curl", "channel", "osc2d", "palette"] {
                let (source, _, _) = nonfinite_program(effect, bound, value);
                let result = renderer.render(&source, &options).unwrap();
                assert_eq!((result.surface.width(), result.surface.height()), (8, 8));
                assert!(
                    result.surface.data().iter().all(|pixel| pixel.is_finite()),
                    "{source}"
                );
            }
            // The 3d case renders at a small volume size, as the oracle's
            // runtime regression does.
            let (source, _, _) = nonfinite_program("palette3d", bound, value);
            let source = source
                .replace("noise3d(seed: 1)", "noise3d(seed: 1, volumeSize: 4)")
                .replace("palette3d(", "palette3d(volumeSize: 4, ")
                .replace("render3d()", "render3d(volumeSize: 4)");
            let result = renderer.render(&source, &options).unwrap();
            assert!(
                result.surface.data().iter().all(|pixel| pixel.is_finite()),
                "{source}"
            );
        }
    }
}

// --- GAP-065: mixed positional and named arguments ----------------------------

fn step_params(source: &str, step_index: usize) -> BTreeMap<String, ParamValue> {
    let plan = compile_dsl(source, "mixed.dsl").unwrap();
    let RenderStep::Effect { params, .. } = &plan.chain(0).steps[step_index] else {
        panic!("expected an effect step");
    };
    params.clone()
}

#[test]
fn ordinary_calls_accept_mixed_arguments_and_bind_positionals_to_unclaimed_slots() {
    // Positional before named and named before positional on an ordinary generator.
    for body in ["noise(10, scaleY: 20)", "noise(scaleY: 20, 10)"] {
        let source = &format!("search synth\n{body}.write(o0)\nrender(o0)");
        let params = step_params(source, 0);
        assert_eq!(params["type"], ParamValue::Int(10), "{body}");
        assert_eq!(params["scaleY"], ParamValue::Float(20.0), "{body}");
        assert_eq!(params["scaleX"], ParamValue::Float(75.0), "{body}");
    }

    // Mixer calls with an inline chain positional before or after a named argument.
    for body in [
        "solid().blendMode(noise(), mix: 0.5)",
        "solid().blendMode(mix: 0.5, noise())",
    ] {
        let source = &format!("search synth, mixer\n{body}.write(o0)\nrender(o0)");
        let plan = compile_dsl(source, "mixed.dsl").unwrap();
        let RenderStep::Effect {
            params,
            inline_chains,
            ..
        } = &plan.chain(0).steps[1]
        else {
            panic!("expected an effect step for {body}");
        };
        assert_eq!(params["mix"], ParamValue::Float(0.5), "{body}");
        assert_eq!(inline_chains.len(), 1, "{body}");
        assert!(
            matches!(&inline_chains[0].chain.steps[0], RenderStep::Effect { effect_id, .. } if effect_id == "synth/noise"),
            "{body}"
        );
    }

    // Keywords claim their own slots; positionals shift left-to-right into
    // unclaimed slots.
    let shifted = step_params("search synth\nnoise(type: 10, 4).write(o0)\nrender(o0)", 0);
    assert_eq!(shifted["type"], ParamValue::Int(10));
    assert_eq!(shifted["octaves"], ParamValue::Int(4));
    assert_eq!(shifted["scaleX"], ParamValue::Float(75.0));

    let interleaved = step_params(
        "search synth\nnoise(10, octaves: 4, 25).write(o0)\nrender(o0)",
        0,
    );
    assert_eq!(interleaved["type"], ParamValue::Int(10));
    assert_eq!(interleaved["octaves"], ParamValue::Int(4));
    assert_eq!(interleaved["scaleX"], ParamValue::Float(25.0));
    assert_eq!(interleaved["scaleY"], ParamValue::Float(75.0));

    // Duplicate keywords in a mixed call let the last keyword win without
    // consuming extra positional slots.
    let duplicate = step_params(
        "search synth\nnoise(type: 1, type: 2, 4).write(o0)\nrender(o0)",
        0,
    );
    assert_eq!(duplicate["type"], ParamValue::Int(2));
    assert_eq!(duplicate["octaves"], ParamValue::Int(4));

    // Mixed osc() fills unclaimed slots left to right.
    let plan = compile_dsl(
        "search synth\nnoise(scaleX: osc(oscKind.tri, speed: 3, 0.2)).write(o0)\nrender(o0)",
        "mixed.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &plan.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    let ParamValue::Automation(noisemaker_cpu::AutomationValue::Oscillator {
        osc_type,
        min,
        max,
        speed,
        ..
    }) = &params["scaleX"]
    else {
        panic!("expected an oscillator automation value");
    };
    assert_eq!(*osc_type, 1);
    assert_eq!(*min, AutomationField::Number(0.2));
    assert_eq!(*max, AutomationField::Number(1.0));
    assert_eq!(*speed, AutomationField::Number(3.0));

    // Partials written mixed at the call or definition site shift positionals;
    // non-mixed merges keep index binding.
    let partial_call = step_params(
        "search synth\nlet p = noise(type: 10)\np(4, seed: 7).write(o0)\nrender(o0)",
        0,
    );
    assert_eq!(partial_call["type"], ParamValue::Int(10));
    assert_eq!(partial_call["octaves"], ParamValue::Int(4));
    assert_eq!(partial_call["seed"], ParamValue::Int(7));

    let partial_definition = step_params(
        "search synth\nlet p = noise(type: 10, 4)\np(seed: 7).write(o0)\nrender(o0)",
        0,
    );
    assert_eq!(partial_definition["type"], ParamValue::Int(10));
    assert_eq!(partial_definition["octaves"], ParamValue::Int(4));
    assert_eq!(partial_definition["seed"], ParamValue::Int(7));

    // Excess positionals in mixed calls warn and are discarded before evaluating
    // values or compiling inline chains.
    let alpha = step_params(
        "search synth\nsolid(#ff0000, alpha: 0.5, 0.7).write(o0)\nrender(o0)",
        0,
    );
    assert_eq!(alpha["color"], ParamValue::Vector(vec![1.0, 0.0, 0.0]));
    assert_eq!(alpha["alpha"], ParamValue::Float(0.5));
    let excess_call = compile_dsl(
        "search synth\nsolid(#ff0000, alpha: 0.5, bogus()).write(o0)\nrender(o0)",
        "mixed.dsl",
    )
    .unwrap();
    let RenderStep::Effect { inline_chains, .. } = &excess_call.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    assert!(inline_chains.is_empty());

    // Unknown named parameters in mixed calls are still refused.
    let error = compile_dsl(
        "search synth\nnoise(10, bogus: 1).write(o0)\nrender(o0)",
        "mixed.dsl",
    )
    .unwrap_err();
    assert!(
        error.message.contains("Unknown parameter \"bogus\""),
        "{error}"
    );
}

// A hex colour bound through let or supplied positionally stands in the r/g/b
// slots while keywords claim their own slots, in mixed calls too.
#[test]
fn hex_colors_bind_rgb_slots_in_mixed_calls() {
    // The shipped catalog has no scalar r/g/b triple; the CPU compiler's
    // rgbprobe cases need one. Registering is not available in this test
    // binary, so use the catalog's own color params through a partial
    // (the authority covers the scalar case with its rgbprobe fixture).
    let plan = compile_dsl(
        "search synth\nlet t = solid(color: #804020)\nt(alpha: 0.25).write(o0)\nrender(o0)",
        "rgb.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &plan.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    assert_eq!(
        params["color"],
        ParamValue::Vector(vec![128.0 / 255.0, 64.0 / 255.0, 32.0 / 255.0])
    );
    assert_eq!(params["alpha"], ParamValue::Float(0.25));
}

// --- GAP-100: osc() authority alignment ----------------------------------------

fn out_of_range_diagnostic(name: &str, func: &str) -> noisemaker_cpu::DslDiagnostic {
    noisemaker_cpu::DslDiagnostic {
        code: "S002",
        severity: "warning",
        message: format!("Argument out of range for '{name}' in {func}()"),
    }
}

fn unresolved_type_diagnostic(label: Option<&str>) -> noisemaker_cpu::DslDiagnostic {
    noisemaker_cpu::DslDiagnostic {
        code: "S002",
        severity: "warning",
        message: match label {
            Some(label) => format!("osc() type must resolve to a supported enum value: '{label}'"),
            None => "osc() type must resolve to a supported enum value".to_string(),
        },
    }
}

fn noise_param(source: &str, name: &str) -> ParamValue {
    let plan = compile_dsl(source, "osc.dsl").unwrap();
    let RenderStep::Effect { params, .. } = &plan.chain(0).steps[0] else {
        panic!("expected an effect step");
    };
    params[name].clone()
}

fn oscillator_fields(source: &str, name: &str) -> (i32, f64, f64, f64, f64, f64) {
    let ParamValue::Automation(noisemaker_cpu::AutomationValue::Oscillator {
        osc_type,
        min,
        max,
        speed,
        offset,
        seed,
    }) = noise_param(source, name)
    else {
        panic!("expected an oscillator automation value: {source}");
    };
    let AutomationField::Number(min) = min else {
        panic!("expected a numeric min");
    };
    let AutomationField::Number(max) = max else {
        panic!("expected a numeric max");
    };
    let AutomationField::Number(speed) = speed else {
        panic!("expected a numeric speed");
    };
    let AutomationField::Number(offset) = offset else {
        panic!("expected a numeric offset");
    };
    let AutomationField::Number(seed) = seed else {
        panic!("expected a numeric seed");
    };
    (osc_type, min, max, speed, offset, seed)
}

#[test]
fn osc_resolves_enum_paths_directly_and_via_let_and_drops_excess_positionals() {
    for (name, kind) in [
        ("sine", 0),
        ("linear", 1),
        ("sawtooth", 2),
        ("sawtoothInv", 3),
        ("square", 4),
        ("noise1d", 5),
        ("noise2d", 6),
    ] {
        let direct = &format!(
            "search synth\nnoise(scaleX: osc(type: oscType.{name}, min: 0.2, max: 0.8)).write(o0)\nrender(o0)"
        );
        let (osc_type, min, max, ..) = oscillator_fields(direct, "scaleX");
        assert_eq!(osc_type, kind, "direct oscType.{name}");
        assert_eq!((min, max), (0.2, 0.8));

        let via_let = &format!(
            "search synth\nlet k = oscType.{name}\nnoise(scaleX: osc(type: k)).write(o0)\nrender(o0)"
        );
        assert_eq!(
            oscillator_fields(via_let, "scaleX").0,
            kind,
            "let oscType.{name}"
        );

        let chained = &format!(
            "search synth\nlet k1 = oscType.{name}\nlet k2 = k1\nnoise(scaleX: osc(type: k2)).write(o0)\nrender(o0)"
        );
        assert_eq!(
            oscillator_fields(chained, "scaleX").0,
            kind,
            "chained let oscType.{name}"
        );
        let plan = compile_dsl(chained, "osc.dsl").unwrap();
        assert!(plan.diagnostics.is_empty(), "{name}");
    }

    // An unknown oscType member and a bare oscType-only name fall back to
    // oscType 0 with S002.
    for (type_expression, label) in [("oscType.bogus", "oscType.bogus"), ("linear", "linear")] {
        let source = &format!(
            "search synth\nnoise(scaleX: osc(type: {type_expression})).write(o0)\nrender(o0)"
        );
        assert_eq!(
            oscillator_fields(source, "scaleX").0,
            0,
            "{type_expression}"
        );
        let plan = compile_dsl(source, "osc.dsl").unwrap();
        assert_eq!(
            plan.diagnostics,
            vec![unresolved_type_diagnostic(Some(label))],
            "{type_expression}"
        );
    }

    // Excess positional arguments on an oscillator are dropped; a bare first
    // positional that is not an oscKind member is not an oscillator, so the
    // parameter takes its default with S002.
    let fallback: &str =
        "search synth\nnoise(scaleX: osc(sine, 0, 1, 1, 0, 1, 999)).write(o0)\nrender(o0)";
    assert_eq!(
        noise_param(fallback, "scaleX"),
        ParamValue::Float(75.0),
        "bare sine first positional is not an oscillator"
    );
    let plan = compile_dsl(fallback, "osc.dsl").unwrap();
    assert_eq!(
        plan.diagnostics,
        vec![out_of_range_diagnostic("scaleX", "noise")]
    );

    let dropped: &str =
        "search synth\nnoise(scaleX: osc(sine, 0, 1, 1, 0, 1, speed: 2)).write(o0)\nrender(o0)";
    let (osc_type, min, max, speed, offset, seed) = oscillator_fields(dropped, "scaleX");
    assert_eq!(osc_type, 0);
    assert_eq!((min, max, speed, offset, seed), (0.0, 1.0, 2.0, 1.0, 0.0));
    let plan = compile_dsl(dropped, "osc.dsl").unwrap();
    assert!(plan.diagnostics.is_empty());

    let exact_mixed: &str = "search synth\nnoise(scaleX: osc(type: oscType.linear, 0.2, 0.8, 2, 0.1, 7)).write(o0)\nrender(o0)";
    let (osc_type, min, max, speed, offset, seed) = oscillator_fields(exact_mixed, "scaleX");
    assert_eq!(osc_type, 1);
    assert_eq!((min, max, speed, offset, seed), (0.2, 0.8, 2.0, 0.1, 7.0));
    let plan = compile_dsl(exact_mixed, "osc.dsl").unwrap();
    assert!(plan.diagnostics.is_empty());
}

#[test]
fn osc_follows_the_authority_for_excess_positionals_and_unresolved_types() {
    // The authority's parser fills the six slots and drops every further
    // positional, with no diagnostic.
    for (call, osc_type, expected) in [
        (
            "osc(oscKind.sine, 0, 1, 1, 0, 1, 999)",
            0,
            (0.0, 1.0, 1.0, 0.0, 1.0),
        ),
        (
            "osc(oscKind.sine, 0, 1, 1, 0, 1, 999, 5)",
            0,
            (0.0, 1.0, 1.0, 0.0, 1.0),
        ),
        (
            "osc(oscKind.sine, 0, 1, 1, 0, 1, unknownVar)",
            0,
            (0.0, 1.0, 1.0, 0.0, 1.0),
        ),
        (
            "osc(type: oscKind.sine, 0, 1, 1, 0, 1, 999)",
            0,
            (0.0, 1.0, 1.0, 0.0, 1.0),
        ),
        (
            "osc(type: oscType.linear, 0, 1, 1, 0, 1, 7)",
            1,
            (0.0, 1.0, 1.0, 0.0, 1.0),
        ),
        (
            "osc(oscKind.tri, 0.2, 0.8, 2, 0.1, 3, 99)",
            1,
            (0.2, 0.8, 2.0, 0.1, 3.0),
        ),
        (
            "osc(sine, 0, 1, 1, 0, 1, speed: 2)",
            0,
            (0.0, 1.0, 2.0, 1.0, 0.0),
        ),
    ] {
        let source = &format!("search synth\nnoise(scaleX: {call}).write(o0)\nrender(o0)");
        let (osc_type_value, min, max, speed, offset, seed) = oscillator_fields(source, "scaleX");
        assert_eq!(osc_type_value, osc_type, "{call}");
        assert_eq!((min, max, speed, offset, seed), expected, "{call}");
        let plan = compile_dsl(source, "osc.dsl").unwrap();
        assert!(
            plan.diagnostics.is_empty(),
            "{call}: {:?}",
            plan.diagnostics
        );
    }
}

#[test]
fn a_non_oscillator_osc_call_falls_back_by_parameter_type() {
    let compile = |body: &str| {
        compile_dsl(
            &format!("search synth, filter\n{body}\nrender(o0)"),
            "osc.dsl",
        )
    };

    // Member parameters fall back to their declared default without S002;
    // string parameters reject with S001.
    let palette_fallback = compile("noise().palette(index: osc(sine)).write(o0)").unwrap();
    let palette_default = compile("noise().palette().write(o0)").unwrap();
    let param = |plan: &noisemaker_cpu::RenderPlan, func: &str, name: &str| {
        plan.chains()
            .into_iter()
            .flat_map(|chain| &chain.steps)
            .find_map(|step| match step {
                RenderStep::Effect {
                    effect_id, params, ..
                } if effect_id.ends_with(&format!("/{func}")) => Some(params[name].clone()),
                _ => None,
            })
            .unwrap_or_else(|| panic!("expected a {func} step"))
    };
    assert_eq!(
        param(&palette_fallback, "palette", "index"),
        param(&palette_default, "palette", "index")
    );
    assert!(palette_fallback.diagnostics.is_empty());

    let string_error = compile("noise().text(text: osc(sine)).write(o0)").unwrap_err();
    assert_eq!(string_error.code, Some("S001"));
    assert!(
        string_error
            .message
            .contains("String parameter 'text' requires a quoted string literal, got Call")
    );

    // Diagnostics follow parameter definition order regardless of argument
    // write order.
    let ordered_a =
        compile("noise(scaleX: osc(sine, 0, 1), octaves: osc(sine)).write(o0)").unwrap();
    let ordered_b =
        compile("noise(octaves: osc(sine), scaleX: osc(sine, 0, 1)).write(o0)").unwrap();
    let expected_order = vec![
        out_of_range_diagnostic("octaves", "noise"),
        out_of_range_diagnostic("scaleX", "noise"),
    ];
    assert_eq!(ordered_a.diagnostics, expected_order);
    assert_eq!(ordered_b.diagnostics, expected_order);

    for (call, expected) in [
        ("osc(sine, min: 0.2)", (0.2, 1.0, 1.0, 0.0, 1.0)),
        ("osc(min: 0.2)", (0.2, 1.0, 1.0, 0.0, 1.0)),
        ("osc()", (0.0, 1.0, 1.0, 0.0, 1.0)),
    ] {
        let source = &format!("search synth\nnoise(scaleX: {call}).write(o0)\nrender(o0)");
        let (_, min, max, speed, offset, seed) = oscillator_fields(source, "scaleX");
        assert_eq!((min, max, speed, offset, seed), expected, "{call}");
        let plan = compile_dsl(source, "osc.dsl").unwrap();
        assert!(plan.diagnostics.is_empty(), "{call}");
    }

    // A string literal type, directly or through a let, rejects with S001.
    for source in [
        "search synth\nnoise(scaleX: osc(type: \"sine\")).write(o0)\nrender(o0)",
        "search synth\nlet s = \"sine\"\nnoise(scaleX: osc(type: s)).write(o0)\nrender(o0)",
    ] {
        let error = compile_dsl(source, "osc.dsl").unwrap_err();
        assert_eq!(error.code, Some("S001"), "{source}");
        assert!(
            error
                .message
                .contains("String literal not allowed for osc() type: 'sine'"),
            "{error}"
        );
    }

    for (source, expected) in [
        (
            "search synth\nnoise(scaleX: osc(type: \"\")).write(o0)\nrender(o0)",
            "String literal not allowed for osc() type: '[String]'",
        ),
        (
            "search synth\nnoise(scaleX: osc(type: \"type\")).write(o0)\nrender(o0)",
            "String literal not allowed for osc() type",
        ),
    ] {
        let error = compile_dsl(source, "osc.dsl").unwrap_err();
        assert_eq!(error.code, Some("S001"), "{source}");
        assert_eq!(error.message, expected, "{source}");
    }

    // Unknown keywords on an oscillator still reject.
    let error = compile_dsl(
        "search synth\nnoise(scaleX: osc(oscKind.sine, foo: 1)).write(o0)\nrender(o0)",
        "osc.dsl",
    )
    .unwrap_err();
    assert!(error.message.contains("unknown parameter 'foo'"), "{error}");
}

#[test]
fn an_unresolved_osc_type_falls_back_to_zero_with_its_label() {
    let cases: [(&str, Option<&str>); 18] = [
        ("oscType.nope", Some("oscType.nope")),
        ("oscKind.nope", Some("oscKind.nope")),
        ("foo.bar", Some("foo.bar")),
        ("oscKind.sine.x", Some("oscKind.sine.x")),
        ("zzz", Some("zzz")),
        ("linear", Some("linear")),
        ("9", Some("9")),
        ("2.5", Some("2.5")),
        ("-1", Some("-1")),
        ("true", Some("true")),
        ("false", Some("[Boolean]")),
        ("midiMode.polyPressure", Some("midiMode.polyPressure")),
        ("1 + 9", Some("10")),
        ("[1, 2]", Some("[ArrayLiteral]")),
        ("vec3(1, 2, 3)", Some("vec3")),
        ("#ff0000", Some("1,0,0,1")),
        ("osc(type: sine)", Some("[Oscillator]")),
        ("osc(sine)", None),
    ];
    for (type_expression, label) in cases {
        let source = &format!(
            "search synth\nnoise(scaleX: osc(type: {type_expression})).write(o0)\nrender(o0)"
        );
        let plan = compile_dsl(source, "osc.dsl").unwrap();
        assert_eq!(
            oscillator_fields(source, "scaleX").0,
            0,
            "{type_expression}"
        );
        assert_eq!(
            plan.diagnostics,
            vec![unresolved_type_diagnostic(label)],
            "{type_expression}: {:?}",
            plan.diagnostics
        );
    }
}

// A type that names a registered effect's enum member or a palette choice
// resolves through the registry tables.
#[test]
fn an_osc_type_resolves_registered_enum_members_and_palette_choices() {
    for (type_expression, osc_type) in [
        ("synth.noise.colorMode.rgb", 1),
        ("palette.fiveG", 2),
        ("tri", 1),
        ("sine", 0),
        ("0", 0),
    ] {
        let source = &format!(
            "search synth\nnoise(scaleX: osc(type: {type_expression})).write(o0)\nrender(o0)"
        );
        assert_eq!(
            oscillator_fields(source, "scaleX").0,
            osc_type,
            "{type_expression}"
        );
        let plan = compile_dsl(source, "osc.dsl").unwrap();
        assert!(plan.diagnostics.is_empty(), "{type_expression}");
    }
}

// An osc() value bound to a let keeps the sentinel across the binding, so a
// non-oscillator call stored in a let reports its consumer parameter.
#[test]
fn a_bound_non_oscillator_osc_call_falls_back_at_the_consumer() {
    let source = "search synth\nlet o = osc(sine, 0, 1)\nnoise(scaleX: o).write(o0)\nrender(o0)";
    let plan = compile_dsl(source, "osc.dsl").unwrap();
    assert_eq!(noise_param(source, "scaleX"), ParamValue::Float(75.0));
    assert_eq!(
        plan.diagnostics,
        vec![out_of_range_diagnostic("scaleX", "noise")]
    );
}

#[test]
fn string_parameters_with_choices_resolve_valid_values_and_reject_unknowns() {
    let compile_text = |args: &str| {
        let source = format!(
            "search synth, filter\nsolid(color: #000).text({args}).write(o0)\nrender(o0)\n"
        );
        compile_dsl(&source, "text_choices.dsl")
    };

    // A quoted value follows the CPU authority's normalizeValue: a choice key,
    // a dotted key or a choice value. A bare value must be a choice key.
    for (args, param, expected) in [
        ("font: sansSerif", "font", "sans-serif"),
        ("font: \"sansSerif\"", "font", "sans-serif"),
        ("font: \"textFont.sansSerif\"", "font", "sans-serif"),
        ("font: \"sans-serif\"", "font", "sans-serif"),
        ("font: nunito", "font", "Nunito"),
        ("font: \"Nunito\"", "font", "Nunito"),
        ("justify: left", "justify", "left"),
        ("justify: \"textJustify.right\"", "justify", "right"),
        ("justify: \"center\"", "justify", "center"),
        (
            "text: \"arbitrary text\", style: \"bold\"",
            "text",
            "arbitrary text",
        ),
    ] {
        let plan = compile_text(args).unwrap_or_else(|err| panic!("{args}: {err}"));
        let RenderStep::Effect { params, .. } = &plan.chain(0).steps[1] else {
            panic!("expected filter/text step");
        };
        assert_eq!(
            params[param],
            ParamValue::String(expected.into()),
            "{args} -> {param}"
        );
    }

    for (args, expected_param, expected_reason) in [
        (
            "font: textFont.sansSerif",
            "font",
            "requires a quoted string literal",
        ),
        (
            "justify: textJustify.right",
            "justify",
            "requires a quoted string literal",
        ),
        ("font: Nunito", "font", "invalid choice"),
        (
            "justify: textJustify.bogus",
            "justify",
            "requires a quoted string literal",
        ),
        (
            "font: textFont.bogus",
            "font",
            "requires a quoted string literal",
        ),
        ("justify: bogus", "justify", "invalid choice"),
        ("font: bogus", "font", "invalid choice"),
        ("justify: \"bogus\"", "justify", "must be one of"),
        (
            "justify: \"textJustify.bogus\"",
            "justify",
            "must be one of",
        ),
        ("font: \"invalid_font\"", "font", "must be one of"),
        ("font: \"textFont.Nunito\"", "font", "must be one of"),
        ("font: \"\"", "font", "must be one of"),
    ] {
        let err = compile_text(args).expect_err(&format!("expected failure for {args}"));
        assert!(
            err.message.contains(expected_param) && err.message.contains(expected_reason),
            "{args}: unexpected error: {}",
            err.message
        );
    }
}

// A quoted string literal is valid only on a `string` parameter. The pinned
// validator rejects it on every other typed parameter, directly or through a
// let binding.
#[test]
fn quoted_string_literals_reject_on_typed_parameters() {
    let compile = |source: &str| compile_dsl(source, "typing.dsl");
    let cases = [
        (
            "search synth\nnoise(type: \"simplex\").write(o0)\nrender(o0)\n",
            "String literal not allowed for numeric parameter 'type'",
        ),
        (
            "search synth\nnoise(scaleX: \"1.5\").write(o0)\nrender(o0)\n",
            "String literal not allowed for numeric parameter 'scaleX'",
        ),
        (
            "search synth\nlet t = \"simplex\"\nnoise(type: t).write(o0)\nrender(o0)\n",
            "String literal not allowed for numeric parameter 'type'",
        ),
        (
            "search synth\nlet s = \"1.5\"\nnoise(scaleX: s).write(o0)\nrender(o0)\n",
            "String literal not allowed for numeric parameter 'scaleX'",
        ),
        (
            "search synth, filter\nnoise().channel(channel: \"r\").write(o0)\nrender(o0)\n",
            "String literal not allowed for member/enum parameter 'channel'",
        ),
        (
            "search synth\nsolid(color: \"#ff0000\").write(o0)\nrender(o0)\n",
            "String literal not allowed for color parameter 'color'",
        ),
        (
            "search synth, filter\nnoise().lighting(heightMap: \"inputTex\").write(o0)\nrender(o0)\n",
            "String literal not allowed for surface parameter 'heightMap'",
        ),
        (
            "search synth3d, render\ncellularAutomata3d(source: \"vol1\", geoSource: geo1, volumeSize: x16).render3d().write(o0)\nrender(o0)\n",
            "String literal not allowed for volume parameter 'source'",
        ),
        (
            "search synth3d, render\ncellularAutomata3d(source: vol1, geoSource: \"geo1\", volumeSize: x16).render3d().write(o0)\nrender(o0)\n",
            "String literal not allowed for geometry parameter 'geoSource'",
        ),
        (
            "search synth\nnoise(scaleX: osc(type: \"sine\")).write(o0)\nrender(o0)\n",
            "String literal not allowed for osc() type: 'sine'",
        ),
        (
            "search synth\nlet s = \"sine\"\nnoise(scaleX: osc(type: s)).write(o0)\nrender(o0)\n",
            "String literal not allowed for osc() type: 'sine'",
        ),
    ];
    for (source, needle) in cases {
        let error = compile(source).unwrap_err();
        assert_eq!(error.code, Some("S001"), "{source}: {error}");
        assert!(error.message.contains(needle), "{source}: {error}");
    }
}

// Bare identifiers keep resolving on choice, member, surface, volume, geometry
// and float-choice parameters, and unquoted colors stay valid.
#[test]
fn bare_identifiers_still_resolve_on_choice_and_reference_parameters() {
    let compile = |source: &str| compile_dsl(source, "typing.dsl");
    for source in [
        "search synth\nnoise(type: simplex).write(o0)\nrender(o0)\n",
        "search synth\nsolid(color: #ff0000).write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise().channel(channel: r).write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise().palette(rotation: fwd).write(o0)\nrender(o0)\n",
        "search synth, filter\nnoise().lighting(heightMap: inputTex).write(o0)\nrender(o0)\n",
        "search synth, filter\nsolid().text(text: \"hi\", justify: center).write(o0)\nrender(o0)\n",
        "search synth3d, render\ncellularAutomata3d(source: vol1, geoSource: geo1, volumeSize: x16).render3d().write(o0)\nrender(o0)\n",
    ] {
        compile(source).unwrap_or_else(|error| panic!("{source}: {error}"));
    }
}

// A bare identifier on a string parameter without choices takes the pinned
// validator's own diagnostic: S001 with "got Ident". `filter/text.text` and
// `filter/text.style` declare no choices.
#[test]
fn bare_identifiers_on_choice_less_string_parameters_take_the_reference_diagnostic() {
    let compile = |args: &str| {
        compile_dsl(
            &format!("search synth, filter\nsolid().text({args}).write(o0)\nrender(o0)\n"),
            "text_bare.dsl",
        )
    };
    for (args, name) in [("text: hello", "text"), ("style: italic", "style")] {
        let error = compile(args).unwrap_err();
        assert_eq!(error.code, Some("S001"), "{args}: {error}");
        assert!(
            error.message.contains(&format!(
                "String parameter '{name}' requires a quoted string literal, got Ident"
            )),
            "{args}: {error}"
        );
    }
}

// Upstream resolveCall leaves a call unchanged when the name's symbol holds a
// value: `let noise = 5` leaves the noise effect callable, and the binding is
// substituted only in value positions. A callable partial or alias of the same
// name keeps the merge and rename behaviour. A binding name that answers no
// effect keeps refusing the call.
#[test]
fn value_let_bindings_sharing_effect_names_keep_calls_callable() {
    let noise_step =
        effect_step("search synth\nlet noise = 10\nnoise(scaleX: noise).write(o0)\nrender(o0)");
    assert!(matches!(
        noise_step,
        RenderStep::Effect { ref effect_id, ref params, .. }
            if effect_id == "synth/noise" && params["scaleX"] == ParamValue::Float(10.0)
    ));

    let blur_plan = compile_dsl(
        "search synth, filter\nlet blur = 4\nnoise().blur(radiusX: blur).write(o0)\nrender(o0)",
        "blur.dsl",
    )
    .unwrap();
    assert!(matches!(
        &blur_plan.chain(0).steps[1],
        RenderStep::Effect { effect_id, params, .. }
            if effect_id == "filter/blur" && params["radiusX"] == ParamValue::Float(4.0)
    ));

    let from_step = effect_step(
        "search filter\nlet noise = 10\nfrom(synth, noise(scaleX: noise)).write(o0)\nrender(o0)",
    );
    assert!(matches!(
        from_step,
        RenderStep::Effect { ref effect_id, ref params, .. }
            if effect_id == "synth/noise" && params["scaleX"] == ParamValue::Float(10.0)
    ));

    let read_error = compile_dsl(
        "search synth\nlet read = 5\nsolid().write(o0)\nread(o0).write(o1)\nrender(o1)",
        "read.dsl",
    )
    .unwrap_err();
    assert_eq!(read_error.message, "Binding \"read\" is not callable");
    assert_eq!((read_error.line, read_error.column), (4, 1));
    assert_eq!(read_error.code, None);

    for (label, source, expected) in [
        (
            "default",
            "search synth, filter\nlet palette = 5\nsolid(color: #3366aa).palette().write(o0)\nrender(o0)",
            0,
        ),
        (
            "bound_var",
            "search synth, filter\nlet palette = 5\nsolid(color: #3366aa).palette(index: palette).write(o0)\nrender(o0)",
            5,
        ),
        (
            "member_enum",
            "search synth, filter\nlet palette = 5\nsolid(color: #3366aa).palette(index: palette.blueSkies).write(o0)\nrender(o0)",
            0,
        ),
        (
            "bare_choice",
            "search synth, filter\nlet palette = 5\nsolid(color: #3366aa).palette(index: blueSkies).write(o0)\nrender(o0)",
            0,
        ),
        (
            "numeric_literal",
            "search synth, filter\nlet palette = 5\nsolid(color: #3366aa).palette(index: 12).write(o0)\nrender(o0)",
            12,
        ),
    ] {
        let plan = compile_dsl(source, "palette.dsl").unwrap();
        assert!(
            matches!(
                &plan.chain(0).steps[1],
                RenderStep::Effect { effect_id, params, .. }
                    if effect_id == "filter/palette" && params["index"] == ParamValue::Int(expected)
            ),
            "{label}"
        );
    }

    for (label, source, expected) in [
        (
            "later_default",
            "search synth, filter\nsolid(color: #3366aa).palette().write(o0)\nlet palette = 5\nrender(o0)",
            7,
        ),
        (
            "later_bare_choice",
            "search synth, filter\nsolid(color: #3366aa).palette(index: blueSkies).write(o0)\nlet palette = 5\nrender(o0)",
            6,
        ),
    ] {
        let plan = compile_dsl(source, "palette.dsl").unwrap();
        assert!(
            matches!(
                &plan.chain(0).steps[1],
                RenderStep::Effect { effect_id, params, .. }
                    if effect_id == "filter/palette" && params["index"] == ParamValue::Int(expected)
            ),
            "{label}"
        );
    }
    let later_noise =
        effect_step("search synth\nnoise(scaleX: 3).write(o0)\nlet noise = 10\nrender(o0)");
    assert!(matches!(
        later_noise,
        RenderStep::Effect { ref effect_id, ref params, .. }
            if effect_id == "synth/noise" && params["scaleX"] == ParamValue::Float(3.0)
    ));

    for (source, message, line, column) in [
        (
            "search synth\nlet x = 1\nx().write(o0)\nrender(o0)",
            "Binding \"x\" is not callable",
            3,
            1,
        ),
        (
            "search synth\nlet blur = 4\nnoise().blur(radiusX: blur).write(o0)\nrender(o0)",
            "Binding \"blur\" is not callable",
            3,
            9,
        ),
    ] {
        let err = compile_dsl(source, "non_callable.dsl").unwrap_err();
        assert_eq!(err.message, message, "{source}: {err}");
        assert_eq!((err.line, err.column), (line, column), "{source}: {err}");
        assert_eq!(err.code, None, "{source}: {err}");
    }

    let err = compile_dsl(
        "search synth\nlet write = 5\nnoise().write(o0)\nrender(o0)",
        "reserved.dsl",
    )
    .unwrap_err();
    assert_eq!(err.message, "Binding \"write\" is not callable", "{err}");
    assert_eq!((err.line, err.column), (3, 9), "{err}");
    assert_eq!(err.code, None, "{err}");

    let plan = compile_dsl(
        "search synth, filter\nlet palette = palette(index: 3)\nsolid(color: #3366aa).palette().write(o0)\nrender(o0)",
        "palette.dsl",
    )
    .unwrap();
    assert!(
        matches!(
            &plan.chain(0).steps[1],
            RenderStep::Effect { effect_id, params, .. }
                if effect_id == "filter/palette" && params["index"] == ParamValue::Int(3)
        ),
        "partial_default"
    );

    let alias_step = effect_step("search synth\nlet n = noise\nn(scaleX: 7).write(o0)\nrender(o0)");
    assert!(matches!(
        alias_step,
        RenderStep::Effect { ref effect_id, ref params, .. }
            if effect_id == "synth/noise" && params["scaleX"] == ParamValue::Float(7.0)
    ));
    let partial_step =
        effect_step("search synth\nlet n = noise(scaleX: 7)\nn(octaves: 3).write(o0)\nrender(o0)");
    assert!(matches!(
        partial_step,
        RenderStep::Effect { ref effect_id, ref params, .. }
            if effect_id == "synth/noise"
                && params["scaleX"] == ParamValue::Float(7.0)
                && params["octaves"] == ParamValue::Int(3)
    ));

    let invert_plan = compile_dsl(
        "search synth, filter\nlet invert = 2\nnoise(scaleX: invert).invert().write(o0)\nrender(o0)",
        "invert.dsl",
    )
    .unwrap();
    assert!(matches!(
        &invert_plan.chain(0).steps[0],
        RenderStep::Effect { effect_id, params, .. }
            if effect_id == "synth/noise" && params["scaleX"] == ParamValue::Float(2.0)
    ));
    assert!(matches!(
        &invert_plan.chain(0).steps[1],
        RenderStep::Effect { effect_id, .. } if effect_id == "filter/invert"
    ));

    let twice_bound = effect_step(
        "search synth\nlet scale = 7\nnoise(scaleX: scale, scaleY: scale).write(o0)\nrender(o0)",
    );
    assert!(matches!(
        twice_bound,
        RenderStep::Effect { ref effect_id, ref params, .. }
            if effect_id == "synth/noise"
                && params["scaleX"] == ParamValue::Float(7.0)
                && params["scaleY"] == ParamValue::Float(7.0)
    ));

    let shadowed_partial = effect_step(
        "search synth\nlet noise = 5\nlet partial = noise(scaleX: 3)\npartial(scaleY: 9).write(o0)\nrender(o0)",
    );
    assert!(matches!(
        shadowed_partial,
        RenderStep::Effect { ref effect_id, ref params, .. }
            if effect_id == "synth/noise"
                && params["scaleX"] == ParamValue::Float(3.0)
                && params["scaleY"] == ParamValue::Float(9.0)
    ));

    let nope_error = compile_dsl(
        "search synth\nlet nope = 5\nnope(scaleX: 1).write(o0)\nrender(o0)",
        "nope.dsl",
    )
    .unwrap_err();
    assert_eq!(nope_error.message, "Binding \"nope\" is not callable");
    assert_eq!((nope_error.line, nope_error.column), (3, 1));
    assert_eq!(nope_error.code, None);
}

// --- DSL control flow (the pinned CPU range 558af8c4..8827c2f9) -----------------

// The compiled top-level statement kinds, with a chain named as the authority
// names it.
fn control_kinds(plan: &noisemaker_cpu::RenderPlan) -> Vec<&'static str> {
    plan.statements
        .iter()
        .map(|statement| match statement {
            CompiledStatement::Chain(_) => "chain",
            CompiledStatement::Branch { .. } => "branch",
            CompiledStatement::Return { .. } => "return",
            CompiledStatement::Break { .. } => "break",
            CompiledStatement::Continue { .. } => "continue",
        })
        .collect()
}

const UNARY_PLUS_CHANCE: &str = "search synth, filter\nnoise().write(o0)\nif (+chance(0.5)) {\n  noise().write(o1)\n}\nrender(o0)";

#[test]
fn control_flow_statements_compile_into_plans_as_the_authority_accepts_them() {
    let accepted: &[(&str, &[&str])] = &[
        (
            "search synth\nlet x = synth.noise\nlet y = x\nif (y.type.simplex) {}\nrender(o0)",
            &["branch"],
        ),
        (
            "search synth\nlet x = synth.noise.type\nlet y = x\nif (y.simplex) {}\nrender(o0)",
            &["branch"],
        ),
        (UNARY_PLUS_CHANCE, &["chain", "branch"]),
        (
            "search synth\nnoise().write(o0)\nif (chance(0.5)) {\n  noise().write(o1)\n}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nnoise().write(o0)\nif (1) {\n  let x = 2\n  noise(scaleX: x).write(o1)\n} elif (0) {\n  break\n} else {\n  return\n}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nnoise().write(o0)\nreturn\nrender(o0)",
            &["chain", "return"],
        ),
        (
            "search synth\nnoise().write(o0)\nreturn undefinedName\nrender(o0)",
            &["chain", "return"],
        ),
        (
            "search synth\nnoise().write(o0)\ncontinue\nrender(o0)",
            &["chain", "continue"],
        ),
        (
            "search synth\nlet a = 3\nnoise().write(o0)\nif (a) {\n  noise().write(o1)\n}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nnoise().write(o0)\nif (time) {\n  noise().write(o1)\n}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nnoise().write(o0)\nif (\"s\") {\n  noise().write(o1)\n}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nnoise().write(o0)\nif (oscKind.sine) {\n  noise().write(o1)\n}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nnoise().write(o0)\nif (synth.noise.type.simplex) {\n  noise().write(o1)\n}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nnoise().write(o0)\nif (palette.blueSkies) {\n  noise().write(o1)\n}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nnoise().write(o0)\nif (bogusEffect().blur()) {\n  noise().write(o1)\n}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nnoise().write(o0)\nif (1) {\n  if (0) {\n    noise().write(o1)\n  } else {\n    continue\n  }\n}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nnoise().write(o0)\nif (1) {} elif (0) {} else {}\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth;\nnoise().write(o0);\nif (1) { noise().write(o1);; };\nrender(o0)",
            &["chain", "branch"],
        ),
        (
            "search synth\nlet x = foo.return\nnoise().write(o0)\nrender(o0)",
            &["chain"],
        ),
    ];
    for (source, kinds) in accepted {
        let plan =
            compile_dsl(source, "control.dsl").unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(control_kinds(&plan), *kinds, "{source}");
        assert_eq!(plan.render_surface.as_deref(), Some("o0"), "{source}");
    }
}

#[test]
fn an_if_keeps_its_condition_branches_and_block_scoped_lets() {
    let program = compile_dsl(
        "search synth\nlet x = 5\nnoise().write(o0)\nif (1) {\n  let x = 2\n  noise(scaleX: x).write(o1)\n} elif (0) {\n  break\n} else {\n  return 3\n}\nnoise(scaleX: x).write(o2)\nrender(o0)",
        "branch.dsl",
    )
    .unwrap();
    assert_eq!(control_kinds(&program), ["chain", "branch", "chain"]);
    let CompiledStatement::Branch {
        condition,
        then,
        elif,
        otherwise,
        ..
    } = &program.statements[1]
    else {
        panic!("expected a branch");
    };
    assert_eq!(condition, &DslValue::Number(1.0));
    let CompiledStatement::Chain(first) = &then[0] else {
        panic!("expected a chain in the then block");
    };
    let RenderStep::Effect { params, .. } = &first.steps[0] else {
        panic!("expected an effect step");
    };
    assert_eq!(params["scaleX"], ParamValue::Float(2.0));
    assert_eq!(elif.len(), 1);
    assert_eq!(elif[0].condition, DslValue::Number(0.0));
    assert_eq!(control_kinds_of(&elif[0].then), ["break"]);
    let CompiledStatement::Return { value, .. } = &otherwise[0] else {
        panic!("expected a return in the else block");
    };
    assert_eq!(value, &Some(DslValue::Number(3.0)));
    // The block's `let x = 2` does not reach the statement after the block.
    let RenderStep::Effect { params, .. } = &program.chain(1).steps[0] else {
        panic!("expected an effect step after the block");
    };
    assert_eq!(params["scaleX"], ParamValue::Float(5.0));
}

// The kinds of one compiled block, for branch bodies.
fn control_kinds_of(statements: &[CompiledStatement]) -> Vec<&'static str> {
    statements
        .iter()
        .map(|statement| match statement {
            CompiledStatement::Chain(_) => "chain",
            CompiledStatement::Branch { .. } => "branch",
            CompiledStatement::Return { .. } => "return",
            CompiledStatement::Break { .. } => "break",
            CompiledStatement::Continue { .. } => "continue",
        })
        .collect()
}

#[test]
fn the_render_surface_defaults_to_the_last_write_including_writes_inside_control_flow() {
    let plan = compile_dsl(
        "search synth\nif (true) {\n  noise().write(o1)\n}",
        "surface.dsl",
    )
    .unwrap();
    assert_eq!(plan.render_surface.as_deref(), Some("o1"));
}

#[test]
fn control_flow_errors_follow_the_authority_and_a_unary_minus_on_a_call_is_still_refused() {
    let refused: &[(&str, Option<&str>, &str)] = &[
        (
            "search synth\nlet a = noise\nif (a.type.simplex) {}\nrender(o0)",
            Some("S001"),
            "Unknown enum path: 'a.type.simplex'",
        ),
        (
            "search synth\nlet x = noise\nlet y = x\nif (y) {}\nrender(o0)",
            Some("S003"),
            "Variable used before assignment: 'noise'",
        ),
        (
            "search synth\nif (noise(scaleX: t)) {}\nlet t = 4\nrender(o0)",
            Some("S003"),
            "Variable used before assignment: 't'",
        ),
        (
            "search synth\nif (1) { let x = 5 } elif (x) {}\nrender(o0)",
            Some("S003"),
            "Variable used before assignment: 'x'",
        ),
        (
            "search synth\nif (oscKind.return) {}\nrender(o0)",
            Some("S001"),
            "Unknown enum path: 'oscKind.return'",
        ),
        (
            "search synth\nif (oscKind.o0) {}\nrender(o0)",
            Some("S001"),
            "Unknown enum path: 'oscKind.o0'",
        ),
        (
            "search synth\nnoise().write(o0)\nif (-chance(0.5)) {\n  noise().write(o1)\n}\nrender(o0)",
            None,
            "Expected number",
        ),
        (
            "search synth\nnoise().write(o0)\nif (undefinedName) {\n  noise().write(o1)\n}\nrender(o0)",
            Some("S003"),
            "Variable used before assignment: 'undefinedName'",
        ),
        (
            "search synth\nnoise().write(o0)\nif (b) {\n  noise().write(o1)\n}\nlet b = 1\nrender(o0)",
            Some("S003"),
            "Variable used before assignment: 'b'",
        ),
        (
            "search synth\nnoise().write(o0)\nreturn b\nlet b = 1\nrender(o0)",
            Some("S003"),
            "Variable used before assignment: 'b'",
        ),
        (
            "search synth\nnoise().write(o0)\nif (noise) {\n  noise().write(o1)\n}\nrender(o0)",
            Some("S003"),
            "Variable used before assignment: 'noise'",
        ),
        (
            "search synth\nnoise().write(o0)\nif (oscKind.bogus) {\n  noise().write(o1)\n}\nrender(o0)",
            Some("S001"),
            "Unknown enum path: 'oscKind.bogus'",
        ),
        (
            "search synth\nnoise().write(o0)\nelif (1) {\n}\nrender(o0)",
            None,
            "Expected effect or IO function name",
        ),
        (
            "search synth\nnoise().write(o0)\nif 1 {\n}\nrender(o0)",
            None,
            "Expected \"(\"",
        ),
        (
            "search synth\nnoise().write(o0)\nif (1) {\n  render(o0)\n}",
            None,
            "Expected effect or IO function name",
        ),
        (
            "search synth\nnoise().write(o0)\nif (1) {\n  noise().write(o1)\n",
            None,
            "Expected '}'",
        ),
        (
            "search synth\nlet if = 1\nnoise().write(o0)\nrender(o0)",
            None,
            "Expected binding name after let",
        ),
    ];
    for (source, code, message) in refused {
        let error = match compile_dsl(source, "control.dsl") {
            Err(error) => error,
            Ok(_) => panic!("{source} must be refused"),
        };
        assert_eq!(error.code, *code, "{source}");
        assert!(
            error.message.contains(message),
            "{source}: {}",
            error.message
        );
    }
}

#[test]
fn control_flow_without_a_surface_compiles_but_fails_before_rendering() {
    let options = RenderOptions {
        width: 2,
        height: 2,
        ..RenderOptions::default()
    };
    let mut renderer = CpuRenderer::new().unwrap();
    for statement in ["if (true) {}", "return", "continue", "break"] {
        let source = format!("search synth\n{statement}");
        let plan = compile_dsl(&source, "control.dsl").unwrap();
        assert_eq!(plan.render_surface, None, "{source}");
        let keyword = statement.split(' ').next().unwrap();
        let message = format!("The runtime does not yet execute control flow ('{keyword}')");
        let error = renderer.render(&source, &options).unwrap_err();
        assert_eq!(error.to_string(), message, "{source}");
    }
}

#[test]
fn a_program_with_control_flow_does_not_render_as_the_authority_runtime_refuses_it() {
    let options = RenderOptions {
        width: 2,
        height: 2,
        ..RenderOptions::default()
    };
    let mut renderer = CpuRenderer::new().unwrap();
    let error = renderer.render(UNARY_PLUS_CHANCE, &options).unwrap_err();
    assert_eq!(
        error.to_string(),
        "The runtime does not yet execute control flow ('if')"
    );
    let source = "search synth\nnoise().write(o0)\nreturn\nrender(o0)";
    let error = renderer.render(source, &options).unwrap_err();
    assert_eq!(
        error.to_string(),
        "The runtime does not yet execute control flow ('return')"
    );
}
