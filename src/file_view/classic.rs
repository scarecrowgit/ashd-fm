//! The classic design of the file area: rows with permissions and a git column, tiles with a
//! picture well, a bar over the files while several are selected, and the centred notes that
//! stand where there are no files.

use std::{ops::Range, rc::Rc};

use gpui::{
    AnyElement, Context, Div, FontWeight, HighlightStyle, MouseButton, MouseDownEvent, ObjectFit, ScrollStrategy,
    SharedString, Stateful, StyledText, UniformListScrollHandle, Window, div, img, prelude::*, px, transparent_black,
    uniform_list,
};

use super::{
    Frame, GRID_TAIL_ROWS, LIST_TAIL_ROWS, Look, dnd, drag_handle,
    dnd::{Spot, Target},
    entry_icon, has_thumbnail, marquee, measure_width, parent_label, rename, states, wire,
};
use crate::{
    actions,
    app::{FmApp, LoadState, ViewMode},
    classic::{self, ButtonKind, button, display_name, format_size, git_color, icon_button_sized, keycap, label, shadow_overlay, size_label},
    fs_model::{self, DirError, Entry, SortKey},
    icons::{Icon, icon},
    overlays::{self, MenuTarget},
    theme::{Theme, theme},
    ui::alpha,
};

const GRID_MIN_TILE: f32 = 160.;
pub(super) const GRID_GAP: f32 = 10.;
pub(super) const GRID_PAD: f32 = 14.;
/// The padding of the list counts twice above the first row.
pub(super) const GRID_TOP: f32 = 2. * GRID_PAD;
const THUMB_H: f32 = 74.;
const TILE_NAME_H: f32 = 16.;
const TILE_SIZE_H: f32 = 14.;
/// border + padding + thumbnail + gap + name + gap + size + padding + border
pub(super) const TILE_H: f32 = 1. + 8. + THUMB_H + 8. + TILE_NAME_H + 8. + TILE_SIZE_H + 8. + 1.;

/// What the file area shows: the rows of the tab, or, while a search has put its results there,
/// the folder it looks in. The results are in the popup under the field (`toolbar/search`).
#[derive(Clone)]
enum Rows {
    Tab,
    /// The rows of the held folder and its cursor.
    Behind(Rc<(Vec<usize>, usize)>),
}

impl Rows {
    fn of(app: &FmApp) -> Self {
        match app.tab().held_rows(app.sort, app.show_hidden) {
            Some(rows) => Rows::Behind(Rc::new(rows)),
            None => Rows::Tab,
        }
    }

    fn len(&self, app: &FmApp) -> usize {
        match self {
            Rows::Tab => app.tab().visible.len(),
            Rows::Behind(rows) => rows.0.len(),
        }
    }

    fn cursor(&self, app: &FmApp) -> usize {
        match self {
            Rows::Tab => app.tab().cursor,
            Rows::Behind(rows) => rows.1,
        }
    }

    fn entry<'a>(&self, app: &'a FmApp, row: usize) -> Option<&'a Entry> {
        match self {
            Rows::Tab => app.tab().entry_at(row),
            Rows::Behind(rows) => app.tab().search.as_ref()?.held.as_ref()?.entries.get(*rows.0.get(row)?),
        }
    }

    fn scroll(&self, app: &FmApp) -> UniformListScrollHandle {
        let held = app.tab().search.as_ref().and_then(|search| search.held.as_ref());
        match (self, held) {
            (Rows::Behind(_), Some(held)) => held.scroll.clone(),
            _ => app.tab().scroll.clone(),
        }
    }

    fn look(&self, app: &FmApp, row: usize, entry: &Entry, f: &Frame) -> Look {
        let look = Look::of(app, row, entry, f);
        match self {
            Rows::Tab => look,
            Rows::Behind(rows) => Look { cursor: row == rows.1, selected: false, renaming: false, ..look },
        }
    }

    /// Rows behind the results only lead back: a press on them ends the search.
    fn wire(&self, el: Stateful<Div>, row: usize, entry: &Entry, cx: &mut Context<FmApp>) -> AnyElement {
        match self {
            Rows::Tab => wire(el, row, entry, cx).into_any_element(),
            Rows::Behind(_) => el.into_any_element(),
        }
    }
}

