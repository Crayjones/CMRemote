//! File sessions: browsing and transfers for SFTP and FTP.
//!
//! The application sends requests and reads events through the session's control. Browsing and
//! transfers run side by side, so a long upload does not block the view of a folder.
use super::{BackendControl, Failure, ffi::{FileAction, FileEntry, FileEvent, FileRequest, FileState}, transport::Phase};
use std::{collections::VecDeque, fs::File, future::Future, path::{Path, PathBuf}, sync::Mutex, time::{Duration, Instant, SystemTime, UNIX_EPOCH}};
use tokio::{sync::Notify, time::sleep};

/// Servers close idle connections, often after five minutes.
const IDLE: Duration = Duration::from_secs(30);
const PROGRESS: Duration = Duration::from_millis(100);
const PATH_BYTES: usize = 4096;
/// Links in a folder tree can lead back to it on servers that do not mark them.
const DEPTH: usize = 128;
pub const UNKNOWN_MODE: u32 = u32::MAX;
pub const UNKNOWN_TIME: i64 = -1;

pub enum Problem {
    /// The server or this computer refused one operation. The session goes on.
    Refused(String),
    /// The connection is gone.
    Lost,
}
pub type Attempt<T> = Result<T, Problem>;
pub fn refused<T>(text: impl Into<String>) -> Attempt<T> { Err(Problem::Refused(text.into())) }

/// What a protocol can do with the server's files. Paths are absolute, with forward slashes.
#[allow(async_fn_in_trait)] // only used on the session's own thread
pub trait Remote {
    /// The folder's complete path and what is in it, without "." and "..". An empty path is
    /// the folder that the server starts in.
    async fn list(&mut self, path: &str) -> Attempt<(String, Vec<FileEntry>)>;
    async fn make_folder(&mut self, path: &str) -> Attempt<()>;
    async fn rename(&mut self, from: &str, to: &str) -> Attempt<()>;
    async fn remove_file(&mut self, path: &str) -> Attempt<()>;
    async fn remove_folder(&mut self, path: &str) -> Attempt<()>;
    async fn set_mode(&mut self, path: &str, mode: u32) -> Attempt<()>;
    async fn download(&mut self, path: &str, into: &mut File, progress: &mut Progress<'_>) -> Attempt<()>;
    async fn upload(&mut self, from: &mut File, path: &str, progress: &mut Progress<'_>) -> Attempt<()>;
    /// Keeps an idle connection open.
    async fn idle(&mut self) -> Attempt<()>;
}

// Queue ---------------------------------------------------------------------------------------

#[derive(Default)]
struct State { browse: VecDeque<FileRequest>, transfer: VecDeque<FileRequest>, running: Vec<u64>, canceled: Vec<u64>, events: Vec<FileEvent> }
/// Shared by the application and the session's thread.
#[derive(Default)]
pub struct Queue { state: Mutex<State>, browse: Notify, transfer: Notify, canceled: Notify }
fn transfers(action: FileAction) -> bool { matches!(action, FileAction::Download | FileAction::Upload) }
fn event(id: u64, state: FileState) -> FileEvent { FileEvent { id, state, path: String::new(), entries: Vec::new(), done: 0, total: 0, text: String::new() } }
impl Queue {
    pub fn request(&self, request: FileRequest) {
        let transfer = transfers(request.action); let mut state = self.state.lock().unwrap();
        if transfer { state.transfer.push_back(request); } else { state.browse.push_back(request); }
        drop(state); if transfer { self.transfer.notify_one(); } else { self.browse.notify_one(); }
    }
    /// Returns whether the event list changed.
    pub fn cancel(&self, id: u64) -> bool {
        let mut state = self.state.lock().unwrap(); let State { browse, transfer, running, canceled, events } = &mut *state;
        let waiting = browse.len() + transfer.len(); browse.retain(|request| request.id != id); transfer.retain(|request| request.id != id);
        if browse.len() + transfer.len() < waiting { events.push(event(id, FileState::Canceled)); return true; }
        if running.contains(&id) { canceled.push(id); drop(state); self.canceled.notify_waiters(); }
        false
    }
    pub fn events(&self) -> Vec<FileEvent> { std::mem::take(&mut self.state.lock().unwrap().events) }
    async fn next(&self, transfer: bool) -> FileRequest {
        let ready = if transfer { &self.transfer } else { &self.browse };
        loop {
            {
                let mut state = self.state.lock().unwrap();
                if let Some(request) = if transfer { state.transfer.pop_front() } else { state.browse.pop_front() } { state.running.push(request.id); return request; }
            }
            ready.notified().await;
        }
    }
    async fn stopped(&self, id: u64) {
        loop {
            let changed = self.canceled.notified(); tokio::pin!(changed); changed.as_mut().enable();
            if self.state.lock().unwrap().canceled.contains(&id) { return; }
            changed.await;
        }
    }
    pub(super) fn publish(&self, event: FileEvent) {
        let mut state = self.state.lock().unwrap();
        if event.state == FileState::Progress {
            // The application only needs the latest one.
            if let Some(old) = state.events.iter_mut().find(|old| old.id == event.id && old.state == FileState::Progress) { *old = event; return; }
        } else { state.running.retain(|id| *id != event.id); state.canceled.retain(|id| *id != event.id); }
        state.events.push(event);
    }
}

/// Counts what a request has done and reports it from time to time.
pub struct Progress<'a> { control: &'a BackendControl, id: u64, path: String, done: u64, total: u64, reported: Instant }
impl Progress<'_> {
    pub fn add(&mut self, amount: u64) { self.done += amount; if self.reported.elapsed() >= PROGRESS { self.report(); } }
    fn at(&mut self, path: &str) { path.clone_into(&mut self.path); }
    fn report(&mut self) {
        self.reported = Instant::now();
        let (done, total) = (self.done, self.total.max(self.done));
        self.control.file_event(FileEvent { path: self.path.clone(), done, total, ..event(self.id, FileState::Progress) });
    }
}

