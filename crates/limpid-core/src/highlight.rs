use crate::{doc::HlSpan, grammars, paths::Paths};
use libloading::Library;
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    ops::Range,
    path::PathBuf,
    sync::atomic::{AtomicUsize, Ordering},
};
use tree_sitter::Language;
use tree_sitter_highlight::{
    HighlightConfiguration, HighlightEvent, Highlighter as TreeSitterHighlighter,
};
use tree_sitter_language::LanguageFn;

struct Grammar {
    // A Language points into the shared object, so it must outlive the config.
    config: HighlightConfiguration,
    _library: Option<Library>,
}

static CONSTRUCTED: AtomicUsize = AtomicUsize::new(0);

/// Compiled grammars, cached per language for the life of the value. Parse
/// trees are dropped after each call. Build one per process and reuse it.
pub struct Highlighter {
    directory: Option<PathBuf>,
    aliases: HashMap<String, String>,
    enabled: Option<BTreeSet<String>>,
    loaded: HashMap<String, Option<Grammar>>,
    classes: Vec<String>,
    configured_count: usize,
}

/// One step of a highlight run over the source.
enum Step {
    Source(Range<usize>),
    Open(usize),
    Close,
}

impl Default for Highlighter {
    fn default() -> Self {
        Self::new()
    }
}

/// The spans of `source` in `language`, as byte ranges plus the class name
/// without the `hl-` prefix. Spans nest: an inner span follows its outer one.
/// An unknown, disabled or broken grammar yields no spans.
pub fn highlight_spans(language: &str, source: &str, highlighter: &mut Highlighter) -> Vec<HlSpan> {
    highlighter.spans(language, source)
}

impl Highlighter {
    /// How many highlighters this process has built. Tests use it to prove a
    /// code path never reaches for one.
    pub fn constructed_count() -> usize {
        CONSTRUCTED.load(Ordering::SeqCst)
    }

    pub fn new() -> Self {
        Self::with_paths(&Paths::default())
    }

