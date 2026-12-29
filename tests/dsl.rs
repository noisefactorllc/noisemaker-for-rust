use std::collections::BTreeMap;

use noisemaker_cpu::{
    AutomationField, DslChainElement, DslValue, ParamValue, RenderStep, SurfaceBinding, TokenKind,
    catalog::effect_catalog, compile_dsl, parse_dsl, tokenize_dsl,
};

fn first_call(ast: &noisemaker_cpu::DslProgram) -> &noisemaker_cpu::DslCall {
    match &ast.chains[0].calls[0] {
        DslChainElement::Call(call) => call,
        _ => panic!("expected a top-level call"),
    }
}

#[test]
fn state_parameters_preserve_choices_bindings_and_argument_types() {
    let tokens = tokenize_dsl("() => frame % 2 > 0", "state").unwrap();
    assert_eq!(tokens[2].kind, TokenKind::Punctuation);
    assert_eq!(tokens[2].lexeme, "=>");
    assert_eq!(tokens[4].kind, TokenKind::Operator);
    assert_eq!(tokens[6].kind, TokenKind::Operator);
    for (body, index, name) in [
        ("noise(scaleX: time)", 0, "scaleX"),
        ("noise(octaves: frame)", 0, "octaves"),
        ("noise(wrap: time)", 0, "wrap"),
        ("osc2d(oscType: time)", 0, "oscType"),
        ("noise().channel(channel: time)", 1, "channel"),
        ("noise(colorMode: time)", 0, "colorMode"),
        ("noise().palette(index: time)", 1, "index"),
        ("let t = time\nnoise(scaleX: t)", 0, "scaleX"),
        ("let n = frame\nnoise(octaves: n)", 0, "octaves"),
        (
            "part p {\nlet k = 1\nnoise(scaleX: k)\n}\nuse(p, k: time)",
            0,
            "scaleX",
        ),
        ("noise(scaleX: pick(4, time))", 0, "scaleX"),
        ("noise(scaleX: deltaTime)", 0, "scaleX"),
    ] {
        let source = format!("search synth, filter\nseed 3\n{body}.write(o0)\nrender(o0)");
        let plan = compile_dsl(&source, "state").unwrap();
        assert!(
            matches!(&plan.chains[0].steps[index],RenderStep::Effect{params,..} if matches!(params[name],ParamValue::State(_))),
            "{body}"
        );
    }
    for (body, expected) in [
        ("let t = time\nnoise()", 75.0),
        ("let time=4\nnoise(scaleX: time)", 4.0),
        ("noise(scaleX: 2)", 2.0),
    ] {
        let step = effect_step(&format!("search synth\n{body}.write(o0)"));
        assert!(
            matches!(step, RenderStep::Effect{params,..} if params["scaleX"]==ParamValue::Float(expected)),
            "{body}"
        );
    }
    for body in [
        "noise(scaleX: missing)",
        "noise(scaleX: \"time\")",
        "noise(wrap: \"time\")",
        "osc2d(oscType: \"time\")",
        "noise(scaleX: () => resolution[2])",
        "noise(scaleX: () => \"frame\")",
    ] {
        assert!(
            compile_dsl(&format!("search synth\n{body}.write(o0)"), "state").is_err(),
            "{body}"
        );
    }
}

#[test]
fn directives_preserve_bounds_order_and_call_names() {
    for header in [
        "seed 4294967295; gamut p3; migration 6",
        "migration 6\ngamut p3\nseed 4294967295",
    ] {
        let source = format!("search synth\n{header}\nnoise().write(o0)");
        let ast = parse_dsl(&source, "directives").unwrap();
        assert_eq!(ast.seed, Some(u32::MAX));
        assert_eq!(ast.migration, Some(6));
        assert_eq!(ast.gamut, Some("p3"));
    }
    for (source, code, line) in [
        ("seed 1\nsearch synth", "P011", 1),
        ("search synth\nseed 1.0", "P011", 2),
        ("search synth\nseed 4294967296", "P011", 2),
        ("search synth\nseed 0\nseed 1", "P011", 3),
        ("search synth\ngamut srgb", "P012", 2),
        ("search synth\nlet a = 1\ngamut p3", "P012", 3),
        ("search synth\nmigration 0", "P013", 2),
        ("search synth\nnoise().write(o0)\nmigration 1", "P013", 3),
    ] {
        let err = parse_dsl(source, "directives").unwrap_err();
        assert!(err.message.starts_with(code), "{err}");
        assert_eq!(err.line, line);
    }
    for name in ["seed", "gamut", "migration"] {
        let ast = parse_dsl(&format!("search synth\n{name}().write(o0)"), "calls").unwrap();
        assert_eq!(first_call(&ast).name, name);
        assert_eq!((ast.seed, ast.gamut, ast.migration), (None, None, None));
    }
}

#[test]
fn inherited_seed_keys_cover_ids_partials_nested_inputs_and_named_seeds() {
    // Values recorded by the pinned CPU compiler with its onDraw observer.
    for (body, seeds) in [
        ("noise().write(o0)", vec![84]),
        ("noise(_seed: 2 + 3).write(o0)", vec![61]),
        ("noise(_seed:0).write(o0)", vec![86]),
        ("noise(_seed:2).write(o0)\nnoise().write(o1)", vec![28, 42]),
        (
            "let n = noise()\nn().write(o0)\nlet n = noise()\nn().write(o1)",
            vec![23, 19],
        ),
        ("noise(seed:7).write(o0)\nnoise().write(o1)", vec![7, 42]),
        (
            "noise(_id:\"x\").write(o0)\nnoise(_id:\"x\").write(o1)",
            vec![59, 42],
        ),
        (
            "noise().write(o0)\nnoise(_id:\"noise_1\").write(o1)",
            vec![64, 84],
        ),
        (
            "let a = noise()\na().write(o0)\na().write(o1)",
            vec![57, 57],
        ),
    ] {
        let source = format!("search synth\nseed 5\n{body}");
        let plan = compile_dsl(&source, "seeds").unwrap();
        let actual: Vec<_> = plan
            .chains
            .iter()
            .map(|chain| {
                let RenderStep::Effect { params, .. } = &chain.steps[0] else {
                    panic!()
                };
                params["seed"].clone()
            })
            .collect();
        assert_eq!(
            actual,
            seeds.into_iter().map(ParamValue::Int).collect::<Vec<_>>(),
            "{body}"
        );
        assert_eq!(
            plan.diagnostics.iter().any(|d| d.code == "S014"),
            body.contains("noise_1")
        );
    }
    let plan = compile_dsl(
        "search synth,mixer\nseed 5\nnoise().blendMode(blendTex:noise()).write(o0)",
        "inline",
    )
    .unwrap();
    let RenderStep::Effect { inline_chains, .. } = &plan.chains[0].steps[1] else {
        panic!()
    };
    let RenderStep::Effect {
        params,
        inherited_seeds,
        explicit_params,
        ..
    } = &inline_chains[0].chain.steps[0]
    else {
        panic!()
    };
    assert_eq!(params["seed"], ParamValue::Int(32));
    assert_eq!(inherited_seeds, &["seed"]);
    assert!(!explicit_params.iter().any(|name| name == "seed"));
    let plan = compile_dsl("search synth,render,points\nseed 5\nnoise().pointsEmit(iterationCount:1).life().pointsRender().write(o0)", "named").unwrap();
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[2] else {
        panic!()
    };
    assert_eq!(params["matrixSeed"], ParamValue::Int(167));
}

#[test]
fn let_call_ids_override_the_binding_key_until_claimed() {
    for (binding, calls, expected, warning) in [
        (
            "noise()",
            "a(_id:\"x\").write(o0)\na(_id:\"y\").write(o1)",
            vec![38, 7],
            None,
        ),
        (
            "noise()",
            "a(_id:\"x\").write(o0)\na(_id:\"x\").write(o1)",
            vec![38, 57],
            Some("S010"),
        ),
        (
            "noise()",
            "a(_id:\"noise_1\").write(o0)",
            vec![77],
            Some("S014"),
        ),
        (
            "noise(_id:\"y\")",
            "a(_id:\"y\").write(o0)",
            vec![87],
            Some("S014"),
        ),
    ] {
        let source = format!("search synth\nseed 5\nlet a = {binding}\n{calls}");
        let plan = compile_dsl(&source, "let-key").unwrap();
        let seeds: Vec<_> = plan
            .chains
            .iter()
            .map(|chain| {
                let RenderStep::Effect { params, .. } = &chain.steps[0] else {
                    panic!()
                };
                params["seed"].clone()
            })
            .collect();
        assert_eq!(
            seeds,
            expected
                .into_iter()
                .map(ParamValue::Int)
                .collect::<Vec<_>>(),
            "{source}"
        );
        assert_eq!(
            plan.diagnostics
                .iter()
                .map(|d| d.code.as_str())
                .collect::<Vec<_>>(),
            warning.into_iter().collect::<Vec<_>>()
        );
    }
}

#[test]
fn point_texture_aliases_keep_the_canonical_draw_key() {
    for (effect, seed) in [("dla", 98), ("flow", 13), ("physarum", 95)] {
        for name in ["heightTex", "fieldTex"] {
            let source = format!(
                "search synth,render,points\nseed 5\nnoise().pointsEmit(stateSize:64).{effect}({name}:noise()).pointsRender().write(o0)"
            );
            let plan = compile_dsl(&source, "texture-key").unwrap();
            let RenderStep::Effect { inline_chains, .. } = &plan.chains[0].steps[2] else {
                panic!()
            };
            let RenderStep::Effect { params, .. } = &inline_chains[0].chain.steps[0] else {
                panic!()
            };
            assert_eq!(params["seed"], ParamValue::Int(seed), "{source}");
            assert_eq!(
                plan.diagnostics.iter().any(|d| d.code == "S007"),
                name == "fieldTex"
            );
        }
    }
}

#[test]
fn element_seed_rejects_non_constant_or_invalid_arguments() {
    for seed in ["-1", "0.5", "4294967296", "1/0", "t", "true"] {
        let source = format!("search synth\nlet t = 1\nnoise(_seed:{seed}).write(o0)");
        let err = compile_dsl(&source, "scope").unwrap_err();
        assert!(err.message.starts_with("S012: _seed"), "{seed}: {err}");
    }
}

#[test]
fn keyed_draws_match_the_reference_for_numbers_choices_colors_and_arithmetic() {
    let render = |body: &str| {
        let source = format!("search synth\nseed 5\n{body}.write(o0)");
        let RenderStep::Effect { params, .. } = effect_step(&source) else {
            panic!()
        };
        params
    };
    let params = render(
        "noise(scaleX:rand(1,100), octaves:randInt(1,8), type:pick(choices(noise,type)), ridges: chance(0.5))",
    );
    assert_eq!(
        params["scaleX"],
        ParamValue::Float(70.60024636983871_f64 as f32)
    );
    assert_eq!(params["octaves"], ParamValue::Int(4));
    assert_eq!(params["type"], ParamValue::Int(0));
    assert_eq!(params["ridges"], ParamValue::Bool(false));
    assert_eq!(params["seed"], ParamValue::Int(84));
    for (body, expected) in [
        ("let a = rand(1,10)\nnoise(scaleX:a)", 3.917447328567505_f64),
        ("noise(scaleX:1 + rand(3,50)*2)", 55.301936745643616),
        (
            "noise(scaleX:rand(min:1,max:100,seed:8))",
            26.62310892343521,
        ),
    ] {
        assert_eq!(
            render(body)["scaleX"],
            ParamValue::Float(expected as f32),
            "{body}"
        );
    }
    assert_eq!(
        render("solid(color:randColor())")["color"],
        ParamValue::Vector(vec![202.0 / 255.0, 232.0 / 255.0, 84.0 / 255.0, 1.0])
    );
}

