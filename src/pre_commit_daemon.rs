//! Resident `lattice-guardd` pre-commit daemon + in-process built-in step tokenizer.
//!
//! Keeps parsed, linted, and branch-simulated `Workflow` graphs warm in RAM across invocations
//! over a `0600` Unix domain socket (`$XDG_RUNTIME_DIR/lattice-guardd.sock`, fallback
//! `~/.cache/lattice/guardd.sock`). Clients auto-discover the socket, connect with a fast
//! timeout, and seamlessly fall back to in-process execution when unreachable or stale.

use std::collections::BTreeMap;
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;

use clap::Args;
use parking_lot::Mutex;
use parking_lot::RwLock;
use serde::Deserialize;
use serde::Serialize;

use crate::engine::workflow::Workflow;
use crate::pre_commit::PreCommitFileReport;
use crate::pre_commit::PreCommitReport;

/// Wire schema identifier for `lattice-guardd` Unix socket RPC messages.
pub const PRE_COMMIT_DAEMON_SCHEMA: &str = "lattice.pre-commit-daemon.v1";

/// Environment variable overriding the `lattice-guardd` Unix socket path.
pub const LATTICE_GUARDD_SOCKET_ENV: &str = "LATTICE_GUARDD_SOCKET";

/// Environment variable overriding the daemon client read timeout in seconds.
pub const LATTICE_GUARDD_TIMEOUT_SECS_ENV: &str = "LATTICE_GUARDD_TIMEOUT_SECS";

/// Default daemon idle shutdown timeout in seconds (30 minutes).
pub const DEFAULT_DAEMON_IDLE_SECS: u64 = 1_800;

const DAEMON_CONNECT_TIMEOUT: Duration = Duration::from_secs(2);
const DAEMON_DEFAULT_READ_TIMEOUT_SECS: u64 = 300;
const DAEMON_STATIC_READ_TIMEOUT_SECS: u64 = 30;
const MAX_DAEMON_CACHE_ENTRIES: usize = 256;
const MAX_DAEMON_FRAME_BYTES: usize = 16 * 1024 * 1024;

/// CLI arguments for `lattice pre-commit daemon`.
#[derive(Args, Debug, Clone)]
pub struct PreCommitDaemonArgs {
    /// Unix socket path to listen on (defaults to `$XDG_RUNTIME_DIR/lattice-guardd.sock` or `~/.cache/lattice/guardd.sock`).
    #[arg(long, value_name = "PATH")]
    pub socket: Option<PathBuf>,

    /// Exit cleanly after this many idle seconds with zero active clients (`0` disables idle exit).
    #[arg(long, default_value_t = DEFAULT_DAEMON_IDLE_SECS, value_name = "N")]
    pub idle_secs: u64,
}

/// JSON request sent from `lattice pre-commit` client to `lattice-guardd`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonPreCommitRequest {
    pub schema: String,
    pub repo_root: PathBuf,
    pub workflow_dirs: Vec<String>,
    pub workflow: Option<PathBuf>,
    pub no_run_workflow: bool,
    pub no_sim: bool,
    pub fix: bool,
    pub cache_dir: Option<PathBuf>,
    pub no_cache: bool,
    pub jobs: u32,
    pub no_strict: bool,
    pub staged_sandbox: bool,
    pub shared_cas: Option<PathBuf>,
    pub no_shared_cas: bool,
    #[serde(default)]
    pub caller_env: BTreeMap<String, String>,
}

/// JSON response returned from `lattice-guardd` to `lattice pre-commit` client.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DaemonPreCommitResponse {
    pub schema: String,
    pub ok: bool,
    pub passed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<PreCommitReport>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(default)]
    pub daemon_cache_hit: bool,
}

/// Key for a compiled and statically validated workflow in the daemon's RAM cache.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DaemonWorkflowKey {
    pub repo_root: PathBuf,
    pub workflow_path: String,
    pub source_digest: String,
    pub strict: bool,
    pub run_sim: bool,
}

