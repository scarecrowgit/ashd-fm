//! Everything that floats above the window except Quick Look (SPEC §6, §7): context menus,
//! jobs card, conflict dialog, delete confirmation, properties, toasts, the `?` keys sheet.
//!
//! OWNER: ops agent. Context menus live in overlays/menu.rs, the modal dialogs in
//! overlays/dialogs.rs.
//!
//! Keyboard: every modal layer is rendered with `modal_layer`, which gives the topmost one
//! the shared `OverlaysState::focus` handle and a key context of its own. That context also
//! carries the `TextInput` identifier on purpose: the list's single-letter bindings are scoped
//! to `Fm && !TextInput` (actions.rs), so they are inert while a menu or dialog has focus.

mod dialogs;
mod menu;

use std::{path::PathBuf, time::Duration};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Context, Div, ElementId, Entity, FocusHandle, FontWeight,
    KeyBinding, KeyContext, MouseButton, Pixels, Point, SharedString, Subscription, Window, actions, div,
    linear_color_stop, linear_gradient, prelude::*, px, relative,
};

use crate::{
    actions::KeyHints,
    app::FmApp,
    fs_model::{display_path, format_size, tag_label},
    icons::{Icon, icon},
    ops::{self, Job, JobState, UndoOp},
    text_input::TextInput,
    theme::{self, ease_standard, theme},
    ui::{alpha, icon_button_sized, keycap, link, title},
};

actions!(
    fm_overlays,
    [
        MenuUp,
        MenuDown,
        MenuLeft,
        MenuRight,
        MenuActivate,
        ConflictSkip,
        ConflictKeepBoth,
        ConflictRename,
        ConflictReplace,
        ConflictToggleAll,
        DialogAccept,
    ]
);

const MENU: Option<&str> = Some("FmMenu");
const CONFLICT: Option<&str> = Some("FmConflict");
const DIALOG: Option<&str> = Some("FmDialog");

/// Keys of the overlays' own contexts (called from `actions::bind_keys`).
pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", MenuUp, MENU),
        KeyBinding::new("k", MenuUp, MENU),
        KeyBinding::new("down", MenuDown, MENU),
        KeyBinding::new("j", MenuDown, MENU),
        KeyBinding::new("left", MenuLeft, MENU),
        KeyBinding::new("h", MenuLeft, MENU),
        KeyBinding::new("right", MenuRight, MENU),
        KeyBinding::new("l", MenuRight, MENU),
        KeyBinding::new("enter", MenuActivate, MENU),
        KeyBinding::new("s", ConflictSkip, CONFLICT),
        KeyBinding::new("k", ConflictKeepBoth, CONFLICT),
        KeyBinding::new("r", ConflictRename, CONFLICT),
        KeyBinding::new("enter", ConflictReplace, CONFLICT),
        KeyBinding::new("space", ConflictToggleAll, CONFLICT),
        KeyBinding::new("enter", DialogAccept, DIALOG),
    ]);
}

/// A job must run this long before the jobs panel shows it (small pastes never flash it).
pub const JOB_PANEL_DELAY: Duration = Duration::from_millis(300);

/// Distance of the toast and the jobs card from the bottom of the window: 12 above the
/// footer (or picker bar).
fn above_footer(app: &FmApp) -> f32 {
    12. + if app.picker.is_some() { crate::picker::BAR_H } else { theme::FOOTER_H }
}

/// What was right-clicked.
#[derive(Clone, Debug)]
pub enum MenuTarget {
    /// A single file or folder.
    Entry(PathBuf),
    /// Empty space in the file area.
    Empty,
    /// A row that is part of a multi-selection.
    Selection,
    /// A pinned folder in the sidebar.
    Pinned(PathBuf),
}

/// A message above the footer.
pub struct Toast {
    pub text: SharedString,
    /// Failure: drawn with an info icon.
    pub error: bool,
    /// **Open**: go to this folder and put the cursor on this item.
    pub open: Option<(PathBuf, Option<PathBuf>)>,
    /// **Undo**.
    pub undo: Option<UndoOp>,
}

