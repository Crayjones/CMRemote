//! CLIXML (MS-PSRP §2.2.5) — types and (de)serialization.
//!
//! This module owns every CLIXML value that `psrp-rs` can emit or parse.
//! Scope:
//!
//! * Full primitive set from MS-PSRP §2.2.5.1 — `<S>`, `<C>`, `<B>`,
//!   `<DT>`, `<TS>`, `<By>`/`<SB>`, `<U16>`/`<I16>`, `<U32>`/`<I32>`,
//!   `<U64>`/`<I64>`, `<Sg>`/`<Db>`, `<D>`, `<BA>`, `<G>`, `<URI>`,
//!   `<Version>`, `<XD>`, `<SBK>`, `<SS>`, `<Nil/>`.
//! * Complex types — `<Obj>` with member sets (`<MS>` / `<Props>`),
//!   `<LST>` / `<IE>` / `<QUE>` / `<STK>`, `<DCT>`.
//! * Reference resolution — `<Ref>` and `<TNRef>` look up previously
//!   seen ids in the current `parse_clixml` call. For shared object identity
//!   and cyclic `<Ref>` round-tripping, see the opt-in [`ClixmlGraph`] API
//!   ([`parse_clixml_graph`], [`to_clixml_graph`]).
//!
//! Unknown or unsupported XML is skipped on decode rather than failing.

pub(crate) mod decode;
pub(crate) mod encode;

/// Shared `Debug`, `Display`, scalar/container accessors, and `From<T>`
/// implementations common to both [`PsValue`] and [`GraphValue`].
macro_rules! impl_clixml_value_common {
    (
        $ty:ident,
        debug_extra: |$df:ident, $dtuple:ident| $debug_pat:pat => $debug_expr:expr,
        display_extra: |$f:ident| $display_pat:pat => $display_expr:expr $(,)?
    ) => {
        impl std::fmt::Debug for $ty {
            /// What `#[derive(Debug)]` would print, `{:#?}` included, with the
            /// content of a `SecureString` left out: it is a secret in clear when a
            /// [`PsHost`](crate::PsHost) returned it, and values get printed (an
            /// `assert_eq!`, a `tracing` field, an error message built from an
            /// unexpected value).
            fn fmt(&self, $df: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                fn $dtuple(
                    f: &mut std::fmt::Formatter<'_>,
                    name: &str,
                    field: &dyn std::fmt::Debug,
                ) -> std::fmt::Result {
                    f.debug_tuple(name).field(field).finish()
                }
                match self {
                    Self::Null => $df.write_str("Null"),
                    Self::Bool(v) => $dtuple($df, "Bool", v),
                    Self::I8(v) => $dtuple($df, "I8", v),
                    Self::U8(v) => $dtuple($df, "U8", v),
                    Self::I16(v) => $dtuple($df, "I16", v),
                    Self::U16(v) => $dtuple($df, "U16", v),
                    Self::I32(v) => $dtuple($df, "I32", v),
                    Self::U32(v) => $dtuple($df, "U32", v),
                    Self::I64(v) => $dtuple($df, "I64", v),
                    Self::U64(v) => $dtuple($df, "U64", v),
                    Self::F32(v) => $dtuple($df, "F32", v),
                    Self::Double(v) => $dtuple($df, "Double", v),
                    Self::Decimal(v) => $dtuple($df, "Decimal", v),
                    Self::Char(v) => $dtuple($df, "Char", v),
                    Self::String(v) => $dtuple($df, "String", v),
                    Self::Bytes(v) => $dtuple($df, "Bytes", v),
                    Self::DateTime(v) => $dtuple($df, "DateTime", v),
                    Self::Duration(v) => $dtuple($df, "Duration", v),
                    Self::Guid(v) => $dtuple($df, "Guid", v),
                    Self::Version(v) => $dtuple($df, "Version", v),
                    Self::Uri(v) => $dtuple($df, "Uri", v),
                    Self::Xml(v) => $dtuple($df, "Xml", v),
                    Self::ScriptBlock(v) => $dtuple($df, "ScriptBlock", v),
                    Self::SecureString(_) => {
                        $dtuple($df, "SecureString", &format_args!("<redacted>"))
                    }
                    Self::List(v) => $dtuple($df, "List", v),
                    Self::Dict(v) => $dtuple($df, "Dict", v),
                    $debug_pat => $debug_expr,
                }
            }
        }

        impl std::fmt::Display for $ty {
            /// Human-readable formatting of a PowerShell value.
            ///
            /// `SecureString` is always rendered as `<SecureString>` so secrets
            /// are never printed accidentally.
            fn fmt(&self, $f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                match self {
                    Self::Null => $f.write_str("null"),
                    Self::Bool(v) => write!($f, "{v}"),
                    Self::I8(v) => write!($f, "{v}"),
                    Self::U8(v) => write!($f, "{v}"),
                    Self::I16(v) => write!($f, "{v}"),
                    Self::U16(v) => write!($f, "{v}"),
                    Self::I32(v) => write!($f, "{v}"),
                    Self::U32(v) => write!($f, "{v}"),
                    Self::I64(v) => write!($f, "{v}"),
                    Self::U64(v) => write!($f, "{v}"),
                    Self::F32(v) => write!($f, "{v}"),
                    Self::Double(v) => write!($f, "{v}"),
                    Self::Char(c) => write!($f, "{c}"),
                    Self::String(s)
                    | Self::Decimal(s)
                    | Self::DateTime(s)
                    | Self::Duration(s)
                    | Self::Version(s)
                    | Self::Uri(s)
                    | Self::Xml(s)
                    | Self::ScriptBlock(s) => $f.write_str(s),
                    Self::Bytes(b) => write!($f, "<{} bytes>", b.len()),
                    Self::Guid(g) => write!($f, "{g}"),
                    Self::SecureString(_) => $f.write_str("<SecureString>"),
                    Self::List(items) => {
                        $f.write_str("[")?;
                        for (idx, item) in items.iter().enumerate() {
                            if idx > 0 {
                                $f.write_str(", ")?;
                            }
                            write!($f, "{item}")?;
                        }
                        $f.write_str("]")
                    }
                    Self::Dict(entries) => {
                        $f.write_str("{")?;
                        for (idx, (k, v)) in entries.iter().enumerate() {
                            if idx > 0 {
                                $f.write_str(", ")?;
                            }
                            write!($f, "{k}: {v}")?;
                        }
                        $f.write_str("}")
                    }
                    $display_pat => $display_expr,
                }
            }
        }

        impl $ty {
            /// True when this value is `Null`.
            #[must_use]
            pub fn is_null(&self) -> bool {
                matches!(self, Self::Null)
            }

            /// Get a string if this value is one of the string-like variants
            /// (`String`, `Version`, `Uri`, `Xml`, `ScriptBlock`, `Decimal`,
            /// `DateTime`, `Duration`, `SecureString`).
            #[must_use]
            pub fn as_str(&self) -> Option<&str> {
                match self {
                    Self::String(s)
                    | Self::Version(s)
                    | Self::Uri(s)
                    | Self::Xml(s)
                    | Self::ScriptBlock(s)
                    | Self::Decimal(s)
                    | Self::DateTime(s)
                    | Self::Duration(s)
                    | Self::SecureString(s) => Some(s.as_str()),
                    _ => None,
                }
            }

            /// Get an `i32` if this value is a supported integer variant (`I8`, `I16`,
            /// `I32`, `I64`, `U8`, `U16`, or `U32`) that fits in `i32` without
            /// overflow.
            ///
            /// Returns `None` for values outside `i32::MIN..=i32::MAX`, for `U64`,
            /// and for non-integer variants.
            #[must_use]
            pub fn as_i32(&self) -> Option<i32> {
                match self {
                    Self::I8(v) => Some(i32::from(*v)),
                    Self::I16(v) => Some(i32::from(*v)),
                    Self::I32(v) => Some(*v),
                    Self::I64(v) => i32::try_from(*v).ok(),
                    Self::U8(v) => Some(i32::from(*v)),
                    Self::U16(v) => Some(i32::from(*v)),
                    Self::U32(v) => i32::try_from(*v).ok(),
                    _ => None,
                }
            }

            /// Get an `i64` if this value is any integer variant fitting in `i64`.
            #[must_use]
            pub fn as_i64(&self) -> Option<i64> {
                match self {
                    Self::I8(v) => Some(i64::from(*v)),
                    Self::I16(v) => Some(i64::from(*v)),
                    Self::I32(v) => Some(i64::from(*v)),
                    Self::I64(v) => Some(*v),
                    Self::U8(v) => Some(i64::from(*v)),
                    Self::U16(v) => Some(i64::from(*v)),
                    Self::U32(v) => Some(i64::from(*v)),
                    Self::U64(v) => i64::try_from(*v).ok(),
                    _ => None,
                }
            }

            /// Get a `u32` if this value is an integer variant whose value fits in
            /// `0..=u32::MAX`.
            #[must_use]
            pub fn as_u32(&self) -> Option<u32> {
                match self {
                    Self::U8(v) => Some(u32::from(*v)),
                    Self::U16(v) => Some(u32::from(*v)),
                    Self::U32(v) => Some(*v),
                    Self::U64(v) => u32::try_from(*v).ok(),
                    Self::I8(v) => u32::try_from(*v).ok(),
                    Self::I16(v) => u32::try_from(*v).ok(),
                    Self::I32(v) => u32::try_from(*v).ok(),
                    Self::I64(v) => u32::try_from(*v).ok(),
                    _ => None,
                }
            }

            /// Get a `u64` if this value is a non-negative integer variant.
            #[must_use]
            pub fn as_u64(&self) -> Option<u64> {
                match self {
                    Self::U8(v) => Some(u64::from(*v)),
                    Self::U16(v) => Some(u64::from(*v)),
                    Self::U32(v) => Some(u64::from(*v)),
                    Self::U64(v) => Some(*v),
                    Self::I8(v) => u64::try_from(*v).ok(),
                    Self::I16(v) => u64::try_from(*v).ok(),
                    Self::I32(v) => u64::try_from(*v).ok(),
                    Self::I64(v) => u64::try_from(*v).ok(),
                    _ => None,
                }
            }

            /// Get an `f64` if this value is a float (`Double` / `F32`) or an integer
            /// variant that converts to `f64` without loss of precision
            /// (`I8`, `U8`, `I16`, `U16`, `I32`, `U32`).
            #[must_use]
            pub fn as_f64(&self) -> Option<f64> {
                match self {
                    Self::Double(v) => Some(*v),
                    Self::F32(v) => Some(f64::from(*v)),
                    Self::I8(v) => Some(f64::from(*v)),
                    Self::U8(v) => Some(f64::from(*v)),
                    Self::I16(v) => Some(f64::from(*v)),
                    Self::U16(v) => Some(f64::from(*v)),
                    Self::I32(v) => Some(f64::from(*v)),
                    Self::U32(v) => Some(f64::from(*v)),
                    _ => None,
                }
            }

            /// Get a `bool` if this value is `Bool`, else `None`.
            #[must_use]
            pub fn as_bool(&self) -> Option<bool> {
                if let Self::Bool(v) = self {
                    Some(*v)
                } else {
                    None
                }
            }

            /// Access the elements if this value is `List`.
            #[must_use]
            pub fn as_list(&self) -> Option<&[$ty]> {
                if let Self::List(items) = self {
                    Some(items.as_slice())
                } else {
                    None
                }
            }

            /// Access the key-value entries if this value is `Dict`.
            #[must_use]
            pub fn as_dict(&self) -> Option<&[($ty, $ty)]> {
                if let Self::Dict(entries) = self {
                    Some(entries.as_slice())
                } else {
                    None
                }
            }
        }

        impl From<&str> for $ty {
            fn from(v: &str) -> Self {
                Self::String(v.to_owned())
            }
        }

        impl From<String> for $ty {
            fn from(v: String) -> Self {
                Self::String(v)
            }
        }

        impl From<bool> for $ty {
            fn from(v: bool) -> Self {
                Self::Bool(v)
            }
        }

        impl From<i8> for $ty {
            fn from(v: i8) -> Self {
                Self::I8(v)
            }
        }

        impl From<i16> for $ty {
            fn from(v: i16) -> Self {
                Self::I16(v)
            }
        }

        impl From<i32> for $ty {
            fn from(v: i32) -> Self {
                Self::I32(v)
            }
        }

        impl From<i64> for $ty {
            fn from(v: i64) -> Self {
                Self::I64(v)
            }
        }

        impl From<u8> for $ty {
            fn from(v: u8) -> Self {
                Self::U8(v)
            }
        }

        impl From<u16> for $ty {
            fn from(v: u16) -> Self {
                Self::U16(v)
            }
        }

        impl From<u32> for $ty {
            fn from(v: u32) -> Self {
                Self::U32(v)
            }
        }

        impl From<u64> for $ty {
            fn from(v: u64) -> Self {
                Self::U64(v)
            }
        }

        impl From<f32> for $ty {
            fn from(v: f32) -> Self {
                Self::F32(v)
            }
        }

        impl From<f64> for $ty {
            fn from(v: f64) -> Self {
                Self::Double(v)
            }
        }

        impl From<char> for $ty {
            fn from(v: char) -> Self {
                Self::Char(v)
            }
        }

        impl From<Vec<u8>> for $ty {
            fn from(v: Vec<u8>) -> Self {
                Self::Bytes(v)
            }
        }

        impl From<&[u8]> for $ty {
            fn from(v: &[u8]) -> Self {
                Self::Bytes(v.to_vec())
            }
        }

        impl From<Uuid> for $ty {
            fn from(v: Uuid) -> Self {
                Self::Guid(v)
            }
        }

        impl From<Vec<$ty>> for $ty {
            fn from(v: Vec<$ty>) -> Self {
                Self::List(v)
            }
        }
    };
}

