use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use thiserror::Error;

use crate::catalog::{
    CatalogError, EffectCatalog, EffectDefinition, Expression, ShaderBundle, effect_catalog,
    shader_bundle,
};
use crate::dsl::state::Frame;
use crate::dsl::{DslError, RenderPlan, RenderStep, SurfaceBinding, compile_dsl};
use crate::external_input::{ExternalInputs, MeshData, empty_mesh_data, flip_rgba_rows};
use crate::iteration::{
    IterationStep, compute_iteration_groups_with_catalog, is_particle_state_name,
    is_shared_global_texture, iteration_schedule_for_edition,
};
use crate::pass_runner::{
    RESERVED_FEEDBACK_RESOURCE, apply_pass_uniform_aliases, canonical_uniforms,
    execute_pass_with_shaders, normalize_parameters_with_shaders, pass_enabled, repeat_count,
    resolve_effect_automation_for_edition, texture_dimensions,
};
use crate::{FilterMode, ParamValue, Surface, SurfaceError, TextureFormat, Value, VmError};

type ParticleGroupObserver<'a> =
    dyn FnMut(&BTreeMap<String, Surface>, usize, Option<&RenderStep>) + 'a;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum OneShot {
    Initial,
    #[default]
    Ready,
}

#[derive(Clone, Debug)]
pub struct RenderOptions {
    pub width: u32,
    pub height: u32,
    pub time: f32,
    pub frame: u32,
    pub delta_time: f32,
    pub seed: i32,
    pub external_textures: BTreeMap<String, Surface>,
    pub external_inputs: ExternalInputs,
    pub one_shot: OneShot,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            width: 512,
            height: 512,
            time: 0.0,
            frame: 0,
            delta_time: 0.0,
            seed: 1,
            external_textures: BTreeMap::new(),
            external_inputs: ExternalInputs::default(),
            one_shot: OneShot::Ready,
        }
    }
}

#[derive(Clone, Debug)]
pub struct RenderResult {
    pub surface: Surface,
    pub gamut: Option<&'static str>,
    pub elapsed: Duration,
}

#[cfg(test)]
struct RenderTrace {
    result: RenderResult,
    particle_groups: Vec<ParticleGroupTrace>,
}

#[cfg(test)]
struct ParticleGroupTrace {
    /// The plan label of the emitter that owns this group. Only a step written
    /// with `_id` carries one, so an unlabelled emitter reports `None` while
    /// still rendering its own group.
    element_id: Option<String>,
    /// The state key the compiler derived for that owner's element identity;
    /// `None` whenever `element_id` is `None`.
    state_key: Option<String>,
    resources: BTreeMap<String, Surface>,
    original_allocations: BTreeMap<String, usize>,
    /// How many shared states the plan already retained when this group
    /// reported, so 0 means nothing earlier in the plan was still live.
    prior_retained: usize,
}

#[cfg(test)]
fn trace_particle_group(
    shared: &BTreeMap<String, Surface>,
    prior_retained: usize,
    owner: Option<&RenderStep>,
) -> ParticleGroupTrace {
    let original_allocations = shared
        .iter()
        .map(|(name, surface)| (name.clone(), surface.data().as_ptr() as usize))
        .collect();
    let (element_id, state_key) = match owner {
        Some(RenderStep::Effect {
            element_id,
            state_key,
            ..
        }) => {
            let label = element_id.clone().filter(|id| !id.is_empty());
            match label {
                Some(id) => (Some(id), state_key.clone().filter(|key| !key.is_empty())),
                None => (None, None),
            }
        }
        _ => (None, None),
    };
    ParticleGroupTrace {
        element_id,
        state_key,
        resources: shared.clone(),
        original_allocations,
        prior_retained,
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CpuTextureCacheStats {
    pub entries: usize,
    pub bytes: usize,
    pub byte_limit: usize,
}

struct CpuTextureCacheEntry {
    surface: Surface,
    last_used: u64,
}

struct CpuTextureCache {
    entries: BTreeMap<String, CpuTextureCacheEntry>,
    bytes: usize,
    byte_limit: usize,
    clock: u64,
}

impl CpuTextureCache {
    fn new(byte_limit: usize) -> Self {
        Self {
            entries: BTreeMap::new(),
            bytes: 0,
            byte_limit,
            clock: 0,
        }
    }
    fn get(&mut self, key: &str) -> Option<Surface> {
        self.clock = self.clock.wrapping_add(1);
        let entry = self.entries.get_mut(key)?;
        entry.last_used = self.clock;
        Some(entry.surface.clone())
    }
    fn insert(&mut self, key: String, surface: Surface) {
        let bytes = std::mem::size_of_val(surface.data());
        if bytes > self.byte_limit {
            return;
        }
        if let Some(previous) = self.entries.remove(&key) {
            self.bytes -= std::mem::size_of_val(previous.surface.data());
        }
        self.clock = self.clock.wrapping_add(1);
        self.entries.insert(
            key,
            CpuTextureCacheEntry {
                surface,
                last_used: self.clock,
            },
        );
        self.bytes += bytes;
        while self.bytes > self.byte_limit {
            let Some(oldest) = self
                .entries
                .iter()
                .min_by_key(|(_, entry)| entry.last_used)
                .map(|(key, _)| key.clone())
            else {
                break;
            };
            let removed = self.entries.remove(&oldest).unwrap();
            self.bytes -= std::mem::size_of_val(removed.surface.data());
        }
    }
    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }
    fn stats(&self) -> CpuTextureCacheStats {
        CpuTextureCacheStats {
            entries: self.entries.len(),
            bytes: self.bytes,
            byte_limit: self.byte_limit,
        }
    }
}

#[derive(Debug, Error)]
pub enum RenderError {
    #[error("The runtime does not yet execute control flow ('{0}')")]
    ControlFlow(&'static str),
    #[error(transparent)]
    Dsl(#[from] DslError),
    #[error("surface {surface:?} has not been written in this render")]
    UnwrittenSurface { surface: String },
    #[error(
        "effect {effect_id:?} parameter {parameter:?} references unwritten surface {surface:?}"
    )]
    MissingSurfaceInput {
        effect_id: String,
        parameter: String,
        surface: String,
    },
    #[error("{effect_id} requires external texture {texture:?}")]
    MissingExternalTexture { effect_id: String, texture: String },
    #[error(
        "effect {effect_id:?} uses unsupported CPU render domain {domain:?} (chain domains: {chain_domains:?}, volume size: {volume_size:?})"
    )]
    UnsupportedDomain {
        effect_id: String,
        domain: String,
        chain_domains: Vec<&'static str>,
        volume_size: Option<u32>,
    },
    #[error("unknown effect {effect_id:?}")]
    UnknownEffect { effect_id: String },
    #[error("unknown parameter {name:?}")]
    UnknownParameter { name: String },
    #[error("invalid parameter: {message}")]
    InvalidParameter { message: String },
    #[error("effect {effect_id:?} did not produce required output {output:?}")]
    MissingOutput { effect_id: String, output: String },
    #[error("pass {pass:?} references missing shader program {program:?}")]
    MissingProgram { pass: String, program: String },
    #[error("missing CPU draw adapter {key:?} for pass {pass:?}")]
    MissingDrawOp { key: String, pass: String },
    #[error("pass {pass:?} MRT destinations must share dimensions: {detail}")]
    MrtDestinationDimensions {
        pass: String,
        destinations: Vec<(String, u32, u32)>,
        detail: String,
    },
    #[error("invalid render graph: {message}")]
    InvalidGraph { message: String },
    #[error(transparent)]
    Catalog(#[from] CatalogError),
    #[error(transparent)]
    Surface(#[from] SurfaceError),
    #[error(transparent)]
    Vm(#[from] VmError),
}

#[derive(Clone, Debug, Default)]
pub(crate) struct ChainBundle {
    pub image: Option<Surface>,
    pub volume: Option<Surface>,
    pub geometry: Option<Surface>,
    pub volume_size: Option<u32>,
}

pub struct CpuRenderer {
    cpu_texture_cache: CpuTextureCache,
}

impl CpuRenderer {
    pub fn new() -> Result<Self, RenderError> {
        crate::catalog::effect_catalog()?;
        crate::catalog::shader_bundle()?;
        Ok(Self {
            cpu_texture_cache: CpuTextureCache::new(64 * 1024 * 1024),
        })
    }

    pub fn with_cpu_texture_cache_byte_limit(byte_limit: usize) -> Result<Self, RenderError> {
        crate::catalog::effect_catalog()?;
        crate::catalog::shader_bundle()?;
        Ok(Self {
            cpu_texture_cache: CpuTextureCache::new(byte_limit),
        })
    }

    #[must_use]
    pub fn cpu_texture_cache_stats(&self) -> CpuTextureCacheStats {
        self.cpu_texture_cache.stats()
    }

    pub fn clear_cpu_texture_cache(&mut self) {
        self.cpu_texture_cache.clear();
    }

    pub fn dispose(&mut self) {
        self.clear_cpu_texture_cache();
    }

    /// Compile and render one DSL program without retaining named surfaces or
    /// chain state between calls.
    pub fn render(
        &mut self,
        source: &str,
        options: &RenderOptions,
    ) -> Result<RenderResult, RenderError> {
        let started = Instant::now();
        let plan = compile_dsl(source, "<dsl>")?;
        self.execute_plan(plan, options, started)
    }

    /// Render an already compiled DSL plan. This is useful for callers that
    /// cache or intentionally transform a validated plan before execution.
    pub fn render_plan(
        &mut self,
        plan: RenderPlan,
        options: &RenderOptions,
    ) -> Result<RenderResult, RenderError> {
        self.execute_plan(plan, options, Instant::now())
    }

    fn execute_plan(
        &mut self,
        plan: RenderPlan,
        options: &RenderOptions,
        started: Instant,
    ) -> Result<RenderResult, RenderError> {
        self.execute_plan_with_observer(plan, options, started, |_, _, _| {})
    }

    #[cfg(test)]
    fn render_plan_with_trace(
        &mut self,
        plan: RenderPlan,
        options: &RenderOptions,
    ) -> Result<RenderTrace, RenderError> {
        let mut particle_groups = Vec::new();
        let result = self.execute_plan_with_observer(
            plan,
            options,
            Instant::now(),
            |shared, live, owner| particle_groups.push(trace_particle_group(shared, live, owner)),
        )?;
        Ok(RenderTrace {
            result,
            particle_groups,
        })
    }

    fn execute_plan_with_observer<'a>(
        &mut self,
        plan: RenderPlan,
        options: &RenderOptions,
        started: Instant,
        mut observe_particle_group: impl FnMut(&BTreeMap<String, Surface>, usize, Option<&RenderStep>)
        + 'a,
    ) -> Result<RenderResult, RenderError> {
        validate_frame_dimensions(options.width, options.height)?;
        if let Some(control) = plan.control_flow.first() {
            return Err(RenderError::ControlFlow(control));
        }
        let edition = plan
            .edition
            .as_deref()
            .or_else(|| plan.shaders.as_ref().map(|p| p.version.as_str()));
        let mut surfaces = BTreeMap::<String, Surface>::new();
        // Retained shared states are plan-scoped: every particle owner's state
        // in the plan stays live until the plan finishes, so an earlier owner's
        // allocation is never freed and handed back to a later owner.
        let mut retained_shared = Vec::new();
        for chain in &plan.chains {
            self.execute_steps(
                &chain.steps,
                &mut surfaces,
                options,
                edition,
                &mut retained_shared,
                &mut observe_particle_group,
            )?;
        }

        let surface =
            surfaces
                .remove(&plan.render_surface)
                .ok_or(RenderError::UnwrittenSurface {
                    surface: plan.render_surface,
                })?;
        Ok(RenderResult {
            surface,
            gamut: plan.ast.gamut,
            elapsed: started.elapsed(),
        })
    }

    // Runs one compiled chain and returns its final bundle. A step's
    // `inline_chains` (chain arguments such as `tex: solid(color: #f00)`) run
    // before the group that holds the step, and each writes the hidden surface
    // that the step's argument names. Upstream compiles those chains into steps
    // directly ahead of the consuming effect; they read nothing that the group
    // itself writes.
    fn execute_steps(
        &mut self,
        steps: &[RenderStep],
        surfaces: &mut BTreeMap<String, Surface>,
        options: &RenderOptions,
        edition: Option<&str>,
        retained_shared: &mut Vec<BTreeMap<String, Surface>>,
        observe_particle_group: &mut ParticleGroupObserver<'_>,
    ) -> Result<ChainBundle, RenderError> {
        let (catalog, shaders, legacy_1x) = resolve_runtime_bundle(edition)?;
        // Current image/volume/geometry state is deliberately local to a
        // chain. Only an explicit write/read crosses a chain boundary.
        let mut bundle = ChainBundle::default();
        // The chain-scoped loop accumulator carries a loop region's feedback
        // surface to the chain's next loop region, matching upstream's
        // chain-scoped shared globals. Each inline chain argument is its own
        // chain scope (a fresh accumulator inside the recursive call).
        let mut chain_accum = Option::<Surface>::None;
        // `retained_shared` is owned by the plan scope (see `execute_plan_*`),
        // so earlier particle owners stay live across chain boundaries.
        let mut grouping_steps = steps
            .iter()
            .map(|step| match step {
                RenderStep::Read { .. } => IterationStep::Read,
                RenderStep::Write { .. } => IterationStep::Write,
                RenderStep::Read3d { .. } => IterationStep::Read3d,
                RenderStep::Write3d { .. } => IterationStep::Write3d,
                RenderStep::Effect {
                    effect_id, params, ..
                } => IterationStep::Effect {
                    effect_id: effect_id.clone(),
                    params: params.clone(),
                },
            })
            .collect::<Vec<_>>();
        let state = Frame::new(options, legacy_1x);
        for step in &mut grouping_steps {
            if let IterationStep::Effect { effect_id, params } = step {
                if !matches!(
                    params.get("iterationCount"),
                    Some(ParamValue::State(_) | ParamValue::Automation(_))
                ) {
                    continue;
                }
                let Some(def) = catalog.effects.get(effect_id) else {
                    continue;
                };
                if let Some(value) = group_parameter(def, params, "iterationCount", state)? {
                    params.insert("iterationCount".into(), value);
                }
            }
        }
        let groups =
            compute_iteration_groups_with_catalog(&grouping_steps, catalog).map_err(|error| {
                RenderError::InvalidGraph {
                    message: error.to_string(),
                }
            })?;
        let mut step_offset = 0;
        for group in groups {
            let step_count = group.steps.len();
            let group_steps = &steps[step_offset..step_offset + step_count];
            step_offset += step_count;
            let only = if group_steps.len() == 1 {
                Some(&group_steps[0])
            } else {
                None
            };
            if let Some(step) = only {
                if matches!(
                    step,
                    RenderStep::Read { .. }
                        | RenderStep::Write { .. }
                        | RenderStep::Read3d { .. }
                        | RenderStep::Write3d { .. }
                ) {
                    bundle = run_surface_io_step(step, bundle, surfaces)?;
                    continue;
                }
            }
            for step in group_steps {
                if let RenderStep::Effect { inline_chains, .. } = step {
                    for inline in inline_chains {
                        let value = self.execute_steps(
                            &inline.chain.steps,
                            surfaces,
                            options,
                            edition,
                            retained_shared,
                            observe_particle_group,
                        )?;
                        let image = value.image.ok_or_else(|| RenderError::InvalidGraph {
                            message: format!(
                                "inline chain for {} reached execution without a current image",
                                inline.surface
                            ),
                        })?;
                        surfaces.insert(inline.surface.clone(), image);
                    }
                }
            }
            if group.iterated {
                let execution = execute_iteration_group(
                    group_steps,
                    &bundle,
                    surfaces,
                    options,
                    &mut self.cpu_texture_cache,
                    chain_accum.take(),
                    catalog,
                    shaders,
                    legacy_1x,
                )?;
                if execution
                    .shared
                    .keys()
                    .any(|name| is_particle_state_name(name))
                {
                    // `retained_shared` already holds every earlier owner, so
                    // its length is the true number of live retained owners.
                    observe_particle_group(
                        &execution.shared,
                        retained_shared.len(),
                        particle_group_owner(group_steps, catalog),
                    );
                }
                bundle = execution.bundle;
                chain_accum = execution.chain_accum;
                retained_shared.push(execution.shared);
                continue;
            }
            for step in group_steps {
                match step {
                    RenderStep::Read { .. } | RenderStep::Write { .. } => {
                        return Err(RenderError::InvalidGraph {
                            message: "surface IO reached execution outside its own group".into(),
                        });
                    }
                    RenderStep::Read3d { .. } | RenderStep::Write3d { .. } => {
                        return Err(RenderError::InvalidGraph {
                            message: "surface IO reached execution outside its own group".into(),
                        });
                    }
                    RenderStep::Effect {
                        effect_id,
                        params,
                        surface_params,
                        explicit_params,
                        inherited_seeds,
                        step_index,
                        state_key,
                        media_texture_id,
                        inline_starter,
                        ..
                    } => {
                        let mut params = params.clone();
                        // An omitted effect seed inherits the render seed. The
                        // compiler still materializes other defaults so the
                        // execution layer receives fully normalized values.
                        if !explicit_params
                            .iter()
                            .chain(inherited_seeds)
                            .any(|name| name == "seed")
                        {
                            params.remove("seed");
                        }

                        let mut inputs = BTreeMap::<String, Surface>::new();
                        if let Some(image) = &bundle.image {
                            inputs.insert("inputTex".into(), image.clone());
                        }
                        for (parameter, binding) in surface_params {
                            let input = match binding {
                                SurfaceBinding::Current => {
                                    bundle.image.clone().ok_or_else(|| {
                                        RenderError::MissingSurfaceInput {
                                            effect_id: effect_id.clone(),
                                            parameter: parameter.clone(),
                                            surface: "inputTex".into(),
                                        }
                                    })?
                                }
                                SurfaceBinding::Surface(surface) => surfaces
                                    .get(surface)
                                    .cloned()
                                    .ok_or_else(|| RenderError::MissingSurfaceInput {
                                        effect_id: effect_id.clone(),
                                        parameter: parameter.clone(),
                                        surface: surface.clone(),
                                    })?,
                            };
                            inputs.insert(parameter.clone(), input);
                        }
                        if *inline_starter {
                            if let Some(definition) = catalog.effects.get(effect_id) {
                                bind_inline_starter_surface_input(
                                    definition,
                                    &bundle,
                                    surface_params,
                                    explicit_params,
                                    &mut inputs,
                                );
                            }
                        }
                        bundle = execute_effect_bundle_with_state(
                            effect_id,
                            &params,
                            &inputs,
                            &bundle,
                            options,
                            &mut BTreeMap::new(),
                            &mut self.cpu_texture_cache,
                            catalog,
                            shaders,
                            state,
                            *inline_starter,
                            Some(StepMediaLookup {
                                media_texture_id: media_texture_id.as_deref(),
                                state_key: state_key.as_deref(),
                                step_index: *step_index,
                            }),
                        )?;
                    }
                }
            }
        }
        Ok(bundle)
    }
}

fn resolve_runtime_bundle(
    edition: Option<&str>,
) -> Result<(&'static EffectCatalog, &'static ShaderBundle, bool), RenderError> {
    if let Some(version) = edition {
        let ed = crate::legacy_1x::edition(version)
            .map_err(|message| RenderError::InvalidGraph { message })?;
        Ok((&ed.catalog, &ed.shaders, true))
    } else {
        Ok((effect_catalog()?, shader_bundle()?, false))
    }
}

// The built-in surface I/O steps. read3d starts a chain bundle from a stored
// volume and geometry; write3d stores the current bundle's volume and geometry
// under its two names (`none` stores nothing) and passes the bundle through, as
// upstream's `_write3d` blits and passes through.
fn run_surface_io_step(
    step: &RenderStep,
    bundle: ChainBundle,
    surfaces: &mut BTreeMap<String, Surface>,
) -> Result<ChainBundle, RenderError> {
    match step {
        RenderStep::Read { surface, .. } => {
            let image = surfaces
                .get(surface)
                .cloned()
                .ok_or(RenderError::UnwrittenSurface {
                    surface: surface.clone(),
                })?;
            Ok(ChainBundle {
                image: Some(image),
                volume: None,
                geometry: None,
                volume_size: None,
            })
        }
        RenderStep::Write { surface, .. } => {
            let image = bundle
                .image
                .clone()
                .ok_or_else(|| RenderError::InvalidGraph {
                    message: format!("write({surface}) reached execution without a current image"),
                })?;
            surfaces.insert(surface.clone(), image);
            Ok(bundle)
        }
        RenderStep::Write3d {
            volume, geometry, ..
        } => {
            if volume != "none" {
                if let Some(volume_surface) = &bundle.volume {
                    surfaces.insert(volume.clone(), volume_surface.clone());
                }
            }
            if geometry != "none" {
                if let Some(geometry_surface) = &bundle.geometry {
                    surfaces.insert(geometry.clone(), geometry_surface.clone());
                }
            }
            Ok(bundle)
        }
        RenderStep::Read3d {
            volume, geometry, ..
        } => {
            let volume_surface =
                surfaces
                    .get(volume)
                    .cloned()
                    .ok_or(RenderError::UnwrittenSurface {
                        surface: volume.clone(),
                    })?;
            let volume_size = volume_surface.width();
            Ok(ChainBundle {
                image: None,
                volume: Some(volume_surface),
                geometry: surfaces.get(geometry).cloned(),
                volume_size: Some(volume_size),
            })
        }
        RenderStep::Effect { .. } => Err(RenderError::InvalidGraph {
            message: "effect step reached the surface IO runner".into(),
        }),
    }
}

pub fn render_effect(
    effect_id: &str,
    params: &BTreeMap<String, ParamValue>,
    inputs: &BTreeMap<String, Surface>,
    options: &RenderOptions,
) -> Result<Surface, RenderError> {
    validate_frame_dimensions(options.width, options.height)?;
    let mut mapped;
    let mut inputs = inputs;
    if let Some(aliases) = effect_catalog()?
        .effects
        .get(effect_id)
        .and_then(|effect| effect.param_aliases.as_ref())
    {
        if aliases.keys().any(|name| inputs.contains_key(name)) {
            mapped = inputs.clone();
            for (alias, canonical) in aliases {
                if let Some(surface) = mapped.remove(alias) {
                    mapped.entry(canonical.clone()).or_insert(surface);
                }
            }
            inputs = &mapped;
        }
    }
    let input_bundle = ChainBundle {
        image: inputs.get("inputTex").cloned(),
        volume: inputs.get("inputTex3d").cloned(),
        geometry: inputs.get("inputGeo").cloned(),
        volume_size: inputs.get("inputTex3d").map(Surface::width),
    };
    execute_effect_bundle(effect_id, params, inputs, &input_bundle, options)?
        .image
        .ok_or_else(|| RenderError::MissingOutput {
            effect_id: effect_id.into(),
            output: "outputTex".into(),
        })
}

fn execute_effect_bundle(
    effect_id: &str,
    params: &BTreeMap<String, ParamValue>,
    inputs: &BTreeMap<String, Surface>,
    input_bundle: &ChainBundle,
    options: &RenderOptions,
) -> Result<ChainBundle, RenderError> {
    let mut cache = CpuTextureCache::new(64 * 1024 * 1024);
    execute_effect_bundle_with_cache(effect_id, params, inputs, input_bundle, options, &mut cache)
}

fn execute_effect_bundle_with_cache(
    effect_id: &str,
    params: &BTreeMap<String, ParamValue>,
    inputs: &BTreeMap<String, Surface>,
    input_bundle: &ChainBundle,
    options: &RenderOptions,
    cache: &mut CpuTextureCache,
) -> Result<ChainBundle, RenderError> {
    let catalog = effect_catalog()?;
    let shaders = shader_bundle()?;
    execute_effect_bundle_with_state(
        effect_id,
        params,
        inputs,
        input_bundle,
        options,
        &mut BTreeMap::new(),
        cache,
        catalog,
        shaders,
        Frame::direct(options),
        false,
        None,
    )
}

#[derive(Clone, Copy, Debug, Default)]
struct StepMediaLookup<'a> {
    media_texture_id: Option<&'a str>,
    state_key: Option<&'a str>,
    step_index: Option<usize>,
}

