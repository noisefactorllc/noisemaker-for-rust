use noisemaker_cpu::ParamValue;
use noisemaker_cpu::dsl::{RenderStep, compile_dsl};

// `seed 7` plus `let a = noise()` draws a seed once, for the partial `a`
// declares. `let b = a` aliases that partial, so `b()` reuses the declaration's
// seed (96). `let b = a()` calls `a` and builds a second partial, whose seed is
// drawn for that call site (22). `_id: "q"` on the call labels the element
// `q`, so the called partial draws under that label instead (88): the
// declaration seed stays distinct from the called partial seed.
fn seed_of(label: &str, source: &str) -> ParamValue {
    let plan = compile_dsl(source, label).unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "{label}: unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let RenderStep::Effect {
        effect_id, params, ..
    } = &plan.chains[0].steps[0]
    else {
        panic!("{label}: expected effect step")
    };
    assert!(effect_id.ends_with("noise"), "{label}: {effect_id}");
    assert!(
        matches!(plan.chains[0].steps[1], RenderStep::Write { .. }),
        "{label}: effect must feed write(o0)"
    );
    params["seed"].clone()
}

fn seeded(body: &str) -> String {
    format!("search synth\nseed 7\nlet a = noise()\n{body}b().write(o0)\nrender(o0)\n")
}

#[test]
fn alias_keeps_declaration_seed_while_called_partial_takes_call_seed() {
    let seen: [(&str, &str, i32); 3] = [
        ("alias", "let b = a\n", 96),
        ("called", "let b = a()\n", 22),
        ("call id", "let b = a(_id: \"q\")\n", 88),
    ];
    let mut seeds = Vec::new();
    for (label, body, seed) in seen {
        let value = seed_of(label, &seeded(body));
        assert_eq!(value, ParamValue::Int(seed), "{label}");
        seeds.push(value);
    }
    assert_ne!(seeds[0], seeds[1], "alias must not borrow the call seed");
    assert_ne!(
        seeds[1], seeds[2],
        "_id: must not reuse the plain call seed"
    );
    assert_ne!(
        seeds[0], seeds[2],
        "a call-site _id: must not inherit the declaration seed"
    );
}

// Calling the declaration itself keeps the seed it drew when declared; only
// `let b = a()` draws a seed for the new partial `b`.
#[test]
fn declaration_call_matches_aliased_call_seed() {
    let direct = seed_of(
        "direct",
        "search synth\nseed 7\nlet a = noise()\na().write(o0)\nrender(o0)\n",
    );
    let aliased = seed_of("aliased", &seeded("let b = a\n"));
    assert_eq!(direct, aliased);
    assert_eq!(direct, ParamValue::Int(96));
}
