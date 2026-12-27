use std::collections::BTreeMap;

use serde_json::Value as JsonValue;

use crate::adapters::apply_classic_palette_uniforms_with_shaders;
use crate::automation::{
    AutomationValue, automation_param_spec, evaluate_automation, resolve_automation_uniform,
};
use crate::catalog::{EffectDefinition, ParameterSpec, ShaderBundle};
use crate::{RenderError, Value};

/// One component of a vector parameter that was written with a `vecN(...)`
/// constructor: a literal number, or an `osc(...)` automation value the
/// renderer resolves per frame.
#[derive(Clone, Debug, PartialEq)]
pub enum VectorComponent {
    Number(f32),
    Automation(AutomationValue),
}

/// User-facing effect parameter value.
#[derive(Clone, Debug, PartialEq)]
pub enum ParamValue {
    State(crate::dsl::StateParameter),
    Bool(bool),
    Int(i32),
    Float(f32),
    String(String),
    Vector(Vec<f32>),
    // An `osc(...)` automation value (numeric params only, matching upstream's
    // uniformSpecs contract). Kept as-is at compile time and resolved to a
    // concrete number per render before normalization, as upstream's
    // CpuRenderer.effectParams does.
    Automation(AutomationValue),
    // A `vec3(...)` constructor written on a vec3 parameter, keeping each
    // component as written so the renderer can resolve an `osc(...)` component
    // against the frame time. Upstream's validator stores the automation
    // descriptor in the vector and Pipeline.resolveUniformValue resolves it.
    BoundVector(Vec<VectorComponent>),
}

impl From<bool> for ParamValue {
    fn from(value: bool) -> Self {
        Self::Bool(value)
    }
}
impl From<i32> for ParamValue {
    fn from(value: i32) -> Self {
        Self::Int(value)
    }
}
impl From<f32> for ParamValue {
    fn from(value: f32) -> Self {
        Self::Float(value)
    }
}
impl From<&str> for ParamValue {
    fn from(value: &str) -> Self {
        Self::String(value.into())
    }
}
impl From<String> for ParamValue {
    fn from(value: String) -> Self {
        Self::String(value)
    }
}

#[derive(Clone, Debug, Default)]
pub struct NormalizedParameters {
    pub values: BTreeMap<String, Value>,
    pub uniforms: BTreeMap<String, Value>,
}

// Resolves `osc(...)` automation values in a step's params to concrete numbers
// for this render, using the normalized 0..1 loop
// time the canonical kernels receive. Returns the params unchanged when no
// param carries automation, so every pre-existing program keeps its exact
// identity and byte-identical render path. An int parameter with choices is
// rounded to the selected integer; an int parameter without choices keeps the
// unrounded scaled value, which the int uniform truncates at upload, as
// upstream's uniform1i does.
#[must_use]
pub fn resolve_effect_automation(
    effect: &EffectDefinition,
    params: &BTreeMap<String, ParamValue>,
    normalized_time: f32,
) -> BTreeMap<String, ParamValue> {
    resolve_effect_automation_for_edition(effect, params, normalized_time, false)
}

#[must_use]
pub fn resolve_effect_automation_for_edition(
    effect: &EffectDefinition,
    params: &BTreeMap<String, ParamValue>,
    normalized_time: f32,
    legacy_1x: bool,
) -> BTreeMap<String, ParamValue> {
    let has_automation = params.values().any(|value| {
        matches!(
            value,
            ParamValue::Automation(_) | ParamValue::BoundVector(_)
        )
    });
    if !has_automation {
        return params.clone();
    }
    let mut resolved = params.clone();
    for (name, value) in resolved.iter_mut() {
        if let ParamValue::BoundVector(components) = value {
            let spec = effect.params.get(name);
            let time = f64::from(normalized_time);
            *value = ParamValue::Vector(
                components
                    .iter()
                    .enumerate()
                    .map(|(index, component)| match component {
                        VectorComponent::Number(value) => *value,
                        VectorComponent::Automation(descriptor) => {
                            let range = spec.and_then(|spec| automation_vector_range(spec, index));
                            evaluate_automation(descriptor, time, range, 0) as f32
                        }
                    })
                    .collect(),
            );
            continue;
        }
        let ParamValue::Automation(descriptor) = value else {
            continue;
        };
        let Some(spec) = effect.params.get(name) else {
            continue;
        };
        let automation_spec = automation_param_spec(spec);
        let number =
            resolve_automation_uniform(descriptor, f64::from(normalized_time), automation_spec);
        let min = spec.metadata.get("min").and_then(JsonValue::as_f64);
        let max = spec.metadata.get("max").and_then(JsonValue::as_f64);
        *value = match automation_spec {
            Some(auto) if auto.round => {
                if legacy_1x {
                    ParamValue::Int(crate::automation::math_round(number) as i32)
                } else {
                    let coerced = coerce_discrete_int(name, number, min, max, true, false)
                        .unwrap_or_else(|_| crate::automation::math_round(number) as i32);
                    ParamValue::Int(coerced)
                }
            }
            Some(_) if spec.parameter_type == "int" => {
                if legacy_1x {
                    ParamValue::Int(number as i32)
                } else {
                    let coerced = coerce_discrete_int(name, number, min, max, true, false)
                        .unwrap_or_else(|_| crate::automation::math_round(number) as i32);
                    ParamValue::Int(coerced)
                }
            }
            _ => ParamValue::Float(number as f32),
        };
    }
    resolved
}

