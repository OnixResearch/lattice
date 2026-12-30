# Pillar #4: Coverage-Guided Continuous Fuzzing Daemon (Lattice).
#
# Reusable continuous fuzzing workflow for idle cores, nightly runs, or pre-push checks:
#   - Discovers fuzz targets (or deterministic in-tree corpus/OOM replay harness),
#   - Runs bounded `cargo fuzz` / deterministic corpus replay with hard `-rss_limit_mb=64`
#     and bounded `-max_total_time`,
#   - Checks for newly produced crash artifacts, runs `cargo fuzz tmin` minimization,
#     computes cryptographic artifact digests, and fails closed on new crashes.
#
# Validate:  lattice import --check workflows/continuous-fuzz-daemon.ncl
# Lint:      lattice lint --strict workflows/continuous-fuzz-daemon.ncl
# Plan:      lattice plan --json workflows/continuous-fuzz-daemon.ncl
# Simulate:  lattice sim --all-branches workflows/continuous-fuzz-daemon.ncl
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

let discover_fuzz_targets = 1 in
let run_bounded_fuzz_campaign = 2 in
let route_crash_artifacts = 3 in
let minimize_and_digest_crashes = 4 in
let report_clean_corpus = 5 in
let fuzz_campaign_summary = 10 in

(
  {
    meta = {
      name = "continuous-fuzz-daemon",
      description = "Pillar #4 Coverage-Guided Continuous Fuzzing workflow: executes cargo fuzz or deterministic corpus replay with hard -rss_limit_mb=64 and bounded -max_total_time, detects new crash artifacts, runs cargo fuzz tmin minimization, and reports cryptographic artifact digests.",
      created = "2026-12-30T00:00:00Z",
      modified = "2026-12-30T00:00:00Z",
    },
    nodes = [
      root_shell_node discover_fuzz_targets "discover_fuzz_targets" 0 160,
      shell_node run_bounded_fuzz_campaign "run_bounded_fuzz_campaign" 260 160,
      {
        id = route_crash_artifacts,
        label = "route_crash_artifacts",
        x = 520,
        y = 160,
        input_ports = [
          { id = 30, label = "value", type_tag = "string" },
        ],
        output_ports = [
          { id = 31, label = "minimize_crashes", type_tag = "string" },
          { id = 32, label = "clean_campaign", type_tag = "string" },
        ],
      },
      shell_node minimize_and_digest_crashes "minimize_and_digest_crashes" 780 80,
      shell_node report_clean_corpus "report_clean_corpus" 780 240,
      {
        id = fuzz_campaign_summary,
        label = "fuzz_campaign_summary",
        x = 1040,
        y = 160,
        input_ports = [
          { id = 100, label = "minimized_crashes", type_tag = "string" },
          { id = 101, label = "clean_corpus", type_tag = "string" },
        ],
        output_ports = [
          { id = 109, label = "merged", type_tag = "string" },
        ],
      },
    ],
    edges = [
      { source = discover_fuzz_targets * 10 + 1, target = run_bounded_fuzz_campaign * 10 },
      { source = run_bounded_fuzz_campaign * 10 + 1, target = 30 },
      { source = 31, target = minimize_and_digest_crashes * 10 },
      { source = 32, target = report_clean_corpus * 10 },
      { source = minimize_and_digest_crashes * 10 + 1, target = 100 },
      { source = report_clean_corpus * 10 + 1, target = 101 },
    ],
    configs = [
      shell_config_env
        discover_fuzz_targets
        30
        false
        [
          { key = "FUZZ_RSS_LIMIT_MB", value = "64" },
          { key = "FUZZ_MAX_TOTAL_TIME_SECS", value = "300" },
        ]
        m%%"
          set -eu
          target_list=""
          target_count=0
          if [ -d fuzz/fuzz_targets ] && command -v cargo-fuzz >/dev/null 2>&1; then
            mode="cargo_fuzz"
            for src in fuzz/fuzz_targets/*.rs; do
              [ -f "$src" ] || continue
              name="$(basename "$src" .rs)"
              if [ -n "$target_list" ]; then
                target_list="$target_list,$name"
              else
                target_list="$name"
              fi
              target_count=$((target_count + 1))
            done
          else
            mode="deterministic_replay"
            target_list="${FUZZ_REPLAY_TEST:-test_ca_plane_oom_fuzz}"
            target_count=1
          fi
          printf '{"mode":"%s","rss_limit_mb":%s,"max_total_time_secs":%s,"target_count":%s,"targets_csv":"%s"}\n' \
            "$mode" "$FUZZ_RSS_LIMIT_MB" "$FUZZ_MAX_TOTAL_TIME_SECS" "$target_count" "$target_list"
        "%%,
      shell_config_env
        run_bounded_fuzz_campaign
        600
        false
        [
          { key = "CARGO_INCREMENTAL", value = "0" },
          { key = "FUZZ_RSS_LIMIT_MB", value = "64" },
          { key = "FUZZ_MAX_TOTAL_TIME_SECS", value = "300" },
          { key = "FUZZ_JOBS", value = "2" },
        ]
        m%%"
          set -eu
          if ! command -v clang >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
            export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
          fi
          tmp_dir="$(mktemp -d)"
          trap 'rm -rf "$tmp_dir"' EXIT
          before_list="$tmp_dir/before_artifacts.txt"
          after_list="$tmp_dir/after_artifacts.txt"
          new_list="$tmp_dir/new_artifacts.txt"
          if [ -d fuzz/artifacts ]; then
            find fuzz/artifacts -type f | sort > "$before_list"
          else
            : > "$before_list"
          fi
          campaign_failed=0
          if [ -d fuzz/fuzz_targets ] && command -v cargo-fuzz >/dev/null 2>&1 && [ "${FUZZ_MODE:-auto}" != "replay" ]; then
            mode="cargo_fuzz"
            for src in fuzz/fuzz_targets/*.rs; do
              [ -f "$src" ] || continue
              target="$(basename "$src" .rs)"
              set +e
              cargo fuzz run "$target" -- \
                "-rss_limit_mb=$FUZZ_RSS_LIMIT_MB" \
                "-max_total_time=$FUZZ_MAX_TOTAL_TIME_SECS" \
                "-jobs=$FUZZ_JOBS" >&2
              rc=$?
              set -e
              if [ "$rc" -ne 0 ]; then
                campaign_failed=1
              fi
            done
          else
            mode="deterministic_replay"
            replay_test="${FUZZ_REPLAY_TEST:-test_ca_plane_oom_fuzz}"
            set +e
            cargo test --locked -j 4 --test "$replay_test" >&2
            rc=$?
            set -e
            if [ "$rc" -ne 0 ]; then
              campaign_failed=1
            fi
          fi
          if [ -d fuzz/artifacts ]; then
            find fuzz/artifacts -type f | sort > "$after_list"
          else
            : > "$after_list"
          fi
          comm -13 "$before_list" "$after_list" > "$new_list"
          crash_count="$(wc -l < "$new_list" | tr -d ' ')"
          if [ "$crash_count" -gt 0 ] || [ "$campaign_failed" -ne 0 ]; then
            has_new_crashes="true"
          else
            has_new_crashes="false"
          fi
          artifacts_csv="$(paste -sd ',' "$new_list")"
          printf '{"has_new_crashes":%s,"mode":"%s","rss_limit_mb":%s,"max_total_time_secs":%s,"crash_count":%s,"campaign_failed":%s,"artifacts_csv":"%s"}\n' \
            "$has_new_crashes" "$mode" "$FUZZ_RSS_LIMIT_MB" "$FUZZ_MAX_TOTAL_TIME_SECS" "$crash_count" "$campaign_failed" "$artifacts_csv"
        "%%,
      {
        node_id = route_crash_artifacts,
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
          { label = "minimize_crashes", predicate = "json_eq:/has_new_crashes=true" },
          { label = "clean_campaign", predicate = "json_eq:/has_new_crashes=false" },
        ],
        merge_policy = "",
        merge_required_inputs = [],
      },
      shell_config_env
        minimize_and_digest_crashes
        300
        false
        [
          { key = "FUZZ_RSS_LIMIT_MB", value = "64" },
          { key = "FUZZ_TMIN_TIMEOUT_SECS", value = "60" },
        ]
        m%%"
          set -eu
          hash_file() {
            if command -v b3sum >/dev/null 2>&1; then
              b3sum "$1" | awk '{print "blake3:" $1}'
            elif command -v sha256sum >/dev/null 2>&1; then
              sha256sum "$1" | awk '{print "sha256:" $1}'
            else
              echo "digest-tool-unavailable"
            fi
          }
          found=0
          if [ -d fuzz/artifacts ]; then
            for artifact in $(find fuzz/artifacts -type f | sort); do
              found=$((found + 1))
              target="$(basename "$(dirname "$artifact")")"
              raw_digest="$(hash_file "$artifact")"
              if command -v cargo-fuzz >/dev/null 2>&1 && [ -f "fuzz/fuzz_targets/$target.rs" ]; then
                cargo fuzz tmin "$target" "$artifact" -- \
                  "-rss_limit_mb=$FUZZ_RSS_LIMIT_MB" \
                  "-max_total_time=$FUZZ_TMIN_TIMEOUT_SECS" >&2 || true
              fi
              min_digest="$(hash_file "$artifact")"
              echo "minimize_and_digest_crashes: target=$target artifact=$artifact raw=$raw_digest minimized=$min_digest" >&2
            done
          fi
          echo "minimize_and_digest_crashes: FAIL fuzz campaign produced crash artifacts (count=$found)" >&2
          exit 1
        "%%,
      shell_config_env
        report_clean_corpus
        30
        false
        [
          { key = "FUZZ_RSS_LIMIT_MB", value = "64" },
        ]
        m%%"
          set -eu
          corpus_files=0
          if [ -d fuzz/corpus ]; then
            corpus_files="$(find fuzz/corpus -type f | wc -l | tr -d ' ')"
          fi
          printf '{"workflow":"continuous-fuzz-daemon","status":"pass","new_crashes":0,"corpus_files":%s,"rss_limit_mb":%s}\n' \
            "$corpus_files" "$FUZZ_RSS_LIMIT_MB"
        "%%,
      {
        node_id = fuzz_campaign_summary,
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
          "minimized_crashes",
          "clean_corpus",
        ],
      },
    ],
  } | Workflow
)
