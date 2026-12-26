//! The details pane (the column at the right) and the shared preview loading state.
//!
//! `app.preview.data` always describes the cursor entry (or is `None` while loading / when
//! the folder is empty). Quick Look reads the same data.
//!
//! OWNER: preview agent.
//!
//! Layout: icon, name and one sentence about the file; the body by type (source lines, rows,
//! a picture, facts) with what git says about the file under it; at the bottom the actions.
//! Bodies are capped like the design draws them and scroll inside their cap. They are keyed by
//! the previewed path: a new path starts at the top and fades in.
//!
//! While a newer entry loads the previous one stays on screen for a moment, so moving the
//! cursor quickly never flickers; after that the pane shows what the list already knows.

pub mod classic;

use std::{
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use gpui::{
    Animation, AnimationExt, AnyElement, App, ClickEvent, Context, Div, Font, FontFeatures, FontStyle, FontWeight,
    HighlightStyle, ObjectFit, SharedString, StyledText, TextRun, Window, div, font, img, prelude::*, px, uniform_list,
};

use crate::{
    actions::ToggleQuickLook,
    app::{FmApp, LoadState},
    fs_model::{Entry, FileType, format_size},
    git::{self, Commit, GitStatus},
    icons::{Icon, icon},
    overlays::{self, MenuTarget, Toast},
    preview_content::{self, ArchiveEntry, FolderGit, Line, PreviewBody, PreviewData, Syn, count},
    quicklook,
    theme::{self, Theme, theme},
    ui::{self, ButtonKind, button_small, num, small},
};

/// Padding left and right of everything in the pane.
const PAD: f32 = 20.;
/// Rows of a folder or an archive on screen; the rest scrolls.
const ROWS: usize = 8;
const ROW_H: f32 = 32.;
/// Source lines on screen; the rest scrolls.
const LINES: usize = 26;
const LINE_H: f32 = 19.;
const MODIFIED_ROWS: usize = 6;
const GIT_ROW_H: f32 = 24.;
const IMAGE_MAX_H: f32 = 460.;
/// Images larger than this are described but not decoded for the pane.
const IMAGE_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Fade of a new body.
const SWAP_MS: u64 = 100;
/// How long the previous file (or folder) may stay while the next one loads.
const STALE: Duration = Duration::from_millis(150);
/// The cursor has to rest this long before git is asked about the file.
const NOTE_DELAY: Duration = Duration::from_millis(70);

pub struct PreviewState {
    /// Preview of the cursor entry. `None` while the first load is in flight or nothing is under the cursor.
    pub data: Option<Arc<PreviewData>>,
    /// A load for a newer cursor entry is running (`data` may still hold the previous entry).
    pub loading: bool,
    generation: u64,
    /// What git says about this path ([`git::note`]).
    note: Option<(PathBuf, SharedString)>,
    /// Archive currently being unpacked by `extract_here`.
    extracting: Option<PathBuf>,
}

impl PreviewState {
    pub fn new(_window: &mut Window, _cx: &mut Context<FmApp>) -> Self {
        PreviewState { data: None, loading: false, generation: 0, note: None, extracting: None }
    }
}

/// The cursor entry may have changed: (re)load its preview off the main thread.
pub fn on_cursor_changed(app: &mut FmApp, cx: &mut Context<FmApp>) {
    app.preview.generation += 1;
    let generation = app.preview.generation;
    let Some(entry) = app.cursor_entry().cloned() else {
        app.preview.data = None;
        app.preview.note = None;
        app.preview.loading = false;
        return;
    };
    // Also when the file itself is the same: a commit does not touch it.
    load_note(&entry, generation, cx);
    look_up_program(app, &entry, cx);
    let shown = app.preview.data.as_ref();
    if shown.is_some_and(|d| {
        d.entry.path == entry.path
            && d.entry.modified == entry.modified
            && d.entry.size == entry.size
            && d.entry.child_count == entry.child_count
    }) {
        app.preview.loading = false;
        return;
    }
    if shown.is_some_and(|d| d.entry.path != entry.path) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(STALE).await;
            this.update(cx, |this, cx| {
                if this.preview.generation == generation && this.preview.loading {
                    this.preview.data = None;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
    app.preview.loading = true;
    let task = cx.background_spawn(async move { preview_content::load(&entry) });
    cx.spawn(async move |this, cx| {
        let data = task.await;
        this.update(cx, |this, cx| {
            if this.preview.generation == generation {
                this.preview.data = Some(Arc::new(data));
                this.preview.loading = false;
                // What is in the file may say more about it than its name.
                if let Some(entry) = this.cursor_entry().cloned() {
                    look_up_program(this, &entry, cx);
                }
                cx.notify();
            }
        })
        .ok();
    })
    .detach();
}

/// The program the button at the bottom names.
fn look_up_program(app: &mut FmApp, entry: &Entry, cx: &mut Context<FmApp>) {
    if !entry.is_dir {
        overlays::opener::look_up(app, &entry.path, cx);
    }
}

fn load_note(entry: &Entry, generation: u64, cx: &mut Context<FmApp>) {
    let (path, is_dir) = (entry.path.clone(), entry.is_dir);
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(NOTE_DELAY).await;
        if !this.read_with(cx, |this, _| this.preview.generation == generation).unwrap_or(false) {
            return;
        }
        let note = cx.background_spawn({
            let path = path.clone();
            async move { git::note(&path, is_dir) }
        });
        let note = note.await.map(|text| (path, SharedString::from(text)));
        this.update(cx, |this, cx| {
            if this.preview.generation == generation && this.preview.note != note {
                this.preview.note = note;
                cx.notify();
            }
        })
        .ok();
    })
    .detach();
}

/// **Extract here**: unpack `archive` next to itself off the main thread, then reload and put
/// the cursor on the result. A single top-level entry keeps its own name; anything else goes
/// into a new folder named after the archive stem. Existing files are never overwritten
/// (`name 2` … on collisions). Also Quick Look's primary action for archives.
pub fn extract_here(app: &mut FmApp, archive: PathBuf, cx: &mut Context<FmApp>) {
    if app.preview.extracting.is_some() {
        return;
    }
    let Some(dest) = archive.parent().map(Path::to_path_buf) else { return };
    app.preview.extracting = Some(archive.clone());
    cx.notify();
    let task = cx.background_spawn({
        let dest = dest.clone();
        async move { preview_content::extract_archive(&archive, &dest) }
    });
    cx.spawn(async move |this, cx| {
        let result = task.await;
        this.update(cx, |this, cx| {
            this.preview.extracting = None;
            match result {
                Ok(path) => {
                    if this.cwd() == dest.as_path() {
                        this.reload_and_focus(path, false, cx);
                    } else {
                        // Not on screen (search results, a tag view, another folder by now).
                        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                        let toast = Toast {
                            text: format!("Extracted to {name}").into(),
                            error: false,
                            open: Some((dest, Some(path))),
                            undo: None,
                        };
                        overlays::show_toast(this, toast, cx);
                    }
                }
                Err(message) => overlays::toast_error(this, format!("Nothing was extracted: {message}"), cx),
            }
            cx.notify();
        })
        .ok();
    })
    .detach();
}

// ── render ───────────────────────────────────────────────────────────────────

pub fn render(app: &mut FmApp, pane_width: f32, window: &Window, cx: &mut Context<FmApp>) -> AnyElement {
    if theme::is_classic() {
        return classic::render(app, cx);
    }
    let t = theme(cx).clone();
    let pane = div()
        .id("preview-pane")
        .w(px(pane_width))
        .flex_none()
        .h_full()
        .flex()
        .flex_col()
        .border_l_1()
        .border_color(t.line)
        .overflow_hidden();

    let tab = app.tab();
    // Several files: what they are together. One selected file is just the file.
    let one = tab.selected.len() == 1 && tab.cursor_entry().is_some_and(|e| tab.is_selected(&e.path));
    if !tab.selected.is_empty() && !one {
        return pane.children(selection(app, &t, cx)).into_any_element();
    }
    // Nothing of the folder that is being left, once it is clear that the next one takes time.
    if tab.load == LoadState::Loading && tab.loading_since.elapsed() >= STALE {
        return pane.into_any_element();
    }

    let Some(data) = app.preview.data.clone() else {
        let Some(entry) = app.cursor_entry() else { return pane.into_any_element() };
        // Still loading: what the list knows.
        let sentence = preview_content::sentence(entry, None);
        return pane.child(header(entry.file_type.icon(), entry.name.clone(), sentence, &t, cx)).into_any_element();
    };

    let entry = &data.entry;
    let key = path_key(&entry.path);
    let note = app.preview.note.as_ref().filter(|(path, _)| *path == entry.path).map(|(_, text)| text.clone());
    let body = div()
        .flex_1()
        .min_h_0()
        .w_full()
        .px(px(PAD))
        .flex()
        .flex_col()
        .overflow_hidden()
        .child(content(&data, key, pane_width - 1. - 2. * PAD, app.picker.is_some(), &t, cx))
        .children(note.map(|text| {
            small(text, cx).flex_none().text_color(t.fg_muted).mt(px(16.)).pt(px(12.)).border_t_1().border_color(t.line)
        }))
        .children(match &data.body {
            PreviewBody::Folder { git: Some(git), .. } => Some(repository(git, &t, cx)),
            _ => None,
        })
        .with_animation(
            ("preview-swap", key),
            Animation::new(Duration::from_millis(SWAP_MS)).with_easing(theme::ease_standard),
            |el, delta| el.opacity(delta),
        );

    pane.child(header(entry.file_type.icon(), entry.name.clone(), data.meta.clone(), &t, cx))
        .child(body)
        // A file chooser only looks: its buttons are in the bar below.
        .when(app.picker.is_none(), |pane| pane.child(actions(app, &data, pane_width, window, cx)))
        .into_any_element()
}

fn path_key(path: &Path) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    path.hash(&mut hasher);
    hasher.finish()
}

/// Icon and name, and a sentence under them.
fn header(ic: Icon, name: SharedString, sentence: impl Into<SharedString>, t: &Theme, cx: &Context<FmApp>) -> Div {
    div()
        .flex_none()
        .pt(px(PAD))
        .px(px(PAD))
        .pb(px(16.))
        .child(div().flex().items_center().gap(px(12.)).child(icon(ic, 20.).text_color(t.fg_muted)).child(heading(name, t).flex_1()))
        .child(small(sentence, cx).mt(px(6.)))
}

/// 18/23, medium, strong, one line.
pub fn heading(text: SharedString, t: &Theme) -> Div {
    div()
        .min_w_0()
        .truncate()
        .text_size(px(theme::TEXT_HEADING))
        .line_height(px(23.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(t.fg_strong)
        .child(text)
}

/// Whether small buttons that say `first` and `second` have room beside the "…" button in a pane
/// `width` wide. A label is never cut.
fn fits(first: &str, second: &str, width: f32, window: &Window, cx: &App) -> bool {
    let font = Font { weight: FontWeight::MEDIUM, ..font(theme(cx).font_sans.clone()) };
    let label = |text: &str| {
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color: theme(cx).fg,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        f32::from(window.text_system().shape_line(text.to_string().into(), px(theme::TEXT_SMALL), &[run], None).width)
    };
    room_for(label(first), label(second), width)
}

fn room_for(first: f32, second: f32, width: f32) -> bool {
    // Padding and border of a small button; the gaps between the three; "…"; the pane's hairline.
    const FRAME: f32 = 2. * (12. + 1.);
    first + second + 2. * FRAME + 2. * 8. + 34. + 1. <= width - 2. * PAD
}

fn actions(app: &FmApp, data: &PreviewData, width: f32, window: &Window, cx: &mut Context<FmApp>) -> Div {
    let entry = data.entry.clone();
    let action = quicklook::primary_label(app, &entry);
    let busy = app.preview.extracting.as_deref() == Some(entry.path.as_path());
    let action = match busy {
        true => "Extracting".into(),
        // The menu still names the program.
        false if !fits(&action, "Quick Look", width, window, cx) => "Open".into(),
        false => action,
    };
    let primary = button_small("preview-open", action, ButtonKind::Secondary, cx);
    let primary = if busy {
        primary.opacity(0.6).cursor_default()
    } else {
        let entry = entry.clone();
        primary.on_click(cx.listener(move |this, _: &ClickEvent, _, cx| quicklook::run_primary(this, entry.clone(), cx)))
    };
    div()
        .flex_none()
        .flex()
        .items_center()
        .gap(px(8.))
        .py(px(14.))
        .px(px(PAD))
        .child(primary)
        .child(
            button_small("preview-look", "Quick Look", ButtonKind::Secondary, cx)
                .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleQuickLook), cx)),
        )
        .child(div().flex_1().flex().justify_end().child(
            ui::icon_button("preview-more", Icon::More, cx).on_click(cx.listener(
                move |this, ev: &ClickEvent, window, cx| {
                    let target = MenuTarget::Entry(entry.path.clone());
                    overlays::open_context_menu(this, target, ev.position(), window, cx)
                },
            )),
        ))
}

