use limpid_core::{
    doc::{self, Block, BlockKind},
    page_meta::is_agent_page,
    paths::Paths,
    replies::{self, CheckedDelivery, FeedbackPage},
};
use limpid_platform::ipc;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use std::{
    collections::BTreeSet,
    error::Error,
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

const USAGE: &str =
    "usage: limpid-core page blocks|save|edit-block|review|deliver|send|close|export PAGE [FILE]";

pub fn run(args: &[std::ffi::OsString], paths: &Paths) -> Result<(), Box<dyn Error>> {
    let (Some(op), Some(page)) = (args.first().and_then(|a| a.to_str()), args.get(1)) else {
        return Err(USAGE.into());
    };
    let rest = &args[2..];
    let mut page = Page::open_with_paths(paths, Path::new(page))?;
    match op {
        "blocks" => {
            no_file(rest)?;
            println!("{}", serde_json::to_string(&page.blocks()?)?);
        }
        // Pending edits: {replies, comments, deletions}.
        "save" => {
            let value: Value = serde_json::from_str(&read_file(rest)?)?;
            println!("{}", serde_json::to_string(&save(&mut page, &value)?)?);
        }
        // {start, end, old, text}: replace the block's bytes when they still read `old`.
        "edit-block" => {
            let value: Value = serde_json::from_str(&read_file(rest)?)?;
            println!("{}", serde_json::to_string(&edit_block(&page, &value)?)?);
        }
        "review" => {
            no_file(rest)?;
            println!("{}", replies::compose_review(&page.request, &page.title)?);
        }
        "deliver" => {
            no_file(rest)?;
            if !replies::has_feedback(&page.request)? {
                return Err("no feedback to deliver".into());
            }
            let message = replies::compose_review(&page.request, &page.title)?;
            replies::deliver_or_wake(&page.paths, &page.request, &message)?;
        }
        // A reviewed message, sent as written.
        "send" => {
            replies::deliver_or_wake(&page.paths, &page.request, read_file(rest)?.trim_end())?;
            replies::record_delivered(&page.request)?;
        }
        "close" => {
            if let Some(value) = optional_file(rest)? {
                let value: Value = serde_json::from_str(&value)?;
                save(&mut page, &value)?;
            }
            close(&mut page)?;
        }
        "export" => {
            no_file(rest)?;
            let settings = match page.paths.config_dir() {
                Some(dir) => limpid_core::settings::Settings::load_from(&dir)?,
                None => limpid_core::settings::Settings::default(),
            };
            let path = replies::export_feedback(
                &page.request,
                &page.title,
                &settings.feedback.export_hook,
            )?;
            println!("{}", path.display());
        }
        _ => return Err(USAGE.into()),
    }
    Ok(())
}

fn read_file(args: &[std::ffi::OsString]) -> Result<String, Box<dyn Error>> {
    let (Some(path), 1) = (args.first(), args.len()) else {
        return Err(USAGE.into());
    };
    Ok(std::fs::read_to_string(path)?)
}

fn optional_file(args: &[std::ffi::OsString]) -> Result<Option<String>, Box<dyn Error>> {
    if args.is_empty() {
        return Ok(None);
    }
    read_file(args).map(Some)
}

fn no_file(args: &[std::ffi::OsString]) -> Result<(), Box<dyn Error>> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(USAGE.into())
    }
}

fn save(page: &mut Page, value: &Value) -> Result<Value, Box<dyn Error>> {
    let old = replies::saved_replies(&page.request)?.comments;
    replies::save_pending(&mut page.request, value)?;
    let new = replies::saved_replies(&page.request)?.comments;
    let mut mapping = Map::new();
    let mut used = BTreeSet::new();
    if let Some(comments) = value.get("comments").and_then(Value::as_array) {
        for item in comments {
            let key = item
                .get("key")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .or_else(|| pending_key(item));
            let Some(key) = key else {
                continue;
            };
            if new.contains_key(&key) {
                mapping.insert(key.clone(), Value::String(key));
                continue;
            }
            let text = item.get("text").and_then(Value::as_str).unwrap_or("");
            let found = new
                .iter()
                .find(|(new_key, comment)| {
                    !old.contains_key(*new_key) && !used.contains(*new_key) && comment.text == text
                })
                .map(|(new_key, _)| new_key.clone());
            if let Some(found) = found {
                used.insert(found.clone());
                mapping.insert(key, Value::String(found));
            }
        }
    }
    Ok(json!({
        "old": old.keys().cloned().collect::<Vec<_>>(),
        "new": new.keys().cloned().collect::<Vec<_>>(),
        "comments": mapping,
    }))
}

