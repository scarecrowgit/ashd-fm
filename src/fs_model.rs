//! Filesystem model: directory entries, sorting, and the formatters used all over the UI.
//! Pure std + chrono; nothing here touches GPUI except `SharedString` and `Icon`.

use std::{
    cmp::Ordering,
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering as AtomicOrdering},
    time::SystemTime,
};

use gpui::SharedString;

use crate::icons::Icon;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum FileType {
    Folder,
    Text,
    Code,
    Markdown,
    Image,
    Archive,
    Audio,
    Video,
    Pdf,
    Binary,
}

impl FileType {
    pub fn icon(self) -> Icon {
        match self {
            FileType::Folder => Icon::Folder,
            FileType::Code => Icon::Code,
            FileType::Image => Icon::Image,
            FileType::Archive => Icon::Archive,
            FileType::Audio => Icon::Music,
            FileType::Video => Icon::Video,
            FileType::Markdown => Icon::TextLines,
            _ => Icon::File,
        }
    }

    /// Lower-case word for meta lines: `markdown · 2.1K · rw-r--r--`.
    pub fn label(self) -> &'static str {
        match self {
            FileType::Folder => "folder",
            FileType::Text => "text",
            FileType::Code => "code",
            FileType::Markdown => "markdown",
            FileType::Image => "image",
            FileType::Archive => "archive",
            FileType::Audio => "audio",
            FileType::Video => "video",
            FileType::Pdf => "pdf",
            FileType::Binary => "file",
        }
    }

    pub fn from_name(name: &str, is_dir: bool) -> Self {
        if is_dir {
            return FileType::Folder;
        }
        let lower = name.to_lowercase();
        if matches!(lower.as_str(), "justfile" | "makefile" | "dockerfile" | "containerfile") {
            return FileType::Code;
        }
        let ext = lower.rsplit_once('.').map(|(_, e)| e).unwrap_or("");
        if lower.ends_with(".tar.gz") || lower.ends_with(".tar.zst") || lower.ends_with(".tar.xz") || lower.ends_with(".tar.bz2") {
            return FileType::Archive;
        }
        match ext {
            "md" | "markdown" => FileType::Markdown,
            "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "svg" | "ico" | "avif" | "tiff" => FileType::Image,
            "zip" | "tar" | "gz" | "tgz" | "zst" | "xz" | "bz2" | "7z" | "rar" => FileType::Archive,
            "mp3" | "flac" | "ogg" | "opus" | "wav" | "m4a" => FileType::Audio,
            "mp4" | "mkv" | "webm" | "mov" | "avi" => FileType::Video,
            "pdf" => FileType::Pdf,
            "rs" | "py" | "js" | "ts" | "tsx" | "jsx" | "c" | "h" | "cpp" | "hpp" | "go" | "java" | "kt" | "lua"
            | "sh" | "bash" | "zsh" | "fish" | "nix" | "toml" | "yaml" | "yml" | "json" | "kdl" | "css" | "scss"
            | "html" | "xml" | "sql" | "rb" | "php" | "swift" | "zig" | "hs" | "ex" | "exs" | "vim" | "el"
            | "ini" | "conf" | "cfg" | "mk" | "cmake" | "dockerfile" | "lock" => FileType::Code,
            "txt" | "log" | "csv" | "tsv" | "rst" | "org" | "" => FileType::Text,
            _ => FileType::Binary,
        }
    }
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub name: SharedString,
    pub path: PathBuf,
    pub is_dir: bool,
    pub is_symlink: bool,
    pub symlink_target: Option<PathBuf>,
    /// Bytes. For directories this is 0 (use `child_count`).
    pub size: u64,
    /// Number of direct children, for directories we could read.
    pub child_count: Option<usize>,
    pub modified: Option<SystemTime>,
    /// Unix mode bits.
    pub mode: u32,
    /// Dotfile.
    pub hidden: bool,
    pub file_type: FileType,
}

