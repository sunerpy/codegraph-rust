//! A method a call is guessed to reach by its name alone that is the method
//! making the call (upstream `isForeignReceiverSelfLoop`, `0b194448`, with
//! the C# exception of `092e6cf8`).
//!
//! When nothing types a receiver, [`crate::name_matcher::match_method_call`]
//! takes the one method of a name whose owner the receiver shares a word
//! with. A wrapper handing its call on to another object
//! (`wrapped.unbind(value)` inside `WrappedMapping::unbind`, Play's
//! `proxied.acceptsURL(url)`) therefore linked the method making the call,
//! which then looked recursive to callers and impact. A receiver that is an
//! explicit, other object is not the caller's own instance, so that
//! candidate is the one guess known to be wrong, and the call gets no edge:
//! no edge beats a wrong one. The scorer of several candidates already
//! refuses the caller itself (upstream #2221). Recursion through another
//! instance of the caller's own type loses its edge with the wrong ones, as
//! upstream accepts.
//!
//! Three kinds of receiver keep the guess:
//!
//! - one naming the current object, or its own class or base: `this`,
//!   `self`, `Self`, `super`, `cls`;
//! - any receiver of a Go call: a Go method's receiver and a struct's fields
//!   are typed before this guess, so a Go call that still reaches it is on a
//!   local the resolver could not type, mostly a range variable over the
//!   type's own children (cobra's `sub.checkCommandGroups()` over
//!   `c.commands`), which recurses;
//! - in a C# extension method, an element a lambda of its body receives
//!   (serilog's `Select(e => e.LiteralValue())` inside
//!   `LiteralValue(this LogEventPropertyValue @this)`), which walks a
//!   value's children as a Go range variable does
//!   ([`crate::csharp_extensions::is_extension_element_call`]).

use codegraph_core::types::{Language, Node};

use crate::types::{RefView, ResolutionContext};

/// Receivers that name the current object, or its own class or base: a call
/// through one of them may recurse into the method it is written in
/// (upstream `SELF_RECEIVERS`).
const SELF_RECEIVERS: [&str; 5] = ["this", "self", "Self", "super", "cls"];

/// Whether `candidate`, the one method of the called name that a guess by
/// name would take for `reference` on `receiver`, is the method making the
/// call, reached through another object: that guess is no answer.
pub(crate) fn is_foreign_receiver_self_loop(
    candidate: &Node,
    receiver: &str,
    reference: &RefView,
    context: &dyn ResolutionContext,
) -> bool {
    candidate.id == reference.from_node_id
        && !SELF_RECEIVERS.contains(&receiver)
        && reference.language != Language::Go
        && !crate::csharp_extensions::is_extension_element_call(
            candidate, receiver, reference, context,
        )
}
