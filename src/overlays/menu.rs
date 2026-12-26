//! Context menus (SPEC §7): file / empty space / multi-select, with the "Open with" and
//! "Add tag" submenus, keyboard navigation and the commands behind the items.

pub(super) mod classic;

use std::{
    collections::HashSet,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::Duration,
};

use gpui::{
    Animation, AnimationExt, AnyElement, ClipboardItem, Context, Div, ElementId, MouseButton, MouseMoveEvent,
    Pixels, Point, SharedString, Window, div, prelude::*, px,
};

use super::{
    Layer, MenuActivate, MenuDown, MenuLeft, MenuRight, MenuTarget, MenuUp, Toast, confirm_delete, dialogs,
    modal_layer, opener, refocus, set_tag, show_toast, toast, toast_error,
};
use crate::{
    actions,
    app::FmApp,
    fs_model::{self, FileType},
    icons::{Icon, icon},
    ops,
    theme::{self, ease_standard, theme},
};

const MENU_W: f32 = 248.;
const SUB_W: f32 = 200.;
const ITEM_H: f32 = 32.;
/// 1px line + 6 margin above and below.
const SEP_H: f32 = 13.;
/// Border + padding around the rows.
const FRAME: f32 = 7.;
/// Gap kept between a menu and the window edge.
const EDGE: f32 = 4.;
/// Gap between a submenu and its parent.
const SUB_GAP: f32 = 4.;

/// Stored tag names (see `sidebar::TAG_NAMES`), in display order.
const TAGS: [&str; 5] = crate::sidebar::TAG_NAMES;

// ── model ────────────────────────────────────────────────────────────────────

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum SubKind {
    OpenWith,
    Tags,
}

#[derive(Clone, Debug)]
enum Cmd {
    Open,
    /// Index into `Menu::apps`.
    OpenWith(usize),
    OpenDefault,
    Rename,
    CopyPath,
    /// Apply the tag to the targets, or remove it when they all have it already.
    ToggleTag(&'static str),
    Compress,
    Extract,
    Properties,
    QuickLook,
    Trash,
    /// Ask, then delete without the trash (for what is in the trash already).
    DeleteForGood,
    NewFile,
    NewFolder,
    Paste,
    Terminal,
    /// Pin the folder to the sidebar, or unpin it.
    TogglePin,
    /// Open the folder in a new tab.
    OpenInNewTab,
    ToggleHidden,
    Copy,
    Cut,
    Sub(SubKind),
    Nothing,
}

#[derive(Clone, Debug)]
enum Lead {
    Icon(Icon),
    /// 8px tag dot: index into `TAGS`.
    Dot(usize),
    None,
}

#[derive(Clone, Debug)]
struct Item {
    lead: Lead,
    label: SharedString,
    /// At the right end: the key, or `on` for a tag the targets have.
    hint: Option<&'static str>,
    cmd: Cmd,
    disabled: bool,
    /// A switch that is on: a check at the right.
    on: bool,
}

impl Item {
    fn new(ic: Icon, label: impl Into<SharedString>, cmd: Cmd) -> Self {
        Item { lead: Lead::Icon(ic), label: label.into(), hint: None, cmd, disabled: false, on: false }
    }

    fn plain(label: impl Into<SharedString>, cmd: Cmd) -> Self {
        Item { lead: Lead::None, ..Item::new(Icon::File, label, cmd) }
    }

    fn hint(mut self, hint: &'static str) -> Self {
        self.hint = Some(hint);
        self
    }

    fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    fn on(mut self, on: bool) -> Self {
        self.on = on;
        self
    }