// Session -------------------------------------------------------------------------------------

/// Runs the session until it is stopped or the connection ends. `connect` gives transfers a
/// connection of their own. Servers that allow only one per user share the first.
pub async fn serve<R: Remote>(control: &BackendControl, first: R, connect: impl AsyncFn() -> Attempt<R>, ended: impl Future<Output = ()>) -> Result<(), Failure> {
    let queue = control.files(); let shared = tokio::sync::Mutex::new(Some(first)); control.phase(Phase::Connected);
    let browse = async {
        loop {
            let request = tokio::select! { biased;
                request = queue.next(false) => request,
                _ = sleep(IDLE) => {
                    // While a transfer uses it, the connection is not idle.
                    if let Ok(mut shared) = shared.try_lock() && let Some(remote) = &mut *shared && matches!(remote.idle().await, Err(Problem::Lost)) { return Err(Failure::Channel); }
                    continue;
                },
            };
            run_shared(control, &request, &mut *shared.lock().await, &connect).await?;
        }
    };
    let transfer = async {
        let mut own: Option<R> = None;
        loop {
            let request = tokio::select! { biased;
                request = queue.next(true) => request,
                _ = sleep(IDLE), if own.is_some() => { own = None; continue; },
            };
            if own.is_none() { own = connect().await.ok(); }
            match &mut own {
                Some(remote) => if run(control, &request, remote).await != Outcome::Finished { own = None; },
                None => run_shared(control, &request, &mut *shared.lock().await, &connect).await?,
            }
        }
    };
    tokio::select! { biased;
        _ = control.cancelled() => Err(Failure::Cancelled),
        result = browse => result,
        result = transfer => result,
        _ = ended => Err(Failure::Channel),
    }
}

async fn run_shared<R: Remote>(control: &BackendControl, request: &FileRequest, shared: &mut Option<R>, connect: &impl AsyncFn() -> Attempt<R>) -> Result<(), Failure> {
    match run(control, request, shared.as_mut().ok_or(Failure::Channel)?).await {
        Outcome::Finished => return Ok(()),
        Outcome::Lost => return Err(Failure::Channel),
        Outcome::Interrupted => *shared = None,
    }
    // The server may need a moment to notice that the old connection is gone.
    for wait in [0, 500, 2000] {
        sleep(Duration::from_millis(wait)).await;
        if let Ok(remote) = connect().await { *shared = Some(remote); return Ok(()); }
    }
    Err(Failure::Channel)
}

