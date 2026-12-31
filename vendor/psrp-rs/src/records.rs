//! Typed accessors for PowerShell record types.
//!
//! A PSRP pipeline emits various "record" objects on non-output streams
//! (`ErrorRecord`, `WarningRecord`, `ProgressRecord`, …). On the wire
//! they're serialized as `PsObject`s with a documented member set. This
//! module offers ergonomic Rust structs over that raw representation
//! while preserving the underlying [`PsValue`] for forward compatibility.

use crate::clixml::{PsObject, PsValue};

/// Convert a `PsValue` into a struct if it matches the expected shape.
pub trait FromPsObject: Sized {
    /// Attempt to build `Self` from the given `PsValue`. Returns `None`
    /// when the value is not a `PsObject` or the required properties are
    /// missing.
    fn from_ps_object(value: &PsValue) -> Option<Self>;
}

fn as_object(value: &PsValue) -> Option<&PsObject> {
    if let PsValue::Object(obj) = value {
        Some(obj)
    } else {
        None
    }
}

fn unwrap_value(value: &PsValue) -> &PsValue {
    match value {
        PsValue::Object(obj) => obj.get("_value").unwrap_or(value),
        other => other,
    }
}

fn property_str(obj: &PsObject, name: &str) -> Option<String> {
    obj.get(name).and_then(PsValue::as_str).map(str::to_string)
}

fn property_i32(obj: &PsObject, name: &str) -> Option<i32> {
    obj.get(name).and_then(|v| unwrap_value(v).as_i32())
}

fn command_name_from_value(value: &PsValue) -> Option<String> {
    if let Some(s) = value.as_str() {
        return Some(s.to_string());
    }
    if let PsValue::Object(obj) = value {
        return property_str(obj, "Name").or_else(|| obj.to_string.clone());
    }
    None
}

fn flattened_category_info(obj: &PsObject) -> Option<ErrorCategoryInfo> {
    let category = property_i32(obj, "ErrorCategory_Category");
    let activity = property_str(obj, "ErrorCategory_Activity");
    let reason = property_str(obj, "ErrorCategory_Reason")
        .or_else(|| property_str(obj, "ErrorCategory_Message"));
    let target_name = property_str(obj, "ErrorCategory_TargetName");
    let target_type = property_str(obj, "ErrorCategory_TargetType");
    if category.is_none()
        && activity.is_none()
        && reason.is_none()
        && target_name.is_none()
        && target_type.is_none()
    {
        return None;
    }
    Some(ErrorCategoryInfo {
        category,
        activity,
        reason,
        target_name,
        target_type,
    })
}

fn flattened_invocation_info(obj: &PsObject) -> Option<InvocationInfo> {
    let command_name = obj
        .get("InvocationInfo_MyCommand")
        .and_then(command_name_from_value)
        .or_else(|| property_str(obj, "InvocationInfo_InvocationName"));
    let script_name = property_str(obj, "InvocationInfo_ScriptName");
    let line_number = property_i32(obj, "InvocationInfo_ScriptLineNumber");
    let offset_in_line = property_i32(obj, "InvocationInfo_OffsetInLine");
    let position_message = property_str(obj, "InvocationInfo_PositionMessage")
        .or_else(|| property_str(obj, "InvocationInfo_Line"));
    if command_name.is_none()
        && script_name.is_none()
        && line_number.is_none()
        && offset_in_line.is_none()
        && position_message.is_none()
    {
        return None;
    }
    Some(InvocationInfo {
        command_name,
        script_name,
        line_number,
        offset_in_line,
        position_message,
    })
}

/// A PowerShell `ErrorRecord`.
///
/// Every field is optional because some cmdlets only populate a subset
/// and we must not reject records with missing properties.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ErrorRecord {
    /// High-level exception description.
    pub exception: Option<ExceptionInfo>,
    /// `FullyQualifiedErrorId` property.
    pub fully_qualified_error_id: Option<String>,
    /// Structured category (activity / target / reason).
    pub category: Option<ErrorCategoryInfo>,
    /// `ScriptStackTrace` property (multi-line).
    pub script_stack_trace: Option<String>,
    /// Object the command was operating on when the error occurred.
    pub target_object: Option<PsValue>,
    /// `InvocationInfo` property.
    pub invocation_info: Option<InvocationInfo>,
}

/// A decoded `System.Exception` (or descendant).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ExceptionInfo {
    pub message: Option<String>,
    pub source: Option<String>,
    pub stack_trace: Option<String>,
    pub inner_exception: Option<Box<ExceptionInfo>>,
    pub type_name: Option<String>,
}

