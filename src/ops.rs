//! File operations engine (SPEC §7): the y/x/p clipboard, copy / move / link jobs with
//! progress, trash, permanent delete, new file / folder, opening files externally.
//! UI for jobs / conflicts / toasts lives in overlays.rs; the worker itself in ops/transfer.rs.
//!
//! OWNER: ops agent.

pub mod extract;
mod transfer;

use std::{
    collections::HashSet,
    ffi::OsString,
    fs,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, atomic::Ordering, mpsc},
    time::{Duration, Instant},
};

use gpui::{App, AppContext, ClipboardItem, Context, SharedString, Window};

use crate::{
    actions::{Copy, Cut, DeletePermanently, NewFile, NewFolder, Paste, Trash},
    app::FmApp,
    fs_model,
    overlays::{self, Toast},
    sidebar,
};

pub use transfer::{ConflictInfo, FileInfo, Resolution};
pub(crate) use transfer::{exists, is_ours, numbered_name, split_ext, tree_size, without_ours};
use transfer::{Control, Host, Outcome, Reply, Stop};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ClipMode {
    Copy,
    Cut,
}

#[derive(Clone, Debug)]
pub struct Clipboard {
    pub mode: ClipMode,
    pub paths: Vec<PathBuf>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TransferKind {
    Copy,
    Move,
    Link,
}

impl TransferKind {
    fn present(self) -> &'static str {
        match self {
            TransferKind::Copy => "Copying",
            TransferKind::Move => "Moving",
            TransferKind::Link => "Linking",
        }
    }

    fn past(self) -> &'static str {
        match self {
            TransferKind::Copy => "Copied",
            TransferKind::Move => "Moved",
            TransferKind::Link => "Linked",
        }
    }

    pub fn noun(self) -> &'static str {
        match self {
            TransferKind::Copy => "Copy",
            TransferKind::Move => "Move",
            TransferKind::Link => "Link",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JobState {
    Scanning,
    Running,
    Paused,
    WaitingConflict,
    Done,
    Failed(String),
    Cancelled,
}

/// A copy / move / link running on a worker thread.
pub struct Job {
    pub id: u64,
    /// Tab that was active when the job started (tab-strip badge, panel anchor).
    pub tab_id: u64,
    pub kind: TransferKind,
    /// "Copying 214 files" / "Moving palette.png".
    pub title: SharedString,
    pub from: PathBuf,
    pub to: PathBuf,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub total_files: u64,
    pub done_files: u64,
    /// Bytes per second, smoothed.
    pub speed: f64,
    pub eta: Option<Duration>,
    pub state: JobState,
    /// The question the worker is blocked on (state `WaitingConflict`).
    pub conflict: Option<ConflictInfo>,
    /// Progress-bar tween: the fill animates `bar_from → bar_to`; `bar_gen` changes per update.
    pub bar_from: f32,
    pub bar_to: f32,
    pub bar_gen: u64,
    bar_at: Instant,
    pub started: Instant,
    sources: Vec<PathBuf>,
    ctl: Arc<Control>,
    reply: mpsc::Sender<Option<Reply>>,
    sample_at: Instant,
    sample_bytes: u64,
    last_reload: Instant,
    /// Started by pasting a cut: clear the clipboard when it succeeds.
    from_cut: bool,
    /// Where the cursor was when the job started.
    cursor: Option<PathBuf>,
}

impl Job {
    /// 0..=1.
    pub fn fraction(&self) -> f32 {
        let f = if self.total_bytes > 0 {
            self.done_bytes as f64 / self.total_bytes as f64
        } else if self.total_files > 0 {
            self.done_files as f64 / self.total_files as f64
        } else {
            0.
        };
        f.clamp(0., 1.) as f32
    }

    pub fn is_finished(&self) -> bool {
        matches!(self.state, JobState::Done | JobState::Failed(_) | JobState::Cancelled)
    }

    fn make_title(&self) -> SharedString {
        let what = match self.sources.as_slice() {
            [one] => name_of(one),
            _ if self.total_files > 0 && self.kind != TransferKind::Link => plural(self.total_files, "file"),
            many => plural(many.len() as u64, "item"),
        };
        format!("{} {what}", self.kind.present()).into()
    }

    /// Directories whose listing this job changes.
    fn touches(&self, dir: &Path) -> bool {
        self.to == dir || (self.kind == TransferKind::Move && self.sources.iter().any(|s| s.parent() == Some(dir)))
    }
}

/// What the toast's **Undo** reverses. It is offered only when it can reverse all of it.
#[derive(Debug)]
pub enum UndoOp {
    /// Copies / links that were created: move them to the trash, and put back what gave way.
    Created(Vec<PathBuf>, Replaced),
    /// Moves: `(original, new)` — move back, and put back what gave way.
    Moved(Vec<(PathBuf, PathBuf)>, Replaced),
    /// Trashed items: restore.
    Trashed(Vec<trash::TrashItem>),
}

/// What a job replaced, and what Undo needs to put it back. The files that gave way are kept
/// for as long as this lives, which is as long as the toast offers Undo; then they are deleted.
#[derive(Debug, Default)]
pub struct Replaced {
    /// `(source, destination)` of each item that took the place of another.
    by: Vec<(PathBuf, PathBuf)>,
    kept: Option<transfer::Stash>,
}

impl Replaced {
    /// Put back what gave way. `swap`: what took its place is a copy, and goes for good.
    fn put_back(&mut self, swap: bool) -> Result<usize, String> {
        self.kept.take().map_or(Ok(0), |mut kept| kept.put_back(swap))
    }

    /// Where something gave way and is kept.
    fn places(&self) -> impl Iterator<Item = &Path> {
        self.kept.iter().flat_map(|kept| kept.places())
    }
}

impl Drop for Replaced {
    fn drop(&mut self) {
        // Deleting what was kept may take a while: not on the thread that draws.
        if let Some(kept) = self.kept.take() {
            let _ = std::thread::Builder::new().name("fm-unkeep".into()).spawn(move || drop(kept));
        }
    }
}

pub struct OpsState {
    /// Internal file clipboard (`y` / `x`).
    pub clipboard: Option<Clipboard>,
    /// Unfinished jobs, oldest first (finished ones are removed and reported by a toast).
    pub jobs: Vec<Job>,
    next_job_id: u64,
}

impl OpsState {
    pub fn new(_window: &mut Window, _cx: &mut Context<FmApp>) -> Self {
        OpsState { clipboard: None, jobs: Vec::new(), next_job_id: 1 }
    }

    /// True when `path` was cut (`x`) — the list draws it at 50% opacity, italic.
    pub fn is_cut(&self, path: &Path) -> bool {
        self.clipboard.as_ref().is_some_and(|c| c.mode == ClipMode::Cut && c.paths.iter().any(|p| p == path))
    }

    /// Running jobs started from the tab with this id (tab-strip badge).
    pub fn jobs_for_tab(&self, tab_id: u64) -> usize {
        self.jobs.iter().filter(|j| j.tab_id == tab_id && !j.is_finished()).count()
    }

    pub fn has_clipboard(&self) -> bool {
        self.clipboard.as_ref().is_some_and(|c| !c.paths.is_empty())
    }
}

// ── helpers ──────────────────────────────────────────────────────────────────

pub(crate) fn name_of(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_else(|| path.display().to_string())
}

/// `1 file`, `3 files`.
pub(crate) fn plural(n: u64, noun: &str) -> String {
    if n == 1 { format!("1 {noun}") } else { format!("{} {noun}s", fs_model::format_count(n as usize)) }
}

/// A single name, or `N items`.
pub(crate) fn describe(paths: &[PathBuf]) -> String {
    match paths {
        [one] => name_of(one),
        many => plural(many.len() as u64, "item"),
    }
}

/// Why the trash could not take or give back `path`, in plain words.
fn trash_words(err: &trash::Error, path: &Path) -> String {
    match err {
        trash::Error::FileSystem { path, source } => fs_model::error_words(source, path),
        trash::Error::Os { code, .. } => fs_model::error_words(&std::io::Error::from_raw_os_error(*code), path),
        trash::Error::RestoreCollision { path, .. } | trash::Error::RestoreTwins { path, .. } => {
            format!("{} is already there", name_of(path))
        }
        trash::Error::CouldNotAccess { .. } | trash::Error::CanonicalizePath { .. } if transfer::exists(path) => {
            format!("No access to {}", name_of(path))
        }
        trash::Error::CouldNotAccess { .. } | trash::Error::CanonicalizePath { .. } => {
            format!("{} is not there any more", name_of(path))
        }
        _ => "The trash cannot be used".into(),
    }
}

/// Run a detached GUI program without leaving a zombie behind.
pub(crate) fn spawn_detached(mut command: Command) -> bool {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    match command.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            true
        }
        Err(_) => false,
    }
}