    fn lead(mut self, lead: Lead) -> Self {
        self.lead = lead;
        self
    }
}

#[derive(Clone, Debug)]
enum Row {
    Item(Item),
    Sep,
}

/// An application offered by "Open with".
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AppChoice {
    pub(super) name: String,
    /// `Exec=` line of the desktop entry (with field codes).
    pub(super) exec: String,
    pub(super) terminal: bool,
    pub(super) is_default: bool,
}

impl AppChoice {
    /// A program that is started by its name.
    pub(super) fn new(program: &str, terminal: bool) -> Self {
        AppChoice { name: program.into(), exec: format!("{program} %f"), terminal, is_default: false }
    }
}

struct Sub {
    /// Row of the parent menu that owns it.
    parent: usize,
    kind: SubKind,
    highlight: Option<usize>,
}

pub(super) struct Menu {
    seq: u64,
    paths: Vec<PathBuf>,
    /// The single target is a folder.
    is_dir: bool,
    /// Folder the menu was opened in.
    dir: PathBuf,
    target: MenuTarget,
    position: Point<Pixels>,
    rows: Vec<Row>,
    highlight: Option<usize>,
    sub: Option<Sub>,
    /// Tags that every target already has (the tag submenu says `on`).
    applied_tags: Vec<&'static str>,
    /// "Open with" candidates; `None` while they are being looked up.
    apps: Option<Vec<AppChoice>>,
    /// Invalidates pending hover timers.
    hover_token: u64,
}

/// What exists on this machine (looked up once, off the main thread).
#[derive(Clone, Debug, Default)]
pub(super) struct Caps {
    pub(super) tar: bool,
    pub(super) terminal: Option<String>,
    pub(super) nvim: bool,
    pub(super) imv: bool,
}

pub(super) fn detect_caps(cx: &mut Context<FmApp>) {
    let task = cx.background_spawn(async {
        let has = |program: &str| on_path(program).is_some();
        Caps { tar: has("tar"), terminal: find_terminal(), nvim: has("nvim"), imv: has("imv") }
    });
    cx.spawn(async move |this, cx| {
        let caps = task.await;
        this.update(cx, |app, _| app.overlays.caps = caps).ok();
    })
    .detach();
}

fn on_path(program: &str) -> Option<PathBuf> {
    if program.contains('/') {
        return Path::new(program).is_file().then(|| PathBuf::from(program));
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).map(|dir| dir.join(program)).find(|candidate| candidate.is_file())
}

fn find_terminal() -> Option<String> {
    let from_env = std::env::var("TERMINAL").ok().and_then(|t| t.split_whitespace().next().map(str::to_string));
    from_env
        .into_iter()
        .chain(["foot", "kitty", "alacritty", "wezterm", "ghostty", "konsole", "gnome-terminal"].map(str::to_string))
        .find(|program| on_path(program).is_some())
}

/// First item of a file's menu, named after what happens.
/// `open`: what opening a file says (`opener::label`).
fn open_item(path: &Path, is_dir: bool, picking: bool, open: &SharedString) -> Item {
    if is_dir {
        return Item::new(Icon::Folder, "Open", Cmd::Open).hint("Enter");
    }
    if picking {
        return Item::new(Icon::Check, "Choose", Cmd::Open).hint("Enter");
    }
    if ops::extract::detect(&ops::name_of(path)).is_some() {
        return Item::new(Icon::Download, "Extract here", Cmd::Extract).hint("E");
    }
    let ic = match open.as_ref() {
        "Open" => FileType::from_name(&ops::name_of(path), false).icon(),
        "Open in nvim" => Icon::Terminal,
        "Open in imv" => Icon::Image,
        _ => Icon::Window,
    };
    Item::new(ic, open.clone(), Cmd::Open).hint("Enter")
}

fn file_rows(
    path: &Path,
    is_dir: bool,
    pinned: bool,
    picking: bool,
    open: &SharedString,
    cwd: Option<&Path>,
    caps: &Caps,
) -> Vec<Row> {
    let mut rows = vec![
        Row::Item(open_item(path, is_dir, picking, open)),
        Row::Item(Item::new(Icon::Window, "Open with", Cmd::Sub(SubKind::OpenWith)).disabled(is_dir)),
        Row::Item(Item::new(Icon::Fullscreen, "Quick Look", Cmd::QuickLook).hint("Space")),
        Row::Sep,
        Row::Item(Item::new(Icon::TextLines, "Rename", Cmd::Rename).hint("R")),
        Row::Item(Item::new(Icon::Copy, "Copy", Cmd::Copy).hint("Y")),
        Row::Item(Item::new(Icon::Cut, "Cut", Cmd::Cut).hint("X")),
        Row::Item(Item::new(Icon::Link, "Copy path", Cmd::CopyPath).hint("Ctrl+C")),
        Row::Item(Item::new(Icon::Tag, "Add tag", Cmd::Sub(SubKind::Tags))),
        Row::Sep,
    ];
    if is_dir {
        rows.push(Row::Item(pin_item(pinned, true)));
    }
    rows.push(Row::Item(Item::new(Icon::Archive, "Compress", Cmd::Compress).disabled(!caps.tar)));
    let terminal = if is_dir {
        // T opens one in the current folder, not in the one under the cursor.
        Item::new(Icon::Terminal, "Open terminal in folder", Cmd::Terminal)
    } else {
        let item = Item::new(Icon::Terminal, "Open terminal here", Cmd::Terminal);
        // The rows of a search lie in other folders than the one T opens.
        if cwd.is_none() || cwd == path.parent() { item.hint("T") } else { item }
    };
    rows.extend([
        Row::Item(terminal.disabled(caps.terminal.is_none())),
        Row::Item(Item::new(Icon::File, "Properties", Cmd::Properties)),
        Row::Sep,
        Row::Item(remove_item(std::slice::from_ref(&path.to_path_buf()))),
    ]);
    rows
}

/// "Move to trash", or "Delete for good" for what is in the trash already.
fn remove_item(paths: &[PathBuf]) -> Item {
    let trash = fs_model::trash_dir();
    if paths.iter().any(|p| p.starts_with(&trash)) {
        Item::new(Icon::Trash, "Delete for good", Cmd::DeleteForGood).hint("Shift+D")
    } else {
        Item::new(Icon::Trash, "Move to trash", Cmd::Trash).hint("D")
    }
}

/// "Pin to sidebar" / "Unpin from sidebar".
fn pin_item(pinned: bool, hint: bool) -> Item {
    let item = Item::new(Icon::Pin, if pinned { "Unpin from sidebar" } else { "Pin to sidebar" }, Cmd::TogglePin);
    if hint { item.hint("Ctrl+D") } else { item }
}

/// Menu of a pinned sidebar item.
fn pinned_rows(app: &FmApp) -> Vec<Row> {
    vec![
        Row::Item(Item::new(Icon::Folder, "Open", Cmd::Open)),
        Row::Item(Item::new(Icon::Plus, "Open in new tab", Cmd::OpenInNewTab)),
        Row::Item(
            Item::new(Icon::Terminal, "Open terminal in folder", Cmd::Terminal).disabled(app.overlays.caps.terminal.is_none()),
        ),
        Row::Sep,
        Row::Item(pin_item(true, false)),
    ]
}

/// One label for both states, like in the sort menu.
fn hidden_item(shown: bool) -> Item {
    Item::new(Icon::Eye, "Show hidden files", Cmd::ToggleHidden).hint(".").on(shown)
}

fn empty_rows(app: &FmApp) -> Vec<Row> {
    let mut rows = vec![
        Row::Item(Item::new(Icon::File, "New file", Cmd::NewFile)),
        Row::Item(Item::new(Icon::Folder, "New folder", Cmd::NewFolder)),
        Row::Item(Item::new(Icon::Clipboard, "Paste", Cmd::Paste).hint("P").disabled(!app.ops.has_clipboard())),
        Row::Sep,
        Row::Item(
            Item::new(Icon::Terminal, "Open terminal here", Cmd::Terminal)
                .hint("T")
                .disabled(app.overlays.caps.terminal.is_none()),
        ),
        Row::Item(hidden_item(app.show_hidden)),
    ];
    // Not in a tag view: that location is not a folder.
    if let Some(dir) = app.real_cwd() {
        // Ctrl+D pins the folder under the cursor when there is one, so no key here.
        rows.push(Row::Item(pin_item(crate::sidebar::is_pinned(app, dir), false)));
    }
    rows
}

fn selection_rows(paths: &[PathBuf], caps: &Caps) -> Vec<Row> {
    let archives = paths.iter().filter(|p| ops::extract::is_archive(p)).count();
    let mut rows = vec![
        Row::Item(Item::new(Icon::Copy, "Copy", Cmd::Copy).hint("Y")),
        Row::Item(Item::new(Icon::Cut, "Cut", Cmd::Cut).hint("X")),
        Row::Item(Item::new(Icon::Link, "Copy paths", Cmd::CopyPath).hint("Ctrl+C")),
        Row::Item(Item::new(Icon::Tag, "Add tag", Cmd::Sub(SubKind::Tags))),
        Row::Sep,
    ];
    if archives > 0 {
        let label = if archives == 1 { "Extract archive here".to_string() } else { format!("Extract {archives} archives here") };
        rows.push(Row::Item(Item::new(Icon::Download, label, Cmd::Extract).hint("E")));
    }
    rows.extend([
        Row::Item(Item::new(Icon::Archive, "Compress", Cmd::Compress).disabled(!caps.tar)),
        Row::Sep,
        Row::Item(remove_item(paths)),
    ]);
    rows
}

fn sub_rows(menu: &Menu, kind: SubKind) -> Vec<Row> {
    if theme::is_classic() {
        return classic::sub_rows(menu, kind);
    }
    match kind {
        SubKind::Tags => TAGS
            .iter()
            .enumerate()
            .map(|(ix, name)| {
                let item = Item::plain(fs_model::tag_label(name), Cmd::ToggleTag(name)).lead(Lead::Dot(ix));
                Row::Item(if menu.applied_tags.contains(name) { item.hint("on") } else { item })
            })
            .collect(),
        SubKind::OpenWith => {
            let Some(apps) = &menu.apps else {
                return vec![Row::Item(Item::plain("Looking for programs", Cmd::Nothing).disabled(true))];
            };
            let mut rows: Vec<Row> = apps
                .iter()
                .enumerate()
                .map(|(ix, app)| {
                    let item = Item::plain(opener::short_name(app).to_string(), Cmd::OpenWith(ix));
                    Row::Item(if app.is_default { item.hint("default") } else { item })
                })
                .collect();
            if !apps.iter().any(|app| app.is_default) {
                rows.push(Row::Item(Item::plain("System default", Cmd::OpenDefault)));
            }
            rows
        }
    }
}

fn row_height(row: &Row) -> f32 {
    if matches!(row, Row::Sep) { SEP_H } else { ITEM_H }
}

fn panel_height(rows: &[Row]) -> f32 {
    FRAME * 2. + rows.iter().map(row_height).sum::<f32>()
}

/// Next enabled item from `from` in direction `delta`, wrapping around.
fn step(rows: &[Row], from: Option<usize>, delta: isize) -> Option<usize> {
    let n = rows.len() as isize;
    if n == 0 {
        return None;
    }
    let mut ix = match from {
        Some(ix) => ix as isize,
        None if delta > 0 => -1,
        None => n,
    };
    for _ in 0..n {
        ix = (ix + delta).rem_euclid(n);
        if matches!(&rows[ix as usize], Row::Item(item) if !item.disabled) {
            return Some(ix as usize);
        }
    }
    None
}

/// The rows of the menu for `target`, in the design in use.
fn main_rows(app: &FmApp, target: &MenuTarget, paths: &[PathBuf], is_dir: bool) -> Vec<Row> {
    let caps = &app.overlays.caps;
    let is_classic = theme::is_classic();
    match target {
        MenuTarget::Entry(path) if is_classic => {
            classic::file_rows(path, is_dir, crate::sidebar::is_pinned(app, path), caps)
        }
        MenuTarget::Entry(path) => file_rows(
            path,
            is_dir,
            crate::sidebar::is_pinned(app, path),
            app.picker.is_some(),
            &opener::label(app, path),
            app.real_cwd(),
            caps,
        ),
        MenuTarget::Pinned(_) if is_classic => classic::pinned_rows(app),
        MenuTarget::Pinned(_) => pinned_rows(app),
        MenuTarget::Empty if is_classic => classic::empty_rows(app),
        MenuTarget::Empty => empty_rows(app),
        MenuTarget::Selection if is_classic => classic::selection_rows(paths, caps),
        MenuTarget::Selection => selection_rows(paths, caps),
    }
}

/// The design has changed under an open menu: give it the rows it has there.
pub(super) fn rebuild(app: &mut FmApp) {
    let Some(menu) = app.overlays.menu.as_ref() else { return };
    let rows = main_rows(app, &menu.target, &menu.paths, menu.is_dir);
    if let Some(menu) = app.overlays.menu.as_mut() {
        menu.rows = rows;
        // They stand in another order.
        menu.highlight = None;
        menu.sub = None;
        menu.hover_token += 1;
    }
}

// ── opening ──────────────────────────────────────────────────────────────────

pub(super) fn open(
    app: &mut FmApp,
    target: MenuTarget,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<FmApp>,
) {
    let seq = app.overlays.next_seq();
    let dir = app.cwd().to_path_buf();
    let (paths, is_dir) = match &target {
        MenuTarget::Entry(path) => {
            let known = app.tab().entries.iter().find(|e| e.path == *path).map(|e| e.is_dir);
            (vec![path.clone()], known.unwrap_or_else(|| path.is_dir()))
        }
        MenuTarget::Pinned(path) => (vec![path.clone()], true),
        MenuTarget::Empty => (Vec::new(), false),
        MenuTarget::Selection => (app.tab().targets(), false),
    };
    let rows = main_rows(app, &target, &paths, is_dir);
    // Look the "Open with" candidates up while the menu is already on screen.
    let has_open_with = rows.iter().any(|r| matches!(r, Row::Item(Item { cmd: Cmd::Sub(SubKind::OpenWith), disabled: false, .. })));
    let lookup = paths.first().filter(|_| has_open_with).cloned();
    // Tags every target already has.
    let applied_tags: Vec<&'static str> = TAGS
        .iter()
        .copied()
        .filter(|name| {
            !paths.is_empty()
                && paths.iter().all(|p| crate::sidebar::tags_for(app, p).iter().any(|t| t.as_ref() == *name))
        })
        .collect();
    app.overlays.menu = Some(Menu {
        seq,
        paths,
        is_dir,
        dir,
        target,
        position,
        rows,
        highlight: None,
        sub: None,
        applied_tags,
        apps: None,
        hover_token: 0,
    });
    if let Some(path) = lookup {
        let task = cx.background_spawn({
            let path = path.clone();
            async move { resolve_apps(&path) }
        });
        cx.spawn(async move |this, cx| {
            let apps = task.await;
            this.update(cx, |app, cx| {
                opener::found_default(app, &path, apps.iter().find(|a| a.is_default).cloned(), cx);
                let (open, picking) = (opener::label(app, &path), app.picker.is_some());
                if let Some(menu) = app.overlays.menu.as_mut().filter(|m| m.seq == seq) {
                    // The classic menu does not name the program.
                    if let Some(Row::Item(first)) = menu.rows.first_mut().filter(|_| !theme::is_classic()) {
                        *first = open_item(&path, false, picking, &open);
                    }
                    menu.apps = Some(apps);
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }
    refocus(app, window);
    cx.notify();
}

// ── interaction ──────────────────────────────────────────────────────────────

fn open_sub(menu: &mut Menu, parent: usize, kind: SubKind, highlight_first: bool) {
    let highlight = if highlight_first { step(&sub_rows(menu, kind), None, 1) } else { None };
    menu.sub = Some(Sub { parent, kind, highlight });
}

fn sub_kind_at(menu: &Menu, ix: usize) -> Option<SubKind> {
    match menu.rows.get(ix) {
        Some(Row::Item(Item { cmd: Cmd::Sub(kind), disabled: false, .. })) => Some(*kind),
        _ => None,
    }
}

fn hover(app: &mut FmApp, level: usize, ix: usize, cx: &mut Context<FmApp>) {
    let Some(menu) = app.overlays.menu.as_mut() else { return };
    if level == 1 {
        let Some(sub) = menu.sub.as_mut() else { return };
        if sub.highlight != Some(ix) || menu.highlight != Some(sub.parent) {
            sub.highlight = Some(ix);
            menu.highlight = Some(sub.parent);
            menu.hover_token += 1;
            cx.notify();
        }
        return;
    }
    if menu.highlight == Some(ix) {
        return;
    }
    menu.highlight = Some(ix);
    if let Some(sub) = menu.sub.as_mut() {
        sub.highlight = None;
    }
    menu.hover_token += 1;
    let (seq, token) = (menu.seq, menu.hover_token);
    cx.notify();
    // Submenus follow the pointer after a 120 ms rest.
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(Duration::from_millis(theme::DUR_FAST)).await;
        this.update(cx, |app, cx| {
            let Some(menu) = app.overlays.menu.as_mut().filter(|m| m.seq == seq && m.hover_token == token) else {
                return;
            };
            let want = sub_kind_at(menu, ix);
            if menu.sub.as_ref().map(|s| s.parent) != want.map(|_| ix) {
                match want {
                    Some(kind) => open_sub(menu, ix, kind, false),
                    None => menu.sub = None,
                }
                cx.notify();
            }
        })
        .ok();
    })
    .detach();
}

fn key_move(app: &mut FmApp, delta: isize, cx: &mut Context<FmApp>) {
    let Some(menu) = app.overlays.menu.as_mut() else { return };
    menu.hover_token += 1;
    if let Some((kind, current)) = menu.sub.as_ref().map(|s| (s.kind, s.highlight)) {
        let next = step(&sub_rows(menu, kind), current, delta);
        if let Some(sub) = menu.sub.as_mut() {
            sub.highlight = next;
        }
    } else {
        menu.highlight = step(&menu.rows, menu.highlight, delta);
    }
    cx.notify();
}

fn key_right(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let Some(menu) = app.overlays.menu.as_mut() else { return };
    menu.hover_token += 1;
    if let Some(sub) = menu.sub.as_mut() {
        if sub.highlight.is_none() {
            let kind = sub.kind;
            let first = step(&sub_rows(menu, kind), None, 1);
            if let Some(sub) = menu.sub.as_mut() {
                sub.highlight = first;
            }
        }
    } else if let Some(ix) = menu.highlight
        && let Some(kind) = sub_kind_at(menu, ix)
    {
        open_sub(menu, ix, kind, true);
    }
    cx.notify();
}

fn key_left(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let Some(menu) = app.overlays.menu.as_mut() else { return };
    menu.hover_token += 1;
    if let Some(sub) = menu.sub.take() {
        menu.highlight = Some(sub.parent);
    }
    cx.notify();
}

fn key_activate(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    let Some(menu) = app.overlays.menu.as_ref() else { return };
    match (menu.sub.as_ref().and_then(|s| s.highlight), menu.highlight) {
        (Some(ix), _) => activate(app, 1, ix, window, cx),
        (None, Some(ix)) => activate(app, 0, ix, window, cx),
        _ => {}
    }
}

fn activate(app: &mut FmApp, level: usize, ix: usize, window: &mut Window, cx: &mut Context<FmApp>) {
    let Some(menu) = app.overlays.menu.as_mut() else { return };
    let rows = match (level, menu.sub.as_ref()) {
        (0, _) => menu.rows.clone(),
        (_, Some(sub)) => sub_rows(menu, sub.kind),
        _ => return,
    };
    let Some(Row::Item(item)) = rows.get(ix) else { return };
    if item.disabled {
        return;
    }
    menu.hover_token += 1;
    if let Cmd::Sub(kind) = item.cmd {
        menu.highlight = Some(ix);
        open_sub(menu, ix, kind, true);
        return cx.notify();
    }
    // Close the menu and hand the keyboard back to the list before anything runs: actions
    // are dispatched from the focused element.
    let Some(menu) = app.overlays.menu.take() else { return };
    refocus(app, window);
    cx.notify();
    run(app, item.cmd.clone(), menu, window, cx);
}

fn close(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) {
    app.overlays.menu = None;
    refocus(app, window);
    cx.notify();
}

// ── commands ─────────────────────────────────────────────────────────────────

fn run(app: &mut FmApp, cmd: Cmd, menu: Menu, window: &mut Window, cx: &mut Context<FmApp>) {
    let first = menu.paths.first().cloned();
    match cmd {
        Cmd::Open => {
            if let Some(path) = first {
                if menu.is_dir {
                    app.navigate(path, cx);
                } else if !crate::picker::on_open_file(app, path.clone(), cx) {
                    opener::open(app, &path, cx);
                }
            }
        }
        Cmd::OpenDefault => {
            if let Some(path) = first {
                ops::open_external(&path, cx);
            }
        }
        Cmd::OpenWith(ix) => {
            if let (Some(path), Some(choice)) = (first, menu.apps.as_ref().and_then(|apps| apps.get(ix))) {
                launch(app, choice, &path, cx);
            }
        }
        Cmd::QuickLook => {
            if aim(app, first, cx) {
                window.dispatch_action(Box::new(actions::ToggleQuickLook), cx);
            }
        }
        Cmd::Rename => {
            if aim(app, first, cx) {
                window.dispatch_action(Box::new(actions::Rename), cx);
            }
        }
        Cmd::CopyPath => {
            let text = menu.paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            super::path_copied(app, menu.paths.len(), cx);
        }
        Cmd::ToggleTag(name) => set_tag(app, &menu.paths, name, !menu.applied_tags.contains(&name), cx),
        Cmd::Compress => compress(app, menu.paths, cx),
        Cmd::Extract => ops::extract::extract(app, menu.paths, cx),
        Cmd::Properties => {
            if let Some(path) = first {
                dialogs::open_properties(app, path, window, cx);
            }
        }
        Cmd::Trash => ops::trash_paths(app, menu.paths, cx),
        Cmd::DeleteForGood => confirm_delete(app, menu.paths, window, cx),
        Cmd::Terminal => {
            // A folder's own menu opens the terminal inside it; anything else, where it lies.
            let dir = match first {
                Some(path) if menu.is_dir => path,
                Some(path) => path.parent().map(Path::to_path_buf).unwrap_or_else(|| menu.dir.clone()),
                None => menu.dir.clone(),
            };
            open_terminal(app, &dir, cx)
        }
        Cmd::TogglePin => {
            // A folder's own menu pins that folder; the empty-space menu, the current one.
            let target = if menu.is_dir { first } else { Some(menu.dir.clone()) };
            if let Some(path) = target {
                crate::sidebar::toggle_pin(app, &path, cx);
            }
        }
        Cmd::OpenInNewTab => {
            if let Some(path) = first {
                app.new_tab(Some(path), cx);
            }
        }
        Cmd::NewFile => window.dispatch_action(Box::new(actions::NewFile), cx),
        Cmd::NewFolder => window.dispatch_action(Box::new(actions::NewFolder), cx),
        Cmd::Paste => window.dispatch_action(Box::new(actions::Paste), cx),
        Cmd::ToggleHidden => window.dispatch_action(Box::new(actions::ToggleHidden), cx),
        Cmd::Copy | Cmd::Cut => {
            // These act on the selection, or on the cursor row when there is none.
            if menu.paths.len() == 1 && !aim(app, first, cx) {
                return;
            }
            let action: Box<dyn gpui::Action> =
                if matches!(cmd, Cmd::Copy) { Box::new(actions::Copy) } else { Box::new(actions::Cut) };
            window.dispatch_action(action, cx);
        }
        Cmd::Sub(_) | Cmd::Nothing => {}
    }
}

/// Make `path` what the next action works on: the cursor goes to it, a selection around it is
/// dropped. False when it is not in the list any more.
fn aim(app: &mut FmApp, path: Option<PathBuf>, cx: &mut Context<FmApp>) -> bool {
    let Some(row) = path.and_then(|p| app.tab().row_of(&p)) else { return false };
    if !app.tab().selected.is_empty() {
        app.clear_selection(cx);
    }
    if app.tab().cursor != row {
        app.set_cursor(row, cx);
    }
    true
}

/// An `Exec=` line starts `program`, itself or inside a terminal (`kitty -e nvim %F`).
pub(super) fn runs(exec: &str, program: &str) -> bool {
    split_exec(exec).iter().any(|word| word.rsplit('/').next() == Some(program))
}

fn is_wezterm(terminal: &str) -> bool {
    Path::new(terminal).file_name().is_some_and(|n| n == "wezterm")
}

pub(super) fn open_terminal(app: &mut FmApp, dir: &Path, cx: &mut Context<FmApp>) {
    let Some(terminal) = app.overlays.caps.terminal.clone() else {
        return toast_error(app, "No terminal found: set $TERMINAL", cx);
    };
    let mut command = Command::new(&terminal);
    if is_wezterm(&terminal) {
        command.arg("start").arg("--cwd").arg(dir);
    }
    command.current_dir(dir);
    if !ops::spawn_detached(command) {
        toast_error(app, format!("Could not start {terminal}"), cx);
    }
}

pub(super) fn launch(app: &mut FmApp, choice: &AppChoice, path: &Path, cx: &mut Context<FmApp>) {
    let mut argv = expand_exec(&choice.exec, path);
    if choice.terminal {
        let Some(terminal) = app.overlays.caps.terminal.clone() else {
            return toast_error(app, "No terminal found: set $TERMINAL", cx);
        };
        let prefix: &[&str] = if is_wezterm(&terminal) { &["start", "--"] } else { &["-e"] };
        let mut full = vec![terminal];
        full.extend(prefix.iter().map(|s| s.to_string()));
        full.append(&mut argv);
        argv = full;
    }
    let Some((program, args)) = argv.split_first() else { return };
    let mut command = Command::new(program);
    command.args(args);
    if let Some(parent) = path.parent() {
        command.current_dir(parent);
    }
    if !ops::spawn_detached(command) {
        toast_error(app, format!("Could not start {}", choice.name), cx);
    }
}

/// The deepest folder that holds all of `paths`.
fn common_folder(paths: &[PathBuf]) -> Option<PathBuf> {
    let mut common = paths.first()?.parent()?.to_path_buf();
    for path in paths {
        while !path.starts_with(&common) || *path == common {
            common = common.parent()?.to_path_buf();
        }
    }
    Some(common)
}

/// Why `tar` could not write an archive into `folder`; its own last line only says that it stops.
fn tar_words(stderr: &str, folder: &Path) -> String {
    if !fs_model::can_write(folder) {
        format!("No access to {}", fs_model::short_name(folder))
    } else if stderr.contains("No space left") {
        "The disk is full".into()
    } else if stderr.contains("Permission denied") {
        "No access to some of the files".into()
    } else {
        "The archive could not be written".into()
    }
}

/// `tar --zstd -cf <name>.tar.zst` next to the items, in the background. Items from several
/// folders (a search, a tag) keep their folders inside the archive, which lands in the current
/// folder.
pub(super) fn compress(app: &mut FmApp, paths: Vec<PathBuf>, cx: &mut Context<FmApp>) {
    let Some(root) = common_folder(&paths) else { return };
    let together = paths.iter().all(|p| p.parent() == Some(&root));
    let parent = app.real_cwd().filter(|_| !together).map_or_else(|| root.clone(), Path::to_path_buf);
    toast(app, format!("Compressing {}", ops::describe(&paths)), cx);
    let task = cx.background_spawn({
        let parent = parent.clone();
        async move {
            let base = match paths.as_slice() {
                [one] => format!("{}.tar.zst", ops::name_of(one)),
                _ => "archive.tar.zst".to_string(),
            };
            let taken = |name: &str| ops::exists(&parent.join(name));
            let name = if taken(&base) { ops::numbered_name(&base, false, taken) } else { base };
            let out = parent.join(&name);
            let output = Command::new("tar")
                .arg("--zstd")
                .arg("-cf")
                .arg(&out)
                .arg("-C")
                .arg(&root)
                .arg("--")
                .args(paths.iter().filter_map(|p| p.strip_prefix(&root).ok()))
                .stdin(Stdio::null())
                .output();
            match output {
                Ok(o) if o.status.success() => Ok(out),
                Ok(o) => {
                    let _ = fs::remove_file(&out);
                    Err(tar_words(&String::from_utf8_lossy(&o.stderr), &parent))
                }
                Err(e) => Err(fs_model::error_words(&e, Path::new("tar"))),
            }
        }
    });
    cx.spawn(async move |this, cx| {
        let result = task.await;
        this.update(cx, |app, cx| {
            match result {
                Ok(out) => {
                    let text = format!("Created {}", ops::name_of(&out));
                    let open = Some((parent.clone(), Some(out)));
                    show_toast(app, Toast { text: text.into(), error: false, open, undo: None }, cx);
                }
                Err(message) => toast_error(app, format!("Could not compress: {message}"), cx),
            }
            if app.lists_many_folders() || app.cwd() == parent {
                app.reload(cx);
            }
        })
        .ok();
    })
    .detach();
}

// ── "Open with" lookup (background) ──────────────────────────────────────────

fn command_line(program: &str, args: &[&std::ffi::OsStr]) -> Option<String> {
    let out = Command::new(program).args(args).stdin(Stdio::null()).stderr(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !text.is_empty()).then_some(text)
}

fn data_dirs() -> Vec<PathBuf> {
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| fs_model::home_dir().join(".local/share"));
    let system = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    std::iter::once(home).chain(system.split(':').filter(|s| !s.is_empty()).map(PathBuf::from)).collect()
}

/// Parse a desktop entry: the application, and whether it is on offer for `mime`.
fn parse_desktop(text: &str, mime: &str) -> Option<(AppChoice, bool)> {
    let (mut name, mut exec, mut terminal, mut handles, mut hidden) = (None, None, false, false, false);
    let mut in_entry = false;
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_entry = line == "[Desktop Entry]";
            continue;
        }
        if !in_entry {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        match key.trim() {
            "Name" => name = Some(value.to_string()),
            "Exec" => exec = Some(value.to_string()),
            "Terminal" => terminal = value == "true",
            "NoDisplay" | "Hidden" => hidden |= value == "true",
            "MimeType" => {
                handles = value.split(';').any(|m| m == mime || (m == "text/plain" && mime.starts_with("text/")))
            }
            _ => {}
        }
    }
    Some((AppChoice { name: name?, exec: exec?, terminal, is_default: false }, handles && !hidden))
}

pub(super) fn file_mime(path: &Path) -> Option<String> {
    command_line("xdg-mime", &["query".as_ref(), "filetype".as_ref(), path.as_os_str()])
}

/// Desktop entry file of the default application.
fn default_id(mime: &str) -> Option<String> {
    command_line("xdg-mime", &["query".as_ref(), "default".as_ref(), mime.as_ref()])
}

pub(super) fn default_app(mime: &str) -> Option<AppChoice> {
    let id = default_id(mime)?;
    let text = data_dirs().iter().find_map(|dir| fs::read_to_string(dir.join("applications").join(&id)).ok())?;
    parse_desktop(&text, mime).map(|(app, _)| app)
}

/// Split an `Exec=` value into arguments (double quotes and backslash escapes).
fn split_exec(exec: &str) -> Vec<String> {
    let (mut args, mut current, mut quoted, mut started) = (Vec::new(), String::new(), false, false);
    let mut chars = exec.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' => {
                if let Some(next) = chars.next() {
                    current.push(next);
                    started = true;
                }
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    args.push(std::mem::take(&mut current));
                    started = false;
                }
            }
            c => {
                current.push(c);
                started = true;
            }
        }
    }
    if started {
        args.push(current);
    }
    args
}