/// A decoded `ErrorCategoryInfo`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ErrorCategoryInfo {
    pub category: Option<i32>,
    pub activity: Option<String>,
    pub reason: Option<String>,
    pub target_name: Option<String>,
    pub target_type: Option<String>,
}

/// A decoded `InvocationInfo`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InvocationInfo {
    pub command_name: Option<String>,
    pub script_name: Option<String>,
    pub line_number: Option<i32>,
    pub offset_in_line: Option<i32>,
    pub position_message: Option<String>,
}

impl FromPsObject for ErrorRecord {
    fn from_ps_object(value: &PsValue) -> Option<Self> {
        let obj = as_object(value)?;
        Some(Self {
            exception: obj
                .get("Exception")
                .and_then(ExceptionInfo::from_ps_object)
                .or_else(|| {
                    property_str(obj, "Exception").map(|message| ExceptionInfo {
                        message: Some(message),
                        ..ExceptionInfo::default()
                    })
                }),
            fully_qualified_error_id: property_str(obj, "FullyQualifiedErrorId"),
            category: flattened_category_info(obj).or_else(|| {
                obj.get("CategoryInfo")
                    .and_then(ErrorCategoryInfo::from_ps_object)
            }),
            script_stack_trace: property_str(obj, "ErrorDetails_ScriptStackTrace")
                .or_else(|| property_str(obj, "ScriptStackTrace")),
            target_object: obj.get("TargetObject").cloned(),
            invocation_info: flattened_invocation_info(obj).or_else(|| {
                obj.get("InvocationInfo")
                    .and_then(InvocationInfo::from_ps_object)
            }),
        })
    }
}

impl FromPsObject for ExceptionInfo {
    fn from_ps_object(value: &PsValue) -> Option<Self> {
        let obj = as_object(value)?;
        Some(Self {
            message: property_str(obj, "Message"),
            source: property_str(obj, "Source"),
            stack_trace: property_str(obj, "StackTrace"),
            inner_exception: obj
                .get("InnerException")
                .and_then(ExceptionInfo::from_ps_object)
                .map(Box::new),
            type_name: obj.type_names.first().cloned(),
        })
    }
}

impl FromPsObject for ErrorCategoryInfo {
    fn from_ps_object(value: &PsValue) -> Option<Self> {
        let obj = as_object(value)?;
        Some(Self {
            category: property_i32(obj, "Category"),
            activity: property_str(obj, "Activity"),
            reason: property_str(obj, "Reason"),
            target_name: property_str(obj, "TargetName"),
            target_type: property_str(obj, "TargetType"),
        })
    }
}

impl FromPsObject for InvocationInfo {
    fn from_ps_object(value: &PsValue) -> Option<Self> {
        let obj = as_object(value)?;
        Some(Self {
            command_name: obj
                .get("MyCommand")
                .and_then(command_name_from_value)
                .or_else(|| property_str(obj, "InvocationName")),
            script_name: property_str(obj, "ScriptName"),
            line_number: property_i32(obj, "ScriptLineNumber"),
            offset_in_line: property_i32(obj, "OffsetInLine"),
            position_message: property_str(obj, "PositionMessage")
                .or_else(|| property_str(obj, "Line")),
        })
    }
}

/// A decoded `WarningRecord`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct WarningRecord {
    pub message: String,
    pub invocation_info: Option<InvocationInfo>,
}

impl FromPsObject for WarningRecord {
    fn from_ps_object(value: &PsValue) -> Option<Self> {
        match value {
            PsValue::String(s) => Some(Self {
                message: s.clone(),
                invocation_info: None,
            }),
            PsValue::Object(obj) => Some(Self {
                message: property_str(obj, "Message").unwrap_or_default(),
                invocation_info: obj
                    .get("InvocationInfo")
                    .and_then(InvocationInfo::from_ps_object),
            }),
            _ => None,
        }
    }
}

/// A decoded `InformationRecord` (PowerShell 5.1+).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct InformationRecord {
    pub message_data: Option<PsValue>,
    pub source: Option<String>,
    pub time_generated: Option<String>,
    pub tags: Vec<String>,
    pub user: Option<String>,
    pub computer: Option<String>,
    pub process_id: Option<i32>,
    pub native_thread_id: Option<i32>,
    pub managed_thread_id: Option<i32>,
}

