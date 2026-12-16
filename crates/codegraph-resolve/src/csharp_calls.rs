//! C# calls whose receiver the call itself names (`this.Helper()`,
//! `base.Helper()`), and method groups through a receiver
//! (`Task.Run(worker.Run)`).
//!
//! The extractor keeps a C# member call's receiver as written, so
//! `this.Helper()` arrives as `this.Helper`. Its receiver is the object
//! whose method is running, and C# looks the member up from a type outward,
//! taking the nearest type declaring it: after `this.` from the innermost
//! type around the call, after `base.` from the bases it lists. A member
//! declared `override` is no declaration there (§12.5), so a type that
//! only overrides the method is passed. An interface the type lists is no
//! `base`, though in an interface's own default method `this.` is that
//! interface, which reaches its base interfaces' members, and an outer
//! type's methods and a `using static` type's belong to no such object. The name is then matched as the bare name is
//! ([`match_by_exact_name_as`]) among that type's methods (its overloads),
//! or not at all: a receiver word or a name guess never answers it.
//!
//! A method group through a receiver arrives as a function value that kept
//! it, `worker.Run` (upstream #3391). It is a use of the method of the
//! type the receiver's declaration gives it (a local, a parameter, a field
//! or a property), or of the type the receiver names (`Worker.Tick`), or of
//! nothing: a keyword type's methods are .NET's, an untyped receiver names
//! no type, and a property read (`w.Name`), captured the same way, is no
//! method. C# looks the member up from that type through its bases and
//! stops at the nearest type declaring the name: a method there is the
//! group, and a property, field, constant or event there hides every method
//! of the name its bases declare (C# specification §12.5 member lookup,
//! §7.6.2.3 hiding through inheritance).
//!
//! A call on what a bare call returns, `GetMailer().Send()` (upstream
//! #3388), arrives as `GetMailer().Send`: C# reads the bare call as one of
//! a method of the types around it or their bases, or of a `using static`
//! type (not after `this.` or `base.`), and the receiver is the type that
//! method is declared to return. The call is to that type's method, or to
//! nothing when the methods found declare no return type, or not one.
//!
//! Each reference costs what the bare name's exact match costs, plus one
//! lookup of the member's name and one walk of at most 40 types; a method
//! group,
//! one lookup of its member's name, the receiver's declaration and one
//! method lookup on the type; a call on a call's result, one walk of the
//! types around it (at most 40) and one pass over the methods of the inner
//! call's name, declined past the same-name ceiling, then one method lookup.

use std::collections::{BTreeSet, HashSet};

use crate::csharp_types::{
    csharp_declared_supers, csharp_declares_event, csharp_member_head, csharp_owner_name,
    csharp_supertypes_of, innermost_csharp_type_around, is_csharp_type_kind,
    is_csharp_type_visible, is_csharp_value_member, member_owner,
};
use crate::name_matcher::{
    infer_local_receiver_declaration, match_by_exact_name_as, resolve_method_on_type,
};
use crate::types::{RefView, ResolutionContext, ResolvedBy, ResolvedRef};
use codegraph_core::types::{EdgeKind, Language, Node, NodeKind};

/// Where a C# member call's lookup starts: the object's own type
/// (`this.`) or the bases it lists (`base.`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MemberScope {
    This,
    Base,
}

/// The types whose methods a `this.` or `base.` call can mean: the one
/// nearest type declaring a method of its name, none when no type or more
/// than one at that distance does, and `None` (not judged) when no type
/// around the call was recovered.
pub(crate) struct SelfCallOwners {
    owners: Option<HashSet<String>>,
}

impl SelfCallOwners {
    /// Whether `n` is a method of one of the types.
    pub(crate) fn admits(&self, n: &Node) -> bool {
        n.kind == NodeKind::Method
            && self
                .owners
                .as_ref()
                .is_none_or(|owners| member_owner(n).is_some_and(|owner| owners.contains(owner)))
    }

    fn admits_none(&self) -> bool {
        self.owners.as_ref().is_some_and(HashSet::is_empty)
    }
}

