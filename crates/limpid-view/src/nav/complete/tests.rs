use super::*;
use std::{
    collections::BTreeMap,
    sync::{Condvar, Mutex},
};

/// A file system in memory: each directory's entries, `/` after directories.
#[derive(Default)]
struct Fake {
    directories: BTreeMap<PathBuf, Vec<String>>,
    truncated: bool,
}

impl Fake {
    fn new(directories: &[(&str, &[&str])]) -> Self {
        Self {
            directories: directories
                .iter()
                .map(|(dir, names)| {
                    let names = names.iter().map(|name| (*name).to_owned()).collect();
                    (PathBuf::from(dir), names)
                })
                .collect(),
            truncated: false,
        }
    }

    fn entries(&self, dir: &Path) -> impl Iterator<Item = Entry> + '_ {
        // Path equality ignores a trailing separator.
        let names = self.directories.get(dir);
        names.into_iter().flatten().map(|name| Entry {
            name: name.trim_end_matches('/').to_owned(),
            is_dir: name.ends_with('/'),
        })
    }
}

impl Lister for Fake {
    fn list(&self, dir: &Path, _limit: usize, wanted: &dyn Fn(&str) -> bool) -> Listing {
        Listing {
            entries: self
                .entries(dir)
                .filter(|entry| wanted(&entry.name))
                .collect(),
            truncated: self.truncated,
        }
    }

    fn exists(&self, path: &Path) -> bool {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name()) else {
            return false;
        };
        self.entries(dir)
            .any(|entry| entry.name.as_str() == name.to_string_lossy())
    }
}

/// Answers nothing until it is opened, as a stalled mount.
#[derive(Default)]
struct Stalled {
    open: Mutex<bool>,
    opened: Condvar,
    inner: Fake,
    calls: AtomicUsize,
}

impl Stalled {
    fn release(&self) {
        *self.open.lock().unwrap() = true;
        self.opened.notify_all();
    }
}

impl Lister for Stalled {
    fn list(&self, dir: &Path, limit: usize, wanted: &dyn Fn(&str) -> bool) -> Listing {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let mut open = self.open.lock().unwrap();
        while !*open {
            open = self.opened.wait(open).unwrap();
        }
        drop(open);
        self.inner.list(dir, limit, wanted)
    }

    fn exists(&self, path: &Path) -> bool {
        self.inner.exists(path)
    }
}

fn base() -> PathBase {
    PathBase {
        cwd: "/work".into(),
        beside: None,
        home: Some("/home/me".into()),
    }
}

struct Line {
    line: LineEditor,
    completer: Completer,
}

impl Line {
    fn new(lister: impl Lister + 'static) -> Self {
        Self::shared(Arc::new(lister))
    }

    fn shared(lister: Arc<dyn Lister>) -> Self {
        let mut completer = Completer::default().with_lister(lister);
        completer.set_base(base());
        Self {
            line: LineEditor::default(),
            completer,
        }
    }

    fn set(&mut self, text: &str) -> &mut Self {
        self.line.set_text(text);
        self.completer.line_changed(self.line.text());
        self
    }

    /// A key that types `text`.
    fn key(&mut self, text: &str) {
        self.completer.insert(&mut self.line, text);
    }

    /// Wait for the answer of a lister that will give one.
    fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while self.completer.tick_period().is_some() {
            assert!(Instant::now() < deadline, "the read did not end");
            self.completer.tick(&mut self.line);
            std::thread::yield_now();
        }
    }

    fn press(&mut self, backward: bool) -> &str {
        self.completer.tab(&mut self.line, backward);
        self.settle();
        self.line.text()
    }

    fn tab(&mut self) -> &str {
        self.press(false)
    }

    fn back(&mut self) -> &str {
        self.press(true)
    }

    fn popup(&self) -> Option<Popup<'_>> {
        self.completer.popup(self.line.text())
    }

    fn names(&self) -> Vec<&str> {
        match self.popup() {
            Some(Popup::Names { names, .. }) => names.iter().map(String::as_str).collect(),
            _ => Vec::new(),
        }
    }
}