/// Replace the file field codes of an `Exec=` line with `path`, drop the others.
fn expand_exec(exec: &str, path: &Path) -> Vec<String> {
    let file = path.to_string_lossy().to_string();
    let mut used = false;
    let mut args = Vec::new();
    for token in split_exec(exec) {
        if matches!(token.as_str(), "%f" | "%F" | "%u" | "%U") {
            args.push(file.clone());
            used = true;
        } else if token.len() == 2 && token.starts_with('%') && token != "%%" {
            // %i %c %k and deprecated codes expand to nothing.
        } else {
            let mut arg = token.replace("%%", "\u{0}");
            for code in ["%f", "%F", "%u", "%U"] {
                if arg.contains(code) {
                    arg = arg.replace(code, &file);
                    used = true;
                }
            }
            args.push(arg.replace('\u{0}', "%"));
        }
    }
    if !used && !args.is_empty() {
        args.push(file);
    }
    args
}

/// Applications for a file: desktop entries that declare its MIME type, or else whichever of
/// a short list of usual suspects is installed.
fn resolve_apps(path: &Path) -> Vec<AppChoice> {
    let mime = file_mime(path);
    let default_id = mime.as_deref().and_then(default_id);

    let mut found: Vec<AppChoice> = Vec::new();
    if let Some(mime) = &mime {
        let mut seen: HashSet<OsString> = HashSet::new();
        for dir in data_dirs() {
            let Ok(entries) = fs::read_dir(dir.join("applications")) else { continue };
            for entry in entries.flatten() {
                let file_name = entry.file_name();
                if !file_name.to_string_lossy().ends_with(".desktop") || !seen.insert(file_name.clone()) {
                    continue;
                }
                let Ok(text) = fs::read_to_string(entry.path()) else { continue };
                let Some((mut choice, offered)) = parse_desktop(&text, mime) else { continue };
                choice.is_default = default_id.as_deref() == file_name.to_str();
                if choice.is_default {
                    found.retain(|c| c.name != choice.name);
                }
                if (offered || choice.is_default) && !found.iter().any(|c| c.name == choice.name) {
                    found.push(choice);
                }
            }
        }
    }
    found.sort_by(|a, b| b.is_default.cmp(&a.is_default).then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase())));
    found.truncate(8);
    if found.is_empty() {
        let usual = [("nvim", true), ("imv", false), ("mpv", false), ("zathura", false), ("firefox", false)];
        found = usual
            .into_iter()
            .filter(|(program, _)| on_path(program).is_some())
            .map(|(program, terminal)| AppChoice::new(program, terminal))
            .collect();
    }
    found
}