// The per-component range upstream's vec3 automation spec carries
// (src/runtime/renderer.js automationParamSpec, `param.type === 'vec3'`): the
// declared min and max, each written as one number for every component or as
// three per-component numbers. Any other shape leaves the components unscaled.
fn automation_vector_range(spec: &ParameterSpec, index: usize) -> Option<(f64, f64)> {
    fn components(bound: Option<&JsonValue>) -> Option<Vec<f64>> {
        match bound? {
            JsonValue::Number(number) => {
                let number = number.as_f64()?;
                number.is_finite().then(|| vec![number; 3])
            }
            JsonValue::Array(values) if values.len() == 3 => {
                let values = values
                    .iter()
                    .map(JsonValue::as_f64)
                    .collect::<Option<Vec<_>>>()?;
                values
                    .iter()
                    .all(|value| value.is_finite())
                    .then_some(values)
            }
            _ => None,
        }
    }
    let minimum = components(spec.metadata.get("min"))?;
    let maximum = components(spec.metadata.get("max"))?;
    Some((*minimum.get(index)?, *maximum.get(index)?))
}

pub fn normalize_parameters(
    effect: &EffectDefinition,
    supplied: &BTreeMap<String, ParamValue>,
    render_seed: i32,
) -> Result<NormalizedParameters, RenderError> {
    normalize_parameters_with_shaders(effect, supplied, render_seed, None, None)
}