/// Open a file with the default application.
pub fn open_external(path: &Path, _cx: &mut App) {
    let mut command = Command::new("xdg-open");
    command.arg(path);
    spawn_detached(command);
}

fn reload_if_showing(app: &mut FmApp, dirs: &[&Path], cx: &mut Context<FmApp>) {
    // A tag view or a search lists items from anywhere: any change may affect it.
    if app.lists_many_folders() || dirs.contains(&app.cwd()) {
        app.reload(cx);
    }
}

// ── transfer jobs ────────────────────────────────────────────────────────────

enum Event {
    Totals(u64, u64),
    Progress(u64, u64),
    Conflict(Box<ConflictInfo>),
    Finished(Result<Outcome, Stop>),
}

/// The worker's side of the channel pair.
struct ChannelHost {
    events: smol::channel::Sender<Event>,
    replies: mpsc::Receiver<Option<Reply>>,
    last_sent: Instant,
}

impl Host for ChannelHost {
    fn totals(&mut self, bytes: u64, files: u64) {
        let _ = self.events.send_blocking(Event::Totals(bytes, files));
    }

    fn progress(&mut self, bytes: u64, files: u64) {
        // At most 10 UI updates per second.
        if self.last_sent.elapsed() >= Duration::from_millis(100) {
            self.last_sent = Instant::now();
            let _ = self.events.send_blocking(Event::Progress(bytes, files));
        }
    }

    fn conflict(&mut self, conflict: ConflictInfo) -> Option<Reply> {
        self.events.send_blocking(Event::Conflict(Box::new(conflict))).ok()?;
        self.replies.recv().ok().flatten()
    }
}

/// Copy / move / link `sources` into `dest_dir` as a background job (paste, drag & drop).
pub fn start_transfer(
    app: &mut FmApp,
    sources: Vec<PathBuf>,
    dest_dir: PathBuf,
    kind: TransferKind,
    cx: &mut Context<FmApp>,
) {
    start_job(app, sources, dest_dir, kind, false, cx);
}

