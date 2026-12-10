# Windows port

Status and plan for running limpid on Windows. Unit W1 made
`limpid-platform` the one place OS-specific code lives and moved the ad hoc
OS branches in the other crates behind it, without changing Linux or macOS
behaviour. Everything here was checked from Linux: the Linux test suite and
`scripts/check-windows` (`cargo check --all-targets` for
`x86_64-pc-windows-gnu`, warnings denied). Nothing has run on Windows yet.

Code that is still wrong or missing on Windows is marked
`// WINDOWS-TODO(<unit>):`, where the unit letter is one of those in
[Later units](#later-units).

## The platform crate

```
crates/limpid-platform/src/
  lib.rs          neutral facade: picks `os`, re-exports, cross-OS helpers
  clipboard.rs    clipboard tool detection and the [clipboard] setting
  verbatim.rs     \\?\ prefix stripping (pure, built and tested on every OS)
  unix/  {mod, dirs, files, ipc, launch, process, clipboard}.rs
  windows/ {mod, dirs, files, ipc, launch, process, clipboard}.rs
```

`lib.rs` aliases the target's tree as `os` (`use unix as os` or
`use windows as os`). Both trees have the same submodules with the same
public items; an item only one OS has (`dirs::private_dir_in`) is the
exception and is used only from `cfg(unix)` code. `clipboard` in each tree is
crate-private: it is the native half of the neutral `clipboard` module.

### Public API

Crate root:

```rust
pub mod clipboard;     // configure, copy, paste, copy_with, paste_with, detect, ...
pub mod dirs;          // = os::dirs
pub mod files;         // = os::files
pub mod ipc;           // = os::ipc
pub mod launch;        // os::launch + WEB_HOST, opener
pub mod process;       // os::process + exe_sibling, exe_sibling_or_path
pub use clipboard::{copy as copy_to_clipboard, paste as read_clipboard};
pub use files::create_private;
pub use launch::{detached, shell};
pub fn os_string_from_bytes(bytes: &[u8]) -> OsString;
```

`dirs`:

```rust
pub const CONFIG_HOME, CACHE_HOME, DATA_HOME, STATE_HOME, RUNTIME_DIR, HOME: &str;
pub fn config() -> Option<PathBuf>;
pub fn config_dir() -> Option<PathBuf>;
pub fn cache() -> Option<PathBuf>;
pub fn math() -> Option<PathBuf>;
pub fn data() -> Option<PathBuf>;
pub fn runtime() -> Option<PathBuf>;
pub fn runtime_dir() -> Result<PathBuf, String>;
pub fn home() -> Option<PathBuf>;
pub fn private_dir_in(base: &Path) -> Result<PathBuf, String>;   // Unix only
```

The constants are the XDG variables and `HOME` on Unix; `APPDATA`,
`LOCALAPPDATA` (cache, data and state), `TEMP` and `USERPROFILE` on Windows.

`files`:

```rust
pub fn canonical(path: impl AsRef<Path>) -> io::Result<PathBuf>;
pub fn create_private(path: impl AsRef<Path>) -> io::Result<File>;
pub fn is_executable(path: &Path) -> bool;
pub fn find_executable(path: &Path) -> Option<PathBuf>;
```

