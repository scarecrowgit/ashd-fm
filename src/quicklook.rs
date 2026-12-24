//! Quick Look: a card over the whole window with the file under the cursor in it, by file type.
//! Content comes from `app.preview.data`.
//!
//! OWNER: quicklook agent.
//!
//! Focus never moves here: the list keeps it, the shell routes the arrow keys to the cursor
//! and `on_cursor_changed` / the preview loader re-render us with the new body.
//!
//! Animations are time-based (state holds `Instant`s, `render` asks for another frame while
//! something is moving) instead of `with_animation`, because enter / exit / full window
//! overlap and all of them act on the same rectangle.

use std::{
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, Bounds, ClickEvent, Context, Div, FontWeight, MouseButton, MouseDownEvent, ObjectFit, Pixels,
    ScrollHandle, ScrollStrategy, SharedString, Size, Task, UniformListScrollHandle, Window, canvas, div, fill, img, linear_color_stop,
    linear_gradient, point, prelude::*, px, relative, size, uniform_list,
};

use crate::{
    actions::{ToggleFullscreen, ToggleQuickLook},
    app::{FmApp, LoadState},
    fs_model::{self, Entry, FileType},
    icons::{Icon, icon},
    ops,
    preview::{code_font, code_rows, extract_here, facts, heading, item_row, styled_line},
    preview_content::{MdBlock, PreviewBody, PreviewData, can_extract, count},
    theme::{self, Theme, theme},
    ui::{self, ButtonKind, TextTip},
};

// ── geometry & motion ────────────────────────────────────────────────────────
const PANEL: Size<f32> = Size { width: 920., height: 760. };
/// Room left around the card (both sides together), and what a small window keeps of it.
const MARGIN: f32 = 96.;
const MARGIN_SMALL: f32 = 32.;
/// Below this the margins give way before the card does.
const PANEL_MIN: f32 = 480.;
/// Distance to the window edge when it fills the window.
const INSET_FULL: f32 = 16.;
const HEADER_H: f32 = 56.;
const FOOTER_H: f32 = 44.;
/// A narrower card has no room for the keys in its footer.
const KEYS_MIN_W: f32 = 460.;
/// The card comes up by this much while it fades in.
const RISE: f32 = 8.;

const ENTER_MS: u64 = theme::DUR_FAST;
const EXIT_MS: u64 = 100;
const FULL_MS: u64 = theme::DUR_BASE;
/// A body that has been stale for longer than this is dimmed (shorter loads never flicker).
const STALE_DIM_MS: u64 = 120;

const ROW_H: f32 = 34.;
const ROW_INDENT: f32 = 22.;
const CHECKER: f32 = 20.;

pub struct QuickLookState {
    pub open: bool,
    pub fullscreen: bool,
    opened_at: Instant,
    /// Set while the 100 ms exit fade runs (`open` is already false).
    closing_at: Option<Instant>,
    close_task: Option<Task<()>>,
    /// Full-window amount (0 = the card, 1 = the whole window) at `full_at`; it animates towards `fullscreen`.
    full_from: f32,
    full_at: Instant,
    /// What the body currently shows. Kept while the preview of a newer cursor entry loads.
    shown: Option<Arc<PreviewData>>,
    stale_since: Option<Instant>,
    scroll: ScrollHandle,
    list_scroll: UniformListScrollHandle,
}

impl QuickLookState {
    pub fn new(_window: &mut Window, cx: &mut Context<FmApp>) -> Self {
        // Off the main thread: it walks `PATH`.
        cx.background_spawn(async { TOOLS.get_or_init(Tools::find); }).detach();
        let now = Instant::now();
        QuickLookState {
            open: false,
            fullscreen: false,
            opened_at: now,
            closing_at: None,
            close_task: None,
            full_from: 0.,
            full_at: now,
            shown: None,
            stale_since: None,
            scroll: ScrollHandle::new(),
            list_scroll: UniformListScrollHandle::new(),
        }
    }

    /// The shell adds the `QuickLook` key context and routes ←/→ to the cursor while this is true.
    /// False as soon as the exit fade starts.
    pub fn is_open(&self) -> bool {
        self.open
    }

    fn full_amount(&self, now: Instant) -> f32 {
        let target = if self.fullscreen { 1. } else { 0. };
        self.full_from + (target - self.full_from) * theme::ease_standard(progress(self.full_at, now, FULL_MS))
    }

    fn reset_scroll(&self) {
        self.scroll.set_offset(point(px(0.), px(0.)));
        self.list_scroll.0.borrow().base_handle.set_offset(point(px(0.), px(0.)));
        self.list_scroll.scroll_to_item(0, ScrollStrategy::Top);
    }
}

