//! WinRM sessions: interactive PowerShell Remoting (MS-PSRP) over WS-Management.
//!
//! psrp-rs and winrm-rs do the protocol work and stay inside this file. The console in
//! winrm_console.rs only sees its `Shell` trait, and the application only sees the same
//! byte stream and phases as an SSH session.
use super::{Failure, console::{Completion, Console, Event, Outcome, Shell, error_text}, ffi::{HostKeyIdentity, WinrmTarget}, stream::{StreamWorker, TerminalSize}, transport::{BackendControl, Phase}};
use crate::credentials::Secret;
use async_trait::async_trait;
use psrp_rs::{Command, HostDefaultData, HostInfo, Pipeline, PipelineEvent, PsHost, PsObject, PsValue, PsrpError, RunspacePool, RunspacePoolBuilder, Size, WinrmPsrpTransport};
use std::{fmt::Write, sync::{Arc, Mutex}, time::Duration};
use tokio::{net::TcpStream, sync::{mpsc, oneshot}, time::timeout};
use tokio_rustls::{TlsConnector, rustls::{self, pki_types::{CertificateDer, ServerName, UnixTime}}};
use tokio_util::sync::CancellationToken;
use winrm_rs::{AuthMethod, EncryptionMode, WinrmClient, WinrmConfig, WinrmCredentials, WinrmError};

const STAGE: Duration = Duration::from_secs(30);
// Signing in starts a PowerShell process on the server.
const OPEN: Duration = Duration::from_secs(90);
// Lets the server remove the shell when a tab closes. It removes an abandoned one itself, later.
const CLOSE: Duration = Duration::from_secs(2);
const CERTIFICATES: usize = 16;

pub struct Backend { target: WinrmTarget, password: Option<Secret>, control: BackendControl, output: StreamWorker }

pub fn create(target: WinrmTarget, password: Secret, wake: impl Fn() + Send + Sync + 'static) -> Result<(BackendControl, Backend), Failure> {
    crate::model::validate_winrm_target(&target.host, target.port, &target.username, &target.domain).map_err(|_| Failure::Target)?;
    if target.username.is_empty() { return Err(Failure::Target); }
    if !(1..=256).contains(&target.rows) || !(1..=512).contains(&target.columns) { return Err(Failure::TerminalSize); }
    let (control, output) = BackendControl::new(wake);
    control.phase(Phase::Connecting);
    Ok((control.clone(), Backend { target, password: Some(password), control, output }))
}

/// What NTLM signs in as. `DOMAIN\user` names a domain; `user@domain` is a complete name.
fn account<'a>(username: &'a str, domain: &'a str) -> (&'a str, &'a str) {
    match username.split_once('\\') { Some((domain, user)) => (user, domain), None => (username, domain) }
}

type Ended = (Failure, Option<String>);
fn ended(failure: Failure) -> Ended { (failure, None) }
fn reason(text: String) -> Ended { (Failure::Winrm, Some(text)) }

impl Backend {
    pub fn control(&self) -> Box<BackendControl> { Box::new(self.control.clone()) }
    // Like the SSH backend: called once on the session's own thread, and the final phase is
    // published only after the connection is gone.
    pub fn run(self) {
        let Self { target, password, control, output } = self;
        let runtime = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime,
            Err(_) => { control.complete(Err(Failure::Runtime)); return; }
        };
        let (output, result) = runtime.block_on(session(target, password, &control, output));
        // A name lookup that is still waiting must not hold up the tab.
        runtime.shutdown_background();
        let result = result.map_err(|(failure, detail)| {
            if let Some(detail) = detail { control.describe(detail); }
            failure
        });
        control.complete(result);
        if let Some(mut output) = output { output.finish(); }
    }
}

