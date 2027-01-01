# Limpid

Limpid is for reading and responding to markdown, especially
agent-written markdown, from the keyboard. It opens agent
responses and markdown files as clean pages in a lightweight
window and allows you to comment inline on blocks of agent text
and send your feedback back in compact form to the agent at a
keystroke.

## Guiding Principles

- **Fast.** With a Limpid process already running, under 150 ms
  from command to visible window for a 2,000-line file. Cold start under
  300 ms.
- **Small.** One Rust workspace and one native viewer process shared by all
  windows. No Python, Node or npm at runtime or build time. Math
  typesetting runs as a helper process that is not resident while
  unused, as does Neovim when it is chosen as the editor.
- **Keyboard Driven.** Every action has a key. The mouse is optional
  but supported.
- **Transparent.** Agents write ordinary markdown, and receive plaintext
  responses keyed to the text. Agents have to do almost nothing to use
  Limpid effectively.

## Non-goals

- Limpid is not a web browser. The native viewer lays out Limpid's
  own document model (`limpid_core::doc`).
- Remote URLs for markdown and general browsing.

## Architecture

```
you / agent hook / integration
   │
limpid-core <agent> [spec]  ─▶  ~/.cache/limpid/<page>.md + <page>.meta.json
   │  (page path on stdout)
   ▼
limpid <file.md | ->                  small binary, does not link winit
   │   .md, stdin and agent pages → limpid-view
   │   .html                      → refused: open it in a browser
   │   Unix socket: {path, theme, source}
   ▼
limpid-view
 winit + softbuffer, own layout
 one process, many windows
 built-in text box for replies and comments (Neovim optional)
   │  child process, never blocking the UI
   └─▶ limpid-core math FILE        typeset formulas → ~/.cache/limpid/math
```

An **agent page** is one or more turns of an agent session, written by
`limpid-core <agent> <spec>` as two files in `~/.cache/limpid`:
`<page>.md` (the turns as Markdown, which the viewer shows) and
`<page>.meta.json` (agent, session id, title, and the session's feedback
listener when it has one). The `.md` path is the page's identity: integrations
print it, `limpid` opens it, and comments and replies are stored beside it in
`<page>.replies.json`. The meta file is what makes a Markdown file an agent
page (`page_meta::is_agent_page`): without it, comments and replies are
written into the file itself. HTML is refused.

One Cargo workspace of six crates. The diagram shows the three programs; the
libraries under them are `limpid-platform`, `limpid-shared` and, on Unix,
`limpid-bridge`.

| Crate | Kind | Responsibility |
|---|---|---|
| `limpid-core` | lib + bin | Reading sources (markdown files, stdin, Claude Code, Codex and pi transcripts with turn specs); the document model; highlighting and the grammar catalog; the math helper; finding question fields; feedback written into a Markdown file; sending feedback and its delivery log; agent instructions; `send`. No GUI toolkit. |
| `limpid` | bin | The command you type. Starts the viewer when its socket is absent, and hands it the page. |
| `limpid-view` | lib + bin | The native viewer: layout and paint, the block cursor and keys, search and the command line, the text box for replies and comments (built in, or an embedded Neovim), delivery, file watching and the math helper process. |
| `limpid-shared` | lib | What the programs and the bridge have in common: settings and paths; the messages on the viewer's socket; agent pages on disk, their metadata and turn index; the sidecar feedback is kept in and the message an agent reads. No GUI toolkit, parser, highlighting or math. `limpid-core` re-exports it. |
| `limpid-bridge` | lib | The SSH bridge: pages from another machine, and feedback sent back to it. Unix only. |
| `limpid-platform` | lib | What differs between macOS and Linux: the home, config, cache, data and runtime directories, the local sockets, private files, detached child processes and the clipboard commands. No GUI toolkit. |

`limpid` links neither a GUI toolkit nor `limpid-core`, so it has no parser,
grammars or math engine either. It only passes a path to the viewer, and the
dynamic linker maps every linked library at startup; staying small keeps the
handoff path to a few milliseconds. What it or the bridge needs goes in
`limpid-shared`. CI runs `scripts/check-launcher-deps` to keep it so.

### Commands

