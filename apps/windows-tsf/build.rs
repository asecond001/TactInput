use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

fn main() {
    let manifest_dir =
        PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR must be set"));
    let def_path = manifest_dir.join("tactinput_tsf.def");
    println!("cargo:rerun-if-changed={}", def_path.display());
    println!("cargo:rustc-cdylib-link-arg=/DEF:{}", def_path.display());

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let icons_dir = manifest_dir
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("assets")
            .join("icons");
        let icon_files = [
            (1u16, icons_dir.join("tactinput.ico")),
            (101u16, icons_dir.join("mode_zh_light.ico")),
            (102u16, icons_dir.join("mode_en_light.ico")),
            (103u16, icons_dir.join("mode_zh_dark.ico")),
            (104u16, icons_dir.join("mode_en_dark.ico")),
        ];
        for (_, p) in &icon_files {
            println!("cargo:rerun-if-changed={}", p.display());
        }
        if let Some(res_path) = compile_tsf_res(&icon_files) {
            println!("cargo:rustc-cdylib-link-arg={}", res_path.display());
        }
    }
}

fn compile_tsf_res(icons: &[(u16, PathBuf)]) -> Option<PathBuf> {
    if icons.iter().any(|(_, p)| !p.is_file()) {
        return None;
    }
    let rc_exe = find_rc_exe()?;
    let out_dir = PathBuf::from(env::var("OUT_DIR").ok()?);
    let rc_file = out_dir.join("tsf_resources.rc");
    let res_file = out_dir.join("tsf_resources.res");

    let major = env::var("CARGO_PKG_VERSION_MAJOR").unwrap_or_else(|_| "0".into());
    let minor = env::var("CARGO_PKG_VERSION_MINOR").unwrap_or_else(|_| "7".into());
    let patch = env::var("CARGO_PKG_VERSION_PATCH").unwrap_or_else(|_| "0".into());
    let ver_str = env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "0.9.2".into());

    let mut rc_content = String::new();
    for (id, path) in icons {
        let escaped = path.to_string_lossy().replace('\\', "/");
        rc_content.push_str(&format!("{id} ICON \"{escaped}\"\n"));
    }
    rc_content.push_str(&format!(
        r#"
STRINGTABLE
BEGIN
  102 "TactInput 拼音输入法"
END

1 VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x2L
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "TactInput"
      VALUE "FileDescription", "TactInput Pure-Offline Windows TSF Input Method"
      VALUE "FileVersion", "{ver_str}"
      VALUE "OriginalFilename", "tactinput_tsf.dll"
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
    ));

    fs::write(&rc_file, rc_content).ok()?;
    let status = Command::new(rc_exe)
        .args(["/nologo", "/c", "65001", "/fo"])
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
