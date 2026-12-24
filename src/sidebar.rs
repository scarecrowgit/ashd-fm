//! Sidebar: places, pinned folders, drives, tags. Its width comes from `theme::columns`, which
//! also hides it in narrow windows.
//!
//! OWNER: sidebar agent.
//!
//! Everything that touches the disk (XDG dirs, trash count, `/proc/self/mountinfo`, `statvfs`,
//! the pinned/tag files, `udisksctl`) runs on the background executor; `render` only reads
//! the last snapshot stored in `SidebarState`.
//!
//! API for other modules: [`toggle_pin`], [`is_pinned`], [`act_toggle_pin`], [`add_tag`], [`remove_tag`],
//! [`tags_for`], [`tag_color`], [`TAG_NAMES`].

use std::{
    collections::HashMap,
    ffi::CString,
    fs,
    mem::MaybeUninit,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant},
};

use gpui::{
    AnyElement, Context, Div, Hsla, MouseButton, MouseDownEvent, Render, SharedString, Stateful, Window, div,
    prelude::*, px,
};

use crate::{
    actions::TogglePin,
    app::FmApp,
    fs_model,
    icons::{Icon, icon},
    mount_table::{self, MountEntry},
    theme::{Theme, theme},
    ui,
};

/// Tag palette (stored names), in display order. Colours: see [`tag_color`]; what the user
/// reads: `fs_model::tag_label`.
pub const TAG_NAMES: [&str; 5] = ["accent", "blue", "green", "yellow", "red"];

/// Devices are re-scanned at most this often.
const DEVICE_REFRESH: Duration = Duration::from_secs(5);
const ITEM_H: f32 = 34.;
/// Left and right padding of rows and headers.
const PAD: f32 = 20.;

#[derive(Clone)]
struct Place {
    path: PathBuf,
    name: SharedString,
    icon: Icon,
    /// Right-aligned meta: item count (downloads, trash).
    meta: Option<SharedString>,
}

#[derive(Clone)]
struct Mount {
    /// Device node as written in the mount table (what `udisksctl -b` wants).
    device: String,
    mount: PathBuf,
    name: SharedString,
    total: u64,
    used: u64,
    /// Space available to the user.
    free: u64,
    /// Listed under "drives" (a real block device, deduplicated).
    shown: bool,
    removable: bool,
}

struct Tag {
    name: SharedString,
    path: PathBuf,
}

pub struct SidebarState {
    places: Vec<Place>,
    /// Every mount with a capacity (also the ones not listed).
    mounts: Vec<Mount>,
    /// Pinned folders, in display order (persisted in the `bookmarks` config file, whose
    /// name predates the rename to "pinned").
    pinned: Vec<PathBuf>,
    tags: Vec<Tag>,
    /// Pinned/tag files have been read; until then in-memory edits are merged on load.
    config_loaded: bool,
    places_generation: u64,
    devices_generation: u64,
    last_device_refresh: Instant,
}

impl SidebarState {
    pub fn new(_window: &mut Window, cx: &mut Context<FmApp>) -> Self {
        spawn_refresh(Some(1), 1, true, cx);
        SidebarState {
            places: Vec::new(),
            mounts: Vec::new(),
            pinned: Vec::new(),
            tags: Vec::new(),
            config_loaded: false,
            places_generation: 1,
            devices_generation: 1,
            last_device_refresh: Instant::now(),
        }
    }
}

// ── public API ────────────────────────────────────────────────────────────────

/// Called by the shell after the active tab's directory has (re)loaded.
pub fn on_directory_loaded(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let sb = &mut app.sidebar;
    sb.places_generation += 1;
    let devices = (sb.last_device_refresh.elapsed() >= DEVICE_REFRESH).then(|| {
        sb.last_device_refresh = Instant::now();
        sb.devices_generation += 1;
        sb.devices_generation
    });
    spawn_refresh(devices, sb.places_generation, false, cx);
}

pub fn is_pinned(app: &FmApp, path: &Path) -> bool {
    app.sidebar.pinned.iter().any(|p| p == path)
}

/// Pins the folder `path` to the sidebar, or unpins it when it is already there. Persists
/// and says so in a toast.
pub fn toggle_pin(app: &mut FmApp, path: &Path, cx: &mut Context<FmApp>) {
    let sb = &mut app.sidebar;
    let name = fs_model::short_name(path);
    let pinned = match sb.pinned.iter().position(|p| p == path) {
        Some(ix) => {
            sb.pinned.remove(ix);
            false
        }
        None => {
            sb.pinned.push(path.to_path_buf());
            true
        }
    };
    save_pinned(sb, cx);
    crate::overlays::toast(app, if pinned { format!("Pinned {name}") } else { format!("Unpinned {name}") }, cx);
    cx.notify();
}