// ── view ─────────────────────────────────────────────────────────────────────

fn panel(
    level: usize,
    width: f32,
    max_height: f32,
    rows: &[Row],
    highlight: Option<usize>,
    cx: &mut Context<FmApp>,
) -> Div {
    let t = theme(cx).clone();
    // Only a very low window makes it scroll.
    let mut body = div()
        .id(("menu-body", level))
        .p(px(FRAME - 1.))
        .flex()
        .flex_col()
        .max_h(px(max_height - 2.))
        .overflow_y_scroll();
    for (ix, row) in rows.iter().enumerate() {
        let item = match row {
            Row::Sep => {
                body = body.child(div().h(px(1.)).my(px(6.)).mx(px(10.)).flex_none().bg(t.line));
                continue;
            }
            Row::Item(item) => item,
        };
        let lit = highlight == Some(ix);
        let lead = match item.lead {
            Lead::Icon(ic) => {
                Some(icon(ic, 16.).text_color(if lit { t.fg_strong } else { t.fg_muted }).into_any_element())
            }
            Lead::Dot(tag) => Some(
                div().size(px(8.)).flex_none().rounded_full().bg(t.spectrum[tag % t.spectrum.len()]).into_any_element(),
            ),
            Lead::None => None,
        };
        let hint = if matches!(item.cmd, Cmd::Sub(_)) { Some("›") } else { item.hint };
        let el = div()
            .id(("menu-item", level * 1000 + ix))
            .h(px(ITEM_H))
            .flex_none()
            .px(px(10.))
            .flex()
            .items_center()
            .gap(px(12.))
            .rounded(t.corners.row)
            .text_size(px(theme::TEXT_SMALL))
            .line_height(px(19.))
            .text_color(if lit { t.fg_strong } else { t.fg })
            .when(lit, |d| d.bg(t.line))
            .children(lead)
            .child(div().flex_1().min_w_0().truncate().child(item.label.clone()))
            .when(item.on, |d| {
                d.child(icon(Icon::Check, 16.).text_color(if lit { t.fg_strong } else { t.fg_muted }))
            })
            .children(hint.map(|hint| div().flex_none().text_color(t.fg_subtle).child(hint)));
        body = body.child(if item.disabled {
            el.opacity(0.4)
        } else {
            el.cursor_pointer()
                .on_mouse_move(cx.listener(move |app, _: &MouseMoveEvent, _, cx| hover(app, level, ix, cx)))
                .on_click(cx.listener(move |app, _, window, cx| activate(app, level, ix, window, cx)))
        });
    }
    div()
        .absolute()
        .w(px(width))
        .bg(t.surface)
        .border_1()
        .border_color(t.frame)
        .rounded(t.corners.menu)
        .occlude()
        // Clicks inside the menu are not "outside" clicks.
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
        .child(body)
}

