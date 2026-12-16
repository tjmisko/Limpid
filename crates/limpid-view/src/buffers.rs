//! The pages a window has open, as vim's buffer list: numbered in the order
//! they opened, one current and one alternate, the hidden ones kept alive.
//!
//! [`Buffers`] holds no window, so the rules run without a display. The
//! window paints and feeds input to [`Buffers::current_mut`] only.

mod args;
mod jumps;
pub use args::ArgList;
pub use jumps::{Jump, JumpList};

use crate::{
    nav::command::{BufferCommand, BufferTarget, ListKind},
    picker::{FixedList, ListRow},
    window::{Page, PageFactory, PointerEvent, WindowRequest},
};
use limpid_core::transport::{Handoff, Scheme};
use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use winit::keyboard::ModifiersState;

/// A buffer's number. Numbers start at 1 and are never reused in a window.
pub type BufferId = usize;

/// How often a hidden buffer may look at its file. Pages change only when
/// their file does, so a hidden one need not look often; it looks again at
/// once when it is shown.
pub const HIDDEN_TICK_PERIOD: Duration = Duration::from_secs(2);

pub struct Buffer {
    pub id: BufferId,
    pub page: Box<dyn Page>,
    /// The canonical path the page shows, when it has one.
    pub path: Option<PathBuf>,
    last_tick: Option<Instant>,
}

/// What a tick of every buffer did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Ticked {
    /// The current page changed and needs a repaint.
    pub repaint: bool,
    /// How long the loop may sleep before the next tick; `None` when no
    /// buffer wants ticks.
    pub next: Option<Duration>,
}

/// A command that reaches past this window, for the app to carry out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppRequest {
    QuitAll { force: bool },
    WriteAll,
    WriteQuitAll,
}

pub struct Buffers {
    /// In order of their numbers.
    list: Vec<Buffer>,
    /// Commands for the app, taken with [`Buffers::take_app_requests`].
    app_requests: Vec<AppRequest>,
    /// Where the cursor jumped from, across buffers; survives buffer
    /// switches but not the window.
    jumps: JumpList,
    /// The files named on the command line, for `:next` and `:prev`.
    args: ArgList,
    /// The colour scheme pages this window opens by path are shown in.
    scheme: Scheme,
    /// What opening a path takes; tests swap it for one that needs no files.
    handoff_for: HandoffFor,
    current: BufferId,
    alternate: Option<BufferId>,
    next_id: BufferId,
    modifiers: ModifiersState,
    /// Where `:e`, `:open` and `:!` start from in every page of the window;
    /// `:cd` changes it.
    working_dir: PathBuf,
    /// Where `:cd -` goes back to.
    working_dir_previous: Option<PathBuf>,
    /// Whether the path bar shows, once the window has toggled it; until
    /// then each page starts as the settings say.
    path_bar: Option<bool>,
}

/// Where `:cd ARGUMENT` goes from `current`: home with no argument, the
/// directory before for `-`, else the path named, `~` expanded and a
/// relative one taken from `current`. The result is canonical.
pub fn cd_target(
    argument: Option<&str>,
    current: &Path,
    previous: Option<&Path>,
    home: Option<&Path>,
) -> Result<PathBuf, String> {
    let argument = argument.map(str::trim).filter(|typed| !typed.is_empty());
    let named = match argument {
        None => home
            .map(Path::to_path_buf)
            .ok_or("E472: Command failed: no home directory")?,
        Some("-") => previous
            .map(Path::to_path_buf)
            .ok_or("E186: No previous directory")?,
        Some("~") => home
            .map(Path::to_path_buf)
            .ok_or("E472: Command failed: no home directory")?,
        Some(typed) => current.join(crate::paths::expand_home(typed, home)),
    };
    let shown = argument.unwrap_or("~");
    match limpid_platform::files::canonical(&named) {
        Ok(dir) if dir.is_dir() => Ok(dir),
        _ => Err(format!("E344: Can't find directory \"{shown}\" in cdpath")),
    }
}

