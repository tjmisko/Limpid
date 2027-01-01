//! The `:` command line: parsing, and the small text editor behind both the
//! `:` and `/` prompts.

use super::prompt::{self, extent};
use crate::{
    paint::{Canvas, Rect},
    text::Fonts,
    theme::Theme,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickScope {
    All,
    Recent,
}

/// What a command line asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// `:q`, refused while there are unsaved changes.
    Quit,
    /// `:q!`
    QuitForce,
    /// `:w`
    Write,
    /// `:wq` and `:x`; `force` for `:wq!` and `:x!`.
    WriteQuit {
        force: bool,
    },
    /// Save and export feedback, keeping the window open.
    Export,
    /// Copy the whole page, led by a link to its file, as `Y` does.
    Copy,
    /// Save and copy the feedback, led by a link to the original file. No
    /// file is written and the export hook does not run.
    Feedback,
    /// `:!cmd`, run by the user's shell.
    Shell(String),
    Open,
    Recent,
    /// Show the key list.
    Help,
    /// A command about the window's buffers, handled by the window.
    Buffer(BufferCommand),
    /// An empty line.
    Empty,
    Unknown(String),
}

/// A buffer named by a buffer command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BufferTarget {
    /// `:b 3`
    Number(usize),
    /// `:b notes`: a unique substring of a title or path.
    Name(String),
    /// `:b#`
    Alternate,
    /// `:bn`
    Next,
    /// `:bp`
    Previous,
    /// `:bfirst`
    First,
    /// `:blast`
    Last,
}

/// Which list the overlay shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// `:ls`
    Buffers,
    /// `:jumps`
    Jumps,
    /// `:args`
    Args,
    /// `gf` found several files.
    Files,
}

/// A move through the argument list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArgMove {
    /// `:next`, `:n`
    Next,
    /// `:prev`, `:N`
    Previous,
    /// `:first`
    First,
    /// `:last`
    Last,
}

/// What the window does for a buffer command. The page only passes these up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BufferCommand {
    /// `:e PATH`; `:e #` is [`BufferTarget::Alternate`] through `Go`.
    Edit(String),
    Go(BufferTarget),
    /// `:bd [N]`, `:bd! [N]`: `None` is the current buffer.
    Delete {
        target: Option<BufferTarget>,
        force: bool,
    },
    /// `:ls`, `:jumps`
    List(ListKind),
    /// `ctrl+o` (negative) and `ctrl+i`: steps through the jumplist.
    Jump(i64),
    /// `:clearjumps`
    ClearJumps,
    /// `:next`, `:prev`, `:first`, `:last`.
    Arg(ArgMove),
    /// `:argadd PATH`
    ArgAdd(String),
    /// `:argdelete PATH`
    ArgDelete(String),
    /// `:q` once the current page has nothing unsaved; `:q!` with `force`.
    /// Refused while a hidden buffer has unsaved changes, unless `force`.
    /// `write` is `:wq`: the current page is saved as it closes instead of
    /// refusing, and `force` spares it.
    Quit {
        force: bool,
        write: bool,
    },
    /// `:qa`, `:qa!`: `:q` for every window.
    QuitAll {
        force: bool,
    },
    /// `:wa`: save every modified buffer in every window.
    WriteAll,
    /// `:wqa`, `:xa`: `:wa`, then `:qa`.
    WriteQuitAll,
    /// `:cd [DIR]`: change the window's working directory. `None` is home,
    /// `-` the directory before; a relative path starts from the current one.
    Cd(Option<String>),
    /// `:pwd`
    Pwd,
    /// The path bar was toggled in this window: show or hide it on every
    /// page of the window.
    PathBar(bool),
}

/// `:b`'s argument: `#`, a number, or a name.
fn buffer_target(argument: &str) -> BufferTarget {
    if argument == "#" {
        return BufferTarget::Alternate;
    }
    match argument.parse::<usize>() {
        Ok(number) => BufferTarget::Number(number),
        Err(_) => BufferTarget::Name(argument.to_owned()),
    }
}

/// Every command, as the names completion offers and the abbreviations it does
/// not. The first name is the one [`parse`] matches on, so a command that is
/// not listed here cannot be run either.
const COMMANDS: &[(&[&str], &[&str])] = &[
    (&["quit"], &["q"]),
    (&["write"], &["w"]),
    (&["wq", "xit", "exit"], &["x"]),
    (&["export"], &[]),
    (&["copy"], &[]),
    (&["feedback"], &["fb"]),
    (&["open"], &[]),
    (&["recent"], &[]),
    (&["help"], &["h"]),
    (&["edit"], &["e"]),
    (&["buffer"], &["b"]),
    (&["bnext"], &["bn"]),
    (&["bprevious", "bNext"], &["bp", "bN"]),
    (&["bfirst", "brewind"], &["bf", "br"]),
    (&["blast"], &["bl"]),
    (&["bdelete"], &["bd"]),
    (&["ls", "buffers", "files"], &[]),
    (&["jumps"], &["ju"]),
    (&["clearjumps"], &["cle"]),
    (&["args"], &["ar"]),
    (&["next"], &["n"]),
    (&["previous", "Next"], &["prev", "N"]),
    (&["first", "rewind"], &["fir", "rew"]),
    (&["last"], &["la"]),
    (&["argadd"], &["arga"]),
    (&["argdelete"], &["argd"]),
    (&["qall", "quitall"], &["qa", "quita"]),
    (&["wall"], &["wa"]),
    (&["wqall", "xall"], &["wqa", "xa"]),
    (&["cd", "chdir", "lcd", "lchdir"], &["chd", "lch"]),
    (&["pwd"], &["pw"]),
];

/// The command names completion offers.
pub fn command_names() -> impl Iterator<Item = &'static str> {
    COMMANDS.iter().flat_map(|(names, _)| names.iter().copied())
}

