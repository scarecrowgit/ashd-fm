//! "Where did the space go?": what takes the room inside a folder, over the whole window but the
//! footer. The measuring is in `space/scan.rs`.
//!
//! For other modules: [`link`] (the styled link that opens the view), [`open`], and the action
//! `actions::WhereSpace` (the folder under the cursor, or else the current one).
//!
//! While the view is open it takes every key the list would get ([`on_key`]), so that nothing
//! happens to files nobody sees.

mod scan;

use std::{
    io,
    path::PathBuf,
    sync::{Arc, atomic::Ordering::Relaxed},
    time::{Duration, Instant},
};

use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, ElementId, FontWeight, Hsla, KeystrokeEvent, ScrollHandle,
    SharedString, Stateful, Subscription, Window, div, linear_color_stop, linear_gradient, prelude::*, px, relative,
};

use self::scan::{Child, Kind, Progress, Scan, State, Tally};
use crate::{
    actions::WhereSpace,
    app::FmApp,
    fs_model::{self, FileType, format_count, format_size},
    icons::Icon,
    theme::{self, ease_standard, theme},
    ui::{self, alpha},
};

/// Children with a segment and a row of their own; the others are "Everything else".
const BIGGEST: usize = 4;
/// Rows for children that could not be counted; more than that are summed up in one row.
const UNCOUNTED: usize = 4;
/// A scan that is done sooner never shows its progress.
const PROGRESS_DELAY: Duration = Duration::from_millis(150);
/// Opacity of the other segments while one is pointed at.
const DIM: f32 = 0.28;
/// Children of the scrolling column above the first row: headline, bar.
const ABOVE_ROWS: usize = 2;

#[derive(Default)]
pub struct SpaceState {
    /// The folder the view was opened on, then the ones gone into. Empty: the view is closed.
    levels: Vec<Level>,
    /// Row under the pointer.
    hover: Option<usize>,
    /// The lit segment, the one before it, and how often it changed (restarts the fade).
    lit: Option<usize>,
    lit_before: Option<usize>,
    lit_changes: usize,
    keys: Option<Subscription>,
}

struct Level {
    path: PathBuf,
    progress: Arc<Progress>,
    started: Instant,
    /// `None` while it is being measured.
    result: Option<io::Result<Scan>>,
    /// Row chosen with the keys.
    cursor: Option<usize>,
    scroll: ScrollHandle,
}

impl Drop for Level {
    fn drop(&mut self) {
        self.progress.cancel.store(true, Relaxed);
    }
}

impl SpaceState {
    pub fn is_open(&self) -> bool {
        !self.levels.is_empty()
    }

    fn rows(&self) -> Vec<Row> {
        match self.levels.last().and_then(|l| l.result.as_ref()) {
            Some(Ok(scan)) => rows(scan),
            _ => Vec::new(),
        }
    }

    /// Follow the pointer or the cursor with the light on the bar.
    fn relight(&mut self) {
        let row = self.hover.or_else(|| self.levels.last().and_then(|l| l.cursor));
        let lit = row.filter(|ix| self.rows().get(*ix).is_some_and(|r| r.share > 0.));
        if lit != self.lit {
            self.lit_before = std::mem::replace(&mut self.lit, lit);
            self.lit_changes += 1;
        }
    }

    /// Another folder is shown: nothing is pointed at yet, and nothing fades.
    fn reset_light(&mut self) {
        self.hover = None;
        self.lit = None;
        self.lit_before = None;
        self.relight();
        self.lit_before = self.lit;
    }
}

// ── opening, going in and back ────────────────────────────────────────────────

/// The link "Where did the space go?" that opens the view for `folder`.
pub fn link(folder: PathBuf, cx: &mut Context<FmApp>) -> Stateful<Div> {
    ui::link("space-link", "Where did the space go?", cx).on_click(cx.listener(move |this, _, window, cx| {
        cx.stop_propagation();
        open(this, folder.clone(), window, cx)
    }))
}

/// Show what takes the room inside `folder`.
pub fn open(app: &mut FmApp, folder: PathBuf, window: &mut Window, cx: &mut Context<FmApp>) {
    app.focus_list(window);
    let this = cx.weak_entity();
    app.space.keys = Some(cx.intercept_keystrokes(move |event, window, cx| {
        this.update(cx, |this, cx| on_key(this, event, window, cx)).ok();
    }));
    app.space.levels.clear();
    enter(app, folder, cx);
}

