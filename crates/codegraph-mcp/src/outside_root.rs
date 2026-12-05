//! Source of a stored file that lies outside the project root is never served.
//!
//! [`crate::CodeGraphEngine`] reads source for every view through one probe;
//! before it reads, [`containment`] (from `codegraph_core::containment`)
//! decides whether the stored path stays inside the root, first lexically and
//! then through the links on disk. The wording every view uses for a refused
//! file is kept here, so the views, their tests and the documentation quote
//! one text.

pub use codegraph_core::containment::OutsideReason;
pub(crate) use codegraph_core::containment::{Containment, containment};

/// The reason a refused file is not served, after `not served: `.
pub const NOT_SERVED_LEXICAL: &str =
    "its stored path leads outside the project root, so CodeGraph does not read it.";

/// The reason a file reached through a link out of the root is not served.
pub const NOT_SERVED_LINK: &str = "it resolves through a link to a location outside the project root, so CodeGraph does not serve its source.";

/// The start of the `codegraph context` notice naming the refused files.
pub const CONTEXT_NOTICE_PREFIX: &str =
    "left out the code of symbols in files outside the project root: ";

/// The wording the views use for an [`OutsideReason`].
pub trait OutsideReasonText {
    /// The sentence that follows `not served: ` for this reason.
    fn explanation(self) -> &'static str;

    /// `not served: <explanation>`, the note every view prints for the file.
    fn note(self) -> String;
}

impl OutsideReasonText for OutsideReason {
    fn explanation(self) -> &'static str {
        match self {
            Self::Lexical => NOT_SERVED_LEXICAL,
            Self::Link => NOT_SERVED_LINK,
        }
    }

    fn note(self) -> String {
        format!("not served: {}", self.explanation())
    }
}
