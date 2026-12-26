//! The classic design of the sidebar: 230 wide with places, devices, pinned folders and tags; in a
//! narrow window a rail of icons whose names fly out.

use std::time::Duration;

use gpui::{
    Animation, AnimationExt, AnyElement, Context, Div, Hsla, MouseButton, MouseDownEvent, Render, SharedString, Stateful,
    Window, deferred, div, prelude::*, px, relative,
};

use super::{Mount, PINS, PinDrag, eject, move_pin, tag_color, with_navigation};
use crate::{
    app::FmApp,
    classic::{self, TAG_NAMES, label, shadow_flyout},
    file_view::{
        as_drop_target,
        dnd::{DropAction, Spot, Target},
    },
    // One decimal below 10, none above: it is how capacities were written here too.
    fs_model::{self, format_size},
    icons::{Icon, icon},
    theme::{self, Theme, theme},
    ui,
};

/// Delay before the name of a rail item appears.
const FLYOUT_DELAY: Duration = Duration::from_millis(120);
const PADDING: f32 = 6.;
const ITEM_H: f32 = 28.;
/// The capacity bar turns `warn` at this fill fraction.
const WARN_FRACTION: f32 = 0.85;

/// The rail item under the pointer.
#[derive(Default)]
pub struct RailHover {
    hover: Option<SharedString>,
    /// Its name is shown: the delay is over.
    visible: bool,
    /// Tells pending delays apart.
    generation: u64,
}

/// The drive of the system was called "root".
fn device_name(m: &Mount) -> SharedString {
    if m.unnamed_root { "root".into() } else { m.name.clone() }
}

enum Lead {
    Icon(Icon),
    /// 8px tag dot.
    Dot(Hsla),
}

struct ItemSpec {
    /// Unique element id, also the flyout hover key.
    key: SharedString,
    lead: Lead,
    name: SharedString,
    meta: Option<SharedString>,
    active: bool,
}

fn hover_changed(app: &mut FmApp, key: &SharedString, hovered: bool, cx: &mut Context<FmApp>) {
    let rail = &mut app.sidebar.rail;
    if hovered {
        rail.hover = Some(key.clone());
        rail.visible = false;
        rail.generation += 1;
        let generation = rail.generation;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(FLYOUT_DELAY).await;
            this.update(cx, |this, cx| {
                if this.sidebar.rail.generation == generation {
                    this.sidebar.rail.visible = true;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    } else if rail.hover.as_ref() == Some(key) {
        rail.hover = None;
        rail.visible = false;
        rail.generation += 1;
        cx.notify();
    }
}

/// Flyout label to the right of a rail item. Deferred, so it escapes the rail's clipping.
fn flyout(spec: &ItemSpec, t: &Theme) -> impl IntoElement + use<> {
    let item_w = classic::SIDEBAR_RAIL_W - 2. * PADDING;
    let body = div()
        .absolute()
        .left(px(item_w + PADDING + 4.))
        .top(px(2.))
        .h(px(ITEM_H - 4.))
        .px(px(8.))
        .flex()
        .items_center()
        .gap(px(10.))
        .bg(t.surface)
        .border_1()
        .border_color(t.line)
        .shadow(shadow_flyout())
        .font_family(t.font_sans.clone())
        .text_size(px(12.))
        .text_color(t.fg)
        .whitespace_nowrap()
        .child(spec.name.clone())
        .when_some(spec.meta.clone(), |d, meta| {
            d.child(
                div()
                    .font_family(t.font_mono.clone())
                    .text_size(px(10.5))
                    .text_color(t.fg_muted)
                    .child(SharedString::from(meta.to_uppercase())),
            )
        })
        .with_animation(
            spec.key.clone(),
            Animation::new(Duration::from_millis(classic::DUR_FAST)).with_easing(theme::ease_enter),
            |d, delta| d.opacity(delta),
        );
    deferred(body).with_priority(1)
}

/// One 28px sidebar row (or a centred rail icon). Callers add the click handlers.
fn item(spec: ItemSpec, rail: bool, hover: Option<&SharedString>, t: &Theme, cx: &mut Context<FmApp>) -> Stateful<Div> {
    let hover_bg = t.surface_2;
    let lead = match spec.lead {
        Lead::Icon(ic) => icon(ic, 14.).text_color(t.fg_muted).into_any_element(),
        Lead::Dot(color) => div().size(px(8.)).mx(px(3.)).flex_none().rounded(px(4.)).bg(color).into_any_element(),
    };
    let mut row = div()
        .id(spec.key.clone())
        .relative()
        .h(px(ITEM_H))
        .w_full()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(10.))
        .cursor_pointer()
        .font_family(t.font_sans.clone())
        .text_size(px(12.5))
        .text_color(t.fg)
        .hover(move |s| s.bg(hover_bg));
    if spec.active {
        row = row
            .bg(t.surface_2)
            .child(div().absolute().left_0().top(px(6.)).bottom(px(6.)).w(px(2.)).bg(t.accent));
    }
    if rail {
        let key = spec.key.clone();
        let show = hover == Some(&spec.key);
        row.justify_center()
            .child(lead)
            .when(show, |d| d.child(flyout(&spec, t)))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| hover_changed(this, &key, *hovered, cx)))
    } else {
        row.px(px(10.))
            .child(lead)
            .child(div().flex_1().min_w_0().truncate().child(spec.name))
            .when_some(spec.meta, |d, meta| d.child(label(meta, cx)))
    }
}

