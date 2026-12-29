# Changelog

All notable changes to Lattice are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
Semantic Versioning. This project is pre-1.0, so minor releases may change
interfaces.

## [Unreleased]

### Changed

- Moved the patched transitive `verified-logic` source from Trellis
  `d65974b1` to the public Terrane revision
  `65058ec60d69e405ffd324c44cf9fcba5177d453` (formerly Trellis), the newest
  Terrane revision compatible with the pinned Choregraph and vendored Basalt
  `vstd` 2026-01-25 cohort; this also updates `cap-std` to 4.0.3.
- Refreshed the vendored Mantle snapshot to `78ec18f8fb7e7e632d20d23a52c06046fa147f07`
  (including the `mantle-build-contract::async_api` consumer contract, the
  bounded-tree-backed wasm consumer verifier with exact declared source-closure
  inventory enforcement, and caret `cap-std` requirements in Mantle and Bounded
  Tree revision `4d5e4edd56d33427f3530a65e55c4fa62a73c354` so consumers on
  `cap-std` 4.0.3 unify cleanly). The snapshot is trimmed to the Cargo build
  closure and verifier contract while retaining referenced test/fixture evidence,
  excluding upstream `.cairn/` historical logs outside referenced test fixtures
  and unrelated change archives.
- Refreshed the vendored Aspen render snapshot to
  `b36c83e3fb32d94bb2494bf6db6e50f9519a17e5`, updating producer job/execution
  contracts to v2, the worker compute binding to the latest Aspen/Molten
  surface, the live-reliability harness child entry path, and the pre-commit
  cargo-octet hook to use the flake-pinned toolchain.
- Updated the Vein pre-commit remediation parser for the latest Vein schema
  fields (`rel_path`, `mneme_severity`, `mneme_rule_id`, `action`, and
  non-blocking advisory findings).
- Completed and archived `integrate-consumer-release-readiness`: added
  `lattice.release_integration.selection` traceability markers in
  `cairn-policy/default.ncl` and `tests/test_release_readiness_integration.rs`,
  observed real native MCP validation inputs (`scripts/release-readiness-inputs.rs`)
  and `cairn agent-receipt complete`, verified `fixtures/release-readiness/canonicalization.json`
  and `determinism coverage-audit` / Lattice-owned `determinism replay` cases,
  and synced `.cairn/specs/release-integration/spec.md`.

### Fixed

- Fixed operation-pack analyzer cancellation so skipped required analyzers cannot report success,
  kept staged pre-commit operation-pack paths stable across snapshots and receipts, scrubbed
  hyphenated secret headers from pre-commit incidents, and extended the vendor refresh ignore
  check to the TOON snapshot tree.
- Restored the ignored Mantle snapshot source
  `crates/crunch-spacewasm-core/src/results.rs` to version control and
  documented the post-refresh ignored-file check.
- Restored maintained source-authoring scenario markers, cleared full-gate
  Clippy condition-combination findings, and refreshed root and Lattice Core
  Octet baselines to the current workspace/profile cohort.
- Resynced `vendor-cargo-deps/bounded-exec/Cargo.lock` to the declared upstream
  revision, declared it in Bounded Exec's `SOURCE` path selection, and added
  `tests/test_vendor_snapshot_integrity.rs` to guard vendor SOURCE inventories,
  compile-time `include_str!`/`include_bytes!` inputs, Aspen snapshot hashes,
  and Lattice-owned vendor whitespace metadata.
- Component operation-pack source-closure admission now walks the actual
  capability-relative tree and requires an exact manifest file path, byte
  length, and BLAKE3 match; Vein remediation severity prefers
  `mneme_severity`; and the vendored Mantle `spacewasm-reference` README
  trailing blank lines were removed upstream.
- Complete `complete-tui-nickel-authoring-parity` and re-enable all 3 TUI PTY
  regression tests in `tests/test_tui_ux_completion.rs`:
  - Reordered `FocusPanel::Canvas` contextual help in
    `src/tui/panels/layout/footer.rs` so `C-W: fields` and `C-D: diagnostics`
    remain visible without overflowing a 120-column terminal.
  - Added `WorkflowWithControls` (`construction_profile`, `construction_runtime`,
    `control_dependencies`) coverage as `Mode::AdmittedPlan` in
    `src/tui/authoring/catalog.rs`, plus unit tests for active-editor cleanup
    and stale-selection rejection on `State::delete_selected_nodes` and `Esc`
    cancellation on `config.condition.branches.add`.

### Added
- Explicit `animus_implementation` attempt profile, with a separate framed
  revision, a pinned injected native host seam and retained, exact-request
  child-lineage inspection. Missing host refuses before dispatch; missing or
  crossed lineage stays unobserved. OMP request bytes and revisions remain
  unchanged. A standalone Animus adapter still requires its separately
  reviewed cross-repository publication and pin.

- Optional Animus SecretSpec and guarded SOPS credential provider integration
  (`adopt-animus-secretspec-sops-providers`):
  - Typed Nickel `animus-secretspec` provider contract
    (`contracts/credential-providers.ncl`), positive/negative configuration
    fixtures (`tests/fixtures/credential-providers/{positive,negative}/*.ncl`),
    and `CredentialProviderConfig` (`kind = "animus-secretspec"`) in
    `lattice::credentials` / `AppConfig`, preserving fail-closed behavior when
    `animus-secretspec` is disabled and `"env"`-only compatibility when
    `credential_providers` is empty.
  - Wired `AppConfig::credential_registry` / `workflow_credential_registry` and
    context-aware `resolve_in_context` across all production boundaries
    (headless/bound execution, scheduler, orchestration, approval/gate resume,
    webhook triggers/admission/controls, operation requests, candidate broker,
    and TUI lifecycle/validation/editing).
  - Added TUI configured-provider selection (`credential_providers` + `"env"`),
    non-resolving safe reachability probing (`"configured; reachability not
    probed"`), atomic node credential deletion, and comprehensive positive,
    negative, hostile-sentinel, and compatibility tests.
