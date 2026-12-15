# Design: Matrix Fan-Out & Content-Addressed Node Cache

1. **Matrix Expansion**: Lower declarative matrix specs in `lattice import` into deterministic static DAG nodes with stable content-addressed node IDs and explicit `Merge(All)` barrier edges.
2. **Node Cache**: Key cache entries on `BLAKE3(node_script, declared_input_hashes, tool_digests, env)`; store stdout/exit/declared output artifacts atomically and record `cache_hit: true` in run receipts for full auditability.
