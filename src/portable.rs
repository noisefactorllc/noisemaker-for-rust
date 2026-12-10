use serde_json::{Map, Value};

pub const SUPPORTED_PORTABLE_FORMAT: &str = "noisemaker-portable-effect";
pub const SUPPORTED_PORTABLE_VERSIONS: [i64; 1] = [2];

fn finite_number(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}

fn validate_sampling_radius(
    spec: &Value,
    globals: Option<&Map<String, Value>>,
    base_path: &str,
    depth: usize,
    errors: &mut Vec<String>,
) {
    if depth > 8 {
        errors.push(format!("{base_path} exceeds maximum nesting depth"));
        return;
    }
    if spec.is_number() {
        match finite_number(spec) {
            Some(n) if n >= 0.0 => {}
            _ => errors.push(format!("{base_path} must be a non-negative finite number")),
        }
        return;
    }
    let Some(obj) = spec.as_object() else {
        errors.push(format!(
            "{base_path} must be a non-negative number or a radius expression object"
        ));
        return;
    };
    if obj.is_empty() {
        errors.push(format!("{base_path} must not be empty"));
        return;
    }
    let has_px = obj.contains_key("px");
    let has_param = obj.contains_key("param");
    let combine_key = if !has_px && !has_param {
        ["max", "sum", "prod"]
            .into_iter()
            .find(|k| obj.contains_key(*k))
    } else {
        None
    };
    let form_count =
        usize::from(has_px) + usize::from(has_param) + usize::from(combine_key.is_some());
    if form_count != 1 {
        errors.push(format!(
            "{base_path} must specify exactly one of px, param, max, sum, or prod"
        ));
        return;
    }
    if has_px {
        for k in obj.keys() {
            if k != "px" && k != "renderScale" {
                errors.push(format!(
                    "{base_path}.{k} is not a recognized pixel-radius field"
                ));
            }
        }
        match obj.get("px").and_then(finite_number) {
            Some(n) if n >= 0.0 => {}
            _ => errors.push(format!(
                "{base_path}.px must be a non-negative finite number"
            )),
        }
        if let Some(rs) = obj.get("renderScale") {
            if !rs.is_boolean() {
                errors.push(format!("{base_path}.renderScale must be a boolean"));
            }
        }
        return;
    }
    if has_param {
        for k in obj.keys() {
            if !matches!(
                k.as_str(),
                "param" | "scale" | "add" | "min" | "max" | "abs" | "renderScale"
            ) {
                errors.push(format!(
                    "{base_path}.{k} is not a recognized parameter-radius field"
                ));
            }
        }
        match obj.get("param").and_then(Value::as_str) {
            Some(p) if !p.is_empty() => {
                if let Some(g) = globals {
                    if !g.contains_key(p) {
                        errors.push(format!(
                            "{base_path}.param names '{p}', which is not declared in globals"
                        ));
                    }
                }
            }
            _ => errors.push(format!(
                "{base_path}.param must be a non-empty parameter name"
            )),
        }
        for num_key in ["scale", "add", "min", "max"] {
            if let Some(v) = obj.get(num_key) {
                if finite_number(v).is_none() {
                    errors.push(format!("{base_path}.{num_key} must be a finite number"));
                }
            }
        }
        let mn = obj.get("min").and_then(finite_number);
        let mx = obj.get("max").and_then(finite_number);
        if let Some(v) = mn {
            if v < 0.0 {
                errors.push(format!("{base_path}.min must be non-negative"));
            }
        }
        if let Some(v) = mx {
            if v < 0.0 {
                errors.push(format!("{base_path}.max must be non-negative"));
            }
        }
        if let (Some(a), Some(b)) = (mn, mx) {
            if a > b {
                errors.push(format!("{base_path}.min ({a}) must not exceed max ({b})"));
            }
        }
        for bool_key in ["abs", "renderScale"] {
            if let Some(v) = obj.get(bool_key) {
                if !v.is_boolean() {
                    errors.push(format!("{base_path}.{bool_key} must be a boolean"));
                }
            }
        }
        return;
    }
    let ck = combine_key.unwrap();
    for k in obj.keys() {
        if k != ck {
            errors.push(format!("{base_path}.{k} is not allowed alongside '{ck}'"));
        }
    }
    let Some(items) = obj.get(ck).and_then(Value::as_array) else {
        errors.push(format!(
            "{base_path}.{ck} must be a non-empty array of radius expressions"
        ));
        return;
    };
    if items.is_empty() {
        errors.push(format!(
            "{base_path}.{ck} must be a non-empty array of radius expressions"
        ));
        return;
    }
    for (i, item) in items.iter().enumerate() {
        validate_sampling_radius(
            item,
            globals,
            &format!("{base_path}.{ck}.{i}"),
            depth + 1,
            errors,
        );
    }
}

