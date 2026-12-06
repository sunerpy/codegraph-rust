# Index written by codegraph v0.57.0

`codegraph.db` is the database the released v0.57.0 binary (schema 10, extraction
version 24) wrote for `crates/codegraph-bench/fixtures/mini/`. It records the
binding that release published in the state slot beside it: `namespace_binding`
is `b0a82a3aae5b1c989142c94eac2db0a1`, and the slot ended
`"databaseBinding":"b0a82a3aae5b1c989142c94eac2db0a1"}`. The upgrade tests open
it with the current binary to prove that an index from a release at extraction
version 24 migrates: the outdated extraction version triggers one full rebuild.

The state slot is not kept here. It names its project by an identity taken from
the directory it was written in, so a copy elsewhere reads as another project's
index. Each test stages the slot that release publishes for its own project
directory, with the binding read from this database.

Provenance:

- Binary: `codegraph 0.57.0` from `codegraph-0.57.0-x86_64-unknown-linux-musl.tar.gz`
  (archive sha256
  `7950c97a7d698d236437b11b12a9779e5d1b1955efe4b4b12168a9097551159a`, as the
  release's `SHA256SUMS` lists it; `gh attestation verify` with `--repo
sunerpy/codegraph-rust --signer-workflow
sunerpy/codegraph-rust/.github/workflows/release.yml` passes and names source
  commit `e79a5beace2c70996c6bca796335d54f5f6f7afe`, the `v0.57.0` tag), sha256
  `58e49b39fc3ab2ee08d8f5e39fa74cccfc44b70f7535e278fa4b676151b79fb1`.
- Command: `CODEGRAPH_NO_DAEMON=1 CODEGRAPH_NO_WATCH=1 codegraph init <copy of
crates/codegraph-bench/fixtures/mini>`, then `.codegraph/codegraph.db` copied
  here.
- `codegraph.db` sha256:
  `f21cfe5d75d9b52580e01b6280f1f505afc6f2cb3b937dc4a75064c86bd9b284`.

Do not regenerate it with a newer binary: its value is that an old release
wrote it.
