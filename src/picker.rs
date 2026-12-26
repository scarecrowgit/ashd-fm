//! File-chooser mode: `ashd-fm --pick --out FILE [--multiple|--directory|--save] [--title TEXT] [path]`.
//!
//! fm runs as a modal picker for other applications (through
//! xdg-desktop-portal-termfilechooser, see packaging/). The chosen absolute paths are
//! written to `--out`, one per line; an empty file / no file means "cancelled".
//! The footer is replaced by a bar: what is asked for, a field with the file name (it can be
//! edited when saving), Cancel and the accept button. `↵` on a file accepts it, `ctrl+↵` accepts in every mode.

mod classic;

use std::path::PathBuf;

use gpui::{AnyElement, Context, Entity, Focusable, SharedString, Subscription, Window, div, prelude::*, px, relative};

use crate::{
    app::FmApp,
    fs_model::display_path,
    text_input::{TextInput, TextInputEvent},
    theme::theme,
    ui::{ButtonKind, button, field},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PickKind {
    /// One existing file.
    File,
    /// One or more existing files.
    Files,
    /// A folder.
    Directory,
    /// A new (or replaced) file name in a folder.
    Save,
}

/// Parsed command-line request.
#[derive(Clone, Debug)]
pub struct PickRequest {
    pub kind: PickKind,
    pub out: PathBuf,
    /// Suggested file name for `Save`.
    pub name: Option<String>,
    /// What the application calls its dialog.
    pub title: Option<String>,
}

pub struct PickerState {
    pub kind: PickKind,
    out: PathBuf,
    title: Option<SharedString>,
    name_input: Entity<TextInput>,
    /// Save: the name exists and the user was warned; the next accept replaces.
    confirm_replace: Option<PathBuf>,
    needs_focus: bool,
    _subscriptions: Vec<Subscription>,
}

impl PickerState {
    pub fn new(request: PickRequest, window: &mut Window, cx: &mut Context<FmApp>) -> Self {
        let name_input = cx.new(|cx| {
            let mut input = TextInput::new("File name", cx);
            if let Some(name) = &request.name {
                input.set_text(name.clone(), cx);
                let stem = name.rfind('.').filter(|ix| *ix > 0).unwrap_or(name.len());
                input.select_range(0..stem, cx);
            }
            input
        });
        let subscription = cx.subscribe_in(&name_input, window, |this, _, event: &TextInputEvent, window, cx| match event {
            TextInputEvent::Submit => accept(this, cx),
            TextInputEvent::Cancel | TextInputEvent::Tab => this.focus_list(window),
            TextInputEvent::Up => this.move_cursor(-1, cx),
            TextInputEvent::Down => this.move_cursor(1, cx),
            TextInputEvent::Changed => {
                if let Some(picker) = &mut this.picker {
                    picker.confirm_replace = None;
                }
                cx.notify();
            }
            TextInputEvent::Blur => {}
        });
        PickerState {
            kind: request.kind,
            out: request.out,
            title: request.title.map(SharedString::from),
            name_input,
            confirm_replace: None,
            needs_focus: request.kind == PickKind::Save,
            _subscriptions: vec![subscription],
        }
    }

    pub fn title(&self) -> SharedString {
        if let Some(title) = &self.title {
            return title.clone();
        }
        let title = match self.kind {
            PickKind::File => "Open file",
            PickKind::Files => "Open files",
            PickKind::Directory => "Select folder",
            PickKind::Save => "Save file",
        };
        title.into()
    }
}

/// `↵` / double-click on a file while picking. Returns true when it was handled
/// (the caller must not open the file).
pub fn on_open_file(app: &mut FmApp, path: PathBuf, cx: &mut Context<FmApp>) -> bool {
    let Some(picker) = &app.picker else { return false };
    match picker.kind {
        PickKind::File | PickKind::Files => finish(app, vec![path], cx),
        PickKind::Directory => {}
        PickKind::Save => {
            // Picking an existing file proposes its name.
            if let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_string()) {
                let input = picker.name_input.clone();
                input.update(cx, |input, cx| input.set_text(name, cx));
                app.picker.as_mut().unwrap().needs_focus = true;
                cx.notify();
            }
        }
    }
    true
}

/// `↵` with a multi-selection in `Files` mode. Returns true when handled.
pub fn on_open_selection(app: &mut FmApp, cx: &mut Context<FmApp>) -> bool {
    let multi = app.picker.as_ref().is_some_and(|p| p.kind == PickKind::Files) && !app.tab().selected.is_empty();
    if multi {
        accept(app, cx);
    }
    multi
}

