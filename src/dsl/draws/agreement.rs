use crate::{AutomationValue, ParamValue, RenderStep, compile_dsl};
use serde_json::Value;
use std::collections::BTreeMap;
type Element<'a> = (&'a str, &'a BTreeMap<String, ParamValue>, &'a RenderStep);
fn walk<'a>(steps: &'a [RenderStep], out: &mut Vec<Element<'a>>) {
    for step in steps {
        if let RenderStep::Effect {
            effect_id,
            params,
            inline_chains,
            ..
        } = step
        {
            for inline in inline_chains {
                walk(&inline.chain.steps, out);
            }
            out.push((effect_id, params, step));
        }
    }
}
fn same(actual: &ParamValue, expected: &Value) -> bool {
    match actual {
        ParamValue::Int(x) => expected.as_f64() == Some(f64::from(*x)),
        ParamValue::Float(x) => expected.as_f64().map(|y| y as f32) == Some(*x),
        ParamValue::Bool(x) => expected.as_bool() == Some(*x),
        ParamValue::Vector(x) => expected.as_array().is_some_and(|v| {
            v.len() == x.len()
                && v.iter()
                    .zip(x)
                    .all(|(y, f)| y.as_f64().map(|n| n as f32) == Some(*f))
        }),
        ParamValue::Automation(AutomationValue::Oscillator {
            osc_type,
            min,
            max,
            speed,
            offset,
            seed,
        }) => {
            expected["oscType"].as_i64() == Some(i64::from(*osc_type))
                && [
                    ("min", min),
                    ("max", max),
                    ("speed", speed),
                    ("offset", offset),
                    ("seed", seed),
                ]
                .iter()
                .all(|(name, value)| {
                    expected[*name].as_f64().map(|n| n as f32)
                        == value.as_number().map(|n| n as f32)
                })
        }
        _ => false,
    }
}
type Draw = (String, u64, u64);
thread_local! {
    static TRACE: std::cell::RefCell<Option<Vec<Draw>>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn observe(seed: u32, key: &str, u: u32) {
    TRACE.with_borrow_mut(|trace| {
        if let Some(log) = trace {
            log.push((key.to_owned(), seed.into(), u.into()));
        }
    });
}

fn check(program: &Value) -> Result<(), String> {
    let name = program["name"].as_str().unwrap();
    let source = program["dsl"].as_str().unwrap();
    // These draw fixtures predate starter validation. Their plans still
    // have to agree, and the public compiler must reject them with S006.
    let missing_write = matches!(
        name,
        "part-unused-chain-let-shifts-names"
            | "part-chain-let-with-random-use"
            | "part-use-arg-unread-chain-let"
            | "part-chain-let-name-in-use-arg"
            | "part-chain-let-name-in-subchain"
            | "part-chain-let-name-in-array"
            | "GAP-051-compound-effect-let-as-texture"
            | "GAP-051-copy-let-with-use-as-texture"
    );
    if missing_write {
        match compile_dsl(source, name) {
            Err(error) if error.message.starts_with("S006:") => {}
            Err(error) => return Err(format!("expected S006, got {error}")),
            Ok(_) => return Err("expected a missing write error".into()),
        }
    }
    TRACE.set(Some(Vec::new()));
    let compiled = if missing_write {
        super::super::compile::compile_plan(source, name)
    } else {
        compile_dsl(source, name)
    };
    let mut draws = TRACE.take().unwrap();
    let plan = compiled.map_err(|e| e.message)?;
    let mut expected: Vec<Draw> = program["draws"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| {
            (
                d["key"].as_str().unwrap().to_string(),
                d["seed"].as_u64().unwrap(),
                d["u"].as_u64().unwrap(),
            )
        })
        .collect();
    expected.sort();
    draws.sort();
    if draws != expected {
        return Err(format!("draws {draws:?}, expected {expected:?}"));
    }
    // Branch expressions are keyed and validated at compile time. The CPU
    // renderer rejects these plans before running a branch.
    let control = source
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .any(|word| matches!(word, "if" | "return" | "break" | "continue"));
    if control != !plan.control_flow.is_empty() {
        return Err("control-flow classification differs".into());
    }
    if control {
        return Ok(());
    }
    let mut actual = Vec::new();
    for chain in &plan.chains {
        walk(&chain.steps, &mut actual);
    }
    let expected = program["elements"].as_array().unwrap();
    if actual.len() != expected.len() {
        return Err(format!(
            "step count {} expected {}",
            actual.len(),
            expected.len()
        ));
    }
    for ((id, params, step), e) in actual.iter().zip(expected) {
        if id.replace("/", ".") != e["op"] {
            return Err(format!("saw {id}, expected {}", e["op"]));
        }
        for (key, val) in e["values"].as_object().unwrap() {
            if val["kind"] == "temp" {
                if let RenderStep::Effect {
                    surface_params,
                    inline_chains,
                    ..
                } = step
                {
                    if let Some(crate::SurfaceBinding::Surface(s)) = surface_params.get(key) {
                        if inline_chains
                            .iter()
                            .any(|inline| &inline.surface == s && !inline.chain.steps.is_empty())
                        {
                            continue;
                        }
                    }
                }
                return Err(format!("unresolved {key} texture"));
            }
            if !params.get(key).is_some_and(|p| same(p, val)) {
                return Err(format!("{id}.{key} {:?} expected {val}", params.get(key)));
            }
        }
    }
    Ok(())
}

#[test]
fn seeded_agreement() {
    let data: Value = serde_json::from_str(include_str!(
        "../../../tests/fixtures/cpu-sync/seeded-agreement.json"
    ))
    .unwrap();
    assert_eq!(data["commit"], "74aae7c5dd3a641a74131651a82104897d57e2dc");
    let programs = data["programs"].as_array().unwrap();
    assert!(!programs.is_empty());
    let mut failures = Vec::new();
    for p in programs {
        if let Err(message) = check(p) {
            failures.push(format!("{} {message}", p["name"].as_str().unwrap()));
        }
    }
    assert!(
        failures.is_empty(),
        "{} of {} programs failed\n{}",
        failures.len(),
        programs.len(),
        failures.join("\n")
    );
}
