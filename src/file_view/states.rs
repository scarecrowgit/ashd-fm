//! What replaces the list / grid when there are no rows: loading, empty folder, no filter
//! matches, permission denied, folder / drive gone.

use std::{path::Path, sync::atomic::Ordering, time::Duration};

use gpui::{
    Animation, AnimationElement, AnimationExt, AnyElement, Context, ElementId, HighlightStyle, Hsla, SharedString, Styled,
    StyledText, Window, div, linear_color_stop, linear_gradient, prelude::*, px, relative,
};

use crate::{
    actions,
    app::FmApp,
    fs_model::{self, DirError},
    theme::{cubic_bezier, theme},
    ui::{self, ButtonKind, alpha, button},
};

/// Placeholder pulse: opacity .35 ↔ .8 over 1.4 s ease-in-out, `index` × 80 ms stagger.
pub fn pulse<E>(el: E, id: impl Into<ElementId>, index: usize) -> AnimationElement<E>
where
    E: Styled + IntoElement + 'static,
{
    let phase = index as f32 * 0.08 / 1.4;
    el.with_animation(id, Animation::new(Duration::from_millis(1400)).repeat(), move |el, delta| {
        let p = (delta - phase).rem_euclid(1.);
        let tri = if p < 0.5 { p * 2. } else { 2. - p * 2. };
        el.opacity(0.35 + 0.45 * cubic_bezier(0.42, 0., 0.58, 1., tri))
    })
}

/// A folder that reads faster than this never shows the loading line.
const LOADING_DELAY: Duration = Duration::from_millis(150);

/// Loading: light in five colours runs along the line under the header, and the words below
/// say how much there is to read.
pub fn loading(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let tab = app.tab();
    let shown = tab.loading_since.elapsed() >= LOADING_DELAY;
    let text = match tab.found.load(Ordering::Relaxed) {
        0 => SharedString::from("Reading…"),
        n => format!("Reading {} {}…", fs_model::format_count(n), if n == 1 { "item" } else { "items" }).into(),
    };
    let ends = [t.spectrum[0], t.spectrum[4]].map(|c| alpha(c, 0.));
    let stops: Vec<Hsla> = [ends[0]].into_iter().chain(t.spectrum).chain([ends[1]]).collect();
    let (subtle, strong) = (t.fg_subtle, t.fg_strong);
    let line = div().relative().h(px(1.)).w_full().overflow_hidden().with_animation(
        "loading-line",
        Animation::new(Duration::from_millis(1600)).repeat(),
        move |el, delta| {
            // The band is two widths long and moves by its own length, so it has no seam.
            // GPUI gradients have two stops: one piece per pair of colours.
            let pieces = stops.len() - 1;
            let piece = 2. / pieces as f32;
            el.children((0..2 * pieces).map(|ix| {
                let start = 2. * delta - 3. + ix as f32 * piece;
                div().absolute().top_0().bottom_0().left(relative(start)).w(relative(piece)).bg(linear_gradient(
                    90.,
                    linear_color_stop(stops[ix % pieces], 0.),
                    linear_color_stop(stops[ix % pieces + 1], 1.),
                ))
            }))
        },
    );
    let words = div().text_color(subtle).with_animation(
        "loading-words",
        Animation::new(Duration::from_millis(1800)).repeat(),
        move |el, delta| {
            // The same light on the letters: brightest at the middle, gone a fifth away.
            let light_at = |n: usize| {
                let x = n as f32 * 0.012;
                let distance = [2. * delta - 1., 2. * delta + 1.].map(|start| ((x - start) / 2. - 0.5).abs());
                (1. - distance[0].min(distance[1]) / 0.2).clamp(0., 1.)
            };
            let highlights: Vec<_> = text
                .char_indices()
                .enumerate()
                .map(|(n, (at, ch))| {
                    let color = Hsla { l: subtle.l + (strong.l - subtle.l) * light_at(n), ..subtle };
                    (at..at + ch.len_utf8(), HighlightStyle { color: Some(color), ..Default::default() })
                })
                .collect();
            el.child(StyledText::new(text.clone()).with_highlights(highlights))
        },
    );
    div()
        .size_full()
        .px(px(24.))
        .overflow_hidden()
        // The animations keep asking for frames, so this turns visible by itself.
        .when(!shown, |d| d.opacity(0.))
        .child(line)
        .child(div().mt(px(18.)).child(words))
        .into_any_element()
}