/// The candidates for the end of `line`.
fn names_for(line: &str, lister: &dyn Lister, base: &PathBase) -> Vec<String> {
    let LineContext::Path { start, kind } = line_context(line) else {
        panic!("{line} takes no path");
    };
    candidates(&PathRequest::new(line, start, kind, base), lister).names
}

fn work(names: &[&str]) -> Fake {
    Fake::new(&[("/work", names)])
}

#[test]
fn should_complete_at_once_when_one_name_matches() {
    let mut line = Line::new(work(&["plan.md", "notes.md"]));
    assert_eq!(line.set("e pl").tab(), "e plan.md");
    assert_eq!(line.popup(), None);
    assert_eq!(line.tab(), "e plan.md", "already whole");
}

#[test]
fn should_descend_when_tab_follows_a_completed_directory() {
    let fake = Fake::new(&[
        ("/work", &["docs/"]),
        ("/work/docs", &["deep/"]),
        ("/work/docs/deep", &["plan.md"]),
    ]);
    let mut line = Line::new(fake);
    assert_eq!(line.set("e d").tab(), "e docs/");
    assert_eq!(line.tab(), "e docs/deep/");
    assert_eq!(line.tab(), "e docs/deep/plan.md");
}

#[test]
fn should_extend_to_the_common_prefix_then_cycle_back_to_what_was_typed() {
    let mut line = Line::new(work(&["plan-a.md", "plan-b.md", "zzz.md"]));
    assert_eq!(line.set("e p").tab(), "e plan-");
    assert!(matches!(
        line.popup(),
        Some(Popup::Names { selected: None, .. })
    ));
    assert_eq!(line.names(), ["plan-a.md", "plan-b.md"]);
    assert_eq!(line.tab(), "e plan-a.md");
    assert_eq!(line.tab(), "e plan-b.md");
    assert_eq!(line.tab(), "e p", "what was typed");
    assert_eq!(line.tab(), "e plan-a.md");
    assert_eq!(line.back(), "e p");
    assert_eq!(line.back(), "e plan-b.md");
}

#[test]
fn should_cycle_at_once_when_the_prefix_cannot_grow() {
    let mut line = Line::new(work(&["a.md", "b.md"]));
    assert_eq!(line.set("e ").tab(), "e a.md");
    assert!(matches!(
        line.popup(),
        Some(Popup::Names {
            selected: Some(0),
            ..
        })
    ));
}

/// Every key that types a separator here: `\\` is one only on Windows.
fn separators() -> impl Iterator<Item = &'static str> {
    ["/", "\\"]
        .into_iter()
        .filter(|key| key.chars().all(is_separator))
}

fn nested() -> Fake {
    Fake::new(&[
        ("/work", &["docs/", "done/", "dune.md"]),
        ("/work/docs", &["a.md", "b.md"]),
        ("/work/done", &[]),
    ])
}

#[test]
fn should_accept_a_cycled_directory_when_a_separator_is_typed() {
    for separator in separators() {
        let mut line = Line::new(nested());
        assert_eq!(line.set("e d").tab(), "e docs/");
        line.key(separator);
        assert_eq!(line.line.text(), "e docs/");
        assert_eq!(line.popup(), None, "the cycle is over");
        assert_eq!(line.tab(), "e docs/a.md", "Tab descends");
        line.set("e d").back();
        line.press(true);
        assert_eq!(line.back(), "e docs/", "backwards too");
        line.key(separator);
        assert_eq!(line.line.text(), "e docs/");
    }
}

#[test]
fn should_accept_a_single_directory_once_when_a_separator_is_typed() {
    for separator in separators() {
        for (typed, completed) in [
            ("e doc", "e docs/"),
            ("cd doc", "cd docs/"),
            ("arga doc", "arga docs/"),
            ("cd ~", "cd ~/"),
            ("cd ..", "cd ../"),
            ("e docs/..", "e docs/../"),
        ] {
            let mut line = Line::new(nested());
            assert_eq!(line.set(typed).tab(), completed);
            line.key(separator);
            assert_eq!(line.line.text(), completed);
            line.key(separator);
            assert_eq!(line.line.text(), format!("{completed}{separator}"));
        }
    }
}

