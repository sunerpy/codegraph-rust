//! Language-specific extraction contracts.
//!
//! Mirrors the upstream `LanguageExtractor` interface from
//! `upstream extraction/tree-sitter-types.ts:73-254`. The generic
//! dispatcher in [`crate::walker`] consumes this trait the same way the upstream
//! `TreeSitterExtractor.visitNode` consumes `EXTRACTORS[language]` in
//! `tree-sitter.ts:355-578`.

use codegraph_core::types::{Language, NodeKind};
use tree_sitter::{Language as TsLanguage, Node};

#[derive(Debug, Clone)]
pub struct ImportInfo {
    pub module_name: String,
    pub signature: String,
    pub handled_refs: bool,
}

pub trait LanguageSpec: Sync {
    fn language(&self) -> Language;
    fn tree_sitter_language(&self) -> TsLanguage;

    /// Select the tree-sitter grammar for a specific file's SOURCE, defaulting
    /// to [`Self::tree_sitter_language`]. Only the dual-grammar CFML spec
    /// overrides this (cfscript vs cfml tag grammar, chosen by a first-token
    /// dialect sniff); every other spec inherits the default so its parse path
    /// is byte-identical.
    fn tree_sitter_language_for_source(&self, _source: &str) -> TsLanguage {
        self.tree_sitter_language()
    }