impl Entry {
    pub fn from_path(path: &Path) -> Option<Entry> {
        let name = path.file_name()?.to_string_lossy().to_string();
        let link_meta = fs::symlink_metadata(path).ok()?;
        let is_symlink = link_meta.file_type().is_symlink();
        let meta = if is_symlink { fs::metadata(path).unwrap_or_else(|_| link_meta.clone()) } else { link_meta };
        let is_dir = meta.is_dir();
        Some(Entry {
            hidden: name.starts_with('.'),
            file_type: FileType::from_name(&name, is_dir),
            name: name.into(),
            path: path.to_path_buf(),
            is_dir,
            is_symlink,
            symlink_target: if is_symlink { fs::read_link(path).ok() } else { None },
            size: if is_dir { 0 } else { meta.size() },
            child_count: if is_dir {
                // Without what a copy has not finished there (ops): a listing never shows it.
                fs::read_dir(path).ok().map(|d| d.flatten().filter(|e| !crate::ops::is_ours(&e.file_name())).count())
            } else {
                None
            },
            modified: meta.modified().ok(),
            mode: meta.permissions().mode(),
        })
    }

    /// Size column of the list: `6.8K` for files, `6 items` for folders, `—` when unknown.
    pub fn list_size(&self) -> String {
        match self.child_count {
            _ if !self.is_dir => format_size(self.size),
            Some(1) => "1 item".into(),
            Some(n) => format!("{} items", format_count(n)),
            None => "—".into(),
        }
    }

    pub fn extension(&self) -> Option<&str> {
        if self.is_dir {
            return None;
        }
        let (stem, ext) = self.name.rsplit_once('.')?;
        if stem.is_empty() { None } else { Some(ext) }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirError {
    /// `owner`: the user the folder belongs to, when that is somebody else and has a name.
    PermissionDenied { owner: Option<String> },
    NotFound,
    Other(String),
}

/// Name of the user who owns `path`, unless it is us (or nobody `/etc/passwd` knows).
fn foreign_owner(path: &Path) -> Option<String> {
    let uid = fs::metadata(path).ok()?.uid();
    // SAFETY: geteuid has no preconditions.
    if uid == unsafe { libc::geteuid() } {
        return None;
    }
    let users = fs::read_to_string("/etc/passwd").ok()?;
    users.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        (fields.nth(1)?.parse() == Ok(uid)).then(|| name.to_string())
    })
    // The owner a user namespace shows for everybody it does not know.
    .filter(|name| name != "nobody")
}

fn may(path: &Path, how: libc::c_int) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: `path` is a valid NUL-terminated string.
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), how, libc::AT_EACCESS) == 0 }
}

/// We may put things into the folder `dir` and take them out.
pub fn can_write(dir: &Path) -> bool {
    may(dir, libc::W_OK | libc::X_OK)
}

/// We may go into the folder `dir` and see what is there.
pub fn can_enter(dir: &Path) -> bool {
    may(dir, libc::R_OK | libc::X_OK)
}

/// What went wrong with `path`, in plain words and never as `os error N`.
pub fn error_words(err: &std::io::Error, path: &Path) -> String {
    use std::io::ErrorKind as Kind;
    let name = short_name(path);
    match err.kind() {
        Kind::PermissionDenied => {
            // Often it is the folder that is closed, not the thing in it.
            let folder = path.parent().filter(|dir| dir.is_dir() && !can_write(dir));
            let own = may(path, libc::F_OK) && !may(path, libc::R_OK);
            format!("No access to {}", folder.filter(|_| !own).map_or(name, short_name))
        }
        Kind::NotFound => format!("{name} is not there any more"),
        Kind::StorageFull | Kind::QuotaExceeded => "The disk is full".into(),
        Kind::ReadOnlyFilesystem => format!("{name} is on a drive that can only be read"),
        Kind::InvalidFilename => "This name is too long".into(),
        Kind::FileTooLarge => format!("{name} is too big for this drive"),
        Kind::AlreadyExists => format!("{name} is already there"),
        Kind::DirectoryNotEmpty => format!("{name} is not empty"),
        Kind::IsADirectory => format!("{name} is a folder"),
        Kind::NotADirectory => format!("{name} is not in a folder"),
        Kind::ResourceBusy | Kind::ExecutableFileBusy => format!("{name} is in use"),
        Kind::InvalidData | Kind::UnexpectedEof => format!("{name} is damaged"),
        _ => format!("{name} could not be read or written"),
    }
}