fn resolve_external_texture<'a>(
    lookup: Option<StepMediaLookup<'_>>,
    external_name: &str,
    external_textures: &'a BTreeMap<String, Surface>,
    inputs: &'a BTreeMap<String, Surface>,
) -> Option<&'a Surface> {
    if let Some(step) = lookup {
        if let Some(media_id) = step.media_texture_id.filter(|id| !id.is_empty()) {
            if let Some(surface) = external_textures.get(media_id) {
                return Some(surface);
            }
        }
        if let Some(state_key) = step.state_key.filter(|key| !key.is_empty()) {
            let keyed = format!("{state_key}_{external_name}");
            if let Some(surface) = external_textures.get(&keyed) {
                return Some(surface);
            }
        }
        if let Some(step_index) = step.step_index {
            let positional = format!("{external_name}_step_{step_index}");
            if let Some(surface) = external_textures.get(&positional) {
                return Some(surface);
            }
        }
    }
    external_textures
        .get(external_name)
        .or_else(|| inputs.get(external_name))
}

#[allow(clippy::too_many_arguments)]
fn execute_effect_bundle_with_state(
    effect_id: &str,
    params: &BTreeMap<String, ParamValue>,
    inputs: &BTreeMap<String, Surface>,
    input_bundle: &ChainBundle,
    options: &RenderOptions,
    persistent: &mut BTreeMap<String, Surface>,
    cache: &mut CpuTextureCache,
    catalog: &EffectCatalog,
    shaders: &ShaderBundle,
    frame: Frame,
    inline_starter: bool,
    step_media: Option<StepMediaLookup<'_>>,
) -> Result<ChainBundle, RenderError> {
    let legacy_1x = frame.legacy;
    let effect = catalog
        .effects
        .get(effect_id)
        .ok_or_else(|| RenderError::UnknownEffect {
            effect_id: effect_id.into(),
        })?;
    let params = resolve_effect_automation_for_edition(effect, params, options.time, legacy_1x);
    let mut normalized = normalize_parameters_with_shaders(
        effect,
        &params,
        options.seed,
        Some(shaders),
        Some(frame),
    )?;
    // Upstream binds a surface parameter's declared `colorModeUniform` to 1
    // when the parameter carries a surface and 0 when it resolves to none
    // (buildBindings). Surface parameters carry no numeric uniform of their
    // own, so the flag derives from the resolved input bindings.
    for (name, spec) in &effect.params {
        if let Some(serde_json::Value::String(mode_uniform)) = spec.metadata.get("colorModeUniform")
        {
            let active = inputs.contains_key(name);
            normalized.uniforms.insert(
                mode_uniform.clone(),
                Value::Float(if active { 1.0 } else { 0.0 }),
            );
        }
    }
    let isolated_inline_volume =
        !legacy_1x && inline_starter && effect.domain == "volume-generator";
    let effective_input_bundle = if isolated_inline_volume {
        ChainBundle {
            image: input_bundle.image.clone(),
            volume: None,
            geometry: None,
            volume_size: None,
        }
    } else {
        input_bundle.clone()
    };
    inherit_volume_size(
        effect_id,
        effect,
        &mut normalized,
        &effective_input_bundle,
        legacy_1x,
        inline_starter,
    )?;
    if effect_id == "synth/remap" {
        normalized.uniforms.insert(
            "data".into(),
            remap_uniform_data(&normalized.values, inputs, options.width, options.height),
        );
    }
    bind_external_inputs(
        effect_id,
        &mut normalized.uniforms,
        &options.external_inputs,
    )?;
    let effective_seed = match normalized.values.get("seed") {
        Some(Value::Int(seed)) => *seed,
        Some(Value::Float(seed)) => *seed as i32,
        _ => options.seed,
    };
    if !legacy_1x
        && matches!(
            effect_id,
            "render/renderLandscape3d" | "render/pointsRender" | "render/pointsBillboardRender"
        )
    {
        if let Some(Value::Vec(rotation)) = normalized.uniforms.get_mut("rotation") {
            for angle in rotation {
                *angle = f64::from(*angle).to_radians() as f32;
            }
        }
    }
    let uniforms = canonical_uniforms(
        options.width,
        options.height,
        options.time,
        effective_seed,
        options.frame,
        options.delta_time,
        &normalized.uniforms,
    );
    let mut resources = persistent.clone();
    resources.extend(inputs.clone());
    // A surface parameter that resolved to none still binds: upstream's
    // buildBindings substitutes its 1x1 `emptySurface` for a null surface value
    // (`if (value === null) surface = this.emptySurface`), so every pass input
    // referencing the parameter's texture name finds a blank surface.
    for (name, spec) in &effect.params {
        if spec.parameter_type == "surface" && !inputs.contains_key(name) {
            resources.insert(
                spec.metadata
                    .get("texture")
                    .and_then(serde_json::Value::as_str)
                    .unwrap_or(name)
                    .to_string(),
                Surface::new(1, 1)?,
            );
        }
    }
    resources.extend(options.external_textures.clone());
    if let Some(external_name) = effect.external_texture.as_deref() {
        let Some(surface) = resolve_external_texture(
            step_media,
            external_name,
            &options.external_textures,
            inputs,
        ) else {
            resources.remove(external_name);
            return Err(RenderError::MissingExternalTexture {
                effect_id: effect_id.into(),
                texture: external_name.into(),
            });
        };
        resources.insert(external_name.into(), surface.clone());
    }
    bind_external_input_resources(effect_id, effect, &options.external_inputs, &mut resources)?;
    if let Some(image) = &effective_input_bundle.image {
        resources.insert("inputTex".into(), image.clone());
    }
    if let Some(volume) = &effective_input_bundle.volume {
        resources.insert("inputTex3d".into(), volume.clone());
    }
    if let Some(geometry) = &effective_input_bundle.geometry {
        resources.insert("inputGeo".into(), geometry.clone());
    }
    let reserved_feedback_names = effect
        .passes
        .iter()
        .flat_map(|pass| pass.inputs.values())
        .filter(|name| matches!(name.as_str(), "selfTex" | "feedback"))
        .cloned()
        .collect::<Vec<_>>();
    let expected_feedback_dimensions = effect
        .textures
        .get("outputTex")
        .map(|spec| {
            texture_dimensions(
                spec,
                &normalized.values,
                options.width,
                options.height,
                &resources,
            )
        })
        .transpose()?
        .unwrap_or((options.width, options.height));
    ensure_reserved_feedback(
        &reserved_feedback_names,
        expected_feedback_dimensions,
        &mut resources,
    )?;
    seed_typed_resources(
        effect_id,
        effect,
        &normalized.values,
        &effective_input_bundle,
        &mut resources,
        options,
    )?;
    for (name, spec) in &effect.textures {
        if !resources.contains_key(name) {
            let (width, height) = texture_dimensions(
                spec,
                &normalized.values,
                options.width,
                options.height,
                &resources,
            )?;
            let surface = if name == "overlayTex"
                && matches!(
                    effect_id,
                    "filter/fibers" | "filter/scratches" | "filter/strayHair"
                ) {
                if options.one_shot == OneShot::Initial {
                    Surface::new(width, height)?
                } else {
                    let density = match normalized.values.get("density") {
                        Some(Value::Float(value)) => *value as f32,
                        Some(Value::Int(value)) => *value as f32,
                        _ => 0.0,
                    };
                    let key = format!("{effect_id}:{width}x{height}:{effective_seed}:{density}");
                    if let Some(surface) = cache.get(&key) {
                        surface
                    } else {
                        let surface = crate::overlay::render_overlay(
                            effect_id,
                            width,
                            height,
                            effective_seed,
                            density,
                        )?;
                        cache.insert(key, surface.clone());
                        surface
                    }
                }
            } else {
                Surface::new(width, height)?
            };
            resources.insert(name.clone(), surface);
        }
    }
    let mut formats = effect
        .textures
        .iter()
        .map(|(name, spec)| {
            let format = spec
                .get("format")
                .and_then(serde_json::Value::as_str)
                .map(texture_format)
                .transpose()?
                .unwrap_or_default();
            Ok((name.clone(), format))
        })
        .collect::<Result<BTreeMap<_, _>, RenderError>>()?;
    for name in effect.passes.iter().flat_map(|pass| {
        pass.inputs
            .values()
            .chain(pass.outputs.values())
            .map(String::as_str)
    }) {
        if let Some(format) = particle_texture_format(name) {
            formats.entry(name.into()).or_insert(format);
        }
    }
    let mut last_output = None;
    for render_pass in &effect.passes {
        let mut alias_sources = uniforms.clone();
        alias_sources.extend(normalized.uniforms.clone());
        alias_sources.extend(normalized.values.clone());
        let empty_aliases = serde_json::Map::new();
        let aliases = render_pass
            .execution
            .get("uniforms")
            .and_then(serde_json::Value::as_object)
            .unwrap_or(&empty_aliases);
        let aliases = aliases
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect::<BTreeMap<_, _>>();
        let pass_uniforms = apply_pass_uniform_aliases(&uniforms, &alias_sources, &aliases);
        if !pass_enabled(
            render_pass
                .execution
                .get("conditions")
                .unwrap_or(&serde_json::Value::Null),
            &pass_uniforms,
        ) {
            continue;
        }
        let repeats = repeat_count(
            render_pass
                .execution
                .get("repeat")
                .unwrap_or(&serde_json::Value::Null),
            &pass_uniforms,
        );
        if crate::draw_ops::is_draw_pass(render_pass) {
            let key = format!("{effect_id}:{}", render_pass.program);
            for _ in 0..repeats {
                crate::draw_ops::execute_draw_pass_with(
                    &key,
                    render_pass,
                    &pass_uniforms,
                    &mut resources,
                    options.width,
                    options.height,
                    &formats,
                    &options.external_inputs,
                )?;
            }
            if let Some(name) = render_pass.outputs.values().next() {
                last_output = Some(name.clone());
            }
            continue;
        }
        let key = render_pass
            .key
            .as_ref()
            .ok_or_else(|| RenderError::MissingProgram {
                pass: render_pass.name.clone(),
                program: render_pass.program.clone(),
            })?;
        let program = shaders
            .programs
            .get(key)
            .ok_or_else(|| RenderError::MissingProgram {
                pass: render_pass.name.clone(),
                program: key.clone(),
            })?;
        let derivatives = uses_derivatives(&program.ir);
        let state_number = |uniform: &str| {
            let source = aliases
                .get(uniform)
                .and_then(serde_json::Value::as_str)
                .unwrap_or(uniform);
            params.iter().any(|(name, value)| {
                matches!(value, ParamValue::State(_))
                    && effect.params.get(name).is_some_and(|spec| {
                        (matches!(spec.parameter_type.as_str(), "member" | "enum" | "palette")
                            || legacy_1x && spec.parameter_type == "int")
                            && (name == source
                                || spec.uniform.as_deref() == Some(source)
                                || spec.define.as_deref() == Some(source))
                    })
            })
        };
        for _ in 0..repeats {
            execute_pass_with_shaders(
                &program.ir,
                render_pass,
                &pass_uniforms,
                &mut resources,
                options.width,
                options.height,
                &formats,
                effect.external_texture.as_deref(),
                derivatives,
                Some(shaders),
                &state_number,
            )?;
        }
        if let Some(name) = render_pass.outputs.values().next() {
            last_output = Some(name.clone());
        }
    }
    let volume_domain = matches!(
        effect.domain.as_str(),
        "volume-generator" | "volume-filter" | "volume-renderer"
    );
    let image = resources.get("outputTex").cloned().or_else(|| {
        if volume_domain {
            input_bundle.image.clone()
        } else {
            last_output.and_then(|name| resources.get(&name).cloned())
        }
    });
    let volume = bundle_output(
        effect.output_tex3d.as_deref(),
        input_bundle.volume.as_ref(),
        &resources,
    );
    if let Some(output) = image.as_ref() {
        copy_reserved_feedback(effect_id, &reserved_feedback_names, output, &mut resources)?;
    }
    let geometry = bundle_output(
        effect.output_geo.as_deref(),
        input_bundle.geometry.as_ref(),
        &resources,
    );
    let normalized_volume_size = normalized
        .values
        .get("volumeSize")
        .and_then(value_as_positive_u32);
    let volume_size = if effect.domain == "volume-generator" {
        normalized_volume_size.or_else(|| volume.as_ref().map(Surface::width))
    } else {
        input_bundle
            .volume_size
            .or(normalized_volume_size)
            .or_else(|| volume.as_ref().map(Surface::width))
    };
    if matches!(effect.domain.as_str(), "volume-generator" | "volume-filter") {
        let volume = volume.as_ref().ok_or_else(|| RenderError::MissingOutput {
            effect_id: effect_id.into(),
            output: "outputTex3d".into(),
        })?;
        validate_volume_atlas(
            effect_id,
            volume,
            volume_size.unwrap_or(volume.width()),
            false,
        )?;
    } else if image.is_none() && !matches!(effect.domain.as_str(), "loop-begin" | "loop-end") {
        return Err(RenderError::MissingOutput {
            effect_id: effect_id.into(),
            output: "outputTex".into(),
        });
    }
    // The oracle's float surfaces may carry non-finite pixels (the canonical
    // zero-sum convolution kernels divide by a zero kernel weight). The CPU
    // renderer keeps those floats and maps them to 0 only at RGBA8 encode
    // (Surface byteFromFloat), so mirror that contract instead of rejecting
    // the surface: any downstream pass consumes the same NaN floats the
    // oracle's next pass would see.
    *persistent = resources;
    Ok(ChainBundle {
        image,
        volume,
        geometry,
        volume_size,
    })
}

