# lattice V3 diff-routed concurrent pre-commit verification DAG (Lattice).
#
# Auto-discovered and executed by `lattice pre-commit` (Step 1 validates/lints/simulates
# staged workflows in-process; Step 2 executes this DAG with per-subtree content-addressed
# caching via `LATTICE_CACHE_SCOPE` under `.git/lattice-precommit-store` and emits a
# tree-attested receipt for commit->push handoff).
#
# Validate:  lattice import --check workflows/pre-commit.ncl
# Lint:      lattice lint --strict workflows/pre-commit.ncl
# Simulate:  lattice sim --all-branches workflows/pre-commit.ncl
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

let route_node = fun nid node_label px py branch_label => {
  id = nid,
  label = node_label,
  x = px,
  y = py,
  input_ports = [
    { id = nid * 10, label = "value", type_tag = "string" },
  ],
  output_ports = [
    { id = nid * 10 + 1, label = branch_label, type_tag = "string" },
  ],
} in

let shell_config_env = fun nid timeout env_vars cmd => {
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
  pipe_stdin = false,
  condition_branches = [],
  merge_policy = "",
  merge_required_inputs = [],
} in

let shell_config = fun nid timeout cmd =>
  shell_config_env nid timeout [] cmd
in

let shell_config_scoped = fun nid timeout cache_scope cmd =>
  shell_config_env
    nid
    timeout
    [
      { key = "LATTICE_CACHE_SCOPE", value = cache_scope },
    ]
    cmd
in

let shell_config_scoped_sandbox = fun nid timeout cache_scope cmd =>
  shell_config_env
    nid
    timeout
    [
      { key = "LATTICE_CACHE_SCOPE", value = cache_scope },
      { key = "LATTICE_STAGED_WORKTREE", value = "1" },
    ]
    cmd
in

let route_config = fun nid branch_label pred => {
  node_id = nid,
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
    { label = branch_label, predicate = pred },
  ],
  merge_policy = "",
  merge_required_inputs = [],
} in

# Single-source scope lists driving BOTH `classify --rule` and `LATTICE_CACHE_SCOPE`.
let join_csv = fun xs => std.string.join "," xs in
let core_paths = [
  "crates/lattice-core",
  "Cargo.toml",
  "Cargo.lock",
] in
let pre_commit_paths = [
  "src/pre_commit.rs",
  "src/pre_commit_shadow.rs",
  "src/pre_commit_daemon.rs",
  "src/pre_commit_cas.rs",
  "src/pre_commit_fleet.rs",
  "src/pre_commit_remediation.rs",
  "src/pre_commit_semantic.rs",
  "src/main.rs",
  "src/lib.rs",
  "src/error.rs",
  "src/config",
  "src/engine",
  "src/shift_left",
  "src/workflow_validation.rs",
  "src/workflow_format.rs",
  "src/workflow_format",
  "src/headless.rs",
  "src/headless",
  "src/orchestration",
  "src/store",
  "src/nickel",
  "crates/lattice-core",
  "tests/test_pre_commit_hook.rs",
  "tests/test_pre_commit_v4_guards.rs",
  "Cargo.toml",
  "Cargo.lock",
] in
let resume_paths = [
  "src/main.rs",
  "src/lib.rs",
  "src/error.rs",
  "src/config",
  "src/headless.rs",
  "src/headless",
  "src/engine",
  "src/shift_left",
  "src/workflow_validation.rs",
  "src/workflow_format.rs",
  "src/workflow_format",
  "src/store",
  "crates/lattice-core",
  "tests/test_headless_resume.rs",
  "Cargo.toml",
  "Cargo.lock",
] in
let core_scope = join_csv core_paths in
let pre_commit_scope = join_csv pre_commit_paths in
let resume_scope = join_csv resume_paths in
let octet_guard_scope = "crates/lattice-core/src" in