pub(crate) mod graph;

pub use decode::{DEFAULT_MAX_DECODED_SIZE, MAX_NESTING_DEPTH, parse_clixml};
pub use encode::{RefIdAllocator, escape, ps_enum, ps_host_info, ps_host_info_null, to_clixml};
pub use graph::{
    ClixmlGraph, GraphObject, GraphValue, NodeId, parse_clixml_graph,
    parse_clixml_graph_with_limit, to_clixml_graph,
};

use indexmap::IndexMap;
use uuid::Uuid;

/// A decoded CLIXML value.
///
/// Variants cover the full MS-PSRP primitive set plus complex types.
/// Integer, floating-point, and date/time types are distinct so that
/// round-tripping through PowerShell preserves the exact CLIXML tag.
///
/// `Debug` prints every variant as a derive would, except
/// [`SecureString`](Self::SecureString), whose content is never printed:
/// it reads `SecureString(<redacted>)`.
#[derive(Clone, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PsValue {
    /// `<Nil/>` or a missing value.
    Null,
    /// `<B>true</B>` / `<B>false</B>`.
    Bool(bool),
    /// `<SB>…</SB>` — signed byte.
    I8(i8),
    /// `<By>…</By>` — unsigned byte.
    U8(u8),
    /// `<I16>…</I16>`.
    I16(i16),
    /// `<U16>…</U16>`.
    U16(u16),
    /// `<I32>…</I32>`.
    I32(i32),
    /// `<U32>…</U32>`.
    U32(u32),
    /// `<I64>…</I64>`.
    I64(i64),
    /// `<U64>…</U64>`.
    U64(u64),
    /// `<Sg>…</Sg>` — single-precision float.
    F32(f32),
    /// `<Db>…</Db>` — double-precision float.
    Double(f64),
    /// `<D>…</D>` — .NET `Decimal`. Stored as its decimal string so
    /// we don't drag in another crate for high-precision arithmetic.
    Decimal(String),
    /// `<C>…</C>` — a .NET `[char]`, one UTF-16 code unit.
    ///
    /// A Rust `char` is a whole scalar value, so this variant holds only
    /// the characters of the Basic Multilingual Plane. On the wire a
    /// surrogate half (the two `[char]`s of an emoji) decodes to U+FFFD,
    /// and a `char` outside the plane is written as U+FFFD, as PowerShell
    /// would refuse the message otherwise. Use a [`PsValue::String`] to
    /// carry text.
    Char(char),
    /// `<S>…</S>` — UTF-8 string.
    String(String),
    /// `<BA>…</BA>` — byte array, transported as base64 on the wire.
    Bytes(Vec<u8>),
    /// `<DT>…</DT>` — .NET `DateTime` serialised as ISO-8601.
    ///
    /// Stored as a string so no date crate is needed. Use
    /// `chrono::DateTime::parse_from_rfc3339` on the callers' side to
    /// convert.
    DateTime(String),
    /// `<TS>…</TS>` — .NET `TimeSpan` serialised as
    /// `[-][d.]hh:mm:ss[.fffffff]` or an ISO-8601 duration.
    Duration(String),
    /// `<G>…</G>` — .NET `Guid`.
    Guid(Uuid),
    /// `<Version>…</Version>` — .NET `System.Version`.
    Version(String),
    /// `<URI>…</URI>` — `System.Uri`.
    Uri(String),
    /// `<XD>…</XD>` — `System.Xml.XmlDocument` or fragment.
    Xml(String),
    /// `<SBK>…</SBK>` — PowerShell script block source.
    ///
    /// The body is escaped like `<S>`, `_xHHHH_` escapes included. Over
    /// remoting a script block arrives on the server as a plain
    /// **string**, not a `ScriptBlock`: PowerShell never sets
    /// `DeserializationOptions.DeserializeScriptBlocks` there, so a
    /// parameter typed `[scriptblock]` has to rebuild it with
    /// `[scriptblock]::Create($s)`. The decoder also accepts `<SCT>`,
    /// which is not a PowerShell tag but what psrp-rs itself used to
    /// write.
    ScriptBlock(String),
    /// `<SS>…</SS>` — a `SecureString`.
    ///
    /// The string is the element's body as it travels: the codec never
    /// encrypts or decrypts it. PowerShell puts there the base64 of the
    /// value encrypted with the session key (AES-256-CBC, see
    /// [`SessionKey::encrypt_secure_string`](crate::crypto::SessionKey::encrypt_secure_string)),
    /// so, once [`request_session_key`](crate::RunspacePool::request_session_key)
    /// has negotiated that key:
    ///
    /// * a decoded `SecureString` holds that base64; turn it into the
    ///   plaintext with
    ///   [`decrypt_secure_string`](crate::RunspacePool::decrypt_secure_string);
    /// * to send one, put in the variant the base64 that
    ///   [`encrypt_secure_string`](crate::RunspacePool::encrypt_secure_string)
    ///   returns. The encoder writes whatever the variant holds, so a
    ///   plaintext put here crosses the wire in clear and PowerShell
    ///   cannot decrypt it.
    ///
    /// The `SecureString`s that a [`PsHost`](crate::PsHost) returns for
    /// `Read-Host -AsSecureString` or `Get-Credential` are the exception:
    /// the host returns the **plaintext** and the pool encrypts it with the
    /// session key before it answers, starting the key exchange itself if
    /// it has no key yet.
    SecureString(String),
    /// `<LST>` / `<IE>` / `<QUE>` / `<STK>`.
    List(Vec<PsValue>),
    /// `<DCT>` with `<En>` / `<Key>` / `<Value>` entries.
    Dict(Vec<(PsValue, PsValue)>),
    /// A wrapped `<Obj>` carrying a member set `<MS>`.
    Object(PsObject),
}