fn start_job(
    app: &mut FmApp,
    sources: Vec<PathBuf>,
    dest_dir: PathBuf,
    kind: TransferKind,
    from_cut: bool,
    cx: &mut Context<FmApp>,
) {
    if sources.is_empty() {
        return;
    }
    let id = app.ops.next_job_id;
    app.ops.next_job_id += 1;
    let ctl = Arc::new(Control::default());
    let (events_tx, events_rx) = smol::channel::unbounded::<Event>();
    let (reply_tx, reply_rx) = mpsc::channel::<Option<Reply>>();
    let now = Instant::now();
    let from = sources[0].parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("/"));

    let mut job = Job {
        id,
        tab_id: app.tab().id,
        kind,
        title: SharedString::default(),
        from,
        to: dest_dir.clone(),
        total_bytes: 0,
        done_bytes: 0,
        total_files: 0,
        done_files: 0,
        speed: 0.,
        eta: None,
        state: JobState::Scanning,
        conflict: None,
        bar_from: 0.,
        bar_to: 0.,
        bar_gen: 0,
        bar_at: now,
        started: now,
        sources: sources.clone(),
        ctl: ctl.clone(),
        reply: reply_tx,
        sample_at: now,
        sample_bytes: 0,
        last_reload: now,
        from_cut,
        cursor: app.cursor_entry().map(|e| e.path.clone()),
    };
    job.title = job.make_title();
    app.ops.jobs.push(job);
    overlays::on_job_started(app, cx);

    let spawned = std::thread::Builder::new().name(format!("fm-job-{id}")).spawn({
        let events = events_tx.clone();
        move || {
            let mut host = ChannelHost { events: events.clone(), replies: reply_rx, last_sent: Instant::now() };
            let result = transfer::run_transfer(&sources, &dest_dir, kind, &ctl, &mut host);
            let _ = events.send_blocking(Event::Finished(result));
        }
    });
    if spawned.is_err() {
        let _ = events_tx.try_send(Event::Finished(Err(Stop::Failed("the computer has no room for one more job".into()))));
    }
    drop(events_tx);

    // The panel only shows jobs that outlive `JOB_PANEL_DELAY`; make sure that frame happens.
    cx.spawn(async move |this, cx| {
        cx.background_executor().timer(overlays::JOB_PANEL_DELAY + Duration::from_millis(20)).await;
        this.update(cx, |_, cx| cx.notify()).ok();
    })
    .detach();
    cx.spawn(async move |this, cx| {
        while let Ok(event) = events_rx.recv().await {
            if this.update(cx, |app, cx| on_job_event(app, id, event, cx)).is_err() {
                break;
            }
        }
    })
    .detach();
    cx.notify();
}

fn on_job_event(app: &mut FmApp, id: u64, event: Event, cx: &mut Context<FmApp>) {
    let Some(ix) = app.ops.jobs.iter().position(|j| j.id == id) else { return };
    let cwd = app.cwd().to_path_buf();
    let job = &mut app.ops.jobs[ix];
    match event {
        Event::Totals(bytes, files) => {
            job.total_bytes = bytes;
            job.total_files = files;
            job.title = job.make_title();
            if job.state == JobState::Scanning {
                job.state = if job.ctl.pause.load(Ordering::Relaxed) { JobState::Paused } else { JobState::Running };
            }
            job.sample_at = Instant::now();
        }
        Event::Progress(bytes, files) => {
            let now = Instant::now();
            let dt = now.duration_since(job.sample_at).as_secs_f64();
            if dt >= 0.05 && job.state == JobState::Running {
                let instant = bytes.saturating_sub(job.sample_bytes) as f64 / dt;
                job.speed = if job.speed <= 0. { instant } else { job.speed * 0.7 + instant * 0.3 };
            }
            job.sample_at = now;
            job.sample_bytes = bytes;
            job.done_bytes = bytes;
            job.done_files = files;
            job.eta = (job.speed > 1. && job.total_bytes > bytes)
                .then(|| Duration::from_secs_f64((job.total_bytes - bytes) as f64 / job.speed));
            // Restart the bar tween from wherever it is on screen right now.
            let t = (now.duration_since(job.bar_at).as_secs_f32() / 0.15).min(1.);
            job.bar_from = job.bar_from + (job.bar_to - job.bar_from) * t;
            job.bar_to = job.fraction().max(job.bar_from);
            job.bar_at = now;
            job.bar_gen += 1;
            if job.touches(&cwd) && now.duration_since(job.last_reload) >= Duration::from_secs(1) {
                job.last_reload = now;
                app.reload(cx);
            }
        }
        Event::Conflict(conflict) => {
            job.conflict = Some(*conflict);
            job.state = JobState::WaitingConflict;
            job.speed = 0.;
            job.eta = None;
        }
        Event::Finished(result) => {
            let job = app.ops.jobs.remove(ix);
            finish_job(app, job, result, cx);
        }
    }
    cx.notify();
}

/// Where the cursor goes when a job is done: on the first thing it brought into the folder on
/// screen (`cwd`), unless the user has moved it since the job started (`before`, `now`).
fn cursor_after(before: Option<&Path>, now: Option<&Path>, created: &[PathBuf], cwd: &Path) -> Option<PathBuf> {
    created.iter().find(|path| path.parent() == Some(cwd)).filter(|_| before == now).cloned()
}