/// Reactive (MIDI/audio) uniform defaults and mesh/external data-texture bindings.
/// Mirrors the upstream pipeline's global-uniform stage (updateGlobalUniforms): the
/// 128-float audio arrays and the MIDI clock counter are bound only for the effects
/// whose kernels declare them, zero-initialized when no external state is supplied.
const REACTIVE_EFFECT_IDS: [&str; 3] = ["synth/roll", "synth/scope", "synth/spectrum"];

fn bind_external_inputs(
    effect_id: &str,
    uniforms: &mut BTreeMap<String, Value>,
    external_inputs: &ExternalInputs,
) -> Result<(), RenderError> {
    if REACTIVE_EFFECT_IDS.contains(&effect_id) {
        let clock_count = external_inputs
            .midi_state
            .as_ref()
            .map_or(0.0_f64, |midi| f64::from(midi.clock_count));
        uniforms.insert("midiClockCount".into(), Value::Float(clock_count));
        // GLSL uniform arrays are zero-initialized when the upstream pipeline has no
        // external state; the CPU kernels index them unconditionally, so always bind
        // 128-float arrays (zeros when no audio state is supplied).
        let zero = vec![Value::Float(0.0); 128];
        let audio = external_inputs.audio_state.as_ref();
        uniforms.insert(
            "audioWaveform".into(),
            audio.map_or_else(
                || Value::Array(zero.clone()),
                |state| {
                    Value::Array(
                        state
                            .waveform
                            .iter()
                            .map(|&v| Value::Float(f64::from(v)))
                            .collect(),
                    )
                },
            ),
        );
        uniforms.insert(
            "audioSpectrum".into(),
            audio.map_or(Value::Array(zero), |state| {
                Value::Array(
                    state
                        .spectrum
                        .iter()
                        .map(|&v| Value::Float(f64::from(v)))
                        .collect(),
                )
            }),
        );
    }
    Ok(())
}

fn bind_external_input_resources(
    effect_id: &str,
    effect: &EffectDefinition,
    external_inputs: &ExternalInputs,
    resources: &mut BTreeMap<String, Surface>,
) -> Result<(), RenderError> {
    let pass_input_names: std::collections::BTreeSet<&str> = effect
        .passes
        .iter()
        .flat_map(|pass| pass.inputs.values())
        .map(String::as_str)
        .collect();
    if REACTIVE_EFFECT_IDS.contains(&effect_id) && pass_input_names.contains("midiNoteGrid") {
        let grid: Vec<f32> = external_inputs
            .midi_state
            .as_ref()
            .map_or_else(|| vec![0.0; 128 * 16 * 4], |midi| midi.note_grid.clone());
        let mut surface =
            Surface::from_f32(128, 16, flip_rgba_rows(&grid, 128, 16)).map_err(|error| {
                RenderError::InvalidGraph {
                    message: format!("midiNoteGrid data texture rejected: {error}"),
                }
            })?;
        surface.set_filter_mode(FilterMode::Nearest);
        resources.insert("midiNoteGrid".into(), surface);
    }
    let mesh_names: Vec<&str> = pass_input_names
        .iter()
        .copied()
        .filter(|name| name.starts_with("global_mesh0_"))
        .collect();
    if mesh_names.is_empty() {
        return Ok(());
    }
    // With no mesh_data, bind the zero mesh upstream samples before an upload.
    let mesh_data: &MeshData = if let Some(mesh_data) = &external_inputs.mesh_data {
        mesh_data
    } else {
        // The zero mesh is constant; a lazily shared instance avoids rebuilding
        // the 256x256 buffers on every pass.
        static EMPTY: std::sync::OnceLock<MeshData> = std::sync::OnceLock::new();
        EMPTY.get_or_init(empty_mesh_data)
    };
    let (tex_width, tex_height, lane_count) = mesh_data.texture_layout()?;
    for (name, data) in [
        ("global_mesh0_positions", &mesh_data.position_data),
        ("global_mesh0_normals", &mesh_data.normal_data),
        ("global_mesh0_uvs", &mesh_data.uv_data),
    ] {
        if mesh_names.contains(&name) {
            let data = data
                .get(..lane_count)
                .ok_or_else(|| RenderError::InvalidGraph {
                    message: format!(
                        "{name} data texture requires {lane_count} floats, got {}",
                        data.len()
                    ),
                })?;
            let mut surface = Surface::from_f32(
                tex_width,
                tex_height,
                flip_rgba_rows(data, tex_width as usize, tex_height as usize),
            )
            .map_err(|error| RenderError::InvalidGraph {
                message: format!("{name} data texture rejected: {error}"),
            })?;
            surface.set_filter_mode(FilterMode::Nearest);
            resources.insert(name.into(), surface);
        }
    }
    Ok(())
}

fn remap_uniform_data(
    values: &BTreeMap<String, Value>,
    inputs: &BTreeMap<String, Surface>,
    width: u32,
    height: u32,
) -> Value {
    // Reference synth/remap packs zone metadata at 2..9, vertex pairs at
    // 10..265, resolution at 266, and zone bounds at 267..274.
    let mut data = vec![Value::Vec(vec![0.0; 4]); 267];
    data.resize(275, Value::Vec(vec![0.0, 0.0, 1.0, 1.0]));
    let background = match values.get("bgColor") {
        Some(Value::Vec(color)) => color.clone(),
        _ => vec![0.0; 3],
    };
    let alpha = match values.get("bgAlpha") {
        Some(Value::Float(value)) => *value as f32,
        Some(Value::Int(value)) => *value as f32,
        _ => 1.0,
    };
    data[0] = Value::Vec(vec![
        *background.first().unwrap_or(&0.0),
        *background.get(1).unwrap_or(&0.0),
        *background.get(2).unwrap_or(&0.0),
        alpha,
    ]);
    let zone_count = match values.get("zoneCount") {
        Some(Value::Int(value)) => *value as f32,
        _ => 0.0,
    };
    let smooth_edge = match values.get("smoothEdge") {
        Some(Value::Float(value)) => *value as f32,
        _ => 0.04,
    };
    data[1] = Value::Vec(vec![zone_count, smooth_edge, 0.0, 0.0]);
    for zone in 0..8 {
        let active = (inputs.contains_key(&format!("zone{zone}Tex"))
            || inputs.contains_key(&format!("zone{zone}_tex"))) as u8 as f32;
        let count = match values.get(&format!("zone{zone}_count")) {
            Some(Value::Int(value)) => *value as f32,
            _ => 0.0,
        };
        let alpha = match values.get(&format!("zone{zone}_alpha")) {
            Some(Value::Float(value)) => *value as f32,
            _ => 1.0,
        };
        data[2 + zone] = Value::Vec(vec![count, active, 0.0, alpha]);
        for pair in 0..32 {
            if let Some(Value::Vec(vertices)) = values.get(&format!("zone{zone}_v{pair}")) {
                data[10 + zone * 32 + pair] = Value::Vec(vertices.clone());
            }
        }
        if let Some(Value::Vec(bounds)) = values.get(&format!("zone{zone}_bounds")) {
            data[267 + zone] = Value::Vec(bounds.clone());
        }
    }
    data[266] = Value::Vec(vec![width as f32, height as f32, 0.0, 0.0]);
    Value::Array(data)
}

struct IterationExecution {
    bundle: ChainBundle,
    shared: BTreeMap<String, Surface>,
    // The chain-scoped loop accumulator a group hands back to the chain.
    chain_accum: Option<Surface>,
}

fn apply_particle_surface_forwarding(
    definition: &EffectDefinition,
    explicit_params: &[String],
    inputs: &mut BTreeMap<String, Surface>,
    particle_surfaces: &mut BTreeMap<String, Surface>,
) {
    let is_particle_emitter = definition.textures.contains_key("global_xyz");
    if is_particle_emitter {
        particle_surfaces.clear();
        for name in ["heightTex", "diffuseTex"] {
            if definition
                .params
                .get(name)
                .is_some_and(|spec| spec.parameter_type == "surface")
            {
                if let Some(surface) = inputs.get(name) {
                    particle_surfaces.insert(name.to_string(), surface.clone());
                }
            }
        }
    } else {
        for name in ["heightTex", "diffuseTex"] {
            if !explicit_params.iter().any(|p| p == name)
                && definition
                    .params
                    .get(name)
                    .is_some_and(|spec| spec.parameter_type == "surface")
            {
                if let Some(surface) = particle_surfaces.get(name) {
                    inputs.insert(name.to_string(), surface.clone());
                }
            }
        }
    }
}

/// The plan owner of a particle group: the emitter step itself, never an
/// earlier labelled step of the joined group. A group may open with a labelled
/// generator (`solid(_id:"bg").pointsEmit(_id:"emit_a", ...)`), and its state is
/// owned by the emitter, so only the step that declares `global_xyz` qualifies.
fn particle_group_owner<'a>(
    steps: &'a [RenderStep],
    catalog: &EffectCatalog,
) -> Option<&'a RenderStep> {
    steps.iter().find(|step| {
        matches!(
            step,
            RenderStep::Effect { effect_id, .. }
                if catalog
                    .effects
                    .get(effect_id)
                    .is_some_and(|definition| definition.textures.contains_key("global_xyz"))
        )
    })
}

