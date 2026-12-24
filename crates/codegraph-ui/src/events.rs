//! `GET /api/events` — the viewer's live channel (server-sent events). Upstream
//! `src/ui-server/api/events.ts`.
//!
//! Two questions the open browser cannot answer for itself: has the file I am
//! looking at changed on disk (the drift banner — `/api/source` gives the
//! verdict, this stream says when to ask again), and has the index moved (the
//! live refresh — another process wrote the graph).
//!
//! **This server watches. It never syncs.** The project tree is observed
//! through `codegraph-watch`'s own `ProjectWatcher` in observe-only mode, so
//! the per-platform registration, the indexer's scope, symlink mapping, the
//! debounce and the degrade latch are the watcher's, and its sync closures are
//! never constructed. The index is observed through one non-recursive watch on
//! the index directory: a settled write is followed by one revision query, and
//! only a revision that moved becomes an event. Both watchers exist only while a
//! client is subscribed. Nothing polls.

use std::collections::HashMap;
use std::convert::Infallible;
use std::path::PathBuf;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::body::{Body, Bytes};
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::Response;
use codegraph_core::IndexPaths;
use codegraph_core::display::escape_path;
use codegraph_watch::ProjectWatcher;
use notify::{RecursiveMode, Watcher};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::server::AppState;
use crate::session;

/// Paths carried in one event; `total` is always the real number.
pub const MAX_EVENT_FILES: usize = 200;
/// Comment frame keeping the connection (and the client's idea of it) alive.
pub const HEARTBEAT: Duration = Duration::from_secs(25);
/// Quiet window before an index write is treated as finished.
const INDEX_SETTLE: Duration = Duration::from_millis(400);
/// Ceiling on that window, so a continuously-writing index still refreshes.
const INDEX_SETTLE_MAX: Duration = Duration::from_secs(3);
/// Debounce for source-file events.
const SOURCE_DEBOUNCE: Duration = Duration::from_millis(500);

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// `{lastIndexedAt, files}`, or `None` when there is no readable index.
type Revision = (Option<i64>, i64);

fn revision_json(revision: Revision) -> Value {
    json!({ "lastIndexedAt": revision.0, "files": revision.1 })
}

/// One SSE frame. `retry` on every frame so a reconnecting `EventSource`
/// backs off the way we asked.
fn frame(event: &Value) -> Bytes {
    let kind = event
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("message");
    Bytes::from(format!("retry: 3000\nevent: {kind}\ndata: {event}\n\n"))
}

#[derive(Default)]
struct HubInner {
    clients: HashMap<u64, mpsc::UnboundedSender<Bytes>>,
    next_id: u64,
    source: Option<ProjectWatcher>,
    index: Option<notify::RecommendedWatcher>,
    revision: Option<Revision>,
    source_up: bool,
    index_up: bool,
    degraded: Option<String>,
    closed: bool,
}

/// Fans filesystem and index changes out to every open viewer. One per
/// server; it owns the watchers, lazily.
#[derive(Clone, Default)]
pub struct EventHub {
    inner: Arc<Mutex<HubInner>>,
}

/// Removes its client when the response stream ends or is dropped.
struct ClientGuard {
    hub: EventHub,
    id: u64,
}

impl Drop for ClientGuard {
    fn drop(&mut self) {
        self.hub.drop_client(self.id);
    }
}

impl EventHub {
    pub fn new() -> Self {
        Self::default()
    }

    /// Attached clients — for tests and for the watchers' lifetime.
    pub fn size(&self) -> usize {
        self.inner.lock().map(|i| i.clients.len()).unwrap_or(0)
    }

    /// Whether the source and index observers are up.
    pub fn watching(&self) -> (bool, bool) {
        self.inner
            .lock()
            .map(|i| (i.source_up, i.index_up))
            .unwrap_or((false, false))
    }

