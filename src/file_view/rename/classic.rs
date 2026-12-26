//! The classic design of the rename field and of what it says about a name.

use gpui::{AnyElement, Context, Div, deferred, div, prelude::*, px};

use super::Problem;
use crate::{app::FmApp, theme::theme};

/// The 28-high field that replaces the name. `text_size` is 12 in rows, 11 in tiles.
pub fn field(app: &FmApp, text_size: f32, cx: &Context<FmApp>) -> Div {
    let t = theme(cx);
    let has_problem = app.files.rename.as_ref().is_some_and(|s| s.problem.is_some());
    div()
        .h(px(28.))
        .w_full()
        .min_w_0()
        .flex()
        .items_center()
        .px(px(8.))
        .bg(t.bg)
        .border_1()
        .border_color(if has_problem { t.err } else { t.accent })
        .font_family(t.font_mono.clone())
        .text_size(px(text_size))
        .text_color(t.fg)
        .child(app.files.rename_input.clone())
}

/// Message under the field (`README.md exists · ↵ replace, esc cancel`). It floats over the
/// next row, `top` px below the top of its (relative) parent, because rows have a fixed height.
pub fn message(app: &FmApp, top: f32, cx: &Context<FmApp>) -> Option<AnyElement> {
    let t = theme(cx);
    let text = match app.files.rename.as_ref()?.problem.as_ref()? {
        Problem::Exists(name) => format!("{name} exists · ↵ replace, esc cancel"),
        Problem::Taken { name, folder } => {
            format!("a {} named {name} exists · esc cancel", if *folder { "folder" } else { "file" })
        }
        Problem::Failed(reason) => format!("{reason} · esc cancel"),
    };
    Some(
        deferred(
            div()
                .absolute()
                .top(px(top))
                .left_0()
                .h(px(22.))
                .max_w_full()
                .px(px(8.))
                .flex()
                .items_center()
                .bg(t.surface)
                .font_family(t.font_mono.clone())
                .text_size(px(11.))
                .text_color(t.err)
                .child(div().truncate().child(text)),
        )
        .into_any_element(),
    )
}