pub(crate) fn normalize_parameters_with_shaders(
    effect: &EffectDefinition,
    supplied: &BTreeMap<String, ParamValue>,
    render_seed: i32,
    shaders: Option<&ShaderBundle>,
    frame: Option<crate::dsl::state::Frame>,
) -> Result<NormalizedParameters, RenderError> {
    // A joined group step inherits the owner's stateSize even when it declares
    // no stateSize param of its own: upstream's initializeGroupStepState
    // injects it so the step's `inherit: true` base-color textures size from
    // the group's shared stateSize. The renderer's texture sizing reads it
    // from the normalized values, so it must survive normalization.
    let inherits_state_size = supplied.contains_key("stateSize")
        && !effect.params.contains_key("stateSize")
        && effect.textures.values().any(|texture| {
            ["width", "height"].iter().any(|dimension| {
                texture
                    .get(*dimension)
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(|spec| {
                        spec.get("inherit").and_then(serde_json::Value::as_bool) == Some(true)
                            && spec.get("param").and_then(serde_json::Value::as_str)
                                == Some("stateSize")
                    })
            })
        });
    if let Some(name) = supplied.keys().find(|name| {
        !effect.params.contains_key(name.as_str())
            && !(inherits_state_size && name.as_str() == "stateSize")
    }) {
        return Err(RenderError::UnknownParameter { name: name.clone() });
    }
    let mut normalized = NormalizedParameters::default();
    for (name, spec) in &effect.params {
        if matches!(
            spec.parameter_type.as_str(),
            "surface" | "volume" | "geometry"
        ) {
            continue;
        }
        let value = if let Some(ParamValue::State(state)) = supplied.get(name) {
            let frame = frame.ok_or_else(|| invalid_parameter(name, "requires a render state"))?;
            state.resolve(frame, effect, name, spec)?
        } else if frame.is_some_and(|f| f.from_dsl && !f.legacy)
            && spec.parameter_type == "float"
            && matches!(supplied.get(name), Some(ParamValue::Vector(_)))
        {
            // A scalar slot receives no write for an array in the 2.x shader
            // engine. Bind its initial zero without clamping to the UI range.
            Value::Float(0.0)
        } else if name == "seed" && !supplied.contains_key(name) {
            coerce(name, spec, Some(&ParamValue::Int(render_seed)))?
        } else {
            coerce(name, spec, supplied.get(name))?
        };
        normalized.values.insert(name.clone(), value.clone());
        if let Some(uniform) = &spec.uniform {
            normalized.uniforms.insert(uniform.clone(), value.clone());
        }
        if let Some(define) = &spec.define {
            normalized.uniforms.insert(define.clone(), value);
        }
    }
    if inherits_state_size {
        if let Some(value) = supplied.get("stateSize") {
            match value {
                ParamValue::Int(number) => {
                    normalized
                        .values
                        .insert("stateSize".into(), Value::Int(*number));
                }
                ParamValue::Float(number) => {
                    normalized
                        .values
                        .insert("stateSize".into(), Value::Float(f64::from(*number)));
                }
                _ => {}
            }
        }
    }
    const CLASSIC_PALETTE_UNIFORMS: [&str; 5] = [
        "paletteAmp",
        "paletteFreq",
        "paletteOffset",
        "palettePhase",
        "paletteMode",
    ];
    if effect.namespace == "classicNoisedeck"
        && CLASSIC_PALETTE_UNIFORMS
            .iter()
            .all(|name| effect.params.contains_key(*name))
    {
        if let Some(Value::Int(index)) = effect
            .params
            .iter()
            .find(|(_, spec)| spec.parameter_type == "palette")
            .and_then(|(name, _)| normalized.values.get(name))
        {
            apply_classic_palette_uniforms_with_shaders(*index, &mut normalized.uniforms, shaders)?;
        }
    }
    Ok(normalized)
}

pub const DISCRETE_INT_LIMIT: f64 = 16_777_216.0;

pub fn coerce_discrete_int(
    name: &str,
    value: f64,
    min: Option<f64>,
    max: Option<f64>,
    clamp: bool,
    validate_clamped_result: bool,
) -> Result<i32, String> {
    if !value.is_finite() {
        return Err(format!("Parameter {name:?} must be a finite integer"));
    }
    let rounded = crate::automation::math_round(value);
    // An authored value is checked before the bounds apply. A value the
    // renderer evaluates is checked after them, because only the clamped
    // result is uploaded (shaders/src/lang/discrete-int.js).
    if !validate_clamped_result
        && (value.abs() >= DISCRETE_INT_LIMIT || rounded.abs() >= DISCRETE_INT_LIMIT)
    {
        return Err(discrete_int_limit_error(name));
    }
    let mut integer = rounded as i32;
    let minimum = valid_discrete_int_bound(min);
    let maximum = valid_discrete_int_bound(max);
    if clamp {
        if let Some(minimum) = minimum {
            integer = integer.max(minimum as i32);
        }
        if let Some(maximum) = maximum {
            integer = integer.min(maximum as i32);
        }
    } else {
        if let Some(minimum) = minimum {
            if f64::from(integer) < minimum {
                return Err(format!("Parameter {name:?} must be at least {minimum}"));
            }
        }
        if let Some(maximum) = maximum {
            if f64::from(integer) > maximum {
                return Err(format!("Parameter {name:?} must be at most {maximum}"));
            }
        }
    }
    if f64::from(integer).abs() >= DISCRETE_INT_LIMIT {
        return Err(discrete_int_limit_error(name));
    }
    Ok(integer)
}

fn discrete_int_limit_error(name: &str) -> String {
    format!("Parameter {name:?} must have magnitude below 2^24 ({DISCRETE_INT_LIMIT})")
}

/// A bound that can clamp an `int` parameter: a finite integer inside the exact
/// f32 integer range. The reference ignores any other bound.
pub(crate) fn valid_discrete_int_bound(bound: Option<f64>) -> Option<f64> {
    bound.filter(|value| {
        value.is_finite() && value.fract() == 0.0 && value.abs() < DISCRETE_INT_LIMIT
    })
}