/// Read a directory (blocking — call it from the background executor). `found` is set to the
/// number of items as soon as their names are known; reading what they are takes longer.
pub fn read_dir(path: &Path, found: &AtomicUsize) -> Result<Vec<Entry>, DirError> {
    let rd = match fs::read_dir(path) {
        // The trash is made when the first thing goes there. Until then it is empty.
        Err(e) if e.kind() == std::io::ErrorKind::NotFound && path == trash_dir() => return Ok(Vec::new()),
        rd => rd,
    };
    let rd = rd.map_err(|e| match e.kind() {
        std::io::ErrorKind::PermissionDenied => DirError::PermissionDenied { owner: foreign_owner(path) },
        std::io::ErrorKind::NotFound => DirError::NotFound,
        _ => DirError::Other(format!("{}.", error_words(&e, path))),
    })?;
    let paths: Vec<PathBuf> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
    // What a copy has not finished here is not listed, and what a crash left of it is removed.
    let paths = crate::ops::without_ours(paths);
    found.store(paths.len(), AtomicOrdering::Relaxed);
    Ok(paths.iter().filter_map(|path| Entry::from_path(path)).collect())
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortKey {
    Name,
    Size,
    Modified,
    Type,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct SortSpec {
    pub key: SortKey,
    pub ascending: bool,
    pub folders_first: bool,
}

impl Default for SortSpec {
    fn default() -> Self {
        SortSpec { key: SortKey::Name, ascending: true, folders_first: true }
    }
}

impl SortSpec {
    pub fn compare(&self, a: &Entry, b: &Entry) -> Ordering {
        if self.folders_first && a.is_dir != b.is_dir {
            return if a.is_dir { Ordering::Less } else { Ordering::Greater };
        }
        let by_name = || natural_cmp(&a.name, &b.name);
        let ord = match self.key {
            SortKey::Name => by_name(),
            SortKey::Size => a.size.cmp(&b.size),
            SortKey::Modified => a.modified.cmp(&b.modified),
            SortKey::Type => a.extension().unwrap_or("").cmp(b.extension().unwrap_or("")),
        };
        // header: what is equal stays in order of name, also when the order is turned over.
        if self.ascending { ord } else { ord.reverse() }.then_with(by_name)
    }
}

/// Case-insensitive compare that orders `file2` before `file10`; leading dots are ignored.
pub fn natural_cmp(a: &str, b: &str) -> Ordering {
    let a = a.trim_start_matches('.').to_lowercase();
    let b = b.trim_start_matches('.').to_lowercase();
    let (mut ai, mut bi) = (a.chars().peekable(), b.chars().peekable());
    loop {
        match (ai.peek().copied(), bi.peek().copied()) {
            (None, None) => return Ordering::Equal,
            (None, _) => return Ordering::Less,
            (_, None) => return Ordering::Greater,
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let take = |it: &mut std::iter::Peekable<std::str::Chars>| {
                    let mut n = 0u128;
                    while let Some(d) = it.peek().and_then(|c| c.to_digit(10)) {
                        n = n.saturating_mul(10).saturating_add(d as u128);
                        it.next();
                    }
                    n
                };
                let (na, nb) = (take(&mut ai), take(&mut bi));
                if na != nb {
                    return na.cmp(&nb);
                }
            }
            (Some(x), Some(y)) => {
                if x != y {
                    return x.cmp(&y);
                }
                ai.next();
                bi.next();
            }
        }
    }
}

/// `812B`, `6.8K`, `14K`, `182M`, `1.2G`: one decimal below 10, none above.
pub fn format_size(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["B", "K", "M", "G", "T"];
    if bytes < 1024 {
        return format!("{bytes}B");
    }
    let mut v = bytes as f64;
    let mut u = 0;
    while v >= 1024. && u < UNITS.len() - 1 {
        v /= 1024.;
        u += 1;
    }
    if v >= 9.95 { format!("{v:.0}{}", UNITS[u]) } else { format!("{v:.1}{}", UNITS[u]) }
}

/// `13 Nov 12:47` this year, `13 Nov 2024` otherwise.
pub fn format_mtime(t: Option<SystemTime>) -> String {
    use chrono::{DateTime, Datelike, Local};
    let Some(t) = t else { return "—".into() };
    let dt: DateTime<Local> = t.into();
    if dt.year() == Local::now().year() {
        dt.format("%-d %b %H:%M").to_string()
    } else {
        dt.format("%-d %b %Y").to_string()
    }
}

/// Changed column of the list: `14:20` today, `12 Nov` this year, `Nov 2024` before that.
pub fn format_changed(t: Option<SystemTime>) -> String {
    use chrono::{DateTime, Datelike, Local};
    let Some(t) = t else { return "—".into() };
    let (dt, now): (DateTime<Local>, _) = (t.into(), Local::now());
    if dt.date_naive() == now.date_naive() {
        dt.format("%H:%M").to_string()
    } else if dt.year() == now.year() {
        dt.format("%-d %b").to_string()
    } else {
        dt.format("%b %Y").to_string()
    }
}

/// `4 812`: a count with its thousands apart.
pub fn format_count(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (ix, ch) in digits.chars().enumerate() {
        if ix > 0 && (digits.len() - ix).is_multiple_of(3) {
            out.push(' ');
        }
        out.push(ch);
    }
    out
}

/// `rwxr-xr-x`
pub fn format_perms(mode: u32) -> String {
    let mut s = String::with_capacity(9);
    for shift in [6, 3, 0] {
        let bits = (mode >> shift) & 7;
        s.push(if bits & 4 != 0 { 'r' } else { '-' });
        s.push(if bits & 2 != 0 { 'w' } else { '-' });
        s.push(if bits & 1 != 0 { 'x' } else { '-' });
    }
    s
}

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// XDG trash `files` directory.
pub fn trash_dir() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| home_dir().join(".local/share"))
        .join("Trash/files")
}

