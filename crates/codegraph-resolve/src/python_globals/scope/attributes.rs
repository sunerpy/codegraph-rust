//! Callable Python attributes. An assignment is evidence about a member,
//! not evidence that any project function of its spelling was assigned.
//! Keep the value only when the binding names one function unambiguously.

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Arc;

use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

use super::{Scopes, keyword, scopes, simple_name};
use crate::import_resolver::resolve_import_path;
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};

/// One direct function binding, in the declaring file or a module it
/// explicitly imports. Keep the imported spelling, even under an alias.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
pub struct Function {
    pub module: Option<String>,
    pub name: String,
}

/// A present key with no function is still a binding: a parameter value,
/// an opaque expression or several distinct writes.
pub type Attributes = BTreeMap<String, Option<Function>>;

pub(super) struct Write {
    class: usize,
    line: i64,
    member: String,
    value: Option<String>,
}

impl super::CallGlobals {
    fn class_at(&self, mut owner: Option<usize>) -> Option<usize> {
        while let Some(id) = owner {
            if !self.spans[id].function {
                return Some(id);
            }
            owner = self.spans[id].parent;
        }
        None
    }

    pub(super) fn class_writes(
        &self,
        statement: &str,
        owner: Option<usize>,
        line: i64,
        out: &mut Vec<Write>,
    ) {
        if !statement.contains('=') || keyword(statement, "def").is_some() {
            return;
        }
        let Some(class) = self.class_at(owner) else {
            return;
        };
        if owner != Some(class) && !statement.contains("self") && !statement.contains("cls") {
            return;
        }
        let Some(a) = super::assignment(statement).filter(|a| !a.augmented) else {
            return;
        };
        let value = a.value.trim();
        let value = ["staticmethod", "classmethod"]
            .iter()
            .find_map(|wrap| {
                value
                    .strip_prefix(wrap)?
                    .trim()
                    .strip_prefix('(')?
                    .strip_suffix(')')
            })
            .unwrap_or(value)
            .trim();
        for target in &a.targets {
            let target = target.split(':').next().unwrap_or_default().trim();
            let target = target.trim_matches(['(', ')', '[', ']']);
            for part in target.split(',') {
                let part = part.trim().trim_start_matches('*');
                let field = if let Some((receiver, member)) = part.split_once('.') {
                    if !matches!(receiver.trim(), "self" | "cls") {
                        continue;
                    }
                    member.trim()
                } else if owner == Some(class) {
                    part
                } else {
                    continue;
                };
                if simple_name(field) {
                    out.push(Write {
                        class,
                        line,
                        member: field.to_owned(),
                        value: (!target.contains(',')
                            && value.split('.').all(|word| simple_name(word.trim())))
                        .then(|| value.to_owned()),
                    });
                }
            }
        }
    }

    /// Read the same logical statements as Scopes, collecting targets
    /// without constructing local scopes, resolving imports or binding
    /// values. A write in any class of the file is enough to require the
    /// full lookup. Multiline and tuple assignments follow the same path.
    fn attribute_targets(&self, facts: &crate::source_facts::SourceFacts) -> HashSet<String> {
        let lines = super::Lines::of(facts);
        let scan = super::file_scan(facts);
        let mut writes = Vec::new();
        for i in 0..lines.len() {
            if !scan.statements[i] {
                continue;
            }
            let first = lines.get(i);
            if !first.contains('=') && scan.statements.get(i + 1).copied().unwrap_or(true) {
                continue;
            }
            let line = i as i64 + 1;
            let owner = self.statement_owner(first, line);
            if owner.is_none() {
                continue;
            }
            let text = super::statement_at(&lines, &scan, i);
            if !text.contains('=') {
                continue;
            }
            for statement in super::simple_statements(&super::blank_literals(&text)) {
                self.class_writes(statement, owner, line, &mut writes);
            }
        }
        writes.into_iter().map(|w| w.member).collect()
    }
}