fn is_truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_some_and(|n| n != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(_) | Value::Object(_) => true,
    }
}

// Deep comparison of two dimension specs, ignoring absent members. Parsed JSON
// is acyclic, so the comparison needs no cycle tracking.
fn dimension_specs_equal(a: &Value, b: &Value) -> bool {
    let normalized = |value: &Value| -> Value {
        match value.as_str() {
            Some("full" | "100%") => Value::String("screen".to_string()),
            _ => value.clone(),
        }
    };
    let a = &normalized(a);
    let b = &normalized(b);
    if a == b {
        return true;
    }
    let (Some(oa), Some(ob)) = (a.as_object(), b.as_object()) else {
        return false;
    };
    let mut keys_a: Vec<&String> = oa.keys().collect();
    let mut keys_b: Vec<&String> = ob.keys().collect();
    keys_a.sort();
    keys_b.sort();
    if keys_a != keys_b {
        return false;
    }
    keys_a
        .into_iter()
        .all(|k| dimension_specs_equal(&oa[k], &ob[k]))
}

fn viewport_covers_outputs(pass: &Map<String, Value>, textures: &Map<String, Value>) -> bool {
    let Some(viewport) = pass.get("viewport") else {
        return true;
    };
    if !is_truthy(viewport) {
        return true;
    }
    if let Some(text) = viewport.as_str() {
        return matches!(text, "screen" | "full" | "100%");
    }
    let Some(viewport) = viewport.as_object() else {
        return false;
    };
    let zero = |key: &str| viewport.get(key).is_none_or(|v| v.as_f64() == Some(0.0));
    if !zero("x") || !zero("y") {
        return false;
    }
    let width_spec = viewport
        .get("width")
        .filter(|v| !v.is_null())
        .or_else(|| viewport.get("w").filter(|v| !v.is_null()));
    let height_spec = viewport
        .get("height")
        .filter(|v| !v.is_null())
        .or_else(|| viewport.get("h").filter(|v| !v.is_null()));
    let (Some(width_spec), Some(height_spec)) = (width_spec, height_spec) else {
        return false;
    };
    let mut outputs = Vec::new();
    for map_key in ["outputs", "storageTextures"] {
        if let Some(map) = pass.get(map_key).and_then(Value::as_object) {
            outputs.extend(map.values());
        }
    }
    if outputs.is_empty() {
        return false;
    }
    let screen = Value::String("screen".to_string());
    outputs.into_iter().all(|id| {
        let Some(id) = id.as_str() else {
            return false;
        };
        match textures.get(id).and_then(Value::as_object) {
            None => {
                dimension_specs_equal(width_spec, &screen)
                    && dimension_specs_equal(height_spec, &screen)
            }
            Some(spec) => {
                let spec_width = spec
                    .get("width")
                    .filter(|v| !v.is_null())
                    .unwrap_or(&screen);
                let spec_height = spec
                    .get("height")
                    .filter(|v| !v.is_null())
                    .unwrap_or(&screen);
                dimension_specs_equal(spec_width, width_spec)
                    && dimension_specs_equal(spec_height, height_spec)
            }
        }
    })
}

fn normalize_passes(object: &Map<String, Value>) -> Vec<Value> {
    match object.get("passes") {
        Some(Value::Array(passes)) => passes.clone(),
        Some(Value::Object(passes)) => passes
            .iter()
            .map(|(name, pass)| {
                let mut entry = Map::new();
                entry.insert("name".to_string(), Value::String(name.clone()));
                if let Some(fields) = pass.as_object() {
                    for (key, value) in fields {
                        entry.insert(key.clone(), value.clone());
                    }
                }
                Value::Object(entry)
            })
            .collect(),
        _ => Vec::new(),
    }
}

fn sorted_set(values: std::collections::BTreeSet<String>) -> String {
    values.into_iter().collect::<Vec<_>>().join(", ")
}

