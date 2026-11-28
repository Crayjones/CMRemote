//! Compiles the C shim against the project SDK's FreeRDP 3 and LibVNCClient
//! (the same libraries the Qt build links; `.dev/<platform>/prefix`).
use std::{env, path::PathBuf};

fn main() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let prefix = env::var("RM_NATIVE_PREFIX").map(PathBuf::from).unwrap_or_else(|_| {
        manifest.join("../../../.dev").join(if cfg!(target_os = "macos") { "macos" } else { "linux" }).join("prefix")
    });
    let include = prefix.join("include");
    let lib = prefix.join("lib");
    println!("cargo:rerun-if-env-changed=RM_NATIVE_PREFIX");
    println!("cargo:rerun-if-changed=shim/rdp_shim.c");
    println!("cargo:rerun-if-changed=shim/remote_shim.h");
    println!("cargo:rerun-if-changed=shim/vnc_shim.c");
    cc::Build::new()
        .file("shim/rdp_shim.c")
        .file("shim/vnc_shim.c")
        .include(include.join("freerdp3"))
        .include(include.join("winpr3"))
        .include(&include)
        .warnings(true)
        // FreeRDP 3.32 headers mark their own structs deprecated.
        .flag_if_supported("-Wno-deprecated-declarations")
        .compile("cmremote_remote_shim");
    println!("cargo:rustc-link-search=native={}", lib.display());
    // freerdp-client3: the client channel loader and its static channel add-ins (Qt links it too).
    for library in ["freerdp-client3", "freerdp3", "winpr3", "ssl", "crypto", "z"] {
        println!("cargo:rustc-link-lib=dylib={library}");
    }
    println!("cargo:rustc-link-lib=static=vncclient");
    // The SDK's dylibs use @rpath install names. Binaries add the rpath from
    // DEP_CMREMOTE_REMOTE_SHIM_LIB (link args do not propagate from a library).
    println!("cargo:lib={}", lib.display());
    println!("cargo:rustc-link-arg=-Wl,-rpath,{}", lib.display());
}
