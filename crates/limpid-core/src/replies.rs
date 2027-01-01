//! Writes comments and replies into the user's Markdown file, and sends saved
//! feedback to the agent.
//!
//! The feedback types and the `.replies.json` file format are in
//! `limpid_shared::replies`. This module re-exports them.

use crate::{doc::markdown_options, paths::Paths};
use pulldown_cmark::{Event, Parser, Tag, TagEnd};
use std::{
    fs,
    io::Write,
    ops::Range,
    path::{Path, PathBuf},
    process::Stdio,
};

pub use limpid_shared::replies::*;

mod edits;
pub use edits::replace_block_with_feedback;

enum AnnotationKind {
    Reply { field: String, text: String },
    Comment { text: String },
}

struct AnnotationSpan {
    start: usize,
    end: usize,
    kind: AnnotationKind,
}

fn parse_annotation(raw: &str) -> Option<AnnotationKind> {
    let raw = raw.trim();
    let (field, body) = if let Some(rest) = raw.strip_prefix("<!-- limpid reply ") {
        let (field, body) = rest.split_once('\n')?;
        if !valid_question_id(field) {
            return None;
        }
        (Some(field.to_owned()), body)
    } else {
        (None, raw.strip_prefix("<!-- limpid comment\n")?)
    };
    let text = body
        .trim_end()
        .strip_suffix("-->")?
        .trim_end()
        .replace("--&gt;", "-->");
    Some(match field {
        Some(field) => AnnotationKind::Reply { field, text },
        None => AnnotationKind::Comment { text },
    })
}

fn annotation_spans(source: &str) -> Vec<AnnotationSpan> {
    if !source.contains("<!-- limpid ") {
        return Vec::new();
    }
    let mut spans = Vec::new();
    let mut block = None;
    for (event, range) in Parser::new_ext(source, markdown_options()).into_offset_iter() {
        match event {
            Event::Start(Tag::HtmlBlock) => block = Some((range.start, String::new())),
            // For a comment in a list item, these lines come without the item's indent.
            Event::Html(line) => {
                if let Some((_, raw)) = &mut block {
                    raw.push_str(&line);
                }
            }
            Event::End(TagEnd::HtmlBlock) => {
                if let Some((start, raw)) = block.take()
                    && let Some(kind) = parse_annotation(&raw)
                {
                    spans.push(AnnotationSpan {
                        start,
                        end: range.end,
                        kind,
                    });
                }
            }
            _ => {}
        }
    }
    spans
}

pub fn from_file_annotations(source: &str) -> AgentReplies {
    let mut saved = AgentReplies::default();
    let mut cursor = 0;
    let mut line_number = 1;
    let mut preceding_content: Option<(usize, String)> = None;
    for span in annotation_spans(source) {
        for line in source[cursor..span.start].split_inclusive('\n') {
            let trimmed = line.trim();
            if !trimmed.is_empty() {
                preceding_content = Some((line_number, trimmed.to_owned()));
            }
            line_number += line.bytes().filter(|byte| *byte == b'\n').count();
        }
        let start_line = line_number;
        line_number += source[span.start..span.end]
            .bytes()
            .filter(|byte| *byte == b'\n')
            .count();
        cursor = span.end;
        match span.kind {
            AnnotationKind::Reply { field, text } => {
                saved.replies.insert(field, text);
            }
            AnnotationKind::Comment { text } => {
                let (line, quote) = preceding_content.clone().unwrap_or_default();
                saved.comments.insert(
                    format!("{start_line}-{line_number}"),
                    Comment {
                        text,
                        quote,
                        start_line: line,
                        end_line: line,
                    },
                );
            }
        }
    }
    saved
}

struct ReplyStderr {
    path: PathBuf,
    file: fs::File,
}

impl ReplyStderr {
    fn new() -> std::io::Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        for _ in 0..100 {
            let serial = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "limpid-reply-{}-{serial}.stderr",
                std::process::id()
            ));
            match limpid_platform::create_private(&path) {
                Ok(file) => return Ok(Self { path, file }),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "could not reserve reply stderr file",
        ))
    }
}

impl Drop for ReplyStderr {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// `PATH` for a reply command, with the directory of the running program
/// first. The default command is `limpid-core send`, and an install into a
/// directory that is not on `PATH` must still find it.
fn path_with_own_directory() -> Option<std::ffi::OsString> {
    let program = std::env::current_exe().ok()?;
    let own = program.parent()?.to_path_buf();
    let inherited = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(own).chain(std::env::split_paths(&inherited))).ok()
}