```
limpid notes.md                    open in the native viewer
limpid -                           read markdown from stdin
limpid                             pick a recent page
limpid DIR                         pick a page under DIR
limpid --turns INDEX               pick a response from a turn index
limpid --dark | --light <target>   theme (separate viewer per scheme)
limpid --separate <target>         own process, no shared viewer
limpid setup AGENT [--check]       connect Limpid to an agent / say whether it is

limpid-core math FILE.md [--json]  typeset the formulas that are not cached
limpid-core AGENT [spec]           the agent's newest turn(s) -> page path
limpid-core grammars sync | list   install the configured grammars / show catalog
limpid-core instructions           the one-line agent instruction (see Questions)
limpid-core feedback <page.md>     saved answers and comments (--json, --session)
limpid-core send                   default reply command (see Delivery)
limpid-core unsent                 pages whose saved feedback was not delivered
limpid-core listen SOCKET          wake listener for an integration that cannot bind sockets
limpid-core ack SOCKET ID 0|1 [queued]
                                   tell that listener what became of frame ID
```

`AGENT` is `claude` (Claude Code), `codex` or `pi`. Turn specs are `0`, `3`,
`0..2`, `1..=3`, `2..`, `..4` and `..`.

Integrations are thin wrappers: each renders the agent's transcript with
`limpid-core <agent> <spec>` and opens the page with `limpid`. pi binds
`/read` and `Ctrl-R`, Claude Code `/read`, and Codex a `UserPromptSubmit`
hook that answers `$read` and `limpid-read`.

### Files

| Path | Contents | Written by |
|---|---|---|
| `~/.config/limpid/config.toml` | Settings (below) | you |
| `~/.cache/limpid/<page>.md` | Agent pages, newest 500 kept and every one with feedback | `limpid-core` |
| `~/.cache/limpid/<page>.meta.json` | Agent, session id, turn spec, source path | `limpid-core` |
| `~/.cache/limpid/<page>.replies.json` | Replies and comments on agent pages, keyed by the page stem | viewer |
| `$XDG_RUNTIME_DIR/limpid/<session>.sock` | Feedback wake socket, one per agent session | pi extension, Claude Code plugin |
| `~/.cache/limpid/math/<hash>.svg`, `.json` | Typeset formulas and their size and baseline | `limpid-core math` |
| `~/.local/share/limpid/grammars/` | Compiled grammars (`<lang>.so`) and their queries | `limpid-core grammars sync` |
| `~/.local/share/limpid/integrations/claude-code` | The Claude Code plugin, as `settings.json` names it in `CLAUDE_CODE_PLUGIN_DIRS` | `limpid setup claude` |
| `~/.codex/hooks.json`, `~/.codex/skills/read/SKILL.md` | The Codex handler that runs `limpid-core codex-hook`, and the `read` skill | `limpid setup codex` |
| `~/.pi/agent/extensions/limpid-read.ts` | The pi extension | `limpid setup pi` |
| `$XDG_RUNTIME_DIR/limpid-view-<scheme>.sock` | Handoff socket of the native viewer, one per color scheme | viewer |

### Settings

