use noisemaker_cpu::{ParamValue, RenderStep, compile_dsl};

// The DSL compiler reports a non-finite component of a vector argument as
// S002 and restores the parameter's declared finite default instead of
// failing the program (upstream lang/validator.js: `!Number.isFinite(raw)`
// -> `value = def.default`, reported per component).
fn plan(body: &str) -> noisemaker_cpu::RenderPlan {
    let source = format!("search synth, filter\n{body}\nrender(o0)");
    compile_dsl(&source, "nonfinite.dsl").expect("a non-finite vector component is a diagnostic")
}

fn cel_shading(params_source: &str) -> noisemaker_cpu::RenderPlan {
    plan(&format!("{params_source}.write(o0)"))
}

fn light_direction(plan: &noisemaker_cpu::RenderPlan) -> ParamValue {
    plan.chains
        .iter()
        .flat_map(|chain| chain.steps.iter())
        .find_map(|step| match step {
            RenderStep::Effect {
                effect_id, params, ..
            } if effect_id == "filter/celShading" => Some(params["lightDirection"].clone()),
            _ => None,
        })
        .expect("expected a filter/celShading step")
}

const DEFAULT: [f32; 3] = [0.5, 0.5, 1.0];

fn assert_default(plan: &noisemaker_cpu::RenderPlan) {
    assert_eq!(light_direction(plan), ParamValue::Vector(DEFAULT.to_vec()));
}

fn assert_one_s002(plan: &noisemaker_cpu::RenderPlan, name: &str, got: &str) {
    assert_eq!(plan.diagnostics.len(), 1, "{:?}", plan.diagnostics);
    let diagnostic = &plan.diagnostics[0];
    assert_eq!(diagnostic.code, "S002");
    assert_eq!(diagnostic.severity, "warning");
    assert_eq!(
        diagnostic.message,
        format!(
            "Argument out of range for '{name}' in celShading() (got {got}, requires a finite number)"
        )
    );
}

// The rendered program survives the diagnostic: the whole pipeline compiles
// and the offending parameter keeps its catalog default.
#[test]
fn vec3_constructor_with_a_nonfinite_first_component_restores_the_default() {
    let plan = cel_shading("noise().celShading(lightDirection: vec3(1 / 0, 0, 0))");
    assert_one_s002(&plan, "lightDirection", "Infinity");
    assert_eq!(plan.diagnostics[0].loc.line, 2);
    assert_default(&plan);
}

#[test]
fn array_literal_with_a_nonfinite_first_component_restores_the_default() {
    let plan = cel_shading("noise().celShading(lightDirection: [1 / 0, 0, 0])");
    assert_one_s002(&plan, "lightDirection", "Infinity");
    assert_default(&plan);
}

// A `let` binding of the same array reaches the parameter as a resolved
// component list, not as a missing value, so the same S002 and default apply.
#[test]
fn let_bound_array_with_a_nonfinite_first_component_restores_the_default() {
    let plan = plan("let d = [1 / 0, 0, 0]\nnoise().celShading(lightDirection: d).write(o0)");
    assert_one_s002(&plan, "lightDirection", "Infinity");
    assert_eq!(plan.diagnostics[0].loc.line, 3);
    assert_default(&plan);
}

// The default must not be confused with a dropped value: a finite array
// carried through a `let` keeps every supplied component.
#[test]
fn let_bound_finite_array_preserves_the_supplied_components() {
    let plan = plan("let d = [0.1, 0.2, 0.3]\nnoise().celShading(lightDirection: d).write(o0)");
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
    assert_eq!(
        light_direction(&plan),
        ParamValue::Vector(vec![0.1, 0.2, 0.3])
    );
}

// A non-finite component after the first position is reported the same way,
// which is the case a first-position-only check would miss.
#[test]
fn nonfinite_component_after_the_first_position_restores_the_default() {
    for (source, got) in [
        ("vec3(0.1, 1 / 0, 0.3)", "Infinity"),
        ("vec3(0.1, 0.2, -1 / 0)", "-Infinity"),
        ("vec3(0.1, 0 / 0, 0.3)", "NaN"),
        ("[0.1, 1 / 0, 0.3]", "Infinity"),
    ] {
        let plan = cel_shading(&format!("noise().celShading(lightDirection: {source})"));
        assert_one_s002(&plan, "lightDirection", got);
        assert_default(&plan);
    }
}

// Valid supplied values are untouched and produce no diagnostic.
#[test]
fn finite_vec3_constructor_preserves_the_supplied_values() {
    let plan = cel_shading("noise().celShading(lightDirection: vec3(0.1, 0.2, 0.3))");
    assert!(plan.diagnostics.is_empty(), "{:?}", plan.diagnostics);
    assert_eq!(
        light_direction(&plan),
        ParamValue::Vector(vec![0.1, 0.2, 0.3])
    );
}