impl Scopes {
    pub(super) fn finish_writes(&mut self, writes: Vec<Write>) {
        for Write {
            class,
            line,
            member,
            value,
        } in writes
        {
            let target = value.and_then(|name| self.bound_function(&name, line));
            self.scopes[class]
                .attributes
                .entry(member)
                .and_modify(|earlier| {
                    if *earlier != target {
                        *earlier = None
                    }
                })
                .or_insert(target);
        }
    }

    fn bound_function(&self, value: &str, line: i64) -> Option<Function> {
        let (head, member) = value
            .split_once('.')
            .map_or((value, None), |(head, member)| {
                (head.trim(), Some(member.trim()))
            });
        let scope = self.local(head, line).unwrap_or(&self.module);
        if scope
            .assigned
            .get(head)
            .is_some_and(|at| !scope.ordered || *at < line)
        {
            return None;
        }
        let declared = scope
            .defined
            .get(head)
            .is_some_and(|at| !scope.ordered || *at < line);
        if declared {
            return (std::ptr::eq(scope, &self.module)
                && member.is_none()
                && !scope.imports.contains_key(head))
            .then(|| Function {
                module: None,
                name: head.to_owned(),
            });
        }
        let imports = scope.imports_at(head, line)?;
        let [imp] = imports.as_slice() else {
            return None;
        };
        let name = match member {
            None if !imp.is_namespace => imp.exported_name.clone(),
            Some(member) if imp.is_namespace && simple_name(member) => member.to_owned(),
            _ => return None,
        };
        Some(Function {
            module: Some(imp.source.clone()),
            name,
        })
    }
}

/// Walk the actual base edges in the same snapshot as the enclosing call.
/// The fourth level is in range, the fifth is not.
fn bases(class: &Arc<Node>, ctx: &dyn ResolutionContext) -> Vec<Arc<Node>> {
    let mut seen = HashSet::from([class.id.clone()]);
    let mut todo = VecDeque::from([(Arc::clone(class), 0)]);
    let mut out = Vec::new();
    while let Some((node, level)) = todo.pop_front() {
        if level == crate::enclosing_members::SUPERTYPE_LEVELS {
            continue;
        }
        for base in ctx.get_supertype_nodes(&node.id) {
            if base.kind == NodeKind::Class && seen.insert(base.id.clone()) {
                if seen.len() > crate::enclosing_members::WALK_BUDGET {
                    return Vec::new();
                }
                todo.push_back((Arc::clone(&base), level + 1));
                out.push(base);
            }
        }
    }
    out
}

fn in_class(class: &Node, method: &Node) -> bool {
    method.kind == NodeKind::Method
        && class.file_path == method.file_path
        && method
            .qualified_name
            .rsplit_once("::")
            .is_some_and(|(owner, _)| owner == class.qualified_name)
}

fn read_receiver<'a>(r: &RefView, line: &'a str) -> Option<&'a str> {
    let text = line.get(usize::try_from(r.column).ok()?..)?;
    let (receiver, call) = text.split_once('.')?;
    if !matches!(receiver.trim_end(), "self" | "cls") {
        return None;
    }
    call.trim_start()
        .strip_prefix(&r.reference_name)?
        .trim_start()
        .starts_with('(')
        .then_some(receiver.trim_end())
}

impl Function {
    fn target(&self, file: &str, ctx: &dyn ResolutionContext) -> Option<Arc<Node>> {
        let file = match &self.module {
            Some(module) => {
                resolve_import_path(module, file, Language::Python, ctx).or_else(|| {
                    if module.starts_with('.') || !module.contains('.') {
                        return None;
                    }
                    crate::import_resolver::find_python_module_file(module, ctx, file)
                })?
            }
            None => file.to_owned(),
        };
        let mut named = ctx
            .get_nodes_by_name_shared(&self.name)
            .into_iter()
            .filter(|n| {
                n.language == Language::Python
                    && n.file_path == file
                    && n.qualified_name == self.name
                    && matches!(
                        n.kind,
                        NodeKind::Class
                            | NodeKind::Function
                            | NodeKind::Variable
                            | NodeKind::Constant
                    )
            });
        let first = named.next()?;
        (first.kind == NodeKind::Function && named.next().is_none()).then_some(first)
    }
}