```toml
# ~/.config/limpid/config.toml — every key is optional
[highlight]
grammars = ["rust", "python", "typescript", "tsx", "bash", "json", "toml",
            "yaml", "go", "c", "cpp", "lua", "sql", "html", "css", "markdown"]
theme = "default"

[questions]
headings = ["Questions", "Open questions", "Questions for you"]

[reply]
command = "limpid-core send"   # or "wl-copy" for clipboard-only delivery

# Open windows follow changes to [view] and [style] as the file is saved,
# except [view.keys], which new windows take.
[view]
font = "sans-serif"            # family, or sans-serif / serif / monospace
mono_font = "monospace"
font_size = 20                 # CSS px at scale 1; wins over style.font_size
line_height = 1.65
content_width = 860            # px
rail_width = 220               # px
rail = "auto"                  # auto | on | off
path_bar = false               # path of the open file on a bar along the top; F8 toggles it per window
code_wrap = false
theme = "auto"                 # auto | dark | light
scroll_fraction = 0.5
watch_interval_ms = 300        # 0 turns watching off
zoom = "remember"              # "remember" reopens each file at its own last zoom (else the last zoom used); or a number, 0.5 to 3, for a fixed start
# open_command = "wezterm start -- nvim +{line} {path}"  # what gf runs for non-Markdown files; split on spaces, no shell; {path} {line} {col}; default xdg-open / open

[style]                        # beats the matching [view] key when set
# font_size = 20               # older spelling of view.font_size; view.font_size wins when both are set (default 20)
# line_height = 1.65           # 1 to 3
# content_width = 860          # px
# bg surface raised rule ink muted faint teal blue amber = "#rrggbb"
# focus_alpha = 0.06           # 0 to 1, the focus band (teal)
# selection_alpha = 0.12       # 0 to 1, the visual-mode band
# css is accepted and unused; it styled the HTML pages Limpid no longer writes

[view.keys]                    # remaps by action name: next_block = "n"

[clipboard]                    # empty detects the platform's tool
copy = ""
paste = ""

[editor]
mode = "native"                # native: the built-in text box | nvim: an embedded Neovim
command = "nvim"               # nvim mode: the binary
init = "user"                  # nvim mode: user | clean
idle_seconds = 300             # nvim mode: stop the idle process after this long

[feedback]
# export_hook = "wl-copy"      # run after :export, with the message on stdin

[events]
sockets = []                   # paths that get window lifecycle events (EVENTS.md)

[math]
backend = "auto"               # auto | latex | typst | mathjax | none
latex = "auto"                 # auto | pdflatex | latex
svg = "auto"                   # auto | dvisvgm | pdftocairo
typst = "typst"
```

Unknown keys are an error with the key's name, so typos don't fail silently.

## Rendering

`limpid_core::doc` parses the Markdown once into a `Doc`: blocks and inlines,
each with its byte range in the source. The viewer lays that out. Limpid
writes no HTML.

The parser is `pulldown-cmark` with tables, task lists, strikethrough,
footnotes, YAML front matter and math enabled.

| Feature | How it is shown | Cost at first paint |
|---|---|---|
| Headings, TOC | `id`s with slug deduplication; a rail and an outline | none |
| Code | tree-sitter with injections (see Highlighting); plain text for languages with no grammar installed | none; colours arrive when the block is highlighted |
| Math | The source first, then cached SVG pictures from the math helper (see Helpers) | none; the picture appears later |
| Mermaid | The fence's source | none |
| Front matter | `title` becomes the window and page title; the block is otherwise hidden | none |
| Raw HTML | Shown as text in agent pages. Sanitized with `ammonia` (allowlist, no scripts) in files you open yourself | small |
| Questions | Fields with numbered options and a reply area (see Questions) | none |
| Saved replies | Shown as annotations under the block they belong to | none |

Comments, saved replies and the watch scroll anchor all use the byte ranges.

### Highlighting

Code highlighting uses the `tree-sitter` and `tree-sitter-highlight` crates
directly, with no wrapper crate and no regex grammars. The reason is
injections: macro bodies in Rust, SQL in strings and code in markdown get
re-parsed as their own language. nvim's Rust macro highlighting works the same
way.

- **Grammars are shared libraries loaded at runtime** (`libloading`) from
  `~/.local/share/limpid/grammars/<lang>.so`, the way nvim and Helix load them.
  Only languages that appear on a page get loaded, and each language's queries
  compile on first use.
- **Queries come from Helix** (`highlights.scm`, `injections.scm`), not
  nvim-treesitter, whose queries use nvim-only predicates such as
  `#lua-match?`. Limpid can ship its own override for a language when Helix's
  queries fall short.
- **The catalog** is generated from Helix's `languages.toml`, which pins a
  source repository and commit for about 200 grammars, and is committed to the
  repo as `catalog.toml`. It also supplies fence aliases (`rs`, `py`, `sh`,
  `ts`).
- **Which grammars are installed is the `highlight.grammars` setting.**
  `limpid-core grammars sync` fetches and compiles exactly that list (it needs
  `git` and a C compiler). `grammars list` shows the catalog and what is
  installed.
