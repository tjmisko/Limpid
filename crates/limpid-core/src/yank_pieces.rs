//! Finds the parts of a block that are useful to copy on their own: inline code,
//! URLs and file paths. The viewer lists them when you press `ctrl+y`.
//!
//! File paths follow the same rules as `gf` ([`crate::file_refs`]), but we do not
//! check that they exist, so you can copy a path from another machine.

use crate::{
    doc::{Block, BlockKind, Doc, Inline, Mode, parse},
    file_refs::{Tier, candidate, is_code_separator, overlaps},
    settings::Settings,
};
use std::{collections::HashSet, ops::Range};

/// Punctuation at the end of a URL that belongs to the sentence, not the URL.
const URL_TRAILING: &[char] = &['.', ',', ';', ':', '!', '?', '\'', '*'];
/// Characters that end a URL. This includes quotes and punctuation from other
/// scripts, which often follow a URL without a space.
const URL_STOPS: &str = "<>\"`|\\^“”‘’«»「」『』【】《》（），。、；：！？…";
/// Non-ASCII quotes to strip from around a path. `file_refs` strips ASCII ones.
const WIDE_QUOTES: &[char] = &['“', '”', '‘', '’', '«', '»', '「', '」'];

/// Find the pieces in the blocks at `stops`, in document order and without
/// duplicates. `stops` holds the source ranges of the focused or selected blocks.
///
/// Replies and comments are only searched if they are in `stops` themselves.
pub fn collect(doc: &Doc, stops: &[Range<usize>]) -> Vec<String> {
    let mut pieces = Pieces::default();
    for stop in stops {
        match annotation_text(&doc.blocks, stop) {
            Some(text) => {
                let note = parse(text, Mode::File, &Settings::default());
                pieces.scan_blocks(&note.blocks, &(0..note.source.len()));
            }
            None => pieces.scan_blocks(&doc.blocks, stop),
        }
    }
    pieces.found
}

/// Return the text of the reply or comment at exactly `stop`. An unsaved one has
/// an empty range inside the block it is about, so checking for overlap would
/// match both.
fn annotation_text<'a>(blocks: &'a [Block], stop: &Range<usize>) -> Option<&'a str> {
    blocks.iter().find_map(|block| match &block.kind {
        BlockKind::Annotation { text, .. } => (block.src == *stop).then_some(text.as_str()),
        BlockKind::List { items, .. } => items
            .iter()
            .find_map(|item| annotation_text(&item.blocks, stop)),
        BlockKind::Quote { blocks, .. } | BlockKind::FootnoteDef { blocks, .. } => {
            annotation_text(blocks, stop)
        }
        _ => None,
    })
}

#[derive(Default)]
struct Pieces {
    found: Vec<String>,
    seen: HashSet<String>,
}

impl Pieces {
    fn add(&mut self, text: &str) {
        if text.trim().is_empty() || self.seen.contains(text) {
            return;
        }
        self.seen.insert(text.to_owned());
        self.found.push(text.to_owned());
    }

    fn scan_blocks(&mut self, blocks: &[Block], stop: &Range<usize>) {
        for block in blocks.iter().filter(|block| overlaps(&block.src, stop)) {
            match &block.kind {
                BlockKind::Heading { inlines, .. } | BlockKind::Paragraph(inlines) => {
                    self.scan_inlines(inlines);
                }
                BlockKind::Code { text, .. } => self.scan_code(text),
                BlockKind::List { items, .. } => {
                    // A list item with no text has the same source range as its list.
                    let empty_item = items.iter().any(|item| item.blocks.is_empty());
                    if empty_item && block.src == *stop {
                        continue;
                    }
                    for item in items {
                        self.scan_blocks(&item.blocks, stop);
                    }
                }
                BlockKind::Quote { blocks, .. } | BlockKind::FootnoteDef { blocks, .. } => {
                    self.scan_blocks(blocks, stop);
                }
                BlockKind::Table { head, rows, .. } => {
                    for cell in head.iter().chain(rows.iter().flatten()) {
                        self.scan_inlines(cell);
                    }
                }
                BlockKind::Field {
                    prompt, options, ..
                } => {
                    self.scan_inlines(prompt);
                    for option in options {
                        self.scan_inlines(option);
                    }
                }
                BlockKind::Image { src, .. } => self.add_target(src),
                BlockKind::Html(html) => self.scan_html(html),
                BlockKind::Annotation { .. }
                | BlockKind::Math { .. }
                | BlockKind::Mermaid { .. }
                | BlockKind::Rule => {}
            }
        }
    }

