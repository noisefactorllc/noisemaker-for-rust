use serde_json::Value;

pub const SUPPORTED_PORTABLE_FORMAT: &str = "noisemaker-portable-effect";
pub const SUPPORTED_PORTABLE_VERSIONS: [i64; 1] = [2];

pub fn assert_supported_portable_definition(
    definition: &Value,
    effect_id: &str,
) -> Result<(), String> {
    let Some(object) = definition.as_object() else {
        return Err(format!("{effect_id}: effect definition must be an object"));
    };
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