- **Colours come from the viewer's theme.** Highlight names become classes
  (`keyword`, `function-macro`), which the theme maps to Catppuccin Mocha in
  the dark scheme and to the page's own colours in the light one.

## Questions

Agents mark what needs your answer with ordinary markdown and no new syntax,
so the response reads normally in a terminal. Questions go under a
`## Questions` heading as a numbered list, with suggested answers as nested
`- ` items:

```markdown
## Questions

1. Which database should the prototype use?
   - SQLite
   - Postgres
2. Should the old endpoint keep working?
```

- Each top-level item under the heading is a field, numbered `q1`, `q2`, … in
  document order, so the ids match the agent's own numbering. Nested `- ` items
  are suggested answers. Free text is always allowed.
- The heading may be any level and is matched without regard to case against
  `questions.headings`.
- An agent that forgets the convention breaks nothing: `c` comments on any
  block. Fields only decide which blocks the number keys answer.

`limpid-core instructions` prints the line that goes into each agent's
instructions (CLAUDE.md, AGENTS.md, the pi system prompt):

> Put questions that need the user's answer under a `## Questions` heading as a
> numbered list; give suggested answers as nested `- ` items.

If agents drift from the convention in practice, the fallback is a custom kind
of GitHub alert, `> [!ASK]`, which reads as a quote with a small tag in the
terminal.

## Keys

A block cursor selects one block at a time. Paragraphs, code blocks,
diagrams, tables, blockquotes, list items and question fields are stops;
headings and rules are not. Code blocks, diagrams and tables inside a list
item, quote or footnote are stops too, after the item or quote that holds
them. The cursor moves with `j` / `k` and the up and
down arrows, and the viewport follows only when the block would otherwise be
off screen. The cursor starts on the first stop in the restored viewport, so
something is always focused. Editors and saved comments appear at the end of
the heading's section.

Other keys: `r`, `+ - 0`, `[ ]` back and forward, `/ n N` with
smartcase, and `Esc`. `n` and `N` center the current match like Vim's `nzz`.
Code blocks carry a hover copy button.

| Key | Action |
|---|---|
| `j` / `k`, `Down` / `Up` | Move the cursor to the next / previous block |
| `PageDown` / `PageUp`, `Ctrl-d` / `Ctrl-u` | Scroll half a page |
| `{` / `}`, `Ctrl-Up` / `Ctrl-Down` | Next / previous section. The cursor moves to that section's first block |
| `gg` / `G` | First / last block |
| `zt` / `zz` / `zb` | Put the focused block at the top / center / bottom |
| `1`–`9` | On a focused question: pick that option |
| `Enter` or `i` | Open the reply box on the focused question |
| `c` | Open the comment box on the focused block, or reopen the focused comment for editing |
| `x` | Delete the focused comment |
| `Esc` (in a box) | Close the box and keep its text |
| `Ctrl-s` (in a box) | Save without closing |
| `S` | Show the composed reply message for review |
| `Ctrl-Enter` (in review) | Send the reply |
| `t` or `F1` | Toggle the rail |
| `F8` | Toggle the path bar (`toggle_path_bar`) |
| `gf` | Open the file named in the focused block or visual selection (picker when several) |
| `Ctrl-y` | List the inline code, URLs and file paths of the focused block or visual selection, to yank one (`special_yank`) |
| `?` | Pick another response of the session the page came from (`responses`). On any other page, a message that names `:help` |
| `:help`, `:h` | List every key. `help` can be given a key; it has none by default |

The box is a plain text box by default (`editor.mode = "native"`): typing
inserts, `Enter` starts a line, the arrow keys move (with `Shift` they select,
with `Ctrl` they move by word), `Ctrl-a` selects everything, and `Ctrl-z` /
`Ctrl-Shift-z` undo and redo. Its text is saved half a second after the last
key and when the window loses focus. With `editor.mode = "nvim"` the box is an
embedded Neovim instead: `:w` saves, `:q` cancels, and `:wq` or `Ctrl-Enter`
saves and closes.