impl_clixml_value_common!(
    PsValue,
    debug_extra: |f, tuple| Self::Object(v) => tuple(f, "Object", v),
    display_extra: |f| Self::Object(obj) => {
        if let Some(ts) = &obj.to_string {
            return f.write_str(ts);
        }
        f.write_str("{")?;
        for (idx, (k, v)) in obj.properties.iter().enumerate() {
            if idx > 0 {
                f.write_str(", ")?;
            }
            write!(f, "{k}: {v}")?;
        }
        f.write_str("}")
    },
);

impl PsValue {
    /// Access the extended member set if this value is an object.
    #[must_use]
    pub fn properties(&self) -> Option<&IndexMap<String, PsValue>> {
        if let Self::Object(o) = self {
            Some(&o.properties)
        } else {
            None
        }
    }

    /// Return the type-names hierarchy if this is an object with a `<TN>`.
    #[must_use]
    pub fn type_names(&self) -> Option<&[String]> {
        if let Self::Object(o) = self {
            Some(&o.type_names)
        } else {
            None
        }
    }

    /// Access the underlying [`PsObject`] if this value is [`PsValue::Object`].
    #[must_use]
    pub fn as_object(&self) -> Option<&PsObject> {
        if let Self::Object(obj) = self {
            Some(obj)
        } else {
            None
        }
    }
}

impl From<PsObject> for PsValue {
    fn from(v: PsObject) -> Self {
        Self::Object(v)
    }
}

/// A PSObject with named properties.
#[derive(Debug, Clone, PartialEq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct PsObject {
    /// Extended member set (`<MS>`), ordered.
    pub properties: IndexMap<String, PsValue>,
    /// Type hierarchy from `<TN>` (most-derived first), if any.
    pub type_names: Vec<String>,
    /// Optional `<ToString>` display representation.
    pub to_string: Option<String>,
}

impl PsObject {
    /// Create an empty object.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Insert or replace a property, returning `self` for builder chains.
    #[must_use]
    pub fn with(mut self, name: impl Into<String>, value: PsValue) -> Self {
        self.properties.insert(name.into(), value);
        self
    }

    /// Attach a type-name hierarchy (most-derived first).
    #[must_use]
    pub fn with_type_names<I, S>(mut self, names: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.type_names = names.into_iter().map(Into::into).collect();
        self
    }

