use noisemaker_cpu::{ParamValue, RenderStep, compile_dsl};

// GAP-838 (engine 2.x): a saved texture chain that refers to itself must fail
// with a compiler diagnostic, including when the recursive call is not the
// first chain element. Reentry is detected by binding identity in the
// compiler, so nothing here depends on catching a panic.
const HEADER: &str = "search synth, mixer, filter\nseed 7\n";

fn compile(body: &str) -> Result<noisemaker_cpu::RenderPlan, noisemaker_cpu::DslError> {
    compile_dsl(&format!("{HEADER}{body}\n"), "recursive.dsl")
}

fn assert_cycle(body: &str, name: &str) {
    let error = compile(body).expect_err("a recursive saved chain must be refused");
    assert_eq!(
        error.message,
        format!("Circular effect binding '{name}'"),
        "unexpected diagnostic for {body:?}"
    );
    assert!(
        error.line > 0,
        "the diagnostic must carry a source location: {error}"
    );
}

// A saved chain of more than one call is not callable at all. The established
// S001 unknown-effect diagnostic refuses it before any expansion, which is why
// the multi-call forms below cannot overflow.
fn assert_unknown_effect(body: &str, name: &str) {
    let error = compile(body).expect_err("a recursive saved chain must be refused");
    assert_eq!(
        error.message,
        format!("S001: Unknown effect: '{name}'"),
        "unexpected diagnostic for {body:?}"
    );
    assert!(
        error.line > 0,
        "the diagnostic must carry a source location: {error}"
    );
}

