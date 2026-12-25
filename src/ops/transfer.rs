//! The transfer engine: scan, copy / move / link with progress, pause, cancel and conflict
//! resolution. Pure std (plus `trash` for displaced folders and `libc` for what std lacks) — no
//! GPUI, so it runs on a plain worker thread and is unit-tested below.
//!
//! Safety rules:
//! - Nothing is overwritten without an explicit `Replace`. That holds when a name gets taken
//!   while the job is at work as well: the question is asked then, about the finished copy.
//! - Nothing has its final name before it is complete. A file is written as
//!   `.ashd-fm.<id>.<name>.part` in the folder it goes to, synced to the disk and renamed. A
//!   folder is built as a whole under such a name, synced and renamed: a tree is there
//!   complete or not at all. Merging into a folder that exists (`Replace` of a folder by a
//!   folder) follows the same rule for each thing that goes into it, one by one.
//! - Stop and failure remove the `.part`; what got its name before that stays.
//! - A job holds a lock (`flock`) on its `.part`. One that nobody holds is left over from a
//!   crash: no listing shows a name of ours (`is_ours`), and the stale ones are removed when a
//!   folder is listed (`without_ours`) or a job starts to fill it.
//! - The source of a move across file systems is deleted only after its copy has its name and
//!   that name is on the disk.
//! - A file that gives way to a `Replace` is kept (`Stash`: hard links in
//!   `.ashd-fm.<id>.replaced/` beside it) until the offer to undo is gone, so that Undo can put
//!   it back. Where that cannot be done (folders were merged, a folder went to the trash, no
//!   hard links, the disk ran full) `Outcome::undoable` is false and nothing is kept.

use std::{
    collections::hash_map::RandomState,
    ffi::{CString, OsStr},
    fs::{self, File, OpenOptions},
    hash::{BuildHasher, Hasher},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
        },
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::{Duration, SystemTime},
};

use super::TransferKind;
use crate::fs_model::{can_write, error_words};

/// Copy buffer: 128 KiB.
const CHUNK: usize = 128 * 1024;

/// Flags shared between the UI and the worker; checked between chunks.
#[derive(Default)]
pub struct Control {
    pub pause: AtomicBool,
    pub cancel: AtomicBool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Resolution {
    Skip,
    /// Auto-rename the incoming item: `name (1).ext`.
    KeepBoth,
    Rename(String),
    Replace,
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub resolution: Resolution,
    pub apply_to_all: bool,
}

/// One side of a conflict.
#[derive(Clone, Debug)]
pub struct FileInfo {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
    pub modified: Option<SystemTime>,
    pub is_dir: bool,
    /// Pixel size, for images.
    pub dims: Option<(usize, usize)>,
}

impl FileInfo {
    pub fn read(path: &Path) -> FileInfo {
        let meta = fs::metadata(path).or_else(|_| fs::symlink_metadata(path)).ok();
        let is_dir = meta.as_ref().is_some_and(|m| m.is_dir());
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let lower = name.to_lowercase();
        let is_image = ["png", "jpg", "jpeg", "gif", "webp", "bmp", "ico", "avif", "tiff"]
            .iter()
            .any(|ext| lower.rsplit_once('.').is_some_and(|(_, e)| e == *ext));
        FileInfo {
            path: path.to_path_buf(),
            name,
            size: meta.as_ref().map(|m| if is_dir { 0 } else { m.len() }).unwrap_or(0),
            modified: meta.as_ref().and_then(|m| m.modified().ok()),
            is_dir,
            dims: if is_image && !is_dir { imagesize::size(path).ok().map(|s| (s.width, s.height)) } else { None },
        }
    }
}

#[derive(Clone, Debug)]
pub struct ConflictInfo {
    /// Incoming item.
    pub src: FileInfo,
    /// What is already in the folder.
    pub dst: FileInfo,
    /// 1-based number of this conflict within the job.
    pub index: usize,
    /// Conflicts still to come after this one.
    pub remaining: usize,
}

/// What a finished transfer did (drives the toast and Undo).
#[derive(Debug, Default)]
pub struct Outcome {
    /// Top-level destination paths that did not exist before.
    pub created: Vec<PathBuf>,
    /// For moves: `(original, new)` of every top-level item that landed on a fresh path.
    pub moved: Vec<(PathBuf, PathBuf)>,
    /// Top-level items transferred.
    pub items: usize,
    pub files: u64,
    pub skipped: usize,
    /// Top-level items that took the place of something (a folder merged into one counts).
    pub replaced: usize,
    /// `(source, destination)` of each of those.
    pub over: Vec<(PathBuf, PathBuf)>,
    /// Files, links and folders that gave way, also inside merged folders.
    pub gave_way: u64,
    /// The files that gave way, kept for Undo. Dropping this deletes them.
    pub kept: Option<Stash>,
    /// False when something gave way that cannot be put back: Undo must not be offered.
    pub undoable: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Stop {
    Cancelled,
    Failed(String),
}

/// The worker's view of the UI.
pub trait Host {
    fn totals(&mut self, bytes: u64, files: u64);
    fn progress(&mut self, bytes: u64, files: u64);
    /// Blocks until the user answers; `None` cancels the job.
    fn conflict(&mut self, conflict: ConflictInfo) -> Option<Reply>;
}

// ── names ────────────────────────────────────────────────────────────────────

/// `("archive", ".tar.gz")`, `("notes", ".md")`, `(".bashrc", "")`; folders have no extension.
pub fn split_ext(name: &str, is_dir: bool) -> (&str, &str) {
    if is_dir {
        return (name, "");
    }
    let lower = name.to_ascii_lowercase();
    for multi in [".tar.gz", ".tar.zst", ".tar.xz", ".tar.bz2"] {
        if lower.ends_with(multi) && name.len() > multi.len() {
            return name.split_at(name.len() - multi.len());
        }
    }
    match name.rfind('.') {
        Some(ix) if ix > 0 => name.split_at(ix),
        _ => (name, ""),
    }
}

/// Keep-both name: `name (1).ext`, `name (2).ext`, …
pub fn numbered_name(name: &str, is_dir: bool, exists: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = split_ext(name, is_dir);
    (1u32..).map(|n| format!("{stem} ({n}){ext}")).find(|c| !exists(c)).unwrap_or_else(|| name.to_string())
}

/// Duplicate-in-place name: `name copy.ext`, `name copy 2.ext`, …
pub fn copy_name(name: &str, is_dir: bool, exists: impl Fn(&str) -> bool) -> String {
    let (stem, ext) = split_ext(name, is_dir);
    let first = format!("{stem} copy{ext}");
    if !exists(&first) {
        return first;
    }
    (2u32..).map(|n| format!("{stem} copy {n}{ext}")).find(|c| !exists(c)).unwrap_or(first)
}

/// New-item name: `untitled`, `untitled 2`, `untitled 3`, …
pub fn unique_name(base: &str, exists: impl Fn(&str) -> bool) -> String {
    if !exists(base) {
        return base.to_string();
    }
    (2u32..).map(|n| format!("{base} {n}")).find(|c| !exists(c)).unwrap_or_else(|| base.to_string())
}

pub fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn exists_in(dir: &Path) -> impl Fn(&str) -> bool + '_ {
    move |name| exists(&dir.join(name))
}

/// True when `dir` is `ancestor` itself or lies inside it (after resolving symlinks).
pub fn is_same_or_descendant(dir: &Path, ancestor: &Path) -> bool {
    let canon = |p: &Path| fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    canon(dir).starts_with(canon(ancestor))
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string())
}

