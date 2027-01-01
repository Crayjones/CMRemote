//! What a file session must be able to do, whichever protocol and server is behind it.
use remotemanager_core::ssh::{ffi::{FileAction, FileEntry, FileEvent, FileRequest, FileState}, transport::{BackendControl, Phase}};
use std::{collections::BTreeMap, fs, path::{Path, PathBuf}, thread, time::{Duration, Instant, UNIX_EPOCH}};

const LIMIT: Duration = Duration::from_secs(60);
pub struct Folder(pub PathBuf);
impl Folder {
    pub fn new(name: &str) -> Self { let path = std::env::temp_dir().join(format!("cmremote-{name}-{}", uuid::Uuid::new_v4())); fs::create_dir_all(&path).unwrap(); Self(path.canonicalize().unwrap()) }
}
impl Drop for Folder { fn drop(&mut self) { let _ = fs::remove_dir_all(&self.0); } }

pub struct Session { pub control: Box<BackendControl>, next: u64, seen: Vec<FileEvent> }
pub fn request(action: FileAction, path: &str) -> FileRequest { FileRequest { id: 0, action, path: path.into(), target: String::new(), folder: false, replace: false, mode: 0, size: 0, modified: -1 } }
impl Session {
    /// Trusts the server's key or certificate and waits for the connection.
    pub fn new(control: Box<BackendControl>) -> Self {
        let deadline = Instant::now() + LIMIT;
        loop {
            let event = control.poll(); if event.host_pending { assert!(control.host_answer(&event.host_request, true)); }
            match event.phase { 6 => return Self { control, next: 0, seen: Vec::new() }, 7.. => panic!("{}", event.error), _ => {} }
            assert!(Instant::now() < deadline, "phase {}", event.phase); thread::sleep(Duration::from_millis(5));
        }
    }
    pub fn start(&mut self, request: FileRequest) -> u64 { self.next += 1; self.control.file_request(FileRequest { id: self.next, ..request }).unwrap(); self.next }
    pub fn event(&mut self, id: u64, wanted: impl Fn(FileState) -> bool) -> FileEvent {
        let deadline = Instant::now() + LIMIT;
        loop {
            self.seen.extend(self.control.file_events());
            if let Some(index) = self.seen.iter().position(|event| event.id == id && wanted(event.state)) { return self.seen.remove(index); }
            assert!(Instant::now() < deadline, "no answer; phase {:?}, {}", self.control.poll().phase, self.control.poll().error); thread::sleep(Duration::from_millis(2));
        }
    }
    pub fn end(&mut self, request: FileRequest) -> FileEvent { let id = self.start(request); self.event(id, |state| state != FileState::Progress) }
    pub fn done(&mut self, request: FileRequest) -> FileEvent { let what = format!("{:?} {} -> {}", request.action, request.path, request.target); let event = self.end(request); assert!(matches!(event.state, FileState::Done | FileState::Listed), "{what}: {}", event.text); event }
    pub fn refused(&mut self, request: FileRequest) -> String { let event = self.end(request); assert_eq!(event.state, FileState::Failed, "{event:?}"); assert!(!event.text.is_empty()); event.text }
    pub fn list(&mut self, path: &str) -> BTreeMap<String, FileEntry> { self.done(request(FileAction::List, path)).entries.into_iter().map(|entry| (entry.name.clone(), entry)).collect() }
    pub fn stop(self) { self.control.stop(); let deadline = Instant::now() + LIMIT; while self.control.drain().phase != Phase::Cancelled { assert!(Instant::now() < deadline); thread::sleep(Duration::from_millis(2)); } }
}
fn text(path: &Path) -> String { path.to_str().unwrap().into() }
fn tree(root: &Path) -> BTreeMap<String, Option<Vec<u8>>> {
    let mut found = BTreeMap::new(); let mut open = vec![root.to_owned()];
    while let Some(folder) = open.pop() {
        for entry in fs::read_dir(folder).unwrap() {
            let path = entry.unwrap().path(); let name = text(path.strip_prefix(root).unwrap());
            if path.is_dir() { open.push(path); found.insert(name, None); } else { found.insert(name, Some(fs::read(path).unwrap())); }
        }
    }
    found
}

