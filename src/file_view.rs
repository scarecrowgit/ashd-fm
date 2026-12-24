//! The main column below the header: selection bar, list view, grid view, what stands there
//! when there are no rows (loading, empty, errors), inline rename and drag & drop.
//!
//! OWNER: file-view agent.
//!
//! - `states.rs` — loading line and the empty / error blocks
//! - `rename.rs` — inline rename
//! - `dnd.rs`    — drag payload, ghost chip, drop targets, spring-open

pub mod dnd;
mod marquee;
mod rename;
mod states;

use std::{cell::Cell, collections::HashMap, ops::Range, path::PathBuf, rc::Rc, sync::Arc};

use gpui::{
    AnyElement, App, ClickEvent, Context, Div, DragMoveEvent, Entity, Focusable, FontWeight, HighlightStyle, Hsla, MouseButton, SharedString,
    MouseDownEvent, ObjectFit, Pixels, Point, ScrollStrategy, Stateful, StyledText, Subscription,
    UniformListScrollHandle, Window, canvas, div, img, prelude::*, px, uniform_list,
};

use crate::{
    actions::{self, Rename},
    app::{FmApp, LoadState, ViewMode},
    fs_model::{self, Entry, FileType, SortKey},
    icons::{Icon, icon},
    overlays::{self, MenuTarget},
    text_input::TextInput,
    theme::{self, Theme, theme},
    ui::{self, ButtonKind},
};

use dnd::{DragGhost, DragPayload, DropState};
use rename::RenameState;

// ── metrics ───────────────────────────────────────────────────────────────────
/// Left and right padding of rows and of everything in line with them.
const PAD_L: f32 = 24.;
const PAD_R: f32 = 20.;
/// List columns between `PAD_L` and `PAD_R`: icon | name | git | size | changed.
const COL_ICON: f32 = 20.;
const COL_GIT: f32 = 16.;
const COL_SIZE: f32 = 64.;
const COL_CHANGED: f32 = 76.;
const COL_GAP: f32 = 12.;
/// In a list narrower than this the names need the room of the Changed column (the details
/// pane beside it says when the file under the cursor changed).
const CHANGED_MIN_W: f32 = 400.;
/// header: with a folder after it, a name stays whole up to this share of its column.
const NAME_MAX: f32 = 0.8;
const SELECTION_BAR_H: f32 = 44.;

const GRID_MIN_TILE: f32 = 116.;
pub(super) const GRID_GAP: f32 = 6.;
pub(super) const GRID_PAD: f32 = 18.;
pub(super) const GRID_TOP: f32 = 0.;
/// Blank rows after the last entry, so a full folder still has empty area to
/// right-click (new folder/file, paste) or drop onto. They are list items rather
/// than padding: padding would also keep the cursor that far from the bottom edge
/// while scrolling, so the gap would show everywhere instead of only at the end.
const LIST_TAIL_ROWS: usize = 2;
const GRID_TAIL_ROWS: usize = 1;
const PICTURE_H: f32 = 52.;
/// padding + picture + gap + name + padding
pub(super) const TILE_H: f32 = 18. + PICTURE_H + 10. + 21. + 12.;
/// Images above this size get an icon instead of a decoded thumbnail.
const THUMB_MAX_BYTES: u64 = 20 * 1024 * 1024;

pub struct FileViewState {
    /// Number of columns the grid view laid out last frame. The shell uses it for ↑/↓ in
    /// grid mode — keep it up to date when rendering the grid.
    pub grid_columns: usize,
    grid_scroll: UniformListScrollHandle,
    /// (tab, folder, cursor, columns) the grid was last scrolled for.
    grid_seen: Option<(u64, PathBuf, usize, usize)>,
    /// Width of the file area as measured during the last paint (0 before the first one).
    width: Rc<Cell<f32>>,
    rename_input: Entity<TextInput>,
    rename: Option<RenameState>,
    /// The entry of the last plain click: what a double click opens.
    clicked: Option<PathBuf>,
    drop: DropState,
    marquee: marquee::MarqueeState,
    _subscriptions: Vec<Subscription>,
}

