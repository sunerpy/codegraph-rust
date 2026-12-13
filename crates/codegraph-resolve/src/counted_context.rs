//! A context that counts what resolution reads of the context it wraps, so a
//! test can bound a walk's work without a clock.

use std::cell::Cell;
use std::sync::Arc;

use codegraph_core::types::{Language, Node, NodeKind};

use crate::source_facts::SourceFacts;
use crate::types::{ImportMapping, ResolutionContext};

/// Wraps a context and counts two kinds of read: lookups (nodes by name,
/// qualified name, lower name, kind, file or id, and a file's text or source
/// facts) and reads of the pass's tables (the name matcher's and the C#
/// tables, where the walks keep their memos).
pub(crate) struct CountedContext<'c> {
    inner: &'c dyn ResolutionContext,
    lookups: Cell<usize>,
    tables: Cell<usize>,
    /// The name matcher tables to answer with instead of the wrapped
    /// context's, when a test builds its own.
    name_matcher_tables: Option<Arc<crate::name_matcher::NameMatcherTables>>,
}

impl<'c> CountedContext<'c> {
    pub(crate) fn new(inner: &'c dyn ResolutionContext) -> Self {
        Self {
            inner,
            lookups: Cell::new(0),
            tables: Cell::new(0),
            name_matcher_tables: None,
        }
    }

    /// [`Self::new`], answering with `tables` for the name matcher's.
    pub(crate) fn with_name_matcher_tables(
        inner: &'c dyn ResolutionContext,
        tables: Arc<crate::name_matcher::NameMatcherTables>,
    ) -> Self {
        Self {
            name_matcher_tables: Some(tables),
            ..Self::new(inner)
        }
    }

    /// The reads of the pass's tables so far.
    pub(crate) fn table_reads(&self) -> usize {
        self.tables.get()
    }

    /// The lookups so far.
    pub(crate) fn lookups(&self) -> usize {
        self.lookups.get()
    }

    /// Every read so far: the lookups and the reads of the pass's tables.
    pub(crate) fn reads(&self) -> usize {
        self.lookups.get() + self.tables.get()
    }

    fn looked_up(&self) {
        self.lookups.set(self.lookups.get() + 1);
    }

    fn read_tables(&self) {
        self.tables.set(self.tables.get() + 1);
    }
}

impl ResolutionContext for CountedContext<'_> {
    fn get_nodes_in_file(&self, file_path: &str) -> Vec<Node> {
        self.looked_up();
        self.inner.get_nodes_in_file(file_path)
    }
    fn get_nodes_in_file_shared(&self, file_path: &str) -> Vec<Arc<Node>> {
        self.looked_up();
        self.inner.get_nodes_in_file_shared(file_path)
    }
    fn get_nodes_by_name(&self, name: &str) -> Vec<Node> {
        self.looked_up();
        self.inner.get_nodes_by_name(name)
    }
    fn get_nodes_by_name_shared(&self, name: &str) -> Vec<Arc<Node>> {
        self.looked_up();
        self.inner.get_nodes_by_name_shared(name)
    }
    fn get_nodes_by_qualified_name(&self, qualified_name: &str) -> Vec<Node> {
        self.looked_up();
        self.inner.get_nodes_by_qualified_name(qualified_name)
    }
    fn get_nodes_by_qualified_name_shared(&self, qualified_name: &str) -> Vec<Arc<Node>> {
        self.looked_up();
        self.inner
            .get_nodes_by_qualified_name_shared(qualified_name)
    }
    fn get_nodes_by_kind(&self, kind: NodeKind) -> Vec<Node> {
        self.looked_up();
        self.inner.get_nodes_by_kind(kind)
    }
    fn get_nodes_by_kind_shared(&self, kind: NodeKind) -> Vec<Arc<Node>> {
        self.looked_up();
        self.inner.get_nodes_by_kind_shared(kind)
    }
    fn file_exists(&self, file_path: &str) -> bool {
        self.inner.file_exists(file_path)
    }
    fn read_file(&self, file_path: &str) -> Option<String> {
        self.looked_up();
        self.inner.read_file(file_path)
    }
    fn read_file_shared(&self, file_path: &str) -> Option<Arc<str>> {
        self.looked_up();
        self.inner.read_file_shared(file_path)
    }
    fn source_facts(&self, file_path: &str) -> Option<Arc<SourceFacts>> {
        self.looked_up();
        self.inner.source_facts(file_path)
    }
    fn get_project_root(&self) -> &str {
        self.inner.get_project_root()
    }
    fn get_all_files(&self) -> Vec<String> {
        self.inner.get_all_files()
    }
    fn get_nodes_by_lower_name(&self, lower_name: &str) -> Vec<Node> {
        self.looked_up();
        self.inner.get_nodes_by_lower_name(lower_name)
    }
    fn get_nodes_by_lower_name_shared(&self, lower_name: &str) -> Vec<Arc<Node>> {
        self.looked_up();
        self.inner.get_nodes_by_lower_name_shared(lower_name)
    }
    fn get_node_by_id(&self, id: &str) -> Option<Node> {
        self.looked_up();
        self.inner.get_node_by_id(id)
    }
    fn get_node_by_id_shared(&self, id: &str) -> Option<Arc<Node>> {
        self.looked_up();
        self.inner.get_node_by_id_shared(id)
    }
    fn get_import_mappings(&self, file_path: &str, language: Language) -> Vec<ImportMapping> {
        self.inner.get_import_mappings(file_path, language)
    }
    fn compiled_regex(&self, pattern: &str) -> Option<regex::Regex> {
        self.inner.compiled_regex(pattern)
    }
    fn csharp_tables(&self) -> Arc<crate::csharp_types::CsharpTables> {
        self.read_tables();
        self.inner.csharp_tables()
    }
    fn name_matcher_tables(&self) -> Arc<crate::name_matcher::NameMatcherTables> {
        self.read_tables();
        match &self.name_matcher_tables {
            Some(tables) => Arc::clone(tables),
            None => self.inner.name_matcher_tables(),
        }
    }
}
