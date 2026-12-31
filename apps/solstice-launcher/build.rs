use std::env;
use std::path::PathBuf;

fn limit_imports_to_system32() {
    let target_os = env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    let target_env = env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();
    if target_os == "windows" && target_env == "msvc" {
        // Load static imports strictly from System32 so staging Solstice-Launcher.exe
        // inside darner-run\ beside game/mod proxy DLLs (winmm.dll, dxgi.dll) never sideloads them.
        println!("cargo:rustc-link-arg-bin=Solstice-Launcher=/DEPENDENTLOADFLAG:0x800");
    }
}

fn main() {
    let manifest_dir = PathBuf::from(env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let icon_path = manifest_dir.join("../../darner/darner.ico");
    println!("cargo:rerun-if-changed={}", icon_path.display());

    limit_imports_to_system32();

    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        let mut res = tauri_winres::WindowsResource::new();
        if icon_path.is_file() {
            res.set_icon(icon_path.to_str().expect("UTF-8 icon path"));
        }
        res.set("ProductName", "Solstice VI Launcher")
            .set("FileDescription", "Solstice VI — Native Desktop Launcher & Studio")
            .set("OriginalFilename", "Solstice-Launcher.exe")
            .set("InternalName", "Solstice-Launcher")
            .set("CompanyName", "Solstice VI")
            .set("LegalCopyright", "GPL-3.0-or-later");
        res.compile().expect("failed to compile Windows resources for Solstice-Launcher.exe");
    }
}
