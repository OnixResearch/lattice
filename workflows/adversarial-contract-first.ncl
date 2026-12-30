# Pillar #3: Adversarial-Contract-First 3-Phase Development DAG (Lattice).
#
# Eliminates bug classes before commit #1 by enforcing strict topological barriers across
# three mandatory phases:
#   Phase 1 (`phase1_adversarial_contract`):
#     - `proofcore_witnesses`: verifies sealed ProofCore witnesses & `compile_fail` doctests.
#     - `red_team_harness_red`: executes pre-written adversarial OOM/crash-point harness and
#       records a verified pre-implementation baseline receipt.
#   Phase 2 (`phase2_implement_bounded`) — strictly depends on Phase 1:
#     - `clippy_banlist_check`: `cargo clippy --locked --all-targets --no-deps -- -D warnings`.
#     - `adversarial_harness_green`: full adversarial 32 MiB OOM fuzz + crash-point + unit/doc
#       test suite (0 panics, 0 OOMs).
#   Phase 3 (`phase3_shift_left_certify`) — strictly depends on Phase 2:
#     - `diff_mutation_gate`: diff-scoped `cargo mutants --in-diff` (fail-closed on MISSED).
#     - `vein_dedup_guard`: `vein pre-commit` preventing re-implementation of shared primitives.
#     - `merge_certification`: aggregates Phase 1, 2, and 3 receipts into a deterministic
#       pass/fail certification decision.
#
# Validate:  lattice import --check workflows/adversarial-contract-first.ncl
# Lint:      lattice lint --strict workflows/adversarial-contract-first.ncl
# Plan:      lattice plan --json workflows/adversarial-contract-first.ncl
# Simulate:  lattice sim --all-branches workflows/adversarial-contract-first.ncl
let Port = { id | Number, label | String, type_tag | String } in
let Node = {
  id | Number,
  label | String,
  x | Number,
  y | Number,
  input_ports | Array Port,
  output_ports | Array Port,
} in
let Edge = { source | Number, target | Number } in
let EnvVar = { key | String, value | String } in
let SecretEnvVar = {
  name | String,
  provider | String,
  key | String,
  field | Array String,
} in
let ConditionBranch = { label | String, predicate | String } in
let NodeConfig = {
  node_id | Number,
  kind | String,
  command | String,
  cwd | Array String,
  env | Array EnvVar,
  secret_env | Array SecretEnvVar,
  http_method | String,
  url | String,
  headers | Array EnvVar,
  body | Array String,
  file_operation | String,
  file_path | String,
  file_content | Array String,
  overwrite | Bool,
  allowed_roots | Array String,
  timeout_secs | Number,
  pipe_stdin | Bool,
  condition_branches | Array ConditionBranch | default = [],
  merge_policy | String | default = "",
  merge_required_inputs | Array String | default = [],
} in
let Meta = {
  name | String,
  description | String,
  created | String,
  modified | String,
} in
let Workflow = {
  meta | Meta,
  nodes | Array Node,
  edges | Array Edge,
  configs | Array NodeConfig,
} in

let root_shell_node = fun nid node_label px py => {
  id = nid,
  label = node_label,
  x = px,
  y = py,
  input_ports = [],
  output_ports = [
    { id = nid * 10 + 1, label = "stdout", type_tag = "string" },
    { id = nid * 10 + 2, label = "stderr", type_tag = "string" },
    { id = nid * 10 + 3, label = "exit", type_tag = "exitcode" },
  ],
} in

let shell_node = fun nid node_label px py => {
  id = nid,
  label = node_label,
  x = px,
  y = py,
  input_ports = [
    { id = nid * 10, label = "stdin", type_tag = "string" },
  ],
  output_ports = [
    { id = nid * 10 + 1, label = "stdout", type_tag = "string" },
    { id = nid * 10 + 2, label = "stderr", type_tag = "string" },
    { id = nid * 10 + 3, label = "exit", type_tag = "exitcode" },
  ],
} in

let shell_config_env = fun nid timeout pipe_in env_vars cmd => {
  node_id = nid,
  kind = "shell",
  command = cmd,
  cwd = [],
  env = env_vars,
  secret_env = [],
  http_method = "",
  url = "",
  headers = [],
  body = [],
  file_operation = "",
  file_path = "",
  file_content = [],
  overwrite = false,
  allowed_roots = [],
  timeout_secs = timeout,
  pipe_stdin = pipe_in,
  condition_branches = [],
  merge_policy = "",
  merge_required_inputs = [],
} in