async fn session(target: WinrmTarget, password: Option<Secret>, control: &BackendControl, mut output: StreamWorker) -> (Option<StreamWorker>, Result<(), Ended>) {
    let client = match connect(&target, password, control).await { Ok(client) => client, Err(error) => return (Some(output), Err(error)) };
    let size = TerminalSize { rows: target.rows, columns: target.columns };
    let host = Arc::new(Host::default());
    let builder = RunspacePoolBuilder::new().host_arc(host.clone()).host_info(host_info(size));
    let opened = control.guard(OPEN, async { Ok(builder.open_winrm(&client, &target.host).await) }).await;
    let pool = match opened {
        // Masked prompts send their answer encrypted with a session key. psrp-rs cannot fetch
        // the key while a command runs: the server sends it outside that command's stream.
        Ok(Ok(mut pool)) => match control.guard(STAGE, async { Ok(pool.request_session_key().await) }).await {
            Ok(Ok(())) => pool,
            Ok(Err(error)) => return (Some(output), Err(reason(explain(&error, &target)))),
            Err(failure) => return (Some(output), Err(ended(failure))),
        },
        Ok(Err(error)) => return (Some(output), Err(reason(explain(&error, &target)))),
        Err(Failure::Deadline) => return (Some(output), Err(reason("The server did not start a PowerShell session in time.".into()))),
        Err(failure) => return (Some(output), Err(ended(failure))),
    };
    let Some(commands) = output.take_commands() else { return (Some(output), Err(ended(Failure::Channel))); };
    let mut console = Console::new(commands, output, size); let mut shell = PowerShell { pool, host };
    control.phase(Phase::Connected);
    let result = console.run(&mut shell).await;
    let _ = timeout(CLOSE, shell.pool.close()).await;
    (Some(console.into_output()), result)
}

async fn connect(target: &WinrmTarget, password: Option<Secret>, control: &BackendControl) -> Result<WinrmClient, Ended> {
    let mut config = WinrmConfig { port: Some(target.port), auth_method: AuthMethod::Ntlm, encryption: EncryptionMode::Auto, connect_timeout_secs: STAGE.as_secs(),
        ..if target.https { WinrmConfig::https() } else { WinrmConfig::http() } };
    config.user_agent = Some("CMRemote".into());
    if !target.via.is_direct() { config.proxy = Some(target.via.url().into()); }
    let mut pin = None;
    if target.https {
        let certificates = control.guard(STAGE, async { Ok(server_certificates(target).await) }).await
            .map_err(|failure| if failure == Failure::Deadline { unreachable(target, "no answer") } else { ended(failure) })?
            .map_err(|error| tls_problem(target, &error))?;
        let mut chain = certificates.into_iter();
        let leaf = chain.next().ok_or_else(|| reason("The server sent no certificate.".into()))?;
        let fingerprint = sha256(&leaf);
        let identity = HostKeyIdentity { host: target.host.clone(), port: target.port, algorithm: "x509".into(), key: leaf, fingerprint: fingerprint.clone() };
        if !control.trust(identity, chain.collect()).await.map_err(ended)? { return Err(reason("The server certificate was not trusted.".into())); }
        // From here on only this certificate is accepted.
        pin = Some(fingerprint);
    }
    control.phase(Phase::Authenticating);
    let password = password.ok_or(ended(Failure::AuthenticationMethod))?;
    let (user, domain) = account(&target.username, &target.domain);
    let text = std::str::from_utf8(password.expose()).map_err(|_| ended(Failure::AuthenticationBounds))?;
    let mut builder = WinrmClient::builder(config);
    if let Some(pin) = pin { builder = builder.pin_server_certificate_sha256(&pin); }
    builder.credentials(WinrmCredentials::new(user, text, domain)).build().map_err(|error| reason(format!("WinRM could not start. {error}")))
}

// Certificates --------------------------------------------------------------------------------

