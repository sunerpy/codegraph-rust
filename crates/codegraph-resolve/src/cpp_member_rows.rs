//! What C and C++ resolution reads of one file's text when it types a
//! receiver in another file, recorded per file so that a sync can tell what
//! a change moved (the sync's `cpp_member_rows` lane).
//!
//! An `auto` local's initializer and a chained call read the return type a
//! function's declaration writes, with the function's own template
//! parameters and those in scope there, and look its names up from where it
//! is declared, through the usings of that file before it
//! ([`crate::cpp_chains`]); a call on a data member reads the member's
//! declaration in its class's own lines ([`crate::cpp_members`]). None of
//! that is a node: the index keeps a return type's last name only, and no
//! data member at all. The text is gone once a file changes on disk, so
//! every full index writes a row per C/C++ file ([`CppMemberRow`]) and a sync
//! compares a changed file's row with its new text.

use std::collections::HashMap;
use std::sync::Arc;

use codegraph_core::types::{Language, Node, NodeKind};
use serde::{Deserialize, Serialize};

use crate::cpp_type_aliases::is_class_kind;
use crate::source_facts::SourceFacts;

/// Prefix of a file's row key in `project_metadata`.
pub const ROW_KEY_PREFIX: &str = "cpp_member_surface:";

/// The row key of `file_path`.
pub fn row_key(file_path: &str) -> String {
    format!("{ROW_KEY_PREFIX}{file_path}")
}

/// Whether a file of `language` has a row.
pub fn has_row(language: Language) -> bool {
    matches!(language, Language::C | Language::Cpp)
}

/// What separates the parts of a reading.
const PART: char = '\u{1}';

#[cfg(any(test, feature = "test-hooks"))]
thread_local! {
    /// The steps the rows' reading counted on this thread ([`count_steps`]).
    static STEPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts `n` steps of reading a row or comparing rows, in a test or
/// `test-hooks` build only, apart from the lanes' budgeted steps: a row is
/// read as a file is re-extracted, before the lanes' budget begins.
#[doc(hidden)]
#[inline]
pub fn count_steps(n: usize) {
    #[cfg(any(test, feature = "test-hooks"))]
    STEPS.with(|steps| steps.set(steps.get().saturating_add(n)));
    #[cfg(not(any(test, feature = "test-hooks")))]
    let _ = n;
}

/// The steps counted on this thread since the last call ([`count_steps`]).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)]
pub fn take_steps() -> usize {
    STEPS.with(|steps| steps.replace(0))
}

/// What resolution reads of one C/C++ file for receivers typed in other
/// files. Each list is in file order.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CppMemberRow {
    /// `(name, qualified name, reading)` of each function and method: the
    /// return type its declaration writes, its own template parameters, the
    /// template parameters in scope there, and how many of the file's usings
    /// come before it, as [`crate::cpp_receivers`] reads them.
    #[serde(default, rename = "r", skip_serializing_if = "Vec::is_empty")]
    pub returns: Vec<(String, String, String)>,
    /// `(name, class qualified name, reading)` of each name a class's own
    /// lines may declare as a data member ([`crate::cpp_members`]): the
    /// template parameters in scope there, how many of the file's usings come
    /// before the class, and every own line that may declare it, in order,
    /// with the parentheses open where it starts and a type written alone on
    /// the line above.
    #[serde(default, rename = "m", skip_serializing_if = "Vec::is_empty")]
    pub members: Vec<(String, String, String)>,
    /// The usings, using directives and namespace aliases the file writes,
    /// in order, as a class lookup from it reads them.
    #[serde(default, rename = "u", skip_serializing_if = "String::is_empty")]
    pub usings: String,
    /// `(class qualified name, methods)` of each class, in file order, with
    /// the methods its own lines declare
    /// ([`crate::cpp_members::methods_declared_on`]) in the order they first
    /// do: a bare call in the class's methods finds one before a function of
    /// its name around the class, whether or not a node holds it.
    #[serde(default, rename = "d", skip_serializing_if = "Vec::is_empty")]
    pub declared: Vec<(String, Vec<String>)>,
    /// `(class qualified name, bases)` of each class writing a base, in file
    /// order, each base as `(its last name, whether it depends on the
    /// template parameters around the class)`, as
    /// [`crate::cpp_members`]' member lookup reads them: a bare name is not
    /// looked up in a dependent base.
    #[serde(default, rename = "b", skip_serializing_if = "Vec::is_empty")]
    pub bases: Vec<(String, Vec<(String, bool)>)>,
    /// What the file's `#include`s spell, in order, as its import nodes
    /// record them: which of several declarations of a class a caller's
    /// member lookup reads is the one its file includes
    /// ([`crate::cpp_members`]).
    #[serde(default, rename = "i", skip_serializing_if = "Vec::is_empty")]
    pub includes: Vec<String>,
}

