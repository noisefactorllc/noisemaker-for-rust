use crate::catalog::{EffectCatalog, EffectDefinition, effect_catalog};
use crate::param::ParamValue;
use serde_json::Value;
use std::collections::BTreeMap;
use thiserror::Error;

pub(crate) const STEPS_PER_LOOP: f64 = 600.0;
pub const ITERATION_DELTA_TIME: f32 = (1.0 / STEPS_PER_LOOP) as f32;

#[derive(Clone, Debug, PartialEq)]
pub enum IterationStep {
    Read,
    Write,
    // Built-in volume I/O breaks groups like read/write, as upstream treats
    // every surface-IO step as its own iteration group.
    Read3d,
    Write3d,
    Effect {
        effect_id: String,
        params: BTreeMap<String, ParamValue>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct IterationGroup {
    pub steps: Vec<IterationStep>,
    pub iterated: bool,
    pub is_loop: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct IterationFrame {
    pub frame: u32,
    pub time: f32,
    pub delta_time: f32,
}

#[derive(Debug, Error)]
pub enum IterationError {
    #[error("{0}")]
    InvalidGroup(&'static str),
    #[error(transparent)]
    Catalog(#[from] crate::catalog::CatalogError),
    #[error("iteration planner references unknown effect {0:?}")]
    UnknownEffect(String),
}

#[must_use]
pub fn is_particle_state_name(name: &str) -> bool {
    matches!(
        name,
        "global_xyz" | "global_vel" | "global_rgba" | "global_life_data"
    ) || (name.starts_with("global_") && name.ends_with("_trail"))
        || (name
            .strip_prefix("global_")
            .and_then(|stripped| stripped.strip_suffix("_base_color"))
            .is_some_and(|middle| {
                !middle.is_empty() && middle.bytes().all(|byte| byte.is_ascii_lowercase())
            }))
}

#[must_use]
pub fn cooperating_group_for<'a>(
    definition: &'a EffectDefinition,
    tex_name: &str,
) -> Option<&'a Value> {
    let groups = definition.cooperating_groups.as_ref()?;
    groups.iter().find(|entry| {
        entry
            .get("resources")
            .and_then(Value::as_object)
            .is_some_and(|resources| resources.contains_key(tex_name))
    })
}

fn is_legacy_mesh_global_name(name: &str) -> bool {
    let Some(rest) = name.strip_prefix("global_mesh") else {
        return false;
    };
    let Some((digits, suffix)) = rest.split_once('_') else {
        return false;
    };
    !digits.is_empty()
        && digits.bytes().all(|byte| byte.is_ascii_digit())
        && matches!(suffix, "positions" | "normals")
}

fn allows_legacy_builtin_group_inference(definition: &EffectDefinition) -> bool {
    if definition.cooperating_groups.is_some()
        || definition.format.is_some()
        || definition.tiling.is_some()
        || definition.loop_level.is_some()
    {
        return false;
    }
    matches!(definition.namespace.as_str(), "points" | "render")
}

/// Returns true iff `tex_name` is shared across steps in an iteration group.
///
/// In 2.x, only declared `cooperatingGroups` resources — or, strictly for
/// pre-metadata built-in `points`/`render` definitions lacking 2.x metadata,
/// the shared particle trio (`global_xyz`/`global_vel`/`global_rgba`), loop
/// accumulator `global_accum` (on `loopRole` begin/end), and
/// `global_mesh<N>_{positions,normals}` — are shared. Native 2.x, Portable v2,
/// `user`, and unrelated definitions never share `global_*` textures by
/// coincidental name, and private behavior/renderer globals such as
/// `global_flow_base_color`, `global_life_data`, and `global_points_trail`
/// remain isolated per step instance. Under `shaders 1*` legacy editions,
/// legacy particle globals keep their 1.x group-sharing behavior.
#[must_use]
pub fn is_shared_global_texture(
    definition: &EffectDefinition,
    tex_name: &str,
    legacy_1x: bool,
) -> bool {
    if !tex_name.starts_with("global_") {
        return false;
    }
    if legacy_1x {
        return tex_name == "global_accum"
            || is_particle_state_name(tex_name)
            || is_legacy_mesh_global_name(tex_name);
    }
    if definition.cooperating_groups.is_some() {
        return cooperating_group_for(definition, tex_name).is_some();
    }
    if !allows_legacy_builtin_group_inference(definition) {
        return false;
    }
    if matches!(tex_name, "global_xyz" | "global_vel" | "global_rgba") {
        return true;
    }
    if tex_name == "global_accum" {
        return matches!(definition.loop_role.as_deref(), Some("begin" | "end"));
    }
    is_legacy_mesh_global_name(tex_name)
}

// An animated image generator: a non-iterated image generator whose speed
// parameter is not 0. The authority renders the whole chain every frame, and
// pointsEmit colors each agent it spawns from its input at that frame's time,
// so an animated image generator that feeds the particle group re-runs with
// it, once per iteration (the GAP-003 precedent that re-runs animated noise3d
// ahead of flow3d).
fn is_animated_image_generator(step: &IterationStep, catalog: &EffectCatalog) -> bool {
    let IterationStep::Effect { effect_id, params } = step else {
        return false;
    };
    let Some(definition) = catalog.effects.get(effect_id) else {
        return false;
    };
    definition.kind == "generator"
        && definition.domain == "image"
        && !definition.iterated
        && params.get("speed").is_some_and(|speed| {
            !matches!(speed, ParamValue::Float(value) if *value == 0.0)
                && !matches!(speed, ParamValue::Int(0))
        })
}

#[must_use]
pub fn wrap01(value: f32) -> f32 {
    // `rem_euclid` rounds a tiny negative residue up to exactly `1.0` and keeps
    // the sign of `-0.0`; the loop time is a half-open `[0, 1)` value, so fold
    // both ends back onto it.
    let wrapped = value.rem_euclid(1.0);
    if wrapped >= 1.0 {
        wrapped - 1.0
    } else {
        wrapped + 0.0
    }
}

#[must_use]
pub fn iteration_schedule(count: u32, render_time: f32) -> Vec<IterationFrame> {
    iteration_schedule_for_edition(count, render_time, false)
}

pub(crate) fn iteration_schedule_for_edition(
    count: u32,
    render_time: f32,
    legacy: bool,
) -> Vec<IterationFrame> {
    // Reconstruct every due step independently so a wrap keeps its grid phase.
    let scaled = f64::from(render_time) * STEPS_PER_LOOP;
    let nearest = scaled.round();
    // A grid time such as 0.7 can round down when passed through RenderOptions.
    // Recover that tick only when it has the same f32 representation.
    let last = if (nearest / STEPS_PER_LOOP) as f32 == render_time {
        nearest
    } else {
        (scaled + 1e-6).floor()
    };
    (0..count)
        .map(|frame| {
            let remaining = count - 1 - frame;
            let time = if legacy {
                wrap01(render_time - remaining as f32 / STEPS_PER_LOOP as f32)
            } else {
                ((last - f64::from(remaining)).rem_euclid(STEPS_PER_LOOP) / STEPS_PER_LOOP) as f32
            };
            IterationFrame {
                frame,
                time,
                delta_time: ITERATION_DELTA_TIME,
            }
        })
        .collect()
}

fn with_animated_input(
    groups: &mut Vec<IterationGroup>,
    mut steps: Vec<IterationStep>,
    catalog: &EffectCatalog,
) -> Vec<IterationStep> {
    let Some(IterationStep::Effect { params, .. }) = steps.first() else {
        return steps;
    };
    if matches!(params.get("iterationCount"), Some(ParamValue::Int(count)) if *count > 0)
        && groups.last().is_some_and(|previous| {
            previous.steps.len() == 1
                && !previous.iterated
                && is_animated_image_generator(&previous.steps[0], catalog)
        })
    {
        let mut previous = groups.pop().unwrap();
        previous.steps.append(&mut steps);
        return previous.steps;
    }
    steps
}

pub fn compute_iteration_groups(
    steps: &[IterationStep],
) -> Result<Vec<IterationGroup>, IterationError> {
    let catalog = effect_catalog()?;
    compute_iteration_groups_with_catalog(steps, catalog)
}

pub fn compute_iteration_groups_with_catalog(
    steps: &[IterationStep],
    catalog: &EffectCatalog,
) -> Result<Vec<IterationGroup>, IterationError> {
    let legacy = catalog.provenance.source == "legacy-1x";
    let mut groups = Vec::new();
    let mut particle: Option<IterationGroup> = None;
    let mut loop_steps: Option<Vec<IterationStep>> = None;

    let close_particle = |groups: &mut Vec<IterationGroup>,
                          particle: &mut Option<IterationGroup>| {
        if let Some(group) = particle.take() {
            groups.push(group);
        }
    };

    for step in steps {
        if let Some(open_loop) = loop_steps.as_mut() {
            if matches!(
                step,
                IterationStep::Read
                    | IterationStep::Write
                    | IterationStep::Read3d
                    | IterationStep::Write3d
            ) {
                return Err(IterationError::InvalidGroup(
                    "Loop iteration group cannot cross a read/write boundary",
                ));
            }
            let IterationStep::Effect { effect_id, .. } = step else {
                unreachable!()
            };
            let definition = catalog
                .effects
                .get(effect_id)
                .ok_or_else(|| IterationError::UnknownEffect(effect_id.clone()))?;
            if definition.loop_role.as_deref() == Some("begin") {
                return Err(IterationError::InvalidGroup(
                    "Nested loop iteration groups are not supported",
                ));
            }
            open_loop.push(step.clone());
            if definition.loop_role.as_deref() == Some("end") {
                let mut steps = loop_steps.take().unwrap();
                if !legacy {
                    steps = with_animated_input(&mut groups, steps, catalog);
                }
                groups.push(IterationGroup {
                    steps,
                    iterated: true,
                    is_loop: true,
                });
            }
            continue;
        }

        if matches!(
            step,
            IterationStep::Read
                | IterationStep::Write
                | IterationStep::Read3d
                | IterationStep::Write3d
        ) {
            close_particle(&mut groups, &mut particle);
            groups.push(IterationGroup {
                steps: vec![step.clone()],
                iterated: false,
                is_loop: false,
            });
            continue;
        }

        let IterationStep::Effect { effect_id, params } = step else {
            unreachable!()
        };
        let definition = catalog
            .effects
            .get(effect_id)
            .ok_or_else(|| IterationError::UnknownEffect(effect_id.clone()))?;
        match definition.loop_role.as_deref() {
            Some("end") => {
                return Err(IterationError::InvalidGroup(
                    "loopEnd has no matching loopBegin",
                ));
            }
            Some("begin") => {
                close_particle(&mut groups, &mut particle);
                loop_steps = Some(vec![step.clone()]);
                continue;
            }
            _ => {}
        }
        let declares_xyz = definition.textures.contains_key("global_xyz");
        let references_particle = definition.passes.iter().any(|pass| {
            pass.inputs
                .values()
                .chain(pass.outputs.values())
                .any(|name| is_particle_state_name(name))
        });
        if declares_xyz {
            close_particle(&mut groups, &mut particle);
            particle = Some(IterationGroup {
                steps: with_animated_input(&mut groups, vec![step.clone()], catalog),
                iterated: definition.iterated,
                is_loop: false,
            });
        } else if references_particle && particle.is_some() {
            particle.as_mut().unwrap().steps.push(step.clone());
        } else {
            // The authority re-runs animated noise3d before every flow3d tick.
            let merge_with_previous = groups
                .last()
                .and_then(|previous| {
                    let IterationStep::Effect {
                        effect_id: previous_id,
                        params: previous_params,
                    } = previous.steps.first()?
                    else {
                        return None;
                    };
                    if previous.steps.len() != 1 {
                        return None;
                    }
                    Some(
                        particle.is_none() && effect_id == "filter3d/flow3d"
                            && previous_id == "synth3d/noise3d"
                            && !matches!(previous_params.get("speed"), Some(ParamValue::Int(0) | ParamValue::Float(0.0)))
                            && matches!(params.get("iterationCount"), Some(ParamValue::Int(count)) if *count > 0),
                    )
                })
                .unwrap_or(false);
            if merge_with_previous {
                let previous = groups.last_mut().unwrap();
                previous.steps.push(step.clone());
                previous.iterated = true;
            } else {
                close_particle(&mut groups, &mut particle);
                let mut steps = vec![step.clone()];
                if !legacy && definition.iterated && definition.domain == "image" {
                    steps = with_animated_input(&mut groups, steps, catalog);
                }
                groups.push(IterationGroup {
                    steps,
                    iterated: definition.iterated,
                    is_loop: false,
                });
            }
        }
    }
    if loop_steps.is_some() {
        return Err(IterationError::InvalidGroup(
            "loopBegin has no matching loopEnd",
        ));
    }
    close_particle(&mut groups, &mut particle);
    Ok(groups)
}
