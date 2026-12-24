//! What a file opens in: one rule for Enter, the first item of its menu, the button of the
//! details pane and Quick Look. The user's default application comes first; without one, text
//! opens in nvim and pictures in imv when they are installed; the rest is left to `xdg-open`.

use std::path::Path;

use gpui::{AppContext as _, Context, SharedString};

use super::menu::{AppChoice, Caps, default_app, file_mime, launch, runs};
use crate::{app::FmApp, fs_model::FileType, ops, preview_content::PreviewBody};

/// Files of one kind for the desktop: the extension, or the whole name without one.
fn key(path: &Path) -> String {
    path.extension().or(path.file_name()).unwrap_or_default().to_string_lossy().to_lowercase()
}

/// The type of a file by its name, or by what is in it once the preview has read it.
fn file_type(app: &FmApp, path: &Path) -> FileType {
    let by_name = FileType::from_name(&ops::name_of(path), false);
    let is_text = matches!(by_name, FileType::Text | FileType::Code | FileType::Markdown);
    match app.preview.data.as_ref().filter(|data| data.entry.path == path).map(|data| &data.body) {
        Some(PreviewBody::Text { .. } | PreviewBody::Markdown { .. }) if !is_text => FileType::Text,
        Some(PreviewBody::Image { .. }) => FileType::Image,
        Some(PreviewBody::Other { .. }) if is_text => FileType::Binary,
        _ => by_name,
    }
}

/// Kinds of files whose program is named on buttons and in menus.
fn is_named(file_type: FileType) -> bool {
    matches!(file_type, FileType::Text | FileType::Code | FileType::Markdown | FileType::Image)
}

/// The program for a type without a default application, if it is installed.
fn own_program(file_type: FileType, caps: &Caps) -> Option<AppChoice> {
    match file_type {
        FileType::Text | FileType::Code | FileType::Markdown if caps.nvim && caps.terminal.is_some() => {
            Some(AppChoice::new("nvim", true))
        }
        FileType::Image if caps.imv => Some(AppChoice::new("imv", false)),
        _ => None,
    }
}

/// `nvim`, which the desktop calls "Neovim wrapper" or so; otherwise the desktop's name.
pub(super) fn short_name(app: &AppChoice) -> &str {
    ["nvim", "imv"].into_iter().find(|program| runs(&app.exec, program)).unwrap_or(&app.name)
}

/// `Open in nvim`, `Open in Zed`, or `Open` when no program is named.
fn label_for(file_type: FileType, default: Option<&AppChoice>, caps: &Caps) -> String {
    if !is_named(file_type) {
        return "Open".into();
    }
    match default {
        Some(app) => format!("Open in {}", short_name(app)),
        None => own_program(file_type, caps).map_or("Open".into(), |app| format!("Open in {}", app.name)),
    }
}

/// What the button or menu item that opens the file `path` says.
pub fn label(app: &FmApp, path: &Path) -> SharedString {
    let default = app.overlays.defaults.get(&key(path)).and_then(Option::as_ref);
    label_for(file_type(app, path), default, &app.overlays.caps).into()
}

/// Look up the default application for files like `path`, if that has not been done yet, so
/// that [`label`] can name it.
pub fn look_up(app: &mut FmApp, path: &Path, cx: &mut Context<FmApp>) {
    let key = key(path);
    if !is_named(file_type(app, path)) || app.overlays.defaults.contains_key(&key) {
        return;
    }
    app.overlays.defaults.insert(key.clone(), None);
    let path = path.to_path_buf();
    let task = cx.background_spawn(async move { file_mime(&path).and_then(|mime| default_app(&mime)) });
    cx.spawn(async move |this, cx| {
        let default = task.await;
        this.update(cx, |app, cx| remember(app, key, default, cx)).ok();
    })
    .detach();
}

fn remember(app: &mut FmApp, key: String, default: Option<AppChoice>, cx: &mut Context<FmApp>) {
    if app.overlays.defaults.get(&key) != Some(&default) {
        app.overlays.defaults.insert(key, default);
        cx.notify();
    }
}

/// The menu has just asked the desktop about `path`: keep the answer.
pub(super) fn found_default(app: &mut FmApp, path: &Path, default: Option<AppChoice>, cx: &mut Context<FmApp>) {
    remember(app, key(path), default, cx);
}

/// Open a file with the user's default application, or see the module doc.
pub fn open(app: &mut FmApp, path: &Path, cx: &mut Context<FmApp>) {
    let file_type = file_type(app, path);
    if !is_named(file_type) {
        return ops::open_external(path, cx);
    }
    let path = path.to_path_buf();
    // Asked again: the default may have changed since the button was drawn.
    let task = cx.background_spawn({
        let path = path.clone();
        async move { file_mime(&path).and_then(|mime| default_app(&mime)) }
    });
    cx.spawn(async move |this, cx| {
        let default = task.await;
        this.update(cx, |app, cx| {
            remember(app, key(&path), default.clone(), cx);
            match default.or_else(|| own_program(file_type, &app.overlays.caps)) {
                Some(program) => launch(app, &program, &path, cx),
                None => ops::open_external(&path, cx),
            }
        })
        .ok();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_name_for_the_program() {
        let caps = Caps { tar: true, terminal: Some("kitty".into()), nvim: true, imv: false };
        let app = |name: &str, exec: &str| AppChoice { exec: exec.into(), ..AppChoice::new(name, false) };
        assert_eq!(label_for(FileType::Code, None, &caps), "Open in nvim");
        assert_eq!(label_for(FileType::Image, None, &caps), "Open"); // no imv
        assert_eq!(label_for(FileType::Video, None, &caps), "Open");
        assert_eq!(label_for(FileType::Text, Some(&app("Neovim wrapper", "kitty -e nvim %F")), &caps), "Open in nvim");
        assert_eq!(label_for(FileType::Text, Some(&app("Zed", "zeditor %U")), &caps), "Open in Zed");
        assert_eq!(label_for(FileType::Pdf, Some(&app("Zen", "zen %U")), &caps), "Open");
        assert_eq!(key(Path::new("/a/B.PNG")), "png");
        assert_eq!(key(Path::new("/a/justfile")), "justfile");
    }
}
