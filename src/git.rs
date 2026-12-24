//! Git integration for the current directory: per-file status letters (list view git
//! column), branch / ahead / modified (footer), recent commits (folder preview), and the
//! sentence the details pane shows about one file ([`note`]).
//!
//! OWNER: sidebar agent. `refresh` shells out to the `git` CLI on the background executor;
//! when `git` is missing or the directory is not in a repository the state is simply empty.

use std::{
    collections::{HashMap, HashSet},
    ffi::OsStr,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gpui::{AppContext as _, Context, Hsla, SharedString};

use crate::{app::FmApp, fs_model::format_count, preview_content::run_with_timeout, theme::Theme};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum GitStatus {
    Modified,
    Untracked,
    Added,
    Deleted,
}

impl GitStatus {
    /// Letter for the git column (SPEC §4.3): colour is never the only signal.
    pub fn letter(self) -> &'static str {
        match self {
            GitStatus::Modified => "M",
            GitStatus::Untracked => "?",
            GitStatus::Added => "A",
            GitStatus::Deleted => "D",
        }
    }

    pub fn color(self, t: &Theme) -> Hsla {
        let [_, blue, teal, amber, coral] = t.spectrum;
        match self {
            GitStatus::Modified => blue,
            GitStatus::Untracked => amber,
            GitStatus::Added => teal,
            GitStatus::Deleted => coral,
        }
    }

    /// The letter in a word, for its tooltip.
    pub fn word(self) -> &'static str {
        match self {
            GitStatus::Modified => "Changed",
            GitStatus::Untracked => "New",
            GitStatus::Added => "Added",
            GitStatus::Deleted => "Something in it was deleted",
        }
    }
}

#[derive(Clone, Debug)]
pub struct Commit {
    pub hash: SharedString,
    pub subject: SharedString,
    /// Relative age, e.g. `2h`, `3d`.
    pub age: SharedString,
}

#[derive(Default)]
pub struct GitState {
    /// Repository root containing the active tab's directory, if any.
    pub root: Option<PathBuf>,
    pub branch: Option<SharedString>,
    pub ahead: usize,
    pub behind: usize,
    /// Number of modified/untracked paths in the repo.
    pub modified: usize,
    /// Status by absolute path. Directories carry the "strongest" status of their contents.
    pub statuses: HashMap<PathBuf, GitStatus>,
    /// Folders git knows nothing in: it reports only the folder, not what is inside.
    new_folders: HashSet<PathBuf>,
    /// Last few commits (newest first).
    pub commits: Vec<Commit>,
    /// Bumped per refresh; a result is applied only if it is still the newest request.
    generation: u64,
    /// Directory and time of the last refresh that was started (throttle).
    last: Option<(PathBuf, Instant)>,
}

impl GitState {
    pub fn status_for(&self, path: &Path) -> Option<GitStatus> {
        self.statuses.get(path).copied().or_else(|| {
            let inside_new = !self.new_folders.is_empty() && path.ancestors().any(|dir| self.new_folders.contains(dir));
            inside_new.then_some(GitStatus::Untracked)
        })
    }
}

/// Minimum interval between two refreshes of the same directory.
const THROTTLE: Duration = Duration::from_secs(1);

/// Called by the shell after the active tab's directory has (re)loaded.
/// Must not block: run `git` on the background executor and `cx.notify()` when done.
pub fn refresh(app: &mut FmApp, cx: &mut Context<FmApp>) {
    let cwd = app.cwd().to_path_buf();
    if crate::fs_model::tag_of(&cwd).is_some() {
        // Not a folder: no repository. Drops any result still in flight.
        app.git = GitState { generation: app.git.generation + 1, ..Default::default() };
        cx.notify();
        return;
    }
    if let Some((last_cwd, at)) = &app.git.last
        && *last_cwd == cwd
        && at.elapsed() < THROTTLE
    {
        return;
    }
    app.git.last = Some((cwd.clone(), Instant::now()));
    app.git.generation += 1;
    let generation = app.git.generation;

    let task = cx.background_spawn(async move { scan(&cwd) });
    cx.spawn(async move |this, cx| {
        let snapshot = task.await;
        this.update(cx, |this, cx| {
            let git = &mut this.git;
            if git.generation != generation {
                return;
            }
            let snapshot = snapshot.unwrap_or_default();
            git.root = snapshot.root;
            git.branch = snapshot.branch;
            git.ahead = snapshot.ahead;
            git.behind = snapshot.behind;
            git.modified = snapshot.modified;
            git.statuses = snapshot.statuses;
            git.new_folders = snapshot.new_folders;
            git.commits = snapshot.commits;
            cx.notify();
        })
        .ok();
    })
    .detach();
}

