# Proposal: Add Dynamic Repo-Matrix Fan-Out and Content-Addressed Node Caching

## Why
Fleet-wide convergence workflows like `vein/workflows/fleet-convergence.ncl` currently run sequentially over static node lists and re-execute expensive Lean 4 / Cargo / `vein` stages even for repositories whose git tree and toolchain inputs have not changed.

## What Changes
- Add native matrix fan-out syntax in Lattice Nickel workflow definitions (expanding a list of repository/target items into parallel DAG nodes with `Merge(All)` join).
- Add opt-in content-addressed node output caching keyed on declared input digests (git tree BLAKE3, tool binary BLAKE3, env vars) so unchanged repos skip redundant verification in milliseconds.
