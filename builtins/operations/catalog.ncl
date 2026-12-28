let contracts = import "../../policy/operation-contracts.ncl" in
(
{
  schema = "lattice.operation-catalog.v2",
  types = [
    {
      id = "cairn.repository",
      schema_version = 2,
      revision = "b3:35bb448c27e5def0f6204d8fc3f14fa40275b73a735b1971a1c5954afa30bd2d",
      description = "Read-only Cairn repository inspection through bounded local process execution",
      tags = ["cairn", "read-only"],
      methods = [
        {
          name = "change_list",
          description = "List the repository change set without mutation",
          arguments = { fields = [], deny_unknown_fields = true },
          output = {
            fields = [
              { name = "changes", value_type = "array", required = true, max_bytes = 65536 },
              { name = "layout", value_type = "string", required = true, max_bytes = 128 },
              { name = "root", value_type = "string", required = true, max_bytes = 4096 },
            ],
            deny_unknown_fields = true,
          },
          preflight = [
            "runtime_available",
            "executable_available",
            "repository_root_admitted",
            "credential_references_valid",
          ],
          capabilities = ["process_read"],
          side_effect = "read_only",
        },
        {
          name = "validate",
          description = "Validate the repository lifecycle package without mutation",
          arguments = { fields = [], deny_unknown_fields = true },
          output = {
            fields = [
              { name = "findings", value_type = "array", required = true, max_bytes = 65536 },
              { name = "issues", value_type = "array", required = true, max_bytes = 65536 },
              { name = "valid", value_type = "boolean", required = true, max_bytes = 16 },
            ],
            deny_unknown_fields = false,
          },
          preflight = [
            "runtime_available",
            "executable_available",
            "repository_root_admitted",
            "credential_references_valid",
          ],
          capabilities = ["process_read"],
          side_effect = "read_only",
        },
      ],
      runtime = {
        kind = "process",
        key = "cairn-read-only-v1",
        executor_identity = "b3:025bc96d707d911025ad5f5026b61c66c7f75c8777f7096a4eb58ed09e4249ac",
      },
      execution_requirements = {
        format = "native_binary",
        filesystem = "read_only_filesystem",
        network = "network_denied",
        process = "single_process",
        terminal = "no_terminal",
        peripheral = "no_peripheral",
        persistence = "ephemeral",
        isolation = "guarded_process_isolation",
        resources = {
          memory_bytes = 67108864,
          storage_bytes = 4194304,
          cpu_milliseconds = 60000,
          wall_milliseconds = 60000,
        },
      },
      capabilities = ["process_read"],
      credential_bindings = [],
      bounds = {
        timeout_seconds = 60,
        input_bytes = 4096,
        output_bytes = 1048576,
        artifact_bytes = 4096,
      },
      required_non_claims = [
        "content identities prove exact bytes only",
        "invocation plans do not grant execution authority",
        "process success does not prove external-system truth",
        "operation results do not prove production or release readiness",
      ],
    },
    {
      id = "mantle.workspace",
      schema_version = 2,
      revision = "b3:add2fe5446414dbcb6c8fd1ebcc094400a6cb47e8ef0c98de7d4db0c09b8bd62",
      description = "Typed, authority-audited Mantle hermetic workspace operations",
      tags = ["build", "hermetic", "mantle"],
      methods = [
        {
          name = "build",
          description = "Build a Mantle target with explicit local mutation authority",
          arguments = {
            fields = [
              { name = "target", value_type = "string", required = true, max_bytes = 256 },
            ],
            deny_unknown_fields = true,
          },
          output = {
            fields = [
              { name = "blake3", value_type = "string", required = true, max_bytes = 128 },
              { name = "derivation_digest", value_type = "string", required = true, max_bytes = 256 },
              { name = "method", value_type = "string", required = true, max_bytes = 32 },
              { name = "receipt", value_type = "object", required = true, max_bytes = 65536 },
              { name = "receipt_blake3", value_type = "string", required = true, max_bytes = 128 },
              { name = "store_path", value_type = "string", required = true, max_bytes = 1024 },
            ],
            deny_unknown_fields = true,
          },
          preflight = [
            "runtime_available",
            "executable_available",
            "repository_root_admitted",
            "credential_references_valid",
          ],
          capabilities = ["process_read"],
          side_effect = "mutation",
        },
        {
          name = "doctor",
          description = "Run read-only Mantle operator preflight diagnostics",
          arguments = {
            fields = [
              { name = "profile", value_type = "string", required = false, max_bytes = 32 },
            ],
            deny_unknown_fields = true,
          },
          output = {
            fields = [
              { name = "checks", value_type = "array", required = true, max_bytes = 65536 },
              { name = "checks_count", value_type = "integer", required = true, max_bytes = 16 },
              { name = "method", value_type = "string", required = true, max_bytes = 32 },
              { name = "ok", value_type = "boolean", required = true, max_bytes = 16 },
              { name = "profile", value_type = "string", required = true, max_bytes = 32 },
              { name = "receipt_blake3", value_type = "string", required = true, max_bytes = 128 },
              { name = "schema", value_type = "string", required = true, max_bytes = 128 },
            ],
            deny_unknown_fields = true,
          },
          preflight = [
            "runtime_available",
            "executable_available",
            "repository_root_admitted",
            "credential_references_valid",
          ],
          capabilities = ["process_read"],
          side_effect = "read_only",
        },
        {
          name = "eval",
          description = "Evaluate an admitted Nickel file in-process via Mantle",
          arguments = {
            fields = [
              { name = "field", value_type = "string", required = false, max_bytes = 128 },
              { name = "path", value_type = "string", required = true, max_bytes = 256 },
            ],
            deny_unknown_fields = true,
          },
          output = {
            fields = [
              { name = "method", value_type = "string", required = true, max_bytes = 32 },
              { name = "receipt_blake3", value_type = "string", required = true, max_bytes = 128 },
              { name = "value", value_type = "object", required = false, max_bytes = 65536 },
              { name = "value_bytes", value_type = "integer", required = true, max_bytes = 16 },
              { name = "value_kind", value_type = "string", required = true, max_bytes = 32 },
            ],
            deny_unknown_fields = true,
          },
          preflight = [
            "runtime_available",
            "executable_available",
            "repository_root_admitted",
            "credential_references_valid",
          ],
          capabilities = ["process_read"],
          side_effect = "read_only",
        },
        {
          name = "sbom",
          description = "Generate a deterministic CycloneDX or SPDX SBOM from an admitted lockfile",
          arguments = {
            fields = [
              { name = "format", value_type = "string", required = false, max_bytes = 32 },
              { name = "lockfile", value_type = "string", required = true, max_bytes = 256 },
            ],
            deny_unknown_fields = true,
          },
          output = {
            fields = [
              { name = "component_count", value_type = "integer", required = true, max_bytes = 16 },
              { name = "format", value_type = "string", required = true, max_bytes = 32 },
              { name = "method", value_type = "string", required = true, max_bytes = 32 },
              { name = "receipt_blake3", value_type = "string", required = true, max_bytes = 128 },
              { name = "spec_version", value_type = "string", required = true, max_bytes = 64 },
            ],
            deny_unknown_fields = true,
          },
          preflight = [
            "runtime_available",
            "executable_available",
            "repository_root_admitted",
            "credential_references_valid",
          ],
          capabilities = ["process_read"],
          side_effect = "read_only",
        },
        {
          name = "search",
          description = "Search local Mantle store paths and indexed binaries without mutation",
          arguments = {
            fields = [
              { name = "limit", value_type = "integer", required = false, max_bytes = 16 },
              { name = "query", value_type = "string", required = true, max_bytes = 256 },
            ],
            deny_unknown_fields = true,
          },
          output = {
            fields = [
              { name = "hit_count", value_type = "integer", required = true, max_bytes = 16 },
              { name = "hits", value_type = "array", required = true, max_bytes = 65536 },
              { name = "method", value_type = "string", required = true, max_bytes = 32 },
              { name = "receipt_blake3", value_type = "string", required = true, max_bytes = 128 },
            ],
            deny_unknown_fields = true,
          },
          preflight = [
            "runtime_available",
            "executable_available",
            "repository_root_admitted",
            "credential_references_valid",
          ],
          capabilities = ["process_read"],
          side_effect = "read_only",
        },
        {
          name = "verify",
          description = "Verify an admitted Mantle store path or binary provenance offline",
          arguments = {
            fields = [
              { name = "target_kind", value_type = "string", required = true, max_bytes = 16 },
              { name = "target_path", value_type = "string", required = true, max_bytes = 1024 },
            ],
            deny_unknown_fields = true,
          },
          output = {
            fields = [
              { name = "checked", value_type = "integer", required = true, max_bytes = 16 },
              { name = "method", value_type = "string", required = true, max_bytes = 32 },
              { name = "mismatches", value_type = "integer", required = true, max_bytes = 16 },
              { name = "receipt_blake3", value_type = "string", required = true, max_bytes = 128 },
              { name = "target_kind", value_type = "string", required = true, max_bytes = 16 },
              { name = "verified", value_type = "boolean", required = true, max_bytes = 16 },
            ],
            deny_unknown_fields = true,
          },
          preflight = [
            "runtime_available",
            "executable_available",
            "repository_root_admitted",
            "credential_references_valid",
          ],
          capabilities = ["process_read"],
          side_effect = "read_only",
        },
      ],
      runtime = {
        kind = "process",
        key = "mantle-workspace-v1",
        executor_identity = "b3:6ee4eb986a80725db9f745e62929de65bbfaf93e27aa38e43c3e594b17f9e6d7",
      },
      execution_requirements = {
        format = "native_binary",
        filesystem = "writable_workspace",
        network = "network_denied",
        process = "process_tree",
        terminal = "no_terminal",
        peripheral = "no_peripheral",
        persistence = "durable_workspace",
        isolation = "guarded_process_isolation",
        resources = {
          memory_bytes = 536870912,
          storage_bytes = 1073741824,
          cpu_milliseconds = 300000,
          wall_milliseconds = 300000,
        },
      },
      capabilities = ["process_read"],
      credential_bindings = [],
      bounds = {
        timeout_seconds = 300,
        input_bytes = 8192,
        output_bytes = 4194304,
        artifact_bytes = 65536,
      },
      required_non_claims = [
        "content identities prove exact bytes only",
        "invocation plans do not grant execution authority",
        "process success does not prove external-system truth",
        "operation results do not prove production or release readiness",
      ],
    },
  ],
}
) | contracts.Catalog