/// Accepts any certificate so that the application can judge it. Nothing is sent on this
/// connection. The server must still prove that it holds the certificate's key.
#[derive(Debug)]
struct Record { certificates: Mutex<Vec<Vec<u8>>>, provider: rustls::crypto::CryptoProvider }
impl rustls::client::danger::ServerCertVerifier for Record {
    fn verify_server_cert(&self, leaf: &CertificateDer<'_>, chain: &[CertificateDer<'_>], _: &ServerName<'_>, _: &[u8], _: UnixTime) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        *self.certificates.lock().unwrap() = std::iter::once(leaf).chain(chain).take(CERTIFICATES).map(|der| der.to_vec()).collect();
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn verify_tls13_signature(&self, message: &[u8], cert: &CertificateDer<'_>, dss: &rustls::DigitallySignedStruct) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.provider.signature_verification_algorithms)
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> { self.provider.signature_verification_algorithms.supported_schemes() }
}
enum Probe { Connect(std::io::Error), Tls(std::io::Error) }
async fn server_certificates(target: &WinrmTarget) -> Result<Vec<Vec<u8>>, Probe> {
    let provider = provider();
    let record = Arc::new(Record { certificates: Mutex::default(), provider: provider.clone() });
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(provider)).with_safe_default_protocol_versions()
        .map_err(|error| Probe::Tls(std::io::Error::other(error)))?
        .dangerous().with_custom_certificate_verifier(record.clone()).with_no_client_auth();
    let name = ServerName::try_from(target.host.clone()).map_err(|error| Probe::Tls(std::io::Error::other(error)))?;
    let socket = if target.via.is_direct() { TcpStream::connect((target.host.as_str(), target.port)).await } else {
        super::tunnel::connect(&target.via, &target.host, target.port).await.map_err(std::io::Error::other)
    }.map_err(Probe::Connect)?;
    TlsConnector::from(Arc::new(config)).connect(name, socket).await.map_err(Probe::Tls)?;
    let certificates = std::mem::take(&mut *record.certificates.lock().unwrap()); Ok(certificates)
}
// winrm-rs uses the same one. Upstream marks it deprecated only because it lacks post-quantum key exchange.
#[allow(deprecated)]
pub(super) fn provider() -> rustls::crypto::CryptoProvider { rustls::crypto::ring::default_provider() }
pub(super) fn sha256(der: &[u8]) -> String {
    use russh::keys::ssh_key::sha2::{Digest, Sha256};
    Sha256::digest(der).iter().fold(String::new(), |mut text, byte| { let _ = write!(text, "{byte:02x}"); text })
}

// Messages ------------------------------------------------------------------------------------

fn endpoint(target: &WinrmTarget) -> String {
    if target.host.contains(':') { format!("[{}]:{}", target.host, target.port) } else { format!("{}:{}", target.host, target.port) }
}
fn unreachable(target: &WinrmTarget, detail: &str) -> Ended {
    reason(format!("WinRM could not be reached at {} ({detail}).{}", endpoint(target), hint(target)))
}
// The two standard ports speak one protocol each, so a mismatch is the likely mistake.
fn hint(target: &WinrmTarget) -> &'static str {
    match (target.https, target.port) {
        (true, 5985) => " Port 5985 is normally HTTP: use port 5986, or turn off Use HTTPS for this connection.",
        (false, 5986) => " Port 5986 is normally HTTPS: turn on Use HTTPS for this connection.",
        (true, _) => " The server may only offer HTTP, usually on port 5985.",
        _ => "",
    }
}
fn tls_problem(target: &WinrmTarget, error: &Probe) -> Ended {
    match error {
        Probe::Connect(error) => unreachable(target, &error.to_string()),
        Probe::Tls(error) => reason(format!("{} did not complete an HTTPS connection ({error}).{}", endpoint(target), hint(target))),
    }
}
fn explain(error: &PsrpError, target: &WinrmTarget) -> String {
    let PsrpError::Winrm(error) = error else { return clip(&format!("The PowerShell session failed. {error}")); };
    clip(&match error {
        WinrmError::AuthRejected(_) => "The server did not accept the username and password, or does not allow NTLM sign-in.".to_owned(),
        WinrmError::Http(_) | WinrmError::Connection(_) => format!("WinRM could not be reached at {}. {error}.{}", endpoint(target), hint(target)),
        // Windows reports missing rights as error 5 in a SOAP fault.
        WinrmError::Soap(fault) if fault.to_string().contains("AccessDenied") || fault.to_string().contains("Access is denied") =>
            "Access is denied. The account must be in the server's Administrators or Remote Management Users group.".to_owned(),
        _ => error.to_string(),
    })
}
fn clip(text: &str) -> String {
    let mut clipped: String = text.chars().map(|c| if c.is_control() { ' ' } else { c }).take(600).collect();
    if text.chars().nth(600).is_some() { clipped.push('…'); }
    clipped
}