fn edit_block(page: &Page, value: &Value) -> Result<Value, Box<dyn Error>> {
    let number = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_u64)
            .map(|n| n as usize)
            .ok_or_else(|| format!("edit-block needs {key}"))
    };
    let text = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .ok_or_else(|| format!("edit-block needs {key}"))
    };
    let (start, end, old, text) = (
        number("start")?,
        number("end")?,
        text("old")?,
        text("text")?,
    );
    let source = std::fs::read_to_string(&page.markdown)?;
    if source.get(start..end) != Some(old) {
        return Err("the block changed on disk; reload and try again".into());
    }
    let (_, edits) =
        replies::replace_block_with_feedback(&page.request, &source, start..end, text)?;
    Ok(json!({"start": start, "end": start + text.len(), "edits": edits}))
}

fn pending_key(item: &Value) -> Option<String> {
    let src = item.get("src").and_then(Value::as_str)?;
    let turn = item.get("turn").and_then(Value::as_str).unwrap_or("");
    Some(if turn.is_empty() {
        src.to_owned()
    } else {
        format!("{turn}:{src}")
    })
}

const PUSH_WAIT: Duration = Duration::from_secs(30);
const MAX_PUSH_LINE: u64 = 64 * 1024;

#[derive(Serialize)]
struct PushRequest {
    instance: String,
    page_id: String,
    submit: bool,
}

#[derive(Deserialize)]
struct PushReply {
    #[serde(default)]
    revision: Option<u64>,
    #[serde(default)]
    error: Option<String>,
    #[serde(default)]
    submission: Option<Submission>,
}

#[derive(Deserialize)]
struct Submission {
    state: String,
    #[serde(default)]
    error: Option<String>,
}

impl PushReply {
    fn submitted(&self) -> bool {
        self.submission
            .as_ref()
            .is_some_and(|submission| submission.state == "submitted")
    }

    fn describe(&self) -> String {
        let Some(submission) = &self.submission else {
            return self
                .error
                .clone()
                .unwrap_or_else(|| "saved locally; the remote did not answer".into());
        };
        let detail = submission.error.as_deref().unwrap_or("no reason given");
        let kept = self
            .revision
            .map(|revision| format!("feedback is saved on the remote (revision {revision})"))
            .unwrap_or_else(|| "feedback is saved locally only".into());
        match submission.state.as_str() {
            "submitted" => "Sent to the agent session".into(),
            "uncertain" => format!(
                "Possibly sent, not confirmed: {detail}; check the agent session before \
                 sending again; {kept}"
            ),
            _ => format!("Not sent: {detail}; {kept}"),
        }
    }
}

fn request_push(socket: &Path, request: &PushRequest) -> Result<PushReply, String> {
    let stream =
        ipc::connect(socket).map_err(|error| format!("could not reach the remote: {error}"))?;
    let _ = ipc::set_read_timeout(&stream, Some(PUSH_WAIT));
    let _ = ipc::set_write_timeout(&stream, Some(PUSH_WAIT));
    let mut writer = &stream;
    let bytes = serde_json::to_vec(request).map_err(|error| error.to_string())?;
    writer
        .write_all(&bytes)
        .and_then(|()| writer.write_all(b"\n"))
        .map_err(|error| format!("could not ask the remote: {error}"))?;
    let mut line = Vec::new();
    BufReader::new(&stream)
        .take(MAX_PUSH_LINE)
        .read_until(b'\n', &mut line)
        .map_err(|error| format!("could not read the remote's answer: {error}"))?;
    if line.last() != Some(&b'\n') {
        return Err("the remote did not answer; the local copy is kept".into());
    }
    serde_json::from_slice(&line)
        .map_err(|_| "the remote's answer was malformed; the local copy is kept".into())
}

