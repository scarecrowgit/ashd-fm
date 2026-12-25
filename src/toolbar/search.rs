//! The filter (`/`) and search inside folders (`ctrl+/`): both are one large field in place of
//! the title. The filter narrows the rows of the tab; a search replaces them with what it
//! found (see `FmApp::hold_folder` and the functions next to it), so everything that works on
//! a row works on a result.

pub(super) mod classic;

use std::{
    collections::VecDeque,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime},
};

use gpui::{
    AnyElement, Context, Entity, Focusable, FontWeight, UniformListScrollHandle, Window, div, prelude::*, px,
};

use super::path;
use crate::{
    app::FmApp,
    fs_model::{self, Entry, natural_cmp},
    text_input::{TextInput, TextInputEvent},
    theme::{self, theme},
    ui,
};

const FILTER_PLACEHOLDER: &str = "Which file?";
const SEARCH_PLACEHOLDER: &str = "What are you looking for?";

/// What the empty field says in the design in use.
pub(super) fn placeholder(searching: bool) -> &'static str {
    match (theme::is_classic(), searching) {
        (false, false) => FILTER_PLACEHOLDER,
        (false, true) => SEARCH_PLACEHOLDER,
        (true, false) => classic::FILTER_PLACEHOLDER,
        (true, true) => classic::SEARCH_PLACEHOLDER,
    }
}

/// Names looked at before a search gives up.
const MAX_VISITED: usize = 200_000;
const MAX_RESULTS: usize = 500;
const DEBOUNCE_MS: u64 = 150;

/// The field in the header. What is asked belongs to the tab: `Tab::filter`, `Tab::search`.
pub(super) struct FilterState {
    pub(super) input: Entity<TextInput>,
    /// Asked for with `/`: shown while still empty.
    open: bool,
}

impl FilterState {
    pub(super) fn new(input: Entity<TextInput>) -> Self {
        FilterState { input, open: false }
    }
}

/// A search inside the folder of a tab (`Tab::search`).
pub struct SearchView {
    /// What is asked for now; empty before anything is typed.
    query: String,
    /// What the rows of the tab answer.
    found: Option<Found>,
    /// The folder's own rows, while the results stand in their place.
    pub held: Option<HeldFolder>,
    /// Stops the walk of a superseded search; also tells the searches apart.
    cancel: Arc<AtomicBool>,
}

pub struct HeldFolder {
    pub entries: Vec<Entry>,
    pub cursor: Option<PathBuf>,
    pub scroll: UniformListScrollHandle,
}

struct Found {
    query: String,
    limit: Option<Limit>,
}

/// Why a search stopped before it had seen everything.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Limit {
    Results,
    Visited,
}

impl SearchView {
    fn new() -> Self {
        SearchView { query: String::new(), found: None, held: None, cancel: Arc::default() }
    }

    /// The query the rows on screen answer.
    pub fn answered(&self) -> Option<&str> {
        self.found.as_ref().map(|found| found.query.as_str())
    }

    /// The search gave up before it had seen every name.
    pub fn gave_up(&self) -> bool {
        self.found.as_ref().is_some_and(|found| found.limit == Some(Limit::Visited))
    }
}

impl Drop for SearchView {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

// ── behaviour ────────────────────────────────────────────────────────────────

/// The field stands in the header instead of the title.
pub(super) fn is_shown(app: &FmApp) -> bool {
    app.toolbar.filter.open || app.tab().search.is_some() || !app.tab().filter.is_empty()
}

/// `/`: show the field and select what is in it.
pub(super) fn focus_filter(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    path::leave_edit(app, cx);
    app.toolbar.filter.open = true;
    let input = app.toolbar.filter.input.clone();
    input.update(cx, |input, cx| input.select_all_text(cx));
    input.focus_handle(cx).focus(window);
    cx.notify();
}

/// Back to the title, unless there is still something in the field.
pub(super) fn close_field(app: &mut FmApp, cx: &mut Context<FmApp>) {
    app.toolbar.filter.open = false;
    cx.notify();
}

/// Make the field show what the active tab is filtered by or searched for.
pub(super) fn sync_from_tab(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let tab = app.tab();
    let (text, searching) = match &tab.search {
        Some(search) => (search.query.clone(), true),
        None => (tab.filter.clone(), false),
    };
    app.toolbar.filter.input.update(cx, |input, cx| {
        input.set_placeholder(placeholder(searching), cx);
        if input.text().trim() != text.trim() || text.is_empty() {
            input.set_text(text, cx);
        }
    });
}

/// `ctrl+/`: search inside folders. Whatever was typed as a filter becomes the first query.
pub(super) fn enter_search(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    if app.tab().search.is_none() {
        let tab = app.tab_mut();
        let query = std::mem::take(&mut tab.filter);
        tab.search = Some(SearchView::new());
        app.toolbar.filter.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder(true), cx);
            input.set_text(query, cx);
        });
        start(app, false, cx);
    }
    focus_filter(app, window, cx);
}