fn fail(path: &Path, err: io::Error) -> Stop {
    Stop::Failed(error_words(&err, path))
}

fn taken(path: &Path) -> Stop {
    Stop::Failed(format!("{} is already there", name_of(path)))
}

/// Total bytes and number of files (symlinks count as files) under `path`, without what a job
/// has not finished there.
pub fn tree_size(path: &Path, ctl: Option<&Control>) -> (u64, u64) {
    let Ok(meta) = fs::symlink_metadata(path) else { return (0, 0) };
    if !meta.is_dir() {
        return (if meta.is_file() { meta.len() } else { 0 }, 1);
    }
    let (mut bytes, mut files) = (0, 0);
    if let Ok(rd) = fs::read_dir(path) {
        for child in rd.flatten() {
            if ctl.is_some_and(|c| c.cancel.load(Ordering::Relaxed)) {
                break;
            }
            if is_ours(&child.file_name()) {
                continue; // a job's, and not complete
            }
            let (b, f) = tree_size(&child.path(), ctl);
            bytes += b;
            files += f;
        }
    }
    (bytes, files)
}

/// Delete a file, symlink or whole folder.
pub fn remove_tree(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() { fs::remove_dir_all(path) } else { fs::remove_file(path) }
}

// ── names of ours ────────────────────────────────────────────────────────────

/// Every name we give to something that is not for the eye begins like this…
const OURS: &str = ".ashd-fm.";
/// …and ends like this for a copy that is not complete yet,
const PART: &str = ".part";
/// or like this for the folder of what a job replaced.
const KEPT: &str = ".replaced";
/// The longest file name the usual file systems take, in bytes.
const NAME_MAX: usize = 255;
/// A symlink of ours cannot be locked. A job has one for a moment, or for as long as the
/// question about its name stays open: after a day it is left over.
const LINK_STALE: Duration = Duration::from_secs(24 * 3600);

/// A name we gave (`.ashd-fm.<id>.<name>.part`, `.ashd-fm.<id>.replaced`): never listed, and
/// removed once no job holds it.
pub fn is_ours(name: &OsStr) -> bool {
    let name = name.as_bytes();
    name.starts_with(OURS.as_bytes()) && (name.ends_with(PART.as_bytes()) || name.ends_with(KEPT.as_bytes()))
}

/// `name` cut to `room` bytes, between two characters.
fn cut(name: &str, room: usize) -> &str {
    let mut end = name.len().min(room);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    &name[..end]
}

/// A name of ours for what will be `name`, another one each time it is asked for.
fn our_name(name: &str, ending: &str) -> String {
    static COUNT: AtomicU64 = AtomicU64::new(0);
    // Every `RandomState` has keys of its own, so two programs do not come to the same names.
    let mut hasher = RandomState::new().build_hasher();
    hasher.write_u32(std::process::id());
    hasher.write_u64(COUNT.fetch_add(1, Ordering::Relaxed));
    let mut n = hasher.finish();
    let mut id = String::new();
    for _ in 0..8 {
        id.push(char::from_digit((n % 36) as u32, 36).unwrap_or('0'));
        n /= 36;
    }
    let name = cut(name, NAME_MAX - OURS.len() - id.len() - 1 - ending.len());
    let dot = if name.is_empty() { "" } else { "." };
    format!("{OURS}{id}{dot}{name}{ending}")
}

/// Take the lock of `file` unless somebody has it. `Err`: there are no locks on this file system.
fn try_lock(file: &File) -> io::Result<bool> {
    // SAFETY: flock only looks at the descriptor, which is open for as long as `file` lives.
    if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }
    let err = io::Error::last_os_error();
    if err.kind() == io::ErrorKind::WouldBlock { Ok(false) } else { Err(err) }
}

/// `path` still is the open `file`, and not gone or something else by now.
fn same_file(file: &File, path: &Path) -> bool {
    match (file.metadata(), fs::symlink_metadata(path)) {
        (Ok(open), Ok(named)) => open.dev() == named.dev() && open.ino() == named.ino(),
        _ => false,
    }
}

/// Make a file or folder of ours in `folder` and lock it: the lock tells everyone that a job is
/// at work on it. It is private until it is complete.
fn make_ours(folder: &Path, name: &str, ending: &str, dir: bool) -> io::Result<(PathBuf, File)> {
    for _ in 0..16 {
        let path = folder.join(our_name(name, ending));
        let made = if dir {
            fs::DirBuilder::new().mode(0o700).create(&path).and_then(|()| File::open(&path))
        } else {
            OpenOptions::new().write(true).create_new(true).mode(0o600).open(&path)
        };
        let file = match made {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                let _ = fs::remove_dir(&path);
                return Err(e);
            }
        };
        // A sweep that looked between the making and the locking took it for left over and
        // removes it: then this is another's, or gone. Make one more.
        if !matches!(try_lock(&file), Ok(false)) && same_file(&file, &path) {
            return Ok((path, file));
        }
    }
    Err(io::Error::other("no free name"))
}

/// Remove something of ours, also a tree with folders that are closed to writing.
fn remove_ours(path: &Path) -> io::Result<()> {
    fn open_up(dir: &Path) {
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
        for child in fs::read_dir(dir).into_iter().flatten().flatten() {
            if child.file_type().is_ok_and(|kind| kind.is_dir()) {
                open_up(&child.path());
            }
        }
    }
    if !fs::symlink_metadata(path)?.is_dir() {
        return fs::remove_file(path);
    }
    fs::remove_dir_all(path).or_else(|_| {
        open_up(path);
        fs::remove_dir_all(path)
    })
}

/// Remove `path`, a name of ours, if no job holds it any more. True when it is gone.
fn remove_if_stale(path: &Path) -> bool {
    let Ok(meta) = fs::symlink_metadata(path) else { return false };
    if !meta.is_file() && !meta.is_dir() {
        let old = meta.modified().ok().and_then(|at| at.elapsed().ok()).is_some_and(|age| age > LINK_STALE);
        return old && fs::remove_file(path).is_ok();
    }
    let Ok(file) = OpenOptions::new().read(true).custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK).open(path) else {
        return false;
    };
    // With the lock it is ours for as long as `file` is open: who made it and has not locked it
    // yet finds out and makes another (`make_ours`).
    matches!(try_lock(&file), Ok(true)) && same_file(&file, path) && remove_ours(path).is_ok()
}

/// Remove what crashed jobs left in `dir`.
fn sweep(dir: &Path) {
    for child in fs::read_dir(dir).into_iter().flatten().flatten() {
        if is_ours(&child.file_name()) {
            remove_if_stale(&child.path());
        }
    }
}

