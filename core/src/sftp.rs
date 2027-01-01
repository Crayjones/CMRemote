//! SFTP: files over an SSH connection that is already signed in.
use super::{BackendControl, Failure, ffi::FileEntry, files::{self, Attempt, Problem, Progress, Remote, UNKNOWN_MODE, UNKNOWN_TIME, join, unix_time}};
use russh::{Channel, ChannelMsg, client};
use russh_sftp::{client::{Config, SftpSession, error::Error, fs::Metadata}, protocol::{FileType, OpenFlags, StatusCode}};
use std::{fs::File, io::{Read, Write}, sync::Arc, time::Duration};
use tokio::{io::{AsyncReadExt, AsyncWriteExt}, task::JoinSet, time::interval};

const STAGE: Duration = Duration::from_secs(30);
const CHUNK: usize = 256 * 1024;
/// Links whose targets are looked up at the same time.
const LINKS: usize = 32;

#[derive(Clone)]
struct Sftp { session: Arc<SftpSession> }

pub(super) async fn serve<H: client::Handler + 'static>(control: &BackendControl, connection: client::Handle<H>) -> Result<(), Failure> {
    let unavailable = || { control.describe("The server does not offer SFTP to this account.".into()); Failure::Files };
    let session = control.guard(STAGE, async {
        let mut channel: Channel<client::Msg> = connection.channel_open_session().await.map_err(|_| Failure::Channel)?;
        channel.request_subsystem(true, "sftp").await.map_err(|_| Failure::Channel)?;
        loop {
            match channel.wait().await {
                Some(ChannelMsg::Success) => break,
                Some(ChannelMsg::WindowAdjusted { .. }) => {},
                _ => return Err(unavailable()),
            }
        }
        // Slow disks and busy servers take longer than the library's 10 seconds.
        let config = Config { request_timeout_secs: 60, max_concurrent_reads: 32, max_concurrent_writes: 32, ..Config::default() };
        SftpSession::new_with_config(channel.into_stream(), config).await.map_err(|_| unavailable())
    }).await?;
    let sftp = Sftp { session: Arc::new(session) }; let transfers = sftp.clone();
    let ended = async { let mut check = interval(Duration::from_millis(500)); loop { check.tick().await; if connection.is_closed() { return; } } };
    files::serve(control, sftp, async || Ok(transfers.clone()), ended).await
}

fn reason(path: &str, error: &Error) -> String {
    match error {
        Error::Status(status) => {
            let text = match status.status_code {
                StatusCode::NoSuchFile => "No such file or folder", StatusCode::PermissionDenied => "Permission denied",
                StatusCode::OpUnsupported => "The server does not support this", StatusCode::Failure if status.error_message.is_empty() || status.error_message == "Failure" => "The server refused this",
                _ => status.error_message.as_str(),
            };
            format!("{path}: {text}")
        },
        Error::Timeout => format!("{path}: The server did not answer in time."),
        error => format!("{path}: {error}"),
    }
}
fn attempt<T>(path: &str, result: Result<T, Error>) -> Attempt<T> { result.map_err(|error| Problem::Refused(reason(path, &error))) }
// The library turns a refusal during a transfer into an I/O error with the server's text.
fn copied<T>(path: &str, result: std::io::Result<T>) -> Attempt<T> { result.map_err(|error| Problem::Refused(format!("{path}: {error}"))) }

fn entry(name: String, details: &Metadata) -> FileEntry {
    let kind = details.file_type();
    FileEntry { name, folder: kind == FileType::Dir, link: kind == FileType::Symlink, special: details.permissions.is_some() && kind == FileType::Other, size: details.size.unwrap_or(0),
        modified: details.modified().map_or(UNKNOWN_TIME, unix_time), mode: details.permissions.map_or(UNKNOWN_MODE, |mode| mode & 0o7777) }
}
impl Remote for Sftp {
    async fn list(&mut self, path: &str) -> Attempt<(String, Vec<FileEntry>)> {
        let path = attempt(path, self.session.canonicalize(if path.is_empty() { "." } else { path }).await)?;
        let mut entries: Vec<FileEntry> = attempt(&path, self.session.read_dir(path.clone()).await)?.map(|found| entry(found.file_name(), &found.metadata())).collect();
        // A listing describes a link itself. What it points to decides whether it opens as a folder.
        let mut links = entries.iter().enumerate().filter(|(_, entry)| entry.link).map(|(index, entry)| (index, join(&path, &entry.name))).collect::<Vec<_>>().into_iter();
        let mut lookups = JoinSet::new();
        loop {
            while lookups.len() < LINKS && let Some((index, target)) = links.next() { let session = self.session.clone(); lookups.spawn(async move { (index, session.metadata(target).await) }); }
            let Some(found) = lookups.join_next().await else { break };
            if let Ok((index, Ok(details))) = found { let name = std::mem::take(&mut entries[index].name); entries[index] = FileEntry { link: true, ..entry(name, &details) }; }
        }
        Ok((path, entries))
    }
    async fn make_folder(&mut self, path: &str) -> Attempt<()> { attempt(path, self.session.create_dir(path).await) }
    // SFTP's rename does not replace an existing file, and OpenSSH's extension would do so silently.
    async fn rename(&mut self, from: &str, to: &str) -> Attempt<()> { attempt(from, self.session.rename(from, to).await) }
    async fn remove_file(&mut self, path: &str) -> Attempt<()> { attempt(path, self.session.remove_file(path).await) }
    async fn remove_folder(&mut self, path: &str) -> Attempt<()> { attempt(path, self.session.remove_dir(path).await) }
    async fn set_mode(&mut self, path: &str, mode: u32) -> Attempt<()> {
        attempt(path, self.session.set_metadata(path, Metadata { permissions: Some(mode & 0o7777), ..Metadata::default() }).await)
    }
    async fn download(&mut self, path: &str, into: &mut File, progress: &mut Progress<'_>) -> Attempt<()> {
        let mut file = attempt(path, self.session.open(path).await)?; let mut buffer = vec![0; CHUNK];
        loop {
            let length = copied(path, file.read(&mut buffer).await)?; if length == 0 { break; }
            into.write_all(&buffer[..length]).map_err(|error| Problem::Refused(error.to_string()))?; progress.add(length as u64);
        }
        copied(path, file.close().await)
    }
    async fn upload(&mut self, from: &mut File, path: &str, progress: &mut Progress<'_>) -> Attempt<()> {
        let mut file = attempt(path, self.session.open_with_flags(path, OpenFlags::CREATE | OpenFlags::TRUNCATE | OpenFlags::WRITE).await)?; let mut buffer = vec![0; CHUNK];
        let incomplete = |error: std::io::Error| Problem::Refused(format!("{path}: {error}. The file on the server is incomplete."));
        loop {
            let length = from.read(&mut buffer).map_err(incomplete)?; if length == 0 { break; }
            file.write_all(&buffer[..length]).await.map_err(incomplete)?; progress.add(length as u64);
        }
        // Errors of the last writes, such as a full disk, arrive here.
        file.flush().await.map_err(incomplete)?;
        if let Ok(modified) = from.metadata().and_then(|details| details.modified()) && let Ok(seconds) = u32::try_from(unix_time(modified)) {
            let _ = file.set_metadata(Metadata { atime: Some(seconds), mtime: Some(seconds), ..Metadata::default() }).await;
        }
        file.close().await.map_err(incomplete)
    }
    // SSH sends its own messages to keep the connection open.
    async fn idle(&mut self) -> Attempt<()> { Ok(()) }
}