#[allow(clippy::too_many_arguments)]
fn execute_iteration_group(
    steps: &[RenderStep],
    group_input: &ChainBundle,
    surfaces: &BTreeMap<String, Surface>,
    options: &RenderOptions,
    cache: &mut CpuTextureCache,
    mut chain_accum: Option<Surface>,
    catalog: &EffectCatalog,
    shaders: &ShaderBundle,
    legacy_1x: bool,
) -> Result<IterationExecution, RenderError> {
    let Some(RenderStep::Effect {
        effect_id: first_id,
        params: first_params,
        ..
    }) = steps.first()
    else {
        return Err(RenderError::InvalidGraph {
            message: "iterated group must begin with an effect".into(),
        });
    };
    // The CPU renderer picks the group's iteration-count owner as the first step
    // whose definition is iterated: a joined group (animated noise3d feeding
    // flow3d) is owned by its later iterated step, not by steps[0].
    let owner_index = steps
        .iter()
        .position(|step| {
            matches!(
                step,
                RenderStep::Effect { effect_id, .. }
                    if catalog
                        .effects
                        .get(effect_id)
                        .is_some_and(|definition| definition.iterated)
            )
        })
        .unwrap_or(0);
    let Some(RenderStep::Effect {
        effect_id: owner_id,
        params: owner_params,
        ..
    }) = steps.get(owner_index)
    else {
        return Err(RenderError::InvalidGraph {
            message: "iterated group must begin with an effect".into(),
        });
    };
    let render_state = Frame::new(options, legacy_1x);
    let requested_count = match group_parameter(
        &catalog.effects[owner_id],
        owner_params,
        "iterationCount",
        render_state,
    )? {
        Some(ParamValue::Int(count)) => count,
        _ => 60,
    };
    // A pass with its own repeat count already performs the requested work in
    // one frame. Do not multiply it by the enclosing group's iteration count.
    let count = if catalog.effects[owner_id]
        .passes
        .iter()
        .any(|pass| pass.execution.contains_key("repeat"))
    {
        requested_count.min(1)
    } else {
        requested_count
    };
    if count <= 0 {
        return Ok(IterationExecution {
            bundle: zero_iteration_bundle(
                &catalog.effects[first_id],
                first_params,
                group_input,
                options,
                shaders,
                legacy_1x,
            )?,
            shared: BTreeMap::new(),
            // A zero-iteration group never touches the loop accumulator, so it
            // stays in the chain scope untouched.
            chain_accum,
        });
    }
    let count = u32::try_from(count).map_err(|_| RenderError::InvalidParameter {
        message: "iterationCount cannot be represented as u32".into(),
    })?;
    // Only multi-step groups inherit the lead step's stateSize (the CPU
    // renderer's groupOwnerStateSize returns undefined for single-step groups).
    // A particle group's owner is its pointsEmit step, which an animated input
    // generator may precede.
    let owner_state_size = if steps.len() > 1 {
        match steps.iter().find(|step| {
            matches!(step, RenderStep::Effect { effect_id, .. }
                if catalog.effects[effect_id].textures.contains_key("global_xyz"))
        }) {
            Some(RenderStep::Effect {
                effect_id, params, ..
            }) => group_parameter(
                &catalog.effects[effect_id],
                params,
                "stateSize",
                render_state,
            )?,
            Some(_) => None,
            None => group_parameter(
                &catalog.effects[first_id],
                first_params,
                "stateSize",
                render_state,
            )?,
        }
    } else {
        None
    };
    let mut states = vec![BTreeMap::<String, Surface>::new(); steps.len()];
    let mut shared = BTreeMap::<String, Surface>::new();
    let mut declared_particle_textures = BTreeMap::new();
    for step in steps {
        let RenderStep::Effect { effect_id, .. } = step else {
            continue;
        };
        let definition = &catalog.effects[effect_id];
        for (name, spec) in &definition.textures {
            if is_shared_global_texture(definition, name, legacy_1x) {
                declared_particle_textures
                    .entry(name.clone())
                    .or_insert_with(|| spec.clone());
            }
        }
    }
    let loop_group = catalog.effects[owner_id].loop_role.as_deref() == Some("begin");
    if loop_group {
        // A joined generator produces the loop's input inside the first tick.
        let (width, height) = group_input
            .image
            .as_ref()
            .map_or((options.width, options.height), |image| {
                (image.width(), image.height())
            });
        // Upstream scopes the loop accumulator by chain (a global that different
        // effects share keeps its chain scope), so a second loop region in the
        // same chain continues the first region's feedback surface instead of a
        // zeroed one. An inherited surface of the wrong size (cannot arise in one
        // chain's image stream, but guarded) is released and re-created.
        let wrong_size = chain_accum
            .as_ref()
            .is_some_and(|accum| accum.width() != width || accum.height() != height);
        if wrong_size {
            chain_accum = None;
        }
        let accum = match chain_accum.take() {
            Some(accum) => accum,
            None => Surface::new(width, height)?,
        };
        shared.insert("global_accum".into(), accum);
    }
    let mut final_output = group_input.clone();
    run_group_frames(count, options.time, legacy_1x, |frame| {
        let mut step_input = group_input.clone();
        let mut particle_surfaces = BTreeMap::<String, Surface>::new();
        for (index, step) in steps.iter().enumerate() {
            let RenderStep::Effect {
                effect_id,
                params,
                surface_params,
                explicit_params,
                inherited_seeds,
                step_index,
                state_key,
                media_texture_id,
                inline_starter,
                ..
            } = step
            else {
                return Err(RenderError::InvalidGraph {
                    message: "iteration group cannot contain read/write".into(),
                });
            };
            let definition = &catalog.effects[effect_id];
            let mut params = params.clone();
            inherit_group_state_size(index, definition, owner_state_size.as_ref(), &mut params);
            if !explicit_params
                .iter()
                .chain(inherited_seeds)
                .any(|name| name == "seed")
            {
                params.remove("seed");
            }
            // Automation-driven params (`osc(...)`) re-resolve against each
            // iteration's own normalized time: the iteration loop rewinds time
            // to emulate the upstream frames the persistent-texture feedback
            // accumulated, so an automation param must read the same
            // per-iteration time the kernels receive.
            let params =
                resolve_effect_automation_for_edition(definition, &params, frame.time, legacy_1x);
            let normalized = normalize_parameters_with_shaders(
                definition,
                &params,
                options.seed,
                Some(shaders),
                Some(render_state.at(frame)),
            )?;
            ensure_group_particle_resources(
                definition,
                &normalized.values,
                &declared_particle_textures,
                &mut shared,
                options,
                legacy_1x,
            )?;
            for (name, surface) in &shared {
                if is_shared_global_texture(definition, name, legacy_1x) {
                    states[index].insert(name.clone(), surface.clone());
                }
            }
            let mut inputs = BTreeMap::new();
            if let Some(image) = &step_input.image {
                inputs.insert("inputTex".into(), image.clone());
            }
            for (parameter, binding) in surface_params {
                let input = match binding {
                    SurfaceBinding::Current => step_input.image.clone().ok_or_else(|| {
                        RenderError::MissingSurfaceInput {
                            effect_id: effect_id.clone(),
                            parameter: parameter.clone(),
                            surface: "inputTex".into(),
                        }
                    })?,
                    SurfaceBinding::Surface(surface) => {
                        surfaces.get(surface).cloned().ok_or_else(|| {
                            RenderError::MissingSurfaceInput {
                                effect_id: effect_id.clone(),
                                parameter: parameter.clone(),
                                surface: surface.clone(),
                            }
                        })?
                    }
                };
                inputs.insert(parameter.clone(), input);
            }
            if *inline_starter {
                bind_inline_starter_surface_input(
                    definition,
                    &step_input,
                    surface_params,
                    explicit_params,
                    &mut inputs,
                );
            }
            apply_particle_surface_forwarding(
                definition,
                explicit_params,
                &mut inputs,
                &mut particle_surfaces,
            );
            let iteration_options = RenderOptions {
                time: frame.time,
                frame: frame.frame,
                delta_time: frame.delta_time,
                ..options.clone()
            };
            step_input = execute_effect_bundle_with_state(
                effect_id,
                &params,
                &inputs,
                &step_input,
                &iteration_options,
                &mut states[index],
                cache,
                catalog,
                shaders,
                render_state.at(frame),
                *inline_starter,
                Some(StepMediaLookup {
                    media_texture_id: media_texture_id.as_deref(),
                    state_key: state_key.as_deref(),
                    step_index: *step_index,
                }),
            )?;
            for (name, surface) in &states[index] {
                if is_shared_global_texture(definition, name, legacy_1x) {
                    shared.insert(name.clone(), surface.clone());
                }
            }
        }
        final_output = step_input;
        Ok(())
    })?;
    // The loop accumulator is chain-scoped: hand it to the chain's next loop
    // region instead of releasing it with the group's other scratch resources.
    // A non-loop iterated group never touches it, so the chain scope keeps it.
    let chain_accum = shared.remove("global_accum").or(chain_accum);
    Ok(IterationExecution {
        bundle: final_output,
        shared,
        chain_accum,
    })
}

fn group_parameter(
    definition: &EffectDefinition,
    params: &BTreeMap<String, ParamValue>,
    name: &str,
    frame: Frame,
) -> Result<Option<ParamValue>, RenderError> {
    let value = params.get(name);
    if let Some(descriptor @ ParamValue::Automation(_)) = value {
        let single = BTreeMap::from([(name.to_owned(), descriptor.clone())]);
        return Ok(resolve_effect_automation_for_edition(
            definition,
            &single,
            frame.time as f32,
            frame.legacy,
        )
        .remove(name));
    }
    if let (Some(ParamValue::State(state)), Some(spec)) = (value, definition.params.get(name)) {
        let value = state.resolve(frame, definition, name, spec)?;
        return Ok(Some(match value {
            Value::Int(n) => ParamValue::Int(n),
            Value::Float(n) if !n.is_finite() && name == "iterationCount" => return Ok(None),
            Value::Float(n) => ParamValue::Int(n as i32),
            _ => {
                return Err(RenderError::InvalidParameter {
                    message: format!("Expected integer state for '{name}'"),
                });
            }
        }));
    }
    Ok(value.cloned())
}

fn run_group_frames(
    count: u32,
    time: f32,
    legacy_1x: bool,
    mut execute: impl FnMut(crate::iteration::IterationFrame) -> Result<(), RenderError>,
) -> Result<(), RenderError> {
    for frame in iteration_schedule_for_edition(count, time, legacy_1x) {
        execute(frame)?;
    }
    Ok(())
}

// A texture dimension spec reading the group's shared `stateSize` through the `inherit: true`
// flag (upstream's inherited texture dimension): it resolves against the scope's stateSize —
// `pointsEmit`'s value — and never the behavior's own default over it. Every particle behavior's
// `global_<behavior>_base_color` memory is sized this way, and several behaviors (flock,
// hydraulic, lenia, physarum) declare no `stateSize` global of their own.
fn declares_inherited_state_size_textures(definition: &crate::catalog::EffectDefinition) -> bool {
    definition.textures.values().any(|texture| {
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
    })
}

fn inherit_group_state_size(
    index: usize,
    definition: &crate::catalog::EffectDefinition,
    owner_state_size: Option<&ParamValue>,
    params: &mut BTreeMap<String, ParamValue>,
) {
    // Mirrors upstream's initializeGroupStepState: a joined step's stateSize is
    // forcibly overridden to the owner's normalized value whenever the step
    // declares a stateSize param at all — or when its own textures read the
    // scope's stateSize through an `inherit: true` dimension (a joining
    // behavior's base-color memory). A step with no declared stateSize that
    // still declares inherited-stateSize textures falls back to the synthetic
    // particle-state size (256) when nothing to inherit exists.
    let declares_state_size = params.contains_key("stateSize");
    let declares_inherited = declares_inherited_state_size_textures(definition);
    if index > 0 {
        if owner_state_size.is_some() && (declares_state_size || declares_inherited) {
            if let Some(size) = owner_state_size {
                params.insert("stateSize".into(), size.clone());
            }
        }
    } else if !declares_state_size && declares_inherited {
        params.insert("stateSize".into(), ParamValue::Int(256));
    }
}

fn particle_texture_format(name: &str) -> Option<TextureFormat> {
    match name {
        "global_xyz" | "global_vel" => Some(TextureFormat::Rgba32f),
        "global_rgba" => Some(TextureFormat::Rgba8),
        "global_life_data" => Some(TextureFormat::Rgba16f),
        name if is_particle_state_name(name) => Some(TextureFormat::Rgba16f),
        _ => None,
    }
}

fn ensure_group_particle_resources(
    effect: &crate::catalog::EffectDefinition,
    values: &BTreeMap<String, Value>,
    declared_textures: &BTreeMap<String, serde_json::Value>,
    shared: &mut BTreeMap<String, Surface>,
    options: &RenderOptions,
    legacy_1x: bool,
) -> Result<(), RenderError> {
    let referenced = effect
        .passes
        .iter()
        .flat_map(|pass| pass.inputs.values().chain(pass.outputs.values()))
        .filter(|name| *name != "global_accum" && is_shared_global_texture(effect, name, legacy_1x))
        .cloned()
        .collect::<std::collections::BTreeSet<_>>();
    for name in referenced {
        if shared.contains_key(&name) {
            continue;
        }
        let fallback;
        let spec = if let Some(spec) = declared_textures.get(&name) {
            spec
        } else {
            let state_size = values
                .get("stateSize")
                .and_then(value_as_positive_u32)
                .unwrap_or(256);
            fallback = serde_json::json!({"width": state_size, "height": state_size});
            &fallback
        };
        let (width, height) =
            texture_dimensions(spec, values, options.width, options.height, shared)?;
        shared.insert(name, Surface::new(width, height)?);
    }
    Ok(())
}

fn copy_reserved_feedback(
    effect_id: &str,
    names: &[String],
    output: &Surface,
    resources: &mut BTreeMap<String, Surface>,
) -> Result<(), RenderError> {
    let Some(name) = names.first() else {
        return Ok(());
    };
    let feedback = &resources[RESERVED_FEEDBACK_RESOURCE];
    if feedback.width() != output.width() || feedback.height() != output.height() {
        return Err(RenderError::InvalidGraph {
            message: format!(
                "{effect_id} {name} ({}x{}) must match the step's output ({}x{})",
                feedback.width(),
                feedback.height(),
                output.width(),
                output.height()
            ),
        });
    }
    resources
        .get_mut(RESERVED_FEEDBACK_RESOURCE)
        .expect("reserved feedback resource was preallocated")
        .data_mut()
        .copy_from_slice(output.data());
    Ok(())
}

fn ensure_reserved_feedback(
    names: &[String],
    expected: (u32, u32),
    resources: &mut BTreeMap<String, Surface>,
) -> Result<(), RenderError> {
    if !names.is_empty() && !resources.contains_key(RESERVED_FEEDBACK_RESOURCE) {
        resources.insert(
            RESERVED_FEEDBACK_RESOURCE.into(),
            Surface::new(expected.0, expected.1)?,
        );
    }
    Ok(())
}

fn inherit_volume_size(
    effect_id: &str,
    effect: &crate::catalog::EffectDefinition,
    normalized: &mut crate::pass_runner::NormalizedParameters,
    input: &ChainBundle,
    legacy_1x: bool,
    inline_starter: bool,
) -> Result<(), RenderError> {
    let Some(volume) = &input.volume else {
        return Ok(());
    };
    let may_inherit = match effect.domain.as_str() {
        "volume-filter" | "volume-renderer" => true,
        "volume-generator" => legacy_1x || (!inline_starter && effect.iterated),
        _ => false,
    };
    if !may_inherit || !normalized.values.contains_key("volumeSize") {
        return Ok(());
    }
    let size = volume.width();
    validate_volume_atlas(effect_id, volume, size, true)?;
    let value = Value::Int(i32::try_from(size).map_err(|_| RenderError::InvalidGraph {
        message: format!("{effect_id} volume width {size} cannot bind to volumeSize"),
    })?);
    normalized.values.insert("volumeSize".into(), value.clone());
    if let Some(spec) = effect.params.get("volumeSize") {
        if let Some(uniform) = &spec.uniform {
            normalized.uniforms.insert(uniform.clone(), value.clone());
        }
        if let Some(define) = &spec.define {
            normalized.uniforms.insert(define.clone(), value);
        }
    }
    Ok(())
}

fn validate_frame_dimensions(width: u32, height: u32) -> Result<(), RenderError> {
    if width == 0 || height == 0 {
        return Err(RenderError::Surface(SurfaceError::ZeroDimension {
            dimension: if width == 0 { "width" } else { "height" },
        }));
    }
    Ok(())
}

