use noisemaker_cpu::{ParamValue, RenderStep, compile_dsl};

// Nested reuse of a saved effect: `let m = blendMode(...)` then `m()` whose
// own argument reads `m` again. The inner read resolves the declaration and
// closes before the outer expansion, so it is reuse, not recursion.
//
// Reference behaviour (native Noisemaker 2.x, seed 7), asserted literally here:
//   * the declaration's un-restated `blendTex: noise()` compiles under one key,
//     `let:m/mixer.blendMode@blendMode_1/tex/e:synth.noise/seed/inherit`, so
//     both uses of `m` draw the same nested seed: the three noise steps draw
//     22 (program seed), 15 (inner argument) and 15 (saved declaration);
//   * the genuine self-cycle through `blur` is refused at the `blur(` that
//     opens the argument, 3:29, which is where the cycle is detected.
const HEADER: &str = "search synth, mixer, filter\nseed 7\n";

fn chain_seeds(steps: &[RenderStep], out: &mut Vec<String>) {
    for step in steps {
        if let RenderStep::Effect {
            effect_id,
            params,
            inline_chains,
            ..
        } = step
        {
            if effect_id == "synth/noise" {
                out.push(match params.get("seed") {
                    Some(ParamValue::Int(value)) => value.to_string(),
                    other => format!("{other:?}"),
                });
            }
            for inline in inline_chains {
                chain_seeds(&inline.chain.steps, out);
            }
        }
    }
}

fn seeds(plan: &noisemaker_cpu::RenderPlan) -> Vec<String> {
    let mut out = Vec::new();
    for chain in &plan.chains {
        chain_seeds(&chain.steps, &mut out);
    }
    out
}

fn compile(body: &str) -> Result<noisemaker_cpu::RenderPlan, noisemaker_cpu::DslError> {
    compile_dsl(&format!("{HEADER}{body}\n"), "nested.dsl")
}

// Control: a saved mixer with no self-reference is untouched by the cycle
// guard. Reuse keeps the caller's seed and the stored argument keeps its
// declaration seed.
#[test]
fn a_plain_saved_mixer_still_gets_the_caller_seed() {
    let plan = compile(
        "let c = blur()\nlet d = blendMode(blendTex: noise().c())\nnoise().d().write(o0)\nrender(o0)",
    )
    .expect("plain reuse must compile");
    assert!(
        plan.diagnostics.is_empty(),
        "unexpected diagnostics {:?}",
        plan.diagnostics
    );
    assert_eq!(seeds(&plan), ["22", "1"].map(str::to_owned));
}

// The legal program: `m` is reused, the second use nested in the argument that
// overrides `m`'s own blendTex. Each use stands in for its own mixer, so both
// mixers carry a `blendTex` that resolves to their own linked noise producer:
// 22 program seed, then 15 for the inner argument and 15 for the saved
// declaration, which share the declaration's single key.
#[test]
fn a_saved_mixer_reused_inside_its_own_argument_expands_twice() {
    let plan = compile(
        "let m = blendMode(blendTex: noise())\nnoise().m(blendTex: noise().m()).write(o0)\nrender(o0)",
    )
    .expect("reuse of a saved mixer is not recursion");
    assert!(
        plan.diagnostics.is_empty(),
        "unexpected diagnostics {:?}",
        plan.diagnostics
    );
    assert_eq!(
        seeds(&plan),
        ["22", "15", "15"].map(str::to_owned),
        "22 is the program seed; both uses of `m` draw the saved declaration's \
         un-restated `blendTex: noise()` under the same inherited key, so they \
         are equal and the same second draw, not 5 then 15"
    );

    // The single render chain is `noise()` feeding a saved `m`, then the write.
    assert_eq!(plan.chains.len(), 1, "one render chain");
    let [
        RenderStep::Effect {
            effect_id,
            surface_params,
            inline_chains,
            ..
        },
        RenderStep::Effect {
            effect_id: mixer_id,
            surface_params: mixer_surface_params,
            inline_chains: mixer_chains,
            ..
        },
        RenderStep::Write { surface, .. },
    ] = &plan.chains[0].steps[..]
    else {
        panic!("expected noise, the reused mixer, then a write");
    };
    assert_eq!(effect_id, "synth/noise");
    assert_eq!(mixer_id, "mixer/blendMode");
    assert_eq!(surface, "o0");
    assert!(
        surface_params.is_empty() && inline_chains.is_empty(),
        "the program noise takes no surfaces: {surface_params:?}"
    );

    // The reused `m` expands to the outer mixer. Its restated `blendTex` must be
    // produced by the inline chain the step carries: the argument's `noise()`
    // followed by the second, nested expansion of `m`.
    assert_eq!(mixer_chains.len(), 1, "one restated blendTex");
    let outer_chain = &mixer_chains[0];
    assert_eq!(
        mixer_surface_params.get("blendTex"),
        Some(&noisemaker_cpu::SurfaceBinding::Surface(
            outer_chain.surface.clone()
        )),
        "the outer blendTex must be produced by the chain it carries"
    );

    // The inner argument's chain is `noise()` then the saved `m` again; that
    // second expansion's blendTex is the saved declaration's own producer.
    let (saved_surface_params, saved_chains) = outer_chain
        .chain
        .steps
        .iter()
        .find_map(|step| match step {
            RenderStep::Effect {
                effect_id,
                surface_params,
                inline_chains,
                ..
            } if effect_id == "mixer/blendMode" => Some((surface_params, inline_chains)),
            _ => None,
        })
        .expect("the inner argument reuses `m`");
    assert_eq!(saved_chains.len(), 1, "the saved declaration's blendTex");
    let saved_chain = &saved_chains[0];
    assert_eq!(
        saved_surface_params.get("blendTex"),
        Some(&noisemaker_cpu::SurfaceBinding::Surface(
            saved_chain.surface.clone()
        )),
        "the saved blendTex must be produced by the chain it carries"
    );

    // Each saved blendTex chain holds exactly the one noise drawing its seed, so
    // the two 15s above are the two producers, not one producer counted twice.
    let mut inner_draws = Vec::new();
    chain_seeds(&outer_chain.chain.steps, &mut inner_draws);
    assert_eq!(
        inner_draws,
        ["15", "15"].map(str::to_owned),
        "the inner argument and the saved declaration are two equal draws"
    );
    let mut saved_draws = Vec::new();
    chain_seeds(&saved_chain.chain.steps, &mut saved_draws);
    assert_eq!(saved_draws, ["15"].map(str::to_owned));
}

// Control: the genuine cycle, where `m`'s saved argument reaches `m` through
// `blur`, stays refused. It is reported at the `blur(` that opens the argument
// (3:29), where the reopened `m` is detected.
#[test]
fn a_stored_self_cycle_is_still_refused() {
    let error = compile(
        "let m = blendMode(blendTex: blur(tex: noise().m()))\nnoise().m().write(o0)\nrender(o0)",
    )
    .expect_err("a saved chain that holds itself must be refused");
    assert_eq!(error.message, "Circular effect binding 'm'");
    assert_eq!(
        (error.line, error.column),
        (3, 29),
        "the cycle is reported at the `blur(` that opens the reopened argument"
    );
}
