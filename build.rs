//! Embed the Windows application manifest at build time.
//!
//! The default manifest from `embed-manifest` declares the Common
//! Controls v6 dependency (required for alpha-channel imagelist icons
//! and themed controls — without it the process falls back to
//! Common Controls v5 behaviour and icon transparency breaks),
//! Per-Monitor-V2 DPI awareness (matching the runtime
//! `SetProcessDpiAwarenessContext` call), long-path awareness and
//! as-invoker execution. Supported-OS is declared as Windows 10,
//! whose compatibility GUID also covers Windows 11.

use std::path::PathBuf;

use embed_manifest::manifest::{DpiAwareness, ExecutionLevel, SupportedOS};
use embed_manifest::{embed_manifest, new_manifest};

fn main() {
    if std::env::var_os("CARGO_CFG_WINDOWS").is_some() {
        let manifest = new_manifest("TrayStart.TrayStart")
            .supported_os(SupportedOS::Windows10..=SupportedOS::Windows10)
            .dpi_awareness(DpiAwareness::PerMonitorV2)
            .requested_execution_level(ExecutionLevel::AsInvoker);
        embed_manifest(manifest).expect("unable to embed manifest");
        embed_resources();
    }
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=assets/tray.ico");
}

/// Compile `assets/tray.ico` + version info into a `.res` with the
/// Windows SDK resource compiler and link it into the binary.
/// (No RT_MANIFEST here — embed-manifest handles that separately.)
fn embed_resources() {
    use std::path::PathBuf;
    use std::process::Command;

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR not set"));
    let manifest_dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR not set"));
    let icon_path = manifest_dir.join("assets").join("tray.ico");
    assert!(
        icon_path.is_file(),
        "application icon missing: {icon_path:?}"
    );

    let version = std::env::var("CARGO_PKG_VERSION").unwrap_or_else(|_| "1.0.12".into());
    let mut nums: Vec<u32> = version.split('.').filter_map(|p| p.parse().ok()).collect();
    while nums.len() < 3 {
        nums.push(0);
    }
    let (major, minor, patch) = (nums[0], nums[1], nums[2]);

    // Forward slashes: rc.exe treats backslash sequences (\t, \a...)
    // in quoted paths as string escapes and mangles absolute paths.
    let icon_rc_path = icon_path.to_string_lossy().replace('\\', "/");
    let rc_text = format!(
        r#"#include <windows.h>
1 ICON "{icon}"
VS_VERSION_INFO VERSIONINFO
FILEVERSION {major},{minor},{patch},0
PRODUCTVERSION {major},{minor},{patch},0
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS 0x40004L
FILETYPE 0x1L
FILESUBTYPE 0x0L
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904B0"
        BEGIN
            VALUE "CompanyName", "TrayStart\0"
            VALUE "FileDescription", "TrayStart - native Windows system tray application launcher\0"
            VALUE "FileVersion", "{version}.0\0"
            VALUE "InternalName", "TrayStart\0"
            VALUE "OriginalFilename", "TrayStart.exe\0"
            VALUE "ProductName", "TrayStart\0"
            VALUE "ProductVersion", "{version}.0\0"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#,
        icon = icon_rc_path,
        version = version,
    );
    let rc_path = out_dir.join("tray.rc");
    let res_path = out_dir.join("tray.res");
    std::fs::write(&rc_path, rc_text).expect("failed to write .rc file");

    let rc_exe = find_rc_exe().expect(
        "rc.exe not found: install the Windows SDK (rc.exe under Windows Kits\\10\\bin\\*\\x64)",
    );
    // rc.exe needs the SDK include dirs relative to its own location:
    // ...\Windows Kits\10\bin\<version>\x64\rc.exe -> ...\Include\<version>\{um,shared}
    let mut cmd = Command::new(&rc_exe);
    cmd.arg("/fo").arg(&res_path);
    if let (Some(x64_dir), Some(version_dir)) =
        (rc_exe.parent(), rc_exe.parent().and_then(|p| p.parent()))
    {
        let _ = x64_dir;
        let kits_root = version_dir
            .parent()
            .and_then(|p| p.parent())
            .map(|p| p.to_path_buf());
        if let Some(root) = kits_root {
            let version_name = version_dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            for sub in ["um", "shared"] {
                let inc = root.join("Include").join(&version_name).join(sub);
                if inc.is_dir() {
                    cmd.arg(format!("/I{}", inc.display()));
                }
            }
        }
    }
    let status = cmd
        .arg(&rc_path)
        .current_dir(&manifest_dir)
        .status()
        .expect("failed to run rc.exe");
    assert!(status.success(), "rc.exe failed with {status}");
    println!("cargo:rustc-link-arg={}", res_path.display());
}

fn find_rc_exe() -> Option<PathBuf> {
    use std::path::PathBuf;
    let kits_root = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"))
        .join("Windows Kits")
        .join("10")
        .join("bin");
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&kits_root) {
        for entry in entries.flatten() {
            candidates.push(entry.path().join("x64").join("rc.exe"));
        }
    }
    candidates.sort();
    candidates.into_iter().rev().find(|p| p.is_file())
}
