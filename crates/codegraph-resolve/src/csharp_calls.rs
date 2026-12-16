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
//! A call on what a bare call returns, `GetMailer().Send()` (upstream
//! #3388), arrives as `GetMailer().Send`: C# reads the bare call as one of
//! a method of the types around it or their bases, or of a `using static`
//! type (not after `this.` or `base.`), and the receiver is the type that
//! method is declared to return. The call is to that type's method, or to
//! nothing when the methods found declare no return type, or not one.
//!
//! Each reference costs what the bare name's exact match costs, plus the
//! scope walk, which reads at most 40 types per candidate; a method group,
//! one lookup of its member's name, the receiver's declaration and one
//! method lookup on the type; a call on a call's result, one walk of the
//! types around it (at most 40) and one pass over the methods of the inner
//! call's name, declined past the same-name ceiling, then one method lookup.

use std::collections::BTreeSet;

use crate::csharp_types::{MemberScope, is_csharp_type_kind};
use crate::name_matcher::{
    infer_local_receiver_declaration, match_by_exact_name_as, resolve_method_on_type,
};
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};
use codegraph_core::types::{EdgeKind, Language, NodeKind};

/// `this.Name` or `base.Name` (whitespace around the `.` allowed), the
/// scope it names and the member: `None` for any other name.
fn self_member_call(name: &str) -> Option<(MemberScope, &str)> {
    let scope = if name.starts_with("this") {
        MemberScope::This
    } else {
        MemberScope::Base
    };
    let member = self_member_prefix(name)?;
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
/// nothing types and a member that is no method link nothing.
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
        None if simple
            && receiver.starts_with(|c: char| c.is_ascii_uppercase())
            && context
                .get_nodes_by_name_shared(receiver)
                .iter()
                .any(|n| n.language == Language::CSharp && is_csharp_type_kind(n.kind)) =>
        {
            receiver.to_string()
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

/// The method name a C# call result's inner call is written with, and
/// whether `this.` or `base.` comes before it: `GetMailer`,
/// `this.GetMailer`, `Get<Mailer>` (a generic method's type arguments are
/// no part of its name). `None` for any other inner call.
fn call_result_inner(inner: &str) -> Option<(bool, &str)> {
    let (own, rest) = match self_member_prefix(inner) {
        Some(rest) => (true, rest),
        None => (false, inner),
    };
    let name = match rest.find('<') {
        Some(open) if rest.ends_with('>') => &rest[..open],
        Some(_) => return None,
        None => rest,
    };
    crate::csharp_types::is_simple_identifier(name).then_some((own, name))
}

/// What follows `this.` or `base.` (whitespace around the `.` allowed).
fn self_member_prefix(text: &str) -> Option<&str> {
    let rest = text
        .strip_prefix("this")
        .or_else(|| text.strip_prefix("base"))?;
    Some(rest.trim_start().strip_prefix('.')?.trim_start())
}

/// Whether a C# call result's inner call is written after `this.` or
/// `base.` (`this.GetMailer().Send`), the one dotted inner call
/// [`match_csharp_call_result_call`] reads.
pub(crate) fn is_self_call_result_inner(inner: &str) -> bool {
    call_result_inner(inner).is_some_and(|(own, _)| own)
}

/// A C# call written on what a bare call returns, `inner().method`
/// (upstream #3388 `matchCsharpCallResultCall`): the method of the type the
/// methods named like the inner call are declared to return, of those a
/// bare name reaches (the types around the call and their bases, or a
/// `using static` type when no `this.` or `base.` is written). `None` when
/// no such method declares a return type, when they declare more than one,
/// past the same-name ceiling, or when the type has no such method.
pub(crate) fn match_csharp_call_result_call(
    inner: &str,
    method: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<ResolvedRef> {
    let (own, name) = call_result_inner(inner)?;
    let candidates = context.get_nodes_by_name_shared(name);
    if candidates.len() > crate::name_matcher::ambiguous_name_ceiling() {
        return None;
    }
    let statics = if own {
        None
    } else {
        Some(crate::csharp_types::csharp_static_usings(
            &reference.file_path,
            context,
        ))
    };
    let around = crate::csharp_types::csharp_types_around_reached(reference, context);
    let mut returns: BTreeSet<&str> = BTreeSet::new();
    for candidate in &candidates {
        if candidate.language != Language::CSharp || candidate.kind != NodeKind::Method {
            continue;
        }
        let Some(returned) = candidate.return_type.as_deref().filter(|r| !r.is_empty()) else {
            continue;
        };
        let Some(owner) = crate::csharp_types::member_owner(candidate) else {
            continue;
        };
        let in_reach = statics
            .as_ref()
            .is_some_and(|statics| statics.contains(owner))
            || around.as_ref().is_some_and(|around| around.contains(owner));
        if in_reach {
            returns.insert(returned);
        }
    }
    let mut returns = returns.into_iter();
    let (Some(returned), None) = (returns.next(), returns.next()) else {
        return None;
    };
    resolve_method_on_type(
        returned,
        method,
        reference,
        context,
        0.85,
        ResolvedBy::InstanceMethod,
        None,
        0,
    )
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

    #[test]
    fn a_call_result_inner_call_names_its_method() {
        assert_eq!(call_result_inner("GetMailer"), Some((false, "GetMailer")));
        assert_eq!(
            call_result_inner("this.GetMailer"),
            Some((true, "GetMailer"))
        );
        assert_eq!(call_result_inner("base . Make"), Some((true, "Make")));
        assert_eq!(call_result_inner("Get<Mailer>"), Some((false, "Get")));
        assert_eq!(
            call_result_inner("this.Get<Dictionary<string, int>>"),
            Some((true, "Get"))
        );
        for other in [
            "Factory.Create",
            "a.b.Get",
            "Get<Mailer",
            "Get<int>x",
            "this.a.Get",
            "",
            "(x)",
        ] {
            assert_eq!(call_result_inner(other), None, "{other}");
            assert!(!is_self_call_result_inner(other), "{other}");
        }
        assert!(is_self_call_result_inner("this.Get<int>"));
        assert!(!is_self_call_result_inner("GetMailer"));
    }
}