// ── bodies ───────────────────────────────────────────────────────────────────

fn content(
    data: &Arc<PreviewData>,
    key: u64,
    width: f32,
    picking: bool,
    t: &Theme,
    cx: &mut Context<FmApp>,
) -> AnyElement {
    let ruled = |pad: f32| div().w_full().min_h_0().flex().flex_col().border_t_1().border_color(t.line).pt(px(pad));
    let say = |text: SharedString| ruled(14.).flex_none().child(small(text, cx).text_color(t.fg_muted)).into_any_element();
    match &data.body {
        PreviewBody::Text { .. } | PreviewBody::Markdown { .. } if data.entry.size == 0 => say("The file is empty.".into()),
        PreviewBody::Text { .. } | PreviewBody::Markdown { .. } => ruled(14.).child(source(data, key, t)).into_any_element(),
        PreviewBody::Folder { items, .. } if items.is_empty() => say("Nothing in it.".into()),
        PreviewBody::Folder { items, .. } => {
            let rows = {
                let (data, t) = (data.clone(), t.clone());
                rows(key, items.len(), move |ix| match &data.body {
                    PreviewBody::Folder { items, .. } => items.get(ix).map(|item| entry_row(item, &t)),
                    _ => None,
                })
            };
            let link = (!picking).then(|| crate::space::link(data.entry.path.clone(), cx).flex_none().mt(px(12.)));
            // As wide as its words, not as the pane.
            ruled(8.).child(rows).child(div().flex_none().flex().children(link)).into_any_element()
        }
        PreviewBody::Archive { entries, .. } if entries.is_empty() => say("Nothing in it.".into()),
        PreviewBody::Archive { entries, .. } => {
            let shown: Arc<Vec<ArchiveEntry>> = Arc::new(top_of(entries));
            let t = t.clone();
            let rows = rows(key, shown.len(), move |ix| {
                let item = shown.get(ix)?;
                let indent = ROW_INDENT * item.depth as f32;
                Some(item_row(ROW_H, indent, item.file_type().icon(), item.name.clone(), item.size_label(), &t))
            });
            ruled(8.).child(rows).into_any_element()
        }
        PreviewBody::Image { path, width: w, height: h, .. } => image(path, *w, *h, data.entry.size, width, t),
        PreviewBody::Other { meta } => ruled(8.).flex_none().child(facts(meta, 80., t, cx)).into_any_element(),
        PreviewBody::Error(message) => say(message.clone()),
    }
}

