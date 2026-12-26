//! Sort / hidden menu behind the sliders button. Choosing the active key again turns the order
//! over.

pub(super) mod classic;

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Context, FocusHandle, KeyDownEvent, MouseButton, Window, anchored, deferred, div,
    point, prelude::*, px, relative,
};

use crate::{
    app::FmApp,
    fs_model::{SortKey, SortSpec},
    icons::{Icon, icon},
    text_input,
    theme::{self, theme},
    ui::icon_toggle,
};

const MENU_W: f32 = 220.;
/// The menu begins this far above the header's lower edge: 6px below the button.
const MENU_UP: f32 = 10.;
/// How far the menu rises while it appears.
const MENU_RISE: f32 = 8.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Item {
    Key(SortKey),
    /// Only in the classic menu; in the other one the active key turns the order over.
    Ascending(bool),
    FoldersFirst,
    ShowHidden,
}

/// Rows of the menu in the design in use; `None` is a separator.
fn rows() -> Vec<Option<Item>> {
    if theme::is_classic() { classic::ROWS.to_vec() } else { ROWS.map(Some).to_vec() }
}

/// Menu rows in order.
const ROWS: [Item; 6] = [
    Item::Key(SortKey::Name),
    Item::Key(SortKey::Size),
    Item::Key(SortKey::Modified),
    Item::Key(SortKey::Type),
    Item::FoldersFirst,
    Item::ShowHidden,
];

impl Item {
    fn title(self) -> &'static str {
        match self {
            Item::Key(SortKey::Name) => "Name",
            Item::Key(SortKey::Size) => "Size",
            Item::Key(SortKey::Modified) => "Changed",
            Item::Key(SortKey::Type) => "Kind",
            Item::Ascending(true) => "Ascending",
            Item::Ascending(false) => "Descending",
            Item::FoldersFirst => "Folders first",
            Item::ShowHidden => "Show hidden files",
        }
    }

    /// The letter that picks the row while the menu is open.
    fn shortcut(self) -> Option<&'static str> {
        match self {
            Item::Key(SortKey::Name) => Some("n"),
            Item::Key(SortKey::Size) => Some("s"),
            Item::Key(SortKey::Modified) => Some("m"),
            Item::Key(SortKey::Type) => Some("t"),
            Item::ShowHidden => Some("."),
            Item::FoldersFirst | Item::Ascending(_) => None,
        }
    }

    fn is_on(self, app: &FmApp) -> bool {
        match self {
            Item::Key(key) => app.sort.key == key,
            Item::Ascending(ascending) => app.sort.ascending == ascending,
            Item::FoldersFirst => app.sort.folders_first,
            Item::ShowHidden => app.show_hidden,
        }
    }

    fn activate(self, app: &mut FmApp, cx: &mut Context<FmApp>) {
        let sort = app.sort;
        match self {
            Item::Key(key) => app.sort_by(key, cx),
            Item::Ascending(ascending) => app.set_sort(SortSpec { ascending, ..sort }, cx),
            Item::FoldersFirst => app.set_sort(SortSpec { folders_first: !sort.folders_first, ..sort }, cx),
            Item::ShowHidden => app.set_show_hidden(!app.show_hidden, cx),
        }
    }
}

pub(super) struct SortMenuState {
    pub(super) open: bool,
    /// Holds the keyboard while the menu is open.
    pub(super) focus: FocusHandle,
    /// Index into [`rows`].
    pub(super) highlight: Option<usize>,
    /// Animation key: bumped on every open.
    epoch: usize,
    /// Classic design: the press that just closed the menu; its button must not open it again.
    /// Cleared by the next render.
    pub(super) dismissed_by_mouse: bool,
}

impl SortMenuState {
    pub(super) fn new(focus: FocusHandle) -> Self {
        SortMenuState { open: false, focus, highlight: None, epoch: 0, dismissed_by_mouse: false }
    }
}

// ── behaviour ────────────────────────────────────────────────────────────────

/// `by_key`: the active key is lit, ready for the arrows.
pub(super) fn toggle(app: &mut FmApp, by_key: bool, window: &mut Window, cx: &mut Context<FmApp>) {
    if app.toolbar.sort.open {
        close(app, cx);
        app.focus_list(window);
    } else {
        let key = app.sort.key;
        let st = &mut app.toolbar.sort;
        st.open = true;
        st.highlight = rows().iter().position(|row| by_key && *row == Some(Item::Key(key)));
        st.epoch += 1;
        st.focus.focus(window);
        cx.notify();
    }
}

/// Close without moving focus (callers do, when they should).
pub(super) fn close(app: &mut FmApp, cx: &mut Context<FmApp>) {
    if app.toolbar.sort.open {
        app.toolbar.sort.open = false;
        cx.notify();
    }
}

fn move_highlight(app: &mut FmApp, delta: isize, cx: &mut Context<FmApp>) {
    let st = &mut app.toolbar.sort;
    let rows = rows();
    let n = rows.len() as isize;
    let mut ix = match st.highlight {
        Some(ix) => ix as isize,
        None if delta > 0 => -1,
        None => n,
    };
    // Over the separators, and around.
    loop {
        ix = (ix + delta).rem_euclid(n);
        if rows[ix as usize].is_some() {
            break;
        }
    }
    st.highlight = Some(ix as usize);
    cx.notify();
}