impl FileViewState {
    pub fn new(window: &mut Window, cx: &mut Context<FmApp>) -> Self {
        let rename_input = cx.new(|cx| TextInput::new("", cx));
        let subscriptions = vec![
            cx.subscribe_in(&rename_input, window, rename::on_input_event),
            cx.on_blur(&rename_input.focus_handle(cx), window, rename::on_blur),
        ];
        FileViewState {
            grid_columns: 5,
            grid_scroll: UniformListScrollHandle::new(),
            grid_seen: None,
            width: Rc::new(Cell::new(0.)),
            rename_input,
            rename: None,
            clicked: None,
            drop: DropState::default(),
            marquee: marquee::MarqueeState::default(),
            _subscriptions: subscriptions,
        }
    }
}

/// Start an inline rename of `path` in the active tab (used after "New file"/"New folder").
/// No `Window` here on purpose: it is called from an async completion; take focus on the
/// next render.
pub fn request_rename(app: &mut FmApp, path: PathBuf, cx: &mut Context<FmApp>) {
    rename::request(app, path, cx);
}

/// `r` / `F2` — rename the cursor row.
pub fn act_rename(app: &mut FmApp, _: &Rename, window: &mut Window, cx: &mut Context<FmApp>) {
    rename::start_on_cursor(app, window, cx);
}

