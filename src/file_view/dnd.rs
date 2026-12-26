//! Drag & drop (SPEC §6): the chip at the pointer, drop targets, spring-open.
//!
//! One rule: with every move of the pointer the topmost target under it is lit, if the drop
//! would do something there, and a release does what the lit target and the chip say. Nothing
//! lit: a release does nothing. Targets [`offer`] themselves; the release is handled once, at the
//! root of the window ([`release`]). Nothing under the pointer moves because of a drag.

use std::{
    cell::RefCell,
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, OnceLock},
    time::Duration,
};

use gpui::{
    Animation, AnimationExt, AnyElement, App, Context, Div, DragMoveEvent, ExternalDragIcon, FontWeight, Hsla, Modifiers,
    MouseMoveEvent, Pixels, Point, Rgba, SharedString, Stateful, Window, div, prelude::*, px,
};
use resvg::{tiny_skia, usvg};

use crate::{
    app::FmApp,
    assets::Assets,
    classic::shadow_overlay,
    fs_model,
    icons::{Icon, icon},
    ops::{self, TransferKind},
    sidebar,
    theme::{Theme, theme},
    ui::{alpha, keycap, tip},
};

/// A drag hovering a folder this long navigates into it.
const SPRING_OPEN_MS: u64 = 600;
/// After that other rows are under the pointer. They are no targets, and the folder that opened
/// stays the one, until the pointer has moved this far: half a row.
const HOLD: f32 = 18.;

/// What is being dragged: the multi-selection, or the single dragged row.
#[derive(Clone)]
pub struct DragPayload {
    pub paths: Arc<Vec<PathBuf>>,
    /// The folders among them.
    pub folders: Arc<HashSet<PathBuf>>,
    pub icon: Icon,
    /// The dragged row's image, if it gets a thumbnail (grid rules: an image of sane size).
    pub image: Option<PathBuf>,
    /// That thumbnail, decoded in the background once the drag starts (see [`load_thumbnail`]);
    /// `None` inside means decoding failed.
    pub thumb: Arc<OnceLock<Option<Thumb>>>,
}

/// A square, cover-cropped thumbnail: `side`×`side` premultiplied RGBA pixels.
pub struct Thumb {
    side: u32,
    rgba: Vec<u8>,
}

/// Side of the drag tile (logical px): a type icon, or the image thumbnail.
const ICON_TILE: f32 = 40.;
const THUMB_TILE: f32 = 64.;

/// Start decoding the dragged image's thumbnail, sized for `scale_factor`. It is only needed
/// once the drag leaves the window, which gives a slow decode a head start; if it is still not
/// ready then, the type icon is used.
pub fn load_thumbnail(payload: &DragPayload, scale_factor: f32, cx: &App) {
    let Some(path) = payload.image.clone() else { return };
    if payload.thumb.get().is_some() {
        return;
    }
    let slot = payload.thumb.clone();
    let side = (THUMB_TILE * scale_factor.ceil().max(1.)) as u32;
    cx.background_executor()
        .spawn(async move {
            let _ = slot.set(decode_thumbnail(&path, side));
        })
        .detach();
}

fn decode_thumbnail(path: &Path, side: u32) -> Option<Thumb> {
    let image = image::ImageReader::open(path).ok()?.with_guessed_format().ok()?.decode().ok()?;
    // Cheap downscale first so the filtered crop-resize below works on a small image.
    let image = image.thumbnail(side * 2, side * 2).resize_to_fill(side, side, image::imageops::FilterType::Triangle);
    let mut rgba = image.into_rgba8().into_raw();
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u16;
        for c in &mut px[..3] {
            *c = ((*c as u16 * a + 127) / 255) as u8;
        }
    }
    Some(Thumb { side, rgba })
}

/// What a release does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DropAction {
    /// Move, copy or link into this folder (see [`kind_for`]).
    Into(PathBuf),
    /// Pin the folders to the sidebar.
    Pin,
    /// Add this tag (its stored name).
    Tag(SharedString),
}

/// Where a target is: one folder can be a row, a place and a pinned folder at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot {
    /// A folder in the list or the grid.
    Row,
    /// The rest of the file area: the folder that is shown.
    Files,
    /// The folder above, in the header.
    Above,
    Place,
    Pinned,
    Drive,
    /// "Pinned" in the sidebar.
    Pins,
    Tag,
}

