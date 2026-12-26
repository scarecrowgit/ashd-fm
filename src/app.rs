//! Root view: owns all state, wires actions, lays out the window (SPEC §3).
//!
//! Each region lives in its own module that exposes a `XxxState` struct (a field on
//! `FmApp`) and a `render(app, window, cx)` function. Modules talk to each other
//! through the public methods here, or by dispatching actions
//! (`window.dispatch_action(Box::new(actions::Copy), cx)`).

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::{Arc, atomic::AtomicUsize},
    time::Instant,
};

use gpui::{
    AnyElement, ClipboardItem, Context, FocusHandle, Focusable, KeyContext, UniformListScrollHandle,
    ScrollStrategy, Window, deferred, div, prelude::*, px,
};

use crate::{
    actions::*,
    chrome, classic, file_view,
    fs_model::{self, DirError, Entry, SortKey, SortSpec},
    git::{self, GitState},
    ops::{self, OpsState},
    overlays::{self, OverlaysState},
    picker::{self, PickRequest, PickerState},
    preview::{self, PreviewState},
    quicklook::{self, QuickLookState},
    sidebar::{self, SidebarState},
    space::{self, SpaceState},
    theme::{self, Theme, theme},
    toolbar::{self, ToolbarState},
};

/// What `main` asks the window to start with.
#[derive(Clone, Debug)]
pub struct StartOptions {
    pub path: PathBuf,
    /// Put the cursor on this entry once the folder has loaded.
    pub cursor_on: Option<PathBuf>,
    /// Run as a file chooser (see picker.rs).
    pub pick: Option<PickRequest>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ViewMode {
    List,
    Grid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadState {
    Loading,
    Ready,
    Error(DirError),
}

pub struct Tab {
    /// Stable id (jobs are anchored to the tab that started them).
    pub id: u64,
    pub path: PathBuf,
    pub history: Vec<PathBuf>,
    pub history_ix: usize,
    /// Everything in `path`, unsorted and unfiltered.
    pub entries: Vec<Entry>,
    /// Indices into `entries` after hidden-filter, text filter and sort. This is what is on screen.
    pub visible: Vec<usize>,
    /// Cursor row: an index into `visible`.
    pub cursor: usize,
    /// Multi-selection (paths). Empty means "the cursor row is the selection".
    pub selected: BTreeSet<PathBuf>,
    /// Anchor row for shift-extend.
    pub anchor: Option<usize>,
    /// The entry of the last plain click, until the cursor moves or the folder changes: what a
    /// double click opens, and what ctrl+click adds to.
    pub clicked: Option<PathBuf>,
    /// Live filter text (toolbar filter field).
    pub filter: String,
    pub load: LoadState,
    /// While loading: when that began, and how many items the folder has (0 = not known yet).
    pub loading_since: Instant,
    pub found: Arc<AtomicUsize>,
    /// Scroll handle for the list view's `uniform_list`.
    pub scroll: UniformListScrollHandle,
    /// After the next load, put the cursor on this path…
    pub pending_cursor: Option<PathBuf>,
    /// …and start an inline rename on it.
    pub pending_rename: bool,
    /// header: search inside folders. While it holds the folder, `entries` are its results.
    pub search: Option<toolbar::SearchView>,
    generation: u64,
}

impl Tab {
    fn new(id: u64, path: PathBuf) -> Self {
        Tab {
            id,
            history: vec![path.clone()],
            history_ix: 0,
            path,
            entries: Vec::new(),
            visible: Vec::new(),
            cursor: 0,
            selected: BTreeSet::new(),
            anchor: None,
            clicked: None,
            filter: String::new(),
            load: LoadState::Loading,
            loading_since: Instant::now(),
            found: Arc::default(),
            scroll: UniformListScrollHandle::new(),
            pending_cursor: None,
            pending_rename: false,
            search: None,
            generation: 0,
        }
    }

    pub fn title(&self) -> String {
        fs_model::short_name(&self.path)
    }

    /// Entry at a row of the visible list.
    pub fn entry_at(&self, row: usize) -> Option<&Entry> {
        self.visible.get(row).and_then(|ix| self.entries.get(*ix))
    }

    pub fn cursor_entry(&self) -> Option<&Entry> {
        self.entry_at(self.cursor)
    }

    pub fn visible_entries(&self) -> impl Iterator<Item = &Entry> {
        self.visible.iter().filter_map(|ix| self.entries.get(*ix))
    }

    pub fn row_of(&self, path: &Path) -> Option<usize> {
        self.visible.iter().position(|ix| self.entries[*ix].path == path)
    }

    pub fn is_selected(&self, path: &Path) -> bool {
        self.selected.contains(path)
    }

    /// Show the folder `path` instead, with the cursor on `cursor_on` once it is read.
    fn enter(&mut self, path: PathBuf, cursor_on: Option<PathBuf>) {
        self.path = path;
        self.entries.clear();
        self.visible.clear();
        self.cursor = 0;
        self.selected.clear();
        self.anchor = None;
        self.clicked = None;
        self.filter.clear();
        self.search = None;
        self.pending_cursor = cursor_on;
        self.pending_rename = false;
    }

    /// Before ctrl+click on `row`: the row clicked plainly just before counts as selected too.
    /// Not a cursor that only happens to be somewhere.
    pub fn select_clicked(&mut self, row: usize) {
        let clicked = self.clicked.take();
        if self.selected.is_empty()
            && row != self.cursor
            && let Some(path) = self.cursor_entry().map(|e| e.path.clone())
            && clicked.as_ref() == Some(&path)
        {
            self.selected.insert(path);
        }
    }

    /// Select or let go of one row.
    fn toggle(&mut self, row: usize) {
        if let Some(path) = self.entry_at(row).map(|e| e.path.clone())
            && !self.selected.remove(&path)
        {
            self.selected.insert(path);
        }
    }

    /// What an operation acts on: the multi-selection, or else the cursor row.
    pub fn targets(&self) -> Vec<PathBuf> {
        if self.selected.is_empty() {
            self.cursor_entry().map(|e| vec![e.path.clone()]).unwrap_or_default()
        } else {
            self.selected.iter().cloned().collect()
        }
    }

    /// Bytes in the multi-selection, or `None` when a folder is in it: how much is inside a
    /// folder is not known, and a sum without it would be wrong.
    pub fn selected_files_size(&self) -> Option<u64> {
        self.entries.iter().filter(|e| self.selected.contains(&e.path)).map(|e| (!e.is_dir).then_some(e.size)).sum()
    }

    /// Rebuild `visible`, keeping the cursor on the same entry when possible.
    fn recompute(&mut self, sort: SortSpec, show_hidden: bool) {
        let keep = self.pending_cursor.clone().or_else(|| self.cursor_entry().map(|e| e.path.clone()));
        let needle = self.filter.to_lowercase();
        // A tag view lists what was tagged on purpose: dotfiles included.
        // header: so do the results of a search, which looked at what it was meant to.
        let show_hidden = show_hidden || fs_model::tag_of(&self.path).is_some() || self.has_results();
        let mut vis: Vec<usize> = (0..self.entries.len())
            .filter(|ix| {
                let e = &self.entries[*ix];
                (show_hidden || !e.hidden) && (needle.is_empty() || e.name.to_lowercase().contains(&needle))
            })
            .collect();
        // header: results come with the best match first; any order but the usual one wins.
        if !(self.has_results() && sort.key == SortKey::Name && sort.ascending) {
            vis.sort_by(|a, b| sort.compare(&self.entries[*a], &self.entries[*b]));
        }
        self.visible = vis;
        self.cursor = keep
            .and_then(|p| self.row_of(&p))
            .unwrap_or_else(|| self.cursor.min(self.visible.len().saturating_sub(1)));
        let present: BTreeSet<PathBuf> = self.visible_entries().map(|e| e.path.clone()).collect();
        self.selected.retain(|p| present.contains(p));
    }

    /// Classic design: while results stand in the place of the folder's rows it shows the folder
    /// behind them. Its rows (indices into the held entries), and which one the cursor was on.
    pub fn held_rows(&self, sort: SortSpec, show_hidden: bool) -> Option<(Vec<usize>, usize)> {
        let held = self.search.as_ref()?.held.as_ref()?;
        let mut rows: Vec<usize> = (0..held.entries.len()).filter(|ix| show_hidden || !held.entries[*ix].hidden).collect();
        rows.sort_by(|a, b| sort.compare(&held.entries[*a], &held.entries[*b]));
        let cursor = rows.iter().position(|ix| Some(&held.entries[*ix].path) == held.cursor.as_ref()).unwrap_or(0);
        Some((rows, cursor))
    }

    /// header: the rows are what a search found inside folders, not the folder's own.
    pub fn has_results(&self) -> bool {
        self.search.as_ref().is_some_and(|search| search.held.is_some())
    }
}

pub struct FmApp {
    /// Focus of the file list (the "nothing else is focused" state). Single-letter keys need it.
    pub focus: FocusHandle,
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    next_tab_id: u64,
    pub view_mode: ViewMode,
    pub sort: SortSpec,
    pub show_hidden: bool,
    /// Preview pane toggle (`z`); narrow windows hide the pane anyway (`theme::columns`).
    pub show_preview: bool,

    pub sidebar: SidebarState,
    pub toolbar: ToolbarState,
    pub files: file_view::FileViewState,
    pub preview: PreviewState,
    pub quicklook: QuickLookState,
    pub overlays: OverlaysState,
    pub ops: OpsState,
    pub git: GitState,
    /// `Some` while running as a file chooser for another application.
    pub picker: Option<PickerState>,
    /// "Where did the space go?" (space.rs).
    pub space: SpaceState,
}

impl Focusable for FmApp {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl FmApp {
    pub fn new(options: StartOptions, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let StartOptions { path: start, cursor_on, pick } = options;
        let focus = cx.focus_handle();
        focus.focus(window);
        cx.observe_window_activation(window, |_, _, cx| cx.notify()).detach();
        let mut this = FmApp {
            focus,
            tabs: vec![Tab::new(0, start)],
            active_tab: 0,
            next_tab_id: 1,
            view_mode: ViewMode::List,
            sort: SortSpec::default(),
            show_hidden: false,
            show_preview: true,
            sidebar: SidebarState::new(window, cx),
            toolbar: ToolbarState::new(window, cx),
            files: file_view::FileViewState::new(window, cx),
            preview: PreviewState::new(window, cx),
            quicklook: QuickLookState::new(window, cx),
            overlays: OverlaysState::new(window, cx),
            ops: OpsState::new(window, cx),
            git: GitState::default(),
            picker: pick.map(|request| PickerState::new(request, window, cx)),
            space: SpaceState::default(),
        };
        this.tab_mut().pending_cursor = cursor_on;
        this.load_active(cx);
        this
    }

    // ── accessors ────────────────────────────────────────────────────────────

    pub fn tab(&self) -> &Tab {
        &self.tabs[self.active_tab]
    }

    pub fn tab_mut(&mut self) -> &mut Tab {
        &mut self.tabs[self.active_tab]
    }

    /// Current directory of the active tab. In a tag view this is the virtual `tag://name`
    /// location, which is not on disk: use [`FmApp::real_cwd`] / [`FmApp::in_tag_view`]
    /// before treating it as a destination.
    pub fn cwd(&self) -> &Path {
        &self.tab().path
    }

    /// The active tab shows a virtual tag view (`tag://name`) rather than a folder.
    pub fn in_tag_view(&self) -> bool {
        fs_model::tag_of(&self.tab().path).is_some()
    }

    /// The directory of the active tab, or `None` in a tag view. Use it for anything that
    /// writes into or reads "the current folder" (paste, new file, terminal, search …).
    pub fn real_cwd(&self) -> Option<&Path> {
        (!self.in_tag_view()).then(|| self.cwd())
    }

    /// Re-read the active tab if it is a tag view (call after tags changed).
    pub fn reload_tag_view(&mut self, cx: &mut Context<Self>) {
        if self.in_tag_view() {
            self.load_active(cx);
        }
    }

    pub fn cursor_entry(&self) -> Option<&Entry> {
        self.tab().cursor_entry()
    }

    /// Give keyboard focus back to the file list (call after closing any text field/overlay).
    pub fn focus_list(&self, window: &mut Window) {
        self.focus.focus(window);
    }

    /// The side columns shown now, for this window width and the preview toggle.
    pub fn columns(&self, window: &Window) -> theme::Columns {
        let width = f32::from(window.viewport_size().width);
        let mut columns = match theme::is_classic() {
            true => classic::columns(width),
            false => theme::columns(width, self.picker.is_some()),
        };
        if !self.show_preview {
            columns.pane = None;
        }
        columns
    }

    // ── navigation ───────────────────────────────────────────────────────────

    /// Go to `path` in the active tab, pushing history.
    pub fn navigate(&mut self, path: impl Into<PathBuf>, cx: &mut Context<Self>) {
        let path = path.into();
        let tab = self.tab_mut();
        if tab.path == path {
            // header: from a search back to its folder.
            if tab.search.is_some() {
                return self.end_search(cx);
            }
            return self.reload(cx);
        }
        tab.history.truncate(tab.history_ix + 1);
        tab.history.push(path.clone());
        tab.history_ix = tab.history.len() - 1;
        self.enter(path, None, cx);
    }

    fn enter(&mut self, path: PathBuf, cursor_on: Option<PathBuf>, cx: &mut Context<Self>) {
        self.tab_mut().enter(path, cursor_on);
        self.files.drop.dim();
        toolbar::on_directory_changed(self, cx);
        self.load_active(cx);
    }

    pub fn can_go_back(&self) -> bool {
        self.tab().history_ix > 0
    }

    pub fn can_go_forward(&self) -> bool {
        self.tab().history_ix + 1 < self.tab().history.len()
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        if self.can_go_back() {
            let from = self.tab().path.clone();
            let tab = self.tab_mut();
            tab.history_ix -= 1;
            let path = tab.history[tab.history_ix].clone();
            self.enter(path, Some(from), cx);
        }
    }

    pub fn go_forward(&mut self, cx: &mut Context<Self>) {
        if self.can_go_forward() {
            let tab = self.tab_mut();
            tab.history_ix += 1;
            let path = tab.history[tab.history_ix].clone();
            self.enter(path, None, cx);
        }
    }

    /// Parent folder, leaving the cursor on the folder we came from.
    pub fn go_parent(&mut self, cx: &mut Context<Self>) {
        if self.in_tag_view() {
            return;
        }
        // header: up from a result is the folder it is in.
        if self.tab().has_results()
            && let Some(path) = self.cursor_entry().map(|e| e.path.clone())
        {
            return toolbar::reveal(self, path, cx);
        }
        let from = self.tab().path.clone();
        if let Some(parent) = from.parent().map(Path::to_path_buf) {
            let tab = self.tab_mut();
            tab.history.truncate(tab.history_ix + 1);
            tab.history.push(parent.clone());
            tab.history_ix = tab.history.len() - 1;
            self.enter(parent, Some(from), cx);
        }
    }

    /// Re-read the current directory, keeping cursor and selection.
    pub fn reload(&mut self, cx: &mut Context<Self>) {
        self.load_active(cx);
    }

    /// Re-read, then put the cursor on `path` (and optionally start renaming it).
    pub fn reload_and_focus(&mut self, path: PathBuf, rename: bool, cx: &mut Context<Self>) {
        // header: `path` is in the folder; a search may not have found it.
        self.end_search(cx);
        let tab = self.tab_mut();
        tab.pending_cursor = Some(path);
        tab.pending_rename = rename;
        self.load_active(cx);
    }

    // ── header: search inside folders ────────────────────────────────────────
    // A search puts what it found in the place of the folder's rows, so that the cursor,
    // opening, Quick Look, the details pane and the menus need not know about it.

    /// The rows come from many folders: a tag view, or the results of a search.
    pub fn lists_many_folders(&self) -> bool {
        self.in_tag_view() || self.tab().has_results()
    }

    /// The view the files are shown in: always the list while filtering or searching.
    pub fn shown_view(&self) -> ViewMode {
        if theme::is_classic() {
            // A filter keeps the grid; the results of a search are a list over it.
            return if self.tab().has_results() { ViewMode::List } else { self.view_mode };
        }
        if toolbar::is_finding(self) { ViewMode::List } else { self.view_mode }
    }

    /// Put the folder's own rows aside: results are on their way.
    pub fn hold_folder(&mut self, tab_id: u64, cx: &mut Context<Self>) {
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
        let cursor = tab.cursor_entry().map(|e| e.path.clone());
        let Some(search) = tab.search.as_mut().filter(|search| search.held.is_none()) else { return };
        // The classic design goes on showing the folder where it was scrolled to; the results
        // scroll on their own.
        let scroll = tab.scroll.clone();
        if theme::is_classic() {
            tab.scroll = UniformListScrollHandle::new();
        }
        search.held = Some(toolbar::HeldFolder { entries: std::mem::take(&mut tab.entries), cursor, scroll });
        // A read of the folder that is still running must not replace the results.
        tab.generation += 1;
        tab.visible.clear();
        tab.selected.clear();
        tab.anchor = None;
        tab.cursor = 0;
        tab.load = LoadState::Loading;
        tab.loading_since = Instant::now();
        tab.found = Arc::default();
        cx.notify();
    }

    /// `entries` are the rows now. `same`: they answer the same question as the rows before,
    /// so the cursor and the selection stay.
    pub fn show_found(&mut self, tab_id: u64, entries: Vec<Entry>, same: bool, cx: &mut Context<Self>) {
        let (sort, show_hidden) = (self.sort, self.show_hidden);
        let is_active = self.tab().id == tab_id;
        let Some(tab) = self.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
        if same {
            tab.pending_cursor = tab.pending_cursor.take().or_else(|| tab.cursor_entry().map(|e| e.path.clone()));
        } else {
            tab.cursor = 0;
            tab.selected.clear();
            tab.anchor = None;
        }
        tab.entries = entries;
        tab.visible.clear();
        tab.load = LoadState::Ready;
        tab.recompute(sort, show_hidden);
        tab.pending_cursor = None;
        tab.pending_rename = false;
        if is_active {
            let tab = self.tab();
            tab.scroll.scroll_to_item(tab.cursor, ScrollStrategy::Top);
            git::refresh(self, cx);
            sidebar::on_directory_loaded(self, cx);
            self.selection_changed(cx);
        }
        cx.notify();
    }

    /// Put the folder's own rows back in place of the results (the search goes on).
    pub fn release_folder(&mut self, cx: &mut Context<Self>) {
        let (sort, show_hidden) = (self.sort, self.show_hidden);
        let tab = self.tab_mut();
        let Some(held) = tab.search.as_mut().and_then(|search| search.held.take()) else { return };
        tab.entries = held.entries;
        tab.scroll = held.scroll;
        tab.visible.clear();
        tab.selected.clear();
        tab.anchor = None;
        tab.cursor = 0;
        tab.load = LoadState::Ready;
        tab.pending_cursor = held.cursor;
        tab.recompute(sort, show_hidden);
        tab.pending_cursor = None;
        tab.scroll.scroll_to_item(tab.cursor, ScrollStrategy::Center);
        self.selection_changed(cx);
        // What was done to the results may have changed the folder.
        self.load_active(cx);
    }

    /// Leave the search: the folder is back, with the cursor where it was.
    pub fn end_search(&mut self, cx: &mut Context<Self>) {
        if self.tab().search.is_none() {
            return;
        }
        self.release_folder(cx);
        self.tab_mut().search = None;
        toolbar::on_directory_changed(self, cx);
        cx.notify();
    }

    fn load_active(&mut self, cx: &mut Context<Self>) {
        // header: the rows are results; look for them again.
        if self.tab().has_results() {
            return toolbar::rerun_search(self, cx);
        }
        let tab = self.tab_mut();
        tab.generation += 1;
        let (tab_id, generation, path) = (tab.id, tab.generation, tab.path.clone());
        if tab.entries.is_empty() {
            tab.load = LoadState::Loading;
            tab.loading_since = Instant::now();
        }
        tab.found = Arc::default();
        let found = tab.found.clone();
        // A tag view has no directory: its entries are the tagged paths that still exist.
        let tagged = fs_model::tag_of(&path).map(|name| sidebar::paths_with_tag(self, name));
        let task = cx.background_spawn({
            let path = path.clone();
            async move {
                match tagged {
                    Some(paths) => Ok(paths.iter().filter_map(|p| Entry::from_path(p)).collect()),
                    None => fs_model::read_dir(&path, &found),
                }
            }
        });
        cx.spawn(async move |this, cx| {
            let result = task.await;
            this.update(cx, |this, cx| {
                let (sort, show_hidden) = (this.sort, this.show_hidden);
                let Some(tab) = this.tabs.iter_mut().find(|t| t.id == tab_id) else { return };
                if tab.generation != generation {
                    return;
                }
                match result {
                    Ok(entries) => {
                        // header: `visible` points into the old entries, so note now what the
                        // cursor is on.
                        if tab.pending_cursor.is_none() {
                            tab.pending_cursor = tab.cursor_entry().map(|e| e.path.clone());
                        }
                        tab.entries = entries;
                        tab.visible.clear();
                        tab.load = LoadState::Ready;
                    }
                    Err(err) => {
                        tab.entries.clear();
                        tab.load = LoadState::Error(err);
                    }
                }
                tab.recompute(sort, show_hidden);
                let rename = tab.pending_cursor.take().filter(|_| std::mem::take(&mut tab.pending_rename));
                let failed = matches!(tab.load, LoadState::Error(_));
                let (row, is_active) = (tab.cursor, this.tabs[this.active_tab].id == tab_id);
                // A folder that cannot be read is no place to drop files.
                if failed && is_active {
                    this.files.drop.dim();
                }
                if is_active {
                    this.tab().scroll.scroll_to_item(row, ScrollStrategy::Center);
                    git::refresh(this, cx);
                    sidebar::on_directory_loaded(this, cx);
                    this.selection_changed(cx);
                    if let Some(path) = rename {
                        file_view::request_rename(this, path, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    /// Re-apply sort / hidden / filter to the active tab.
    pub fn recompute(&mut self, cx: &mut Context<Self>) {
        let (sort, show_hidden) = (self.sort, self.show_hidden);
        self.tab_mut().recompute(sort, show_hidden);
        self.selection_changed(cx);
        cx.notify();
    }

    /// Live filter (toolbar). Never animated.
    pub fn set_filter(&mut self, filter: impl Into<String>, cx: &mut Context<Self>) {
        self.tab_mut().filter = filter.into();
        self.recompute(cx);
    }

    pub fn set_sort(&mut self, sort: SortSpec, cx: &mut Context<Self>) {
        self.sort = sort;
        let show_hidden = self.show_hidden;
        for tab in &mut self.tabs {
            tab.recompute(sort, show_hidden);
        }
        self.selection_changed(cx);
        cx.notify();
    }

    /// Click on a column header: sort by it, or flip direction if already sorted by it.
    pub fn sort_by(&mut self, key: SortKey, cx: &mut Context<Self>) {
        let mut sort = self.sort;
        if sort.key == key {
            sort.ascending = !sort.ascending;
        } else {
            sort.key = key;
            // header: the biggest and the newest first, names and kinds from A to Z.
            sort.ascending = matches!(key, SortKey::Name | SortKey::Type);
        }
        self.set_sort(sort, cx);
    }

    pub fn set_show_hidden(&mut self, show: bool, cx: &mut Context<Self>) {
        self.show_hidden = show;
        self.set_sort(self.sort, cx);
        // header: hidden files are not among the results; look again.
        if self.tab().has_results() {
            self.load_active(cx);
        }
    }

    pub fn set_view_mode(&mut self, mode: ViewMode, cx: &mut Context<Self>) {
        self.view_mode = mode;
        cx.notify();
    }

    // ── cursor & selection ───────────────────────────────────────────────────

    /// Move the cursor to a row of the visible list and scroll it into view.
    pub fn set_cursor(&mut self, row: usize, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        if tab.visible.is_empty() {
            return;
        }
        let row = row.min(tab.visible.len() - 1);
        tab.cursor = row;
        // Shift extends from where the cursor is now.
        tab.anchor = None;
        tab.clicked = None;
        tab.scroll.scroll_to_item(row, ScrollStrategy::Top);
        self.selection_changed(cx);
        cx.notify();
    }

    pub fn move_cursor(&mut self, delta: isize, cx: &mut Context<Self>) {
        let cur = self.tab().cursor as isize;
        self.set_cursor((cur + delta).max(0) as usize, cx);
    }

    /// shift+↑↓: grow/shrink the selection from the anchor row.
    pub fn extend_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        if tab.visible.is_empty() {
            return;
        }
        let anchor = *tab.anchor.get_or_insert(tab.cursor);
        let row = (tab.cursor as isize + delta).clamp(0, tab.visible.len() as isize - 1) as usize;
        let (lo, hi) = (anchor.min(row), anchor.max(row));
        tab.selected = (lo..=hi).filter_map(|r| tab.entry_at(r).map(|e| e.path.clone())).collect();
        tab.cursor = row;
        tab.scroll.scroll_to_item(row, ScrollStrategy::Top);
        self.selection_changed(cx);
        cx.notify();
    }

    /// Select rows `a..=b` (shift-click).
    pub fn select_range(&mut self, a: usize, b: usize, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        let (lo, hi) = (a.min(b), a.max(b));
        tab.selected = (lo..=hi).filter_map(|r| tab.entry_at(r).map(|e| e.path.clone())).collect();
        cx.notify();
    }

    /// ctrl-click / insert: toggle one row in the multi-selection.
    pub fn toggle_selected(&mut self, row: usize, cx: &mut Context<Self>) {
        self.tab_mut().toggle(row);
        cx.notify();
    }

    pub fn select_all(&mut self, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        tab.selected = tab.visible_entries().map(|e| e.path.clone()).collect();
        cx.notify();
    }

    pub fn invert_selection(&mut self, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        tab.selected =
            tab.visible_entries().map(|e| e.path.clone()).filter(|p| !tab.selected.contains(p)).collect();
        cx.notify();
    }

    pub fn clear_selection(&mut self, cx: &mut Context<Self>) {
        let tab = self.tab_mut();
        tab.selected.clear();
        tab.anchor = None;
        cx.notify();
    }

    /// Called whenever the cursor entry may have changed. Fans out to preview / Quick Look.
    pub fn selection_changed(&mut self, cx: &mut Context<Self>) {
        preview::on_cursor_changed(self, cx);
        quicklook::on_cursor_changed(self, cx);
    }

    // ── opening ──────────────────────────────────────────────────────────────

    /// `↵`: enter a folder or open a file with the default application.
    pub fn open_cursor(&mut self, cx: &mut Context<Self>) {
        let Some(entry) = self.cursor_entry().cloned() else { return };
        self.open_entry(&entry, cx);
    }

    pub fn open_entry(&mut self, entry: &Entry, cx: &mut Context<Self>) {
        if entry.is_dir {
            self.navigate(entry.path.clone(), cx);
        } else if picker::on_open_file(self, entry.path.clone(), cx) {
            // Chosen for the application that asked.
        } else {
            // overlays: the same as the first item of the file's menu
            overlays::opener::open(self, &entry.path, cx);
        }
    }

    pub fn copy_path_to_clipboard(&mut self, cx: &mut Context<Self>) {
        let paths: Vec<String> = self.tab().targets().iter().map(|p| p.display().to_string()).collect();
        if !paths.is_empty() {
            cx.write_to_clipboard(ClipboardItem::new_string(paths.join("\n")));
            // overlays: say so
            overlays::path_copied(self, paths.len(), cx);
        }
    }

    // ── tabs ─────────────────────────────────────────────────────────────────

    pub fn new_tab(&mut self, path: Option<PathBuf>, cx: &mut Context<Self>) {
        let path = path.unwrap_or_else(|| self.cwd().to_path_buf());
        let id = self.next_tab_id;
        self.next_tab_id += 1;
        self.tabs.insert(self.active_tab + 1, Tab::new(id, path));
        self.active_tab += 1;
        self.files.drop.dim();
        toolbar::on_directory_changed(self, cx);
        self.load_active(cx);
    }

    pub fn close_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if self.tabs.len() <= 1 {
            return cx.quit();
        }
        self.tabs.remove(ix);
        if self.active_tab > ix || self.active_tab >= self.tabs.len() {
            self.active_tab = self.active_tab.saturating_sub(1);
        }
        self.activate_tab(self.active_tab, cx);
    }

    pub fn activate_tab(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.tabs.len() {
            self.active_tab = ix;
            self.files.drop.dim();
            toolbar::on_directory_changed(self, cx);
            self.load_active(cx);
        }
    }

    pub fn set_theme(&mut self, name: theme::ThemeName, cx: &mut Context<Self>) {
        Theme::apply(name, cx);
        // The other design has rows of another height, and its menus other rows.
        let tab = self.tab();
        tab.scroll.scroll_to_item(tab.cursor, ScrollStrategy::Center);
        toolbar::on_design_changed(self, cx);
        overlays::on_design_changed(self);
        cx.refresh_windows();
    }

    // ── action handlers owned by the shell ───────────────────────────────────

    fn step(&self) -> isize {
        // pane: in Quick Look the arrows go to the next file, also over the grid.
        if self.quicklook.is_open() {
            return 1;
        }
        match self.shown_view() {
            ViewMode::List => 1,
            ViewMode::Grid => self.files.grid_columns.max(1) as isize,
        }
    }

    fn act_cancel(&mut self, _: &Cancel, window: &mut Window, cx: &mut Context<Self>) {
        // Innermost thing first.
        if overlays::cancel(self, window, cx)
            || space::cancel(self, window, cx)
            || quicklook::cancel(self, window, cx)
            || toolbar::cancel(self, window, cx)
            || file_view::cancel(self, window, cx)
        {
            return;
        }
        if !self.tab().selected.is_empty() {
            self.clear_selection(cx);
        } else if !self.tab().filter.is_empty() {
            self.set_filter("", cx);
            toolbar::on_directory_changed(self, cx);
        } else if self.picker.is_some() && self.focus.is_focused(window) {
            return picker::cancel(self, cx);
        }
        self.focus_list(window);
    }

    fn act_move_left(&mut self, _: &MoveLeft, _: &mut Window, cx: &mut Context<Self>) {
        if self.shown_view() == ViewMode::Grid || self.quicklook.is_open() {
            self.move_cursor(-1, cx)
        } else {
            self.go_parent(cx)
        }
    }

    fn act_move_right(&mut self, _: &MoveRight, _: &mut Window, cx: &mut Context<Self>) {
        if self.shown_view() == ViewMode::Grid || self.quicklook.is_open() {
            self.move_cursor(1, cx)
        } else if self.cursor_entry().is_some_and(|e| e.is_dir) {
            self.open_cursor(cx)
        }
    }

    fn act_go_dots(&mut self, _: &GoDots, _: &mut Window, cx: &mut Context<Self>) {
        let home = fs_model::home_dir();
        let dots = [home.join("src/dots"), home.join(".dotfiles"), home.join(".config")]
            .into_iter()
            .find(|p| p.is_dir())
            .unwrap_or(home);
        self.navigate(dots, cx);
    }
}

impl Render for FmApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        let columns = self.columns(window);
        let is_classic = theme::is_classic();
        // The classic design draws the results of a search last, over the files. What opens from
        // them has to come after that.
        let over_results = is_classic && self.tab().has_results();
        let on_top = |layer: AnyElement| match over_results {
            true => deferred(layer).with_priority(2).into_any_element(),
            false => layer,
        };

        let mut key_context = KeyContext::new_with_defaults();
        key_context.add("Fm");
        if self.quicklook.is_open() {
            key_context.add("QuickLook");
        }
        let title = match &self.picker {
            Some(picker) => format!("{} — fm", picker.title()),
            None => format!("ashd-fm — {}", fs_model::display_path(self.cwd())),
        };
        window.set_window_title(&title);

        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .when_some(columns.sidebar, |d, width| d.child(sidebar::render(self, width, window, cx)))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .children((!is_classic).then(|| chrome::tabs(self, window, cx)).flatten())
                    .child(toolbar::render(self, window, cx))
                    .child(file_view::render(self, window, cx)),
            )
            .when_some(columns.pane, |d, width| d.child(preview::render(self, width, window, cx)))
            // space.rs: covers everything but the footer.
            .relative()
            .children(space::render(self, window, cx));

        div()
            .id("fm-root")
            .on_drag_move(cx.listener(file_view::dnd::drag_move_window))
            .on_drag_move(cx.listener(file_view::dnd::drag_move))
            .on_drop(cx.listener(file_view::dnd::release))
            // Whatever a drag that ended elsewhere has left.
            .capture_any_mouse_down(cx.listener(|this, _, _, _| this.files.drop.clear()))
            // The chip at the pointer says what the keys held make of a release.
            .on_modifiers_changed(cx.listener(|_, _, window, cx| {
                if cx.has_active_drag() {
                    window.refresh()
                }
            }))
            .key_context(key_context)
            .track_focus(&self.focus)
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .overflow_hidden()
            .text_color(t.fg)
            .font_family(t.font_sans.clone())
            .map(|d| match is_classic {
                true => d
                    .bg(t.surface_2)
                    .border_1()
                    .border_color(if window.is_window_active() { t.accent } else { t.frame })
                    .text_size(px(13.))
                    .line_height(px(20.)),
                false => d.bg(t.bg).text_size(px(theme::TEXT_BASE)).line_height(px(21.)),
            })
            // shell
            .on_action(cx.listener(|this, _: &Open, _, cx| {
                if !quicklook::open_primary(this, cx) && !picker::on_open_selection(this, cx) {
                    this.open_cursor(cx)
                }
            }))
            .on_action(cx.listener(|this, _: &MoveUp, _, cx| this.move_cursor(-this.step(), cx)))
            .on_action(cx.listener(|this, _: &MoveDown, _, cx| this.move_cursor(this.step(), cx)))
            .on_action(cx.listener(Self::act_move_left))
            .on_action(cx.listener(Self::act_move_right))
            .on_action(cx.listener(|this, _: &MoveFirst, _, cx| this.set_cursor(0, cx)))
            .on_action(cx.listener(|this, _: &MoveLast, _, cx| this.set_cursor(usize::MAX, cx)))
            .on_action(cx.listener(|this, _: &PageUp, _, cx| this.move_cursor(-20 * this.step(), cx)))
            .on_action(cx.listener(|this, _: &PageDown, _, cx| this.move_cursor(20 * this.step(), cx)))
            .on_action(cx.listener(|this, _: &Parent, _, cx| this.go_parent(cx)))
            .on_action(cx.listener(|this, _: &ExtendUp, _, cx| this.extend_selection(-this.step(), cx)))
            .on_action(cx.listener(|this, _: &ExtendDown, _, cx| this.extend_selection(this.step(), cx)))
            .on_action(cx.listener(|this, _: &ToggleSelect, _, cx| {
                this.toggle_selected(this.tab().cursor, cx);
                this.move_cursor(1, cx);
            }))
            .on_action(cx.listener(|this, _: &SelectAll, _, cx| this.select_all(cx)))
            .on_action(cx.listener(|this, _: &InvertSelection, _, cx| this.invert_selection(cx)))
            .on_action(cx.listener(|this, _: &CopyPath, _, cx| this.copy_path_to_clipboard(cx)))
            .on_action(cx.listener(|this, _: &NewTab, _, cx| this.new_tab(None, cx)))
            .on_action(cx.listener(|this, _: &CloseTab, _, cx| this.close_tab(this.active_tab, cx)))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| {
                this.activate_tab((this.active_tab + 1) % this.tabs.len(), cx)
            }))
            .on_action(cx.listener(|this, _: &PrevTab, _, cx| {
                this.activate_tab((this.active_tab + this.tabs.len() - 1) % this.tabs.len(), cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleGrid, _, cx| {
                let mode = if this.view_mode == ViewMode::List { ViewMode::Grid } else { ViewMode::List };
                this.set_view_mode(mode, cx)
            }))
            .on_action(cx.listener(|this, _: &ToggleHidden, _, cx| this.set_show_hidden(!this.show_hidden, cx)))
            .on_action(cx.listener(|this, _: &TogglePreview, _, cx| {
                this.show_preview = !this.show_preview;
                cx.notify()
            }))
            .on_action(cx.listener(|this, _: &GoBack, _, cx| this.go_back(cx)))
            .on_action(cx.listener(|this, _: &GoForward, _, cx| this.go_forward(cx)))
            .on_action(cx.listener(|this, _: &GoHome, _, cx| this.navigate(fs_model::home_dir(), cx)))
            .on_action(cx.listener(Self::act_go_dots))
            .on_action(cx.listener(|this, _: &GoTrash, _, cx| this.navigate(fs_model::trash_dir(), cx)))
            .on_action(cx.listener(|this, _: &Refresh, _, cx| this.reload(cx)))
            .on_action(cx.listener(|this, _: &NextTheme, _, cx| {
                let next = theme(cx).name.next();
                this.set_theme(next, cx)
            }))
            .on_action(cx.listener(Self::act_cancel))
            .on_action(cx.listener(|this, _: &PickerAccept, _, cx| picker::accept(this, cx)))
            .on_action(cx.listener(|this, _: &Extract, _, cx| {
                let targets = this.tab().targets();
                ops::extract::extract(this, targets, cx)
            }))
            .on_action(cx.listener(|this, _: &OpenTerminal, _, cx| {
                // In a tag view: the folder of the item under the cursor.
                // header: the same for the results of a search.
                let dir = match this.real_cwd().filter(|_| !this.tab().has_results()) {
                    Some(dir) => Some(dir.to_path_buf()),
                    None => this.cursor_entry().and_then(|e| e.path.parent().map(Path::to_path_buf)),
                };
                if let Some(dir) = dir {
                    overlays::open_terminal(this, &dir, cx)
                }
            }))
            // toolbar.rs
            .on_action(cx.listener(toolbar::act_filter))
            .on_action(cx.listener(toolbar::act_recursive_search))
            .on_action(cx.listener(toolbar::act_edit_path))
            .on_action(cx.listener(toolbar::act_sort_menu))
            // sidebar.rs
            .on_action(cx.listener(sidebar::act_toggle_pin))
            // file_view.rs
            .on_action(cx.listener(file_view::act_rename))
            // quicklook.rs
            .on_action(cx.listener(quicklook::act_toggle))
            .on_action(cx.listener(quicklook::act_fullscreen))
            // ops.rs / overlays.rs
            .on_action(cx.listener(ops::act_copy))
            .on_action(cx.listener(ops::act_cut))
            .on_action(cx.listener(ops::act_paste))
            .on_action(cx.listener(ops::act_trash))
            .on_action(cx.listener(ops::act_delete_permanently))
            .on_action(cx.listener(ops::act_new_file))
            .on_action(cx.listener(ops::act_new_folder))
            .on_action(cx.listener(overlays::act_key_hints))
            // space.rs
            .on_action(cx.listener(space::act_open))
            // layout
            .children(is_classic.then(|| chrome::tabs(self, window, cx)).flatten())
            .child(body)
            .children(is_classic.then(|| chrome::footer(self, window, cx)))
            .child(match self.picker.is_some() {
                true => picker::render(self, window, cx),
                false if is_classic => chrome::hint_bar(self, window, cx),
                false => chrome::footer(self, window, cx),
            })
            // layers above the window content, bottom to top
            .children(quicklook::render(self, window, cx).map(on_top))
            .children(overlays::render(self, window, cx).into_iter().map(on_top))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(names: &[&str]) -> Tab {
        let mut tab = Tab::new(0, "/d".into());
        tab.entries = names
            .iter()
            .map(|name| Entry {
                name: name.to_string().into(),
                path: Path::new("/d").join(name),
                is_dir: false,
                is_symlink: false,
                symlink_target: None,
                size: 1,
                child_count: None,
                modified: None,
                mode: 0o644,
                hidden: false,
                file_type: fs_model::FileType::Text,
            })
            .collect();
        tab.visible = (0..names.len()).collect();
        tab
    }

    #[test]
    fn ctrl_click_adds_to_the_clicked_row() {
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        let mut tab = tab(&["a", "b", "c", "d"]);
        // Clicked `b`, then ctrl+click on `d`, and once more on `d`.
        tab.cursor = 1;
        tab.clicked = Some("/d/b".into());
        tab.select_clicked(3);
        tab.toggle(3);
        assert_eq!(tab.targets(), paths(&["/d/b", "/d/d"]));
        tab.cursor = 3;
        tab.select_clicked(3);
        tab.toggle(3);
        assert_eq!(tab.targets(), paths(&["/d/b"]));

        // A cursor nobody put there with a click is not taken along.
        tab.selected.clear();
        tab.cursor = 0;
        tab.select_clicked(2);
        tab.toggle(2);
        assert_eq!(tab.targets(), paths(&["/d/c"]));
        // Nor is a clicked row the cursor has left since.
        tab.selected.clear();
        tab.clicked = Some("/d/b".into());
        tab.select_clicked(2);
        assert!(tab.selected.is_empty());
        // Ctrl+click on the clicked row itself selects it.
        tab.clicked = Some("/d/a".into());
        tab.select_clicked(0);
        tab.toggle(0);
        assert_eq!(tab.selected.len(), 1);
    }

    #[test]
    fn a_click_is_forgotten_in_another_folder() {
        let mut tab = tab(&["dir", "b"]);
        tab.clicked = Some("/d/dir".into());
        let (entries, visible) = (tab.entries.clone(), tab.visible.clone());
        // Into the folder and back: the cursor is on it again, but nobody clicked it here.
        tab.enter("/d/dir".into(), None);
        tab.enter("/d".into(), Some("/d/dir".into()));
        (tab.entries, tab.visible, tab.cursor) = (entries, visible, 0);
        tab.select_clicked(1);
        tab.toggle(1);
        assert_eq!(tab.targets(), [PathBuf::from("/d/b")]);
    }
}
