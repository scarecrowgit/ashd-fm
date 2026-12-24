//! Modal dialogs: the transfer conflict dialog (SPEC §7), the permanent-delete confirmation
//! and the properties sheet.

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use gpui::{
    AnyElement, App, Context, Div, Entity, Focusable, MouseButton, ObjectFit, SharedString, Stateful, Window, div,
    img, prelude::*, px,
};

use super::{
    ConflictKeepBoth, ConflictRename, ConflictReplace, ConflictSkip, ConflictToggleAll, DialogAccept, Layer, card,
    modal_layer, present, refocus, truncate_middle,
};
use crate::{
    app::FmApp,
    fs_model::{self, FileType, display_path, format_count, format_mtime, format_perms, format_size},
    icons::icon,
    ops::{self, ConflictInfo, FileInfo, Job, Resolution, TransferKind},
    text_input::{TextInput, TextInputEvent},
    theme::{self, theme},
    ui::{ButtonKind, button, button_small, field, label, link, small, title},
};

// ── conflict ─────────────────────────────────────────────────────────────────

/// View state of the conflict dialog; reset whenever a different conflict is shown.
#[derive(Default)]
pub(super) struct ConflictUi {
    key: Option<(u64, PathBuf)>,
    pub apply_all: bool,
    pub renaming: bool,
}

/// The conflict on screen: the oldest job that is waiting for an answer.
pub(super) fn current_conflict(app: &FmApp) -> Option<(&Job, &ConflictInfo)> {
    app.ops.jobs.iter().find_map(|job| job.conflict.as_ref().map(|c| (job, c)))
}

pub(super) fn sync_conflict_ui(app: &mut FmApp) {
    let key = current_conflict(app).map(|(job, c)| (job.id, c.dst.path.clone()));
    if app.overlays.conflict.key != key {
        app.overlays.conflict = ConflictUi { key, apply_all: false, renaming: false };
    }
}

fn reply(app: &mut FmApp, resolution: Resolution, window: &mut Window, cx: &mut Context<FmApp>) {
    let Some((job_id, remaining)) = current_conflict(app).map(|(job, c)| (job.id, c.remaining)) else { return };
    let apply_to_all = app.overlays.conflict.apply_all && remaining > 0;
    app.overlays.conflict.renaming = false;
    ops::resolve_conflict(app, job_id, resolution, apply_to_all, cx);
    refocus(app, window);
    cx.notify();
}

fn start_rename(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    let Some((name, is_dir)) = current_conflict(app).map(|(_, c)| (c.src.name.clone(), c.src.is_dir)) else { return };
    let stem = ops::split_ext(&name, is_dir).0.len();
    app.overlays.rename_input.update(cx, |input, cx| {
        input.set_text(name, cx);
        input.select_range(0..stem, cx);
    });
    app.overlays.conflict.renaming = true;
    app.overlays.rename_input.focus_handle(cx).focus(window);
    cx.notify();
}

fn stop_rename(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    app.overlays.conflict.renaming = false;
    refocus(app, window);
    cx.notify();
}

/// The name in the field can be given to a file.
fn rename_is_valid(app: &FmApp, cx: &App) -> bool {
    let name = app.overlays.rename_input.read(cx).text().trim();
    !name.is_empty() && !name.contains('/') && name != "." && name != ".."
}

fn submit_rename(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    if rename_is_valid(app, cx) {
        let name = app.overlays.rename_input.read(cx).text().trim().to_string();
        reply(app, Resolution::Rename(name), window, cx);
    }
}

fn toggle_all(app: &mut FmApp, cx: &mut Context<FmApp>) {
    if current_conflict(app).is_some_and(|(_, c)| c.remaining > 0) {
        app.overlays.conflict.apply_all = !app.overlays.conflict.apply_all;
        cx.notify();
    }
}

/// "Stop copying": what is copied already stays, the rest is left alone.
fn stop_job(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    super::cancel(app, window, cx);
}