impl Spot {
    /// Holding a drag here opens the folder. Not in the header: it changes with the folder, and
    /// another one would be under the pointer.
    fn springs_open(self) -> bool {
        matches!(self, Spot::Row | Spot::Place | Spot::Pinned | Spot::Drive)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub spot: Spot,
    pub action: DropAction,
}

impl Target {
    pub fn folder(spot: Spot, path: impl Into<PathBuf>) -> Self {
        Target { spot, action: DropAction::Into(path.into()) }
    }
}

/// The lit target, and those of the dragged paths that it would act on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lit {
    pub target: Target,
    paths: Vec<PathBuf>,
    /// A folder is among `paths`.
    folders: bool,
    /// We may write there. If not it stays dark and takes nothing; the chip says why.
    allowed: bool,
}

/// The lit target, for the chip at the pointer: that is a view of its own.
pub type SharedLit = Rc<RefCell<Option<Lit>>>;

#[derive(Default)]
pub struct DropState {
    /// What is dragged, from the first move on.
    payload: Option<DragPayload>,
    lit: SharedLit,
    /// What was lit before the current move of the pointer.
    before: Option<Target>,
    /// A target has answered to the current move: those behind it are not asked.
    answered: bool,
    /// Where the pointer is.
    at: Point<Pixels>,
    /// Where it was when a folder opened under it.
    held: Option<Point<Pixels>>,
    /// Changes with the lit target; identifies the spring-open timer and its animation.
    pub generation: usize,
}

impl DropState {
    /// No drag, nothing lit.
    pub fn clear(&mut self) {
        self.payload = None;
        self.dim();
    }

    /// Nothing is lit until the pointer moves again.
    pub fn dim(&mut self) {
        *self.lit.borrow_mut() = None;
        self.before = None;
        self.answered = false;
        self.held = None;
        self.generation += 1;
    }

    pub fn shared(&self) -> SharedLit {
        self.lit.clone()
    }

    pub fn is_lit(&self, target: &Target) -> bool {
        self.lit.borrow().as_ref().is_some_and(|lit| lit.allowed && lit.target == *target)
    }

    /// The dragged folders, for "Drop to pin".
    pub fn folders(&self) -> impl Iterator<Item = &PathBuf> {
        self.payload.iter().flat_map(|payload| payload.folders.iter())
    }

    /// The pointer has moved to `at`: the targets under it are asked anew.
    fn moved(&mut self, at: Point<Pixels>) {
        self.at = at;
        if let Some(held) = self.held {
            let off = at - held;
            if f32::from(off.x).abs() < HOLD && f32::from(off.y).abs() < HOLD {
                self.answered = true;
                return;
            }
            self.held = None;
        }
        self.before = self.lit.borrow_mut().take().map(|lit| lit.target);
        self.answered = false;
    }

    /// The answer of the topmost target under the pointer: it lights up if the drop would act on
    /// `paths` there (and may: `allowed`), and stays dark if there are none. True if it is another
    /// target than before.
    fn answer(&mut self, target: Target, paths: Vec<PathBuf>, allowed: bool) -> bool {
        if std::mem::replace(&mut self.answered, true) || paths.is_empty() {
            return false;
        }
        let folders = self.payload.as_ref().is_some_and(|payload| paths.iter().any(|p| payload.folders.contains(p)));
        let changed = self.before.as_ref() != Some(&target);
        *self.lit.borrow_mut() = Some(Lit { target, paths, folders, allowed });
        if changed {
            self.generation += 1;
        }
        changed
    }

    /// The folder `path` has opened with the pointer at `at`. From a row the file area takes over.
    fn opened(&mut self, lit: Lit, path: &Path, at: Point<Pixels>) {
        let spot = if lit.target.spot == Spot::Row { Spot::Files } else { lit.target.spot };
        *self.lit.borrow_mut() = Some(Lit { target: Target::folder(spot, path), ..lit });
        self.held = (spot == Spot::Files).then_some(at);
        self.generation += 1;
    }
}

/// ctrl → copy, alt → link, otherwise move.
pub fn kind_for(modifiers: Modifiers) -> TransferKind {
    if modifiers.control {
        TransferKind::Copy
    } else if modifiers.alt {
        TransferKind::Link
    } else {
        TransferKind::Move
    }
}

/// Those of `sources` that a drop into `dest` would bring there: not what is in it already.
/// Nothing can go into itself or its own descendant (then all stay), and the trash is no plain
/// folder.
fn paths_into(sources: &[PathBuf], dest: &Path) -> Vec<PathBuf> {
    let trash = fs_model::trash_dir();
    let is_trash = trash.parent().is_some_and(|trash| dest.starts_with(trash));
    if is_trash || fs_model::tag_of(dest).is_some() || sources.iter().any(|src| dest.starts_with(src)) {
        return Vec::new();
    }
    sources.iter().filter(|src| src.parent() != Some(dest)).cloned().collect()
}

