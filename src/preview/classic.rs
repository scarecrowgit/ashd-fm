//! The classic design of the pane at the right: name and facts of the file under the cursor over
//! the beginning of what is in it.

use std::{path::Path, time::Duration};

use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, FontWeight, HighlightStyle, Hsla, ObjectFit, SharedString,
    StyledText, div, img, prelude::*, px, relative,
};

use super::{extract_here, path_key};
use crate::{
    actions::ToggleQuickLook,
    app::FmApp,
    classic::{self, ButtonKind, button, display_name, format_size, git_color, label, size_label, type_icon},
    fs_model::Entry,
    git::{Commit, GitStatus},
    icons::{Icon, icon},
    preview_content::{ArchiveEntry, FolderGit, Line, PreviewBody, PreviewData, Syn},
    theme::{Theme, theme},
};

/// Rows shown before "+ N more".
const FOLDER_ROWS: usize = 12;
const ARCHIVE_ROWS: usize = 14;
const TEXT_LINES: usize = 60;
const MODIFIED_ROWS: usize = 6;
const PAD: f32 = 16.;
/// Content width: pane − left line − 2 × padding.
const INNER_W: f32 = classic::PREVIEW_W - 1. - 2. * PAD;
const IMAGE_MAX_H: f32 = 220.;
/// Images larger than this are described but not decoded for the pane.
const IMAGE_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Fade of a new body.
const SWAP_MS: u64 = 100;

pub(super) fn render(app: &mut FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let pane = div()
        .id("preview-pane")
        .w(px(classic::PREVIEW_W))
        .flex_none()
        .h_full()
        .flex()
        .flex_col()
        .gap(px(14.))
        .p(px(PAD))
        .border_l_1()
        .border_color(t.line)
        .text_color(t.fg)
        .overflow_hidden();

    let Some(data) = app.preview.data.clone() else {
        return if app.preview.loading {
            pane.child(skeleton(&t)).into_any_element()
        } else {
            pane.child(label("Nothing selected", cx)).into_any_element()
        };
    };

    let header = div()
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(4.))
        .pb(px(12.))
        .border_b_1()
        .border_color(t.line)
        .child(
            div()
                .font_family(t.font_mono.clone())
                .text_size(px(14.))
                .font_weight(FontWeight::MEDIUM)
                .truncate()
                .child(data.entry.name.clone()),
        )
        .child(label(classic::meta_line(&data.entry), cx).truncate());

    let content = match &data.body {
        PreviewBody::Folder { items, git } => folder_body(&data, items, git.as_ref(), &t, cx),
        PreviewBody::Text { lines, truncated } => text_body(lines, *truncated, data.entry.size == 0, &t, cx),
        PreviewBody::Markdown { source_lines, .. } => text_body(source_lines, false, data.entry.size == 0, &t, cx),
        PreviewBody::Image { path, width, height, .. } => {
            image_body(path, *width, *height, data.entry.size, &classic::facts(&data.entry, &data.body), &t)
        }
        PreviewBody::Archive { packed, unpacked, files, partial, entries, .. } => {
            let summary = classic::archive_summary(&data.entry, *packed, *unpacked, *files, *partial);
            archive_body(app, &data.entry, summary, entries, &t, cx)
        }
        PreviewBody::Other { .. } => meta_grid(&classic::facts(&data.entry, &data.body), &t),
        PreviewBody::Error(message) => div()
            .font_family(t.font_mono.clone())
            .text_size(px(11.5))
            .line_height(relative(1.6))
            .text_color(t.err)
            .child(message.clone()),
    };

    let key = path_key(&data.entry.path);
    let body = div()
        .id(("preview-body", key))
        .flex_1()
        .min_h_0()
        .w_full()
        .overflow_y_scroll()
        .overflow_x_hidden()
        .child(content.w_full())
        .with_animation(
            ("preview-swap", key),
            Animation::new(Duration::from_millis(SWAP_MS)).with_easing(classic::ease_standard),
            |el, delta| el.opacity(delta),
        );

    pane.child(header).child(body).into_any_element()
}

/// First load: header-shaped bars plus a few rows, pulsing like the list skeleton (SPEC §6).
fn skeleton(t: &Theme) -> impl IntoElement + use<> {
    let bar = |w: f32, h: f32| div().w(px(w)).h(px(h)).flex_none().bg(t.line);
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(bar(150., 14.))
        .child(bar(210., 9.))
        .child(div().h(px(1.)).w_full().mt(px(2.)).mb(px(4.)).bg(t.line))
        .children([190., 240., 130., 220., 170.].into_iter().map(|w| bar(w, 10.)))
        .with_animation(
            "preview-skeleton",
            Animation::new(Duration::from_millis(1400)).repeat().with_easing(gpui::pulsating_between(0.35, 0.8)),
            |el, delta| el.opacity(delta),
        )
}

