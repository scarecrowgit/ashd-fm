//! The classic design of the context menus: the name of what was clicked over the rows, and the
//! rows they had.

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, ElementId, MouseButton, MouseMoveEvent, SharedString, Window, div,
    prelude::*, px,
};

use super::{
    Caps, Cmd, Item, Lead, Menu, Row, SubKind, activate, close, hover, key_activate, key_left, key_move, key_right,
};
use crate::{
    app::FmApp,
    classic::{self, TAG_NAMES, ease_standard, shadow_overlay},
    fs_model,
    icons::{Icon, icon},
    ops,
    overlays::{Layer, MenuActivate, MenuDown, MenuLeft, MenuRight, MenuTarget, MenuUp, modal_layer},
    theme::theme,
};

const MENU_W: f32 = 250.;
const SUB_W: f32 = 210.;
const ITEM_H: f32 = 30.;
/// 1px line + 4 margin above and below.
const SEP_H: f32 = 9.;
const HEADER_H: f32 = 24.;
/// Border + padding around the rows.
const FRAME: f32 = 5.;
/// Gap kept between a menu and the window edge.
const EDGE: f32 = 4.;
/// How far a submenu overlaps its parent.
const SUB_OVERLAP: f32 = 6.;

// ── rows ─────────────────────────────────────────────────────────────────────

pub(super) fn file_rows(path: &Path, is_dir: bool, pinned: bool, caps: &Caps) -> Vec<Row> {
    let mut rows = vec![
        Row::Item(Item::new(Icon::Folder, "Open", Cmd::Open).hint("↵")),
        Row::Item(Item::new(Icon::Code, "Open with", Cmd::Sub(SubKind::OpenWith)).disabled(is_dir)),
        Row::Item(Item::new(Icon::Pencil, "Rename", Cmd::Rename).hint("r")),
        Row::Item(Item::new(Icon::Clipboard, "Copy path", Cmd::CopyPath).hint("ctrl+c")),
        Row::Item(Item::new(Icon::Tag, "Add tag", Cmd::Sub(SubKind::Tags))),
    ];
    if is_dir {
        rows.push(Row::Item(pin_item(pinned, true)));
    }
    if !is_dir && ops::extract::is_archive(path) {
        rows.push(Row::Item(Item::new(Icon::Download, "Extract here", Cmd::Extract).hint("e")));
    }
    rows.extend([
        Row::Item(Item::new(Icon::Archive, "Compress…", Cmd::Compress).disabled(!caps.tar)),
        Row::Item(
            Item::new(Icon::Terminal, if is_dir { "Open terminal in folder" } else { "Open terminal here" }, Cmd::Terminal)
                .disabled(caps.terminal.is_none()),
        ),
        Row::Item(Item::new(Icon::Sliders, "Properties", Cmd::Properties)),
        Row::Sep,
        Row::Item(remove_item(std::slice::from_ref(&path.to_path_buf()))),
    ]);
    rows
}

/// "Move to trash", or "Delete permanently" for what is in the trash already.
fn remove_item(paths: &[PathBuf]) -> Item {
    let trash = fs_model::trash_dir();
    if paths.iter().any(|path| path.starts_with(&trash)) {
        Item::new(Icon::Trash, "Delete permanently", Cmd::DeleteForGood).hint("shift+d")
    } else {
        Item::new(Icon::Trash, "Move to trash", Cmd::Trash).hint("d")
    }
}

/// "Pin to sidebar" / "Unpin from sidebar".
fn pin_item(pinned: bool, hint: bool) -> Item {
    let item = Item::new(Icon::Pin, if pinned { "Unpin from sidebar" } else { "Pin to sidebar" }, Cmd::TogglePin);
    if hint { item.hint("ctrl+d") } else { item }
}

/// Menu of a pinned sidebar item.
pub(super) fn pinned_rows(app: &FmApp) -> Vec<Row> {
    vec![
        Row::Item(Item::new(Icon::Folder, "Open", Cmd::Open)),
        Row::Item(Item::new(Icon::Plus, "Open in new tab", Cmd::OpenInNewTab)),
        Row::Item(
            Item::new(Icon::Terminal, "Open terminal in folder", Cmd::Terminal).disabled(app.overlays.caps.terminal.is_none()),
        ),
        Row::Sep,
        Row::Item(pin_item(true, false)),
    ]
}

