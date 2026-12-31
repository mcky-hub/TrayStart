//! Opt-in local diagnostic logging.
//!
//! Enabled only when the `TRAYSTART_DEBUG` environment variable is set;
//! writes one flushed line per event to `%TEMP%\traystart-debug.log`.
//! Never enabled in normal operation and never leaves the machine.

use std::io::Write;
use std::sync::OnceLock;

fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("TRAYSTART_DEBUG").is_some())
}

pub fn is_enabled() -> bool {
    enabled()
}

fn write_line(message: &str) {
    let path = std::env::temp_dir().join("traystart-debug.log");
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = writeln!(f, "{message}");
        let _ = f.flush();
    }
}

pub fn log(message: &str) {
    if !enabled() {
        return;
    }
    write_line(message);
}

/// Unconditional variant for rare, high-value diagnostics (first
/// launcher popups after a cold boot). Same local-only destination.
pub fn log_always(message: &str) {
    write_line(message);
}

/// Value of `TRAYSTART_DEBUG_SHOW` (`launcher` / `tray`), for reproduction.
pub fn show_requested() -> Option<String> {
    std::env::var("TRAYSTART_DEBUG_SHOW").ok()
}