/// Pins `path` unless it is pinned already. Persists; no toast.
fn pin(app: &mut FmApp, path: &Path, cx: &mut Context<FmApp>) -> bool {
    if is_pinned(app, path) {
        return false;
    }
    app.sidebar.pinned.push(path.to_path_buf());
    save_pinned(&app.sidebar, cx);
    cx.notify();
    true
}

/// Moves the pinned folder `path` to position `to` (an index into the pinned list).
fn move_pin(app: &mut FmApp, path: &Path, to: usize, cx: &mut Context<FmApp>) {
    let sb = &mut app.sidebar;
    let Some(from) = sb.pinned.iter().position(|p| p == path) else { return };
    if from == to {
        return;
    }
    let item = sb.pinned.remove(from);
    sb.pinned.insert(to.min(sb.pinned.len()), item);
    save_pinned(sb, cx);
    cx.notify();
}

/// `ctrl+d`: pin / unpin the folder under the cursor, else the current folder.
pub fn act_toggle_pin(app: &mut FmApp, _: &TogglePin, _: &mut Window, cx: &mut Context<FmApp>) {
    let target = match app.cursor_entry() {
        Some(entry) if entry.is_dir => Some(entry.path.clone()),
        _ => app.real_cwd().map(Path::to_path_buf),
    };
    match target {
        Some(path) => toggle_pin(app, &path, cx),
        None => crate::overlays::toast_error(app, "Nothing to pin here", cx),
    }
}

/// Colour of a tag: its place in the spectrum (names outside [`TAG_NAMES`]: `fg_muted`).
pub fn tag_color(name: &str, t: &Theme) -> Hsla {
    TAG_NAMES.iter().position(|n| *n == name).map_or(t.fg_muted, |ix| t.spectrum[ix])
}

/// Tags `path` with `tag_name` (one of [`TAG_NAMES`]; other names are accepted and drawn
/// muted). No-op when already tagged. Persists.
pub fn add_tag(app: &mut FmApp, path: &Path, tag_name: &str, cx: &mut Context<FmApp>) {
    let tag_name = tag_name.trim();
    let sb = &mut app.sidebar;
    if tag_name.is_empty()
        || tag_name.contains(['\t', '\n'])
        || sb.tags.iter().any(|t| t.name.as_ref() == tag_name && t.path == path)
    {
        return;
    }
    sb.tags.push(Tag { name: tag_name.to_string().into(), path: path.to_path_buf() });
    save_tags(sb, cx);
    app.reload_tag_view(cx);
    cx.notify();
}

/// Removes `tag_name` from `path`. Persists.
pub fn remove_tag(app: &mut FmApp, path: &Path, tag_name: &str, cx: &mut Context<FmApp>) {
    let sb = &mut app.sidebar;
    let before = sb.tags.len();
    sb.tags.retain(|t| !(t.name.as_ref() == tag_name && t.path == path));
    if sb.tags.len() != before {
        save_tags(sb, cx);
        app.reload_tag_view(cx);
        cx.notify();
    }
}

/// Names of the tags on `path` (colour them with [`tag_color`]).
pub fn tags_for(app: &FmApp, path: &Path) -> Vec<SharedString> {
    app.sidebar.tags.iter().filter(|t| t.path == path).map(|t| t.name.clone()).collect()
}

/// Tag names of every tagged path, built once per frame by the file list / grid
/// (`tags_for` is a linear scan, too slow to call per row).
pub fn tag_map(app: &FmApp) -> HashMap<PathBuf, Vec<SharedString>> {
    let mut map: HashMap<PathBuf, Vec<SharedString>> = HashMap::new();
    for tag in &app.sidebar.tags {
        map.entry(tag.path.clone()).or_default().push(tag.name.clone());
    }
    map
}

/// Everything tagged `tag_name`, in the order it was tagged (the contents of a tag view).
pub fn paths_with_tag(app: &FmApp, tag_name: &str) -> Vec<PathBuf> {
    app.sidebar.tags.iter().filter(|t| t.name.as_ref() == tag_name).map(|t| t.path.clone()).collect()
}

/// Tags follow their files: for each `(from, to)` re-point tags on `from` (and on anything
/// inside it, for folders) to `to`. Used after renames and finished moves.
pub fn move_tags(app: &mut FmApp, moves: &[(PathBuf, PathBuf)], cx: &mut Context<FmApp>) {
    let sb = &mut app.sidebar;
    let mut changed = false;
    for tag in &mut sb.tags {
        for (from, to) in moves {
            if let Ok(rest) = tag.path.strip_prefix(from) {
                tag.path = if rest.as_os_str().is_empty() { to.clone() } else { to.join(rest) };
                changed = true;
                break;
            }
        }
    }
    if changed {
        // A destination that was already tagged the same way must not appear twice.
        let mut seen = std::collections::HashSet::new();
        sb.tags.retain(|t| seen.insert((t.name.clone(), t.path.clone())));
        save_tags(sb, cx);
        app.reload_tag_view(cx);
        cx.notify();
    }
}

