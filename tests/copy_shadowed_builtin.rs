//! A keyed partial (`let c = solid()`) normally keeps the seed it was declared
//! with when it is copied. If a later `let` shadows the callee name with a
//! different effect (`let solid = noise()`), the copy must instead draw what
//! the name means at copy time: `held::copy` re-declares the held call under
//! the copying let, so the new binding index keys the shadowing declaration's
//! seed and the copy never re-draws the original effect.

use noisemaker_cpu::{ParamValue, RenderPlan, RenderStep, compile_dsl};

fn compile(label: &str, body: &str) -> RenderPlan {
    let source = format!("search synth, mixer\nseed 7\n{body}");
    let plan = compile_dsl(&source, label).unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "{label}: unexpected diagnostics {:?}",
        plan.diagnostics
    );
    plan
}

fn effects(steps: &[RenderStep], out: &mut Vec<(String, ParamValue, Option<ParamValue>)>) {
    for step in steps {
        if let RenderStep::Effect {
            effect_id,
            params,
            inline_chains,
            ..
        } = step
        {
            let seed = params.get("seed").cloned().unwrap_or(ParamValue::Int(-1));
            out.push((effect_id.clone(), seed, params.get("scaleX").cloned()));
            for inline in inline_chains {
                effects(&inline.chain.steps, out);
            }
        }
    }
}

fn drawn(label: &str, body: &str) -> Vec<(String, ParamValue, Option<ParamValue>)> {
    let plan = compile(label, body);
    let mut out = Vec::new();
    for chain in &plan.chains {
        effects(&chain.steps, &mut out);
    }
    out.retain(|(effect, ..)| effect.contains("noise"));
    out
}

fn solid_draws(label: &str, body: &str) -> usize {
    let plan = compile(label, body);
    let mut out = Vec::new();
    for chain in &plan.chains {
        effects(&chain.steps, &mut out);
    }
    out.iter()
        .filter(|(effect, ..)| effect.contains("solid"))
        .count()
}

#[test]
fn copy_of_shadowed_effect_draws_the_shadowing_noise() {
    // `c` holds `solid()`; `solid` is then rebound to `noise()`, so the copy
    // `d` draws noise, keyed by d's own binding index and the shadow's
    // occurrence. Only `seed` inherits, so `scaleX` keeps its default 75.
    let body = "let c = solid()\nlet solid = noise()\nlet d = c\nd().write(o0)\nrender(o0)\n";
    assert_eq!(
        drawn("shadow.noise", body),
        vec![(
            "synth/noise".to_owned(),
            ParamValue::Int(50),
            Some(ParamValue::Float(75.0))
        )],
        "shadow.noise"
    );
    assert_eq!(solid_draws("shadow.noise", body), 0, "shadow.noise");
}

#[test]
fn copy_of_shadowed_effect_keeps_explicit_shadow_arguments() {
    // The shadow's own arguments survive the copy: `scaleX: 40` is explicit,
    // so it is not inherited, and the seed draw is unchanged.
    let body =
        "let c = solid()\nlet solid = noise(scaleX: 40)\nlet d = c\nd().write(o0)\nrender(o0)\n";
    assert_eq!(
        drawn("shadow.args", body),
        vec![(
            "synth/noise".to_owned(),
            ParamValue::Int(50),
            Some(ParamValue::Float(40.0))
        )],
        "shadow.args"
    );
    assert_eq!(solid_draws("shadow.args", body), 0, "shadow.args");
}

#[test]
fn copy_without_a_shadow_keeps_the_declared_effect() {
    // Control: with no rebind the copy still draws the declared effect.
    let body = "let c = solid()\nlet d = c\nd().write(o0)\nrender(o0)\n";
    assert_eq!(solid_draws("unshadowed", body), 1, "unshadowed");
    assert!(drawn("unshadowed", body).is_empty(), "unshadowed");
}