fn validate_volume_atlas(
    effect_id: &str,
    volume: &Surface,
    size: u32,
    input: bool,
) -> Result<(), RenderError> {
    let height = size
        .checked_mul(size)
        .ok_or_else(|| RenderError::InvalidGraph {
            message: format!("{effect_id} volume atlas dimensions overflow for size {size}"),
        })?;
    if volume.width() != size || volume.height() != height {
        return Err(RenderError::InvalidGraph {
            message: format!(
                "{effect_id} {}volume atlas expected {size}x{height}, received {}x{}",
                if input { "input " } else { "" },
                volume.width(),
                volume.height()
            ),
        });
    }
    Ok(())
}

fn value_as_positive_u32(value: &Value) -> Option<u32> {
    let value = match value {
        Value::Int(value) => i64::from(*value),
        Value::Uint(value) => i64::from(*value),
        Value::Float(value) if value.is_finite() && value.fract() == 0.0 => *value as i64,
        _ => return None,
    };
    u32::try_from(value).ok().filter(|value| *value > 0)
}

fn bundle_output(
    name: Option<&str>,
    input: Option<&Surface>,
    resources: &BTreeMap<String, Surface>,
) -> Option<Surface> {
    match name {
        None | Some("inputTex" | "inputTex3d" | "inputGeo") => input.cloned(),
        Some(name) => resources.get(name).cloned(),
    }
}

fn allocate_declared_surface(
    effect: &crate::catalog::EffectDefinition,
    name: &str,
    values: &BTreeMap<String, Value>,
    resources: &BTreeMap<String, Surface>,
    options: &RenderOptions,
) -> Result<Surface, RenderError> {
    let spec = effect
        .textures
        .get(name)
        .ok_or_else(|| RenderError::InvalidGraph {
            message: format!("effect output {name:?} has no allocatable texture declaration"),
        })?;
    let (width, height) =
        texture_dimensions(spec, values, options.width, options.height, resources)?;
    Ok(Surface::new(width, height)?)
}

fn bind_inline_starter_surface_input(
    effect: &crate::catalog::EffectDefinition,
    incoming: &ChainBundle,
    surface_params: &BTreeMap<String, SurfaceBinding>,
    explicit_params: &[String],
    inputs: &mut BTreeMap<String, Surface>,
) {
    let Some(image) = &incoming.image else {
        return;
    };
    // Avoid double-binding when compile_dsl already bound the first unset
    // surface input to SurfaceBinding::Current.
    if surface_params.iter().any(|(name, binding)| {
        matches!(binding, SurfaceBinding::Current)
            && effect
                .params
                .get(name)
                .is_some_and(|spec| spec.parameter_type == "surface")
    }) {
        return;
    }
    for name in &effect.param_names {
        let Some(spec) = effect.params.get(name) else {
            continue;
        };
        if spec.parameter_type != "surface" {
            continue;
        }
        if surface_params.contains_key(name) || explicit_params.iter().any(|p| p == name) {
            continue;
        }
        inputs.insert(name.clone(), image.clone());
        if let Some(texture_name) = spec
            .metadata
            .get("texture")
            .and_then(serde_json::Value::as_str)
        {
            inputs.insert(texture_name.to_string(), image.clone());
        }
        return;
    }
}

fn seed_typed_resources(
    effect_id: &str,
    effect: &crate::catalog::EffectDefinition,
    values: &BTreeMap<String, Value>,
    input: &ChainBundle,
    resources: &mut BTreeMap<String, Surface>,
    options: &RenderOptions,
) -> Result<(), RenderError> {
    for name in &effect.param_names {
        let parameter_type = effect.params[name].parameter_type.as_str();
        if !matches!(parameter_type, "volume" | "geometry") {
            continue;
        }
        if resources.contains_key(name) {
            continue;
        }
        let incoming = if parameter_type == "volume" {
            input.volume.as_ref()
        } else {
            input.geometry.as_ref()
        };
        if let Some(incoming) = incoming {
            resources.insert(name.clone(), incoming.clone());
            continue;
        }
        let output_name = if parameter_type == "volume" {
            effect.output_tex3d.as_deref()
        } else {
            effect.output_geo.as_deref()
        };
        let Some(output_name) = output_name.filter(|name| effect.textures.contains_key(*name))
        else {
            return Err(RenderError::InvalidGraph {
                message: format!(
                    "{effect_id} parameter {name:?} requires a {parameter_type} input"
                ),
            });
        };
        let starter = allocate_declared_surface(effect, output_name, values, resources, options)?;
        resources.insert(name.clone(), starter);
    }
    Ok(())
}

fn zero_iteration_bundle(
    effect: &crate::catalog::EffectDefinition,
    params: &BTreeMap<String, ParamValue>,
    input: &ChainBundle,
    options: &RenderOptions,
    shaders: &ShaderBundle,
    legacy_1x: bool,
) -> Result<ChainBundle, RenderError> {
    if input.image.is_some() || input.volume.is_some() || input.geometry.is_some() {
        return Ok(input.clone());
    }
    if effect.domain == "volume-generator" {
        let params = resolve_effect_automation_for_edition(effect, params, options.time, legacy_1x);
        let normalized = normalize_parameters_with_shaders(
            effect,
            &params,
            options.seed,
            Some(shaders),
            Some(Frame::new(options, legacy_1x)),
        )?;
        let resources = BTreeMap::new();
        let output = effect
            .output_tex3d
            .as_deref()
            .ok_or_else(|| RenderError::MissingOutput {
                effect_id: format!("{}/{}", effect.namespace, effect.func),
                output: "outputTex3d".into(),
            })?;
        let volume =
            allocate_declared_surface(effect, output, &normalized.values, &resources, options)?;
        let geometry = effect
            .output_geo
            .as_deref()
            .filter(|name| *name != "inputGeo" && effect.textures.contains_key(*name))
            .map(|name| {
                allocate_declared_surface(effect, name, &normalized.values, &resources, options)
            })
            .transpose()?;
        let volume_size = normalized
            .values
            .get("volumeSize")
            .and_then(value_as_positive_u32)
            .or(Some(volume.width()));
        validate_volume_atlas(
            &format!("{}/{}", effect.namespace, effect.func),
            &volume,
            volume_size.unwrap(),
            false,
        )?;
        return Ok(ChainBundle {
            image: None,
            volume: Some(volume),
            geometry,
            volume_size,
        });
    }
    Ok(ChainBundle {
        image: Some(Surface::new(options.width, options.height)?),
        ..ChainBundle::default()
    })
}

fn texture_format(name: &str) -> Result<TextureFormat, RenderError> {
    match name {
        "rgba8" | "rgba8unorm" => Ok(TextureFormat::Rgba8),
        "rgba16f" | "rgba16float" => Ok(TextureFormat::Rgba16f),
        "rgba32f" | "rgba32float" => Ok(TextureFormat::Rgba32f),
        _ => Err(RenderError::InvalidGraph {
            message: format!("unknown texture format {name:?}"),
        }),
    }
}

fn uses_derivatives(program: &crate::catalog::ProgramIr) -> bool {
    let mut found = false;
    for function in &program.functions {
        for statement in &function.body {
            statement.visit_expressions(&mut |expression| {
                if let Expression::Call { target, .. } = expression {
                    if matches!(
                        target.as_str(),
                        "builtin:dFdx" | "builtin:dFdy" | "builtin:fwidth"
                    ) {
                        found = true;
                    }
                }
            });
        }
    }
    found
}

#[cfg(test)]
mod cache_tests {
    use std::collections::BTreeMap;

    use super::{
        ChainBundle, CpuRenderer, CpuTextureCache, RenderError, copy_reserved_feedback,
        ensure_group_particle_resources, ensure_reserved_feedback, execute_iteration_group,
        inherit_group_state_size, particle_group_owner, particle_texture_format,
        remap_uniform_data, run_group_frames, trace_particle_group,
    };
    use crate::catalog::{EffectDefinition, effect_catalog, shader_bundle};
    use crate::draw_ops::execute_draw_pass;
    use crate::dsl::compile_dsl;
    use crate::pass_runner::{RESERVED_FEEDBACK_RESOURCE, execute_pass, resource_surface};
    use crate::{ParamValue, RenderOptions, Surface, TextureFormat, Value};

    fn literal(value_type: &str, value: serde_json::Value) -> serde_json::Value {
        serde_json::json!({"kind":"literal","type":value_type,"value":value,"source":null})
    }

    #[test]
    fn state_parameters_leave_allocated_texture_dimensions_fixed() {
        let catalog = effect_catalog().unwrap();
        for (body, id, name) in [
            (
                "solid().pointsEmit(stateSize: () => 128).pointsRender()",
                "render/pointsEmit",
                "stateSize",
            ),
            (
                "noise3d(volumeSize: () => 8).render3d()",
                "synth3d/noise3d",
                "volumeSize",
            ),
        ] {
            let source = format!("search synth, synth3d, render\n{body}.write(o0)\nrender(o0)");
            let plan = compile_dsl(&source, "dimensions").unwrap();
            let params = plan.chains[0]
                .steps
                .iter()
                .find_map(|step| match step {
                    super::RenderStep::Effect {
                        effect_id, params, ..
                    } if effect_id == id => Some(params),
                    _ => None,
                })
                .unwrap();
            let def = &catalog.effects[id];
            for frame in [0, 7] {
                let options = RenderOptions {
                    frame,
                    ..Default::default()
                };
                let state = super::Frame::new(&options, false);
                let value = super::group_parameter(def, params, name, state).unwrap();
                let expected = def.params[name].default.as_f64().unwrap() as i32;
                assert_eq!(value, Some(ParamValue::Int(expected)), "{id}");
                let values = super::normalize_parameters_with_shaders(
                    def,
                    params,
                    options.seed,
                    None,
                    Some(state),
                )
                .unwrap();
                assert_eq!(values.values[name], Value::Int(expected));
                assert!(matches!(params[name], ParamValue::State(_)));
            }
        }
    }

    fn inherited_state_size_definition() -> EffectDefinition {
        EffectDefinition {
            namespace: "points".into(),
            func: "test".into(),
            kind: "filter".into(),
            domain: "image".into(),
            starter: None,
            params: Default::default(),
            param_names: Vec::new(),
            textures: serde_json::from_value(serde_json::json!({
                "global_test_base_color": {
                    "width": {"param": "stateSize", "inherit": true},
                    "height": {"param": "stateSize", "inherit": true},
                    "format": "rgba8"
                }
            }))
            .unwrap(),
            passes: Vec::new(),
            iterated: false,
            external_texture: None,
            output_tex3d: None,
            output_geo: None,
            loop_role: None,
            param_aliases: None,
            draw_keys: BTreeMap::new(),
            cooperating_groups: None,
            format: None,
            tiling: None,
            loop_level: None,
        }
    }

    #[test]
    fn joined_group_steps_inherit_owner_state_size_and_first_steps_fall_back_to_256() {
        let definition = inherited_state_size_definition();
        // A joined step (index > 0) inherits the owner's normalized stateSize.
        let mut joined = BTreeMap::new();
        inherit_group_state_size(1, &definition, Some(&ParamValue::Int(64)), &mut joined);
        assert_eq!(joined.get("stateSize"), Some(&ParamValue::Int(64)));

        // The owner step (index 0) with no declared stateSize falls back to the
        // synthetic particle-state size.
        let mut owner = BTreeMap::new();
        inherit_group_state_size(0, &definition, None, &mut owner);
        assert_eq!(owner.get("stateSize"), Some(&ParamValue::Int(256)));

        // A joined step with nothing to inherit stays untouched.
        let mut unjoined = BTreeMap::new();
        inherit_group_state_size(1, &definition, None, &mut unjoined);
        assert_eq!(unjoined.get("stateSize"), None);
    }

    fn identifier(value_type: &str, name: &str, storage: &str) -> serde_json::Value {
        serde_json::json!({"kind":"identifier","type":value_type,"name":name,"storage":storage})
    }

    fn dual_feedback_program() -> crate::catalog::ProgramIr {
        let sample = |name: &str| {
            serde_json::json!({
                "kind":"call", "type":"vec4", "name":"texture", "target":"builtin:texture",
                "arguments":[
                    identifier("sampler2D", name, "uniform"),
                    {"kind":"construct", "type":"vec2", "arguments":[literal("float", serde_json::json!(0.5))]}
                ]
            })
        };
        serde_json::from_value(serde_json::json!({
            "outputs":["fragColor"], "varyings":["v_texCoord"], "structs":[],
            "uniforms":[
                {"name":"previousSelf","type":"sampler2D","initializer":null,"arraySize":null},
                {"name":"previousFeedback","type":"sampler2D","initializer":null,"arraySize":null}
            ],
            "globals":[{"name":"fragColor","type":"vec4","initializer":null,"arraySize":null}],
            "functions":[{
                "name":"main", "mangledName":"main__void", "returnType":"void", "parameters":[],
                "body":[{"kind":"expression","expression":{
                    "kind":"assignment", "type":"vec4", "operator":"=",
                    "lvalue":identifier("vec4", "fragColor", "global"),
                    "value":{"kind":"binary","type":"vec4","operator":"+","left":sample("previousSelf"),"right":sample("previousFeedback")}
                }}]
            }]
        }))
        .unwrap()
    }

    #[test]
    fn cache_hit_refreshes_lru_recency() {
        let mut cache = CpuTextureCache::new(2 * 1024);
        let surface = || Surface::new(8, 8).unwrap();
        cache.insert("a".into(), surface());
        cache.insert("b".into(), surface());
        assert!(cache.get("a").is_some());
        cache.insert("c".into(), surface());
        assert!(cache.get("a").is_some());
        assert!(cache.get("b").is_none());
        assert!(cache.get("c").is_some());
    }