#[test]
fn invalid_draw_values_fail_at_the_call() {
    for expr in [
        "rand(1)",
        "randInt(1.5,3)",
        "rand(lo:3)",
        "pick()",
        "chance(2)",
        "rand(seed:4294967296)",
        "choices(noise,type)",
        "pick(choices(noise,nothing))",
    ] {
        let source = format!("search synth\nnoise(scaleX:{expr}).write(o0)");
        let error = compile_dsl(&source, "random").unwrap_err();
        assert!(error.message.starts_with("S012"), "{expr}: {error}");
        assert_eq!(error.line, 2);
    }
}

#[test]
fn part_binding_chains_stop_before_the_next_tail() {
    let compile = |body: &str| compile_dsl(&format!("search synth,filter\n{body}"), "parts");
    let expected = compile("noise().blur().write(o0)").unwrap();
    for body in [
        "let f=posterize().invert()\n.blur()",
        "let f=posterize().invert().invert()\n// next element\n.blur()",
        "let f=posterize().invert() maybe(1){.blur()}",
        "let f=posterize().invert()\nmaybe(1){.blur()}",
        "let f=posterize().invert().maybe(1){.invert()}\n.blur()",
        "let f=posterize().invert().blur()\n.blur()",
    ] {
        let src = format!("part p {{ {body} }}\nnoise().use(p).write(o0)");
        assert_eq!(
            step_ids(&compile(&src).unwrap()),
            step_ids(&expected),
            "{src}"
        );
    }
    let invalid = "let f=posterize().invert() maybe(1){.blur()}\nnoise().write(o0)";
    assert!(compile(invalid).is_err());
}

#[test]
fn part_tail_can_start_with_subchain() {
    let compile =
        |body: &str| compile_dsl(&format!("search synth,filter\n{body}"), "parts").unwrap();
    let expected = compile("noise().invert().blur().write(o0)");
    let plan = compile(
        "part p { .subchain(name: \"s\") { .invert() } .blur() }\nnoise().use(p).write(o0)",
    );
    assert_eq!(step_ids(&plan), step_ids(&expected));
}

#[test]
fn part_tail_accepts_nested_maybe_and_keeps_its_scope() {
    let compile = |body: &str| compile_dsl(&format!("search synth,filter\n{body}"), "parts");
    for (outer, inner, effect) in [(1, 1, ".invert()"), (0, 1, ""), (1, 0, ""), (0, 0, "")] {
        let src =
            format!("noise().maybe({outer}) {{ maybe({inner}) {{ .invert() }} }}.blur().write(o0)");
        let expected = compile(&format!("noise(){effect}.blur().write(o0)")).unwrap();
        assert_eq!(
            step_ids(&compile(&src).unwrap()),
            step_ids(&expected),
            "{src}"
        );
    }
    assert!(compile("noise().maybe(1){maybe(1){noise().write(o1)}}.write(o0)").is_err());
    assert!(compile("part p {maybe(1){maybe(1){.invert()}}}\nnoise().use(p).write(o0)").is_err());
}

#[test]
fn part_pick_seed_can_precede_or_separate_candidates() {
    for args in ["1, seed: 4, 2", "seed: 4, 1, 2", "1, 2, seed: 4"] {
        let src = format!("search synth\nnoise(scaleX:pick({args})).write(o0)");
        let plan = compile_dsl(&src, "pick").unwrap();
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected generator")
        };
        assert_eq!(params["scaleX"], ParamValue::Float(2.0));
    }
    assert!(
        parse_dsl(
            "search synth\nnoise(scaleX:pick(1, other:4, 2)).write(o0)",
            "pick"
        )
        .is_err()
    );
}

#[test]
fn part_instances_use_local_names_and_caller_values() {
    let compile = |body: &str| {
        let source = format!("search synth,filter\nseed 5\n{body}");
        let plan = compile_dsl(&source, "parts").unwrap();
        plan.chains
            .into_iter()
            .map(|chain| {
                let RenderStep::Effect { params, .. } = &chain.steps[0] else {
                    panic!("expected generator")
                };
                (params["seed"].clone(), params["scaleX"].clone())
            })
            .collect::<Vec<_>>()
    };
    for (source, expected) in [
        (
            "part a {noise()}\nuse(a).write(o0)\nuse(a).write(o1)",
            vec![(10, 75.0), (61, 75.0)],
        ),
        (
            "part a {noise()}\nuse(a,_seed:7).write(o0)",
            vec![(81, 75.0)],
        ),
        (
            "part a {noise()}\nuse(a,_id:\"foo\").write(o0)",
            vec![(25, 75.0)],
        ),
        (
            "part a {noise()}\npart b {use(a)}\nuse(b).write(o0)",
            vec![(54, 75.0)],
        ),
        (
            "part a {noise().write(o0)\nnoise().write(o1)}\nuse(a)",
            vec![(10, 75.0), (19, 75.0)],
        ),
        (
            "part a {noise()}\npart b {noise(scaleX:8)}\nuse(pick(a,b)).write(o0)",
            vec![(10, 8.0)],
        ),
        (
            "part a {let k=1\nnoise(scaleX:k)}\nlet k=9\nuse(a,k:k).write(o0)\nnoise(scaleX:k).write(o1)",
            vec![(10, 9.0), (84, 9.0)],
        ),
        (
            "part a {let k=1\nnoise(scaleX:k)}\nuse(a,k:rand(1,100)).write(o0)",
            vec![(10, 24.386057555675507)],
        ),
    ] {
        let expected: Vec<_> = expected
            .into_iter()
            .map(|(seed, scale): (i32, f64)| {
                (ParamValue::Int(seed), ParamValue::Float(scale as f32))
            })
            .collect();
        assert_eq!(compile(source), expected, "{source}");
    }
    let plan = compile_dsl(
        "search synth,filter\npart a { .invert() }\nnoise().use(a).write(o0)",
        "tail",
    )
    .unwrap();
    assert_eq!(
        step_ids(&plan),
        vec!["synth/noise", "filter/invert", "write"]
    );
}

#[test]
fn part_errors_reject_invalid_scope_and_wrong_use_sites() {
    for (body, message) in [
        (
            "use(a).write(o0)\npart a {noise()}",
            "before it is declared",
        ),
        ("part a {noise()}\nseed 7", "P011"),
        ("part a {noise()}\ngamut p3", "P012"),
        ("part a {noise()}\nshaders 1", "before other statements"),
        ("part a {noise()}\nuse(a,x:1).write(o0)", "has no let"),
        ("part a {use(a)}\nuse(a).write(o0)", "circular"),
        ("part a {noise()}\nuse(a)", "continues a chain"),
        (
            "part a {noise().write(o0)}\nuse(a).write(o0)",
            "holds statements",
        ),
        (
            "part a {noise(_id:\"held\")}\nuse(a).write(o0)",
            "every use",
        ),
    ] {
        let err = compile_dsl(&format!("search synth\n{body}"), "parts").unwrap_err();
        assert!(err.message.contains(message), "{body}: {err}");
    }
}

#[test]
fn keyed_draws_follow_migration_sources_and_split_parents() {
    for (source, seed, scale, amount) in [
        (
            "noise(_drawOp:\"classicNoisedeck.noise\",scaleX:rand(1,100))",
            90,
            76.00808346271515_f64,
            0.1942693591117859_f64,
        ),
        ("noise()", 84, 75.0, 0.38249701261520386),
        (
            "noise(_drawOp:\"classicNoisedeck.noise\",_seed:7)",
            8,
            75.0,
            0.7152487635612488,
        ),
    ] {
        let source = format!(
            "search synth,filter\nseed 5\n{source}.refract(_drawOp:\"classicNoisedeck.noise\",amount:rand()).write(o0)"
        );
        let plan = compile_dsl(&source, "migration").unwrap();
        let steps = &plan.chains[0].steps;
        let RenderStep::Effect { params, .. } = &steps[0] else {
            panic!()
        };
        assert_eq!(params["seed"], ParamValue::Int(seed));
        assert_eq!(params["scaleX"], ParamValue::Float(scale as f32));
        let RenderStep::Effect { params, .. } = &steps[1] else {
            panic!()
        };
        assert_eq!(params["amount"], ParamValue::Float(amount as f32));
    }
    for (expr, code) in [
        ("\"other.noise\"", "S001"),
        ("\"default\"", "S001"),
        ("3", "S001"),
        ("pick(\"synth.noise\")", "S013"),
    ] {
        let source = format!("search synth\nnoise(_drawOp:{expr}).write(o0)");
        let error = compile_dsl(&source, "migration").unwrap_err();
        assert!(error.message.starts_with(code), "{expr}: {error}");
    }
}

#[test]
fn keyed_draws_preserve_value_declarations_and_partial_texture_keys() {
    let params = |body: &str| {
        let RenderStep::Effect { params, .. } =
            effect_step(&format!("search synth\nseed 3\n{body}.write(o0)"))
        else {
            panic!()
        };
        params
    };
    assert_eq!(
        params("let k=rand(1,10)\nlet j=k\nlet k=4\nnoise(scaleX:j)")["scaleX"],
        ParamValue::Float(6.033201694488525_f64 as f32)
    );
    assert_eq!(
        params("let n=noise(scaleX:rand(),scaleX:5)\nn()")["scaleX"],
        ParamValue::Float(5.0)
    );
    assert_eq!(
        params("noise(scaleX:rand(1),scaleX:3)")["scaleX"],
        ParamValue::Float(3.0)
    );
    let plan=compile_dsl("search synth,mixer\nseed 3\nlet t=noise(scaleX:3)\nsolid().blendMode(tex:t).write(o0)\nnoise().write(o1)","partial").unwrap();
    let RenderStep::Effect { inline_chains, .. } = &plan.chains[0].steps[1] else {
        panic!()
    };
    let RenderStep::Effect { params, .. } = &inline_chains[0].chain.steps[0] else {
        panic!()
    };
    assert_eq!(params["seed"], ParamValue::Int(48));
    let RenderStep::Effect { params, .. } = &plan.chains[1].steps[0] else {
        panic!()
    };
    assert_eq!(params["seed"], ParamValue::Int(37));
    for (source, code) in [
        ("let n=noise(scaleX:rand())\nn()", "S013"),
        ("let k=rand(1)\nnoise()", "S012"),
        ("noise(_seed:randInt(1,5))", "S013"),
    ] {
        let err = compile_dsl(&format!("search synth\n{source}.write(o0)"), "held").unwrap_err();
        assert!(err.message.starts_with(code), "{err}");
    }
}