let merge_config = fun nid policy required => {
  node_id = nid,
  kind = "merge",
  command = "",
  cwd = [],
  env = [],
  secret_env = [],
  http_method = "",
  url = "",
  headers = [],
  body = [],
  file_operation = "",
  file_path = "",
  file_content = [],
  overwrite = false,
  allowed_roots = [],
  timeout_secs = 0,
  pipe_stdin = false,
  condition_branches = [],
  merge_policy = policy,
  merge_required_inputs = required,
} in

# Phase 1: Adversarial contract & ProofCore witnesses
let proofcore_witnesses = 1 in
let red_team_harness_red = 2 in
let phase1_adversarial_contract = 10 in

# Phase 2: Bounded implementation verification
let clippy_banlist_check = 21 in
let adversarial_harness_green = 22 in
let phase2_implement_bounded = 20 in

# Phase 3: Shift-left certification
let diff_mutation_gate = 31 in
let vein_dedup_guard = 32 in
let phase3_shift_left_certify = 30 in
let merge_certification = 40 in

(
  {
    meta = {
      name = "adversarial-contract-first",
      description = "Pillar #3 Adversarial-Contract-First 3-phase development DAG: Phase 1 verifies sealed ProofCore compile_fail witnesses and pre-implementation adversarial baseline; Phase 2 enforces clippy banlist and green OOM/crash-point adversarial suite; Phase 3 gates on diff-scoped cargo-mutants, vein deduplication, and deterministic certification aggregation.",
      created = "2026-12-30T00:00:00Z",
      modified = "2026-12-30T00:00:00Z",
    },
    nodes = [
      root_shell_node proofcore_witnesses "proofcore_witnesses" 0 80,
      root_shell_node red_team_harness_red "red_team_harness_red" 0 240,
      {
        id = phase1_adversarial_contract,
        label = "phase1_adversarial_contract",
        x = 260,
        y = 160,
        input_ports = [
          { id = 100, label = "proofcore_witnesses", type_tag = "string" },
          { id = 101, label = "red_team_harness_red", type_tag = "string" },
        ],
        output_ports = [
          { id = 109, label = "merged", type_tag = "string" },
        ],
      },
      shell_node clippy_banlist_check "clippy_banlist_check" 520 80,
      shell_node adversarial_harness_green "adversarial_harness_green" 520 240,
      {
        id = phase2_implement_bounded,
        label = "phase2_implement_bounded",
        x = 780,
        y = 160,
        input_ports = [
          { id = 200, label = "clippy_banlist_check", type_tag = "string" },
          { id = 201, label = "adversarial_harness_green", type_tag = "string" },
        ],
        output_ports = [
          { id = 209, label = "merged", type_tag = "string" },
        ],
      },
      shell_node diff_mutation_gate "diff_mutation_gate" 1040 80,
      shell_node vein_dedup_guard "vein_dedup_guard" 1040 240,
      {
        id = phase3_shift_left_certify,
        label = "phase3_shift_left_certify",
        x = 1300,
        y = 160,
        input_ports = [
          { id = 300, label = "phase1_receipt", type_tag = "string" },
          { id = 301, label = "phase2_receipt", type_tag = "string" },
          { id = 302, label = "diff_mutation_gate", type_tag = "string" },
          { id = 303, label = "vein_dedup_guard", type_tag = "string" },
        ],
        output_ports = [
          { id = 309, label = "merged", type_tag = "string" },
        ],
      },
      shell_node merge_certification "merge_certification" 1560 160,
    ],
    edges = [
      # Phase 1 roots -> Phase 1 barrier
      { source = proofcore_witnesses * 10 + 1, target = 100 },
      { source = red_team_harness_red * 10 + 1, target = 101 },

      # Phase 1 barrier -> Phase 2 bounded implementation checks
      { source = 109, target = clippy_banlist_check * 10 },
      { source = 109, target = adversarial_harness_green * 10 },

      # Phase 2 checks -> Phase 2 barrier
      { source = clippy_banlist_check * 10 + 1, target = 200 },
      { source = adversarial_harness_green * 10 + 1, target = 201 },

      # Phase 2 barrier -> Phase 3 shift-left gates
      { source = 209, target = diff_mutation_gate * 10 },
      { source = 209, target = vein_dedup_guard * 10 },

      # Phase 1, Phase 2, and Phase 3 receipts -> Phase 3 certification merge
      { source = 109, target = 300 },
      { source = 209, target = 301 },
      { source = diff_mutation_gate * 10 + 1, target = 302 },
      { source = vein_dedup_guard * 10 + 1, target = 303 },

      # Phase 3 certification merge -> final certification decision
      { source = 309, target = merge_certification * 10 },
    ],
    configs = [
      shell_config_env
        proofcore_witnesses
        180
        false
        [
          { key = "CARGO_INCREMENTAL", value = "0" },
        ]
        m%%"
          set -eu
          if ! command -v clang >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
            export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
          fi
          compile_fail_count="$(grep -R -n 'compile_fail' src crates 2>/dev/null | wc -l | tr -d ' ')"
          if [ "$compile_fail_count" -eq 0 ]; then
            echo "proofcore_witnesses: FAIL no compile_fail ProofCore doctests found in src/ or crates/" >&2
            exit 1
          fi
          cargo test --locked --doc -j 4
          head_rev="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
          printf '{"phase":"phase1","gate":"proofcore_witnesses","status":"pass","compile_fail_markers":%s,"head":"%s"}\n' \
            "$compile_fail_count" "$head_rev"
        "%%,
      shell_config_env
        red_team_harness_red
        240
        false
        [
          { key = "CARGO_INCREMENTAL", value = "0" },
          { key = "LATTICE_ADVERSARIAL_MEMORY_CAP_MIB", value = "32" },
        ]
        m%%"
          set -eu
          if ! command -v clang >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
            export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
          fi
          expect_red="${LATTICE_EXPECT_RED_BASELINE:-0}"
          target_test="${LATTICE_ADVERSARIAL_TEST:-test_ca_plane_oom_fuzz}"
          set +e
          cargo test --locked -j 4 --test "$target_test" -- --nocapture >&2
          harness_rc=$?
          set -e
          head_rev="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
          if [ "$expect_red" = "1" ]; then
            if [ "$harness_rc" -eq 0 ]; then
              echo "red_team_harness_red: FAIL expected pre-implementation red baseline but harness passed" >&2
              exit 1
            fi
            printf '{"phase":"phase1","gate":"red_team_harness_red","status":"recorded_red_baseline","exit_code":%s,"target":"%s","memory_cap_mib":32,"head":"%s"}\n' \
              "$harness_rc" "$target_test" "$head_rev"
            exit 0
          fi
          if [ "$harness_rc" -ne 0 ]; then
            echo "red_team_harness_red: FAIL adversarial baseline harness exited with $harness_rc" >&2
            exit "$harness_rc"
          fi
          printf '{"phase":"phase1","gate":"red_team_harness_red","status":"recorded_verified_baseline","exit_code":0,"target":"%s","memory_cap_mib":32,"head":"%s"}\n' \
            "$target_test" "$head_rev"
        "%%,
      merge_config
        phase1_adversarial_contract
        "all"
        [
          "proofcore_witnesses",
          "red_team_harness_red",
        ],
      shell_config_env
        clippy_banlist_check
        300
        false
        [
          { key = "CARGO_INCREMENTAL", value = "0" },
        ]
        m%%"
          set -eu
          if ! command -v clang >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
            export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
          fi
          cargo clippy --locked --all-targets --no-deps -j 4 -- -D warnings
          printf '{"phase":"phase2","gate":"clippy_banlist_check","status":"pass","warnings":0}\n'
        "%%,
      shell_config_env
        adversarial_harness_green
        360
        false
        [
          { key = "CARGO_INCREMENTAL", value = "0" },
          { key = "LATTICE_ADVERSARIAL_MEMORY_CAP_MIB", value = "32" },
        ]
        m%%"
          set -eu
          if ! command -v clang >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
            export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
          fi
          target_test="${LATTICE_ADVERSARIAL_TEST:-test_ca_plane_oom_fuzz}"
          cargo test --locked -j 4 --test "$target_test"
          cargo test --locked -j 4 --lib --doc
          printf '{"phase":"phase2","gate":"adversarial_harness_green","status":"pass","panics":0,"ooms":0,"target":"%s"}\n' \
            "$target_test"
        "%%,
      merge_config
        phase2_implement_bounded
        "all"
        [
          "clippy_banlist_check",
          "adversarial_harness_green",
        ],
      shell_config_env
        diff_mutation_gate
        600
        false
        [
          { key = "CARGO_INCREMENTAL", value = "0" },
          { key = "MUTANTS_JOBS", value = "4" },
          { key = "MUTANTS_TIMEOUT_SECS", value = "60" },
        ]
        m%%"
          set -eu
          tmp_dir="$(mktemp -d)"
          trap 'rm -rf "$tmp_dir"' EXIT
          changed_list="$tmp_dir/changed_rs.txt"
          diff_file="$tmp_dir/prod_rs.diff"
          if ! git diff --cached --quiet; then
            diff_mode="cached"
            git diff --cached --name-only --diff-filter=ACMT -- '*.rs' > "$tmp_dir/all_rs.txt"
          else
            diff_mode="head"
            git diff --name-only --diff-filter=ACMT HEAD~1..HEAD -- '*.rs' > "$tmp_dir/all_rs.txt"
          fi
          : > "$changed_list"
          while IFS= read -r rel; do
            [ -n "$rel" ] || continue
            case "$rel" in
              tests/*|*/tests/*|benches/*|*/benches/*|examples/*|*/examples/*|fuzz/*|*/fuzz/*|*_test.rs)
                continue
                ;;
              *.rs)
                printf '%s\n' "$rel" >> "$changed_list"
                ;;
            esac
          done < "$tmp_dir/all_rs.txt"
          file_count="$(wc -l < "$changed_list" | tr -d ' ')"
          if [ "$file_count" -eq 0 ]; then
            printf '{"phase":"phase3","gate":"diff_mutation_gate","status":"pass","mode":"%s","files_checked":0,"missed_mutants":0}\n' "$diff_mode"
            exit 0
          fi
          if ! command -v cargo-mutants >/dev/null 2>&1; then
            echo "diff_mutation_gate: FAIL cargo-mutants not found in PATH (fail-closed)" >&2
            exit 1
          fi
          if [ "$diff_mode" = "cached" ]; then
            git diff --cached -- $(tr '\n' ' ' < "$changed_list") > "$diff_file"
          else
            git diff HEAD~1..HEAD -- $(tr '\n' ' ' < "$changed_list") > "$diff_file"
          fi
          out_dir="$tmp_dir/mutants.out"
          set +e
          cargo mutants --in-diff "$diff_file" --jobs "$MUTANTS_JOBS" --timeout "$MUTANTS_TIMEOUT_SECS" --output "$out_dir" --no-shuffle >&2
          mutants_rc=$?
          set -e
          missed_file="$out_dir/mutants.out/missed.txt"
          if [ ! -f "$missed_file" ] && [ -f "$out_dir/missed.txt" ]; then
            missed_file="$out_dir/missed.txt"
          fi
          missed_count=0
          if [ -f "$missed_file" ]; then
            missed_count="$(grep -cve '^[[:space:]]*$' "$missed_file" || true)"
          fi
          if [ "$missed_count" -gt 0 ]; then
            echo "diff_mutation_gate: FAIL $missed_count MISSED mutant(s) detected:" >&2
            cat "$missed_file" >&2
            exit 1
          fi
          if [ "$mutants_rc" -ne 0 ]; then
            echo "diff_mutation_gate: FAIL cargo mutants exited with $mutants_rc" >&2
            exit "$mutants_rc"
          fi
          printf '{"phase":"phase3","gate":"diff_mutation_gate","status":"pass","mode":"%s","files_checked":%s,"missed_mutants":0}\n' \
            "$diff_mode" "$file_count"
        "%%,
      shell_config_env
        vein_dedup_guard
        120
        false
        []
        m%%"
          set -eu
          if ! command -v vein >/dev/null 2>&1; then
            echo "vein_dedup_guard: FAIL vein binary not found in PATH (fail-closed)" >&2
            exit 1
          fi
          vein pre-commit >&2
          printf '{"phase":"phase3","gate":"vein_dedup_guard","status":"pass","duplication_findings":0}\n'
        "%%,
      merge_config
        phase3_shift_left_certify
        "all"
        [
          "phase1_receipt",
          "phase2_receipt",
          "diff_mutation_gate",
          "vein_dedup_guard",
        ],
      shell_config_env
        merge_certification
        60
        true
        []
        m%%"
          set -eu
          receipts="$(cat)"
          if [ -z "$receipts" ]; then
            echo "merge_certification: FAIL empty merged receipt payload from Phase 1/2/3" >&2
            exit 1
          fi
          for required_gate in proofcore_witnesses red_team_harness_red clippy_banlist_check adversarial_harness_green diff_mutation_gate vein_dedup_guard; do
            case "$receipts" in
              *"$required_gate"*) ;;
              *)
                echo "merge_certification: FAIL missing required gate receipt '$required_gate'" >&2
                exit 1
                ;;
            esac
          done
          head_rev="$(git rev-parse --short HEAD 2>/dev/null || echo unknown)"
          printf '{"workflow":"adversarial-contract-first","decision":"CERTIFIED_PASS","phases_verified":["phase1_adversarial_contract","phase2_implement_bounded","phase3_shift_left_certify"],"head":"%s"}\n' \
            "$head_rev"
        "%%,
    ],
  } | Workflow
)
