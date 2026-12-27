//! Launching shortcuts with original `.lnk` semantics preserved.
//!
//! Routing (decided per shortcut, see `make_plan`):
//! - **CreateProcess fast path** — only for shortcuts whose target
//!   resolves to an existing `.exe`/`.com` file and which do not
//!   request elevation. Arguments, working directory, and the link's
//!   stored show command are preserved. This path avoids a measured
//!   per-launch handle retention in in-process `ShellExecuteExW`
//!   (~113 kernel handles retained per launch on this system,
//!   verified 2026-12-26; popup-only cycles were handle-flat).
//! - **ShellExecuteExW fallback** — elevated shortcuts (UAC prompt
//!   via the shell; TrayStart itself is never elevated), non-file
//!   targets (protocols, shell namespaces, App Execution Aliases
//!   that don't resolve to a file), non-PE targets (.bat/.cmd/.msi),
//!   and missing targets. Fallback launches may retain shell
//!   infrastructure handles one-time per handler type.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION, STARTF_USESHOWWINDOW, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use crate::error::{AppError, Result};
use crate::icons::{wide_path, wide_str};
use crate::shortcuts;

fn is_lnk(path: &Path) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().eq_ignore_ascii_case("lnk"))
        .unwrap_or(false)
}

fn is_exe_or_com(path: &Path) -> bool {
    path.extension()
        .map(|e| {
            let e = e.to_string_lossy();
            e.eq_ignore_ascii_case("exe") || e.eq_ignore_ascii_case("com")
        })
        .unwrap_or(false)
}

enum Plan {
    CreateProcess {
        target: PathBuf,
        arguments: String,
        working_dir: String,
        show_cmd: i32,
    },
    Shell(&'static str),
}

fn make_plan(path: &Path) -> Plan {
    if is_lnk(path) {
        // Elevated shortcuts keep full shell semantics (UAC consent
        // brokered by the shell; TrayStart itself stays unelevated).
        if let Some(flags) = shortcuts::lnk_header_flags(path)
            && shortcuts::lnk_is_elevated(flags)
        {
            return Plan::Shell("elevated shortcut");
        }
        if let Ok(props) = shortcuts::get_lnk_properties(path)
            && let Some(target) = props
                .target
                .filter(|t| t.is_absolute() && t.is_file() && is_exe_or_com(t))
        {
            return Plan::CreateProcess {
                target,
                arguments: props.arguments,
                working_dir: props.working_dir,
                show_cmd: props.show_cmd,
            };
        }
        Plan::Shell("unresolvable or non-executable target")
    } else if path.is_file() && is_exe_or_com(path) {
        Plan::CreateProcess {
            target: path.to_path_buf(),
            arguments: String::new(),
            working_dir: path
                .parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
            show_cmd: 1,
        }
    } else {
        Plan::Shell("non-file target")
    }
}

pub fn launch(path: &Path, hwnd: HWND) -> Result<()> {
    // Managed shortcut file itself missing: fail with our own error
    // instead of letting ShellExecuteExW pop Windows' generic
    // "cannot find" dialog (also keeps tests dialog-free).
    if !path.is_file() {
        return Err(AppError::Message(format!(
            "Shortcut file not found: {}",
            path.display()
        )));
    }
    match make_plan(path) {
        Plan::CreateProcess {
            target,
            arguments,
            working_dir,
            show_cmd,
        } => {
            crate::dbglog::log(&format!(
                "launch plan=create-process target={} show_cmd={show_cmd}",
                target.display()
            ));
            match create_process_launch(&target, &arguments, &working_dir, show_cmd) {
                Ok(()) => Ok(()),
                Err(e) => {
                    // e.g. ERROR_ELEVATION_REQUIRED for a target whose
                    // own manifest demands admin: let the shell broker
                    // the UAC prompt instead of failing outright.
                    crate::dbglog::log(&format!(
                        "launch create-process failed ({e}); falling back to ShellExecuteExW"
                    ));
                    shell_execute(path, hwnd)
                }
            }
        }
        Plan::Shell(reason) => {
            crate::dbglog::log(&format!("launch plan=shell-fallback ({reason})"));
            shell_execute(path, hwnd)
        }
    }
}

/// Open a URL with its associated handler (browser/Steam) via the
/// shell. Used for the About dialog's GitHub link.
pub fn open_url(url: &str, hwnd: HWND) -> Result<()> {
    let file = wide_str(url);
    let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: 0,
        hwnd,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR::null(),
        lpDirectory: PCWSTR::null(),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: strings are NUL-terminated and outlive the call.
    unsafe { ShellExecuteExW(&mut sei) }?;
    if !sei.hProcess.is_invalid() {
        // SAFETY: handle returned by ShellExecuteExW, ours to close.
        unsafe {
            let _ = CloseHandle(sei.hProcess);
        }
    }
    Ok(())
}

fn create_process_launch(
    target: &Path,
    arguments: &str,
    working_dir: &str,
    show_cmd: i32,
) -> Result<()> {
    let target_w = wide_path(target);
    let mut cmdline_text = format!("\"{}\"", target.display());
    if !arguments.trim().is_empty() {
        cmdline_text.push(' ');
        cmdline_text.push_str(arguments);
    }
    let mut cmdline = wide_str(&cmdline_text);
    let cwd_text: String = if working_dir.trim().is_empty() {
        target
            .parent()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_default()
    } else {
        working_dir.to_string()
    };
    let cwd_w = wide_str(&cwd_text);

    // Preserve the link's stored show state (SW_*); invalid values
    // fall back to SW_SHOWNORMAL.
    let show_window: u16 = if (0..=11).contains(&show_cmd) {
        show_cmd as u16
    } else {
        SW_SHOWNORMAL.0 as u16
    };
    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        dwFlags: STARTF_USESHOWWINDOW,
        wShowWindow: show_window,
        ..Default::default()
    };
    let mut process_info = PROCESS_INFORMATION::default();

