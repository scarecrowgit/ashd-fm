//! Measuring a folder: how many bytes each of its children holds. Agrees with
//! `du -sb --one-file-system` (coreutils 9.2 and later): the sizes of files and of the symlinks
//! themselves, folders weigh nothing, a hard-linked file counts once, links are not followed,
//! other file systems are left out. Pure std; blocking, so run it in the background.

use std::{
    collections::HashSet,
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering::Relaxed},
};

use crate::fs_model::{FileType, natural_cmp};

/// Shared by the scan and the view: how far it is, and the way to stop it.
#[derive(Default)]
pub struct Progress {
    pub cancel: AtomicBool,
    pub bytes: AtomicU64,
    pub files: AtomicU64,
    /// Children of the folder: how many there are, and how many are measured.
    pub items: AtomicUsize,
    pub done: AtomicUsize,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Folder,
    File(FileType),
    /// A symlink; what it points to is not counted.
    Link,
    /// A socket, pipe or device: no size.
    Special,
}

/// Whether the size of a child is known.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Counted,
    NoAccess,
    /// Another file system is mounted there.
    OtherDrive,
}

/// What a tree holds.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Tally {
    pub bytes: u64,
    /// Everything that is not a folder.
    pub files: u64,
    /// Files of these that weigh nothing here: another name of the same file is already counted.
    pub repeats: u64,
    /// Things inside that could not be looked at.
    pub unreadable: u64,
    pub images: u64,
    pub videos: u64,
}

impl Tally {
    pub fn add(&mut self, other: Tally) {
        self.bytes += other.bytes;
        self.files += other.files;
        self.repeats += other.repeats;
        self.unreadable += other.unreadable;
        self.images += other.images;
        self.videos += other.videos;
    }
}

#[derive(Clone, Debug)]
pub struct Child {
    pub name: String,
    pub path: PathBuf,
    pub kind: Kind,
    pub state: State,
    pub tally: Tally,
}

#[derive(Clone, Debug)]
pub struct Scan {
    /// The biggest first, then the ones that could not be counted.
    pub children: Vec<Child>,
    pub total: u64,
}

impl Scan {
    /// Something inside could not be read, so `total` is the least there is.
    pub fn is_partial(&self) -> bool {
        self.children.iter().any(|c| c.state == State::NoAccess || c.tally.unreadable > 0)
    }
}

/// Measure the children of `folder`. `Ok(None)`: cancelled.
pub fn scan(folder: &Path, progress: &Progress) -> io::Result<Option<Scan>> {
    let mut walk = Walk { dev: fs::metadata(folder)?.dev(), seen: HashSet::new(), progress };
    let mut entries: Vec<fs::DirEntry> = fs::read_dir(folder)?.collect::<Result<_, _>>()?;
    // A fixed order: which of two hard-linked files gets the bytes must not change between scans.
    entries.sort_by_cached_key(|e| e.file_name());
    progress.items.store(entries.len(), Relaxed);

    let mut children = Vec::with_capacity(entries.len());
    for entry in &entries {
        if let Some(child) = walk.child(entry) {
            children.push(child);
        }
        if progress.cancel.load(Relaxed) {
            return Ok(None);
        }
        progress.done.fetch_add(1, Relaxed);
    }
    children.sort_by(|a, b| {
        (a.state != State::Counted)
            .cmp(&(b.state != State::Counted))
            .then(b.tally.bytes.cmp(&a.tally.bytes))
            .then_with(|| natural_cmp(&a.name, &b.name))
    });
    let total = children.iter().map(|c| c.tally.bytes).sum();
    Ok(Some(Scan { children, total }))
}

struct Walk<'a> {
    dev: u64,
    /// Inodes of files with several names. All of them are on `dev`.
    seen: HashSet<u64>,
    progress: &'a Progress,
}