pub(super) fn render(app: &FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let menu = app.overlays.menu.as_ref()?;
    let viewport = window.viewport_size();
    let (vw, vh) = (f32::from(viewport.width), f32::from(viewport.height));
    let place = |want: f32, size: f32, limit: f32| want.min(limit - size - EDGE).max(EDGE);

    let room = vh - 2. * EDGE;
    let height = panel_height(&menu.rows).min(room);
    let x = place(f32::from(menu.position.x), MENU_W, vw);
    let y = place(f32::from(menu.position.y), height, vh);
    let motion = || Animation::new(Duration::from_millis(theme::DUR_FAST)).with_easing(ease_standard);

    let main = panel(0, MENU_W, room, &menu.rows, menu.highlight, cx)
        .left(px(x))
        .with_animation(("menu", menu.seq), motion(), move |el, delta| el.opacity(delta).top(px(y + 8. * (1. - delta))));

    let sub = menu.sub.as_ref().map(|sub| {
        let rows = sub_rows(menu, sub.kind);
        let above: f32 = menu.rows[..sub.parent.min(menu.rows.len())].iter().map(row_height).sum();
        // The first row of the submenu is level with the row that opened it.
        let sub_y = place(y + above, panel_height(&rows).min(room), vh);
        // To the right of the parent, or to its left when there is no room.
        let fits_right = x + MENU_W + SUB_GAP + SUB_W + EDGE <= vw;
        let sub_x = if fits_right { x + MENU_W + SUB_GAP } else { (x - SUB_W - SUB_GAP).max(EDGE) };
        panel(1, SUB_W, room, &rows, sub.highlight, cx).left(px(sub_x)).with_animation(
            ElementId::Name(format!("submenu-{}-{}", menu.seq, sub.parent).into()),
            motion(),
            move |el, delta| el.opacity(delta).top(px(sub_y + 8. * (1. - delta))),
        )
    });

    Some(
        modal_layer(app, Layer::Menu, "FmMenu", false, cx)
            .on_action(cx.listener(|app, _: &MenuUp, _, cx| key_move(app, -1, cx)))
            .on_action(cx.listener(|app, _: &MenuDown, _, cx| key_move(app, 1, cx)))
            .on_action(cx.listener(|app, _: &MenuLeft, _, cx| key_left(app, cx)))
            .on_action(cx.listener(|app, _: &MenuRight, _, cx| key_right(app, cx)))
            .on_action(cx.listener(|app, _: &MenuActivate, window, cx| key_activate(app, window, cx)))
            .on_mouse_down(MouseButton::Left, cx.listener(|app, _, window, cx| close(app, window, cx)))
            .on_mouse_down(MouseButton::Right, cx.listener(|app, _, window, cx| close(app, window, cx)))
            .child(main)
            .children(sub)
            .into_any_element(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_field_codes() {
        let path = Path::new("/tmp/a b.txt");
        assert_eq!(expand_exec("nvim %F", path), ["nvim", "/tmp/a b.txt"]);
        assert_eq!(expand_exec("app --name \"My App\" %i %c --file=%f", path), ["app", "--name", "My App", "--file=/tmp/a b.txt"]);
        assert_eq!(expand_exec("viewer", path), ["viewer", "/tmp/a b.txt"]);
        assert_eq!(expand_exec("sh -c \"echo 100%%\" %u", path), ["sh", "-c", "echo 100%", "/tmp/a b.txt"]);
    }

    #[test]
    fn desktop_entries() {
        let text = "[Desktop Entry]\nName=Neovim\nExec=nvim %F\nTerminal=true\nMimeType=text/plain;text/x-c;\n\n[Desktop Action new]\nName=Other\nExec=other\n";
        let (app, offered) = parse_desktop(text, "text/x-rust").unwrap();
        assert!(offered);
        assert_eq!((app.name.as_str(), app.exec.as_str(), app.terminal), ("Neovim", "nvim %F", true));
        assert!(!parse_desktop(text, "image/png").unwrap().1);
        assert!(!parse_desktop(&text.replace("Terminal=true", "NoDisplay=true"), "text/plain").unwrap().1);
    }

    #[test]
    fn keyboard_steps_skip_separators_and_disabled_rows() {
        let rows = vec![
            Row::Item(Item::new(Icon::File, "a", Cmd::Nothing)),
            Row::Sep,
            Row::Item(Item::new(Icon::File, "b", Cmd::Nothing).disabled(true)),
            Row::Item(Item::new(Icon::File, "c", Cmd::Nothing)),
        ];
        assert_eq!(step(&rows, None, 1), Some(0));
        assert_eq!(step(&rows, Some(0), 1), Some(3));
        assert_eq!(step(&rows, Some(3), 1), Some(0));
        assert_eq!(step(&rows, None, -1), Some(3));
        assert_eq!(step(&rows, Some(0), -1), Some(3));
        assert_eq!(panel_height(&rows), 14. + 3. * 32. + 13.);
    }

    fn labels(rows: &[Row]) -> Vec<&str> {
        rows.iter().filter_map(|r| if let Row::Item(item) = r { Some(item.label.as_ref()) } else { None }).collect()
    }

    #[test]
    fn first_item_follows_the_type() {
        let caps = Caps { tar: true, terminal: Some("kitty".into()), nvim: true, imv: false };
        let first = |name: &str, is_dir, picking| {
            labels(&file_rows(&Path::new("/x").join(name), is_dir, false, picking, &"Open in nvim".into(), None, &caps))[0]
                .to_string()
        };
        assert_eq!(first("flake.nix", false, false), "Open in nvim");
        assert_eq!(first("a.tar.gz", false, false), "Extract here");
        assert_eq!(first("docs", true, false), "Open");
        assert_eq!(first("flake.nix", false, true), "Choose");
        assert!(runs("\"/usr/bin/nvim\" %F", "nvim"));
        assert!(runs("/usr/bin/kitty --class nvim-wrapper -e nvim %F", "nvim"));
        assert!(!runs("/usr/bin/gedit %U", "nvim"));
    }

    #[test]
    fn compress_from_several_folders() {
        let paths = |list: &[&str]| list.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(common_folder(&paths(&["/a/b/x", "/a/b/y"])), Some("/a/b".into()));
        assert_eq!(common_folder(&paths(&["/a/b/x", "/a/c/d/y"])), Some("/a".into()));
        assert_eq!(common_folder(&paths(&["/a/b/x", "/a/b"])), Some("/a".into()));
        assert_eq!(common_folder(&[]), None);
    }

    #[test]
    fn hidden_files_are_a_switch() {
        let (off, on) = (hidden_item(false), hidden_item(true));
        assert_eq!(off.label, on.label);
        assert_eq!((off.on, on.on), (false, true));
    }

    #[test]
    fn trash_offers_to_delete() {
        assert_eq!(remove_item(&[PathBuf::from("/x/a")]).label, "Move to trash");
        assert_eq!(remove_item(&[fs_model::trash_dir().join("a")]).label, "Delete for good");
    }
}