Key ownership is one explicit state, shown in the status line: the page, an
editor box (every key is the box's), the `:` command line, or the `/` search
line. Every page key can be remapped under
`[view.keys]`; `limpid-view`'s `nav::Action` names the actions and their
defaults match the table above. `h` / `l` scroll a focused table or code block,
`v` / `y` / `Y` select and copy to the system clipboard (`Y` and `:copy` lead
the page with a link to its file), `F` and `:feedback` copy the feedback the
same way, `Q` jumps to the first unanswered question,
and `r`, `+`, `-`, `0` reload and zoom.

## Replies

### Storage

Replies never go into agent transcripts.

- **Agent pages:** `~/.cache/limpid/<page>.replies.json`, keyed by field id or
  source range.
- **Markdown files you opened:** written into the file itself as an HTML comment
  right after the block, so they stay with the document and are invisible in
  other renderers:

  ```markdown
  <!-- limpid reply q1
  SQLite. We can move later.
  -->

  <!-- limpid comment
  This leaks on error.
  -->
  ```

  Limpid writes the file atomically (temporary file and rename) and refuses to
  save if the file changed on disk since it was read. A `-->` inside a reply
  is escaped so it cannot end the comment early.

Either way, the next render shows saved replies as annotations.

### Compact reply format

`S` composes one message from every answered field and comment:

```
re: <page title> (claude, turn 0)
q1: SQLite. We can move later.
q2: no
"Use the existing pool…" (turn 1, L42-48): user commented: "this leaks on error"
```

Fields use their `qN` id. A comment quote runs to 100 characters of the block,
cut on a word boundary, and names the turn and line range, so the agent can
find the text without the full document, then the full comment. A comment on a
question is an answer to that question. Unanswered fields are left out.

### Delivery

When the page's meta names a feedback listener (the Claude Code plugin and
the pi extension each run one per session), the viewer sends the message to
that socket, and the agent receives it as its next prompt. That is the normal
path. When there is no listener, or it does not accept, the viewer runs
`reply.command` instead, with the message on stdin and these environment
variables:

| Variable | Meaning | Source |
|---|---|---|
| `LIMPID_AGENT` | `claude`, `codex`, `pi` or `file` | page meta |
| `LIMPID_SESSION` | Session id, when the page came from a transcript | page meta |
| `LIMPID_SOURCE` | Path of the page's source | page meta |

The default command, `limpid-core send`, queues Codex feedback to the page's
session ID with `codex queue --thread ID --message TEXT --resume`. Queue or
resume errors are reported without retrying a possibly queued message.
For other pages it copies the message to the clipboard. Limpid never types
into a terminal: an agent without a listener gets its feedback by paste, or
by `limpid-core feedback`.

## Feedback loop

Reading a page is half the loop. The other half is getting answers back to the
agent without polling and without spending turns nobody asked for.

### Stable page identity

Agent pages are named from their content, not from the process that rendered
them:

```
page_id  = blake3(agent + "\0" + session_id + "\0" + turn_spec + "\0" + content_hash)
filename = "<agent>-<first 16 hex of page_id>.md"
```

`content_hash` covers the exact prompts and responses being rendered. The same
session reading the same turns always lands on the same path, so its
`<page>.replies.json` is reused and answers survive every close and reopen. A
new turn changes `content_hash` and gets a fresh page, so old comments never
attach to new text. `session_id` keeps concurrent sessions in different
projects from colliding.

Because identity is content, the sidecar is the durable record.
`prune_pages` skips any page whose sidecar holds non-empty feedback, so
pruning never drops feedback that was already saved with `:w`.

### The session behind a page

`?` on an agent page lists the session's responses. The page's meta names the
agent and session, and `session_turns::for_page` reads that session's
transcript again on a worker thread, so nothing has to be written ahead and
later responses are listed: the meta's `source` when it is a file, else
`~/.claude/projects/*/<session>.jsonl` or
`~/.pi/agent/sessions/*/*_<session>.jsonl`. When there is no transcript it
uses the index the last `/read ?` wrote. opencode pages are usually read from
a pipe and bridge pages from another machine, so neither has a list. The
shown response is found by its text, because `turn_spec` counts from the
newest response and is stale once another arrives.

### Pull: `limpid-core feedback`

```
limpid-core feedback <page.md>                  exact
limpid-core feedback --session <id> [--spec S]  resolve through <page>.meta.json
limpid-core feedback --json <page.md>
```

