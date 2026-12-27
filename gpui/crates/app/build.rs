//! Build script: rpath for the protocol dylibs, and the Config grid's field
//! table and help texts read verbatim from the Qt sources (app/ProfileEditor.cpp,
//! app/ConfigDescriptions.h), so labels and help can never drift from Qt.
use std::{env, fs, path::PathBuf};

fn literals(line: &str) -> (Vec<String>, Vec<bool>) {
    let (mut strings, mut flags) = (Vec::new(), Vec::new());
    let mut rest = line;
    loop {
        let quote = rest.find('"');
        let flag = ["true", "false"].iter().filter_map(|w| rest.find(w).map(|i| (i, *w))).min();
        match (quote, flag) {
            (Some(q), f) if f.is_none_or(|(i, _)| q < i) => {
                let end = rest[q + 1..].find('"').unwrap() + q + 1;
                strings.push(rest[q + 1..end].to_string());
                rest = &rest[end + 1..];
            }
            (_, Some((i, word))) => {
                flags.push(word == "true");
                rest = &rest[i + word.len()..];
            }
            _ => return (strings, flags),
        }
    }
}

fn table(source: &str, start: &str, name: &str) -> String {
    let body = &source[source.find(start).unwrap_or_else(|| panic!("{start} not found"))..];
    let body = &body[..body.find("\n};").unwrap()];
    let mut out = format!("pub static {name}: &[Field] = &[\n");
    for line in body.lines().map(str::trim).filter(|l| l.starts_with("{\"")) {
        let (s, f) = literals(line);
        let protocol = s.get(5).map(|p| format!("Some({p:?})")).unwrap_or("None".into());
        out.push_str(&format!(
            "    Field {{ key: {:?}, label: {:?}, category: {:?}, kind: {:?}, help: {:?}, inherited: {}, protocol: {protocol} }},\n",
            s[0], s[1], s[2], s[3], s[4], f[0]
        ));
    }
    out + "];\n"
}

fn main() {
    // The protocol libraries are @rpath dylibs in the project SDK.
    if let Ok(lib) = env::var("DEP_CMREMOTE_REMOTE_SHIM_LIB") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{lib}");
    }
    let app = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap()).join("../../../app").canonicalize().unwrap();
    let editor = fs::read_to_string(app.join("ProfileEditor.cpp")).unwrap();
    let descriptions = fs::read_to_string(app.join("ConfigDescriptions.h")).unwrap();
    println!("cargo:rerun-if-changed={}", app.join("ProfileEditor.cpp").display());
    println!("cargo:rerun-if-changed={}", app.join("ConfigDescriptions.h").display());
    let mut out = table(&editor, "const std::vector<Field> documentFields{", "DOCUMENT_FIELDS");
    out += &table(&editor, "const std::vector<Field> fields = {", "FIELDS");
    out += "pub static DESCRIPTIONS: &[(&str, &str)] = &[\n";
    let body = &descriptions[descriptions.find("descriptions[] = {").unwrap()..];
    for line in body[..body.find("};").unwrap()].lines().map(str::trim).filter(|l| l.starts_with("{\"")) {
        let (s, _) = literals(line);
        out += &format!("    ({:?}, {:?}),\n", s[0], s[2]);
    }
    out += "];\n";
    fs::write(PathBuf::from(env::var("OUT_DIR").unwrap()).join("config_fields.rs"), out).unwrap();
}