/// Events of the field behind "Rename".
pub(super) fn on_rename_input_event(
    app: &mut FmApp,
    _input: &Entity<TextInput>,
    event: &TextInputEvent,
    window: &mut Window,
    cx: &mut Context<FmApp>,
) {
    if !app.overlays.conflict.renaming {
        return;
    }
    match event {
        TextInputEvent::Submit => submit_rename(app, window, cx),
        TextInputEvent::Cancel => stop_rename(app, window, cx),
        TextInputEvent::Changed => cx.notify(),
        _ => {}
    }
}

/// One side of the question. The older of the two is dimmed.
fn conflict_side(heading: &'static str, info: &FileInfo, older: bool, cx: &App) -> Div {
    let t = theme(cx);
    const RADIUS: f32 = 8.;
    let faded = if older { 0.45 } else { 1. };
    let picture = if info.dims.is_some() {
        // A picture that fills its box is cut straight by it: round the corners with a frame
        // in the colour of the card.
        let out = px(-RADIUS);
        div()
            .relative()
            .size_full()
            .overflow_hidden()
            .child(img(info.path.clone()).size_full().object_fit(ObjectFit::Cover).opacity(faded))
            .child(
                div()
                    .absolute()
                    .top(out)
                    .left(out)
                    .right(out)
                    .bottom(out)
                    .border(px(RADIUS))
                    .border_color(t.surface)
                    .rounded(px(2. * RADIUS)),
            )
    } else {
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .bg(t.bg)
            .border_1()
            .border_color(t.line)
            .rounded(px(RADIUS))
            .opacity(faded)
            .child(icon(FileType::from_name(&info.name, info.is_dir).icon(), 24.).text_color(t.fg_muted))
    };
    let size = if info.is_dir { "Folder".to_string() } else { format_size(info.size) };
    let mut facts = format!("{size}, {}", format_mtime(info.modified));
    if let Some((w, h)) = info.dims {
        facts += &format!(", {w}×{h}");
    }
    div()
        .flex_1()
        .min_w_0()
        .child(small(heading, cx))
        .child(div().h(px(72.)).my(px(8.)).child(picture))
        .child(
            div()
                .truncate()
                .font_family(t.font_mono.clone())
                .text_size(px(12.))
                .line_height(px(16.))
                .child(facts),
        )
}

/// A box that is ticked or not, 14×14 in a 32 px high row.
fn check(id: &'static str, text: String, on: bool, cx: &App) -> Stateful<Div> {
    let t = theme(cx);
    let mark = div().size(px(14.)).flex_none().rounded(px(4.));
    div()
        .id(id)
        .h(px(32.))
        .flex()
        .items_center()
        .gap(px(9.))
        .text_size(px(theme::TEXT_SMALL))
        .line_height(px(19.))
        .text_color(if on { t.fg_strong } else { t.fg_muted })
        .cursor_pointer()
        .child(if on {
            mark.border_4().border_color(t.accent).bg(t.surface)
        } else {
            mark.border_1().border_color(t.line_strong)
        })
        .child(text)
}

