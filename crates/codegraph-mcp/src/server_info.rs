//! The `serverInfo` of every `initialize` answer (`SERVER_INFO`, `session.ts`).
//!
//! The rmcp handler's `get_info`, the hand-rolled server's
//! [`crate::initialize_result`] and the daemon proxy, which answers
//! `initialize` with [`crate::initialize_result_for`], all take it from
//! [`server_info`], so a host sees the same name, title, version and icon
//! whichever way it reaches the server.

use std::sync::OnceLock;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rmcp::model::{Icon, Implementation};

/// `SERVER_INFO.name`: the machine name hosts key on.
pub(crate) const SERVER_NAME: &str = "codegraph";
/// `SERVER_INFO.title`: the name a host may show in place of [`SERVER_NAME`].
const SERVER_TITLE: &str = "CodeGraph";
/// `SERVER_INFO.version` — follows the real crate version (`CARGO_PKG_VERSION`),
/// so it auto-tracks release-please bumps instead of drifting.
const SERVER_VERSION: &str = env!("CARGO_PKG_VERSION");

/// The viewer's BrandMark (`ui/src/components/BrandMark.svelte`) as the website
/// serves it, `docs/site/public/codegraph-logo.svg` without its comment: an
/// outlined node, a filled node and the edge between them on a navy tile.
/// Written out so a reader can see it is shapes and nothing else; a test keeps
/// it equal to the website's file.
const BRAND_MARK_SVG: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 36 36" width="36" height="36" role="img" aria-label="CodeGraph">
  <rect width="36" height="36" rx="10" fill="#0B1220" />
  <rect x="10.75" y="10.75" width="5.5" height="5.5" rx="1.4" fill="none" stroke="#E7EDF5" stroke-width="1.5" />
  <path d="M16.25 13.5 C 21 13.5 22.5 15 22.5 19" fill="none" stroke="#E7EDF5" stroke-width="1.5" stroke-linecap="round" />
  <rect x="19" y="19" width="7" height="7" rx="1.8" fill="#F97316" />
</svg>
"##;

const SVG_MIME_TYPE: &str = "image/svg+xml";

/// [`BRAND_MARK_SVG`] as a `data:` URI, so no host has to fetch the icon.
fn icon_src() -> &'static str {
    static SRC: OnceLock<String> = OnceLock::new();
    SRC.get_or_init(|| {
        format!(
            "data:{SVG_MIME_TYPE};base64,{}",
            STANDARD.encode(BRAND_MARK_SVG)
        )
    })
}

/// The server's `serverInfo`: name, title, crate version and one icon.
///
/// `title` and `icons` are newer than the oldest protocol revision the server
/// negotiates, so a host that does not know them passes over them. The icon
/// has no `sizes`: the field is optional and says nothing about an SVG, and a
/// host on an SDK that typed it as a string (`@modelcontextprotocol/sdk` 1.18)
/// would fail the whole handshake on the array form the spec settled on.
pub(crate) fn server_info() -> Implementation {
    Implementation::new(SERVER_NAME, SERVER_VERSION)
        .with_title(SERVER_TITLE)
        .with_icons(vec![Icon::new(icon_src()).with_mime_type(SVG_MIME_TYPE)])
}