/// `esc` cascade: cancel an inline rename or a drag. Return true if something was cancelled.
pub fn cancel(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> bool {
    if marquee::cancel(app, cx) {
        return true;
    }
    if cx.has_active_drag() {
        cx.stop_active_drag(window);
        app.files.drop.set(None);
        cx.notify();
        return true;
    }
    if rename::discard(app, cx) {
        app.focus_list(window);
        return true;
    }
    false
}

// ── per-frame context ─────────────────────────────────────────────────────────

/// Everything rows and tiles need that is the same for the whole frame.
struct Frame {
    t: Theme,
    /// The multi-selection as a drag payload (shared by every selected row).
    selection: Option<Arc<Vec<PathBuf>>>,
    /// A folder is in the multi-selection.
    selected_folders: bool,
    /// Folder under an active drag.
    drop_target: Option<PathBuf>,
    drop_generation: usize,
    drop_name: dnd::DropName,
    renaming: Option<PathBuf>,
    /// Tag names per tagged path (built once per frame, see `sidebar::tag_map`).
    tags: HashMap<PathBuf, Vec<SharedString>>,
    /// The tab shows a tag view: rows also show where each item lives.
    tag_view: bool,
    /// header: the rows are results of a search inside this folder; they show the folder they
    /// are in, from here, and how old they are.
    search_root: Option<PathBuf>,
    /// header: what is filtered by or searched for, lower case. Underlined in the names.
    needle: String,
}

impl Frame {
    fn new(app: &FmApp, cx: &App) -> Self {
        let tab = app.tab();
        Frame {
            t: theme(cx).clone(),
            selection: (!tab.selected.is_empty()).then(|| Arc::new(tab.targets())),
            selected_folders: tab.selected_files_size().is_none(),
            drop_target: app.files.drop.target.clone().filter(|_| cx.has_active_drag()),
            drop_generation: app.files.drop.generation,
            drop_name: app.files.drop.name.clone(),
            renaming: app.files.rename.as_ref().map(|r| r.path.clone()),
            tags: crate::sidebar::tag_map(app),
            tag_view: app.in_tag_view(),
            search_root: tab.has_results().then(|| tab.path.clone()),
            needle: match &tab.search {
                Some(search) => search.answered().unwrap_or_default().to_lowercase(),
                None => tab.filter.to_lowercase(),
            },
        }
    }
}

/// How one entry is drawn this frame.
struct Look {
    cursor: bool,
    selected: bool,
    cut: bool,
    renaming: bool,
    drop_target: bool,
    opacity: f32,
}

impl Look {
    fn of(app: &FmApp, row: usize, entry: &Entry, f: &Frame) -> Self {
        let tab = app.tab();
        let cut = app.ops.is_cut(&entry.path);
        let renaming = f.renaming.as_deref() == Some(entry.path.as_path());
        Look {
            cursor: row == tab.cursor,
            selected: tab.is_selected(&entry.path),
            cut,
            renaming,
            drop_target: f.drop_target.as_deref() == Some(entry.path.as_path()),
            opacity: match (renaming, cut, entry.hidden) {
                (true, ..) => 1.,
                (_, true, _) => 0.5,
                (_, _, true) => 0.55,
                _ => 1.,
            },
        }
    }
}

/// A small dot for each tag on an entry (nothing when untagged).
fn tag_dots(f: &Frame, entry: &Entry) -> Option<Div> {
    let names = f.tags.get(&entry.path).filter(|n| !n.is_empty())?;
    Some(div().flex_none().flex().items_center().gap(px(10.)).children(
        names.iter().map(|name| div().size(px(6.)).flex_none().rounded_full().bg(crate::sidebar::tag_color(name, &f.t))),
    ))
}

/// Folder an entry of a tag view lives in (`~/src/dots`).
fn parent_label(entry: &Entry) -> String {
    entry.path.parent().map(fs_model::display_path).unwrap_or_default()
}

fn entry_icon(entry: &Entry) -> Icon {
    if entry.is_symlink { Icon::Link } else { entry.file_type.icon() }
}

// ── mouse ─────────────────────────────────────────────────────────────────────

/// The row `path` is on now (rows can move between the render and the event).
fn current_row(app: &FmApp, row: usize, path: &PathBuf) -> Option<usize> {
    let tab = app.tab();
    if tab.entry_at(row).is_some_and(|e| e.path == *path) { Some(row) } else { tab.row_of(path) }
}

fn is_renaming(app: &FmApp, path: &PathBuf) -> bool {
    app.files.rename.as_ref().is_some_and(|r| r.path == *path)
}

fn on_entry_click(app: &mut FmApp, row: usize, path: &PathBuf, ev: &ClickEvent, window: &mut Window, cx: &mut Context<FmApp>) {
    cx.stop_propagation();
    if is_renaming(app, path) {
        return; // the click belongs to the text field
    }
    app.focus_list(window);
    if std::mem::take(&mut app.files.marquee.suppress_click) {
        return; // this mouse-up ended a rubber band
    }
    // The first click can close the selection bar, and the rows move up under the pointer: the
    // second one then lands on another row, but the user means the first.
    let modifiers = ev.modifiers();
    let plain = !(modifiers.shift || modifiers.control || modifiers.platform);
    if plain
        && ev.click_count() >= 2
        && let Some(first) = app.files.clicked.take().and_then(|first| app.tab().row_of(&first))
    {
        app.set_cursor(first, cx);
        return app.open_cursor(cx);
    }
    let clicked = app.files.clicked.take();
    let Some(row) = current_row(app, row, path) else { return };
    let modifiers = ev.modifiers();
    if modifiers.shift {
        let anchor = app.tab().anchor.unwrap_or(app.tab().cursor);
        app.select_range(anchor, row, cx);
        app.set_cursor(row, cx);
        app.tab_mut().anchor = Some(anchor);
        app.tab_mut().select_clicked(clicked.as_deref(), row);
    } else if modifiers.control || modifiers.platform {
        app.toggle_selected(row, cx);
        app.set_cursor(row, cx);
        app.tab_mut().anchor = Some(row);
    } else {
        app.clear_selection(cx);
        app.set_cursor(row, cx);
        app.files.clicked = Some(path.clone());
    }
}

fn on_entry_context(app: &mut FmApp, row: usize, path: &PathBuf, position: Point<Pixels>, window: &mut Window, cx: &mut Context<FmApp>) {
    cx.stop_propagation();
    if is_renaming(app, path) {
        return;
    }
    app.focus_list(window);
    let Some(row) = current_row(app, row, path) else { return };
    if app.tab().is_selected(path) {
        overlays::open_context_menu(app, MenuTarget::Selection, position, window, cx);
    } else {
        app.clear_selection(cx);
        app.set_cursor(row, cx);
        overlays::open_context_menu(app, MenuTarget::Entry(path.clone()), position, window, cx);
    }
}

/// Click, context menu and (for folders) drop target — shared by rows and tiles.
fn wire(el: Stateful<Div>, row: usize, entry: &Entry, cx: &mut Context<FmApp>) -> Stateful<Div> {
    let path = entry.path.clone();
    let el = el
        .on_click(cx.listener({
            let path = path.clone();
            move |this, ev: &ClickEvent, window, cx| on_entry_click(this, row, &path, ev, window, cx)
        }))
        .on_mouse_down(
            MouseButton::Right,
            cx.listener({
                let path = path.clone();
                move |this, ev: &MouseDownEvent, window, cx| on_entry_context(this, row, &path, ev.position, window, cx)
            }),
        );
    if !entry.is_dir {
        return el;
    }
    el.on_drag_move(cx.listener({
        let path = path.clone();
        move |this, ev: &DragMoveEvent<DragPayload>, _, cx| {
            let inside = ev.bounds.contains(&ev.event.position);
            let droppable = inside && dnd::can_drop(&ev.drag(cx).paths, &path);
            dnd::hover(this, &path, inside, droppable, cx);
        }
    }))
    .on_drop(cx.listener(move |this, payload: &DragPayload, window, cx| {
        dnd::drop_into(this, payload, path.clone(), window, cx);
    }))
}

/// The part of a row/tile that starts a file drag (list: icon + name, grid: whole tile).
/// Presses elsewhere start a rubber-band selection instead.
fn drag_handle(el: Stateful<Div>, entry: &Entry, look: &Look, f: &Frame, cx: &mut Context<FmApp>) -> Stateful<Div> {
    if look.renaming {
        return el; // dragging inside the field selects text
    }
    let payload = DragPayload {
        paths: match &f.selection {
            Some(selection) if look.selected => selection.clone(),
            _ => Arc::new(vec![entry.path.clone()]),
        },
        folders: if look.selected { f.selected_folders } else { entry.is_dir },
        icon: entry_icon(entry),
        image: has_thumbnail(entry).then(|| entry.path.clone()),
        thumb: Default::default(),
    };
    let target = f.drop_name.clone();
    el.on_mouse_down(MouseButton::Left, cx.listener(|this, _, _, _| this.files.marquee.press_on_handle = true))
        .on_drag(payload, move |payload: &DragPayload, offset, window, cx| {
            dnd::load_thumbnail(payload, window.scale_factor(), cx);
            cx.new(|_| DragGhost::new(payload, target.clone(), offset))
        })
}

/// Make any element outside the file area a drop target for dragged files: dropping moves
/// (ctrl: copies, alt: links) them into `path`; hovering 600 ms springs the folder open.
/// Used by the folder above in the header and by sidebar places.
pub fn as_drop_target(app: &FmApp, el: Stateful<Div>, path: PathBuf, cx: &mut Context<FmApp>) -> Stateful<Div> {
    let t = theme(cx).clone();
    let is_target = app.files.drop.target.as_deref() == Some(path.as_path());
    let generation = app.files.drop.generation;
    el.relative()
        .when(is_target, |d| d.child(dnd::outline(&t, generation, 0.)))
        .on_drag_move(cx.listener({
            let path = path.clone();
            move |this, ev: &DragMoveEvent<DragPayload>, _, cx| {
                let inside = ev.bounds.contains(&ev.event.position);
                let droppable = inside && dnd::can_drop(&ev.drag(cx).paths, &path);
                dnd::hover(this, &path, inside, droppable, cx);
            }
        }))
        .on_drop(cx.listener(move |this, payload: &DragPayload, window, cx| {
            dnd::drop_into(this, payload, path.clone(), window, cx);
        }))
}

// ── list view ─────────────────────────────────────────────────────────────────

fn sort_label(app: &FmApp, text: &'static str, key: SortKey, cx: &mut Context<FmApp>) -> Stateful<Div> {
    let t = theme(cx);
    let (subtle, strong) = (t.fg_subtle, t.fg_strong);
    // By name from A to Z is how a folder looks; only another order is worth an arrow.
    let sorted = app.sort.key == key && (key != SortKey::Name || !app.sort.ascending);
    let chevron = if app.sort.ascending { Icon::ChevronUp } else { Icon::ChevronDown };
    div()
        .id(text)
        .flex()
        .items_center()
        .gap(px(4.))
        .cursor_pointer()
        .when(sorted, |d| d.child(icon(chevron, 10.).text_color(subtle)))
        .child(ui::label(text, cx).id("label").hover(move |s| s.text_color(strong)))
        .on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.focus_list(window);
            this.sort_by(key, cx);
        }))
}

