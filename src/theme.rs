//! Design tokens as a GPUI global: the two themes, sizes, motion. The design is a property of the
//! theme: `lumen` is drawn as Lumen, `ash` as the application looked before it (`classic.rs`); the
//! sizes and motion here are Lumen's. Never hard-code hex in views:
//! read `theme(cx)` (or `cx.global::<Theme>()`) and use its fields.

use std::sync::{
    OnceLock,
    atomic::{AtomicBool, Ordering},
};

use gpui::{App, Global, Hsla, Pixels, SharedString, px, rgb};

// ── layout constants ──────────────────────────────────────────────────────────
pub const TABS_H: f32 = 32.;
/// The least height of the header; with a title it is 88.
pub const TOOLBAR_H: f32 = 84.;
pub const LIST_HEADER_H: f32 = 26.;
pub const ROW_H: f32 = 36.;
pub const FOOTER_H: f32 = 36.;
/// At this window width and below the side columns get narrower.
pub const BREAK_MID: f32 = 1100.;
/// At this window width and below the sidebar is hidden.
pub const BREAK_SIDEBAR: f32 = 860.;
/// At this window width and below only the list is left (no details pane, no footer keys).
pub const BREAK_LIST: f32 = 640.;

/// Widths of the side columns (hairline included) for a window; `None` = not shown.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Columns {
    pub sidebar: Option<f32>,
    pub pane: Option<f32>,
}

/// The column layout of a window `width` px wide. `picking`: the window is a file chooser.
pub fn columns(width: f32, picking: bool) -> Columns {
    let mid = width <= BREAK_MID;
    Columns {
        sidebar: (width > BREAK_SIDEBAR).then_some(if mid && !picking { 184. } else { 208. }),
        pane: (width > BREAK_LIST).then_some(if mid || picking { 300. } else { 348. }),
    }
}

// ── type sizes ────────────────────────────────────────────────────────────────
/// Page titles (line height 31), weight 500.
pub const TEXT_TITLE: f32 = 26.;
/// Card and pane headings (line height 23), weight 500.
pub const TEXT_HEADING: f32 = 18.;
/// Body text: rows, buttons (line height 21).
pub const TEXT_BASE: f32 = 14.;
/// Secondary text: notes, dates, menus, the footer (line height 19).
pub const TEXT_SMALL: f32 = 13.;

// ── motion, milliseconds ──────────────────────────────────────────────────────
/// Press feedback.
pub const DUR_INSTANT: u64 = 120;
/// Hover, popups, small fades.
pub const DUR_FAST: u64 = 180;
pub const DUR_BASE: u64 = 280;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ThemeName {
    Ash,
    Lumen,
}

impl ThemeName {
    pub const ALL: [ThemeName; 2] = [Self::Ash, Self::Lumen];

    pub fn label(self) -> &'static str {
        match self {
            Self::Ash => "ash",
            Self::Lumen => "lumen",
        }
    }

    pub fn next(self) -> Self {
        let ix = Self::ALL.iter().position(|t| *t == self).unwrap_or(0);
        Self::ALL[(ix + 1) % Self::ALL.len()]
    }

    pub fn from_label(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|t| t.label() == s)
    }
}

