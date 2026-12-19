# Index written by codegraph v0.56.2

`codegraph.db` is the database the released v0.56.2 binary (schema 10, extraction
version 24) wrote for `crates/codegraph-bench/fixtures/mini/`. That release
publishes its state slot without a `databaseBinding`, and the database records
no `namespace_binding`. The upgrade tests open it with the current binary to
prove that an index from a release at extraction version 24 migrates: the
outdated extraction version triggers one full rebuild.

Provenance:

- Binary: `codegraph 0.56.2` from `codegraph-0.56.2-x86_64-unknown-linux-musl.tar.gz`
  (archive sha256
  `9a063cc4381a7d67cca3d646b68167ad8bdd6d610b6e90b74d76f6e39d88b6ed`, as the
  release's `SHA256SUMS` lists it; `gh attestation verify` with `--repo
sunerpy/codegraph-rust --signer-workflow
sunerpy/codegraph-rust/.github/workflows/release.yml` passes and names source
  commit `24fcff8d1b53d3808de7bbe88031e5a99c46e511`, the `v0.56.2` tag), sha256
  `a07f8ef3a2cc95227f2f36aa7799a22326cedc5dc44e81eb969e5303e0afbafa`.
- Command: `CODEGRAPH_NO_DAEMON=1 CODEGRAPH_NO_WATCH=1 codegraph init <copy of
crates/codegraph-bench/fixtures/mini>`, then `.codegraph/codegraph.db` copied
  here.
- `codegraph.db` sha256:
  `b08bd07fc8a392304b79dcc84415b987204d920164371699506467a90ec4668b`.

Do not regenerate it with a newer binary: its value is that an old release
wrote it.
