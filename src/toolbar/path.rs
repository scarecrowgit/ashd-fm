//! Where you are, as a title under the folder above it, and the field that takes its place
//! while a path is typed, with completions.

use std::{
    collections::HashMap,
    fs,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use gpui::{
    Animation, AnimationExt, AnyElement, Context, Entity, Focusable, MouseButton, SharedString, Window, deferred,
    div, prelude::*, px,
};

use super::keep_focus;
use crate::{
    app::FmApp,
    fs_model::{self, natural_cmp},
    icons::icon,
    text_input::{TextInput, TextInputEvent},
    theme::{self, Theme, theme},
    ui,
};

/// Rows in the list of completions.
const MAX_CANDIDATES: usize = 8;
/// Entries read from one directory for autocomplete.
const MAX_LISTING: usize = 5000;
/// The completions begin this far below the top of the field, 11px under its line…
const POPUP_TOP: f32 = 46.;
/// …and rise this far while they appear.
const POPUP_RISE: f32 = 8.;

#[derive(Clone)]
struct DirItem {
    name: String,
    is_dir: bool,
}

pub(super) struct PathBarState {
    pub(super) input: Entity<TextInput>,
    pub(super) editing: bool,
    /// "No such directory: …" — shown until the text changes.
    error: Option<SharedString>,
    candidates: Vec<DirItem>,
    /// The row chosen with the arrows; without one, [`PathBarState::lit`] says which is meant.
    highlight: Option<usize>,
    /// Items in the folders among the candidates, by name, as far as they are counted.
    counts: HashMap<String, usize>,
    /// The typed text up to and including its last `/`, and what follows it.
    typed_dir: String,
    typed_segment: String,
    /// Cached listing of the directory being completed in.
    listing: Option<(PathBuf, Arc<Vec<DirItem>>)>,
    /// Bumped on every text change; stale background results are dropped.
    generation: u64,
    /// Animation key: bumped whenever the dropdown (re)appears.
    epoch: usize,
}

impl PathBarState {
    pub(super) fn new(input: Entity<TextInput>) -> Self {
        PathBarState {
            input,
            editing: false,
            error: None,
            candidates: Vec::new(),
            highlight: None,
            counts: HashMap::new(),
            typed_dir: String::new(),
            typed_segment: String::new(),
            listing: None,
            generation: 0,
            epoch: 0,
        }
    }

    fn popup_visible(&self) -> bool {
        self.error.is_some() || !self.candidates.is_empty()
    }

    /// The candidate `enter` goes to: the one chosen with the arrows, or else what the typed
    /// name begins. Nothing while the path ends in `/`: that is a folder as it stands.
    fn lit(&self) -> Option<usize> {
        if self.error.is_some() {
            return None;
        }
        self.highlight.or_else(|| implied(&self.candidates, &self.typed_segment))
    }

    fn candidate_text(&self, item: &DirItem) -> String {
        format!("{}{}{}", self.typed_dir, item.name, if item.is_dir { "/" } else { "" })
    }

    /// Re-filter the cached listing by the typed segment.
    fn apply_listing(&mut self) {
        let was_visible = self.popup_visible();
        let needle = self.typed_segment.to_lowercase();
        let hidden_too = self.typed_segment.starts_with('.');
        self.candidates = match &self.listing {
            Some((_, items)) => items
                .iter()
                .filter(|it| (hidden_too || !it.name.starts_with('.')) && it.name.to_lowercase().starts_with(&needle))
                .take(MAX_CANDIDATES)
                .cloned()
                .collect(),
            None => Vec::new(),
        };
        self.highlight = None;
        self.counts.clear();
        if !was_visible && self.popup_visible() {
            self.epoch += 1;
        }
    }
}

// ── behaviour ────────────────────────────────────────────────────────────────

pub(super) fn start_edit(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    // A tag view has no path to edit: start from home.
    let mut text = fs_model::display_path(app.real_cwd().unwrap_or(&fs_model::home_dir()));
    if !text.ends_with('/') {
        text.push('/');
    }
    let st = &mut app.toolbar.path;
    st.editing = true;
    st.error = None;
    st.candidates.clear();
    st.highlight = None;
    st.listing = None;
    st.generation += 1;
    st.input.update(cx, |input, cx| {
        input.set_text(text, cx);
        input.select_all_text(cx);
    });
    st.input.focus_handle(cx).focus(window);
    cx.notify();
}

/// Back to the title without navigating. Does not move focus (callers do, when they should).
pub(super) fn leave_edit(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let st = &mut app.toolbar.path;
    if !st.editing {
        return;
    }
    st.editing = false;
    st.error = None;
    st.candidates.clear();
    st.highlight = None;
    st.listing = None;
    st.generation += 1;
    cx.notify();
}

pub(super) fn on_input_event(
    app: &mut FmApp,
    _: &Entity<TextInput>,
    event: &TextInputEvent,
    window: &mut Window,
    cx: &mut Context<FmApp>,
) {
    if !app.toolbar.path.editing {
        return;
    }
    match event {
        TextInputEvent::Changed => {
            app.toolbar.path.error = None;
            refresh_candidates(app, cx);
        }
        TextInputEvent::Up => move_highlight(app, -1, cx),
        TextInputEvent::Down => move_highlight(app, 1, cx),
        TextInputEvent::Tab => complete(app, cx),
        TextInputEvent::Submit => submit(app, window, cx),
        TextInputEvent::Cancel => {
            leave_edit(app, cx);
            app.focus_list(window);
        }
        TextInputEvent::Blur => leave_edit(app, cx),
    }
}

fn move_highlight(app: &mut FmApp, delta: isize, cx: &mut Context<FmApp>) {
    let st = &mut app.toolbar.path;
    let n = st.candidates.len() as isize;
    if n == 0 || st.error.is_some() {
        return;
    }
    st.highlight = Some(match st.lit() {
        None if delta > 0 => 0,
        None => (n - 1) as usize,
        Some(i) => (i as isize + delta).rem_euclid(n) as usize,
    });
    cx.notify();
}

/// Recompute the candidate list for the current text; reads the directory off the main thread
/// unless it is the one already cached.
fn refresh_candidates(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let text = app.toolbar.path.input.read(cx).text().to_string();
    let cwd = app.cwd().to_path_buf();
    let st = &mut app.toolbar.path;
    st.generation += 1;
    let (typed_dir, typed_segment) = match text.rfind('/') {
        Some(ix) => (text[..=ix].to_string(), text[ix + 1..].to_string()),
        None => (String::new(), text.clone()),
    };
    // A bare `~`, `~user` or an empty field has nothing to complete in.
    let nothing = text.trim().is_empty() || (typed_dir.is_empty() && typed_segment.starts_with('~'));
    st.typed_dir = typed_dir;
    st.typed_segment = typed_segment;
    if nothing {
        st.candidates.clear();
        st.highlight = None;
        cx.notify();
        return;
    }
    let dir = if st.typed_dir.is_empty() { cwd } else { resolve(&st.typed_dir, &cwd) };
    if st.listing.as_ref().is_some_and(|(cached, _)| *cached == dir) {
        st.apply_listing();
        count_candidates(app, cx);
        cx.notify();
        return;
    }
    // Another directory: the old candidates no longer match what is typed.
    st.candidates.clear();
    st.highlight = None;
    st.listing = None;
    let generation = st.generation;
    let task = cx.background_spawn({
        let dir = dir.clone();
        async move { list_dir(&dir) }
    });
    cx.spawn(async move |this, cx| {
        let items = task.await;
        this.update(cx, |app, cx| {
            let st = &mut app.toolbar.path;
            if st.editing && st.generation == generation {
                st.listing = Some((dir, Arc::new(items)));
                st.apply_listing();
                count_candidates(app, cx);
                cx.notify();
            }
        })
        .ok();
    })
    .detach();
    cx.notify();
}

/// `tab`: complete to the candidate chosen with the arrows, the only candidate, the common
/// prefix of all candidates, or else the lit one.
fn complete(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let st = &mut app.toolbar.path;
    if st.candidates.is_empty() || st.error.is_some() {
        return;
    }
    let pick = st.highlight.or((st.candidates.len() == 1).then_some(0));
    let text = match pick {
        Some(ix) => st.candidate_text(&st.candidates[ix]),
        None => {
            let common = common_prefix(st.candidates.iter().map(|c| c.name.as_str()));
            if common.chars().count() > st.typed_segment.chars().count() {
                format!("{}{}", st.typed_dir, common)
            } else {
                st.candidate_text(&st.candidates[st.lit().unwrap_or(0)])
            }
        }
    };
    st.input.update(cx, |input, cx| input.set_text(text, cx));
    refresh_candidates(app, cx);
}

/// `enter`.
fn submit(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    let st = &app.toolbar.path;
    if let Some(ix) = st.lit()
        && ix < st.candidates.len()
    {
        return accept(app, ix, window, cx);
    }
    let text = st.input.read(cx).text().trim().to_string();
    if text.is_empty() {
        leave_edit(app, cx);
        return app.focus_list(window);
    }
    let target = resolve(&text, app.cwd());
    let generation = st.generation;
    let task = cx.background_spawn({
        let target = target.clone();
        async move { fs::metadata(&target).ok().map(|m| m.is_dir()) }
    });
    cx.spawn_in(window, async move |this, cx| {
        let is_dir = task.await;
        this.update_in(cx, |app, window, cx| {
            let st = &mut app.toolbar.path;
            if !st.editing || st.generation != generation {
                return;
            }
            match is_dir {
                Some(true) => go_to_dir(app, target, window, cx),
                Some(false) => go_to_file(app, target, window, cx),
                None => {
                    if !st.popup_visible() {
                        st.epoch += 1;
                    }
                    st.error = Some(format!("No such directory: {text}").into());
                    st.highlight = None;
                    cx.notify();
                }
            }
        })
        .ok();
    })
    .detach();
}

/// Accept a row: folders are entered, files get the cursor in their folder.
fn accept(app: &mut FmApp, ix: usize, window: &mut Window, cx: &mut Context<FmApp>) {
    let st = &app.toolbar.path;
    let Some(item) = st.candidates.get(ix) else { return };
    let target = resolve(&format!("{}{}", st.typed_dir, item.name), app.cwd());
    if item.is_dir {
        go_to_dir(app, target, window, cx);
    } else {
        go_to_file(app, target, window, cx);
    }
}

fn go_to_dir(app: &mut FmApp, dir: PathBuf, window: &mut Window, cx: &mut Context<FmApp>) {
    leave_edit(app, cx);
    app.focus_list(window);
    app.navigate(dir, cx);
}

fn go_to_file(app: &mut FmApp, file: PathBuf, window: &mut Window, cx: &mut Context<FmApp>) {
    leave_edit(app, cx);
    app.focus_list(window);
    reveal(app, file, cx);
}

/// Show `path`'s folder with the cursor on `path` (leaves a search).
pub fn reveal(app: &mut FmApp, path: PathBuf, cx: &mut Context<FmApp>) {
    match path.parent() {
        Some(parent) if parent != app.cwd() => {
            app.navigate(parent.to_path_buf(), cx);
            // The load started by `navigate` is still in flight; it consumes this.
            app.tab_mut().pending_cursor = Some(path);
        }
        Some(_) => app.reload_and_focus(path, false, cx),
        None => app.navigate(path, cx),
    }
}

/// Count what is in the candidate folders, off the main thread.
fn count_candidates(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let st = &app.toolbar.path;
    let Some((dir, _)) = st.listing.clone() else { return };
    let names: Vec<String> = st.candidates.iter().filter(|c| c.is_dir).map(|c| c.name.clone()).collect();
    if names.is_empty() {
        return;
    }
    let generation = st.generation;
    let task = cx.background_spawn(async move {
        let count = |name: String| fs::read_dir(dir.join(&name)).ok().map(|items| (name, items.count()));
        names.into_iter().filter_map(count).collect::<HashMap<_, _>>()
    });
    cx.spawn(async move |this, cx| {
        let counts = task.await;
        this.update(cx, |app, cx| {
            let st = &mut app.toolbar.path;
            if st.editing && st.generation == generation {
                st.counts = counts;
                cx.notify();
            }
        })
        .ok();
    })
    .detach();
}

// ── pure helpers ─────────────────────────────────────────────────────────────

/// Typed text → absolute, lexically normalised path (`~` expanded, relative to `cwd`).
fn resolve(text: &str, cwd: &Path) -> PathBuf {
    let path = fs_model::expand_path(text);
    let path = if path.is_absolute() { path } else { cwd.join(path) };
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other),
        }
    }
    if out.as_os_str().is_empty() { PathBuf::from("/") } else { out }
}