/// Drops every tag on (or inside) `paths` — they were trashed or deleted.
pub fn forget_paths(app: &mut FmApp, paths: &[PathBuf], cx: &mut Context<FmApp>) {
    let sb = &mut app.sidebar;
    let before = sb.tags.len();
    sb.tags.retain(|t| !paths.iter().any(|p| t.path.starts_with(p)));
    if sb.tags.len() != before {
        save_tags(sb, cx);
        app.reload_tag_view(cx);
        cx.notify();
    }
}

// ── refresh (background) ──────────────────────────────────────────────────────

struct Config {
    pinned: Vec<PathBuf>,
    tags: Vec<Tag>,
}

/// Scans places (always), devices (when `devices` carries their generation) and the
/// pinned/tag files (`load_config`, startup only) off the main thread, then applies them.
fn spawn_refresh(devices: Option<u64>, places_generation: u64, load_config: bool, cx: &mut Context<FmApp>) {
    let task = cx.background_spawn(async move {
        let places = scan_places();
        let mounts = devices.map(|_| scan_mounts());
        let config = load_config.then(read_config);
        (places, mounts, config)
    });
    cx.spawn(async move |this, cx| {
        let (places, mounts, config) = task.await;
        this.update(cx, |this, cx| {
            let sb = &mut this.sidebar;
            if sb.places_generation == places_generation {
                sb.places = places;
            }
            if let (Some(mounts), Some(generation)) = (mounts, devices)
                && sb.devices_generation == generation
            {
                sb.mounts = mounts;
            }
            if let Some(config) = config
                && !sb.config_loaded
            {
                // Keep anything added before the files were read.
                let added = std::mem::replace(&mut sb.pinned, config.pinned);
                let mut merged = false;
                for path in added {
                    if !sb.pinned.contains(&path) {
                        sb.pinned.push(path);
                        merged = true;
                    }
                }
                if merged {
                    save_pinned(sb, cx);
                }
                let added = std::mem::replace(&mut sb.tags, config.tags);
                for tag in added {
                    if !sb.tags.iter().any(|t| t.name == tag.name && t.path == tag.path) {
                        sb.tags.push(tag);
                    }
                }
                sb.config_loaded = true;
            }
            cx.notify();
        })
        .ok();
    })
    .detach();
}

fn refresh_devices_now(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let sb = &mut app.sidebar;
    sb.last_device_refresh = Instant::now();
    sb.devices_generation += 1;
    sb.places_generation += 1;
    spawn_refresh(Some(sb.devices_generation), sb.places_generation, false, cx);
}

fn eject(device: String, cx: &mut Context<FmApp>) {
    let task = cx.background_spawn(async move {
        // Failure (busy, not installed, not permitted) just leaves the device listed.
        let _ = Command::new("udisksctl")
            .args(["unmount", "-b", &device])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    });
    cx.spawn(async move |this, cx| {
        task.await;
        this.update(cx, refresh_devices_now).ok();
    })
    .detach();
}

// ── places ────────────────────────────────────────────────────────────────────

/// `XDG_<KEY>_DIR` entries of `~/.config/user-dirs.dirs`.
fn xdg_user_dirs(home: &Path) -> HashMap<String, PathBuf> {
    let mut dirs = HashMap::new();
    let Ok(text) = fs::read_to_string(config_home().join("user-dirs.dirs")) else { return dirs };
    for line in text.lines() {
        let line = line.trim();
        let Some((key, value)) = line.split_once('=') else { continue };
        let Some(key) = key.trim().strip_prefix("XDG_").and_then(|k| k.strip_suffix("_DIR")) else { continue };
        let value = value.trim().trim_matches('"');
        let path = if let Some(rest) = value.strip_prefix("$HOME") {
            home.join(rest.trim_start_matches('/'))
        } else if value.starts_with('/') {
            PathBuf::from(value)
        } else {
            continue;
        };
        dirs.insert(key.to_string(), path);
    }
    dirs
}