// PowerShell ----------------------------------------------------------------------------------

fn host_info(size: TerminalSize) -> HostInfo {
    let window = Size::new(size.columns.into(), size.rows.into());
    HostInfo::with_default_data(HostDefaultData { buffer_size: Size::new(size.columns.into(), 3000), window_size: window,
        max_window_size: window, max_physical_window_size: window, window_title: "CMRemote".into(), ..HostDefaultData::default() })
}

struct PowerShell<'c> { pool: RunspacePool<WinrmPsrpTransport<'c>>, host: Arc<Host> }
impl PowerShell<'_> {
    // Runs a pipeline to its end. Ok(Err) is a command that failed; Err is a session that did.
    async fn run(&mut self, pipeline: Pipeline, size: TerminalSize, stop: &CancellationToken, events: Option<mpsc::Sender<Event>>) -> Result<Result<Vec<PsValue>, Outcome>, String> {
        self.pool.set_host_info(host_info(size));
        self.host.listen(events.clone());
        let result = self.collect(pipeline, stop, events).await;
        self.host.listen(None); result
    }
    // Why a command failed: it is unfinished, or an error that PowerShell describes best itself.
    async fn failure(&mut self, script: &str, text: String, size: TerminalSize, stop: &CancellationToken) -> Result<Outcome, String> {
        let command = Command::script("param($text, $width) $tokens = $errors = $null
            [void][System.Management.Automation.Language.Parser]::ParseInput($text, [ref]$tokens, [ref]$errors)
            if (@($errors | Where-Object { $_.IncompleteInput }).Count) { 'incomplete' } else { 'complete' }
            # Parse errors are not in $Error. This is how PowerShell's console reports them.
            if ($errors.Count) { $kind = 'parse'; $record = (New-Object System.Management.Automation.ParseException -ArgumentList (,$errors)).ErrorRecord } else { $kind = 'run'; $record = $Error[0] }
            $kind; $record.Exception.Message; $record | Out-String -Width $width")
            .with_param("text", script).with_param("width", i32::from(size.columns.max(2) - 1));
        let Ok(values) = self.run(Pipeline::empty().add_command(command), size, stop, None).await? else { return Ok(Outcome::Failed(text)); };
        let value = |index: usize| values.get(index).map(ToString::to_string).unwrap_or_default();
        // $Error can hold an older error when this one was never recorded.
        let (message, details) = (value(2), value(3));
        let same = value(1) == "parse" || (!message.is_empty() && text.contains(message.lines().next().unwrap_or_default()));
        // The console shows several parse errors without the empty lines between them.
        let details = if value(1) == "parse" { details.lines().filter(|line| !line.trim().is_empty()).collect::<Vec<_>>().join("\n") } else { details };
        let reason = if same && !details.trim().is_empty() { details } else { text };
        Ok(if value(0) == "incomplete" { Outcome::Incomplete } else { Outcome::Failed(reason) })
    }
    async fn collect(&mut self, pipeline: Pipeline, stop: &CancellationToken, events: Option<mpsc::Sender<Event>>) -> Result<Result<Vec<PsValue>, Outcome>, String> {
        let mut values = Vec::new();
        let mut handle = match pipeline.start(&mut self.pool).await { Ok(handle) => handle, Err(error) => return failed(error) };
        loop {
            match handle.next_event_with_cancel(stop).await {
                Ok(Some(PipelineEvent::Output(value))) => values.push(value),
                Ok(Some(PipelineEvent::Error(value))) => if let Some(events) = &events { let _ = events.send(Event::Text(error_text(&value.to_string()))).await; },
                Ok(Some(_)) => {}
                Ok(None) => return Ok(Ok(values)),
                Err(error) => return failed(error),
            }
        }
    }
}
fn failed(error: PsrpError) -> Result<Result<Vec<PsValue>, Outcome>, String> {
    match error {
        PsrpError::Cancelled | PsrpError::Stopped => Ok(Err(Outcome::Stopped)),
        PsrpError::PipelineFailed(text) => Ok(Err(Outcome::Failed(text))),
        error => Err(clip(&format!("The connection to the remote computer was lost. {error}"))),
    }
}
#[async_trait]
impl Shell for PowerShell<'_> {
    async fn execute(&mut self, script: &str, size: TerminalSize, stop: &CancellationToken, events: mpsc::Sender<Event>) -> Result<Outcome, String> {
        // What PowerShell's own console runs: the server formats objects and errors in order.
        let pipeline = Pipeline::empty().with_history(true).add_command(Command::script(script).merging_errors_to_output()).add_command(Command::new("Out-Default"));
        match self.run(pipeline, size, stop, Some(events)).await? {
            Ok(_) => Ok(Outcome::Done),
            Err(Outcome::Failed(text)) => self.failure(script, text, size, stop).await,
            Err(outcome) => Ok(outcome),
        }
    }
    async fn prompt(&mut self, size: TerminalSize, stop: &CancellationToken, events: mpsc::Sender<Event>) -> Result<String, String> {
        Ok(match self.run(Pipeline::new("prompt"), size, stop, Some(events)).await? {
            Ok(values) => values.iter().map(ToString::to_string).collect::<Vec<_>>().join(" "), Err(_) => String::new(),
        })
    }
    async fn complete(&mut self, line: &str, cursor: usize, stop: &CancellationToken) -> Result<Completion, String> {
        let none = Completion { start: 0, length: 0, matches: Vec::new() };
        let script = "param($line, $cursor) $r = TabExpansion2 -inputScript $line -cursorColumn $cursor; $r.ReplacementIndex; $r.ReplacementLength; $r.CompletionMatches | Select-Object -First 500 | ForEach-Object { $_.CompletionText }";
        let command = Command::script(script).with_param("line", line).with_param("cursor", i32::try_from(cursor).unwrap_or(0));
        let Ok(values) = self.run(Pipeline::empty().add_command(command), TerminalSize { rows: 24, columns: 80 }, stop, None).await? else { return Ok(none); };
        let number = |index: usize| values.get(index).and_then(PsValue::as_i64).and_then(|value| usize::try_from(value).ok());
        let (Some(start), Some(length)) = (number(0), number(1)) else { return Ok(none); };
        Ok(Completion { start, length, matches: values[2..].iter().map(ToString::to_string).collect() })
    }
}