/// What a folder holds, without the names of ours. Those that no job holds any more are left
/// over from a crash: they are removed, in the background.
pub fn without_ours(paths: Vec<PathBuf>) -> Vec<PathBuf> {
    let (ours, rest): (Vec<PathBuf>, Vec<PathBuf>) =
        paths.into_iter().partition(|path| path.file_name().is_some_and(is_ours));
    if !ours.is_empty() {
        let _ = std::thread::Builder::new().name("fm-sweep".into()).spawn(move || {
            for path in &ours {
                remove_if_stale(path);
            }
        });
    }
    rest
}

/// Something of ours under a `.part` name beside the place it is made for. Removed when
/// dropped, unless it was `placed` by then.
#[derive(Debug)]
struct Part {
    path: PathBuf,
    /// Open for its lock (and for writing, if it is a file). A symlink has none.
    file: Option<File>,
    placed: bool,
}

impl Part {
    fn folder_of(dst: &Path) -> &Path {
        dst.parent().unwrap_or(Path::new("/"))
    }

    /// An empty file, open for writing.
    fn file(dst: &Path) -> io::Result<Part> {
        let (path, file) = make_ours(Part::folder_of(dst), &name_of(dst), PART, false)?;
        Ok(Part { path, file: Some(file), placed: false })
    }

    /// An empty folder.
    fn dir(dst: &Path) -> io::Result<Part> {
        let (path, file) = make_ours(Part::folder_of(dst), &name_of(dst), PART, true)?;
        Ok(Part { path, file: Some(file), placed: false })
    }

    /// A symlink to `target`.
    fn link(target: &Path, dst: &Path) -> io::Result<Part> {
        for _ in 0..16 {
            let path = Part::folder_of(dst).join(our_name(&name_of(dst), PART));
            match symlink(target, &path) {
                Ok(()) => return Ok(Part { path, file: None, placed: false }),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::Error::other("no free name"))
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if !self.placed {
            let _ = remove_ours(&self.path);
        }
    }
}

/// What a job replaced, kept beside it for Undo: hard links in a folder of ours in the folder
/// the job filled, so they take no room of their own and are on the same file system.
/// Dropping it deletes what is kept: do that when the offer to undo is gone.
#[derive(Debug)]
pub struct Stash {
    dir: PathBuf,
    /// Open for its lock, like a `.part`.
    _lock: File,
    /// `(kept as, was at)`.
    items: Vec<(PathBuf, PathBuf)>,
}

impl Stash {
    fn new(dest_dir: &Path) -> io::Result<Stash> {
        let (dir, lock) = make_ours(dest_dir, "", KEPT, true)?;
        Ok(Stash { dir, _lock: lock, items: Vec::new() })
    }

    /// Keep what is at `place` (not a folder), which is about to give way.
    fn keep(&mut self, place: &Path) -> io::Result<()> {
        if self.items.iter().any(|(_, at)| at == place) {
            // Twice in one job: Undo would have to know the order. It is not worth it.
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let aside = self.dir.join(cut(&format!("{}.{}", self.items.len() + 1, name_of(place)), NAME_MAX));
        hard_link(place, &aside)?;
        self.items.push((aside, place.to_path_buf()));
        Ok(())
    }

    /// `place` did not give way after all.
    fn forget(&mut self, place: &Path) {
        if self.items.last().is_some_and(|(_, at)| at == place)
            && let Some((aside, _)) = self.items.pop()
        {
            let _ = fs::remove_file(aside);
        }
    }

    /// Where the kept things were.
    pub fn places(&self) -> impl Iterator<Item = &Path> {
        self.items.iter().map(|(_, place)| place.as_path())
    }

    /// Put everything back where it was. With `swap`, what took a place was a copy: it goes
    /// into the keep in its turn and is deleted with it. Without, it has left by now (a move
    /// that went back); where it has not, what was kept comes back beside it as `name (1)`.
    pub fn put_back(&mut self, swap: bool) -> Result<usize, String> {
        let mut back = 0;
        while let Some((aside, place)) = self.items.pop() {
            let words = |e: io::Error| error_words(&e, &place);
            if swap && exists(&place) {
                match rename_with(&aside, &place, libc::RENAME_EXCHANGE) {
                    Err(e) if no_such_rename(&e) => {
                        let gone = self.dir.join(our_name("", PART));
                        rename_new(&place, &gone).and_then(|()| rename_new(&aside, &place)).map_err(words)?;
                    }
                    swapped => swapped.map_err(words)?,
                }
            } else {
                match rename_new(&aside, &place) {
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        let folder = place.parent().unwrap_or(Path::new("/"));
                        let beside = folder.join(numbered_name(&name_of(&place), false, exists_in(folder)));
                        rename_new(&aside, &beside).map_err(words)?;
                    }
                    moved => moved.map_err(words)?,
                }
            }
            back += 1;
        }
        Ok(back)
    }
}

impl Drop for Stash {
    fn drop(&mut self) {
        let _ = remove_ours(&self.dir);
    }
}

// ── the disk ─────────────────────────────────────────────────────────────────

#[cfg(test)]
thread_local! {
    /// Tests: the disk is full after this many more bytes.
    static ROOM: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// Tests: the room there is once a job has let go of what it kept (see `Engine::make_room`).
    static ROOM_FREED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
    /// Tests: what is under this folder is on a file system of its own, so no rename crosses
    /// its border.
    static OTHER_DISK: std::cell::RefCell<Option<PathBuf>> = const { std::cell::RefCell::new(None) };
    /// Tests: this file system has no hard links.
    static NO_LINKS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn write_some(out: &mut File, data: &[u8]) -> io::Result<usize> {
    #[cfg(test)]
    if let Some(room) = ROOM.get() {
        if room == 0 {
            return Err(io::Error::from_raw_os_error(libc::ENOSPC));
        }
        let n = data.len().min(room as usize);
        ROOM.set(Some(room - n as u64));
        return out.write(&data[..n]);
    }
    out.write(data)
}

fn hard_link(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(test)]
    if NO_LINKS.get() {
        return Err(io::Error::from_raw_os_error(libc::EPERM));
    }
    fs::hard_link(from, to)
}

/// A sync the file system does not know of is no failure; one that fails is.
fn synced(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP)) => Ok(()),
        result => result,
    }
}

/// Everything written to the file system of `file` is on the disk when this returns.
fn sync_fs(file: &File) -> io::Result<()> {
    // SAFETY: syncfs only looks at the descriptor, which is open for as long as `file` lives.
    if unsafe { libc::syncfs(file.as_raw_fd()) } == 0 { Ok(()) } else { Err(io::Error::last_os_error()) }
}

fn rename_with(from: &Path, to: &Path, flags: libc::c_uint) -> io::Result<()> {
    #[cfg(test)]
    if OTHER_DISK.with_borrow(|disk| disk.as_ref().is_some_and(|disk| from.starts_with(disk) != to.starts_with(disk))) {
        return Err(io::Error::from_raw_os_error(libc::EXDEV));
    }
    let c_path = |path: &Path| CString::new(path.as_os_str().as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput));
    let (from, to) = (c_path(from)?, c_path(to)?);
    // SAFETY: both are NUL-terminated strings that live through the call.
    match unsafe { libc::renameat2(libc::AT_FDCWD, from.as_ptr(), libc::AT_FDCWD, to.as_ptr(), flags) } {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

/// The file system has no such kind of rename.
fn no_such_rename(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::EINVAL | libc::ENOSYS | libc::EOPNOTSUPP))
}