/// Modal layers, bottom to top.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Layer {
    Conflict,
    Confirm,
    Properties,
    KeyHints,
    Menu,
}

pub struct OverlaysState {
    /// Keyboard focus of the topmost modal layer.
    focus: FocusHandle,
    menu: Option<menu::Menu>,
    caps: menu::Caps,
    key_hints: bool,
    confirm: Option<Vec<PathBuf>>,
    properties: Option<dialogs::Properties>,
    conflict: dialogs::ConflictUi,
    rename_input: Entity<TextInput>,
    jobs_minimised: bool,
    toast: Option<(u64, Toast)>,
    /// Bumped whenever something opens: animation ids and timer tokens.
    seq: u64,
    _subscriptions: Vec<Subscription>,
}

impl OverlaysState {
    pub fn new(window: &mut Window, cx: &mut Context<FmApp>) -> Self {
        let rename_input = cx.new(|cx| TextInput::new("New name", cx));
        let subscription = cx.subscribe_in(&rename_input, window, dialogs::on_rename_input_event);
        menu::detect_caps(cx);
        OverlaysState {
            focus: cx.focus_handle(),
            menu: None,
            caps: menu::Caps::default(),
            key_hints: false,
            confirm: None,
            properties: None,
            conflict: dialogs::ConflictUi::default(),
            rename_input,
            jobs_minimised: false,
            toast: None,
            seq: 0,
            _subscriptions: vec![subscription],
        }
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }
}

// ── layers & focus ───────────────────────────────────────────────────────────

fn top_layer(app: &FmApp) -> Option<Layer> {
    let o = &app.overlays;
    if o.menu.is_some() {
        Some(Layer::Menu)
    } else if o.key_hints {
        Some(Layer::KeyHints)
    } else if o.properties.is_some() {
        Some(Layer::Properties)
    } else if o.confirm.is_some() {
        Some(Layer::Confirm)
    } else if dialogs::current_conflict(app).is_some() {
        Some(Layer::Conflict)
    } else {
        None
    }
}

/// Full-window layer that swallows the mouse. The topmost one also owns the keyboard.
fn modal_layer(app: &FmApp, layer: Layer, context: &'static str, scrim: bool, cx: &App) -> Div {
    let mut el = div().absolute().inset_0().occlude().flex().items_center().justify_center();
    if scrim {
        el = el.bg(theme(cx).scrim());
    }
    if top_layer(app) == Some(layer) {
        let mut key_context = KeyContext::default();
        key_context.add(context);
        // Disables the list's letter keys (`Fm && !TextInput`) — see the module doc.
        key_context.add("TextInput");
        el = el.key_context(key_context).track_focus(&app.overlays.focus);
    }
    el
}

/// Put keyboard focus where it belongs: the topmost modal layer, or else the file list.
fn refocus(app: &FmApp, window: &mut Window) {
    if top_layer(app).is_some() {
        app.overlays.focus.focus(window);
    } else {
        app.focus_list(window);
    }
}

/// The box of a dialog, `width` px wide, with its content already in `content`. Clicks in it
/// do not reach the scrim's "click outside" handler.
fn card(width: f32, content: Div, cx: &App) -> Div {
    let t = theme(cx);
    card_frame(cx)
        .w(px(width))
        .max_w(relative(0.94))
        .occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(content)
        .child(lit_border(f32::from(t.radius_panel), cx))
}

/// Fill and corners of a card; its last child must be `lit_border`.
fn card_frame(cx: &App) -> Div {
    let t = theme(cx);
    div()
        .relative()
        .bg(t.surface)
        .border_1()
        .border_color(gpui::transparent_black())
        .rounded(t.radius_panel)
        .text_color(t.fg)
}

/// Height over which the light on the top edge of a card fades out.
const EDGE_FALL: f32 = 90.;

