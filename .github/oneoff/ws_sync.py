#!/usr/bin/env python3
"""One-off measurement, never merged: A/B timing of `codegraph sync` after a
scripted change of the tree, for the changes bench --ab has no op for.

  nochange          a sync with nothing changed (the CLI's full sync still
                    reads every control input again)
  coldinit          (PR-CEXT1) no sync at all: each run copies the source
                    afresh (untimed; no .git, .codegraph or .codegraph-wsl,
                    symlinks skipped) and times `<binary> init <copy>`, as
                    bench --ab --op init does (ab.rs timed_init), for a
                    generated tree that is no registry corpus; one cell, no
                    convergence check: the warm-up init's graph against the
                    last one of the same arm, and the baseline's last
                    against the candidate's, recorded under
                    "coldinit_graphs"
  mkdir:<path>      a new empty folder at <path>
  manifest:<path>   a new file at <path> holding --manifest-text; its missing
                    parent folders are created with it
  edit:<path>       the existing file <path> with its one occurrence of
                    --edit-old replaced by --edit-new (the change), and its
                    original bytes written back (taking the change back);
                    with --time-revert the sync after taking the change back
                    is timed too, as a second cell ("revert")
  delevery:<step>   (PR-GO1 round 3) every <step>th .go file of the copy in
                    path order (byte order of the project-relative path;
                    .git, .codegraph and .codegraph-wsl skipped), the
                    first one first, removed (the change) and written back
                    with the same bytes and mode (taking the change back);
                    with --time-revert the sync after writing them back is
                    timed too ("revert"), and the graph after it must equal
                    the first init (as for edit:)
  add:<path>        a new source file at <path> holding --add-text (for
                    PR-MOCKS: a Jest manual mock beside the module it
                    stands in for); its missing parent folders are created
                    with it, and the file and those folders are removed to
                    take the change back; with --time-revert the sync after
                    the removal is timed too ("revert"), and the graph after
                    the removal must equal the first init (as for edit:)

<path> is project-relative with `/`. The method is bench --ab's
(crates/codegraph-bench/src/ab.rs and load_guard.rs of the candidate tree):

- each binary indexes its own copy of the corpus (no .git, .codegraph or
  .codegraph-wsl at any depth, symlinks skipped) with an untimed `init`, then
  runs one untimed warm-up `sync`;
- run r of the cell starts with arm r mod 2 (the baseline on even runs); run 0
  is a warm-up left out of the statistics; with --extra NAME=BINARY
  (attribution arms, recorded and never judged) every run times them between
  the two judged arms: even runs the baseline, the extra arms in the order
  given, the candidate; odd runs the candidate, the extra arms in reverse
  order, the baseline (so the judged pair keeps the same order as without
  extra arms); each extra arm has its own copy, init, warm-up sync, load
  guard voids and convergence checks like the judged arms, and its medians
  and its ratios to the baseline are reported under "extra" and
  "extra_ratio_r3" of each cell;
- every attempt makes the change (untimed), times `<binary> sync <project>`,
  then takes the change back and runs an untimed `sync`, so every timed sync
  starts from the same tree and index and sees the same change; with
  --time-revert that second sync is timed as well (cell "revert"), and a void
  run of either sync voids both and the pair runs again;
- every timed sync also records the largest size its project's
  .codegraph/codegraph.db-wal reached (polled with VmHWM; round 3) and the
  database's size after it;
- every child runs with RAYON_NUM_THREADS=<threads>, CODEGRAPH_NO_DAEMON=1,
  CODEGRAPH_NO_WATCH=1 and CODEGRAPH_PHASE_TIMINGS=1, without CODEGRAPH_DIR,
  stdin from /dev/null, in the arm's own folder; the wall time runs from just
  before the spawn to the poll that sees the exit; the peak RSS is the child's
  VmHWM polled every millisecond; the CPU time is wait4's;
- the load guard has bench's standard limits (the two foreign-CPU limits can
  be set with --guard-max-foreign-saturating/--guard-max-foreign-partial, as
  bench's flags of the same names; OD-B100's local values are 3.0 and 6.0): a quiet start of three checks
  20 s apart (1-minute load below 3, 90% idle over a 1 s sample, no cargo,
  rustc, rustdoc or clippy-driver), before each run a 1-minute load below 8 and
  7/8 of the CPUs idle over a 1 s sample (3/4 when the threads do not cover
  every CPU), and a run whose foreign CPUs (the busy CPU time of the run less
  the child's and the harness's, over its wall time) exceed 0.5 (2 when the
  threads do not cover every CPU) is void and runs again, each binary at most
  twice the requested runs;
- at the end each arm makes the change once more and syncs (untimed); that
  graph must equal a fresh `init` of a copy of the same tree (bench
  --graph-diff exit 0). The harness also compares that graph with the arm's
  first init, takes the change back, syncs, and compares again (recorded, not
  required, except for edit:<path> and add:<path>, where the tree after taking
  the change back is the first init's tree byte for byte, so that graph must
  equal the first init too).

Exit status: 0 with a report; 2 with a report when a synced graph of the
baseline or the candidate differs from the fresh init of the same tree (an
extra arm's convergence is recorded only); 3 when the load guard left the cell short (no
report; the caller may run it again); 1 on any other failure, without a report.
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


def file_size(path):
    try:
        return os.stat(path).st_size
    except OSError:
        return None


def spawn_measured(argv, cwd, env, stdout_path, stderr_path, wal_path=None):
    with open(stdout_path, "wb") as out, open(stderr_path, "wb") as err:
        started = time.perf_counter()
        proc = subprocess.Popen(argv, cwd=cwd, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=err)
    pid = proc.pid
    peak = None
    wal_peak = None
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
        if wal_path is not None:
            size = file_size(wal_path)
            if size is not None and (wal_peak is None or size > wal_peak):
                wal_peak = size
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
        "wal_peak_bytes": wal_peak,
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


class Arm:
    def __init__(self, index, name, binary, directory, threads):
        self.index = index
        self.name = name
        self.binary = binary
        self.dir = directory
        self.project = os.path.join(directory, "project")
        self.threads = threads
        self.untimed = 0

    def run_untimed(self, command, project=None):
        self.untimed += 1
        stem = os.path.join(self.dir, f"untimed-{self.untimed:03d}-{command}")
        result = spawn_measured([self.binary, command, project or self.project], self.dir,
                                child_env(self.threads), stem + ".stdout", stem + ".stderr")
        if not result["ok"]:
            raise Failure(f"`{self.binary} {command}` ({self.name}) {result['exit']}:\n{tail(stem + '.stderr')}")
        with open(stem + ".stdout", encoding="utf-8", errors="replace") as handle:
            printed = handle.read()
        os.remove(stem + ".stdout")
        os.remove(stem + ".stderr")
        return printed, result

    def db(self, project=None):
        return os.path.join(project or self.project, ".codegraph", "codegraph.db")


class Change:
    def __init__(self, spec, manifest_text, edit_old=None, edit_new=None, add_text=None):
        self.spec = spec
        self.step = None
        if spec in ("nochange", "coldinit"):
            self.kind, self.path = spec, None
        elif spec.startswith("delevery:"):
            step = spec.partition(":")[2]
            if not step.isdigit() or int(step) < 2:
                raise Failure(f"delevery:<step> takes a whole number of at least 2, not {spec!r}")
            self.kind, self.path, self.step = "delevery", None, int(step)
        else:
            kind, _, path = spec.partition(":")
            if kind not in ("mkdir", "manifest", "edit", "add") or not path:
                raise Failure(f"--op is nochange, coldinit, mkdir:<path>, manifest:<path>, edit:<path>, add:<path> or delevery:<step>, not {spec!r}")
            parts = path.split("/")
            if path.startswith("/") or any(part in ("", ".", "..") for part in parts):
                raise Failure(f"{path!r} is not a plain project-relative path")
            self.kind, self.path = kind, path
        if self.kind == "edit":
            if not edit_old or edit_new is None or edit_old == edit_new:
                raise Failure("edit:<path> needs --edit-old and a different --edit-new")
        if self.kind == "add" and not add_text:
            raise Failure("add:<path> needs a non-empty --add-text")
        self.text = add_text if self.kind == "add" else manifest_text
        self.edit_old, self.edit_new = edit_old, edit_new
        self.original = {}
        self.created = []
        self.deleted = {}

    def describe(self):
        if self.kind == "nochange":
            return "nothing changes before the sync"
        if self.kind == "coldinit":
            return "each run times `init` of a fresh copy of the source (no sync)"
        if self.kind == "mkdir":
            return f"a new empty folder {self.path} is created before the sync and removed after it"
        if self.kind == "delevery":
            return (f"every {self.step}th .go file in path order (byte order), the first one first, is removed "
                    "before the sync and written back (same bytes and mode) after it")
        if self.kind == "edit":
            return (f"in {self.path} the one occurrence of {self.edit_old!r} becomes {self.edit_new!r} before the "
                    "sync, and the file's original bytes are written back after it")
        if self.kind == "add":
            return (f"a new source file {self.path} ({len(self.text.encode('utf-8'))} bytes, sha256 "
                    f"{hashlib.sha256(self.text.encode('utf-8')).hexdigest()}) is created (with its missing parent "
                    "folders) before the sync and removed (with those folders) after it")
        return (f"a new file {self.path} holding {self.text!r} is created (with its missing parent folders) "
                "before the sync and removed (with those folders) after it")

    def go_files(self, project):
        files = []
        for here, dirs, names in os.walk(project):
            dirs[:] = sorted(d for d in dirs if d not in EXCLUDED and not os.path.islink(os.path.join(here, d)))
            for name in names:
                full = os.path.join(here, name)
                if name.endswith(".go") and os.path.isfile(full) and not os.path.islink(full):
                    files.append(os.path.relpath(full, project).replace(os.sep, "/"))
        return sorted(files, key=lambda rel: rel.encode("utf-8"))

    def check(self, project):
        if self.kind == "nochange":
            return
        if self.kind == "delevery":
            files = self.go_files(project)
            held = files[0::self.step]
            if not held:
                raise Failure("delevery: the corpus holds no .go file")
            kept = {}
            for rel in held:
                full = os.path.join(project, *rel.split("/"))
                with open(full, "rb") as handle:
                    kept[rel] = (handle.read(), os.stat(full).st_mode & 0o7777)
            self.deleted[project] = kept
            self.go_total = len(files)
            return
        target = os.path.join(project, *self.path.split("/"))
        if self.kind == "edit":
            if not os.path.isfile(target) or os.path.islink(target):
                raise Failure(f"{self.path} is not a regular file of the corpus")
            with open(target, "rb") as handle:
                data = handle.read()
            found = data.count(self.edit_old.encode("utf-8"))
            if found != 1:
                raise Failure(f"{self.path} holds {self.edit_old!r} {found} times, not once")
            self.original[project] = data
            return
        if os.path.lexists(target):
            raise Failure(f"{self.path} already exists in the corpus")
        if self.kind == "mkdir" and not os.path.isdir(os.path.dirname(target)):
            raise Failure(f"the folder that should hold {self.path} does not exist")

    def edited_bytes(self, project):
        data = self.original[project]
        return data.replace(self.edit_old.encode("utf-8"), self.edit_new.encode("utf-8"), 1)

    def apply(self, project):
        if self.kind == "nochange":
            return
        if self.kind == "delevery":
            for rel, (data, _mode) in self.deleted[project].items():
                full = os.path.join(project, *rel.split("/"))
                with open(full, "rb") as handle:
                    if handle.read() != data:
                        raise Failure(f"{rel} is not at its original bytes before the change")
                os.remove(full)
            return
        target = os.path.join(project, *self.path.split("/"))
        if self.kind == "edit":
            with open(target, "rb") as handle:
                if handle.read() != self.original[project]:
                    raise Failure(f"{self.path} is not at its original bytes before the change")
            with open(target, "wb") as handle:
                handle.write(self.edited_bytes(project))
            return
        if self.kind == "mkdir":
            os.mkdir(target)
            return
        self.created = []
        parent = os.path.dirname(target)
        missing = []
        while not os.path.isdir(parent):
            missing.append(parent)
            parent = os.path.dirname(parent)
        for folder in reversed(missing):
            os.mkdir(folder)
            self.created.append(folder)
        with open(target, "w", encoding="utf-8") as handle:
            handle.write(self.text)

    def revert(self, project):
        if self.kind == "nochange":
            return
        if self.kind == "delevery":
            for rel, (data, mode) in self.deleted[project].items():
                full = os.path.join(project, *rel.split("/"))
                if os.path.lexists(full):
                    raise Failure(f"{rel} exists before taking the change back")
                with open(full, "wb") as handle:
                    handle.write(data)
                os.chmod(full, mode)
            return
        target = os.path.join(project, *self.path.split("/"))
        if self.kind == "edit":
            with open(target, "rb") as handle:
                if handle.read() != self.edited_bytes(project):
                    raise Failure(f"{self.path} is not at its changed bytes before taking the change back")
            with open(target, "wb") as handle:
                handle.write(self.original[project])
            return
        if self.kind == "mkdir":
            os.rmdir(target)
            return
        os.remove(target)
        for folder in reversed(self.created):
            os.rmdir(folder)
        self.created = []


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


def coldinit(args, arms, report, cpus, saturating, guard_on, keep):
    """--op coldinit: see the module docstring."""
    for arm in arms:
        os.makedirs(arm.dir)
    if guard_on:
        log("waiting for a quiet start")
        report["session_start"] = quiet_start(cpus)
        log(f"quiet start after {report['session_start']['waited_secs']:.0f} s")
    series = [[] for _ in arms]
    attempts = [0 for _ in arms]
    kept = {arm.index: {} for arm in arms}
    max_attempts = args.runs * (GUARD["max_attempts_factor"] if guard_on else 1)
    limit = GUARD["foreign_cpus_saturating"] if saturating else GUARD["foreign_cpus_partial"]

    def timed_init(arm, run, attempt):
        run_dir = os.path.join(arm.dir, f"run-{attempt:03d}")
        project = os.path.join(run_dir, "project")
        os.makedirs(run_dir)
        files, links = copy_tree(args.source, project)
        report["corpus"]["copied_files"], report["corpus"]["skipped_symlinks"] = files, links
        stem = os.path.join(run_dir, "init")
        load = None
        if guard_on:
            gate = wait_before_run(cpus, saturating)
            busy0, _ = cpu_times()
            own0 = own_cpu()
        db = os.path.join(project, ".codegraph", "codegraph.db")
        measured = spawn_measured([arm.binary, "init", project], run_dir, child_env(args.threads),
                                  stem + ".stdout", stem + ".stderr", wal_path=db + "-wal")
        if guard_on:
            busy1, _ = cpu_times()
            own = own_cpu() - own0
            busy = (busy1 - busy0) / TICKS
            foreign = max(busy - measured["cpu_s"] - own, 0.0) / max(measured["wall_s"], 1e-6)
            load = dict(gate, foreign_cpus=foreign)
        if not measured["ok"]:
            raise Failure(f"`{arm.binary} init` ({arm.name}, attempt {attempt}) {measured['exit']}:\n"
                          f"{tail(stem + '.stderr')}")
        if not os.path.isfile(db):
            raise Failure(f"`{arm.binary} init` exited 0 but wrote no {db}")
        phases = parse_phases(stem + ".stderr", "init")
        with open(stem + ".stdout", "rb") as handle:
            printed = handle.read()
        void = None
        if load is not None and run > 0 and load["foreign_cpus"] > limit:
            void = f"{load['foreign_cpus']:.2f} foreign CPUs, over the {limit} limit"
        sample = {
            "run": attempt,
            "warmup": run == 0,
            "wall_ms": measured["wall_s"] * 1000.0,
            "peak_rss_kb": measured["peak_rss_kb"],
            "ru_maxrss_kb": measured["ru_maxrss_kb"],
            "cpu_ms": measured["cpu_s"] * 1000.0,
            "phase_ms": phases,
            "wal_peak_bytes": measured["wal_peak_bytes"],
            "db_bytes_after": file_size(db),
            "stdout": printed.decode("utf-8", "replace").strip(),
            "stdout_sha256": hashlib.sha256(
                printed.decode("utf-8", "replace").split(" in ")[0].encode()).hexdigest(),
            "load": load,
            "void": void,
        }
        if keep:
            for suffix in (".stdout", ".stderr"):
                shutil.copy(stem + suffix, os.path.join(keep, f"{arm.name}-init-{attempt:03d}{suffix}"))
        log(f"  {arm.name} init run {run + 1}/{args.runs} (attempt {attempt}): {sample['wall_ms']:.1f} ms, "
            f"peak RSS {sample['peak_rss_kb']} KiB{' (warm-up)' if run == 0 else ''}{f' (void: {void})' if void else ''}")
        return sample, run_dir

    for run in range(args.runs):
        order = [0, 1] if run % 2 == 0 else [1, 0]
        for arm_index in order:
            arm = arms[arm_index]
            while True:
                attempts[arm_index] += 1
                attempt = attempts[arm_index]
                if attempt > max_attempts:
                    raise GuardShort(
                        f"{arm.name} run {run + 1}/{args.runs}: the load guard voided too many runs; "
                        f"{max_attempts} attempts left the cell short of {args.runs} valid runs")
                sample, run_dir = timed_init(arm, run, attempt)
                series[arm_index].append(sample)
                if run == 0 and "warmup" not in kept[arm_index]:
                    kept[arm_index]["warmup"] = run_dir
                else:
                    if "last" in kept[arm_index]:
                        shutil.rmtree(kept[arm_index]["last"])
                    kept[arm_index]["last"] = run_dir
                if sample["void"] is None:
                    break
                log(f"  {arm.name} run {run + 1}: void, running again")

    cell = {"threads": args.threads, "baseline": arm_series(series[0]), "candidate": arm_series(series[1])}
    base_rss = cell["baseline"]["peak_rss_kb"]["median"] if cell["baseline"]["peak_rss_kb"] else None
    cand_rss = cell["candidate"]["peak_rss_kb"]["median"] if cell["candidate"]["peak_rss_kb"] else None
    cell["ratio"] = {
        "wall_ms": ratio_of(cell["candidate"]["wall_ms"]["median"], cell["baseline"]["wall_ms"]["median"]),
        "peak_rss_kb": ratio_of(cand_rss, base_rss),
        "cpu_ms": ratio_of(cell["candidate"]["cpu_ms"]["median"], cell["baseline"]["cpu_ms"]["median"]),
    }
    cell["ratio_r3"] = {key: r3(value) for key, value in cell["ratio"].items()}
    report["cell"] = cell
    db = lambda run_dir: os.path.join(run_dir, "project", ".codegraph", "codegraph.db")
    folder = keep or args.work
    graphs = {}
    for arm in arms:
        k = kept[arm.index]
        graphs[f"{arm.name}_warmup_vs_last"] = graph_diff(
            args.bench, db(k["warmup"]), db(k["last"]),
            os.path.join(folder, f"{arm.name}-warmup-vs-last.graph-diff.txt"))
    graphs["baseline_vs_candidate_last"] = graph_diff(
        args.bench, db(kept[0]["last"]), db(kept[1]["last"]),
        os.path.join(folder, "baseline-vs-candidate-last.graph-diff.txt"))
    report["coldinit_graphs"] = graphs
    with open(args.out, "w", encoding="utf-8") as handle:
        json.dump(report, handle, indent=1, sort_keys=True)
    b, c = cell["baseline"], cell["candidate"]
    log(f"{args.corpus} coldinit: baseline {b['wall_ms']['median']:.1f} ms (MAD {b['wall_ms']['mad']:.1f}), "
        f"candidate {c['wall_ms']['median']:.1f} ms (MAD {c['wall_ms']['mad']:.1f}), wall {cell['ratio_r3']['wall_ms']}, "
        f"RSS {cell['ratio_r3']['peak_rss_kb']}, graphs {graphs}")
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--baseline", required=True)
    parser.add_argument("--candidate", required=True)
    parser.add_argument("--bench", required=True, help="bench binary for --graph-diff and --gen-golden")
    parser.add_argument("--corpus", required=True)
    parser.add_argument("--corpus-commit", default=None)
    parser.add_argument("--source", required=True, help="the corpus's benchmark directory")
    parser.add_argument("--op", required=True)
    parser.add_argument("--manifest-text", default='{"type":"module"}\n')
    parser.add_argument("--add-text", default=None, help="add:<path>: the new file's text")
    parser.add_argument("--add-text-file", default=None, help="add:<path>: a file holding the new file's text")
    parser.add_argument("--edit-old", default=None, help="edit:<path>: the text replaced (exactly once in the file)")
    parser.add_argument("--edit-new", default=None, help="edit:<path>: its replacement")
    parser.add_argument("--time-revert", action="store_true", help="also time the sync after taking the change back")
    parser.add_argument("--extra", action="append", default=[], metavar="NAME=BINARY",
                        help="an attribution arm timed between the judged pair (repeatable; recorded, not judged)")
    parser.add_argument("--threads", type=int, default=4)
    parser.add_argument("--runs", type=int, default=6)
    parser.add_argument("--work", required=True, help="an empty or missing scratch folder")
    parser.add_argument("--out", required=True)
    parser.add_argument("--keep", default=None, help="folder for graph-diff outputs and run logs")
    parser.add_argument("--no-load-guard", action="store_true")
    parser.add_argument("--guard-max-foreign-saturating", type=float, default=None,
                        help="void limit of foreign CPUs when the threads cover every CPU (default 0.5)")
    parser.add_argument("--guard-max-foreign-partial", type=float, default=None,
                        help="void limit of foreign CPUs otherwise (default 2)")
    args = parser.parse_args()
    if args.add_text_file is not None:
        if args.add_text is not None:
            raise Failure("--add-text and --add-text-file exclude each other")
        with open(args.add_text_file, encoding="utf-8", newline="") as handle:
            args.add_text = handle.read()
    if args.guard_max_foreign_saturating is not None:
        GUARD["foreign_cpus_saturating"] = args.guard_max_foreign_saturating
    if args.guard_max_foreign_partial is not None:
        GUARD["foreign_cpus_partial"] = args.guard_max_foreign_partial
    if args.runs < 2:
        raise Failure("--runs counts the warm-up, so it is at least 2")
    if args.op == "coldinit" and args.extra:
        raise Failure("--op coldinit takes no --extra arm")
    change = Change(args.op, args.manifest_text, args.edit_old, args.edit_new, args.add_text)
    work = os.path.abspath(args.work)
    if os.path.exists(work) and os.listdir(work):
        raise Failure(f"{work} is not empty")
    keep = os.path.abspath(args.keep) if args.keep else None
    if keep:
        os.makedirs(keep, exist_ok=True)
    cpus = len(os.sched_getaffinity(0))
    saturating = args.threads >= cpus
    guard_on = not args.no_load_guard
    names = ["baseline", "candidate"]
    binaries = [os.path.abspath(args.baseline), os.path.abspath(args.candidate)]
    for spec in args.extra:
        name, sep, path = spec.partition("=")
        if not sep or not name.isidentifier() or not path or name in names:
            raise Failure(f"--extra takes a new NAME=BINARY, not {spec!r}")
        names.append(name)
        binaries.append(os.path.abspath(path))
    arms = [Arm(i, name, binaries[i], os.path.join(work, f"arm{i}"), args.threads)
            for i, name in enumerate(names)]
    extras = arms[2:]
    report = {
        "kind": "codegraph-ws-sync-ab",
        "schema_version": 1,
        "argv": sys.argv,
        "environment": environment(),
        "settings": {
            "op": args.op,
            "change": change.describe(),
            "manifest_text": args.manifest_text if change.kind == "manifest" else None,
            "add_text": args.add_text if change.kind == "add" else None,
            "edit_old": args.edit_old if change.kind == "edit" else None,
            "edit_new": args.edit_new if change.kind == "edit" else None,
            "time_revert": bool(args.time_revert),
            "delete_every": change.step,
            "env_set": {"CODEGRAPH_NO_DAEMON": "1", "CODEGRAPH_NO_WATCH": "1", "CODEGRAPH_PHASE_TIMINGS": "1",
                        THREAD_ENV: str(args.threads)},
            "env_removed": ["CODEGRAPH_DIR"],
            "threads": [args.threads],
            "runs": args.runs,
            "discarded_warmup_runs": 1,
            "order": ("interleaved: even runs baseline first, odd runs candidate first" if not extras else
                      "interleaved: even runs baseline, " + ", ".join(a.name for a in extras) +
                      ", candidate; odd runs candidate, " + ", ".join(a.name for a in reversed(extras)) + ", baseline"),
            "extra_arms": [a.name for a in extras],
            "run_timeout_secs": RUN_TIMEOUT_SECS,
            "budget": {"sync_wall_ratio_max": SYNC_WALL_RATIO_MAX, "peak_rss_ratio_max": PEAK_RSS_RATIO_MAX},
            "load_guard": dict(GUARD, logical_cpus=cpus) if guard_on else None,
            "saturating": saturating,
        },
        "baseline": binary_info(binaries[0]),
        "candidate": binary_info(binaries[1]),
        "extra_binaries": {a.name: binary_info(a.binary) for a in extras},
        "corpus": {"name": args.corpus, "commit": args.corpus_commit, "source": os.path.abspath(args.source)},
    }
    log(f"{args.corpus} {args.op}: {change.describe()}")
    if change.kind == "coldinit":
        return coldinit(args, arms, report, cpus, saturating, guard_on, keep)
    goldens = {}
    for arm in arms:
        os.makedirs(arm.dir)
        files, links = copy_tree(args.source, arm.project)
        report["corpus"]["copied_files"], report["corpus"]["skipped_symlinks"] = files, links
        change.check(arm.project)
        if change.kind == "delevery":
            held = sorted(change.deleted[arm.project], key=lambda rel: rel.encode("utf-8"))
            listing = {"go_files": change.go_total, "deleted": len(held),
                       "deleted_bytes": sum(len(v[0]) for v in change.deleted[arm.project].values()),
                       "list_sha256": hashlib.sha256("\n".join(held).encode("utf-8")).hexdigest(), "files": held}
            if report["corpus"].setdefault("deleted_files", listing) != listing:
                raise Failure("delevery: the arms' copies list other files")
        printed, result = arm.run_untimed("init")
        log(f"{arm.name}: init {result['wall_s']:.2f} s: {printed.strip().splitlines()[-1] if printed.strip() else ''}")
        golden = os.path.join(arm.dir, "golden-first-init")
        gen = subprocess.run([args.bench, "--gen-golden", arm.db(), golden], stdin=subprocess.DEVNULL,
                             capture_output=True, text=True, check=False)
        if gen.returncode != 0:
            raise Failure(f"bench --gen-golden failed for the {arm.name} init:\n{gen.stdout}\n{gen.stderr}")
        goldens[arm.index] = golden
        printed, _ = arm.run_untimed("sync")
        log(f"{arm.name}: warm-up sync: {printed.strip()}")
    if guard_on:
        log("waiting for a quiet start")
        report["session_start"] = quiet_start(cpus)
        log(f"quiet start after {report['session_start']['waited_secs']:.0f} s")
    series = [[] for _ in arms]
    revert_series = [[] for _ in arms]
    attempts = [0 for _ in arms]
    max_attempts = args.runs * (GUARD["max_attempts_factor"] if guard_on else 1)
    limit = GUARD["foreign_cpus_saturating"] if saturating else GUARD["foreign_cpus_partial"]

    def timed_sync(arm, run, attempt, label):
        stem = os.path.join(arm.dir, f"{label}-{attempt:03d}")
        load = None
        if guard_on:
            gate = wait_before_run(cpus, saturating)
            busy0, _ = cpu_times()
            own0 = own_cpu()
        measured = spawn_measured([arm.binary, "sync", arm.project], arm.dir, child_env(args.threads),
                                  stem + ".stdout", stem + ".stderr", wal_path=arm.db() + "-wal")
        if guard_on:
            busy1, _ = cpu_times()
            own = own_cpu() - own0
            busy = (busy1 - busy0) / TICKS
            foreign = max(busy - measured["cpu_s"] - own, 0.0) / max(measured["wall_s"], 1e-6)
            load = dict(gate, foreign_cpus=foreign)
        if not measured["ok"]:
            raise Failure(f"`{arm.binary} sync` ({arm.name}, {label} attempt {attempt}) {measured['exit']}:\n"
                          f"{tail(stem + '.stderr')}")
        phases = parse_phases(stem + ".stderr", "sync")
        with open(stem + ".stdout", "rb") as handle:
            printed = handle.read()
        void = None
        if load is not None and run > 0 and load["foreign_cpus"] > limit:
            void = f"{load['foreign_cpus']:.2f} foreign CPUs, over the {limit} limit"
        ran, reused = synthesis_counts(phases)
        sample = {
            "run": attempt,
            "warmup": run == 0,
            "wall_ms": measured["wall_s"] * 1000.0,
            "peak_rss_kb": measured["peak_rss_kb"],
            "ru_maxrss_kb": measured["ru_maxrss_kb"],
            "cpu_ms": measured["cpu_s"] * 1000.0,
            "phase_ms": phases,
            "wal_peak_bytes": measured["wal_peak_bytes"],
            "db_bytes_after": file_size(arm.db()),
            "wal_bytes_after": file_size(arm.db() + "-wal"),
            "synthesis_steps_ran": ran,
            "synthesis_steps_reused": reused,
            "stdout": printed.decode("utf-8", "replace").strip(),
            "stdout_sha256": hashlib.sha256(
                printed.decode("utf-8", "replace").split(" in ")[0].encode()).hexdigest(),
            "load": load,
            "void": void,
        }
        if keep:
            for suffix in (".stdout", ".stderr"):
                shutil.copy(stem + suffix, os.path.join(keep, f"{arm.name}-{label}-{attempt:03d}{suffix}"))
        os.remove(stem + ".stdout")
        os.remove(stem + ".stderr")
        log(f"  {arm.name} {label} run {run + 1}/{args.runs} (attempt {attempt}): {sample['wall_ms']:.1f} ms, "
            f"peak RSS {sample['peak_rss_kb']} KiB, synthesis steps ran {ran} reused {reused}"
            f"{' (warm-up)' if run == 0 else ''}{f' (void: {void})' if void else ''}")
        return sample

    for run in range(args.runs):
        middle = [a.index for a in extras]
        order = [0] + middle + [1] if run % 2 == 0 else [1] + middle[::-1] + [0]
        for arm_index in order:
            arm = arms[arm_index]
            while True:
                attempts[arm_index] += 1
                attempt = attempts[arm_index]
                if attempt > max_attempts:
                    raise GuardShort(
                        f"{arm.name} run {run + 1}/{args.runs}: the load guard voided too many runs; "
                        f"{max_attempts} attempts left the cell short of {args.runs} valid runs")
                change.apply(arm.project)
                sample = timed_sync(arm, run, attempt, "sync")
                change.revert(arm.project)
                back = None
                if args.time_revert:
                    back = timed_sync(arm, run, attempt, "revert")
                    if back["void"] and not sample["void"]:
                        sample["void"] = f"its pair's revert sync is void ({back['void']})"
                    elif sample["void"] and not back["void"]:
                        back["void"] = f"its pair's sync is void ({sample['void']})"
                elif change.kind != "nochange":
                    arm.run_untimed("sync")
                series[arm_index].append(sample)
                if back is not None:
                    revert_series[arm_index].append(back)
                if sample["void"] is None:
                    break
                log(f"  {arm.name} run {run + 1}: void, running again")

    def make_cell(pair):
        cell = {"threads": args.threads, "baseline": arm_series(pair[0]), "candidate": arm_series(pair[1])}
        base_rss = cell["baseline"]["peak_rss_kb"]["median"] if cell["baseline"]["peak_rss_kb"] else None
        cand_rss = cell["candidate"]["peak_rss_kb"]["median"] if cell["candidate"]["peak_rss_kb"] else None
        cell["ratio"] = {
            "wall_ms": ratio_of(cell["candidate"]["wall_ms"]["median"], cell["baseline"]["wall_ms"]["median"]),
            "peak_rss_kb": ratio_of(cand_rss, base_rss),
            "cpu_ms": ratio_of(cell["candidate"]["cpu_ms"]["median"], cell["baseline"]["cpu_ms"]["median"]),
        }
        cell["ratio_r3"] = {key: r3(value) for key, value in cell["ratio"].items()}
        cell["budget"] = {
            "sync_wall_ok": None if cell["ratio_r3"]["wall_ms"] is None else cell["ratio_r3"]["wall_ms"] <= SYNC_WALL_RATIO_MAX,
            "peak_rss_ok": None if cell["ratio_r3"]["peak_rss_kb"] is None else cell["ratio_r3"]["peak_rss_kb"] <= PEAK_RSS_RATIO_MAX,
        }
        if extras:
            cell["extra"] = {a.name: arm_series(pair[a.index]) for a in extras}
            cell["extra_ratio_r3"] = {}
            for a in extras:
                e = cell["extra"][a.name]
                e_rss = e["peak_rss_kb"]["median"] if e["peak_rss_kb"] else None
                cell["extra_ratio_r3"][a.name] = {
                    "wall_ms": r3(ratio_of(e["wall_ms"]["median"], cell["baseline"]["wall_ms"]["median"])),
                    "peak_rss_kb": r3(ratio_of(e_rss, base_rss)),
                    "cpu_ms": r3(ratio_of(e["cpu_ms"]["median"], cell["baseline"]["cpu_ms"]["median"])),
                }
        return cell

    cell = make_cell(series)
    report["cell"] = cell
    if args.time_revert:
        report["cell_revert"] = make_cell(revert_series)
    convergence = {}
    synced_dbs = {}
    for arm in arms:
        change.apply(arm.project)
        printed, _ = arm.run_untimed("sync")
        fresh = os.path.join(arm.dir, "fresh")
        files, links = copy_tree(arm.project, os.path.join(fresh, "project"))
        fresh_project = os.path.join(fresh, "project")
        arm.run_untimed("init", fresh_project)
        prefix = os.path.join(keep or arm.dir, f"{arm.name}")
        state = graph_diff(args.bench, arm.db(), arm.db(fresh_project), prefix + "-synced-vs-fresh.graph-diff.txt")
        against_first = graph_diff(args.bench, goldens[arm.index], arm.db(),
                                   prefix + "-first-init-vs-synced.graph-diff.txt")
        synced_copy = os.path.join(arm.dir, "synced-golden")
        gen = subprocess.run([args.bench, "--gen-golden", arm.db(), synced_copy], stdin=subprocess.DEVNULL,
                             capture_output=True, text=True, check=False)
        if gen.returncode != 0:
            raise Failure(f"bench --gen-golden failed for the {arm.name} synced index:\n{gen.stdout}\n{gen.stderr}")
        synced_dbs[arm.index] = synced_copy
        change.revert(arm.project)
        reverted_printed, _ = arm.run_untimed("sync")
        reverted = graph_diff(args.bench, goldens[arm.index], arm.db(),
                              prefix + "-first-init-vs-reverted.graph-diff.txt")
        convergence[arm.name] = {
            "final_sync_stdout": printed.strip(),
            "fresh_copy_files": files,
            "fresh_copy_skipped_symlinks": links,
            "synced_vs_fresh_init": state,
            "synced_vs_first_init": against_first,
            "reverted_sync_stdout": reverted_printed.strip(),
            "reverted_vs_first_init": reverted,
        }
        log(f"{arm.name}: after the change, sync vs fresh init of the same tree: {state}; "
            f"vs the first init: {against_first}; after taking it back: {reverted}")
    report["convergence"] = convergence
    report["baseline_vs_candidate_after_change"] = graph_diff(
        args.bench, synced_dbs[0], synced_dbs[1],
        os.path.join(keep or work, "baseline-vs-candidate-synced.graph-diff.txt"))
    report["baseline_vs_candidate_first_init"] = graph_diff(
        args.bench, goldens[0], goldens[1], os.path.join(keep or work, "baseline-vs-candidate-first-init.graph-diff.txt"))
    for a in extras:
        report[f"{a.name}_vs_candidate_after_change"] = graph_diff(
            args.bench, synced_dbs[a.index], synced_dbs[1],
            os.path.join(keep or work, f"{a.name}-vs-candidate-synced.graph-diff.txt"))
        report[f"{a.name}_vs_candidate_first_init"] = graph_diff(
            args.bench, goldens[a.index], goldens[1],
            os.path.join(keep or work, f"{a.name}-vs-candidate-first-init.graph-diff.txt"))
    report["untimed_runs"] = {arm.name: arm.untimed for arm in arms}
    with open(args.out, "w", encoding="utf-8") as handle:
        json.dump(report, handle, indent=1, sort_keys=True)
    b, c = cell["baseline"], cell["candidate"]
    log(f"{args.corpus} {args.op}: baseline {b['wall_ms']['median']:.1f} ms (MAD {b['wall_ms']['mad']:.1f}), "
        f"candidate {c['wall_ms']['median']:.1f} ms (MAD {c['wall_ms']['mad']:.1f}), wall {cell['ratio_r3']['wall_ms']}, "
        f"RSS {cell['ratio_r3']['peak_rss_kb']}, converged {[v['synced_vs_fresh_init'] for v in convergence.values()]}")
    for a in extras:
        e = cell["extra"][a.name]
        log(f"  attribution arm {a.name}: {e['wall_ms']['median']:.1f} ms (MAD {e['wall_ms']['mad']:.1f}), "
            f"wall vs baseline {cell['extra_ratio_r3'][a.name]['wall_ms']}")
    if args.time_revert:
        rc = report["cell_revert"]
        log(f"{args.corpus} {args.op} (revert): baseline {rc['baseline']['wall_ms']['median']:.1f} ms "
            f"(MAD {rc['baseline']['wall_ms']['mad']:.1f}), candidate {rc['candidate']['wall_ms']['median']:.1f} ms "
            f"(MAD {rc['candidate']['wall_ms']['mad']:.1f}), wall {rc['ratio_r3']['wall_ms']}, RSS {rc['ratio_r3']['peak_rss_kb']}")
    judged = [convergence[name] for name in ("baseline", "candidate")]
    if any(v["synced_vs_fresh_init"] != "identical" for v in judged):
        log("a synced graph differs from the fresh init of the same tree")
        return 2
    if change.kind in ("edit", "add", "delevery") and any(v["reverted_vs_first_init"] != "identical" for v in judged):
        log("after taking the change back, a synced graph differs from the first init of the same tree")
        return 2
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