/// Up to three small coloured dots for the tags on an entry (nothing when untagged).
fn tag_dots(f: &Frame, entry: &Entry) -> Option<Div> {
    let names = f.tags.get(&entry.path).filter(|n| !n.is_empty())?;
    Some(div().flex_none().flex().items_center().gap(px(3.)).children(
        names.iter().take(3).map(|name| div().size(px(8.)).flex_none().rounded_full().bg(crate::sidebar::tag_color(name, &f.t))),
    ))
}

// ── list ─────────────────────────────────────────────────────────────────────

fn sort_label(app: &FmApp, text: &'static str, key: SortKey, cx: &mut Context<FmApp>) -> Stateful<Div> {
    let t = theme(cx);
    let active = app.sort.key == key;
    let chevron = if app.sort.ascending { Icon::ChevronUp } else { Icon::ChevronDown };
    div()
        .id(text)
        .flex()
        .items_center()
        .gap(px(6.))
        .cursor_pointer()
        .child(label(text, cx).when(active, |l| l.text_color(t.fg)))
        .when(active, |d| d.child(icon(chevron, 10.).text_color(t.accent)))
        .on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.focus_list(window);
            this.sort_by(key, cx);
        }))
}

/// Header and rows share this column layout: `22 | 1fr | 70 | 120 | 96 | 24`, gap 12.
/// The header's left padding includes the rows' 2px cursor border.
fn list_header(app: &FmApp, cx: &mut Context<FmApp>) -> Div {
    let line = theme(cx).line;
    div()
        .h(px(classic::LIST_HEADER_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(12.))
        .pl(px(16.))
        .pr(px(14.))
        .border_b_1()
        .border_color(line)
        .child(div().w(px(22.)).flex_none())
        .child(div().flex_1().min_w_0().flex().child(sort_label(app, "name", SortKey::Name, cx)))
        .child(div().w(px(70.)).flex_none().flex().justify_end().child(sort_label(app, "size", SortKey::Size, cx)))
        .child(div().w(px(120.)).flex_none().flex().child(sort_label(app, "modified", SortKey::Modified, cx)))
        .child(div().w(px(96.)).flex_none().child(label("perms", cx)))
        .child(div().w(px(24.)).flex_none().child(label("git", cx)))
}

/// `name/`, or `name → target` for symlinks with the arrow and target muted.
fn name_text(entry: &Entry, t: &Theme) -> AnyElement {
    let name = display_name(entry);
    match &entry.symlink_target {
        Some(target) if entry.is_symlink => {
            let text = format!("{name} → {}", target.display());
            let muted = HighlightStyle { color: Some(t.fg_muted), ..Default::default() };
            StyledText::new(text.clone()).with_highlights([(name.len()..text.len(), muted)]).into_any_element()
        }
        _ => name.into_any_element(),
    }
}

fn list_row(app: &FmApp, rows: &Rows, row: usize, entry: &Entry, f: &Frame, cx: &mut Context<FmApp>) -> AnyElement {
    let t = &f.t;
    let look = rows.look(app, row, entry, f);
    let highlighted = look.cursor || look.selected;
    let hover_bg = alpha(t.surface_2, 0.6);

    let name_cell = div().relative().flex_1().min_w_0().flex().items_center().gap(px(7.));
    let name_cell = if look.renaming {
        name_cell.child(rename::classic::field(app, 12., cx)).children(rename::classic::message(app, 29., cx))
    } else {
        name_cell.when(look.selected, |d| d.child(div().w(px(3.)).h(px(14.)).flex_none().bg(t.accent))).child(
            // Shrinks to the name, so the rest of the row is free for rubber-band selection.
            drag_handle(
                app,
                div().id(("name", row)).min_w_0().flex_shrink().truncate().when(look.cut, |d| d.italic()),
                entry,
                &look,
                f,
                cx,
            )
            .child(name_text(entry, t)),
        )
        .when_some(tag_dots(f, entry), |d, dots| d.child(dots))
        .when(f.tag_view, |d| {
            d.child(
                div()
                    .min_w_0()
                    .flex_shrink()
                    .truncate()
                    .text_size(px(11.))
                    .text_color(t.fg_muted)
                    .child(parent_label(entry)),
            )
        })
    };
    let meta = |width: f32| div().w(px(width)).flex_none().overflow_hidden().whitespace_nowrap().text_color(t.fg_muted);
    let git = app.git.status_for(&entry.path);

    let el = div()
        .id(("row", row))
        .relative()
        .h(px(classic::ROW_H))
        .w_full()
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(14.))
        .border_l_2()
        .border_color(if look.cursor { t.accent } else { transparent_black() })
        .font_family(t.font_mono.clone())
        .text_size(px(12.))
        .text_color(t.fg)
        .map(|d| if highlighted { d.bg(t.surface_2) } else { d.hover(move |s| s.bg(hover_bg)) })
        .when(look.opacity < 1., |d| d.opacity(look.opacity))
        .child(
            div()
                .w(px(22.))
                .flex_none()
                .flex()
                .child(icon(entry_icon(entry), 14.).text_color(if look.cursor { t.accent } else { t.fg_muted })),
        )
        .child(name_cell)
        .child(meta(70.).flex().justify_end().child(size_label(entry)))
        .child(meta(120.).child(fs_model::format_mtime(entry.modified)))
        .child(meta(96.).child(fs_model::format_perms(entry.mode)))
        .child(div().w(px(24.)).flex_none().when_some(git, |d, status| d.text_color(git_color(status, t)).child(status.letter())))
        .when(look.drop_target, |d| d.child(dnd::classic_outline(t, Spot::Row, app.files.drop.generation, 2., 0.)));
    rows.wire(el, row, entry, cx)
}