pub fn deliver_reply(
    command_line: &str,
    message: &str,
    agent: &str,
    session: Option<&str>,
    source: Option<&Path>,
) -> Result<(), Box<dyn std::error::Error>> {
    // A reply command may daemonize (wl-copy does) and keep inherited pipes
    // open, so capture stderr in a file instead of waiting for a pipe to close.
    let errors = ReplyStderr::new()?;
    let mut command = limpid_platform::shell(command_line);
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::from(errors.file.try_clone()?))
        .env_remove("LIMPID_AGENT")
        .env_remove("LIMPID_SESSION")
        .env_remove("LIMPID_SOURCE")
        .env("LIMPID_AGENT", agent);
    if let Some(path) = path_with_own_directory() {
        command.env("PATH", path);
    }
    if let Some(value) = session {
        command.env("LIMPID_SESSION", value);
    }
    if let Some(value) = source {
        command.env("LIMPID_SOURCE", value);
    }
    let mut child = command.spawn()?;
    child
        .stdin
        .take()
        .ok_or("reply command has no stdin")?
        .write_all(message.as_bytes())?;
    let status = child.wait()?;
    let stderr = fs::read(&errors.path)?;
    let stderr = String::from_utf8_lossy(&stderr);
    if !status.success() {
        return Err(format!("reply command exited with {status}: {}", stderr.trim()).into());
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct FileRevision {
    pub path: PathBuf,
    pub source: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FileAnnotation<'a> {
    Reply { field: &'a str, text: &'a str },
    Comment { text: &'a str },
}

#[derive(Debug, Clone)]
pub enum FileEdit {
    Reply {
        field: String,
        text: String,
    },
    /// A new comment after `byte_end`. `start` is where the block it is about
    /// begins, which says how far a list item indents it.
    Comment {
        start: usize,
        byte_end: usize,
        text: String,
    },
    CommentReplace {
        start: usize,
        end: usize,
        text: String,
    },
    CommentDelete {
        start: usize,
        end: usize,
    },
}

impl FileRevision {
    pub fn open(path: &Path) -> Result<Self, std::io::Error> {
        let path = limpid_platform::files::canonical(path)?;
        Ok(Self {
            source: fs::read(&path)?,
            path,
        })
    }

    pub fn open_checked(
        path: &Path,
        expected_hash: &str,
    ) -> Result<Self, Box<dyn std::error::Error>> {
        let revision = Self::open(path)?;
        if source_hash(&revision.source) != expected_hash {
            return Err("source changed since it was rendered".into());
        }
        Ok(revision)
    }

    /// Replace a Markdown span from this revision, refusing stale files and
    /// byte ranges that split UTF-8 characters. Return the saved document.
    pub fn replace_range(
        &self,
        range: std::ops::Range<usize>,
        text: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        if fs::read(&self.path)? != self.source {
            return Err("source changed since it was rendered".into());
        }
        let mut updated = std::str::from_utf8(&self.source)?.to_owned();
        if updated.get(range.clone()).is_none() {
            return Err("block source range is invalid".into());
        }
        updated.replace_range(range, text);
        write_atomic(&self.path, updated.as_bytes())?;
        Ok(updated)
    }

    pub fn apply(&self, edits: &[FileEdit]) -> Result<(), Box<dyn std::error::Error>> {
        if fs::read(&self.path)? != self.source {
            return Err("source changed since it was rendered".into());
        }
        let source = std::str::from_utf8(&self.source)?;
        let reply_spans = annotation_spans(source)
            .into_iter()
            .filter_map(|AnnotationSpan { start, end, kind }| match kind {
                AnnotationKind::Reply { field, .. } => Some((field, (start, end))),
                _ => None,
            })
            .collect::<std::collections::HashMap<_, _>>();
        enum Op {
            Insert {
                at: usize,
                text: String,
            },
            Replace {
                start: usize,
                end: usize,
                text: String,
            },
        }
        let mut operations = Vec::new();
        for edit in edits {
            match edit {
                FileEdit::Reply { field, text } => {
                    if !valid_question_id(field) {
                        return Err("invalid question id".into());
                    }
                    if let Some((start, end)) = reply_spans.get(field) {
                        let suffix = if source[*start..*end].ends_with('\n') {
                            "\n"
                        } else {
                            ""
                        };
                        operations.push(Op::Replace {
                            start: *start,
                            end: *end,
                            text: format!(
                                "<!-- limpid reply {field}\n{}\n-->{suffix}",
                                escape_comment(text)
                            ),
                        });
                    } else {
                        operations.push(Op::Insert {
                            at: self.source.len(),
                            text: format!(
                                "\n\n<!-- limpid reply {field}\n{}\n-->\n",
                                escape_comment(text)
                            ),
                        });
                    }
                }
                FileEdit::Comment {
                    start,
                    byte_end,
                    text,
                } => {
                    if *byte_end > self.source.len() || !source.is_char_boundary(*byte_end) {
                        return Err("annotation source range is invalid".into());
                    }
                    let (at, indent) = comment_position(source, *start, *byte_end)
                        .ok_or("the block has no end, so a comment after it would be lost in it")?;
                    operations.push(Op::Insert {
                        at,
                        text: format!("\n\n{}", indented(&comment_block(text), indent, true)),
                    });
                }
                FileEdit::CommentReplace { start, end, text } => {
                    check_annotation_range(source, *start, *end)?;
                    let suffix = if source[*start..*end].ends_with('\n') {
                        "\n"
                    } else {
                        ""
                    };
                    let indent = list_indent(source, *start);
                    operations.push(Op::Replace {
                        start: *start,
                        end: *end,
                        text: format!(
                            "{}{suffix}",
                            indented(comment_block(text).trim_end_matches('\n'), indent, false)
                        ),
                    });
                }
                FileEdit::CommentDelete { start, end } => {
                    check_annotation_range(source, *start, *end)?;
                    // Delete the indent too. Left behind, it would indent the next line.
                    operations.push(Op::Replace {
                        start: before_indent(source, *start),
                        end: *end,
                        text: String::new(),
                    });
                }
            }
        }
        operations.sort_by_key(|operation| match operation {
            Op::Insert { at, .. } => *at,
            Op::Replace { start, .. } => *start,
        });
        let mut updated = Vec::with_capacity(self.source.len());
        let mut cursor = 0;
        for operation in operations {
            let (start, end, text) = match operation {
                Op::Insert { at, text } => (at, at, text),
                Op::Replace { start, end, text } => (start, end, text),
            };
            if start < cursor || end < start || end > self.source.len() {
                return Err("annotation source range is invalid".into());
            }
            updated.extend_from_slice(&self.source[cursor..start]);
            updated.extend_from_slice(text.as_bytes());
            cursor = end;
        }
        updated.extend_from_slice(&self.source[cursor..]);
        write_atomic(&self.path, &updated)?;
        Ok(())
    }

    pub fn insert_after(
        &self,
        byte_end: usize,
        annotation: FileAnnotation<'_>,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if fs::read(&self.path)? != self.source {
            return Err("source changed since it was rendered".into());
        }
        if byte_end > self.source.len()
            || !std::str::from_utf8(&self.source)?.is_char_boundary(byte_end)
        {
            return Err("annotation source range is invalid".into());
        }
        let comment = match annotation {
            FileAnnotation::Reply { field, text } => {
                if !valid_question_id(field) {
                    return Err("invalid question id".into());
                }
                format!(
                    "\n\n<!-- limpid reply {field}\n{}\n-->\n",
                    escape_comment(text)
                )
            }
            FileAnnotation::Comment { text } => {
                format!("\n\n<!-- limpid comment\n{}\n-->\n", escape_comment(text))
            }
        };
        let mut updated = Vec::with_capacity(self.source.len() + comment.len());
        updated.extend_from_slice(&self.source[..byte_end]);
        updated.extend_from_slice(comment.as_bytes());
        updated.extend_from_slice(&self.source[byte_end..]);
        write_atomic(&self.path, &updated)?;
        Ok(())
    }

    pub fn upsert_reply(
        &self,
        byte_end: usize,
        field: &str,
        text: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if !valid_question_id(field) {
            return Err("invalid question id".into());
        }
        if fs::read(&self.path)? != self.source {
            return Err("source changed since it was rendered".into());
        }
        let source = std::str::from_utf8(&self.source)?;
        let mut existing = annotation_spans(source)
            .into_iter()
            .filter(|span| {
                matches!(&span.kind, AnnotationKind::Reply { field: saved, .. } if saved == field)
            })
            .collect::<Vec<_>>();
        if let Some(AnnotationSpan { start, end, .. }) = existing.pop() {
            let suffix = if source[start..end].ends_with('\n') {
                "\n"
            } else {
                ""
            };
            let replacement = format!(
                "<!-- limpid reply {field}\n{}\n-->{suffix}",
                escape_comment(text)
            );
            let mut updated = Vec::with_capacity(self.source.len() + replacement.len());
            let mut cursor = 0;
            for earlier in existing {
                updated.extend_from_slice(&self.source[cursor..earlier.start]);
                cursor = earlier.end;
            }
            updated.extend_from_slice(&self.source[cursor..start]);
            updated.extend_from_slice(replacement.as_bytes());
            updated.extend_from_slice(&self.source[end..]);
            write_atomic(&self.path, &updated)?;
            Ok(())
        } else {
            self.insert_after(byte_end, FileAnnotation::Reply { field, text })
        }
    }
}

fn escape_comment(text: &str) -> String {
    text.replace("-->", "--&gt;")
}

/// The comment as it is written to the file, ending in a newline.
fn comment_block(text: &str) -> String {
    format!("<!-- limpid comment\n{}\n-->\n", escape_comment(text))
}

#[derive(Clone, Copy, PartialEq)]
enum ContainerKind {
    Quote,
    List,
    Item,
    Footnote,
}

/// List the quotes, lists, list items and footnotes that contain the block at
/// `start`, outermost first. Stop at the first quote, because a comment goes
/// after a quote and never inside it.
fn containers_at(source: &str, start: usize) -> Vec<(ContainerKind, Range<usize>)> {
    let mut containers = Vec::new();
    for (event, range) in Parser::new_ext(source, markdown_options()).into_offset_iter() {
        if range.start >= start {
            break;
        }
        let kind = match event {
            Event::Start(Tag::BlockQuote(_)) => ContainerKind::Quote,
            Event::Start(Tag::List(_)) => ContainerKind::List,
            Event::Start(Tag::Item) => ContainerKind::Item,
            Event::Start(Tag::FootnoteDefinition(_)) => ContainerKind::Footnote,
            _ => continue,
        };
        if start < range.end {
            containers.push((kind, range));
            if kind == ContainerKind::Quote {
                break;
            }
        }
    }
    containers
}

/// If only spaces and tabs come before `at` on its line, return the start of
/// the line. Otherwise return `at`.
fn before_indent(source: &str, at: usize) -> usize {
    let before = source[..at].trim_end_matches([' ', '\t']);
    if before.is_empty() || before.ends_with('\n') {
        before.len()
    } else {
        at
    }
}

/// Return how many columns to indent a line so that it stays inside
/// `containers`.
fn container_indent(source: &str, containers: &[(ContainerKind, Range<usize>)]) -> usize {
    let mut indent = 0;
    for (kind, range) in containers {
        match kind {
            ContainerKind::Item => indent = item_indent(source, range.start),
            ContainerKind::Footnote => indent += 4,
            ContainerKind::List | ContainerKind::Quote => {}
        }
    }
    indent
}

/// Return the column where the text of the list item at `start` begins. A tab
/// moves to the next multiple of four.
fn item_indent(source: &str, start: usize) -> usize {
    let advance = |column: usize, ch: char| match ch {
        '\t' => column + 4 - column % 4,
        _ => column + 1,
    };
    // The parser may start an item at its indent, or at the newline before it
    // when the item follows a tab. Skip to the marker.
    let item = source[start..].trim_start_matches(['\n', ' ', '\t']);
    let marker = source.len() - item.len();
    let line = source[..marker].rfind('\n').map_or(0, |at| at + 1);
    let digits = item.bytes().take_while(u8::is_ascii_digit).count();
    let (before, rest) = source[line..].split_at(marker - line + digits + 1);
    let marker_end = before.chars().fold(0, advance);
    let text = rest.trim_start_matches([' ', '\t']);
    let column = rest[..rest.len() - text.len()]
        .chars()
        .fold(marker_end, advance);
    // Text more than four columns after the marker is a code block, and the item
    // then starts one column after the marker.
    if text.is_empty() || text.starts_with(['\r', '\n']) || column > marker_end + 4 {
        marker_end + 1
    } else {
        column
    }
}

/// Return the indent that keeps a comment about the block at `start` inside
/// the same list item.
fn list_indent(source: &str, start: usize) -> usize {
    container_indent(source, &containers_at(source, start))
}

/// Find where to insert a comment about the block at `start..end`, and how far
/// to indent it.
///
/// The comment normally goes right after the block. If the block is in a quote,
/// it goes after the quote, because putting it inside would split the quote.
///
/// A comment after an unclosed code fence would become part of the code. In that
/// case it goes after the list, quote or footnote that holds the fence. Returns
/// `None` if the fence is not inside any of those.
fn comment_position(source: &str, start: usize, end: usize) -> Option<(usize, usize)> {
    let containers = containers_at(source, start);
    source.get(..end)?;
    let top = containers.first().map_or(start, |(_, range)| range.start);
    let top = source.get(..top)?.rfind('\n').map_or(0, |at| at + 1);
    let in_quote = matches!(containers.last(), Some((ContainerKind::Quote, _)));
    let after_block = (!in_quote).then(|| {
        let indent = container_indent(source, &containers);
        (before_indent(source, end), indent)
    });
    let after_containers = containers
        .iter()
        .enumerate()
        .rev()
        .filter(|(_, (kind, _))| *kind != ContainerKind::Item)
        .map(|(depth, (_, range))| {
            let at = before_indent(source, range.end);
            let at = at - usize::from(source[..at].ends_with('\n'));
            (at, container_indent(source, &containers[..depth]))
        });
    after_block
        .into_iter()
        .chain(after_containers)
        .find(|(at, indent)| {
            let Some(before) = source.get(top..*at) else {
                return false;
            };
            let comment = indented(&comment_block(""), *indent, true);
            let start = before.len() + 2 + indent;
            annotation_spans(&format!("{before}\n\n{comment}"))
                .iter()
                .any(|span| span.start == start)
        })
}

/// `text` with `indent` spaces before every line that has text, the first
/// one only when `first` says so.
fn indented(text: &str, indent: usize, first: bool) -> String {
    if indent == 0 {
        return text.to_owned();
    }
    let pad = " ".repeat(indent);
    let mut out = String::with_capacity(text.len() + indent * 4);
    for (at, line) in text.split('\n').enumerate() {
        if at > 0 {
            out.push('\n');
        }
        if !line.is_empty() && (at > 0 || first) {
            out.push_str(&pad);
        }
        out.push_str(line);
    }
    out
}

fn check_annotation_range(
    source: &str,
    start: usize,
    end: usize,
) -> Result<(), Box<dyn std::error::Error>> {
    if start > end
        || end > source.len()
        || !source.is_char_boundary(start)
        || !source.is_char_boundary(end)
    {
        return Err("annotation source range is invalid".into());
    }
    Ok(())
}

// Pending-state helpers shared by every viewer. They take the [`FeedbackPage`]
// being viewed and a JSON value of the shape the page's pending buffer has.
use crate::transport::{FeedbackOutcome, FeedbackSignal, send_feedback, send_feedback_checked};
use std::error::Error;

pub fn has_feedback(request: &FeedbackPage) -> Result<bool, Box<dyn Error>> {
    Ok(saved_replies(request)?.has_feedback())
}

pub const DELIVERED_HASH: &str = "delivered_hash";

pub fn feedback_hash(replies: &AgentReplies) -> String {
    source_hash(&serde_json::to_vec(replies).unwrap_or_default())
}

pub fn delivered_hash(request: &FeedbackPage) -> Result<Option<String>, Box<dyn Error>> {
    Ok(page_meta(request)?
        .get(DELIVERED_HASH)
        .and_then(serde_json::Value::as_str)
        .map(str::to_owned))
}

pub fn feedback_changed(request: &FeedbackPage) -> Result<bool, Box<dyn Error>> {
    let saved = saved_replies(request)?;
    if !saved.has_feedback() {
        return Ok(false);
    }
    Ok(delivered_hash(request)?.as_deref() != Some(feedback_hash(&saved).as_str()))
}

pub fn record_delivered(request: &FeedbackPage) -> Result<(), Box<dyn Error>> {
    let saved = saved_replies(request)?;
    if !saved.has_feedback() {
        return Ok(());
    }
    let mut path = request.path.clone();
    path.set_extension("meta.json");
    let Ok(bytes) = fs::read(&path) else {
        return Ok(());
    };
    let mut meta: serde_json::Value = serde_json::from_slice(&bytes)?;
    let Some(object) = meta.as_object_mut() else {
        return Ok(());
    };
    object.insert(
        DELIVERED_HASH.into(),
        serde_json::Value::String(feedback_hash(&saved)),
    );
    write_atomic(&path, &serde_json::to_vec_pretty(&meta)?)?;
    Ok(())
}

/// Which route carried a delivery attempt to the agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeliveryVia {
    /// The agent's feedback listener accepted the prompt.
    Socket,
    /// The reply command succeeded (`codex queue`, the clipboard, or a
    /// configured command). Logs written before 0.1 call it `pane`.
    #[serde(alias = "pane")]
    Command,
    /// Neither route worked: the agent did not get the feedback.
    None,
}