/// The width is last frame's; 0 before the first one.
fn shows_changed(app: &FmApp) -> bool {
    let width = app.files.width.get();
    width == 0. || width >= CHANGED_MIN_W
}

/// Column names, on the same columns as the rows.
fn list_header(app: &FmApp, cx: &mut Context<FmApp>) -> Div {
    let right = |width: f32| div().w(px(width)).flex_none().flex().justify_end();
    div()
        .h(px(theme::LIST_HEADER_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(COL_GAP))
        .pl(px(PAD_L))
        .pr(px(PAD_R))
        .child(div().w(px(COL_ICON)).flex_none())
        .child(div().flex_1().min_w_0().flex().child(sort_label(app, "name", SortKey::Name, cx)))
        .child(right(COL_SIZE).child(sort_label(app, "size", SortKey::Size, cx)))
        .when(shows_changed(app), |d| {
            d.child(right(COL_CHANGED).child(sort_label(app, "changed", SortKey::Modified, cx)))
        })
}

/// header: the folder a result is in, from the folder that was searched (`docs/drafts`).
/// Nothing for what is in that folder itself.
fn folder_in(root: &std::path::Path, entry: &Entry) -> Option<String> {
    let folder = entry.path.parent()?.strip_prefix(root).ok()?;
    (!folder.as_os_str().is_empty()).then(|| folder.display().to_string())
}

/// header: the folder after a name. It is what gives way where there is no room for both
/// (see `NAME_MAX`).
fn folder_label(folder: String, cx: &App) -> Div {
    ui::small(folder, cx).min_w_0().flex_shrink().truncate()
}

/// The name, or `name → target` for symlinks with the arrow and target subtle. The part that
/// matches `needle` is underlined.
fn name_text(entry: &Entry, needle: &str, t: &Theme) -> AnyElement {
    let name = entry.name.clone();
    let line = gpui::UnderlineStyle { color: Some(t.fg_strong), thickness: px(1.), wavy: false };
    let hit = crate::toolbar::find_ignore_case(&name, needle).map(|(start, end)| {
        (start..end, HighlightStyle { color: Some(t.fg_strong), underline: Some(line), ..Default::default() })
    });
    match &entry.symlink_target {
        Some(target) if entry.is_symlink => {
            let text = format!("{name} → {}", target.display());
            let subtle = HighlightStyle {
                color: Some(t.fg_subtle),
                font_weight: Some(FontWeight::NORMAL),
                ..Default::default()
            };
            StyledText::new(text.clone()).with_highlights(hit.into_iter().chain([(name.len()..text.len(), subtle)])).into_any_element()
        }
        _ if hit.is_some() => StyledText::new(name).with_highlights(hit).into_any_element(),
        _ => name.into_any_element(),
    }
}

fn list_row(app: &FmApp, row: usize, entry: &Entry, f: &Frame, cx: &mut Context<FmApp>) -> AnyElement {
    let t = &f.t;
    let look = Look::of(app, row, entry, f);
    let lit = look.cursor || look.selected;
    // With several selected the cursor steps back: its row is marked, but the tick appears
    // only where the selection would hide it.
    let ticked = look.cursor && (f.selection.is_none() || look.selected);
    let hover_bg = t.surface;

    let name_cell = div().flex_1().min_w_0().flex().items_center().gap(px(10.));
    let name_cell = if look.renaming {
        name_cell.child(rename::field(app, cx).ml(px(-8.)))
    } else {
        name_cell
            .child(
                // Shrinks to the name, so the rest of the row is free for rubber-band selection.
                drag_handle(
                    div()
                        .id(("name", row))
                        .min_w_0()
                        .flex_shrink()
                        .truncate()
                        .when(entry.is_dir, |d| d.font_weight(FontWeight::MEDIUM))
                        .when(f.tag_view || f.search_root.is_some(), |d| d.flex_none().max_w(gpui::relative(NAME_MAX)))
                        .when(look.cut, |d| d.italic()),
                    entry,
                    &look,
                    f,
                    cx,
                )
                .child(name_text(entry, &f.needle, t)),
            )
            .when(f.tag_view, |d| d.child(folder_label(parent_label(entry), cx)))
            .when_some(f.search_root.as_ref().and_then(|root| folder_in(root, entry)), |d, folder| {
                d.child(folder_label(folder, cx))
            })
    };
    let name_cell = name_cell.when_some(tag_dots(f, entry), |d, dots| d.child(dots.ml(px(10.))));
    let git = app.git.status_for(&entry.path);
    let changed = match f.search_root {
        Some(_) => crate::toolbar::age(entry.modified),
        None => fs_model::format_changed(entry.modified),
    };

    let el = div()
        .id(("row", row))
        .relative()
        .h(px(theme::ROW_H))
        .w_full()
        .flex()
        .items_center()
        .gap(px(COL_GAP))
        .pl(px(PAD_L))
        .pr(px(PAD_R))
        .text_color(if lit { t.fg_strong } else { t.fg })
        .map(|d| match (look.selected, look.cursor) {
            (true, _) => d.bg(t.line),
            (_, true) => d.bg(t.surface_2),
            _ => d.hover(move |s| s.bg(hover_bg)),
        })
        .when(look.opacity < 1., |d| d.opacity(look.opacity))
        .child(
            div()
                .w(px(COL_ICON))
                .flex_none()
                .child(icon(entry_icon(entry), 18.).text_color(if lit { t.fg_strong } else { t.fg_muted })),
        )
        .child(name_cell)
        .child(div().w(px(COL_GIT)).flex_none().when_some(git, |d, status| {
            d.child(
                ui::num(status.letter(), cx)
                    .id(("git", row))
                    .text_color(status.color(t))
                    .tooltip(move |_, cx| cx.new(|_| ui::TextTip(status.word().into())).into()),
            )
        }))
        .child(
            div()
                .w(px(COL_SIZE))
                .flex_none()
                .flex()
                .justify_end()
                .child(ui::num(entry.list_size(), cx).flex_none().whitespace_nowrap()),
        )
        .when(shows_changed(app), |d| {
            d.child(
                div()
                    .w(px(COL_CHANGED))
                    .flex_none()
                    .flex()
                    .justify_end()
                    .child(ui::small(changed, cx).flex_none().whitespace_nowrap()),
            )
        })
        .when(ticked, |d| d.child(ui::tick(cx)))
        .when(look.renaming, |d| d.children(rename::row_note(app, PAD_L + COL_ICON + COL_GAP, cx)))
        .when(look.drop_target, |d| d.child(dnd::outline(t, f.drop_generation, 0.)));
    wire(el, row, entry, cx).into_any_element()
}

fn list_body(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    uniform_list(
        "file-list",
        app.tab().visible.len() + LIST_TAIL_ROWS,
        cx.processor(|this, range: Range<usize>, _window, cx| {
            let frame = Frame::new(this, cx);
            range
                .map(|row| match this.tab().entry_at(row) {
                    Some(entry) => list_row(this, row, entry, &frame, cx),
                    None => div().h(px(theme::ROW_H)).into_any_element(),
                })
                .collect::<Vec<_>>()
        }),
    )
    .track_scroll(app.tab().scroll.clone())
    .size_full()
    .into_any_element()
}

// ── grid view ─────────────────────────────────────────────────────────────────

/// Auto-fill with a 116px minimum: as many columns as fit in `width`.
fn grid_columns_for(width: f32) -> usize {
    (((width - 2. * GRID_PAD + GRID_GAP) / (GRID_MIN_TILE + GRID_GAP)).floor() as usize).max(1)
}

/// Grid tiles (and file drags) show this entry's picture rather than its type icon.
fn has_thumbnail(entry: &Entry) -> bool {
    entry.file_type == FileType::Image && !entry.is_dir && entry.size > 0 && entry.size <= THUMB_MAX_BYTES
}

fn picture(row: usize, entry: &Entry, color: Hsla, t: &Theme) -> Div {
    let (ic, line) = (entry_icon(entry), t.line);
    let frame = div().w(px(72.)).h(px(PICTURE_H)).flex_none().flex().items_center().justify_center();
    if !has_thumbnail(entry) {
        return frame.child(icon(ic, 36.).text_color(color));
    }
    frame.child(
        img(entry.path.clone())
            .id(("thumb", row))
            .w(px(72.))
            .h(px(44.))
            .rounded(px(4.))
            .flex()
            .items_center()
            .justify_center()
            // Whole, so that the corners seen are the picture's own.
            .object_fit(ObjectFit::Contain)
            .with_loading(move || {
                states::pulse(div().size_full().rounded(px(4.)).bg(line), "thumb-loading", 0).into_any_element()
            })
            .with_fallback(move || icon(ic, 36.).text_color(color).into_any_element()),
    )
}

fn grid_tile(app: &FmApp, row: usize, entry: &Entry, f: &Frame, cx: &mut Context<FmApp>) -> AnyElement {
    let t = &f.t;
    let look = Look::of(app, row, entry, f);
    let lit = look.cursor || look.selected;
    let hover_bg = t.surface;

    let el = div()
        .id(("tile", row))
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(TILE_H))
        .pt(px(18.))
        .px(px(8.))
        .flex()
        .flex_col()
        .items_center()
        .gap(px(10.))
        .rounded(t.radius_row)
        .text_color(if lit { t.fg_strong } else { t.fg })
        .map(|d| match (look.selected, look.cursor) {
            (true, _) => d.bg(t.line),
            // With several selected, the cursor must not look like one of them.
            (_, true) => d.bg(if f.selection.is_some() { t.surface_2 } else { t.line }),
            _ => d.hover(move |s| s.bg(hover_bg)),
        })
        .when(look.opacity < 1., |d| d.opacity(look.opacity))
        .child(picture(row, entry, if lit { t.fg_strong } else { t.fg_muted }, t));
    let el = if look.renaming {
        let columns = app.files.grid_columns.max(1);
        // The field is 7px higher than the name.
        el.child(div().w_full().my(px(-3.5)).flex().child(rename::field(app, cx)))
            .children(rename::tile_note(app, TILE_H + 4., row % columns >= columns.div_ceil(2), cx))
    } else {
        el.child(
            // Not `text_center()`: with it a long name loses both ends instead of its tail.
            div()
                .w_full()
                .flex()
                .flex_none()
                .justify_center()
                .child(div().min_w_0().truncate().when(look.cut, |d| d.italic()).child(entry.name.clone())),
        )
    };
    let el = el.when(look.drop_target, |d| d.child(dnd::outline(t, f.drop_generation, 8.)));
    let el = drag_handle(el, entry, &look, f, cx);
    wire(el, row, entry, cx).into_any_element()
}