/// `WhereSpace`: the folder under the cursor, or else the current one.
pub fn act_open(app: &mut FmApp, _: &WhereSpace, window: &mut Window, cx: &mut Context<FmApp>) {
    let under_cursor = app.cursor_entry().filter(|e| e.is_dir).map(|e| e.path.clone());
    if let Some(folder) = under_cursor.or_else(|| app.real_cwd().map(|p| p.to_path_buf())) {
        open(app, folder, window, cx);
    }
}

/// Escape: one folder back, and out of the view from the first one.
pub fn cancel(app: &mut FmApp, _: &mut Window, cx: &mut Context<FmApp>) -> bool {
    let was_open = app.space.is_open();
    if was_open {
        back(app, cx);
    }
    was_open
}

fn enter(app: &mut FmApp, path: PathBuf, cx: &mut Context<FmApp>) {
    app.space.levels.push(Level {
        path,
        progress: Arc::default(),
        started: Instant::now(),
        result: None,
        cursor: None,
        scroll: ScrollHandle::new(),
    });
    measure(app, cx);
}

fn back(app: &mut FmApp, cx: &mut Context<FmApp>) {
    app.space.levels.pop();
    if !app.space.is_open() {
        app.space.keys = None;
    }
    app.space.reset_light();
    cx.notify();
}

/// Measure the shown folder (again).
fn measure(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let Some(level) = app.space.levels.last_mut() else { return };
    level.progress.cancel.store(true, Relaxed);
    let progress = Arc::new(Progress::default());
    level.progress = progress.clone();
    level.started = Instant::now();
    level.result = None;
    level.cursor = None;
    let path = level.path.clone();
    app.space.reset_light();

    let task = cx.background_spawn({
        let progress = progress.clone();
        async move { scan::scan(&path, &progress) }
    });
    cx.spawn(async move |this, cx| {
        let Some(result) = task.await.transpose() else { return };
        this.update(cx, |this, cx| {
            if let Some(level) = this.space.levels.iter_mut().find(|l| Arc::ptr_eq(&l.progress, &progress)) {
                level.result = Some(result);
                cx.notify();
            }
        })
        .ok();
    })
    .detach();
    cx.notify();
}

fn open_row(app: &mut FmApp, ix: usize, cx: &mut Context<FmApp>) {
    let Some(folder) = app.space.rows().get(ix).and_then(|r| r.folder.clone()) else { return };
    if let Some(level) = app.space.levels.last_mut() {
        level.cursor = Some(ix); // Where it is when we come back.
    }
    enter(app, folder, cx);
}

fn set_cursor(app: &mut FmApp, f: impl FnOnce(Option<usize>, usize) -> usize, cx: &mut Context<FmApp>) {
    let count = app.space.rows().len();
    let Some(level) = app.space.levels.last_mut().filter(|_| count > 0) else { return };
    let row = f(level.cursor, count - 1).min(count - 1);
    level.cursor = Some(row);
    level.scroll.scroll_to_item(ABOVE_ROWS + row);
    app.space.hover = None;
    app.space.relight();
    cx.notify();
}

/// Sees every key before the keymap does.
fn on_key(app: &mut FmApp, event: &KeystrokeEvent, window: &mut Window, cx: &mut Context<FmApp>) {
    // A dialog or a text field above the view has its own keys.
    if !app.space.is_open() || !app.focus.is_focused(window) {
        return;
    }
    let key = &event.keystroke;
    let mods = &key.modifiers;
    if !mods.modified() {
        match key.key.as_str() {
            "escape" | "?" => return, // Through the keymap: the Escape chain, the keys sheet.
            "up" | "k" => set_cursor(app, |at, last| at.map_or(last, |at| at.saturating_sub(1)), cx),
            "down" | "j" => set_cursor(app, |at, _| at.map_or(0, |at| at + 1), cx),
            "home" => set_cursor(app, |_, _| 0, cx),
            "end" => set_cursor(app, |_, last| last, cx),
            "enter" | "l" | "right" => {
                if let Some(ix) = app.space.levels.last().and_then(|l| l.cursor) {
                    open_row(app, ix, cx)
                }
            }
            "backspace" | "h" | "-" | "left" => back(app, cx),
            "f5" => measure(app, cx),
            _ => {}
        }
    } else {
        match key.key.as_str() {
            "?" | "/" if mods.shift && !mods.control => return,
            "q" if mods.control => return,
            "t" if mods.control && mods.shift => return,
            "r" if mods.control => measure(app, cx),
            "left" if mods.alt => back(app, cx),
            _ => {}
        }
    }
    cx.stop_propagation();
}