/// The whole border of a card, its top edge lit: white along the top, fading down the sides. Add it
/// as the last child of a `relative()` box with corners of `radius` px, a 1px border in
/// `transparent_black()` (it keeps the room) and no `overflow_hidden()`:
/// GPUI paints a box's own border over its children, so the visible one has to be a child.
fn lit_border(radius: f32, cx: &App) -> Div {
    let t = theme(cx);
    let light = t.fg_strong;
    let at = |y: f32| if y < 1. { light } else { alpha(light, 0.55 * (1. - (y - 2.).max(0.) / (EDGE_FALL - 2.))) };
    // One colour per border, so the corners are cut into slices that get darker.
    let cuts = [0., 1., 2., 4., 7., 10., radius.max(11.)];
    let slices = cuts.windows(2).map(|cut| {
        let (top, bottom) = (cut[0], cut[1]);
        div().absolute().left_0().right_0().top(px(top)).h(px(bottom - top)).overflow_hidden().child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(-top))
                // Corners are never rounder than half the height.
                .h(px(radius * 2.))
                .border_t_1()
                .border_l_1()
                .border_r_1()
                .border_color(at((top + bottom - 1.) / 2.))
                .rounded_t(px(radius)),
        )
    });
    let side = || {
        let from = cuts[cuts.len() - 1];
        div().absolute().top(px(from)).h(px(EDGE_FALL - from)).w(px(1.)).bg(linear_gradient(
            180.,
            linear_color_stop(at(from), 0.),
            linear_color_stop(alpha(light, 0.), 1.),
        ))
    };
    let whole = || div().absolute().top(px(-1.)).left(px(-1.)).right(px(-1.)).bottom(px(-1.));
    whole()
        .child(div().size_full().border_1().border_color(t.frame).rounded(px(radius)))
        // A card lower than the fall ends the light at its bottom corners.
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bottom(px(radius))
                .overflow_hidden()
                .children(slices)
                .child(side().left_0())
                .child(side().right_0()),
        )
}

