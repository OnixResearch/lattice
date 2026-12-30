# Matrix Fan-Out & Content-Addressed Node Cache Requirements

## ADDED Requirements

### Requirement: Deterministic matrix fan-out expansion into static DAG nodes

r[lattice.workflow_execution.matrix_fanout.deterministic_expansion] Lattice MUST expand declarative matrix fan-out specifications in `lattice import` into deterministic static DAG nodes with stable content-addressed node IDs and an explicit `Merge(All)` barrier join so identical matrix inputs produce bit-for-bit identical `workflow_revision` digests.

#### Scenario: Identical matrix inputs produce identical workflow revision digests

- **GIVEN** a Nickel workflow definition declaring a matrix fan-out over a list of repository targets
- **WHEN** `lattice import` lowers the workflow twice with identical matrix inputs
- **THEN** both expansions MUST emit identical static DAG nodes, `Merge(All)` join edges, and bit-for-bit identical `workflow_revision` digests

### Requirement: Content-addressed node output cache with strict input and tool invalidation

r[lattice.workflow_execution.node_cache.content_addressed_invalidation] Lattice's opt-in content-addressed node cache MUST key entries on `BLAKE3(node_script, declared_input_hashes, tool_digests, env)`, store stdout/exit/declared output artifacts atomically, record `cache_hit: true` in run receipts on replay, and invalidate cached entries immediately whenever any declared input digest or pinned tool binary BLAKE3 changes.

#### Scenario: Unchanged inputs replay from cache with receipt telemetry

- **GIVEN** a completed node whose declared input digests, environment, and pinned tool binary BLAKE3 match an existing cache entry
- **WHEN** the workflow executes with the content-addressed node cache enabled
- **THEN** Lattice MUST replay the cached outputs atomically and record `cache_hit: true` in the run receipt

#### Scenario: Changed source or tool digest invalidates cached node output

- **GIVEN** a previously cached node execution
- **WHEN** any declared input digest or pinned tool binary BLAKE3 changes
- **THEN** the cache lookup MUST miss and re-execute the node rather than replaying stale output
