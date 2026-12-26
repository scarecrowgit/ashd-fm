//! Stroke icons (24 grid, 1.6 stroke). `assets/icons/` are the drawings, with round caps;
//! `icons-1/` and `icons-2/` are the stricter copies `assets/make-strict-icons.py` writes, see
//! [`use_set`]. `icons-classic/` are the two drawings that were others before Lumen.
//! Tinted with the element's text colour: `icon(Icon::Folder, 14.).text_color(t.accent)`.

use std::sync::atomic::{AtomicUsize, Ordering};

use gpui::{Svg, prelude::*, px, svg};

/// The set in use. It belongs to the theme; a static, because an icon is made without a context.
static SET: AtomicUsize = AtomicUsize::new(0);

/// The round drawings, as they were before Lumen.
pub const CLASSIC: usize = 3;

/// 0 round, 1 tighter, 2 strict (square ends, no rounded corners), or [`CLASSIC`].
pub fn use_set(set: usize) {
    SET.store(set, Ordering::Relaxed);
}

macro_rules! icons {
    ($($variant:ident => $file:literal),* $(,)?) => {
        #[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
        pub enum Icon { $($variant),* }
        impl Icon {
            #[cfg(test)]
            const ALL: &[Icon] = &[$(Icon::$variant),*];

            /// The drawing in the set in use.
            pub fn path(self) -> &'static str {
                self.path_in(SET.load(Ordering::Relaxed))
            }

            fn path_in(self, set: usize) -> &'static str {
                match (self, set) {
                    (Icon::Archive, CLASSIC) => return "icons-classic/archive.svg",
                    (Icon::Disk, CLASSIC) => return "icons-classic/disk.svg",
                    _ => {}
                }
                match self { $(Icon::$variant => match set {
                    0 | CLASSIC => concat!("icons/", $file, ".svg"),
                    1 => concat!("icons-1/", $file, ".svg"),
                    _ => concat!("icons-2/", $file, ".svg"),
                }),* }
            }
        }
    };
}

icons! {
    File => "file", Folder => "folder", Sliders => "sliders", Image => "image", Code => "code",
    Pin => "pin", Grid => "grid", Clipboard => "clipboard", Trash => "trash",
    ChevronRight => "chevron_right", ChevronLeft => "chevron_left", ChevronDown => "chevron_down",
    ChevronUp => "chevron_up", Search => "search", Minus => "minus", Plus => "plus", List => "list",
    Pause => "pause", Play => "play", Music => "music", Eject => "eject", Eye => "eye",
    Fullscreen => "fullscreen", Close => "close", Globe => "globe", Terminal => "terminal",
    Home => "home", Disk => "disk", Archive => "archive", Link => "link", Download => "download",
    Tag => "tag", Copy => "copy", Move => "move", Pencil => "pencil", Info => "info",
    Check => "check", Video => "video", Refresh => "refresh", GitBranch => "git_branch",
    Lock => "lock", Cut => "cut", TextLines => "text_lines", Window => "window", More => "more",
}

/// An icon element of `size` px. Colour it with `.text_color(..)`; it does not inherit.
pub fn icon(icon: Icon, size: f32) -> Svg {
    svg().path(icon.path()).size(px(size)).flex_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::Assets;

    #[test]
    fn every_set_has_every_icon() {
        for icon in Icon::ALL {
            for (set, ends) in [(0, &["round"][..]), (1, &["butt", "square"]), (2, &["square"]), (CLASSIC, &["round"])] {
                let path = icon.path_in(set);
                let svg = Assets::get(path).unwrap_or_else(|| panic!("no {path}"));
                let svg = String::from_utf8_lossy(&svg.data).to_string();
                let cap = svg.split("stroke-linecap=\"").nth(1).and_then(|rest| rest.split('"').next());
                assert!(cap.is_some_and(|cap| ends.contains(&cap)), "{path}: line ends {cap:?}");
                // The drag picture recolours the strokes by this text.
                assert!(svg.contains("stroke=\"#000\""), "{path}: stroke colour");
            }
        }
    }
}
