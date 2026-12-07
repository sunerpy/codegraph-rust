//! A full inventory answers while every worker of rayon's global pool is busy.
//!
//! `status` and the MCP `codegraph_status` tool fall back to the full
//! inventory wherever git's fast path declines. An MCP server or the daemon
//! may at the same time be syncing another project, whose resolution runs
//! parallel sections on rayon's global pool. A pool worker takes a job sent in
//! from outside the pool only once it has no work of its own left to do or
//! steal, so an inventory judged on that pool would wait for the whole
//! section. Here every worker is held at a gate while the inventory runs on an
//! ordinary thread, and it must answer before the workers are let go.
//!
//! The case holds the process's global pool, so it is the only one in this
//! binary.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use codegraph_core::IndexPaths;
use codegraph_store::Store;
use codegraph_watch::{PendingChanges, pending_full_inventory, sync_project_once};

/// More files than one inventory thread takes on, so the inventory judges them
/// on several threads wherever the host has more than one CPU.
const FILES: usize = 600;
/// How long the inventory may take while every worker is held.
const ANSWER_WITHIN: Duration = Duration::from_secs(20);
/// How long the workers may take to reach the gate, and to leave it.
const GATE_WITHIN: Duration = Duration::from_secs(60);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new(label: &str) -> Self {
        let nonce = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after the Unix epoch")
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "codegraph-watch-inventory-{label}-{}-{nonce}",
            std::process::id()
        ));
        fs::create_dir_all(&path).expect("create test project");
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct GateState {
    held: usize,
    left: usize,
    open: bool,
}

/// Every worker of rayon's global pool, each held in a task of its own until
/// the gate opens. Dropping the gate opens it and waits for the tasks to end,
/// so no worker stays held past the test, even when it fails.
struct PoolGate {
    state: Arc<(Mutex<GateState>, Condvar)>,
    workers: usize,
}

fn lock(state: &Mutex<GateState>) -> MutexGuard<'_, GateState> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl PoolGate {
    fn hold_every_worker() -> Self {
        let workers = rayon::current_num_threads();
        let gate = Self {
            state: Arc::new((Mutex::new(GateState::default()), Condvar::new())),
            workers,
        };
        for _ in 0..workers {
            let state = Arc::clone(&gate.state);
            // A held task keeps its worker, so each of them lands on another.
            rayon::spawn(move || {
                let (state, changed) = &*state;
                let mut gate = lock(state);
                gate.held += 1;
                changed.notify_all();
                while !gate.open {
                    gate = changed.wait(gate).unwrap_or_else(PoisonError::into_inner);
                }
                gate.left += 1;
                changed.notify_all();
            });
        }
        let (held, waited) = {
            let (state, changed) = &*gate.state;
            let (held, waited) = changed
                .wait_timeout_while(lock(state), GATE_WITHIN, |gate| gate.held < workers)
                .unwrap_or_else(PoisonError::into_inner);
            (held.held, waited)
        };
        assert!(
            !waited.timed_out(),
            "{held} of the global pool's {workers} workers reached the gate within {GATE_WITHIN:?}"
        );
        gate
    }
}

impl Drop for PoolGate {
    fn drop(&mut self) {
        let (state, changed) = &*self.state;
        let mut gate = lock(state);
        gate.open = true;
        changed.notify_all();
        let (gate, waited) = changed
            .wait_timeout_while(gate, GATE_WITHIN, |gate| gate.left < gate.held)
            .unwrap_or_else(PoisonError::into_inner);
        if waited.timed_out() && !std::thread::panicking() {
            panic!(
                "{} of {} held tasks left the gate within {GATE_WITHIN:?}",
                gate.left, gate.held
            );
        }
    }
}

#[test]
fn a_full_inventory_answers_while_every_worker_of_the_global_pool_is_busy() {
    let root = TestRoot::new("busy-pool");
    for n in 0..FILES {
        let path = root.path().join(format!("src/d{:02}/f{n:03}.ts", n / 100));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, format!("export const v{n} = {n};\n")).unwrap();
    }
    sync_project_once(root.path()).expect("build the index");
    // A change of each kind, so the answer is checked as well as its timing.
    fs::write(
        root.path().join("src/d03/f300.ts"),
        "export const v300 = 3000;\n",
    )
    .unwrap();
    fs::remove_file(root.path().join("src/d05/f599.ts")).unwrap();
    fs::write(root.path().join("src/new.ts"), "export const added = 1;\n").unwrap();
    let expected = PendingChanges {
        added: vec!["src/new.ts".to_string()],
        modified: vec!["src/d03/f300.ts".to_string()],
        removed: vec!["src/d05/f599.ts".to_string()],
    };

    let gate = PoolGate::hold_every_worker();
    let workers = gate.workers;
    let (answer, answered) = mpsc::channel();
    let project = root.path().to_path_buf();
    let inventory = std::thread::spawn(move || {
        let codegraph_dir = std::env::var("CODEGRAPH_DIR").ok();
        let paths = IndexPaths::resolve(&project, codegraph_dir.as_deref()).unwrap();
        let store =
            Store::open_for_read(&paths, Instant::now() + Duration::from_secs(30), || false)
                .unwrap();
        let started = Instant::now();
        let pending =
            pending_full_inventory(&project, &store).map_err(|error| format!("{error:#}"));
        let _ = answer.send((pending, started.elapsed()));
    });
    let outcome = answered.recv_timeout(ANSWER_WITHIN);
    // Let the workers go before waiting for the inventory: an inventory that
    // queued on the pool finishes only then. One that still does not answer is
    // stuck for another reason, and the case fails rather than wait for it.
    drop(gate);
    if matches!(outcome, Err(mpsc::RecvTimeoutError::Timeout))
        && matches!(
            answered.recv_timeout(ANSWER_WITHIN),
            Err(mpsc::RecvTimeoutError::Timeout)
        )
    {
        panic!(
            "the full inventory did not answer within {ANSWER_WITHIN:?} of the global \
             pool's {workers} workers being let go either"
        );
    }
    if let Err(panic) = inventory.join() {
        std::panic::resume_unwind(panic);
    }
    let (pending, took) = match outcome {
        Ok(answer) => answer,
        Err(mpsc::RecvTimeoutError::Timeout) => panic!(
            "the full inventory did not answer within {ANSWER_WITHIN:?} while every one of \
             the global pool's {workers} workers was busy: it waited for the pool"
        ),
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            unreachable!("the inventory thread sends before it ends")
        }
    };
    eprintln!("the inventory answered in {took:?} with {workers} pool workers held");
    assert_eq!(pending.expect("the full inventory"), expected);
}
