use remotemanager_core::{Core, bridge::{ffi::WinrmTarget, normalize_winrm_target}};
use serde_json::{json, Value};

const FOLDER: &str = "1897a1fb-b702-45e9-bcae-884f59cc66c7";
const CHILD: &str = "e6683f1f-4e06-4200-9a17-89cd30c68b12";
fn profile(id: &str, kind: &str, parent: Value, overrides: Value) -> Value {
    json!({"id":id,"name":"WinRM fixture","kind":kind,"parent":parent,"overrides":overrides})
}
fn document(profiles: Vec<Value>) -> String { json!({"schema_version":2,"profiles":profiles}).to_string() }
fn target(host: &str, port: u16, username: &str, domain: &str) -> WinrmTarget {
    WinrmTarget { host: host.into(), port, username: username.into(), domain: domain.into(), https: true }
}

#[test]
fn http_is_the_default_and_the_port_follows_the_setting() {
    let mut core = Core::detached();
    let effective = |core: &Core| -> Value { serde_json::from_str::<Value>(&core.snapshot().unwrap()).unwrap()["profiles"][1]["effective"].clone() };
    let folder = profile(FOLDER, "folder", Value::Null, json!({"protocol":"winrm", "host":"localhost"}));
    core.load_document(&document(vec![folder, profile(CHILD, "connection", json!(FOLDER), json!({}))])).unwrap();
    assert_eq!(effective(&core)["winrm_https"], false); assert_eq!(effective(&core)["port"], 5985); assert_eq!(effective(&core)["sources"]["winrm_https"], "default");
    let folder = profile(FOLDER, "folder", Value::Null, json!({"protocol":"winrm", "host":"localhost", "winrm_https":true}));
    core.load_document(&document(vec![folder.clone(), profile(CHILD, "connection", json!(FOLDER), json!({}))])).unwrap();
    assert_eq!(effective(&core)["winrm_https"], true); assert_eq!(effective(&core)["port"], 5986); assert_eq!(effective(&core)["sources"]["winrm_https"], FOLDER);
    let session = core.open_session(CHILD, false).unwrap();
    assert_eq!((session.protocol.as_str(), session.port, session.winrm_https), ("winrm", 5986, true)); core.close_session(&session.id);
    core.load_document(&document(vec![folder, profile(CHILD, "connection", json!(FOLDER), json!({"winrm_https":false, "port":15985}))])).unwrap();
    assert_eq!(effective(&core)["winrm_https"], false); assert_eq!(effective(&core)["port"], 15985);
    let stored = core.stored_document().unwrap(); let mut reopened = Core::detached(); reopened.load_document(&stored).unwrap(); assert_eq!(reopened.stored_document().unwrap(), stored);
    assert!(core.load_document(&document(vec![profile(CHILD, "connection", Value::Null, json!({"protocol":"winrm", "winrm_https":"no"}))])).is_err());
}

#[test]
fn a_session_is_a_keyboard_terminal_with_a_windows_account() {
    let mut core = Core::detached();
    core.load_document(&document(vec![profile(CHILD, "connection", Value::Null, json!({"protocol":"winrm", "host":"localhost", "username":"someone", "domain":"EXAMPLE"}))])).unwrap();
    let session = core.open_session(CHILD, false).unwrap();
    assert!(session.keyboard && !session.graphical && !session.mouse && !session.clipboard && session.resize);
    assert_eq!((session.username.as_str(), session.domain.as_str()), ("someone", "EXAMPLE")); core.close_session(&session.id);
}

#[test]
fn temporary_targets_are_normalized_checked_and_never_saved() {
    let mut core = Core::detached(); core.load_document(&document(vec![])).unwrap(); let before = core.stored_document().unwrap();
    for (host, title) in [("SERVER.Example", "server.example:5986"), ("2001:0db8::1", "[2001:db8::1]:5986")] {
        let target = target(host, 5986, "EXAMPLE\\someone", ""); let normalized = normalize_winrm_target(&target).unwrap();
        let session = core.open_temporary_winrm_session(&target, false).unwrap();
        assert_eq!((&session.host, session.title.as_str(), session.winrm_https), (&normalized.host, title, true)); core.close_session(&session.id);
    }
    for bad in [target("", 5986, "", ""), target("host", 0, "", ""), target("http://host/wsman", 5986, "", ""), target("user:private-value@host", 5986, "", ""), target("host", 5986, "EXAMPLE\\someone", "OTHER")] {
        assert!(normalize_winrm_target(&bad).is_err()); let error = core.open_temporary_winrm_session(&bad, false).err().unwrap(); assert!(!error.contains("private-value"));
    }
    assert_eq!(core.session_count(), 0); assert_eq!(core.stored_document().unwrap(), before);
}