/// Answers what the remote PowerShell asks of its host: text to show and lines to read.
#[derive(Default)]
struct Host { events: Mutex<Option<mpsc::Sender<Event>>> }
impl Host {
    fn listen(&self, events: Option<mpsc::Sender<Event>>) { *self.events.lock().unwrap() = events; }
    async fn show(&self, text: String) {
        let events = self.events.lock().unwrap().clone();
        if let Some(events) = events { let _ = events.send(Event::Text(text)).await; }
    }
    async fn ask(&self, secret: bool) -> psrp_rs::Result<String> {
        let events = self.events.lock().unwrap().clone().ok_or(PsrpError::Cancelled)?;
        let (answer, receive) = oneshot::channel();
        events.send(Event::Ask { secret, answer }).await.map_err(|_| PsrpError::Cancelled)?;
        receive.await.map_err(|_| PsrpError::Cancelled)
    }
    async fn heading(&self, caption: &str, message: &str) {
        for text in [caption, message] { if !text.is_empty() { self.show(format!("{text}\n")).await; } }
    }
}
// System.ConsoleColor to the terminal's colours, whose red and blue bits are swapped.
fn color(value: i64) -> Option<i64> { (0..16).contains(&value).then(|| [0, 4, 2, 6, 1, 5, 3, 7, 60, 64, 62, 66, 61, 65, 63, 67][value as usize]) }
#[async_trait]
impl PsHost for Host {
    async fn write(&self, text: &str) { self.show(text.into()).await; }
    async fn write_line(&self, text: &str) { self.show(format!("{text}\n")).await; }
    async fn write_colored(&self, foreground: i64, background: i64, text: &str, newline: bool) {
        // Grey on black is the host's default, which here is the terminal's own.
        let mut codes = Vec::new();
        if foreground != 7 && let Some(color) = color(foreground) { codes.push((30 + color).to_string()); }
        if background != 0 && let Some(color) = color(background) { codes.push((40 + color).to_string()); }
        let end = if newline { "\n" } else { "" };
        self.show(if codes.is_empty() { format!("{text}{end}") } else { format!("\x1b[{}m{text}\x1b[0m{end}", codes.join(";")) }).await;
    }
    async fn write_error_line(&self, text: &str) { self.show(error_text(text)).await; }
    async fn write_warning_line(&self, text: &str) { self.show(format!("\x1b[93mWARNING: {text}\x1b[0m\n")).await; }
    async fn write_verbose_line(&self, text: &str) { self.show(format!("\x1b[93mVERBOSE: {text}\x1b[0m\n")).await; }
    async fn write_debug_line(&self, text: &str) { self.show(format!("\x1b[93mDEBUG: {text}\x1b[0m\n")).await; }
    async fn read_line(&self) -> psrp_rs::Result<String> { self.ask(false).await }
    async fn read_line_as_secure_string(&self) -> psrp_rs::Result<String> { self.ask(true).await }
    async fn prompt_typed(&self, caption: &str, message: &str, fields: &[(String, String)]) -> psrp_rs::Result<Vec<PsValue>> {
        self.heading(caption, message).await;
        let mut values = Vec::new();
        for (name, kind) in fields {
            values.push(match kind.as_str() {
                "System.Management.Automation.PSCredential" => {
                    let (user, password) = self.get_credential("", name, "").await?;
                    PsValue::Object(PsObject::new().with("UserName", PsValue::String(user)).with("Password", PsValue::SecureString(password)))
                }
                kind => {
                    let secret = kind == "System.Security.SecureString";
                    self.show(format!("{name}: ")).await; let text = self.ask(secret).await?;
                    if secret { PsValue::SecureString(text) } else { PsValue::String(text) }
                }
            });
        }
        Ok(values)
    }
    async fn get_credential(&self, caption: &str, message: &str, user: &str) -> psrp_rs::Result<(String, String)> {
        self.heading(caption, message).await;
        self.show("The remote computer asks for this sign-in and will receive the password.\n".into()).await;
        let user = if user.is_empty() { self.show("User: ".into()).await; self.ask(false).await? } else { self.show(format!("User: {user}\n")).await; user.to_owned() };
        self.show(format!("Password for user {user}: ")).await;
        Ok((user, self.ask(true).await?))
    }
    async fn prompt_for_choice(&self, caption: &str, message: &str, choices: &[(String, String)], default: i32) -> psrp_rs::Result<i32> {
        self.heading(caption, message).await;
        // "&Yes" is the choice Yes with the shortcut Y.
        let options: Vec<(String, String)> = choices.iter().map(|(label, _)| {
            let shortcut = label.split_once('&').and_then(|(_, rest)| rest.chars().next()).map(|c| c.to_uppercase().to_string()).unwrap_or_default();
            (shortcut, label.replace('&', ""))
        }).collect();
        let preset = usize::try_from(default).ok().and_then(|index| options.get(index));
        let mut line: String = options.iter().map(|(shortcut, label)| if shortcut.is_empty() { format!("[{label}]  ") } else { format!("[{shortcut}] {label}  ") }).collect();
        if let Some((shortcut, label)) = preset { let _ = write!(line, "(default is \"{}\")", if shortcut.is_empty() { label } else { shortcut }); }
        loop {
            self.show(format!("{}: ", line.trim_end())).await;
            let answer = self.ask(false).await?; let answer = answer.trim();
            if answer.is_empty() && preset.is_some() { return Ok(default); }
            let chosen = options.iter().position(|(shortcut, label)| (!shortcut.is_empty() && answer.eq_ignore_ascii_case(shortcut)) || answer.eq_ignore_ascii_case(label));
            if let Some(index) = chosen { return i32::try_from(index).map_err(|_| PsrpError::Cancelled); }
        }
    }
}
