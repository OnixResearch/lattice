//! Durable temporal control primitives:
//! - `#58`: First-class Continue-As-New generation ledger ([`continue_as_new`]).
//! - `#59` + `#62`: Live signals, read-only queries, and indexed run attributes ([`signals`]).
//! - `#60` + `#56`: Capability-tagged multi-host fleet task queues with lease heartbeats
//!   ([`task_queue`]).

use std::fs;
use std::path::Path;
use std::sync::Arc;

use redb::Database;
use redb::ReadOnlyDatabase;

pub mod continue_as_new;
pub mod signals;
pub mod task_queue;

pub use continue_as_new::ContinueAsNewError;
pub use continue_as_new::ContinueAsNewHandoff;
pub use continue_as_new::ContinueAsNewLedger;
pub use continue_as_new::ContinueAsNewPolicy;
pub use continue_as_new::GenerationEdge;
pub use continue_as_new::MAX_MAX_GENERATIONS;
pub use continue_as_new::MIN_MAX_GENERATIONS;
pub use signals::CassetteReceipt;
pub use signals::RunSearchRecord;
pub use signals::SignalError;
pub use signals::SignalEvent;
pub use signals::SignalQueryStore;
pub use signals::SignalSpec;
pub use task_queue::FleetTaskQueue;
pub use task_queue::MAX_LEASE_RENEWALS;
pub use task_queue::QueuedWorkItem;
pub use task_queue::TaskLease;
pub use task_queue::TaskQueueConfig;
pub use task_queue::TaskQueueError;
pub use task_queue::WorkItemRecord;
pub use task_queue::WorkItemState;

/// Default filename for the shared `temporal_control` `redb` database inside a data directory.
pub const TEMPORAL_CONTROL_DB_FILE: &str = "temporal_control.redb";

#[cfg(unix)]
const PRIVATE_DB_MODE: u32 = 0o600;
#[cfg(unix)]
const PRIVATE_DIR_MODE: u32 = 0o700;

/// Opens or creates a private (`0600`, `O_NOFOLLOW`) `redb` database at `db_path`,
/// rejecting symlinks and ensuring parent directories exist.
pub(crate) fn open_redb_file(db_path: &Path) -> Result<Arc<Database>, String> {
    if let Some(parent) = db_path.parent()
        && !parent.as_os_str().is_empty()
    {
        if let Ok(meta) = fs::symlink_metadata(parent) {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(format!(
                    "refusing to open redb database under non-directory or symlink {}",
                    parent.display()
                ));
            }
        } else {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create directory {}: {err}", parent.display()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(PRIVATE_DIR_MODE));
            }
        }
    }

    if let Ok(meta) = fs::symlink_metadata(db_path)
        && (meta.file_type().is_symlink() || !meta.is_file())
    {
        return Err(format!("refusing to open non-regular or symlink redb file {}", db_path.display()));
    }

    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(PRIVATE_DB_MODE).custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(db_path)
        .map_err(|err| format!("failed to open private redb file {}: {err}", db_path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(PRIVATE_DB_MODE))
            .map_err(|err| format!("failed to enforce 0600 mode on {}: {err}", db_path.display()))?;
    }

    let db = Database::builder()
        .create_file(file)
        .map_err(|err| format!("failed to open redb database {}: {err}", db_path.display()))?;
    Ok(Arc::new(db))
}

/// Opens a shared `redb` database at `<data_dir>/temporal_control.redb` that can be passed to
/// [`ContinueAsNewLedger::from_database`], [`SignalQueryStore::from_database`], and
/// [`FleetTaskQueue::from_database`] when a caller wants all three subsystems in a single file.
pub fn open_shared_database(data_dir: impl AsRef<Path>) -> Result<Arc<Database>, String> {
    let db_path = data_dir.as_ref().join(TEMPORAL_CONTROL_DB_FILE);
    open_redb_file(&db_path)
}

/// Opens `<data_dir>/temporal_control.redb` strictly read-only without creating directories,
/// creating the database file, or taking any write transaction.
///
/// Returns `Ok(None)` if the database file does not exist.
pub fn open_shared_database_read_only(data_dir: impl AsRef<Path>) -> Result<Option<Arc<ReadOnlyDatabase>>, String> {
    let db_path = data_dir.as_ref().join(TEMPORAL_CONTROL_DB_FILE);
    let meta = match fs::symlink_metadata(&db_path) {
        Ok(meta) => meta,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(err) => {
            return Err(format!("failed to stat redb database {}: {err}", db_path.display()));
        }
    };
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(format!("refusing to open non-regular or symlink redb file {}", db_path.display()));
    }

    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let file = options
        .open(&db_path)
        .map_err(|err| format!("failed to open read-only redb file {}: {err}", db_path.display()))?;
    let fd_meta = file
        .metadata()
        .map_err(|err| format!("failed to stat read-only redb file {}: {err}", db_path.display()))?;
    if !fd_meta.is_file() {
        return Err(format!("refusing to open non-regular redb file {}", db_path.display()));
    }
    drop(file);
    let db = ReadOnlyDatabase::open(&db_path)
        .map_err(|err| format!("failed to open read-only redb database {}: {err}", db_path.display()))?;
    Ok(Some(Arc::new(db)))
}