fn syn_color(syn: Syn, t: &Theme) -> Option<Hsla> {
    match syn {
        // Words of a language that are no keywords did not stand out.
        Syn::Plain | Syn::Name => None,
        Syn::Keyword | Syn::Heading => Some(t.syn_keyword),
        Syn::String => Some(t.syn_string),
        Syn::Number => Some(t.syn_number),
        Syn::Comment => Some(t.syn_comment),
    }
}

/// Longest part of one source line that is drawn (minified files have lines of megabytes).
const MAX_LINE_BYTES: usize = 4096;

/// One source line as a single text element with colours. Inherits font, size and line height from
/// its parent; never wraps (the parent clips).
pub fn styled_line(line: &Line, t: &Theme) -> StyledText {
    let mut text = String::new();
    let mut highlights = Vec::with_capacity(line.len());
    for span in line {
        let mut end = span.text.len().min(MAX_LINE_BYTES.saturating_sub(text.len()));
        while !span.text.is_char_boundary(end) {
            end -= 1;
        }
        let start = text.len();
        text.push_str(&span.text[..end]);
        if let Some(color) = syn_color(span.syn, t)
            && text.len() > start
        {
            highlights.push((start..text.len(), HighlightStyle { color: Some(color), ..Default::default() }));
        }
    }
    if text.is_empty() {
        // Keeps the height of blank lines.
        text.push(' ');
    }
    StyledText::new(text).with_highlights(highlights)
}

fn more_label(text: String, cx: &Context<FmApp>) -> Div {
    label(text, cx).mt(px(4.))
}

fn text_body(lines: &[Line], truncated: bool, empty_file: bool, t: &Theme, cx: &Context<FmApp>) -> Div {
    if empty_file {
        return div().child(label("empty file", cx));
    }
    let mut col = div()
        .flex()
        .flex_col()
        .font_family(t.font_mono.clone())
        .text_size(px(11.5))
        .line_height(relative(1.7))
        .text_color(t.fg)
        .children(
            lines
                .iter()
                .take(TEXT_LINES)
                .map(|line| div().w_full().whitespace_nowrap().overflow_hidden().child(styled_line(line, t))),
        );
    if lines.len() > TEXT_LINES {
        let more = lines.len() - TEXT_LINES;
        col = col.child(more_label(format!("+ {more}{} more lines", if truncated { "+" } else { "" }), cx));
    }
    col
}

/// icon 13 · name (mono 11.5, flexible, ellipsis) · right-aligned muted size.
fn entry_row(ic: Icon, icon_color: Hsla, name: SharedString, size: SharedString, indent: f32, t: &Theme) -> Div {
    div()
        .flex()
        .items_center()
        .gap(px(10.))
        .pl(px(indent))
        .font_family(t.font_mono.clone())
        .text_size(px(11.5))
        .child(icon(ic, 13.).text_color(icon_color))
        .child(div().flex_1().min_w_0().truncate().child(name))
        .child(div().flex_none().text_size(px(11.)).text_color(t.fg_muted).child(size))
}

fn folder_body(data: &PreviewData, items: &[Entry], git: Option<&FolderGit>, t: &Theme, cx: &Context<FmApp>) -> Div {
    let mut col = div().flex().flex_col().gap(px(10.));
    if items.is_empty() {
        col = col.child(label("empty folder", cx));
    }
    col = col.children(items.iter().take(FOLDER_ROWS).map(|item| {
        entry_row(type_icon(item.file_type), t.fg, display_name(item), size_label(item).into(), 0., t)
    }));
    let total = data.folder_total.max(items.len());
    if total > FOLDER_ROWS {
        col = col.child(label(format!("+ {} more", total - FOLDER_ROWS), cx));
    }
    if let Some(git) = git {
        col = col.child(git_summary(&data.entry, git, t, cx));
    }
    col
}