fn progress(since: Instant, now: Instant, ms: u64) -> f32 {
    (now.saturating_duration_since(since).as_secs_f32() * 1000. / ms as f32).clamp(0., 1.)
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

// ── actions ──────────────────────────────────────────────────────────────────

/// `space` / eye button.
pub fn act_toggle(app: &mut FmApp, _: &ToggleQuickLook, _window: &mut Window, cx: &mut Context<FmApp>) {
    if app.quicklook.open {
        close(app, cx);
    } else if app.cursor_entry().is_some() {
        let now = Instant::now();
        let ql = &mut app.quicklook;
        ql.open = true;
        ql.fullscreen = false;
        ql.opened_at = now;
        ql.closing_at = None;
        ql.close_task = None;
        ql.full_from = 0.;
        ql.full_at = now;
        ql.shown = None;
        ql.stale_since = None;
        ql.reset_scroll();
        cx.notify();
    }
}

/// `f` while open.
pub fn act_fullscreen(app: &mut FmApp, _: &ToggleFullscreen, _window: &mut Window, cx: &mut Context<FmApp>) {
    toggle_fullscreen(app, cx);
}

fn toggle_fullscreen(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let ql = &mut app.quicklook;
    if !ql.open {
        return;
    }
    let now = Instant::now();
    ql.full_from = ql.full_amount(now);
    ql.full_at = now;
    ql.fullscreen = !ql.fullscreen;
    cx.notify();
}

/// Start the exit fade; the layer is removed when it ends.
fn close(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let ql = &mut app.quicklook;
    if !ql.open {
        return;
    }
    ql.open = false;
    ql.closing_at = Some(Instant::now());
    ql.close_task = Some(cx.spawn(async move |this, cx| {
        cx.background_executor().timer(Duration::from_millis(EXIT_MS)).await;
        this.update(cx, |this, cx| {
            let ql = &mut this.quicklook;
            ql.closing_at = None;
            ql.fullscreen = false;
            ql.full_from = 0.;
            ql.shown = None;
            ql.stale_since = None;
            cx.notify();
        })
        .ok();
    }));
    cx.notify();
}

/// `↵` while open: run the primary action and close. Return false when Quick Look is closed
/// (the shell then does the normal open).
pub fn open_primary(app: &mut FmApp, cx: &mut Context<FmApp>) -> bool {
    if !app.quicklook.is_open() {
        return false;
    }
    let entry = app.cursor_entry().cloned();
    let kind = entry.as_ref().map(|e| primary_kind(e, app.preview.data.as_deref()));
    close(app, cx);
    if let (Some(entry), Some(kind)) = (entry, kind) {
        run_primary(app, entry, kind, cx);
    }
    true
}

/// Do what the primary button says for `entry` (Quick Look's, or the details pane's).
pub fn run_primary(app: &mut FmApp, entry: Entry, kind: Primary, cx: &mut Context<FmApp>) {
    match kind {
        Primary::Folder => app.navigate(entry.path, cx),
        Primary::Editor => spawn_or_open(editor_commands(&entry.path), entry.path, cx),
        Primary::Image => {
            let mut imv = Command::new("imv");
            imv.arg(&entry.path);
            spawn_or_open(vec![imv], entry.path, cx)
        }
        Primary::Archive => extract_here(app, entry.path, cx),
        Primary::Other => ops::open_external(&entry.path, cx),
    }
}

/// `esc` cascade. Return true if Quick Look was open and is now closing.
pub fn cancel(app: &mut FmApp, _window: &mut Window, cx: &mut Context<FmApp>) -> bool {
    if app.quicklook.open {
        close(app, cx);
        true
    } else {
        false
    }
}

/// The cursor moved: the panel keeps its size, only the body swaps (no re-enter animation).
pub fn on_cursor_changed(app: &mut FmApp, cx: &mut Context<FmApp>) {
    if app.quicklook.open {
        cx.notify();
    }
}

// ── primary action ───────────────────────────────────────────────────────────

/// The programs a button may name, looked up once.
struct Tools {
    nvim: bool,
    imv: bool,
}

static TOOLS: OnceLock<Tools> = OnceLock::new();

impl Tools {
    fn find() -> Self {
        Tools { nvim: in_path("nvim"), imv: in_path("imv") }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Primary {
    Folder,
    Editor,
    Image,
    Archive,
    Other,
}

impl Primary {
    /// Names the program only when it is there; without it the file opens in the default one.
    pub fn label(self) -> &'static str {
        let has = |tool: fn(&Tools) -> bool| TOOLS.get().is_none_or(tool);
        match self {
            Primary::Editor if has(|t| t.nvim) => "Open in nvim",
            Primary::Image if has(|t| t.imv) => "Open in imv",
            Primary::Archive => "Extract here",
            _ => "Open",
        }
    }
}

/// What the primary button does for `entry`; the loaded preview (if it is this entry's)
/// refines the guess made from the file name.
pub fn primary_kind(entry: &Entry, data: Option<&PreviewData>) -> Primary {
    if entry.is_dir {
        return Primary::Folder;
    }
    let by_type = match entry.file_type {
        FileType::Folder => Primary::Folder,
        FileType::Text | FileType::Code | FileType::Markdown => Primary::Editor,
        FileType::Image => Primary::Image,
        FileType::Archive if can_extract(&entry.path) => Primary::Archive,
        _ => Primary::Other,
    };
    match data.filter(|d| d.entry.path == entry.path).map(|d| &d.body) {
        Some(PreviewBody::Text { .. } | PreviewBody::Markdown { .. }) => Primary::Editor,
        Some(PreviewBody::Image { .. }) => Primary::Image,
        Some(PreviewBody::Archive { .. }) => Primary::Archive,
        // Not text after all. An archive we cannot list can still be unpacked (7z, rar).
        Some(PreviewBody::Other { .. }) if by_type == Primary::Editor => Primary::Other,
        _ => by_type,
    }
}

/// `$TERMINAL -e nvim <path>`, then the usual suspects.
fn editor_commands(path: &Path) -> Vec<Command> {
    let mut terminals: Vec<Vec<String>> = Vec::new();
    if let Ok(term) = std::env::var("TERMINAL") {
        let words: Vec<String> = term.split_whitespace().map(str::to_owned).collect();
        if !words.is_empty() {
            terminals.push(words);
        }
    }
    terminals.extend(["foot", "kitty", "alacritty", "wezterm"].map(|t| vec![t.to_owned()]));
    terminals
        .into_iter()
        .map(|words| {
            let mut cmd = Command::new(&words[0]);
            cmd.args(&words[1..]);
            if words[0].rsplit('/').next() == Some("wezterm") {
                cmd.args(["start", "--"]);
            } else {
                cmd.arg("-e");
            }
            cmd.arg("nvim").arg(path);
            cmd
        })
        .collect()
}

fn in_path(program: &str) -> bool {
    std::env::var_os("PATH").is_some_and(|paths| std::env::split_paths(&paths).any(|dir| dir.join(program).is_file()))
}

/// Start the first command that can be spawned (detached, null stdio) off the main thread;
/// if none can, open the file with the default application.
fn spawn_or_open(commands: Vec<Command>, path: PathBuf, cx: &mut Context<FmApp>) {
    let task = cx.background_spawn(async move {
        // Every editor command runs nvim inside a terminal: without nvim that terminal
        // would just flash, so go straight to the fallback.
        let needs_nvim = commands.iter().any(|c| c.get_args().any(|a| a == "nvim"));
        if needs_nvim && !in_path("nvim") {
            return false;
        }
        for mut cmd in commands {
            cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
            if let Ok(mut child) = cmd.spawn() {
                // Reap it when it exits so it does not linger as a zombie.
                std::thread::spawn(move || {
                    let _ = child.wait();
                });
                return true;
            }
        }
        false
    });
    cx.spawn(async move |this, cx| {
        if !task.await {
            this.update(cx, |_, cx| ops::open_external(&path, cx)).ok();
        }
    })
    .detach();
}

// ── render ───────────────────────────────────────────────────────────────────

/// `None` when closed; otherwise an absolutely-positioned layer covering the window.
pub fn render(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    if !app.quicklook.open && app.quicklook.closing_at.is_none() {
        return None;
    }
    let t = theme(cx).clone();
    let now = Instant::now();
    let open = app.quicklook.open;

    // ── which data the body shows ──
    let cursor = app.cursor_entry().cloned();
    let fresh = match (&app.preview.data, &cursor) {
        (Some(data), Some(entry)) if data.entry.path == entry.path => Some(data.clone()),
        _ => None,
    };
    let empty_dir = cursor.is_none() && app.tab().load == LoadState::Ready;
    let mut animating = false;
    let mut dim = false;
    {
        let ql = &mut app.quicklook;
        if let Some(data) = fresh {
            if ql.shown.as_ref().is_none_or(|s| s.entry.path != data.entry.path) {
                ql.reset_scroll();
            }
            ql.shown = Some(data);
            ql.stale_since = None;
        } else if open && !empty_dir && ql.shown.is_some() {
            let since = *ql.stale_since.get_or_insert(now);
            dim = now.saturating_duration_since(since) >= Duration::from_millis(STALE_DIM_MS);
            animating |= !dim;
        }
    }
    let ql = &app.quicklook;
    let shown = if empty_dir && open { None } else { ql.shown.clone() };

    // ── animation state ──
    let enter_p = progress(ql.opened_at, now, ENTER_MS);
    let exit_p = ql.closing_at.map(|at| progress(at, now, EXIT_MS));
    let full_p = progress(ql.full_at, now, FULL_MS);
    let enter = theme::ease_enter(enter_p);
    let fade = 1. - exit_p.map(theme::ease_exit).unwrap_or(0.);
    let full = ql.full_amount(now);
    animating |= enter_p < 1. || full_p < 1. || exit_p.is_some_and(|p| p < 1.);
    if animating {
        window.request_animation_frame();
    }

    // ── geometry ──
    let viewport = window.viewport_size();
    let (w, h) = (f32::from(viewport.width), f32::from(viewport.height));
    let fit = |window: f32, wanted: f32| wanted.min((window - MARGIN).max((window - MARGIN_SMALL).min(PANEL_MIN)));
    let panel_w = lerp(fit(w, PANEL.width), w - 2. * INSET_FULL, full).max(0.);
    let panel_h = lerp(fit(h, PANEL.height), h - 2. * INSET_FULL, full).max(0.);
    let (left, top) = (((w - panel_w) / 2.).round(), ((h - panel_h) / 2.).round());
    let body_size = size((panel_w - 2.).max(0.), (panel_h - 2. - HEADER_H - FOOTER_H).max(0.));
    let opacity = (enter * fade).clamp(0., 1.);

    // ── header ──
    // The name comes from the list at once; what is said about it must be about that file.
    let fresh = shown.as_ref().filter(|d| cursor.as_ref().is_none_or(|e| e.path == d.entry.path));
    let (ic, name, meta): (Icon, SharedString, SharedString) = match (fresh, &cursor) {
        (Some(data), _) => (data.entry.file_type.icon(), data.entry.name.clone(), data.meta.clone()),
        (None, Some(entry)) => {
            (entry.file_type.icon(), entry.name.clone(), crate::preview_content::sentence(entry, None).into())
        }
        (None, None) => (Icon::Folder, app.tab().title().into(), SharedString::default()),
    };
    let kind = cursor.as_ref().map(|e| primary_kind(e, app.preview.data.as_deref()));
    let header = div()
        .h(px(HEADER_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(12.))
        .pl(px(20.))
        .pr(px(12.))
        .border_b_1()
        .border_color(t.line)
        .child(icon(ic, 20.).text_color(t.fg_muted))
        .child(heading(name, &t))
        .child(ui::small(meta, cx).flex_1().min_w_0().truncate())
        .children(kind.map(|kind| {
            ui::button_small("ql-primary", kind.label(), ButtonKind::Secondary, cx).on_click(cx.listener(
                |this, _: &ClickEvent, _, cx| {
                    open_primary(this, cx);
                },
            ))
        }))
        .child(
            ui::icon_button("ql-copy-path", Icon::Copy, cx)
                .tooltip(|_, cx| cx.new(|_| TextTip("Copy path".into())).into())
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| this.copy_path_to_clipboard(cx))),
        )
        .child(
            ui::icon_button("ql-fullscreen", Icon::Fullscreen, cx)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| toggle_fullscreen(this, cx))),
        )
        .child(
            ui::icon_button("ql-close", Icon::Close, cx)
                .on_click(cx.listener(|this, _: &ClickEvent, _, cx| close(this, cx))),
        );

    // ── body ──
    let content = match &shown {
        Some(data) => body(data, ql, body_size, &t, cx),
        None if empty_dir => note("Nothing in it.", &t),
        None => div().into_any_element(),
    };
    let body = div()
        .flex_1()
        .min_h_0()
        .relative()
        .overflow_hidden()
        .bg(t.bg)
        .when(dim, |d| d.opacity(0.5))
        .child(content);

    // ── footer ──
    let tab = app.tab();
    let total = tab.visible.len();
    let row = if total == 0 { 0 } else { tab.cursor.min(total - 1) + 1 };
    let footer = div()
        .h(px(FOOTER_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(18.))
        .px(px(20.))
        .border_t_1()
        .border_color(t.line)
        .child(
            ui::small(format!("{} of {}", fs_model::format_count(row), fs_model::format_count(total)), cx)
                .flex_1()
                .min_w_0()
                .truncate(),
        )
        .when(panel_w >= KEYS_MIN_W, |d| {
            d.child(
                div().flex().flex_none().items_center().gap(px(6.)).child(ui::keycap("↑", cx)).child(ui::key_hint(
                    "↓",
                    "Next file",
                    6.,
                    cx,
                )),
            )
            .child(ui::key_hint("F", if app.quicklook.fullscreen { "Smaller" } else { "Full window" }, 6., cx))
            .child(ui::key_hint("Space", "Close", 6., cx))
        });

    // ── panel ──
    let panel = div()
        .id("ql-panel")
        .absolute()
        .top(px(top + RISE * (1. - enter)))
        .left(px(left))
        .w(px(panel_w))
        .h(px(panel_h))
        .occlude()
        .opacity(opacity)
        .child(
            div()
                .size_full()
                .flex()
                .flex_col()
                .bg(t.surface)
                .border_1()
                .border_color(t.frame)
                .rounded(t.radius_panel)
                .child(header)
                .child(body)
                .child(footer),
        )
        .child(lit_rim(f32::from(t.radius_panel), &t));

    let scrim = t.scrim();
    Some(
        div()
            .id("ql-layer")
            .absolute()
            .inset_0()
            .occlude()
            .bg(ui::alpha(scrim, scrim.a * enter_p * fade))
            .on_mouse_down(MouseButton::Left, cx.listener(|this, _: &MouseDownEvent, _, cx| close(this, cx)))
            .child(panel)
            .into_any_element(),
    )
}