/// Title, a sentence and buttons, on the left: shared by every empty / error state.
fn block(title: impl Into<SharedString>, body: impl Into<SharedString>, buttons: Vec<AnyElement>, cx: &Context<FmApp>) -> AnyElement {
    div()
        .w_full()
        .max_w(px(460.))
        .px(px(24.))
        .py(px(76.))
        .child(ui::title(title, cx))
        .child(div().mt(px(8.)).mb(px(22.)).text_color(theme(cx).fg_muted).child(body.into()))
        .child(div().flex().flex_wrap().gap(px(8.)).children(buttons))
        .into_any_element()
}

/// A button that gives the keyboard back to the list and does `f`.
fn act(
    id: &'static str,
    text: &'static str,
    kind: ButtonKind,
    f: impl Fn(&mut FmApp, &mut Window, &mut Context<FmApp>) + 'static,
    cx: &mut Context<FmApp>,
) -> AnyElement {
    button(id, text, kind, cx)
        .on_click(cx.listener(move |this, _, window, cx| {
            cx.stop_propagation();
            this.focus_list(window);
            f(this, window, cx);
        }))
        .into_any_element()
}

/// Ready, nothing to show and no filter.
pub fn empty(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    if let Some(tag) = fs_model::tag_of(app.cwd()) {
        let title = format!("Nothing is {}", fs_model::tag_label(tag));
        let body = "Add the tag from a file's menu, or drop files on it in the sidebar.";
        return block(title, body, Vec::new(), cx);
    }
    let is_trash = app.cwd() == fs_model::trash_dir();
    let hidden = app.tab().entries.len();
    if is_trash && hidden == 0 {
        let body = "Files you move here stay until you delete them for good.";
        return block("The trash is empty", body, Vec::new(), cx);
    }
    let new_file = |kind, cx: &mut Context<FmApp>| {
        act("state-new-file", "New file", kind, |_, window, cx| window.dispatch_action(Box::new(actions::NewFile), cx), cx)
    };
    let new_folder = |cx: &mut Context<FmApp>| {
        let go = |_: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>| {
            window.dispatch_action(Box::new(actions::NewFolder), cx)
        };
        act("state-new-folder", "New folder", ButtonKind::Secondary, go, cx)
    };
    if hidden > 0 {
        let body = format!("{} not shown.", if hidden == 1 { "One item is".into() } else { format!("{hidden} items are") });
        let show = act("state-show-hidden", "Show hidden files", ButtonKind::Primary, |this, _, cx| this.set_show_hidden(true, cx), cx);
        let buttons = match is_trash {
            true => vec![show],
            false => vec![show, new_file(ButtonKind::Secondary, cx), new_folder(cx)],
        };
        return block("Only hidden files here", body, buttons, cx);
    }
    let buttons = vec![new_file(ButtonKind::Primary, cx), new_folder(cx)];
    block("Nothing here yet", "Drop files in, or make a new one.", buttons, cx)
}

/// Ready, entries exist but the filter matches none of them.
pub fn no_matches(app: &FmApp, cx: &mut Context<FmApp>) -> AnyElement {
    // header: a search inside folders found nothing.
    if let Some(search) = app.tab().search.as_ref() {
        let title = format!("No file matches {}", search.answered().unwrap_or_default());
        let body = if search.gave_up() {
            "There are too many folders in here to look into all of them. Search inside a smaller one."
        } else {
            "Not in this folder, and not in the folders inside it."
        };
        let clear = act("state-clear-search", "Clear", ButtonKind::Primary, |this, _, cx| this.end_search(cx), cx);
        return block(title, body, vec![clear], cx);
    }
    let title = format!("No file matches {}", app.tab().filter);
    let clear = |kind, cx: &mut Context<FmApp>| {
        let go = |this: &mut FmApp, _: &mut Window, cx: &mut Context<FmApp>| {
            this.set_filter("", cx);
            crate::toolbar::on_directory_changed(this, cx);
        };
        act("state-clear-filter", "Clear", kind, go, cx)
    };
    if app.in_tag_view() {
        return block(title, "The filter looks at the files with this tag only.", vec![clear(ButtonKind::Primary, cx)], cx);
    }
    let go = |_: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>| {
        window.dispatch_action(Box::new(actions::RecursiveSearch), cx)
    };
    let search = act("state-search-recursive", "Search inside folders", ButtonKind::Primary, go, cx);
    block(title, "The filter looks in this folder only.", vec![search, clear(ButtonKind::Secondary, cx)], cx)
}