/// One delivery attempt: the route that carried it, what the listener said,
/// and the error when it failed. Plain data, so a worker thread can send it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveryReport {
    pub via: DeliveryVia,
    /// `None` when the page names no feedback socket.
    pub socket_outcome: Option<FeedbackOutcome>,
    /// Why delivery failed, or a problem recording a delivery that worked.
    pub error: Option<String>,
    /// [`feedback_hash`] of the feedback this attempt sent.
    pub feedback_hash: String,
}

impl DeliveryReport {
    pub fn delivered(&self) -> bool {
        self.via != DeliveryVia::None
    }
}

/// The result of [`deliver_changed_checked`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CheckedDelivery {
    NoFeedback,
    Unchanged,
    Attempted(DeliveryReport),
}

/// Sends the page's changed feedback through its feedback socket, waiting up
/// to `wait` for the listener, then through the reply command when the socket
/// did not accept it. Records the delivery in the meta when it worked.
///
/// `Err` means nothing was attempted (the feedback could not be read, or the
/// page is a remote preview). Safe to call from a worker thread.
pub fn deliver_changed_checked(
    request: &FeedbackPage,
    title: &str,
    command: &str,
    wait: std::time::Duration,
) -> Result<CheckedDelivery, String> {
    let saved = saved_replies(request).map_err(|error| error.to_string())?;
    if !saved.has_feedback() {
        return Ok(CheckedDelivery::NoFeedback);
    }
    let hash = feedback_hash(&saved);
    let delivered = delivered_hash(request).map_err(|error| error.to_string())?;
    if delivered.as_deref() == Some(hash.as_str()) {
        return Ok(CheckedDelivery::Unchanged);
    }
    let message = compose_for_page(request, title, &saved).map_err(|error| error.to_string())?;
    let mut report = deliver_or_wake_checked(request, &message, command, wait)?;
    report.feedback_hash = hash;
    if !report.delivered() {
        return Ok(CheckedDelivery::Attempted(report));
    }
    if let Err(error) = record_delivered(request) {
        report.error = Some(format!(
            "delivered, but could not record the delivery: {error}"
        ));
    }
    Ok(CheckedDelivery::Attempted(report))
}

/// [`deliver_changed_checked`], then one line in the delivery log and
/// `last_delivery` in the meta for the attempt. Logging problems are printed,
/// never returned: they must not hide whether the agent got the feedback.
pub fn deliver_changed_logged(
    paths: &Paths,
    request: &FeedbackPage,
    title: &str,
    command: &str,
    wait: std::time::Duration,
) -> Result<CheckedDelivery, String> {
    let checked = deliver_changed_checked(request, title, command, wait)?;
    if let CheckedDelivery::Attempted(report) = &checked
        && let Err(error) = crate::delivery_log::record_attempt(paths, request, report)
    {
        eprintln!("limpid: could not log the delivery attempt: {error}");
    }
    Ok(checked)
}

/// The socket → reply command chain of [`deliver_or_wake_with`], reporting
/// each step instead of folding them into one error.
fn deliver_or_wake_checked(
    request: &FeedbackPage,
    message: &str,
    command: &str,
    wait: std::time::Duration,
) -> Result<DeliveryReport, String> {
    let meta = delivery_meta(request).map_err(|error| error.to_string())?;
    let socket_outcome = meta
        .get("feedback_sock")
        .and_then(serde_json::Value::as_str)
        .filter(|socket| !socket.is_empty())
        .map(|socket| {
            let signal = FeedbackSignal {
                page: request.path.clone(),
                message: wake_message(&request.path, message),
            };
            send_feedback_checked(Path::new(socket), &signal, wait)
        });
    if socket_outcome == Some(FeedbackOutcome::Accepted) {
        return Ok(DeliveryReport {
            via: DeliveryVia::Socket,
            socket_outcome,
            error: None,
            feedback_hash: String::new(),
        });
    }
    let pane_message = if meta.get("agent").and_then(serde_json::Value::as_str) == Some("codex") {
        wake_message(&request.path, message)
    } else {
        message.to_owned()
    };
    let Err(pane_error) = deliver_with_command(request, &pane_message, command) else {
        return Ok(DeliveryReport {
            via: DeliveryVia::Command,
            socket_outcome,
            error: None,
            feedback_hash: String::new(),
        });
    };
    let error = match socket_failure(socket_outcome.as_ref()) {
        Some(socket_error) => format!("agent socket: {socket_error}; reply command: {pane_error}"),
        None => format!("reply command: {pane_error}"),
    };
    Ok(DeliveryReport {
        via: DeliveryVia::None,
        socket_outcome,
        error: Some(error),
        feedback_hash: String::new(),
    })
}

fn socket_failure(outcome: Option<&FeedbackOutcome>) -> Option<&str> {
    match outcome? {
        FeedbackOutcome::Accepted => None,
        FeedbackOutcome::NotDelivered(reason)
        | FeedbackOutcome::Refused(reason)
        | FeedbackOutcome::Uncertain(reason) => Some(reason),
    }
}

/// Where a page's feedback is pushed after it is saved locally: the page was
/// opened from another machine, and that machine's launcher holds the route.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteTarget {
    pub save_sock: Option<PathBuf>,
    pub instance: String,
    pub page_id: String,
}

pub fn remote_target(request: &FeedbackPage) -> Result<Option<RemoteTarget>, Box<dyn Error>> {
    let meta = page_meta(request)?;
    let Some(remote) = meta.get("remote").filter(|remote| !remote.is_null()) else {
        return Ok(None);
    };
    let text = |key: &str| remote.get(key).and_then(serde_json::Value::as_str);
    let (Some(instance), Some(page_id)) = (text("instance"), text("page_id")) else {
        return Ok(None);
    };
    Ok(Some(RemoteTarget {
        save_sock: text("save_sock").map(PathBuf::from),
        instance: instance.to_owned(),
        page_id: page_id.to_owned(),
    }))
}

/// The feedback saved for the page: in-file annotations of a Markdown file,
/// else the page's sidecar.
pub fn saved_replies(request: &FeedbackPage) -> Result<AgentReplies, Box<dyn Error>> {
    if let Some(source) = &request.source {
        return read_file_feedback(source, &request.path);
    }
    read_annotations_file(&request.path)
}

/// In-file answers and comments plus the source-edit journal beside the page.
pub fn read_file_feedback(source: &Path, page: &Path) -> Result<AgentReplies, Box<dyn Error>> {
    let mut saved = from_file_annotations(&fs::read_to_string(source)?);
    saved.edits = AgentReplies::load(&sidecar_path(page))?.edits;
    Ok(saved)
}

pub fn compose_review(request: &FeedbackPage, title: &str) -> Result<String, Box<dyn Error>> {
    compose_for_page(request, title, &saved_replies(request)?)
}

/// Export saved feedback beside its source (or cached page). The file is
/// replaced atomically before the optional hook runs; hook failure retains it.
pub fn export_feedback(
    request: &FeedbackPage,
    title: &str,
    hook: &str,
) -> Result<PathBuf, Box<dyn Error>> {
    let saved = saved_replies(request)?;
    if !saved.has_feedback() {
        return Err("no feedback to export".into());
    }
    let base = request.source.as_ref().unwrap_or(&request.path);
    let message = format!(
        "{}\n\nOriginal file: {}\nApply this feedback to the original file. This feedback is complete; only read the original file if something is unclear.",
        compose_for_page(request, title, &saved)?,
        base.display(),
    );
    let mut name = base.as_os_str().to_os_string();
    name.push(".feedback.md");
    let path = PathBuf::from(name);
    write_atomic(&path, message.as_bytes())?;
    if !hook.trim().is_empty() {
        deliver_reply(hook, &message, "file", None, Some(base)).map_err(|error| {
            format!(
                "exported to {}, but export hook failed: {error}",
                path.display()
            )
        })?;
    }
    Ok(path)
}

/// Saved feedback for the clipboard: a Markdown link to the original file,
/// then the composed feedback. Nothing is written to disk and no hook runs.
pub fn copy_feedback_text(request: &FeedbackPage, title: &str) -> Result<String, Box<dyn Error>> {
    let saved = saved_replies(request)?;
    if !saved.has_feedback() {
        return Err("no feedback to copy".into());
    }
    copied_feedback(request, title, &saved)
}

/// `replies` composed as they are sent, led by a link to the original file.
/// An agent page's message already leads with a link to the response, so it
/// gets no second one.
fn copied_feedback(
    request: &FeedbackPage,
    title: &str,
    replies: &AgentReplies,
) -> Result<String, Box<dyn Error>> {
    let composed = compose_for_page(request, title, replies)?;
    // An agent page's message already leads with a link to the response.
    if is_agent_page(request)? {
        return Ok(composed);
    }
    let base = request.source.as_ref().unwrap_or(&request.path);
    Ok(format!("{}\n\n{composed}", file_link(base)))
}

fn is_agent_page(request: &FeedbackPage) -> Result<bool, Box<dyn Error>> {
    let meta = page_meta(request)?;
    let agent = meta
        .get("agent")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("file");
    Ok(agent != "file")
}

/// A Markdown link to `path`, its text the path itself, for the head of
/// copied text.
pub fn file_link(path: &Path) -> String {
    let text = path
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('[', "\\[")
        .replace(']', "\\]");
    format!("[{text}]({})", crate::page_meta::file_url(path))
}

