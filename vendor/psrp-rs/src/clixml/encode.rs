//! CLIXML encoder.
//!
//! Every `<Obj>` element in the output carries a monotonic `RefId` issued
//! by [`RefIdAllocator`] so the decoder on the other side can resolve
//! back-references. Each call to [`to_clixml`] gets its own allocator —
//! references are scoped to the top-level call.

use std::cell::Cell;

use super::{PsObject, PsValue};

/// Serialize a [`PsValue`] into a CLIXML fragment (no `<Objs>` wrapper).
#[must_use]
pub fn to_clixml(value: &PsValue) -> String {
    let alloc = RefIdAllocator::new();
    let mut out = String::new();
    write_value_with(&mut out, value, None, &alloc);
    out
}

/// Allocator for monotonically increasing `RefId` values.
///
/// Callers that build CLIXML in multiple stages (e.g. the pipeline
/// creation XML, which is assembled field-by-field) can instantiate
/// their own allocator and thread it through the helpers so the whole
/// document uses a single numbering scheme.
#[derive(Debug)]
pub struct RefIdAllocator {
    next: Cell<u32>,
}

impl RefIdAllocator {
    /// Start issuing ids from `0`.
    #[must_use]
    pub fn new() -> Self {
        Self { next: Cell::new(0) }
    }

    /// Start issuing ids from `start` — useful when two allocator-free
    /// XML fragments need to be concatenated without overlapping.
    #[must_use]
    pub fn starting_at(start: u32) -> Self {
        Self {
            next: Cell::new(start),
        }
    }

    /// Allocate the next id.
    pub fn next(&self) -> u32 {
        let v = self.next.get();
        // Saturate rather than wrap: a document needing 2^32 ids is tens of
        // gigabytes of XML, so this is unreachable in practice, and a repeated
        // id is the safer failure than a panic (debug) or a restart at 0.
        self.next.set(v.saturating_add(1));
        v
    }
}

impl Default for RefIdAllocator {
    fn default() -> Self {
        Self::new()
    }
}

/// Write a value threading a caller-owned [`RefIdAllocator`] through
/// nested objects.
pub(crate) fn write_value_with(
    out: &mut String,
    value: &PsValue,
    name: Option<&str>,
    alloc: &RefIdAllocator,
) {
    match value {
        PsValue::Null => write_simple(out, "Nil", "", name, true),
        PsValue::Bool(b) => write_simple(out, "B", if *b { "true" } else { "false" }, name, false),
        PsValue::I8(v) => write_simple(out, "SB", &v.to_string(), name, false),
        PsValue::U8(v) => write_simple(out, "By", &v.to_string(), name, false),
        PsValue::I16(v) => write_simple(out, "I16", &v.to_string(), name, false),
        PsValue::U16(v) => write_simple(out, "U16", &v.to_string(), name, false),
        PsValue::I32(v) => write_simple(out, "I32", &v.to_string(), name, false),
        PsValue::U32(v) => write_simple(out, "U32", &v.to_string(), name, false),
        PsValue::I64(v) => write_simple(out, "I64", &v.to_string(), name, false),
        PsValue::U64(v) => write_simple(out, "U64", &v.to_string(), name, false),
        PsValue::F32(v) => write_simple(out, "Sg", &format_float(f64::from(*v)), name, false),
        PsValue::Double(v) => write_simple(out, "Db", &format_float(*v), name, false),
        PsValue::Decimal(s) => write_simple(out, "D", &escape(s), name, false),
        // A `[char]` is one UTF-16 unit (`ToUInt16` on the other side), which a
        // character outside the BMP is not: PowerShell would reject the whole
        // message, so it goes out as U+FFFD instead.
        PsValue::Char(c) => {
            let unit = u16::try_from(u32::from(*c)).unwrap_or(0xFFFD);
            write_simple(out, "C", &unit.to_string(), name, false);
        }
        PsValue::String(s) => write_simple(out, "S", &escape(s), name, false),
        PsValue::Bytes(b) => write_simple(out, "BA", &base64_encode(b), name, false),
        PsValue::DateTime(s) => write_simple(out, "DT", &escape(s), name, false),
        PsValue::Duration(s) => write_simple(out, "TS", &escape(s), name, false),
        PsValue::Guid(g) => write_simple(out, "G", &g.hyphenated().to_string(), name, false),
        PsValue::Version(s) => write_simple(out, "Version", &escape(s), name, false),
        PsValue::Uri(s) => write_simple(out, "URI", &escape(s), name, false),
        PsValue::Xml(s) => write_simple(out, "XD", &escape(s), name, false),
        PsValue::ScriptBlock(s) => write_simple(out, "SBK", &escape(s), name, false),
        PsValue::SecureString(s) => write_simple(out, "SS", &escape(s), name, false),
        PsValue::List(_) | PsValue::Dict(_) => {
            open_obj(out, name, alloc);
            write_container_body(out, value, alloc);
            out.push_str("</Obj>");
        }
        PsValue::Object(obj) => write_object(out, obj, name, alloc),
    }
}

/// Write the bare `<LST>` / `<DCT>` body of a container, without the
/// enclosing `<Obj>`.
///
/// Split out of [`write_value_with`] because a container stored under an
/// object's synthetic `_value` property is written *inside* that
/// object's `<Obj>`, not wrapped in a second one — which is how the
/// decoder spells it, and therefore the only spelling that round-trips.
/// Returns `false` if `value` is not a container.
fn write_container_body(out: &mut String, value: &PsValue, alloc: &RefIdAllocator) -> bool {
    match value {
        PsValue::List(items) => {
            out.push_str("<LST>");
            for item in items {
                write_value_with(out, item, None, alloc);
            }
            out.push_str("</LST>");
            true
        }
        PsValue::Dict(entries) => {
            out.push_str("<DCT>");
            for (k, v) in entries {
                out.push_str("<En>");
                write_value_with(out, k, Some("Key"), alloc);
                write_value_with(out, v, Some("Value"), alloc);
                out.push_str("</En>");
            }
            out.push_str("</DCT>");
            true
        }
        _ => false,
    }
}

pub(super) fn format_float(v: f64) -> String {
    if v.is_nan() {
        "NaN".into()
    } else if v.is_infinite() {
        if v.is_sign_positive() {
            "INF".into()
        } else {
            "-INF".into()
        }
    } else {
        format!("{v}")
    }
}

