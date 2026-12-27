//! 2.x particle ownership: a labelled `pointsEmit` keeps its element identity,
//! state key, step index, parameters and inherited seed through following
//! modifiers, and keeps its slot in the production iteration plan. Everything
//! here is compiled from real DSL; no synthetic `IterationStep` output.

use noisemaker_cpu::catalog::effect_catalog;
use noisemaker_cpu::dsl::{RenderStep, compile_dsl};
use noisemaker_cpu::iteration::{IterationStep, compute_iteration_groups_with_catalog};
use noisemaker_cpu::{ParamValue, RenderPlan};

fn plan(emit_args: &str, modifier: &str) -> RenderPlan {
    let text = format!(
        "search synth, points, render\nseed 7\n\
         noise().pointsEmit({emit_args}){modifier}.pointsRender().write(o0)\nrender(o0)"
    );
    let plan = compile_dsl(&text, "emitter_owner").expect("DSL compiles");
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
    plan
}

/// Chain position, element identity, state key and plan step index.
type Id = (usize, Option<String>, Option<String>, Option<usize>);

fn effect_step<'a>(plan: &'a RenderPlan, effect_id: &str) -> (usize, &'a RenderStep) {
    plan.chains[0]
        .steps
        .iter()
        .enumerate()
        .find(
            |(_, step)| matches!(step, RenderStep::Effect { effect_id: id, .. } if id == effect_id),
        )
        .unwrap_or_else(|| panic!("no {effect_id} step"))
}

fn identity(plan: &RenderPlan, effect_id: &str) -> Id {
    let (index, step) = effect_step(plan, effect_id);
    let RenderStep::Effect {
        element_id,
        state_key,
        step_index,
        ..
    } = step
    else {
        panic!("not an effect step");
    };
    (index, element_id.clone(), state_key.clone(), *step_index)
}

fn params(plan: &RenderPlan, effect_id: &str) -> std::collections::BTreeMap<String, ParamValue> {
    let (_, step) = effect_step(plan, effect_id);
    let RenderStep::Effect { params, .. } = step else {
        panic!("not an effect step");
    };
    params.clone()
}

fn field(plan: &RenderPlan, effect_id: &str, name: &str) -> ParamValue {
    params(plan, effect_id)
        .remove(name)
        .unwrap_or_else(|| panic!("{effect_id} has no {name}"))
}

fn inherited(plan: &RenderPlan, effect_id: &str) -> Vec<String> {
    let (_, step) = effect_step(plan, effect_id);
    let RenderStep::Effect {
        inherited_seeds, ..
    } = step
    else {
        panic!("not an effect step");
    };
    inherited_seeds.clone()
}

/// Grouping exactly as the renderer builds it: every plan step in order,
/// catalog-aware, each group paired with its offset into the compiled list.
fn iteration_layout(plan: &RenderPlan) -> Vec<(usize, bool, Vec<String>)> {
    let steps: Vec<IterationStep> = plan.chains[0]
        .steps
        .iter()
        .map(|step| match step {
            RenderStep::Read { .. } => IterationStep::Read,
            RenderStep::Write { .. } => IterationStep::Write,
            RenderStep::Read3d { .. } => IterationStep::Read3d,
            RenderStep::Write3d { .. } => IterationStep::Write3d,
            RenderStep::Effect {
                effect_id, params, ..
            } => IterationStep::Effect {
                effect_id: effect_id.clone(),
                params: params.clone(),
            },
        })
        .collect();
    let catalog = effect_catalog().expect("catalog");
    let groups = compute_iteration_groups_with_catalog(&steps, catalog).expect("iteration plan");
    let mut offset = 0usize;
    groups
        .into_iter()
        .map(|group| {
            let ids = group
                .steps
                .iter()
                .map(|step| match step {
                    IterationStep::Effect { effect_id, .. } => effect_id.clone(),
                    other => format!("{other:?}"),
                })
                .collect();
            let entry = (offset, group.iterated, ids);
            offset += group.steps.len();
            entry
        })
        .collect()
}

fn owner_group(layout: &[(usize, bool, Vec<String>)], index: usize) -> (usize, bool, Vec<String>) {
    layout
        .iter()
        .find(|(offset, _, ids)| index >= *offset && index < *offset + ids.len())
        .cloned()
        .unwrap_or_else(|| panic!("step {index} is in no group"))
}

#[test]
fn labelled_emitter_keeps_identity_and_seed_through_modifiers() {
    let plain = plan("_id: \"emit\"", ".life()");
    let labelled_modifier = plan("_id: \"emit\"", ".life(_id: \"mod\")");
    let other_modifier = plan("_id: \"emit\"", ".flow()");

    let emit = identity(&plain, "render/pointsEmit");
    assert_eq!(emit.0, 1);
    assert_eq!(emit.1.as_deref(), Some("emit"));
    assert_eq!(emit.2.as_deref(), Some("id_emit@render.pointsEmit"));
    assert_eq!(emit.3, Some(1));
    assert_eq!(
        field(&plain, "render/pointsEmit", "seed"),
        ParamValue::Int(39)
    );
    assert_eq!(inherited(&plain, "render/pointsEmit"), ["seed"]);

    // No modifier kind may take the emitter's identity, key, index, parameters
    // or inherited seeds.
    for modified in [&labelled_modifier, &other_modifier] {
        assert_eq!(identity(modified, "render/pointsEmit"), emit);
        assert_eq!(
            params(modified, "render/pointsEmit"),
            params(&plain, "render/pointsEmit")
        );
        assert_eq!(inherited(modified, "render/pointsEmit"), ["seed"]);
    }

    // The labelled modifier is its own element, with its own key and seed.
    let life = identity(&labelled_modifier, "points/life");
    assert_eq!(life.1.as_deref(), Some("mod"));
    assert_eq!(life.2.as_deref(), Some("id_mod@points.life"));
    assert_ne!(life.3, emit.3);

    let bare_life = identity(&plain, "points/life");
    assert_eq!((bare_life.1, bare_life.2), (None, None));
    assert_ne!(
        field(&plain, "points/life", "matrixSeed"),
        field(&labelled_modifier, "points/life", "matrixSeed")
    );

    assert_eq!(
        plain.element_keys.keys().collect::<Vec<_>>(),
        ["emit"].iter().collect::<Vec<_>>()
    );
    assert_eq!(
        labelled_modifier.element_keys.keys().collect::<Vec<_>>(),
        ["emit", "mod"].iter().collect::<Vec<_>>()
    );
    assert_eq!(
        labelled_modifier.element_keys["emit"].key,
        "id_emit@render.pointsEmit"
    );
}