/// What a release says it does: verb, on what, where to.
fn words(lit: &Lit, kind: TransferKind) -> (&'static str, String, String) {
    let noun = match lit.target.action {
        DropAction::Pin => "folder",
        _ if lit.folders => "item",
        _ => "file",
    };
    let what = describe(&lit.paths, noun);
    match &lit.target.action {
        DropAction::Into(dest) if !lit.allowed => {
            ("", format!("No access to {}", fs_model::short_name(dest)), String::new())
        }
        DropAction::Into(dest) => (kind.noun(), what, format!("\u{a0}to {}", fs_model::short_name(dest))),
        DropAction::Pin => ("Pin", what, String::new()),
        DropAction::Tag(tag) => ("Tag", what, format!("\u{a0}{}", fs_model::tag_label(tag))),
    }
}

fn describe(paths: &[PathBuf], noun: &str) -> String {
    match paths {
        [one] => ops::name_of(one),
        many => ops::plural(many.len() as u64, noun),
    }
}

/// The chip that follows the pointer: `Move  4 files to packages  [Ctrl] copy`, or only what is
/// dragged where a release does nothing.
pub struct DragGhost {
    label: SharedString,
    icon: Icon,
    lit: SharedLit,
    /// Pointer position inside the dragged row; the chip is drawn next to the pointer.
    offset: Point<Pixels>,
}

impl DragGhost {
    pub fn new(payload: &DragPayload, lit: SharedLit, offset: Point<Pixels>) -> Self {
        let noun = if payload.folders.is_empty() { "file" } else { "item" };
        DragGhost { label: describe(&payload.paths, noun).into(), icon: payload.icon, lit, offset }
    }
}

impl DragGhost {
    /// Classic design: what is dragged, a badge that says what a release does, and the keys. Where
    /// one may not put anything the label says so instead.
    fn classic(&self, kind: TransferKind, cx: &App) -> gpui::Div {
        let t = theme(cx);
        let lit = self.lit.borrow();
        let (label, badge): (SharedString, Option<&str>) = match lit.as_ref() {
            Some(lit) if !lit.allowed => (words(lit, kind).1.into(), None),
            Some(Lit { target: Target { action: DropAction::Pin, .. }, .. }) => (self.label.clone(), Some("PIN")),
            Some(Lit { target: Target { action: DropAction::Tag(_), .. }, .. }) => (self.label.clone(), Some("TAG")),
            _ => (self.label.clone(), Some(match kind {
                TransferKind::Copy => "COPY",
                TransferKind::Link => "LINK",
                TransferKind::Move => "MOVE",
            })),
        };
        div().pl(self.offset.x + px(14.)).pt(self.offset.y + px(8.)).child(
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .py(px(6.))
                .px(px(10.))
                .bg(t.surface)
                .border_1()
                .border_color(t.line)
                .shadow(shadow_overlay())
                .font_family(t.font_mono.clone())
                .child(icon(self.icon, 14.).text_color(t.fg))
                .child(div().max_w(px(240.)).truncate().text_size(px(11.5)).text_color(t.fg).child(label))
                .children(badge.map(|badge| {
                    div()
                        .h(px(18.))
                        .px(px(6.))
                        .flex()
                        .items_center()
                        .bg(t.accent)
                        .text_color(t.on_accent)
                        .text_size(px(10.))
                        .font_weight(FontWeight::MEDIUM)
                        .child(badge)
                }))
                .child(div().text_size(px(9.5)).text_color(t.fg_muted).child("CTRL COPY · ALT LINK")),
        )
    }
}

impl Render for DragGhost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let kind = kind_for(window.modifiers());
        if crate::theme::is_classic() {
            return self.classic(kind, cx);
        }
        let lit = self.lit.borrow();
        let words = lit.as_ref().map(|lit| words(lit, kind));
        let moves = kind == TransferKind::Move
            && lit.as_ref().filter(|lit| lit.allowed).is_some_and(|lit| matches!(lit.target.action, DropAction::Into(_)));
        let (verb, what, place) = match words {
            Some((verb, what, place)) => (Some(verb).filter(|verb| !verb.is_empty()), what.into(), place),
            None => (None, self.label.clone(), String::new()),
        };
        div().pl(self.offset.x + px(14.)).pt(self.offset.y + px(8.)).child(
            tip(cx)
                .when_some(verb, |d, verb| d.child(div().font_family(t.font_mono.clone()).child(verb)))
                .child(
                    div()
                        .flex()
                        .child(div().max_w(px(240.)).truncate().child(what))
                        .when(!place.is_empty(), |d| d.child(div().max_w(px(240.)).truncate().child(place))),
                )
                .when(moves, |d| d.child(keycap("Ctrl", cx)).child(div().text_color(t.fg_subtle).child("copy"))),
        )
    }
}