const ROW_INDENT: f32 = 22.;


/// What lies at the top of an archive. When that is one folder, also what is in it.
fn top_of(entries: &[ArchiveEntry]) -> Vec<ArchiveEntry> {
    let roots = entries.iter().filter(|e| e.depth == 0).count();
    entries.iter().filter(|e| e.depth == 0 || (roots == 1 && e.depth == 1)).cloned().collect()
}

/// Up to [`ROWS`] rows, 32 high; more of them scroll.
fn rows(key: u64, count: usize, row: impl Fn(usize) -> Option<Div> + 'static) -> impl IntoElement {
    uniform_list(("preview-rows", key), count, move |range, _, _| range.filter_map(&row).collect())
        .w_full()
        .h(px(ROW_H * count.min(ROWS) as f32))
        .min_h_0()
}

/// A row that names something: icon 16, name, and meta in mono at the right.
pub fn item_row(height: f32, indent: f32, ic: Icon, name: SharedString, meta: String, t: &Theme) -> Div {
    div()
        .h(px(height))
        .w_full()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(12.))
        .pl(px(indent))
        .child(icon(ic, 16.).text_color(t.fg_muted))
        .child(div().flex_1().min_w_0().truncate().text_color(t.fg).child(name))
        .child(
            div()
                .flex_none()
                .font_family(t.font_mono.clone())
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(t.fg_subtle)
                .child(meta),
        )
}