fn close(page: &mut Page) -> Result<(), Box<dyn Error>> {
    if !replies::feedback_changed(&page.request)? {
        return Ok(());
    }
    if let Some(remote) = replies::remote_target(&page.request)? {
        let Some(socket) = remote.save_sock else {
            return Err("not sent (saved locally): this page has no route to the remote".into());
        };
        let request = PushRequest {
            instance: remote.instance,
            page_id: remote.page_id,
            submit: true,
        };
        let reply = request_push(&socket, &request)?;
        if !reply.submitted() {
            return Err(reply.describe().into());
        }
        replies::record_delivered(&page.request)?;
        println!("{}", reply.describe());
        return Ok(());
    }
    let settings = match page.paths.config_dir() {
        Some(dir) => limpid_core::settings::Settings::load_from(&dir)?,
        None => limpid_core::settings::Settings::default(),
    };
    let checked = replies::deliver_changed_logged(
        &page.paths,
        &page.request,
        &page.title,
        &settings.reply.command,
        limpid_core::transport::FEEDBACK_TIMEOUT,
    )?;
    match checked {
        CheckedDelivery::NoFeedback => println!("no feedback to send"),
        CheckedDelivery::Unchanged => println!("already delivered"),
        CheckedDelivery::Attempted(report) if report.delivered() => println!("Sent"),
        CheckedDelivery::Attempted(report) => {
            return Err(report
                .error
                .unwrap_or_else(|| "feedback was not delivered".into())
                .into());
        }
    }
    Ok(())
}

struct Page {
    paths: Paths,
    request: FeedbackPage,
    markdown: PathBuf,
    mode: doc::Mode,
    title: String,
    agent: bool,
}

impl Page {
    /// An agent page (`X.md` beside `X.meta.json`) or a Markdown file.
    /// Agent pages keep feedback in `X.replies.json`, as the native viewer does.
    #[cfg(test)]
    fn open(path: &Path) -> Result<Self, Box<dyn Error>> {
        Self::open_with_paths(&Paths::default(), path)
    }

    fn open_with_paths(paths: &Paths, path: &Path) -> Result<Self, Box<dyn Error>> {
        let meta_path = path.with_extension("meta.json");
        if is_agent_page(path) {
            let meta: Value = serde_json::from_slice(&std::fs::read(&meta_path)?)?;
            let title = meta
                .get("title")
                .and_then(Value::as_str)
                .filter(|title| !title.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| stem(path));
            return Ok(Self {
                paths: paths.clone(),
                request: FeedbackPage::with_sidecar(path.to_path_buf()),
                markdown: path.to_path_buf(),
                mode: doc::Mode::Agent,
                title,
                agent: true,
            });
        }
        if path.extension().and_then(|e| e.to_str()) != Some("md") {
            return Err("page must be an agent page or a .md file".into());
        }
        let source = limpid_platform::files::canonical(path)?;
        let text = std::fs::read_to_string(&source)?;
        let request = file_page(source.clone(), &text);
        Ok(Self {
            paths: paths.clone(),
            request,
            markdown: source.clone(),
            mode: doc::Mode::File,
            title: stem(&source),
            agent: false,
        })
    }

    fn blocks(&self) -> Result<Value, Box<dyn Error>> {
        let source = std::fs::read_to_string(&self.markdown)?;
        let settings = match self.paths.config_dir() {
            Some(dir) => limpid_core::settings::Settings::load_from(&dir)?,
            None => limpid_core::settings::Settings::default(),
        };
        let parsed = doc::parse(&source, self.mode, &settings);
        let mut out = Vec::new();
        flatten(&parsed.blocks, &source, 0, &mut out);
        let stops = stops_of(&out);
        for index in 0..out.len() {
            let block = &out[index];
            if block.get("kind").and_then(Value::as_str) != Some("annotation")
                || block.get("field").is_some_and(|field| !field.is_null())
            {
                continue;
            }
            let target = block.get("target").and_then(Value::as_array);
            let range = target
                .and_then(|target| {
                    Some(format!(
                        "{}-{}",
                        target.first()?.as_u64()?,
                        target.get(1)?.as_u64()?
                    ))
                })
                .unwrap_or_default();
            let anchor = anchor_bytes(&out, &stops, &range);
            out[index]["anchor"] = json!(anchor);
        }
        let saved = if self.agent {
            replies::saved_replies(&self.request)?
        } else {
            replies::AgentReplies::default()
        };
        let mut saved = serde_json::to_value(&saved)?;
        if let Some(comments) = saved.get_mut("comments").and_then(Value::as_object_mut) {
            for (key, comment) in comments {
                let Some(comment) = comment.as_object_mut() else {
                    continue;
                };
                let lines = (
                    comment
                        .get("start_line")
                        .and_then(Value::as_u64)
                        .unwrap_or(0) as usize,
                    comment.get("end_line").and_then(Value::as_u64).unwrap_or(0) as usize,
                );
                let anchor = if self.agent {
                    let range = key.split_once(':').map_or(key.as_str(), |(_, range)| range);
                    anchor_bytes(&out, &stops, range)
                } else {
                    anchor_lines(&out, &stops, lines.0, lines.1)
                };
                comment.insert("anchor".into(), json!(anchor));
            }
        }
        Ok(json!({
            "markdown": self.markdown,
            "title": self.title,
            "agent": self.agent,
            "source": source,
            "blocks": out,
            "stops": stops,
            "saved": saved,
        }))
    }
}