/// `target` is lit, and a drag is going on.
pub fn is_lit(app: &FmApp, target: &Target, cx: &App) -> bool {
    cx.has_active_drag() && app.files.drop.is_lit(target)
}

/// Makes `el` offer `target` to a drag over it. What it looks like when lit is up to the caller
/// (see [`is_lit`] and [`outline`]).
pub fn offers(el: Stateful<Div>, target: Target, cx: &mut Context<FmApp>) -> Stateful<Div> {
    el.on_mouse_move(cx.listener(move |app, _: &MouseMoveEvent, _, cx| offer(app, &target, cx)))
}

/// Every move of a drag comes here first (at the root of the window, before any target).
pub fn drag_move(app: &mut FmApp, ev: &DragMoveEvent<DragPayload>, _: &mut Window, cx: &mut Context<FmApp>) {
    let drop = &mut app.files.drop;
    drop.moved(ev.event.position);
    if drop.payload.is_none() {
        drop.payload = Some(ev.drag(cx).clone());
    }
    cx.notify();
}

/// The pointer is over `target`. The topmost one under it is asked first.
fn offer(app: &mut FmApp, target: &Target, cx: &mut Context<FmApp>) {
    let Some(payload) = app.files.drop.payload.clone().filter(|_| cx.has_active_drag()) else { return };
    let paths = match &target.action {
        DropAction::Into(dest) => paths_into(&payload.paths, dest),
        DropAction::Pin => {
            let pinnable = |path: &&PathBuf| payload.folders.contains(*path) && !sidebar::is_pinned(app, path);
            payload.paths.iter().filter(pinnable).cloned().collect()
        }
        DropAction::Tag(tag) => {
            payload.paths.iter().filter(|path| !sidebar::tags_for(app, path).contains(tag)).cloned().collect()
        }
    };
    let allowed = match &target.action {
        DropAction::Into(dest) => paths.is_empty() || fs_model::can_write(dest),
        _ => true,
    };
    if !app.files.drop.answer(target.clone(), paths, allowed) {
        return;
    }
    if let DropAction::Into(path) = &target.action
        && target.spot.springs_open()
        && app.cwd() != path
        // One may pass through a folder that takes nothing itself.
        && (allowed || fs_model::can_enter(path))
    {
        let (generation, path) = (app.files.drop.generation, path.clone());
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(SPRING_OPEN_MS)).await;
            this.update(cx, |app, cx| {
                if app.files.drop.generation == generation && cx.has_active_drag() {
                    spring_open(app, path, cx);
                }
            })
            .ok();
        })
        .detach();
    }
    cx.notify();
}

/// Go into the folder the drag is held over. It stays the target.
fn spring_open(app: &mut FmApp, path: PathBuf, cx: &mut Context<FmApp>) {
    let Some(lit) = app.files.drop.lit.borrow().clone() else { return };
    let at = app.files.drop.at;
    app.navigate(path.clone(), cx);
    app.files.drop.opened(lit, &path, at);
}

/// The button was released: do what is lit, or nothing.
pub fn release(app: &mut FmApp, _: &DragPayload, window: &mut Window, cx: &mut Context<FmApp>) {
    let lit = app.files.drop.lit.borrow_mut().take();
    app.files.drop.clear();
    cx.notify();
    let Some(Lit { target, paths, .. }) = lit.filter(|lit| lit.allowed) else { return };
    match target.action {
        DropAction::Into(dest) => ops::start_transfer(app, paths, dest, kind_for(window.modifiers()), cx),
        DropAction::Pin => sidebar::pin_all(app, &paths, cx),
        DropAction::Tag(tag) => paths.iter().for_each(|path| sidebar::add_tag(app, path, &tag, cx)),
    }
}

/// A drag that reaches the window edge leaves the app: it is handed to the compositor as a
/// file drag (`text/uri-list`), so it can be dropped into a browser, chat, editor, terminal….
/// The edge itself counts, for windows that sit against a screen edge.
pub fn drag_move_window(app: &mut FmApp, ev: &DragMoveEvent<DragPayload>, window: &mut Window, cx: &mut Context<FmApp>) {
    let pos = ev.event.position;
    let size = window.viewport_size();
    let at_edge =
        pos.x <= px(0.) || pos.y <= px(0.) || pos.x >= size.width - px(1.) || pos.y >= size.height - px(1.);
    if !at_edge {
        return;
    }
    let payload = ev.drag(cx).clone();
    let icon = external_drag_icon(&payload, theme(cx), window.scale_factor());
    if !window.start_external_drag(&payload.paths, icon) {
        return; // not on Wayland, or no data device: the drag simply stays in the window
    }
    // From here the compositor owns the gesture; the button release goes to the drop target.
    cx.stop_active_drag(window);
    app.files.drop.clear();
    app.files.marquee.press_on_handle = false;
    cx.notify();
}