/// The lit top edge of a card. GPUI paints the border of a box after its children, so this goes
/// over the card, not into it: `wrapper.relative().child(card).child(lit_rim(..))`
/// where the card fills the wrapper and has `border_1()` and corners of `radius` px.
fn lit_rim(radius: f32, t: &Theme) -> Div {
    /// Height over which it fades out.
    const FALL: f32 = 90.;
    let light = t.fg_strong;
    // Full light on the edge itself, about half right under it, nothing at the end of the fall.
    let at = |y: f32| match y {
        y if y < 1. => light,
        y if y < 2. => ui::alpha(light, 0.77),
        y => ui::alpha(light, 0.55 * (1. - (y - 2.) / (FALL - 2.)).max(0.)),
    };
    // A border has one colour: one slice of the rounded frame per pixel of height.
    let slice = |y: usize| {
        let y = y as f32;
        div().absolute().left_0().right_0().top(px(y)).h(px(1.)).overflow_hidden().child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(-y))
                // GPUI limits corners to half the height.
                .h(px(2. * radius + 2.))
                .border_t_1()
                .border_l_1()
                .border_r_1()
                .border_color(at(y))
                .rounded_t(px(radius)),
        )
    };
    let side = || {
        div().absolute().top(px(radius)).h(px(FALL - radius)).w(px(1.)).bg(linear_gradient(
            180.,
            linear_color_stop(at(radius), 0.),
            linear_color_stop(at(FALL), 1.),
        ))
    };
    div()
        .absolute()
        .top_0()
        .left_0()
        .right_0()
        .h(px(FALL))
        .children((0..radius.ceil() as usize).map(slice))
        .child(side().left_0())
        .child(side().right_0())
}