// ── what the rows say ─────────────────────────────────────────────────────────

#[derive(Clone, PartialEq, Debug)]
struct Row {
    name: String,
    what: String,
    /// `None`: not counted.
    bytes: Option<u64>,
    /// 0..=1 of the whole folder.
    share: f32,
    /// Where a click goes.
    folder: Option<PathBuf>,
}

fn count(n: u64, noun: &str) -> String {
    let n = n as usize;
    format!("{} {noun}{}", format_count(n), if n == 1 { "" } else { "s" })
}

/// `31 images`, `1 204 files, 2 not readable`, `empty`.
fn describe_tally(tally: &Tally) -> String {
    let mut parts = Vec::new();
    match tally.files {
        0 if tally.unreadable == 0 => return "empty".into(),
        0 => {}
        n if n == tally.images => parts.push(count(n, "image")),
        n if n == tally.videos => parts.push(count(n, "video")),
        n => parts.push(count(n, "file")),
    }
    if tally.repeats > 0 {
        parts.push(format!("{} already counted", format_count(tally.repeats as usize)));
    }
    if tally.unreadable > 0 {
        parts.push(format!("{} not readable", format_count(tally.unreadable as usize)));
    }
    parts.join(", ")
}

fn describe(child: &Child) -> String {
    match child.state {
        State::NoAccess => return "no access, not counted".into(),
        State::OtherDrive => return "another drive, not counted".into(),
        State::Counted => {}
    }
    let kind = match child.kind {
        Kind::Folder => return describe_tally(&child.tally),
        Kind::Link => "one link",
        Kind::Special => "not a regular file",
        Kind::File(FileType::Archive) => "one archive",
        Kind::File(FileType::Image) => "one image",
        Kind::File(FileType::Video) => "one video",
        Kind::File(FileType::Audio) => "one audio file",
        Kind::File(FileType::Pdf) => "one PDF",
        Kind::File(FileType::Markdown | FileType::Text) => "one text file",
        Kind::File(FileType::Code) => "one source file",
        Kind::File(FileType::Binary | FileType::Folder) => "one file",
    };
    if child.tally.repeats > 0 { format!("{kind}, already counted") } else { kind.into() }
}

/// The biggest children, everything else, and what could not be counted.
fn rows(scan: &Scan) -> Vec<Row> {
    let share = |bytes: u64| if scan.total == 0 { 0. } else { (bytes as f64 / scan.total as f64) as f32 };
    let own = |child: &Child| {
        let counted = child.state == State::Counted;
        Row {
            name: child.name.clone(),
            what: describe(child),
            bytes: counted.then_some(child.tally.bytes),
            share: share(child.tally.bytes),
            folder: (counted && child.kind == Kind::Folder).then(|| child.path.clone()),
        }
    };
    let split = scan.children.partition_point(|c| c.state == State::Counted);
    let (counted, uncounted) = scan.children.split_at(split);
    // One leftover is shown under its own name.
    let shown = if counted.len() == BIGGEST + 1 { BIGGEST + 1 } else { counted.len().min(BIGGEST) };
    let mut rows: Vec<Row> = counted[..shown].iter().map(own).collect();
    let rest = &counted[shown..];
    if !rest.is_empty() {
        let mut tally = Tally::default();
        rest.iter().for_each(|c| tally.add(c.tally));
        rows.push(Row {
            name: "Everything else".into(),
            what: describe_tally(&tally),
            bytes: Some(tally.bytes),
            share: share(tally.bytes),
            folder: None,
        });
    }
    let shown = if uncounted.len() == UNCOUNTED + 1 { uncounted.len() } else { uncounted.len().min(UNCOUNTED) };
    rows.extend(uncounted[..shown].iter().map(own));
    let rest = &uncounted[shown..];
    if !rest.is_empty() {
        let what = match (rest.iter().any(|c| c.state == State::NoAccess), rest.iter().any(|c| c.state == State::OtherDrive)) {
            (true, false) => "no access, not counted",
            (false, _) => "other drives, not counted",
            (true, true) => "no access or another drive, not counted",
        };
        rows.push(Row { name: format!("{} more", rest.len()), what: what.into(), bytes: None, share: 0., folder: None });
    }
    rows
}