fn list_body(app: &FmApp, rows: Rows, cx: &mut Context<FmApp>) -> AnyElement {
    let scroll = rows.scroll(app);
    uniform_list(
        "file-list",
        rows.len(app) + LIST_TAIL_ROWS,
        cx.processor(move |this, range: Range<usize>, _window, cx| {
            let frame = Frame::new(this, cx);
            range
                .map(|row| match rows.entry(this, row) {
                    Some(entry) => list_row(this, &rows, row, entry, &frame, cx),
                    None => div().h(px(classic::ROW_H)).into_any_element(),
                })
                .collect::<Vec<_>>()
        }),
    )
    .track_scroll(scroll)
    .size_full()
    .into_any_element()
}

// ── grid ─────────────────────────────────────────────────────

/// Auto-fill with a 160px minimum: as many columns as fit in `width`.
pub(super) fn grid_columns_for(width: f32) -> usize {
    (((width - 2. * GRID_PAD + GRID_GAP) / (GRID_MIN_TILE + GRID_GAP)).floor() as usize).max(1)
}

fn thumbnail(row: usize, entry: &Entry, look: &Look, t: &Theme) -> Div {
    let (ic, color, line) = (entry_icon(entry), if look.cursor { t.accent } else { t.fg_muted }, t.line);
    let frame = div().h(px(THUMB_H)).w_full().flex_none().flex().items_center().justify_center().overflow_hidden().bg(t.bg);
    if !has_thumbnail(entry) {
        return frame.child(icon(ic, 26.).text_color(color));
    }
    frame.child(
        img(entry.path.clone())
            .id(("thumb", row))
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .object_fit(ObjectFit::Cover)
            .with_loading(move || states::pulse(div().size_full().bg(line), "thumb-loading", 0).into_any_element())
            .with_fallback(move || icon(ic, 26.).text_color(color).into_any_element()),
    )
}

fn grid_tile(app: &FmApp, rows: &Rows, row: usize, entry: &Entry, f: &Frame, cx: &mut Context<FmApp>) -> AnyElement {
    let t = &f.t;
    let look = rows.look(app, row, entry, f);
    let highlighted = look.cursor || look.selected;

    let el = div()
        .id(("tile", row))
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(TILE_H))
        .flex()
        .flex_col()
        .gap(px(8.))
        .p(px(8.))
        .border_1()
        .border_color(if highlighted { t.accent } else { t.line })
        .when(highlighted, |d| d.bg(t.surface_2))
        .when(look.opacity < 1., |d| d.opacity(look.opacity))
        .font_family(t.font_mono.clone())
        .child(thumbnail(row, entry, &look, t));
    let el = if look.renaming {
        el.child(
            div()
                .relative()
                .h(px(TILE_NAME_H + 8. + TILE_SIZE_H))
                .flex()
                .items_center()
                .child(rename::classic::field(app, 11., cx))
                .children(rename::classic::message(app, TILE_NAME_H + 8. + TILE_SIZE_H + 10., cx)),
        )
    } else {
        el.child(
            div()
                .h(px(TILE_NAME_H))
                .flex()
                .items_center()
                .gap(px(5.))
                .child(
                    div()
                        .min_w_0()
                        .flex_shrink()
                        .line_height(px(TILE_NAME_H))
                        .text_size(px(11.))
                        .text_color(t.fg)
                        .truncate()
                        .when(look.cut, |d| d.italic())
                        .child(display_name(entry)),
                )
                .when_some(tag_dots(f, entry), |d, dots| d.child(dots)),
        )
        .child(
            div()
                .h(px(TILE_SIZE_H))
                .line_height(px(TILE_SIZE_H))
                .text_size(px(10.))
                .text_color(t.fg_muted)
                .truncate()
                .child(if f.tag_view {
                    format!("{} · {}", size_label(entry), parent_label(entry))
                } else {
                    size_label(entry)
                }),
        )
    };
    let el = el.when(look.drop_target, |d| d.child(dnd::classic_outline(t, Spot::Row, app.files.drop.generation, 1., 1.)));
    let el = drag_handle(app, el, entry, &look, f, cx);
    rows.wire(el, row, entry, cx)
}