/// Cached compiled workflow + Step 1/2 validation report.
#[derive(Debug, Clone)]
pub struct CachedEvaluatedWorkflow {
    pub workflow: Workflow,
    pub check: PreCommitFileReport,
}

/// Key for a Step 1 staged workflow file validation report in RAM.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct DaemonStaticFileKey {
    pub rel_path: String,
    pub source_digest: String,
    pub strict: bool,
    pub run_sim: bool,
}

/// Bounded in-memory cache held by `lattice-guardd`.
#[derive(Debug, Default)]
pub struct DaemonCache {
    workflows: HashMap<DaemonWorkflowKey, CachedEvaluatedWorkflow>,
    static_files: HashMap<DaemonStaticFileKey, PreCommitFileReport>,
    workflow_hits: u64,
    workflow_misses: u64,
}

impl DaemonCache {
    /// Look up a pre-compiled, linted, and simulated workflow in RAM.
    #[must_use]
    pub fn get_workflow(&mut self, key: &DaemonWorkflowKey) -> Option<CachedEvaluatedWorkflow> {
        if let Some(hit) = self.workflows.get(key).cloned() {
            self.workflow_hits = self.workflow_hits.saturating_add(1);
            Some(hit)
        } else {
            self.workflow_misses = self.workflow_misses.saturating_add(1);
            None
        }
    }

    /// Store a compiled and evaluated workflow in RAM (evicting if capacity exceeded).
    pub fn put_workflow(&mut self, key: DaemonWorkflowKey, value: CachedEvaluatedWorkflow) {
        if self.workflows.len() >= MAX_DAEMON_CACHE_ENTRIES && !self.workflows.contains_key(&key) {
            self.workflows.clear();
        }
        self.workflows.insert(key, value);
    }

    /// Look up a cached Step 1 static workflow file validation report.
    #[must_use]
    pub fn get_static_file(&self, key: &DaemonStaticFileKey) -> Option<PreCommitFileReport> {
        self.static_files.get(key).cloned()
    }

    /// Store a Step 1 static workflow file validation report.
    pub fn put_static_file(&mut self, key: DaemonStaticFileKey, report: PreCommitFileReport) {
        if self.static_files.len() >= MAX_DAEMON_CACHE_ENTRIES && !self.static_files.contains_key(&key) {
            self.static_files.clear();
        }
        self.static_files.insert(key, report);
    }

    /// Total warm workflow cache hits served by this daemon.
    #[must_use]
    pub fn workflow_hits(&self) -> u64 {
        self.workflow_hits
    }
}

/// Default `lattice-guardd` Unix socket path:
/// `$XDG_RUNTIME_DIR/lattice-guardd.sock`, fallback `~/.cache/lattice/guardd.sock`.
#[must_use]
pub fn default_daemon_socket_path() -> Option<PathBuf> {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(runtime_dir).join("lattice-guardd.sock"));
    }
    home::home_dir().map(|h| h.join(".cache").join("lattice").join("guardd.sock"))
}

#[cfg(unix)]
fn is_unix_socket(path: &Path) -> bool {
    use std::os::unix::fs::FileTypeExt as _;
    // Use `symlink_metadata` so symlinks are never followed.
    fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_socket())
}

#[cfg(not(unix))]
fn is_unix_socket(_path: &Path) -> bool {
    false
}