/// Rename that replaces a file that is at `to`.
fn rename_over(from: &Path, to: &Path) -> io::Result<()> {
    rename_with(from, to, 0)
}

/// Rename that replaces nothing: `AlreadyExists` when `to` is taken.
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    match rename_with(from, to, libc::RENAME_NOREPLACE) {
        // Where the file system cannot do it in one step, look first: the best there is.
        Err(e) if no_such_rename(&e) && exists(to) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(e) if no_such_rename(&e) => rename_over(from, to),
        result => result,
    }
}

/// Put the folder `from` where the file `to` is. The file is gone then.
fn rename_over_file(from: &Path, to: &Path) -> io::Result<()> {
    match rename_with(from, to, libc::RENAME_EXCHANGE) {
        // The file has the name of the folder now.
        Ok(()) => fs::remove_file(from),
        Err(e) if no_such_rename(&e) => fs::remove_file(to).and_then(|()| rename_new(from, to)),
        Err(e) => Err(e),
    }
}

/// Give a copied folder the mode and time of its original.
fn finish_dir(dir: &Path, meta: &fs::Metadata) {
    let _ = fs::set_permissions(dir, meta.permissions());
    if let (Ok(mtime), Ok(dir)) = (meta.modified(), File::open(dir)) {
        let _ = dir.set_modified(mtime);
    }
}

fn is_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

// ── engine ───────────────────────────────────────────────────────────────────

/// A complete copy under its `.part` name, on its way to its place.
struct Pending {
    part: Part,
    /// The original, deleted once the copy is in place: a move across file systems.
    source: Option<PathBuf>,
}

/// Why an item did not get to its place.
enum Hit {
    Stop(Stop),
    /// The name got taken, and nobody said that what has it may give way. With the finished
    /// copy, if one was made: it waits for another name.
    Taken(Option<Pending>),
}

impl From<Stop> for Hit {
    fn from(stop: Stop) -> Hit {
        Hit::Stop(stop)
    }
}

/// Why a rename did not happen.
enum Placing {
    Taken,
    /// The place is on another file system: this takes a copy.
    OtherDisk,
    Stop(Stop),
}

struct Engine<'a> {
    ctl: &'a Control,
    host: &'a mut dyn Host,
    bytes: u64,
    files: u64,
    buf: Vec<u8>,
    /// The folder the job fills. What gives way right in it is kept in a folder of ours there.
    dest: PathBuf,
    kept: Option<Stash>,
    /// Something gave way that Undo cannot put back: nothing is kept from here on.
    for_good: bool,
    /// How many files, links and folders gave way.
    replaced: u64,
}

impl<'a> Engine<'a> {
    fn new(ctl: &'a Control, host: &'a mut dyn Host, dest: &Path) -> Self {
        Engine { ctl, host, bytes: 0, files: 0, buf: vec![0; CHUNK], dest: dest.to_path_buf(), kept: None, for_good: false, replaced: 0 }
    }

