# Pillar #1: Diff-Scoped Mutation Testing Gate (Lattice).
#
# Standalone reusable shift-left workflow that extracts production Rust files changed in
# `git diff --cached` (or `HEAD~1..HEAD`), executes bounded `cargo mutants --in-diff`
# (`-j 4`, `--timeout 60`), and fails closed on any `MISSED` mutant with exact `file:line`
# diagnostics.
#
# Validate:  lattice import --check workflows/diff-mutation-gate.ncl
# Lint:      lattice lint --strict workflows/diff-mutation-gate.ncl
# Plan:      lattice plan --json workflows/diff-mutation-gate.ncl
# Simulate:  lattice sim --all-branches workflows/diff-mutation-gate.ncl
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

let extract_changed_rust = 1 in
let route_has_rust_diff = 2 in
let run_cargo_mutants = 3 in
let record_no_rust_diff = 4 in
let enforce_zero_missed_mutants = 5 in
let mutation_gate_decision = 10 in

(
  {
    meta = {
      name = "diff-mutation-gate",
      description = "Pillar #1 Diff-Scoped Mutation Testing Gate: extracts changed production *.rs files from git diff --cached or HEAD~1..HEAD (skipping tests), runs bounded cargo mutants --in-diff (-j 4, --timeout 60), and fails closed on any MISSED mutant with file:line details.",
      created = "2026-12-30T00:00:00Z",
      modified = "2026-12-30T00:00:00Z",
    },
    nodes = [
      root_shell_node extract_changed_rust "extract_changed_rust_files" 0 160,
      {
        id = route_has_rust_diff,
        label = "route_has_rust_diff",
        x = 260,
        y = 160,
        input_ports = [
          { id = 20, label = "value", type_tag = "string" },
        ],
        output_ports = [
          { id = 21, label = "run_mutants", type_tag = "string" },
          { id = 22, label = "skip_clean", type_tag = "string" },
        ],
      },
      shell_node run_cargo_mutants "run_cargo_mutants" 520 80,
      shell_node record_no_rust_diff "record_no_rust_diff" 520 240,
      shell_node enforce_zero_missed_mutants "enforce_zero_missed_mutants" 780 80,
      {
        id = mutation_gate_decision,
        label = "mutation_gate_decision",
        x = 1040,
        y = 160,
        input_ports = [
          { id = 100, label = "mutants_checked", type_tag = "string" },
          { id = 101, label = "no_rust_diff", type_tag = "string" },
        ],
        output_ports = [
          { id = 109, label = "merged", type_tag = "string" },
        ],
      },
    ],
    edges = [
      { source = extract_changed_rust * 10 + 1, target = 20 },
      { source = 21, target = run_cargo_mutants * 10 },
      { source = 22, target = record_no_rust_diff * 10 },
      { source = run_cargo_mutants * 10 + 1, target = enforce_zero_missed_mutants * 10 },
      { source = enforce_zero_missed_mutants * 10 + 1, target = 100 },
      { source = record_no_rust_diff * 10 + 1, target = 101 },
    ],
    configs = [
      shell_config_env
        extract_changed_rust
        30
        false
        []
        m%%"
          set -eu
          tmp_dir="$(mktemp -d)"
          trap 'rm -rf "$tmp_dir"' EXIT
          if ! git diff --cached --quiet; then
            diff_mode="cached"
            git diff --cached --name-only --diff-filter=ACMT -- '*.rs' > "$tmp_dir/raw.txt"
          else
            diff_mode="head"
            git diff --name-only --diff-filter=ACMT HEAD~1..HEAD -- '*.rs' > "$tmp_dir/raw.txt"
          fi
          : > "$tmp_dir/prod.txt"
          while IFS= read -r rel; do
            [ -n "$rel" ] || continue
            case "$rel" in
              tests/*|*/tests/*|benches/*|*/benches/*|examples/*|*/examples/*|fuzz/*|*/fuzz/*|*_test.rs)
                continue
                ;;
              *.rs)
                printf '%s\n' "$rel" >> "$tmp_dir/prod.txt"
                ;;
            esac
          done < "$tmp_dir/raw.txt"
          file_count="$(wc -l < "$tmp_dir/prod.txt" | tr -d ' ')"
          if [ "$file_count" -gt 0 ]; then
            has_rust_diff="true"
          else
            has_rust_diff="false"
          fi
          files_csv="$(paste -sd ',' "$tmp_dir/prod.txt")"
          printf '{"has_rust_diff":%s,"diff_mode":"%s","file_count":%s,"files_csv":"%s"}\n' \
            "$has_rust_diff" "$diff_mode" "$file_count" "$files_csv"
        "%%,
      {
        node_id = route_has_rust_diff,
        kind = "condition",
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
        condition_branches = [
          { label = "run_mutants", predicate = "json_eq:/has_rust_diff=true" },
          { label = "skip_clean", predicate = "json_eq:/has_rust_diff=false" },
        ],
        merge_policy = "",
        merge_required_inputs = [],
      },
      shell_config_env
        run_cargo_mutants
        600
        false
        [
          { key = "CARGO_INCREMENTAL", value = "0" },
          { key = "MUTANTS_JOBS", value = "4" },
          { key = "MUTANTS_TIMEOUT_SECS", value = "60" },
        ]
        m%%"
          set -eu
          if ! command -v cargo-mutants >/dev/null 2>&1; then
            echo "run_cargo_mutants: FAIL cargo-mutants not found in PATH (fail-closed)" >&2
            exit 1
          fi
          if ! command -v clang >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
            export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
          fi
          tmp_dir="$(mktemp -d)"
          trap 'rm -rf "$tmp_dir"' EXIT
          if ! git diff --cached --quiet; then
            diff_mode="cached"
            git diff --cached --name-only --diff-filter=ACMT -- '*.rs' > "$tmp_dir/raw.txt"
          else
            diff_mode="head"
            git diff --name-only --diff-filter=ACMT HEAD~1..HEAD -- '*.rs' > "$tmp_dir/raw.txt"
          fi
          : > "$tmp_dir/prod.txt"
          while IFS= read -r rel; do
            [ -n "$rel" ] || continue
            case "$rel" in
              tests/*|*/tests/*|benches/*|*/benches/*|examples/*|*/examples/*|fuzz/*|*/fuzz/*|*_test.rs)
                continue
                ;;
              *.rs)
                printf '%s\n' "$rel" >> "$tmp_dir/prod.txt"
                ;;
            esac
          done < "$tmp_dir/raw.txt"
          diff_file="$tmp_dir/production.diff"
          if [ "$diff_mode" = "cached" ]; then
            git diff --cached -- $(tr '\n' ' ' < "$tmp_dir/prod.txt") > "$diff_file"
          else
            git diff HEAD~1..HEAD -- $(tr '\n' ' ' < "$tmp_dir/prod.txt") > "$diff_file"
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
          caught_file="$out_dir/mutants.out/caught.txt"
          if [ ! -f "$caught_file" ] && [ -f "$out_dir/caught.txt" ]; then
            caught_file="$out_dir/caught.txt"
          fi
          missed_count=0
          caught_count=0
          if [ -f "$missed_file" ]; then
            missed_count="$(grep -cve '^[[:space:]]*$' "$missed_file" || true)"
          fi
          if [ -f "$caught_file" ]; then
            caught_count="$(grep -cve '^[[:space:]]*$' "$caught_file" || true)"
          fi
          printf 'MUTANTS_RC=%s\n' "$mutants_rc"
          printf 'DIFF_MODE=%s\n' "$diff_mode"
          printf 'CAUGHT_COUNT=%s\n' "$caught_count"
          printf 'MISSED_COUNT=%s\n' "$missed_count"
          if [ -f "$missed_file" ] && [ "$missed_count" -gt 0 ]; then
            while IFS= read -r line; do
              [ -n "$line" ] || continue
              printf 'MISSED:%s\n' "$line"
            done < "$missed_file"
          fi
        "%%,
      shell_config_env
        record_no_rust_diff
        15
        false
        []
        m%%"
          set -eu
          printf '{"workflow":"diff-mutation-gate","status":"pass","reason":"no_production_rust_diff","missed_mutants":0}\n'
        "%%,
      shell_config_env
        enforce_zero_missed_mutants
        60
        true
        []
        m%%"
          set -eu
          report="$(cat)"
          mutants_rc="$(printf '%s\n' "$report" | awk -F= '/^MUTANTS_RC=/{print $2; exit}')"
          caught_count="$(printf '%s\n' "$report" | awk -F= '/^CAUGHT_COUNT=/{print $2; exit}')"
          missed_count="$(printf '%s\n' "$report" | awk -F= '/^MISSED_COUNT=/{print $2; exit}')"
          if [ -z "$mutants_rc" ] || [ -z "$missed_count" ]; then
            echo "enforce_zero_missed_mutants: FAIL malformed mutation report" >&2
            exit 1
          fi
          if [ "$missed_count" -gt 0 ]; then
            echo "enforce_zero_missed_mutants: FAIL $missed_count MISSED mutant(s) in changed production Rust files:" >&2
            printf '%s\n' "$report" | grep '^MISSED:' >&2 || true
            exit 1
          fi
          if [ "$mutants_rc" -ne 0 ]; then
            echo "enforce_zero_missed_mutants: FAIL cargo mutants exited non-zero ($mutants_rc)" >&2
            exit "$mutants_rc"
          fi
          printf '{"workflow":"diff-mutation-gate","status":"pass","caught_mutants":%s,"missed_mutants":0}\n' \
            "${caught_count:-0}"
        "%%,
      {
        node_id = mutation_gate_decision,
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
        merge_policy = "first",
        merge_required_inputs = [
          "mutants_checked",
          "no_rust_diff",
        ],
      },
    ],
  } | Workflow
)