impl Walk<'_> {
    /// `None`: it was deleted in the meantime.
    fn child(&mut self, entry: &fs::DirEntry) -> Option<Child> {
        let name = entry.file_name().to_string_lossy().to_string();
        let (kind, state, tally) = match entry.metadata() {
            Ok(meta) => {
                let kind = if meta.is_dir() {
                    Kind::Folder
                } else if meta.is_symlink() {
                    Kind::Link
                } else if meta.is_file() {
                    Kind::File(FileType::from_name(&name, false))
                } else {
                    Kind::Special
                };
                let (state, tally) = if meta.dev() != self.dev {
                    (State::OtherDrive, Tally::default())
                } else if meta.is_dir() {
                    self.tree(entry.path())
                } else {
                    (State::Counted, self.file(&name, &meta))
                };
                (kind, state, tally)
            }
            Err(err) if err.kind() == io::ErrorKind::NotFound => return None,
            Err(_) => {
                let is_dir = entry.file_type().is_ok_and(|t| t.is_dir());
                let kind = if is_dir { Kind::Folder } else { Kind::File(FileType::from_name(&name, false)) };
                (kind, State::NoAccess, Tally::default())
            }
        };
        Some(Child { path: entry.path(), name, kind, state, tally })
    }

    fn file(&mut self, name: &str, meta: &fs::Metadata) -> Tally {
        let mut tally = Tally { files: 1, ..Tally::default() };
        if meta.is_file() {
            match FileType::from_name(name, false) {
                FileType::Image => tally.images = 1,
                FileType::Video => tally.videos = 1,
                _ => {}
            }
        }
        if meta.nlink() > 1 && !self.seen.insert(meta.ino()) {
            tally.repeats = 1;
        } else if meta.is_file() || meta.is_symlink() {
            tally.bytes = meta.len();
        }
        self.progress.files.fetch_add(1, Relaxed);
        self.progress.bytes.fetch_add(tally.bytes, Relaxed);
        tally
    }

    /// Everything below `root`, without recursion: trees can be deeper than the stack.
    fn tree(&mut self, root: PathBuf) -> (State, Tally) {
        let mut tally = Tally::default();
        let mut todo = Vec::new();
        match fs::read_dir(&root) {
            Ok(rd) => self.folder(rd, &mut tally, &mut todo),
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(_) => return (State::NoAccess, tally),
        }
        while let Some(dir) = todo.pop() {
            if self.progress.cancel.load(Relaxed) {
                break;
            }
            match fs::read_dir(&dir) {
                Ok(rd) => self.folder(rd, &mut tally, &mut todo),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(_) => tally.unreadable += 1,
            }
        }
        (State::Counted, tally)
    }

    fn folder(&mut self, rd: fs::ReadDir, tally: &mut Tally, todo: &mut Vec<PathBuf>) {
        for entry in rd {
            if self.progress.cancel.load(Relaxed) {
                return;
            }
            let Ok(entry) = entry else {
                tally.unreadable += 1;
                return;
            };
            match entry.metadata() {
                Ok(meta) if meta.dev() != self.dev => {}
                Ok(meta) if meta.is_dir() => todo.push(entry.path()),
                Ok(meta) => tally.add(self.file(&entry.file_name().to_string_lossy(), &meta)),
                Err(err) if err.kind() == io::ErrorKind::NotFound => {}
                Err(_) => tally.unreadable += 1,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        os::unix::fs::{PermissionsExt, symlink},
        process::Command,
    };

    use super::*;

    /// A temporary folder, removed at the end (also when it holds a closed folder).
    struct Dir(PathBuf);

    impl Dir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("ashd-fm-space-{name}-{}", std::process::id()));
            fs::remove_dir_all(&dir).ok();
            fs::create_dir_all(&dir).unwrap();
            Dir(dir)
        }
        fn file(&self, path: &str, size: usize) {
            let path = self.0.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, vec![b'x'; size]).unwrap();
        }
        fn scan(&self) -> Scan {
            scan(&self.0, &Progress::default()).unwrap().unwrap()
        }
        fn mode(&self, path: &str, mode: u32) {
            fs::set_permissions(self.0.join(path), fs::Permissions::from_mode(mode)).unwrap();
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).ok();
        }
    }

    fn child<'a>(scan: &'a Scan, name: &str) -> &'a Child {
        scan.children.iter().find(|c| c.name == name).unwrap()
    }

    /// `du -sb --one-file-system`; `None` without a `du` that leaves out the folders themselves.
    fn du(path: &Path) -> Option<u64> {
        let run = |path: &Path| {
            let out = Command::new("du").args(["-sb", "--one-file-system"]).arg(path).output().ok()?;
            String::from_utf8_lossy(&out.stdout).split_whitespace().next()?.parse::<u64>().ok()
        };
        let empty = Dir::new(&format!("probe-{}", path.file_name()?.to_string_lossy()));
        if run(&empty.0) != Some(0) {
            eprintln!("no suitable du, not compared");
            return None;
        }
        run(path)
    }

    fn agrees_with_du(dir: &Dir, scan: &Scan) {
        if let Some(bytes) = du(&dir.0) {
            assert_eq!(scan.total, bytes);
        }
    }

    #[test]
    fn nested_folders_and_order() {
        let dir = Dir::new("nested");
        dir.file("small", 10);
        dir.file("big/a/b/c", 5000);
        dir.file("big/d", 1);
        dir.file("middle/.hidden", 300);
        let scan = dir.scan();
        let got: Vec<_> = scan.children.iter().map(|c| (c.name.as_str(), c.tally.bytes, c.tally.files)).collect();
        assert_eq!(got, [("big", 5001, 2), ("middle", 300, 1), ("small", 10, 1)]);
        assert_eq!(scan.total, 5311);
        assert!(!scan.is_partial());
        agrees_with_du(&dir, &scan);
    }

    #[test]
    fn symlinks_are_not_followed() {
        let dir = Dir::new("symlink");
        dir.file("real/file", 4000);
        symlink("real", dir.0.join("link")).unwrap();
        symlink("..", dir.0.join("real/loop")).unwrap();
        let scan = dir.scan();
        let link = child(&scan, "link");
        assert_eq!((link.kind, link.tally.bytes), (Kind::Link, 4));
        assert_eq!(child(&scan, "real").tally.bytes, 4002);
        agrees_with_du(&dir, &scan);
    }

    #[test]
    fn hard_links_count_once() {
        let dir = Dir::new("hardlink");
        dir.file("a/file", 7000);
        fs::create_dir(dir.0.join("b")).unwrap();
        fs::hard_link(dir.0.join("a/file"), dir.0.join("b/same")).unwrap();
        fs::hard_link(dir.0.join("a/file"), dir.0.join("c")).unwrap();
        let scan = dir.scan();
        assert_eq!(scan.total, 7000);
        assert_eq!(child(&scan, "a").tally.bytes, 7000);
        assert_eq!(child(&scan, "b").tally, Tally { files: 1, repeats: 1, ..Tally::default() });
        assert_eq!(child(&scan, "c").tally.repeats, 1);
        agrees_with_du(&dir, &scan);
    }

    #[test]
    fn unreadable_is_not_zero() {
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // Nothing is closed to root.
        }
        let dir = Dir::new("closed");
        dir.file("shut/file", 900);
        dir.file("open/file", 20);
        dir.file("open/deep/file", 800);
        dir.file("names/file", 700);
        dir.mode("shut", 0o000);
        dir.mode("open/deep", 0o000);
        dir.mode("names", 0o444); // Its names can be read, what is behind them cannot.
        let scan = dir.scan();
        let expected = du(&dir.0);
        for path in ["shut", "open/deep", "names"] {
            dir.mode(path, 0o755);
        }
        assert_eq!(child(&scan, "shut").state, State::NoAccess);
        assert_eq!(scan.children.last().unwrap().name, "shut");
        let open = child(&scan, "open");
        assert_eq!((open.state, open.tally.bytes, open.tally.unreadable), (State::Counted, 20, 1));
        assert_eq!(child(&scan, "names").tally.unreadable, 1);
        assert!(scan.is_partial());
        if let Some(bytes) = expected {
            assert_eq!(scan.total, bytes);
        }
    }

    #[test]
    fn empty_folders_and_pipes() {
        let dir = Dir::new("empty");
        let scan = dir.scan();
        assert_eq!((scan.children.len(), scan.total), (0, 0));
        fs::create_dir(dir.0.join("inner")).unwrap();
        assert!(Command::new("mkfifo").arg(dir.0.join("pipe")).status().unwrap().success());
        let scan = dir.scan();
        assert_eq!(child(&scan, "inner").tally, Tally::default());
        assert_eq!(child(&scan, "pipe").kind, Kind::Special);
        assert_eq!(scan.total, 0);
        agrees_with_du(&dir, &scan);
    }

    #[test]
    fn other_file_systems_are_left_out() {
        // `/proc` is always a file system of its own.
        let progress = Progress::default();
        let mut walk = Walk { dev: fs::metadata("/").unwrap().dev(), seen: HashSet::new(), progress: &progress };
        let proc = fs::read_dir("/").unwrap().flatten().find(|e| e.file_name() == "proc").unwrap();
        let child = walk.child(&proc).unwrap();
        assert_eq!((child.state, child.tally), (State::OtherDrive, Tally::default()));
        assert_eq!(progress.files.load(Relaxed), 0);
    }

    #[test]
    fn cancel_stops_the_scan() {
        let dir = Dir::new("cancel");
        for n in 0..50 {
            dir.file(&format!("d/{n}"), 1);
        }
        let progress = Progress::default();
        progress.cancel.store(true, Relaxed);
        assert!(scan(&dir.0, &progress).unwrap().is_none());
        assert_eq!(progress.files.load(Relaxed), 0);
    }

    /// `ASHD_FM_SPACE_DIR=/some/folder cargo test same_as_du -- --ignored`: compare on a real tree.
    #[test]
    #[ignore = "needs ASHD_FM_SPACE_DIR"]
    fn same_as_du() {
        // Resolved: given a symlink, `du` measures the link, and the view the folder behind it.
        let dir = fs::canonicalize(std::env::var_os("ASHD_FM_SPACE_DIR").expect("ASHD_FM_SPACE_DIR")).unwrap();
        let scan = scan(&dir, &Progress::default()).unwrap().unwrap();
        assert_eq!(Some(scan.total), du(&dir));
        eprintln!("{} bytes in {}", scan.total, dir.display());
    }

    #[test]
    fn a_missing_folder_is_an_error() {
        let err = scan(Path::new("/no/such/folder"), &Progress::default()).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }
}