#[test]
fn part_maybe_compiles_untaken_blocks_and_keeps_occurrences_and_scope() {
    let compile =
        |body: &str| compile_dsl(&format!("search synth,filter\nseed 5\n{body}"), "maybe").unwrap();
    let plan =
        compile("maybe(0){noise().write(o0)}\nmaybe(1){noise().write(o1)}\nnoise().write(o2)");
    assert_eq!(plan.chains.len(), 2);
    for (chain, expected) in plan.chains.iter().zip([37, 69]) {
        let RenderStep::Effect { params, .. } = &chain.steps[0] else {
            panic!()
        };
        assert_eq!(params["seed"], ParamValue::Int(expected));
    }
    for (body, alpha) in [
        (
            "noise().maybe(0){.tint(alpha:rand())}.tint(alpha:rand()).write(o0)",
            0.6768352389335632_f64,
        ),
        (
            "part a {let k=rand()\n.tint(alpha:k)}\nnoise().use(a).write(o0)",
            0.9890997409820557,
        ),
        (
            "maybe(1){let k=rand()\nnoise().tint(alpha:k).write(o0)}\nnoise().write(o1)",
            0.6906955242156982,
        ),
        (
            "part a { .maybe(1) { .tint(alpha:rand()) } }\nnoise().use(a).write(o0)",
            0.2861471176147461,
        ),
    ] {
        let plan = compile(body);
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[1] else {
            panic!()
        };
        assert_eq!(params["alpha"], ParamValue::Float(alpha as f32), "{body}");
    }
    assert_eq!(
        step_ids(&compile(
            "noise().maybe(rand()){.tint(alpha:rand())}.write(o0)"
        )),
        vec!["synth/noise", "write"]
    );
    for body in [
        "noise().maybe(2){.tint()}.write(o0)",
        "maybe(0){noise(scaleX:rand(1)).write(o0)}",
    ] {
        let err = compile_dsl(&format!("search synth,filter\n{body}"), "maybe").unwrap_err();
        assert!(err.message.starts_with("S012"), "{err}");
    }
}

