//! The classic design of the header: back and forward, the path as crumbs, the filter field, the
//! view switch, Quick Look and the sort menu in one bar.

use gpui::{AnyElement, Context, Div, Stateful, Window, div, prelude::*, px};

use super::{path, search, sort};
use crate::{
    actions,
    app::{FmApp, ViewMode},
    classic::{self, keycap},
    icons::{Icon, icon},
    theme::theme,
    ui::alpha,
};

pub(super) fn render(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> AnyElement {
    app.toolbar.sort.dismissed_by_mouse = false;

    let t = theme(cx).clone();
    let back = nav_button("nav-back", Icon::ChevronLeft, app.can_go_back(), cx)
        .on_click(cx.listener(|app, _, _, cx| app.go_back(cx)));
    let forward = nav_button("nav-forward", Icon::ChevronRight, app.can_go_forward(), cx)
        .on_click(cx.listener(|app, _, _, cx| app.go_forward(cx)));

    div()
        .h(px(classic::TOOLBAR_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(12.))
        .border_b_1()
        .border_color(t.line)
        .child(back)
        .child(forward)
        .child(path::classic::render(app, window, cx))
        .child(search::classic::render(app, window, cx))
        .child(view_toggle(app, cx))
        .child(quicklook_button(app, cx))
        .child(sort::classic::render(app, cx))
        .into_any_element()
}

/// 30×30 ghost icon button; dimmed and inert when `enabled` is false.
fn nav_button(id: &'static str, ic: Icon, enabled: bool, cx: &Context<FmApp>) -> Stateful<Div> {
    let t = theme(cx);
    let hover_bg = t.surface_2;
    div()
        .id(id)
        .size(px(30.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .child(icon(ic, 15.).text_color(t.fg))
        .map(|d| if enabled { d.cursor_pointer().hover(move |s| s.bg(hover_bg)) } else { d.opacity(0.4) })
}

/// Segmented list / grid switch: two 30×26 buttons inside 2px padding and a 1px line.
fn view_toggle(app: &FmApp, cx: &mut Context<FmApp>) -> impl IntoElement {
    let t = theme(cx).clone();
    let segment = |id: &'static str, ic: Icon, mode: ViewMode, cx: &mut Context<FmApp>| {
        let active = app.view_mode == mode;
        let hover_bg = t.surface_2;
        div()
            .id(id)
            .w(px(30.))
            .h(px(26.))
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .map(|d| if active { d.bg(t.accent) } else { d.hover(move |s| s.bg(hover_bg)) })
            .child(icon(ic, 14.).text_color(if active { t.on_accent } else { t.fg }))
            .on_click(cx.listener(move |app, _, _, cx| app.set_view_mode(mode, cx)))
    };
    div()
        .flex()
        .flex_none()
        .gap(px(2.))
        .p(px(2.))
        .border_1()
        .border_color(t.line)
        .child(segment("view-list", Icon::List, ViewMode::List, cx))
        .child(segment("view-grid", Icon::Grid, ViewMode::Grid, cx))
}

/// Eye icon + `space` keycap; accent filled while Quick Look is open.
fn quicklook_button(app: &FmApp, cx: &mut Context<FmApp>) -> impl IntoElement {
    let t = theme(cx).clone();
    let active = app.quicklook.is_open();
    let hover_bg = t.surface_2;
    let cap = keycap("space", cx).text_color(if active { t.on_accent } else { t.fg });
    div()
        .id("quicklook-button")
        .h(px(30.))
        .px(px(8.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(6.))
        .border_1()
        .cursor_pointer()
        .map(|d| {
            if active {
                d.bg(t.accent).border_color(t.accent)
            } else {
                d.border_color(t.line).hover(move |s| s.bg(hover_bg))
            }
        })
        .child(icon(Icon::Eye, 14.).text_color(if active { t.on_accent } else { t.fg }))
        .child(if active { cap.border_color(alpha(t.on_accent, 0.35)) } else { cap })
        .on_click(|_, window, cx| window.dispatch_action(Box::new(actions::ToggleQuickLook), cx))
}