/// Blocking: names in `dir`, folders first. Symlinks to folders count as folders.
fn list_dir(dir: &Path) -> Vec<DirItem> {
    let Ok(read) = fs::read_dir(dir) else { return Vec::new() };
    let mut items: Vec<DirItem> = read
        .filter_map(Result::ok)
        .take(MAX_LISTING)
        .map(|entry| {
            let is_dir = match entry.file_type() {
                Ok(ft) if ft.is_symlink() => fs::metadata(entry.path()).map(|m| m.is_dir()).unwrap_or(false),
                Ok(ft) => ft.is_dir(),
                Err(_) => false,
            };
            DirItem { name: entry.file_name().to_string_lossy().into_owned(), is_dir }
        })
        .collect();
    items.sort_by(|a, b| b.is_dir.cmp(&a.is_dir).then_with(|| natural_cmp(&a.name, &b.name)));
    items
}

/// Longest case-insensitive common prefix, in the first name's casing.
fn common_prefix<'a>(mut names: impl Iterator<Item = &'a str>) -> String {
    let Some(first) = names.next() else { return String::new() };
    let mut prefix: Vec<char> = first.chars().collect();
    for name in names {
        let same = prefix
            .iter()
            .zip(name.chars())
            .take_while(|(a, b)| a.to_lowercase().eq(b.to_lowercase()))
            .count();
        prefix.truncate(same);
    }
    prefix.into_iter().collect()
}

