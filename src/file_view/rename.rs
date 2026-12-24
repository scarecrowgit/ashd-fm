//! Inline rename (SPEC §6): the name cell of the cursor row / tile becomes a text field with
//! the stem pre-selected and the extension protected.

use std::{fs, io, path::PathBuf};

use gpui::{AnyElement, Context, Div, Entity, Focusable, Window, deferred, div, prelude::*, px};

use crate::{
    app::FmApp,
    text_input::{TextInput, TextInputEvent},
    theme::{ROW_H, theme},
    ui::small,
};

pub struct RenameState {
    pub path: PathBuf,
    original: String,
    problem: Option<Problem>,
    /// Started without a `Window` (after "New file"): take focus on the next render.
    needs_focus: bool,
}

#[derive(Debug, PartialEq, Eq)]
enum Problem {
    /// A file with this name exists; a second `enter` replaces it.
    Exists(String),
    /// Something with this name exists that cannot be replaced: a folder, or a file in the way
    /// of a folder.
    Taken { name: String, folder: bool },
    Failed(String),
}

impl Problem {
    /// `name` is taken: may it be replaced? Only a file by a file.
    fn taken(name: String, renaming_folder: bool, by_folder: bool) -> Self {
        if renaming_folder || by_folder {
            Problem::Taken { name, folder: by_folder }
        } else {
            Problem::Exists(name)
        }
    }

    fn text(&self) -> String {
        match self {
            Problem::Exists(name) => {
                format!("{name} is already here. Enter again replaces it, Esc keeps the old name.")
            }
            Problem::Taken { name, folder } => {
                let what = if *folder { "folder" } else { "file" };
                format!("A {what} named {name} is already here. Type another name, Esc keeps the old one.")
            }
            Problem::Failed(reason) => format!("{reason}. Esc keeps the old name."),
        }
    }
}

/// Why a rename failed, in plain words.
fn reason(err: &io::Error) -> &'static str {
    match err.kind() {
        io::ErrorKind::PermissionDenied => "You may not change names in this folder",
        io::ErrorKind::NotFound => "It is not here any more",
        io::ErrorKind::InvalidFilename => "This name is too long",
        io::ErrorKind::InvalidInput => "This name cannot be used",
        io::ErrorKind::ReadOnlyFilesystem => "This drive can only be read",
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => "There is no room left on the drive",
        io::ErrorKind::ResourceBusy => "It is in use",
        _ => "It could not be renamed",
    }
}

/// Put `path` into rename mode. Returns false if it is not in the active tab.
fn begin(app: &mut FmApp, path: PathBuf, cx: &mut Context<FmApp>) -> bool {
    let Some(row) = app.tab().row_of(&path) else { return false };
    let Some(entry) = app.tab().entry_at(row) else { return false };
    let name = entry.name.to_string();
    // `notes.md` → stem `notes`, protected `.md`. Folders and dotfiles (`.gitignore`): everything.
    let split = if entry.is_dir {
        None
    } else {
        name.rsplit_once('.').filter(|(stem, ext)| !stem.is_empty() && !ext.is_empty()).map(|(stem, ext)| (stem.len(), ext.len() + 1))
    };
    if app.tab().cursor != row {
        app.set_cursor(row, cx);
    }
    app.files.rename_input.update(cx, |input, cx| {
        input.set_text(name.clone(), cx);
        match split {
            Some((stem_len, suffix_len)) => {
                input.set_protected_suffix(suffix_len, cx);
                input.select_range(0..stem_len, cx);
            }
            None => input.select_all_text(cx),
        }
    });
    app.files.rename = Some(RenameState { path, original: name, problem: None, needs_focus: true });
    cx.notify();
    true
}

pub fn request(app: &mut FmApp, path: PathBuf, cx: &mut Context<FmApp>) {
    begin(app, path, cx);
}

pub fn start_on_cursor(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    let Some(path) = app.cursor_entry().map(|e| e.path.clone()) else { return };
    if begin(app, path, cx) {
        focus_field(app, window, cx);
    }
}

fn focus_field(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    app.files.rename_input.focus_handle(cx).focus(window);
    if let Some(state) = app.files.rename.as_mut() {
        state.needs_focus = false;
    }
}

/// Drop the rename without touching the disk. True if one was active.
pub fn discard(app: &mut FmApp, cx: &mut Context<FmApp>) -> bool {
    let was_active = app.files.rename.take().is_some();
    if was_active {
        cx.notify();
    }
    was_active
}

/// Called at the top of every render: take pending focus, drop a rename whose row vanished.
pub fn sync(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    let Some(state) = app.files.rename.as_ref() else { return };
    if app.tab().row_of(&state.path).is_none() {
        let had_focus = app.files.rename_input.read(cx).is_focused(window);
        app.files.rename = None;
        if had_focus {
            app.focus_list(window);
        }
    } else if state.needs_focus {
        focus_field(app, window, cx);
    }
}

pub fn on_input_event(
    app: &mut FmApp,
    _: &Entity<TextInput>,
    event: &TextInputEvent,
    window: &mut Window,
    cx: &mut Context<FmApp>,
) {
    match event {
        TextInputEvent::Submit => commit(app, window, cx),
        TextInputEvent::Cancel => {
            if discard(app, cx) {
                app.focus_list(window);
            }
        }
        TextInputEvent::Blur => {
            discard(app, cx);
        }
        TextInputEvent::Changed => {
            // Editing the name withdraws the "enter again to replace" confirmation.
            if let Some(state) = app.files.rename.as_mut()
                && state.problem.take().is_some()
            {
                cx.notify();
            }
        }
        _ => {}
    }
}

