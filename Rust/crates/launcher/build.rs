#[path = "../../build/release.rs"]
mod release;
use std::{env, process::Command};
fn main() {
    // Keep the observer and updater independent of the desktop DLLs.
    if env::var_os("CARGO_FEATURE_DESKTOP").is_some() {
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
        for dll in [
            "d2d1",
            "dwrite",
            "dxgi",
            "uiautomationcore",
            "shell32",
            "dwmapi",
        ] {
            println!("cargo:rustc-link-arg-bins=/DELAYLOAD:{dll}.dll");
        }
    }
    let icon = "../../../Program/Assets/icon.ico";
    let manifest = "../../../Program/app.manifest";
    for path in [icon, manifest, "../../../.git/HEAD"] {
        println!("cargo:rerun-if-changed={path}");
    }
    println!("cargo:rerun-if-env-changed=LANMINECRAFT_COMMIT");
    let git = |args: &[&str]| {
        Command::new("git")
            .args(args)
            .output()
            .ok()
            .filter(|p| p.status.success())
            .map(|p| String::from_utf8_lossy(&p.stdout).trim().to_string())
    };
    if let Some(reference) = git(&["symbolic-ref", "HEAD"]) {
        println!("cargo:rerun-if-changed=../../../.git/{reference}");
    }
    let commit = env::var("LANMINECRAFT_COMMIT")
        .ok()
        .or_else(|| git(&["rev-parse", "HEAD"]))
        .filter(|v| v.len() == 40 && v.bytes().all(|b| b.is_ascii_hexdigit()))
        .unwrap_or_default();
    assert!(
        env::var_os("CARGO_FEATURE_SELF_UPDATE").is_none() || !commit.is_empty(),
        "Не указан коммит выпуска"
    );
    let version = release::number();
    println!("cargo:rustc-env=LAUNCHER_COMMIT={commit}");
    let mut resource = winresource::WindowsResource::new();
    println!("cargo:rerun-if-changed=../../../Program/Assets/Fonts/OFL.txt");
    println!("cargo:rerun-if-changed=../../build/third-party.zip");
    resource
        .append_rc_content(r#"301 RCDATA "../../../Program/Assets/Fonts/OFL.txt""#)
        .append_rc_content(r#"302 RCDATA "../../build/third-party.zip""#)
        .set_icon(icon)
        .set_manifest_file(manifest)
        .set("CompanyName", "LANMinecraft")
        .set("ProductName", "LANMinecraft")
        .set("FileDescription", "LANMinecraft")
        .set("OriginalFilename", "LANMinecraft.exe")
        .set("InternalName", "LANMinecraft")
        .set("FileVersion", &format!("{version}.0.0.0"))
        .set("ProductVersion", &format!("1.0.{version}+{commit}"))
        .set_version_info(
            winresource::VersionInfo::FILEVERSION,
            u64::from(version) << 48,
        )
        .set_version_info(
            winresource::VersionInfo::PRODUCTVERSION,
            (1 << 48) | (u64::from(version) << 16),
        )
        .compile()
        .unwrap();
}