#[test]
fn tokenizer_tracks_locations_comments_strings_and_numbers() {
    let tokens = tokenize_dsl(
        "  // first\n/* block */ let x = \"a\\nb\\t!\"; let y=.5",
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
    let number = tokens.iter().find(|token| token.lexeme == ".5").unwrap();
    assert_eq!(number.number_value, Some(0.5));
    assert_eq!(tokens.last().unwrap().kind, TokenKind::Eof);
}

#[test]
fn tokenizer_failures_are_located_and_fail_closed() {
    for (source, message) in [
        ("@", "Unexpected character"),
        ("\"open", "Unterminated string"),
        ("/* open", "Unterminated block comment"),
        ("#12", "L001: Unexpected character '#' at line 1 col 1"),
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
    // A literal too wide for f64 is the remaining fail-closed number error, at
    // the start of the literal.
    let wide = format!("1{}", "0".repeat(400));
    let error = tokenize_dsl(&wide, "bad.dsl").unwrap_err();
    assert_eq!(
        (
            error.source_name.as_str(),
            error.line,
            error.column,
            error.index
        ),
        ("bad.dsl", 1, 1, 0)
    );
    assert!(error.message.contains("Number out of range"), "{error}");
    assert!(error.to_string().starts_with("bad.dsl:1:1:"));
    // `1e+` is no longer a number error: the mantissa is the number and `e` is
    // an identifier start.
    let exponent_tokens = tokenize_dsl("1e+", "bad.dsl").expect("no exponent grammar");
    let exponent_letters: Vec<&str> = exponent_tokens
        .iter()
        .map(|token| token.lexeme.as_str())
        .collect();
    assert_eq!(exponent_letters, vec!["1", "e", "+", ""]);
    assert_eq!(
        tokenize_dsl("@", "bad.dsl").unwrap_err().message,
        "L001: Unexpected character '@' at line 1 col 1"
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
    assert_eq!(error.message, "Expected end of input");
    let late_search = parse_dsl("solid().write(o0); search synth", "late-search.dsl").unwrap_err();
    assert_eq!((late_search.line, late_search.column), (1, 20));
    assert!(
        late_search
            .message
            .contains("P004: search directive must appear before other statements")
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
    assert!(
        matches!(ast.bindings[0].value, DslValue::Binary { ref operator, .. } if operator == "+")
    );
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
    assert!(compile_dsl("search synth; let x=1; x().write(o0)", "binding.dsl").is_err());
    let plan = compile_dsl(
        "search synth; let p=solid(); solid(color:p).write(o0)",
        "binding.dsl",
    )
    .unwrap();
    let RenderStep::Effect {
        params,
        inline_chains,
        ..
    } = &plan.chains[0].steps[0]
    else {
        panic!()
    };
    assert_eq!(inline_chains.len(), 1);
    assert_eq!(plan.diagnostics[0].code, "S002");
    assert_eq!(params["color"], ParamValue::Vector(vec![0.5, 0.5, 0.5]));
    let forward = compile_dsl(
        "search synth; let first=later; let later=1; solid(color:first).write(o0)",
        "forward.dsl",
    );
    assert!(forward.is_err());
}

#[test]
fn compiler_merges_named_and_positional_partials_and_rejects_mode_changes() {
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
    assert!(
        compile_dsl(
            "search synth; let p=solid(color:#f00); p(.5).write(o0)",
            "mode.dsl"
        )
        .is_err()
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
    for (source, name) in [
        ("search synth; noise(scaleX:0).write(o0)", "scaleX"),
        ("search synth; solid(alpha:2).write(o0)", "alpha"),
    ] {
        let plan = compile_dsl(source, "strict.dsl").unwrap();
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected effect");
        };
        assert_eq!(params[name], ParamValue::Float(1.0));
        assert_eq!(plan.diagnostics.len(), 1);
        assert_eq!(plan.diagnostics[0].code, "S002");
        assert_eq!(plan.diagnostics[0].severity, "warning");
    }
    for source in [
        "search synth; solid(nope:1).write(o0)",
        "search synth; solid(#fff,1,2).write(o0)",
    ] {
        assert!(compile_dsl(source, "strict.dsl").is_err(), "{source}");
    }
}

#[test]
fn compiler_tracks_components_through_let_bindings() {
    for value in ["#ff0000", "randColor()", "vec2(1,2)", "vec2()"] {
        let source =
            format!("search synth\nlet c = {value}\nlet d = c\nnoise(scaleX: d).write(o0)");
        let plan = compile_dsl(&source, "double-let.dsl").unwrap();
        assert_eq!(plan.diagnostics.len(), 1, "{value}");
        assert_eq!(plan.diagnostics[0].code, "S002");
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(params["scaleX"], ParamValue::Float(75.0), "{value}");
    }
}

#[test]
fn compiler_warns_for_nonnumeric_array_components() {
    for (body, name, n) in [
        ("let k = 1\nnoise(scaleX: [k, 0, 0])", "scaleX", 3),
        ("noise(scaleX: [true, 0])", "scaleX", 2),
        ("let k = 1\nlet c = [k,0,0]\nsolid(color: c)", "color", 3),
    ] {
        let source = format!("search synth\n{body}.write(o0)");
        let plan = compile_dsl(&source, "array-element.dsl").unwrap();
        assert_eq!(plan.diagnostics.len(), 1, "{source}");
        assert_eq!(plan.diagnostics[0].code, "S002");
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(params[name], ParamValue::Vector(vec![0.0; n]), "{source}");
    }
}

#[test]
fn compiler_restores_color_for_malformed_bound_vectors() {
    for value in ["vec3(1)", "vec4(1)", "vec3()"] {
        let source = format!("search synth\nlet c = {value}\nsolid(color: c).write(o0)");
        let plan = compile_dsl(&source, "bound-color.dsl").unwrap();
        assert_eq!(plan.diagnostics.len(), 1, "{value}");
        assert_eq!(plan.diagnostics[0].code, "S002");
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(params["color"], ParamValue::Vector(vec![0.5; 3]));
    }
}

#[test]
fn compiler_reports_let_elements_in_color_arrays() {
    let source = "search synth\nlet k = 1\nsolid(color: [k, 0, 0]).write(o0)";
    let plan = compile_dsl(source, "color.dsl").unwrap();
    assert_eq!(plan.diagnostics.len(), 1);
    assert_eq!(plan.diagnostics[0].code, "S002");
    assert_eq!(
        plan.diagnostics[0].message,
        "Array element must be a number for 'color' in solid()"
    );
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
        panic!("expected an effect step");
    };
    assert_eq!(params["color"], ParamValue::Vector(vec![0.0, 0.0, 0.0]));
    for source in [
        "search synth\nlet c = [1, 0, 0]\nsolid(color: c).write(o0)",
        "search synth\nsolid(color: vec3(1, 0, 0)).write(o0)",
    ] {
        let plan = compile_dsl(source, "color.dsl").unwrap();
        assert!(plan.diagnostics.is_empty(), "{source}");
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(params["color"], ParamValue::Vector(vec![1.0, 0.0, 0.0]));
    }
}

#[test]
fn compiler_restores_defaults_for_malformed_color_constructors() {
    for value in [
        "vec3(1)",
        "vec4(1)",
        "vec3()",
        "vec3(1, 0)",
        "vec3(1, 0, 0, 1)",
    ] {
        let source = format!("search synth\nsolid(color: {value}).write(o0)");
        let plan = compile_dsl(&source, "color.dsl").unwrap();
        assert_eq!(plan.diagnostics.len(), 1, "{source}");
        assert_eq!(plan.diagnostics[0].code, "S002");
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(params["color"], ParamValue::Vector(vec![0.5, 0.5, 0.5]));
    }
}

#[test]
fn compiler_restores_numeric_defaults_for_component_values() {
    let RenderStep::Effect {
        params: defaults, ..
    } = effect_step("search synth; noise().write(o0)")
    else {
        panic!("expected an effect step");
    };
    for (program, name) in [
        ("noise(scaleX: vec2(1, 2))", "scaleX"),
        ("noise(scaleX: vec2())", "scaleX"),
        ("let c = #ff0000\nnoise(scaleX: c)", "scaleX"),
        ("noise(scaleX: randColor())", "scaleX"),
        ("noise(octaves: #fff)", "octaves"),
    ] {
        let source = format!("search synth\n{program}.write(o0)");
        let plan = compile_dsl(&source, "numeric.dsl").unwrap();
        assert_eq!(plan.diagnostics.len(), 1, "{source}");
        assert_eq!(plan.diagnostics[0].code, "S002");
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(params[name], defaults[name], "{source}");
    }
}

#[test]
fn compiler_validates_random_colors_before_numeric_fallback() {
    for body in [
        "noise(scaleX:randColor(s: 2))",
        "let c = randColor(v: 1.5)\nnoise(scaleX:c)",
    ] {
        let source = format!("search synth\n{body}.write(o0)");
        let error = compile_dsl(&source, "rand-color.dsl").unwrap_err();
        assert!(
            error
                .message
                .contains("randColor(): s and v must be between 0 and 1"),
            "{error}"
        );
        assert_eq!(error.line, 2);
    }
}

#[test]
fn compiler_keeps_numeric_array_arguments_distinct_from_colors() {
    let options = noisemaker_cpu::RenderOptions {
        width: 32,
        height: 32,
        ..noisemaker_cpu::RenderOptions::default()
    };
    let mut renderer = noisemaker_cpu::CpuRenderer::new().unwrap();
    let mut frames = Vec::new();
    for body in [
        "noise(scaleX: [1,0,0])",
        "let c = [1,0,0]\nnoise(scaleX: c)",
    ] {
        let source = format!("search synth\n{body}.write(o0)\nrender(o0)");
        let plan = compile_dsl(&source, "array.dsl").unwrap();
        assert!(plan.diagnostics.is_empty());
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(params["scaleX"], ParamValue::Vector(vec![1.0, 0.0, 0.0]));
        let frame = renderer.render(&source, &options).unwrap();
        assert!(frame.surface.data().iter().all(|value| value.is_finite()));
        frames.push(frame.surface.data().to_vec());
    }
    assert_eq!(frames[0], frames[1]);
}

#[test]
fn compiler_restores_map_source_for_chain_argument() {
    for (args, hidden) in [
        ("displacementTex: noise(), mapSource: noise()", 1),
        ("mapSource: solid().blur()", 0),
    ] {
        let source = format!("search synth, filter, mixer\nnoise().distortion({args}).write(o0)");
        let plan = compile_dsl(&source, "map-source.dsl").unwrap();
        assert_eq!(plan.diagnostics.len(), 1);
        assert_eq!(plan.diagnostics[0].code, "S002");
        let RenderStep::Effect {
            params,
            inline_chains,
            ..
        } = &plan.chains[0].steps[1]
        else {
            panic!("expected an effect step");
        };
        assert_eq!(params["mapSource"], ParamValue::Int(1));
        assert_eq!(inline_chains.len(), hidden);
    }
}

#[test]
fn compiler_converts_booleans_and_numbers_across_bool_and_numeric_parameters() {
    for (source, name, expected) in [
        (
            "search synth; noise(speed:true).write(o0)",
            "speed",
            ParamValue::Int(1),
        ),
        (
            "search synth; noise(speed:false).write(o0)",
            "speed",
            ParamValue::Int(0),
        ),
        (
            "search synth; solid(alpha:true).write(o0)",
            "alpha",
            ParamValue::Float(1.0),
        ),
        (
            "search synth; solid(alpha:false).write(o0)",
            "alpha",
            ParamValue::Float(0.0),
        ),
        (
            "search synth; noise(ridges:2).write(o0)",
            "ridges",
            ParamValue::Bool(true),
        ),
        (
            "search synth; noise(ridges:0).write(o0)",
            "ridges",
            ParamValue::Bool(false),
        ),
    ] {
        let plan = compile_dsl(source, "coercion.dsl").unwrap();
        assert!(
            plan.diagnostics.is_empty(),
            "{source}: {:?}",
            plan.diagnostics
        );
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(params[name], expected, "{source}");
    }
}

// Upstream reports a color parameter given a non-color value with S002 and
// restores the declared default (lang/validator.js color branch).
#[test]
fn compiler_reports_a_non_color_value_and_restores_the_color_default() {
    let source = "search synth; solid(color:vec2(1,0)).write(o0)";
    let plan = compile_dsl(source, "color.dsl")
        .expect("a non-color value is a diagnostic, not a compile failure");
    assert_eq!(plan.diagnostics.len(), 1);
    assert_eq!(plan.diagnostics[0].code, "S002");
    assert_eq!(
        plan.diagnostics[0].message,
        "Argument out of range for 'color' in solid()"
    );
    let RenderStep::Effect { params, .. } = effect_step(source) else {
        panic!("expected an effect step");
    };
    let RenderStep::Effect {
        params: default_params,
        ..
    } = effect_step("search synth; solid().write(o0)")
    else {
        panic!("expected an effect step");
    };
    assert_eq!(params["color"], default_params["color"]);
}

// Upstream reports an unusable integer argument as S016, an error-severity
// diagnostic, and stops compilation (lang/validator.js: `pushDiag('S016', ...)`;
// runtime/compiler.js: `ERR_COMPILATION_FAILED`).
#[test]
fn compiler_reports_an_unusable_integer_argument_and_stops() {
    let source = "search synth; noise(octaves:16777216).write(o0)";
    let error =
        compile_dsl(source, "integer.dsl").expect_err("an S016 error diagnostic stops compilation");
    assert_eq!(
        error.message,
        "Integer parameter 'octaves' in noise() must round to an exact integer within |value| < 16777216 (got 16777216)"
    );
}

// Upstream's validator reports a non-finite argument as S002 and restores the
// parameter's finite default instead of failing the program
// (lang/validator.js: `!Number.isFinite(raw)` -> `value = def.default`).
#[test]
fn compiler_reports_a_non_finite_argument_and_restores_the_finite_default() {
    let plan = compile_dsl(
        "search synth; noise(scaleX:1/0).write(o0)",
        "non-finite.dsl",
    )
    .expect("a non-finite argument is a diagnostic, not a compile failure");
    assert_eq!(plan.diagnostics.len(), 1);
    assert_eq!(plan.diagnostics[0].code, "S002");
    assert_eq!(plan.diagnostics[0].severity, "warning");
    assert_eq!(
        plan.diagnostics[0].message,
        "Argument out of range for 'scaleX' in noise() (got Infinity, requires a finite number)"
    );
    let RenderStep::Effect { params, .. } =
        effect_step("search synth; noise(scaleX:1/0).write(o0)")
    else {
        panic!("expected an effect step");
    };
    let RenderStep::Effect {
        params: default_params,
        ..
    } = effect_step("search synth; noise().write(o0)")
    else {
        panic!("expected an effect step");
    };
    assert_eq!(params["scaleX"], default_params["scaleX"]);
    assert!(matches!(params["scaleX"], ParamValue::Float(value) if value.is_finite()));
}

// A color parameter whose catalog default is a hex string restores that
// default when a component is not finite.
#[test]
fn compiler_restores_a_hex_color_default_for_a_non_finite_component() {
    let source = "search filter; read(o0).text(color:vec3(1/0,0,0)).write(o1)";
    let plan = compile_dsl(source, "hex-default.dsl")
        .expect("a non-finite component is a diagnostic, not a compile failure");
    assert_eq!(plan.diagnostics.len(), 1);
    assert_eq!(plan.diagnostics[0].code, "S002");
    assert_eq!(
        plan.diagnostics[0].message,
        "Argument out of range for 'color' in text() (got Infinity, requires a finite number)"
    );
    let RenderStep::Effect { params, .. } = effect_step(source) else {
        panic!("expected an effect step");
    };
    assert!(
        matches!(params["color"], ParamValue::Vector(_)),
        "{:?}",
        params["color"]
    );
}

#[test]
fn finite_float_arguments_clamp_to_the_catalog_range_with_a_warning() {
    let source = "search render; meshLoader().meshRender(rimPower:0, zoom:101).write(o0)";
    let plan = compile_dsl(source, "bounded.dsl").unwrap();
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[1] else {
        panic!()
    };
    assert_eq!(params["rimPower"], ParamValue::Float(0.5));
    assert_eq!(params["zoom"], ParamValue::Float(100.0));
    assert_eq!(plan.diagnostics.len(), 2);
    assert!(
        plan.diagnostics
            .iter()
            .all(|d| d.code == "S002" && d.severity == "warning")
    );
    assert_eq!(
        plan.diagnostics[0].message,
        "Argument out of range for 'rimPower' in meshRender() (got 0, clamped to 0.5)"
    );
}

#[test]
fn edition_1_float_arguments_clamp_to_the_catalog_range_with_a_warning() {
    let source = "search synth; shaders 1; noise(scaleX: 500).write(o0)";
    let plan = compile_dsl(source, "edition1-clamp.dsl").unwrap();
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
        panic!()
    };
    assert_eq!(params["scaleX"], ParamValue::Float(100.0));
    assert_eq!(plan.diagnostics.len(), 1);
    assert_eq!(plan.diagnostics[0].code, "S002");
    assert_eq!(plan.diagnostics[0].severity, "warning");
    assert_eq!(
        plan.diagnostics[0].message,
        "Argument out of range for 'scaleX' in noise() (got 500, clamped to 100)"
    );
}

#[test]
fn edition_1_in_range_float_arguments_compile_without_a_diagnostic() {
    let plan = compile_dsl(
        "search synth; shaders 1; noise(scaleX: 100).write(o0)",
        "edition1-in-range.dsl",
    )
    .unwrap();
    assert!(plan.diagnostics.is_empty());
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
        panic!()
    };
    assert_eq!(params["scaleX"], ParamValue::Float(100.0));
}

#[test]
fn compiler_rejects_finite_f64_that_overflows_the_f32_parameter_boundary() {
    // 1e39 as spelled digits: finite in f64, larger than f32::MAX. There is no
    // exponent grammar, so the literal is written out in full.
    let error = compile_dsl(
        "search filter; read(o0).palette(rotation:1000000000000000000000000000000000000000).write(o1)",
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
            if surface_params["blendTex"] == SurfaceBinding::Surface("o1".into())
            && !params.contains_key("blendTex"))
        );
    }
    let none = effect_step("search mixer; read(o0).blendMode(tex:none).write(o2)");
    assert!(
        matches!(none, RenderStep::Effect { ref surface_params, .. } if surface_params.is_empty())
    );
    let current = effect_step("search mixer; read(o0).blendMode(tex:inputTex).write(o2)");
    assert!(
        matches!(current, RenderStep::Effect { ref surface_params, .. }
        if surface_params["blendTex"] == SurfaceBinding::Current)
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
        "search synth; shaders 1; read(o0).solid().write(o1)",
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
    let unbound = compile_dsl(
        "search mixer; channelCombine().write(o3)",
        "surface-only.dsl",
    )
    .unwrap();
    let RenderStep::Effect {
        surface_params: unbound_surfaces,
        ..
    } = &unbound.chains[0].steps[0]
    else {
        panic!("expected surface-only mixer")
    };
    assert!(unbound_surfaces.is_empty());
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
    let spec = &catalog.effects["classicNoisedeck/colorLab"].params["palette"];
    let choices = spec.metadata["choices"].as_object().unwrap();
    let expected = choices["fiveG"].as_i64().unwrap();
    let plan = compile_dsl(
        "search synth, classicNoisedeck; solid(color: #58c).colorLab(palette: fiveG).write(o0)",
        "palette.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[1] else {
        panic!("expected the colorLab effect step");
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
        "search synth\nlet a = b + 1\nlet b = 5\nnoise(scaleX: a).write(o0)\n",
        "let-order.dsl",
    )
    .unwrap();
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
        panic!("expected an effect step");
    };
    assert_eq!(params["scaleX"], ParamValue::Float(6.0));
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
        "search synth\nlet a = b + 1\nlet b = a + 1\nnoise(scaleX: a).write(o0)\n",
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
            "search synth, filter\nshaders 1\nnoise(seed: 1).subchain() { .noise() }.write(o0)\nrender(o0)\n",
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
    assert_eq!(value_form["seedVol"], plain["seedVol"]);
    assert_eq!(value_form["seedGeo"], plain["seedGeo"]);
    assert_eq!(value_form["seedVol"], ParamValue::String("vol1".into()));
    assert_eq!(value_form["seedGeo"], ParamValue::String("geo1".into()));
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
            control_flow: Vec::new(),
            shaders: None,
            edition: None,
            diagnostics: Vec::new(),
            search: Vec::new(),
            chains: vec![inline_chains[0].chain.clone()],
            element_keys: std::collections::BTreeMap::new(),
            media_steps: Vec::new(),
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
fn string_parameters_with_choices_resolve_valid_values_and_reject_unknowns() {
    let compile_text = |args: &str| {
        let source = format!(
            "search synth, filter\nsolid(color: #000).text({args}).write(o0)\nrender(o0)\n"
        );
        compile_dsl(&source, "text_choices.dsl")
    };

    // Quoted values follow the CPU authority's normalizeValue: a choice key,
    // a dotted key or a choice value. A bare value must be a choice key
    // (pinned 478f94ea validator).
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
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[1] else {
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

#[test]
fn quoted_strings_and_bare_identifiers_are_distinguished_across_parameter_types() {
    // Reject quoted string literals on non-string parameter types (direct and via let)
    for (label, source) in [
        (
            "int_quoted_choice",
            "search synth\nnoise(type: \"simplex\").write(o0)\nrender(o0)",
        ),
        (
            "let_quoted_to_int",
            "search synth\nlet t = \"simplex\"\nnoise(type: t).write(o0)\nrender(o0)",
        ),
        (
            "member_quoted_choice",
            "search synth, filter\nnoise().channel(channel: \"r\").write(o0)\nrender(o0)",
        ),
        (
            "palette_quoted",
            "search synth, filter\nnoise().palette(index: \"blueSkies\").write(o0)\nrender(o0)",
        ),
        (
            "color_quoted_hex",
            "search synth\nsolid(color: \"#ff0000\").write(o0)\nrender(o0)",
        ),
        (
            "let_quoted_color",
            "search synth\nlet c = \"#ff0000\"\nsolid(color: c).write(o0)\nrender(o0)",
        ),
        (
            "float_quoted_choice",
            "search synth, filter\nnoise().palette(rotation: \"fwd\").write(o0)\nrender(o0)",
        ),
        (
            "osc_type_quoted",
            "search synth\nnoise(scaleX: osc(type: \"sine\")).write(o0)\nrender(o0)",
        ),
        (
            "let_osc_type_quoted",
            "search synth\nlet k = \"sine\"\nnoise(scaleX: osc(type: k)).write(o0)\nrender(o0)",
        ),
        (
            "surface_quoted_none",
            "search synth, mixer\nnoise().blendMode(tex: \"none\").write(o0)\nrender(o0)",
        ),
        (
            "surface_quoted_input",
            "search synth, mixer\nnoise().blendMode(tex: \"inputTex\").write(o0)\nrender(o0)",
        ),
        (
            "volume_quoted",
            "search synth3d, render\ncellularAutomata3d(source: \"vol0\", geoSource: geo0).render3d().write(o0)\nrender(o0)",
        ),
        (
            "geometry_quoted",
            "search synth3d, render\ncellularAutomata3d(source: vol0, geoSource: \"geo0\").render3d().write(o0)\nrender(o0)",
        ),
        // Reject bare identifiers on free-form string parameters without choices
        (
            "text_bare_ident",
            "search synth, filter\nnoise().text(text: hello).write(o0)\nrender(o0)",
        ),
        (
            "style_bare_ident",
            "search synth, filter\nnoise().text(style: italic).write(o0)\nrender(o0)",
        ),
        (
            "invalid_string_choice_ident",
            "search synth, filter\nnoise().text(font: bogus).write(o0)\nrender(o0)",
        ),
    ] {
        assert!(
            compile_dsl(source, "reject.dsl").is_err(),
            "{label} should be rejected"
        );
    }

    // Preserve valid controls: quoted strings, bare choices/enums/surfaces/volumes/osc kinds, hex colors, and catalog defaults
    for (label, source) in [
        (
            "int_bare_choice",
            "search synth\nnoise(type: simplex).write(o0)\nrender(o0)",
        ),
        (
            "member_bare_choice",
            "search synth, filter\nnoise().channel(channel: r).write(o0)\nrender(o0)",
        ),
        (
            "member_dotted_enum",
            "search synth, filter\nnoise().channel(channel: channel.g).write(o0)\nrender(o0)",
        ),
        (
            "float_bare_choice",
            "search synth, filter\nnoise().palette(rotation: fwd).write(o0)\nrender(o0)",
        ),
        (
            "osc_bare_kind",
            "search synth\nnoise(scaleX: osc(type: sine)).write(o0)\nrender(o0)",
        ),
        (
            "osc_dotted_kind",
            "search synth\nnoise(scaleX: osc(type: oscKind.tri)).write(o0)\nrender(o0)",
        ),
        (
            "surface_bare_none",
            "search synth, mixer\nnoise().blendMode(tex: none).write(o0)\nrender(o0)",
        ),
        (
            "color_hex_literal",
            "search synth\nsolid(color: #ff0000).write(o0)\nrender(o0)",
        ),
        (
            "text_quoted",
            "search synth, filter\nnoise().text(text: \"hello\", style: \"Bold\", justify: \"left\", font: \"Nunito\").write(o0)\nrender(o0)",
        ),
        (
            "text_bare_choices",
            "search synth, filter\nnoise().text(justify: left, font: sansSerif).write(o0)\nrender(o0)",
        ),
        (
            "volume_bare_refs",
            "search synth3d, render\ncellularAutomata3d(source: vol0, geoSource: geo0).render3d().write(o0)\nrender(o0)",
        ),
    ] {
        assert!(
            compile_dsl(source, "accept.dsl").is_ok(),
            "{label} should compile"
        );
    }

    // Verify bare choice on string parameter maps to the choice string value
    let plan = compile_dsl(
        "search synth, filter\nnoise().text(font: sansSerif, justify: left).write(o0)\nrender(o0)",
        "choices.dsl",
    )
    .unwrap();
    assert!(matches!(
        &plan.chains[0].steps[1],
        RenderStep::Effect { params, .. }
            if params["font"] == ParamValue::String("sans-serif".into())
                && params["justify"] == ParamValue::String("left".into())
    ));
}

#[test]
fn value_let_bindings_sharing_effect_or_read_names_keep_calls_callable() {
    // Generator name shadowed by value let
    let noise_step =
        effect_step("search synth\nlet noise = 10\nnoise(scaleX: noise).write(o0)\nrender(o0)");
    assert!(matches!(
        noise_step,
        RenderStep::Effect { ref effect_id, ref params, .. }
            if effect_id == "synth/noise" && params["scaleX"] == ParamValue::Float(10.0)
    ));

    // Filter name shadowed by value let
    let blur_plan = compile_dsl(
        "search synth, filter\nlet blur = 4\nnoise().blur(radiusX: blur).write(o0)\nrender(o0)",
        "blur.dsl",
    )
    .unwrap();
    assert!(matches!(
        &blur_plan.chains[0].steps[1],
        RenderStep::Effect { effect_id, params, .. }
            if effect_id == "filter/blur" && params["radiusX"] == ParamValue::Int(4)
    ));

    // Explicit namespace override with same-name value binding
    let from_step = effect_step(
        "search filter\nlet noise = 10\nfrom(synth, noise(scaleX: noise)).write(o0)\nrender(o0)",
    );
    assert!(matches!(
        from_step,
        RenderStep::Effect { ref effect_id, ref params, .. }
            if effect_id == "synth/noise" && params["scaleX"] == ParamValue::Float(10.0)
    ));

    // Built-in read() remains callable when shadowed by a value let
    let read_plan = compile_dsl(
        "search synth\nlet read = 5\nsolid().write(o0)\nread(o0).write(o1)\nrender(o1)",
        "read.dsl",
    )
    .unwrap();
    assert!(matches!(
        &read_plan.chains[1].steps[0],
        RenderStep::Read { surface, .. } if surface == "o0"
    ));

    // Member enum root shadowed by value let matches pinned 478f94ea fallback to 0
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
                &plan.chains[0].steps[1],
                RenderStep::Effect { effect_id, params, .. }
                    if effect_id == "filter/palette" && params["index"] == ParamValue::Int(expected)
            ),
            "{label}"
        );
    }

    // Non-effect value binding remains non-callable; out-of-search effect value binding also fails
    for source in [
        "search synth\nlet x = 1\nx().write(o0)\nrender(o0)",
        "search synth\nlet blur = 4\nnoise().blur(radiusX: blur).write(o0)\nrender(o0)",
    ] {
        let err = compile_dsl(source, "non_callable.dsl").unwrap_err();
        assert!(err.message.contains("is not callable"), "{source}: {err}");
    }

    // Alias and partial bindings continue to work as before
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
}

