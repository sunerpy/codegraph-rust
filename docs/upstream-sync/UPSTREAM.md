# Upstream sync ledger — codegraph-rs ⇄ colbymchenry/codegraph

> Single source of truth for which upstream (colby) version this Rust port is
> faithful to, and what has been ported / evaluated. The `colby-upstream-sync`
> skill reads this first and updates it last. This is the project's memory —
> a good entry stops the next sync from re-investigating the same change.

## Current alignment

- **Tracked colby release:** `v1.6.2`. All portable in-scope behavior audited
  through that release, and through the `main` commits after it up to
  `b635dd46`, is closed: ported, already present, recorded N/A or KEEP-RUST,
  excluded by the owner, or moved by the owner to the follow-up pull request,
  as the 2026-10-22 CLOSEOUT entry below lists. The official codegraph-rs
  `v0.55.0` binaries passed the black-box acceptance in the 2026-10-22 release
  entry, and the `v0.56.0` binaries in the 2026-11-26 release entry. The
  `main` commits after `b635dd46` are audited but open, as the next two
  bullets say.
- **Last discovery audit:** colby `v1.6.4` at
  `461a5d87a873a4932997cd9a49042ab30e45a675` (2026-11-20), audited on
  2026-11-28 in [`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md):
  324 commits from the previous boundary, none of them merges, through the
  `v1.6.3` (`ef4bd058`) and `v1.6.4` tags. It has 174 `PORT`, 66 `PARTIAL`, 8
  `DEFER`, 9 `ALREADY-HAVE`, 63 `N/A` and 4 `KEEP-RUST` rows. 182 go to B, 22
  to C-early, 41 to C-late and one to `v0.56.2`, with the regular-file half of
  a second; 78 need nothing, among them `77ee3484` (#2969), whose port shipped
  in `v0.56.1` (A10, #358). Upstream `d2facd72` (#3351), a workspaces entry
  outside the project, is the former A1b item, in B. The audit's re-run of the
  2026-10-22 pass B `ALREADY-HAVE` rows with their commits' own fixtures (X25)
  makes five of them `PARTIAL` rows for B, and commits of the range supersede
  nine of that audit's open rows in whole or in part.
- **Previous discovery boundary:** colby `main` at
  `e8ddc4e2be02578d735c350df55f1769b7d6978a` (2026-10-22), audited on
  2026-10-22 in
  [`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md): 225
  commits from the boundary before it, `b635dd46` (the 2026-10-10 audit,
  [`V1_6_2_AUDIT_2026-10-10.md`](V1_6_2_AUDIT_2026-10-10.md)), none of them
  merges and no new upstream tag. Its `DEFER` rows landed in the follow-up pull
  request #338 except A 106 (#2762, `OWNER-EXCLUDED` with VB.NET) and B 60 and
  B 98 (#2575, #2785, left for the next round, OD-B55). 180 of its 183 `PORT`
  and `PARTIAL` rows wait for the next program, which moves the extraction
  version again (OD-A1 in that file): #338 landed B 17 (#2420, OD-B1) and A 56
  and A 57 (OD-B7) whole. B 84 is among the 180 with its Go half landed, and so
  are B 29, B 31 and A 109 with parts landed; that file's "Follow-up pull
  request status" section says which. The older gaps G19–G25 wait with the rows
  that need them; G18's Go part landed with #338 (OD-B7).
- **Next discovery starts here:**
  `461a5d87a873a4932997cd9a49042ab30e45a675..origin/main`. Do not re-triage the
  audited ranges.
- **Shipped in codegraph-rs `v0.55.0`, 2026-10-22:** #322, the 2026-10-10
  audit's rows under waves W0 to W6 and W10 of its program, with extraction
  version 22. The audit's `LANDED` rows name the commits and #322. See the
  2026-10-22 release and CLOSEOUT entries below.
- **Shipped in codegraph-rs `v0.56.0`, 2026-11-26:** #338, the follow-up
  pull request. It carries the
  rows the owner moved to it on 2026-10-16 (OD-18): W7 (the UI family F1–F12
  with the synthesis stage and the framework resolvers) and W9
  (`codegraph context`, #1617 and the 26 v1.5.0 performance strategies),
  OD-19's refusal of a schema newer than the binary, and 18 of the 2026-10-22
  audit's 21 `DEFER` rows with their prerequisites (#2420, OD-B1; A 56, A 57 and
  B 84's Go half, OD-B7). It moves the extraction version from 22 to 23 once,
  before its first graph change. VB.NET (W8) is `OWNER-EXCLUDED`: the OD-3 trial
  of `tree-sitter-vb-dotnet =0.1.0` parsed 59.7% of upstream's VB.NET test
  sources without an error, against a 95% bar. The "Follow-up pull request
  status" sections of the two dated audits list every row with its commits, and
  their 2026-11-26 release closeouts mark those rows shipped; see the 2026-11-26
  release entry below. #338 also closes these caveats of the older
  syncs below: the per-language framework-resolution bridges of `1.2.0 → 1.4.1`
  (ArkUI, Nix, Terraform and Erlang; CFML's landed in #322), and the deferred
  `codegraph context` and #1617 of `1.5.0 → 1.6.0`. The 26 strategies of
  `1.4.1 → 1.5.0` close with W9-00's dispositions in [`V1_5_PERF_DISPOSITIONS_2026-11-26.md`](V1_5_PERF_DISPOSITIONS_2026-11-26.md):
  rows 2, 7 and 24 and the added row 27 are `ADOPTED`, row 9 is deferred to the
  next round, and the others are `ALREADY-HAVE`, `N/A` or `REJECTED_BY_PROFILE`.
  VB.NET, which `1.2.0 → 1.4.1` recorded as having no crate at all, has one
  now, and it failed that trial.
- **Shipped in codegraph-rs `v0.56.3`, 2026-12-03:** the 2026-12-02 entries
  below, ports of v1.6.4 audit rows routed to C-early:
  `ff5e73a5` (#366), `3f58e343`, `ef05970b` and `96abf099` (#377), `5e0c42cb`
  and `e7c9ffd0` (#375), `fd2c36b3` (#381), and `e4314919` and `fd57eaaa`
  (#382). The extraction version stays 24 and the schema 10. See the
  2026-12-03 release entry below.
- **Shipped in codegraph-rs `v0.57.0`, 2026-12-04:** the 2026-12-03 and
  2026-12-04 PORTED entries below, v1.6.4 audit rows routed to C-early:
  `1cb4aab9` and `d2e0389b` (#398), `983c4df3` and `d139865f` (#399),
  `33dc2ae7`, `a565f215` and `2afee00c` (#400), and `60b0d7a9` and `619b5a62`
  (#401). The extraction version stays 24 and the schema 10. See the
  2026-12-04 release entry below.
- **Shipped in codegraph-rs `v0.57.1`, 2026-12-09:** the 2026-12-05 to
  2026-12-09 entries below: the ports of `d6e8c91e`, `0de94978`, `7dfef845` and
  the installer half of `c4ecf345` (#407), `0abae119` (#409), `c1744e7e` and the
  prompt hook's half of `475e56b2` (#413), the read commands' half of
  `475e56b2` and `01873666` (#415), `63ca5681` (#418), `760e31f2` (#423) and
  the temp-file mode of `a565f215` (#428), and the Rust-side changes #408,
  #410, #412 and #431. The extraction version stays 24 and the schema 10. See
  the 2026-12-09 release entry below.
- **Shipped in codegraph-rs `v0.58.0`, 2026-12-21:** the 2026-12-09 to
  2026-12-19 entries above the 2026-12-09 release entry below: the ports of
  `f4c4dae9` (#434), `5da4a41d`, `98d722a4` and `d5f883cb` (#436), `0b238452`
  and the MCP half of `c4ecf345` (#439), `f67eafcb`, `57dc7ae4` and the half of
  `89cd08fa` that changes output (#440), `f5dfa21f`, `38dc3741` and the rest of
  the Nix lookup of `7f325134` (#441), `1890b10c` (#442), `43a4f5b9` and the
  explore half of `a944ec35`, `a0174cee` and `79c25b76` (#443), `fa03fa6b`,
  `9f379af7` and `cc863616` with the budget rule of `7f6e4348` (#444),
  `a3e9e760` and part of `c12a7b6a` (#445), `7889da66` and part of `737ee961`
  (#446), `17d5426d` and `b6ea6179` (#447), `532a3657` (#448), `08b187aa`
  (#449), `9bfdd092` (#450), `fb71a9f4` and `47526d20` (#451), `337a41f5`
  (#452), `1c40e341`, `455175d`, `cb7fb61e`, `4a4a37d`, `f73227d` and
  `45a29b46` (#459), `4eb8c2a5` (#463) and `80f6b505` (#464), and the
  Rust-side changes #453 and #456. The extraction version stays 24 and the
  schema 10. See the 2026-12-21 release entry below.
- **Shipped in codegraph-rs `v0.59.0`, 2026-12-25:** the 2026-12-24 and
  2026-12-25 entries below the 2026-12-25 release entry, none of them an
  upstream port: the viewer served to other machines behind a token (#470),
  git starting no program the indexed repository configures (#471) and the
  full scan when git reports a work tree other than the project's folder
  (#477), a server started with `--path` refusing a `projectPath` that names
  another project (#475, a breaking change), every MCP answer held to 45,000
  bytes with its notices (#476), node ids for same-named symbols and links to
  the viewer (#478), and the viewer shipped without `CODEGRAPH_UI` (#473). It
  also ships #474, the `zuno` install target writing the `config.toml` Zuno
  reads, which has no entry here. The extraction version stays 24 and the
  schema 10. See the 2026-12-25 release entry below.
- **Project containment (hard invariant 5 of [`AGENTS.md`](../../AGENTS.md)):**
  since `v0.57.0` (#393), the JavaScript control-input digests probe no
  path their readers refuse, the walks that name the path-alias config folders
  and the manifest folders above a file name none for a path not in stored form
  (the manifest reader reads a `\` as `/` first), and a Dart package walk that reaches the filesystem root ends there; the C# project
  files and the Dart pubspecs have been read only where they stay lexically
  inside the root since `v0.56.2` (#363), and a workspaces entry outside the
  project (`d2facd72`, #3351, the former A1b) is still read, a known gap that B
  takes.
- **Left for the next round** (each by the owner decision named, in the plan of
  the follow-up program):
  - the 2026-10-22 audit's 180 open `PORT` and `PARTIAL` rows (OD-A1), with
    G19–G25 (OD-A2) and the other Go rows #2667, #2678 and #2679 (OD-B7);
  - C following upstream's lone-macro rule, with A 78 (#2709, OD-A3);
  - `tree-sitter-swift` 0.7.4, its walker changes and #2683 (A 58, OD-B4);
  - storing each C or C++ file's function-pointer facts so a sync recomputes
    only the files that changed (OD-B8, by OD-B89);
  - two older differences (OD-B15): signatures cut by bytes where upstream
    counts UTF-16 units, and a Python module-level assignment's right-hand
    call not owned by the name it assigns;
  - skipping `addons` only in Godot projects (OD-B17);
  - the dominant file's boost, #2575 and #2785 (OD-B55), and #2789 and the
    graph half of #2655, which W7-25 names (OD-A1); #2557 (#436) and the
    explore half of #2655 (#443) shipped in `v0.58.0`. This round's
    evaluation found no way to compute the boost's per-file counts that keeps
    both the `explore` p50 and a single-file `sync` within the
    [regression budget](../benchmark.md#regression-budget) (1.10 and 1.15
    times the base commit's): remembering them per request or per session
    leaves the first explore of each CLI run and of each new session paying
    for all of them, computing them once at the end of each `index` or `sync`
    adds that cost to every sync, and keeping them up to date as edges are
    written needs stored derived data and convergence tests, with its sync
    cost not measured (OD-C127);
  - the single-candidate shortcut counted before the scope filters (#211), with
    the Expo exception of `has_bridge_evidence` and the boundary of a partial
    qualified-name match (OD-B29);
  - upstream's `shrinkCluster` member rule, CG-27 (OD-B60): ported alone, it
    renders 7 of the factory-closure fixture's 13 closures but drops
    `refreshMetrics`, which the port renders today; colby keeps it by pricing
    members on raw source and windowing the kept set on `focusLinesOf`
    afterwards, a step the port does not have, so the rule waits for that
    mechanism, with #2783's fragment rule (OD-C119);
  - React's Pattern 1 taking a same-directory namesake before the file's own
    declaration, in `.tsx`, `.jsx` and `.js` alike (OD-B67);
  - value references in `.jsx` files (`has_value_refs` lacks JSX, OD-B68);
  - a shorter sync-convergence matrix on Windows CI, such as an in-process CLI
    driver (OD-B77);
  - a session keeps the slot of a project it opened through `projectPath`
    until the session ends (over HTTP, until the server restarts, since all
    its sessions share one broker), even after the project folder is deleted.
    The project-service broker reserves a slot for each project it opens and
    counts the slots against `MAX_SESSION_PROJECT_SERVICES` (32). It gives a
    slot back only when starting that project's services fails, not when it
    drops a stale handle, and a deleted project resolves to no index, so no
    later call for it reaches the broker. On `v0.57.1`, a session that had
    opened 32 projects, one of them deleted and its daemon gone, answered a
    call for a 33rd with an error ("explicit project live-service limit
    reached (32)") that asks for the session to be restarted. The daemon
    started for the deleted project exits by itself: since `v0.56.3` (#377) a
    project's daemon exits once its index state has been gone for 30 s, and on
    `v0.57.1` its log says it stopped 30.4 s after the folder was deleted. The
    two such daemons seen on 2026-12-06 still running about four days after
    their worktrees were deleted came from an installed `v0.56.0`, which has
    no such exit. The next round frees the slot of a project that is gone
    (OD-C83);
  - the memory that ranking with the deprioritize rules takes, which the
    three limits on the rules' length and number do not bound, as they bound
    only compiling the rules: each glob that globset matches with a regex
    fills a lazy DFA cache of its own, of up to 10 MiB (globset 0.4.20,
    `hybrid_cache_capacity`), so 1,024 rules of 26 bytes (about 30 KB of
    config) took 1,487 MiB for one `codegraph search` on a project of 1,000
    files with paths of about 100 bytes, and `v0.56.0`, which has no limits,
    took 1,522 MiB; the next round merges the globs a load keeps into one
    `GlobSet` (OD-C86);
  - on Windows, and on Unix when its parent pid reads 0, a proxied session
    announces a host pid of 0 in its hello, so the daemon cannot prove that the
    session is alive (a cold-start session reports its own pid, which the
    daemon can prove alive). The 30-minute max-idle backstop
    (`CODEGRAPH_DAEMON_MAX_IDLE_MS`) may then stop a daemon that such a session
    still uses, and that session cannot serve another tool call until its host
    restarts it. This is Rust's own, with no upstream counterpart, and comes
    from reading the code; it was not observed on Windows. The fix, a proxied
    session that reports its own pid (on Windows it could also report its real
    parent pid; on Unix a session started from outside its pid namespace
    cannot see that pid), changes what the hello means, and the owner decides
    it (OD-C93);
  - taking the lock of an index directory that already has one, which still
    goes by path (`IndexLease::acquire_exclusive_existing`); creating a new
    index directory, or adding the lock to one that has none, first compares
    the identity of the project folder it opened with the one the paths were
    resolved for. If the project folder, or a folder above it, is replaced
    after the project was resolved and before the lock is taken, and the
    folder the path then leads to already holds a locked index, automatic
    initialization refuses before it writes anything; an explicit `init`
    rebuilds that index, replacing what was there, while `index` and `sync`
    refuse it when its index state names that other folder and work on it
    only when it holds a lock and no index state. This is Rust's own, with no upstream
    counterpart; the next round adds the same check by the opened folder's
    identity to every acquisition of an existing lock (OD-C95);
  - the macOS run of the whole codegraph-rs test suite, which fixes what keeps
    its tests from running there and lists the product problems it finds
    (OD-C126). Four macOS findings go with it, the first in its own PR before
    it (OD-C101): a read command whose stdout reader is gone panics with
    `failed printing to stdout: Broken pipe` before SIGPIPE ends it, so the
    test
    `mcp_stdout_closed::a_read_command_whose_stdout_reader_is_gone_ends_by_sigpipe`
    fails in most runs, on the base of #429 (main at #427) as on its head;
    `daemon_state_files::a_daemon_steps_aside_for_another_daemon_its_record_names`
    finds a second rendezvous candidate under a long `TMPDIR`; the installer
    test `cursor_local_injects_path_arg` gets `/private/var` where it expects
    `/var`; and `cli_non_regular_inputs` cannot start its child processes
    (`EINVAL`), and CI's macOS job, which runs no codegraph-rs test, does not
    run it;
  - in explore: its test counts parse each Rust file's `#[cfg(test)]` modules
    with tree-sitter when explore runs, which the owner accepted for
    `v0.58.0` (OD-C109), and the next round records their line ranges at
    index time instead; the search terms of `c12a7b6a`, and keeping the
    Flow's own files in the file budget as the Flow grows; whether the
    camel-case name seeds (#1196) are narrowed by `lang:`, `path:` and
    `name:`, which they are not before or after this release; why explore of
    `createTypeChecker` on the TypeScript compiler's source renders
    `src/compiler/checker.ts` neither before nor after it; and the two
    differences of the one-symbol answer KNOWN_DIFFS.md records, colby's
    refusal of a ranked answer while auto-sync recovers (#1959) and its name
    tail function (OD-C124);
  - in search and symbol lookup: a query of filters alone whose `path:`
    matches nothing runs every source, as the 2026-12-10 entry's `N/A` row
    for `fieldFiltersCanMatch` says, and takes longer than it did before
    #440; a route whose path ends in `/` and one to three digits (`GET /404`)
    reads as an Erlang arity, so `codegraph_node`, callers and impact over
    MCP miss it, as colby does, where the CLI finds it; the CLI makes one more
    shared lookup when a qualified name misses; callers, callees, impact and
    the CLI take a bare name's first 50 full-text matches before keeping that
    name, where colby reads every definition of it; and over `serve --http`,
    where an older client sends each POST without a session, an OpenCode
    client reads the rewritten instructions but the plain tool descriptions
    (OD-C124);
  - in `status`, `files`, `implementations` and the viewer: the viewer's hint
    for an outdated index asks for `codegraph sync` even beside an uninit
    tombstone; in the default daemon mode, a `projectPath` naming an outdated
    index with a tombstone, or one an older version left half built, is
    answered after 8 s with daemon-unreachable, as before #446;
    `files --format package` is slower than the flat format on a large
    TypeScript project, to be profiled first; when the project config can no
    longer be read, `implementations` falls back to the default file-size cap,
    as line drift does, and may then read the bytes of a file the index holds
    only by its size stamp, so a `touch` changes whether that file is marked
    `[test]`; and the viewer orders a cycle's `modules` by UTF-8 bytes, where
    colby orders UTF-16 units (OD-C124);
  - in sync: at the rebuild threshold, when the changed half of the files is
    the cheap half, the whole rebuild of #454 is slower than syncing them file
    by file; and the line scans #463 left alone because they are not
    synthesis passes (a `.handlers` search per Go method, the `line_of` calls
    of the framework resolvers and two scans in `awaited.rs`), changed only if
    a profile shows a gain (OD-C124);
  - in `projectPath` and git worktrees, where each of these fails closed or
    answers as a released version does: a session started with `--path X`
    reads a relative `projectPath` against `X` when proxied and against its
    working folder when direct; in an HTTP session, and in a proxied one whose
    hello names no start folder, a relative path that names a file skips the
    file checks, so a relative link to `/etc/hosts` gets not-indexed and the
    server looks for `/etc/hosts/.codegraph`; a Windows drive-relative path in
    a proxied session reads against the daemon's folder on that drive (read
    from the code); and an NT path such as `\??\D:\proj` gets not-indexed.
    Also left there: a session started in a worktree keeps its default
    project and notice after the worktree gets its own index, until it
    restarts; with the daemon on, an explicit `projectPath` starts live
    services first, so a catch-up through a link to a folder it cannot read
    fails the call, and a refused nested repository's call starts its
    parent's services; the refusal of `link/..` names the folded folder; and
    KNOWN_DIFFS.md does not compare how colby's daemon reads a relative
    `projectPath` (OD-C124);
  - in the daemon: a cold default-mode session's first tool call sometimes
    answers that the index has an unexpected SQLite sidecar
    (`codegraph.db-wal`), on `v0.57.1` too, cause not found; and on Unix,
    descriptors a session inherits from its host without close-on-exec pass
    to the daemon it starts and stay open until that daemon exits, and the
    next round decides whether detaching closes them (OD-C124);
  - TypeScript `namespace` declarations, which get no node, so a member's
    qualified name leaves the namespace out and `Parser.parseSourceFile`
    finds nothing; an extraction question, checked against colby first
    (OD-C124);
  - in tests and CI: `clear_stale_lock_returns_true_when_missing` leaves an
    empty folder in the temporary directory on each run; on Windows the
    daemon library tests leave three `codegraph-v2-<hash>` files in
    `crates/codegraph-daemon/`, as a pipe name is a relative path (read from
    the code); the equivalence tests can leave `-wal` and `-shm` files beside
    the committed `colby.db` files under `reference/`, which then fail
    `ab_graph_diff` in that checkout; the Coverage job keeps failing when its
    runner runs out of disk space; `ui/package-lock.json` resolves its
    packages from a mirror registry and `npm ci` reports four vulnerabilities
    for it (two moderate, two high), both supply-chain questions for the
    owner; and the known flaky tests, which pass when run alone (OD-C124);
  - in the `v0.59.0` changes, findings of their pull-request reviews
    (OD-C163). A session started with `--path` on a folder with no index,
    when the automatic initialization a call waits for sees the client's
    roots and adopts one of them, answers
    that call with the unindexed-folder wording above the note that it adopted
    the root and builds no index. The call is still refused and no other
    project is opened; later calls get the usual refusal; and no test covers
    the case, which needs a roots exchange during the build wait (Q2-R2-1).
    The hand-rolled server, which serves a session started in a folder where
    no index may be built, such as the home folder, links only the default
    project's symbols to the viewer, as a probe shows, but no test covers that
    check, so removing it fails no test (Q6-R1-1). `CODEGRAPH_UI_BASE_URL` is
    refused with a control character, as
    [`mcp.md`](../mcp.md#node-ids-and-viewer-links) says, but accepted with a
    Unicode format character such as U+202E (right-to-left override) or
    U+200B (zero-width space); the operator who starts the server sets the
    value, not a client (Q6-R1-2). And `impact` of a name with several
    definitions keeps every definition's walk in memory until it writes the
    answer; only a constructed input makes that large, a real repository's
    peak memory differs by less than 1 MiB, and OD-C140 leaves a finding shown
    only on constructed input for the next round (Q6-R1-3);
  - in the tests, also by OD-C163: the `skill_install` tests' fixture leaves
    `CLAUDE_CONFIG_DIR` and `CODEX_HOME` as the caller set them, so a
    developer who exports either has the tests write into that real
    configuration, as before `v0.59.0` (Q7-R2-1); the macOS installer test
    `cursor_local_injects_path_arg` of the macOS item above still fails there,
    on the base as on the head of both platform runs the 2026-12-25 release
    entry records; and two load flakes that pass when run alone:
    `rmcp_pinned_path::a_session_proxied_to_the_shared_daemon_answers_only_for_its_project`,
    whose second session can find the shared daemon's pid record before its
    socket and then falls back to direct mode, so the test needs to wait for
    the socket, and `c_late_cli`'s
    `live_sync_stream::a_log_written_at_the_root_does_not_postpone_the_sync_of_an_edit`,
    where under heavy load a sync was logged after the edit but the index
    still held the old `src/app.ts` when the session ended;
  - Django's ORM dispatch (`_iterable_class`), which waits for a sync lane that
    reads it (KNOWN_DIFFS.md, W7-19b).
- **Upstream repository:** <https://github.com/colbymchenry/codegraph>.
- **Shipped in codegraph-rs `v0.52.0`, 2026-10-01:**
  - #286, which makes a full `sync` keep what `index` keeps;
  - #288, symlink following (#935, #770);
  - #289, the #1878 git fast path for pending status.

  This closes the two `v0.51.0` exceptions, #770 and #1829/#1878. See the
  dated entries below, including the `v0.52.0` release record.
- **Shipped in codegraph-rs `v0.52.1`, 2026-10-01:**
  - #291, the four port defects found by the retroactive review of the
    `v1.6.1` port PRs, with extraction version 18;
  - #292, the Rust 1.98.0 toolchain and MSRV.

  See the dated entries below, including the `v0.52.1` release record.
- **Shipped in codegraph-rs `v0.52.2`, 2026-10-02:** #295, five KEEP-RUST
  resolution divergences that fix the findings the retroactive review had kept
  at upstream behavior, with extraction version 19. See the dated entries
  below, including the `v0.52.2` release record.
- **Shipped in codegraph-rs `v0.53.0`, 2026-10-03:**
  - #298 and #300, the browser viewer (UI family phase 1) behind
    `CODEGRAPH_UI=1`, drawn to direction D with a light theme;
  - #303, which makes `sync` re-resolve every edge a same-named candidate's
    arrival, departure or in-place change can move, so it equals
    `index --force` again;
  - #280's dependency updates, with extraction version 20.

  See the dated entries below, including the `v0.53.0` release record.
- **Shipped in codegraph-rs `v0.53.1`, 2026-10-03:** #307, four KEEP-RUST
  resolution gates for Rust method calls whose receiver the extractor dropped,
  with extraction version 21. See the dated entries below, including the
  `v0.53.1` release record.
- **Shipped in codegraph-rs `v0.53.2`, 2026-10-03:** #310, mimalloc as the
  global allocator of the static musl Linux builds. It is a release-build fix,
  not an upstream port, and changes no graph output. See the dated entries
  below, including the `v0.53.2` release record.
- **Shipped in codegraph-rs `v0.53.3`, 2026-10-03:** #314. The kind column of
  `search`, `callers`, `callees` and `impact` is padded the way upstream pads
  it, and the store tests' lock probes use their caller's bound. It is a parity
  fix, not an upstream port, and changes no graph or JSON output. See the dated
  entries below, including the `v0.53.3` release record.
- **UI family, phase 1 (browser viewer):** started after the owner selected the
  Penpot direction D design on 2026-10-02. The viewer, the `codegraph-ui`
  server over upstream `v1.6.1`'s `ui/` frontend, is ported, restyled to
  direction D with a light theme, and shipped in `v0.53.0` behind
  `CODEGRAPH_UI=1`, as upstream gates it; see the 2026-10-02 and 2026-10-03
  viewer entries below. codegraph-rs `v0.59.0` ships the viewer without that
  gate (#473), a KEEP-RUST divergence (OD-C162): `codegraph ui` runs and
  `--help` lists it whatever `CODEGRAPH_UI` holds. Upstream still gates its
  viewer: `src/bin/viewer-gate.ts` on its `main` at `e0a0db7b` (read
  2026-12-25) refuses the command unless `CODEGRAPH_UI=1` is set, unchanged
  since `2c4d4eb9` (#2089); see the 2026-12-24 viewer-gate entry below. The
  graph-semantic families F1–F12 that shipped beside it (framework navigation
  edges and routers, the synthesis layer and its schema, cross-tier channels,
  server route naming, the explore Flow, the React Native bridge) were deferred
  then, scheduled as phases 2–4: F10/F11 first, then F1–F6 with Screens and
  Steps, then F7–F9 and F12. The 2026-10-10 program planned all of them for
  `v0.55.0`; on 2026-10-16 the owner moved them, with the rest of W7, to the
  follow-up pull request. `v0.55.0` landed from them only `950686de`'s test-file
  classifier and `b1f40c57`'s `e2e/` test path (one predicate with the
  resolver's), and the route roots its routes list reads. The rest landed in
  #338 (shipped in `v0.56.0`), with the viewer's Steps, Screens and branch
  conditions.

The Rust product and upstream release versions are independent. This Current
alignment block is the only place that states release parity; dated log entries
below remain immutable historical evidence.

> **1.6.1 → 1.6.2 sync: COMPLETE** (codegraph-rs `v0.54.0` → `v0.55.0`).
> Every portable, in-scope behavior of the audited range — the `v1.6.2`
> release and the 88 `main` commits after it, through `b635dd46` — landed in
> #322, except the exceptions below, and the official `v0.55.0` binaries passed
> the black-box acceptance in the 2026-10-22 release entry below. The explicit
> exceptions are:
>
> - **COBOL is OWNER-EXCLUDED** (2026-10-10): the extraction (#1161), the CICS
>   resolver, #2272 and #2358. crates.io's `tree-sitter-cobol` is a placeholder,
>   and the grammar manifest forbids vendoring a grammar.
> - **G16 and G17 are OWNER-EXCLUDED** (2026-10-12): two older C/C++
>   extraction gaps found while porting #2446 and only recorded. A variable at
>   namespace scope, and a struct or union defined inside a function body, get
>   no node.
> - **Refusing a schema newer than the binary (OD-19) is PLANNED (follow-up
>   PR)**, with the design constraints the audit records. It landed in #338
>   and shipped in `v0.56.0`.
> - **The rows under W7, W8 and W9 are PLANNED (follow-up PR)** (2026-10-16):
>   the UI family F1–F12 with the synthesis stage and the framework resolvers,
>   VB.NET, `codegraph context`, #1617 and the 26 v1.5.0 performance
>   strategies. They landed in #338 and shipped in `v0.56.0`, except VB.NET,
>   `OWNER-EXCLUDED` after its trial; W9-00 decides the 26 strategies
>   in [`V1_5_PERF_DISPOSITIONS_2026-11-26.md`](V1_5_PERF_DISPOSITIONS_2026-11-26.md).
> - **KEEP-RUST divergences** are recorded row by row in the audit. Three of
>   them add behavior upstream does not have: property type references for
>   Kotlin and PHP, C# extension methods reached from an outside receiver
>   type, and C/C++ alias signatures.
> - The `1.6.0 → 1.6.1` and older caveats below carry forward unchanged.

> **1.6.0 → 1.6.1 sync: COMPLETE** (codegraph-rs `v0.50.3` → `v0.51.0`).
> Every audited portable, in-scope behavior landed in six porting PRs (#275,
> #277–#279, #281, #282) on the #271 engineering baseline, and the official
> `v0.51.0` binaries passed the release smoke in the 2026-10-01 CLOSEOUT entry
> below. The explicit exceptions are:
>
> - **The UI family is DEFERRED** — the viewer and F1–F12, by owner decision
>   (2026-10-01); see Current alignment above and the audit's re-triage table.
> - **#770 symlinked-directory watching was DEFERRED at `v0.51.0`**: the scan
>   did not follow symlinks, so a watcher that did would have watched what was
>   never indexed. It landed afterwards in #288, together with the #935 scan
>   port; see the 2026-10-01 symlink entry below.
> - **#1829 / #1878 git-stamped pending status was a full inventory at
>   `v0.51.0`**, with the fast path deferred pending a measurement. The fast
>   path landed afterwards in #289; see the 2026-10-01 pending-status entry below.
> - **KEEP-RUST divergences** are recorded row by row in the audit — among them
>   a parameter-pack constructor declines its overload set (upstream admits it
>   unbounded), a self-closing `<sqlMap/>` is never a statement-map root, and a
>   `this.a.b.m()` chain keeps its last segment. Three more came out of the
>   retroactive review, in #291: a store initializer's own calls stay with the
>   store, an explicit `export default NAME` binding beats an exported
>   component, and a trim note never claims that gap markers name every elided
>   symbol. See the 2026-10-01 retroactive-review entry below. Five more, in
>   #295, fix the findings that review had kept at upstream behavior: Zustand
>   provenance for every store-action form, no unique-name guess for an
>   unknowable receiver, three-valued whole `#if` expressions, whole-file
>   include guards only, and literal paren constructions past
>   `initializer_list` overloads. See the 2026-10-02 entry.
> - The `1.5.0 → 1.6.0` and older caveats below carry forward unchanged.

> **1.5.0 → 1.6.0 sync: COMPLETE** (codegraph-rs `v0.48.2` → `v0.50.1`).
> Every audited portable, in-scope behavior landed across the four waves, and
> the final official binary passed the release smoke described in the
> 2026-08-31 CLOSEOUT entry below. The explicit exceptions are:
>
> - **`codegraph context` remains DEFERRED** — the deterministic context engine
>   already exists as `explore`; no external compatibility requirement has
>   justified a second public output contract.
> - **#1617 custom Lua module loaders remain DEFERRED** — this is
>   project-specific configurable synthesis and still lacks a real target
>   project plus deterministic path/root contract.
> - The older `1.4.1 → 1.5.0` and `1.2.0 → 1.4.1` caveats below carry forward
>   unchanged.

> **1.4.1 → 1.5.0 sync: COMPLETE** (codegraph-rs `v0.42.1` → `v0.42.4`). Every
> portable, in-scope behavior in that range has landed (see the 2026-08-02
> CLOSEOUT entry below). Tracked parity is `1.5.0` with the following recorded
> caveats — this is "faithful to 1.5.0 for all portable in-scope behavior, with
> these explicit exceptions," not byte-for-byte everything:
>
> - **26 DEFER items remain deferred** — 19 resolution/store/synthesis perf
>   strategies plus 7 sync/WAL scheduling strategies, all tuned to upstream's Node
>   / `node:sqlite` runtime (pool sizing, cgroup cache credit, macOS `vm_stat`
>   budgets). They are byte-identical to graph output, so not parity blockers;
>   re-derive each from a Rust profile before porting rather than transcribing
>   upstream's constants. **`2adc7f6`** (WAL truncate only at parked barriers)
>   flips from a perf item to a CORRECTNESS item the moment timer-triggered
>   truncation is adopted here.
> - **`0682137` is N/A (packaging-rooted)** — we ship a native `codegraph.exe`,
>   never a `.cmd` shim, so writing `codegraph.cmd` would name a nonexistent file.
> - **Both formerly-open triaged issues have SHIPPED** — **#1495** Kotlin callable
>   signatures in `v0.42.6` (a documented DIVERGENCE from upstream, not a port), and
>   **#1482 / #1482b** TS export-alias resolution plus `.js`→`.ts` specifier
>   substitution in `v0.42.8`. Both are golden-affecting and carry new fixtures; see
>   the 2026-08-04 entry.
> - The `1.2.0 → 1.4.1` caveats below all still hold and carry forward unchanged.

> **1.2.0 → 1.4.1 sync: COMPLETE.** Every portable, in-scope behavior in that
> range has landed (see the 2026-07-17 CLOSEOUT entry below). Tracked parity is
> `1.4.1` with the following recorded caveats — this is "faithful to 1.4.1 for
> all portable in-scope behavior, with these explicit exceptions," not
> byte-for-byte everything:
> - **Framework-resolution bridges deferred per-language** — ArkUI dispatch
>   (ArkTS), Nix module-system synthesis, Terraform module-boundary wiring,
>   Erlang OTP behaviour/gen_server/spawn-MFA bridging, CFML
>   `<cfscript>`-in-tag/cfquery/receiver-type resolution. The port keeps its
>   single concrete `FrameworkResolver` (`GodotResolver`); extraction for all
>   these languages is fully ported.
> - **COBOL and VB.NET permanently deferred** — no usable `tree-sitter-cobol`
>   crate on crates.io (name-squat stub) and no `tree-sitter-vbnet`/`-vb`
>   equivalent at all; adding either would require vendoring a git grammar,
>   which violates this project's no-vendored-grammar invariant.
> - **Prompt-hook telemetry excluded by policy** — the confidence-gate mechanics
>   (#1126/#1136/#1138/#1144-1146) landed; all telemetry/usage-counter code was
>   deliberately not ported (this project has no tracking pipeline).
> - **TS/Node-only items are N/A** — event-loop yield points, npm/bundled-Node
>   lifecycle steps, and other TypeScript-runtime-specific fixes have no Rust
>   analogue and were recorded, not ported.

> Note: the two version numbers are independent. This line is the _only_ place
> that records colby parity — do not infer it from `Cargo.toml`.

## Sync log

### 2026-12-25 — `v0.59.0` RELEASED: the 2026-12-24 and 2026-12-25 changes shipped

Release-please PR [#472](https://github.com/sunerpy/codegraph-rust/pull/472)
merged as `34be5a30aa13b83013288be596ba1e9b98c25ec7` at 2026-12-25T12:51:43Z
UTC, and tag `v0.59.0` was cut at that exact commit.

- The merge has the tree of the PR's head `1d33a9ba`, `5268ae55…`.
- Release-please built its release commit `1d33a9ba` on `e942c6ab` (#473),
  the last change before the release, and it changes only the five release
  files (`Cargo.toml`, `Cargo.lock`, `.release-please-manifest.json`,
  `.github/scaffold.json` and the changelog). The head's CI run
  [`51758250783`](https://github.com/sunerpy/codegraph-rust/actions/runs/51758250783)
  waited for the owner to approve it, as a run for a bot's push does, and its
  second attempt passed the required `CI Success`; its Coverage job, which is
  informational, failed when the runner ran out of disk space. The PR was
  approved for the code owner (OD-C165) and squash-merged at its head after
  the Codex goal gate over the eight changes passed in its second round.
- Since `v0.58.0` the range holds the features #470, #473 and #478, the fixes
  #471, #474, #476 and #477, the breaking fix #475 and the release record
  #467, each merged as one squash commit. #475 is the changelog's breaking
  change: a server started with `--path` answers a `projectPath` only when it
  names that session's project, and a call naming another project gets an
  `isError` result ([`mcp.md`](../mcp.md#a-server-started-with---path)).
- What the entries between this one and the 2026-12-21 entries below record
  as on the branch and unreleased shipped here. None is an upstream port. The
  extraction version stays 24 and the schema 10, and nothing under
  `reference/` changed since `v0.58.0`.

Release workflow run
[`51787930632`](https://github.com/sunerpy/codegraph-rust/actions/runs/51787930632)
passed all twelve jobs on its first attempt.

- The push of the release commit triggered it. Its CI gate passed over main CI
  run
  [`51787930718`](https://github.com/sunerpy/codegraph-rust/actions/runs/51787930718),
  whose required `CI Success` passed; its Coverage job, which is
  informational, failed when the runner ran out of disk space.
- The release was published at 2026-12-25T13:28:08Z UTC.
- The official `codegraph-0.59.0-x86_64-unknown-linux-musl.tar.gz` digest is
  `d2e227902f37fe8ac712e32553b71f679efd35b7b53ef17672f524b2ecfab57a`. Its
  `codegraph` binary hashes to
  `366a462b98907679acb1490129526d56574aec1d8c5e551bef084c51c25381e1`, and the
  release's `SHA256SUMS` to
  `b0ed6d2159819f3d718af5762782c25bdb9866f211b77abc18fe48d5588c095e`.

Checks of the downloaded release:

- **Artifacts.** The release is not a draft or a prerelease, and its assets
  are the six archives and `SHA256SUMS`. `SHA256SUMS` and `gh attestation
  verify` passed for all six archives; each archive has one attestation, SLSA
  provenance v1 signed by `release.yml` on `main`, which names attempt 1 of
  run `51787930632` and the tag commit. The binary reports `codegraph 0.59.0`,
  and its `.comment` section names rustc 1.98.0.
- **The viewer without its gate (#473).** With `CODEGRAPH_UI` unset, the
  binary's `ui --help` exits 0 and its `--help` lists `ui`.
- **Not run.** No black-box script like the `v0.58.0` one checked the
  downloaded binary's upgrade path or each change. The changes' own tests ran
  in CI and in the two platform runs below.

CI's macOS job runs only the symlink, event-loss, daemon and script-fixture
tests, so two platform runs on GitHub's runners compared a head with
`7d5423ef` (main before the first of these changes):

- `perf/qf-pin-mac-1`, run
  [`51708186587`](https://github.com/sunerpy/codegraph-rust/actions/runs/51708186587),
  on main at `2aceb68a` (#470, #471, #475 and #474), on `macos-15`: no new
  failure. The one failure, the installer test `cursor_local_injects_path_arg`,
  fails on the base too.
- `perf/qf-final-1`, run
  [`51763122975`](https://github.com/sunerpy/codegraph-rust/actions/runs/51763122975),
  on `e942c6ab` with the tests of all eight changes, on `macos-15` and
  `windows-2025`: no new failure. On Windows neither side failed a test. On
  macOS both sides failed `cursor_local_injects_path_arg`, and the base alone
  failed the known watcher flake
  `a_file_arriving_under_a_slashed_ignore_dirs_entry_syncs_live`, in the base
  watch job that got a macOS runner only in attempt 7.
- Both branches were deleted after their runs.

### 2026-12-24 — The viewer shipped without upstream's gate, a KEEP-RUST divergence: `codegraph ui` runs without `CODEGRAPH_UI=1`

The 2026-10-02 entry ported upstream's viewer gate with the viewer: `ui`,
`web`, `help ui` and `ui --help` were refused before any startup work unless
`CODEGRAPH_UI=1` was set, and the command was left out of `--help`. Upstream
still gates its viewer. The port now ships it: the gate is removed, the
command is listed in `--help` (the shell completions listed it already), and
`CODEGRAPH_UI` is ignored, by the owner's decision OD-C162 (the `v0.59.0`
plan). The 2026-10-02 entry stays as recorded.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `codegraph ui` / `web` viewer gate (`src/bin/viewer-gate.ts`) | **KEEP-RUST** divergence (OD-C162); was PORT in the 2026-10-02 entry | upstream `main` at `decc07ca` (read 2026-12-24) still has `src/bin/viewer-gate.ts`, last changed in `2c4d4eb9` (#2089): "Until it launches, both spellings are refused before any startup work unless `CODEGRAPH_UI=1` is set" | `viewer_gate.rs` and the check before argument parsing are removed; `cli_main` parses with `Cli::parse()` and the `ui` subcommand is no longer hidden (`crates/codegraph-cli/src/main.rs`) | public CLI contract: `ui`, `web`, `help ui` and `ui --help` run with `CODEGRAPH_UI` unset, `0` or `1` alike, and `--help` lists the command ([`ui.md`](../ui.md#differences-from-upstream)); no graph, schema or extraction-version change; MCP goldens unchanged | `the_viewer_runs_without_codegraph_ui_and_ignores_it` in `crates/codegraph-cli/tests/cli_ui.rs`; `completions_list_the_viewer` in `crates/codegraph-cli/tests/completions.rs` |

### 2026-12-25 — MCP answers name the node id of a same-named symbol and link to the viewer, a KEEP-RUST addition

When two symbols shared a name, an MCP answer wrote both lines alike, and an
agent had no handle to pass to `codegraph_node` for one of them. By the
owner's decision OD-C152 an answer now names the node id of such a symbol,
`CODEGRAPH_MCP_NODE_IDS` turns the ids off or on every line, and with
`CODEGRAPH_UI_BASE_URL` set an answer about the session's default project
links its symbols to the viewer. Nothing of upstream's is ported or changed
here, explore answers are as before, and the CLI's answers are as before.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| A symbol line's node id and viewer link | **KEEP-RUST** addition (OD-C152) | `formatSearchResults`, `formatNodeListEntry` and `formatImpact` in `src/mcp/tools.ts` @ `1e09f1e9` (`:9614-9628`, `:9648-9658`, `:9686-9715`) write a symbol's name, kind and location, never its id or a link | `SymbolMarks`, `symbol_marks`, `read_names_more_than_once`, `viewer_link` and `AnswerOptions` (`crates/codegraph-mcp/src/engine.rs`); `names_of_several_nodes` (`crates/codegraph-store/src/queries.rs`); `NodeIds`, `node_ids`, `viewer_base` and `answer_options` (`crates/codegraph-mcp/src/mcp_env.rs`); `about_default_project` (`crates/codegraph-mcp/src/roots.rs`); `call_tool` and `answer_tool_call` (`rmcp_handler.rs`), `handle_tools_call` and `answer_tool_call` (`server.rs`) | a search, callers, callees, node or impact line of a same-named symbol over MCP is longer by its id, and by a link when the variable is set; two new environment variables ([`mcp.md`](../mcp.md#node-ids-and-viewer-links), [`cli.md`](../cli.md#environment-variable-reference), [`ui.md`](../ui.md#links-from-mcp-answers)); codegraph-mcp depends on `percent-encoding` 2.3, already in `Cargo.lock`; CLI output, explore answers, tool schemas, MCP goldens, graph, schema and extraction version unchanged ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#node-ids)) | the node-id cases of `crates/codegraph-mcp/tests/golden_mcp.rs`, among them `a_multi_definition_node_answer_that_fits_every_cap_reads_as_before_with_ids`; `crates/codegraph-cli/tests/mcp_node_ids.rs`; `a_same_named_symbol_answer_names_no_id_and_links_nothing` in `crates/codegraph-cli/tests/cli_engine_answers.rs`; the `node_ids_` tests of `engine.rs` and `mcp_env.rs`; the `names_of_several_nodes_` tests of `crates/codegraph-store/src/queries.rs` |

### 2026-12-25 — Git's work tree must be the project's folder before its state is used

Not an upstream port: a Rust-only follow-up to the git hardening below. The
pending-status fast path read the prefix and the work-tree root from `git
rev-parse` with `str::lines`, and git prints paths exactly as the folders are
named. A line break in the name of a folder above the project shifted the
fields, and a work tree whose name ends in a carriage return lost it, so the
attributes checks looked in other folders and a full `index` or `sync`, and
`status`, ran `git status` with the clean filter an attributes file there
marks. `Repo::read` (`crates/codegraph-watch/src/git_pending.rs`) now splits
the output at `\n` alone and needs exactly the five fields asked for
(`rev_parse_fields`), and the work tree and prefix git reports must be the
project's folder by physical identity (`names_root`, with
`codegraph_core::index_paths::physical_identity_of`), which also turns a
`core.worktree` naming another folder away. Otherwise no record is made, the
fast path declines and the full inventory answers
([`cli.md`](../cli.md#full-subcommand-table)). There is no graph or schema
change.

Upstream @ `6b9839fe` has no git-status fast path of this shape to compare.

The tests are `crates/codegraph-watch/tests/git_hardening.rs` (three and
four line breaks in a folder above the project with the attributes file on
disk or only in git's index, a work tree named with a closing carriage
return holding an ignored attributes file with the project at its root and
in a folder, a `core.worktree` elsewhere, and controls with plain names and
a project reached through a link), the `rev_parse_fields` and `names_root`
unit tests in `git_pending.rs`, and
`init_and_status_never_run_a_clean_filter_when_folder_names_break_the_lines_git_prints`
in `crates/codegraph-cli/tests/c_late_cli/git_hardening.rs`. The source guard
`git_hardening_guard.rs` now looks for `Command::new(` in code with comments
and strings blanked, so a URL before a git start on the same line no longer
hides it, and for `"git"` and `git_program` outside comments, so a name in a
trailing comment no longer makes another program's start count. It reads a
raw C string (`cr"…"`) as the raw string it is.

### 2026-12-25 — MCP answers held to 45,000 bytes with their notices, a KEEP-RUST difference

As read from the source of Zuno 0.162.1, with the models of its built-in
catalog Zuno keeps about 48,000 bytes of a tool answer and cuts a longer one in
the middle; Codex CLI shares that code. The port's MCP answers kept 50,000
bytes before the notices put in front of them, and a file read had no byte
limit. By the owner's decision OD-C153 every MCP tool answer but
`codegraph_export` now holds at most 45,000 bytes, notices included,
`CODEGRAPH_MCP_MAX_OUTPUT_BYTES` sets another limit, and file mode over MCP
stops at a whole line. Nothing of upstream's is ported or changed here, and the
CLI's answers are as before.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `truncateOutput` and the file view's budget | **KEEP-RUST** difference (OD-C153) | `MAX_OUTPUT_LENGTH` (15,000 UTF-16 code units) and `truncateOutput` in `src/mcp/tools.ts` @ `1e09f1e9` `:173` and `:9602-9609`, applied before `withStalenessNotice` (`:3200`) puts the notice in front; the file view's `CHAR_BUDGET` (38,000, `:8984`) shows a range's first line whatever its length | `AnswerOptions`, `cap_answer`, `truncate_to` and `file_page_end` (`crates/codegraph-mcp/src/engine.rs`); `output_cap` (`crates/codegraph-mcp/src/mcp_env.rs`); `call_tool` and `answer_tool_call` (`rmcp_handler.rs`), `handle_tools_call` and `answer_tool_call` (`server.rs`); `tool_error_call_result` (`rmcp_handler.rs`), which the daemon proxy answers its own `--path` refusals with (`crates/codegraph-daemon/src/proxy.rs`); `AnswerOptions::CLI` in `cmd_node`, `cmd_explore` and the prompt hook (`crates/codegraph-cli/src/main.rs`) | an MCP answer past 45,000 bytes keeps about a tenth less than before, and a file read over MCP shows fewer lines a page; one new environment variable ([`mcp.md`](../mcp.md#tool-usage-notes), [`cli.md`](../cli.md#environment-variable-reference)); CLI output, tool schemas, MCP goldens, graph, schema and extraction version unchanged ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#answer-cap)) | the answer-cap cases of `crates/codegraph-mcp/tests/golden_mcp.rs`; `crates/codegraph-cli/tests/mcp_output_cap.rs`; `crates/codegraph-cli/tests/cli_engine_answers.rs`; the `mcp_env.rs` tests and the `cap_answer` cases of `engine.rs`; `a_pinned_proxys_own_refusal_is_held_to_the_answer_cap` in `crates/codegraph-daemon/src/proxy.rs` |

### 2026-12-24 — A `--path` server answers only for its project, a KEEP-RUST addition

Upstream opens any indexed project a `projectPath` names, whatever `--path`
the server was started with. The port now refuses a `projectPath` naming
another project on a server started with `--path`, by the owner's decision
OD-C150. Nothing of upstream's is ported or changed here; servers started
without `--path` behave as upstream's do.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `--path` and an explicit `projectPath` | **KEEP-RUST** addition (OD-C150) | `getCodeGraph` in `src/mcp/tools.ts` @ `494b061c`: with a `projectPath` it refuses only a sensitive folder (`validateProjectPath`), then walks up to the nearest index and opens it, whatever the session's default project | `Pin`, `pin_refusal`, `pin_admits`, `pin_anchor` (`crates/codegraph-mcp/src/roots.rs`); `pinned_by_path` and the checks in `call_tool` (`rmcp_handler.rs`) and `handle_tools_call` (`server.rs`); the client hello's `pinned` field (`crates/codegraph-daemon/src/session.rs`) and the proxy's check (`run_proxy_from`, `crates/codegraph-daemon/src/proxy.rs`); the pin passed through `cmd_serve` and `cmd_serve_http` (`crates/codegraph-cli/src/main.rs`) | breaking for a `--path` server asked about another project: the call is an `isError` result naming the server's project ([`mcp.md`](../mcp.md#a-server-started-with---path)); a pinned server lists `projectPath` as optional; the daemon protocol version is unchanged (the hello field is optional); tool schemas, MCP goldens, graph, schema and extraction version unchanged ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#--path-pins-the-project)) | `crates/codegraph-cli/tests/rmcp_pinned_path.rs`; the `pin_tests` of `roots.rs`; the pinned-handler tests of `rmcp_handler.rs` and `server.rs`; the hello and proxy tests of `proxy.rs`; `serve_mcp_with_path_refuses_an_absolute_project_path_outside_its_project` in `rmcp_serve_direct.rs` |

### 2026-12-24 — Git runs no program the indexed repository configures

Not an upstream port: a Rust-only hardening of every git CodeGraph starts.
A repository's own configuration can name programs for git to run: an
fsmonitor hook, which every command that reads the index starts; a clean or
process filter, which `git status` runs for each marked file whose stat
changed, a submodule's included; and, in a partial clone, the upload-pack
program of the fetch git starts for an object it lacks. CodeGraph runs git in
the projects it indexes, a repository just unpacked from an archive among
them. `codegraph_watch::git_command` is now the one way it starts git: `-c
core.fsmonitor=` (empty, as git 2.34 runs the value `false` as a hook),
`--no-optional-locks`, `GIT_NO_LAZY_FETCH=1` (git 2.45 and later),
`GIT_TERMINAL_PROMPT=0`, a null stdin, and none of the caller's pathspec or
attribute-source variables (`GIT_LITERAL_PATHSPECS` would hide every
attributes file from the checks below, `GIT_ATTR_SOURCE` is `attr.tree` by
another name); the fast path's diff adds `--no-ext-diff --no-textconv`. As no switch turns a filter off, and older git
fetches regardless, a full `index` or `sync` runs no `git status` and leaves
no record in a partial clone or wherever a gitattributes source may apply
(`attr.tree`, an ignored `.gitattributes` beside a tracked file, and one that
git's index holds though the work tree lacks it, in a folder above a subfolder
project too, now count),
records a repository with submodules without it, and the fast path declines
in all three, reading no object in a partial clone
([`cli.md`](../cli.md#full-subcommand-table)). There is no graph or schema change. It is on
the branch and unreleased.

Upstream @ `6b9839fe` starts git with no such switch at
`src/sync/git-hooks.ts:56`, `:75` and `:106`, `src/sync/worktree.ts:34` and
`:60`, `src/directory.ts:982`, `src/ui-server/api/trails.ts:469`, and
`src/extraction/index.ts:586-617`, `:1479`, `:1844` and `:1874`.

The tests are `crates/codegraph-watch/tests/git_hardening.rs` (an fsmonitor
hook, clean filters from a committed, an ignored and an `attr.tree`
attributes source, a submodule's clean filter, a partial clone with and
without `GIT_NO_LAZY_FETCH`, a submodule added during a build, an ignored
attributes file with nothing tracked beside it that keeps the fast path, and
on Linux the switches of every git call),
`an_ignored_attributes_file_in_a_folder_named_in_no_utf8_declines` in
`git_pending_fast_path.rs`, the static guard `git_hardening_guard.rs`, and
`crates/codegraph-cli/tests/c_late_cli/git_hardening.rs` for `init`, `status`
and `init --local-only` with an fsmonitor hook, and `init` and `status` with a
clean filter an index-only `.gitattributes` names, with and without
`GIT_LITERAL_PATHSPECS=1` in the caller's environment.

### 2026-12-24 — The viewer served to other machines, a KEEP-RUST addition: `codegraph ui --host`, `--allowed-host`, `--frame-ancestors`, `--auth` and `--open`

Upstream binds its viewer to `127.0.0.1` and nothing else, on purpose. The
port keeps that default and adds flags that serve the viewer further, behind a
token, by the owner's decision OD-C151. Nothing of upstream's is ported or
changed here.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `codegraph ui` beyond loopback | **KEEP-RUST** addition (OD-C151) | `LOOPBACK_ADDRESS` in `src/ui-server/constants.ts` @ `0196c2e5`: "The only interface the server ever binds. Not configurable, on purpose: this process serves the user's source code, and a `--host` flag is one typo away from publishing it to the local network."; upstream's viewer has no token | `NetworkPolicy`, `Auth`, `default_auth` and `viewer_urls` (`crates/codegraph-ui/src/lib.rs`); `parse_host`, `parse_allowed_host`, `parse_frame_ancestor`, `HostPolicy`, `host_allowed`, `origin_allowed` and `tokens_match` (`crates/codegraph-ui/src/security.rs`); `Policy`, `check_token` and `bind_on` (`crates/codegraph-ui/src/server.rs`); `ui_network`, `ui_access` and `cmd_ui` (`crates/codegraph-cli/src/main.rs`) | new `codegraph ui` flags; with none of them the viewer and its output are as before; off loopback, or on loopback with an `--allowed-host` or a frame source other than `'none'`, every request needs the token the printed URL carries, which the browser trades for an HttpOnly cookie; `--auth none` needs none and is read-only ([`ui.md`](../ui.md#serving-to-other-machines)); no graph, schema or extraction-version change; MCP goldens unchanged | `crates/codegraph-ui/tests/remote.rs`; the `security.rs`, `lib.rs` and `server.rs` unit tests of `codegraph-ui`; the cases under "serving other machines" in `crates/codegraph-cli/tests/cli_ui.rs` |

### 2026-12-21 — The C-late rows with no ledger disposition recorded: eight `DEFER`, `17395382` KEEP-RUST, `6500a378` for B, `b95b3168` N/A and the launcher half of `1040d09f` ALREADY-HAVE

The v1.6.4 audit routed 41 rows to C-late, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). Ten of them, none
ported this round, had no disposition in this ledger when `v0.58.0` shipped;
the audit file holds their rows. This entry records them, and two rows of the
2026-10-22 audit that C-late also held, B 65 and the rest of B 105
([`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md)), by the
owner's decisions OD-C69, OD-C124 and OD-C127. The audit rows stay as
recorded, and no code changes.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `61e16218` (#3113, row 159) nine installer agents | **DEFER** (OD-C69) | the installer gains IBM Bob, Factory Droid, Windsurf, Qwen Code, DeepSeek Harness, Grok Build, Kimi Code, the Qoder CLI and Pi, each writing the agent's documented MCP config, and three of them also the instructions block | none of the nine is a target (`crates/codegraph-cli/src/installer/types.rs`), and the port's `qoder` is the Qoder IDE, not the Qoder CLI; each agent's config format needs checking, and a port reuses the shared writes of #407 and #409 | new `install` targets | — |
| `6e4fd767` (#3284, row 302) the prompt hook asks the daemon | **DEFER** (OD-C69) | for a prompt that gets the full explore, colby's Claude Code prompt hook asks the project's running daemon (`codegraph/promptExplore`), and explores in its own process only when no daemon answers | `cmd_prompt_hook` (`crates/codegraph-cli/src/main.rs`) opens the engine and explores in its own process, connecting to no daemon; the proof of the daemon's identity that such a path needs shipped in `v0.56.3` (#366); a port waits for a timing that shows the in-process hook slow on a large project, as the audit row says | none | — |
| `5a8f6729` (row 303) the daemon's busy answer | **DEFER** with `6e4fd767` (OD-C69) | the daemon starts the hook's explore at once or answers `{busy: true}`, and the hook then explores itself | builds on the hook-daemon path the port does not have; no query pool and no `promptExplore` handler | none | — |
| `d8338275` (#2840, row 35) a member name no node bears | **DEFER** until after B | (perf) a JS/TS method call whose member name no node bears skips receiver typing and the class strategies; colby's graph is byte-identical | `match_method_call` (`crates/codegraph-resolve/src/name_matcher.rs`) infers the receiver before anything checks the member name; B changes the same matcher, so the change and its A/B wait for B | none | — |
| `0174f804` (row 71) one local-binding answer per match | **DEFER** until after B | (perf) the exact-name matcher reads a bare JS/TS call's local-binding answer once per match, not once per cross-file candidate; byte-identical | the cross-file candidate filter calls `is_locally_bound_js_name` for every candidate (`name_matcher.rs`); the same matcher waits for B | none | — |
| `fc7dd0d9` (#3149, row 181) binding-check prefilters | **DEFER** until after B | (perf) JS binding checks build or run their per-name patterns only where a mention could declare the name or be a parameter, a non-JS reference skips the JS-local check, and the Python binding reader skips its import pattern on a statement without `import`; byte-identical | the port has two of the four prefilters; `binds_at_sites` (`name_matcher.rs`) and `line_bindings` (`crates/codegraph-resolve/src/python_globals.rs`) lack the other two; the same matcher waits for B | none | — |
| `f76b4688` (#3147, row 179) comment strippers without character arrays | **DEFER** | (perf) the strippers keep the blanked ranges and copy the text between them by slice; output byte-identical | the Erlang, Python, Ruby, PHP, Go and Rust strippers (`crates/codegraph-resolve/src/strip_comments.rs`) still collect a `Vec<char>`; a byte rewrite lands only after a profile on a Python, PHP or Go corpus meets the [adoption verdict](../benchmark.md#adoption-verdict), which this round did not run | none | — |
| `17395382` (row 154) a held synthesis rebuild | **KEEP-RUST** (OD-C69) | `CODEGRAPH_SYNTH_MIN_INTERVAL_MS` (opt-in) puts off a live sync's whole-graph rebuild of the synthesized edges within that interval of the last one | a sync reruns only the synthesis passes whose recorded inputs changed, at once since #456 (the 2026-12-14 entry); a held rebuild would leave the synthesized edges behind the code until it ran, so a sync would not equal a fresh index (hard invariant 1 of [`AGENTS.md`](../../AGENTS.md)) | none | — |
| `6500a378` (#2843, row 34) a warning for a CFML block that fails to parse | **DEFER** for B | a `<cfquery>` or `<cfscript>` block that fails to parse records one `partial_parse` warning naming the block and its line, instead of the whole-file warning | the port never flags the file (colby's third case passes) and records no warning for the block; the warning would change `files.errors`, which the canonical comparison covers, so B takes it with its extraction changes | `files.errors` and `codegraph files --json` | — |
| `5526e33d` (row 133) a framework change before a sync | **DEFER** | a full index stamps the detected framework set, and `status` compares it with the set detected now, so a framework added or dropped through `package.json` alone is reported with a re-index recommendation | a sync already re-detects frameworks when a control input changes and re-extracts every file when the set moves, which colby does not; what is missing is `status` before that sync, whose pending changes count indexed files only; not researched this round | `status` output | — |
| `b95b3168` (#1965, the 2026-10-22 audit's B 65) git sync hooks per project | **N/A** (OD-C127) | each git sync hook block names its project root, one block per root, right after the shebang; a hook in another language is left alone | the port installs no git hook: `install_git_sync_hooks` (`crates/codegraph-watch/src/git.rs`) has no caller outside its own tests and the crate's re-export, and `init`, `uninit` and `install` add none, so the hook #1965 fixes does not exist here; the unused functions stay, and if the port adds git hooks, for example as a WSL2 fallback, #1965 comes with them | none | — |
| `1040d09f` (#2795, B 105) the launcher's wait | **ALREADY-HAVE** (OD-C127) | a launcher waiting for a daemon it spawned polls on a wall-clock budget, each probe's hello wait capped by what is left, then serves in-process | a launcher that spawned a daemon polls for its socket on a 400 ms wall-clock deadline (`poll_for_daemon_socket`, `crates/codegraph-cli/src/main.rs`) and reads one hello, which `read_daemon_hello` bounds at 2 s and 4,097 bytes on every platform (the hello half, the 2026-12-02 entry); `serve_after_replacement` serves in-process when no daemon attaches | none | `a_hello_that_never_ends_is_given_up_within_its_deadline` in `session::hello_bound_tests` and in `c_early_daemon/daemon_identity.rs`, both `ok` in the Windows Tests job [`155940040984`](https://github.com/sunerpy/codegraph-rust/actions/runs/50538247657/job/155940040984) of main CI run `50538247657` at `f6302a4f` |

W7-19e, a sync that keeps a routes file's unchanged route nodes, references
and edges instead of rewriting them all, is not done (OD-C127), and the
Current alignment block no longer lists it. The owner accepted the cost of the
rewrite before (OD-B27), and a sync could keep only the routes an edit does
not move: a route node's id holds its line (hard invariant 3 of
[`AGENTS.md`](../../AGENTS.md)), so an edit that adds or removes lines above a
route gives it and every route after it a new id.

The 2026-12-02 entry's row for the hook half of `584c03fe` says that
`6e4fd767` stays with the C-late batch. The batch is over, and the table above
records `6e4fd767` as `DEFER`.

### 2026-12-21 — `v0.58.0` RELEASED: the 2026-12-09 to 2026-12-19 changes shipped

Release-please PR [#435](https://github.com/sunerpy/codegraph-rust/pull/435)
merged as `d6e88529700377dabc80bdf71225dd93e8e041f8` at 2026-12-21T04:37:44Z
UTC, and tag `v0.58.0` was cut at that exact commit.

- The merge has the tree of the PR's head `f6b7d794`, `e1b003d4…`.
- Release-please built its release commit `97aec637` on `d0d6fd32` (#464).
  The PR's head `f6b7d794` merges main at `f6302a4f` (#465), the last change
  before the release commit, into it, and against `f6302a4f` it changes only
  the five release files (`Cargo.toml`, `Cargo.lock`,
  `.release-please-manifest.json`, `.github/scaffold.json` and the
  changelog). The head's CI run
  [`50721187888`](https://github.com/sunerpy/codegraph-rust/actions/runs/50721187888)
  passed the required `CI Success` on its first attempt. The PR was approved
  for the code owner and squash-merged at its head.
- Since `v0.57.1` the range holds the features #434, #446, #447, #448, #449,
  #450, #451 and #452, the fixes #436, #439, #440, #441, #442, #443, #444,
  #445, #459, #460, #461 and #462, the performance changes #453, #454, #456,
  #463 and #464, the test changes #455 and #465 and the release record #433,
  each merged as one squash commit.
- What the entries between this one and the 2026-12-09 release entry below
  record as on the branch and unreleased shipped here.

Release workflow run
[`50729428515`](https://github.com/sunerpy/codegraph-rust/actions/runs/50729428515)
passed all twelve jobs on its first attempt.

- The push of the release commit triggered it. Its CI gate passed over main CI
  run
  [`50729428583`](https://github.com/sunerpy/codegraph-rust/actions/runs/50729428583),
  whose required `CI Success` passed; its Coverage job, which is
  informational, failed when the runner ran out of disk space.
- The release was published at 2026-12-21T05:13:43Z UTC.
- The official `codegraph-0.58.0-x86_64-unknown-linux-musl.tar.gz` digest is
  `a3c2b01fca490e6bbc10aec405e7c1c4761785fdad24af15b9d0bf78b7b1dd80`. Its
  `codegraph` binary hashes to
  `94a56631b82ba50cc9a7a1eb57fc2f513686dd2e70ccf4aa0250318c1b0fa9ab`, and the
  release's `SHA256SUMS` to
  `e4eb0ac99848ac11c097fb473df9a435bbd39ce6c73636703fee469d1e8c7be9`.

Black-box acceptance of the downloaded release, one script with 48 checks, all
passing:

- **Artifacts.** The release is not a draft or a prerelease, and its assets
  are the six archives and `SHA256SUMS`. `SHA256SUMS` and `gh attestation
  verify` passed for all six archives; every attestation names attempt 1 of
  run `50729428515` and the tag commit. The binary reports `codegraph 0.58.0`,
  and its `.comment` section names rustc 1.98.0. The old release the checks
  compare with is the official `v0.57.1` musl binary, whose digest the
  2026-12-09 release entry records.
- **Upgrade.** An index the official `v0.57.1` built reads as current and
  bound, and `status` and `search` write nothing. A `sync` of it re-indexes and
  publishes nothing, its state slot keeping its bytes, mtime and binding, and
  the result equals a fresh `init` (schema, extraction stamp and canonical
  graph). `v0.57.1` reads the indexes this release wrote as current and writes
  nothing. A cold daemon-mode MCP session serves a `v0.57.1` index as it is,
  and its daemon publishes nothing and rebuilds nothing.
- **This release's changes.** `initialize` gives `serverInfo` the title
  `CodeGraph` and one SVG data-URI icon, and a proxied session's `serverInfo`
  is the direct one's (#434). For an OpenCode client the instructions and the
  tool descriptions name `codegraph_codegraph_explore`, direct and proxied,
  other clients get the plain text, and `codegraph_explore`'s `maxFiles` has
  no default and says the default is sized to the project (#439).
  `search 'leaf(entry)'` finds `entry` and `leaf`, and
  `search 'addValue path:zone' --limit 1` finds `zone/value.ts` although 20
  other `addValue` rank before it (#440). `status --strict` exits 0 on a
  healthy index, 1 with a pending change, which it names, and 0 again after a
  `sync`, and `codegraph_status` names the index's build and the running
  CodeGraph and says `Re-index recommended: no` (#446).
  `files --format package` groups files by the name of their owning
  `package.json` or `composer.json`, `files --json` marks `isTest` and
  `--tests` keeps only tests (#447). `affected` keeps its default result's
  keys and shapes and stops at the client's HTTP call, `--cross-tier` follows
  it, and a client change selects its own test (#448).
  `implementations Shape` lists `Square`, and with `--depth 2` also
  `BigSquare` through it (#449). `cycles` exits 1 listing `src/a.ts` and
  `src/b.ts`, in text and JSON, and 0 on a project without a cycle (#450).
  `init --local-only` turns an old index root's missing `.gitignore` into a
  lone `*` without indexing and leaves the user's rules, and
  `serve --mcp --no-telemetry` handshakes, answers `codegraph_status` and
  exits 0 when its input ends (#451).
  `explore add` answers the one symbol with `— defined at src/math.ts:1` and
  each use with its line, from the CLI and over MCP (#452); the Flow of
  `explore 'entry deep leaf'` keeps the longer named route through `mid1` and
  `deep` (#445); and `callers`' default text names each caller's call-site
  line, not its declaration line (#444). A `projectPath` naming a file inside
  an indexed project, or a path in it not created yet, is answered by that
  project, and a session in an ignored linked worktree nested in the main
  checkout gets the worktree notice from `codegraph_search` and
  `codegraph_status` and in the CLI's `status --json` (#459).
  Ten read-only commands leave `codegraph.db`'s bytes and mtime as they were,
  with no `-wal`, `-shm` or `-journal`, and on an index switched to a rollback
  journal `status` reports the journal mode `delete`, in JSON and text, while
  reads answer and write nothing (#453). A framework change over the threshold
  makes `sync` print `Rebuilding the index: 261 of 261 …` and rebuild, and the
  result equals a fresh `init` (#454). In a live session, a link outside the
  project that a followed directory link leads through is retargeted, and the
  target of a JVM package's `build` link appears outside the project; both
  reach the index, which then equals a fresh `init` (#460, #462). A tsconfig
  option resolution does not read makes `sync` reindex 0 files and re-resolve
  nothing; a `paths` change re-resolves, the synthesis stage runs and the
  alias stops resolving; on an index `v0.57.1` built, neither the first sync
  nor a later option edit re-resolves anything; each result equals a fresh
  `init` (#464).
  The suite does not check #436, #441, #442, #443, #456 and #463, which CI
  tests cover, the Windows-only #461, which Windows CI covers, or the test
  changes #455 and #465.
- **Kept.** The JSON of `search`, `callers`, `callees` and `impact` on a small
  project, and of `export` on it and on the TypeScript corpus, keeps every
  field `v0.57.1` gives; `callers` and `callees` add `lines` and `recursive`
  to each entry, and the others add none. The Hermes install still writes no
  `platform_toolsets`, drops an older `- mcp-codegraph` and keeps the user's
  own codegraph entry, and no process the run started was left running.

### 2026-12-19 — `80f6b505` (#2984) PORTED: a tsconfig or go.mod edit re-resolves only when what resolution reads of it moves

The v1.6.4 audit recorded `80f6b505` (row 119) as `PARTIAL` in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md): the port already
re-resolved the imports a changed tsconfig, jsconfig, `extends` chain or
`go.mod` governs, in a later process and in a running session alike (the
control-input rows), and upstream's cases ended where a fresh index does. What
was left was the cost: each input's digest covered its whole text, so an edit
that moves no mapping re-resolved every file of the language and ran the
synthesis stage whole: a `removeComments` flag added to a `tsconfig.json`, an
option resolution does not read, re-resolved every TypeScript file. The review
half of `80f6b505`, a digest of what resolution reads, is ported, so a sync now
re-resolves those files and runs the stage again only when a field resolution
reads moves. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `80f6b505` (#2984, #2977) what a sync compares of a config | **PORT** (root `go.mod` and unparseable configs **KEEP-RUST**) | `aliasConfigFields` (`src/resolution/path-aliases.ts` @ `80f6b505`), `moduleConfigDigest` and `getModuleConfigSnapshot` (`src/resolution/index.ts`); the case "a config edit that moves no mapping re-opens nothing: a tsconfig flag, a go.mod requirement" of `__tests__/sync-module-config-change.test.ts` | `alias_config_fields` and `ConfigFields`, which the loader reads its fields through (`crates/codegraph-resolve/src/path_aliases.rs`); `go_module_path`, which `load_go_module_in` reads through (`crates/codegraph-resolve/src/context.rs`); `FIELDS_DIGEST_PREFIX`, `read_fields`, `JsInputs`, `KindInputs`, `matches` and `ControlCheck::write_upgraded_rows` (`crates/codegraph-watch/src/control_inputs.rs`), called from `sync.rs` | an alias config only the alias loaders read takes `fields1:` and the sha256 of its `extends` parents, `baseUrl` and `paths` as they read them, a nested `go.mod` that of its module path; the root `go.mod`, which framework detection reads whole, a config they cannot parse and one another JavaScript reader records keep the whole text's digest ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#sync-lanes)); a whole-text digest an older engine recorded counts as unchanged while it matches the text, and the row is rewritten ([`architecture.md`](../architecture.md#daemon-and-watch-lifecycle)); no graph, schema or extraction-version change; extraction and MCP goldens unchanged | `sync::tests` in `codegraph-watch` (edits read alike re-resolve nothing and leave the stage alone, failing before: an unread option, comments, CRLF, JSONC trailing commas; a nested `go.mod` requirement; edits to `paths`, `baseUrl`, the `extends` target, another file of the chain, parsing and a byte-order mark each way re-resolve and match a fresh index; an unparseable config edited re-resolves; a nested module renamed each way and a root requirement re-resolve; an older engine's row, its text kept and moved); `control_inputs::tests`, `path_aliases::tests`, `context::tests`; `sync_convergence` cases `typescript_tsconfig_gains_an_option_no_alias_reader_reads`, `typescript_tsconfig_gains_comments_and_whitespace`, `typescript_jsonc_tsconfig_gains_an_option_no_alias_reader_reads` and `go_nested_go_mod_gains_a_requirement` (`leaves_stage`, failing before), and beside them guards for each edit that moves what is read, each way, an unparseable config edited, a nested module renamed each way and a root requirement |

### 2026-12-19 — `4eb8c2a5` (#1985) PORTED: the synthesis passes read a text's lines from one newline index

The v1.6.4 audit recorded `4eb8c2a5` (row 64) as `PARTIAL` in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md): eleven of
upstream's twelve per-match sites already numbered their matches from a
`LineAt` index, but the gin middleware chain still counted the newlines before
each registration, and every node a pass read by line split its file again
from line 1. Both halves are ported, and the same index serves the Rust passes
that split a file once a node where upstream reads whole lines its own way.
The C function-pointer pass, which counted from a file's start to the line of
each inline struct no node holds, reads that line from a table of the file's
line starts. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `4eb8c2a5` (#1985) match lines and node lines | **PORT** | `lineOf`, `sliceLines` and `releaseLineCaches` (`src/resolution/callback-synthesizer.ts` @ `4eb8c2a5`) over `makeLineAt`; the Celery case of two dispatching files of one length (`__tests__/celery-dispatch-synthesizer.test.ts`) | `LineIndex` and the view's `text_lines`, `text_line`, `read_lines`, `lines_of` and `line_of` (`crates/codegraph-resolve/src/synthesis/stage.rs`), read by a sync's check of a kept step's lines (`reuse.rs`); `gin_middleware_chain_edges` (`go_dispatch.rs`: its dispatcher methods through the view, its registrations from a `LineAt` per file); `is_celery_task` and `perform_of` (`framework.rs`), `screens_in_body` (`links.rs`), `inline_template`, `member_shape` and the class bodies of `template_edges` (`angular.rs`), and `written_fields` (`c_fnptr.rs`: the place of an inline struct no node holds, from the line starts of its file's comment-stripped text, built at the file's first such struct and kept for the run of the pass) | each step's view keeps a line index of each text it reads by line, its line breaks found only as far as the step's reads need, used only over the very text it was built from (the same allocation, which the index holds) and dropped with the view, so passes that run at once share none and none outlives the stage; upstream keeps the last file's lines in module state and releases them once the stage ends ([`architecture.md`](../architecture.md#synthesis)); each read returns what the per-read split or count returned, so the edges, every step's record and the steps kept are byte-identical; no graph, schema or extraction-version change; MCP goldens unchanged | `synthesis::stage::tests` (a line index reads what a split reads, in any order; a view's reads of one text scan it about once; two texts of one length read in turn; a view's index serves only its own text and goes with the view); bounds on the bytes scanned for line breaks, counted by a test-only counter, in `go_dispatch::tests`, `framework::tests`, `links::tests`, `angular::tests`, `reuse::tests` and `c_fnptr::tests`; upstream's same-length Celery case in `framework::tests`; in `c_fnptr::tests`, a line table's start is the one the newline count finds, and inline structs of two files are each found at their own line |

### 2026-12-17 — `1c40e341` (#2996), `455175d` (#2287), `cb7fb61e` (#3067), `4a4a37d` (#312), `f73227d` (#1039) and `45a29b46` (#2937) PORTED: a `projectPath` inside a project is answered by it, and an answer from another git worktree's index says so

The v1.6.4 audit recorded `1c40e341` (row 134), `cb7fb61e` (row 129) and
`45a29b46` (row 76) as `PORT` in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md); the 2026-10-10
audit recorded #2287 as `ALREADY-HAVE` because an explicit `projectPath` never
walked up ([`V1_6_2_AUDIT_2026-10-10.md`](V1_6_2_AUDIT_2026-10-10.md)). Now
that it walks up, the nested-repository check of #2287 applies and is ported;
that row stays as recorded. The two #155 commits before them, `4a4a37d` (the
notice) and `f73227d` (no notice for a submodule or embedded clone), are
ported with them. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `1c40e341` a file as `projectPath` | **PORT** (file check **KEEP-RUST**) | the file-to-folder step of `codegraph_*` calls and `getCodeGraph`'s up-walk, root check and #1930 landing check (`src/mcp/tools.ts` @ `461a5d87`), `findNearestCodeGraphRoot` (`src/directory.ts`); `__tests__/mcp-projectpath-file.test.ts` | `resolve_project_arg_with` (`crates/codegraph-mcp/src/roots.rs`): every candidate made absolute (`RelativeBase`: a direct session's working directory and the current folder, a proxied session's start folder from its client hello only, the server's folder as an index root only in a session that knows neither) and folded (`.` and `..`, `root_guard::fold_dots`) and checked, after the path as given is checked unfolded and read as Win32 reads it (in a proxied session, a path the check would read against the daemon's current folder is joined to the session's start, `root_guard::reads_against_current_dir`), a file replaced by its folder and checked again, the folder of its real path checked too, the exact pass as before, then the walk up each candidate's lexical parents (`find_nearest_indexed_root_with`, which stops at a folder spelled with `.` or `..`), the landed root checked; `ProjectArg::Walked`; automatic initialization compares the same folded first candidate (`named_candidate`) with the launch folder | an explicit `projectPath` inside an indexed project, a file or a path not created yet included, is answered by that project; `..` folds as colby's `path.resolve` folds it, a relative path read against the session's folder (a direct session's working directory, the folder a proxied session started in, not the daemon's), so a sibling of an indexed project is never answered by its index, from a session in a folder inside the project either; a session that knows no folder of its own (streamable HTTP, a proxied session whose hello names none) uses a relative path only when it names an index root, as before; a file in a sensitive folder gets that folder's refusal, except as a relative path in such a session, which has no file step and gets the not-indexed error; an indexed candidate is used as before: a path without `.` or `..` resolves as it did, and one with `..` resolves to the folder it folds to, as colby's does, unless the path as given is refused first: its real path reads a `..` after a link from where the link leads, so `link/..` is refused when the folder above the link's target is sensitive, where colby's answers for the folder it folds to; the walk writes nothing and starts no automatic initialization ([`mcp.md`](../mcp.md#how-an-explicit-projectpath-resolves)); a link to a file in a sensitive folder is refused as the folder holding its target is ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#project-roots)); no graph or schema change; MCP goldens unchanged | `crates/codegraph-cli/tests/c_late_cli/projectpath_walk.rs` (colby's three cases, `..` spellings, relative `..` from folders inside the project, links to files in sensitive folders, the no-build case, automatic initialization of a path with a link and `..`); `c_late_cli/projectpath_proxied.rs` (proxied sessions of a daemon started in another folder of the project or by another project's session); `http_serve.rs` (a relative path over HTTP); `rmcp_handler::handler_tests` (daemon sessions with and without a start folder); `roots::tests` (walk, file, refused folder, a link's target folder, `..` folded and the folded candidate checked, a relative path read against the current folder, the folders each kind of session asks about for a relative path, the walk stopping at a dotted folder, landed root, candidate order, invalid configuration; Windows: a network path before any probe); `root_guard::tests` (Windows: a drive with no root folds drive-relative) |
| `455175d` (#2287) nested repository | **PORT** | `uncoveredNestedRepo` and its not-indexed answer (`src/mcp/tools.ts` @ `461a5d87`), `nestedRepositoryBelow` (`src/sync/worktree.ts`), `hasFilesUnder` (`src/db/queries.ts`); `__tests__/mcp-nested-repo-projectpath.test.ts` | `git_boundary_below` (`crates/codegraph-watch/src/worktree.rs`, fixed `.git` names, no git), `Store::has_files_under` (`crates/codegraph-store/src/queries.rs`), `CallOrigin::answer_instead` (`crates/codegraph-mcp/src/git_boundary.rs`) after the index opens in both front ends | an explicit `projectPath` in a git repository of its own that the nearest index holds none of is an `isError` not-indexed answer naming the repository, where colby answers success-shaped guidance; a submodule or embedded clone the index holds is answered by it; the default project and CLI read commands are unchanged; no graph or schema change | `projectpath_walk.rs` (ignored nested repository from the parent and from no default, covered clone, the repository's own index); `worktree::tests` (`.git` layouts: directory, gitfiles of worktrees, submodules, other repositories, `--separate-git-dir` including one in a folder named `worktrees`, a root that is a linked worktree, links, 4 KiB limit) |
| `cb7fb61e` (#3067), `4a4a37d` (#312), `f73227d` (#1039) worktree notice | **PORT** | `detectWorktreeIndexMismatch`, `worktreeMismatchWarning` and `worktreeMismatchNotice` (`src/sync/worktree.ts` @ `461a5d87`), `withWorktreeNotice` and `codegraph_status`'s warning (`src/mcp/tools.ts`), `status`'s warning and `worktreeMismatch` (`src/bin/codegraph.ts`); `__tests__/worktree-detection.test.ts` | `borrowed_worktree`, `Reader` and the two texts (`worktree.rs`); `CodeGraphEngine::noting_worktree` (`crates/codegraph-mcp/src/engine.rs`); the session's start folder (`CodeGraphHandler::started_in`, `McpServer::started_in`) and the proxy's client hello `startPath` (`client_hello_line`, `crates/codegraph-daemon/src/proxy.rs`; `DaemonClientHello`, `session.rs`); `cmd_status`, `cmd_explore`, `cmd_node`, `cmd_prompt_hook` (`crates/codegraph-cli/src/main.rs`) | read tools start with the one-line notice and `codegraph_status` shows the warning, both telling the agent the user can run `codegraph init`; CLI `status` prints the warning for the user and `status --json` reports `worktreeMismatch` as an object; the CLI's `explore` and `node` and the prompt hook carry the line; no notice when the index holds the worktree's files; detection without git ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#task-22--mcp-tool-output-tier-2-text-formatting-differences)); the client hello gains an optional field ([`architecture.md`](../architecture.md#daemon-and-watch-lifecycle)); no graph or schema change; MCP goldens unchanged | `crates/codegraph-cli/tests/c_late_cli/worktree_notice.rs` (direct and proxied sessions, explicit `projectPath`, CLI, prompt hook, main checkout, submodule and embedded clone, a held worktree, a worktree with its own index); `worktree::tests`; `proxy::tests` and `session::tests` (the start path, the 4096-byte line, a non-UTF-8 path, an older daemon's hello) |
| `45a29b46` (#2937) worktree spellings | **PORT** | `sameDirectory` and `directoryIdentity` (`src/sync/worktree.ts` @ `461a5d87`); the lowercase-drive cases of `__tests__/worktree-detection.test.ts` and `__tests__/mcp-nested-repo-projectpath.test.ts` | `path_key` (`worktree.rs`): real paths at both ends, a drive however written, both separators, case folded on Windows and macOS | a linked worktree spelled with a lowercase drive letter, a verbatim path or another case is the same worktree, and an ignored repository of its own spelled so is still refused; no graph or schema change | `worktree::tests::a_gitdir_in_another_spelling_of_the_folder_names_the_same_worktree`; the Windows and macOS cases of `worktree_notice.rs`; `subst` and 8.3 names are not exercised |

### 2026-12-14 — The synthesis passes run at once

Not an upstream port: a Rust-side performance change. Upstream's full index
hands its synthesis passes to its resolver pool, one pass to a worker at a
time, the heaviest first by a fixed cost table, and merges them by registry
index (`src/resolution/callback-synthesizer.ts:5425-5460` at `17395382`); its
sync runs them one after another on its main thread.

The stage still runs its two Go prerequisite steps one after another. It then
runs the passes whose gates open at once on up to six threads of the rayon
pool it runs in, the heaviest first by a cost table measured on this engine,
when two passes or more run, the pool has more than one thread and the index
holds 32 files or more. That holds for `init`, `index`, a migration, a rebuild and a
sync's step-by-step stage. Each pass reads the stage's shared state through a
view of its own, with its own record of what it read. The writer's one store
connection is shared behind a lock, one query at a time; no other connection
is opened, and the index lease and state gates are untouched
([`architecture.md`](../architecture.md#synthesis)). The merge reads the
passes' outputs in registry order, so the edges, each step's record and the
steps run and kept are the ones a run one after another leaves. This takes
running the synthesis passes in parallel (OD-B93) off the list left for the
next round. It is on the branch and unreleased.

The graph and the schema are unchanged, so there is no extraction-version
bump, and the MCP structural goldens are unchanged. With the passes running at
once, their `CODEGRAPH_PHASE_TIMINGS` lines overlap and can add up to more than
the stage ([`cli.md`](../cli.md#index-diagnostics)). A resolve test runs the
stage at 1 and 32 threads over one index, whole and step by step after an
edit, and a CLI test indexes and syncs the synthesis and Vue corpora with
`RAYON_NUM_THREADS` 1 and 32; both compare the edges, every synthesis record
and the steps run and kept.

### 2026-12-13 — A read-only open reads a published index in place

Not an upstream port: a Rust-side performance change. Upstream has no
matching commit. Its long-lived query workers keep SQLite's pages themselves,
which the v1.6.4 audit records as `N/A` (row 169, `f92bdcae`), and its read
commands and `status` open the index read-only without migrating or repairing
it, which Rust already does (rows 67 and 75).

A read-only open of a current index read the whole main database file into
memory and queried a deserialized copy of it, and a sync's corroboration read
the file twice. Read commands, `status`, each MCP tool call, each viewer
request and the watcher's drift check now open the main file where it is,
through a read-only, `immutable` `file:` URI: SQLite reads the pages a query
needs, takes no lock, and never opens or creates `-wal` or `-shm`
([`data-model.md`](../data-model.md#connection-policy)). A sync reads the
database with its write-ahead log for the schema check unless the log is
missing or is an empty regular file, so a log that is not a regular file is
refused as before. A read makes the same checks in the same order as before,
and an open that fails names the database's path as it did. An empty
database file is now answered as replaced, as another tool's SQLite file is,
where the open failed before. This takes the whole-file read (OD-B91) off the
list left for the next round. It is on the branch and unreleased.

The graph and the schema are unchanged, so there is no extraction-version
bump, and the MCP structural goldens are unchanged. Three answers change,
all `journalMode`, which `status` and the viewer now read the same way
([`cli.md`](../cli.md#codegraph-status--wal-diagnostics)): the viewer's
`/api/stats` reports an index CodeGraph wrote as `wal`, as upstream's
`getJournalMode()` does, where it reported `memory`, the mode of the
in-memory copy; for a current index switched to a rollback journal, both the
viewer and `status` report `delete`, where they reported `memory` for the
same reason. `status`
still reports `wal` for every index CodeGraph writes, and every other answer
is unchanged. Store tests check that a read, a status open and a sync beside
no log read no database image into memory (a counter in test builds only),
that the open reads the database at paths a URI has to escape on each
platform and beside a live writer, and that it leaves the database's bytes
and modification time as they were; the CLI's read commands are checked the
same way, and the error for a database the process may not open is the one
the path itself gives. CLI and viewer tests check the journal mode `status`
and `/api/stats` report.

### 2026-12-13 — `337a41f5` (#3407) PORTED: explore answers a question about one symbol with its definition and every use

The v1.6.4 audit recorded `337a41f5` (row 320) as `PORT`, and its two
documentation commits `20d6e938` (row 322) and `b4392571` (row 323) as `N/A`
for the port to carry in its own pages, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This change ports
the commit; `docs/mcp.md` and the agent skill say what the README and the site
pages of the two documentation commits say. The audit rows stay as recorded.
It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `337a41f5` one-symbol answer | **PORT** | `oneSymbolQueryName`, `oneSymbolDefinitions` and `renderOneSymbolAnswer` (`src/mcp/explore-one-symbol.ts` @ `461a5d87`), `collectReferenceSites` (`src/graph/symbol-references.ts`), `getFailedReferencesByTail` and `getFailedReferencesByNames` (`src/db/queries.ts`), `exploreOneSymbol` (`src/mcp/tools.ts`); `__tests__/explore-one-symbol.test.ts` and the one-symbol halves of `explore-blast-radius`, `explore-displacement-guard`, `explore-isolated-named-cluster`, `explore-reservation-invariant` and `rust-test-file-names` | `one_symbol_query_name`, `one_symbol_definitions`, `collect_reference_sites` and `render_one_symbol_answer` (`crates/codegraph-mcp/src/explore_one_symbol.rs`), read through the engine's `OneSymbolReading` and called from `handle_explore` (`crates/codegraph-mcp/src/engine.rs`); `Store::unresolved_refs_by_name_tail` (`crates/codegraph-store/src/queries.rs`) for the parked references by name, `unresolved_refs_by_names` for the ones written as the definition's; the test reading is the engine's `is_test_code`, the qualified lookup the shared matcher, the cut note the ranked answer's | a query naming one symbol with one to three definitions gets that symbol's answer ([`mcp.md`](../mcp.md#tool-usage-notes)); `CODEGRAPH_EXPLORE_ONE_SYMBOL=0` turns it off, read once at process start (`ExploreSettings`, set by `cli_main`) and handed to each engine; `CodeGraphEngine::with_explore_settings` and `McpServer::with_explore_settings` added; the name lookup scans the existing `idx_unresolved_name` (schema 10, no new index), so no graph, schema or extraction-version change; `codegraph_explore_one_symbol.json` added ([`equivalence.md`](../equivalence.md)), every other MCP golden unchanged | upstream's fifteen cases (the seven names and five non-names as `a_query_naming_one_symbol_gives_that_name` and `a_query_naming_none_or_several_gives_none` in `explore_one_symbol.rs`, the rest in `crates/codegraph-cli/tests/probes/main.rs` `explore_one_symbol`), with `reads_past_a_rust_file_named_like_no_identifier`, `lists_a_site_in_a_file_changed_since_indexing_by_its_location_only` and `keeps_a_busy_symbol_within_the_tier_ceiling`; `the_tail_lookup_reads_every_reference_ending_in_a_name` and `the_tail_lookup_scans_the_covering_name_index` (store); `explore_one_symbol_matches_golden` and `explore_one_symbol_answer_follows_the_servers_settings` (`golden_mcp.rs`) |

The tests upstream turned the answer off for pin the ranked answer, and so do
their Rust counterparts, through the engine's or the server's settings or the
variable on the child process. KEEP-RUST: a line is quoted only from a file
the port proves fresh, and the variable is read once per process
([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md)).

### 2026-12-13 — `fb71a9f4` (#3104) PORTED, its default KEEP-RUST, and `47526d20` accepted as a no-op: `init --local-only` keeps an existing index folder out of git, and `serve` accepts `--no-telemetry`

The v1.6.4 audit recorded `fb71a9f4` (row 153) as `PARTIAL` and `47526d20`
(row 148) as `N/A` in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This change ports
the first, keeps the port's default, and accepts the second's flag as a
documented no-op. The audit rows stay as recorded. It is on the branch and
unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `fb71a9f4` init --local-only | **PORT** (default **KEEP-RUST**) | `makeGitignoreLocalOnly`, `isStaleDefaultGitignore` and `GITIGNORE_CONTENT` (`src/directory.ts` @ `461a5d87`), `applyLocalOnlyGitignore` and the `init` action's two calls (`src/bin/codegraph.ts`); `__tests__/local-only-gitignore.test.ts` | `make_local_only` (`crates/codegraph-cli/src/local_only.rs`), which `cmd_init` (`crates/codegraph-cli/src/main.rs`) runs after `Already initialized` and after a full build: it reads the entry with `read_regular_file_nofollow` (`codegraph-core`), asks `git_tracks` (`crates/codegraph-watch/src/git.rs`), and writes `*` to a new `.gitignore.<pid>.<random>.tmp` it creates with `OpenOptions::create_new`, then renames over the entry | new `init --local-only`: a missing `.gitignore`, colby's default or one of its older defaults (LF or CRLF) becomes a lone `*`; a lone `*` is kept; a file with the user's own rules, a link or other entry that is not a regular file, and a default git tracks or cannot say it does not track are left, with a line saying why; the initialized project is not indexed again ([`cli.md`](../cli.md#codegraph-init---local-only--keep-the-index-folder-out-of-git)); a new index folder already gets the lone `*`, where colby's gets its shareable default ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#the-index-folders-gitignore)); no graph or schema change; MCP goldens unchanged | `crates/codegraph-cli/tests/c_late_cli/local_only.rs` (colby's CLI cases and its library cases through the CLI, with a link, a CODEGRAPH_DIR folder, a folder holding only its config and, on Unix, an init that cannot run git; on Windows a junction); `local_only::tests` (`main.rs`'s module); `git_tracks` and `tracking` cases in `git::tests` (`codegraph-watch`) |
| `47526d20` serve --no-telemetry | **N/A** (flag accepted, does nothing) | the `serve` action's `--no-telemetry` option (`src/bin/codegraph.ts` @ `461a5d87`), which sets `CODEGRAPH_TELEMETRY=0`; `__tests__/serve-no-telemetry.test.ts` | the `Serve` arguments (`crates/codegraph-cli/src/main.rs`) | `serve` accepts `--no-telemetry` and ignores it, so an MCP entry copied from colby's documentation starts the server; CodeGraph sends no telemetry, the value is not passed to the daemon and `CODEGRAPH_TELEMETRY` is not read ([`cli.md`](../cli.md#full-subcommand-table), the privacy pages of the site); no graph or schema change; MCP goldens unchanged | `serve_accepts_no_telemetry_and_answers_as_it_does_without` (`initialize` and `tools/list` byte for byte with and without the flag) and `serve_help_offers_no_telemetry` (`local_only.rs`); colby's test reads a telemetry queue the port never writes |

colby's "keeps its default without the flag" case expects its shareable
default from a plain `init` and fails on the port's default by design; the
port's new index folder already ignores itself, so on a new project
`init --local-only` says `already ignores itself` where colby's says
`now ignores itself`. colby's "refuses an unsafe root before touching
anything" case is the refusal of `init` the port already has: the guard runs
before the index folder is looked at.

### 2026-12-13 — `9bfdd092` (#3099) PORTED: `codegraph cycles` lists the files that import each other in a circle

The v1.6.4 audit recorded `9bfdd092` (row 149) as `PARTIAL` in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md): Rust had
`codegraph check` and `codegraph_check`, which walk every cross-file edge kind.
This change ports the command and the viewer half, and keeps `check` as it was.
The audit row stays as recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `9bfdd092` circular imports | **PORT** | `findFileCycles` (`src/graph/file-cycles.ts` @ `461a5d87`), `getFileImportPairs` (`src/db/queries.ts`), `findCircularDependencies` (`src/graph/queries.ts`), the `cycles` action (`src/bin/codegraph.ts`) and `fileCycles` (`src/ui-server/api/map.ts`); `__tests__/cli-cycles.test.ts` and `__tests__/file-cycles.test.ts` | `find_file_cycles` and `circular_imports` (`crates/codegraph-graph/src/file_cycles.rs`) over `Store::file_import_pairs` (`crates/codegraph-store/src/queries.rs`), which `cmd_cycles` (`crates/codegraph-cli/src/main.rs`) prints and `file_cycles` (`crates/codegraph-ui/src/api/map.rs`) serves | new `codegraph cycles` with `-p/--path` and `-j/--json`: one group per strongly connected component of the cross-file `imports` graph, the synthesis stage's edges left out, files sorted in a group and groups by size, then first file; text one line per group with its first 12 files, where colby's prints a heading and a line per file in the same words; `--json` is `{count, cycles}`; exit 1 when there is a group; the project is given with `-p/--path`, as `check` takes it, not colby's positional `[path]` ([`cli.md`](../cli.md#codegraph-cycles--circular-imports-between-files)); `/api/map`'s `cycles` reads the same pairs, its shape and its dependent counts unchanged ([`ui.md`](../ui.md)); `check` and `codegraph_check` unchanged; no graph or schema change; MCP goldens unchanged | `cycles.rs` (`crates/codegraph-cli/tests/c_late_cli/`), `file_cycles::tests` (`crates/codegraph-graph`), `file_import_pairs_lists_each_cross_file_import_once_in_order` (`queries.rs`), `lists_only_circular_imports_and_counts_dependents_over_every_edge` (`crates/codegraph-ui/tests/map.rs`); colby also adds the command to `__tests__/read-commands-during-rebuild.test.ts`, and the port's `cycles` opens the index through the same read-only `open_store` as `callers` and `check` |

`codegraph check` and the MCP tool `codegraph_check` are Rust additions with no
counterpart in colby: they port the walk colby's `findCircularDependencies`
used before this change, over every cross-file edge kind but `contains`, one
list per loop the walk closes, exit 0. Making `check` an alias of `cycles` would
change their output, so they stay.

A difference remains for a loop through a barrel. The Rust index holds no edge
from a file that re-exports (`export * from './a'`) to the module it
re-exports, so colby's `[src/a.ts, src/helper.ts, src/index.ts]` for
file-cycles' barrel fixture is `[src/a.ts, src/helper.ts]` here.

### 2026-12-13 — `08b187aa` (#2839) PORTED: `codegraph implementations` lists the types that implement or extend a type

The v1.6.4 audit recorded `08b187aa` (row 151) as `PORT` in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This change ports
it. The audit row stays as recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `08b187aa` implementations command | **PORT** | the `implementations` action (`src/bin/codegraph.ts` @ `461a5d87` 2891-2992): `lookupSymbolNodes`, `canHaveHierarchy`, `groupDefinitions`, `buildTypeHierarchy` filtered to `--depth`, `isTestCode` per row; `__tests__/cli-implementations.test.ts` | `cmd_implementations` (`crates/codegraph-cli/src/implementations.rs`) over `lookup_symbol_targets` (`symbol_targets.rs`), `group_definitions` (`codegraph-graph`), `build_type_hierarchy` and `can_have_hierarchy` (`crates/codegraph-graph/src/hierarchy.rs`) and `TestCode` (`crates/codegraph-graph/src/testcode.rs`), which reads a source through `fresh_source` only when it is inside the project, is within the project's `indexing.max_file_size` and at most 256 KiB and has its indexed size and mtime or else its indexed content hash | new CLI command with `-p/--path`, `--file`, `-d/--depth` (1-6, default 1) and `-j/--json`, colby's JSON fields ([`cli.md`](../cli.md#codegraph-implementations--types-that-implement-or-extend-a-type)); it opens the index read-only through the read path `callers` uses; no graph or schema change; MCP goldens unchanged | `lists_a_traits_implementors_with_the_edge_kind_and_marks_the_cfg_test_mock`, `prints_one_line_per_implementor_with_its_location_and_a_test_tag`, `lists_direct_implementors_by_default_and_follows_subclasses_with_depth`, `says_so_when_the_symbol_is_not_a_type`, `says_so_when_the_symbol_is_unknown`, `answers_each_definition_apart_and_narrows_with_file`, `reads_the_cfg_test_module_of_a_crlf_file`, `reads_a_file_that_links_within_the_project`, `reads_a_file_written_again_with_the_same_bytes`, `reads_the_parent_module_within_the_default_size_limit` and the guards `judges_a_file_edited_since_the_last_sync_by_its_path`, `judges_a_module_file_by_its_path_when_its_parent_is_over_the_size_limit`, on Unix `does_not_read_a_file_that_links_out_of_the_project` and on Windows `does_not_read_a_file_behind_a_junction_out_of_the_project` (`crates/codegraph-cli/tests/c_late_cli/implementations.rs`); `reads_the_test_modules_of_colbys_implementations_cases` (`testcode::tests`) |

colby's test file also holds two `getTypeHierarchy()` cases of its library API
and three `inCfgTestModule()` cases. The first two are `43a4f5b9`'s, ported
with `GraphTraverser::get_type_hierarchy` (the 2026-12-12 entry below). The
three are ported as `reads_the_test_modules_of_colbys_implementations_cases`
(`testcode::tests`), a unit test of `testcode::in_cfg_test_module`, which
`98d722a4` ported (the 2026-12-12 entry below) and which passes them. colby adds the
command to `__tests__/read-commands-during-rebuild.test.ts`, as the
contributor's version opened the index read-write; the port's command opens it
through the same read-only `open_store` as `callers`. The differences from colby's command are in
[`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#codegraph-implementations-tier-2-content-differences).
The command lists what the index holds, so it does not list a TypeScript
interface that extends another interface or a JavaScript subclass until B
adds those `extends` edges (G25).

### 2026-12-12 — `532a3657` (#3402) PORTED: `codegraph affected` stops at a process boundary unless `--cross-tier` is given, and reads its tests with `is_test_path`

The v1.6.4 audit recorded `532a3657` (row 310) as `PORT` in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This change ports
it, and in the same change makes the default test reading of `affected` the
port of the `isTestPath` that colby's `affected` reads (#1507), so the default
result moves once. The audit row stays as recorded. It is on the branch and
unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `532a3657` affected stops at a process boundary | **PORT** | `getDependentFilePaths(filePath, { skipTiers })` (`src/db/queries.ts`), `getFileDependents` (`src/graph/queries.ts`) and the `affected` action with `--cross-tier` (`src/bin/codegraph.ts`) @ `461a5d87`; `__tests__/cli-affected-cross-tier.test.ts` | `Store::dependent_file_paths_within_process` (`crates/codegraph-store/src/queries.rs`), which `cmd_affected` (`crates/codegraph-cli/src/main.rs`) walks unless `--cross-tier` is given; `dependent_file_paths` unchanged for the file view, dead-code detection and the viewer, and the Godot referrers unchanged | by default `affected` leaves out the edges whose metadata carries a `tier`, a client's HTTP call onto its route and a socket event in either direction, so `affectedTests`, `affectedFiles` and `totalDependentsTraversed` no longer count the files reached only through them; `--cross-tier` follows them; queue-job and in-process event edges carry no `tier` in either implementation and are followed either way, although colby's `--cross-tier` help names them; the JSON keys unchanged; without `--filter` a test is what `codegraph_core::file_class::is_test_path` names, where it was `file_class::is_test_file`, and as the walk does not go on past a test, a file under `mocks/` or a production file whose name reads as a test, such as `ConnectionSpec.js`, now stops it, while a helper anywhere under a top-level `__tests__/` no longer does ([`cli.md`](../cli.md#links-across-a-process-boundary), [`cli.md`](../cli.md#the-default-test-reading)); no graph or schema change; MCP goldens unchanged | `affected_stops_at_a_process_boundary_by_default`, `affected_cross_tier_follows_the_client_call_to_the_route`, `affected_of_the_client_selects_its_own_test_with_or_without_cross_tier`, `affected_default_lists_and_counts_only_the_files_inside_the_process`, `affected_counts_test_named_python_and_kotlin_files_as_tests`, `affected_stops_at_a_mock_and_walks_through_a_top_level_tests_helper`, `affected_of_a_mock_selects_only_the_mock` and `affected_stops_at_a_production_file_whose_name_reads_as_a_test` (`crates/codegraph-cli/tests/affected.rs`); `dependent_file_paths_within_process_skips_only_edges_with_a_tier` (`queries.rs`); `is_test_file_default_reads_upstream_is_test_path` (`main.rs`); `affected_filter.rs` (`--filter` unchanged) |

A difference remains in the default test reading: `is_test_path` has no rule
yet for colby's unit-test folders (#2484), `unittests/`, `<name>_unittest/`,
`<name>-unittest/`, `<name>_unittests/` and `<name>-unittests/`, so a file
under one whose own name does not read as a test is a test to colby's
`affected` and not to the port's.

### 2026-12-12 — `17d5426d` (#3090) and `b6ea6179` PORTED: `codegraph files` lists files by the package that owns them, and `files --json` marks test files

The v1.6.4 audit recorded `17d5426d` (row 144) and `b6ea6179` (row 167) as
`PORT` for C-late, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This change ports
both. The audit rows stay as recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `17d5426d` files by package | **PORT** | `owningPackageLookup`, `groupFilesByPackage`, `packageListingTitle` and `packageGroupTitle` (`src/graph/owning-package.ts` @ `461a5d87`), the `package` case of `codegraph files` (`src/bin/codegraph.ts`) and `formatFilesByPackage` (`src/mcp/tools.ts`); `__tests__/owning-package.test.ts` | `PackageLookup`, `group_title` and `listing_title` (`crates/codegraph-graph/src/owning_package.rs`), which `print_files_by_package` (`crates/codegraph-cli/src/main.rs`) and `format_files_by_package` (`crates/codegraph-mcp/src/engine.rs`) render | `files --format package` and `codegraph_files` `format: "package"` group files by the nearest `package.json` or `composer.json` above them that names a package, read from disk inside the project within `max_file_size`, the unowned files last ([`cli.md`](../cli.md#files-by-package), [`mcp.md`](../mcp.md#tool-usage-notes)); `--json` still ignores `--format`; an absent, null or empty `codegraph_files` format is still the tree, and any other value that names no format is now an error naming the formats, where it was the tree; the other formats unchanged; no graph or schema change; MCP goldens unchanged (`codegraph_files` is not in the default tool list) | `files_format_package_*` and `files_json_is_the_same_with_or_without_format_package` (`crates/codegraph-cli/tests/files.rs`), `files_format_package_*`, `files_with_an_unknown_format_is_an_error_naming_the_formats`, `files_with_an_empty_or_null_format_lists_the_tree` and `files_with_a_format_that_is_no_known_name_is_an_error` (`crates/codegraph-mcp/tests/golden_mcp.rs`), `files_format_offers_package` (`schemas::tests`), `owning_package::tests` |
| `b6ea6179` files test marks | **PORT** | the `--tests` and `--no-tests` options and the `isTest` row field of `codegraph files` (`src/bin/codegraph.ts` @ `461a5d87`) and the file view's `testLabel` (`src/mcp/tools.ts`); `__tests__/cli-files-test-classification.test.ts` | `FileOutput` and `cmd_files` (`crates/codegraph-cli/src/main.rs`), `handle_file_view` (`crates/codegraph-mcp/src/engine.rs`), all by `codegraph_core::file_class::is_test_path` | `files --json` rows gain `isTest`, the other fields unchanged; `--tests` and `--no-tests` filter before every output format, the last one given counting; a test file is one `is_test_path` names, which has no rule yet for #2484's unit-test folders (`unittests/`, `<name>_unittest/`, `<name>-unittest/`, `<name>_unittests/`, `<name>-unittests/`) that colby's `isTestPath` reads as tests; the file view of `codegraph node` and `codegraph_node` says `· test file` in a test file's header ([`cli.md`](../cli.md#codegraph-files--list-indexed-files), [`mcp.md`](../mcp.md#tool-usage-notes)); `affected` reads `is_test_path` too, by the `532a3657` change above; no graph or schema change; MCP goldens unchanged | `files_json_marks_test_files_and_the_tests_flags_filter_by_the_mark`, `files_json_keeps_every_other_key_and_value_of_a_row_beside_is_test`, `files_tests_flags_filter_every_output_format`, `files_says_so_when_the_tests_filter_leaves_no_files` and `node_marks_a_test_file_in_its_header` (`files.rs`), `node_file_view_marks_a_test_file_in_its_header` (`golden_mcp.rs`) |

The manifest reads keep project containment as colby's do: a manifest's path is
checked lexically, then its real path must lie under the project's canonical
root, so a manifest reached through a link out of the project is not read, the
case colby's `validatePathWithinRoot` refuses too. Three differences of
behavior remain, recorded in
[`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#task-22--mcp-tool-output-tier-2-text-formatting-differences):
a file under one of #2484's unit-test folders (`unittests/`, `<name>_unittest/`,
`<name>-unittest/`, `<name>_unittests/`, `<name>-unittests/`) is no test file
to `files` or to the file view, where colby marks it one, since `is_test_path`
has no rule for those folders yet; and `codegraph_files` answers a format that
is not one of the four names, other than null or an empty string, with an
error naming the formats, where colby lists the tree; and `files --json`
prints `[]` when the filters leave no file, as it did before these changes,
where colby prints its text line. The other differences are of wording:
the `codegraph_files` package listing is headed with `##` and `###`, as Rust's
`grouped` listing is, where colby's v1.6.4 bolds its headings, and a package
name or folder holding a control character is written escaped, as every stored
name is.

### 2026-12-12 — `7889da66` (#3096) PORTED and `737ee961` PARTIAL: status counts the files of each language that yielded symbols, `status --strict` fails an index that is not complete, and `codegraph_status` names the engine that built the index

The v1.6.4 audit recorded `7889da66` (row 147) as `PORT` and `737ee961` (row
165) as `PARTIAL`, and `0603ad9e` (row 164) and `0410b310` (row 166) of the
same family as `N/A`, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This change ports
the first, and of the second the status lines and the refusal's recovery; the
other two stay `N/A`, since `sync` rebuilds an index an older engine built. The
audit rows stay as recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `7889da66` language coverage and `--strict` | **PORT** | `getParsedFileCounts` (`src/db/queries.ts`), `yieldsSymbols` (`src/extraction/grammars.ts`), `getLanguageCoverage` (`src/index.ts`), the `status` action and its `--strict` gate (`src/bin/codegraph.ts`), `handleStatus`'s language rows (`src/mcp/tools.ts`) @ `461a5d87`; `__tests__/status-language-coverage.test.ts` | `Store::parsed_file_counts` (`crates/codegraph-store/src/queries.rs`), `yields_symbols` (`crates/codegraph-extract/src/engine.rs`; also not for the three Godot kinds, which Rust tracks at file level), `LanguageCoverage` (`crates/codegraph-graph/src/index_health.rs`), `cmd_status` (`crates/codegraph-cli/src/main.rs`), `handle_status` (`crates/codegraph-mcp/src/engine.rs`) | `status` rows gain `(N with symbols)` and a warning names a language that yielded none; `status --json` adds `filesByLanguage`, `parsedFilesByLanguage` and `unparsedLanguages`, every other key unchanged; `status --strict` exits 1 for no usable index, a writer, a state other than current, a partial index, pending changes, files needing a re-index or a language without symbols, and not for parse or read errors, which also leave a language whose only files they are out of `unparsedLanguages` ([`cli.md`](../cli.md#codegraph-status--files-missing-their-symbols)); `codegraph_status` annotates its rows and adds `**No symbols from:**` ([`mcp.md`](../mcp.md#tool-usage-notes)); no graph or schema change; MCP goldens unchanged by this family | `crates/codegraph-cli/tests/c_late_cli/status_coverage.rs` (the text, JSON and `--strict` cases, among them `strict_status_passes_a_language_whose_only_file_could_not_be_parsed` and `a_language_whose_only_file_could_not_be_read_yielded_no_symbols_on_no_platform`, `codegraph_status_counts_the_files_of_a_language_that_yielded_symbols`); `status_names_no_language_whose_only_file_it_could_not_read` and `status_names_a_language_whose_readable_file_yielded_no_symbol` (`crates/codegraph-mcp/tests/golden_mcp.rs`); `parsed_file_counts_count_the_files_that_yielded_a_symbol` (`queries.rs`); `every_language_but_the_file_level_ones_xml_and_unknown_yields_symbols` (`engine.rs`); `status_debug_fields.rs` (healthy key set) |
| `737ee961` status versions and the refusal | **PARTIAL** (the one-time warning KEEP-RUST) | `formatIndexBuildVersion`, `formatRunningVersion` (`src/mcp/index-version-warning.ts`) and the three lines of `handleStatus` (`src/mcp/tools.ts:8763-8767`) @ `461a5d87`; `__tests__/mcp-index-version-warning.test.ts` | `IndexBuild` (`index_health.rs`), which `cmd_status`'s `index` object also reads; `handle_status`; `state_rejected_recovery` and `refusal_beside_the_uninit_tombstone` (`crates/codegraph-store/src/connection.rs`), which `CodeGraphEngine::open_within` (`crates/codegraph-mcp/src/engine.rs`) and the daemon's `authorize_daemon_startup` (`main.rs`) use, and `resolve_required_project` (`main.rs`) | `codegraph_status` gives `**Index built with:**`, `**Running CodeGraph:**` and `**Re-index recommended:**` between the backend and the journal mode, the last `no` for any index the read gate admits; a refusal of an outdated index names `codegraph sync`, or `codegraph init` while the index still carries the uninit tombstone, from an MCP tool call and from a CLI read command (which named `codegraph index --force`), and `codegraph init` in the refusal a daemon writes to `daemon.log` when it does not start on such an index beside the tombstone; `reference/golden/mcp/codegraph_status.json` gains the three lines ([`equivalence.md`](../equivalence.md)); no graph or schema change | `status_names_the_version_that_built_the_index_and_the_one_running`, `status_names_an_index_whose_builder_did_not_record_its_version` and `status_matches_golden` (`crates/codegraph-mcp/tests/golden_mcp.rs`), the parity status branch (`tests/support/parity.rs`); `a_read_of_an_outdated_index_names_the_sync_that_upgrades_it` and `a_direct_session_names_the_sync_that_upgrades_an_outdated_index_it_is_pointed_at` and `a_direct_session_names_init_for_an_outdated_index_beside_the_uninit_tombstone` (`status_coverage.rs`); `the_gate_names_init_for_an_outdated_index_beside_the_uninit_tombstone` and `the_gate_names_sync_for_an_outdated_index_without_the_tombstone` (`main.rs`); `a_refusal_beside_the_uninit_tombstone_names_init` (`connection.rs`); `batch_m_uninit.rs` (per-state read diagnostics) |

Differences remain, recorded in
[`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#mcp-sessions). The port does not open an
answer with colby's one-time warning about an older index, since it never
answers from one. Its `**No symbols from:**` line has no `⚠` after the label,
and `codegraph_status` also gives CLI `status`'s warnings for files whose
symbols are missing, files the index could not read among them, which colby's
tool does not. The same change makes `codegraph_status` count those files at
all: before, only CLI `status` did. A language whose only files failed to parse
or could not be read is not one without symbols in the port, so `status
--strict` passes where colby's fails for a parse failure.

### 2026-12-12 — `a3e9e760` (#3079) PORTED and `c12a7b6a` (#3031) PARTIAL: the Flow keeps every route no other route beats, and explore's Flow, its named-symbol seeding and `codegraph context` read Chinese, Japanese and Korean names

The v1.6.4 audit recorded `a3e9e760` (row 140) as `PORT` and `c12a7b6a`
(row 105) as `PARTIAL`, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This change ports
the first, and of the second the names explore's Flow, its named-symbol seeding
and `codegraph context` read; the second's search terms are not ported (below).
The audit rows stay as recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `a3e9e760` Flow routes | **PORT** | `walkCalls`, `onRoute` and the per-search `calleesOf` of `resolveNamedSymbolFlow` (`src/graph/named-symbol-flow.ts` @ `461a5d87`); `__tests__/flow-named-longer-route.test.ts` and the four-hop case of `__tests__/explore-exact-target.test.ts` | `walk_calls`, `Walk::keep`, `Walk::on_route` and `CalleeCache` (`crates/codegraph-graph/src/named_symbol_flow.rs`), which explore's Flow and the viewer's `symbols` Flow share | a node keeps every route to it that no other beats on depth, named symbols and trailing unnamed hops, a better route takes the queue place of the one it beats, no route passes a node twice; the bridge budget, the deepest-sink choice, the longest-chain ranking and the visit cap are unchanged ([`mcp.md`](../mcp.md#tool-usage-notes), [`ui.md`](../ui.md)); directed flows unchanged; no graph or schema change; MCP goldens unchanged | `pr2970_a_named_symbol_a_shorter_route_reaches_first_stays_on_the_flow` and `pr2970_the_bridge_budget_and_the_cycle_rule_still_hold` (`crates/codegraph-cli/tests/probes/main.rs`, `explore_flow`), `the_flow_runs_through_every_symbol_the_query_names` (`explore_exact_targets.rs`), `a_symbols_flow_keeps_a_named_symbol_a_shorter_route_reaches_first` and `no_symbols_flow_goes_round_a_cycle` (`crates/codegraph-ui/tests/flow.rs`), `the_routes_a_node_keeps_are_bounded` and `a_better_route_keeps_the_place_its_node_was_reached_at` (`named_symbol_flow::tests`) |
| `c12a7b6a` query names in any script | **PARTIAL** | `hasCjk`, `splitAtCjkSwitches`, `meetsQueryWordFloor`, `isQueryNameToken`, `blankNonAsciiWords` and `isDistinctiveIdentifier` (`src/search/query-utils.ts` @ `461a5d87`); `flowTokens`, `exploreQueryTokens` (`src/mcp/tools.ts`) and `extractSymbolsFromQuery` (`src/context/index.ts`); `__tests__/cjk-query-tokens.test.ts` | the helpers of the same names in `crates/codegraph-graph/src/query/scoring.rs`; `flow_tokens` (`named_symbol_flow.rs`), which explore's `exact_symbol_tokens` now is (`crates/codegraph-mcp/src/engine.rs`); `extract_symbols_from_query` (`crates/codegraph-mcp/src/context.rs`) | the Flow and the named-symbol seeding read a name in any script, cut where Han, kana or Hangul meets another script, from two characters in those scripts and three elsewhere, still joined only by `.` or `::`; `codegraph context` takes non-ASCII names whole and counts a Han, kana or Hangul name as distinctive ([`mcp.md`](../mcp.md#tool-usage-notes), [`cli.md`](../cli.md#codegraph-context--task-context-as-markdown-or-json)); an ASCII query reads as before; no graph or schema change; MCP goldens unchanged | `pr1262_a_chinese_call_chain_leads_with_its_flow` (`probes`, `explore_flow`), `a_task_of_cjk_names_is_not_a_common_word_match` (`crates/codegraph-cli/tests/context_cli.rs`), `flow_tokens_read_names_in_any_script` and the ASCII-corpus guard `an_ascii_query_gives_the_same_flow_tokens` (`named_symbol_flow::tests`), `exact_symbol_tokens_read_names_in_any_script` (`engine.rs`), `the_query_s_names_in_other_scripts_are_taken_whole` and `a_cjk_name_the_query_spells_is_a_distinctive_one` (`context.rs`), `a_cjk_name_is_distinctive` (`scoring.rs`), `a_symbols_flow_reads_chinese_names` (`crates/codegraph-ui/tests/flow.rs`) |

Differences remain. The half of `c12a7b6a` not ported is its search terms,
left for the next round or for B 100 (#2789, which reads the same tokens).
Rust's `extract_search_terms` (`crates/codegraph-graph/src/query/scoring.rs`),
which scores a result's path against the query and counts the terms of
`codegraph context`'s low-confidence rule, keeps the rule it took in #1372,
where colby's `extractSearchTerms` took this commit's:

- It has no ASCII view (`blankNonAsciiWords`), so its ASCII-only compound
  pattern gives `ÉtatMachine run` a term `tatmachine` beside `état`, `machine`
  and `run`, the case `blankNonAsciiWords`'s comment names.
- It does not cut a word where Han, kana or Hangul meets another script:
  `NavMeshAgent类型` gives `navmeshagent`, `nav`, `mesh` and `agent类型`, where
  colby gives `agent` and `类型` in place of the last.
- It keeps a non-ASCII word from two characters in any script, where colby
  counts a word outside Han, kana and Hangul from three UTF-16 units:
  `получить данные на сервере` keeps `на`.

The last two are cases of colby's `__tests__/cjk-query-tokens.test.ts` (lines
39-56) that Rust answers differently. The names explore's query bound counts
against its 64 symbols stay ASCII-shaped too, so a Han, kana or Hangul word
counts there only as a term; colby counts them among the symbols, which
matters only past 64 names or 128 terms, and it is left with the search terms.
A name in a script other than Han, kana, Hangul or ASCII (`état`) is now a Flow
and seeding token, as in colby.

### 2026-12-12 — `fa03fa6b` (#3077), `9f379af7` (#3030) and `cc863616` (#3125) PORTED, with `7f6e4348`'s (#3248) budget rule: callers list every call site, a multi-definition `codegraph_node` answer spreads over languages and folders, and impact stops at a safety budget

The v1.6.4 audit recorded `fa03fa6b` (row 136) as `PARTIAL`, `9f379af7` (row
104) and `cc863616` (row 168) as `PORT`, and `7f6e4348` (row 245) as `N/A`
with its rule to carry into the `cc863616` port, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This change ports
the three commits and that rule; the audit rows stay as recorded. It is on the
branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `fa03fa6b` call sites | **PORT** | `getCallSites` (`src/graph/traversal.ts` @ `461a5d87`), `callSiteLines` and `formatCallSiteLines` (`src/graph/call-sites.ts`), `handleCallers`, `handleCallees`, `formatTrail`, `callSiteLocation` (`src/mcp/tools.ts`), the CLI's `callers`/`callees` (`src/bin/codegraph.ts`); `__tests__/callers-call-sites.test.ts` | `get_call_sites`, `call_site_lines`, `format_call_site_lines` (`crates/codegraph-graph/src/graph/call_site_rows.rs`); `handle_call_direction`, `call_list_entry` and `format_trail` (`crates/codegraph-mcp/src/engine.rs`); `related_report_for_symbol` and the callers JSON and text (`crates/codegraph-cli/src/main.rs`) | a caller reads at its call-site lines (ten in a list, three in the trail), a symbol that calls itself is marked, `callers --json` rows gain `lines` and `recursive` and each definition's `edges` keeps every edge ([`mcp.md`](../mcp.md#tool-usage-notes), [`cli.md`](../cli.md#callers-and-callees--call-site-lines)); `get_callers` and `get_callees` unchanged; no graph or schema change; `codegraph_callers.json` and `codegraph_node.json` recaptured ([`equivalence.md`](../equivalence.md)) | the five surface cases as `callers_prints_each_caller_at_the_lines_it_calls_from`, `a_symbol_that_calls_itself_is_listed_among_its_callers_as_calling_itself`, `callers_json_gives_each_row_its_lines_and_keeps_every_edge`, `codegraph_callers_and_callees_list_every_site_and_a_recursive_call` and `the_node_trail_shows_callers_at_their_sites_three_at_most_and_a_recursion_once`, with the guard `callers_json_keeps_its_earlier_keys_and_values` (`crates/codegraph-cli/tests/c_late_cli/call_sites.rs`); the two library cases as `call_sites_keep_one_row_per_caller_with_every_site` and `call_sites_list_neighbours_as_get_callers_and_get_callees_first_report_them` (`crates/codegraph-graph/tests/traversal.rs`); `callers_rows_keep_their_order_at_their_call_sites` (`golden_mcp.rs`) |
| `9f379af7` definitions past the caps | **PORT** | `definitionCapOrder`, `describeOmittedDefinitions` and the multi-definition branch of `handleNode` with its earlier body and list caps (`src/mcp/tools.ts` @ `461a5d87`); `__tests__/node-overload-spread.test.ts` | `render_ambiguous_node`, `definition_cap_order`, `describe_omitted_definitions` (`engine.rs`) | at most 16 bodies within 40,000 bytes, a body for each language that has none while the answer fits the 50,000-byte cap, at most 20 listed lines in cap order with or without code, the omitted ones named by language and folder ([`mcp.md`](../mcp.md#tool-usage-notes)); no graph or schema change; MCP goldens unchanged | the four fixture cases as `a_multi_definition_node_answer_renders_the_only_python_body_beside_the_overloads_that_fit`, `a_multi_definition_node_answer_gives_another_folder_an_early_line_and_names_the_rest`, `a_multi_definition_node_list_keeps_every_language_and_folder_in_twenty_lines` and `a_multi_definition_node_answer_that_fits_every_cap_reads_as_before` (`golden_mcp.rs`); the two unit cases as `definition_cap_order_puts_each_language_then_each_folder_first` and `omitted_definitions_are_named_by_language_and_folder_largest_first` (`engine.rs`) |
| `cc863616` impact safety budget | **PORT** | `getImpactRadius` and `getImpactRecursive` with `DEFAULT_IMPACT_MAX_NODES` and `DEFAULT_IMPACT_MAX_EDGES` (`src/graph/traversal.ts` @ `461a5d87`), `handleImpact`'s `impactOf` (`src/mcp/tools.ts` 3615-3647), `formatImpact`, the CLI's `impact` | `get_impact_radius`, `get_impact_radius_within`, `ImpactBudget` and `impact_recursive` (`crates/codegraph-graph/src/graph/mod.rs`); `format_impact` and `handle_impact` (`engine.rs`); `cmd_impact` (`main.rs`) | 10,000 symbols and 50,000 edges for the walk from each declaration, not configurable; `codegraph_impact` holds the merged walks of same-file overloads to the same budget, the CLI merges them with no further cap, as colby's CLI does; `codegraph_impact` says `(truncated at safety limit)`, the CLI warns on stderr and `--json` sets `truncated` per definition and overall when cut ([`cli.md`](../cli.md#the-safety-budget)); each read ordered by kind, dependent, line and column; no graph or schema change; `codegraph_impact.json` unchanged | `impact_stops_at_its_safety_budget_and_says_so`, `a_cut_impact_answer_is_the_same_on_every_run`, `an_impact_answer_under_the_budget_carries_no_truncation_mark`, `codegraph_impact_holds_merged_same_file_overloads_to_the_symbol_budget`, `codegraph_impact_holds_merged_same_file_overloads_to_the_edge_budget` and `cli_impact_merges_same_file_overloads_without_a_further_cap` (`call_sites.rs`); `impact_stops_at_its_node_and_edge_budgets_and_says_so`, `re_expanding_from_a_nearer_depth_spends_no_budget` and `a_cut_impact_keeps_the_same_dependents_whatever_the_insertion_order` (`traversal.rs`); `format_impact_says_when_the_walk_stopped_at_its_safety_limit` (`engine.rs`) |
| `7f6e4348` the budget after `contains` is dropped | **PORT** (the rule; the read itself was already unlimited) | `getIncomingEdgesExceptContains` and the post-read slice (`src/graph/traversal.ts` @ `461a5d87`); its two budget cases in `__tests__/graph.test.ts` | the same `impact_recursive`: a dependent's incoming `contains` edges are dropped in memory before the budget | a `contains` edge into a dependent never takes a slot or marks the answer truncated | `impact_budgets_after_dropping_contains_edges` (`traversal.rs`; the whole walk, the tight and the over case) |

Differences remain. Rust's answers keep their 50,000-byte cap where colby's
are 15,000 characters, so the body budget is 40,000 bytes, the same share
colby's 12,000 is of its cap, and an answer without code lists at most 20
definitions where colby lists all that fit its cap. A capped list also says
how to find what it left out (`codegraph_search` with `path:`). colby's
`getCallers` leaves the symbol itself out and the port's lists it, so the
call-site rows match `get_callers` with the recursive row included. A walk
re-expanding a symbol from a nearer depth spends nothing even when the edge
budget is used up, where colby's slice marks such an answer truncated; a
container's members spend the budget as in colby. The CLI's truncation warning
is printed with `--json` too.

### 2026-12-12 — `43a4f5b9` (#2833) and the explore half of `a944ec35` (#2655), `a0174cee` (#3144) and `79c25b76` (#3174) PORTED: a type's hierarchy holds its subtypes, and a type naming another type is not a hop of explore's ranking

The 2026-10-22 audit recorded `a944ec35` (row 47) as `PORT`, in
[`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md); the v1.6.4
audit recorded `43a4f5b9` (row 51), `a0174cee` (row 176) and `79c25b76` (row
199) as `PORT`, in [`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md).
This change ports `43a4f5b9` and the explore half of the other three; their
graph half, the `references` edges a Go struct's fields and a C, C++ or
Objective-C type's members declare, is B's. The audit rows stay as recorded.
It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `43a4f5b9` type hierarchy | **PORT** | `getTypeHierarchy`, `getTypeAncestors` and `getTypeDescendants` (`src/graph/traversal.ts` @ `461a5d87` 495-572): a visited set per direction; the hierarchy step of `findRelevantContext` (`src/context/index.ts` 1155-1213): the budget at every node and only the edges between kept nodes in both passes; `__tests__/graph.test.ts`, `__tests__/context.test.ts` | `GraphTraverser::get_type_hierarchy` (`crates/codegraph-graph/src/graph/mod.rs`); `type_hierarchy` and `expand_type_hierarchies` (`crates/codegraph-mcp/src/explore_gather.rs`), which explore and `codegraph context` share | a class, interface, struct, union, trait or protocol entry point brings its subtypes and implementors within a quarter of the node budget ([`cli.md`](../cli.md#codegraph-context--task-context-as-markdown-or-json), [`mcp.md`](../mcp.md#tool-usage-notes)); `codegraph context` lists them; no graph or schema change; MCP goldens unchanged | `type_hierarchy_returns_a_type_s_subtypes_and_implementors` and `type_hierarchy_from_pure_ancestor_returns_its_descendants` (`graph::tests`), `the_hierarchy_step_adds_an_interface_s_implementors_within_its_budget` and `the_hierarchy_step_keeps_no_edge_to_a_type_past_its_budget` (`engine.rs`), `the_hierarchy_step_brings_a_type_s_subtypes` (`crates/codegraph-cli/tests/context_cli.rs`) |
| `a944ec35` entry connection | **PORT** | `connectedToEntry` in `handleExplore` (`src/mcp/tools.ts` @ `461a5d87` 4995-5009): a `references` edge whose two ends are `TYPE_KINDS` declarations is skipped | `rank_files` (`crates/codegraph-mcp/src/explore_rank.rs`) | a Go alias or defined type, a TypeScript or Swift type alias, a Swift class or struct whose properties name types, a Dart class or enum whose fields name types and a Dart extension of a type no longer make those types one edge from an entry point, so those symbols score and render as the rest ([`mcp.md`](../mcp.md#tool-usage-notes)); no graph or schema change; MCP goldens unchanged | `a_references_edge_between_two_types_connects_neither_end` (`explore_rank::tests`), `pr2655_the_struct_a_go_alias_names_ranks_after_the_code_using_it` (`crates/codegraph-cli/tests/probes/main.rs`, `explore_ranking`) |
| `a0174cee`, `79c25b76` rank walk | **PORT** | `isCMemberTypeEdge` and the edges handed to `computeGraphRelevance` (`tools.ts` 5292-5296) | the walk's edges in `rank_files` | the walk leaves out a C, C++ or Objective-C type declaration's `references` edges; the index holds none of them until B's extractor change, so no answer changes today | `a_c_family_type_s_member_type_edge_carries_no_graph_mass` (`explore_rank::tests`) |
| `a0174cee`, `79c25b76` source windows | **N/A** | the windows `handleExplore` opens at an edge's line, which skip a C-family type's `references` (`tools.ts` 6902-6913) | none: the port clusters a file's source by its symbols' line ranges and opens no window at an edge's line ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md)) | — | — |
| `a944ec35`, `a0174cee`, `79c25b76` field and member type references | **DEFER** | the Go struct field walk (`goStructFieldTypeNames`) and the C, C++ and Objective-C member declarator walks | B (R5 for Go, R4 for C, C++ and Objective-C), with the extraction version | graph change | — |

The ranking rule reaches more than the Go aliases the audit names: a
TypeScript type alias that lists other types (`type HasJSDoc = ArrowFunction |
Block | …`) has a `references` edge to each, so a query about such an alias no
longer counts the types it lists as one edge from it. Swift and Dart
declarations have such edges too: a Swift `typealias` to the type it names, a
Swift class or struct to its properties' types, a Dart class or enum to its
fields' types and a Dart extension to its `on` type, so the rule changes answers in those languages as well.

### 2026-12-11 — `1890b10c` (#2783) PORTED: a window that cuts a body says which lines it left out, and an exact target's neighbours keep colby's order

The 2026-10-22 audit recorded `1890b10c` (row 97) as `PARTIAL`, in
[`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md). This
change ports the commit's first and third rules; its second is already met by
the port and its fourth does not apply. The audit row stays as recorded. It is
on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `1890b10c` a named definition before a search match | **PORT** | `byImportance` in `shrinkCluster` (`src/mcp/tools.ts` @ `1890b10c`; v1.6.4 7207-7213): protected, exact, spine, importance, named, shorter span, earlier start; `__tests__/explore-queried-oversize-symbol.test.ts` | `member_order` in `render_explore_file` (`crates/codegraph-mcp/src/engine.rs`), the order `shrink_to_members` and an exact cluster keep members in; a member is named when it is a named seed or one of the Flow's named nodes | which members an exact cluster keeps beside its target: a chain step before a more important neighbour, a named definition before a shorter search match of its importance. `shrink_to_members` keeps every protected member or windows the cluster, so the order changes nothing there. No graph or schema change; MCP goldens unchanged | `an_exact_cluster_keeps_a_named_member_before_a_shorter_search_hit` and `an_exact_cluster_keeps_a_spine_member_before_a_more_important_one` (`engine.rs`); `oversize_queried_a_named_name_outranks_a_search_hit_of_the_same_importance` (probes) |
| `1890b10c` a fragment does not spend the oversize guarantee | **ALREADY-HAVE** | the `droppedAskedFor` branch of `shrinkCluster` | the port's `shrink_to_members` never prices out a member the query asked for: when those overrun the room it windows the cluster from its head (CG-30), which starts at the first definition ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md)) | none | `oversize_queried_a_file_asked_for_by_path_renders_from_its_first_definition` (its first two assertions) and `oversize_queried_a_query_naming_the_one_liner_too_still_renders_the_function` (probes), green before this change |
| `1890b10c` the cut note | **PORT** | `elidedBodyNote`, `noteCutBodies` and `cutNoteOf` (`src/mcp/tools.ts` @ `1890b10c`) | `elided_body_note`, which the per-symbol view now shares, and `note_cut_windows` (`engine.rs`), on the windows `window_to_ceiling` gives a cluster and the head windows of an exact body; a file, module, namespace or component node over half its file, which the port's ranges keep, is never the definition a note names; a note is written only where explore reads its follow-up back as that file and exactly those lines, with no other word left over (`cut_note_reads_back`, and `query_reads_back` in `query_paths.rs` over the same file table the query's paths resolve against), so every path but the last in path order among paths that differ only in case, a root path under four characters, a path opening with a quote or bracket explore strips when what is left also names another file, and a path holding whitespace text output writes as it is get none | a window that ends inside a definition ends with ``… lines X-Y of `name` elided — codegraph_explore `path:X-Y` returns them``, paid for by its own last lines, so the note never makes its window longer; the bytes it frees go to gap names and to the files rendered after it, within the same per-file ceiling ([`mcp.md`](../mcp.md#tool-usage-notes)); no graph or schema change; MCP goldens unchanged | `oversize_queried_says_where_the_body_was_cut_and_how_to_get_the_rest`, `oversize_queried_a_file_asked_for_by_path_renders_from_its_first_definition`, `oversize_queried_a_named_name_outranks_a_search_hit_of_the_same_importance`, `oversize_queried_a_path_holding_a_space_names_no_query_that_cannot_reach_it`, `oversize_queried_a_path_differing_only_in_case_names_no_query_that_returns_the_other_file`, `oversize_queried_a_root_path_too_short_to_name_gets_only_the_gap_marker`, `oversize_queried_a_path_whose_opening_quote_a_query_strips_names_a_query_only_when_it_reads_back` and `oversize_queried_a_path_holding_an_escaped_whitespace_keeps_a_note_that_returns_the_lines` (probes); `a_cut_note_names_the_lines_left_out_and_is_paid_by_the_window`, `a_cut_note_stops_at_the_next_window_and_a_window_that_was_not_cut_has_none`, `a_window_that_reaches_its_source_end_is_not_noted`, `a_cut_note_names_the_innermost_member`, `a_cut_note_never_gives_up_a_focus_line`, `a_cut_note_never_cuts_a_member_the_window_shows_whole`, `a_cut_note_never_gives_up_its_members_first_line`, `a_window_shorter_than_the_minimum_goes_out_without_a_note`, `an_exact_body_cut_by_the_ceiling_says_where`, `a_cut_note_never_names_the_file_itself`, `a_window_of_a_path_holding_whitespace_goes_out_without_a_note`, `a_window_whose_follow_up_explore_reads_as_another_file_goes_out_without_a_note`, `a_per_symbol_window_names_no_query_for_a_path_holding_whitespace` and `a_per_symbol_window_names_no_query_explore_reads_as_another_file` (`engine.rs`); `a_follow_up_reads_back_only_as_its_one_file_and_span` (`query_paths.rs`) |
| `1890b10c` `renoteCutBodies` | **N/A** | a note written again after the session history drops the part behind it | the port's explore keeps no session history and drops no part after rendering it | — | — |
| `1890b10c` `isToolServed` | **N/A** | the trim footer and the dynamic-dispatch note name `codegraph_node` only when `tools/list` shows it | the port's default surface lists `codegraph_node` ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md)) | none | `oversize_queried_names_no_follow_up_tool_the_default_surface_does_not_list` and `oversize_queried_still_names_codegraph_node_when_the_tool_is_served` (probes) |

Of colby's nine cases, the port failed three before this change, all for the
missing note: the function asked for by name, its file asked for by path and
the function beside a docstring match. colby's `shrinkCluster` member rule
(CG-27), which would make the fragment rule reachable, stays left for the
next round ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md)).
The same change drops #2750 from KNOWN_DIFFS' explore list of commits left for
the next round: `f5dfa21f` ported it (the entry below), and this ledger's own
list no longer names it.

### 2026-12-11 — `f5dfa21f` (#2750) and `38dc3741` (#3024) PORTED, and the Nix option-path lookup of `7f325134` completed: a symbol written with its package resolves, and a qualified name ends on a scope boundary

The 2026-10-22 audit recorded `f5dfa21f` (row 88) as `PORT`, in
[`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md); the v1.6.4
audit recorded `38dc3741` (row 98) as `PORT`, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). The Nix lookup of
`7f325134` had reached explore's named symbols only, and OD-B47 left the rest
to the next round. This change ports the two commits and the rest of the Nix
lookup; the audit rows stay as recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `38dc3741` scope boundary | **PORT** | `matchesSymbol` stages 1 and 2 (`src/graph/symbol-lookup.ts` @ `461a5d87`): the canonical boundary suffix with `\` as a separator and the arity dropped, and a path qualifier for a type member only in Rust, Python and Go or when it is the type's own name; `__tests__/qualified-lookup-boundary.test.ts` | `matches_symbol_in` (`crates/codegraph-graph/src/symbol_lookup.rs`); the MCP engine's own copy of the matcher is deleted and `codegraph_node`, `codegraph_callers`, `codegraph_callees`, `codegraph_impact` and explore call the shared one (`crates/codegraph-mcp/src/engine.rs`); the CLI's `callers`, `callees` and `impact` through `lookup_symbol_targets` (`crates/codegraph-cli/src/symbol_targets.rs`) | which definitions a qualified name selects ([`mcp.md`](../mcp.md#tool-usage-notes), [`cli.md`](../cli.md#symbol-lookup-failures-and---strict)); query-time only, no graph or schema change; MCP goldens unchanged | the five matcher cases and the CLI and `codegraph_node` repro as `a_qualifier_names_a_whole_scope_not_the_end_of_a_longer_name`, `a_file_named_for_one_type_does_not_stand_for_another_type_it_holds`, `a_path_names_the_module_where_the_language_keeps_it_there`, `a_php_namespace_written_with_backslashes_reads_as_scopes`, `an_erlang_name_reads_past_its_arity` (`symbol_lookup::tests`), `callers_of_a_dotted_member_name_one_definition_and_its_callers` and `codegraph_node_on_a_qualified_member_returns_that_member_alone` (`crates/codegraph-cli/tests/c_late_cli/qualified_lookup.rs`); the Rust additions `a_lua_module_table_function_is_named_by_its_file_and_folders`, `a_luau_module_table_function_is_named_by_its_file_and_folders`, `a_lua_method_written_with_its_colon_reads_it_as_a_scope`, `a_lone_colon_reads_as_a_scope_in_every_language`, `a_name_holding_a_colon_is_matched_as_written_first`, `a_colon_spelling_the_search_leaves_out_is_found_by_the_name_after_its_colon` and `a_node_whose_qualified_name_is_the_query_is_named_as_written` (`symbol_lookup::tests`), `a_lua_module_function_is_named_by_its_module_path_on_every_surface`, `a_luau_module_function_is_named_by_its_module_path_on_every_surface`, `a_lua_method_written_with_its_colon_resolves_on_the_mcp_tools_and_the_cli`, `a_single_colon_reads_as_a_scope_in_every_language_on_the_mcp_tools_and_the_cli`, `a_name_holding_a_colon_is_matched_as_written_first_on_the_mcp_tools_and_the_cli`, `a_colon_spelling_the_search_leaves_out_is_found_by_the_name_after_its_colon`, `a_route_is_named_by_its_qualified_name_on_the_mcp_tools_and_the_cli`, `an_erlang_remote_call_names_its_module_function_on_the_mcp_tools_and_the_cli` and `a_gdscript_class_member_names_the_member_of_its_class_name_file` (`qualified_lookup.rs`) |
| `f5dfa21f` package then scope | **PORT** | `matchesSymbol` stage 3 and its Go clause step, `goPackageClause` and `goPackageReader` (`src/graph/go-package.ts`), `qualifiedSymbolMatches`' exact-name fallback; `__tests__/symbol-lookup-go-packages.test.ts` | stage 3 and `GoPackages` (`symbol_lookup.rs`), `qualified_symbol_matches`; the readers: the MCP engine's `go_packages` over `fresh_source`, the CLI's over `codegraph_core::containment` and `freshness::stat_matches`; explore's Flow through `resolve_named_symbol_flow_in` (`named_symbol_flow.rs`) | as above; a Go file's first 8 KiB read at query time, only where the clause decides the match | `a_package_then_the_scope_inside_it`, `the_package_and_the_type_both_stay_part_of_the_name`, `a_go_root_package_is_named_by_its_package_clause`, `the_package_clause_is_read_only_where_it_can_decide`, `a_go_package_clause_is_read_past_comments_and_build_constraints`, `a_package_qualified_name_finds_each_package_own_symbol`, `a_definition_the_search_leaves_out_is_found_by_its_name` (`symbol_lookup::tests`); `a_go_root_package_is_named_by_its_package_clause`, `explore_flow_names_a_root_package_symbol_by_its_package_clause` and the guards `a_package_clause_is_read_only_from_the_file_the_index_holds`, `a_package_clause_behind_a_link_out_of_the_project_is_not_read` (Unix) and `a_package_clause_behind_a_junction_out_of_the_project_is_not_read` (Windows) (`engine.rs`); `a_go_name_written_with_its_package_resolves_on_the_cli_and_the_mcp_tools` and the CLI guards of the same three kinds (`qualified_lookup.rs`) |
| `7f325134` Nix option paths in callers, callees, impact and exact targets (OD-B47) | **PORT** | `findAllSymbols`' Nix branch (`src/graph/named-symbol-flow.ts` @ `461a5d87`) | `nix_option_nodes` (`symbol_lookup.rs`), first in the MCP engine's `find_all_symbols` and in the CLI's `lookup_symbol_targets` | `codegraph_callers`, `codegraph_callees`, `codegraph_impact` and explore's exact targets name the option's Nix nodes; the CLI's targets are the same nodes, where colby's CLI has no Nix branch ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#nix-option-paths-in-symbol-lookups)) | `x14_an_option_path_names_its_nix_nodes_in_callers_and_impact` (`crates/codegraph-cli/tests/probes/main.rs`), `only_a_lower_case_dotted_path_reads_as_a_nix_option` (`symbol_lookup::tests`) |

Differences remain, listed under qualified symbol lookups in
[`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#qualified-symbol-lookups). The port reads a Go
file's `package` clause only from a file inside the project that matches the
index, where colby reads the current disk, so an edited or unreadable file is
judged by its path. A name holding a single colon is matched as written first,
and when that selects nothing its single colons read as `::` in every language
(`my_server:start/0`, `Account:deposit`, `pkg.mod:main`), where colby reads a
single colon as part of the name in every language; the MCP tools and the CLI
take such a name to the matcher as they take a qualified one. A Lua or Luau
member is also named by its module's file and folders, where colby lets a path
name a type member only in Rust, Python and Go. As written, a node whose
qualified name is the whole query is selected too (an Express or Go route, a
file by its path), which colby's matcher never selects. The CLI names a GDScript
`Class.member` by its `class_name` file before the matcher runs. The resolver's
partial qualified-name match (`name_matcher.rs`, OD-B29) is a separate rule and
still takes any ending.

### 2026-12-10 — `f67eafcb` (#3069) and `57dc7ae4` (#3018) PORTED, `89cd08fa` (#2804) PARTIAL: a pasted call finds its names, `path:` and `name:` find their match at any limit, and a long explore query searches a bounded number of words

The v1.6.4 audit recorded `f67eafcb` (row 128) and `57dc7ae4` (row 96) as
`PORT` and `89cd08fa` (row 4) as `PARTIAL`, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This change ports
the first two and the half of the third that changes output; the audit rows
stay as recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `f67eafcb` FTS syntax characters | **PORT** | `searchNodesFTS` (`src/db/queries.ts` @ `f67eafcb`): `( ) ^ " ' * :` become a space, as `::` does; `__tests__/search-special-characters.test.ts` | `fts_query` (`crates/codegraph-store/src/queries.rs`), which `search`, `codegraph_search`, explore and `codegraph context` go through | a query with such a character between two words finds both words; other queries build the same MATCH expression; no graph or schema change; MCP goldens unchanged ([`cli.md`](../cli.md#search-query-syntax)) | `search_fts_syntax_characters_separate_the_words_around_them`, `search_a_pasted_call_finds_the_function_it_names`, `search_a_pasted_call_reads_as_its_words_alone` and the guard `search_queries_without_a_character_between_words_are_unchanged` (`crates/codegraph-graph/tests/search.rs`); `pr3069_explore_answers_a_pasted_call_with_the_function_it_names` (probes) |
| `57dc7ae4` filters before each source's limit | **PORT** | `fieldFiltersOf`, `fieldFilterSql`, `readFilteredPage` and the candidate sources of `searchNodes` (`src/db/queries.ts` @ `57dc7ae4`); `__tests__/search-field-filters.test.ts` | `FieldFilters` and `filtered_page` (`crates/codegraph-store/src/queries.rs`) in `search_nodes_fts_filtered`, `search_nodes_like`, `search_all_by_filters`, `nodes_by_exact_name_nocase`, `nodes_by_exact_name_filtered` and `node_names_passing`; `search_nodes` (`crates/codegraph-graph/src/query/mod.rs`) hands them to every source, the explore seed names and infix seeds included (the infix seeds now keep to the `lang:` languages too, as every other source does), and keeps the final filter as a safety net before the cut | filtered `search` and `codegraph_search` results; a filter-only search honours its offset; every other unfiltered statement unchanged; no graph or schema change ([`cli.md`](../cli.md#search-query-syntax), [`mcp.md`](../mcp.md#tool-usage-notes)) | `search_filters_find_their_match_at_any_limit_whichever_source_finds_it`, `search_filters_page_with_an_offset_through_what_they_let_through`, `search_filters_fold_non_ascii_case_and_take_percent_and_underscore_literally`, `search_filters_or_within_a_filter_and_across_path_and_name`, `search_a_language_filter_narrows_the_definers_a_multi_segment_word_seeds` and the guard `search_filters_that_nothing_passes_find_nothing_and_unfiltered_search_is_unchanged` (`search.rs`); `a_language_filter_narrows_the_definers_a_multi_segment_word_seeds` (probes); `search_path_filter_finds_its_match_at_limit_one` (`golden_mcp.rs`) |
| `57dc7ae4` empty answer when no name or path can pass | **N/A** | `fieldFiltersCanMatch` checks the filters against the memoized name list and a memoized list of file paths | the port keeps no such lists across requests (each opens its own Store), and testing the filters against every node's path per request costs about what the sources' own reads do (0.45 s on typescript-large), so every source runs and finds nothing, as an unfiltered miss does | none: the answer is the same empty list | the `path:absent/` and `name:nosuchhandler` cases of the guard above |
| `89cd08fa` word bounds | **PORT** | `MAX_QUERY_SYMBOLS`, `MAX_QUERY_TERMS` and their `slice`s in `findRelevantContext` (`src/context/index.ts` @ `89cd08fa`); the "a long query searches a bounded number of words" cases of `__tests__/explore-long-query.test.ts` | `explore_search_query` (`crates/codegraph-mcp/src/engine.rs`) at the top of `explore_seed_search`, which explore and `codegraph context` share | a query that would drop a word is searched by at most 128 terms and 64 more of symbol names, code-shaped words first, counted as `fts_terms` (`crates/codegraph-store/src/queries.rs`) splits them, so a pasted JSON blob without whitespace is cut after its first terms; explore's search leaves out a term of one letter or digit, a term of digits alone and a contraction's end after a `'` that a syntax character cut off a longer word (`what's`, `retry:1,`, `"x":10.0,`, `should've`) and searches every other term whole (`Point.x`, `x86_64`), and a number word of its own as typed; a word of nothing but such terms goes whole beside a word that keeps something to search (`createSourceFile 12:5` is searched as `createSourceFile`); the query is parsed once, as typed, and the bounded text goes to the search with those filters (`search_parsed_nodes`, `crates/codegraph-graph/src/query/mod.rs`), so the `kind:`, `lang:`, `path:` and `name:` filter words are those typed, outside both bounds, and no word of the text becomes one; a query within both, a 16-symbol bag included, is searched byte for byte as before; no graph or schema change; MCP goldens unchanged ([`mcp.md`](../mcp.md#tool-usage-notes)) | `pr2804_a_plain_word_past_the_bound_of_a_long_query_is_not_searched` and the guards `pr2804_a_long_query_keeps_its_identifiers_wherever_they_are`, `pr2804_a_query_within_the_bound_searches_every_word` and `pr2804_search_answers_typos_misses_and_inner_words_as_before`, with `explore_and_context_keep_a_filter_of_one_letter`, `a_filter_after_a_long_paste_still_filters`, `a_quoted_word_holding_an_operator_keeps_the_filters_after_it`, `a_long_log_quoting_a_path_word_is_not_filtered_by_it`, `a_dotted_name_keeps_its_part_of_one_letter`, `a_pasted_list_of_points_is_searched_by_the_question_before_it`, `a_contraction_end_is_no_prefix_explore_searches` and `a_word_of_pieces_alone_beside_a_name_finds_what_the_name_finds` (probes); `a_long_paste_without_whitespace_gives_the_search_at_most_128_terms`, `a_long_log_gives_the_search_at_most_128_terms_and_64_names`, `a_long_log_quoting_a_filter_word_gives_the_search_no_filter`, `a_contraction_or_a_possessive_gives_the_search_no_one_letter_term`, `a_piece_is_a_whole_term_of_the_full_text_search`, `a_term_keeps_its_parts_of_one_letter_or_digit`, `a_number_a_syntax_character_cut_off_is_no_term`, `a_number_word_and_a_term_holding_a_letter_stay_whole`, `a_contraction_end_after_an_apostrophe_is_no_term`, `a_word_of_pieces_alone_goes_whole_beside_a_word_that_stays`, `a_word_holding_a_quote_keeps_the_filters_after_it`, `a_word_holding_a_quote_loses_its_pieces_as_any_word_does`, `a_query_read_in_place_parses_as_the_search_reads_it`, `an_identifier_keeps_its_part_of_one_letter_or_digit`, `a_filter_word_is_kept_whole_and_outside_the_bounds`, `a_quoted_filter_value_keeps_every_word_of_it`, `a_query_within_the_bounds_without_a_cut_off_letter_is_searched_byte_for_byte`, `a_query_within_the_word_bounds_is_searched_byte_for_byte`, `the_word_bounds_are_upstreams_64_names_and_128_terms`, `a_long_query_keeps_its_first_terms_and_its_code_shaped_words`, `a_long_query_of_other_tokens_still_keeps_its_first_symbol_names` and `code_shaped_words_have_a_hump_an_underscore_or_a_qualifier` (`engine.rs`); `fts_terms_split_at_whitespace_and_the_syntax_characters` (`queries.rs`) |
| `89cd08fa` per-word reads | **PARTIAL** | the name-substring index (`src/db/name-substring-index.ts`), the LIKE-miss check, the fuzzy name list and the path relevance cache, memoized per database change stamp; FTS joined on rowid | a read-only open keeps its infix scans and distinct names for the request (the 2026-12-06 entry below); the name-substring index, the LIKE-miss check, a fuzzy name list kept across requests, the rowid join and the path relevance cache are not ported | none | — |

The bounds apply to the one Rust search where colby cuts the lists of its
multi-channel search, so the terms are the full-text terms of the query's
distinct words rather than the parts, compounds and stems `extractSearchTerms`
gives, and the words either list keeps are searched together, once each, in
the order they come ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md)). A symbol name is a word whose core, its
surrounding punctuation trimmed, is shaped like an identifier, optionally
qualified with `::` or `.`; a word is code-shaped when it has a camel hump, an
underscore, a `::` or a `.` between two letters or digits. The filters' SQL
narrows rows with `instr(lower(column), value)` for a printable ASCII value and
lets any row with another character through, and Rust decides each row with the
same lowercase substring test the final filter used before; `EXPLAIN QUERY
PLAN` on typescript-large shows every filtered statement on the index its
unfiltered form uses.

### 2026-12-09 — `5da4a41d` (#2557), `98d722a4` (#3265) and `d5f883cb` (#3343) PORTED: explore counts the tests and examples the engine knows, Rust `#[cfg(test)]` callers included

The 2026-10-22 audit recorded `5da4a41d` (row 14) as `PARTIAL`, in
[`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md); the v1.6.4
audit recorded `98d722a4` (row 269) as `PORT` and `d5f883cb` (row 270) as
`PARTIAL`, in [`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This
change ports all three; the audit rows stay as recorded. It is on the branch
and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `5da4a41d` explore's low-value check | **PORT** | `isLowValue` in `handleExplore` (`src/mcp/tools.ts`): `isTestFile`, `(?:^\|/)__test__/`, `\bicons?\b` and `\bi18n\b` on the lowercased path; `__tests__/explore-low-value-tests.test.ts` | `is_low_value_file` (`crates/codegraph-mcp/src/engine.rs`): `codegraph_graph::query::scoring::is_test_file`, then the three patterns; explore's hard filter, rank penalty (`explore_rank.rs`) and dynamic-dispatch link order read it | explore's file choice and order ([`mcp.md`](../mcp.md)); no graph or schema change; `codegraph_explore.json` unchanged | `ext_is_low_value_file_is_the_engine_test_predicate_with_icons_and_i18n` and `ext_is_test_file_recognizes_an_e2e_directory` (`engine.rs`) |
| `5da4a41d` routing manifest filter | **PORT** | `isLowValueFile` (`src/db/queries.ts`): the generated set, `isTestFile`, `__test__/` (case-insensitive) and `isGeneratedFile` | `is_low_value_file` (`crates/codegraph-ui/src/api/routes.rs`), the viewer's `/api/routes` | which routes `/api/routes` lists ([`ui.md`](../ui.md#api)) | `test_suites_and_generated_handlers_are_low_value` (`routes.rs`) |
| `5da4a41d` dominant-file and `getTopRouteFile` filters | **N/A** | the same `isLowValueFile` | the port has no dominant-file detector in the store, and nothing in explore reads a top route file (KNOWN_DIFFS, explore) | — | — |
| `98d722a4` test callers in the blast radius | **PORT** | `isTestCode`, `inCfgTestModule`, `inCfgTestFile` (`src/graph/test-code.ts`); `testCodeReading` and the blast radius's per-caller split (`src/mcp/tools.ts`); the `implementations` command's `test` mark (`src/bin/codegraph.ts`); `__tests__/explore-blast-radius.test.ts`, `__tests__/rust-cfg-test-file.test.ts` | `codegraph_graph::testcode` (`TestCode`, `is_test_code`, `in_cfg_test_module`, `in_cfg_test_file`; `crates/codegraph-graph/src/testcode.rs`), over tree-sitter-rust's `mod_item` and the `attribute_item`s before it; `build_blast_radius` and `indirect_test_note` judge each caller with it, through `fresh_source` (`engine.rs`). The port has no `implementations` command yet; its `[test]` mark comes with that command's port (row 151, `08b187aa`, of the v1.6.4 audit), on the same module | the `tests:` and `tested via callers` text of explore's blast radius ([`mcp.md`](../mcp.md)); no graph or schema change | `explore_blast_radius_counts_a_cfg_test_module_file_as_a_test`, `explore_blast_radius_counts_an_inline_cfg_test_caller_as_a_test`, `explore_blast_radius_keeps_production_and_cfg_not_test_callers_out_of_the_tests`, `explore_indirect_test_note_counts_a_cfg_test_caller_two_hops_up`, `explore_blast_radius_counts_an_example_caller_as_a_test`, `explore_blast_radius_reads_a_root_tests_folder_and_a_two_extension_test_name_as_production` and the guards `explore_blast_radius_judges_a_drifted_caller_file_by_its_path` and, on Unix, `explore_blast_radius_does_not_read_a_parent_module_outside_the_project` (`golden_mcp.rs`); `testcode::tests` (codegraph-graph) |
| `d5f883cb` module file names | **PORT** | the identifier check and `(?:r#)?` in `inCfgTestFile` and `rustModDeclaration`; `__tests__/rust-test-file-names.test.ts` | `is_identifier` before any parent is read, and `r#` stripped from a declared name (`testcode.rs`) | as above | `a_file_named_like_no_identifier_is_no_module`, `reads_a_raw_identifier_declaration` (`testcode::tests`); `explore_blast_radius_reads_past_a_rust_file_named_like_no_identifier` (`golden_mcp.rs`) |

Differences remain, listed under explore in
[`KNOWN_DIFFS.md`](KNOWN_DIFFS.md). The port hands the Rust reading a file
only when it is inside the project, matches the index and is at most 256 KiB.
colby too reads no file a link takes outside the project, but it reads the
current disk at any size, so a file edited since the last sync, or a larger
one, is judged by the port by its path and qualified name alone where colby
may read a `#[cfg(test)]` in it. The port's narrow test predicate has no
rule for unit-test folders (`unittests/`, `<name>_unittest/`,
`<name>-unittests/` and the like), which colby's `isTestPath` has, so a
harness there with no test-like name stays in explore's answer; a repo-root
`testing/` or `__tests__/` folder, or a `.test.` name with two extensions
(`foo.test.d.ts`), is no test to either predicate. The port reads a module and
its `cfg` from the syntax tree, so it also finds a module written on its
attribute's line, reads a `cfg` with spaces inside, skips a `#[path]`
declaration and does not read a module inside a function body; a module whose
braces do not close is no test module to either.

### 2026-12-10 — `0b238452` and the MCP half of `c4ecf345` (#3403) PORTED: explore's `maxFiles` states the real default, and an OpenCode client reads the tool names the way OpenCode lists them

The v1.6.4 audit recorded `0b238452` (row 57) and `c4ecf345` (row 311) as
`PORT`, in [`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). The
installer half of `c4ecf345` landed on 2026-12-05 (#407, the entry below). This
change ports `0b238452`'s `maxFiles` text and the MCP half of `c4ecf345`; the
audit rows stay as recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `0b238452` explore `maxFiles` | **PORT** | `codegraph_explore`'s `maxFiles` in `src/mcp/tools.ts` @ `0b238452`: no `default`, and the description gives the size-based default (4 files below 150 indexed files, 5 below 500, 8 otherwise, 1–20) and the 13K–24K character cap | `crates/codegraph-mcp/src/tools_list.json`, upstream's description verbatim; the numbers are `get_explore_output_budget`'s (`explore_budget.rs`) and the handler's clamp (`engine.rs`) | `tools/list` drops `maxFiles.default` (12) and changes its description; MCP golden `tools_list.json` ([`equivalence.md`](../equivalence.md#v0580-regeneration-log)); no graph or schema change ([`mcp.md`](../mcp.md#tool-usage-notes)) | `schemas.rs` `explore_max_files_states_the_size_based_default` (no `default`; the counts, tier bounds and caps derived from the budget); `golden_mcp.rs` `tools_list_matches_upstream_names_and_schemas` and `rmcp_parity.rs` require the input schemas to equal the golden |
| `0b238452` explore `query` text | **N/A** | the same commit drops "no prior codegraph_search needed" because upstream's default tool list leaves `codegraph_search` out | Rust's `query` description has no such sentence, and its default tool list includes `codegraph_search` | none | none |
| `c4ecf345` MCP half | **PORT** | `isOpenCodeClient`, `withOpenCodeToolNames` (`src/mcp/opencode-tool-names.ts`), `OPENCODE_SERVER_KEY_NOTE` and `openCodeInstructions` (`src/mcp/server-instructions.ts`), `instructionsForClient` and `toolsForClient` (`src/mcp/session.ts`), and the proxy's local handshake (`src/mcp/proxy.ts`) | `is_opencode_client`, `OPENCODE_SERVER_KEY_NOTE`, `opencode_instructions` and `tools_for_client` (`crates/codegraph-mcp/src/opencode.rs`), `instructions_for_client` (`instructions.rs`); the rmcp handler's `initialize`, `discover` and `list_tools` (`rmcp_handler.rs`), the hand-rolled server's `initialize` and `tools/list` with `initialize_result_for(requested, client)` (`server.rs`), and the daemon proxy's local `initialize` and `tools/list` (`crates/codegraph-daemon/src/proxy.rs`) | a client whose `clientInfo.name` is `opencode` (any case, white space around it ignored) reads every tool name as `codegraph_codegraph_<tool>` in the instructions and the tool and parameter descriptions, with the server-key sentence under the title; tool names and every other client's bytes unchanged; new MCP golden `initialize_opencode.json`; no graph or schema change ([`mcp.md`](../mcp.md)) | `opencode.rs` and `instructions.rs` unit tests; `golden_mcp.rs` (`an_opencode_client_reads_the_tool_names_the_way_opencode_lists_them`, `other_clients_read_the_golden_handshake`, `initialize_opencode_matches_golden`); `rmcp_parity.rs` (the `initialize_opencode` fixture, `an_opencode_client_of_an_rmcp_session_reads_the_tool_names_the_way_opencode_lists_them`, `an_opencode_client_of_the_per_request_lifecycle_reads_the_tool_names_the_way_opencode_lists_them`); the proxy unit test `pump_host_to_daemon_names_the_tools_the_way_opencode_lists_them`; `crates/codegraph-cli/tests/proxy_e2e.rs` `an_opencode_client_reads_the_same_handshake_through_the_proxy_as_direct` |

The rewrite covers every name in `schemas::TOOL_NAMES`, as upstream's covers
every tool it defines. Upstream picks the text by the name the `initialize`
gave; the Rust handler also reads the name a 2026-07-28 request gives in its
`_meta`, so a client of that revision gets the same text from
`server/discover`, which carries the instructions there, and from `tools/list`.
The proxied `tools/list` the daemon answers is picked by the `initialize` the
proxy primed the daemon's session with, which is the host's own.

### 2026-12-09 — `f4c4dae9` (#3095) PORTED: `initialize` gives hosts the server's title and icon; the icon is this repository's mark

The v1.6.4 audit recorded `f4c4dae9` (row 146) as `PORT`, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md): every
`initialize` answer's `serverInfo` had only `name` and `version`, on the
direct path, the hand-rolled server and the daemon proxy alike. This change
ports the title and the embedded icon; the audit row stays as recorded. It is
on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `f4c4dae9` `serverInfo` title and one embedded SVG icon | **PORT** | `SERVER_INFO` (`src/mcp/session.ts` @ `f4c4dae9`): `title: 'CodeGraph'`, `icons: [{ src: 'data:image/svg+xml;base64,…', mimeType: 'image/svg+xml' }]`, no `sizes` (`@modelcontextprotocol/sdk` 1.18 typed it as a string), no `_meta.icons` and no icon on any tool; the daemon proxy answers with the same object; `__tests__/mcp-initialize.test.ts`, `__tests__/mcp-daemon.test.ts` | `server_info` (`crates/codegraph-mcp/src/server_info.rs`), which the rmcp handler's `get_info` and `initialize_result` both use; the hand-rolled server and the daemon proxy (`initialize_result_for`) answer with `initialize_result`. The SVG is a string constant, encoded once with `base64` 0.23, the version rmcp already uses (Cargo.lock gains no package) | `initialize` answers gain `serverInfo.title` and `serverInfo.icons`; `name`, `version`, `capabilities` and `instructions` unchanged; MCP golden `initialize.json` re-captured ([`equivalence.md`](../equivalence.md#v0580-regeneration-log)); no graph or schema change ([`mcp.md`](../mcp.md)) | `crates/codegraph-mcp/tests/golden_mcp.rs` (`initialize_matches_golden`) and `rmcp_parity.rs` (the initialize fixture) assert the title, the single icon and its keys `mimeType` and `src`; the `server.rs` unit tests `initialize_icon_is_svg_shapes_with_nothing_to_run_or_fetch` and `initialize_icon_is_the_site_logo_without_its_comment`; `crates/codegraph-cli/tests/rmcp_serve_direct.rs` requires the direct server's `serverInfo` to equal the proxy's; `proxy_e2e.rs` and the proxy unit test compare the proxy's answer with `initialize_result` |
| `f4c4dae9` the icon's image | **KEEP-RUST** | upstream's icon is its website's favicon (`site/public/favicon.svg`) on a light tile: three lines and three circles | the viewer's BrandMark (`ui/src/components/BrandMark.svelte`) as `docs/site/public/codegraph-logo.svg` serves it, without its comment: an outlined node, a filled node and the edge between them on a navy tile | the image differs from upstream's; the fields and their shape are the same | `initialize_icon_is_the_site_logo_without_its_comment` keeps the constant equal to the website's file |

The icon is KEEP-RUST because CodeGraph Rust is a separate product with its
own mark: its website and its viewer already show the BrandMark, and a host
that draws the server's icon should show that mark, not the upstream site's.
The unit test ports upstream's "nothing but shapes" check to this mark: only
`svg`, `rect` and `path` elements, and no `href`, `url(`, `<script`, `style` or
`on…` attribute. Which hosts show the title and the icon comes from upstream's
commit message (Codex keeps both for its app, opencode reads the title, and
Claude Code connects with them and keeps showing the configured name); it was
not checked here.

### 2026-12-09 — `v0.57.1` RELEASED: the 2026-12-05 to 2026-12-09 changes shipped

Release-please PR [#406](https://github.com/sunerpy/codegraph-rust/pull/406)
merged as `fb9767842f13217884245af42b09e2d376dde580` at 2026-12-09T12:15:17Z
UTC, and tag `v0.57.1` was cut at that exact commit.

- The merge has the tree of the PR's head `8f3f50e8`, `a422756d…`.
- Release-please rebuilt the PR on `7e6c0e89` (#431), the last change before
  the release commit. The bot's CI run
  [`48267169590`](https://github.com/sunerpy/codegraph-rust/actions/runs/48267169590)
  was re-run for the owner and passed on attempt 2. The PR was approved for
  the code owner and squash-merged at its head.
- Since `v0.57.0` the range holds the fixes #405, #407, #409, #411, #412,
  #413, #415, #417, #418, #419, #421, #422, #423, #424, #425, #426, #427, #428
  and #431, the dependency fix #416, the performance changes #408, #410 and
  #414, the test changes #404, #429 and #430 and the release record #403, each
  merged as one squash commit.
- What the 2026-12-05 to 2026-12-09 entries below record as on the branch and
  unreleased shipped here.

Release workflow run
[`48299683128`](https://github.com/sunerpy/codegraph-rust/actions/runs/48299683128)
passed all twelve jobs on its first attempt.

- The push of the release commit triggered it. Its CI gate passed over main CI
  run
  [`48299683130`](https://github.com/sunerpy/codegraph-rust/actions/runs/48299683130),
  whose required `CI Success` passed.
- The release was published at 2026-12-09T12:48:49Z UTC.
- The official `codegraph-0.57.1-x86_64-unknown-linux-musl.tar.gz` digest is
  `ebb691cfabb290fedc1e5fdd6021236060cfc08ab139990e8bd70208584b0ba8`. Its
  `codegraph` binary hashes to
  `25dbd3d417e413a211b322bfb9cc555ced03034c5ec95b4b4ee0a2a2866aa1b0`, and the
  release's `SHA256SUMS` to
  `260f46e95645d1614e4baeadefa798cda70a52cbe369ac6a2c445952e0595ac1`.

Black-box acceptance of the downloaded release, one script with 40 checks, all
passing:

- **Artifacts.** The release is not a draft or a prerelease, and its assets
  are the six archives and `SHA256SUMS`. `SHA256SUMS` and `gh attestation
  verify` passed for all six archives; every attestation names attempt 1 of
  run `48299683128` and the tag commit. The binary reports `codegraph 0.57.1`,
  and its `.comment` section names rustc 1.98.0. The old release the checks
  compare with is the official `v0.57.0` musl binary, whose digest the
  2026-12-04 release entry records.
- **Upgrade.** An index the official `v0.57.0` built reads as current and
  bound, and `status` and `search` write nothing. A `sync` of it re-indexes and
  publishes nothing, its state slot keeping its bytes, mtime and binding, and
  the result equals a fresh `init` (schema, extraction stamp and canonical
  graph). `v0.57.0` reads the indexes this release wrote as current and writes
  nothing. A cold daemon-mode MCP session serves a `v0.57.0` index as it is,
  and its daemon publishes nothing and rebuilds nothing.
- **This release's changes.** On a project of 2,400 files, the default tree
  answer of `codegraph_files` is not an error and ends with the truncation
  note, from a direct session and from the hand-rolled server, whose session
  lives on (#405). A linked `~/.codex/AGENTS.md` and `config.toml` stay links
  and the files they lead to get the section and the table, and a project
  install refuses a project `AGENTS.md` linked out of the project, leaving the
  file it leads to unchanged (#409). An `AGENTS.md` whose first line is a stray
  start marker keeps the user's notes byte for byte, and the Hermes install
  writes no `platform_toolsets`, drops an older `- mcp-codegraph` and keeps the
  user's own codegraph entry (#407). A project `skill uninstall` leaves a
  `SKILL.md` that links out of the project, or that is a FIFO, in place and
  reports it skipped (#431). `install.sh` without `CODEGRAPH_VERSION` verified
  the download, installed into `CODEGRAPH_INSTALL_DIR` and left the user's own
  `codegraph` alone (#423); its curl log shows that it took the tag from the
  releases/latest redirect without asking the API. The prompt hook injects
  nothing for a `yes` behind a `<system-reminder>` and still answers a question
  behind one, and while another process holds the index lock it exits 0
  silently within 2 s (#413).
  While another process holds the lock, `status` says `State:   syncing` and
  `status --json` names the writer `"sync"`, and `status --json` exits 0 in a
  folder whose name ends with byte 0xFF (#415). A `codegraph.db` of mode 000
  makes `search` exit 1 naming SQLite's code and what to check, the MCP answer
  adds `Retry the call once`, and mode 644 recovers (#418). In a direct session
  with a log file in the project root written every 100 ms, a source edit is
  still synced within 5 s (#417). A committed folder of mode 0644 makes
  `status --json` report its file modified, and the project is clean again at
  0755 (#419). Deprioritize rules of 90 nested `{a,b` braces and of 94,000
  nested `{a,` braces leave `search` exiting 0 with a warning, and
  `serve --mcp` answers `codegraph_status` and keeps running (#412). A saved
  trail is mode 0600, also after a second save replaces it, and `/api/source`
  answers a mode-000 file the index names with 200 and `showing: none` (#428).
  The suite does not check #408, #410, #411, #414, #416, #422, #424, #425,
  #426 and #427, which CI tests cover (#424's Windows case on Windows CI), the
  Windows-only #421, which Windows CI covers, or the test changes #404, #429
  and #430.
- **Kept.** The JSON of `search`, `callers`, `callees` and `impact` on a small
  project, and of `export` on it and on the TypeScript corpus, keeps every
  field `v0.57.0` gives and adds none, and no process the run started was left
  running.

### 2026-12-09 — A project uninstall deletes an agent file only where it would read it

Not an upstream port: a fix to the project fence that the 2026-12-06 entry
below added with `0abae119`; that entry stays as recorded. A project
uninstall or `skill uninstall` deleted the skill's `SKILL.md` and its
`.codegraph-skill.json` marker, and a project install or uninstall Kiro's old
steering file, without reading them. A link there was checked only at the
folder that holds it, and a file of another type only for its place, so a
link out of the project or into git metadata, a FIFO and a socket there were
deleted. `delete_file` now checks a deletion as a read is checked, on the path
itself and where a link leads (`check_within_project`, then `check_readable`):
such a file is left in place and reported `Skipped (left unchanged)` with the
note a read gives for it, and the command exits 0. A regular file in the
project is still deleted, and so is a link to one, itself; a global uninstall
deletes as before. Colby deletes Kiro's steering file unread at both
locations and has no skill command; the difference is listed under
[Installer in `KNOWN_DIFFS.md`](KNOWN_DIFFS.md#installer). There is no graph
or schema change. It is on the branch and unreleased.

The tests are in `crates/codegraph-cli/tests/installer.rs`
(`a_local_deletion_leaves_a_project_file_that_links_out_of_the_project_or_into_git_metadata`,
`a_local_deletion_still_deletes_a_project_file_and_a_link_to_a_file_in_the_project_itself`
and, on Unix,
`a_local_deletion_leaves_a_project_file_that_is_or_leads_to_a_fifo_a_socket_or_a_device`;
`a_project_file_that_leads_to_a_fifo_is_left_unread_and_unchanged` now checks
the skill's link on uninstall too) and in the `shared.rs` unit tests
`a_fenced_project_keeps_every_change_inside_it`,
`a_fenced_link_into_a_folder_not_made_yet_is_judged_by_where_it_would_lead`
and `a_fenced_project_reads_only_regular_files_and_says_why`.

### 2026-12-09 — the temp-file mode of `a565f215` PORTED: a saved trail is readable by its owner only

The 2026-12-04 entry below ported `a565f215`'s trail format and temp name and
left one difference: upstream creates the trail's temp file with mode `0600`,
and the Rust viewer gave it the default permissions. This change ports the
mode; the 2026-12-04 entry stays as recorded. It is on the branch and
unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `a565f215` trail temp file mode | **PORT** | `writeStoredTrail` (`src/ui-server/api/trail-store.ts` @ `461a5d87`) writes the temp file with `{ flag: 'wx', mode: 0o600 }`, then `renameSync` | `create_temp_file` (`crates/codegraph-ui/src/api/trails.rs`) sets `OpenOptionsExt::mode(0o600)` on Unix; Windows unchanged | a new trail and one a save replaces are `0600` on Unix; the index files beside them keep the default permissions; no graph or schema change ([`ui.md`](../ui.md#what-it-reads-and-what-it-writes)) | `crates/codegraph-ui/tests/trails.rs` (Unix `a_saved_trail_is_readable_by_its_owner_only`) |

The same branch changes four viewer behaviours that no upstream commit
changes, so the viewer now differs from upstream there
([`ui.md`](../ui.md#differences-from-upstream)). `/api/source` answers a file
the index names but cannot read with `showing: "none"` and a reason, where
upstream answers `internal`. A path whose real location cannot be resolved for
a reason other than its absence is refused saying its place could not be
checked, where upstream's `validatePathWithinRoot` calls it outside the
project; both refuse it. Saves and deletes in one viewer take a lock, so saves
that arrive together and choose the same new id no longer keep only the last;
upstream's save takes none. The trail bar's toast follows the save answer's
`replaced`, which matters only for the Rust rule that a save replaces a trail
of its name past the 200 the list reads.

### 2026-12-08 — `760e31f2` (#2939) PORTED: both installers read the latest release from the releases/latest redirect before the API

The v1.6.4 audit recorded `760e31f2` (row 80) as `PARTIAL`, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md): a pinned
`CODEGRAPH_VERSION` already got its `v` and asked nothing in both installers,
but neither read the `github.com/<repo>/releases/latest` redirect, so with the
API answering 403 `install.ps1` stopped with the raw `(403) Forbidden` and
`install.sh` with `could not resolve latest release`. Upstream's commit changes
only `install.ps1`; its `install.sh` got the redirect in the earlier #336. This
change ports the redirect to both scripts; the audit row stays as recorded. It
is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `760e31f2` redirect first, API fallback, friendly error | **PORT** (to `install.sh` too; the redirect is read rather than followed, except by busybox wget, and the tag is checked, KEEP-RUST, below) | `Resolve-CodeGraphVersion` between `# >>> Resolve-CodeGraphVersion` markers (`install.ps1`): a HEAD with `System.Net.HttpWebRequest` and `AllowAutoRedirect` off, the tag from `Location` by `/releases/tag/([^/?#]+)`, the API inside `try`/`catch`, a `throw` naming `CODEGRAPH_VERSION` when both fail; `__tests__/install-ps1-version.test.ts`; upstream `install.sh` (#336) follows the redirect with `curl -fsSLI -w '%{url_effective}'` | `Resolve-CodeGraphVersion` between the same markers (`scripts/install.ps1`); `redirect_of` (`curl -sSI -w '%{redirect_url}'`, GNU wget `-S --spider --max-redirect=0 --tries=1`, or busybox wget `-S --spider -T 15` when `wget --help` does not list `--max-redirect`) and `is_release_tag` (`scripts/install.sh`); the redirect request times out after 15 s | installer output only; downloads and the `SHA256SUMS` check unchanged; no graph or schema change ([README](../../README.md#verified-release-installer)) | `scripts/tests/install-latest.test.sh` (curl, GNU wget and busybox wget stand-ins, run by `make script-tests`); `scripts/tests/install-ps1-latest.test.ps1` (a loopback stand-in; pwsh and Windows PowerShell 5.1) |
| `760e31f2` a pinned version gets its `v` | **ALREADY-HAVE** | `if ($version -notmatch '^v') { $version = "v$version" }` (`install.ps1`) | both installers strip a leading `v` from `CODEGRAPH_VERSION` and download from `.../releases/download/v<version>/` | — | the `pinned_*` cases of both tests |

Differences remain. The installers read the tag from the 302's `Location`,
where upstream's `install.sh` follows the redirect to the tag page. busybox
wget, which has no `--max-redirect`, prints that `Location` and then follows
the redirect once, one more request (a GET of the tag page) than curl or GNU
wget makes. A tag read from the network is used only if it matches
`^v?MAJOR.MINOR.PATCH` with an optional `-` or `+` suffix of
`[0-9A-Za-z.-]`; anything else counts as no answer, so a malformed redirect tag
falls back to the API and a malformed API tag stops the install with the hint.
Upstream uses any tag, URL-unescaped. The PowerShell resolver returns the
version without its `v`, as the asset name needs, and uses a pinned
`CODEGRAPH_VERSION` as before, where upstream also trims it.
`codegraph self-update` still asks only the API, as before: its GitHub backend
already sends `GITHUB_TOKEN` or `GH_TOKEN` and, on failure, says how to
authenticate.

### 2026-12-07 — `63ca5681` (#2796) PORTED: an index SQLite cannot open names SQLite's code and what to check

The 2026-10-22 audit recorded `63ca5681` (row 106) as `PARTIAL`, in
[`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md): the port
already reported SQLite's error with the database's path, and an MCP tool call
already answered `isError`, but nothing said what to check, and nothing asked
the agent to retry once. This change ports the per-code hint and the retry-once
note; the audit row stays as recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `63ca5681` per-code hint | **PORT** (the recovery for `SQLITE_CORRUPT` and `SQLITE_NOTADB` is KEEP-RUST, below) | `HINTS` and `DatabaseOpenError` (`src/db/open-error.ts`): SQLite's name for the low byte of the extended code and one sentence for BUSY, PERM, READONLY, IOERR, CORRUPT, FULL, CANTOPEN and NOTADB; the Windows/WSL shared-index guidance wins its case (`toDatabaseOpenError`); `__tests__/sqlite-open-error.test.ts` | `sqlite_open_guidance` and `damaged_namespace_recovery` (`crates/codegraph-store/src/sqlite_open_guidance.rs`), printed on stderr after the error by the CLI's top level (`crates/codegraph-cli/src/main.rs`), including for `index --force` and `uninit --force`, whose `RebuildError::Store` and `UninitError::Store` wrap the Store error transparently; the WSL guidance (`crates/codegraph-store/src/wsl_shared_index.rs`) reads through the same two wrappers and still wins its case; the missing-database message of `resolve_required_project` takes its recovery from `damaged_namespace_recovery` too | one stderr line; exit status, stdout and JSON unchanged; no graph or schema change ([`troubleshooting.md`](../troubleshooting.md#sqlite-cannot-open-the-index)) | `sqlite_open_guidance::tests` (codegraph-store); `crates/codegraph-cli/tests/c_late_cli/db_open_errors.rs` (`a_database_this_process_may_not_open_says_what_to_check`, `a_text_file_in_place_of_the_database_names_the_recovery_that_works`, `a_damaged_database_names_the_recovery_that_works`, `rebuilding_or_removing_an_index_sqlite_cannot_read_says_what_to_check`, `an_index_directory_codegraph_dir_names_is_named_in_the_recovery_that_works`); `building_state_recovery_current_without_database_names_the_working_manual_remedy` (`batch_m_uninit.rs`); `an_io_error_from_a_rebuild_or_an_uninit_on_a_shared_default_index_explains_the_wsl_fix` (`wsl_shared_index::tests`) |
| `63ca5681` MCP retry-once note | **PORT** | `databaseOpenFailureText` (`src/mcp/tools.ts`): the open failure, then a retry-once note, for a `DatabaseOpenError` and not for the WSL guidance | `open_failure_message` (`crates/codegraph-mcp/src/roots.rs`), used by `execute_owned` (`rmcp_handler.rs`) and the stdio loop's `tools/call` (`server.rs`), and by `live_sync_failure_message` when a call's live synchronization cannot be prepared (the default daemon mode, whose daemon refuses such an index) and the index, opened once without waiting for a writer, fails with an error that has the SQLite hint or the WSL guidance; any other outcome, a writer holding the index included, keeps the live synchronization error | `isError` text only ([`mcp.md`](../mcp.md#error-channels)) | `execute_owned_open_failure_says_what_to_check_and_to_retry_once`, `a_project_whose_live_sync_fails_and_whose_index_cannot_open_says_what_to_check`, `a_project_whose_live_sync_fails_but_whose_index_opens_keeps_the_live_sync_error`, `a_project_whose_live_sync_fails_while_a_writer_holds_its_index_keeps_the_live_sync_error_at_once` (`rmcp_handler.rs`); `tools_call_open_failure_says_what_to_check_and_to_retry_once` and the three `tools_call_whose_live_sync_fails_*` tests (`server.rs`); `db_open_errors.rs` (`in_the_default_daemon_mode_a_call_naming_the_project_says_what_to_check`) |
| `63ca5681` path on the first statements' failures; the default project's failure reaching the tool call | **ALREADY-HAVE** | `DatabaseConnection.open`/`initialize` wrap the connection's first statements (`src/db/sqlite-adapter.ts`); `src/mcp/engine.ts` answers a default project's open failure instead of "no project loaded" | every `StoreError` SQLite variant (`Open`, `Configure`, `Migrate`, `ReadNamespaceBinding` and the rest) names the database (`crates/codegraph-store/src/connection.rs`); a default project's open failure answers `Failed to open project at <path>: <reason>` | — | `execute_owned_open_failure_returns_error_result`, `tools_call_open_failure_returns_engine_error_result` |
| `63ca5681` Node runtime wording | **N/A** | `NodeSqliteUnavailableError` (`src/db/node-sqlite.ts`) | no Node runtime: SQLite is linked into the binary | — | — |

Differences remain. colby's hint for `SQLITE_CORRUPT` says to run
`codegraph index`, and for `SQLITE_NOTADB` to move the file aside and run
`codegraph init`. Neither works in the port. On a current index whose database
SQLite cannot read, `codegraph index --force`, `init`, `sync` and
`uninit --force` all exit 1 and change nothing: the rebuild refuses a database
whose schema version it cannot read (OD-19). A database moved aside leaves a
current state without a database, which the same four commands refuse too. The
port's hint for both codes names the recovery it also gives for a current
state without a database: after confirming no CodeGraph process uses the index,
remove the database, its `-wal` and `-shm` files and both index-state slots, and
run `codegraph init`; the index directory and the user's `config.toml` and
`codegraph.json` in it stay. For an index directory other than `.codegraph` (one
`CODEGRAPH_DIR` names, or WSL's `.codegraph-wsl`) the command puts
`CODEGRAPH_DIR="<name>"` before `codegraph init`, so it rebuilds that directory
in a shell without `CODEGRAPH_DIR`. Because that command removes files, the port's MCP
answer adds, after the hint, that removing them is the user's decision and not
the agent's, as colby's WSL guidance (`wslSharedIndexGuidance`,
`src/mcp/tools.ts`) leaves setting `CODEGRAPH_DIR` and building the index to the
user ("don't do either yourself").
colby appends the hint to the error message; the port prints it on its own line
after the error, so the error text itself does not change.

### 2026-12-07 — the read commands' half of `475e56b2` (#2936) and `01873666` PORTED: read commands and `status` name the process writing the index

The v1.6.4 audit recorded `475e56b2` (row 75) and `01873666` (row 67) as
`PARTIAL`, in [`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). The
prompt hook's half of `475e56b2` was ported in the next entry down; this
change ports the read commands' half and `01873666`. The audit rows stay as
recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `475e56b2` read commands | **PORT** (for any process writing the index, an incremental sync included; the reader waits or refuses instead of reading a graph being built, KEEP-RUST) | the read commands' stderr line `An index rebuild ("codegraph index") is running in another process` while a live process holds `rebuild.pid` (`src/bin/codegraph.ts`; `__tests__/read-commands-during-rebuild.test.ts`) | `resolve_required_project` asks `probe_building_index` and refuses a running rebuild with `AnotherProcessRebuilding`; `open_for_read_command`, which `open_store` and `open_engine` (explore, node, context) use, tries the lease for `STATUS_LEASE_TIMEOUT`, names the writer on stderr (`IndexWriter`, `read_wait_note`) and waits the rest of `READ_LEASE_TIMEOUT` (`crates/codegraph-cli/src/main.rs`) | exit status and stderr only; no graph or schema change ([`cli.md`](../cli.md#read-commands-and-status-while-another-process-writes-the-index)) | `crates/codegraph-cli/tests/c_late_cli/reads_during_writes.rs` (`a_read_command_says_at_once_that_another_process_is_rebuilding_the_index`, `a_read_command_says_that_it_waits_for_another_processs_sync_then_answers`); `read_wait_tests` in the `codegraph` binary |
| `01873666` status during a rebuild | **PORT** (was `PARTIAL`; statistics are not read under a writer, KEEP-RUST) | `codegraph status` opens the index read-only and says a rebuild is running (`rebuildInProgress`), without the advice meant for an index at rest (`src/bin/codegraph.ts`; `__tests__/status-during-rebuild.test.ts`) | `cmd_status` reads the state slots once the 100 ms lease times out: `State: syncing` for `current`, `State: rebuilding` otherwise, and `writer` beside `rebuilding: true` (`IndexWriter`, `busy_status_fields`) | `status --json` adds `writer` while another process holds the lock; every other field keeps its value; no graph or schema change ([`cli.md`](../cli.md#read-commands-and-status-while-another-process-writes-the-index)) | `reads_during_writes.rs` (`status_names_the_sync_or_the_rebuild_that_holds_the_index`); `status_contract_tests::a_busy_status_keeps_rebuilding_true_and_names_the_writer` |

Differences remain, recorded in
[`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#reads-while-the-index-is-written). colby's
readers answer from the graph a rebuild is writing and are not blocked by a
sync; the port's readers read nothing while any process holds the index lock
exclusively, so during a rebuild a read command exits 1 at once, during a sync
it waits up to 30 s, and `status` reports `initialized: false` with no
statistics where colby reports `initialized: true` and the counts so far.
Rust's JSON key stays `rebuilding`, where colby's is `rebuildInProgress`.
colby's read fallbacks for an index an older schema wrote remain N/A: the
port's state gate refuses an older index instead of reading it.

The same change makes `status --json` give a path that is not valid Unicode,
such as a Linux folder name with a byte that is not UTF-8, lossily instead of
ending in a panic. That fix is Rust-only and has no upstream counterpart.

### 2026-12-07 — `c1744e7e` (#2798) and the prompt hook's half of `475e56b2` (#2936) PORTED: the prompt hook reads past system reminders and stays out while the index is written

The 2026-10-22 audit recorded `c1744e7e` (row 107) as `PORT`, in
[`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md); the v1.6.4
audit recorded `475e56b2` (row 75) as `PARTIAL`, in
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md). This change ports
`c1744e7e` and the prompt hook's half of `475e56b2`; the audit rows stay as
recorded. The read commands' half of `475e56b2`, a line on stderr while another
process writes the index, is not in this change. It is on the branch and
unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `c1744e7e` system reminders and other sessions' messages | **PORT** | `stripSystemReminders`, `SYSTEM_REMINDER_BLOCK` and `isCrossSessionMessage` (`src/directory.ts`); the hook's order in `src/bin/codegraph.ts`: strip the reminders, then skip an empty prompt and the three envelopes, before the gate | `strip_system_reminders`, `system_reminder_tag_len`, `is_cross_session_message_wrapper` and `is_whole_envelope`, which `is_agent_message_wrapper` now uses too (`crates/codegraph-cli/src/main.rs`); `cmd_prompt_hook` strips before the envelope checks, the gate, project resolution and explore | what the hook injects for a prompt with reminders in it or another session's message; no graph or schema change ([`cli.md`](../cli.md#--prompt-hook-detail), [`mcp.md`](../mcp.md#claude-prompt-hook-confidence-tiered-gate)) | `crates/codegraph-cli/tests/prompt_hook.rs` (`a_short_reply_after_desktop_reminders_is_silent`, `a_prompt_of_only_reminders_is_silent`, `a_question_after_reminders_is_explored_as_if_asked_alone`, `prose_after_a_reminder_gets_the_symbol_hint_not_an_explore`, `a_message_from_another_session_is_silent_alone_and_behind_reminders`, `a_question_that_mentions_the_cross_session_tag_is_answered`); `main.rs` unit tests (`cross_session_message_gate_takes_only_a_prompt_that_is_the_whole_envelope`, `reminders_in_front_of_the_prompt_are_dropped_however_they_are_separated`, `a_prompt_of_only_reminders_leaves_nothing`, `text_around_a_reminder_elsewhere_stays_and_envelopes_are_left_for_their_checks`, `text_between_two_reminders_stays`, `a_prompt_that_only_mentions_the_tag_is_left_alone`, `a_long_pasted_prompt_full_of_tags_is_scanned_in_linear_time`) |
| `475e56b2` prompt hook | **PORT** (for any process writing the index, an incremental sync included, not only a rebuild) | the hook's `isRebuildInProgress` check before `openIndexToRead` (`src/bin/codegraph.ts`) | `CodeGraphEngine::open_within` (`crates/codegraph-mcp/src/engine.rs`), which `CodeGraphEngine::open` now calls with the read commands' 30 s; `cmd_prompt_hook` opens with `STATUS_LEASE_TIMEOUT` (`crates/codegraph-cli/src/main.rs`) | the hook injects nothing while another process holds the index lock; no graph or schema change ([`cli.md`](../cli.md#--prompt-hook-detail), [`mcp.md`](../mcp.md#claude-prompt-hook-confidence-tiered-gate)) | `crates/codegraph-cli/tests/prompt_hook.rs` (`the_hook_stays_out_at_once_while_another_process_writes_the_index`) |

Differences remain. Upstream's hook stays out only while a live process holds
`rebuild.pid`, so it reads the index during a sync, which does not block
upstream's readers. In Rust a rebuild and an incremental sync both hold the
index lock exclusively while they write, and a reader waits for it, so the hook
tries the lock once for as long as `status` does, 100 ms, and stays out when it
does not get it: a prompt submitted during a sync gets no context. The hook
records no gate outcome (`noop-rebuild` is a telemetry counter, and telemetry is
excluded), and it never writes: upstream's one hook write, filling an empty
segment vocabulary, has no counterpart, since Rust derives the segments at
query time. Upstream's hook reads only a JSON payload: it is silent for stdin
that is not JSON and has no `--query`. Rust, as before this change, takes stdin
that is not JSON whole as the query, as it takes `--query`, and strips the
reminders from both too. From a payload Rust reads `prompt` and `cwd` only when
they are strings, where upstream converts any value with `String()`, so a
`prompt` or `cwd` that is a list of one string is read as that string there and
not here. Whitespace, after a tag name and in the trim, is Unicode
`White_Space`, as the subagent hand-back check already reads it, where
upstream's `\s` and `trim` also take U+FEFF and not U+0085.

### 2026-12-06 — A deprioritize rule that globset cannot compile or build is ignored

Not an upstream port: a Rust-side fix. A deprioritize rule, from
`[indexing].deprioritize` or `.codegraph/codegraph.json`, is compiled with
globset as up to three globs, and the rules are loaded for every
`codegraph search` and for every MCP tool call. Each glob that parsed became a
matcher through `Glob::compile_matcher`, which in globset 0.4.20 panics when the
glob's regex does not compile: braces nested too deeply for the regex parser
(from 84 levels when each holds two elements and a comma, 125 with a comma
alone, 250 with one element), or a regex over the size limit. One such rule
made `codegraph search` exit 101 and every MCP tool call for the project fail,
`codegraph_status` included: rmcp answered that the tool handler panicked, and
the hand-written server let the panic out of the session. Braces nested
thousands of levels deeper overflowed the stack of the thread loading the rules
while globset built the regex, which ends the process.

Each glob now compiles into a set that holds only it. A set reports a regex
that does not compile as an error, so that glob is skipped with the warning a
glob that does not parse already got (`ignoring invalid deprioritize glob`), and
the rule's other globs and the other rules still apply. Before any glob reaches
globset, a rule whose braces nest more than 200 deep is skipped whole with the
same warning; the depth is counted the way globset reads classes, and 200 is
the depth `affected --filter` already stops at. Braces with one element on
every level, nested 201 to 249 deep, compiled before and are skipped now. For
the options these rules use and the stored paths they are asked about, a
one-glob set matches what the glob's matcher matched, so a rule that compiled
before ranks the same, unless a limit skips it now: a rule longer than 4,096
bytes once normalized is skipped whole, and the rule that would take the rules
kept past 1,024 rules or 65,536 bytes in total is skipped with every rule after
it. It is on the branch and unreleased.

Upstream cannot fail this way (`461a5d87`; read, not run).
`extractPatternList` (`src/project-config.ts:284-300`) keeps the non-blank
strings; `currentMatcher` (`src/index.ts:263-271`) compiles them with
node-ignore 7.0.14 (`package-lock.json:2159-2160`) as gitignore lines, where `{`
is a literal character (node-ignore `index.js:461-462`); and compiling and
matching sit in a try/catch (`src/index.ts:280-299`, "Ranking must never take
the search down with it.") that ranks every path as usual for that request.
Upstream limits neither the length nor the number of the rules, so the three
limits are Rust's own: a rule past them is skipped here and applied upstream.
KNOWN_DIFFS records them as KEEP-RUST, with their reason. The rule syntax
itself differs: Rust has read the rules as globset globs since #255
(`036330cf`), where braces and classes are syntax, so the same text can be a
literal line upstream and an alternation here. That difference is older than
this fix, and the owner keeps it (OD-C87): KNOWN_DIFFS records it as
KEEP-RUST, with its reason.

The graph is unchanged, so there is no extraction-version bump and no golden
change; rules that compiled before match the same paths, but for those the
length, count or total limit skips now. Unit tests pin a rule that does not
compile, the 200-level limit and how the count reads classes;
`codegraph search` and `codegraph_status`, over rmcp and over the hand-written
server, answer for a project whose `config.toml` holds such a rule, and
`search` for one whose braces nest 30,000 deep.

### 2026-12-06 — A read-only open scans the node table for a name infix once

Not an upstream port: a Rust-side performance change. Explore looks the names
of a query up from its entry-point search, its exact targets and its Flow.
Each lookup goes through codegraph-graph's `search_nodes`, which seeds the
definers of a multi-segment name from `Store::seedable_nodes_by_name_infix`,
and that query reads every node of the seedable kinds and sorts the matches.
On typescript-large, a query naming two qualified symbols scanned the node
table six times, three times for each name. A query naming no multi-segment
symbol runs no such scan.

A read-only open now keeps each scan's answer by the lowercase needle and the
limit, and reads `distinct_non_file_node_names` at most once. Such a Store
queries the read-only image it deserialized and holds its shared lease until
it drops, so a second scan would read the same rows. Every MCP tool call,
viewer request and CLI command opens one of its own, so nothing it keeps
outlives the request. A writer's Store and a legacy open keep nothing. Each
limit is a scan of its own: the order ends at the start line, and SQLite
promises no order between rows that tie on all four keys, so a shorter answer
is not cut from a longer one. The two-name queries now scan twice. This takes
the scans each explore ran (OD-B75) off the list left for the next round. It
is on the branch and unreleased.

The graph and every answer are unchanged, so there is no extraction-version
bump and no golden change. The 32 golden corpora check identical, the MCP
structural goldens are unchanged, and explore's answers to the five measured
queries on typescript-large and express-medium are byte-identical before and
after. Store unit tests check one scan per needle and limit on a read-only
open, two limits as two scans, and a new scan after a write on a writer and on
a legacy open, and the same for the distinct names; engine tests check that
two engines keep their own answers and that an engine opened after a write
sees the node it added.

### 2026-12-06 — `0abae119` (#2768) PORTED: installer writes go through a linked file, and a project install writes only inside the project

The 2026-10-22 audit recorded `0abae119` (row 92) as `PORT`, in
[`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md). This change
ports it; the audit row stays as recorded. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `0abae119` linked files | **PORT** (a project location in a KEEP-RUST shape) | `atomicWriteFileSync`, `linkTarget`, `linkWriteError`, `removeFileUnlessLinked` and `removeMarkedSection` (`src/installer/targets/shared.ts`); the uninstall paths of `targets/claude.ts`, `targets/codex.ts` and `targets/copilot-cli.ts`; `refreshTargets` (`src/installer/index.ts`) and the refresh sweep (`src/bin/codegraph.ts`) | `atomic_write_file`, `refuse_a_folder`, `refuse_a_link_on_the_way`, `keep_permissions`, `link_target`, `resolved_as_far_as_it_goes`, `system_gives_up_on`, `link_write_error`, `remove_file_unless_linked`, `delete_file`, `ProjectWrites`, `check_within_project`, `is_git_metadata`, `check_readable` and `read_file` (`crates/codegraph-cli/src/installer/shared.rs`); `FileAction::Failed` (`types.rs`); every target's write and removal paths, and the skill's (`write_skill_to_dir`, `uninstall_from_dir`, `skill.rs`), report a write or deletion that fails (`targets/*.rs`); `run_install`, `run_uninstall`, `run_skill_install`, `run_skill_update` and `run_skill_uninstall` exit 1 once every agent was handled, and `run_skill_status` sets the same project fence and leaves unread a skill file a local install would not read (`installer/mod.rs`; `left_unread`, `skill.rs`); `Containment`, `OutsideReason` and `containment` moved unchanged to `crates/codegraph-core/src/containment.rs`, with the MCP wording kept in `crates/codegraph-mcp/src/outside_root.rs` | what install, `skill update` and uninstall do with a file that is a link: it stays a link and the file it leads to is written; a write that fails is reported and the command exits 1; on Unix a rewritten file keeps its permission bits; no graph or schema change ([`cli.md`](../cli.md#codegraph-install--uninstall--wire-up-ai-agents), [`mcp.md`](../mcp.md#codex-cli--global-and-project-local-config)) | `crates/codegraph-cli/tests/installer.rs` (`every_target_keeps_each_of_its_files_that_is_a_link_through_install_and_uninstall`, `linked_files_get_codegraphs_entries_next_to_the_users_and_uninstall_takes_only_those_out`, `a_relative_link_keeps_its_text_and_is_followed_from_the_folder_that_really_holds_it`, `a_link_to_a_missing_file_creates_it_and_a_link_into_a_missing_folder_is_an_error`, `a_link_to_a_file_in_a_read_only_folder_is_an_error_and_nothing_changes`, `uninstall_empties_a_linked_file_that_held_only_codegraphs_part_instead_of_deleting_the_link`, `a_refresh_that_cannot_write_through_one_agents_link_still_refreshes_the_others`, `a_config_folder_that_is_a_link_gets_its_files_inside_the_real_folder_and_keeps_the_link`, `a_link_to_a_file_on_another_volume_is_written_in_that_files_folder`, and for a project `a_project_file_that_links_out_of_the_project_is_left_alone_and_one_that_links_inside_is_written`, `a_project_link_to_a_file_or_folder_not_made_yet_outside_the_project_makes_nothing_there`, `a_project_legacy_file_that_links_out_of_the_project_is_left_alone_and_claude_stays_on_the_done_line`, `a_project_folder_that_links_out_of_the_project_gets_nothing_written_into_it`, `a_project_skill_folder_that_links_out_of_the_project_is_named_by_uninstall_and_skill_uninstall`, `a_project_link_into_git_metadata_is_left_alone_by_install_and_init`, `a_project_link_to_a_file_not_made_yet_in_git_metadata_makes_nothing_there`, `a_project_link_into_a_folder_not_made_yet_outside_the_project_is_left_alone`, `a_project_link_into_a_folder_not_made_yet_in_git_metadata_is_left_alone`, `a_folder_link_on_the_way_into_a_folder_not_made_yet_is_followed_to_where_it_leads`, `a_config_folder_that_links_into_a_folder_not_made_yet_fails_with_a_note_naming_the_link`, `a_config_folder_that_is_a_file_or_a_link_to_one_keeps_the_notes_it_had`, `a_project_file_that_leads_to_a_fifo_is_left_unread_and_unchanged`, `a_project_file_that_links_to_dev_zero_is_left_unread_and_unchanged`, `every_local_target_leaves_each_of_its_files_that_leads_to_a_fifo_unread`, `skill_status_reads_a_project_skill_file_only_where_a_local_install_would`, `skill_status_leaves_a_project_skill_file_that_links_to_dev_zero_unread`, and `a_skill_file_that_cannot_be_written_fails_the_command_and_the_other_agents_are_refreshed`, `a_skill_file_that_leads_to_a_folder_fails_before_anything_is_made_beside_the_folder`, `a_chain_of_forty_links_to_a_file_not_made_yet_is_written_through`, `a_chain_of_more_links_than_the_system_follows_or_a_loop_is_left_unread`, `a_skill_chain_through_a_folder_link_on_every_hop_counts_it_as_the_system_does`, `a_project_chain_through_a_folder_link_on_every_hop_counts_it_as_the_system_does`, `a_file_install_and_uninstall_rewrite_keeps_its_permissions_and_a_new_one_gets_the_defaults`, `a_global_file_that_leads_to_a_socket_is_still_read_as_it_was`); `shared.rs` unit tests (`a_dangling_chain_is_followed_hop_by_hop_from_each_links_real_folder`, `a_link_loop_is_an_error_that_names_the_link_and_writes_nothing`, `a_chain_of_forty_links_is_followed_to_its_end_and_one_of_forty_one_is_not`, `a_temporary_name_that_is_taken_is_never_written_through`, `a_write_whose_file_is_a_folder_fails_before_anything_is_made`, `without_a_fence_a_link_is_written_through_wherever_it_leads`, `a_fenced_project_keeps_every_change_inside_it`, `a_fenced_link_into_a_folder_not_made_yet_is_judged_by_where_it_would_lead`, `a_chain_of_links_to_a_folder_not_made_yet_on_the_way_is_followed_link_by_link`, `a_loop_on_the_way_or_more_links_in_all_than_the_limit_writes_nothing`, `a_chain_whose_links_lead_through_a_folder_link_counts_it_on_every_hop`, `where_a_folder_chain_through_a_folder_link_leads_counts_it_on_every_hop`, `the_systems_too_many_levels_of_links_is_told_apart_from_other_errors`, `a_folder_link_on_the_way_that_leads_nowhere_fails_the_write_and_names_it`, `a_fenced_project_leaves_its_git_metadata_alone_whatever_the_case_of_the_name`, `a_fenced_project_reads_only_regular_files_and_says_why`, `the_fence_is_lifted_when_dropped_and_only_on_its_own_thread`) |

Differences remain. A project install, uninstall or refresh neither reads
nor changes a file whose real location is outside the project or in git
metadata in it, and reads only regular files there, where upstream reads and
writes through every link; this is kept on purpose and listed under
[Installer in `KNOWN_DIFFS.md`](KNOWN_DIFFS.md#installer), as is the next one.
On Unix a file a write replaces keeps its permission bits, where upstream's
new temporary file takes the default ones. A write or deletion
that fails, the skill's files included, is reported `Failed (left unchanged)`
for its file with a note, the other agents are still handled, and install,
uninstall and the `skill` commands exit 1 at the end; upstream's install and uninstall stop at the first write that throws
and exit 1, and only its refresh sweep carries on. A write that fails without
a link, such as one into a folder that can't be made, is reported the same way
with the error, where it was dropped before. Rust has no `codegraph upgrade`
refresh (`codegraph self-update` does not touch agent files), so upstream's
`upgrade.test.ts` case is covered by the `skill update` case. Upstream's two
tests that simulate a link by spying on `lstat`, `realpath` and `readlink`,
for machines that can't make file links, have no Rust counterpart: on such a
Windows machine the real-link tests print why they are skipped. The temporary
file is always created new beside the file it replaces, with a counter after
the process id when that name is taken, and none is made when the file to
replace is a folder, or a link leads to one: the write fails first, where
upstream makes the temporary file beside the folder and removes it when the
rename fails. The chain of links is followed as upstream's `linkTarget`
follows it, up to 40 links. For the project check, which upstream does not
have, where a chain that ends in a folder not made yet would lead is worked
out through any folder link on the way, and those links count toward the
same 40. On Linux the system's own lookup, which upstream's `linkTarget` does
not consult, decides first: a chain it gives up on, the links in each link's
own path counted too, has too many links. A file in a folder that is a link
leading nowhere yet is refused before any folder is made, with the note of a
link into a folder that does not exist, where upstream's write fails making
the folder with the system's error.

### 2026-12-05 — A declaration's decorators are found without numbering its siblings

Not an upstream port: a Rust-side performance change. To find the decorators
written before a function, class, method or property declaration, the walker
numbered its parent's named children from the first until one started where
the declaration did, collected them all, and looked back from that index. Each
declaration walked its parent's whole list of named children, so the work in a
file, class body or function body grew with the square of the number of
declarations it holds. ArkTS's decorator names, read for structs, fields,
methods and functions, were found the same way. Upstream's
`extractDecoratorsFor` numbers the siblings from the first in the same way
(`src/extraction/tree-sitter.ts:7529-7552` at `461a5d87`; read, not run), so
there is no upstream fix to port.

Both lookups now start from the declaration itself.
`named_sibling_before_run` (`crates/codegraph-extract/src/walker.rs`) takes
the declaration's previous named sibling, and the decorators are read
backwards from there with `prev_named_sibling`. A tree-sitter node keeps no
link to its parent, so each `prev_named_sibling` call walks down from the root
of the tree; a declaration makes one such call, plus one per decorator. Where
error recovery left a zero-width node, as the declaration or as the named
sibling right before it at the same byte, the helper scans the parent's named
children as before: tree-sitter 0.27.1's `prev_named_sibling` can skip the
named siblings before a zero-width node that ends a hidden node that is not
empty (for the missing name in Dart's `void f(@A final) {}` it answers `None`,
not the annotation). The decorator kinds, the stop at the first sibling of
another kind, the declaration's own children, the `modifiers` descent and the
Dart wrappers are unchanged. It is on the branch and unreleased.

The graph is unchanged, so there is no extraction-version bump and no golden
change. The 32 golden corpora check identical, and fixtures with decorators in
13 languages, with syntax errors, and with thousands of declarations under
one parent index to the same canonical nodes, edges, references, files and
schema as before. A unit test checks the helper against the scan it replaces
over every node of TypeScript, Python, Java, ArkTS, C# and Dart trees with
decorators and syntax errors: two put a zero-width name right before the
parameters or the body, and the Dart one leaves the missing name above.

### 2026-12-05 — `d6e8c91e` (#2765), `0de94978` (#2771), `7dfef845` (#2774) and the installer half of `c4ecf345` (#3403) PORTED: the installer keeps the user's text and entries

The 2026-10-22 audit recorded `d6e8c91e` (row 91) and `7dfef845` (row 95) as
`PORT` and `0de94978` (row 94) as `PARTIAL`, in
[`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md); the v1.6.4
audit recorded `c4ecf345` (row 311) as `PORT`. This change ports the three
installer commits and the installer half of `c4ecf345`, so `0de94978` is now
`PORT`; the audit rows stay as recorded. The MCP half of `c4ecf345`, the
instructions and tool descriptions an OpenCode client gets, is not in this
change. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `d6e8c91e` instructions section | **PORT** | `findMarkedSections`, `replaceOrAppendMarkedSection`, `stripMarkedSections` and `removeMarkedSection` (`src/installer/targets/shared.ts`) and `removeRulesEntry` (`targets/cursor.ts`): a marker counts only alone on its line, each end marker closes the nearest start marker, the first section is rewritten in its own line breaks, later sections are removed, and an append keeps the existing bytes | `find_marked_sections`, `with_marked_section`, `strip_marked_sections` and `remove_marked_section` (`crates/codegraph-cli/src/installer/shared.rs`), used by install, the `skill update` refresh and its preview (`instructions_entry_action`), uninstall, and `remove_rules_entry` (`targets/cursor.rs`) | which bytes install, `skill update` and uninstall change in `CLAUDE.md`, `AGENTS.md`, `GEMINI.md` and a stale Cursor rules file; no graph or schema change ([`cli.md`](../cli.md#codegraph-install--uninstall--wire-up-ai-agents)) | `shared.rs` unit tests (`a_stray_start_marker_on_the_first_line_keeps_the_text_below_it`, `a_stray_start_marker_with_no_section_after_it_gets_one_appended_and_keeps_its_text`, `a_marker_quoted_in_a_sentence_is_the_users_text_not_a_section_edge`, `a_lone_end_marker_no_longer_makes_every_install_append_another_section`, `two_sections_keep_the_first_drop_the_duplicate_and_keep_the_text_between`, `a_crlf_file_stays_crlf_and_a_current_crlf_section_is_unchanged`, `a_file_without_a_final_newline_keeps_that_shape`, `appending_keeps_every_existing_byte_and_only_adds_line_breaks`, `a_byte_order_mark_survives`, `uninstall_removes_only_the_section_never_the_text_after_a_stray_start_marker`, `uninstall_removes_every_section_keeps_crlf_and_leaves_stray_markers_alone`, `the_preview_reads_sections_the_way_the_install_writes_them`); `cursor.rs` `a_stray_start_marker_above_the_section_never_takes_the_users_rules_with_it`; `crates/codegraph-cli/tests/installer.rs` `refresh_and_uninstall_change_only_the_section_of_each_instructions_file` (Claude Code, Codex, Gemini and opencode) |
| `0de94978` Codex table | **PORT** (the audit's `PARTIAL`: an indented header and header-shaped text inside a multiline string were already found) | `scanTomlStatements`, `layoutOf`, `upsertTomlTable`, `removeTomlTable` and `tomlDefinesTable` (`src/installer/targets/toml.ts`), `writeMcpEntry` and `uninstall` (`targets/codex.ts`), and the uninstaller's notes (`src/installer/index.ts`) | `scan_toml_statements`, `layout_of`, `upsert_toml_table` (with `TomlUpsert::Conflict`), `remove_toml_table`, `contains_toml_table` and `toml_table_in_parent_value` (`shared.rs`); `write_mcp_entry` and `uninstall` (`targets/codex.rs`); `run_uninstall` prints a target's notes (`installer/mod.rs`) | what install and uninstall write to `config.toml`, a note for an entry left as written or a shape that can't take a table, and uninstall notes; no graph or schema change ([`cli.md`](../cli.md#codegraph-install--uninstall--wire-up-ai-agents), [`mcp.md`](../mcp.md#codex-cli--global-and-project-local-config)) | `shared.rs` unit tests (`a_table_header_written_any_valid_way_is_replaced_in_place_once_and_removed` with the eight header forms, `a_crlf_config_stays_crlf_and_an_up_to_date_crlf_table_is_unchanged`, `a_second_table_the_old_install_appended_is_removed_so_the_file_parses_again`, `look_alikes_are_never_taken_for_the_table`, `a_sub_table_is_kept_by_install_and_removed_with_the_table`, `a_comment_heading_the_next_table_stays_with_it`, `an_entry_written_with_dotted_keys_or_inline_gets_no_second_table_and_uninstall_removes_it`, `mcp_servers_set_as_a_value_or_an_array_of_tables_gets_no_table_added`, `codegraph_inside_an_inline_mcp_servers_table_is_left_alone`); `installer.rs` (`codex_finds_an_indented_table_through_install_reinstall_refresh_and_uninstall`, `codex_keeps_a_crlf_config_crlf_through_install_and_uninstall`, `codex_leaves_an_entry_written_with_dotted_keys_as_written_and_says_so`, `codex_refuses_a_table_beside_an_inline_mcp_servers_and_leaves_the_config_alone`, `codex_uninstall_says_it_cannot_remove_codegraph_from_an_inline_mcp_servers`) |
| `7dfef845` Hermes | **PORT** | `targets/hermes.ts`: no `platform_toolsets` write, `healCliToolsetEntry`, `upsertCodeGraphServer` that keeps the user's entry, `findCodeGraphServer` for any key form, `splitText` and `joinText` that keep the line breaks, and a write only on change | `crates/codegraph-cli/src/installer/targets/hermes.rs`: `heal_cli_toolset_entry`, `upsert_codegraph_server`, `find_codegraph_server`, `split_text`, `join_text`, `remove_cli_toolset_entries` | what install and uninstall write to `config.yaml`; `--print-config hermes` no longer prints `platform_toolsets`; no graph or schema change ([`cli.md`](../cli.md#codegraph-install--uninstall--wire-up-ai-agents)) | `hermes.rs` unit tests (`a_fresh_install_writes_the_server_and_no_platform_toolsets`, `install_adds_the_server_and_leaves_platform_toolsets_alone`, `the_mcp_codegraph_line_an_earlier_install_added_is_taken_out`, `a_toolset_line_the_user_removed_is_not_put_back_and_the_file_is_not_rewritten`, `in_an_allowlist_mcp_codegraph_becomes_codegraph`, `an_allowlist_that_leaves_codegraph_out_is_left_alone_with_a_note`, `a_customized_entry_is_kept_byte_for_byte`, `an_entry_missing_command_or_args_gets_only_those_at_its_own_indent`, `a_four_space_indented_mcp_servers_gets_the_new_entry_at_four_spaces`, `an_entry_written_on_one_line_or_with_a_quoted_key_is_found`, `a_one_line_mcp_servers_mapping_is_refused_and_an_empty_one_becomes_a_block`, `codegraph_inside_a_one_line_mapping_is_left_as_written_and_uninstall_says_so`, `a_crlf_config_stays_crlf`, `uninstall_removes_the_server_and_any_codegraph_toolset_name_and_keeps_the_rest`, `install_reads_the_pyyaml_list_at_the_same_indent`, `uninstall_reverses_the_install_on_a_pyyaml_default_config`) |
| `c4ecf345` installer half | **PORT** (the MCP half is not in this change) | `OPENCODE_INSTRUCTIONS_BLOCK` (`src/installer/instructions-template.ts`), `upsertInstructionsEntry(file, block)` and `blockToWrite` (`targets/shared.ts`), `targets/opencode.ts`, and `openCodeToolName` and `withOpenCodeToolNames` (`src/mcp/opencode-tool-names.ts`) | `opencode_tool_name` and `with_opencode_tool_names` (`crates/codegraph-mcp/src/opencode.rs`); `OPENCODE_INSTRUCTIONS_BLOCK`, `block_for` and `upsert_instructions_entry(path, block)` (`shared.rs`); `AgentTarget::managed_instructions_block` (`types.rs`) with opencode's override (`targets/opencode.rs`) | opencode's `AGENTS.md` section, and a shared `AGENTS.md` that keeps it; no graph or schema change ([`cli.md`](../cli.md#codegraph-install--uninstall--wire-up-ai-agents)) | `opencode.rs` unit tests in codegraph-mcp; `shared.rs` `opencode_block_names_each_tool_the_way_opencode_lists_it` and `the_plain_block_keeps_an_opencode_block_it_finds_and_replaces_any_other`; `installer.rs` (`opencode_writes_its_block_naming_the_tools_the_way_opencode_lists_them`, `opencode_replaces_the_plain_block_an_earlier_version_wrote_and_keeps_the_users_text`, `skill_update_moves_an_opencode_install_onto_its_block_once_and_keeps_the_users_text`, `a_project_agents_md_shared_with_another_agent_settles_on_opencodes_block_in_either_order`, `another_agent_leaves_opencodes_block_in_a_crlf_file_byte_for_byte`, `another_agent_still_replaces_any_other_block_with_its_own`) |

Five differences remain. A config that can't take CodeGraph's entry without
being rewritten, a Codex `mcp_servers` set as a value, an inline table or an
array of tables, or a Hermes one-line `mcp_servers` mapping that holds other
servers, is reported `Skipped (left unchanged)` with a note and the command
exits 0, as an unparseable JSON config already is, with the agent named apart
from the install summary's `Done!` line; upstream throws and the CLI exits 1.
The target's other files are still written, so the notes do not say that
nothing changed. Rust has no `install --refresh`: `codegraph skill
update` refreshes the instructions, through `managed_instructions_block` for
opencode, and a re-install refreshes everything. A byte-order mark is allowed
before a marker only at the start of the file, where upstream accepts U+FEFF
anywhere before it on its line. Rust's plain section names four MCP tools, so
opencode's section rewrites every name in `schemas::TOOL_NAMES` and its
sentence says "every tool above" where upstream's says "this tool"; its last
clause is upstream's. The shared-file case covers Codex and Zuno, the Rust
targets that write the project's `AGENTS.md`; Rust has no Droid, Kimi or Pi
target. Hermes's handling of `platform_toolsets` (0.22.2 rejecting the name,
0.22.4 reading it as an allowlist) is taken from upstream's commit message and
the hermes-agent source it cites, not checked against Hermes here. Two more
differences are kept on purpose, in the same files, and listed under
[Installer in `KNOWN_DIFFS.md`](KNOWN_DIFFS.md#installer): a file the installer
can't read as UTF-8 text is left unchanged with a note, where upstream decodes
it lossily and writes it back, and a byte-order mark before the first line of
`config.toml` or `config.yaml` no longer hides that line, which upstream still
misses.

### 2026-12-04 — `v0.57.0` RELEASED: the 2026-12-03 and 2026-12-04 ports shipped

Release-please PR [#391](https://github.com/sunerpy/codegraph-rust/pull/391)
merged as `e79a5beace2c70996c6bca796335d54f5f6f7afe` at 2026-12-04T17:35:05Z
UTC, and tag `v0.57.0` was cut at that exact commit.

- The merge has the tree of the PR's head `7b3701d`, `b539a28…`.
- The bot's CI run
  [`47340400500`](https://github.com/sunerpy/codegraph-rust/actions/runs/47340400500)
  was re-run for the owner. Attempts 2, 3 and 4 each lost `macOS Watcher` to
  GitHub's macOS arm64 runner capacity ("not acquired by Runner of type
  hosted"), and the third re-run of the failed jobs passed (attempt 5, all
  green). The PR was approved for the code owner and squash-merged at its head.
- Since `v0.56.3` the range holds the feature #395, the fixes #389, #390, #393,
  #394, #396, #398, #399, #400 and #401, the test change #392 and the release
  record #388, each merged as one squash commit.
- What the four 2026-12-03 and 2026-12-04 PORTED entries below record as on
  the branch and unreleased shipped here, as did #393's project containment,
  which Current alignment describes.

Release workflow run
[`47388573154`](https://github.com/sunerpy/codegraph-rust/actions/runs/47388573154)
passed all twelve jobs on its second attempt.

- The push of the release commit triggered it. On the first attempt
  `Build aarch64-apple-darwin` lost its runner to the same macOS arm64
  capacity and was cancelled, so `Attach release assets` and `Publish Release`
  were skipped and nothing was published. The re-run of the failed jobs built
  it and ran those two; the other nine jobs kept their first-attempt results.
- Its CI gate passed over main CI run
  [`47388573068`](https://github.com/sunerpy/codegraph-rust/actions/runs/47388573068),
  whose required `CI Success` passed.
- The release was published at 2026-12-04T18:20:50Z UTC.
- The official `codegraph-0.57.0-x86_64-unknown-linux-musl.tar.gz` digest is
  `7950c97a7d698d236437b11b12a9779e5d1b1955efe4b4b12168a9097551159a`. Its only
  member, the `codegraph` binary, hashes to
  `58e49b39fc3ab2ee08d8f5e39fa74cccfc44b70f7535e278fa4b676151b79fb1`, and the
  release's `SHA256SUMS` to
  `04a64203669f83b49edd610627d0deaae4b0881920fab122ec04d022a212fd0b`.

Black-box acceptance of the downloaded release, one script with 65 checks, all
passing:

- **Artifacts.** The release is not a draft or a prerelease, and its assets
  are the six archives and `SHA256SUMS`. `SHA256SUMS` and `gh attestation
  verify` passed for all six archives; every attestation names attempt 2 of
  run `47388573154` and the tag commit. The binary reports `codegraph 0.57.0`,
  and its `.comment` section names rustc 1.98.0. The old release the checks
  compare with is the official `v0.56.3` musl binary, from the archive whose
  digest the 2026-12-03 release entry records.
- **Upgrade.** An index the official `v0.56.3` built reads as current and
  bound, and `status` and `search` write nothing. A `sync` of it re-indexes and
  publishes nothing, its state slot keeping its bytes, mtime and binding, and
  the result equals a fresh `init` (schema, extraction stamp and canonical
  graph). `v0.56.3` reads the indexes this release wrote as current and writes
  nothing. A cold daemon-mode MCP session serves a `v0.56.3` index as it is,
  and its daemon publishes nothing and rebuilds nothing.
- **This release's changes.** With `CODEGRAPH_MCP_AUTO_INIT=1`, the first tool
  call in a git checkout root starts its index build, in a direct session and
  in default mode, and the session then answers from that index. Without it
  (unset, or set to `true`), a session builds nothing, and with it, a checkout
  subdirectory, a `.git` file, the home directory and an `uninit --force`
  tombstone are refused (#395). The binary was built with notify 9, and a
  created, an edited and a deleted file are each synced live, in direct and in
  default mode (#394). With a `chmod 000` source file, `init` exits 0 with a
  warning and `status` counts one read error; readable again, the file is
  indexed by one `sync`, and the index equals a fresh `init` (#399). In a
  project its repository ignores, `status --json` reports an edit and an
  addition, which `sync` then indexes (#398). `affected --filter` matches as a
  glob, its brackets and braces also as themselves, and a filter that ends with
  a line break or is too long to compile exits 1 before the project is read.
  `callers`, `callees` and `impact` name a file whose lines moved, or that is
  gone, in one stderr warning and with `changedOnDisk` in `--json`, their
  stdout otherwise unchanged (#401). The viewer's route list limit counts
  routes, a file named with `%` opens as itself, a saved trail of another
  format version is skipped, and a save leaves a trail the list cannot read
  untouched (#400). The suite does not check #389 and #393, which CI tests
  cover, or the Windows-only #390 and #396.
- **Kept.** OD-19's refusal of a newer schema and its `uninit --force`
  recovery, nine feature seeds from upstream's tests, and the JSON contracts of
  `search`, `callers`, `callees`, `impact` and `export` against `v0.56.3`,
  where only `callers`, `callees` and `impact` add a field, `changedOnDisk`.
  `v0.56.3`'s fixes hold: a database swapped in from another project is
  refused, MCP and `init` refuse the sensitive folders, a direct session whose
  host closes its stdout exits within 5 s, default-mode sessions attach to this
  user's daemon, and one writer remains within 10 s after `writer.pid` is
  replaced. The v0.56.2 security probes and `v0.56.3`'s `writer.pid` contract
  pass, and no process the run started was left running.

### 2026-12-04 — `60b0d7a9` (#3029) and `619b5a62` (#3344) PORTED: `affected --filter` is a real glob; `callers`, `callees` and `impact` name files changed since the last index

The v1.6.4 audit recorded `60b0d7a9` (#3029, row 103) and `619b5a62` (#3344,
row 256) as `PORT`. `affected --filter` was a matcher of its own, anchored at
both ends, whose `*` also crossed `/`, so 10 of the 14 cases of upstream's
`cli-affected-filter-globs.test.ts` failed. `callers`, `callees` and `impact`
printed the indexed lines of a file edited or deleted since the last sync as
current, with exit 0, an empty stderr and nothing in `--json` to mark them.
This change ports both. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `60b0d7a9` affected filter | **PORT** | `affectedFilterMatcher` (`src/bin/codegraph.ts`) compiles the glob with picomatch (`dot: true`, `windows: false`) against the project-relative path: a pattern without a `/` matches the file name, one with a `/` gets an implicit leading `**/`, a leading `/` or `./` anchors it at the root, and a trailing `/` takes the folder; a pattern picomatch rejects is an invalid `--filter` | `AffectedFilter` (`crates/codegraph-cli/src/affected_filter.rs`) compiles each reading of the filter (`path_readings`) with globset after the same four rules, with `*` kept inside one folder, twice, through a `GlobSet`: as glob syntax, with each negated class leaving out `/` as well, dropped when it does not compile or its braces nest more than 200 deep, and with each bracket or brace group literal from its opener to its closer; `cmd_affected` (`crates/codegraph-cli/src/main.rs`) reads an empty filter as none and, before it resolves the project, exits 1 with `invalid --filter glob "<glob>": <reason>` for a filter that ends with a line break or is too long to compile | which files `affectedTests` lists, and an error for a filter that ends with a line break; `files --pattern` keeps its matcher; codegraph-rs depends on the workspace's `globset`; no graph or schema change ([`cli.md`](../cli.md#codegraph-affected--which-files-count-as-tests)) | `crates/codegraph-cli/tests/c_early_cli/affected_filter.rs` (upstream's 14 cases in six tests, `a_backslash_reads_as_a_folder_separator`, `brackets_and_braces_also_match_themselves`, `a_wildcard_between_brackets_names_no_other_route_folder`, `a_wildcard_between_brackets_or_braces_is_literal_in_their_literal_reading`, `a_negated_class_stays_inside_one_folder`, `a_negated_class_of_consecutive_non_ascii_characters_takes_other_non_ascii_names`, `a_glob_whose_braces_or_range_do_not_parse_reads_literally`, `a_glob_nested_too_deeply_to_compile_reads_literally`, `braces_nested_tens_of_thousands_deep_read_literally_without_a_crash`, `an_empty_filter_is_no_filter`, `a_filter_is_used_as_given`, `a_filter_that_ends_with_a_line_break_is_an_error_naming_it`, `a_filter_that_starts_with_a_line_break_matches_as_given`, `a_stored_path_that_starts_with_a_line_break_is_its_own_filter`, `a_filter_that_cannot_be_used_stops_before_the_project_is_read`); `affected_filter::tests` in the `codegraph` binary; `c_early_index/control_char_names.rs::cli_path_arguments_read_printed_paths_back`, whose names include a file at the root that starts with a line feed |
| `619b5a62` line drift | **PORT** | `fileDrift` and `filesChangedSinceIndexed` (`src/graph/file-drift.ts`): equal size and floored mtime mean current with no read, and a mismatch hashes the file; `warnChangedOnDisk` names the `changed` and `missing` files, before the listing, or on stderr under `--json`, whose answer also gains a top-level `changedOnDisk` list; the MCP stale-slice gate calls the same check | `ChangedOnDisk` (`crates/codegraph-cli/src/line_drift.rs`) checks each file whose lines `cmd_callers`, `cmd_callees` and `cmd_impact` print with `stat_matches` and `source_matches`, which `crates/codegraph-core/src/freshness.rs` now holds for the MCP engine's source probe (`read_contained_source`) too; one `warning:` line on stderr, and `changedOnDisk` on every JSON entry that carries a `filePath` | one stderr line and an added boolean on JSON entries; stdout text, exit status, the other JSON fields and the MCP answers unchanged; no graph or schema change ([`cli.md`](../cli.md#callers-callees-and-impact--files-changed-since-the-last-index)) | `crates/codegraph-cli/tests/c_early_cli/cli_line_drift.rs` (upstream's fixture: the three moved-line cases, the deleted file, the untouched project and the same-bytes rewrite; the contract tests `text_output_is_unchanged_and_the_warning_is_one_line_on_stderr` and `json_entries_carry_changed_on_disk_and_keep_their_other_fields`; the plural, count and escape cases; a same-size edit with its mtime put back and, on Unix, a file that now links out of the project; a printed file replaced by a directory, a changed caller that `--limit 1` leaves out, a file within the project's own `max_file_size`, and the default limit when the project's configuration does not load); `freshness::tests` in `codegraph-core` |

Differences from upstream are deliberate. A `\` in the filter reads as `/` on
every platform, as the other path arguments read a Windows separator, where
upstream (picomatch with `windows: false`) reads it as an escape. The Rust
glob therefore has no escape character, and a class such as `[*]` matches a
literal metacharacter. Every `[...]` and `{...}` matches both as glob syntax
and as the characters themselves, each reading taken over the whole glob, so a
stored name holding brackets or braces is its own filter. In the second
reading everything from a `[` or `{` to the `]` or `}` that closes it is
literal, a `*` or `?` inside included, and so is everything after a `[` or `{`
that nothing closes. picomatch reads a class both ways only when it holds no
range or other regex character (`[id]`, not `[a-c]`), and mixes the two
readings bracket by bracket; it reads `{id}` without a comma as literal braces
around a glob (`{?}` matches `{x}`, where Rust's matches `x` and the name
`{?}`) and `{a,b}` as alternatives only. A glob with a brace that has no pair,
an inverted range such as `[z-a]` or braces nested too deeply to compile keeps
its literal reading only in Rust, where picomatch reads a lone `}` literally
and the rest as syntax, and lets an unclosed `{` or `[z-a]` match nothing.
picomatch matches a name that equals the glob before it reads any syntax: the
file name, for a glob without a `/`, and the path, for an anchored glob once
its leading `/` or `./` is dropped. So the readings above hold for every name
but that one: `{a,b}`, `[a-c].ts`, `a{b`, `[z-a].ts` and `/src/{a,b}.ts` match
the name they spell in both matchers, while `src/{a,b}.ts`, which upstream
begins with `**/`, matches the path `src/{a,b}.ts` in Rust only. Rust hands no
braces nested more than 200 deep to globset, which builds its regex by
recursion and overflows the stack tens of thousands of levels down; braces
that hold a comma or more than the next pair at every level reach the regex
parser's nesting limit sooner, well before 200 levels. A `[` that no `]` closes
is literal in both, but globset takes a `]` right after `[` or `[!` as a
member, so `[!]` never closes, where picomatch reads it as the class of `!`. A
negated class matches no `/`, as picomatch's `[^...]` does; Rust negates
`[!...]` as well, as globset does, where picomatch without `posix` reads its
`!` as a member. globset reads a `-` after a range as extending it (`[a-c-e]`
is `a` to `e`). `?` and a class match one byte in Rust (globset compiles to
byte regexes) and one character in picomatch, so `src/?.ts` misses `src/é.ts`
and `[é]` never matches `é`. picomatch's `**` matches no name that holds a CR,
an LF, U+2028 or U+2029, and a `*` that begins a name none that starts with
one, where Rust's wildcards match them. picomatch reads a `**` that begins a
name and is followed by a `{` as crossing folders, so `tests/**{a,b}.py`
matches `tests/u/a.py`, where globset reads a `**` that is not a whole folder
name as `*`. picomatch's extglobs (`+(a|b)`, `@(...)`, `!(...)`, `?(...)`,
`*(...)`), a leading `!` that negates the pattern, POSIX classes such as
`[[:alpha:]]` and the regex characters it passes on, such as a `|` beside a
brace group, which splits its regex (`{a,b}|c` matches `c`), are no syntax in
Rust, whose glob reads their characters as ordinary glob characters. globset
drops an empty alternative (`{a,}` is `a`), where picomatch also matches the
empty string, and its `x/**`, and a trailing `x/`, need something below `x`,
where picomatch also matches `x`. A second `./` after the leading `./` or `/`
(`././tests/*.py`), which picomatch drops, makes the Rust glob match nothing.
The pattern is not trimmed: an empty one is no filter, as upstream's
`if (options.filter)` reads it, and one that ends with a CR or an LF is an
error where upstream trims it; a line break anywhere else, at the start too,
is part of the glob, so a stored path that starts with one is its own filter.
Rust's `affected` prints JSON only, so the port reads `affectedTests` where
upstream's test reads `--quiet`.

The drift warning goes to stderr in text output too, where upstream prints it
on stdout before the listing, so stdout stays byte for byte what it was. Under
`--json` every entry with a `filePath` carries `changedOnDisk: true|false`,
where upstream adds a top-level `changedOnDisk` array only when a file changed.
A file whose size or mtime moved and that cannot be read, or that the index
keeps no record of, counts as changed, as the MCP tools' drift gate reads it;
upstream calls both unknown and says nothing. A file whose size and mtime
match is current without a read, while the MCP probe, which reads every file
it serves, reports one it cannot read as possibly drifted. A stored path that
leads outside the project root, itself or through a link, is not counted, as
in the MCP tools. Upstream's test that the read commands never load the MCP
tools module is Node-only.

### 2026-12-04 — `33dc2ae7`, `a565f215` and `2afee00c` (#2933) PORTED: the viewer's route list counts routes, saved trails keep to their format, and a file named with % opens as itself

The v1.6.4 audit recorded these three viewer commits as `PORT` for C-early
(rows 41, 54 and 70). This change ports them. The containment half of
`a565f215`, a missing trails directory judged by its nearest existing ancestor
and trail files read only as regular files without following a link, shipped
in `v0.56.2` (#362); its format version and temp name are ported here. It is on
the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `33dc2ae7` route list limit | **PORT** | `getRoutingManifest(limit, perRoute)` applies its limit to routes in file and line order and returns every row of those routes; `buildRoutes` fetches `limit * 4 + 1` routes (`ROUTES_PER_ROUTE_SHOWN`) and reads `truncated` from the distinct routes it got | `Store::routing_manifest_rows` (`crates/codegraph-store/src/viewer.rs`) limits the routes in a subquery ordered by file, line and node id; `build_routes` (`crates/codegraph-ui/src/api/routes.rs`) fetches four routes per route shown and counts the window's distinct routes before it drops test and generated handlers | `/api/routes` and Entry points list up to `limit` routes, not rows; no graph or schema change ([`ui.md`](../ui.md#api)) | `crates/codegraph-ui/tests/routes.rs` (`applies_its_limit_to_routes_not_to_the_calls_of_one_inline_handler`, `still_calls_a_project_routed_when_its_one_inline_route_has_three_calls`, `fills_the_page_past_routes_it_drops_after_reading_them_like_a_test_files`, `says_the_list_was_cut_when_its_window_held_only_routes_it_drops`, `says_the_list_was_cut_when_routes_it_dropped_filled_its_window`, `says_the_list_is_whole_when_its_routes_fit_however_many_rows_they_have`, `breaks_a_tie_of_file_and_line_at_the_windows_edge_by_node_id`, `says_the_list_is_whole_when_its_window_is_one_route_short_of_full`, `says_the_list_may_be_cut_when_its_window_is_full_after_every_kept_route`) |
| `a565f215` saved-trail format and temp file | **PORT** (the containment half shipped in `v0.56.2`, #362) | `parseTrail` returns `null` for a declared `version` other than `TRAIL_FORMAT_VERSION`; `writeStoredTrail` writes `${target}.${pid}.${randomUUID()}.tmp` with flag `wx` | `parse_trail` (`crates/codegraph-ui/src/api/trails.rs`) skips a trail whose `version` is present and not the number 1, with a debug log, and the list counts it in `skipped`; `write_stored_trail` creates `<slug>.json.<pid>.<random>.tmp` with `create_new`, the random part from std's `RandomState`, and draws a new name up to three times when one is taken; `save` replaces a trail of its name, one the list reads or one past the list's 200 met at an id it tries (`unlisted_save_target`), and otherwise gives a new trail an id that no entry in the directory holds (`trail_file_ids`), where a name in another case holds the id it spells once lowercased, once uppercased and then lowercased, or once lowercased, uppercased and lowercased again, the readings chosen for APFS and NTFS; it refuses the save when the directory cannot be listed | `GET /api/trails` no longer lists a trail of another format, and a save no longer writes over one, nor over a name in another case that those readings tie to the id; a save into a trails directory that cannot be listed is refused; no graph or schema change ([`ui.md`](../ui.md#what-it-reads-and-what-it-writes)) | `crates/codegraph-ui/tests/trails.rs` (`a_trail_that_declares_another_format_version_is_skipped`, `gives_a_new_trail_its_own_file_beside_one_it_cannot_read`, Unix `gives_a_new_trail_its_own_file_beside_a_link_at_its_slug`, `gives_a_new_trail_its_own_file_beside_a_directory_at_its_slug`, `gives_a_new_trail_its_own_file_beside_one_too_big_to_list`, `gives_a_new_trail_its_own_file_beside_one_past_the_lists_limit`, `gives_a_new_trail_its_own_file_beside_its_slug_capitalised`, `gives_a_new_trail_its_own_file_beside_its_slug_with_the_suffix_in_capitals`, Linux `saves_beside_an_entry_whose_name_is_not_utf8`, `replaces_a_trail_of_the_same_name_past_the_lists_limit`, `replaces_a_trail_of_the_same_name_past_its_slug_once_the_slug_is_free`, `replaces_a_trail_of_the_same_name_at_an_id_its_name_does_not_slug_to`, `never_replaces_a_trail_of_the_same_name_that_the_list_cannot_read`, Unix `refuses_a_save_when_the_trails_directory_cannot_be_listed`, `saves_although_a_directory_holds_the_predictable_temp_file_name`); the unit tests `a_trail_is_read_only_in_the_format_this_build_writes`, `a_temp_name_carries_the_pid_and_a_random_part`, `a_taken_temp_name_is_passed_over_three_times_and_left_alone`, `a_trail_file_name_in_another_case_holds_its_id_but_is_not_exact`, `a_name_that_capitalises_like_a_trail_file_holds_its_id`, `a_capital_sharp_s_holds_the_id_spelled_with_ss`, `an_entry_that_cannot_be_read_fails_the_trail_ids` and `an_unlisted_save_replaces_only_an_exact_trail_of_its_name` in `trails.rs` |
| `2afee00c` (#2933) file names with `%` | **PORT**; the backslash refusal **KEEP-RUST** | `resolveProjectFile` no longer decodes its path; `isUsableSourcePath` refuses `[\x00-\x1f\x7f]`, and a backslash on Windows | `resolve_project_file` (`crates/codegraph-ui/src/security.rs`) takes the path as given and refuses a C0 character, DEL or a backslash on every platform (`is_unusable_char`, shared with `decode_path`); only the raw request path is decoded, once (`server.rs`) | `/api/source`, `/api/file/<path>` and `/api/filecode/<path>` serve such a file as itself; a stored name with a control character stays refused, conditions on call sites included ([`ui.md`](../ui.md#boundary)) | `security.rs` unit tests `project_reads_stay_inside_the_root`, whose `a%00.rs` case now passes as a plain name beside refused NUL, line feed, DEL and backslash cases, and `a_name_with_a_percent_sign_resolves_to_that_file`; `crates/codegraph-ui/tests/api.rs` (`serves_a_file_whose_name_holds_a_percent_sign_as_itself`, Unix `refuses_to_serve_a_file_whose_stored_name_holds_a_control_character`); `crates/codegraph-ui/tests/when.rs` (Unix `a_file_whose_name_holds_a_control_character_gives_no_condition`) |

Seven differences remain. A backslash in a path the viewer reads is refused on
every platform, where upstream refuses it on Windows only: no stored name holds
one since `v0.56.2` (#527's stored-form intake), and Windows reads it as a
separator. Upstream creates the trail's temp file with mode `0600`; here it
gets the default permissions, as trails did before. The route subquery
breaks a tie of file and line by node id, where upstream leaves the order of
such routes to SQLite. The route list counts the routes its window read before
it drops test and generated handlers, where upstream counts those left after
the drop, so a full window that dropped some reads as not full there. A new
trail takes an id that no entry in the trails directory holds, counting a name
in another case by the three readings in the table; upstream's save avoids
only the ids of the trails it lists, so it writes over a trail in another
format version. A save under the name of a trail past the 200 the list reads,
met at an id the save tries, replaces that trail and keeps its creation time,
where upstream, which does not see it, writes a new trail, over it when it
holds the slug. A save into a trails directory that cannot be listed is
refused, where upstream reads the directory as empty and saves. The same
branch also reads the viewer's framework manifests under
`indexing.max_file_size` and stops the viewer's watch of the index directory
from waking on its own reads, which notify 9 reports as opens; neither comes
from an upstream commit.

### 2026-12-03 — `983c4df3` (#2928) and `d139865f` (#3058) PORTED: an unreadable source file is recorded, and a migration waits for another writer

The 2026-11-28 audit recorded both commits as `PARTIAL`, in rows 69 and 120 of
[`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md), and planned the
missing half of each in C-early. This change ports those halves. It is on the
branch and unreleased. Rust's scan walks the disk, so the four gone-file cases
that row 69 found present never reach the read this change touches. The
extraction version and the schema version do not move.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `983c4df3` unreadable file | **PORT** | a file the listing names that is there but cannot be read is reported (`read_error`) and the rest of the project is indexed; only `ENOENT` and `ENOTDIR` count as nothing at the path | `codegraph_core::source_file::SourceText::of_failed_read` sorts a failed read: `NotFound`, `NotADirectory`, `InvalidInput` and a link loop get no row, and any other failure is `SourceText::Unreadable`; the full index (`index_project_inner`) and the migration rebuild (`migrate_project`) record such a file with a fixed stamp, and `init`, `index` and `sync` exit 0 with one stderr warning that names at most five | no change to the graph of a file that reads; the unreadable file's row has `size` -1, `modified_at` 0, an empty `content_hash` and the error `read failed: <kind>`, with no node and no lane row ([`data-model.md`](../data-model.md#files), [`cli.md`](../cli.md#source-files-the-index-cannot-read)) | `crates/codegraph-cli/tests/c_early_index/unreadable_source.rs` (`init_records_an_unreadable_file_and_indexes_the_rest`, `the_warning_names_at_most_five_files_each_escaped`, `a_git_project_lists_no_unreadable_file_as_pending`); `source_file` tests `a_failed_read_is_unreadable_unless_the_path_names_no_regular_file` and `an_unreadable_file_records_an_empty_content_hash` |
| `983c4df3` single-file half (`indexFile`) | **PORT** | `indexFile` returns an empty result for a missing path and a `read_error` result for any other read failure | a sync's `sync_one` sorts a failed stat or read by the same rule, so a stat refused because a directory on the path lost its search permission records the row instead of dropping the file | the same row | `c_early_index/unreadable_source.rs` `sync_records_a_file_that_becomes_unreadable_and_indexes_it_once_readable`; `crates/codegraph-cli/tests/sync_convergence/unreadable.rs` (`an_unreadable_file_appears`, `an_unreadable_file_becomes_readable`, `a_directory_loses_its_search_permission`) |
| a file that becomes unreadable with its stat unchanged | **KEEP-RUST** addition | upstream stores no row for an unreadable file | `probe_source_file` opens a file whose size and modification time match its row, the way the read does, before a sync, `full_inventory` or the git fast path takes the file as unchanged; a file over `max_file_size` is never opened | `status` lists such a file as modified, and a sync then records the row a fresh index records | `sync_convergence/unreadable.rs` (`a_file_becomes_unreadable_with_its_stat_unchanged`, `a_committed_file_becomes_unreadable_with_its_stat_unchanged`, `an_oversize_file_that_becomes_unreadable_is_never_opened`); `source_file` test `the_probe_opens_a_file_the_way_a_read_does` |
| `d139865f` migration under another writer | **PORT** | each migration runs in a `BEGIN IMMEDIATE` transaction that reads the version again inside it and skips a migration another process applied | `run_pending_migrations` (`crates/codegraph-store/src/migrations.rs`) opens each migration with `TransactionBehavior::Immediate`, reads the version again under the lock, skips a migration committed meanwhile, and refuses a schema newer than this binary's | no graph or schema change; a sync that meets such a writer waits for its lock, within the connection's busy timeout, instead of failing on `schema_versions` ([`data-model.md`](../data-model.md#initialization-and-migration)) | `codegraph-store` `migrations::tests` (`a_migration_another_writer_commits_meanwhile_is_skipped`, `a_migration_another_writer_rolls_back_meanwhile_is_applied`, `a_newer_schema_another_writer_commits_meanwhile_is_refused`) |

Rust records the unreadable file where upstream stores nothing for it, so a
fresh index and a sync of the same tree write the same row, and `status`
compares the file with that row like any other. The fixed stamp never matches a
stat, so every sync reads the file again and indexes it once it reads, even when
its permissions come back without a change of modification time. Before this
change, a file that a `chmod` made unreadable kept its old nodes through every
sync while a fresh index of the same tree failed; the open probe of the third
row closes that gap. Rust's set of paths with nothing to record is wider than
upstream's `ENOENT` and `ENOTDIR`: a link that loops and an entry refused as no
regular file get no row either, as a fresh scan admits neither. The git fast
path sees a mode change only when git lists the file: git can miss one made
within the second of the change time it recorded, and misses every one under
`core.trustctime=false`. The full inventory and every sync still find it.

Codegraph's own writers still migrate only under the exclusive index lease, so
the migration change matters only for a writer outside that protocol, such as
the holder of upstream's first case. The refusal of a newer schema inside the
lock goes beyond upstream: without it, a newer codegraph that migrated the
database while this one waited would leave this one's pending migrations taken
for applied ones. Upstream's fourth case, an open of a current index under a raw
writer, stays as row 120 records it: reads do not wait, and they refuse under
the sidecar read gate.

### 2026-12-03 — `1cb4aab9` (#2932) and `d2e0389b` (#3177) PORTED: status sees changes in a project its repository ignores and after a sparse checkout widens

The v1.6.4 audit recorded `1cb4aab9` (#2932, row 72) and `d2e0389b` (#3177,
row 204) as `PARTIAL`. The Rust git fast path for pending changes already asked
for the project's prefix, ran `git status -- .` and rebased git's paths, and it
declined while a `skip-worktree` entry existed, so a narrowed sparse checkout
read as removed. Two cases still got an empty answer from it. In a project in a
folder its repository ignores, `codegraph status` reported nothing after an
edit and an add that `codegraph sync` then reindexed. A widened sparse checkout
leaves no `skip-worktree` entry, status line or commit, so the files it brought
in were never candidates. The watcher's drift check reads the same fast path.
This change ports both. Rows 72 and 204 are `PORT` from here on. It is on the
branch and unreleased.

The same empty answer also comes another way, which upstream's stamp does not
see either. Files a sparse checkout left out and then put back without a change to
it (`git checkout --ignore-skip-worktree-bits`, or a copy from `HEAD`) lose
their `skip-worktree` bit, since git 2.36 drops it for a file it finds in the
work tree, and equal to the index they leave no status line or commit. A file
indexed with an edit while marked `assume-unchanged` reads as clean in the same
way once it is checked out again. The Rust record also keeps whether such an
entry was under the project when the build started.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `1cb4aab9` ignored project folder | **PORT** (was `PARTIAL`) | `isIgnoredByEnclosingRepo` (`src/extraction/index.ts`) runs `git check-ignore -q <root>` for a folder below its repository's root; `getGitChangedFiles` then returns `null`, so callers take the full scan | `project_folder_ignored` (`crates/codegraph-watch/src/git_pending.rs`) runs `git check-ignore -q -- .` in the project root when `rev-parse --show-prefix` is not empty, under the fast path's 10 s timeout and 64 MiB cap; `git_fast_pending` declines unless git answers that the folder is not ignored (exit 1) | which computation answers `status` and the drift check; no graph or schema change ([`cli.md`](../cli.md#full-subcommand-table)) | `crates/codegraph-watch/tests/git_pending_fast_path.rs` (`a_project_in_a_folder_its_repository_ignores_declines`, Unix `a_failing_check_ignore_below_the_root_declines`) |
| `d2e0389b` sparse checkout stamp | **PORT** (was `PARTIAL`) | `sparseCheckoutStamp` hashes `info/sparse-checkout` and the lines of the git dir's `config` and `config.worktree` that match `sparsecheckout`; a full index and a full sync store it, read before they scan, and a scoped sync leaves it; when it moved, `getChangedFiles` adds the paths a scan and the index disagree on to git's candidates | `sparse_checkout_stamp` (`git_pending.rs`) digests the patterns file that `rev-parse --git-path info/sparse-checkout` names (a linked worktree's own) with the values git uses for `core.sparseCheckout` and `core.sparseCheckoutCone`; `GitIndexCapture::begin` reads it before the scan, the record keeps it and an incremental sync leaves it; `git_fast_pending` declines when it differs or the record has none. The record also keeps `hidden`, whether the index listing `begin` already makes showed a `skip-worktree` or `assume-unchanged` entry under the project, and `git_fast_pending` declines on it before any git call | the record under `project_metadata` key `git_pending_state` gains `sparse` and `hidden` and moves to version 2; schema and extraction version unchanged ([`cli.md`](../cli.md#full-subcommand-table)) | `git_pending_fast_path.rs` (`a_widened_cone_sparse_checkout_declines_until_a_full_sync`, `a_widened_sparse_index_checkout_below_the_repository_root_declines`, `a_widened_hand_written_sparse_checkout_declines`, `a_widened_sparse_checkout_in_a_linked_worktree_declines`, `a_sparse_checkout_changed_around_a_project_inside_the_cone_declines_until_a_full_sync`, `an_unreadable_sparse_checkout_patterns_file_leaves_no_record`, `files_put_back_outside_a_sparse_checkout_decline_until_a_full_sync`, `a_file_indexed_while_assumed_unchanged_declines_until_a_full_sync`, `a_record_from_before_the_sparse_checkout_stamp_declines_until_a_full_sync`) |

When the stamp moved, upstream adds the paths a scan and the index disagree on
to git's candidates; here the fast path hands the whole answer to the full
inventory, the reference answer, until the next full sync. A record without a
stamp declines too, where upstream reports no sparse change until its next full
sync. A `check-ignore` that fails declines, where upstream reads a failure as
"not ignored". Rust asks `git check-ignore -q -- .` in the project folder, where
the project's own `.gitignore` takes part in the answer: an untracked project
whose `.gitignore` is a whitelist (it starts with `*` and has no `!*/`) reads as
ignored although `git status` lists its files, so its status always takes the
full inventory, which costs time but not the answer. Upstream asks for the
absolute path without a trailing slash, which reads that project as not
ignored. The two switches are the values `git config --list` reports across
every scope, not lines of two config files. The patterns file is read without
following a link or blocking, up to 4 MiB, and a larger or unreadable one
declines. A record made while an entry under the project was `skip-worktree` or
`assume-unchanged` declines until a full sync finds none; upstream has no such
check. Every widening of a narrowed checkout meets that check too, so the stamp
alone decides only a change that moves none of the project's files, such as a
cone widened around a project inside it. A record an older build wrote
(version 1) declines without an error until the next full `sync`, `init` or
`index`; the binary version in the scope fingerprint already does that across
releases.

### 2026-12-03 — `v0.56.3` RELEASED: the 2026-12-02 ports shipped

Release-please PR [#372](https://github.com/sunerpy/codegraph-rust/pull/372)
merged as `2553c7ec904e49315f1d14e4dc3484ab58301611`, and tag `v0.56.3` was cut
at that exact commit.

- The merge has the tree of the PR's head `5e51432`, `5efef94…`.
- The bot's CI run
  [`47015707956`](https://github.com/sunerpy/codegraph-rust/actions/runs/47015707956)
  was re-run for the owner (attempt 2, all green), and the PR was approved for
  the code owner and squash-merged at its head.
- Since `v0.56.2` the range holds the fixes #366, #370, #371, #374, #375,
  #377, #378, #379, #381, #382, #383 and #384, the test and CI changes #367,
  #368, #369, #373, #376 and #380, the audit #364 and the refactor #365, each
  merged as one squash commit on its reviewed head.
- The ports the five 2026-12-02 entries below record as on the branch and
  unreleased shipped here. The two 2026-12-01 entries shipped earlier, in
  `v0.56.2`: #527 with #363, and the regular-file halves of `329dd12f` and
  `3ee59947` with #360.

Release workflow run
[`47032940972`](https://github.com/sunerpy/codegraph-rust/actions/runs/47032940972)
passed all twelve jobs on its first attempt.

- The push of the release commit triggered it. Its CI gate passed over main CI
  run
  [`47032940968`](https://github.com/sunerpy/codegraph-rust/actions/runs/47032940968),
  whose required `CI Success` passed.
- The release was published at 2026-12-03T04:32:35Z UTC.
- The official `codegraph-0.56.3-x86_64-unknown-linux-musl.tar.gz` digest is
  `eed74fd74d709c37c203045c77e07cd36680646ca6ab9d14a0f31b0a22c09034`.

Black-box acceptance of the downloaded release, one script with 42 checks, all
passing:

- **Artifacts.** The release is not a draft, and its assets are the six
  archives and `SHA256SUMS`. `SHA256SUMS` and `gh attestation verify` passed
  for all six archives, and each attestation's source digest is the tag commit.
  The binary reports `codegraph 0.56.3`, and its `.comment` section names rustc
  1.98.0.
- **Upgrade.** An index the official `v0.56.2` built reads as current and
  unbound, and `status` and `search` write nothing. Its first `sync` binds it
  with one state publication and no rebuild, a second `sync` publishes nothing,
  and the result equals a fresh `init` (schema, extraction stamp and canonical
  graph). `v0.56.2` reads the bound indexes this release wrote as current and
  writes nothing. A cold daemon-mode MCP session serves a `v0.56.2` index as it
  is, and its daemon binds it without a rebuild.
- **This release's fixes.** A database swapped in from another project is
  refused by `search`, `status` and MCP, naming `codegraph sync`, which
  rebuilds it, also after a `v0.56.2` index was bound by one sync. In a private
  `HOME`, MCP refuses a `projectPath` in `~/.config`, below it, or linked to it
  or to `~/.ssh`, and serves none of the token `v0.56.2` serves from such an
  index; a session started in `~/.config` has no default project; `init`
  refuses `~/.ssh`, `~/.config` and the folder above `HOME`. A direct session
  whose host closes its stdout exits within 5 s and frees the writer slot. A
  default-mode session attaches to this user's daemon, and with `writer.pid`
  replaced under a live daemon one writer remains within 10 s.
- **Kept.** OD-19's refusal of a newer schema and its `uninit --force`
  recovery, nine feature seeds from upstream's tests, the JSON contracts of
  `search`, `callers`, `callees`, `impact` and `export` against `v0.56.2` (only
  added fields), and the v0.56.2 security probes, whose two `writer.pid` checks
  follow this release's documented replacement of a link or FIFO there.

### 2026-12-02 — `e4314919` (#3060) and `fd57eaaa` (#3071) PORTED: a session whose host stops reading ends; tool call arguments must be an object

The v1.6.4 audit recorded `e4314919` (#3060, row 122) as `PORT` and `fd57eaaa`
(#3071, row 131) as `PARTIAL`. A Rust stdio session whose host stopped reading
its output kept running until stdin closed, and a direct session held the
project's writer slot that long. In every session rmcp serves, a `tools/call`
whose `arguments` is not an object ran no tool but was answered with method not
found (`-32601`, message `tools/call`), and `""` got the same answer; the
hand-rolled server handed any value to the tool. This change ports both. Row
131 is `PORT` from here on. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `e4314919` direct session | **PORT** | `treatStdoutFailureAsShutdown` (`src/mcp/stdout-teardown.ts`), wired into the direct-mode transport, runs the owner's shutdown at most once on a stdout `'error'`: the engine stops, the writer lock is released and the process exits 0; backpressure is left alone | `BrokenPipeAwareWriter` (`crates/codegraph-mcp/src/host_output.rs`) cancels the rmcp serve loop at the first write `output_reader_gone` names: `EPIPE`, a reset or aborted connection, and on Windows `ERROR_BROKEN_PIPE`, `ERROR_NO_DATA` and `ERROR_PIPE_NOT_CONNECTED`; `serve_stdio_rmcp_with_project_services` (`rmcp_handler.rs`) then returns without waiting for the stdin read in flight, so `serve_direct` releases the writer slot, the watcher and the catch-up, and the process exits 0 | exit status and stderr only; no graph or schema change ([`mcp.md`](../mcp.md#when-a-stdio-session-ends)) | `crates/codegraph-cli/tests/c_early_daemon/mcp_stdout_closed.rs` (`a_direct_session_whose_host_stops_reading_exits_and_frees_the_writer_slot`); `host_output` unit tests in `codegraph-mcp` (`a_write_to_a_pipe_whose_read_end_closed_means_the_reader_is_gone`, `other_write_failures_leave_the_session_running`, Windows `the_windows_pipe_errors_mean_the_reader_is_gone`) |
| `e4314919` proxied session | **PORT** | the local-handshake proxy (`src/mcp/proxy.ts`) takes the same guard; its shutdown closes only this session's daemon connection, and the daemon answers its other clients | `run_proxy` (`crates/codegraph-daemon/src/proxy.rs`): when either pump's write to the host fails that way, `end_after_host_stopped_reading` stops the pumps, half-closes this session's daemon connection and exits 0, since nothing can interrupt the read on the host's stdin; the daemon and its sessions are unchanged | same | `mcp_stdout_closed.rs` (`a_proxied_session_whose_host_stops_reading_exits_and_the_daemon_serves_on`, Unix only); `proxy` unit tests (`a_host_whose_reader_is_gone_is_told_apart_from_other_write_failures`, `pump_host_to_daemon_reports_a_host_that_stopped_reading`, `pump_daemon_to_host_reports_a_host_that_stopped_reading`) |
| `fd57eaaa` rmcp sessions | **PORT** (was `PARTIAL`) | `toolCallArguments()` (`src/mcp/session.ts`) answers anything but an object with `-32602`, `Tool arguments must be an object`, and runs no tool; missing, `null` or another empty value means no arguments; the proxy's in-process fallback (`src/mcp/proxy.ts`) reads them the same way | `CodeGraphHandler::on_custom_request` (`crates/codegraph-mcp/src/rmcp_handler.rs`) takes the `tools/call` that rmcp cannot read as `CallToolRequestParams`: `unread_tool_call` answers `arguments` that is not an object with `-32602`, `tools/call arguments must be an object`, and dispatches a call whose `arguments` is `""` again through rmcp without it; that one handler serves direct and daemon sessions, adopted sessions and Streamable HTTP | a JSON-RPC error where `-32601` was; new structural golden `reference/golden/mcp/error_non_object_arguments.json` ([`equivalence.md`](../equivalence.md#v0563-regeneration-log)) | `crates/codegraph-mcp/tests/rmcp_tool_arguments.rs` (`an_rmcp_session_answers_non_object_arguments_with_invalid_params`, `the_blocking_session_adapter_answers_non_object_arguments_with_invalid_params`, `an_rmcp_session_answers_empty_string_arguments_as_none`); `crates/codegraph-cli/tests/c_early_daemon/mcp_tool_arguments.rs` (direct, proxied on Unix, HTTP); `protocol::tests` and `unread_tool_call_tests` in `codegraph-mcp` |
| `fd57eaaa` hand-rolled server | **PORT** (was `PARTIAL`) | as above | `McpServer::handle_tools_call` (`crates/codegraph-mcp/src/server.rs`), which serves a session launched at `$HOME` or a filesystem root until it adopts a project, checks the name, then the arguments (`tool_call_arguments`, `protocol.rs`), then whether the tool exists, in `session.ts`'s order | same | `rmcp_tool_arguments.rs` (`the_hand_rolled_server_answers_non_object_arguments_with_invalid_params`) |

Two differences from upstream are deliberate. Upstream reads
`params.arguments || {}`, so every falsy value, `0` and `false` included, means
no arguments; here only a missing member, `null`, `""` and `{}` do, and `0` and
`false` get `-32602` (`any_other_value_is_not_arguments`). The message names
the method, `tools/call arguments must be an object`, where upstream's is
`Tool arguments must be an object`
([`mcp.md`](../mcp.md#error-channels)). Upstream's stdin-teardown twin (#799)
and its Windows worker-crash concern are Node-only, as the audit notes.

Upstream wires its guard into the direct-mode transport and the proxy. A Rust
session launched at `$HOME` or another root no index may be built in answers
through the hand-rolled server until it adopts a project, and the first reply
it cannot write ends it with status 1. Once it serves the adopted project in
its own process, or answers a 2026-07-28 client, it runs on the blocking
session adapter (`serve_handler_blocking` in
`crates/codegraph-mcp/src/rmcp_session.rs`), which reports no write failure to
the serve loop, so a host that stops reading does not end it before stdin
closes. Such a session holds no writer slot.

The same change fixes two Rust defects that the audit's probes found and that
have no upstream row. On Unix, a command that writes only to its output and
files ends by `SIGPIPE` once its stdout reader is gone, instead of panicking
with exit status 101 (`crates/codegraph-cli/src/sigpipe.rs`,
[`cli.md`](../cli.md#output-to-a-closed-pipe)); Windows is unchanged. A session
launched at `$HOME` that adopts the project its client names now hands the
server that takes it over the `initialize` and `notifications/initialized` it
already answered, and drops that server's second reply
(`crates/codegraph-mcp/src/handover.rs`). That server had waited for an
`initialize` of its own, so no tool call after the adoption got a result
(`c_early_daemon/mcp_home_adoption.rs`, Unix only;
[`mcp.md`](../mcp.md#daemon--live-watch)).

### 2026-12-02 — `fd2c36b3` (#3336) PORTED: `init` says when a build is running elsewhere or did not finish

The v1.6.4 audit recorded `fd2c36b3` (#3336, row 255) as `PARTIAL`. The Rust
`init` already rebuilt an index whose last build did not finish, so upstream's
misleading "Already initialized" could not occur, but it had no answer for a
build running in another process: it waited 30 s for the index lock and then
failed with a lock timeout. This change ports both answers in the shape of the
Rust lifecycle. Row 255 is `PORT` from here on. It is on the branch and
unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `fd2c36b3` build running elsewhere | **PORT** (was `PARTIAL`) | `readLastIndexRun` (`src/bin/codegraph.ts`) tells a rebuild that another process runs (a live `rebuild.pid`) from a run that died; `runInit` then answers "Already initialized" and `An index rebuild ("codegraph index") is running in another process.` | `probe_building_index` (`crates/codegraph-cli/src/main.rs`) takes the shared index lease of a `building` index within `status`'s bound (`STATUS_LEASE_TIMEOUT`); a lease held by another process is `BuildingProbe::Running`, and `cmd_init`, which `install --init` runs too, exits 1 at once with `another process is rebuilding the CodeGraph index in <project>; wait for it to finish or try again later` | exit status and stderr only; no graph or schema change | `crates/codegraph-cli/tests/c_early_index/init_lifecycle.rs` (`init_answers_at_once_while_another_process_rebuilds_the_index`, `install_init_answers_at_once_while_another_process_rebuilds_the_index`); `building_probe_tests` in the `codegraph` binary |
| `fd2c36b3` run that did not finish | **PORT** | for an `indexing` state with no rebuild running, and for `partial` and `failed`, `init` says the index is incomplete with the sentence `status` prints, drops the sync hint and does not rebuild | a free lease over a `building` state is `BuildingProbe::Unfinished`: `init` prints `The previous index build in <project> did not finish; rebuilding the index` on stderr and rebuilds the index, as it already did; Rust has no separate partial or failed state, since a failed build stays `building` | one stderr line | `init_lifecycle.rs` (`init_after_a_killed_init_says_the_previous_build_did_not_finish_and_rebuilds`, Unix only) |

Upstream's `init` reports either case and exits 0 without building. The Rust
`init` makes the index usable or fails: it rebuilds an index whose build did not
finish, and while a build runs elsewhere it can do neither, so it exits 1 and
changes nothing. A `building` index without its permanent lock is refused as
before. The lease check is the one `status` and `unlock` make
([`cli.md`](../cli.md#an-index-whose-last-build-did-not-finish)).

### 2026-12-02 — `5e0c42cb` (#2929) and `e7c9ffd0` (#3012) PORTED: no entry point opens a sensitive folder as a project; `init`, `index`, `sync` and the prompt hook KEEP-RUST

The v1.6.4 audit recorded `5e0c42cb` (#2929, row 66) as `PARTIAL`, because only
the viewer checked for a sensitive folder and it compared the path as spelled,
and `e7c9ffd0` (#3012, row 92) as `PORT`. This change ports both with one
guard, `codegraph_core::root_guard`, which every entry point that opens,
serves, watches, indexes or syncs a project now uses. Row 66 is `PORT` from
here on.
It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `5e0c42cb` folder check | **PORT** (was `PARTIAL`) | `sensitiveDirectoryRefusal` (`src/utils.ts`) compares a path as spelled, with a Win32 namespace prefix stripped, and by its real path; against the system folders and their real paths, and against the home's `.ssh`, `.gnupg`, `.aws` and `.config` as spelled, under the home's real path and by their own real paths; case-folded on Windows and macOS, with the home folders' real paths reused for 2 s | `crates/codegraph-core/src/root_guard.rs`: `sensitive_refusal` with the same forms and reuse, compared by whole components, and the credential folders by physical identity too; `too_broad_refusal` and `indexable_root_refusal` serve the other entry points ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#project-roots) lists what the port adds) | no graph or schema change | `root_guard` unit tests in `codegraph-core`, with an injected home, system set and file system (for example `credential_folders_and_everything_below_them_are_refused`, `an_alias_with_the_identity_of_a_credential_folder_is_refused`, `macos_ignores_case_and_finds_the_system_folders_under_private`, `windows_network_and_device_paths_are_refused_before_the_file_system_is_asked`) |
| `5e0c42cb` MCP `projectPath` | **PORT** | a `projectPath` in a sensitive folder, or the root its up-walk lands on, is an `isError` result, `Refusing to operate on sensitive directory: <path>`, with `(resolves to <real>)` when the real path decided | `resolve_project_arg_with` (`crates/codegraph-mcp/src/roots.rs`) checks every candidate before it is probed; a Rust `projectPath` names its root without an up-walk, so that one check covers the root; the text never offers `codegraph init` | `isError` tool result ([`mcp.md`](../mcp.md#sensitive-folders)) | `crates/codegraph-cli/tests/c_early_index/sensitive_roots.rs` (`a_project_path_in_a_sensitive_folder_is_refused`); `roots.rs` unit tests (`a_refused_project_path_candidate_is_never_probed`, `refusals_name_the_folder_and_never_offer_init`) |
| `5e0c42cb` viewer | **PORT** | `validateProjectPath` runs the refusal before its directory check; `codegraph ui` checks the root it finds, and every file read checks the root again | `validate_project_path` (`crates/codegraph-ui/src/security.rs`) asks the shared guard first; its two refusal texts are now the MCP tools' | none | `codegraph-ui` `security::tests` (`a_link_to_a_system_folder_is_refused_as_that_folder`, `the_viewer_refuses_what_the_guard_refuses_in_the_mcp_words`, macOS `a_system_folder_is_refused_by_its_real_path_in_any_case`, Windows `verbatim_and_device_spellings_of_a_system_folder_are_refused` and `a_network_or_device_path_is_refused`); `cli_ui` unchanged |
| `e7c9ffd0` default project | **PORT** | the default project gets the `projectPath` refusal wherever it comes from: `rootUri`, `workspaceFolders`, `roots/list`, the launch cwd, `--path`, the up-walk or the down-scan; the session runs with no default and says why, and sub-projects below a refused folder are not listed | `resolve_server_root_with`, `ServerRootDiscovery` and the client-root adoption (`roots.rs`, `server.rs`, `rmcp_handler.rs`): a refused launch folder is neither walked up from nor scanned below, a refused child is neither listed nor adopted, and each refusal is said once on stderr; a session pinned to one project checks it on every call | no-default text and stderr lines ([`mcp.md`](../mcp.md#sensitive-folders)) | `sensitive_roots.rs` (`a_session_started_in_a_sensitive_folder_has_no_default_project`, `a_sensitive_folder_in_the_clients_roots_is_not_adopted`, `a_home_session_does_not_adopt_a_sensitive_root_uri`, `a_home_session_does_not_adopt_a_sensitive_listed_root`); `crates/codegraph-mcp/tests/rmcp_roots.rs` (`rmcp_a_session_in_a_system_folder_has_no_default_project`, `rmcp_a_session_in_a_system_folder_adopts_the_clients_indexed_root`); `roots.rs`, `server.rs` and `rmcp_handler.rs` unit tests |
| `e7c9ffd0` live services | **PORT** | such a folder is not watched or synced, and no daemon or lock is set up in it | `live_services_refusal_reason` (`crates/codegraph-watch/src/policy.rs`) for `serve --mcp`, the watcher and catch-up; `start_or_attach_gated` (`crates/codegraph-daemon/src/lib.rs`) refuses before the startup gate runs, and `live_service_root` (`project_service.rs`) before the index is resolved; the same refusal covers a folder above `$HOME` and a WSL drive root | stderr lines only | `sensitive_roots.rs` (`a_session_started_in_a_sensitive_folder_has_no_default_project`, `a_folder_above_home_is_served_without_live_services`); unit tests `every_root_the_guard_refuses_stays_unwatched_even_with_force_watch` (watch), `a_refused_root_starts_no_daemon_and_runs_no_gate` and `a_refused_root_is_refused_before_its_index_is_looked_at` (daemon) |
| `init`, `index`, `sync`, prompt hook | **KEEP-RUST** | upstream's `init` and `index` refuse the home directory, a filesystem root and the folders above the home directory unless `--force` is given (`unsafeIndexRootReason`, `src/directory.ts`); its `sync` (`src/bin/codegraph.ts`) and its prompt hook do not check | `guard_indexable_root`, `sync_project` and `prompt_hook_project` (`crates/codegraph-cli/src/main.rs`): `init`, `index`, `install --init` and `sync` refuse every root `indexable_root_refusal` names, with no override; `sync` checks the folder it is given, or the current one, before it looks for an index, then the project it finds, and its refusal names `codegraph uninit --force`; the prompt hook injects nothing for a sensitive folder ([`KNOWN_DIFFS.md`](KNOWN_DIFFS.md#project-roots)) | exit 1 with the refusal; the hook prints nothing | `sensitive_roots.rs` (`init_and_sync_refuse_a_sensitive_folder_and_a_folder_above_home`, `init_index_sync_and_install_init_refuse_a_sensitive_folder_even_with_an_index`, `the_prompt_hook_is_silent_in_a_sensitive_folder`, `status_reads_and_uninit_still_work_on_an_index_in_a_sensitive_folder`, Windows `a_unc_path_is_refused_as_a_network_path`); `root_refusal_tests` in the `codegraph` binary (for `sync`, `sync_refuses_what_the_guard_refuses_before_and_after_it_looks` and `sync_uses_the_shared_guard`) |

No graph or stored row changes, and the extraction version does not move: the
guard refuses to build or sync an index in these folders and keeps MCP
sessions, the daemon, the watcher and catch-up away from them, and it leaves an
existing index there as it is. `status`, `unlock`, `uninit --force` and the
read commands still open it, so it can be removed
([`cli.md`](../cli.md#folders-init-index-and-sync-refuse)). #935's link
following is unchanged: a link inside an ordinary project to a sensitive folder
is followed when indexing.

### 2026-12-02 — `3f58e343` (#2819), `ef05970b` (#2842) and `96abf099` (#3356) PORTED: a recorded pid is judged by what the OS says it runs, and a daemon leaves a project that is gone

The 2026-11-28 audit of `e8ddc4e2..461a5d87` (`V1_6_4_AUDIT_2026-11-28.md`)
recorded `3f58e343` as row 16, `PARTIAL`; `ef05970b` as row 33, `DEFER` into
row 16's port; and `96abf099` as row 248, `PORT`; all three for C-early. This
change ports them, so all three are `PORT` now. The audit's rows keep their
2026-11-28 dispositions as evidence. Nothing changes the graph or the schema,
and the extraction version does not move. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `3f58e343` lock holder identity | **PORT** (row 16 was `PARTIAL`) | `src/mcp/process-identity.ts` reads a process's command line and executable name from the OS; a live holder the OS shows is not a CodeGraph server counts as dead: its lock is cleared and it is never signalled, `unlock` clears an old-format lock the same way, and a holder that may be a daemon keeps its lock with a message naming the pid, what it runs and a command that clears it (`daemonStopFailureMessage`) | `crates/codegraph-daemon/src/process_identity.rs` (`describe`, `classify`) and `lock::daemon_owner`, which the session's attach-or-start decision, a start that lost the claim, the heal, `unlock` and `status` share: a daemon that answers its hello is `Live` whatever the record names, and a session attaches at the candidate it answered at; for a record no daemon answers, a dead pid, another program, or a CodeGraph server that started more than 2 s after the record was published is `Stale`, and any other CodeGraph server or a process the OS says nothing about is `Unresponsive`, kept with `UnresponsiveOwner::message`; a stale record is removed only while it holds the bytes that were judged | no graph or schema change; `status`'s `daemonRunning` is true only while a daemon answers; `unlock` prints why it keeps a record | `crates/codegraph-cli/tests/c_early_daemon/daemon_state_files.rs` (`a_record_naming_a_live_foreign_process_does_not_stop_the_daemon`, `a_record_naming_another_users_process_does_not_stop_the_daemon` on Linux, `unlock_clears_a_record_naming_a_foreign_process`, `unlock_leaves_the_record_of_a_running_daemon`); `process_identity` unit tests (`an_unrelated_child_is_another_program`, `this_process_is_described_and_is_a_codegraph_server`); `lock::owner_tests` |
| `3f58e343`'s rule for `http stop` | **PORT**, a Rust-only extension | upstream has no HTTP server registry | `codegraph http stop` signals a registered pid only when `process_identity` shows a CodeGraph HTTP server that started when the entry says: on Linux the entry records the server's boot id and start tick and both must match, so a wall clock set since does not count; elsewhere, and for an entry without them, the start must be no more than `START_SLACK` (2 s) after the entry was written; a pid that runs another program, or a CodeGraph process that started later, loses its entry and gets no signal; one the OS says nothing about keeps its entry; `http list` and `http status` leave out entries that are provably not their server (`http_registry::entry_holder`, `running_entries`) | stdout text of `http stop`; a Linux registry entry gains the additive `bootId` and `startTicks` ([`cli.md`](../cli.md#codegraph-http--list-and-stop-detached-http-mcp-servers)) | `daemon_state_files.rs` `http_stop_never_signals_a_process_that_is_not_the_server`; `http_registry` unit tests |
| `ef05970b` bounded lookup | **PORT** with `3f58e343` (row 33 was `DEFER`) | each OS query has a 5 s budget that `CODEGRAPH_PROCESS_LOOKUP_TIMEOUT_MS`, set only by tests, can raise; a lookup that runs out says nothing, so the holder stays unknown and its lock is kept | `process_identity::describe` runs each lookup on a thread of its own within `LOOKUP_BUDGET` (2 s) and kills a `ps` still running at the deadline; a lookup that says nothing is `HolderKind::Unknown`, which never clears a record or an HTTP entry; only a `test-hooks` build reads `CODEGRAPH_TEST_PROCESS_LOOKUP_MS`, for loaded test machines | none | `process_identity` unit tests `a_lookup_that_runs_out_says_nothing`, `a_dead_pid_is_unknown` and `the_test_hook_names_a_positive_budget` |
| `96abf099` project gone | **PORT** (row 248) | every 5 s a daemon checks that its project folder and `.codegraph/` exist and that `daemon.pid` exists and names it; once one has stayed gone for 30 s it exits; `CODEGRAPH_DAEMON_ROOT_CHECK_MS` and `CODEGRAPH_DAEMON_ROOT_GRACE_MS` tune it; on its way out it leaves another daemon's registry record alone | `crates/codegraph-daemon/src/self_check.rs` on every lifecycle tick (250 ms): the project and index directories, the record, and on Unix the bound socket by device and inode, each with the 30 s grace (`gone::GONE_GRACE`); a socket path naming another entry ends the daemon at once; the writer slot's `Missing` uses the same grace (`writer_lock::WriterSlotKeeper`); on its way out a daemon whose socket path no longer names its socket removes only its own record | no graph or schema change; new `daemon.log` lines | `daemon_state_files.rs` (Unix: `a_daemon_leaves_once_its_project_is_gone`, `a_daemon_stays_when_its_project_comes_back_within_the_grace`, `a_daemon_whose_socket_is_replaced_leaves_the_replacement_alone`, `a_daemon_leaves_once_its_socket_is_gone_for_the_grace`, `a_daemon_stays_when_its_socket_comes_back_within_the_grace`); `self_check` unit tests |
| `96abf099` record naming another process | **PORT**, KEEP-RUST shape | upstream counts a `daemon.pid` that names another process as gone | the daemon judges such a record as `daemon_owner` does, off its tick and at most every 2 s: another daemon of the project that answers makes it step aside, and otherwise it publishes its own record over the judged one; a missing record is published again at once and counts as gone only while it cannot be | none | `daemon_state_files.rs` (Unix: `a_daemon_steps_aside_for_another_daemon_its_record_names`, `a_daemon_takes_its_record_back_from_a_process_that_is_no_daemon`); `self_check` unit tests `a_record_naming_another_daemon_makes_this_one_step_aside` and `a_record_naming_a_process_that_is_no_daemon_is_published_over` |

The differences from upstream are deliberate. A daemon that answers its hello
owns the project whatever its record names, so a record is judged by the OS's
answer only when no daemon answers. Rust has no public
`CODEGRAPH_DAEMON_ROOT_CHECK_MS` or `CODEGRAPH_DAEMON_ROOT_GRACE_MS`: the grace
is fixed at 30 s, and only a `test-hooks` build reads
`CODEGRAPH_TEST_GONE_GRACE_MS`. The check rides the existing 250 ms lifecycle
tick instead of a 5 s timer. A record that names another process is not taken
as proof that the project is gone, because a pull can replace `daemon.pid`;
the daemon publishes its own again unless another daemon of the project
answers. Upstream counts a missing `daemon.pid` as gone for Windows, where
`rd /s /q` removes everything but the open database. Rust publishes a missing
record again, so there it relies on `writer.pid`: the daemon opens it with
Rust's default sharing, which allows a delete, and the writer slot's `Missing`
grace then ends the daemon. That Windows path follows from the open flags and
is not measured. `codegraph index` already rebuilt past such a record without
signalling anyone, as row 16 records, and upstream's `daemon stop` advice and
stale `writer.pid` cases have no Rust counterpart: Rust has no `daemon stop`
command, and its writer lock is a kernel lock. The checks are described in
[`architecture.md`](../architecture.md#daemon-and-watch-lifecycle).

### 2026-12-02 — `ff5e73a5` (#3396) PORTED in a KEEP-RUST shape: a session attaches only to a daemon of its own user

Upstream `ff5e73a5` (#3396) makes an MCP session prove its project daemon
before handing the session over, and `584c03fe` gives the prompt hook the same
proof. Both commits are on colby `main` after the last discovery boundary
(`e8ddc4e2`). This change ports their daemon behavior with the operating
system's peer credentials instead of upstream's key file. It is on the branch
and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| `ff5e73a5` session proof | **PORT**, KEEP-RUST shape | after the hello's version check, the proxy sends a fresh challenge and verifies an HMAC-SHA256 proof under a per-user key in `~/.codegraph/daemon.key`, bound to the listening path | `crates/codegraph-daemon/src/peer.rs`: `transport::connect` checks the listener's user (Unix peer credentials, Windows pipe owner SID) before any byte is sent; the hello carries `projectIdentity` and `verify_daemon_hello` requires this project's | no graph or schema change; the hello gains the additive `projectIdentity` field, read only between same-version builds | `crates/codegraph-cli/tests/c_early_daemon/daemon_identity.rs` (`a_session_sends_nothing_to_a_rendezvous_of_another_user`, `a_hello_of_another_project_is_not_attached`); `proxy` unit tests `verify_daemon_hello_of_this_build_without_this_project_is_unproven` and `verify_daemon_hello_leaves_another_version_to_the_handover_whatever_its_project` |
| `ff5e73a5` unproven session | **PORT** | an unproven daemon is reported on stderr; the session serves in-process, neither polls it nor spawns a daemon to fight it for the socket | the warm path's `serve_unproven_rendezvous` and the lease keeper take the writer slot in-process when it is free and otherwise serve reads only; the rendezvous and its record are never removed; a replacement keeps the daemon and sends no drain request; an explicit `projectPath` service stays without live services | stderr lines only ([`mcp.md`](../mcp.md#daemon--live-watch)) | `c_early_daemon/daemon_identity.rs` (`a_session_that_cannot_prove_a_running_daemon_still_answers_reads`, `a_cold_session_that_cannot_prove_its_daemon_serves_reads`); `lease_keeper` and `project_service` unit tests for the unproven rendezvous |
| `584c03fe` daemon half | **PORT** with `ff5e73a5` | the daemon answers a client-hello challenge with the same proof | the same change, plus what upstream does not do: the daemon checks each client's user before its hello and closes an unproven connection, the Unix socket is `0600`, and the Windows pipe has an owner-only protected DACL | none | `c_early_daemon/daemon_identity.rs` (`a_daemon_answers_no_client_of_another_user`); `transport` tests `a_bound_daemon_socket_is_private_to_this_user` (Unix), `the_daemon_pipe_admits_only_this_user` and `a_second_listener_cannot_take_a_bound_pipe_name` (Windows) |
| `584c03fe` hook half | **N/A** | the prompt hook opens its own daemon connection to send a prompt | Rust's prompt hook explores in its own process and connects to no daemon; `6e4fd767`, which adds that path upstream, stays with the C-late batch | none | — |
| `1040d09f` (#2795, the 2026-10-22 audit's B 105), hello half | **PORT**; the launcher's polling budget stays with that row | each probe's wait for a daemon hello is capped by the time left | `read_daemon_hello` reads at most `MAX_HELLO_LINE_BYTES` (4096) bytes plus one, byte by byte, within 2 s in total on every platform, Windows included | none | `session::hello_bound_tests` (`a_hello_that_never_ends_is_given_up_within_its_deadline`, `a_hello_longer_than_its_cap_is_refused`, `the_hello_read_leaves_the_bytes_after_it_on_the_stream`); `c_early_daemon/daemon_identity.rs` `a_hello_that_never_ends_is_given_up_within_its_deadline` |

The shape is KEEP-RUST for two reasons. Rust reads the peer's credentials on
every supported platform, so the kernel vouches for the listener's user without
a shared secret. A per-user key file would be state outside the selected
project's index root, which hard invariant 5 of [`AGENTS.md`](../../AGENTS.md)
rules out. The hello binds to the project's identity, where upstream's proof
binds to the listening path. The checks are described in
[`architecture.md`](../architecture.md#daemon-and-watch-lifecycle).

### 2026-12-01 — #527 PORTED: served source stays inside the project root; stored-form paths KEEP-RUST

Upstream issue [#527](https://github.com/colbymchenry/codegraph/issues/527) was
fixed by `7fd8b4c1` (#724): path validation resolves symlinks, so a read outside
the project root is refused. This change ports both halves and adds a stricter
intake rule. It is on the branch and unreleased.

| Family | Decision | Source proof | Rust target | Graph / schema / API impact | Acceptance tests |
| --- | --- | --- | --- | --- | --- |
| #527 lexical half | **PORT** | `7fd8b4c1` refuses a path that leaves the root before it is read | `codegraph_core::project_path::{check_within_root, join_within_root}`, called first by the one source probe `CodeGraphEngine::project_source` | no graph or schema change; a refused file's view is an `isError: false` result with a `not served` note ([`mcp.md`](../mcp.md#source-outside-the-project-root)) | `codegraph-mcp` lib `outside_root` tests; `crates/codegraph-mcp/tests/outside_root_mcp.rs`; `crates/codegraph-cli/tests/outside_root_serving.rs` |
| #527 realpath half | **PORT** | `7fd8b4c1` compares the symlink-resolved path with the root | `crates/codegraph-mcp/src/outside_root.rs`: the canonical path is compared component by component with the root canonicalized when the engine opens | same as above; a file reached through a link out of the root keeps its stored rows and list results, and its source is not served | the same tests, including a root reached through a link |
| stored-form intake | **KEEP-RUST** | upstream stores a name as found and blocks the read later | the scan, scope membership, watcher, git fast path, extraction entry and Godot uid walks accept stored names only; a name with a backslash or one that is not valid UTF-8 is skipped with a CLI warning, not translated | extraction version 23 → 24 ([`equivalence.md`](../equivalence.md#v0562-regeneration-log)); `files.path` and `nodes.file_path` are stored form ([`data-model.md`](../data-model.md#files)) | `crates/codegraph-cli/tests/intake_containment.rs`; `crates/codegraph-cli/tests/upgrade_from_v056.rs`; the literal-name cases of `crates/codegraph-cli/tests/sync_convergence` |

The rule is stricter than upstream's: a path that cannot be stored exactly never
enters the index, so no later reader has to translate it. #935's link following
is unchanged. Files behind an in-project link to an outside directory stay
indexed, and only their source bodies and file views are not served. The same
change reads Godot scenes and `.gd.uid` sidecars under the clamped
`indexing.max_file_size` rather than without a limit, as the entry below
records them, and every reader in `source_file` refuses a file on a pseudo
filesystem once opened.

### 2026-12-01 — `329dd12f` (#3215) and `3ee59947` (#3180) PARTIAL: project files read only from regular files

Both commits are on colby `main` after the last discovery boundary
(`e8ddc4e2`). Their regular-file halves land in the `v0.56.2` patch, ahead of
the audit of that range, which takes these rows as recorded here. Neither half
changes the graph, and the extraction version does not move.

- **`329dd12f` (#3215), "what a walk answers doesn't depend on who asked
  first": PARTIAL.**
  - Regular-file half, PORT. Upstream counts a config name that is not a
    regular file as absent and never reads it. In Rust, every project input
    without a reader of its own goes through
    `codegraph_core::source_file::read_regular_to_string` or `read_regular_file`
    with `CONFIG_READ_LIMIT`. That covers the root and member `package.json`,
    `pnpm-workspace.yaml`, `go.mod`, the `tsconfig.json` chain, the root
    `.gitignore` (one reader for the scan and the pending-status fingerprint),
    `codegraph.json`, and the watcher's control-file digests. Godot scenes and
    `.gd.uid` sidecars use `read_regular_to_string_unlimited`, since a limit
    would change which scenes enter the uid map. A non-regular input reads as
    absent, as a missing one does. The readers also check the opened handle
    and read at most the limit plus one byte. Acceptance: the FIFO, device and
    `/dev/stdin` cases of
    `crates/codegraph-cli/tests/cli_non_regular_inputs.rs` (for example
    `init_reads_a_fifo_package_json_as_absent` and
    `init_reads_a_fifo_nested_go_mod_as_absent`) and the per-crate FIFO unit
    tests.
  - Alias-walk half, out of this patch. Order independence is already present:
    upstream's order-independence cases give identical answers in both ask
    orders at 1 and 16 threads on `v0.56.0`. The remaining gaps (TypeScript
    receivers typed through a type alias, Lua re-export chains past three hops,
    Pascal field chains, C macro renames) move the graph and wait for that
    range's audit.
- **`3ee59947` (#3180), "read node rows as arrays, and a source file through one
  open": PARTIAL.**
  - Source-read half, PORT. Upstream's resolver opens a source file with
    `O_NONBLOCK`, checks the handle with `fstat`, then reads it. Rust's
    `read_source_file` and `is_source_file` open the same way and check the
    handle, so an entry replaced between the path `stat` and the open is
    refused instead of waited on. The path `stat` stays: it stamps a file
    already over the size limit without opening it, as before. Acceptance:
    `source_file::tests::a_fifo_is_refused_without_blocking` and
    `an_oversize_file_is_stamped_without_being_opened` in `codegraph-core`.
  - Row-shape half, N/A. Reading `node:sqlite` rows as arrays is a
    TypeScript-only mechanism with no Rust counterpart.

### 2026-11-28 — `e8ddc4e2..461a5d87` AUDITED (v1.6.4)

- **Range:** colby `main` of 2026-10-22 (`e8ddc4e2`) to colby `v1.6.4`
  (`461a5d87`, tagged 2026-11-20): 324 commits, none of them merges; the first
  239 are the `v1.6.3` release (`ef4bd058`, tagged 2026-11-17). Classified
  against codegraph-rs `v0.56.0` (`73c8dd3`, extraction version 23, schema 10),
  with every fixture run on the released `0.56.0` binary. The row-by-row ledger
  is [`V1_6_4_AUDIT_2026-11-28.md`](V1_6_4_AUDIT_2026-11-28.md).
- **Method:** six groups by area, each classified and then verified by a pass
  that re-ran every `ALREADY-HAVE`, `KEEP-RUST` and `N/A` row with the commit's
  own upstream test fixture where one exists; a row with none, as most `N/A`
  rows are, was checked against the commit's file list and the Rust source.
  The verification changed 13 dispositions. An `ALREADY-HAVE` row stands only
  on its commit's own fixture, not on a probe of the shapes it names.
- **Findings:** 174 `PORT`, 66 `PARTIAL`, 8 `DEFER`, 9 `ALREADY-HAVE`, 63 `N/A`
  and 4 `KEEP-RUST`. Most of the range continues upstream's per-language
  precision work: Rust module paths and receiver chains, C and C++ member type
  references, Go and Kotlin receiver typing, Java overloads chosen by argument
  types, C# extension methods, JS/TS receivers bound by scope, Python module
  resolution, and PHP and Ruby receiver ancestry. 180 rows change the stored
  graph.
- **Routes:** 182 rows go to B, 22 to C-early, 41 to C-late and one to
  `v0.56.2`, with the regular-file half of a second; 78 need nothing.
  `77ee3484` (#2969) already shipped in `v0.56.1` as A10 (#358). The owner's
  decisions of 2026-11-27 and 2026-11-28 place the rows that `v0.56.2` and
  C-early take (OD-C13, OD-C15, OD-C19) and keep `d2facd72` (#3351, the former
  A1b item) in B. New frameworks, passes and commands wait for the owner's
  scope decision, which the audit file lists.
- **Earlier audits:** re-run with their commits' own fixtures, five of the ten
  `ALREADY-HAVE` rows of the 2026-10-22 audit's pass B are `PARTIAL` (B 9,
  B 61, B 66, B 82 and B 85, for B). Commits of this range supersede A 58, A 64,
  A 80, A 116, B 70, B 71, B 73, B 75 and B 78 of that audit in whole or in
  part. Upstream #1802's Java field-initializer walks (`9181dd1e`, in `v1.6.1`)
  are missing here (GAP-JAVA-FIELD-INIT, for B).
- **KNOWN_DIFFS.md:** the entries whose colby side changed say so and name
  their audit rows, among them C# extension methods (colby resolves them now)
  and nested receivers (colby keeps a Kotlin receiver chain of up to four
  segments whole, and a Python chain whole since #1926). 'Sync lanes' records
  row 78's framework-change difference, where the port is the side a fresh
  index agrees with. No new behavior is assumed to follow.
- **Not changed:** the tracked release stays `v1.6.2`; the discovery boundary
  moves to `461a5d87`.

### 2026-11-26 — `v0.56.0` RELEASED: #338 shipped

Release-please PR [#344](https://github.com/sunerpy/codegraph-rust/pull/344)
merged as `73c8dd3540bebc55f5d7abed6034152135353f43`, and tag `v0.56.0` was cut
at that exact commit.

- The merge has the tree of the PR's head `29d140d`, `f28673f…`.
- The bot's CI run
  [`45856309945`](https://github.com/sunerpy/codegraph-rust/actions/runs/45856309945)
  was re-run for the owner; its second attempt lost `macOS Watcher` to GitHub's
  macOS arm64 runner capacity ("not acquired by Runner of type hosted"), and
  the re-run of the failed jobs passed (attempt 3, all green). The PR was
  approved for the code owner and squash-merged at its head.
- The implementation PR #338 merged as `69afdf5`, with the tree of its
  reviewed head `a1a3b7e`, `5ed9e65…`. Main CI run
  [`45856236348`](https://github.com/sunerpy/codegraph-rust/actions/runs/45856236348)
  passed.

Release workflow run
[`45864204121`](https://github.com/sunerpy/codegraph-rust/actions/runs/45864204121)
passed all twelve jobs on its second attempt.

- The push of the release commit triggered it. On the first attempt the six
  builds and the tag check passed, but `Verify CI Passed` timed out after 30
  minutes waiting for main CI run
  [`45864204084`](https://github.com/sunerpy/codegraph-rust/actions/runs/45864204084),
  whose Windows tests take longer, so the release stayed a draft. When that run
  passed, `CI Success` included, the failed jobs were re-run; the exact-SHA gate
  then passed and the assets were attached.
- The release was published at 2026-11-26T17:46:35Z UTC.
- The official `codegraph-0.56.0-x86_64-unknown-linux-musl.tar.gz` digest is
  `d6ae0a65029547a70b9b004474a30d86fae896bb7e4d1c15aebbb1ba5e73a097`.

Black-box acceptance of the downloaded release, one script with 31 checks, all
passing:

- **Artifacts.** The release is not a draft, and its assets are the six
  archives and `SHA256SUMS`. `SHA256SUMS` and `gh attestation verify` passed
  for all six archives; every attestation names run `45864204121` and the tag
  commit. The binary reports `codegraph 0.56.0`, and its `.comment` section
  names rustc 1.98.0.
- **Upgrade.** An index the official `v0.55.2` built reads as outdated, one
  `sync` makes it current, and the result equals a fresh `init` (schema,
  extraction stamp and canonical graph). `v0.55.2` refuses a `v0.56.0` index for
  `search`, `sync` and `init` and writes nothing. A cold daemon-mode MCP session
  upgrades a `v0.55.2` index through its daemon.
- **OD-19.** With a schema row 11 added, `status` reports it, and `search`,
  `context`, `sync`, `init` and an MCP call refuse it, naming both versions,
  with no byte changed; `uninit --force` discards it and `init` then rebuilds
  the index.
- **Features.** Seeds from upstream's tests on the released binary: React
  Router lazy routes (#2480), Express named handlers (#1957), Go func-field
  synthesized edges with explore's Flow across one (#2745), jsx-render edges,
  explore's Flow with its dynamic-dispatch links (#2748), the viewer's
  `/api/steps` (`v0.55.2` answers 404), `codegraph context` in both formats
  against the frozen snapshots and its error contract, `[lua]` loader
  functions, and the Rust std gate's negative case. VB.NET is not checked: it is
  `OWNER-EXCLUDED` (OD-3).
- **Contracts.** `search`, `callers`, `callees` and `impact` `--json`, and
  `export` on two corpora, only add fields relative to `v0.55.2`.
- **Performance.** The frozen benchmark of the follow-up program (the official
  `v0.55.2` musl build against the final head's musl build, 24 cells of init at
  32, 4 and 1 threads on this repository and typescript-large and at 32 and 4
  threads on nine more corpora) is within budget in every cell: wall ×0.667 to
  ×0.988, peak RSS ×0.753 to ×1.140. typescript-large's one-file sync is ×1.115
  against `fec4fbb` on a GitHub runner, under the 1.5 cumulative line.

### 2026-11-26 — The follow-up pull request #338 merged, release pending: W7, W9, OD-19 and the `DEFER` rows of `b635dd46..e8ddc4e2`

- **Pull request:** [#338](https://github.com/sunerpy/codegraph-rust/pull/338)
  (`feat/v0.56-followups` onto `main` at `8c18a34`), squashed into one commit,
  `feat: framework resolvers, synthesis and codegraph context`. Status: merged,
  release pending. Release Please releases it as `v0.56.0`; that release's
  entry records the check of the downloaded binaries, and the two dated audits
  get their closeout sections then.
- **Index upgrade:** the extraction version moves once, 22 → 23, in the branch's
  first commit (`c5514d8`), before any graph change; the schema stays 10. An
  index `v0.55` built reads as outdated and is rebuilt once by `codegraph sync`,
  a daemon's catch-up or the first MCP access; `upgrade_from_v055` replays a
  real `v0.55.2` index through those paths. A binary now refuses an index a
  newer schema wrote, and leaves its bytes alone (OD-19).
- **What landed:** framework-edge infrastructure and the resolver's name on its
  edges; React, NestJS and Nuxt fixes; the explore Flow and its
  dynamic-dispatch links; the client routers (Next.js, Expo Router, React
  Router, TanStack Router, Vue Router, Svelte and SvelteKit, Angular); the
  synthesis stage and its passes (render, override, interface, registry, JSX,
  Go, the framework dispatch synthesizers, C and C++ function pointers,
  navigation links, SvelteKit, Vue and Angular templates); the server
  frameworks and their route naming (Express, Astro, Django, Flask, FastAPI,
  Spring, Play, Laravel, Drupal, Rails, ASP.NET, Vapor, SwiftUI, UIKit, axum,
  actix and Cargo workspaces, Go, GoFrame); cross-tier channels and test
  requests; the React Native, Expo modules, Fabric and Swift–Objective-C
  bridges; the viewer's Steps, Screens and branch conditions; sync lanes for
  routes and navigation; the ArkUI, Nix, Terraform and Erlang bridges;
  explore's relevance ranking and skeletons; `codegraph context`; #1617's Lua
  module loaders; Rust-side sync and watcher fixes (W7-27, W7-29, W7-31); and a
  JSX tag in a `.js` file rendering its component (W7-28). The KEEP-RUST
  divergences each item chose are in [`KNOWN_DIFFS.md`](KNOWN_DIFFS.md).
  W9-00 adopts four performance strategies: resolving the next batch while the
  current one is written, reading each scope's receiver declarations once per
  file, a short quiet window for one or two saved files, and a sync that reruns
  only the synthesis passes whose inputs changed.
- **The 2026-10-10 audit:** every `PLANNED (follow-up PR)` row landed, except
  VB.NET and its rows, `OWNER-EXCLUDED`, and the 26 strategies, which W9-00
  decides in [`V1_5_PERF_DISPOSITIONS_2026-11-26.md`](V1_5_PERF_DISPOSITIONS_2026-11-26.md). Its new "Follow-up
  pull request status" section lists the commits.
- **The 2026-10-22 audit:** 18 of the 21 `DEFER` rows landed, with #2420 (B 17)
  and A 56 and A 57 whole and B 84's Go half; A 106 is `OWNER-EXCLUDED`; B 60
  and B 98 stay `DEFER` for the next round (OD-B55). Its open question 1, #2683
  on Windows, waits for the next round (OD-B4); open question 3, the Rust std
  gate, is `ALREADY-HAVE`, pinned by a probe (W0-05). Its new section lists the
  commits and the rows with parts landed.
- **VB.NET `OWNER-EXCLUDED`** (OD-3, pre-authorized 2026-10-10, executed
  2026-11-26): the trial of `tree-sitter-vb-dotnet =0.1.0` passed the licence,
  build, ABI, audit and smoke checks, but only 74 of 124 upstream test sources
  (59.7%) parsed without an error, against a 95% bar. The crate is the only
  VB.NET grammar on crates.io, and the grammar manifest forbids vendoring one.
  The 2026-10-10 audit's new section names the rows and the evidence.
- **Older ledger rows #338 ports** (those entries stay as written):
  - the 2026-06-24 entry's `DEFER` rows "Framework dispatch synthesizers", all
    eleven items (GoFrame `g.Meta` (#747) in W7-16c; Laravel events, Sidekiq,
    MediatR, Spring `publishEvent`, Celery and redux-thunk in W7-16a and
    W7-16d; Vuex, Pinia and RTK Query in W7-16b; the object-literal registry in
    W7-14d), and "C/C++ function-pointer dispatch (#932)", in W7-17a and
    W7-17b;
  - the two 2026-06-28 entries' `703629e` (C/C++ function-pointer command
    tables: macro-built, conditional and bare-array tables), in W7-17a. It is
    #991 (PR #1003); the 2026-07-06 entry's DEFERRED list pairs it with #1043,
    the templated-base inheritance change it describes;
  - the 2026-07-14 Metal and CUDA entry's #1172 `cppLocalFnPtrs`, "DEFERRED
    within G", in W7-17a;
  - the 2026-07-14 #1212 entry's sub-part 4, the c-fnptr LRU-bounded caches,
    with #1562 (`81e1f4a9`), recorded "N/A (pass absent)": the pass exists now,
    and its caches are not ported, since the Rust pass compiles no pattern per
    name. Table 9.1's rows 15–17 (`d510de4`, `c6850d7`, `69ea438`) measure
    the pass in W9-00: row 15 is `ALREADY-HAVE`, row 16's fused body is
    `ALREADY-HAVE` and its registration filter `REJECTED_BY_PROFILE`, and row 17
    is `N/A`;
  - the deferred framework bridges of the H1 (ArkTS), H3 (Nix), H4 (Terraform)
    and H5 (Erlang) entries of 2026-07-15 and 2026-07-16, in W7-24a to
    W7-24d, with three upstream commits no ledger had recorded: #1174
    (`f8cdbe3c`, Terraform remote state, provider aliases and `moved`, `import`
    and `check` blocks) in W7-24c, and #1168 (`a5b8cd8e`, calls in Erlang macro
    bodies) and #1169 (`a0208fea`, escripts and `.app` and `.app.src` files) in
    W7-24d;
  - the 2026-07-10 evaluation's #1180 and the 2026-08-02 audit's #1461,
    recorded when this port had no Spring config-key or route resolver, in
    W7-19c's Spring resolver; likewise `V1_6_1_AUDIT_2026-09-30.md`'s #1827
    (N/A then) in W7-19c and its F9 ASP.NET groups (`bc45e907`) in W7-19f,
    `V1_6_TRIAGE_2026-08-27.md`'s #1547 (N/A then) in W7-19g's Vapor routes,
    and #1631's `fileExists` disk half (`POST_V1_6_MAIN_2026-09-15.md`), which
    W7-17b's reads of non-indexed includes apply.
- **Left for the next round:** listed in Current alignment above, each with the
  owner decision that left it.
- **Not changed:** the tracked release stays `v1.6.2`, and the discovery
  boundary stays `e8ddc4e2`: this pull request runs no new audit.

### 2026-10-22 — `b635dd46..e8ddc4e2` AUDITED; its `DEFER` rows join the follow-up pull request

- **Range:** colby `main` of 2026-10-07 (`b635dd46`) to colby `main` of
  2026-10-22 (`e8ddc4e2`): 225 commits, none of them merges, and no new
  upstream tag. Classified against codegraph-rs `v0.55.1` (`4a7e158`,
  extraction version 22, schema 10), with every probe run on the released
  `0.55.1` binary. The row-by-row ledger is
  [`POST_V1_6_2_MAIN_2026-10-22.md`](POST_V1_6_2_MAIN_2026-10-22.md).
- **Findings:** 147 `PORT`, 36 `PARTIAL`, 21 `DEFER` (to the W7, W8 and W9
  items of the follow-up pull request), 10 `ALREADY-HAVE`, 10 `N/A` and one
  `KEEP-RUST`. Most of the range continues upstream's per-language precision
  sweep: C++ receiver typing and overload choice, Go and Rust receiver typing,
  JS/TS module and receiver resolution, and incremental-sync convergence. The
  probes also found older Rust gaps that some rows build on: Go `const` and
  `var` blocks, Pascal routine bodies and class heritage, Objective-C
  file-scope variables, several JS/TS re-export shapes and TS interface
  heritage.
- **Verification:** both `ALREADY-HAVE` rows of the native-language pass
  failed part of their upstream test's own fixture and are `PARTIAL` (#2769,
  #2773); the audit file records the method.
- **Owner decisions (2026-10-22):** the follow-up pull request (W7, W8, W9 and
  OD-19, extraction version 23) also takes the 21 `DEFER` rows, which change
  the code those items port; the 183 `PORT` and `PARTIAL` rows wait for a later
  program with its own extraction-version move. The older gaps become G18 to
  G25, each ported before the rows that need it. The C lone-macro `KEEP-RUST`
  rule is reopened: C will follow upstream (#2709) when that row is ported. The
  jsx-render pass of W7-14 builds on Rust's tree-based JSX references, not on
  upstream's text scanner.
- **Not changed:** the tracked release stays `v1.6.2`; the discovery boundary
  moves to `e8ddc4e2`.

### 2026-10-22 — `v0.55.2` RELEASED: #335 shipped

Release-please PR [#336](https://github.com/sunerpy/codegraph-rust/pull/336)
merged as `e62ccab464ea558f41e88077383b38689605bb14`, and tag `v0.55.2` was cut
at that exact commit.

- The merge has the tree of the PR's head `be301e4`, `1c057b4…`.
- The owner re-ran the bot's CI run
  [`39819839480`](https://github.com/sunerpy/codegraph-rust/actions/runs/39819839480)
  (attempt 2, all green) and approved the PR as code owner.
- The implementation PR #335 merged as `139fb0a`, with the tree of its reviewed
  head `47f248b`, `e83f840…`. Main CI run
  [`39819780373`](https://github.com/sunerpy/codegraph-rust/actions/runs/39819780373)
  passed.

Release workflow run
[`39832317763`](https://github.com/sunerpy/codegraph-rust/actions/runs/39832317763)
passed all twelve jobs on its first attempt.

- The push of the release commit triggered it.
- Its CI gate took the exact-SHA branch over main CI run
  [`39832317746`](https://github.com/sunerpy/codegraph-rust/actions/runs/39832317746),
  whose required `CI Success` passed.
- The release was published at 2026-10-22T19:00:51Z UTC.
- The official `codegraph-0.55.2-x86_64-unknown-linux-musl.tar.gz` digest is
  `0b123f6010cf3a5831973ec9bb086f39c41536226b29a655a86d34ebc4118592`.

Black-box acceptance of the downloaded release:

- **Artifacts.** The release is not a draft, and its assets are the six
  archives and `SHA256SUMS`. `SHA256SUMS` and `gh attestation verify` passed
  for all six archives, and every attestation names run `39832317763`. The
  binary reports `codegraph 0.55.2`, and its `.comment` section names rustc
  1.98.0.
- **Behavior.** One script makes 15 checks over the four defects: what the
  official `v0.54.0` `uninit --force` left, an index `v0.54.0` built, an `init`
  killed after it published `building` following an uninit (871 files), and a
  current index beside the tombstone. All 15 pass with `v0.55.2`.
- **Control.** The same script fails 10 of the 15 checks with `v0.55.1`; the
  five it passes there (`init` recovery and blocked reads) already worked.

### 2026-10-22 — The uninit tombstone keeps an index for an explicit `init` (#335)

Not an upstream port: four lifecycle defects around the tombstone
`uninit --force` writes. All were reproduced on the released `v0.55.1` binary,
the first with what the released `v0.54.0` left.

- **An older version's uninit read as `outdated`.** The state gate compared
  extraction versions before phases, so `sync`, and the catch-up of a session
  with `CODEGRAPH_NO_DAEMON=1`, rebuilt an index the user had removed, beside
  its tombstone, after which `status` and every read failed. An older
  `uninitialized` phase now classifies as `uninitialized`. This closes the open
  item of the daemon-upgrade entry below.
- **`uninit --force` refused an index an older version built**, so removing it
  took a full `sync` first. It now removes it as it is.
- **Rebuilds under the tombstone.** After an uninit, an `init` interrupted
  after it published `building` left that phase beside the tombstone. The read
  error recommended `index --force`, which rebuilt the whole index and left
  `current` beside the tombstone, unreadable until another `init`. A reindex
  and the migration a sync escalates to now refuse a namespace that holds the
  tombstone, and `status` and the read errors name `codegraph init`.
- **`status` failed on a current index beside the tombstone.** It now reports
  a degraded diagnostic with `codegraph init` as the recovery.

The kirocodex review (`--risk high`) failed round 1 with one blocking item:
`status` still recommended `sync` for an `outdated` index under the tombstone.
Round 2 passed on head `47f248b`, and #335 merged as `139fb0a` with that head's
tree.

### 2026-10-22 — `v0.55.1` RELEASED: #330 shipped

Release-please PR [#331](https://github.com/sunerpy/codegraph-rust/pull/331)
merged as `44fd8af13bff241c0706e463d953192b9ee33198`, and tag `v0.55.1` was cut
at that exact commit.

- The merge has the tree of the PR's head `9f7536e`, `4bfbe91…`.
- The owner re-ran the bot's CI run
  [`39746633290`](https://github.com/sunerpy/codegraph-rust/actions/runs/39746633290)
  (attempt 2, all green) and approved the PR as code owner.
- The implementation PR #330 merged as `b6f0106`, with the tree of its reviewed
  head `fd097d4`, `e60702f…`. The kirocodex review failed round 1 on the
  earlier head `8bb6e0a` with one blocking item and passed round 2 on
  `fd097d4` with none. An earlier attempt had ended without a verdict when the
  reviewer's connection dropped. Main CI run
  [`39746576444`](https://github.com/sunerpy/codegraph-rust/actions/runs/39746576444)
  passed.

Release workflow run
[`39754559422`](https://github.com/sunerpy/codegraph-rust/actions/runs/39754559422)
passed all twelve jobs on its first attempt.

- Unlike `v0.55.0`'s, the push of the release commit was delivered, so the run
  was triggered by that push.
- Its CI gate took the exact-SHA branch over main CI run
  [`39754559497`](https://github.com/sunerpy/codegraph-rust/actions/runs/39754559497),
  whose required `CI Success` passed. The release-PR fallback and the
  publish-time recheck were skipped.
- The release was published at 2026-10-22T09:47:47Z UTC.
- The official `codegraph-0.55.1-x86_64-unknown-linux-musl.tar.gz` digest is
  `298e179a6dc0eb7972e330cf3cbc4a563c0862ca0c50f23402328a93d98d8fa4`.

Black-box acceptance of the downloaded release:

- **Artifacts.** The release is not a draft, and its assets are the six
  archives and `SHA256SUMS`. `SHA256SUMS` and `gh attestation verify` passed
  for all six archives, and every attestation names run `39754559422`. The
  binary reports `codegraph 0.55.1`, and its `.comment` section names rustc
  1.98.0.
- **Cold start.** An index built by the official `v0.54.0` and one built by
  `v0.53.0` each received a cold `v0.55.1` `serve --mcp` session. Its daemon
  upgraded the index to `current` with no manual `sync`. A write then reached
  the index, and the index exported byte-identical to a fresh `init` of the
  same tree.
- **Daemon replacement.** A `v0.55.1` session replaced a `v0.54.0` daemon that
  served a `v0.54.0` index. The new daemon upgraded the index, with the same
  results.
- **Control.** The same scripts fail against `v0.55.0`. With it, the index stays
  `outdated`, and no `v0.55.0` daemon comes up.

This closes the known issue in the `v0.55.0` entry below.

### 2026-10-22 — The daemon upgrades an index an older extraction version built

Not an upstream port: a fix for the known issue the `v0.55.0` release entry
records. In the default daemon mode, nothing upgraded an index an older
extraction version built:

- the cold `serve --mcp` session defers to its daemon;
- the daemon's startup gate admits only a `current` index;
- so tool calls answered "outdated" until a manual `codegraph sync`.

#330 makes the daemon run `codegraph_watch::upgrade_outdated_index_once` before
that gate.

- **What it upgrades.** It rebuilds only a complete older index: an `outdated`
  namespace whose authoritative slot records the `current` phase, no
  uninitialized tombstone, and the database file. All three are checked under
  the one exclusive lease the migration then reuses.
- **Why the checks are needed.** The state gate classifies every phase an
  older version wrote as `outdated`. Without the checks, a daemon would rebuild
  the database an older `uninit --force` removed.
- **What it leaves alone.** Anything else stays untouched for the unchanged
  gate to refuse.
- **When the upgrade fails.** A failed upgrade stops that daemon before the
  gate. The rebuild's last step publishes `current`, and the publisher's
  directory sync can still fail after that, so the gate alone could have served
  an index whose upgrade had just failed. The kirocodex review's round-1 item
  was exactly this.

Still open, older than this release: `codegraph sync` migrates every
`outdated` namespace, so it would also rebuild an older binary's
`uninit --force` leftovers. This comes from reading the code path. It was not
reproduced, and #330 does not change it.

The same PR gives every `plain_output` test project its own temporary
directory. Two tests that started within one clock tick shared one, and the
first to finish deleted the other's project, as in #325's first CI attempt.

On #330's head `8bb6e0a`, Windows Tests failed once in
`catch_up_absorbs_offline_edit`: its first tool call took 4.88 s against a 2 s
bound. That test forces direct mode, and it passed on the heads before and
after.

### 2026-10-22 — CLOSEOUT: `v1.6.1 → v1.6.2` sync COMPLETE in codegraph-rs `v0.55.0` (tracked parity advanced to `v1.6.2`)

The 2026-10-10 audit covered `f4ddf508..b635dd46`: 268 commits, of which the
first 180 make up `v1.6.2`. #322 landed every row the program kept for
`v0.55.0`, waves W0 to W6 and W10, in 206 commits squashed into `0796c8a`.
The audit's status column now reads `LANDED` with those commits and #322,
`ALREADY-HAVE`, `KEEP-RUST`, `N/A`, `OWNER-EXCLUDED`, or `PLANNED (follow-up
PR)`; no row is still `PLANNED` for this release.

The tracked release moves to `v1.6.2`, the newest formal tag before
`b635dd46`. Everything portable through it has landed, except the owner's
exceptions in Current alignment, and the downloaded `v0.55.0` binaries are
verified in the release entry below. The rows `PLANNED (follow-up PR)` get
their own entry when that pull request lands. The next discovery starts at
`b635dd467f0578926a9c01a37b9d28d2b26689f1..origin/main`.

### 2026-10-22 — `v0.55.0` RELEASED: #322 shipped

The implementation PR #322 merged as `0796c8a`, with the tree of its reviewed
head `f5287d0` (`93c051b…`). The final kirocodex goal review failed on the
previous head `d21291b` with two blocking items and passed on `f5287d0` with
none. Main CI run
[`39599579698`](https://github.com/sunerpy/codegraph-rust/actions/runs/39599579698)
passed.

Release-please PR [#325](https://github.com/sunerpy/codegraph-rust/pull/325)
merged as `5f96a741504e656fd9f6bed138b288ab22a490a0`, with the tree of its head
`67a9a9d`, `029198b…`.

- The owner approved it as code owner. One Linux test failed in its CI run
  [`39605156993`](https://github.com/sunerpy/codegraph-rust/actions/runs/39605156993)
  (`plain_output`, a temporary directory two tests can share); the re-run of
  the failed jobs passed, so attempt 2 is all green.
- GitHub never delivered the push event of that merge. The commit has no
  workflow run and no check suite, and the repository activity log has no
  merge entry for it, though every earlier merge has one. Release Please runs
  only on push, and the exact-SHA gate needs a CI push run on the release
  commit, which `ci.yml` cannot produce later. The release stalled.
- #327 merged as `b02b563`. A manual Release dispatch may now name the release
  PR's own CI run; it is accepted only while the release commit has no CI push
  run, and only for a run on the same tree, and a CI push run that appears
  later must pass before publication. That merge's push was delivered: Release
  Please created tag `v0.55.0` at `5f96a74` and the draft. Its run
  [`39698159119`](https://github.com/sunerpy/codegraph-rust/actions/runs/39698159119)
  was cancelled once the draft existed, because its exact-SHA gate could not
  pass.

Release workflow run
[`39698634632`](https://github.com/sunerpy/codegraph-rust/actions/runs/39698634632),
dispatched on `main` with `tag_name=v0.55.0` and `ci_run_id=39605156993`,
passed all twelve jobs on its first attempt.

- The CI gate accepted #325's run `39605156993` (attempt 2, head `67a9a9d`,
  tree `029198b…`), since `5f96a74` has no CI push run; the publish-time check
  found none either.
- Every build job checked out tag `v0.55.0` and verified that it resolves to
  `5f96a74`. The attestations name the dispatch run and its commit `b02b563`.
- The release was published at 2026-10-22T00:34:16Z UTC.
- The official `codegraph-0.55.0-x86_64-unknown-linux-musl.tar.gz` digest is
  `c3503ff2f91c863b65d9d0c8c148eea047c92fd1553cfd0eb4be62e22c0357cc`.

Black-box acceptance of the downloaded release, against the official `v0.54.0`:

- **Artifacts.** `SHA256SUMS` and `gh attestation verify` passed for all six
  archives. The binary reports `codegraph 0.55.0`, and its `.comment` section
  names rustc 1.98.0.
- **Upgrade.** On this repository's `14c4f93` tree, an index built by
  `v0.54.0` (extraction version 21) is `outdated` to `v0.55.0`. One `sync`
  makes it current at extraction version 22 with nothing pending, and its
  `export` is byte-identical to a fresh `init` (20,241 nodes, 67,962 edges).
  `v0.54.0` reports the `v0.55.0` index as `future`, refuses `sync` and
  `search`, and leaves every file of the index byte-identical.
- **Daemon.** A `v0.54.0` session and its daemon run on a `v0.54.0` index.
  After `codegraph sync`, a `v0.55.0` session replaces that daemon ("replaced
  the daemon an older codegraph install left running"), and a write reaches the
  index. Without the `sync`, see the known issue below.
- **Cold start.** With the idle timeout at 4 s, the daemon of a cold
  `v0.55.0` session is still alive after 8 s, and an edit then reaches the
  index. `v0.54.0`'s daemon idle-exits under the open session, and the edit
  never arrives.
- **Bulk rename.** With a live session, 600 files renamed at once leave
  nothing pending after 4.9 s, and the index equals a fresh `init` of the
  renamed tree.
- **Graph.** 20 seeds from the program's inputs hold on `v0.55.0`; 14 of them
  do not hold on `v0.54.0`. The 20 include a C# base list, a Vue
  `<script setup>` call, a Svelte instance call, Go embedding, a TS value
  reference, static member reads in Java and Rust, a Kotlin property type, an
  import that binds its file, `it()` no longer binding a project property, a
  `super` call that is not a self call, Python bases, overloads by arity, a
  type parameter that stays in scope, and a sync that retries a failed TS
  import or PHP `require`.
- **Contract.** On the same tree, the `--json` output of `search`, `callers`,
  `callees` and `impact` has the same fields and types as `v0.54.0`'s;
  `export` adds `metadata.valueRef` on edges and changes nothing else.
- **MCP.** A second `serve --mcp` session beside a running daemon, and one
  launched in `$HOME`, both answer MCP 2026-07-28 `server/discover` and
  `tools/list` with `resultType: "complete"`. A 2025-06-18 `initialize` gets
  2025-06-18 back. `v0.54.0` answers `server/discover` with "Method not
  found".
- **Performance.** The published Linux binary exports the same graph as the
  benchmarked `f5287d0` candidate. At 4 threads on this repository its wall
  time and peak RSS are 11.41 s and 261 MiB, against 11.39 s and 271 MiB
  (medians of 3 runs).

**Known issue, older than this release.** In the default daemon mode, an
index an older extraction version built is never upgraded on its own. The
session defers to the daemon, and the daemon refuses to start on an
`outdated` index, so MCP tool calls answer "state-gated Store open rejected
index state outdated" until `codegraph sync` runs. `v0.54.0` does the same on a
`v0.53.0` index. With `CODEGRAPH_NO_DAEMON=1`, the session upgrades the index
itself. `v0.55.0` moves the extraction version from 21 to 22, so every
`v0.54.0` index needs one `codegraph sync <project>`. The owner decided on
2026-10-22 to fix this in a patch release.

**Benchmark.** Baseline: the official `v0.54.0` musl binary. Candidate: the
`f5287d0` musl build with the Release workflow's toolchain (zig 0.15.1,
cargo-zigbuild 0.23.0, rustc 1.98.0). The cells are this repository's
`14c4f93` archive and typescript-large at 32, 4 and 1 threads, and the nine
other registry corpora at 32 and 4. Each binary ran `codegraph init` six times
per cell, interleaved with the other, on a 32-core Linux host (Xeon 6975P-C,
Ubuntu 24.04, kernel 7.0). The first run is dropped; the figures are the median
and range of the other five. Every kept run exited 0 and produced the same
canonical graph as its binary's other runs. All 24 cells are within the
budget: peak RSS at most 1.15x, and wall at most 1.10x or rows per second at
least 0.90x.

| corpus | threads | canonical rows | wall | rows/s | peak RSS |
| --- | ---: | --- | --- | ---: | --- |
| repo-14c4f93 | 32 | 142,230 → 166,893 (1.173x) | 8.19 s (7.90–8.36) → 8.67 s (8.39–8.89), 1.058x | 1.109x | 554 MiB (550–557) → 440 MiB (438–448), 0.795x |
| repo-14c4f93 | 4 | 142,230 → 166,893 (1.173x) | 12.89 s (12.79–12.99) → 11.39 s (11.38–11.44), 0.883x | 1.328x | 262 MiB (261–265) → 270 MiB (270–272), 1.032x |
| repo-14c4f93 | 1 | 142,230 → 166,893 (1.173x) | 36.29 s (36.14–36.34) → 29.02 s (28.72–29.07), 0.800x | 1.467x | 228 MiB (226–231) → 241 MiB (240–241), 1.056x |
| typescript-large | 32 | 236,805 → 243,505 (1.028x) | 17.62 s (17.30–17.73) → 15.27 s (14.96–15.77), 0.866x | 1.187x | 684 MiB (679–694) → 546 MiB (544–555), 0.797x |
| typescript-large | 4 | 236,805 → 243,505 (1.028x) | 38.39 s (38.24–38.95) → 20.66 s (20.61–20.71), 0.538x | 1.911x | 392 MiB (386–394) → 336 MiB (336–338), 0.859x |
| typescript-large | 1 | 236,805 → 243,505 (1.028x) | 120.07 s (119.56–120.57) → 47.77 s (47.61–47.86), 0.398x | 2.585x | 358 MiB (356–360) → 313 MiB (313–315), 0.876x |
| fd-small | 32 | 2,470 → 3,003 (1.216x) | 0.21 s (0.21–0.21) → 0.21 s (0.21–0.21), 1.000x | 1.216x | 275 MiB (273–276) → 122 MiB (121–124), 0.443x |
| fd-small | 4 | 2,470 → 3,003 (1.216x) | 0.21 s (0.21–0.21) → 0.21 s (0.21–0.21), 1.000x | 1.216x | 61 MiB (57–61) → 39 MiB (38–40), 0.644x |
| tokio-medium | 32 | 35,448 → 44,937 (1.268x) | 2.02 s (2.00–2.02) → 2.02 s (2.02–2.07), 1.001x | 1.266x | 355 MiB (353–359) → 205 MiB (203–205), 0.577x |
| tokio-medium | 4 | 35,448 → 44,937 (1.268x) | 2.37 s (2.32–2.37) → 2.22 s (2.22–2.22), 0.937x | 1.353x | 95 MiB (94–97) → 80 MiB (80–81), 0.847x |
| express-medium | 32 | 11,846 → 12,046 (1.017x) | 0.97 s (0.97–1.02) → 0.62 s (0.57–0.62), 0.635x | 1.602x | 342 MiB (342–346) → 182 MiB (179–182), 0.532x |
| express-medium | 4 | 11,846 → 12,046 (1.017x) | 2.87 s (2.87–2.87) → 0.52 s (0.51–0.52), 0.179x | 5.666x | 72 MiB (71–75) → 55 MiB (54–57), 0.769x |
| leveldb-small | 32 | 17,260 → 17,479 (1.013x) | 0.97 s (0.97–1.02) → 0.97 s (0.97–0.97), 0.998x | 1.015x | 286 MiB (283–292) → 119 MiB (117–122), 0.416x |
| leveldb-small | 4 | 17,260 → 17,479 (1.013x) | 1.27 s (1.22–1.27) → 1.02 s (1.02–1.02), 0.802x | 1.262x | 77 MiB (75–78) → 62 MiB (62–63), 0.806x |
| gson-medium | 32 | 34,746 → 43,157 (1.242x) | 2.07 s (2.02–2.07) → 2.22 s (2.22–2.23), 1.074x | 1.157x | 371 MiB (369–373) → 248 MiB (242–249), 0.668x |
| gson-medium | 4 | 34,746 → 43,157 (1.242x) | 4.12 s (4.07–4.12) → 4.12 s (4.07–4.17), 1.000x | 1.242x | 100 MiB (98–101) → 94 MiB (93–96), 0.932x |
| newtonsoft-large | 32 | 81,453 → 109,589 (1.345x) | 7.49 s (7.34–7.54) → 8.14 s (7.94–8.14), 1.087x | 1.238x | 416 MiB (414–421) → 360 MiB (355–363), 0.865x |
| newtonsoft-large | 4 | 81,453 → 109,589 (1.345x) | 14.79 s (14.74–14.84) → 12.84 s (12.79–12.94), 0.868x | 1.550x | 161 MiB (161–162) → 175 MiB (173–177), 1.086x |
| alamofire-small | 32 | 7,043 → 10,295 (1.462x) | 0.52 s (0.52–0.52) → 0.72 s (0.72–0.72), 1.388x | 1.053x | 330 MiB (321–334) → 195 MiB (185–195), 0.590x |
| alamofire-small | 4 | 7,043 → 10,295 (1.462x) | 0.62 s (0.62–0.62) → 0.82 s (0.82–0.82), 1.326x | 1.103x | 71 MiB (71–72) → 59 MiB (58–61), 0.833x |
| redis-medium | 32 | 65,393 → 67,446 (1.031x) | 4.07 s (4.07–4.12) → 4.22 s (4.07–4.42), 1.037x | 0.995x | 270 MiB (262–276) → 198 MiB (197–203), 0.734x |
| redis-medium | 4 | 65,393 → 67,446 (1.031x) | 3.07 s (3.02–3.07) → 3.22 s (3.17–3.27), 1.049x | 0.983x | 129 MiB (126–131) → 121 MiB (119–122), 0.936x |
| kong-medium | 32 | 41,516 → 41,516 (1.000x) | 3.02 s (2.97–3.07) → 2.22 s (2.22–2.27), 0.735x | 1.360x | 402 MiB (391–407) → 241 MiB (236–243), 0.598x |
| kong-medium | 4 | 41,516 → 41,516 (1.000x) | 5.53 s (5.48–5.58) → 2.67 s (2.62–2.67), 0.483x | 2.070x | 116 MiB (115–117) → 89 MiB (88–90), 0.765x |

### 2026-10-16 — the codegraph-rs `v0.55.0` program SPLIT into two pull requests (OD-18)

- **Decision:** asked about the program's progress after it had run more than
  a week, the owner split it. `v0.55.0` ships waves W0 to W6 and W10 of the
  2026-10-10 program; a follow-up pull request ships W7 (the UI family F1–F12:
  framework navigation edges and routers, the synthesis stage, cross-tier
  channels, server route naming, the explore Flow, Steps and Screens, the React
  Native bridge, and the other framework resolvers), W8 (VB.NET) and W9
  (`codegraph context`, #1617 and the 26 v1.5.0 performance strategies).
- **Ledger:** the audit's rows under W7, W8 and W9 are `PLANNED (follow-up PR)`,
  which until now marked only OD-19's schema check; a row that lands only
  partly in `v0.55.0` is `LANDED` for that half and `PLANNED (follow-up PR)`
  for the other. The audit's Corrections table records the split.
- **Extraction version:** `v0.55.0` moves it once, 21 → 22. An index it builds
  reads `Current` under any binary whose version is still 22, so the follow-up
  pull request must move it to 23 in its own commit before its first
  graph-changing one (updating `PREVIOUS_EXTRACTION_VERSION` in
  `crates/codegraph-store/tests/index_state.rs` with it), or unchanged files
  would never get the new frameworks, synthesis and VB.NET semantics. It also
  adds an upgrade test from a real `v0.55.0` index, over `codegraph sync` and a
  daemon's catch-up.
- **Not changed:** the tracked release stays `v1.6.1`; the discovery boundary
  stays `b635dd46`.

### 2026-10-12 — `V1_5` #1346's C++ part, and #1070 and #1100 as pre-parse passes, PORTED (W4-CPP-01)

- **What:** the C++ pre-parse now runs upstream `preParseCppSource`'s passes in
  its order (`b635dd46`): #2186's access-specifier rewrite and
  mid-declaration conditional flattening; #1070's class-head macros (with
  #2449's macro runs and arguments) and #1100's inline-specifier macros, which
  Rust had only as walk-time recoveries (those stay as the fallback); #2449's
  pointer, trailing, declarator and leading attribute-macro passes; #1346's
  lone macro lines and directive-line restore. Row 53 of
  [`V1_5_COMMIT_MANIFEST.md`](V1_5_COMMIT_MANIFEST.md) recorded #1346
  (`2d72891`) `N/A` with "selected fixes port separately"; that row stays as
  written.
- **KEEP-RUST:** in C++ the C leading attribute macro is blanked only with a
  `#define` proving it, as in C; the lone macro line pass runs for C++ only, so
  C extraction is byte-identical; an inline-specifier macro inside a literal is
  never blanked.
- **Graph:** no golden corpus changes; the precision corpora are reviewed in
  the W4b evidence.

### 2026-10-10 — CORRECTED: four ledger and doc statements that disagreed with the code

Found by the 2026-10-10 audit (§1.6 of
[`V1_6_2_AUDIT_2026-10-10.md`](V1_6_2_AUDIT_2026-10-10.md)); the entries they
correct stay as written.

- **`ns::compute` resolution.** The 2026-07-14 Release D entry says `ns::fn()`
  calls "resolve for free via the existing qualified-name matcher". They do
  not: the extractor records `ns::compute()` as the bare `compute`, and the
  cpp golden shows the edge `resolvedBy: exact-match`.
  [`equivalence.md`](../equivalence.md) now says so.
- **#226 (`1c180a4`) is KEEP-RUST.** Its S3 unique-candidate receiver-word gate
  compares the whole qualified name and refuses Lua untyped receivers that
  upstream #2153 keeps, so it is stricter than upstream. It is now recorded as
  a deliberate divergence.
- **#1728 (`9a324874`) was never recorded.** Upstream reads
  `.git/info/exclude` and the global `core.excludesFile`. The repository's own
  `.git/info/exclude` is planned for v0.55.0; the global file is KEEP-RUST,
  because reading per-user configuration from outside the project breaks
  project containment (AGENTS.md invariant 5).
- **KNOWN_DIFFS listed ported behavior as deferred.** C++ receiver-type
  inference, Java/Kotlin field-receiver inference, the batched and conformance
  resolution passes, and the per-language import refinements all exist in
  `crates/codegraph-resolve`. They are removed from
  [`KNOWN_DIFFS.md`](KNOWN_DIFFS.md).

### 2026-10-10 — `f4ddf508..b635dd46` AUDITED; the codegraph-rs `v0.55.0` program PLANNED

- **Range:** colby `v1.6.1` (`f4ddf508`) to colby `main` of 2026-10-07
  (`b635dd46`): 268 commits, none of them merges; the first 180 are the
  `v1.6.2` release (`6560052a`). Classified on 2026-10-09 against codegraph-rs
  `v0.54.0` (`14c4f93`, extraction version 21, schema 8), with every probe run
  on the released `0.54.0` binary. The row-by-row ledger is
  [`V1_6_2_AUDIT_2026-10-10.md`](V1_6_2_AUDIT_2026-10-10.md).
- **Findings:** most of the range is upstream's per-language precision sweep of
  its name matcher. The audit also found nine Rust-only defects (§1 of the
  audit file), among them a cold-start MCP session that never attaches to the
  daemon it spawns, and the watcher event loss promised on
  sunerpy/codegraph-rust#269. Fifteen pre-existing extraction gaps (G1–G15) had
  gone unnoticed because the goldens had no C#, Java, Swift, Objective-C, PHP,
  Vue or Svelte corpus.
- **Owner decisions:** everything except the `ALREADY-HAVE` and `N/A` rows
  lands in one pull request, squashed and released by release-please as
  `v0.55.0`. COBOL is `OWNER-EXCLUDED` for this release. VB.NET goes through a
  revertible trial of `tree-sitter-vb-dotnet =0.1.0`, and becomes
  `OWNER-EXCLUDED` if any acceptance criterion fails. Refusing a schema newer
  than the binary, found while planning, is split into its own follow-up pull
  request. The full list is in the audit file.
- **Not changed:** the tracked release stays `v1.6.1`; the discovery boundary
  moves to `b635dd46`.

### 2026-10-03 — `v0.53.3` RELEASED: #314 shipped

Release-please PR [#315](https://github.com/sunerpy/codegraph-rust/pull/315)
merged as `81bd7c711bb6fd680113f2a946e927d488c566d6`, and tag `v0.53.3` was cut
at that exact commit.

- The merge has the tree of the PR's head `b2f83bd`, `7e2db71…`.
- The owner re-ran the bot's CI run and approved the PR as code owner.
- The implementation PR #314 merged as `72eefae`, with the tree of its reviewed
  head `603286d`. The kirocodex review passed in round 1, with no blocking
  items.

Release workflow run
[`37143381806`](https://github.com/sunerpy/codegraph-rust/actions/runs/37143381806)
passed all twelve jobs on its first attempt.

- It ran over main CI run
  [`37143381765`](https://github.com/sunerpy/codegraph-rust/actions/runs/37143381765),
  whose required `CI Success` passed.
- That run's informational Coverage job failed once, in
  `git_pending::tests::a_system_attributes_file_is_a_conversion_risk`; see the
  entry on stand-in executables below.
- The release was published at 2026-10-03T18:25:40Z UTC.
- The official `codegraph-0.53.3-x86_64-unknown-linux-musl.tar.gz` digest is
  `769ca112ff554a82b9eabadabc11fa2f0322a40430e875244244a749e3330427`.

Black-box acceptance of the downloaded release, against the official `v0.53.2`:

- **Artifacts.** `SHA256SUMS` and `gh attestation verify` passed for all six
  archives. The binary reports `codegraph 0.53.3`, and its `.comment` section
  names rustc 1.98.0.
- **The kind column.** On the mini fixture, `v0.53.2` prints `functionadd`;
  `v0.53.3` prints the kind padded to twelve columns in all four commands,
  for example `function    runDemo` from `callers`.
- **JSON and graph.** The `--json` output of all four commands and
  `codegraph export` are byte-identical to `v0.53.2`'s.
- **Index.** An index built by `v0.53.2` reports `current` to `v0.53.3`; the
  extraction version is unchanged.

### 2026-10-03 — The kind column of the human output is padded

Not an upstream port: a parity fix. Upstream's CLI prints
`node.kind.padEnd(12)` before the name (`src/bin/codegraph.ts` at `v1.6.1`).
The Rust rows use the same `{:<12}{}` layout, but `NodeKind`'s `Display` wrote
its name with `write_str`, which ignores the formatter's width, so `search`,
`callers`, `callees` and `impact` printed the kind and the name run together.

#314 makes `NodeKind`, `EdgeKind`, `Language` and `ReferenceSubkind` format
through `Formatter::pad`. Output written without a width is unchanged:
`to_string()`, `--json` and the index.

The same PR fixes the cross-process lock probes in the store tests. A probe
always tried the lock with an 80 ms deadline, whatever bound its caller passed.
The deadline was set before the child opened and validated the lock file, so on
a slow Windows runner a probe of a free lock reported `TIMED_OUT`, as it did on
main's CI at `c03fcbd`. Probes now take the caller's bound.

### 2026-10-03 — Stand-in executables are run once before tests rely on them

Not an upstream port. Three tests write a shell script and run it at once:
git_pending's fake git, git_pending_fast_path's hanging git, and cli_ui's
stand-in browser. When another thread of the same test binary forks while the
script is still open for writing, the child keeps the inherited descriptor until
it execs, and running the script meanwhile fails with `ETXTBSY`.

- **The failure.** Main's Coverage job on `81bd7c7` failed this way: `git` read
  the failed start as a failed git, and `conversion_risk` returned `None`.
- **The reproduction.** On Linux, 8 threads forking `/bin/true` made 313 of
  3,000 fresh scripts fail to start. Starting each script once, retrying while
  the error is `ExecutableFileBusy`, left 0 failures in the 7,500 starts that
  followed.
- **The fix.** #317 (merged as `aef4efb`) adds that warm-up to the three
  helpers. The hanging git now uses `exec sleep 30`, and its test checks that
  the 300 ms timeout actually elapsed; before, a failed start could make the
  test pass without the timeout ever running.

### 2026-10-03 — `v0.53.2` RELEASED: #310 shipped

Release-please PR [#311](https://github.com/sunerpy/codegraph-rust/pull/311)
merged as `0b97144c3bc3c45b07aa07206dc73443030f4d36` and cut tag `v0.53.2` at
that exact commit, with the tree of its head `f4e3103`. The bot's CI run was
re-run by the owner. The implementation PR #310 merged as `a52a64c`, with the
tree of its reviewed head `9bbf9be`; the kirocodex review passed in round 2
(1 → 0).

Release workflow run
[`37118263946`](https://github.com/sunerpy/codegraph-rust/actions/runs/37118263946)
passed all twelve jobs on its first attempt, over main CI run
[`37118263952`](https://github.com/sunerpy/codegraph-rust/actions/runs/37118263952).
Its two musl build jobs compiled mimalloc's C through zig. The release was
published at 2026-10-03T11:14:07Z UTC. The
official `codegraph-0.53.2-x86_64-unknown-linux-musl.tar.gz` digest is
`b4d55e4c998568877c0afc1032e05304e16cc1b55dd5626665d2154ee414c6d4`.

Black-box acceptance of the downloaded release, against the official
`v0.53.1`:

- `SHA256SUMS` and `gh attestation verify` passed for all six archives. The
  binary reports `codegraph 0.53.2`, and its `.comment` section names rustc
  1.98.0.
- **Allocator:** both Linux binaries are statically linked and contain
  mimalloc. The macOS and Windows binaries contain no `mimalloc` string.
- **Speed:** on the archive of `d26df90`, three runs at 32 threads took
  8.11–9.19 s against `v0.53.1`'s 110.1 s, 12.0–13.6× faster. Each was also
  faster than the same binary's 13.25 s at 4 threads. All eight timed runs
  exited 0 and produced the same graph.
- **Graph output:** nodes, edges, unresolved references and file rows are
  identical to `v0.53.1`'s.

### 2026-10-03 — The musl release builds allocate through mimalloc

Not an upstream port. The official Linux archives are static musl builds, and
indexing with them got slower as threads were added. musl's allocator
serializes threads, while extraction and resolution allocate in parallel
through rayon. On the owner's go-ahead the same day, #310 makes mimalloc the
global allocator on `target_env = "musl"` only:

- the `mimalloc` crate 0.1.52 with feature `v2`, which bundles mimalloc 2.3.2
  (MIT);
- a target-gated dependency, so glibc, macOS and Windows builds keep their
  system allocator and their dependency graph;
- one `#[global_allocator]` static in the shipped binary, which is also the
  daemon.

**Why v2.** With its defaults, v3 peaked at 740–750 MB at 32 threads. The crate
exposes no feature for the settings that lower it, and a shipped binary cannot
rely on environment variables. v2 peaked at about 500 MB with no tuning.

**Measurement.** The corpus is an archive of `d26df90` (689 files, viewer
bundle excluded). The command is `codegraph init` with `RAYON_NUM_THREADS` set,
on a 32-core Linux host, with the Release workflow's toolchain (zig 0.15.1,
cargo-zigbuild 0.23.0, rustc 1.98.0). Each figure is wall time and peak RSS
from `/usr/bin/time`. Each cell is one run, except #310 at 32 threads, which
ran three times.
Every timed run had to exit 0 and produce the same complete graph (141,628
canonical rows, hashed after each run).

| threads | `v0.53.1` (musl) | #310 (musl) | local glibc build |
| --- | --- | --- | --- |
| 32 | 122.2 s / 249 MB | 7.98–8.42 s / 497–506 MB | 5.20 s / 354 MB |
| 4 | 68.1 s / 195 MB | 12.8 s / 252 MB | 12.1 s / 227 MB |
| 1 | 50.6 s / 188 MB | 36.0 s / 218 MB | 38.3 s / 200 MB |

Graph output is unchanged. Nodes, edges, unresolved references and file rows
match `v0.53.1`'s over every non-timestamp column, so there is no
extraction-version bump and no golden change. Both musl targets were built
locally with that toolchain before merge; the `aarch64` binary was built but
not run.

**Review.** The plan passed the kirocodex plan gate in round 2 (1 → 0); round
1 asked for the Chinese README mirror. The diff review passed in round 2
(1 → 0). Round 1 found that the timing harness could report a failed run as a
time. The numbers above come from the fixed harness, which was shown to stop on
a failed run, a missing index, and a different graph.

### 2026-10-03 — `v0.53.1` RELEASED: #307 shipped

Release-please PR [#308](https://github.com/sunerpy/codegraph-rust/pull/308)
merged as `4a6c21b1505af676248f731cf3738bdb0e700cc2` and cut tag `v0.53.1` at
that exact commit, with the tree of its head `8c67fa4`. The bot's CI run was
re-run by the owner. The implementation PR #307 merged as `f9f96c3`, with the
tree of its reviewed head `ec1bf0f`; the kirocodex review passed in round 2
(1 → 0).

Release workflow run
[`37104659922`](https://github.com/sunerpy/codegraph-rust/actions/runs/37104659922)
passed all twelve jobs on its first attempt, over main CI run
[`37104659935`](https://github.com/sunerpy/codegraph-rust/actions/runs/37104659935).
The release was published at 2026-10-03T07:08:57Z UTC. The official
`codegraph-0.53.1-x86_64-unknown-linux-musl.tar.gz` digest is
`f18521f187234d398627cfa69c4d8750c45d7e9600ecc7fd44377cd8caaaeabc`.

Black-box acceptance of the downloaded release, against the official
`v0.53.0`:

- `SHA256SUMS` and `gh attestation verify` passed for all six archives. The
  binary reports `codegraph 0.53.1`, and its `.comment` section names rustc
  1.98.0.
- **R2/R3:** `root().join(name)` beside the project's only `join` method binds
  `root` and `LineIndex::join` under `v0.53.0`, and only `root` now.
- **R1:** a bare `helper()` whose only namesake is `Store::helper` binds that
  method under `v0.53.0`, and nothing now.
- **R4:** an import-free `Err(1)` beside `enum Outcome { Ok, Err }` binds
  `Outcome::Err` under `v0.53.0` and nothing now. With
  `use crate::outcome::Outcome::Err;` in scope, `Err(2)` binds it in both.
- **Upgrade:** an index written by `v0.53.0` (extraction 20) reads `outdated`
  and becomes `current` after one `sync`.

### 2026-10-03 — Rust method calls that lost their receiver: four KEEP-RUST gates

On 2026-10-03 the owner asked for the cause of `join`, `iter` and `as_str`
topping this repository's most-called lists to be fixed where it is
statically decidable. The design passed the kirocodex plan gate in round 4
(6 → 1 → 1 → 0).

**Cause.** `extract_call` keeps a Rust receiver only in these cases:

- an identifier;
- `self`;
- one `self.<field>` hop;
- a `path::call()` receiver.

Every other receiver leaves the bare method name: a plain call `root()`, a
deeper field chain, `vec![…]`, `?`, `.await`, indexing, or a chain broken
across lines. Upstream's `tree-sitter.ts` does the same. Resolution then treated
`root().join(name)` as a bare call, and the project's only `join` method won at
exact-match 0.9. That method is `LineIndex::join`, so 964 calls from 169 files
landed on it.

Upstream has no Rust counterpart to its JS/TS gates (#1987, #1714/#1857,
#1683). These rules are stricter than upstream `v1.6.1` (`f4ddf50`):

| rule | a Rust `calls` ref | binds |
| --- | --- | --- |
| R1 | with neither receiver nor path (`helper()`) | never a method |
| R2 | whose receiver was dropped (`root().join(x)`) | only a method, never through `use`, never by a fuzzy guess |
| R3 | whose receiver was dropped, named in `RUST_STD_METHODS` (307 std names) | nothing |
| R4 | bare `Ok` / `Err` / `Some` / `None` | a project enum variant only when a `use` naming it, or a glob, is in its own block and module |

**Shape.** It is read from the source. The ref's column is the call
expression's start, so a bare call starts with its name. A dropped receiver
starts with something else, and its `.name(` follows within 4 KiB. An unknown
shape (no source, or a column off its line) keeps the old behaviour.

**Measured** on an archive of `6cc9507`: old binary `0.53.0`, new binary this
change, bundle excluded both times.

- 3,284 edges removed, each attributed to one rule: R3 2,743, R1 296, R4 193,
  R2 52.
- A hand review of 20 removed edges per rule found every one false.
- 48 edges added where a filtered candidate gave way to the right one. In 24 of
  them a bare `node(…)` now reaches the free fn instead of a same-named method.
  In 13, `.extract(…)` reaches `FrameworkResolver::extract` because R2 brought
  the candidates under the ambiguity ceiling.
- 451 Method-shaped edges with project-specific names survive. About a third
  of a 20-edge sample are third-party crate methods (`is_match`, `body`) or a std
  type outside the list (`SocketAddr::port`): the known limit of a std list.
- No golden of any corpus moved, and `sync` after moving `LineIndex::join`
  equals `index --force`.

### 2026-10-03 — `v0.53.0` RELEASED: the browser viewer and #303 shipped

Release-please PR [#299](https://github.com/sunerpy/codegraph-rust/pull/299)
merged as `2ca1fabb32cece7af4e6d337b9bf6cc0ba946ab5` and cut tag `v0.53.0` at
that exact commit, with the tree of its head `a9f3054`. That head brought `main`
in through `gh pr update-branch`, so the release PR's CI tested the shipped
tree. The implementation PRs merged from their reviewed heads with identical
trees: #298 as `143752a`, #300 as `fee9ae7`, #303 as `a35e065`.

Release workflow run
[`37094204307`](https://github.com/sunerpy/codegraph-rust/actions/runs/37094204307)
passed all twelve jobs on its first attempt, over main CI run
[`37094204330`](https://github.com/sunerpy/codegraph-rust/actions/runs/37094204330).
The release was published at 2026-10-03T03:56:56Z UTC. The official
`codegraph-0.53.0-x86_64-unknown-linux-musl.tar.gz` digest is
`b46c8d3cc37161a333daa53f4258727aae13de78fd37e315214451b5ac52d50f`.

Black-box acceptance of the downloaded release, against the official
`v0.52.2`:

- `SHA256SUMS` and `gh attestation verify` passed for all six archives. The
  binary reports `codegraph 0.53.0`, and its `.comment` section names rustc
  1.98.0.
- **Viewer gate:** without `CODEGRAPH_UI=1`, `codegraph ui` exits 1 with
  upstream's "not in this release yet" refusal.
- **Viewer:** with it, `ui --read-only --port 0` serves `/` under a CSP that
  allows fonts from `'self'` only, `/api/stats` names the project, and
  `/api/trails` answers `readOnly: true`. All 16 files of the bundle committed
  at `v0.53.0` are served byte-for-byte, so the build accepted in #300 is the
  one that shipped. Its CSS carries the Daylight tokens and its JS the
  `codegraph-ui.theme` choice.
- **#303:** a Rust project's `read` calls its own `ok` beside a JavaScript
  `var ok`. Excluding the JavaScript file and syncing leaves `read → ok` at
  confidence 0.4 under `v0.52.2`; `v0.53.0` gives 0.9, as `index --force` does.
- **Upgrade:** an index written by `v0.52.2` (extraction 19) reads `outdated`
  and becomes `current` after one `sync`.

### 2026-10-03 — `ui/README.md` rewritten for this repository

The imported frontend README described upstream's npm monorepo: its build, the
`@colbymchenry/codegraph-ui` package and its publishing, and engine files under
`src/`. It now describes this repository: `make ui` and `make ui-check`, the
committed bundle the crate embeds, the Rust files behind the server and the
engine, and what the Rust server does not send yet. Its frontend-design sections
are upstream's, with their paths, numbers and claims checked against this tree.
A later sync of upstream `ui/` keeps this README rather than taking upstream's.

### 2026-10-03 — browser viewer RESTYLED: direction D, a local design layer

The ported viewer's frontend now carries the design the owner selected
([`../design/viewer-d.md`](../design/viewer-d.md), direction D) on top of the
`v1.6.1` import: tokens, type, shell, view layouts, states, responsive layouts
and a second, light token set (§3.6). This is codegraph-rs's own design, not an
upstream change: the wire contract, the routes and the server are untouched, and
the frontend's models keep upstream's behaviour — only the layout constants the
components measure against moved, each pinned by name in the suites.

A later sync of upstream `ui/` therefore re-applies this layer rather than
taking upstream's paper/ink look. The visual differences from the boards, and
from upstream where they matter, are listed in [`../ui.md`](../ui.md) under
"Direction D as built".

### 2026-10-02 — browser viewer PORTED: UI family phase 1 (`codegraph ui`, `CODEGRAPH_UI=1`)

The viewer upstream ships in `v1.6.1` — `src/ui-server/**` (the loopback JSON
API) and `ui/` (the Svelte 5 frontend) — is ported for the first time. Plan:
`ui-viewer-phase1`, gate PASS in round 4.

**Re-audit of the baseline (2026-10-02):** the latest stable upstream tag is
still `v1.6.1` (`f4ddf508516332419ea3c95702810765936cf679`); upstream `main` is
172 commits past it and unreleased, so the viewer is ported at `v1.6.1`. The
families that feed it stay scheduled:

| phase | families | what the viewer gains |
| --- | --- | --- |
| 2 | F10 explore Flow section, F11 branch guards | `when` conditions on Symbol and Flow links; explore leads with the same flow search |
| 3 | F1 `navigates` edges and fan-out refs, F2–F6 routers (Expo, Next.js, React Router, TanStack, Vue/Nuxt) | the `/api/screens` walk past its early return, and `/api/steps` |
| 4 | F7 synthesis layer, F8 cross-tier channels, F9 server route naming, F12 React Native bridge | synthesized dispatch hops, cross-tier steps |

| upstream surface | Rust target | disposition |
| --- | --- | --- |
| `ui/` frontend (`v1.6.1:ui`, tree `7e3b440035f6745c546e5b10d92eba31144406c2`) | imported verbatim into `ui/` (MIT, `ui/LICENSE`), then one change: `createHttpAdapter` omits `steps` | PORT |
| `src/ui-server/{index,security,static,assets,open-browser}.ts` | `crates/codegraph-ui` (`server`, `security`, `assets`, `browser`): loopback bind with port fallback, Host/Origin/method/write-marker checks, raw-path refusals, containment chokepoint, CSP, embedded bundle | PORT |
| `src/ui-server/api/*` — stats, search, node (+ hierarchy), nodes, source (+ highlight), file, filecode, routes, entrypoints, map, deadcode, flow, trails (+ trail-store), events | `crates/codegraph-ui/src/api/*`, wire shapes, limits, error codes and refusals as upstream | PORT |
| `src/graph/{dead-code,named-symbol-flow,symbol-lookup,type-hierarchy}.ts`, `continuationsFrom`, `src/extraction/syntax-tokens.ts` | `codegraph-graph::{dead_code, named_symbol_flow, symbol_lookup, hierarchy, flow_boundary}`, `codegraph-extract::syntax_tokens`; store SELECTs in `codegraph-store::viewer` | PORT |
| `findDynamicBoundaries` / `shortlistBoundaryCandidates` | `codegraph-ui::api::boundary` over explore's own `codegraph_mcp::dynamic_boundaries` scanner | PORT |
| the events source watcher's notify-only `syncFn` | `codegraph_watch::WatchOptions::observe_only`, additive | PORT |
| `codegraph ui` / `web`, `viewer-gate.ts` | `codegraph-cli` `ui` command, gate before `Cli::parse()` | PORT |
| `/api/screens` walk, `/api/steps`, `when` conditions | Screens answers upstream's own no-`navigates` early return; Steps is a JSON 404; conditions are absent — phases 2 and 3 (F1–F6, F11) | DEFER |
| `countImplementers`, `buildTypeHierarchy`'s `overrides: false` | used only by `codegraph_explore` | N/A here |
| `CODEGRAPH_VIEWER_PATH` | the bundle is embedded in the binary | N/A |

KEEP-RUST, as this index holds the facts: an unresolved import is listed by the
binding it names, not the module specifier; routes come from this port's
resolvers (React, Vue, NestJS — not Express or Go); there are no synthesized
dispatch edges, so no dashed `via …` flow hop and no Go implicit
implementations in a hierarchy; the flow's directed walk sees every
`(callee, kind)` pair `get_callees` reports rather than one row per neighbour.

Tests port upstream's suites case by case: `crates/codegraph-ui/tests/*.rs`
(`ui-server-api`, `ui-server`, routes, `ui-trails`, `ui-events-api`,
`ui-map-api`, `ui-flow-api`, `ui-filecode-api`, the server half of
`ui-entrypoints-api`, the engine halves of `type-hierarchy`, `dead-code` and
`ui-highlight`), `crates/codegraph-cli/tests/cli_ui.rs` (`cli-ui-command` and the
gate), and `ui/tests/` (the 17 frontend suites, the three mixed suites' model
cases among them). Golden extraction output is unchanged: no extraction,
resolution or schema change.

### 2026-10-02 — `v0.52.2` RELEASED: #295 shipped

Release-please PR [#296](https://github.com/sunerpy/codegraph-rust/pull/296)
merged as `36841bcd398ca0f9bd882a61075ef3a5708b957c` and cut tag `v0.52.2` at
that exact commit. Its implementation PR #295 merged as `ff52e5c`, from the
reviewed head `0d3a991` with an identical tree.

Release workflow run
[`36942112539`](https://github.com/sunerpy/codegraph-rust/actions/runs/36942112539)
passed all twelve jobs on its first attempt, over main CI run
[`36942112580`](https://github.com/sunerpy/codegraph-rust/actions/runs/36942112580).
The release was published at 2026-10-01T23:54:19Z UTC. The official
`codegraph-0.52.2-x86_64-unknown-linux-musl.tar.gz` digest is
`fc066b91ad587abd65cb602ccfde4b1a97b4d0dc5d97eff2813581638d25d62e`.

Black-box acceptance of the downloaded release, against the official
`v0.52.1`, follows the table the plan for #295 fixed in advance:

- `SHA256SUMS` and `gh attestation verify` passed for all six archives. The
  binary reports `codegraph 0.52.2`, and its `.comment` section names rustc
  1.98.0.
- **Zustand provenance:** `run` calls `fake.getState().reset()` on an
  `otherFactory` store and `useStore.getState().reset()` on a `create` store.
  Its call targets go from `fake::reset,useStore::reset` to `useStore::reset`.
- **Unknown receiver:** `pool.submit(self.store.fetch)` with an unannotated
  `store` gives one reference edge into the only `Store::fetch` before and none
  now.
- **`#if 1 || FLAG`:** the `HOOK` call edge, which a definitely visible macro
  now suppresses, is gone.
- **Feature-flag default:** `#ifndef FEATURE` / `#define FEATURE` among other
  code is no guard, so `use2` now calls the real `HOOK2`, where `v0.52.1` had
  no edge.
- **Literal paren construction:** `L value(1)` beside
  `L(std::initializer_list<int>)` now calls `L::L`, the `L(int)` definition;
  `v0.52.1` declined.
- **Upgrade:** an index written by `v0.52.1` reads as `outdated`, because the
  extraction version moved from 18 to 19. `sync` rebuilds it, and it then reads
  `current`.

### 2026-10-02 — five more KEEP-RUST divergences: the declined retroactive-review findings FIXED (#295)

The 2026-10-01 retroactive-review entry below kept five review findings at
upstream behavior. On 2026-10-02 the owner asked for all five to be fixed
beyond upstream `v1.6.1` (`f4ddf50`). Their design passed the kirocodex plan
review in round 3, with blocking items 6 → 1 → 0. Each item below is a
KEEP-RUST divergence: stricter than upstream, or more exact. The extraction
version moves to 19, so an index built at 18 is rebuilt.

| Finding | Upstream `f4ddf50` | Port |
| ------- | ------------------ | ---- |
| #277: store actions | `matchStoreAccessorChain` checks Zustand provenance for selectors only, so `otherFactory(() => ({ reset() {} })).getState().reset()` binds | Every store-action form needs a Zustand factory on the initializer's call path to the action function. That path is read by the parser, following the same search that finds the actions. The factories are `create`, `createStore` and `createWithEqualityFn` from `zustand`, `zustand/vanilla` or `zustand/traditional`, the default import, or a namespace member. A selector also needs a hook factory. A wrapped hook such as `createSelectors(create(...))` now binds its selectors. |
| #278: method values | "Unknown receivers retain the old unique-or-drop discipline" | An unknowable Python or Go receiver leaves the value unresolved, even when one project method bears the name |
| #282: `#if` | `condition` reads a literal, one `defined` test or a bare name | The whole expression is evaluated three-valued, with C precedence. `&&`/`||` decide whenever one side does, and a definitely undefined name reads 0. Unseen names, `__has_include(...)`, character literals, overflow and malformed text stay unknown. Backslash continuations are spliced first. |
| #282: guards | `guardsItself` reads any `#ifndef X` followed by `#define X` (empty) or `#define X(` as a guard and forces the branch active | Only a whole-file include guard counts: the test is the first code line, the next directive is an empty `#define X`, and the matching `#endif`, with no `#else`/`#elif` at its depth, is the last code line. A feature-flag default and a fallback `#ifndef MIN` / `#define MIN(a, b)` stay undecided and keep the call. |
| #282: constructors | any constructor mentioning `initializer_list` declines the set | `T x(<literal>, ...)`, with no `{` in the arguments, drops the constructors whose first parameter is the list; a literal never converts to one. The rest compete by arity. Every other form still declines. |

Each fix was red first; the logs are in `/tmp/evidence-p10/red-*.log`.

### 2026-10-01 — `v0.52.1` RELEASED: #291 and #292 shipped

Release-please PR [#293](https://github.com/sunerpy/codegraph-rust/pull/293)
merged as `9ca7f9716de38828562295cdc79a3b5a99b52738` and cut tag `v0.52.1` at
that exact commit.

Release workflow run
[`36879201833`](https://github.com/sunerpy/codegraph-rust/actions/runs/36879201833)
passed all twelve jobs on its second attempt.

- **First attempt:** the exact-SHA CI gate failed. On main CI run
  [`36879201821`](https://github.com/sunerpy/codegraph-rust/actions/runs/36879201821),
  Windows Clippy could not start sccache, because the Actions cache backend
  answered 503 (`Egress is over the account`). The release stayed a draft.
- **Second attempt:** re-running that job passed, and the re-run gate then
  admitted the release. The six platform builds are from the first attempt.

The release was published at 2026-10-01T15:12:32Z. The official
`codegraph-0.52.1-x86_64-unknown-linux-musl.tar.gz` digest is
`73bd59d46588467507152e2783cb06fd001187bc73f5a095b85708991326863d`.

Black-box acceptance of the downloaded release, against the official
`v0.52.0`:

- `SHA256SUMS` and `gh attestation verify` passed for all six archives. The
  binary reports `codegraph 0.52.1`, and its `.comment` section names rustc
  1.98.0, where `v0.52.0` names 1.96.0.
- **Vue:** two same-name functions on one line of a script block index as two
  rows; `v0.52.0` kept one.
- **Store initializer:** `useStore = create(persist(..., { storage:
  createJSONStorage(...) }))` calls `create`, `createJSONStorage` and
  `persist`; `v0.52.0` recorded no call.
- **Default binding:** in a React `.js` module, `consume` calls `upload`
  through `export default Api`; `v0.52.0` made it call the component
  `Screen`.
- **Trim note:** a windowed explore says gap markers name elided symbols "only
  where room allowed".
- **Upgrade:** an index written by `v0.52.0` reads as `outdated`, because the
  extraction version moved from 17 to 18. `sync` re-extracts it, and it then
  reads `current`.

### 2026-10-01 — Retroactive review of the `v1.6.1` port PRs: four port defects FIXED (#291)

The owner asked for a kirocodex review of the large PRs that merged before
large changes needed one. The goal gate reviewed each merged commit against its
parent at `high` effort, with the PR description as the claims under review.
Then every blocking item was checked against `main` (`c00aa2b`) and upstream
`v1.6.1` (`f4ddf50`).

| PR   | Verdict | Blocking items | Outcome                                                                     |
| ---- | ------- | -------------- | --------------------------------------------------------------------------- |
| #271 | PASS    | 0              | —                                                                           |
| #275 | PASS    | 0              | —                                                                           |
| #277 | FAIL    | 2              | one fixed, one kept at upstream behavior                                    |
| #278 | FAIL    | 4              | two fixed, one kept at upstream behavior, one about evidence only           |
| #279 | PASS    | 0              | its one defect, the full-sync scope, was already fixed by #286              |
| #281 | FAIL    | 1              | fixed                                                                       |
| #282 | FAIL    | 3              | all three kept at upstream behavior                                         |

**Fixed in #291, extraction version 18:**

- **#1349 gap.** The Vue extractor mints its own script-block functions and
  still called `generate_node_id` directly. Two same-name declarations on one
  line therefore shared an id, and the store kept one row. Upstream reaches its
  allocator by delegating Vue scripts to its tree-sitter extractor. The port now
  uses `NodeIdAllocator` there, with the same block-relative line and UTF-16
  column.
- **KEEP-RUST: a store initializer's own calls stay with the store.** After
  #277, an exported store's inline actions were function nodes, and the rest of
  the initializer went unwalked. `create`, `persist` and their options' calls
  were lost; the port had recorded them before #277. Upstream skips the
  initializer the same way (`membersExtractedSeparately`). The walk now skips
  only the extracted action values, and it treats the factory closure as the
  store's body, so a curried `create<S>()(...)` mints no function named after
  the store.
- **KEEP-RUST: an explicit `export default NAME` binding beats an exported
  component.** The React resolver mints component nodes inside `.js` and `.ts`
  modules. Upstream's lookup (`defaultComponent ?? defaultExportBindingNode ??
  defaultFnClass`) bound a default import to the module's first exported
  component. In a module exporting `function Screen() { return <div /> }`
  beside `const Api = { upload }; export default Api`, `Api.upload()` became a
  call to `Screen`, and the `upload` edge was lost.
- **KEEP-RUST: the trim note never claims that gap markers name every elided
  symbol.** A gap marker names what it hides only from the budget its file has
  spare. The tail marker after a dropped or windowed cluster names nothing, and
  a dropped file appears only in the pointer list. Both tiers' notes, like
  upstream's (`tools.ts:1302`, `:7272`), still said the markers named what was
  elided. They now say the markers name what room allowed.

**Kept at upstream behavior.** Each of these review findings describes
upstream's own design, and in each case the upstream source says why:

- **#277:** `.getState().member()` binds for a store built by any factory, not
  only Zustand's `create`. Upstream's `matchStoreAccessorChain` checks Zustand
  provenance only for selectors. The member must still sit in that holder's own
  object literal. A provenance gate would also drop `zustand/vanilla`, wrapped
  and locally re-exported stores.
- **#278:** an unknown receiver falls back to a project-unique method name
  ("Unknown receivers retain the old unique-or-drop discipline"). This
  predates #278.
- **#282:** `#if` reads a literal, one `defined()` or a bare name, so a compound
  condition is unknown and keeps the call. `#ifndef X` followed by an empty
  `#define X` reads as the guard idiom (`guardsItself`). Any `initializer_list`
  constructor declines its overload set, because the reference carries arity,
  not the brace or paren form.

The fourth #278 item asked for an exact-head evidence artifact. #278 merged
after CI run `36798356332` passed on a tree-identical head.

### 2026-10-01 — `v0.52.0` RELEASED: #286, #288 and #289 shipped

Release-please PR [#287](https://github.com/sunerpy/codegraph-rust/pull/287)
merged as `4986722e08feca1b39c0aa885eb608d608244e4d` and cut tag `v0.52.0` at
that exact commit.

Release workflow run
[`36854318561`](https://github.com/sunerpy/codegraph-rust/actions/runs/36854318561)
passed all twelve jobs:

- release-please, the source gate, and the tag check;
- the exact-SHA CI gate, over main CI run
  [`36854318393`](https://github.com/sunerpy/codegraph-rust/actions/runs/36854318393);
- six platform builds;
- asset attachment and publish.

The release was published at 2026-10-01T11:28:53Z. The official
`codegraph-0.52.0-x86_64-unknown-linux-musl.tar.gz` digest is
`91668069f916e15330bd819a63d4d898ad7129657dbf18a78072f6b730732d09`.

Black-box acceptance of the downloaded release:

- `SHA256SUMS` and `gh attestation verify` passed for all six archives, and the
  binary reports `codegraph 0.52.0`.
- **#935:** on the probe layout
  `{src/real/a.ts, src/afile.ts -> real/a.ts, src/linkdir -> real, src/extlink -> ../../outside/lib}`,
  `init` indexes `src/afile.ts`, `src/extlink/out.ts` and `src/real/a.ts`, where
  `v0.51.0` indexed only `src/real/a.ts`.
- **#286:** after `init` and `sync`, `.cache/a.ts` is still indexed.
- **#1878:** in a git repository, an edit committed after `init` is reported
  by `status` as modified, and the git record is present.
- **Upgrade:** an index written by the official `v0.51.0` binary reads as
  `current` under `v0.52.0`, with nothing pending, and `sync` reindexes nothing.
  The extraction version is unchanged.

### 2026-10-01 — #1878 git-stamped pending status LANDED (#289)

Owner decision, 2026-10-01: port #1878's fast path. The design passed the
kirocodex plan-convergence review in round 4.

#289 keeps the full inventory as the reference answer. A full build or full sync
records, under `project_metadata` key `git_pending_state`:

- the commit it started at;
- every path that may differ from that commit: paths git reported dirty, rows
  whose stat moved during the build, and paths a fresh scan and the database
  disagree on.

Incremental syncs add the paths they handle. `status` then classifies only git's
candidates plus the recorded paths, by the full inventory's own rules.

KEEP-RUST:

- **One record, not two keys.** Upstream keeps a commit key and a dirty-path key.
- **Race guards:** the stat-moved and fresh-scan comparisons.
- **Declines to the full inventory**, beyond upstream's missing- or
  unknown-stamp checks:
  - a changed scope;
  - an index built through symlinks;
  - submodules;
  - an untracked nested repository;
  - `assume-unchanged` or `skip-worktree` entries;
  - an ignored path the scan keeps (the scan honors only the root
    `.gitignore`);
  - content or name conversions that let git call changed bytes clean:
    `core.autocrlf`, any gitattributes source, `core.ignorecase`,
    `core.precomposeunicode`. Windows CI caught this: a revert rewrote LF as
    CRLF while `git status` stayed clean;
  - a git timeout.

Measured on the code at `742bcb4`, release build, warm cache, five runs after
a warm-up, `codegraph status . --json`. The corpus was a generated repository of
40,000 TypeScript files on ext4, on a 32-CPU Linux host. Medians, with
min–max:

| Scenario            | Fast path         | Full inventory    |
| ------------------- | ----------------- | ----------------- |
| Clean               | 212 ms (208–215)  | 266 ms (264–266)  |
| 18 committed edits  | 211 ms (206–219)  | 263 ms (262–264)  |

Both columns reported the same pending changes in every run.

### 2026-10-01 — #935 row CORRECTED; #935 and #770 symlink following LANDED on main (#288)

The 2026-06-24 `v1.0.1 → v1.1.0` entry below records "In-root symlink indexing
(#935)" as ALREADY-HAVE. That was wrong. The official `v0.51.0` binary indexed
only `src/real/a.ts` from
`{src/real/a.ts, src/afile.ts -> real/a.ts, src/linkdir -> real, src/extlink -> ../../outside/lib}`,
because the scan skipped every symlink. That row stays as written; this entry
supersedes it.

The owner decided on 2026-10-01 to follow symlinks by default, as upstream does,
including targets outside the project. Its design passed the kirocodex
plan-convergence review in round 3. #288 ports both behaviors: the scan follows
symlinked files and directories (#935), and the watcher watches what the scan
reached (#770). A binary built from the PR indexes `src/afile.ts`,
`src/extlink/out.ts` and `src/real/a.ts` from the same tree. `src/linkdir` adds
nothing, because the real `src/real` wins.

KEEP-RUST divergences:

- **Precedence:** a directory is scanned once, under the logical path with the
  fewest symlink hops, ties going to the smallest path. Upstream's winner
  depends on `read_dir` order.
- **Targets that are not followed:** a link to the project root or an ancestor
  of it, a link into the canonical `.git` or a reserved index root, and a
  missing or unreadable target. Upstream re-walks a parent tree under an
  ancestor link, and skips `.git` and data directories by entry name only.
- **Retargets keep `sync` equal to `index --force`:** a full build records its
  links under `project_metadata` key `followed_links`. Full sync and `status`
  re-read every path behind a new, retargeted or retyped link, and behind every
  link when the record is missing.
- **The watcher takes its links from the scan.** It narrows them by its stricter
  policy, so it never watches a path the scan did not reach. Native-recursive
  backends add up to 256 supplemental watches; that cap matches upstream. An
  edit to a file link's target re-indexes the link.
- **Known limitation, as upstream:** a file link whose target lies outside every
  scanned directory is not watched; the next full sync picks it up.

#286 (`f23b0bd`) fixed a pre-existing `v0.51.0` defect found along the way. A
full sync judged scope with the watcher's stricter policy, so it deleted indexed
files under `.cache`, `vcpkg_installed`, the other watch-only defaults, and
top-level `.codegraph-*` directories.

Goldens: all 19 re-indexable corpora are byte-identical; they contain no
symlinks. The change ships in the next release.

### 2026-10-01 — CLOSEOUT: `v1.6.0 → v1.6.1` sync COMPLETE in codegraph-rs `v0.51.0` (tracked parity advanced to `v1.6.1`)

The `v1.6.1` range (`3ed73bc..f4ddf50`, 113 commits) was audited on 2026-09-30
in [`V1_6_1_AUDIT_2026-09-30.md`](V1_6_1_AUDIT_2026-09-30.md), which records
every row's disposition and landing PR. The owner decided two questions on
2026-10-01: #1349's node-id collision handling is ported (a colliding later
declaration gains a column suffix; the formula is otherwise unchanged), and
the UI family is deferred to the next round.

The work landed in seven squash-merged PRs:

- [#271](https://github.com/sunerpy/codegraph-rust/pull/271) `79cb21c` —
  engineering baseline: CI and release hardening, checksum-verified installers;
- [#275](https://github.com/sunerpy/codegraph-rust/pull/275) `f8e6039` — the
  2026-09-15 main-range product work, re-based on `v1.6.1`'s final shapes;
- [#277](https://github.com/sunerpy/codegraph-rust/pull/277) `4231ee5` —
  receiver evidence, Zustand and object-literal bindings, extraction recall;
- [#278](https://github.com/sunerpy/codegraph-rust/pull/278) `227f1d2` — node
  identity (#1349), traversal depth, method values, handler recall;
- [#279](https://github.com/sunerpy/codegraph-rust/pull/279) `bc301b9` — I/O
  safety, lifecycle recovery, MyBatis and Liquid recall;
- [#281](https://github.com/sunerpy/codegraph-rust/pull/281) `678927c` —
  explore: line anchors and exact targets, named-file budget, same-basename
  pins, honest completion notes, named gaps, empty-result diagnostics; and
- [#282](https://github.com/sunerpy/codegraph-rust/pull/282) `34bc8dc` — C/C++
  translation-unit macro visibility and constructor overloads.

Extraction moved from version 12 to 17. Extraction goldens changed only where a
port meant them to: #275 added the Scala and Dart corpora (17 → 19 re-indexable
corpora) and grew the TypeScript (14 → 16 files), C-family (19 → 23 files) and
Rust corpora; #277 regenerated the TypeScript references and the Python nodes,
edges and references; #278, #279, #281 and #282 left all 19 corpora
byte-identical. MCP structural fixtures changed three times: #275
(`codegraph_callers` gained its `file` parameter in `tools/list`), #278
(callers and callees now follow `instantiates` edges, upstream #774/#804, so
the `codegraph_callees`, `codegraph_node` and `codegraph_explore` fixtures show
`runDemo` constructing `Counter`), and #281 (the `initialize` instructions
bullet).

Two release-gate defects surfaced on the way and were fixed before the release:
[#283](https://github.com/sunerpy/codegraph-rust/pull/283) `3183b93` kept two
Windows-only test flakes (a same-nanosecond temp directory, a two-second full
sync wait) off main CI, and
[#284](https://github.com/sunerpy/codegraph-rust/pull/284) `e973f12` exempted
`.github/scaffold.json` from oxfmt, because release-please's JSON updater
rewrites it in a shape oxfmt rejects. The release PR's CI went green (run
[`36824289185`](https://github.com/sunerpy/codegraph-rust/actions/runs/36824289185))
once its branch was updated with #284, and its merge needed a code-owner approval:
the `mainPR` ruleset still requires code-owner review, which the CODEOWNERS
comment says it should not while the repository has one maintainer.

Release-please PR [#272](https://github.com/sunerpy/codegraph-rust/pull/272)
merged as `4ce8813441d4a4064f0d553f7e766c095ea400ed` and cut tag `v0.51.0` at
that exact commit. Release workflow run
[`36825202787`](https://github.com/sunerpy/codegraph-rust/actions/runs/36825202787)
passed all twelve jobs — release-please, the source gate, the exact-SHA CI gate
over main CI run
[`36825202832`](https://github.com/sunerpy/codegraph-rust/actions/runs/36825202832),
the tag check, six platform builds, asset attachment and publish — and
published the release at 2026-10-01T06:42:29Z. The official
`codegraph-0.51.0-x86_64-unknown-linux-musl.tar.gz` digest was
`f7efb5b106f885ca080d727697d8e2db53de1da374e803b54e41ad740775460d`.

Black-box acceptance of the downloaded release:

- `SHA256SUMS` verified all six archives, and `gh attestation verify` verified
  all six against `sunerpy/codegraph-rust`; the binary reports
  `codegraph 0.51.0`;
- a fresh `init` of the mini fixture indexed three files at extraction version
  17; `search add` and `callers add` found the function, and the line-anchored
  `explore "src/math.ts:1 add"` reported `1 file pinned from the query`; and
- an extraction-version-12 index written by the official `v0.50.3` binary was
  reported by `status` as outdated with `sync` as the recovery; `sync` migrated
  it in place to version 17 with no `init`. In the migrated index a
  function-like `#define` is a `constant` whose call stays unresolved, and
  `Widget item;` reaches the out-of-line definition through the default
  declared on its prototype. A copy of the same version-12 index at another
  path is refused as belonging to a different location, with `init` as the
  recovery.

Tracked release parity advances to `v1.6.1`; the next discovery starts at the
`v1.6.1` tag.

### 2026-09-15 — post-v1.6.0 main AUDITED through `3ed73bc`; tracked release stays `v1.6.0`

A fresh upstream clone confirmed that the newest formal release is still
`v1.6.0`, while main advanced from
`6a056ec5db35172f9dc348f87b54ea415aa5169e` to
`3ed73bc127323e63153bf6ec8354afa82ce36aaf`. The exact unreleased range is 119
commits across 373 changed files (+86,127/-1,745).

The dated report
[`POST_V1_6_MAIN_2026-09-15.md`](POST_V1_6_MAIN_2026-09-15.md) partitions every
commit family and records `PORT`, `ALREADY-HAVE`, `N/A`, and `DEFER` decisions.
It identifies real Rust correctness/safety and CLI/MCP/installer gaps, but none is
marked LANDED by this audit. The large browser viewer/Screens/Steps family is
explicitly deferred to an owner-selected Penpot design and a stable upstream
baseline; it is not mixed into core parity work.

Because upstream has no post-1.6 tag, tracked release parity remains `v1.6.0`.
Only the discovery boundary advances to `3ed73bc`.

### 2026-08-31 — Wave 3 LANDED in `v0.50.0`; release-smoke fixes LANDED in `v0.50.1`; `v1.6.0` sync COMPLETE

Rust PR [#258](https://github.com/sunerpy/codegraph-rust/pull/258), merged as
`4e0cbad8aa2225d133675235df290f6c262b8ba9` from implementation commit
`3f723014955badc1fc00e195b9766e07e57c3a22`, shipped the three frozen Wave 3
PORT families: upstream `bc89480`, `0d17dfd`, and `a5c2709`.

The shipped behavior is:

- Codex supports location-aware global and project-local install, detect,
  print-config, and uninstall flows. A local install writes
  `.codex/config.toml`, project-root `AGENTS.md`, and
  `.agents/skills/codegraph`, preserves unrelated TOML/marker-external user
  text, and explains Codex's project-trust requirement. Local uninstall does
  not touch the global layer;
- `init -y/--yes` is an intentionally behavior-neutral unattended-bootstrap
  compatibility flag. `install -i/--init` initializes the current directory
  only after installer success, remains effective when no agent target is
  selected, returns before initialization under `--print-config`, and invokes
  init with `target=none` so it cannot duplicate local agent configuration; and
- a bare stdio MCP launch walks upward first, then performs the bounded
  workspace-root scan only when the launch directory has a workspace manifest
  or `.git`. It adopts exactly one indexed child, starts that project's normal
  daemon/watcher/catch-up path, reports zero/multiple candidates without
  guessing, preserves explicit `projectPath` authority, and keeps global
  no-path HTTP behavior unchanged.

Wave 3 deliberately keeps extraction version 12, the node-id formula, every
graph row, and all extraction goldens unchanged. Local `make ci`, the pre-push
gate, PR CI run
[`33422822781`](https://github.com/sunerpy/codegraph-rust/actions/runs/33422822781),
post-merge main CI run
[`33423660004`](https://github.com/sunerpy/codegraph-rust/actions/runs/33423660004),
and its release-please workflow
[`33423660035`](https://github.com/sunerpy/codegraph-rust/actions/runs/33423660035)
all passed.

Release-please PR
[#259](https://github.com/sunerpy/codegraph-rust/pull/259) merged as
`1264493b42d7aaccd4498580685fddd074e7c356`, cut tag `v0.50.0` at that exact
commit, and release/tag CI run
[`33424831118`](https://github.com/sunerpy/codegraph-rust/actions/runs/33424831118)
plus release workflow
[`33424831111`](https://github.com/sunerpy/codegraph-rust/actions/runs/33424831111)
passed all six platform builds, the CI gate, checksum generation, and publish.
The official `codegraph-0.50.0-x86_64-unknown-linux-musl.tar.gz` digest was
`081a6d51440a505dbb26ccaf0041022921d57e46bce1478d7ddf639562e2c547`.

Black-box acceptance of that downloaded `v0.50.0` binary proved the Wave 3
features, but also found two defects that prevented final closeout:

- raw `codegraph export` JSON ordered otherwise-identical edges by SQLite
  insertion order, so incremental `sync` and `index --force` differed
  byte-for-byte even though their canonical graph content matched; and
- text `status` correctly detected an extraction-version 11 index as outdated,
  but incorrectly described it as uninitialized and recommended `init` even
  though ordinary `sync` performed the supported migration.

Patch PR [#260](https://github.com/sunerpy/codegraph-rust/pull/260), merged as
`6108538b8c32efabaf975d70bbde58712037d84a` from commit
`1bcf5856940178388bb217e62d4cb6dff8bb9ede`, adds a deterministic semantic edge
sort to export and changes outdated text guidance to `codegraph sync`. The
patch changes no extraction version, schema, node-id, golden, or Skill content.
Focused tests, workspace tests, `make ci`, the pre-push hook, PR CI run
[`33429410706`](https://github.com/sunerpy/codegraph-rust/actions/runs/33429410706),
and post-merge main CI run
[`33430264430`](https://github.com/sunerpy/codegraph-rust/actions/runs/33430264430)
all passed, including native Windows. Release workflow
[`33430264432`](https://github.com/sunerpy/codegraph-rust/actions/runs/33430264432)
then created the patch release PR without prematurely building assets.

Release-please PR
[#261](https://github.com/sunerpy/codegraph-rust/pull/261) merged as
`02c535999189b7d4517d8c6bbdf08d82575eb4c2`, cut tag `v0.50.1` at that exact
commit, and final CI run
[`33431047600`](https://github.com/sunerpy/codegraph-rust/actions/runs/33431047600)
plus release workflow
[`33431047589`](https://github.com/sunerpy/codegraph-rust/actions/runs/33431047589)
passed. The Release is neither draft nor prerelease and contains all six
platform archives plus `SHA256SUMS`. The official
`codegraph-0.50.1-x86_64-unknown-linux-musl.tar.gz` digest is
`dd8d2c0f7deb19752639c3f4e16127cf47c584577ae5b67b5464403de818ff25`,
matching both `SHA256SUMS` and GitHub's asset digest.

Final black-box acceptance used that downloaded `v0.50.1` static binary:

- `codegraph --version` returned `codegraph 0.50.1` with no logger-init banner;
  `status`, `init -y`, `sync`, `index --force`, `search`, `explore`, and `node`
  all succeeded on extraction version 12;
- a comment-only edit followed by `sync` and a fresh `index --force` produced
  raw exports with identical SHA256
  `379dbcfd439a9616c5d0c19f35d5f42b9173cb2bed5e805c76108aa7809e952c`;
- a real extraction-version 11 index reported
  `Recovery: run codegraph sync ...`, then migrated to version 12 through
  ordinary `sync`;
- MCP `initialize` negotiated `2026-07-28`, `tools/list` returned the expected
  tool surface, and queries succeeded with a read-only permanent `index.lock`;
- Codex global/local install, print-config, uninstall, trust guidance, user
  config preservation, `install --yes --init`, no-init, print-only, and
  no-target bootstrap branches all passed;
- unique-child adoption started the daemon/watcher and automatically indexed a
  new function; `alpha, beta` ambiguity was reported in sorted order, explicit
  `projectPath` bypassed it, and an un-gated parent did not scan downward;
- an isolated HOME upgraded the real Skill from `0.48.1` to `0.50.1`, previewed
  the full `+70 -4` diff, reached `up to date`, and preserved a subsequent
  local edit by refusing to overwrite it without `--force`;
- Zuno install/uninstall preserved unrelated JSON, existing target
  print-config output stayed compatible, and shell completion succeeded on a
  1 MiB thread stack.

While validating this closeout documentation, Windows CI exposed a test-only
temporary-database collision: the two parallel `go_multi_module` Tier 6 tests
could receive the same coarse wall-clock value and therefore open the same
SQLite path, producing `UNIQUE constraint failed: schema_versions.version`.
Rust PR [#263](https://github.com/sunerpy/codegraph-rust/pull/263), merged as
`be0da2dffe65ffde6892e44c3d2e8d5366e1f07f` from commit
`6ef62963f85fbeafdf6bd05c1d09f8f867c0b060`, adds a process-local atomic nonce
and a deterministic same-clock regression test. It changes no product
behavior, version, extraction, schema, node-id, graph row, golden, or Skill.
Local `make ci`, the pre-push gate, PR CI run
[`33436085651`](https://github.com/sunerpy/codegraph-rust/actions/runs/33436085651),
and post-merge main CI run
[`33437015489`](https://github.com/sunerpy/codegraph-rust/actions/runs/33437015489)
all passed, including the complete native Windows job.

A final live upstream refresh found release `v1.6.0`, `main` still exactly
`6a056ec5db35172f9dc348f87b54ea415aa5169e`, and #1626, #1616, and #1617 still
open upstream. The Rust port has shipped the first two issue fixes; #1617 and
`codegraph context` remain DEFER. All 15 audited PORT families plus those two
issue fixes are now shipped, so tracked colby parity advances from `1.5.0` to
`1.6.0`. The next discovery boundary remains
`6a056ec5db35172f9dc348f87b54ea415aa5169e`.

### 2026-08-31 — Wave 2 retrieval + ranking controls LANDED in `v0.49.0`

Rust PR [#255](https://github.com/sunerpy/codegraph-rust/pull/255), merged as
`036330cfe26aae0e775d8847bc030414f9479013` from implementation commit
`1e114cdfa7263837b9e90930cae568b5787c80f1`, shipped all three frozen Wave 2
PORT families: upstream `238dbc5` + `ccb0295`, `9219967`, and `1d9de88`.

The shipped behavior is:

- Explore recognizes bounded explicit source paths, normalizes quoted,
  backticked, `./`, Windows, `:line`, and `#Lline` forms, pins exact/suffix
  matches ahead of fuzzy results, reports unmatched explicit paths, and adds
  extensionless kebab basenames plus camelCase Variable/Constant seeds;
- case-insensitive exact-name supplements use
  `lower(name) = lower(?)`, with planner regressions proving
  `idx_nodes_lower_name` is used for hits, misses, and filtered queries; and
- ordered ranking-only `deprioritize` rules load from
  `.codegraph/codegraph.json` first and `[indexing].deprioritize` last, use
  last-match-wins `!pattern` exceptions, apply only the documented path and
  exact-name penalties, and refresh for every long-running MCP search/explore
  request.

This wave deliberately keeps extraction version 12, the node-id formula, graph
rows, and every golden artifact unchanged. Direct node/file lookup and explicit
path pinning bypass ranking penalties. Local `make ci`, the pre-push gate, PR
CI run
[`33408838909`](https://github.com/sunerpy/codegraph-rust/actions/runs/33408838909),
post-merge main CI run
[`33409994677`](https://github.com/sunerpy/codegraph-rust/actions/runs/33409994677),
release-please PR CI run
[`33410032708`](https://github.com/sunerpy/codegraph-rust/actions/runs/33410032708),
and release/tag main CI run
[`33412026542`](https://github.com/sunerpy/codegraph-rust/actions/runs/33412026542)
all passed, including native Windows.

Release-please PR
[#256](https://github.com/sunerpy/codegraph-rust/pull/256) merged as
`1e938d0d975eb6f01fd82e3ab416a6722a468159`, cut tag `v0.49.0` at that exact
commit, and release workflow
[`33412026472`](https://github.com/sunerpy/codegraph-rust/actions/runs/33412026472)
published only after CI Success, all six platform builds, asset upload,
checksum generation, and the publish gate passed. The official
`codegraph-0.49.0-x86_64-unknown-linux-musl.tar.gz` digest is
`8aa3b5219054c772e2e8b86f9552a49e4a05eeb93e5e2d404e295aa05180fb27`,
matching both `SHA256SUMS` and GitHub's asset digest.

Black-box acceptance used that downloaded static binary:

- `codegraph --version` returned exactly `codegraph 0.49.0` with no
  logger-init banner; `status`, `init`, `sync`, `index --force`, `search`,
  `explore`, and `node` all succeeded on an extraction-version 12 project;
- a pinned `src/services/user-service.ts` survived a tight Explore budget,
  while `missing/path.ts` was reported as unresolved instead of becoming fuzzy
  query noise; Variable/Constant lookup also found `httpClient`;
- JSON-only `archive/**` ranking reduced an exact-name result from
  `92.50074874522146` to `57.50074874522145`, and a later TOML
  `!archive/**` rule restored it, proving JSON-then-TOML authority without
  reindexing;
- one live MCP process completed `initialize`, `tools/list`, search, and
  Explore; after the TOML exception was removed, its next search immediately
  moved `archive/buildProfile.ts` behind first-party source, proving
  request-scoped config refresh;
- CLI queries still succeeded with the permanent `index.lock` read-only;
- an isolated HOME previewed the real `0.48.3 -> 0.49.0 (+31 -4)` Skill diff,
  updated it, and then reported `up to date (0.49.0)`; and
- isolated Zuno install/uninstall preserved unrelated JSON keys and another MCP
  entry, while its generated CodeGraph entry stayed unchanged.

Wave 2 is therefore shipped, not merely implemented. The remaining upstream
`v1.6.0` backlog is the three Wave 3 PORT families. Tracked colby parity remains
`1.5.0` until those ship; `codegraph context` and #1617 remain explicitly
deferred.

### 2026-08-31 — Wave 1 graph correctness + watcher reload LANDED in `v0.48.3`

Rust PR [#252](https://github.com/sunerpy/codegraph-rust/pull/252), merged as
`d42368c628820cfc49805d0384261e18e1c8e900`, shipped all ten frozen Wave 1
items: upstream `41c1075`, `12f7a59`, `7963672`, `278a8ed`, `474f051`,
`d618d94`, `a740291`, and `cf1b0e3`, plus open-issue fixes #1626 and #1616.
The implementation commit is `9d26c70`; follow-up commits `f9ee631`,
`4609c8f`, and `6b6e0b5` lock the alias and watcher path semantics on native
Windows.

The shipped behavior is:

- Erlang function identity and resolution are arity-aware, including exports,
  specs, local/remote calls, `fun`, spawn/apply, binary-literal argument
  counting, and CLI/MCP `module:function/arity` lookup;
- Rust methods are assigned only to statically safe `impl` owners, and exact
  single-hop `self.field.method()` calls resolve through declared field types
  without falling back to unsafe global same-name guesses;
- JS/TS object-literal callable members resolve within their source ranges,
  inherited `tsconfig`/`jsconfig` aliases honor config-relative origins and
  bounded/cycle-safe `extends`, and `.xsjs`/`.xsjslib` participate in the
  documented JS import ordering;
- full-source masked C-family header detection recognizes plain derived
  `class`/`struct` declarations without promoting comments, literals,
  bitfields, labels, or ternaries;
- Python module aliases and Lua function expressions/table members gain their
  scoped callable/module bindings; and
- the watcher treats the selected index root's `config.toml` and
  `codegraph.json`, plus the project-root `.gitignore`, as control files,
  atomically reloads scope/watch targets, and performs one dominating full
  reconcile while stale queued events are re-checked against the new scope.

Extraction version moved exactly once, from 11 to 12. The node-id formula is
unchanged. Expected golden growth is isolated to the C-family, Erlang, Python,
Rust, and TypeScript corpora, plus a new Lua corpus; `docs/equivalence.md`
records every regeneration recipe. Existing unaffected corpora remain
byte-stable. Local `make ci`, the pre-push gate, PR CI run
[`33399374332`](https://github.com/sunerpy/codegraph-rust/actions/runs/33399374332),
post-merge main CI run
[`33400228015`](https://github.com/sunerpy/codegraph-rust/actions/runs/33400228015),
and the release/tag CI run
[`33401044034`](https://github.com/sunerpy/codegraph-rust/actions/runs/33401044034)
all passed, including native Windows.

Release-please PR
[#253](https://github.com/sunerpy/codegraph-rust/pull/253) merged as
`14c8f7bf636b0d6b857a8fdeba618448eca028d8`, cut tag `v0.48.3` at that exact
commit, and release workflow
[`33401043968`](https://github.com/sunerpy/codegraph-rust/actions/runs/33401043968)
published only after CI Success, all six platform builds, asset upload, and
checksum generation passed. The official
`codegraph-0.48.3-x86_64-unknown-linux-musl.tar.gz` digest is
`f8d84244df59974734535d5c45d1ea9c63af5c4019e3f161dd9859a21c4cc287`,
matching both `SHA256SUMS` and GitHub's asset digest.

Black-box acceptance used that downloaded static binary:

- a project initialized by the official `v0.48.2` binary reported extraction
  version 11 as `outdated`, then ordinary `codegraph sync .` upgraded it to
  version 12 without requiring `index --force`;
- `status`, `sync`, `index --force`, `search`, `explore`, and `node` succeeded;
  the incremental upgrade and full rebuild both produced 3 files, 11 nodes,
  and 13 edges for the smoke corpus;
- TS inherited aliases/object members and Lua `local f = function` /
  `M.f = function` were queryable with their expected call trails;
- MCP `initialize` and `tools/list` returned protocol/tool results, and a query
  succeeded while another process held the permanent `index.lock` shared;
- an invalid runtime `config.toml` kept the previous watcher scope, while a
  valid exclusion removed the Lua file and clearing it re-indexed that file
  without restarting the server;
- an isolated HOME installed Skill `0.48.2`, reported
  `outdated (0.48.2 -> 0.48.3)`, showed the complete
  `--dry-run --diff` with `+13 -0`, updated successfully, and then reported
  `up to date (0.48.3)`;
- the Zuno `--print-config` contract remained unchanged; and
- normal CLI startup did not reintroduce the former `logger initialized`
  banner.

Wave 1 is therefore shipped, not merely implemented. The remaining upstream
`v1.6.0` backlog is the six Wave 2–3 PORT families. Tracked colby parity remains
`1.5.0` until those ship; `codegraph context` and #1617 remain explicitly
deferred.

### 2026-08-31 — Wave 0 deep-AST guard LANDED in `v0.48.2`

Upstream `838006c947ebe69407e8f64ba756f97132f411f4` fixed the process-crash
class caused by deeply recursive native walkers. Rust PR
[#249](https://github.com/sunerpy/codegraph-rust/pull/249), merged as
`22f9753049d91ccad11ffb30184ee4799182b519` (implementation commit `53360d9`),
implements the portable behavior with a deterministic design rather than copying
upstream's platform stack-pointer / wasm fallback:

- an iterative preflight rejects logical named-node depth above 256 before any
  recursive semantic traversal;
- the main walker and function-body walker share a fail-closed runtime depth
  latch, while Rust's inert single-child `expression_statement` grammar wrapper
  is folded so 200 levels of ordinary source nesting remain valid;
- an over-limit file contributes no partial nodes, edges, or unresolved
  references, records one stable file error, and does not stop sibling files;
- incremental `sync` removes the file's previous graph and is canonically
  identical to a fresh `index --force` for the same final filesystem state.

Coverage includes 30,000-level C, C++, Rust, TypeScript, and Python inputs on a
1 MiB test thread, the exact inclusive 256/257 boundary, per-file isolation, and
the incremental/full-rebuild equivalence oracle. Local `make ci`, the pre-push
gate, PR CI, and post-merge main CI all passed. This change deliberately keeps
extraction version 11 and changes no golden artifact or node-id formula.

Release-please PR
[#250](https://github.com/sunerpy/codegraph-rust/pull/250) merged as
`b53d0e64f4334cba38ec018c9277051aa645951a`, cut tag `v0.48.2` at that exact
commit, and published the Release only after CI Success plus all six platform
builds, asset upload, and checksum generation passed. The published Release has
the expected six archives plus `SHA256SUMS`. The official
`codegraph-0.48.2-x86_64-unknown-linux-musl.tar.gz` digest is
`b37af51df668121a635c6a04decd87dcc90a1067230125b56bb6d94690a423ef`, matching
both the uploaded checksum file and GitHub's asset digest.

Black-box acceptance used that downloaded static binary, not a local build:

- `codegraph --version` returned exactly `codegraph 0.48.2` with no logger-init
  banner;
- `status` → `init` → `search` succeeded on a clean project;
- replacing an indexed C file with 30,000 nested compounds and running `sync`
  removed its stale symbol, preserved the healthy sibling, and recorded exactly
  `AST nesting exceeds safe traversal limit (256): deep.c`;
- the stable files/nodes/edges/unresolved-ref projection then matched a fresh
  `index --force` byte-for-byte;
- a query still succeeded with a clean index's permanent `index.lock` made
  read-only;
- MCP `initialize` and `tools/list` returned protocol/tool results; and
- `skill update --global --dry-run --diff` reported `0.48.1 -> 0.48.2 (+7 -0)`
  for every installed supported agent without writing files.

Wave 0 is therefore shipped, not merely implemented. Tracked colby parity still
remains `1.5.0` until the remaining Wave 1–3 `v1.6.0` PORT families land.

### 2026-08-31 — implementation baseline refreshed at codegraph-rs `v0.48.1`

Before implementation began, both repositories and the three load-bearing open
issues were refreshed against their live GitHub state:

- codegraph-rs `main` and the latest published release are both `v0.48.1`
  (`e5350b3c6eb6312cfae86f2353375e4bfb5e9a3f`);
- upstream's latest release remains `v1.6.0`, and upstream `main` is still
  exactly `6a056ec5db35172f9dc348f87b54ea415aa5169e`;
- the diff after the audit boundary is empty, so the 15 PORT families below do
  not need re-triage;
- #1626 (Python aliases), #1616 (Lua function expressions), and #1617 (custom
  Lua loaders) remain open. The first two stay in the implementation backlog;
  #1617 stays explicitly deferred.

This refresh changes only the Rust implementation/release baseline. It does not
rewrite the 2026-08-27 audit evidence, and tracked upstream parity remains
`1.5.0` until the portable `v1.6.0` backlog lands.

### 2026-08-27 — `v1.6.0` release range AUDITED; 15 PORT families OPEN (tracked parity stays `1.5.0`)

Upstream released `v1.6.0` on 2026-08-26. The earlier post-`v1.5.0` audit
covered exactly 104 commits through `c6aaa20358cd6adcd04b87bdef8e5803ad146f3a`;
that count was re-verified before this round. The fresh range through current
upstream head `6a056ec5db35172f9dc348f87b54ea415aa5169e` is exactly 28 commits
(27 through the release tag plus one docs-only follow-up), 100 files,
+6900/−575.

The complete classification, local source evidence, open-issue triage, and
recommended implementation waves are recorded in
[`V1_6_TRIAGE_2026-08-27.md`](V1_6_TRIAGE_2026-08-27.md).

The highest-priority item is native tree-walker depth protection: upstream
demonstrated a process-level stack-overflow crash on deeply nested source, and
the Rust walker still recurses without a guard. The graph-correctness wave then
contains Erlang arity identity, two Rust method-resolution fixes, JS/TS
object-literal namespaces, inherited TS aliases, C++ `.h` detection, Python
import aliases, Lua function-expression callables, and live watcher-scope
refresh. Retrieval/UX work follows.

One measured performance regression is also now pinned: the Rust database
already has `idx_nodes_lower_name`, but its case-insensitive exact-name query
uses `COLLATE NOCASE` and scans `nodes`; `lower(name) = lower(?)` seeks the
expression index. That upstream change is a real PORT item, not an
already-present optimization.

No source port was implemented in this audit. The next upstream discovery diff
starts after `6a056ec5`; implementation work starts from the linked report.

### 2026-08-20 — post-`v1.5.0` unreleased range TRIAGED and CLOSED, six tiers SHIPPED (`v0.43.2` → `v0.46.1`; tracked parity stays `1.5.0`)

`git ls-remote --tags` still reports `v1.5.0` as upstream's newest tag, so a
version-delta sync had nothing to pull. But `main` had accumulated **104
unreleased commits** past that tag (43 source files, +5737/−368), and issues
#1496–#1566 / PRs #1402–#1564 had never been triaged. "No new version" is not
"no new content" — that is the lesson worth carrying into the next sync.

Three parallel triages ran (extraction/kernel, `explore`/MCP, issues/PRs), and
every disposition below marked MEASURED was reproduced against a built binary
before being acted on. Tracked parity stays `1.5.0`: none of these releases is a
port of an upstream *release* range.

#### Shipped

| release | PR | what landed | upstream refs |
| --- | --- | --- | --- |
| `v0.43.2` | #209 | one shared file-classification signal across every surface | #1507 + the path table behind #1500 |
| `v0.43.3` | #211 | stop binding calls, imports and supertypes to coincidences | #1496, #1566, #1537/#1536 (PR #1538) |
| `v0.44.0` | #213 | unions, unit structs and COM `interface` as containers | PR #1516, #1513/PR #1514, #1519 |
| `v0.44.1` | #215 | imported members, cross-module Go calls, declaration initializers | #1518, #1521, #1510/PR #1511, #1524, #1512, #1504, #671 |
| `v0.45.0` | #217 | Tauri commands bound to their `invoke` call sites | #1543 |
| `v0.46.0` | #220 | generated files detected by their content banner | #1500, `57e0854` |
| `v0.46.1` | #223 | a named symbol always renders; real budget accounting | CG-38/36/30/28/26/31 |

`v0.43.2` also carried `h2` 0.4.16 for **RUSTSEC-2026-0258** — unrelated to the
sync, but it is why that release exists at that moment: the advisory published
mid-round and turned CI red on a lockfile nobody had touched.

#### Two agent findings REFUTED by measurement — recorded so the next sync skips them

| claim | verdict |
| --- | --- |
| `Store::nodes_by_name` lacks `ORDER BY`, so sync and rebuild can bind different same-name targets (upstream CG-33) | **ALREADY-HAVE.** Both production resolution contexts sort candidates themselves — `context.rs:111,125` and `snapshot_context.rs:118-124` call `order_candidates` / `order_candidates_pub`, keyed `(file_path, start_line, start_column, id)`: upstream's key plus an extra total-order `id` tie-break. MEASURED twice — sync and `index --force` both bind `caller.run → pct@alpha.ts` even when sync's rowid order puts `zeta` first. |
| the `explore` staleness banner can be truncated away by our own budget logic | **ALREADY-HAVE.** The banner is *prepended after* truncation: `cut_at_section_boundary` → `mark_surviving_explore_citations(kept_prefix_len)` → `with_staleness_banner`. A cut section's citation is dropped first, so the banner correctly omits it. Pinned by the pre-existing `staleness_banner_omits_a_citation_removed_from_the_final_response`. The agent had conflated the in-section inline warning with the top-level banner. |

#### One upstream premise upstream itself REJECTED — never port it

**CG-27** — treating `function`/`method` as >50% envelope containers so inner
closures rank independently. Upstream measured and rejected it
(`91cb5b4:docs/benchmarks/explore-factory-closure-cg27.md`): delivered chars
7,539 → 397, inner closures 7/11 → 0/11, ~5,200 of a 5,601 reservation unused.
The cautious variant moved nine queries by 68 → 69 definitions total. Our
envelope drop stays limited to `is_container`. The real defect it exposed —
a trivial cluster winning on density while the answer cluster is dropped whole —
is tracked separately as the Tier 5 `explore` work.

#### Divergences to record, not port

- **Self-hosted telemetry** (`49c11fc`, Cloudflare D1 + a password-gated
  dashboard replacing PostHog) and **#1509's request for a Qdrant/vector-RAG
  integration**. Both are permanent divergences: `scripts/guardrail.sh` is a CI
  gate rejecting qdrant/lancedb/candle/onnx/ort, byte-stable output is
  incompatible with a nondeterministic retrieval stage, and our indexing path
  makes no network call. Nothing vector-related is merged upstream yet — the
  stance is recorded now so it is a decision rather than a surprise. `package.json`
  in this range adds no AI dependency.

#### N/A — TypeScript/Node-only, no Rust analogue

#1532 (FTS5 absent from official Node builds — we compile it into `rusqlite`),
#1558 (V8 spread-arg limit), #1559 (V8 RegExp code space — the `regex` crate has
no such budget), #1544/#1547/#1564 (Vapor regex catastrophic backtracking —
`regex` is linear-time by construction), #1553 (V8 4 GB heap), #1549
(`git ls-files --recurse-submodules` on git <2.34 — we never call it),
#1476/#1477 (npm CVEs), #1550 (npm platform bundle).

#### NOT REPRODUCED here — closed questions, with the measurement

#1555 (C/C++ hex-blob header stall — a 360 KB header with 60,000 `0x..`
initializers indexed in **326 ms**), #1522 (16-char raw-string delimiter — both
functions extracted), #1505 (400-function anonymous namespace — all 402
extracted), #1565 (init/sync symbol-count divergence — our byte-equality is a
gated invariant). #1560 (JSX synthesis fabricating edges in a pure C/C++ index)
**cannot occur**: we have no synthesis pass at all. The flip side is that we lack
`jsx-render` edges entirely — a separate known gap.

#### Where we are AHEAD of upstream

Upstream is only now adding GDScript (#1499), which we shipped with a full
framework resolver (F1 autoload calls, F2 signal handlers, F3 impact/affected
unification) and a byte-stable golden corpus.

#### Nothing from this range is left unported

The `explore` budget/selection epic shipped as `v0.46.1`, which closes the range.
Its review took eight rounds, and the reason is worth recording: the whole-file
rule returns a complete section **before** any budget or focus logic exists, and
its line and character thresholds are independent — so a named symbol could
vanish by **two** unrelated routes. A file that passes both gates has a complete
section built and then rejected whole, where no clustering-path fix can reach it;
a file that passes the line gate but fails the character gate falls through to
clustering and is rejected there. Both produced the same **615 bytes with zero
sections** that CG-38 exists to prevent, which is why the port needed two
separate regression tests rather than one.

CG-27 is recorded above as measured-and-rejected by upstream, and is **not**
ported. The 26 DEFER items and the permanently-N/A `0682137` recorded in earlier
entries are unchanged.

The 26 DEFER items and the permanently-N/A `0682137` recorded in earlier entries
are unchanged.

### 2026-08-04 — the two open triaged issues SHIPPED, plus two project-local fixes (`v0.42.5` → `v0.42.8`; tracked parity stays `1.5.0`)

Four releases. Two of them close the issues the 2026-08-02 CLOSEOUT left open
(**#1495**, **#1482 / #1482b**); the other two are project-local — a reverted
invention and the Godot-team liaison doc's only P1. **Tracked parity stays
`1.5.0`**: none of the four is an upstream-range port. #1495 is a documented
divergence FROM upstream; #1482/#1482b close upstream-triaged ISSUES rather than
upstream commits; and `v0.42.5`/`v0.42.7` have no upstream counterpart at all. A
future sync must not read these four releases as parity movement.

Every release published with `isDraft=false` and 7 assets (6 platform binaries +
`SHA256SUMS`). Final workspace test count after `v0.42.8`: **127 suites / 3134
passed / 0 failed**.

| release | our commit | what it fixed |
| - | - | - |
| `v0.42.5` | `5aff695` (PR #190) | index root restored from `.codegraph-v2` to `.codegraph`, with takeover of a pre-existing legacy database |
| `v0.42.6` | `81628f2` (PR #192) | **#1495** Kotlin callable signatures — a DIVERGENCE from upstream |
| `v0.42.7` | `20e3f9d` (PR #194) | per-state CLI diagnostics when an index is unreadable (liaison-doc P1) |
| `v0.42.8` | `4a17919` (PR #196) | **#1482 / #1482b** TS export-alias resolution + `.js`→`.ts` specifier substitution |

**`v0.42.5` — a project-local invention reverted.** `.codegraph-v2` was never an
upstream port: upstream's `src/directory.ts:12` has always used `.codegraph`. Two
blockers had to fall together. `IndexPaths::resolve` rejected any current root
overlapping a legacy root, and the fixed `.codegraph` was always in that set, so
naming it made _every_ resolve fail. And a `.codegraph` written by v0.40.4 or by
the upstream tool has no state slots, so it classifies `Missing` while its database
exists — a state the write gate refused. An explicit `init` now takes such a
database over under the one exclusive lease it already holds, logging what it
replaced. **Only `Missing` qualifies**: `Building`, `Corrupt`, and `Future` still
fail closed, so a running builder never loses its work. `CODEGRAPH_DIR` also
returned to upstream's meaning — a plain project-local join, not a
`<name>-v2-<64 hex>` sibling.

**`v0.42.6` — #1495, and why it is a DIVERGENCE, not a port.**
`KotlinSpec::get_signature` returned `None` unconditionally because upstream's
`kotlin.ts:232-242` looks the parameter list up through a grammar FIELD the Kotlin
grammar does not expose, so upstream's own hook always returns `undefined` and this
port mirrored it faithfully. The fix reuses a pattern already in the same file:
`declared_return_type_node` walks `named_children` and matches on KIND, sidestepping
the missing field. It emits raw parameter text plus the declared return type when
written. Primary constructors stay class details; lambdas, accessors, and anonymous
functions stay outside the node set. `EXTRACTION_VERSION` 3 → 4. The new
`reference/golden/kotlin/` fixture guards five shapes (explicit, inferred, generic,
multiline nullable, extension) plus a primary-constructor negative.

**`v0.42.7` — the message was the bug, not the permission.** The liaison doc's only
P1: an interrupted `index --force` leaves the namespace in `building`, and every
read then refused with "CodeGraph not initialized" pointing at `init`. Twelve
commands shared that one message because `resolve_required_project` collapsed six of
the seven lifecycle states into a single bool. Each state now names its own remedy;
reads still fail closed everywhere. `status` adds recovery guidance for `building`
but **only when a shared lease is free** — a real build holds the namespace
exclusively, and telling someone to rebuild mid-build would destroy work in
progress. `unlock` works in `building`, clearing a stale daemon pid record and the
transient lock, then reporting that the state is still building.

**The doc's own suggestion was REFUSED, with measurements.** It proposed rolling the
newest `building` slot back to the previous `current`. But `begin_from_authorization`
publishes `phase=building` durably _before_ any destructive database work
(`crates/codegraph-store/src/rebuild.rs:324-330`), so the older slot describes a
database that no longer exists. Measured aftermath: db 4096 bytes / `nodes=0`
versus 1098/1221 intact. Presenting that as `Current` would turn every query into a
silent empty answer.

**`v0.42.8` — #1482 / #1482b, two independent misses.** `export const a = fn`,
`export { fn as a }`, and `export default fn` each publish a local declaration
under a different name, and an importer using that name resolved to nothing — so
the original looked uncalled. Re-export extraction now records local aliases
alongside the cross-file forms, and the export lookup follows them back.
Separately, `.js` specifiers never reached their TypeScript source: NodeNext
requires `import './foo.js'` even when the file is `foo.ts`, but the candidate
builder only APPENDED extensions. A specifier ending in a JS-family extension now
tries the matching TypeScript extension first (`.js`/`.jsx` → `.ts`/`.tsx`/`.d.ts`,
`.mjs` → `.mts`, `.cjs` → `.cts`), falling back to the append behaviour. When both
`foo.js` and `foo.ts` exist, TypeScript wins. Scoping is pinned by tests walking
`Language::ALL`: only TypeScript and Tsx substitute, and only the four ECMAScript
languages extract a local alias. `EXTRACTION_VERSION` 4 → 5. The new
`reference/golden/typescript/` fixture carries four positives and three negatives.

#### Exceptions carried forward unchanged

The **26 DEFER items** remain deferred — 19 resolution/store/synthesis perf
strategies plus 7 sync/WAL scheduling strategies, all tuned to upstream's Node /
`node:sqlite` runtime, byte-identical to graph output, to be re-derived from a Rust
profile rather than transcribed. **`2adc7f6` becomes a CORRECTNESS item** if
timer-triggered truncation is ever adopted here. **`0682137` stays N/A**
(packaging-rooted — we ship a native `codegraph.exe`, never a `.cmd` shim). Full
text in `## Current alignment` above.

#### Two findings worth carrying to the next sync

Both cost real investigation and would otherwise be re-derived.

1. **Python has no export semantics** — already recorded in the 2026-08-02 batch-4
   export-semantics finding above, and it stayed load-bearing here: it is what makes
   #1482's alias work TypeScript-scoped rather than generic. `find_exported_symbol`
   requires `is_exported`, and the Python spec never sets it — upstream included.
2. **The double-buffered state slots carry STATE, not DATA.** This is exactly what
   made the liaison doc's rollback suggestion unsafe, and it generalizes: any future
   "just roll back to the previous slot" idea faces the same problem, because the
   slot is a phase record, not a snapshot of the database it describes.

### 2026-08-02 — CLOSEOUT: `1.4.1 → 1.5.0` sync COMPLETE (tracked parity advanced to `1.5.0`)

All four batches of the `1.4.1 → 1.5.0` round have shipped, across codegraph-rs
`v0.42.1` → `v0.42.4`. Batch 4 was the last portable in-scope item, so by this
ledger's own rule — parity advances only when every portable, in-scope behavior in
the range has landed — tracked colby parity advances from `1.4.1` to `1.5.0`. The
bucket tables, the post-`v1.5.0` triage, and the open-issue triage live in the
AUDIT entry directly below; this entry is the batch index plus the exceptions that
a future sync actually needs.

Every release tag is `v<version>`, each published with `isDraft=false` and 7
assets (6 platform binaries + `SHA256SUMS`). Final workspace test count after
batch 4: **128 suites / 3127 passed / 0 failed**.

| batch | release | upstream | our commits | what it actually fixed |
| - | - | - | - | - |
| 1 | `v0.42.1` | `572d22b` | `88e7773` (PR #178), `148090b`, `c167412`, `374d4ff` | The Codex TOML block finder deleted trailing `[[...]]` blocks. Our `find_next_table_header` was the pre-fix logic verbatim, reproduced with the shipped 0.42.0 binary: `uninstall --target codex` silently destroyed a user's `[[mcp_servers.other.env]]` block. The fix also handled a column-0 decoy inside a `"""` string and an indented-header duplicate |
| 2 | `v0.42.2` | `f2a5df3`, `f6ac7b3`, issue #1473 | `4e18f94`, `20e07e1`, `fea40a2` (PR #181) | Three honesty defects — see below |
| 3 | `v0.42.3` | `02c0e2c` | `3fe9b55` (PR #184) | A killed session left an uncheckpointed `-wal` that SQLite kept at its high-water mark forever |
| 4 | `v0.42.4` | `38580e0` | `3860880` (PR #186) | Python class-as-value idioms produced no edges, so `callers` on a DRF serializer showed nothing |

**Batch 2 — three honesty defects.** Lookups silently substituted a different
symbol (`callers ad` answered with `add`'s rows); drifted files were sliced at
stored line numbers; blast radius claimed "no covering tests" after checking only
direct callers. Now: a non-exact lookup REFUSES (CLI non-zero pointing at
`codegraph query`; MCP `isError: true` pointing at `codegraph_search`); freshness
is fail-closed via `SourceFreshness::{ProvenFresh, PossiblyDrifted}`, comparing
size + millisecond mtime and hashing only on a stat mismatch, then emitting a
drifted file whole up to 2000 lines or omitting it entirely; coverage walks 3
caller hops under a 64-lookup budget and reports what it searched. The staleness
banner `docs/mcp.md` had promised now exists. **One audited golden movement**:
`reference/golden/mcp/codegraph_explore.json`, 4 blast-radius lines re-worded, the
rest byte-identical.

**Batch 3 — WAL residue, measured not assumed.** On `0.42.1` a 9 204 112-byte
residue stayed at exactly that size through a sync touching one line, and six
interrupted rounds ratcheted 5 702 112 → 6 439 592 → 6 760 952 bytes.
`journal_size_limit` is now set on both write-connection configuration points from
the same `wal_valve_threshold_bytes()` the valve uses — one concept, one env var
(`CODEGRAPH_WAL_VALVE_MB`) driving pragma, valve, and status warning. `sync` and
`index` fold a leftover WAL before their writer opens the DB, requiring proof the
previous daemon owner is dead AND a bounded exclusive lease, and reporting a heal
only when the fold actually completed. `status` degrades to a read-only diagnostic
on the typed `CurrentWithDatabaseSidecar` refusal, showing DB and WAL sizes without
counts and never checkpointing. Golden-neutral. Parts (c) and (e) are N/A: the only
watchdog here watches the parent pid and holds no `Store`, and every tracing sink
already emits RFC3339 via `local_timer()`.

**Batch 4 — Python class-as-value, four gates moved together.** The capture spec
did not dispatch `return_statement`; the extraction gate admitted only same-file
functions/methods; and resolution accepted only function targets at both the name
matcher and the import fast path. Python now accepts class targets at both
resolution sites through ONE shared predicate; methods stay excluded everywhere;
every other language's kind filter is untouched. `EXTRACTION_VERSION` 2 → 3. The
new `reference/golden/python/` fixture guards six positives (return, assignment
RHS, registry pair, call argument, list literal, imported class as value) and two
negatives (tuple return, bare method name).

**Batch 4 export-semantics finding — record this, it will save a future sync a
day.** The plan initially assumed the imported case resolves through the import
fast path. **It cannot.** `find_exported_symbol` requires `is_exported`
(`crates/codegraph-resolve/src/import_resolver.rs:1476`, `:1489`, `:1496`) and the
Python spec has no override, inheriting the unconditional `false` at
`crates/codegraph-extract/src/spec.rs:106` — measured zero `is_exported` Python
nodes in both the `mini` and `python` goldens. **Upstream is identical**:
`python.ts` implements no `isExported`, and `import-resolver.ts:94` does
`if (!n.isExported) continue`, so upstream's own DRF assertion also comes from the
name matcher's unique-name path. The import-side kind gate still mirrors upstream
but is DEAD for Python; its test states plainly that it hand-builds a state real
indexing cannot produce.

#### Exceptions carried out of this round

The full text is in `## Current alignment` above. In short: **26 DEFER items**
remain (19 resolution/store/synthesis perf strategies + 7 sync/WAL scheduling
strategies, all Node-runtime-tuned, byte-identical to graph output — re-derive from
a Rust profile, and treat `2adc7f6` as a correctness item if timer-triggered
truncation is ever adopted); **`0682137` is N/A** (native `.exe`, no `.cmd` shim);
and **#1482 / #1482b** (TS rename-through-alias false zeros + `.js`→`.ts` specifier
resolution) and **#1495** (Kotlin signatures always absent) were left open at the
time of writing — **both have since shipped**, in `v0.42.8` and `v0.42.6`
respectively (see the 2026-08-04 entry).

#### Process note — one root cause, four batches

Every single review rejection across all four batches reduced to the same thing in
different clothing: **an assertion whose premise does not hold.** Batch 2 needed
three F2 rounds — code claiming freshness it had not proven, a completeness claim
keyed only on a budget while errors were swallowed, and a liveness gate inferring
section survival by string-matching its own response text. Batch 3's plan took four
momus rounds plus an F2 round — a test asserting SQLite clips at
`wal_checkpoint(RESTART)` when the clip actually lands on the next resetting write,
an acceptance criterion the fix deliberately eliminates, observability that does not
exist outside the process, and a SAFETY comment claiming a mutex established a
precondition it did not once `Store::open` began reading the env var. Batch 4's plan
carried three false premises about resolver reachability, caught only because the
golden audit refused to bend the artifacts to fit the plan, then three F2 rounds on
stale comments and citations. Two mechanical rules fell out of it, both invisible to
the compiler and to every test: **widening a filter makes the comment above it
false**, and **inserting a doc section makes every line-range citation below it
false**.

### 2026-08-02 — AUDIT `1.4.1 → 1.5.0` + post-1.5.0 triage; batches 1–2 LANDED (parity stayed `1.4.1` at the time of writing — superseded by the CLOSEOUT entry above)

A full audit of the `1.4.1 → 1.5.0` range plus the 6 unreleased commits above
`v1.5.0`, and a triage of colby's open issues. **Tracked parity deliberately does
NOT advance**: by this ledger's own definition — "all portable in-scope behavior
landed" — two portable items from the 1.5.0 range and four from the issue triage
are still open. Parity advances only when they land or are re-classified with
evidence.

**A bookkeeping defect this audit found and is correcting:** PR #173
(`5d795a5`, released in `v0.41.0`) landed a large slice of the 1.5.0 range with a
10 070-line evidence ledger at `docs/upstream-sync/V1_5_PORTABLE_FIXES.md`, but
**never recorded a disposition here**. The sync happened; the ledger entry did
not. That is exactly the failure this file exists to prevent — the next sync would
have re-investigated all 86 commits from scratch.

#### `1.4.1 → 1.5.0`: 86 commits, bucketed (11 + 2 + 47 + 26 = 86)

| bucket | count | notes |
| - | - | - |
| **COVERED** by a PR #173 batch | 11 | C++ operator calls / template-arg stripping / namespace prefixing (B1-B3), C attribute-macro blanking (B4), imported-singleton + literal-receiver resolution (C1-C2), row-id ref cleanup (C3), `node -f` source body (A4), multi-hump field queries (A2), plus `includeIgnored` and directory-delete watch semantics verified equivalent |
| **NOT COVERED — portable** | 2 | `41c2029` Go field-chain validated type inference (no Go receiver inference in `codegraph-resolve`); `d6efd43` `NO_COLOR` / `--no-color` / piped-stdout policy (no such flag in `codegraph-cli`, though the CLI has **no colouring dependency at all**, so this may be "behavior naturally satisfied, flag absent" rather than a defect — verify before implementing) |
| **NOT COVERED — N/A** | 47 | 21 docs/CI/chore/release; **10 `R7b <lang> walker`** commits that vendor tree-sitter grammars as C — violates this project's no-vendored-grammar invariant, and all 11 of those languages are already supported natively via crates.io grammars; 8 R1-R7a Node→napi-rs kernel migration; 8 upstream-only product/UI surfaces (`clack` UI, `node:sqlite` warnings, CodeGraph Pro signup, npm OIDC/provenance, Go route framework resolver we do not have) |
| **NOT COVERED — DEFER** | 26 | 19 resolution/store/synthesis perf策略 + 7 sync/WAL scheduling策略, all tuned to upstream's Node/`node:sqlite` runtime (pool sizing, cgroup cache credit, macOS `vm_stat` budgets). Byte-identical to graph output, so not parity blockers. Re-derive from a Rust profile before porting; `2adc7f6` (WAL truncate only at parked barriers) becomes a CORRECTNESS item if we ever adopt timer-triggered truncation |

R7b languages verified already present in `crates/codegraph-extract/src/lang/`:
Dart, Scala, Lua, Luau, R, Kotlin, Swift, PHP, Ruby, C#, Rust — 11 of 29 total
language extractors.

#### Post-`v1.5.0` (6 unreleased upstream commits)

| sha | disposition | rationale |
| - | - | - |
| `572d22b` TOML block finder preserves trailing `[[...]]` | **PORTED** — this batch, `88e7773` | Our `find_next_table_header` was the pre-fix logic verbatim, and reproduced with the shipped 0.42.0 binary: `uninstall --target codex` silently deleted a user's `[[mcp_servers.other.env]]` block |
| `f2a5df3` never serve a mis-sliced body from a drifted file | **PORTED** — batch 2, `v0.42.2` | Our exposure was WORSE than upstream's: `read_project_source` sliced current bytes at indexed lines with no freshness check, and the staleness banner promised at `instructions.rs:63` had **no implementation anywhere** |
| `f6ac7b3` blast radius follows caller chains | **PORTED** — batch 2, `v0.42.2` | `CALL_DEPTH = 1` plus an unconditional `"; ⚠️ no covering tests found"`; `codegraph affected` already BFSed correctly, the MCP renderer did not |
| `02c0e2c` bound the WAL after a killed session | **PORTED** — batch 3, `v0.42.3` | No `journal_size_limit` on any write connection, and no heal-at-open at the CLI mutation entry points. The audit's belief that the #1231 valve was bulk-index-only was WRONG and batch 3 corrected it: the valve already fired from three write paths — full index (`crates/codegraph-cli/src/main.rs:4765,4776`), the resolution tail (`crates/codegraph-resolve/src/resolver.rs:1527`), and migration (`crates/codegraph-watch/src/migrate.rs:156,161`) — so it did bound WAL growth across long write phases. What it never covered is the residue a KILLED session leaves behind: no path folded a WAL orphaned by a process that died mid-write, and nothing reclaimed its high-water mark. Part (c) (watchdog `progressPaths`) is N/A because the only watchdog here is the proxy's parent-pid watcher, which just sets a shutdown flag and holds no `Store` (`crates/codegraph-daemon/src/proxy.rs:575-599`), so there is no `progressPaths` to extend. Part (e) (daemon.log ISO timestamps) is N/A because `local_timer()` already emits RFC3339 with a UTC fallback on every tracing sink (`crates/codegraph-core/src/logger.rs:93-118`) |
| `38580e0` Python bare class refs → `references` edges | **PORTED** — batch 4, `v0.42.4` (isolated) | All four gates were pre-fix. The ONLY item in this round that moves `reference/golden/`; land it alone so a golden diff has exactly one possible cause |
| `0682137` Claude prompt hook as `codegraph.cmd` | **N/A (packaging-rooted)** | We ship a native `codegraph.exe` (`install.ps1:34,144-150`), never a `.cmd` shim; Git Bash resolves the bare name to `.exe` natively, so writing `codegraph.cmd` would name a nonexistent file |

#### colby open-issue triage — 4 actionable, verified against our code

- **#1473** callers/callees/impact silently answer for a DIFFERENT symbol —
  **reproduced on CLI AND MCP**. `exact_or_top_matches` falls back to
  `matches.first()` with no note, and `--strict` only fires on an EMPTY result, so
  a substituted non-empty answer passes it. Highest-value: fails toward confident
  wrongness, and it is the default. → batch 2, **LANDED in `v0.42.2`**.
- **#1482 / #1482b** TS rename-through-alias loses caller/impact edges
  (`export const a = fn`, `export { fn as a }`, `export default fn` all produce a
  false zero), and `.js` specifiers never resolve to `.ts` because
  `extension_resolution` only APPENDS. Golden-affecting. → **LANDED in `v0.42.8`**
  (`4a17919`, PR #196).
- **#1495** Kotlin signatures always absent — our `get_signature` deliberately
  mirrors upstream's `undefined` with `None`; the fix pattern already exists ten
  lines away in the same file. Cheap, no Kotlin golden exists yet. → **LANDED in
  `v0.42.6`** (`81628f2`, PR #192), as a documented divergence from upstream.
- **ALREADY-HAVE, verified**: #1455 (exact-name ranking shipped in `v0.42.0` — but
  it changed `search` RANKING, so it does NOT close #1473's separate resolution
  path), #1451 (our sync gate is content-hash, no atime anywhere), #1447/#1445
  (full Godot resolver + golden fixtures — we lead upstream here), #1464 (Qoder
  installer target), #1441 (javadoc already in `node` output).
- **TS-only**: #1443 (our binary is not inside a node-manager shim tree), #1465
  (our MCP engine is request-scoped on `spawn_blocking`, not one event loop),
  #1454 (our prompt hook walks UP only — N/A by absence), #1461 (no Spring route
  extraction exists).

#### Batch 1 — LANDED (`88e7773`)

Ports `572d22b`, plus two further defects that hands-on QA surfaced in the same
function. Both were **silent user-data loss**, and the second was made reachable
by the first fix:

- a col-0 `[mcp_servers.codegraph]` inside a user's `"""` was accepted as our
  header, so the end scan started mid-string and deleted to EOF — 249 bytes → 167,
  unterminated string, exit 0 with "Updated", on a bare `install --yes`;
- an indented header was not matched at all, so install appended a duplicate and
  the config stopped parsing (`duplicate key codegraph in table mcp_servers`) —
  pre-existing, reproduced identically with the shipped 0.42.0.

`make ci` 128 suites / 3097 passed / 0 failed (+26 tests), `reference/` untouched,
scope confined to `crates/codegraph-cli/`. Four Final-Wave gates APPROVED; F3 ran
a ~60-fixture matrix over three rounds and is what found both extra defects.

#### Batch 2 — LANDED (`v0.42.2`: `4e18f94`, `20e07e1`, `fea40a2`; PR #181)

Ports `f2a5df3` and `f6ac7b3` from the `1.5.0` range plus issue #1473 from the
triage above. Each was an **honesty** defect — the graph asserting something it
had not established:

- **#1473 silent symbol substitution.** A lookup matching no exact symbol fell
  through to the top-ranked fuzzy result, so `callers ad` answered with rows
  belonging to `add`. CLI lookup commands now exit non-zero pointing at
  `codegraph query`; MCP returns `isError: true` pointing at `codegraph_search`.
  Exact matching was widened to `qualified_name` and Godot resource paths so the
  supported dotted-name and `.tscn` lookups survive. Decision A1 chose REFUSE over
  annotate; A2 froze `--strict` (its 5 consumers are byte-unchanged).
- **`f2a5df3` drifted source served at stored line numbers**, returning a different
  symbol's body. A request-memoized probe compares size + millisecond mtime first
  and hashes only on a stat mismatch (decision B1). A drifted file is emitted
  whole up to `FILE_MODE_MAX_LINES = 2000` or omitted with a notice — never
  sliced (B2). `docs/mcp.md` had documented a staleness banner that nothing
  produced; B3 made it real. Case 3 of the issue was deliberately NOT implemented.
- **`f6ac7b3` unmeasured coverage denial.** Blast radius claimed "no covering tests"
  after inspecting direct callers only. It now walks callers through hop 3 under a
  64-lookup budget with an uncapped frontier and a 2-file display cap (C1), and
  reports what it actually searched.

**Five review-found defects in the fixes themselves**, all in `codegraph-mcp`:
freshness defaulted to fresh when the `FileRecord` was missing / the query failed
/ the read failed (reachable — `sync` deletes the file record before upserting
nodes and re-inserts it last, so a concurrent reader sees nodes whose file has no
record); the oversized branch compared `size` alone, so a same-size rewrite read
as fresh; a swallowed `get_callers` error still produced the strong three-hop
claim; a duplicated whole-file-fits predicate diverged from the rendering decision
at the trailing-newline boundary, banner-listing a 2000-line file whose source was
omitted; and the first liveness gate inferred section survival by matching
`#### {path} —` in the response text — source bytes as a control channel,
spoofable by a marker literal in a retained file (this repo's own test source
contains one). Freshness is now fail-closed via
`SourceFreshness::{ProvenFresh, PossiblyDrifted}`, and banner liveness comes from
`cut_at_section_boundary`'s surviving-prefix length plus per-section offsets.

`make ci` 128 suites / 3110 passed / 0 failed. Each fix RED-proven by isolated
revert. `cut_at_section_boundary`'s new `(String, usize)` signature is
byte-identical to the old output (200k randomized inputs, 0 mismatches); the
section-offset formula and its `<=` predicate likewise (200k combinations, 0
errors). **One audited golden movement**:
`reference/golden/mcp/codegraph_explore.json`, 4 blast-radius lines re-worded
(`⚠️ no covering tests found` → `no tests found within 3 caller hops`), the rest
byte-identical. `instructions.rs`, `initialize.json`, `codegraph-store/`, and
`codegraph-core/` untouched. Four Final-Wave gates APPROVED — F2 took three rounds
and is what found all five extra defects; F3 hands-on QA covered CLI and real MCP
stdio across six drift scenarios (and established that MCP drift cases need
`--no-watch`, since a background re-index legitimately clears the drift).

**Parity did not advance at this point.** Batch 3 (`02c0e2c` WAL
`journal_size_limit` + heal-at-open) and batch 4 (`38580e0` Python bare class refs
— the only golden-moving item, to land isolated) were still open; both have since
shipped, and the CLOSEOUT entry above advances parity to `1.5.0`.

### 2026-07-17 — CLOSEOUT: 1.2.0 → 1.4.1 sync COMPLETE (tracked parity advanced to 1.4.1)

The `1.2.0 → 1.4.1` sync program evaluated on 2026-07-10 is now finished. Every
chosen PORT item landed, the DEFER phase ran to completion across nine
releases, and the two structurally-blocked languages (COBOL, VB.NET) are
recorded as permanently deferred. Tracked colby parity advances from `1.2.0` to
`1.4.1`. This entry is the compact index; each release has its own detailed
LANDED entry below (and Release D/E have their own dated entries further down)
— read those for the per-item disposition tables.

**Full release table, v0.28.3 → v0.39.0:**

| Release | Item(s) shipped |
| --- | --- |
| `v0.28.3` | fix(cli): cold-start MCP handshake race (pre-program fix, not part of the chosen subset) |
| `v0.28.4` | fix(ci): release CI gate + de-flake reopen test (pre-program fix, not part of the chosen subset) |
| `v0.29.1` | Release A — #1187 orphaned-ref heal-on-sync, #1200/#1185 daemon lifecycle backstops, #1231 WAL-valve (bulk-index half) |
| `v0.30.0` | Release B — #1063 `codegraph.json` `include` list |
| `v0.30.1` | Release C — #1220 PHP `$this->prop->method()` declared-type resolution |
| `v0.31.0` | Release D — C++ namespace-qualified names + template-arg call linking, #1158/#1159/#1133 UE reflection-macro recovery + `.h` C-vs-C++ detection, #1124 Lua/Luau annotation self-match gate |
| `v0.31.1` | DEFER E — #1212 bounded-memory resolution tail: large-graph streaming fallback + WAL valve extended into the resolution write loop (most of #1212 was N/A for Rust; only these two sub-parts were portable) |
| `v0.32.0` | DEFER F — prompt-hook confidence-tiered gate: #1126 multilingual structural-keyword gate, #1138 stem-bounding, #1136 confidence-tier mechanics (query-time vocab substitution, no schema change), #1144/#1145/#1146 segment-match integrity — **all telemetry excluded** |
| `v0.33.0` | DEFER G — Metal (`.metal`) + CUDA (`.cu`/`.cuh`) via the existing `tree-sitter-cpp` grammar (no new `Language` variant) |
| `v0.34.0` | DEFER H1 — ArkTS (`.ets`) via `tree-sitter-arkts`; ArkUI dispatch/callback-synthesis bridges deferred |
| `v0.35.0` | DEFER H2 — Solidity (`.sol`) via `tree-sitter-solidity`; fully self-contained, nothing deferred |
| `v0.36.0` | DEFER H3 — Nix (`.nix`) via `tree-sitter-nix`; module-system/callback-synthesizer bridges deferred |
| `v0.37.0` | DEFER H4 — Terraform/HCL (`.tf`/`.tfvars`/`.tofu`) via `tree-sitter-hcl`; module-boundary `TerraformResolver` deferred |
| `v0.38.0` | DEFER H5 — Erlang (`.erl`/`.hrl`) via `tree-sitter-erlang`; OTP behaviour/gen_server/spawn-MFA bridges deferred |
| `v0.39.0` | DEFER H6 — CFML/ColdFusion (`.cfc`/`.cfm`/`.cfs`) via dual-grammar `tree-sitter-cfml`; `<cfscript>`-in-tag delegation, cfquery, and framework/receiver-type resolvers deferred |

**Permanently deferred (H7/H8) — no crates.io grammar available:**

| Item | Reason |
| --- | --- |
| COBOL (`.cbl`/`.cob`/`.cpy`) | `tree-sitter-cobol` on crates.io is a name-squat stub (768 bytes, `println!("to come!")`, no real grammar, no tree-sitter dependency). Adding COBOL would require vendoring a git grammar, which violates this project's no-vendored-grammar invariant. Deferred until a real crate ships. |
| VB.NET (`.vb`) | No crate exists on crates.io at all — `tree-sitter-vbnet`/`-visual-basic`/`-vb` are absent; the only near-match, `tree-sitter-vb6`, is VB6, not VB.NET. Same no-vendor blocker. Deferred. |

**Parity caveats (see `## Current alignment` above for the full text):**
framework-resolution bridges deferred per-language (ArkUI, Nix module-system,
Terraform module-boundary, Erlang OTP, CFML receiver-type); COBOL/VB.NET
permanently deferred for lack of a crates.io grammar; prompt-hook telemetry
excluded by policy; TS/Node-runtime-only items recorded as N/A. Everything else
portable and in-scope for `1.2.0 → 1.4.1` has landed.

### 2026-07-17 — LANDED DEFER item H6: CFML / ColdFusion (`.cfc`/`.cfm`/`.cfs`, #1153 `816bacb`) via the dual-grammar `tree-sitter-cfml` crate — the EXTRACTION SLICE only, scope B (`<cfscript>`-in-tag delegation + cfquery + framework/receiver-type resolvers deferred)

Landed DEFER item H6 — the **scope-B extraction slice** of the upstream
`816bacb` ("feat(extraction): add CFML/ColdFusion language support (#1153)").
CFML is a NEW `Language::Cfml` variant backed by the DUAL-GRAMMAR
`tree-sitter-cfml = "0.26.30"` crate (crates.io; bundles a `cfscript` script
grammar + a `cfml` tag grammar + a `cfquery` SQL dialect; `LanguageFn` ABI — no
vendored grammar/wasm). CFML has two syntaxes: a first-token sniff
(`is_bare_script_cfml`, BOM+ws+comment skip → first token `!= '<'`) picks the
dialect+grammar PER FILE. This is expressed through a new defaulted
`LanguageSpec::tree_sitter_language_for_source(&self, source)` trait hook
(default = `self.tree_sitter_language()`); only `CfmlSpec` overrides it, so all
41 other specs are byte-identical. Bare-script files (`.cfs` + bare `.cfc`/`.cfm`)
parse with `cfscript` and drive the generic type-set dispatch; tag files parse
with the `cfml` tag grammar and are handled by the `Language::Cfml`-guarded
`visit_cfml_node` walker extension.

| Upstream hunk | Disposition | Notes |
| --- | --- | --- |
| `types.ts`: `'cfml'`/`'cfscript'`/`'cfquery'` in `LANGUAGES` | **PORT (one variant)** | ONE `Language::Cfml` maps all three extensions; `cfscript`/`cfquery` are internal grammar handles. `Language::ALL` 41→42, `LANGUAGE_STRINGS` 41→42 in lockstep |
| `grammars.ts`: `.cfc`/`.cfm`→cfml, `.cfs`→cfscript EXTENSION_MAP + display | **PORT** | `"cfc" \| "cfm" \| "cfs" => Language::Cfml` in `builtin_language_for_ext`; `as_str` `"cfml"` |
| `grammars.ts`: 3 vendored wasm + ABI-15 branch | **N/A** | port pins `tree-sitter-cfml` from crates.io — no vendored wasm |
| `cfml-extractor.ts`: `isBareScriptCfml` dialect switch | **PORT** | `is_bare_script_cfml` first-token detector; drives `tree_sitter_language_for_source` + `visit_cfml_node` dialect gate |
| `cfml-extractor.ts`: `extractBareScript` (delegate to cfscript, file-name component) | **PORT** | cfscript type-set config drives generic dispatch; `emit_cfml_script_component` renames the unnamed `component`/`interface` from the file + script-style `extends`→Extends |
| `cfml-extractor.ts`: `extractTagBased` `walkProgram`/`extractComponent`/`extractFunctionTag`/`tagAttr` | **PORT** | `visit_cfml_node` tag walk: `cf_component_open_tag`→Class (name attr/file, `extends`/`implements` refs, following-sibling body via `cfml_consumed_until`), `cf_function_tag`→Method/Function |
| `cfscript.ts`: `getVisibility`/`getSignature`/`extractImport`/`classifyClassNode` | **PORT** | `CfmlSpec` overrides (visibility from `access_type`, signature from `parameters`, imports, interface-vs-class) |
| `cfml-extractor.ts`: `delegateScriptTag` (`<cfscript>` body re-parse) | **DEFER** | needs a 2nd in-tree parse the one-spec-one-grammar engine lacks |
| `cfml-extractor.ts`: `delegateQueryTag` / `cfquery.ts` (`LANGUAGE_CFQUERY`) | **DEFER** | cfquery SQL-body extraction — same 2nd-parse limitation |
| CFML framework resolver (#1152/#1154/#1155: dotted/relative inheritance, receiver-type inference) | **DEFER** | no 2nd `FrameworkResolver`; port keeps its single `GodotResolver` |
| `__tests__/extraction.test.ts` (+308) | **DEFER** | re-implemented as Rust unit + golden tests |

Golden impact: `.schema` byte-stable (`language` is a stored TEXT VALUE, not DDL —
`schema_parity` green, `colby.schema.sql` byte-identical); the eleven existing
goldens (`cpp`/`godot`/`ruby`/`mini`/`metal`/`cuda`/`arkts`/`solidity`/`nix`/`terraform`/`erlang`)
byte-neutral (none holds a `.cfc`/`.cfm`/`.cfs` file, no regen); one NEW `cfml`
golden (`reference/golden/cfml/`, corpus `crates/codegraph-bench/fixtures/cfml/`
— script `Base.cfc`, tag `Widget.cfm`, bare-script `Gadget.cfs`) carries the only
`"language":"cfml"` string. Both `extends Base` refs RESOLVE to `Base.cfc` as
EDGES; `Gadget.doThing`'s `helper()` call is the sole unresolved `refs.json` row.
The DEFERRED `<cfscript>`-in-tag / cfquery / framework-resolver edges are never
emitted. Extraction-tier add matching the port's other 28 grammar-backed Tier-1
languages (same discipline as ArkTS H1 / Solidity H2 / Nix H3 / Terraform H4 /
Erlang H5).

Tracked colby parity stays `1.2.0` (advances to `1.4.1` only once the full
`1.2.0..1.4.1` PORT/DEFER subset lands — this is one item of that subset).

### 2026-07-16 — LANDED DEFER item H5: Erlang (`.erl`/`.hrl`, #1165 `6511722`) via a dedicated `tree-sitter-erlang` grammar — the EXTRACTION SLICE only (behaviour/gen_server/spawn-MFA framework bridges deferred)

Landed DEFER item H5 — the **extraction slice ONLY** of the upstream `6511722`
("feat(extraction): add Erlang language support with OTP behaviour/gen_server
bridging (#1165)"). Erlang is a NEW `Language::Erlang` variant backed by a NEW
grammar crate (`tree-sitter-erlang = "0.19.0"`, crates.io, WhatsApp/ELP grammar;
`LanguageFn` ABI — no vendored grammar). Erlang is form-based (a function's name
lives on its `function_clause`, the grammar emits one `fun_decl` per clause,
`record_decl` carries fields as direct children, `-spec`/`-callback`/type bodies
parse as `call` nodes), so `ERLANG_SPEC` has all-empty C-family type-sets (only
`package_types`/`import_types` wired, as upstream) and the extraction is driven
entirely by a `Language::Erlang`-guarded `visit_erlang_node` walker extension.

| Upstream hunk | Disposition | Notes |
| --- | --- | --- |
| `types.ts`: `'erlang'` in `LANGUAGES` | **PORT** | new `Language::Erlang` variant; `Language::ALL` 40→41, `LANGUAGE_STRINGS` 40→41 in lockstep |
| `grammars.ts`: `.erl`/`.hrl` EXTENSION_MAP + `Erlang` display | **PORT** | `"erl" \| "hrl" => Language::Erlang` in `builtin_language_for_ext` |
| `erlang.ts` `erlangExtractor` config (`fun_decl`/`record_decl`/`type_alias`/`opaque`/`import_attribute`/`pp_include(_lib)`, `packageTypes: module_attribute`, name/body/params fields) | **PORT** | `ERLANG_SPEC` wires `package_types`+`import_types`; the C-family type-sets stay empty (form-based) |
| `erlang.ts` `handleFunDecl` clause-merge dedup | **PORT** | `visit_erlang_fun_decl` tracks `(last_fn_name, last_fn_id)`; a same-name continuation `fun_decl` attaches to the existing node |
| `erlang.ts` `handleRecordDecl` (struct + direct-child fields) | **PORT** | `visit_erlang_record_decl` |
| `erlang.ts` `handleTypeAlias`/`handlePpDefine` | **PORT** | TypeAlias / Constant, type-position `call` children NOT descended |
| `erlang.ts` `spec`/`callback` type-position guard | **PORT** | both consumed without descent — `-spec f(integer())->integer().` mints no `integer` call ref |
| `tree-sitter.ts` erlang `extractCall`: local `call`→calls, remote `mod:f`→`mod::f`, `?MODULE:f`→bare | **PORT** | `erlang_call_ref_name` (reads module qualifier from the PARENT `remote` node) |
| `tree-sitter.ts` `internal_fun`/`external_fun`→references, record-expr forms→references | **PORT** | function VALUES + record USAGES are `References`, not `Calls` |
| `erlang.ts` `handleBehaviour` (`-behaviour(x)`→implements) | **DEFER** | non-Godot framework resolution; the port has one concrete `FrameworkResolver` (`GodotResolver`) |
| `tree-sitter.ts` gen_server `call/cast(?MODULE\|?SERVER)`→`handle_call`/`handle_cast` (`resolveErlangGenServerTarget`) | **DEFER** | framework bridge |
| `tree-sitter.ts` spawn/apply/proc_lib/timer/rpc MFA-argument callee lift (`ERLANG_MFA_CALLS`) | **DEFER** | framework bridge |
| `tree-sitter.ts` `macro_call_expr` use-site→`-define` constant linking + `ERLANG_PREDEFINED_MACROS` | **DEFER** | macro use-site call chain; the `-define` Constant symbol is still emitted |
| `erlang.ts` `handleAppResourceTuple` (`.app`/`.app.src` `{application,...}` wiring) | **DEFER** | framework/resource resolution |
| `__tests__/*.test.ts` (resolver + extraction) | **DEFER** | re-implemented as Rust unit + golden tests |

Golden impact: `.schema` byte-stable (`language` is a stored TEXT VALUE, not DDL —
`schema_parity` green, `colby.schema.sql` byte-identical); the ten existing
goldens (`cpp`/`godot`/`ruby`/`mini`/`metal`/`cuda`/`arkts`/`solidity`/`nix`/`terraform`)
byte-neutral (none holds a `.erl`/`.hrl` file, no regen); one NEW `erlang` golden
(`reference/golden/erlang/`, corpus `crates/codegraph-bench/fixtures/erlang/m.erl`)
carries the only `"language":"erlang"` string. Its local `g()` self-call and the
`foo.hrl` include resolve as EDGES; the remote `other::h` (the `other` module is
absent from the fixture) is the sole unresolved `refs.json` row; the DEFERRED
behaviour/gen_server/spawn-MFA/`.app` edges are never emitted. This is an
extraction-tier add matching the port's other 27 grammar-backed Tier-1 languages
(same disposition as ArkTS H1 / Nix H3 / Terraform H4 deferred bridges).

Tracked colby parity stays `1.2.0` (advances to `1.4.1` only once the full
`1.2.0..1.4.1` PORT/DEFER subset lands — this is one item of that subset).

### 2026-07-15 — LANDED DEFER item H4: Terraform/HCL (`.tf`/`.tfvars`/`.tofu`, #1173 `6c24f4b`) via a dedicated `tree-sitter-hcl` grammar — the EXTRACTION SLICE only (module-boundary framework resolver deferred)

Landed DEFER item H4 — the **extraction slice ONLY** of the upstream `6c24f4b`
("feat(extraction): add Terraform/OpenTofu language support with module-boundary
bridging (#83, #310, #648 — carries #706) (#1173)"). Terraform is a NEW
`Language::Terraform` variant backed by a NEW grammar crate
(`tree-sitter-hcl = "1.1.0"`, crates.io, Apache-2.0; `LanguageFn` ABI — no
vendored `tree-sitter-terraform.wasm`). HCL is intentionally generic — every
top-level construct is a `block` distinguished only by its first `identifier`
child — so there are no C-family type-set node kinds; `TERRAFORM_SPEC` has
all-empty type-sets (faithful to upstream's empty `terraformExtractor` config) and
the extraction is driven entirely by a `Language::Terraform`-guarded
`visit_terraform_node` walker extension (the same custom-visitor pattern as
`visit_nix_node`). Per-item disposition:

| upstream (`6c24f4b`)                                                                                                              | disposition | notes                                                                                                                                              |
| --------------------------------------------------------------------------------------------------------------------------------- | ----------- | -------------------------------------------------------------------------------------------------------------------------------------------------- |
| `types.ts`: `'terraform'` in `LANGUAGES`                                                                                          | **PORT**    | new `Language::Terraform` variant; `Language::ALL` 39→40, `LANGUAGE_STRINGS` 39→40 in lockstep                                                      |
| `grammars.ts`: `.tf`/`.tfvars`/`.tofu` EXTENSION_MAP + `Terraform` display                                                        | **PORT**    | `"tf" \| "tfvars" \| "tofu" => Language::Terraform` in `builtin_language_for_ext`                                                                   |
| `grammars.ts`: vendored `tree-sitter-terraform.wasm` ABI-15 branch                                                                | **N/A**     | port pins `tree-sitter-hcl = "1.1.0"` from crates.io — no vendored wasm                                                                             |
| `languages/index.ts`: register `terraformExtractor`                                                                               | **PORT**    | `TERRAFORM_SPEC` (empty type-sets) + `spec_for_language` arm + `parse_language` (`queries.rs`)                                                      |
| `terraform.ts` `visitNode`: block-type dispatch resource/data→class, module→module, variable/output→variable, provider→namespace, locals→constant; plain traversal refs | **PORT**    | `visit_terraform_node` + `visit_terraform_locals` + `emit_terraform_references_in_body` + the pure `pub(crate)` AST helpers in `lang/terraform.rs`  |
| `terraform.ts` `emitModuleWiring`: `module.M:file`/`:var.X`/`:output.X` `:`-scoped refs                                            | **DEFER**   | feeds the deferred `TerraformResolver`; a `module` block still emits its Module symbol + plain body refs                                            |
| `terraform.ts` `.tfvars` top-level-assignment `var.X` ref                                                                         | **DEFER**   | feeds the deferred `.tfvars` ancestor-walk; `.tfvars` files still index as `Language::Terraform` file nodes                                          |
| `terraform.ts` `qualifyReference` `module.M:output.<out>` scoped half                                                             | **DEFER**   | plain `module.M` PORTED; the `:output` scoped half feeds the deferred resolver                                                                      |
| `resolution/frameworks/terraform.ts` (+195): `TerraformResolver` (directory-scoped resolution, `:`-scoped bridge, `.tfvars` walk)  | **DEFER**   | the port has exactly one concrete `FrameworkResolver` (`GodotResolver`); a second is out of scope for the extraction-tier program                  |
| `resolution/frameworks/index.ts` (+3): register `terraformResolver`                                                               | **DEFER**   | nothing to register                                                                                                                                |
| `resolution/index.ts` (+6): terraform directory-scoping gate                                                                      | **DEFER**   | resolution-tier gate                                                                                                                                |
| `__tests__/frameworks-integration.test.ts` (+131), `__tests__/extraction.test.ts` (+290)                                          | **DEFER**   | resolver tests / re-implemented as Rust unit + golden tests                                                                                          |

Golden impact: `.schema` byte-stable (`language` is a stored TEXT VALUE, not DDL —
`schema_parity` green, `colby.schema.sql` byte-identical); the nine existing
goldens (`cpp`/`godot`/`ruby`/`mini`/`metal`/`cuda`/`arkts`/`solidity`/`nix`)
byte-neutral (none holds a `.tf`/`.tfvars`/`.tofu` file, no regen); one NEW
`terraform` golden (`reference/golden/terraform/`, corpus
`crates/codegraph-bench/fixtures/terraform/main.tf`) carries the only
`"language":"terraform"` string in the corpus. Its plain traversal refs with a
unique same-file target resolve via the existing generic qualified-name matcher
(`var.region` ×3 → the variable, `aws_s3_bucket.b` → the resource, `module.vpc` →
the module — all EDGES), leaving the undeclared `aws_kms_key.logs` as the sole
unresolved `refs.json` row; the DEFERRED `emitModuleWiring` `:`-scoped refs and
`.tfvars` var ref are never emitted. This is an extraction-tier add matching the
port's other 26 grammar-backed Tier-1 languages (same disposition as ArkTS H1's
deferred ArkUI bridges + Nix H3's module-system synthesizer).

Tracked colby parity stays `1.2.0` (advances to `1.4.1` only once the full
`1.2.0..1.4.1` PORT/DEFER subset lands — this is one item of that subset).

### 2026-07-15 — LANDED DEFER item H3: Nix (`.nix`, #1190 `7f32513`) via a dedicated `tree-sitter-nix` grammar — the EXTRACTION SLICE only (module-system bridges deferred)

Landed DEFER item H3 — the **extraction slice ONLY** of the upstream `7f32513`
("feat(extraction): add Nix language support with module-system option wiring").
Nix is a NEW `Language::Nix` variant backed by a NEW grammar crate
(`tree-sitter-nix = "0.3.0"`, crates.io, MIT; `LanguageFn` ABI — no vendored
wasm). Because Nix is an expression language with no C-family
`class`/`struct`/`method`/`enum` node kinds, `NIX_SPEC` has all-empty type-sets
(faithful to upstream's empty `nixExtractor` config) and the extraction is driven
entirely by a `Language::Nix`-guarded `visit_nix_node` walker extension (the same
custom-visitor pattern as `visit_gdscript_node`). Per-item disposition:

| upstream (`7f32513`)                                                                                          | disposition | notes                                                                                                            |
| ------------------------------------------------------------------------------------------------------------- | ----------- | ---------------------------------------------------------------------------------------------------------------- |
| `types.ts`: `'nix'` in `LANGUAGES` (after `'solidity'`)                                                       | **PORT**    | new `Language::Nix` variant; `Language::ALL` 38→39, `LANGUAGE_STRINGS` 38→39 in lockstep                        |
| `grammars.ts`: `'.nix': 'nix'` EXTENSION_MAP + `Nix` display                                                  | **PORT**    | `"nix" => Language::Nix` in `builtin_language_for_ext`                                                            |
| `languages/index.ts`: register `nixExtractor`                                                                 | **PORT**    | `NIX_SPEC` (empty type-sets) + `spec_for_language` arm + `parse_language` (`queries.rs`)                          |
| `nix.ts` `visitNode`: `binding`→function\|variable, curried lambda signature, `inherit`, `apply`→calls/imports, `import`/`callPackage`/`imports`-list paths | **PORT**    | `visit_nix_node` + `emit_nix_file_import` + the pure `pub(crate)` AST helpers in `lang/nix.rs`                    |
| `resolution/callback-synthesizer.ts` (+178)                                                                   | **DEFER**   | the port has no callback-synthesis subsystem                                                                     |
| `resolution/index.ts` (+31): lexical-scope resolution gates                                                   | **DEFER**   | Nix `let`/`with`/`rec` scope-aware resolution — resolution tier                                                 |
| `resolution/import-resolver.ts` (+34): module-list wiring                                                     | **DEFER**   | binds `imports`/`modules` path refs; the EXTRACTION emits them, the RESOLVER wiring is deferred                  |
| `db/queries.ts` (+15) `getNodesByNamePrefix` + `mcp/tools.ts` (+31): option-path lookup                       | **DEFER**   | query surface feeding the deferred option-path synthesizer                                                       |
| `src/index.ts` (+5): module-lists glue; `__tests__/nix-option-synthesizer.test.ts`                            | **DEFER**   | synthesizer glue + its tests                                                                                      |

Golden impact: `.schema` byte-stable (`language` is a stored TEXT VALUE, not DDL —
`schema_parity` green, `colby.schema.sql` byte-identical); the eight existing
goldens (`cpp`/`godot`/`ruby`/`mini`/`metal`/`cuda`/`arkts`/`solidity`)
byte-neutral (none holds a `.nix` file, no regen); one NEW `nix` golden
(`reference/golden/nix/`, corpus `crates/codegraph-bench/fixtures/nix/`) carries
the only `"language":"nix"` string in the corpus. Its `imports`/`callPackage`
path refs resolve in-corpus (the referenced `.nix` files exist), so `refs.json`
retains only the three unresolved `Calls` refs — the DEFERRED module-system
synthesizer / import-resolver wiring binds nothing new. This is an extraction-tier
add matching the port's other 25 grammar-backed Tier-1 languages (same disposition
as ArkTS H1's deferred ArkUI bridges).

Tracked colby parity stays `1.2.0` (advances to `1.4.1` only once the full
`1.2.0..1.4.1` PORT/DEFER subset lands — this is one item of that subset).

### 2026-07-15 — LANDED DEFER item H2: Solidity (`.sol`, #1170 `1441933`) via a dedicated `tree-sitter-solidity` grammar — the WHOLE commit (all extraction; nothing deferred)

Landed DEFER item H2 — the FULL upstream `1441933` ("feat(extraction): add
Solidity language support (.sol)"). Unlike H1 (ArkTS, which deferred a
callback-synthesizer slice), the whole Solidity commit is EXTRACTION — there is
no bundled framework-resolution / runtime-dispatch layer, so **nothing is
deferred for H2**. Solidity is a NEW `Language::Solidity` variant backed by a NEW
grammar crate (`tree-sitter-solidity = "1.2.13"`, crates.io, MIT; `LanguageFn`
ABI — no vendored wasm). Per-item disposition:

| upstream (`1441933`)                                                                                             | disposition           | notes                                                                                              |
| ---------------------------------------------------------------------------------------------------------------- | --------------------- | -------------------------------------------------------------------------------------------------- |
| `types.ts`: `'solidity'` in `LANGUAGES`                                                                          | **PORT**              | new `Language::Solidity` variant; `Language::ALL` 37→38, `LANGUAGE_STRINGS` 37→38 in lockstep      |
| `grammars.ts`: `'.sol': 'solidity'` EXTENSION_MAP                                                                | **PORT**              | `"sol" => Language::Solidity` in `builtin_language_for_ext`                                        |
| `languages/index.ts`: register `solidityExtractor`                                                               | **PORT**              | `SOLIDITY_SPEC` + `spec_for_language` arm + `parse_language` (`queries.rs`)                        |
| `solidity.ts`: contract/library/interface/struct/enum node-kind sets                                             | **PORT**              | contract/library → Class, interface → Interface, struct → Struct, enum → Enum (generic dispatch)   |
| `solidity.ts`: synthetic ctor/fallback/receive names (`resolveName`)                                             | **PORT**              | `SOLIDITY_SPEC::resolve_name`                                                                      |
| `solidity.ts`: `getSignature` (walk direct `parameter`/`return_type_definition`/`visibility`/`state_mutability`) | **PORT**              | params are direct children, not a `parameters` field                                               |
| `solidity.ts`: `visitNode` inheritance (`inheritance_specifier`)                                                 | **PORT**              | walker D3 (`user_defined_type` ancestor → Extends; resolver promotes to Implements for interfaces) |
| `solidity.ts`: `visitNode` state-var/struct-member/event/error → field                                           | **PORT**              | walker D5 direct-`name` field fallback (+ D10 for file-level event/error)                          |
| `solidity.ts`: `visitNode` `enum_value`                                                                          | **PORT**              | walker D6 bare-text `enum_value` → EnumMember                                                      |
| `solidity.ts`: file-level `constant_variable_declaration`                                                        | **PORT**              | walker D8 Solidity arm in `extract_variable` → Constant                                            |
| `solidity.ts`: `extractImport` (source string)                                                                   | **PORT**              | `SOLIDITY_SPEC::extract_import`                                                                    |
| `tree-sitter.ts`: `extractDecoratorsFor` `modifier_invocation` → `calls`                                         | **PORT**              | walker D7 header `modifier_invocation` → Calls (NOT Decorates)                                     |
| `is`→`implements` reclassification + import resolution                                                           | **EXISTING RESOLVER** | served by `resolver.rs:1231-1247` + name matcher + import resolver — zero new resolve-tier code    |

Golden impact: `.schema` byte-stable (`language` is a stored TEXT VALUE, not DDL —
`schema_parity` green, `colby.schema.sql` byte-identical); the seven existing
goldens (`cpp`/`godot`/`ruby`/`mini`/`metal`/`cuda`/`arkts`) byte-neutral (none
holds a `.sol` file, no regen); one NEW `solidity` golden
(`reference/golden/solidity/`, corpus `crates/codegraph-bench/fixtures/solidity/`)
carries the only `"language":"solidity"` string in the corpus. Being fully
self-contained, its `refs.json` is empty and `edges.json` holds the resolved
`Implements` (`Token → IERC20`) + `Calls` (`transfer → onlyOwner`,
`transfer → Transfer`) edges. This is an extraction-tier add matching the port's
other 24 grammar-backed Tier-1 languages.

Tracked colby parity stays `1.2.0` (advances to `1.4.1` only once the full
`1.2.0..1.4.1` PORT/DEFER subset lands — this is one item of that subset).

### 2026-07-15 — LANDED DEFER item H1: ArkTS (`.ets`, extraction slice of #1186 `9915221`) via a dedicated `tree-sitter-arkts` grammar

Landed DEFER item H1 — the **extraction slice ONLY** of the upstream ArkTS
(HarmonyOS / OpenHarmony `.ets`) support. Unlike Metal/CUDA (item G), ArkTS is a
NEW `Language::ArkTs` variant backed by a NEW grammar crate
(`tree-sitter-arkts = "0.2.0"`, a TypeScript-superset fork that parses the ArkUI
`@Component struct` syntax `tree-sitter-typescript` cannot). Per-item disposition:

| upstream (`9915221`)                                                            | disposition | notes                                                                                              |
| ------------------------------------------------------------------------------- | ----------- | -------------------------------------------------------------------------------------------------- |
| `types.ts`: `'arkts'` in `LANGUAGES`                                            | **PORT**    | new `Language::ArkTs` variant; `Language::ALL` 36→37, `LANGUAGE_STRINGS` 36→37 in lockstep         |
| `grammars.ts`: `'.ets': 'arkts'` EXTENSION_MAP                                  | **PORT**    | `"ets" => Language::ArkTs` in `builtin_language_for_ext`; plain `.ts` stays TypeScript             |
| `languages/index.ts`: register `arktsExtractor`                                 | **PORT**    | `ARKTS_SPEC` + `spec_for_language` arm + `parse_language` (`queries.rs`)                           |
| `arkts.ts`: `structTypes: ['struct_declaration']`                               | **PORT**    | `@Component struct` → `NodeKind::Struct` via the existing `extract_struct` path (no walker change) |
| `arkts.ts`: `callTypes` — the `'call_expression'` element                       | **PORT**    | `call_types = ["call_expression"]`                                                                 |
| `arkts.ts`: `callTypes` — `arkui_component_expression`/`leading_dot_expression` | **DEFER**   | ArkUI component-instantiation / attribute-chain dispatch                                           |
| `arkts.ts`: `extractModifiers`/`collectDecoratorNames` decorator hook           | **DEFER**   | feeds the deferred state→build() synthesizer; `extract_modifiers` left at trait default            |
| `tree-sitter.ts`: arkts `extractCall` branch (attribute chains, `.onXxx`)       | **DEFER**   | ArkUI resolution heuristics                                                                        |
| state→build() re-render, emitter emit→subscriber, router→`@Entry` bridges       | **DEFER**   | callback synthesizer the port lacks                                                                |
| ohpm `oh-package.json5` workspace-package import resolution                     | **DEFER**   | import-resolver feature                                                                            |
| `$r`/`$rawfile` intrinsics, web-family/value-ref/re-export gates                | **DEFER**   | resolution-side gates                                                                              |
| `index_state` / index-completeness guard                                        | **DEFER**   | unrelated subsystem                                                                                |

Golden impact: `.schema` byte-stable (`language` is a stored TEXT VALUE, not DDL —
`schema_parity` green, `colby.schema.sql` byte-identical); the six existing
goldens (`cpp`/`godot`/`ruby`/`mini`/`metal`/`cuda`) byte-neutral (none holds a
`.ets` file, no regen); one NEW `arkts` golden
(`reference/golden/arkts/component.ets`) carries the only `"language":"arkts"`
string in the corpus. Rationale for the DEFER slice: the port has no
callback-synthesizer subsystem and treats every non-Godot framework's
runtime-dispatch layer as out of scope (consistent with Godot being the ONE
concrete `FrameworkResolver`). This is an extraction-tier add matching the port's
25 other grammar-backed languages.

Tracked colby parity stays `1.2.0` (advances to `1.4.1` only once the full
`1.2.0..1.4.1` PORT/DEFER subset lands — this is one item of that subset).

### 2026-07-14 — LANDED DEFER item G: Metal (`.metal`, #1121 `cc89146`) + CUDA (`.cu`/`.cuh`, CUDA-lang parts of #1172 `e1a8d88`) via the existing C++ grammar

Landed DEFER item G — the two cheapest deferred languages from the
`1.2.0..1.4.1` subset. Both ride the ALREADY-PRESENT `tree-sitter-cpp` grammar
(no new grammar crate) and map to `Language::Cpp` (**no new `Language` variant**,
so `.schema` + `Language::ALL` len 36 are byte-stable). Per-item disposition:

| upstream                                                                                       | what it is                                                                                          | disposition                                                                   | golden impact                                                     |
| ---------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------- | ----------------------------------------------------------------- |
| #1121 `cc89146` `.metal`→cpp map                                                               | Metal Shading Language extension mapping                                                            | **PORT** (`engine.rs` `builtin_language_for_ext`)                             | NEUTRAL for existing fixtures; NEW `metal` fixture                |
| #1121 `cc89146` `blankMetalAttributes`                                                         | offset-preserving `.metal`-gated `[[attribute]]` blank (prevents spurious `extends`)                | **PORT** (`lang/cpp.rs` `blank_metal_attributes`)                             | NEUTRAL (gate proven: `[[nodiscard]]` in `.cpp` byte-identical)   |
| #1172 `e1a8d88` `.cu`/`.cuh`→cpp map                                                           | CUDA extension mapping                                                                              | **PORT** (`engine.rs`)                                                        | NEUTRAL for existing fixtures; NEW `cuda` fixture                 |
| #1172 `e1a8d88` `blankCudaConstructs`                                                          | specifier + `__launch_bounds__` + brace-balanced `<<<…>>>` launch blank (offset-preserving)         | **PORT** (`lang/cpp.rs` `blank_cuda_constructs`)                              | NEUTRAL (content/ext-gated; no CUDA markers in existing fixtures) |
| #1172 `e1a8d88` `looksLikeCudaSource`                                                          | strong content markers (`__global__`/`__device__`/`__constant__`/`cudaStream_t`)                    | **PORT** (`lang/cpp.rs` `looks_like_cuda_source`)                             | NEUTRAL                                                           |
| #1172 `e1a8d88` `preParseCSource`                                                              | C-detected `.h` headers get the content-gated CUDA blank                                            | **PORT** (`lang/c.rs` `CSpec::pre_parse`)                                     | NEUTRAL                                                           |
| #1172 `e1a8d88` `recoverCppMacroDefinedName`                                                   | name-in-first-arg macro-kernel recovery (`DEFINE_FLASH_FORWARD_KERNEL(name, …)`; gtest/pybind bail) | **PORT** (`lang/cpp.rs` + `CppSpec::resolve_name`)                            | NEUTRAL (narrow gate; NEW `cuda` fixture guards it)               |
| #1172 `e1a8d88` namespace-prefix + template-arg call strip                                     | (Release D Items 1+2)                                                                               | **EXCLUDE — already landed in Release D**                                     | n/a                                                               |
| #1172 `e1a8d88` `cppLocalFnPtrs` local-fn-ptr launch dispatch (`auto k = &fn<…>; k<<<…>>>(…)`) | narrow real-world pattern, per-body binding map                                                     | **DEFERRED within G** (recorded gap; primary launch edges resolve without it) | n/a                                                               |

**Enabling change:** threaded `file_path: &str` into the `LanguageSpec::pre_parse`
trait method (was path-less) — the faithful analogue of upstream's optional
`filePath` param, needed for the Metal `.metal` gate. Default body ignores the
path; `CsharpSpec` gains an unused `_file_path`, `CppSpec`/`CSpec` use it.

**New golden fixtures:** `reference/golden/metal/` (`shader.metal`) and
`reference/golden/cuda/` (`kernel.cu`), wired into `equivalence.rs` mirroring the
`cpp` pair. The `cpp`/`godot`/`ruby`/`mini` goldens are byte-identical (no regen).
See `docs/equivalence.md` "Metal fixture" / "CUDA fixture" for the regen recipe.

Tracked parity STILL `1.2.0` — advances to `1.4.1` only in the final ledger step
once ALL PORT/DEFER items land.

### 2026-07-14 — LANDED DEFER item F: prompt-hook confidence-tiered gate (#1126 + #1138 + #1136 mechanics; telemetry EXCLUDED; golden-neutral)

Landed DEFER item F — the prompt-hook **gate** improvements from colby
`1.2.0..1.4.1` — turning `codegraph prompt-hook` from a bare unconditional
`codegraph_explore` forwarder into a three-tier confidence gate. All telemetry is
EXCLUDED by maintainer decision (this port has no tracking pipeline and this
change introduces none). Per-item disposition (each cited to the upstream diff):

| upstream                                                  | what it is                                                                          | disposition                                                                                                                  | golden impact                                                 |
| --------------------------------------------------------- | ----------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------- |
| #1126 `317e7f4`                                           | multilingual structural-keyword gate (WORDS + STEMS + UNSEGMENTED, Unicode bounds)  | **PORT** (`structural_gate.rs`)                                                                                              | NEUTRAL (pure gate logic in the CLI path)                     |
| #1138 `713ab7a`                                           | right-bound `call`/`trace`/`affect`/`connect` stems (callus/Connecticut don't fire) | **PORT** (folded into `structural_gate.rs`)                                                                                  | NEUTRAL                                                       |
| #1136 `e699ee9` mechanics                                 | confidence-tiered injection (HIGH full-explore / MEDIUM pointer / silent); tokens   | **PORT-minus-telemetry**                                                                                                     | NEUTRAL (MEDIUM tier derived at query time — see below)       |
| #1136 `name_segment_vocab` table + schema v7 + write path | index-time materialized vocab                                                       | **N-A (design-substituted)** — replaced by query-time derivation from `distinct_non_file_node_names`; NO table, NO migration | NEUTRAL by substitution (a table would break `schema_parity`) |
| #1136 gate telemetry / #be55b93                           | anonymous gate-outcome usage counters                                               | **EXCLUDE-telemetry**                                                                                                        | n/a (not ported)                                              |
| #35611b9 #1144                                            | skip file/import-only names as surfaced symbols                                     | **PORT** (`isSegmentableKind` gate in `distinct_non_file_node_names` + representative pick)                                  | NEUTRAL                                                       |
| #35611b9 #1145                                            | English-plural variant folding correctness (`segment_lookup_variants`)              | **PORT** (`segments.rs`)                                                                                                     | NEUTRAL                                                       |
| #35611b9 #1146                                            | co-occurrence variant folding (a plural pair of one word ≠ a two-word match)        | **PORT** (in-Rust word fold in `get_segment_matches`)                                                                        | NEUTRAL                                                       |
| #35611b9 #1141/#1142                                      | updateNode vocab write / heal-if-empty                                              | **N-A** — no write-path vocab in the query-time design                                                                       | NEUTRAL                                                       |

**What landed (all in `crates/codegraph-cli`, plus one read-only store query):**
`structural_gate.rs` (the multilingual WORDS/STEMS/UNSEGMENTED term lists copied
verbatim from `directory.ts`, matched with lookaround-free capture-class
boundaries since Rust `regex` has no lookbehind; `has_structural_keyword`;
`extract_code_tokens`), `segments.rs` (`split_identifier_segments`,
`normalize_prose_word`, `extract_prose_candidates` + full `ENGLISH_PROSE_STOPWORDS`,
`segment_lookup_variants`), `segment_match.rs` (`get_segment_matches` + the
`SegmentMatch` struct — Tier-A co-occurrence + Tier-B rare-word, ported from
`index.ts`), and `distinct_non_file_node_names` in `codegraph-store` (the
golden-neutral query-time substitution for the index-time vocab table).
`cmd_prompt_hook` now parses the Claude `{prompt,cwd}` JSON payload (raw-string
fallback preserved), honors the `CODEGRAPH_NO_PROMPT_HOOK`/`CODEGRAPH_PROMPT_HOOK`
kill-switch, and runs the HIGH → MEDIUM → silent gate.

**Telemetry is EXCLUDED in full** — no counter, no `gate()` recording, no
`DO_NOT_TRACK` surface, nothing that phones home. The **schema version 7 is unchanged**:
NO `name_segment_vocab` table and NO migration were added — the
MEDIUM tier is derived at query time from existing node names, so
`reference/golden/colby.schema.sql` and all golden fixtures stay byte-identical
(`schema_parity` + `cargo test -p codegraph-bench` green, NO regen). No new
AI/vector/LLM crate (guardrail clean); the two added deps (`regex`,
`unicode-normalization`) are plain-text crates.

**Outcome:** DEFER-F is CLOSED. This is a golden-NEUTRAL, telemetry-free `feat:`
release. Tracked parity advances toward `1.4.1` for the prompt-hook gate surface;
the segment-vocab table remains intentionally N-A by query-time substitution.

### 2026-07-14 — LANDED DEFER item E: #1212 (`a3f9008`) bounded-memory resolution tail (2 PORTs; golden-neutral)

Re-evaluated DEFER item E — `a3f9008` _"bounded-memory yielding pipeline tail +
daemon session fixes (#1212) (#1226)"_ — after a momus review. #1212 is MOSTLY
N/A (its TS event-loop yields and OOM'd synthesizers do not exist in this port),
but it has a REAL, golden-neutral Rust port. 7-part classification (each cited
against the current tree):

| #   | #1212 sub-part                                                  | verdict                                                                            | cited Rust evidence + one-line rationale                                                                                                                                                                                                                                                                                                                                                                                                               |
| --- | --------------------------------------------------------------- | ---------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| 1   | event-loop yield points in 31 synthesis passes                  | **N/A (TS-only)**                                                                  | Rust resolution is rayon data-parallel (`resolver.rs` `resolve_chunk_parallel` → `.par_iter().map().collect()` over the `Sync` snapshot), not a JS event loop; no in-process liveness watchdog a synchronous span blocks. No analogue to `await yieldPoint()`.                                                                                                                                                                                         |
| 2   | whole-graph snapshot OOM — kotlin `getAllNodes()` 2M-node array | **PORT (reachable + streamable)**                                                  | `SnapshotResolutionContext::from_store` (`snapshot_context.rs:92-174`) does `store.all_nodes()` (`:94`) then materializes every node across six whole-graph maps + `build_edge_adjacency` (`:347-363`) reads `all_nodes()` again — O(graph)×copies at kernel scale. `StoreResolutionContext` (`context.rs:28-63`) already gives byte-equivalent ordered lookups over bounded LRUs, so a large-graph fallback bounds memory to batch + LRU. **LANDED.** |
| 3   | kotlin expect/actual SQL-side filter                            | **N/A (pass absent)**                                                              | No kotlin expect/actual synthesizer exists in `codegraph-resolve`.                                                                                                                                                                                                                                                                                                                                                                                     |
| 4   | c-fnptr LRU-bounded caches                                      | **N/A (pass absent)**                                                              | No C function-pointer dispatch synthesizer exists (`#932` is DEFER).                                                                                                                                                                                                                                                                                                                                                                                   |
| 5   | spring reads each `.java` once, not twice                       | **N/A (pass absent)**                                                              | Only per-ref Spring DI receiver-typing exists (`name_matcher.rs`), not a whole-repo `publishEvent` event→listener synthesizer.                                                                                                                                                                                                                                                                                                                         |
| 6   | `runMaintenance` off-thread + post-index WAL checkpoint         | **ALREADY-HAVE (valve) + PORT (extend to resolution loop) + N/A (worker offload)** | WAL valve landed R-A/#1231 (`queries.rs` `checkpoint_wal_if_over`), but was called ONLY in spill-replay (`main.rs:3525`/`:3536`), NOT the batched-resolution write loop. **LANDED:** the valve now also fires after each resolution-batch write. The worker-thread offload is N/A (no main-thread heartbeat).                                                                                                                                          |
| 7   | daemon socket-handoff race + `pool.ready` gate                  | **ALREADY-HAVE / N/A**                                                             | The active daemon path (`session.rs` `serve_session_async`) reads the hello + all bytes from one long-lived buffered reader — no Node stream-mode discard. #1200/#1185 already landed R-A. `pool.ready` is a Node cold-start tweak, no analogue.                                                                                                                                                                                                       |

**LANDED PORTs (both golden-neutral, memory/IO only):**

1. **Large-graph streaming fallback** — `resolver.rs`
   `resolve_and_persist_batched_inner` (shared by the public wrappers): when node
   count `>= RESOLVE_STREAMING_NODE_THRESHOLD` (default `1_000_000`, override
   `CODEGRAPH_RESOLVE_STREAMING_THRESHOLD`), resolve each batch SERIALLY through a
   per-batch `StoreResolutionContext` over the live store instead of the
   `SnapshotResolutionContext` + rayon path. Prior-batch `implements`/`extends`
   edges are committed before the next batch reads them, so `get_supertypes` sees
   the same cross-batch growth `build_edge_adjacency` provides. Same rowid cursor,
   persistence order, deletion order, marker, and #750/#808 passes. The default
   threshold is high enough that normal repos ALWAYS keep the unchanged snapshot
   path (byte-identical output; every golden fixture exercises it).
2. **WAL valve in the resolution write loop** — the same env-gated
   `store.checkpoint_wal_if_over(wal_valve_bytes)` (TRUNCATE-only, row-neutral)
   now fires after each resolution-batch write, bounding WAL growth through the
   resolution tail, not just spill-replay. `CODEGRAPH_NO_WAL_DEFER` /
   `CODEGRAPH_WAL_VALVE_MB` govern it exactly as before.

**Golden-verification bridge:** the dual-path equivalence test
`streaming_fallback_matches_snapshot_across_multiple_batches` (`resolver.rs`
tests) forces batch_size 1 (≥2 batches, asserted) with a cross-batch
`Sub extends Base` / `sub.ping()` case, runs BOTH paths on separate identical
stores, and asserts `nodes`/`edges`/`unresolved_refs` byte-identical — so the
snapshot path's golden verification transitively covers the fallback. A deliberate
fallback perturbation was confirmed to fail the assertion (teeth), then reverted.
`wal_valve_fires_during_resolution_batch_writes` asserts the valve fired DURING
resolution (telemetry counter) and that the resolved graph is byte-identical valve
on vs off. `cargo test -p codegraph-bench` passes with NO regen; goldens unchanged.

Tracked parity STILL `1.2.0` — advances to `1.4.1` only in the final ledger step
once every PORT item lands.

### 2026-07-14 — LANDED Release D: C++ namespace/template resolution + UE macro recovery + `.h` detection + Lua gate

Ports the C++ half of the `1.2.0..1.4.1` PORT subset plus the folded-in Lua
resolve fix. Tracked parity STILL `1.2.0` — it advances to `1.4.1` only in the
final ledger step once every PORT item lands. Five upstream items landed:

- **C++ namespace-block qualified names + `ns::fn()` resolution** (from
  `e1a8d88`, the CUDA commit): `codegraph-extract/walker.rs` gains a
  `namespace_prefix` stack pushed on `namespace_definition` (prefix-only, no
  namespace node — avoids the #1093 crowd-out) and seeded into
  `build_qualified_name`. `ns::fn()` calls resolve for free via the existing
  qualified-name matcher (no resolver change). C++17 `namespace a::b {` included;
  anonymous namespaces fall through to bare names.
- **C++ template-arg call linking `fn<T,256>()`** (from `e1a8d88`):
  `extract_call` strips template args on C++/C callees via the existing
  `strip_cpp_template_args` (the #1043 base-class normalization), excluding
  `operator<`/`operator<<`.
- **#1158 / `8e697a0` — UE in-body reflection-macro recovery**: `CppSpec` now
  overrides `pre_parse` with three offset-preserving byte-blanking passes
  (`blank_cpp_api_prefix_macros`, `blank_cpp_inline_annotation_macros`,
  `blank_cpp_annotation_macro_calls`), each `contains`-gated so macro-free C++ is
  byte-identical. The look-ahead boundaries upstream used are reimplemented in
  code (the `regex` crate has none).
- **#1159 / #1133 / `c049d9e` — `.h` C-vs-C++ detection**: `looks_like_cpp` /
  `looks_like_objc` sniff the 8 KB source prefix inside `extract_source` and
  reclassify a `.h` from C to C++/ObjC. The path-only `detect_language` and its
  watch/cli/resolve callers are UNCHANGED (they pass no source, so default-C
  holds — matching upstream).
- **#1124 / `e53968c` — Lua/Luau annotation self-match gate**: the shipped Rust
  pattern was a broken lookahead port (`(?!` is silently `.ok()`-dropped by the
  `regex` crate), so `obj:Method()` still self-matched. Fixed CODE-SIDE:
  `local_receiver_type_patterns_tagged` tags the annotation regex and
  `infer_local_receiver_type` rejects the capture via
  `lua_annotation_is_method_call` when a Lua call form (`(`/`"`/`'`/`[`/`{`) or a
  `[\w.]` continuation follows.

Two discoveries worth recording: (a) the namespace + template-arg-call code lives
in the CUDA commit `e1a8d88`, whose CUDA (`blankCudaConstructs`,
`looksLikeCudaSource`) and local-fn-ptr (`cppLocalFnPtrs`) slices were
DELIBERATELY EXCLUDED (they belong to a future CUDA release); (b) the pre-existing
Rust Lua pattern was a broken lookahead port, fixed with a code-side gate rather
than an (unsupported) regex look-ahead.

Golden: a DELIBERATE `cpp` fixture BUMP. The corpus gained `namespaced.cpp`,
`templated_call.cpp`, and `ue_actor.h`; the diff is exactly (i) `Tpl`/`Tpl::wrap`
→ `ns::Tpl`/`ns::Tpl::wrap` (node-ids stable — name is unqualified), (ii) the
`Q : ns::Tpl<int>` base migrating unresolved→resolved (`Extends` edge appears,
ref leaves `refs.json`), and (iii)-(iv) the three new files' additive
file/symbol/Contains records + the intended `ns::compute()` / `process<int>()` /
`UFoo`→`UObject` edges. `godot`/`ruby`/`mini` goldens byte-identical.

### 2026-07-10 — EVALUATION 1.2.0 → 1.4.1 (parity NOT yet advanced; PORT subset in progress)

Ran Workflow A's diff step against the live upstream delta,
`git diff v1.2.0..v1.4.1 -- src/` (76 files, +10965/−1209). The range is
dominated by 11 new language grammars and a prompt-hook feature suite — bulk
that doesn't map cleanly to this port — so the portable high-value subset out
of it is small. Two items from this range are already landed under other
entries: #1043 (C/C++ templated-base inheritance, `v0.27.0`) and #1064 (explore
change-surface rescue, `v0.28.0`) — both recorded above, not repeated here.
Tracked parity stays `1.2.0`; the table below is the chosen PORT set, in
progress across four releases (A/B/C/D), plus the ALREADY-HAVE / N-A / DEFER
dispositions for everything else in range.

**PORT (chosen, in progress)**

| upstream # / commit                                                                                                                      | title                                                                                                                                                                                          | Rust target                                                                                         | golden impact                | disposition                                                         |
| ---------------------------------------------------------------------------------------------------------------------------------------- | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------------- | ---------------------------- | ------------------------------------------------------------------- |
| #1220 / `70b1be6`                                                                                                                        | PHP `$this->dep->method()` resolves via property declared type                                                                                                                                 | `codegraph-resolve/name_matcher.rs` + codegraph-extract PHP field types                             | golden bump                  | PORT (Release C)                                                    |
| #1231 (WAL-valve half) / `a11a439`                                                                                                       | defer WAL checkpoint write-back during bulk index (`CODEGRAPH_NO_WAL_DEFER` / `CODEGRAPH_WAL_VALVE_MB`)                                                                                        | `codegraph-store/connection.rs`                                                                     | golden-neutral               | PORT (Release A)                                                    |
| #1187 / `4c15f84`                                                                                                                        | orphaned unresolved-ref sweep so an interrupted index heals on sync + partial-index status warning                                                                                             | `codegraph-watch/sync.rs`, CLI `status`, MCP `status`                                               | golden-neutral               | PORT (Release A)                                                    |
| #1200 / `356f5f7`                                                                                                                        | daemon inactivity backstop gated on client liveness                                                                                                                                            | `codegraph-daemon/lib.rs`                                                                           | golden-neutral               | PORT (Release A)                                                    |
| #1185 / `c9f8c0e`                                                                                                                        | reap server when launcher killed during startup + `CODEGRAPH_STARTUP_HANDSHAKE_TIMEOUT_MS` backstop                                                                                            | `codegraph-daemon/spawn.rs`                                                                         | golden-neutral               | PORT (Release A)                                                    |
| C++ namespace-block qualified names + `ns::fn()` resolution + template-arg `fn<T,256>()` call linking (part of 1.3.0, code in `e1a8d88`) | —                                                                                                                                                                                              | `codegraph-extract/walker.rs` (namespace prefix + template-call strip; `name_matcher.rs` unchanged) | golden bump (cpp fixture)    | **LANDED (Release D, 2026-07-14)**                                  |
| #1158 / #1159 / #1133 (`8e697a0`, `a9e8fa4`, `c049d9e`)                                                                                  | recover heavily-reflected Unreal Engine C++ classes (in-body reflection macros, member-level `*_API`, mid-line `UMETA`/`UPARAM`/`UE_DEPRECATED`, `.h` C-vs-C++ detection through export macro) | `codegraph-extract/lang/cpp.rs` (`pre_parse` blanking) + `engine.rs` (`.h` content sniff)           | golden bump (cpp fixture)    | **LANDED (Release D, 2026-07-14)**                                  |
| #1124 / `e53968c`                                                                                                                        | Lua/Luau capitalized `obj:Method()` misread as type annotation                                                                                                                                 | `codegraph-resolve/name_matcher.rs`                                                                 | golden-sensitive (Lua edges) | **LANDED (Release D, 2026-07-14; golden-neutral — no Lua fixture)** |
| #1063 / `2a06d9a`                                                                                                                        | `codegraph.json` `include` list to force gitignored first-party source in                                                                                                                      | `codegraph-core/config.rs` + codegraph-extract scan + codegraph-watch policy                        | golden-neutral               | PORT (Release B)                                                    |
| #1182 / `f5edf8c`                                                                                                                        | iBatis2 `<sqlMap>` coverage + MyBatis quote/comment robustness + dup-id                                                                                                                        | `codegraph-extract/embedded/mybatis.rs`                                                             | golden bump                  | PORT (low; optional)                                                |
| #1243 / `4782394`                                                                                                                        | MCP update-available notice (background, once/day, honors `DO_NOT_TRACK` / `CODEGRAPH_NO_UPDATE_CHECK`)                                                                                        | `codegraph-mcp/engine.rs` status                                                                    | golden-neutral               | PORT (low; UX)                                                      |

**ALREADY-HAVE**

| upstream #    | what it does                                 | Rust evidence                                                                                                        |
| ------------- | -------------------------------------------- | -------------------------------------------------------------------------------------------------------------------- |
| #1129 / #1130 | typed-param receiver inference               | `name_matcher.rs:765-833`, landed R5 (`v0.26.0`) — Rust already covers more languages than this upstream change adds |
| #1240         | incremental cross-file re-resolve            | `codegraph-watch/sync.rs` + `queries.rs` already re-resolve in both directions                                       |
| #1235         | closure-collection scan across all languages | no Rust analogue exists for this to duplicate — the described failure mode cannot occur here                         |

**N/A (TS/Node-only)**

| upstream #                 | why it doesn't apply                                                                                                                                    |
| -------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| #1231 (parse-timeout half) | worker-clock race is a Node worker/coordinator artifact; Rust indexing is rayon in-process with compiled-in grammars — no separate worker clock to race |
| #1238                      | npm self-shadow — npm-specific install-path collision, no Rust analogue                                                                                 |
| #1071                      | uninstall binaries — npm/install.sh lifecycle step, not applicable to the cargo-installed/binary-download build                                         |
| #1238                      | `install --refresh` — npm reinstall flow, no Rust analogue                                                                                              |
| #1238                      | Windows `npm.cmd` shim handling — npm-only                                                                                                              |
| #1180                      | Spring config-key scan — this port has no Spring config-key resolver at all; not a gap this upstream fix closes                                         |
| #1156                      | gitignored child-repo offer — no embedded-repo discovery mechanism exists in this port (already recorded as an architecture gap in earlier entries)     |

**DEFER**

| item                                                                                                                             | why deferred                                                                                                                                                                                                               |
| -------------------------------------------------------------------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| 11 new languages (Nix, ArkTS, Terraform, CUDA, Solidity, Erlang, VB.NET, COBOL, CFML, Metal + iBatis2 counted as low PORT above) | each needs a grammar crate + `LanguageSpec` + golden fixture; Metal/CUDA are cheapest (ride the existing C++ grammar)                                                                                                      |
| prompt-hook suite (#1126 / #1136 / #1138 / #1141-1146 + telemetry)                                                               | large surface; telemetry conflicts with this project's no-tracking posture — if pursued, cherry-pick the multilingual/plain-words gate WITHOUT the telemetry half                                                          |
| #1252                                                                                                                            | explore NL-word guard — Rust `explore` is FTS-seeded, not token-seeded, so applicability is low; `KNOWN_DIFFS.md` already records relevance re-ranking as intentionally not ported                                         |
| #1212                                                                                                                            | ~~snapshot-OOM streaming refactor~~ — **RE-EVALUATED + LANDED 2026-07-14** as DEFER item E (large-graph streaming fallback + resolution-loop WAL valve; both golden-neutral). See the 2026-07-14 DEFER-item-E entry above. |
| #1114                                                                                                                            | dead reasoning-offload cleanup — Rust never had the reasoning-offload feature, so there's nothing to remove                                                                                                                |

**Outcome:** tracked parity remains `1.2.0`. A 4-release PORT program is in
progress: Release A is a golden-neutral robustness bundle (#1187 + #1200 +
#1185 + #1231's WAL-valve half); Release B is #1063 `include`; Release C is
#1220 (PHP property-typed receiver); Release D is C++ namespace/template
resolution + Unreal Engine macro recovery. A DEFER phase follows (snapshot-OOM
#1212, the prompt-hook suite minus telemetry, then the 11 new languages).
Tracked version advances to `1.4.1` only once the chosen PORT items above
actually land; the three low/optional items (#1124, #1182, #1243) may fold into
a related release round or be individually deferred at that time.

### 2026-07-07 — PORT #1064 explore change-surface rescue (explore-side only)

Ports upstream `2b256b9` (`fix(explore): surface a named method's buried
signature type (#1064)`, shipped in colby 1.1.5) into this project's
deterministic explore, adapted to the query/ranking spine (no RWR/graph-mass
score exists here). Extraction is UNCHANGED — the signature edge the rescue
follows (`References`, function→param-type) already exists for TS/TSX, proven by
a live 2-file repro; extraction-widening to emit `TypeOf`/`Returns` for more
languages is DEFERRED.

| Round | Upstream          | Disposition | codegraph-rs | Notes                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                  |
| ----- | ----------------- | ----------- | ------------ | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| B     | #1064 / `2b256b9` | PORT        | `v0.28.0`    | `codegraph-mcp/src/engine.rs` `find_relevant_context`: (1) named-seed **tier de-noise** — only the top callable seed + any seed with caller-count ≥ 25% of the max is tiered, so a low-centrality namesake can't flood the tier; (2) **change-surface rescue** — from each tiered callable seed, follow outgoing signature edges (`References`/`TypeOf`/`Returns`) to TYPE-kind nodes; a type whose file is BURIED (not a seed file AND < 2 query-term hits) is inserted + marked `rescued_files` so `finalize` floats it to a new TOP tier (3). Deterministic: candidates sorted by `(file, line, id)` before insert; no HashMap/HashSet iteration reaches output. Query/ranking-side only → **golden unchanged** (the mini golden's `Counter add runDemo` query has only primitive `number` param types, so the rescue never fires). |

### 2026-07-06 — FULL SYNC `1.1.2 → 1.2.0` (advances tracked parity to 1.2.0)

Ported the actionable subset of the `1.1.2..1.2.0` upstream delta, in six
momus-approved, individually-released, Final-Wave-gated rounds (each: TDD ≥95%
patch coverage → golden regen where extraction/resolution changed → 4-reviewer
Final Wave → own `fix:`/`feat:` release). Schema round ran first so later rounds
regenerated golden against the final schema.

| Round | Upstream                                     | Disposition | codegraph-rs | Notes                                                                                                                                                                                                                                                                                                                                                                                                                 |
| ----- | -------------------------------------------- | ----------- | ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| R0    | #1034                                        | PORT        | `v0.25.2`    | UNIQUE edge-identity index + migration v7 (dedup keep-lowest-id then create index). `.schema` golden bump; golden fixtures had no dup edges so edges.json unchanged.                                                                                                                                                                                                                                                  |
| R1    | #1045, #1047, #1127                          | PORT        | `v0.25.3`    | query drops nonsensical `NNNN%` score (raw score kept in `--json`); Android `res/` default-excluded (res/raw + `src/main/resources` kept; `.gitignore` `!` negation now honored); auto-sync backs off + disables after repeated non-contention failures. Query/config/watch only — no golden.                                                                                                                         |
| R2    | #1086, #1087, #1089, #1090 (#1088 lock-test) | PORT        | `v0.25.4`    | impact keeps direct edge to already-reached node; callers/callees keep multi-KIND edges; hard node-limit enforced per-insertion. Query-side; golden unchanged.                                                                                                                                                                                                                                                        |
| R3    | #1093, #1096, #1061, #1035, #1100-#1103      | PORT        | `v0.25.5`    | C++ extraction: skip bodiless forward decls (C/C++-gated; Kotlin/Scala kept), conversion-operator names, export/visibility-macro class recovery, stack/brace construction Instantiates, inline-specifier-macro name/return-type recovery. Guarded by unit tests; retroactively byte-guarded by the `reference/golden/cpp/` fixture added with #1043 in `v0.27.0`.                                                     |
| R4    | #1110                                        | PORT        | `v0.25.6`    | Ruby `receiver.method` calls now emit edges (`Const.new`→Instantiates, else→Calls); bare `include/extend/prepend` unchanged. Added a Ruby golden fixture (`reference/golden/ruby/`) + equivalence test.                                                                                                                                                                                                               |
| R5    | #1108, #1125, #1112, #1079                   | PORT        | `v0.26.0`    | Receiver-type inference generalized beyond C++ to TS/JS/Python/Java/C#/Kotlin/Swift/Go/Rust/Dart/Scala/PHP (local-var + typed-param); Lua `:` / R `$` / Pascal `.` separators; same-file preference in 3 method-call paths. All validated via `resolve_method_on_type` (wrong guess → no edge). Mini golden's 3 local-var instance-method edges rose 0.8→0.9 to match upstream 1.2.0's receiver-inference confidence. |

**DEFERRED (recorded, not ported):**

- **#1043 / `703629e`** — C/C++ inheritance from a templated base. ~~This project has
  no general C++ `base_class_clause` inheritance extraction yet~~ **PORTED** in
  codegraph-rs `v0.27.0` (general C++ `base_class_clause` extraction + template
  stripping; added a C++ golden fixture).
- **#1064** — `explore` change-surface rescue. **PORTED** 2026-07-07 (explore-side
  only, over the existing `References` signature edge; see the 2026-07-07 entry
  above). Extraction-widening (emit `TypeOf`/`Returns` for more languages) stays
  DEFERRED — not needed for the TS/TSX value.

**ALREADY-HAVE (verified, no work):** #1088 (node-id visited dedup, locked with a test in R2), #1046 (explore count).

**N/A (no Rust analogue):** #1044 (CLI `node` subcommand — MCP file-mode already works), #1091 (index watchdog yield), #1092 (Windows console-flash windowsHide), #1041 & gitlink nested-repo items, `dfe13b0` (MCP worker pool), and all `install.sh` / npm / PATH-shadow / bundled-Node items (the Rust build has no npm/install.sh).

### 2026-06-30 — DOWNSTREAM forward-port: always-expose tools/list + required projectPath (issue #94)

This is a **targeted downstream forward-port**, NOT a full upstream sync. Tracked
colby parity stays `1.1.2` — this entry does not advance it.

Commit `35935be` (branch `feat/mcp-autodetect-no-default-tools`) ports two
upstream behavioral fixes that were missing from this Rust port, driven by issue
#94 (通义灵码/Lingma shows 0 tools when no `-p` is given):

- **colby #964 (PR #966)** — `tools/list` ALWAYS returns the visible tool surface,
  even when no default project is resolved. The prior Rust behavior returned an
  empty array (`[]`) for the no-default path, which is the #94 root cause.
- **colby #993 (PR #1007)** — when no default project resolves, `projectPath` is
  added to each tool's `inputSchema.required` array (a schema-level nudge so a
  roots-less client's agent supplies the path per call). When a default project IS
  resolved, `projectPath` stays OPTIONAL (byte-identical to the indexed case).

**Supersedes the 2026-06-28 `d3179f5` ALREADY-HAVE disposition** (see triage
table below at line 60): that entry called our "hide all tools when no default
project" behavior "stronger" than upstream's `d3179f5` approach, but that
hide-all is the #94 root cause. We now adopt colby's always-list (#964) +
required-projectPath (#993) instead.

Golden artifacts stayed byte-identical — the change only affects the no-default
path, which no golden frame exercises (`git diff reference/` empty). `make ci`
green; `cargo test -p codegraph-bench` green; `docs/upstream-sync/KNOWN_DIFFS.md`
untouched.

| item                   | disposition       | note                                                                                                                                                                                                          |
| ---------------------- | ----------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| colby #964/PR#966      | **PORT (landed)** | `tools/list` always returns visible tools; Rust `dispatch` arm in `server.rs` changed from `Value::Array(Vec::new())` to `schemas::visible_tool_definitions_requiring_project_path()` on the no-default path. |
| colby #993/PR#1007     | **PORT (landed)** | `with_required_project_path()` pure fn injects `"projectPath"` into each tool's `inputSchema.required`; fires only on the no-default branch; idempotent.                                                      |
| `d3179f5` (superseded) | **SUPERSEDED**    | The prior ALREADY-HAVE disposition (2026-06-28) incorrectly called hide-all "stronger". The hide-all behavior was the #94 root cause and is now reversed.                                                     |

### 2026-06-28 — LANDED `v1.1.1..v1.1.2` PORT items (codegraph-rs `v0.20.0`)

Shipped the portable subset of `v1.1.1..v1.1.2` in PR #90 → release `v0.20.0`
(three feature commits + one Windows-clippy fixup). Tracked parity advanced to
`1.1.2`. Golden impact: the ONLY `reference/` change was
`reference/golden/mcp/tools_list.json` (the deliberate `readOnlyHint`
annotations); the extraction corpus is byte-unchanged. `make ci` green, golden
oracle green, Final Verification Wave (F1 goal/constraint + F2 code quality +
F3 golden/invariant) all APPROVE.

| commit        | landed as                            | disposition (final) | note                                                                                                                                                                                                                                                   |
| ------------- | ------------------------------------ | ------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `a79fa51`     | `feat(mcp)` readOnlyHint annotations | **PORTED**          | all 10 source tool defs annotated `{readOnlyHint:true, destructiveHint:false, idempotentHint:true, openWorldHint:false}`; golden fixture + `golden_mcp.rs` assertion extended to compare `annotations` (load-bearing).                                 |
| `f83a1ec`     | daemon FS fallback                   | **PORTED**          | `bind_with_fallback` walks a deterministic socket-candidate chain on bind failure; chosen socket persisted into the lock; all 4 client sites read `recorded_socket_path` (pid/lock stays at `.codegraph/daemon.pid`). golden-neutral.                  |
| `45d3293` pt1 | name-ceiling                         | **PORTED**          | `AMBIGUOUS_NAME_CEILING=500` (env `CODEGRAPH_AMBIGUOUS_NAME_CEILING`); gates ONLY `match_fuzzy` + the multi-candidate `find_best_match` branch of `match_by_exact_name`. Edge-producing strategies untouched → golden edges byte-identical (verified). |
| `45d3293` pt2 | `[indexing] exclude`                 | **PORTED**          | TOML `exclude: Vec<String>` (`#[serde(default)]`), root-relative patterns threaded via `ExtractOptions` through the filesystem walk; honored by index AND sync. Off-by-default. NO git-tracked framing (Rust has no git layer — D-Exclude).            |
| `7a361ef`     | docs for `exclude`                   | **PORTED**          | README + `docs/cli.md`/`docs/mcp.md` document `exclude`, readOnlyHint, daemon FS fallback.                                                                                                                                                             |
| `b3f59c7`     | Swift computed properties            | **PORTED**          | computed `var body { ... }` / accessors → `property` node, getter routed through the function-body walk; `protocol var x { get }` → `property`; stored/static unchanged. Golden-neutral (no `.swift` in the TS+Py corpus); locked by 5 new unit tests. |
| `dfe13b0`     | —                                    | **N-A**             | MCP read-tool worker pool. The Rust MCP server is synchronous single-stdin (`server.rs`); concurrent-call starvation cannot occur, so the fix has no Rust analogue. Not ported by design.                                                              |
| `703629e`     | —                                    | **DEFER**           | C/C++ function-pointer command tables. Rust has no C/C++ resolver foundation; deferred as a future capability-build (user-approved exclusion from this batch).                                                                                         |

(ALREADY-HAVE / N-A items `d3179f5`, `30dc303`, `9716fb2`, `b45f309` need no
action — see the triage entry below for evidence.)

### 2026-06-28 — triaged `v1.1.1..v1.1.2` (PORT items NOT yet landed)

Read the real per-commit diffs of the 11 meaningful commits in `v1.1.1..v1.1.2`
and classified each against the Rust code (file:line both sides). This is a
**triage** — tracked parity stays `1.1.1` until the PORT items land. Two highest-
stakes items cross-checked by hand (30dc303 SQLite, b45f309 prompt-hook).

| commit    | what it does                                                                                     | Rust status                                                                                                                                                         | disposition      | golden                                       |
| --------- | ------------------------------------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ---------------- | -------------------------------------------- |
| `dfe13b0` | MCP off-loads read-tool dispatch to a worker pool (fix concurrent-call timeouts)                 | MCP server is synchronous/serial (`crates/codegraph-mcp/src/server.rs`, `engine.rs:60-81`) — no worker pool                                                         | **PORT**         | none                                         |
| `703629e` | C/C++ function-pointer command tables (macro-built / conditional / bare arrays)                  | No C/C++ resolver at all (extraction only; no `frameworks/c*`)                                                                                                      | **DEFER**        | would change output                          |
| `b45f309` | prompt-hook: structured detection for non-English prompts                                        | No prompt-hook / front-load-hook feature in Rust (grep: only unrelated "structural" hits; installer only writes MCP config)                                         | **N/A**          | none                                         |
| `d3179f5` | require `projectPath` when MCP server has no default project                                     | Rust already stronger: hides all tools when no default project (`server.rs:374-380`) + errors on missing path (`:439-455`)                                          | **ALREADY-HAVE** | none                                         |
| `45d3293` | `codegraph.json exclude` config + resolver ambiguous-name ceiling (anti-wedge) + index watchdogs | Rust config is `.codegraph/config.toml` with only `ignore_dirs` — no `exclude`; resolver has no name-ceiling (`config.rs:48-58`, `resolver.rs:882-992`)             | **PORT**         | exclude none; name-ceiling may affect golden |
| `7a361ef` | docs for `exclude`                                                                               | depends on 45d3293 landing first                                                                                                                                    | **DEFER**        | none                                         |
| `f83a1ec` | daemon on ExFAT/FAT/network FS — socket/lock candidate fallback after bind failure               | Rust only does tmp fallback for over-long Unix paths, binds a single socket, no bind-failure retry (`daemon/src/paths.rs:24-31`, `lib.rs:259-270`, `lock.rs:66-71`) | **PORT**         | none                                         |
| `30dc303` | chunk `deleteResolvedReferences` IN-list under SQLite param limit (public QueryBuilder API)      | Rust delete path binds **per-row** (`queries.rs:677-693`), structurally immune; chunking (`SQLITE_PARAM_CHUNK_SIZE=500`) already systemic                           | **ALREADY-HAVE** | none                                         |
| `b3f59c7` | index Swift computed properties (computed→property, getter calls attributed)                     | Rust does not node-ify Swift computed properties (`extract/src/walker.rs:149-160`, `lang/swift.rs`)                                                                 | **PORT**         | changes extraction → golden bump             |
| `9716fb2` | parallelize indexing via parse worker pool                                                       | Rust already parallel-indexes via rayon file-level parallelism (`extract/src/engine.rs:21-36, 213-217`) — different design, same capability                         | **ALREADY-HAVE** | none                                         |
| `a79fa51` | MCP `readOnlyHint`/annotations so tools work in Cursor Ask mode                                  | Rust `tools/list` emits schema/value only, no `annotations` (`server.rs:374-380`)                                                                                   | **PORT**         | none                                         |

**PORT backlog from this range (pending user go-ahead), low-risk-first:**

1. `a79fa51` MCP readOnlyHint annotations — golden-neutral, small.
2. `f83a1ec` daemon FS fallback chain — golden-neutral, daemon robustness.
3. `dfe13b0` MCP read-tool worker pool — golden-neutral, concurrency.
4. `45d3293` `exclude` config (+ later the resolver name-ceiling, which may touch golden).
5. `b3f59c7` Swift computed properties — **golden bump** (extraction change), isolate.
6. `703629e` C/C++ fn-pointer resolver — large; needs a C/C++ resolver foundation first.

**No-action:** `d3179f5`, `30dc303`, `9716fb2` (ALREADY-HAVE); `b45f309` (N/A); `7a361ef` (DEFER until `exclude` lands).

Newest first. Each entry covers one sync of an upstream version range and records
every meaningful change with its disposition:
**PORT** (landed in Rust) · **ALREADY-HAVE** (port already implemented it) ·
**N/A** (TypeScript-only, no Rust analogue) · **DEFER** (real but postponed).

### 2026-06-27 — downstream-only features (no upstream sync)

NOT an upstream sync. Two **downstream-only** features were added to this Rust
port that have **no analogue in colby** (verified against colby `v1.1.1` HEAD on
2026-06-27: `git grep` over upstream `src/` + CLI command inventory + docs/tests
found no orphan/dangling audit command and no Godot id-field / DSL-schema config).
Both are Godot-research conveniences requested by a downstream Godot/WorldFlipper
user; they do not change extraction output (golden byte-neutral). Tracked colby
version is UNCHANGED at `1.1.1` — these do not advance parity.

| feature (this port only)                                                                                                                                                                                                                                                                                            | disposition     | rationale / golden impact                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                       |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | --------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| **Resource audit** — read-only `codegraph audit` subcommand: orphan `.tres`/`.tscn` resources, dangling path references, reverse-dependency impact (`crates/codegraph-graph/src/graph/mod.rs` `find_orphan_resources`/`find_dangling_references`/`resource_impact`; `crates/codegraph-cli/src/main.rs` `cmd_audit`) | DOWNSTREAM-ONLY | No upstream analogue. Pure read-only over the existing graph + on-disk existence checks — adds NO extraction, NO node/edge writes. Golden byte-neutral (`git diff reference/` empty). Keyed on resource PATHS (godot resource files have no `file:` node; refs live in `unresolved_refs`). Separate `audit` subcommand leaves `check` byte-identical (committed snapshot test). Exclusions: `.godot/`/`addons/` prefix → `godot:dynamic:` → on-disk existence.                                                                  |
| **Opt-in `idFields` DSL** — capture bare/compound IDs in `.tres` `[resource]` bodies as `godot:id:<kind>:<value>` sentinel references via `.codegraph/codegraph.json` `godot.dsl.idFields` (`crates/codegraph-resolve/src/frameworks/godot_dsl_config.rs`, `godot_resource.rs` `dsl_id_targets`)                    | DOWNSTREAM-ONLY | No upstream analogue (upstream has no godot id-field/schema config). Golden byte-neutral by two-part mechanism: (1) opt-in gating — fires ONLY when `idFields` is configured, and committed golden corpora have no such config; (2) sentinel-unresolvability — a colon-delimited `godot:id:*` literal can never name-match a node (`match_fuzzy` callable/type kinds only), so it stays in `unresolved_refs`, never becomes a golden `edges` row. No domain hardcoding — all field names/kinds/separators are project-supplied. |
| Bundled fix: Godot DSL config resolved against PROJECT ROOT, not process CWD (`FrameworkResolver::extract` gains an additive `project_root` param; `config_lookup_path`)                                                                                                                                            | DOWNSTREAM-ONLY | Fixes a latent defect (shared by the pre-existing `resourceFields`): the framework resolver received a relative path and joined it onto CWD, so the per-project config was only found when CWD == project root. Now config lookup uses `project_root.join(file_path)` while node/ref attribution stays RELATIVE (golden-safe). Locked by an e2e CLI test that indexes from a foreign CWD.                                                                                                                                       |

**Outcome:** two downstream-only Godot conveniences landed; colby parity unchanged
at `1.1.1`. No golden impact, no upstream divergence (these are additive features
upstream does not have, not deviations from upstream behavior). Should a future
colby release add a comparable audit or id-schema feature, reconcile naming/shape
against these at that sync.

### 2026-06-26 — synced `v1.1.0` -> `v1.1.1`

A small upstream patch release: two `fix(...)` commits plus release/changelog
chores. `git diff v1.1.0..v1.1.1` against the live upstream source. **No PORT
items** — both fixes are either a TypeScript/Node-architecture-specific problem
with no Rust analogue, or behavior this port already has. The proxy half of #983
was verified line-by-line against `codegraph-daemon::proxy::run_proxy` and its
CLI callers before recording it as ALREADY-HAVE. Golden output untouched (no
extraction change in range). Tracked version advanced to `1.1.1` (upstream HEAD).

| upstream change                                                                                                                                                                                                                                                                                                    | disposition                   | rust landing / rationale                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                   |
| ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ | ----------------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| #983 (`7c6417e`) daemon half — release the lockfile when `bind` fails (e.g. AF_UNIX flaky on WSL2 `/mnt` DrvFs) so the next launcher doesn't spin on a stale lock (`src/mcp/daemon.ts:183-198`)                                                                                                                    | ALREADY-HAVE                  | `start_with_lock` calls `bind(&rendezvous)?` with `?`: a bind failure propagates up to the `try_acquire_daemon_lock` caller and the RAII lock guard releases the pid lock automatically — no stale lock pointing at a dying pid, no duplicate `serve --mcp` pileup. Structurally cannot leave a hung lock.                                                                                                                                                                                                                                                                                                                                                                                                                                                                 |
| #983 (`7c6417e`) proxy half — a daemon-socket `error` with no listener became a Node `uncaughtException` → `process.exit(1)`, which the MCP client saw as a bare "Transport closed"; fix attaches a lifelong no-op `error` listener so it degrades to the in-process fallback (`src/mcp/proxy.ts:135-145,323-336`) | ALREADY-HAVE (verified)       | Node-specific defect with no Rust analogue. In `run_proxy`, every socket error is an explicit `io::Result::Err`, never an unhandled exception: connect failure → `Err` → CLI `Err` arm falls back to direct (`main.rs:1350`); hello-read failure → `?` → same fallback; host→daemon write failure → `pump_host_to_daemon` `Err` → `up_result?` → fallback; daemon→host read failure → `Err(_) => break` (treated as EOF, clean exit). No path lets an unhandled socket error panic/exit the process, so the "Transport closed" symptom cannot occur. (Minor design difference: on a mid-session daemon drop the Rust proxy exits the stdio session for a clean client reconnect rather than hot-swapping to an in-process engine — a normal transport close, not a crash.) |
| #980 (`73bcc1a`) extraction — respect `.gitignore` by DEFAULT for embedded-repo discovery: gitignored dirs holding nested `.git` repos are no longer walked/indexed unless opted in via `codegraph.json` `includeIgnored` (#970, #976; `src/extraction/index.ts`, `src/project-config.ts`)                         | N/A (architecture difference) | colby's `git ls-files`-based discovery actively descended INTO gitignored dirs to find embedded `.git` roots (`findIgnoredEmbeddedRepos`), which over-indexed huge reference/data dirs of clones — the bug #980 fixes. This port's walker is a pure filesystem walk (`scan_project`/`scan_dir`, `engine.rs:221-256`): a gitignored dir is matched by `is_ignored_by_patterns` and the whole subtree is `continue`d/skipped. There is no embedded-repo discovery and never was, so the Rust port has ALWAYS exhibited the #980-fixed default (respect `.gitignore`). Nothing to port.                                                                                                                                                                                       |
| #980 new `codegraph.json` `includeIgnored` opt-in config field                                                                                                                                                                                                                                                     | DEFER (no analogue yet)       | This is a new _feature_ (not the fix): opt-in to index gitignored embedded repos. It only has meaning alongside an embedded-repo / multi-repo-workspace discovery mechanism, which this port does not implement. Recorded as a known gap should a future "multi-repo workspace" direction be pursued; not actionable in this range.                                                                                                                                                                                                                                                                                                                                                                                                                                        |
| `ec0c625` / `4077ed1` / `1e48861` version bump + CHANGELOG edits; `__tests__/*` (daemon-bind-failure, proxy-connect, include-ignored-config, multi-repo-workspace)                                                                                                                                                 | N/A                           | release chores and TypeScript test files — no behavior to port.                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                                            |

**Outcome:** tracked version is `1.1.1` (upstream HEAD). No PORT items in this
range; no golden impact (extraction output unchanged). The only deferred item is
the `includeIgnored` config field, which is inert without an embedded-repo
discovery mechanism this port intentionally lacks.

**Next sync:** when upstream publishes a tag > `1.1.1`, run Workflow A from this
point (`git diff v1.1.1..v<new>`). Outstanding port backlog is unchanged: the
B-class extraction/framework golden-bump plan from the v1.1.0 range.

### 2026-06-24 — synced `v1.0.1` -> `v1.1.0`

First true catch-up delta since the baseline: `git diff v1.0.1..v1.1.0` against the
live upstream source. The headline of v1.1.0 is the issue-#411 **live-watch daemon**
architecture (a detached background daemon + thin per-client proxy sharing one file
watcher), plus a batch of extraction/framework upgrades. This sync lands the entire
**A-class** (daemon/proxy/watcher/robustness/UX — no extraction-output change, golden
byte-untouched) on branch `feat/live-watch-daemon`. The **B-class** extraction ports
(value-reference edges, framework dispatch synthesizers, etc.) are each recorded as
**DEFER** below: every one of them changes extraction _output_ and therefore requires
a deliberate golden regeneration, so they are scoped to a **separate future plan**
rather than smuggled into this no-golden-bump sync.

| upstream change                                                                                                                                                                                            | disposition  | rust landing / rationale                                                                                                                                                                                                                                                                                              |
| ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------ | --------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Detached daemon process + launcher decision order (`CODEGRAPH_NO_DAEMON` opt-out, `CODEGRAPH_DAEMON_INTERNAL` be-the-daemon, no-`.codegraph/`→direct, else spawn+proxy) (`src/mcp/index.ts:260-292`, #411) | PORT         | `select_serve_mode` decision in `cmd_serve` + `spawn_detached_daemon` re-invokes the CLI with `CODEGRAPH_DAEMON_INTERNAL=1`, own process group (unix) / `DETACHED_PROCESS\|CREATE_NEW_PROCESS_GROUP` (windows), stdio→`.codegraph/daemon.log`, child dropped (unref) — daemon survives the launcher (this plan T1/T2) |
| Per-MCPEngine file watcher in `serve --mcp`, direct + daemon (`src/mcp/engine.ts:178-240`)                                                                                                                 | PORT         | one `ProjectWatcher` in `cmd_serve` (direct) and one in the daemon process (`run_accept_loop`, shared by N clients — the #411 collapse of N inotify sets to 1); never per-session (this plan T3/T4)                                                                                                                   |
| Non-blocking catch-up sync on open (#905)                                                                                                                                                                  | PORT         | background `sync_project_once` thread + `Arc<AtomicBool>` ready flag; the first `tools/call` never blocks on the reconcile (this plan T5)                                                                                                                                                                             |
| Reopen DB when `.codegraph` is replaced on disk (#925, `src/db/index.ts`)                                                                                                                                  | PORT         | `engine_for` records the db file identity (unix inode / windows `file_index()`) at open and reopens the cached engine only on a true replacement — never on an in-place WAL write (this plan T6)                                                                                                                      |
| Detached daemon needs a thin client proxy (local-handshake stdio↔socket pipe, hello-version verify, direct fallback, PPID watchdog, refcount-decrement-on-close) (`src/mcp/proxy.ts:194-289`, #277/#411)   | PORT         | `codegraph-daemon::proxy::run_proxy` answers `initialize`/`tools/list` locally from this build's static constants, suppresses the daemon's forwarded `initialize` reply, forwards the rest line-framed, verifies hello → `VersionMismatch` falls back to direct (this plan T7)                                        |
| Daemon idle-linger + max-idle backstop (`DEFAULT_IDLE_TIMEOUT_MS=300000`, `MAX_IDLE_MS=1800000`, #692) (`src/mcp/daemon.ts:60-72,505-521`)                                                                 | PORT         | `run_accept_loop` tracks `last_active`, exits when idle past `CODEGRAPH_DAEMON_IDLE_TIMEOUT_MS` with zero clients, and on the `CODEGRAPH_DAEMON_MAX_IDLE_MS` backstop regardless of count (this plan T8)                                                                                                              |
| Dead-client sweep via a client-hello pid protocol (`DaemonClientHello`, `CLIENT_HELLO_TIMEOUT_MS`, `DEFAULT_CLIENT_SWEEP_MS=30000`, #692) (`src/mcp/daemon.ts:103-127,569-624`)                            | PORT         | optional `{"hostPid":N}` client-hello read from ONE long-lived `BufReader` (buffer-safe `run_session_recv` seam — no dropped JSON-RPC bytes), per-session pid in the registry, 30s sweep reaps peers failing `is_process_alive` (this plan T9)                                                                        |
| Watcher degraded handling — EMFILE/ENFILE degrade, ENOSPC warn-not-degrade, bounded exp lock-retry backoff (cap 30s), `onDegraded`/`isDegraded` (`src/sync/watcher.ts` +254, #891/#892/#893)               | PORT         | `WatchOptions` gains `on_degraded`/`on_sync_error`; the notify `Err` arm is plumbed as `LoopMessage::WatchError` and classified via `raw_os_error()` (EMFILE 24 / ENFILE 23 → degrade; ENOSPC 28 → warn); surfaced to the agent via **STDERR only** so `ToolResult` bytes stay golden-identical (this plan T10)       |
| Custom file-extension→language mapping via project config (`{"extensions":{".x":"lua"}}`, mtime-cached, #906) (`src/project-config.ts:1-155`)                                                              | PORT         | net-new `.codegraph/codegraph.json` reader (mtime-cached) merged over `builtin_language_for_ext`; a hard skip-list gate makes an override unable to change any extension a built-in/embedded mapping already resolves — proven golden-safe by a hostile-remap test (`.ts`→`lua` ignored) (this plan T11)              |
| Front-load prompt-hook + Claude `UserPromptSubmit` installer hook (#964/#966, monorepo-aware) (`src/installer/*`, `bin/codegraph.ts prompt-hook`)                                                          | PORT         | hidden `codegraph prompt-hook` subcommand emits `codegraph_explore`-style retrieval to stdout (NO LLM — pure deterministic retrieval) + an opt-in Claude hook marker block in the installer (this plan T12)                                                                                                           |
| Pare back the default MCP tool surface                                                                                                                                                                     | ALREADY-HAVE | this port already exposes the intended tool set (the 8 colby tools + additive `check`/`export`); no further trimming needed                                                                                                                                                                                           |
| Bold labels instead of ATX headings in tool output                                                                                                                                                         | ALREADY-HAVE | the Rust tool formatters already emit bold-label framing; tool-output bytes already match the v1.1.0 shape                                                                                                                                                                                                            |
| Re-resolve the project path on every call (#926)                                                                                                                                                           | ALREADY-HAVE | `McpServer` already resolves the path per request rather than caching a stale root                                                                                                                                                                                                                                    |
| Cross-file caller edges preserved across re-index (#899)                                                                                                                                                   | ALREADY-HAVE | `resolver.rs` already retains cross-file caller edges through an incremental re-index                                                                                                                                                                                                                                 |
| Stop auto-indexing on install                                                                                                                                                                              | ALREADY-HAVE | this port's `install` only writes agent config; it never triggers an index                                                                                                                                                                                                                                            |
| React `forwardRef`/`memo` component detection                                                                                                                                                              | ALREADY-HAVE | `react.rs` already recognizes `forwardRef`/`memo` wrappers                                                                                                                                                                                                                                                            |
| In-root symlink indexing (#935)                                                                                                                                                                            | ALREADY-HAVE | the walker already follows in-root symlinks during indexing                                                                                                                                                                                                                                                           |
| Reasoning offload / CodeGraph AI managed tier / login / logout / usage / offload telemetry                                                                                                                 | N/A          | barred by the no-AI/LLM guardrail (`scripts/guardrail.sh`); also **removed upstream pre-1.1.0** via `e5897d0`, so there is nothing in the v1.0.1→v1.1.0 range to port                                                                                                                                                 |
| `git ls-files` `./` self-entry handling (#936)                                                                                                                                                             | N/A          | architecture difference — the Rust walker does not enumerate via `git ls-files`, so the self-entry bug does not exist here                                                                                                                                                                                            |
| Index full-rebuild semantics (#874)                                                                                                                                                                        | N/A          | architecture difference — the Rust indexer already rebuilds fully on `index --force`; no behavioral gap to close                                                                                                                                                                                                      |
| Submodule de-duplication (#945)                                                                                                                                                                            | N/A          | architecture difference — the Rust walker's submodule handling differs from the TS path; not the same bug                                                                                                                                                                                                             |
| Same-file value-reference edges across 15 languages (#895/#897)                                                                                                                                            | DEFER        | changes extraction OUTPUT (new edges) → golden regen required; scoped to the separate B-class plan                                                                                                                                                                                                                    |
| Framework dispatch synthesizers — GoFrame `g.Meta` (#747), Laravel event→listener, Sidekiq, MediatR, Spring `publishEvent`, Celery, Vuex, Pinia, RTK Query, redux-thunk, object-literal registry           | DEFER        | each synthesizes new edges → extraction OUTPUT change → golden regen required; largest B-class surface (~1000+ LOC), separate plan                                                                                                                                                                                    |
| C/C++ function-pointer dispatch (#932)                                                                                                                                                                     | DEFER        | new dispatch edges → extraction OUTPUT change → golden regen required; separate B-class plan                                                                                                                                                                                                                          |
| Java Lombok synthesized members (#912)                                                                                                                                                                     | DEFER        | new synthesized member nodes → extraction OUTPUT change → golden regen required; separate B-class plan                                                                                                                                                                                                                |
| React `styled()` / JSX-file route detection (#841)                                                                                                                                                         | DEFER        | new nodes/edges → extraction OUTPUT change → golden regen required; separate B-class plan                                                                                                                                                                                                                             |
| C++ phantom-macro-function fix (#946)                                                                                                                                                                      | DEFER        | changes which function nodes are emitted → extraction OUTPUT change → golden regen required; separate B-class plan                                                                                                                                                                                                    |
| Perf: O(K²) import-node resolution (#915)                                                                                                                                                                  | DEFER        | verify-if-applicable to the Rust resolver; if it reproduces, the fix may shift resolution output → treat as golden-sensitive in the separate B-class plan                                                                                                                                                             |

**Outcome:** tracked version is `1.1.0` (upstream HEAD). The full A-class live-watch
daemon stack landed (13 todos, T1–T12 implementation + this ledger) with golden
output **byte-untouched** — `cargo test -p codegraph-bench` (extraction golden) and
`cargo test -p codegraph-mcp golden_mcp` (MCP-response golden) pass unchanged, and
`git status --porcelain reference/golden/` is empty. No AI/vector/LLM crate crept in
(`scripts/guardrail.sh` green). The **B-class** extraction/framework ports are
deferred to a **separate future plan** specifically because each one changes
extraction OUTPUT and therefore demands a deliberate golden regeneration — they are
recorded above so the next sync does not re-investigate them.

**Next sync:** when upstream publishes a tag > `1.1.0`, run Workflow A from this
point (`git diff v1.1.0..v<new>`). The pending B-class golden-bump plan is the
outstanding port backlog from this range.

### 2026-06-21 — baseline established at `v1.0.1`

First ledger entry. This port was built directly against colby `1.0.1` (the
latest upstream tag), so this is not a catch-up delta but a **baseline parity
audit** confirming faithful coverage. Verified by cross-checking the live
upstream source (`git clone` @ `1.0.1`) against this workspace.

| upstream surface                                                                                 | finding                                                                                                                                                                                  | disposition        |
| ------------------------------------------------------------------------------------------------ | ---------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------ |
| `LANGUAGES` (`src/types.ts`) — 32 languages                                                      | this project's `Language` enum has all 32, byte-identical set (incl. `c`, `r`); zero diff either direction                                                                               | ALREADY-HAVE       |
| MCP tool set — 8 tools (`search`/`callers`/`callees`/`impact`/`node`/`explore`/`status`/`files`) | this project exposes all 8 **plus** two additive own tools (`check`, `export`) — a superset                                                                                              | ALREADY-HAVE       |
| SQLite `.schema`                                                                                 | golden-anchored to colby 1.0.1 (`reference/golden/colby.schema.sql`); `schema_parity` test green                                                                                         | ALREADY-HAVE       |
| Golden extraction equivalence                                                                    | `crates/codegraph-bench/tests/equivalence.rs` — **4 passed, 0 failed** against the 1.0.1 mini golden                                                                                     | ALREADY-HAVE       |
| Per-language edge sets                                                                           | 15 of 17 benchmarked languages byte-identical to colby 1.0.1; the 2 exceptions (Dart, Pascal `function_ref` shape) are deliberate, documented in `KNOWN_DIFFS.md` (Tier-3 allowed diffs) | DEFER (documented) |

**Outcome:** tracked version is `1.0.1`. No PORT items outstanding (upstream has
no release newer than 1.0.1). Two known per-language edge-set differences (Dart,
Pascal) remain intentionally deferred and are recorded in `KNOWN_DIFFS.md` — they
are golden-oracle-allowed Tier-3 diffs, not regressions. Golden + guardrail +
`cargo test --workspace` green.

**Next sync:** when upstream publishes a tag > `1.0.1`, run Workflow A from this
baseline (`git diff v1.0.1..v<new>`).

### 2026-06-22 — Windows daemon parity (C6, `feat/windows-daemon`)

Internal port commit, no upstream version bump. Closes the Unix-only IPC gap that
was the one outstanding platform limitation since the `1.0.1` baseline.

| upstream surface                                                                                            | finding                                                                                                                                                                                                                             | disposition |
| ----------------------------------------------------------------------------------------------------------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ----------- |
| `src/mcp/daemon-paths.ts` — named-pipe branch (`\\.\pipe\codegraph-<hash>`) on Windows, Unix socket on unix | Rust port now matches: `codegraph-daemon` uses `interprocess` 2.4 `local_socket` — UDS on unix, named pipe on Windows; pipe name stored bare (`codegraph-<sha256hash16>`), `GenericNamespaced` prepends `\\.\pipe\` at connect time | PORT        |
| Windows process-liveness check (no `kill -0` on Windows)                                                    | `process.rs` cfg-split: unix uses `rustix` getppid + signal-0; Windows uses `windows-sys` `OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION)` + `GetExitCodeProcess == STILL_ACTIVE`                                                   | PORT        |
| Stale-socket cleanup on unix (`.sock` unlink)                                                               | cfg-gated to unix only; Windows pipe names are OS-reclaimed, no file to remove                                                                                                                                                      | PORT        |
| MSRV declaration                                                                                            | bumped `rust-version` 1.70 → 1.75 in workspace `Cargo.toml` and both READMEs (`interprocess` 2.x requires rustc 1.75; actual toolchain was already `stable`/1.96)                                                                   | PORT        |
| Prebuilt release matrix                                                                                     | `x86_64-pc-windows-msvc` added to `release-please.yml`; packaged as `.zip` via PowerShell `Compress-Archive`; upload-assets glob extended to `dist/*.tar.gz` + `dist/*.zip`                                                         | PORT        |
| CI gate                                                                                                     | `windows-latest` job added to `ci.yml`; wired into `ci-success` as merge blocker; linux job gains a `cargo check --target x86_64-pc-windows-msvc` cross-check step                                                                  | PORT        |

**Outcome:** Windows IPC gap is fully closed. The daemon start/attach/stop cycle,
named-pipe accept, lock contention, and ppid-watchdog behavior are all covered by
the `windows-latest` CI job. No upstream version change — this is Rust-side
infrastructure work matching the colby `1.0.1` cross-platform design.
Tracked colby version was `1.0.1` at the time of this entry (subsequently bumped
to `1.1.0` in the 2026-06-24 sync above).
