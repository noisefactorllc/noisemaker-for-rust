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