#[test]
fn should_still_accept_the_directory_when_the_next_tab_found_nothing_or_is_reading() {
    let mut line = Line::new(nested());
    assert_eq!(line.set("e don").tab(), "e done/");
    line.tab();
    assert_eq!(line.popup(), Some(Popup::Notice("no matches")));
    line.key("/");
    assert_eq!(line.line.text(), "e done/");
    assert_eq!(line.popup(), None);

    let stalled = Arc::new(Stalled::default());
    let mut line = Line::shared(stalled.clone());
    assert_eq!(line.set("cd ~").tab(), "cd ~/");
    line.completer.tab(&mut line.line, false);
    line.key("/");
    assert_eq!(line.line.text(), "cd ~/");
    assert_eq!(line.completer.tick_period(), None);
    stalled.release();
}

#[test]
fn should_accept_the_directory_when_the_cycle_inside_it_came_back_round() {
    let mut line = Line::new(nested());
    assert_eq!(line.set("e doc").tab(), "e docs/");
    for wanted in ["e docs/a.md", "e docs/b.md", "e docs/"] {
        assert_eq!(line.tab(), wanted);
    }
    line.key("/");
    assert_eq!(line.line.text(), "e docs/");
}

#[test]
fn should_type_a_separator_that_follows_anything_but_a_completed_directory() {
    let mut line = Line::new(nested());
    for (start, wanted) in [
        ("e ", "e //x"),
        ("e docs/", "e docs///x"),
        ("cd ../", "cd ..///x"),
    ] {
        line.set(start);
        for key in ["/", "/", "x"] {
            line.key(key);
        }
        assert_eq!(line.line.text(), wanted);
    }
    assert_eq!(line.set("e du").tab(), "e dune.md");
    line.key("/");
    assert_eq!(line.line.text(), "e dune.md/", "after a file");

    // Cycling back to a directory the user typed.
    line.set("e docs/");
    for wanted in ["e docs/a.md", "e docs/b.md", "e docs/"] {
        assert_eq!(line.tab(), wanted);
    }
    line.key("/");
    assert_eq!(line.line.text(), "e docs//");

    // Deleting the separator and typing it again makes it the user's.
    assert_eq!(line.set("e doc").tab(), "e docs/");
    line.set("e docs");
    line.key("/");
    line.key("/");
    assert_eq!(line.line.text(), "e docs//");

    // As does the line closing and the same text being pasted.
    assert_eq!(line.set("e doc").tab(), "e docs/");
    line.completer.reset();
    line.line.set_text("e docs/");
    line.key("/");
    assert_eq!(line.line.text(), "e docs//");

    assert_eq!(line.set("e doc").tab(), "e docs/");
    line.key("x");
    assert_eq!(line.line.text(), "e docs/x", "other keys type");
    #[cfg(unix)]
    {
        assert_eq!(line.set("e doc").tab(), "e docs/");
        line.key("\\");
        assert_eq!(line.line.text(), "e docs/\\", "not a separator here");
    }
}

#[test]
fn should_start_from_the_last_name_when_shift_tab_is_first() {
    let mut line = Line::new(work(&["plan-a.md", "plan-b.md"]));
    assert_eq!(line.set("e p").back(), "e plan-b.md");
    assert_eq!(line.back(), "e plan-a.md");
    assert_eq!(line.back(), "e p");
}

#[test]
fn should_end_the_cycle_when_the_line_is_edited() {
    let mut line = Line::new(Fake::new(&[
        ("/work", &["docs/", "done/"]),
        ("/work/docs", &["plan.md"]),
    ]));
    assert_eq!(line.set("e do").tab(), "e docs/");
    line.set("e docs/p");
    assert_eq!(line.popup(), None);
    assert_eq!(line.tab(), "e docs/plan.md");
}