impl FromPsObject for InformationRecord {
    fn from_ps_object(value: &PsValue) -> Option<Self> {
        if let PsValue::String(s) = value {
            return Some(Self {
                message_data: Some(PsValue::String(s.clone())),
                ..Self::default()
            });
        }
        let obj = as_object(value)?;
        let tags = match obj.get("Tags").map(unwrap_value) {
            Some(PsValue::List(list)) => list
                .iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect(),
            _ => Vec::new(),
        };
        Some(Self {
            message_data: obj.get("MessageData").cloned(),
            source: property_str(obj, "Source"),
            time_generated: property_str(obj, "TimeGenerated"),
            tags,
            user: property_str(obj, "User"),
            computer: property_str(obj, "Computer"),
            process_id: property_i32(obj, "ProcessId"),
            native_thread_id: property_i32(obj, "NativeThreadId"),
            managed_thread_id: property_i32(obj, "ManagedThreadId"),
        })
    }
}

/// A decoded `ProgressRecord`.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProgressRecord {
    pub activity: Option<String>,
    pub activity_id: Option<i32>,
    pub status_description: Option<String>,
    pub current_operation: Option<String>,
    pub parent_activity_id: Option<i32>,
    pub percent_complete: Option<i32>,
    pub seconds_remaining: Option<i32>,
    pub record_type: Option<i32>,
}

impl FromPsObject for ProgressRecord {
    fn from_ps_object(value: &PsValue) -> Option<Self> {
        let obj = as_object(value)?;
        Some(Self {
            activity: property_str(obj, "Activity"),
            activity_id: property_i32(obj, "ActivityId"),
            status_description: property_str(obj, "StatusDescription"),
            current_operation: property_str(obj, "CurrentOperation"),
            parent_activity_id: property_i32(obj, "ParentActivityId"),
            percent_complete: property_i32(obj, "PercentComplete"),
            seconds_remaining: property_i32(obj, "SecondsRemaining"),
            record_type: property_i32(obj, "Type"),
        })
    }
}

/// A decoded `DebugRecord` / `VerboseRecord` — both share the shape of a
/// single `Message` string.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TraceRecord {
    pub message: String,
    pub invocation_info: Option<InvocationInfo>,
}