- Optional transient systemd service launcher for the candidate worker sandbox
  (Lattice #30): `candidate_worker::sandbox::launcher::{SandboxLauncher, Direct,
  Systemd}` and `candidate_worker::sandbox::systemd::{Bus, Config, plan_launch}`,
  wired through `candidate_worker::{run_with_launcher,
  run_and_publish_with_launcher}` and `candidate_worker::omp::run_with_launcher`.
  Direct-child `bwrap` (`Direct`) remains the default for hosts without systemd.
  `Systemd` launches byte-identical `bwrap` argv inside a transient service unit
  (`ProtectKernelTunables=no`, `RestrictAddressFamilies=AF_UNIX AF_NETLINK`,
  `KillMode=control-group`, `KillSignal=SIGKILL`) with a scoped
  cancellation/deadline watchdog and synchronous `systemctl stop` teardown so
  hardened dispatchers retain `ProtectKernelTunables=yes` and `AF_UNIX`-only
  address families.
- Guest workflow exchange over vsock (Lattice #11, Lattice side). The exchange
  transport serves through a `Listener` seam: the Unix path keeps its wire
  behaviour, and a new guest listener binds `VMADDR_CID_ANY:port` under
  `lattice.workflow-vsock-transport-profile.v1` and admits only an ordered
  peer-CID allow-list. `exchange_connected` runs the client over a
  caller-connected stream. Handler profile
  `lattice.workflow-exchange-handler-profile.v2` selects a `unix` or `vsock`
  listener under its own identity domain; version one is unchanged, and workflow
  pause and resume stay refused. The pure reconnect rule table
  (`lattice.workflow-exchange-recovery.v1`) and observation continuity check
  (`lattice.workflow-observation-continuity.v1`) ship as the Kiln-facing
  fixtures `exchange-recovery-fixtures-v1.json` and `continuity-fixtures-v1.json`.
  Evidence is Q0/Q1 only: real `AF_VSOCK` is not exercised here.
- VM execution profile and host model gateway (Lattice #10). New records:
  `lattice.vm-execution-profile.v1`, authored in Nickel and admitted with
  typed refusals (`live_precopy` is refused at this revision), and
  `lattice.vm-attempt-binding.v1`, which names no placement. Their framed
  BLAKE3 identities and positive and negative fixtures are published under
  `fixtures/vm-profile/`. An implementation-attempt request may carry
  `vm_binding` and `vm_profile`. When present, the request must declare
  `network: false`, match its own envelope, attempt and fence, name a mode
  the profile offers, and use a credential-free forwarding broker
  (`lattice.model-broker-forwarded-upstream.v1`). That broker sends each
  admitted request over vsock to the new `lattice model-gateway serve`, keeps
  the direct route's settlement semantics, and blocks the worker before spawn
  when no host gateway is reachable. The gateway serves only the VMM's PID,
  enforces the binding deadline on the host clock, and passes each request
  through Kiln's `lattice.vm-effect-authority.v1` (`Admit` before one upstream
  call with the host-only credential, `Settle` after it). A lost settlement
  stays `uncertain` and is never retried. Forwarded model requests are
  numbered per attempt rather than per broker run: repair step `n` starts at
  `(n - 1) * max_requests`, so one host gateway serves every repair step of a
  VM-bound attempt and refuses reused indices. Indices only increase, and they
  can have gaps. The gateway rereads the host clock after the C3 `Admit`; at or
  past the binding deadline it never calls the upstream, settles `cancelled`
  and refuses with `deadline`. `inspect` reports `vm-guest` facts for bound
  attempts. Implementation attempts always report `checkpoint: unavailable` in
  `inspect`, and a VM binding that requests `application_checkpoint` mobility
  for an attempt is refused. Without the new fields, requests and broker
  profiles keep their bytes, identities and behaviour. Evidence: Q0 and Q1
  over Unix sockets with a scripted model; no VM, vsock, live model or second
  host.
- Application checkpoint restart (Lattice #12). `lattice workflow-exchange
  serve --checkpoint-binding <json>` binds one route with a
  `lattice.application-checkpoint-binding.v1` whose checkpoint is
  `workflow-node-boundary-v1`. The route publishes
  `lattice.application-checkpoint-manifest.v1` manifests at completed-node
  boundaries and synchronously before every effect reservation, so every effect
  that may have run is named as uncertain by a committed manifest; sensitive
  outputs are never written. Manifests carry only the measured `elapsed_ms`
  budget; model requests and cost stay with the host's per-binding budget
  ledger. `runtime.lattice_revision` includes a digest of the checkpoint,
  restore and exchange sources. `lattice application-checkpoint restore`
  only adopts: it admits a committed manifest under Kiln's opaque admission
  reference into a fresh state root, and the serving exchange runs adopted
  executions, observable and cancellable through the same exchange, including
  ones still `queued` behind the active-execution limit. The exchange indexes
  waiting adoptions once and rescans only when the store's adoption count
  moves, instead of listing and loading every adoption on each exchange
  request that finds a free slot. `serve` binds its
  listener before starting any adopted execution, and records an adoption
  `Unknown` without running it when the serving binding declares no checkpoint
  or differs from the adoption's deadline, attempt binding, `environment` or
  `workspace`. The adoption records the workspace path restore wrote into;
  an adoption written by `39936a19` lacks it and is refused under every
  binding, so it needs a fresh restore. Uncertain
  nodes are adopted as `Unknown` and never replayed, and sibling manifests can
  only add uncertainty, budget and cancellation. The restart request carries
  Kiln's required `cancellation_requested`, ORed into admission, so a Cancel
  acknowledged after the last checkpoint survives a restart. An execution,
  adopted or freshly dispatched, whose Cancel is recorded before its worker
  marks it running ends `cancelled` without running; before, an adopted one
  ended `failed` because the ready frontier blocked every node on the
  cancellation, and a fresh one whose Cancel won the race against that
  transition was left for the next request to mark `unknown`. The worker
  reloads after every compare-and-swap a Cancel wins, at that transition and
  when it writes the outcome, so repeated Cancels no longer leave it
  `unknown`. A Cancel that
  lands after that transition but before the first node is dispatched also
  ends `cancelled`: when every node failed on the ready frontier's
  cancellation stall, nothing ran, so the execution no longer ends `failed`;
  a run with any other node result keeps its observed outcome. Restore refuses a
  target binding with a different deadline (`carry_forward`) or attempt
  binding (`crossed_binding`), and commits the adoption only after every check
  and the workspace write, so a refused restore adopts nothing. Each restored
  workspace file is written through a synced temporary file renamed into
  place, and a failed workspace write, including a failed directory fsync
  after the rename, removes the files the restore already wrote, so a
  failure leaves no partial file at a restored path. Temporary files are
  named `.lattice-write.<16 hex>.tmp` whatever the target name, so a file
  named close to the 255-byte limit restores; snapshots skip that name and
  restore removes leftovers of it from the directories it writes to. The
  `lattice.application-restart-receipt.v1` receipt distinguishes application
  restart, VM continuation and fresh retry; `application-checkpoint inspect`
  reads a checkpoint root. Without a binding the hook is absent and restore
  refuses with `checkpoint_unavailable`. Fixtures are under
  `fixtures/application-checkpoint/`. Evidence: Q0 and a Q1 two-root restart
  after SIGKILL on one host; no cross-host, VM, live-model or native-ARM claim.
- Standalone operator repair (Lattice #6). `lattice implementation-attempt
  run --repair-checks CATALOG` runs a request with a repair policy through
  operator ports when no embedder supplies repair ports: one pinned OMP step
  per iteration through the single-shot workspace boundary and OMP launcher,
  and each declared check as one bounded process of the operator's pinned
  Nix store catalog through the candidate worker's bubblewrap route on its
  read-only copy, with a cleared environment, a private network, no broker
  and bounded output. The ports are used only while the configuration's
  `effect_authority` profile grants `lattice://agent/1` and
  `lattice://process/2` for the request's worker profile revision, checked
  before the fence record, before every step's intent and before every
  check; otherwise the run is refused before any launch as
  `repair_ports_unavailable` (with `check_catalog`) or the new
  `repair_authority_denied`, a grant withdrawn before a step or before a
  revision's checks ends the loop as `authority_withdrawn` with the additive
  cause `effect_authority`, and one withdrawn between checks leaves the later
  checks unrun and the loop `uncertain`. A cancellation during the checks ends
  it as `cancelled`. Each step launches on
  the tree the previous step left, so a workspace changed between steps is
  blocked. OMP exits, signal deaths inside the sandbox (`128 + N`) and host
  stops are `exited`, cancellation `cancelled`, and every other launcher
  outcome, including a stop at a deadline the admission capped, `unknown`;
  check statuses of 126 and above are unknown, not failures. Each step
  retains `repair/omp-step-N.{jsonl,json}`, and `prepare` prints the profile
  requirements as `repair_authority`. New public items:
  `candidate_worker::omp::stop` (how a failed launch ended) and
  `engine::effect::standalone::check_subjects` (one profile evaluation
  checking non-workflow grants). Requests without a repair policy are
  unchanged.
