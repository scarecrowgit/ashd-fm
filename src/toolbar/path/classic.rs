//! The classic design of the path: crumbs that lead to the folders above, and a field with
//! completions while one types.

use std::{
    path::{Component, Path, PathBuf},
    time::Duration,
};

use gpui::{
    Animation, AnimationExt, AnyElement, Context, CursorStyle, MouseButton, SharedString, Window, canvas, deferred, div,
    font, prelude::*, px,
};

use super::{accept, leave_edit, start_edit};
use crate::{
    app::FmApp,
    classic::{self, display_path, keycap, shadow_overlay},
    file_view::{
        as_drop_target,
        dnd::{Spot, Target},
    },
    fs_model,
    icons::{Icon, icon},
    theme::{Theme, theme},
    toolbar::keep_focus,
};

/// Popups begin this far below the top of their 32 px field.
pub(in crate::toolbar) const POPUP_TOP: f32 = 36.;

/// Crumbs for `cwd`: label + the ancestor it navigates to. Home collapses to `~`.
fn crumbs(cwd: &Path) -> Vec<(String, PathBuf)> {
    // A tag view is one crumb, `Tags › red`, that leads nowhere else.
    if fs_model::tag_of(cwd).is_some() {
        return vec![(display_path(cwd), cwd.to_path_buf())];
    }
    let home = fs_model::home_dir();
    let (label, mut acc, rest) = match cwd.strip_prefix(&home) {
        Ok(rest) => ("~", home.clone(), rest),
        Err(_) => ("/", PathBuf::from("/"), cwd.strip_prefix("/").unwrap_or(cwd)),
    };
    let mut out = vec![(label.to_string(), acc.clone())];
    for component in rest.components() {
        if let Component::Normal(name) = component {
            acc.push(name);
            out.push((name.to_string_lossy().into_owned(), acc.clone()));
        }
    }
    out
}

pub(in crate::toolbar) fn render(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let bar = if app.toolbar.path.editing { edit_bar(app, &t, cx) } else { crumb_bar(app, &t, window, cx) };

    // Remember the bar's width; when it changes, draw once more so the crumbs can re-fit.
    let width = app.toolbar.path.width.clone();
    let measure = canvas(
        move |bounds, window, _| {
            if width.get() != bounds.size.width {
                width.set(bounds.size.width);
                window.on_next_frame(|window, _| window.refresh());
            }
        },
        |_, _, _, _| {},
    )
    .absolute()
    .top_0()
    .left_0()
    .size_full();

    div()
        .relative()
        .flex_1()
        .min_w_0()
        .h(px(32.))
        .child(bar)
        .child(measure)
        .when_some(popup(app, &t, cx), |d, popup| d.child(deferred(popup)))
        .into_any_element()
}

fn crumb_bar(app: &FmApp, t: &Theme, window: &mut Window, cx: &mut Context<FmApp>) -> AnyElement {
    let crumbs = crumbs(app.cwd());
    let last = crumbs.len() - 1;

    // Keep the tail visible: drop leading segments (shown as `…`) until the rest fits.
    let text_system = window.text_system();
    let font_id = text_system.resolve_font(&font(t.font_mono.clone()));
    let advance = text_system.em_advance(font_id, px(12.)).map(f32::from).unwrap_or(7.2);
    let bar_width = f32::from(app.toolbar.path.width.get());
    const GAP: f32 = 4.;
    let crumb_width = |label: &str| label.chars().count() as f32 * advance + 12.;
    let separator = advance + GAP;
    // border + padding, the `ctrl+l` keycap (6 glyphs at 10.5 + padding + border) and its gap.
    let available = bar_width - 22. - (6. * advance * 10.5 / 12. + 12.) - GAP - 4.;
    let tail_width = |first: usize| {
        let body: f32 = crumbs[first..]
            .iter()
            .map(|(label, _)| crumb_width(label) + GAP + if label.as_str() == "/" { 0. } else { separator })
            .sum();
        body + if first > 0 { 2. * separator } else { 0. }
    };
    let mut first = 0;
    if bar_width > 0. {
        while first < last && tail_width(first) > available {
            first += 1;
        }
    }

    let slash = || div().flex_none().child("/");
    let mut row = div().flex().flex_1().min_w_0().items_center().gap(px(GAP)).overflow_hidden();
    if first > 0 {
        row = row.child(div().flex_none().child("…")).child(slash());
    }
    for (ix, (label, target)) in crumbs.into_iter().enumerate().skip(first) {
        let is_root = label == "/";
        let (hover_bg, hover_fg) = (t.surface_2, t.fg);
        let crumb = div().id(("crumb", ix));
        // Every ancestor is a drop target; the current folder itself is not.
        let crumb =
            if ix == last { crumb } else { as_drop_target(app, crumb, Target::folder(Spot::Above, target.clone()), cx) };
        row = row.child(
            crumb
                .flex_none()
                .px(px(6.))
                .py(px(2.))
                .text_color(if ix == last { t.fg } else { t.fg_muted })
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .child(SharedString::from(label))
                .on_click(cx.listener(move |app, _, _, cx| {
                    cx.stop_propagation();
                    app.navigate(target.clone(), cx);
                })),
        );
        if !is_root {
            row = row.child(slash());
        }
    }

    div()
        .id("path-bar")
        .h(px(32.))
        .w_full()
        .flex()
        .items_center()
        .gap(px(GAP))
        .px(px(10.))
        .bg(t.bg)
        .border_1()
        .border_color(t.line)
        .overflow_hidden()
        .font_family(t.font_mono.clone())
        .text_size(px(12.))
        .text_color(t.fg_muted)
        .cursor(CursorStyle::IBeam)
        .on_click(cx.listener(|app, _, window, cx| start_edit(app, window, cx)))
        .child(row)
        .child(keycap("ctrl+l", cx))
        .into_any_element()
}

