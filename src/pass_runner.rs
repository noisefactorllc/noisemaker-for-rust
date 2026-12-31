use std::collections::BTreeMap;

use serde_json::Value as JsonValue;

use crate::adapters::{execute_fragment_adapter_with_shaders, execute_semantic_fragment_adapter};
use crate::catalog::{ProgramIr, RenderPass, ShaderBundle};
use crate::{
    DerivativeMode, FilterMode, PixelContext, RenderError, Runtime, ShaderOutputs, ShaderVm,
    Surface, TextureFormat, Value, quantize_texture,
};

type DerivativeLog = Vec<(String, Value)>;
type QuadLogs = [DerivativeLog; 4];
pub(crate) const RESERVED_FEEDBACK_RESOURCE: &str = "__reserved_feedback";

fn canonical_resource_name(name: &str) -> &str {
    if matches!(name, "selfTex" | "feedback") {
        RESERVED_FEEDBACK_RESOURCE
    } else {
        name
    }
}

pub(crate) fn resource_surface<'a>(
    resources: &'a BTreeMap<String, Surface>,
    name: &str,
) -> Option<&'a Surface> {
    resources.get(canonical_resource_name(name))
}

pub(crate) use crate::param::normalize_parameters_with_shaders;
pub use crate::param::{
    NormalizedParameters, normalize_parameters, resolve_effect_automation,
    resolve_effect_automation_for_edition,
};

#[must_use]
pub fn canonical_uniforms(
    width: u32,
    height: u32,
    time: f32,
    seed: i32,
    frame: u32,
    delta_time: f32,
    effect_uniforms: &BTreeMap<String, Value>,
) -> BTreeMap<String, Value> {
    let mut uniforms = BTreeMap::from([
        ("renderScale".into(), Value::Float(1.0)),
        ("speed".into(), Value::Int(0)),
        ("seed".into(), Value::Int(seed)),
        ("centerLoX".into(), Value::Int(0)),
        ("centerLoY".into(), Value::Int(0)),
        ("size".into(), Value::Vec(vec![0.0; 4])),
        ("motion".into(), Value::Vec(vec![0.0; 4])),
    ]);
    uniforms.extend(effect_uniforms.clone());
    let resolution = Value::Vec(vec![width as f32, height as f32]);
    // Upstream's Pipeline computes these scalar reciprocals on the CPU and
    // uploads them as uniforms instead of dividing in-shader (relaxed-math
    // backends lower a division to an approximate reciprocal multiply), so
    // build them the same way from the full image's dimensions.
    let aspect_value = f64::from(width) / f64::from(height);
    uniforms.extend([
        ("resolution".into(), resolution.clone()),
        ("fullResolution".into(), resolution),
        ("tileOffset".into(), Value::Vec(vec![0.0, 0.0])),
        // The oracle's canonical bindings f32-round these aspect helpers.
        (
            "aspectRatio".into(),
            Value::Float(f64::from(aspect_value as f32)),
        ),
        (
            "aspect".into(),
            Value::Float(f64::from(aspect_value as f32)),
        ),
        (
            "aspectInv".into(),
            Value::Float(f64::from((1.0 / aspect_value) as f32)),
        ),
        (
            "invFullResolution".into(),
            Value::Vec(vec![
                (1.0 / f64::from(width)) as f32,
                (1.0 / f64::from(height)) as f32,
            ]),
        ),
        // The oracle's canonical bindings f32-round time uniforms.
        ("time".into(), Value::Float(f64::from(time))),
        ("globalTime".into(), Value::Float(f64::from(time))),
        ("frame".into(), Value::Int(frame as i32)),
        ("deltaTime".into(), Value::Float(f64::from(delta_time))),
        ("seed".into(), Value::Int(seed)),
    ]);
    bind_default_view(&mut uniforms, aspect_value);
    uniforms
}

