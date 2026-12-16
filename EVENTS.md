# Lifecycle events, wire v1

`limpid-view` can tell other programs which pages its windows show. It sends
each event as one message to every path in `[events] sockets`: a unix
datagram, or on Windows one write to a message-mode named pipe.

```toml
[events]
sockets = ["$XDG_RUNTIME_DIR/some-tool/events.sock"]
```

The default is an empty list, so nothing is sent. A leading `~` or
`$XDG_RUNTIME_DIR` in a path is expanded (on Windows the latter is `%TEMP%`).
Sends do not wait and errors are ignored.

On Windows a receiver listens on a named pipe created with
`PIPE_TYPE_MESSAGE`. A path that starts with `\\.\pipe\` names the pipe
itself; any other path stands for `\\.\pipe\limpid-` followed by the path's
UTF-8 bytes in lower-case hex. Limpid connects once, writes each event with
one write, and connects again when the pipe has gone. It does not write to a
pipe another user owns. An event is dropped when nothing listens, when every
pipe instance is busy, or when the receiver has not read for 50 ms.

## Format

All integers are little-endian. One datagram is at most 2048 bytes (the macOS
default send buffer). This is the reader wire format specified by
[Switchboard](https://github.com/tjmisko/switchboard/blob/main/docs/readers.md).

| offset | size | field |
|-------:|-----:|-------|
| 0  | 4 | magic `b"SBRD"` |
| 4  | 1 | version = 1 |
| 5  | 1 | kind (below) |
| 6  | 2 | flags = 0 (receivers ignore unknown bits) |
| 8  | 4 | pid (u32, the `limpid-view` process) |
| 12 | 4 | window (u32, Limpid's own counter, starts at 1, never reused in a process; 0 for `exit`) |
| 16 | 8 | at (i64, unix ms) |
| 24 | .. | body, only for `show` |

Kinds: 1 `open`, 2 `close`, 3 `focus`, 4 `blur`, 5 `show`, 6 `exit`.

The `show` body is four strings, each a u16 byte length then UTF-8 bytes, in
order: `page` (path of the shown file), `title`, `agent`, `session`. Empty
means unknown. `agent` and `session` come from the page's `.meta.json`
(`agent`, `session_id`). Limits: page up to 1024 bytes (longer is sent empty),
title 256, agent 64, session 256 (longer is truncated at a char boundary).

## When Limpid sends

- `open` when a window is created, `close` when it closes, `exit` when the
  process exits normally.
- `show` when a window's current buffer changes, including the first page.
- `focus` and `blur` when the window gains or loses OS focus.
- A heartbeat every 60 s: `show` for every open window, then `focus` for the
  focused window if Limpid has focus. A receiver that restarts has the full
  state within 60 s.

## Receiving

Receivers must drop, without panicking: bad magic, an unknown version or
kind, a truncated header or body, string lengths that run past the end,
invalid UTF-8, and bytes after the body. `decode` in
`crates/limpid-view/src/events.rs` does this.