impl FromPsObject for TraceRecord {
    fn from_ps_object(value: &PsValue) -> Option<Self> {
        match value {
            PsValue::String(s) => Some(Self {
                message: s.clone(),
                invocation_info: None,
            }),
            PsValue::Object(obj) => Some(Self {
                message: property_str(obj, "Message").unwrap_or_default(),
                invocation_info: obj
                    .get("InvocationInfo")
                    .and_then(InvocationInfo::from_ps_object),
            }),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn warning_record_from_string() {
        let v = PsValue::String("careful".into());
        let w = WarningRecord::from_ps_object(&v).unwrap();
        assert_eq!(w.message, "careful");
        assert!(w.invocation_info.is_none());
    }

    #[test]
    fn warning_record_from_object() {
        let obj = PsObject::new().with("Message", PsValue::String("careful".into()));
        let w = WarningRecord::from_ps_object(&PsValue::Object(obj)).unwrap();
        assert_eq!(w.message, "careful");
    }

    #[test]
    fn warning_record_rejects_non_object() {
        assert!(WarningRecord::from_ps_object(&PsValue::I32(7)).is_none());
    }

    #[test]
    fn error_record_decodes_minimal() {
        let obj = PsObject::new()
            .with("Exception", PsValue::String("boom".into()))
            .with(
                "FullyQualifiedErrorId",
                PsValue::String("RuntimeException".into()),
            );
        let rec = ErrorRecord::from_ps_object(&PsValue::Object(obj)).unwrap();
        assert_eq!(
            rec.fully_qualified_error_id.as_deref(),
            Some("RuntimeException")
        );
        assert_eq!(rec.exception.unwrap().message.as_deref(), Some("boom"));
    }

    #[test]
    fn error_record_decodes_rich_exception() {
        let exc = PsObject::new()
            .with("Message", PsValue::String("boom".into()))
            .with_type_names(["System.RuntimeException"]);
        let rec_obj = PsObject::new().with("Exception", PsValue::Object(exc));
        let rec = ErrorRecord::from_ps_object(&PsValue::Object(rec_obj)).unwrap();
        let exc = rec.exception.unwrap();
        assert_eq!(exc.message.as_deref(), Some("boom"));
        assert_eq!(exc.type_name.as_deref(), Some("System.RuntimeException"));
    }

    #[test]
    fn error_record_rejects_non_object() {
        assert!(ErrorRecord::from_ps_object(&PsValue::I32(1)).is_none());
    }

    #[test]
    fn information_record_from_string() {
        let rec = InformationRecord::from_ps_object(&PsValue::String("hi".into())).unwrap();
        assert!(matches!(rec.message_data, Some(PsValue::String(ref s)) if s == "hi"));
    }

    #[test]
    fn information_record_from_object_with_tags() {
        let obj = PsObject::new()
            .with("Source", PsValue::String("Test".into()))
            .with(
                "Tags",
                PsValue::List(vec![
                    PsValue::String("a".into()),
                    PsValue::String("b".into()),
                ]),
            )
            .with("ProcessId", PsValue::I32(9));
        let rec = InformationRecord::from_ps_object(&PsValue::Object(obj)).unwrap();
        assert_eq!(rec.source.as_deref(), Some("Test"));
        assert_eq!(rec.tags, vec!["a".to_string(), "b".to_string()]);
        assert_eq!(rec.process_id, Some(9));
    }

    #[test]
    fn progress_record_decodes() {
        let obj = PsObject::new()
            .with("Activity", PsValue::String("Copying".into()))
            .with("PercentComplete", PsValue::I32(42));
        let rec = ProgressRecord::from_ps_object(&PsValue::Object(obj)).unwrap();
        assert_eq!(rec.activity.as_deref(), Some("Copying"));
        assert_eq!(rec.percent_complete, Some(42));
    }

    #[test]
    fn trace_record_decodes_both_variants() {
        let s = TraceRecord::from_ps_object(&PsValue::String("m".into())).unwrap();
        assert_eq!(s.message, "m");
        let obj = PsObject::new().with("Message", PsValue::String("n".into()));
        let o = TraceRecord::from_ps_object(&PsValue::Object(obj)).unwrap();
        assert_eq!(o.message, "n");
    }

    #[test]
    fn invocation_info_decodes() {
        let obj = PsObject::new()
            .with("MyCommand", PsValue::String("Get-Date".into()))
            .with("ScriptLineNumber", PsValue::I32(3));
        let inv = InvocationInfo::from_ps_object(&PsValue::Object(obj)).unwrap();
        assert_eq!(inv.command_name.as_deref(), Some("Get-Date"));
        assert_eq!(inv.line_number, Some(3));
    }

    #[test]
    fn category_info_decodes() {
        let obj = PsObject::new().with("Activity", PsValue::String("Do".into()));
        let cat = ErrorCategoryInfo::from_ps_object(&PsValue::Object(obj)).unwrap();
        assert_eq!(cat.activity.as_deref(), Some("Do"));
    }

    #[test]
    fn error_record_from_real_clixml_flattened_ms_psrp() {
        let xml = concat!(
            r#"<Obj RefId="0"><TN RefId="0">"#,
            "<T>System.Management.Automation.ErrorRecord</T><T>System.Object</T></TN>",
            "<MS>",
            r#"<Obj N="Exception" RefId="1"><TN RefId="1"><T>System.Exception</T></TN>"#,
            r#"<MS><S N="Message">Cannot find path</S></MS></Obj>"#,
            r#"<S N="FullyQualifiedErrorId">PathNotFound,Microsoft.PowerShell.Commands.GetItemCommand</S>"#,
            r#"<Obj N="ErrorCategory_Category" RefId="2"><TN RefId="2">"#,
            "<T>System.Management.Automation.ErrorCategory</T><T>System.Enum</T></TN>",
            "<ToString>ObjectNotFound</ToString><I32>13</I32></Obj>",
            r#"<S N="ErrorCategory_Activity">Get-Item</S>"#,
            r#"<S N="ErrorCategory_Reason">ItemNotFoundException</S>"#,
            r#"<S N="ErrorCategory_TargetName">C:\missing</S>"#,
            r#"<S N="ErrorCategory_TargetType">String</S>"#,
            r#"<S N="ErrorCategory_Message">ObjectNotFound: (C:\missing:String) [Get-Item]</S>"#,
            r#"<S N="InvocationInfo_MyCommand">Get-Item</S>"#,
            r#"<S N="InvocationInfo_InvocationName">gi</S>"#,
            r#"<S N="InvocationInfo_ScriptName">test.ps1</S>"#,
            r#"<I32 N="InvocationInfo_ScriptLineNumber">4</I32>"#,
            r#"<I32 N="InvocationInfo_OffsetInLine">1</I32>"#,
            r#"<S N="InvocationInfo_PositionMessage">At test.ps1:4 char:1</S>"#,
            r#"<S N="InvocationInfo_Line">Get-Item C:\missing</S>"#,
            r#"<S N="ErrorDetails_ScriptStackTrace">at &lt;ScriptBlock&gt;, test.ps1: line 4</S>"#,
            "</MS></Obj>",
        );
        let values = crate::clixml::parse_clixml(xml).unwrap();
        let rec = ErrorRecord::from_ps_object(&values[0]).unwrap();
        assert_eq!(
            rec.exception.as_ref().and_then(|e| e.message.as_deref()),
            Some("Cannot find path")
        );
        let cat = rec.category.expect("flattened category");
        assert_eq!(cat.category, Some(13));
        assert_eq!(cat.activity.as_deref(), Some("Get-Item"));
        assert_eq!(cat.reason.as_deref(), Some("ItemNotFoundException"));
        assert_eq!(cat.target_name.as_deref(), Some(r"C:\missing"));
        assert_eq!(cat.target_type.as_deref(), Some("String"));

        let inv = rec.invocation_info.expect("flattened invocation info");
        assert_eq!(inv.command_name.as_deref(), Some("Get-Item"));
        assert_eq!(inv.script_name.as_deref(), Some("test.ps1"));
        assert_eq!(inv.line_number, Some(4));
        assert_eq!(inv.offset_in_line, Some(1));
        assert_eq!(
            inv.position_message.as_deref(),
            Some("At test.ps1:4 char:1")
        );
    }

    #[test]
    fn error_record_flattened_fallbacks_message_invocation_name_and_line() {
        let xml = concat!(
            r#"<Obj RefId="0"><MS>"#,
            r#"<S N="ErrorCategory_Message">ObjectNotFound</S>"#,
            r#"<S N="InvocationInfo_InvocationName">Get-ChildItem</S>"#,
            r#"<S N="InvocationInfo_Line">Get-ChildItem /nope</S>"#,
            "</MS></Obj>",
        );
        let values = crate::clixml::parse_clixml(xml).unwrap();
        let rec = ErrorRecord::from_ps_object(&values[0]).unwrap();
        assert_eq!(
            rec.category.as_ref().and_then(|c| c.reason.as_deref()),
            Some("ObjectNotFound")
        );
        let inv = rec.invocation_info.expect("invocation info");
        assert_eq!(inv.command_name.as_deref(), Some("Get-ChildItem"));
        assert_eq!(inv.position_message.as_deref(), Some("Get-ChildItem /nope"));
    }

    #[test]
    fn information_record_from_real_clixml_wrapped_tags() {
        let xml = concat!(
            r#"<Obj RefId="0"><TN RefId="0">"#,
            "<T>System.Management.Automation.InformationRecord</T></TN><MS>",
            r#"<S N="MessageData">hello</S>"#,
            r#"<S N="Source">Write-Host</S>"#,
            r#"<Obj N="Tags" RefId="1"><LST><S>PSHOST</S><S>Custom</S></LST></Obj>"#,
            r#"<DT N="TimeGenerated">2026-01-01T00:00:00.0000000+00:00</DT>"#,
            "</MS></Obj>",
        );
        let values = crate::clixml::parse_clixml(xml).unwrap();
        let rec = InformationRecord::from_ps_object(&values[0]).unwrap();
        assert_eq!(rec.source.as_deref(), Some("Write-Host"));
        assert_eq!(rec.tags, vec!["PSHOST".to_string(), "Custom".to_string()]);
        assert_eq!(
            rec.time_generated.as_deref(),
            Some("2026-01-01T00:00:00.0000000+00:00")
        );
    }

    #[test]
    fn progress_record_from_real_clixml_enum_type() {
        let xml = concat!(
            r#"<Obj RefId="0"><MS>"#,
            r#"<S N="Activity">Copying</S>"#,
            r#"<I32 N="ActivityId">1</I32>"#,
            r#"<S N="StatusDescription">Halfway</S>"#,
            r#"<I32 N="PercentComplete">50</I32>"#,
            r#"<I32 N="SecondsRemaining">10</I32>"#,
            r#"<Obj N="Type" RefId="1"><TN RefId="0">"#,
            "<T>System.Management.Automation.ProgressRecordType</T><T>System.Enum</T></TN>",
            "<ToString>Completed</ToString><I32>1</I32></Obj>",
            "</MS></Obj>",
        );
        let values = crate::clixml::parse_clixml(xml).unwrap();
        let rec = ProgressRecord::from_ps_object(&values[0]).unwrap();
        assert_eq!(rec.activity.as_deref(), Some("Copying"));
        assert_eq!(rec.activity_id, Some(1));
        assert_eq!(rec.status_description.as_deref(), Some("Halfway"));
        assert_eq!(rec.percent_complete, Some(50));
        assert_eq!(rec.seconds_remaining, Some(10));
        assert_eq!(rec.record_type, Some(1));
    }
}