// The stable shaders use the graph's default perspective view looking down -Z.
// Round the projection and view-projection at matrix storage boundaries before
// computing the inverse, just as the Float32Array camera helpers do.
fn bind_default_view(uniforms: &mut BTreeMap<String, Value>, aspect: f64) {
    let (near, far, distance) = (0.1_f64, 1000.0_f64, 5.0_f64);
    let tan_half = std::f64::consts::FRAC_PI_6.tan();
    let x = (1.0 / (tan_half * aspect)) as f32;
    let y = (1.0 / tan_half) as f32;
    let z = ((far + near) / (near - far)) as f32;
    let w = (2.0 * far * near / (near - far)) as f32;
    let offset = f64::from((f64::from(w) - distance * f64::from(z)) as f32);
    let det = f64::from(z) * distance + offset;
    let mat = |columns| Value::Mat {
        dimension: 4,
        columns,
    };
    let scalar = |value: f64| Value::Float(f64::from(value as f32));
    uniforms.extend([
        (
            "viewMatrix".into(),
            mat(vec![
                1.,
                0.,
                0.,
                0.,
                0.,
                1.,
                0.,
                0.,
                0.,
                0.,
                1.,
                0.,
                0.,
                0.,
                -distance as f32,
                1.,
            ]),
        ),
        (
            "projectionMatrix".into(),
            mat(vec![
                x, 0., 0., 0., 0., y, 0., 0., 0., 0., z, -1., 0., 0., w, 0.,
            ]),
        ),
        (
            "inverseViewProjection".into(),
            mat(vec![
                1. / x,
                0.,
                0.,
                0.,
                0.,
                1. / y,
                0.,
                0.,
                0.,
                0.,
                (distance / det) as f32,
                (1. / det) as f32,
                0.,
                0.,
                (-offset / det) as f32,
                (f64::from(z) / det) as f32,
            ]),
        ),
        (
            "viewPosition".into(),
            Value::Vec(vec![0., 0., distance as f32]),
        ),
        ("viewNear".into(), scalar(near)),
        ("viewFar".into(), scalar(far)),
        ("viewTanHalfFov".into(), scalar(tan_half)),
        ("viewOrthoHeight".into(), scalar(2.0)),
    ]);
}

const RESERVED_CANONICAL_UNIFORMS: [&str; 20] = [
    "viewMatrix",
    "projectionMatrix",
    "inverseViewProjection",
    "viewPosition",
    "viewNear",
    "viewFar",
    "viewTanHalfFov",
    "viewOrthoHeight",
    "resolution",
    "fullResolution",
    "tileOffset",
    "aspect",
    "aspectRatio",
    "aspectInv",
    "invFullResolution",
    "time",
    "globalTime",
    "frame",
    "deltaTime",
    "seed",
];

/// Apply metadata aliases while preserving canonical bindings and excluding
/// alias keys and empty source names that the authority ignores.
#[must_use]
pub fn apply_pass_uniform_aliases(
    canonical: &BTreeMap<String, Value>,
    sources: &BTreeMap<String, Value>,
    aliases: &BTreeMap<String, JsonValue>,
) -> BTreeMap<String, Value> {
    let mut pass_uniforms = canonical.clone();
    for (glsl_name, parameter) in aliases {
        if RESERVED_CANONICAL_UNIFORMS.contains(&glsl_name.as_str()) {
            continue;
        }
        if let Some(parameter) = parameter.as_str() {
            if parameter.is_empty()
                || matches!(
                    glsl_name.as_str(),
                    "__proto__" | "constructor" | "prototype"
                )
            {
                continue;
            }
            if let Some(value) = sources.get(parameter) {
                pass_uniforms.insert(glsl_name.clone(), value.clone());
            }
        } else if let Some(value) = json_to_value(parameter) {
            pass_uniforms.insert(glsl_name.clone(), value);
        }
    }
    pass_uniforms
}

#[must_use]
pub fn pass_enabled(conditions: &JsonValue, uniforms: &BTreeMap<String, Value>) -> bool {
    let check = |entry: &JsonValue| {
        let name = entry.get("uniform").and_then(JsonValue::as_str)?;
        let expected = entry.get("equals")?;
        let expected = match expected {
            JsonValue::Bool(value) => Some(f64::from(*value as u8)),
            JsonValue::Number(value) => value.as_f64(),
            JsonValue::String(value) => value.parse::<f64>().ok(),
            _ => None,
        }?;
        let actual = match uniforms.get(name)? {
            Value::Bool(value) => Some(f64::from(*value as u8)),
            value => numeric_value(value),
        }?;
        Some(actual == expected)
    };
    let run = conditions
        .get("runIf")
        .and_then(JsonValue::as_array)
        .is_none_or(|entries| entries.iter().all(|entry| check(entry) == Some(true)));
    let skip = conditions
        .get("skipIf")
        .and_then(JsonValue::as_array)
        .is_some_and(|entries| entries.iter().any(|entry| check(entry) == Some(true)));
    run && !skip
}

#[must_use]
pub fn repeat_count(repeat: &JsonValue, uniforms: &BTreeMap<String, Value>) -> usize {
    let count = match repeat {
        JsonValue::Number(number) => number.as_i64().unwrap_or_else(|| {
            // A fractional literal is truncated like a numeric uniform, but a
            // magnitude that cannot be an `i64` keeps the single-pass default
            // instead of saturating to a count no render would finish.
            number
                .as_f64()
                .filter(|value| value.is_finite() && value.abs() < i64::MAX as f64)
                .map_or(1, |value| value as i64)
        }),
        JsonValue::String(name) => uniforms.get(name).and_then(integer_value).unwrap_or(1),
        _ => 1,
    };
    count.max(0) as usize
}

