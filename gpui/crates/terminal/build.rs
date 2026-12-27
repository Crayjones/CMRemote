//! Compiles the libvterm shim against the project SDK's libvterm 0.3.3 (the
//! library the Qt build links; `.dev/<platform>/prefix`).
use std::{env, path::PathBuf};

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let prefix = env::var("RM_NATIVE_PREFIX").map(PathBuf::from).unwrap_or_else(|_| {
        manifest.join("../../../.dev").join(if cfg!(target_os = "macos") { "macos" } else { "linux" }).join("prefix")
    });
    println!("cargo:rerun-if-env-changed=RM_NATIVE_PREFIX");
    println!("cargo:rerun-if-changed=shim/terminal_shim.c");
    println!("cargo:rerun-if-changed=shim/terminal_shim.h");
    cc::Build::new().file("shim/terminal_shim.c").include(prefix.join("include")).warnings(true).compile("cmremote_terminal_shim");
    println!("cargo:rustc-link-search=native={}", prefix.join("lib").display());
    println!("cargo:rustc-link-lib=static=vterm");
}