pub(crate) fn validate_parameter_number(
    name: &str,
    spec: &ParameterSpec,
    value: f64,
    integer: bool,
) -> Result<(), String> {
    if !value.is_finite()
        || (integer && (value.fract() != 0.0 || value < i32::MIN as f64 || value > i32::MAX as f64))
    {
        return Err(format!(
            "Parameter {name:?} must be a finite {}",
            if integer { "integer" } else { "number" }
        ));
    }
    if integer && spec.parameter_type == "int" && value.abs() >= DISCRETE_INT_LIMIT {
        return Err(format!(
            "Parameter {name:?} must have magnitude below 2^24 ({DISCRETE_INT_LIMIT})"
        ));
    }
    if let Some(minimum) = spec.metadata.get("min").and_then(JsonValue::as_f64) {
        if value < minimum {
            return Err(format!("Parameter {name:?} must be at least {minimum}"));
        }
    }
    if let Some(maximum) = spec.metadata.get("max").and_then(JsonValue::as_f64) {
        if value > maximum {
            return Err(format!("Parameter {name:?} must be at most {maximum}"));
        }
    }
    Ok(())
}

fn validate_parameter_float32(name: &str, spec: &ParameterSpec, value: f32) -> Result<(), String> {
    if !value.is_finite() {
        return Err(format!("Parameter {name:?} must be a finite number"));
    }
    if let Some(minimum) = spec.metadata.get("min").and_then(JsonValue::as_f64) {
        if value < minimum as f32 {
            return Err(format!("Parameter {name:?} must be at least {minimum}"));
        }
    }
    if let Some(maximum) = spec.metadata.get("max").and_then(JsonValue::as_f64) {
        if value > maximum as f32 {
            return Err(format!("Parameter {name:?} must be at most {maximum}"));
        }
    }
    Ok(())
}

pub(crate) fn validate_parameter_vector(
    name: &str,
    spec: &ParameterSpec,
    values: &[f32],
) -> Result<(), String> {
    let width_is_valid = match spec.parameter_type.as_str() {
        "color" => matches!(values.len(), 3 | 4),
        "vec2" => values.len() == 2,
        "vec3" => values.len() == 3,
        "vec4" => values.len() == 4,
        "mat3" => values.len() == 9,
        _ => false,
    };
    if !width_is_valid || values.iter().any(|value| !value.is_finite()) {
        return Err(format!(
            "Parameter {name:?} must be a finite {}",
            spec.parameter_type
        ));
    }
    Ok(())
}

pub(crate) fn resolve_string_choice(
    name: &str,
    spec: &ParameterSpec,
    value: &str,
) -> Result<String, String> {
    let Some(choices) = spec.metadata.get("choices").and_then(JsonValue::as_object) else {
        return Ok(value.to_owned());
    };
    let key = value.rsplit('.').next().unwrap_or(value);
    if let Some(mapped) = choices.get(key).and_then(JsonValue::as_str) {
        return Ok(mapped.to_owned());
    }
    if choices.values().any(|item| item.as_str() == Some(value)) {
        return Ok(value.to_owned());
    }
    let valid: Vec<&str> = choices
        .iter()
        .filter_map(|(choice, mapped)| mapped.as_str().map(|_| choice.as_str()))
        .collect();
    Err(format!(
        "Parameter {name:?} must be one of {}",
        valid.join(", ")
    ))
}

fn invalid_parameter(name: &str, detail: impl Into<String>) -> RenderError {
    RenderError::InvalidParameter {
        message: format!("Parameter {name:?} {}", detail.into()),
    }
}

