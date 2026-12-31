//! PowerShell host interface — handles server → client callbacks.
//!
//! When a remote script calls `Read-Host`, `Write-Host`,
//! `$Host.UI.PromptForChoice`, or any other API that needs to interact
//! with the caller, the server emits a `RunspacePoolHostCall` or
//! `PipelineHostCall` PSRP message. The client is expected to reply with
//! a matching `*HostResponse` message carrying the result (or an error).
//!
//! The [`PsHost`] trait is the contract. Implement it to customise the
//! host behaviour. The default [`NoInteractionHost`] rejects every
//! interactive call with an error — good enough for non-interactive
//! automation, and the remote script does not wait: a method that returns a
//! value is always answered, with that value or with the error.
//!
//! The method numbers are those of MS-PSRP 2.2.3.17 (`RemoteHostMethodId`),
//! see [`HostMethodId`]. That table also says which methods return
//! nothing: the client must not answer those, and must answer the others.

use async_trait::async_trait;

use crate::clixml::PsValue;
use crate::error::{PsrpError, Result};

/// Coordinates in a PowerShell host screen buffer (`System.Management.Automation.Host.Coordinates`,
/// MS-PSRP §2.2.3.1).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Coordinates {
    /// Column index (`0` is the leftmost column).
    pub x: i32,
    /// Row index (`0` is the topmost row).
    pub y: i32,
}

impl Coordinates {
    /// Create a new `(x, y)` coordinate pair.
    #[must_use]
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }
}

/// Width and height of a PowerShell host buffer or window
/// (`System.Management.Automation.Host.Size`, MS-PSRP §2.2.3.2).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Size {
    /// Width in character cells.
    pub width: i32,
    /// Height in character cells.
    pub height: i32,
}

impl Size {
    /// Create a new `(width, height)` size.
    #[must_use]
    pub const fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }
}

/// Console colour values matching .NET `System.ConsoleColor`
/// (MS-PSRP §2.2.3.14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConsoleColor {
    Black,
    DarkBlue,
    DarkGreen,
    DarkCyan,
    DarkRed,
    DarkMagenta,
    DarkYellow,
    Gray,
    DarkGray,
    Blue,
    Green,
    Cyan,
    Red,
    Magenta,
    Yellow,
    White,
}

impl ConsoleColor {
    /// Encode as the integer value of .NET `System.ConsoleColor`.
    #[must_use]
    pub const fn to_i32(self) -> i32 {
        match self {
            Self::Black => 0,
            Self::DarkBlue => 1,
            Self::DarkGreen => 2,
            Self::DarkCyan => 3,
            Self::DarkRed => 4,
            Self::DarkMagenta => 5,
            Self::DarkYellow => 6,
            Self::Gray => 7,
            Self::DarkGray => 8,
            Self::Blue => 9,
            Self::Green => 10,
            Self::Cyan => 11,
            Self::Red => 12,
            Self::Magenta => 13,
            Self::Yellow => 14,
            Self::White => 15,
        }
    }
}

/// Default raw-UI values advertised in `HostInfo._hostDefaultData`
/// (MS-PSRP §2.2.3.14).
///
/// The server caches these values in its `ServerRemoteHostRawUserInterface`
/// so cmdlets such as `Write-Host`, `Read-Host`, `Out-Host`, and
/// `Format-Table` can inspect terminal colours and geometry without making
/// synchronous getter callbacks for every property.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostDefaultData {
    /// Default text colour (key `0`).
    pub foreground_color: ConsoleColor,
    /// Default background colour (key `1`).
    pub background_color: ConsoleColor,
    /// Cursor position in the screen buffer (key `2`).
    pub cursor_position: Coordinates,
    /// Top-left position of the viewport window (key `3`).
    pub window_position: Coordinates,
    /// Cursor height as a percentage from `1` to `100` (key `4`).
    pub cursor_size: i32,
    /// Total screen buffer dimensions (key `5`).
    pub buffer_size: Size,
    /// Visible window dimensions (key `6`).
    pub window_size: Size,
    /// Maximum window dimensions given the current buffer (key `7`).
    pub max_window_size: Size,
    /// Maximum physical window dimensions (key `8`).
    pub max_physical_window_size: Size,
    /// Window title text (key `9`).
    pub window_title: String,
}

impl Default for HostDefaultData {
    fn default() -> Self {
        Self {
            foreground_color: ConsoleColor::Gray,
            background_color: ConsoleColor::Black,
            cursor_position: Coordinates::new(0, 0),
            window_position: Coordinates::new(0, 0),
            cursor_size: 25,
            buffer_size: Size::new(120, 3000),
            window_size: Size::new(120, 50),
            max_window_size: Size::new(120, 50),
            max_physical_window_size: Size::new(120, 50),
            window_title: String::new(),
        }
    }
}

/// Client host capabilities advertised in `InitRunspacePool` and
/// `CreatePipeline` messages (MS-PSRP §2.2.3.14).
///
/// When [`is_host_null`](Self::is_host_null) is `true` ([`HostInfo::null`]),
/// PowerShell treats the client as headless and never emits host callbacks.
/// When `false` ([`HostInfo::interactive`]), PowerShell constructs a
/// `ServerRemoteHost` and forwards `Write-Host`, `Read-Host`, prompts, and
/// credential requests to the pool's [`PsHost`].
///
/// # Field invariants
///
/// Prefer the constructors [`HostInfo::null`], [`HostInfo::interactive`], and
/// [`HostInfo::with_default_data`]. When constructing a value manually:
///
/// * If `is_host_ui_null` is `false`, `is_host_null` must also be `false`.
/// * If `is_host_raw_ui_null` is `false`, both `is_host_null` and
///   `is_host_ui_null` must be `false`, and `host_default_data` should be
///   `Some(_)` (PowerShell's `ServerRemoteHostRawUserInterface` expects cached
///   raw-UI values when RawUI is advertised).
/// * [`HostDefaultData::cursor_size`] should be in `1..=100`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "MS-PSRP §2.2.3.14 defines HostInfo with these four wire booleans"
)]
pub struct HostInfo {
    /// `_isHostNull`: whether the client has no `PSHost`.
    pub is_host_null: bool,
    /// `_isHostUINull`: whether the client has no `PSHostUserInterface`.
    pub is_host_ui_null: bool,
    /// `_isHostRawUINull`: whether the client has no `PSHostRawUserInterface`.
    pub is_host_raw_ui_null: bool,
    /// `_useRunspaceHost`: when `true` in `CreatePipeline`, reuse the
    /// runspace pool's `HostInfo`.
    pub use_runspace_host: bool,
    /// `_hostDefaultData`: cached raw-UI properties (sent when present).
    pub host_default_data: Option<HostDefaultData>,
}