pub(super) fn render_conflict(app: &FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let (job, conflict) = current_conflict(app)?;
    let t = theme(cx).clone();
    let ui = &app.overlays.conflict;
    let (doing, stop) = match job.kind {
        TransferKind::Copy => ("copying", "Stop copying"),
        TransferKind::Move => ("moving", "Stop moving"),
        TransferKind::Link => ("linking", "Stop linking"),
    };
    let caption = format!(
        "Conflict {} of {}, {doing} to {}",
        conflict.index,
        conflict.index + conflict.remaining,
        fs_model::short_name(&job.to)
    );
    let ours_newer = match (conflict.src.modified, conflict.dst.modified) {
        (Some(a), Some(b)) if a != b => Some(a > b),
        _ => None,
    };
    let ours = match ours_newer {
        Some(true) => "Yours, newer",
        Some(false) => "Yours, older",
        None => "Yours",
    };

    let mut content = div()
        .p(px(24.))
        .flex()
        .flex_col()
        .child(label(caption, cx).truncate())
        .child(title(format!("{} is already there", conflict.dst.name), cx).mt(px(10.)).truncate())
        .child(
            div()
                .flex()
                .gap(px(24.))
                .my(px(20.))
                .child(conflict_side(ours, &conflict.src, ours_newer == Some(false), cx))
                .child(conflict_side("In the folder", &conflict.dst, ours_newer == Some(true), cx)),
        );

    if ui.renaming {
        let valid = rename_is_valid(app, cx);
        let focused = app.overlays.rename_input.read(cx).is_focused(window);
        content = content
            .child(field(focused, cx).child(app.overlays.rename_input.clone()))
            .when(!valid, |d| d.child(small("A name is needed, without a slash in it.", cx).mt(px(8.)).text_color(t.fg)))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .mt(px(18.))
                    .child(
                        button("conflict-rename-ok", "Rename", ButtonKind::Primary, cx)
                            .when(!valid, |b| b.opacity(0.4))
                            .on_click(cx.listener(|app, _, window, cx| submit_rename(app, window, cx))),
                    )
                    .child(
                        button("conflict-rename-back", "Back", ButtonKind::Secondary, cx)
                            .on_click(cx.listener(|app, _, window, cx| stop_rename(app, window, cx))),
                    ),
            );
    } else {
        if conflict.remaining > 0 {
            let text = match conflict.remaining {
                1 => "Do the same for the other one".to_string(),
                n => format!("Do the same for the other {n}"),
            };
            content = content.child(
                div().flex().child(
                    check("conflict-apply-all", text, ui.apply_all, cx)
                        .on_click(cx.listener(|app, _, _, cx| toggle_all(app, cx))),
                ),
            );
        }
        // A folder is not replaced by a folder: what is inside goes into it.
        let merge = conflict.src.is_dir && conflict.dst.is_dir;
        let answer = |id: &'static str, text: &'static str, kind: ButtonKind, resolution: Resolution, cx: &mut Context<FmApp>| {
            button(id, text, kind, cx)
                .on_click(cx.listener(move |app, _, window, cx| reply(app, resolution.clone(), window, cx)))
        };
        content = content.child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .mt(px(18.))
                .child(answer(
                    "conflict-replace",
                    if merge { "Merge" } else { "Replace" },
                    ButtonKind::Primary,
                    Resolution::Replace,
                    cx,
                ))
                .child(answer("conflict-keep", "Keep both", ButtonKind::Secondary, Resolution::KeepBoth, cx))
                .child(answer("conflict-skip", "Skip", ButtonKind::Secondary, Resolution::Skip, cx))
                .child(
                    button("conflict-rename", "Rename", ButtonKind::Secondary, cx)
                        .on_click(cx.listener(|app, _, window, cx| start_rename(app, window, cx))),
                )
                .child(div().flex_1())
                .child(
                    link("conflict-stop", stop, cx)
                        .flex_none()
                        .on_click(cx.listener(|app, _, window, cx| stop_job(app, window, cx))),
                ),
        );
    }

    // While the name is being edited the letter keys belong to the text field.
    let context = if ui.renaming { "FmConflictRename" } else { "FmConflict" };
    let layer = modal_layer(app, Layer::Conflict, context, true, cx)
        .on_action(cx.listener(|app, _: &ConflictSkip, window, cx| reply(app, Resolution::Skip, window, cx)))
        .on_action(cx.listener(|app, _: &ConflictKeepBoth, window, cx| reply(app, Resolution::KeepBoth, window, cx)))
        .on_action(cx.listener(|app, _: &ConflictRename, window, cx| start_rename(app, window, cx)))
        .on_action(cx.listener(|app, _: &ConflictReplace, window, cx| reply(app, Resolution::Replace, window, cx)))
        .on_action(cx.listener(|app, _: &ConflictToggleAll, _, cx| toggle_all(app, cx)));
    Some(present(layer, card(560., content, cx), ("conflict", job.id)))
}

// ── permanent delete ─────────────────────────────────────────────────────────

fn accept_delete(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    if let Some(paths) = app.overlays.confirm.take() {
        ops::delete_permanently(app, paths, cx);
    }
    refocus(app, window);
    cx.notify();
}

fn close_confirm(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    app.overlays.confirm = None;
    refocus(app, window);
    cx.notify();
}