fn git_summary(entry: &Entry, git: &FolderGit, t: &Theme, cx: &Context<FmApp>) -> Div {
    let mono = |color: Hsla| div().font_family(t.font_mono.clone()).text_size(px(11.5)).text_color(color);
    let commit_row = |commit: &Commit| {
        div()
            .flex()
            .gap(px(8.))
            .child(mono(t.accent).flex_none().child(commit.hash.clone()))
            .child(mono(t.fg).flex_1().min_w_0().truncate().child(commit.subject.clone()))
            .child(mono(t.fg_muted).flex_none().child(commit.age.clone()))
    };
    let modified_row = |name: &SharedString| {
        div()
            .flex()
            .gap(px(8.))
            .child(mono(git_color(GitStatus::Modified, t)).flex_none().child("M"))
            .child(mono(t.fg_muted).flex_1().min_w_0().truncate().child(name.clone()))
    };
    let mut col = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .mt(px(8.))
        .child(label(format!("git · {}/", entry.name), cx).truncate())
        .children(git.commits.iter().take(2).map(commit_row))
        .children(git.modified.iter().take(MODIFIED_ROWS).map(modified_row));
    if git.commits.is_empty() && git.modified.is_empty() {
        col = col.child(mono(t.fg_muted).child("no commits yet"));
    }
    if git.modified.len() > MODIFIED_ROWS {
        col = col.child(label(format!("+ {} more modified", git.modified.len() - MODIFIED_ROWS), cx));
    }
    col
}

/// 2 columns `90px | 1fr`, gap 4 10, mono 11.5, keys muted.
fn meta_grid(meta: &[(SharedString, SharedString)], t: &Theme) -> Div {
    div().flex().flex_col().gap(px(4.)).font_family(t.font_mono.clone()).text_size(px(11.5)).children(meta.iter().map(
        |(key, value)| {
            div()
                .flex()
                .gap(px(10.))
                .child(div().w(px(90.)).flex_none().truncate().text_color(t.fg_muted).child(key.clone()))
                .child(div().flex_1().min_w_0().truncate().child(value.clone()))
        },
    ))
}

fn image_body(
    path: &Path,
    width: u32,
    height: u32,
    file_size: u64,
    meta: &[(SharedString, SharedString)],
    t: &Theme,
) -> Div {
    // The box hugs the image's aspect ratio when the header told us the size.
    let box_w = INNER_W - 2.;
    let box_h = if width > 0 && height > 0 {
        (box_w * height as f32 / width as f32).clamp(48., IMAGE_MAX_H)
    } else {
        150.
    };
    let muted = t.fg_muted;
    let placeholder = move || icon(Icon::Image, 26.).text_color(muted).into_any_element();
    let picture = if file_size <= IMAGE_MAX_BYTES {
        img(path.to_path_buf())
            .size_full()
            .object_fit(ObjectFit::Contain)
            .with_fallback(placeholder)
            .into_any_element()
    } else {
        placeholder()
    };
    div()
        .flex()
        .flex_col()
        .gap(px(10.))
        .child(
            div()
                .w_full()
                .h(px(box_h + 2.))
                .flex_none()
                .flex()
                .items_center()
                .justify_center()
                .bg(t.bg)
                .border_1()
                .border_color(t.line)
                .overflow_hidden()
                .child(picture),
        )
        .child(meta_grid(meta, t))
}

fn archive_body(
    app: &FmApp,
    entry: &Entry,
    summary: String,
    entries: &[ArchiveEntry],
    t: &Theme,
    cx: &Context<FmApp>,
) -> Div {
    let mut col = div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(label(summary, cx).truncate())
        .children(entries.iter().take(ARCHIVE_ROWS).map(|e| {
            let (ic, name, size): (Icon, SharedString, SharedString) = if e.is_dir {
                (Icon::Folder, format!("{}/", e.name).into(), "".into())
            } else {
                (Icon::File, e.name.clone(), format_size(e.size).into())
            };
            // Deep trees stop indenting before the name column disappears.
            entry_row(ic, t.fg_muted, name, size, 14. * e.depth.min(8) as f32, t)
        }));
    if entries.len() > ARCHIVE_ROWS {
        col = col.child(label(format!("+ {} more", entries.len() - ARCHIVE_ROWS), cx));
    }

    let busy = app.preview.extracting.as_deref() == Some(entry.path.as_path());
    let small = |b: gpui::Stateful<Div>| b.h(px(26.)).text_size(px(11.5));
    let mut extract =
        small(button("preview-extract", if busy { "Extracting…" } else { "Extract here" }, ButtonKind::Primary, cx));
    if busy || app.preview.extracting.is_some() {
        extract = extract.opacity(0.6).cursor_default();
    } else {
        let archive = entry.path.clone();
        extract = extract.on_click(cx.listener(move |this, _, _, cx| extract_here(this, archive.clone(), cx)));
    }
    // What is in it, all of it, is in Quick Look.
    let browse = small(button("preview-browse", "Browse", ButtonKind::Secondary, cx))
        .on_click(|_, window, cx| window.dispatch_action(Box::new(ToggleQuickLook), cx));
    col = col.child(div().flex().gap(px(6.)).mt(px(10.)).child(extract).child(browse));

    col
}