impl HostInfo {
    /// A null host (`_isHostNull = true`, `_isHostUINull = true`,
    /// `_isHostRawUINull = true`, `_useRunspaceHost = true`, no default data).
    ///
    /// Matches [`crate::clixml::ps_host_info_null`] and keeps PowerShell from
    /// issuing host callbacks.
    #[must_use]
    pub const fn null() -> Self {
        Self {
            is_host_null: true,
            is_host_ui_null: true,
            is_host_raw_ui_null: true,
            use_runspace_host: true,
            host_default_data: None,
        }
    }

    /// A full host advertising UI and RawUI support with sensible terminal
    /// defaults (`_isHostNull = false`, `_isHostUINull = false`,
    /// `_isHostRawUINull = false`, `_useRunspaceHost = false`,
    /// `_hostDefaultData = Some(HostDefaultData::default())`).
    #[must_use]
    pub fn interactive() -> Self {
        Self::with_default_data(HostDefaultData::default())
    }

    /// A full host with custom [`HostDefaultData`].
    #[must_use]
    pub fn with_default_data(data: HostDefaultData) -> Self {
        Self {
            is_host_null: false,
            is_host_ui_null: false,
            is_host_raw_ui_null: false,
            use_runspace_host: false,
            host_default_data: Some(data),
        }
    }

    /// True if this `HostInfo` advertises no host (`_isHostNull == true`).
    #[must_use]
    pub const fn is_null(&self) -> bool {
        self.is_host_null
    }
}

impl Default for HostInfo {
    fn default() -> Self {
        Self::null()
    }
}

/// Reason passed to [`PsHost::rejection_for`] when the default host
/// rejects an interactive call. Callers can match on it to produce
/// user-friendly diagnostics.
#[derive(Debug, Clone)]
pub enum HostCallKind {
    /// `Read-Host`, `ReadLine`, …
    ReadInput,
    /// `Read-Host -AsSecureString`.
    ReadSecureInput,
    /// `$Host.UI.PromptForChoice`.
    PromptForChoice,
    /// `$Host.UI.Prompt`.
    Prompt,
    /// `Get-Credential`.
    GetCredential,
    /// Unknown / unhandled host method id.
    Other(i64),
}

/// PowerShell host interface.
///
/// All methods default to [`HostCallKind`]-aware errors via
/// `rejection_for`, so implementers only override the ones they care
/// about. Every method is `async` so concrete hosts can do I/O.
#[async_trait]
pub trait PsHost: Send + Sync {
    /// Write a line to the host's stdout equivalent.
    async fn write_line(&self, _text: &str) {}
    /// Write without a trailing newline.
    async fn write(&self, _text: &str) {}
    /// CMRemote patch: a write that names its `System.ConsoleColor` values
    /// (`Write-Host -ForegroundColor`). `newline` tells `WriteLine` from `Write`.
    async fn write_colored(&self, _foreground: i64, _background: i64, text: &str, newline: bool) {
        if newline {
            self.write_line(text).await;
        } else {
            self.write(text).await;
        }
    }
    /// Write to the error stream.
    async fn write_error_line(&self, _text: &str) {}
    /// Write a warning.
    async fn write_warning_line(&self, _text: &str) {}
    /// Write a verbose line.
    async fn write_verbose_line(&self, _text: &str) {}
    /// Write a debug line.
    async fn write_debug_line(&self, _text: &str) {}
    /// Update a progress record.
    async fn write_progress(&self, _source_id: i64, _record: PsValue) {}

    /// Read a line from the host's stdin equivalent.
    async fn read_line(&self) -> Result<String> {
        Err(self.rejection_for(HostCallKind::ReadInput))
    }
    /// Read a secure string from the host (`Read-Host -AsSecureString`).
    ///
    /// Return the **plaintext**: the pool encrypts it with the session key
    /// before answering the server, negotiating the key first when it has
    /// none, and never sends the plaintext.
    async fn read_line_as_secure_string(&self) -> Result<String> {
        Err(self.rejection_for(HostCallKind::ReadSecureInput))
    }
    /// Prompt the user to choose among labelled choices.
    async fn prompt_for_choice(
        &self,
        _caption: &str,
        _message: &str,
        _choices: &[(String, String)],
        _default: i32,
    ) -> Result<i32> {
        Err(self.rejection_for(HostCallKind::PromptForChoice))
    }
    /// Generic prompt.
    async fn prompt(
        &self,
        _caption: &str,
        _message: &str,
        _fields: &[String],
    ) -> Result<Vec<PsValue>> {
        Err(self.rejection_for(HostCallKind::Prompt))
    }
    /// CMRemote patch: a generic prompt with each field's name and .NET type,
    /// so a host can mask a `System.Security.SecureString` and answer it with
    /// [`PsValue::SecureString`].
    async fn prompt_typed(
        &self,
        caption: &str,
        message: &str,
        fields: &[(String, String)],
    ) -> Result<Vec<PsValue>> {
        let names: Vec<String> = fields.iter().map(|(name, _)| name.clone()).collect();
        self.prompt(caption, message, &names).await
    }
    /// `Get-Credential`. The password is the **plaintext**, encrypted by the
    /// pool before it is sent (see [`Self::read_line_as_secure_string`]).
    async fn get_credential(
        &self,
        _caption: &str,
        _message: &str,
        _user: &str,
    ) -> Result<(String, String)> {
        Err(self.rejection_for(HostCallKind::GetCredential))
    }

    /// Build the error returned for a rejected host call.
    fn rejection_for(&self, kind: HostCallKind) -> PsrpError {
        PsrpError::protocol(format!(
            "this host does not support {kind:?} — implement PsHost to handle it"
        ))
    }

    /// Host capabilities advertised to the server in `InitRunspacePool` and
    /// `CreatePipeline` (MS-PSRP §2.2.3.14).
    ///
    /// Defaults to [`HostInfo::interactive`], so any custom [`PsHost`] (or
    /// [`BufferedHost`]) receives real `Write-Host`, `Read-Host`, and prompt
    /// callbacks from PowerShell. [`NoInteractionHost`] overrides this to
    /// [`HostInfo::null`].
    fn host_info(&self) -> HostInfo {
        HostInfo::interactive()
    }
}

/// A host that rejects every interactive call with an error and silently
/// drops every write. Suitable for non-interactive pipelines; avoids
/// hangs on `Read-Host`-style prompts.
#[derive(Debug, Default, Clone, Copy)]
pub struct NoInteractionHost;

#[async_trait]
impl PsHost for NoInteractionHost {
    fn host_info(&self) -> HostInfo {
        HostInfo::null()
    }
}

/// A host that captures every write into shared buffers and rejects
/// every interactive read. Useful in tests and non-interactive tools that want
/// to capture `Write-Host` output.
///
/// Total buffered text across all streams is capped (default
/// [`BufferedHost::DEFAULT_MAX_BYTES`], 16 MiB) so a chatty or hostile remote
/// server cannot exhaust client memory via `Write-Host` callbacks; writes that
/// would exceed the cap are silently dropped.
#[derive(Debug, Clone)]
pub struct BufferedHost {
    inner: std::sync::Arc<std::sync::Mutex<BufferedHostInner>>,
}

