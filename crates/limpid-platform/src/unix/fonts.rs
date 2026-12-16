//! Font families to prefer for the generic names. Empty on Unix: fontconfig
//! or the system's own defaults already choose well.

/// Families for `sans-serif`, best first; the first one installed is used.
pub const SANS_SERIF: &[&str] = &[];

/// Families for `monospace`, best first; the first one installed is used.
pub const MONOSPACE: &[&str] = &[];