fn group_header(text: &'static str, first: bool, rail: bool, cx: &mut Context<FmApp>) -> AnyElement {
    if rail {
        // Icon rail: no labels, thin separators between groups.
        if first {
            return div().flex_none().into_any_element();
        }
        return div().flex_none().py(px(6.)).px(px(6.)).child(div().h(px(1.)).w_full().flex_none().bg(theme(cx).line)).into_any_element();
    }
    div().flex_none().pt(px(14.)).px(px(10.)).pb(px(6.)).child(label(text, cx)).into_any_element()
}

/// Name row, 3px capacity bar and `used/total` readout (what is taken, of how much).
fn device(ix: usize, m: &Mount, t: &Theme, cx: &mut Context<FmApp>) -> Stateful<Div> {
    let fraction = if m.total == 0 { 0. } else { (m.used as f32 / m.total as f32).clamp(0., 1.) };
    let bar_color = if fraction >= WARN_FRACTION { t.warn } else { t.accent };
    let hover_bg = t.surface_2;
    let mut name_row = div()
        .flex()
        .items_center()
        .gap(px(10.))
        .child(icon(Icon::Disk, 14.).text_color(t.fg_muted))
        .child(div().flex_1().min_w_0().truncate().child(device_name(m)));
    if m.removable {
        let dev = m.device.clone();
        name_row = name_row.child(
            div()
                .id(("device-eject", ix))
                .size(px(22.))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .cursor_pointer()
                .hover(move |s| s.bg(hover_bg))
                .child(icon(Icon::Eject, 13.).text_color(t.fg_muted))
                .on_click(cx.listener(move |_, _, _, cx| {
                    // Don't also navigate to the mount point (the row's own click).
                    cx.stop_propagation();
                    eject(dev.clone(), cx);
                })),
        );
    }
    div()
        .id(("device", ix))
        .flex()
        .flex_col()
        .flex_none()
        .gap(px(6.))
        .px(px(10.))
        .py(px(6.))
        .cursor_pointer()
        .font_family(t.font_sans.clone())
        .text_size(px(12.5))
        .text_color(t.fg)
        .hover(move |s| s.bg(hover_bg))
        .child(name_row)
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .child(
                    div().relative().flex_1().h(px(3.)).bg(t.line).child(
                        div().absolute().left_0().top_0().bottom_0().w(relative(fraction)).bg(bar_color),
                    ),
                )
                .child(
                    div()
                        .flex_none()
                        .font_family(t.font_mono.clone())
                        .text_size(px(10.))
                        .text_color(t.fg_muted)
                        .child(format!("{}/{}", format_size(m.used), format_size(m.total))),
                ),
        )
}

/// The chip that follows the pointer while a pinned item is dragged.
struct PinGhost(SharedString);

impl Render for PinGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        div()
            .px(px(10.))
            .h(px(ITEM_H))
            .flex()
            .items_center()
            .gap(px(8.))
            .bg(t.surface)
            .border_1()
            .border_color(t.accent)
            .shadow(shadow_flyout())
            .font_family(t.font_sans.clone())
            .text_size(px(12.5))
            .text_color(t.fg)
            .child(icon(Icon::Pin, 14.).text_color(t.fg_muted))
            .child(self.0.clone())
    }
}