    /// Stop watching and end every open stream. Idempotent.
    pub fn close(&self) {
        let watchers = match self.inner.lock() {
            Ok(mut inner) => {
                inner.closed = true;
                // Dropping every sender ends every stream.
                inner.clients.clear();
                take_watchers(&mut inner)
            }
            Err(_) => return,
        };
        stop_watchers(watchers);
    }

    fn drop_client(&self, id: u64) {
        let watchers = match self.inner.lock() {
            Ok(mut inner) => {
                if inner.clients.remove(&id).is_none() || !inner.clients.is_empty() {
                    return;
                }
                take_watchers(&mut inner)
            }
            Err(_) => return,
        };
        stop_watchers(watchers);
    }

    fn broadcast(&self, event: &Value) {
        let bytes = frame(event);
        if let Ok(mut inner) = self.inner.lock() {
            inner.clients.retain(|_, tx| tx.send(bytes.clone()).is_ok());
        }
    }

    fn mark_degraded(&self, reason: String) {
        if let Ok(mut inner) = self.inner.lock() {
            inner.degraded = Some(reason.clone());
            inner.source_up = false;
        }
        self.broadcast(&json!({ "type": "degraded", "reason": reason, "at": now_ms() }));
    }

    fn announce_changed(&self, paths: Option<Vec<String>>) {
        let scan = paths.is_none();
        let all = paths.unwrap_or_default();
        let files: Vec<&String> = all.iter().take(MAX_EVENT_FILES).collect();
        self.broadcast(&json!({
            "type": "changed",
            "files": files,
            "total": all.len(),
            "truncated": files.len() < all.len(),
            "scan": scan,
            "at": now_ms(),
        }));
    }
}

fn take_watchers(
    inner: &mut HubInner,
) -> (Option<ProjectWatcher>, Option<notify::RecommendedWatcher>) {
    inner.source_up = false;
    inner.index_up = false;
    (inner.source.take(), inner.index.take())
}

/// Outside the hub's lock: a watcher callback may be waiting on it, and
/// stopping joins the watcher's thread.
fn stop_watchers(watchers: (Option<ProjectWatcher>, Option<notify::RecommendedWatcher>)) {
    let (source, index) = watchers;
    // Dropping the index watcher ends its settle thread (the sender goes).
    drop(index);
    if let Some(source) = source {
        std::thread::spawn(move || source.stop());
    }
}

/// The current revision, or `None` when there is no readable index (a user can
/// delete the index with the viewer open; every endpoint says so on its own).
fn probe(project_root: &std::path::Path, paths: &IndexPaths) -> Option<Revision> {
    let store = session::open_store(project_root, paths).ok()?;
    store.index_revision().ok()
}

/// The project tree, through the engine's watcher with the sync taken out.
fn start_source_watcher(hub: &EventHub, project_root: &std::path::Path) -> Option<ProjectWatcher> {
    let on_paths = hub.clone();
    let on_scan = hub.clone();
    let on_degraded = hub.clone();
    // A config that cannot be loaded and a start that fails are logged as
    // `serve` logs them; the stream stays, and `hello` reports the half as
    // not live.
    let mut options = match codegraph_watch::watch_options_for_project(project_root) {
        Ok(options) => options,
        Err(err) => {
            tracing::warn!(error = %err, "could not load project watch config; watcher disabled");
            return None;
        }
    };
    options.debounce = SOURCE_DEBOUNCE;
    options.on_degraded = Some(Arc::new(move |reason| on_degraded.mark_degraded(reason)));
    // What the watcher could not watch, as `serve` logs it: on stderr.
    options.on_sync_error = Some(Arc::new(|reason: String| {
        tracing::warn!(%reason, "file watcher warning");
    }));
    let options = options.observe_only(
        move |paths| on_paths.announce_changed(Some(paths)),
        move || on_scan.announce_changed(None),
    );
    // `None` as well when watching is off by policy (CODEGRAPH_NO_WATCH,
    // `watch.enabled = false`, a too-broad root), which `hello` says.
    match ProjectWatcher::start(project_root, options) {
        Ok(watcher) => watcher,
        Err(err) => {
            tracing::warn!(error = %err, "file watcher failed to start");
            None
        }
    }
}