/// The picture the compositor shows under the pointer once a drag has left the window: the
/// dragged file's type icon (or image thumbnail) on a small tile; for several files a second
/// tile peeks out behind it and an accent badge carries the count. Drawn here because the
/// window no longer paints anything for this drag.
fn external_drag_icon(payload: &DragPayload, t: &Theme, scale_factor: f32) -> Option<ExternalDragIcon> {
    const GAP: f32 = 6.; // between the pointer and the tile
    const GLYPH: f32 = 22.;
    const STACK: f32 = 5.; // offset of the tile behind, for several files

    let count = payload.paths.len();
    let many = count > 1;
    let scale = scale_factor.ceil().max(1.) as u32;
    let s = scale as f32;
    let thumb = payload.thumb.get().and_then(Option::as_ref);
    let thumb = thumb.and_then(|thumb| {
        let pixmap = tiny_skia::IntSize::from_wh(thumb.side, thumb.side)
            .and_then(|size| tiny_skia::Pixmap::from_vec(thumb.rgba.clone(), size))?;
        Some(pixmap)
    });
    let tile_size = if thumb.is_some() { THUMB_TILE } else { ICON_TILE };
    let tile_px = tile_size * s;
    let badge = many.then(|| CountBadge::new(count));
    // The badge sits on the top-right corner of the stack, half outside it.
    let stack_right = GAP + tile_size + if many { STACK } else { 0. };
    let badge_x = badge.as_ref().map(|b| stack_right + b.overhang - b.width);
    let width = badge_x.zip(badge.as_ref()).map_or(stack_right, |(x, b)| (x + b.width).max(stack_right)) + 1.;
    let height = GAP + tile_size + if many { STACK } else { 0. } + 1.;
    // Whole logical pixels, so the buffer is a multiple of its scale.
    let (width, height) = (width.ceil() as u32 * scale, height.ceil() as u32 * scale);
    let mut pixmap = tiny_skia::Pixmap::new(width, height)?;

    let (fill, border) = (solid(t.surface)?, solid(t.line)?);
    let mut tile = |x: f32, y: f32, picture: Option<&tiny_skia::Pixmap>| -> Option<()> {
        let rect = tiny_skia::Rect::from_xywh(x * s, y * s, tile_px, tile_px)?;
        pixmap.fill_rect(rect, &fill, tiny_skia::Transform::identity(), None);
        if let Some(picture) = picture {
            let k = tile_px / picture.width() as f32;
            let transform = tiny_skia::Transform::from_scale(k, k).post_translate(x * s, y * s);
            let paint = tiny_skia::PixmapPaint { quality: tiny_skia::FilterQuality::Bilinear, ..Default::default() };
            pixmap.draw_pixmap(0, 0, picture.as_ref(), &paint, transform, None);
        }
        let outline = tiny_skia::PathBuilder::from_rect(rect.inset(s / 2., s / 2.)?);
        let stroke = tiny_skia::Stroke { width: s, ..Default::default() };
        pixmap.stroke_path(&outline, &border, &stroke, tiny_skia::Transform::identity(), None);
        Some(())
    };
    let (x, y) = (GAP, GAP + if many { STACK } else { 0. });
    if many {
        tile(GAP + STACK, GAP, None)?;
    }
    tile(x, y, thumb.as_ref())?;

    if thumb.is_none() {
        // The icon SVGs are black strokes that gpui tints; recolour them by hand here.
        let svg = Assets::get(payload.icon.path())?;
        let svg = String::from_utf8_lossy(&svg.data).replace("stroke=\"#000\"", &format!("stroke=\"{}\"", hex(t.fg)));
        let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).ok()?;
        let k = GLYPH * s / tree.size().width().max(tree.size().height());
        let inset = (tile_size - GLYPH) / 2.;
        let transform = tiny_skia::Transform::from_scale(k, k).post_translate((x + inset) * s, (y + inset) * s);
        resvg::render(&tree, transform, &mut pixmap.as_mut());
    }
    if let (Some(badge), Some(bx)) = (badge, badge_x) {
        badge.draw(&mut pixmap, bx, 0., s, t)?;
    }
    Some(to_drag_icon(pixmap, scale))
}

fn solid(color: Hsla) -> Option<tiny_skia::Paint<'static>> {
    let c = Rgba::from(color);
    let mut paint = tiny_skia::Paint::default();
    paint.set_color(tiny_skia::Color::from_rgba(c.r, c.g, c.b, c.a)?);
    paint.anti_alias = true;
    Some(paint)
}

