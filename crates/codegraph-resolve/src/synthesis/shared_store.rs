//! The store a synthesis stage run's steps share, and how a step reads it:
//! through its [`View`](super::stage::View), one store call at a time, or
//! through the resolution context the view hands out
//! ([`SharedStoreContext`]), one context call at a time. Reference
//! resolution and every other caller of [`StoreResolutionContext`] read
//! their own borrow of the store; only the stage takes a lock.

use std::cell::RefCell;
use std::mem::ManuallyDrop;

use codegraph_store::Store;

use crate::context::{DetachedContext, StoreResolutionContext};

/// A read's answer while the lock is held: `Some` once the read returned.
/// It has no drop glue, so a read adds no use of the drop glue of
/// `Option<R>`, which every [`StoreRef::read`] and [`SharedStoreContext::call`]
/// would otherwise add for its own `R`: under the release profile one more
/// use can stop the compiler inlining that drop glue into the code of the
/// store and the plain context, which reference resolution runs. Only a
/// panic between the read's return and the end of the lock's call could
/// leak the answer, and nothing there panics.
type Answer<R> = Option<ManuallyDrop<R>>;

/// A store the threads of one synthesis stage run share: the lock
/// owns the stage's only borrow of it, so each read holds the one
/// connection for its own call and the next reader, on any thread, waits
/// for it. A reader must not call anything that takes another lock or
/// runs rayon work while it holds this one.
pub(super) trait SharedStore: Send + Sync {
    /// Run `read` over the store, holding the lock for that call alone.
    fn with_store(&self, read: &mut dyn FnMut(&Store));
}

impl SharedStore for std::sync::Mutex<&mut Store> {
    fn with_store(&self, read: &mut dyn FnMut(&Store)) {
        // A panicking reader leaves no half-done write behind: every reader
        // only reads, and the panic goes on to fail the stage.
        let store = self
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        read(&store);
    }
}

/// How a synthesis read reaches its store: a borrow of its own, or the
/// store a synthesis stage run's steps share behind a lock.
#[derive(Clone, Copy)]
pub(super) enum StoreRef<'a> {
    Borrowed(&'a Store),
    Shared(&'a (dyn SharedStore + 'a)),
}

impl<'a> From<&'a Store> for StoreRef<'a> {
    fn from(store: &'a Store) -> Self {
        Self::Borrowed(store)
    }
}

impl StoreRef<'_> {
    /// `read` over the store; a shared one is locked for the call alone.
    pub(super) fn read<R>(self, read: impl FnOnce(&Store) -> R) -> R {
        match self {
            Self::Borrowed(store) => read(store),
            Self::Shared(shared) => {
                let mut read = Some(read);
                // Held without drop glue (see [`Answer`]).
                let mut answer: Answer<R> = None;
                shared.with_store(&mut |store| {
                    if let Some(read) = read.take() {
                        answer = Some(ManuallyDrop::new(read(store)));
                    }
                });
                ManuallyDrop::into_inner(answer.expect("a shared store runs its reader once"))
            }
        }
    }
}

/// A [`StoreResolutionContext`] over the store a stage run's steps share.
/// Each call holds the lock for the whole of the context's method, its store
/// reads and the work around them, and runs the context's own code over the
/// locked store; between calls the context is kept apart from the store
/// ([`DetachedContext`]). So the context's code is compiled once: a step
/// runs the code reference resolution runs over its plain borrow, which
/// takes no lock and branches on no kind of store. None of the context's
/// methods a step calls through [`super::context::ViewContext`] runs rayon
/// work, takes another of the stage's locks or calls back into the step;
/// the context's `files_containing`, which reads files in parallel, is not
/// one of them. The configuration loaders read their files from disk with
/// the lock held, once per context.
pub(super) struct SharedStoreContext<'a> {
    store: &'a (dyn SharedStore + 'a),
    project_root: String,
    max_file_size: u64,
    /// The context between calls; `None` while a call runs, and after a call
    /// that panicked, which fails its step.
    context: RefCell<Option<DetachedContext>>,
}

