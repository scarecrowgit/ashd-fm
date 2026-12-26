//! Window chrome: the tab strip (only with two tabs or more) and the footer.

mod classic;

use std::time::Duration;

use gpui::{AnyElement, Context, MouseButton, SharedString, Window, div, prelude::*, px};

use crate::{
    app::{FmApp, LoadState},
    fs_model::format_size,
    icons::Icon,
    ops::{self, Job, JobState},
    overlays,
    theme::{self, theme},
    ui,
};

/// Strip above the header: tab names, the current one white over a lit piece of the hairline.
/// `None` with a single tab.
pub fn tabs(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    if theme::is_classic() {
        return Some(classic::tabs(app, window, cx));
    }
    if app.tabs.len() < 2 {
        return None;
    }
    let t = theme(cx).clone();
    let active = app.active_tab;
    let strong = t.fg_strong;
    let mut strip = div()
        .relative()
        .h(px(theme::TABS_H))
        .flex_none()
        .flex()
        .gap(px(18.))
        .pl(px(24.))
        .pr(px(20.))
        .text_size(px(theme::TEXT_SMALL))
        // The hairline is a child: a border would be painted over the light on it.
        .child(div().absolute().left_0().right_0().bottom_0().h(px(1.)).bg(t.line));

    for (ix, tab) in app.tabs.iter().enumerate() {
        let is_active = ix == active;
        let jobs = app.ops.jobs_for_tab(tab.id);
        strip = strip.child(
            div()
                .id(("tab", tab.id))
                .relative()
                .h(px(theme::TABS_H))
                .min_w_0()
                .flex()
                .items_center()
                .gap(px(8.))
                .cursor_pointer()
                .text_color(if is_active { t.fg_strong } else { t.fg_subtle })
                .hover(move |s| s.text_color(strong))
                .child(div().min_w_0().truncate().child(SharedString::from(tab.title())))
                .when(jobs > 0, |d| {
                    d.child(
                        ui::num(ops::plural(jobs as u64, "job"), cx)
                            .id(("tab-jobs", tab.id))
                            .flex_none()
                            .hover(move |s| s.text_color(strong))
                            .on_click(cx.listener(|this, _, _, cx| {
                                cx.stop_propagation();
                                overlays::toggle_jobs_panel(this, cx)
                            })),
                    )
                })
                // On the strip's hairline.
                .when(is_active, |d| {
                    d.child(div().absolute().left_0().right_0().bottom_0().h(px(1.)).bg(t.accent))
                })
                .on_click(cx.listener(move |this, _, _, cx| this.activate_tab(ix, cx)))
                .on_mouse_down(MouseButton::Middle, cx.listener(move |this, _, _, cx| this.close_tab(ix, cx))),
        );
    }

    Some(
        strip
            .child(
                div().h_full().flex().flex_none().items_center().child(
                    ui::icon_button_sized("tab-new", Icon::Plus, 24., 14., cx)
                        .on_click(cx.listener(|this, _, _, cx| this.new_tab(None, cx))),
                ),
            )
            .into_any_element(),
    )
}

/// `14 items, 6.8K` (the size of the file under the cursor) or `4 selected, 190M`.
fn status(app: &FmApp) -> String {
    let tab = app.tab();
    if !tab.selected.is_empty() {
        let count = format!("{} selected", tab.selected.len());
        return match tab.selected_files_size() {
            Some(size) => format!("{count}, {}", format_size(size)),
            None => count,
        };
    }
    if tab.load != LoadState::Ready {
        return String::new();
    }
    let count = ops::plural(tab.visible.len() as u64, "item");
    match tab.cursor_entry() {
        Some(entry) if !entry.is_dir => format!("{count}, {}", format_size(entry.size)),
        _ => count,
    }
}

