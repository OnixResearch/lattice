//! Opt-in Iroh-CAS fleet memoization bridge and output-hash early cutoff.
//!
//! Connects Lattice's bounded `Memoizer` and deterministic BLAKE3 key projection
//! to a 5-peer Iroh CAS mesh (`/etc/kiln/mantle-cas-peers.json` schema).
//!
//! Non-claim boundary: a verified cache hit or early-cutoff short-circuit is
//! strictly advisory and NEVER bypasses fresh authority, revocation, or durable
//! approval policies.

// r[impl derive.lattice.iroh_memo_cutoff]

use std::collections::BTreeMap;
use std::collections::BTreeSet;
use std::sync::Arc;
use std::sync::Mutex;

use serde::Deserialize;
use serde::Serialize;

use super::core::Config;
use super::core::Key;
use super::core::RequestProjection;
use super::core::project_key;
use super::store::Memoizer;

pub const MANTLE_CAS_PEERS_SCHEMA: &str = "kiln.mantle-cas-peers.v1";
pub const IROH_CAS_MEMO_ENTRY_SCHEMA: &str = "lattice.iroh-cas-memo-entry.v1";
pub const IROH_ONLY_TRANSPORT: &str = "iroh-only";
const ENTRY_SEAL_DOMAIN: &[u8] = b"lattice.iroh-cas-memo-entry.v1:seal";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IrohCasMemoError {
    InvalidJson(String),
    UnsupportedSchema(String),
    UnsupportedTransport(String),
    EmptyStorePrefix,
    EmptyPeers,
    DuplicatePeerHost(String),
    InvalidPeerField {
        host: String,
        field: &'static str,
    },
    InvalidIrohEndpoint(String),
    InvalidDigest {
        field: &'static str,
        value: String,
    },
    UnknownPeerHost(String),
    EmptyField(&'static str),
    TamperedDigest {
        field: &'static str,
        expected: String,
        observed: String,
    },
    CacheKeyMismatch {
        expected: String,
        observed: String,
    },
    LocalMemoizer(String),
    Projection(super::core::ProjectionError),
    LockPoisoned,
}

impl std::fmt::Display for IrohCasMemoError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidJson(message) => write!(formatter, "invalid mantle CAS peers JSON: {message}"),
            Self::UnsupportedSchema(schema) => write!(formatter, "unsupported Iroh CAS schema: {schema}"),
            Self::UnsupportedTransport(transport) => write!(formatter, "unsupported Iroh CAS transport: {transport}"),
            Self::EmptyStorePrefix => formatter.write_str("mantle CAS store_prefix must not be empty"),
            Self::EmptyPeers => formatter.write_str("mantle CAS peer mesh must contain at least one peer"),
            Self::DuplicatePeerHost(host) => write!(formatter, "duplicate Iroh CAS peer host: {host}"),
            Self::InvalidPeerField { host, field } => {
                write!(formatter, "invalid peer field `{field}` for host `{host}`")
            }
            Self::InvalidIrohEndpoint(endpoint) => {
                write!(formatter, "invalid iroh endpoint (expected iroh://<64 lowercase hex>): {endpoint}")
            }
            Self::InvalidDigest { field, value } => {
                write!(formatter, "invalid BLAKE3 digest for `{field}` (expected b3:<64 lowercase hex>): {value}")
            }
            Self::UnknownPeerHost(host) => write!(formatter, "host `{host}` is not registered in the Iroh CAS mesh"),
            Self::EmptyField(field) => write!(formatter, "required field `{field}` must not be empty"),
            Self::TamperedDigest {
                field,
                expected,
                observed,
            } => write!(
                formatter,
                "tampered Iroh CAS memo entry `{field}`: expected {expected}, observed {observed}"
            ),
            Self::CacheKeyMismatch { expected, observed } => {
                write!(formatter, "Iroh CAS memo cache_key mismatch: expected {expected}, observed {observed}")
            }
            Self::LocalMemoizer(message) => write!(formatter, "local memoizer failure: {message}"),
            Self::Projection(error) => write!(formatter, "cache key projection failed: {error}"),
            Self::LockPoisoned => formatter.write_str("Iroh CAS fleet store lock is poisoned"),
        }
    }
}

impl std::error::Error for IrohCasMemoError {}