// ── bodies ───────────────────────────────────────────────────────────────────

fn body(data: &Arc<PreviewData>, ql: &QuickLookState, body_size: Size<f32>, t: &Theme, cx: &gpui::App) -> AnyElement {
    match &data.body {
        PreviewBody::Folder { items, .. } if items.is_empty() => note("Nothing in it.", t),
        PreviewBody::Folder { items, .. } => folder_body(data, items.len(), ql, t),
        PreviewBody::Text { .. } | PreviewBody::Markdown { .. } if data.entry.size == 0 => note("The file is empty.", t),
        PreviewBody::Text { .. } => text_body(data, ql, t),
        PreviewBody::Markdown { blocks, .. } => markdown_body(blocks, body_size.width, ql, t),
        PreviewBody::Image { path, width, height, .. } => image_body(path, *width, *height, body_size, t),
        PreviewBody::Archive { summary, packed, unpacked, partial, entries, .. } => {
            let ratio = (!partial && *unpacked > 0).then(|| *packed as f32 / *unpacked as f32);
            archive_body(data, summary, ratio, entries.len(), ql, t, cx)
        }
        PreviewBody::Other { meta } => other_body(data, meta, ql, t, cx),
        PreviewBody::Error(message) => note(message.clone(), t),
    }
}

/// A sentence in the middle instead of a body.
fn note(text: impl Into<SharedString>, t: &Theme) -> AnyElement {
    div()
        .size_full()
        .flex()
        .items_center()
        .justify_center()
        .p(px(24.))
        .text_color(t.fg_muted)
        .child(text.into())
        .into_any_element()
}