fn stops_of(blocks: &[Value]) -> Vec<usize> {
    blocks
        .iter()
        .enumerate()
        .filter(|(_, block)| {
            !matches!(
                block.get("kind").and_then(Value::as_str),
                Some("list" | "quote" | "footnote" | "annotation")
            )
        })
        .map(|(index, _)| index)
        .collect()
}

fn anchor_bytes(blocks: &[Value], stops: &[usize], range: &str) -> usize {
    let Some((start, end)) = range.split_once('-') else {
        return 0;
    };
    let (Ok(start), Ok(end)) = (start.parse::<usize>(), end.parse::<usize>()) else {
        return 0;
    };
    let mut inside = None;
    let mut before = 0;
    for (order, &index) in stops.iter().enumerate() {
        let block = &blocks[index];
        let block_start = block.get("start").and_then(Value::as_u64).unwrap_or(0) as usize;
        let block_end = block.get("end").and_then(Value::as_u64).unwrap_or(0) as usize;
        if block_start >= start && block_end <= end {
            inside = Some(order);
        }
        if block_start <= start {
            before = order;
        }
    }
    inside.unwrap_or(before)
}

fn anchor_lines(blocks: &[Value], stops: &[usize], start: usize, end: usize) -> usize {
    let mut inside = None;
    let mut before = 0;
    for (order, &index) in stops.iter().enumerate() {
        let block = &blocks[index];
        let block_start = block.get("lineStart").and_then(Value::as_u64).unwrap_or(0) as usize;
        let block_end = block.get("lineEnd").and_then(Value::as_u64).unwrap_or(0) as usize;
        if block_start >= start && block_end <= end {
            inside = Some(order);
        }
        if block_start <= start {
            before = order;
        }
    }
    inside.unwrap_or(before)
}

fn file_page(path: PathBuf, text: &str) -> FeedbackPage {
    FeedbackPage {
        source: Some(path.clone()),
        source_hash: Some(replies::source_hash(text.as_bytes())),
        path,
    }
}

fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Document".into())
}

fn line_of(source: &str, byte: usize) -> usize {
    source.as_bytes()[..byte.min(source.len())]
        .iter()
        .filter(|&&b| b == b'\n')
        .count()
        + 1
}