    /// Look up a property by name.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&PsValue> {
        self.properties.get(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn string_accessors() {
        assert_eq!(PsValue::String("hi".into()).as_str(), Some("hi"));
        assert_eq!(PsValue::Version("5.1".into()).as_str(), Some("5.1"));
        assert_eq!(PsValue::Uri("http://x".into()).as_str(), Some("http://x"));
        assert_eq!(PsValue::Decimal("1.5".into()).as_str(), Some("1.5"));
        assert_eq!(PsValue::I32(5).as_str(), None);
    }

    #[test]
    fn integer_accessors() {
        assert_eq!(PsValue::I8(-1).as_i32(), Some(-1));
        assert_eq!(PsValue::U8(255).as_i32(), Some(255));
        assert_eq!(PsValue::I16(-100).as_i32(), Some(-100));
        assert_eq!(PsValue::U16(65_535).as_i32(), Some(65_535));
        assert_eq!(PsValue::I32(42).as_i32(), Some(42));
        assert_eq!(PsValue::I64(i64::MAX).as_i32(), None);
        assert_eq!(PsValue::I64(42).as_i64(), Some(42));
        assert_eq!(PsValue::U64(u64::MAX).as_i64(), None);
        assert_eq!(PsValue::String("x".into()).as_i32(), None);
    }

    #[test]
    fn bool_accessor() {
        assert_eq!(PsValue::Bool(true).as_bool(), Some(true));
        assert_eq!(PsValue::I32(1).as_bool(), None);
    }

    #[test]
    fn object_accessors() {
        let obj = PsObject::new()
            .with("Name", PsValue::String("Alice".into()))
            .with_type_names(["Foo", "Bar"]);
        let v = PsValue::Object(obj);
        assert!(v.properties().is_some());
        assert_eq!(
            v.type_names(),
            Some(&["Foo".to_string(), "Bar".to_string()][..])
        );
        assert_eq!(
            v.properties()
                .unwrap()
                .get("Name")
                .and_then(PsValue::as_str),
            Some("Alice")
        );
        assert!(PsValue::Null.properties().is_none());
        assert!(PsValue::Null.type_names().is_none());
    }

    #[test]
    fn as_str_returns_none_for_non_string_variants() {
        assert_eq!(PsValue::I32(5).as_str(), None);
        assert_eq!(PsValue::Bool(true).as_str(), None);
        assert_eq!(PsValue::Null.as_str(), None);
        assert_eq!(PsValue::List(vec![]).as_str(), None);
        assert_eq!(PsValue::Double(1.0).as_str(), None);
    }

    #[test]
    fn as_str_covers_all_string_like_variants() {
        assert_eq!(PsValue::Xml("<r/>".into()).as_str(), Some("<r/>"));
        assert_eq!(PsValue::ScriptBlock("Get-X".into()).as_str(), Some("Get-X"));
        assert_eq!(
            PsValue::DateTime("2024-01-01".into()).as_str(),
            Some("2024-01-01")
        );
        assert_eq!(PsValue::Duration("P1D".into()).as_str(), Some("P1D"));
        assert_eq!(PsValue::SecureString("ss".into()).as_str(), Some("ss"));
    }

    #[test]
    fn as_i32_overflow_returns_none() {
        assert_eq!(PsValue::U32(u32::MAX).as_i32(), None);
        assert_eq!(PsValue::I64(i64::MAX).as_i32(), None);
        assert_eq!(PsValue::U64(100).as_i32(), None); // U64 not in match
    }

    #[test]
    fn as_i64_overflow_returns_none() {
        assert_eq!(PsValue::U64(u64::MAX).as_i64(), None);
        assert_eq!(PsValue::Bool(true).as_i64(), None);
        assert_eq!(PsValue::Null.as_i64(), None);
    }

    #[test]
    fn as_i64_covers_all_integer_variants() {
        assert_eq!(PsValue::I8(-1).as_i64(), Some(-1));
        assert_eq!(PsValue::U8(200).as_i64(), Some(200));
        assert_eq!(PsValue::I16(-1000).as_i64(), Some(-1000));
        assert_eq!(PsValue::U16(60000).as_i64(), Some(60000));
        assert_eq!(PsValue::U32(4_000_000_000).as_i64(), Some(4_000_000_000));
    }

    #[test]
    fn properties_and_type_names_on_non_objects() {
        assert!(PsValue::I32(1).properties().is_none());
        assert!(PsValue::String("x".into()).properties().is_none());
        assert!(PsValue::List(vec![]).properties().is_none());
        assert!(PsValue::I32(1).type_names().is_none());
        assert!(PsValue::String("x".into()).type_names().is_none());
        assert!(PsValue::Bool(false).type_names().is_none());
    }

    /// `Debug` is hand-written to keep a `SecureString` out of it; for every
    /// other variant it must read as the derive did.
    #[test]
    fn debug_reads_like_a_derive() {
        let guid = Uuid::nil();
        let cases: Vec<(PsValue, &str)> = vec![
            (PsValue::Null, "Null"),
            (PsValue::Bool(true), "Bool(true)"),
            (PsValue::I8(-1), "I8(-1)"),
            (PsValue::U8(1), "U8(1)"),
            (PsValue::I16(-2), "I16(-2)"),
            (PsValue::U16(2), "U16(2)"),
            (PsValue::I32(-3), "I32(-3)"),
            (PsValue::U32(3), "U32(3)"),
            (PsValue::I64(-4), "I64(-4)"),
            (PsValue::U64(4), "U64(4)"),
            (PsValue::F32(1.5), "F32(1.5)"),
            (PsValue::Double(2.5), "Double(2.5)"),
            (PsValue::Decimal("1.0".into()), r#"Decimal("1.0")"#),
            (PsValue::Char('c'), "Char('c')"),
            (PsValue::String("a\"b".into()), r#"String("a\"b")"#),
            (PsValue::Bytes(vec![1, 2]), "Bytes([1, 2])"),
            (PsValue::DateTime("d".into()), r#"DateTime("d")"#),
            (PsValue::Duration("t".into()), r#"Duration("t")"#),
            (
                PsValue::Guid(guid),
                "Guid(00000000-0000-0000-0000-000000000000)",
            ),
            (PsValue::Version("1.2".into()), r#"Version("1.2")"#),
            (PsValue::Uri("u".into()), r#"Uri("u")"#),
            (PsValue::Xml("<x/>".into()), r#"Xml("<x/>")"#),
            (PsValue::ScriptBlock("gci".into()), r#"ScriptBlock("gci")"#),
            (
                PsValue::List(vec![PsValue::Null, PsValue::I32(1)]),
                "List([Null, I32(1)])",
            ),
            (
                PsValue::Dict(vec![(PsValue::String("k".into()), PsValue::Bool(false))]),
                r#"Dict([(String("k"), Bool(false))])"#,
            ),
        ];
        for (value, expected) in cases {
            assert_eq!(format!("{value:?}"), expected);
        }
        let object = PsValue::Object(PsObject::new().with("a", PsValue::I32(1)));
        assert_eq!(
            format!("{object:?}"),
            r#"Object(PsObject { properties: {"a": I32(1)}, type_names: [], to_string: None })"#
        );
        // The alternate form nests as a derive's does.
        assert_eq!(
            format!("{:#?}", PsValue::List(vec![PsValue::I32(1)])),
            "List(\n    [\n        I32(\n            1,\n        ),\n    ],\n)"
        );
    }

    /// Regression: `Debug` printed a `SecureString` like any string, and a
    /// [`PsHost`](crate::PsHost) returns its secrets in clear in that
    /// variant.
    #[test]
    fn debug_never_prints_a_secure_string() {
        let secret = || PsValue::SecureString("hunter2".into());
        assert_eq!(format!("{:?}", secret()), "SecureString(<redacted>)");
        assert_eq!(
            format!("{:#?}", secret()),
            "SecureString(\n    <redacted>,\n)"
        );

        let nested = PsValue::List(vec![
            PsValue::Dict(vec![(secret(), secret())]),
            PsValue::Object(
                PsObject::new()
                    .with("UserName", PsValue::String("alice".into()))
                    .with("Password", secret()),
            ),
        ]);
        for printed in [format!("{nested:?}"), format!("{nested:#?}")] {
            assert!(!printed.contains("hunter2"), "{printed}");
            assert_eq!(printed.matches("<redacted>").count(), 3, "{printed}");
            assert!(printed.contains("alice"), "{printed}");
        }
    }

    #[test]
    fn ergonomic_from_conversions() {
        let id = Uuid::nil();
        let obj = PsObject::new().with("k", PsValue::from(1i32));
        assert_eq!(PsValue::from("hi"), PsValue::String("hi".into()));
        assert_eq!(
            PsValue::from(String::from("owned")),
            PsValue::String("owned".into())
        );
        assert_eq!(PsValue::from(true), PsValue::Bool(true));
        assert_eq!(PsValue::from(-1i8), PsValue::I8(-1));
        assert_eq!(PsValue::from(-2i16), PsValue::I16(-2));
        assert_eq!(PsValue::from(-3i32), PsValue::I32(-3));
        assert_eq!(PsValue::from(-4i64), PsValue::I64(-4));
        assert_eq!(PsValue::from(1u8), PsValue::U8(1));
        assert_eq!(PsValue::from(2u16), PsValue::U16(2));
        assert_eq!(PsValue::from(3u32), PsValue::U32(3));
        assert_eq!(PsValue::from(4u64), PsValue::U64(4));
        assert_eq!(PsValue::from(1.5f32), PsValue::F32(1.5));
        assert_eq!(PsValue::from(2.5f64), PsValue::Double(2.5));
        assert_eq!(PsValue::from('x'), PsValue::Char('x'));
        assert_eq!(PsValue::from(vec![1u8, 2]), PsValue::Bytes(vec![1, 2]));
        assert_eq!(PsValue::from(&[3u8, 4][..]), PsValue::Bytes(vec![3, 4]));
        assert_eq!(PsValue::from(id), PsValue::Guid(id));
        assert_eq!(PsValue::from(obj.clone()), PsValue::Object(obj));
        assert_eq!(
            PsValue::from(vec![PsValue::from(1i32), PsValue::from("a")]),
            PsValue::List(vec![PsValue::I32(1), PsValue::String("a".into())])
        );
    }

    #[test]
    fn extended_accessors_cover_edge_cases() {
        assert!(PsValue::Null.is_null());
        assert!(!PsValue::I32(0).is_null());

        assert_eq!(PsValue::U8(7).as_u32(), Some(7));
        assert_eq!(PsValue::U16(700).as_u32(), Some(700));
        assert_eq!(PsValue::U32(u32::MAX).as_u32(), Some(u32::MAX));
        assert_eq!(PsValue::U64(42).as_u32(), Some(42));
        assert_eq!(PsValue::U64(u64::MAX).as_u32(), None);
        assert_eq!(PsValue::I8(5).as_u32(), Some(5));
        assert_eq!(PsValue::I8(-1).as_u32(), None);
        assert_eq!(PsValue::I16(5).as_u32(), Some(5));
        assert_eq!(PsValue::I16(-1).as_u32(), None);
        assert_eq!(PsValue::I32(5).as_u32(), Some(5));
        assert_eq!(PsValue::I32(-1).as_u32(), None);
        assert_eq!(PsValue::I64(5).as_u32(), Some(5));
        assert_eq!(PsValue::I64(-1).as_u32(), None);
        assert_eq!(PsValue::I64(i64::MAX).as_u32(), None);
        assert_eq!(PsValue::String("5".into()).as_u32(), None);

        assert_eq!(PsValue::U8(7).as_u64(), Some(7));
        assert_eq!(PsValue::U16(7).as_u64(), Some(7));
        assert_eq!(PsValue::U32(7).as_u64(), Some(7));
        assert_eq!(PsValue::U64(u64::MAX).as_u64(), Some(u64::MAX));
        assert_eq!(PsValue::I8(7).as_u64(), Some(7));
        assert_eq!(PsValue::I8(-1).as_u64(), None);
        assert_eq!(PsValue::I16(7).as_u64(), Some(7));
        assert_eq!(PsValue::I16(-1).as_u64(), None);
        assert_eq!(PsValue::I32(7).as_u64(), Some(7));
        assert_eq!(PsValue::I32(-1).as_u64(), None);
        assert_eq!(PsValue::I64(i64::MAX).as_u64(), Some(i64::MAX as u64));
        assert_eq!(PsValue::I64(-1).as_u64(), None);
        assert_eq!(PsValue::Bool(true).as_u64(), None);

        assert_eq!(PsValue::Double(2.5).as_f64(), Some(2.5));
        assert_eq!(PsValue::F32(1.5).as_f64(), Some(1.5));
        assert_eq!(PsValue::I8(-1).as_f64(), Some(-1.0));
        assert_eq!(PsValue::U8(2).as_f64(), Some(2.0));
        assert_eq!(PsValue::I16(-3).as_f64(), Some(-3.0));
        assert_eq!(PsValue::U16(4).as_f64(), Some(4.0));
        assert_eq!(PsValue::I32(-5).as_f64(), Some(-5.0));
        assert_eq!(PsValue::U32(6).as_f64(), Some(6.0));
        assert_eq!(PsValue::I64(7).as_f64(), None);
        assert_eq!(PsValue::String("1.0".into()).as_f64(), None);

        let list = PsValue::List(vec![PsValue::I32(1)]);
        assert_eq!(list.as_list(), Some(&[PsValue::I32(1)][..]));
        assert_eq!(PsValue::Null.as_list(), None);

        let dict = PsValue::Dict(vec![(PsValue::from("k"), PsValue::from(1i32))]);
        assert_eq!(dict.as_dict().map(<[_]>::len), Some(1));
        assert_eq!(PsValue::Null.as_dict(), None);

        let obj = PsObject::new().with("a", PsValue::from(1i32));
        let wrapped = PsValue::Object(obj.clone());
        assert_eq!(wrapped.as_object(), Some(&obj));
        assert_eq!(PsValue::Null.as_object(), None);
    }

    #[test]
    fn display_formats_all_variants_and_masks_secure_strings() {
        let mut obj_with_ts = PsObject::new().with("a", PsValue::from(1i32));
        obj_with_ts.to_string = Some("CustomString".into());
        let obj_plain = PsObject::new()
            .with("User", PsValue::from("alice"))
            .with("Secret", PsValue::SecureString("hunter2".into()));

        let cases = [
            (PsValue::Null, "null"),
            (PsValue::Bool(true), "true"),
            (PsValue::I8(-1), "-1"),
            (PsValue::U8(2), "2"),
            (PsValue::I16(-3), "-3"),
            (PsValue::U16(4), "4"),
            (PsValue::I32(-5), "-5"),
            (PsValue::U32(6), "6"),
            (PsValue::I64(-7), "-7"),
            (PsValue::U64(8), "8"),
            (PsValue::F32(1.5), "1.5"),
            (PsValue::Double(2.5), "2.5"),
            (PsValue::Decimal("3.14".into()), "3.14"),
            (PsValue::Char('x'), "x"),
            (PsValue::String("hello".into()), "hello"),
            (PsValue::Bytes(vec![1, 2, 3]), "<3 bytes>"),
            (PsValue::DateTime("2026-01-01".into()), "2026-01-01"),
            (PsValue::Duration("PT1S".into()), "PT1S"),
            (
                PsValue::Guid(Uuid::nil()),
                "00000000-0000-0000-0000-000000000000",
            ),
            (PsValue::Version("2.3".into()), "2.3"),
            (
                PsValue::Uri("https://example.com".into()),
                "https://example.com",
            ),
            (PsValue::Xml("<a/>".into()), "<a/>"),
            (PsValue::ScriptBlock("Get-Date".into()), "Get-Date"),
            (PsValue::SecureString("hunter2".into()), "<SecureString>"),
            (
                PsValue::List(vec![
                    PsValue::from(1i32),
                    PsValue::SecureString("hunter2".into()),
                ]),
                "[1, <SecureString>]",
            ),
            (
                PsValue::Dict(vec![
                    (PsValue::from("k1"), PsValue::from("v1")),
                    (PsValue::from("pw"), PsValue::SecureString("hunter2".into())),
                ]),
                "{k1: v1, pw: <SecureString>}",
            ),
            (PsValue::Object(obj_with_ts), "CustomString"),
            (
                PsValue::Object(obj_plain),
                "{User: alice, Secret: <SecureString>}",
            ),
        ];
        for (value, expected) in cases {
            let rendered = value.to_string();
            assert_eq!(rendered, expected, "variant {value:?}");
            assert!(!rendered.contains("hunter2"), "secret leaked in {rendered}");
        }
    }
}

#[cfg(all(test, feature = "serde"))]
mod serde_tests {
    use std::fmt;
    use std::vec::IntoIter;

    use serde::de::{
        self, DeserializeSeed, EnumAccess, MapAccess, SeqAccess, VariantAccess, Visitor,
    };
    use serde::ser::{
        self, Impossible, SerializeMap, SerializeSeq, SerializeStruct, SerializeTuple,
    };
    use serde::{Deserialize, Serialize};

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TestError(String);

    impl fmt::Display for TestError {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str(&self.0)
        }
    }

    impl std::error::Error for TestError {}

    impl ser::Error for TestError {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    impl de::Error for TestError {
        fn custom<T: fmt::Display>(msg: T) -> Self {
            Self(msg.to_string())
        }
    }

    #[derive(Debug, Clone, PartialEq)]
    enum Value {
        Bool(bool),
        I8(i8),
        I16(i16),
        I32(i32),
        I64(i64),
        U8(u8),
        U16(u16),
        U32(u32),
        U64(u64),
        F32(f32),
        F64(f64),
        Char(char),
        Str(String),
        Bytes(Vec<u8>),
        Option(Option<Box<Self>>),
        Seq(Vec<Self>),
        Map(Vec<(Self, Self)>),
        Enum {
            variant: String,
            payload: Option<Box<Self>>,
        },
    }

    #[derive(Clone, Copy)]
    struct ValueSerializer {
        human_readable: bool,
    }

    impl ser::Serializer for ValueSerializer {
        type Ok = Value;
        type Error = TestError;
        type SerializeSeq = SeqSer;
        type SerializeTuple = SeqSer;
        type SerializeTupleStruct = Impossible<Value, TestError>;
        type SerializeTupleVariant = Impossible<Value, TestError>;
        type SerializeMap = MapSer;
        type SerializeStruct = StructSer;
        type SerializeStructVariant = Impossible<Value, TestError>;

        fn is_human_readable(&self) -> bool {
            self.human_readable
        }

        fn serialize_bool(self, v: bool) -> Result<Self::Ok, Self::Error> {
            Ok(Value::Bool(v))
        }

        fn serialize_i8(self, v: i8) -> Result<Self::Ok, Self::Error> {
            Ok(Value::I8(v))
        }

        fn serialize_i16(self, v: i16) -> Result<Self::Ok, Self::Error> {
            Ok(Value::I16(v))
        }

        fn serialize_i32(self, v: i32) -> Result<Self::Ok, Self::Error> {
            Ok(Value::I32(v))
        }

        fn serialize_i64(self, v: i64) -> Result<Self::Ok, Self::Error> {
            Ok(Value::I64(v))
        }

        fn serialize_u8(self, v: u8) -> Result<Self::Ok, Self::Error> {
            Ok(Value::U8(v))
        }

        fn serialize_u16(self, v: u16) -> Result<Self::Ok, Self::Error> {
            Ok(Value::U16(v))
        }

        fn serialize_u32(self, v: u32) -> Result<Self::Ok, Self::Error> {
            Ok(Value::U32(v))
        }

        fn serialize_u64(self, v: u64) -> Result<Self::Ok, Self::Error> {
            Ok(Value::U64(v))
        }

        fn serialize_f32(self, v: f32) -> Result<Self::Ok, Self::Error> {
            Ok(Value::F32(v))
        }

        fn serialize_f64(self, v: f64) -> Result<Self::Ok, Self::Error> {
            Ok(Value::F64(v))
        }

        fn serialize_char(self, v: char) -> Result<Self::Ok, Self::Error> {
            Ok(Value::Char(v))
        }

        fn serialize_str(self, v: &str) -> Result<Self::Ok, Self::Error> {
            Ok(Value::Str(v.to_owned()))
        }

        fn serialize_bytes(self, v: &[u8]) -> Result<Self::Ok, Self::Error> {
            Ok(Value::Bytes(v.to_vec()))
        }

        fn serialize_none(self) -> Result<Self::Ok, Self::Error> {
            Ok(Value::Option(None))
        }

        fn serialize_some<T>(self, value: &T) -> Result<Self::Ok, Self::Error>
        where
            T: ?Sized + Serialize,
        {
            Ok(Value::Option(Some(Box::new(value.serialize(self)?))))
        }

        fn serialize_unit(self) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("unit is not supported"))
        }

        fn serialize_unit_struct(self, _name: &'static str) -> Result<Self::Ok, Self::Error> {
            Err(ser::Error::custom("unit struct is not supported"))
        }

        fn serialize_unit_variant(
            self,
            _name: &'static str,
            _variant_index: u32,
            variant: &'static str,
        ) -> Result<Self::Ok, Self::Error> {
            Ok(Value::Enum {
                variant: variant.to_owned(),
                payload: None,
            })
        }

        fn serialize_newtype_struct<T>(
            self,
            _name: &'static str,
            value: &T,
        ) -> Result<Self::Ok, Self::Error>
        where
            T: ?Sized + Serialize,
        {
            value.serialize(self)
        }

        fn serialize_newtype_variant<T>(
            self,
            _name: &'static str,
            _variant_index: u32,
            variant: &'static str,
            value: &T,
        ) -> Result<Self::Ok, Self::Error>
        where
            T: ?Sized + Serialize,
        {
            Ok(Value::Enum {
                variant: variant.to_owned(),
                payload: Some(Box::new(value.serialize(self)?)),
            })
        }

        fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, Self::Error> {
            Ok(SeqSer {
                items: Vec::with_capacity(len.unwrap_or(0)),
                human_readable: self.human_readable,
            })
        }

        fn serialize_tuple(self, len: usize) -> Result<Self::SerializeTuple, Self::Error> {
            Ok(SeqSer {
                items: Vec::with_capacity(len),
                human_readable: self.human_readable,
            })
        }

        fn serialize_tuple_struct(
            self,
            _name: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeTupleStruct, Self::Error> {
            Err(ser::Error::custom("tuple struct is not supported"))
        }

        fn serialize_tuple_variant(
            self,
            _name: &'static str,
            _variant_index: u32,
            _variant: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeTupleVariant, Self::Error> {
            Err(ser::Error::custom("tuple variant is not supported"))
        }

        fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, Self::Error> {
            Ok(MapSer {
                entries: Vec::with_capacity(len.unwrap_or(0)),
                pending_key: None,
                human_readable: self.human_readable,
            })
        }

        fn serialize_struct(
            self,
            _name: &'static str,
            len: usize,
        ) -> Result<Self::SerializeStruct, Self::Error> {
            Ok(StructSer {
                fields: Vec::with_capacity(len),
                human_readable: self.human_readable,
            })
        }

        fn serialize_struct_variant(
            self,
            _name: &'static str,
            _variant_index: u32,
            _variant: &'static str,
            _len: usize,
        ) -> Result<Self::SerializeStructVariant, Self::Error> {
            Err(ser::Error::custom("struct variant is not supported"))
        }
    }

    struct SeqSer {
        items: Vec<Value>,
        human_readable: bool,
    }

    impl SerializeSeq for SeqSer {
        type Ok = Value;
        type Error = TestError;

        fn serialize_element<T>(&mut self, value: &T) -> Result<(), Self::Error>
        where
            T: ?Sized + Serialize,
        {
            self.items.push(value.serialize(ValueSerializer {
                human_readable: self.human_readable,
            })?);
            Ok(())
        }

        fn end(self) -> Result<Self::Ok, Self::Error> {
            Ok(Value::Seq(self.items))
        }
    }

    impl SerializeTuple for SeqSer {
        type Ok = Value;
        type Error = TestError;

        fn serialize_element<T>(&mut self, value: &T) -> Result<(), Self::Error>
        where
            T: ?Sized + Serialize,
        {
            SerializeSeq::serialize_element(self, value)
        }

        fn end(self) -> Result<Self::Ok, Self::Error> {
            SerializeSeq::end(self)
        }
    }

    struct MapSer {
        entries: Vec<(Value, Value)>,
        pending_key: Option<Value>,
        human_readable: bool,
    }

    impl SerializeMap for MapSer {
        type Ok = Value;
        type Error = TestError;

        fn serialize_key<T>(&mut self, key: &T) -> Result<(), Self::Error>
        where
            T: ?Sized + Serialize,
        {
            self.pending_key = Some(key.serialize(ValueSerializer {
                human_readable: self.human_readable,
            })?);
            Ok(())
        }

        fn serialize_value<T>(&mut self, value: &T) -> Result<(), Self::Error>
        where
            T: ?Sized + Serialize,
        {
            let key = self
                .pending_key
                .take()
                .ok_or_else(|| ser::Error::custom("serialize_value before serialize_key"))?;
            let val = value.serialize(ValueSerializer {
                human_readable: self.human_readable,
            })?;
            self.entries.push((key, val));
            Ok(())
        }

        fn end(self) -> Result<Self::Ok, Self::Error> {
            Ok(Value::Map(self.entries))
        }
    }

    struct StructSer {
        fields: Vec<(Value, Value)>,
        human_readable: bool,
    }

    impl SerializeStruct for StructSer {
        type Ok = Value;
        type Error = TestError;

        fn serialize_field<T>(&mut self, key: &'static str, value: &T) -> Result<(), Self::Error>
        where
            T: ?Sized + Serialize,
        {
            let val = value.serialize(ValueSerializer {
                human_readable: self.human_readable,
            })?;
            self.fields.push((Value::Str(key.to_owned()), val));
            Ok(())
        }

        fn end(self) -> Result<Self::Ok, Self::Error> {
            Ok(Value::Map(self.fields))
        }
    }

    struct ValueDe {
        value: Value,
        human_readable: bool,
    }

    impl ValueDe {
        const fn new(value: Value, human_readable: bool) -> Self {
            Self {
                value,
                human_readable,
            }
        }
    }

    impl<'de> de::Deserializer<'de> for ValueDe {
        type Error = TestError;

        fn is_human_readable(&self) -> bool {
            self.human_readable
        }

        fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            match self.value {
                Value::Bool(v) => visitor.visit_bool(v),
                Value::I8(v) => visitor.visit_i8(v),
                Value::I16(v) => visitor.visit_i16(v),
                Value::I32(v) => visitor.visit_i32(v),
                Value::I64(v) => visitor.visit_i64(v),
                Value::U8(v) => visitor.visit_u8(v),
                Value::U16(v) => visitor.visit_u16(v),
                Value::U32(v) => visitor.visit_u32(v),
                Value::U64(v) => visitor.visit_u64(v),
                Value::F32(v) => visitor.visit_f32(v),
                Value::F64(v) => visitor.visit_f64(v),
                Value::Char(v) => visitor.visit_char(v),
                Value::Str(v) => visitor.visit_string(v),
                Value::Bytes(v) => visitor.visit_byte_buf(v),
                Value::Option(None) => visitor.visit_none(),
                Value::Option(Some(v)) => visitor.visit_some(Self::new(*v, self.human_readable)),
                Value::Seq(items) => visitor.visit_seq(SeqDe {
                    items: items.into_iter(),
                    human_readable: self.human_readable,
                }),
                Value::Map(entries) => visitor.visit_map(MapDe {
                    entries: entries.into_iter(),
                    pending_value: None,
                    human_readable: self.human_readable,
                }),
                Value::Enum { variant, payload } => visitor.visit_enum(EnumDe {
                    variant,
                    payload,
                    human_readable: self.human_readable,
                }),
            }
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map struct enum identifier ignored_any
        }
    }

    struct SeqDe {
        items: IntoIter<Value>,
        human_readable: bool,
    }

    impl<'de> SeqAccess<'de> for SeqDe {
        type Error = TestError;

        fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
        where
            T: DeserializeSeed<'de>,
        {
            match self.items.next() {
                Some(v) => seed
                    .deserialize(ValueDe::new(v, self.human_readable))
                    .map(Some),
                None => Ok(None),
            }
        }
    }

    struct MapDe {
        entries: IntoIter<(Value, Value)>,
        pending_value: Option<Value>,
        human_readable: bool,
    }

    impl<'de> MapAccess<'de> for MapDe {
        type Error = TestError;

        fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
        where
            K: DeserializeSeed<'de>,
        {
            match self.entries.next() {
                Some((k, v)) => {
                    self.pending_value = Some(v);
                    seed.deserialize(ValueDe::new(k, self.human_readable))
                        .map(Some)
                }
                None => Ok(None),
            }
        }

        fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
        where
            V: DeserializeSeed<'de>,
        {
            let v = self
                .pending_value
                .take()
                .ok_or_else(|| de::Error::custom("next_value_seed called before next_key_seed"))?;
            seed.deserialize(ValueDe::new(v, self.human_readable))
        }
    }

    struct EnumDe {
        variant: String,
        payload: Option<Box<Value>>,
        human_readable: bool,
    }

    impl<'de> EnumAccess<'de> for EnumDe {
        type Error = TestError;
        type Variant = VariantDe;

        fn variant_seed<V>(self, seed: V) -> Result<(V::Value, Self::Variant), Self::Error>
        where
            V: DeserializeSeed<'de>,
        {
            let variant =
                seed.deserialize(ValueDe::new(Value::Str(self.variant), self.human_readable))?;
            Ok((
                variant,
                VariantDe {
                    payload: self.payload,
                    human_readable: self.human_readable,
                },
            ))
        }
    }

    struct VariantDe {
        payload: Option<Box<Value>>,
        human_readable: bool,
    }

    impl<'de> VariantAccess<'de> for VariantDe {
        type Error = TestError;

        fn unit_variant(self) -> Result<(), Self::Error> {
            if self.payload.is_none() {
                Ok(())
            } else {
                Err(de::Error::custom("expected unit variant"))
            }
        }

        fn newtype_variant_seed<T>(self, seed: T) -> Result<T::Value, Self::Error>
        where
            T: DeserializeSeed<'de>,
        {
            let value = self
                .payload
                .ok_or_else(|| de::Error::custom("expected newtype variant payload"))?;
            seed.deserialize(ValueDe::new(*value, self.human_readable))
        }

        fn tuple_variant<V>(self, _len: usize, _visitor: V) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            Err(de::Error::custom("tuple variants are not supported"))
        }

        fn struct_variant<V>(
            self,
            _fields: &'static [&'static str],
            _visitor: V,
        ) -> Result<V::Value, Self::Error>
        where
            V: Visitor<'de>,
        {
            Err(de::Error::custom("struct variants are not supported"))
        }
    }

    fn to_value<T: Serialize>(value: &T, human_readable: bool) -> Value {
        value
            .serialize(ValueSerializer { human_readable })
            .expect("serialize")
    }

    fn from_value<T: for<'de> Deserialize<'de>>(
        value: Value,
        human_readable: bool,
    ) -> Result<T, TestError> {
        T::deserialize(ValueDe::new(value, human_readable))
    }

    fn roundtrip<T>(value: &T, human_readable: bool) -> T
    where
        T: Serialize + for<'de> Deserialize<'de>,
    {
        from_value(to_value(value, human_readable), human_readable).expect("round-trip")
    }

    /// Exhaustive match over every [`PsValue`] variant so adding a variant
    /// forces updating [`all_ps_value_variants_roundtrip`].
    fn variant_tag(value: &PsValue) -> &'static str {
        match value {
            PsValue::Null => "Null",
            PsValue::Bool(_) => "Bool",
            PsValue::I8(_) => "I8",
            PsValue::U8(_) => "U8",
            PsValue::I16(_) => "I16",
            PsValue::U16(_) => "U16",
            PsValue::I32(_) => "I32",
            PsValue::U32(_) => "U32",
            PsValue::I64(_) => "I64",
            PsValue::U64(_) => "U64",
            PsValue::F32(_) => "F32",
            PsValue::Double(_) => "Double",
            PsValue::Decimal(_) => "Decimal",
            PsValue::Char(_) => "Char",
            PsValue::String(_) => "String",
            PsValue::Bytes(_) => "Bytes",
            PsValue::DateTime(_) => "DateTime",
            PsValue::Duration(_) => "Duration",
            PsValue::Guid(_) => "Guid",
            PsValue::Version(_) => "Version",
            PsValue::Uri(_) => "Uri",
            PsValue::Xml(_) => "Xml",
            PsValue::ScriptBlock(_) => "ScriptBlock",
            PsValue::SecureString(_) => "SecureString",
            PsValue::List(_) => "List",
            PsValue::Dict(_) => "Dict",
            PsValue::Object(_) => "Object",
        }
    }

    #[test]
    fn all_ps_value_variants_roundtrip() {
        let guid = Uuid::from_bytes([
            0x01, 0x23, 0x45, 0x67, 0x89, 0xAB, 0xCD, 0xEF, 0x10, 0x32, 0x54, 0x76, 0x98, 0xBA,
            0xDC, 0xFE,
        ]);
        let mut inner = PsObject::new()
            .with("k", PsValue::String("v".into()))
            .with_type_names(["System.Object"]);
        inner.to_string = Some("inner-display".into());

        let cases = [
            PsValue::Null,
            PsValue::Bool(true),
            PsValue::Bool(false),
            PsValue::I8(-42),
            PsValue::U8(200),
            PsValue::I16(-12_345),
            PsValue::U16(54_321),
            PsValue::I32(-1_234_567),
            PsValue::U32(3_000_000_000),
            PsValue::I64(-9_876_543_210),
            PsValue::U64(12_345_678_901_234),
            PsValue::F32(1.5),
            PsValue::Double(-2.25),
            PsValue::Decimal("12345.6789".into()),
            PsValue::Char('é'),
            PsValue::String("hello\r\n🌍".into()),
            PsValue::Bytes(vec![0, 1, 127, 255]),
            PsValue::DateTime("2026-11-15T12:34:56Z".into()),
            PsValue::Duration("PT1H30M".into()),
            PsValue::Guid(guid),
            PsValue::Version("7.6.7".into()),
            PsValue::Uri("https://example.invalid/psrp".into()),
            PsValue::Xml("<root attr=\"1\"/>".into()),
            PsValue::ScriptBlock("Get-Process | Select-Object -First 1".into()),
            PsValue::SecureString("YWJjZGVm".into()),
            PsValue::List(vec![PsValue::Null, PsValue::I32(7), PsValue::Bool(true)]),
            PsValue::Dict(vec![
                (PsValue::String("first".into()), PsValue::I32(1)),
                (PsValue::I32(2), PsValue::Bytes(vec![9, 8])),
            ]),
            PsValue::Object(inner),
        ];

        let mut seen = std::collections::BTreeSet::new();
        for value in &cases {
            seen.insert(variant_tag(value));
            assert_eq!(roundtrip(value, true), *value, "human-readable: {value:?}");
            assert_eq!(roundtrip(value, false), *value, "binary: {value:?}");
        }
        assert_eq!(seen.len(), 27, "expected all 27 PsValue variants");
    }

    #[test]
    fn special_floats_roundtrip() {
        for human_readable in [true, false] {
            let PsValue::F32(pos_inf) = roundtrip(&PsValue::F32(f32::INFINITY), human_readable)
            else {
                panic!("expected F32");
            };
            assert!(pos_inf.is_infinite() && pos_inf.is_sign_positive());

            let PsValue::F32(neg_inf) = roundtrip(&PsValue::F32(f32::NEG_INFINITY), human_readable)
            else {
                panic!("expected F32");
            };
            assert!(neg_inf.is_infinite() && neg_inf.is_sign_negative());

            let PsValue::F32(nan32) = roundtrip(&PsValue::F32(f32::NAN), human_readable) else {
                panic!("expected F32");
            };
            assert!(nan32.is_nan());

            let PsValue::Double(pos_inf64) =
                roundtrip(&PsValue::Double(f64::INFINITY), human_readable)
            else {
                panic!("expected Double");
            };
            assert!(pos_inf64.is_infinite() && pos_inf64.is_sign_positive());

            let PsValue::Double(neg_inf64) =
                roundtrip(&PsValue::Double(f64::NEG_INFINITY), human_readable)
            else {
                panic!("expected Double");
            };
            assert!(neg_inf64.is_infinite() && neg_inf64.is_sign_negative());

            let PsValue::Double(nan64) = roundtrip(&PsValue::Double(f64::NAN), human_readable)
            else {
                panic!("expected Double");
            };
            assert!(nan64.is_nan());
        }
    }

    #[test]
    fn ps_object_roundtrip_preserves_metadata_and_property_order() {
        let guid = Uuid::from_bytes([0xAA; 16]);
        let nested_without_to_string = PsObject::new()
            .with("flag", PsValue::Bool(true))
            .with_type_names(["Nested.Type"]);

        let mut obj = PsObject::new()
            .with("zebra", PsValue::I32(1))
            .with("alpha", PsValue::String("a".into()))
            .with("middle", PsValue::SecureString("c2VjcmV0".into()))
            .with("id", PsValue::Guid(guid))
            .with("raw", PsValue::Bytes(vec![0xDE, 0xAD, 0xBE, 0xEF]))
            .with(
                "items",
                PsValue::List(vec![PsValue::U8(1), PsValue::String("two".into())]),
            )
            .with(
                "map",
                PsValue::Dict(vec![(PsValue::String("k".into()), PsValue::I64(99))]),
            )
            .with("child", PsValue::Object(nested_without_to_string))
            .with_type_names(["Custom.Record", "System.Object"]);
        obj.to_string = Some("Custom.Record(display)".into());

        for human_readable in [true, false] {
            let decoded = roundtrip(&obj, human_readable);
            assert_eq!(decoded, obj);
            assert_eq!(decoded.type_names, ["Custom.Record", "System.Object"]);
            assert_eq!(decoded.to_string.as_deref(), Some("Custom.Record(display)"));
            let keys: Vec<&str> = decoded.properties.keys().map(String::as_str).collect();
            assert_eq!(
                keys,
                [
                    "zebra", "alpha", "middle", "id", "raw", "items", "map", "child"
                ]
            );
            let Some(PsValue::Object(child)) = decoded.get("child") else {
                panic!("expected nested object");
            };
            assert_eq!(child.to_string, None);
        }
    }

    #[test]
    fn deserialize_rejects_malformed_inputs() {
        let unknown_variant = Value::Enum {
            variant: "UnknownVariant".into(),
            payload: None,
        };
        assert!(from_value::<PsValue>(unknown_variant, true).is_err());

        let wrong_payload = Value::Enum {
            variant: "I32".into(),
            payload: Some(Box::new(Value::Str("not-an-int".into()))),
        };
        assert!(from_value::<PsValue>(wrong_payload, true).is_err());

        let unit_with_payload = Value::Enum {
            variant: "Null".into(),
            payload: Some(Box::new(Value::Bool(true))),
        };
        assert!(from_value::<PsValue>(unit_with_payload, true).is_err());

        let newtype_without_payload = Value::Enum {
            variant: "Bool".into(),
            payload: None,
        };
        assert!(from_value::<PsValue>(newtype_without_payload, true).is_err());

        let bad_guid_str = Value::Enum {
            variant: "Guid".into(),
            payload: Some(Box::new(Value::Str("not-a-uuid".into()))),
        };
        assert!(from_value::<PsValue>(bad_guid_str, true).is_err());

        let bad_guid_bytes = Value::Enum {
            variant: "Guid".into(),
            payload: Some(Box::new(Value::Bytes(vec![1, 2, 3]))),
        };
        assert!(from_value::<PsValue>(bad_guid_bytes, false).is_err());
    }

    #[test]
    fn clixml_graph_roundtrips_with_cycles_and_shared_refs() {
        let mut g = ClixmlGraph::new();
        let a = g.add_object(
            GraphObject::new()
                .with_type_names(["Graph.Node", "System.Object"])
                .with_to_string("node-a")
                .with("Name", "root"),
        );
        let b = g.add_object(GraphObject::new().with("Back", a));
        g.get_mut(a)
            .unwrap()
            .properties
            .insert("Child".into(), GraphValue::Ref(b));
        g.add_root(a);
        g.add_root(b);

        for human_readable in [true, false] {
            let decoded = roundtrip(&g, human_readable);
            assert_eq!(decoded, g);
            assert!(decoded.has_cycles());
            assert!(decoded.has_shared_refs());
        }
    }
}
