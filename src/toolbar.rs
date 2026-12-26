//! The header above the files: where you are as a title, with the folder above it as a button,
//! and three icon buttons (filter, grid, sort). It turns into a field while a path is typed
//! (`ctrl+l`), the list is filtered (`/`) or folders are searched (`ctrl+/`).
//!
//! OWNER: toolbar agent.
//!
//! - `toolbar/path.rs` — the title, typing a path, completions, invalid-path message.
//! - `toolbar/search.rs` — the filter and search inside folders.
//! - `toolbar/sort.rs` — sort / hidden menu.
//!
//! Popups (completions, sort menu) are absolutely positioned children of the header wrapped in
//! `deferred(..)`, so they paint above the file list, and `.occlude()` so the list underneath
//! does not see the mouse.

mod classic;
mod path;
mod search;
mod sort;

use gpui::{AnyElement, Context, Focusable, MouseButton, Subscription, Window, div, prelude::*, px};

use crate::{
    actions::{EditPath, Filter, RecursiveSearch, SortMenu},
    app::{FmApp, ViewMode},
    icons::Icon,
    text_input::TextInput,
    theme,
    ui::{icon_button, icon_toggle},
};

pub use path::reveal;
pub use search::{HeldFolder, SearchView, age, find_ignore_case, rerun as rerun_search};

/// Padding of the header: left as the rows below, right as their right edge.
const PAD_TOP: f32 = 18.;
const PAD_RIGHT: f32 = 20.;
const PAD_BOTTOM: f32 = 16.;
const PAD_LEFT: f32 = 24.;

pub struct ToolbarState {
    path: path::PathBarState,
    filter: search::FilterState,
    sort: sort::SortMenuState,
    _subscriptions: Vec<Subscription>,
}

impl ToolbarState {
    pub fn new(window: &mut Window, cx: &mut Context<FmApp>) -> Self {
        let path_input = cx.new(|cx| TextInput::new("", cx));
        let filter_input = cx.new(|cx| TextInput::new(search::placeholder(false), cx));
        let sort_focus = cx.focus_handle();
        let subscriptions = vec![
            cx.subscribe_in(&path_input, window, path::on_input_event),
            cx.subscribe_in(&filter_input, window, search::on_input_event),
            // `TextInput` does not report focus loss itself; watch the handles.
            cx.on_blur(&path_input.focus_handle(cx), window, |app, _, cx| path::leave_edit(app, cx)),
            cx.on_blur(&filter_input.focus_handle(cx), window, |app, _, cx| search::on_blur(app, cx)),
            cx.on_blur(&sort_focus, window, |app, _, cx| sort::close(app, cx)),
        ];
        ToolbarState {
            path: path::PathBarState::new(path_input),
            filter: search::FilterState::new(filter_input),
            sort: sort::SortMenuState::new(sort_focus),
            _subscriptions: subscriptions,
        }
    }
}

/// The active tab now shows another directory (navigation, tab switch) or its filter was
/// cleared by the shell: sync the header from `app.tab()`.
pub fn on_directory_changed(app: &mut FmApp, cx: &mut Context<FmApp>) {
    path::leave_edit(app, cx);
    search::close_field(app, cx);
    search::sync_from_tab(app, cx);
}

/// The header is the filter or the search field: the files are shown as a list, also when
/// the grid is on.
pub fn is_finding(app: &FmApp) -> bool {
    search::is_shown(app)
}

/// The theme has changed, and the design with it.
pub fn on_design_changed(app: &mut FmApp, cx: &mut Context<FmApp>) {
    // The rows of the menu are others now.
    app.toolbar.sort.highlight = None;
    search::sync_from_tab(app, cx);
}

/// `esc` cascade: close path edit / completions / sort menu, or leave the search.
/// Return true if something was closed.
pub fn cancel(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> bool {
    let closed = if app.toolbar.sort.open {
        sort::close(app, cx);
        true
    } else if app.toolbar.path.editing {
        path::leave_edit(app, cx);
        true
    } else if app.tab().search.is_some() && app.tab().selected.is_empty() {
        // With rows selected, `esc` first lets go of them (the shell does that).
        app.end_search(cx);
        true
    } else {
        app.toolbar.filter.input.read(cx).is_focused(window)
    };
    if closed {
        app.focus_list(window);
        cx.notify();
    }
    closed
}

/// `/` — focus the filter field.
pub fn act_filter(app: &mut FmApp, _: &Filter, window: &mut Window, cx: &mut Context<FmApp>) {
    search::focus_filter(app, window, cx);
}

/// `ctrl+/` — search inside folders.
pub fn act_recursive_search(app: &mut FmApp, _: &RecursiveSearch, window: &mut Window, cx: &mut Context<FmApp>) {
    if app.in_tag_view() {
        return crate::overlays::toast(app, "Open a folder first: a tag has no folders inside", cx);
    }
    search::enter_search(app, window, cx);
}

/// `ctrl+l` — type a path.
pub fn act_edit_path(app: &mut FmApp, _: &EditPath, window: &mut Window, cx: &mut Context<FmApp>) {
    path::start_edit(app, window, cx);
}

/// `s` — open the sort / hidden menu.
pub fn act_sort_menu(app: &mut FmApp, _: &SortMenu, window: &mut Window, cx: &mut Context<FmApp>) {
    sort::toggle(app, true, window, cx);
}

pub fn render(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> AnyElement {
    // A field that is no longer shown must not keep the keyboard (e.g. the directory changed
    // through `alt+←` while the path was being edited): hand focus back to the list.
    let finding = is_finding(app);
    let st = &app.toolbar;
    let stray_focus = (!st.path.editing && st.path.input.read(cx).is_focused(window))
        || (!finding && !theme::is_classic() && st.filter.input.read(cx).is_focused(window))
        || (!st.sort.open && st.sort.focus.is_focused(window));
    if stray_focus {
        app.focus_list(window);
    }

    if theme::is_classic() {
        return classic::render(app, window, cx);
    }
    let header = div()
        .relative()
        .min_h(px(theme::TOOLBAR_H))
        .flex_none()
        .flex()
        .items_end()
        .gap(px(12.))
        .pt(px(PAD_TOP))
        .pr(px(PAD_RIGHT))
        .pb(px(PAD_BOTTOM))
        .pl(px(PAD_LEFT));
    let header = if app.toolbar.path.editing {
        header.child(path::field(app, cx))
    } else if finding {
        header.child(search::field(app, cx))
    } else {
        let grid = app.view_mode == ViewMode::Grid;
        header
            .child(path::title(app, cx))
            .child(
                icon_button("filter-button", Icon::Search, cx)
                    .on_click(cx.listener(|app, _, window, cx| search::focus_filter(app, window, cx))),
            )
            .child(icon_toggle("grid-button", Icon::Grid, grid, cx).on_click(cx.listener(move |app, _, window, cx| {
                app.focus_list(window);
                app.set_view_mode(if grid { ViewMode::List } else { ViewMode::Grid }, cx)
            })))
            .child(sort::button(app, cx))
    };
    // The menu hangs on the header, not on its button: `s` works in every state of the header.
    header.children(sort::menu(app, window, cx)).into_any_element()
}

/// Mouse-down listener for popups and fields: keeps the click from moving keyboard focus to
/// the root (which would blur the text field the popup belongs to).
fn keep_focus<E: InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
}
