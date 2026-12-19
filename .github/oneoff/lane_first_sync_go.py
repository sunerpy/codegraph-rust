#!/usr/bin/env python3
"""One-off measurement, never merged: the candidate's first `codegraph sync`
on an index the base built, against the candidate's cold `init` of the same
tree (plan 3.53 item 5: "the first sync after a lane changes VERSION" is at
most 1.10 times a cold init of the same tree, the way C-late plan 3.30 writes
it; OD-C99 records it only in this release). PR-GO1 moves the go_heads lane's
VERSION from 1 to 2 (`3a7f153d`); the base's index carries
`go_heads_version` 1. (B/PR-TS1/perf-lane/src/lane_first_sync.py with the
go_heads lane and one attribution arm.)

  --extra NAME=BINARY (attribution, recorded only): a third cell
      "first_sync_NAME", the same first sync of another build on the same
      saved index; every round runs it between the two cells (even rounds
      first_sync, first_sync_NAME, cold_init; odd rounds the reverse), with
      its own warm-up, voids and medians, and its ratios to the cold init
      and to the candidate's first sync are reported under "extra".

  (a) the base indexes a copy of the corpus (no .git, .codegraph or
      .codegraph-wsl at any depth, symlinks skipped) with an untimed `init`;
      the marker must read 1; the index folder's contents are saved;
  (b) "first sync": the saved contents are put back into the same
      `.codegraph` folder of the same project folder with `rsync -a --delete`
      (an index is bound to its project folder's device and inode, so the
      folder is never replaced), the database's sha256 and the marker (1) are
      checked, then `<candidate> sync <project>` is timed; afterwards the
      marker must read 2;
  (c) "cold init": a fresh copy of the corpus, then `<candidate> init <copy>`
      is timed; the copy is removed afterwards.

The method is bench --ab's (crates/codegraph-bench/src/ab.rs and
load_guard.rs of the candidate tree), with the two cells in place of the two
arms: run r starts with cell r mod 2 (the first sync on even runs); run 0 is a
warm-up left out of the statistics; every child runs with
RAYON_NUM_THREADS=<threads>, CODEGRAPH_NO_DAEMON=1, CODEGRAPH_NO_WATCH=1 and
CODEGRAPH_PHASE_TIMINGS=1, without CODEGRAPH_DIR, stdin from /dev/null; the
wall time runs from just before the spawn to the poll that sees the exit; the
peak RSS is the child's VmHWM polled every millisecond; the CPU time is
wait4's; the load guard has bench's standard limits (a quiet start of three
checks 20 s apart, a gate before each run, a run whose foreign CPUs exceed 0.5
when the threads cover every CPU, 2 otherwise, is void and runs again, each
cell at most twice the requested runs). The ratio is the first sync's median
over the cold init's, rounded half up to three places; equal to the line
passes.

At the end: the graph after the last first sync, a fresh candidate init of
the same tree and the base's init are compared three ways with bench
--graph-diff; a second sync with nothing changed must leave the synced graph
as it is; and, as a separate check of the lane itself, the fresh candidate
index gets its marker set back to 1 and is synced (its graph against the same
fresh init).

Exit status: 0 with a report; 3 when the load guard left a cell short (no
report; the caller may run it again); 1 on any other failure, without a
report.
"""

import argparse
import hashlib
import json
import os
import resource
import shutil
import signal
import subprocess
import sys
import time
from decimal import ROUND_HALF_UP, Decimal
import sqlite3

THREAD_ENV = "RAYON_NUM_THREADS"
PHASE_TAG = "codegraph-phase"
POLL_SECS = 0.001
RUN_TIMEOUT_SECS = 30 * 60
EXCLUDED = {".git", ".codegraph", ".codegraph-wsl"}
SYNC_WALL_RATIO_MAX = 1.15
PEAK_RSS_RATIO_MAX = 1.15
GUARD = {
    "start_checks": 3,
    "start_interval_secs": 20.0,
    "start_load1_max": 3.0,
    "start_idle_min": 0.90,
    "start_max_wait_secs": 80 * 60.0,
    "run_load1_max": 8.0,
    "run_idle_fraction_saturating": 7.0 / 8.0,
    "run_idle_fraction_partial": 3.0 / 4.0,
    "run_max_wait_secs": 10 * 60.0,
    "sample_secs": 1.0,
    "foreign_cpus_saturating": 0.5,
    "foreign_cpus_partial": 2.0,
    "max_attempts_factor": 2,
}
SYNTHESIS_PARTS = {"read", "decide", "merge", "replace", "inputs", "restore"}
TICKS = os.sysconf("SC_CLK_TCK")
EXIT_GUARD_SHORT = 3


class Failure(Exception):
    pass


class GuardShort(Exception):
    pass


def log(message):
    print(f"{time.strftime('%H:%M:%SZ', time.gmtime())} {message}", file=sys.stderr, flush=True)