/// Focus left the field: with nothing in it there is nothing to show.
pub(super) fn on_blur(app: &mut FmApp, cx: &mut Context<FmApp>) {
    if app.toolbar.filter.input.read(cx).text().trim().is_empty() {
        close_field(app, cx);
        app.end_search(cx);
    }
}

pub(super) fn on_input_event(
    app: &mut FmApp,
    input: &Entity<TextInput>,
    event: &TextInputEvent,
    window: &mut Window,
    cx: &mut Context<FmApp>,
) {
    let searching = app.tab().search.is_some();
    match event {
        TextInputEvent::Changed if searching => start(app, true, cx),
        TextInputEvent::Changed => {
            let text = input.read(cx).text().to_string();
            app.set_filter(text, cx);
        }
        // Keep what was found, give the keys to the list.
        TextInputEvent::Submit => {
            if app.tab().search.as_ref().is_some_and(|s| s.answered() != Some(s.query.as_str())) {
                start(app, false, cx);
            }
            app.focus_list(window);
        }
        TextInputEvent::Cancel => {
            if searching {
                app.end_search(cx);
            } else {
                input.update(cx, |input, cx| input.set_text("", cx));
                if !app.tab().filter.is_empty() {
                    app.set_filter("", cx);
                }
                close_field(app, cx);
            }
            app.focus_list(window);
        }
        // The arrows walk the rows while the field keeps the letters.
        TextInputEvent::Up => app.move_cursor(-1, cx),
        TextInputEvent::Down => app.move_cursor(1, cx),
        TextInputEvent::Tab => {}
        TextInputEvent::Blur => on_blur(app, cx),
    }
}

/// Search for what is in the field, now or after the debounce.
fn start(app: &mut FmApp, debounce: bool, cx: &mut Context<FmApp>) {
    let query = app.toolbar.filter.input.read(cx).text().trim().to_string();
    let Some(search) = app.tab_mut().search.as_mut() else { return };
    if debounce && search.query == query {
        return; // only a space
    }
    search.query = query;
    if search.query.is_empty() {
        search.cancel.store(true, Ordering::Relaxed);
        search.found = None;
        app.release_folder(cx);
        return cx.notify();
    }
    run(app, debounce, cx);
}

/// Look again for the same: something may have changed on disk.
pub fn rerun(app: &mut FmApp, cx: &mut Context<FmApp>) {
    run(app, false, cx);
}