    #[test]
    fn reserved_aliases_share_one_canonical_surface_through_pass_execution() {
        let mut resources = BTreeMap::new();
        let names = vec!["selfTex".to_string(), "feedback".to_string()];
        ensure_reserved_feedback(&names, (1, 1), &mut resources).unwrap();
        assert_eq!(resources.len(), 1);
        assert!(resources.contains_key(RESERVED_FEEDBACK_RESOURCE));
        resources
            .get_mut(RESERVED_FEEDBACK_RESOURCE)
            .unwrap()
            .data_mut()
            .copy_from_slice(&[0.25, 0.0, 0.0, 1.0]);
        let allocation = resources[RESERVED_FEEDBACK_RESOURCE].data().as_ptr();
        assert_eq!(
            resource_surface(&resources, "selfTex")
                .unwrap()
                .data()
                .as_ptr(),
            allocation
        );
        assert_eq!(
            resource_surface(&resources, "feedback")
                .unwrap()
                .data()
                .as_ptr(),
            allocation
        );

        let pass = crate::catalog::RenderPass {
            name: "dualFeedback".into(),
            program: "dualFeedback".into(),
            key: None,
            inputs: BTreeMap::from([
                ("previousSelf".into(), "selfTex".into()),
                ("previousFeedback".into(), "feedback".into()),
            ]),
            outputs: BTreeMap::from([("fragColor".into(), "outputTex".into())]),
            execution: BTreeMap::new(),
        };
        execute_pass(
            &dual_feedback_program(),
            &pass,
            &BTreeMap::new(),
            &mut resources,
            1,
            1,
            &BTreeMap::from([("outputTex".into(), TextureFormat::Rgba32f)]),
            None,
            false,
        )
        .unwrap();
        assert_eq!(resources["outputTex"].data()[0], 0.5);
        let output = resources["outputTex"].clone();
        copy_reserved_feedback("filter/dualFeedback", &names, &output, &mut resources).unwrap();
        assert_eq!(
            resources[RESERVED_FEEDBACK_RESOURCE].data().as_ptr(),
            allocation
        );
        assert_eq!(resources[RESERVED_FEEDBACK_RESOURCE].data()[0], 0.5);
        assert_eq!(
            resources
                .keys()
                .filter(|name| {
                    matches!(name.as_str(), "selfTex" | "feedback")
                        || name.as_str() == RESERVED_FEEDBACK_RESOURCE
                })
                .count(),
            1
        );

        let mut mismatch = BTreeMap::from([(
            RESERVED_FEEDBACK_RESOURCE.into(),
            Surface::new(2, 2).unwrap(),
        )]);
        let error = copy_reserved_feedback(
            "filter/selfTexSizeMismatch",
            &names,
            &Surface::new(5, 5).unwrap(),
            &mut mismatch,
        )
        .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("selfTex (2x2) must match the step's output (5x5)")
        );
    }

    #[test]
    fn synthetic_undeclared_particle_resources_use_state_size_formats_and_persist() {
        let effect: EffectDefinition = serde_json::from_value(serde_json::json!({
            "namespace": "points",
            "func": "synthetic",
            "kind": "filter",
            "domain": "image",
            "params": {},
            "paramNames": [],
            "textures": {},
            "passes": [{
                "name": "agent",
                "program": "agent",
                "key": "points/synthetic:agent",
                "inputs": {
                    "xyzTex": "global_xyz",
                    "velTex": "global_vel",
                    "rgbaTex": "global_rgba",
                    "lifeTex": "global_life_data",
                    "trailTex": "global_synthetic_trail"
                },
                "outputs": {}
            }],
            "iterated": true,
            "externalTexture": null,
            "outputTex3d": null,
            "outputGeo": null,
            "loopRole": null
        }))
        .unwrap();
        let values = BTreeMap::from([("stateSize".into(), Value::Int(3))]);
        let mut shared = BTreeMap::new();
        ensure_group_particle_resources(
            &effect,
            &values,
            &BTreeMap::new(),
            &mut shared,
            &RenderOptions::default(),
            true,
        )
        .unwrap();
        for name in [
            "global_xyz",
            "global_vel",
            "global_rgba",
            "global_life_data",
            "global_synthetic_trail",
        ] {
            assert_eq!(
                (shared[name].width(), shared[name].height()),
                (3, 3),
                "{name}"
            );
        }
        assert_eq!(
            particle_texture_format("global_xyz"),
            Some(TextureFormat::Rgba32f)
        );
        assert_eq!(
            particle_texture_format("global_vel"),
            Some(TextureFormat::Rgba32f)
        );
        assert_eq!(
            particle_texture_format("global_rgba"),
            Some(TextureFormat::Rgba8)
        );
        assert_eq!(
            particle_texture_format("global_life_data"),
            Some(TextureFormat::Rgba16f)
        );
        assert_eq!(
            particle_texture_format("global_synthetic_trail"),
            Some(TextureFormat::Rgba16f)
        );

        shared.get_mut("global_xyz").unwrap().data_mut()[0] = 0.75;
        let allocation = shared["global_xyz"].data().as_ptr();
        ensure_group_particle_resources(
            &effect,
            &BTreeMap::from([("stateSize".into(), Value::Int(5))]),
            &BTreeMap::new(),
            &mut shared,
            &RenderOptions::default(),
            true,
        )
        .unwrap();
        assert_eq!(shared["global_xyz"].data().as_ptr(), allocation);
        assert_eq!(shared["global_xyz"].data()[0], 0.75);
        assert_eq!(
            (shared["global_xyz"].width(), shared["global_xyz"].height()),
            (3, 3)
        );

        let only_xyz: EffectDefinition = serde_json::from_value(serde_json::json!({
            "namespace": "points", "func": "defaultSize", "kind": "filter", "domain": "image",
            "params": {}, "paramNames": [], "textures": {}, "iterated": true,
            "externalTexture": null, "outputTex3d": null, "outputGeo": null, "loopRole": null,
            "passes": [{"name":"agent", "program":"agent", "key":"points/defaultSize:agent",
                "inputs":{"xyzTex":"global_xyz"}, "outputs":{}}]
        }))
        .unwrap();
        let mut default_shared = BTreeMap::new();
        ensure_group_particle_resources(
            &only_xyz,
            &BTreeMap::new(),
            &BTreeMap::new(),
            &mut default_shared,
            &RenderOptions::default(),
            false,
        )
        .unwrap();
        assert_eq!(
            (
                default_shared["global_xyz"].width(),
                default_shared["global_xyz"].height()
            ),
            (256, 256)
        );
    }

    #[test]
    fn production_particle_groups_size_undeclared_state_and_reset_seeded_owners() {
        let options = |seed| RenderOptions {
            width: 2,
            height: 2,
            seed,
            ..RenderOptions::default()
        };
        let group_input = ChainBundle {
            image: Some(Surface::new(2, 2).unwrap()),
            ..ChainBundle::default()
        };
        let plan = compile_dsl(
            "search synth,points; solid().attractor(stateSize:4,iterationCount:1).write(o0)",
            "<particle-production-test>",
        )
        .unwrap();
        let mut cache = CpuTextureCache::new(0);
        let catalog = effect_catalog().unwrap();
        let shaders = shader_bundle().unwrap();
        let execution = execute_iteration_group(
            &plan.chains[0].steps[1..2],
            &group_input,
            &BTreeMap::new(),
            &options(1),
            &mut cache,
            None,
            catalog,
            shaders,
            false,
        )
        .unwrap();
        for name in ["global_xyz", "global_vel", "global_rgba"] {
            assert_eq!(
                (
                    execution.shared[name].width(),
                    execution.shared[name].height()
                ),
                (4, 4),
                "{name} must not bind or render through the 1x1 fallback"
            );
        }
        assert_eq!((execution.bundle.image.unwrap().width(), 2), (2, 2));

        let emitter_plan = compile_dsl(
            "search synth,render; solid().pointsEmit(stateSize:64,iterationCount:1).write(o0)",
            "<particle-owner-reset-test>",
        )
        .unwrap();
        let first = execute_iteration_group(
            &emitter_plan.chains[0].steps[1..2],
            &group_input,
            &BTreeMap::new(),
            &options(1),
            &mut cache,
            None,
            catalog,
            shaders,
            false,
        )
        .unwrap();
        let first_xyz = first.shared["global_xyz"].clone();
        let first_allocation = first.shared["global_xyz"].data().as_ptr();
        let changed = execute_iteration_group(
            &emitter_plan.chains[0].steps[1..2],
            &group_input,
            &BTreeMap::new(),
            &options(9),
            &mut cache,
            None,
            catalog,
            shaders,
            false,
        )
        .unwrap();
        let repeated = execute_iteration_group(
            &emitter_plan.chains[0].steps[1..2],
            &group_input,
            &BTreeMap::new(),
            &options(1),
            &mut cache,
            None,
            catalog,
            shaders,
            false,
        )
        .unwrap();
        assert_ne!(first_xyz, changed.shared["global_xyz"]);
        assert_eq!(first_xyz, repeated.shared["global_xyz"]);
        assert_ne!(
            first_allocation,
            changed.shared["global_xyz"].data().as_ptr()
        );
    }

    #[test]
    fn two_particle_owners_are_isolated_seed_sensitive_and_repeatable() {
        let source = |second_seed| {
            format!(
                "search synth,render; solid(color:#000).pointsEmit(seed:1,stateSize:64,iterationCount:1).write(o0); solid(color:#000).pointsEmit(seed:{second_seed},stateSize:64,iterationCount:1).write(o1); render(o1)"
            )
        };
        let plan = |second_seed| compile_dsl(&source(second_seed), "<two-owner-test>").unwrap();
        let options = RenderOptions {
            width: 4,
            height: 4,
            time: 0.25,
            seed: 1,
            ..RenderOptions::default()
        };
        let mut renderer = CpuRenderer::new().unwrap();
        let first = renderer.render_plan_with_trace(plan(2), &options).unwrap();
        let changed = renderer.render_plan_with_trace(plan(9), &options).unwrap();
        let repeated = renderer.render_plan_with_trace(plan(2), &options).unwrap();
        assert_eq!(
            (first.result.surface.width(), first.result.surface.height()),
            (4, 4)
        );
        assert_eq!(first.particle_groups.len(), 2);
        assert_eq!(changed.particle_groups.len(), 2);
        assert_eq!(repeated.particle_groups.len(), 2);
        const OWNER_STATE_NAMES: [&str; 3] = ["global_xyz", "global_vel", "global_rgba"];
        // Both owners' resident buffers stay alive for the whole check, so
        // isolation is asserted on storage that exists simultaneously instead
        // of on `original_allocations` addresses captured at different
        // moments: once a buffer is dropped the allocator may hand that same
        // block to the next owner, which says nothing about buffer sharing.
        for name in OWNER_STATE_NAMES {
            for owner in [0usize, 1] {
                let group = &first.particle_groups[owner];
                assert!(
                    group.original_allocations.contains_key(name),
                    "owner {owner} must record a source allocation for {name}"
                );
                assert!(
                    group.resources.contains_key(name),
                    "owner {owner} must expose a resident buffer for {name}"
                );
            }
            let one = first.particle_groups[0].resources[name].data();
            let two = first.particle_groups[1].resources[name].data();
            assert!(!one.is_empty(), "owner one {name} must not be empty");
            assert!(!two.is_empty(), "owner two {name} must not be empty");
            assert_eq!(
                one.len(),
                two.len(),
                "both owners' {name} buffers must be equally sized"
            );
            let one_start = one.as_ptr() as usize;
            let two_start = two.as_ptr() as usize;
            assert!(
                one_start + std::mem::size_of_val(one) <= two_start
                    || two_start + std::mem::size_of_val(two) <= one_start,
                "independent owners must not share one {name} allocation"
            );
        }
        for name in OWNER_STATE_NAMES {
            assert_eq!(
                first.particle_groups[0].resources[name],
                changed.particle_groups[0].resources[name],
                "changing owner two must not alter owner one {name}"
            );
            assert_eq!(
                first.particle_groups[0].resources[name],
                repeated.particle_groups[0].resources[name],
                "owner one {name} must repeat exactly"
            );
            assert_eq!(
                first.particle_groups[1].resources[name],
                repeated.particle_groups[1].resources[name],
                "owner two {name} must repeat exactly"
            );
        }
        assert_ne!(
            first.particle_groups[1].resources["global_xyz"],
            changed.particle_groups[1].resources["global_xyz"],
            "owner two position state must remain seed-sensitive"
        );
    }

    #[test]
    fn particle_trace_records_source_identity_before_deep_clone() {
        let original = Surface::new(2, 2).unwrap();
        let original_allocation = original.data().as_ptr() as usize;
        let shared = BTreeMap::from([("global_xyz".to_owned(), original)]);
        let trace = trace_particle_group(&shared, 1, None);

        assert_eq!(trace.prior_retained, 1);
        assert_eq!(
            trace.original_allocations["global_xyz"], original_allocation,
            "trace identity must be captured from the source allocation"
        );
        assert_ne!(
            trace.resources["global_xyz"].data().as_ptr() as usize,
            original_allocation,
            "the cloned surface must not be mistaken for the source allocation"
        );
    }

    #[test]
    fn remap_uniform_adapter_has_exact_header_active_and_dimension_records() {
        let mut zone = Surface::new(2, 2).unwrap();
        zone.clear([1.0, 0.0, 0.0, 1.0]);
        let values = BTreeMap::from([
            ("bgColor".into(), Value::Vec(vec![0.25, 0.5, 0.75])),
            ("bgAlpha".into(), Value::Float(0.8)),
            ("zoneCount".into(), Value::Int(2)),
            ("smoothEdge".into(), Value::Float(0.125)),
        ]);
        let Value::Array(data) =
            remap_uniform_data(&values, &BTreeMap::from([("zone1_tex".into(), zone)]), 7, 5)
        else {
            panic!("remap data must be an array")
        };
        assert_eq!(data.len(), 275);
        assert_eq!(data[0], Value::Vec(vec![0.25, 0.5, 0.75, 0.8]));
        assert_eq!(data[1], Value::Vec(vec![2.0, 0.125, 0.0, 0.0]));
        assert_eq!(data[2], Value::Vec(vec![0.0, 0.0, 0.0, 1.0]));
        assert_eq!(data[3], Value::Vec(vec![0.0, 1.0, 0.0, 1.0]));
        assert_eq!(data[10], Value::Vec(vec![0.0; 4]));
        assert_eq!(data[265], Value::Vec(vec![0.0; 4]));
        assert_eq!(data[266], Value::Vec(vec![7.0, 5.0, 0.0, 0.0]));
        // reference 0ed489ec: 8 new zoneN_bounds slots, each defaulting to
        // [0,0,1,1] so an unset bounds box never clips a zone's polygon.
        assert_eq!(data[267], Value::Vec(vec![0.0, 0.0, 1.0, 1.0]));
        assert_eq!(data[274], Value::Vec(vec![0.0, 0.0, 1.0, 1.0]));
    }

    #[test]
    fn remap_uniform_adapter_packs_host_active_zone_geometry() {
        let values = BTreeMap::from([
            ("zoneCount".into(), Value::Int(8)),
            ("zone0_count".into(), Value::Int(3)),
            ("zone0_alpha".into(), Value::Float(0.625)),
            ("zone0_bounds".into(), Value::Vec(vec![0.1, 0.2, 0.8, 0.9])),
            ("zone0_v0".into(), Value::Vec(vec![0.1, 0.2, 0.3, 0.4])),
            ("zone0_v31".into(), Value::Vec(vec![0.5, 0.6, 0.7, 0.8])),
            ("zone7_count".into(), Value::Int(64)),
            ("zone7_alpha".into(), Value::Float(0.25)),
            ("zone7_bounds".into(), Value::Vec(vec![0.2, 0.3, 0.9, 1.0])),
            ("zone7_v31".into(), Value::Vec(vec![0.9, 0.8, 0.7, 0.6])),
        ]);
        let inputs = BTreeMap::from([("zone0_tex".into(), Surface::new(1, 1).unwrap())]);
        let Value::Array(data) = remap_uniform_data(&values, &inputs, 8, 8) else {
            panic!("remap data must be an array")
        };

        assert_eq!(data[2], Value::Vec(vec![3.0, 1.0, 0.0, 0.625]));
        assert_eq!(data[9], Value::Vec(vec![64.0, 0.0, 0.0, 0.25]));
        assert_eq!(data[10], Value::Vec(vec![0.1, 0.2, 0.3, 0.4]));
        assert_eq!(data[41], Value::Vec(vec![0.5, 0.6, 0.7, 0.8]));
        assert_eq!(data[265], Value::Vec(vec![0.9, 0.8, 0.7, 0.6]));
        assert_eq!(data[267], Value::Vec(vec![0.1, 0.2, 0.8, 0.9]));
        assert_eq!(data[274], Value::Vec(vec![0.2, 0.3, 0.9, 1.0]));
    }

    #[test]
    fn group_frame_executor_interleaves_move_and_deposit() {
        let (mut position, mut trail) = (0_u32, 0_u32);
        run_group_frames(4, 0.0, false, |_| {
            position += 1;
            trail += position;
            Ok(())
        })
        .unwrap();
        assert_eq!(trail, 10);
        assert_ne!(trail, position * 4);
    }

    #[test]
    fn grouped_frames_dispatch_real_draw_op_and_advance_shared_trail() {
        let catalog = effect_catalog().unwrap();
        let pass = catalog.effects["render/pointsRender"]
            .passes
            .iter()
            .find(|pass| pass.program == "deposit")
            .unwrap();
        let mut resources = BTreeMap::from([
            (
                "global_xyz".into(),
                Surface::from_f32(1, 1, vec![0.5, 0.5, 0.0, 1.0]).unwrap(),
            ),
            (
                "global_rgba".into(),
                Surface::from_f32(1, 1, vec![0.2, 0.4, 0.6, 0.8]).unwrap(),
            ),
        ]);
        let uniforms = BTreeMap::from([
            ("density".into(), Value::Float(100.0)),
            ("viewMode".into(), Value::Int(0)),
            ("rotateX".into(), Value::Float(0.0)),
            ("rotateY".into(), Value::Float(0.0)),
            ("rotateZ".into(), Value::Float(0.0)),
            ("posX".into(), Value::Float(0.0)),
            ("posY".into(), Value::Float(0.0)),
            ("viewScale".into(), Value::Float(1.0)),
        ]);
        let formats = BTreeMap::from([("global_points_trail".into(), TextureFormat::Rgba32f)]);
        let mut calls = 0;
        let mut red = Vec::new();
        run_group_frames(3, 0.25, false, |_| {
            calls += 1;
            assert_eq!(
                execute_draw_pass(
                    "render/pointsRender:deposit",
                    pass,
                    &uniforms,
                    &mut resources,
                    1,
                    1,
                    &formats,
                )?,
                1
            );
            red.push(resources["global_points_trail"].data()[0]);
            Ok(())
        })
        .unwrap();
        assert_eq!(calls, 3);
        assert_eq!(red, [0.2, 0.4, 0.6]);
    }

    #[test]
    fn loop_executor_freezes_input_and_only_advances_accumulator() {
        let input = 0.2_f32;
        let mut accumulator = 0.0_f32;
        run_group_frames(3, 0.0, false, |_| {
            let begin = input + accumulator;
            accumulator = begin + 0.1;
            Ok(())
        })
        .unwrap();
        assert!((accumulator - 0.9).abs() < 0.002);
        let mut bypass = input;
        run_group_frames(0, 0.0, false, |_| {
            bypass = 999.0;
            Ok(())
        })
        .unwrap();
        assert_eq!(bypass, 0.2);
    }

    #[test]
    fn joining_state_size_inherits_owner_while_standalone_keeps_its_own() {
        let catalog = effect_catalog().unwrap();
        let joiner = &catalog.effects["points/life"];
        let mut grouped = BTreeMap::from([("stateSize".into(), ParamValue::Int(4))]);
        inherit_group_state_size(1, joiner, Some(&ParamValue::Int(8)), &mut grouped);
        assert_eq!(grouped["stateSize"], ParamValue::Int(8));
        let mut standalone = BTreeMap::from([("stateSize".into(), ParamValue::Int(4))]);
        inherit_group_state_size(0, joiner, None, &mut standalone);
        assert_eq!(standalone["stateSize"], ParamValue::Int(4));
    }

    #[test]
    fn iterated_unknown_draw_error_propagates_from_first_frame() {
        let error = run_group_frames(3, 0.0, false, |_| {
            Err(RenderError::MissingDrawOp {
                key: "points/missingScatterIter:deposit".into(),
                pass: "deposit".into(),
            })
        })
        .unwrap_err();
        assert!(
            matches!(error, RenderError::MissingDrawOp { key, .. } if key == "points/missingScatterIter:deposit")
        );
    }

    #[test]
    fn particle_surface_forwarding_propagates_overrides_and_resets() {
        let catalog = effect_catalog().unwrap();
        let emitter: EffectDefinition = serde_json::from_value(serde_json::json!({
            "namespace": "render",
            "func": "pointsEmit",
            "kind": "filter",
            "domain": "image",
            "params": {
                "heightTex": { "type": "surface", "default": "none" },
                "diffuseTex": { "type": "surface", "default": "none" }
            },
            "paramNames": ["heightTex", "diffuseTex"],
            "textures": { "global_xyz": { "width": 4, "height": 4 } },
            "passes": []
        }))
        .unwrap();
        let behavior = &catalog.effects["points/flow"];

        let s1 = Surface::from_f32(1, 1, vec![1.0, 0.0, 0.0, 1.0]).unwrap();
        let s2 = Surface::from_f32(1, 1, vec![0.0, 1.0, 0.0, 1.0]).unwrap();
        let s3 = Surface::from_f32(1, 1, vec![0.0, 0.0, 1.0, 1.0]).unwrap();
        let cur = Surface::from_f32(1, 1, vec![0.5, 0.5, 0.5, 1.0]).unwrap();

        let mut forwarded = BTreeMap::new();
        let mut emit_inputs = BTreeMap::from([
            ("heightTex".into(), s1.clone()),
            ("diffuseTex".into(), s2.clone()),
        ]);
        super::apply_particle_surface_forwarding(
            &emitter,
            &["heightTex".into(), "diffuseTex".into()],
            &mut emit_inputs,
            &mut forwarded,
        );
        assert_eq!(forwarded["heightTex"].data(), s1.data());
        assert_eq!(forwarded["diffuseTex"].data(), s2.data());

        // Downstream behavior without explicit args inherits emitter surfaces even over default inputTex.
        let mut beh0 = BTreeMap::from([("heightTex".into(), cur.clone())]);
        super::apply_particle_surface_forwarding(behavior, &[], &mut beh0, &mut forwarded);
        assert_eq!(beh0["heightTex"].data(), s1.data());
        assert_eq!(beh0["diffuseTex"].data(), s2.data());

        // Explicit override replaces heightTex without leaking to subsequent siblings.
        let mut beh1 = BTreeMap::from([("heightTex".into(), s3.clone())]);
        super::apply_particle_surface_forwarding(
            behavior,
            &["heightTex".into()],
            &mut beh1,
            &mut forwarded,
        );
        assert_eq!(beh1["heightTex"].data(), s3.data());
        assert_eq!(beh1["diffuseTex"].data(), s2.data());

        // Explicit none suppresses inheritance for heightTex while keeping diffuseTex.
        let mut beh2 = BTreeMap::new();
        super::apply_particle_surface_forwarding(
            behavior,
            &["heightTex".into()],
            &mut beh2,
            &mut forwarded,
        );
        assert!(!beh2.contains_key("heightTex"));
        assert_eq!(beh2["diffuseTex"].data(), s2.data());

        // Second emitter with unset surfaces clears forwarded state.
        let mut emit2 = BTreeMap::new();
        super::apply_particle_surface_forwarding(&emitter, &[], &mut emit2, &mut forwarded);
        assert!(forwarded.is_empty());
    }

    #[test]
    fn two_x_isolates_private_particle_globals_and_deserializes_metadata() {
        use crate::iteration::{cooperating_group_for, is_shared_global_texture};
        let catalog = effect_catalog().unwrap();
        let shaders = shader_bundle().unwrap();
        let flow_def = &catalog.effects["points/flow"];
        let render_def = &catalog.effects["render/pointsRender"];
        let loop_begin_def = &catalog.effects["render/loopBegin"];
        let loop_end_def = &catalog.effects["render/loopEnd"];
        let mesh_render_def = &catalog.effects["render/meshRender"];

        for shared_name in ["global_xyz", "global_vel", "global_rgba"] {
            assert!(is_shared_global_texture(flow_def, shared_name, false));
            assert_eq!(
                is_shared_global_texture(render_def, shared_name, false),
                shared_name != "global_vel"
            );
        }
        assert!(is_shared_global_texture(
            loop_begin_def,
            "global_accum",
            false
        ));
        assert!(is_shared_global_texture(
            loop_end_def,
            "global_accum",
            false
        ));
        assert!(!is_shared_global_texture(flow_def, "global_accum", false));
        assert!(is_shared_global_texture(
            mesh_render_def,
            "global_mesh0_positions",
            false
        ));
        assert!(is_shared_global_texture(
            mesh_render_def,
            "global_mesh0_normals",
            false
        ));

        for private_name in [
            "global_flow_base_color",
            "global_life_data",
            "global_points_trail",
        ] {
            assert!(!is_shared_global_texture(flow_def, private_name, false));
            assert!(!is_shared_global_texture(render_def, private_name, false));
            assert!(is_shared_global_texture(flow_def, private_name, true));
        }

        // Admitted Portable v2 user definition without cooperatingGroups must NOT share by name.
        let user_v2_json = serde_json::json!({
            "namespace": "user",
            "func": "first",
            "kind": "filter",
            "domain": "image",
            "format": "noisemaker-portable-effect",
            "version": 2,
            "params": {},
            "paramNames": [],
            "textures": {"global_accum": {"width": "screen", "height": "screen"}},
            "passes": []
        });
        crate::portable::assert_supported_portable_definition(&user_v2_json, "user/first").unwrap();
        let user_v2_no_groups: EffectDefinition = serde_json::from_value(user_v2_json).unwrap();
        for name in ["global_accum", "global_xyz", "global_mesh0_positions"] {
            assert!(!is_shared_global_texture(&user_v2_no_groups, name, false));
        }
        let mut user_v2_empty = user_v2_no_groups.clone();
        user_v2_empty.cooperating_groups = Some(Vec::new());
        assert!(!is_shared_global_texture(
            &user_v2_empty,
            "global_accum",
            false
        ));

        // Native 2.x definitions carrying format/tiling/loopLevel and unrelated namespaces
        // never infer legacy groups without explicit cooperatingGroups.
        for non_inferred_val in [
            serde_json::json!({
                "namespace": "filter", "func": "custom", "kind": "filter", "domain": "image",
                "params": {}, "paramNames": [], "textures": {"global_accum": {}}, "passes": []
            }),
            serde_json::json!({
                "namespace": "render", "func": "v2Loop", "kind": "filter", "domain": "image",
                "loopRole": "begin", "format": "noisemaker-portable-effect",
                "params": {}, "paramNames": [], "textures": {}, "passes": []
            }),
            serde_json::json!({
                "namespace": "points", "func": "v2Flow", "kind": "filter", "domain": "image",
                "tiling": "none", "tilingReason": "stateful", "params": {}, "paramNames": [], "textures": {}, "passes": []
            }),
            serde_json::json!({
                "namespace": "render", "func": "v2Render", "kind": "filter", "domain": "image",
                "loopLevel": "noise", "params": {}, "paramNames": [], "textures": {}, "passes": []
            }),
        ] {
            let def: EffectDefinition = serde_json::from_value(non_inferred_val).unwrap();
            assert!(!is_shared_global_texture(&def, "global_accum", false));
            assert!(!is_shared_global_texture(&def, "global_xyz", false));
        }

        let with_meta: EffectDefinition = serde_json::from_value(serde_json::json!({
            "namespace": "points",
            "func": "custom",
            "kind": "filter",
            "domain": "image",
            "params": {},
            "paramNames": [],
            "textures": {},
            "passes": [],
            "cooperatingGroups": [
                {"group": "particles", "role": "reader-writer", "resources": {"global_xyz": "read-write"}}
            ],
            "tiling": "exact",
            "loopLevel": "exact"
        }))
        .unwrap();
        assert!(cooperating_group_for(&with_meta, "global_xyz").is_some());
        assert!(is_shared_global_texture(&with_meta, "global_xyz", false));
        assert!(!is_shared_global_texture(
            &with_meta,
            "global_flow_base_color",
            false
        ));
        assert_eq!(with_meta.tiling, Some(serde_json::json!("exact")));
        assert_eq!(with_meta.loop_level, Some(serde_json::json!("exact")));

        // End-to-end 2.x iteration group with spatially varying noise() input:
        // shared trio stays in execution.shared while private behavior/renderer
        // buffers stay isolated per step and absent from execution.shared.
        let plan = crate::dsl::compile_dsl(
            "search synth, render, points\n\
             noise(seed: 1, speed: 0).pointsEmit(stateSize: 64, iterationCount: 2)\
             .flow().flow().pointsRender().pointsRender().write(o0)\n\
             render(o0)\n",
            "isolation.dsl",
        )
        .unwrap();
        let steps = &plan.chains[0].steps;
        let particle_steps = &steps[1..6];
        let options = RenderOptions {
            width: 8,
            height: 8,
            seed: 1,
            time: 0.0,
            ..RenderOptions::default()
        };
        let input_surface = super::render_effect(
            "synth/noise",
            &BTreeMap::from([
                ("seed".into(), ParamValue::Int(1)),
                ("speed".into(), ParamValue::Float(0.0)),
            ]),
            &BTreeMap::new(),
            &options,
        )
        .unwrap();
        assert!(
            input_surface
                .data()
                .chunks_exact(4)
                .any(|px| px[0] != input_surface.data()[0]),
            "flow() input noise surface must be spatially varying"
        );
        let input_bundle = ChainBundle {
            image: Some(input_surface),
            ..ChainBundle::default()
        };
        let surfaces = BTreeMap::new();
        let mut cache = CpuTextureCache::new(64 * 1024 * 1024);
        let exec_2x = execute_iteration_group(
            particle_steps,
            &input_bundle,
            &surfaces,
            &options,
            &mut cache,
            None,
            catalog,
            shaders,
            false,
        )
        .unwrap();
        assert!(exec_2x.shared.contains_key("global_xyz"));
        assert!(exec_2x.shared.contains_key("global_vel"));
        assert!(exec_2x.shared.contains_key("global_rgba"));
        assert!(!exec_2x.shared.contains_key("global_flow_base_color"));
        assert!(!exec_2x.shared.contains_key("global_points_trail"));
        assert_eq!(exec_2x.bundle.image.as_ref().unwrap().width(), 8);
    }

    /// Distinct `write3d` targets must land in distinct volume slots: each
    /// `read3d` sees only the volume it names, with that volume's own size and
    /// data, and no two slots share one allocation.
    #[test]
    fn write3d_volume_emitter_isolation_distinct_volumes_stay_isolated_per_volume_name() {
        let source = "\
search synth3d, render
noise3d(seed: 1, volumeSize: 8).write3d(vol_a, geo_a)
noise3d(seed: 2, volumeSize: 4).write3d(vol_b, geo_b)
read3d(vol_a, geo_a).render3d(volumeSize: 8).write(o0)
read3d(vol_b, geo_b).render3d(volumeSize: 4).write(o1)
render(o0)
";
        let plan = compile_dsl(source, "<volume-key-test>").unwrap();
        let edition = plan
            .edition
            .clone()
            .or_else(|| plan.shaders.as_ref().map(|p| p.version.clone()));
        let options = RenderOptions {
            width: 4,
            height: 4,
            ..RenderOptions::default()
        };
        let mut renderer = CpuRenderer::new().unwrap();
        let mut surfaces = BTreeMap::new();
        let mut retained_shared = Vec::new();
        let mut chain_bundles = Vec::new();
        for chain in &plan.chains {
            chain_bundles.push(
                renderer
                    .execute_steps(
                        &chain.steps,
                        &mut surfaces,
                        &options,
                        edition.as_deref(),
                        &mut retained_shared,
                        &mut |_, _, _| {},
                    )
                    .unwrap(),
            );
        }

        for (volume, geometry) in [("vol_a", "geo_a"), ("vol_b", "geo_b")] {
            assert!(surfaces.contains_key(volume), "{volume} must be written");
            assert!(
                surfaces.contains_key(geometry),
                "{geometry} must be written"
            );
        }
        let volume_keys: Vec<&String> = surfaces
            .keys()
            .filter(|name| name.starts_with("vol_"))
            .collect();
        assert_eq!(volume_keys, ["vol_a", "vol_b"], "one slot per volume name");

        let (a, b) = (&surfaces["vol_a"], &surfaces["vol_b"]);
        // Volumes are stored row-packed: width is the volume size.
        assert_eq!(a.width(), 8);
        assert_eq!(b.width(), 4);
        assert!(a.height() > 0 && b.height() > 0);
        assert_ne!(
            a.data().as_ptr(),
            b.data().as_ptr(),
            "distinct volume names must not alias one allocation"
        );
        assert_ne!(a.data(), b.data(), "distinct volumes must hold own data");

        // read3d(vol_a) and read3d(vol_b) must each rebind only their own slot.
        let read_a = &chain_bundles[2];
        let read_b = &chain_bundles[3];
        assert_eq!(read_a.volume_size, Some(a.width()));
        assert_eq!(read_b.volume_size, Some(b.width()));
        let read_a_volume = read_a.volume.as_ref().unwrap();
        let read_b_volume = read_b.volume.as_ref().unwrap();
        assert_eq!(read_a_volume.data(), a.data());
        assert_eq!(read_b_volume.data(), b.data());
        assert_ne!(read_a_volume.data().as_ptr(), read_b_volume.data().as_ptr());

        // End to end: rendering the two named volumes yields different images.
        let render = |target| {
            let text = format!(
                "search synth3d, render\nnoise3d(seed: 1, volumeSize: 8).write3d(vol_a, geo_a)\nnoise3d(seed: 2, volumeSize: 4).write3d(vol_b, geo_b)\nread3d({target}).render3d(volumeSize: 8).write(o0)\nrender(o0)\n"
            );
            let mut renderer = CpuRenderer::new().unwrap();
            renderer
                .render_plan(compile_dsl(&text, "<volume-key-test>").unwrap(), &options)
                .unwrap()
                .surface
        };
        let from_a = render("vol_a, geo_a");
        let from_b = render("vol_b, geo_b");
        assert_ne!(
            from_a.data(),
            from_b.data(),
            "rendering vol_b must not show vol_a's content"
        );
    }

    /// Two labelled `pointsEmit` owners keep distinct element identities and
    /// state keys, and each keeps its own xyz/vel/rgba state allocation.
    #[test]
    fn write3d_volume_emitter_isolation_labelled_emitters_keep_distinct_state_keys() {
        let source = |second_seed: i32| {
            format!(
                "search synth, points, render\n\
                 solid(color:#000).pointsEmit(_id:\"emit_a\", seed:1, stateSize:64, iterationCount:1).write(o0)\n\
                 solid(color:#000).pointsEmit(_id:\"emit_b\", seed:{second_seed}, stateSize:64, iterationCount:1).write(o1)\n\
                 render(o1)\n"
            )
        };
        let plan = compile_dsl(&source(2), "<labelled-emitter-test>").unwrap();

        // Each `solid(...).pointsEmit(...).write(...)` statement is its own
        // chain, so collect owners across every compiled chain.
        let mut owners = Vec::new();
        for step in plan.chains.iter().flat_map(|chain| chain.steps.iter()) {
            if let super::RenderStep::Effect {
                effect_id,
                element_id,
                state_key,
                ..
            } = step
            {
                if effect_id == "render/pointsEmit" {
                    owners.push((element_id.clone(), state_key.clone(), step_index_of(step)));
                }
            }
        }
        assert_eq!(owners.len(), 2, "one owner record per emitter");
        assert_eq!(owners[0].0.as_deref(), Some("emit_a"));
        assert_eq!(owners[1].0.as_deref(), Some("emit_b"));
        assert_eq!(owners[0].1.as_deref(), Some("id_emit_a@render.pointsEmit"));
        assert_eq!(owners[1].1.as_deref(), Some("id_emit_b@render.pointsEmit"));
        assert_ne!(owners[0].1, owners[1].1, "state keys must not collide");
        assert_ne!(owners[0].2, owners[1].2, "owners must own distinct steps");
        assert_eq!(
            plan.element_keys.keys().collect::<Vec<_>>(),
            ["emit_a", "emit_b"].iter().collect::<Vec<_>>()
        );
        assert_eq!(
            plan.element_keys["emit_a"].key,
            "id_emit_a@render.pointsEmit"
        );
        assert_eq!(
            plan.element_keys["emit_b"].key,
            "id_emit_b@render.pointsEmit"
        );

        let options = RenderOptions {
            width: 4,
            height: 4,
            time: 0.25,
            seed: 1,
            ..RenderOptions::default()
        };
        let run = |second_seed| {
            let mut renderer = CpuRenderer::new().unwrap();
            renderer
                .render_plan_with_trace(
                    compile_dsl(&source(second_seed), "<labelled-emitter-test>").unwrap(),
                    &options,
                )
                .unwrap()
        };
        let first = run(2);
        let changed = run(3);
        let repeated = run(2);
        assert_eq!(first.particle_groups.len(), 2);
        assert_eq!(changed.particle_groups.len(), 2);
        // The plan retains every owner's shared state until it finishes, so the
        // reported live counts must be exactly 0 then 1, in that order: any
        // other sequence means either an owner was freed early (0, 0) or an
        // extra owner existed (0, 1, 2, ...). Addresses captured at different
        // times prove nothing here: a freed block is routinely recycled.
        let live_counts = first
            .particle_groups
            .iter()
            .map(|group| group.prior_retained)
            .collect::<Vec<_>>();
        assert_eq!(
            live_counts,
            [0, 1],
            "each owner must report exactly one earlier owner still live"
        );
        // `prior_retained` is only meaningful if the earlier owner's state is
        // still owned: both groups must expose the same set of state names.
        for group in &first.particle_groups {
            let mut names = group.resources.keys().cloned().collect::<Vec<_>>();
            names.sort();
            assert_eq!(
                names,
                ["global_rgba", "global_vel", "global_xyz"]
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect::<Vec<_>>(),
                "every retained owner must hold the full particle state set"
            );
        }

        // Both owners' state exists at once inside `first`, so their captured
        // source allocations are a genuine, simultaneous identity check.
        for name in ["global_xyz", "global_vel", "global_rgba"] {
            let a = &first.particle_groups[0].resources[name];
            let b = &first.particle_groups[1].resources[name];
            assert_ne!(
                first.particle_groups[0].original_allocations[name],
                first.particle_groups[1].original_allocations[name],
                "{name}: labelled owners must not share one state buffer"
            );
            // Owner a is untouched by owner b's seed, and both repeat exactly.
            assert_eq!(
                a.data(),
                changed.particle_groups[0].resources[name].data(),
                "{name}: retuning emit_b must not alter emit_a"
            );
            assert_eq!(
                a.data(),
                repeated.particle_groups[0].resources[name].data(),
                "{name}: emit_a must repeat exactly"
            );
            assert_eq!(
                b.data(),
                repeated.particle_groups[1].resources[name].data(),
                "{name}: emit_b must repeat exactly"
            );
        }
        assert_ne!(
            first.particle_groups[0].resources["global_xyz"].data(),
            first.particle_groups[1].resources["global_xyz"].data(),
            "distinct emitters must not hold identical position state"
        );
        assert_ne!(
            first.particle_groups[1].resources["global_xyz"].data(),
            changed.particle_groups[1].resources["global_xyz"].data(),
            "emit_b position state must stay seed-sensitive"
        );
    }

    /// A joined particle group opens with an animated generator that may itself
    /// be labelled (`noise(speed:1,_id:"bg").pointsEmit(_id:"emit_a", ...)`).
    /// The group state belongs to the emitter, so only the step that declares
    /// `global_xyz` may own it: a labelled preceding non-emitter must never win.
    /// An unlabelled emitter still renders its group and reports no identity.
    #[test]
    fn particle_group_owner_binds_labelled_emitter_not_preceding_labelled_generator() {
        let catalog = effect_catalog().unwrap();
        // `speed:1` makes the noise generator animated, so the compiler merges
        // it into the emitter's group: one joined group whose first step is the
        // labelled generator and whose owner is the second, labelled emitter.
        let labelled = "search synth, points, render\n\
             noise(seed:1, speed:1, _id:\"bg\").pointsEmit(_id:\"emit_a\", seed:1, stateSize:64, iterationCount:2).write(o0)\n\
             render(o0)\n";
        let unlabelled = "search synth, points, render\n\
             noise(seed:1, speed:1, _id:\"bg2\").pointsEmit(seed:1, stateSize:64, iterationCount:2).write(o0)\n\
             render(o0)\n";

        // Identity, not value, assertions: the owner is the emitter step object
        // itself, and its element identity is the emitter's, never step 0's.
        let labelled_plan = compile_dsl(labelled, "<owner>").unwrap();
        let labelled_steps = &labelled_plan.chains[0].steps;
        let emitter_index = labelled_steps
            .iter()
            .position(|step| {
                matches!(
                    step,
                    super::RenderStep::Effect { effect_id, .. }
                        if effect_id == "render/pointsEmit"
                )
            })
            .expect("the labelled plan must contain the emitter");
        assert_eq!(
            emitter_index, 1,
            "the animated generator must sit directly before the emitter"
        );
        let labelled_owner = particle_group_owner(labelled_steps, catalog).unwrap();
        assert!(
            std::ptr::eq(labelled_owner, &labelled_steps[emitter_index]),
            "owner must be the emitter step"
        );
        assert!(
            !std::ptr::eq(labelled_owner, &labelled_steps[emitter_index - 1]),
            "owner must not be the preceding generator step"
        );
        let super::RenderStep::Effect {
            element_id: generator_id,
            ..
        } = &labelled_steps[emitter_index - 1]
        else {
            panic!("the step before the emitter must be an effect");
        };
        assert_eq!(
            generator_id.as_deref(),
            Some("bg"),
            "a first-labelled-step rule would bind this generator"
        );
        let super::RenderStep::Effect {
            effect_id,
            element_id,
            ..
        } = labelled_owner
        else {
            panic!("particle_group_owner returned a non-effect step");
        };
        assert_eq!(effect_id, "render/pointsEmit");
        assert_eq!(element_id.as_deref(), Some("emit_a"));

        // End to end: the single traced group must report the emitter's
        // identity, so the label the renderer actually binds is `emit_a`, not
        // the preceding `bg`.
        let options = RenderOptions {
            width: 4,
            height: 4,
            time: 0.25,
            seed: 1,
            ..RenderOptions::default()
        };
        let trace = |source: &str| {
            let mut renderer = CpuRenderer::new().unwrap();
            renderer
                .render_plan_with_trace(compile_dsl(source, "<owner>").unwrap(), &options)
                .unwrap()
        };
        let labelled_trace = trace(labelled);
        assert_eq!(labelled_trace.particle_groups.len(), 1);
        let group = &labelled_trace.particle_groups[0];
        assert_eq!(group.element_id.as_deref(), Some("emit_a"));
        assert_eq!(
            group.state_key.as_deref(),
            Some("id_emit_a@render.pointsEmit")
        );

        // Unlabelled emitter: its group still renders, with no element identity.
        let unlabelled_trace = trace(unlabelled);
        assert_eq!(unlabelled_trace.particle_groups.len(), 1);
        assert_eq!(unlabelled_trace.particle_groups[0].element_id, None);
        assert_eq!(unlabelled_trace.particle_groups[0].state_key, None);
    }

    fn step_index_of(step: &super::RenderStep) -> Option<usize> {
        match step {
            super::RenderStep::Effect { step_index, .. } => *step_index,
            _ => None,
        }
    }
}