/// Tooltip with the full path of a pinned folder.
struct PathTip(SharedString);

impl Render for PathTip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx).clone();
        div()
            .px(px(8.))
            .py(px(4.))
            .bg(t.surface)
            .border_1()
            .border_color(t.line)
            .shadow(shadow_flyout())
            .font_family(t.font_mono.clone())
            .text_size(px(11.))
            .text_color(t.fg)
            .child(self.0.clone())
    }
}

/// "Pinned"; while folders that can be pinned are dragged it says "drop to pin", in the same place
/// and size, so that nothing below it moves.
fn pinned_header(app: &FmApp, rail: bool, droppable: bool, t: &Theme, cx: &mut Context<FmApp>) -> AnyElement {
    if rail {
        return group_header("pinned", false, rail, cx);
    }
    let text = label(if droppable { "drop to pin" } else { "pinned" }, cx).when(droppable, |d| d.text_color(t.fg));
    let header = div().id("pinned-header").flex_none().pt(px(14.)).px(px(10.)).pb(px(6.));
    as_drop_target(app, header, PINS, cx).child(text).into_any_element()
}

/// Without pinned folders there is no such group to drop on: this row stands at the end of the
/// sidebar while folders are dragged.
fn pin_zone(app: &FmApp, rail: bool, t: &Theme, cx: &mut Context<FmApp>) -> AnyElement {
    let zone = div()
        .id("pin-zone")
        .h(px(ITEM_H))
        .mt(px(14.))
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .gap(px(8.))
        .border_1()
        .border_dashed()
        .border_color(ui::alpha(t.accent, 0.6))
        .font_family(t.font_sans.clone())
        .text_size(px(12.))
        .text_color(t.fg_muted);
    as_drop_target(app, zone, PINS, cx)
        .child(icon(Icon::Pin, 14.).text_color(t.fg_muted))
        .when(!rail, |d| d.child("Drop a folder to pin"))
        .into_any_element()
}