/// The note about `path` (where it came from, when it was deleted) that the trash keeps next to
/// it, if `path` itself is an item of the trash.
pub fn trash_note(path: &Path) -> Option<PathBuf> {
    let files = trash_dir();
    if path.parent() != Some(files.as_path()) {
        return None;
    }
    let mut name = path.file_name()?.to_os_string();
    name.push(".trashinfo");
    Some(files.with_file_name("info").join(name))
}

/// Scheme of the virtual "tag view" location: a tab whose `path` is `tag://red` lists every
/// item tagged `red` (see `FmApp::load_active`). It is not a directory on disk.
pub const TAG_SCHEME: &str = "tag://";

/// The virtual location listing everything tagged `name`.
pub fn tag_location(name: &str) -> PathBuf {
    PathBuf::from(format!("{TAG_SCHEME}{name}"))
}

/// The tag a virtual tag-view location shows (`tag://red` → `red`); `None` for real paths.
pub fn tag_of(path: &Path) -> Option<&str> {
    path.to_str()?.strip_prefix(TAG_SCHEME)
}

/// What a tag is called on screen. The stored names predate the colours: they are what the
/// `tags` config file and `tag://` locations use, so they stay.
pub fn tag_label(name: &str) -> &str {
    match name {
        "accent" => "Violet",
        "blue" => "Blue",
        "green" => "Teal",
        "yellow" => "Amber",
        "red" => "Coral",
        other => other,
    }
}

/// `/home/me/src/dots` → `~/src/dots`; a tag view → `Tags › Coral`.
pub fn display_path(path: &Path) -> String {
    if let Some(tag) = tag_of(path) {
        return format!("Tags › {}", tag_label(tag));
    }
    let home = home_dir();
    match path.strip_prefix(&home) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => path.display().to_string(),
    }
}

/// Inverse of `display_path`: expands a leading `~`.
pub fn expand_path(input: &str) -> PathBuf {
    let input = input.trim();
    if input == "~" {
        home_dir()
    } else if let Some(rest) = input.strip_prefix("~/") {
        home_dir().join(rest)
    } else {
        PathBuf::from(input)
    }
}

/// Last path component for tab titles (`/` for the root, `~` for home).
pub fn short_name(path: &Path) -> String {
    if let Some(tag) = tag_of(path) {
        return tag_label(tag).to_string();
    }
    if path == home_dir() {
        return "~".into();
    }
    path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| "/".into())
}

