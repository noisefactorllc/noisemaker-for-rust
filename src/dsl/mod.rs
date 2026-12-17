mod compile;
mod error;
mod parse;
mod tokenize;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Location {
    pub source_name: String,
    pub line: usize,
    pub column: usize,
    /// UTF-8 byte offset from the start of the DSL source.
    pub index: usize,
}

pub use compile::{
    CompiledBranch, CompiledChain, CompiledStatement, DslDiagnostic, InlineChain, RenderPlan,
    RenderStep, SurfaceBinding, compile_dsl, control_flow_keyword,
};
pub use error::DslError;
pub use parse::{
    DslArgument, DslBinding, DslBranch, DslCall, DslChain, DslChainElement, DslIf, DslProgram,
    DslStatement, DslSubchain, DslValue, SurfaceRef, parse_dsl,
};
pub use tokenize::{Token, TokenKind, tokenize_dsl};