let classify = 1 in
let hygiene = 2 in
let route_core = 3 in
let route_pre_commit = 4 in
let route_resume = 5 in
let route_octet_guard = 6 in
let route_mneme = 7 in
let check_core = 10 in
let check_pre_commit = 11 in
let check_resume = 12 in
let check_octet_guard = 13 in
let check_mneme = 14 in
let merge_settled = 20 in

(
  {
    meta = {
      name = "lattice-pre-commit",
      description = "V4 diff-routed concurrent pre-commit DAG for Lattice: zero-fork in-process classify, hygiene + vault-policy + claim-fence shield, staged-index shadow worktree (LATTICE_STAGED_WORKTREE=1) targeted test gates, plus diff-routed octet-guard and mneme-check nodes.",
      created = "2026-12-28T00:00:00Z",
      modified = "2026-12-28T00:00:00Z",
    },
    nodes = [
      root_shell_node classify "classify-staged" 0 240,
      shell_node hygiene "hygiene-shield" 260 0,
      route_node route_core "route-lattice-core" 220 120 "run_core",
      route_node route_pre_commit "route-pre-commit" 220 220 "run_pre_commit",
      route_node route_resume "route-headless-resume" 220 320 "run_resume",
      route_node route_octet_guard "route-octet-guard" 220 420 "run_octet_guard",
      route_node route_mneme "route-mneme-check" 220 520 "run_mneme",
      shell_node check_core "lattice-core-unit-gate" 480 120,
      shell_node check_pre_commit "pre-commit-hook-gate" 480 220,
      shell_node check_resume "headless-resume-gate" 480 320,
      shell_node check_octet_guard "octet-guard" 480 420,
      shell_node check_mneme "mneme-check" 480 520,
      {
        id = merge_settled,
        label = "merge-pre-commit-settled",
        x = 760,
        y = 240,
        input_ports = [
          { id = 200, label = "hygiene", type_tag = "string" },
          { id = 201, label = "core", type_tag = "string" },
          { id = 202, label = "pre_commit", type_tag = "string" },
          { id = 203, label = "resume", type_tag = "string" },
          { id = 204, label = "octet_guard", type_tag = "string" },
          { id = 205, label = "mneme_check", type_tag = "string" },
        ],
        output_ports = [
          { id = 209, label = "merged", type_tag = "string" },
        ],
      },
    ],
    edges = [
      { source = classify * 10 + 1, target = hygiene * 10 },
      { source = classify * 10 + 1, target = route_core * 10 },
      { source = classify * 10 + 1, target = route_pre_commit * 10 },
      { source = classify * 10 + 1, target = route_resume * 10 },
      { source = classify * 10 + 1, target = route_octet_guard * 10 },
      { source = classify * 10 + 1, target = route_mneme * 10 },
      { source = route_core * 10 + 1, target = check_core * 10 },
      { source = route_pre_commit * 10 + 1, target = check_pre_commit * 10 },
      { source = route_resume * 10 + 1, target = check_resume * 10 },
      { source = route_octet_guard * 10 + 1, target = check_octet_guard * 10 },
      { source = route_mneme * 10 + 1, target = check_mneme * 10 },
      { source = hygiene * 10 + 1, target = 200 },
      { source = check_core * 10 + 1, target = 201 },
      { source = check_pre_commit * 10 + 1, target = 202 },
      { source = check_resume * 10 + 1, target = 203 },
      { source = check_octet_guard * 10 + 1, target = 204 },
      { source = check_mneme * 10 + 1, target = 205 },
    ],
    configs = [
      shell_config
        classify
        30
        "lattice pre-commit classify --rule core=%{core_scope} --rule pre_commit=%{pre_commit_scope} --rule resume=%{resume_scope} --rule octet_guard=%{octet_guard_scope}/:.rs --rule mneme=*.mneme,*.adoc --json",
      shell_config hygiene 30 m%"
        set -eu
        lattice pre-commit hygiene \
          --ban-lock-ssh \
          --ban-secrets \
          --check-vault-policy
        lattice pre-commit hygiene \
          --ban-host-paths \
          --exclude-path tests/
        lattice pre-commit claim-fence
      "%,
      route_config route_core "run_core" "json_eq:/has_core=true",
      route_config route_pre_commit "run_pre_commit" "json_eq:/has_pre_commit=true",
      route_config route_resume "run_resume" "json_eq:/has_resume=true",
      route_config route_octet_guard "run_octet_guard" "json_eq:/has_octet_guard=true",
      route_config route_mneme "run_mneme" "json_eq:/has_mneme=true",
      shell_config_scoped_sandbox check_core 180 core_scope m%"
        set -eu
        if ! command -v clang >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
          export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
        fi
        CARGO_INCREMENTAL=0 cargo test --locked -j 4 -p lattice-core
      "%,
      shell_config_scoped_sandbox check_pre_commit 240 pre_commit_scope m%"
        set -eu
        if ! command -v clang >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
          export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
        fi
        env -u LATTICE_PRE_COMMIT_ACTIVE -u LATTICE_PRE_COMMIT_FIX -u GIT_DIR -u GIT_WORK_TREE -u GIT_INDEX_FILE -u GIT_COMMON_DIR -u GIT_OBJECT_DIRECTORY -u GIT_ALTERNATE_OBJECT_DIRECTORIES CARGO_INCREMENTAL=0 cargo test --locked -j 4 --test test_pre_commit_hook --test test_pre_commit_v4_guards
      "%,
      shell_config_scoped_sandbox check_resume 240 resume_scope m%"
        set -eu
        if ! command -v clang >/dev/null 2>&1 && command -v cc >/dev/null 2>&1; then
          export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER=cc
        fi
        CARGO_INCREMENTAL=0 cargo test --locked -j 4 --test test_headless_resume
      "%,
      shell_config_scoped check_octet_guard 60 octet_guard_scope m%"
        set -eu
        if ! command -v cargo-octet >/dev/null 2>&1; then
          echo "octet-guard: cargo-octet not in PATH; skipping"
          exit 0
        fi
        sock="/run/user/$(id -u)/octet-guardd.sock"
        list_file="$(mktemp)"
        trap 'rm -f "$list_file"' EXIT
        git diff --cached --name-only --diff-filter=ACMT -- 'crates/lattice-core/src/*.rs' > "$list_file"
        failed=0
        while IFS= read -r rel; do
          [ -n "$rel" ] || continue
          if [ -S "$sock" ]; then
            git show ":$rel" | cargo-octet guard "$rel" --stdin --pure-core --fail-on-findings --daemon-socket "$sock" || failed=1
          else
            git show ":$rel" | cargo-octet guard "$rel" --stdin --pure-core --fail-on-findings || failed=1
          fi
        done < "$list_file"
        exit "$failed"
      "%,
      shell_config check_mneme 60 m%"
        set -eu
        if ! command -v mneme >/dev/null 2>&1; then
          echo "mneme-check: mneme not in PATH; skipping"
          exit 0
        fi
        tmp_dir="$(mktemp -d)"
        list_file="$tmp_dir/.staged-list"
        trap 'rm -rf "$tmp_dir"' EXIT
        git diff --cached --name-only --diff-filter=ACMT -- '*.mneme' '*.adoc' > "$list_file"
        failed=0
        while IFS= read -r rel; do
          [ -n "$rel" ] || continue
          target="$tmp_dir/blobs/$rel"
          mkdir -p "$(dirname "$target")"
          git show ":$rel" > "$target"
          mneme check --strict --json "$target" || failed=1
        done < "$list_file"
        exit "$failed"
      "%,
      {
        node_id = merge_settled,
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
        merge_policy = "settled",
        merge_required_inputs = [
          "hygiene",
          "core",
          "pre_commit",
          "resume",
          "octet_guard",
          "mneme_check",
        ],
      },
    ],
  } | Workflow
)
