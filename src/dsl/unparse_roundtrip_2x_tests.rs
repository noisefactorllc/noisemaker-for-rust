//! 2.x `unparse_dsl` fidelity beyond arrow bindings: every other node the
//! parser can hold is printed back as DSL source that parses to the same tree.
//!
//! Each fixture is parsed, unparsed, parsed again, and unparsed a second time;
//! the two texts must be identical, which pins both directions at once (the
//! second text is produced from the tree the first text parsed into).

#[cfg(test)]
mod tests {
    use crate::dsl::{
        DslChain, DslChainElement, DslControl, DslProgram, DslValue, PartItem, RenderPlan,
        compile_dsl, parse_dsl, unparse_dsl,
    };

    // `unparse_dsl` prints no locations, so it is the canonical form of a tree.
    fn round_trip(name: &str, source: &str) -> (String, DslProgram) {
        let parsed = parse_dsl(source, name).expect("the fixture parses");
        let text = unparse_dsl(&parsed);
        let reparsed = parse_dsl(&text, "unparsed").expect("the unparsed text parses");
        assert_eq!(
            unparse_dsl(&reparsed),
            text,
            "{name}: unparsing is stable after one round trip:\n{text}"
        );
        (text, reparsed)
    }

    // A fixture that also compiles must keep its diagnostics and plan: printing
    // a program cannot change what it means. The trees hold source locations,
    // which name the new text, so they are compared through the unparser;
    // diagnostics are compared by message for the same reason.
    fn round_trip_and_compile(name: &str, source: &str) -> String {
        let (text, _) = round_trip(name, source);
        let first = compile_dsl(source, name).expect("the fixture compiles");
        let second = compile_dsl(&text, "unparsed").expect("the unparsed text compiles");
        assert_eq!(
            unparse_dsl(&first.ast),
            unparse_dsl(&second.ast),
            "{name}: the plan differs:\n{text}"
        );
        let messages = |plan: &RenderPlan| -> Vec<String> {
            plan.diagnostics
                .iter()
                .map(|diagnostic| diagnostic.message.clone())
                .collect()
        };
        assert_eq!(
            messages(&first),
            messages(&second),
            "{name}: the diagnostics differ:\n{text}"
        );
        assert_eq!(first.render_surface, second.render_surface, "{name}");
        text
    }

    fn chains(program: &DslProgram) -> &[DslChain] {
        &program.chains
    }

