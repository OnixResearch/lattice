# Content-Addressed 16 KiB Delta Checkpoints and Live Migration Specification

## ADDED Requirements

### Requirement: Sparse 16 KiB `ca-bao.16k.v1` delta-tree checkpoint manifest
r[lattice.ca_checkpoint.delta_tree_manifest] Lattice MUST represent workspace and Tier 2 microVM disk checkpoints using an immutable, BLAKE3-sealed `lattice.ca-checkpoint-tree.v1` manifest referencing 16 KiB `ca-bao.16k.v1` chunks and explicit bounded delta chains (`max_delta_chain_depth`). Corrupted chunks, missing parent digests, or depth overflows MUST fail closed before restore.

#### Scenario: Delta checkpoint roundtrips with bounded chain depth and tamper refusal
r[lattice.ca_checkpoint.delta_tree_manifest.scenario.roundtrip_and_tamper]
- GIVEN a base workspace checkpoint `C0` and a modified workspace differing by 16 chunks of 16 KiB
- WHEN Lattice creates delta checkpoint `C1` and restores it onto a clean target directory
- THEN restored file bytes MUST match the modified workspace bit-for-bit, `C1` MUST store only the 16 dirty chunks, and flipping one bit in any referenced chunk MUST fail restore closed with a typed verification error

### Requirement: Deduplicated speculative agent and chaos forks
r[lattice.ca_checkpoint.deduplicated_speculative_forks] Parallel speculative forks launched from a shared `lattice.ca-checkpoint-tree.v1` base MUST share unchanged 16 KiB chunks in the unified CA store and materialize via copy-on-write reflinks or read-only base overlays so incremental storage scales strictly with dirty chunks rather than full workspace size.

#### Scenario: Eight parallel forks deduplicate unchanged 16 KiB chunks
r[lattice.ca_checkpoint.deduplicated_speculative_forks.scenario.parallel_fork_dedup]
- GIVEN a 64 MiB base checkpoint `C0` and 8 parallel workflow forks each modifying 64 KiB of distinct files
- WHEN all 8 forks commit checkpoints `C1..C8`
- THEN total incremental bytes written to the CA store MUST stay proportional to the 8 × 64 KiB dirty deltas plus manifests rather than 8 × 64 MiB

### Requirement: Fenced live cross-host delta migration over Iroh
r[lattice.ca_checkpoint.live_iroh_delta_migration] Migrating a paused attempt from Host A to Host B MUST commit a signed `lattice.ca-checkpoint-tree.v1` checkpoint, advance a monotonic fence token, refuse attempts in `unknown` storage-commit state, and stream strictly missing dirty 16 KiB chunks over `mantle-iroh-mesh` with per-chunk Bao verification.

#### Scenario: Cross-host migration transfers only dirty chunks and fences stale host
r[lattice.ca_checkpoint.live_iroh_delta_migration.scenario.dirty_chunk_handoff]
- GIVEN Host A and Host B both holding base checkpoint `C0` (64 MiB), where Host A pauses an attempt after dirtying 256 KiB
- WHEN the attempt migrates to Host B over `mantle-iroh-mesh`
- THEN Host B MUST fetch only the dirty 16 KiB chunks plus manifest, resume cleanly with an incremented fence token, and any subsequent stale commit from Host A MUST be refused fail-closed
- AND attempting to migrate an attempt in `unknown` commit state MUST fail closed without transferring ownership

### Requirement: Compact portable remote incident fork pointers
r[lattice.ca_checkpoint.portable_incident_fork] `runs export-incident` MUST emit a compact Ed25519-signed `lattice.portable-incident.v1` manifest referencing scrubbed `ca://` cassette and checkpoint tree roots plus allowlisted peer `iroh_blob_ticket`s so `lattice replay --fork <node>` lazily streams only required chunks over Iroh QUIC without transferring full remote workspaces upfront.

#### Scenario: Local fork replays remote incident lazily from signed pointer
r[lattice.ca_checkpoint.portable_incident_fork.scenario.lazy_remote_fork]
- GIVEN a failed remote workflow on Peer A exporting a signed `lattice.portable-incident.v1` pointer under 8 KiB
- WHEN a developer runs `lattice replay --fork node_3` locally against Peer A over `mantle-iroh-mesh`
- THEN Lattice MUST verify the incident signature, lazily stream only the chunks needed for `node_3`'s prefix inputs and fork workspace, execute zero subprocesses for nodes `1..2`, and reject unsigned or tampered pointers fail-closed