#[derive(Clone)]
pub struct Theme {
    pub name: ThemeName,
    /// The window, and fields on a card.
    pub bg: Hsla,
    /// Hovered rows, popups, cards.
    pub surface: Hsla,
    /// The row under the cursor, hovered buttons.
    pub surface_2: Hsla,
    /// Hairlines between regions; also the fill of selected rows and pressed buttons.
    pub line: Hsla,
    /// Borders of controls and popups, the track of a [`crate::ui::share_line`].
    pub frame: Hsla,
    /// Border of a hovered button or focused field, underline of a link.
    pub line_strong: Hsla,
    /// Titles, the current item.
    pub fg_strong: Hsla,
    pub fg: Hsla,
    /// Icons, sidebar items, explanations.
    pub fg_muted: Hsla,
    /// Labels, sizes, dates, the footer.
    pub fg_subtle: Hsla,
    /// Light: the primary button, the tick on the current row, the filled part of a line.
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub on_accent: Hsla,
    pub ok: Hsla,
    pub warn: Hsla,
    pub err: Hsla,
    pub info: Hsla,
    /// Violet, blue, teal, amber, coral. Only for tags, git marks, shares of a whole and the
    /// loading line; never for states, buttons or text.
    pub spectrum: [Hsla; 5],
    pub syn_keyword: Hsla,
    pub syn_string: Hsla,
    pub syn_number: Hsla,
    pub syn_comment: Hsla,
    pub font_sans: SharedString,
    pub font_mono: SharedString,
    pub corners: Corners,
    /// Which drawings of the icons go with it, see [`crate::icons::use_set`].
    pub icon_set: usize,
}

/// Corner radii by what the corner belongs to. The numbers are in [`Corners::strict`].
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Corners {
    /// Dialogs and cards that float over the window.
    pub panel: Pixels,
    /// Menus, the toast, the completions under the path field.
    pub menu: Pixels,
    /// Buttons, fields, blocks inside a card.
    pub control: Pixels,
    /// Rows, tiles, icon buttons, small buttons, tooltips.
    pub row: Pixels,
    /// The frame of a picture or of what stands in for it.
    pub picture: Pixels,
    /// The field a name is edited in.
    pub rename: Pixels,
    /// Keycaps.
    pub key: Pixels,
    /// Pictures in the grid.
    pub thumb: Pixels,
    /// A box that is ticked or not.
    pub tick_box: Pixels,
    /// Shares of a whole: the outer ends of the bar, and the ends between two shares.
    pub share_end: Pixels,
    pub share: Pixels,
}

impl Corners {
    fn square() -> Self {
        let zero = px(0.);
        Corners {
            panel: zero,
            menu: zero,
            control: zero,
            row: zero,
            picture: zero,
            rename: zero,
            key: zero,
            thumb: zero,
            tick_box: zero,
            share_end: zero,
            share: zero,
        }
    }

    /// Corners of the Lumen design: 0 as first designed, 1 tighter, 2 strict.
    /// Points of light (tag dots, the dots of "Where did the space go?") are round in all three.
    fn strict(level: usize) -> Self {
        let by = |radii: [f32; 3]| px(radii[level.min(2)]);
        Corners {
            panel: by([14., 8., 4.]),
            menu: by([10., 8., 4.]),
            control: by([10., 6., 2.]),
            row: by([8., 4., 2.]),
            picture: by([8., 4., 2.]),
            rename: by([5., 4., 2.]),
            key: by([5., 3., 0.]),
            thumb: by([4., 3., 0.]),
            tick_box: by([4., 2., 0.]),
            share_end: by([3., 1., 0.]),
            share: by([1., 1., 0.]),
        }
    }
}

/// How strict the corners and icons of the Lumen design are: `ASHD_STRICT=0|1|2`, read once.
/// Unset (or not a number) is 2.
fn strict_level() -> usize {
    static LEVEL: OnceLock<usize> = OnceLock::new();
    *LEVEL.get_or_init(|| level_from(std::env::var("ASHD_STRICT").ok().as_deref()))
}

fn level_from(value: Option<&str>) -> usize {
    value.and_then(|v| v.trim().parse().ok()).unwrap_or(2).min(2)
}

impl Global for Theme {}

/// Shorthand for `cx.global::<Theme>()`. Clone it (`theme(cx).clone()`) when you
/// also need `cx` mutably afterwards.
pub fn theme(cx: &App) -> &Theme {
    cx.global::<Theme>()
}

/// The theme in use is drawn in the classic design. A static next to the global, because much of
/// what depends on it has no context at hand.
static CLASSIC: AtomicBool = AtomicBool::new(false);

pub fn is_classic() -> bool {
    CLASSIC.load(Ordering::Relaxed)
}

fn c(hex: u32) -> Hsla {
    rgb(hex).into()
}