/// Rows 34 high with a sentence above them: folders and archives.
fn listing(summary: Option<SharedString>, line: Option<Div>, rows: impl IntoElement, t: &Theme) -> AnyElement {
    div()
        .size_full()
        .flex()
        .flex_col()
        .pt(px(24.))
        .px(px(28.))
        .children(summary.map(|text| div().flex_none().mb(px(16.)).truncate().text_color(t.fg_muted).child(text)))
        .children(line.map(|line| line.mb(px(18.))))
        .child(rows)
        .into_any_element()
}

// folder ─────────────────────────────────────────────────────────────────────

fn folder_body(data: &Arc<PreviewData>, shown: usize, ql: &QuickLookState, t: &Theme) -> AnyElement {
    // Only what the header does not say already.
    let hidden = data.entry.child_count.unwrap_or(0).saturating_sub(data.folder_total);
    let mut facts = Vec::new();
    if hidden > 0 {
        facts.push(format!("{} hidden", fs_model::format_count(hidden)));
    }
    if data.folder_total > shown {
        facts.push(format!("the first {} are here", fs_model::format_count(shown)));
    }
    let summary = (!facts.is_empty()).then(|| format!("{}, {}.", count(data.folder_total, "item"), facts.join(", ")).into());
    let rows = {
        let (data, t) = (data.clone(), t.clone());
        uniform_list("ql-folder", shown, move |range, _window, _cx| {
            let PreviewBody::Folder { items, .. } = &data.body else { return Vec::new() };
            range
                .filter_map(|ix| items.get(ix))
                .map(|entry| {
                    item_row(ROW_H, 0., entry.file_type.icon(), entry.name.clone(), entry.list_size(), &t).child(
                        div()
                            .w(px(76.))
                            .flex_none()
                            .flex()
                            .justify_end()
                            .text_size(px(theme::TEXT_SMALL))
                            .text_color(t.fg_subtle)
                            .child(fs_model::format_changed(entry.modified)),
                    )
                })
                .collect()
        })
        .track_scroll(ql.list_scroll.clone())
        .flex_1()
        .min_h_0()
        .w_full()
        .pb(px(24.))
    };
    listing(summary, None, rows, t)
}