/// The candidate a typed name stands for: the one called exactly that, or else the first.
fn implied(candidates: &[DirItem], segment: &str) -> Option<usize> {
    if segment.is_empty() || candidates.is_empty() {
        return None;
    }
    Some(candidates.iter().position(|c| c.name == segment).unwrap_or(0))
}

/// The two lines of the header: the path of the folder above, with a `/` at the end, and the
/// name of this one. No first line for `/`.
pub(super) fn title_lines(cwd: &Path) -> (Option<String>, String) {
    if let Some(tag) = fs_model::tag_of(cwd) {
        return (Some("Tag".into()), fs_model::tag_label(tag).to_string());
    }
    let above = cwd.parent().map(|parent| {
        let mut text = fs_model::display_path(parent);
        if !text.ends_with('/') {
            text.push('/');
        }
        text
    });
    let name = match cwd.file_name() {
        // The folder is called `files`.
        _ if cwd == fs_model::trash_dir() => "Trash".into(),
        Some(name) => name.to_string_lossy().into_owned(),
        None => "/".into(),
    };
    (above, name)
}

// ── rendering ────────────────────────────────────────────────────────────────

/// The folder above as a button (also a drop target), and the title. A click on the title
/// types a path.
pub(super) fn title(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let (above, name) = title_lines(app.cwd());
    let line = div().h(px(21.)).flex().min_w_0().text_color(t.fg_subtle);
    let line = match (above, app.cwd().parent().filter(|_| !app.in_tag_view())) {
        (Some(text), Some(parent)) => {
            let strong = t.fg_strong;
            let button = crate::file_view::as_drop_target(app, div().id("folder-above"), parent.to_path_buf(), cx);
            line.child(
                button
                    .min_w_0()
                    .truncate()
                    .cursor_pointer()
                    .hover(move |s| s.text_color(strong))
                    .child(SharedString::from(text))
                    .on_click(cx.listener(|app, _, window, cx| {
                        app.focus_list(window);
                        app.go_parent(cx)
                    })),
            )
        }
        (text, _) => line.children(text),
    };
    div()
        .flex_1()
        .min_w_0()
        .child(line)
        .child(
            div().mt(px(2.)).flex().child(
                ui::title(name, cx)
                    .id("folder-title")
                    .min_w_0()
                    .truncate()
                    .on_click(cx.listener(|app, _, window, cx| start_edit(app, window, cx))),
            ),
        )
        .into_any_element()
}