pub fn replies_from_value(value: &serde_json::Value) -> Result<AgentReplies, Box<dyn Error>> {
    let mut replies = AgentReplies::default();
    if let Some(map) = value.get("replies").and_then(serde_json::Value::as_object) {
        for (field, text) in map {
            if !valid_question_id(field) {
                return Err("invalid question id".into());
            }
            if let Some(text) = text.as_str() {
                replies.replies.insert(field.clone(), text.to_owned());
            }
        }
    }
    if let Some(list) = value.get("comments").and_then(serde_json::Value::as_array) {
        for item in list {
            let (Some(src), Some(text)) = (
                item.get("src").and_then(serde_json::Value::as_str),
                item.get("text").and_then(serde_json::Value::as_str),
            ) else {
                continue;
            };
            let turn = item
                .get("turn")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let key = if turn.is_empty() {
                src.to_owned()
            } else {
                format!("{turn}:{src}")
            };
            replies.comments.insert(
                key,
                Comment {
                    text: text.to_owned(),
                    quote: item
                        .get("quote")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("")
                        .to_owned(),
                    start_line: item
                        .get("lineStart")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0) as usize,
                    end_line: item
                        .get("lineEnd")
                        .and_then(serde_json::Value::as_u64)
                        .unwrap_or(0) as usize,
                },
            );
        }
    }
    Ok(replies)
}

pub fn save_pending(
    request: &mut FeedbackPage,
    value: &serde_json::Value,
) -> Result<bool, Box<dyn Error>> {
    let replies = replies_from_value(value)?;
    let comments = value
        .get("comments")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    let deletions = value
        .get("deletions")
        .and_then(serde_json::Value::as_array)
        .cloned()
        .unwrap_or_default();
    if let (Some(source), Some(hash)) = (request.source.clone(), request.source_hash.clone()) {
        let mut edits = Vec::new();
        for (field, text) in &replies.replies {
            edits.push(FileEdit::Reply {
                field: field.clone(),
                text: text.clone(),
            });
        }
        for item in &comments {
            let Some(text) = item.get("text").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let key = item
                .get("key")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            if let Some(range) = key.strip_prefix("file:") {
                let (start, end) = parse_range(range)?;
                edits.push(FileEdit::CommentReplace {
                    start,
                    end,
                    text: text.to_owned(),
                });
                continue;
            }
            let Some(src) = item.get("src").and_then(serde_json::Value::as_str) else {
                continue;
            };
            let (start, byte_end) = src.split_once('-').ok_or("invalid source range")?;
            let start = start.parse::<usize>()?;
            let byte_end = byte_end.parse::<usize>()?;
            edits.push(FileEdit::Comment {
                start,
                byte_end,
                text: text.to_owned(),
            });
        }
        for key in &deletions {
            let Some(range) = key.as_str().and_then(|key| key.strip_prefix("file:")) else {
                continue;
            };
            let (start, end) = parse_range(range)?;
            edits.push(FileEdit::CommentDelete { start, end });
        }
        let revision = FileRevision::open_checked(&source, &hash)?;
        revision.apply(&edits)?;
        request.source_hash = Some(source_hash(&fs::read(&source)?));
        Ok(true)
    } else {
        let mut saved = read_annotations_file(&request.path)?;
        for (field, text) in replies.replies {
            saved.replies.insert(field, text);
        }
        for (key, comment) in replies.comments {
            saved.comments.insert(key, comment);
        }
        for key in &deletions {
            if let Some(key) = key.as_str() {
                saved.comments.remove(key);
            }
        }
        write_annotations_file(&request.path, &saved)?;
        Ok(false)
    }
}

pub fn parse_range(range: &str) -> Result<(usize, usize), Box<dyn Error>> {
    let (start, end) = range.split_once('-').ok_or("invalid source range")?;
    Ok((start.parse()?, end.parse()?))
}

pub fn deliver_or_wake(
    paths: &Paths,
    request: &FeedbackPage,
    message: &str,
) -> Result<(), Box<dyn Error>> {
    let settings = load_settings(paths)?;
    deliver_or_wake_with(request, message, &settings.reply.command)
}

fn load_settings(paths: &Paths) -> Result<crate::settings::Settings, Box<dyn Error>> {
    match paths.config_dir() {
        Some(dir) => crate::settings::Settings::load_from(&dir),
        None => Ok(crate::settings::Settings::default()),
    }
}

/// A page imported over the bridge is a read-only preview until the return
/// path exists; it must never reach a local reply command, clipboard or
/// listener.
fn delivery_meta(request: &FeedbackPage) -> Result<serde_json::Value, Box<dyn Error>> {
    let meta = page_meta(request)?;
    if meta.get("remote").is_some_and(|remote| !remote.is_null()) {
        return Err("remote page preview: submission is unavailable".into());
    }
    Ok(meta)
}

pub fn deliver_or_wake_with(
    request: &FeedbackPage,
    message: &str,
    command: &str,
) -> Result<(), Box<dyn Error>> {
    let meta = delivery_meta(request)?;
    if let Some(socket) = meta
        .get("feedback_sock")
        .and_then(serde_json::Value::as_str)
        .filter(|socket| !socket.is_empty())
    {
        let signal = FeedbackSignal {
            page: request.path.clone(),
            message: wake_message(&request.path, message),
        };
        if let Ok(true) = send_feedback(Path::new(socket), &signal) {
            return Ok(());
        }
    }
    if meta.get("agent").and_then(serde_json::Value::as_str) == Some("codex") {
        return deliver_with_command(request, &wake_message(&request.path, message), command);
    }
    deliver_with_command(request, message, command)
}

pub fn deliver(paths: &Paths, request: &FeedbackPage, message: &str) -> Result<(), Box<dyn Error>> {
    let settings = load_settings(paths)?;
    deliver_with_command(request, message, &settings.reply.command)
}