#[test]
fn should_say_so_and_leave_the_line_when_nothing_matches() {
    let mut line = Line::new(work(&["a.md"]));
    assert_eq!(line.set("e zz").tab(), "e zz");
    assert_eq!(line.popup(), Some(Popup::Notice("no matches")));
    line.set("e z");
    assert_eq!(line.popup(), None);
    assert_eq!(line.set("e nowhere/").tab(), "e nowhere/", "no directory");
    assert_eq!(line.popup(), Some(Popup::Notice("no matches")));
}

#[test]
fn should_offer_only_directories_for_every_name_of_cd() {
    for word in ["cd", "chd", "chdir", "lcd", "lch", "lchdir"] {
        let mut line = Line::new(work(&["docs.md", "docs/"]));
        assert_eq!(
            line.set(&format!("{word} d")).tab(),
            format!("{word} docs/")
        );
    }
}

#[test]
fn should_offer_directories_and_openable_files_first_things_first() {
    let fake = work(&[
        "b.md",
        "a.txt",
        "c.html",
        "Zeta/",
        "A.MD",
        "alpha/",
        ".hidden.md",
        ".git/",
        "noext",
    ]);
    for word in ["e", "edit", "arga", "argadd", "argd", "argdelete"] {
        assert_eq!(
            names_for(&format!("{word} "), &fake, &base()),
            ["alpha/", "Zeta/", "A.MD", "b.md"],
            "{word}"
        );
    }
    assert_eq!(names_for("e .", &fake, &base()), [".git/", ".hidden.md"]);
}

#[test]
fn should_keep_the_prefix_exactly_as_typed() {
    let fake = || {
        Fake::new(&[
            ("/home/me/notes", &["plan.md"]),
            ("/work/../up", &["plan.md"]),
            ("/work/./here", &["plan.md"]),
            ("/abs//twice", &["plan.md"]),
            ("/work/my notes", &["plan.md"]),
        ])
    };
    for prefix in ["~/notes/", "../up/", "./here/", "/abs//twice/", "my notes/"] {
        let mut line = Line::new(fake());
        let wanted = format!("  ::e   {prefix}plan.md");
        assert_eq!(line.set(&format!("  ::e   {prefix}p")).tab(), wanted);
    }
}

