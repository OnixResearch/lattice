//! Temporal runtime primitives: Cassette Record/Replay (#54), Lifecycle Hooks (#55),
//! Guaranteed `finally` Cleanup (#53), and Per-Node Saga Compensations (#61).

pub mod cassette;
pub mod hooks;
pub mod saga;

pub use cassette::CASSETTE_FILENAME;
pub use cassette::CASSETTE_SCHEMA_VERSION;
pub use cassette::CassetteEntry;
pub use cassette::CassetteError;
pub use cassette::CassetteManifest;
pub use cassette::CassetteRecorder;
pub use cassette::CassetteReplayAdapter;
pub use cassette::MAX_CAPTURED_STDOUT_BYTES;
pub use cassette::MAX_CASSETTE_ENTRIES;
pub use cassette::MAX_CASSETTE_FILE_BYTES;
pub use cassette::ReplayDecision;
pub use cassette::redact_secrets;
pub use cassette::sha256_hex;
pub use hooks::EffectExecutionMode;
pub use hooks::FinallyGuard;
pub use hooks::HookContext;
pub use hooks::HookDispatcher;
pub use hooks::HookExecutionRecord;
pub use hooks::HookExecutionReport;
pub use hooks::HookOutcome;
pub use hooks::HookValidationError;
pub use hooks::LifecycleEvent;
pub use hooks::LifecycleHookSpec;
pub use hooks::MAX_HOOK_OUTPUT_BYTES;
pub use hooks::MAX_HOOK_TIMEOUT_SECS;
pub use saga::CompensationOutcome;
pub use saga::CompensationRecord;
pub use saga::CompensationSpec;
pub use saga::SagaJournal;
pub use saga::SagaRollbackReport;
pub use saga::SagaValidationError;
