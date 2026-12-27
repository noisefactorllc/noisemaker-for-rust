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
