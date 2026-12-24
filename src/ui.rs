//! Small shared building blocks. Everything reads the theme global; nothing owns state.

use gpui::{
    App, Context, Div, ElementId, FontWeight, Hsla, Render, SharedString, Stateful, Window, div, linear_color_stop, linear_gradient, prelude::*,
    px, relative,
};

use crate::{
    icons::{Icon, icon},
    theme::{self, theme},
};

// ── text ──────────────────────────────────────────────────────────────────────

/// Label: mono 11, uppercase, subtle. (GPUI has no letter-spacing; the tracking is dropped.)
pub fn label(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = theme(cx);
    let text: SharedString = text.into();
    div()
        .font_family(t.font_mono.clone())
        .text_size(px(11.))
        .line_height(px(15.))
        .text_color(t.fg_subtle)
        .flex_none()
        .child(SharedString::from(text.to_uppercase()))
}

/// Mono text at 12.
pub fn mono(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = theme(cx);
    div().font_family(t.font_mono.clone()).text_size(px(12.)).child(text.into())
}

/// A number or other meta next to a name: mono 12/16, subtle.
pub fn num(text: impl Into<SharedString>, cx: &App) -> Div {
    mono(text, cx).line_height(px(16.)).text_color(theme(cx).fg_subtle)
}

/// Secondary text: sans 13/19, subtle.
pub fn small(text: impl Into<SharedString>, cx: &App) -> Div {
    div().text_size(px(theme::TEXT_SMALL)).line_height(px(19.)).text_color(theme(cx).fg_subtle).child(text.into())
}

/// Page title: sans 26/31, medium, strong.
pub fn title(text: impl Into<SharedString>, cx: &App) -> Div {
    div()
        .text_size(px(theme::TEXT_TITLE))
        .line_height(px(31.))
        .font_weight(FontWeight::MEDIUM)
        .text_color(theme(cx).fg_strong)
        .child(text.into())
}

/// Underlined text button, 13/18. Add `.on_click(..)` yourself.
pub fn link(id: impl Into<ElementId>, text: impl Into<SharedString>, cx: &App) -> Stateful<Div> {
    let t = theme(cx);
    let strong = t.fg_strong;
    div()
        .id(id)
        .text_size(px(theme::TEXT_SMALL))
        .line_height(px(18.))
        .text_color(t.fg_muted)
        .underline()
        .text_decoration_color(t.line_strong)
        .cursor_pointer()
        .hover(move |s| s.text_color(strong))
        .child(text.into())
}

/// Keycap: 20 high, mono 11, hairline border. Key names are written `Space`, `Ctrl+L`.
pub fn keycap(text: impl Into<SharedString>, cx: &App) -> Div {
    let t = theme(cx);
    div()
        .h(px(20.))
        .px(px(6.))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .border_1()
        .border_color(t.frame)
        .rounded(t.radius_sm)
        .font_family(t.font_mono.clone())
        .text_size(px(11.))
        .line_height(px(18.))
        .text_color(t.fg_subtle)
        .child(text.into())
}

/// Keycap and what the key does, `gap` px apart; 13 subtle.
pub fn key_hint(key: impl Into<SharedString>, text: impl Into<SharedString>, gap: f32, cx: &App) -> Div {
    div().flex().flex_none().items_center().gap(px(gap)).child(keycap(key, cx)).child(small(text, cx))
}

// ── buttons ───────────────────────────────────────────────────────────────────

/// 34×34 icon button, icon 18. Add `.on_click(..)` yourself.
pub fn icon_button(id: impl Into<ElementId>, ic: Icon, cx: &App) -> Stateful<Div> {
    icon_button_sized(id, ic, 34., 18., cx)
}

pub fn icon_button_sized(id: impl Into<ElementId>, ic: Icon, box_size: f32, icon_size: f32, cx: &App) -> Stateful<Div> {
    icon_button_base(id, ic, box_size, icon_size, false, cx)
}

/// [`icon_button`] that stays lit while `pressed` (a view that is on, a menu that is open).
pub fn icon_toggle(id: impl Into<ElementId>, ic: Icon, pressed: bool, cx: &App) -> Stateful<Div> {
    icon_button_base(id, ic, 34., 18., pressed, cx)
}