/// `a, b and c`, or the first three `and 4 more`.
fn list_names(names: &[String]) -> String {
    const SHOWN: usize = 3;
    match names {
        [] => String::new(),
        [one] => one.clone(),
        [first @ .., last] if names.len() <= SHOWN => format!("{} and {last}", first.join(", ")),
        _ => format!("{} and {} more", names[..SHOWN].join(", "), names.len() - SHOWN),
    }
}

pub(super) fn render_confirm(app: &FmApp, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let paths = app.overlays.confirm.as_ref()?;
    let t = theme(cx).clone();
    let one = paths.len() == 1;
    let trash = fs_model::trash_dir();
    let warning = if paths.iter().all(|p| p.starts_with(&trash)) {
        "This cannot be undone."
    } else if one {
        "It skips the trash. This cannot be undone."
    } else {
        "They skip the trash. This cannot be undone."
    };
    let mut names: Vec<String> = paths.iter().map(|p| truncate_middle(&ops::name_of(p), 44)).collect();
    names.sort_by(|a, b| fs_model::natural_cmp(a, b));

    let content = div()
        .p(px(24.))
        .child(title(format!("Delete {} for good?", ops::plural(paths.len() as u64, "item")), cx))
        .child(div().mt(px(8.)).mb(px(14.)).text_color(t.fg_muted).child(warning))
        .child(
            div()
                .font_family(t.font_mono.clone())
                .text_size(px(13.))
                .line_height(px(20.))
                .text_color(t.fg_muted)
                .child(list_names(&names)),
        )
        .child(
            div()
                .flex()
                .gap(px(8.))
                .mt(px(22.))
                .child(
                    button("confirm-delete", "Delete", ButtonKind::Primary, cx)
                        .on_click(cx.listener(|app, _, window, cx| accept_delete(app, window, cx))),
                )
                .child(
                    button("confirm-cancel", if one { "Keep it" } else { "Keep them" }, ButtonKind::Secondary, cx)
                        .on_click(cx.listener(|app, _, window, cx| close_confirm(app, window, cx))),
                ),
        );

    let layer = modal_layer(app, Layer::Confirm, "FmDialog", true, cx)
        .on_action(cx.listener(|app, _: &DialogAccept, window, cx| accept_delete(app, window, cx)))
        .on_mouse_down(MouseButton::Left, cx.listener(|app, _, window, cx| close_confirm(app, window, cx)));
    Some(present(layer, card(440., content, cx), ("confirm", app.overlays.seq)))
}

// ── properties ───────────────────────────────────────────────────────────────

pub(super) struct Properties {
    path: PathBuf,
    name: SharedString,
    rows: Vec<(&'static str, SharedString)>,
}

/// `uid` → user name from a passwd / group style file.
fn lookup_id(file: &str, id: u32) -> Option<String> {
    let text = fs::read_to_string(file).ok()?;
    text.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        (fields.nth(1)?.parse::<u32>().ok()? == id).then(|| name.to_string())
    })
}

/// `Nix source`, `PNG picture`, `Archive`: what a file is, in words.
fn kind_words(name: &str, is_dir: bool) -> String {
    let ext = name.rsplit_once('.').filter(|(stem, _)| !stem.is_empty()).map(|(_, e)| e.to_lowercase()).unwrap_or_default();
    let source = |language: &str| format!("{language} source");
    match FileType::from_name(name, is_dir) {
        FileType::Folder => "Folder".into(),
        FileType::Markdown => "Markdown".into(),
        FileType::Text => "Text".into(),
        FileType::Archive => "Archive".into(),
        FileType::Pdf => "PDF document".into(),
        FileType::Image => format!("{} picture", ext.to_uppercase()),
        FileType::Audio => format!("{} sound", ext.to_uppercase()),
        FileType::Video => format!("{} video", ext.to_uppercase()),
        FileType::Binary => "File".into(),
        FileType::Code => match ext.as_str() {
            "nix" => source("Nix"),
            "rs" => source("Rust"),
            "py" => source("Python"),
            "js" | "jsx" => source("JavaScript"),
            "ts" | "tsx" => source("TypeScript"),
            "c" | "h" => source("C"),
            "cpp" | "hpp" => source("C++"),
            "go" => source("Go"),
            "java" => source("Java"),
            "kt" => source("Kotlin"),
            "lua" => source("Lua"),
            "rb" => source("Ruby"),
            "swift" => source("Swift"),
            "zig" => source("Zig"),
            "hs" => source("Haskell"),
            "sh" | "bash" | "zsh" | "fish" => "Shell script".into(),
            "lock" => "Lock file".into(),
            "html" | "css" | "scss" | "xml" | "json" | "yaml" | "yml" | "toml" | "sql" | "kdl" => {
                if ext == "yml" { "YAML".into() } else { ext.to_uppercase() }
            }
            _ => "Source code".into(),
        },
    }
}