/// Works in a new folder below `parent` on the server and removes it at the end.
pub fn run(session: &mut Session, parent: &str) {
    let local = Folder::new("files"); let base = format!("{}/cmremote test {}", parent.trim_end_matches('/'), &uuid::Uuid::new_v4().simple().to_string()[..8]);
    let source = local.0.join("source"); fs::create_dir_all(source.join("inner/empty")).unwrap();
    let big: Vec<u8> = (0..9_000_001_u32).map(|value| (value.wrapping_mul(2_654_435_761) >> 13) as u8).collect();
    fs::write(source.join("big.bin"), &big).unwrap(); fs::write(source.join("inner/caf\u{e9} \u{754c}.txt"), "line\r\nline\nend").unwrap(); fs::write(source.join("inner/nothing"), "").unwrap();
    let transfer = |action, from: &str, to: &str| FileRequest { target: to.into(), ..request(action, from) };

    session.done(request(FileAction::MakeFolder, &base)); assert!(session.list(&base).is_empty()); session.refused(request(FileAction::MakeFolder, &base));
    let listed = session.end(request(FileAction::List, &base)); assert_eq!(listed.path, base, "the server reports the same path");
    // A folder with everything in it, both ways. Text files must not be converted.
    let there = format!("{base}/copy"); let sent = session.done(transfer(FileAction::Upload, &text(&source), &there)); assert_eq!((sent.done, sent.text.as_str()), (9_000_001 + 14, ""));
    let entries = session.list(&there); assert_eq!(entries.keys().map(String::as_str).collect::<Vec<_>>(), ["big.bin", "inner"]); assert!(entries["inner"].folder && !entries["big.bin"].folder); assert_eq!(entries["big.bin"].size, 9_000_001);
    let back = local.0.join("back"); let received = session.done(FileRequest { folder: true, ..transfer(FileAction::Download, &there, &text(&back)) }); assert_eq!(received.done, 9_000_001 + 14); assert_eq!(tree(&back), tree(&source));
    // Uploading it again merges into the folder that is there now.
    fs::write(source.join("inner/new"), "new").unwrap(); session.done(FileRequest { replace: true, ..transfer(FileAction::Upload, &text(&source), &there) }); assert_eq!(session.list(&format!("{there}/inner")).len(), 4);

    // One file: never over an existing one unless asked, and with its date.
    let file = format!("{there}/inner/new"); let place = local.0.join("new"); let entry = session.list(&format!("{there}/inner"))["new"].clone();
    let get = FileRequest { size: entry.size, modified: entry.modified, ..transfer(FileAction::Download, &file, &text(&place)) };
    session.done(get.clone()); assert_eq!(fs::read(&place).unwrap(), b"new");
    if entry.modified >= 0 { assert_eq!(place.metadata().unwrap().modified().unwrap().duration_since(UNIX_EPOCH).unwrap().as_secs() as i64, entry.modified); }
    fs::write(&place, "mine").unwrap(); assert!(session.refused(get.clone()).contains("already exists")); assert_eq!(fs::read(&place).unwrap(), b"mine");
    session.done(FileRequest { replace: true, ..get }); assert_eq!(fs::read(&place).unwrap(), b"new"); assert!(!local.0.join("new.part").exists());

    session.done(transfer(FileAction::Rename, &file, &format!("{base}/moved \u{fc}"))); assert!(session.list(&base).contains_key("moved \u{fc}"));
    session.refused(transfer(FileAction::Rename, &format!("{base}/moved \u{fc}"), &format!("{there}/big.bin"))); assert_eq!(session.list(&there)["big.bin"].size, 9_000_001);
    let mode = session.end(FileRequest { mode: 0o640, ..request(FileAction::SetMode, &format!("{base}/moved \u{fc}")) }); let known = session.list(&base)["moved \u{fc}"].mode;
    if mode.state == FileState::Done && known != u32::MAX { assert_eq!(known, 0o640); } else { println!("permissions: {:?} {}", mode.state, mode.text); }

    // Browsing goes on during a transfer, and a canceled one leaves the session working.
    let slow = session.start(transfer(FileAction::Upload, &text(&source.join("big.bin")), &format!("{base}/canceled"))); let waiting = session.start(transfer(FileAction::Upload, &text(&source.join("big.bin")), &format!("{base}/never")));
    // Canceled at once: a fast server would finish the first upload during the listing and start this one.
    session.control.file_cancel(waiting); assert_eq!(session.event(waiting, |state| state != FileState::Progress).state, FileState::Canceled); session.list(&base);
    session.control.file_cancel(slow); session.event(slow, |state| matches!(state, FileState::Canceled | FileState::Done));
    let fetch = session.start(transfer(FileAction::Download, &format!("{there}/big.bin"), &text(&local.0.join("half")))); session.event(fetch, |state| state == FileState::Progress); session.control.file_cancel(fetch);
    if session.event(fetch, |state| matches!(state, FileState::Canceled | FileState::Done)).state == FileState::Canceled { assert!(!local.0.join("half").exists() && !local.0.join("half.part").exists()); }
    session.done(transfer(FileAction::Upload, &text(&place), &format!("{base}/after"))); let entries = session.list(&base); assert_eq!(entries["after"].size, 3); assert!(!entries.contains_key("never"));

    for (action, path) in [(FileAction::List, "missing"), (FileAction::Delete, "missing"), (FileAction::Download, "missing")] { let text = session.refused(transfer(action, &format!("{base}/{path}"), &text(&local.0.join("missing")))); println!("{action:?}: {text}"); }
    assert!(!local.0.join("missing").exists() && !local.0.join("missing.part").exists()); session.refused(request(FileAction::Delete, &format!("{base}/a\r\nDELE b")));
    session.done(request(FileAction::Delete, &format!("{base}/after"))); session.done(FileRequest { folder: true, ..request(FileAction::Delete, &base) }); session.refused(request(FileAction::List, &base));
}
