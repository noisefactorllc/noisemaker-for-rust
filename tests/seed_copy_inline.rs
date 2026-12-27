//! A chain argument resolves inside the call that consumes it, but a copy
//! (`let b = a`) keeps the draw of the original declaration: using the copy
//! again does not re-draw the inline argument's seeds.

use noisemaker_cpu::{ParamValue, RenderStep, compile_dsl};

fn collect(steps: &[RenderStep], depth: usize, out: &mut Vec<(usize, String, i32, usize)>) {
    for step in steps {
        if let RenderStep::Effect {
            effect_id,
            params,
            inherited_seeds,
            inline_chains,
            ..
        } = step
        {
            // Only synths declare a `seed` parameter; others carry the sentinel.
            let seed = match params.get("seed") {
                Some(ParamValue::Int(seed)) => *seed,
                _ => -1,
            };
            out.push((depth, effect_id.clone(), seed, inherited_seeds.len()));
            for inline in inline_chains {
                collect(&inline.chain.steps, depth + 1, out);
            }
        }
    }
}

fn compile(chain: &str) -> Vec<(usize, String, i32, usize)> {
    let source = format!(
        "search synth, mixer\n\
         seed 7\n\
         let a = blendMode(blendTex: noise())\n\
         let b = a\n\
         {chain}.write(o0)\n\
         render(o0)\n"
    );
    let plan = compile_dsl(&source, "<test>").expect("seed copy DSL must compile");
    let mut out = Vec::new();
    for chain in &plan.chains {
        collect(&chain.steps, 0, &mut out);
    }
    out
}

#[test]
fn copied_inline_argument_keeps_its_declaration_seed() {
    for (label, chain) in [
        ("one use", "noise().b().noise()"),
        ("repeated", "noise().b().b().noise()"),
    ] {
        let steps = compile(chain);
        let outer = steps
            .iter()
            .filter(|(depth, effect, ..)| *depth == 0 && effect.starts_with("synth/noise"))
            .map(|(_, _, seed, _)| *seed)
            .collect::<Vec<_>>();
        assert_eq!(outer, vec![22, 61], "{label}: outer noise seeds");
        assert_eq!(steps[0].3, 1, "{label}: first noise inherits one seed");
        let inline = steps
            .iter()
            .filter(|(depth, effect, ..)| *depth > 0 && effect.starts_with("synth/noise"))
            .map(|(_, _, seed, _)| *seed)
            .collect::<Vec<_>>();
        assert!(!inline.is_empty(), "{label}: no inline noise compiled");
        assert_eq!(
            inline.len(),
            if label == "repeated" { 2 } else { 1 },
            "{label}: inline copy count"
        );
        assert!(
            inline.iter().all(|seed| *seed == 61),
            "{label}: the copied inline argument re-drew its seed: {inline:?}"
        );
    }
}
