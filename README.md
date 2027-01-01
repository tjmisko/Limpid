# Limpid

Limpid renders Markdown as clean, clear, keyboard-navigable pages in a small
native window.

From a coding agent session in the terminal, type `/read` to open
the full response, with nice table rendering, syntax highlighting
for codeblocks, a section navigation rail, and vim-style `:!`
execution. Add comments or edit agent-written text inline, and
when you leave, your feedback is automatically sent back to the
session you opened the window from.

Limpid is built for working with coding agent responses, but it's
also a snappy markdown reader.


## Use Case
* Leave comments to steer the agent or ask questions
  *in situ* in the agent's response as you read it.
* Navigate agent responses quickly using a minimal,
  keyboard-first, vim-flavored interface.
* Keep using coding agents from a harness in the terminal
  while dealing with long responses with tables, codeblocks,
  and LaTeX without squinting or terminal scrollback problems.

## Install

Limpid runs on macOS and Linux. Paste this line into a terminal and press
Enter:

```sh
curl -fsSL https://raw.githubusercontent.com/tjmisko/limpid/main/get.sh | sh
```

It downloads the build of Limpid for your machine (Mac or Linux, Intel or
ARM), puts its three programs (`limpid`, `limpid-core` and `limpid-view`) in
`~/.local/bin`, and connects Limpid to Claude Code, and to Codex and pi when
you have them. You do not need Rust or any other developer tools for this.

### Use it

1. Quit Claude Code and start it again, so it picks up the new `/read`
   command.
2. After Claude answers, type `/read`. The answer opens in a Limpid window.
3. In the window:

| Key | What it does |
|---|---|
| `j` / `k` (or the Down / Up arrows) | move to the next / previous block |
| `c` | write a comment on the block you are on. `Esc` closes the box and keeps what you typed |
| `:wq` then Enter | save your comments, send them back to Claude and close the window |
| `q`, or `:q` then Enter | close the window. It refuses while you have unsaved comments; `:q!` closes and discards them |
| `?` | pick another response of the same session |
| `:help` then Enter | list every key |

The rest of this README covers the other keys and settings.

### If something goes wrong

The installer stops at the first step that fails, says which step it was, and
prints a link for reporting it. You can also open an issue at
<https://github.com/tjmisko/limpid/issues>.

If the install finished but your terminal says `limpid: command not found`,
`~/.local/bin` is not on your `PATH`. Add it in your shell's startup file and
open a new terminal.

To see whether Limpid is connected to Claude Code, run
`limpid setup claude --check`. It reports the state and changes nothing.
`limpid setup claude` connects it again. Codex and pi work the same way:
`limpid setup codex` and `limpid setup pi`.

### Build from source

You need a Rust toolchain (`cargo`), `git`, and a C and C++ compiler (`cc`
and `c++`: the Xcode Command Line Tools on macOS, your distribution's build
tools on Linux). Then, in a copy of this repository:

```sh
./install.sh                   # build and install the three programs
./install.sh --dry-run         # print what would run, change nothing
limpid setup claude            # connect Limpid to Claude Code
limpid setup codex             # ... to Codex
limpid setup pi                # ... to pi
```

The script installs the binaries into `${PREFIX:-$HOME/.local}/bin` and then
runs `limpid-core grammars sync`, which downloads and compiles the configured
tree-sitter grammars; that step is what needs `git` and the compiler. Cargo
builds never invoke Node or npm.

If Limpid is running, `install.sh` then has it save, send and close its open
pages and exit, so the next page opens in the new version.

On Linux both installers also add Limpid and its icon to the application
launcher: `applications/limpid.desktop` and
`icons/hicolor/scalable/apps/limpid.svg` under `~/.local/share` (or
`$XDG_DATA_HOME`, or `$PREFIX/share` when `PREFIX` is set). Running an
installer again updates them, but leaves a `limpid.desktop` you wrote yourself
alone.

On macOS both installers write `Limpid.app` in `~/Applications` (or
`$PREFIX/Applications`), so Limpid has its name and icon in Spotlight, Finder,
the Dock and the app switcher. Opened from there it lists your recent files.
The app holds a link to the installed viewer, so run an installer again after
replacing the programs by hand. `limpid-view --install-app DIR` writes it
somewhere else.

### Runtime requirements

| | macOS | Linux |
|---|---|---|
| Processor | Apple silicon or Intel | x86_64 or arm64 |
| System libraries | nothing to install | glibc 2.35 or newer for the prebuilt programs (Ubuntu 22.04, Debian 12, Fedora 36 and later). On an older glibc, or on musl (Alpine), build from source |
| Display | nothing to install | a Wayland or X11 session |
| Clipboard tool | nothing to install (`pbcopy` and `pbpaste` come with macOS) | `wl-clipboard` on Wayland; `xclip` or `xsel` on X11 |

