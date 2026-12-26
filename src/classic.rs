//! The classic design: how the application looked before Lumen. The theme `ash` is drawn with it.
//!
//! This is the old kit: sizes, buttons, keycaps, shadows and the way things were written. What a
//! region looks like is in its own child module (`sidebar/classic.rs`, `file_view/classic.rs` …),
//! which its `render` calls when [`theme::is_classic`]. State and behaviour are shared by both
//! designs; only drawing is doubled.

use std::path::Path;

use gpui::{
    App, BoxShadow, Div, ElementId, FontWeight, Hsla, SharedString, Stateful, div, hsla, point, prelude::*, px,
};

use crate::{
    fs_model::{self, Entry, FileType},
    git::GitStatus,
    icons::{Icon, icon},
    preview_content::{PreviewBody, archive_label},
    theme::{Columns, Theme, theme},
};

// ── sizes ────────────────────────────────────────────────────────────────────
pub const TABS_H: f32 = 36.;
pub const SIDEBAR_W: f32 = 230.;
pub const SIDEBAR_RAIL_W: f32 = 44.;
pub const TOOLBAR_H: f32 = 48.;
pub const PREVIEW_W: f32 = 340.;
pub const LIST_HEADER_H: f32 = 30.;
pub const ROW_H: f32 = 30.;
pub const FOOTER_H: f32 = 30.;
pub const HINTBAR_H: f32 = 34.;
/// Below this window width the preview pane is hidden.
pub const BREAK_PREVIEW: f32 = 1100.;
/// Below this window width the sidebar is a rail of icons.
pub const BREAK_SIDEBAR: f32 = 820.;

/// The side columns of a window `width` px wide.
pub fn columns(width: f32) -> Columns {
    Columns {
        sidebar: Some(if width < BREAK_SIDEBAR { SIDEBAR_RAIL_W } else { SIDEBAR_W }),
        pane: (width >= BREAK_PREVIEW).then_some(PREVIEW_W),
    }
}

// ── motion, milliseconds ─────────────────────────────────────────────────────
pub const DUR_FAST: u64 = 120;
pub const DUR_FLYOUT: u64 = 160;
pub const DUR_BASE: u64 = 220;

/// cubic-bezier(.2,.8,.2,1)
pub fn ease_standard(t: f32) -> f32 {
    crate::theme::cubic_bezier(0.2, 0.8, 0.2, 1.0, t)
}

// ── shadows ──────────────────────────────────────────────────────────────────

fn shadow(alpha: f32, drop: f32, blur: f32) -> Vec<BoxShadow> {
    vec![BoxShadow {
        color: hsla(0., 0., 0., alpha),
        offset: point(px(0.), px(drop)),
        blur_radius: px(blur),
        spread_radius: px(0.),
    }]
}

/// Menus, dialogs, popups.
pub fn shadow_overlay() -> Vec<BoxShadow> {
    shadow(0.45, 24., 60.)
}

pub fn shadow_quicklook() -> Vec<BoxShadow> {
    shadow(0.55, 30., 80.)
}

pub fn shadow_flyout() -> Vec<BoxShadow> {
    shadow(0.35, 18., 40.)
}

// ── kit ──────────────────────────────────────────────────────────────────────

/// Mono 10.5, uppercase, muted.
pub fn label(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = theme(cx);
    let text: SharedString = text.into();
    div()
        .font_family(t.font_mono.clone())
        .text_size(px(10.5))
        .text_color(t.fg_muted)
        .flex_none()
        .child(SharedString::from(text.to_uppercase()))
}