impl Default for BufferedHost {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug)]
struct BufferedHostInner {
    pub lines: Vec<String>,
    pub warnings: Vec<String>,
    pub errors: Vec<String>,
    pub verbose: Vec<String>,
    pub debug: Vec<String>,
    buffered_bytes: usize,
    max_bytes: usize,
}

impl BufferedHostInner {
    fn new(max_bytes: usize) -> Self {
        Self {
            lines: Vec::new(),
            warnings: Vec::new(),
            errors: Vec::new(),
            verbose: Vec::new(),
            debug: Vec::new(),
            buffered_bytes: 0,
            max_bytes,
        }
    }

    fn try_push(buf_bytes: &mut usize, max_bytes: usize, target: &mut Vec<String>, text: &str) {
        let next = buf_bytes.saturating_add(text.len());
        if next > max_bytes {
            return;
        }
        *buf_bytes = next;
        target.push(text.to_string());
    }
}

impl BufferedHost {
    /// Default total byte cap across all captured streams (16 MiB).
    pub const DEFAULT_MAX_BYTES: usize = 16 * 1024 * 1024;

    /// Create an empty buffered host with the default [`Self::DEFAULT_MAX_BYTES`]
    /// memory cap.
    #[must_use]
    pub fn new() -> Self {
        Self::with_max_bytes(Self::DEFAULT_MAX_BYTES)
    }

    /// Create an empty buffered host capping total captured text across all
    /// streams to `max_bytes`.
    #[must_use]
    pub fn with_max_bytes(max_bytes: usize) -> Self {
        Self {
            inner: std::sync::Arc::new(std::sync::Mutex::new(BufferedHostInner::new(max_bytes))),
        }
    }

    /// Snapshot of everything written to the "write line" stream.
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .lines
            .clone()
    }

    /// Snapshot of warnings.
    #[must_use]
    pub fn warnings(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .warnings
            .clone()
    }

    /// Snapshot of errors.
    #[must_use]
    pub fn errors(&self) -> Vec<String> {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .errors
            .clone()
    }
}

#[async_trait]
impl PsHost for BufferedHost {
    async fn write_line(&self, text: &str) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        BufferedHostInner::try_push(
            &mut inner.buffered_bytes,
            inner.max_bytes,
            &mut inner.lines,
            text,
        );
    }
    async fn write(&self, text: &str) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        BufferedHostInner::try_push(
            &mut inner.buffered_bytes,
            inner.max_bytes,
            &mut inner.lines,
            text,
        );
    }
    async fn write_error_line(&self, text: &str) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        BufferedHostInner::try_push(
            &mut inner.buffered_bytes,
            inner.max_bytes,
            &mut inner.errors,
            text,
        );
    }
    async fn write_warning_line(&self, text: &str) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        BufferedHostInner::try_push(
            &mut inner.buffered_bytes,
            inner.max_bytes,
            &mut inner.warnings,
            text,
        );
    }
    async fn write_verbose_line(&self, text: &str) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        BufferedHostInner::try_push(
            &mut inner.buffered_bytes,
            inner.max_bytes,
            &mut inner.verbose,
            text,
        );
    }
    async fn write_debug_line(&self, text: &str) {
        let mut guard = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let inner = &mut *guard;
        BufferedHostInner::try_push(
            &mut inner.buffered_bytes,
            inner.max_bytes,
            &mut inner.debug,
            text,
        );
    }
}

/// MS-PSRP 2.2.3.17 — the host methods a [`PsHost`] can answer.
///
/// Only a subset of the 56 methods has a variant. The others decode to
/// [`HostMethodId::Other`]: those the table gives a return value are
/// rejected with an error response, those it gives none are ignored and
/// left unanswered, as the protocol requires ([`is_void`](Self::is_void)).
/// Three of them are still served: `Write1` (13) and `Write2` (14) go to
/// [`PsHost::write`], and `PromptForCredential2` (25) to
/// [`PsHost::get_credential`] like `PromptForCredential1`
/// ([`HostMethodId::PromptForCredential`], 24).
///
/// Wire values (`from_i64` / `to_i64`):
///
/// | Id | Variant | Id | Variant |
/// |---|---|---|---|
/// | 11 | `ReadLine` | 20 | `WriteProgress` |
/// | 12 | `ReadLineAsSecureString` | 21 | `WriteVerboseLine` |
/// | 15 | `WriteLine1` | 22 | `WriteWarningLine` |
/// | 16 | `WriteLine2` | 23 | `Prompt` |
/// | 17 | `WriteLine3` | 24 | `PromptForCredential` |
/// | 18 | `WriteErrorLine` | 26 | `PromptForChoice` |
/// | 19 | `WriteDebugLine` | | |
///
/// Up to 4.0.0 these were numbered 11 to 18 for the writes and 51 to 56 for
/// the reads, which is no version of the protocol: a real server's
/// `Read-Host` (11) would have been taken for a write and never answered,
/// and its `Write-Host` (16) for a progress record.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostMethodId {
    WriteLine1,
    WriteLine2,
    WriteLine3,
    WriteErrorLine,
    WriteWarningLine,
    WriteVerboseLine,
    WriteDebugLine,
    WriteProgress,
    ReadLine,
    ReadLineAsSecureString,
    PromptForChoice,
    Prompt,
    PromptForCredential,
    Other(i64),
}

impl HostMethodId {
    /// Decode a host method id from the PSRP wire value.
    #[must_use]
    pub fn from_i64(v: i64) -> Self {
        match v {
            11 => Self::ReadLine,
            12 => Self::ReadLineAsSecureString,
            15 => Self::WriteLine1,
            16 => Self::WriteLine2,
            17 => Self::WriteLine3,
            18 => Self::WriteErrorLine,
            19 => Self::WriteDebugLine,
            20 => Self::WriteProgress,
            21 => Self::WriteVerboseLine,
            22 => Self::WriteWarningLine,
            23 => Self::Prompt,
            24 => Self::PromptForCredential,
            26 => Self::PromptForChoice,
            other => Self::Other(other),
        }
    }

    /// Encode back to the wire value.
    #[must_use]
    pub fn to_i64(self) -> i64 {
        match self {
            Self::ReadLine => 11,
            Self::ReadLineAsSecureString => 12,
            Self::WriteLine1 => 15,
            Self::WriteLine2 => 16,
            Self::WriteLine3 => 17,
            Self::WriteErrorLine => 18,
            Self::WriteDebugLine => 19,
            Self::WriteProgress => 20,
            Self::WriteVerboseLine => 21,
            Self::WriteWarningLine => 22,
            Self::Prompt => 23,
            Self::PromptForCredential => 24,
            Self::PromptForChoice => 26,
            Self::Other(v) => v,
        }
    }

