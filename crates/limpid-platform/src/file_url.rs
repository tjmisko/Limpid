//! `file://` URLs and the paths they name. Plain text work, so both the
//! Unix and the Windows rules are built and tested on every OS; the
//! functions without `_as` use the rules of the OS this is built for.

use std::{borrow::Cow, path::Path};

/// A `file://` URL for `path`, percent-encoding every byte outside the
/// unreserved set and `/`, so spaces and parentheses survive inside a
/// Markdown link target.
///
/// On Windows `C:\a\b.md` becomes `file:///C:/a/b.md` and
/// `\\server\share\b.md` becomes `file://server/share/b.md`; a `\\?\` prefix
/// is dropped first.
pub fn from_path(path: &Path) -> String {
    from_path_as(path.as_os_str().as_encoded_bytes(), cfg!(windows))
}

/// [`from_path`] with the OS rules chosen by `windows`.
pub fn from_path_as(path: &[u8], windows: bool) -> String {
    let mut url = String::from("file://");
    if !windows {
        encode(path, &mut url);
        return url;
    }
    let path: Vec<u8> = path
        .iter()
        .map(|byte| if *byte == b'\\' { b'/' } else { *byte })
        .collect();
    let mut rest = path.as_slice();
    if let Some(share) = rest.strip_prefix(b"//?/UNC/") {
        // `\\?\UNC\server\share\x`: the host comes first, as in `//server/share/x`.
        encode(share, &mut url);
        return url;
    }
    rest = rest.strip_prefix(b"//?/").unwrap_or(rest);
    if let Some(share) = rest.strip_prefix(b"//") {
        encode(share, &mut url);
        return url;
    }
    if has_drive(rest) {
        // The drive's colon stays as it is: `file:///C:/x`.
        url.push('/');
        url.push(char::from(rest[0]));
        url.push(':');
        rest = &rest[2..];
    }
    encode(rest, &mut url);
    url
}

fn has_drive(path: &[u8]) -> bool {
    path.len() >= 2 && path[0].is_ascii_alphabetic() && path[1] == b':'
}

fn encode(bytes: &[u8], url: &mut String) {
    for byte in bytes {
        let unreserved = byte.is_ascii_alphanumeric() || b"-._~/".contains(byte);
        if unreserved {
            url.push(char::from(*byte));
            continue;
        }
        url.push_str(&format!("%{byte:02X}"));
    }
}

/// The path text in what follows `file://` in a URL, still percent-encoded
/// and with any query or fragment still on it. On Unix that is the text
/// itself. On Windows `/C:/a/b.md` is `C:/a/b.md`, and `server/share/b.md`
/// is `\\server\share\b.md`; a `localhost` host is this machine.
pub fn to_path_text(rest: &str) -> Cow<'_, str> {
    to_path_text_as(rest, cfg!(windows))
}

/// [`to_path_text`] with the OS rules chosen by `windows`.
pub fn to_path_text_as(rest: &str, windows: bool) -> Cow<'_, str> {
    if !windows {
        return Cow::Borrowed(rest);
    }
    let rest = match rest.strip_prefix("localhost") {
        Some(local) if local.starts_with('/') => local,
        _ => rest,
    };
    let Some(local) = rest.strip_prefix('/') else {
        if rest.is_empty() {
            return Cow::Borrowed(rest);
        }
        // A host and a share.
        return Cow::Owned(format!(r"\\{}", rest.replace('/', r"\")));
    };
    if has_drive(local.as_bytes()) && matches!(local.as_bytes().get(2), None | Some(b'/' | b'\\'))
    {
        return Cow::Borrowed(local);
    }
    Cow::Borrowed(rest)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn windows_url(path: &str) -> String {
        from_path_as(path.as_bytes(), true)
    }

    #[test]
    fn should_percent_encode_spaces_and_link_syntax_when_the_path_is_unix() {
        assert_eq!(
            from_path_as(b"/home/me/My Pages/a (1)[x].md", false),
            "file:///home/me/My%20Pages/a%20%281%29%5Bx%5D.md"
        );
        assert_eq!(
            from_path_as("/c/é%.md".as_bytes(), false),
            "file:///c/%C3%A9%25.md"
        );
        // A backslash and a colon are ordinary bytes of a Unix name.
        assert_eq!(from_path_as(br"/a/C:\b.md", false), "file:///a/C%3A%5Cb.md");
        assert_eq!(from_path_as(b"/a/\xff.md", false), "file:///a/%FF.md");
    }

    #[test]
    fn should_write_a_drive_path_with_three_slashes_when_the_path_is_windows() {
        assert_eq!(windows_url(r"C:\c\p.md"), "file:///C:/c/p.md");
        assert_eq!(windows_url("C:/c/p.md"), "file:///C:/c/p.md");
        assert_eq!(
            windows_url(r"d:\Users\Zoë\My Pages\a (1)[x].md"),
            "file:///d:/Users/Zo%C3%AB/My%20Pages/a%20%281%29%5Bx%5D.md"
        );
        assert_eq!(windows_url(r"C:\"), "file:///C:/");
    }

    #[test]
    fn should_name_the_host_when_the_path_is_a_share() {
        assert_eq!(
            windows_url(r"\\server\share\my notes.md"),
            "file://server/share/my%20notes.md"
        );
        assert_eq!(
            windows_url(r"\\?\UNC\server\share\p.md"),
            "file://server/share/p.md"
        );
    }

    #[test]
    fn should_drop_the_verbatim_prefix_when_the_path_has_one() {
        assert_eq!(windows_url(r"\\?\C:\long\p.md"), "file:///C:/long/p.md");
    }

    #[test]
    fn should_keep_a_path_with_no_drive_as_it_is_when_the_path_is_windows() {
        assert_eq!(windows_url(r"\c\p.md"), "file:///c/p.md");
        assert_eq!(windows_url(r"sub\p.md"), "file://sub/p.md");
        assert_eq!(windows_url(""), "file://");
    }

    #[test]
    fn should_leave_the_text_alone_when_reading_a_unix_url() {
        for rest in ["/tmp/a.png", "localhost/tmp/a.png", "/C:/x.png", ""] {
            assert_eq!(to_path_text_as(rest, false), rest);
        }
    }

    #[test]
    fn should_read_drives_and_shares_when_reading_a_windows_url() {
        assert_eq!(to_path_text_as("/C:/x/my%20pic.png", true), "C:/x/my%20pic.png");
        assert_eq!(to_path_text_as("localhost/C:/x.png", true), "C:/x.png");
        assert_eq!(to_path_text_as("/c:", true), "c:");
        assert_eq!(
            to_path_text_as("server/share/x.png?raw=1", true),
            r"\\server\share\x.png?raw=1"
        );
        // No drive: a path on the current drive.
        assert_eq!(to_path_text_as("/tmp/a.png", true), "/tmp/a.png");
        // A name that only starts like a drive.
        assert_eq!(to_path_text_as("/C:evil/x.png", true), "/C:evil/x.png");
        assert_eq!(to_path_text_as("", true), "");
    }

    #[test]
    fn should_give_back_the_path_when_a_windows_url_is_read_again() {
        for path in [r"C:\Users\me\a b.md", r"\\server\share\dir\p.md"] {
            let url = windows_url(path);
            let rest = url.strip_prefix("file://").unwrap();
            let text = to_path_text_as(rest, true).replace("%20", " ");
            assert_eq!(text.replace('/', r"\"), path);
        }
    }
}
