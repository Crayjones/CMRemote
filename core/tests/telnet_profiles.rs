use remotemanager_core::{Core, bridge::{ffi::TelnetTarget, normalize_telnet_target}};
use serde_json::{json, Value};

const FOLDER: &str = "1897a1fb-b702-45e9-bcae-884f59cc66c7";
const CHILD: &str = "e6683f1f-4e06-4200-9a17-89cd30c68b12";
fn profile(id: &str, kind: &str, parent: Value, overrides: Value) -> Value {
    json!({"id":id,"name":"Telnet fixture","kind":kind,"parent":parent,"overrides":overrides})
}
fn document(profiles: Vec<Value>) -> String { json!({"schema_version":2,"profiles":profiles}).to_string() }

#[test]
fn an_inherited_account_is_kept_but_never_part_of_the_session() {
    // RDP would refuse this combination of a qualified user name and a domain.
    let folder = profile(FOLDER, "folder", Value::Null, json!({"host":"localhost", "username":"someone@example.test", "domain":"EXAMPLE"}));
    for protocol in ["telnet", "raw"] {
        let mut core = Core::detached();
        core.load_document(&document(vec![profile(FOLDER, "folder", Value::Null, json!({"protocol":protocol, "host":"localhost", "username":"someone@example.test", "domain":"EXAMPLE"})), profile(CHILD, "connection", json!(FOLDER), json!({}))])).unwrap();
        let session = core.open_session(CHILD, false).unwrap();
        assert_eq!((session.protocol.as_str(), session.port, session.username.as_str(), session.domain.as_str()), (protocol, 23, "", ""));
        assert!(session.keyboard && session.resize && !session.graphical && !session.mouse && !session.clipboard); core.close_session(&session.id);
        let stored = core.stored_document().unwrap(); assert!(stored.contains("someone@example.test"));
        let mut reopened = Core::detached(); reopened.load_document(&stored).unwrap(); assert_eq!(reopened.stored_document().unwrap(), stored);
    }
    assert!(Core::detached().load_document(&document(vec![folder])).is_err());
}

#[test]
fn local_echo_is_on_until_turned_off() {
    let mut core = Core::detached();
    for (setting, expected) in [(json!({}), true), (json!({"local_echo":false}), false), (json!({"local_echo":true}), true)] {
        core.load_document(&document(vec![profile(FOLDER, "folder", Value::Null, json!({"protocol":"raw", "host":"localhost", "local_echo":true})), profile(CHILD, "connection", json!(FOLDER), setting)])).unwrap();
        let session = core.open_session(CHILD, false).unwrap(); assert_eq!(session.local_echo, expected); core.close_session(&session.id);
    }
    assert!(core.load_document(&document(vec![profile(CHILD, "connection", Value::Null, json!({"protocol":"raw", "local_echo":"no"}))])).is_err());
}

#[test]
fn temporary_targets_are_normalized_checked_and_never_saved() {
    let mut core = Core::detached(); core.load_document(&document(vec![])).unwrap(); let before = core.stored_document().unwrap();
    for (host, raw, title) in [("SWITCH.Example", false, "switch.example:23"), ("2001:0db8::1", true, "[2001:db8::1]:23")] {
        let target = TelnetTarget { host: host.into(), port: 23, raw, local_echo: false }; let normalized = normalize_telnet_target(&target).unwrap();
        let session = core.open_temporary_telnet_session(&target, false).unwrap();
        assert_eq!((&session.host, session.title.as_str(), session.protocol.as_str(), session.local_echo), (&normalized.host, title, if raw { "raw" } else { "telnet" }, false)); core.close_session(&session.id);
    }
    for (host, port) in [("", 23), ("host", 0), ("telnet://host", 23), ("user:private-value@host", 23)] {
        let bad = TelnetTarget { host: host.into(), port, raw: false, local_echo: true };
        assert!(normalize_telnet_target(&bad).is_err()); assert!(!core.open_temporary_telnet_session(&bad, false).err().unwrap().contains("private-value"));
    }
    assert_eq!(core.session_count(), 0); assert_eq!(core.stored_document().unwrap(), before);
}