// code / text ────────────────────────────────────────────────────────────────

fn text_body(data: &Arc<PreviewData>, ql: &QuickLookState, t: &Theme) -> AnyElement {
    let (count, row) = code_rows(data, 14., 23., t);
    uniform_list("ql-text", count, move |range, _window, _cx| range.map(&row).collect())
        .track_scroll(ql.list_scroll.clone())
        .size_full()
        // 22, but `uniform_list` counts the padding above its rows twice.
        .py(px(11.))
        .px(px(12.))
        .into_any_element()
}

// markdown ───────────────────────────────────────────────────────────────────

/// Space between two blocks.
fn md_gap(prev: Option<&MdBlock>, block: &MdBlock) -> f32 {
    let Some(prev) = prev else { return 0. };
    match (prev, block) {
        (MdBlock::Heading { level: 1, .. }, _) => 14.,
        (MdBlock::Heading { .. }, MdBlock::Table { .. }) => 8.,
        (MdBlock::Heading { level: 2, .. }, _) => 12.,
        (MdBlock::Heading { .. }, _) => 8.,
        (MdBlock::Paragraph { .. }, MdBlock::Heading { .. }) => 26.,
        (_, MdBlock::Heading { .. }) => 28.,
        (MdBlock::ListItem { .. }, MdBlock::ListItem { .. }) => 4.,
        (MdBlock::Rule, _) | (_, MdBlock::Rule) => 24.,
        _ => 14.,
    }
}