fn grid_body(app: &mut FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let columns = app.files.grid_columns.max(1);
    let tab = app.tab();
    let count = tab.visible.len();
    let seen = (tab.id, tab.path.clone(), tab.cursor, columns);
    if app.files.grid_seen.as_ref() != Some(&seen) {
        app.files.grid_scroll.scroll_to_item(seen.2 / columns, ScrollStrategy::Top);
        app.files.grid_seen = Some(seen);
    }
    uniform_list(
        "file-grid",
        count.div_ceil(columns) + GRID_TAIL_ROWS,
        cx.processor(move |this, range: Range<usize>, _window, cx| {
            let frame = Frame::new(this, cx);
            range
                .map(|grid_row| {
                    let first = grid_row * columns;
                    div().h(px(TILE_H + GRID_GAP)).w_full().px(px(GRID_PAD)).flex().items_start().gap(px(GRID_GAP)).children(
                        (first..first + columns).map(|row| match this.tab().entry_at(row) {
                            Some(entry) => grid_tile(this, row, entry, &frame, cx),
                            // Same padding as a tile, or flex would hand the real tiles the difference.
                            None => div().flex_1().min_w_0().px(px(8.)).into_any_element(),
                        }),
                    )
                })
                .collect::<Vec<_>>()
        }),
    )
    .track_scroll(app.files.grid_scroll.clone())
    .size_full()
    .pt(px(GRID_TOP))
    .into_any_element()
}

