# Index written by codegraph v0.56.1

`codegraph.db` is the database the released v0.56.1 binary (schema 10, extraction
version 23) wrote for `crates/codegraph-bench/fixtures/mini/`. The upgrade tests
open it with the current binary to prove that an index from the previous release
migrates: the outdated extraction version triggers one full rebuild.

Provenance:

- Binary: `codegraph 0.56.1` from `codegraph-0.56.1-x86_64-unknown-linux-musl.tar.gz`
  (checked against the release's `SHA256SUMS` and `gh attestation verify`), sha256
  `a81301fd0a5730e5e36d321be8e7f99c3b5e873cd4a20959dab9568f3f99fc33`.
- Command: `CODEGRAPH_NO_DAEMON=1 CODEGRAPH_NO_WATCH=1 codegraph init <copy of
crates/codegraph-bench/fixtures/mini>`, then `.codegraph/codegraph.db` copied
  here.
- `codegraph.db` sha256:
  `810cfb57660e5838a3065da6cab96c424010371155381a11d9361c63547394a1`.

Do not regenerate it with a newer binary: its value is that an old release
wrote it.