/// What the toast says about a finished job: what was done, and plainly what gave way to it.
fn done_text(kind: TransferKind, sources: &[PathBuf], outcome: &Outcome, skipped_all: bool) -> String {
    let mut text = if outcome.items == 0 {
        format!("Nothing {}", kind.past().to_lowercase())
    } else if let ([one], 1) = (sources, outcome.items) {
        format!("{} {}", kind.past(), name_of(one))
    } else if kind == TransferKind::Link {
        format!("{} {}", kind.past(), plural(outcome.items as u64, "item"))
    } else {
        format!("{} {}", kind.past(), plural(outcome.files, "file"))
    };
    if outcome.gave_way > 0 {
        text += &format!(", {} replaced", outcome.gave_way);
    }
    if outcome.skipped > 0 && !skipped_all {
        text += &format!(", {} skipped", outcome.skipped);
    }
    text
}

/// The Undo of a finished job, if it can reverse all the job did. A job that replaced something
/// it could not keep, or put things into folders that were there, has none: an Undo that does
/// less than it says is worse than no Undo.
fn undo_for(kind: TransferKind, outcome: &mut Outcome) -> Option<UndoOp> {
    let replaced = Replaced { by: std::mem::take(&mut outcome.over), kept: outcome.kept.take() };
    if !outcome.undoable || (outcome.created.is_empty() && replaced.by.is_empty()) {
        return None;
    }
    Some(match kind {
        TransferKind::Move => UndoOp::Moved(outcome.moved.clone(), replaced),
        _ => UndoOp::Created(outcome.created.clone(), replaced),
    })
}

fn finish_job(app: &mut FmApp, job: Job, result: Result<Outcome, Stop>, cx: &mut Context<FmApp>) {
    let kind = job.kind;
    match result {
        Ok(mut outcome) => {
            if app.tab().id == job.tab_id && !app.tab().has_results() {
                let now = app.cursor_entry().map(|e| e.path.as_path());
                let landed = cursor_after(job.cursor.as_deref(), now, &outcome.created, app.cwd());
                if landed.is_some() {
                    app.tab_mut().pending_cursor = landed;
                }
            }
            if job.from_cut && app.ops.clipboard.as_ref().is_some_and(|c| c.mode == ClipMode::Cut && c.paths == job.sources) {
                app.ops.clipboard = None;
            }
            let skipped_all = outcome.items == 0 && kind == TransferKind::Move && outcome.skipped == job.sources.len();
            let text = done_text(kind, &job.sources, &outcome, skipped_all);
            if kind == TransferKind::Move {
                // Tags follow their files.
                sidebar::move_tags(app, &outcome.moved, cx);
            }
            let open = (outcome.items > 0).then(|| (job.to.clone(), outcome.created.first().cloned()));
            let undo = undo_for(kind, &mut outcome);
            overlays::show_toast(app, Toast { text: text.into(), error: false, open, undo }, cx);
        }
        Err(Stop::Cancelled) => overlays::toast(app, format!("Stopped {}", kind.present().to_lowercase()), cx),
        Err(Stop::Failed(message)) => overlays::toast_error(app, format!("Could not {}: {message}", kind.noun().to_lowercase()), cx),
    }
    if app.lists_many_folders() || job.touches(app.cwd()) {
        app.reload(cx);
    }
}

/// Pause / resume a job.
pub fn toggle_pause(app: &mut FmApp, job_id: u64, cx: &mut Context<FmApp>) {
    let Some(job) = app.ops.jobs.iter_mut().find(|j| j.id == job_id) else { return };
    let paused = !job.ctl.pause.load(Ordering::Relaxed);
    job.ctl.pause.store(paused, Ordering::Relaxed);
    match job.state {
        JobState::Running if paused => {
            job.state = JobState::Paused;
            job.speed = 0.;
            job.eta = None;
        }
        JobState::Paused if !paused => {
            job.state = JobState::Running;
            job.sample_at = Instant::now();
        }
        _ => {}
    }
    cx.notify();
}

/// Ask a job to stop. It disappears (with a toast) once the worker acknowledges.
pub fn cancel_job(app: &mut FmApp, job_id: u64, cx: &mut Context<FmApp>) {
    let Some(job) = app.ops.jobs.iter_mut().find(|j| j.id == job_id) else { return };
    job.ctl.cancel.store(true, Ordering::Relaxed);
    if job.conflict.take().is_some() {
        let _ = job.reply.send(None);
    }
    cx.notify();
}

/// Answer the conflict a job is waiting on.
pub fn resolve_conflict(
    app: &mut FmApp,
    job_id: u64,
    resolution: Resolution,
    apply_to_all: bool,
    cx: &mut Context<FmApp>,
) {
    let Some(job) = app.ops.jobs.iter_mut().find(|j| j.id == job_id) else { return };
    if job.conflict.take().is_none() {
        return;
    }
    let _ = job.reply.send(Some(Reply { resolution, apply_to_all }));
    job.state = if job.ctl.pause.load(Ordering::Relaxed) { JobState::Paused } else { JobState::Running };
    job.sample_at = Instant::now();
    cx.notify();
}

// ── undo ─────────────────────────────────────────────────────────────────────