    fn function_types(&self) -> &'static [&'static str];
    fn class_types(&self) -> &'static [&'static str];
    fn method_types(&self) -> &'static [&'static str];
    fn interface_types(&self) -> &'static [&'static str];
    fn struct_types(&self) -> &'static [&'static str];
    fn enum_types(&self) -> &'static [&'static str];

    /// Node types extracted as [`NodeKind::Union`] through the shared aggregate
    /// path. Empty by default: only C, C++, ObjC (`union_specifier`) and Rust
    /// (`union_item`) have a union declaration. TypeScript's `A | B` is
    /// deliberately NOT here — it stays a `type_alias`, as upstream PR #1516
    /// decided.
    fn union_types(&self) -> &'static [&'static str] {
        &[]
    }
    fn enum_member_types(&self) -> &'static [&'static str];
    fn type_alias_types(&self) -> &'static [&'static str];
    fn import_types(&self) -> &'static [&'static str];
    fn call_types(&self) -> &'static [&'static str];
    fn variable_types(&self) -> &'static [&'static str];

    fn field_types(&self) -> &'static [&'static str] {
        &[]
    }

    fn property_types(&self) -> &'static [&'static str] {
        &[]
    }

    fn module_types(&self) -> &'static [&'static str] {
        &[]
    }

    fn package_types(&self) -> &'static [&'static str] {
        &[]
    }

    fn extra_class_node_types(&self) -> &'static [&'static str] {
        &[]
    }

    fn name_field(&self) -> &'static str;
    fn body_field(&self) -> &'static str;
    fn params_field(&self) -> &'static str;
    fn return_field(&self) -> &'static str;

    fn pre_parse(&self, source: &str, file_path: &str) -> String {
        let _ = file_path;
        source.to_string()
    }

    fn resolve_body<'tree>(&self, _node: Node<'tree>, _body_field: &str) -> Option<Node<'tree>> {
        None
    }

    fn resolve_name(&self, _node: Node<'_>, _source: &str) -> Option<String> {
        None
    }

    /// The node a declaration is wrapped in, whose preceding comment documents
    /// it (upstream `getDeclarationWrapper`): a C/C++ type defined in a
    /// declaration's type, `struct Foo { … } foo;`, is documented by the
    /// comment above the declaration.
    fn declaration_wrapper<'tree>(&self, _node: Node<'tree>) -> Option<Node<'tree>> {
        None
    }

    /// Whether a docstring leaves out the comments that belong to the line
    /// above it (upstream `docstringSkipsTrailingComments`): one written after
    /// code on its line, and any that begins on the line such a comment ends.
    fn docstring_skips_trailing_comments(&self) -> bool {
        false
    }

    /// Whether a docstring keeps only the comments that end on the line right
    /// above the declaration, with the ones written on the lines just before
    /// them (upstream `docstringSkipsDetachedComments`): a blank line ends
    /// it, and a comment that ends on the declaration's own line documents
    /// nothing.
    fn docstring_skips_detached_comments(&self) -> bool {
        false
    }

    /// Whether a docstring's text leaves out the comment directives Go tools
    /// read, like `//go:embed static` or `//nolint:errcheck` (upstream
    /// `docstringSkipsDirectives`). They still count as comments where the
    /// other options decide where the docstring starts.
    fn docstring_skips_directives(&self) -> bool {
        false
    }

    fn classify_class_node(&self, _node: Node<'_>) -> NodeKind {
        NodeKind::Class
    }

    fn interface_kind(&self) -> NodeKind {
        NodeKind::Interface
    }

    fn methods_are_top_level(&self) -> bool {
        false
    }

    /// A bodiless `struct NAME;` is a COMPLETE definition, not a forward
    /// declaration. Opt-in, because the default is the C-shaped rule: in
    /// C/C++/ObjC `struct Foo;` really is a forward declaration and must stay
    /// unindexed (`c_bodiless_forward_struct_is_skipped`). Rust has no forward
    /// declarations, so the unit form is always a definition
    /// (upstream #1513/PR #1514).
    fn allow_bodiless_struct(&self) -> bool {
        false
    }

    fn get_signature(&self, _node: Node<'_>, _source: &str) -> Option<String> {
        None
    }

    /// Prose that lives INSIDE the node's body rather than in a preceding
    /// comment — Python's bare first-statement string (upstream
    /// `getBodyDocstring`, #1905). Cleaned text, or `None`.
    fn body_docstring(&self, _node: Node<'_>, _source: &str) -> Option<String> {
        None
    }

    fn get_return_type(&self, _node: Node<'_>, _source: &str) -> Option<String> {
        None
    }

    fn get_visibility(&self, _node: Node<'_>) -> Option<String> {
        None
    }

    fn is_exported(&self, _node: Node<'_>, _source: &str) -> bool {
        false
    }

    fn is_async(&self, _node: Node<'_>) -> bool {
        false
    }

    fn is_static(&self, _node: Node<'_>, _source: &str) -> bool {
        false
    }

    /// Whether a callable declaration is abstract. C++ uses this for pure
    /// virtual methods (`virtual int read() = 0;`); other languages inherit the
    /// concrete default.
    fn is_abstract(&self, _node: Node<'_>, _source: &str) -> bool {
        false
    }

    fn is_const(&self, _node: Node<'_>) -> bool {
        false
    }

    fn is_misparsed_function(&self, _name: &str, _node: Node<'_>, _source: &str) -> bool {
        false
    }

    fn get_receiver_type(&self, _node: Node<'_>, _source: &str) -> Option<String> {
        None
    }

    fn extract_property_name(&self, _node: Node<'_>, _source: &str) -> Option<String> {
        None
    }

    /// Mirrors the upstream `classifyTsClassMember` (typescript.ts:16-38): a class field
    /// is a method only when its initializer is callable; default true.
    fn class_member_is_method(&self, _node: Node<'_>, _source: &str) -> bool {
        true
    }

    fn resolve_type_alias_kind(&self, _node: Node<'_>, _source: &str) -> Option<NodeKind> {
        None
    }

    fn extract_package(&self, _node: Node<'_>, _source: &str) -> Option<String> {
        None
    }

    fn extract_bare_call(&self, _node: Node<'_>, _source: &str) -> Option<String> {
        None
    }

    fn extract_import(&self, _node: Node<'_>, _source: &str) -> Option<ImportInfo> {
        None
    }

    /// Extra symbol-level modifiers merged into the node's decorators list.
    /// Mirrors the upstream `extractModifiers` hook (`tree-sitter.ts:626-634`),
    /// used by Kotlin for `expect`/`actual` markers (kotlin.ts:271-293) and
    /// by ArkTS for its decorators' names (`arkts.ts`, upstream #1186).
    fn extract_modifiers(&self, _node: Node<'_>, _source: &str) -> Vec<String> {
        Vec::new()
    }
}

pub(crate) fn has_type(types: &[&str], node_type: &str) -> bool {
    types.contains(&node_type)
}