#[cfg(test)]
mod volume_copy_tests {
    use std::collections::BTreeMap;

    use super::{ChainBundle, run_surface_io_step};
    use crate::Surface;
    use crate::dsl::{Location, RenderStep};

    fn io() -> Location {
        Location {
            source_name: "<dsl>".into(),
            line: 0,
            column: 0,
            index: 0,
        }
    }

    fn volume(size: u32, marker: f32) -> Surface {
        let mut surface = Surface::new(size, size * size).unwrap();
        surface.data_mut().fill(marker);
        surface
    }

    fn write3d(volume: &str, geometry: &str) -> RenderStep {
        RenderStep::Write3d {
            volume: volume.into(),
            geometry: geometry.into(),
            loc: io(),
        }
    }

    fn read3d(volume: &str, geometry: &str) -> RenderStep {
        RenderStep::Read3d {
            volume: volume.into(),
            geometry: geometry.into(),
            loc: io(),
        }
    }

    fn bundle(size: u32, marker: f32) -> ChainBundle {
        ChainBundle {
            volume: Some(volume(size, marker)),
            geometry: Some(volume(size, marker * 2.0)),
            ..ChainBundle::default()
        }
    }

    // Break caught: storing the volume/geometry pair by handle into a shared
    // atlas table that re-derives its size on read would let a later, differently
    // sized write clobber the copy's stored 4-size dimensions and samples.
    #[test]
    fn volume_copy_atlas_preservation_copy_keeps_source_atlas() {
        let mut surfaces = BTreeMap::new();
        run_surface_io_step(&write3d("vol0", "geo0"), bundle(4, 0.25), &mut surfaces).unwrap();
        // The copy is read back while the written source still exists at 4.
        let copied = run_surface_io_step(
            &read3d("vol0", "geo0"),
            ChainBundle::default(),
            &mut surfaces,
        )
        .unwrap();
        assert_eq!(copied.volume_size, Some(4));
        assert_eq!(
            (
                copied.volume.as_ref().unwrap().width(),
                copied.volume.as_ref().unwrap().height()
            ),
            (4, 16)
        );

        // A later write at another atlas size must not change what the copy
        // reports when it is read again.
        run_surface_io_step(&write3d("vol1", "geo1"), bundle(8, 0.75), &mut surfaces).unwrap();
        let mut kept = BTreeMap::new();
        kept.insert("vol0".to_owned(), copied.volume.clone().unwrap());
        kept.insert("geo0".to_owned(), copied.geometry.clone().unwrap());
        let reread =
            run_surface_io_step(&read3d("vol0", "geo0"), ChainBundle::default(), &mut kept)
                .unwrap();
        assert_eq!(reread.volume_size, Some(4));
        assert_eq!(reread.volume.as_ref().unwrap().width(), 4);
        assert_eq!(reread.volume.as_ref().unwrap().height(), 16);
        assert_eq!(reread.geometry.as_ref().unwrap().width(), 4);
        assert_eq!(reread.volume.as_ref().unwrap().data()[0], 0.25);
        assert_eq!(reread.geometry.as_ref().unwrap().data()[0], 0.5);
    }

