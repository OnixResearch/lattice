# lattice V2 diff-routed concurrent pre-commit verification DAG (Lattice).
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

let classify = 1 in
let hygiene = 2 in
let route_core = 3 in
let route_pre_commit = 4 in
let route_resume = 5 in
let check_core = 10 in
let check_pre_commit = 11 in
let check_resume = 12 in
let merge_settled = 20 in

(
  {
    meta = {
      name = "lattice-pre-commit",
      description = "V2 diff-routed concurrent pre-commit DAG for Lattice: native Rust classify & hygiene shield plus per-subtree LATTICE_CACHE_SCOPE targeted test gates for lattice-core, pre_commit, and headless resume.",
      created = "2026-12-28T00:00:00Z",
      modified = "2026-12-28T00:00:00Z",
    },
    nodes = [
      root_shell_node classify "classify-staged" 0 180,
      shell_node hygiene "hygiene-shield" 260 0,
      route_node route_core "route-lattice-core" 220 120 "run_core",
      route_node route_pre_commit "route-pre-commit" 220 220 "run_pre_commit",
      route_node route_resume "route-headless-resume" 220 320 "run_resume",
      shell_node check_core "lattice-core-unit-gate" 480 120,
      shell_node check_pre_commit "pre-commit-hook-gate" 480 220,
      shell_node check_resume "headless-resume-gate" 480 320,
      {
        id = merge_settled,
        label = "merge-pre-commit-settled",
        x = 760,
        y = 180,
        input_ports = [
          { id = 200, label = "hygiene", type_tag = "string" },
          { id = 201, label = "core", type_tag = "string" },
          { id = 202, label = "pre_commit", type_tag = "string" },
          { id = 203, label = "resume", type_tag = "string" },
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
      { source = route_core * 10 + 1, target = check_core * 10 },
      { source = route_pre_commit * 10 + 1, target = check_pre_commit * 10 },
      { source = route_resume * 10 + 1, target = check_resume * 10 },
      { source = hygiene * 10 + 1, target = 200 },
      { source = check_core * 10 + 1, target = 201 },
      { source = check_pre_commit * 10 + 1, target = 202 },
      { source = check_resume * 10 + 1, target = 203 },
    ],
    configs = [
      shell_config classify 30 m%"
        set -eu
        lattice pre-commit classify \
          --rule core=crates/lattice-core/,Cargo.toml,Cargo.lock \
          --rule pre_commit=src/pre_commit.rs,src/engine/,src/shift_left/,src/workflow_validation/,src/headless/,src/orchestration/,src/store/,src/nickel/,crates/lattice-core/,tests/test_pre_commit_hook.rs,Cargo.toml,Cargo.lock \
          --rule resume=src/headless/,src/engine/,src/shift_left/,src/workflow_validation/,src/store/,crates/lattice-core/,tests/test_headless_resume.rs,Cargo.toml,Cargo.lock \
          --json
      "%,
      shell_config hygiene 30 m%"
        set -eu
        lattice pre-commit hygiene \
          --ban-lock-ssh \
          --ban-secrets
        lattice pre-commit hygiene \
          --ban-host-paths \
          --exclude-path tests/
      "%,
      route_config route_core "run_core" "json_eq:/has_core=true",
      route_config route_pre_commit "run_pre_commit" "json_eq:/has_pre_commit=true",
      route_config route_resume "run_resume" "json_eq:/has_resume=true",
      shell_config_scoped check_core 180 "crates/lattice-core,Cargo.toml,Cargo.lock" m%"
        set -eu
        CARGO_INCREMENTAL=0 cargo test --locked -j 4 -p lattice-core
      "%,
      shell_config_scoped check_pre_commit 240 "src/pre_commit.rs,src/engine,src/shift_left,src/workflow_validation,src/headless,src/orchestration,src/store,src/nickel,crates/lattice-core,tests/test_pre_commit_hook.rs,Cargo.toml,Cargo.lock" m%"
        set -eu
        env -u LATTICE_PRE_COMMIT_ACTIVE CARGO_INCREMENTAL=0 cargo test --locked -j 4 --test test_pre_commit_hook
      "%,
      shell_config_scoped check_resume 240 "src/headless,src/engine,src/shift_left,src/workflow_validation,src/store,crates/lattice-core,tests/test_headless_resume.rs,Cargo.toml,Cargo.lock" m%"
        set -eu
        CARGO_INCREMENTAL=0 cargo test --locked -j 4 --test test_headless_resume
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
        ],
      },
    ],
  } | Workflow
)