    fn scan_inlines(&mut self, inlines: &[Inline]) {
        // The parser can split one word into several text events.
        let mut text = String::new();
        for inline in inlines {
            if let Inline::Text(part) = inline {
                text.push_str(part);
                continue;
            }
            self.scan_prose(&std::mem::take(&mut text));
            match inline {
                Inline::Code(code) => self.add(code),
                Inline::Link { href, inlines, .. } => {
                    self.scan_inlines(inlines);
                    self.add_target(href);
                }
                Inline::Image { src, .. } => self.add_target(src),
                Inline::Emph(inner) | Inline::Strong(inner) | Inline::Strike(inner) => {
                    self.scan_inlines(inner);
                }
                Inline::Html(html) => self.scan_html(html),
                Inline::Text(_)
                | Inline::SoftBreak
                | Inline::HardBreak
                | Inline::Math { .. }
                | Inline::FootnoteRef(_) => {}
            }
        }
        self.scan_prose(&text);
    }

    /// Add the target of a link or image. Skip `#anchor` links, which only work
    /// inside this page. The parser also replaces unsafe targets with `#`.
    fn add_target(&mut self, href: &str) {
        if !href.starts_with('#') {
            self.add(href);
        }
    }

    fn scan_prose(&mut self, text: &str) {
        for word in text.split_whitespace() {
            self.scan_word(word, &mut |pieces, rest| {
                pieces.add_path(rest.trim_matches(WIDE_QUOTES), Tier::Prose);
            });
        }
    }

    fn scan_code(&mut self, text: &str) {
        for word in text.split_whitespace() {
            self.scan_word(word, &mut |pieces, rest| {
                let mut before = None;
                for part in rest.split_inclusive(is_code_separator) {
                    let token = part.trim_end_matches(is_code_separator);
                    // `</div>` is a closing tag, not the path `/div`.
                    if before != Some('<') {
                        pieces.add_path(token, Tier::CodeBlock);
                    }
                    before = part.chars().next_back();
                }
            });
        }
    }

    /// Only look for URLs. Tag names and attributes would look like paths.
    fn scan_html(&mut self, html: &str) {
        for word in html.split_whitespace() {
            self.scan_word(word, &mut |_, _| {});
        }
    }

    /// Add the URLs in `word`, and pass the text around them to `scan_rest`.
    fn scan_word(&mut self, word: &str, scan_rest: &mut dyn FnMut(&mut Self, &str)) {
        let mut rest = word;
        while let Some(url) = find_url(rest) {
            scan_rest(self, &rest[..url.start]);
            self.add(&rest[url.clone()]);
            rest = &rest[url.end..];
        }
        scan_rest(self, rest);
    }

    fn add_path(&mut self, raw: &str, tier: Tier) {
        let Some(found) = candidate(raw, tier, 0) else {
            return;
        };
        // `gf` ignores anything that is not a real file. We do not check the disk, so
        // skip things that only look like paths: `//` and fractions like `1.5/2.0`.
        if found.path.starts_with("//") || !found.path.contains(char::is_alphabetic) {
            return;
        }
        self.add(&found.text);
    }
}

/// Find the first URL in `text`. It starts with `scheme://` or `www.`.
fn find_url(text: &str) -> Option<Range<usize>> {
    let mut from = 0;
    while let Some((start, body)) = url_start(text, from) {
        let end = url_end(text, start, body);
        if text[body..end].contains(char::is_alphanumeric) {
            return Some(start..end);
        }
        from = body;
    }
    None
}

/// Find the next possible URL at or after `from`. Returns where it starts, and
/// where the part after `://` or `www.` starts.
fn url_start(text: &str, from: usize) -> Option<(usize, usize)> {
    let scheme = text[from..].match_indices("://").find_map(|(at, mark)| {
        let head = &text[from..from + at];
        let run = head
            .trim_end_matches(|c: char| c.is_ascii_alphanumeric() || "+.-".contains(c))
            .len();
        let letter = head[run..].find(|c: char| c.is_ascii_alphabetic())?;
        Some((from + run + letter, from + at + mark.len()))
    });
    let www = text[from..].match_indices("www.").find_map(|(at, mark)| {
        let before = text[..from + at].chars().next_back();
        let inside = before.is_some_and(|c| c.is_alphanumeric() || ".-_/".contains(c));
        (!inside).then_some((from + at, from + at + mark.len()))
    });
    match (scheme, www) {
        (Some(scheme), Some(www)) => Some(scheme.min(www)),
        (scheme, www) => scheme.or(www),
    }
}