/// A dialog that has just opened: the layer fades in while the card comes up by 8 px.
fn present(layer: Div, card: Div, id: (&'static str, u64)) -> AnyElement {
    let motion = || Animation::new(Duration::from_millis(theme::DUR_FAST)).with_easing(ease_standard);
    let card = card.with_animation((id.0, id.1 * 2 + 1), motion(), |el, delta| el.top(px(8. * (1. - delta))));
    layer.child(card).with_animation((id.0, id.1 * 2), motion(), |el, delta| el.opacity(delta)).into_any_element()
}

// ── public hooks ─────────────────────────────────────────────────────────────

/// Open a context menu at a window position; it moves to stay inside the window. For one file
/// or folder: `MenuTarget::Entry(path)`.
pub fn open_context_menu(
    app: &mut FmApp,
    target: MenuTarget,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<FmApp>,
) {
    menu::open(app, target, position, window, cx);
}

/// Whether a context menu is open. Hover tooltips underneath it are suppressed while true.
pub fn menu_open(app: &FmApp) -> bool {
    app.overlays.menu.is_some()
}

/// `?`: the keys sheet.
pub fn act_key_hints(app: &mut FmApp, _: &KeyHints, window: &mut Window, cx: &mut Context<FmApp>) {
    app.overlays.key_hints = !app.overlays.key_hints;
    app.overlays.next_seq();
    refocus(app, window);
    cx.notify();
}

/// Ask before deleting `paths` for good (`shift+d`).
pub fn confirm_delete(app: &mut FmApp, paths: Vec<PathBuf>, window: &mut Window, cx: &mut Context<FmApp>) {
    app.overlays.confirm = Some(paths);
    app.overlays.next_seq();
    refocus(app, window);
    cx.notify();
}

/// Show / hide the jobs card: the link in the footer (and the count on a tab) opens it again.
pub fn toggle_jobs_panel(app: &mut FmApp, cx: &mut Context<FmApp>) {
    app.overlays.jobs_minimised = !app.overlays.jobs_minimised;
    cx.notify();
}

/// A new job brings the panel back.
pub(crate) fn on_job_started(app: &mut FmApp, cx: &mut Context<FmApp>) {
    app.overlays.jobs_minimised = false;
    cx.notify();
}

/// `esc` cascade: close the topmost overlay. Return true if one was open.
pub fn cancel(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> bool {
    match top_layer(app) {
        Some(Layer::Menu) => app.overlays.menu = None,
        Some(Layer::KeyHints) => app.overlays.key_hints = false,
        Some(Layer::Properties) => app.overlays.properties = None,
        Some(Layer::Confirm) => app.overlays.confirm = None,
        Some(Layer::Conflict) => {
            // Cancelling the question cancels the whole job.
            app.overlays.conflict.renaming = false;
            if let Some(job_id) = dialogs::current_conflict(app).map(|(job, _)| job.id) {
                ops::cancel_job(app, job_id, cx);
            }
        }
        None if jobs_panel_visible(app) => app.overlays.jobs_minimised = true,
        None => return false,
    }
    refocus(app, window);
    cx.notify();
    true
}

/// Zero or more absolutely-positioned layers, bottom to top.
pub fn render(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> Vec<AnyElement> {
    dialogs::sync_conflict_ui(app);

    // Dialogs can appear and disappear without a window at hand (a worker asks, a job
    // ends): reconcile keyboard focus here.
    let ours = app.overlays.focus.is_focused(window) || app.overlays.rename_input.read(cx).is_focused(window);
    match top_layer(app) {
        Some(_) if !ours => app.overlays.focus.focus(window),
        None if ours => app.focus_list(window),
        _ => {}
    }

    let mut layers = Vec::new();
    layers.extend(render_jobs(app, window, cx));
    layers.extend(render_toast(app, window, cx));
    layers.extend(dialogs::render_conflict(app, window, cx));
    layers.extend(dialogs::render_confirm(app, cx));
    layers.extend(dialogs::render_properties(app, cx));
    layers.extend(render_key_hints(app, window, cx));
    layers.extend(menu::render(app, window, cx));
    layers
}

// ── toasts ───────────────────────────────────────────────────────────────────

/// Show a toast (replaces the current one). Auto-dismisses after 5 s, 8 s with actions.
pub fn show_toast(app: &mut FmApp, toast: Toast, cx: &mut Context<FmApp>) {
    let seq = app.overlays.next_seq();
    let secs = if toast.open.is_some() || toast.undo.is_some() { 8 } else { 5 };
    app.overlays.toast = Some((seq, toast));
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(Duration::from_secs(secs)).await;
        this.update(cx, |app, cx| {
            if app.overlays.toast.as_ref().is_some_and(|(s, _)| *s == seq) {
                app.overlays.toast = None;
                cx.notify();
            }
        })
        .ok();
    })
    .detach();
    cx.notify();
}

/// Start the user's terminal (`$TERMINAL`, else the first one installed) in `dir`.
pub fn open_terminal(app: &mut FmApp, dir: &std::path::Path, cx: &mut Context<FmApp>) {
    menu::open_terminal(app, dir, cx);
}

/// Open a file the way `Enter` does: text in nvim and pictures in imv when they are installed,
/// unless the user chose another default application; everything else with the default one.
pub fn open_file(app: &mut FmApp, path: &std::path::Path, cx: &mut Context<FmApp>) {
    menu::open_file(app, path, cx);
}

/// Say that `count` paths are on the clipboard now.
pub fn path_copied(app: &mut FmApp, count: usize, cx: &mut Context<FmApp>) {
    toast(app, if count == 1 { "Path copied".to_string() } else { format!("{count} paths copied") }, cx);
}

/// Pack `paths` into a `.tar.zst` next to them.
pub fn compress(app: &mut FmApp, paths: Vec<PathBuf>, cx: &mut Context<FmApp>) {
    menu::compress(app, paths, cx);
}

/// `tar` is installed, so [`compress`] can work.
pub fn can_compress(app: &FmApp) -> bool {
    app.overlays.caps.tar
}

/// Plain confirmation toast: "3 files copied to clipboard".
pub fn toast(app: &mut FmApp, text: impl Into<SharedString>, cx: &mut Context<FmApp>) {
    show_toast(app, Toast { text: text.into(), error: false, open: None, undo: None }, cx);
}

/// Failure toast.
pub fn toast_error(app: &mut FmApp, text: impl Into<SharedString>, cx: &mut Context<FmApp>) {
    show_toast(app, Toast { text: text.into(), error: true, open: None, undo: None }, cx);
}

fn render_toast(app: &FmApp, window: &Window, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let (seq, toast) = app.overlays.toast.as_ref()?;
    let bottom = above_footer(app);
    let t = theme(cx).clone();

    let mut bar = div()
        .occlude()
        .h(px(40.))
        .max_w(relative(0.9))
        .pl(px(14.))
        .pr(px(8.))
        .flex()
        .items_center()
        .gap(px(14.))
        .bg(t.surface)
        .border_1()
        .border_color(t.frame)
        .rounded(t.radius_control)
        .text_size(px(theme::TEXT_SMALL))
        .line_height(px(19.))
        .text_color(t.fg_strong)
        .when(toast.error, |d| d.child(icon(Icon::Info, 16.).text_color(t.fg_muted)))
        .child(div().min_w_0().truncate().child(toast.text.clone()));
    if toast.open.is_some() {
        bar = bar.child(link("toast-open", "Open", cx).flex_none().on_click(cx.listener(|app, _, _, cx| {
            if let Some((_, Toast { open: Some((dir, item)), .. })) = app.overlays.toast.take() {
                if app.cwd() != dir {
                    app.navigate(dir, cx);
                }
                if let Some(item) = item {
                    app.reload_and_focus(item, false, cx);
                }
            }
            cx.notify();
        })));
    }
    if toast.undo.is_some() {
        bar = bar.child(link("toast-undo", "Undo", cx).flex_none().on_click(cx.listener(|app, _, _, cx| {
            if let Some((_, Toast { undo: Some(op), .. })) = app.overlays.toast.take() {
                ops::undo(app, op, cx);
            }
            cx.notify();
        })));
    }
    bar = bar.child(icon_button_sized("toast-close", Icon::Close, 26., 14., cx).on_click(cx.listener(|app, _, _, cx| {
        app.overlays.toast = None;
        cx.notify();
    })));

    // Beside the jobs card where there is room for both.
    let beside = jobs_card_visible(app) && f32::from(window.viewport_size().width) >= 900.;
    let left = if beside { JOBS_LEFT + JOBS_W + 12. } else { 0. };
    Some(
        div()
            .absolute()
            .left(px(left))
            .right_0()
            .bottom(px(bottom))
            .flex()
            .justify_center()
            .child(bar)
            .with_animation(
                ("toast", *seq),
                Animation::new(Duration::from_millis(theme::DUR_FAST)).with_easing(ease_standard),
                move |el, delta| el.opacity(delta).bottom(px(bottom - 8. * (1. - delta))),
            )
            .into_any_element(),
    )
}

/// The jobs card: 440 wide, 24 from the left edge of the window.
const JOBS_W: f32 = 440.;
const JOBS_LEFT: f32 = 24.;

// ── jobs card ───────────────────────────────────────────────────────────────

/// Jobs worth showing: not finished, and running for longer than a blink.
pub fn panel_jobs(app: &FmApp) -> impl Iterator<Item = &Job> {
    app.ops.jobs.iter().filter(|j| !j.is_finished() && j.started.elapsed() >= JOB_PANEL_DELAY)
}

fn jobs_panel_visible(app: &FmApp) -> bool {
    !app.overlays.jobs_minimised && panel_jobs(app).next().is_some()
}

/// The card gives way while a job asks its question in the middle of the window.
fn jobs_card_visible(app: &FmApp) -> bool {
    jobs_panel_visible(app) && dialogs::current_conflict(app).is_none()
}

/// `abcdefghij` → `abc…hij` when longer than `max` characters.
fn truncate_middle(text: &str, max: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max || max < 3 {
        return text.to_string();
    }
    let head = (max - 1) / 2;
    let tail = max - 1 - head;
    let mut out: String = chars[..head].iter().collect();
    out.push('…');
    out.extend(&chars[chars.len() - tail..]);
    out
}

/// `12 s left`, `1 min 40 s left`, `2 h 5 min left`.
pub fn format_eta(eta: Duration) -> String {
    let secs = eta.as_secs().max(1);
    if secs < 60 {
        format!("{secs} s left")
    } else if secs < 3600 {
        format!("{} min {} s left", secs / 60, secs % 60)
    } else {
        format!("{} h {} min left", secs / 3600, secs % 3600 / 60)
    }
}

/// `0.9 of 1.6G`: `done` in the unit of `total`.
fn format_progress(done: u64, total: u64) -> String {
    let whole = format_size(total);
    let shift = match whole.as_bytes().last() {
        Some(b'K') => 10,
        Some(b'M') => 20,
        Some(b'G') => 30,
        Some(b'T') => 40,
        _ => return format!("{done} of {whole}"),
    };
    let part = done as f64 / (1u64 << shift) as f64;
    if part >= 9.95 { format!("{part:.0} of {whole}") } else { format!("{part:.1} of {whole}") }
}

/// What a job is doing now: the left and the right end of its last line.
fn job_state_text(job: &Job) -> (String, String) {
    let progress = || {
        if job.total_bytes > 0 {
            format_progress(job.done_bytes, job.total_bytes)
        } else {
            format!("{} of {}", job.done_files, ops::plural(job.total_files, "file"))
        }
    };
    match job.state {
        JobState::Scanning => ("Counting files".into(), String::new()),
        JobState::Paused => (format!("Paused at {:.0}%", (job.fraction() * 100.).floor()), String::new()),
        JobState::WaitingConflict => ("Waiting for an answer".into(), String::new()),
        _ if job.speed >= 1. => (
            format!("{} a second, {}", format_size(job.speed as u64), progress()),
            job.eta.map(format_eta).unwrap_or_default(),
        ),
        _ => (progress(), String::new()),
    }
}

fn render_jobs(app: &FmApp, window: &Window, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    if !jobs_card_visible(app) {
        return None;
    }
    let t = theme(cx).clone();
    let jobs: Vec<&Job> = panel_jobs(app).collect();
    let count = jobs.len();
    let small = || div().text_size(px(theme::TEXT_SMALL)).line_height(px(19.));

    let mut list = div().id("jobs-list").flex().flex_col().max_h(px(448.)).overflow_y_scroll();
    for job in jobs {
        let id = job.id;
        let paused = job.state == JobState::Paused;
        let route = format!(
            "{} to {}",
            truncate_middle(&display_path(&job.from), 30),
            truncate_middle(&display_path(&job.to), 30)
        );
        let (left, right) = job_state_text(job);
        let (from, to) = (job.bar_from, job.bar_to);

        list = list.child(
            div()
                .flex()
                .flex_col()
                .flex_none()
                .pt(px(12.))
                .px(px(20.))
                .pb(px(16.))
                .border_t_1()
                .border_color(t.line)
                .child(
                    div()
                        .h(px(21.))
                        .flex()
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(t.fg_strong)
                                .child(job.title.clone()),
                        )
                        .child(
                            icon_button_sized(("job-pause", id), if paused { Icon::Play } else { Icon::Pause }, 34., 16., cx)
                                .on_click(cx.listener(move |app, _, _, cx| ops::toggle_pause(app, id, cx))),
                        )
                        .child(
                            icon_button_sized(("job-cancel", id), Icon::Close, 34., 16., cx)
                                .mr(px(-8.))
                                .on_click(cx.listener(move |app, _, _, cx| ops::cancel_job(app, id, cx))),
                        ),
                )
                .child(small().truncate().text_color(t.fg_subtle).child(route))
                .child(
                    div().relative().h(px(2.)).flex_none().mt(px(12.)).mb(px(10.)).bg(t.frame).child(
                        div()
                            .absolute()
                            .left_0()
                            .top_0()
                            .bottom_0()
                            .bg(linear_gradient(
                                90.,
                                linear_color_stop(alpha(t.accent, 0.25), 0.),
                                linear_color_stop(t.accent, 1.),
                            ))
                            .with_animation(
                                ElementId::Name(format!("job-bar-{id}-{}", job.bar_gen).into()),
                                Animation::new(Duration::from_millis(150)),
                                move |el, delta| el.w(relative(from + (to - from) * delta)),
                            ),
                    ),
                )
                .child(small().flex().text_color(t.fg_muted).child(div().flex_1().child(left)).child(right)),
        );
    }

    let width = JOBS_W.min(f32::from(window.viewport_size().width) - 2. * JOBS_LEFT);
    Some(
        card_frame(cx)
            .absolute()
            .left(px(JOBS_LEFT))
            .bottom(px(above_footer(app)))
            .w(px(width))
            .occlude()
            .child(
                div()
                    .px(px(20.))
                    .pt(px(16.))
                    .pb(px(8.))
                    .text_size(px(theme::TEXT_HEADING))
                    .line_height(px(23.))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(t.fg_strong)
                    .child(ops::plural(count as u64, "job")),
            )
            .child(list)
            .child(lit_border(f32::from(t.radius_panel), cx))
            .into_any_element(),
    )
}