/// The first item that undoing `op` puts back into `cwd`, as a path in `cwd`.
fn first_back(op: &UndoOp, cwd: &Path) -> Option<PathBuf> {
    // The trash notes real paths; `cwd` may lead through a link.
    let real = fs::canonicalize(cwd).ok()?;
    let here = |path: PathBuf| {
        let parent = path.parent()?;
        (parent == cwd || parent == real).then(|| Some(cwd.join(path.file_name()?)))?
    };
    match op {
        UndoOp::Created(_, replaced) => replaced.places().find_map(|place| here(place.to_path_buf())),
        UndoOp::Moved(pairs, replaced) => {
            pairs.iter().chain(&replaced.by).find_map(|(from, _)| here(from.clone()))
        }
        UndoOp::Trashed(items) => items.iter().find_map(|item| here(item.original_path())),
    }
}

/// Reverse a finished copy, link or move. BLOCKING. The number of items it was undone for.
fn undo_transfer(op: UndoOp) -> Result<usize, String> {
    match op {
        UndoOp::Created(mut paths, mut replaced) => {
            // What gave way comes back first: that does not depend on the trash. The copy that
            // took its place goes for good with what was kept.
            let kept: HashSet<PathBuf> = replaced.places().map(Path::to_path_buf).collect();
            let back = replaced.put_back(true)?;
            // What took the place of something that was gone by then is a new copy like the rest.
            paths.extend(replaced.by.iter().map(|(_, dst)| dst.clone()).filter(|dst| !kept.contains(dst)));
            let existing: Vec<PathBuf> = paths.into_iter().filter(|p| transfer::exists(p)).collect();
            if !existing.is_empty() {
                trash::delete_all(&existing).map_err(|e| trash_words(&e, &existing[0]))?;
            }
            Ok(existing.len() + back)
        }
        UndoOp::Moved(mut pairs, mut replaced) => {
            pairs.extend(replaced.by.iter().cloned());
            let n = transfer::move_back(&pairs)?;
            replaced.put_back(false)?;
            Ok(n)
        }
        UndoOp::Trashed(items) => {
            let n = items.len();
            let first = items.first().map(|item| item.original_path()).unwrap_or_default();
            trash::os_limited::restore_all(items).map(|_| n).map_err(|e| trash_words(&e, &first))
        }
    }
}

/// Reverse a finished operation (the toast's **Undo**). Best effort.
pub fn undo(app: &mut FmApp, op: UndoOp, cx: &mut Context<FmApp>) {
    // Moved items go back where they were, and so do their tags.
    let moved_back: Vec<(PathBuf, PathBuf)> = match &op {
        UndoOp::Moved(pairs, _) => pairs.iter().map(|(from, to)| (to.clone(), from.clone())).collect(),
        _ => Vec::new(),
    };
    let cwd = app.cwd().to_path_buf();
    let task = cx.background_spawn(async move {
        let back = first_back(&op, &cwd);
        (undo_transfer(op), back)
    });
    cx.spawn(async move |this, cx| {
        let (result, back) = task.await;
        this.update(cx, |app, cx| {
            match result {
                Ok(n) => {
                    // The cursor goes to what is back, if its folder is still on screen.
                    if !app.lists_many_folders()
                        && let Some(path) = back.filter(|path| path.parent() == Some(app.cwd()))
                    {
                        app.tab_mut().pending_cursor = Some(path);
                    }
                    sidebar::move_tags(app, &moved_back, cx);
                    overlays::toast(app, format!("Undone for {}", plural(n as u64, "item")), cx)
                }
                Err(message) => overlays::toast_error(app, format!("Could not undo: {message}"), cx),
            }
            app.reload(cx);
        })
        .ok();
    })
    .detach();
}

// ── trash & delete ───────────────────────────────────────────────────────────

/// Why `path` cannot be taken out of its folder, if that is closed. Asked first: the trash would
/// keep a copy of what stays, and a deleted folder would lose what is in it before it fails.
fn held_back(path: &Path) -> Option<String> {
    let folder = path.parent()?;
    (transfer::exists(path) && !fs_model::can_write(folder)).then(|| format!("No access to {}", fs_model::short_name(folder)))
}

