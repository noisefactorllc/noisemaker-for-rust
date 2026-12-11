use std::collections::BTreeMap;

use noisemaker_cpu::catalog::{Expression, Statement, effect_catalog, shader_bundle};

#[test]
fn embedded_catalog_is_the_exact_cpu_inventory() {
    let catalog = effect_catalog().unwrap();
    assert_eq!(catalog.effects.len(), 203);
    assert_eq!(
        catalog.namespace_counts(),
        BTreeMap::from([
            ("classicNoisedeck", 8),
            ("filter", 116),
            ("filter3d", 2),
            ("mixer", 17),
            ("points", 11),
            ("render", 12),
            ("synth", 29),
            ("synth3d", 8),
        ])
    );
    // The formerly excluded reactive (MIDI/audio) and mesh (OBJ) effects are
    // imported into the catalog with host-fed external-input fixtures.
    for id in [
        "synth/roll",
        "synth/scope",
        "synth/spectrum",
        "render/meshLoader",
        "render/meshRender",
    ] {
        assert!(catalog.effects.contains_key(id));
    }
    assert!(catalog.excluded_effects.is_empty());
}

#[test]
fn catalog_mirrors_parameter_aliases_and_declaration_order() {
    let catalog = effect_catalog().unwrap();
    let noise = &catalog.effects["synth/noise"];
    assert_eq!(
        &noise.param_names[..5],
        &["type", "octaves", "scaleX", "scaleY", "seed"]
    );
    let contract: serde_json::Value =
        serde_json::from_str(include_str!("../scripts/upstream-param-contract.json")).unwrap();
    let expected = contract["effects"].as_object().unwrap();
    assert_eq!(expected.len(), catalog.effects.len());
    for (id, effect) in &catalog.effects {
        assert_eq!(
            expected[id]["paramNames"],
            serde_json::json!(effect.param_names),
            "{id}"
        );
        assert_eq!(
            expected[id]["paramAliases"],
            serde_json::json!(effect.param_aliases),
            "{id}"
        );
    }
    for id in ["points/dla", "points/flow", "points/physarum"] {
        assert_eq!(
            catalog.effects[id].param_aliases.as_ref(),
            Some(&BTreeMap::from([("fieldTex".into(), "heightTex".into())])),
            "{id} must carry the upstream heightTex alias"
        );
    }
}

#[test]
fn embedded_program_inventory_is_complete_and_structural() {
    let catalog = effect_catalog().unwrap();
    let shaders = shader_bundle().unwrap();
    let pass_keys = catalog
        .effects
        .values()
        .flat_map(|effect| effect.passes.iter())
        .filter_map(|pass| pass.key.as_deref())
        .collect::<std::collections::BTreeSet<_>>();
    assert_eq!(shaders.programs.len(), 295);
    assert_eq!(
        pass_keys,
        shaders.programs.keys().map(String::as_str).collect()
    );
    for program in shaders.programs.values() {
        assert!(!program.ir.functions.is_empty());
        assert!(
            program
                .ir
                .functions
                .iter()
                .any(|function| function.name == "main")
        );
    }
}

#[test]
fn typed_ir_deserializes_overloads_qualifiers_storage_and_lvalues() {
    let shaders = shader_bundle().unwrap();
    let mut saw_overload_target = false;
    let mut saw_out_qualifier = false;
    let mut saw_lvalue = false;
    for program in shaders.programs.values() {
        for function in &program.ir.functions {
            saw_out_qualifier |= function.parameters.iter().any(|parameter| {
                matches!(
                    parameter.qualifier,
                    noisemaker_cpu::catalog::ParameterQualifier::Out
                        | noisemaker_cpu::catalog::ParameterQualifier::InOut
                )
            });
            walk_statements(&function.body, &mut |expression| match expression {
                Expression::Call { target, .. } if !target.starts_with("builtin:") => {
                    saw_overload_target |= target.contains("__");
                }
                Expression::Assignment { lvalue, .. } => {
                    saw_lvalue |= matches!(
                        lvalue.as_ref(),
                        Expression::Identifier { .. }
                            | Expression::Member { .. }
                            | Expression::Index { .. }
                    );
                }
                _ => {}
            });
        }
    }
    assert!(saw_overload_target);
    assert!(saw_out_qualifier);
    assert!(saw_lvalue);
}

fn walk_statements(statements: &[Statement], visitor: &mut impl FnMut(&Expression)) {
    for statement in statements {
        statement.visit_expressions(visitor);
    }
}