// ── keys sheet ───────────────────────────────────────────────────────────────

/// What a key does, how the key is written, and its bindings in actions.rs.
type Key = (&'static str, &'static str, &'static [&'static str]);

/// Every binding of actions.rs, read down the columns (a test compares the two).
const KEYS: [Key; 38] = [
    ("Open", "Enter, L", &["enter", "l"]),
    ("Quick Look", "Space", &["space"]),
    ("Up, down", "↑ ↓, K J", &["up", "down", "k", "j"]),
    ("Up a folder", "H, -, Backspace", &["h", "-", "backspace"]),
    ("Out, in; across a grid", "← →", &["left", "right"]),
    ("First, last", "Home End", &["home", "end"]),
    ("A page up, down", "PgUp PgDn", &["pageup", "pagedown"]),
    ("Select", "Insert", &["insert"]),
    ("Select a run", "Shift+↑ ↓", &["shift-up", "shift-down"]),
    ("Select all", "Ctrl+A", &["ctrl-a"]),
    ("Rename", "R, F2", &["r", "f2"]),
    ("Copy, cut, paste", "Y X P", &["y", "x", "p"]),
    ("Copy path", "Ctrl+C", &["ctrl-c"]),
    ("Move to trash", "D, Del", &["d", "delete"]),
    ("Delete for good", "Shift+D, Shift+Del", &["shift-d", "shift-delete"]),
    ("Filter", "/", &["/"]),
    ("Search inside", "Ctrl+/", &["ctrl-/"]),
    ("Type a path", "Ctrl+L", &["ctrl-l"]),
    ("New tab", "Ctrl+T", &["ctrl-t"]),
    ("Close tab", "Ctrl+W", &["ctrl-w"]),
    ("Next tab", "Ctrl+Tab", &["ctrl-tab"]),
    ("Previous tab", "Ctrl+Shift+Tab", &["ctrl-shift-tab"]),
    ("List or grid", "V", &["v"]),
    ("Hidden files", ".", &["."]),
    ("Sort", "S", &["s"]),
    ("Preview", "Z", &["z"]),
    ("Back, forward", "Alt+← →", &["alt-left", "alt-right"]),
    ("Home, trash", "G H, G T", &["g h", "g t"]),
    ("Dotfiles", "G D", &["g d"]),
    ("Extract", "E", &["e"]),
    ("Terminal here", "T, F4", &["t", "f4"]),
    ("Pin folder", "Ctrl+D", &["ctrl-d"]),
    ("Read again", "F5, Ctrl+R", &["f5", "ctrl-r"]),
    ("Quick Look, full window", "F", &["f"]),
    ("Other theme", "Ctrl+Shift+T", &["ctrl-shift-t"]),
    ("Close, one step back", "Esc", &["escape"]),
    ("This sheet", "?", &["?", "shift-/"]),
    ("Quit", "Ctrl+Q", &["ctrl-q"]),
];