/// Focus left the field (click elsewhere, another text field): cancel.
pub fn on_blur(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    if app.files.rename.as_ref().is_some_and(|s| !s.needs_focus) && discard(app, cx) {
        // The field can also "blur" by scrolling out of the virtualised list while it still
        // owns the focus; hand the keyboard back to the list in that case.
        if app.files.rename_input.read(cx).is_focused(window) {
            app.focus_list(window);
        }
    }
}

fn commit(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    let new_name = app.files.rename_input.read(cx).text().to_string();
    let Some(state) = app.files.rename.as_mut() else { return };
    if new_name.is_empty() || new_name == state.original {
        discard(app, cx);
        app.focus_list(window);
        return;
    }
    cx.notify();
    if new_name.contains('/') || new_name == "." || new_name == ".." {
        state.problem = Some(Problem::Failed("This name cannot be used".into()));
        return;
    }
    let Some(dest) = state.path.parent().map(|parent| parent.join(&new_name)) else {
        state.problem = Some(Problem::Failed("This cannot be renamed".into()));
        return;
    };
    // Looked at again after the confirmation: it may be another thing by now.
    if let Ok(there) = fs::symlink_metadata(&dest) {
        let is_folder = fs::symlink_metadata(&state.path).is_ok_and(|meta| meta.is_dir());
        let problem = Problem::taken(new_name, is_folder, there.is_dir());
        let confirmed = matches!(problem, Problem::Exists(_)) && state.problem.as_ref() == Some(&problem);
        if !confirmed {
            state.problem = Some(problem);
            return;
        }
    }
    match fs::rename(&state.path, &dest) {
        Ok(()) => {
            let old = state.path.clone();
            app.files.rename = None;
            crate::sidebar::move_tags(app, &[(old, dest.clone())], cx);
            if app.tab().has_results() {
                // Stay among the results, also when the new name is not one of them.
                app.tab_mut().pending_cursor = Some(dest);
                app.reload(cx);
            } else {
                app.reload_and_focus(dest, false, cx);
            }
            app.focus_list(window);
        }
        Err(err) => state.problem = Some(Problem::Failed(reason(&err).into())),
    }
}

/// The 28-high field that replaces the name. Its text lies where the name was.
pub fn field(app: &FmApp, cx: &Context<FmApp>) -> Div {
    let t = theme(cx);
    div()
        .h(px(28.))
        .flex_1()
        .min_w_0()
        .flex()
        .items_center()
        .px(px(7.))
        .bg(t.bg)
        .border_1()
        .border_color(t.fg_subtle)
        .rounded(t.radius_sm)
        .text_color(t.fg_strong)
        .child(app.files.rename_input.clone())
}

fn problem_text(app: &FmApp) -> Option<String> {
    Some(app.files.rename.as_ref()?.problem.as_ref()?.text())
}

/// What is wrong with the name, below a list row. Rows have a fixed height, so it lies over
/// the next one, `left` px from the row's edge (where names begin).
pub fn row_note(app: &FmApp, left: f32, cx: &Context<FmApp>) -> Option<AnyElement> {
    let text = problem_text(app)?;
    let t = theme(cx);
    let note = small(text, cx)
        .absolute()
        .top(px(ROW_H))
        .left_0()
        .right_0()
        .min_h(px(ROW_H))
        .pt(px(6.))
        .pb(px(10.))
        .pl(px(left))
        .pr(px(20.))
        .bg(t.bg)
        .text_color(t.fg);
    Some(deferred(note).into_any_element())
}

/// The same below a grid tile, which is narrower than the sentence. `to_left`: grow to the
/// left of the tile's right edge (for tiles on the right half).
pub fn tile_note(app: &FmApp, top: f32, to_left: bool, cx: &Context<FmApp>) -> Option<AnyElement> {
    let text = problem_text(app)?;
    let t = theme(cx);
    let note = small(text, cx)
        .absolute()
        .top(px(top))
        .map(|d| if to_left { d.right_0() } else { d.left_0() })
        .w(px(260.))
        .px(px(12.))
        .py(px(8.))
        .bg(t.surface)
        .border_1()
        .border_color(t.frame)
        .rounded(t.radius_row)
        .text_color(t.fg);
    Some(deferred(note).into_any_element())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_file_is_offered_for_replacement() {
        let text = |renaming_folder, by_folder| Problem::taken("docs".into(), renaming_folder, by_folder).text();
        assert!(text(false, false).contains("Enter again replaces it"));
        for (renaming_folder, by_folder) in [(false, true), (true, true), (true, false)] {
            assert!(!text(renaming_folder, by_folder).contains("replaces"));
        }
        assert!(text(false, true).starts_with("A folder named docs is already here."));
        assert!(text(true, false).starts_with("A file named docs is already here."));
    }

    #[test]
    fn errors_are_said_in_words() {
        // EPERM, ENOENT, EACCES, EBUSY, EISDIR, EROFS, ENAMETOOLONG, ENOTEMPTY and one unknown.
        for code in [1, 2, 13, 16, 21, 30, 36, 39, 9999] {
            let text = reason(&io::Error::from_raw_os_error(code));
            assert!(!text.contains("os error") && !text.contains("(os"), "{text}");
        }
        assert_eq!(reason(&io::Error::from_raw_os_error(36)), "This name is too long");
    }
}