fn scan_places() -> Vec<Place> {
    let home = fs_model::home_dir();
    let xdg = xdg_user_dirs(&home);
    let mut places = Vec::new();
    // Dotfiles are not counted: the folder does not show them either.
    let count = |path: &Path| {
        let shown = |e: &fs::DirEntry| !e.file_name().as_bytes().starts_with(b".");
        fs::read_dir(path).map(|rd| rd.flatten().filter(shown).count()).unwrap_or(0)
    };
    let meta = |count: usize| (count > 0).then(|| SharedString::from(count.to_string()));

    if home.is_dir() {
        places.push(Place { meta: None, path: home.clone(), name: "Home".into(), icon: Icon::Folder });
    }
    let user_dirs = [
        ("DESKTOP", "Desktop", Icon::Folder),
        ("DOCUMENTS", "Documents", Icon::Folder),
        ("DOWNLOAD", "Downloads", Icon::Download),
        ("PICTURES", "Pictures", Icon::Image),
        ("MUSIC", "Music", Icon::Music),
        ("VIDEOS", "Videos", Icon::Video),
    ];
    for (key, fallback, icon) in user_dirs {
        let path = xdg.get(key).cloned().unwrap_or_else(|| home.join(fallback));
        // A disabled XDG dir points at $HOME itself.
        if path == home || !path.is_dir() || places.iter().any(|p| p.path == path) {
            continue;
        }
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| fallback.to_string());
        let meta = if key == "DOWNLOAD" { meta(count(&path)) } else { None };
        places.push(Place { meta, path, name: name.into(), icon });
    }
    let trash = fs_model::trash_dir();
    let trashed = fs::read_dir(&trash).map(|rd| rd.count()).unwrap_or(0);
    places.push(Place {
        path: trash,
        name: "Trash".into(),
        icon: Icon::Trash,
        meta: meta(trashed),
    });
    places.push(Place { path: PathBuf::from("/"), name: "/".into(), icon: Icon::Folder, meta: None });
    places
}

// ── devices ───────────────────────────────────────────────────────────────────

/// Filesystems without a capacity worth asking for (and `autofs`, which may block).
const PSEUDO_FS: [&str; 22] = [
    "proc", "sysfs", "devtmpfs", "devpts", "cgroup", "cgroup2", "securityfs", "debugfs", "tracefs",
    "configfs", "pstore", "bpf", "autofs", "mqueue", "hugetlbfs", "fusectl", "efivarfs", "binfmt_misc",
    "rpc_pipefs", "nsfs", "selinuxfs", "fuse.portal",
];
/// Block-device-backed mounts that are not user storage.
const HIDDEN_FS: [&str; 2] = ["squashfs", "erofs"];
const HIDDEN_MOUNT_PREFIXES: [&str; 6] = ["/boot", "/efi", "/nix", "/snap", "/var/lib/docker", "/var/lib/containers"];