/// Discover an active `lattice-guardd` Unix socket path.
///
/// Precedence: `--daemon-socket` > `$LATTICE_GUARDD_SOCKET` > `$XDG_RUNTIME_DIR/lattice-guardd.sock`
/// > `~/.cache/lattice/guardd.sock`, filtering `is_socket()` without following symlinks.
#[must_use]
pub fn discover_daemon_socket(explicit: Option<&Path>, no_daemon: bool) -> Option<PathBuf> {
    if no_daemon {
        return None;
    }
    if let Some(path) = explicit {
        return is_unix_socket(path).then(|| path.to_path_buf());
    }
    if std::env::var("LATTICE_NO_DAEMON").is_ok_and(|v| {
        let t = v.trim();
        t == "1" || t.eq_ignore_ascii_case("true")
    }) {
        return None;
    }
    if let Some(env_path) = std::env::var_os(LATTICE_GUARDD_SOCKET_ENV).filter(|v| !v.is_empty()) {
        let path = PathBuf::from(env_path);
        return is_unix_socket(&path).then_some(path);
    }
    let mut candidates = Vec::with_capacity(2);
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR").filter(|v| !v.is_empty()) {
        candidates.push(PathBuf::from(runtime_dir).join("lattice-guardd.sock"));
    }
    if let Some(home) = home::home_dir() {
        candidates.push(home.join(".cache").join("lattice").join("guardd.sock"));
    }
    candidates.into_iter().find(|candidate| is_unix_socket(candidate))
}

/// Resolve client read timeout for a daemon request.
#[must_use]
pub fn daemon_client_read_timeout(no_run_workflow: bool) -> Duration {
    if let Ok(raw) = std::env::var(LATTICE_GUARDD_TIMEOUT_SECS_ENV)
        && let Ok(secs) = raw.trim().parse::<u64>()
        && secs > 0
    {
        return Duration::from_secs(secs);
    }
    if no_run_workflow {
        Duration::from_secs(DAEMON_STATIC_READ_TIMEOUT_SECS)
    } else {
        Duration::from_secs(DAEMON_DEFAULT_READ_TIMEOUT_SECS)
    }
}

#[derive(Debug, PartialEq, Eq)]
enum BoundedLineOutcome {
    Eof,
    Line(String),
    TooLarge,
}

async fn read_bounded_line<R: tokio::io::AsyncRead + Unpin>(
    reader: R,
    max_bytes: usize,
) -> std::io::Result<BoundedLineOutcome> {
    use tokio::io::AsyncBufReadExt as _;
    use tokio::io::AsyncReadExt as _;
    use tokio::io::BufReader;

    let mut limited = BufReader::new(reader.take((max_bytes + 1) as u64));
    let mut line = String::new();
    let n = limited.read_line(&mut line).await?;
    if n == 0 {
        return Ok(BoundedLineOutcome::Eof);
    }
    if n > max_bytes || line.len() > max_bytes {
        return Ok(BoundedLineOutcome::TooLarge);
    }
    Ok(BoundedLineOutcome::Line(line))
}

/// Attempt to execute a pre-commit request over the `lattice-guardd` Unix domain socket.
#[cfg(unix)]
pub async fn try_run_via_daemon(
    socket_path: &Path,
    request: &DaemonPreCommitRequest,
    read_timeout: Duration,
) -> Result<DaemonPreCommitResponse, String> {
    use tokio::io::AsyncWriteExt as _;
    use tokio::net::UnixStream;

    if !is_unix_socket(socket_path) {
        return Err(format!(
            "refusing to connect to non-socket path {}",
            socket_path.display()
        ));
    }

    let stream = tokio::time::timeout(DAEMON_CONNECT_TIMEOUT, UnixStream::connect(socket_path))
        .await
        .map_err(|_| format!("timed out connecting to lattice-guardd at {}", socket_path.display()))?
        .map_err(|error| format!("failed to connect to lattice-guardd at {}: {error}", socket_path.display()))?;

    let (reader, mut writer) = stream.into_split();
    let mut payload = serde_json::to_vec(request)
        .map_err(|error| format!("failed to serialize daemon request: {error}"))?;
    payload.push(b'\n');

    tokio::time::timeout(DAEMON_CONNECT_TIMEOUT, writer.write_all(&payload))
        .await
        .map_err(|_| "timed out writing request to lattice-guardd".to_owned())?
        .map_err(|error| format!("failed to write request to lattice-guardd: {error}"))?;
    let _ = writer.shutdown().await;

    let line = match tokio::time::timeout(
        read_timeout,
        read_bounded_line(reader, MAX_DAEMON_FRAME_BYTES),
    )
    .await
    .map_err(|_| format!("timed out waiting for lattice-guardd response after {}s", read_timeout.as_secs()))?
    .map_err(|error| format!("failed to read lattice-guardd response: {error}"))?
    {
        BoundedLineOutcome::Eof => {
            return Err("lattice-guardd closed connection without responding".to_owned());
        }
        BoundedLineOutcome::TooLarge => {
            return Err("lattice-guardd response exceeded max frame size".to_owned());
        }
        BoundedLineOutcome::Line(line) => line,
    };

    let response: DaemonPreCommitResponse = serde_json::from_str(line.trim())
        .map_err(|error| format!("invalid lattice-guardd JSON response: {error}"))?;
    if response.schema != PRE_COMMIT_DAEMON_SCHEMA {
        return Err(format!("unexpected lattice-guardd schema '{}'", response.schema));
    }
    Ok(response)
}