fn grid_body(app: &mut FmApp, rows: Rows, cx: &mut Context<FmApp>) -> AnyElement {
    let columns = app.files.grid_columns.max(1);
    let count = rows.len(app);
    let tab = app.tab();
    let seen = (tab.id, tab.path.clone(), rows.cursor(app), columns);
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
                        (first..first + columns).map(|row| match rows.entry(this, row) {
                            Some(entry) => grid_tile(this, &rows, row, entry, &frame, cx),
                            // Same padding + border as a tile, or flex would hand the real tiles the difference.
                            None => div().flex_1().min_w_0().p(px(8.)).border_1().border_color(gpui::transparent_black()).into_any_element(),
                        }),
                    )
                })
                .collect::<Vec<_>>()
        }),
    )
    .track_scroll(app.files.grid_scroll.clone())
    .size_full()
    .pt(px(GRID_PAD))
    .pb(px(GRID_PAD - GRID_GAP))
    .into_any_element()
}

// ── selection bar ───────────────────────────────────────────────────

fn selection_bar(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let tab = app.tab();
    let mono = |text: String| div().font_family(t.font_mono.clone()).text_size(px(12.)).flex_none().child(text);
    let action_button = |id: &'static str, ic: Icon, action: fn() -> Box<dyn gpui::Action>, cx: &mut Context<FmApp>| {
        icon_button_sized(id, ic, 32., 14., cx).on_click(cx.listener(move |this, _, window, cx| {
            this.focus_list(window);
            window.dispatch_action(action(), cx);
        }))
    };
    div()
        .id("selection-bar")
        .absolute()
        .left(px(12.))
        .right(px(12.))
        .bottom(px(12.))
        .h(px(40.))
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(12.))
        .bg(t.surface)
        .border_1()
        .border_color(t.accent)
        .shadow(shadow_overlay())
        .occlude()
        .child(mono(format!("{} selected", tab.selected.len())).text_color(t.accent))
        // A folder's size is not known, and a sum without it would be wrong.
        .children(tab.selected_files_size().map(|size| mono(format_size(size)).text_color(t.fg_muted)))
        .child(div().flex_1())
        .child(
            div()
                .flex()
                .items_center()
                .child(action_button("selection-copy", Icon::Copy, || Box::new(actions::Copy), cx))
                .child(action_button("selection-move", Icon::Move, || Box::new(actions::Cut), cx))
                .child(action_button("selection-trash", Icon::Trash, || Box::new(actions::Trash), cx)),
        )
        .child(button("selection-invert", "Invert", ButtonKind::Ghost, cx).on_click(cx.listener(
            |this, _, window, cx| {
                this.focus_list(window);
                window.dispatch_action(Box::new(actions::InvertSelection), cx);
            },
        )))
        .child(icon_button_sized("selection-clear", Icon::Close, 32., 14., cx).on_click(cx.listener(
            |this, _, window, cx| {
                this.focus_list(window);
                this.clear_selection(cx);
            },
        )))
        .into_any_element()
}

// ── when there are no files ──────────────────────────────────────────────────

/// Bar widths of the skeleton rows, repeated.
const SKELETON_WIDTHS: [f32; 7] = [140., 90., 180., 120., 160., 100., 130.];
const SKELETON_ROWS: usize = 14;

