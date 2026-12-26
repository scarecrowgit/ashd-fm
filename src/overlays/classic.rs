//! The classic design of what floats over the window: the box of a dialog, toasts, the panel of
//! running jobs and the sheet with the keys.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, App, Context, Div, ElementId, FontWeight, MouseButton, Window, div,
    prelude::*, px, relative,
};

use super::{Layer, Toast, format_eta, jobs_panel_visible, modal_layer, panel_jobs, refocus, toggle_jobs_panel, truncate_middle};
use crate::{
    app::FmApp,
    classic::{self, ButtonKind, button, format_size, icon_button_sized, keycap, label, shadow_overlay},
    fs_model::display_path,
    icons::{Icon, icon},
    ops::{self, Job, JobState, TransferKind},
    theme::{ease_enter, theme},
};

/// Distance of the toast from the bottom of the window: footer, key hints and 12.
const TOAST_BOTTOM: f32 = classic::FOOTER_H + classic::HINTBAR_H + 12.;

/// The box shared by the confirm / properties / key-hint / conflict modals.
fn dialog_surface(width: f32, cx: &App) -> Div {
    let t = theme(cx);
    div()
        .w(px(width))
        .max_w(relative(0.94))
        .p(px(20.))
        .flex()
        .flex_col()
        .gap(px(14.))
        .bg(t.surface_2)
        .border_1()
        .border_color(t.line)
        .shadow(shadow_overlay())
        .occlude()
}

/// `dialog_surface` whose clicks do not reach the scrim's "click outside" handler.
pub(super) fn dialog_box(width: f32, cx: &App) -> Div {
    dialog_surface(width, cx).on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

/// Fade a freshly opened layer in.
pub(super) fn fade_in(el: Div, id: impl Into<ElementId>) -> AnyElement {
    el.with_animation(id, Animation::new(Duration::from_millis(classic::DUR_FAST)), |el, delta| el.opacity(delta))
        .into_any_element()
}

/// Dialog button: the shared kit button at 32 px height.
pub(super) fn dialog_button(id: &'static str, text: &'static str, kind: ButtonKind, cx: &App) -> gpui::Stateful<Div> {
    button(id, text, kind, cx).h(px(32.))
}

pub(super) fn render_toast(app: &FmApp, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let (seq, toast) = app.overlays.toast.as_ref()?;
    let t = theme(cx).clone();
    let (mark, mark_color) = if toast.error { (Icon::Info, t.err) } else { (Icon::Check, t.ok) };

    let mut bar = div()
        .occlude()
        .h(px(40.))
        .max_w(relative(0.9))
        .px(px(14.))
        .flex()
        .items_center()
        .gap(px(12.))
        .bg(t.surface)
        .border_1()
        .border_color(t.line)
        .shadow(shadow_overlay())
        .child(icon(mark, 14.).text_color(mark_color))
        .child(div().min_w_0().truncate().text_size(px(12.5)).text_color(t.fg).child(toast.text.clone()));
    if toast.open.is_some() {
        bar = bar.child(button("toast-open", "Open", ButtonKind::Ghost, cx).h(px(28.)).on_click(cx.listener(
            |app, _, _, cx| {
                if let Some((_, Toast { open: Some((dir, item)), .. })) = app.overlays.toast.take() {
                    if app.cwd() != dir {
                        app.navigate(dir, cx);
                    }
                    if let Some(item) = item {
                        app.reload_and_focus(item, false, cx);
                    }
                }
                cx.notify();
            },
        )));
    }
    if toast.undo.is_some() {
        bar = bar.child(button("toast-undo", "Undo", ButtonKind::Ghost, cx).h(px(28.)).on_click(cx.listener(
            |app, _, _, cx| {
                if let Some((_, Toast { undo: Some(op), .. })) = app.overlays.toast.take() {
                    ops::undo(app, op, cx);
                }
                cx.notify();
            },
        )));
    }
    bar = bar.child(icon_button_sized("toast-close", Icon::Close, 24., 13., cx).on_click(cx.listener(|app, _, _, cx| {
        app.overlays.toast = None;
        cx.notify();
    })));

    Some(
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(TOAST_BOTTOM))
            .flex()
            .justify_center()
            .child(bar)
            .with_animation(
                ("toast", *seq),
                Animation::new(Duration::from_millis(classic::DUR_FLYOUT)).with_easing(ease_enter),
                |el, delta| el.opacity(delta).bottom(px(TOAST_BOTTOM - 8. * (1. - delta))),
            )
            .into_any_element(),
    )
}

