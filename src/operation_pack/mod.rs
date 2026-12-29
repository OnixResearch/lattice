//! Content-addressed operation packs with a pure admission core and bounded shell.
//!
//! r[impl lattice.operation_packs.manifest]
//! r[impl lattice.operation_packs.identity]
//! r[impl lattice.operation_packs.admission]
//! r[impl lattice.operation_packs.runtime]
//! r[impl lattice.operation_packs.analyzers]
//! r[impl lattice.operation_packs.skills]
//! r[impl lattice.operation_packs.registry]
//! r[impl lattice.operation_packs.doctor]
//! r[impl lattice.operation_packs.verification]
//! r[impl lattice.operation_packs.runbook_catalog]

pub mod admission;
pub mod analyzer;
pub mod ca_plane;
pub mod catalog;
pub mod cli;
pub mod doctor;
pub mod identity;
pub mod model;
pub mod node;
pub mod registry;
pub mod shell;
pub mod skill;
pub mod validation;
pub mod wasm;
pub mod wasm_commit_pack;
pub mod wasm_output;

pub use admission::admit;
pub use admission::create_lock;
pub use admission::validate_lock;
pub use identity::content_identity;
pub use identity::manifest_identity;
pub use identity::pack_identity;
pub use model::*;
pub use node::OperationPackInputBinding;
pub use node::OperationPackNodeConfig;
pub use validation::validate_manifest;
pub use wasm_commit_pack::ARCH_AARCH64_LINUX;
pub use wasm_commit_pack::ARCH_X86_64_LINUX;
pub use wasm_commit_pack::ArchReplayExecution;
pub use wasm_commit_pack::CrossArchParityReceipt;
pub use wasm_commit_pack::OPERATION_PACK_WORLD_REF;
pub use wasm_commit_pack::WASM_PACK_PARITY_RECEIPT_SCHEMA;
pub use wasm_commit_pack::WASM_PACK_RECIPE_SCHEMA;
pub use wasm_commit_pack::WasmCommitPackError;
pub use wasm_commit_pack::WasmCommitPackRecipeV1;
pub use wasm_commit_pack::WasmPackFlavor;
pub use wasm_commit_pack::verify_wasm_commit_pack_replay;

#[derive(Debug)]
pub enum Error {
    Invalid(&'static str),
    Diagnostic(String),
    Nickel(String),
    Io(&'static str),
    Conflict(&'static str),
    Operation(crate::operation::Error),
    OperationData(crate::operation_data::shell::Error),
    Process(crate::agent_node::ProcessError),
    PostDispatch(Box<Self>),
    Encoding,
}

impl Error {
    #[must_use]
    pub fn post_dispatch(self) -> Self {
        match self {
            Self::PostDispatch(_) => self,
            other => Self::PostDispatch(Box::new(other)),
        }
    }

    #[must_use]
    pub fn is_post_dispatch(&self) -> bool {
        match self {
            Self::PostDispatch(_) => true,
            Self::Operation(error) => error.is_post_dispatch(),
            _ => false,
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Invalid(message) => write!(formatter, "operation pack is invalid: {message}"),
            Self::Diagnostic(message) => write!(formatter, "operation pack admission failed: {message}"),
            Self::Nickel(message) => write!(formatter, "operation pack Nickel evaluation failed: {message}"),
            Self::Io(message) => write!(formatter, "operation pack I/O failed: {message}"),
            Self::Conflict(message) => write!(formatter, "operation pack conflict: {message}"),
            Self::Operation(error) => write!(formatter, "operation pack runtime failed: {error}"),
            Self::OperationData(error) => write!(formatter, "operation pack data publication failed: {error}"),
            Self::Process(error) => write!(formatter, "operation pack bounded process failed: {error}"),
            Self::PostDispatch(error) => write!(formatter, "operation pack post-dispatch failed: {error}"),
            Self::Encoding => write!(formatter, "operation pack encoding failed"),
        }
    }
}

impl std::error::Error for Error {}

impl From<crate::operation::Error> for Error {
    fn from(error: crate::operation::Error) -> Self {
        Self::Operation(error)
    }
}

impl From<crate::operation_data::shell::Error> for Error {
    fn from(error: crate::operation_data::shell::Error) -> Self {
        Self::OperationData(error)
    }
}

impl From<crate::agent_node::ProcessError> for Error {
    fn from(error: crate::agent_node::ProcessError) -> Self {
        Self::Process(error)
    }
}
