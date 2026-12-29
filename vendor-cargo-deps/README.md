# Vendored source snapshots

These snapshots keep product builds independent of sibling checkout paths. The
import scripts copy only explicitly selected Git archive paths; Basalt, Host
Control, hardened runtime and Mantle also write a `SOURCE`
file with the repository and exact revision, while Rats and Animus record their
revisions below.

- `rats/source/` comes from Rats revision `ef26e13b2e9cbcb4a0c902f9caff641b6d013867`.
- `animus/` comes from Animus revision `fe01725fbb3466cc42803ab11cd6d99bf73ec9d3`, as recorded in `animus/source.ncl`.
- `host-control/` comes from Host Control revision `64a40743d8a7f821d381dbfa0418d26844b15c06`.
- `basalt/` comes from Basalt `main` revision `187c1626e04d537e93447d7c4f3ac4b394af7d7e`, which is published on GitHub and Radicle. It builds on `8f3b63139c74e46cbddaf8dea23fdb296f5c2478` (and `fac0d7f1fd7ac936ca4d3f251f3287666e93d4bb` / `5e0f1f4cad925a50f7dd5cdbcae05a04e7b92463`), adopting `content-identity-core` for BLAKE3 hex validation/decoding, Wave 12 generation seal & bound-action execution brakes, and dropping default `blake3/pure` to unblock SIMD.
- `hardened-wasmtime-runtime/` comes from shared runtime revision `57c834dfd0da2f092e2cbbd0e48bb60b61e2d06e` (Wasmtime 49.0.5 cohort).
- `mantle/` comes from Mantle revision `f272cd976ff4816a4faaebdc0dcfc02ae6408644`.
  Its import keeps the Cargo build closure, verifier contract, and referenced test/fixture evidence; upstream `.cairn/archive/` historical logs beyond referenced test fixtures and unrelated `.cairn/changes/` archives are not vendored, so Mantle's repository-level Cairn/evidence-budget tooling is outside the consumed closure.
- `bounded-exec/` is an exact source snapshot at revision `29dac88ecded94457572db3fdfaaaab95fa91525`, imported from the public GitHub mirror and verified byte-for-byte against the admitted Radicle tree (`fc0b6f75a01088faf4f22be57edc073a3fe45e54`). The Radicle RID remains `rad:z2CpqLFpdP36fZXYUK5ZNWxMibpCo`; the snapshot is not a live GitHub fallback.

The snapshots preserve source provenance. They do not transfer correctness claims.

Lattice maintainers own these import selections and their consumer adapters;
the producer repositories retain their runtime, verification and authority
contracts. `SOURCE` records the exact archive path selection. Refresh through
the sync script with those paths, never by patching an imported file. The
native workspace manifests remain intact and excluded from Lattice's workspace;
the root package stays an implicit workspace member so Cargo does not admit a
second native workspace root accidentally. No integration is feature-disabled.

The native correction commits above are local immutable source cohorts, not a
claim of remote publication or anonymous acquisition. Their imported bytes are
available to standalone builds. Refreshing them requires the exact producer Git
objects; it must not substitute a floating branch or a sibling dependency path.

`rats/Cargo.toml` is Lattice-owned import metadata outside the immutable
`rats/source/` snapshot. It supplies the historical MIT workspace default and
the same inherited dependency values the sparse Rats manifests previously took
from Lattice's root workspace. Lattice's owned workspace now uses AGPL; this
separate import workspace prevents that default from relabeling Rats. The sync
script carries this checked wrapper to the destination parent on refresh and
refuses to overwrite a different existing workspace. Imported source bytes and
their revision are unchanged; the wrapper itself is AGPL-owned authoring.

## Refresh the snapshots

Refresh Host Control before Animus:

```bash
scripts/sync-vendored-sibling.rs \
  --source ../host-control \
  --source-url ssh://git@github.com/OnixResearch/host-control.git \
  --revision 64a40743d8a7f821d381dbfa0418d26844b15c06 \
  --destination vendor-cargo-deps/host-control \
  --name host-control \
  --path Cargo.toml \
  --path crates/host-control-core
scripts/sync_animus.rs ../animus vendor-cargo-deps/animus
scripts/sync_rats.rs PATH_TO_RATS_REPOSITORY vendor-cargo-deps/rats/source
```

Run the focused consumer tests after each synchronization.

After refreshing a snapshot, confirm that no selected source file is hidden by
an upstream `.gitignore` rule:

```bash
git ls-files --others --ignored --exclude-standard -- vendor-cargo-deps src/vendor-cargo-deps
```

The command must print nothing. Force-add legitimate snapshot sources that
upstream ignore rules match (for example, Mantle's `result*` rule matches
`crates/crunch-spacewasm-core/src/results.rs`).