// --- osc() components inside vecN(...) constructors --------------------------

// Upstream's vec3 parameter branch keeps an `osc(...)` binding as a vector
// component (shaders/src/lang/validator.js vec3 branch:
// `compileAutomationDescriptor(arg)`) and the runtime resolves each bound
// component inside the parameter's declared range
// (src/runtime/automation.js resolveAutomationUniform with
// src/runtime/renderer.js automationParamSpec).
#[test]
fn vec3_parameter_resolves_an_oscillator_component_against_render_time() {
    let catalog = noisemaker_cpu::catalog::effect_catalog().unwrap();
    for (source, effect_id, range) in [
        (
            "search synth,render\nsolid().meshRender(rotation: vec3(osc(min: 0, max: 1), 10, 20)).write(o0)\n",
            "render/meshRender",
            [-180.0_f32, 180.0],
        ),
        (
            "search synth,render\nsolid().pointsRender(rotation: vec3(osc(min: 0, max: 1), 10, 20)).write(o0)\n",
            "render/pointsRender",
            [0.0, 360.0],
        ),
    ] {
        let plan = compile_dsl(source, "vector-automation.dsl")
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert!(
            plan.diagnostics.is_empty(),
            "{source}: {:?}",
            plan.diagnostics
        );
        let step_params = plan
            .chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .find_map(|step| match step {
                RenderStep::Effect {
                    effect_id: id,
                    params,
                    ..
                } if id == effect_id => Some(params),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{source}: expected a {effect_id} step"));
        let params = step_params;
        let Some(ParamValue::BoundVector(components)) = params.get("rotation") else {
            panic!(
                "{source}: expected a bound vector, got {:?}",
                params.get("rotation")
            );
        };
        assert!(matches!(
            components[0],
            noisemaker_cpu::VectorComponent::Automation(_)
        ));
        assert_eq!(components[1], noisemaker_cpu::VectorComponent::Number(10.0));
        assert_eq!(components[2], noisemaker_cpu::VectorComponent::Number(20.0));

        let effect = &catalog.effects[effect_id];
        // A sine oscillator reaches its 0..1 endpoints at t=0 and t=0.5, so the
        // bound component lands on the parameter's declared bounds.
        for (time, expected) in [
            (0.0_f32, range[0]),
            (0.25, (range[0] + range[1]) * 0.5),
            (0.5, range[1]),
        ] {
            let resolved = noisemaker_cpu::param::resolve_effect_automation(effect, params, time);
            let Some(ParamValue::Vector(values)) = resolved.get("rotation") else {
                panic!("{source}: expected a resolved vector at {time}");
            };
            assert!(
                (values[0] - expected).abs() < 1e-4,
                "{effect_id} at {time}: {values:?}"
            );
            assert_eq!(values[1], 10.0);
            assert_eq!(values[2], 20.0);
        }
    }
}

// A caller that normalizes compiled params without resolving their automation
// first must still get numbers: normalization carries no frame time, so an
// automated component resolves at the start of the loop.
#[test]
fn normalization_accepts_an_unresolved_bound_vector() {
    let source = "search synth,render\nsolid().meshRender(rotation: vec3(osc(min: 0, max: 1), 10, 20)).write(o0)\n";
    let plan = compile_dsl(source, "normalize-bound-vector.dsl")
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "{source}: {:?}",
        plan.diagnostics
    );
    let params = plan
        .chains
        .iter()
        .flat_map(|chain| chain.steps.iter())
        .find_map(|step| match step {
            RenderStep::Effect {
                effect_id: id,
                params,
                ..
            } if id == "render/meshRender" => Some(params),
            _ => None,
        })
        .unwrap_or_else(|| panic!("{source}: expected a render/meshRender step"));
    let effect = &noisemaker_cpu::catalog::effect_catalog().unwrap().effects["render/meshRender"];
    let normalized = noisemaker_cpu::param::normalize_parameters(effect, params, 1)
        .unwrap_or_else(|error| panic!("{source}: {error}"));
    let Some(noisemaker_cpu::Value::Vec(rotation)) = normalized.values.get("rotation") else {
        panic!("{source}: expected a normalized rotation vector");
    };
    // A sine oscillator starts at its lower bound, and the literal components
    // keep their values.
    assert!((rotation[0] + 180.0).abs() < 1e-4, "{rotation:?}");
    assert_eq!(rotation[1], 10.0);
    assert_eq!(rotation[2], 20.0);
}

// The pinned authority binds an `osc(...)` component only on a vec3
// parameter: its vec2 and vec4 constructor branches report a component that is
// not a number as S002 and substitute 0
// (shaders/src/lang/validator.js vec2/vec4 branches), and the resolved vector
// keeps that 0 at every render time.
#[test]
fn vec2_and_vec4_parameters_report_s002_for_an_oscillator_component() {
    for (source, effect_id, param, expected) in [
        (
            "search synth\nmedia(imageSize: vec2(osc(min: 0, max: 1), 512)).write(o0)\n",
            "synth/media",
            "imageSize",
            &[0.0_f32, 512.0][..],
        ),
        (
            "search synth\nremap(zone0_bounds: vec4(osc(min: 0, max: 1), 0.5, 0.5, 1)).write(o0)\n",
            "synth/remap",
            "zone0_bounds",
            &[0.0_f32, 0.5, 0.5, 1.0][..],
        ),
    ] {
        let plan = compile_dsl(source, "vec24-automation.dsl")
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(
            plan.diagnostics.len(),
            1,
            "{source}: {:?}",
            plan.diagnostics
        );
        assert_eq!(plan.diagnostics[0].code, "S002");
        assert_eq!(plan.diagnostics[0].severity, "warning");
        let params = plan
            .chains
            .iter()
            .flat_map(|chain| chain.steps.iter())
            .find_map(|step| match step {
                RenderStep::Effect {
                    effect_id: id,
                    params,
                    ..
                } if id == effect_id => Some(params),
                _ => None,
            })
            .unwrap_or_else(|| panic!("{source}: expected a {effect_id} step"));
        let Some(ParamValue::Vector(values)) = params.get(param) else {
            panic!(
                "{source}: expected a numeric {param}, got {:?}",
                params.get(param)
            );
        };
        assert_eq!(values.as_slice(), expected, "{source}");
        let effect = &noisemaker_cpu::catalog::effect_catalog().unwrap().effects[effect_id];
        for time in [0.0_f32, 0.25, 0.5] {
            let resolved = noisemaker_cpu::param::resolve_effect_automation(effect, params, time);
            let Some(ParamValue::Vector(values)) = resolved.get(param) else {
                panic!("{source}: expected a resolved {param} at {time}");
            };
            assert_eq!(values.as_slice(), expected, "{source} at {time}");
        }
    }
}

// Upstream substitutes 0 for a color element or constructor component that is
// not a number and reports S002 (shaders/src/lang/validator.js array-literal
// and color branches).
#[test]
fn non_numeric_color_elements_report_s002_and_substitute_zero() {
    for (source, message) in [
        (
            "search synth\nsolid(color: [osc(min: 0, max: 1), 0.25, 0.5]).write(o0)\n",
            "Array element must be a number for 'color' in solid()",
        ),
        (
            "search synth\nsolid(color: vec3(osc(min: 0, max: 1), 0.25, 0.5)).write(o0)\n",
            "Argument out of range for 'color' in solid()",
        ),
        // A component that is neither a number nor an `osc(...)` binding takes
        // the same S002 branch, in a constructor and in an array literal.
        (
            "search synth\nsolid(color: vec3(true, 0.25, 0.5)).write(o0)\n",
            "Argument out of range for 'color' in solid()",
        ),
        (
            "search synth\nsolid(color: [true, 0.25, 0.5]).write(o0)\n",
            "Array element must be a number for 'color' in solid()",
        ),
    ] {
        let plan = compile_dsl(source, "color-element.dsl")
            .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(
            plan.diagnostics.len(),
            1,
            "{source}: {:?}",
            plan.diagnostics
        );
        assert_eq!(plan.diagnostics[0].code, "S002");
        assert_eq!(plan.diagnostics[0].severity, "warning");
        assert_eq!(plan.diagnostics[0].message, message);
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(
            params.get("color"),
            Some(&ParamValue::Vector(vec![0.0, 0.25, 0.5]))
        );
    }
}

// The resolved component reaches the renderer: a frame rendered with an
// animated vec3 component differs from one rendered at a different time.
#[test]
fn animated_vec3_component_changes_the_rendered_frame() {
    let source = "search synth,filter\nnoise(scaleX: 8).parallax(direction: vec3(osc(min: 0, max: 1), 0.5, 1)).write(o0)\nrender(o0)\n";
    let options = |time: f32| noisemaker_cpu::RenderOptions {
        width: 32,
        height: 32,
        time,
        ..noisemaker_cpu::RenderOptions::default()
    };
    let mut renderer = noisemaker_cpu::CpuRenderer::new().unwrap();
    let start = renderer.render(source, &options(0.0)).expect("t=0 render");
    let middle = renderer
        .render(source, &options(0.5))
        .expect("t=0.5 render");
    assert!(start.surface.data().iter().all(|value| value.is_finite()));
    assert_ne!(
        start.surface.data(),
        middle.surface.data(),
        "an animated vec3 direction must change the rendered frame"
    );
}

#[test]
fn repeated_part_override_with_a_fixed_id_is_rejected() {
    let source = "search synth, filter\npart p {\nlet g = invert()\nnoise().g().g()\n}\nuse(p, g: invert(_id: \"x\"), _id: \"y\").write(o0)\n";
    let error = compile_dsl(source, "override").unwrap_err();
    assert!(
        error.message.starts_with("S011"),
        "expected S011 for a part override reused with a fixed id, got: {}",
        error.message
    );
}

#[test]
fn untaken_maybe_withdraws_only_its_duplicate_id_warnings() {
    let compile = |body: &str| {
        compile_dsl(&format!("search synth,filter\nseed 5\n{body}"), "maybe-ids").unwrap()
    };
    let duplicates = |plan: &noisemaker_cpu::RenderPlan| {
        plan.diagnostics
            .iter()
            .filter(|d| d.code == "S010")
            .map(|d| (d.severity.clone(), d.message.clone()))
            .collect::<Vec<_>>()
    };
    let skipped = compile("noise().maybe(0){.invert(_id:\"z\").blur(_id:\"z\")}.write(o0)");
    assert!(duplicates(&skipped).is_empty(), "{:?}", skipped.diagnostics);
    assert_eq!(step_ids(&skipped), vec!["synth/noise", "write"]);
    let taken = compile("noise().maybe(1){.invert(_id:\"z\").blur(_id:\"z\")}.write(o0)");
    let found = duplicates(&taken);
    assert_eq!(found.len(), 1, "{:?}", taken.diagnostics);
    assert_eq!(found[0].0, "warning");
    assert!(found[0].1.contains("\"z\""), "{}", found[0].1);
    assert_eq!(
        step_ids(&taken),
        vec!["synth/noise", "filter/invert", "filter/blur", "write"]
    );
    let err = compile_dsl(
        "search synth,filter\nseed 5\nnoise().maybe(0){.invert(_id:1)}.write(o0)",
        "maybe-ids",
    )
    .unwrap_err();
    assert!(err.message.starts_with("S001"), "{err}");
}

#[test]
fn compiler_rejects_a_named_write_destination() {
    let valid = compile_dsl(
        "search synth\nnoise().write(o1)\nrender(o1)",
        "write-surface.dsl",
    )
    .unwrap();
    assert_eq!(valid.render_surface, "o1");
    let named = compile_dsl(
        "search synth\nnoise().write(name: o1)\nrender(o1)",
        "write-surface.dsl",
    );
    assert!(named.is_err(), "write(name: o1) must be refused");
}

#[test]
fn self_referential_let_reports_s001_without_losing_reassignment() {
    let compile = |body: &str| {
        compile_dsl(
            &format!("search synth, filter, mixer\n{body}"),
            "self-reference.dsl",
        )
    };
    let error = compile("let k = 1\nlet k = k\nnoise(scaleX: k).write(o0)").unwrap_err();
    assert!(error.message.starts_with("S001"), "{error}");
    let plan = compile("let k = 1\nlet k = 2\nnoise(scaleX: k).write(o0)").unwrap();
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
        panic!("expected an effect step")
    };
    assert_eq!(params["scaleX"], ParamValue::Float(2.0));
    let plan = compile("let j = 1\nlet k = j\nnoise(scaleX: k).write(o0)").unwrap();
    let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
        panic!("expected an effect step")
    };
    assert_eq!(params["scaleX"], ParamValue::Float(1.0));
}