#[cfg(not(unix))]
pub async fn try_run_via_daemon(
    _socket_path: &Path,
    _request: &DaemonPreCommitRequest,
    _read_timeout: Duration,
) -> Result<DaemonPreCommitResponse, String> {
    Err("lattice-guardd Unix socket daemon is only supported on Unix platforms".to_owned())
}

#[cfg(unix)]
struct SocketCleanupGuard {
    path: PathBuf,
}

#[cfg(unix)]
impl Drop for SocketCleanupGuard {
    fn drop(&mut self) {
        if is_unix_socket(&self.path) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn caller_wants_mneme_ingest(caller_env: &BTreeMap<String, String>) -> bool {
    caller_env.get("LATTICE_MNEME_INGEST").is_some_and(|raw| {
        let t = raw.trim();
        t == "1" || t.eq_ignore_ascii_case("true")
    })
}

/// Run the resident `lattice-guardd` multi-client Unix domain socket server.
#[cfg(unix)]
pub async fn run_pre_commit_daemon(args: &PreCommitDaemonArgs) -> Result<bool, String> {
    use std::os::unix::fs::FileTypeExt as _;
    use std::os::unix::fs::MetadataExt as _;
    use std::os::unix::fs::PermissionsExt as _;

    use tokio::io::AsyncWriteExt as _;
    use tokio::net::UnixListener;
    use tokio::net::UnixStream;

    let socket_path = match &args.socket {
        Some(path) => path.clone(),
        None => default_daemon_socket_path()
            .ok_or_else(|| "unable to determine default lattice-guardd socket path".to_owned())?,
    };

    let my_uid = nix::unistd::Uid::effective().as_raw();

    if let Some(parent) = socket_path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent).map_err(|error| {
            format!("failed to create lattice-guardd socket dir {}: {error}", parent.display())
        })?;
        // Enforce 0700 on parent dir when owned by us (never touching sticky shared dirs like /tmp).
        if let Ok(meta) = fs::symlink_metadata(parent)
            && meta.uid() == my_uid
            && (meta.mode() & 0o1000 == 0)
        {
            fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|error| {
                format!("failed to chmod 0700 socket parent dir {}: {error}", parent.display())
            })?;
        }
    }

    if let Ok(meta) = fs::symlink_metadata(&socket_path) {
        if !meta.file_type().is_socket() {
            return Err(format!(
                "refusing to unlink non-socket path at {}",
                socket_path.display()
            ));
        }
        // Check if an existing daemon is actively listening on this socket.
        let alive = matches!(
            tokio::time::timeout(Duration::from_millis(250), UnixStream::connect(&socket_path)).await,
            Ok(Ok(_))
        );
        if alive {
            return Err(format!(
                "lattice-guardd is already listening at {}",
                socket_path.display()
            ));
        }
        fs::remove_file(&socket_path).map_err(|error| {
            format!("failed to remove stale socket {}: {error}", socket_path.display())
        })?;
    }

    let listener = UnixListener::bind(&socket_path).map_err(|error| {
        format!("failed to bind lattice-guardd socket {}: {error}", socket_path.display())
    })?;
    fs::set_permissions(&socket_path, fs::Permissions::from_mode(0o600)).map_err(|error| {
        let _ = fs::remove_file(&socket_path);
        format!("failed to chmod 0600 {}: {error}", socket_path.display())
    })?;

    let _cleanup = SocketCleanupGuard {
        path: socket_path.clone(),
    };

    eprintln!(
        "lattice-guardd: listening on {} (idle_secs={})",
        socket_path.display(),
        args.idle_secs
    );

    let cache = Arc::new(RwLock::new(DaemonCache::default()));
    let active_connections = Arc::new(AtomicUsize::new(0));
    let last_activity = Arc::new(Mutex::new(Instant::now()));

    let mut sigterm = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
        .map_err(|error| format!("failed to install SIGTERM handler: {error}"))?;
    let mut idle_tick = tokio::time::interval(Duration::from_secs(1));

    loop {
        tokio::select! {
            accept_res = listener.accept() => {
                match accept_res {
                    Ok((stream, _addr)) => {
                        match stream.peer_cred() {
                            Ok(cred) if cred.uid() == my_uid => {}
                            Ok(cred) => {
                                eprintln!(
                                    "lattice-guardd: rejecting unauthorized peer uid {} (expected {})",
                                    cred.uid(),
                                    my_uid
                                );
                                continue;
                            }
                            Err(error) => {
                                eprintln!("lattice-guardd: rejecting connection with unreadable peer_cred: {error}");
                                continue;
                            }
                        }

                        *last_activity.lock() = Instant::now();
                        active_connections.fetch_add(1, Ordering::AcqRel);
                        let cache_clone = Arc::clone(&cache);
                        let active_clone = Arc::clone(&active_connections);
                        let activity_clone = Arc::clone(&last_activity);
                        let runtime_handle = tokio::runtime::Handle::current();
                        tokio::spawn(async move {
                            let (reader, mut writer) = stream.into_split();
                            let mut async_ingest_job: Option<(PathBuf, BTreeMap<String, String>)> = None;

                            let response = match tokio::time::timeout(
                                Duration::from_secs(5),
                                read_bounded_line(reader, MAX_DAEMON_FRAME_BYTES),
                            ).await {
                                Ok(Ok(BoundedLineOutcome::Eof)) => None,
                                Ok(Ok(BoundedLineOutcome::TooLarge)) => Some(DaemonPreCommitResponse {
                                    schema: PRE_COMMIT_DAEMON_SCHEMA.to_owned(),
                                    ok: false,
                                    passed: false,
                                    report: None,
                                    error: Some("request exceeded maximum frame size".to_owned()),
                                    daemon_cache_hit: false,
                                }),
                                Ok(Ok(BoundedLineOutcome::Line(line))) => {
                                    match serde_json::from_str::<DaemonPreCommitRequest>(line.trim()) {
                                        Ok(req) => {
                                            if req.schema != PRE_COMMIT_DAEMON_SCHEMA {
                                                Some(DaemonPreCommitResponse {
                                                    schema: PRE_COMMIT_DAEMON_SCHEMA.to_owned(),
                                                    ok: false,
                                                    passed: false,
                                                    report: None,
                                                    error: Some(format!("unsupported daemon request schema '{}'", req.schema)),
                                                    daemon_cache_hit: false,
                                                })
                                            } else {
                                                let wants_ingest = caller_wants_mneme_ingest(&req.caller_env);
                                                let ingest_env = if wants_ingest {
                                                    Some(req.caller_env.clone())
                                                } else {
                                                    None
                                                };
                                                let resp = if matches!(
                                                    runtime_handle.runtime_flavor(),
                                                    tokio::runtime::RuntimeFlavor::MultiThread
                                                ) {
                                                    let handle_clone = runtime_handle.clone();
                                                    match tokio::task::spawn_blocking(move || {
                                                        handle_clone.block_on(
                                                            crate::pre_commit::handle_daemon_pre_commit_request(
                                                                req,
                                                                cache_clone,
                                                            ),
                                                        )
                                                    })
                                                    .await
                                                    {
                                                        Ok(resp) => resp,
                                                        Err(join_err) => DaemonPreCommitResponse {
                                                            schema: PRE_COMMIT_DAEMON_SCHEMA.to_owned(),
                                                            ok: false,
                                                            passed: false,
                                                            report: None,
                                                            error: Some(format!(
                                                                "daemon worker task failed: {join_err}"
                                                            )),
                                                            daemon_cache_hit: false,
                                                        },
                                                    }
                                                } else {
                                                    crate::pre_commit::handle_daemon_pre_commit_request(
                                                        req,
                                                        cache_clone,
                                                    )
                                                    .await
                                                };

                                                if let Some(env_for_ingest) = ingest_env
                                                    && let Some(bundle_path) = resp
                                                        .report
                                                        .as_ref()
                                                        .and_then(|r| r.workflow_run.as_ref())
                                                        .and_then(|w| w.mneme_bundle_path.as_ref())
                                                {
                                                    async_ingest_job = Some((
                                                        PathBuf::from(bundle_path),
                                                        env_for_ingest,
                                                    ));
                                                }
                                                Some(resp)
                                            }
                                        }
                                        Err(error) => Some(DaemonPreCommitResponse {
                                            schema: PRE_COMMIT_DAEMON_SCHEMA.to_owned(),
                                            ok: false,
                                            passed: false,
                                            report: None,
                                            error: Some(format!("invalid request JSON: {error}")),
                                            daemon_cache_hit: false,
                                        }),
                                    }
                                }
                                Ok(Err(error)) => Some(DaemonPreCommitResponse {
                                    schema: PRE_COMMIT_DAEMON_SCHEMA.to_owned(),
                                    ok: false,
                                    passed: false,
                                    report: None,
                                    error: Some(format!("failed to read request: {error}")),
                                    daemon_cache_hit: false,
                                }),
                                Err(_) => Some(DaemonPreCommitResponse {
                                    schema: PRE_COMMIT_DAEMON_SCHEMA.to_owned(),
                                    ok: false,
                                    passed: false,
                                    report: None,
                                    error: Some("timed out reading request line".to_owned()),
                                    daemon_cache_hit: false,
                                }),
                            };

                            if let Some(resp) = response
                                && let Ok(mut encoded) = serde_json::to_vec(&resp)
                            {
                                encoded.push(b'\n');
                                let _ = writer.write_all(&encoded).await;
                                let _ = writer.shutdown().await;
                            }

                            // Spawn detached background Mneme ingestion AFTER flushing the client
                            // response so zero milliseconds are added to commit latency.
                            if let Some((bundle_path, env_for_ingest)) = async_ingest_job {
                                let _ = std::thread::Builder::new()
                                    .name("lattice-mneme-ingest".to_owned())
                                    .spawn(move || {
                                        let _ = crate::pre_commit_fleet::ingest_single_mneme_bundle_with_env(
                                            &bundle_path,
                                            &env_for_ingest,
                                        );
                                    });
                            }

                            *activity_clone.lock() = Instant::now();
                            active_clone.fetch_sub(1, Ordering::AcqRel);
                        });
                    }
                    Err(error) => {
                        eprintln!("lattice-guardd: accept error: {error}");
                    }
                }
            }
            _ = idle_tick.tick(), if args.idle_secs > 0 => {
                if active_connections.load(Ordering::Acquire) == 0
                    && last_activity.lock().elapsed() >= Duration::from_secs(args.idle_secs)
                {
                    eprintln!("lattice-guardd: idle timeout ({}s) reached; shutting down", args.idle_secs);
                    break;
                }
            }
            _ = tokio::signal::ctrl_c() => {
                eprintln!("lattice-guardd: received SIGINT; shutting down");
                break;
            }
            _ = sigterm.recv() => {
                eprintln!("lattice-guardd: received SIGTERM; shutting down");
                break;
            }
        }
    }

    Ok(true)
}