    // SAFETY: strings are NUL-terminated and borrowed for the call;
    // startup/process_info are valid in/out structures.
    unsafe {
        CreateProcessW(
            PCWSTR(target_w.as_ptr()),
            Some(windows::core::PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            false,
            PROCESS_CREATION_FLAGS(0),
            None,
            PCWSTR(cwd_w.as_ptr()),
            &startup,
            &mut process_info,
        )
    }?;

    if !process_info.hThread.is_invalid() {
        // SAFETY: handle returned by CreateProcessW, ours to close.
        unsafe {
            let _ = CloseHandle(process_info.hThread);
        }
    }
    if !process_info.hProcess.is_invalid() {
        // SAFETY: same as above.
        unsafe {
            let _ = CloseHandle(process_info.hProcess);
        }
    }
    Ok(())
}

fn shell_execute(path: &Path, hwnd: HWND) -> Result<()> {
    let file = wide_path(path);
    let is_link = is_lnk(path);
    let dir_buf;
    let dir: PCWSTR = match path.parent().filter(|_| !is_link) {
        Some(parent) => {
            dir_buf = wide_path(parent);
            PCWSTR(dir_buf.as_ptr())
        }
        None => PCWSTR::null(),
    };
    let verb: Vec<u16> = "open".encode_utf16().chain([0]).collect();

    // fMask deliberately 0: measured 2026-12-26, neither
    // SEE_MASK_NOINHERITCLASS nor SEE_MASK_NOHASL_CREATION_PROCESS
    // (0x02000000) reduces the shell's per-launch handle retention
    // (~113-123 handles/launch after a ~650-handle one-time warmup);
    // the CreateProcess fast path exists precisely to avoid this
    // path for ordinary shortcuts. Fallback launches are rare
    // (elevated/special targets) and their retention is bounded by
    // fallback frequency, plateauing per handler type.
    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: 0,
        hwnd,
        lpVerb: PCWSTR(verb.as_ptr()),
        lpFile: PCWSTR(file.as_ptr()),
        lpParameters: PCWSTR::null(),
        lpDirectory: dir,
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    // SAFETY: all pointed-to strings are NUL-terminated and outlive the call;
    // `sei` is a valid, fully-initialised structure.
    unsafe { ShellExecuteExW(&mut sei) }?;

    if !sei.hProcess.is_invalid() {
        // SAFETY: hProcess came from ShellExecuteExW and is ours to close.
        unsafe {
            let _ = CloseHandle(sei.hProcess);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn launch_missing_targets_error_without_spawning() {
        let missing_lnk = Path::new(r"C:\definitely\missing\shortcut.lnk");
        assert!(launch(missing_lnk, HWND::default()).is_err());
        let missing_exe = Path::new(r"C:\definitely\missing\app.exe");
        assert!(launch(missing_exe, HWND::default()).is_err());
    }

    #[test]
    fn plan_routes_missing_and_non_exe_to_shell() {
        // Missing .lnk: properties cannot load -> Shell fallback.
        assert!(matches!(
            make_plan(Path::new(r"C:\definitely\missing\shortcut.lnk")),
            Plan::Shell(_)
        ));
        // Existing non-exe file (batch script) -> Shell fallback.
        let bat = std::env::temp_dir().join("traystart-plan-test.bat");
        std::fs::write(&bat, "@echo off\r\n").unwrap();
        assert!(matches!(make_plan(&bat), Plan::Shell(_)));
        let _ = std::fs::remove_file(bat);
        // Internet shortcut -> Shell fallback (opens in browser/Steam).
        let url = std::env::temp_dir().join("traystart-plan-test.url");
        std::fs::write(&url, "[InternetShortcut]\r\nURL=https://example.com\r\n").unwrap();
        assert!(matches!(make_plan(&url), Plan::Shell(_)));
        let _ = std::fs::remove_file(url);
    }
}