/// Whether every C# type named `name` is an interface.
fn is_interface_only(name: &str, context: &dyn ResolutionContext) -> bool {
    let mut types = context
        .get_nodes_by_name_shared(name)
        .into_iter()
        .filter(|n| n.language == Language::CSharp && is_csharp_type_kind(n.kind))
        .peekable();
    types.peek().is_some() && types.all(|n| n.kind == NodeKind::Interface)
}

/// The nearest type declaring a method `member`, walked from the innermost
/// type around `reference` (`this.`) or from the bases it lists (`base.`),
/// level by level through every partial declaration's bases by name, at
/// most 40 types. A method declared `override` declares nothing there (C#
/// member lookup, §12.5): `base.M()` past a type that only overrides `M`
/// calls the declaration it overrides. Interfaces declare no method a
/// class's `this.` or `base.` call runs, so they are passed through; from
/// an interface's own default method, `this.` reaches the interface and
/// its base interfaces.
fn nearest_declaring_owners(
    reference: &RefView,
    member: &str,
    scope: MemberScope,
    context: &dyn ResolutionContext,
) -> SelfCallOwners {
    let Some(innermost) = innermost_csharp_type_around(reference, context) else {
        return SelfCallOwners { owners: None };
    };
    // C# member lookup leaves out a member declared `override` (§12.5): a
    // type that only overrides `M` declares no `M` of its own.
    let declaring: HashSet<String> = context
        .get_nodes_by_name_shared(member)
        .iter()
        .filter(|n| n.language == Language::CSharp && n.kind == NodeKind::Method)
        .filter(|n| !csharp_member_head(n, context).overrides)
        .filter_map(|n| member_owner(n).map(str::to_string))
        .collect();
    let mut level: Vec<String> = match scope {
        MemberScope::This => vec![innermost.name.clone()],
        MemberScope::Base => csharp_supertypes_of(&innermost.name, context).to_vec(),
    };
    // `this.` in an interface's default method is the interface itself,
    // whose members and its base interfaces' it reaches.
    let from_interface = scope == MemberScope::This && innermost.kind == NodeKind::Interface;
    let mut seen: HashSet<String> = HashSet::new();
    while !level.is_empty() && seen.len() < 40 {
        let mut hits: BTreeSet<String> = BTreeSet::new();
        let mut next = Vec::new();
        for name in level {
            if seen.len() >= 40 {
                break;
            }
            if !seen.insert(name.clone()) {
                continue;
            }
            if declaring.contains(&name) && (from_interface || !is_interface_only(&name, context)) {
                hits.insert(name.clone());
            }
            next.extend(csharp_supertypes_of(&name, context).iter().cloned());
        }
        if !hits.is_empty() {
            let owners = if hits.len() == 1 {
                hits.into_iter().collect()
            } else {
                HashSet::new()
            };
            return SelfCallOwners {
                owners: Some(owners),
            };
        }
        level = next;
    }
    SelfCallOwners {
        owners: Some(HashSet::new()),
    }
}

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

