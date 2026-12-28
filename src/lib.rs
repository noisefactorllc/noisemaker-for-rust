//! Standalone CPU implementation of the Noisemaker rendering engine.

mod adapters;
pub mod automation;
pub mod catalog;
pub mod cli;
#[cfg(test)]
#[path = "color_vector_precision_tests.rs"]
mod color_vector_precision_tests;
#[cfg(test)]
#[path = "cr_comment_layout_tests.rs"]
mod cr_comment_layout_tests;
pub mod draw_ops;
pub mod dsl;
mod error;
pub mod external_input;
mod generated;
pub mod iteration;
pub mod legacy_1x;
mod metal_division;
mod overlay;
pub mod param;
pub mod pass_runner;
mod png;
pub mod portable;
mod renderer;
mod runtime;
mod sampler;
pub mod shader_preflight;
#[cfg(test)]
#[path = "shader_preflight_tests.rs"]
mod shader_preflight_tests;
mod surface;
#[cfg(test)]
#[path = "surface_target_validation_2x.rs"]
mod surface_target_validation_2x;
mod texture_format;
mod value;
mod vm;
#[cfg(test)]
#[path = "zero_dimension_guards_tests.rs"]
mod zero_dimension_guards_tests;

pub use adapters::{fragment_adapter_keys, historic_palette_dimensions, palette_dimensions};
pub use automation::{
    AutomationField, AutomationSpec, AutomationValue, automation_param_spec,
    resolve_automation_uniform,
};
pub use draw_ops::{draw_op_keys, execute_draw_pass, scatter_point_pixel};
pub use dsl::{
    DslCall, DslChain, DslChainElement, DslDiagnostic, DslError, DslProgram, DslValue, ElementKey,
    MediaStep, RenderPlan, RenderStep, ShadersPragma, SurfaceBinding, Token, TokenKind,
    compile_dsl, parse_dsl, state_key_for_step, tokenize_dsl, unparse_dsl,
};
pub use error::{PngError, SurfaceError, VmError};
pub use external_input::{
    AudioState, ExternalInputs, MeshData, MidiState, audio_fixture, empty_mesh_data,
    external_inputs_for_case, mesh_fixture, midi_fixture, pack_mesh_data_for_textures, parse_obj,
};
pub use iteration::{
    ITERATION_DELTA_TIME, IterationError, IterationFrame, IterationGroup, IterationStep,
    compute_iteration_groups, cooperating_group_for, is_particle_state_name,
    is_shared_global_texture, iteration_schedule, wrap01,
};
pub use overlay::render_overlay;
pub use param::{ParamValue, VectorComponent};
pub use png::{decode_png, encode_png};
pub use renderer::{
    CpuRenderer, CpuTextureCacheStats, OneShot, RenderError, RenderOptions, RenderResult,
    render_effect,
};
pub use runtime::{DerivativeDiff, DerivativeMode, Runtime};
pub use sampler::{sample_bilinear, sample_nearest};
pub use surface::{FilterMode, MAX_SURFACE_PIXELS, Surface};
pub use texture_format::{TextureFormat, quantize_texture};
pub use value::Value;
pub use vm::{PixelContext, ShaderOutputs, ShaderVm};
