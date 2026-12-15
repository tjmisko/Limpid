//! Golden files of the parser's own output, as a readable dump of [`Doc`].
//!
//! `UPDATE_GOLDEN=1 cargo test -p limpid-core --test doc_golden` rewrites
//! `tests/golden/doc/`. Read the diff before committing it: a change there
//! means the parser changed.
//!
//! Parsing never highlights, so the files do not depend on which grammars are
//! installed.

use limpid_core::doc::{
    AnnotationKind, Block, BlockKind, Callout, Doc, FieldRef, HlSpan, Inline, ListItem, Mode,
    TocEntry, parse,
};
use limpid_core::settings::Settings;
use std::collections::BTreeSet;
use std::fmt::Write;
use std::ops::Range;
use std::path::PathBuf;

/// Parsed in both modes.
const SAMPLES: &[(&str, &str)] = &[
    ("empty", ""),
    (
        "paragraph",
        "# Title\n\nPlain paragraph with *emphasis* and `code`.\n",
    ),
    (
        "metadata-html-code",
        "---\ntitle: Notes\n---\n## Same\n\n## Same\n\n<script>alert(1)</script>\n\n```rust\nfn main() {}\n```",
    ),
    (
        "questions",
        "## Questions\n\n1. Choose?\n   - A\n   - B\n2. Why?\n\n## Other\n\n1. Not a question\n",
    ),
    (
        "saved-reply",
        "## Questions\n\n1. Pick?\n\n<!-- limpid reply q1\nA --&gt; B <script>bad</script>\n-->\n",
    ),
    ("saved-comment", "Body.\n\n<!-- limpid comment\nNote -->\n"),
    (
        "table-callout-tasks",
        "| a | b |\n|:-:|--:|\n| 1 | 2 |\n\n> [!NOTE]\n> callout\n\n- [x] done\n- [ ] todo\n",
    ),
    (
        "math-mermaid",
        "Inline $x^2$ and $$\\frac{1}{2}$$, price $5 and ~$3.\n\n```mermaid\ngraph TD; A-->B\n```\n",
    ),
    (
        "crlf-unclosed-fence",
        "# \u{1F680}\r\n\r\n```unknown\r\n<script>alert(1)</script>",
    ),
    (
        "footnote-unsafe-link",
        "Footnote[^a] and [link](javascript:alert(1)).\n\n[^a]: Note.\n",
    ),
];

/// Parsed as files on disk, which is how they are opened.
const FIXTURES: &[(&str, &str)] = &[
    ("basic", include_str!("golden/basic.md")),
    (
        "view-blocks",
        include_str!("../../limpid-view/tests/fixtures/blocks.md"),
    ),
    (
        "view-math",
        include_str!("../../limpid-view/tests/fixtures/math.md"),
    ),
    (
        "view-media",
        include_str!("../../limpid-view/tests/fixtures/media.md"),
    ),
    (
        "view-mermaid",
        include_str!("../../limpid-view/tests/fixtures/mermaid.md"),
    ),
    (
        "view-questions",
        include_str!("../../limpid-view/tests/fixtures/questions.md"),
    ),
    (
        "view-sample",
        include_str!("../../limpid-view/tests/fixtures/sample.md"),
    ),
    (
        "view-tables",
        include_str!("../../limpid-view/tests/fixtures/tables.md"),
    ),
];

fn golden_directory() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/golden/doc")
}

/// Every golden file name with the dump it must hold.
fn dumps() -> Vec<(String, String)> {
    let settings = Settings::default();
    let samples = SAMPLES.iter().flat_map(|(name, source)| {
        [(Mode::File, "file"), (Mode::Agent, "agent")]
            .map(|(mode, mode_name)| (format!("{name}.{mode_name}.txt"), *source, mode))
    });
    let fixtures = FIXTURES
        .iter()
        .map(|(name, source)| (format!("{name}.file.txt"), *source, Mode::File));
    samples
        .chain(fixtures)
        .map(|(file_name, source, mode)| (file_name, dump(&parse(source, mode, &settings))))
        .collect()
}

