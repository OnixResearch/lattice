# Tasks

- [ ] Specify Nickel matrix fan-out schema and deterministic expansion into static Lattice DAG nodes.
- [ ] Implement content-addressed node cache keyed on declared inputs + tool binary BLAKE3 digests with `cache_hit` telemetry in run receipts.
- [ ] Validate `vein/workflows/fleet-convergence.ncl` using matrix fan-out across multiple repos with `lattice import --check`.
- [ ] Add unit and integration tests verifying cache hits on unchanged inputs and automatic invalidation on source or tool digest change.
