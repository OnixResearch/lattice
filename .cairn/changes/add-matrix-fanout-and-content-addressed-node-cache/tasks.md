# Tasks

- [x] [serial] [task:matrix-schema] Specify Nickel matrix fan-out schema and deterministic expansion into static Lattice DAG nodes. r[lattice.workflow_execution.matrix_fanout.deterministic_expansion]
- [x] [parallel] [task:node-cache] [after:matrix-schema] Implement content-addressed node cache keyed on declared inputs + tool binary BLAKE3 digests with `cache_hit` telemetry in run receipts. r[lattice.workflow_execution.node_cache.content_addressed_invalidation]
- [x] [serial] [task:fleet-check] [after:matrix-schema] Validate `vein/workflows/fleet-convergence.ncl` using matrix fan-out across multiple repos with `lattice import --check`. r[lattice.workflow_execution.matrix_fanout.deterministic_expansion]
- [x] [parallel] [task:cache-tests] [after:node-cache] Add unit and integration tests verifying cache hits on unchanged inputs and automatic invalidation on source or tool digest change. r[lattice.workflow_execution.node_cache.content_addressed_invalidation]
