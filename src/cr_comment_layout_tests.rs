//! Uniform layout ordering in the 2.x IR and canonical binding table.
//!
//! The 2.x layout binds uniforms in the order the typed IR declares them, and
//! that order comes from the program source, never from map iteration. These
//! tests compare the loaded IR against an independent parse of the same
//! artifact, so any reordering or dedup inserted by the loader shows up as a
//! mismatch, and they pin the canonical binding table to a stable sequence.

use std::collections::BTreeMap;
use std::collections::BTreeSet;

use serde::Deserialize;

use crate::catalog::shader_bundle;
use crate::generated::SHADERS_JSON;
use crate::pass_runner::canonical_uniforms;
use crate::value::Value;

#[derive(Deserialize)]
struct RawBundle {
    programs: BTreeMap<String, RawProgram>,
}

#[derive(Deserialize)]
struct RawProgram {
    ir: RawIr,
}

#[derive(Deserialize)]
struct RawIr {
    uniforms: Vec<RawVariable>,
}

#[derive(Deserialize)]
struct RawVariable {
    name: String,
}

fn raw_uniform_order() -> BTreeMap<String, Vec<String>> {
    let raw: RawBundle = serde_json::from_str(SHADERS_JSON).expect("the bundle artifact parses");
    raw.programs
        .into_iter()
        .map(|(key, program)| {
            (
                key,
                program
                    .ir
                    .uniforms
                    .into_iter()
                    .map(|uniform| uniform.name)
                    .collect(),
            )
        })
        .collect()
}

#[test]
fn cr_comment_uniform_declarations_keep_artifact_order() {
    let bundle = shader_bundle().expect("the embedded bundle loads");
    let raw = raw_uniform_order();
    assert_eq!(bundle.programs.len(), raw.len());
    for (key, program) in &bundle.programs {
        let names = program
            .ir
            .uniforms
            .iter()
            .map(|uniform| uniform.name.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            names, raw[key],
            "{key}: the loader reordered the uniform declarations"
        );
        assert_eq!(
            names.len(),
            names.iter().collect::<BTreeSet<_>>().len(),
            "{key}: a uniform is declared twice"
        );
    }
}

#[test]
fn cr_comment_uniform_bindings_are_stable_and_ordered() {
    // The canonical table is the layout the code generator consumes: the same
    // inputs must always emit the same ordered key sequence, and that sequence
    // is ascending so no map iteration can leak into the binding order.
    let effect = BTreeMap::from([
        ("zeta".to_string(), Value::Float(1.0)),
        ("alpha".to_string(), Value::Int(2)),
        ("mid".to_string(), Value::Int(3)),
    ]);
    let first = canonical_uniforms(64, 32, 0.5, 7, 3, 0.25, &effect);
    let second = canonical_uniforms(64, 32, 0.5, 7, 3, 0.25, &effect);
    let keys = first.keys().cloned().collect::<Vec<_>>();
    assert_eq!(
        keys,
        second.keys().cloned().collect::<Vec<_>>(),
        "the binding order changed between identical calls"
    );
    assert_eq!(
        keys,
        keys.iter()
            .cloned()
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>(),
        "the binding order is not the sorted canonical layout"
    );
    assert_eq!(
        first.values().collect::<Vec<_>>(),
        second.values().collect::<Vec<_>>()
    );
    assert_eq!(first["zeta"], Value::Float(1.0));
    assert_eq!(first["seed"], Value::Int(7));
    assert_eq!(
        first["resolution"],
        Value::Vec(vec![64.0, 32.0]),
        "resolution follows the requested surface"
    );
}