fn icon_button_base(
    id: impl Into<ElementId>,
    ic: Icon,
    box_size: f32,
    icon_size: f32,
    pressed: bool,
    cx: &App,
) -> Stateful<Div> {
    // An svg does not inherit the text colour, so the button is a hover group for its icon.
    const GROUP: &str = "ui-icon-button";
    let t = theme(cx);
    let (hover_bg, line, strong) = (t.surface, t.line, t.fg_strong);
    div()
        .id(id)
        .group(GROUP)
        .size(px(box_size))
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .rounded(t.radius_row)
        .cursor_pointer()
        .map(|d| if pressed { d.bg(line) } else { d.hover(move |s| s.bg(hover_bg)).active(move |s| s.bg(line)) })
        .child(
            icon(ic, icon_size)
                .text_color(if pressed { strong } else { t.fg_muted })
                .group_hover(GROUP, move |s| s.text_color(strong)),
        )
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum ButtonKind {
    /// Filled with light. One per view, first in its row.
    Primary,
    /// Hairline border.
    Secondary,
    /// No border.
    Ghost,
}

/// Text button, 40 high, sans 14/500. Add `.on_click(..)` yourself.
pub fn button(id: impl Into<ElementId>, text: impl Into<SharedString>, kind: ButtonKind, cx: &App) -> Stateful<Div> {
    let t = theme(cx);
    button_base(id, text, kind, cx).h(px(40.)).px(px(16.)).rounded(t.radius_control).text_size(px(theme::TEXT_BASE))
}

/// Text button, 32 high, sans 13/500: in bars and panes.
pub fn button_small(
    id: impl Into<ElementId>,
    text: impl Into<SharedString>,
    kind: ButtonKind,
    cx: &App,
) -> Stateful<Div> {
    let t = theme(cx);
    button_base(id, text, kind, cx).h(px(32.)).px(px(12.)).rounded(t.radius_row).text_size(px(theme::TEXT_SMALL))
}

fn button_base(id: impl Into<ElementId>, text: impl Into<SharedString>, kind: ButtonKind, cx: &App) -> Stateful<Div> {
    let t = theme(cx);
    let base = div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .border_1()
        .font_family(t.font_sans.clone())
        .font_weight(FontWeight::MEDIUM)
        .whitespace_nowrap()
        .cursor_pointer()
        .child(text.into());
    let (accent, accent_hover, line, line_strong, s2) = (t.accent, t.accent_hover, t.line, t.line_strong, t.surface_2);
    match kind {
        ButtonKind::Primary => base
            .bg(accent)
            .border_color(accent)
            .text_color(t.on_accent)
            .hover(move |s| s.bg(accent_hover).border_color(accent_hover)),
        ButtonKind::Secondary => base
            .border_color(t.frame)
            .text_color(t.fg)
            .hover(move |s| s.bg(s2).border_color(line_strong))
            .active(move |s| s.bg(line)),
        ButtonKind::Ghost => base
            .border_color(gpui::transparent_black())
            .text_color(t.fg_muted)
            .hover(move |s| s.bg(s2))
            .active(move |s| s.bg(line)),
    }
}

/// Frame of a text field, 40 high; put the `TextInput` in it as the child.
pub fn field(focused: bool, cx: &App) -> Div {
    let t = theme(cx);
    div()
        .h(px(40.))
        .min_w_0()
        .px(px(12.))
        .flex()
        .items_center()
        .bg(t.bg)
        .border_1()
        .border_color(if focused { t.line_strong } else { t.frame })
        .rounded(t.radius_control)
        .text_size(px(theme::TEXT_BASE))
        .text_color(t.fg_strong)
}

// ── light ─────────────────────────────────────────────────────────────────────

/// The lit piece of a hairline that says where you are: 2×18 on the right edge of a
/// `relative()` row, vertically centred.
pub fn tick(cx: &App) -> Div {
    div().absolute().right_0().top(relative(0.5)).mt(px(-9.)).w(px(2.)).h(px(18.)).bg(theme(cx).accent)
}

/// A 2px line lit as far as `fraction` (0..=1): used share of a drive, progress of a job.
pub fn share_line(fraction: f32, cx: &App) -> Div {
    let t = theme(cx);
    share_fill(div().h(px(2.)).flex_none().bg(t.frame), fraction, 0.25, cx)
}

/// Puts the lit part of a line into `track`: from `from` opacity to full light.
pub fn share_fill(track: Div, fraction: f32, from: f32, cx: &App) -> Div {
    let light = theme(cx).accent;
    track.relative().child(
        div().absolute().left_0().top_0().bottom_0().w(relative(fraction.clamp(0., 1.))).bg(linear_gradient(
            90.,
            linear_color_stop(alpha(light, from), 0.),
            linear_color_stop(light, 1.),
        )),
    )
}

/// Height over which the lit top edge of a card fades out.
const EDGE_FALL: f32 = 90.;

/// The lit top edge of a card or popup: white along the top, fading down the sides. Add it as
/// the last child of a box with `border_1()` and corners of `radius` px, itself not
/// `overflow_hidden()`; it covers the top of that border.
pub fn lit_edge(radius: f32, cx: &App) -> Div {
    let light = theme(cx).fg_strong;
    let at = |y: f32| alpha(light, 0.55 * (1. - y / EDGE_FALL).max(0.));
    let side = || {
        div().absolute().top(px(radius)).h(px(EDGE_FALL - radius)).w(px(1.)).bg(linear_gradient(
            180.,
            linear_color_stop(at(radius), 0.),
            linear_color_stop(at(EDGE_FALL), 1.),
        ))
    };
    div()
        .absolute()
        .top(px(-1.))
        .left(px(-1.))
        .right(px(-1.))
        .h(px(EDGE_FALL))
        // The corners: GPUI borders have one colour, so they get the average of the fall there.
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .h(px(radius))
                .border_t_1()
                .border_l_1()
                .border_r_1()
                .border_color(at(radius / 2.))
                .rounded_t(px(radius)),
        )
        .child(div().absolute().top_0().left(px(radius * 0.7)).right(px(radius * 0.7)).h(px(1.)).bg(light))
        .child(side().left_0())
        .child(side().right_0())
}

