use super::files::create_private;
use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    path::PathBuf,
    process::{Command, Stdio},
    sync::atomic::{AtomicU64, Ordering},
};

/// Run `command` with `text` on stdin. Its stderr goes to a private file, not
/// a pipe: `wl-copy` daemonizes and would hold a pipe open forever.
pub(crate) fn pipe_into(mut command: Command, text: &str) -> Result<(), String> {
    let program = command.get_program().to_string_lossy().into_owned();
    let errors = PrivateTemp::new("limpid-clipboard")?;
    let mut child = command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::from(
            errors
                .file
                .try_clone()
                .map_err(|error| format!("{program}: {error}"))?,
        ))
        .spawn()
        .map_err(|error| format!("{program}: {error}"))?;
    let written = child
        .stdin
        .take()
        .ok_or_else(|| format!("{program}: no stdin"))?
        .write_all(text.as_bytes());
    // A command that exits without reading closes the pipe; its exit status
    // and stderr explain why better than the broken pipe does.
    if let Err(error) = written
        && error.kind() != std::io::ErrorKind::BrokenPipe
    {
        return Err(format!("{program}: {error}"));
    }
    let status = child
        .wait()
        .map_err(|error| format!("{program}: {error}"))?;
    if !status.success() {
        let stderr = fs::read_to_string(&errors.path).unwrap_or_default();
        let reason = stderr.trim();
        return Err(if reason.is_empty() {
            format!("{program}: {status}")
        } else {
            format!("{program}: {reason}")
        });
    }
    Ok(())
}

// A clipboard image saved to a private file; prints its path.
const PASTE_IMAGE: &str = r#"
if [ -n "$WAYLAND_DISPLAY" ] && command -v wl-paste >/dev/null; then
  types=$(wl-paste --list-types) || exit 1; get() { wl-paste --no-newline --type "$1"; }
elif [ -n "$DISPLAY" ] && command -v xclip >/dev/null; then
  types=$(xclip -selection clipboard -o -t TARGETS) || exit 1; get() { xclip -selection clipboard -o -t "$1"; }
else exit 1; fi
for pair in image/png:png image/jpeg:jpg image/webp:webp image/gif:gif image/bmp:bmp image/tiff:tiff; do
  mime=${pair%%:*}
  printf '%s\n' "$types" | grep -qx "$mime" || continue
  dir=$(mktemp -d "${TMPDIR:-/tmp}/limpid-clipboard-XXXXXX") || exit 1
  file="$dir/screenshot.${pair##*:}"
  (umask 077; get "$mime" > "$file") && [ -s "$file" ] && { echo "$file"; exit 0; }
  rm -rf "$dir"; exit 1
done
exit 1"#;

/// The clipboard's image, saved through `wl-paste` or `xclip`.
pub(crate) fn native_paste_image() -> Result<PathBuf, String> {
    let failed = || "could not read clipboard image".to_owned();
    let output = super::launch::shell(PASTE_IMAGE)
        .output()
        .map_err(|error| error.to_string())?;
    let path = String::from_utf8_lossy(&output.stdout);
    if !output.status.success() || path.trim().is_empty() {
        return Err(failed());
    }
    Ok(PathBuf::from(path.trim()))
}

/// Unix has no clipboard API of its own; detection never picks this.
pub(crate) fn native_copy(_text: &str) -> Result<(), String> {
    Err("no native clipboard on this platform".into())
}

pub(crate) fn native_read() -> Result<String, String> {
    Err("no native clipboard on this platform".into())
}

struct PrivateTemp {
    path: PathBuf,
    file: File,
}

impl PrivateTemp {
    fn new(prefix: &str) -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        for _ in 0..100 {
            let serial = NEXT.fetch_add(1, Ordering::Relaxed);
            let path =
                env::temp_dir().join(format!("{prefix}-{}-{serial}.stderr", std::process::id()));
            match create_private(&path) {
                Ok(file) => return Ok(Self { path, file }),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(format!("{}: {error}", path.display())),
            }
        }
        Err("could not reserve clipboard stderr file".into())
    }
}

impl Drop for PrivateTemp {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

#[cfg(test)]
mod tests {
    use crate::os::serial;
    use std::{env, ffi::OsString, os::unix::fs::PermissionsExt};

    struct ClipboardEnv {
        saved: Vec<(&'static str, Option<OsString>)>,
    }

    impl ClipboardEnv {
        fn new() -> Self {
            let names = ["PATH", "WAYLAND_DISPLAY", "LIMPID_TEST_CLIPBOARD"];
            let saved = names
                .into_iter()
                .map(|name| (name, env::var_os(name)))
                .collect();
            Self { saved }
        }

        fn set(&self, name: &str, value: &str) {
            unsafe { env::set_var(name, value) };
        }
    }

    impl Drop for ClipboardEnv {
        fn drop(&mut self) {
            for (name, value) in &self.saved {
                match value {
                    Some(value) => unsafe { env::set_var(name, value) },
                    None => unsafe { env::remove_var(name) },
                }
            }
        }
    }

    #[test]
    fn should_copy_and_read_through_the_wayland_clipboard() {
        let _guard = serial();
        let _env = ClipboardEnv::new();
        let dir = std::env::temp_dir().join(format!("limpid-clipboard-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let clipboard = dir.join("clipboard");
        for (name, body) in [
            ("wl-copy", "cat > \"$LIMPID_TEST_CLIPBOARD\""),
            ("wl-paste", "cat \"$LIMPID_TEST_CLIPBOARD\""),
        ] {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).unwrap();
        }
        let path = env::var("PATH").unwrap_or_default();
        _env.set("PATH", &format!("{}:{path}", dir.display()));
        _env.set("WAYLAND_DISPLAY", "limpid-test");
        _env.set("LIMPID_TEST_CLIPBOARD", &clipboard.to_string_lossy());
        crate::clipboard::copy_with("", "hello\nworld\n").unwrap();
        assert_eq!(crate::clipboard::paste_with("").unwrap(), "hello\nworld\n");
        std::fs::remove_dir_all(dir).unwrap();
    }
}