fn markdown_body(blocks: &[MdBlock], body_w: f32, ql: &QuickLookState, t: &Theme) -> AnyElement {
    let heading = |size: f32, line: f32| {
        div().text_size(px(size)).line_height(px(line)).font_weight(FontWeight::MEDIUM).text_color(t.fg_strong)
    };
    let prose = || div().text_size(px(16.)).line_height(relative(1.65)).text_color(t.fg_muted);
    let mono = |line: f32| div().font(code_font(t)).text_size(px(13.)).line_height(px(line));
    // Every text gets its width in px: GPUI wraps text in a shrinking box too late.
    let pad = 72f32.min(body_w * 0.08);
    let page = body_w.min(760.);
    let inner = page - 2. * pad;
    let mut column = div().w(px(page)).flex().flex_col().py(px(44.)).px(px(pad));
    let mut prev = None;
    for block in blocks {
        let el = match block {
            MdBlock::Heading { level: 1, text } => heading(40., 44.).child(text.clone()),
            MdBlock::Heading { level: 2, text } => heading(26., 31.).child(text.clone()),
            MdBlock::Heading { level: 3, text } => heading(18., 23.).child(text.clone()),
            MdBlock::Heading { text, .. } => heading(16., 23.).child(text.clone()),
            MdBlock::Paragraph { text } => prose().child(text.clone()),
            MdBlock::ListItem { depth, ordered, text } => {
                let marker: SharedString = match ordered {
                    Some(n) => format!("{n}.").into(),
                    None => "•".into(),
                };
                let indent = 22. * (*depth).min(8) as f32;
                prose()
                    .pl(px(indent))
                    .flex()
                    .items_start()
                    .child(div().w(px(22.)).flex_none().whitespace_nowrap().text_color(t.fg_subtle).child(marker))
                    .child(div().w(px(inner - indent - 22.)).child(text.clone()))
            }
            MdBlock::Code { lines, .. } => mono(20.)
                .py(px(14.))
                .px(px(16.))
                .flex()
                .flex_col()
                .overflow_hidden()
                .whitespace_nowrap()
                .border_1()
                .border_color(t.line)
                .rounded(t.radius_control)
                .text_color(t.fg)
                .children(lines.iter().map(|line| div().h(px(20.)).child(styled_line(line, t)))),
            MdBlock::Quote { text } => div()
                .flex()
                .child(div().w(px(2.)).flex_none().bg(t.frame))
                .child(prose().w(px(inner - 2.)).pl(px(16.)).child(text.clone())),
            MdBlock::Table { header, rows } => table(header, rows, inner, &mono, t),
            MdBlock::Rule => div().h(px(1.)).flex_none().bg(t.line),
        };
        column = column.child(el.flex_none().mt(px(md_gap(prev, block))));
        prev = Some(block);
    }
    div()
        .id("ql-markdown")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(&ql.scroll)
        .child(column)
        .into_any_element()
}

/// Rows with a hairline above each; the first column names things and is mono.
fn table(header: &[SharedString], rows: &[Vec<SharedString>], width: f32, mono: &impl Fn(f32) -> Div, t: &Theme) -> Div {
    const GAP: f32 = 24.;
    let columns = header.len().max(rows.iter().map(Vec::len).max().unwrap_or(0));
    let longest = |ix: usize| {
        let cells = rows.iter().filter_map(|row| row.get(ix)).chain(header.get(ix));
        cells.map(|cell| cell.chars().count()).max().unwrap_or(0) as f32
    };
    // Mono 13 is 7.8 px a character. The other columns share the rest by how much is in them.
    let first = if columns > 1 { (longest(0) * 7.8 + 1.).clamp(120., 240.).min(width / 2.) } else { width };
    let weights: Vec<f32> = (1..columns).map(|ix| longest(ix).clamp(8., 60.)).collect();
    let rest = (width - first - GAP * weights.len() as f32).max(0.);
    let total: f32 = weights.iter().sum();
    let width_of = |ix: usize| if ix == 0 { first } else { rest * weights[ix - 1] / total };
    let row = |cells: &[SharedString], head: bool| {
        div().flex().items_center().gap(px(GAP)).children(cells.iter().enumerate().map(|(ix, cell)| {
            let el = if head {
                div().text_size(px(theme::TEXT_SMALL)).line_height(px(19.)).text_color(t.fg_subtle)
            } else if ix == 0 {
                mono(20.).text_color(t.fg_strong)
            } else {
                div().text_color(t.fg_muted)
            };
            el.w(px(width_of(ix))).flex_none().child(cell.clone())
        }))
    };
    let named = header.iter().any(|cell| !cell.is_empty());
    div()
        .flex()
        .flex_col()
        .when(named, |d| d.child(row(header, true).h(px(32.))))
        .children(rows.iter().map(|cells| row(cells, false).min_h(px(44.)).py(px(8.)).border_t_1().border_color(t.line)))
}

// image ──────────────────────────────────────────────────────────────────────

