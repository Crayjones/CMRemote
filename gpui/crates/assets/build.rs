//! Embeds the same image files the Qt build uses, byte for byte, under the
//! same resource paths: the aliases of app/ui/preview-icons.qrc and
//! app/ui/branding.qrc (so `original/Connection.ico` is mRemoteNG.ico, as in Qt).
//! The curated set and its hashes are governed by vendor/mremoteng-assets/manifest.json.
//! `qt-style/` holds pixmaps Qt's style draws at runtime (no file in the Qt tree), saved
//! from the Qt reference by the parity driver's `icon-of` at 16 px, 2x, and the source
//! sizes of QCommonStyle's SP_MessageBoxQuestion (`icon-sources question`).
use std::{env, fs, path::PathBuf};

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let ui = manifest.join("../../../app/ui").canonicalize().unwrap();
    let mut table = String::from("pub static FILES: &[(&str, &[u8])] = &[\n");
    for qrc in ["preview-icons.qrc", "branding.qrc"] {
        let path = ui.join(qrc);
        println!("cargo:rerun-if-changed={}", path.display());
        let text = fs::read_to_string(&path).unwrap();
        let mut prefix = String::new();
        for line in text.lines().map(str::trim) {
            if let Some(rest) = line.strip_prefix("<qresource prefix=\"/") {
                prefix = rest.split('"').next().unwrap().to_string();
            } else if let Some(rest) = line.strip_prefix("<file alias=\"") {
                let (alias, rest) = rest.split_once("\">").unwrap();
                let source = ui.join(rest.strip_suffix("</file>").unwrap()).canonicalize().unwrap();
                println!("cargo:rerun-if-changed={}", source.display());
                table.push_str(&format!("    ({:?}, include_bytes!({:?})),\n", format!("{prefix}/{alias}"), source.display().to_string()));
            }
        }
    }
    let style = manifest.join("qt-style");
    println!("cargo:rerun-if-changed={}", style.display());
    let mut files: Vec<PathBuf> = fs::read_dir(&style).unwrap().map(|e| e.unwrap().path()).collect();
    files.sort();
    for source in files {
        let name = source.file_name().unwrap().to_string_lossy().to_string();
        table.push_str(&format!("    ({:?}, include_bytes!({:?})),\n", format!("qt-style/{name}"), source.canonicalize().unwrap().display().to_string()));
    }
    table.push_str("];\n");
    fs::write(PathBuf::from(env::var("OUT_DIR").unwrap()).join("files.rs"), table).unwrap();
}