pub(crate) fn self_call(
    resolved: Option<ResolvedRef>,
    r: &RefView,
    ctx: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if r.language != Language::Python
        || r.reference_kind != EdgeKind::Calls
        || !simple_name(&r.reference_name)
        || resolved
            .as_ref()
            .is_some_and(|v| v.resolved_by == ResolvedBy::Framework)
    {
        return resolved;
    }
    let Some(facts) = ctx.source_facts(&r.file_path) else {
        return resolved;
    };
    if !usize::try_from(r.line)
        .ok()
        .and_then(|n| n.checked_sub(1))
        .and_then(|i| facts.raw_line(i))
        .is_some_and(|line| read_receiver(r, line).is_some())
    {
        return resolved;
    }
    let table = facts.python_call_globals(|| super::CallGlobals::build(&r.file_path, &facts, ctx));
    let Some(owner) = table.class_at(table.owner(r.line)) else {
        return resolved;
    };
    let class = &table.nodes[owner];
    let target = resolved
        .as_ref()
        .and_then(|v| ctx.get_node_by_id_shared(&v.target_node_id));
    if target
        .as_ref()
        .is_some_and(|n| n.kind == NodeKind::Class || in_class(class, n))
    {
        return resolved;
    }
    let ancestors = table.spans[owner].bases.get_or_init(|| bases(class, ctx));
    if let Some(ref n) = target
        && n.kind == NodeKind::Method
    {
        if ancestors.iter().any(|base| in_class(base, n)) {
            return resolved;
        }
        if let Some((holder, _)) = n.qualified_name.rsplit_once("::")
            && ctx
                .get_nodes_by_qualified_name_shared(holder)
                .iter()
                .any(|derived| {
                    derived.kind == NodeKind::Class
                        && derived.file_path == n.file_path
                        && bases(derived, ctx).iter().any(|base| base.id == class.id)
                })
        {
            return resolved;
        }
    }
    let mut answer: Option<Arc<Node>> = None;
    for candidate in std::iter::once(class).chain(ancestors) {
        let Some(body) = ctx.source_facts(&candidate.file_path) else {
            continue;
        };
        let scan = super::file_scan(&body);
        if scan.scopes.get().is_none()
            && !scan
                .attribute_targets
                .get_or_init(|| {
                    let table = body.python_call_globals(|| {
                        super::CallGlobals::build(&candidate.file_path, &body, ctx)
                    });
                    table.attribute_targets(&body)
                })
                .contains(&r.reference_name)
        {
            continue;
        }
        let index = scopes(&candidate.file_path, &body, ctx);
        let Some(id) = index
            .table
            .class_at(index.table.owner(candidate.start_line))
        else {
            continue;
        };
        if let Some(binding) = index.scopes[id].attributes.get(&r.reference_name) {
            let value = binding.as_ref()?.target(&candidate.file_path, ctx)?;
            if answer.as_ref().is_some_and(|seen| seen.id != value.id) {
                return None;
            }
            answer = Some(value);
        }
    }
    if let Some(value) = answer {
        if target.as_ref().is_some_and(|n| n.id == value.id) {
            return resolved;
        }
        return Some(ResolvedRef::new(
            r.clone(),
            value.id.clone(),
            0.9,
            ResolvedBy::InstanceMethod,
        ));
    }
    resolved
}

/// Read the same class attributes for a sync row as for a call. One
/// statement pass per changed file, even if it holds many classes.
pub fn by_class(
    facts: &crate::source_facts::SourceFacts,
    nodes: &[Node],
) -> BTreeMap<String, Attributes> {
    let declarations: Vec<_> = nodes
        .iter()
        .filter(|node| {
            matches!(
                node.kind,
                NodeKind::Function | NodeKind::Method | NodeKind::Class
            )
        })
        .cloned()
        .map(Arc::new)
        .collect();
    let table = Arc::new(super::CallGlobals::declarations(&declarations));
    let scopes = Scopes::for_table(Arc::clone(&table), facts);
    table
        .nodes
        .iter()
        .zip(scopes.scopes)
        .filter(|(_, scope)| !scope.attributes.is_empty())
        .map(|(node, scope)| (node.id.clone(), scope.attributes))
        .collect()
}