It prints the compact form `compose_message` already produces (fields, then
quoted comments), or `{"replies":…,"comments":…}` with `--json`. An agent page
reads its sidecar; a markdown path reads its in-file annotations. Feedback is
keyed to the questions and comment ranges of the page, the same keys the
sidecar uses. Empty feedback prints one line and exits zero. The composed form
is self-contained: the agent answers from it and only pulls the page when the
feedback is unclear, so it does not drag the whole document into context.

### `/read` does not start the agent

After the page opens, the integration records a note beside the conversation
with no turn:

- pi: `sendMessage({customType:"limpid-open", …}, {triggerTurn:false})`.
- Claude Code: return `{context:[…]}` from `command.run`.
- Codex: the hook blocks the prompt, and the block reason names the page.

The note carries the page path and says the feedback is complete; the pull
command is a fallback for when it is unclear. It reaches the model on the next
turn the user starts; nothing wakes the agent on its own.

### Command mode

`q`, `Ctrl-Q` and `Ctrl-W` quit the way `:q` does. `:` opens a vim-style
command line at the bottom of the page:

| Command | Action |
|---|---|
| `:q` | quit; fails with unsaved changes and points to `:wq` or `:q!` |
| `:w` | save progress to the sidecar |
| `:wq` | save, send the composed feedback, then quit |
| `:q!`, `:qa` | quit and discard unsaved changes (`:qa` closes every Limpid window) |

Edits do not go to disk as they are made; the page holds them until `:w`.
`:q` refuses while that buffer is non-empty, leaving a one-line message
(`unsaved changes — :wq to save and send, :q! to discard`), and only `:wq`
writes *and* wakes the agent. This guard is what replaces a close menu: the
same prompt, driven by a command instead of a dialog.

`S` still previews the composed message in the review dialog before it is
sent, but it composes from the page's pending buffer rather than the saved
sidecar.

### Wake signal

The viewer is detached and the agent runs elsewhere, so the integration owns a
per-session unix socket:

```
limpid-view ── connect, one JSON line ──▶ $XDG_RUNTIME_DIR/limpid/<session>.sock
                                              │
                                              ▼
                              pi extension: sendUserMessage(message)
                              Claude Code plugin: $.prompt.submit(message)
```

- The integration binds the socket when its session starts (mode 0600 under
  a 0700 directory) and removes it when the session ends. An integration that
  cannot bind sockets itself (the Claude Code plugin) runs
  `limpid-core listen SOCKET` as a child. That prints each frame with an id,
  and answers the viewer only after the integration has submitted the prompt
  and said so with `limpid-core ack SOCKET ID 0|1 [queued]`. It removes its
  socket file when it exits.
- It passes the path as `feedback_sock` in the JSON it already sends to
  `limpid-core`, which records it in `<page>.meta.json`, so the viewer needs
  no global state to find it.
- On `:wq` the viewer composes the feedback, connects, writes
  `{page, message}` as one newline-terminated frame, and waits for `{ok}`.
  The listener replies, then submits the message as a user prompt (queued as
  a follow-up while the agent is busy). The message is the composed feedback
  followed by a note that it is complete, with the pull command as a fallback
  when something is unclear.
- No socket, a refused connection, or no `{ok}` (the agent is gone, or it is
  Codex or a plain file) falls back to `reply.command`.

`:wq` writes the sidecar before it attempts delivery, so feedback is never
lost when the wake fails. The socket exists only to auto-send and start a turn.
Codex has no socket; `reply.command` queues its feedback with `codex queue`
(see Delivery). When nothing reaches the agent (it has exited, or the queue
failed), the user says the feedback is in Limpid and the agent pulls it with
`limpid-core feedback <page>`. Delivery is a convenience, not the record.

### Waiting without burning turns

Feedback is optional. The agent never blocks, never polls, and Limpid never
pushes saved-but-unsent feedback on its own.