/// Loading: rows of a 13px square + a bar, aligned with the list's icon and name columns.
fn skeleton(cx: &mut Context<FmApp>) -> AnyElement {
    let line = theme(cx).line;
    div()
        .size_full()
        .overflow_hidden()
        .children((0..SKELETON_ROWS).map(|ix| {
            let row = div()
                .h(px(classic::ROW_H))
                .pl(px(16.))
                .flex()
                .items_center()
                .gap(px(12.))
                .child(div().w(px(22.)).flex_none().child(div().size(px(13.)).bg(line)))
                .child(div().h(px(7.)).w(px(SKELETON_WIDTHS[ix % SKELETON_WIDTHS.len()])).bg(line));
            states::pulse(row, ("skeleton", ix), ix)
        }))
        .into_any_element()
}

/// Centred icon · title · body · buttons block shared by every empty / error state.
fn block(ic: Icon, title: impl Into<SharedString>, body: AnyElement, buttons: Vec<AnyElement>, cx: &Context<FmApp>) -> AnyElement {
    let t = theme(cx);
    div()
        .size_full()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(12.))
        .p(px(24.))
        .overflow_hidden()
        .child(icon(ic, 22.).text_color(t.fg_muted))
        .child(
            div()
                .max_w(px(440.))
                .font_family(t.font_sans.clone())
                .text_size(px(14.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(t.fg)
                .text_center()
                .child(title.into()),
        )
        .child(
            div()
                .max_w(px(280.))
                .font_family(t.font_sans.clone())
                .text_size(px(12.5))
                .line_height(px(19.))
                .text_color(t.fg_muted)
                .text_center()
                .child(body),
        )
        .child(div().flex().gap(px(6.)).children(buttons))
        .into_any_element()
}

fn text(s: impl Into<SharedString>) -> AnyElement {
    div().child(s.into()).into_any_element()
}

/// Ready, nothing to show and no filter.
fn empty(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    if let Some(tag) = fs_model::tag_of(app.cwd()) {
        let body = "Tag items from their right-click menu, or drop files on the tag in the sidebar.";
        return block(Icon::Tag, format!("Nothing tagged {tag}"), text(body), Vec::new(), cx);
    }
    let hidden = app.tab().entries.len();
    if hidden == 0 && app.cwd() == fs_model::trash_dir() {
        // Nothing can be made here.
        let body = "Files you move here stay until you delete them for good.";
        return block(Icon::Trash, "Nothing here", text(body), Vec::new(), cx);
    }
    let body = if hidden > 0 {
        let noun = if hidden == 1 { "item" } else { "items" };
        format!("{hidden} hidden {noun} here. Press . to show hidden files.")
    } else {
        "Drop files here or create a new one.".to_string()
    };
    let buttons = vec![
        button("state-new-file", "New file", ButtonKind::Secondary, cx)
            .on_click(cx.listener(|this, _, window, cx| {
                this.focus_list(window);
                window.dispatch_action(Box::new(actions::NewFile), cx);
            }))
            .into_any_element(),
        button("state-new-folder", "New folder", ButtonKind::Ghost, cx)
            .on_click(cx.listener(|this, _, window, cx| {
                this.focus_list(window);
                window.dispatch_action(Box::new(actions::NewFolder), cx);
            }))
            .into_any_element(),
    ];
    block(Icon::Folder, "Nothing here", text(body), buttons, cx)
}

/// Ready, entries exist but the filter matches none of them.
fn no_matches(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let title = format!("No matches for “{}”", app.tab().filter);
    let body = div()
        .flex()
        .flex_col()
        .items_center()
        .gap(px(4.))
        .child("The filter searches this folder.")
        .child(div().flex().items_center().gap(px(6.)).child("Recursive search:").child(keycap("ctrl+/", cx)))
        .into_any_element();
    if app.in_tag_view() {
        return block(Icon::Search, title, text("The filter searches the items of this tag."), Vec::new(), cx);
    }
    let buttons = vec![
        button("state-search-recursive", "Search recursively", ButtonKind::Secondary, cx)
            .on_click(cx.listener(|this, _, window, cx| {
                this.focus_list(window);
                window.dispatch_action(Box::new(actions::RecursiveSearch), cx);
            }))
            .into_any_element(),
    ];
    block(Icon::Search, title, body, buttons, cx)
}

fn back_button(kind: ButtonKind, cx: &mut Context<FmApp>) -> AnyElement {
    button("state-back", "Back", kind, cx)
        .on_click(cx.listener(|this, _, window, cx| {
            this.focus_list(window);
            if this.can_go_back() { this.go_back(cx) } else { this.go_parent(cx) }
        }))
        .into_any_element()
}

/// The directory could not be read.
fn error_note(app: &FmApp, err: &DirError, cx: &mut Context<FmApp>) -> AnyElement {
    let path = app.cwd().to_path_buf();
    if let DirError::PermissionDenied { owner } = err {
        let title = format!("No access to {}", fs_model::display_path(&path));
        let body = match owner {
            Some(owner) => format!("This folder belongs to {owner}. Open as administrator?"),
            None => "This folder is closed. Open as administrator?".to_string(),
        };
        let buttons = vec![
            button("state-open-root", "Open as root", ButtonKind::Primary, cx)
                .on_click(cx.listener(move |this, _, _, cx| states::open_as_root(this, path.clone(), cx)))
                .into_any_element(),
            back_button(ButtonKind::Secondary, cx),
        ];
        return block(Icon::Lock, title, text(body), buttons, cx);
    }

    let retry = button("state-retry", "Retry", ButtonKind::Secondary, cx)
        .on_click(cx.listener(|this, _, window, cx| {
            this.focus_list(window);
            this.reload(cx);
        }))
        .into_any_element();
    let buttons = vec![retry, back_button(ButtonKind::Ghost, cx)];

    if let Some(device) = states::device_name(&path) {
        return block(
            Icon::Disk,
            format!("{device} disconnected"),
            text("Plug the drive back in to see its files."),
            buttons,
            cx,
        );
    }
    let body = match err {
        DirError::Other(message) => message.clone(),
        _ => "This folder was moved, deleted or is not reachable right now.".to_string(),
    };
    block(Icon::Folder, format!("{} is unavailable", fs_model::short_name(&path)), text(body), buttons, cx)
}

// ── root ─────────────────────────────────────────────────────────────────────

pub(super) fn render(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> AnyElement {
    let rows = Rows::of(app);
    let behind = matches!(rows, Rows::Behind(_));
    let tab = app.tab();
    let (loading, failed) = (tab.load == LoadState::Loading && tab.entries.is_empty(), matches!(tab.load, LoadState::Error(_)));
    let has_rows = rows.len(app) > 0;
    let is_list = app.view_mode == ViewMode::List;

    if !has_rows || is_list || (!behind && (loading || failed)) {
        app.files.grid_seen = None;
    }
    let show_header = is_list && if behind { has_rows } else { loading || (has_rows && !failed) };
    // A tag view has no folder to create in, paste into or drop onto.
    let browsable = !behind && !loading && !failed && !app.in_tag_view();
    let show_selection_bar = !app.tab().selected.is_empty() && has_rows;
    let here = Target::folder(Spot::Files, app.cwd());

    let error = match &app.tab().load {
        LoadState::Error(err) if !behind => Some(err.clone()),
        _ => None,
    };
    let body = match error {
        Some(err) => error_note(app, &err, cx),
        None if !behind && loading => skeleton(cx),
        None if has_rows && is_list => list_body(app, rows, cx),
        None if has_rows => grid_body(app, rows, cx),
        None if !behind && !app.tab().filter.is_empty() && !app.tab().entries.is_empty() => no_matches(app, cx),
        None => empty(app, cx),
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
            cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                this.focus_list(window);
                if behind {
                    return this.end_search(cx);
                }
                let extend = ev.modifiers.control || ev.modifiers.shift || ev.modifiers.platform;
                marquee::on_mouse_down(this, ev.position, extend);
                cx.notify();
            }),
        )
        // Empty space: click clears the selection, right-click opens the folder menu, a drop lands
        // in the folder that is shown.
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
            .map(|d| dnd::offers(d, here.clone(), cx))
        })
        .when(show_header, |d| d.child(list_header(app, cx)))
        .child(div().flex_1().min_h_0().child(body))
        .children(marquee::overlay(app, window, cx))
        .children(
            dnd::is_lit(app, &here, cx)
                .then(|| dnd::classic_outline(theme(cx), Spot::Files, app.files.drop.generation, 0., 0.)),
        )
        .when(show_selection_bar, |d| d.child(selection_bar(app, cx)))
        .into_any_element()
}