fn entry_row(entry: &Entry, t: &Theme) -> Div {
    item_row(ROW_H, 0., entry.file_type.icon(), entry.name.clone(), entry.list_size(), t)
}

/// The pane for several selected files: how much they are together, and each of them.
fn selection(app: &FmApp, t: &Theme, cx: &Context<FmApp>) -> [AnyElement; 2] {
    let tab = app.tab();
    let picked: Vec<Entry> = tab.visible_entries().filter(|e| tab.is_selected(&e.path)).cloned().collect();
    let folders = picked.iter().filter(|e| e.is_dir).count();
    let files = picked.len() - folders;
    let size = format_size(picked.iter().filter(|e| !e.is_dir).map(|e| e.size).sum());
    // What a folder holds is not known, so it is never part of the sum.
    let sentence = match (folders, files) {
        (0, _) => format!("{size} together"),
        (_, 0) => count(folders, "folder"),
        _ => format!("{} and {}, the files {size} together", count(folders, "folder"), count(files, "file")),
    };
    let list = {
        let (picked, t) = (picked.clone(), t.clone());
        uniform_list("preview-picked", picked.len(), move |range, _, _| {
            range.filter_map(|ix| picked.get(ix)).map(|entry| entry_row(entry, &t)).collect()
        })
        .size_full()
    };
    [
        header(Icon::Copy, count(picked.len(), "item").into(), sentence, t, cx).into_any_element(),
        div()
            .flex_1()
            .min_h_0()
            .mx(px(PAD))
            .pt(px(8.))
            .border_t_1()
            .border_color(t.line)
            .child(list)
            .into_any_element(),
    ]
}