/// Decodes the `\x20`-style escapes udev uses in `/dev/disk/by-label` names.
fn unescape_hex(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'\\' && i + 3 < b.len() && b[i + 1] == b'x')
            .then(|| std::str::from_utf8(&b[i + 2..i + 4]).ok().and_then(|h| u8::from_str_radix(h, 16).ok()))
            .flatten();
        match hex {
            Some(v) => {
                out.push(v);
                i += 4;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// `(total, used, available to the user)` in bytes.
#[allow(clippy::unnecessary_cast)] // field widths differ between targets
fn statvfs(path: &Path) -> Option<(u64, u64, u64)> {
    let c_path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut buf = MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: `c_path` is a valid NUL-terminated string and `buf` is a writable `statvfs`.
    let rc = unsafe { libc::statvfs(c_path.as_ptr(), buf.as_mut_ptr()) };
    if rc != 0 {
        return None;
    }
    // SAFETY: statvfs returned 0, so it filled `buf`.
    let s = unsafe { buf.assume_init() };
    let unit = s.f_frsize as u64;
    let total = (s.f_blocks as u64).saturating_mul(unit);
    let free = (s.f_bfree as u64).saturating_mul(unit);
    let avail = (s.f_bavail as u64).saturating_mul(unit);
    Some((total, total.saturating_sub(free), avail))
}

/// Canonical device node → filesystem label.
fn disk_labels() -> HashMap<PathBuf, String> {
    let mut labels = HashMap::new();
    if let Ok(rd) = fs::read_dir("/dev/disk/by-label") {
        for entry in rd.flatten() {
            if let Ok(dev) = fs::canonicalize(entry.path()) {
                labels.insert(dev, unescape_hex(&entry.file_name().to_string_lossy()));
            }
        }
    }
    labels
}

fn is_removable(device: &Path, mount: &Path) -> bool {
    if mount.starts_with("/run/media") || mount.starts_with("/media") {
        return true;
    }
    let Some(name) = device.file_name() else { return false };
    let Ok(sys) = fs::canonicalize(Path::new("/sys/class/block").join(name)) else { return false };
    // A partition's `removable` flag lives on its parent disk.
    let flag = |dir: &Path| fs::read_to_string(dir.join("removable")).is_ok_and(|s| s.trim() == "1");
    flag(&sys) || sys.parent().is_some_and(flag)
}

fn scan_mounts() -> Vec<Mount> {
    // mountinfo, not mounts: only it says which directory of a filesystem a mount shows, so
    // a disk bound into /tmp and /home is listed at the mount of the whole disk.
    let Ok(table) = fs::read_to_string("/proc/self/mountinfo") else { return Vec::new() };
    let labels = disk_labels();
    let mut mounts: Vec<Mount> = Vec::new();
    // Table entry of each mount in `mounts`, same index.
    let mut entries: Vec<MountEntry> = Vec::new();
    // Canonical device → index of the mount that represents it in the list.
    let mut shown: HashMap<PathBuf, usize> = HashMap::new();

    for entry in mount_table::parse_mountinfo(&table) {
        let fstype = entry.fstype.as_str();
        if PSEUDO_FS.contains(&fstype) {
            continue;
        }
        let mount = entry.mount.clone();
        if mounts.iter().any(|m| m.mount == mount) {
            continue;
        }
        let Some((total, used, free)) = statvfs(&mount) else { continue };
        if total == 0 {
            continue;
        }
        let device = entry.device.clone();
        let real = device.starts_with("/dev/")
            && !HIDDEN_FS.contains(&fstype)
            && !HIDDEN_MOUNT_PREFIXES.iter().any(|p| mount.starts_with(p));
        let canonical = if real { fs::canonicalize(&device).unwrap_or_else(|_| PathBuf::from(&device)) } else { PathBuf::new() };
        let name = if !real {
            SharedString::default()
        } else if let Some(label) = labels.get(&canonical) {
            label.clone().into()
        } else if mount == Path::new("/") {
            "System".into()
        } else {
            mount.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| device.clone()).into()
        };
        let removable = real && is_removable(&canonical, &mount);
        let ix = mounts.len();
        mounts.push(Mount { device, mount, name, total, used, free, shown: real, removable });
        entries.push(entry);
        if real {
            // One row per device (bind mounts, btrfs subvolumes): see `represents_better`.
            match shown.get(&canonical).copied() {
                Some(prev) if !mount_table::represents_better(&entries[ix], &entries[prev]) => {
                    mounts[ix].shown = false;
                }
                Some(prev) => {
                    mounts[prev].shown = false;
                    shown.insert(canonical, ix);
                }
                None => {
                    shown.insert(canonical, ix);
                }
            }
        }
    }
    mounts
}

/// `812M`, `9.4G`, `27G`, `1.8T` — one decimal below 10, none above.
fn short_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024. && u < UNITS.len() - 1 {
        v /= 1024.;
        u += 1;
    }
    if v >= 9.95 || u == 0 { format!("{v:.0}{}", UNITS[u]) } else { format!("{v:.1}{}", UNITS[u]) }
}

// ── pinned folders & tags (persistence) ────────────────────────────────────────────

fn config_home() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| fs_model::home_dir().join(".config"))
}

/// `~/.config/ashd-fm/<name>`; until that file exists, reads fall back to the file the app
/// kept under its old name (`~/.config/fm/<name>`), and the next save writes the new one.
fn config_file(name: &str) -> PathBuf {
    config_home().join("ashd-fm").join(name)
}

fn read_config_file(name: &str) -> String {
    fs::read_to_string(config_file(name))
        .or_else(|_| fs::read_to_string(config_home().join("fm").join(name)))
        .unwrap_or_default()
}

/// The pinned folders were called bookmarks once; the file keeps that name.
fn pinned_file() -> PathBuf {
    config_file("bookmarks")
}

fn tags_file() -> PathBuf {
    config_file("tags")
}

fn read_config() -> Config {
    let mut pinned: Vec<PathBuf> = Vec::new();
    for line in read_config_file("bookmarks").lines() {
        let path = PathBuf::from(line);
        if path.is_absolute() && !pinned.contains(&path) {
            pinned.push(path);
        }
    }
    let mut tags: Vec<Tag> = Vec::new();
    for line in read_config_file("tags").lines() {
        let Some((name, path)) = line.split_once('\t') else { continue };
        let path = PathBuf::from(path);
        if name.is_empty() || !path.is_absolute() || tags.iter().any(|t| t.name.as_ref() == name && t.path == path) {
            continue;
        }
        tags.push(Tag { name: name.to_string().into(), path });
    }
    Config { pinned, tags }
}

/// Writes `content` atomically (temp file + rename) on the background executor.
fn write_config(file: PathBuf, content: String, cx: &mut Context<FmApp>) {
    cx.background_spawn(async move {
        let Some(dir) = file.parent() else { return };
        if fs::create_dir_all(dir).is_err() {
            return;
        }
        let tmp = file.with_extension("tmp");
        if fs::write(&tmp, content).is_ok() {
            let _ = fs::rename(&tmp, &file);
        }
    })
    .detach();
}