pub(super) fn write_simple(
    out: &mut String,
    tag: &str,
    body: &str,
    name: Option<&str>,
    self_close: bool,
) {
    if self_close {
        if let Some(n) = name {
            out.push('<');
            out.push_str(tag);
            out.push_str(" N=\"");
            out.push_str(&escape_attr(n));
            out.push_str("\"/>");
        } else {
            out.push('<');
            out.push_str(tag);
            out.push_str("/>");
        }
        return;
    }
    match name {
        Some(n) => {
            out.push('<');
            out.push_str(tag);
            out.push_str(" N=\"");
            out.push_str(&escape_attr(n));
            out.push_str("\">");
            out.push_str(body);
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
        None => {
            out.push('<');
            out.push_str(tag);
            out.push('>');
            out.push_str(body);
            out.push_str("</");
            out.push_str(tag);
            out.push('>');
        }
    }
}

fn open_obj(out: &mut String, name: Option<&str>, alloc: &RefIdAllocator) {
    let id = alloc.next();
    match name {
        Some(n) => {
            out.push_str("<Obj N=\"");
            out.push_str(&escape_attr(n));
            out.push_str(&format!("\" RefId=\"{id}\">"));
        }
        None => out.push_str(&format!("<Obj RefId=\"{id}\">")),
    }
}

fn write_object(out: &mut String, obj: &PsObject, name: Option<&str>, alloc: &RefIdAllocator) {
    open_obj(out, name, alloc);
    if !obj.type_names.is_empty() {
        out.push_str(&format!("<TN RefId=\"{}\">", alloc.next()));
        for tn in &obj.type_names {
            out.push_str("<T>");
            out.push_str(&escape(tn));
            out.push_str("</T>");
        }
        out.push_str("</TN>");
    }
    if let Some(ts) = &obj.to_string {
        out.push_str("<ToString>");
        out.push_str(&escape(ts));
        out.push_str("</ToString>");
    }
    // The synthetic "_value" property is rendered as a bare child of
    // the Obj (used for enum encoding via `ps_enum`).
    let value_prop = obj.properties.get("_value").cloned();
    let other_props: Vec<(&String, &PsValue)> = obj
        .properties
        .iter()
        .filter(|(k, _)| k.as_str() != "_value")
        .collect();
    if let Some(v) = &value_prop {
        // A container under `_value` is emitted as a bare `<LST>` /
        // `<DCT>` child. Routing it through `write_value_with` would wrap
        // it in a second `<Obj>`, which the decoder skips as an unknown
        // element — silently dropping the whole container.
        if !write_container_body(out, v, alloc) {
            write_value_with(out, v, None, alloc);
        }
    }
    if !other_props.is_empty() {
        out.push_str("<MS>");
        for (k, v) in other_props {
            write_value_with(out, v, Some(k), alloc);
        }
        out.push_str("</MS>");
    }
    out.push_str("</Obj>");
}

/// Build a `<Obj>` representing a .NET `enum` value with the full type
/// hierarchy that strict PSRP server-side deserialisers expect.
///
/// Output shape (RefId numbering is left to the caller's allocator):
/// ```xml
/// <Obj RefId="…">
///   <TN RefId="…">
///     <T>System.Management.Automation.Runspaces.PSThreadOptions</T>
///     <T>System.Enum</T>
///     <T>System.ValueType</T>
///     <T>System.Object</T>
///   </TN>
///   <ToString>Default</ToString>
///   <I32>0</I32>
/// </Obj>
/// ```
#[must_use]
pub fn ps_enum(enum_type: &str, value_name: &str, integer_value: i32) -> PsValue {
    let mut obj = PsObject::new().with_type_names([
        enum_type.to_string(),
        "System.Enum".to_string(),
        "System.ValueType".to_string(),
        "System.Object".to_string(),
    ]);
    obj.to_string = Some(value_name.to_string());
    // The enum's wire value is a *bare* integer at the root of the
    // object's body — we represent it via a synthetic `_value` property
    // that the encoder treats specially below.
    obj.properties
        .insert("_value".into(), PsValue::I32(integer_value));
    PsValue::Object(obj)
}

/// Build the minimum-viable `HostInfo` object required by an
/// `InitRunspacePool` message — declares "no host" so the server
/// doesn't try to call back into us during the handshake.
#[must_use]
pub fn ps_host_info_null() -> PsValue {
    ps_host_info(&crate::host::HostInfo::null())
}

/// Build a CLIXML `HostInfo` object conforming to MS-PSRP §2.2.3.14.
///
/// When `info` has [`host_default_data`](crate::host::HostInfo::host_default_data)
/// set, emits `_hostDefaultData` with the `data` `System.Collections.Hashtable`
/// mapping keys `0..=9` (`ForegroundColor`, `BackgroundColor`,
/// `CursorPosition`, `WindowPosition`, `CursorSize`, `BufferSize`,
/// `WindowSize`, `MaxWindowSize`, `MaxPhysicalWindowSize`, `WindowTitle`) to
/// typed `{ T, V }` entries as expected by PowerShell's `RemoteHostEncoder`.
#[must_use]
pub fn ps_host_info(info: &crate::host::HostInfo) -> PsValue {
    let mut obj = PsObject::new()
        .with("_isHostNull", PsValue::Bool(info.is_host_null))
        .with("_isHostUINull", PsValue::Bool(info.is_host_ui_null))
        .with("_isHostRawUINull", PsValue::Bool(info.is_host_raw_ui_null))
        .with("_useRunspaceHost", PsValue::Bool(info.use_runspace_host));

    if let Some(default_data) = &info.host_default_data {
        let typed = |type_name: &str, value: PsValue| -> PsValue {
            PsValue::Object(
                PsObject::new()
                    .with("T", PsValue::String(type_name.to_string()))
                    .with("V", value),
            )
        };
        let coords = |c: crate::host::Coordinates| -> PsValue {
            typed(
                "System.Management.Automation.Host.Coordinates",
                PsValue::Object(
                    PsObject::new()
                        .with("x", PsValue::I32(c.x))
                        .with("y", PsValue::I32(c.y)),
                ),
            )
        };
        let size = |s: crate::host::Size| -> PsValue {
            typed(
                "System.Management.Automation.Host.Size",
                PsValue::Object(
                    PsObject::new()
                        .with("width", PsValue::I32(s.width))
                        .with("height", PsValue::I32(s.height)),
                ),
            )
        };

        let entries = vec![
            (
                PsValue::I32(0),
                typed(
                    "System.ConsoleColor",
                    PsValue::I32(default_data.foreground_color.to_i32()),
                ),
            ),
            (
                PsValue::I32(1),
                typed(
                    "System.ConsoleColor",
                    PsValue::I32(default_data.background_color.to_i32()),
                ),
            ),
            (PsValue::I32(2), coords(default_data.cursor_position)),
            (PsValue::I32(3), coords(default_data.window_position)),
            (
                PsValue::I32(4),
                typed("System.Int32", PsValue::I32(default_data.cursor_size)),
            ),
            (PsValue::I32(5), size(default_data.buffer_size)),
            (PsValue::I32(6), size(default_data.window_size)),
            (PsValue::I32(7), size(default_data.max_window_size)),
            (PsValue::I32(8), size(default_data.max_physical_window_size)),
            (
                PsValue::I32(9),
                typed(
                    "System.String",
                    PsValue::String(default_data.window_title.clone()),
                ),
            ),
        ];

        let mut data_table =
            PsObject::new().with_type_names(["System.Collections.Hashtable", "System.Object"]);
        data_table
            .properties
            .insert("_value".into(), PsValue::Dict(entries));

        let default_data_obj = PsObject::new().with("data", PsValue::Object(data_table));
        obj = obj.with("_hostDefaultData", PsValue::Object(default_data_obj));
    }

    PsValue::Object(obj)
}

/// Escape a string for XML **text** content.
///
/// Control characters below 0x20 are emitted as PowerShell's `_xHHHH_`
/// escapes, except `\t` and `\n`, which XML text preserves verbatim. `\r`
/// is escaped as well: XML end-of-line normalisation (XML 1.0 §2.11),
/// which PowerShell's reader applies to text, turns a literal CR or CRLF
/// into LF. A `_` followed by `x` or `X` is escaped too (as `_x005F_`),
/// so that the decoder never mistakes the caller's text for an escape.
///
/// PowerShell's own encoder also escapes `\t` and `\n`. They are kept
/// literal here because they reach the server unchanged, and escaping
/// every newline would bloat a script and make it unreadable on the wire.
#[must_use]
pub fn escape(s: &str) -> String {
    escape_inner(s, false)
}

/// Escape a string for an XML **attribute value** (`N="…"`, `RefId="…"`).
///
/// Same as [`escape`] plus `\t` and `\n`, which a conforming XML parser
/// replaces with a space during attribute-value normalisation (XML 1.0
/// §3.3.3), as it does `\r`. Emitting them literally would therefore
/// silently turn a tab in a property name into a space on the way back.
#[must_use]
pub fn escape_attr(s: &str) -> String {
    escape_inner(s, true)
}

fn escape_inner(s: &str, attribute: bool) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '&' => out.push_str("&amp;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // A literal `_` followed by `x` or `X` is escaped itself, or the
            // decoder reads the user's text as an escape: `"9+_x001F_"`
            // would come back as `"9+\u{1f}"`. This is PowerShell's own
            // rule (`InternalSerializer.EncodeString`), and deciding on the
            // next character alone is what makes it exact: `x` is never
            // rewritten, so every `_x` the decoder reaches at a token
            // boundary opens an escape emitted here (an escape's trailing
            // `_` is consumed with it). Matching the whole `_xHHHH_` pattern on the
            // input instead missed a sequence closed by the escape of the
            // character after it (`"_x0041\r"` in an attribute). `X` is
            // covered because PowerShell decodes with
            // `XmlConvert.DecodeName`, which accepts `_X` too.
            '_' if matches!(chars.peek(), Some('x' | 'X')) => out.push_str("_x005F_"),
            // Tab and LF survive element text, not attribute values.
            '\t' | '\n' if attribute => {
                out.push_str(&format!("_x{:04X}_", u32::from(c)));
            }
            // Every other control character, CR included: end-of-line
            // normalisation turns a literal CR into LF even in text.
            c if u32::from(c) < 0x20 && c != '\t' && c != '\n' => {
                out.push_str(&format!("_x{:04X}_", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out
}

/// Alphabet character for the low six bits of `sextet`.
fn base64_char(sextet: u8) -> char {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    #[expect(
        clippy::indexing_slicing,
        reason = "the index is masked with 0x3F, so it is at most 63 on a 64-entry table"
    )]
    char::from(ALPHABET[usize::from(sextet & 0x3F)])
}

/// Minimal, allocation-conscious base64 encoder (standard alphabet).
#[must_use]
pub(crate) fn base64_encode(bytes: &[u8]) -> String {
    // Capacity is only a hint: 0 on the (unreachable) overflow.
    let capacity = bytes.len().div_ceil(3).checked_mul(4).unwrap_or(0);
    let mut out = String::with_capacity(capacity);
    let (chunks, rem) = bytes.as_chunks::<3>();
    for &[b0, b1, b2] in chunks {
        out.push(base64_char(b0 >> 2));
        out.push(base64_char(((b0 & 0x03) << 4) | (b1 >> 4)));
        out.push(base64_char(((b1 & 0x0F) << 2) | (b2 >> 6)));
        out.push(base64_char(b2));
    }
    match *rem {
        [] => {}
        [b0] => {
            out.push(base64_char(b0 >> 2));
            out.push(base64_char((b0 & 0x03) << 4));
            out.push('=');
            out.push('=');
        }
        [b0, b1] => {
            out.push(base64_char(b0 >> 2));
            out.push(base64_char(((b0 & 0x03) << 4) | (b1 >> 4)));
            out.push(base64_char((b1 & 0x0F) << 2));
            out.push('=');
        }
        // `as_chunks::<3>` leaves a remainder of fewer than three bytes.
        [_, _, _, ..] => unreachable!(),
    }
    out
}

// ---------------------------------------------------------------------------
// Pipeline CreatePipeline XML builder (MS-PSRP §2.2.2.12)
// ---------------------------------------------------------------------------

/// Describes one argument inside a [`PipelineCommandSpec`].
pub(crate) enum PipelineArgSpec<'a> {
    Named { name: &'a str, value: &'a PsValue },
    Positional(&'a PsValue),
    Switch(&'a str),
}

/// Describes one command inside a pipeline, decoupled from
/// `crate::pipeline::Command` so `clixml/` never imports `pipeline`.
pub(crate) struct PipelineCommandSpec<'a> {
    pub name: &'a str,
    pub is_script: bool,
    pub merge_errors_to_output: bool,
    pub args: Vec<PipelineArgSpec<'a>>,
}

/// Write a .NET enum `<Obj>` with a full `<TN>` type-name block.
///
/// Returns the `RefId` allocated for the `<TN>` element so subsequent
/// siblings can emit `<TNRef RefId="…"/>` instead.
fn write_enum_first_in_group(
    out: &mut String,
    name: Option<&str>,
    enum_type: &str,
    to_string: &str,
    value: i32,
    alloc: &RefIdAllocator,
) -> u32 {
    open_obj(out, name, alloc);
    let tn_id = alloc.next();
    out.push_str(&format!("<TN RefId=\"{tn_id}\">"));
    out.push_str("<T>");
    out.push_str(&escape(enum_type));
    out.push_str("</T><T>System.Enum</T><T>System.ValueType</T><T>System.Object</T>");
    out.push_str("</TN>");
    out.push_str("<ToString>");
    out.push_str(&escape(to_string));
    out.push_str("</ToString>");
    out.push_str(&format!("<I32>{value}</I32>"));
    out.push_str("</Obj>");
    tn_id
}

/// Write a .NET enum `<Obj>` with a `<TNRef>` back-reference to an
/// already-emitted `<TN>`.
fn write_enum_with_tnref(
    out: &mut String,
    name: Option<&str>,
    tn_ref_id: u32,
    to_string: &str,
    value: i32,
    alloc: &RefIdAllocator,
) {
    open_obj(out, name, alloc);
    out.push_str(&format!("<TNRef RefId=\"{tn_ref_id}\"/>"));
    out.push_str("<ToString>");
    out.push_str(&escape(to_string));
    out.push_str("</ToString>");
    out.push_str(&format!("<I32>{value}</I32>"));
    out.push_str("</Obj>");
}

/// Build the CLIXML body for a `CreatePipeline` message (MS-PSRP §2.2.2.12).
///
/// Produces exactly the same XML structure that `pypsrp` (Python) and older
/// hand-rolled Rust code emitted — including `TN`/`TNRef` sharing for
/// `PipelineResultTypes` enums and the `Cmds`/`Args` list type.
pub(crate) fn build_create_pipeline_xml(
    no_input: bool,
    add_to_history: bool,
    add_invocation_info: bool,
    host_info: &crate::host::HostInfo,
    commands: &[PipelineCommandSpec<'_>],
) -> String {
    let a = RefIdAllocator::new();
    let mut o = format!("<Obj RefId=\"{}\"><MS>", a.next());

    // ── ROOT: NoInput ───────────────────────────────────────────────
    write_value_with(&mut o, &PsValue::Bool(no_input), Some("NoInput"), &a);

    // ── ROOT: ApartmentState ────────────────────────────────────────
    write_value_with(
        &mut o,
        &ps_enum(
            "System.Management.Automation.Runspaces.ApartmentState",
            "UNKNOWN",
            2,
        ),
        Some("ApartmentState"),
        &a,
    );

    // ── ROOT: RemoteStreamOptions ───────────────────────────────────
    let (so_name, so_val) = if add_invocation_info {
        ("AddInvocationInfo", 15)
    } else {
        ("None", 0)
    };
    write_value_with(
        &mut o,
        &ps_enum(
            "System.Management.Automation.Runspaces.RemoteStreamOptions",
            so_name,
            so_val,
        ),
        Some("RemoteStreamOptions"),
        &a,
    );

    // ── ROOT: AddToHistory ──────────────────────────────────────────
    write_value_with(
        &mut o,
        &PsValue::Bool(add_to_history),
        Some("AddToHistory"),
        &a,
    );

    // ── ROOT: HostInfo ──────────────────────────────────────────────
    write_value_with(&mut o, &ps_host_info(host_info), Some("HostInfo"), &a);

    // ── ROOT: PowerShell sub-object ─────────────────────────────────
    open_obj(&mut o, Some("PowerShell"), &a);
    o.push_str("<MS>");
    write_value_with(&mut o, &PsValue::Bool(false), Some("IsNested"), &a);
    write_value_with(&mut o, &PsValue::Null, Some("ExtraCmds"), &a);

    // Cmds list with TN
    let cmds_tn = a.next();
    o.push_str(&format!(
        "<Obj RefId=\"{}\" N=\"Cmds\"><TN RefId=\"{cmds_tn}\"><T>System.Collections.Generic.List`1[[System.Management.Automation.PSObject, System.Management.Automation, Version=1.0.0.0, Culture=neutral, PublicKeyToken=31bf3856ad364e35]]</T><T>System.Object</T></TN><LST>",
        a.next()
    ));

    let prt = "System.Management.Automation.Runspaces.PipelineResultTypes";
    let mut first_prt_tn: Option<u32> = None;

    for c in commands {
        open_obj(&mut o, None, &a);
        o.push_str("<MS>");
        write_value_with(
            &mut o,
            &PsValue::String(c.name.to_string()),
            Some("Cmd"),
            &a,
        );
        write_value_with(&mut o, &PsValue::Bool(c.is_script), Some("IsScript"), &a);
        write_value_with(&mut o, &PsValue::Null, Some("UseLocalScope"), &a);

        // Merge fields — first one gets TN, rest get TNRef
        let (merge_my_name, merge_my_val) = if c.merge_errors_to_output {
            ("Error", 2)
        } else {
            ("None", 0)
        };
        let (merge_to_name, merge_to_val) = if c.merge_errors_to_output {
            ("Output", 1)
        } else {
            ("None", 0)
        };
        let merge_fields = [
            ("MergeMyResult", merge_my_name, merge_my_val),
            ("MergeToResult", merge_to_name, merge_to_val),
            ("MergePreviousResults", "None", 0i32),
        ];
        let tn_ref = if let Some(tn_ref) = first_prt_tn {
            for (name, label, val) in merge_fields {
                write_enum_with_tnref(&mut o, Some(name), tn_ref, label, val, &a);
            }
            tn_ref
        } else {
            let [(name, label, val), rest @ ..] = merge_fields;
            let tn_ref = write_enum_first_in_group(&mut o, Some(name), prt, label, val, &a);
            for (name, label, val) in rest {
                write_enum_with_tnref(&mut o, Some(name), tn_ref, label, val, &a);
            }
            tn_ref
        };
        first_prt_tn = Some(tn_ref);

        // Args (uses TNRef to cmds_tn)
        o.push_str(&format!(
            "<Obj RefId=\"{}\" N=\"Args\"><TNRef RefId=\"{cmds_tn}\"/><LST>",
            a.next()
        ));
        for arg in &c.args {
            open_obj(&mut o, None, &a);
            o.push_str("<MS>");
            match arg {
                PipelineArgSpec::Named { name, value } => {
                    write_value_with(&mut o, &PsValue::String((*name).to_string()), Some("N"), &a);
                    write_value_with(&mut o, value, Some("V"), &a);
                }
                PipelineArgSpec::Positional(value) => {
                    write_value_with(&mut o, &PsValue::Null, Some("N"), &a);
                    write_value_with(&mut o, value, Some("V"), &a);
                }
                PipelineArgSpec::Switch(name) => {
                    write_value_with(&mut o, &PsValue::String((*name).to_string()), Some("N"), &a);
                    write_value_with(&mut o, &PsValue::Bool(true), Some("V"), &a);
                }
            }
            o.push_str("</MS></Obj>");
        }
        o.push_str("</LST></Obj>"); // close Args

        // Remaining Merge fields (MergeError..MergeInformation)
        for name in [
            "MergeError",
            "MergeWarning",
            "MergeVerbose",
            "MergeDebug",
            "MergeInformation",
        ] {
            // CMRemote patch: servers since PowerShell 3 read the merge from this
            // field, and a None here cancels MergeMyResult/MergeToResult.
            let (label, value) = if name == "MergeError" && c.merge_errors_to_output {
                ("Output", 1)
            } else {
                ("None", 0)
            };
            write_enum_with_tnref(&mut o, Some(name), tn_ref, label, value, &a);
        }
        o.push_str("</MS></Obj>"); // close Cmd
    }

    o.push_str("</LST></Obj>"); // close Cmds
    write_value_with(&mut o, &PsValue::Null, Some("History"), &a);
    write_value_with(
        &mut o,
        &PsValue::Bool(false),
        Some("RedirectShellErrorOutputPipe"),
        &a,
    );
    o.push_str("</MS></Obj>"); // close PowerShell

    // ROOT: IsNested (at root level too)
    write_value_with(&mut o, &PsValue::Bool(false), Some("IsNested"), &a);
    o.push_str("</MS></Obj>"); // close root
    o
}

/// Decode base64 the way .NET's `Convert.FromBase64String` does, which is
/// what PowerShell reads and writes.
///
/// The only characters skipped are space, tab, CR and LF. What remains must
/// be a multiple of four characters of the standard alphabet, with at most
/// two `=` and only at the end. The bits left over in a padded final group
/// are not checked (`Zh==` is accepted, as in .NET). Anything else, text
/// after the padding included, is `None`: a payload that PowerShell would
/// refuse is not silently truncated.
pub(crate) fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let mut symbols: Vec<u8> = Vec::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b' ' | b'\t' | b'\r' | b'\n' => {}
            _ => symbols.push(b),
        }
    }
    if symbols.len() % 4 != 0 {
        return None;
    }
    let padding = symbols.iter().rev().take_while(|&&b| b == b'=').count();
    if padding > 2 {
        return None;
    }
    let mut out = Vec::with_capacity((symbols.len() / 4).saturating_mul(3));
    // `padding` counts trailing elements of `symbols`, so this never clamps.
    symbols.truncate(symbols.len().saturating_sub(padding));
    let mut buf = 0u32;
    let mut bits = 0u32;
    for &b in &symbols {
        // The `wrapping_*` calls sit behind range arms: `b` is at least the
        // subtracted bound and the sum stays below 64, so they never wrap.
        let v = match b {
            b'A'..=b'Z' => b.wrapping_sub(b'A'),
            b'a'..=b'z' => b.wrapping_sub(b'a').wrapping_add(26),
            b'0'..=b'9' => b.wrapping_sub(b'0').wrapping_add(52),
            b'+' => 62,
            b'/' => 63,
            // Includes a `=` that is not part of the final padding.
            _ => return None,
        };
        buf = (buf << 6) | u32::from(v);
        // `bits` stays below 14: at most 6 are added to a value under 8.
        bits = bits.saturating_add(6);
        if let Some(left) = bits.checked_sub(8) {
            bits = left;
            // Low byte of the accumulator (the mask of the former `as u8`).
            let [byte, ..] = (buf >> bits).to_le_bytes();
            out.push(byte);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    // Regression (found by the `clixml_encode_decode` fuzz target): a
    // container stored under the synthetic `_value` property used to be
    // written as `<Obj><Obj><LST/></Obj></Obj>`. The decoder skips the
    // inner `<Obj>` as an unknown element, so the list was silently lost
    // on the way back.
    #[test]
    fn value_property_container_is_written_bare() {
        use super::super::{PsObject, PsValue, parse_clixml, to_clixml};

        let mut obj = PsObject::new();
        obj.properties.insert(
            "_value".into(),
            PsValue::List(vec![PsValue::U8(0), PsValue::String("x".into())]),
        );
        let value = PsValue::Object(obj);

        let xml = to_clixml(&value);
        assert_eq!(xml, r#"<Obj RefId="0"><LST><By>0</By><S>x</S></LST></Obj>"#);

        let decoded = parse_clixml(&xml).expect("decodes");
        assert_eq!(decoded.len(), 1);
        assert_eq!(
            decoded[0], value,
            "container under `_value` did not round-trip"
        );
    }

    /// Regression (found by the `clixml_encode_decode` fuzz target): a
    /// string that already reads like a PowerShell escape used to be
    /// decoded as one, so `"9+_x001F_"` came back as `"9+\u{1f}"`.
    #[test]
    fn literal_pwsh_escape_sequences_survive() {
        use super::super::{PsValue, parse_clixml, to_clixml};

        for text in ["9+_x001F_", "_x005F_", "a_x0041_b", "_x", "_", "__x0041__"] {
            let value = PsValue::String(text.to_string());
            let xml = to_clixml(&value);
            let decoded = parse_clixml(&xml).expect("decodes");
            assert_eq!(decoded[0], value, "{text:?} was mangled via {xml}");

            // And it must be stable, not merely correct once.
            let again = parse_clixml(&to_clixml(&decoded[0])).expect("decodes");
            assert_eq!(again[0], value, "{text:?} drifted on the second hop");
        }
    }

    /// Regression (found by the `clixml_roundtrip` fuzz target): whether a
    /// literal `_` opens a `_xHHHH_` sequence was decided on the encoder's
    /// *input*, but the decoder reads its *output*. When the character
    /// after `_xHHHH` is escaped itself, its own escape opens with `_` and
    /// closes a false sequence: the property name `"__xbaa3\r\r_"` came
    /// back as `"_\u{baa3}x000D_\r_"`.
    #[test]
    fn underscore_x_before_an_escaped_char_survives() {
        use super::super::{PsObject, PsValue, parse_clixml, to_clixml};

        let values = [
            // The crash, as a property name (CR is escaped in attributes).
            PsValue::Object(PsObject::new().with("__xbaa3\r\r_", PsValue::Null)),
            PsValue::Object(PsObject::new().with("_x0041\r", PsValue::Null)),
            // Element text: a control character, or a `_`, right after.
            PsValue::String("_x0041\u{1}".into()),
            PsValue::String("_x0041__".into()),
            // `u32::from_str_radix` accepts a leading `+`.
            PsValue::String("_x+041_".into()),
        ];
        let mut failures = Vec::new();
        for value in values {
            let xml = to_clixml(&value);
            let decoded = parse_clixml(&xml).expect("decodes");
            if decoded[0] != value {
                failures.push(format!("{value:?} came back as {:?} via {xml}", decoded[0]));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));

        // PowerShell reads CLIXML with `XmlConvert.DecodeName`, which also
        // accepts `_X`: a literal `_X0041_` must not reach it unescaped.
        let xml = to_clixml(&PsValue::String("_X0041_".into()));
        assert!(xml.contains("_x005F_X0041_"), "`_X` left unescaped: {xml}");
    }

    /// XML attribute-value normalisation turns a literal tab, CR or LF
    /// into a space, so those have to leave as `_xHHHH_` escapes when
    /// they sit inside `N="…"` — but tab and LF stay literal in element
    /// text (CR does not: see `carriage_return_in_text_is_escaped`).
    #[test]
    fn attribute_names_escape_whitespace_but_text_does_not() {
        use super::super::{PsObject, PsValue, parse_clixml, to_clixml};

        let value =
            PsValue::Object(PsObject::new().with("a\tb\nc", PsValue::String("x\ty\nz".into())));
        let xml = to_clixml(&value);
        assert!(xml.contains("_x0009_"), "tab not escaped in name: {xml}");
        assert!(xml.contains("x\ty\nz"), "text was escaped: {xml}");

        let decoded = parse_clixml(&xml).expect("decodes");
        assert_eq!(decoded[0], value);
    }

    /// Issue #17: PowerShell reads CLIXML with an `XmlReader`, which
    /// applies XML end-of-line normalisation to element text (CRLF and a
    /// lone CR both become LF), so a literal CR sent as `"a\r\nb"` arrived
    /// as `"a\nb"`. CR leaves as `_x000D_`; tab and LF stay literal.
    #[test]
    fn carriage_return_in_text_is_escaped() {
        use super::super::{PsValue, parse_clixml, to_clixml};

        assert_eq!(escape("a\r\n\tb"), "a_x000D_\n\tb");
        assert_eq!(escape_attr("a\r\n\tb"), "a_x000D__x000A__x0009_b");
        for (text, xml) in [
            ("a\rb", "<S>a_x000D_b</S>"),
            ("a\r\nb", "<S>a_x000D_\nb</S>"),
            ("\r", "<S>_x000D_</S>"),
            ("\t\n", "<S>\t\n</S>"),
        ] {
            assert_eq!(to_clixml(&PsValue::String(text.into())), xml, "{text:?}");
        }

        // Exact round trip, `_x` neighbours included (the PR #15 invariant).
        let mut failures = Vec::new();
        for text in [
            "a\rb",
            "a\r\nb",
            "\r",
            "\r\r\n\n\r",
            "line 1\r\nline 2\r\n",
            "_x\r",
            "_\r",
            "\r_x",
            "_x000D_",
            "_x000D_\r",
            "\r_x000D_",
            "_x0041\r",
            "__x000d\r_",
        ] {
            let value = PsValue::String(text.into());
            let xml = to_clixml(&value);
            if xml.contains('\r') {
                failures.push(format!("{text:?}: literal CR in {xml:?}"));
            }
            let decoded = parse_clixml(&xml).expect("decodes");
            if decoded[0] != value {
                failures.push(format!(
                    "{text:?} came back as {:?} via {xml:?}",
                    decoded[0]
                ));
            }
        }
        assert!(failures.is_empty(), "{}", failures.join("\n"));
    }

    /// Whitespace-only strings: tab, LF and space stay literal (XML keeps
    /// them in text), CR is escaped, and each comes back exactly.
    #[test]
    fn whitespace_only_strings_round_trip() {
        use super::super::{PsValue, parse_clixml, to_clixml};

        for (text, xml) in [
            ("\n", "<S>\n</S>"),
            ("\t\n", "<S>\t\n</S>"),
            ("  ", "<S>  </S>"),
            ("\r\n", "<S>_x000D_\n</S>"),
            (" \r ", "<S> _x000D_ </S>"),
        ] {
            let value = PsValue::String(text.into());
            assert_eq!(to_clixml(&value), xml, "{text:?}");
            assert_eq!(parse_clixml(xml).expect("decodes"), vec![value], "{text:?}");
        }
    }

    /// Every writer of element text goes through `escape`, so none of them
    /// leaves a CR for PowerShell's reader to turn into LF.
    #[test]
    fn no_text_writer_leaves_a_carriage_return() {
        use super::super::{PsObject, PsValue, to_clixml};

        let cr = "a\r\nb".to_string();
        let mut obj = PsObject::new()
            .with("S", PsValue::String(cr.clone()))
            .with("D", PsValue::Decimal(cr.clone()))
            .with("DT", PsValue::DateTime(cr.clone()))
            .with("TS", PsValue::Duration(cr.clone()))
            .with("Version", PsValue::Version(cr.clone()))
            .with("URI", PsValue::Uri(cr.clone()))
            .with("XD", PsValue::Xml(cr.clone()))
            .with("SBK", PsValue::ScriptBlock(cr.clone()))
            .with("SS", PsValue::SecureString(cr.clone()))
            .with_type_names([cr.clone()]);
        obj.to_string = Some(cr.clone());
        let xml = to_clixml(&PsValue::Object(obj));
        assert!(!xml.contains('\r'), "literal CR in {xml:?}");
        // One escape per value: 9 properties, the type name, the ToString.
        assert_eq!(xml.matches("a_x000D_\nb").count(), 11, "{xml:?}");

        let cmd = PsValue::String(cr.clone());
        let pipeline = build_create_pipeline_xml(
            true,
            false,
            false,
            &crate::host::HostInfo::null(),
            &[PipelineCommandSpec {
                name: &cr,
                is_script: true,
                merge_errors_to_output: false,
                args: vec![
                    PipelineArgSpec::Named {
                        name: "Path",
                        value: &cmd,
                    },
                    PipelineArgSpec::Positional(&cmd),
                ],
            }],
        );
        assert!(!pipeline.contains('\r'), "literal CR in {pipeline:?}");
    }

    #[test]
    fn value_property_dict_is_written_bare() {
        use super::super::{PsObject, PsValue, parse_clixml, to_clixml};

        let mut obj = PsObject::new();
        obj.properties.insert(
            "_value".into(),
            PsValue::Dict(vec![(PsValue::String("k".into()), PsValue::I32(7))]),
        );
        let value = PsValue::Object(obj);

        let xml = to_clixml(&value);
        let decoded = parse_clixml(&xml).expect("decodes");
        assert_eq!(decoded[0], value, "dict under `_value` did not round-trip");
    }

    use super::*;
    use uuid::Uuid;

    #[test]
    fn primitives() {
        assert_eq!(to_clixml(&PsValue::Null), "<Nil/>");
        assert_eq!(to_clixml(&PsValue::Bool(true)), "<B>true</B>");
        assert_eq!(to_clixml(&PsValue::Bool(false)), "<B>false</B>");
        assert_eq!(to_clixml(&PsValue::I32(-7)), "<I32>-7</I32>");
        assert_eq!(to_clixml(&PsValue::I64(42)), "<I64>42</I64>");
        assert_eq!(to_clixml(&PsValue::Double(1.5)), "<Db>1.5</Db>");
        assert_eq!(to_clixml(&PsValue::F32(0.5)), "<Sg>0.5</Sg>");
        assert_eq!(to_clixml(&PsValue::I8(-1)), "<SB>-1</SB>");
        assert_eq!(to_clixml(&PsValue::U8(255)), "<By>255</By>");
        assert_eq!(to_clixml(&PsValue::I16(-1)), "<I16>-1</I16>");
        assert_eq!(to_clixml(&PsValue::U16(65_535)), "<U16>65535</U16>");
        assert_eq!(to_clixml(&PsValue::U32(1)), "<U32>1</U32>");
        assert_eq!(to_clixml(&PsValue::U64(1)), "<U64>1</U64>");
        assert_eq!(to_clixml(&PsValue::Char('A')), "<C>65</C>");
        assert_eq!(to_clixml(&PsValue::Char('\u{FFFF}')), "<C>65535</C>");
        assert_eq!(to_clixml(&PsValue::Decimal("1.5".into())), "<D>1.5</D>");
    }

    #[test]
    fn string_like_variants() {
        assert_eq!(
            to_clixml(&PsValue::DateTime("2024-01-01T00:00:00".into())),
            "<DT>2024-01-01T00:00:00</DT>"
        );
        assert_eq!(
            to_clixml(&PsValue::Duration("00:00:05".into())),
            "<TS>00:00:05</TS>"
        );
        assert_eq!(
            to_clixml(&PsValue::Version("5.1.0.0".into())),
            "<Version>5.1.0.0</Version>"
        );
        assert_eq!(
            to_clixml(&PsValue::Uri("http://x".into())),
            "<URI>http://x</URI>"
        );
        assert_eq!(
            to_clixml(&PsValue::Xml("<a/>".into())),
            "<XD>&lt;a/&gt;</XD>"
        );
        // #19: PowerShell's tag is `SBK`; it rejects `SCT` as an invalid
        // element and fails the whole message.
        assert_eq!(
            to_clixml(&PsValue::ScriptBlock("Get-Date".into())),
            "<SBK>Get-Date</SBK>"
        );
        assert_eq!(to_clixml(&PsValue::SecureString("x".into())), "<SS>x</SS>");
    }

    #[test]
    fn guid_encoding() {
        let g = Uuid::parse_str("11112222-3333-4444-5555-666677778888").unwrap();
        assert_eq!(
            to_clixml(&PsValue::Guid(g)),
            "<G>11112222-3333-4444-5555-666677778888</G>"
        );
    }

    #[test]
    fn byte_array_roundtrip() {
        let bytes = vec![0u8, 1, 2, 3, 4, 5];
        let b64 = base64_encode(&bytes);
        assert_eq!(b64, "AAECAwQF");
        assert_eq!(base64_decode(&b64).unwrap(), bytes);
        assert_eq!(
            to_clixml(&PsValue::Bytes(bytes.clone())),
            format!("<BA>{b64}</BA>")
        );
    }

    /// What .NET's `Convert.FromBase64String` accepts and rejects (#26): the
    /// old decoder cut the text at the first `=`, accepted a missing
    /// padding or a stray character after it, and skipped any Unicode
    /// whitespace.
    #[test]
    fn base64_decode_matches_dotnet() {
        let ok: &[(&str, &[u8])] = &[
            ("", b""),
            ("   \t\r\n", b""),
            ("Zg==", b"f"),
            ("Zm8=", b"fo"),
            ("Zm9v", b"foo"),
            // SP, TAB, CR, LF are skipped anywhere, padding included.
            ("Zm9v\r\nYmFy\r\n", b"foobar"),
            (" Z\tg = = ", b"f"),
            // Leftover bits of the last group are not checked, as in .NET.
            ("Zh==", b"f"),
            ("Zm9=", b"fo"),
            ("+/+/", &[0xFB, 0xFF, 0xBF]),
        ];
        for (text, bytes) in ok {
            assert_eq!(base64_decode(text).as_deref(), Some(*bytes), "{text:?}");
        }
        for text in [
            "AA==!!junk",   // text after the padding
            "Zg==Zm9v",     // a second group after the padding
            "A",            // not a multiple of four
            "AAAAA",        // idem
            "Zg",           // padding missing
            "Zg=",          // padding incomplete
            "Z===",         // three `=`
            "====",         // only padding
            "AA=A",         // `=` in the middle
            "=AAA",         // `=` first
            "Zm9v!AAA",     // invalid character
            "Zm9v-_AA",     // URL-safe alphabet
            "Zm9v\u{a0}",   // non-breaking space is not whitespace to .NET
            "Zm9v\u{2003}", // nor is an em space
            "Zm9v\u{b}",    // nor a vertical tab
            "Zm9\u{e9}",    // non-ASCII
        ] {
            assert!(base64_decode(text).is_none(), "{text:?} was accepted");
        }
    }

    // The id counter used to overflow (panic in debug) past `u32::MAX`.
    #[test]
    fn ref_id_allocator_saturates_instead_of_overflowing() {
        let a = RefIdAllocator::starting_at(u32::MAX - 1);
        assert_eq!(a.next(), u32::MAX - 1);
        assert_eq!(a.next(), u32::MAX);
        assert_eq!(a.next(), u32::MAX);
    }

    #[test]
    fn base64_roundtrips_every_remainder_length() {
        for len in 0..=9u8 {
            let data: Vec<u8> = (0..len)
                .map(|i| i.wrapping_mul(37).wrapping_add(200))
                .collect();
            assert_eq!(base64_decode(&base64_encode(&data)), Some(data));
        }
    }

    #[test]
    fn base64_edge_cases() {
        assert_eq!(base64_encode(b""), "");
        assert_eq!(base64_encode(b"f"), "Zg==");
        assert_eq!(base64_encode(b"fo"), "Zm8=");
        assert_eq!(base64_encode(b"foo"), "Zm9v");
        assert_eq!(base64_encode(b"foobar"), "Zm9vYmFy");
        assert_eq!(base64_decode("Zg==").unwrap(), b"f");
        assert_eq!(base64_decode("Zm8=").unwrap(), b"fo");
        assert_eq!(base64_decode("Zm9v").unwrap(), b"foo");
        assert_eq!(base64_decode("  Zm\n9v ").unwrap(), b"foo");
        assert!(base64_decode("!!!").is_none());
    }

    #[test]
    fn double_special_values() {
        assert_eq!(to_clixml(&PsValue::Double(f64::NAN)), "<Db>NaN</Db>");
        assert_eq!(to_clixml(&PsValue::Double(f64::INFINITY)), "<Db>INF</Db>");
        assert_eq!(
            to_clixml(&PsValue::Double(f64::NEG_INFINITY)),
            "<Db>-INF</Db>"
        );
        assert_eq!(to_clixml(&PsValue::F32(f32::NAN)), "<Sg>NaN</Sg>");
        assert_eq!(to_clixml(&PsValue::F32(f32::INFINITY)), "<Sg>INF</Sg>");
        assert_eq!(to_clixml(&PsValue::F32(f32::NEG_INFINITY)), "<Sg>-INF</Sg>");
    }

    #[test]
    fn string_escaping() {
        let xml = to_clixml(&PsValue::String("<hi & \"world\" 'x'\u{0001}".into()));
        assert!(xml.contains("&lt;"));
        assert!(xml.contains("&amp;"));
        assert!(xml.contains("&quot;"));
        assert!(xml.contains("&apos;"));
        assert!(xml.contains("_x0001_"));
    }

    #[test]
    fn underscore_is_escaped_only_before_x() {
        // Only `_x` / `_X` could open an escape; any other `_` stays as is,
        // as PowerShell writes it.
        assert_eq!(escape("snake_case_name_"), "snake_case_name_");
        assert_eq!(escape_attr("a_b"), "a_b");
        assert_eq!(escape("_x"), "_x005F_x");
        assert_eq!(escape("a_Xb"), "a_x005F_Xb");
    }

    #[test]
    fn space_is_not_escaped() {
        let xml = to_clixml(&PsValue::String("a b".into()));
        assert!(!xml.contains("_x0020_"));
        assert!(xml.contains("a b"));
    }

    #[test]
    fn list_encoding() {
        let v = PsValue::List(vec![PsValue::I32(1), PsValue::String("a".into())]);
        let xml = to_clixml(&v);
        assert!(xml.contains("<LST>"));
        assert!(xml.contains("<I32>1</I32>"));
        assert!(xml.contains("<S>a</S>"));
    }

    #[test]
    fn dict_encoding() {
        let v = PsValue::Dict(vec![(PsValue::String("k".into()), PsValue::I32(9))]);
        let xml = to_clixml(&v);
        assert!(xml.contains("<DCT>"));
        assert!(xml.contains("<En>"));
        assert!(xml.contains("N=\"Key\""));
        assert!(xml.contains("N=\"Value\""));
    }

    #[test]
    fn object_encoding_with_typenames_and_tostring() {
        let obj = PsObject::new()
            .with("Name", PsValue::String("Alice".into()))
            .with("Id", PsValue::I32(7))
            .with_type_names(["System.Diagnostics.Process"]);
        let mut obj = obj;
        obj.to_string = Some("alice".into());
        let xml = to_clixml(&PsValue::Object(obj));
        assert!(xml.contains("<TN RefId=\"1\">"));
        assert!(xml.contains("<T>System.Diagnostics.Process</T>"));
        assert!(xml.contains("<ToString>alice</ToString>"));
        assert!(xml.contains("<MS>"));
        assert!(xml.contains("<S N=\"Name\">Alice</S>"));
        assert!(xml.contains("<I32 N=\"Id\">7</I32>"));
    }

    #[test]
    fn nil_with_name() {
        let xml = to_clixml(&PsValue::Object(
            PsObject::new().with("Maybe", PsValue::Null),
        ));
        assert!(xml.contains("<Nil N=\"Maybe\"/>"));
    }

    #[test]
    fn refid_allocator() {
        let a = RefIdAllocator::new();
        assert_eq!(a.next(), 0);
        assert_eq!(a.next(), 1);
        assert_eq!(a.next(), 2);
        let b = RefIdAllocator::starting_at(42);
        assert_eq!(b.next(), 42);
        assert_eq!(b.next(), 43);
        let _ = RefIdAllocator::default();
    }

    #[test]
    fn pipeline_xml_single_script_has_one_tn_and_seven_tnref_for_prt() {
        let xml = build_create_pipeline_xml(
            true,
            false,
            true,
            &crate::host::HostInfo::null(),
            &[PipelineCommandSpec {
                name: "1+1",
                is_script: true,
                merge_errors_to_output: false,
                args: vec![],
            }],
        );
        // Exactly one <TN> for PipelineResultTypes
        let prt = "System.Management.Automation.Runspaces.PipelineResultTypes";
        assert_eq!(
            xml.matches(prt).count(),
            1,
            "PRT type string should appear once (in <TN>)"
        );
        // The first merge field uses <TN>, remaining 7 use <TNRef>
        assert_eq!(
            xml.matches("<TNRef").count(),
            8, // 2 MergeToResult+MergePreviousResults + 5 MergeError..MergeInformation + 1 Args
            "expected 8 TNRef total (7 for PRT enums + 1 for Args list)"
        );
    }

    #[test]
    fn pipeline_xml_args_uses_tnref_to_cmds_list() {
        let xml = build_create_pipeline_xml(
            true,
            false,
            false,
            &crate::host::HostInfo::null(),
            &[PipelineCommandSpec {
                name: "Get-Process",
                is_script: false,
                merge_errors_to_output: false,
                args: vec![PipelineArgSpec::Named {
                    name: "Name",
                    value: &PsValue::String("svchost".into()),
                }],
            }],
        );
        assert!(xml.contains("N=\"Args\""), "Args field must be present");
        // Args Obj should use <TNRef>, not <TN>
        let args_pos = xml.find("N=\"Args\"").unwrap();
        let after_args = &xml[args_pos..];
        assert!(
            after_args.starts_with("N=\"Args\"><TNRef"),
            "Args should use TNRef to reference the Cmds list TN"
        );
    }

    #[test]
    fn pipeline_xml_two_commands_share_prt_tnref() {
        let xml = build_create_pipeline_xml(
            true,
            false,
            true,
            &crate::host::HostInfo::null(),
            &[
                PipelineCommandSpec {
                    name: "Get-Process",
                    is_script: false,
                    merge_errors_to_output: false,
                    args: vec![],
                },
                PipelineCommandSpec {
                    name: "Select-Object",
                    is_script: false,
                    merge_errors_to_output: false,
                    args: vec![PipelineArgSpec::Named {
                        name: "First",
                        value: &PsValue::I32(5),
                    }],
                },
            ],
        );
        let prt = "System.Management.Automation.Runspaces.PipelineResultTypes";
        // Still only one TN definition for PRT across both commands
        assert_eq!(xml.matches(prt).count(), 1);
        // 2 commands × 8 merge fields each = 16, minus the first = 15 TNRef for PRT
        // Plus 2 TNRef for Args = 17 total
        assert_eq!(xml.matches("<TNRef").count(), 17);
    }

    #[test]
    fn pipeline_xml_switch_emits_bool_true() {
        let xml = build_create_pipeline_xml(
            true,
            false,
            false,
            &crate::host::HostInfo::null(),
            &[PipelineCommandSpec {
                name: "Get-Process",
                is_script: false,
                merge_errors_to_output: false,
                args: vec![PipelineArgSpec::Switch("FileVersionInfo")],
            }],
        );
        assert!(xml.contains("<S N=\"N\">FileVersionInfo</S>"));
        assert!(xml.contains("<B N=\"V\">true</B>"));
    }

    /// PowerShell reads `<C>` with `ToUInt16`: `<C>128512</C>` makes it reject
    /// the whole message, so a character outside the BMP is sent as U+FFFD.
    #[test]
    fn char_outside_the_bmp_is_written_as_a_replacement() {
        assert_eq!(to_clixml(&PsValue::Char('\u{1F600}')), "<C>65533</C>");
        assert_eq!(to_clixml(&PsValue::Char('\u{10000}')), "<C>65533</C>");
        assert_eq!(to_clixml(&PsValue::Char('\u{10FFFF}')), "<C>65533</C>");
    }

    #[test]
    fn pipeline_xml_positional_has_nil_name() {
        let xml = build_create_pipeline_xml(
            true,
            false,
            false,
            &crate::host::HostInfo::null(),
            &[PipelineCommandSpec {
                name: "Get-Process",
                is_script: false,
                merge_errors_to_output: false,
                args: vec![PipelineArgSpec::Positional(&PsValue::String(
                    "svchost".into(),
                ))],
            }],
        );
        assert!(xml.contains("<Nil N=\"N\"/>"));
        assert!(xml.contains("<S N=\"V\">svchost</S>"));
    }

    #[test]
    fn ps_host_info_null_matches_default_null_host() {
        let null_val = ps_host_info_null();
        assert_eq!(null_val, ps_host_info(&crate::host::HostInfo::null()));
        let xml = to_clixml(&null_val);
        assert!(xml.contains("<B N=\"_isHostNull\">true</B>"));
        assert!(xml.contains("<B N=\"_isHostUINull\">true</B>"));
        assert!(xml.contains("<B N=\"_isHostRawUINull\">true</B>"));
        assert!(xml.contains("<B N=\"_useRunspaceHost\">true</B>"));
        assert!(!xml.contains("_hostDefaultData"));
    }

    #[test]
    fn ps_host_info_interactive_encodes_ms_psrp_2_2_3_14_shape() {
        use super::super::parse_clixml;
        use crate::host::{ConsoleColor, Coordinates, HostDefaultData, HostInfo, Size};

        let info = HostInfo::with_default_data(HostDefaultData {
            foreground_color: ConsoleColor::White,
            background_color: ConsoleColor::DarkBlue,
            cursor_position: Coordinates::new(3, 4),
            window_position: Coordinates::new(1, 2),
            cursor_size: 50,
            buffer_size: Size::new(100, 2000),
            window_size: Size::new(100, 40),
            max_window_size: Size::new(100, 60),
            max_physical_window_size: Size::new(160, 80),
            window_title: "psrp-rs".into(),
        });
        let val = ps_host_info(&info);
        let xml = to_clixml(&val);

        assert!(xml.contains("<B N=\"_isHostNull\">false</B>"), "{xml}");
        assert!(xml.contains("<B N=\"_isHostUINull\">false</B>"), "{xml}");
        assert!(xml.contains("<B N=\"_isHostRawUINull\">false</B>"), "{xml}");
        assert!(xml.contains("<B N=\"_useRunspaceHost\">false</B>"), "{xml}");
        assert!(xml.contains("N=\"_hostDefaultData\""), "{xml}");
        assert!(xml.contains("<T>System.Collections.Hashtable</T>"), "{xml}");
        assert!(xml.contains("<S N=\"T\">System.ConsoleColor</S>"), "{xml}");
        assert!(
            xml.contains("<S N=\"T\">System.Management.Automation.Host.Coordinates</S>"),
            "{xml}"
        );
        assert!(
            xml.contains("<S N=\"T\">System.Management.Automation.Host.Size</S>"),
            "{xml}"
        );
        assert!(xml.contains("<S N=\"T\">System.Int32</S>"), "{xml}");
        assert!(xml.contains("<S N=\"T\">System.String</S>"), "{xml}");
        assert!(xml.contains("<S N=\"V\">psrp-rs</S>"), "{xml}");

        // Must round-trip cleanly through our own CLIXML decoder with all 10 keys.
        let decoded = parse_clixml(&xml).expect("decodes");
        assert_eq!(decoded.len(), 1);
        let root = decoded[0].properties().expect("root object");
        assert_eq!(root.get("_isHostNull"), Some(&PsValue::Bool(false)));
        let default_data = root
            .get("_hostDefaultData")
            .and_then(PsValue::properties)
            .expect("_hostDefaultData");
        let data_obj = default_data
            .get("data")
            .and_then(PsValue::properties)
            .expect("data hashtable");
        let Some(PsValue::Dict(entries)) = data_obj.get("_value") else {
            panic!("expected Dict under data._value, got {data_obj:?}");
        };
        assert_eq!(entries.len(), 10);
        for (idx, (k, v)) in entries.iter().enumerate() {
            assert_eq!(k.as_i32(), Some(idx as i32));
            let entry = v.properties().expect("T/V wrapper");
            assert!(entry.get("T").and_then(PsValue::as_str).is_some());
            assert!(entry.get("V").is_some());
        }
    }

    #[test]
    fn pipeline_xml_with_interactive_host_emits_host_default_data() {
        let info = crate::host::HostInfo::interactive();
        let xml = build_create_pipeline_xml(
            true,
            false,
            true,
            &info,
            &[PipelineCommandSpec {
                name: "Write-Host 'hi'",
                is_script: true,
                merge_errors_to_output: false,
                args: vec![],
            }],
        );
        assert!(xml.contains("<B N=\"_isHostNull\">false</B>"), "{xml}");
        assert!(xml.contains("N=\"_hostDefaultData\""), "{xml}");
    }
}
