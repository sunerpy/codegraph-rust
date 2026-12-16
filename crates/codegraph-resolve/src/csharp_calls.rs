//! C# calls whose receiver the call itself names: `this.Helper()` and
//! `base.Helper()`.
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
//! Each reference costs what the bare name's exact match costs, plus the
//! scope walk, which reads at most 40 types per candidate.

use crate::csharp_types::MemberScope;
use crate::name_matcher::match_by_exact_name_as;
use crate::types::{RefView, ResolutionContext, ResolvedRef};
use codegraph_core::types::{EdgeKind, Language};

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
