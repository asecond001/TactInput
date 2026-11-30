use std::env;
use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-changed=TactInput.exe.manifest");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "windows" && target_env == "msvc" {
        let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        let manifest_path = manifest_dir.join("TactInput.exe.manifest");

        // Embed Per-Monitor-V2 DPI + Common Controls v6 + asInvoker UAC manifest
        // directly into TactInput.exe via MSVC linker without external crates.
        println!("cargo:rustc-link-arg-bin=TactInput=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=TactInput=/MANIFESTUAC:NO");
        println!(
            "cargo:rustc-link-arg-bin=TactInput=/MANIFESTINPUT:{}",
            manifest_path.display()
        );
    }
}