// ── selection bar ─────────────────────────────────────────────────────────────

/// Between the header and the column names while several are selected.
fn selection_bar(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let tab = app.tab();
    let size = tab.selected_files_size().map(fs_model::format_size).unwrap_or_default();
    let act = |id: &'static str, text: &'static str, f: fn(&mut FmApp, &mut Window, &mut Context<FmApp>), cx: &mut Context<FmApp>| {
        ui::button_small(id, text, ButtonKind::Secondary, cx).on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.focus_list(window);
            f(this, window, cx);
        }))
    };
    div()
        .id("selection-bar")
        .h(px(SELECTION_BAR_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.))
        .pl(px(PAD_L))
        .pr(px(PAD_R))
        .border_t_1()
        .border_b_1()
        .border_color(t.line)
        // A click beside the buttons is not a click on empty space.
        .on_click(|_, _, cx| cx.stop_propagation())
        .child(
            div()
                .flex_none()
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.fg_strong)
                .child(format!("{} selected", tab.selected.len())),
        )
        .child(ui::small(size, cx).flex_1().min_w_0().truncate())
        .child(act("selection-copy", "Copy", |_, window, cx| window.dispatch_action(Box::new(actions::Copy), cx), cx))
        .when(overlays::can_compress(app), |d| {
            let compress = |this: &mut FmApp, _: &mut Window, cx: &mut Context<FmApp>| {
                overlays::compress(this, this.tab().targets(), cx)
            };
            d.child(act("selection-compress", "Compress", compress, cx))
        })
        .child(act("selection-trash", "Trash", |_, window, cx| window.dispatch_action(Box::new(actions::Trash), cx), cx))
        .into_any_element()
}