pub fn texture_dimensions(
    spec: &JsonValue,
    params: &BTreeMap<String, Value>,
    width: u32,
    height: u32,
    resources: &BTreeMap<String, Surface>,
) -> Result<(u32, u32), RenderError> {
    Ok((
        size_component(spec.get("width"), params, width, resources, true)?,
        size_component(spec.get("height"), params, height, resources, false)?,
    ))
}

/// The attachment sub-rectangle a pass writes, in top-down storage rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PassViewport {
    x: u32,
    y: u32,
    width: u32,
    height: u32,
}

impl PassViewport {
    pub(crate) fn full(width: u32, height: u32) -> Self {
        Self {
            x: 0,
            y: 0,
            width,
            height,
        }
    }

    pub(crate) fn contains(self, x: u32, y: u32) -> bool {
        x >= self.x && x < self.x + self.width && y >= self.y && y < self.y + self.height
    }

    fn columns(self) -> std::ops::Range<u32> {
        self.x..self.x + self.width
    }

    fn rows(self) -> std::ops::Range<u32> {
        self.y..self.y + self.height
    }
}

/// Resolve an authored pass `viewport` to the attachment rectangle it writes.
/// The spec resolves against the frame dimensions as the authority resolves
/// it, then clamps to the attachment, whose own size never changes.
pub(crate) fn resolve_viewport(
    spec: Option<&JsonValue>,
    params: &BTreeMap<String, Value>,
    frame_width: u32,
    frame_height: u32,
    resources: &BTreeMap<String, Surface>,
    attachment_width: u32,
    attachment_height: u32,
) -> Result<PassViewport, RenderError> {
    let Some(spec) = spec.filter(|spec| spec.is_object()) else {
        return Ok(PassViewport::full(attachment_width, attachment_height));
    };
    let x = offset_component(spec.get("x"), params, frame_width, resources, true)?;
    let y = offset_component(spec.get("y"), params, frame_height, resources, false)?;
    let width_spec = spec
        .get("w")
        .filter(|value| !value.is_null())
        .or_else(|| spec.get("width"));
    let height_spec = spec
        .get("h")
        .filter(|value| !value.is_null())
        .or_else(|| spec.get("height"));
    let width =
        size_component(width_spec, params, frame_width, resources, true)?.min(attachment_width);
    let height =
        size_component(height_spec, params, frame_height, resources, false)?.min(attachment_height);
    let x = x.min(attachment_width);
    let y = y.min(attachment_height);
    let width = width.min(attachment_width - x);
    let height = height.min(attachment_height - y);
    // The backend viewport's y counts from the bottom of the attachment, and
    // storage rows are top-down.
    Ok(PassViewport {
        x,
        y: attachment_height - y - height,
        width,
        height,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BlendFactor {
    Zero,
    One,
    SourceColor,
    OneMinusSourceColor,
    DestinationColor,
    OneMinusDestinationColor,
    SourceAlpha,
    OneMinusSourceAlpha,
    DestinationAlpha,
    OneMinusDestinationAlpha,
    SourceAlphaSaturate,
    ConstantColor,
    OneMinusConstantColor,
    ConstantAlpha,
    OneMinusConstantAlpha,
}

impl BlendFactor {
    fn from_json(spec: &JsonValue) -> Self {
        if let Some(number) = spec.as_f64() {
            // Raw WebGL blend constants resolve to the same factors.
            return match number as i64 {
                0 => Self::Zero,
                0x0300 => Self::SourceColor,
                0x0301 => Self::OneMinusSourceColor,
                0x0302 => Self::SourceAlpha,
                0x0303 => Self::OneMinusSourceAlpha,
                0x0304 => Self::DestinationAlpha,
                0x0305 => Self::OneMinusDestinationAlpha,
                0x0306 => Self::DestinationColor,
                0x0307 => Self::OneMinusDestinationColor,
                0x0308 => Self::SourceAlphaSaturate,
                0x8001 => Self::ConstantColor,
                0x8002 => Self::OneMinusConstantColor,
                0x8003 => Self::ConstantAlpha,
                0x8004 => Self::OneMinusConstantAlpha,
                _ => Self::One,
            };
        }
        let Some(name) = spec.as_str() else {
            return Self::One;
        };
        match name.to_ascii_lowercase().replace('_', "-").as_str() {
            "zero" => Self::Zero,
            "src-color" | "src" => Self::SourceColor,
            "one-minus-src-color" | "one-minus-src" => Self::OneMinusSourceColor,
            "dst-color" | "dst" => Self::DestinationColor,
            "one-minus-dst-color" | "one-minus-dst" => Self::OneMinusDestinationColor,
            "src-alpha" => Self::SourceAlpha,
            "one-minus-src-alpha" => Self::OneMinusSourceAlpha,
            "dst-alpha" => Self::DestinationAlpha,
            "one-minus-dst-alpha" => Self::OneMinusDestinationAlpha,
            "src-alpha-saturate" => Self::SourceAlphaSaturate,
            "constant-color" => Self::ConstantColor,
            "one-minus-constant-color" => Self::OneMinusConstantColor,
            "constant-alpha" => Self::ConstantAlpha,
            "one-minus-constant-alpha" => Self::OneMinusConstantAlpha,
            _ => Self::One,
        }
    }

    fn weight(self, source: [f64; 4], destination: [f64; 4], channel: usize) -> f64 {
        match self {
            Self::Zero => 0.0,
            Self::One => 1.0,
            Self::SourceColor => source[channel],
            Self::OneMinusSourceColor => 1.0 - source[channel],
            Self::DestinationColor => destination[channel],
            Self::OneMinusDestinationColor => 1.0 - destination[channel],
            Self::SourceAlpha => source[3],
            Self::OneMinusSourceAlpha => 1.0 - source[3],
            Self::DestinationAlpha => destination[3],
            Self::OneMinusDestinationAlpha => 1.0 - destination[3],
            Self::SourceAlphaSaturate => {
                if channel == 3 {
                    1.0
                } else {
                    source[3].min(1.0 - destination[3])
                }
            }
            // The pipeline never sets a blend color, so the constant factors
            // keep the default (0, 0, 0, 0): color 0 and alpha 0.
            Self::ConstantColor | Self::ConstantAlpha => 0.0,
            Self::OneMinusConstantColor | Self::OneMinusConstantAlpha => 1.0,
        }
    }
}

/// A pass's fragment blend: `source * source_factor + destination * destination_factor`.
#[derive(Clone, Copy, Debug)]
struct PassBlend {
    source: BlendFactor,
    destination: BlendFactor,
}

impl PassBlend {
    fn from_execution(execution: &BTreeMap<String, JsonValue>) -> Option<Self> {
        // A truthy non-array blend enables the backend's default additive blend.
        let additive = Some(Self {
            source: BlendFactor::One,
            destination: BlendFactor::One,
        });
        match execution.get("blend")? {
            JsonValue::Null | JsonValue::Bool(false) => None,
            JsonValue::Array(factors) => Some(Self {
                source: factors
                    .first()
                    .map_or(BlendFactor::One, BlendFactor::from_json),
                destination: factors
                    .get(1)
                    .map_or(BlendFactor::One, BlendFactor::from_json),
            }),
            JsonValue::String(text) if text.is_empty() => None,
            JsonValue::Number(number) if number.as_f64().is_some_and(|value| value == 0.0) => None,
            _ => additive,
        }
    }

    fn apply(self, source: [f32; 4], destination: [f32; 4]) -> [f32; 4] {
        let source = source.map(f64::from);
        let destination = destination.map(f64::from);
        std::array::from_fn(|channel| {
            let blended = source[channel] * self.source.weight(source, destination, channel)
                + destination[channel] * self.destination.weight(source, destination, channel);
            blended as f32
        })
    }
}

/// A `clear` execution field clears the whole attachment to transparent black
/// before the pass writes inside its viewport.
pub(crate) fn pass_clears(execution: &BTreeMap<String, JsonValue>) -> bool {
    match execution.get("clear") {
        Some(JsonValue::Bool(value)) => *value,
        Some(JsonValue::Number(number)) => number.as_f64().is_some_and(|value| value != 0.0),
        Some(JsonValue::String(text)) => !text.is_empty(),
        _ => false,
    }
}

/// Execute one fragment pass and replace each named output attachment.
#[allow(clippy::too_many_arguments)]
pub fn execute_pass(
    program: &ProgramIr,
    render_pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &mut BTreeMap<String, Surface>,
    width: u32,
    height: u32,
    formats: &BTreeMap<String, TextureFormat>,
    external_sampler: Option<&str>,
    derivatives: bool,
) -> Result<(), RenderError> {
    execute_pass_with_shaders(
        program,
        render_pass,
        uniforms,
        resources,
        width,
        height,
        formats,
        external_sampler,
        derivatives,
        None,
        &|_| false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_pass_with_shaders(
    program: &ProgramIr,
    render_pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &mut BTreeMap<String, Surface>,
    width: u32,
    height: u32,
    formats: &BTreeMap<String, TextureFormat>,
    external_sampler: Option<&str>,
    derivatives: bool,
    shaders: Option<&ShaderBundle>,
    state_number: &dyn Fn(&str) -> bool,
) -> Result<(), RenderError> {
    if program.outputs.len() != render_pass.outputs.len() {
        return Err(RenderError::InvalidGraph {
            message: format!(
                "pass {:?} maps {} attachments from {} shader outputs",
                render_pass.name,
                render_pass.outputs.len(),
                program.outputs.len()
            ),
        });
    }
    let output_names = program.outputs.clone();
    let attachment_names =
        if output_names.len() == 1 {
            vec![render_pass.outputs.values().next().unwrap().clone()]
        } else {
            output_names
                .iter()
                .map(|name| {
                    render_pass.outputs.get(name).cloned().ok_or_else(|| {
                        RenderError::InvalidGraph {
                            message: format!(
                                "MRT pass {:?} has no attachment for shader output {name:?}",
                                render_pass.name
                            ),
                        }
                    })
                })
                .collect::<Result<Vec<_>, _>>()?
        };
    let viewport_spec = render_pass
        .execution
        .get("viewport")
        .filter(|spec| spec.is_object());
    let fallback_dimensions = texture_dimensions(
        viewport_spec.unwrap_or(&JsonValue::Null),
        uniforms,
        width,
        height,
        resources,
    )?;
    // A pass viewport only limits the rectangle the pass writes. The
    // attachment keeps the size it already has, and an attachment that does
    // not exist yet keeps the size its dimension spec implies.
    let destination_dimensions = attachment_names
        .iter()
        .map(|name| {
            let dimensions = resources
                .get(name)
                .map(|surface| (surface.width(), surface.height()))
                .unwrap_or(fallback_dimensions);
            (name.clone(), dimensions.0, dimensions.1)
        })
        .collect::<Vec<_>>();
    if destination_dimensions.len() > 1
        && destination_dimensions.iter().skip(1).any(|destination| {
            destination.1 != destination_dimensions[0].1
                || destination.2 != destination_dimensions[0].2
        })
    {
        let detail = destination_dimensions
            .iter()
            .map(|(name, width, height)| format!("{name} ({width}x{height})"))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(RenderError::MrtDestinationDimensions {
            pass: render_pass.name.clone(),
            destinations: destination_dimensions,
            detail,
        });
    }
    let (pass_width, pass_height) = destination_dimensions
        .first()
        .map(|destination| (destination.1, destination.2))
        .unwrap_or(fallback_dimensions);
    let viewport = resolve_viewport(
        viewport_spec,
        uniforms,
        width,
        height,
        resources,
        pass_width,
        pass_height,
    )?;
    let blend = PassBlend::from_execution(&render_pass.execution);
    let clears = pass_clears(&render_pass.execution);
    if let Some(key) = &render_pass.key {
        let adapted = execute_semantic_fragment_adapter(
            key,
            render_pass,
            uniforms,
            resources,
            pass_width,
            pass_height,
            shaders.is_some_and(|bundle| bundle.provenance.source == "legacy-1x"),
        )?
        .or(execute_fragment_adapter_with_shaders(
            key,
            render_pass,
            uniforms,
            resources,
            pass_width,
            pass_height,
            shaders,
        )?);
        if let Some((attachment, output)) = adapted {
            // The adapter computes the fragment value for every texel. The
            // pass still writes only inside its viewport, keeps the backdrop
            // elsewhere, and blends each written texel against that backdrop.
            let mut surface = compose_pass_output(
                output,
                pass_backdrop(&attachment, resources, pass_width, pass_height, clears)?,
                viewport,
                blend,
            )?;
            quantize_texture(
                &mut surface,
                formats.get(&attachment).copied().unwrap_or_default(),
            );
            resources.insert(attachment, surface);
            return Ok(());
        }
    }
    let mut runtime = Runtime::new();
    let black = Surface::new(1, 1)?;
    let mut context = PixelContext {
        uniforms: uniforms.clone(),
        ..PixelContext::default()
    };
    // Upstream binds the canvas size as `resolution` to every MRT pass; the
    // pixel loop still covers the state-sized MRT destinations. A
    // single-output pass keeps its destination size, as upstream's
    // bindCanonicalKernel does for one destination.
    let (resolution_width, resolution_height) = if output_names.len() > 1 {
        (width, height)
    } else {
        (pass_width, pass_height)
    };
    let pass_resolution = Value::Vec(vec![resolution_width as f32, resolution_height as f32]);
    context
        .uniforms
        .insert("resolution".into(), pass_resolution);
    // The aspect uniforms stay bound to the full image's aspect: the CPU
    // oracle derives them from the complete resolution in every pass, so a
    // destination-sized pass keeps the canonical aspect values.
    for uniform in &program.uniforms {
        if uniform.value_type.0 != "sampler2D" {
            if let Some(value) = context.uniforms.get(&uniform.name).cloned() {
                // Dynamic choices and legacy integer parameters reach the CPU
                // kernel as numbers, including fractions and non-finite values.
                if uniform.value_type.0 == "int"
                    && matches!(value, Value::Float(_))
                    && state_number(&uniform.name)
                {
                    continue;
                }
                let converted = runtime.convert(&uniform.value_type.0, &value)?;
                context.uniforms.insert(uniform.name.clone(), converted);
            }
        }
    }
    for uniform in &program.uniforms {
        if uniform.value_type.0 != "sampler2D" {
            continue;
        }
        let source_name = render_pass.inputs.get(&uniform.name);
        let mut surface = source_name
            .and_then(|name| resource_surface(resources, name))
            .cloned()
            .unwrap_or_else(|| black.clone());
        surface.set_filter_mode(if external_sampler == Some(uniform.name.as_str()) {
            FilterMode::Linear
        } else {
            FilterMode::Nearest
        });
        let sampler = runtime.add_texture(surface);
        context.uniforms.insert(uniform.name.clone(), sampler);
    }

    // Outside the viewport the pass keeps the attachment's previous texels,
    // and a clear starts the pass from transparent black everywhere.
    let mut surfaces = attachment_names
        .iter()
        .map(|attachment| pass_backdrop(attachment, resources, pass_width, pass_height, clears))
        .collect::<Result<Vec<_>, _>>()?;
    if derivatives {
        render_derivative(
            program,
            runtime,
            &context,
            &output_names,
            &mut surfaces,
            pass_width,
            pass_height,
            viewport,
            blend,
        )?;
    } else {
        let mut vm = ShaderVm::new(program, runtime)?;
        vm.set_temporal_aberration_factory_compatibility(
            shaders.is_some_and(|bundle| bundle.provenance.source == "legacy-1x")
                && render_pass.key.as_deref()
                    == Some("filter/temporalAberration:temporalAberration"),
        );
        vm.set_javascript_simplex_corner_compatibility(matches!(
            render_pass.key.as_deref(),
            Some(
                "classicNoisedeck/noise:noise"
                    | "classicNoisedeck/moodscape:moodscape"
                    | "classicNoisedeck/noise3d:noise3d"
                    | "synth/noise:noise"
                    | "synth/curl:curl"
            )
        ));
        vm.set_javascript_pattern_smoothstep_compatibility(
            render_pass.key.as_deref() == Some("synth/pattern:pattern"),
        );
        let mut outputs = ShaderOutputs::new();
        for storage_y in viewport.rows() {
            let shader_y = pass_height - storage_y;
            for x in viewport.columns() {
                bind_pixel(&mut context, x, shader_y - 1, pass_width, pass_height);
                match vm.run_pixel(&context, &mut outputs) {
                    Ok(()) => write_outputs(
                        &outputs,
                        &output_names,
                        &mut surfaces,
                        x,
                        storage_y,
                        pass_width,
                        blend,
                    )?,
                    Err(crate::VmError::Discarded) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    for (attachment, surface) in attachment_names.iter().zip(surfaces.iter_mut()) {
        quantize_texture(
            surface,
            formats.get(attachment).copied().unwrap_or_default(),
        );
    }
    for (attachment, surface) in attachment_names.into_iter().zip(surfaces) {
        resources.insert(attachment, surface);
    }
    Ok(())
}

fn bind_pixel(context: &mut PixelContext, x: u32, shader_y: u32, width: u32, height: u32) {
    let fx = x as f32 + 0.5;
    let fy = shader_y as f32 + 0.5;
    let uv = Value::Vec(vec![fx / width as f32, fy / height as f32]);
    context
        .builtins
        .insert("gl_FragCoord".into(), Value::Vec(vec![fx, fy, 0.0, 1.0]));
    for name in ["v_texCoord", "vTexCoord", "texCoord"] {
        context.varyings.insert(name.into(), uv.clone());
    }
}

/// Seed a pass output from its previous attachment, or from transparent black
/// when the pass clears.
fn pass_backdrop(
    attachment: &str,
    resources: &BTreeMap<String, Surface>,
    width: u32,
    height: u32,
    clears: bool,
) -> Result<Surface, RenderError> {
    if !clears {
        if let Some(surface) = resources
            .get(attachment)
            .filter(|surface| surface.width() == width && surface.height() == height)
        {
            return Ok(surface.clone());
        }
    }
    Ok(Surface::new(width, height)?)
}

/// Write a full-surface fragment result into the pass backdrop, restricted to
/// the pass viewport and blended with the pass blend factors.
fn compose_pass_output(
    output: Surface,
    mut backdrop: Surface,
    viewport: PassViewport,
    blend: Option<PassBlend>,
) -> Result<Surface, RenderError> {
    if (output.width(), output.height()) != (backdrop.width(), backdrop.height()) {
        return Err(RenderError::InvalidGraph {
            message: format!(
                "adapter output is {}x{} for a {}x{} attachment",
                output.width(),
                output.height(),
                backdrop.width(),
                backdrop.height()
            ),
        });
    }
    let width = output.width();
    for storage_y in viewport.rows() {
        for x in viewport.columns() {
            let offset = ((storage_y * width + x) * 4) as usize;
            let data = output.data();
            let source = [
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ];
            let target = &mut backdrop.data_mut()[offset..offset + 4];
            let written = match blend {
                Some(blend) => blend.apply(source, [target[0], target[1], target[2], target[3]]),
                None => source,
            };
            target.copy_from_slice(&written);
        }
    }
    Ok(backdrop)
}

fn write_outputs(
    outputs: &ShaderOutputs,
    output_names: &[String],
    surfaces: &mut [Surface],
    x: u32,
    storage_y: u32,
    width: u32,
    blend: Option<PassBlend>,
) -> Result<(), RenderError> {
    let offset = ((storage_y * width + x) * 4) as usize;
    for (name, surface) in output_names.iter().zip(surfaces) {
        let value = outputs.get(name).ok_or_else(|| RenderError::InvalidGraph {
            message: format!("shader did not write declared output {name:?}"),
        })?;
        let lanes = value.float_lanes()?;
        if lanes.len() != 4 {
            return Err(RenderError::InvalidGraph {
                message: format!("shader output {name:?} is not vec4"),
            });
        }
        let source = [lanes[0], lanes[1], lanes[2], lanes[3]];
        let target = &mut surface.data_mut()[offset..offset + 4];
        let written = match blend {
            Some(blend) => blend.apply(source, [target[0], target[1], target[2], target[3]]),
            None => source,
        };
        target.copy_from_slice(&written);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn render_derivative(
    program: &ProgramIr,
    runtime: Runtime,
    context: &PixelContext,
    output_names: &[String],
    surfaces: &mut [Surface],
    width: u32,
    height: u32,
    viewport: PassViewport,
    blend: Option<PassBlend>,
) -> Result<(), RenderError> {
    let mut lane_cache: BTreeMap<(u32, u32), QuadLogs> = BTreeMap::new();
    for storage_y in viewport.rows() {
        let pixel_y = height - 1 - storage_y;
        for x in viewport.columns() {
            let quad = (x / 2, pixel_y / 2);
            if let std::collections::btree_map::Entry::Vacant(entry) = lane_cache.entry(quad) {
                let mut logs = [const { Vec::new() }; 4];
                for (lane, log) in logs.iter_mut().enumerate() {
                    let lane_x = quad.0 * 2 + (lane as u32 & 1);
                    let lane_y = quad.1 * 2 + (lane as u32 >> 1);
                    let mut lane_context = context.clone();
                    bind_pixel(&mut lane_context, lane_x, lane_y, width, height);
                    let mut lane_runtime = runtime.clone();
                    lane_runtime.set_derivative_mode(DerivativeMode::Record);
                    let mut lane_vm = ShaderVm::new(program, lane_runtime)?;
                    let mut ignored = ShaderOutputs::new();
                    match lane_vm.run_pixel(&lane_context, &mut ignored) {
                        Ok(()) | Err(crate::VmError::Discarded) => {}
                        Err(error) => return Err(error.into()),
                    }
                    *log = lane_vm.runtime_mut().take_derivative_log();
                }
                entry.insert(logs);
            }
            let logs = &lane_cache[&quad];
            let diffs = Runtime::fine_derivatives(logs, (x & 1) as usize, (pixel_y & 1) as usize)?;
            let mut replay_runtime = runtime.clone();
            replay_runtime.set_derivative_replay(diffs);
            let mut vm = ShaderVm::new(program, replay_runtime)?;
            let mut pixel_context = context.clone();
            bind_pixel(&mut pixel_context, x, pixel_y, width, height);
            let mut outputs = ShaderOutputs::new();
            match vm.run_pixel(&pixel_context, &mut outputs) {
                Ok(()) => {
                    write_outputs(&outputs, output_names, surfaces, x, storage_y, width, blend)?
                }
                Err(crate::VmError::Discarded) => {}
                Err(error) => return Err(error.into()),
            }
        }
    }
    Ok(())
}

fn size_component(
    spec: Option<&JsonValue>,
    params: &BTreeMap<String, Value>,
    full: u32,
    resources: &BTreeMap<String, Surface>,
    width: bool,
) -> Result<u32, RenderError> {
    checked_dimension(dimension_number(
        spec,
        params,
        full,
        resources,
        width,
        f64::from(full),
    )?)
}

/// A viewport offset resolves like a dimension, but a missing or unrecognized
/// spec means zero and negative results clamp to zero.
fn offset_component(
    spec: Option<&JsonValue>,
    params: &BTreeMap<String, Value>,
    full: u32,
    resources: &BTreeMap<String, Surface>,
    width: bool,
) -> Result<u32, RenderError> {
    let value = dimension_number(spec, params, full, resources, width, 0.0)?;
    if !value.is_finite() {
        return Ok(0);
    }
    Ok(value.round().max(0.0).min(f64::from(u32::MAX)) as u32)
}

/// Resolve one dimension spec to its raw pixel count, without the rounding and
/// bounds that a texture size and a viewport offset apply differently.
fn dimension_number(
    spec: Option<&JsonValue>,
    params: &BTreeMap<String, Value>,
    full: u32,
    resources: &BTreeMap<String, Surface>,
    width: bool,
    missing: f64,
) -> Result<f64, RenderError> {
    let Some(spec) = spec.filter(|spec| !spec.is_null()) else {
        return Ok(missing);
    };
    if let Some(number) = spec.as_f64() {
        return Ok(number.round());
    }
    if let Some(text) = spec.as_str() {
        if matches!(text, "input" | "screen" | "auto" | "resolution" | "100%") {
            return Ok(f64::from(full));
        }
        if let Some(percent) = text
            .strip_suffix('%')
            .and_then(|text| text.parse::<f64>().ok())
        {
            let computed = f64::from(full) * percent / 100.0;
            if computed.is_finite() {
                return Ok(computed.round());
            }
        }
        return Ok(missing);
    }
    if let Some(object) = spec.as_object() {
        if let Some(name) = object.get("inputOverride").and_then(JsonValue::as_str) {
            if let Some(surface) = resource_surface(resources, name) {
                return Ok(f64::from(if width {
                    surface.width()
                } else {
                    surface.height()
                }));
            }
        }
        if let Some(name) = object.get("param").and_then(JsonValue::as_str) {
            let multiplier = object.get("multiply").and_then(JsonValue::as_f64);
            let exponent = object.get("power").and_then(JsonValue::as_f64);
            let compute = |value: f64| {
                let scaled = value * multiplier.unwrap_or(1.0);
                exponent.map_or(scaled, |power| scaled.powf(power))
            };
            let default = object.get("default").and_then(JsonValue::as_f64);
            let param_default = object.get("paramDefault").and_then(JsonValue::as_f64);
            let uniform = params.get(name).and_then(numeric_value);
            let authored_dimension =
                if uniform.is_some() || multiplier.is_some() || exponent.is_some() {
                    default
                } else {
                    param_default.or(default)
                };
            let computed = uniform
                .filter(|value| value.is_finite())
                .map(compute)
                .filter(|value| value.is_finite())
                .or(authored_dimension)
                .unwrap_or_else(|| compute(param_default.unwrap_or(64.0)));
            return Ok(if computed.is_finite() {
                computed.round()
            } else {
                missing
            });
        }
        if let Some(name) = object.get("screenDivide").and_then(JsonValue::as_str) {
            let usable_divisor = |value: &f64| value.is_finite() && *value > 0.0;
            let divisor = params
                .get(name)
                .and_then(numeric_value)
                .filter(usable_divisor)
                .or_else(|| {
                    object
                        .get("default")
                        .and_then(JsonValue::as_f64)
                        .filter(usable_divisor)
                })
                .unwrap_or(1.0)
                .max(1.0);
            return Ok((f64::from(full) / divisor).ceil());
        }
        if let Some(scale) = object.get("scale") {
            let mut computed = scale
                .as_f64()
                .map(|scale| f64::from(full) * scale)
                .filter(|value| value.is_finite())
                .unwrap_or(f64::from(full))
                .floor();
            if let Some(clamp) = object.get("clamp") {
                if let Some(min) = clamp.get("min").and_then(JsonValue::as_f64) {
                    computed = computed.max(min);
                }
                if let Some(max) = clamp.get("max").and_then(JsonValue::as_f64) {
                    computed = computed.min(max);
                }
            }
            return Ok(computed.floor());
        }
    }
    Ok(missing)
}

fn checked_dimension(value: f64) -> Result<u32, RenderError> {
    if !value.is_finite() || value > f64::from(u32::MAX) {
        Err(RenderError::InvalidGraph {
            message: format!("invalid texture dimension {value}"),
        })
    } else {
        Ok(value.max(1.0) as u32)
    }
}

fn numeric_value(value: &Value) -> Option<f64> {
    match value {
        Value::Int(value) => Some(f64::from(*value)),
        Value::Uint(value) => Some(f64::from(*value)),
        Value::Float(value) => Some(*value),
        _ => None,
    }
}
fn integer_value(value: &Value) -> Option<i64> {
    numeric_value(value).map(|value| value as i64)
}
fn json_to_value(value: &JsonValue) -> Option<Value> {
    match value {
        JsonValue::Bool(value) => Some(Value::Bool(*value)),
        JsonValue::Number(value) if value.is_i64() => Some(Value::Int(value.as_i64()? as i32)),
        JsonValue::Number(value) => Some(Value::Float(value.as_f64()?)),
        _ => None,
    }
}