#[test]
fn emitter_owner_differs_by_label_and_unlabelled_has_none() {
    let labelled = plan("_id: \"emit\"", ".life()");
    let other = plan("_id: \"other\"", ".life()");
    let bare = plan("", ".life()");

    let other_emit = identity(&other, "render/pointsEmit");
    assert_eq!(other_emit.1.as_deref(), Some("other"));
    assert_eq!(other_emit.2.as_deref(), Some("id_other@render.pointsEmit"));

    // Label identity feeds the inherited seed, so owners differ per label.
    assert_eq!(
        field(&labelled, "render/pointsEmit", "seed"),
        ParamValue::Int(39)
    );
    assert_eq!(
        field(&other, "render/pointsEmit", "seed"),
        ParamValue::Int(95)
    );
    assert_eq!(
        field(&bare, "render/pointsEmit", "seed"),
        ParamValue::Int(93)
    );

    let bare_emit = identity(&bare, "render/pointsEmit");
    assert_eq!(
        (bare_emit.1, bare_emit.2, bare_emit.3),
        (None, None, Some(1))
    );
    assert_eq!(inherited(&bare, "render/pointsEmit"), ["seed"]);
    assert!(bare.element_keys.is_empty());

    // The unlabelled render step never takes ownership from the emitter.
    for plan in [&labelled, &bare] {
        let render = identity(plan, "render/pointsRender");
        assert_eq!((render.1, render.2), (None, None));
    }
}

#[test]
fn explicit_emitter_seed_survives_modifiers_and_grouping_is_unchanged() {
    let explicit = plan("_id: \"emit\", seed: 3", ".life(_id: \"mod\")");
    assert_eq!(
        field(&explicit, "render/pointsEmit", "seed"),
        ParamValue::Int(3)
    );
    assert!(inherited(&explicit, "render/pointsEmit").is_empty());

    let labelled = plan("_id: \"emit\"", ".life()");
    let other = plan("_id: \"other\"", ".life()");
    let bare = plan("", ".life()");
    let layouts: Vec<_> = [&labelled, &other, &bare]
        .iter()
        .map(|plan| iteration_layout(plan))
        .collect();
    assert_eq!(layouts[1], layouts[0]);
    assert_eq!(layouts[2], layouts[0]);

    // The emitter keeps the same slot inside the same iterated group.
    let (emit_index, emit) = effect_step(&labelled, "render/pointsEmit");
    let owner = owner_group(&layouts[0], emit_index);
    assert_eq!(owner.0, emit_index - 1);
    assert!(owner.1, "emitter group is iterated");
    assert_eq!(owner.2.len(), 4);
    assert_eq!(owner.2[1], "render/pointsEmit");
    assert_eq!(owner, owner_group(&layouts[1], emit_index));
    assert_eq!(owner, owner_group(&layouts[2], emit_index));

    let RenderStep::Effect { effect_id, .. } = emit else {
        panic!("not an effect step");
    };
    assert_eq!(effect_id, "render/pointsEmit");
    assert!(bare.element_keys.is_empty());
}

#[test]
fn duplicate_label_is_reported_and_the_emitter_keeps_the_id() {
    let text = "search synth, points, render\nseed 7\n\
                noise().pointsEmit(_id: \"emit\").life(_id: \"emit\")\
                .pointsRender().write(o0)\nrender(o0)";
    let plan = compile_dsl(text, "emitter_owner").expect("DSL compiles");
    let codes: Vec<_> = plan
        .diagnostics
        .iter()
        .map(|diagnostic| (diagnostic.code.as_str(), diagnostic.severity.as_str()))
        .collect();
    assert_eq!(codes, [("S010", "warning")]);

    // Ownership stays with the element compiled first.
    let emit = identity(&plan, "render/pointsEmit");
    assert_eq!(emit.1.as_deref(), Some("emit"));
    assert_eq!(emit.2.as_deref(), Some("id_emit@render.pointsEmit"));
    assert_eq!(
        field(&plan, "render/pointsEmit", "seed"),
        ParamValue::Int(39)
    );

    let life = identity(&plan, "points/life");
    assert_eq!((life.1, life.2), (None, None));

    assert_eq!(
        plan.element_keys.keys().collect::<Vec<_>>(),
        ["emit"].iter().collect::<Vec<_>>()
    );
    assert_eq!(plan.element_keys["emit"].key, "id_emit@render.pointsEmit");
    assert_eq!(plan.element_keys["emit"].op, "render.pointsEmit");
}