    /// Honour pause (sleeping) and cancel.
    fn checkpoint(&self) -> Result<(), Stop> {
        loop {
            if self.ctl.cancel.load(Ordering::Relaxed) {
                return Err(Stop::Cancelled);
            }
            if !self.ctl.pause.load(Ordering::Relaxed) {
                return Ok(());
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }

    fn report(&mut self) {
        self.host.progress(self.bytes, self.files);
    }

    /// Keep the file at `place`, which is about to give way, so that Undo can put it back.
    /// Where that cannot be done the job cannot be undone, and keeps nothing.
    fn keep(&mut self, place: &Path) {
        if self.for_good {
            return;
        }
        let stash = match self.kept.take() {
            Some(stash) => Ok(stash),
            None => Stash::new(&self.dest),
        };
        match stash.and_then(|mut stash| stash.keep(place).map(|()| stash)) {
            Ok(stash) => self.kept = Some(stash),
            Err(_) => self.for_good = true,
        }
    }

    /// From here on the job cannot be undone: let go of what was kept for that.
    fn give_up(&mut self) {
        self.kept = None;
        self.for_good = true;
    }

    /// The disk is full. What is kept for Undo is in the way of what the user asked for: let go
    /// of it. True when that made room.
    fn make_room(&mut self) -> bool {
        if self.kept.is_none() {
            return false;
        }
        self.give_up();
        #[cfg(test)]
        ROOM.set(ROOM_FREED.take());
        true
    }

    /// A folder is in the way of a `Replace` and is not merged into: it goes to the trash (it
    /// may hold a lot).
    fn displace(&mut self, dst: &Path) -> Result<(), Stop> {
        trash::delete(dst).map_err(|e| Stop::Failed(super::trash_words(&e, dst)))?;
        self.give_up();
        self.replaced += 1;
        Ok(())
    }

    /// Copy the bytes of `input` to `output`. The paths are for the words of a failure.
    fn pump(&mut self, input: (&mut File, &Path), output: (&mut File, &Path)) -> Result<(), Stop> {
        let mut buf = std::mem::take(&mut self.buf);
        let result = (|| -> Result<(), Stop> {
            loop {
                self.checkpoint()?;
                let n = match input.0.read(&mut buf) {
                    Ok(0) => return Ok(()),
                    Ok(n) => n,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(fail(input.1, e)),
                };
                let mut written = 0;
                while written < n {
                    match write_some(output.0, &buf[written..n]) {
                        Ok(0) => return Err(fail(output.1, io::ErrorKind::WriteZero.into())),
                        Ok(more) => written += more,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                        Err(e) if e.kind() == io::ErrorKind::StorageFull && self.make_room() => {}
                        Err(e) => return Err(fail(output.1, e)),
                    }
                }
                self.bytes += n as u64;
                self.report();
            }
        })();
        self.buf = buf;
        result
    }

    /// Fill the new, open `out` with what the file `src` holds, and give it its mode and time.
    fn write_file(&mut self, src: &Path, meta: &fs::Metadata, out: (&mut File, &Path)) -> Result<(), Stop> {
        let mut input = File::open(src).map_err(|e| fail(src, e))?;
        self.pump((&mut input, src), (&mut *out.0, out.1))?;
        let _ = out.0.set_permissions(meta.permissions());
        if let Ok(mtime) = meta.modified() {
            let _ = out.0.set_modified(mtime);
        }
        Ok(())
    }

    /// Copy what is in the folder `src` into `into`, a folder of ours that nobody sees yet:
    /// plainly, under the names it has.
    fn fill(&mut self, src: &Path, into: &Path) -> Result<(), Stop> {
        for child in fs::read_dir(src).map_err(|e| fail(src, e))? {
            let child = child.map_err(|e| fail(src, e))?;
            if is_ours(&child.file_name()) {
                continue; // another job's, and not complete
            }
            self.checkpoint()?;
            let (from, to) = (child.path(), into.join(child.file_name()));
            let meta = fs::symlink_metadata(&from).map_err(|e| fail(&from, e))?;
            let kind = meta.file_type();
            if kind.is_dir() {
                fs::create_dir(&to).map_err(|e| fail(&to, e))?;
                self.fill(&from, &to)?;
                finish_dir(&to, &meta);
                continue;
            }
            if kind.is_symlink() {
                let link = fs::read_link(&from).map_err(|e| fail(&from, e))?;
                symlink(link, &to).map_err(|e| fail(&to, e))?;
            } else if kind.is_file() {
                let mut out = OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(meta.mode() & 0o777)
                    .open(&to)
                    .map_err(|e| fail(&to, e))?;
                self.write_file(&from, &meta, (&mut out, &to))?;
            }
            // Sockets, fifos and devices are not copied.
            self.files += 1;
            self.report();
        }
        Ok(())
    }

    /// Make a complete copy of `src` under a name of ours beside `dst`, and have it on the disk.
    /// `None` for what is not copied: sockets, fifos and devices.
    fn copy_beside(&mut self, src: &Path, dst: &Path) -> Result<Option<Part>, Stop> {
        let meta = fs::symlink_metadata(src).map_err(|e| fail(src, e))?;
        let kind = meta.file_type();
        let part = if kind.is_symlink() {
            let link = fs::read_link(src).map_err(|e| fail(src, e))?;
            Part::link(&link, dst).map_err(|e| fail(dst, e))?
        } else if kind.is_dir() {
            let part = Part::dir(dst).map_err(|e| fail(dst, e))?;
            self.fill(src, &part.path)?;
            finish_dir(&part.path, &meta);
            // One sync for the whole tree, not one for each file in it.
            synced(part.file.as_ref().map_or(Ok(()), sync_fs)).map_err(|e| fail(dst, e))?;
            return Ok(Some(part));
        } else if kind.is_file() {
            let mut part = Part::file(dst).map_err(|e| fail(dst, e))?;
            if let Some(out) = part.file.as_mut() {
                self.write_file(src, &meta, (&mut *out, dst))?;
                synced(out.sync_all()).map_err(|e| fail(dst, e))?;
            }
            part
        } else {
            self.files += 1;
            self.report();
            return Ok(None);
        };
        self.files += 1;
        self.report();
        Ok(Some(part))
    }

    /// Rename the complete `from` to `to`, on one file system. With `replace`, what is at `to`
    /// gives way: a file is kept for Undo where that can be done, a folder goes to the trash.
    /// A folder onto a folder is `Taken`: the caller merges them.
    fn put(&mut self, from: &Path, to: &Path, replace: bool) -> Result<(), Placing> {
        let failed = |e: io::Error| {
            if e.raw_os_error() == Some(libc::EXDEV) {
                return Placing::OtherDisk;
            }
            // The folder it goes to may be the closed one, and a name of ours says nothing.
            let ours = from.file_name().is_some_and(is_ours);
            Placing::Stop(fail(if ours || to.parent().is_some_and(|dir| !can_write(dir)) { to } else { from }, e))
        };
        for _ in 0..4 {
            match rename_new(from, to) {
                Ok(()) => return Ok(()),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(failed(e)),
            }
            if !replace {
                return Err(Placing::Taken);
            }
            let Ok(old) = fs::symlink_metadata(to) else { continue };
            let folder = is_dir(from);
            if old.is_dir() {
                if folder {
                    return Err(Placing::Taken);
                }
                self.displace(to).map_err(Placing::Stop)?;
                continue;
            }
            self.keep(to);
            let renamed = if folder { rename_over_file(from, to) } else { rename_over(from, to) };
            if let Err(e) = renamed {
                if let Some(stash) = self.kept.as_mut() {
                    stash.forget(to);
                }
                return Err(failed(e));
            }
            self.replaced += 1;
            return Ok(());
        }
        Err(Placing::Taken)
    }

    /// Give a finished copy its name.
    fn finish(&mut self, mut pending: Pending, dst: &Path, replace: bool) -> Result<(), Hit> {
        self.checkpoint()?;
        match self.move_item(&pending.part.path, dst, replace, false) {
            Ok(()) => {
                pending.part.placed = true;
                match pending.source.take() {
                    Some(src) => Ok(self.drop_source(&src, dst)?),
                    None => Ok(()),
                }
            }
            Err(Hit::Taken(_)) => Err(Hit::Taken(Some(pending))),
            Err(stop) => Err(stop),
        }
    }

    /// The copy of `src` is at `dst`. Have its name on the disk as well, then delete the original.
    fn drop_source(&mut self, src: &Path, dst: &Path) -> Result<(), Stop> {
        if let Some(folder) = dst.parent().and_then(|folder| File::open(folder).ok()) {
            // A folder may have been merged into one that was there: that takes the whole disk.
            let on_disk = if is_dir(dst) { sync_fs(&folder) } else { folder.sync_all() };
            synced(on_disk).map_err(|e| fail(dst, e))?;
        }
        remove_tree(src).map_err(|e| {
            let why = error_words(&e, src);
            Stop::Failed(format!("{} was copied, but the original is still there. {why}", name_of(src)))
        })
    }

    /// Copy a file, symlink or folder tree to `dst`. Without `replace`, `dst` must not exist.
    fn copy_item(&mut self, src: &Path, dst: &Path, replace: bool) -> Result<(), Hit> {
        self.checkpoint()?;
        if replace && is_dir(src) && is_dir(dst) {
            // A folder is not replaced by a folder: what is inside goes into it, one by one.
            self.give_up();
            let meta = fs::symlink_metadata(src).map_err(|e| fail(src, e))?;
            for child in fs::read_dir(src).map_err(|e| fail(src, e))? {
                let child = child.map_err(|e| fail(src, e))?;
                if !is_ours(&child.file_name()) {
                    self.copy_item(&child.path(), &dst.join(child.file_name()), true)?;
                }
            }
            finish_dir(dst, &meta);
            return Ok(());
        }
        match self.copy_beside(src, dst)? {
            Some(part) => self.finish(Pending { part, source: None }, dst, replace),
            None => Ok(()),
        }
    }

    /// Move `src` to `dst`: a rename, or a copy and a delete where that is another file system.
    /// `count`: these are files of the job, and not a finished copy of ours going to its place.
    fn move_item(&mut self, src: &Path, dst: &Path, replace: bool, count: bool) -> Result<(), Hit> {
        self.checkpoint()?;
        // Once more when a folder turns up in the place of a folder: that is a merge then.
        for _ in 0..4 {
            if replace && is_dir(src) && is_dir(dst) {
                self.give_up();
                for child in fs::read_dir(src).map_err(|e| fail(src, e))? {
                    let child = child.map_err(|e| fail(src, e))?;
                    self.move_item(&child.path(), &dst.join(child.file_name()), true, count)?;
                }
                let _ = fs::remove_dir(src);
                return Ok(());
            }
            let (bytes, files) = if count { tree_size(src, None) } else { (0, 0) };
            match self.put(src, dst, replace) {
                Ok(()) => {
                    self.bytes += bytes;
                    self.files += files;
                    self.report();
                    return Ok(());
                }
                Err(Placing::Taken) if replace => {}
                Err(Placing::Taken) => return Err(Hit::Taken(None)),
                Err(Placing::OtherDisk) => {
                    return match self.copy_beside(src, dst)? {
                        Some(part) => self.finish(Pending { part, source: Some(src.to_path_buf()) }, dst, replace),
                        None => Ok(self.drop_source(src, dst)?),
                    };
                }
                Err(Placing::Stop(stop)) => return Err(Hit::Stop(stop)),
            }
        }
        Err(Hit::Stop(taken(dst)))
    }

    fn link_item(&mut self, src: &Path, dst: &Path, replace: bool) -> Result<(), Hit> {
        let part = Part::link(src, dst).map_err(|e| fail(dst, e))?;
        self.files += 1;
        self.report();
        self.finish(Pending { part, source: None }, dst, replace)
    }
}

/// What to do when the name an item goes to is taken.
#[derive(Clone, Copy, PartialEq, Eq)]
enum WhenTaken {
    Ask,
    /// A name we picked: pick the next one. `name copy`, …
    CopyName,
    /// … or `name (1)`.
    Numbered,
}

/// Run a whole job on the calling thread.
pub fn run_transfer(
    sources: &[PathBuf],
    dest_dir: &Path,
    kind: TransferKind,
    ctl: &Control,
    host: &mut dyn Host,
) -> Result<Outcome, Stop> {
    if !dest_dir.is_dir() {
        return Err(Stop::Failed(format!("{} is not a folder", dest_dir.display())));
    }
    let dest_canon = fs::canonicalize(dest_dir).map_err(|e| fail(dest_dir, e))?;
    let verb = match kind {
        TransferKind::Copy => "copy",
        TransferKind::Move => "move",
        TransferKind::Link => "link",
    };

    // Pre-flight: every source exists, and no folder goes into itself.
    for src in sources {
        let meta = fs::symlink_metadata(src).map_err(|_| Stop::Failed(format!("{} no longer exists", name_of(src))))?;
        if kind != TransferKind::Link && meta.is_dir() && is_same_or_descendant(&dest_canon, src) {
            return Err(Stop::Failed(format!("Can't {verb} “{}” into itself", name_of(src))));
        }
    }

    // What a job that crashed left here is in the way of the room this one needs.
    sweep(dest_dir);

    // Scan for totals.
    let (mut total_bytes, mut total_files) = (0, 0);
    for src in sources {
        if ctl.cancel.load(Ordering::Relaxed) {
            return Err(Stop::Cancelled);
        }
        if kind == TransferKind::Link {
            total_files += 1;
        } else {
            let (b, f) = tree_size(src, Some(ctl));
            total_bytes += b;
            total_files += f;
        }
    }
    host.totals(total_bytes, total_files);

    let in_dest = |src: &Path| src.parent().and_then(|p| fs::canonicalize(p).ok()).as_deref() == Some(&*dest_canon);
    let collides = |src: &Path| !in_dest(src) && src.file_name().is_some_and(|n| exists(&dest_dir.join(n)));

    let mut engine = Engine::new(ctl, host, dest_dir);
    let mut outcome = Outcome::default();
    let mut sticky: Option<Resolution> = None;
    let mut asked = 0;
    let mut skipped_files = 0;

    for (ix, src) in sources.iter().enumerate() {
        engine.checkpoint()?;
        let Some(name) = src.file_name().map(|n| n.to_string_lossy().to_string()) else { continue };
        let is_dir = fs::symlink_metadata(src).is_ok_and(|m| m.is_dir());
        let mut dst = dest_dir.join(&name);
        let mut replace = false;
        let mut when_taken = WhenTaken::Ask;
        let mut counted = false;
        // The finished copy of this item, when its name got taken while it was made.
        let mut pending: Option<Pending> = None;

        let mut name_taken = if in_dest(src) {
            if kind == TransferKind::Move {
                // Already there.
                outcome.skipped += 1;
                continue;
            }
            // Duplicate in place: never ask.
            when_taken = WhenTaken::CopyName;
            true
        } else {
            exists(&dst)
        };

        let done = loop {
            if name_taken {
                match when_taken {
                    WhenTaken::CopyName => dst = dest_dir.join(copy_name(&name, is_dir, exists_in(dest_dir))),
                    WhenTaken::Numbered => dst = dest_dir.join(numbered_name(&name, is_dir, exists_in(dest_dir))),
                    WhenTaken::Ask => {
                        let mut resolution = sticky.clone();
                        let skip = loop {
                            let current = match resolution.take() {
                                Some(r) => r,
                                None => {
                                    if !counted {
                                        asked += 1;
                                        counted = true;
                                    }
                                    let conflict = ConflictInfo {
                                        src: FileInfo::read(src),
                                        dst: FileInfo::read(&dst),
                                        index: asked,
                                        remaining: sources[ix + 1..].iter().filter(|s| collides(s)).count(),
                                    };
                                    let Some(reply) = engine.host.conflict(conflict) else { return Err(Stop::Cancelled) };
                                    engine.checkpoint()?;
                                    if reply.apply_to_all && !matches!(reply.resolution, Resolution::Rename(_)) {
                                        sticky = Some(reply.resolution.clone());
                                    }
                                    reply.resolution
                                }
                            };
                            match current {
                                Resolution::Skip => break true,
                                Resolution::KeepBoth => {
                                    dst = dest_dir.join(numbered_name(&name, is_dir, exists_in(dest_dir)));
                                    when_taken = WhenTaken::Numbered;
                                    break false;
                                }
                                Resolution::Rename(new_name) => {
                                    let new_name = new_name.trim().to_string();
                                    if new_name.is_empty() || new_name.contains('/') || new_name == "." || new_name == ".." {
                                        continue; // ask again
                                    }
                                    dst = dest_dir.join(new_name);
                                    if !exists(&dst) {
                                        break false;
                                    }
                                    // Taken as well: ask again, about the new name.
                                }
                                Resolution::Replace => {
                                    replace = exists(&dst);
                                    break false;
                                }
                            }
                        };
                        if skip {
                            break false;
                        }
                    }
                }
            }
            let result = match (pending.take(), kind) {
                (Some(copy), _) => engine.finish(copy, &dst, replace),
                (None, TransferKind::Copy) => engine.copy_item(src, &dst, replace),
                (None, TransferKind::Move) => engine.move_item(src, &dst, replace, true),
                (None, TransferKind::Link) => engine.link_item(src, &dst, replace),
            };
            match result {
                Ok(()) => break true,
                Err(Hit::Stop(stop)) => return Err(stop),
                // Something else got the name while this was on its way: that is a conflict
                // like any other, and what is finished waits for the answer.
                Err(Hit::Taken(copy)) => {
                    pending = copy;
                    replace = false;
                    name_taken = true;
                }
            }
        };

        if !done {
            outcome.skipped += 1;
            let (b, f) = if kind == TransferKind::Link { (0, 1) } else { tree_size(src, None) };
            // A copy that was made and is dropped now has been counted already.
            if pending.is_none() {
                engine.bytes += b;
                engine.files += f;
            }
            skipped_files += f;
            engine.report();
            continue;
        }
        outcome.items += 1;
        if replace {
            outcome.replaced += 1;
            outcome.over.push((src.clone(), dst));
        } else {
            outcome.created.push(dst.clone());
            if kind == TransferKind::Move {
                outcome.moved.push((src.clone(), dst));
            }
        }
    }
    outcome.files = engine.files - skipped_files;
    engine.report();
    outcome.gave_way = engine.replaced;
    outcome.undoable = !engine.for_good;
    outcome.kept = engine.kept.take();
    Ok(outcome)
}

/// Undo of a move: put `to` back at `from` (skipped when `from` is taken again).
pub fn move_back(pairs: &[(PathBuf, PathBuf)]) -> Result<usize, String> {
    struct Quiet;
    impl Host for Quiet {
        fn totals(&mut self, _: u64, _: u64) {}
        fn progress(&mut self, _: u64, _: u64) {}
        fn conflict(&mut self, _: ConflictInfo) -> Option<Reply> {
            None
        }
    }
    let ctl = Control::default();
    let mut quiet = Quiet;
    let mut engine = Engine::new(&ctl, &mut quiet, Path::new("/"));
    engine.for_good = true;
    let mut restored = 0;
    for (from, to) in pairs {
        if exists(from) || !exists(to) {
            continue;
        }
        match engine.move_item(to, from, false, true) {
            Ok(()) => restored += 1,
            // Taken again at the last moment: it stays where it is.
            Err(Hit::Taken(_)) => {}
            Err(Hit::Stop(Stop::Failed(msg))) => return Err(msg),
            Err(Hit::Stop(Stop::Cancelled)) => break,
        }
    }
    Ok(restored)
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use super::*;

    struct TestHost {
        replies: VecDeque<Reply>,
        conflicts: Vec<ConflictInfo>,
        totals: (u64, u64),
        last: (u64, u64),
    }

    impl TestHost {
        fn new(replies: Vec<Reply>) -> Self {
            TestHost { replies: replies.into(), conflicts: Vec::new(), totals: (0, 0), last: (0, 0) }
        }
    }

    impl Host for TestHost {
        fn totals(&mut self, bytes: u64, files: u64) {
            self.totals = (bytes, files);
        }
        fn progress(&mut self, bytes: u64, files: u64) {
            self.last = (bytes, files);
        }
        fn conflict(&mut self, conflict: ConflictInfo) -> Option<Reply> {
            self.conflicts.push(conflict);
            self.replies.pop_front()
        }
    }

    fn reply(resolution: Resolution, apply_to_all: bool) -> Reply {
        Reply { resolution, apply_to_all }
    }

    /// Fresh scratch directory, removed on drop.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("fm-test-{}-{tag}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
        fn path(&self, rel: &str) -> PathBuf {
            self.0.join(rel)
        }
        fn dir(&self, rel: &str) -> PathBuf {
            let p = self.path(rel);
            fs::create_dir_all(&p).unwrap();
            p
        }
        fn file(&self, rel: &str, content: &str) -> PathBuf {
            let p = self.path(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(&p, content).unwrap();
            p
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn run(sources: &[PathBuf], dest: &Path, kind: TransferKind, host: &mut TestHost) -> Result<Outcome, Stop> {
        run_transfer(sources, dest, kind, &Control::default(), host)
    }

    #[test]
    fn splits_extensions() {
        assert_eq!(split_ext("notes.md", false), ("notes", ".md"));
        assert_eq!(split_ext("dots.tar.zst", false), ("dots", ".tar.zst"));
        assert_eq!(split_ext(".bashrc", false), (".bashrc", ""));
        assert_eq!(split_ext("Makefile", false), ("Makefile", ""));
        assert_eq!(split_ext("v1.2", true), ("v1.2", ""));
        assert_eq!(split_ext("фото.JPG", false), ("фото", ".JPG"));
    }

    #[test]
    fn keep_both_names() {
        let taken = ["palette.png", "palette (1).png"];
        let exists = |n: &str| taken.contains(&n);
        assert_eq!(numbered_name("palette.png", false, exists), "palette (2).png");
        assert_eq!(numbered_name("src", true, |_| false), "src (1)");
        assert_eq!(numbered_name("a.tar.gz", false, |_| false), "a (1).tar.gz");
    }

    #[test]
    fn copy_names() {
        assert_eq!(copy_name("a.txt", false, |_| false), "a copy.txt");
        let taken = ["a copy.txt", "a copy 2.txt"];
        assert_eq!(copy_name("a.txt", false, |n| taken.contains(&n)), "a copy 3.txt");
        assert_eq!(copy_name("dir.d", true, |_| false), "dir.d copy");
    }

    #[test]
    fn unique_names() {
        assert_eq!(unique_name("untitled", |_| false), "untitled");
        let taken = ["untitled", "untitled 2"];
        assert_eq!(unique_name("untitled", |n| taken.contains(&n)), "untitled 3");
        assert_eq!(unique_name("untitled folder", |n| n == "untitled folder"), "untitled folder 2");
    }

    #[test]
    fn descendant_check() {
        let s = Scratch::new("desc");
        let a = s.dir("a");
        let inner = s.dir("a/b/c");
        let other = s.dir("ab");
        assert!(is_same_or_descendant(&a, &a));
        assert!(is_same_or_descendant(&inner, &a));
        assert!(!is_same_or_descendant(&other, &a));
        assert!(!is_same_or_descendant(&a, &inner));
        // Through a symlink.
        let link = s.path("link");
        symlink(&inner, &link).unwrap();
        assert!(is_same_or_descendant(&link, &a));
    }

    #[test]
    fn copies_a_tree() {
        let s = Scratch::new("copy");
        let src = s.dir("src/tree");
        s.file("src/tree/a.txt", "alpha");
        s.file("src/tree/sub/b.bin", &"x".repeat(300_000));
        s.dir("src/tree/empty");
        symlink("a.txt", src.join("link")).unwrap();
        fs::set_permissions(src.join("a.txt"), std::os::unix::fs::PermissionsExt::from_mode(0o640)).unwrap();
        let dest = s.dir("dest");

        let mut host = TestHost::new(vec![]);
        let out = run(std::slice::from_ref(&src), &dest, TransferKind::Copy, &mut host).unwrap();

        assert_eq!(out.created, vec![dest.join("tree")]);
        assert_eq!(out.files, 3);
        assert_eq!(host.totals, (300_005, 3));
        assert_eq!(host.last, (300_005, 3));
        assert!(host.conflicts.is_empty());
        assert_eq!(fs::read_to_string(dest.join("tree/a.txt")).unwrap(), "alpha");
        assert_eq!(fs::metadata(dest.join("tree/sub/b.bin")).unwrap().len(), 300_000);
        assert!(dest.join("tree/empty").is_dir());
        assert_eq!(fs::read_link(dest.join("tree/link")).unwrap(), PathBuf::from("a.txt"));
        assert_eq!(fs::metadata(dest.join("tree/a.txt")).unwrap().mode() & 0o777, 0o640);
        let (m1, m2) = (
            fs::metadata(src.join("a.txt")).unwrap().modified().unwrap(),
            fs::metadata(dest.join("tree/a.txt")).unwrap().modified().unwrap(),
        );
        assert_eq!(m1, m2);
        // Source untouched.
        assert!(src.join("sub/b.bin").exists());
    }

    #[test]
    fn copy_into_own_folder_keeps_both_without_asking() {
        let s = Scratch::new("dup");
        let f = s.file("a.txt", "one");
        let d = s.dir("folder");
        let mut host = TestHost::new(vec![]);
        run(&[f.clone(), d.clone()], &s.0, TransferKind::Copy, &mut host).unwrap();
        let out = run(&[f], &s.0, TransferKind::Copy, &mut host).unwrap();
        assert!(host.conflicts.is_empty());
        assert_eq!(out.created, vec![s.path("a copy 2.txt")]);
        assert!(s.path("a copy.txt").is_file());
        assert!(s.path("folder copy").is_dir());
    }

    #[test]
    fn refuses_to_copy_a_folder_into_itself() {
        let s = Scratch::new("self");
        let a = s.dir("a");
        let inner = s.dir("a/inner");
        s.file("a/f", "x");
        let mut host = TestHost::new(vec![]);
        for dest in [&a, &inner] {
            for kind in [TransferKind::Copy, TransferKind::Move] {
                let err = run(std::slice::from_ref(&a), dest, kind, &mut host).unwrap_err();
                assert!(matches!(err, Stop::Failed(ref m) if m.contains("into itself")), "{err:?}");
            }
        }
        assert!(s.path("a/f").exists());
        assert_eq!(fs::read_dir(&inner).unwrap().count(), 0);
    }

    #[test]
    fn moves_without_conflict() {
        let s = Scratch::new("move");
        let f = s.file("from/a.txt", "alpha");
        let d = s.dir("from/dir");
        s.file("from/dir/b.txt", "beta");
        let dest = s.dir("to");
        let mut host = TestHost::new(vec![]);
        let out = run(&[f.clone(), d.clone()], &dest, TransferKind::Move, &mut host).unwrap();
        assert!(!f.exists() && !d.exists());
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "alpha");
        assert_eq!(fs::read_to_string(dest.join("dir/b.txt")).unwrap(), "beta");
        assert_eq!(out.moved, vec![(f.clone(), dest.join("a.txt")), (d.clone(), dest.join("dir"))]);
        assert_eq!(host.last, host.totals);

        // …and back again.
        assert_eq!(move_back(&out.moved), Ok(2));
        assert!(f.exists() && d.join("b.txt").exists());
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[test]
    fn move_within_same_folder_is_a_no_op() {
        let s = Scratch::new("noop");
        let f = s.file("a.txt", "alpha");
        let mut host = TestHost::new(vec![]);
        let out = run(std::slice::from_ref(&f), &s.0, TransferKind::Move, &mut host).unwrap();
        assert_eq!((out.items, out.skipped), (0, 1));
        assert_eq!(fs::read_to_string(f).unwrap(), "alpha");
    }

    #[test]
    fn conflicts_are_asked_and_resolved() {
        let s = Scratch::new("conflict");
        let sources: Vec<PathBuf> = ["a.txt", "b.txt", "c.txt", "d.txt"].iter().map(|n| s.file(&format!("in/{n}"), "new")).collect();
        let dest = s.dir("out");
        for n in ["a.txt", "b.txt", "c.txt", "d.txt", "taken.txt"] {
            s.file(&format!("out/{n}"), "old");
        }
        let mut host = TestHost::new(vec![
            reply(Resolution::Skip, false),
            reply(Resolution::Rename("taken.txt".into()), false),
            reply(Resolution::Rename("fresh.txt".into()), false),
            reply(Resolution::KeepBoth, false),
            reply(Resolution::Replace, false),
        ]);
        let out = run(&sources, &dest, TransferKind::Copy, &mut host).unwrap();

        assert_eq!(host.conflicts.len(), 5);
        assert_eq!((host.conflicts[0].index, host.conflicts[0].remaining), (1, 3));
        assert_eq!(host.conflicts[2].dst.name, "taken.txt");
        assert_eq!(host.conflicts[4].remaining, 0);
        assert_eq!(fs::read_to_string(dest.join("a.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(dest.join("b.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(dest.join("taken.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(dest.join("fresh.txt")).unwrap(), "new");
        assert_eq!(fs::read_to_string(dest.join("c (1).txt")).unwrap(), "new");
        assert_eq!(fs::read_to_string(dest.join("c.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(dest.join("d.txt")).unwrap(), "new");
        assert_eq!((out.skipped, out.replaced, out.items), (1, 1, 3));
        assert_eq!(out.created, vec![dest.join("fresh.txt"), dest.join("c (1).txt")]);
        assert!(!dest.join(".d.txt.fm-part").exists());
    }

    #[test]
    fn apply_to_all_is_sticky_and_unanswered_conflict_cancels() {
        let s = Scratch::new("sticky");
        let sources: Vec<PathBuf> = ["a", "b", "c"].iter().map(|n| s.file(&format!("in/{n}"), "new")).collect();
        let dest = s.dir("out");
        for n in ["a", "b", "c"] {
            s.file(&format!("out/{n}"), "old");
        }
        let mut host = TestHost::new(vec![reply(Resolution::Skip, true)]);
        let out = run(&sources, &dest, TransferKind::Move, &mut host).unwrap();
        assert_eq!(host.conflicts.len(), 1);
        assert_eq!(out.skipped, 3);
        assert!(sources.iter().all(|p| p.exists()));

        // No reply = cancel; nothing is touched.
        let mut host = TestHost::new(vec![]);
        assert_eq!(run(&sources, &dest, TransferKind::Move, &mut host).unwrap_err(), Stop::Cancelled);
        assert_eq!(fs::read_to_string(dest.join("a")).unwrap(), "old");
        assert!(sources[0].exists());
    }

    #[test]
    fn replace_merges_folders_on_move() {
        let s = Scratch::new("merge");
        let src = s.dir("in/d");
        s.file("in/d/same", "new");
        s.file("in/d/only-src", "new");
        let dest = s.dir("out");
        s.file("out/d/same", "old");
        s.file("out/d/only-dst", "old");
        let mut host = TestHost::new(vec![reply(Resolution::Replace, false)]);
        let out = run(std::slice::from_ref(&src), &dest, TransferKind::Move, &mut host).unwrap();
        assert_eq!(out.replaced, 1);
        assert!(!src.exists());
        assert_eq!(fs::read_to_string(dest.join("d/same")).unwrap(), "new");
        assert_eq!(fs::read_to_string(dest.join("d/only-src")).unwrap(), "new");
        assert_eq!(fs::read_to_string(dest.join("d/only-dst")).unwrap(), "old");
    }

    #[test]
    fn cancel_stops_before_copying() {
        let s = Scratch::new("cancel");
        let f = s.file("in/a", "data");
        let dest = s.dir("out");
        let ctl = Control::default();
        ctl.cancel.store(true, Ordering::Relaxed);
        let mut host = TestHost::new(vec![]);
        assert_eq!(run_transfer(&[f], &dest, TransferKind::Copy, &ctl, &mut host).unwrap_err(), Stop::Cancelled);
        assert_eq!(fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[test]
    fn links_point_at_the_source() {
        let s = Scratch::new("link");
        let f = s.file("in/a", "data");
        let dest = s.dir("out");
        let mut host = TestHost::new(vec![]);
        let out = run(std::slice::from_ref(&f), &dest, TransferKind::Link, &mut host).unwrap();
        assert_eq!(fs::read_link(dest.join("a")).unwrap(), f);
        assert_eq!(out.created, vec![dest.join("a")]);
    }
}