/// Move `paths` to the XDG trash.
pub fn trash_paths(app: &mut FmApp, paths: Vec<PathBuf>, cx: &mut Context<FmApp>) {
    if paths.is_empty() {
        return;
    }
    let trash_root = fs_model::trash_dir();
    if paths.iter().any(|p| p.starts_with(&trash_root)) {
        return overlays::toast_error(app, "Already in the trash. Shift+D deletes for good", cx);
    }
    let dirs: Vec<PathBuf> = paths.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
    let task = cx.background_spawn(async move {
        let ids = |items: &[trash::TrashItem]| items.iter().map(|i| i.id.clone()).collect::<HashSet<OsString>>();
        let before = trash::os_limited::list().ok().map(|items| ids(&items));
        let mut done: Vec<PathBuf> = Vec::new();
        let mut error = None;
        for path in &paths {
            if let Some(why) = held_back(path) {
                error.get_or_insert(why);
                continue;
            }
            match trash::delete(path) {
                Ok(()) => done.push(path.clone()),
                Err(e) => {
                    error.get_or_insert(trash_words(&e, path));
                }
            }
        }
        // What appeared in the trash and came from our paths is what Undo restores.
        let canonical: HashSet<PathBuf> = done
            .iter()
            .filter_map(|p| Some(fs::canonicalize(p.parent()?).ok()?.join(p.file_name()?)))
            .collect();
        let restorable: Vec<trash::TrashItem> = match (before, trash::os_limited::list()) {
            (Some(before), Ok(after)) => after
                .into_iter()
                .filter(|item| !before.contains(&item.id) && canonical.contains(&item.original_path()))
                .collect(),
            _ => Vec::new(),
        };
        (done, error, restorable)
    });
    cx.spawn(async move |this, cx| {
        let (trashed, error, restorable) = task.await;
        this.update(cx, |app, cx| {
            let done = trashed.len();
            sidebar::forget_paths(app, &trashed, cx);
            if done > 0 {
                let undo = (restorable.len() == done).then_some(UndoOp::Trashed(restorable));
                let text = format!("Moved {} to trash", describe(&trashed));
                overlays::show_toast(app, Toast { text: text.into(), error: false, open: None, undo }, cx);
            }
            if let Some(message) = error
                && done == 0
            {
                overlays::toast_error(app, format!("Not moved to trash: {message}"), cx);
            }
            let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
            reload_if_showing(app, &dirs, cx);
        })
        .ok();
    })
    .detach();
}

/// Delete for good (after the confirm dialog).
pub fn delete_permanently(_app: &mut FmApp, paths: Vec<PathBuf>, cx: &mut Context<FmApp>) {
    if paths.is_empty() {
        return;
    }
    let dirs: Vec<PathBuf> = paths.iter().filter_map(|p| p.parent().map(Path::to_path_buf)).collect();
    let task = cx.background_spawn(async move {
        let mut gone: Vec<PathBuf> = Vec::new();
        let mut error = None;
        for path in &paths {
            if let Some(why) = held_back(path) {
                error.get_or_insert(why);
                continue;
            }
            match transfer::remove_tree(path) {
                Ok(()) => {
                    // The trash's note about it would stay behind.
                    if let Some(note) = fs_model::trash_note(path) {
                        let _ = fs::remove_file(note);
                    }
                    gone.push(path.clone())
                }
                Err(e) => {
                    error.get_or_insert(fs_model::error_words(&e, path));
                }
            }
        }
        (error, gone)
    });
    cx.spawn(async move |this, cx| {
        let (error, gone) = task.await;
        this.update(cx, |app, cx| {
            sidebar::forget_paths(app, &gone, cx);
            match error {
                Some(message) => overlays::toast_error(app, format!("Could not delete: {message}"), cx),
                None => overlays::toast(app, format!("Deleted {} for good", describe(&gone)), cx),
            }
            let dirs: Vec<&Path> = dirs.iter().map(PathBuf::as_path).collect();
            reload_if_showing(app, &dirs, cx);
        })
        .ok();
    })
    .detach();
}

// ── new file / folder ────────────────────────────────────────────────────────

fn create_new(app: &mut FmApp, folder: bool, cx: &mut Context<FmApp>) {
    let Some(dir) = app.real_cwd().map(Path::to_path_buf) else {
        return overlays::toast_error(app, "Open a folder first: a tag is not a place for new files", cx);
    };
    let task = cx.background_spawn({
        let dir = dir.clone();
        async move {
            let base = if folder { "untitled folder" } else { "untitled" };
            // Retry if something grabs the name between the check and the create.
            for _ in 0..4 {
                let path = dir.join(transfer::unique_name(base, |n| transfer::exists(&dir.join(n))));
                let made = if folder {
                    fs::create_dir(&path)
                } else {
                    fs::OpenOptions::new().write(true).create_new(true).open(&path).map(|_| ())
                };
                match made {
                    Ok(()) => return Ok(path),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                    Err(e) => return Err(fs_model::error_words(&e, &path)),
                }
            }
            Err(format!("{base} is already there"))
        }
    });
    cx.spawn(async move |this, cx| {
        let result = task.await;
        this.update(cx, |app, cx| match result {
            Ok(path) if app.cwd() == dir => app.reload_and_focus(path, true, cx),
            Ok(_) => {}
            Err(message) => {
                let what = if folder { "folder" } else { "file" };
                overlays::toast_error(app, format!("Could not make the {what}: {message}"), cx)
            }
        })
        .ok();
    })
    .detach();
}

// ── action handlers ──────────────────────────────────────────────────────────

fn set_clipboard(app: &mut FmApp, mode: ClipMode, cx: &mut Context<FmApp>) {
    let paths = app.tab().targets();
    if paths.is_empty() {
        return;
    }
    let text = paths.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join("\n");
    cx.write_to_clipboard(ClipboardItem::new_string(text));
    let what = describe(&paths);
    let message = match mode {
        ClipMode::Copy => format!("{what} copied, P pastes"),
        ClipMode::Cut => format!("{what} cut, P moves"),
    };
    app.ops.clipboard = Some(Clipboard { mode, paths });
    overlays::toast(app, message, cx);
    cx.notify();
}

pub fn act_copy(app: &mut FmApp, _: &Copy, _window: &mut Window, cx: &mut Context<FmApp>) {
    set_clipboard(app, ClipMode::Copy, cx);
}

pub fn act_cut(app: &mut FmApp, _: &Cut, _window: &mut Window, cx: &mut Context<FmApp>) {
    set_clipboard(app, ClipMode::Cut, cx);
}