pub fn render(app: &mut FmApp, window: &Window, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let rail = window.viewport_size().width < px(classic::BREAK_SIDEBAR);
    let cwd = app.cwd().to_path_buf();
    // A context menu open over the sidebar hides the pinned items' path tooltips.
    let menu_open = crate::overlays::menu_open(app);
    let sb = &app.sidebar;
    let hover = sb.rail.hover.clone().filter(|_| rail && sb.rail.visible);
    let hover = hover.as_ref();
    let mut children: Vec<AnyElement> = Vec::new();

    // places — the deepest place containing the cwd is the active one. No place is active when
    // the cwd is itself pinned (the pinned item takes the highlight) or when a tag view is open.
    let pinned_here = sb.pinned.contains(&cwd);
    let active_place = if pinned_here || fs_model::tag_of(&cwd).is_some() {
        None
    } else {
        sb.places
            .iter()
            .enumerate()
            .filter(|(_, p)| cwd.starts_with(&p.path))
            .max_by_key(|(_, p)| p.path.components().count())
            .map(|(ix, _)| ix)
    };
    children.push(group_header("places", true, rail, cx));
    for (ix, place) in sb.places.iter().enumerate() {
        let spec = ItemSpec {
            key: format!("place-{ix}").into(),
            lead: Lead::Icon(if ix == 0 && place.path == fs_model::home_dir() { Icon::Home } else { place.icon }),
            name: place.name.clone(),
            meta: match place.is_repository {
                true => Some("git".into()),
                false => place.meta.clone().filter(|_| place.path == fs_model::trash_dir()),
            },
            active: active_place == Some(ix),
        };
        let el = item(spec, rail, hover, &t, cx);
        children.push(with_navigation(app, el, Spot::Place, &place.path, cx).into_any_element());
    }

    // devices
    children.push(group_header("devices", false, rail, cx));
    for (ix, m) in sb.mounts.iter().enumerate().filter(|(_, m)| m.shown) {
        let el = if rail {
            let spec = ItemSpec {
                key: format!("device-rail-{ix}").into(),
                lead: Lead::Icon(Icon::Disk),
                name: device_name(m),
                meta: Some(format!("{}/{}", format_size(m.used), format_size(m.total)).into()),
                active: false,
            };
            item(spec, rail, hover, &t, cx)
        } else {
            device(ix, m, &t, cx)
        };
        children.push(with_navigation(app, el, Spot::Drive, &m.mount, cx).into_any_element());
    }

    // pinned — hidden while empty.
    let dragging = cx.has_active_drag();
    let droppable = dragging && app.files.drop.folders().any(|path| !sb.pinned.contains(path));
    if !sb.pinned.is_empty() {
        children.push(pinned_header(app, rail, droppable, &t, cx));
        for (ix, path) in sb.pinned.iter().enumerate() {
            let spec = ItemSpec {
                key: format!("pinned-{ix}").into(),
                lead: Lead::Icon(Icon::Pin),
                name: fs_model::short_name(path).into(),
                meta: None,
                active: *path == cwd,
            };
            let (menu_path, drag_path) = (path.clone(), path.clone());
            let (tip, label) = (SharedString::from(fs_model::display_path(path)), spec.name.clone());
            let accent = t.accent;
            let el = with_navigation(app, item(spec, rail, hover, &t, cx), Spot::Pinned, path, cx)
                .on_mouse_down(
                    MouseButton::Right,
                    cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        crate::overlays::open_context_menu(
                            this,
                            crate::overlays::MenuTarget::Pinned(menu_path.clone()),
                            ev.position,
                            window,
                            cx,
                        );
                    }),
                )
                // Drag a pinned folder onto another pinned item to reorder.
                .on_drag(PinDrag(drag_path), move |_, _, _, cx| cx.new(|_| PinGhost(label.clone())))
                .drag_over::<PinDrag>(move |s, _, _, _| s.bg(ui::alpha(accent, 0.18)))
                .on_drop(cx.listener(move |this, drag: &PinDrag, _, cx| move_pin(this, &drag.0, ix, cx)))
                .when(!rail && !menu_open && !dragging, |el| el.tooltip(move |_, cx| cx.new(|_| PathTip(tip.clone())).into()));
            children.push(el.into_any_element());
        }
    }

    // tags — palette order first, then any other names alphabetically.
    if !sb.tags.is_empty() {
        let mut names: Vec<SharedString> = Vec::new();
        for tag in &sb.tags {
            if !names.contains(&tag.name) {
                names.push(tag.name.clone());
            }
        }
        names.sort_by_key(|n| {
            (TAG_NAMES.iter().position(|p| *p == n.as_ref()).unwrap_or(TAG_NAMES.len()), n.clone())
        });
        children.push(group_header("tags", false, rail, cx));
        for (ix, name) in names.into_iter().enumerate() {
            let count = sb.tags.iter().filter(|tag| tag.name == name).count();
            let location = fs_model::tag_location(&name);
            let spec = ItemSpec {
                key: format!("tag-{ix}").into(),
                lead: Lead::Dot(tag_color(&name, &t)),
                name: name.clone(),
                meta: Some(count.to_string().into()),
                active: fs_model::tag_of(&cwd) == Some(name.as_ref()),
            };
            let target = Target { spot: Spot::Tag, action: DropAction::Tag(name.clone()) };
            let (middle, click) = (location.clone(), location);
            // Click opens the tag view; files dropped on a tag get that tag (they are not moved).
            let el = as_drop_target(app, item(spec, rail, hover, &t, cx), target, cx)
                .on_click(cx.listener(move |this, _, _, cx| this.navigate(click.clone(), cx)))
                .on_mouse_down(
                    MouseButton::Middle,
                    cx.listener(move |this, _, _, cx| this.new_tab(Some(middle.clone()), cx)),
                );
            children.push(el.into_any_element());
        }
    }

    if droppable && sb.pinned.is_empty() {
        children.push(pin_zone(app, rail, &t, cx));
    }

    div()
        .id("sidebar")
        .w(px(if rail { classic::SIDEBAR_RAIL_W } else { classic::SIDEBAR_W }))
        .flex_none()
        .h_full()
        .flex()
        .flex_col()
        .p(px(PADDING))
        .bg(t.surface)
        .border_r_1()
        .border_color(t.line)
        .overflow_y_scroll()
        .children(children)
        .into_any_element()
}
