//! The classic design of the bar that stands in place of the key hints while picking.

use gpui::{AnyElement, Context, FontWeight, SharedString, Window, div, prelude::*, px};

use super::{PickKind, accept, cancel, chosen_files};
use crate::{
    app::FmApp,
    classic::{self, ButtonKind, button, keycap, label},
    theme::theme,
};

pub const BAR_H: f32 = 48.;

pub(super) fn render(app: &FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let Some(picker) = app.picker.as_ref() else { return div().into_any_element() };
    let title = picker.title();
    let kind = picker.kind;
    let tab = app.tab();

    let (action, enabled): (&str, bool) = match kind {
        PickKind::File => ("Open", app.cursor_entry().is_some_and(|e| !e.is_dir)),
        PickKind::Files => ("Open", !chosen_files(app).is_empty()),
        PickKind::Directory => ("Select this folder", app.real_cwd().is_some()),
        PickKind::Save if picker.confirm_replace.is_some() => ("Replace", true),
        PickKind::Save => ("Save", !picker.name_input.read(cx).text().trim().is_empty()),
    };
    let detail: SharedString = match kind {
        PickKind::File => app.cursor_entry().filter(|e| !e.is_dir).map(|e| e.name.clone()).unwrap_or_default(),
        PickKind::Files if !tab.selected.is_empty() => format!("{} selected", tab.selected.len()).into(),
        PickKind::Files => app.cursor_entry().filter(|e| !e.is_dir).map(|e| e.name.clone()).unwrap_or_default(),
        PickKind::Directory => classic::display_path(app.cwd()).into(),
        PickKind::Save => SharedString::default(),
    };

    let mut bar = div()
        .h(px(BAR_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(12.))
        .px(px(14.))
        .border_t_1()
        .border_color(t.accent)
        .bg(t.surface)
        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).flex_none().child(title));

    if kind == PickKind::Save {
        let focused = picker.name_input.read(cx).is_focused(window);
        let warn = picker.confirm_replace.is_some();
        bar = bar.child(
            div()
                .flex_1()
                .min_w_0()
                .h(px(30.))
                .px(px(10.))
                .flex()
                .items_center()
                .bg(t.bg)
                .border_1()
                .border_color(if warn { t.err } else if focused { t.accent } else { t.line })
                .font_family(t.font_mono.clone())
                .text_size(px(12.))
                .child(picker.name_input.clone()),
        );
        if warn {
            bar = bar.child(label("exists · ↵ replace", cx).text_color(t.err));
        }
    } else {
        bar = bar.child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .font_family(t.font_mono.clone())
                .text_size(px(12.))
                .text_color(t.fg_muted)
                .child(detail),
        );
    }

    bar.child(
        button("picker-cancel", "Cancel", ButtonKind::Ghost, cx)
            .child(keycap("esc", cx))
            .on_click(cx.listener(|this, _, _, cx| cancel(this, cx))),
    )
    .child(
        button("picker-accept", action, ButtonKind::Primary, cx)
            .when(!enabled, |b| b.opacity(0.4))
            .on_click(cx.listener(|this, _, _, cx| accept(this, cx))),
    )
    .child(keycap("ctrl ↵", cx))
    .into_any_element()
}