// ── root ──────────────────────────────────────────────────────────────────────

enum Body {
    Loading,
    Error,
    Empty,
    NoMatches,
    List,
    Grid,
}

/// Records the width of the file area while painting; re-renders when it changed so the
/// grid can recompute its column count.
fn measure_width(app: &FmApp, cx: &mut Context<FmApp>) -> impl IntoElement {
    let (width, this) = (app.files.width.clone(), cx.weak_entity());
    canvas(
        move |bounds, window, _| {
            let measured = f32::from(bounds.size.width);
            if (measured - width.get()).abs() > 0.5 {
                width.set(measured);
                window.on_next_frame(move |_, cx| {
                    this.update(cx, |_, cx| cx.notify()).ok();
                });
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .size_full()
}

pub fn render(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> AnyElement {
    rename::sync(app, window, cx);

    // Columns come from last frame's measured width; before the first paint, estimate.
    let width = match app.files.width.get() {
        w if w > 0. => w,
        _ => {
            let columns = app.columns(window);
            f32::from(window.viewport_size().width) - columns.sidebar.unwrap_or(0.) - columns.pane.unwrap_or(0.)
        }
    };
    app.files.grid_columns = grid_columns_for(width);

    let tab = app.tab();
    let body = match &tab.load {
        LoadState::Error(_) => Body::Error,
        LoadState::Loading if tab.entries.is_empty() => Body::Loading,
        _ if !tab.visible.is_empty() => match app.shown_view() {
            ViewMode::List => Body::List,
            ViewMode::Grid => Body::Grid,
        },
        _ if !tab.filter.is_empty() && !tab.entries.is_empty() => Body::NoMatches,
        _ if tab.has_results() => Body::NoMatches,
        _ => Body::Empty,
    };
    if !matches!(body, Body::Grid) {
        app.files.grid_seen = None;
    }
    let show_header = matches!(body, Body::List);
    // A tag view has no folder to create in, paste into or drop onto; among the results of a
    // search it would not be clear which one is meant.
    let browsable = !matches!(body, Body::Error | Body::Loading) && !app.lists_many_folders();
    // Not under a rubber band: the bar would push the rows away from it.
    let show_selection_bar =
        !app.tab().selected.is_empty() && matches!(body, Body::List | Body::Grid) && !marquee::is_active(app);

    let body = match body {
        Body::Loading => states::loading(app, cx),
        Body::Error => match app.tab().load.clone() {
            LoadState::Error(err) => states::error(app, &err, cx),
            _ => states::empty(app, cx),
        },
        Body::Empty => states::empty(app, cx),
        Body::NoMatches => states::no_matches(app, cx),
        Body::List => list_body(app, cx),
        Body::Grid => grid_body(app, cx),
    };

    div()
        .id("file-area")
        .relative()
        .flex_1()
        .min_h_0()
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(measure_width(app, cx))
        .child(marquee::tracker(app, cx))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                this.focus_list(window);
                let extend = ev.modifiers.control || ev.modifiers.shift || ev.modifiers.platform;
                marquee::on_mouse_down(this, ev.position, extend);
                cx.notify();
            }),
        )
        // Empty space: click clears the selection, right-click opens the folder menu,
        // a drop lands in the current folder (after a spring-open).
        .on_click(cx.listener(|this, _, window, cx| {
            this.focus_list(window);
            if !std::mem::take(&mut this.files.marquee.suppress_click) {
                this.clear_selection(cx);
            }
        }))
        .when(browsable, |d| {
            d.on_mouse_down(
                MouseButton::Right,
                cx.listener(|this, ev: &MouseDownEvent, window, cx| {
                    this.focus_list(window);
                    overlays::open_context_menu(this, MenuTarget::Empty, ev.position, window, cx);
                }),
            )
            .on_drop(cx.listener(|this, payload: &DragPayload, window, cx| {
                let dest = this.cwd().to_path_buf();
                dnd::drop_into(this, payload, dest, window, cx);
            }))
        })
        .when(show_selection_bar, |d| d.child(selection_bar(app, cx)))
        .when(show_header, |d| d.child(list_header(app, cx)))
        .child(div().flex_1().min_h_0().child(body))
        .children(marquee::overlay(app, window, cx))
        .into_any_element()
}