- **Pull on request.** Saved feedback stays in the sidecar. The `/read` note
names the pull command, and the agent may run `limpid-core feedback <page>` on
any later turn, but only when the feedback it was given is unclear; the
composed message stands on its own. If it does not pull, the feedback is
skipped. The agent decides, so no turn is spent unless it chooses one.
- **Explicit send.** `:wq` pushes one message and one turn, so the agent reads
the feedback and responds. This is the only thing that starts a turn, and the
only token spend the user did not type. `:w` and `:q` never send.

There is no `feedback --wait`: an empty wait costs a turn and a timeout.

## Windows

Every handoff opens one window. One viewer process per color scheme serves all
of them and shares its fonts and caches, so an extra window costs little more
than its pixels. The viewer quits when its last window closes. Tests set
`LIMPID_WINDOW_CLASS=limpid-test` so a compositor rule can keep their windows
off your desktop.

Limpid does not try to control keyboard focus. A window that opens takes focus
like any other; what has focus is the compositor's decision, not the app's.
There is no automatic opening: `/read` (or running `limpid`) is the only thing
that opens a page.

## Watch

The viewer polls the file it shows every `view.watch_interval_ms` (300 by
default; `0` turns watching off). When the file changes it parses and lays the
page out again and keeps the viewport anchored to the block that was at the
top, found by its text and position rather than by a pixel offset, so
annotations appear after an external edit and after Limpid saves a comment. A
file that is briefly missing (an editor saving by rename) is ignored until it
returns. `limpid --watch` is accepted and does nothing; watching is always on.

## Helpers

Typesetting never runs inside the viewer. After a page opens or reloads, the
viewer starts `limpid-core math FILE` when the page has formulas that are not
cached. It runs as a child process in its own process group, is killed after
its time limit (and with the page), and is not started again for the same
hashes if it left them uncached. When the child exits, the viewer redraws the
blocks whose output reached the cache. Until then, and when the helper is not
available, a formula shows its source. A Mermaid fence always shows its
source: nothing renders diagrams.

## Dependencies

- **Runtime:** macOS, or Linux with a Wayland or X11 session. Windows is not
  supported yet. On Linux a clipboard tool (`wl-copy`, `xclip` or `xsel`, or
  `[clipboard]` commands); macOS needs none. `nvim` only with
  `editor.mode = "nvim"`.
- **Installing grammars:** `git` and a C compiler.
- **Rust crates:** `pulldown-cmark`, `ammonia`, `tree-sitter`,
  `tree-sitter-highlight`, `libloading`, `toml`, `serde`, `serde_json`; in
  the viewer `winit`, `softbuffer`, `cosmic-text`, `tiny-skia`, `resvg` and
  `image`. Every new crate needs a reason written in its PR.
- **Vendored JavaScript:** `mathjax.min.js`, which the math helper runs when
  no TeX or typst is installed. It is built once outside the normal build and
  committed, with its version, licenses and rebuild steps in
  `vendor/README.md`. Building Limpid never needs npm.

## Testing

- **Golden documents:** fixed `.md` inputs and the expected `Doc` as text, for
  headings, TOC, tables, code, math, question fields, saved replies and
  sanitizing. Changes are reviewed as diffs.
- **Adversarial input:**
  - **Headings:** duplicate, empty, emoji and very long headings, and a
    document with no headings.
  - **Malformed input:** unclosed fences, a 10 MB file, invalid UTF-8, CRLF line
    endings, raw `<script>`.
  - **Questions:** a `## Questions` heading with no list, a bulleted list
    instead of a numbered one, and two Questions sections.
  - **Grammars:** a fence naming a language with no grammar, and a grammar `.so`
    that fails to load.
  - **Settings:** an unknown key in the settings file.
  - **Replies:** a reply containing `-->`, and a file that changed on disk
    between render and save.
- **Viewer:** layout and navigation are tested without a display on the
  layout and through PNG snapshots (`limpid-view --snapshot WxH --out FILE.png`).
  Window tests are display-gated, set `LIMPID_WINDOW_CLASS=limpid-test`, and
  cover the handoff socket and the close request.

## Open questions

- How long do the larger Helix queries take to compile on first use? If that is
  too slow, first paint shows plain code and the highlighted version swaps in.
- Do Helix's Rust injections parse macro bodies as Rust, like nvim's? If not,
  Limpid ships its own `injections.scm` override for Rust.