fn hex(color: Hsla) -> String {
    let c = Rgba::from(color);
    let byte = |v: f32| (v.clamp(0., 1.) * 255.).round() as u8;
    format!("#{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b))
}

/// The number of dragged files on an accent chip .
/// resvg is built without text support, so the digits are drawn as stroked paths.
struct CountBadge {
    text: String,
    /// Logical size.
    width: f32,
    /// How far the badge reaches past the stack's right edge.
    overhang: f32,
}

impl CountBadge {
    const HEIGHT: f32 = 16.;
    const PAD: f32 = 5.;
    /// Glyph box in logical px (the paths below use a 6×10 grid).
    const GLYPH_H: f32 = 8.;
    const GLYPH_W: f32 = 6. * Self::GLYPH_H / 10.;
    const TRACK: f32 = 1.6;

    fn new(count: usize) -> Self {
        let text = if count > 999 { "999+".to_string() } else { count.to_string() };
        let n = text.chars().count() as f32;
        let width = (Self::PAD * 2. + n * Self::GLYPH_W + (n - 1.) * Self::TRACK).max(Self::HEIGHT);
        CountBadge { text, width, overhang: 6. }
    }

    fn draw(&self, pixmap: &mut tiny_skia::Pixmap, x: f32, y: f32, s: f32, t: &Theme) -> Option<()> {
        let rect = tiny_skia::Rect::from_xywh(x * s, y * s, self.width * s, Self::HEIGHT * s)?;
        pixmap.fill_rect(rect, &solid(t.accent)?, tiny_skia::Transform::identity(), None);

        let k = Self::GLYPH_H / 10.;
        let n = self.text.chars().count() as f32;
        let run = n * Self::GLYPH_W + (n - 1.) * Self::TRACK;
        let (mut gx, gy) = (x + (self.width - run) / 2., y + (Self::HEIGHT - Self::GLYPH_H) / 2.);
        let mut paths = String::new();
        for ch in self.text.chars() {
            paths.push_str(&format!(r#"<path transform="translate({gx} {gy}) scale({k})" d="{}"/>"#, digit_path(ch)));
            gx += Self::GLYPH_W + Self::TRACK;
        }
        let (w, h) = (pixmap.width() as f32 / s, pixmap.height() as f32 / s);
        let svg = format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}"><g fill="none" stroke="{}" stroke-width="{}" stroke-linecap="round" stroke-linejoin="round">{paths}</g></svg>"#,
            hex(t.on_accent),
            1.5 / k,
        );
        let tree = usvg::Tree::from_str(&svg, &usvg::Options::default()).ok()?;
        resvg::render(&tree, tiny_skia::Transform::from_scale(s, s), &mut pixmap.as_mut());
        Some(())
    }
}

/// A stroke drawing of `ch` (a digit or `+`) on a 6×10 grid, y down.
fn digit_path(ch: char) -> &'static str {
    match ch {
        '0' => "M3 0Q0 0 0 5Q0 10 3 10Q6 10 6 5Q6 0 3 0Z",
        '1' => "M1 2L3.5 0V10M1 10H6",
        '2' => "M0.2 2.4Q0.8 0 3 0Q6 0 6 2.8Q6 4.6 0 10H6",
        '3' => "M0.4 0H5.6L2.6 4Q6 4 6 7Q6 10 3 10Q0.8 10 0 8.4",
        '4' => "M4.4 10V0L0 7H6",
        '5' => "M5.6 0H0.8L0.4 4.6Q1.4 4 3 4Q6 4 6 7Q6 10 3 10Q0.8 10 0 8.4",
        '6' => "M5.2 0.6Q4.4 0 3 0Q0 0 0 6Q0 10 3 10Q6 10 6 7Q6 4.4 3 4.4Q0.6 4.4 0 6.4",
        '7' => "M0 0H6L2 10",
        '8' => "M3 4.4Q0.6 4.4 0.6 2.2Q0.6 0 3 0Q5.4 0 5.4 2.2Q5.4 4.4 3 4.4Q0 4.4 0 7.2Q0 10 3 10Q6 10 6 7.2Q6 4.4 3 4.4Z",
        '9' => "M0.8 9.4Q1.6 10 3 10Q6 10 6 4Q6 0 3 0Q0 0 0 3Q0 5.6 3 5.6Q5.4 5.6 6 3.6",
        _ => "M3 2V8M0 5H6",
    }
}

fn to_drag_icon(pixmap: tiny_skia::Pixmap, scale: u32) -> ExternalDragIcon {
    let (width, height) = (pixmap.width(), pixmap.height());
    // tiny-skia is premultiplied RGBA; wl_shm ARGB8888 is premultiplied BGRA in memory.
    let mut bgra = pixmap.take();
    for px in bgra.chunks_exact_mut(4) {
        px.swap(0, 2);
    }
    ExternalDragIcon { width, height, scale, bgra }
}

