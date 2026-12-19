#![allow(
    clippy::approx_constant,
    clippy::excessive_precision,
    clippy::needless_range_loop
)]

use std::collections::BTreeMap;

use crate::catalog::RenderPass;
use crate::external_input::{MeshData, empty_mesh_data};
use crate::texture_format::truncate_to_binary16;
use crate::{
    FilterMode, RenderError, Surface, TextureFormat, Value, quantize_texture, sample_bilinear,
    sample_nearest,
};

pub const DRAW_OP_KEYS: [&str; 8] = [
    "filter/wormhole:deposit",
    "filter3d/flow3d:deposit",
    "points/dla:depositGrid",
    "points/lenia:deposit",
    "points/physarum:deposit",
    "render/meshRender:render",
    "render/pointsBillboardRender:deposit",
    "render/pointsRender:deposit",
];

#[must_use]
pub const fn draw_op_keys() -> [&'static str; 8] {
    DRAW_OP_KEYS
}

#[must_use]
pub fn is_draw_pass(pass: &RenderPass) -> bool {
    matches!(
        pass.execution
            .get("drawMode")
            .and_then(serde_json::Value::as_str),
        Some("points" | "billboards" | "triangles")
    )
}

pub const MESH_DEPTH_TARGET_LIMIT: usize = 4;

#[derive(Default)]
pub struct MeshDepthTargets {
    targets: Vec<((u32, u32), Vec<f32>)>,
}

impl MeshDepthTargets {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    pub fn clear(&mut self) {
        self.targets.clear();
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.targets.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.targets.is_empty()
    }

    fn take(&mut self, width: u32, height: u32, clear: bool) -> Vec<f32> {
        let size = (width, height);
        if let Some(index) = self.targets.iter().position(|(key, _)| *key == size) {
            let (_, depth) = self.targets.remove(index);
            if !clear {
                self.targets.push((size, depth));
                return self.targets.pop().expect("the reused target is present").1;
            }
        }
        vec![1.0_f32; (width * height) as usize]
    }

    fn put(&mut self, width: u32, height: u32, depth: Vec<f32>) {
        let size = (width, height);
        self.targets.retain(|(key, _)| *key != size);
        self.targets.push((size, depth));
        while self.targets.len() > MESH_DEPTH_TARGET_LIMIT {
            self.targets.remove(0);
        }
    }
}

fn mesh_depth_clears(pass: &RenderPass) -> bool {
    !matches!(
        pass.execution.get("clear"),
        Some(serde_json::Value::Bool(false))
    )
}

fn scalar(uniforms: &BTreeMap<String, Value>, name: &str) -> Result<f32, RenderError> {
    match uniforms.get(name) {
        Some(Value::Float(value)) => Ok(*value as f32),
        Some(Value::Int(value)) => Ok(*value as f32),
        Some(Value::Uint(value)) => Ok(*value as f32),
        value => Err(RenderError::InvalidGraph {
            message: format!("draw uniform {name:?} is not scalar: {value:?}"),
        }),
    }
}

fn integer(uniforms: &BTreeMap<String, Value>, name: &str) -> Result<i32, RenderError> {
    Ok(scalar(uniforms, name)? as i32)
}

/// Like `scalar`, but a missing uniform yields `default` instead of an
/// error -- for uniforms a caller (e.g. pointsRender's `deposit` pass) may
/// not always wire in.
fn scalar_or(
    uniforms: &BTreeMap<String, Value>,
    name: &str,
    default: f32,
) -> Result<f32, RenderError> {
    if uniforms.contains_key(name) {
        scalar(uniforms, name)
    } else {
        Ok(default)
    }
}

fn input<'a>(
    pass: &RenderPass,
    resources: &'a BTreeMap<String, Surface>,
    name: &str,
) -> Result<&'a Surface, RenderError> {
    let attachment = pass
        .inputs
        .get(name)
        .ok_or_else(|| RenderError::InvalidGraph {
            message: format!(
                "draw pass {:?} has no input binding for {name:?}",
                pass.name
            ),
        })?;
    resources
        .get(attachment)
        .ok_or_else(|| RenderError::InvalidGraph {
            message: format!(
                "draw pass {:?} is missing input resource {attachment:?}",
                pass.name
            ),
        })
}

#[must_use]
pub fn texel_fetch_agent(surface: &Surface, sx: i32, sy: i32) -> [f32; 4] {
    let x = sx.clamp(0, surface.width() as i32 - 1) as usize;
    let shader_y = sy.clamp(0, surface.height() as i32 - 1) as usize;
    let storage_y = surface.height() as usize - 1 - shader_y;
    let offset = (storage_y * surface.width() as usize + x) * 4;
    let data = surface.data();
    [
        data[offset],
        data[offset + 1],
        data[offset + 2],
        data[offset + 3],
    ]
}

#[must_use]
pub fn scatter_point_pixel(
    clip_x: f32,
    clip_y: f32,
    clip_w: f32,
    destination_width: u32,
    destination_height: u32,
) -> Option<usize> {
    if clip_w <= 0.0 {
        return None;
    }
    let ndc_x = clip_x / clip_w;
    let ndc_y = clip_y / clip_w;
    let gl_col = ((ndc_x * 0.5 + 0.5) * destination_width as f32).floor();
    let gl_row = ((ndc_y * 0.5 + 0.5) * destination_height as f32).floor();
    if !gl_col.is_finite() || !gl_row.is_finite() {
        return None;
    }
    let gl_col = gl_col as i64;
    let gl_row = gl_row as i64;
    if gl_col < 0
        || gl_row < 0
        || gl_col >= i64::from(destination_width)
        || gl_row >= i64::from(destination_height)
    {
        return None;
    }
    let storage_row = i64::from(destination_height) - 1 - gl_row;
    Some(((storage_row * i64::from(destination_width) + gl_col) * 4) as usize)
}

/// Port of deposit.wgsl's vertex-stage world->clip projection, shared by
/// pointsRender and pointsBillboardRender. Returns
/// `[clip_x, clip_y, camera_depth, camera_distance, projected_scale]`, or
/// `None` if the point is behind the near plane in perspective view
/// (viewMode 2) -- the caller must cull on `None` the same way the reference
/// culls before emitting a vertex. `camera_depth`/`camera_distance`/
/// `projected_scale` are only meaningful when viewMode != 0 (ortho/
/// perspective); flat view returns the reference's fixed camera_depth=80,
/// camera_distance=0, projected_scale=1.
///
/// Y orientation: this function has never flipped Y in any mode (unlike the
/// WGSL reference, which flips clip_y explicitly) -- some other stage of this
/// port's pipeline already compensates. Preserved into the new perspective
/// branch for consistency with flat/ortho rather than matching the WGSL
/// literally and risking a double-flip regression.
pub fn compute_clip_center(
    x: f32,
    y: f32,
    z: f32,
    uniforms: &BTreeMap<String, Value>,
    dest_width: u32,
    dest_height: u32,
) -> Result<Option<[f32; 5]>, RenderError> {
    let view_mode = integer(uniforms, "viewMode")?;
    if view_mode == 0 {
        return Ok(Some([x * 2.0 - 1.0, y * 2.0 - 1.0, 80.0, 0.0, 1.0]));
    }
    let is_2d =
        view_mode == 1 && z.abs() < 1.0 && (0.0..=1.0).contains(&x) && (0.0..=1.0).contains(&y);
    let (mut px, mut py, mut pz) = (x, y, z);
    if is_2d {
        px -= 0.5;
        py -= 0.5;
        pz = 0.0;
    }
    let rotate_x = scalar(uniforms, "rotateX")?;
    let (cos_x, sin_x) = (rotate_x.cos(), rotate_x.sin());
    let (x1, y1, z1) = (px, py * cos_x - pz * sin_x, py * sin_x + pz * cos_x);
    let rotate_y = scalar(uniforms, "rotateY")?;
    let (cos_y, sin_y) = (rotate_y.cos(), rotate_y.sin());
    let (x2, y2, z2) = (x1 * cos_y + z1 * sin_y, y1, -x1 * sin_y + z1 * cos_y);
    let rotate_z = scalar(uniforms, "rotateZ")?;
    let (cos_z, sin_z) = (rotate_z.cos(), rotate_z.sin());
    let fx = x2 * cos_z - y2 * sin_z + scalar(uniforms, "posX")?;
    let fy = x2 * sin_z + y2 * cos_z + scalar(uniforms, "posY")?;
    let fz = z2 + scalar_or(uniforms, "posZ", 0.0)?;
    let camera_depth = 80.0 - fz;
    let camera_distance = (fx * fx + fy * fy + camera_depth * camera_depth).sqrt();
    let scale = scalar(uniforms, "viewScale")?;
    if view_mode == 2 {
        if camera_depth <= 0.1 {
            return Ok(None);
        }
        let field_of_view = scalar_or(uniforms, "fieldOfView", 60.0)?.clamp(10.0, 150.0);
        let focal_length = 1.0 / (field_of_view * 0.00872664626).tan();
        let mut clip_x = fx * focal_length * scale / camera_depth;
        if dest_width != 0 {
            clip_x *= dest_height as f32 / dest_width as f32;
        }
        let clip_y = fy * focal_length * scale / camera_depth;
        let projected_scale = 80.0 * focal_length * scale / (1.732050808 * camera_depth);
        return Ok(Some([
            clip_x,
            clip_y,
            camera_depth,
            camera_distance,
            projected_scale,
        ]));
    }
    let [clip_x, clip_y] = if is_2d {
        [fx * 3.5 * scale, fy * 3.5 * scale]
    } else {
        [fx / 40.0 * scale, fy / 40.0 * scale]
    };
    Ok(Some([clip_x, clip_y, camera_depth, camera_distance, 1.0]))
}

