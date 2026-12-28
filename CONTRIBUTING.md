# Contributing to CodeGraph-Rust

Thank you for improving CodeGraph. The project values deterministic behavior,
small evidence-backed changes, and explicit static-analysis boundaries.

## Before you start

1. Read [`AGENTS.md`](AGENTS.md), especially the hard invariants and proof matrix.
2. Search existing issues and the upstream ledger before duplicating work.
3. Use an isolated branch/worktree; preserve unrelated local work.
4. For large graph-semantic, schema, protocol, or release changes, open an issue
   or draft PR first so the compatibility boundary is explicit.

By participating, you agree to follow the
[Code of Conduct](CODE_OF_CONDUCT.md). Report vulnerabilities privately as
specified in [`SECURITY.md`](SECURITY.md), not in a public issue.

## Development setup

The repository pins Rust and all shipped dependencies. Install the non-Rust tools
reported by `make help`/`make tools-check`, then enable the versioned hook:

```bash
git clone https://github.com/sunerpy/codegraph-rust.git
cd codegraph-rust
make hooks
make check
```

Do not replace locked commands with unlocked equivalents. `make ci` aliases `make check`; `make pre-ci` adds an archive package/unpack/execute smoke.

## Work on a change

- Start with the narrowest test that demonstrates the behavior.
- Keep extraction, storage, resolution, graph algorithms, and presentation in
  their owning crates.
- Add ambiguity and negative cases. A false edge is often worse than an
  unresolved reference.
- Update the canonical documentation in the same change as public behavior.
- Run `python3 scripts/docs-check.py` after changing Markdown links, headings,
  README structure, schema/language claims, or agent guides.

### Golden and version-sensitive changes

If nodes, edges, unresolved references, file classification, or resolution
meaning changes:

1. identify the affected corpus or add the smallest focused corpus;
2. decide explicitly whether the extraction version must change;
3. regenerate with the recipe in [`docs/equivalence.md`](docs/equivalence.md);
4. review every changed canonical row and schema statement;
5. prove incremental `sync` and clean indexing converge.

Never hand-edit canonical golden JSON to make a test pass. SQLite `.db` files are
inputs to canonicalization and are not themselves byte-reproducible.

Schema migrations must be forward-safe, replay-tested, and reflected in
[`docs/data-model.md`](docs/data-model.md). Schema version and extraction version
are separate decisions.

## Commit and PR conventions

Use English Conventional Commits:

```text
feat(scope): imperative summary
fix(scope): imperative summary
```

`feat` drives a minor release and `fix` a patch release. Breaking changes use
`feat!` and/or a `BREAKING CHANGE:` footer. Keep the subject imperative, omit a
trailing period, and do not add AI/co-author trailers.

A PR should state:

- the problem and observed evidence;
- the chosen behavior and static/runtime boundary;
- compatibility, schema, extraction-version, and golden impact;
- focused and full validation actually run;
- documentation updated;
- remaining risks or intentionally deferred work.

Complete the PR template. Keep unrelated formatting or refactors out of the
diff. Maintainers may ask for a minimal reproduction before accepting a new
heuristic.

## Validation

During iteration, run affected crate/tests. Before handoff, run:

```bash
make check
git diff --check
```

The complete gate includes locked tests, Clippy with warnings denied, release
build, formatting, workflow/shell lint, repository guardrails, and script
fixtures. Coverage is informational; never delete or weaken tests to move a
percentage.

CI runs the same gate in parallel parts. `codegraph-rs`'s two longest test
binaries, `sync_convergence` and `probes`, run in the `Linux Long Tests` job
(`make check-ci-long`) while the `Linux` job runs the rest of `make check`
(`make check-ci-main`); `Windows Tests` and `Windows Long Tests` split the
native Windows tests the same way. `scripts/ci-test-split.sh` derives both
parts from `cargo metadata` with the package selection of the single
`cargo test`, so a new test target joins the main part by itself, and
`scripts/check-ci-gate.sh` fails when a part has no required CI job. Locally,
`make check` still runs every test in one `cargo test`.

The tests expect the MCP servers' defaults. The Makefile keeps
`CODEGRAPH_MCP_MAX_OUTPUT_BYTES`, `CODEGRAPH_MCP_NODE_IDS` and
`CODEGRAPH_UI_BASE_URL` out of its recipes' environment, so a value you export
for your own MCP sessions does not reach `make check`, `make pre-ci` or the
pre-push hook. A bare `cargo test` still sees them.

The script fixtures (`make script-tests`) must also pass on macOS with the
system `/bin/bash` 3.2 and BSD tools, and CI's macOS job runs them there. The
scripts they execute, including the workflow steps a harness runs, therefore
do not use bash 4 builtins such as `mapfile`, do not expand an array that can
be empty under `set -u`, and do not use GNU-only options such as `sed -i`.

## Releases

Do not edit workspace versions, the release manifest, the scaffold version
placeholder, tags, or published release assets manually. Release Please owns
all four version surfaces. Maintainers publish only through
the draft-until-verified workflow after exact-SHA CI, all platform archives,
checksums, attestations, and archive smoke pass.

The exact-SHA gate waits up to `CI_WAIT_MINUTES`, set in `release.yml`, for the
release commit's CI push run to pass `CI Success`. `scripts/check-ci-gate.sh`,
part of `make check`, keeps the release limits in step with `ci.yml`:

- `CI_WAIT_MINUTES` covers CI's slowest required chain, the longest `needs` path
  of job `timeout-minutes` that ends at `CI Success`;
- the `Verify CI Passed` job's limit is at least `CI_WAIT_MINUTES` plus 15;
- the release `verify` job, which runs the whole `make check` in one job, has a
  limit at least that of a `ci.yml` job that runs `make check` and at least the
  sum of the limits of the jobs that run its parts (`check-ci-main`,
  `check-ci-long`) in parallel.

Raising a CI job's limit can therefore mean raising these release limits too.

GitHub can drop the push event of a release commit. Then no CI push run can
appear for that commit, and the exact-SHA gate cannot pass. Once the next merge
to `main` has let Release Please create the draft, dispatch the Release workflow
on `main` with `tag_name` and `ci_run_id`, the ID of the release PR's own CI
run. The workflow accepts that run only if it is a completed `pull_request` run
of `ci.yml` in this repository with `CI Success` passed, its head is the head of
the merged release PR, that head contains the release commit's parent, and both
commits have the same tree. While the release commit has a CI push run, the
exact-SHA gate decides, and a CI push run that appears after that run was
accepted must pass before the publish job makes the release public.