// ── background work ───────────────────────────────────────────────────────────

#[derive(Default)]
struct Snapshot {
    root: Option<PathBuf>,
    branch: Option<SharedString>,
    ahead: usize,
    behind: usize,
    modified: usize,
    statuses: HashMap<PathBuf, GitStatus>,
    new_folders: HashSet<PathBuf>,
    commits: Vec<Commit>,
}

/// Runs `git -C dir <args>`; `None` when git is missing or exits non-zero.
fn git(dir: &Path, args: &[&str]) -> Option<Vec<u8>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        // Never take the index lock or prompt from a file manager's background poll.
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status.success().then_some(out.stdout)
}

fn scan(cwd: &Path) -> Option<Snapshot> {
    let top = git(cwd, &["rev-parse", "--show-toplevel"])?;
    let top = String::from_utf8_lossy(&top);
    let top = top.trim_end_matches(['\n', '\r']);
    if top.is_empty() {
        return None;
    }
    let root = PathBuf::from(top);
    let mut snap = Snapshot { root: Some(root.clone()), ..Default::default() };

    if let Some(out) = git(&root, &["status", "--porcelain=v2", "--branch", "-z"]) {
        parse_status(&out, &root, &mut snap);
    }
    if let Some(out) = git(&root, &["log", "-5", "--format=%h%x1f%ct%x1f%s"]) {
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        for line in String::from_utf8_lossy(&out).lines() {
            let mut parts = line.splitn(3, '\x1f');
            let (Some(hash), Some(time), Some(subject)) = (parts.next(), parts.next(), parts.next()) else {
                continue;
            };
            let age = time.parse::<u64>().map(|t| format_age(now.saturating_sub(t))).unwrap_or_default();
            snap.commits.push(Commit {
                hash: hash.to_string().into(),
                subject: subject.to_string().into(),
                age: age.into(),
            });
        }
    }
    Some(snap)
}

/// Parses `git status --porcelain=v2 --branch -z` (NUL-separated records).
fn parse_status(out: &[u8], root: &Path, snap: &mut Snapshot) {
    let text = String::from_utf8_lossy(out);
    let mut records = text.split('\0');
    let mut oid = None;
    while let Some(rec) = records.next() {
        let (kind, rest) = match rec.split_once(' ') {
            Some(parts) => parts,
            None => continue,
        };
        let (status, path) = match kind {
            "#" => {
                if let Some(head) = rest.strip_prefix("branch.head ") {
                    snap.branch = Some(head.to_string().into());
                } else if let Some(o) = rest.strip_prefix("branch.oid ") {
                    oid = Some(o.to_string());
                } else if let Some(ab) = rest.strip_prefix("branch.ab ") {
                    for part in ab.split(' ') {
                        if let Some(n) = part.strip_prefix('+') {
                            snap.ahead = n.parse().unwrap_or(0);
                        } else if let Some(n) = part.strip_prefix('-') {
                            snap.behind = n.parse().unwrap_or(0);
                        }
                    }
                }
                continue;
            }
            // 1 XY sub mH mI mW hH hI path
            "1" => (xy_status(rest), rest.splitn(8, ' ').nth(7)),
            // 2 XY sub mH mI mW hH hI Xscore path  (followed by a separate origPath record)
            "2" => {
                records.next();
                (xy_status(rest), rest.splitn(9, ' ').nth(8))
            }
            // u XY sub m1 m2 m3 mW h1 h2 h3 path
            "u" => (GitStatus::Modified, rest.splitn(10, ' ').nth(9)),
            "?" => (GitStatus::Untracked, Some(rest)),
            _ => continue,
        };
        let Some(path) = path else { continue };
        snap.modified += 1;
        let abs = root.join(path.trim_end_matches('/'));
        if kind == "?" && path.ends_with('/') {
            snap.new_folders.insert(abs.clone());
        }
        // Every ancestor up to and including the repo root shows the strongest status below it.
        for dir in abs.ancestors().skip(1) {
            merge(&mut snap.statuses, dir.to_path_buf(), status);
            if dir == root {
                break;
            }
        }
        merge(&mut snap.statuses, abs, status);
    }
    // Detached HEAD: show the short commit id instead of `(detached)`.
    if snap.branch.as_ref().is_some_and(|b| b.as_ref() == "(detached)")
        && let Some(oid) = oid.filter(|o| o.len() >= 7 && o.is_char_boundary(7))
    {
        snap.branch = Some(oid[..7].to_string().into());
    }
}

