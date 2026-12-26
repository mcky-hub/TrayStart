//! Launching shortcuts.
//!
//! Fast path: resolve a managed `.lnk` ourselves (target, arguments,
//! working directory via `IShellLinkW`) and start the target with
//! `CreateProcessW`. This avoids a measured per-launch handle leak in
//! in-process `ShellExecuteExW` shell execution (~113 retained kernel
//! handles per launch on this system, verified 2026-12-26; popup-only
//! cycles without launches were handle-flat).
//!
//! Fallback: anything that is not a resolvable file target (protocol
//! handlers, missing targets, App Execution Aliases that don't resolve
//! to a file) goes through `ShellExecuteExW` as before. Known trade-off
//! of the fast path: a shortcut's stored "run as administrator" flag is
//! not honored (that state is not exposed by `IShellLinkW`); such
//! shortcuts still launch, just unelevated.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{CloseHandle, HWND};
use windows::Win32::System::Threading::{CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW};
use windows::Win32::UI::Shell::{SHELLEXECUTEINFOW, ShellExecuteExW};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::PCWSTR;

use crate::error::Result;
use crate::icons::{wide_path, wide_str};
use crate::shortcuts;

fn is_lnk(path: &Path) -> bool {
    path.extension()
        .map(|e| e.to_string_lossy().eq_ignore_ascii_case("lnk"))
        .unwrap_or(false)
}

pub fn launch(path: &Path, hwnd: HWND) -> Result<()> {
    // Fast path for resolvable file targets.
    let direct: Option<(PathBuf, String, String)> = if is_lnk(path) {
        match shortcuts::get_lnk_properties(path) {
            Ok(props) => props
                .target
                .filter(|t| t.is_absolute() && t.is_file())
                .map(|t| (t, props.arguments, props.working_dir)),
            Err(_) => None,
        }
    } else if path.is_file() {
        Some((
            path.to_path_buf(),
            String::new(),
            path.parent()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default(),
        ))
    } else {
        None
    };

    if let Some((target, arguments, working_dir)) = direct {
        return create_process_launch(&target, &arguments, &working_dir);
    }
    shell_execute(path, hwnd)
}

fn create_process_launch(target: &Path, arguments: &str, working_dir: &str) -> Result<()> {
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

    let startup = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut process_info = PROCESS_INFORMATION::default();

    // SAFETY: strings are NUL-terminated and borrowed for the call;
    // startup/process_info are valid out-structures.
    unsafe {
        CreateProcessW(
            PCWSTR(target_w.as_ptr()),
            Some(windows::core::PWSTR(cmdline.as_mut_ptr())),
            None,
            None,
            false,
            windows::Win32::System::Threading::PROCESS_CREATION_FLAGS(0),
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
    use windows::Win32::Foundation::HWND;

    #[test]
    fn launch_missing_targets_error_without_spawning() {
        let missing_lnk = Path::new(r"C:\definitely\missing\shortcut.lnk");
        assert!(launch(missing_lnk, HWND::default()).is_err());
        let missing_exe = Path::new(r"C:\definitely\missing\app.exe");
        assert!(launch(missing_exe, HWND::default()).is_err());
    }
}
