use std::path::PathBuf;

fn main() {
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"));
    let manifest_path = manifest_dir.join("tactinput-setup.manifest");
    println!("cargo:rerun-if-changed={}", manifest_path.display());

    // Embed Per-Monitor-V2 DPI + Common Controls v6 + asInvoker application manifest
    // directly into the `tactinput-setup.exe` binary via MSVC link.exe.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=tactinput-setup=/MANIFEST:EMBED");
        println!(
            "cargo:rustc-link-arg-bin=tactinput-setup=/MANIFESTINPUT:{}",
            manifest_path.display()
        );
    }
}