/// `6.8K, 6 961 bytes`; the bytes alone when there are few.
fn size_words(bytes: u64) -> String {
    let exact = match bytes {
        1 => "1 byte".to_string(),
        n => format!("{} bytes", format_count(n as usize)),
    };
    if bytes < 1024 { exact } else { format!("{}, {exact}", format_size(bytes)) }
}

/// `Fri 13 Nov, 13:02`, with the year when it is another one.
fn changed_words(at: Option<std::time::SystemTime>) -> String {
    use chrono::{DateTime, Datelike, Local};
    let Some(at) = at else { return "Unknown".into() };
    let at: DateTime<Local> = at.into();
    let same_year = at.year() == Local::now().year();
    at.format(if same_year { "%a %-d %b, %H:%M" } else { "%a %-d %b %Y, %H:%M" }).to_string()
}

/// Everything the sheet shows (blocking: folder sizes are summed recursively).
fn read_properties(path: &Path) -> Vec<(&'static str, SharedString)> {
    let folder = path.parent().map(display_path).unwrap_or_default();
    let Ok(meta) = fs::symlink_metadata(path) else {
        return vec![("Kind", "No longer there".into()), ("Folder", folder.into())];
    };
    let name = ops::name_of(path);
    let is_dir = meta.is_dir();
    let kind = if meta.file_type().is_symlink() {
        fs::read_link(path).map_or("Link".to_string(), |target| format!("Link to {}", target.display()))
    } else {
        kind_words(&name, is_dir)
    };
    let size = if is_dir {
        let (bytes, files) = ops::tree_size(path, None);
        let files = if files == 1 { "1 file".to_string() } else { format!("{} files", format_count(files as usize)) };
        format!("{} in {files}", format_size(bytes))
    } else {
        size_words(meta.len())
    };
    let owner = format!(
        "{}:{}",
        lookup_id("/etc/passwd", meta.uid()).unwrap_or_else(|| meta.uid().to_string()),
        lookup_id("/etc/group", meta.gid()).unwrap_or_else(|| meta.gid().to_string())
    );
    vec![
        ("Kind", kind.into()),
        ("Size", size.into()),
        ("Folder", folder.into()),
        ("Changed", changed_words(meta.modified().ok()).into()),
        ("Owner", owner.into()),
        ("Access", format!("{}, {:o}", format_perms(meta.mode()), meta.mode() & 0o7777).into()),
    ]
}

pub(super) fn open_properties(app: &mut FmApp, path: PathBuf, window: &mut Window, cx: &mut Context<FmApp>) {
    // What the listing already knows is shown at once; the rest arrives from the background.
    let known = app.tab().entries.iter().find(|e| e.path == path);
    let wait = || SharedString::from("…");
    let rows = vec![
        ("Kind", known.map_or_else(wait, |e| kind_words(&e.name, e.is_dir).into())),
        ("Size", wait()),
        ("Folder", path.parent().map(display_path).unwrap_or_default().into()),
        ("Changed", known.map_or_else(wait, |e| changed_words(e.modified).into())),
        ("Owner", wait()),
        ("Access", wait()),
    ];
    app.overlays.properties = Some(Properties { name: ops::name_of(&path).into(), path: path.clone(), rows });
    app.overlays.next_seq();
    refocus(app, window);
    cx.notify();

    let task = cx.background_spawn({
        let path = path.clone();
        async move { read_properties(&path) }
    });
    cx.spawn(async move |this, cx| {
        let rows = task.await;
        this.update(cx, |app, cx| {
            if let Some(properties) = app.overlays.properties.as_mut().filter(|p| p.path == path) {
                properties.rows = rows;
                cx.notify();
            }
        })
        .ok();
    })
    .detach();
}