pub fn act_paste(app: &mut FmApp, _: &Paste, _window: &mut Window, cx: &mut Context<FmApp>) {
    let Some(clip) = app.ops.clipboard.clone().filter(|c| !c.paths.is_empty()) else {
        return overlays::toast(app, "Nothing to paste", cx);
    };
    let Some(dest) = app.real_cwd().map(Path::to_path_buf) else {
        return overlays::toast_error(app, "Open a folder first: nothing can be pasted into a tag", cx);
    };
    match clip.mode {
        ClipMode::Copy => start_job(app, clip.paths, dest, TransferKind::Copy, false, cx),
        ClipMode::Cut => start_job(app, clip.paths, dest, TransferKind::Move, true, cx),
    }
}

pub fn act_trash(app: &mut FmApp, _: &Trash, _window: &mut Window, cx: &mut Context<FmApp>) {
    let paths = app.tab().targets();
    trash_paths(app, paths, cx);
}

pub fn act_delete_permanently(app: &mut FmApp, _: &DeletePermanently, window: &mut Window, cx: &mut Context<FmApp>) {
    let paths = app.tab().targets();
    if !paths.is_empty() {
        overlays::confirm_delete(app, paths, window, cx);
    }
}

pub fn act_new_file(app: &mut FmApp, _: &NewFile, _window: &mut Window, cx: &mut Context<FmApp>) {
    create_new(app, false, cx);
}

pub fn act_new_folder(app: &mut FmApp, _: &NewFolder, _window: &mut Window, cx: &mut Context<FmApp>) {
    create_new(app, true, cx);
}

#[cfg(test)]
mod tests {
    use super::*;
    use transfer::ConflictInfo;

    #[test]
    fn cursor_lands_on_what_arrived() {
        let created = [PathBuf::from("/other/x"), PathBuf::from("/d/a copy.txt"), PathBuf::from("/d/b")];
        let (a, b, cwd) = (Path::new("/d/a.txt"), Path::new("/d/b.txt"), Path::new("/d"));
        assert_eq!(cursor_after(Some(a), Some(a), &created, cwd), Some("/d/a copy.txt".into()));
        assert_eq!(cursor_after(None, None, &created, cwd), Some("/d/a copy.txt".into()));
        // Moved on since, or shown elsewhere.
        assert_eq!(cursor_after(Some(a), Some(b), &created, cwd), None);
        assert_eq!(cursor_after(Some(a), Some(a), &created, Path::new("/e")), None);
    }