pub(super) fn empty_rows(app: &FmApp) -> Vec<Row> {
    let hidden = Item::new(Icon::Check, "Show hidden", Cmd::ToggleHidden).hint(".");
    let mut rows = vec![
        Row::Item(Item::new(Icon::File, "New file", Cmd::NewFile)),
        Row::Item(Item::new(Icon::Folder, "New folder", Cmd::NewFolder)),
        Row::Item(Item::new(Icon::Clipboard, "Paste", Cmd::Paste).hint("p").disabled(!app.ops.has_clipboard())),
        Row::Item(
            Item::new(Icon::Terminal, "Open terminal here", Cmd::Terminal)
                .hint("t")
                .disabled(app.overlays.caps.terminal.is_none()),
        ),
        Row::Item(if app.show_hidden { hidden } else { hidden.lead(Lead::None) }),
    ];
    // Not in a tag view: that location is not a folder.
    if let Some(dir) = app.real_cwd() {
        rows.push(Row::Sep);
        // Ctrl+D pins the folder under the cursor when there is one, so no key here.
        rows.push(Row::Item(pin_item(crate::sidebar::is_pinned(app, dir), false)));
    }
    rows
}

pub(super) fn selection_rows(paths: &[PathBuf], caps: &Caps) -> Vec<Row> {
    let archives = paths.iter().filter(|p| ops::extract::is_archive(p)).count();
    let mut rows = vec![
        Row::Item(Item::new(Icon::Copy, "Copy", Cmd::Copy).hint("y")),
        Row::Item(Item::new(Icon::Move, "Cut", Cmd::Cut).hint("x")),
        Row::Item(Item::new(Icon::Clipboard, "Copy paths", Cmd::CopyPath)),
        Row::Item(Item::new(Icon::Tag, "Add tag", Cmd::Sub(SubKind::Tags))),
    ];
    if archives > 0 {
        let label = if archives == 1 { "Extract archive here".to_string() } else { format!("Extract {archives} archives here") };
        rows.push(Row::Item(Item::new(Icon::Download, label, Cmd::Extract).hint("e")));
    }
    rows.extend([
        Row::Item(Item::new(Icon::Archive, "Compress…", Cmd::Compress).disabled(!caps.tar)),
        Row::Sep,
        Row::Item(remove_item(paths)),
    ]);
    rows
}

pub(super) fn sub_rows(menu: &Menu, kind: SubKind) -> Vec<Row> {
    match kind {
        SubKind::Tags => TAG_NAMES
            .iter()
            .enumerate()
            .map(|(ix, name)| {
                let on = menu.applied_tags.contains(name);
                Row::Item(Item::new(Icon::Tag, *name, Cmd::ToggleTag(name)).lead(Lead::Dot(ix)).on(on))
            })
            .collect(),
        SubKind::OpenWith => {
            let mut rows = match &menu.apps {
                None => vec![Row::Item(Item::new(Icon::Search, "Looking for applications…", Cmd::Nothing).disabled(true))],
                Some(apps) => apps
                    .iter()
                    .enumerate()
                    .map(|(ix, app)| {
                        let ic = if app.terminal { Icon::Terminal } else { Icon::Grid };
                        let item = Item::new(ic, app.name.clone(), Cmd::OpenWith(ix));
                        Row::Item(if app.is_default { item.hint("default") } else { item })
                    })
                    .collect(),
            };
            rows.push(Row::Sep);
            rows.push(Row::Item(Item::new(Icon::Play, "Default application", Cmd::OpenDefault)));
            rows
        }
    }
}

// ── view ─────────────────────────────────────────────────────────────────────

/// What was clicked: the name of the file or folder, or how many.
fn header(menu: &Menu) -> SharedString {
    let text = match menu.paths.as_slice() {
        [] => classic::short_name(&menu.dir),
        [one] if matches!(menu.target, MenuTarget::Pinned(_)) => classic::short_name(one),
        [one] if !matches!(menu.target, MenuTarget::Selection) => ops::name_of(one),
        many => ops::plural(many.len() as u64, "item"),
    };
    text.to_uppercase().into()
}

fn is_removal(cmd: &Cmd) -> bool {
    matches!(cmd, Cmd::Trash | Cmd::DeleteForGood)
}

fn panel_height(header: bool, rows: &[Row]) -> f32 {
    let body: f32 = rows.iter().map(|r| if matches!(r, Row::Sep) { SEP_H } else { ITEM_H }).sum();
    FRAME * 2. + if header { HEADER_H } else { 0. } + body
}