    /// High-level category — what kind of host call is this?
    #[must_use]
    pub fn kind(self) -> HostCallKind {
        match self {
            Self::ReadLine => HostCallKind::ReadInput,
            Self::ReadLineAsSecureString => HostCallKind::ReadSecureInput,
            Self::PromptForChoice => HostCallKind::PromptForChoice,
            Self::Prompt => HostCallKind::Prompt,
            Self::PromptForCredential => HostCallKind::GetCredential,
            Self::Other(v) => HostCallKind::Other(v),
            _ => HostCallKind::Other(self.to_i64()),
        }
    }

    /// True for the methods that return nothing in the table of MS-PSRP
    /// 2.2.3.17, whether they have a variant or not: the client MUST NOT
    /// answer those, and MUST answer every other one, or the remote script
    /// waits for ever.
    #[must_use]
    pub fn is_void(self) -> bool {
        matches!(
            self.to_i64(),
            // SetShouldExit, Enter/ExitNestedPrompt, NotifyBegin/EndApplication.
            6..=10
            // Write1, Write2, WriteLine1-3, WriteErrorLine, WriteDebugLine,
            // WriteProgress, WriteVerboseLine, WriteWarningLine.
            | 13..=22
            // The setters of the raw UI: foreground and background colour,
            // cursor position, window position, cursor size, buffer size,
            // window size, window title.
            | 28 | 30 | 32 | 34 | 36 | 38 | 40 | 42
            // FlushInputBuffer, SetBufferContents1-2.
            | 47..=49
            // ScrollBufferContents, PushRunspace, PopRunspace.
            | 51..=53
        )
    }
}

/// `Write1(value)` and `Write2(foreground, background, value)`: they have no
/// variant (adding one would break exhaustive matches on [`HostMethodId`]).
const WRITE1: i64 = 13;
const WRITE2: i64 = 14;
/// `PromptForCredential2`: the first four parameters of
/// `PromptForCredential1`, then the credential types and options.
const PROMPT_FOR_CREDENTIAL2: i64 = 25;

fn unwrap_list(value: &PsValue) -> Option<&[PsValue]> {
    match value {
        PsValue::List(list) => Some(list.as_slice()),
        PsValue::Object(obj) => match obj.get("_value") {
            Some(PsValue::List(list)) => Some(list.as_slice()),
            _ => None,
        },
        _ => None,
    }
}

fn field_description_name(value: &PsValue) -> Option<String> {
    if let PsValue::Object(obj) = value {
        for key in ["name", "Name", "label", "Label"] {
            if let Some(s) = obj.get(key).and_then(PsValue::as_str) {
                return Some(s.to_string());
            }
        }
        return None;
    }
    value.as_str().map(str::to_string)
}

/// CMRemote patch: the field's .NET type, empty when the server gave none.
fn field_description_type(value: &PsValue) -> String {
    let PsValue::Object(obj) = value else {
        return String::new();
    };
    obj.get("parameterTypeFullName")
        .and_then(PsValue::as_str)
        .unwrap_or_default()
        .to_string()
}