/// A C# call written `this.M(…)` or `base.M(…)`: `Some` with the method of
/// the nearest type declaring `M` the bare name's exact match picks,
/// `Some(None)` when no type, or more than one at that distance, declares
/// it, and `None` for any other reference.
pub(crate) fn match_csharp_self_call(
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> Option<Option<ResolvedRef>> {
    if reference.language != Language::CSharp || reference.reference_kind != EdgeKind::Calls {
        return None;
    }
    let (scope, member) = self_member_call(&reference.reference_name)?;
    let owners = nearest_declaring_owners(reference, member, scope, context);
    if owners.admits_none() {
        return Some(None);
    }
    let bare = RefView {
        reference_name: member.to_string(),
        ..reference.clone()
    };
    Some(
        match_by_exact_name_as(&bare, context, Some(&owners)).map(|result| ResolvedRef {
            original: reference.clone(),
            ..result
        }),
    )
}

/// Whether a property, field, constant or event hides every method named
/// `member` from a method group on `type_name` (C# member lookup, §12.5):
/// walked from the type through its bases by name, level by level (at
/// most 40 names), the nearest level where a type declares the name has
/// one declaring it as such a member. A method there stops the walk: it
/// hides its bases' members of the name that are no methods. A class's
/// members are its own and its base classes', so past the first level a
/// class (or struct) walks no interface, an interface its base interfaces;
/// an explicit interface implementation (`int IA.Level`) is no member by
/// its name. Of namesake types the one `reference`'s file sees is the
/// receiver's type, when it sees exactly one; otherwise each counts, and a
/// value member any of them declares at a level hides (fail closed).
fn hidden_by_a_value_member(
    type_name: &str,
    member: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    let named = context.get_nodes_by_name_shared(member);
    let mut methods: HashSet<&str> = HashSet::new();
    let mut values: HashSet<&str> = HashSet::new();
    for n in &named {
        if n.language != Language::CSharp {
            continue;
        }
        let Some(owner) = csharp_owner_name(&n.qualified_name) else {
            continue;
        };
        let method = n.kind == NodeKind::Method;
        if !method && !is_csharp_value_member(n) {
            continue;
        }
        if csharp_member_head(n, context).explicit {
            continue;
        }
        if method {
            methods.insert(owner);
        } else {
            values.insert(owner);
        }
    }
    let types_named = |name: &str| -> Vec<std::sync::Arc<Node>> {
        context
            .get_nodes_by_name_shared(name)
            .into_iter()
            .filter(|n| n.language == Language::CSharp && is_csharp_type_kind(n.kind))
            .collect()
    };
    let mut level = vec![type_name.to_string()];
    let mut seen: HashSet<String> = HashSet::new();
    let mut first = true;
    let mut interface = false;
    while !level.is_empty() && seen.len() < 40 {
        let mut method = false;
        let mut next = Vec::new();
        for name in level {
            if seen.len() >= 40 {
                break;
            }
            if !seen.insert(name.clone()) {
                continue;
            }
            let mut decls = types_named(&name);
            if first {
                let probe = RefView {
                    reference_name: name.clone(),
                    ..reference.clone()
                };
                let qualified: BTreeSet<&str> =
                    decls.iter().map(|d| d.qualified_name.as_str()).collect();
                let visible: BTreeSet<String> = decls
                    .iter()
                    .filter(|d| is_csharp_type_visible(d, &probe, context))
                    .map(|d| d.qualified_name.clone())
                    .collect();
                if qualified.len() > 1 && visible.len() == 1 {
                    decls.retain(|d| visible.contains(&d.qualified_name));
                }
                interface =
                    !decls.is_empty() && decls.iter().all(|d| d.kind == NodeKind::Interface);
            } else if !interface {
                decls.retain(|d| d.kind != NodeKind::Interface);
            }
            for decl in &decls {
                if values.contains(decl.qualified_name.as_str())
                    || csharp_declares_event(decl, member, context)
                {
                    return true;
                }
                method |= methods.contains(decl.qualified_name.as_str());
                if let Some(facts) = context.source_facts(&decl.file_path) {
                    next.extend(csharp_declared_supers(&facts, decl));
                }
            }
        }
        if method {
            return false;
        }
        first = false;
        level = next;
    }
    false
}

/// A C# method group through a receiver, `receiver.member` (upstream
/// #3391 `matchCsharpMethodGroup`): the method of the type the receiver is
/// declared with, else of the type a capitalized receiver names, or `None`.
/// No method of the name in the project leaves nothing to type (most such
/// values are a property or an enum member); a keyword type, a receiver
/// nothing types and a member that is no method link nothing, nor does a
/// value a property, field, constant or event nearer the type hides
/// ([`hidden_by_a_value_member`]: `v.Value` on a type whose `Value`
/// property hides its base's `Value(key)` method), while a method a type
/// declares hides its base's property of the name.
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
    let generic_free = type_name.split('<').next().unwrap_or(&type_name);
    let simple = generic_free
        .rsplit(['.', ':'])
        .next()
        .unwrap_or(generic_free);
    if hidden_by_a_value_member(simple, member, reference, context) {
        return None;
    }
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
    if target.kind != NodeKind::Method || target.id == reference.from_node_id {
        return None;
    }
    Some(found)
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