/// Supersedes any running search of the tab.
fn run(app: &mut FmApp, debounce: bool, cx: &mut Context<FmApp>) {
    let (root, show_hidden, tab_id) = (app.cwd().to_path_buf(), app.show_hidden, app.tab().id);
    let Some(search) = app.tab_mut().search.as_mut() else { return };
    search.cancel.store(true, Ordering::Relaxed);
    let cancel = Arc::new(AtomicBool::new(false));
    search.cancel = cancel.clone();
    let query = search.query.clone();
    // Still the search of this tab, or has another taken its place?
    let is_current = {
        let cancel = cancel.clone();
        move |app: &FmApp| {
            let search = app.tabs.iter().find(|t| t.id == tab_id).and_then(|t| t.search.as_ref());
            search.is_some_and(|s| Arc::ptr_eq(&s.cancel, &cancel)) && !cancel.load(Ordering::Relaxed)
        }
    };
    cx.spawn(async move |this, cx| {
        if debounce {
            cx.background_executor().timer(Duration::from_millis(DEBOUNCE_MS)).await;
        }
        let held = this.update(cx, |app, cx| {
            let current = is_current(app);
            if current {
                app.hold_folder(tab_id, cx);
            }
            current
        });
        if !matches!(held, Ok(true)) {
            return;
        }
        let needle = query.to_lowercase();
        let task = cx.background_executor().spawn(async move { walk(&root, &needle, show_hidden, MAX_VISITED, &cancel) });
        let (entries, limit) = task.await;
        this.update(cx, |app, cx| {
            if !is_current(app) {
                return;
            }
            let Some(search) = app.tabs.iter_mut().find(|t| t.id == tab_id).and_then(|t| t.search.as_mut()) else {
                return;
            };
            let same = search.answered() == Some(query.as_str());
            search.found = Some(Found { query, limit });
            app.show_found(tab_id, entries, same, cx);
        })
        .ok();
    })
    .detach();
    cx.notify();
}

/// Blocking breadth-first walk over the names below `root`; what fits best comes first.
/// Symlinks are reported but never followed; dotfiles are skipped (and not descended into)
/// unless `show_hidden`.
fn walk(root: &Path, needle: &str, show_hidden: bool, max_visited: usize, cancel: &AtomicBool) -> (Vec<Entry>, Option<Limit>) {
    let mut hits: Vec<(usize, usize, String, PathBuf)> = Vec::new();
    let mut limit = None;
    let mut queue = VecDeque::from([(root.to_path_buf(), 0usize)]);
    let mut visited = 0usize;
    'walk: while let Some((dir, depth)) = queue.pop_front() {
        let Ok(read) = fs::read_dir(&dir) else { continue };
        for entry in read.flatten() {
            if cancel.load(Ordering::Relaxed) {
                return (Vec::new(), None);
            }
            visited += 1;
            if visited > max_visited {
                limit = Some(Limit::Visited);
                break 'walk;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            // ops: what a copy has not finished is never a result.
            if (!show_hidden && name.starts_with('.')) || crate::ops::is_ours(&entry.file_name()) {
                continue;
            }
            if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                queue.push_back((entry.path(), depth + 1));
            }
            if let Some((start, _)) = find_ignore_case(&name, needle) {
                if hits.len() == MAX_RESULTS {
                    limit = Some(Limit::Results);
                    break 'walk;
                }
                hits.push((start, depth, name, entry.path()));
            }
        }
    }
    // Names that begin with it, then the ones close by.
    hits.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then_with(|| natural_cmp(&a.2, &b.2)));
    let entries = hits
        .iter()
        .take_while(|_| !cancel.load(Ordering::Relaxed))
        .filter_map(|(.., path)| Entry::from_path(path))
        .collect();
    (entries, limit)
}

/// Byte range of the first case-insensitive occurrence of `needle` (already lower-case).
pub fn find_ignore_case(haystack: &str, needle: &str) -> Option<(usize, usize)> {
    if needle.is_empty() {
        return None;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        return haystack.to_ascii_lowercase().find(needle).map(|start| (start, start + needle.len()));
    }
    // Lower-casing can change byte lengths, so match char by char on the original string.
    haystack.char_indices().find_map(|(start, _)| {
        let mut rest = needle;
        for (offset, ch) in haystack[start..].char_indices() {
            for lower in ch.to_lowercase() {
                rest = rest.strip_prefix(lower)?;
            }
            if rest.is_empty() {
                return Some((start, start + offset + ch.len_utf8()));
            }
        }
        None
    })
}

/// How long ago: `now`, `2 min`, `3 h`, `4 d`, `3 mo`, `1 y`.
pub fn age(t: Option<SystemTime>) -> String {
    const UNITS: [(u64, &str); 5] = [(365 * 86400, "y"), (30 * 86400, "mo"), (86400, "d"), (3600, "h"), (60, "min")];
    let Some(t) = t else { return "—".into() };
    // A date in the future (another machine's clock) is as good as now.
    let secs = SystemTime::now().duration_since(t).unwrap_or_default().as_secs();
    match UNITS.iter().find(|(unit, _)| secs >= *unit) {
        Some((unit, name)) => format!("{} {name}", secs / unit),
        None => "now".into(),
    }
}