fn back_button(cx: &mut Context<FmApp>) -> AnyElement {
    let go = |this: &mut FmApp, _: &mut Window, cx: &mut Context<FmApp>| {
        if this.can_go_back() { this.go_back(cx) } else { this.go_parent(cx) }
    };
    act("state-back", "Go back", ButtonKind::Secondary, go, cx)
}

/// "Open as root": a second fm window running as root through polkit (`pkexec`; the shell's
/// polkit agent asks for the password). pkexec clears the environment, so the Wayland socket
/// and library path are passed explicitly.
pub(super) fn open_as_root(app: &mut FmApp, path: std::path::PathBuf, cx: &mut Context<FmApp>) {
    use std::process::{Command, Stdio};
    let Ok(exe) = std::env::current_exe() else { return };
    let mut cmd = Command::new("pkexec");
    cmd.arg("env");
    let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap_or_default();
    let display = std::env::var("WAYLAND_DISPLAY").unwrap_or_else(|_| "wayland-0".into());
    let socket = if display.starts_with('/') { display } else { format!("{runtime}/{display}") };
    cmd.arg(format!("WAYLAND_DISPLAY={socket}"));
    for var in ["LD_LIBRARY_PATH", "XCURSOR_THEME", "XCURSOR_SIZE", "XKB_DEFAULT_LAYOUT", "LANG"] {
        if let Ok(value) = std::env::var(var) {
            cmd.arg(format!("{var}={value}"));
        }
    }
    cmd.arg(exe).arg("--theme").arg(theme(cx).name.label()).arg(&path);
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => return crate::overlays::toast_error(app, format!("Could not ask for the password: {}", fs_model::error_words(&err, Path::new("pkexec"))), cx),
    };
    // pkexec returns when the root window closes; 126/127 mean the request was refused.
    let wait = smol::unblock(move || child.wait());
    cx.spawn(async move |this, cx| {
        let status = wait.await;
        this.update(cx, |app, cx| match status.ok().and_then(|s| s.code()) {
            Some(126) => crate::overlays::toast_error(app, "Not opened: no password was given", cx),
            Some(127) => crate::overlays::toast_error(app, "Not opened: you may not act as administrator", cx),
            _ => {}
        })
        .ok();
    })
    .detach();
}

/// Name of the removable volume a path lives on (`/run/media/<user>/<NAME>/…`, `/media/<NAME>/…`).
pub(super) fn device_name(path: &Path) -> Option<String> {
    let (rest, skip) = if let Ok(rest) = path.strip_prefix("/run/media") {
        (rest, 1)
    } else if let Ok(rest) = path.strip_prefix("/media") {
        (rest, 0)
    } else {
        return None;
    };
    let mut parts = rest.components().map(|c| c.as_os_str().to_string_lossy().to_string());
    let first = parts.next()?;
    if skip == 0 { Some(first) } else { Some(parts.next().unwrap_or(first)) }
}

/// The directory could not be read.
pub fn error(app: &FmApp, err: &DirError, cx: &mut Context<FmApp>) -> AnyElement {
    let path = app.cwd().to_path_buf();
    if let DirError::PermissionDenied { owner } = err {
        let title = match owner {
            Some(owner) => format!("This folder belongs to {owner}"),
            None => "This folder is closed".to_string(),
        };
        let open = move |this: &mut FmApp, _: &mut Window, cx: &mut Context<FmApp>| open_as_root(this, path.clone(), cx);
        let buttons = vec![act("state-open-root", "Open as administrator", ButtonKind::Primary, open, cx), back_button(cx)];
        return block(title, "You can open it as administrator. It asks for your password.", buttons, cx);
    }

    let retry = act("state-retry", "Try again", ButtonKind::Primary, |this, _, cx| this.reload(cx), cx);
    if let Some(device) = device_name(&path) {
        let home = |this: &mut FmApp, _: &mut Window, cx: &mut Context<FmApp>| this.navigate(fs_model::home_dir(), cx);
        let buttons = vec![retry, act("state-home", "Go home", ButtonKind::Secondary, home, cx)];
        return block(format!("{device} was unplugged"), "Plug the drive back in to see its files.", buttons, cx);
    }
    let body = match err {
        DirError::Other(message) => message.clone(),
        _ => "It was moved or deleted.".to_string(),
    };
    block(format!("{} is not here", fs_model::short_name(&path)), body, vec![retry, back_button(cx)], cx)
}
