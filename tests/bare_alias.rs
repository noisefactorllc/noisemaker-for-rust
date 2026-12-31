//! A bare effect name saved into a let stays a distinct occurrence: `let d = a`
//! is not the same as `let d = a()` and not the same as `let d = noise()`.
//!
//! `let a = noise`, seed 7: `let d = a()` draws 50, `let d = noise()` draws 50,
//! `let d = a` draws 8 (its own occurrence), and `let d = a` followed by
//! `let d = noise()` draws 50. Separately, `let a = noise()` then
//! `let d = noise` then `let d = noise()` draws 71.

use noisemaker_cpu::{ParamValue, RenderStep, compile_dsl};

fn seed_of(label: &str, source: &str) -> (String, i32) {
    let plan = compile_dsl(source, label).unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "{label}: unexpected diagnostics {:?}",
        plan.diagnostics
    );
    let steps = &plan.chains.last().expect("statement chain").steps;
    assert_eq!(steps.len(), 2, "{label}: expected effect and write steps");
    let RenderStep::Effect {
        effect_id, params, ..
    } = &steps[0]
    else {
        panic!("{label}: expected effect step");
    };
    assert!(effect_id.ends_with("noise"), "{label}: {effect_id}");
    let seed = match params.get("seed") {
        Some(ParamValue::Int(seed)) => *seed,
        other => panic!("{label}: expected int seed, got {other:?}"),
    };
    (effect_id.clone(), seed)
}

const HEAD: &str = "search synth\nseed 7\nlet a = noise\n";

#[test]
fn saved_bare_call_draws_like_the_call() {
    let source = format!("{HEAD}let d = a()\nd().write(o0)\nrender(o0)\n");
    let (effect_id, seed) = seed_of("bare call", &source);
    assert_eq!(effect_id, "synth/noise", "bare call effect id");
    assert_eq!(seed, 50, "bare call seed");
}

#[test]
fn saved_partial_draws_the_same_seed() {
    let source = format!("{HEAD}let d = noise()\nd().write(o0)\nrender(o0)\n");
    let (effect_id, seed) = seed_of("partial", &source);
    assert_eq!(effect_id, "synth/noise", "partial effect id");
    assert_eq!(seed, 50, "partial seed");
}

#[test]
fn saved_bare_name_without_parentheses_draws_the_effect() {
    let source = format!("{HEAD}let d = a\nd().write(o0)\nrender(o0)\n");
    let (effect_id, seed) = seed_of("bare name", &source);
    assert_eq!(effect_id, "synth/noise", "bare name effect id");
    assert_eq!(seed, 8, "bare name seed");
}

#[test]
fn bare_name_then_partial_shadow_draws_the_partial_seed() {
    let source = format!("{HEAD}let d = a\nlet d = noise()\nd().write(o0)\nrender(o0)\n");
    let (effect_id, seed) = seed_of("bare then partial", &source);
    assert_eq!(effect_id, "synth/noise", "bare then partial effect id");
    assert_eq!(seed, 50, "bare then partial seed");
}