impl CppMemberRow {
    /// The row of the C/C++ file whose text is `source` and whose nodes are
    /// `nodes`. Linear in the text and the nodes, times how deep classes
    /// nest: each function's return type reads its first three lines and the
    /// three above it, and its template parameters the heads of the classes
    /// around it in the file, kept per node; each class reads its own span's
    /// lines and the nodes starting in it once ([`count_steps`]).
    pub fn of(
        source: &str,
        nodes: &[Node],
        member_names: &dyn Fn(&crate::cpp_members::MemberLine) -> Vec<String>,
    ) -> Self {
        let facts = SourceFacts::new(Arc::from(source));
        let shared: Vec<Arc<Node>> = nodes.iter().cloned().map(Arc::new).collect();
        let mut classes: HashMap<&str, Vec<Arc<Node>>> = HashMap::new();
        for node in &shared {
            if is_class_kind(node.kind) {
                classes
                    .entry(node.qualified_name.as_str())
                    .or_default()
                    .push(Arc::clone(node));
            }
        }
        let named = |scope: &str| classes.get(scope).cloned().unwrap_or_default();
        let usings = crate::cpp_supertypes::cpp_usings_of_source(source);
        // How many usings come before a line (they are in text order).
        let usings_before = |line: i64| {
            usings.partition_point(|using: &crate::cpp_supertypes::CppUsing| using.line < line)
        };
        let mut functions: Vec<&Arc<Node>> = shared
            .iter()
            .filter(|node| {
                matches!(node.kind, NodeKind::Function | NodeKind::Method) && has_row(node.language)
            })
            .collect();
        functions.sort_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        });
        let returns = functions
            .into_iter()
            .map(|function| {
                let written = crate::cpp_receivers::written_return_type_in(function, &facts)
                    .unwrap_or_default();
                let own = crate::cpp_receivers::own_template_parameters_in(function, &facts);
                let around =
                    crate::cpp_type_aliases::template_parameters_in(function, &facts, &named);
                let before = usings_before(function.start_line);
                let around: Vec<&str> = around.iter().map(String::as_str).collect();
                count_steps(1);
                (
                    function.name.clone(),
                    function.qualified_name.clone(),
                    format!(
                        "{written}{PART}{}{PART}{}{PART}{before}",
                        own.join(","),
                        around.join(",")
                    ),
                )
            })
            .collect();
        let mut classes_in_order: Vec<&Arc<Node>> = shared
            .iter()
            .filter(|node| is_class_kind(node.kind) && has_row(node.language))
            .collect();
        classes_in_order.sort_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        });
        // The nodes by the line they start on, so that a class reads only
        // those starting in its span.
        let mut by_start: Vec<Arc<Node>> = shared.clone();
        by_start.sort_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        });
        let mut members = Vec::new();
        let mut declared = Vec::new();
        let mut bases = Vec::new();
        for class in classes_in_order {
            let last = class.end_line.max(class.start_line);
            let first = by_start.partition_point(|node| node.start_line < class.start_line);
            let past = by_start.partition_point(|node| node.start_line <= last);
            let lines = crate::cpp_members::member_lines_in(class, &facts, &by_start[first..past]);
            let around = crate::cpp_type_aliases::template_parameters_in(class, &facts, &named);
            let around: Vec<&str> = around.iter().map(String::as_str).collect();
            let before = usings_before(class.start_line);
            let specifiers = crate::cpp_receivers::base_specifiers_in(class, &facts);
            count_steps(1 + specifiers.iter().map(String::len).sum::<usize>());
            if !specifiers.is_empty() {
                bases.push((
                    class.qualified_name.clone(),
                    specifiers
                        .iter()
                        .map(|specifier| {
                            let name = crate::name_matcher::cpp_last_segment(
                                crate::cpp_type_aliases::strip_template_arguments(specifier).trim(),
                            )
                            .to_string();
                            let dependent = crate::cpp_chains::words_of(specifier)
                                .any(|word| around.contains(&word));
                            (name, dependent)
                        })
                        .collect(),
                ));
            }
            // Each name's lines, in the order the class writes them.
            let mut by_name: Vec<(String, String)> = Vec::new();
            let mut at: HashMap<String, usize> = HashMap::new();
            let mut methods: Vec<&str> = Vec::new();
            for line in &lines {
                for method in crate::cpp_members::methods_declared_on(line) {
                    count_steps(1);
                    if !methods.contains(&method) {
                        methods.push(method);
                    }
                }
                let reading = format!(
                    "{}\t{}\t{}",
                    line.depth,
                    line.above
                        .as_ref()
                        .map_or("", |(above, _, _)| above.as_str()),
                    line.code
                );
                for name in member_names(line) {
                    count_steps(1);
                    match at.get(&name) {
                        Some(&index) => {
                            by_name[index].1.push('\n');
                            by_name[index].1.push_str(&reading);
                        }
                        None => {
                            at.insert(name.clone(), by_name.len());
                            by_name.push((name, reading.clone()));
                        }
                    }
                }
            }
            for (name, read) in by_name {
                members.push((
                    name,
                    class.qualified_name.clone(),
                    format!("{}{PART}{before}{PART}{read}", around.join(",")),
                ));
            }
            declared.push((
                class.qualified_name.clone(),
                methods.into_iter().map(str::to_string).collect(),
            ));
        }
        let usings = usings
            .iter()
            .map(|using| format!("{:?} {} {}", using.kind, using.name, using.path))
            .collect::<Vec<_>>()
            .join(";");
        let mut includes: Vec<&Node> = nodes
            .iter()
            .filter(|node| node.kind == NodeKind::Import && has_row(node.language))
            .collect();
        includes.sort_by(|a, b| {
            (a.start_line, a.start_column, &a.id).cmp(&(b.start_line, b.start_column, &b.id))
        });
        count_steps(includes.len());
        let includes = includes.into_iter().map(|node| node.name.clone()).collect();
        Self {
            returns,
            members,
            usings,
            declared,
            bases,
            includes,
        }
    }

    /// The return type a reading of [`Self::returns`] records, as written.
    pub fn written_return(reading: &str) -> &str {
        reading.split(PART).next().unwrap_or_default()
    }

    /// The lines a reading of [`Self::members`] records, as code.
    pub fn member_lines(reading: &str) -> &str {
        reading.splitn(3, PART).nth(2).unwrap_or_default()
    }

    /// No function, no member, no using and no declared method: no row
    /// records it.
    pub fn is_empty(&self) -> bool {
        self.returns.is_empty()
            && self.members.is_empty()
            && self.usings.is_empty()
            && self.declared.is_empty()
            && self.bases.is_empty()
            && self.includes.is_empty()
    }

    pub fn encode(&self) -> String {
        serde_json::to_string(self).expect("C/C++ member row encodes")
    }

    pub fn decode(value: &str) -> Option<Self> {
        serde_json::from_str(value).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(kind: NodeKind, name: &str, qualified: &str, line: i64, end: i64) -> Node {
        Node {
            id: format!("{}:{qualified}:{line}", kind.as_str()),
            kind,
            name: name.to_string(),
            qualified_name: qualified.to_string(),
            file_path: "a.h".to_string(),
            language: Language::Cpp,
            start_line: line,
            end_line: end,
            start_column: 0,
            end_column: 0,
            docstring: None,
            signature: None,
            visibility: None,
            is_exported: false,
            is_async: false,
            is_static: false,
            is_abstract: false,
            decorators: Vec::new(),
            type_parameters: Vec::new(),
            return_type: None,
            updated_at: 0,
        }
    }

    #[test]
    fn a_row_records_what_a_function_is_declared_to_return() {
        let source = "namespace ns {\nusing ::other::Thing;\nclass Box {\n public:\n  template <typename T>\n  const T* Get() const { return nullptr; }\n};\nItemA* Make() { return nullptr; }\n}  // namespace ns\n";
        let mut get = node(NodeKind::Method, "Get", "ns::Box::Get", 6, 6);
        get.start_column = 2;
        let nodes = vec![
            node(NodeKind::Class, "Box", "ns::Box", 3, 7),
            get,
            node(NodeKind::Function, "Make", "ns::Make", 8, 8),
        ];
        let row = CppMemberRow::of(source, &nodes, &|_| Vec::new());
        assert_eq!(
            row.returns,
            [
                (
                    "Get".to_string(),
                    "ns::Box::Get".to_string(),
                    "const T*\u{1}T\u{1}T\u{1}1".to_string()
                ),
                (
                    "Make".to_string(),
                    "ns::Make".to_string(),
                    "ItemA*\u{1}\u{1}\u{1}1".to_string()
                ),
            ]
        );
        assert_eq!(CppMemberRow::written_return(&row.returns[1].2), "ItemA*");
        assert!(row.usings.contains("::other::Thing"));
        assert_eq!(CppMemberRow::decode(&row.encode()), Some(row));
    }

    /// A file of `n` classes, each with a method and two members: its row
    /// takes steps in proportion to its lines and nodes, each class reading
    /// the nodes in its own span only.
    #[test]
    fn a_row_takes_steps_in_proportion_to_its_text_and_nodes() {
        let steps = |n: usize| {
            let mut source = String::from("using ns::Thing;\n");
            let mut nodes = Vec::new();
            for i in 0..n {
                let line = 6 * i as i64 + 2;
                source.push_str(&format!(
                    "class C{i} {{\n public:\n  void M{i}() {{}}\n  Thing* t{i}_;\n  int n{i}_ = 0;\n}};\n"
                ));
                nodes.push(node(
                    NodeKind::Class,
                    &format!("C{i}"),
                    &format!("C{i}"),
                    line,
                    line + 5,
                ));
                let mut method = node(
                    NodeKind::Method,
                    &format!("M{i}"),
                    &format!("C{i}::M{i}"),
                    line + 2,
                    line + 2,
                );
                method.start_column = 2;
                nodes.push(method);
            }
            take_steps();
            let row = CppMemberRow::of(&source, &nodes, &|line| {
                line.code
                    .contains(';')
                    .then(|| "m".to_string())
                    .into_iter()
                    .collect()
            });
            assert_eq!(row.members.len(), n);
            assert_eq!(row.returns.len(), n);
            take_steps()
        };
        let (half, whole) = (steps(200), steps(400));
        assert!(
            whole <= half * 5 / 2,
            "200 classes read in {half} steps, 400 in {whole}"
        );
    }

    #[test]
    fn a_class_s_own_lines_start_past_its_head() {
        let source = "class Iterator : public Base,\n                 public Other {\n public:\n  Thing* thing_;\n};\nstruct C0 { int n_; void N(); };\n";
        let facts = SourceFacts::new(Arc::from(source));
        let iterator = Arc::new(node(NodeKind::Class, "Iterator", "Iterator", 1, 5));
        let c0 = Arc::new(node(NodeKind::Struct, "C0", "C0", 6, 6));
        let nodes = vec![Arc::clone(&iterator), Arc::clone(&c0)];
        let lines = crate::cpp_members::member_lines_in(&iterator, &facts, &nodes);
        assert_eq!(
            lines.iter().map(|line| line.index).collect::<Vec<_>>(),
            [1, 2, 3, 4]
        );
        assert_eq!(lines[0].code.trim(), "");
        assert_eq!(lines[0].from, "                 public Other {".len());
        assert_eq!(lines[2].code, "  Thing* thing_;");
        let lines = crate::cpp_members::member_lines_in(&c0, &facts, &nodes);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].code.trim(), "int n_; void N(); };");
        assert_eq!(lines[0].from, "struct C0 {".len());
    }
}