fn panel(
    level: usize,
    width: f32,
    header: Option<SharedString>,
    rows: &[Row],
    highlight: Option<usize>,
    cx: &mut Context<FmApp>,
) -> Div {
    let t = theme(cx).clone();
    let mut body = div().p(px(4.)).flex().flex_col();
    if let Some(header) = header {
        body = body.child(
            div().h(px(HEADER_H)).px(px(10.)).pt(px(4.)).flex().items_center().child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_family(t.font_mono.clone())
                    .text_size(px(9.5))
                    .text_color(t.fg_muted)
                    .child(header),
            ),
        );
    }
    for (ix, row) in rows.iter().enumerate() {
        let item = match row {
            Row::Sep => {
                body = body.child(div().h(px(1.)).my(px(4.)).flex_none().bg(t.line));
                continue;
            }
            Row::Item(item) => item,
        };
        let lead = match item.lead {
            Lead::Icon(ic) => {
                icon(ic, 14.).text_color(if is_removal(&item.cmd) { t.err } else { t.fg_muted }).into_any_element()
            }
            Lead::Dot(tag) => div()
                .size(px(14.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .child(div().size(px(8.)).rounded_full().bg(crate::sidebar::tag_color(TAG_NAMES[tag % TAG_NAMES.len()], &t)))
                .into_any_element(),
            Lead::None => div().size(px(14.)).flex_none().into_any_element(),
        };
        let mut el = div()
            .id(("menu-item", level * 1000 + ix))
            .h(px(ITEM_H))
            .flex_none()
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(10.))
            .text_size(px(12.5))
            .text_color(if is_removal(&item.cmd) { t.err } else { t.fg })
            .when(highlight == Some(ix), |d| d.bg(t.surface_2))
            .child(lead)
            .child(div().flex_1().min_w_0().truncate().child(item.label.clone()));
        if let Some(hint) = item.hint {
            el = el.child(
                div().flex_none().font_family(t.font_mono.clone()).text_size(px(10.5)).text_color(t.fg_muted).child(hint),
            );
        }
        if item.on {
            el = el.child(icon(Icon::Check, 12.).text_color(t.accent));
        }
        if matches!(item.cmd, Cmd::Sub(_)) {
            el = el.child(icon(Icon::ChevronRight, 12.).text_color(t.fg_muted));
        }
        el = if item.disabled {
            el.opacity(0.4)
        } else {
            el.cursor_pointer()
                .on_mouse_move(cx.listener(move |app, _: &MouseMoveEvent, _, cx| hover(app, level, ix, cx)))
                .on_click(cx.listener(move |app, _, window, cx| activate(app, level, ix, window, cx)))
        };
        body = body.child(el);
    }
    div()
        .absolute()
        .w(px(width))
        .bg(t.surface)
        .border_1()
        .border_color(t.line)
        .shadow(shadow_overlay())
        .occlude()
        // Clicks inside the menu are not "outside" clicks.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(body)
}

pub(in crate::overlays) fn render(app: &FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let menu = app.overlays.menu.as_ref()?;
    let viewport = window.viewport_size();
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    let place = |want: f32, size: f32, limit: f32| want.min(limit - size - EDGE).max(EDGE);

    let height = panel_height(true, &menu.rows);
    let x = place(f32::from(menu.position.x), MENU_W, vw);
    let y = place(f32::from(menu.position.y), height, vh);
    let fast = Duration::from_millis(classic::DUR_FAST);

    let main = panel(0, MENU_W, Some(header(menu)), &menu.rows, menu.highlight, cx)
        .left(px(x))
        .top(px(y))
        .with_animation(("menu", menu.seq), Animation::new(fast).with_easing(ease_standard), |el, delta| {
            el.opacity(delta)
        });

    let sub = menu.sub.as_ref().map(|sub| {
        let rows = sub_rows(menu, sub.kind);
        let above: f32 =
            menu.rows[..sub.parent.min(menu.rows.len())].iter().map(|r| if matches!(r, Row::Sep) { SEP_H } else { ITEM_H }).sum();
        let row_top = y + FRAME + HEADER_H + above;
        let sub_y = place(row_top - FRAME, panel_height(false, &rows), vh);
        // To the right of the parent, or to its left when there is no room.
        let fits_right = x + MENU_W - SUB_OVERLAP + SUB_W + EDGE <= vw;
        let (sub_x, from) = if fits_right { (x + MENU_W - SUB_OVERLAP, -4.) } else { (x - SUB_W + SUB_OVERLAP, 4.) };
        panel(1, SUB_W, None, &rows, sub.highlight, cx).top(px(sub_y)).with_animation(
            ElementId::Name(format!("submenu-{}-{}", menu.seq, sub.parent).into()),
            Animation::new(fast).with_easing(ease_standard),
            move |el, delta| el.opacity(delta).left(px(sub_x + from * (1. - delta))),
        )
    });

    Some(
        modal_layer(app, Layer::Menu, "FmMenu", false, cx)
            .on_action(cx.listener(|app, _: &MenuUp, _, cx| key_move(app, -1, cx)))
            .on_action(cx.listener(|app, _: &MenuDown, _, cx| key_move(app, 1, cx)))
            .on_action(cx.listener(|app, _: &MenuLeft, _, cx| key_left(app, cx)))
            .on_action(cx.listener(|app, _: &MenuRight, _, cx| key_right(app, cx)))
            .on_action(cx.listener(|app, _: &MenuActivate, window, cx| key_activate(app, window, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(|app, _, window, cx| close(app, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|app, _, window, cx| close(app, window, cx)))
            .child(main)
            .children(sub)
            .into_any_element(),
    )
}