/// Status from the `XY` pair that starts a changed-entry record.
fn xy_status(rest: &str) -> GitStatus {
    let mut chars = rest.chars();
    let (x, y) = (chars.next().unwrap_or('.'), chars.next().unwrap_or('.'));
    if x == 'D' || y == 'D' {
        GitStatus::Deleted
    } else if x == 'A' && y == '.' {
        GitStatus::Added
    } else {
        GitStatus::Modified
    }
}

/// Deleted > Modified > Added > Untracked.
fn rank(status: GitStatus) -> u8 {
    match status {
        GitStatus::Deleted => 3,
        GitStatus::Modified => 2,
        GitStatus::Added => 1,
        GitStatus::Untracked => 0,
    }
}

fn merge(map: &mut HashMap<PathBuf, GitStatus>, path: PathBuf, status: GitStatus) {
    map.entry(path).and_modify(|s| {
        if rank(status) > rank(*s) {
            *s = status;
        }
    })
    .or_insert(status);
}

/// `45s`, `12m`, `2h`, `3d`, `5w`, `7mo`, `2y`.
fn format_age(secs: u64) -> String {
    const MIN: u64 = 60;
    const HOUR: u64 = 60 * MIN;
    const DAY: u64 = 24 * HOUR;
    match secs {
        s if s < MIN => format!("{s}s"),
        s if s < HOUR => format!("{}m", s / MIN),
        s if s < DAY => format!("{}h", s / HOUR),
        s if s < 14 * DAY => format!("{}d", s / DAY),
        s if s < 60 * DAY => format!("{}w", s / (7 * DAY)),
        s if s < 365 * DAY => format!("{}mo", s / (30 * DAY)),
        s => format!("{}y", s / (365 * DAY)),
    }
}

// ── the note about one file (details pane) ────────────────────────────────────

/// A cold `git diff` over a big folder takes a while; the note is not worth waiting longer.
const NOTE_TIMEOUT: Duration = Duration::from_secs(3);

/// How a file or folder differs from the last commit.
#[derive(Default, Debug, PartialEq, Eq)]
struct Changes {
    branch: String,
    /// It is in git and differs from the last commit.
    changed: bool,
    /// The file itself (or everything in the folder) is new: staged, or not known to git at all.
    staged_new: bool,
    untracked: bool,
    conflict: bool,
    /// New things inside a folder that git does know.
    new_inside: usize,
    /// Lines added and removed; `None` when nothing in it is text or git cannot tell.
    lines: Option<(usize, usize)>,
}