impl From<super::core::ProjectionError> for IrohCasMemoError {
    fn from(error: super::core::ProjectionError) -> Self {
        Self::Projection(error)
    }
}

impl From<super::store::Error> for IrohCasMemoError {
    fn from(error: super::store::Error) -> Self {
        Self::LocalMemoizer(error.to_string())
    }
}

/// One peer entry from `/etc/kiln/mantle-cas-peers.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IrohCasPeerConfig {
    pub host: String,
    pub address: String,
    pub cache_endpoint: String,
    pub iroh_port: u16,
    pub role: String,
    pub transport: String,
    pub capabilities: Vec<String>,
}

/// Top-level `/etc/kiln/mantle-cas-peers.json` document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IrohCasMeshConfig {
    pub schema: String,
    pub store_prefix: String,
    pub transport: String,
    pub peers: Vec<IrohCasPeerConfig>,
}

/// Content-addressed fleet memo entry stored in local `Memoizer` and Iroh CAS peers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IrohCasMemoEntryV1 {
    pub schema: String,
    pub cache_key: String,
    pub node_id: String,
    pub operation_contract_revision: String,
    pub input_digest: String,
    pub output_digest: String,
    pub payload_bytes: Vec<u8>,
    pub producer_host: String,
    pub producer_endpoint: String,
    pub entry_digest: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExecuteNodeReason {
    CacheMiss,
    AuthorityRefreshRequired,
    UpstreamOutputChanged {
        prior_output_digest: String,
        current_output_digest: String,
    },
}

/// Early-cutoff execution decision for a DAG node backed by the Iroh-CAS fleet mesh.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MemoEarlyCutoffDecision {
    CacheHitEarlyCutoff {
        cache_key: String,
        output_digest: String,
        source_host: String,
        payload_bytes: Vec<u8>,
        downstream_short_circuited: bool,
    },
    ExecuteNode {
        cache_key: String,
        reason: ExecuteNodeReason,
    },
}

/// Validates a strict `b3:<64 lowercase hex>` content digest.
pub fn is_valid_b3_digest(value: &str) -> bool {
    let Some(hex_part) = value.strip_prefix("b3:") else {
        return false;
    };
    is_lower_hex_64(hex_part)
}

/// Computes `b3:<64 lowercase hex>` over arbitrary bytes.
pub fn compute_b3_digest(bytes: &[u8]) -> String {
    format!("b3:{}", blake3::hash(bytes).to_hex())
}