// ── source text (shared with Quick Look) ──────────────────────────────────────

/// Mono without ligatures: `!=` stays two characters.
pub fn code_font(t: &Theme) -> Font {
    Font { features: FontFeatures::disable_ligatures(), ..gpui::font(t.font_mono.clone()) }
}

/// One source line as a single text element: keywords bright and medium, comments subtle and
/// italic. Inherits font, size and line height from its parent; never wraps (the parent clips).
pub fn styled_line(line: &Line, t: &Theme) -> StyledText {
    let mut text = String::new();
    let mut highlights = Vec::with_capacity(line.len());
    for span in line {
        let start = text.len();
        text.push_str(&span.text);
        let style = match span.syn {
            Syn::Plain => continue,
            Syn::Keyword | Syn::Name => {
                HighlightStyle { color: Some(t.syn_keyword), font_weight: Some(FontWeight::MEDIUM), ..Default::default() }
            }
            Syn::String => HighlightStyle::color(t.syn_string),
            Syn::Number => HighlightStyle::color(t.syn_number),
            Syn::Comment | Syn::Heading => {
                HighlightStyle { color: Some(t.syn_comment), font_style: Some(FontStyle::Italic), ..Default::default() }
            }
        };
        if text.len() > start {
            highlights.push((start..text.len(), style));
        }
    }
    if text.is_empty() {
        // Keeps the height of blank lines.
        text.push(' ');
    }
    StyledText::new(text).with_highlights(highlights)
}

/// The lines of a text or Markdown file as rows with numbers, `size` px mono on `line_h` px.
/// Returns how many rows there are and the row maker for a `uniform_list`.
pub fn code_rows(data: &Arc<PreviewData>, size: f32, line_h: f32, t: &Theme) -> (usize, impl Fn(usize) -> Div + 'static) {
    fn lines(data: &PreviewData) -> (&[Line], bool) {
        match &data.body {
            PreviewBody::Text { lines, truncated } => (lines, *truncated),
            PreviewBody::Markdown { source_lines, .. } => (source_lines, false),
            _ => (&[], false),
        }
    }
    let (count, truncated) = (lines(data).0.len(), lines(data).1);
    // The mono font is 0.6 em wide.
    let gutter = (count.max(1).to_string().len() as f32 * size * 0.6 + 1.).max(26.);
    let (data, t) = (data.clone(), t.clone());
    let row = move |ix: usize| {
        let row = div()
            .h(px(line_h))
            .w_full()
            .flex()
            .gap(px(14.))
            .overflow_hidden()
            .whitespace_nowrap()
            .font(code_font(&t))
            .text_size(px(size))
            .line_height(px(line_h))
            .text_color(t.fg_muted);
        let number = div().w(px(gutter)).flex_none().flex().justify_end().text_color(t.fg_subtle);
        match lines(&data).0.get(ix) {
            Some(line) => row
                .child(number.child(SharedString::from((ix + 1).to_string())))
                .child(div().flex_1().min_w_0().overflow_hidden().child(styled_line(line, &t))),
            None => row.child(number).child(div().text_color(t.fg_subtle).child("The file goes on.")),
        }
    };
    (count + truncated as usize, row)
}