/// An interrupted request leaves its connection in the middle of an exchange: the next request
/// would take the answer to this one for its own.
#[derive(PartialEq)]
enum Outcome { Finished, Interrupted, Lost }
async fn run<R: Remote>(control: &BackendControl, request: &FileRequest, remote: &mut R) -> Outcome {
    let mut progress = Progress { control, id: request.id, path: String::new(), done: 0, total: 0, reported: Instant::now() };
    let result = tokio::select! { biased;
        _ = control.files().stopped(request.id) => None,
        result = perform(request, remote, &mut progress) => Some(result),
    };
    let done = progress.done; let outcome = |state| FileEvent { path: request.path.clone(), done, total: done, ..event(request.id, state) };
    let (answer, outcome) = match result {
        None => (outcome(FileState::Canceled), Outcome::Interrupted),
        Some(Ok(Answer::Listed(path, entries))) => (FileEvent { path, entries, ..event(request.id, FileState::Listed) }, Outcome::Finished),
        Some(Ok(Answer::Done(text))) => (FileEvent { text, ..outcome(FileState::Done) }, Outcome::Finished),
        Some(Err(Problem::Refused(text))) => (FileEvent { text: plain(&text), ..outcome(FileState::Failed) }, Outcome::Finished),
        Some(Err(Problem::Lost)) => (FileEvent { text: "The connection was lost.".into(), ..outcome(FileState::Failed) }, Outcome::Lost),
    };
    control.file_event(answer); outcome
}
// Servers write these texts.
fn plain(text: &str) -> String {
    let text: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(600).collect(); text.trim().to_owned()
}

enum Answer { Listed(String, Vec<FileEntry>), Done(String) }
async fn perform<R: Remote>(request: &FileRequest, remote: &mut R, progress: &mut Progress<'_>) -> Attempt<Answer> {
    let path = request.path.as_str(); valid(path)?; let done = || Ok(Answer::Done(String::new()));
    match request.action {
        FileAction::List => { let (path, entries) = remote.list(path).await?; Ok(Answer::Listed(path, entries)) },
        FileAction::MakeFolder => { remote.make_folder(path).await?; done() },
        FileAction::Rename => { valid(&request.target)?; remote.rename(path, &request.target).await?; done() },
        FileAction::SetMode => { remote.set_mode(path, request.mode).await?; done() },
        FileAction::Delete => { if request.folder { remove_tree(remote, path, progress).await?; } else { remote.remove_file(path).await?; } done() },
        FileAction::Download => download(request, remote, progress).await.map(Answer::Done),
        FileAction::Upload => { valid(&request.target)?; upload(request, remote, progress).await.map(Answer::Done) },
        _ => refused("Unknown request."),
    }
}
fn valid(path: &str) -> Attempt<()> {
    if path.len() > PATH_BYTES || path.contains(['\0', '\r', '\n']) { return refused("The name is too long or contains a line break."); } Ok(())
}
pub fn join(folder: &str, name: &str) -> String { if folder.ends_with('/') { format!("{folder}{name}") } else { format!("{folder}/{name}") } }

async fn remove_tree<R: Remote>(remote: &mut R, path: &str, progress: &mut Progress<'_>) -> Attempt<()> {
    // Each folder comes up twice: to empty it, then to remove it. Links are removed, not followed.
    let mut open = vec![(path.to_owned(), 0, false)];
    while let Some((path, depth, emptied)) = open.pop() {
        progress.at(&path);
        if emptied { remote.remove_folder(&path).await?; progress.add(1); continue; }
        if depth > DEPTH { return refused(format!("{path} is nested too deeply.")); }
        let (_, entries) = remote.list(&path).await?; open.push((path.clone(), depth, true));
        for entry in entries {
            let name = checked(&entry.name)?; let child = join(&path, name);
            if entry.folder && !entry.link { open.push((child, depth + 1, false)); } else { remote.remove_file(&child).await?; progress.add(1); }
        }
    }
    Ok(())
}
/// A name from the server that stays inside its folder.
fn checked(name: &str) -> Attempt<&str> {
    if matches!(name, "" | "." | "..") || name.contains(['/', '\0', '\r', '\n']) { return refused(format!("The server sent an unusable file name: {name:?}")); } Ok(name)
}