fn coerce(
    name: &str,
    spec: &ParameterSpec,
    supplied: Option<&ParamValue>,
) -> Result<Value, RenderError> {
    // Validate numeric catalog defaults at their original f64 precision. A
    // round-trip through ParamValue::Float would move some decimal boundary
    // values before their min/max checks.
    if supplied.is_none() {
        if let Some(number) = spec.default.as_f64() {
            return match spec.parameter_type.as_str() {
                "float" => {
                    validate_parameter_number(name, spec, number, false)
                        .map_err(|message| RenderError::InvalidParameter { message })?;
                    let number = number as f32;
                    if !number.is_finite() {
                        return Err(invalid_parameter(
                            name,
                            "must be representable as a finite f32 number",
                        ));
                    }
                    Ok(Value::Float(f64::from(number)))
                }
                "int" | "enum" | "member" | "palette" => {
                    validate_parameter_number(name, spec, number, true)
                        .map_err(|message| RenderError::InvalidParameter { message })?;
                    Ok(Value::Int(number as i32))
                }
                "bool" | "boolean" if number == 0.0 => Ok(Value::Bool(false)),
                "bool" | "boolean" if number == 1.0 => Ok(Value::Bool(true)),
                _ => Err(invalid_parameter(
                    name,
                    format!(
                        "cannot coerce numeric default {number} to {}",
                        spec.parameter_type
                    ),
                )),
            };
        }
    }
    let owned_default;
    let value = if let Some(value) = supplied {
        value
    } else {
        owned_default = from_json(name, &spec.default)?;
        &owned_default
    };
    let bad = || {
        invalid_parameter(
            name,
            format!("cannot coerce {value:?} to {}", spec.parameter_type),
        )
    };
    match spec.parameter_type.as_str() {
        "color" | "vec2" | "vec3" | "vec4" | "mat3" => {
            let values = match value {
                ParamValue::Vector(values) => values.clone(),
                // A caller that normalizes compiled params without resolving
                // their automation first still gets numbers: an automated
                // component resolves at the start of the loop, which is the
                // value Pipeline.resolveUniformValue returns at time 0.
                ParamValue::BoundVector(components) => components
                    .iter()
                    .enumerate()
                    .map(|(index, component)| match component {
                        VectorComponent::Number(value) => *value,
                        VectorComponent::Automation(descriptor) => {
                            let range = automation_vector_range(spec, index);
                            evaluate_automation(descriptor, 0.0, range, 0) as f32
                        }
                    })
                    .collect(),
                ParamValue::String(value) if spec.parameter_type != "mat3" => {
                    if spec.parameter_type == "color" && value.starts_with('#') {
                        parse_hex(value).map_err(|detail| invalid_parameter(name, detail))?
                    } else {
                        value
                            .split(',')
                            .map(|component| {
                                component
                                    .trim()
                                    .parse::<f64>()
                                    .map(|component| component as f32)
                                    .map_err(|_| bad())
                            })
                            .collect::<Result<Vec<_>, _>>()?
                    }
                }
                _ => return Err(bad()),
            };
            validate_parameter_vector(name, spec, &values)
                .map_err(|message| RenderError::InvalidParameter { message })?;
            Ok(if spec.parameter_type == "mat3" {
                Value::Mat {
                    dimension: 3,
                    columns: values,
                }
            } else {
                Value::Vec(values)
            })
        }
        "float" => {
            let number = match value {
                ParamValue::Float(value) => {
                    validate_parameter_float32(name, spec, *value)
                        .map_err(|message| RenderError::InvalidParameter { message })?;
                    return Ok(Value::Float(f64::from(*value)));
                }
                ParamValue::Int(value) => f64::from(*value),
                ParamValue::String(value) => value.parse::<f64>().map_err(|_| bad())?,
                _ => return Err(bad()),
            };
            validate_parameter_number(name, spec, number, false)
                .map_err(|message| RenderError::InvalidParameter { message })?;
            let number = number as f32;
            if !number.is_finite() {
                return Err(invalid_parameter(
                    name,
                    "must be representable as a finite f32 number",
                ));
            }
            Ok(Value::Float(f64::from(number)))
        }
        "int" | "enum" | "member" | "palette" => {
            let number = match value {
                ParamValue::Int(value) => f64::from(*value),
                ParamValue::Float(value) => f64::from(*value),
                ParamValue::String(value) => {
                    let choices = spec.metadata.get("choices").and_then(JsonValue::as_object);
                    let short = value.rsplit('.').next().unwrap_or(value);
                    if let Some(selected) = choices
                        .and_then(|choices| choices.get(value).or_else(|| choices.get(short)))
                        .and_then(JsonValue::as_f64)
                    {
                        selected
                    } else if choices.is_none() && spec.parameter_type == "member" {
                        0.0
                    } else if choices.is_some() {
                        return Err(bad());
                    } else {
                        value.parse::<f64>().map_err(|_| bad())?
                    }
                }
                _ => return Err(bad()),
            };
            validate_parameter_number(name, spec, number, true)
                .map_err(|message| RenderError::InvalidParameter { message })?;
            Ok(Value::Int(number as i32))
        }
        "bool" | "boolean" => {
            let boolean = match value {
                ParamValue::Bool(value) => *value,
                ParamValue::Int(0) => false,
                ParamValue::Int(1) => true,
                ParamValue::String(value) => match value.trim().to_ascii_lowercase().as_str() {
                    "1" | "true" | "yes" | "on" => true,
                    "0" | "false" | "no" | "off" => false,
                    _ => return Err(bad()),
                },
                _ => return Err(bad()),
            };
            Ok(Value::Bool(boolean))
        }
        "string" => match value {
            ParamValue::String(value) => {
                // The CPU authority's normalizeValue keeps the mapped choice
                // string in the normalized parameter values.
                let normalized = resolve_string_choice(name, spec, value)
                    .map_err(|message| RenderError::InvalidParameter { message })?;
                Ok(Value::Str(normalized))
            }
            _ => Err(bad()),
        },
        other => Err(invalid_parameter(
            name,
            format!("has unsupported type {other:?}"),
        )),
    }
}

