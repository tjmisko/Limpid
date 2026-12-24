//! Font families to prefer for the generic names. Without these the font
//! database falls back to Arial and Courier New.

/// Families for `sans-serif`, best first; the first one installed is used.
pub const SANS_SERIF: &[&str] = &["Segoe UI"];

/// Families for `monospace`, best first; the first one installed is used.
/// Cascadia Mono ships with Windows 11 and Windows Terminal; Consolas is
/// on every Windows since Vista.
pub const MONOSPACE: &[&str] = &["Cascadia Mono", "Consolas"];