/// 20 high, mono 10.5, a line around it that is thicker below.
pub fn keycap(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = theme(cx);
    div()
        .h(px(20.))
        .min_w(px(20.))
        .px(px(5.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .border_1()
        .border_b_2()
        .border_color(t.line)
        .font_family(t.font_mono.clone())
        .text_size(px(10.5))
        .text_color(t.fg_muted)
        .child(text.into())
}

/// 30×30 icon button without a border. Add `.on_click(..)` yourself.
pub fn icon_button(id: impl Into<ElementId>, ic: Icon, cx: &App) -> Stateful<Div> {
    icon_button_sized(id, ic, 30., 15., cx)
}

pub fn icon_button_sized(id: impl Into<ElementId>, ic: Icon, box_size: f32, icon_size: f32, cx: &App) -> Stateful<Div> {
    let t = theme(cx);
    let (hover_bg, fg) = (t.surface_2, t.fg);
    div()
        .id(id)
        .size(px(box_size))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |s| s.bg(hover_bg))
        .child(icon(ic, icon_size).text_color(fg))
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// Filled with the accent.
    Primary,
    /// A line around it.
    Secondary,
    /// No border.
    Ghost,
}

/// Text button, 30 high, sans 12.5/500. Add `.on_click(..)` yourself.
pub fn button(id: impl Into<ElementId>, text: impl Into<SharedString>, kind: ButtonKind, cx: &App) -> Stateful<Div> {
    let t = theme(cx);
    let base = div()
        .id(id)
        .h(px(30.))
        .px(px(12.))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(8.))
        .font_family(t.font_sans.clone())
        .text_size(px(12.5))
        .font_weight(FontWeight::MEDIUM)
        .cursor_pointer()
        .child(text.into());
    let (accent, on_accent, line, fg, s2) = (t.accent, t.on_accent, t.line, t.fg, t.surface_2);
    match kind {
        ButtonKind::Primary => base.bg(accent).text_color(on_accent).hover(|s| s.opacity(0.9)),
        ButtonKind::Secondary => base.border_1().border_color(line).text_color(fg).hover(move |s| s.bg(s2)),
        ButtonKind::Ghost => base.text_color(fg).hover(move |s| s.bg(s2)),
    }
}

// ── how things were written ──────────────────────────────────────────────────

/// Tags in the order they had. They were called by their stored names.
pub const TAG_NAMES: [&str; 5] = ["red", "yellow", "green", "blue", "accent"];

/// Icon of a file by its name.
pub fn name_icon(name: &str, is_dir: bool) -> Icon {
    match FileType::from_name(name, is_dir) {
        FileType::Markdown => Icon::File,
        // `justfile` and its like were files without a type.
        FileType::Code if !name.contains('.') => Icon::File,
        other => other.icon(),
    }
}

pub fn type_icon(entry: &Entry) -> Icon {
    name_icon(&entry.name, entry.is_dir)
}

fn type_label(entry: &Entry) -> &'static str {
    match entry.file_type {
        FileType::Code if !entry.name.contains('.') => FileType::Text.label(),
        other => other.label(),
    }
}

pub fn git_color(status: GitStatus, t: &Theme) -> Hsla {
    match status {
        GitStatus::Modified => t.warn,
        GitStatus::Untracked => t.info,
        GitStatus::Added => t.ok,
        GitStatus::Deleted => t.err,
    }
}

/// `812B`, `2.8K`, `11.4M`, `182M`: one decimal below 100, none above.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024. && u < UNITS.len() - 1 {
        v /= 1024.;
        u += 1;
    }
    if v >= 100. { format!("{v:.0}{}", UNITS[u]) } else { format!("{v:.1}{}", UNITS[u]) }
}

/// `name/` for folders, the plain name otherwise.
pub fn display_name(entry: &Entry) -> SharedString {
    if entry.is_dir { format!("{}/", entry.name).into() } else { entry.name.clone() }
}

/// Size of a file, number of items in a folder, `—` when unknown.
pub fn size_label(entry: &Entry) -> String {
    match entry.child_count {
        _ if !entry.is_dir => format_size(entry.size),
        Some(n) => n.to_string(),
        None => "—".into(),
    }
}

/// `~/src/dots`; `Tags › red` for a tag view.
pub fn display_path(path: &Path) -> String {
    match fs_model::tag_of(path) {
        Some(tag) => format!("Tags › {tag}"),
        None => fs_model::display_path(path),
    }
}

/// The last part of a path, `~` for home; a tag by its name.
pub fn short_name(path: &Path) -> String {
    fs_model::tag_of(path).map_or_else(|| fs_model::short_name(path), str::to_string)
}

/// `type · size · perms` for files, `folder · n items · changed` for folders.
pub fn meta_line(entry: &Entry) -> String {
    if entry.is_dir {
        let count = match entry.child_count {
            Some(1) => "1 item".to_string(),
            Some(n) => format!("{n} items"),
            None => "— items".to_string(),
        };
        format!("folder · {count} · {}", fs_model::format_mtime(entry.modified))
    } else {
        format!("{} · {} · {}", type_label(entry), format_size(entry.size), fs_model::format_perms(entry.mode))
    }
}

