# Index written by codegraph v0.57.0 over a workspaces entry outside the project

`codegraph.db` is the database the released v0.57.0 binary (schema 10, extraction
version 24) wrote for the project `app/` in this folder, whose `package.json`
names `../sibling` as a workspace member. That release read
`../sibling/package.json`, outside the project, took its name, `left-pad2`, for
a package of the project, and bound `import { pad } from "left-pad2"` and the
call in `run()` to the project's own unrelated `pad` in `src/util.ts`
(`exact-match`, confidence 0.9). The database holds both edges, and its
`control_inputs:js` row keys the sibling's manifest by the absolute path the
release read it at, `/tmp/upgrade-v0.57-workspaces/sibling/package.json`. It
records the binding that release published in the state slot beside it:
`namespace_binding` is `4b322b364ef9e1c13bba92101b92f9e5`, and the slot ended
`"databaseBinding":"4b322b364ef9e1c13bba92101b92f9e5"}`.

The upgrade tests plant it in a copy of `app/` beside a copy of `sibling/`, and
show that the index is rebuilt from source: before the upgrade the database
holds the two edges; after `codegraph sync`, and when a daemon first serves the
project, neither is there.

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
- Tree: `app/` and `sibling/` of this folder, copied to
  `/tmp/upgrade-v0.57-workspaces/` (sha256 of `app/package.json`
  `ef5e814d5b57694d2dd965498ad2e227e3cafac2ed234f3365f2f9855145d24e`,
  `app/src/main.ts`
  `82eaa151f3000516dd2093a1182a378bc715ecf9255d87f41baec24f75891111`,
  `app/src/util.ts` and `sibling/index.ts`
  `bb764c783a6cea52b7a5d756dbbe7b6c955b2b8d22fa7d36db43b31722adfdb7`,
  `sibling/package.json`
  `0e6b4a5752400366e9ddc526123dde1789d4b45fe651065f4455f7a14f0cc689`).
- Command: `CODEGRAPH_NO_DAEMON=1 CODEGRAPH_NO_WATCH=1 codegraph init
/tmp/upgrade-v0.57-workspaces/app`, then `app/.codegraph/codegraph.db` copied
  here.
- `codegraph.db` sha256:
  `18f11118afeaa7367b502ff416c53a8fc851e4a56069fa33023bfb495f6f2387`.

Do not regenerate it with a newer binary: its value is that an old release
wrote it.