/// The path being typed, in place of the whole header.
pub(super) fn field(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let input = keep_focus(
        div()
            .id("path-edit")
            .w_full()
            .flex()
            .pb(px(8.))
            .border_b_1()
            .border_color(t.line_strong)
            .font_family(t.font_mono.clone())
            .text_size(px(18.))
            .line_height(px(26.))
            .text_color(t.fg_strong),
    )
    .child(app.toolbar.path.input.clone());
    div()
        .relative()
        .flex_1()
        .min_w_0()
        .child(input)
        .when_some(popup(app, &t, cx), |d, popup| d.child(deferred(popup)))
        .into_any_element()
}

/// The invalid-path message or the completions, and the keys, under the field.
fn popup(app: &FmApp, t: &Theme, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let st = &app.toolbar.path;
    if !st.editing || !st.popup_visible() {
        return None;
    }
    let row = || div().min_h(px(36.)).px(px(12.)).py(px(6.)).flex().items_center().gap(px(12.)).rounded(t.radius_row);
    let mut panel = keep_focus(
        div()
            .absolute()
            .top(px(POPUP_TOP))
            .left(px(-12.))
            .right_0()
            .p(px(6.))
            .bg(t.surface)
            .border_1()
            .border_color(gpui::transparent_black())
            .rounded(t.radius_control)
            .text_color(t.fg)
            .occlude(),
    )
    // GPUI paints a border over the children, so the lit edge would lie under the panel's own:
    // the visible border is a child too.
    .child(
        div()
            .absolute()
            .top(px(-1.))
            .bottom(px(-1.))
            .left(px(-1.))
            .right(px(-1.))
            .border_1()
            .border_color(t.frame)
            .rounded(t.radius_control),
    );

    if let Some(error) = &st.error {
        panel = panel.child(row().child(div().min_w_0().truncate().child(error.clone())));
    } else {
        let typed_chars = st.typed_segment.chars().count();
        let lit = st.lit();
        for (ix, item) in st.candidates.iter().enumerate() {
            let is_lit = lit == Some(ix);
            // What is typed of the name (whatever its case) is underlined.
            let split = item.name.char_indices().nth(typed_chars).map(|(i, _)| i).unwrap_or(item.name.len());
            let (typed, rest) = item.name.split_at(split);
            let count = st.counts.get(&item.name).filter(|_| item.is_dir).map(|n| match n {
                1 => "1 item".to_string(),
                n => format!("{} items", fs_model::format_count(*n)),
            });
            let (hover_bg, strong) = (t.line, t.fg_strong);
            panel = panel.child(
                row()
                    .id(("path-candidate", ix))
                    .cursor_pointer()
                    .when(is_lit, |d| d.bg(hover_bg).text_color(strong))
                    .hover(move |s| s.bg(hover_bg).text_color(strong))
                    .child(
                        icon(fs_model::FileType::from_name(&item.name, item.is_dir).icon(), 18.)
                            .text_color(if is_lit { strong } else { t.fg_muted }),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .font_family(t.font_mono.clone())
                            .text_size(px(13.))
                            .line_height(px(20.))
                            // Where there is no room for all of it, the name stays.
                            .child(div().min_w_0().truncate().text_color(t.fg_subtle).child(st.typed_dir.clone()))
                            .child(
                                div()
                                    .flex_none()
                                    .text_color(strong)
                                    .underline()
                                    .text_decoration_color(strong)
                                    .child(typed.to_string()),
                            )
                            .child(div().flex_none().child(rest.to_string())),
                    )
                    .children(count.map(|count| ui::small(count, cx).flex_none().whitespace_nowrap()))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |app, _, window, cx| {
                            window.prevent_default();
                            accept(app, ix, window, cx);
                        }),
                    ),
            );
        }
    }

    let keys = div().flex().gap(px(18.)).px(px(10.)).pt(px(8.)).pb(px(4.));
    let keys = keys.when(st.error.is_none(), |d| {
        d.child(ui::key_hint("Tab", "Complete", 6., cx)).child(ui::key_hint("Enter", "Go", 6., cx))
    });
    let esc = ui::key_hint("Esc", "Stay here", 6., cx).id("path-esc").cursor_pointer().on_mouse_down(
        MouseButton::Left,
        cx.listener(|app, _, window, cx| {
            window.prevent_default();
            leave_edit(app, cx);
            app.focus_list(window);
        }),
    );
    let panel = panel.child(keys.child(esc)).child(ui::lit_edge(10., cx));

    Some(
        panel
            .with_animation(
                ("path-popup", st.epoch),
                Animation::new(Duration::from_millis(theme::DUR_FAST)).with_easing(theme::ease_standard),
                |el, delta| el.opacity(delta).top(px(POPUP_TOP + POPUP_RISE * (1. - delta))),
            )
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn items(names: &[&str]) -> Vec<DirItem> {
        names.iter().map(|name| DirItem { name: name.to_string(), is_dir: true }).collect()
    }

    #[test]
    fn typed_name_stands_for_a_candidate() {
        let found = items(&["Docs", "docs", "docs-old"]);
        assert_eq!(implied(&found, "do"), Some(0));
        assert_eq!(implied(&found, "docs"), Some(1));
        // `~/nix-new/`: the folder itself is meant, not the first thing in it.
        assert_eq!(implied(&found, ""), None);
        assert_eq!(implied(&[], "do"), None);
    }

    #[test]
    fn header_lines() {
        let home = fs_model::home_dir();
        let lines = |path: PathBuf| title_lines(&path);
        assert_eq!(lines(home.join("a")), (Some("~/".into()), "a".into()));
        assert_eq!(lines(home.join("a/b")), (Some("~/a/".into()), "b".into()));
        assert_eq!(lines("/usr".into()), (Some("/".into()), "usr".into()));
        assert_eq!(lines("/run/media/me/KINGSTON".into()), (Some("/run/media/me/".into()), "KINGSTON".into()));
        assert_eq!(lines("/".into()), (None, "/".into()));
        assert_eq!(lines(fs_model::trash_dir()).1, "Trash");
        assert_eq!(lines(fs_model::tag_location("red")), (Some("Tag".into()), "Coral".into()));
    }

    #[test]
    fn common_prefix_ignores_case() {
        assert_eq!(common_prefix(["Panels", "packages"].into_iter()), "Pa");
        assert_eq!(common_prefix(std::iter::empty()), "");
    }
}
