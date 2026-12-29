use noisemaker_cpu::{ElementKey, RenderPlan, RenderStep, compile_dsl};

fn hero_key() -> ElementKey {
    ElementKey {
        op: "filter.feedback".into(),
        key: "id_hero@filter.feedback".into(),
        media_texture_id: None,
    }
}

// (effect_id, element_id, state_key) for each effect step, in chain order.
fn effects(plan: &RenderPlan) -> Vec<(&str, Option<&str>, Option<&str>)> {
    plan.chains
        .iter()
        .flat_map(|chain| chain.steps.iter())
        .filter_map(|step| match step {
            RenderStep::Effect {
                effect_id,
                element_id,
                state_key,
                ..
            } => Some((
                effect_id.as_str(),
                element_id.as_deref(),
                state_key.as_deref(),
            )),
            _ => None,
        })
        .collect()
}

// A labelled feedback is keyed by its label alone, so swapping the two
// labelled statements must not move either key; an unlabelled feedback has no
// key and is addressed only as `node_<step_index>`, which no labelled key may
// ever equal.
#[test]
fn labelled_keys_survive_statement_swap_while_unlabelled_stays_positional() {
    let hero_first = "search synth, filter\nnoise().feedback(_id: \"hero\", iterationCount: 1).write(o1)\nnoise().feedback(_id: \"tail\", iterationCount: 1).write(o0)\nrender(o0)\n";
    let hero_last = "search synth, filter\nnoise().feedback(_id: \"tail\", iterationCount: 1).write(o0)\nnoise().feedback(_id: \"hero\", iterationCount: 1).write(o1)\nrender(o1)\n";

    let plans = [
        compile_dsl(hero_first, "<test>").expect("compile hero_first"),
        compile_dsl(hero_last, "<test>").expect("compile hero_last"),
    ];
    let mut hero_indices = Vec::new();
    for plan in &plans {
        assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
        let steps = effects(plan);
        let hero = steps
            .iter()
            .find(|(_, id, _)| *id == Some("hero"))
            .expect("hero step present");
        let tail = steps
            .iter()
            .find(|(_, id, _)| *id == Some("tail"))
            .expect("tail step present");
        assert_eq!(hero.0, "filter/feedback");
        assert_eq!(hero.2, Some("id_hero@filter.feedback"));
        assert_eq!(tail.2, Some("id_tail@filter.feedback"));
        assert_ne!(hero.2, tail.2, "labels must not collapse onto one key");
        assert_eq!(plan.element_keys.get("hero"), Some(&hero_key()));
        // The swap moves the hero statement between chains as well as steps,
        // so the index is read from the chain that actually holds it.
        hero_indices.push(
            plan.chains
                .iter()
                .flat_map(|chain| chain.steps.iter())
                .find_map(|step| match step {
                    RenderStep::Effect {
                        element_id: Some(id),
                        step_index,
                        ..
                    } if id == "hero" => Some(step_index.expect("hero has an index")),
                    _ => None,
                })
                .expect("hero index"),
        );
    }
    // The swap really did move the labelled step, so the key stability above
    // is not an artefact of both sources compiling to the same order.
    assert_ne!(hero_indices[0], hero_indices[1], "hero index must move");

    let unlabelled = compile_dsl(
        "search synth, filter\nnoise().feedback(iterationCount: 1).write(o0)\nrender(o0)\n",
        "<test>",
    )
    .expect("compile unlabelled");
    let positional = effects(&unlabelled);
    assert_eq!(positional.len(), 2);
    let (_, id, key) = positional[1];
    assert_eq!(
        (id, key),
        (None, None),
        "unlabelled feedback carries no key"
    );
    let node_key = format!("node_{}", hero_indices[0]);
    for plan in &plans {
        for (_, element_id, state_key) in effects(plan) {
            match state_key {
                Some(key) => {
                    assert!(key.starts_with("id_"), "labelled key shape: {key}");
                    assert_ne!(key, node_key, "labelled key must not borrow {node_key}");
                    assert!(element_id.is_some(), "only a labelled step may carry {key}");
                }
                // The unlabelled synth step ahead of each feedback has no key
                // either, so a key is never invented for an anonymous step.
                None => assert!(
                    element_id.is_none(),
                    "unlabelled step {element_id:?} must not borrow a key"
                ),
            }
        }
    }
}

#[test]
fn feedback_id_survives_inserted_step_ahead_of_it() {
    let source_a = "search synth, filter\nnoise().feedback(_id: \"hero\", iterationCount: 1).write(o0)\nrender(o0)\n";
    let source_b = "search synth, filter\nnoise(seed: 1).write(o1)\nnoise().feedback(_id: \"hero\", iterationCount: 1).write(o0)\nrender(o0)\n";
    let plan_a = compile_dsl(source_a, "<test>").expect("compile source_a");
    let plan_b = compile_dsl(source_b, "<test>").expect("compile source_b");

    assert!(plan_a.diagnostics.is_empty(), "{:?}", plan_a.diagnostics);
    assert!(plan_b.diagnostics.is_empty(), "{:?}", plan_b.diagnostics);

    // The inserted statement only reallocates physical steps: the feedback
    // keeps the same named identity and the same chain-local state key.
    assert_eq!(plan_a.element_keys.get("hero"), Some(&hero_key()));
    assert_eq!(plan_b.element_keys.get("hero"), Some(&hero_key()));

    assert_eq!(
        effects(&plan_a),
        vec![
            ("synth/noise", None, None),
            (
                "filter/feedback",
                Some("hero"),
                Some("id_hero@filter.feedback")
            ),
        ]
    );
    let moved = effects(&plan_b);
    assert_eq!(
        moved,
        vec![
            ("synth/noise", None, None),
            ("synth/noise", None, None),
            (
                "filter/feedback",
                Some("hero"),
                Some("id_hero@filter.feedback")
            ),
        ]
    );
    // The inserted statement and its chain alias take physical slots too, so
    // the hero step's index shifts from 1 to 3 while its state key does not.
    assert_eq!(hero_step_indices(&plan_a), vec![1]);
    assert_eq!(hero_step_indices(&plan_b), vec![3]);

    let source_other = source_b.replace("_id: \"hero\"", "_id: \"other\"");
    let plan_other = compile_dsl(&source_other, "<test>").expect("compile source_other");
    assert!(
        plan_other.diagnostics.is_empty(),
        "{:?}",
        plan_other.diagnostics
    );
    let other = effects(&plan_other);
    assert_eq!(
        other[2],
        (
            "filter/feedback",
            Some("other"),
            Some("id_other@filter.feedback")
        )
    );
    assert_ne!(other[2].2, moved[2].2);
}

// The feedback step occupies a different physical slot once the unrelated
// write is inserted; only the stable key is expected to be shared.
fn hero_step_indices(plan: &RenderPlan) -> Vec<usize> {
    plan.chains
        .iter()
        .flat_map(|chain| chain.steps.iter())
        .filter_map(|step| match step {
            RenderStep::Effect {
                element_id: Some(id),
                step_index: Some(index),
                ..
            } if id == "hero" => Some(*index),
            _ => None,
        })
        .collect()
}