/// Lit rim of a drop target, `radius` its corners. If a drag held there opens the folder, a faint
/// light swells in just before.
pub fn outline(t: &Theme, spot: Spot, generation: usize, radius: Pixels) -> AnyElement {
    if crate::theme::is_classic() {
        return classic_outline(t, spot, generation, 0., 0.);
    }
    let light = t.fg_strong;
    let rim = div()
        .absolute()
        .inset_0()
        .rounded(radius)
        .border_1()
        .border_color(alpha(light, 0.35))
        .child(div().absolute().top(px(-1.)).left(radius * 0.7).right(radius * 0.7).h(px(1.)).bg(light));
    if !spot.springs_open() {
        return rim.into_any_element();
    }
    rim.with_animation(
        ("spring-open", generation),
        Animation::new(Duration::from_millis(SPRING_OPEN_MS)),
        move |el, delta| {
            let swell = ((delta - 0.5) / 0.4).clamp(0., 1.);
            el.bg(alpha(light, 0.1 * swell * swell * (3. - 2. * swell)))
        },
    )
    .into_any_element()
}

/// Classic design: a dashed accent line, `inset` px outside of the element (`left_inset` at its
/// left, where rows have a border).
pub fn classic_outline(t: &Theme, spot: Spot, generation: usize, left_inset: f32, inset: f32) -> AnyElement {
    let accent = t.accent;
    let rim = div()
        .absolute()
        .left(px(-left_inset))
        .top(px(-inset))
        .right(px(-inset))
        .bottom(px(-inset))
        .border_1()
        .border_dashed()
        .border_color(accent);
    if !spot.springs_open() {
        return rim.into_any_element();
    }
    rim.with_animation(
        ("spring-open", generation),
        Animation::new(Duration::from_millis(SPRING_OPEN_MS)),
        move |el, delta| {
            let swell = ((delta - 0.5) / 0.4).clamp(0., 1.);
            el.bg(alpha(accent, 0.18 * swell * swell * (3. - 2. * swell)))
        },
    )
    .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeName;

    fn payload(n: usize, image: bool) -> DragPayload {
        let paths = (0..n).map(|i| PathBuf::from(format!("/tmp/f{i}.txt"))).collect();
        let thumb = Arc::new(OnceLock::new());
        if image {
            let _ = thumb.set(Some(Thumb { side: 64, rgba: vec![255; 64 * 64 * 4] }));
        }
        DragPayload { paths: Arc::new(paths), folders: Arc::default(), icon: Icon::File, image: None, thumb }
    }

    #[test]
    fn drag_icon_for_one_and_many() {
        let t = Theme::get(ThemeName::Ash);
        for (n, image) in [(1, false), (1, true), (3, false), (3, true), (12, false), (1500, true)] {
            for scale in [1., 1.25, 2.] {
                let icon = external_drag_icon(&payload(n, image), &t, scale);
                let icon = icon.unwrap_or_else(|| panic!("no icon for {n} files, image {image}, scale {scale}"));
                assert_eq!(icon.width % icon.scale, 0);
                assert_eq!(icon.height % icon.scale, 0);
                assert_eq!(icon.bgra.len(), (icon.width * icon.height * 4) as usize);
            }
        }
    }

    fn at(x: f32, y: f32) -> Point<Pixels> {
        gpui::point(px(x), px(y))
    }

    fn paths(list: &[&str]) -> Vec<PathBuf> {
        list.iter().map(PathBuf::from).collect()
    }

    /// The pointer moves; `under` are the targets below it, topmost first.
    fn hover(drop: &mut DropState, x: f32, y: f32, under: &[(&Target, &[&str])]) {
        drop.moved(at(x, y));
        for (target, list) in under {
            drop.answer((*target).clone(), paths(list), true);
        }
    }

    #[test]
    fn a_drop_acts_on_what_is_lit() {
        let mut drop = DropState { payload: Some(payload(2, false)), ..Default::default() };
        let row = Target::folder(Spot::Row, "/a/docs");
        let files = Target::folder(Spot::Files, "/a");
        let teal = Target { spot: Spot::Tag, action: DropAction::Tag("green".into()) };
        // The topmost target answers for all, also when it has nothing to do.
        hover(&mut drop, 10., 10., &[(&row, &["/f"]), (&files, &["/f"])]);
        assert!(drop.is_lit(&row) && !drop.is_lit(&files));
        hover(&mut drop, 10., 40., &[(&row, &[]), (&files, &["/f"])]);
        assert!(drop.lit.borrow().is_none());
        hover(&mut drop, 10., 80., &[(&files, &["/f"])]);
        assert!(drop.is_lit(&files));
        hover(&mut drop, 10., 90., &[(&teal, &["/f"])]);
        assert!(drop.is_lit(&teal));
        // Beside every target.
        hover(&mut drop, 10., 99., &[]);
        assert!(drop.lit.borrow().is_none());
    }

    #[test]
    fn a_closed_folder_does_not_light() {
        let mut drop = DropState::default();
        let ro = Target::folder(Spot::Row, "/a/ro");
        drop.moved(at(1., 1.));
        assert!(drop.answer(ro.clone(), paths(&["/f"]), false));
        assert!(!drop.is_lit(&ro));
        let lit = drop.lit.borrow().clone().unwrap();
        assert_eq!(words(&lit, TransferKind::Move).1, "No access to ro");
        // Nor does what is behind it.
        assert!(!drop.answer(Target::folder(Spot::Files, "/a"), paths(&["/f"]), true));
        assert!(!drop.is_lit(&Target::folder(Spot::Files, "/a")));
    }

    #[test]
    fn one_folder_in_two_spots_is_two_targets() {
        let mut drop = DropState::default();
        let (place, above) = (Target::folder(Spot::Place, "/home/me"), Target::folder(Spot::Above, "/home/me"));
        hover(&mut drop, 0., 0., &[(&above, &["/f"])]);
        assert!(drop.is_lit(&above) && !drop.is_lit(&place));
        // The same target keeps its timer, another one starts a new one.
        let generation = drop.generation;
        hover(&mut drop, 1., 0., &[(&above, &["/f"])]);
        assert_eq!(drop.generation, generation);
        hover(&mut drop, 9., 0., &[(&place, &["/f"])]);
        assert_ne!(drop.generation, generation);
        // What the header shows changes with the folder, so it never opens one.
        assert!(!Spot::Above.springs_open() && Spot::Row.springs_open());
    }

    #[test]
    fn an_opened_folder_stays_the_target() {
        let mut drop = DropState::default();
        let (row, inner) = (Target::folder(Spot::Row, "/a/docs"), Target::folder(Spot::Row, "/a/docs/notes"));
        hover(&mut drop, 50., 100., &[(&row, &["/f"])]);
        let lit = drop.lit.borrow().clone().unwrap();
        drop.dim(); // navigating does that
        drop.opened(lit, Path::new("/a/docs"), at(50., 100.));
        let docs = Target::folder(Spot::Files, "/a/docs");
        assert!(drop.is_lit(&docs));
        // A hand that shakes does not hit the row that is under the pointer now.
        hover(&mut drop, 55., 110., &[(&inner, &["/f"])]);
        assert!(drop.is_lit(&docs));
        hover(&mut drop, 55., 130., &[(&inner, &["/f"])]);
        assert!(drop.is_lit(&inner));
    }

    #[test]
    fn what_a_folder_takes() {
        let list = paths(&["/a/x", "/a/dir", "/b/y"]);
        assert_eq!(paths_into(&list, Path::new("/b")), paths(&["/a/x", "/a/dir"]));
        assert_eq!(paths_into(&list, Path::new("/a")), paths(&["/b/y"]));
        assert!(paths_into(&list, Path::new("/a/dir")).is_empty());
        assert!(paths_into(&list, Path::new("/a/dir/deep")).is_empty());
        assert!(paths_into(&list[..2], Path::new("/a")).is_empty());
        assert!(paths_into(&list, &fs_model::trash_dir()).is_empty());
        assert!(paths_into(&list, &fs_model::tag_location("red")).is_empty());
    }

    #[test]
    fn the_chip_says_what_a_release_does() {
        let say = |action: DropAction, list: &[&str], folders, kind| {
            let lit = Lit { target: Target { spot: Spot::Row, action }, paths: paths(list), folders, allowed: true };
            let (verb, what, place) = words(&lit, kind);
            format!("{verb} {what}{place}").replace('\u{a0}', " ")
        };
        let into = || DropAction::Into("/a/packages".into());
        let four = ["/1", "/2", "/3", "/4"];
        assert_eq!(say(into(), &four, false, TransferKind::Move), "Move 4 files to packages");
        assert_eq!(say(into(), &four, true, TransferKind::Copy), "Copy 4 items to packages");
        assert_eq!(say(DropAction::Pin, &["/a/hosts"], true, TransferKind::Move), "Pin hosts");
        assert_eq!(say(DropAction::Pin, &["/a", "/b"], true, TransferKind::Copy), "Pin 2 folders");
        assert_eq!(say(DropAction::Tag("green".into()), &four[..2], false, TransferKind::Copy), "Tag 2 files Teal");
    }
}