fn activate_highlighted(app: &mut FmApp, cx: &mut Context<FmApp>) {
    if let Some(item) = app.toolbar.sort.highlight.and_then(|ix| rows()[ix]) {
        item.activate(app, cx);
    }
}

/// A click or `enter`: a key is the answer and closes the menu, a switch leaves it open.
fn pick(app: &mut FmApp, item: Item, window: &mut Window, cx: &mut Context<FmApp>) {
    item.activate(app, cx);
    if matches!(item, Item::Key(_)) {
        close(app, cx);
        app.focus_list(window);
    }
}

fn on_key_down(app: &mut FmApp, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<FmApp>) {
    let keystroke = &event.keystroke;
    if keystroke.modifiers.control || keystroke.modifiers.alt || keystroke.modifiers.platform {
        return;
    }
    let key = keystroke.key.as_str();
    match key {
        "j" => move_highlight(app, 1, cx),
        "k" => move_highlight(app, -1, cx),
        "space" => activate_highlighted(app, cx),
        _ => {
            // A row's own letter picks it and closes the menu, so `s m` reads as one chord.
            let Some(item) = rows().into_iter().flatten().find(|item| item.shortcut() == Some(key)) else {
                return;
            };
            item.activate(app, cx);
            close(app, cx);
            app.focus_list(window);
        }
    }
    cx.stop_propagation();
}

// ── rendering ────────────────────────────────────────────────────────────────

pub(super) fn button(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    icon_toggle("sort-button", Icon::Sliders, app.toolbar.sort.open, cx)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|app, _, window, cx| {
                // Keep the root from taking the focus the menu is about to get.
                window.prevent_default();
                toggle(app, false, window, cx);
            }),
        )
        .into_any_element()
}

/// The open menu, as a child of the header.
pub(super) fn menu(app: &FmApp, window: &Window, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let st = &app.toolbar.sort;
    if !st.open {
        return None;
    }
    let t = theme(cx).clone();
    let panel = div()
        .id("sort-menu")
        .absolute()
        .top(relative(1.))
        .right(px(super::PAD_RIGHT))
        .w(px(MENU_W))
        .p(px(6.))
        .flex()
        .flex_col()
        .bg(t.surface)
        .border_1()
        .border_color(t.frame)
        .rounded(t.corners.menu)
        .occlude()
        .track_focus(&st.focus)
        // Single-letter app keys are bound in `Fm && !TextInput`; claiming the `TextInput`
        // context keeps them (`d` = trash!) dead while the menu has the keyboard, and routes
        // ↑ ↓ ↵ esc through the text-field actions handled below.
        .key_context("TextInput")
        .on_action(cx.listener(|app, _: &text_input::Up, _, cx| move_highlight(app, -1, cx)))
        .on_action(cx.listener(|app, _: &text_input::Down, _, cx| move_highlight(app, 1, cx)))
        .on_action(cx.listener(|app, _: &text_input::Submit, window, cx| {
            if let Some(ix) = app.toolbar.sort.highlight {
                pick(app, ROWS[ix], window, cx);
            }
        }))
        .on_action(cx.listener(|app, _: &text_input::Escape, window, cx| {
            close(app, cx);
            app.focus_list(window);
        }))
        .on_key_down(cx.listener(on_key_down))
        .children(ROWS.iter().enumerate().map(|(ix, item)| {
            let item = *item;
            let (hover_bg, strong) = (t.line, t.fg_strong);
            div()
                .id(("sort-item", ix))
                .min_h(px(32.))
                .flex_none()
                .px(px(10.))
                .py(px(4.))
                .flex()
                .items_center()
                .gap(px(12.))
                .rounded(t.corners.row)
                .text_size(px(theme::TEXT_SMALL))
                .line_height(px(19.))
                .text_color(t.fg)
                .cursor_pointer()
                .when(st.highlight == Some(ix), |d| d.bg(hover_bg).text_color(strong))
                .hover(move |s| s.bg(hover_bg).text_color(strong))
                .child(div().flex_1().min_w_0().truncate().child(item.title()))
                .when(item.is_on(app), |d| {
                    let color = if st.highlight == Some(ix) { strong } else { t.fg_muted };
                    d.child(icon(Icon::Check, 16.).text_color(color))
                })
                .on_click(cx.listener(move |app, _, window, cx| pick(app, item, window, cx)))
        }));

    // A press beside the menu closes it and does nothing else.
    let dismiss = cx.listener(|app, _, window: &mut Window, cx| {
        window.prevent_default();
        cx.stop_propagation();
        close(app, cx);
        app.focus_list(window);
    });
    let size = window.viewport_size();
    let backdrop = anchored().position(point(px(0.), px(0.))).child(
        div().id("sort-backdrop").w(size.width).h(size.height).occlude().on_any_mouse_down(dismiss),
    );

    Some(
        deferred(div().absolute().inset_0().child(backdrop).child(panel.with_animation(
            ("sort-menu", st.epoch),
            Animation::new(Duration::from_millis(theme::DUR_FAST)).with_easing(theme::ease_standard),
            |el, delta| el.opacity(delta).mt(px(-MENU_UP + MENU_RISE * (1. - delta))),
        )))
        .into_any_element(),
    )
}
