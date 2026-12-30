#[cfg(test)]
#[path = "array_literals_bracket_2x_tests.rs"]
mod array_literals_bracket_2x_tests;
#[cfg(test)]
#[path = "arrow_body_tests.rs"]
mod arrow_body_tests;

#[cfg(test)]
#[path = "color_expr_scene_tests.rs"]
mod color_expr_scene_tests;
#[cfg(test)]
#[path = "comment_output_ref_2x_tests.rs"]
mod comment_output_ref_2x_tests;
mod compile;
#[cfg(test)]
#[path = "control_flow_2x_tests.rs"]
mod control_flow_2x_tests;
#[cfg(test)]
#[path = "deform_scene_2x_tests.rs"]
mod deform_scene_2x_tests;
#[cfg(test)]
#[path = "delimiter_tests.rs"]
mod delimiter_tests;
mod draws;
#[cfg(test)]
#[path = "duplicate_directives_2x.rs"]
mod duplicate_directives_2x;
#[cfg(test)]
#[path = "echo_iterate_binder_2x_tests.rs"]
mod echo_iterate_binder_2x_tests;
#[cfg(test)]
#[path = "empty_and_separators_2x_tests.rs"]
mod empty_and_separators_2x_tests;
mod error;
#[cfg(test)]
#[path = "fog_camera_scene_tests.rs"]
mod fog_camera_scene_tests;
#[cfg(test)]
#[path = "header_directives_2x_tests.rs"]
mod header_directives_2x_tests;
#[cfg(test)]
#[path = "hex_vec_literals_2x_tests.rs"]
mod hex_vec_literals_2x_tests;
#[cfg(test)]
#[path = "let_null_undefined_s004_2x_tests.rs"]
mod let_null_undefined_s004_2x_tests;
#[cfg(test)]
#[path = "migration_directive_2x_tests.rs"]
mod migration_directive_2x_tests;
#[cfg(test)]
#[path = "modulo_operator_2x_tests.rs"]
mod modulo_operator_2x_tests;
#[cfg(test)]
#[path = "number_literal_decimal_2x_tests.rs"]
mod number_literal_decimal_2x_tests;
#[cfg(test)]
#[path = "object_literal_2x_tests.rs"]
mod object_literal_2x_tests;
#[cfg(test)]
#[path = "output_surface_range_2x_tests.rs"]
mod output_surface_range_2x_tests;
mod parse;
#[cfg(test)]
#[path = "saved_draw_partial_blend_2x_tests.rs"]
mod saved_draw_partial_blend_2x_tests;
#[cfg(test)]
#[path = "scene_transparency_nonsolid_2x_tests.rs"]
mod scene_transparency_nonsolid_2x_tests;
#[cfg(test)]
#[path = "search_render_directives_2x_tests.rs"]
mod search_render_directives_2x_tests;
pub(crate) mod state;
#[cfg(test)]
#[path = "subchain_args_body_2x_tests.rs"]
mod subchain_args_body_2x_tests;
#[cfg(test)]
#[path = "surface_ref_lexing_2x_tests.rs"]
mod surface_ref_lexing_2x_tests;
mod tokenize;
#[cfg(test)]
#[path = "unary_nested_2x_tests.rs"]
mod unary_nested_2x_tests;
mod unparse;
#[cfg(test)]
#[path = "unparse_roundtrip_2x_tests.rs"]
mod unparse_roundtrip_2x_tests;
#[cfg(test)]
#[path = "unparse_tests.rs"]
mod unparse_tests;
#[cfg(test)]
#[path = "write_read_surface_refs_2x_tests.rs"]
mod write_read_surface_refs_2x_tests;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Location {
    pub source_name: String,
    pub line: usize,
    pub column: usize,
    /// UTF-8 byte offset from the start of the DSL source.
    pub index: usize,
}

pub use compile::{
    CompiledChain, DslDiagnostic, ElementKey, InlineChain, MediaStep, RenderPlan, RenderStep,
    SurfaceBinding, compile_dsl, state_key_for_step,
};
pub use error::DslError;
pub use parse::{
    Branch, DslArgument, DslBinding, DslCall, DslChain, DslChainElement, DslControl, DslPart,
    DslProgram, DslSubchain, DslValue, PartItem, ShadersPragma, SurfaceRef, parse_dsl,
};
pub use state::{ScalarExpression, StateParameter};
pub use tokenize::{Token, TokenKind, tokenize_dsl};
pub use unparse::unparse_dsl;

#[cfg(test)]
#[path = "scatter_scene_coexistence_2x_tests.rs"]
mod scatter_scene_coexistence_2x_tests;