fn from_json(name: &str, value: &JsonValue) -> Result<ParamValue, RenderError> {
    match value {
        JsonValue::Bool(value) => Ok(ParamValue::Bool(*value)),
        JsonValue::Number(value) if value.is_i64() => {
            let value = value.as_i64().unwrap_or_default();
            i32::try_from(value)
                .map(ParamValue::Int)
                .map_err(|_| invalid_parameter(name, "integer default is outside i32"))
        }
        JsonValue::Number(value) => {
            Ok(ParamValue::Float(value.as_f64().unwrap_or_default() as f32))
        }
        JsonValue::String(value) => Ok(ParamValue::String(value.clone())),
        JsonValue::Array(values) => values
            .iter()
            .map(|value| {
                value
                    .as_f64()
                    .map(|value| value as f32)
                    .ok_or_else(|| invalid_parameter(name, "vector default contains a non-number"))
            })
            .collect::<Result<Vec<_>, _>>()
            .map(ParamValue::Vector),
        _ => Err(invalid_parameter(name, "has no usable default")),
    }
}

fn parse_hex(value: &str) -> Result<Vec<f32>, String> {
    let mut digits = value.trim_start_matches('#').to_string();
    if matches!(digits.len(), 3 | 4) {
        digits = digits.chars().flat_map(|c| [c, c]).collect();
    }
    if digits.len() != 6 && digits.len() != 8 {
        return Err(format!("has invalid color {value:?}"));
    }
    (0..digits.len() / 2)
        .map(|index| {
            u8::from_str_radix(&digits[index * 2..index * 2 + 2], 16)
                .map(|byte| f32::from(byte) / 255.0)
                .map_err(|_| format!("has invalid color {value:?}"))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::effect_catalog;

    #[test]
    fn discrete_int_bounds_apply_only_when_the_bound_is_a_valid_integer() {
        assert_eq!(
            coerce_discrete_int("n", -3.0, Some(0.5), None, true, false),
            Ok(-3)
        );
        assert_eq!(
            coerce_discrete_int("n", 9.0, None, Some(4.5), true, false),
            Ok(9)
        );
        assert_eq!(
            coerce_discrete_int("n", -3.0, Some(2.0), None, true, false),
            Ok(2)
        );
        assert_eq!(
            coerce_discrete_int("n", 9.0, None, Some(4.0), true, false),
            Ok(4)
        );
        assert_eq!(
            coerce_discrete_int("n", -3.0, Some(f64::NAN), Some(2.0), true, false),
            Ok(-3)
        );
        assert_eq!(
            coerce_discrete_int("n", 9.0, None, Some(DISCRETE_INT_LIMIT), true, false),
            Ok(9)
        );
    }

    #[test]
    fn discrete_int_rounding_ties_toward_positive_infinity() {
        assert_eq!(
            coerce_discrete_int("n", 2.5, None, None, true, false),
            Ok(3)
        );
        assert_eq!(
            coerce_discrete_int("n", -2.5, None, None, true, false),
            Ok(-2)
        );
        assert_eq!(
            coerce_discrete_int("n", DISCRETE_INT_LIMIT, None, None, true, false),
            Err(format!(
                "Parameter \"n\" must have magnitude below 2^24 ({DISCRETE_INT_LIMIT})"
            ))
        );
    }

    #[test]
    fn evaluated_discrete_ints_are_validated_after_clamping() {
        // An evaluated value is checked after the bounds apply, because only
        // the clamped result is uploaded (shaders/src/lang/discrete-int.js).
        assert_eq!(
            coerce_discrete_int("n", -DISCRETE_INT_LIMIT, Some(-10.0), None, true, true),
            Ok(-10)
        );
        assert_eq!(
            coerce_discrete_int("n", DISCRETE_INT_LIMIT, None, None, true, true),
            Err(discrete_int_limit_error("n"))
        );
        assert_eq!(
            coerce_discrete_int("n", f64::INFINITY, None, Some(10.0), true, true),
            Err("Parameter \"n\" must be a finite integer".to_string())
        );
        // An authored value keeps the pre-clamp refusal.
        assert_eq!(
            coerce_discrete_int("n", -DISCRETE_INT_LIMIT, Some(-10.0), None, true, false),
            Err(discrete_int_limit_error("n"))
        );
        assert_eq!(
            coerce_discrete_int("n", -10.0, Some(-10.0), None, true, false),
            Ok(-10)
        );
    }

    #[test]
    fn normalize_parameters_validates_string_choices_on_filter_text() {
        let effect = &effect_catalog().unwrap().effects["filter/text"];
        let font = &effect.params["font"];
        let justify = &effect.params["justify"];
        let text = &effect.params["text"];

        assert_eq!(
            resolve_string_choice("font", font, "textFont.sansSerif").unwrap(),
            "sans-serif"
        );
        assert_eq!(
            resolve_string_choice("font", font, "sansSerif").unwrap(),
            "sans-serif"
        );
        assert_eq!(
            resolve_string_choice("font", font, "sans-serif").unwrap(),
            "sans-serif"
        );
        assert_eq!(
            resolve_string_choice("font", font, "nunito").unwrap(),
            "Nunito"
        );
        assert_eq!(
            resolve_string_choice("font", font, "Nunito").unwrap(),
            "Nunito"
        );
        assert_eq!(
            resolve_string_choice("justify", justify, "textJustify.left").unwrap(),
            "left"
        );
        assert_eq!(
            resolve_string_choice("text", text, "anything").unwrap(),
            "anything"
        );

        for (name, spec, bad) in [
            ("font", font, "invalid_font"),
            ("font", font, "textFont.bogus"),
            ("font", font, "textFont.Nunito"),
            ("font", font, ""),
            ("justify", justify, "bogus"),
            ("justify", justify, "textJustify.bogus"),
            ("justify", justify, ""),
        ] {
            let err = resolve_string_choice(name, spec, bad).unwrap_err();
            assert!(
                err.contains(name) && err.contains("must be one of"),
                "{name}={bad:?}: {err}"
            );
            let norm_err = normalize_parameters(
                effect,
                &BTreeMap::from([(name.into(), ParamValue::String(bad.into()))]),
                1,
            )
            .unwrap_err();
            assert!(
                matches!(norm_err, RenderError::InvalidParameter { .. }),
                "{name}={bad:?}: {norm_err:?}"
            );
        }

        // The direct path returns the mapped choice string, as the CPU
        // authority's normalizeValue does.
        let normalized = normalize_parameters(
            effect,
            &BTreeMap::from([
                (
                    "font".into(),
                    ParamValue::String("textFont.sansSerif".into()),
                ),
                ("justify".into(), ParamValue::String("right".into())),
            ]),
            1,
        )
        .unwrap();
        assert_eq!(normalized.values["font"], Value::Str("sans-serif".into()));
        assert_eq!(normalized.values["justify"], Value::Str("right".into()));

        let defaults = normalize_parameters(effect, &BTreeMap::new(), 1).unwrap();
        assert_eq!(defaults.values["font"], Value::Str("Nunito".into()));
        assert_eq!(defaults.values["justify"], Value::Str("center".into()));
        assert_eq!(defaults.values["text"], Value::Str("Hello World".into()));
    }
}