/// `Copying 214 files, 12 s left`, or `2 jobs, 12 s left`.
fn jobs_text(jobs: &[&Job]) -> String {
    let title = match jobs {
        [one] => one.title.to_string(),
        many => ops::plural(many.len() as u64, "job"),
    };
    let detail = if jobs.iter().any(|j| j.state == JobState::WaitingConflict) {
        Some("waiting for an answer".to_string())
    } else if jobs.iter().all(|j| j.state == JobState::Paused) {
        Some("paused".to_string())
    } else {
        // Jobs run side by side: the longest one says when everything is done.
        let left: Option<Duration> =
            jobs.iter().filter(|j| j.state == JobState::Running).filter_map(|j| j.eta).max();
        left.map(overlays::format_eta)
    };
    match detail {
        Some(detail) => format!("{title}, {detail}"),
        None => title,
    }
}

/// Share of all running jobs that is done.
fn jobs_fraction(jobs: &[&Job]) -> f32 {
    let total: u64 = jobs.iter().map(|j| j.total_bytes).sum();
    if total == 0 {
        return jobs.iter().map(|j| j.fraction()).sum::<f32>() / jobs.len().max(1) as f32;
    }
    (jobs.iter().map(|j| j.done_bytes).sum::<u64>() as f64 / total as f64) as f32
}

/// Classic design: the bar with the most used keys, below the footer.
pub use classic::hint_bar;

pub fn footer(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> AnyElement {
    if theme::is_classic() {
        return classic::footer(app, window, cx);
    }
    let t = theme(cx).clone();
    let jobs: Vec<&Job> = overlays::panel_jobs(app).collect();
    // What a job says needs the room of the keys where there is not enough for both.
    let keys = f32::from(window.viewport_size().width)
        > if jobs.is_empty() { theme::BREAK_LIST } else { theme::BREAK_SIDEBAR };
    let in_space = app.space.is_open();

    div()
        .relative()
        .h(px(theme::FOOTER_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(18.))
        .pl(px(24.))
        .pr(px(20.))
        .border_t_1()
        .border_color(t.line)
        .text_size(px(theme::TEXT_SMALL))
        .line_height(px(19.))
        .text_color(t.fg_subtle)
        .whitespace_nowrap()
        // SAFETY: geteuid has no preconditions.
        .when(unsafe { libc::geteuid() } == 0, |d| {
            d.child(div().flex_none().text_color(t.fg_strong).child("Administrator"))
        })
        // The space view says itself what it counts, and the list's keys are off in it.
        .when(!in_space, |d| d.child(div().flex_none().child(status(app))))
        .when(!jobs.is_empty(), |d| {
            d.child(
                div().min_w_0().overflow_hidden().child(
                    ui::link("footer-jobs", jobs_text(&jobs), cx)
                        .truncate()
                        .on_click(cx.listener(|this, _, _, cx| overlays::toggle_jobs_panel(this, cx))),
                ),
            )
            // Progress runs along the hairline above the footer.
            .child(
                ui::share_fill(div(), jobs_fraction(&jobs), 0.1, cx)
                    .absolute()
                    .left_0()
                    .right_0()
                    .top(px(-2.))
                    .h(px(2.))
                    .bg(t.line),
            )
        })
        .child(div().flex_1())
        .when(keys, |d| {
            d.child(
                div()
                    .id("footer-keys")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(15.))
                    .cursor_pointer()
                    .map(|d| {
                        if in_space {
                            return d.child(ui::key_hint("Esc", "Back", 5., cx));
                        }
                        d.child(ui::key_hint("Space", "Quick Look", 5., cx))
                            .child(ui::key_hint("/", "Filter", 5., cx))
                            .child(ui::key_hint("Ctrl+L", "Path", 5., cx))
                    })
                    .child(ui::key_hint("?", "Keys", 5., cx))
                    .on_click(|_, window, cx| window.dispatch_action(Box::new(crate::actions::KeyHints), cx)),
            )
        })
        .into_any_element()
}