`canonical` is `fs::canonicalize` on Unix. On Windows it canonicalizes, then
drops the `\\?\` prefix when what follows is a plain drive path that Win32
reads the same way (not UNC or a device path, no `.`/`..` component, no
trailing dot or space, no reserved device name such as `CON` or `NUL.txt`,
shorter than `MAX_PATH`); otherwise the verbatim path is kept. Every
`canonicalize` in the crates' `src/` goes through it, so handoff paths,
recent-file and zoom keys and buffer names compare equal to typed paths.
`create_private` is mode 0600 on Unix; on Windows it is a plain
`create_new` (the profile's ACL is the protection). `find_executable` tries
`PATHEXT` on Windows.

`ipc` (local sockets on Unix, named pipes on Windows, both through
`interprocess`). This is not a neutral API yet: `Stream`, `Listener` and
`Incoming` are `interprocess` types, and `address` returns its `Name`, so a
caller that names them depends on that crate. Hiding them behind types of this
crate's own is future work.

```rust
pub type Stream;
pub struct Listener;           // accept() -> io::Result<Stream>, incoming()
pub struct Incoming<'a>;       // Iterator<Item = io::Result<Stream>>
pub fn address(path: &Path) -> io::Result<Name<'static>>;
pub fn connect(path: &Path) -> io::Result<Stream>;
pub fn bind(path: &Path) -> io::Result<Listener>;
pub fn set_read_timeout(stream: &Stream, timeout: Option<Duration>) -> io::Result<()>;
pub fn set_write_timeout(stream: &Stream, timeout: Option<Duration>) -> io::Result<()>;
```

On Windows a socket path becomes `\\.\pipe\limpid-<hex of the path>`, and
the pipe gets an owner-only DACL (owner, SYSTEM, Administrators).

`launch`:

```rust
pub fn detached(program: impl AsRef<OsStr>) -> Command;     // own process group
pub fn shell(script: impl AsRef<OsStr>) -> Command;         // sh -c / cmd /S /C
pub fn user_shell(script: impl AsRef<OsStr>) -> Command;    // $SHELL -c / %COMSPEC% /S /C
pub fn opener(os: &str) -> Option<&'static str>;             // "open", "xdg-open", None for "windows"
pub const WEB_HOST: bool;                                    // limpid-host is built (Linux)
```

`process`:

```rust
pub fn command(program: impl AsRef<OsStr>) -> Command;      // CREATE_NO_WINDOW on Windows
pub struct Group;                                           // a child that leads its own group, and its descendants
impl Group {
    pub fn spawn(command: &mut Command) -> io::Result<Group>; // makes the group itself
    pub fn take_stderr(&mut self) -> Option<ChildStderr>;
    pub fn take_stdout(&mut self) -> Option<ChildStdout>;
    pub fn id(&self) -> u32;
    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;
    pub fn kill(&mut self);                                 // killpg on Unix; child only on Windows
}
pub fn on_shutdown(notify: impl FnMut() -> bool + Send + 'static) -> io::Result<()>;
pub fn exe_sibling(name: &str) -> Option<PathBuf>;          // adds EXE_SUFFIX
pub fn exe_sibling_or_path(name: &str) -> PathBuf;
```

`process::command` is for children with piped or null stdio: on Windows they
get no console, because the viewer is a GUI-subsystem program and every
console child would otherwise flash a window. A child that must write to the
caller's console (`limpid` starting `limpid-view --picker` with inherited
stderr, for example) keeps `Command::new`. So does the user's
`view.open_command` for `gf`, which may be a console program. `on_shutdown` is the SIGINT/SIGTERM thread
on Unix (signal-hook is now a Unix dependency of this crate only) and does
nothing yet on Windows.

### What moved in W1

- `limpid-view/src/helpers.rs`: the `cfg(unix)` `killpg` became
  `process::Group`; the sibling lookup became `exe_sibling`, which also finds
  `limpid-core.exe` and `limpid-host.exe` next to `limpid-view.exe`.
- `limpid-view/src/main.rs`: the `cfg(unix)` signal-hook thread became
  `process::on_shutdown`. limpid-view no longer depends on signal-hook or libc.
- `limpid-view/src/shell.rs`: `:!` runs `launch::user_shell`.
- `limpid-view/src/goto_file.rs`: the default `gf` opener comes from
  `launch::opener`; the spawn uses `process::command`.
- `process::command` for nvim `--embed` (`editor/mod.rs`), `rg`
  (`picker.rs`), the `limpid` the picker starts to open a file
  (`picker.rs`, `open_selected`), and `git`
  (`limpid-core/src/file_refs.rs`). `launch::shell` uses it on Windows, which
  covers reply commands (`replies.rs`) and the clipboard's configured commands.
- `exe_sibling_or_path` for every hand-rolled `current_exe().with_file_name`
  lookup in `limpid/src/main.rs` (limpid-core, limpid-view, the viewer
  binaries) and `limpid-core/src/main.rs` (limpid).
- `limpid/src/main.rs`: `cfg!(not(target_os = "linux"))` for the WebKit host
  became `launch::WEB_HOST`.
- 47 `canonicalize` calls in `src/` (about 20 in production code, the rest
  in unit tests) became `files::canonical`.

## Remaining OS conditionals outside the platform crate

### Production code

| Where | What | Why it stays | Unit |
|---|---|---|---|
| `limpid-bridge` (whole crate, `#![cfg(unix)]`; `Cargo.toml` `cfg(unix)` deps) | SSH bridge: hub, relay, push, import over raw `UnixListener`/`UnixStream`, `getpwuid_r`, `SO_PEERCRED`, `FD_CLOEXEC` | Needs the desktop half redesigned for Windows, not moved: see the decision below | G |
| `limpid-bridge/src/bridge.rs` `listener_pid` (`cfg(target_os = "linux")` and its `not` twin) | peer pid through `SO_PEERCRED` | Part of the bridge | G |
| `limpid/src/main.rs` `bridge`, `recover`, `bridge_relay`, `open_through_bridge`, the `recover`/`bridge`/`--bridge-relay` arms in `run`, the route check in the open path, `bridged()`; `limpid/Cargo.toml` `cfg(unix)` limpid-bridge | CLI entry points into the bridge | Gated on the bridge crate existing | G |
| `limpid-view/src/feedback/remote.rs` (`cfg(unix)` re-export, `cfg(not(unix))` stub); `limpid-view/Cargo.toml` `cfg(unix)` limpid-bridge | push of saved feedback to the remote | Gated on the bridge crate | G |
| `limpid-view/src/lib.rs` `mod events`, `window.rs` `App::events`/`with_events`/`sync_events` and its call sites, `main.rs` `with_events` | lifecycle events over Unix datagrams (`UnixDatagram`) | Needs a Windows transport, not a move | K |
| `limpid-view/src/window.rs` `with_class` (`cfg(all(unix, not(target_vendor = "apple")))` and its twin) | Wayland app id and X11 class | Built on winit's platform extension traits; moving it would make the platform crate (which limpid-core links) depend on winit. It is already a no-op off Linux/BSD | none |
| `limpid-view/src/main.rs` `#![cfg_attr(windows, windows_subsystem = "windows")]` | GUI subsystem for the viewer | A crate attribute of the binary; cannot live elsewhere | none |
| `limpid-host` (`Cargo.toml` `cfg(target_os = "linux")` GTK/WebKitGTK deps) | the HTML window | Linux-only by design until a WebView2 host exists | L |
| `limpid-core/src/main.rs` `PASTE_IMAGE` | clipboard image paste as a `sh` script over `wl-paste`/`xclip` | Not a cfg, but Unix-only: on Windows `launch::shell` hands the script to `cmd` and it fails | E |
| `limpid-core/src/grammars.rs` | grammars built with `cc`/`c++` into `.so` | Not a cfg, but Unix-only | F |

### Tests

- Integration test files gated whole with `#![cfg(unix)]`:
  `limpid/tests/{cli,remote_import,ssh_bridge}.rs` (ssh_bridge also
  `cfg(target_os = "linux")`), `limpid-view/tests/{window,remote_save,remote_import}.rs`,
  `limpid-host/tests/window.rs`, `limpid-bridge/tests/{bridge,bridge_submit,bridge_resilience}.rs`,
  `limpid-core/tests/{bridge_import,bridge_save,codex_integration}.rs`. They
  use `std::os::unix` sockets, symlinks and permissions, and shell scripts as
  fake tools. They keep `canonicalize` (identical on Unix). Unit J.
- Unit-test modules or tests gated `cfg(unix)` or `cfg(all(test, unix))`:
  `limpid-core` `delivery_log.rs`, `math/typst.rs` (fake `typst` shell
  scripts), `page_cmd.rs` and `replies.rs` (`UnixListener`, permissions),
  `transport.rs`; `limpid-view` `serve.rs`, `watch.rs`, `buffers/tests.rs`,
  `feedback/tests.rs`, `feedback/mod.rs` (`field_src`, test-only),
  `nav/complete/tests.rs` (one also `target_os = "linux"`), `nav/path_bar.rs`
  (non-UTF-8 names), `editor/mod.rs` (image paste; and a `/proc` check
  behind `cfg!(target_os = "linux")`); `limpid-host/src/main.rs`;
  `limpid-bridge/src/{bridge,bridge_relay,bridge_serve}.rs`;
  `limpid-core/Cargo.toml` `cfg(unix)` dev-dependency on limpid-bridge. Unit J
  (bridge tests with G).

## Later units

| Unit | Scope |
|---|---|
| A | Named pipes: read/write timeouts and busy-pipe retries in `ipc`; squatting protection (`FILE_FLAG_FIRST_PIPE_INSTANCE`, check the server's owner) |
| B | Process hygiene: Job Objects for `process::Group`, `on_shutdown` (console control and session end) |
| C | Canonical paths and exe siblings sweep (done in this branch) |
| D | Windows paths in `gf` (`file_refs.rs`) |
| E | Clipboard images (`CF_DIB`/PNG) instead of the `PASTE_IMAGE` shell script |
| F | Tree-sitter grammars: a Windows compiler and `.dll` |
| G | SSH bridge desktop half over loopback TCP |
| H | Fonts |
| I | Packaging: `install.ps1`, a zip with the binaries side by side |
| J | Porting the Unix-only tests |
| K | Lifecycle events over a named pipe instead of Unix datagrams |
| L | A WebView2 host for HTML pages |

## Known Windows behaviour gaps (found by reading)

- `ipc::set_read_timeout` and `ipc::set_write_timeout` are no-ops on
  Windows, so a peer that stops reading or writing can block a viewer or
  limpid-core thread forever. (A)
- `ipc::connect` uses `ConnectWaitMode::Timeout(Duration::ZERO)`: when every
  pipe instance is busy (`ERROR_PIPE_BUSY`, a listener between `accept`s) the
  connect fails instead of waiting, so a second `limpid` started at the same
  moment can report the viewer as missing or start another. (A)
- `ipc::bind` does not ask for the first instance of the pipe name, and
  `accept` has no peer check (the Unix side checks the peer's euid; Windows
  relies on the DACL). A process of another user that creates the name first
  would receive this user's handoffs. (A)
- `process::Group::kill` kills only the helper itself; a WebKit or LaTeX
  grandchild outlives a timeout. (B)
- `process::on_shutdown` registers nothing: closing the console or logging
  off does not save open pages first. (B)
- The default `gf` opener is still `xdg-open` on Windows (no `opener`);
  `view.open_command` works around it. (B)
- `gf` runs `view.open_command` with a plain `Command` and null stdio, so
  that a console program is not hidden. On Windows it gets a console window
  but no stdin: an interactive program such as nvim needs a wrapper that opens
  its own terminal (`wt`, `cmd /c start`). Unchecked on Windows.
- `limpid-core` sends a reply to a WezTerm pane with `wezterm cli send-text`,
  a plain `Command` that inherits stdout and stderr. If `limpid-core` runs
  without a console (started by `helpers::spawn`) that child opens a console
  window. It was left alone because its errors should stay visible.
- `file_refs.rs` rejects Windows-style paths (`is_windows_path`: any `\` or a
  drive letter), so `gf` finds nothing on `C:\...` or `src\main.rs`. (D)
- Clipboard image paste runs a `sh` script through `cmd` and fails. (E)
- Grammar installs need `cc` and produce `.so`. (F)
- Fixed in W1: the helper lookup appended no `.exe`, so `limpid-core` and
  `limpid-host` next to an unzipped `limpid-view.exe` were not found unless
  on `PATH`. `exe_sibling` adds `EXE_SUFFIX`.

## Decisions for review

Proposed defaults by the port owner, pending the repo owner's review:

1. Keep named pipes through `interprocess` for `ipc` on Windows, and fix
   their timeouts and squatting in unit A, rather than switching to loopback
   TCP or AF_UNIX on Windows.
2. Mermaid and HTML pages through WebView2 are out of scope for the first
   milestone: without a web host, Mermaid shows its source and HTML opens
   only through its Markdown sidecar (`launch::WEB_HOST` is false).
3. The SSH bridge desktop half is in scope but last (unit G): the login
   forwards with `RemoteForward <remote unix socket> 127.0.0.1:<port>`, and
   the hub checks each peer by the TCP connection's owning pid, then that
   process's user SID, against its own.
4. Fonts default to Segoe UI for text and Cascadia Mono, else Consolas, for
   code (unit H).

Decisions made in W1:

5. `dirs` re-exports only the directory items. It used to glob-export the
   whole OS module (`dirs::detached`, `dirs::connect`, ...); nothing used
   those paths.
6. Cross-OS helpers (`exe_sibling`, `opener`, `WEB_HOST`, verbatim stripping)
   live once in `lib.rs`/`verbatim.rs`, not duplicated in each OS tree.
7. `exe_sibling` requires a file (the old lookups in `limpid` and the picker
   accepted anything that existed) and returns `None` rather than an error
   when `current_exe` fails, so those callers now fall back to `PATH` where
   they used to fail. Behaviour is otherwise the same on Unix.
8. `files::canonical` keeps the verbatim prefix when stripping could change
   the meaning, rather than always stripping (the `dunce` rules, written out
   here instead of adding the dependency).
9. `launch::shell` on Windows now uses `process::command` (no console). All
   its callers capture or discard stdio.
10. `process::command` is not used where a child inherits the caller's
    console or must get one of its own: the `limpid-view --picker` that
    `limpid` starts (inherited stderr), `limpid-core`'s `wezterm cli
    send-text` (inherited stdout and stderr), and the `view.open_command` that
    `gf` runs. Children of `limpid-core` and `limpid-view` whose stdio is
    piped or null (latex, dvisvgm, pdftoppm, typst, git, cc, codex, the
    `limpid` that `limpid-core` opens) all use it, since `limpid-core` itself
    runs without a console when `helpers::spawn` starts it.
11. Integration tests under `tests/` keep `canonicalize`; they are Unix-only
    and it is identical there.
12. `with_class` stays in limpid-view (winit types), and the
    `windows_subsystem` attribute stays on the viewer binary.
