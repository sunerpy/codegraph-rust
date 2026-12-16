//! C# calls whose receiver the call itself names (`this.Helper()`,
//! `base.Helper()`), and method groups through a receiver
//! (`Task.Run(worker.Run)`).
//!
//! The extractor keeps a C# member call's receiver as written, so
//! `this.Helper()` arrives as `this.Helper`. Its receiver is the object
//! whose method is running: the call means the member the bare `Helper()`
//! would, a method of the types around the call or of the bases they list.
//! A `using static` type's methods belong to no object, so `this.` never
//! reaches them; after `base.` the members are those of the bases of the
//! innermost type around the call, past the type's own override. The name
//! is matched as the bare name is ([`match_by_exact_name_as`]), in that
//! scope, or not at all: a receiver word or a name guess never answers it.
//!
//! A method group through a receiver arrives as a function value that kept
//! it, `worker.Run` (upstream #3391). It is a use of the method of the
//! type the receiver's declaration gives it (a local, a parameter, a field
//! or a property), or of the type the receiver names (`Worker.Tick`), or of
//! nothing: a keyword type's methods are .NET's, an untyped receiver names
//! no type, and a property read (`w.Name`), captured the same way, is no
//! method.
//!
//! Each reference costs what the bare name's exact match costs, plus the
//! scope walk, which reads at most 40 types per candidate; a method group,
//! one lookup of its member's name, the receiver's declaration and one
//! method lookup on the type.

use std::collections::BTreeSet;
use std::sync::Arc;

use crate::csharp_types::{MemberScope, is_csharp_type_kind, is_csharp_type_visible};
use crate::name_matcher::{
    infer_local_receiver_declaration, match_by_exact_name_as, resolve_method_on_type,
};
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};
use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

/// `this.Name` or `base.Name` (whitespace around the `.` allowed), the
/// scope it names and the member: `None` for any other name.
fn self_member_call(name: &str) -> Option<(MemberScope, &str)> {
    let (scope, rest) = if let Some(rest) = name.strip_prefix("this") {
        (MemberScope::This, rest)
    } else {
        (MemberScope::Base, name.strip_prefix("base")?)
    };
    let member = rest.trim_start().strip_prefix('.')?.trim_start();
    crate::csharp_types::is_simple_identifier(member).then_some((scope, member))
}

/// A C# call written `this.M(…)` or `base.M(…)`: `Some` with what the bare
/// `M` names in that scope, `Some(None)` when nothing there does, and
/// `None` for any other reference.
pub(crate) fn match_csharp_self_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if reference.language != Language::CSharp || reference.reference_kind != EdgeKind::Calls {
        return None;
    }
    let (scope, member) = self_member_call(&reference.reference_name)?;
    let bare = RefView {
        reference_name: member.to_string(),
        ..reference.clone()
    };
    Some(
        match_by_exact_name_as(&bare, context, Some(scope)).map(|result| ResolvedRef {
            original: reference.clone(),
            ..result
        }),
    )
}

/// A C# method group through a receiver, `receiver.member` (upstream
/// #3391 `matchCsharpMethodGroup`): the method of the type the receiver is
/// declared with, else of the type a capitalized receiver names, or `None`.
/// No method of the name in the project leaves nothing to type (most such
/// values are a property or an enum member); a keyword type, a receiver
/// nothing types, a name two types share of which the file sees not
/// exactly one, and a member that is no method link nothing.
pub(crate) fn match_csharp_method_group(
    receiver: &str,
    member: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    if !context
        .get_nodes_by_name_shared(member)
        .iter()
        .any(|n| n.kind == NodeKind::Method && n.language == Language::CSharp)
    {
        return None;
    }
    let simple = crate::csharp_types::is_simple_identifier(receiver);
    let declared = if simple {
        infer_local_receiver_declaration(receiver, reference, context)
            .map(|(name, _)| name)
            .or_else(|| {
                crate::member_types::infer_member_receiver_type(receiver, reference, context)
            })
    } else {
        None
    };
    let type_name = match declared {
        Some(declared) if declared.starts_with(|c: char| c.is_ascii_lowercase()) => return None,
        Some(declared) => declared,
        None if simple && receiver.starts_with(|c: char| c.is_ascii_uppercase()) => {
            named_type(receiver, reference, context)?
        }
        None => return None,
    };
    let found = resolve_method_on_type(
        &type_name,
        member,
        reference,
        context,
        0.9,
        ResolvedBy::FunctionRef,
        None,
        0,
    )?;
    let target = context.get_node_by_id_shared(&found.target_node_id)?;
    (target.kind == NodeKind::Method && target.id != reference.from_node_id).then_some(found)
}

/// The C# type a capitalized receiver names: its name when one C# type has
/// it (its partial parts are one type), the qualified name of the one the
/// file can see when several do, and `None` when none does or the file sees
/// none or several.
fn named_type(
    receiver: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<String> {
    let types: Vec<Arc<Node>> = context
        .get_nodes_by_name_shared(receiver)
        .into_iter()
        .filter(|n| n.language == Language::CSharp && is_csharp_type_kind(n.kind))
        .collect();
    let qualified: BTreeSet<&str> = types.iter().map(|n| n.qualified_name.as_str()).collect();
    match qualified.len() {
        0 => None,
        1 => Some(receiver.to_string()),
        _ => {
            let type_ref = RefView {
                reference_name: receiver.to_string(),
                ..reference.clone()
            };
            let visible: BTreeSet<&str> = types
                .iter()
                .filter(|n| is_csharp_type_visible(n, &type_ref, context))
                .map(|n| n.qualified_name.as_str())
                .collect();
            let mut visible = visible.into_iter();
            match (visible.next(), visible.next()) {
                (Some(only), None) => Some(only.to_string()),
                _ => None,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_self_member_call_names_its_scope_and_member() {
        assert_eq!(
            self_member_call("this.Helper"),
            Some((MemberScope::This, "Helper"))
        );
        assert_eq!(self_member_call("base . X"), Some((MemberScope::Base, "X")));
        for other in [
            "this",
            "this.",
            "this.a.b",
            "this._x.Send",
            "thisHelper",
            "basement.Run",
            "base.Make().Send",
            "Helper",
            "other.Helper",
        ] {
            assert_eq!(self_member_call(other), None, "{other}");
        }
    }
}
