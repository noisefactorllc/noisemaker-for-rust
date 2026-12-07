use serde_json::Value;

pub const SUPPORTED_PORTABLE_FORMAT: &str = "noisemaker-portable-effect";
pub const SUPPORTED_PORTABLE_VERSIONS: [i64; 2] = [1, 2];

pub fn assert_supported_portable_definition(
    definition: &Value,
    effect_id: &str,
) -> Result<(), String> {
    let Some(object) = definition.as_object() else {
        return Err(format!("{effect_id}: effect definition must be an object"));
    };
    let format = object.get("format");
    let version = object.get("version");
    if format.is_none() && version.is_none() {
        return Ok(());
    }
    let Some(format_str) = format.and_then(Value::as_str) else {
        return Err(format!(
            "{effect_id}: unsupported portable format {format:?}"
        ));
    };
    if format_str != SUPPORTED_PORTABLE_FORMAT {
        return Err(format!(
            "{effect_id}: unsupported portable format {format_str:?}"
        ));
    }
    let Some(version_num) = version.and_then(Value::as_i64) else {
        return Err(format!(
            "{effect_id}: unsupported portable format version {version:?}"
        ));
    };
    if !SUPPORTED_PORTABLE_VERSIONS.contains(&version_num) {
        return Err(format!(
            "{effect_id}: unsupported portable format version {version_num} (supported: 1, 2)"
        ));
    }
    Ok(())
}