// ── rendering ────────────────────────────────────────────────────────────────

/// The line under the field.
fn note(app: &FmApp) -> String {
    let tab = app.tab();
    let place = path::title_lines(app.cwd()).1;
    let Some(search) = &tab.search else {
        let shown = tab.visible.len();
        if app.in_tag_view() {
            return format!("{shown} of {} with this tag", tab.entries.len());
        }
        let all = tab.entries.iter().filter(|e| app.show_hidden || !e.hidden).count();
        return format!("{shown} of {all} in this folder. Ctrl+/ looks inside folders too");
    };
    let Some(found) = &search.found else {
        let what = if search.query.is_empty() { "Looks at the names in every folder inside" } else { "Looking inside" };
        return format!("{what} {place}");
    };
    let count = tab.entries.len();
    let what = if tab.entries.iter().any(|e| e.is_dir) { "item" } else { "file" };
    let s = if count == 1 { "" } else { "s" };
    match found.limit {
        None => format!("{count} {what}{s} inside {place}, names only"),
        Some(Limit::Results) => format!("The first {count} {what}s inside {place}. Type more to see fewer"),
        Some(Limit::Visited) => {
            format!("{count} {what}{s} among the first {} names inside {place}", fs_model::format_count(MAX_VISITED))
        }
    }
}

/// The filter or the search, in place of the whole header.
pub(super) fn field(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    div()
        .flex_1()
        .min_w_0()
        .child(
            div()
                .id("filter-field")
                .w_full()
                .flex()
                // 39 high like a line of the mock, but with a cursor no taller than the letters.
                .pt(px(4.))
                .pb(px(10.))
                .border_b_1()
                .border_color(t.line_strong)
                .text_size(px(theme::TEXT_TITLE))
                .line_height(px(31.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.fg_strong)
                .child(app.toolbar.filter.input.clone()),
        )
        .child(ui::small(note(app), cx).mt(px(6.)).truncate())
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_whatever_the_case() {
        assert_eq!(find_ignore_case("x-Ray-notes.md", "ray"), Some((2, 5)));
        assert_eq!(find_ignore_case("ключ.txt", "ЮЧ".to_lowercase().as_str()), Some((4, 8)));
        assert_eq!(find_ignore_case("flake.nix", "qwzx"), None);
        assert_eq!(find_ignore_case("flake.nix", ""), None);
    }

    #[test]
    fn best_match_first() {
        let root = std::env::temp_dir().join(format!("ashd-fm-search-{}", std::process::id()));
        for (dir, name) in [("a/deep", "ray.rs"), ("home", "tray.nix"), ("tests", "arrays.nix"), (".git", "ray")] {
            fs::create_dir_all(root.join(dir)).unwrap();
            fs::write(root.join(dir).join(name), "").unwrap();
        }
        let run = |hidden, max| {
            let (entries, limit) = walk(&root, "ray", hidden, max, &AtomicBool::new(false));
            (entries.iter().map(|e| e.name.to_string()).collect::<Vec<_>>(), limit)
        };
        assert_eq!(run(false, 100), (vec!["ray.rs".into(), "tray.nix".into(), "arrays.nix".into()], None));
        assert_eq!(run(true, 100).0.len(), 4);
        assert_eq!(run(false, 2).1, Some(Limit::Visited));
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn ages() {
        let ago = |secs| age(Some(SystemTime::now() - Duration::from_secs(secs)));
        assert_eq!(ago(5), "now");
        assert_eq!(ago(130), "2 min");
        assert_eq!(ago(3 * 3600), "3 h");
        assert_eq!(ago(4 * 86400), "4 d");
        assert_eq!(ago(95 * 86400), "3 mo");
        assert_eq!(ago(400 * 86400), "1 y");
        assert_eq!(age(None), "—");
    }
}