/// What git has to say about `path`: `On main, changed since the last commit: 38 lines added,
/// 2 removed.` `None` outside a repository and for things without changes. BLOCKING: background
/// executor only.
pub fn note(path: &Path, is_dir: bool) -> Option<String> {
    // The root of a repository speaks for itself, anything else is asked for from the outside.
    let (dir, name) = if is_dir && path.join(".git").exists() {
        (path, OsStr::new("."))
    } else {
        (path.parent()?, path.file_name()?)
    };
    let run = |args: &[&str]| {
        let mut all = vec![OsStr::new("--literal-pathspecs"), OsStr::new("-C"), dir.as_os_str()];
        all.extend(args.iter().map(|a| OsStr::new(*a)));
        all.extend([OsStr::new("--"), name]);
        run_with_timeout("git", &all, NOTE_TIMEOUT)
    };
    let status = run(&["status", "--porcelain=v2", "--branch", "-z"])?;
    // Paths in the status start at the root of the repository.
    let folder = (is_dir && name != ".").then(|| {
        let args = [OsStr::new("-C"), dir.as_os_str(), OsStr::new("rev-parse"), OsStr::new("--show-prefix")];
        let prefix = run_with_timeout("git", &args, NOTE_TIMEOUT).unwrap_or_default();
        format!("{}{}/", prefix.trim_end_matches('\n'), name.to_string_lossy())
    });
    let mut changes = parse_changes(&status, is_dir, folder.as_deref());
    if changes.changed || changes.staged_new {
        changes.lines = run(&["diff", "--numstat", "--no-ext-diff", "--no-textconv", "HEAD"])
            .and_then(|out| parse_numstat(&out));
    }
    note_text(&changes, is_dir)
}

/// Reads `git status --porcelain=v2 --branch -z -- <one path>`. `folder`: that path from the
/// root of the repository, with a slash at the end, when it is a folder in one.
fn parse_changes(status: &str, is_dir: bool, folder: Option<&str>) -> Changes {
    let mut changes = Changes::default();
    let (mut oid, mut known, mut added) = ("", 0, 0);
    let mut records = status.split('\0');
    while let Some(rec) = records.next() {
        let Some((kind, rest)) = rec.split_once(' ') else { continue };
        match kind {
            "#" => {
                if let Some(head) = rest.strip_prefix("branch.head ") {
                    changes.branch = head.to_string();
                } else if let Some(id) = rest.strip_prefix("branch.oid ") {
                    oid = id;
                }
            }
            "1" | "2" => {
                if kind == "2" {
                    records.next(); // the old path
                }
                known += 1;
                added += (xy_status(rest) == GitStatus::Added || rest.starts_with("AM")) as usize;
            }
            "u" => changes.conflict = true,
            // A folder git knows nothing in is one record, for itself or for a folder it is in.
            "?" if !is_dir || (rest.ends_with('/') && folder.is_some_and(|f| f.starts_with(rest))) => {
                changes.untracked = true
            }
            "?" => changes.new_inside += 1,
            _ => {}
        }
    }
    if changes.branch == "(detached)" {
        changes.branch = oid.chars().take(7).collect();
    }
    // A folder may have old files next to the added ones: only a file is surely new.
    changes.staged_new = !is_dir && added > 0;
    changes.changed = known > 0 && !changes.staged_new;
    changes
}

/// Sum of `git diff --numstat` (`38\t2\tpath`; binary files say `-\t-`).
fn parse_numstat(out: &str) -> Option<(usize, usize)> {
    let mut sum = None;
    for line in out.lines() {
        let mut fields = line.split('\t').map(|n| n.parse::<usize>().ok());
        if let (Some(Some(added)), Some(Some(removed))) = (fields.next(), fields.next()) {
            let (a, r) = sum.unwrap_or((0, 0));
            sum = Some((a + added, r + removed));
        }
    }
    sum.filter(|lines| *lines != (0, 0))
}