fn save_pinned(sb: &SidebarState, cx: &mut Context<FmApp>) {
    // Before the file has been read, saving would overwrite it with only the new pins; the
    // load merges them in and saves then.
    if !sb.config_loaded {
        return;
    }
    let content: String = sb.pinned.iter().map(|p| format!("{}\n", p.display())).collect();
    write_config(pinned_file(), content, cx);
}

fn save_tags(sb: &SidebarState, cx: &mut Context<FmApp>) {
    let content: String = sb.tags.iter().map(|t| format!("{}\t{}\n", t.name, t.path.display())).collect();
    write_config(tags_file(), content, cx);
}

// ── render ────────────────────────────────────────────────────────────────────

enum Lead {
    Icon(Icon),
    /// 7px tag dot.
    Dot(Hsla),
}

struct ItemSpec {
    /// Unique element id.
    key: SharedString,
    lead: Lead,
    name: SharedString,
    meta: Option<SharedString>,
    active: bool,
}

/// Hover group of a sidebar row: its icon brightens with the text.
const ROW: &str = "sidebar-row";

/// Frame shared by every row: muted, white on hover, with the tick on the hairline when it is
/// where you are.
fn row(key: SharedString, active: bool, t: &Theme, cx: &Context<FmApp>) -> Stateful<Div> {
    let (hover_bg, strong) = (t.surface, t.fg_strong);
    div()
        .id(key)
        .group(ROW)
        .relative()
        .min_h(px(ITEM_H))
        .w_full()
        .px(px(PAD))
        .flex()
        .flex_none()
        .items_center()
        .gap(px(12.))
        .cursor_pointer()
        .text_color(if active { t.fg_strong } else { t.fg_muted })
        .hover(move |s| s.bg(hover_bg).text_color(strong))
        .when(active, |d| d.child(ui::tick(cx)))
}

fn row_icon(ic: Icon, active: bool, t: &Theme) -> impl IntoElement + use<> {
    let strong = t.fg_strong;
    icon(ic, 18.)
        .text_color(if active { strong } else { t.fg_muted })
        .group_hover(ROW, move |s| s.text_color(strong))
}

/// One sidebar row. Callers add the click handlers.
fn item(spec: ItemSpec, t: &Theme, cx: &Context<FmApp>) -> Stateful<Div> {
    let lead = match spec.lead {
        Lead::Icon(ic) => row_icon(ic, spec.active, t).into_any_element(),
        Lead::Dot(color) => div()
            .w(px(18.))
            .flex()
            .flex_none()
            .justify_center()
            .child(div().size(px(7.)).rounded_full().bg(color))
            .into_any_element(),
    };
    row(spec.key, spec.active, t, cx)
        .child(lead)
        .child(div().flex_1().min_w_0().truncate().child(spec.name))
        .when_some(spec.meta, |d, meta| d.child(ui::num(meta, cx).flex_none()))
}

fn group_header(text: &'static str, cx: &Context<FmApp>) -> Div {
    div().flex_none().px(px(PAD)).pb(px(6.)).child(ui::label(text, cx))
}

/// Name over a line lit as far as the drive is full, and the free space on the right.
fn device(ix: usize, m: &Mount, active: bool, t: &Theme, cx: &mut Context<FmApp>) -> Stateful<Div> {
    let used = if m.total == 0 { 0. } else { m.used as f32 / m.total as f32 };
    let free = ui::num(short_size(m.free), cx).flex_none();
    let meta = if m.removable {
        // Ejecting takes the place of the number while the pointer is on the row.
        let (dev, hover_bg) = (m.device.clone(), t.line);
        div()
            .relative()
            .flex_none()
            .child(free.group_hover(ROW, |s| s.invisible()))
            .child(
                div()
                    .id(("device-eject", ix))
                    .absolute()
                    .top(px(-4.))
                    .right(px(-4.))
                    .size(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(t.radius_row)
                    .invisible()
                    .group_hover(ROW, |s| s.visible())
                    .hover(move |s| s.bg(hover_bg))
                    .child(icon(Icon::Eject, 16.).text_color(t.fg_strong))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        // Don't also navigate to the mount point (the row's own click).
                        cx.stop_propagation();
                        eject(dev.clone(), cx);
                    })),
            )
    } else {
        free
    };
    row(format!("device-{ix}").into(), active, t, cx)
        .child(row_icon(Icon::Disk, active, t))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().truncate().child(m.name.clone()))
                .child(ui::share_line(used, cx).mt(px(5.))),
        )
        .child(meta)
}