/// `zstd · 2.8M → 11.4M · 214 files`
pub fn archive_summary(entry: &Entry, packed: u64, unpacked: u64, files: usize, partial: bool) -> String {
    format!(
        "{} · {} → {}{plus} · {files}{plus} {}",
        archive_label(&entry.path).unwrap_or("archive"),
        format_size(packed),
        format_size(unpacked),
        if files == 1 && !partial { "file" } else { "files" },
        plus = if partial { "+" } else { "" },
    )
}

/// The facts about a file, as they were called.
pub fn facts(entry: &Entry, body: &PreviewBody) -> Vec<(SharedString, SharedString)> {
    let row = |key: &'static str, value: String| (SharedString::from(key), SharedString::from(value));
    match body {
        PreviewBody::Image { width, height, format, colour, created, .. } => {
            let mut facts = Vec::new();
            if *width > 0 && *height > 0 {
                facts.push(row("size", format!("{width} × {height}")));
            }
            facts.push(row("format", match colour {
                Some(colour) => format!("{format} · {colour}"),
                None => format.to_string(),
            }));
            facts.push(row("created", fs_model::format_mtime(created.or(entry.modified))));
            facts.push(row("file size", format_size(entry.size)));
            facts
        }
        PreviewBody::Other { meta } => {
            let special = |kind: &str| Some(match kind {
                "Named pipe" => "fifo",
                "Socket" => "socket",
                "Character device" => "character device",
                "Block device" => "block device",
                "Special file" => "special file",
                _ => return None,
            });
            let kind = |value: &str| match (special(value), entry.file_type, entry.extension()) {
                (Some(kind), ..) => kind.to_string(),
                (_, FileType::Binary, Some(ext)) => format!("{} file", ext.to_lowercase()),
                (_, FileType::Binary, None) => "binary".to_string(),
                (_, ft, Some(ext)) => format!("{} · {}", ft.label(), ext.to_lowercase()),
                (_, ft, None) => ft.label().to_string(),
            };
            meta.iter()
                .map(|(key, value)| match key.as_ref() {
                    "Kind" => row("type", kind(value)),
                    "Size" => row("size", format_size(entry.size)),
                    "Changed" => row("modified", value.to_string()),
                    "Access" => row("perms", value.to_string()),
                    "Length" => row("duration", value.to_string()),
                    "Frame" => row("frame", value.replace('×', " × ")),
                    "Codec" => row("codec", value.replace(", ", " · ")),
                    other => (other.to_lowercase().into(), value.clone()),
                })
                .collect()
        }
        _ => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(name: &str, is_dir: bool) -> Entry {
        Entry {
            name: name.to_string().into(),
            path: Path::new("/x").join(name),
            is_dir,
            is_symlink: false,
            symlink_target: None,
            size: 2150,
            child_count: is_dir.then_some(12),
            modified: None,
            mode: 0o644,
            hidden: false,
            file_type: FileType::from_name(name, is_dir),
        }
    }

    #[test]
    fn old_words() {
        assert_eq!(meta_line(&entry("README.md", false)), "markdown · 2.1K · rw-r--r--");
        assert_eq!(meta_line(&entry("niri", true)), "folder · 12 items · —");
        assert_eq!(size_label(&entry("niri", true)), "12");
        assert_eq!(format_size(11_953_767), "11.4M");
        assert_eq!(
            archive_summary(&entry("a.tar.zst", false), 2_936_013, 11_953_767, 214, false),
            "zstd · 2.8M → 11.4M · 214 files"
        );
        assert_eq!(archive_summary(&entry("a.tar.gz", false), 10, 20, 3, true), "gzip · 10B → 20B+ · 3+ files");
        assert_eq!(display_path(&fs_model::tag_location("red")), "Tags › red");
    }

    #[test]
    fn old_facts() {
        let of = |name: &str, meta: &[(&str, &str)]| {
            let meta = meta.iter().map(|(k, v)| (k.to_string().into(), v.to_string().into())).collect();
            let facts = facts(&entry(name, false), &PreviewBody::Other { meta });
            facts.iter().map(|(k, v)| format!("{k} {v}")).collect::<Vec<_>>()
        };
        assert_eq!(of("a.mp4", &[("Kind", "MP4 video"), ("Frame", "1280×720"), ("Codec", "h264, aac")]), [
            "type video · mp4",
            "frame 1280 × 720",
            "codec h264 · aac"
        ]);
        assert_eq!(of("a.iso", &[("Kind", "ISO file"), ("Size", "2.1K, 2 150 bytes")]), ["type iso file", "size 2.1K"]);
        assert_eq!(of("p", &[("Kind", "Named pipe")]), ["type fifo"]);
    }
}
