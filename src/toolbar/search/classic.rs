//! The classic design of the filter field, and of what a search inside folders has found: a list
//! that hangs under the field, over the folder it looked in. Its rows are the rows of the tab, so
//! everything that works on a row works on them.

use std::{ops::Range, time::Duration};

use gpui::{
    Animation, AnimationExt, AnyElement, Context, Focusable, MouseButton, Window, deferred, div, prelude::*, px,
    uniform_list,
};

use super::{Limit, find_ignore_case};
use crate::{
    app::{FmApp, LoadState},
    classic::{self, label, shadow_overlay, type_icon},
    file_view::wire,
    icons::{Icon, icon},
    theme::{Theme, theme},
    toolbar::{keep_focus, path::classic::POPUP_TOP},
};

pub(super) const FILTER_PLACEHOLDER: &str = "filter  /";
pub(super) const SEARCH_PLACEHOLDER: &str = "search recursively";
const RESULTS_W: f32 = 420.;
const VISIBLE_ROWS: usize = 12;
const ROW_H: f32 = 28.;

pub(in crate::toolbar) fn render(app: &mut FmApp, window: &mut Window, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let st = &app.toolbar.filter;
    let searching = app.tab().search.is_some();
    let active = searching || st.input.read(cx).is_focused(window);

    let field = div()
        .id("filter-field")
        .size_full()
        .flex()
        .items_center()
        .gap(px(8.))
        .px(px(10.))
        .bg(t.bg)
        .border_1()
        .border_color(if active { t.accent } else { t.line })
        .font_family(t.font_mono.clone())
        .text_size(px(12.))
        .text_color(t.fg)
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(|app, _, window, cx| {
                app.toolbar.filter.input.focus_handle(cx).focus(window);
                window.prevent_default();
            }),
        )
        .child(icon(Icon::Search, 14.).text_color(if searching { t.accent } else { t.fg_muted }))
        .child(st.input.clone());

    div()
        .relative()
        .flex_none()
        .w(px(200.))
        .h(px(32.))
        .child(field)
        .when_some(results_popup(app, &t, cx), |d, popup| d.child(deferred(popup)))
        .into_any_element()
}

fn result_row(app: &FmApp, row: usize, t: &Theme, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let tab = app.tab();
    let entry = tab.entry_at(row)?;
    let name = entry.name.to_string();
    let needle = tab.search.as_ref()?.answered().unwrap_or_default().to_lowercase();
    let (start, end) = find_ignore_case(&name, &needle).unwrap_or((0, 0));
    let parent = match entry.path.parent().and_then(|dir| dir.strip_prefix(&tab.path).ok()) {
        Some(dir) if !dir.as_os_str().is_empty() => format!("{}/", dir.display()),
        _ => "./".to_string(),
    };
    let hover_bg = t.surface_2;
    let el = div()
        .id(("search-result", row))
        .h(px(ROW_H))
        .w_full()
        .flex_none()
        .px(px(10.))
        .flex()
        .items_center()
        .gap(px(10.))
        .cursor_pointer()
        .when(tab.cursor == row || tab.is_selected(&entry.path), |d| d.bg(t.surface_2))
        .hover(move |s| s.bg(hover_bg))
        .child(icon(type_icon(entry.file_type), 13.).text_color(t.fg_muted))
        .child(
            div()
                .flex()
                .flex_shrink()
                .min_w_0()
                .overflow_hidden()
                .whitespace_nowrap()
                .child(div().flex_none().child(name[..start].to_string()))
                .child(div().flex_none().text_color(t.accent).child(name[start..end].to_string()))
                .child(div().flex_none().child(name[end..].to_string())),
        )
        .child(
            div().flex_1().min_w(px(60.)).truncate().text_size(px(11.)).text_color(t.fg_muted).child(parent),
        );
    Some(wire(el, row, entry, cx).into_any_element())
}

fn results_popup(app: &FmApp, t: &Theme, cx: &mut Context<FmApp>) -> Option<AnyElement> {
    let tab = app.tab();
    let search = tab.search.as_ref()?;
    // Nothing asked yet, or the walk has not begun.
    search.held.as_ref()?;

    let count = tab.visible.len();
    let rows = uniform_list(
        "search-results",
        count,
        cx.processor(|this, range: Range<usize>, _, cx| {
            let t = theme(cx).clone();
            range.filter_map(|row| result_row(this, row, &t, cx)).collect::<Vec<_>>()
        }),
    )
    .track_scroll(tab.scroll.clone())
    .w_full()
    .h(px(count.min(VISIBLE_ROWS) as f32 * ROW_H));

    let status = match &search.found {
        _ if tab.load == LoadState::Loading => "searching…".to_string(),
        None => "searching…".to_string(),
        Some(found) if count == 0 && found.limit == Some(Limit::Visited) => {
            format!("nothing in the first {} names", super::MAX_VISITED)
        }
        Some(found) if count == 0 => format!("no matches for “{}”", found.query),
        Some(found) if found.limit.is_some() => format!("first {count} matches · refine the query"),
        Some(_) if count == 1 => "1 match".to_string(),
        Some(_) => format!("{count} matches"),
    };

    let panel = keep_focus(
        div()
            .absolute()
            .top(px(POPUP_TOP))
            .right_0()
            .w(px(RESULTS_W))
            .p(px(4.))
            .flex()
            .flex_col()
            .bg(t.surface)
            .border_1()
            .border_color(t.line)
            .shadow(shadow_overlay())
            .occlude()
            .font_family(t.font_mono.clone())
            .text_size(px(12.))
            .text_color(t.fg),
    )
    .when(count > 0, |d| d.child(rows))
    .child(div().h(px(ROW_H)).flex_none().px(px(10.)).flex().items_center().child(label(status, cx).truncate()));

    Some(
        panel
            .with_animation(
                ("search-popup", tab.id),
                Animation::new(Duration::from_millis(classic::DUR_FAST)).with_easing(classic::ease_standard),
                |el, delta| el.opacity(delta).top(px(POPUP_TOP - 4. + 4. * delta)),
            )
            .into_any_element(),
    )
}
