//! What `limpid`, the SSH bridge, `limpid-core` and the viewer share: settings
//! and paths, the messages on the viewer's socket, agent pages on disk with
//! their metadata and turn index, and the feedback kept beside a page.
//!
//! Nothing here parses Markdown, highlights, typesets or draws: `limpid` links
//! this crate and only passes a path to the viewer. `limpid-core` re-exports
//! it, so code that links `limpid-core` reaches the same items there.

pub mod agent_page;
pub mod page_meta;
pub mod paths;
pub mod replies;
pub mod settings;
pub mod spec;
pub mod transport;
pub mod turn;
pub mod turn_index;