// overlays: `lit_edge` cannot be seen on a box with a border: GPUI paints a border after the
// children. This one draws the whole border.
/// The border of a card, its top edge lit: white along the top, fading down the sides. Add it
/// as the last child of a `relative()` box with corners of `radius` px, a 1px border in
/// `transparent_black()` (it keeps the room) and no `overflow_hidden()`.
pub fn lit_border(radius: f32, cx: &App) -> Div {
    let t = theme(cx);
    let light = t.fg_strong;
    let at = |y: f32| if y < 1. { light } else { alpha(light, 0.55 * (1. - (y - 2.).max(0.) / (EDGE_FALL - 2.))) };
    // One colour per border, so the corners are cut into slices that get darker.
    let cuts = [0., 1., 2., 4., 7., 10., radius.max(11.)];
    let slices = cuts.windows(2).map(|cut| {
        let (top, bottom) = (cut[0], cut[1]);
        div().absolute().left_0().right_0().top(px(top)).h(px(bottom - top)).overflow_hidden().child(
            div()
                .absolute()
                .left_0()
                .right_0()
                .top(px(-top))
                // Corners are never rounder than half the height.
                .h(px(radius * 2.))
                .border_t_1()
                .border_l_1()
                .border_r_1()
                .border_color(at((top + bottom - 1.) / 2.))
                .rounded_t(px(radius)),
        )
    });
    let side = || {
        let from = cuts[cuts.len() - 1];
        div().absolute().top(px(from)).h(px(EDGE_FALL - from)).w(px(1.)).bg(linear_gradient(
            180.,
            linear_color_stop(at(from), 0.),
            linear_color_stop(alpha(light, 0.), 1.),
        ))
    };
    let whole = || div().absolute().top(px(-1.)).left(px(-1.)).right(px(-1.)).bottom(px(-1.));
    whole()
        .child(div().size_full().border_1().border_color(t.frame).rounded(px(radius)))
        // A card lower than the fall ends the light at its bottom corners.
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .bottom(px(radius))
                .overflow_hidden()
                .children(slices)
                .child(side().left_0())
                .child(side().right_0()),
        )
}

/// A small floating box with one line of text: tooltips, the drag chip.
pub fn tip(cx: &App) -> Div {
    let t = theme(cx);
    div()
        .h(px(32.))
        .pl(px(12.))
        .pr(px(10.))
        .flex()
        .items_center()
        .gap(px(10.))
        .bg(t.surface)
        .border_1()
        .border_color(t.frame)
        .rounded(t.radius_row)
        .font_family(t.font_sans.clone())
        .text_size(px(theme::TEXT_SMALL))
        .line_height(px(19.))
        .text_color(t.fg_strong)
        .whitespace_nowrap()
}

/// Tooltip with one line of text: `.tooltip(|_, cx| cx.new(|_| TextTip("…".into())).into())`.
pub struct TextTip(pub SharedString);

impl Render for TextTip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        tip(cx).child(self.0.clone())
    }
}

/// 1px horizontal divider.
pub fn hline(cx: &App) -> Div {
    div().h(px(1.)).w_full().flex_none().bg(theme(cx).line)
}

/// `color` at `alpha` opacity.
pub fn alpha(color: Hsla, alpha: f32) -> Hsla {
    Hsla { a: alpha, ..color }
}