#[test]
fn should_complete_a_bare_tilde_to_home_without_reading_anything() {
    let stalled = Arc::new(Stalled::default());
    let mut line = Line::shared(stalled.clone());
    assert_eq!(line.set("cd ~").tab(), "cd ~/");
    assert_eq!(line.set("e~").tab(), "e~/");
    assert_eq!(stalled.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn should_complete_two_dots_to_the_parent() {
    let mut line = Line::new(Fake::default());
    assert_eq!(line.set("cd ..").tab(), "cd ../");
    assert_eq!(line.set("cd..").tab(), "cd../");
    assert_eq!(line.set("e a/..").tab(), "e a/../");
}

#[test]
fn should_fall_back_to_matching_without_case_and_rewrite_the_component() {
    let mut line = Line::new(work(&["README.md", "Read/", "x.md"]));
    assert_eq!(line.set("e readm").tab(), "e README.md");
    assert_eq!(line.set("e read").tab(), "e Read/", "no shorter than typed");
    assert_eq!(line.names(), ["Read/", "README.md"]);
    assert_eq!(line.set("e REA").tab(), "e README.md", "exact case wins");
}

#[test]
fn should_rewrite_the_case_when_the_names_agree_on_it() {
    let mut line = Line::new(work(&["PLAN-a.md", "PLAN-b.md"]));
    assert_eq!(line.set("e plan-").tab(), "e PLAN-");
    assert_eq!(line.tab(), "e PLAN-a.md");
}

#[test]
fn should_ignore_an_exact_case_match_that_cannot_be_opened() {
    assert_eq!(
        names_for("e re", &work(&["recipe.txt", "README.md"]), &base()),
        ["README.md"]
    );
}

#[test]
fn should_cut_the_common_prefix_on_a_character_boundary() {
    let prefix = |names: &[&str]| {
        let names: Vec<String> = names.iter().map(|name| (*name).to_owned()).collect();
        common_prefix(&names).to_owned()
    };
    assert_eq!(prefix(&["caf\u{e9}.md", "caf\u{e8}.md"]), "caf");
    assert_eq!(prefix(&["日本.md", "日誌.md"]), "日");
    assert_eq!(prefix(&["a", "ab", "abc"]), "a");
    assert_eq!(prefix(&["abc", "ab", "a"]), "a");
    assert_eq!(prefix(&["x", "y"]), "");
    assert_eq!(prefix(&[]), "");
    let mut line = Line::new(work(&["日本.md", "日誌.md"]));
    assert_eq!(line.set("e ").tab(), "e 日");
}

#[test]
fn should_match_without_case_when_folding_changes_the_length() {
    assert!(starts_with_folded("\u{130}stanbul", "i\u{307}s"));
    assert!(starts_with_folded("STRASSE", "strasse"));
    assert!(!starts_with_folded("a", "ab"));
    let mut line = Line::new(work(&["\u{130}stanbul.md"]));
    assert_eq!(line.set("e i").tab(), "e \u{130}stanbul.md");
}

#[test]
fn should_skip_names_the_line_cannot_say() {
    let fake = work(&[
        " lead.md",
        "new\nline.md",
        "bell\u{7}.md",
        "sep\u{2028}.md",
        "~/",
        "#/",
        "-/",
        "a b.md",
        "trail /",
    ]);
    assert_eq!(
        names_for("e ", &fake, &base()),
        ["#/", "-/", "trail /", "a b.md"]
    );
    assert!(
        names_for("e ./", &fake, &base()).contains(&" lead.md".to_owned()),
        "said with a prefix"
    );
    assert_eq!(names_for("cd ./~", &fake, &base()), ["~/"]);
    let mut line = Line::new(work(&["my notes.md", "my plan.md"]));
    assert_eq!(line.set("e m").tab(), "e my ");
    assert_eq!(line.tab(), "e my notes.md");
}

#[test]
fn should_look_beside_the_page_for_what_the_working_directory_lacks() {
    let fake = Fake::new(&[
        ("/work", &["both.md", "cwd.md", "same/"]),
        ("/page", &["both.md", "beside.md", "same/"]),
    ]);
    let base = PathBase {
        beside: Some("/page/shown.md".into()),
        ..base()
    };
    assert_eq!(
        names_for("e ", &fake, &base),
        ["same/", "beside.md", "both.md", "cwd.md"]
    );
    assert_eq!(
        names_for("cd ", &fake, &base),
        ["same/"],
        ":cd never looks beside the page"
    );
    assert!(names_for("e /none/", &fake, &base).is_empty());
}

#[test]
fn should_not_offer_a_name_beside_the_page_that_the_working_directory_hides() {
    // `:e plan.md` would open the working directory's `plan.md`, a directory.
    let fake = Fake::new(&[("/work", &["plan.md/"]), ("/page", &["plan.md"])]);
    let base = PathBase {
        beside: Some("/page/shown.md".into()),
        ..base()
    };
    assert_eq!(names_for("e p", &fake, &base), ["plan.md/"]);
}

#[test]
fn should_offer_command_names_while_the_cursor_is_in_the_word() {
    let mut line = Line::new(Fake::default());
    assert_eq!(line.set("argd").tab(), "argdelete");
    assert_eq!(line.set(" :rec").tab(), " :recent");
    assert_eq!(line.set("clea").tab(), "clearjumps");
    assert_eq!(line.set("e").tab(), "edit", "the prefix cannot grow: cycle");
    assert_eq!(line.names(), ["edit", "exit", "export"]);
    assert_eq!(line.set("unsen").tab(), "unsen");
    assert_eq!(line.popup(), Some(Popup::Notice("no matches")));
    let mut own = Line::new(Fake::default());
    own.completer = std::mem::take(&mut own.completer).with_extra_names(&["unsent"]);
    assert_eq!(own.set("uns").tab(), "unsent");
}

#[test]
fn should_do_nothing_when_the_command_takes_no_path() {
    let stalled = Arc::new(Stalled::default());
    let mut line = Line::shared(stalled.clone());
    for text in ["!ls ", "!", "b no", "b#", "q!", "w x", "nope x", "e! x"] {
        assert_eq!(line.set(text).tab(), text);
        assert_eq!(line.popup(), None, "{text}");
    }
    assert_eq!(stalled.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn should_not_treat_a_truncated_listing_as_complete() {
    let truncated = |names| Fake {
        truncated: true,
        ..work(names)
    };
    let mut line = Line::new(truncated(&["plan-a.md", "plan-b.md"]));
    assert_eq!(line.set("e p").tab(), "e plan-a.md", "not `plan-`");
    assert!(matches!(
        line.popup(),
        Some(Popup::Names {
            truncated: true,
            ..
        })
    ));
    let mut line = Line::new(truncated(&["plan.md"]));
    assert_eq!(line.set("e p").tab(), "e plan.md");
    assert!(line.popup().is_some(), "there may be others");
    assert_eq!(line.tab(), "e p");
    let mut line = Line::new(truncated(&[]));
    assert_eq!(line.set("e p").tab(), "e p");
    assert_eq!(line.popup(), Some(Popup::Notice(NO_MATCHES_READ)));
}

#[test]
fn should_drop_the_answer_when_the_line_changed_meanwhile() {
    let stalled = Arc::new(Stalled {
        inner: work(&["plan.md"]),
        ..Stalled::default()
    });
    let mut line = Line::shared(stalled.clone());
    line.set("e pl");
    line.completer.tab(&mut line.line, false);
    assert!(line.completer.tick_period().is_some());
    line.set("e pla");
    assert_eq!(line.completer.tick_period(), None, "nothing to wait for");
    stalled.release();
    line.settle();
    assert_eq!(line.line.text(), "e pla");

    // Even when the line was changed without telling the completer.
    line.completer.tab(&mut line.line, false);
    line.line.set_text("e other");
    line.settle();
    assert_eq!(line.line.text(), "e other");
}

#[test]
fn should_stay_usable_with_few_threads_when_a_mount_never_answers() {
    let stalled = Arc::new(Stalled::default());
    let mut line = Line::shared(stalled.clone());
    for round in 0..50 {
        line.set(&format!("e p{round}"));
        for _ in 0..5 {
            line.completer.tab(&mut line.line, false);
            line.completer.tick(&mut line.line);
        }
        assert_eq!(line.line.text(), format!("e p{round}"));
        assert!(line.completer.readers.running.load(Ordering::SeqCst) <= READER_LIMIT);
    }
    assert_eq!(line.popup(), Some(Popup::Notice(BUSY)));
    assert_eq!(line.completer.tick_period(), None);
    line.set("rec");
    assert_eq!(line.tab(), "recent", "names need no directory");
    assert!(stalled.calls.load(Ordering::SeqCst) <= READER_LIMIT);

    stalled.release();
    let deadline = Instant::now() + Duration::from_secs(20);
    while line.completer.readers.running.load(Ordering::SeqCst) > 0 {
        assert!(Instant::now() < deadline, "threads end once they can");
        std::thread::yield_now();
    }
    assert_eq!(line.set("e p").tab(), "e p");
    assert_eq!(line.popup(), Some(Popup::Notice("no matches")));
}

#[test]
fn should_say_it_is_reading_and_poll_less_when_a_read_is_slow() {
    let stalled = Arc::new(Stalled::default());
    let mut line = Line::shared(stalled.clone());
    line.set("e p");
    line.completer.tab(&mut line.line, false);
    assert_eq!(line.completer.tick_period(), Some(TICK_INTERVAL));
    let State::Reading(reading) = &mut line.completer.state else {
        panic!("reading");
    };
    reading.since = Instant::now().checked_sub(SLOW_READ_AFTER).unwrap();
    assert!(line.completer.tick(&mut line.line), "repaint to say so");
    assert!(!line.completer.tick(&mut line.line), "once");
    assert_eq!(line.popup(), Some(Popup::Notice(READING)));
    assert_eq!(line.completer.tick_period(), Some(SLOW_READ_PERIOD));
    stalled.release();
}

#[test]
fn should_recover_when_the_reader_panics() {
    struct Panics;
    impl Lister for Panics {
        fn list(&self, _: &Path, _: usize, _: &dyn Fn(&str) -> bool) -> Listing {
            panic!("on purpose");
        }
        fn exists(&self, _: &Path) -> bool {
            false
        }
    }
    let mut line = Line::new(Panics);
    for _ in 0..READER_LIMIT + 2 {
        assert_eq!(line.set("e p").tab(), "e p");
        line.set("");
    }
    // The permit goes back while the thread unwinds.
    let deadline = Instant::now() + Duration::from_secs(20);
    while line.completer.readers.running.load(Ordering::SeqCst) > 0 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("limpid-complete-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
fn should_read_no_further_than_the_limit() {
    let dir = scratch("limit");
    for at in 0..5 {
        std::fs::write(dir.join(format!("{at}.md")), "").unwrap();
    }
    let all = FsLister.list(&dir, 5, &|_| true);
    assert_eq!((all.entries.len(), all.truncated), (5, false));
    let some = FsLister.list(&dir, 4, &|_| true);
    assert_eq!((some.entries.len(), some.truncated), (4, true));
    let none = FsLister.list(&dir.join("missing"), 5, &|_| true);
    assert_eq!(none, Listing::default());
    let file = FsLister.list(&dir.join("0.md"), 5, &|_| true);
    assert_eq!(file, Listing::default());
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(unix)]
#[test]
fn should_follow_symlinks_and_leave_out_what_cannot_be_opened() {
    use std::os::unix::fs::symlink;
    let dir = scratch("links");
    std::fs::create_dir(dir.join("real")).unwrap();
    std::fs::write(dir.join("file.md"), "").unwrap();
    symlink(dir.join("real"), dir.join("linked")).unwrap();
    symlink(dir.join("file.md"), dir.join("linked.md")).unwrap();
    symlink(dir.join("gone"), dir.join("broken.md")).unwrap();
    symlink(dir.join("loop.md"), dir.join("loop.md")).unwrap();
    let _socket = std::os::unix::net::UnixListener::bind(dir.join("s.md")).unwrap();
    let base = PathBase {
        cwd: dir.clone(),
        ..base()
    };
    assert_eq!(
        names_for("e ", &FsLister, &base),
        ["linked/", "real/", "file.md", "linked.md"]
    );
    std::fs::remove_dir_all(dir).unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn should_skip_names_that_are_not_unicode() {
    use std::{ffi::OsStr, os::unix::ffi::OsStrExt};
    let dir = scratch("bytes");
    std::fs::write(dir.join(OsStr::from_bytes(b"bad-\xff.md")), "").unwrap();
    std::fs::write(dir.join("good.md"), "").unwrap();
    let base = PathBase {
        cwd: dir.clone(),
        ..base()
    };
    assert_eq!(names_for("e ", &FsLister, &base), ["good.md"]);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn should_offer_only_directories_that_cd_then_finds() {
    let dir = limpid_platform::files::canonical(scratch("cd")).unwrap();
    for name in ["a b", "-", "~", "#x", "caf\u{e9}"] {
        std::fs::create_dir(dir.join(name)).unwrap();
    }
    let base = PathBase {
        cwd: dir.clone(),
        ..base()
    };
    for prefix in ["", "./", "a b/../"] {
        let names = names_for(&format!("cd {prefix}"), &FsLister, &base);
        assert_eq!(names.len(), if prefix.is_empty() { 4 } else { 5 });
        for name in names {
            let (_, typed) = path_argument(&format!("cd {prefix}{name}")).unwrap();
            let found =
                crate::buffers::cd_target(Some(&typed), &dir, None, base.home.as_deref()).unwrap();
            assert_eq!(found, dir.join(name.trim_end_matches('/')));
        }
    }
    std::fs::remove_dir_all(dir).unwrap();
}
