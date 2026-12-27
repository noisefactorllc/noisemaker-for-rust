use noisemaker_cpu::{ParamValue, RenderStep, compile_dsl};

// The public Rust 2.x compiler must bind a saved mixer's inline `blendTex:`
// argument to the producer that was current when the mixer was saved, not to
// whatever later `let` rebinds that name.
const HEADER: &str = "search synth, mixer\nseed 7\n";

fn producer_of_saved_a(
    body: &str,
) -> (
    String,
    std::collections::BTreeMap<String, ParamValue>,
    ParamValue,
) {
    let source = format!("{HEADER}{body}\nrender(o0)\n");
    let plan = compile_dsl(&source, "saved").expect("must compile");
    assert!(
        plan.diagnostics.is_empty(),
        "unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let mixer = plan
        .chains
        .iter()
        .flat_map(|chain| &chain.steps)
        .find(|step| matches!(step, RenderStep::Effect { effect_id, .. } if effect_id == "mixer/blendMode"))
        .expect("saved blendMode step");
    let RenderStep::Effect { inline_chains, .. } = mixer else {
        unreachable!()
    };
    let inline = inline_chains.first().expect("saved blendTex chain");
    let RenderStep::Effect {
        effect_id, params, ..
    } = &inline.chain.steps[0]
    else {
        panic!("expected the producer effect inside blendTex");
    };
    (effect_id.clone(), params.clone(), params["octaves"].clone())
}

#[test]
fn saved_blend_argument_keeps_the_producer_identity_at_save_time() {
    let (effect, params, octaves) = producer_of_saved_a(
        "let c = noise(octaves: 3)\nlet a = blendMode(blendTex: c())\nlet c = noise(octaves: 5)\nsolid().a().write(o0)",
    );
    assert_eq!(effect, "synth/noise");
    assert_eq!(
        params["seed"],
        ParamValue::Int(83),
        "producer seed at save time: {params:?}"
    );
    assert_eq!(octaves, ParamValue::Int(3), "octaves at save time");
}

#[test]
fn rebinding_after_the_save_does_not_change_the_captured_producer() {
    // Control: the producer already has octaves 5 when `a` is saved, so the
    // later rebind to 3 is invisible rather than overriding the capture.
    let (effect, params, octaves) = producer_of_saved_a(
        "let c = noise(octaves: 5)\nlet a = blendMode(blendTex: c())\nlet c = noise(octaves: 3)\nsolid().a().write(o0)",
    );
    assert_eq!(effect, "synth/noise");
    assert_eq!(params["seed"], ParamValue::Int(83), "{params:?}");
    assert_eq!(octaves, ParamValue::Int(5));
}

#[test]
fn bare_generator_rebinding_after_the_save_keeps_the_saved_generator() {
    let (effect, params, _) = producer_of_saved_a(
        "let n = noise\nlet a = blendMode(blendTex: n())\nlet n = perlin\nsolid().a().write(o0)",
    );
    assert_eq!(effect, "synth/noise", "saved argument must stay noise");
    // A reused bare generator copy gets its own seed slot, so only the
    // generator identity and the options matter here.
    assert_eq!(params["octaves"], ParamValue::Int(2), "{params:?}");
}