/// Dispatch a host method call to a [`PsHost`] implementation.
///
/// `mi` is the method id extracted from the PSRP `*HostCall` message,
/// `mp` is the ordered argument list. The function returns an `Option<PsValue>`:
/// `None` for void methods (no response expected), `Some` for methods
/// that require a `*HostResponse` carrying the return value.
pub async fn dispatch_host_call(
    host: &dyn PsHost,
    mi: HostMethodId,
    mp: &[PsValue],
) -> Result<Option<PsValue>> {
    // Void methods: fire-and-forget.
    if mi.is_void() {
        let text = mp
            .iter()
            .filter_map(PsValue::as_str)
            .collect::<Vec<_>>()
            .join(" ");
        match mi {
            // CMRemote patch: keep the colours of WriteLine3 and Write2.
            HostMethodId::WriteLine3 | HostMethodId::Other(WRITE2)
                if mp.first().and_then(PsValue::as_i64).is_some()
                    && mp.get(1).and_then(PsValue::as_i64).is_some() =>
            {
                let color = |index: usize| mp.get(index).and_then(PsValue::as_i64).unwrap_or(-1);
                let newline = mi == HostMethodId::WriteLine3;
                host.write_colored(color(0), color(1), &text, newline).await;
            }
            HostMethodId::WriteLine1 | HostMethodId::WriteLine2 | HostMethodId::WriteLine3 => {
                host.write_line(&text).await;
            }
            HostMethodId::Other(WRITE1 | WRITE2) => host.write(&text).await,
            HostMethodId::WriteErrorLine => host.write_error_line(&text).await,
            HostMethodId::WriteWarningLine => host.write_warning_line(&text).await,
            HostMethodId::WriteVerboseLine => host.write_verbose_line(&text).await,
            HostMethodId::WriteDebugLine => host.write_debug_line(&text).await,
            HostMethodId::WriteProgress => {
                let source_id = mp.first().and_then(PsValue::as_i64).unwrap_or(0);
                let record = mp.get(1).cloned().unwrap_or(PsValue::Null);
                host.write_progress(source_id, record).await;
            }
            // The other methods that return nothing (`SetShouldExit`,
            // `SetCursorPosition`, ...): nothing a `PsHost` can be told, and
            // no answer to send.
            _ => {}
        }
        return Ok(None);
    }

    // Interactive methods: return a value (or an error) wrapped in Some.
    match mi {
        HostMethodId::ReadLine => Ok(Some(PsValue::String(host.read_line().await?))),
        HostMethodId::ReadLineAsSecureString => Ok(Some(PsValue::SecureString(
            host.read_line_as_secure_string().await?,
        ))),
        HostMethodId::PromptForChoice => {
            let caption = mp.first().and_then(PsValue::as_str).unwrap_or_default();
            let message = mp.get(1).and_then(PsValue::as_str).unwrap_or_default();
            let choices: Vec<(String, String)> = match mp.get(2).and_then(unwrap_list) {
                Some(list) => list
                    .iter()
                    .filter_map(|v| {
                        v.properties().map(|p| {
                            (
                                p.get("Label")
                                    .or_else(|| p.get("label"))
                                    .and_then(PsValue::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                                p.get("HelpMessage")
                                    .or_else(|| p.get("helpMessage"))
                                    .and_then(PsValue::as_str)
                                    .unwrap_or("")
                                    .to_string(),
                            )
                        })
                    })
                    .collect(),
                None => Vec::new(),
            };
            let default = mp.get(3).and_then(PsValue::as_i32).unwrap_or(0);
            let choice = host
                .prompt_for_choice(caption, message, &choices, default)
                .await?;
            Ok(Some(PsValue::I32(choice)))
        }
        HostMethodId::Prompt => {
            let caption = mp.first().and_then(PsValue::as_str).unwrap_or_default();
            let message = mp.get(1).and_then(PsValue::as_str).unwrap_or_default();
            // The `fields` argument in PSRP is a list of FieldDescription objects
            // (typically wrapped in `<Obj><LST>…</LST></Obj>` on the wire).
            let fields: Vec<(String, String)> = match mp.get(2).and_then(unwrap_list) {
                Some(list) => list
                    .iter()
                    .filter_map(|v| Some((field_description_name(v)?, field_description_type(v))))
                    .collect(),
                None => Vec::new(),
            };
            let out = host.prompt_typed(caption, message, &fields).await?;
            // MS-PSRP §2.2.3.17: `Prompt` returns `Dictionary<string, PSObject>`
            // keyed by field name.
            let entries: Vec<(PsValue, PsValue)> = fields
                .into_iter()
                .zip(out)
                .map(|((name, _), val)| (PsValue::String(name), val))
                .collect();
            Ok(Some(PsValue::Dict(entries)))
        }
        HostMethodId::PromptForCredential | HostMethodId::Other(PROMPT_FOR_CREDENTIAL2) => {
            let caption = mp.first().and_then(PsValue::as_str).unwrap_or_default();
            let message = mp.get(1).and_then(PsValue::as_str).unwrap_or_default();
            let user = mp.get(2).and_then(PsValue::as_str).unwrap_or_default();
            let (u, p) = host.get_credential(caption, message, user).await?;
            let obj = crate::clixml::PsObject::new()
                .with("UserName", PsValue::String(u))
                .with("Password", PsValue::SecureString(p));
            Ok(Some(PsValue::Object(obj)))
        }
        _ => Err(host.rejection_for(mi.kind())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn no_interaction_rejects_reads() {
        let h = NoInteractionHost;
        assert!(h.read_line().await.is_err());
        assert!(h.read_line_as_secure_string().await.is_err());
        assert!(h.prompt_for_choice("", "", &[], 0).await.is_err());
        assert!(h.prompt("", "", &[]).await.is_err());
        assert!(h.get_credential("", "", "").await.is_err());
    }

    #[tokio::test]
    async fn no_interaction_accepts_writes() {
        let h = NoInteractionHost;
        h.write_line("x").await;
        h.write("x").await;
        h.write_error_line("x").await;
        h.write_warning_line("x").await;
        h.write_verbose_line("x").await;
        h.write_debug_line("x").await;
        h.write_progress(0, PsValue::Null).await;
    }

    #[tokio::test]
    async fn buffered_host_captures_lines() {
        let h = BufferedHost::new();
        h.write_line("hello").await;
        h.write_warning_line("warn").await;
        h.write_error_line("err").await;
        assert_eq!(h.lines(), vec!["hello".to_string()]);
        assert_eq!(h.warnings(), vec!["warn".to_string()]);
        assert_eq!(h.errors(), vec!["err".to_string()]);
    }

    #[tokio::test]
    async fn buffered_host_captures_partial_verbose_and_debug_writes() {
        let h = BufferedHost::new();
        h.write("partial").await;
        h.write_verbose_line("verbose").await;
        h.write_debug_line("debug").await;
        assert_eq!(h.lines(), vec!["partial".to_string()]);
        // Verbose and debug have no public snapshot: read the buffers.
        let inner = h.inner.lock().unwrap();
        assert_eq!(inner.verbose, vec!["verbose".to_string()]);
        assert_eq!(inner.debug, vec!["debug".to_string()]);
    }

    #[tokio::test]
    async fn buffered_host_survives_a_poisoned_lock() {
        let h = BufferedHost::new();
        let clone = h.clone();
        let _ = std::thread::spawn(move || {
            let _guard = clone.inner.lock().unwrap();
            panic!("poison the buffer");
        })
        .join();
        h.write_line("after").await;
        assert_eq!(h.lines(), vec!["after".to_string()]);
    }

    #[tokio::test]
    async fn dispatch_void_write_line() {
        let h = BufferedHost::new();
        let out = dispatch_host_call(
            &h,
            HostMethodId::WriteLine1,
            &[PsValue::String("hi".into())],
        )
        .await
        .unwrap();
        assert!(out.is_none());
        assert_eq!(h.lines(), vec!["hi".to_string()]);
    }

    #[tokio::test]
    async fn dispatch_read_line_rejected_by_default() {
        let h = NoInteractionHost;
        let err = dispatch_host_call(&h, HostMethodId::ReadLine, &[])
            .await
            .unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)));
    }

    #[tokio::test]
    async fn dispatch_read_line_custom_host() {
        struct Yes;
        #[async_trait]
        impl PsHost for Yes {
            async fn read_line(&self) -> Result<String> {
                Ok("yes".into())
            }
        }
        let out = dispatch_host_call(&Yes, HostMethodId::ReadLine, &[])
            .await
            .unwrap();
        assert_eq!(out, Some(PsValue::String("yes".into())));
    }

    #[test]
    fn host_method_id_roundtrip() {
        for (n, expected) in [
            (15i64, HostMethodId::WriteLine1),
            (18, HostMethodId::WriteErrorLine),
            (11, HostMethodId::ReadLine),
            (26, HostMethodId::PromptForChoice),
            (999, HostMethodId::Other(999)),
        ] {
            let id = HostMethodId::from_i64(n);
            assert_eq!(id, expected);
            assert_eq!(id.to_i64(), n);
        }
    }

    #[test]
    fn is_void_is_correct() {
        assert!(HostMethodId::WriteLine1.is_void());
        assert!(HostMethodId::WriteProgress.is_void());
        assert!(!HostMethodId::ReadLine.is_void());
        assert!(!HostMethodId::PromptForChoice.is_void());
    }

    /// The table of MS-PSRP 2.2.3.17, whole: the name of each method and
    /// whether it returns a value. `None` in the middle column: the method
    /// has no variant and decodes to `Other`.
    #[rustfmt::skip]
    const SPEC_TABLE: [(i64, Option<HostMethodId>, &str, bool); 56] = [
        (1, None, "GetName", true),
        (2, None, "GetVersion", true),
        (3, None, "GetInstanceId", true),
        (4, None, "GetCurrentCulture", true),
        (5, None, "GetCurrentUICulture", true),
        (6, None, "SetShouldExit", false),
        (7, None, "EnterNestedPrompt", false),
        (8, None, "ExitNestedPrompt", false),
        (9, None, "NotifyBeginApplication", false),
        (10, None, "NotifyEndApplication", false),
        (11, Some(HostMethodId::ReadLine), "ReadLine", true),
        (12, Some(HostMethodId::ReadLineAsSecureString), "ReadLineAsSecureString", true),
        (13, None, "Write1", false),
        (14, None, "Write2", false),
        (15, Some(HostMethodId::WriteLine1), "WriteLine1", false),
        (16, Some(HostMethodId::WriteLine2), "WriteLine2", false),
        (17, Some(HostMethodId::WriteLine3), "WriteLine3", false),
        (18, Some(HostMethodId::WriteErrorLine), "WriteErrorLine", false),
        (19, Some(HostMethodId::WriteDebugLine), "WriteDebugLine", false),
        (20, Some(HostMethodId::WriteProgress), "WriteProgress", false),
        (21, Some(HostMethodId::WriteVerboseLine), "WriteVerboseLine", false),
        (22, Some(HostMethodId::WriteWarningLine), "WriteWarningLine", false),
        (23, Some(HostMethodId::Prompt), "Prompt", true),
        (24, Some(HostMethodId::PromptForCredential), "PromptForCredential1", true),
        (25, None, "PromptForCredential2", true),
        (26, Some(HostMethodId::PromptForChoice), "PromptForChoice", true),
        (27, None, "GetForegroundColor", true),
        (28, None, "SetForegroundColor", false),
        (29, None, "GetBackgroundColor", true),
        (30, None, "SetBackgroundColor", false),
        (31, None, "GetCursorPosition", true),
        (32, None, "SetCursorPosition", false),
        (33, None, "GetWindowPosition", true),
        (34, None, "SetWindowPosition", false),
        (35, None, "GetCursorSize", true),
        (36, None, "SetCursorSize", false),
        (37, None, "GetBufferSize", true),
        (38, None, "SetBufferSize", false),
        (39, None, "GetWindowSize", true),
        (40, None, "SetWindowSize", false),
        (41, None, "GetWindowTitle", true),
        (42, None, "SetWindowTitle", false),
        (43, None, "GetMaxWindowSize", true),
        (44, None, "GetMaxPhysicalWindowSize", true),
        (45, None, "GetKeyAvailable", true),
        (46, None, "ReadKey", true),
        (47, None, "FlushInputBuffer", false),
        (48, None, "SetBufferContents1", false),
        (49, None, "SetBufferContents2", false),
        (50, None, "GetBufferContents", true),
        (51, None, "ScrollBufferContents", false),
        (52, None, "PushRunspace", false),
        (53, None, "PopRunspace", false),
        (54, None, "GetIsRunspacePushed", true),
        (55, None, "GetRunspace", true),
        (56, None, "PromptForChoiceMultipleSelection", true),
    ];

    /// Regression: the ids were 11 to 18 for the writes and 51 to 56 for the
    /// reads, numbers of no version of the protocol. Every id of the table
    /// decodes to its method, encodes back to itself, and is void exactly
    /// when the table gives it no return value.
    #[test]
    fn host_method_ids_follow_ms_psrp_2_2_3_17() {
        for (n, (id, variant, name, returns)) in (1i64..).zip(SPEC_TABLE) {
            assert_eq!(id, n, "the table lists every id once, in order");
            let decoded = HostMethodId::from_i64(id);
            assert_eq!(
                decoded,
                variant.unwrap_or(HostMethodId::Other(id)),
                "{name}"
            );
            assert_eq!(decoded.to_i64(), id, "{name}");
            assert_eq!(decoded.is_void(), !returns, "{name} ({id})");
            if let Some(variant) = variant {
                // The variant is named after the method (`PromptForCredential`
                // serves `PromptForCredential1`).
                assert!(name.starts_with(&format!("{variant:?}")), "{name}");
            }
        }
        // Outside the table: unknown, so answered (with an error).
        for id in [i64::MIN, -1, 0, 57, 999, i64::MAX] {
            let decoded = HostMethodId::from_i64(id);
            assert_eq!(decoded, HostMethodId::Other(id));
            assert_eq!(decoded.to_i64(), id);
            assert!(!decoded.is_void(), "{id}");
        }
    }

    /// Every method of the table gets what the protocol requires from the
    /// default host: no answer when it returns nothing, an answer (here the
    /// rejection) when it returns a value, so the remote script never waits.
    #[tokio::test]
    async fn every_method_is_answered_exactly_when_it_returns_a_value() {
        for (id, _, name, returns) in SPEC_TABLE {
            let out = dispatch_host_call(&NoInteractionHost, HostMethodId::from_i64(id), &[]).await;
            if returns {
                assert!(
                    matches!(out, Err(PsrpError::Protocol(_))),
                    "{name}: {out:?}"
                );
            } else {
                assert_eq!(out.unwrap(), None, "{name}");
            }
        }
    }

    /// `Write1` and `Write2` have no variant but reach `PsHost::write`; the
    /// colours of `Write2` are not text.
    #[tokio::test]
    async fn write1_and_write2_reach_the_host() {
        let h = BufferedHost::new();
        let out = dispatch_host_call(
            &h,
            HostMethodId::from_i64(13),
            &[PsValue::String("a".into())],
        )
        .await
        .unwrap();
        assert_eq!(out, None);
        dispatch_host_call(
            &h,
            HostMethodId::from_i64(14),
            &[
                PsValue::I32(7),
                PsValue::I32(0),
                PsValue::String("b".into()),
            ],
        )
        .await
        .unwrap();
        // A void method that is not a write tells the host nothing.
        dispatch_host_call(
            &h,
            HostMethodId::from_i64(6),
            &[PsValue::String("c".into())],
        )
        .await
        .unwrap();
        // `BufferedHost` keeps `write` and `write_line` in the same buffer.
        assert_eq!(h.lines(), vec!["a".to_string(), "b".to_string()]);
    }

    /// `PromptForCredential2` is served like `PromptForCredential1`.
    #[tokio::test]
    async fn prompt_for_credential2_reaches_get_credential() {
        struct Creds;
        #[async_trait]
        impl PsHost for Creds {
            async fn get_credential(
                &self,
                caption: &str,
                message: &str,
                user: &str,
            ) -> Result<(String, String)> {
                Ok((format!("{caption}/{message}/{user}"), "pw".into()))
            }
        }
        let mp = [
            PsValue::String("cap".into()),
            PsValue::String("msg".into()),
            PsValue::String("bob".into()),
            PsValue::String("target".into()),
            PsValue::I32(1),
            PsValue::I32(0),
        ];
        for id in [24, 25] {
            let out = dispatch_host_call(&Creds, HostMethodId::from_i64(id), &mp)
                .await
                .unwrap()
                .unwrap();
            let obj = out.properties().unwrap();
            assert_eq!(
                obj.get("UserName"),
                Some(&PsValue::String("cap/msg/bob".into())),
                "{id}"
            );
            assert_eq!(
                obj.get("Password"),
                Some(&PsValue::SecureString("pw".into())),
                "{id}"
            );
        }
    }

    // ---------- Phase D: dispatch coverage ----------

    #[tokio::test]
    async fn dispatch_write_error_line() {
        let h = BufferedHost::new();
        dispatch_host_call(
            &h,
            HostMethodId::WriteErrorLine,
            &[PsValue::String("oops".into())],
        )
        .await
        .unwrap();
        assert_eq!(h.errors(), vec!["oops".to_string()]);
    }

    #[tokio::test]
    async fn dispatch_write_warning_line() {
        let h = BufferedHost::new();
        dispatch_host_call(
            &h,
            HostMethodId::WriteWarningLine,
            &[PsValue::String("warn".into())],
        )
        .await
        .unwrap();
        assert_eq!(h.warnings(), vec!["warn".to_string()]);
    }

    #[tokio::test]
    async fn dispatch_write_verbose_debug_progress() {
        let h = BufferedHost::new();
        dispatch_host_call(
            &h,
            HostMethodId::WriteVerboseLine,
            &[PsValue::String("v".into())],
        )
        .await
        .unwrap();
        dispatch_host_call(
            &h,
            HostMethodId::WriteDebugLine,
            &[PsValue::String("d".into())],
        )
        .await
        .unwrap();
        dispatch_host_call(
            &h,
            HostMethodId::WriteProgress,
            &[PsValue::I64(0), PsValue::Null],
        )
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn dispatch_prompt_for_choice_custom_host() {
        use async_trait::async_trait;
        struct Chooser;
        #[async_trait]
        impl PsHost for Chooser {
            async fn prompt_for_choice(
                &self,
                caption: &str,
                message: &str,
                choices: &[(String, String)],
                default: i32,
            ) -> Result<i32> {
                assert_eq!(caption, "Cap");
                assert_eq!(message, "Msg");
                assert_eq!(choices.len(), 2);
                assert_eq!(default, 1);
                Ok(1)
            }
        }

        let choice_obj = |label: &str, help: &str| {
            PsValue::Object(
                crate::clixml::PsObject::new()
                    .with("Label", PsValue::String(label.into()))
                    .with("HelpMessage", PsValue::String(help.into())),
            )
        };
        let out = dispatch_host_call(
            &Chooser,
            HostMethodId::PromptForChoice,
            &[
                PsValue::String("Cap".into()),
                PsValue::String("Msg".into()),
                PsValue::List(vec![choice_obj("A", "a-help"), choice_obj("B", "b-help")]),
                PsValue::I32(1),
            ],
        )
        .await
        .unwrap();
        assert_eq!(out, Some(PsValue::I32(1)));
    }

    #[tokio::test]
    async fn dispatch_prompt_custom_host() {
        use async_trait::async_trait;
        struct Prompter;
        #[async_trait]
        impl PsHost for Prompter {
            async fn prompt(
                &self,
                _caption: &str,
                _message: &str,
                _fields: &[String],
            ) -> Result<Vec<PsValue>> {
                Ok(vec![PsValue::String("ok".into())])
            }
        }

        let out = dispatch_host_call(
            &Prompter,
            HostMethodId::Prompt,
            &[
                PsValue::String("Cap".into()),
                PsValue::String("Msg".into()),
                PsValue::List(vec![PsValue::String("f1".into())]),
            ],
        )
        .await
        .unwrap();
        match out {
            Some(PsValue::Dict(entries)) => {
                assert_eq!(
                    entries,
                    vec![(PsValue::String("f1".into()), PsValue::String("ok".into()))]
                );
            }
            other => panic!("expected dict, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn dispatch_get_credential_custom_host() {
        use async_trait::async_trait;
        struct Creds;
        #[async_trait]
        impl PsHost for Creds {
            async fn get_credential(
                &self,
                _caption: &str,
                _message: &str,
                _user: &str,
            ) -> Result<(String, String)> {
                Ok(("alice".into(), "s3cret".into()))
            }
        }

        let out = dispatch_host_call(
            &Creds,
            HostMethodId::PromptForCredential,
            &[
                PsValue::String(String::new()),
                PsValue::String(String::new()),
                PsValue::String("alice".into()),
            ],
        )
        .await
        .unwrap();
        match out {
            Some(PsValue::Object(o)) => {
                assert_eq!(o.get("UserName"), Some(&PsValue::String("alice".into())));
                assert_eq!(
                    o.get("Password"),
                    Some(&PsValue::SecureString("s3cret".into()))
                );
            }
            _ => panic!("expected PsObject"),
        }
    }

    #[tokio::test]
    async fn dispatch_read_secure_string_custom_host() {
        use async_trait::async_trait;
        struct Secret;
        #[async_trait]
        impl PsHost for Secret {
            async fn read_line_as_secure_string(&self) -> Result<String> {
                Ok("hidden".into())
            }
        }
        let out = dispatch_host_call(&Secret, HostMethodId::ReadLineAsSecureString, &[])
            .await
            .unwrap();
        assert_eq!(out, Some(PsValue::SecureString("hidden".into())));
    }

    #[tokio::test]
    async fn dispatch_unknown_method_rejected() {
        let h = NoInteractionHost;
        // method id 999 → HostMethodId::Other → rejection
        let err = dispatch_host_call(&h, HostMethodId::Other(999), &[])
            .await
            .unwrap_err();
        assert!(matches!(err, PsrpError::Protocol(_)));
    }

    #[tokio::test]
    async fn dispatch_writeline2_and_writeline3() {
        let h = BufferedHost::new();
        dispatch_host_call(
            &h,
            HostMethodId::WriteLine2,
            &[PsValue::String("line2".into())],
        )
        .await
        .unwrap();
        dispatch_host_call(
            &h,
            HostMethodId::WriteLine3,
            &[PsValue::String("line3".into())],
        )
        .await
        .unwrap();
        assert_eq!(h.lines(), vec!["line2".to_string(), "line3".to_string()]);
    }

    #[tokio::test]
    async fn dispatch_prompt_for_choice_non_list_choices() {
        // When choices is not a PsValue::List, should default to empty Vec
        use async_trait::async_trait;
        struct Chooser;
        #[async_trait]
        impl PsHost for Chooser {
            async fn prompt_for_choice(
                &self,
                _caption: &str,
                _message: &str,
                choices: &[(String, String)],
                _default: i32,
            ) -> Result<i32> {
                assert!(choices.is_empty(), "{choices:?}");
                Ok(0)
            }
        }
        let out = dispatch_host_call(
            &Chooser,
            HostMethodId::PromptForChoice,
            &[
                PsValue::String("Cap".into()),
                PsValue::String("Msg".into()),
                PsValue::I32(42), // not a list
                PsValue::I32(0),
            ],
        )
        .await
        .unwrap();
        assert_eq!(out, Some(PsValue::I32(0)));
    }

    #[tokio::test]
    async fn dispatch_prompt_non_list_fields() {
        use async_trait::async_trait;
        struct Prompter;
        #[async_trait]
        impl PsHost for Prompter {
            async fn prompt(
                &self,
                _caption: &str,
                _message: &str,
                fields: &[String],
            ) -> Result<Vec<PsValue>> {
                assert!(fields.is_empty(), "{fields:?}");
                Ok(vec![])
            }
        }
        let out = dispatch_host_call(
            &Prompter,
            HostMethodId::Prompt,
            &[
                PsValue::String("C".into()),
                PsValue::String("M".into()),
                PsValue::I32(999), // not a list
            ],
        )
        .await
        .unwrap();
        assert_eq!(out, Some(PsValue::Dict(vec![])));
    }

    #[tokio::test]
    async fn dispatch_prompt_for_choice_from_real_clixml() {
        use async_trait::async_trait;
        struct Chooser;
        #[async_trait]
        impl PsHost for Chooser {
            async fn prompt_for_choice(
                &self,
                caption: &str,
                message: &str,
                choices: &[(String, String)],
                default: i32,
            ) -> Result<i32> {
                assert_eq!(caption, "Confirm");
                assert_eq!(message, "Proceed?");
                assert_eq!(
                    choices,
                    &[
                        ("&Yes".to_string(), "Continue".to_string()),
                        ("&No".to_string(), "Abort".to_string()),
                    ]
                );
                assert_eq!(default, 0);
                Ok(0)
            }
        }

        let xml = concat!(
            r#"<Obj RefId="0"><LST>"#,
            "<S>Confirm</S><S>Proceed?</S>",
            r#"<Obj RefId="1"><LST>"#,
            r#"<Obj RefId="2"><MS><S N="label">&amp;Yes</S><S N="helpMessage">Continue</S></MS></Obj>"#,
            r#"<Obj RefId="3"><MS><S N="Label">&amp;No</S><S N="HelpMessage">Abort</S></MS></Obj>"#,
            "</LST></Obj>",
            "<I32>0</I32>",
            "</LST></Obj>",
        );
        let parsed = crate::clixml::parse_clixml(xml).unwrap();
        let mp = unwrap_list(&parsed[0]).unwrap();
        let out = dispatch_host_call(&Chooser, HostMethodId::PromptForChoice, mp)
            .await
            .unwrap();
        assert_eq!(out, Some(PsValue::I32(0)));
    }

    #[tokio::test]
    async fn dispatch_prompt_from_real_clixml_field_descriptions() {
        use async_trait::async_trait;
        struct Prompter;
        #[async_trait]
        impl PsHost for Prompter {
            async fn prompt(
                &self,
                caption: &str,
                message: &str,
                fields: &[String],
            ) -> Result<Vec<PsValue>> {
                assert_eq!(caption, "Inputs");
                assert_eq!(message, "Fill in");
                assert_eq!(fields, &["User".to_string(), "Region".to_string()]);
                Ok(vec![
                    PsValue::String("alice".into()),
                    PsValue::String("eu-west".into()),
                ])
            }
        }

        let xml = concat!(
            r#"<Obj RefId="0"><LST>"#,
            "<S>Inputs</S><S>Fill in</S>",
            r#"<Obj RefId="1"><LST>"#,
            r#"<Obj RefId="2"><MS><S N="name">User</S><S N="label">Username</S></MS></Obj>"#,
            r#"<Obj RefId="3"><MS><S N="Label">Region</S></MS></Obj>"#,
            "</LST></Obj>",
            "</LST></Obj>",
        );
        let parsed = crate::clixml::parse_clixml(xml).unwrap();
        let mp = unwrap_list(&parsed[0]).unwrap();
        let out = dispatch_host_call(&Prompter, HostMethodId::Prompt, mp)
            .await
            .unwrap();
        assert_eq!(
            out,
            Some(PsValue::Dict(vec![
                (
                    PsValue::String("User".into()),
                    PsValue::String("alice".into())
                ),
                (
                    PsValue::String("Region".into()),
                    PsValue::String("eu-west".into())
                ),
            ]))
        );
    }

    #[test]
    fn host_call_kind_debug() {
        // Ensure every HostCallKind variant formats so the rejection
        // message paths stay test-covered.
        for k in [
            HostCallKind::ReadInput,
            HostCallKind::ReadSecureInput,
            HostCallKind::PromptForChoice,
            HostCallKind::Prompt,
            HostCallKind::GetCredential,
            HostCallKind::Other(7),
        ] {
            let _ = format!("{k:?}");
        }
    }

    #[test]
    fn host_info_defaults_and_console_colors() {
        let null = HostInfo::default();
        assert_eq!(null, HostInfo::null());
        assert!(null.is_null());
        assert!(null.is_host_null);
        assert!(null.is_host_ui_null);
        assert!(null.is_host_raw_ui_null);
        assert!(null.use_runspace_host);
        assert!(null.host_default_data.is_none());

        let interactive = HostInfo::interactive();
        assert!(!interactive.is_null());
        assert!(!interactive.is_host_null);
        assert!(!interactive.is_host_ui_null);
        assert!(!interactive.is_host_raw_ui_null);
        assert!(!interactive.use_runspace_host);
        let data = interactive.host_default_data.as_ref().unwrap();
        assert_eq!(data.foreground_color, ConsoleColor::Gray);
        assert_eq!(data.background_color, ConsoleColor::Black);
        assert_eq!(data.cursor_position, Coordinates::new(0, 0));
        assert_eq!(data.window_position, Coordinates::new(0, 0));
        assert_eq!(data.cursor_size, 25);
        assert_eq!(data.buffer_size, Size::new(120, 3000));
        assert_eq!(data.window_size, Size::new(120, 50));
        assert_eq!(data.max_window_size, Size::new(120, 50));
        assert_eq!(data.max_physical_window_size, Size::new(120, 50));
        assert_eq!(data.window_title, "");

        assert_eq!(NoInteractionHost.host_info(), HostInfo::null());
        assert_eq!(BufferedHost::new().host_info(), HostInfo::interactive());

        let colors = [
            (ConsoleColor::Black, 0),
            (ConsoleColor::DarkBlue, 1),
            (ConsoleColor::DarkGreen, 2),
            (ConsoleColor::DarkCyan, 3),
            (ConsoleColor::DarkRed, 4),
            (ConsoleColor::DarkMagenta, 5),
            (ConsoleColor::DarkYellow, 6),
            (ConsoleColor::Gray, 7),
            (ConsoleColor::DarkGray, 8),
            (ConsoleColor::Blue, 9),
            (ConsoleColor::Green, 10),
            (ConsoleColor::Cyan, 11),
            (ConsoleColor::Red, 12),
            (ConsoleColor::Magenta, 13),
            (ConsoleColor::Yellow, 14),
            (ConsoleColor::White, 15),
        ];
        for (color, expected) in colors {
            assert_eq!(color.to_i32(), expected);
        }
    }

    #[tokio::test]
    async fn buffered_host_respects_max_bytes_cap() {
        let h = BufferedHost::with_max_bytes(10);
        h.write_line("12345").await; // 5 bytes
        h.write_warning_line("67890").await; // 10 bytes total — accepted
        h.write_line("overflow").await; // 18 > 10 — dropped
        h.write_error_line("x").await; // 11 > 10 — dropped
        assert_eq!(h.lines(), vec!["12345".to_string()]);
        assert_eq!(h.warnings(), vec!["67890".to_string()]);
        assert_eq!(h.errors(), Vec::<String>::new());
    }
}