/// The name [`parse`] knows a command by.
fn canonical_name(word: &str) -> Option<&'static str> {
    COMMANDS
        .iter()
        .find(|(names, short)| names.contains(&word) || short.contains(&word))
        .map(|(names, _)| names[0])
}

/// Where the command starts: after leading space and colons.
fn command_start(line: &str) -> usize {
    let name = line.trim_start().trim_start_matches(':').trim_start();
    line.len() - name.len()
}

/// Where the command word of `name` ends, a trailing `!` included.
fn word_end(name: &str) -> usize {
    let end = name
        .char_indices()
        .find(|(_, character)| !character.is_ascii_alphabetic())
        .map_or(name.len(), |(at, _)| at);
    if name[end..].starts_with('!') {
        end + 1
    } else {
        end
    }
}

/// Split `name` into the command word (with a trailing `!` kept) and the rest.
/// `b#` and `b3` have no space, as in vim.
fn split_command(name: &str) -> (&str, &str) {
    let end = word_end(name);
    (&name[..end], name[end..].trim())
}

fn parse_named(name: &str) -> Option<Command> {
    let (word, argument) = split_command(name);
    let (stem, bang) = match word.strip_suffix('!') {
        Some(stem) => (stem, true),
        None => (word, false),
    };
    let no_argument = argument.is_empty();
    let target = |target| Command::Buffer(BufferCommand::Go(target));
    let list = |kind| Command::Buffer(BufferCommand::List(kind));
    let arg = |motion| Command::Buffer(BufferCommand::Arg(motion));
    let path = || argument.to_owned();
    let command = match (canonical_name(stem)?, bang) {
        ("bdelete", force) => Command::Buffer(BufferCommand::Delete {
            target: (!no_argument).then(|| buffer_target(argument)),
            force,
        }),
        ("cd", false) => Command::Buffer(BufferCommand::Cd((!no_argument).then(path))),
        ("edit", false) if argument == "#" => target(BufferTarget::Alternate),
        ("edit", false) if !no_argument => Command::Buffer(BufferCommand::Edit(path())),
        ("argadd", false) if !no_argument => Command::Buffer(BufferCommand::ArgAdd(path())),
        ("argdelete", false) if !no_argument => Command::Buffer(BufferCommand::ArgDelete(path())),
        ("buffer", false) if !no_argument => target(buffer_target(argument)),
        // Everything below takes no argument.
        _ if !no_argument => return None,
        ("quit", false) => Command::Quit,
        ("quit", true) => Command::QuitForce,
        ("wq", force) => Command::WriteQuit { force },
        ("qall", force) => Command::Buffer(BufferCommand::QuitAll { force }),
        (_, true) => return None,
        ("write", _) => Command::Write,
        ("export", _) => Command::Export,
        ("copy", _) => Command::Copy,
        ("feedback", _) => Command::Feedback,
        ("open", _) => Command::Open,
        ("recent", _) => Command::Recent,
        ("help", _) => Command::Help,
        ("bnext", _) => target(BufferTarget::Next),
        ("bprevious", _) => target(BufferTarget::Previous),
        ("bfirst", _) => target(BufferTarget::First),
        ("blast", _) => target(BufferTarget::Last),
        ("ls", _) => list(ListKind::Buffers),
        ("jumps", _) => list(ListKind::Jumps),
        ("clearjumps", _) => Command::Buffer(BufferCommand::ClearJumps),
        ("args", _) => list(ListKind::Args),
        ("next", _) => arg(ArgMove::Next),
        ("previous", _) => arg(ArgMove::Previous),
        ("first", _) => arg(ArgMove::First),
        ("last", _) => arg(ArgMove::Last),
        ("wall", _) => Command::Buffer(BufferCommand::WriteAll),
        ("wqall", _) => Command::Buffer(BufferCommand::WriteQuitAll),
        ("pwd", _) => Command::Buffer(BufferCommand::Pwd),
        _ => return None,
    };
    Some(command)
}

/// Parse a command line. Leading colons and surrounding space are ignored.
pub fn parse(line: &str) -> Command {
    let name = line[command_start(line)..].trim_end();
    if name.is_empty() {
        return Command::Empty;
    }
    if let Some(command) = name.strip_prefix('!') {
        return Command::Shell(command.trim().to_owned());
    }
    parse_named(name).unwrap_or_else(|| Command::Unknown(name.to_owned()))
}

/// What a command's path argument names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathKind {
    /// `:e`, `:argadd`, `:argdelete`
    File,
    /// `:cd`
    Directory,
}

/// What the end of a command line, where the cursor is, belongs to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LineContext {
    /// The command word, from byte `start`.
    Name { start: usize },
    /// A path argument, from byte `start`.
    Path { start: usize, kind: PathKind },
    /// Anything else: a shell command, a buffer name.
    Other,
}

pub fn line_context(line: &str) -> LineContext {
    let name_start = command_start(line);
    let name = &line[name_start..];
    let end = word_end(name);
    let word = &name[..end];
    if end == name.len() && !word.ends_with('!') {
        return LineContext::Name { start: name_start };
    }
    // `parse` itself says which commands take a path.
    let Some((kind, _)) = path_argument(&format!("{word} x")) else {
        return LineContext::Other;
    };
    let argument = name[end..].trim_start();
    LineContext::Path {
        start: line.len() - argument.len(),
        kind,
    }
}

/// The path `line` names when run, as [`parse`] reads it.
pub fn path_argument(line: &str) -> Option<(PathKind, String)> {
    let Command::Buffer(command) = parse(line) else {
        return None;
    };
    match command {
        BufferCommand::Edit(path)
        | BufferCommand::ArgAdd(path)
        | BufferCommand::ArgDelete(path) => Some((PathKind::File, path)),
        BufferCommand::Cd(Some(path)) => Some((PathKind::Directory, path)),
        _ => None,
    }
}

/// What the prompt shows while it is empty.
pub const COMMAND_PLACEHOLDER: &str =
    "q    w    wq    wa    e    ls    b N    b#    bd    open    recent    cd    q!    qa    !cmd    help";