pub fn deliver_with_command(
    request: &FeedbackPage,
    message: &str,
    command: &str,
) -> Result<(), Box<dyn Error>> {
    let meta = delivery_meta(request)?;
    let source = request.source.clone().or_else(|| {
        meta.get("source")
            .and_then(serde_json::Value::as_str)
            .map(std::path::PathBuf::from)
    });
    deliver_reply(
        command,
        message,
        meta.get("agent")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("file"),
        meta.get("session_id").and_then(serde_json::Value::as_str),
        source.as_deref(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        doc::{self, Block, BlockKind, Doc, Mode},
        settings::Settings,
    };

    limpid_testkit::stub!();

    #[test]
    fn should_percent_encode_spaces_brackets_and_unicode_when_building_a_file_url() {
        assert_eq!(
            crate::page_meta::file_url(Path::new("/a/b-c_d.e~f.md")),
            "file:///a/b-c_d.e~f.md"
        );
        assert_eq!(
            crate::page_meta::file_url(Path::new("/my notes/[draft] (1).md")),
            "file:///my%20notes/%5Bdraft%5D%20%281%29.md"
        );
        assert_eq!(
            crate::page_meta::file_url(Path::new("/café.md")),
            "file:///caf%C3%A9.md"
        );
    }

    #[test]
    fn should_escape_brackets_in_the_link_text_when_linking_a_file() {
        assert_eq!(
            file_link(Path::new("/a/[draft].md")),
            "[/a/\\[draft\\].md](file:///a/%5Bdraft%5D.md)"
        );
    }

    #[test]
    fn block_replacement_checks_utf8_ranges_and_rejects_a_changed_revision() {
        let dir =
            std::env::temp_dir().join(format!("limpid-block-revision-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("document.md");
        fs::write(&path, "before\n\ncafé\n\nafter\n").unwrap();
        let revision = FileRevision::open(&path).unwrap();
        assert!(
            revision.replace_range(8..12, "bad").is_err(),
            "range splits é"
        );
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "before\n\ncafé\n\nafter\n"
        );
        assert_eq!(
            revision.replace_range(8..13, "better").unwrap(),
            "before\n\nbetter\n\nafter\n"
        );
        assert!(revision.replace_range(8..13, "stale").is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "before\n\nbetter\n\nafter\n"
        );
        fs::remove_file(path).unwrap();
        fs::remove_dir(dir).unwrap();
    }

    #[test]
    fn file_replies_are_atomic_escaped_and_refuse_stale_content() {
        let path = std::env::temp_dir().join(format!("limpid-replies-{}.md", std::process::id()));
        fs::write(&path, "## Questions\n\n1. Pick?\n").unwrap();
        let revision =
            FileRevision::open_checked(&path, &source_hash(&fs::read(&path).unwrap())).unwrap();
        for field in ["q", "q0", "q01", "q-1", "q184467440737095516160"] {
            assert!(
                revision
                    .insert_after(0, FileAnnotation::Reply { field, text: "bad" })
                    .unwrap_err()
                    .to_string()
                    .contains("invalid question id")
            );
        }
        revision
            .insert_after(
                revision.source.len(),
                FileAnnotation::Reply {
                    field: "q1",
                    text: "A --> B",
                },
            )
            .unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("<!-- limpid reply q1\nA --&gt; B\n-->"));
        assert!(
            revision
                .insert_after(0, FileAnnotation::Comment { text: "late" })
                .unwrap_err()
                .to_string()
                .contains("changed")
        );
        assert!(FileRevision::open_checked(&path, &source_hash(b"different")).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn applies_a_batch_of_replies_and_comments_in_one_pass() {
        let path = std::env::temp_dir().join(format!(
            "limpid-batch-{}-{:?}.md",
            std::process::id(),
            std::thread::current().id()
        ));
        let source = "## Questions\n\n1. Pick?\n   - SQLite\n   - Postgres\n\nTail.\n";
        fs::write(&path, source).unwrap();
        let revision = FileRevision::open(&path).unwrap();
        let pick = source.find("SQLite").unwrap() + "SQLite".len();
        let tail = source.find("Tail.").unwrap();
        revision
            .apply(&[
                FileEdit::Reply {
                    field: "q1".into(),
                    text: "SQLite".into(),
                },
                FileEdit::Comment {
                    start: 0,
                    byte_end: pick,
                    text: "why sqlite".into(),
                },
                FileEdit::Comment {
                    start: tail,
                    byte_end: tail,
                    text: "and the tail".into(),
                },
            ])
            .unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        let parsed = from_file_annotations(&saved);
        assert_eq!(parsed.replies["q1"], "SQLite");
        assert_eq!(parsed.comments.len(), 2);
        assert!(parsed.comments.values().any(|c| c.text == "why sqlite"));
        assert!(parsed.comments.values().any(|c| c.text == "and the tail"));
        fs::write(
            &path,
            "## Questions\n\n1. Pick?\n\n<!-- limpid reply q1\nOld\n-->\n",
        )
        .unwrap();
        let revision = FileRevision::open(&path).unwrap();
        revision
            .apply(&[
                FileEdit::Reply {
                    field: "q1".into(),
                    text: "New".into(),
                },
                FileEdit::Comment {
                    start: 0,
                    byte_end: 0,
                    text: "early".into(),
                },
            ])
            .unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(saved.matches("<!-- limpid reply q1").count(), 1);
        assert_eq!(from_file_annotations(&saved).replies["q1"], "New");
        assert!(revision.apply(&[]).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn indents_a_new_comment_when_it_is_about_a_list_item() {
        let path = std::env::temp_dir().join(format!(
            "limpid-indent-comment-{}-{:?}.md",
            std::process::id(),
            std::thread::current().id()
        ));
        let source = "- one\n- two\n- three\n";
        fs::write(&path, source).unwrap();
        let revision = FileRevision::open(&path).unwrap();
        let start = source.find("two").unwrap();
        revision
            .apply(&[FileEdit::Comment {
                start,
                byte_end: start + 3,
                text: "first\n\nsecond".into(),
            }])
            .unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(
            saved,
            "- one\n- two\n\n  <!-- limpid comment\n  first\n\n  second\n  -->\n\n- three\n"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn puts_a_comment_after_the_quote_when_it_is_about_a_block_in_one() {
        for (source, expected) in [
            (
                "> a\n>\n> ```\n> x\n> ```\n>\n> b\n\nafter\n",
                "> a\n>\n> ```\n> x\n> ```\n>\n> b\n\n<!-- limpid comment\nnote\n-->\n\n\nafter\n",
            ),
            (
                "- > ```\n  > x\n  > ```\n  > b\n- two\n",
                "- > ```\n  > x\n  > ```\n  > b\n\n  <!-- limpid comment\n  note\n  -->\n\n- two\n",
            ),
        ] {
            let path = std::env::temp_dir().join(format!(
                "limpid-quote-comment-{}-{:?}.md",
                std::process::id(),
                std::thread::current().id()
            ));
            fs::write(&path, source).unwrap();
            let revision = FileRevision::open(&path).unwrap();
            revision
                .apply(&[FileEdit::Comment {
                    start: source.find("```").unwrap(),
                    byte_end: source.rfind("```").unwrap() + 3,
                    text: "note".into(),
                }])
                .unwrap();
            assert_eq!(fs::read_to_string(&path).unwrap(), expected);
            fs::remove_file(path).unwrap();
        }
    }

    #[test]
    fn keeps_the_indent_when_a_comment_inside_a_list_item_is_replaced() {
        let path = std::env::temp_dir().join(format!(
            "limpid-indent-replace-{}-{:?}.md",
            std::process::id(),
            std::thread::current().id()
        ));
        let source = "1. one\n\n   <!-- limpid comment\n   old\n   -->\n2. two\n";
        fs::write(&path, source).unwrap();
        let revision = FileRevision::open(&path).unwrap();
        let start = source.find("<!--").unwrap();
        let end = source.find("-->").unwrap() + 4;
        revision
            .apply(&[FileEdit::CommentReplace {
                start,
                end,
                text: "new\nlines".into(),
            }])
            .unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(
            saved,
            "1. one\n\n   <!-- limpid comment\n   new\n   lines\n   -->\n2. two\n"
        );
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn does_not_indent_a_comment_when_the_block_starts_at_the_left_margin() {
        assert_eq!(list_indent("para\n\nnext\n", 6), 0);
        assert_eq!(list_indent("> quoted\n", 2), 0);
        assert_eq!(list_indent("- [ ] task\n", 6), 2);
        assert_eq!(list_indent("  - [x] task\n", 8), 4);
        assert_eq!(list_indent("short", 99), 0);
    }

    /// Return the blocks without source ranges and without saved comments.
    fn structure(blocks: &[Block]) -> Vec<Block> {
        blocks
            .iter()
            .filter(|block| !matches!(block.kind, BlockKind::Annotation { .. }))
            .cloned()
            .map(|mut block| {
                block.src = 0..0;
                match &mut block.kind {
                    BlockKind::Quote { blocks, .. } | BlockKind::FootnoteDef { blocks, .. } => {
                        *blocks = structure(blocks);
                    }
                    BlockKind::List { items, .. } => {
                        for item in items {
                            item.blocks = structure(&item.blocks);
                        }
                    }
                    _ => {}
                }
                block
            })
            .collect()
    }

    /// List every block that can have a comment. Each comes with the start of the
    /// block that the comment should follow: the block itself, or the quote it is in.
    fn comment_targets(
        blocks: &[Block],
        quote: Option<usize>,
        out: &mut Vec<(Range<usize>, usize)>,
    ) {
        for block in blocks {
            out.push((block.src.clone(), quote.unwrap_or(block.src.start)));
            match &block.kind {
                BlockKind::Quote { blocks, .. } => {
                    comment_targets(blocks, quote.or(Some(block.src.start)), out);
                }
                BlockKind::FootnoteDef { blocks, .. } => comment_targets(blocks, quote, out),
                BlockKind::List { items, .. } => {
                    for item in items {
                        comment_targets(&item.blocks, quote, out);
                        // A list item's focus range runs from its first block to its last.
                        if let (Some(first), Some(last)) = (item.blocks.first(), item.blocks.last())
                        {
                            let after = quote.unwrap_or(last.src.start);
                            out.push((first.src.start..last.src.end, after));
                        }
                    }
                }
                _ => {}
            }
        }
    }

    /// Return the text of every comment, and the start of the block before it.
    fn comments_in(blocks: &[Block], out: &mut Vec<(String, usize)>) {
        for block in blocks {
            match &block.kind {
                BlockKind::Annotation { target, text, .. } => {
                    out.push((text.clone(), target.start));
                }
                BlockKind::Quote { blocks, .. } | BlockKind::FootnoteDef { blocks, .. } => {
                    comments_in(blocks, out);
                }
                BlockKind::List { items, .. } => {
                    for item in items {
                        comments_in(&item.blocks, out);
                    }
                }
                _ => {}
            }
        }
    }

    fn parse_file(source: &str) -> Doc {
        doc::parse(source, Mode::File, &Settings::default())
    }

    fn apply_to(source: &str, edit: FileEdit) -> Result<String, String> {
        let dir = scratch_dir("placement");
        let path = dir.join("page.md");
        fs::write(&path, source).unwrap();
        let result = FileRevision::open(&path)
            .unwrap()
            .apply(&[edit])
            .map_err(|error| error.to_string());
        let saved = fs::read_to_string(&path).unwrap();
        fs::remove_dir_all(dir).unwrap();
        result.map(|()| saved)
    }

    /// Save, edit and delete a comment on the block at `target`. Returns an error
    /// message if any step goes wrong. `after` is the start of the block that the
    /// comment should follow.
    fn round_trip(source: &str, target: &Range<usize>, after: usize) -> Result<(), String> {
        let before = structure(&parse_file(source).blocks);
        let user_lines = |text: &str| {
            text.lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        };
        let check = |saved: &str, text: &str| {
            let doc = parse_file(saved);
            let mut comments = Vec::new();
            comments_in(&doc.blocks, &mut comments);
            if comments != [(text.to_owned(), after)] {
                return Err(format!("comments {comments:?} in {saved:?}"));
            }
            if structure(&doc.blocks) != before {
                return Err(format!("blocks changed in {saved:?}"));
            }
            let sent = from_file_annotations(saved);
            if !sent.comments.values().map(|c| &c.text).eq([text]) {
                return Err(format!("sent {:?} from {saved:?}", sent.comments));
            }
            Ok(annotation_spans(saved).remove(0))
        };
        let first = "first\n\n    indented --> \n\ttabbed";
        let saved = apply_to(
            source,
            FileEdit::Comment {
                start: target.start,
                byte_end: target.end,
                text: first.into(),
            },
        )?;
        let span = check(&saved, first)?;
        let second = "second\n\nlonger\nnote";
        let saved = apply_to(
            &saved,
            FileEdit::CommentReplace {
                start: span.start,
                end: span.end,
                text: second.into(),
            },
        )?;
        let span = check(&saved, second)?;
        let deleted = apply_to(
            &saved,
            FileEdit::CommentDelete {
                start: span.start,
                end: span.end,
            },
        )?;
        if structure(&parse_file(&deleted).blocks) != before {
            return Err(format!("blocks changed by deleting: {deleted:?}"));
        }
        if user_lines(&deleted) != user_lines(source) {
            return Err(format!("user text changed: {deleted:?}"));
        }
        Ok(())
    }

    #[test]
    fn should_keep_the_structure_when_a_comment_on_any_block_is_saved_edited_and_deleted() {
        let shapes = [
            // Code marked by indentation.
            "para\n\n    code\n\n    more\n\nafter\n",
            "    code\nafter\n",
            "\tcode\n\nafter\n",
            "- one\n\n      code\n\n  after\n- two\n",
            "- one\n\n      code\n- two\n",
            "-     code\n- two\n",
            "1. one\n\n       code\n2. two\n",
            "-\tone\n\n\t\tcode\n-\ttwo\n",
            "- one\n\n\t\tcode\n- two\n",
            // Tabs.
            "-\tone\n\n\t```\n\tx\n\t```\n-\ttwo\n",
            "- one\n\n\t```\n\tx\n\t```\n- two\n",
            "- one\n\t- two\n\n\t\t```\n\t\tx\n\t\t```\n\t- three\n- four\n",
            "- é\n\t- é\n\t\t- é\n1.   é\n\t\t- é\n",
            "-\tone\n\t-\ttwo\n\n\t\tpara\n\t-\tthree\n-\tfour\n",
            "-\tone\n\n    ```\n    x\n    ```\n-\ttwo\n",
            "- one\n\n  \t```\n  \tx\n  \t```\n- two\n",
            " -\tone\n\n \tpara\n -\ttwo\n",
            "1.\tone\n\n\t```\n\tx\n\t```\n2.\ttwo\n",
            "1.\tone\n\t1.\tinner\n\n\t\t```\n\t\tx\n\t\t```\n2.\ttwo\n",
            // Markers.
            "9. nine\n10. ten\n\n    ```\n    x\n    ```\n11. eleven\n",
            "100) one\n\n     ```\n     x\n     ```\n101) two\n",
            "-   one\n\n    ```\n    x\n    ```\n-   two\n",
            "+ one\n* two\n\n  para\n",
            "-\n  one\n- two\n",
            "-\n  ```\n  x\n  ```\n- two\n",
            "- ```\n  x\n  ```\n- two\n",
            "- - one\n  - two\n- three\n",
            "-\t- one\n\t- two\n- three\n",
            "1. - one\n\n     para\n   - two\n2. three\n",
            // Tasks.
            "- [ ] one\n\n  ```\n  x\n  ```\n- [x] two\n",
            "-\t[ ] one\n\n\t```\n\tx\n\t```\n-\t[x] two\n",
            "- [ ] one\n  ===\n- [x] two\n",
            "- [ ] one\n\t- [X] two\n\n\t\tpara\n",
            // Several blocks in one item, and lists beside other blocks.
            "- one\n\n  two\n- three\n",
            "- one\n  - two\n    - three\n  - four\n- five\n\nafter\n",
            "- a\n\n  | h |\n  |---|\n  | c |\n- b\n",
            "- a > b\n- c\n",
            "# Head\n- one\n- two\n# Next\n",
            "---\ntitle: x\n---\n\n- one\n\n  para\n",
            // Quotes.
            "> a\n>\n>     code\n>\n> b\n\nafter\n",
            "> -\tone\n>\n> \t```\n> \tx\n> \t```\n> - two\n\nafter\n",
            "> ```\n> x\n> ```\n> b\nlazy\n\nafter\n",
            "-\t> ```\n\t> x\n\t> ```\n\t> b\n-\ttwo\n",
            "- > a\n  >\n  > > deep\n  >\n  > b\n\n  after\n- two\n",
            // Footnotes.
            "See[^1].\n\n[^1]: note\n\n    - one\n\n      para\n\n    more\n\nafter\n",
            // Unclosed fences that end where the list item or quote ends.
            "> ```\n> x\n\nafter\n",
        ];
        let mut failures = Vec::new();
        for shape in shapes {
            for source in [
                shape.to_owned(),
                shape.replace('\n', "\r\n"),
                shape.trim_end().to_owned(),
            ] {
                let mut targets = Vec::new();
                comment_targets(&parse_file(&source).blocks, None, &mut targets);
                assert!(!targets.is_empty(), "{source:?}");
                for (target, after) in targets {
                    if let Err(error) = round_trip(&source, &target, after) {
                        failures.push(format!("{source:?} at {target:?}: {error}"));
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} failed:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[test]
    fn should_put_the_comment_after_the_list_when_a_fence_in_an_item_has_no_end() {
        let source = "- one\n- ```\n  x\n- three\n\nafter\n";
        let start = source.find("```").unwrap();
        round_trip(source, &(start..start + 7), 0).unwrap();
    }

    #[test]
    fn should_refuse_the_comment_when_a_fence_has_no_end() {
        let source = "para\n\n```\nx\n";
        let error = round_trip(source, &(6..source.len()), 6).unwrap_err();
        assert!(error.contains("no end"), "{error}");
    }

    #[test]
    fn should_send_the_comment_without_its_indent_when_it_is_in_a_list_item() {
        for source in [
            "- one\n\n  <!-- limpid comment\n  a\n\n    b\n  -->\n- two\n",
            "- one\r\n\r\n  <!-- limpid comment\r\n  a\r\n\r\n    b\r\n  -->\r\n- two\r\n",
        ] {
            let saved = from_file_annotations(source);
            let texts: Vec<_> = saved.comments.values().map(|c| c.text.as_str()).collect();
            assert_eq!(texts, ["a\n\n  b"]);
        }
    }

    #[test]
    fn edits_and_deletes_a_file_comment_by_annotation_range() {
        let path = std::env::temp_dir().join(format!(
            "limpid-edit-comment-{}-{:?}.md",
            std::process::id(),
            std::thread::current().id()
        ));
        let source = "## Heading\n\nBody.\n\n<!-- limpid comment\nFirst note\n-->\n";
        fs::write(&path, source).unwrap();
        let start = source.find("<!-- limpid comment").unwrap();
        let end = source[start..].find("-->").unwrap() + start + "-->".len();
        let revision = FileRevision::open(&path).unwrap();
        revision
            .apply(&[FileEdit::CommentReplace {
                start,
                end,
                text: "Edited note".into(),
            }])
            .unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(saved.matches("<!-- limpid comment").count(), 1);
        assert_eq!(
            from_file_annotations(&saved)
                .comments
                .values()
                .next()
                .unwrap()
                .text,
            "Edited note"
        );

        let start = saved.find("<!-- limpid comment").unwrap();
        let end = saved[start..].find("-->").unwrap() + start + "-->".len();
        let revision = FileRevision::open(&path).unwrap();
        revision
            .apply(&[FileEdit::CommentDelete { start, end }])
            .unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(!saved.contains("limpid comment"));
        assert!(from_file_annotations(&saved).comments.is_empty());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn editing_a_file_reply_replaces_its_annotation() {
        let path =
            std::env::temp_dir().join(format!("limpid-edit-reply-{}.md", std::process::id()));
        fs::write(&path, "## Questions\n\n1. Pick?\n").unwrap();
        let first = FileRevision::open(&path).unwrap();
        first
            .upsert_reply(first.source.len(), "q1", "SQLite")
            .unwrap();
        let next = FileRevision::open(&path).unwrap();
        next.upsert_reply(0, "q1", "Postgres --> SQLite").unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(saved.matches("<!-- limpid reply q1").count(), 1);
        assert_eq!(
            from_file_annotations(&saved).replies["q1"],
            "Postgres --> SQLite"
        );
        assert!(first.upsert_reply(0, "q1", "stale").is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn editing_a_legacy_file_with_duplicate_replies_keeps_one_answer() {
        let path =
            std::env::temp_dir().join(format!("limpid-duplicate-reply-{}.md", std::process::id()));
        fs::write(
            &path,
            "## Questions\n\n1. Pick?\n\n<!-- limpid reply q1\nFirst\n-->\n\n<!-- limpid reply q1\nSecond\n-->\n",
        )
        .unwrap();
        FileRevision::open(&path)
            .unwrap()
            .upsert_reply(0, "q1", "Final")
            .unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert_eq!(saved.matches("<!-- limpid reply q1").count(), 1);
        assert_eq!(from_file_annotations(&saved).replies["q1"], "Final");
        fs::remove_file(path).unwrap();
    }

    fn compose_handoff(page: &Path) -> FeedbackPage {
        FeedbackPage {
            path: page.to_path_buf(),
            source: None,
            source_hash: None,
        }
    }

    fn one_reply() -> AgentReplies {
        let mut replies = AgentReplies::default();
        replies.replies.insert("q1".into(), "SQLite".into());
        replies
    }

    #[test]
    fn should_lead_copied_feedback_with_one_link_when_the_page_is_an_agent_page() {
        let directory = scratch_dir("copy-agent-link");
        let page = directory.join("claude-cd34.md");
        fs::write(&page, "# Answer\n").unwrap();
        fs::write(
            page.with_extension("meta.json"),
            r#"{"agent":"claude","turn_spec":"1","turn_ordinal":4,"session_id":"s"}"#,
        )
        .unwrap();
        let text = copied_feedback(&compose_handoff(&page), "Plan", &one_reply()).unwrap();
        assert_eq!(text.matches("file://").count(), 1, "{text}");
        assert!(text.starts_with("[turn 1 · response #4"), "{text}");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn should_not_add_a_link_when_the_page_is_a_plain_file() {
        let directory = scratch_dir("compose-file");
        let page = directory.join("notes.md");
        fs::write(&page, "# Notes\n").unwrap();
        let message = compose_for_page(&compose_handoff(&page), "Notes", &one_reply()).unwrap();
        assert_eq!(message, "re: Notes (file, file)\nq1: SQLite");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn reads_saved_annotations_for_review() {
        let source = "Use the pool.\n\n<!-- limpid comment\nA --&gt; B\n-->\n\n<!-- limpid reply q1\nSQLite --&gt; Postgres\n-->\n";
        let saved = from_file_annotations(source);
        assert_eq!(saved.replies["q1"], "SQLite --> Postgres");
        assert_eq!(
            saved.comments.values().next().unwrap().quote,
            "Use the pool."
        );
    }

    #[test]
    fn repeated_file_annotations_keep_the_source_quote() {
        let source = "Use the pool.\n\n<!-- limpid comment\nFirst note\n-->\n\n<!-- limpid reply q1\nSQLite\n-->\n\n<!-- limpid comment\nSecond note\n-->\n";
        let saved = from_file_annotations(source);
        assert_eq!(saved.comments.len(), 2);
        for comment in saved.comments.values() {
            assert_eq!(comment.quote, "Use the pool.");
            assert_eq!(comment.start_line, 1);
        }
    }

    #[test]
    fn reply_markers_in_code_examples_are_not_saved_annotations() {
        let path =
            std::env::temp_dir().join(format!("limpid-reply-example-{}.md", std::process::id()));
        let source = "```markdown\n<!-- limpid reply q1\nExample only\n-->\n```\n\n## Questions\n\n1. Pick?\n";
        fs::write(&path, source).unwrap();
        assert!(from_file_annotations(source).replies.is_empty());
        let revision = FileRevision::open(&path).unwrap();
        revision
            .upsert_reply(source.len(), "q1", "Actual answer")
            .unwrap();
        let saved = fs::read_to_string(&path).unwrap();
        assert!(saved.contains("<!-- limpid reply q1\nExample only\n-->"));
        assert_eq!(from_file_annotations(&saved).replies["q1"], "Actual answer");
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn reply_does_not_wait_for_background_stderr_to_close() {
        let start = std::time::Instant::now();
        deliver_reply(
            &stub("drain;linger=5;exit=0").shell_line(),
            "reply",
            "pi",
            None,
            None,
        )
        .unwrap();
        assert!(start.elapsed() < std::time::Duration::from_secs(2));
    }

    #[test]
    fn reply_errors_preserve_non_utf8_stderr() {
        let error = deliver_reply(
            // "bad \xff error"
            &stub("drain;errhex=62616420ff206572726f72;exit=7").shell_line(),
            "reply",
            "pi",
            None,
            None,
        )
        .unwrap_err();
        let message = error.to_string();
        assert!(message.contains("7"));
        assert!(message.contains("bad \u{fffd} error"), "{message}");
    }

    #[test]
    fn should_put_its_own_directory_first_on_path_when_running_the_reply_command() {
        let dir = std::env::temp_dir().join(format!("limpid-send-path-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let seen = dir.join("path");
        let command = stub(&format!("drain;env={}|PATH", seen.display())).shell_line();
        deliver_reply(&command, "reply", "pi", None, None).unwrap();
        let own = std::env::current_exe().unwrap();
        let own = own.parent().unwrap();
        let path = fs::read_to_string(&seen).unwrap();
        let mut entries = std::env::split_paths(&path);
        assert_eq!(entries.next().as_deref(), Some(own), "{path}");
        // What was on PATH before is still there, after it.
        let inherited = std::env::var_os("PATH").unwrap_or_default();
        assert_eq!(
            entries.collect::<Vec<_>>(),
            std::env::split_paths(&inherited).collect::<Vec<_>>()
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn stderr_guard_removes_private_file_on_early_return() {
        use std::os::unix::fs::PermissionsExt;
        let mut path = PathBuf::new();
        let result = (|| -> std::io::Result<()> {
            let errors = ReplyStderr::new()?;
            path = errors.path.clone();
            assert_eq!(fs::metadata(&path)?.permissions().mode() & 0o777, 0o600);
            Err(std::io::Error::other("early exit"))
        })();
        assert!(result.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn fake_reply_command_receives_message_and_context() {
        let dir = std::env::temp_dir().join(format!("limpid-send-test-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let message_path = dir.join("message");
        let context_path = dir.join("context");
        let command = stub(&format!(
            "cat={};env={}|LIMPID_AGENT|LIMPID_SESSION|LIMPID_SOURCE",
            message_path.display(),
            context_path.display()
        ))
        .shell_line();
        deliver_reply(
            &command,
            "q1: SQLite",
            "pi",
            Some("session-42"),
            Some(Path::new("/tmp/turn.jsonl")),
        )
        .unwrap();
        assert_eq!(fs::read_to_string(&message_path).unwrap(), "q1: SQLite");
        assert_eq!(
            fs::read_to_string(&context_path).unwrap(),
            "pi\nsession-42\n/tmp/turn.jsonl"
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn should_save_and_send_feedback_when_given_only_the_page_it_is_for() {
        let directory = std::env::temp_dir().join(format!(
            "limpid-core-replies-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let page = directory.join("agent.md");
        let meta = directory.join("agent.meta.json");
        let delivered = directory.join("delivered.txt");
        let context = directory.join("context.txt");
        let source = directory.join("transcript.jsonl");
        fs::write(&page, "# Answer\n").unwrap();
        fs::write(
            &meta,
            serde_json::to_vec(&serde_json::json!({
                "agent": "codex",
                "session_id": "session-1",
                "turn_spec": "0",
                "source": source,
            }))
            .unwrap(),
        )
        .unwrap();
        let mut request = FeedbackPage {
            path: page.clone(),
            source: None,
            source_hash: None,
        };

        let value = serde_json::json!({
            "replies": {"q1": "Use SQLite"},
            "comments": [{
                "src": "30-40", "turn": "t0", "quote": "quoted", "text": "Check size",
                "lineStart": 3, "lineEnd": 4,
            }],
        });
        assert!(!save_pending(&mut request, &value).unwrap());
        let stored = read_annotations_file(&page).unwrap();
        assert_eq!(stored.replies["q1"], "Use SQLite");
        assert_eq!(stored.comments["t0:30-40"].text, "Check size");
        let review = compose_review(&request, "Design decision").unwrap();
        assert!(review.contains("Use SQLite"));
        assert!(review.contains("Check size"));
        let command = stub(&format!(
            "cat={};env={}|LIMPID_AGENT|LIMPID_SESSION|LIMPID_SOURCE",
            delivered.display(),
            context.display()
        ))
        .shell_line();
        deliver_with_command(&request, &review, &command).unwrap();
        assert_eq!(fs::read_to_string(&delivered).unwrap(), review);
        assert_eq!(
            fs::read_to_string(&context)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            vec!["codex", "session-1", source.to_str().unwrap()]
        );

        fs::remove_file(context).unwrap();
        fs::remove_file(delivered).unwrap();
        fs::remove_file(meta).unwrap();
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn deliver_or_wake_prefers_the_socket_then_falls_back() {
        use std::{
            io::Write,
            sync::{Arc, Mutex},
        };
        let directory = std::env::temp_dir().join(format!(
            "limpid-core-wake-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let page = directory.join("agent.md");
        fs::write(&page, "# Answer\n").unwrap();
        let meta = directory.join("agent.meta.json");
        let delivered = directory.join("delivered.txt");
        let command = stub(&format!("cat={}", delivered.display())).shell_line();
        let request = FeedbackPage {
            path: page.clone(),
            source: None,
            source_hash: None,
        };

        let socket = directory.join("wake.sock");
        let listener = limpid_platform::ipc::bind(&socket).unwrap();
        let captured = Arc::new(Mutex::new(String::new()));
        let captured_server = captured.clone();
        let server = std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap();
            let line = limpid_testkit::read_line(&mut stream);
            *captured_server.lock().unwrap() = line;
            stream.write_all(b"{\"ok\":true}\n").unwrap();
        });
        fs::write(
            &meta,
            serde_json::to_vec(&serde_json::json!({
                "agent": "pi", "session_id": "s", "turn_spec": "0",
                "source": null, "feedback_sock": socket,
            }))
            .unwrap(),
        )
        .unwrap();
        deliver_or_wake_with(&request, "q1: yes", &command).unwrap();
        server.join().unwrap();
        let frame: serde_json::Value =
            serde_json::from_str(captured.lock().unwrap().trim()).unwrap();
        assert_eq!(frame["page"], page.to_str().unwrap());
        let message = frame["message"].as_str().unwrap();
        assert!(message.contains(&format!("limpid-core feedback {}", page.display())));
        assert!(message.contains("This feedback is complete"));
        assert!(!delivered.exists());

        fs::write(
            &meta,
            serde_json::to_vec(&serde_json::json!({
                "agent": "pi", "session_id": "s", "turn_spec": "0",
                "source": null, "feedback_sock": directory.join("missing.sock"),
            }))
            .unwrap(),
        )
        .unwrap();
        deliver_or_wake_with(&request, "q1: yes", &command).unwrap();
        assert_eq!(fs::read_to_string(&delivered).unwrap(), "q1: yes");
        fs::remove_dir_all(directory).unwrap();
    }

    /// An agent page as the native viewer opens it: `agent.md` beside its
    /// meta and a replies sidecar holding one answer.
    struct DeliveryFixture {
        directory: PathBuf,
        request: FeedbackPage,
        delivered: PathBuf,
    }

    impl DeliveryFixture {
        fn new(name: &str) -> Self {
            let directory = limpid_testkit::socket_root().join(format!(
                "limpid-delivery-{name}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ));
            let _ = fs::remove_dir_all(&directory);
            fs::create_dir_all(&directory).unwrap();
            let page = directory.join("agent.md");
            fs::write(&page, "# Answer\n").unwrap();
            fs::write(
                directory.join("agent.meta.json"),
                serde_json::to_vec(&serde_json::json!({
                    "agent": "claude", "session_id": "session-1", "turn_spec": "0",
                    "title": "Answer", "turn_ordinal": 12, "feedback_sock": null,
                }))
                .unwrap(),
            )
            .unwrap();
            let mut saved = AgentReplies::default();
            saved.replies.insert("q1".into(), "Use SQLite".into());
            saved.save(&sidecar_path(&page)).unwrap();
            Self {
                delivered: directory.join("delivered.txt"),
                request: FeedbackPage {
                    path: page,
                    source: None,
                    source_hash: None,
                },
                directory,
            }
        }

        fn working_command(&self) -> String {
            stub(&format!("cat={}", self.delivered.display())).shell_line()
        }

        fn socket(&self) -> PathBuf {
            self.directory.join("agent.sock")
        }

        /// Points the page's meta at [`Self::socket`].
        fn with_socket(self) -> Self {
            let meta_path = self.directory.join("agent.meta.json");
            let mut meta: serde_json::Value =
                serde_json::from_slice(&fs::read(&meta_path).unwrap()).unwrap();
            meta["feedback_sock"] = serde_json::json!(self.socket());
            fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
            self
        }

        fn attempt(&self, command: &str) -> DeliveryReport {
            match deliver_changed_checked(
                &self.request,
                "Answer",
                command,
                std::time::Duration::from_secs(2),
            )
            .unwrap()
            {
                CheckedDelivery::Attempted(report) => report,
                other => panic!("expected an attempt, got {other:?}"),
            }
        }
    }

    impl Drop for DeliveryFixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.directory);
        }
    }

    /// A feedback listener that reads one frame and answers `reply`, or
    /// closes without answering when `reply` is `None`.
    fn fake_feedback_listener(
        socket: &Path,
        reply: Option<&'static [u8]>,
    ) -> std::thread::JoinHandle<String> {
        let listener = limpid_platform::ipc::bind(socket).unwrap();
        std::thread::spawn(move || {
            let mut stream = listener.accept().unwrap();
            let line = limpid_testkit::read_line(&mut stream);
            if let Some(reply) = reply {
                stream.write_all(reply).unwrap();
            }
            line
        })
    }

    #[test]
    fn should_deliver_via_socket_and_record_it_when_the_listener_accepts() {
        let fixture = DeliveryFixture::new("accepted").with_socket();
        let server = fake_feedback_listener(&fixture.socket(), Some(b"{\"ok\":true}\n"));

        let report = fixture.attempt(&fixture.working_command());
        let frame = server.join().unwrap();

        assert_eq!(report.via, DeliveryVia::Socket);
        assert_eq!(report.socket_outcome, Some(FeedbackOutcome::Accepted));
        assert_eq!(report.error, None);
        assert!(frame.contains("Use SQLite"));
        assert!(!fixture.delivered.exists());
        assert_eq!(
            delivered_hash(&fixture.request).unwrap(),
            Some(report.feedback_hash)
        );
        assert!(!feedback_changed(&fixture.request).unwrap());
    }

    #[test]
    fn should_fall_back_to_the_reply_command_when_the_socket_outcome_is_not_accepted() {
        let cases: [(&str, Option<&'static [u8]>, &str); 3] = [
            (
                "refused",
                Some(b"{\"ok\":false,\"error\":\"busy\"}\n"),
                "refused",
            ),
            ("uncertain", None, "uncertain"),
            ("not-delivered", None, "not_delivered"),
        ];
        for (name, reply, label) in cases {
            let fixture = DeliveryFixture::new(name).with_socket();
            let server =
                (name != "not-delivered").then(|| fake_feedback_listener(&fixture.socket(), reply));

            let report = fixture.attempt(&fixture.working_command());
            if let Some(server) = server {
                server.join().unwrap();
            }

            assert_eq!(report.via, DeliveryVia::Command, "{name}");
            assert_eq!(
                crate::delivery_log::socket_label(report.socket_outcome.as_ref()),
                label
            );
            assert_eq!(report.error, None, "{name}");
            assert!(
                fs::read_to_string(&fixture.delivered)
                    .unwrap()
                    .contains("Use SQLite"),
                "{name}"
            );
            assert!(!feedback_changed(&fixture.request).unwrap(), "{name}");
        }
    }

    #[test]
    fn should_report_via_none_with_both_errors_when_socket_and_reply_command_fail() {
        let fixture = DeliveryFixture::new("both-fail").with_socket();

        // Reading stdin first keeps the write from racing the exit (EPIPE).
        let report = fixture.attempt(&stub("drain;err=command failed;exit=3").shell_line());

        assert_eq!(report.via, DeliveryVia::None);
        assert!(matches!(
            report.socket_outcome,
            Some(FeedbackOutcome::NotDelivered(_))
        ));
        let error = report.error.unwrap();
        assert!(error.contains("no agent is listening"), "{error}");
        assert!(error.contains("command failed"), "{error}");
        assert!(feedback_changed(&fixture.request).unwrap());
    }

    #[test]
    fn should_report_absent_socket_and_use_the_reply_command_when_the_page_has_no_socket() {
        let fixture = DeliveryFixture::new("no-socket");

        let report = fixture.attempt(&fixture.working_command());

        assert_eq!(report.via, DeliveryVia::Command);
        assert_eq!(report.socket_outcome, None);
        assert!(fixture.delivered.exists());
    }

    #[test]
    fn should_skip_the_attempt_when_the_feedback_was_already_delivered() {
        let fixture = DeliveryFixture::new("unchanged");
        fixture.attempt(&fixture.working_command());

        let again = deliver_changed_checked(
            &fixture.request,
            "Answer",
            "exit 3",
            std::time::Duration::from_secs(1),
        )
        .unwrap();

        assert_eq!(again, CheckedDelivery::Unchanged);
    }

    #[test]
    fn should_append_one_log_line_per_attempt_with_via_and_socket_outcome() {
        let fixture = DeliveryFixture::new("logged").with_socket();
        let paths = Paths {
            data: Some(fixture.directory.join("data")),
            ..Paths::default()
        };
        let wait = std::time::Duration::from_secs(1);
        let log = crate::delivery_log::log_path(&paths).unwrap();
        let log_lines = || -> Vec<serde_json::Value> {
            fs::read_to_string(&log)
                .unwrap_or_default()
                .lines()
                .map(|line| serde_json::from_str(line).unwrap())
                .collect()
        };

        deliver_changed_logged(&paths, &fixture.request, "Answer", "exit 3", wait).unwrap();
        let after_failure = log_lines();
        let meta_after_failure = page_meta(&fixture.request).unwrap();
        deliver_changed_logged(
            &paths,
            &fixture.request,
            "Answer",
            &fixture.working_command(),
            wait,
        )
        .unwrap();
        deliver_changed_logged(&paths, &fixture.request, "Answer", "exit 3", wait).unwrap();
        let lines = log_lines();

        assert_eq!(after_failure.len(), 1);
        assert_eq!(meta_after_failure["last_delivery"]["via"], "none");
        assert!(meta_after_failure["last_delivery"]["error"].is_string());
        assert_eq!(lines.len(), 2, "an unchanged send is not an attempt");
        let page = fixture.directory.join("agent.md");
        for line in &lines {
            assert_eq!(line["page"], page.to_str().unwrap());
            assert_eq!(line["agent"], "claude");
            assert_eq!(line["session_id"], "session-1");
            assert_eq!(line["turn_ordinal"], 12);
            assert_eq!(line["socket"], "not_delivered");
            assert!(line["at"].as_str().unwrap().ends_with('Z'));
        }
        assert_eq!(lines[0]["via"], "none");
        assert!(
            lines[0]["error"]
                .as_str()
                .unwrap()
                .contains("reply command")
        );
        assert_eq!(lines[1]["via"], "command");
        assert!(lines[1]["error"].is_null());
        assert_eq!(
            lines[1]["feedback_hash"],
            delivered_hash(&fixture.request).unwrap().unwrap()
        );
        let meta = page_meta(&fixture.request).unwrap();
        assert_eq!(meta["last_delivery"]["via"], "command");
        assert!(meta["last_delivery"]["error"].is_null());
    }

    #[test]
    fn save_pending_merges_agent_replies_and_comments() {
        let directory = std::env::temp_dir().join(format!(
            "limpid-core-save-agent-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let page = directory.join("agent.md");
        fs::write(
            sidecar_path(&page),
            r#"{"replies":{"q9":"old"},"comments":{}}"#,
        )
        .unwrap();
        let mut request = FeedbackPage {
            path: page.clone(),
            source: None,
            source_hash: None,
        };
        let value = serde_json::json!({
            "replies": {"q1": "SQLite", "q9": "new"},
            "comments": [{"src": "10-20", "turn": "turn-0", "lineStart": 1, "lineEnd": 2, "quote": "q", "text": "fix"}],
        });
        assert!(!save_pending(&mut request, &value).unwrap());
        let saved = read_annotations_file(&page).unwrap();
        assert_eq!(saved.replies["q1"], "SQLite");
        assert_eq!(saved.replies["q9"], "new");
        assert_eq!(saved.comments["turn-0:10-20"].text, "fix");
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn has_feedback_reports_only_non_empty_text() {
        let directory = std::env::temp_dir().join(format!(
            "limpid-core-feedback-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let page = directory.join("agent.md");
        let request = FeedbackPage {
            path: page.clone(),
            source: None,
            source_hash: None,
        };
        assert!(!has_feedback(&request).unwrap());
        fs::write(
            sidecar_path(&page),
            r#"{"replies":{"q1":"  "},"comments":{}}"#,
        )
        .unwrap();
        assert!(!has_feedback(&request).unwrap());
        fs::write(
            sidecar_path(&page),
            r#"{"replies":{},"comments":{"1-2":{"text":"note","quote":"q","start_line":1,"end_line":1}}}"#,
        )
        .unwrap();
        assert!(has_feedback(&request).unwrap());
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn save_pending_batches_file_edits_and_refuses_stale() {
        let directory = std::env::temp_dir().join(format!(
            "limpid-core-save-file-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let source = directory.join("questions.md");
        let markdown = "## Questions\n\n1. Pick?\n   - SQLite\n   - Postgres\n\nTail.\n";
        fs::write(&source, markdown).unwrap();
        let page = directory.join("questions.md");
        let mut request = FeedbackPage {
            path: page.clone(),
            source: Some(source.clone()),
            source_hash: Some(source_hash(markdown.as_bytes())),
        };
        let pick = markdown.find("SQLite").unwrap() + "SQLite".len();
        let value = serde_json::json!({
            "replies": {"q1": "SQLite"},
            "comments": [
                {"src": format!("0-{pick}"), "turn": "", "lineStart": 3, "lineEnd": 3, "quote": "SQLite", "text": "why sqlite"},
                {"src": format!("0-{}", markdown.len()), "turn": "", "lineStart": 7, "lineEnd": 7, "quote": "Tail.", "text": "tail note"},
            ],
        });
        assert!(save_pending(&mut request, &value).unwrap());
        let saved = fs::read_to_string(&source).unwrap();
        let parsed = from_file_annotations(&saved);
        assert_eq!(parsed.replies["q1"], "SQLite");
        assert_eq!(parsed.comments.len(), 2);
        assert!(parsed.comments.values().any(|c| c.text == "why sqlite"));
        assert!(parsed.comments.values().any(|c| c.text == "tail note"));

        fs::write(&source, format!("{saved}\nexternal\n")).unwrap();
        assert!(
            save_pending(
                &mut request,
                &serde_json::json!({"replies": {"q1": "later"}, "comments": []})
            )
            .is_err()
        );
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn save_pending_replaces_and_deletes_file_comments() {
        let directory = std::env::temp_dir().join(format!(
            "limpid-core-edit-comment-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let source = directory.join("notes.md");
        let markdown = "## Heading\n\nBody.\n\n<!-- limpid comment\nFirst\n-->\n";
        fs::write(&source, markdown).unwrap();
        let page = directory.join("notes.md");
        let mut request = FeedbackPage {
            path: page.clone(),
            source: Some(source.clone()),
            source_hash: Some(source_hash(markdown.as_bytes())),
        };
        let start = markdown.find("<!-- limpid comment").unwrap();
        let end = markdown[start..].find("-->").unwrap() + start + "-->".len();
        let value = serde_json::json!({
            "replies": {},
            "comments": [{"key": format!("file:{start}-{end}"), "src": format!("{start}-{end}"), "turn": "", "text": "Edited", "quote": "Body."}],
            "deletions": [],
        });
        assert!(save_pending(&mut request, &value).unwrap());
        let saved = fs::read_to_string(&source).unwrap();
        assert_eq!(saved.matches("<!-- limpid comment").count(), 1);
        assert_eq!(
            from_file_annotations(&saved)
                .comments
                .values()
                .next()
                .unwrap()
                .text,
            "Edited"
        );

        let start = saved.find("<!-- limpid comment").unwrap();
        let end = saved[start..].find("-->").unwrap() + start + "-->".len();
        let value = serde_json::json!({
            "replies": {},
            "comments": [],
            "deletions": [format!("file:{start}-{end}")],
        });
        assert!(save_pending(&mut request, &value).unwrap());
        let saved = fs::read_to_string(&source).unwrap();
        assert!(!saved.contains("limpid comment"));
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn should_replace_an_edited_reply_and_refuse_a_stale_source_when_saving() {
        let directory = std::env::temp_dir().join(format!(
            "limpid-core-file-reply-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&directory).unwrap();
        let source = directory.join("questions.md");
        let markdown = "## Questions\n\n1. Pick?\n   - SQLite\n   - Postgres\n";
        fs::write(&source, markdown).unwrap();
        let mut request = FeedbackPage {
            path: source.clone(),
            source: Some(source.clone()),
            source_hash: Some(source_hash(markdown.as_bytes())),
        };
        let mut save =
            |text: &str| save_pending(&mut request, &serde_json::json!({"replies": {"q1": text}}));
        assert!(save("SQLite").unwrap());
        assert!(save("Postgres").unwrap());
        let saved = fs::read_to_string(&source).unwrap();
        assert_eq!(saved.matches("<!-- limpid reply q1").count(), 1);
        assert_eq!(from_file_annotations(&saved).replies["q1"], "Postgres");
        fs::write(&source, format!("{saved}\nExternal edit\n")).unwrap();
        assert!(save("stale").is_err());
        fs::write(&source, &saved).unwrap();
        assert!(
            compose_review(&request, "Questions")
                .unwrap()
                .contains("q1: Postgres")
        );
        fs::remove_dir_all(directory).unwrap();
    }

    fn scratch_dir(name: &str) -> PathBuf {
        let directory = std::env::temp_dir().join(format!(
            "limpid-replies-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    #[test]
    fn should_not_overwrite_the_markdown_when_the_page_is_the_source() {
        let directory = scratch_dir("selfsource");
        let page = directory.join("notes.md");
        fs::write(&page, "## Questions\n\n1. Pick?\n").unwrap();
        let hash = source_hash(&fs::read(&page).unwrap());
        let mut request = FeedbackPage {
            path: page.clone(),
            source: Some(page.clone()),
            source_hash: Some(hash),
        };
        let value = serde_json::json!({"replies": {"q1": "yes"}});
        assert!(save_pending(&mut request, &value).unwrap());
        let written = fs::read_to_string(&page).unwrap();
        assert!(written.starts_with("## Questions"), "{written}");
        assert!(written.contains("limpid reply q1"), "{written}");
        assert!(!written.contains("<html"), "markdown must not become html");
        assert_eq!(
            request.source_hash.as_deref(),
            Some(source_hash(written.as_bytes()).as_str())
        );
        fs::remove_dir_all(directory).unwrap();
    }
}
