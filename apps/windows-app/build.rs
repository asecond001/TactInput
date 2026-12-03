use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=TactInput.exe.manifest");

    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    if target_os == "windows" && target_env == "msvc" {
        let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
        let manifest_path = manifest_dir.join("TactInput.exe.manifest");
        let icon_path = manifest_dir
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("assets")
            .join("icons")
            .join("tactinput.ico");
        println!("cargo:rerun-if-changed={}", icon_path.display());

        // Embed Per-Monitor-V2 DPI + Common Controls v6 + asInvoker UAC manifest
        // directly into TactInput.exe via MSVC linker without external crates.
        println!("cargo:rustc-link-arg-bin=TactInput=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-bin=TactInput=/MANIFESTUAC:NO");
        println!(
            "cargo:rustc-link-arg-bin=TactInput=/MANIFESTINPUT:{}",
            manifest_path.display()
        );

        if let Some(res_path) = compile_win32_res(
            &icon_path,
            "TactInput Desktop Client",
            "TactInput.exe",
            false,
        ) {
            println!("cargo:rustc-link-arg-bin=TactInput={}", res_path.display());
        }
    }
}

fn compile_win32_res(
    icon_path: &Path,
    description: &str,
    original_name: &str,
    is_dll: bool,
) -> Option<PathBuf> {
    if !icon_path.is_file() {
        return None;
    }
    let rc_exe = find_rc_exe()?;
    let out_dir = PathBuf::from(env::var("OUT_DIR").ok()?);
    let rc_file = out_dir.join("app_resources.rc");
    let res_file = out_dir.join("app_resources.res");

    let major = env::var("CARGO_PKG_VERSION_MAJOR").unwrap_or_else(|_| "0".into());
    let minor = env::var("CARGO_PKG_VERSION_MINOR").unwrap_or_else(|_| "7".into());
    let patch = env::var("CARGO_PKG_VERSION_PATCH").unwrap_or_else(|_| "0".into());
    let ver_str = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.7.0".into());
    let file_type = if is_dll { "0x2L" } else { "0x1L" };
    let icon_escaped = icon_path.to_string_lossy().replace('\\', "/");

    let rc_content = format!(
        r#"1 ICON "{icon_escaped}"

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE {file_type}
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "TactInput"
      VALUE "FileDescription", "{description}"
      VALUE "FileVersion", "{ver_str}"
      VALUE "OriginalFilename", "{original_name}"
      VALUE "ProductName", "TactInput"
      VALUE "ProductVersion", "{ver_str}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x0409, 1200
  END
END
"#
    );

    fs::write(&rc_file, rc_content).ok()?;
    let status = Command::new(rc_exe)
        .args(["/nologo", "/fo"])
        .arg(&res_file)
        .arg(&rc_file)
        .status()
        .ok()?;
    if status.success() && res_file.is_file() {
        Some(res_file)
    } else {
        None
    }
}

fn find_rc_exe() -> Option<PathBuf> {
    if let Ok(path_var) = env::var("PATH") {
        for dir in env::split_paths(&path_var) {
            let cand = dir.join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    let arch = if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("x86") {
        "x86"
    } else if env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") {
        "arm64"
    } else {
        "x64"
    };
    let pf86 = env::var("ProgramFiles(x86)").unwrap_or_else(|_| r"C:\Program Files (x86)".into());
    let kits_bin = PathBuf::from(pf86).join(r"Windows Kits\10\bin");
    if let Ok(entries) = fs::read_dir(&kits_bin) {
        let mut versions: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        versions.sort();
        versions.reverse();
        for ver_dir in versions {
            let cand = ver_dir.join(arch).join("rc.exe");
            if cand.is_file() {
                return Some(cand);
            }
        }
    }
    None
}