    // Every control statement anywhere in the program, parts and nested
    // blocks included, in source order.
    fn controls(program: &DslProgram) -> Vec<&DslControl> {
        fn walk_chain<'a>(chain: &'a DslChain, out: &mut Vec<&'a DslControl>) {
            for element in &chain.calls {
                match element {
                    DslChainElement::Control(control) => {
                        out.push(control);
                        if let DslControl::If(branches) = control {
                            for branch in branches {
                                walk_items(&branch.body, out);
                            }
                        }
                    }
                    DslChainElement::Maybe { body, .. } => walk_items(body, out),
                    _ => {}
                }
            }
        }
        fn walk_items<'a>(items: &'a [PartItem], out: &mut Vec<&'a DslControl>) {
            for item in items {
                match item {
                    PartItem::Let(_) => {}
                    PartItem::Chain(chain) | PartItem::Tail(chain) => walk_chain(chain, out),
                }
            }
        }
        let mut out = Vec::new();
        for chain in &program.chains {
            walk_chain(chain, &mut out);
        }
        for part in &program.parts {
            walk_items(&part.body, &mut out);
        }
        out
    }

    #[test]
    fn headers_seed_gamut_migration_shaders_round_trip() {
        let source = "search synth, filter\nshaders 1.0.353\nseed 4294967295\ngamut p3\n\
                      migration 2\nnoise(scaleX: 1).write(o0)\nrender(o0)\n";
        let text = round_trip_and_compile("headers", source);
        assert!(text.contains("seed 4294967295\n"), "{text}");
        assert!(text.contains("gamut p3\n"), "{text}");
        assert!(text.contains("migration 2\n"), "{text}");
        assert!(text.contains("shaders 1.0.353\n"), "{text}");
        // `parse_dsl` reads `shaders(...)` only after `search`, so the search
        // line stays first in the printed program.
        assert!(text.starts_with("search synth, filter\n"), "{text}");
        let (_, program) = round_trip("headers", source);
        assert_eq!(program.seed, Some(u32::MAX));
        assert_eq!(program.gamut, Some("p3"));
        assert_eq!(program.migration, Some(2));
        assert_eq!(
            program.shaders.as_ref().map(|s| s.version.as_str()),
            Some("1.0.353")
        );
    }

    #[test]
    fn control_flow_if_elif_else_break_continue_return_round_trips() {
        let source = "search synth\npart p {\n  if (1) {\n    noise()\n  } elif \
                      (0.5) {\n    noise(scaleX: 2)\n  } else {\n    solid(color: [1, 0, 0])\n  }\n}\n\
                      noise(scaleX: 1).write(o0)\n";
        let text = round_trip("if", source).0;
        // `write_control` prints the keyword and its condition without a space,
        // which is the form `parse_statement` reads back.
        assert!(text.contains("if(1.0) {"), "{text}");
        assert!(text.contains("} elif(0.5) {"), "{text}");
        assert!(text.contains("} else {"), "{text}");
        let (_, program) = round_trip("if", source);
        let found = controls(&program);
        let branches = match found.first() {
            Some(DslControl::If(branches)) => branches,
            other => panic!("expected an if, got {other:?}"),
        };
        assert_eq!(branches.len(), 3, "if/elif/else is three branches");
        assert!(branches[0].condition.is_some() && branches[1].condition.is_some());
        assert!(branches[2].condition.is_none(), "the else has no condition");

        // `break`, `continue` and a bare plus a valued `return` are statements,
        // so each must be printed inside a block to be read back.
        for (name, statement, expected) in [
            ("break", "break", "break"),
            ("continue", "continue", "continue"),
            ("return", "return", "return"),
            ("return-value", "return 3", "return 3.0"),
        ] {
            let body = format!(
                "search synth\npart p {{\n  if (1) {{\n    {statement}\n  }}\n}}\nnoise(scaleX: 1).write(o0)\n"
            );
            let text = round_trip(name, &body).0;
            assert!(text.contains(expected), "{name}: {text}");
        }
        let returned =
            "search synth\npart p {\n  if (1) {\n    return\n  }\n}\nnoise(scaleX: 1).write(o0)\n";
        let (_, program) = round_trip("return-bare", returned);
        let value = controls(&program)
            .iter()
            .find_map(|control| match *control {
                DslControl::Return(value) => Some(value.clone()),
                _ => None,
            });
        assert!(
            matches!(value, Some(None)),
            "a bare return keeps no value: {value:?}"
        );
    }

    #[test]
    fn maybe_probability_and_body_round_trip() {
        let source =
            "search synth\nnoise(scaleX: 1)\n  maybe(0.25) {\n    .write(o1)\n  }\n  .write(o0)\n";
        let text = round_trip("maybe", source).0;
        assert!(text.contains("maybe(0.25) {"), "{text}");
        let (_, program) = round_trip("maybe", source);
        let probability = chains(&program)[0]
            .calls
            .iter()
            .find_map(|element| match element {
                DslChainElement::Maybe {
                    probability, body, ..
                } => Some((probability.clone(), body.len())),
                _ => None,
            })
            .expect("the chain keeps its maybe");
        assert!(
            matches!(*probability.0, DslValue::Number(p) if (p - 0.25).abs() < f64::EPSILON),
            "the probability survives: {:?}",
            probability.0
        );
        assert_eq!(probability.1, 1, "the maybe body keeps its one element");
    }

    #[test]
    fn subchain_name_and_id_round_trip() {
        // The single-element bodies are dot-prefixed, and `write` is rejected
        // inside a subchain body, so each body holds an effect. Each fixture is
        // checked against its own printed text, since one program need not print
        // another's subchain arguments.
        for (source, expected) in [
            (
                "search synth\nnoise(scaleX: 1).subchain(name: \"a\", id: \"b\") {\n  .invert()\n}\n  .write(o0)\n",
                "subchain(name: \"a\", id: \"b\") {",
            ),
            (
                "search synth\nnoise(scaleX: 1).subchain(id: \"onlyid\") {\n  .invert()\n  .mirror()\n}\n",
                "subchain(id: \"onlyid\") {",
            ),
        ] {
            let text = round_trip("subchain", source).0;
            assert!(text.contains(expected), "{expected}: {text}");
            // Every element of a subchain body is dot-prefixed, including the
            // first, so the body reads back as chain elements.
            assert!(text.contains("{\n  .invert()\n"), "{text}");
        }
        let (_, program) = round_trip(
            "subchain",
            "search synth\nnoise(scaleX: 1).subchain(name: \"a\", id: \"b\") {\n  .invert()\n  .mirror()\n}\n  .write(o0)\n",
        );
        let subchain = chains(&program)[0]
            .calls
            .iter()
            .find_map(|element| match element {
                DslChainElement::Subchain(subchain) => Some(subchain),
                _ => None,
            })
            .expect("the chain keeps its subchain");
        assert_eq!(subchain.name.as_deref(), Some("a"));
        assert_eq!(subchain.id.as_deref(), Some("b"));
        assert_eq!(subchain.body.len(), 2, "the body keeps both elements");
    }

    #[test]
    fn element_keywords_id_seed_and_skip_round_trip() {
        let source = "search synth\npart p {\n  noise(scaleX: 1)\n}\nread(o1, _id: \"readid\") \
                      .write(o0)\nuse(p, _seed: 3).write(o1)\nnoise(scaleX: 1) \
                      .adjust(_skip: true)\n  .write(o2)\n";
        let text = round_trip("keywords", source).0;
        assert!(text.contains("_id: \"readid\""), "{text}");
        assert!(text.contains("_seed: 3.0"), "{text}");
        assert!(text.contains("_skip: true"), "{text}");
        // Printing drops none of them: the reparsed texts agree element by
        // element through the unparser itself.
        let (_, program) = round_trip("keywords", source);
        let names: Vec<String> = chains(&program)
            .iter()
            .flat_map(|chain| chain.calls.iter())
            .flat_map(|element| match element {
                DslChainElement::Call(call) => call
                    .args
                    .iter()
                    .filter_map(|argument| argument.name.clone())
                    .collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        for expected in ["_id", "_seed", "_skip"] {
            assert!(
                names.iter().any(|name| name == expected),
                "{expected} is not an argument name: {names:?}"
            );
        }
    }

    #[test]
    fn hex_colors_and_array_literals_round_trip() {
        let source = "search synth\nsolid(color: #ff8000).write(o0)\n\
                      solid(color: [0.25, 0.5, 0.75]).write(o1)\n";
        let text = round_trip_and_compile("hex", source);
        // A hex color is an array of normalized components once parsed, so the
        // printed program keeps the values, not the `#` spelling.
        assert!(!text.contains('#'), "no hex survives: {text}");
        let (_, program) = round_trip("hex", source);
        let colors: Vec<Vec<f64>> = chains(&program)
            .iter()
            .flat_map(|chain| chain.calls.iter())
            .filter_map(|element| match element {
                DslChainElement::Call(call) => call.args.iter().find_map(|argument| {
                    argument
                        .name
                        .as_deref()
                        .filter(|n| *n == "color")
                        .map(|_| &argument.value)
                }),
                _ => None,
            })
            .map(|value| match value {
                DslValue::Array { values, .. } => values
                    .iter()
                    .map(|item| match item {
                        DslValue::Number(number) => *number,
                        other => panic!("non-numeric component: {other:?}"),
                    })
                    .collect(),
                other => panic!("expected an array color, got {other:?}"),
            })
            .collect();
        assert_eq!(colors.len(), 2, "both colors are kept");
        assert_eq!(colors[0].len(), 3);
        assert!((colors[0][0] - 1.0).abs() < 1e-12, "{:?}", colors[0]);
        assert!((colors[1][1] - 0.5).abs() < 1e-12, "{:?}", colors[1]);
    }

    #[test]
    fn automation_values_osc_midi_and_audio_round_trip() {
        let source = "search synth\nnoise(scaleX: osc(type: sine, speed: 2)).write(o0)\n\
                      noise(scaleY: midi(channel: 1, cc: 74)).write(o1)\n\
                      noise(seed: audio(band: 3)).write(o2)\n";
        let text = round_trip("automation", source).0;
        assert!(text.contains("osc(type: sine, speed: 2.0)"), "{text}");
        assert!(text.contains("midi(channel: 1.0, cc: 74.0)"), "{text}");
        assert!(text.contains("audio(band: 3.0)"), "{text}");
        let (_, program) = round_trip("automation", source);
        let called: Vec<String> = chains(&program)
            .iter()
            .flat_map(|chain| chain.calls.iter())
            .filter_map(|element| match element {
                DslChainElement::Call(call) => {
                    call.args.iter().find_map(|argument| match &argument.value {
                        DslValue::Call(inner) => Some(inner.name.clone()),
                        _ => None,
                    })
                }
                _ => None,
            })
            .collect();
        assert_eq!(
            called,
            vec!["osc".to_string(), "midi".to_string(), "audio".to_string()]
        );
    }
}