/// The index, through one non-recursive watch on its directory (a full
/// re-index REPLACES the database file, so a watch on the file itself would
/// follow the unlinked inode). Each event re-arms a settle window; the first
/// probe is deferred at most [`INDEX_SETTLE_MAX`].
fn start_index_watcher(
    hub: &EventHub,
    project_root: PathBuf,
    paths: IndexPaths,
) -> Option<notify::RecommendedWatcher> {
    let (poke, pokes) = std_mpsc::channel::<()>();
    let dir = paths.current_root().to_path_buf();
    let watched = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        if event.is_ok_and(|event| may_write(&event.kind)) {
            let _ = poke.send(());
        }
    })
    .and_then(|mut watcher| {
        watcher
            .watch(&dir, RecursiveMode::NonRecursive)
            .map(|()| watcher)
    });
    let watcher = match watched {
        Ok(watcher) => watcher,
        Err(err) => {
            // The viewer still answers; `hello` reports the index half as not
            // live, and the log says why.
            tracing::warn!(
                dir = %escape_path(&dir),
                error = %err,
                "could not watch the index directory; the viewer will not refresh when the index changes"
            );
            return None;
        }
    };
    let hub = hub.clone();
    std::thread::spawn(move || settle_loop(&hub, &pokes, &project_root, &paths));
    Some(watcher)
}

/// Whether an event in the index directory can be a write. notify's default
/// event kinds include opens, and its inotify backend reports every open in
/// the directory (`IN_OPEN`), the viewer's own reads included: a request's,
/// and each revision query's, which would then wake the watch again for good.
/// An open changes nothing; of the access events only a close after writing
/// can follow a write, as `codegraph-watch`'s `changes_content` has it.
fn may_write(kind: &notify::EventKind) -> bool {
    match kind {
        notify::EventKind::Access(access) => {
            *access == notify::event::AccessKind::Close(notify::event::AccessMode::Write)
        }
        _ => true,
    }
}

fn settle_loop(
    hub: &EventHub,
    pokes: &std_mpsc::Receiver<()>,
    project_root: &std::path::Path,
    paths: &IndexPaths,
) {
    // Blocks for the first write of a burst; ends when the watcher is dropped.
    while pokes.recv().is_ok() {
        let started = Instant::now();
        loop {
            let left = INDEX_SETTLE_MAX.saturating_sub(started.elapsed());
            match pokes.recv_timeout(INDEX_SETTLE.min(left)) {
                Ok(()) if !left.is_zero() => continue,
                Ok(()) | Err(std_mpsc::RecvTimeoutError::Timeout) => break,
                Err(std_mpsc::RecvTimeoutError::Disconnected) => return,
            }
        }
        check_index(hub, project_root, paths);
    }
}

/// One query. An unmoved revision is not an event.
fn check_index(hub: &EventHub, project_root: &std::path::Path, paths: &IndexPaths) {
    let previous = match hub.inner.lock() {
        Ok(inner) if !inner.closed && !inner.clients.is_empty() => inner.revision,
        _ => return,
    };
    let Some(next) = probe(project_root, paths) else {
        return;
    };
    if let Ok(mut inner) = hub.inner.lock() {
        inner.revision = Some(next);
    }
    if previous == Some(next) {
        return;
    }
    // Everything re-indexed since the mark held. A sync that only removed files
    // names nothing here — the revision comparison above decides the event.
    let (files, total) = match previous.and_then(|p| p.0) {
        Some(since) => session::open_store(project_root, paths)
            .ok()
            .and_then(|store| {
                store
                    .files_indexed_since(since, MAX_EVENT_FILES as i64)
                    .ok()
            })
            .unwrap_or_default(),
        None => (Vec::new(), 0),
    };
    let total = (total.max(0) as usize).max(files.len());
    hub.broadcast(&json!({
        "type": "index",
        "index": revision_json(next),
        "truncated": files.len() < total,
        "files": files,
        "total": total,
        "at": now_ms(),
    }));
}