/// The picture in a hairline frame of its own shape, never above 100%.
fn image_body(path: &Path, width: u32, height: u32, body: Size<f32>, t: &Theme) -> AnyElement {
    // 760 wide in the card; small windows and the full one keep less room around it.
    let pad = |space: f32, wanted: f32| wanted.min(space * 0.09);
    let (max_w, max_h) = (body.width - 2. * pad(body.width, 79.), body.height - 2. * pad(body.height, 60.));
    let known = width > 0 && height > 0;
    let (w, h) = (width as f32, height as f32);
    let zoom = ((max_w - 2.) / w).min((max_h - 2.) / h).min(1.);
    // In px and never more than that: GPUI gives an image the shape of its file, whatever the box.
    let (pic_w, pic_h) = if known { ((w * zoom).max(1.), (h * zoom).max(1.)) } else { (max_w, max_h) };
    let picture = img(path.to_path_buf()).w(px(pic_w)).h(px(pic_h)).max_w(px(pic_w)).max_h(px(pic_h)).object_fit(ObjectFit::ScaleDown).with_fallback({
        let t = t.clone();
        move || note("This picture cannot be shown.", &t)
    });
    let frame = if known {
        div()
            .relative()
            .flex_none()
            .w(px(pic_w + 2.))
            .h(px(pic_h + 2.))
            .border_1()
            .border_color(t.line)
            .child(checkerboard(t))
            .child(div().relative().size_full().child(picture))
    } else {
        div().flex().flex_none().items_center().justify_center().w(px(max_w)).h(px(max_h)).child(picture)
    };
    div().size_full().flex().items_center().justify_center().child(frame).into_any_element()
}

/// Shows through where a picture is transparent.
fn checkerboard(t: &Theme) -> impl IntoElement {
    let (dark, light) = (t.bg, t.surface_2);
    canvas(
        |_, _, _| (),
        move |bounds: Bounds<Pixels>, _, window, _| {
            window.paint_quad(fill(bounds, dark));
            // Keep the quad count bounded on huge windows by doubling the square size.
            let mut cell = CHECKER;
            let (bw, bh) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
            while (bw / cell) * (bh / cell) > 12_000. {
                cell *= 2.;
            }
            let (cols, rows) = ((bw / cell).ceil() as usize, (bh / cell).ceil() as usize);
            for row in 0..rows {
                for col in (row % 2..cols).step_by(2) {
                    let origin = bounds.origin + point(px(col as f32 * cell), px(row as f32 * cell));
                    let cell_bounds = Bounds::new(origin, size(px(cell), px(cell))).intersect(&bounds);
                    window.paint_quad(fill(cell_bounds, light));
                }
            }
        },
    )
    .absolute()
    .inset_0()
    .size_full()
}

// archive ────────────────────────────────────────────────────────────────────

/// `ratio`: packed size as a share of the unpacked one, when both are known.
fn archive_body(
    data: &Arc<PreviewData>,
    summary: &SharedString,
    ratio: Option<f32>,
    count: usize,
    ql: &QuickLookState,
    t: &Theme,
    cx: &gpui::App,
) -> AnyElement {
    let tree = {
        let (data, t) = (data.clone(), t.clone());
        uniform_list("ql-archive", count, move |range, _window, _cx| {
            let PreviewBody::Archive { entries, .. } = &data.body else { return Vec::new() };
            range
                .filter_map(|ix| entries.get(ix))
                .map(|entry| {
                    // Deep trees stop indenting before the name disappears.
                    let indent = 12. + ROW_INDENT * entry.depth.min(16) as f32;
                    item_row(ROW_H, indent, entry.file_type().icon(), entry.name.clone(), entry.size_label(), &t)
                })
                .collect()
        })
        .track_scroll(ql.list_scroll.clone())
        .flex_1()
        .min_h_0()
        .w_full()
        .pb(px(24.))
    };
    listing(Some(summary.clone()), ratio.map(|ratio| ui::share_line(ratio, cx)), tree, t)
}

// other ──────────────────────────────────────────────────────────────────────

fn other_body(
    data: &PreviewData,
    meta: &[(SharedString, SharedString)],
    ql: &QuickLookState,
    t: &Theme,
    cx: &gpui::App,
) -> AnyElement {
    div()
        .id("ql-other")
        .size_full()
        .overflow_y_scroll()
        .track_scroll(&ql.scroll)
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(24.))
        .p(px(24.))
        .child(icon(data.entry.file_type.icon(), 48.).text_color(t.fg_muted))
        .child(facts(meta, 96., t, cx).w(px(360.)).max_w_full().flex_none())
        .into_any_element()
}
