//! Windows verbatim paths (`\\?\C:\...`), as `canonicalize` returns them.
//! Pure string logic, built on every OS so its tests run everywhere.

/// Win32's path limit in UTF-16 units, counting the terminating NUL.
const MAX_PATH: usize = 260;

/// DOS device names, reserved in every directory with any extension.
const RESERVED: [&str; 30] = [
    "CON",
    "PRN",
    "AUX",
    "NUL",
    "CONIN$",
    "CONOUT$",
    "COM1",
    "COM2",
    "COM3",
    "COM4",
    "COM5",
    "COM6",
    "COM7",
    "COM8",
    "COM9",
    "COM\u{b9}",
    "COM\u{b2}",
    "COM\u{b3}",
    "LPT1",
    "LPT2",
    "LPT3",
    "LPT4",
    "LPT5",
    "LPT6",
    "LPT7",
    "LPT8",
    "LPT9",
    "LPT\u{b9}",
    "LPT\u{b2}",
    "LPT\u{b3}",
];

/// `path` without its `\\?\` prefix when what follows is a plain drive path
/// that means the same thing without it: `\\?\C:\x` is `C:\x`. `None` when
/// the prefix must stay (UNC and device paths, names Win32 would rewrite or
/// refuse, paths too long for Win32) or there is none.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn strip(path: &str) -> Option<&str> {
    let plain = path.strip_prefix(r"\\?\")?;
    let bytes = plain.as_bytes();
    let drive =
        bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'\\';
    if !drive || plain.encode_utf16().count() >= MAX_PATH || plain.contains('/') {
        return None;
    }
    plain[3..].split('\\').all(plain_component).then_some(plain)
}

/// Whether Win32 reads `component` as written: not `.` or `..`, no trailing
/// dot or space (Win32 drops them), and not a reserved device name.
fn plain_component(component: &str) -> bool {
    if component.is_empty() {
        return true;
    }
    if component.ends_with(['.', ' ']) {
        return false;
    }
    let stem = component.split('.').next().unwrap_or(component);
    let stem = stem.trim_end_matches(' ');
    !RESERVED
        .iter()
        .any(|reserved| stem.eq_ignore_ascii_case(reserved))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_strip_the_prefix_when_a_plain_drive_path_follows() {
        assert_eq!(
            strip(r"\\?\C:\Users\me\notes.md"),
            Some(r"C:\Users\me\notes.md")
        );
        assert_eq!(strip(r"\\?\d:\a b\c"), Some(r"d:\a b\c"));
        assert_eq!(strip(r"\\?\C:\"), Some(r"C:\"));
    }

    #[test]
    fn should_keep_the_prefix_when_the_path_is_unc_or_a_device() {
        assert_eq!(strip(r"\\?\UNC\server\share\x.md"), None);
        assert_eq!(strip(r"\\?\GLOBALROOT\Device\x"), None);
        assert_eq!(strip(r"\\?\Volume{0a1b}\x"), None);
        assert_eq!(strip(r"\\?\C:"), None);
        assert_eq!(strip(r"\\?\C:x"), None);
    }

    #[test]
    fn should_return_none_when_there_is_no_prefix() {
        assert_eq!(strip(r"C:\Users\me"), None);
        assert_eq!(strip("/home/me/notes.md"), None);
        assert_eq!(strip(r"\\.\pipe\limpid"), None);
        assert_eq!(strip(""), None);
    }

    #[test]
    fn should_keep_the_prefix_when_win32_would_read_a_component_differently() {
        assert_eq!(strip(r"\\?\C:\dir\file."), None);
        assert_eq!(strip(r"\\?\C:\dir \file"), None);
        assert_eq!(strip(r"\\?\C:\dir\..\file"), None);
        assert_eq!(strip(r"\\?\C:\dir\.\file"), None);
        assert_eq!(strip(r"\\?\C:\dir\con"), None);
        assert_eq!(strip(r"\\?\C:\dir\NUL.txt"), None);
        assert_eq!(strip(r"\\?\C:\dir\com1 .md"), None);
        assert_eq!(strip(r"\\?\C:\a/b"), None);
        assert_eq!(strip(r"\\?\C:\dir\console.md"), Some(r"C:\dir\console.md"));
    }

    #[test]
    fn should_keep_the_prefix_when_the_path_is_too_long_for_win32() {
        let long = format!(r"\\?\C:\{}", "a".repeat(257));
        assert_eq!(strip(&long), None);
        let fits = format!(r"\\?\C:\{}", "a".repeat(256));
        assert_eq!(strip(&fits).map(str::len), Some(259));
    }

    #[test]
    fn should_count_utf16_units_not_bytes_for_the_length_limit() {
        let wide = format!(r"\\?\C:\{}", "é".repeat(200));
        assert_eq!(strip(&wide).map(|plain| plain.chars().count()), Some(203));
    }

    #[test]
    fn should_keep_the_prefix_when_a_component_is_a_console_device() {
        assert_eq!(strip(r"\\?\C:\dir\CONIN$"), None);
        assert_eq!(strip(r"\\?\C:\dir\conout$.txt"), None);
        assert_eq!(strip(r"\\?\C:\dir\CONIN$x"), Some(r"C:\dir\CONIN$x"));
    }

    #[test]
    fn should_keep_the_prefix_when_a_component_is_a_superscript_device() {
        for name in [
            "COM\u{b9}",
            "COM\u{b2}",
            "COM\u{b3}",
            "LPT\u{b9}",
            "LPT\u{b2}",
            "LPT\u{b3}",
            "com\u{b2}.md",
        ] {
            assert_eq!(strip(&format!(r"\\?\C:\dir\{name}")), None, "{name}");
        }
        assert_eq!(
            strip("\\\\?\\C:\\dir\\COM\u{2074}"),
            Some("C:\\dir\\COM\u{2074}")
        );
    }

    #[test]
    fn should_count_utf16_units_for_characters_outside_the_bmp_at_the_limit() {
        // Each of these is one char, two UTF-16 units, four bytes.
        let astral = "\u{1d49c}";
        let fits = format!(r"\\?\C:\{}", astral.repeat(128));
        assert_eq!(
            strip(&fits).map(|plain| plain.encode_utf16().count()),
            Some(259)
        );
        let over = format!(r"\\?\C:\{}a", astral.repeat(128));
        assert_eq!(strip(&over), None);
    }
}