fn percent(row: &Row) -> String {
    match row.bytes {
        None => String::new(),
        Some(0) => "0%".into(),
        Some(_) if row.share < 0.005 => "<1%".into(),
        Some(_) => format!("{:.0}%", row.share * 100.),
    }
}

// ── rendering ─────────────────────────────────────────────────────────────────

/// The view, or `None` while it is closed. Fills its (relative) parent.
pub fn render(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let level = app.space.levels.last()?;
    let t = theme(cx).clone();
    let narrow = f32::from(window.viewport_size().width) <= theme::BREAK_LIST;
    let side = if narrow { 24. } else { 68. };

    // The end of the path line; the path itself may be cut short, this may not.
    let summary = match &level.result {
        Some(Ok(scan)) => {
            let least = if scan.is_partial() { "at least " } else { "" };
            Some(format!(", {least}{} in {}", format_size(scan.total), count(scan.children.len() as u64, "item")))
        }
        _ => None,
    };
    let header = div()
        .h(px(34.))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(10.))
        .pl(px(if narrow { 14. } else { 24. }))
        .pr(px(side))
        .child(
            ui::icon_button("space-back", Icon::ChevronLeft, cx)
                .on_click(cx.listener(|this, _, _, cx| back(this, cx))),
        )
        .child(
            div()
                .flex()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .text_color(t.fg_muted)
                .child(div().min_w_0().truncate().child(SharedString::from(fs_model::display_path(&level.path))))
                .children(summary.map(|s| div().flex_none().child(SharedString::from(s)))),
        );

    let page = div()
        .id("space-page")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .px(px(side))
        .pb(px(20.))
        .overflow_y_scroll()
        .track_scroll(&level.scroll)
        .child(
            div()
                .flex_none()
                .pt(px(56.))
                .pb(px(40.))
                .text_size(px(40.))
                .line_height(px(44.))
                .font_weight(FontWeight::MEDIUM)
                .text_color(t.fg_strong)
                .child("Where did the space go?"),
        );
    let page = match &level.result {
        None => page.child(measuring(level, cx)),
        Some(Err(err)) => page.child(div().flex_none().text_color(t.fg_muted).child(match err.kind() {
            io::ErrorKind::PermissionDenied => "You have no access to this folder, so its size is not known.".to_string(),
            io::ErrorKind::NotFound => "This folder is not there any more.".to_string(),
            _ => format!("{}.", fs_model::error_words(err, &level.path)),
        })),
        Some(Ok(scan)) if scan.children.is_empty() => {
            page.child(div().flex_none().text_color(t.fg_muted).child("Nowhere: this folder is empty."))
        }
        Some(Ok(scan)) => {
            let rows = rows(scan);
            let cursor = level.cursor;
            page.child(bar(&app.space, &rows, cx))
                .children(rows.into_iter().enumerate().map(|(ix, row)| render_row(ix, row, cursor == Some(ix), cx)))
        }
    };

    Some(
        div()
            .id("space")
            .absolute()
            .inset_0()
            .occlude()
            .flex()
            .flex_col()
            .pt(px(20.))
            .bg(t.bg)
            .child(header)
            .child(page)
            .into_any_element(),
    )
}