/// The handoff that shows a path, or why the path cannot be shown.
pub type HandoffFor = fn(&Path, Scheme) -> Result<Handoff, String>;

/// The path that names a buffer: canonical when the file exists.
fn buffer_key(path: &Path) -> PathBuf {
    limpid_platform::files::canonical(path).unwrap_or_else(|_| path.to_path_buf())
}

/// Move a buffer's file to the top of the recent files.
fn touch_recent(buffer: Option<&Buffer>) {
    if let Some(path) = buffer.and_then(|buffer| buffer.path.as_deref()) {
        limpid_core::recent::touch_or_log(&crate::paths::paths(), path);
    }
}

impl Buffers {
    /// A window's list, with `page` as buffer 1.
    pub fn new(page: Box<dyn Page>) -> Self {
        let path = page.buffer_path().map(|path| buffer_key(&path));
        Self {
            list: vec![Buffer {
                id: 1,
                page,
                path,
                last_tick: None,
            }],
            app_requests: Vec::new(),
            jumps: JumpList::default(),
            args: ArgList::default(),
            scheme: Scheme::Dark,
            handoff_for: crate::picker::handoff_for,
            current: 1,
            alternate: None,
            next_id: 2,
            modifiers: ModifiersState::empty(),
            working_dir: std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/")),
            working_dir_previous: None,
            path_bar: None,
        }
    }

    /// Start the window in `dir`.
    pub fn with_working_dir(mut self, dir: PathBuf) -> Self {
        self.working_dir = dir;
        self.sync_working_dir();
        self
    }

    pub fn working_dir(&self) -> &Path {
        &self.working_dir
    }

    /// Tell every page the window's working directory.
    fn sync_working_dir(&mut self) {
        for buffer in &mut self.list {
            buffer.page.set_working_dir(&self.working_dir);
        }
    }

    /// Show or hide the path bar on every page of the window.
    fn set_path_bar(&mut self, shown: bool) {
        self.path_bar = Some(shown);
        for buffer in &mut self.list {
            buffer.page.set_path_bar(shown);
        }
    }

    /// `:cd`: move the window to the directory `argument` names, or say why not.
    fn change_dir(&mut self, argument: Option<&str>) {
        let home = limpid_platform::dirs::home();
        let target = cd_target(
            argument,
            &self.working_dir,
            self.working_dir_previous.as_deref(),
            home.as_deref(),
        );
        let dir = match target {
            Ok(dir) => dir,
            Err(message) => return self.message(message),
        };
        if dir != self.working_dir {
            self.working_dir_previous = Some(std::mem::replace(&mut self.working_dir, dir));
            self.sync_working_dir();
        }
        self.message(self.working_dir.display().to_string());
    }

    /// The scheme of the pages this window opens by path.
    pub fn with_scheme(mut self, scheme: Scheme) -> Self {
        self.scheme = scheme;
        self
    }

    #[cfg(test)]
    pub fn with_handoff_for(mut self, handoff_for: HandoffFor) -> Self {
        self.handoff_for = handoff_for;
        self
    }

    pub fn len(&self) -> usize {
        self.list.len()
    }

    pub fn args(&self) -> &ArgList {
        &self.args
    }

    /// Give the window its argument list; the first entry is the page shown.
    pub fn set_args(&mut self, args: Vec<PathBuf>) {
        self.args = ArgList::new(args);
        self.sync_arg_position();
    }

    /// Tell every page where the argument list stands, for `[2/5]`.
    fn sync_arg_position(&mut self) {
        let position = self.args.position();
        for buffer in &mut self.list {
            buffer.page.set_arg_position(position);
        }
    }

    /// Open `path` as a buffer: the one that has it, else a new one.
    pub fn open_path(
        &mut self,
        path: &Path,
        factory: &mut PageFactory,
    ) -> Result<BufferId, String> {
        let handoff = (self.handoff_for)(path, self.scheme)?;
        self.open(&handoff, factory)
    }