#[test]
fn bare_name_is_not_a_declared_partial() {
    let source = format!("{HEAD}let d = a\nd().write(o0)\nd().write(o1)\nrender(o0)\n");
    let plan = compile_dsl(&source, "bare name reuse")
        .unwrap_or_else(|error| panic!("bare name reuse: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "bare name reuse: got {:?}",
        plan.diagnostics
    );
}

#[test]
fn bare_name_then_partial_copy_draws_the_next_seed() {
    let source = "search synth\nseed 7\nlet a = noise()\nlet d = noise\nlet d = noise()\nd().write(o0)\nrender(o0)\n";
    let (effect_id, seed) = seed_of("bare then partial copy", source);
    assert_eq!(effect_id, "synth/noise", "bare then partial copy effect id");
    assert_eq!(seed, 71, "bare then partial copy seed");
}

// The seed of every chain that begins with an effect, in statement order.
fn drawn_seeds(label: &str, source: &str) -> Vec<i32> {
    let plan = compile_dsl(source, label).unwrap_or_else(|error| panic!("{label}: {error}"));
    assert!(
        plan.diagnostics.is_empty(),
        "{label}: unexpected diagnostics {:?}",
        plan.diagnostics
    );
    plan.chains
        .iter()
        .filter_map(|chain| match chain.steps.first() {
            Some(RenderStep::Effect { params, .. }) => match params.get("seed") {
                Some(ParamValue::Int(seed)) => Some(*seed),
                other => panic!("{label}: expected int seed, got {other:?}"),
            },
            _ => None,
        })
        .collect()
}

// A bare alias holds the occurrence of the effect it names, and every use of
// it outside a stored let draws that element again: `let a = noise` then
// `let d = a` draws 8, and `d()` twice draws 8 and then 22, exactly as `a()`
// twice would.
#[test]
fn saved_bare_alias_scopes_its_occurrence_to_the_uses_after_it() {
    let source = format!("{HEAD}let d = a\nd().write(o0)\nd().write(o1)\nrender(o0)\n");
    assert_eq!(
        drawn_seeds("alias twice", &source),
        [8, 22],
        "the alias and its source draw one occurrence per use"
    );
}

// The alias sees only lets declared at or before its own statement, so a use
// that runs before the lets are declared resolves nothing.
#[test]
fn bare_alias_is_unknown_before_its_statement_is_declared() {
    let source = "search synth\nseed 7\nb().write(o0)\nlet a = noise\nlet b = a\nrender(o0)\n";
    let error =
        compile_dsl(source, "alias before declaration").expect_err("use before declaration");
    assert!(
        error.message.contains("Unknown effect \"b\""),
        "expected an unknown-effect error, got {}",
        error.message
    );
}

// A part body compiles against its own scope: the same names in the body and
// at the top level hold separate occurrences, and neither use of the part
// shifts the top level's seeds.
#[test]
fn bare_alias_scope_does_not_cross_a_part_body() {
    let body = "let a = noise\nlet d = a\na().write(o0)\nd().write(o1)\n";
    let top = format!("{body}render(o0)\n");
    let top_only = drawn_seeds("top only", &format!("{HEAD}{top}"));
    let once = format!("{HEAD}part p {{\n{body}}}\nuse(p, _id: \"u1\")\n{top}");
    let twice =
        format!("{HEAD}part p {{\n{body}}}\nuse(p, _id: \"u1\")\nuse(p, _id: \"u2\")\n{top}");

    assert_eq!(top_only, [8, 22], "top-level baseline");
    assert_eq!(
        drawn_seeds("one use", &once),
        [21, 3, 8, 22],
        "the body draws its own occurrences; the top level is unchanged"
    );
    assert_eq!(
        drawn_seeds("two uses", &twice),
        [21, 3, 86, 9, 8, 22],
        "each use is a fresh expansion and the top level still draws 8 and 22"
    );
}

// A chain that spells the callee as a bare alias leaves the alias's reserved
// occurrence unused, so `n().pointsEmit(_id: "bare")` draws the emitter's
// first seed (41) rather than the alias's (8).
#[test]
fn bare_alias_chain_does_not_consume_the_callee_occurrence() {
    let source = "search synth, points, render\nseed 7\n\
                  let n = noise\nn().pointsEmit(_id: \"bare\").pointsRender().write(o0)\nrender(o0)\n";
    let plan = compile_dsl(source, "alias chain").expect("DSL compiles");
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
    let steps = &plan.chains[0].steps;
    let seeds: Vec<_> = steps
        .iter()
        .filter_map(|step| match step {
            RenderStep::Effect {
                effect_id,
                params,
                element_id,
                ..
            } => Some((
                effect_id.clone(),
                match params.get("seed") {
                    Some(ParamValue::Int(seed)) => Some(*seed),
                    _ => None,
                },
                element_id.clone(),
            )),
            _ => None,
        })
        .collect();
    assert_eq!(
        seeds,
        [
            ("synth/noise".to_owned(), Some(8), None),
            (
                "render/pointsEmit".to_owned(),
                Some(41),
                Some("bare".to_owned())
            ),
            ("render/pointsRender".to_owned(), None, None),
        ],
        "callee alias keeps the bare occurrence; the labelled emitter draws first"
    );
    assert_eq!(
        plan.element_keys.keys().collect::<Vec<_>>(),
        ["bare"],
        "only the emitter owns a key"
    );
}

// Rebinding the name after the alias is declared does not give the copy a new
// occurrence: `d` still draws the element the last `let a = noise` declared.
#[test]
fn bare_alias_keeps_one_occurrence_after_rebinding_its_callee() {
    let source = format!(
        "{HEAD}let d = a\nlet a = noise\nlet a = noise\nd().write(o0)\na().write(o1)\nrender(o0)\n"
    );
    assert_eq!(
        drawn_seeds("alias rebind", &source),
        [8, 22],
        "the copy follows the name without taking a third occurrence"
    );
}

#[test]
fn bare_alias_cycles_are_rejected() {
    let shadow = format!("{HEAD}let noise = a\nnoise().write(o0)\nrender(o0)\n");
    let error = compile_dsl(&shadow, "alias cycle").expect_err("cycle through an alias");
    assert!(
        error
            .message
            .contains("Automation cycle detected: noise -> a -> noise"),
        "got {}",
        error.message
    );

    let hop = format!("{HEAD}let b = a\nlet noise = b\nnoise().write(o0)\nrender(o0)\n");
    let error = compile_dsl(&hop, "alias cycle hop").expect_err("cycle through two aliases");
    assert!(
        error
            .message
            .contains("Automation cycle detected: noise -> b -> noise"),
        "got {}",
        error.message
    );
}