    #[test]
    fn nothing_leaves_a_closed_folder() {
        use std::os::unix::fs::PermissionsExt;
        // SAFETY: geteuid has no preconditions.
        if unsafe { libc::geteuid() } == 0 {
            return; // root may write anywhere
        }
        let dir = std::env::temp_dir().join(format!("ashd-fm-held-{}", std::process::id()));
        fs::create_dir_all(dir.join("in")).unwrap();
        assert_eq!(held_back(&dir.join("in")), None);
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o555)).unwrap();
        assert_eq!(held_back(&dir.join("in")), Some(format!("No access to {}", name_of(&dir))));
        fs::set_permissions(&dir, fs::Permissions::from_mode(0o755)).unwrap();
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn undo_finds_what_comes_back() {
        let dir = std::env::temp_dir();
        let pairs = vec![("/elsewhere/a".into(), "/x/a".into()), (dir.join("b"), "/x/b".into())];
        assert_eq!(first_back(&UndoOp::Moved(pairs, Replaced::default()), &dir), Some(dir.join("b")));
        assert_eq!(first_back(&UndoOp::Created(vec![dir.join("b")], Replaced::default()), &dir), None);
    }

    /// Answers every conflict with Replace.
    struct Replacing;

    impl Host for Replacing {
        fn totals(&mut self, _: u64, _: u64) {}
        fn progress(&mut self, _: u64, _: u64) {}
        fn conflict(&mut self, _: ConflictInfo) -> Option<Reply> {
            Some(Reply { resolution: Resolution::Replace, apply_to_all: true })
        }
    }

    /// `in/` and `out/` in a fresh folder; `out/a.txt` is "old", and each of `incoming` is in `in/`.
    fn clash(tag: &str, incoming: &[&str]) -> (PathBuf, Vec<PathBuf>, PathBuf) {
        let dir = std::env::temp_dir().join(format!("ashd-fm-undo-{}-{tag}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let (from, out) = (dir.join("in"), dir.join("out"));
        fs::create_dir_all(&from).unwrap();
        fs::create_dir_all(&out).unwrap();
        fs::write(out.join("a.txt"), "old").unwrap();
        let sources = incoming.iter().map(|name| from.join(name)).collect::<Vec<_>>();
        for src in &sources {
            fs::write(src, "new").unwrap();
        }
        (dir, sources, out)
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> =
            fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
        names.sort();
        names
    }

    fn run(sources: &[PathBuf], out: &Path, kind: TransferKind) -> Outcome {
        transfer::run_transfer(sources, out, kind, &Control::default(), &mut Replacing).unwrap()
    }

    #[test]
    fn the_toast_says_what_was_replaced() {
        let two = [PathBuf::from("/in/a.txt"), PathBuf::from("/in/b.txt")];
        let mut outcome = Outcome { items: 2, files: 2, ..Default::default() };
        assert_eq!(done_text(TransferKind::Copy, &two, &outcome, false), "Copied 2 files");
        outcome.gave_way = 1;
        assert_eq!(done_text(TransferKind::Copy, &two, &outcome, false), "Copied 2 files, 1 replaced");
        outcome.skipped = 3;
        assert_eq!(done_text(TransferKind::Move, &two, &outcome, false), "Moved 2 files, 1 replaced, 3 skipped");
        let one = Outcome { items: 1, files: 1, gave_way: 1, ..Default::default() };
        assert_eq!(done_text(TransferKind::Copy, &two[..1], &one, false), "Copied a.txt, 1 replaced");
        // A folder merged into one that was there: what gave way inside is counted.
        let merged = Outcome { items: 1, files: 214, gave_way: 12, replaced: 1, ..Default::default() };
        assert_eq!(done_text(TransferKind::Copy, &two[..1], &merged, false), "Copied a.txt, 12 replaced");
    }

    #[test]
    fn undo_is_offered_only_when_it_undoes_everything() {
        let created = vec![PathBuf::from("/out/new.txt")];
        let over = vec![(PathBuf::from("/in/a.txt"), PathBuf::from("/out/a.txt"))];
        // Nothing gave way: as ever.
        let mut plain = Outcome { created: created.clone(), undoable: true, ..Default::default() };
        assert!(matches!(undo_for(TransferKind::Copy, &mut plain), Some(UndoOp::Created(paths, _)) if paths == created));
        let mut moved = Outcome { created: created.clone(), moved: over.clone(), undoable: true, ..Default::default() };
        assert!(matches!(undo_for(TransferKind::Move, &mut moved), Some(UndoOp::Moved(pairs, _)) if pairs == over));
        // Something gave way for good: no Undo, not even for what was new beside it.
        let mut lost = Outcome { created, over, undoable: false, ..Default::default() };
        assert!(undo_for(TransferKind::Copy, &mut lost).is_none());
        // Nothing was done.
        assert!(undo_for(TransferKind::Copy, &mut Outcome { undoable: true, ..Default::default() }).is_none());
    }

    #[test]
    fn undo_puts_back_what_a_copy_replaced() {
        let (dir, sources, out) = clash("copy", &["a.txt"]);
        let mut outcome = run(&sources, &out, TransferKind::Copy);
        assert_eq!(done_text(TransferKind::Copy, &sources, &outcome, false), "Copied a.txt, 1 replaced");
        assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "new");
        let op = undo_for(TransferKind::Copy, &mut outcome).expect("the old file is kept: Undo is offered");
        assert_eq!(first_back(&op, &out), Some(out.join("a.txt")));
        assert_eq!(undo_transfer(op), Ok(1));
        assert_eq!(names(&out), ["a.txt"]);
        assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(&sources[0]).unwrap(), "new");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn undo_puts_back_what_a_move_replaced() {
        let (dir, sources, out) = clash("move", &["a.txt", "b.txt"]);
        let mut outcome = run(&sources, &out, TransferKind::Move);
        assert_eq!(done_text(TransferKind::Move, &sources, &outcome, false), "Moved 2 files, 1 replaced");
        assert_eq!((names(&dir.join("in")).len(), fs::read_to_string(out.join("a.txt")).unwrap()), (0, "new".into()));
        let op = undo_for(TransferKind::Move, &mut outcome).expect("the old file is kept: Undo is offered");
        assert_eq!(undo_transfer(op), Ok(2));
        assert_eq!(names(&dir.join("in")), ["a.txt", "b.txt"]);
        assert_eq!(names(&out), ["a.txt"]);
        assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "old");
        assert_eq!(fs::read_to_string(&sources[0]).unwrap(), "new");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn what_was_kept_goes_when_the_offer_goes() {
        let (dir, sources, out) = clash("drop", &["a.txt"]);
        let mut outcome = run(&sources, &out, TransferKind::Copy);
        let op = undo_for(TransferKind::Copy, &mut outcome).unwrap();
        assert_eq!(names(&out).len(), 2, "the new a.txt, and the old one in a folder of ours");
        // The toast went away, or another took its place.
        drop(op);
        for _ in 0..200 {
            if names(&out).len() == 1 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(names(&out), ["a.txt"]);
        assert_eq!(fs::read_to_string(out.join("a.txt")).unwrap(), "new");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_merged_folder_has_no_undo_and_the_toast_says_what_gave_way() {
        let (dir, _, out) = clash("merge", &[]);
        let src = dir.join("in/d");
        fs::create_dir_all(&src).unwrap();
        fs::create_dir_all(out.join("d")).unwrap();
        for (path, text) in [(src.join("same"), "new"), (src.join("more"), "new"), (out.join("d/same"), "old")] {
            fs::write(path, text).unwrap();
        }
        let sources = [src, dir.join("in/fresh.txt")];
        fs::write(&sources[1], "new").unwrap();
        let mut outcome = run(&sources, &out, TransferKind::Copy);
        assert_eq!(done_text(TransferKind::Copy, &sources, &outcome, false), "Copied 3 files, 1 replaced");
        // fresh.txt alone could be undone; that would not be the Undo of this job.
        assert!(undo_for(TransferKind::Copy, &mut outcome).is_none());
        assert_eq!(names(&out), ["a.txt", "d", "fresh.txt"]);
        fs::remove_dir_all(dir).unwrap();
    }
}
