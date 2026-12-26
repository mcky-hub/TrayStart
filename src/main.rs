#![windows_subsystem = "windows"]
// Phase 2 import APIs (import_exe/import_lnk, repository mutators) are
// exercised by tests now and wired to the Shortcut Editor UI in Phase 3.
#![allow(dead_code)]
//! TrayStart — native Windows system-tray application launcher.
//!
//! Phase 1 proof of concept: native tray icon, hardcoded cascading
//! owner-drawn popup menus, and shell launching. See `PROJECT.md`.

mod app;
mod backup;
mod db;
mod dbglog;
mod editor;
mod error;
mod icons;
mod launch;
mod launcher;
mod model;
mod paths;
mod settings;
mod shortcuts;

use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
use windows::core::PCWSTR;

use error::Result;
use icons::wide_str;

fn main() {
    if let Err(e) = run_guarded() {
        let text = wide_str(&format!("TrayStart failed to start:\n{e}"));
        // SAFETY: string is NUL-terminated and borrowed only for the call.
        unsafe {
            let _ = MessageBoxW(
                None,
                PCWSTR(text.as_ptr()),
                windows::core::w!("TrayStart"),
                MB_ICONERROR | MB_OK,
            );
        }
    }
}

fn run_guarded() -> Result<()> {
    match std::panic::catch_unwind(app::run) {
        Ok(r) => r,
        Err(_) => Err(error::AppError::Message(
            "internal panic caught at startup boundary".into(),
        )),
    }
}