impl<'a> SharedStoreContext<'a> {
    /// The context over `store` rooted at `project_root`, reading files up
    /// to `max_file_size`.
    pub(super) fn new(
        store: &'a (dyn SharedStore + 'a),
        project_root: String,
        max_file_size: u64,
    ) -> Self {
        let mut context = None;
        store.with_store(&mut |locked| {
            context = Some(
                StoreResolutionContext::new(locked, project_root.clone())
                    .with_max_file_size(max_file_size)
                    .detach(),
            );
        });
        Self {
            store,
            project_root,
            max_file_size,
            context: RefCell::new(context),
        }
    }

    /// The project root the context reads under.
    pub(super) fn project_root(&self) -> &str {
        &self.project_root
    }

    /// The largest file the context reads.
    pub(super) fn max_file_size(&self) -> u64 {
        self.max_file_size
    }

    /// `call` over the context, over the store locked for the call alone.
    pub(super) fn call<R>(&self, call: impl FnOnce(&StoreResolutionContext<'_>) -> R) -> R {
        let mut detached = self.context.borrow_mut().take();
        assert!(
            detached.is_some(),
            "a shared store context is called again inside a call, or after a call panicked"
        );
        let mut call = Some(call);
        // Held without drop glue (see [`Answer`]).
        let mut answer: Answer<R> = None;
        self.store.with_store(&mut |locked| {
            if let (Some(call), Some(context)) = (call.take(), detached.take()) {
                let context = context.attach(locked);
                answer = Some(ManuallyDrop::new(call(&context)));
                detached = Some(context.detach());
            }
        });
        *self.context.borrow_mut() = detached;
        ManuallyDrop::into_inner(answer.expect("a shared store runs its reader once"))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::{Arc, Mutex};
    use std::time::UNIX_EPOCH;

    use codegraph_core::types::{FileRecord, Language};
    use codegraph_store::Store;

    use super::{SharedStore, SharedStoreContext};
    use crate::types::ResolutionContext;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "cg-shared-store-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn file(path: &str) -> FileRecord {
        FileRecord {
            path: path.to_string(),
            content_hash: String::new(),
            language: Language::TypeScript,
            size: 0,
            modified_at: 0,
            indexed_at: 0,
            node_count: 0,
            errors: Vec::new(),
            generated: false,
        }
    }

    /// What the context read and built is kept from one call to the next:
    /// the file list read by the first call is the one the second is given,
    /// though a file was indexed in between.
    #[test]
    fn a_shared_store_context_keeps_what_it_read_between_calls() {
        let dir = temp_dir("keeps");
        let mut store = Store::open(&dir.join("index.db")).unwrap();
        store.upsert_file(&file("src/a.ts")).unwrap();
        let shared = Mutex::new(&mut store);
        let lock: &dyn SharedStore = &shared;
        let context = SharedStoreContext::new(lock, dir.to_string_lossy().into_owned(), 4096);
        let first = context.call(|context| context.get_all_files_shared());
        lock.with_store(&mut |store| {
            store.upsert_file(&file("src/b.ts")).unwrap();
        });
        let second = context.call(|context| context.get_all_files_shared());
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(*second, vec!["src/a.ts".to_string()]);
        assert_eq!(context.call(|context| context.max_file_size()), 4096);
        assert_eq!(
            context.call(|context| context.get_project_root().to_string()),
            context.project_root()
        );
        drop(context);
        drop(shared);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// A call that panics fails its step: the context is not reused after
    /// it, and the poisoned lock still serves every other reader.
    #[test]
    fn a_call_after_a_panicked_call_fails_and_the_lock_still_serves() {
        let dir = temp_dir("panicked");
        let mut store = Store::open(&dir.join("index.db")).unwrap();
        store.upsert_file(&file("src/a.ts")).unwrap();
        let shared = Mutex::new(&mut store);
        let lock: &dyn SharedStore = &shared;
        let context = SharedStoreContext::new(lock, dir.to_string_lossy().into_owned(), 4096);
        let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            context.call(|_| -> bool { panic!("a reader's bug") })
        }));
        assert!(panicked.is_err());
        assert!(shared.is_poisoned());
        let again = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            context.call(|context| context.is_indexed_file("src/a.ts"))
        }));
        let message = again.unwrap_err();
        assert!(
            message
                .downcast_ref::<&str>()
                .is_some_and(|message| message.contains("after a call panicked"))
        );
        let other = SharedStoreContext::new(lock, dir.to_string_lossy().into_owned(), 4096);
        assert!(other.call(|context| context.is_indexed_file("src/a.ts")));
        drop((context, other));
        drop(shared);
        drop(store);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