pub(super) fn render_jobs(app: &FmApp, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    if !jobs_panel_visible(app) {
        return None;
    }
    let t = theme(cx).clone();
    let jobs: Vec<&Job> = panel_jobs(app).collect();
    let count = jobs.len();

    let mut list = div().id("jobs-list").flex().flex_col().max_h(px(420.)).overflow_y_scroll();
    for (ix, job) in jobs.into_iter().enumerate() {
        let id = job.id;
        let paused = job.state == JobState::Paused;
        let kind_icon = match job.kind {
            TransferKind::Copy => Icon::Copy,
            TransferKind::Move => Icon::Move,
            TransferKind::Link => Icon::Link,
        };
        let route = format!(
            "{} → {}",
            truncate_middle(&display_path(&job.from), 33),
            truncate_middle(&display_path(&job.to), 33)
        );
        let left = match job.state {
            JobState::Running if job.total_bytes > 0 => format!(
                "{}/s · {} / {}",
                format_size(job.speed as u64),
                format_size(job.done_bytes),
                format_size(job.total_bytes)
            ),
            JobState::Running | JobState::Scanning => String::new(),
            _ if job.total_bytes > 0 => format!("{} / {}", format_size(job.done_bytes), format_size(job.total_bytes)),
            _ => String::new(),
        };
        let right = match job.state {
            JobState::Scanning => "scanning…".to_string(),
            JobState::Paused => "paused".to_string(),
            JobState::WaitingConflict => "waiting for an answer".to_string(),
            _ => job.eta.map(format_eta).unwrap_or_default(),
        };
        let (from, to) = (job.bar_from, job.bar_to);
        let fill = if paused { t.fg_muted } else { t.accent };
        let small = |text: String| {
            div().font_family(t.font_mono.clone()).text_size(px(11.)).text_color(t.fg_muted).child(text)
        };

        list = list.child(
            div()
                .flex()
                .flex_col()
                .gap(px(8.))
                .py(px(14.))
                .when(ix + 1 < count, |d| d.border_b_1().border_color(t.line))
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .child(icon(kind_icon, 14.).text_color(t.accent))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(px(13.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(job.title.clone()),
                        )
                        .child(
                            icon_button_sized(("job-pause", id), if paused { Icon::Play } else { Icon::Pause }, 32., 14., cx)
                                .on_click(cx.listener(move |app, _, _, cx| ops::toggle_pause(app, id, cx))),
                        )
                        .child(
                            icon_button_sized(("job-minimise", id), Icon::Minus, 32., 14., cx)
                                .on_click(cx.listener(|app, _, _, cx| toggle_jobs_panel(app, cx))),
                        )
                        .child(
                            icon_button_sized(("job-cancel", id), Icon::Close, 32., 14., cx)
                                .on_click(cx.listener(move |app, _, _, cx| ops::cancel_job(app, id, cx))),
                        ),
                )
                .child(small(route).truncate())
                .child(
                    div().h(px(4.)).w_full().bg(t.line).child(div().h_full().bg(fill).with_animation(
                        ElementId::Name(format!("job-bar-{id}-{}", job.bar_gen).into()),
                        Animation::new(Duration::from_millis(150)),
                        move |el, delta| el.w(relative(from + (to - from) * delta)),
                    )),
                )
                .child(div().flex().justify_between().child(small(left)).child(small(right))),
        );
    }

    Some(
        div()
            .absolute()
            .top(px(classic::TABS_H + 6.))
            .right(px(12.))
            .w(px(520.))
            .max_w(relative(0.94))
            .occlude()
            .bg(t.surface)
            .border_1()
            .border_color(t.line)
            .shadow(shadow_overlay())
            .child(
                div()
                    .px(px(18.))
                    .pt(px(16.))
                    .pb(px(2.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .items_baseline()
                            .gap(px(12.))
                            .pb(px(10.))
                            .border_b_1()
                            .border_color(t.line)
                            .child(
                                div().text_size(px(15.)).font_weight(FontWeight::SEMIBOLD).child("Operations"),
                            )
                            .child(label(ops::plural(count as u64, "job"), cx)),
                    )
                    .child(list),
            )
            .into_any_element(),
    )
}

type HintColumn = (&'static str, &'static [(&'static [&'static str], &'static str)]);

/// The bindings of actions.rs in three columns.
const KEY_HINTS: [HintColumn; 3] = [
    (
        "go",
        &[
            (&["↵", "l"], "open"),
            (&["↑", "↓", "j", "k"], "move cursor"),
            (&["h", "-", "⌫"], "parent folder"),
            (&["←", "→"], "parent / enter · move in grid"),
            (&["home", "end"], "first / last"),
            (&["pgup", "pgdn"], "page up / down"),
            (&["alt ←", "alt →"], "back / forward"),
            (&["g h"], "home"),
            (&["g d"], "dots"),
            (&["g t"], "trash"),
            (&["ctrl l"], "edit path"),
            (&["/"], "filter"),
            (&["ctrl /"], "recursive search"),
            (&["ctrl t", "ctrl w"], "new / close tab"),
            (&["ctrl tab"], "next tab · shift for previous"),
            (&["t", "F4"], "terminal in this folder"),
            (&["ctrl d"], "pin / unpin folder in sidebar"),
        ],
    ),
    (
        "edit",
        &[
            (&["r", "F2"], "rename"),
            (&["y"], "copy"),
            (&["x"], "cut"),
            (&["p"], "paste"),
            (&["e"], "extract archive here"),
            (&["d", "del"], "move to trash"),
            (&["shift d"], "delete permanently"),
            (&["shift ↑", "shift ↓"], "extend selection"),
            (&["ins"], "toggle selection"),
            (&["ctrl a"], "select all"),
            (&["esc"], "close overlay / cancel"),
        ],
    ),
    (
        "view",
        &[
            (&["space"], "quick look"),
            (&["f"], "full screen (in quick look)"),
            (&["ctrl c"], "copy path (in quick look)"),
            (&["v"], "toggle grid"),
            (&["."], "toggle hidden"),
            (&["s"], "sort menu"),
            (&["z"], "toggle preview pane"),
            (&["F5", "ctrl r"], "refresh"),
            (&["ctrl shift t"], "next theme"),
            (&["?"], "key hints"),
            (&["ctrl q"], "quit"),
        ],
    ),
];

pub(super) fn render_key_hints(app: &FmApp, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    if !app.overlays.key_hints {
        return None;
    }
    let t = theme(cx).clone();
    let close = |app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>| {
        app.overlays.key_hints = false;
        refocus(app, window);
        cx.notify();
    };

    let mut grid = div().flex().items_start().gap(px(28.));
    for (title, rows) in KEY_HINTS {
        let mut column = div().flex_1().min_w_0().flex().flex_col().gap(px(8.)).child(label(title, cx));
        for (keys, text) in rows {
            column = column.child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex().flex_none().gap(px(4.)).children(keys.iter().map(|k| keycap(*k, cx))))
                    .child(div().min_w_0().truncate().text_size(px(12.)).text_color(t.fg_muted).child(*text)),
            );
        }
        grid = grid.child(column);
    }

    let layer = modal_layer(app, Layer::KeyHints, "FmKeyHints", true, cx)
        // Any key or click closes it.
        .on_key_down(cx.listener(move |app, _, window, cx| {
            cx.stop_propagation();
            close(app, window, cx)
        }))
        .on_any_mouse_down(cx.listener(move |app, _, window, cx| close(app, window, cx)))
        .child(dialog_surface(860., cx).child(grid));
    Some(fade_in(layer, ("key-hints", app.overlays.seq)))
}