The clipboard tool is what copying from a page uses. On Linux, Limpid looks
for `wl-copy` first in a Wayland session, then `xclip`, then `xsel` when
`DISPLAY` is set; `[clipboard]` in the config file names a different command.

macOS support is new. Every change is built and tested on Apple silicon. The
Intel build is cross-compiled on Apple silicon and its tests are not run.
macOS has also had much less day-to-day use than Linux, so expect rougher
edges there and please report them.

Windows is not supported yet.

Everything below is optional on every platform:

| Optional | Why you might want it |
|---|---|
| `nvim` | only if you would rather write replies in Neovim (`editor.mode = "nvim"`). The default is the text box built into Limpid, which needs nothing |
| a TeX install (with `dvisvgm` or `pdftocairo`) or `typst` | nicer math typesetting. `math.backend = "auto"` tries TeX, then typst, then the MathJax that is built into Limpid, so math works with none installed |
| `git` and a C and C++ compiler | only for syntax highlighting beyond the eight languages built in (Bash, C#, JavaScript, JSON, PowerShell, Python, TOML and TypeScript). `limpid-core grammars sync` downloads and compiles the grammars listed under `[highlight]`. Code in a language with no grammar shows as plain text |

The installer connects Limpid to Claude Code, and to Codex and pi when it
finds them. `limpid setup codex` and `limpid setup pi` do the same later; see
[integrations/codex/README.md](integrations/codex/README.md) for what Codex
then needs from you. With Codex, the
default reply command hands your comments to the `codex` command; for a page
whose agent has no listener, it copies them to the clipboard.
## Open a page

```sh
limpid notes.md
limpid                         # pick a recent page in a new window
limpid .                       # pick a page under this directory, and only there
limpid a.md b.md c.md          # open a.md; :n and :N step through the rest
cat response.md | limpid -
limpid --separate notes.md
```

Markdown files, standard input and agent pages open in the viewer. An agent
page is a `.md` with the `.meta.json` that `limpid-core <agent>` writes beside
it: your comments and replies are saved next to it, not in it. An `.html` file
is refused with a message; open it in a browser.

Open files are watched: save the file and the page reloads in place, keeping
your place by the block at the top of the window.

A window keeps every page you open in it, as Vim keeps buffers. `:open`,
`:recent` and `:e PATH` add a page; the one you left stays open, hidden, with
its scroll, search, zoom and unsaved replies. `:ls` lists them, `:b N`, `:bn`,
`:bp` and `:b NAME` switch, `F6`, `Ctrl-^` or `:b#` flip back to the last one,
and `:bd` closes one (refused while it has unsaved changes; `:bd!` drops them).
`Ctrl-o` and `Ctrl-i` walk back and forward through the places you jumped from
(searches, `gg`, `G`, `{`, `}`, the outline and buffer switches), across pages;
`:jumps` lists them. Several files on the command line form the argument list:
`:args` lists it, `:n`, `:N`, `:first` and `:last` move through it, and the
status bar shows `[2/5]`.

Each window has a working directory, as Vim does: the directory `limpid` ran
in, or the one `limpid DIR` named. `:e PATH` and `:!cmd` start there and
`:open` searches under it. `:e DIR` (`:e .`, `:e ~/Projects`) opens the
picker over that directory alone. `:cd DIR` moves the window (`:cd` alone goes home,
`:cd -` back), and `:pwd` shows where it is. On the `:` line, `Tab` completes
command names and the paths of `:e`, `:argadd`, `:argdelete` and `:cd`: first as
far as the matches agree, then through each in turn (`Shift-Tab` backwards). `/`
after a completed directory accepts it, so the next `Tab` looks inside.

A running viewer shares one process among its windows; `--separate` opens a dedicated process. `--dark`
and `--light` select separate viewers. The viewer listens on
`limpid-view-<scheme>.sock` in `$XDG_RUNTIME_DIR`.

Math is `$x^2$` (inline) and `$$…$$` (display). A dollar sign followed by a
digit is treated as currency, so prices such as `~$0.12` need no escaping. For
numeric formulas, use `$$5$$` or start inline math with a LaTeX command, such
as `$\mathrm{5}$`. Single tildes stay literal; use `~~removed~~` for
strikethrough. Code spans and fences keep their contents.

Formulas show their source at first. After the page opens, the viewer runs
`limpid-core math FILE` as a child process, and the page redraws when the
results are cached in `~/.cache/limpid/`. It never blocks the window, and a
helper that fails or is not installed leaves the source in place. Mermaid
fences show their source; Limpid does not draw diagrams.

Nothing opens automatically. The pi extension adds `/read` and `Ctrl-R`, and
the Claude Code plugin adds `/read`; both render the current turn with
`limpid-core` and then open it with `limpid`, so the window takes focus like
any other.

To read a response from a Claude Code session on another machine in a local
window, forward the local hub with one `RemoteForward` line in `~/.ssh/config`
and log in with plain `ssh`; see [SSH-BRIDGE.md](SSH-BRIDGE.md).

For a Codex session, run `limpid codex` or `limpid codex 0..2`. The core reader
also has a [Codex integration](integrations/codex/README.md): `$read` in the
CLI, or the read skill in the app, with `:wq` feedback delivered to the
originating thread. Plain-text `limpid-read` also works with the hook.
Install it with `limpid setup codex`, then review the handler in Codex's
`/hooks` interface. `limpid setup pi` installs the pi extension.
The core reader also accepts `limpid-core claude [spec]` and `limpid-core pi [spec]`, with their
transcript data as JSON on stdin. Each prints a cached page path that can be
passed to `limpid`.

Turn specs include `0`, `3`, `0..2`, `1..=3`, `2..`, `..4`, and `..`.

In Claude Code, `0` is the latest nonempty assistant response and `1` is the
previous one. Each visible assistant message counts, including progress text
before tool calls and follow-ups after background agents finish. Several
responses to the same prompt stay separately readable. Tool output, empty
messages, and `/read` commands do not consume an index. `/read ?` opens a
picker over every response in the conversation, with a preview.

`?` inside an open response shows the same picker over the page, with that
response selected and any newer ones listed. `Enter` opens the one you pick in
the same window (`Ctrl-o` or `F6` goes back), `Ctrl-Enter` in a window of its
own, and `Esc` or `q` returns to the page as it was. It works for Claude Code,
pi and Codex pages, and needs the session's transcript on this machine: a page
from the SSH bridge says that it has none. On any other page `?` says so and
points to `:help`. The action is `responses` under `[view.keys]`.

## Answer from the keyboard

A block cursor selects one block at a time: a paragraph, code block, diagram,
table, blockquote, list item or question. `j` / `k` and the arrow keys move it;
PageUp, PageDown, `Ctrl-u` and `Ctrl-d` scroll; `{` / `}` or `Ctrl-Up` /
`Ctrl-Down` jump sections; `gg` / `G` go to the ends; `zt`, `zz` and `zb` put
the focused block at the top, center or bottom. On a focused question, `1`–`9`
choose an option and `Enter` or `i` edits a reply. `c` comments on the focused
block, or reopens a focused comment for editing, and `x` deletes it; `c` on a
question is an answer to it.

`e` opens the focused block's Markdown in the same box for rewriting. Saving
there replaces the block in its Markdown file. List items retain their
markers and indentation. On an agent page or standard-input page, this edits
the local cached Markdown. Saved replacements are flagged `EDITED` and kept
as edits in the feedback sidecar. Review (`S`), export and submission include
unified diffs showing the original and revised wording, even if there are no
replies or comments. Consecutive revisions of the same block are combined;
remaining edits are presented in save order. The edit history survives reopening.
The binding can be remapped with `edit_block` under `[view.keys]`.

Replies and comments are written in a text box built into the page. Typing
inserts text and `Enter` starts a new line. The arrow keys move the cursor;
with `Shift` they select and with `Ctrl` they move by word. `Ctrl-a` selects
everything, `Ctrl-z` and `Ctrl-Shift-z` undo and redo, and the mouse places
the cursor. `Ctrl-s` saves, and `Esc` closes the box and keeps what you typed.
The text is also saved half a second after you stop typing and when the
window loses focus. The box grows with the text, including wrapped lines, up
to the viewport limit.
`S` opens the composed message for review;
`Ctrl-Enter` there runs the configured reply command.

To write in your own Neovim instead, set `editor.mode = "nvim"`. The box then
embeds `nvim` (`editor.init = "user"` loads your config, `"clean"` loads
Limpid's small one): `:w` saves, `:q` cancels, and `:wq` or `Ctrl-Enter` saves
and closes. `Ctrl-V` and `Ctrl-Shift-V` paste from the system clipboard in
normal, insert, visual and command-line modes, using Neovim's clipboard
provider (`wl-paste` on Wayland, `xclip` on X11). Clipboard images are saved
in a private temporary file and pasted as a Markdown link; the file survives
closing the editor. Each window with a box open has its own Neovim process,
reused after the box closes.

Edits stay on the page until you save. `:` on the page opens Limpid's command
line: `:w` saves, `:q` (and `q`, `Ctrl-q`, `Ctrl-w`) closes the window and
refuses while this page or a hidden one has unsaved changes, `:wq` saves this
page and closes, and `:q!` closes and discards what is unsaved. Closing sends
the saved answers of every page in the window; with no live agent session the
window closes anyway, keeps them on disk for `limpid recover`, and says they
were not sent. `:wa` saves every page, and `:qa`, `:qa!` and `:wqa` close every
Limpid window. On the `:` line, Up and Down (or `Ctrl-p` / `Ctrl-n`) step
through earlier commands that start with what you typed, as in Vim; the
history is shared by every window and kept in
`~/.local/share/limpid/command-history`. `/` searches; `n` and `N` center the current
match like Vim's `nzz`. `v` and `y` select and copy, `Y` (or `:copy`) copies
the page led by a link to its file, `F` (or `:feedback`, `:fb`) copies the feedback,
`t` or `F1` toggles the contents rail, `F8` the bar along the top that shows the file's full path (after the title and project, for an agent page), `r` reloads, and `+`, `-` and `0` zoom.
`Ctrl-y` lists the inline code, links, URLs and file paths of the focused block (or the visual selection) in a small menu: `j` / `k` and `Enter`, a digit or a click yanks one, and `Esc`, `q` or `Ctrl-y` closes it.
`gf` opens the file a block (or the visual selection) names: Markdown opens as a buffer, anything else runs `[view] open_command`, and several matches show a picker.
`h` / `l` (or Left / Right) scroll the focused table or code block sideways, or
the first wide one in view when the focus is elsewhere. With the mouse, a
sideways trackpad swipe or Shift plus the wheel over a wide block scrolls it;
the edge that hides text fades. `:help` (or `:h`) lists every key. Every key
can be remapped under `[view.keys]`; `help` has no key until you give it one
there.

The key list in the viewer shows the first key of each action. These work too:
`o` comments like `c`, `Ctrl-z` undoes like `u`, `Ctrl-r` and `Ctrl-Shift-z`
redo like `U`, and `=` zooms in like `+`. The list zooms with the page.

Copies go to the system clipboard. `yy` copies a block, `yG` copies from the
cursor to the end, and `yas` / `yis` copy the section with / without its
heading. Copies include your replies and
comments in their document positions, including changes you have not saved to
the page yet. A response copied on its own yields its text; a larger selection
keeps responses as `<!-- limpid … -->` annotations alongside the Markdown.

The native viewer also accepts mouse input. Click a block to focus it, or
click and drag across blocks to select a range; `y` copies that selection.
Double-click a block to copy it to the system clipboard, using the same
Markdown and code-block text as a keyboard copy. Click a heading in the contents sidebar to jump to it, and
drag the sidebar's right edge to resize it for that window.

The latest keyboard or mouse input sets the input mode. Mouse motion changes
the mode without moving block focus; clicking chooses focus. Keyboard input
resumes from that block or selection and interrupts any mouse drag. The focus
highlight is stronger in keyboard mode and quieter in mouse mode.
The status bar shows a keyboard or a mouse icon at its right edge for the input
mode. To its left is where the window is in the document, as in vim: `Top` at
the very top, `Bottom` once the end is in view, `All` when the whole document
fits, and 1% to 99% in between. Narrow windows drop that label, then the icon.

`F11` toggles fullscreen from any page, list or editor. It cannot be remapped.

Agent pages save replies beside their cached page. Replies to a markdown file
are stored as HTML comments in that file. Limpid refuses to write an annotation
if the file changed since it was rendered.

`:export` saves pending feedback and writes the composed message to
`<source>.feedback.md` (for example, `plan.md.feedback.md`), keeping the window
open. The message includes quotes truncated at 100 characters, full responses,
the original file path, and instructions to apply the feedback and read the
original only if needed. Repeating it atomically replaces that export. Agent pages export beside
the cached page. This works without an AI session and preserves the usual
in-file annotations. An empty review produces an error and leaves any previous
export untouched.

Optionally run a shell hook after the file is written:

```toml
[feedback]
export_hook = "wl-copy"
```

The hook receives the exported text on stdin and the original file path in
`LIMPID_SOURCE`. It is disabled by default. A hook failure is reported while
keeping the exported file, so you can still pass it to an AI session.

`:feedback` or `:fb` (`F`) saves pending feedback and puts the same composed message on
the system clipboard instead, led by a Markdown link to the original file
(`[/path/plan.md](file:///path/plan.md)`). It writes no file and does not run
the export hook. An empty review produces an error and leaves the clipboard
untouched. `:copy` (`Y`) copies the whole page, with your replies and comments
in place, behind the same link.

## Send answers back

Saved answers live beside the page. `limpid-core feedback <page>` prints them
in the compact reply form, `--json` dumps the sidecar, and `limpid-core
feedback --session <id>` finds the newest page for a session (with `--spec` to
narrow it). The compact form is self-contained: an agent answers from it and
only pulls the page when something is unclear, so it never has to load the
whole document.

The pi extension and the Claude Code plugin each bind a per-session socket.
`/read` leaves a note with the page path and a fallback pull command, without
starting a turn. `:wq` writes the answers and wakes that session. Without a socket the viewer falls back to the
configured `reply.command`.

The default `reply.command = "limpid-core send"` queues Codex feedback to the
thread recorded in the page and requests that it resume. A page opened before
forking a conversation still targets the original thread. Explicit reply
commands override this behavior; use `"wl-copy"` for clipboard-only delivery.

## Configure

All keys are optional in `~/.config/limpid/config.toml`; an unknown key is an
error that names it.

```toml
[highlight]
grammars = ["rust", "python", "typescript", "bash", "json", "toml"]
theme = "default"            # page palette; code tokens use Catppuccin Mocha

[questions]
headings = ["Questions", "Open questions", "Questions for you"]

[reply]
command = "limpid-core send" # or "wl-copy" for clipboard-only delivery

[clipboard]                  # empty detects the platform's tool
copy = ""                    # reads stdin, e.g. "pbcopy" or "xsel --clipboard --input"
paste = ""                   # prints the clipboard, e.g. "wl-paste --no-newline"

[view]
font = "sans-serif"          # family name, or sans-serif / serif / monospace
mono_font = "monospace"
font_size = 20               # CSS px at scale 1; wins over [style] font_size
line_height = 1.65
content_width = 860          # px, the page column
rail_width = 220             # px
rail = "auto"                # auto | on | off
path_bar = false             # show the open file's path on a bar along the top; F8 toggles it per window
code_wrap = false            # wrap long code lines instead of scrolling
theme = "auto"               # auto | dark | light
scroll_fraction = 0.5        # Ctrl-d / Ctrl-u move this fraction of the window
watch_interval_ms = 300      # how often an open file is checked; 0 turns watching off
zoom = "remember"            # "remember" reopens each file at its own last zoom (else the last zoom used); or a number, 0.5 to 3, for a fixed start
# open_command = "wezterm start -- nvim +{line} {path}"  # what gf runs for non-Markdown files; split on spaces, no shell; {path} {line} {col}; default xdg-open / open

[view.keys]                  # optional remaps, e.g. next_block = "n", half_page_down = "ctrl+f"

[editor]
mode = "native"              # native: the built-in text box | nvim: an embedded Neovim
command = "nvim"             # nvim mode: binary; may be a path
init = "user"                # nvim mode: user | clean
idle_seconds = 300           # nvim mode: stop the idle nvim after this long with no box open

[math]
backend = "auto"             # auto | latex | typst | mathjax | none
latex = "auto"               # auto | pdflatex | latex
svg = "auto"                 # auto | dvisvgm | pdftocairo
typst = "typst"              # binary; may be a path

[events]
sockets = []                 # paths that get window lifecycle events
```

The format of those events is in [EVENTS.md](EVENTS.md).

Run `limpid-core grammars list` to see the catalog and installed grammars, or
`limpid-core grammars sync` after changing the grammar list. Missing grammars
show as plain code. `limpid-core instructions` prints the one-line
question convention for agent instruction files.

## Development

```sh
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
```

The Rust workspace is in `crates/`: `limpid-core` (parsing, the document
model, math, replies), `limpid-view` (the native viewer), `limpid` (the
command), `limpid-shared` (what these three and the bridge have in common),
`limpid-bridge` (pages over SSH) and `limpid-platform` (directories, sockets
and the clipboard on macOS and Linux). Tests that open a window set `LIMPID_WINDOW_CLASS=limpid-test`, so a compositor rule can
keep them off your desktop, and skip themselves without a display.
`limpid-view --snapshot WxH --out FILE.png FILE.md` paints a page to a PNG
without a display. `catalog.toml` pins grammar sources, and `vendor/` holds the
MathJax bundle the math helper falls back to, with its license notices. The
only other JavaScript is the thin pi and Claude Code integration wrappers,
which run inside those agents and shell out to the binaries.

## License

MIT