fn source(data: &Arc<PreviewData>, key: u64, t: &Theme) -> impl IntoElement {
    let (count, row) = code_rows(data, 12., LINE_H, t);
    uniform_list(("preview-text", key), count, move |range, _, _| range.map(&row).collect())
        .w_full()
        .h(px(LINE_H * count.min(LINES) as f32))
        .min_h_0()
}

// ── picture, facts, git ───────────────────────────────────────────────────────

fn image(path: &Path, width: u32, height: u32, file_size: u64, pane: f32, t: &Theme) -> AnyElement {
    // The frame takes the shape of the picture when the header told us the size.
    let inner = pane - 2.;
    let (w, h) = (width as f32, height as f32);
    let frame_h = match (width, height) {
        (0, _) | (_, 0) => 180.,
        _ if w < inner => h,
        _ => inner * h / w,
    }
    .clamp(48., IMAGE_MAX_H);
    let scale = if w > 0. && h > 0. { (inner / w).min(frame_h / h).min(1.) } else { 0. };
    let (pic_w, pic_h) = if scale > 0. { (w * scale, h * scale) } else { (inner, frame_h) };
    let muted = t.fg_muted;
    let placeholder = move || {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .child(icon(FileType::Image.icon(), 36.).text_color(muted))
            .into_any_element()
    };
    let picture = if file_size <= IMAGE_MAX_BYTES {
        img(path.to_path_buf())
            // The size it is drawn at, and never more than the frame: GPUI gives an image the
            // shape of its file, whatever the box around it.
            .w(px(pic_w))
            .h(px(pic_h))
            .max_w(px(inner))
            .max_h(px(frame_h))
            // Only a picture that fills the frame has to follow its corners.
            .rounded(if pic_w + 1. > inner { t.corners.picture - px(1.) } else { px(0.) })
            .object_fit(ObjectFit::Contain)
            .with_fallback(placeholder)
            .into_any_element()
    } else {
        placeholder()
    };
    div()
        .w_full()
        .h(px(frame_h + 2.))
        .min_h_0()
        .border_1()
        .border_color(t.line)
        .rounded(t.corners.picture)
        .overflow_hidden()
        .flex()
        .items_center()
        .justify_center()
        .child(picture)
        .into_any_element()
}

/// Facts as two columns: what in 13 subtle (`key_w` px wide), the value in mono 13.
pub fn facts(meta: &[(SharedString, SharedString)], key_w: f32, t: &Theme, cx: &gpui::App) -> Div {
    div().flex().flex_col().children(meta.iter().map(|(key, value)| {
        div()
            .h(px(28.))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(small(key.clone(), cx).w(px(key_w)).flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(t.font_mono.clone())
                    .text_size(px(theme::TEXT_SMALL))
                    .text_color(t.fg)
                    .child(value.clone()),
            )
    }))
}

/// The root of a repository: its last commits and the files that differ from them.
fn repository(git: &FolderGit, t: &Theme, cx: &Context<FmApp>) -> Div {
    let row = || div().h(px(GIT_ROW_H)).flex().items_center().gap(px(12.));
    let text = |text: SharedString| small(text, cx).flex_1().min_w_0().truncate().text_color(t.fg_muted);
    let commit = |commit: &Commit| row().child(text(commit.subject.clone())).child(num(commit.age.clone(), cx).flex_none());
    let modified = |name: &SharedString| {
        let mark = GitStatus::Modified;
        row().child(num(mark.letter(), cx).flex_none().text_color(mark.color(t))).child(text(name.clone()))
    };
    let more = git.modified.len().saturating_sub(MODIFIED_ROWS);
    div()
        .flex_none()
        .mt(px(12.))
        .children(git.commits.iter().map(commit))
        .children(git.modified.iter().take(MODIFIED_ROWS).map(modified))
        .when(more > 0, |d| d.child(row().child(small(format!("and {}", count(more, "more file")), cx))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_long_label_gives_way() {
        // Widths of "Open in Image Viewer", "Open" and "Quick Look" at 13 px.
        assert!(room_for(133., 69., 348.));
        assert!(!room_for(133., 69., 300.));
        assert!(room_for(33., 69., 300.));
    }
}