#[test]
fn a_picked_let_of_unresolved_effect_names_reports_s003() {
    let source =
        "search synth, filter, mixer\nlet k = pick(perlin, simplex)\nnoise(scaleX: k).write(o0)\n";
    let error = compile_dsl(source, "picked").unwrap_err();
    assert!(
        error.message.starts_with("S003"),
        "unexpected diagnostic: {error}"
    );
}

#[test]
fn read_requires_a_valid_use_and_let_bindings() {
    for source in [
        "search synth\nread(o1)\n",
        "search synth\nlet c = read(o1)\nc().write(o0)\n",
    ] {
        assert!(
            compile_dsl(source, "read").is_err(),
            "a dangling read must be rejected: {source:?}"
        );
    }
}

#[test]
fn reject_subchain_passed_as_effect_argument() {
    let source = "search synth, filter, mixer\nnoise().blendMode(blendTex: noise().subchain() { .invert() }).write(o0)";
    assert!(compile_dsl(source, "nested").is_err());
}

#[test]
fn unwritten_source_chain_reports_s006_but_filter_led_chain_compiles() {
    let source = "search synth,filter\nnoise().blur()\nnoise().write(o0)\n";
    let error = compile_dsl(source, "starter").unwrap_err();
    assert!(
        error.message.starts_with("S006"),
        "expected an S006 diagnostic for an unwritten source chain: {}",
        error.message
    );
    let filter_led = "search synth,filter\nlet p = invert().blur()\nnoise().write(o0)\n";
    assert!(
        compile_dsl(filter_led, "starter").is_ok(),
        "a filter-led held chain needs no write()"
    );
}

fn seed_of(step: &RenderStep) -> Option<i32> {
    match step {
        RenderStep::Effect { params, .. } => match params.get("seed") {
            Some(ParamValue::Int(seed)) => Some(*seed),
            _ => None,
        },
        _ => None,
    }
}

fn collect_seeds(steps: &[RenderStep], out: &mut Vec<i32>) {
    for step in steps {
        if let Some(seed) = seed_of(step) {
            out.push(seed);
        }
        if let RenderStep::Effect { inline_chains, .. } = step {
            for inline in inline_chains {
                collect_seeds(&inline.chain.steps, out);
            }
        }
    }
}

#[test]
fn saved_generator_chain_declares_seeds_before_its_later_use() {
    let head = "search synth, filter, mixer\nseed 7\n";
    let source = format!("{head}let a = noise().blur()\nnoise().write(o0)\nrender(o0)\n");
    let plan = compile_dsl(&source, "saved").unwrap();
    let mut seeds = Vec::new();
    collect_seeds(&plan.chains[0].steps, &mut seeds);
    assert_eq!(
        seeds,
        vec![22],
        "one noise seed for the declaration: {seeds:?}"
    );
}

