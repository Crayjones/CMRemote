fn main() {
    // The protocol libraries are @rpath dylibs in the project SDK.
    if let Ok(lib) = std::env::var("DEP_CMREMOTE_REMOTE_SHIM_LIB") {
        println!("cargo:rustc-link-arg=-Wl,-rpath,{lib}");
    }
}