/// The whole, cut into the shares.
fn bar(state: &SpaceState, rows: &[Row], cx: &Context<FmApp>) -> AnyElement {
    let t = theme(cx);
    let pieces: Vec<usize> = (0..rows.len()).filter(|ix| rows[*ix].share > 0.).collect();
    let ends = (pieces.first().copied(), pieces.last().copied());
    let opacity = |lit: Option<usize>, ix: usize| if lit.is_some_and(|lit| lit != ix) { DIM } else { 1. };
    div()
        .flex()
        .flex_none()
        .gap(px(3.))
        .h(px(6.))
        .mb(px(26.))
        .when(pieces.is_empty(), |d| d.rounded(t.corners.share_end).bg(t.line))
        .children(pieces.into_iter().map(|ix| {
            let mut piece = div()
                .h_full()
                .min_w(px(4.))
                .rounded(t.corners.share)
                .when(ends.0 == Some(ix), |d| d.rounded_l(t.corners.share_end))
                .when(ends.1 == Some(ix), |d| d.rounded_r(t.corners.share_end))
                .bg(t.spectrum[ix % t.spectrum.len()]);
            // Parts of 100, not of 1: weights that add up to less than 1 leave a gap.
            piece.style().flex_grow = Some(rows[ix].share * 100.);
            piece.style().flex_shrink = Some(1.);
            piece.style().flex_basis = Some(px(0.).into());
            let (from, to) = (opacity(state.lit_before, ix), opacity(state.lit, ix));
            if from == to {
                return piece.opacity(to).into_any_element();
            }
            let id = ElementId::from((SharedString::from(format!("space-piece-{ix}")), state.lit_changes));
            let fade = Animation::new(Duration::from_millis(theme::DUR_FAST)).with_easing(ease_standard);
            piece.with_animation(id, fade, move |el, delta| el.opacity(from + (to - from) * delta)).into_any_element()
        }))
        .into_any_element()
}

fn render_row(ix: usize, row: Row, is_cursor: bool, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let known = row.bytes.is_some();
    let strong = if known { t.fg_strong } else { t.fg_muted };
    let heading = |text: String| {
        div()
            .text_size(px(theme::TEXT_HEADING))
            .line_height(px(23.))
            .font_weight(FontWeight::MEDIUM)
            .text_color(strong)
            .child(SharedString::from(text))
    };
    let dot = div().size(px(8.)).flex_none().rounded_full();
    div()
        .id(("space-row", ix))
        .relative()
        .min_h(px(64.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(20.))
        .when(ix > 0, |d| d.border_t_1().border_color(t.line))
        .child(if known { dot.bg(t.spectrum[ix % t.spectrum.len()]) } else { dot.border_1().border_color(t.line_strong) })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(heading(row.name.clone()).truncate())
                .child(ui::small(row.what.clone(), cx).line_height(px(21.)).truncate()),
        )
        .child(ui::num(percent(&row), cx).w(px(56.)).flex_none().text_right())
        .child(heading(row.bytes.map_or("—".into(), format_size)).w(px(96.)).flex_none().text_right())
        // In the margin: the size is flush with the edge of the row.
        .when(is_cursor, |d| d.child(ui::tick(cx).right(px(-18.))))
        .when(row.folder.is_some(), |d| {
            d.cursor_pointer().on_click(cx.listener(move |this, _, _, cx| open_row(this, ix, cx)))
        })
        .on_hover(cx.listener(move |this, over: &bool, _, cx| {
            if *over {
                this.space.hover = Some(ix);
            } else if this.space.hover == Some(ix) {
                this.space.hover = None;
            }
            this.space.relight();
            cx.notify();
        }))
        .into_any_element()
}