#[test]
fn saved_chain_captures_its_seed_and_feeds_a_later_blend() {
    let head = "search synth, filter, mixer\nseed 7\n";
    let source = format!(
        "{head}let a = noise().blur()\nnoise().blendMode(blendTex: a).write(o0)\nrender(o0)\n"
    );
    let plan = compile_dsl(&source, "blend").unwrap();
    let steps = &plan.chains[0].steps;
    let RenderStep::Effect {
        params,
        inline_chains,
        ..
    } = &steps[1]
    else {
        panic!("expected the blend step: {steps:#?}");
    };
    assert!(
        inline_chains.len() == 1,
        "captured chain: {inline_chains:#?}"
    );
    let mut captured = Vec::new();
    collect_seeds(&inline_chains[0].chain.steps, &mut captured);
    assert_eq!(captured, vec![96], "captured noise seed: {captured:?}");
    assert_eq!(
        inline_chains[0].chain.steps.len(),
        2,
        "captured noise and blur: {:#?}",
        inline_chains[0].chain
    );
    assert!(
        params.get("blendTex").is_none(),
        "the texture is inlined, not a scalar param: {params:?}"
    );
    assert_eq!(steps.len(), 3, "noise, blendMode, write: {steps:#?}");
    assert_eq!(seed_of(&steps[0]), Some(22), "outer noise seed");
}

#[test]
fn a_saved_chain_is_not_callable_as_one_effect() {
    let source =
        "search synth, filter, mixer\nseed 7\nlet a = noise().blur()\na().write(o0)\nrender(o0)\n";
    let error = compile_dsl(source, "call").unwrap_err();
    assert_eq!(error.message, "S001: Unknown effect: 'a'");
    assert_eq!((error.line, error.column), (4, 1), "{}", error.message);
}

#[test]
fn arithmetic_on_a_let_reference_is_rejected_like_the_pinned_parser() {
    let source = "search synth,filter,mixer\nlet k = 2\nnoise(scaleX: k * 2).write(o0)\n";
    let error = compile_dsl(source, "let-arithmetic.dsl").unwrap_err();
    assert!(error.message.contains("Expected number"), "{error}");
    assert_eq!(error.line, 3);
    for (scale, expected) in [("k", 2.0_f64), ("2 * 2", 4.0)] {
        let body =
            format!("search synth,filter,mixer\nlet k = 2\nnoise(scaleX: {scale}).write(o0)\n");
        let plan = compile_dsl(&body, "let-arithmetic.dsl").unwrap();
        let RenderStep::Effect { params, .. } = &plan.chains[0].steps[0] else {
            panic!("expected an effect step");
        };
        assert_eq!(
            params["scaleX"],
            ParamValue::Float(expected as f32),
            "{body}"
        );
    }
}

#[test]
fn random_effect_arguments_in_a_held_chain_report_s013() {
    let compile = |args: &str| {
        compile_dsl(
            &format!("search synth, filter\nlet f = invert({args}).blur()\nnoise().write(o0)"),
            "held",
        )
    };
    let err = compile("mode: rand()").unwrap_err();
    assert!(err.message.starts_with("S013"), "{err}");
    compile("").unwrap();
}

#[test]
fn a_let_held_tail_rejects_rand_unless_it_sits_inside_maybe() {
    let held = "search synth,filter\nlet f = invert().blur(radiusX: rand())\nnoise().write(o0)";
    let err = compile_dsl(held, "tail").unwrap_err();
    assert!(err.message.starts_with("S013"), "{held}: {err}");
    let nested = "search synth,filter\nlet f = invert().maybe(1){ .blur(radiusX: rand()) }\nnoise().write(o0)";
    compile_dsl(nested, "tail").unwrap();
}

#[test]
fn bare_read_aliases_used_as_texture_arguments_stay_surfaces() {
    for (texture, decls) in [
        ("blendTex: f", "let f = read(o1)\n"),
        ("blendTex: g", "let f = read(o1)\nlet g = f\n"),
        ("f", "let f = read(o1)\n"),
    ] {
        let source = format!(
            "search synth, filter, mixer\n{decls}noise().write(o1)\nnoise().blendMode({texture}).write(o0)\nrender(o0)\n"
        );
        let plan = compile_dsl(&source, "alias").unwrap();
        let RenderStep::Effect { inline_chains, .. } = &plan.chains[1].steps[1] else {
            panic!("expected blendMode");
        };
        assert!(
            matches!(
                inline_chains[0].chain.steps.as_slice(),
                [RenderStep::Read { surface, .. }] if surface == "o1"
            ),
            "{texture}"
        );
    }
}

#[test]
fn explicit_calls_of_a_surface_alias_are_rejected_as_arguments() {
    let source = "search synth, filter, mixer\nlet f = read(o1)\nnoise().blendMode(blendTex: f()).write(o0)\nrender(o0)\n";
    assert!(compile_dsl(source, "call").is_err());
}

#[test]
fn picked_names_distinguish_state_and_surface_references_from_unknown_names() {
    let pick = |name: &str| {
        compile_dsl(
            &format!("search synth\nlet k = pick({name}, {name})\nnoise().write(o0)"),
            "state",
        )
    };
    for name in [
        "s0",
        "s92",
        "mesh0",
        "xyz0",
        "vel0",
        "rgba0",
        "mouse",
        "resolution",
        "a",
        "u1",
        "u4",
        "b1",
        "b2",
        "a1",
        "a2",
    ] {
        pick(name).unwrap();
    }
    for name in ["vol", "vol1x", "vela", "u5", "b3"] {
        let error = pick(name).unwrap_err();
        assert!(error.message.starts_with("S003"), "{name}: {error}");
    }
}

#[test]
fn picked_volume_and_geometry_stay_callable_by_read3d() {
    let source = "search synth, synth3d, filter, mixer\nlet k = pick(vol1, vol1)\nlet g = pick(geo1, geo1)\nnoise3d().write3d(vol1, geo1)\nread3d(k, g).write3d(vol2, geo2)\nnoise().write(o0)\n";
    compile_dsl(source, "volume").unwrap();
}

#[test]
fn render_ends_the_program_after_empty_separators() {
    let prefix = "search synth\nnoise().write(o0)\nrender(o0);;\n";
    parse_dsl(prefix, "end").unwrap();
    for suffix in [
        "let k = 1",
        "part p { .invert() }",
        "noise().write(o1)",
        "render(o0)",
    ] {
        let source = format!("{prefix}{suffix}");
        let error = parse_dsl(&source, "end").unwrap_err();
        assert!(
            error.message.contains("Expected end of input"),
            "{suffix}: {error}"
        );
        assert_eq!((error.line, error.column), (4, 1), "{suffix}: {error}");
    }
}

#[test]
fn parser_skips_leading_separators_before_search_and_keeps_order() {
    for separator in [";", ";;"] {
        let source =
            format!("{separator}\nsearch synth, filter\nnoise().blur().write(o0)\nrender(o0)\n");
        let ast = parse_dsl(&source, "prefix").unwrap();
        assert_eq!(ast.search, ["synth", "filter"], "{separator:?}");
        assert_eq!(ast.render.as_ref().unwrap().name, "o0", "{separator:?}");
    }
}

#[test]
fn held_value_nodes_do_not_hide_random_effect_tails() {
    for head in [
        "osc(type: sine, min: rand(0, 1))",
        "midi(channel: rand())",
        "audio(min: rand())",
    ] {
        let source = format!(
            "search synth, filter\nseed 3\nlet c = {head}.tint()\nnoise().write(o0)\nrender(o0)"
        );
        compile_dsl(&source, "value").unwrap();
        let invalid = source.replace(".tint()", ".tint(alpha: rand())");
        let error = compile_dsl(&invalid, "value").unwrap_err();
        assert!(error.message.starts_with("S013"), "{head}: {error}");
    }
}

#[test]
fn held_part_arguments_are_not_effect_arguments() {
    let prefix = "search synth, filter\nseed 3\npart p {\nlet a = 1\n.tint(alpha: a)\n}\n";
    for chain in ["use(p, a: rand(0, 1)).tint()", "tint().use(p, a: rand())"] {
        let source =
            format!("{prefix}let t = {chain}\nnoise().tint(alpha: rand()).write(o0)\nrender(o0)");
        compile_dsl(&source, "use").unwrap();
        let invalid = source
            .replace(".tint()", ".tint(alpha: rand())")
            .replace("= tint()", "= tint(alpha: rand())");
        let error = compile_dsl(&invalid, "use").unwrap_err();
        assert!(error.message.starts_with("S013"), "{chain}: {error}");
    }
}

#[test]
fn an_explicit_none_write_is_preserved_as_the_render_surface() {
    let plan = compile_dsl("search synth\nnoise().write(none)", "discard").unwrap();
    assert_eq!(plan.render_surface, "none");
    let Some(last) = plan.chains[0].steps.last() else {
        panic!("expected the first chain to hold the write step")
    };
    let RenderStep::Write { surface, .. } = last else {
        panic!("expected write to be the last step of the first chain, got {last:?}")
    };
    assert_eq!(surface, "none");
    let shadowed = compile_dsl(
        "search synth\nlet none = o1\nnoise().write(none)",
        "discard",
    )
    .unwrap();
    assert_eq!(shadowed.render_surface, "none");
    for source in [
        "search synth\nnoise().write(\"none\")",
        "search synth\nnoise().write(missing)",
        "search synth\nnoise().write(name: none)",
    ] {
        assert!(compile_dsl(source, "discard").is_err(), "{source}");
    }
}

#[test]
fn a_part_or_oscillator_in_a_texture_slot_keeps_the_default_surface() {
    for value in ["blendTex: osc()", "tex: osc()", "use(p)"] {
        let source = format!(
            "search synth, filter, mixer\npart p {{ .invert() }}\nnoise().blendMode({value}).write(o0)"
        );
        let plan = compile_dsl(&source, "mix").unwrap();
        let RenderStep::Effect {
            surface_params,
            inline_chains,
            ..
        } = &plan.chains[0].steps[1]
        else {
            panic!("expected a mixer step");
        };
        assert!(!surface_params.contains_key("blendTex"), "{value}");
        assert!(inline_chains.is_empty(), "{value}");
        let warnings: Vec<_> = plan.diagnostics.iter().map(|d| d.code.as_str()).collect();
        if value.starts_with("tex:") {
            assert_eq!(warnings, ["S007"]);
        } else {
            assert!(warnings.is_empty(), "{value}: {warnings:?}");
        }
    }
    let invalid = "search synth, mixer\nnoise().blendMode(noSuch: osc()).write(o0)";
    assert!(compile_dsl(invalid, "mix").is_err());
}

#[test]
fn a_let_bound_part_in_a_texture_slot_keeps_the_default_surface() {
    let source = "search synth, filter, mixer\npart p { .invert() }\nlet u = use(p)\nnoise().blendMode(blendTex: u).write(o0)";
    let plan = compile_dsl(source, "mix").unwrap();
    let RenderStep::Effect {
        surface_params,
        inline_chains,
        ..
    } = &plan.chains[0].steps[1]
    else {
        panic!("expected a mixer step");
    };
    assert!(!surface_params.contains_key("blendTex"));
    assert!(inline_chains.is_empty());
    let warnings: Vec<_> = plan.diagnostics.iter().map(|d| d.code.as_str()).collect();
    assert!(warnings.is_empty(), "{warnings:?}");
    for invalid in ["use()", "use(p, 1)"] {
        let malformed = source.replace("use(p)", invalid);
        assert!(compile_dsl(&malformed, "mix").is_err(), "{invalid}");
    }
}

#[test]
fn a_non_image_argument_keeps_the_current_height_input() {
    let prefix = "search synth, filter\npart p { .invert() }\n";
    for (call, expected) in [
        ("lighting(heightTex: osc())", SurfaceBinding::Current),
        ("parallax(heightTex: use(p))", SurfaceBinding::Current),
        (
            "lighting(heightTex: o1)",
            SurfaceBinding::Surface("o1".into()),
        ),
    ] {
        let source = format!("{prefix}noise().{call}.write(o0)");
        let plan = compile_dsl(&source, "height").unwrap();
        let RenderStep::Effect {
            surface_params,
            inline_chains,
            ..
        } = &plan.chains[0].steps[1]
        else {
            panic!("expected a filter step");
        };
        assert_eq!(surface_params["heightTex"], expected, "{call}");
        assert!(inline_chains.is_empty(), "{call}");
    }
}