    /// Move to argument `index` and open it; on failure the list stays put.
    fn open_arg(&mut self, index: usize, factory: &mut PageFactory) {
        let Some(path) = self.args.path(index).map(Path::to_path_buf) else {
            return;
        };
        match self.open_path(&path, factory) {
            Ok(_) => {
                self.args.set_at(index);
                self.sync_arg_position();
            }
            Err(error) => self.message(format!("Could not open the page: {error}")),
        }
    }

    /// `:args`: every entry, the current one marked as vim brackets it.
    pub fn arg_rows(&self) -> FixedList {
        let rows = self
            .args
            .paths()
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let name = path.display().to_string();
                let label = if index == self.args.at() {
                    format!("[{name}]")
                } else {
                    format!(" {name} ")
                };
                ListRow {
                    label,
                    detail: None,
                }
            })
            .collect::<Vec<_>>();
        FixedList {
            heading: "Arguments".into(),
            noun: if rows.len() == 1 { "file" } else { "files" }.into(),
            rows,
            selected: self.args.at(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.list.is_empty()
    }

    pub fn current_id(&self) -> BufferId {
        self.current
    }

    pub fn alternate_id(&self) -> Option<BufferId> {
        self.alternate
    }

    pub fn ids(&self) -> Vec<BufferId> {
        self.list.iter().map(|buffer| buffer.id).collect()
    }

    fn index_of(&self, id: BufferId) -> Option<usize> {
        self.list.binary_search_by_key(&id, |buffer| buffer.id).ok()
    }

    pub fn get(&self, id: BufferId) -> Option<&Buffer> {
        self.index_of(id).map(|at| &self.list[at])
    }

    pub fn get_mut(&mut self, id: BufferId) -> Option<&mut Buffer> {
        self.index_of(id).map(|at| &mut self.list[at])
    }

    pub fn current(&self) -> &dyn Page {
        &*self
            .get(self.current)
            .expect("the current buffer exists")
            .page
    }

    pub fn current_mut(&mut self) -> &mut dyn Page {
        let id = self.current;
        &mut *self.get_mut(id).expect("the current buffer exists").page
    }

    pub fn pages_mut(&mut self) -> impl Iterator<Item = &mut Box<dyn Page>> {
        self.list.iter_mut().map(|buffer| &mut buffer.page)
    }

    /// Tell the current page, and pages shown later, which modifiers are held.
    pub fn modifiers_changed(&mut self, modifiers: ModifiersState) {
        self.modifiers = modifiers;
        self.current_mut().modifiers_changed(modifiers);
    }

    /// Show the current page `message` on its status line.
    pub fn message(&mut self, message: impl Into<String>) {
        self.current_mut().show_message(message.into());
    }

    /// The buffer that shows `path`, if any.
    pub fn find_path(&self, path: &Path) -> Option<BufferId> {
        let key = buffer_key(path);
        self.list
            .iter()
            .find(|buffer| buffer.path.as_deref() == Some(key.as_path()))
            .map(|buffer| buffer.id)
    }

    /// Add `page` as a new buffer, hidden. Returns its number.
    pub fn push(&mut self, page: Box<dyn Page>) -> BufferId {
        let id = self.next_id;
        self.next_id += 1;
        let path = page.buffer_path().map(|path| buffer_key(&path));
        let mut page = page;
        page.set_arg_position(self.args.position());
        page.set_working_dir(&self.working_dir);
        if let Some(shown) = self.path_bar {
            page.set_path_bar(shown);
        }
        self.list.push(Buffer {
            id,
            page,
            path,
            last_tick: None,
        });
        id
    }

    /// Make `id` current; the buffer left becomes the alternate. Returns
    /// whether anything changed.
    pub fn switch_to(&mut self, id: BufferId) -> bool {
        if id == self.current || self.index_of(id).is_none() {
            return false;
        }
        let modifiers = self.modifiers;
        if let Some(old) = self.get_mut(self.current) {
            old.page.pointer(PointerEvent::Cancel);
            old.page.modifiers_changed(ModifiersState::empty());
        }
        self.alternate = Some(self.current);
        self.current = id;
        touch_recent(self.get(id));
        let page = self.current_mut();
        page.modifiers_changed(modifiers);
        page.became_visible();
        true
    }

    /// Show the page `handoff` names: the buffer that already has it, else a
    /// new buffer made by `factory`.
    pub fn open(
        &mut self,
        handoff: &Handoff,
        factory: &mut PageFactory,
    ) -> Result<BufferId, String> {
        if let Some(id) = self.find_path(&handoff.path) {
            self.show(id);
            return Ok(id);
        }
        let page = factory(handoff)?;
        if self.current().is_placeholder() {
            return Ok(self.replace_placeholder(page, buffer_key(&handoff.path)));
        }
        let id = self.push(page);
        if let Some(buffer) = self.get_mut(id)
            && buffer.path.is_none()
        {
            buffer.path = Some(buffer_key(&handoff.path));
        }
        self.show(id);
        Ok(id)
    }

    /// The empty page gives way to the first page opened, which becomes
    /// buffer 1 of the window.
    fn replace_placeholder(&mut self, mut page: Box<dyn Page>, path: PathBuf) -> BufferId {
        let id = self.current;
        page.set_arg_position(self.args.position());
        page.set_working_dir(&self.working_dir);
        if let Some(shown) = self.path_bar {
            page.set_path_bar(shown);
        }
        page.modifiers_changed(self.modifiers);
        let path = page
            .buffer_path()
            .map(|path| buffer_key(&path))
            .or(Some(path));
        let buffer = self.get_mut(id).expect("the current buffer exists");
        buffer.page = page;
        buffer.path = path;
        buffer.last_tick = None;
        id
    }

    /// The buffers that count: all but an empty page.
    fn real(&self) -> Vec<&Buffer> {
        self.list
            .iter()
            .filter(|buffer| !buffer.page.is_placeholder())
            .collect()
    }

    pub fn jumps(&self) -> &JumpList {
        &self.jumps
    }

    /// Where the current buffer's cursor is, as a jump.
    fn here(&self) -> Jump {
        Jump {
            buffer: self.current,
            position: self.current().position().unwrap_or_default(),
        }
    }

    /// [`Buffers::switch_to`] as the user asked for it: leaving a buffer is a
    /// jump, so `ctrl+o` comes back.
    pub fn show(&mut self, id: BufferId) -> bool {
        if id == self.current || self.index_of(id).is_none() {
            return false;
        }
        if !self.current().is_placeholder() {
            let here = self.here();
            self.jumps.record(here);
        }
        self.switch_to(id)
    }

    /// `ctrl+o` (negative `steps`) and `ctrl+i`.
    pub fn jump(&mut self, steps: i64) -> bool {
        let ids = self.ids();
        let alive = |id| ids.contains(&id);
        let count = steps.unsigned_abs() as usize;
        let target = if steps < 0 {
            let here = self.here();
            self.jumps.back(here, count, alive)
        } else {
            self.jumps.forward(count, alive)
        };
        match target {
            Some(jump) => self.land(jump),
            None => false,
        }
    }

    fn land(&mut self, jump: Jump) -> bool {
        self.switch_to(jump.buffer);
        self.current_mut().restore(jump.position);
        true
    }

    /// `:jumps`: the alive entries, oldest first, with `>` where `ctrl+o`
    /// and `ctrl+i` stand and the distance from there. Also returns the
    /// entry each row shows.
    pub fn jump_rows(&self) -> (FixedList, Vec<usize>) {
        let at = self.jumps.at();
        let mut indices = Vec::new();
        let mut rows = Vec::new();
        for (index, jump) in self.jumps.entries().iter().enumerate() {
            let Some(buffer) = self.get(jump.buffer) else {
                continue;
            };
            let (title, _) = buffer.page.buffer_label();
            let marker = if index == at { '>' } else { ' ' };
            rows.push(ListRow {
                label: format!("{marker}{:>3}  {title}", index.abs_diff(at)),
                detail: Some(format!("block {}", jump.position.block + 1)),
            });
            indices.push(index);
        }
        let selected = indices
            .iter()
            .position(|&index| index >= at)
            .unwrap_or(indices.len().saturating_sub(1));
        let list = FixedList {
            heading: "Jumps".into(),
            noun: if rows.len() == 1 { "jump" } else { "jumps" }.into(),
            rows,
            selected,
        };
        (list, indices)
    }

    /// The buffer `target` names.
    pub fn resolve(&self, target: &BufferTarget) -> Result<BufferId, String> {
        let real: Vec<BufferId> = self.real().iter().map(|buffer| buffer.id).collect();
        let at = real.iter().position(|&id| id == self.current).unwrap_or(0);
        let last = real.len().saturating_sub(1);
        let any = || {
            (!real.is_empty())
                .then_some(())
                .ok_or_else(|| "E85: There is no listed buffer".to_owned())
        };
        match target {
            BufferTarget::Number(number) => real
                .contains(number)
                .then_some(*number)
                .ok_or_else(|| format!("E86: Buffer {number} does not exist")),
            BufferTarget::Name(name) => self.find_name(name),
            BufferTarget::Alternate => self
                .alternate
                .ok_or_else(|| "E23: No alternate buffer".to_owned()),
            BufferTarget::Next => any().map(|()| real[if at == last { 0 } else { at + 1 }]),
            BufferTarget::Previous => any().map(|()| real[if at == 0 { last } else { at - 1 }]),
            BufferTarget::First => any().map(|()| real[0]),
            BufferTarget::Last => any().map(|()| real[last]),
        }
    }

    /// The one buffer whose title or path contains `name`, ignoring case. A
    /// title or file name equal to `name` wins over partial matches.
    fn find_name(&self, name: &str) -> Result<BufferId, String> {
        let wanted = name.to_lowercase();
        let haystacks = |buffer: &Buffer| {
            let (title, _) = buffer.page.buffer_label();
            let path = buffer
                .path
                .as_deref()
                .map(|path| path.display().to_string())
                .unwrap_or_default();
            let file = buffer
                .path
                .as_deref()
                .and_then(Path::file_name)
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_default();
            (
                title.to_lowercase(),
                path.to_lowercase(),
                file.to_lowercase(),
            )
        };
        let exact: Vec<BufferId> = self
            .real()
            .into_iter()
            .filter(|buffer| {
                let (title, _, file) = haystacks(buffer);
                title == wanted || file == wanted
            })
            .map(|buffer| buffer.id)
            .collect();
        let found: Vec<BufferId> = if exact.is_empty() {
            self.real()
                .into_iter()
                .filter(|buffer| {
                    let (title, path, _) = haystacks(buffer);
                    title.contains(&wanted) || path.contains(&wanted)
                })
                .map(|buffer| buffer.id)
                .collect()
        } else {
            exact
        };
        match found.as_slice() {
            [id] => Ok(*id),
            [] => Err(format!("E94: No matching buffer for {name}")),
            _ => Err(format!("E93: More than one match for {name}")),
        }
    }

    /// `:b`, `:bn` and the rest. Returns whether the current buffer changed.
    pub fn go(&mut self, target: &BufferTarget) -> bool {
        match self.resolve(target) {
            Ok(id) => self.show(id),
            Err(message) => {
                self.message(message);
                true
            }
        }
    }

    /// `:bd`: close a buffer, sending its saved feedback as closing a page
    /// does. A buffer with unsaved changes is refused unless `force`, which
    /// drops them first. The buffer leaves the list once its page has closed
    /// (see [`Buffers::reap`]).
    pub fn delete(&mut self, target: Option<&BufferTarget>, force: bool) -> Result<(), String> {
        let id = match target {
            Some(target) => self.resolve(target)?,
            None => self.current,
        };
        let buffer = self.get_mut(id).expect("resolved buffers exist");
        if buffer.page.modified() {
            if !force {
                return Err(format!(
                    "E89: No write since last change for buffer {id} (add ! to override)"
                ));
            }
            buffer.page.discard_unsaved();
        }
        buffer.page.close_requested();
        Ok(())
    }

    /// Drop the buffers whose pages have closed. When the current one goes,
    /// show the alternate, else the nearest lower number, else the nearest
    /// higher one; its last message is carried over. Returns whether any
    /// buffer went; the window closes when none are left.
    pub fn reap(&mut self) -> bool {
        if !self.list.iter().any(|buffer| buffer.page.closing()) {
            return false;
        }
        let mut carried = None;
        let closed: Vec<BufferId> = self
            .list
            .iter_mut()
            .filter(|buffer| buffer.page.closing())
            .map(|buffer| {
                if let Some(message) = buffer.page.take_message() {
                    carried = Some(message);
                }
                touch_recent(Some(&*buffer));
                buffer.id
            })
            .collect();
        self.list.retain(|buffer| !closed.contains(&buffer.id));
        if self.alternate.is_some_and(|id| closed.contains(&id)) {
            self.alternate = None;
        }
        if self.list.is_empty() {
            return true;
        }
        if closed.contains(&self.current) {
            let gone = self.current;
            let next = self
                .alternate
                .or_else(|| {
                    self.list
                        .iter()
                        .rev()
                        .find(|buffer| buffer.id < gone)
                        .map(|buffer| buffer.id)
                })
                .unwrap_or(self.list[0].id);
            self.current = next;
            touch_recent(self.get(next));
            if self.alternate == Some(next) {
                self.alternate = None;
            }
            let modifiers = self.modifiers;
            let page = self.current_mut();
            page.modifiers_changed(modifiers);
            page.became_visible();
        }
        if let Some(message) = carried {
            self.message(message);
        }
        true
    }

    /// `:ls`: one row per buffer, with vim's flags.
    pub fn list_rows(&self) -> FixedList {
        let real = self.real();
        let rows = real
            .iter()
            .map(|buffer| {
                let (title, project) = buffer.page.buffer_label();
                let current = if buffer.id == self.current {
                    '%'
                } else if Some(buffer.id) == self.alternate {
                    '#'
                } else {
                    ' '
                };
                let modified = if buffer.page.modified() { '+' } else { ' ' };
                ListRow {
                    label: format!("{:>3} {current}{modified} {title}", buffer.id),
                    detail: project,
                }
            })
            .collect();
        FixedList {
            heading: "Buffers".into(),
            rows,
            selected: real
                .iter()
                .position(|buffer| buffer.id == self.current)
                .unwrap_or(0),
            noun: if self.list.len() == 1 {
                "buffer".into()
            } else {
                "buffers".into()
            },
        }
    }

    /// Carry out what a page asked for. Returns whether the window needs a
    /// repaint.
    pub fn handle(&mut self, request: WindowRequest, factory: &mut PageFactory) -> bool {
        match request {
            WindowRequest::Open(handoff) => {
                if let Err(error) = self.open(&handoff, factory) {
                    self.message(format!("Could not open the page: {error}"));
                }
                true
            }
            WindowRequest::Fleeting(handoff) => {
                match self.open(&handoff, factory) {
                    Ok(id) => {
                        if let Some(buffer) = self.get_mut(id) {
                            buffer.page.set_fleeting(true);
                        }
                    }
                    Err(error) => self.message(format!("Could not open the page: {error}")),
                }
                true
            }
            WindowRequest::Command(command) => self.command(command, factory),
            WindowRequest::Chose(ListKind::Buffers, row) => {
                let Some(id) = self.real().get(row).map(|buffer| buffer.id) else {
                    return false;
                };
                self.show(id);
                true
            }
            // The page that listed the files opens the one chosen.
            WindowRequest::Chose(ListKind::Files, _) => false,
            WindowRequest::Chose(ListKind::Args, row) => {
                self.open_arg(row, factory);
                true
            }
            WindowRequest::Chose(ListKind::Jumps, row) => {
                let (_, indices) = self.jump_rows();
                let jump = indices.get(row).and_then(|&index| self.jumps.go_to(index));
                match jump {
                    Some(jump) => self.land(jump),
                    None => false,
                }
            }
        }
    }

    fn command(&mut self, command: BufferCommand, factory: &mut PageFactory) -> bool {
        match command {
            // The page turns `:e PATH` into [`WindowRequest::Open`]; one that
            // arrives here could not be read.
            BufferCommand::Edit(path) => {
                self.message(format!("E484: Cannot open {path}"));
            }
            BufferCommand::Go(target) => return self.go(&target),
            BufferCommand::Delete { target, force } => {
                if let Err(message) = self.delete(target.as_ref(), force) {
                    self.message(message);
                }
            }
            BufferCommand::List(ListKind::Buffers) => {
                let rows = self.list_rows();
                self.current_mut().show_list(ListKind::Buffers, rows);
            }
            BufferCommand::List(ListKind::Jumps) => {
                let (rows, _) = self.jump_rows();
                self.current_mut().show_list(ListKind::Jumps, rows);
            }
            BufferCommand::List(ListKind::Files) => {}
            BufferCommand::List(ListKind::Args) => {
                if self.args.is_empty() {
                    self.message("The argument list is empty");
                } else {
                    let rows = self.arg_rows();
                    self.current_mut().show_list(ListKind::Args, rows);
                }
            }
            BufferCommand::Arg(motion) => match self.args.target(motion) {
                Ok(index) => self.open_arg(index, factory),
                Err(message) => self.message(message),
            },
            BufferCommand::ArgAdd(path) => {
                let current = self
                    .get(self.current)
                    .and_then(|buffer| buffer.path.clone());
                self.args.add(PathBuf::from(path), current.as_deref());
                self.sync_arg_position();
            }
            BufferCommand::ArgDelete(path) => {
                if let Err(message) = self.args.delete(Path::new(&path)) {
                    self.message(message);
                }
                self.sync_arg_position();
            }
            BufferCommand::Jump(steps) => return self.jump(steps),
            BufferCommand::ClearJumps => self.jumps.clear(),
            BufferCommand::Quit { force, write } => self.quit(force, write),
            BufferCommand::QuitAll { force } => {
                self.app_requests.push(AppRequest::QuitAll { force });
            }
            BufferCommand::WriteAll => self.app_requests.push(AppRequest::WriteAll),
            BufferCommand::WriteQuitAll => self.app_requests.push(AppRequest::WriteQuitAll),
            BufferCommand::Cd(argument) => self.change_dir(argument.as_deref()),
            BufferCommand::Pwd => self.message(self.working_dir.display().to_string()),
            BufferCommand::PathBar(shown) => self.set_path_bar(shown),
        }
        true
    }

    pub fn take_app_requests(&mut self) -> Vec<AppRequest> {
        std::mem::take(&mut self.app_requests)
    }

    /// Why `:q` must refuse: a buffer with unsaved changes, current first.
    /// vim's E37 for the current buffer, E162 naming a hidden one.
    pub fn quit_refusal(&self, write: bool) -> Option<String> {
        let buffer = if write {
            self.list
                .iter()
                .find(|buffer| buffer.id != self.current && buffer.page.modified())?
        } else {
            self.first_modified()?
        };
        if buffer.id == self.current {
            return Some(crate::nav::UNSAVED_REFUSAL.to_owned());
        }
        Some(format!(
            "E162: No write since last change for buffer {} (add ! to override)",
            self.describe(buffer.id)
        ))
    }

    /// `:q` and `:q!` for the window: refuse while any buffer has unsaved
    /// changes (unless `force`), else close every buffer, which saves and
    /// sends as closing a page does. The window closes once they all have.
    ///
    /// `write` is `:wq`: the current buffer is saved as it closes rather
    /// than refused or discarded.
    pub fn quit(&mut self, force: bool, write: bool) {
        if !force && let Some(refusal) = self.quit_refusal(write) {
            self.message(refusal);
            return;
        }
        let keep = write.then_some(self.current);
        self.close_all(force, keep);
    }

    /// Close every buffer; `discard` drops unsaved changes first (`:q!`).
    /// `keep` is spared the discard: it is saved as it closes.
    pub fn close_all(&mut self, discard: bool, keep: Option<BufferId>) {
        for buffer in &mut self.list {
            if Some(buffer.id) == keep {
                buffer.page.write_and_close_requested();
                continue;
            }
            if discard {
                buffer.page.discard_unsaved();
            }
            buffer.page.close_requested();
        }
    }

    /// `:w` for each modified buffer. Returns how many were saved, or the
    /// first failure, naming its buffer.
    pub fn write_modified(&mut self) -> Result<usize, String> {
        let mut wrote = 0;
        let ids: Vec<BufferId> = self
            .list
            .iter()
            .filter(|buffer| buffer.page.modified())
            .map(|buffer| buffer.id)
            .collect();
        for id in ids {
            let name = self.describe(id);
            let buffer = self.get_mut(id).expect("listed buffers exist");
            buffer
                .page
                .write()
                .map_err(|error| format!("E212: Cannot write buffer {name}: {error}"))?;
            wrote += 1;
        }
        Ok(wrote)
    }

    /// Drain and carry out what every buffer asked for. Hidden pages ask too,
    /// as when a remote send finishes. Returns whether to repaint.
    pub fn drain_requests(&mut self, factory: &mut PageFactory) -> bool {
        let mut changed = false;
        loop {
            for buffer in &mut self.list {
                for position in buffer.page.take_jumps() {
                    self.jumps.record(Jump {
                        buffer: buffer.id,
                        position,
                    });
                }
            }
            let requests: Vec<WindowRequest> = self
                .list
                .iter_mut()
                .flat_map(|buffer| buffer.page.take_requests())
                .collect();
            if requests.is_empty() {
                return changed;
            }
            for request in requests {
                changed |= self.handle(request, factory);
            }
        }
    }

    /// Tick the buffers that want it: the current one as often as it asks,
    /// hidden ones no more than every [`HIDDEN_TICK_PERIOD`] unless they hold
    /// unsaved work, which ticks at its own rate so autosave keeps running.
    pub fn tick(&mut self, now: Instant) -> Ticked {
        let mut ticked = Ticked::default();
        let current = self.current;
        for buffer in &mut self.list {
            if !buffer.page.wants_ticks() {
                continue;
            }
            let shown = buffer.id == current;
            let own = buffer.page.tick_period();
            let period = if shown || buffer.page.modified() {
                own
            } else {
                own.max(HIDDEN_TICK_PERIOD)
            };
            let since = buffer
                .last_tick
                .map(|last| now.saturating_duration_since(last));
            let due = shown || since.is_none_or(|since| since >= period);
            let wait = if due {
                buffer.last_tick = Some(now);
                let changed = buffer.page.tick();
                ticked.repaint |= changed && shown;
                period
            } else {
                period.saturating_sub(since.unwrap_or_default())
            };
            ticked.next = Some(ticked.next.map_or(wait, |soonest| soonest.min(wait)));
        }
        ticked
    }

    /// The first buffer with unsaved changes, current first.
    pub fn first_modified(&self) -> Option<&Buffer> {
        self.get(self.current)
            .filter(|buffer| buffer.page.modified())
            .or_else(|| self.list.iter().find(|buffer| buffer.page.modified()))
    }

    pub fn describe(&self, id: BufferId) -> String {
        let Some(buffer) = self.get(id) else {
            return format!("buffer {id}");
        };
        let (title, _) = buffer.page.buffer_label();
        format!("{id} \"{title}\"")
    }
}

#[cfg(test)]
mod tests;