    // Break caught: overwriting a written name with a different atlas size must
    // replace that name only; it must not resize or alias surfaces already
    // handed out for it.
    #[test]
    fn volume_copy_atlas_preservation_overwrite_does_not_resize_prior_copy() {
        let mut surfaces = BTreeMap::new();
        let first = run_surface_io_step(&write3d("vol0", "geo0"), bundle(4, 0.25), &mut surfaces)
            .unwrap()
            .volume
            .unwrap();
        run_surface_io_step(&write3d("vol0", "geo0"), bundle(8, 0.75), &mut surfaces).unwrap();
        assert_eq!(
            (surfaces["vol0"].width(), surfaces["vol0"].height()),
            (8, 64)
        );
        assert_eq!(
            (surfaces["geo0"].width(), surfaces["geo0"].height()),
            (8, 64)
        );
        assert_eq!(
            (first.width(), first.height()),
            (4, 16),
            "prior copy resized"
        );
        assert_eq!(first.data()[0], 0.25, "prior copy aliased");
        let read = run_surface_io_step(
            &read3d("vol0", "geo0"),
            ChainBundle::default(),
            &mut surfaces,
        )
        .unwrap();
        assert_eq!(read.volume_size, Some(8));
        assert_eq!(read.volume.as_ref().unwrap().data()[0], 0.75);
    }

    // Break caught: sharing one atlas-name table between distinct write3d names
    // would let writing vol1 at 8 overwrite what vol0 stored at 4.
    #[test]
    fn volume_copy_atlas_preservation_distinct_names_stay_isolated() {
        let mut surfaces = BTreeMap::new();
        run_surface_io_step(&write3d("vol0", "geo0"), bundle(4, 0.25), &mut surfaces).unwrap();
        run_surface_io_step(&write3d("vol1", "geo1"), bundle(8, 0.75), &mut surfaces).unwrap();
        assert_eq!(
            (surfaces["vol0"].width(), surfaces["vol0"].height()),
            (4, 16)
        );
        assert_eq!(
            (surfaces["vol1"].width(), surfaces["vol1"].height()),
            (8, 64)
        );
        let read0 = run_surface_io_step(
            &read3d("vol0", "geo0"),
            ChainBundle::default(),
            &mut surfaces,
        )
        .unwrap();
        let read1 = run_surface_io_step(
            &read3d("vol1", "geo1"),
            ChainBundle::default(),
            &mut surfaces,
        )
        .unwrap();
        assert_eq!(read0.volume_size, Some(4));
        assert_eq!(read1.volume_size, Some(8));
        assert_eq!(read0.volume.as_ref().unwrap().width(), 4);
        assert_eq!(read1.volume.as_ref().unwrap().width(), 8);
        assert_eq!(read0.geometry.as_ref().unwrap().data()[0], 0.5);
        assert_eq!(read1.geometry.as_ref().unwrap().data()[0], 1.5);
    }
}