impl Theme {
    /// Stricter corners and icons (`ASHD_STRICT`) are for Lumen only: Ash is square anyway and has
    /// the icons it always had.
    pub fn get(name: ThemeName) -> Self {
        let base = Theme {
            name,
            bg: c(0x0A0A0A),
            surface: c(0x111111),
            surface_2: c(0x161616),
            line: c(0x222222),
            frame: c(0x2E2E2E),
            line_strong: c(0x5A5A5A),
            fg_strong: c(0xFFFFFF),
            fg: c(0xEDEDED),
            fg_muted: c(0xA1A1A1),
            fg_subtle: c(0x808080),
            accent: c(0xFFFFFF),
            accent_hover: c(0xEDEDED),
            on_accent: c(0x0A0A0A),
            ok: c(0x4FD1B5),
            warn: c(0xF2C14E),
            err: c(0xFF6B5B),
            info: c(0x5B9DFF),
            spectrum: [0x9B87F5, 0x5B9DFF, 0x4FD1B5, 0xF2C14E, 0xFF6B5B].map(c),
            syn_keyword: c(0xFFFFFF),
            syn_string: c(0xA1A1A1),
            syn_number: c(0xA1A1A1),
            syn_comment: c(0x808080),
            font_sans: "Geist".into(),
            font_mono: "Geist Mono".into(),
            corners: Corners::strict(strict_level()),
            icon_set: strict_level(),
        };
        match name {
            ThemeName::Lumen => base,
            ThemeName::Ash => Theme {
                bg: c(0x111110),
                surface: c(0x161615),
                surface_2: c(0x1B1B19),
                line: c(0x2A2A27),
                frame: c(0x2A2A27),
                line_strong: c(0x5C5952),
                fg_strong: c(0xDAD7CF),
                fg: c(0xDAD7CF),
                fg_muted: c(0x96938B),
                // There were two tones of text, not three.
                fg_subtle: c(0x96938B),
                accent: c(0xE0A458),
                accent_hover: c(0xCF9650),
                on_accent: c(0x161615),
                ok: c(0x9DBF86),
                warn: c(0xE6C25A),
                err: c(0xE07A62),
                info: c(0x8DB0D6),
                spectrum: [0xE0A458, 0x8DB0D6, 0x9DBF86, 0xE6C25A, 0xE07A62].map(c),
                syn_keyword: c(0xE0A458),
                syn_string: c(0xC2BEB4),
                syn_number: c(0xDAD7CF),
                syn_comment: c(0x8A877F),
                font_sans: "Inter".into(),
                font_mono: "JetBrains Mono".into(),
                corners: Corners::square(),
                icon_set: crate::icons::CLASSIC,
                ..base
            },
        }
    }

    /// The theme with its font families swapped for ones that are actually installed
    /// (e.g. `JetBrains Mono` → `JetBrainsMono Nerd Font`). Use this, not `get`, at runtime.
    pub fn resolved(name: ThemeName, cx: &App) -> Self {
        let mut theme = Self::get(name);
        let installed = cx.text_system().all_font_names();
        let pick = |wanted: &SharedString, fallbacks: &[&str]| -> SharedString {
            let has = |n: &str| installed.iter().any(|f| f.eq_ignore_ascii_case(n));
            let squashed = wanted.replace(' ', "");
            std::iter::once(wanted.to_string())
                .chain([format!("{squashed} Nerd Font"), format!("{squashed} NF"), squashed.clone()])
                .chain(fallbacks.iter().map(|s| s.to_string()))
                .find(|n| has(n))
                .map(SharedString::from)
                .unwrap_or_else(|| wanted.clone())
        };
        theme.font_mono = pick(
            &theme.font_mono,
            &["JetBrains Mono", "JetBrainsMono Nerd Font", "Geist Mono", "IBM Plex Mono", "DejaVu Sans Mono", "Noto Sans Mono", "Liberation Mono"],
        );
        theme.font_sans = pick(
            &theme.font_sans,
            &["Inter", "Inter Variable", "Geist", "IBM Plex Sans", "Noto Sans", "DejaVu Sans", "Liberation Sans", "Cantarell"],
        );
        theme
    }