#[test]
fn a_texture_slot_still_validates_oscillator_and_part_arguments() {
    let prefix = "search synth, filter, mixer\npart p {\nlet a = 1\n.invert()\n}\n";
    let program = |arg: &str| format!("noise().blendMode(blendTex: {arg}).write(o0)");
    for arg in [
        "osc(1)",
        "osc(sine)",
        "osc(o1)",
        "osc(noise())",
        "osc(bogus: 1)",
        "osc(type: oscKind.sine, bogus: 1)",
        "use()",
        "use(p, 1)",
    ] {
        let source = format!("{prefix}{}", program(arg));
        assert!(compile_dsl(&source, "invalid").is_err(), "{arg}");
    }
    let invalid = format!("{prefix}let bad = osc(bogus: 1)\n{}", program("bad"));
    assert!(compile_dsl(&invalid, "invalid").is_err());
    for arg in ["osc(oscKind.sine)", "osc(speed: 2)", "use(p, a: 1)"] {
        let source = format!("{prefix}{}", program(arg));
        compile_dsl(&source, "valid").unwrap();
    }
}

#[test]
fn height_textures_still_validate_oscillator_and_part_arguments() {
    let prefix = "search synth, filter, mixer\npart p {\nlet a = 1\n.invert()\n}\n";
    let program = |call: &str| format!("noise().{call}.write(o0)");
    for call in [
        "lighting(heightTex: osc(1))",
        "parallax(heightTex: use(p, 1))",
    ] {
        let source = format!("{prefix}{}", program(call));
        assert!(compile_dsl(&source, "invalid").is_err(), "{call}");
    }
}

#[test]
fn direct_texture_rebind() {
    // Handing a saved call straight to a texture slot
    // (`blendTex: c`) follows the caller's captured declaration and source mark,
    // so it resolves to the same noise element a copy (`let t = c`) resolves to,
    // including a call-site `_id`. The draws below pin outer noise 61 and the
    // saved texture producer 32, in the direct bare form, the bare form captured
    // by a saved `blendMode` partial, and the copy forms.
    let head = "search synth, mixer\nseed 7\n";
    let rebind = "let a = noise().noise()\nlet c = a()\nlet a = noise\n";
    // Red case, unchanged in shape: with no rebind of `a`, the bare texture
    // argument still fails at the call site. Only the rebind above makes the
    // saved callee resolve, so this refusal is what the fix must not swallow.
    let unrebound = format!(
        "{head}let a = noise().noise()\nlet c = a()\nnoise().blendMode(blendTex: c).write(o0)\nrender(o0)\n"
    );
    let error =
        compile_dsl(&unrebound, "unrebound").expect_err("bare `blendTex: c` without rebind");
    assert_eq!(
        (error.line, error.column, error.message.as_str()),
        (
            5,
            29,
            "Unknown effect \"a\" in search namespaces synth, mixer"
        ),
        "bare texture argument without a rebind is still refused"
    );
    let cases = [
        (
            "bare-direct",
            format!("{head}{rebind}noise().blendMode(blendTex: c).write(o0)\nrender(o0)\n"),
        ),
        (
            "bare-partial",
            format!(
                "{head}{rebind}let d = blendMode(blendTex: c)\n\
                 noise().d().write(o0)\nrender(o0)\n"
            ),
        ),
        (
            "direct",
            format!(
                "{head}{rebind}let t = c\n\
                 noise().blendMode(blendTex: t).write(o0)\nrender(o0)\n"
            ),
        ),
        (
            "partial",
            format!(
                "{head}{rebind}let t = c\n\
                 let d = blendMode(blendTex: t)\nnoise().d().write(o0)\nrender(o0)\n"
            ),
        ),
        // A call-site `_id` on the bare form keys the draw exactly as the same
        // `_id` on a copy does: the id replaces the declaration's label, so
        // both draw under `id_q@synth.noise` with 93.
        (
            "bare-id",
            format!(
                "{head}{rebind}noise().blendMode(blendTex: c(_id: \"q\")).write(o0)\nrender(o0)\n"
            ),
        ),
        (
            "copy-id",
            format!(
                "{head}{rebind}let t = c\n\
                 noise().blendMode(blendTex: t(_id: \"q\")).write(o0)\nrender(o0)\n"
            ),
        ),
        // A saved partial (`let d = blendMode(blendTex: c)`) holding the saved
        // call must also resolve through the rebind instead of raising
        // `Unknown effect "a"`, where the copied form compiles.
        (
            "bare-partial-id",
            format!(
                "{head}{rebind}let d = blendMode(blendTex: c(_id: \"q\"))\n\
                 noise().d().write(o0)\nrender(o0)\n"
            ),
        ),
        (
            "copy-partial-id",
            format!(
                "{head}{rebind}let t = c\n\
                 let d = blendMode(blendTex: t(_id: \"q\"))\nnoise().d().write(o0)\nrender(o0)\n"
            ),
        ),
        // Control: a fresh inline `noise()` in the same slot draws 93, so 32
        // tracks the saved declaration and not the argument position.
        (
            "fresh",
            format!("{head}{rebind}noise().blendMode(blendTex: noise()).write(o0)\nrender(o0)\n"),
        ),
    ];
    // Every bare form is also written as the copy (`let t = c`) it stands in
    // for. The two must compile the identical draws from identical inputs, so
    // each bare case is recorded and compared against its copy below rather
    // than only against a hand-written seed.
    let mut draws: BTreeMap<&str, (Vec<i32>, Option<String>)> = BTreeMap::new();
    for (label, source) in cases {
        let plan = match compile_dsl(&source, label) {
            Ok(plan) => plan,
            Err(error) => panic!(
                "{label}: refused at {}:{}: {}",
                error.line, error.column, error.message
            ),
        };
        assert_eq!(plan.chains.len(), 1, "{label}: chains");
        let mut seeds = Vec::new();
        for chain in &plan.chains {
            collect_seeds(&chain.steps, &mut seeds);
        }
        // Unkeyed forms draw the saved declaration at 32. A call-site `_id` on
        // the bare argument keys the producer as its own element (`q`), which
        // draws 93 exactly as the same `_id` on a copy does. `fresh` reaches 93
        // by the argument position instead, and a saved partial draws the
        // declaration at 32 while still carrying the id of the `_id` call.
        let texture_seed = if matches!(label, "bare-id" | "copy-id") || label == "fresh" {
            93
        } else {
            32
        };
        let producer_id = matches!(
            label,
            "bare-id" | "copy-id" | "bare-partial-id" | "copy-partial-id"
        )
        .then(|| "q".to_owned());
        assert_eq!(
            seeds,
            vec![61, texture_seed],
            "{label}: outer and texture draws"
        );
        // Producer identity: the blend holds exactly one inline chain, and that
        // chain is the saved texture's own single noise draw, not the outer
        // element's draw re-used under a new seed.
        let steps = &plan.chains[0].steps;
        let blend = steps
            .iter()
            .find(|step| matches!(step, RenderStep::Effect { effect_id, .. } if effect_id == "mixer/blendMode"))
            .unwrap_or_else(|| panic!("{label}: no blend step: {steps:#?}"));
        let RenderStep::Effect { inline_chains, .. } = blend else {
            unreachable!()
        };
        assert_eq!(inline_chains.len(), 1, "{label}: inline chains");
        let inner = &inline_chains[0].chain.steps;
        assert_eq!(inner.len(), 1, "{label}: inline steps: {inner:#?}");
        let RenderStep::Effect {
            effect_id,
            params,
            element_id,
            ..
        } = &inner[0]
        else {
            panic!("{label}: inline producer is not an effect: {inner:#?}");
        };
        assert_eq!(effect_id, "synth/noise", "{label}: producer");
        assert_eq!(
            params.get("seed"),
            Some(&ParamValue::Int(texture_seed)),
            "{label}: producer seed"
        );
        assert_eq!(
            element_id.as_deref(),
            producer_id.as_deref(),
            "{label}: producer element id"
        );
        draws.insert(label, (seeds, producer_id));
    }
    // A bare argument and the copy it stands in for receive identical inputs,
    // so they must produce identical draws: same seeds and same producer id.
    // Comparing measured against measured keeps the unkeyed 61/32 and the fresh
    // 61/93 controls honest without a hand-written expected id anywhere.
    for (bare, copy) in [
        ("bare-direct", "direct"),
        ("bare-partial", "partial"),
        ("bare-id", "copy-id"),
        ("bare-partial-id", "copy-partial-id"),
    ] {
        assert_eq!(
            draws[bare], draws[copy],
            "{bare} and its copy {copy} must compile the same draws"
        );
    }
}

#[test]
fn copy_after_bare_rebind() {
    // `let c = a()` holds a callee that names a saved chain, so the partial has
    // no key. A later bare `let a = noise` makes that callee an effect: the
    // copy `let d = c` must draw under c's declaration key and a's occurrence.
    fn seeds(body: &str) -> Vec<i32> {
        fn walk(steps: &[RenderStep], out: &mut Vec<i32>) {
            for step in steps {
                if let RenderStep::Effect {
                    params,
                    inline_chains,
                    ..
                } = step
                {
                    if let Some(ParamValue::Int(seed)) = params.get("seed") {
                        out.push(*seed);
                    }
                    for inline in inline_chains {
                        walk(&inline.chain.steps, out);
                    }
                }
            }
        }
        let source = format!("search synth, mixer\nseed 7\n{body}");
        let plan = compile_dsl(&source, "copy_after_bare_rebind").unwrap();
        let mut out = Vec::new();
        for chain in &plan.chains {
            walk(&chain.steps, &mut out);
        }
        out
    }
    for (callee, expected) in [("noise", 32), ("perlin", 43)] {
        let body = format!(
            "let a = noise().noise()\nlet c = a()\nlet a = {callee}\nlet d = c\nd().write(o0)\nrender(o0)\n"
        );
        assert_eq!(seeds(&body), vec![expected], "{callee}");
    }
    // A copy of a copy keeps the declaration's label: the second copy draws as
    // the same element, so it does not take a fresh occurrence of `d` or `e`.
    let body = "let b = noise().noise()\nlet a = b()\nlet c = a()\nlet b = noise\nlet d = c\nd().write(o0)\nrender(o0)\n";
    assert_eq!(seeds(body), vec![7]);
    let body = "let a = noise().noise()\nlet c = a()\nlet d = c\nlet a = noise\nlet e = d\ne().write(o0)\nrender(o0)\n";
    assert_eq!(seeds(body), vec![32]);
    // The explicit call label wins: a keyed callee with an `_id` on the copy
    // keeps that id, so the copy draws under the call's own key.
    let body = "let b = noise().noise()\nlet a = b()\nlet c = a(_id: \"q\")\nlet b = noise\nlet d = c\nd().write(o0)\nrender(o0)\n";
    assert_eq!(seeds(body), vec![93]);
    let body = "let b = noise().noise()\nlet a = b(_id: \"q\")\nlet c = a(_id: \"r\")\nlet b = noise\nlet d = c\nd().write(o0)\nrender(o0)\n";
    assert_eq!(seeds(body), vec![60]);
    // A call rebind resolves the callee to a partial, so the copy still
    // re-declares it under its own let key.
    let body = "let a = noise().noise()\nlet c = a()\nlet a = noise()\nlet d = c\nd().write(o0)\nrender(o0)\n";
    assert_eq!(seeds(body), vec![60]);
}