/// `ctrl+↵` / the primary button.
pub fn accept(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let Some(picker) = &app.picker else { return };
    match picker.kind {
        PickKind::File => {
            if let Some(entry) = app.cursor_entry().filter(|e| !e.is_dir) {
                let path = entry.path.clone();
                finish(app, vec![path], cx);
            }
        }
        PickKind::Files => {
            let tab = app.tab();
            let files: Vec<PathBuf> = tab.targets().into_iter().filter(|p| !p.is_dir()).collect();
            if !files.is_empty() {
                finish(app, files, cx);
            }
        }
        PickKind::Directory => {
            if let Some(dir) = app.real_cwd().map(|d| d.to_path_buf()) {
                finish(app, vec![dir], cx);
            }
        }
        PickKind::Save => {
            let name = picker.name_input.read(cx).text().trim().to_string();
            if name.is_empty() || name.contains('/') {
                return;
            }
            let Some(dir) = app.real_cwd() else { return };
            let path = dir.join(name);
            if path.is_dir() {
                return app.navigate(path, cx);
            }
            if path.exists() && picker.confirm_replace.as_ref() != Some(&path) {
                let picker = app.picker.as_mut().unwrap();
                picker.confirm_replace = Some(path);
                // The button took the keyboard to the list, where letters are commands.
                picker.needs_focus = true;
                return cx.notify();
            }
            finish(app, vec![path], cx);
        }
    }
}

/// Close without choosing anything.
pub fn cancel(app: &mut FmApp, cx: &mut Context<FmApp>) {
    if let Some(picker) = &app.picker {
        let _ = std::fs::write(&picker.out, "");
    }
    cx.quit();
}

fn finish(app: &mut FmApp, paths: Vec<PathBuf>, cx: &mut Context<FmApp>) {
    let Some(picker) = &app.picker else { return };
    let text: String = paths.iter().map(|p| format!("{}\n", p.display())).collect();
    if let Err(err) = std::fs::write(&picker.out, text) {
        eprintln!("ashd-fm: cannot write {}: {err}", picker.out.display());
    }
    cx.quit();
}

/// Height of the bar.
pub const BAR_H: f32 = 72.;

/// Names of the files (not folders) that would be handed over now.
fn chosen_files(app: &FmApp) -> Vec<SharedString> {
    let tab = app.tab();
    if tab.selected.is_empty() || app.picker.as_ref().is_some_and(|p| p.kind == PickKind::File) {
        return tab.cursor_entry().filter(|e| !e.is_dir).map(|e| e.name.clone()).into_iter().collect();
    }
    tab.visible_entries().filter(|e| !e.is_dir && tab.is_selected(&e.path)).map(|e| e.name.clone()).collect()
}

/// The bar that replaces the footer while picking.
pub fn render(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let Some(picker) = app.picker.as_mut() else { return div().into_any_element() };
    if std::mem::take(&mut picker.needs_focus) {
        picker.name_input.focus_handle(cx).focus(window);
    }
    if crate::theme::is_classic() {
        return classic::render(app, window, cx);
    }
    let picker = app.picker.as_ref().unwrap();
    let kind = picker.kind;
    let replacing = picker.confirm_replace.is_some();

    // What the field shows; `None`: the user types it.
    let (shown, nothing): (Option<String>, &str) = match kind {
        PickKind::File => (Some(chosen_files(app).join(", ")), "No file under the cursor"),
        PickKind::Files => (Some(chosen_files(app).join(", ")), "No files chosen"),
        PickKind::Directory => (Some(app.real_cwd().map(display_path).unwrap_or_default()), "Open a folder first"),
        PickKind::Save => (None, ""),
    };
    let enabled = match &shown {
        Some(text) => !text.is_empty(),
        None => app.real_cwd().is_some() && !picker.name_input.read(cx).text().trim().is_empty(),
    };
    let action = match kind {
        PickKind::File | PickKind::Files => "Open",
        PickKind::Directory => "Select this folder",
        PickKind::Save if replacing => "Replace",
        PickKind::Save => "Save",
    };
    let lead = if replacing { "Already there, replace it?".into() } else { picker.title() };

    let name = field(picker.name_input.read(cx).is_focused(window), cx).flex_1();
    let name = match shown {
        None => name.child(picker.name_input.clone()),
        Some(text) if text.is_empty() => {
            name.child(div().min_w_0().truncate().text_color(t.fg_subtle).child(nothing.to_string()))
        }
        Some(text) => name.child(div().min_w_0().truncate().child(text)),
    };

    div()
        .h(px(BAR_H))
        .flex_none()
        .flex()
        .items_center()
        .gap(px(10.))
        .pl(px(24.))
        .pr(px(20.))
        .border_t_1()
        .border_color(t.frame)
        .bg(t.surface)
        .child(
            div()
                .max_w(relative(0.35))
                .truncate()
                .flex_none()
                .text_color(if replacing { t.fg_strong } else { t.fg_muted })
                .child(lead),
        )
        .child(name)
        .child(
            button("picker-cancel", "Cancel", ButtonKind::Secondary, cx)
                .on_click(cx.listener(|this, _, _, cx| cancel(this, cx))),
        )
        .child(
            button("picker-accept", action, ButtonKind::Primary, cx)
                .when(!enabled, |b| b.opacity(0.4))
                .on_click(cx.listener(|this, _, _, cx| accept(this, cx))),
        )
        .into_any_element()
}