/// Left click navigates, middle click opens a new tab.
/// Dragged files can be dropped on it (except the trash, which is not a plain folder).
fn with_navigation(app: &FmApp, el: Stateful<Div>, path: &Path, cx: &mut Context<FmApp>) -> Stateful<Div> {
    let (click_path, middle_path) = (path.to_path_buf(), path.to_path_buf());
    let el = if path == crate::fs_model::trash_dir() {
        el
    } else {
        crate::file_view::as_drop_target(app, el, path.to_path_buf(), cx)
    };
    el.on_click(cx.listener(move |this, _, _, cx| this.navigate(click_path.clone(), cx))).on_mouse_down(
        MouseButton::Middle,
        cx.listener(move |this, _, _, cx| this.new_tab(Some(middle_path.clone()), cx)),
    )
}

/// A pinned item being dragged (to reorder the group).
struct PinDrag(PathBuf);

/// The chip that follows the pointer while a pinned item is dragged.
struct PinGhost(SharedString);

impl Render for PinGhost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let muted = theme(cx).fg_muted;
        ui::tip(cx).child(icon(Icon::Pin, 16.).text_color(muted)).child(self.0.clone())
    }
}

/// Tooltip with the full path of a pinned folder.
struct PathTip(SharedString);

impl Render for PathTip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        ui::tip(cx).child(self.0.clone())
    }
}

/// Pins the folders among the dragged `payload` paths.
fn pin_dropped(app: &mut FmApp, payload: &crate::file_view::dnd::DragPayload, cx: &mut Context<FmApp>) {
    let dirs: Vec<PathBuf> = payload
        .paths
        .iter()
        .filter(|path| match app.tab().entries.iter().find(|e| &e.path == *path) {
            Some(entry) => entry.is_dir,
            None => path.is_dir(),
        })
        .cloned()
        .collect();
    if dirs.is_empty() {
        return crate::overlays::toast_error(app, "Only folders can be pinned", cx);
    }
    let added: Vec<&PathBuf> = dirs.iter().filter(|dir| pin(app, dir, cx)).collect();
    let text = match added.as_slice() {
        [] => return,
        [one] => format!("Pinned {}", fs_model::short_name(one)),
        many => format!("Pinned {} folders", many.len()),
    };
    crate::overlays::toast(app, text, cx);
}

/// "pinned" header; folders dropped on it are pinned.
fn pinned_header(t: &Theme, cx: &mut Context<FmApp>) -> AnyElement {
    let hover_bg = t.surface;
    group_header("pinned", cx)
        .id("pinned-header")
        .drag_over::<crate::file_view::dnd::DragPayload>(move |s, _, _, _| s.bg(hover_bg))
        .on_drop(cx.listener(|this, payload: &crate::file_view::dnd::DragPayload, _, cx| pin_dropped(this, payload, cx)))
        .into_any_element()
}

/// Drop zone shown while files are dragged: pins the folders dropped on it.
fn pin_zone(t: &Theme, cx: &mut Context<FmApp>) -> AnyElement {
    let (hover_bg, strong) = (t.surface_2, t.fg_strong);
    div()
        .id("pin-zone")
        .h(px(ITEM_H))
        .w_full()
        .flex_none()
        .px(px(PAD))
        .flex()
        .items_center()
        .gap(px(12.))
        .text_color(t.fg_subtle)
        .drag_over::<crate::file_view::dnd::DragPayload>(move |s, _, _, _| s.bg(hover_bg).text_color(strong))
        .on_drop(cx.listener(|this, payload: &crate::file_view::dnd::DragPayload, _, cx| pin_dropped(this, payload, cx)))
        .child(icon(Icon::Plus, 18.).text_color(t.fg_subtle))
        .child(div().flex_1().min_w_0().truncate().child("Drop to pin"))
        .into_any_element()
}