#[cfg(not(unix))]
pub async fn run_pre_commit_daemon(_args: &PreCommitDaemonArgs) -> Result<bool, String> {
    Err("lattice-guardd daemon is only supported on Unix platforms".to_owned())
}

const BUILTIN_SUBCOMMANDS: &[&str] = &[
    "classify",
    "hygiene",
    "nickel-check",
    "schema-diff",
    "claim-fence",
];

/// Parse a direct single shell command targeting a built-in `lattice pre-commit <subcommand>`
/// into argv tokens for zero-fork in-process execution.
///
/// Returns `None` (triggering clean fallback to `sh -c`) if the command contains any shell
/// metacharacters (`|`, `&&`, `||`, `;`, `>`, `<`, `$(`, `` ` ``, `\n`, `\r`, unquoted
/// `$`/`&`/`(`/`)`/`{`/`}`/`*`/`?`/`[`/`]`, leading unquoted `~`, unclosed quotes) or does
/// not start with one of the supported built-in subcommands.
#[must_use]
pub fn parse_builtin_pre_commit_command(command: &str) -> Option<Vec<String>> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('\n') || trimmed.contains('\r') || trimmed.contains('`') || trimmed.contains("$(") {
        return None;
    }

    let mut argv: Vec<String> = Vec::new();
    let mut current = String::new();
    let mut in_token = false;
    let mut in_single = false;
    let mut in_double = false;
    let mut chars = trimmed.chars().peekable();

    while let Some(ch) = chars.next() {
        if in_single {
            if ch == '\'' {
                in_single = false;
            } else {
                current.push(ch);
            }
            continue;
        }
        if in_double {
            match ch {
                '"' => {
                    in_double = false;
                }
                '$' | '`' => {
                    // Variable or command substitution inside double quotes -> fallback to shell.
                    return None;
                }
                '\\' => {
                    let next = chars.next()?;
                    if matches!(next, '"' | '\\' | '$' | '`') {
                        current.push(next);
                    } else {
                        current.push('\\');
                        current.push(next);
                    }
                }
                other => current.push(other),
            }
            continue;
        }

        match ch {
            ' ' | '\t' => {
                if in_token {
                    argv.push(std::mem::take(&mut current));
                    in_token = false;
                }
            }
            '\'' => {
                in_single = true;
                in_token = true;
            }
            '"' => {
                in_double = true;
                in_token = true;
            }
            '\\' => {
                let next = chars.next()?;
                current.push(next);
                in_token = true;
            }
            '|' | '&' | ';' | '>' | '<' | '$' | '(' | ')' | '{' | '}' | '*' | '?' | '[' | ']' => {
                return None;
            }
            '~' if !in_token => {
                return None;
            }
            '#' if !in_token => {
                return None;
            }
            other => {
                current.push(other);
                in_token = true;
            }
        }
    }

    if in_single || in_double {
        return None;
    }
    if in_token {
        argv.push(current);
    }

    if argv.len() < 3 {
        return None;
    }
    if argv[0] != "lattice" || argv[1] != "pre-commit" {
        return None;
    }
    if !BUILTIN_SUBCOMMANDS.contains(&argv[2].as_str()) {
        return None;
    }
    Some(argv)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_builtin_pre_commit_command_accepts_direct_builtins_and_rejects_shell_meta() {
        let parsed = parse_builtin_pre_commit_command(
            "lattice pre-commit classify --rule core=crates/core --rule mneme='*.mneme,*.adoc' --json",
        )
        .expect("direct classify must parse");
        assert_eq!(
            parsed,
            vec![
                "lattice",
                "pre-commit",
                "classify",
                "--rule",
                "core=crates/core",
                "--rule",
                "mneme=*.mneme,*.adoc",
                "--json"
            ]
        );

        assert!(parse_builtin_pre_commit_command("lattice pre-commit hygiene --ban-secrets --json").is_some());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit nickel-check --eval workflows/pre-commit.ncl").is_some());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit schema-diff --json").is_some());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit claim-fence --json").is_some());

        // Quoted glob & tilde stay literal and MUST still parse.
        assert!(
            parse_builtin_pre_commit_command("lattice pre-commit classify --rule a='*.rs,?[0-9]' --json")
                .is_some()
        );
        assert!(
            parse_builtin_pre_commit_command("lattice pre-commit hygiene --repo '~literal' --json")
                .is_some()
        );

        // Unquoted glob metacharacters and leading unquoted `~` MUST fall back to shell!
        assert!(parse_builtin_pre_commit_command("lattice pre-commit classify --rule a=*.rs --json").is_none());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit classify --rule a=src/?.rs --json").is_none());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit classify --rule a=src/[ab].rs --json").is_none());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit hygiene --repo ~/my-repo").is_none());

        // Compound / shell-meta commands MUST return None (fallback to subprocess).
        assert!(parse_builtin_pre_commit_command("lattice pre-commit hygiene --ban-secrets && echo ok").is_none());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit classify --json | jq .").is_none());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit hygiene --ban-secrets; true").is_none());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit hygiene --ban-secrets > /tmp/out").is_none());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit hygiene --repo \"$REPO\"").is_none());
        assert!(parse_builtin_pre_commit_command("set -eu\nlattice pre-commit classify --json").is_none());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit classify --rule a=$(id)").is_none());
        assert!(parse_builtin_pre_commit_command("lattice pre-commit verify-receipt --json").is_none());
        assert!(parse_builtin_pre_commit_command("echo hello").is_none());
    }

    #[tokio::test]
    async fn read_bounded_line_rejects_oversized_frames_before_oom() {
        let oversized = vec![b'x'; 128];
        let outcome = read_bounded_line(oversized.as_slice(), 32)
            .await
            .expect("read bounded");
        assert_eq!(outcome, BoundedLineOutcome::TooLarge);

        let valid = b"{\"ok\":true}\n";
        let ok = read_bounded_line(valid.as_slice(), 32)
            .await
            .expect("read valid");
        assert_eq!(ok, BoundedLineOutcome::Line("{\"ok\":true}\n".to_owned()));

        let empty: &[u8] = b"";
        let eof = read_bounded_line(empty, 32).await.expect("read eof");
        assert_eq!(eof, BoundedLineOutcome::Eof);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn daemon_refuses_to_unlink_regular_file_or_symlink() {
        let temp = tempfile::tempdir().expect("tempdir");
        let regular_file = temp.path().join("important.txt");
        fs::write(&regular_file, "keep me").expect("write file");

        let err = run_pre_commit_daemon(&PreCommitDaemonArgs {
            socket: Some(regular_file.clone()),
            idle_secs: 1,
        })
        .await
        .expect_err("must refuse regular file");
        assert!(err.contains("non-socket"), "unexpected error: {err}");
        assert_eq!(fs::read_to_string(&regular_file).unwrap(), "keep me");

        let sock_path = temp.path().join("real.sock");
        let _listener = std::os::unix::net::UnixListener::bind(&sock_path).expect("bind sock");
        let symlink_path = temp.path().join("link.sock");
        std::os::unix::fs::symlink(&sock_path, &symlink_path).expect("symlink");
        assert!(!is_unix_socket(&symlink_path), "symlink to socket must NOT pass is_unix_socket");
    }
}