/// Find where the URL at `start` ends. It stops at a character that cannot be in
/// a URL or at an unmatched closing bracket, and drops trailing punctuation.
fn url_end(text: &str, start: usize, body: usize) -> usize {
    let quoted = text[..start].ends_with('\'');
    let mut open = Vec::new();
    let mut end = text.len();
    for (at, c) in text[body..].char_indices() {
        let closes = match c {
            '(' => {
                open.push(')');
                false
            }
            '[' => {
                open.push(']');
                false
            }
            '{' => {
                open.push('}');
                false
            }
            ')' | ']' | '}' => open.pop() != Some(c),
            '\'' => quoted,
            _ => c.is_whitespace() || c.is_control() || URL_STOPS.contains(c),
        };
        if closes {
            end = body + at;
            break;
        }
    }
    let trailing = |c: char| URL_TRAILING.contains(&c) || "([{".contains(c);
    body + text[body..end].trim_end_matches(trailing).len()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::doc::AnnotationKind;
    use std::slice;

    fn doc(markdown: &str) -> Doc {
        parse(markdown, Mode::File, &Settings::default())
    }

    /// Return the pieces in all of `markdown`.
    fn pieces(markdown: &str) -> Vec<String> {
        let doc = doc(markdown);
        let stops: Vec<_> = doc.blocks.iter().map(|block| block.src.clone()).collect();
        collect(&doc, &stops)
    }

    #[test]
    fn should_list_code_spans_in_order_when_an_item_holds_several() {
        let markdown = "- **Unmerged code:** the install came from `feat/live-restyle`, which \
                        is still uncommitted. Running `./install.sh` from `main` before it's \
                        merged would remove live restyling.\n";
        assert_eq!(
            pieces(markdown),
            ["feat/live-restyle", "./install.sh", "main"]
        );
    }

    #[test]
    fn should_find_nothing_when_a_block_is_empty_or_plain() {
        for markdown in [
            "",
            "\n\n",
            "-\n",
            "---\n",
            "```\n```\n",
            "just and/or words. 1/2\n",
        ] {
            assert!(pieces(markdown).is_empty(), "{markdown:?}");
        }
        assert!(collect(&doc("`a`"), &[]).is_empty());
    }

    #[test]
    fn should_keep_the_exact_text_when_code_holds_spaces_or_backticks() {
        assert_eq!(
            pieces("Run `cargo test -p x` or `` a`b `` or ``` `` ```.\n"),
            ["cargo test -p x", "a`b", "``"]
        );
    }

    #[test]
    fn should_list_a_piece_once_when_it_repeats_or_is_both_code_and_path() {
        assert_eq!(
            pieces("`src/a.rs`, src/a.rs, `src/a.rs` and [src/a.rs](src/a.rs)\n"),
            ["src/a.rs"]
        );
    }

    #[test]
    fn should_trim_a_url_when_punctuation_or_brackets_surround_it() {
        for (text, url) in [
            ("See https://a.io/x.", "https://a.io/x"),
            ("See https://a.io/x, then", "https://a.io/x"),
            ("(see https://a.io/x)", "https://a.io/x"),
            ("(https://a.io/x).", "https://a.io/x"),
            ("really https://a.io/x?!", "https://a.io/x"),
            ("https://a.io/Foo_(bar)", "https://a.io/Foo_(bar)"),
            ("(https://a.io/Foo_(bar)).", "https://a.io/Foo_(bar)"),
            ("https://a.io/?q=1&r=[2]#top", "https://a.io/?q=1&r=[2]#top"),
            ("“https://a.io/x”", "https://a.io/x"),
            ("url:https://a.io/x", "https://a.io/x"),
            ("at www.a.io/x.html;", "www.a.io/x.html"),
            ("https://www.a.io", "https://www.a.io"),
            ("http://[::1]:80/a", "http://[::1]:80/a"),
        ] {
            assert_eq!(pieces(text), [url], "{text}");
        }
    }

    #[test]
    fn should_find_no_url_when_nothing_follows_the_scheme() {
        for text in [
            "https://",
            "https://.",
            "://a",
            "a :// b",
            "www.",
            "http://)",
        ] {
            assert_eq!(find_url(text).map(|at| &text[at]), None, "{text}");
        }
    }

    #[test]
    fn should_find_every_url_when_a_word_holds_several() {
        assert_eq!(
            pieces("<https://a.io/1> https://b.io/2)https://c.io/3\n"),
            ["https://a.io/1", "https://b.io/2", "https://c.io/3"]
        );
    }

    #[test]
    fn should_list_the_label_then_the_target_when_a_link_holds_code() {
        assert_eq!(
            pieces("[the `Doc` type](https://a.io/doc) and [top](#top)\n"),
            ["Doc", "https://a.io/doc"]
        );
        assert_eq!(pieces("![shot](img/a.png)\n"), ["img/a.png"]);
        assert_eq!(pieces("see ![shot](img/a.png)\n"), ["img/a.png"]);
    }

    #[test]
    fn should_find_paths_when_they_are_outside_backticks() {
        assert_eq!(
            pieces("Open src/nav/mod.rs:42, (~/notes) and **./run.sh**; not feat/thing.\n"),
            ["src/nav/mod.rs:42", "~/notes", "./run.sh"]
        );
        assert_eq!(pieces("at src/a.rs:4:7.\n"), ["src/a.rs:4:7"]);
    }

    #[test]
    fn should_leave_out_fractions_and_comment_markers_when_looking_for_paths() {
        assert!(pieces("scored 1.5/2.0 or 3/4\n").is_empty());
        assert!(pieces("```\n// note\n/// more\n</div>\n```\n").is_empty());
    }

    #[test]
    fn should_keep_non_ascii_text_when_pieces_hold_it() {
        assert_eq!(
            pieces("`naïve 日本` docs/résumé.md “src/é.rs” https://a.io/日本。次\n"),
            [
                "naïve 日本",
                "docs/résumé.md",
                "src/é.rs",
                "https://a.io/日本"
            ]
        );
    }

    #[test]
    fn should_keep_all_of_a_piece_when_it_is_very_long() {
        let code = "x".repeat(50_000);
        let url = format!("https://a.io/{}", "é".repeat(20_000));
        assert_eq!(pieces(&format!("`{code}` {url}.\n")), [code, url]);
    }

    #[test]
    fn should_take_urls_and_paths_when_the_block_is_fenced_code() {
        let markdown = "```sh\ncurl -o ./out.json 'https://a.io/x?y=1' --config=etc/a.toml\n\
                        git clone https://a.io/r.git && echo `date`\n```\n";
        assert_eq!(
            pieces(markdown),
            [
                "./out.json",
                "https://a.io/x?y=1",
                "etc/a.toml",
                "https://a.io/r.git"
            ]
        );
    }

    #[test]
    fn should_keep_to_the_nested_item_when_only_it_is_focused() {
        let doc = doc("- `outer`\n  - `inner`\n    - `deep`\n- `next`\n");
        let BlockKind::List { items, .. } = &doc.blocks[0].kind else {
            panic!("a list");
        };
        let item = |blocks: &[Block]| blocks[0].src.start..blocks[blocks.len() - 1].src.end;
        assert_eq!(
            collect(&doc, &[item(&items[0].blocks)]),
            ["outer", "inner", "deep"]
        );
        let BlockKind::List { items: inner, .. } = &items[0].blocks[1].kind else {
            panic!("a nested list");
        };
        assert_eq!(collect(&doc, &[item(&inner[0].blocks)]), ["inner", "deep"]);
        assert_eq!(collect(&doc, &[item(&items[1].blocks)]), ["next"]);
    }

    #[test]
    fn should_not_take_the_other_items_when_an_empty_one_is_focused() {
        let doc = doc("- `a`\n-\n- `b`\n");
        assert!(collect(&doc, &[doc.blocks[0].src.clone()]).is_empty());
    }

    #[test]
    fn should_look_in_quotes_tables_headings_and_questions() {
        assert_eq!(pieces("> [!NOTE]\n> use `a`\n"), ["a"]);
        assert_eq!(pieces("| `h` |\n|---|\n| x/y.rs |\n"), ["h", "x/y.rs"]);
        assert_eq!(pieces("# The `h` part\n"), ["h"]);
        assert_eq!(
            pieces("## Questions\n\n1. Use `a`?\n   - yes, `b`\n"),
            ["a", "b"]
        );
    }

    #[test]
    fn should_take_only_urls_when_the_block_is_html() {
        let mut found = Pieces::default();
        found.scan_html("<a href=\"https://a.io/x\">y</a> <img src='https://b.io/z'/>");
        assert_eq!(found.found, ["https://a.io/x", "https://b.io/z"]);
    }

    #[test]
    fn should_take_a_comment_only_when_it_is_focused_itself() {
        let mut doc = doc("before `a` after\n");
        let target = doc.blocks[0].src.clone();
        // An unsaved comment has an empty range inside the block it is about.
        let note = 5..5;
        doc.blocks.push(Block {
            kind: BlockKind::Annotation {
                target: target.clone(),
                kind: AnnotationKind::Comment,
                text: "try `b` in src/c.rs".into(),
                field: None,
            },
            src: note.clone(),
            id: None,
        });
        assert_eq!(collect(&doc, slice::from_ref(&target)), ["a"]);
        assert_eq!(collect(&doc, slice::from_ref(&note)), ["b", "src/c.rs"]);
        assert_eq!(collect(&doc, &[target, note]), ["a", "b", "src/c.rs"]);
    }
}