    /// Makes `name` the theme of the application.
    pub fn apply(name: ThemeName, cx: &mut App) {
        let theme = Self::resolved(name, cx);
        crate::icons::use_set(theme.icon_set);
        CLASSIC.store(name == ThemeName::Ash, Ordering::Relaxed);
        cx.set_global(theme);
    }

    /// The veil between the window and a dialog.
    pub fn scrim(&self) -> Hsla {
        match self.name {
            ThemeName::Lumen => Hsla { a: 0.66, ..self.bg },
            ThemeName::Ash => gpui::hsla(0., 0., 0., 0.55),
        }
    }
}

/// Hover and other small changes: cubic-bezier(.22,1,.36,1)
pub fn ease_standard(t: f32) -> f32 {
    cubic_bezier(0.22, 1.0, 0.36, 1.0, t)
}
/// Things that appear: cubic-bezier(.16,1,.3,1)
pub fn ease_enter(t: f32) -> f32 {
    cubic_bezier(0.16, 1.0, 0.3, 1.0, t)
}
/// Things that leave: cubic-bezier(.5,1,.89,1)
pub fn ease_exit(t: f32) -> f32 {
    cubic_bezier(0.5, 1.0, 0.89, 1.0, t)
}

/// CSS-style cubic-bezier easing: solve x(s)=t, return y(s).
pub fn cubic_bezier(x1: f32, y1: f32, x2: f32, y2: f32, t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    let bez = |a: f32, b: f32, s: f32| {
        let inv = 1. - s;
        3. * inv * inv * s * a + 3. * inv * s * s * b + s * s * s
    };
    let (mut lo, mut hi) = (0f32, 1f32);
    let mut s = t;
    for _ in 0..24 {
        let x = bez(x1, x2, s);
        if (x - t).abs() < 1e-4 {
            break;
        }
        if x < t {
            lo = s;
        } else {
            hi = s;
        }
        s = (lo + hi) / 2.;
    }
    bez(y1, y2, s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_lumen_and_ash() {
        assert_eq!(ThemeName::from_label("lumen"), Some(ThemeName::Lumen));
        assert_eq!(ThemeName::from_label("ash"), Some(ThemeName::Ash));
        assert_eq!(ThemeName::from_label("moss"), None);
        assert_eq!(ThemeName::Ash.next(), ThemeName::Lumen);
        assert_eq!(ThemeName::Lumen.next(), ThemeName::Ash);
    }

    #[test]
    fn strict_is_the_default_and_only_for_lumen() {
        assert_eq!(level_from(None), 2);
        assert_eq!(level_from(Some("0")), 0);
        assert_eq!(level_from(Some("1")), 1);
        assert_eq!(level_from(Some("7")), 2);
        assert_eq!(level_from(Some("soft")), 2);
        let ash = Theme::get(ThemeName::Ash);
        assert_eq!((ash.corners, ash.icon_set), (Corners::square(), crate::icons::CLASSIC));
        let radii = |level| {
            let c = Corners::strict(level);
            [c.panel, c.control, c.row, c.key].map(f32::from)
        };
        assert_eq!(radii(0), [14., 10., 8., 5.]);
        assert_eq!(radii(2), [4., 2., 2., 0.]);
    }

    #[test]
    fn columns_by_width() {
        let at = |w, picking| {
            let c = columns(w, picking);
            (c.sidebar, c.pane)
        };
        assert_eq!(at(1232., false), (Some(208.), Some(348.)));
        assert_eq!(at(1100., false), (Some(184.), Some(300.)));
        assert_eq!(at(914., false), (Some(184.), Some(300.)));
        assert_eq!(at(860., false), (None, Some(300.)));
        assert_eq!(at(640., false), (None, None));
        assert_eq!(at(1232., true), (Some(208.), Some(300.)));
    }
}