fn stream_headers(response: &mut Response) {
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/event-stream; charset=utf-8"),
    );
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    // An event that sits in a proxy's buffer is an event that did not happen.
    headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
}

/// Attach one browser to the stream.
pub async fn subscribe(state: Arc<AppState>, method: &str) -> Response {
    let hub = state.events.clone();
    let is_head = method == "HEAD";
    let closed = hub.inner.lock().map(|i| i.closed).unwrap_or(true);
    if closed {
        // Shutting down: answer, do not attach.
        let body = if is_head {
            Body::empty()
        } else {
            Body::from(json!({ "error": "Shutting down.", "code": "internal" }).to_string())
        };
        let mut response = Response::new(body);
        *response.status_mut() = StatusCode::SERVICE_UNAVAILABLE;
        response.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json; charset=utf-8"),
        );
        response
            .headers_mut()
            .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
        return response;
    }
    if is_head {
        let mut response = Response::new(Body::empty());
        stream_headers(&mut response);
        return response;
    }

    // Start what is not running yet. The probe and the watcher start touch the
    // disk, so they run off the async workers.
    let hub_for_start = hub.clone();
    let start_state = state.clone();
    let _ =
        tokio::task::spawn_blocking(move || ensure_watching(&hub_for_start, &start_state)).await;

    let (tx, rx) = mpsc::unbounded_channel::<Bytes>();
    let id = {
        let Ok(mut inner) = hub.inner.lock() else {
            return Response::new(Body::empty());
        };
        let id = inner.next_id;
        inner.next_id += 1;
        let hello = json!({
            "type": "hello",
            "index": inner.revision.map(revision_json),
            "watching": { "source": inner.source_up, "index": inner.index_up },
            "degraded": inner.degraded,
            "heartbeatMs": HEARTBEAT.as_millis() as u64,
            "at": now_ms(),
        });
        let _ = tx.send(frame(&hello));
        inner.clients.insert(id, tx);
        id
    };
    let guard = ClientGuard {
        hub: hub.clone(),
        id,
    };
    let interval = tokio::time::interval_at(tokio::time::Instant::now() + HEARTBEAT, HEARTBEAT);
    let stream = futures_util::stream::unfold(
        (rx, interval, guard),
        |(mut rx, mut interval, guard)| async move {
            tokio::select! {
                next = rx.recv() => next.map(|bytes| (Ok::<Bytes, Infallible>(bytes), (rx, interval, guard))),
                // A comment frame: no client handler sees it; it notices a socket
                // the other end already dropped.
                _ = interval.tick() => Some((Ok(Bytes::from_static(b": ping\n\n")), (rx, interval, guard))),
            }
        },
    );
    let mut response = Response::new(Body::from_stream(stream));
    stream_headers(&mut response);
    response
}