fn edit_bar(app: &FmApp, t: &Theme, cx: &mut Context<FmApp>) -> AnyElement {
    let st = &app.toolbar.path;
    let hover_fg = t.fg;
    let esc = keycap("esc", cx)
        .id("path-esc")
        .cursor_pointer()
        .hover(move |s| s.text_color(hover_fg))
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|app, _, window, cx| {
                leave_edit(app, cx);
                app.focus_list(window);
            }),
        );
    keep_focus(
        div()
            .id("path-edit")
            .h(px(32.))
            .w_full()
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(10.))
            .bg(t.bg)
            .border_1()
            .border_color(if st.error.is_some() { t.err } else { t.accent })
            .font_family(t.font_mono.clone())
            .text_size(px(12.))
            .text_color(t.fg),
    )
    .child(st.input.clone())
    .child(esc)
    .into_any_element()
}

/// The invalid-path message or the autocomplete rows, directly under the bar.
fn popup(app: &FmApp, t: &Theme, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let st = &app.toolbar.path;
    if !st.editing || !st.popup_visible() {
        return None;
    }
    let lit = st.lit();
    let mut panel = keep_focus(
        div()
            .absolute()
            .top(px(POPUP_TOP))
            .left_0()
            .right_0()
            .p(px(4.))
            .bg(t.surface)
            .border_1()
            .border_color(t.line)
            .shadow(shadow_overlay())
            .occlude()
            .font_family(t.font_mono.clone())
            .text_size(px(12.))
            .text_color(t.fg),
    );

    if let Some(error) = &st.error {
        panel = panel.child(
            div()
                .h(px(28.))
                .px(px(10.))
                .flex()
                .items_center()
                .text_size(px(11.))
                .text_color(t.err)
                .child(div().min_w_0().truncate().child(error.clone())),
        );
    } else {
        let typed_chars = st.typed_segment.chars().count();
        for (ix, item) in st.candidates.iter().enumerate() {
            // The typed part (whatever its case) in accent, the completion in fg.
            let split = item.name.char_indices().nth(typed_chars).map(|(i, _)| i).unwrap_or(item.name.len());
            let typed = format!("{}{}", st.typed_dir, &item.name[..split]);
            let rest = format!("{}{}", &item.name[split..], if item.is_dir { "/" } else { "" });
            let hover_bg = t.surface_2;
            panel = panel.child(
                div()
                    .id(("path-candidate", ix))
                    .h(px(28.))
                    .px(px(10.))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .cursor_pointer()
                    .when(lit == Some(ix), |d| d.bg(t.surface_2))
                    .hover(move |s| s.bg(hover_bg))
                    .child(icon(if item.is_dir { Icon::Folder } else { Icon::File }, 13.).text_color(t.fg_muted))
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .child(div().flex_none().text_color(t.accent).child(typed))
                            .child(
                                div().flex_none().text_color(if item.is_dir { t.fg } else { t.fg_muted }).child(rest),
                            ),
                    )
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

    Some(
        panel
            .with_animation(
                ("path-popup", st.epoch),
                Animation::new(Duration::from_millis(classic::DUR_FAST)).with_easing(classic::ease_standard),
                |el, delta| el.opacity(delta).top(px(POPUP_TOP - 4. + 4. * delta)),
            )
            .into_any_element(),
    )
}