/// Infer whether an effect definition reads previous-frame state, shared state,
/// or scatters geometry across the full frame, which forbids tiling "exact" and
/// tiling "overlap".
#[must_use]
pub fn infer_effect_tiling_restrictions(effect_def: &Value) -> (bool, Vec<String>) {
    let mut reasons = Vec::new();
    let Some(def) = effect_def.as_object() else {
        return (false, reasons);
    };
    let empty = Map::new();
    let textures = def
        .get("textures")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let textures_3d = def
        .get("textures3d")
        .and_then(Value::as_object)
        .unwrap_or(&empty);
    let passes = normalize_passes(def);

    let mut persistent_names = std::collections::BTreeSet::new();
    for map in [textures, textures_3d] {
        for (name, spec) in map {
            let persistent = spec
                .as_object()
                .and_then(|fields| fields.get("persistent"))
                .and_then(Value::as_bool)
                == Some(true);
            if persistent && persistent_names.insert(name.clone()) {
                reasons.push(format!("declares persistent texture '{name}'"));
            }
        }
    }

    if let Some(mesh) = def.get("externalMesh").and_then(Value::as_str) {
        if !mesh.is_empty() {
            reasons.push(format!("reads host-filled mesh geometry ('{mesh}')"));
        }
    }

    let mut global_refs = std::collections::BTreeSet::new();
    for name in textures.keys().chain(textures_3d.keys()) {
        if name.starts_with("global_") {
            global_refs.insert(name.clone());
        }
    }
    for pass in &passes {
        let Some(pass) = pass.as_object() else {
            continue;
        };
        for map_key in ["inputs", "outputs", "storageTextures"] {
            let Some(map) = pass.get(map_key).and_then(Value::as_object) else {
                continue;
            };
            for reference in map.values() {
                if let Some(text) = reference.as_str() {
                    if text.starts_with("global_") {
                        global_refs.insert(text.to_string());
                    }
                }
            }
        }
    }
    if !global_refs.is_empty() {
        reasons.push(format!(
            "uses shared global state ({})",
            sorted_set(global_refs)
        ));
    }

    let mut feedback_inputs = std::collections::BTreeSet::new();
    let mut scatter_draw_modes = std::collections::BTreeSet::new();
    for pass in &passes {
        let Some(pass) = pass.as_object() else {
            continue;
        };
        if let Some(mode) = pass.get("drawMode").and_then(Value::as_str) {
            if !mode.is_empty() && mode != "quad" {
                scatter_draw_modes.insert(mode.to_string());
            }
        }
        if let Some(inputs) = pass.get("inputs").and_then(Value::as_object) {
            for reference in inputs.values() {
                if let Some(text) = reference.as_str() {
                    if text == "feedback" || text == "selfTex" {
                        feedback_inputs.insert(text.to_string());
                    }
                }
            }
        }
        for map_key in ["outputs", "storageTextures"] {
            let Some(map) = pass.get(map_key).and_then(Value::as_object) else {
                continue;
            };
            for reference in map.values() {
                if let Some(text) = reference.as_str() {
                    if text.starts_with("feedback_") {
                        feedback_inputs.insert(text.to_string());
                    }
                }
            }
        }
    }
    if !feedback_inputs.is_empty() {
        reasons.push(format!(
            "reads previous-frame feedback ({})",
            sorted_set(feedback_inputs)
        ));
    }
    if !scatter_draw_modes.is_empty() {
        reasons.push(format!(
            "uses full-frame geometry draw mode ({})",
            sorted_set(scatter_draw_modes)
        ));
    }

    let mut all_textures = Map::new();
    for map in [textures, textures_3d] {
        for (key, value) in map {
            all_textures.insert(key.clone(), value.clone());
        }
    }

    let mut reads: Vec<std::collections::BTreeSet<String>> = Vec::new();
    let mut writes: Vec<Vec<String>> = Vec::new();
    let mut definite: Vec<bool> = Vec::new();
    for pass in &passes {
        let Some(pass) = pass.as_object() else {
            reads.push(std::collections::BTreeSet::new());
            writes.push(Vec::new());
            definite.push(true);
            continue;
        };
        let mut pass_outputs = Vec::new();
        let mut seen_out = std::collections::BTreeSet::new();
        for map_key in ["outputs", "storageTextures"] {
            let Some(map) = pass.get(map_key).and_then(Value::as_object) else {
                continue;
            };
            for reference in map.values() {
                if let Some(text) = reference.as_str() {
                    if seen_out.insert(text.to_string()) {
                        pass_outputs.push(text.to_string());
                    }
                }
            }
        }
        let mut pass_inputs = std::collections::BTreeSet::new();
        if let Some(map) = pass.get("inputs").and_then(Value::as_object) {
            for reference in map.values() {
                if let Some(text) = reference.as_str() {
                    pass_inputs.insert(text.to_string());
                }
            }
        }
        let has_viewport = pass.get("viewport").is_some_and(is_truthy);
        let cleared = pass.get("clear").is_some_and(is_truthy);
        let partial_viewport =
            has_viewport && !cleared && !viewport_covers_outputs(pass, &all_textures);
        let non_quad_draw = pass
            .get("drawMode")
            .is_some_and(|mode| is_truthy(mode) && mode.as_str() != Some("quad"));
        let blending = pass.get("blend").is_some_and(is_truthy);
        let partial = non_quad_draw || blending || partial_viewport;
        if partial {
            for key in &pass_outputs {
                pass_inputs.insert(key.clone());
            }
        }
        reads.push(pass_inputs);
        writes.push(pass_outputs);
        let has_conditions = pass.get("conditions").is_some_and(is_truthy);
        definite.push(!has_conditions && !partial);
    }

    let mut definitely_written = std::collections::BTreeSet::new();
    let mut written = std::collections::BTreeSet::new();
    let mut read_before_write = std::collections::BTreeSet::new();
    for index in 0..passes.len() {
        for key in &reads[index] {
            if !definitely_written.contains(key) {
                read_before_write.insert(key.clone());
            }
        }
        for key in &writes[index] {
            written.insert(key.clone());
            if definite[index] {
                definitely_written.insert(key.clone());
            }
        }
    }

    let frame_history: std::collections::BTreeSet<String> = read_before_write
        .into_iter()
        .filter(|key| written.contains(key) && !key.starts_with("global_") && key != "outputTex")
        .collect();
    if !frame_history.is_empty() {
        reasons.push(format!(
            "reads previous-frame internal state ({})",
            sorted_set(frame_history)
        ));
    }

    (!reasons.is_empty(), reasons)
}