fn is_lower_hex_64(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

fn is_valid_iroh_endpoint(endpoint: &str) -> bool {
    let Some(node_id) = endpoint.strip_prefix("iroh://") else {
        return false;
    };
    is_lower_hex_64(node_id)
}

/// Formats a Lattice `node_result_cache::Key` into its canonical `b3:<64 hex>` string.
pub fn format_cache_key(key: Key) -> String {
    format!("b3:{}", key.to_hex())
}

/// Parses and strictly validates `/etc/kiln/mantle-cas-peers.json` into its peer roster.
pub fn parse_mantle_cas_peers_json(raw: &str) -> Result<Vec<IrohCasPeerConfig>, IrohCasMemoError> {
    let mesh = parse_mantle_cas_mesh_json(raw)?;
    Ok(mesh.peers)
}

/// Parses and strictly validates the full `/etc/kiln/mantle-cas-peers.json` mesh document.
pub fn parse_mantle_cas_mesh_json(raw: &str) -> Result<IrohCasMeshConfig, IrohCasMemoError> {
    let mesh: IrohCasMeshConfig =
        serde_json::from_str(raw).map_err(|error| IrohCasMemoError::InvalidJson(error.to_string()))?;
    if mesh.schema != MANTLE_CAS_PEERS_SCHEMA {
        return Err(IrohCasMemoError::UnsupportedSchema(mesh.schema));
    }
    if mesh.transport != IROH_ONLY_TRANSPORT {
        return Err(IrohCasMemoError::UnsupportedTransport(mesh.transport));
    }
    if mesh.store_prefix.trim().is_empty() {
        return Err(IrohCasMemoError::EmptyStorePrefix);
    }
    if mesh.peers.is_empty() {
        return Err(IrohCasMemoError::EmptyPeers);
    }
    let mut seen_hosts = BTreeSet::new();
    for peer in &mesh.peers {
        validate_peer(peer)?;
        if !seen_hosts.insert(peer.host.clone()) {
            return Err(IrohCasMemoError::DuplicatePeerHost(peer.host.clone()));
        }
    }
    Ok(mesh)
}

fn validate_peer(peer: &IrohCasPeerConfig) -> Result<(), IrohCasMemoError> {
    if peer.host.trim().is_empty() {
        return Err(IrohCasMemoError::InvalidPeerField {
            host: peer.host.clone(),
            field: "host",
        });
    }
    if peer.address.trim().is_empty() {
        return Err(IrohCasMemoError::InvalidPeerField {
            host: peer.host.clone(),
            field: "address",
        });
    }
    if !is_valid_iroh_endpoint(&peer.cache_endpoint) {
        return Err(IrohCasMemoError::InvalidIrohEndpoint(peer.cache_endpoint.clone()));
    }
    if peer.iroh_port == 0 {
        return Err(IrohCasMemoError::InvalidPeerField {
            host: peer.host.clone(),
            field: "iroh_port",
        });
    }
    if peer.role.trim().is_empty() {
        return Err(IrohCasMemoError::InvalidPeerField {
            host: peer.host.clone(),
            field: "role",
        });
    }
    if peer.transport != IROH_ONLY_TRANSPORT {
        return Err(IrohCasMemoError::UnsupportedTransport(peer.transport.clone()));
    }
    Ok(())
}

impl IrohCasMemoEntryV1 {
    /// Constructs a sealed, content-addressed memo entry for a node output.
    pub fn build(
        cache_key: Key,
        node_id: impl Into<String>,
        operation_contract_revision: impl Into<String>,
        input_digest: impl Into<String>,
        payload_bytes: Vec<u8>,
        producer_host: impl Into<String>,
        producer_endpoint: impl Into<String>,
    ) -> Result<Self, IrohCasMemoError> {
        let node_id = node_id.into();
        let operation_contract_revision = operation_contract_revision.into();
        let input_digest = input_digest.into();
        let producer_host = producer_host.into();
        let producer_endpoint = producer_endpoint.into();

        if node_id.trim().is_empty() {
            return Err(IrohCasMemoError::EmptyField("node_id"));
        }
        if operation_contract_revision.trim().is_empty() {
            return Err(IrohCasMemoError::EmptyField("operation_contract_revision"));
        }
        if !is_valid_b3_digest(&input_digest) {
            return Err(IrohCasMemoError::InvalidDigest {
                field: "input_digest",
                value: input_digest,
            });
        }
        if producer_host.trim().is_empty() {
            return Err(IrohCasMemoError::EmptyField("producer_host"));
        }
        if !is_valid_iroh_endpoint(&producer_endpoint) {
            return Err(IrohCasMemoError::InvalidIrohEndpoint(producer_endpoint));
        }

        let cache_key_str = format_cache_key(cache_key);
        let output_digest = compute_b3_digest(&payload_bytes);
        let entry_digest = compute_entry_seal(
            IROH_CAS_MEMO_ENTRY_SCHEMA,
            &cache_key_str,
            &node_id,
            &operation_contract_revision,
            &input_digest,
            &output_digest,
            &producer_host,
            &producer_endpoint,
        );

        Ok(Self {
            schema: IROH_CAS_MEMO_ENTRY_SCHEMA.to_string(),
            cache_key: cache_key_str,
            node_id,
            operation_contract_revision,
            input_digest,
            output_digest,
            payload_bytes,
            producer_host,
            producer_endpoint,
            entry_digest,
        })
    }

    /// Verifies schema, digest grammar, payload BLAKE3 match, and sealed envelope digest.
    /// Fails closed on any tampering.
    pub fn verify_integrity(&self) -> Result<(), IrohCasMemoError> {
        if self.schema != IROH_CAS_MEMO_ENTRY_SCHEMA {
            return Err(IrohCasMemoError::UnsupportedSchema(self.schema.clone()));
        }
        if !is_valid_b3_digest(&self.cache_key) {
            return Err(IrohCasMemoError::InvalidDigest {
                field: "cache_key",
                value: self.cache_key.clone(),
            });
        }
        if !is_valid_b3_digest(&self.input_digest) {
            return Err(IrohCasMemoError::InvalidDigest {
                field: "input_digest",
                value: self.input_digest.clone(),
            });
        }
        if !is_valid_b3_digest(&self.output_digest) {
            return Err(IrohCasMemoError::InvalidDigest {
                field: "output_digest",
                value: self.output_digest.clone(),
            });
        }
        if !is_valid_b3_digest(&self.entry_digest) {
            return Err(IrohCasMemoError::InvalidDigest {
                field: "entry_digest",
                value: self.entry_digest.clone(),
            });
        }
        if !is_valid_iroh_endpoint(&self.producer_endpoint) {
            return Err(IrohCasMemoError::InvalidIrohEndpoint(self.producer_endpoint.clone()));
        }

        let actual_output_digest = compute_b3_digest(&self.payload_bytes);
        if actual_output_digest != self.output_digest {
            return Err(IrohCasMemoError::TamperedDigest {
                field: "output_digest",
                expected: self.output_digest.clone(),
                observed: actual_output_digest,
            });
        }

        let expected_seal = compute_entry_seal(
            &self.schema,
            &self.cache_key,
            &self.node_id,
            &self.operation_contract_revision,
            &self.input_digest,
            &self.output_digest,
            &self.producer_host,
            &self.producer_endpoint,
        );
        if expected_seal != self.entry_digest {
            return Err(IrohCasMemoError::TamperedDigest {
                field: "entry_digest",
                expected: expected_seal,
                observed: self.entry_digest.clone(),
            });
        }

        Ok(())
    }
}

#[allow(clippy::too_many_arguments)]
fn compute_entry_seal(
    schema: &str,
    cache_key: &str,
    node_id: &str,
    operation_contract_revision: &str,
    input_digest: &str,
    output_digest: &str,
    producer_host: &str,
    producer_endpoint: &str,
) -> String {
    let mut hasher = blake3::Hasher::new();
    hasher.update(ENTRY_SEAL_DOMAIN);
    for field in [
        schema,
        cache_key,
        node_id,
        operation_contract_revision,
        input_digest,
        output_digest,
        producer_host,
        producer_endpoint,
    ] {
        let len = u64::try_from(field.len()).unwrap_or(u64::MAX);
        hasher.update(&len.to_be_bytes());
        hasher.update(field.as_bytes());
    }
    format!("b3:{}", hasher.finalize().to_hex())
}

#[derive(Debug, Default)]
struct FleetMirror {
    peer_entries: BTreeMap<String, BTreeMap<String, IrohCasMemoEntryV1>>,
}

/// Bounded local `Memoizer` bridged to a multi-peer Iroh CAS mesh with output-hash early cutoff.
pub struct IrohCasMemoStore {
    local_host: String,
    peers: Vec<IrohCasPeerConfig>,
    local_memoizer: Memoizer<IrohCasMemoEntryV1>,
    fleet_mirror: Arc<Mutex<FleetMirror>>,
}

impl IrohCasMemoStore {
    /// Creates an Iroh-CAS fleet memo store anchored on `local_host` within `peers`.
    pub fn new(
        local_host: impl Into<String>,
        peers: Vec<IrohCasPeerConfig>,
        memoizer_config: Config,
    ) -> Result<Self, IrohCasMemoError> {
        let local_host = local_host.into();
        if peers.is_empty() {
            return Err(IrohCasMemoError::EmptyPeers);
        }
        let mut seen = BTreeSet::new();
        for peer in &peers {
            validate_peer(peer)?;
            if !seen.insert(peer.host.clone()) {
                return Err(IrohCasMemoError::DuplicatePeerHost(peer.host.clone()));
            }
        }
        if !seen.contains(&local_host) {
            return Err(IrohCasMemoError::UnknownPeerHost(local_host));
        }

        let local_memoizer = Memoizer::new(memoizer_config)?;
        Ok(Self {
            local_host,
            peers,
            local_memoizer,
            fleet_mirror: Arc::new(Mutex::new(FleetMirror::default())),
        })
    }

    pub fn local_host(&self) -> &str {
        &self.local_host
    }

    pub fn peers(&self) -> &[IrohCasPeerConfig] {
        &self.peers
    }

    /// Projects a deterministic BLAKE3 cache key using Lattice's canonical `project_key`.
    pub fn project_node_key(
        node_identity: &str,
        operation_contract_revision: &str,
        normalized_inputs: &[u8],
        capability_context: Option<&[u8]>,
    ) -> Result<Key, IrohCasMemoError> {
        let key = project_key(RequestProjection {
            node_identity: node_identity.as_bytes(),
            operation_contract_revision: operation_contract_revision.as_bytes(),
            normalized_inputs,
            capability_context,
        })?;
        Ok(key)
    }

    /// Publishes a verified memo entry locally and into the local peer's Iroh CAS namespace.
    pub fn publish_local(
        &self,
        key: Key,
        node_id: &str,
        operation_contract_revision: &str,
        input_digest: &str,
        payload_bytes: Vec<u8>,
    ) -> Result<IrohCasMemoEntryV1, IrohCasMemoError> {
        let peer = self
            .peers
            .iter()
            .find(|candidate| candidate.host == self.local_host)
            .ok_or_else(|| IrohCasMemoError::UnknownPeerHost(self.local_host.clone()))?;
        let entry = IrohCasMemoEntryV1::build(
            key,
            node_id,
            operation_contract_revision,
            input_digest,
            payload_bytes,
            peer.host.clone(),
            peer.cache_endpoint.clone(),
        )?;
        entry.verify_integrity()?;
        self.local_memoizer.insert(key, entry.clone())?;
        let mut guard = self.fleet_mirror.lock().map_err(|_| IrohCasMemoError::LockPoisoned)?;
        guard.peer_entries.entry(peer.host.clone()).or_default().insert(entry.cache_key.clone(), entry.clone());
        Ok(entry)
    }

    /// Ingests an entry advertised by a remote CAS peer (e.g., `britton-mac-pro` -> `aspen3`).
    /// Does not trust the peer blindly: caller lookup still verifies integrity fail-closed,
    /// and `ingest_remote_peer_entry` optionally allows seeding tampered entries only when
    /// testing raw peer storage via `seed_raw_peer_entry_for_verification`.
    pub fn ingest_verified_peer_entry(&self, peer_host: &str, entry: IrohCasMemoEntryV1) -> Result<(), IrohCasMemoError> {
        if !self.peers.iter().any(|peer| peer.host == peer_host) {
            return Err(IrohCasMemoError::UnknownPeerHost(peer_host.to_string()));
        }
        entry.verify_integrity()?;
        let mut guard = self.fleet_mirror.lock().map_err(|_| IrohCasMemoError::LockPoisoned)?;
        guard.peer_entries.entry(peer_host.to_string()).or_default().insert(entry.cache_key.clone(), entry);
        Ok(())
    }

    /// Seeds a raw peer entry without pre-validation so fail-closed lookup tamper rejection
    /// can be exercised end-to-end against corrupted remote peer responses.
    pub fn seed_unverified_peer_entry(&self, peer_host: &str, entry: IrohCasMemoEntryV1) -> Result<(), IrohCasMemoError> {
        if !self.peers.iter().any(|peer| peer.host == peer_host) {
            return Err(IrohCasMemoError::UnknownPeerHost(peer_host.to_string()));
        }
        let mut guard = self.fleet_mirror.lock().map_err(|_| IrohCasMemoError::LockPoisoned)?;
        guard.peer_entries.entry(peer_host.to_string()).or_default().insert(entry.cache_key.clone(), entry);
        Ok(())
    }

    /// Looks up `key` in the local bounded `Memoizer` first, then deterministically across
    /// configured Iroh CAS peers. Every returned entry is verified fail-closed against its
    /// BLAKE3 payload digest, envelope seal, and requested cache key.
    pub fn fetch_verified(&self, key: Key) -> Result<Option<IrohCasMemoEntryV1>, IrohCasMemoError> {
        let expected_cache_key = format_cache_key(key);

        if let Some(local) = self.local_memoizer.get(key)? {
            verify_entry_for_key(&local, &expected_cache_key)?;
            return Ok(Some((*local).clone()));
        }

        let found = {
            let guard = self.fleet_mirror.lock().map_err(|_| IrohCasMemoError::LockPoisoned)?;
            let mut matched = None;
            for peer in &self.peers {
                if let Some(entries) = guard.peer_entries.get(&peer.host)
                    && let Some(entry) = entries.get(&expected_cache_key)
                {
                    matched = Some(entry.clone());
                    break;
                }
            }
            matched
        };

        if let Some(entry) = found {
            verify_entry_for_key(&entry, &expected_cache_key)?;
            self.local_memoizer.insert(key, entry.clone())?;
            return Ok(Some(entry));
        }

        Ok(None)
    }

    /// Evaluates whether a downstream DAG node can short-circuit via output-hash early cutoff
    /// across machines, preserving fresh authority/revocation boundaries.
    ///
    /// - If `authority_and_revocation_fresh` is `false`, returns `ExecuteNode` with
    ///   `AuthorityRefreshRequired` (never bypasses authority or revocation checks).
    /// - If `upstream_prior_output_digest` and `upstream_current_output_digest` are both
    ///   provided and differ, returns `ExecuteNode` with `UpstreamOutputChanged`.
    /// - Otherwise checks local + fleet Iroh-CAS peers, verifies BLAKE3 integrity fail-closed,
    ///   and returns `CacheHitEarlyCutoff` on a verified hit or `ExecuteNode(CacheMiss)`.
    pub fn decide_early_cutoff(
        &self,
        key: Key,
        authority_and_revocation_fresh: bool,
        upstream_prior_output_digest: Option<&str>,
        upstream_current_output_digest: Option<&str>,
    ) -> Result<MemoEarlyCutoffDecision, IrohCasMemoError> {
        let cache_key = format_cache_key(key);

        if !authority_and_revocation_fresh {
            return Ok(MemoEarlyCutoffDecision::ExecuteNode {
                cache_key,
                reason: ExecuteNodeReason::AuthorityRefreshRequired,
            });
        }

        let mut downstream_short_circuited = false;
        if let (Some(prior), Some(current)) = (upstream_prior_output_digest, upstream_current_output_digest) {
            if !is_valid_b3_digest(prior) {
                return Err(IrohCasMemoError::InvalidDigest {
                    field: "upstream_prior_output_digest",
                    value: prior.to_string(),
                });
            }
            if !is_valid_b3_digest(current) {
                return Err(IrohCasMemoError::InvalidDigest {
                    field: "upstream_current_output_digest",
                    value: current.to_string(),
                });
            }
            if prior != current {
                return Ok(MemoEarlyCutoffDecision::ExecuteNode {
                    cache_key,
                    reason: ExecuteNodeReason::UpstreamOutputChanged {
                        prior_output_digest: prior.to_string(),
                        current_output_digest: current.to_string(),
                    },
                });
            }
            downstream_short_circuited = true;
        }

        match self.fetch_verified(key)? {
            Some(entry) => Ok(MemoEarlyCutoffDecision::CacheHitEarlyCutoff {
                cache_key,
                output_digest: entry.output_digest,
                source_host: entry.producer_host,
                payload_bytes: entry.payload_bytes,
                downstream_short_circuited,
            }),
            None => Ok(MemoEarlyCutoffDecision::ExecuteNode {
                cache_key,
                reason: ExecuteNodeReason::CacheMiss,
            }),
        }
    }
}

fn verify_entry_for_key(entry: &IrohCasMemoEntryV1, expected_cache_key: &str) -> Result<(), IrohCasMemoError> {
    if entry.cache_key != expected_cache_key {
        return Err(IrohCasMemoError::CacheKeyMismatch {
            expected: expected_cache_key.to_string(),
            observed: entry.cache_key.clone(),
        });
    }
    entry.verify_integrity()
}

#[cfg(test)]
mod tests {
    use super::*;

    const FIVE_PEER_MESH_JSON: &str = r#"{
      "schema": "kiln.mantle-cas-peers.v1",
      "store_prefix": "/mantle/store",
      "transport": "iroh-only",
      "peers": [
        {
          "host": "britton-desktop",
          "address": "192.168.1.252",
          "cache_endpoint": "iroh://28cf19f99706446aecf018707285beb6c9fa5795638333506ec4193476a72398",
          "iroh_port": 7781,
          "role": "coordinator+builder",
          "transport": "iroh-only",
          "capabilities": ["x86_64-linux", "mantle-cas", "rust-cache", "kvm"]
        },
        {
          "host": "aspen3",
          "address": "192.168.1.132",
          "cache_endpoint": "iroh://0841dd9524010c7c6a97e997ae2e7c54f56e19d963a4696343c1ab7dc68caf71",
          "iroh_port": 7781,
          "role": "builder",
          "transport": "iroh-only",
          "capabilities": ["x86_64-linux", "mantle-cas", "rust-cache"]
        },
        {
          "host": "aspen1",
          "address": "192.168.1.239",
          "cache_endpoint": "iroh://9565dbd2a98edde539542579e270e40ef4d675db065a214d372f267f9cd70cf4",
          "iroh_port": 7781,
          "role": "builder",
          "transport": "iroh-only",
          "capabilities": ["x86_64-linux", "mantle-cas", "rust-cache"]
        },
        {
          "host": "aspen2",
          "address": "192.168.1.130",
          "cache_endpoint": "iroh://666610da54a2a0872d81ba91dc213a8b1a2e62b3ef4deb924dfbb8d3fce73d17",
          "iroh_port": 7781,
          "role": "builder",
          "transport": "iroh-only",
          "capabilities": ["x86_64-linux", "mantle-cas", "rust-cache"]
        },
        {
          "host": "britton-mac-pro",
          "address": "100.106.23.67",
          "cache_endpoint": "iroh://3045fa126eced690307e2d86013c8af9315784fb3e7e6d1d0ff9c4cae898ad47",
          "iroh_port": 7781,
          "role": "builder",
          "transport": "iroh-only",
          "capabilities": ["aarch64-linux", "mantle-cas", "rust-cache"]
        }
      ]
    }"#;

    fn test_memoizer_config() -> Config {
        Config {
            capacity_entries: Some(16),
            promotion_threshold: 0,
            low_watermark_entries: 8,
            high_watermark_entries: 16,
        }
    }

    #[test]
    fn parses_five_peer_mantle_cas_mesh_schema() {
        let peers = parse_mantle_cas_peers_json(FIVE_PEER_MESH_JSON).expect("valid 5-peer mesh");
        assert_eq!(peers.len(), 5);
        assert_eq!(peers[0].host, "britton-desktop");
        assert_eq!(peers[1].host, "aspen3");
        assert_eq!(peers[4].host, "britton-mac-pro");
        assert!(peers[4].capabilities.iter().any(|cap| cap == "aarch64-linux"));
    }

    #[test]
    fn rejects_non_iroh_transport_or_bad_endpoint_fail_closed() {
        let bad_transport = FIVE_PEER_MESH_JSON.replace("\"iroh-only\"", "\"http\"");
        let err = parse_mantle_cas_peers_json(&bad_transport).expect_err("must reject non-iroh transport");
        assert!(matches!(err, IrohCasMemoError::UnsupportedTransport(_)));

        let bad_endpoint = FIVE_PEER_MESH_JSON.replace(
            "iroh://28cf19f99706446aecf018707285beb6c9fa5795638333506ec4193476a72398",
            "https://example.invalid/cas",
        );
        let err = parse_mantle_cas_peers_json(&bad_endpoint).expect_err("must reject non-iroh endpoint");
        assert!(matches!(err, IrohCasMemoError::InvalidIrohEndpoint(_)));
    }

    #[test]
    fn cross_machine_output_hash_early_cutoff_short_circuits_downstream_node() {
        let peers = parse_mantle_cas_peers_json(FIVE_PEER_MESH_JSON).expect("peers");
        let mac_store = IrohCasMemoStore::new("britton-mac-pro", peers.clone(), test_memoizer_config()).expect("mac");
        let aspen3_store = IrohCasMemoStore::new("aspen3", peers, test_memoizer_config()).expect("aspen3");

        let upstream_output_v1 = compute_b3_digest(b"canonical-tree-bundle-v1");
        let upstream_output_v2_converged = compute_b3_digest(b"canonical-tree-bundle-v1");

        let downstream_key = IrohCasMemoStore::project_node_key(
            "cairn.verify_recipe:wave4",
            "cairn.verify_recipe@1.0.0",
            upstream_output_v1.as_bytes(),
            Some(b"capability:read-snapshot"),
        )
        .expect("project key");

        // Published on britton-mac-pro (aarch64)
        let mac_entry = mac_store
            .publish_local(
                downstream_key,
                "cairn.verify_recipe:wave4",
                "cairn.verify_recipe@1.0.0",
                &upstream_output_v1,
                b"verified_derived:ok".to_vec(),
            )
            .expect("publish on mac");

        // Replicated over Iroh CAS mesh to aspen3 (x86_64)
        aspen3_store.ingest_verified_peer_entry("britton-mac-pro", mac_entry.clone()).expect("ingest peer entry");

        // Upstream re-executes and converges to the identical output digest -> downstream short-circuits!
        let decision = aspen3_store
            .decide_early_cutoff(
                downstream_key,
                true,
                Some(&upstream_output_v1),
                Some(&upstream_output_v2_converged),
            )
            .expect("early cutoff decision");

        assert_eq!(
            decision,
            MemoEarlyCutoffDecision::CacheHitEarlyCutoff {
                cache_key: format_cache_key(downstream_key),
                output_digest: mac_entry.output_digest,
                source_host: "britton-mac-pro".to_string(),
                payload_bytes: b"verified_derived:ok".to_vec(),
                downstream_short_circuited: true,
            }
        );
    }

    #[test]
    fn upstream_output_change_or_stale_authority_forces_execution() {
        let peers = parse_mantle_cas_peers_json(FIVE_PEER_MESH_JSON).expect("peers");
        let store = IrohCasMemoStore::new("aspen3", peers, test_memoizer_config()).expect("store");
        let prior = compute_b3_digest(b"upstream-v1");
        let changed = compute_b3_digest(b"upstream-v2");
        let key = IrohCasMemoStore::project_node_key("node-b", "v1", prior.as_bytes(), None).expect("key");
        store.publish_local(key, "node-b", "v1", &prior, b"cached-output".to_vec()).expect("publish");

        // Stale authority must NEVER reuse cached result
        let auth_decision =
            store.decide_early_cutoff(key, false, Some(&prior), Some(&prior)).expect("authority decision");
        assert_eq!(
            auth_decision,
            MemoEarlyCutoffDecision::ExecuteNode {
                cache_key: format_cache_key(key),
                reason: ExecuteNodeReason::AuthorityRefreshRequired,
            }
        );

        // Diverged upstream output digest forces re-execution
        let changed_decision =
            store.decide_early_cutoff(key, true, Some(&prior), Some(&changed)).expect("changed decision");
        assert_eq!(
            changed_decision,
            MemoEarlyCutoffDecision::ExecuteNode {
                cache_key: format_cache_key(key),
                reason: ExecuteNodeReason::UpstreamOutputChanged {
                    prior_output_digest: prior,
                    current_output_digest: changed,
                },
            }
        );
    }

    #[test]
    fn tampered_peer_digest_or_payload_fails_closed() {
        let peers = parse_mantle_cas_peers_json(FIVE_PEER_MESH_JSON).expect("peers");
        let store = IrohCasMemoStore::new("aspen3", peers, test_memoizer_config()).expect("store");
        let input_digest = compute_b3_digest(b"input-bytes");
        let key = IrohCasMemoStore::project_node_key("node-tamper", "v1", input_digest.as_bytes(), None).expect("key");

        let mut tampered = IrohCasMemoEntryV1::build(
            key,
            "node-tamper",
            "v1",
            &input_digest,
            b"honest-payload".to_vec(),
            "aspen1",
            "iroh://9565dbd2a98edde539542579e270e40ef4d675db065a214d372f267f9cd70cf4",
        )
        .expect("build entry");

        // Tamper payload bytes without updating digest
        tampered.payload_bytes = b"forged-payload".to_vec();
        store.seed_unverified_peer_entry("aspen1", tampered).expect("seed raw");

        let err = store.decide_early_cutoff(key, true, None, None).expect_err("must reject tampered payload");
        assert!(matches!(err, IrohCasMemoError::TamperedDigest { field: "output_digest", .. }));

        // Also reject tampered entry_digest seal even when payload matches output_digest
        let mut bad_seal = IrohCasMemoEntryV1::build(
            key,
            "node-tamper",
            "v1",
            &input_digest,
            b"honest-payload".to_vec(),
            "aspen2",
            "iroh://666610da54a2a0872d81ba91dc213a8b1a2e62b3ef4deb924dfbb8d3fce73d17",
        )
        .expect("build entry");
        bad_seal.entry_digest = compute_b3_digest(b"forged-seal");
        let seal_err = bad_seal.verify_integrity().expect_err("must reject tampered seal");
        assert!(matches!(seal_err, IrohCasMemoError::TamperedDigest { field: "entry_digest", .. }));
    }
}