    pub fn with_paths(paths: &Paths) -> Self {
        CONSTRUCTED.fetch_add(1, Ordering::SeqCst);
        let aliases: HashMap<String, String> = grammars::catalog()
            .map(|catalog| {
                catalog
                    .grammars
                    .into_iter()
                    .flat_map(|grammar| {
                        let name = grammar.name;
                        std::iter::once((name.clone(), name.clone())).chain(
                            grammar
                                .aliases
                                .into_iter()
                                .map(move |alias| (alias, name.clone())),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        // A configured grammar list limits which languages highlight; an
        // unreadable config leaves every installed grammar available.
        let enabled = paths
            .config_dir()
            .and_then(|dir| crate::settings::Settings::load_from(&dir).ok())
            .map(|settings| {
                settings
                    .highlight
                    .grammars
                    .iter()
                    .filter_map(|name| aliases.get(&name.to_ascii_lowercase()).cloned())
                    .collect::<BTreeSet<_>>()
            });
        Self {
            directory: paths.data_dir().map(|dir| grammars::grammar_dir(&dir)),
            aliases,
            enabled,
            loaded: HashMap::new(),
            classes: Vec::new(),
            configured_count: 0,
        }
    }

    /// See [`highlight_spans`].
    pub fn spans(&mut self, language: &str, source: &str) -> Vec<HlSpan> {
        let Some(steps) = self.run(language, source) else {
            return Vec::new();
        };
        let mut spans: Vec<HlSpan> = Vec::new();
        let mut open: Vec<usize> = Vec::new();
        let mut position = 0;
        for step in steps {
            match step {
                Step::Source(range) => position = range.end,
                Step::Open(class) => {
                    open.push(spans.len());
                    spans.push(HlSpan {
                        range: position..position,
                        class: self.classes[class].clone(),
                    });
                }
                Step::Close => {
                    if let Some(index) = open.pop() {
                        spans[index].range.end = position;
                    }
                }
            }
        }
        spans.retain(|span| !span.range.is_empty());
        spans
    }

    /// Highlight `source`, or `None` when the language has no usable grammar.
    fn run(&mut self, language: &str, source: &str) -> Option<Vec<Step>> {
        let name = self.aliases.get(&language.to_ascii_lowercase())?.clone();
        if self
            .enabled
            .as_ref()
            .is_some_and(|enabled| !enabled.contains(&name))
        {
            return None;
        }
        if !self.loaded.contains_key(&name) {
            self.loaded.insert(name.clone(), self.load(&name).ok());
        }
        // Injected grammars load lazily: only a language that an injection in
        // this source actually asks for is loaded. A Rust grammar can inject a
        // dozen languages, and compiling the SQL queries alone costs about
        // 15 MiB, so loading them on the chance a string is SQL is not worth it.
        // When a run meets an injection whose grammar is not loaded yet, the
        // grammar is loaded and the run repeats; each language loads once per
        // process, so the repeat happens at most once per injected language.
        loop {
            self.configure_loaded();
            let (steps, missing) = self.run_loaded(&name, source)?;
            let unloaded = missing
                .into_iter()
                .filter(|canonical| !self.loaded.contains_key(canonical))
                .collect::<BTreeSet<_>>();
            if unloaded.is_empty() {
                return Some(steps);
            }
            for canonical in unloaded {
                let grammar = self.load(&canonical).ok();
                self.loaded.insert(canonical, grammar);
            }
        }
    }

    /// One highlight run over the grammars loaded so far. Returns the steps
    /// and the canonical names of injected languages the run asked for that
    /// were not loaded.
    fn run_loaded(&self, name: &str, source: &str) -> Option<(Vec<Step>, Vec<String>)> {
        let grammar = self.loaded.get(name).and_then(Option::as_ref)?;
        let missing = std::cell::RefCell::new(Vec::new());
        let mut tree_sitter = TreeSitterHighlighter::new();
        let events = tree_sitter
            .highlight(&grammar.config, source.as_bytes(), None, |injected| {
                let canonical = self.aliases.get(&injected.to_ascii_lowercase())?;
                match self.loaded.get(canonical) {
                    Some(Some(loaded)) => Some(&loaded.config),
                    Some(None) => None,
                    None => {
                        missing.borrow_mut().push(canonical.clone());
                        None
                    }
                }
            })
            .ok()?;
        let mut steps = Vec::new();
        for event in events {
            steps.push(match event.ok()? {
                HighlightEvent::Source { start, end } => Step::Source(start..end),
                HighlightEvent::HighlightStart(highlight) => Step::Open(highlight.0),
                HighlightEvent::HighlightEnd => Step::Close,
            });
        }
        Some((steps, missing.into_inner()))
    }

    fn configure_loaded(&mut self) {
        if self.configured_count == self.loaded.len() {
            return;
        }
        let names = self
            .loaded
            .values()
            .filter_map(Option::as_ref)
            .flat_map(|grammar| grammar.config.names().iter().map(|name| name.to_string()))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        for grammar in self.loaded.values_mut().filter_map(Option::as_mut) {
            grammar.config.configure(&names);
        }
        self.classes = names
            .iter()
            .map(|name| {
                name.chars()
                    .map(|ch| if ch == '.' || ch == '_' { '-' } else { ch })
                    .collect()
            })
            .collect();
        self.configured_count = self.loaded.len();
    }

    fn load(&self, name: &str) -> Result<Grammar, Box<dyn std::error::Error>> {
        self.load_installed(name)
            .or_else(|error| builtin(name).ok_or(error))
    }

    fn load_installed(&self, name: &str) -> Result<Grammar, Box<dyn std::error::Error>> {
        let root = self.directory.as_ref().ok_or("no grammar directory")?;
        let path = grammars::library_path(root, name);
        // SAFETY: grammars sync builds these shared objects from pinned Tree-sitter
        // sources. The Library is retained while its Language and config are used.
        let library = unsafe { Library::new(path)? };
        let symbol_name = format!("tree_sitter_{}", name.replace('-', "_"));
        let language = unsafe {
            let symbol =
                library.get::<unsafe extern "C" fn() -> *const ()>(symbol_name.as_bytes())?;
            Language::new(LanguageFn::from_raw(*symbol))
        };
        let queries = root.join(name);
        let highlights = fs::read_to_string(queries.join("highlights.scm"))?;
        let injections = fs::read_to_string(queries.join("injections.scm")).unwrap_or_default();
        let config = HighlightConfiguration::new(language, name, &highlights, &injections, "")?;
        Ok(Grammar {
            config,
            _library: Some(library),
        })
    }
}

#[cfg(feature = "builtin-grammars")]
fn builtin(name: &str) -> Option<Grammar> {
    let typescript_highlights;
    let (language, highlights, injections): (LanguageFn, &str, &str) = match name {
        "c-sharp" => (
            tree_sitter_c_sharp::LANGUAGE,
            tree_sitter_c_sharp::HIGHLIGHTS_QUERY,
            "",
        ),
        "javascript" => (
            tree_sitter_javascript::LANGUAGE,
            tree_sitter_javascript::HIGHLIGHT_QUERY,
            tree_sitter_javascript::INJECTIONS_QUERY,
        ),
        "typescript" => {
            typescript_highlights = format!(
                "{}\n{}",
                tree_sitter_typescript::HIGHLIGHTS_QUERY,
                tree_sitter_javascript::HIGHLIGHT_QUERY
            );
            (
                tree_sitter_typescript::LANGUAGE_TYPESCRIPT,
                &typescript_highlights,
                "",
            )
        }
        "python" => (
            tree_sitter_python::LANGUAGE,
            tree_sitter_python::HIGHLIGHTS_QUERY,
            "",
        ),
        "json" => (
            tree_sitter_json::LANGUAGE,
            tree_sitter_json::HIGHLIGHTS_QUERY,
            "",
        ),
        "toml" => (
            tree_sitter_toml_ng::LANGUAGE,
            tree_sitter_toml_ng::HIGHLIGHTS_QUERY,
            "",
        ),
        "powershell" => (
            tree_sitter_powershell::LANGUAGE,
            tree_sitter_powershell::HIGHLIGHTS_QUERY,
            "",
        ),
        "bash" => (
            tree_sitter_bash::LANGUAGE,
            tree_sitter_bash::HIGHLIGHT_QUERY,
            "",
        ),
        _ => return None,
    };
    let config =
        HighlightConfiguration::new(language.into(), name, highlights, injections, "").ok()?;
    Some(Grammar {
        config,
        _library: None,
    })
}

#[cfg(not(feature = "builtin-grammars"))]
fn builtin(_name: &str) -> Option<Grammar> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn loaded_names(highlighter: &Highlighter) -> BTreeSet<String> {
        highlighter
            .loaded
            .iter()
            .filter(|(_, grammar)| grammar.is_some())
            .map(|(name, _)| name.clone())
            .collect()
    }

    #[test]
    fn should_load_only_the_fence_language_when_no_injection_occurs() {
        let mut highlighter = Highlighter::new();
        if highlighter.load("rust").is_err() {
            eprintln!("skipping: no rust grammar installed");
            return;
        }
        let spans = highlighter.spans("rust", "fn main() { let x = 1; }");
        assert!(!spans.is_empty());
        assert_eq!(
            loaded_names(&highlighter),
            BTreeSet::from(["rust".to_owned()]),
            "a Rust snippet without injections must not load the languages Rust can inject"
        );
    }

    #[test]
    fn should_load_an_injected_language_when_the_source_injects_it() {
        let mut highlighter = Highlighter::new();
        if highlighter.load("markdown").is_err() || highlighter.load("rust").is_err() {
            eprintln!("skipping: markdown or rust grammar not installed");
            return;
        }
        let spans = highlighter.spans("markdown", "# Title\n\n```rust\nfn main() {}\n```\n");
        assert!(spans.iter().any(|span| span.class.starts_with("keyword")));
        assert!(loaded_names(&highlighter).contains("rust"));
    }

    #[test]
    fn should_give_no_spans_when_the_grammar_is_missing_or_the_fence_unknown() {
        let mut highlighter = Highlighter::new();
        assert!(highlighter.spans("unknown-language", "<script>").is_empty());
        highlighter.directory = None;
        #[cfg(not(feature = "builtin-grammars"))]
        assert!(highlighter.spans("python", "print('hi')").is_empty());
    }

    const BUILTIN_SAMPLES: [(&str, &str); 8] = [
        ("cs", "class A { int x = 1; }"),
        ("js", "const x = 1;"),
        ("ts", "let x: number = 1;"),
        ("py", "def f(): return 1"),
        ("json", "{\"a\": 1}"),
        ("toml", "a = 1"),
        ("powershell", "$x = 1"),
        ("bash", "echo \"hi\""),
    ];

    #[cfg(feature = "builtin-grammars")]
    #[test]
    fn builtin_languages_highlight_without_a_grammar_dir() {
        let mut highlighter = Highlighter::new();
        highlighter.directory = None;
        highlighter.enabled = None;
        for (language, source) in BUILTIN_SAMPLES {
            let spans = highlighter.spans(language, source);
            assert!(!spans.is_empty(), "{language}");
        }
    }

    #[cfg(not(feature = "builtin-grammars"))]
    #[test]
    fn languages_are_plain_without_builtin_grammars_or_a_grammar_dir() {
        let mut highlighter = Highlighter::new();
        highlighter.directory = None;
        highlighter.enabled = None;
        for (language, source) in BUILTIN_SAMPLES {
            let spans = highlighter.spans(language, source);
            assert!(spans.is_empty(), "{language}: {spans:?}");
        }
    }

    #[test]
    fn broken_shared_object_falls_back_to_plain_code() {
        let root = std::env::temp_dir().join(format!("limpid-bad-grammar-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        fs::write(
            grammars::library_path(&root, "rust"),
            b"not a shared object",
        )
        .unwrap();
        let mut highlighter = Highlighter::new();
        highlighter.directory = Some(root.clone());
        assert!(highlighter.spans("rust", "fn main() {}").is_empty());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn configured_grammar_list_disables_other_languages() {
        let mut highlighter = Highlighter::new();
        highlighter.enabled = Some(BTreeSet::from(["rust".to_owned()]));
        if highlighter
            .directory
            .as_ref()
            .is_some_and(|dir| grammars::library_path(dir, "python").is_file())
        {
            let spans = highlighter.spans("python", "print('hi')");
            assert!(spans.is_empty(), "{spans:?}");
        }
    }

    #[test]
    fn should_highlight_rust_by_its_alias_when_the_grammar_is_installed() {
        let mut highlighter = Highlighter::new();
        let installed = highlighter
            .directory
            .as_ref()
            .is_some_and(|dir| grammars::library_path(dir, "rust").is_file());
        if installed {
            assert!(!highlighter.spans("rs", "fn main() {}").is_empty());
        }
    }

    #[test]
    fn installed_default_queries_compile() {
        let highlighter = Highlighter::new();
        let Some(directory) = &highlighter.directory else {
            return;
        };
        let defaults = crate::settings::Highlight::default();
        let mut failures = Vec::new();
        for name in defaults.grammars {
            if grammars::library_path(directory, &name).is_file()
                && let Err(error) = highlighter.load(&name)
            {
                failures.push(format!("{name}: {error}"));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    fn assert_fn_keyword(highlighter: &mut Highlighter, language: &str, source: &str) {
        let spans = highlighter.spans(language, source);
        assert!(
            spans.iter().any(|span| span.class == "keyword-function"
                && source[span.range.clone()].ends_with("fn")),
            "{spans:?}"
        );
    }

    #[test]
    fn rust_macro_body_is_highlighted_when_installed() {
        let mut highlighter = Highlighter::new();
        if !highlighter
            .directory
            .as_ref()
            .is_some_and(|dir| grammars::library_path(dir, "rust").is_file())
        {
            return;
        }
        assert_fn_keyword(
            &mut highlighter,
            "rust",
            "macro_rules! make { () => { fn generated() {} }; }",
        );
    }

    #[test]
    fn markdown_fence_injects_its_installed_language() {
        let mut highlighter = Highlighter::new();
        if !highlighter.directory.as_ref().is_some_and(|dir| {
            grammars::library_path(dir, "markdown").is_file()
                && grammars::library_path(dir, "rust").is_file()
        }) {
            return;
        }
        assert_fn_keyword(&mut highlighter, "markdown", "```rust\nfn main() {}\n```");
    }
}