pub fn render(app: &mut FmApp, width: f32, cx: &mut Context<FmApp>) -> AnyElement {
    let t = theme(cx).clone();
    let cwd = app.cwd().to_path_buf();
    // A context menu open over the sidebar hides the pinned items' path tooltips.
    let menu_open = crate::overlays::menu_open(app);
    let sb = &app.sidebar;
    let section = |children: Vec<AnyElement>| div().flex().flex_col().flex_none().children(children);

    // Where you are: a pinned folder itself, else the deepest place or removable drive that
    // contains the cwd (a tag view is marked in its own section).
    let pinned_here = sb.pinned.contains(&cwd);
    let elsewhere = pinned_here || fs_model::tag_of(&cwd).is_some();
    let depth = |path: &Path| (!elsewhere && cwd.starts_with(path)).then(|| path.components().count());
    let place_here = sb.places.iter().enumerate().filter_map(|(ix, p)| Some((depth(&p.path)?, ix))).max();
    let drive_here = sb
        .mounts
        .iter()
        .enumerate()
        .filter(|(_, m)| m.shown && m.mount != Path::new("/"))
        .filter_map(|(ix, m)| Some((depth(&m.mount)?, ix)))
        .max()
        .filter(|(drive, _)| place_here.is_none_or(|(place, _)| *drive > place));
    let active_place = place_here.filter(|_| drive_here.is_none()).map(|(_, ix)| ix);
    let active_drive = drive_here.map(|(_, ix)| ix);

    let mut places = vec![group_header("places", cx).into_any_element()];
    for (ix, place) in sb.places.iter().enumerate() {
        let spec = ItemSpec {
            key: format!("place-{ix}").into(),
            lead: Lead::Icon(place.icon),
            name: place.name.clone(),
            meta: place.meta.clone(),
            active: active_place == Some(ix),
        };
        places.push(with_navigation(app, item(spec, &t, cx), &place.path, cx).into_any_element());
    }

    // Hidden while empty, except as a drop zone while files are being dragged.
    let dragging = cx.has_active_drag();
    let mut pinned: Vec<AnyElement> = Vec::new();
    if !sb.pinned.is_empty() || dragging {
        pinned.push(pinned_header(&t, cx));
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
            let over = t.surface_2;
            let el = with_navigation(app, item(spec, &t, cx), path, cx)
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
                .drag_over::<PinDrag>(move |s, _, _, _| s.bg(over))
                .on_drop(cx.listener(move |this, drag: &PinDrag, _, cx| move_pin(this, &drag.0, ix, cx)))
                .when(!menu_open, |el| el.tooltip(move |_, cx| cx.new(|_| PathTip(tip.clone())).into()));
            pinned.push(el.into_any_element());
        }
        // After the pins, so that they stay where they were when the drag began.
        if dragging {
            pinned.push(pin_zone(&t, cx));
        }
    }

    let mut drives = vec![group_header("drives", cx).into_any_element()];
    for (ix, m) in sb.mounts.iter().enumerate().filter(|(_, m)| m.shown) {
        let el = device(ix, m, active_drive == Some(ix), &t, cx);
        drives.push(with_navigation(app, el, &m.mount, cx).into_any_element());
    }

    // The palette always, then any other names from the file alphabetically.
    let mut names: Vec<SharedString> = TAG_NAMES.iter().map(|n| SharedString::from(*n)).collect();
    let mut others: Vec<SharedString> = Vec::new();
    for tag in &sb.tags {
        if !names.contains(&tag.name) && !others.contains(&tag.name) {
            others.push(tag.name.clone());
        }
    }
    others.sort();
    names.extend(others);
    let mut tags = vec![group_header("tags", cx).into_any_element()];
    for (ix, name) in names.into_iter().enumerate() {
        let count = sb.tags.iter().filter(|tag| tag.name == name).count();
        let location = fs_model::tag_location(&name);
        let spec = ItemSpec {
            key: format!("tag-{ix}").into(),
            lead: Lead::Dot(tag_color(&name, &t)),
            name: fs_model::tag_label(&name).to_string().into(),
            meta: (count > 0).then(|| count.to_string().into()),
            active: fs_model::tag_of(&cwd) == Some(name.as_ref()),
        };
        let (over, drop_name) = (t.surface_2, name.clone());
        let (middle, click) = (location.clone(), location);
        // Click opens the tag view; files dropped on a tag get that tag (they are not moved).
        let el = item(spec, &t, cx)
            .drag_over::<crate::file_view::dnd::DragPayload>(move |s, _, _, _| s.bg(over))
            .on_drop(cx.listener(move |this, payload: &crate::file_view::dnd::DragPayload, _, cx| {
                for path in payload.paths.iter() {
                    add_tag(this, path, &drop_name, cx);
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.navigate(click.clone(), cx)))
            .on_mouse_down(
                MouseButton::Middle,
                cx.listener(move |this, _, _, cx| this.new_tab(Some(middle.clone()), cx)),
            );
        tags.push(el.into_any_element());
    }

    // The hairline is a child of its own under the scrolling rows, so a tick can lie on it.
    div()
        .relative()
        .w(px(width))
        .flex_none()
        .h_full()
        .child(div().absolute().top_0().bottom_0().right_0().w(px(1.)).bg(t.line))
        .child(
            div()
                .id("sidebar")
                .size_full()
                .flex()
                .flex_col()
                .gap(px(22.))
                .py(px(18.))
                .overflow_y_scroll()
                .child(section(places))
                .when(!pinned.is_empty(), |d| d.child(section(pinned)))
                .child(section(drives))
                .child(section(tags)),
        )
        .into_any_element()
}