#[allow(clippy::too_many_arguments)]
pub fn execute_draw_pass(
    key: &str,
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &mut BTreeMap<String, Surface>,
    width: u32,
    height: u32,
    formats: &BTreeMap<String, TextureFormat>,
) -> Result<usize, RenderError> {
    execute_draw_pass_with(
        key,
        pass,
        uniforms,
        resources,
        width,
        height,
        formats,
        &crate::external_input::ExternalInputs::default(),
    )
}

/// [`execute_draw_pass`] with the render's external inputs (reactive MIDI/audio
/// state and packed mesh data); the deposit adapters ignore them, the mesh
/// triangles adapter consumes them.
#[allow(clippy::too_many_arguments)]
pub fn execute_draw_pass_with(
    key: &str,
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &mut BTreeMap<String, Surface>,
    width: u32,
    height: u32,
    formats: &BTreeMap<String, TextureFormat>,
    external_inputs: &crate::external_input::ExternalInputs,
) -> Result<usize, RenderError> {
    execute_draw_pass_at_size(
        key,
        pass,
        uniforms,
        resources,
        width,
        height,
        formats,
        external_inputs,
        None,
        false,
        None,
    )
}

#[allow(clippy::too_many_arguments)]
pub fn execute_draw_pass_with_depth(
    key: &str,
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &mut BTreeMap<String, Surface>,
    width: u32,
    height: u32,
    formats: &BTreeMap<String, TextureFormat>,
    external_inputs: &crate::external_input::ExternalInputs,
    depth_targets: &mut MeshDepthTargets,
) -> Result<usize, RenderError> {
    execute_draw_pass_at_size(
        key,
        pass,
        uniforms,
        resources,
        width,
        height,
        formats,
        external_inputs,
        None,
        false,
        Some(depth_targets),
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn execute_draw_pass_at_size(
    key: &str,
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &mut BTreeMap<String, Surface>,
    width: u32,
    height: u32,
    formats: &BTreeMap<String, TextureFormat>,
    external_inputs: &crate::external_input::ExternalInputs,
    declared_dimensions: Option<(u32, u32)>,
    graph_attachment: bool,
    depth_targets: Option<&mut MeshDepthTargets>,
) -> Result<usize, RenderError> {
    if !DRAW_OP_KEYS.contains(&key) {
        return Err(RenderError::MissingDrawOp {
            key: key.into(),
            pass: pass.name.clone(),
        });
    }
    let attachment = crate::pass_runner::first_output(pass)
        .cloned()
        .ok_or_else(|| RenderError::InvalidGraph {
            message: format!("draw pass {:?} has no output", pass.name),
        })?;
    // The CPU sizes each draw from its declared texture spec, then a bound
    // output keeps its own extent; an authored viewport never sizes a target.
    let (pass_width, pass_height) = declared_dimensions
        .or_else(|| {
            resources
                .get(&attachment)
                .map(|surface| (surface.width(), surface.height()))
        })
        .unwrap_or((width, height));
    let previous = resources
        .get(&attachment)
        .filter(|surface| surface.width() == pass_width && surface.height() == pass_height);
    // A pass declaring `clear` starts its attachment transparent black, like
    // the render-pass colour loadOp; otherwise the previous pixels persist.
    let clear = crate::pass_runner::pass_declares_clear(pass);
    let mut destination = match previous {
        // A graph draw starts a new attachment and preserves its previous pixels.
        // The replacement receives its own texture identity and sampler.
        Some(surface) if graph_attachment && !clear => {
            Surface::from_f32(pass_width, pass_height, surface.data().to_vec())?
        }
        Some(surface) if !clear => surface.clone(),
        _ => Surface::new(pass_width, pass_height)?,
    };
    let pixels = match key {
        "filter/wormhole:deposit" => wormhole(pass, uniforms, resources, &mut destination)?,
        "filter3d/flow3d:deposit" => flow3d(pass, uniforms, resources, &mut destination)?,
        "points/dla:depositGrid" => dla(pass, uniforms, resources, &mut destination)?,
        "points/lenia:deposit" => lenia(
            pass,
            uniforms,
            resources,
            &mut destination,
            formats.get(&attachment).copied().unwrap_or_default(),
        )?,
        "points/physarum:deposit" => physarum(pass, uniforms, resources, &mut destination)?,
        "render/meshRender:render" => mesh_render_triangles(
            pass,
            uniforms,
            resources,
            external_inputs,
            &mut destination,
            depth_targets,
        )?,
        "render/pointsRender:deposit" => {
            points_render(pass, uniforms, resources, &mut destination)?
        }
        "render/pointsBillboardRender:deposit" => {
            billboard(pass, uniforms, resources, &mut destination)?
        }
        _ => unreachable!(),
    };
    quantize_texture(
        &mut destination,
        formats.get(&attachment).copied().unwrap_or_default(),
    );
    resources.insert(attachment, destination);
    Ok(pixels)
}

fn for_each_agent(
    state: &Surface,
    mut callback: impl FnMut(usize, i32, i32) -> Result<(), RenderError>,
) -> Result<(), RenderError> {
    let width = state.width() as usize;
    for vertex in 0..width * state.height() as usize {
        callback(vertex, (vertex % width) as i32, (vertex / width) as i32)?;
    }
    Ok(())
}

fn dla(
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &BTreeMap<String, Surface>,
    destination: &mut Surface,
) -> Result<usize, RenderError> {
    let xyz = input(pass, resources, "xyzTex")?;
    let vel = input(pass, resources, "velTex")?;
    let rgba = input(pass, resources, "rgbaTex")?;
    let energy = scalar(uniforms, "deposit")? * 0.1;
    let mut pixels = 0;
    for_each_agent(xyz, |_, sx, sy| {
        if texel_fetch_agent(vel, sx, sy)[1] < 0.5 {
            return Ok(());
        }
        let position = texel_fetch_agent(xyz, sx, sy);
        let Some(offset) = scatter_point_pixel(
            position[0] * 2.0 - 1.0,
            position[1] * 2.0 - 1.0,
            1.0,
            destination.width(),
            destination.height(),
        ) else {
            return Ok(());
        };
        let color = texel_fetch_agent(rgba, sx, sy);
        let data = destination.data_mut();
        for channel in 0..3 {
            data[offset + channel] += color[channel] * energy;
        }
        data[offset + 3] += energy;
        pixels += 1;
        Ok(())
    })?;
    Ok(pixels)
}

fn lenia(
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &BTreeMap<String, Surface>,
    destination: &mut Surface,
    format: TextureFormat,
) -> Result<usize, RenderError> {
    let xyz = input(pass, resources, "xyzTex")?;
    let amount = scalar(uniforms, "depositAmount")?;
    // Additive blending writes back to the half-float attachment after every point.
    let half_float_blend = format == TextureFormat::Rgba16f;
    let mut pixels = 0;
    for_each_agent(xyz, |_, sx, sy| {
        let position = texel_fetch_agent(xyz, sx, sy);
        if position[3] < 0.5 {
            return Ok(());
        }
        let Some(offset) = scatter_point_pixel(
            position[0] * 2.0 - 1.0,
            position[1] * 2.0 - 1.0,
            1.0,
            destination.width(),
            destination.height(),
        ) else {
            return Ok(());
        };
        let data = destination.data_mut();
        data[offset] = if half_float_blend {
            truncate_to_binary16(data[offset] + amount)
        } else {
            data[offset] + amount
        };
        data[offset + 3] = if half_float_blend {
            truncate_to_binary16(data[offset + 3] + 1.0)
        } else {
            data[offset + 3] + 1.0
        };
        pixels += 1;
        Ok(())
    })?;
    Ok(pixels)
}

fn physarum(
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &BTreeMap<String, Surface>,
    destination: &mut Surface,
) -> Result<usize, RenderError> {
    let xyz = input(pass, resources, "xyzTex")?;
    let rgba = input(pass, resources, "rgbaTex")?;
    let deposit = scalar(uniforms, "deposit")?;
    let mut pixels = 0;
    for_each_agent(xyz, |_, sx, sy| {
        let position = texel_fetch_agent(xyz, sx, sy);
        if position[3] < 0.5 {
            return Ok(());
        }
        let Some(offset) = scatter_point_pixel(
            position[0] * 2.0 - 1.0,
            position[1] * 2.0 - 1.0,
            1.0,
            destination.width(),
            destination.height(),
        ) else {
            return Ok(());
        };
        let color = texel_fetch_agent(rgba, sx, sy);
        for channel in 0..4 {
            destination.data_mut()[offset + channel] += color[channel] * deposit;
        }
        pixels += 1;
        Ok(())
    })?;
    Ok(pixels)
}

const GOLDEN_RATIO_CONJUGATE: f64 = 0.618033988749895;

fn points_render(
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &BTreeMap<String, Surface>,
    destination: &mut Surface,
) -> Result<usize, RenderError> {
    let xyz = input(pass, resources, "xyzTex")?;
    let rgba = input(pass, resources, "rgbaTex")?;
    let threshold = f64::from(scalar(uniforms, "density")?) / 100.0;
    let mut pixels = 0;
    for_each_agent(xyz, |vertex, sx, sy| {
        // `Math.fround(v * Math.fround(GOLDEN_RATIO_CONJUGATE))`: the cull evaluates in
        // highp-float (binary32) precision upstream, so round the scaled index to f32
        // before the f64 fractional part.
        let random =
            f64::from((vertex as f64 * f64::from(GOLDEN_RATIO_CONJUGATE as f32)) as f32).fract();
        if random > threshold {
            return Ok(());
        }
        let position = texel_fetch_agent(xyz, sx, sy);
        if position[3] < 0.5 {
            return Ok(());
        }
        let Some(
            [
                clip_x,
                clip_y,
                _camera_depth,
                _camera_distance,
                _projected_scale,
            ],
        ) = compute_clip_center(
            position[0],
            position[1],
            position[2],
            uniforms,
            destination.width(),
            destination.height(),
        )?
        else {
            return Ok(());
        };
        let Some(offset) = scatter_point_pixel(
            clip_x,
            clip_y,
            1.0,
            destination.width(),
            destination.height(),
        ) else {
            return Ok(());
        };
        let color = texel_fetch_agent(rgba, sx, sy);
        for channel in 0..4 {
            destination.data_mut()[offset + channel] += color[channel];
        }
        pixels += 1;
        Ok(())
    })?;
    Ok(pixels)
}

fn flow3d(
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &BTreeMap<String, Surface>,
    destination: &mut Surface,
) -> Result<usize, RenderError> {
    let state1 = input(pass, resources, "stateTex1")?;
    let state2 = input(pass, resources, "stateTex2")?;
    let capacity = u64::from(state1.width()) * u64::from(state1.height());
    let max_agents =
        (state1.width().max(state1.height()) as f32 * scalar(uniforms, "density")? * 0.2)
            .trunc()
            .max(0.0) as u64;
    let draw_count = pass
        .execution
        .get("count")
        .and_then(serde_json::Value::as_u64)
        .unwrap_or(capacity);
    let count = draw_count.min(capacity).min(max_agents) as usize;
    let volume_size = integer(uniforms, "volumeSize")?;
    let atlas_height = volume_size * volume_size;
    let mut pixels = 0;
    let state_width = state1.width() as usize;
    for vertex in 0..count {
        let sx = (vertex % state_width) as i32;
        let sy = (vertex / state_width) as i32;
        let position = texel_fetch_agent(state1, sx, sy);
        let color = texel_fetch_agent(state2, sx, sy);
        let atlas_x = position[0];
        let atlas_y = (f64::from(position[1])
            + f64::from(position[2].floor()) * f64::from(volume_size)) as f32;
        // The M4/Metal point rasterizer snaps window positions to 1/256 pixel
        // and assigns an integer boundary to the lower GL pixel. A center within
        // half a subpixel step at the left or bottom edge produces no fragment.
        if atlas_x <= 1.0 / 512.0 || atlas_y <= 1.0 / 512.0 {
            continue;
        }
        let gl_col = ((f64::from(atlas_x) * 256.0).round() / 256.0).ceil() - 1.0;
        let gl_row = ((f64::from(atlas_y) * 256.0).round() / 256.0).ceil() - 1.0;
        if !gl_col.is_finite() || !gl_row.is_finite() {
            continue;
        }
        let gl_col = gl_col as i64;
        let gl_row = gl_row as i64;
        if gl_col < 0
            || gl_row < 0
            || gl_col >= i64::from(volume_size)
            || gl_row >= i64::from(atlas_height)
        {
            continue;
        }
        let offset =
            ((i64::from(atlas_height) - 1 - gl_row) * i64::from(volume_size) + gl_col) as usize * 4;
        let data = destination.data_mut();
        for channel in 0..3 {
            data[offset + channel] += color[channel];
        }
        data[offset + 3] += 1.0;
        pixels += 1;
    }
    Ok(pixels)
}

fn oklab_lightness(red: f32, green: f32, blue: f32) -> f32 {
    let (r, g, b) = (
        red.clamp(0.0, 1.0),
        green.clamp(0.0, 1.0),
        blue.clamp(0.0, 1.0),
    );
    let l = 0.4122214708_f32 * r + 0.5363325363_f32 * g + 0.0514459929_f32 * b;
    let m = 0.2119034982_f32 * r + 0.6806995451_f32 * g + 0.1073969566_f32 * b;
    let s = 0.0883024619_f32 * r + 0.2817188376_f32 * g + 0.6299787005_f32 * b;
    let exponent = 1.0_f32 / 3.0_f32;
    0.2104542553_f32 * l.max(0.0).powf(exponent) + 0.793617785_f32 * m.max(0.0).powf(exponent)
        - 0.0040720468_f32 * s.max(0.0).powf(exponent)
}

fn wrap_repeat(value: i64, size: i64) -> i64 {
    value.rem_euclid(size)
}
fn wrap_mirror(value: i64, size: i64) -> i64 {
    let mirrored = wrap_repeat(value, size * 2);
    size - 1 - (mirrored - size + 1).abs()
}

fn wormhole(
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &BTreeMap<String, Surface>,
    destination: &mut Surface,
) -> Result<usize, RenderError> {
    const TAU: f32 = 6.28318530717959;
    let source = input(pass, resources, "inputTex")?;
    if source.width() != destination.width() || source.height() != destination.height() {
        return Err(RenderError::InvalidGraph {
            message: "wormhole deposit requires matching source and destination dimensions".into(),
        });
    }
    let width = i64::from(source.width());
    let height = i64::from(source.height());
    let kink = scalar(uniforms, "kink")?;
    let stride = 1024.0 * scalar(uniforms, "stride")?;
    let rotation = scalar(uniforms, "rotation")? * std::f32::consts::PI / 180.0;
    let wrap = integer(uniforms, "wrap")?;
    for source_y in 0..height {
        for source_x in 0..width {
            let source_row = height - 1 - source_y;
            let source_offset = ((source_row * width + source_x) * 4) as usize;
            let data = source.data();
            let lightness = oklab_lightness(
                data[source_offset],
                data[source_offset + 1],
                data[source_offset + 2],
            );
            let angle = lightness * TAU * kink + rotation;
            let mut destination_x = (source_x as f32 + (angle.cos() + 1.0) * stride).floor() as i64;
            let mut destination_y = (source_y as f32 + (angle.sin() + 1.0) * stride).floor() as i64;
            if wrap == 0 {
                destination_x = wrap_mirror(destination_x, width);
                destination_y = wrap_mirror(destination_y, height);
            } else if wrap == 2 {
                destination_x = destination_x.clamp(0, width - 1);
                destination_y = destination_y.clamp(0, height - 1);
            } else {
                destination_x = wrap_repeat(destination_x, width);
                destination_y = wrap_repeat(destination_y, height);
            }
            let destination_row = height - 1 - destination_y;
            let destination_offset = ((destination_row * width + destination_x) * 4) as usize;
            let weight = lightness * lightness;
            for channel in 0..3 {
                let value = destination.data()[destination_offset + channel]
                    + data[source_offset + channel] * weight;
                destination.data_mut()[destination_offset + channel] = truncate_to_binary16(value);
            }
        }
    }
    Ok((width * height) as usize)
}

fn hash_uint32(seed_bits: u32) -> u32 {
    let state = seed_bits
        .wrapping_mul(747_796_405)
        .wrapping_add(2_891_336_453);
    let word = ((state >> ((state >> 28) + 4)) ^ state).wrapping_mul(277_803_737);
    (word >> 22) ^ word
}

#[must_use]
pub fn billboard_hash(value: f32, seed: f32) -> f64 {
    f64::from(hash_uint32((value + seed).to_bits())) / 4_294_967_295.0
}

/// `round_mantissa` from deposit.frag / deposit.wgsl: round to a fixed mantissa so both backends
/// feed the blend unit identical texels; the GPU's own fragment rounding differs by a few low bits.
#[must_use]
pub fn round_mantissa(value: f32) -> f32 {
    f32::from_bits(value.to_bits().wrapping_add(0x400) & 0xFFFF_F800)
}

fn smoothstep_f64(edge0: f64, edge1: f64, value: f64) -> f64 {
    let t = ((value - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn signed_distance(shape: i32, mut x: f64, mut y: f64) -> f64 {
    match shape {
        1 => x.hypot(y) - 0.45,
        2 => (x.hypot(y) - 0.35).abs() - 0.08,
        3 => x.abs().max(y.abs()) - 0.4,
        4 => x.abs() + y.abs() - 0.45,
        5 => {
            let radius = 0.25;
            let root_three = 1.732050808;
            x = x.abs() - radius;
            y = y - 0.04 + radius / root_three;
            if x + root_three * y > 0.0 {
                (x, y) = ((x - root_three * y) / 2.0, (-root_three * x - y) / 2.0);
            }
            x -= x.clamp(-2.0 * radius, 0.0);
            -x.hypot(y) * y.signum()
        }
        _ => {
            let radius = 0.35;
            let radius_factor = 0.4;
            let (k1x, k1y) = (0.809016994375, -0.587785252292);
            let (k2x, k2y) = (-k1x, k1y);
            x = x.abs();
            let amount = (k1x * x + k1y * y).max(0.0);
            x -= 2.0 * amount * k1x;
            y -= 2.0 * amount * k1y;
            let amount = (k2x * x + k2y * y).max(0.0);
            x -= 2.0 * amount * k2x;
            y -= 2.0 * amount * k2y;
            x = x.abs();
            y -= radius;
            let (bax, bay) = (radius_factor * -k1y, radius_factor * k1x - 1.0);
            let h = ((x * bax + y * bay) / (bax * bax + bay * bay)).clamp(0.0, radius);
            (x - bax * h).hypot(y - bay * h) * (y * bax - x * bay).signum()
        }
    }
}

#[must_use]
pub fn billboard_shape_alpha(shape: i32, u: f64, v: f64) -> f64 {
    let (x, y) = (u - 0.5, v - 0.5);
    if (1..=6).contains(&shape) {
        1.0 - smoothstep_f64(-0.02, 0.02, signed_distance(shape, x, y))
    } else {
        (-(x * x + y * y) * 8.0).exp()
    }
}

fn premultiplied_blend(pass: &RenderPass) -> bool {
    let Some(blend) = pass
        .execution
        .get("blend")
        .and_then(serde_json::Value::as_array)
    else {
        return false;
    };
    blend.len() >= 2
        && blend[0]
            .as_str()
            .is_some_and(|value| value.eq_ignore_ascii_case("ONE"))
        && blend[1]
            .as_str()
            .is_some_and(|value| value.eq_ignore_ascii_case("ONE_MINUS_SRC_ALPHA"))
}

fn billboard_fragment(
    shape: i32,
    sprite: &Surface,
    u: f64,
    v: f64,
    color: [f32; 4],
    opacity: f64,
) -> [f32; 4] {
    let mut source = [0.0; 4];
    if shape == 0 {
        let sample = if sprite.filter_mode() == FilterMode::Linear {
            sample_bilinear(sprite, u as f32, v as f32)
        } else {
            sample_nearest(sprite, u as f32, v as f32)
        };
        for channel in 0..4 {
            source[channel] =
                (f64::from(sample[channel]) * f64::from(color[channel]) * opacity) as f32;
        }
    } else {
        let alpha = billboard_shape_alpha(shape, u, v);
        for channel in 0..4 {
            source[channel] = (f64::from(color[channel]) * alpha * opacity) as f32;
        }
    }
    source
}

fn billboard_blur_weight(u: f64, v: f64, center_u: f64, center_v: f64, expansion: f64) -> f64 {
    let x = (u - center_u) / expansion;
    let y = (v - center_v) / expansion;
    let distance_squared = x * x + y * y;
    let gaussian = (-distance_squared / 0.0648).exp()
        * (1.0 - smoothstep_f64(0.45, 0.5, distance_squared.sqrt()));
    gaussian / (0.19724318 * expansion * expansion)
}

fn billboard_blurred_fragment(
    shape: i32,
    sprite: &Surface,
    sprite_mean: &Surface,
    uv: [f64; 2],
    color: [f32; 4],
    opacity: f64,
    blur_radius: f64,
) -> [f32; 4] {
    let [u, v] = uv;
    let expansion = (1.0 + 2.0 * blur_radius).max(2.2516403);
    let mut blurred = [0.0_f64; 4];
    if shape == 0 {
        for y in 0..5 {
            for x in 0..5 {
                let sample = texel_fetch_agent(sprite_mean, x, y);
                let weight =
                    billboard_blur_weight(u, v, f64::from(x) / 4.0, f64::from(y) / 4.0, expansion);
                for channel in 0..4 {
                    blurred[channel] += f64::from(sample[channel]) * weight;
                }
            }
        }
    } else {
        let sample = texel_fetch_agent(sprite_mean, 0, 0);
        let center_v = if shape == 5 { 0.54 } else { 0.5 };
        let weight = billboard_blur_weight(u, v, 0.5, center_v, expansion);
        for channel in 0..4 {
            blurred[channel] = f64::from(sample[channel]) * weight;
        }
    }
    let mut source = [0.0; 4];
    for channel in 0..4 {
        source[channel] = (blurred[channel] * f64::from(color[channel]) * opacity) as f32;
    }
    if blur_radius >= 0.5 {
        return source;
    }
    let sharp = if (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v) {
        billboard_fragment(shape, sprite, u, v, color, opacity)
    } else {
        [0.0; 4]
    };
    let blend = smoothstep_f64(0.0, 0.5, blur_radius);
    for channel in 0..4 {
        source[channel] =
            (f64::from(sharp[channel]) * (1.0 - blend) + f64::from(source[channel]) * blend) as f32;
    }
    source
}

fn billboard(
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &BTreeMap<String, Surface>,
    destination: &mut Surface,
) -> Result<usize, RenderError> {
    const TAU_APPROX: f64 = 6.283185;
    let xyz = input(pass, resources, "xyzTex")?;
    let rgba = input(pass, resources, "rgbaTex")?;
    let sprite = input(pass, resources, "spriteTex")?;
    let view_mode = integer(uniforms, "viewMode")?;
    let blend_mode = scalar_or(uniforms, "blendMode", 0.0)? as i32;
    let blur_layer = scalar_or(uniforms, "blurLayer", 0.0)? as i32;
    let aperture = f64::from(scalar_or(uniforms, "aperture", 0.0)?);
    let focal_distance = f64::from(scalar_or(uniforms, "focalDistance", 80.0)?);
    if blur_layer == 1 && (view_mode == 0 || aperture <= 0.0 || blend_mode != 0) {
        return Ok(0);
    }
    let order = if blend_mode == 1 && view_mode != 0 {
        Some(input(pass, resources, "orderTex")?)
    } else {
        None
    };
    let sprite_mean = if view_mode != 0 && aperture > 0.0 {
        Some(input(pass, resources, "spriteMeanTex")?)
    } else {
        None
    };
    let threshold = f64::from(scalar(uniforms, "density")?) / 100.0;
    let shape = integer(uniforms, "shapeMode")?;
    let opacity = f64::from(scalar(uniforms, "depositOpacity")?) / 100.0;
    let seed = scalar(uniforms, "seed")?;
    let size_variation = f64::from(scalar(uniforms, "sizeVariation")?) / 100.0;
    let rotation_variation = f64::from(scalar(uniforms, "rotationVar")?) / 100.0;
    let point_size = f64::from(scalar(uniforms, "pointSize")?);
    let premultiplied = premultiplied_blend(pass);
    let (destination_width, destination_height) = (destination.width(), destination.height());
    let mut pixels = 0;
    for_each_agent(xyz, |vertex, order_sx, order_sy| {
        let particle_id = order.map_or(vertex, |texture| {
            texel_fetch_agent(texture, order_sx, order_sy)[1] as usize
        });
        let sx = (particle_id % xyz.width() as usize) as i32;
        let sy = (particle_id / xyz.width() as usize) as i32;
        if (particle_id as f64 * GOLDEN_RATIO_CONJUGATE).fract() > threshold {
            return Ok(());
        }
        let position = texel_fetch_agent(xyz, sx, sy);
        if position[3] < 0.5 {
            return Ok(());
        }
        let mut color = texel_fetch_agent(rgba, sx, sy);
        let Some(
            [
                center_x,
                center_y,
                camera_depth,
                camera_distance,
                projected_scale,
            ],
        ) = compute_clip_center(
            position[0],
            position[1],
            position[2],
            uniforms,
            destination_width,
            destination_height,
        )?
        else {
            return Ok(());
        };
        let center = [center_x, center_y];
        // Distance-based size/brightness fade (viewMode ortho or perspective
        // only; flat mode's fixed camera_distance=0 makes both no-ops).
        let mut size_fade = 1.0;
        let size_distance = f64::from(scalar_or(uniforms, "sizeDistance", 0.0)?);
        if size_distance > 0.0 {
            size_fade = 1.0 - smoothstep_f64(0.0, size_distance, f64::from(camera_distance));
        }
        let brightness_distance = f64::from(scalar_or(uniforms, "brightnessDistance", 0.0)?);
        let mut brightness_fade = 1.0;
        if brightness_distance > 0.0 {
            brightness_fade =
                1.0 - smoothstep_f64(0.0, brightness_distance, f64::from(camera_distance));
        }
        let size_multiplier =
            1.0 - size_variation * (billboard_hash(particle_id as f32, seed) - 0.5);
        let base_size = point_size * size_multiplier * f64::from(projected_scale);
        let blur_pixels = if view_mode == 0 {
            0.0
        } else {
            (aperture * (f64::from(camera_depth) - focal_distance).abs()
                / f64::from(camera_depth).abs().max(0.1))
            .min(32.0)
        };
        let blur_radius = blur_pixels / base_size.max(0.001);
        let support_radius = if blur_pixels > 0.0 {
            blur_radius.max(0.62582015)
        } else {
            0.0
        };
        let support_pixels = if blur_pixels > 0.0 {
            blur_pixels.max(base_size * 0.62582015)
        } else {
            0.0
        };
        let low_weight = if blend_mode == 0 {
            smoothstep_f64(4.0, 8.0, blur_pixels * size_fade)
                * smoothstep_f64(0.5, 1.0, blur_radius)
        } else {
            0.0
        };
        let layer_weight = if blur_layer == 1 {
            low_weight
        } else {
            1.0 - low_weight
        };
        let blur_padding = if blur_pixels > 0.0 {
            if shape == 0 {
                0.5
            } else if shape == 5 {
                0.04
            } else {
                0.0
            }
        } else {
            0.0
        };
        let size = (base_size * (1.0 + 2.0 * blur_padding) + 2.0 * support_pixels) * size_fade;
        if size <= 0.0 || brightness_fade <= 0.0 || layer_weight <= 0.0 {
            return Ok(());
        }
        for channel in 0..4 {
            color[channel] = (f64::from(color[channel]) * brightness_fade * layer_weight) as f32;
        }
        let rotation =
            rotation_variation * billboard_hash(particle_id as f32 + 1234.5, seed) * TAU_APPROX;
        let (cosine, sine) = (rotation.cos(), rotation.sin());
        let half_size = size * 0.5;
        let size_clip_x = half_size * (2.0 / f64::from(destination_width));
        let size_clip_y = half_size * (2.0 / f64::from(destination_height));
        let (mut min_x, mut max_x, mut min_y, mut max_y) = (
            f64::INFINITY,
            f64::NEG_INFINITY,
            f64::INFINITY,
            f64::NEG_INFINITY,
        );
        for (ox, oy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            let rotated_x = ox * cosine - oy * sine;
            let rotated_y = ox * sine + oy * cosine;
            let pixel_x = (f64::from(center[0]) + rotated_x * size_clip_x)
                * 0.5
                * f64::from(destination_width)
                + 0.5 * f64::from(destination_width);
            let pixel_y = (f64::from(center[1]) + rotated_y * size_clip_y)
                * 0.5
                * f64::from(destination_height)
                + 0.5 * f64::from(destination_height);
            min_x = min_x.min(pixel_x);
            max_x = max_x.max(pixel_x);
            min_y = min_y.min(pixel_y);
            max_y = max_y.max(pixel_y);
        }
        let col_start = min_x.floor().max(0.0) as i64;
        let col_end = max_x.ceil().min(f64::from(destination_width - 1)) as i64;
        let row_start = min_y.floor().max(0.0) as i64;
        let row_end = max_y.ceil().min(f64::from(destination_height - 1)) as i64;
        for gl_row in row_start..=row_end {
            let sample_y = ((gl_row as f64 + 0.5) / f64::from(destination_height)) * 2.0 - 1.0;
            let b = (sample_y - f64::from(center[1])) / size_clip_y;
            let storage_row = i64::from(destination_height) - 1 - gl_row;
            for column in col_start..=col_end {
                let sample_x = ((column as f64 + 0.5) / f64::from(destination_width)) * 2.0 - 1.0;
                let a = (sample_x - f64::from(center[0])) / size_clip_x;
                let offset_x = a * cosine + b * sine;
                let offset_y = -a * sine + b * cosine;
                if !(-1.0..=1.0).contains(&offset_x) || !(-1.0..=1.0).contains(&offset_y) {
                    continue;
                }
                let uv_scale = 0.5 + blur_padding + support_radius;
                let (u, v) = (offset_x * uv_scale + 0.5, offset_y * uv_scale + 0.5);
                let source = if view_mode == 0 || blur_radius <= 0.0 {
                    billboard_fragment(shape, sprite, u, v, color, opacity)
                } else {
                    billboard_blurred_fragment(
                        shape,
                        sprite,
                        sprite_mean.expect("blurred billboard requires sprite mean"),
                        [u, v],
                        color,
                        opacity,
                        blur_radius,
                    )
                };
                let source = source.map(round_mantissa);
                let destination_offset =
                    ((storage_row * i64::from(destination_width) + column) * 4) as usize;
                if premultiplied {
                    let inverse_alpha = 1.0 - source[3];
                    for channel in 0..4 {
                        destination.data_mut()[destination_offset + channel] = source[channel]
                            + destination.data()[destination_offset + channel] * inverse_alpha;
                    }
                } else {
                    for channel in 0..4 {
                        destination.data_mut()[destination_offset + channel] += source[channel];
                    }
                }
                pixels += 1;
            }
        }
        Ok(())
    })?;
    Ok(pixels)
}

// ---------------------------------------------------------------------------
// render/meshRender triangle-mesh rasterizer
// ---------------------------------------------------------------------------

// drawArrays consumes complete triples from the raw position buffer. The
// bound position texture controls the extent only for symbolic count modes.
fn mesh_triangle_count(
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &BTreeMap<String, Surface>,
    position_lanes: usize,
) -> usize {
    use serde_json::Value as Json;

    let uniform_count = pass
        .execution
        .get("countUniform")
        .and_then(Json::as_str)
        .and_then(|name| uniforms.get(name))
        .and_then(|value| match value {
            Value::Float(n) => Some(*n),
            Value::Int(n) => Some(f64::from(*n)),
            Value::Uint(n) => Some(f64::from(*n)),
            _ => None,
        })
        .filter(|&n| n > 0.0);
    let count = uniform_count.unwrap_or_else(|| match pass.execution.get("count") {
        Some(Json::Number(n)) => n.as_f64().filter(|&v| v != 0.0).unwrap_or(3.0),
        Some(Json::String(mode)) if matches!(mode.as_str(), "auto" | "input" | "screen") => {
            ["meshPositions", "inputTex"]
                .iter()
                .filter_map(|&name| pass.inputs.get(name).and_then(|key| resources.get(key)))
                .next()
                .map_or(3.0, |s| f64::from(s.width()) * f64::from(s.height()))
        }
        Some(Json::String(n)) if !n.is_empty() => n.trim().parse().unwrap_or(0.0),
        Some(Json::Bool(true)) => 1.0,
        _ => 3.0,
    });
    (count as usize).min(position_lanes / 4) / 3
}

/// CPU triangle-mesh rasterizer for `drawMode: 'triangles'` passes
/// (`render/meshRender`).
///
/// Byte-for-byte port of the the JavaScript CPU port `src/effects/cpu/mesh-render.js`
/// adapter, which follows the upstream draw exactly (shaders/src/runtime/
/// backends/webgl2.js triangle-mesh mode):
///   - drawArrays(TRIANGLES) over one texel per vertex of the mesh positions
///     texture, consecutive texel triples forming a de-indexed triangle soup
///     (`parse_obj` packs exactly that order, so no index buffer exists on
///     either side);
///   - depth test LESS against a depth buffer cleared to 1.0 unless the pass
///     declares clear:false, which keeps the depth an earlier pass stored at the
///     same size, back-face culling with CCW = front, blending disabled;
///   - the vertex stage is `render.vert` (mesh texture fetch, scale/offset,
///     Rz*Ry*Rx rotation in degrees, orthographic projection with viewScale and
///     aspect divide, z mapped to [0, 1] over nearZ -10 / farZ 10) and the
///     fragment stage is `render.frag` (Blinn-Phong diffuse/specular, ambient,
///     Fresnel rim, optional wireframe discard via screen-space normal
///     derivatives, gamma 1/2.2).
///
/// Floating point follows GLSL f32 semantics: every elementary operation is a
/// native f32 computation (the CPU port's `Math.fround` discipline), while the
/// transcendentals (`cos`, `sin`, `pow`, `hypot`, `sqrt`) evaluate in f64 on the
/// f32 operands exactly like JavaScript's `Math.*` and are rounded back to f32.
#[allow(clippy::too_many_lines, clippy::neg_cmp_op_on_partial_ord)]
fn mesh_render_triangles(
    pass: &RenderPass,
    uniforms: &BTreeMap<String, Value>,
    resources: &BTreeMap<String, Surface>,
    external_inputs: &crate::external_input::ExternalInputs,
    destination: &mut Surface,
    mut depth_targets: Option<&mut MeshDepthTargets>,
) -> Result<usize, RenderError> {
    // With no mesh_data, draw the zero mesh upstream samples before an upload.
    let mesh_data: &MeshData = if let Some(mesh_data) = &external_inputs.mesh_data {
        mesh_data
    } else {
        // The zero mesh is constant; a lazily shared instance avoids rebuilding
        // the 256x256 buffers on every pass.
        static EMPTY: std::sync::OnceLock<MeshData> = std::sync::OnceLock::new();
        EMPTY.get_or_init(empty_mesh_data)
    };
    let positions = &mesh_data.position_data;
    let normals = &mesh_data.normal_data;
    let width = destination.width();
    let height = destination.height();
    let aspect = width as f32 / height as f32;
    let wireframe = scalar_or(uniforms, "wireframe", 0.0)? as i32;
    let view = MeshUniforms::from_uniforms(uniforms, aspect, wireframe)?;

    // Per-pixel depth buffer: a clearing pass starts at 1.0 (the reference's
    // depth clear), a pass with clear:false loads the depth the previous pass
    // stored at this size.
    let mut depth = match depth_targets.as_deref_mut() {
        Some(targets) => targets.take(width, height, mesh_depth_clears(pass)),
        None => vec![1.0_f32; (width * height) as usize],
    };
    let mut covered = 0_usize;
    let triangle_count = mesh_triangle_count(pass, uniforms, resources, positions.len());
    for tri in 0..triangle_count {
        let mut verts = [MeshVertex::default(); 3];
        let mut all_invalid = true;
        for (v, vert) in verts.iter_mut().enumerate() {
            let pi = (tri * 3 + v) * 4;
            let pos_w = positions[pi + 3];
            if pos_w != 0.0 {
                all_invalid = false;
            }
            *vert = vertex_stage(
                [positions[pi], positions[pi + 1], positions[pi + 2], pos_w],
                [
                    normals[pi],
                    normals[pi + 1],
                    normals[pi + 2],
                    normals[pi + 3],
                ],
                &view,
                width,
                height,
            );
        }
        if all_invalid {
            continue;
        }
        let [v0, v1, v2] = verts;
        // Signed area in GL window space (y-up); CCW = front face.
        let area = (v1.px - v0.px) * (v2.py - v0.py) - (v2.px - v0.px) * (v1.py - v0.py);
        if !(area > 0.0) {
            continue; // back face or degenerate: culled
        }
        // Analytic screen-space derivatives of the interpolated normal (wireframe).
        let det = v0.px * (v1.py - v2.py) + v1.px * (v2.py - v0.py) + v2.px * (v0.py - v1.py);
        let mut d_fdx_normal = [0.0_f32; 3];
        let mut d_fdy_normal = [0.0_f32; 3];
        if view.wireframe == 1 && det != 0.0 {
            // dFdx(vNormal) and dFdy(vNormal): standard barycentric-gradient
            // numerators with the full determinant dividing the SUM (the det
            // division applies to the complete edge-function numerator, not just
            // its last term).
            let d_ndx = |comp: usize| {
                (v0.normal[comp] * (v1.py - v2.py)
                    + v1.normal[comp] * (v2.py - v0.py)
                    + v2.normal[comp] * (v0.py - v1.py))
                    / det
            };
            let d_ndy = |comp: usize| {
                (v0.normal[comp] * (v2.px - v1.px)
                    + v1.normal[comp] * (v0.px - v2.px)
                    + v2.normal[comp] * (v1.px - v0.px))
                    / det
            };
            d_fdx_normal = [d_ndx(0), d_ndx(1), d_ndx(2)];
            d_fdy_normal = [d_ndy(0), d_ndy(1), d_ndy(2)];
        }
        // Bounding box of the triangle, clamped to the viewport.
        let min_px = v0.px.min(v1.px).min(v2.px);
        let max_px = v0.px.max(v1.px).max(v2.px);
        let min_py = v0.py.min(v1.py).min(v2.py);
        let max_py = v0.py.max(v1.py).max(v2.py);
        let min_x = ((min_px - 0.5).floor() as i64).max(0);
        let max_x = ((max_px - 0.5).ceil() as i64)
            .min(i64::from(width) - 1)
            .max(-1);
        let min_y_gl = ((min_py - 0.5).floor() as i64).max(0);
        let max_y_gl = ((max_py - 0.5).ceil() as i64)
            .min(i64::from(height) - 1)
            .max(-1);
        let data = destination.data_mut();
        for py_gl in min_y_gl..=max_y_gl {
            // Surface rows are top-down; GL window y is bottom-up.
            let row = (i64::from(height) - 1 - py_gl) as usize;
            let cy = py_gl as f32 + 0.5;
            for px_gl in min_x..=max_x {
                let cx = px_gl as f32 + 0.5;
                // Barycentric coordinates via edge functions (CCW, positive area).
                let b0 = ((v1.px - v0.px) * (cy - v0.py) - (v1.py - v0.py) * (cx - v0.px)) / area;
                let b1 = ((v2.px - v1.px) * (cy - v1.py) - (v2.py - v1.py) * (cx - v1.px)) / area;
                let b2 = 1.0 - (b0 + b1);
                if !(b0 >= 0.0 && b1 >= 0.0 && b2 >= 0.0) {
                    continue;
                }
                let z = (b0 * v0.z + b1 * v1.z) + b2 * v2.z;
                let depth_index = row * width as usize + px_gl as usize;
                if !(z < depth[depth_index]) {
                    continue; // depthFunc LESS
                }
                depth[depth_index] = z;
                let v_normal = [
                    (b0 * v0.normal[0] + b1 * v1.normal[0]) + b2 * v2.normal[0],
                    (b0 * v0.normal[1] + b1 * v1.normal[1]) + b2 * v2.normal[1],
                    (b0 * v0.normal[2] + b1 * v1.normal[2]) + b2 * v2.normal[2],
                ];
                // The CPU port computes the interpolated position and passes it to
                // the fragment stage, which ignores it; keep the computation for
                // parity shape and let the unused-value lint stay silent.
                let _v_position = [
                    (b0 * v0.position[0] + b1 * v1.position[0]) + b2 * v2.position[0],
                    (b0 * v0.position[1] + b1 * v1.position[1]) + b2 * v2.position[1],
                    (b0 * v0.position[2] + b1 * v1.position[2]) + b2 * v2.position[2],
                ];
                let Some(color) = fragment_stage(v_normal, &view, d_fdx_normal, d_fdy_normal)
                else {
                    continue; // wireframe discard
                };
                let out_index = depth_index * 4;
                data[out_index] = color[0];
                data[out_index + 1] = color[1];
                data[out_index + 2] = color[2];
                data[out_index + 3] = 1.0;
                covered += 1;
            }
        }
    }
    if let Some(targets) = depth_targets {
        targets.put(width, height, depth);
    }
    Ok(covered)
}

#[derive(Clone, Copy, Default)]
struct MeshVertex {
    px: f32,
    py: f32,
    z: f32,
    normal: [f32; 3],
    position: [f32; 3],
}

/// Flattened uniform bag for the mesh vertex/fragment stages.
#[derive(Clone, Copy)]
struct MeshUniforms {
    mesh_scale: f32,
    mesh_offset_x: f32,
    mesh_offset_y: f32,
    mesh_offset_z: f32,
    rotate_x: f32,
    rotate_y: f32,
    rotate_z: f32,
    view_scale: f32,
    pos_x: f32,
    pos_y: f32,
    light_direction: [f32; 3],
    diffuse_color: [f32; 3],
    diffuse_intensity: f32,
    specular_color: [f32; 3],
    specular_intensity: f32,
    shininess: f32,
    ambient_color: [f32; 3],
    rim_intensity: f32,
    rim_power: f32,
    mesh_color: [f32; 3],
    wireframe: i32,
    aspect: f32,
}

impl MeshUniforms {
    fn from_uniforms(
        uniforms: &BTreeMap<String, Value>,
        aspect: f32,
        wireframe: i32,
    ) -> Result<Self, RenderError> {
        fn float(uniforms: &BTreeMap<String, Value>, name: &str) -> Result<f32, RenderError> {
            scalar(uniforms, name)
        }
        fn vec3(uniforms: &BTreeMap<String, Value>, name: &str) -> Result<[f32; 3], RenderError> {
            match uniforms.get(name) {
                Some(Value::Vec(values)) if values.len() == 3 => {
                    Ok([values[0], values[1], values[2]])
                }
                value => Err(RenderError::InvalidGraph {
                    message: format!("mesh uniform {name:?} is not a vec3: {value:?}"),
                }),
            }
        }
        Ok(Self {
            mesh_scale: float(uniforms, "meshScale")?,
            mesh_offset_x: float(uniforms, "meshOffsetX")?,
            mesh_offset_y: float(uniforms, "meshOffsetY")?,
            mesh_offset_z: float(uniforms, "meshOffsetZ")?,
            rotate_x: float(uniforms, "rotateX")?,
            rotate_y: float(uniforms, "rotateY")?,
            rotate_z: float(uniforms, "rotateZ")?,
            view_scale: float(uniforms, "viewScale")?,
            pos_x: float(uniforms, "posX")?,
            pos_y: float(uniforms, "posY")?,
            light_direction: vec3(uniforms, "lightDirection")?,
            diffuse_color: vec3(uniforms, "diffuseColor")?,
            diffuse_intensity: float(uniforms, "diffuseIntensity")?,
            specular_color: vec3(uniforms, "specularColor")?,
            specular_intensity: float(uniforms, "specularIntensity")?,
            shininess: float(uniforms, "shininess")?,
            ambient_color: vec3(uniforms, "ambientColor")?,
            rim_intensity: float(uniforms, "rimIntensity")?,
            rim_power: float(uniforms, "rimPower")?,
            mesh_color: vec3(uniforms, "meshColor")?,
            wireframe,
            aspect,
        })
    }
}

/// Vertex stage of render.vert for one mesh texel.
#[allow(clippy::many_single_char_names)]
fn vertex_stage(
    pos_data: [f32; 4],
    normal_data: [f32; 4],
    u: &MeshUniforms,
    width: u32,
    height: u32,
) -> MeshVertex {
    let position = vec3(pos_data[0], pos_data[1], pos_data[2]);
    let normal = vec3(normal_data[0], normal_data[1], normal_data[2]);
    let position = vec3(
        position[0] * u.mesh_scale,
        position[1] * u.mesh_scale,
        position[2] * u.mesh_scale,
    );
    let position = vec3(
        position[0] + u.mesh_offset_x,
        position[1] + u.mesh_offset_y,
        position[2] + u.mesh_offset_z,
    );
    let deg2rad: f32 = 3.141_592_65 / 180.0;
    let rx = u.rotate_x * deg2rad;
    let ry = u.rotate_y * deg2rad;
    let rz = u.rotate_z * deg2rad;
    // Math.cos / Math.sin evaluate in f64 on the f32 operand (JavaScript
    // semantics), then round back to f32.
    let cx = (f64::from(rx).cos()) as f32;
    let sx = (f64::from(rx).sin()) as f32;
    let cy = (f64::from(ry).cos()) as f32;
    let sy = (f64::from(ry).sin()) as f32;
    let cz = (f64::from(rz).cos()) as f32;
    let sz = (f64::from(rz).sin()) as f32;
    // mat3 rotationZ * rotationY * rotationX (GLSL column-major constructor
    // values inlined).
    let rot_x = [1.0, 0.0, 0.0, 0.0, cx, sx, 0.0, -sx, cx];
    let rot_y = [cy, 0.0, sy, 0.0, 1.0, 0.0, -sy, 0.0, cy];
    let rot_z = [cz, -sz, 0.0, sz, cz, 0.0, 0.0, 0.0, 1.0];
    let rotation = mul_mat3(&mul_mat3(&rot_z, &rot_y), &rot_x);
    let rotated_pos = apply_mat3(&rotation, &position);
    let rotated_normal = apply_mat3(&rotation, &normal);
    let rotated_pos = vec3(
        rotated_pos[0] + u.pos_x,
        rotated_pos[1] + u.pos_y,
        rotated_pos[2],
    );
    let mut clip_x = rotated_pos[0] * u.view_scale;
    let clip_y = rotated_pos[1] * u.view_scale;
    clip_x /= u.aspect;
    let near_z = -10.0_f32;
    let far_z = 10.0_f32;
    let ndc_z = (rotated_pos[2] - near_z) / (far_z - near_z);
    // Window coordinates, GL bottom-up: px = (ndcX + 1) / 2 * width.
    let px = ((clip_x + 1.0) * 0.5) * width as f32;
    let py = ((clip_y + 1.0) * 0.5) * height as f32;
    MeshVertex {
        px,
        py,
        z: ndc_z,
        normal: rotated_normal,
        position: rotated_pos,
    }
}

/// Fragment stage of render.frag for one covered pixel. Returns `None` for the
/// wireframe interior discard (the interpolated position argument exists for
/// parity with the CPU port's signature).
fn fragment_stage(
    v_normal: [f32; 3],
    u: &MeshUniforms,
    d_fdx_normal: [f32; 3],
    d_fdy_normal: [f32; 3],
) -> Option<[f32; 3]> {
    let normal = vec3_normalize(v_normal);
    let light_dir = vec3_normalize(u.light_direction);
    let view_dir = [0.0_f32, 0.0, 1.0];
    let mesh_color = u.mesh_color;
    let ambient = [
        u.ambient_color[0] * mesh_color[0],
        u.ambient_color[1] * mesh_color[1],
        u.ambient_color[2] * mesh_color[2],
    ];
    let diffuse_factor =
        (normal[0] * light_dir[0] + normal[1] * light_dir[1] + normal[2] * light_dir[2]).max(0.0);
    let diffuse = [
        (u.diffuse_color[0] * diffuse_factor) * mesh_color[0] * u.diffuse_intensity,
        (u.diffuse_color[1] * diffuse_factor) * mesh_color[1] * u.diffuse_intensity,
        (u.diffuse_color[2] * diffuse_factor) * mesh_color[2] * u.diffuse_intensity,
    ];
    let half_dir = vec3_normalize([
        light_dir[0] + view_dir[0],
        light_dir[1] + view_dir[1],
        light_dir[2] + view_dir[2],
    ]);
    let spec_angle =
        (half_dir[0] * normal[0] + half_dir[1] * normal[1] + half_dir[2] * normal[2]).max(0.0);
    let specular_factor = if spec_angle == 0.0 && u.shininess == 0.0 {
        1.0
    } else {
        // Math.pow evaluates in f64 on the f32 operands (JavaScript semantics).
        f64::from(spec_angle).powf(f64::from(u.shininess)) as f32
    };
    let specular = [
        (u.specular_color[0] * specular_factor) * u.specular_intensity,
        (u.specular_color[1] * specular_factor) * u.specular_intensity,
        (u.specular_color[2] * specular_factor) * u.specular_intensity,
    ];
    let rim_base = 1.0
        - (normal[0] * view_dir[0] + normal[1] * view_dir[1] + normal[2] * view_dir[2]).max(0.0);
    let rim = if rim_base == 0.0 && u.rim_power == 0.0 {
        1.0
    } else {
        f64::from(rim_base).powf(f64::from(u.rim_power)) as f32
    };
    let rim_light = [
        rim * u.rim_intensity,
        rim * u.rim_intensity,
        rim * u.rim_intensity,
    ];
    let mut color = [
        (ambient[0] + diffuse[0]) + (specular[0] + rim_light[0]),
        (ambient[1] + diffuse[1]) + (specular[1] + rim_light[1]),
        (ambient[2] + diffuse[2]) + (specular[2] + rim_light[2]),
    ];
    if u.wireframe == 1 {
        // dFdx/dFdy of the interpolated normal, evaluated analytically per
        // triangle by the caller (screen-space derivatives are
        // per-triangle-constant here up to the GPU's 2x2 helper-quad mixing at
        // edges). The caller passes them via the derivative arguments.
        // Math.hypot(a, b, c) with f32 components evaluated in f64.
        let hypot = |v: [f32; 3]| (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt();
        let normal_edge = hypot(d_fdx_normal) + hypot(d_fdy_normal);
        if normal_edge < 0.1 {
            return None; // discard: interior pixel
        }
        color = mesh_color;
    }
    // Gamma correction: pow(color, 1/2.2)
    let gamma: f32 = 1.0 / 2.2;
    Some([
        (f64::from(color[0]).powf(f64::from(gamma))) as f32,
        (f64::from(color[1]).powf(f64::from(gamma))) as f32,
        (f64::from(color[2]).powf(f64::from(gamma))) as f32,
    ])
}

fn vec3(x: f32, y: f32, z: f32) -> [f32; 3] {
    [x, y, z]
}

fn vec3_normalize(v: [f32; 3]) -> [f32; 3] {
    let len_sq = (v[0] * v[0] + v[1] * v[1]) + v[2] * v[2];
    if len_sq == 0.0 {
        return [0.0, 0.0, 0.0];
    }
    let inv_len = (1.0 / f64::from(len_sq).sqrt()) as f32;
    [v[0] * inv_len, v[1] * inv_len, v[2] * inv_len]
}

/// `a * b` with column-major mat3 layout:
/// `out[col*3+row] = sum a[k*3+row]*b[col*3+k]`, every product/sum f32-rounded.
fn mul_mat3(a: &[f32; 9], b: &[f32; 9]) -> [f32; 9] {
    let mut out = [0.0_f32; 9];
    for col in 0..3 {
        for row in 0..3 {
            out[col * 3 + row] = (a[row] * b[col * 3])
                + (a[3 + row] * b[col * 3 + 1])
                + (a[6 + row] * b[col * 3 + 2]);
        }
    }
    out
}

fn apply_mat3(m: &[f32; 9], v: &[f32; 3]) -> [f32; 3] {
    [
        (m[0] * v[0]) + (m[3] * v[1]) + (m[6] * v[2]),
        (m[1] * v[0]) + (m[4] * v[1]) + (m[7] * v[2]),
        (m[2] * v[0]) + (m[5] * v[1]) + (m[8] * v[2]),
    ]
}

#[cfg(test)]
mod mesh_count_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn count_uniform_limits_the_triangles_rasterized_from_a_bound_mesh() {
        // The two halves and readback coordinates mirror CPU render-pass-state.test.js.
        let positions = [
            -1., -1., 0., 0., -1., 0., -1., 1., 0., 0., -1., 0., 1., -1., 0., 0., 1., 0.,
        ];
        let mesh = crate::pack_mesh_data_for_textures(
            &positions,
            &[0., 0., 1.].repeat(6),
            &[0.; 12],
            3,
            2,
        );
        let external = crate::ExternalInputs {
            mesh_data: Some(mesh),
            ..Default::default()
        };
        let catalog = crate::catalog::effect_catalog().unwrap();
        let definition = &catalog.effects["render/meshRender"];
        let normalized =
            crate::param::normalize_parameters(definition, &BTreeMap::new(), 1).unwrap();
        let mut uniforms = normalized.uniforms;
        let bindings = definition.passes[1].execution["uniforms"]
            .as_object()
            .unwrap();
        for (uniform, value) in bindings {
            if let Some(value) = value.as_str().and_then(|name| normalized.values.get(name)) {
                uniforms.insert(uniform.clone(), value.clone());
            }
        }
        let pass: RenderPass = serde_json::from_value(json!({
            "name":"mesh", "program":"render", "inputs":{"meshPositions":"vertices"},
            "outputs":{"fragColor":"out"}, "count":"screen", "countUniform":"limit"
        }))
        .unwrap();
        for (limit, extent, right_alpha) in [(3, 6, 0.), (6, 3, 1.), (0, 3, 0.), (0, 6, 1.)] {
            let mut resources =
                BTreeMap::from([("vertices".into(), Surface::new(extent, 1).unwrap())]);
            uniforms.insert("limit".into(), Value::Int(limit));
            execute_draw_pass_with(
                "render/meshRender:render",
                &pass,
                &uniforms,
                &mut resources,
                8,
                8,
                &BTreeMap::new(),
                &external,
            )
            .unwrap();
            let image = &resources["out"];
            assert_eq!(image.data()[(5 * 8 + 1) * 4 + 3], 1.);
            assert_eq!(image.data()[(5 * 8 + 5) * 4 + 3], right_alpha);
        }
    }

    #[test]
    fn mesh_count_resolves_uniform_literal_bound_extent_and_position_capacity() {
        let resources = BTreeMap::from([
            ("positions".into(), Surface::new(5, 2).unwrap()),
            ("image".into(), Surface::new(5, 1).unwrap()),
        ]);
        let mut pass = RenderPass {
            name: "mesh".into(),
            program: "render".into(),
            key: None,
            inputs: BTreeMap::from([
                ("meshPositions".into(), "positions".into()),
                ("inputTex".into(), "image".into()),
            ]),
            outputs: BTreeMap::new(),
            execution: BTreeMap::from([("countUniform".into(), json!("size"))]),
        };
        let mut uniforms = BTreeMap::new();
        let count = |pass: &RenderPass, uniforms: &BTreeMap<String, Value>| {
            mesh_triangle_count(pass, uniforms, &resources, 7 * 4 + 3)
        };
        assert_eq!(count(&pass, &uniforms), 1);
        for mode in ["input", "auto", "screen"] {
            pass.execution.insert("count".into(), json!(mode));
            assert_eq!(count(&pass, &uniforms), 2);
        }
        pass.inputs.remove("meshPositions");
        assert_eq!(count(&pass, &uniforms), 1);
        pass.inputs.clear();
        assert_eq!(count(&pass, &uniforms), 1);
        for (literal, expected) in [
            (json!(0), 1),
            (json!(-6), 0),
            (json!(6.5), 2),
            (json!("none"), 0),
        ] {
            pass.execution.insert("count".into(), literal);
            assert_eq!(count(&pass, &uniforms), expected);
        }
        pass.execution.insert("count".into(), json!(3));
        for (uniform, expected) in [
            (Value::Bool(true), 1),
            (Value::Int(-1), 1),
            (Value::Int(0), 1),
            (Value::Float(2.9), 0),
            (Value::Uint(6), 2),
            (Value::Float(1e20), 2),
        ] {
            uniforms.insert("size".into(), uniform);
            assert_eq!(count(&pass, &uniforms), expected);
        }
    }

    #[test]
    fn mesh_depth_targets_keep_depth_between_passes_that_do_not_clear() {
        let mesh = |z: f32| crate::external_input::MeshData {
            position_data: vec![-1.0, -1.0, z, 1.0, 0.0, -1.0, z, 1.0, -1.0, 1.0, z, 1.0],
            normal_data: [0.0, 0.0, 1.0, 0.0].repeat(3),
            uv_data: vec![0.0; 6],
            vertex_count: 3,
            tex_width: 3,
            tex_height: 1,
        };
        let catalog = crate::catalog::effect_catalog().unwrap();
        let definition = &catalog.effects["render/meshRender"];
        let normalized =
            crate::param::normalize_parameters(definition, &BTreeMap::new(), 1).unwrap();
        let mut uniforms = normalized.uniforms;
        let bindings = definition.passes[1].execution["uniforms"]
            .as_object()
            .unwrap();
        for (uniform, value) in bindings {
            if let Some(value) = value.as_str().and_then(|name| normalized.values.get(name)) {
                uniforms.insert(uniform.clone(), value.clone());
            }
        }
        let pass: RenderPass = serde_json::from_value(json!({
            "name":"mesh", "program":"render", "inputs":{"meshPositions":"vertices"},
            "outputs":{"fragColor":"out"}, "count":"screen"
        }))
        .unwrap();
        let keep_depth: RenderPass = serde_json::from_value(json!({
            "name":"mesh", "program":"render", "inputs":{"meshPositions":"vertices"},
            "outputs":{"fragColor":"out"}, "count":"screen", "clear":false
        }))
        .unwrap();
        let near = crate::ExternalInputs {
            mesh_data: Some(mesh(-5.0)),
            ..Default::default()
        };
        let far = crate::ExternalInputs {
            mesh_data: Some(mesh(5.0)),
            ..Default::default()
        };
        let mut targets = MeshDepthTargets::new();
        let mut resources = BTreeMap::from([("vertices".into(), Surface::new(3, 1).unwrap())]);
        let draw = |pass: &RenderPass,
                    external: &crate::ExternalInputs,
                    resources: &mut BTreeMap<String, Surface>,
                    targets: &mut MeshDepthTargets| {
            execute_draw_pass_with_depth(
                "render/meshRender:render",
                pass,
                &uniforms,
                resources,
                8,
                8,
                &BTreeMap::new(),
                external,
                targets,
            )
            .unwrap()
        };
        // A clearing pass stores the near depth.
        let near_pixels = draw(&pass, &near, &mut resources, &mut targets);
        assert!(near_pixels > 0, "the near triangle must cover pixels");
        // A pass that does not clear loads that depth, so the farther triangle
        // is rejected everywhere the near one covered.
        assert_eq!(draw(&keep_depth, &far, &mut resources, &mut targets), 0);
        // A clearing pass starts from 1.0 again and draws the far triangle.
        let far_pixels = draw(&pass, &far, &mut resources, &mut targets);
        assert!(far_pixels > 0, "a clearing pass must not keep the depth");
        assert_eq!(targets.len(), 1, "one viewport size keeps one target");
    }

    #[test]
    fn mesh_depth_targets_clear_reuse_and_bound_by_viewport_size() {
        let mut targets = MeshDepthTargets::new();
        let mut depth = targets.take(4, 4, true);
        assert_eq!(depth, vec![1.0_f32; 16]);
        depth[0] = 0.25;
        targets.put(4, 4, depth);
        // A pass that does not clear loads the stored depth.
        assert_eq!(targets.take(4, 4, false)[0], 0.25);
        // A clearing pass starts from 1.0 at the same size.
        assert_eq!(targets.take(4, 4, true), vec![1.0_f32; 16]);
        // The bound keeps the most recently used sizes.
        for size in 1..=MESH_DEPTH_TARGET_LIMIT as u32 + 1 {
            let depth = targets.take(size, 1, true);
            targets.put(size, 1, depth);
        }
        assert_eq!(targets.len(), MESH_DEPTH_TARGET_LIMIT);
        targets.clear();
        assert!(targets.is_empty());
    }
}
