//! The classic design of the sort menu: the direction has rows of its own, and every row says
//! its key.

use std::time::Duration;

use gpui::{Animation, AnimationExt, AnyElement, Context, FontWeight, MouseButton, deferred, div, prelude::*, px};

use super::{Item, close, move_highlight, on_key_down, pick, toggle};
use crate::{
    app::FmApp,
    classic::{self, icon_button, label, shadow_overlay},
    fs_model::SortKey,
    icons::{Icon, icon},
    text_input,
    theme::theme,
};

const MENU_W: f32 = 250.;
/// Below the 30 px button, in line with the other popups of the header.
const MENU_TOP: f32 = 35.;

/// The rows in order; `None` is a separator.
pub(super) const ROWS: [Option<Item>; 10] = [
    Some(Item::Key(SortKey::Name)),
    Some(Item::Key(SortKey::Size)),
    Some(Item::Key(SortKey::Modified)),
    Some(Item::Key(SortKey::Type)),
    None,
    Some(Item::Ascending(true)),
    Some(Item::Ascending(false)),
    None,
    Some(Item::FoldersFirst),
    Some(Item::ShowHidden),
];

fn title(item: Item) -> &'static str {
    match item {
        Item::Key(SortKey::Modified) => "Modified",
        Item::Key(SortKey::Type) => "Type",
        Item::ShowHidden => "Show hidden",
        item => item.title(),
    }
}

pub(in crate::toolbar) fn render(app: &mut FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let open = app.toolbar.sort.open;

    let button = icon_button("sort-button", Icon::Sliders, cx).when(open, |d| d.bg(t.surface_2)).on_mouse_down(
        MouseButton::Left,
        cx.listener(|app, _, window, cx| {
            // Keep the root from taking the focus the menu is about to get.
            window.prevent_default();
            if std::mem::take(&mut app.toolbar.sort.dismissed_by_mouse) {
                return;
            }
            toggle(app, true, window, cx);
        }),
    );

    div()
        .relative()
        .flex_none()
        .child(button)
        .when(open, |d| d.child(deferred(menu(app, cx))))
        .into_any_element()
}

fn menu(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let st = &app.toolbar.sort;

    let mut panel = div()
        .id("sort-menu")
        .absolute()
        .top(px(MENU_TOP))
        .right_0()
        .w(px(MENU_W))
        .p(px(4.))
        .flex()
        .flex_col()
        .bg(t.surface)
        .border_1()
        .border_color(t.line)
        .shadow(shadow_overlay())
        .occlude()
        .track_focus(&st.focus)
        // Single-letter app keys are bound in `Fm && !TextInput`; claiming the `TextInput`
        // context keeps them (`d` = trash!) dead while the menu has the keyboard, and routes
        // ↑ ↓ ↵ esc through the text-field actions handled below.
        .key_context("TextInput")
        .on_action(cx.listener(|app, _: &text_input::Up, _, cx| move_highlight(app, -1, cx)))
        .on_action(cx.listener(|app, _: &text_input::Down, _, cx| move_highlight(app, 1, cx)))
        .on_action(cx.listener(|app, _: &text_input::Submit, window, cx| {
            if let Some(item) = app.toolbar.sort.highlight.and_then(|ix| ROWS[ix]) {
                pick(app, item, window, cx);
            }
        }))
        .on_action(cx.listener(|app, _: &text_input::Escape, window, cx| {
            close(app, cx);
            app.focus_list(window);
        }))
        .on_key_down(cx.listener(on_key_down))
        .on_mouse_down_out(cx.listener(|app, _, window, cx| {
            if app.toolbar.sort.open {
                app.toolbar.sort.dismissed_by_mouse = true;
                close(app, cx);
                app.focus_list(window);
            }
        }))
        .child(div().px(px(10.)).pt(px(6.)).pb(px(4.)).child(label("sort by", cx)));

    for (ix, row) in ROWS.iter().enumerate() {
        let Some(item) = *row else {
            panel = panel.child(div().h(px(1.)).flex_none().my(px(4.)).bg(t.line));
            continue;
        };
        let hover_bg = t.surface_2;
        panel = panel.child(
            div()
                .id(("sort-item", ix))
                .h(px(30.))
                .flex_none()
                .px(px(10.))
                .flex()
                .items_center()
                .gap(px(10.))
                .font_family(t.font_sans.clone())
                .text_size(px(12.5))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.fg)
                .cursor_pointer()
                .when(st.highlight == Some(ix), |d| d.bg(t.surface_2))
                .hover(move |s| s.bg(hover_bg))
                .child(
                    div()
                        .size(px(14.))
                        .flex_none()
                        .when(item.is_on(app), |d| d.child(icon(Icon::Check, 14.).text_color(t.accent))),
                )
                .child(div().flex_1().min_w_0().truncate().child(title(item)))
                .when_some(item.shortcut(), |d, key| {
                    d.child(
                        div()
                            .flex_none()
                            .font_family(t.font_mono.clone())
                            .text_size(px(10.5))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(t.fg_muted)
                            .child(key),
                    )
                })
                .on_click(cx.listener(move |app, _, window, cx| {
                    app.toolbar.sort.highlight = Some(ix);
                    pick(app, item, window, cx);
                })),
        );
    }

    panel
        .with_animation(
            ("sort-menu", st.epoch),
            Animation::new(Duration::from_millis(classic::DUR_FAST)).with_easing(classic::ease_standard),
            |el, delta| el.opacity(delta).top(px(MENU_TOP - 4. + 4. * delta)),
        )
        .into_any_element()
}
