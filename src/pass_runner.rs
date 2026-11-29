use std::collections::BTreeMap;

use serde_json::Value as JsonValue;

use crate::adapters::{execute_fragment_adapter, execute_semantic_fragment_adapter};
use crate::catalog::{ProgramIr, RenderPass};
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

pub use crate::param::{NormalizedParameters, normalize_parameters, resolve_effect_automation};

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
    uniforms
}

const RESERVED_CANONICAL_UNIFORMS: [&str; 12] = [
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

/// Apply metadata aliases without permitting them to replace renderer-owned
/// canonical bindings.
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
        JsonValue::Number(number) => number.as_i64().unwrap_or(1),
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
        size_component(spec.get("width"), params, width, resources, true, 1.0)?,
        size_component(spec.get("height"), params, height, resources, false, 1.0)?,
    ))
}

/// A resolved authored pass viewport: the attachment-pixel box a pass renders.
pub(crate) struct ViewportBox {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Resolves an authored pass viewport to attachment pixels. Authored y=0
/// addresses the bottom row of the presented image; omitted and zero origins
/// resolve to 0. An explicit extent spec resolves against the render canvas
/// (screen-relative, percent, and scale forms follow it), and only an omitted
/// extent falls back to the attachment's own dimension, like the CPU's
/// `passViewportBox` (which resolves dimensions with no resources bound).
pub(crate) fn pass_viewport_box(
    render_pass: &RenderPass,
    params: &BTreeMap<String, Value>,
    pass_width: u32,
    pass_height: u32,
    render_width: u32,
    render_height: u32,
) -> Result<Option<ViewportBox>, RenderError> {
    let Some(spec) = render_pass
        .execution
        .get("viewport")
        .filter(|value| value.is_object())
    else {
        return Ok(None);
    };
    // The CPU resolves the box without resources, so an `inputOverride` form
    // cannot resolve there and falls through to the remaining forms.
    let no_resources = BTreeMap::new();
    let origin = |key: &str, canvas: u32, width_axis: bool| match spec.get(key) {
        Some(value) if !value.is_null() => {
            size_component(Some(value), params, canvas, &no_resources, width_axis, 0.0)
        }
        // A null or omitted origin resolves to 0.
        _ => Ok(0),
    };
    let extent = |short: &str, long: &str, canvas: u32, own: u32, width_axis: bool| match spec
        .get(short)
        .or_else(|| spec.get(long))
    {
        Some(value) if !value.is_null() => {
            size_component(Some(value), params, canvas, &no_resources, width_axis, 1.0)
        }
        Some(_) => Err(RenderError::InvalidGraph {
            message: format!(
                "pass {:?} viewport extent {short:?} must not be null",
                render_pass.name
            ),
        }),
        None => Ok(own),
    };
    Ok(Some(ViewportBox {
        x: origin("x", render_width, true)?,
        y: origin("y", render_height, false)?,
        w: extent("w", "width", render_width, pass_width, true)?,
        h: extent("h", "height", render_height, pass_height, false)?,
    }))
}

/// A pass declaring `clear` starts its attachments transparent black, matching
/// the render-pass colour loadOp.
pub(crate) fn pass_declares_clear(render_pass: &RenderPass) -> bool {
    match render_pass.execution.get("clear") {
        None | Some(JsonValue::Null) | Some(JsonValue::Bool(false)) => false,
        Some(JsonValue::Bool(true)) => true,
        Some(JsonValue::Number(value)) => value.as_f64().map(|v| v != 0.0).unwrap_or(false),
        // JavaScript truthiness: any other authored value clears.
        Some(_) => true,
    }
}

/// Restores an attachment's backdrop before a boxed pass: transparent black
/// when the pass declares clear, otherwise the previous content when it still
/// matches the attachment's extent, else transparent black.
pub(crate) fn restore_pass_backdrop(
    clear: bool,
    surface: &mut Surface,
    previous: Option<&Surface>,
) {
    if clear {
        surface.data_mut().fill(0.0);
    } else if let Some(previous) = previous.filter(|prev| prev.data().len() == surface.data().len())
    {
        surface.data_mut().copy_from_slice(previous.data());
    } else {
        surface.data_mut().fill(0.0);
    }
}

/// A single-output kernel uses the first attachment in the authored declaration.
pub(crate) fn first_output(pass: &RenderPass) -> Option<&String> {
    pass.execution
        .get("outputOrder")
        .and_then(JsonValue::as_array)
        .and_then(|order| order.first())
        .and_then(JsonValue::as_str)
        .and_then(|name| pass.outputs.get(name))
        .or_else(|| pass.outputs.values().next())
}

fn blend_factor(value: Option<&JsonValue>) -> u64 {
    if let Some(code) = value.and_then(JsonValue::as_u64) {
        return code;
    }
    match value
        .and_then(JsonValue::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase()
        .replace('_', "-")
        .as_str()
    {
        "zero" => 0,
        "src" | "src-color" => 0x300,
        "one-minus-src" | "one-minus-src-color" => 0x301,
        "src-alpha" => 0x302,
        "one-minus-src-alpha" => 0x303,
        "dst-alpha" => 0x304,
        "one-minus-dst-alpha" => 0x305,
        "dst" | "dst-color" => 0x306,
        "one-minus-dst" | "one-minus-dst-color" => 0x307,
        _ => 1,
    }
}

fn blend_weight(factor: u64, src: f64, dst: f64, src_alpha: f64, dst_alpha: f64) -> f64 {
    match factor {
        0 => 0.,
        0x300 => src,
        0x301 => 1. - src,
        0x302 => src_alpha,
        0x303 => 1. - src_alpha,
        0x304 => dst_alpha,
        0x305 => 1. - dst_alpha,
        0x306 => dst,
        0x307 => 1. - dst,
        _ => 1.,
    }
}

fn finish_attachment(
    surface: &mut Surface,
    previous: Option<&Surface>,
    blend: Option<&JsonValue>,
    format: TextureFormat,
) {
    if let Some(blend) =
        blend.filter(|value| !matches!(value, JsonValue::Null | JsonValue::Bool(false)))
    {
        let src_factor = blend_factor(blend.get(0));
        let dst_factor = blend_factor(blend.get(1));
        let backdrop = previous
            .filter(|prev| prev.width() == surface.width() && prev.height() == surface.height());
        for (index, pixel) in surface.data_mut().chunks_exact_mut(4).enumerate() {
            let dst = backdrop.map_or(&[0.; 4][..], |surface| {
                &surface.data()[index * 4..index * 4 + 4]
            });
            let src_alpha = f64::from(pixel[3]);
            let dst_alpha = f64::from(dst[3]);
            for (channel, &dst) in pixel.iter_mut().zip(dst) {
                let src = f64::from(*channel);
                let dst = f64::from(dst);
                *channel = (src * blend_weight(src_factor, src, dst, src_alpha, dst_alpha)
                    + dst * blend_weight(dst_factor, src, dst, src_alpha, dst_alpha))
                    as f32;
            }
        }
    }
    quantize_texture(surface, format);
}

pub(crate) fn uses_mrt(program: &ProgramIr, pass: &RenderPass, graph: bool) -> bool {
    program.outputs.len() > 1
        && (!graph
            || pass
                .execution
                .get("drawBuffers")
                .and_then(JsonValue::as_u64)
                .unwrap_or(1)
                >= 2)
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
    execute_pass_with_bindings(
        program,
        render_pass,
        uniforms,
        resources,
        width,
        height,
        formats,
        external_sampler,
        derivatives,
        &BTreeMap::new(),
        false,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_pass_with_bindings(
    program: &ProgramIr,
    render_pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &mut BTreeMap<String, Surface>,
    width: u32,
    height: u32,
    formats: &BTreeMap<String, TextureFormat>,
    external_sampler: Option<&str>,
    derivatives: bool,
    declared_dimensions: &BTreeMap<String, (u32, u32)>,
    graph: bool,
) -> Result<(), RenderError> {
    if render_pass.outputs.is_empty()
        || (!graph
            && program.outputs.len() != 1
            && program.outputs.len() != render_pass.outputs.len())
    {
        return Err(RenderError::InvalidGraph {
            message: format!(
                "pass {:?} maps {} attachments from {} shader outputs",
                render_pass.name,
                render_pass.outputs.len(),
                program.outputs.len()
            ),
        });
    }
    let output_names = if !graph || uses_mrt(program, render_pass, graph) {
        program.outputs.clone()
    } else {
        program.outputs.first().cloned().into_iter().collect()
    };
    let attachment_names =
        if output_names.len() == 1 {
            vec![first_output(render_pass).unwrap().clone()]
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
    let fallback_dimensions = (width, height);
    let destination_dimensions = attachment_names
        .iter()
        .map(|name| {
            // The CPU sizes each write from its declared texture spec, then a
            // bound output keeps its own extent; an authored viewport never
            // sizes an attachment.
            let dimensions = declared_dimensions
                .get(name)
                .copied()
                .or_else(|| {
                    resources
                        .get(name)
                        .map(|surface| (surface.width(), surface.height()))
                })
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
    let viewport = pass_viewport_box(
        render_pass,
        uniforms,
        pass_width,
        pass_height,
        width,
        height,
    )?;
    if let Some(key) = &render_pass.key {
        let adapted = execute_semantic_fragment_adapter(
            key,
            render_pass,
            uniforms,
            resources,
            pass_width,
            pass_height,
        )?
        .or(execute_fragment_adapter(
            key,
            render_pass,
            uniforms,
            resources,
            pass_width,
            pass_height,
        )?);
        if let Some((attachment, mut surface)) = adapted {
            finish_attachment(
                &mut surface,
                resources.get(&attachment),
                render_pass.execution.get("blend"),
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
        if !graph {
            surface.set_filter_mode(if external_sampler == Some(uniform.name.as_str()) {
                FilterMode::Linear
            } else {
                FilterMode::Nearest
            });
        }
        let sampler = runtime.add_texture(surface);
        context.uniforms.insert(uniform.name.clone(), sampler);
    }

    let mut surfaces = output_names
        .iter()
        .map(|_| Surface::new(pass_width, pass_height))
        .collect::<Result<Vec<_>, _>>()?;
    if viewport.is_some() {
        // A boxed pass renders over its restored backdrop: transparent black
        // when the pass declares clear, otherwise the previous content.
        let clear = pass_declares_clear(render_pass);
        for (attachment, surface) in attachment_names.iter().zip(surfaces.iter_mut()) {
            restore_pass_backdrop(clear, surface, resources.get(attachment));
        }
    }
    // Authored y=0 addresses the bottom presented row, so a box {x, y, w, h}
    // covers storage rows height-y-h .. height-y and columns x..x+w, clamped
    // to the attachment; everything outside keeps the restored backdrop.
    let (row_start, row_end, col_start, col_end) = match &viewport {
        Some(boxed) => {
            let (full_width, full_height) = (i64::from(pass_width), i64::from(pass_height));
            let (x, y, w, h) = (
                i64::from(boxed.x),
                i64::from(boxed.y),
                i64::from(boxed.w),
                i64::from(boxed.h),
            );
            (
                (full_height - y - h).max(0),
                (full_height - y).min(full_height),
                x.max(0),
                (x + w).min(full_width),
            )
        }
        None => (0, i64::from(pass_height), 0, i64::from(pass_width)),
    };
    let storage_rows = (row_start.max(0) as u32)..(row_end.max(row_start) as u32);
    let storage_columns = (col_start.max(0) as u32)..(col_end.max(col_start) as u32);
    if derivatives {
        render_derivative(
            program,
            runtime,
            &context,
            &output_names,
            &mut surfaces,
            pass_width,
            pass_height,
            storage_rows.clone(),
            storage_columns.clone(),
        )?;
    } else {
        let mut vm = ShaderVm::new(program, runtime)?;
        vm.set_temporal_aberration_factory_compatibility(
            render_pass.key.as_deref() == Some("filter/temporalAberration:temporalAberration"),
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
        for storage_y in storage_rows.clone() {
            let shader_y = pass_height - storage_y;
            for x in storage_columns.clone() {
                bind_pixel(&mut context, x, shader_y - 1, pass_width, pass_height);
                match vm.run_pixel(&context, &mut outputs) {
                    Ok(()) => write_outputs(
                        &outputs,
                        &output_names,
                        &mut surfaces,
                        x,
                        storage_y,
                        pass_width,
                    )?,
                    Err(crate::VmError::Discarded) => {}
                    Err(error) => return Err(error.into()),
                }
            }
        }
    }
    for (attachment, surface) in attachment_names.iter().zip(surfaces.iter_mut()) {
        finish_attachment(
            surface,
            resources.get(attachment),
            render_pass.execution.get("blend"),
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

fn write_outputs(
    outputs: &ShaderOutputs,
    output_names: &[String],
    surfaces: &mut [Surface],
    x: u32,
    storage_y: u32,
    width: u32,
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
        surface.data_mut()[offset..offset + 4].copy_from_slice(lanes);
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
    storage_rows: std::ops::Range<u32>,
    storage_columns: std::ops::Range<u32>,
) -> Result<(), RenderError> {
    let mut lane_cache: BTreeMap<(u32, u32), QuadLogs> = BTreeMap::new();
    for storage_y in storage_rows {
        let pixel_y = height - 1 - storage_y;
        for x in storage_columns.clone() {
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
                Ok(()) => write_outputs(&outputs, output_names, surfaces, x, storage_y, width)?,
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
    min: f64,
) -> Result<u32, RenderError> {
    let Some(spec) = spec else { return Ok(full) };
    if let Some(number) = spec.as_f64() {
        return checked_dimension(number.round(), min);
    }
    if let Some(text) = spec.as_str() {
        if matches!(text, "input" | "screen" | "auto" | "resolution" | "100%") {
            return Ok(full);
        }
        if let Some(percent) = text.strip_suffix('%') {
            let percent = percent
                .parse::<f64>()
                .map_err(|_| RenderError::InvalidGraph {
                    message: format!("invalid percentage dimension {text:?}"),
                })?;
            return checked_dimension((f64::from(full) * percent / 100.0).round(), min);
        }
        return Ok(full);
    }
    if let Some(object) = spec.as_object() {
        if let Some(name) = object.get("inputOverride").and_then(JsonValue::as_str) {
            if let Some(surface) = resource_surface(resources, name) {
                return Ok(if width {
                    surface.width()
                } else {
                    surface.height()
                });
            }
        }
        if let Some(name) = object.get("param").and_then(JsonValue::as_str) {
            let mut value = params
                .get(name)
                .and_then(numeric_value)
                .or_else(|| object.get("paramDefault").and_then(JsonValue::as_f64))
                .or_else(|| object.get("default").and_then(JsonValue::as_f64))
                .unwrap_or(f64::from(full));
            if let Some(power) = object.get("power").and_then(JsonValue::as_f64) {
                value = value.powf(power);
            }
            return checked_dimension(value.round(), min);
        }
        if let Some(name) = object.get("screenDivide").and_then(JsonValue::as_str) {
            let divisor = params
                .get(name)
                .and_then(numeric_value)
                .or_else(|| object.get("default").and_then(JsonValue::as_f64))
                .unwrap_or(1.0)
                .max(1.0);
            return checked_dimension((f64::from(full) / divisor).ceil(), min);
        }
        if let Some(scale) = object.get("scale").and_then(JsonValue::as_f64) {
            let mut computed = (f64::from(full) * scale).floor();
            if let Some(clamp) = object.get("clamp") {
                if let Some(low) = clamp.get("min").and_then(JsonValue::as_f64) {
                    computed = computed.max(low);
                }
                if let Some(high) = clamp.get("max").and_then(JsonValue::as_f64) {
                    computed = computed.min(high);
                }
            }
            return checked_dimension(computed, min);
        }
    }
    Ok(full)
}

fn checked_dimension(value: f64, min: f64) -> Result<u32, RenderError> {
    if !value.is_finite() || value > f64::from(u32::MAX) {
        Err(RenderError::InvalidGraph {
            message: format!("invalid texture dimension {value}"),
        })
    } else {
        Ok(value.max(min) as u32)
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
pub(crate) fn json_to_value(value: &JsonValue) -> Option<Value> {
    match value {
        JsonValue::Bool(value) => Some(Value::Bool(*value)),
        JsonValue::Number(value) if value.is_i64() => Some(Value::Int(value.as_i64()? as i32)),
        JsonValue::Number(value) => Some(Value::Float(value.as_f64()?)),
        _ => None,
    }
}