#[test]
fn should_match_the_reviewed_dump_when_parsing_samples_and_fixtures() {
    let directory = golden_directory();
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        std::fs::create_dir_all(&directory).unwrap();
        for (file_name, actual) in dumps() {
            std::fs::write(directory.join(file_name), actual).unwrap();
        }
        return;
    }
    let mut failures = Vec::new();
    for (file_name, actual) in dumps() {
        let expected = match std::fs::read_to_string(directory.join(&file_name)) {
            Ok(expected) => expected,
            Err(error) => {
                failures.push(format!("{file_name}: {error}"));
                continue;
            }
        };
        if actual != expected {
            failures.push(format!(
                "{file_name}: {}",
                first_difference(&actual, &expected)
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn should_have_no_stray_golden_files_when_samples_are_renamed() {
    if std::env::var_os("UPDATE_GOLDEN").is_some() {
        return;
    }
    let expected: BTreeSet<String> = dumps().into_iter().map(|(name, _)| name).collect();
    let actual: BTreeSet<String> = std::fs::read_dir(golden_directory())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(actual, expected);
}

/// Parsing leaves highlight spans empty, so no golden file shows any.
#[test]
fn should_show_highlight_spans_when_a_code_block_has_them() {
    let mut doc = parse(
        "```rust\nfn x() {}\n```\n",
        Mode::File,
        &Settings::default(),
    );
    let BlockKind::Code { spans, .. } = &mut doc.blocks[0].kind else {
        panic!("{:?}", doc.blocks);
    };
    spans.push(HlSpan {
        range: 0..2,
        class: "keyword-function".into(),
    });
    let dumped = dump(&doc);
    assert!(
        dumped.contains("span 0..2 keyword-function \"fn\"\n"),
        "{dumped}"
    );
}

fn first_difference(actual: &str, expected: &str) -> String {
    let mut actual_lines = actual.lines();
    let mut expected_lines = expected.lines();
    let mut line_number = 1;
    loop {
        let (actual_line, expected_line) = (actual_lines.next(), expected_lines.next());
        if actual_line != expected_line {
            return format!(
                "line {line_number}\n  expected: {}\n  actual:   {}",
                expected_line.unwrap_or("<end of file>"),
                actual_line.unwrap_or("<end of file>"),
            );
        }
        if actual_line.is_none() {
            return "only line endings differ".into();
        }
        line_number += 1;
    }
}

/// One line per block and inline, indented by nesting. A block line ends with
/// its source range and the Markdown that range covers.
///
/// The patterns below name every field on purpose: adding one to the model
/// must not compile until the dump shows it.
fn dump(doc: &Doc) -> String {
    let mut dumper = Dumper {
        source: &doc.source,
        out: String::new(),
    };
    dumper.line(0, format_args!("title: {:?}", doc.title));
    dumper.line(0, format_args!("toc:"));
    for TocEntry { level, text, id } in &doc.toc {
        dumper.line(1, format_args!("h{level} {text:?} id={id:?}"));
    }
    dumper.line(0, format_args!("fields:"));
    for FieldRef { id, block_index } in &doc.fields {
        dumper.line(1, format_args!("{id:?} in block {block_index}"));
    }
    dumper.line(0, format_args!("blocks:"));
    dumper.blocks(1, &doc.blocks);
    dumper.out
}

struct Dumper<'a> {
    source: &'a str,
    out: String,
}

impl Dumper<'_> {
    fn line(&mut self, depth: usize, text: std::fmt::Arguments<'_>) {
        writeln!(self.out, "{:indent$}{text}", "", indent = depth * 2).unwrap();
    }

    fn blocks(&mut self, depth: usize, blocks: &[Block]) {
        for (index, block) in blocks.iter().enumerate() {
            self.block(depth, index, block);
        }
    }

    fn block(&mut self, depth: usize, index: usize, block: &Block) {
        let Block { kind, src, id } = block;
        let label = match kind {
            BlockKind::Heading {
                level,
                inlines: _,
                id,
            } => format!("heading level={level} id={id:?}"),
            BlockKind::Paragraph(_) => "paragraph".into(),
            BlockKind::Code {
                lang,
                text,
                spans: _,
            } => format!("code lang={lang:?} text={text:?}"),
            BlockKind::Math { latex, hash } => format!("math latex={latex:?} hash={hash}"),
            BlockKind::Mermaid { source, hash } => {
                format!("mermaid source={source:?} hash={hash}")
            }
            BlockKind::List {
                ordered,
                start,
                items: _,
            } => format!("list ordered={ordered} start={start}"),
            BlockKind::Quote { callout, blocks: _ } => match callout {
                None => "quote".into(),
                Some(Callout { kind, title }) => format!("quote callout={kind:?} title={title:?}"),
            },
            BlockKind::Table {
                align,
                head: _,
                rows: _,
            } => format!("table align={align:?}"),
            BlockKind::Rule => "rule".into(),
            BlockKind::Image { src, alt, title } => {
                format!("image src={src:?} alt={alt:?} title={title:?}")
            }
            BlockKind::Html(html) => format!("html {html:?}"),
            BlockKind::Field {
                id,
                prompt: _,
                options: _,
            } => format!("field id={id:?}"),
            BlockKind::Annotation {
                target,
                kind,
                text,
                field,
            } => {
                let kind = match kind {
                    AnnotationKind::Reply => "reply",
                    AnnotationKind::Comment => "comment",
                };
                format!(
                    "annotation {kind} field={field:?} text={text:?} target={}",
                    self.excerpt(target)
                )
            }
            BlockKind::FootnoteDef { label, blocks: _ } => format!("footnote label={label:?}"),
        };
        let anchor = id
            .as_ref()
            .map(|id| format!(" anchor={id:?}"))
            .unwrap_or_default();
        let excerpt = self.excerpt(src);
        self.line(depth, format_args!("[{index}] {label}{anchor} @ {excerpt}"));
        self.block_contents(depth + 1, kind);
    }

    fn block_contents(&mut self, depth: usize, kind: &BlockKind) {
        match kind {
            BlockKind::Heading { inlines, .. } | BlockKind::Paragraph(inlines) => {
                self.inlines(depth, inlines)
            }
            BlockKind::Code { text, spans, .. } => {
                for HlSpan { range, class } in spans {
                    self.line(
                        depth,
                        format_args!(
                            "span {}..{} {class} {:?}",
                            range.start,
                            range.end,
                            text.get(range.clone())
                                .unwrap_or("<not on a character boundary>")
                        ),
                    );
                }
            }
            BlockKind::List { items, .. } => {
                for ListItem { checked, blocks } in items {
                    match checked {
                        None => self.line(depth, format_args!("item")),
                        Some(checked) => self.line(depth, format_args!("item checked={checked}")),
                    }
                    self.blocks(depth + 1, blocks);
                }
            }
            BlockKind::Quote { blocks, .. } | BlockKind::FootnoteDef { blocks, .. } => {
                self.blocks(depth, blocks)
            }
            BlockKind::Table { head, rows, .. } => {
                self.table_row(depth, "head", head);
                for row in rows {
                    self.table_row(depth, "row", row);
                }
            }
            BlockKind::Field {
                prompt, options, ..
            } => {
                self.line(depth, format_args!("prompt"));
                self.inlines(depth + 1, prompt);
                for option in options {
                    self.line(depth, format_args!("option"));
                    self.inlines(depth + 1, option);
                }
            }
            BlockKind::Math { .. }
            | BlockKind::Mermaid { .. }
            | BlockKind::Rule
            | BlockKind::Image { .. }
            | BlockKind::Html(_)
            | BlockKind::Annotation { .. } => {}
        }
    }

    fn table_row(&mut self, depth: usize, name: &str, cells: &[Vec<Inline>]) {
        self.line(depth, format_args!("{name}"));
        for cell in cells {
            self.line(depth + 1, format_args!("cell"));
            self.inlines(depth + 2, cell);
        }
    }

    fn inlines(&mut self, depth: usize, inlines: &[Inline]) {
        for inline in inlines {
            match inline {
                Inline::Text(text) => self.line(depth, format_args!("text {text:?}")),
                Inline::Code(code) => self.line(depth, format_args!("code {code:?}")),
                Inline::SoftBreak => self.line(depth, format_args!("soft-break")),
                Inline::HardBreak => self.line(depth, format_args!("hard-break")),
                Inline::Emph(inner) => {
                    self.line(depth, format_args!("emph"));
                    self.inlines(depth + 1, inner);
                }
                Inline::Strong(inner) => {
                    self.line(depth, format_args!("strong"));
                    self.inlines(depth + 1, inner);
                }
                Inline::Strike(inner) => {
                    self.line(depth, format_args!("strike"));
                    self.inlines(depth + 1, inner);
                }
                Inline::Link {
                    href,
                    title,
                    inlines,
                } => {
                    self.line(depth, format_args!("link href={href:?} title={title:?}"));
                    self.inlines(depth + 1, inlines);
                }
                Inline::Image { src, alt } => {
                    self.line(depth, format_args!("image src={src:?} alt={alt:?}"))
                }
                Inline::Math { latex, hash } => {
                    self.line(depth, format_args!("math latex={latex:?} hash={hash}"))
                }
                Inline::FootnoteRef(label) => {
                    self.line(depth, format_args!("footnote-ref {label:?}"))
                }
                Inline::Html(html) => self.line(depth, format_args!("html {html:?}")),
            }
        }
    }

    /// `start..end "source"`, with the middle of a long source left out. Both
    /// ends stay, since they are what a wrong range gets wrong.
    fn excerpt(&self, range: &Range<usize>) -> String {
        const ENDS: usize = 24;
        let Range { start, end } = range;
        let Some(text) = self.source.get(range.clone()) else {
            return format!("{start}..{end} <not a valid range>");
        };
        let count = text.chars().count();
        if count <= ENDS * 2 + 8 {
            return format!("{start}..{end} {text:?}");
        }
        let head: String = text.chars().take(ENDS).collect();
        let tail: String = text.chars().skip(count - ENDS).collect();
        format!("{start}..{end} {head:?} ... {tail:?}")
    }
}