/// Where the bar will be: light in five colours runs along a line, and the words below say what
/// has been counted so far.
fn measuring(level: &Level, cx: &Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let progress = &level.progress;
    let (files, bytes) = (progress.files.load(Relaxed), progress.bytes.load(Relaxed));
    let (done, items) = (progress.done.load(Relaxed), progress.items.load(Relaxed));
    let colours = t.spectrum;
    let line = div().relative().h(px(1.)).w_full().overflow_hidden().with_animation(
        "space-measuring",
        // Keeps asking for frames, which also keeps the numbers below going.
        Animation::new(Duration::from_millis(1600)).repeat(),
        move |el, delta| {
            // One band as long as the line, from before its start to behind its end.
            let stop = |ix: usize| -> Hsla {
                match ix {
                    0 => alpha(colours[0], 0.),
                    6 => alpha(colours[4], 0.),
                    ix => colours[ix - 1],
                }
            };
            el.children((0..6).map(|ix| {
                let start = 2. * delta - 1. + ix as f32 / 6.;
                div().absolute().top_0().bottom_0().left(relative(start)).w(relative(1. / 6.)).bg(linear_gradient(
                    90.,
                    linear_color_stop(stop(ix), 0.),
                    linear_color_stop(stop(ix + 1), 1.),
                ))
            }))
        },
    );
    div()
        .flex_none()
        .when(level.started.elapsed() < PROGRESS_DELAY, |d| d.opacity(0.))
        .child(line)
        .child(
            div()
                .mt(px(18.))
                .text_color(t.fg_muted)
                .child(SharedString::from(format!("{} in {} so far", format_size(bytes), count(files, "file")))),
        )
        .when(items > 0, |d| {
            let text = format!("{} of {} done", format_count(done), count(items as u64, "item"));
            d.child(ui::small(text, cx))
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn child(name: &str, kind: Kind, state: State, bytes: u64, files: u64) -> Child {
        let tally = Tally { bytes, files, ..Tally::default() };
        Child { name: name.into(), path: PathBuf::from("/x").join(name), kind, state, tally }
    }

    fn folders(sizes: &[u64]) -> Scan {
        let children: Vec<Child> = sizes
            .iter()
            .enumerate()
            .map(|(ix, bytes)| child(&format!("d{ix}"), Kind::Folder, State::Counted, *bytes, 10))
            .collect();
        Scan { total: sizes.iter().sum(), children }
    }

    #[test]
    fn four_biggest_and_everything_else() {
        let rows = rows(&folders(&[500, 250, 110, 80, 30, 20, 10]));
        let names: Vec<_> = rows.iter().map(|r| (r.name.as_str(), percent(r))).collect();
        let expected = [("d0", "50%"), ("d1", "25%"), ("d2", "11%"), ("d3", "8%"), ("Everything else", "6%")];
        assert_eq!(names, expected.map(|(n, p)| (n, p.to_string())));
        assert_eq!(rows[4].what, "30 files");
        assert!(rows[4].folder.is_none() && rows[0].folder.is_some());
        assert!((rows.iter().map(|r| r.share).sum::<f32>() - 1.).abs() < 1e-5);
    }

    #[test]
    fn a_single_leftover_keeps_its_name() {
        let rows = rows(&folders(&[5, 4, 3, 2, 1]));
        assert_eq!(rows.len(), 5);
        assert_eq!(rows[4].name, "d4");
    }

    #[test]
    fn uncounted_children_say_why() {
        let mut scan = folders(&[5]);
        scan.children.push(child("shut", Kind::Folder, State::NoAccess, 0, 0));
        scan.children.push(child("usb", Kind::Folder, State::OtherDrive, 0, 0));
        let rows1 = rows(&scan);
        assert_eq!((rows1[1].bytes, rows1[1].what.as_str()), (None, "no access, not counted"));
        assert_eq!((rows1[2].bytes, rows1[2].what.as_str()), (None, "another drive, not counted"));
        assert!(scan.is_partial() && rows1[1].folder.is_none());
        for n in 0..10 {
            scan.children.push(child(&format!("s{n}"), Kind::Folder, State::NoAccess, 0, 0));
        }
        let rows2 = rows(&scan);
        assert_eq!(rows2.len(), 1 + UNCOUNTED + 1);
        assert_eq!(rows2.last().unwrap().name, "8 more");
    }

    #[test]
    fn descriptions() {
        let tally = |files, images, repeats, unreadable| Tally { files, images, repeats, unreadable, ..Tally::default() };
        assert_eq!(describe_tally(&tally(31, 31, 0, 0)), "31 images");
        assert_eq!(describe_tally(&tally(1204, 3, 0, 0)), "1 204 files");
        assert_eq!(describe_tally(&tally(1, 0, 0, 0)), "1 file");
        assert_eq!(describe_tally(&tally(0, 0, 0, 0)), "empty");
        assert_eq!(describe_tally(&tally(0, 0, 0, 2)), "2 not readable");
        assert_eq!(describe_tally(&tally(5, 0, 2, 1)), "5 files, 2 already counted, 1 not readable");
        let file = |name: &str| child(name, Kind::File(FileType::from_name(name, false)), State::Counted, 1, 1);
        assert_eq!(describe(&file("dots.tar.zst")), "one archive");
        assert_eq!(describe(&file("a.png")), "one image");
    }

    #[test]
    fn small_shares_are_not_zero() {
        let rows = rows(&folders(&[1_000_000, 1, 0]));
        assert_eq!(rows.iter().map(percent).collect::<Vec<_>>(), ["100%", "<1%", "0%"]);
    }
}