// The same saved texture used twice, the second time inside the argument that
// overrides its own blendTex. `m` is not inside itself: the inner `m` resolves
// its arguments from the declaration, and both uses close before the next
// opens. This program is accepted by the engine and must stay accepted.
#[test]
fn a_saved_texture_may_be_reused_inside_a_nested_argument() {
    let plan = compile(
        "let m = blendMode(blendTex: noise())\nnoise().m(blendTex: noise().m()).write(o0)\nrender(o0)",
    )
    .expect("reusing a saved texture in a nested argument is not a cycle");
    assert!(
        plan.diagnostics.is_empty(),
        "unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let outside = plan
        .chains
        .iter()
        .flat_map(|chain| &chain.steps)
        .find_map(|step| match step {
            RenderStep::Effect {
                effect_id,
                inline_chains,
                ..
            } if effect_id == "mixer/blendMode" => Some(inline_chains),
            _ => None,
        })
        .expect("the call-site blendMode");
    assert_eq!(outside.len(), 1, "blendTex holds one chain");
    let inner = &outside[0].chain.steps;
    let RenderStep::Effect {
        effect_id: first, ..
    } = &inner[0]
    else {
        panic!("expected the argument to begin with a generator");
    };
    assert_eq!(first, "synth/noise");
    let RenderStep::Effect {
        effect_id: reused,
        inline_chains: reused_args,
        ..
    } = &inner[1]
    else {
        panic!("the saved mixer must expand inside the argument");
    };
    assert_eq!(reused, "mixer/blendMode");
    let RenderStep::Effect {
        effect_id: producer,
        params,
        ..
    } = &reused_args[0].chain.steps[0]
    else {
        panic!("expected the saved blendTex producer");
    };
    assert_eq!(producer, "synth/noise");
    assert_eq!(
        params["octaves"],
        ParamValue::Int(2),
        "the inner reuse keeps the saved argument: {params:?}"
    );
}

#[test]
fn a_saved_texture_that_contains_itself_reports_a_cycle() {
    assert_cycle(
        "let c = blendMode(blendTex: noise().c())\nnoise().c().write(o0)\nrender(o0)",
        "c",
    );
}

#[test]
fn a_recursive_saved_texture_reached_through_a_suffix_reports_a_cycle() {
    // The consuming call is not the first element of its chain: the mixer is
    // reached after a generator, so the saved chain re-enters its own expansion
    // there rather than being the chain head.
    assert_cycle(
        "let c = blendMode(blendTex: noise().c())\nnoise().c().c().write(o0)\nrender(o0)",
        "c",
    );
    assert_cycle(
        "let c = blendMode(blendTex: noise().c())\nnoise().blendMode(blendTex: noise().c()).write(o0)\nrender(o0)",
        "c",
    );
}

#[test]
fn a_recursive_saved_texture_that_is_called_first_reports_a_cycle() {
    assert_cycle(
        "let c = blendMode(blendTex: noise().c())\nc().write(o0)\nrender(o0)",
        "c",
    );
}

#[test]
fn a_saved_texture_recursing_through_a_nested_chain_argument_reports_a_cycle() {
    assert_cycle(
        "let c = blendMode(blendTex: blur(tex: noise().c()))\nnoise().c().write(o0)\nrender(o0)",
        "c",
    );
}

#[test]
fn mutually_recursive_saved_textures_are_refused() {
    // Two-call saved chains are not callable, so the established S001 names the
    // binding instead of expanding it.
    assert_unknown_effect(
        "let a = noise().b()\nlet b = noise().a()\nnoise().a().write(o0)\nrender(o0)",
        "a",
    );
    assert_cycle(
        "let a = blendMode(blendTex: noise().b())\nlet b = blendMode(blendTex: noise().a())\nnoise().a().write(o0)\nrender(o0)",
        "a",
    );
}

#[test]
fn a_saved_texture_recursing_through_an_alias_reports_a_cycle() {
    // `d` is a copy of the same declaration, so its captures are the identity
    // the compiler compares.
    assert_cycle(
        "let c = blendMode(blendTex: noise().d())\nlet d = c\nnoise().c().write(o0)\nrender(o0)",
        "d",
    );
}

fn saved_mixer_arguments(
    body: &str,
) -> Vec<(String, std::collections::BTreeMap<String, ParamValue>)> {
    let plan = compile(body).expect("must compile");
    assert!(
        plan.diagnostics.is_empty(),
        "unexpected diagnostics {:?}",
        plan.diagnostics
    );
    plan.chains
        .iter()
        .flat_map(|chain| &chain.steps)
        .filter_map(|step| match step {
            RenderStep::Effect {
                effect_id,
                inline_chains,
                ..
            } if effect_id == "mixer/blendMode" => inline_chains.first().map(|inline| {
                let RenderStep::Effect {
                    effect_id, params, ..
                } = &inline.chain.steps[0]
                else {
                    panic!("expected the producer effect inside blendTex");
                };
                (effect_id.clone(), params.clone())
            }),
            _ => None,
        })
        .collect()
}

#[test]
fn a_non_recursive_saved_texture_argument_is_still_accepted() {
    let producers = saved_mixer_arguments(
        "let c = blur()\nlet d = blendMode(blendTex: noise().c())\nnoise().d().write(o0)\nrender(o0)",
    );
    let (effect, params) = producers.first().expect("saved blendTex chain");
    assert_eq!(effect, "synth/noise");
    assert_eq!(params["octaves"], ParamValue::Int(2), "{params:?}");
}

#[test]
fn an_earlier_captured_binding_survives_a_later_rebind() {
    let producers = saved_mixer_arguments(
        "let c = noise(octaves: 3)\nlet a = blendMode(blendTex: c())\nlet c = noise(octaves: 5)\nsolid().a().write(o0)\nrender(o0)",
    );
    let (effect, params) = producers.first().expect("saved blendTex chain");
    assert_eq!(effect, "synth/noise");
    assert_eq!(params["seed"], ParamValue::Int(83), "{params:?}");
    assert_eq!(
        params["octaves"],
        ParamValue::Int(3),
        "octaves at save time"
    );
}

#[test]
fn two_saved_textures_reusing_one_sibling_both_expand() {
    let producers = saved_mixer_arguments(
        "let c = blur()\nlet d = blendMode(blendTex: noise().c())\nlet e = blendMode(blendTex: noise().c())\nnoise().d().e().write(o0)\nrender(o0)",
    );
    assert_eq!(producers.len(), 2, "both saved mixers keep their chain");
    for (effect, params) in &producers {
        assert_eq!(effect, "synth/noise");
        assert_eq!(params["octaves"], ParamValue::Int(2), "{params:?}");
    }
}