fn ensure_watching(hub: &EventHub, state: &AppState) {
    let (need_revision, need_source, need_index) = match hub.inner.lock() {
        Ok(inner) if !inner.closed => (
            inner.revision.is_none(),
            inner.source.is_none(),
            inner.index.is_none(),
        ),
        _ => return,
    };
    let revision = if need_revision {
        probe(&state.project_root, &state.paths)
    } else {
        None
    };
    // The index directory first. On macOS it is one FSEvents stream root, and
    // a process holds roots up to a twelfth of its soft open-file limit: a
    // source tree with many followed links outside the project, watched
    // first, could leave it none.
    let index = if need_index {
        start_index_watcher(hub, state.project_root.clone(), state.paths.clone())
    } else {
        None
    };
    let source = if need_source {
        start_source_watcher(hub, &state.project_root)
    } else {
        None
    };
    let mut leftovers = (None, None);
    if let Ok(mut inner) = hub.inner.lock() {
        if inner.closed {
            leftovers = (source, index);
        } else {
            if need_revision {
                inner.revision = revision;
            }
            if need_source && inner.source.is_none() {
                inner.source_up = source.is_some();
                inner.source = source;
            } else {
                leftovers.0 = source;
            }
            if need_index && inner.index.is_none() {
                inner.index_up = index.is_some();
                inner.index = index;
            } else {
                leftovers.1 = index;
            }
        }
    }
    stop_watchers(leftovers);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Records the WARN and ERROR events logged on its thread, each as its
    /// message followed by its other fields.
    struct Capture(Arc<Mutex<Vec<String>>>);

    impl tracing::Subscriber for Capture {
        fn enabled(&self, metadata: &tracing::Metadata<'_>) -> bool {
            *metadata.level() <= tracing::Level::WARN
        }

        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }

        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

        fn event(&self, event: &tracing::Event<'_>) {
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            if let Ok(mut events) = self.0.lock() {
                events.push(fields.0);
            }
        }

        fn enter(&self, _: &tracing::span::Id) {}

        fn exit(&self, _: &tracing::span::Id) {}
    }

    struct Fields(String);

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            if field.name() == "message" {
                self.0.push_str(&format!("{value:?}"));
            } else {
                self.0.push_str(&format!("{}={value:?}", field.name()));
            }
        }
    }

    /// Runs `body` and gives the warnings it logged on this thread.
    fn warnings_while<T>(body: impl FnOnce() -> T) -> (T, Vec<String>) {
        let events = Arc::new(Mutex::new(Vec::new()));
        let value = tracing::subscriber::with_default(Capture(Arc::clone(&events)), body);
        let events = events
            .lock()
            .map(|events| events.clone())
            .unwrap_or_default();
        (value, events)
    }

    /// The viewer's index refresh rests on one watch of the index directory;
    /// when the backend refuses it (a missing directory here, a spent FSEvents
    /// stream-root budget on macOS) the server says so instead of going quiet.
    #[test]
    fn a_failed_watch_of_the_index_directory_is_logged() {
        let project = tempfile::tempdir().unwrap();
        let paths = IndexPaths::resolve(project.path(), None).unwrap();
        let dir = paths.current_root().display().to_string();
        assert!(!paths.current_root().exists(), "{dir} must not exist");
        let hub = EventHub::new();
        let (watcher, warnings) = warnings_while(|| {
            start_index_watcher(&hub, paths.project().to_path_buf(), paths.clone())
        });
        assert!(watcher.is_none(), "a missing {dir} cannot be watched");
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("index directory") && warning.contains(&dir)),
            "a warning names the index directory {dir}: {warnings:?}"
        );
    }

    /// Reading the index wakes no watch of its directory. inotify reports
    /// every open there, and each revision query opens the database, so a
    /// watch that took an open for a write queried the index every 400 ms for
    /// as long as a browser was subscribed, once any read had started it. A
    /// sync's writes still wake it and reach the browser.
    #[cfg(target_os = "linux")]
    #[test]
    fn reading_the_index_does_not_wake_the_watch_of_its_directory() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let project = tempfile::tempdir().unwrap();
        let source = project.path().join("app.ts");
        std::fs::write(&source, "export function app() { return 1; }\n").unwrap();
        codegraph_watch::sync_project_once(project.path()).expect("index the fixture");
        let paths = IndexPaths::resolve(project.path(), None).unwrap();
        let hub = EventHub::new();
        // A subscribed browser: the watch queries only while one is attached.
        let (tx, mut rx) = mpsc::unbounded_channel::<Bytes>();
        if let Ok(mut inner) = hub.inner.lock() {
            inner.clients.insert(0, tx);
            inner.revision = probe(paths.project(), &paths);
        }
        let watch = start_index_watcher(&hub, paths.project().to_path_buf(), paths.clone())
            .expect("the index directory is watched");

        // What every API request does.
        drop(session::open_store(paths.project(), &paths).expect("the index opens"));
        // From here on, every open of the database is the watch querying.
        let opens = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&opens);
        let database = paths.current_db();
        let mut observer =
            notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
                if let Ok(event) = event
                    && matches!(
                        event.kind,
                        notify::EventKind::Access(notify::event::AccessKind::Open(_))
                    )
                    && event.paths.contains(&database)
                {
                    counted.fetch_add(1, Ordering::SeqCst);
                }
            })
            .unwrap();
        observer
            .watch(paths.current_root(), RecursiveMode::NonRecursive)
            .unwrap();
        // A fixed window, not a wait: a woken watch settles (400 ms) and
        // queries several times within its 3 s ceiling.
        std::thread::sleep(INDEX_SETTLE_MAX);
        let queried = opens.load(Ordering::SeqCst);

        std::fs::write(&source, "export function app() { return 2; }\n").unwrap();
        codegraph_watch::sync_project_once(project.path()).expect("sync the edit");
        let deadline = Instant::now() + Duration::from_secs(20);
        let frame = loop {
            match rx.try_recv() {
                Ok(frame) => break Some(frame),
                Err(_) if Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(20));
                }
                Err(_) => break None,
            }
        };
        drop(observer);
        drop(watch);

        assert_eq!(
            queried, 0,
            "with nothing written, the index was opened {queried} times by its own watch"
        );
        let frame = frame.expect("an index event within 20 s of a sync");
        let frame = String::from_utf8_lossy(&frame);
        assert!(frame.contains("event: index"), "{frame}");
    }

    /// Gives a directory its permissions back, so its project can be removed.
    #[cfg(target_os = "linux")]
    struct ReadableAgain(PathBuf);

    #[cfg(target_os = "linux")]
    impl Drop for ReadableAgain {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(&self.0, std::fs::Permissions::from_mode(0o700));
        }
    }

    /// A read-only viewer's state for the project `paths` resolved.
    #[cfg(target_os = "linux")]
    fn viewer_state(paths: &IndexPaths) -> AppState {
        AppState {
            project_root: paths.project().to_path_buf(),
            paths: paths.clone(),
            read_only: true,
            read_only_reason: None,
            port: std::sync::atomic::AtomicU16::new(0),
            events: EventHub::new(),
            caches: crate::caches::Caches::default(),
            trail_author: std::sync::OnceLock::new(),
            trail_writes: std::sync::Mutex::new(()),
            policy: crate::server::Policy::default(),
        }
    }

    /// Starts both halves as a first subscriber does, then stops them: which
    /// halves came up, and the warnings logged while they started.
    #[cfg(target_os = "linux")]
    fn watch_once(state: &AppState) -> ((bool, bool), Vec<String>) {
        let ((), warnings) = warnings_while(|| ensure_watching(&state.events, state));
        let watching = state.events.watching();
        let (source, index) = match state.events.inner.lock() {
            Ok(mut inner) => take_watchers(&mut inner),
            Err(_) => (None, None),
        };
        drop(index);
        if let Some(source) = source {
            source.stop();
        }
        (watching, warnings)
    }

    /// The index directory is one FSEvents stream root, so it is watched
    /// before the source tree, whose followed links could otherwise spend the
    /// process's budget first; and what each watcher could not watch reaches
    /// the log. Linux shows the order: inotify refuses a directory this process
    /// cannot read, so with no index directory both watchers have a failure
    /// to log, in the order they started.
    #[cfg(target_os = "linux")]
    #[test]
    fn the_index_directory_is_watched_before_the_source_tree_and_each_failure_is_logged() {
        use std::os::unix::fs::PermissionsExt;
        let project = tempfile::tempdir().unwrap();
        let unreadable = project.path().join("unreadable");
        std::fs::create_dir(&unreadable).unwrap();
        std::fs::set_permissions(&unreadable, std::fs::Permissions::from_mode(0o000)).unwrap();
        let _readable_again = ReadableAgain(unreadable.clone());
        if std::fs::read_dir(&unreadable).is_ok() {
            eprintln!(
                "skipped: this process reads a directory without permissions, so no watch of it fails"
            );
            return;
        }
        let paths = IndexPaths::resolve(project.path(), None).unwrap();
        let index_dir = paths.current_root().display().to_string();
        let unreadable = paths.project().join("unreadable").display().to_string();
        let state = viewer_state(&paths);

        let (watching, warnings) = watch_once(&state);

        let index_at = warnings.iter().position(|warning| {
            warning.contains("index directory") && warning.contains(&index_dir)
        });
        let source_at = warnings.iter().position(|warning| {
            warning.contains("file watcher warning") && warning.contains(&unreadable)
        });
        assert!(
            matches!((index_at, source_at), (Some(index), Some(source)) if index < source),
            "the index directory's warning comes before the source watcher's: \
             index at {index_at:?}, source at {source_at:?} in {warnings:?}"
        );
        assert_eq!(
            watching,
            (true, false),
            "the source watcher runs without one directory; the index watch failed"
        );
    }

    /// The source half takes the project's own watch config, as `serve`'s
    /// watcher does. A config that cannot be loaded leaves the half off, and
    /// the log says so in `serve`'s words.
    #[test]
    fn a_watch_config_that_cannot_be_loaded_is_logged() {
        let project = tempfile::tempdir().unwrap();
        let paths = IndexPaths::resolve(project.path(), None).unwrap();
        std::fs::create_dir_all(paths.current_root()).unwrap();
        std::fs::write(paths.config_toml(), "[indexing\n").unwrap();
        let hub = EventHub::new();
        let (watcher, warnings) = warnings_while(|| start_source_watcher(&hub, paths.project()));
        assert!(
            watcher.is_none(),
            "no source watcher starts without its config"
        );
        assert!(
            warnings.iter().any(|warning| {
                warning.contains("could not load project watch config; watcher disabled")
                    && warning.contains("config.toml")
            }),
            "a warning says the config could not be loaded: {warnings:?}"
        );
    }

    /// A source watcher whose start fails is logged as `serve` logs it, with
    /// the reason, and every path a warning names is escaped. inotify refuses
    /// the watch of a project directory this process may search but not
    /// read, so the root watch fails the start; with no index directory its
    /// watch fails too. The project's name holds a line feed.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_source_watcher_that_cannot_start_is_logged_with_its_paths_escaped() {
        use std::os::unix::fs::PermissionsExt;
        let parent = tempfile::tempdir().unwrap();
        let root = parent.path().join("line\nfeed");
        std::fs::create_dir(&root).unwrap();
        let paths = IndexPaths::resolve(&root, None).unwrap();
        std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o100)).unwrap();
        let _readable_again = ReadableAgain(root.clone());
        if std::fs::read_dir(&root).is_ok() {
            eprintln!(
                "skipped: this process reads a directory without read permission, so no watch of it fails"
            );
            return;
        }
        let project = codegraph_core::display::escape_path(paths.project()).into_owned();
        let index_dir = codegraph_core::display::escape_path(paths.current_root()).into_owned();
        let state = viewer_state(&paths);

        let (watching, warnings) = watch_once(&state);

        let mut problems = Vec::new();
        let named = format!("watch {project}: ");
        if !warnings.iter().any(|warning| {
            warning.contains("file watcher failed to start")
                && warning.contains(&named)
                && warning.contains("Permission denied")
        }) {
            problems.push(format!(
                "no `file watcher failed to start` warning naming {project:?} and the reason"
            ));
        }
        if !warnings
            .iter()
            .any(|warning| warning.contains("index directory") && warning.contains(&index_dir))
        {
            problems.push(format!("no index directory warning naming {index_dir:?}"));
        }
        for warning in warnings.iter().filter(|warning| warning.contains('\n')) {
            problems.push(format!("a raw line feed in {warning:?}"));
        }
        if watching != (false, false) {
            problems.push(format!("halves up {watching:?}, expected neither"));
        }
        assert!(problems.is_empty(), "{problems:#?} in {warnings:#?}");
    }
}