fn flatten(blocks: &[Block], source: &str, depth: usize, out: &mut Vec<Value>) {
    for block in blocks {
        let (kind, extra) = match &block.kind {
            BlockKind::Heading { level, id, inlines } => (
                "heading",
                json!({"level": level, "id": id, "text": doc::plain_text(inlines)}),
            ),
            BlockKind::Paragraph(_) => ("paragraph", Value::Null),
            BlockKind::Code { lang, .. } => ("code", json!({"lang": lang})),
            BlockKind::Math { .. } => ("math", Value::Null),
            BlockKind::Mermaid { .. } => ("mermaid", Value::Null),
            BlockKind::List { .. } => ("list", Value::Null),
            BlockKind::Quote { .. } => ("quote", Value::Null),
            BlockKind::Table { .. } => ("table", Value::Null),
            BlockKind::Rule => ("rule", Value::Null),
            BlockKind::Image { .. } => ("image", Value::Null),
            BlockKind::Html(_) => ("html", Value::Null),
            BlockKind::Field {
                id,
                prompt,
                options,
            } => (
                "field",
                json!({
                    "field": id,
                    "prompt": doc::plain_text(prompt),
                    "options": options.iter().map(|o| doc::plain_text(o)).collect::<Vec<_>>(),
                }),
            ),
            BlockKind::Annotation {
                target,
                text,
                field,
                ..
            } => (
                "annotation",
                json!({"target": [target.start, target.end], "text": text, "field": field}),
            ),
            BlockKind::FootnoteDef { label, .. } => ("footnote", json!({"label": label})),
        };
        let mut entry = json!({
            "kind": kind,
            "start": block.src.start,
            "end": block.src.end,
            "lineStart": line_of(source, block.src.start),
            "lineEnd": line_of(source, block.src.end.saturating_sub(1).max(block.src.start)),
            "depth": depth,
        });
        if let (Value::Object(entry), Value::Object(extra)) = (&mut entry, extra) {
            entry.extend(extra);
        }
        out.push(entry);
        match &block.kind {
            BlockKind::Quote { blocks, .. } | BlockKind::FootnoteDef { blocks, .. } => {
                flatten(blocks, source, depth + 1, out)
            }
            BlockKind::List { items, .. } => {
                for item in items {
                    flatten(&item.blocks, source, depth + 1, out);
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::net::UnixListener;
    #[cfg(unix)]
    use std::{
        io::{BufRead, BufReader, Write},
        sync::{
            Arc,
            atomic::{AtomicBool, AtomicUsize, Ordering},
        },
        thread,
        time::{Duration, Instant},
    };

    fn scratch(name: &str) -> PathBuf {
        // Under `/tmp`, not `temp_dir()`: a socket path must stay shorter
        // than `SUN_LEN`, and the macOS temporary directory uses half of it.
        let dir = Path::new("/tmp").join(format!(
            "limpid-page-cmd-{name}-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn page(dir: &Path, name: &str) -> (Page, PathBuf, PathBuf) {
        let markdown = dir.join(format!("{name}.md"));
        std::fs::write(&markdown, "# Page\n\nBody.\n").unwrap();
        let meta = markdown.with_extension("meta.json");
        std::fs::write(
            &meta,
            serde_json::json!({
                "agent": "pi", "session_id": "s", "turn_spec": "0",
                "source": null, "title": "Page"
            })
            .to_string(),
        )
        .unwrap();
        (Page::open(&markdown).unwrap(), markdown, meta)
    }

    fn comment(src: &str, text: &str) -> Value {
        json!({
            "src": src, "turn": "", "lineStart": 1, "lineEnd": 1,
            "quote": "Page", "text": text
        })
    }

    #[cfg(unix)]
    fn answer(markdown: &Path) {
        let mut page = Page::open(markdown).unwrap();
        save(
            &mut page,
            &json!({"replies": {"q1": "SQLite"}, "comments": []}),
        )
        .unwrap();
        assert!(replies::feedback_changed(&page.request).unwrap());
    }

    #[test]
    fn save_prints_the_comment_keys_before_and_after() {
        let dir = scratch("save-keys");
        let (mut page, _, _) = page(&dir, "p");
        let result = save(
            &mut page,
            &json!({
                "replies": {},
                "comments": [comment("0-7", "note")],
            }),
        )
        .unwrap();
        assert_eq!(result["old"], json!([]));
        assert_eq!(result["new"], json!(["0-7"]));
        assert_eq!(result["comments"]["0-7"], "0-7");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn edit_block_replaces_the_block_and_undo_writes_it_back() {
        let dir = scratch("edit-block");
        let (page, markdown, _) = page(&dir, "p");
        let result = edit_block(
            &page,
            &json!({"start": 8, "end": 13, "old": "Body.", "text": "New body."}),
        )
        .unwrap();
        assert_eq!(result["end"], 17);
        assert_eq!(result["edits"], 1);
        assert_eq!(
            std::fs::read_to_string(&markdown).unwrap(),
            "# Page\n\nNew body.\n"
        );
        assert!(replies::has_feedback(&page.request).unwrap());
        let undone = edit_block(
            &page,
            &json!({"start": 8, "end": 17, "old": "New body.", "text": "Body."}),
        )
        .unwrap();
        assert_eq!(undone["edits"], 0);
        assert_eq!(
            std::fs::read_to_string(&markdown).unwrap(),
            "# Page\n\nBody.\n"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn edit_block_refuses_a_stale_block() {
        let dir = scratch("edit-block-stale");
        let (page, markdown, _) = page(&dir, "p");
        let stale = json!({"start": 8, "end": 13, "old": "Other", "text": "New."});
        assert!(edit_block(&page, &stale).is_err());
        assert_eq!(
            std::fs::read_to_string(&markdown).unwrap(),
            "# Page\n\nBody.\n"
        );
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    fn listener(socket: &Path) -> (Arc<AtomicUsize>, Arc<AtomicBool>, thread::JoinHandle<()>) {
        let listener = UnixListener::bind(socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let count = Arc::new(AtomicUsize::new(0));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, done) = (count.clone(), stop.clone());
        let handle = thread::spawn(move || {
            while !done.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        // macOS hands the listener's mode to the stream.
                        stream.set_nonblocking(false).unwrap();
                        let mut line = String::new();
                        BufReader::new(stream.try_clone().unwrap())
                            .read_line(&mut line)
                            .unwrap();
                        seen.fetch_add(1, Ordering::SeqCst);
                        stream.write_all(b"{\"ok\":true}\n").unwrap();
                    }
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        (count, stop, handle)
    }

    #[cfg(unix)]
    #[test]
    fn close_wakes_a_listener_once_and_saves_the_delivery() {
        let dir = scratch("close-once");
        let socket = dir.join("feedback.sock");
        let (count, stop, server) = listener(&socket);
        let (_, markdown, meta) = page(&dir, "p");
        std::fs::write(
            &meta,
            serde_json::json!({
                "agent": "pi", "session_id": "s", "turn_spec": "0",
                "source": null, "title": "Page", "feedback_sock": socket
            })
            .to_string(),
        )
        .unwrap();
        answer(&markdown);
        let mut page = Page::open(&markdown).unwrap();
        close(&mut page).unwrap();
        assert_eq!(count.load(Ordering::SeqCst), 1);
        let meta: Value = serde_json::from_slice(&std::fs::read(&meta).unwrap()).unwrap();
        assert!(meta[replies::DELIVERED_HASH].is_string());

        close(&mut page).unwrap();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(count.load(Ordering::SeqCst), 1, "a second close is silent");

        stop.store(true, Ordering::SeqCst);
        server.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn close_with_no_feedback_does_not_wake_the_listener() {
        let dir = scratch("close-empty");
        let socket = dir.join("feedback.sock");
        let (count, stop, server) = listener(&socket);
        let (mut page, _, meta) = page(&dir, "p");
        std::fs::write(
            &meta,
            serde_json::json!({
                "agent": "pi", "session_id": "s", "turn_spec": "0",
                "source": null, "title": "Page", "feedback_sock": socket
            })
            .to_string(),
        )
        .unwrap();
        close(&mut page).unwrap();
        thread::sleep(Duration::from_millis(50));
        assert_eq!(count.load(Ordering::SeqCst), 0);
        stop.store(true, Ordering::SeqCst);
        server.join().unwrap();
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn remote_close_waits_for_the_session_to_accept() {
        let dir = scratch("close-remote");
        let socket = dir.join("save.sock");
        let listener = UnixListener::bind(&socket).unwrap();
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut line = String::new();
            BufReader::new(&stream).read_line(&mut line).unwrap();
            let request: Value = serde_json::from_str(line.trim()).unwrap();
            assert_eq!(request["submit"], true);
            thread::sleep(Duration::from_millis(200));
            let mut writer = &stream;
            writeln!(
                writer,
                "{}",
                json!({
                    "state": "remote_saved", "revision": 1,
                    "submission": {"state": "submitted"}
                })
            )
            .unwrap();
        });
        let (_, markdown, meta) = page(&dir, "p");
        std::fs::write(
            &meta,
            serde_json::json!({
                "agent": "pi", "session_id": "s", "turn_spec": "0",
                "source": null, "title": "Page",
                "remote": {
                    "instance": "i1", "page_id": "p1",
                    "save_sock": socket
                }
            })
            .to_string(),
        )
        .unwrap();
        answer(&markdown);
        let mut page = Page::open(&markdown).unwrap();
        let started = Instant::now();
        close(&mut page).unwrap();
        assert!(started.elapsed() >= Duration::from_millis(150));
        server.join().unwrap();
        let meta: Value = serde_json::from_slice(&std::fs::read(&meta).unwrap()).unwrap();
        assert!(meta[replies::DELIVERED_HASH].is_string());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