def sha256_file(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for block in iter(lambda: handle.read(1 << 20), b""):
            digest.update(block)
    return digest.hexdigest()


def r3(value):
    if value is None:
        return None
    return float(Decimal(repr(value)).quantize(Decimal("0.001"), rounding=ROUND_HALF_UP))


def percentile(samples, pct):
    if not samples:
        return None
    ordered = sorted(samples)
    rank = (len(ordered) - 1) * pct / 100.0
    lower, upper = int(rank // 1), int(-(-rank // 1))
    if lower == upper:
        return ordered[lower]
    return ordered[lower] + (ordered[upper] - ordered[lower]) * (rank - lower)


def summary(samples):
    if not samples:
        return None
    med = percentile(samples, 50.0)
    mad = percentile([abs(sample - med) for sample in samples], 50.0)
    return {"median": med, "mad": mad, "samples": len(samples)}


def ratio_of(numerator, denominator):
    if numerator is None or denominator is None or denominator <= 0:
        return None
    return numerator / denominator


def copy_tree(source, destination):
    files = links = 0

    def walk(src, dst):
        nonlocal files, links
        os.makedirs(dst, exist_ok=True)
        with os.scandir(src) as entries:
            for entry in sorted(entries, key=lambda e: e.name):
                if entry.name in EXCLUDED:
                    continue
                if entry.is_symlink():
                    links += 1
                elif entry.is_dir(follow_symlinks=False):
                    walk(entry.path, os.path.join(dst, entry.name))
                elif entry.is_file(follow_symlinks=False):
                    shutil.copy(entry.path, os.path.join(dst, entry.name))
                    files += 1

    walk(source, destination)
    return files, links


# --- the load guard (load_guard.rs) ---------------------------------------

def cpu_times():
    with open("/proc/stat", encoding="ascii") as handle:
        for line in handle:
            fields = line.split()
            if fields and fields[0] == "cpu":
                user, nice, system, idle, iowait, irq, softirq, steal = (int(f) for f in fields[1:9])
                return user + nice + system + irq + softirq + steal, idle + iowait
    raise Failure("/proc/stat has no aggregate cpu line")


def load1():
    with open("/proc/loadavg", encoding="ascii") as handle:
        return float(handle.read().split()[0])


def build_processes():
    found = []
    for name in os.listdir("/proc"):
        if not name.isdigit():
            continue
        try:
            with open(f"/proc/{name}/comm", encoding="utf-8", errors="replace") as handle:
                comm = handle.read().rstrip("\n")
        except OSError:
            continue
        if comm in ("cargo", "rustc", "rustdoc", "clippy-driver") or comm.startswith("cargo-"):
            found.append(comm)
    return sorted(found)


def own_cpu():
    usage = resource.getrusage(resource.RUSAGE_SELF)
    return usage.ru_utime + usage.ru_stime


def sample_idle_cpus(cpus):
    busy0, idle0 = cpu_times()
    time.sleep(GUARD["sample_secs"])
    busy1, idle1 = cpu_times()
    total = (busy1 - busy0) + (idle1 - idle0)
    if total <= 0:
        raise Failure("the CPU counters of /proc/stat did not move over a sample")
    return (idle1 - idle0) / total * cpus


def quiet_start(cpus):
    started = time.monotonic()
    checks = []
    in_a_row = 0
    while True:
        load = load1()
        builds = build_processes()
        idle_fraction = sample_idle_cpus(cpus) / cpus
        passed = load < GUARD["start_load1_max"] and not builds and idle_fraction >= GUARD["start_idle_min"]
        checks.append({"load1": load, "idle_fraction": idle_fraction, "builds": builds, "passed": passed})
        in_a_row = in_a_row + 1 if passed else 0
        if in_a_row == GUARD["start_checks"]:
            break
        if time.monotonic() - started > GUARD["start_max_wait_secs"]:
            raise GuardShort(
                f"the host was not quiet for {GUARD['start_checks']} checks in a row within "
                f"{GUARD['start_max_wait_secs']:.0f} s, so nothing was timed (last check: {checks[-1]})")
        time.sleep(GUARD["start_interval_secs"])
    return {"checks": checks, "waited_secs": time.monotonic() - started}


def wait_before_run(cpus, saturating):
    fraction = GUARD["run_idle_fraction_saturating"] if saturating else GUARD["run_idle_fraction_partial"]
    required = float(int(cpus * fraction))
    started = time.monotonic()
    while True:
        load = load1()
        idle = sample_idle_cpus(cpus)
        if load < GUARD["run_load1_max"] and idle >= required:
            return {"load1": load, "idle_cpus": idle, "waited_ms": (time.monotonic() - started) * 1000.0}
        if time.monotonic() - started > GUARD["run_max_wait_secs"]:
            raise GuardShort(
                f"the host stayed busy for {GUARD['run_max_wait_secs']:.0f} s before a run (load {load:.2f}, "
                f"{idle:.1f} idle CPUs; a run needs load below {GUARD['run_load1_max']} and {required:.0f} idle CPUs)")


# --- running the binaries (ab.rs) -----------------------------------------

def child_env(threads):
    env = dict(os.environ)
    env.pop("CODEGRAPH_DIR", None)
    env["CODEGRAPH_NO_DAEMON"] = "1"
    env["CODEGRAPH_NO_WATCH"] = "1"
    env["CODEGRAPH_PHASE_TIMINGS"] = "1"
    if threads is None:
        env.pop(THREAD_ENV, None)
    else:
        env[THREAD_ENV] = str(threads)
    return env


def read_vmhwm(pid):
    try:
        with open(f"/proc/{pid}/status", encoding="ascii", errors="replace") as handle:
            for line in handle:
                if line.startswith("VmHWM:"):
                    return int(line.split()[1])
    except (OSError, ValueError, IndexError):
        return None
    return None


def spawn_measured(argv, cwd, env, stdout_path, stderr_path):
    with open(stdout_path, "wb") as out, open(stderr_path, "wb") as err:
        started = time.perf_counter()
        proc = subprocess.Popen(argv, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=err)
    pid = proc.pid
    peak = None
    killed = False
    while True:
        try:
            reaped, status, usage = os.wait4(pid, os.WNOHANG)
        except ChildProcessError as error:
            raise Failure(f"waiting for {argv}: {error}") from error
        if reaped == pid:
            break
        kb = read_vmhwm(pid)
        if kb is not None and (peak is None or kb > peak):
            peak = kb
        if not killed and time.perf_counter() - started > RUN_TIMEOUT_SECS:
            os.kill(pid, signal.SIGKILL)
            killed = True
        time.sleep(POLL_SECS)
    wall = time.perf_counter() - started
    proc.returncode = os.waitstatus_to_exitcode(status)
    if killed:
        exit_text = "timed out"
    elif os.WIFEXITED(status):
        exit_text = f"exit {os.WEXITSTATUS(status)}"
    else:
        exit_text = f"signal {os.WTERMSIG(status) if os.WIFSIGNALED(status) else '?'}"
    return {
        "ok": (not killed) and os.WIFEXITED(status) and os.WEXITSTATUS(status) == 0,
        "exit": exit_text,
        "wall_s": wall,
        "peak_rss_kb": peak,
        "cpu_s": usage.ru_utime + usage.ru_stime,
        "ru_maxrss_kb": usage.ru_maxrss,
    }


def tail(path, lines=40):
    try:
        with open(path, encoding="utf-8", errors="replace") as handle:
            return "".join(handle.readlines()[-lines:])
    except OSError:
        return ""


def parse_phases(path, command):
    phases = {}
    with open(path, encoding="utf-8", errors="replace") as handle:
        text = handle.read()
    for number, line in enumerate(text.split("\n"), 1):
        line = line.rstrip("\r")
        if not line.startswith(PHASE_TAG + "\t"):
            continue
        fields = line[len(PHASE_TAG) + 1:].split("\t")
        if len(fields) != 3 or fields[0] != command or not fields[1]:
            raise Failure(f"{path}:{number}: malformed phase line {line!r}")
        if fields[1] in phases:
            raise Failure(f"{path}:{number}: {fields[1]} reported twice")
        phases[fields[1]] = int(fields[2]) / 1000.0
    return phases


def synthesis_counts(phases):
    ran = reused = 0
    for phase in phases:
        if not phase.startswith("synthesis."):
            continue
        rest = phase[len("synthesis."):]
        if rest.endswith(".reused"):
            reused += 1
        elif rest not in SYNTHESIS_PARTS:
            ran += 1
    return ran, reused



def graph_diff(bench, left, right, out_path):
    with open(out_path, "wb") as out, open(out_path + ".stderr", "wb") as err:
        rc = subprocess.run([bench, "--graph-diff", left, right], stdin=subprocess.DEVNULL, stdout=out,
                            stderr=err, check=False).returncode
    state = {0: "identical", 1: "different"}.get(rc, "error")
    if state == "identical":
        os.remove(out_path)
    if os.path.getsize(out_path + ".stderr") == 0:
        os.remove(out_path + ".stderr")
    return state


def binary_info(path):
    version = subprocess.run([path, "--version"], stdin=subprocess.DEVNULL, capture_output=True, text=True,
                             timeout=30, check=False)
    return {"path": path, "sha256": sha256_file(path), "size_bytes": os.path.getsize(path),
            "version": version.stdout.strip().splitlines()[0] if version.returncode == 0 and version.stdout.strip() else None}


def environment():
    def field(path, key, separator):
        try:
            with open(path, encoding="utf-8") as handle:
                for line in handle:
                    if line.startswith(key):
                        return line.split(separator, 1)[1].strip().strip('"')
        except OSError:
            return None
        return None
    return {
        "cpu_model": field("/proc/cpuinfo", "model name", ":"),
        "logical_cpus": len(os.sched_getaffinity(0)),
        "memory_total_kb": int((field("/proc/meminfo", "MemTotal", ":") or "0 kB").split()[0]),
        "os": field("/etc/os-release", "PRETTY_NAME=", "="),
        "kernel": os.uname().release,
        "python": sys.version.split()[0],
        "rss_collector": "VmHWM of /proc/<pid>/status, polled every millisecond (KiB)",
    }


def arm_series(runs):
    measured = [run for run in runs if not run["warmup"] and not run.get("void")]
    walls = [run["wall_ms"] for run in measured]
    rss = [run["peak_rss_kb"] for run in measured if run["peak_rss_kb"] is not None]
    cpu = [run["cpu_ms"] for run in measured]
    foreign = [run["load"]["foreign_cpus"] for run in measured if run.get("load")]
    phase_ms = {}
    if measured:
        for phase in measured[0]["phase_ms"]:
            values = [run["phase_ms"][phase] for run in measured if phase in run["phase_ms"]]
            if len(values) == len(measured):
                phase_ms[phase] = summary(values)
    return {
        "runs": runs,
        "wall_ms": summary(walls),
        "peak_rss_kb": summary([float(v) for v in rss]) if len(rss) == len(measured) else None,
        "cpu_ms": summary(cpu),
        "foreign_cpus": summary(foreign) if len(foreign) == len(measured) and foreign else None,
        "phase_ms": phase_ms,
        "phase_names_consistent": len({tuple(sorted(run["phase_ms"])) for run in measured}) <= 1,
        "stdout_consistent": len({run["stdout_sha256"] for run in measured}) <= 1,
    }



# --- the first sync after the lane's VERSION change -------------------------

LANE_KEY = "go_heads_version"
EV_KEY = "indexed_with_extraction_version"
LANE_BEFORE = "1"
LANE_AFTER = "2"
LANE_RATIO_MAX = 1.10
CELLS = ["first_sync", "cold_init"]
LANE_ROWS = "go_heads:%"


def read_meta(db):
    """The index's markers, its go_heads lane rows and its row counts, read
    without touching the database (immutable=1 makes no -wal or -shm)."""
    con = sqlite3.connect(f"file:{db}?immutable=1", uri=True)
    try:
        markers = dict(con.execute("SELECT key, value FROM project_metadata WHERE key NOT LIKE '%:%'"))
        rows = con.execute(
            "SELECT key, value FROM project_metadata WHERE key LIKE ? ORDER BY key", (LANE_ROWS,)).fetchall()
        per_file = dict(con.execute(
            "SELECT substr(key, 1, instr(key, ':') - 1), COUNT(*) FROM project_metadata "
            "WHERE key LIKE '%:%' GROUP BY 1 ORDER BY 1"))
        counts = {table: con.execute(f"SELECT COUNT(*) FROM {table}").fetchone()[0]
                  for table in ("files", "nodes", "edges", "unresolved_refs")}
    finally:
        con.close()
    digest = hashlib.sha256()
    for key, value in rows:
        digest.update(key.encode() + b"\0" + value.encode() + b"\n")
    return {"markers": markers, "lane_rows": len(rows), "lane_rows_sha256": digest.hexdigest(),
            "per_file_rows": per_file, "counts": counts}


def folder_listing(folder):
    return sorted((entry.name, entry.stat(follow_symlinks=False).st_size)
                  for entry in os.scandir(folder))


def no_sidecars(folder, label):
    stray = [name for name, _ in folder_listing(folder) if name.endswith(("-wal", "-shm", "-journal"))]
    if stray:
        raise Failure(f"{label}: SQLite sidecars {stray} in {folder}")


def gen_golden(bench, db, out):
    gen = subprocess.run([bench, "--gen-golden", db, out], stdin=subprocess.DEVNULL,
                         capture_output=True, text=True, check=False)
    if gen.returncode != 0:
        raise Failure(f"bench --gen-golden {db} failed:\n{gen.stdout}\n{gen.stderr}")
    names = ("nodes.json", "edges.json", "refs.json", "files.json", "schema.sql")
    return {name: sha256_file(os.path.join(out, name)) for name in names if os.path.exists(os.path.join(out, name))}


def diff_rows(path):
    """The signed rows of a bench --graph-diff report: (surface, sign, row)."""
    rows = set()
    if not os.path.exists(path):
        return rows
    surface = None
    with open(path, encoding="utf-8") as handle:
        for line in handle:
            line = line.rstrip("\n")
            if line.startswith("@@ "):
                surface = line[3:].split(" ", 1)[0]
                continue
            if surface is not None and line[:2] in ("- ", "+ "):
                rows.add((surface, line[0], line[2:]))
    return rows


def by_surface(rows):
    out = {}
    for surface, sign, _ in rows:
        key = f"{surface} {sign}"
        out[key] = out.get(key, 0) + 1
    return dict(sorted(out.items()))


def parse_synced(stdout):
    # "Synced: 0 reindexed, 147 skipped (unchanged), 0 removed in 416ms"
    words = stdout.replace(",", " ").split()
    found = {}
    for index, word in enumerate(words):
        if word in ("reindexed", "skipped", "removed") and index > 0 and words[index - 1].isdigit():
            found[word] = int(words[index - 1])
    return found


def main():
    global RUN_TIMEOUT_SECS
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--baseline", required=True, help="the base build; it makes the index of (a)")
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--bench", required=True, help="bench binary for --graph-diff and --gen-golden")
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--corpus-commit", default=None)
    parser.add_argument("--source", required=True, help="the corpus's benchmark directory")
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--runs", type=int, default=6)
    parser.add_argument("--run-timeout-mins", type=float, default=30.0)
    parser.add_argument("--work", required=True, help="an empty or missing scratch folder")
    parser.add_argument("--out", required=True)
    parser.add_argument("--keep", required=True, help="folder for run logs and graph-diff outputs")
    parser.add_argument("--no-load-guard", action="store_true")
    parser.add_argument("--extra", action="append", default=[], metavar="NAME=BINARY",
                        help="an attribution build whose first sync on the same saved index is timed too (recorded)")
    parser.add_argument("--budget-mins", type=float, default=None,
                        help="stop starting runs when the cell would end past this many minutes from the start "
                             "(the convergence checks keep their share); the lane-only check is skipped when it "
                             "would not fit")
    args = parser.parse_args()
    started_at = time.monotonic()
    deadline = started_at + args.budget_mins * 60.0 if args.budget_mins else None
    if args.runs < 2:
        raise Failure("--runs counts the warm-up, so it is at least 2")
    RUN_TIMEOUT_SECS = args.run_timeout_mins * 60.0
    work = os.path.abspath(args.work)
    if os.path.exists(work) and os.listdir(work):
        raise Failure(f"{work} is not empty")
    os.makedirs(work, exist_ok=True)
    keep = os.path.abspath(args.keep)
    os.makedirs(keep, exist_ok=True)
    progress = open(os.path.join(keep, "rounds.jsonl"), "a", encoding="utf-8")
    cpus = len(os.sched_getaffinity(0))
    saturating = args.threads >= cpus
    guard_on = not args.no_load_guard
    baseline, candidate, bench = (os.path.abspath(p) for p in (args.baseline, args.candidate, args.bench))
    extras = {}
    for spec in args.extra:
        name, sep, path = spec.partition("=")
        if not sep or not name.isidentifier() or not path or f"first_sync_{name}" in CELLS or name in extras:
            raise Failure(f"--extra takes a new NAME=BINARY, not {spec!r}")
        extras[name] = os.path.abspath(path)
        CELLS.insert(len(CELLS) - 1, f"first_sync_{name}")
    first_binary = dict({"first_sync": candidate}, **{f"first_sync_{n}": b for n, b in extras.items()})
    env = child_env(args.threads)
    report = {
        "kind": "codegraph-lane-first-sync",
        "schema_version": 1,
        "argv": sys.argv,
        "environment": environment(),
        "settings": {
            "cells": {
                "first_sync": "<candidate> sync <project>, the project's .codegraph contents put back to the "
                              "base's index (go_heads_version 1) before every run",
                "cold_init": "<candidate> init <fresh copy of the corpus>",
                **{f"first_sync_{n}": f"<{n}> sync <project>, the same restore (attribution, recorded)" for n in extras},
            },
            "lane": {"key": LANE_KEY, "before": LANE_BEFORE, "after": LANE_AFTER},
            "env_set": {"CODEGRAPH_NO_DAEMON": "1", "CODEGRAPH_NO_WATCH": "1", "CODEGRAPH_PHASE_TIMINGS": "1",
                        THREAD_ENV: str(args.threads)},
            "env_removed": ["CODEGRAPH_DIR"],
            "threads": [args.threads],
            "runs": args.runs,
            "discarded_warmup_runs": 1,
            "order": "interleaved: even runs " + ", ".join(CELLS) + "; odd runs " + ", ".join(reversed(CELLS)),
            "run_timeout_secs": RUN_TIMEOUT_SECS,
            "line": {"first_sync_over_cold_init_wall_max": LANE_RATIO_MAX},
            "load_guard": dict(GUARD, logical_cpus=cpus) if guard_on else None,
            "saturating": saturating,
        },
        "baseline": binary_info(baseline),
        "candidate": binary_info(candidate),
        "extra_binaries": {n: binary_info(b) for n, b in extras.items()},
        "bench": {"path": bench, "sha256": sha256_file(bench)},
        "corpus": {"name": args.corpus, "commit": args.corpus_commit, "source": os.path.abspath(args.source)},
    }
    log(f"{args.corpus}: first sync of the candidate on the base's index against the candidate's cold init")

    # (a) the base's index, saved.
    lane_dir = os.path.join(work, "lane")
    project = os.path.join(lane_dir, "project")
    index_dir = os.path.join(project, ".codegraph")
    db = os.path.join(index_dir, "codegraph.db")
    state = os.path.join(work, "state-a")
    files, links = copy_tree(args.source, project)
    report["corpus"]["copied_files"], report["corpus"]["skipped_symlinks"] = files, links
    stem = os.path.join(keep, "a-base-init")
    measured = spawn_measured([baseline, "init", project], lane_dir, env, stem + ".stdout", stem + ".stderr")
    if not measured["ok"]:
        raise Failure(f"the base's init {measured['exit']}:\n{tail(stem + '.stderr')}")
    no_sidecars(index_dir, "after the base's init")
    meta_a = read_meta(db)
    if meta_a["markers"].get(LANE_KEY) != LANE_BEFORE:
        raise Failure(f"the base's index has {LANE_KEY} {meta_a['markers'].get(LANE_KEY)!r}, not {LANE_BEFORE!r}")
    os.makedirs(state)
    subprocess.run(["rsync", "-a", "--delete", index_dir + "/", state + "/"], check=True)
    os.sync()
    state_db_sha = sha256_file(os.path.join(state, "codegraph.db"))
    project_stat = os.stat(project)
    report["state_a"] = {
        "base_init": {"wall_s": measured["wall_s"], "cpu_s": measured["cpu_s"], "peak_rss_kb": measured["peak_rss_kb"],
                      "stdout": open(stem + ".stdout", encoding="utf-8", errors="replace").read().strip()},
        "meta": meta_a,
        "listing": folder_listing(state),
        "db_sha256": state_db_sha,
        "project_folder": {"dev": project_stat.st_dev, "ino": project_stat.st_ino},
    }
    log(f"(a) base init {measured['wall_s']:.2f} s; {LANE_KEY} {LANE_BEFORE}, EV {meta_a['markers'].get(EV_KEY)}, "
        f"{meta_a['lane_rows']} go_heads rows, counts {meta_a['counts']}; db sha256 {state_db_sha[:16]}")
    goldens = {"base_init": os.path.join(work, "golden-base-init")}
    report["canonical_sha256"] = {"base_init": gen_golden(bench, db, goldens["base_init"])}
    status = subprocess.run([candidate, "status", project, "--json"], cwd=lane_dir, env=env, stdin=subprocess.DEVNULL,
                            capture_output=True, text=True, check=False)
    with open(os.path.join(keep, "a-candidate-status.json"), "w", encoding="utf-8") as handle:
        handle.write(status.stdout)
    try:
        parsed = json.loads(status.stdout)
        report["state_a"]["candidate_status"] = {key: parsed.get(key) for key in (
            "initialized", "extractionStatus", "extractionStatusDetail", "indexedWithExtractionVersion",
            "extractionVersion") if key in parsed}
    except ValueError:
        report["state_a"]["candidate_status"] = {"exit": status.returncode, "unparsed": status.stdout[:400]}
    log(f"(a) the candidate's status of that index: {report['state_a']['candidate_status']}")

    def restore():
        subprocess.run(["rsync", "-a", "--delete", state + "/", index_dir + "/"], check=True)
        os.sync()
        if os.stat(project).st_ino != project_stat.st_ino:
            raise Failure("the project folder changed inode")
        if sha256_file(db) != state_db_sha:
            raise Failure("the restored database is not the saved one")
        found = read_meta(db)["markers"].get(LANE_KEY)
        if found != LANE_BEFORE:
            raise Failure(f"the restored index has {LANE_KEY} {found!r}")

    if guard_on:
        log("waiting for a quiet start")
        report["session_start"] = quiet_start(cpus)
        log(f"quiet start after {report['session_start']['waited_secs']:.0f} s")
    limit = GUARD["foreign_cpus_saturating"] if saturating else GUARD["foreign_cpus_partial"]
    series = {cell: [] for cell in CELLS}
    attempts = {cell: 0 for cell in CELLS}
    max_attempts = args.runs * (GUARD["max_attempts_factor"] if guard_on else 1)
    cold_root = os.path.join(work, "cold")

    def timed(cell, run, attempt):
        label = f"{cell}-{attempt:03d}"
        if cell in first_binary:
            restore()
            argv, cwd, command = [first_binary[cell], "sync", project], lane_dir, "sync"
        else:
            run_dir = os.path.join(cold_root, f"r{attempt:03d}")
            copy_tree(args.source, os.path.join(run_dir, "project"))
            os.sync()
            argv, cwd, command = [candidate, "init", os.path.join(run_dir, "project")], run_dir, "init"
        stem = os.path.join(keep, label)
        load = None
        if guard_on:
            gate = wait_before_run(cpus, saturating)
            busy0, _ = cpu_times()
            own0 = own_cpu()
        measured = spawn_measured(argv, cwd, env, stem + ".stdout", stem + ".stderr")
        if guard_on:
            busy1, _ = cpu_times()
            own = own_cpu() - own0
            busy = (busy1 - busy0) / TICKS
            foreign = max(busy - measured["cpu_s"] - own, 0.0) / max(measured["wall_s"], 1e-6)
            load = dict(gate, foreign_cpus=foreign)
        if not measured["ok"]:
            raise Failure(f"`{' '.join(argv)}` ({label}) {measured['exit']}:\n{tail(stem + '.stderr')}")
        phases = parse_phases(stem + ".stderr", command)
        printed = open(stem + ".stdout", encoding="utf-8", errors="replace").read().strip()
        void = None
        if load is not None and run > 0 and load["foreign_cpus"] > limit:
            void = f"{load['foreign_cpus']:.2f} foreign CPUs, over the {limit} limit"
        ran, reused = synthesis_counts(phases)
        sample = {
            "run": attempt,
            "round": run,
            "warmup": run == 0,
            "wall_ms": measured["wall_s"] * 1000.0,
            "peak_rss_kb": measured["peak_rss_kb"],
            "ru_maxrss_kb": measured["ru_maxrss_kb"],
            "cpu_ms": measured["cpu_s"] * 1000.0,
            "phase_ms": phases,
            "synthesis_steps_ran": ran,
            "synthesis_steps_reused": reused,
            "stdout": printed,
            "stdout_sha256": hashlib.sha256(printed.split(" in ")[0].encode()).hexdigest(),
            "load": load,
            "void": void,
        }
        if cell in first_binary:
            after = read_meta(db)
            sample["synced"] = parse_synced(printed)
            sample["lane_after"] = after["markers"].get(LANE_KEY)
            sample["lane_rows_after"] = after["lane_rows"]
            sample["lane_rows_sha256_after"] = after["lane_rows_sha256"]
            sample["counts_after"] = after["counts"]
            sample["markers_moved"] = sorted(key for key in set(meta_a["markers"]) | set(after["markers"])
                                             if meta_a["markers"].get(key) != after["markers"].get(key))
            if sample["lane_after"] != LANE_AFTER:
                raise Failure(f"{label}: after the sync {LANE_KEY} is {sample['lane_after']!r}")
        else:
            cold_db = os.path.join(run_dir, "project", ".codegraph", "codegraph.db")
            if not os.path.isfile(cold_db):
                raise Failure(f"{label}: init exited 0 but made no database")
            after = read_meta(cold_db)
            sample["lane_after"] = after["markers"].get(LANE_KEY)
            sample["counts_after"] = after["counts"]
            shutil.rmtree(run_dir)
        log(f"  {cell} run {run + 1}/{args.runs} (attempt {attempt}): {sample['wall_ms']:.1f} ms, peak RSS "
            f"{sample['peak_rss_kb']} KiB, CPU {sample['cpu_ms']:.0f} ms, foreign "
            f"{load['foreign_cpus'] if load else None}; {printed.splitlines()[-1] if printed else ''}"
            f"{' (warm-up)' if run == 0 else ''}{f' (void: {void})' if void else ''}")
        return sample

    for run in range(args.runs):
        order = CELLS if run % 2 == 0 else tuple(reversed(CELLS))
        for cell in order:
            while True:
                attempts[cell] += 1
                if attempts[cell] > max_attempts:
                    raise GuardShort(f"{cell} run {run + 1}/{args.runs}: the load guard voided too many runs; "
                                     f"{max_attempts} attempts left the cell short of {args.runs} valid runs")
                if deadline is not None:
                    done = {name: [s["wall_ms"] / 1000.0 for s in series[name]] for name in CELLS}
                    guess = lambda name: max(done[name]) if done[name] else 0.0
                    # This run, the rest of the round, and the convergence
                    # share: a fresh init, a second sync, four goldens and
                    # their diffs.
                    need = guess(cell) * 1.2 + 2.5 * guess("cold_init") + 300.0
                    if time.monotonic() + need > deadline:
                        report["stopped_for_time"] = {
                            "before": f"{cell} run {run + 1}/{args.runs}",
                            "elapsed_secs": time.monotonic() - started_at,
                            "needed_secs": need,
                            "budget_secs": args.budget_mins * 60.0,
                        }
                        log(f"stopping for time before {cell} run {run + 1}: {report['stopped_for_time']}")
                        attempts[cell] -= 1
                        break
                sample = timed(cell, run, attempts[cell])
                series[cell].append(sample)
                progress.write(json.dumps(dict(sample, cell=cell), sort_keys=True) + "\n")
                progress.flush()
                if sample["void"] is None:
                    break
                log(f"  {cell} run {run + 1}: void, running again")
            if "stopped_for_time" in report:
                break
        if "stopped_for_time" in report:
            break

    cell = {"threads": args.threads, "first_sync": arm_series(series["first_sync"]),
            "cold_init": arm_series(series["cold_init"])}
    for n in extras:
        cell[f"first_sync_{n}"] = arm_series(series[f"first_sync_{n}"])
    med = lambda s, key: s[key]["median"] if s[key] else None
    sync_med = med(cell["first_sync"], "wall_ms")
    init_med = med(cell["cold_init"], "wall_ms")
    cell["ratio"] = {
        "wall_ms": ratio_of(sync_med, init_med),
        "peak_rss_kb": ratio_of(med(cell["first_sync"], "peak_rss_kb"), med(cell["cold_init"], "peak_rss_kb")),
        "cpu_ms": ratio_of(med(cell["first_sync"], "cpu_ms"), med(cell["cold_init"], "cpu_ms")),
    }
    cell["ratio_r3"] = {key: r3(value) for key, value in cell["ratio"].items()}
    cell["extra"] = {}
    for n in extras:
        e = cell[f"first_sync_{n}"]
        cell["extra"][n] = {
            "over_cold_init_r3": {key: r3(ratio_of(med(e, key), med(cell["cold_init"], key)))
                                  for key in ("wall_ms", "peak_rss_kb", "cpu_ms")},
            "over_candidate_first_sync_r3": {key: r3(ratio_of(med(e, key), med(cell["first_sync"], key)))
                                             for key in ("wall_ms", "peak_rss_kb", "cpu_ms")},
        }
    cell["voids"] = {name: sum(1 for s in series[name] if s["void"]) for name in CELLS}
    cell["line_ok"] = cell["ratio_r3"]["wall_ms"] is not None and cell["ratio_r3"]["wall_ms"] <= LANE_RATIO_MAX
    report["cell"] = cell
    cell["counted"] = {name: (cell[name]["wall_ms"] or {}).get("samples", 0) for name in CELLS}
    log(f"{args.corpus}: first sync {cell['first_sync']['wall_ms']}, cold init {cell['cold_init']['wall_ms']}, "
        f"ratio {cell['ratio_r3']['wall_ms']} (line {LANE_RATIO_MAX}): {'pass' if cell['line_ok'] else 'over'}; "
        f"counted {cell['counted']}, voids {cell['voids']}")

    # Convergence. An attribution cell may have run last, so the saved index
    # is put back and the candidate's first sync runs once more (untimed);
    # the project then holds the candidate's first sync's index.
    conv = {}
    restore()
    stem = os.path.join(keep, "z-candidate-first-sync")
    measured = spawn_measured([candidate, "sync", project], lane_dir, env, stem + ".stdout", stem + ".stderr")
    if not measured["ok"]:
        raise Failure(f"the candidate's untimed first sync {measured['exit']}:\n{tail(stem + '.stderr')}")
    conv["untimed_first_sync"] = {"wall_ms": measured["wall_s"] * 1000.0,
                                  "stdout": open(stem + ".stdout", encoding="utf-8", errors="replace").read().strip(),
                                  "lane_after": read_meta(db)["markers"].get(LANE_KEY)}
    goldens["first_sync"] = os.path.join(work, "golden-first-sync")
    report["canonical_sha256"]["first_sync"] = gen_golden(bench, db, goldens["first_sync"])
    fresh_dir = os.path.join(work, "fresh")
    fresh = os.path.join(fresh_dir, "project")
    copy_tree(args.source, fresh)
    stem = os.path.join(keep, "z-candidate-fresh-init")
    measured = spawn_measured([candidate, "init", fresh], fresh_dir, env, stem + ".stdout", stem + ".stderr")
    if not measured["ok"]:
        raise Failure(f"the candidate's fresh init {measured['exit']}:\n{tail(stem + '.stderr')}")
    fresh_db = os.path.join(fresh, ".codegraph", "codegraph.db")
    goldens["candidate_init"] = os.path.join(work, "golden-candidate-init")
    report["canonical_sha256"]["candidate_init"] = gen_golden(bench, fresh_db, goldens["candidate_init"])
    report["fresh_candidate_meta"] = read_meta(fresh_db)
    pairs = {
        "first_sync_vs_candidate_init": ("first_sync", "candidate_init"),
        "base_init_vs_candidate_init": ("base_init", "candidate_init"),
        "base_init_vs_first_sync": ("base_init", "first_sync"),
    }
    paths = {}
    for name, (left, right) in pairs.items():
        paths[name] = os.path.join(keep, f"{name}.graph-diff.txt")
        conv[name] = graph_diff(bench, goldens[left], goldens[right], paths[name])
    left_over = diff_rows(paths["first_sync_vs_candidate_init"])
    whole = diff_rows(paths["base_init_vs_candidate_init"])
    conv["rows"] = {
        "first_sync_vs_candidate_init": len(left_over),
        "base_init_vs_candidate_init": len(whole),
        "left_over_in_base_vs_candidate": len(left_over & whole),
        "left_over_not_in_base_vs_candidate": len(left_over - whole),
        "closed_by_the_first_sync": len(whole - left_over),
        "left_over_by_surface": by_surface(left_over),
        "closed_by_surface": by_surface(whole - left_over),
        "not_in_base_vs_candidate_by_surface": by_surface(left_over - whole),
        "not_in_base_vs_candidate_sample": sorted(left_over - whole)[:20],
    }
    log(f"convergence: first sync vs candidate fresh init {conv['first_sync_vs_candidate_init']}; "
        f"{conv['rows']['first_sync_vs_candidate_init']} rows left, {conv['rows']['left_over_in_base_vs_candidate']} "
        f"of them in base-vs-candidate, {conv['rows']['left_over_not_in_base_vs_candidate']} not; "
        f"{conv['rows']['closed_by_the_first_sync']} closed")
    # A second sync with nothing changed keeps the synced graph.
    stem = os.path.join(keep, "z-second-sync")
    measured = spawn_measured([candidate, "sync", project], lane_dir, env, stem + ".stdout", stem + ".stderr")
    if not measured["ok"]:
        raise Failure(f"the second sync {measured['exit']}:\n{tail(stem + '.stderr')}")
    goldens["second_sync"] = os.path.join(work, "golden-second-sync")
    report["canonical_sha256"]["second_sync"] = gen_golden(bench, db, goldens["second_sync"])
    conv["second_sync"] = {
        "wall_ms": measured["wall_s"] * 1000.0,
        "stdout": open(stem + ".stdout", encoding="utf-8", errors="replace").read().strip(),
        "vs_first_sync": graph_diff(bench, goldens["first_sync"], goldens["second_sync"],
                                    os.path.join(keep, "first_sync_vs_second_sync.graph-diff.txt")),
        "phase_ms": parse_phases(stem + ".stderr", "sync"),
    }
    log(f"second sync with nothing changed: {conv['second_sync']['stdout']}; vs the first sync's graph "
        f"{conv['second_sync']['vs_first_sync']}")
    # The lane by itself: the candidate's own fresh index with the marker set
    # back, synced, against that same fresh init.
    lane_only = {}
    first_sync_s = max([s["wall_ms"] / 1000.0 for s in series["first_sync"]] or [0.0])
    if deadline is not None and time.monotonic() + first_sync_s * 1.3 + 60.0 > deadline:
        lane_only["skipped"] = f"not enough time left for one more first sync ({first_sync_s:.0f} s)"
    try:
        if "skipped" in lane_only:
            raise Failure(lane_only["skipped"])
        fresh_index = os.path.join(fresh, ".codegraph")
        no_sidecars(fresh_index, "the candidate's fresh index")
        con = sqlite3.connect(fresh_db)
        with con:
            con.execute("UPDATE project_metadata SET value = ? WHERE key = ?", (LANE_BEFORE, LANE_KEY))
        con.close()
        no_sidecars(fresh_index, "after setting the marker back")
        lane_only["marker_before"] = read_meta(fresh_db)["markers"].get(LANE_KEY)
        stem = os.path.join(keep, "z-lane-only-sync")
        measured = spawn_measured([candidate, "sync", fresh], fresh_dir, env, stem + ".stdout", stem + ".stderr")
        lane_only["exit"] = measured["exit"]
        lane_only["wall_ms"] = measured["wall_s"] * 1000.0
        lane_only["stdout"] = open(stem + ".stdout", encoding="utf-8", errors="replace").read().strip()
        if measured["ok"]:
            lane_only["phase_ms"] = parse_phases(stem + ".stderr", "sync")
            lane_only["marker_after"] = read_meta(fresh_db)["markers"].get(LANE_KEY)
            goldens["lane_only"] = os.path.join(work, "golden-lane-only")
            report["canonical_sha256"]["lane_only"] = gen_golden(bench, fresh_db, goldens["lane_only"])
            lane_only["vs_candidate_init"] = graph_diff(bench, goldens["candidate_init"], goldens["lane_only"],
                                                        os.path.join(keep, "lane_only_vs_candidate_init.graph-diff.txt"))
    except (Failure, sqlite3.Error, OSError) as error:
        lane_only["error"] = str(error)
    conv["lane_only"] = lane_only
    log(f"lane by itself (fresh candidate index, marker set back to {LANE_BEFORE}, synced): {lane_only}")
    report["convergence"] = conv
    report["elapsed_secs"] = time.monotonic() - started_at
    progress.close()
    with open(args.out, "w", encoding="utf-8") as handle:
        json.dump(report, handle, indent=1, sort_keys=True)
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except GuardShort as error:
        log(f"load guard: {error}")
        sys.exit(EXIT_GUARD_SHORT)
    except Failure as error:
        log(f"failed: {error}")
        sys.exit(1)