fn validate_tiling_and_loop(object: &Map<String, Value>, effect_id: &str) -> Result<(), String> {
    let mut errors = Vec::new();
    let tiling = object.get("tiling").filter(|v| !v.is_null());
    let reason = object.get("tilingReason").filter(|v| !v.is_null());
    let radius = object.get("samplingRadius").filter(|v| !v.is_null());
    match tiling {
        None => {
            if reason.is_some() {
                errors.push("tilingReason requires tiling: \"none\"".to_string());
            }
            if radius.is_some() {
                errors.push("samplingRadius requires a tiling declaration".to_string());
            }
        }
        Some(t) => match t.as_str() {
            Some("exact") => {
                if reason.is_some() {
                    errors.push("tilingReason is only allowed when tiling is \"none\"".to_string());
                }
                if let Some(r) = radius {
                    if finite_number(r) != Some(0.0) {
                        errors.push(
                            "samplingRadius must be 0 or omitted when tiling is \"exact\""
                                .to_string(),
                        );
                    }
                }
            }
            Some("overlap") => {
                if reason.is_some() {
                    errors.push("tilingReason is only allowed when tiling is \"none\"".to_string());
                }
                match radius {
                    None => errors
                        .push("samplingRadius is required when tiling is \"overlap\"".to_string()),
                    Some(r) => {
                        let globals = object
                            .get("globals")
                            .and_then(Value::as_object)
                            .or_else(|| object.get("params").and_then(Value::as_object));
                        validate_sampling_radius(r, globals, "samplingRadius", 0, &mut errors);
                    }
                }
            }
            Some("none") => {
                let ok_reason = reason
                    .and_then(Value::as_str)
                    .is_some_and(|s| !s.trim().is_empty());
                if !ok_reason {
                    errors.push(
                        "tilingReason must be a non-empty string when tiling is \"none\""
                            .to_string(),
                    );
                }
                if radius.is_some() {
                    errors
                        .push("samplingRadius must be omitted when tiling is \"none\"".to_string());
                }
            }
            _ => errors.push(format!(
                "invalid tiling {t:?} (expected 'exact', 'overlap', or 'none')"
            )),
        },
    }
    if let Some(ll) = object.get("loopLevel").filter(|v| !v.is_null()) {
        if !matches!(ll.as_str(), Some("noise") | Some("exact")) {
            errors.push(format!(
                "invalid loopLevel {ll:?} (expected 'noise' or 'exact')"
            ));
        }
    }
    if let Some(mode @ ("exact" | "overlap")) = tiling.and_then(Value::as_str) {
        let inferred = infer_effect_tiling_restrictions(&Value::Object(object.clone()));
        if inferred.0 {
            errors.push(format!(
                "tiling \"{mode}\" contradicts effect state/history: {}",
                inferred.1.join("; ")
            ));
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(format!("{effect_id}: {}", errors.join("; ")))
    }
}

pub fn assert_supported_portable_definition(
    definition: &Value,
    effect_id: &str,
) -> Result<(), String> {
    let Some(object) = definition.as_object() else {
        return Err(format!("{effect_id}: effect definition must be an object"));
    };
    validate_tiling_and_loop(object, effect_id)?;
    let Some(format) = object.get("format") else {
        // Legacy non-portable effect definitions omit `format` and remain
        // accepted regardless of any unrelated `version` metadata.
        return Ok(());
    };
    let Some(format_str) = format.as_str() else {
        return Err(format!(
            "{effect_id}: unsupported portable format {format:?}"
        ));
    };
    if format_str != SUPPORTED_PORTABLE_FORMAT {
        return Err(format!(
            "{effect_id}: unsupported portable format {format_str:?}"
        ));
    }
    let version = object.get("version");
    let Some(version_num) = version.and_then(Value::as_i64) else {
        return Err(format!(
            "{effect_id}: unsupported portable format version {version:?}"
        ));
    };
    if !SUPPORTED_PORTABLE_VERSIONS.contains(&version_num) {
        return Err(format!(
            "{effect_id}: unsupported portable format version {version_num} (supported: 2)"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{assert_supported_portable_definition, infer_effect_tiling_restrictions};
    use serde_json::{Value, json};

    fn portable(definition: Value) -> Value {
        let mut object = definition.as_object().cloned().unwrap_or_default();
        object.insert(
            "format".to_string(),
            Value::String("noisemaker-portable-effect".to_string()),
        );
        object.insert("version".to_string(), Value::from(2));
        Value::Object(object)
    }

    fn requires_none(definition: Value) -> bool {
        infer_effect_tiling_restrictions(&definition).0
    }

    #[test]
    fn state_and_history_inference_forbids_exact_and_overlap_tiling() {
        let feedback = portable(json!({
            "tiling": "exact",
            "passes": {
                "main": {
                    "program": "main",
                    "inputs": { "inputTex": "inputTex", "selfTex": "selfTex" },
                    "outputs": { "fragColor": "outputTex" }
                }
            }
        }));
        assert!(requires_none(feedback.clone()));
        let refusal = assert_supported_portable_definition(&feedback, "user/feedback").unwrap_err();
        assert!(refusal.contains("contradicts"), "{refusal}");

        let persistent = portable(json!({
            "tiling": "overlap",
            "samplingRadius": 1,
            "textures": { "state": { "width": "screen", "height": "screen", "persistent": true } },
            "passes": {
                "main": { "program": "main", "inputs": { "s": "state" }, "outputs": { "fragColor": "outputTex" } }
            }
        }));
        assert!(requires_none(persistent.clone()));
        let refusal =
            assert_supported_portable_definition(&persistent, "user/persistent").unwrap_err();
        assert!(refusal.contains("persistent texture 'state'"), "{refusal}");

        let read_before_write = portable(json!({
            "tiling": "exact",
            "textures": { "_hist": { "width": "screen", "height": "screen" } },
            "passes": {
                "blend": { "program": "blend", "inputs": { "inputTex": "inputTex", "prev": "_hist" }, "outputs": { "fragColor": "outputTex" } },
                "copy": { "program": "copy", "inputs": { "inputTex": "outputTex" }, "outputs": { "fragColor": "_hist" } }
            }
        }));
        assert!(requires_none(read_before_write));

        let conditional = portable(json!({
            "tiling": "exact",
            "textures": { "_buf": { "width": "screen", "height": "screen" } },
            "passes": {
                "init": {
                    "program": "init",
                    "conditions": { "runIf": [{ "uniform": "radius", "equals": 0 }] },
                    "inputs": { "inputTex": "inputTex" },
                    "outputs": { "fragColor": "_buf" }
                },
                "use": { "program": "use", "inputs": { "b": "_buf" }, "outputs": { "fragColor": "outputTex" } }
            }
        }));
        assert!(requires_none(conditional));

        let blend = portable(json!({
            "tiling": "exact",
            "textures": { "_buf": { "width": "screen", "height": "screen" } },
            "passes": {
                "accum": { "program": "accum", "blend": true, "inputs": { "inputTex": "inputTex" }, "outputs": { "fragColor": "_buf" } },
                "show": { "program": "show", "inputs": { "b": "_buf" }, "outputs": { "fragColor": "outputTex" } }
            }
        }));
        assert!(requires_none(blend));

        let partial_viewport = portable(json!({
            "tiling": "exact",
            "textures": { "_buf": { "width": "screen", "height": "screen" } },
            "passes": {
                "part": {
                    "program": "part",
                    "viewport": { "x": 0, "y": 0, "width": 64, "height": 64 },
                    "inputs": { "inputTex": "inputTex" },
                    "outputs": { "fragColor": "_buf" }
                },
                "show": { "program": "show", "inputs": { "b": "_buf" }, "outputs": { "fragColor": "outputTex" } }
            }
        }));
        assert!(requires_none(partial_viewport));
    }

    #[test]
    fn stateless_effects_keep_exact_and_overlap_tiling() {
        let cleared_partial = portable(json!({
            "tiling": "exact",
            "textures": { "_buf": { "width": "screen", "height": "screen" } },
            "passes": {
                "part": {
                    "program": "part",
                    "clear": true,
                    "viewport": { "x": 0, "y": 0, "width": 64, "height": 64 },
                    "inputs": { "inputTex": "inputTex" },
                    "outputs": { "fragColor": "_buf" }
                },
                "show": { "program": "show", "inputs": { "b": "_buf" }, "outputs": { "fragColor": "outputTex" } }
            }
        }));
        assert!(!requires_none(cleared_partial.clone()));
        assert!(assert_supported_portable_definition(&cleared_partial, "user/cleared").is_ok());

        let full_volume_viewport = portable(json!({
            "tiling": "exact",
            "globals": { "volumeSize": { "type": "int", "default": 64, "min": 16, "max": 128, "uniform": "volumeSize" } },
            "textures": {
                "volumeCache": { "width": { "param": "volumeSize" }, "height": { "param": "volumeSize", "power": 2 } }
            },
            "passes": {
                "gen": {
                    "program": "gen",
                    "viewport": { "x": 0, "y": 0, "width": { "param": "volumeSize" }, "height": { "param": "volumeSize", "power": 2 } },
                    "inputs": {},
                    "outputs": { "fragColor": "volumeCache" }
                }
            }
        }));
        assert!(!requires_none(full_volume_viewport));

        let host_texture = portable(json!({
            "tiling": "exact",
            "textures": { "overlayTex": { "width": "screen", "height": "screen" } },
            "passes": {
                "main": {
                    "program": "main",
                    "inputs": { "inputTex": "inputTex", "overlay": "overlayTex" },
                    "outputs": { "fragColor": "outputTex" }
                }
            }
        }));
        assert!(!requires_none(host_texture));
    }

    #[test]
    fn storage_textures_count_as_pass_outputs_for_coverage_and_feedback() {
        let covered = portable(json!({
            "tiling": "exact",
            "textures": { "texA": { "width": 128, "height": 128 } },
            "passes": [{
                "name": "c0",
                "program": "p",
                "viewport": { "x": 0, "y": 0, "width": 128, "height": 128 },
                "outputs": {},
                "storageTextures": { "out": "texA" }
            }]
        }));
        assert!(!requires_none(covered.clone()));
        assert!(assert_supported_portable_definition(&covered, "user/covered").is_ok());

        let mixed_partial = portable(json!({
            "tiling": "exact",
            "textures": {
                "texA": { "width": 128, "height": 128 },
                "texB": { "width": 256, "height": 256 }
            },
            "passes": [{
                "name": "c0",
                "program": "p",
                "viewport": { "x": 0, "y": 0, "width": 128, "height": 128 },
                "outputs": { "color": "texA" },
                "storageTextures": { "out": "texB" }
            }]
        }));
        let refusal =
            assert_supported_portable_definition(&mixed_partial, "user/mixed").unwrap_err();
        assert!(refusal.contains("texB"), "{refusal}");

        let feedback_storage = portable(json!({
            "tiling": "exact",
            "textures": { "feedback_state": { "width": "screen", "height": "screen" } },
            "passes": [{
                "name": "c0",
                "program": "p",
                "outputs": {},
                "storageTextures": { "out": "feedback_state" }
            }]
        }));
        let (requires_none, reasons) = infer_effect_tiling_restrictions(&feedback_storage);
        assert!(requires_none);
        assert!(
            reasons
                .iter()
                .any(|reason| reason.contains("feedback_state")),
            "{reasons:?}"
        );
    }

    #[test]
    fn inference_reasons_match_the_authority_wording() {
        let feedback = portable(json!({
            "tiling": "exact",
            "passes": { "main": { "program": "main", "inputs": { "inputTex": "inputTex", "selfTex": "selfTex" }, "outputs": { "fragColor": "outputTex" } } }
        }));
        assert_eq!(
            infer_effect_tiling_restrictions(&feedback),
            (
                true,
                vec!["reads previous-frame feedback (selfTex)".to_string()]
            )
        );

        let persistent = portable(json!({
            "tiling": "overlap",
            "samplingRadius": 1,
            "textures": { "state": { "width": "screen", "height": "screen", "persistent": true } },
            "passes": { "main": { "program": "main", "inputs": { "s": "state" }, "outputs": { "fragColor": "outputTex" } } }
        }));
        assert_eq!(
            infer_effect_tiling_restrictions(&persistent),
            (
                true,
                vec!["declares persistent texture 'state'".to_string()]
            )
        );

        let read_before_write = portable(json!({
            "tiling": "exact",
            "textures": { "_hist": { "width": "screen", "height": "screen" } },
            "passes": {
                "blend": { "program": "blend", "inputs": { "inputTex": "inputTex", "prev": "_hist" }, "outputs": { "fragColor": "outputTex" } },
                "copy": { "program": "copy", "inputs": { "inputTex": "outputTex" }, "outputs": { "fragColor": "_hist" } }
            }
        }));
        assert_eq!(
            infer_effect_tiling_restrictions(&read_before_write),
            (
                true,
                vec!["reads previous-frame internal state (_hist)".to_string()]
            )
        );

        let cleared_partial = portable(json!({
            "tiling": "exact",
            "textures": { "_buf": { "width": "screen", "height": "screen" } },
            "passes": {
                "part": {
                    "program": "part",
                    "clear": true,
                    "viewport": { "x": 0, "y": 0, "width": 64, "height": 64 },
                    "inputs": { "inputTex": "inputTex" },
                    "outputs": { "fragColor": "_buf" }
                },
                "show": { "program": "show", "inputs": { "b": "_buf" }, "outputs": { "fragColor": "outputTex" } }
            }
        }));
        assert_eq!(
            infer_effect_tiling_restrictions(&cleared_partial),
            (false, Vec::new())
        );
    }

    #[test]
    fn authority_case_matrix_agrees_with_the_port() {
        fn nested(levels: usize) -> Value {
            let mut spec = json!({ "n": 1 });
            for _ in 0..levels {
                spec = json!({ "k": spec });
            }
            spec
        }

        let deep = nested(12);
        let cases: Vec<(&str, Value, bool, Vec<String>)> = vec![
            (
                "feedback",
                json!({ "tiling": "exact", "passes": { "main": { "program": "main", "inputs": { "inputTex": "inputTex", "selfTex": "selfTex" }, "outputs": { "fragColor": "outputTex" } } } }),
                true,
                vec!["reads previous-frame feedback (selfTex)".to_string()],
            ),
            (
                "persistent",
                json!({ "tiling": "overlap", "samplingRadius": 1, "textures": { "state": { "width": "screen", "height": "screen", "persistent": true } }, "passes": { "main": { "program": "main", "inputs": { "s": "state" }, "outputs": { "fragColor": "outputTex" } } } }),
                true,
                vec!["declares persistent texture 'state'".to_string()],
            ),
            (
                "readBeforeWrite",
                json!({ "tiling": "exact", "textures": { "_hist": { "width": "screen", "height": "screen" } }, "passes": { "blend": { "program": "blend", "inputs": { "inputTex": "inputTex", "prev": "_hist" }, "outputs": { "fragColor": "outputTex" } }, "copy": { "program": "copy", "inputs": { "inputTex": "outputTex" }, "outputs": { "fragColor": "_hist" } } } }),
                true,
                vec!["reads previous-frame internal state (_hist)".to_string()],
            ),
            (
                "conditional",
                json!({ "tiling": "exact", "textures": { "_buf": { "width": "screen", "height": "screen" } }, "passes": { "init": { "program": "init", "conditions": { "runIf": [{ "uniform": "radius", "equals": 0 }] }, "inputs": { "inputTex": "inputTex" }, "outputs": { "fragColor": "_buf" } }, "use": { "program": "use", "inputs": { "b": "_buf" }, "outputs": { "fragColor": "outputTex" } } } }),
                true,
                vec!["reads previous-frame internal state (_buf)".to_string()],
            ),
            (
                "blend",
                json!({ "tiling": "exact", "textures": { "_buf": { "width": "screen", "height": "screen" } }, "passes": { "accum": { "program": "accum", "blend": true, "inputs": { "inputTex": "inputTex" }, "outputs": { "fragColor": "_buf" } }, "show": { "program": "show", "inputs": { "b": "_buf" }, "outputs": { "fragColor": "outputTex" } } } }),
                true,
                vec!["reads previous-frame internal state (_buf)".to_string()],
            ),
            (
                "partialViewport",
                json!({ "tiling": "exact", "textures": { "_buf": { "width": "screen", "height": "screen" } }, "passes": { "part": { "program": "part", "viewport": { "x": 0, "y": 0, "width": 64, "height": 64 }, "inputs": { "inputTex": "inputTex" }, "outputs": { "fragColor": "_buf" } }, "show": { "program": "show", "inputs": { "b": "_buf" }, "outputs": { "fragColor": "outputTex" } } } }),
                true,
                vec!["reads previous-frame internal state (_buf)".to_string()],
            ),
            (
                "clearedPartial",
                json!({ "tiling": "exact", "textures": { "_buf": { "width": "screen", "height": "screen" } }, "passes": { "part": { "program": "part", "clear": true, "viewport": { "x": 0, "y": 0, "width": 64, "height": 64 }, "inputs": { "inputTex": "inputTex" }, "outputs": { "fragColor": "_buf" } }, "show": { "program": "show", "inputs": { "b": "_buf" }, "outputs": { "fragColor": "outputTex" } } } }),
                false,
                Vec::new(),
            ),
            (
                "fullVolumeViewport",
                json!({ "tiling": "exact", "globals": { "volumeSize": { "type": "int", "default": 64, "min": 16, "max": 128, "uniform": "volumeSize" } }, "textures": { "volumeCache": { "width": { "param": "volumeSize" }, "height": { "param": "volumeSize", "power": 2 } } }, "passes": { "gen": { "program": "gen", "viewport": { "x": 0, "y": 0, "width": { "param": "volumeSize" }, "height": { "param": "volumeSize", "power": 2 } }, "inputs": {}, "outputs": { "fragColor": "volumeCache" } } } }),
                false,
                Vec::new(),
            ),
            (
                "hostTexture",
                json!({ "tiling": "exact", "textures": { "overlayTex": { "width": "screen", "height": "screen" } }, "passes": { "main": { "program": "main", "inputs": { "inputTex": "inputTex", "overlay": "overlayTex" }, "outputs": { "fragColor": "outputTex" } } } }),
                false,
                Vec::new(),
            ),
            (
                "coveredStorage",
                json!({ "tiling": "exact", "textures": { "texA": { "width": 128, "height": 128 } }, "passes": [{ "name": "c0", "program": "p", "viewport": { "x": 0, "y": 0, "width": 128, "height": 128 }, "outputs": {}, "storageTextures": { "out": "texA" } }] }),
                false,
                Vec::new(),
            ),
            (
                "mixedPartial",
                json!({ "tiling": "exact", "textures": { "texA": { "width": 128, "height": 128 }, "texB": { "width": 256, "height": 256 } }, "passes": [{ "name": "c0", "program": "p", "viewport": { "x": 0, "y": 0, "width": 128, "height": 128 }, "outputs": { "color": "texA" }, "storageTextures": { "out": "texB" } }] }),
                true,
                vec!["reads previous-frame internal state (texA, texB)".to_string()],
            ),
            (
                "feedbackStorage",
                json!({ "tiling": "exact", "textures": { "feedback_state": { "width": "screen", "height": "screen" } }, "passes": [{ "name": "c0", "program": "p", "outputs": {}, "storageTextures": { "out": "feedback_state" } }] }),
                true,
                vec!["reads previous-frame feedback (feedback_state)".to_string()],
            ),
            (
                "prototypeOutput",
                json!({ "textures": {}, "passes": [{ "program": "p", "inputs": {}, "outputs": { "color": "toString" }, "viewport": { "x": 0, "y": 0, "width": "screen", "height": "screen" } }] }),
                false,
                Vec::new(),
            ),
            (
                "deepEqualSpecs",
                json!({ "tiling": "exact", "textures": { "_buf": { "width": deep, "height": "screen" } }, "passes": { "part": { "program": "part", "viewport": { "x": 0, "y": 0, "width": nested(12), "height": "screen" }, "inputs": { "inputTex": "inputTex" }, "outputs": { "fragColor": "_buf" } }, "show": { "program": "show", "inputs": { "b": "_buf" }, "outputs": { "fragColor": "outputTex" } } } }),
                false,
                Vec::new(),
            ),
            (
                "nonObjectTextureScreen",
                json!({ "tiling": "exact", "textures": { "texA": 5 }, "passes": [{ "name": "c0", "program": "p", "viewport": { "x": 0, "y": 0, "width": "screen", "height": "screen" }, "outputs": { "color": "texA" } }] }),
                false,
                Vec::new(),
            ),
            (
                "nonObjectTextureFixed",
                json!({ "tiling": "exact", "textures": { "texA": 5 }, "passes": [{ "name": "c0", "program": "p", "viewport": { "x": 0, "y": 0, "width": 128, "height": 128 }, "outputs": { "color": "texA" } }] }),
                true,
                vec!["reads previous-frame internal state (texA)".to_string()],
            ),
        ];
        for (name, definition, expected_requires_none, expected_reasons) in cases {
            let definition = portable(definition);
            assert_eq!(
                infer_effect_tiling_restrictions(&definition),
                (expected_requires_none, expected_reasons),
                "case {name}"
            );
            let refusal = assert_supported_portable_definition(&definition, "user/case").err();
            assert_eq!(refusal.is_some(), expected_requires_none, "case {name}");
        }
    }

    #[test]
    fn prototype_named_outputs_do_not_resolve_through_inherited_members() {
        let prototype_output = json!({
            "textures": {},
            "passes": [{
                "program": "p",
                "inputs": {},
                "outputs": { "color": "toString" },
                "viewport": { "x": 0, "y": 0, "width": "screen", "height": "screen" }
            }]
        });
        assert_eq!(
            infer_effect_tiling_restrictions(&prototype_output),
            (false, Vec::new())
        );
    }
}
