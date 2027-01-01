pub mod claude;
pub mod codex;
pub mod command_history;
pub mod delivery_log;
pub mod doc;
pub mod file_refs;
pub mod grammars;
pub mod highlight;
pub mod listen;
pub mod math;
pub mod opencode;
pub mod page_meta;
pub mod pi;
pub mod recent;
pub mod replies;
pub mod session_turns;
pub mod yank_pieces;
pub mod zoom;

// Defined in the crate that the launcher and the bridge link too.
pub use limpid_shared::{agent_page, paths, settings, spec, transport, turn_index};

pub const AGENT_INSTRUCTIONS: &str = "Put questions that need the user's answer under a `## Questions` heading as a numbered list; give suggested answers as nested `- ` items. Answers the user gives through Limpid arrive complete; only pull the Limpid page if they are unclear.";