/// Only does something while picking a file for another application.
const PICKER_KEY: Key = ("Choose", "Ctrl+Enter", &["ctrl-enter"]);

fn render_key_hints(app: &FmApp, window: &Window, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    if !app.overlays.key_hints {
        return None;
    }
    let t = theme(cx).clone();
    let close = |app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>| {
        app.overlays.key_hints = false;
        refocus(app, window);
        cx.notify();
    };

    let mut keys = KEYS.to_vec();
    if app.picker.is_some() {
        keys.push(PICKER_KEY);
    }
    let view = window.viewport_size();
    let inner = (f32::from(view.width) * 0.94).min(860.) - 58.;
    let columns = if inner >= 700. {
        3
    } else if inner >= 440. {
        2
    } else {
        1
    };
    let per_column = keys.len().div_ceil(columns);
    let mut grid = div()
        .id("keys-grid")
        .flex()
        .items_start()
        .gap(px(40.))
        // What is left of the window after the title and the padding.
        .max_h(px((f32::from(view.height) - 24. - 28. - 41. - 48.).max(120.)))
        .overflow_y_scroll();
    for column in keys.chunks(per_column) {
        grid = grid.child(div().flex_1().min_w_0().flex().flex_col().children(column.iter().map(|(what, key, _)| {
            div()
                .h(px(30.))
                .flex_none()
                .flex()
                .items_center()
                .gap(px(12.))
                .text_size(px(theme::TEXT_SMALL))
                .line_height(px(19.))
                .text_color(t.fg_muted)
                .child(div().flex_1().min_w_0().truncate().child(*what))
                .child(keycap(*key, cx).text_color(t.fg))
        })));
    }

    let content = div().pt(px(24.)).px(px(28.)).pb(px(28.)).child(title("Which key?", cx).mb(px(8.))).child(grid);
    let layer = modal_layer(app, Layer::KeyHints, "FmKeyHints", true, cx)
        // Any key or click closes it.
        .on_key_down(cx.listener(move |app, _, window, cx| {
            cx.stop_propagation();
            close(app, window, cx)
        }))
        .on_any_mouse_down(cx.listener(move |app, _, window, cx| close(app, window, cx)));
    Some(present(layer, card(860., content, cx), ("key-hints", app.overlays.seq)))
}