- Export and inventory of repaired candidates (Lattice #6).
  `implementation-attempt export-candidate` exports the exact final candidate
  revision of a retained `correct_candidate` or `repaired_candidate` repair
  disposition after the single-shot export's request, intent, output and
  revision-seam checks (a revoked revision is still `export_revoked`). Export
  and `inspect` act only on the complete, typed and request-bound record set:
  the disposition (now `lattice.implementation-attempt-repair-observation.v2`)
  and the intent and record (`...repair-step.v2`) of every step. Export
  replays the run in the pure core: repairs within the admitted policy and the
  global bound, every step exited with the loop's parent and failure classes,
  every revision re-derived (`...candidate-revision.v2`, which also binds the
  execute bits) with a receipt bound to this work, attempt, fence, workspace
  and base, and every verdict re-derived from the check observations and the
  retained integrity of each check's copy. The workspace must keep the
  checked execute bits, and the whole receipt, changed paths included, must
  re-derive from it and the retained base digests of the changed paths. New
  `dispatched:true` refusals: `repair_outcome_unknown` (no retained
  disposition, never guessed), `repair_not_candidate` and
  `repair_disposition_invalid`. `inspect` reports a repair disposition as
  `terminal_observed` with its kind, within `lattice.worker-inventory.v3`,
  only when the records agree with the kind and show every started worker
  exited or cancelled; `uncertain` (`worker_outcome`) and unrecorded step
  intents stay `dispatch_recorded_outcome_unknown`, and contradicted records
  are an error. Recovery still prints a first-schema disposition of this
  attempt, which export and inventory never act on; recovery and inventory
  refuse any other first-schema record alike as malformed or crossed.
  Single-shot attempts behave as before.
- Typed `params` and a required `mode` for workflow-template bundle
  manifests (Lattice #27). Schema 2 manifests declare `mode = "read_only"`
  or `"mutating"` and a closed list of parameters typed `bool`, `integer`,
  `enum` or `relative_path`, each with bounds, a default or `required`, and
  1 to 8 `LATTICE_PARAM_*` environment targets on shell nodes. The pure
  `workflow_template::params::resolve` rejects unknown names, wrong types,
  out-of-bounds values and missing required values without echoing a value,
  and returns the values with a BLAKE3 identity. `workflow_template::bind`
  writes them only as environment values and re-runs bundle admission. It
  rebinds an optional orchestration and returns a bundle whose identity
  covers the template, the values and the bound workflow revision. Commands
  may read a bound variable
  only as `"${NAME}"`, and binding never changes a node kind, command or
  `authority inspect` grant. Modes are classified conservatively: only file
  reads and image inputs are read-only, so any shell, operation, HTTP, agent,
  subworkflow or file write is mutating. A `read_only` bundle with such a
  node fails with `mode_violation`. Save and start require a bound bundle
  (`ParamsUnbound`) and an admitted mode (`ModeViolation`), and the TUI
  browser marks each bundle's mode. The four built-in bundles move to schema
  2 as `mutating`. The catalog review's `--root` becomes the typed
  `catalog_root` parameter, and the guarded bundles keep their pinned
  `--root .`. Schema 1 manifests still load as `mutating` without
  parameters; see `docs/workflow-template-bundles.md`. A shell node that
  receives a value must be one simple command of safe literals and whole-word
  `"${NAME}"` references, so a value never takes the command-name position
  and the shell never parses it as syntax. As defense in depth
  (case-insensitive, shells also with a version or `-static` suffix such as
  `bash5` or `bash-static`), the
  first word may not name a shell, an argument-executing or evaluating
  builtin such as `trap`, `jobs`, `coproc`, `mapfile`, `enable`, `let` or
  `declare`, or a common wrapper such as `tmux` or `hyperfine`; later words
  may not name a shell; and `-exec`, `-execdir`, `-ok`, `-okdir` and `-c` are
  refused. `git` and `find` stay usable. Its `cwd` and `env` may hold no
  `{{…}}` expression (`param_target_expression`), and its static env or
  credential bindings may not set `BASH_FUNC_*`, `%%`, `BASH_ENV`,
  `SSH_CLIENT`, `SSH2_CLIENT`, `SHLVL`, `HOME`, `SHELLOPTS`, `BASHOPTS` or
  `PS4` keys, nor may its env hold `$` or a backtick (`param_target_env`);
  `ENV` stays allowed. A
  `LATTICE_PARAM_*` credential key is refused. `ValidatedBundle` content is
  read through accessors only, and save, activation planning and start
  re-verify bound values, content, revisions, template and identity. An
  unbound bundle is refused with `ParamsUnbound`; for a bound bundle a mode
  failure is `mode_violation` and anything else is
  `bound_content_drift`. A schema 1 manifest that names `mode` or
  `params`, even as `null`, is refused. `bind` reconciles the bound
  workflow's source association as the store does, so a bundle bound to
  non-default values carries `MaterializedFork` and re-saves and activates
  as exact instead of conflicting with its own saved copy.
- Git-backed runbook catalogs admitted through content-addressed operation
  packs (Lattice #29). A pack can carry workflow-template bundles as
  `workflow_bundle` content under `workflow-templates/<bundle-id>/`, pinned by
  per-file identities and a declared loader `bundle_identity`; the pack
  identity covers every bundle byte, and packs without bundles keep their
  identity. `lattice pack catalog-fetch` is the only networked step: it
  fetches one full SHA-1 or SHA-256 commit from a `file://`, `https://` or
  `ssh://` repository through bounded `git` with a cleared environment and
  lazy fetching disabled. The commit's trees are fetched with
  `--filter=blob:none`, then only the selected blobs. Every file git writes
  is capped at the remaining `--maximum-transfer-bytes` budget, and blob sizes
  and their total are checked before any content is read. It refuses symlink
  and submodule members and an unexpected `--pack-identity`, and publishes a
  verified tree create-only from a private, handle-pinned staging directory.
  Only `file://` is exercised by tests. `lattice pack catalog-install` reads
  local bytes only: pack byte drift, before admission or while capturing the
  bytes to install, refuses the whole pack while naming every drifted bundle;
  after admission each bundle is decided independently (loader diagnostics
  such as compatibility, `identity_mismatch`, `pack_content_mismatch`,
  `catalog_conflict`, `catalog_capacity` at the loader's 64-bundle limit) and
  the good ones are renamed one at a time from a private, handle-pinned
  staging directory. Installation grants no effect authority.
  `lattice pack catalog-list` lists a catalog through the workflow-template
  loader. A seed catalog fixture is retained in
  `tests/fixtures/runbook-catalog`. See `docs/operation-packs.md`.
- Typed `--input` values for `lattice run` and `lattice authority inspect`
  (Lattice #28). `--input NAME=VALUE` is repeatable and `--input-file PATH`
  holds one JSON object of at most 64 KiB; a name may appear only once across
  both. The file is opened without blocking and must be a regular file, and
  `lattice run` reads inputs before it opens the store. Saving a bound
  workflow-template bundle now retains its template binding by identity, and
  a run with inputs loads only that bundle's directory and rebinds through
  the exact template with `workflow_template::bind`, then passes the same
  bound-content re-verification as start (`bound_content_drift`). Inputs are
  refused without a retained binding (save again from the bundle), for a
  template without parameters, after the saved workflow or the template
  drifted, or for a workflow with an approval gate. Wrong, unknown, missing,
  duplicate and secret-like inputs fail before a run id is reserved, a record
  is written or a node runs, and diagnostics never echo a value. The secret
  rule applies to `relative_path` parameters only: a secret word in the name
  or binding key, a value component or stem in a known provider token format,
  or a random-looking piece of 20 or more letters and digits that mixes
  classes and has no word-length lowercase runs. It is a pattern check: names
  of short `-`/`_`-joined pieces can be refused, and a token behind long
  lowercase words can be missed.
  Credential references remain the only secret path. The run records its
  input identity (template, bound identity, bound workflow revision, value
  identity, names and kinds, no values) in the same transaction that reserves
  its run id. `runs show` displays it in an `inputs` object, and `authority
  inspect` with the same inputs reports the grants of the bound revision. The
  identities are unsalted, so values are omitted from output, not hidden.
  Runs without inputs keep their identity, records and output bytes; see
  `docs/workflow-template-bundles.md#run-inputs`.
- Bounded same-attempt repair and the Kiln #61 budget lineage for
  implementation attempts (Lattice #6). The v3 request accepts two optional
  fields; without them a request keeps its bytes, identity and profile
  revision and runs as before. `repair`
  (`lattice.implementation-attempt-repair-policy.v1`) admits failure classes,
  1 to 8 repair iterations within the envelope's turns, an elapsed bound,
  aggregate model and tool budgets, one check executor and the required
  checks with their configuration identities, and is framed into the profile
  revision. A pure loop decides every spawn and ends in `correct_candidate`,
  `repaired_candidate`, `budget_exhausted`, `cancelled`, `uncertain`,
  `not_repairable`, `checks_rejected`, `lineage_blocked`, `kiln_owned`,
  `fence_superseded` or `authority_withdrawn`. Every candidate is captured on
  the host as a new revision of the same attempt and fence and every declared
  check is rebound to it and run against its own read-only copy of that
  revision; exit status, worker claims and skipped, missing, reconfigured,
  crossed or self-approved checks cannot pass it, and a check whose copy
  changed bytes, file type or permission bits is rejected as
  `candidate_drift`. Each repair step after the first rechecks its fence,
  execution binding and managed revision under the fence lock, and a lost
  binding or revision ends the loop as the post-dispatch
  `authority_withdrawn`. The worker and check ports are given the time left
  before the elapsed bound, read immediately before each call (after the
  step lock and after the check's copy is written), and the clock and the
  charged totals are checked again after each step and before a passing
  disposition, so a step or check
  that overruns the elapsed bound, a policy budget or the lineage remainder
  ends as `budget_exhausted` and an unreadable clock as `uncertain`. A
  cancelled or unknown worker outcome outranks any proposal of changed work.
  Embedders supply `Ports::repair` (worker, check and clock ports); the
  standalone CLI refuses a repair request as `repair_ports_unavailable`. Step
  intents, step records and the disposition are retained write-once under
  `repair/`, and recovery only reports the retained disposition. `lineage`
  (`lattice.kiln-budget-lineage.v1`) maps Kiln `339116f6`'s lineage
  explanation, account remainder and serving gate, and accepts every
  dimension name Kiln's `Alias` admits, reporting the ones Lattice cannot
  charge as unaccounted; a blocker, backpressure or exhausted remainder is
  refused before the fence record, writing only the attempt-fence's closure
  marker (`lineage_blocked`, `lineage_exhausted`), every step draws from the
  one account, and a child is
  admitted only within the remainder. Usage is attributed per phase with the
  existing provenance and unknown counts stay unknown. `cli::Ports` gains the
  `repair` field. See `docs/candidate-worker.md`.
- Workflow-agent revisions (Lattice #25, fixture level). A
  `lattice.workflow-agent-bundle.v1` bundle binds a compiled workflow-intent
  plan (compiler revision and artifact, plan, graph, runtime profile, Cairn
  cohort and per-obligation identities) to one worker bundle. Its definition
  is `lattice-workflow-agent-definition-v1` over the pairing name and the
  worker definition, and its revision the bare-hex
  `lattice-workflow-agent-revision-v1` digest of the binding, so the existing
  lifecycle prepares, qualifies, promotes, pins, revokes and rolls it back
  unchanged, and an evaluation of another plan or of the worker alone is
  `subject_mismatch`. `lattice agent-revision resolve-workflow` and
  `desire-workflow` compose it from an implementation-attempt request and a
  typed intent naming this compiler executable; `inspect` adds
  `workflow_slots` (`lattice.workflow-agent-revision-slots.v1`), the
  projection Kiln #84 would read with workflow and worker revisions apart.
  `workflow::adaptation::propose` describes a changed plan, prompt, tool,
  requirement or policy as a new revision with an applicability decision
  fixed to `unknown` (owners Cairn #14 and Kiln #83) and changes no
  lifecycle. Plain agent bundles keep their bytes and identities. An
  implementation-attempt request may name one in the optional
  `workflow_agent` field (`{definition, revision}`), which is per-attempt
  and not part of the profile revision; absent, a request keeps its bytes,
  identity and profile revision. `seam::subject` is the one subject
  selection: with the field, `seam::admit`, `effect`, `retained` and `close`
  key on the workflow-agent definition and revision, and admission requires
  `--revision-store`, a stored bundle and `workflow::check_attempt` against
  the request's profile revision. An unknown, mismatched or revoked pair, or
  a plain agent bundle named as one, is `revision_not_admitted` with
  `dispatched:false` after the fence record and before any binding or intent.
  `seam::effect`, `retained` and `close` also compare the revision, so a
  request naming another revision of the same definition never acts on a
  pinned session (`session_conflict`). `inspect` reads the attempt's pin
  from the workflow-agent lifecycle. See `docs/agent-revisions.md`.
- An inert draft-schema comparison of the NVIDIA agent-package proposal
  (`697872570744c8cfc1cf6b1d72e04db66e1a2c83`) with Lattice bundle
  identities: a reviewed skill, a plugin that bundles that skill's whole file
  tree, 34 negative cases and the payload-change, relocation, revocation and
  rollback cases through the existing lifecycle. The harness recomputes each
  file's SHA-256 from the supplied bytes and checks the observed layer size
  against its descriptor before bounding the expansion ratio. The version
  annotation is not a direct identity input, but changing it changes the
  manifest digest and so the evidence subject and revision. Decision: useful
  mapping, adoption deferred. No archive, registry, installer or activation
  controller is involved, and no Cargo dependency is added: SHA-256 comes
  from the *ring* provider of the existing `rustls` dev-dependency. See
  `docs/agent-package-comparison.md`.
- Qualification attachments for agent revisions (Animus #18, Lattice #25).
  `lattice agent-revision promote` and `rollback` accept a repeatable
  `--qualification-attachment PATH`. Each file must be a regular,
  non-symlinked file of at most 16 KiB. The attachment port answers through
  the vendored `animus_runtime::qualification::qualify` for the exact
  definition, bare revision, task family and required class. `Qualified`
  keeps its reference, class, protocol, verifier, observation time and
  `fixture`/`live` provenance label (recorded, never gating), and
  each producer refusal maps to the same `not_qualified` reason. The named
  `--qualification-ref` must equal the answer's reference. A qualified answer
  now carries the subject it was produced for, taken from the decoded
  attachment, and promotion and rollback refuse an answer for another
  definition or revision (`subject_mismatch`) or task family
  (`scope_mismatch`) even when it names the requested reference. Without
  attachments the CLI still refuses as `qualification_unavailable` (owner
  `animus#18`). The vendored Animus snapshot moves to
  `e6f27948b19ea2e1bcb67428ca2e12f7acb6e558` (the qualification module with
  its review fixes and workspace-Octet fixes that change no behavior), adding
  only the qualification module. A favorable attachment is evidence, not
  promotion authority, and live efficacy is not claimed. See
  `docs/agent-revisions.md`.
- Immutable agent revision lifecycle (#25, sections 1 to 5). `lattice
  agent-revision` resolves an inert bundle from an exported
  implementation-attempt request, records the desired revision, prepares it
  through an injected preparation port, promotes or rolls back the revision
  selected for new sessions with an exact `qualification_ref`, an expected
  rollout generation and an idempotent request identifier, revokes revisions,
  attachments and sessions, pins sessions and cleans up unretained artifacts.
  The revision is the existing profile revision, used verbatim; the pure core
  is `lattice_core::agent_revision`, and lifecycles persist in a
  version-checked `agent_revision_lifecycles_v1` table. Bounds count only
  what is still referenced (live sessions, a sliding window of receipts,
  revisions nothing references are forgotten), so admission, desire,
  promotion and rollback never exhaust for good, and revoking a referenced
  target is never refused. Every refusal, including a refused
  `admit-session`, exits non-zero. The session-admission seam takes the
  admission mode its caller records, so sessions admitted before a
  definition became managed stay unmanaged. The standalone CLI
  reports preparation as `unknown` and refuses promotion as
  `qualification_unavailable` (owner `animus#18`). `implementation-attempt
  run`, `recover`, `export-candidate` and `inspect` take an optional
  `--revision-store`: a run admits the attempt's session (its envelope
  identity) before writing anything, records the admission mode and pin in
  `intent.json`, checks the effect right before the worker spawns and closes
  the session after the terminal result, where `unknown_session` counts as
  already closed. Without a store an attempt is unmanaged and unchanged. See
  `docs/agent-revisions.md`.
- Coordinator transport for Kiln #45's `kiln-lattice-dispatch --worker-request`
  (#6). Implementation-attempt requests may declare `network:false` and the
  coordinator's `dispatch_plan` identity; `network:true` is refused. A run
  records its attempt per work and fence before any binding or intent, and
  stale fences, crossed attempts and substituted request bytes are refused with
  a typed `lattice.implementation-attempt-refusal.v1` record before any effect
  of that request. Its `dispatched` field states whether a worker effect of
  the attempt may have started: `true` for a substituted request, whose
  attempt directory holds another request's intent, and for a superseded
  request whose directory holds an intent.
  Recovery that finds no intent closes the attempt, so a late or duplicate run
  can never dispatch. Every observation, including binding refusals and the new
  `not_started_closed_by_recovery` status, carries the exact envelope and
  request identity. A `cairn_artifact` source must name its exact
  `change/stage/artifact`; issue and task identity bytes are unchanged. See
  `docs/candidate-worker.md`.
- Worker inventory facts for Kiln #60 (#24, #25). Each profile carries a
  definition identity that is stable across revisions
  (`lattice-worker-definition-v1`). It also carries declared `task_families`
  and `tools`, which stay `unknown` when undeclared and are never empty.
  Lattice #25's desired, prepared, qualified and selected revisions are
  projected from the definition's lifecycle when `inspect` is given
  `--revision-store`, and each instance carries its session's pinned
  revision. Every slot is `unmanaged` (no store or no lifecycle), `unknown`
  with the owner that can supply it, or `recorded`. `task_families` is
  `qualified` only when every declared family has a current qualification of
  the profile's revision, listed in `capability_qualifications` with its
  Animus #18 attachment identity, evidence class and `fixture`/`live`
  provenance. Profiles and non-terminal instances carry bounded
  closed-vocabulary wait reasons that name only published routes, including
  `revision_not_admitted` for a managed definition that would refuse a new
  session. Instances carry their definition identity and single-shot liveness
  (`not_started`, `exited` or `unknown` with `unobserved`/`stale`), never
  idle or live. An optional typed `lattice.worker-capability.v1` declaration
  in `contracts/worker-execution-binding.ncl` and the implementation-attempt
  request supplies the definition name and capability sets. It is part of the
  profile revision only when present, and malformed declarations are refused
  before any effect. See `docs/worker-inventory.md`.
- Default-off declared preference factors on projected role-protocol choices
  (#16). `admit_annotated_projection` admits a published Choregraph
  preference-annotation cohort, verifies its receipt and annotated local set, and
  records factors and world variables only under `record-declared-factors`.
  Exact-label admission, cursors, ownership and authority are unchanged. The
  default profile reports `factors-ignored-profile-off` and leaves the cohort and
  session bytes identical to the unannotated intake. The game mapping is reported
  as not formalized.
- An optional typed policy operation (#23): a versioned profile binds Animus's
  frozen-policy leaf (vendored at `1c370d50`) to one declared Condition node,
  validates receipts independently, resolves typed outcomes through a declared
  fallback, persists bounded decision records in run details (including runs
  that suspend at and resume from approval gates) and replays them without
  adapter work; a resume whose stored decision no longer matches the current
  profile or artifact is refused as stale. Disabled profiles leave runs
  byte-identical; the fixture comparison makes no improvement claim.
- A topological DAG rows view with bounded fork/join lanes, synchronized graph
  selection, live result metadata, and linear/fork-join/diamond snapshots.
- A bounded local planner/generator/evaluator example that runs real Rust builds
  and tests, retains failed-round handoffs, and caps aggregate retries and resources.
- An explicitly selected pinned-reference OMP JSONL candidate profile and typed
  post-start process/capture/teardown observations. The reviewed OMP 18.18.7 build
  passed real gpt-6.1-sol candidate production and local terminal-failure/cancellation
  qualification. Durable continuation remains unsupported by the pinned producer
  contract; independent acceptance and deployment qualification remain separate.
- Opt-in monotonic Octet baseline pruning, checked against complete admitted
  warning occurrences and the baseline identity-count bound so resolved
  findings cannot conceal additional debt.
- Bounded export of exact retained implementation candidates, with owned output
  modes and replay integrity checks; export never dispatches a worker, accepts
  a candidate, or integrates changes.
- An attempt-local model broker over a private Unix socket and network namespace,
  exact endpoint/model admission, host-only credential resolution, bounded calls
  and immutable runtime byte pins. Live OMP qualification remains explicit.
- Material-free configured agent profiles and persisted configuration provenance;
  these do not advertise worker ownership, compute reservations or service readiness.
- Captured workflow-source drafts with durable revision CAS, explicit admission,
  exact source archives and materialized-fork tracking.
- `authoring source-edit` provides a machine-readable exact member view and a
  native validated draft-only save guarded by both catalog and draft CAS.
- Native graph construction for captured Nickel programs (#20, #21):
  `import --construction` and `authoring draft --construction|--parameterized`
  evaluate captured modules in the companion `lattice-closed-eval-worker`
  (nickel-eval's captured-module profile) and compile them through Choregraph's
  `choregraph.graph-construction.v1` into the existing admission path. Workflows
  retain the observed module closure, template/instance origins (`authoring
  origin`, TUI navigation) and exact v3 runtime bindings; effects stay denied
  until a separate exact v3 grant is selected. Qualification runs on the host with
  `nix run .#construction-runtime-qualification -- NEW_DIR`, because a Nix build
  sandbox cannot present root-owned store executables.
- Worker compute binding for implementation attempts (#24 compute half, #13
  provenance): the `lattice.compute-allocation-observation.v1` consumer DTO for
  Aspen `aac7b5ba` compute-capacity records with bounded pure validation, a
  read-only injected `ComputeAllocationPort` (the standalone CLI uses
  `UnavailableComputePort`; embedders use `run_command_with_ports`), pure
  admission and pre-spawn revalidation, `execution-binding.json` written before
  the intent, `implementation-attempt inspect`, and `Scope::Attempt` usage
  provenance. Producer references stay opaque; no live provider, enforcement or
  serving qualification is claimed.
- Serving-owner request admission for implementation attempts (#24 serving
  half, #13 usage bindings): an optional `lattice.serving-binding.v1`
  declaration frozen into the execution binding, a read-only injected
  `serving::OwnerPort` (standalone `UnavailableOwner`; embedders pass
  `Ports` to `run_command_with_ports`), and Animus #17's pure serving gate run
  per request in the attempt-local model broker. Each request leaves a
  write-once dispatch intent and `lattice.model-request-observation.v1` record,
  summarized into per-service `served` model-request coverage of the attempt
  usage provenance (known versus unknown usage, deduplicated, never reset).
  Animus is re-vendored at `1c370d50` with `animus-frozen-policy`. Record
  evidence labels derive from the port's provenance (`live_endpoint` only for
  an embedder-admitted upstream call, otherwise `fixture` or
  `no_upstream_contact`). The usage summary carries an `overrun` block
  (reserved envelopes, known tokens, per-request overruns, unknown usage,
  refused requests, `is_exact_ceiling` false whenever usage is unknown); an
  optional `stop_on_overrun` refuses later served requests as `overrun-stopped`
  before any port call, and the broker's exhausted request budget is recorded
  once as `budget-exhausted`. `implementation-attempt inspect` reports that
  summary and serving readiness as its actual cause (`no_serving_port`) or the
  injected port's latest snapshot readiness and freshness. Fixture evidence
  only; no live serving owner, endpoint or device was exercised.
- An opt-in pure interaction-net worker profile (`lattice::inet`, #14 and #22) that
  runs the pinned Noble `2677ec88` `ngraph-net-i64/3` worker through the existing
  `bounded_process` operation-pack route. It admits only the canonical acyclic
  two-input wrapping-`i64` subset, re-measures artifacts before dispatch, lowers
  only the producer's fuel/input/retained/output ceilings, binds the report's
  producer revision, contract, limits and input bytes, and publishes results and
  non-authoritative diagnostics through operation data. A semantic interaction
  count is checked only when the receipt names the model theorems and pinned
  proof sources and two fresh admitted evaluations agree on output and count;
  otherwise it stays observed. Not adopted by default; no multicore, device or
  refinement claim.
- A finite, deterministic `workflow-intent` compile/compare boundary over explicit
  host-normalized facts. Plans are inert; typed Cairn/Kiln producer integration
  and execution acceptance remain separate prerequisites.
- An opt-in artifact-bound tiled-render consumer over Aspen's pinned native
  batch/render contracts, with durable unknown-outcome recovery and exact
  accepted-content verification. Remote aggregate-budget enforcement and usage
  telemetry remain unavailable from the selected producer.

### Changed

- Observed model requests are charged from complete broker evidence (Lattice
  #31). The attempt broker now records every request it relays in
  `model-requests/`, with or without a serving declaration: a synced
  `lattice.brokered-model-request-dispatch.v1` intent before upstream contact
  and a `lattice.brokered-model-request-observation.v1` terminal record, keyed
  by the broker's request index and naming no service. Such an attempt's
  `model_requests` coverage is the new `brokered_unattributed` summary instead
  of `unknown`; `unknown` stays for an attempt with no retained evidence.
  When every intent has a terminal record and none ended uncertain, the
  single-shot lineage draw and each repair step charge exactly the dispatched
  requests (a repair step counts its own index range) with `host_measured`
  provenance, possibly below the broker ceiling. Any other evidence keeps the
  ceiling with `unknown` provenance. The single-shot draw is retained as
  `lineage-draw.json` before the result and replayed as retained.
  - Breaking for embedders: `ModelRequestGate::admit` takes the broker's
    request index, `repair::step::Report` gains `observed_model_requests`
    (defaulting to `null`), and the operator `Launch` takes the step's broker
    gate.
  - Retained request evidence counts only under its own canonical file name: an
    intent or record copied to another name is refused before any charge, and a
    terminal record whose content or directory sync fails is removed, so a
    readable but never-durable record cannot prove an exact draw.
  - Recovery replays a retained draw even when part of the ledger was lost: the
    raw `model_requests` projection then degrades to `unknown` and records the
    conflict in `model_request_evidence` instead of discarding the frozen draw.
  - An operator check re-reads the admission clock after checking its pinned
    executable bytes and admitting the candidate-copy boundary, so preparation
    that consumes the remaining admission leaves the check unrun.
- Breaking: `github_ci::exchange::exchange` takes the typed native
  `basalt::mantle::Request` that the stable holder will sign, and its
  `BasaltPolicyRef`, in place of the exact project and resource strings.
  - The grant is delivered through Basalt's holder API, which binds it to
    that request's canonical resource. The request's subject must be the
    holder, and its service and project must be the admitted policy's.
  - Before any producer effect, Lattice still checks that subject, service,
    project, operation and canonical resource against the plan and policy.
  - Lattice still verifies the issued grant.
  - Each OIDC token now yields at most one exchange.
- The vendored Basalt snapshot moves from `fac0d7f1fd7ac936ca4d3f251f3287666e93d4bb`
  to published Basalt `main` `8f3b63139c74e46cbddaf8dea23fdb296f5c2478`, which
  adds `policy_projection` admission enforcement, `trusted_roots` verification
  on `UcanEnforcementBoundaries`, hardened OIDC exact-ref/environment/numeric-ID
  policy fields, and JWKS unknown-kid rate-limiting. UCAN stays at `fca62a6e`
  and `Cargo.lock` is unchanged.
- The vendored Basalt snapshot moves to published Basalt `main`
  `fac0d7f1fd7ac936ca4d3f251f3287666e93d4bb` (the Kiln cohort alignment). It
  includes the holder series and builds on `5e0f1f4c`, which adds:
  - the Kiln implementation v2 framing, source v1 operations and delegate rule;
  - UCAN `fca62a6e` with k256 0.14;
  - the ring RS256 OIDC check.

  `jsonwebtoken` leaves the dependency graph, and the k256 0.14 family
  (elliptic-curve 0.14, ecdsa 0.17, crypto-bigint 0.7, sec1 0.8) replaces
  0.13. Lattice does not yet verify Kiln-issued grants.
- Bounded Exec stays at the Radicle-admitted `29dac88e`. The stdin EPIPE race
  that can fail a successful process run under load, fixed upstream only on
  GitHub (`c33f1bd`, bounded-exec#2), remains a known limitation until a
  reviewed fixed revision is on the admitted Radicle RID.
- The `cairn` flake input moves from `317d3ff6` to Cairn `main`
  `63e503aefc05a225650a8e842ca5bebfdc0260f1`, which fails closed on unloadable
  consumer `release-readiness` policies (`unloadable-consumer-policy`), sets
  `repository_gate_policy_listed.source` dynamically for
  `consumer-selected-gates`, carries `policy_selection` on `sync` and `archive`
  receipts, and adds structural `immediate_action_commands` to generated
  workflow descriptors. `cairn-policy/contracts.ncl`,
  `cairn-policy/upstream-default.ncl`, and `cairn-policy/generated/cairn-policy.json`
  are refreshed from `63e503ae`; Lattice's own policy overlays remain unchanged.
- The `cairn` flake input moves from release-branch commit `47ea1b86` to
  Cairn `main` `317d3ff6`, which adds `implementation-ready` and refuses a
  malformed `release_readiness_policy.required_external_commands` instead of
  falling back to the producer's gates. The `contracts.ncl` and
  `upstream-default.ncl` policy snapshots and the generated policy are
  refreshed from the same revision, because its loader rejects the earlier
  `5e1fe08d` snapshots. Lattice's own policy overlays are unchanged
  (`align-cairn-main`).
- Breaking: `implementation_attempt::cli::run_command` takes the
  application configuration path, read only by a `run` of a request with a
  repair policy for its operator `effect_authority` profile (Lattice #6).
- Breaking: `agent-revision admit-session` refuses a request's own attempt
  session (its envelope identity) before any state change, with
  `attempt_session: … admitted only by lattice implementation-attempt run`,
  a narrowing relative to `db64cd65`, where it pinned that session outside
  the attempt's fence. Only `implementation-attempt run` admits an attempt's
  session, under the attempt's fence lock and behind its write-ahead record.
  Any other session is still pinned, after `run`'s request validation and
  from the same single read of the request (#6, Lattice #25).
- Breaking: the implementation-attempt profile revision is now the
  `lattice-worker-profile-revision-v2` identity, still spelled as bare hex,
  over profile-level configuration and the reviewed harness template: the OMP
  launch prefix `launch --cwd /workspace` and print options in argv order,
  read from the constants the shell passes to the worker, and the request
  schema. Changing any reviewed flag (tools, mode, `--no-session`, approval
  mode) is a new revision. The base snapshot, task prompt, broker expiry and
  workspace root no longer change it; the exact request bytes bind them.
  Every revision value changes, in requests, inventory and agent revision
  lifecycles. Attempts retained under the earlier framing are refused with
  `profile_revision_superseded` and are never re-executed or recovered;
  prepare new work again (#6, Lattice #25).
- Breaking: the implementation-attempt issue source kind is spelled
  `github_issue`, the name Kiln sends, instead of the derived `git_hub_issue`.
  Its identity tag is unchanged.
- Breaking: `implementation-attempt inspect` prints `lattice.worker-inventory.v3`
  with `lattice.worker-profile-facts.v3` and
  `lattice.worker-instance-observation.v3`, and
  `RuntimeOptions::worker_profile_facts` returns profile facts v3. No v1 or v2
  inventory is emitted or decoded. Readers that deny unknown fields, such as
  Kiln's `worker_inventory` adapter, must move to v3. The profile's
  `qualification_ref` is replaced by `capability_qualifications`, the five
  owned-unknown revision slots by four profile slots and the instance's
  `pinned` slot, and the `revision_selection_unpublished` wait reason by
  `revision_not_admitted`. v2 revisions used the earlier per-attempt framing,
  which the revision change above replaces.
- Breaking: with `--revision-store`, an implementation attempt of a
  lifecycle-managed definition is refused before any write unless its
  revision is selected for new sessions (`revision_not_admitted`), and is
  blocked right before spawn once its session, pinned revision or
  qualification is revoked (`revision_blocked`; recovery reports
  `not_dispatched_revision_blocked` and inventory
  `revision_blocked_before_dispatch`). Its `intent.json` becomes a
  `lattice.implementation-attempt-intent.v1` record of the admission mode and
  pin instead of the bare request identity. Recovering, inspecting or
  exporting a managed attempt requires its `--revision-store`, and exporting
  one is refused as `export_revoked` (`dispatched: true`, since the worker
  ran) once its session, revision or qualification is revoked.
  Attempts run without a store keep today's behavior and intent bytes
  (Lattice #25).
- Re-pinned Choregraph to `fcbae0aa` (Choregraph #4, default-off preference
  annotations). Its v1 receipts are byte-identical to `c3577352`; the source
  admission receipt, flake assertions and frozen role-protocol revision name the
  new revision. As with earlier re-pins, the frozen revision is part of every
  role-protocol cohort, so new session-plan identities differ from `c3577352` ones.
- Adopted published Choregraph `c3577352` and nickel-eval `f0ea0d2a` from their
  canonical Radicle seeds. The producer carries the imported-JSON merge repair, so
  the vendored `nickel-lang-core` snapshot and root patch are removed, along with
  52 transitive crates the crates.io `nickel-lang` REPL/formatter pulled in.
  Construction and restricted-lowering callers use the responsibility-qualified
  Choregraph APIs; persisted workflow/source archive keys are unchanged.
- **Breaking:** implementation-attempt requests are `lattice.implementation-attempt-run.v3`.
  Since 0.1.0 they dropped shared-network/namespace fields (scoped broker
  profiles require explicit readmission) and now require `worker_compute` and
  `execution_binding`; v1 and v2 requests are refused before any effect.
- Tests that need the immutable captured worker or v3 runtime are ignored in plain
  Cargo and `nextest` and run only in the host qualification; captured evaluation
  fails closed when no worker is selected.
- Re-keyed the root and `lattice-core` Octet baselines after the root manifest
  changed (the pinned Octet hashes `Cargo.toml` into finding identities). New
  findings were fixed in code; the semantic finding multiset only shrank
  (root 1055 → 1052, core 25 → 25).
- Removed stale repository-verifier, source-byte and marker-placement snapshot
  tests instead of re-pinning formatting, URL literals, counts, byte hashes or
  private-module locations. Actual Cargo/Nix checks and native lifecycle
  behavior remain the validation surfaces.
- Corrected shell-preview activation fixtures to request only their actual
  round/duration accounting; production worker/model admission remains closed
  without a qualified worker profile.

- Orchestration retains reservation, conservative charges, host duration, partial
  provider observations, and unknown usage separately before settlement. Actual
  cancellation and successful completion settle atomically without treating a
  late cancellation request as observed termination.
- Candidate capture includes admitted ordinary agent/build files and rejects
  unsupported file types and modes instead of silently omitting source changes.
- Agent, worker, orchestration and TUI Rust APIs use owner-qualified names without
  deprecated aliases. Receipt constructors borrow named identity bindings, stored
  candidate files use named artifact addresses, and OMP event counts use `u64`.
  Existing persisted schema and artifact-key encodings remain unchanged.
- Private agent, worker, accounting, storage and TUI implementation phases are
  decomposed without changing producer pins or adding accepted Octet warning facts.

### Fixed

- `implementation-attempt run` no longer lets a superseded fence start a worker
  (Lattice #6, #7). Previously a run checked and recorded its fence, then wrote its
  execution intent without rechecking. A run that had passed its check could
  therefore start after a higher fence was recorded, while a later invocation
  at the lower fence was told `stale_fence` with `dispatched:false`. Now one
  exclusive per-work `flock` lock inside the state root covers the fence check,
  the fence record and the intent, which is created only after the fence is
  rechecked under that lock. The same lock covers each repair step intent,
  where a superseded fence ends the loop as `fence_superseded`, and recovery's
  closure marker. `stale_fence` and `crossed_attempt` refusals now read
  `dispatched` from the attempt's intent store under that lock.
  A first run now does everything up to its intent under that lock: it reads
  the intent store first (another request's intent is `substituted_request`
  with `dispatched:true` and nothing is admitted), then the lineage and
  repair-port gates, the fence, the agent revision session, the binding and
  the intent. Every refusal decided before this request's intent
  (`lineage_blocked`, `lineage_exhausted`, `repair_ports_unavailable`,
  `stale_fence`, `crossed_attempt`, `revision_not_admitted`,
  `profile_revision_superseded`) settles `dispatched` from the intent store
  under the lock and, when it is `false`, first writes the attempt-fence's
  closure marker, so no request for that attempt-fence can create an intent
  afterwards; such a refusal therefore writes the state root, the lock and
  attempt directories and the marker (and, for `revision_not_admitted`, the
  fence record it follows) instead of leaving the state root untouched. A
  request of other bytes for a closed attempt-fence is refused as the new
  `attempt_closed` (`dispatched:false`), and `inspect` reports a closed
  attempt as `instance: null`. Closure markers now name their work
  (`closed-before-execution:<request identity>:<blake3(work_id)>`; markers
  without it stay readable), and another work's marker, intent or pending
  admission at the same attempt id and fence is `crossed_attempt`, with
  `dispatched:true` exactly when the attempt directory holds an execution
  intent of any request: attempt ids
  must be unique across the work items of one state root. Before it pins, an
  admission with a revision store writes `admission-pending.json` naming its
  work, request and the subject it is about to pin. A run, recovery or
  pre-intent refusal of the same work, including a superseded request's,
  that later finds it without the record's own intent closes exactly that pin
  under the work's lock before anything else, and only then removes the
  record, so a process lost between pin and intent no longer leaves a live
  pin. A request of another work leaves the record untouched and is
  `crossed_attempt`, creating no intent, marker or pin.

- Bounded local processes whose cancellation flag is already set return the
  existing `Cancelled` outcome without spawning. The pinned bounded-exec runner
  checked the flag only after spawn, so a pre-cancelled command could briefly run.
- Live file reads and image loads participate in unresolved-effect conflict
  scheduling; read-only authority is not treated as independence evidence.
- Role-protocol fanout preflights all adapter selections. Ambiguous HTTP responses
  and partial delivery retain unknown outcomes until exact receiver evidence.
- The standalone TUI rejects redirected stdin/stdout before terminal setup.
- Hosted check/release jobs omit dev/test debug symbols and release generated
  local Cargo build trees before isolated Nix checks, preserving the complete
  test rail and Octet JSON evidence rather than exhausting runner disk space.
- Refreshed the explicitly operator-admitted dependency/manifest lint cohort
  without growing complete per-owner warning budgets or weakening the maintained
  identity-only migration guard.
- Native render fault qualification terminates its owned local process sessions,
  including the bounded runner's nested process groups, and verifies SIGKILL
  rather than leaving a child observer holding the journal writer lock.
- Render qualification selects the packaged runtime instead of an oversized debug
  executable; the existing 256 MiB executor identity ceiling remains unchanged.
- Live TUI progress uses a checked whole-run bounded executor port and a bounded,
  backpressured UI mailbox; incomplete observations remain explicit without
  retrying execution or fabricating timing metadata.
- Implementation-attempt recovery verifies retained raw OMP events and their
  normalization before reporting a published result.
- Interrupted candidate workers retain available bounded process-event bytes as
  unknown-outcome evidence rather than discarding them with a post-start error.

## [0.1.0] - 2026-11-12

Initial public release candidate. The runtime, CLI, TUI, durable store, scheduler,
approvals, agent adapters, workflow contract, and local workflow exchange are
present but remain pre-1.0.

### Added

- Public release documentation: security policy, contribution guide, server
  deployment guide, release process, documentation index, and launch material.
- A tagged release workflow that runs the maintained checks, builds the Nix
  package, verifies `lattice --version`, and publishes a binary archive with
  checksums.
- `lattice --version` and public Cargo package metadata.

### Changed

- The optional Tile compose integration now lives in the separate `compose/`
  workspace. The default runtime, public checks, and release binary have no Tile
  dependency and no authenticated source requirement.
- Public build inputs use anonymous HTTPS. The transitive SSH-only sources for
  Artifact and Trellis are patched to their exact public revisions, and the Cairn
  and Octet flake inputs use HTTPS overrides.
- The release package no longer embeds the Cairn lifecycle toolchain; only the
  test rail sets `LATTICE_CAIRN_BIN`.

### Known limitations

- The workflow exchange service is a local Unix-socket service. It has no TLS,
  remote authentication, network listener, or multi-tenant isolation.
- Workflows run with host authority. Lattice is not a sandbox for untrusted
  workflows.
- The compose workspace requires authorized Tile source access and is not part of
  the public build closure.
- Three TUI authoring PTY regressions remain tracked by
  `complete-tui-nickel-authoring-parity` and are ignored by the release gate.
  The server release does not claim TUI authoring-parity completion; see
  [the release audit](.cairn/changes/prepare-public-release/evidence/release-audit.md).
- No hosted service, support SLA, or production-readiness claim is included in
  this release.