// Download ------------------------------------------------------------------------------------

/// The name for a server's file on this computer. It cannot lead out of the chosen folder.
pub fn local_name(name: &str, windows: bool) -> Option<String> {
    checked(name).ok()?; if !windows { return Some(name.to_owned()); }
    let mut safe: String = name.chars().map(|c| if c.is_control() || r#"<>:"\|?*"#.contains(c) { '_' } else { c }).collect();
    if safe.ends_with(['.', ' ']) { safe.pop(); safe.push('_'); }
    // CON, NUL and the like are devices, with any extension.
    let stem = safe.split('.').next().unwrap_or_default().trim_end().to_ascii_uppercase();
    let numbered = |prefix: &str| stem.strip_prefix(prefix).is_some_and(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit());
    if matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$") || numbered("COM") || numbered("LPT") { safe.insert(0, '_'); }
    Some(safe)
}
fn local<T>(path: &Path, result: std::io::Result<T>) -> Attempt<T> { result.map_err(|error| Problem::Refused(format!("{}: {error}", path.display()))) }
/// A download that has not finished yet. It gets its real name when it is complete.
struct Part { path: PathBuf, complete: bool }
impl Drop for Part { fn drop(&mut self) { if !self.complete { let _ = std::fs::remove_file(&self.path); } } }
struct Item { remote: String, local: PathBuf, size: u64, modified: i64 }

async fn download<R: Remote>(request: &FileRequest, remote: &mut R, progress: &mut Progress<'_>) -> Attempt<String> {
    let target = PathBuf::from(&request.target);
    if !request.replace && target.symlink_metadata().is_ok() { return refused(format!("{} already exists.", target.display())); }
    let mut files = Vec::new(); let mut skipped = 0_usize;
    if request.folder {
        progress.at(&request.path); let mut open = vec![(request.path.clone(), target, 0)];
        while let Some((path, into, depth)) = open.pop() {
            if depth > DEPTH { return refused(format!("{path} is nested too deeply.")); }
            let (_, entries) = remote.list(&path).await?; local(&into, std::fs::create_dir_all(&into))?;
            for entry in entries {
                // Links to folders can lead back here, and devices never end.
                let Some(name) = local_name(&entry.name, cfg!(windows)).filter(|_| !(entry.folder && entry.link) && !entry.special) else { skipped += 1; continue; };
                let (child, place) = (join(&path, &entry.name), into.join(name));
                if entry.folder { open.push((child, place, depth + 1)); } else { progress.total += entry.size; files.push(Item { remote: child, local: place, size: entry.size, modified: entry.modified }); }
            }
        }
    } else {
        progress.total = request.size; files.push(Item { remote: request.path.clone(), local: target, size: request.size, modified: request.modified });
    }
    for item in files {
        progress.at(&item.remote); progress.report(); let before = progress.done;
        let mut name = item.local.as_os_str().to_owned(); name.push(".part"); let mut part = Part { path: name.into(), complete: false };
        let mut file = local(&part.path, File::create(&part.path))?;
        remote.download(&item.remote, &mut file, progress).await?;
        if let Ok(seconds) = u64::try_from(item.modified) { let _ = file.set_modified(UNIX_EPOCH + Duration::from_secs(seconds)); }
        local(&part.path, file.sync_all())?; drop(file);
        local(&item.local, std::fs::rename(&part.path, &item.local))?; part.complete = true;
        // A file that changed since it was listed must not distort the rest of the count.
        progress.total = (progress.total + (progress.done - before)).saturating_sub(item.size);
    }
    Ok(if skipped == 0 { String::new() } else { format!("{skipped} {} not downloaded: links to folders, devices, or names that this computer cannot use.", if skipped == 1 { "item was" } else { "items were" }) })
}

// Upload --------------------------------------------------------------------------------------

async fn upload<R: Remote>(request: &FileRequest, remote: &mut R, progress: &mut Progress<'_>) -> Attempt<String> {
    let source = PathBuf::from(&request.path); let details = local(&source, std::fs::metadata(&source))?;
    let mut files = Vec::new(); let mut skipped = 0_usize;
    if details.is_dir() {
        let mut open = vec![(source, request.target.clone(), 0)];
        while let Some((from, path, depth)) = open.pop() {
            if depth > DEPTH { return refused(format!("{} is nested too deeply.", from.display())); }
            progress.at(&path); ensure_folder(remote, &path).await?;
            for entry in local(&from, std::fs::read_dir(&from))? {
                let entry = local(&from, entry)?; let kind = local(&entry.path(), entry.file_type())?;
                let Some(name) = entry.file_name().to_str().map(str::to_owned).filter(|name| valid(name).is_ok()) else { skipped += 1; continue; };
                let child = join(&path, &name);
                if kind.is_dir() { open.push((entry.path(), child, depth + 1)); continue; }
                match std::fs::metadata(entry.path()) {
                    Ok(details) if details.is_file() => { progress.total += details.len(); files.push((entry.path(), child)); },
                    _ => skipped += 1,
                }
            }
        }
    } else if details.is_file() { progress.total = details.len(); files.push((source, request.target.clone())); }
    else { return refused(format!("{} is not a file or folder.", source.display())); }
    for (from, path) in files {
        progress.at(&path); progress.report();
        let mut file = local(&from, File::open(&from))?; remote.upload(&mut file, &path, progress).await?;
    }
    Ok(if skipped == 0 { String::new() } else { format!("{skipped} {} not uploaded: links to folders, devices, or unusable names.", if skipped == 1 { "item was" } else { "items were" }) })
}
async fn ensure_folder<R: Remote>(remote: &mut R, path: &str) -> Attempt<()> {
    match remote.make_folder(path).await {
        // Servers explain an existing folder in their own words, or not at all.
        Err(Problem::Refused(text)) => match remote.list(path).await { Ok(_) => Ok(()), Err(Problem::Lost) => Err(Problem::Lost), Err(_) => refused(text) },
        result => result,
    }
}
pub fn unix_time(time: SystemTime) -> i64 { time.duration_since(UNIX_EPOCH).map_or(UNKNOWN_TIME, |since| since.as_secs() as i64) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn names_from_the_server_stay_in_the_chosen_folder() {
        for name in ["", ".", "..", "../x", "a/b", "/etc/passwd", "a\0b"] { for windows in [false, true] { assert_eq!(local_name(name, windows), None, "{name:?}"); } }
        assert_eq!(local_name("a\\b:c", false).as_deref(), Some("a\\b:c"));
        for (name, safe) in [("..\\..\\x", ".._.._x"), ("C:\\x", "C__x"), ("a:b", "a_b"), ("con", "_con"), ("COM1.txt", "_COM1.txt"), ("nul .x", "_nul .x"), ("end.", "end_"), ("COM10", "COM10"), ("caf\u{e9} 1.txt", "caf\u{e9} 1.txt")] {
            assert_eq!(local_name(name, true).as_deref(), Some(safe));
        }
    }
    #[test]
    fn a_waiting_request_can_be_canceled_and_progress_is_not_queued_up() {
        let queue = Queue::default(); let request = |id, action| FileRequest { id, action, path: "/a".into(), target: "/b".into(), folder: false, replace: false, mode: 0, size: 0, modified: 0 };
        queue.request(request(1, FileAction::Upload)); queue.request(request(2, FileAction::Upload)); assert!(queue.cancel(2)); assert!(!queue.cancel(2));
        let events = queue.events(); assert_eq!(events.len(), 1); assert_eq!((events[0].id, events[0].state), (2, FileState::Canceled));
        for done in [1, 2, 3] { queue.publish(FileEvent { done, ..event(1, FileState::Progress) }); }
        let events = queue.events(); assert_eq!(events.len(), 1); assert_eq!(events[0].done, 3);
    }
}