/// Put a tag on every item, or take it off, and say so. `name` is a stored tag name.
fn set_tag(app: &mut FmApp, paths: &[PathBuf], name: &'static str, on: bool, cx: &mut Context<FmApp>) {
    for path in paths {
        if on {
            crate::sidebar::add_tag(app, path, name, cx);
        } else {
            crate::sidebar::remove_tag(app, path, name, cx);
        }
    }
    let (what, tag) = (ops::describe(paths), tag_label(name));
    toast(app, if on { format!("Tagged {what} {tag}") } else { format!("Took {tag} off {what}") }, cx);
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::*;

    #[test]
    fn the_sheet_lists_every_binding() {
        let bound: BTreeSet<&str> = include_str!("actions.rs")
            .split("KeyBinding::new(\"")
            .skip(1)
            .filter_map(|rest| rest.split('"').next())
            .collect();
        let listed: BTreeSet<&str> =
            KEYS.iter().chain([&PICKER_KEY]).flat_map(|(_, _, keys)| keys.iter().copied()).collect();
        assert_eq!(bound, listed);
    }

    #[test]
    fn progress_shares_the_unit() {
        assert_eq!(format_progress(966_367_642, 1_717_986_918), "0.9 of 1.6G");
        assert_eq!(format_progress(0, 14 << 20), "0.0 of 14M");
        assert_eq!(format_progress(12 << 20, 14 << 20), "12 of 14M");
        assert_eq!(format_progress(3, 900), "3 of 900B");
    }

    #[test]
    fn long_paths_lose_their_middle() {
        assert_eq!(truncate_middle("abcdefghij", 7), "abc…hij");
        assert_eq!(truncate_middle("short", 7), "short");
    }
}