fn close_properties(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    app.overlays.properties = None;
    refocus(app, window);
    cx.notify();
}

pub(super) fn render_properties(app: &FmApp, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let properties = app.overlays.properties.as_ref()?;
    let t = theme(cx).clone();

    let facts = properties.rows.iter().map(|(key, value)| {
        div()
            .h(px(28.))
            .flex()
            .items_center()
            .gap(px(12.))
            .child(small(*key, cx).w(px(96.)).flex_none())
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(t.font_mono.clone())
                    .text_size(px(13.))
                    .child(value.clone()),
            )
    });

    let on = crate::sidebar::tags_for(app, &properties.path);
    let (pressed, hovered) = (t.line, t.surface_2);
    let tags = crate::sidebar::TAG_NAMES.iter().enumerate().map(|(ix, name)| {
        let is_on = on.iter().any(|tag| tag.as_ref() == *name);
        let tip: SharedString = fs_model::tag_label(name).to_string().into();
        div()
            .id(("properties-tag", ix))
            .size(px(30.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(t.radius_row)
            .cursor_pointer()
            .map(|d| if is_on { d.bg(pressed) } else { d.hover(move |s| s.bg(hovered)) })
            .child(div().size(px(9.)).rounded_full().bg(t.spectrum[ix % t.spectrum.len()]))
            .tooltip(move |_, cx| cx.new(|_| crate::ui::TextTip(tip.clone())).into())
            .on_click(cx.listener(move |app, _, _, cx| {
                let Some(path) = app.overlays.properties.as_ref().map(|p| p.path.clone()) else { return };
                if is_on {
                    crate::sidebar::remove_tag(app, &path, name, cx);
                } else {
                    crate::sidebar::add_tag(app, &path, name, cx);
                }
                cx.notify();
            }))
    });

    let content = div()
        .p(px(24.))
        .child(title(properties.name.clone(), cx).truncate())
        .child(div().mt(px(14.)).mb(px(16.)).children(facts))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.))
                .pt(px(14.))
                .border_t_1()
                .border_color(t.line)
                .child(small("Tags", cx).mr(px(8.)))
                .children(tags)
                .child(div().flex_1())
                .child(
                    button_small("properties-close", "Close", ButtonKind::Secondary, cx)
                        .on_click(cx.listener(|app, _, window, cx| close_properties(app, window, cx))),
                ),
        );

    let layer = modal_layer(app, Layer::Properties, "FmDialog", true, cx)
        .on_action(cx.listener(|app, _: &DialogAccept, window, cx| close_properties(app, window, cx)))
        .on_mouse_down(MouseButton::Left, cx.listener(|app, _, window, cx| close_properties(app, window, cx)));
    Some(present(layer, card(440., content, cx), ("properties", app.overlays.seq)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_in_one_line() {
        let names = |n: usize| (0..n).map(|i| format!("f{i}")).collect::<Vec<_>>();
        assert_eq!(list_names(&names(1)), "f0");
        assert_eq!(list_names(&names(2)), "f0 and f1");
        assert_eq!(list_names(&names(3)), "f0, f1 and f2");
        assert_eq!(list_names(&names(4)), "f0, f1, f2 and 1 more");
    }

    #[test]
    fn words_for_files() {
        assert_eq!(kind_words("flake.nix", false), "Nix source");
        assert_eq!(kind_words("palette.png", false), "PNG picture");
        assert_eq!(kind_words("config.yml", false), "YAML");
        assert_eq!(kind_words("docs", true), "Folder");
        assert_eq!(size_words(6_961), "6.8K, 6 961 bytes");
        assert_eq!(size_words(912), "912 bytes");
        assert_eq!(size_words(1), "1 byte");
    }
}
