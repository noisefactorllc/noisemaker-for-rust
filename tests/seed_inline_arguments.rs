use noisemaker_cpu::{CpuRenderer, ParamValue, RenderOptions, RenderStep, compile_dsl};

const SOURCE: &str = "search synth, mixer\n\
seed 7\n\
let c = blendMode(blendTex: noise())\n\
noise().c().c().noise().write(o0)\n\
render(o0)\n";

fn seed_of(step: &RenderStep) -> Option<i32> {
    match step {
        RenderStep::Effect { params, .. } => match params.get("seed") {
            Some(ParamValue::Int(seed)) => Some(*seed),
            _ => None,
        },
        _ => None,
    }
}

fn collect_seeds(steps: &[RenderStep], depth: usize, out: &mut Vec<(usize, i32)>) {
    for step in steps {
        if let Some(seed) = seed_of(step) {
            out.push((depth, seed));
        }
        if let RenderStep::Effect { inline_chains, .. } = step {
            for inline in inline_chains {
                collect_seeds(&inline.chain.steps, depth + 1, out);
            }
        }
    }
}

#[test]
fn inline_texture_in_a_let_keeps_the_outer_noise_seeds() {
    let plan = compile_dsl(SOURCE, "<seed_inline_arguments>").unwrap();
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
    assert_eq!(plan.chains.len(), 1, "{:#?}", plan.chains);
    let steps = &plan.chains[0].steps;
    assert_eq!(steps.len(), 5, "{steps:#?}");

    let mut seeds = Vec::new();
    collect_seeds(steps, 0, &mut seeds);

    let outer: Vec<i32> = seeds
        .iter()
        .filter(|(depth, _)| *depth == 0)
        .map(|(_, seed)| *seed)
        .collect();
    assert_eq!(outer, vec![22, 61], "outer seeds: {seeds:?}");

    let options = RenderOptions {
        width: 8,
        height: 8,
        seed: 7,
        ..RenderOptions::default()
    };
    let mut renderer = CpuRenderer::new().unwrap();
    let first = renderer.render(SOURCE, &options).unwrap();
    let second = renderer.render(SOURCE, &options).unwrap();

    assert_eq!(first.surface.width(), 8);
    assert_eq!(first.surface.height(), 8);
    assert_eq!(first.surface.data().len(), 8 * 8 * 4);
    assert!(first.surface.data().iter().all(|value| value.is_finite()));
    assert_eq!(first.surface.data(), second.surface.data());
}