fn note_text(changes: &Changes, is_dir: bool) -> Option<String> {
    let lines = |n: usize| if n == 1 { "1 line".to_string() } else { format!("{} lines", format_count(n)) };
    let what = if changes.conflict {
        "with a merge conflict to settle.".to_string()
    } else if changes.untracked {
        "not in git yet.".to_string()
    } else if changes.staged_new {
        match changes.lines {
            Some((added, _)) => format!("added but not committed yet: {}.", lines(added)),
            None => "added but not committed yet.".to_string(),
        }
    } else if changes.changed {
        let detail = match changes.lines {
            Some((added, 0)) => format!(": {} added", lines(added)),
            Some((0, removed)) => format!(": {} removed", lines(removed)),
            Some((added, removed)) => format!(": {} added, {} removed", lines(added), format_count(removed)),
            None => String::new(),
        };
        format!("changed since the last commit{detail}.")
    } else if is_dir && changes.new_inside > 0 {
        String::new()
    } else {
        return None;
    };
    let new_inside = match changes.new_inside {
        0 => String::new(),
        1 => "1 new item in it is not in git yet.".to_string(),
        n => format!("{} new items in it are not in git yet.", format_count(n)),
    };
    let sentences = if what.is_empty() || new_inside.is_empty() {
        format!("{what}{new_inside}")
    } else {
        format!("{what} {new_inside}")
    };
    Some(if changes.branch.is_empty() { sentences } else { format!("On {}, {sentences}", changes.branch) })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn note_wording() {
        let base = || Changes { branch: "main".into(), changed: true, ..Default::default() };
        let say = |lines| note_text(&Changes { lines, ..base() }, false).unwrap();
        assert_eq!(say(Some((38, 2))), "On main, changed since the last commit: 38 lines added, 2 removed.");
        assert_eq!(say(Some((1, 0))), "On main, changed since the last commit: 1 line added.");
        assert_eq!(say(Some((0, 3))), "On main, changed since the last commit: 3 lines removed.");
        assert_eq!(say(None), "On main, changed since the last commit.");
        assert_eq!(note_text(&Changes { changed: false, ..base() }, false), None);
        assert_eq!(parse_numstat("38\t2\ta\n1\t0\tb\n-\t-\tc.png\n"), Some((39, 2)));
        assert_eq!(parse_numstat("-\t-\tc.png\n"), None);
    }

    #[test]
    fn notes_from_a_repository() {
        let dir = std::env::temp_dir().join(format!("fm-git-note-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("old")).unwrap();
        let git = |args: &[&str]| {
            Command::new("git")
                .arg("-C")
                .arg(&dir)
                .args(["-c", "user.name=t", "-c", "user.email=t@example.org", "-c", "commit.gpgsign=false"])
                .args(args)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .is_ok_and(|s| s.success())
        };
        if !git(&["init", "-q", "-b", "main"]) {
            return; // no git on this machine
        }
        let write = |name: &str, text: &str| fs::write(dir.join(name), text).unwrap();
        write("a.txt", "1\n2\n3\n");
        write("same.txt", "x\n");
        write("old/b.txt", "b\n");
        assert!(git(&["add", "."]) && git(&["commit", "-q", "-m", "one"]));
        write("a.txt", "1\ntwo\n3\n4\n");
        write("[new].txt", "n\n");
        write("staged.txt", "s\nt\n");
        assert!(git(&["add", "staged.txt"]));
        write("old/c.txt", "c\n");
        fs::create_dir(dir.join("fresh")).unwrap();
        write("fresh/d.txt", "d\n");
        let say = |name: &str, is_dir| note(&dir.join(name), is_dir);
        assert_eq!(say("a.txt", false).unwrap(), "On main, changed since the last commit: 2 lines added, 1 removed.");
        assert_eq!(say("same.txt", false), None);
        assert_eq!(say("[new].txt", false).unwrap(), "On main, not in git yet.");
        assert_eq!(say("staged.txt", false).unwrap(), "On main, added but not committed yet: 2 lines.");
        assert_eq!(say("old", true).unwrap(), "On main, 1 new item in it is not in git yet.");
        assert_eq!(say("fresh", true).unwrap(), "On main, not in git yet.");
        let all = note(&dir, true).unwrap();
        assert!(all.starts_with("On main, changed since the last commit: 4 lines added, 1 removed. "), "{all}");
        let _ = fs::remove_dir_all(&dir);
    }
}
