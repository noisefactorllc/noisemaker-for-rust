use std::collections::BTreeMap;

use noisemaker_cpu::{
    AutomationField, DslChainElement, DslValue, ParamValue, RenderStep, SurfaceBinding, TokenKind,
    catalog::effect_catalog, compile_dsl, parse_dsl, tokenize_dsl,
};

fn first_call(ast: &noisemaker_cpu::DslProgram) -> &noisemaker_cpu::DslCall {
    match &ast.chains[0].calls[0] {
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
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[1] else {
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
fn parser_rejects_mixed_arguments_at_the_conflicting_token() {
    let named_then_positional =
        parse_dsl("search synth; solid(color:#fff, .5).write(o0)", "mixed.dsl").unwrap_err();
    assert!(named_then_positional.message.contains("Cannot mix"));
    assert_eq!(named_then_positional.source_name, "mixed.dsl");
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
        .chains
        .into_iter()
        .flat_map(|chain| chain.steps)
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
    ] = &expanded.chains[0].steps[..]
    else {
        panic!("expanded shape")
    };
    let [
        RenderStep::Effect {
            params: partial_params,
            ..
        },
        _,
    ] = &partial.chains[0].steps[..]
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
    let RenderStep::Effect { params, .. } = &reassigned.chains[0].steps[0] else {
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
        "search synth; solid(color:vec2(1,0)).write(o0)",
        "search synth; noise(scaleX:1/0).write(o0)",
        "search synth; solid(alpha:2).write(o0)",
        "search synth; solid(nope:1).write(o0)",
    ] {
        assert!(compile_dsl(source, "strict.dsl").is_err(), "{source}");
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
    assert_eq!(plan.render_surface, "o1");
    let explicit = compile_dsl(
        "search synth; solid().write(o0); solid().write(o1); render(o0)",
        "render.dsl",
    )
    .unwrap();
    assert_eq!(explicit.render_surface, "o0");
    assert!(compile_dsl("search synth", "empty.dsl").is_err());
    let unwritten = compile_dsl("search synth; render(o7)", "unwritten.dsl").unwrap();
    assert_eq!(unwritten.render_surface, "o7");
}

#[test]
fn compiler_allows_surface_only_mixer_to_begin_a_chain() {
    let plan = compile_dsl(
        "search mixer; channelCombine(rTex:o0, gTex:o1, bTex:o2).write(o3)",
        "surface-only.dsl",
    )
    .unwrap();
    let RenderStep::Effect { surface_params, .. } = &plan.chains[0].steps[0] else {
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
            let RenderStep::Effect { params, .. } = &plan.chains[0].steps[1] else {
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
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[1] else {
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
    } = &baseline.chains[0].steps[0]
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
            let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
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
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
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
    let RenderStep::Effect { params: first, .. } = &plan.chains[0].steps[0] else {
        panic!("expected an effect step");
    };
    let RenderStep::Effect { params: second, .. } = &plan.chains[1].steps[0] else {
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
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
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
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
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

// --- GAP-060: arithmetic folds at parse time and requires numeric operands ----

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
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(params["scaleX"], ParamValue::Float(expected), "{body}");
    }
}

// --- GAP-055: declaration-time cycles in partial and call lets ----------------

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
    plan.chains
        .iter()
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
    } = &plan.chains[0].steps[1]
    else {
        panic!("expected a write3d step");
    };
    assert_eq!((volume.as_str(), geometry.as_str()), ("vol0", "geo0"));
    // A one-argument read3d(vol) names a volume (or geometry) for a parameter.
    let named = |source: &str| {
        let plan = compile_dsl(source, "read3d.dsl").unwrap();
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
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
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[1] else {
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
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[1] else {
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
    let RenderStep::Effect { inline_chains, .. } = &plan.chains[0].steps[1] else {
        panic!("expected an effect step");
    };
    assert_eq!(inline_chains.len(), 1);
    assert_eq!(inline_chains[0].surface, "inline:0");
    assert_eq!(
        step_ids(&noisemaker_cpu::RenderPlan {
            search: Vec::new(),
            chains: vec![inline_chains[0].chain.clone()],
            render_surface: "inline:0".into(),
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
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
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
    for (chain, ids) in plan.chains.iter().zip(expected) {
        assert_eq!(
            chain.steps.iter().map(id).collect::<Vec<_>>(),
            ids.iter().map(|v| v.map(str::to_owned)).collect::<Vec<_>>()
        );
    }
    assert!(
        matches!(&plan.chains[1].steps[0], RenderStep::Read { skip: true, surface, .. } if surface == "o1")
    );
    assert!(matches!(
        &plan.chains[3].steps[0],
        RenderStep::Read3d { skip: true, .. }
    ));
    let RenderStep::Effect { inline_chains, .. } = &plan.chains[1].steps[1] else {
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
            plan.chains[0].steps[0],
            RenderStep::Effect { id: None, .. }
        ));
        assert!(matches!(
            plan.chains[0].steps[1],
            RenderStep::Write { id: None, .. }
        ));
        assert!(matches!(
            plan.chains[1].steps[0],
            RenderStep::Read {
                id: None,
                skip: false,
                ..
            }
        ));
    }
    for call in [
        "noise(1,_id:'n').write(o0)",
        "noise(_id:'n',1).write(o0)",
        "noise(_skip:true).write(o0)",
        "noise().write(o0,)",
        "noise().write(o0,_id:'w',)",
        "noise().write(surface:o0,_id:'w')",
        "noise().write(o0,other:1)",
        "read(o0,other:1).write(o0)",
        "read(o0,_skip:true).write(o0)",
        "noise3d().write3d(vol0,geo0,other:1)",
        "noise3d().write3d(vol0,geo0,_id:'w',)",
        "read3d(vol0,geo0,other:1).render3d().write(o0)",
    ] {
        assert!(
            compile_dsl(&format!("search synth,synth3d,render; {call}"), "io.dsl").is_err(),
            "{call}"
        );
    }
    let plan = compile_dsl(
        "search synth,mixer; noise().blendMode(tex:read(_id:'r',tex:o1,_skip:true)).write(o0)",
        "read.dsl",
    )
    .unwrap();
    assert!(
        matches!(&plan.chains[0].steps[1], RenderStep::Effect { surface_params, .. } if surface_params["tex"] == SurfaceBinding::Surface("o1".into()))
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
        "noise(12,seed:7)",
        "noise(seed:7,12)",
        "noise({seed:7})",
    ] {
        assert!(
            compile_dsl(&format!("search synth; {call}.write(o0)"), "list.dsl").is_err(),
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
        matches!(&plan.chains[0].steps[1], RenderStep::Effect { explicit_params, surface_params, .. }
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
    } = &plan.chains[0].steps[1]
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
    for chain in &plan.chains {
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
fn compiler_passes_nonfinite_member_numbers_and_let_bound_nulls_through() {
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
            assert_eq!(
                nonfinite_param(&bound_source, &effect_id, &param),
                ParamValue::Null,
                "{effect}: let x = {value}"
            );
        }
    }
    // A let-bound -0 resolves through the JSON clone to positive zero.
    for effect in ["channel", "palette"] {
        let (source, effect_id, param) = nonfinite_program(effect, true, "-0");
        assert_eq!(
            nonfinite_param(&source, &effect_id, &param),
            ParamValue::Int(0),
            "{source}"
        );
    }
}

#[test]
fn compiler_keeps_strict_validation_for_other_numeric_parameter_types() {
    // A let-bound non-finite number resolves to null, which float and int
    // parameters still reject; direct Infinity to an int parameter stays a
    // strict integer error.
    for source in [
        "search synth\nlet x = 1 / 0\nnoise(scaleX: x).write(o0)\nrender(o0)",
        "search synth\nnoise(octaves: 1 / 0).write(o0)\nrender(o0)",
    ] {
        assert!(compile_dsl(source, "strict.dsl").is_err(), "{source}");
    }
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