/// A command-line / D-Bus argument as a path: accepts `file://` URIs (percent-decoded),
/// `~`-relative and plain paths.
pub fn path_from_arg(arg: &str) -> PathBuf {
    let Some(rest) = arg.strip_prefix("file://") else { return expand_path(arg) };
    // file://host/path — drop the (normally empty) host part.
    let rest = &rest[rest.find('/').unwrap_or(rest.len())..];
    let bytes = rest.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    use std::os::unix::ffi::OsStringExt;
    PathBuf::from(std::ffi::OsString::from_vec(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn list_formats() {
        assert_eq!(format_size(912), "912B");
        assert_eq!(format_size(6_961), "6.8K");
        assert_eq!(format_size(14_336), "14K");
        assert_eq!(format_size(10_239), "10K");
        assert_eq!(format_size(182 << 20), "182M");
        assert_eq!(format_count(7), "7");
        assert_eq!(format_count(812), "812");
        assert_eq!(format_count(4_812), "4 812");
        assert_eq!(format_count(1_204_812), "1 204 812");
        let now = SystemTime::now();
        assert!(format_changed(Some(now)).contains(':'));
        assert_eq!(format_changed(None), "—");
        assert_eq!(FileType::from_name("justfile", false), FileType::Code);
    }

    #[test]
    fn trash_that_was_never_used_is_empty() {
        let found = AtomicUsize::new(0);
        // The test account may have a trash; then this only checks that it can be read.
        if !trash_dir().exists() {
            assert_eq!(read_dir(&trash_dir(), &found).map(|entries| entries.len()), Ok(0));
        }
        let gone = trash_dir().join("no such folder");
        assert_eq!(read_dir(&gone, &found).map(|entries| entries.len()), Err(DirError::NotFound));
    }

    #[test]
    fn errors_are_said_in_words() {
        let say = |code| error_words(&std::io::Error::from_raw_os_error(code), Path::new("/no such/notes.txt"));
        for code in 1..=140 {
            let text = say(code);
            assert!(!text.is_empty() && !text.contains("os error"), "{code}: {text}");
        }
        assert_eq!(say(libc::EACCES), "No access to notes.txt");
        assert_eq!(say(libc::ENOENT), "notes.txt is not there any more");
        assert_eq!(say(libc::ENOSPC), "The disk is full");
        assert_eq!(say(libc::ENAMETOOLONG), "This name is too long");
        // An error that carries another one says no more than the rest.
        let inner = std::io::Error::other(std::io::Error::from_raw_os_error(5).to_string());
        assert!(!error_words(&inner, Path::new("/a")).contains("os error"));
    }

    #[test]
    fn a_closed_folder_is_named() {
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root may write anywhere
        }
        let dir = std::env::temp_dir().join(format!("ashd-fm-closed-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        assert!(can_write(&dir));
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        assert!(!can_write(&dir) && can_enter(&dir));
        let err = fs::write(dir.join("a"), "x").unwrap_err();
        assert_eq!(error_words(&err, &dir.join("a")), format!("No access to {}", short_name(&dir)));
        fs::remove_dir(&dir).unwrap();
        assert!(!can_write(&dir));
    }

    #[test]
    fn notes_of_the_trash() {
        let trash = trash_dir();
        let note = trash.parent().unwrap().join("info/a b.txt.trashinfo");
        assert_eq!(trash_note(&trash.join("a b.txt")), Some(note));
        // What lies inside a trashed folder has no note of its own.
        assert_eq!(trash_note(&trash.join("dir/a.txt")), None);
        assert_eq!(trash_note(Path::new("/home/me/a.txt")), None);
    }

    #[test]
    fn uri_arguments() {
        assert_eq!(path_from_arg("file:///tmp/a%20b/%D1%84.txt"), PathBuf::from("/tmp/a b/ф.txt"));
        assert_eq!(path_from_arg("file://localhost/etc"), PathBuf::from("/etc"));
        assert_eq!(path_from_arg("/plain/100%"), PathBuf::from("/plain/100%"));
        assert_eq!(path_from_arg("file:///x%2"), PathBuf::from("/x%2"));
    }
}