/// The text being typed on a prompt line, with a cursor that moves by
/// character and word as in a shell (readline keys).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LineEditor {
    text: String,
    /// Byte offset into `text`, always on a character boundary.
    cursor: usize,
}

impl LineEditor {
    pub fn text(&self) -> &str {
        &self.text
    }

    /// The cursor as a byte offset into [`LineEditor::text`].
    pub fn cursor(&self) -> usize {
        self.cursor
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn clear(&mut self) {
        self.text.clear();
        self.cursor = 0;
    }

    /// Replace the whole line, as completion does. The cursor goes to the end.
    pub fn set_text(&mut self, text: &str) {
        self.clear();
        self.insert(text);
    }

    /// Insert typed characters at the cursor. Control characters and newlines
    /// are dropped.
    pub fn insert(&mut self, typed: &str) {
        let clean: String = typed
            .chars()
            .filter(|character| !character.is_control())
            .collect();
        self.text.insert_str(self.cursor, &clean);
        self.cursor += clean.len();
    }

    /// Insert pasted text. A prompt is one line, so line breaks are folded:
    /// a trailing `\` continues onto the next line, blank lines go, and for a
    /// shell command (`shell`) whole-line `#` comments go and the remaining
    /// lines are joined with `; ` as the shell would run them. Elsewhere lines
    /// are joined with a space.
    pub fn paste(&mut self, pasted: &str, shell: bool) {
        self.insert(&fold_lines(pasted, shell));
    }

    /// Remove the character before the cursor. Returns false when there was
    /// none, which is how Backspace on an empty prompt closes it.
    pub fn backspace(&mut self) -> bool {
        let Some(start) = self.before(self.cursor) else {
            return false;
        };
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
        true
    }

    /// Remove the character under the cursor (Delete, Ctrl-d).
    pub fn delete(&mut self) -> bool {
        let Some(end) = self.after(self.cursor) else {
            return false;
        };
        self.text.replace_range(self.cursor..end, "");
        true
    }

    /// Remove the word before the cursor and the space before it (Ctrl-w).
    pub fn delete_word(&mut self) {
        let start = self.word_start();
        self.text.replace_range(start..self.cursor, "");
        self.cursor = start;
    }

    /// Remove from the cursor to the end of the next word (Alt-d).
    pub fn delete_word_forward(&mut self) {
        let end = self.word_end();
        self.text.replace_range(self.cursor..end, "");
    }

    /// Remove everything before the cursor (Ctrl-u).
    pub fn delete_to_start(&mut self) {
        self.text.replace_range(..self.cursor, "");
        self.cursor = 0;
    }

    /// Remove everything from the cursor on (Ctrl-k).
    pub fn delete_to_end(&mut self) {
        self.text.truncate(self.cursor);
    }

    pub fn left(&mut self) {
        self.cursor = self.before(self.cursor).unwrap_or(0);
    }

    pub fn right(&mut self) {
        self.cursor = self.after(self.cursor).unwrap_or(self.text.len());
    }

    pub fn word_left(&mut self) {
        self.cursor = self.word_start();
    }

    pub fn word_right(&mut self) {
        self.cursor = self.word_end();
    }

    pub fn home(&mut self) {
        self.cursor = 0;
    }

    pub fn end(&mut self) {
        self.cursor = self.text.len();
    }

    /// Apply a cursor-motion or deletion key, in readline's bindings. Returns
    /// false for a key it does not own, which the caller may then try.
    /// Backspace is left to the caller, which decides what it does on an
    /// empty line.
    pub fn edit(&mut self, chord: &super::keymap::Chord) -> bool {
        let key = chord.key.as_str();
        if chord.ctrl && !chord.alt {
            match key {
                "a" | "home" => self.home(),
                "e" | "end" => self.end(),
                "b" => self.left(),
                "f" => self.right(),
                "left" => self.word_left(),
                "right" => self.word_right(),
                "d" | "delete" => {
                    self.delete();
                }
                "h" => {
                    self.backspace();
                }
                "k" => self.delete_to_end(),
                "u" => self.delete_to_start(),
                "w" | "backspace" => self.delete_word(),
                _ => return false,
            }
            return true;
        }
        if chord.alt && !chord.ctrl {
            match key {
                "b" | "left" => self.word_left(),
                "f" | "right" => self.word_right(),
                "d" | "delete" => self.delete_word_forward(),
                "backspace" => self.delete_word(),
                _ => return false,
            }
            return true;
        }
        if chord.ctrl || chord.alt {
            return false;
        }
        match key {
            "left" => self.left(),
            "right" => self.right(),
            "home" => self.home(),
            "end" => self.end(),
            "delete" => {
                self.delete();
            }
            _ => return false,
        }
        true
    }

    /// The start of the character ending at `at`.
    fn before(&self, at: usize) -> Option<usize> {
        self.text[..at].char_indices().next_back().map(|(start, _)| start)
    }

    /// The end of the character starting at `at`.
    fn after(&self, at: usize) -> Option<usize> {
        self.text[at..]
            .chars()
            .next()
            .map(|character| at + character.len_utf8())
    }

    /// The start of the word at or before the cursor.
    fn word_start(&self) -> usize {
        let before = &self.text[..self.cursor];
        let trimmed = before.trim_end_matches(char::is_whitespace);
        trimmed.rfind(char::is_whitespace).map_or(0, |at| {
            at + trimmed[at..].chars().next().map_or(1, char::len_utf8)
        })
    }

    /// The end of the word at or after the cursor.
    fn word_end(&self) -> usize {
        let after = &self.text[self.cursor..];
        let skipped = after.len() - after.trim_start_matches(char::is_whitespace).len();
        let word = &after[skipped..];
        let length = word.find(char::is_whitespace).unwrap_or(word.len());
        self.cursor + skipped + length
    }
}

/// One line for `text`; see [`LineEditor::paste`].
pub fn fold_lines(text: &str, shell: bool) -> String {
    let mut lines: Vec<String> = Vec::new();
    let mut continued = String::new();
    for raw in text.lines() {
        let line = raw.replace('\t', " ");
        let line = line.trim_end();
        let line = if continued.is_empty() {
            line
        } else {
            line.trim_start()
        };
        if let Some(head) = line.strip_suffix('\\') {
            continued.push_str(head.trim_end());
            continued.push(' ');
            continue;
        }
        continued.push_str(line);
        let whole = std::mem::take(&mut continued);
        let whole = whole.trim();
        if whole.is_empty() || (shell && whole.starts_with('#')) {
            continue;
        }
        lines.push(whole.to_owned());
    }
    let tail = continued.trim();
    if !tail.is_empty() && !(shell && tail.starts_with('#')) {
        lines.push(tail.to_owned());
    }
    lines.join(if shell { "; " } else { " " })
}

/// The shell command a fenced code block holds, when its language is a shell
/// (or it has none). `console` blocks keep only their `$ ` lines.
pub fn shell_block(markdown: &str) -> Option<String> {
    let opening = markdown.lines().next()?.trim_start();
    let info = opening.trim_start_matches(['`', '~']).trim();
    let lang = info
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    let body = super::yank::fence_body(markdown)?;
    let body = match lang.as_str() {
        "" | "bash" | "sh" | "shell" | "zsh" | "fish" => body,
        "console" | "shell-session" | "shellsession" | "terminal" => body
            .lines()
            .filter_map(|line| {
                let line = line.trim_start();
                line.strip_prefix("$ ")
                    .or_else(|| line.strip_prefix("% "))
                    .or_else(|| (line == "$").then_some(""))
            })
            .collect::<Vec<_>>()
            .join("\n"),
        _ => return None,
    };
    let command = fold_lines(&body, true);
    (!command.is_empty()).then_some(command)
}

/// Where the `:` bar goes; `None` when the canvas is too small for one.
pub(super) fn bar_rect(canvas: &Canvas, scale: f32, reserved: f32) -> Option<Rect> {
    let (width, total) = (canvas.width() as f32, canvas.height() as f32 - reserved);
    let (inset, gap) = (22.0 * scale, 18.0 * scale);
    let height = bar_text_size(scale) * 1.4 + 2.0 * BAR_PAD_Y * scale;
    let bar_width = width - 2.0 * inset;
    if bar_width < 4.0 * BAR_PAD_X * scale || total < height + gap {
        return None;
    }
    Some(Rect::new(inset, total - gap - height, bar_width, height))
}

pub(super) const BAR_PAD_X: f32 = 12.0;
const BAR_PAD_Y: f32 = 8.0;

pub(super) fn bar_text_size(scale: f32) -> f32 {
    (14.0 * scale).round().max(8.0)
}

/// The `:` bar along the bottom, above the bottom `reserved` pixels that
/// belong to the status bar: a teal `:` already typed, then the line, on the
/// surface colour inside a teal border. A line too long for the bar shows its
/// end.
pub fn paint_bar(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    theme: &Theme,
    scale: f32,
    reserved: f32,
    text: &str,
) {
    paint_bar_at(canvas, fonts, theme, scale, reserved, (text, text.len()));
}

/// [`paint_bar`] with the caret at the byte `cursor` of the line.
pub fn paint_bar_at(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    theme: &Theme,
    scale: f32,
    reserved: f32,
    (text, cursor): (&str, usize),
) {
    let Some(rect) = bar_rect(canvas, scale, reserved) else {
        return;
    };
    let size = bar_text_size(scale);
    let (pad_x, pad_y) = (BAR_PAD_X * scale, BAR_PAD_Y * scale);
    let radius = 7.0 * scale;
    canvas.fill_rounded_rect(rect, radius, theme.surface);
    canvas.stroke_rounded_rect(rect, radius, scale.round().max(1.0), theme.teal);
    let text_y = rect.y + pad_y;
    let right = rect.right() - pad_x;
    let sigil_x = rect.x + pad_x;
    let sigil = prompt::shape_end(fonts, theme, size, ":", theme.teal, right - sigil_x);
    canvas.draw_text(fonts, &sigil, sigil_x, text_y, theme.teal);
    let x = sigil_x + extent(&sigil) + 4.0 * scale;
    let caret_width = 2.0 * scale;
    let caret_x = if text.is_empty() {
        // The caret stands on the start of the hint.
        let hint = prompt::shape_start(
            fonts,
            theme,
            size,
            COMMAND_PLACEHOLDER,
            theme.faint,
            right - x,
        );
        canvas.draw_text(fonts, &hint, x, text_y, theme.faint);
        x
    } else {
        let gap = scale;
        let room = right - x - 2.0 * gap - caret_width;
        let (before, after) =
            prompt::shape_around_cursor(fonts, theme, size, (text, cursor), theme.ink, room);
        canvas.draw_text(fonts, &before, x, text_y, theme.ink);
        let caret_x = x + extent(&before) + gap;
        canvas.draw_text(fonts, &after, caret_x + caret_width + gap, text_y, theme.ink);
        caret_x
    };
    canvas.fill_rect(
        Rect::new(
            caret_x.min(right - caret_width),
            text_y + size * 0.15,
            caret_width,
            size * 1.1,
        ),
        theme.teal,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn should_parse_help_when_it_is_typed_in_full_or_as_h() {
        for line in ["help", "h", ":h"] {
            assert_eq!(parse(line), Command::Help, "{line}");
        }
        assert_eq!(parse("h!"), Command::Unknown("h!".into()));
    }

    #[test]
    fn should_parse_cd_with_and_without_a_directory() {
        let cd = |argument: Option<&str>| {
            Command::Buffer(BufferCommand::Cd(argument.map(str::to_owned)))
        };
        assert_eq!(parse("cd"), cd(None));
        assert_eq!(parse("cd ~/Projects/limpid"), cd(Some("~/Projects/limpid")));
        assert_eq!(parse("cd -"), cd(Some("-")));
        assert_eq!(parse("cd .."), cd(Some("..")));
        assert_eq!(
            parse("cd.."),
            cd(Some("..")),
            "vim needs no space before .."
        );
        assert_eq!(
            parse("cd  2026-11-25 - Sprint Master Plan  "),
            cd(Some("2026-11-25 - Sprint Master Plan")),
            "spaces inside a name stay"
        );
        assert_eq!(parse("chdir /tmp"), cd(Some("/tmp")));
        assert_eq!(parse("lcd /tmp"), cd(Some("/tmp")));
        assert_eq!(parse("pwd"), Command::Buffer(BufferCommand::Pwd));
        assert_eq!(parse("pw"), Command::Buffer(BufferCommand::Pwd));
        assert_eq!(parse("pwd x"), Command::Unknown("pwd x".into()));
        assert_eq!(parse("cdx"), Command::Unknown("cdx".into()));
    }

    #[test]
    fn should_run_every_command_name_that_completion_offers() {
        for name in command_names() {
            let known = |line: &str| !matches!(parse(line), Command::Unknown(_));
            assert!(known(name) || known(&format!("{name} x")), "{name}");
        }
    }

    #[test]
    fn should_know_each_name_only_once() {
        let mut seen = std::collections::BTreeSet::new();
        for (names, short) in COMMANDS {
            for name in names.iter().chain(short.iter()) {
                assert!(seen.insert(*name), "{name} is listed twice");
            }
        }
    }

    #[test]
    fn should_say_where_the_path_starts_for_every_alias_that_takes_one() {
        for word in ["e", "edit", "arga", "argadd", "argd", "argdelete"] {
            for (gap, text) in [(" ", "a b"), ("  ", "./x"), (" ", "")] {
                assert_eq!(
                    line_context(&format!("{word}{gap}{text}")),
                    LineContext::Path {
                        start: word.len() + gap.len(),
                        kind: PathKind::File
                    },
                    "{word}{gap}{text}"
                );
            }
        }
        for word in ["cd", "chd", "chdir", "lcd", "lch", "lchdir"] {
            assert_eq!(
                line_context(&format!(": {word} x")),
                LineContext::Path {
                    start: word.len() + 3,
                    kind: PathKind::Directory
                }
            );
        }
        assert_eq!(
            line_context("cd.."),
            LineContext::Path {
                start: 2,
                kind: PathKind::Directory
            }
        );
    }

    #[test]
    fn should_tell_the_command_word_from_everything_that_is_not_completed() {
        assert_eq!(line_context(""), LineContext::Name { start: 0 });
        assert_eq!(line_context(" :arg"), LineContext::Name { start: 2 });
        for line in [
            "!ls", "! ls a", "b no", "b#", "q!", "e! x", "cd! x", "q x", "w ", "nope x", "#x",
            "\u{e9} x", "bd 2",
        ] {
            assert_eq!(line_context(line), LineContext::Other, "{line}");
        }
    }

    #[test]
    fn should_parse_the_known_commands_when_the_line_is_exact() {
        assert_eq!(parse("q"), Command::Quit);
        assert_eq!(parse("q!"), Command::QuitForce);
        assert_eq!(parse("w"), Command::Write);
        assert_eq!(parse("wq"), Command::WriteQuit { force: false });
        assert_eq!(parse("x"), Command::WriteQuit { force: false });
        assert_eq!(parse("export"), Command::Export);
        assert_eq!(parse("copy"), Command::Copy);
        assert_eq!(parse(" :copy "), Command::Copy);
        assert_eq!(parse("feedback"), Command::Feedback);
        assert_eq!(parse("fb"), Command::Feedback);
        assert_eq!(parse("open"), Command::Open);
        assert_eq!(parse("recent"), Command::Recent);
    }

    #[test]
    fn should_ignore_colons_and_space_when_parsing() {
        assert_eq!(parse(":q"), Command::Quit);
        assert_eq!(parse("  ::wq  "), Command::WriteQuit { force: false });
        assert_eq!(parse(": q!"), Command::QuitForce);
    }

    #[test]
    fn should_report_empty_and_unknown_lines_when_nothing_matches() {
        assert_eq!(parse(""), Command::Empty);
        assert_eq!(parse(" : "), Command::Empty);
        assert_eq!(parse("frobnicate"), Command::Unknown("frobnicate".into()));
        assert_eq!(parse("Q"), Command::Unknown("Q".into()));
        assert_eq!(parse("q !"), Command::Unknown("q !".into()));
        assert_eq!(parse("wq !"), Command::Unknown("wq !".into()));
        assert_eq!(parse("qa 2"), Command::Unknown("qa 2".into()));
    }

    #[test]
    fn should_parse_a_shell_command_when_the_line_starts_with_a_bang() {
        assert_eq!(parse("!ls -la"), Command::Shell("ls -la".into()));
        assert_eq!(parse(":!ls"), Command::Shell("ls".into()));
        assert_eq!(
            parse("  :! git status  "),
            Command::Shell("git status".into())
        );
        assert_eq!(parse("!"), Command::Shell("".into()));
        assert_eq!(parse(":q!"), Command::QuitForce);
    }

    #[test]
    fn should_survive_odd_input_when_parsing() {
        assert_eq!(parse("\u{0}"), Command::Unknown("\u{0}".into()));
        assert!(matches!(parse(&"q".repeat(10_000)), Command::Unknown(_)));
        assert_eq!(
            parse("\u{3053}\u{3093}"),
            Command::Unknown("\u{3053}\u{3093}".into())
        );
    }

    fn go(target: BufferTarget) -> Command {
        Command::Buffer(BufferCommand::Go(target))
    }

    #[test]
    fn should_parse_buffer_switches_when_given_a_number_name_or_hash() {
        assert_eq!(parse("b 3"), go(BufferTarget::Number(3)));
        assert_eq!(parse("b3"), go(BufferTarget::Number(3)));
        assert_eq!(parse("buffer 12"), go(BufferTarget::Number(12)));
        assert_eq!(parse("b notes"), go(BufferTarget::Name("notes".into())));
        assert_eq!(parse("b#"), go(BufferTarget::Alternate));
        assert_eq!(parse("b #"), go(BufferTarget::Alternate));
        assert_eq!(parse("e #"), go(BufferTarget::Alternate));
        assert_eq!(parse("e#"), go(BufferTarget::Alternate));
    }

    #[test]
    fn should_parse_buffer_motions_when_they_have_no_argument() {
        assert_eq!(parse("bn"), go(BufferTarget::Next));
        assert_eq!(parse("bnext"), go(BufferTarget::Next));
        assert_eq!(parse("bp"), go(BufferTarget::Previous));
        assert_eq!(parse("bN"), go(BufferTarget::Previous));
        assert_eq!(parse("bfirst"), go(BufferTarget::First));
        assert_eq!(parse("brewind"), go(BufferTarget::First));
        assert_eq!(parse("blast"), go(BufferTarget::Last));
        assert_eq!(parse("bn 2"), Command::Unknown("bn 2".into()));
        assert_eq!(parse("b"), Command::Unknown("b".into()));
    }

    #[test]
    fn should_parse_edit_with_the_path_kept_whole_when_it_has_spaces() {
        assert_eq!(
            parse("e ~/my notes/a.md"),
            Command::Buffer(BufferCommand::Edit("~/my notes/a.md".into()))
        );
        assert_eq!(
            parse("edit ./x.md"),
            Command::Buffer(BufferCommand::Edit("./x.md".into()))
        );
        assert_eq!(parse("e"), Command::Unknown("e".into()));
    }

    #[test]
    fn should_parse_buffer_delete_with_and_without_a_bang_or_number() {
        let delete = |target, force| Command::Buffer(BufferCommand::Delete { target, force });
        assert_eq!(parse("bd"), delete(None, false));
        assert_eq!(parse("bd!"), delete(None, true));
        assert_eq!(parse("bd 2"), delete(Some(BufferTarget::Number(2)), false));
        assert_eq!(parse("bd! 2"), delete(Some(BufferTarget::Number(2)), true));
        assert_eq!(
            parse("bdelete2"),
            delete(Some(BufferTarget::Number(2)), false)
        );
    }

    #[test]
    fn should_parse_the_window_wide_quit_and_write_commands() {
        let buffer = Command::Buffer;
        assert_eq!(parse("qa"), buffer(BufferCommand::QuitAll { force: false }));
        assert_eq!(
            parse("qall"),
            buffer(BufferCommand::QuitAll { force: false })
        );
        assert_eq!(parse("qa!"), buffer(BufferCommand::QuitAll { force: true }));
        assert_eq!(parse("wa"), buffer(BufferCommand::WriteAll));
        assert_eq!(parse("wall"), buffer(BufferCommand::WriteAll));
        assert_eq!(parse("wqa"), buffer(BufferCommand::WriteQuitAll));
        assert_eq!(parse("xa"), buffer(BufferCommand::WriteQuitAll));
        assert_eq!(parse("wq!"), Command::WriteQuit { force: true });
        assert_eq!(parse("x!"), Command::WriteQuit { force: true });
    }

    #[test]
    fn should_parse_the_argument_list_commands() {
        let buffer = Command::Buffer;
        let arg = |motion| Command::Buffer(BufferCommand::Arg(motion));
        assert_eq!(parse("args"), buffer(BufferCommand::List(ListKind::Args)));
        assert_eq!(parse("n"), arg(ArgMove::Next));
        assert_eq!(parse("next"), arg(ArgMove::Next));
        assert_eq!(parse("N"), arg(ArgMove::Previous));
        assert_eq!(parse("prev"), arg(ArgMove::Previous));
        assert_eq!(parse("previous"), arg(ArgMove::Previous));
        assert_eq!(parse("first"), arg(ArgMove::First));
        assert_eq!(parse("rewind"), arg(ArgMove::First));
        assert_eq!(parse("last"), arg(ArgMove::Last));
        assert_eq!(
            parse("argadd notes/b.md"),
            buffer(BufferCommand::ArgAdd("notes/b.md".into()))
        );
        assert_eq!(
            parse("argd b.md"),
            buffer(BufferCommand::ArgDelete("b.md".into()))
        );
        assert_eq!(parse("argadd"), Command::Unknown("argadd".into()));
        assert_eq!(parse("n 2"), Command::Unknown("n 2".into()));
    }

    #[test]
    fn should_parse_the_jumplist_commands() {
        let buffer = Command::Buffer;
        assert_eq!(parse("jumps"), buffer(BufferCommand::List(ListKind::Jumps)));
        assert_eq!(parse("ju"), buffer(BufferCommand::List(ListKind::Jumps)));
        assert_eq!(parse("clearjumps"), buffer(BufferCommand::ClearJumps));
        assert_eq!(parse("cle"), buffer(BufferCommand::ClearJumps));
    }

    #[test]
    fn should_parse_every_name_of_the_buffer_list() {
        let list = Command::Buffer(BufferCommand::List(ListKind::Buffers));
        assert_eq!(parse("ls"), list);
        assert_eq!(parse("buffers"), list);
        assert_eq!(parse("files"), list);
    }

    #[test]
    fn should_append_and_delete_when_editing_a_line() {
        let mut line = LineEditor::default();
        assert!(!line.backspace(), "nothing to delete");
        line.insert("wq");
        assert_eq!(line.text(), "wq");
        assert!(line.backspace());
        assert_eq!(line.text(), "w");
        line.clear();
        assert!(line.is_empty());
    }

    #[test]
    fn should_drop_control_characters_when_inserting() {
        let mut line = LineEditor::default();
        line.insert("a\nb\tc\u{1b}d");
        assert_eq!(line.text(), "abcd");
    }

    #[test]
    fn should_delete_a_word_at_a_time_when_pressing_ctrl_w() {
        let mut line = LineEditor::default();
        line.insert("foo bar  baz");
        line.delete_word();
        assert_eq!(line.text(), "foo bar  ");
        line.delete_word();
        assert_eq!(line.text(), "foo ");
        line.delete_word();
        assert_eq!(line.text(), "");
        line.delete_word();
        assert_eq!(line.text(), "");
    }

    #[test]
    fn should_delete_whole_characters_when_the_line_has_multibyte_text() {
        let mut line = LineEditor::default();
        line.insert("caf\u{e9}\u{4e16}");
        assert!(line.backspace());
        assert_eq!(line.text(), "caf\u{e9}");
    }

    #[test]
    fn should_insert_pasted_text_when_it_is_one_line() {
        let mut line = LineEditor::default();
        line.insert("!");
        line.paste("git status\n", true);
        assert_eq!(line.text(), "!git status");
    }

    #[test]
    fn should_join_lines_with_semicolons_when_pasting_a_shell_command() {
        assert_eq!(
            fold_lines("cd crates\ncargo test\n", true),
            "cd crates; cargo test"
        );
        assert_eq!(fold_lines("a\n\n\nb", true), "a; b");
        assert_eq!(fold_lines("a\r\nb\r\n", true), "a; b");
    }

    #[test]
    fn should_join_with_spaces_when_pasting_into_search() {
        assert_eq!(fold_lines("one\ntwo\n# three", false), "one two # three");
    }

    #[test]
    fn should_follow_backslash_continuations_when_pasting() {
        assert_eq!(
            fold_lines("cargo build \\\n    --release \\\n    -p view\nls", true),
            "cargo build --release -p view; ls"
        );
        assert_eq!(fold_lines("dangling \\", true), "dangling");
    }

    #[test]
    fn should_drop_comment_lines_when_pasting_a_shell_command() {
        assert_eq!(
            fold_lines("# build it\ncargo build\n  # done", true),
            "cargo build"
        );
    }

    #[test]
    fn should_paste_nothing_when_the_clipboard_is_only_whitespace() {
        let mut line = LineEditor::default();
        line.paste(" \n\t\n ", true);
        assert!(line.is_empty());
        line.paste("", false);
        assert!(line.is_empty());
    }

    #[test]
    fn should_strip_control_characters_when_pasting() {
        let mut line = LineEditor::default();
        line.paste("echo \u{1b}[31mhi\u{7}", true);
        assert_eq!(line.text(), "echo [31mhi");
    }

    #[test]
    fn should_stage_shell_blocks_when_the_language_is_a_shell_or_missing() {
        assert_eq!(
            shell_block("```bash\nls -la\n```").as_deref(),
            Some("ls -la")
        );
        assert_eq!(shell_block("```sh\nmake\n```").as_deref(), Some("make"));
        assert_eq!(shell_block("```\nls\n```").as_deref(), Some("ls"));
        assert_eq!(shell_block("~~~zsh\nls\n~~~").as_deref(), Some("ls"));
        assert_eq!(
            shell_block("```Bash title=x\nls\n```").as_deref(),
            Some("ls")
        );
    }

    #[test]
    fn should_not_stage_a_block_when_it_is_another_language_or_not_code() {
        assert_eq!(shell_block("```rust\nfn main() {}\n```"), None);
        assert_eq!(shell_block("```python\nprint(1)\n```"), None);
        assert_eq!(shell_block("just a paragraph"), None);
        assert_eq!(shell_block("```bash\n\n```"), None);
        assert_eq!(shell_block(""), None);
    }

    #[test]
    fn should_keep_only_prompt_lines_when_the_block_is_a_console_session() {
        assert_eq!(
            shell_block("```console\n$ cargo test\nrunning 3 tests\n$ ls\nfile\n```").as_deref(),
            Some("cargo test; ls")
        );
    }

    #[test]
    fn should_fold_multi_line_blocks_when_staging_them() {
        assert_eq!(
            shell_block("```bash\n# go\ncd x \\\n  && make\necho ok\n```").as_deref(),
            Some("cd x && make; echo ok")
        );
    }

    fn bar_pixels(width: usize, height: usize, scale: f32, text: &str) -> Vec<u32> {
        let theme = Theme::dark();
        let mut fonts = Fonts::new();
        let mut pixels = vec![theme.bg.to_pixel(); width * height];
        let mut canvas = Canvas::new(&mut pixels, width as u32, height as u32);
        paint_bar(&mut canvas, &mut fonts, &theme, scale, 0.0, text);
        pixels
    }

    #[test]
    fn should_show_the_end_of_a_line_too_long_for_the_bar() {
        for scale in [1.0, 1.5, 3.0] {
            let bar = |text: &str| bar_pixels(800, 400, scale, text);
            let end = "/the end of it.md";
            let hidden = |start: &str| format!("e {}{end}", start.repeat(400));
            assert!(
                bar(&hidden("x")) == bar(&format!("e yyy{}{end}", "x".repeat(400))),
                "what is hidden does not show"
            );
            let typed = |last: &str| bar(&format!("{}{last}", hidden("x")));
            assert!(typed("i") != typed("w"), "what is typed last does");
            assert!(bar(&hidden("x")) != bar(&format!("e {end}")));
        }
    }

    #[test]
    fn should_keep_the_text_the_sigil_and_the_caret_inside_the_bar() {
        let (width, height) = (500, 300);
        let teal = Theme::dark().teal.to_pixel();
        for text in ["x".repeat(400), "日本".repeat(200), "wq".to_owned()] {
            for scale in [1.0, 2.0] {
                let empty = bar_pixels(width, height, scale, " ");
                let pixels = bar_pixels(width, height, scale, &text);
                let mut canvas_pixels = vec![0; width * height];
                let canvas = Canvas::new(&mut canvas_pixels, width as u32, height as u32);
                let rect = bar_rect(&canvas, scale, 0.0).unwrap();
                let middle = (rect.y + rect.h / 2.0) as usize;
                let padding = (rect.right() - BAR_PAD_X * scale).ceil() as usize;
                let text_start = (rect.x + BAR_PAD_X * scale) as usize;
                for (row, (line, bare)) in pixels.chunks(width).zip(empty.chunks(width)).enumerate()
                {
                    assert_eq!(line[padding..], bare[padding..], "row {row} at {scale}");
                    assert_eq!(line[..text_start], bare[..text_start]);
                }
                let sigil = text_start..text_start + (8.0 * scale) as usize;
                for (line, bare) in pixels.chunks(width).zip(empty.chunks(width)) {
                    assert_eq!(line[sigil.clone()], bare[sigil.clone()], "the sigil stays");
                }
                let caret = pixels[middle * width..][text_start..padding]
                    .iter()
                    .rposition(|pixel| *pixel == teal)
                    .expect("the caret shows");
                if text.len() > 2 {
                    let short = (padding - text_start - caret) as f32;
                    assert!(short < 24.0 * scale, "near the end: {short}");
                }
            }
        }
    }

    #[test]
    fn should_cut_the_placeholder_inside_the_padding_when_the_window_is_narrow() {
        for scale in [1.0, 2.0, 3.0] {
            for width in [60usize, 90, 120, 160, 220, 300, 420, 700, 1100] {
                let height = 300;
                let empty = bar_pixels(width, height, scale, "");
                let blank = bar_pixels(width, height, scale, " ");
                let mut scratch = vec![0; width * height];
                let canvas = Canvas::new(&mut scratch, width as u32, height as u32);
                let Some(rect) = bar_rect(&canvas, scale, 0.0) else {
                    continue;
                };
                let padding = (rect.right() - BAR_PAD_X * scale).ceil() as usize;
                for (row, (line, bare)) in empty.chunks(width).zip(blank.chunks(width)).enumerate()
                {
                    assert_eq!(
                        line[padding..],
                        bare[padding..],
                        "row {row}, width {width}, scale {scale}"
                    );
                }
            }
        }
    }

    #[test]
    fn should_not_panic_when_the_line_is_huge_or_the_window_tiny() {
        let texts = [
            "x".repeat(2_000_000),
            "\u{1f468}\u{200d}\u{1f469}".repeat(5_000),
            "e\u{301}".repeat(5_000),
        ];
        for (width, height) in [(1, 1), (30, 60), (70, 70), (93, 80), (140, 200), (600, 300)] {
            for scale in [0.5, 1.0, 1.25, 3.0] {
                for text in &texts {
                    bar_pixels(width, height, scale, text);
                }
            }
        }
    }

    #[test]
    fn should_paint_a_rounded_teal_bar_inset_from_the_edges_when_the_line_is_open() {
        let theme = Theme::dark();
        let mut fonts = Fonts::new();
        let (width, height, reserved) = (600usize, 300usize, 30.0);
        let mut pixels = vec![theme.bg.to_pixel(); width * height];
        let mut canvas = Canvas::new(&mut pixels, width as u32, height as u32);
        paint_bar(&mut canvas, &mut fonts, &theme, 1.0, reserved, "wq");
        let bottom = height - reserved as usize - 18 - 1;
        let teal = theme.teal.to_pixel();
        assert_eq!(pixels[bottom * width + width / 2], teal, "bottom border");
        assert_eq!(
            pixels[bottom * width + 21],
            theme.bg.to_pixel(),
            "22 px from the left edge"
        );
        assert_eq!(
            pixels[bottom * width + 22],
            theme.bg.to_pixel(),
            "the corner is rounded"
        );
        let below = (height - reserved as usize - 5) * width + width / 2;
        assert_eq!(
            pixels[below],
            theme.bg.to_pixel(),
            "nothing in the gap above the status bar"
        );
    }

    #[test]
    fn should_insert_and_delete_at_the_cursor_when_it_is_mid_line() {
        let mut line = LineEditor::default();
        line.insert("hello world");
        line.home();
        line.right();
        line.insert("X");
        assert_eq!(line.text(), "hXello world");
        assert!(line.backspace());
        assert!(line.delete());
        assert_eq!(line.text(), "hllo world");
        line.end();
        assert!(!line.delete(), "nothing under the cursor at the end");
    }

    #[test]
    fn should_move_and_delete_by_word_when_ctrl_or_alt_keys_are_used() {
        let key = |ctrl, alt, key: &str| super::super::keymap::Chord {
            ctrl,
            alt,
            shift: false,
            key: key.to_owned(),
        };
        let mut line = LineEditor::default();
        line.insert("one two three");
        assert!(line.edit(&key(true, false, "left")));
        assert_eq!(line.cursor(), 8);
        assert!(line.edit(&key(true, false, "left")));
        assert_eq!(line.cursor(), 4);
        assert!(line.edit(&key(true, false, "right")));
        assert_eq!(line.cursor(), 7);
        assert!(line.edit(&key(false, true, "d")));
        assert_eq!(line.text(), "one two");
        assert!(line.edit(&key(true, false, "u")));
        assert_eq!(line.text(), "");
        line.insert("abc def");
        line.left();
        line.left();
        line.left();
        assert!(line.edit(&key(true, false, "k")));
        assert_eq!(line.text(), "abc ");
        assert!(line.edit(&key(true, false, "a")));
        assert_eq!(line.cursor(), 0);
        assert!(line.edit(&key(true, false, "e")));
        assert_eq!(line.cursor(), 4);
        assert!(!line.edit(&key(true, false, "z")), "unowned keys fall through");
    }

    #[test]
    fn should_keep_the_cursor_on_character_boundaries_when_text_is_multibyte() {
        let mut line = LineEditor::default();
        line.insert("caf\u{e9} \u{754c}");
        line.left();
        line.left();
        line.left();
        assert_eq!(&line.text()[line.cursor()..], "\u{e9} \u{754c}");
        line.delete_word();
        assert_eq!(line.text(), "\u{e9} \u{754c}");
        assert_eq!(line.cursor(), 0);
    }
}
