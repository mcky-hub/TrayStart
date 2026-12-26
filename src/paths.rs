//! Per-user application data locations.
//!
//! Everything lives under `%LOCALAPPDATA%\TrayStart\`:
//! `launcher.db`, `shortcuts\` (managed `.lnk` files, with `incoming\`
//! staging inside it), `backups\`, and `logs\`.

use std::path::PathBuf;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{FOLDERID_LocalAppData, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};

use crate::error::{AppError, Result};

pub const APP_NAME: &str = "TrayStart";

#[derive(Debug, Clone)]
pub struct AppPaths {
    pub root: PathBuf,
    pub db_file: PathBuf,
    pub shortcuts_dir: PathBuf,
    pub incoming_dir: PathBuf,
    pub backups_dir: PathBuf,
    pub logs_dir: PathBuf,
}

impl AppPaths {
    pub fn new(root: PathBuf) -> Self {
        let shortcuts_dir = root.join("shortcuts");
        Self {
            db_file: root.join("launcher.db"),
            incoming_dir: shortcuts_dir.join("incoming"),
            shortcuts_dir,
            backups_dir: root.join("backups"),
            logs_dir: root.join("logs"),
            root,
        }
    }

    /// Resolve the application data root. `TRAYSTART_DATA_ROOT`, when set
    /// to a non-empty path, is used verbatim as the root (for isolated
    /// testing); otherwise `%LOCALAPPDATA%\TrayStart` via the Known
    /// Folder API, falling back to the `LOCALAPPDATA` environment variable.
    pub fn resolve() -> Result<Self> {
        if let Some(root) = std::env::var_os("TRAYSTART_DATA_ROOT").filter(|v| !v.is_empty()) {
            return Ok(Self::new(PathBuf::from(root)));
        }
        // SAFETY: FOLDERID_LocalAppData is a valid GUID pointer for the call;
        // the returned PWSTR is CoTaskMem-allocated and freed below.
        let known =
            unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, KNOWN_FOLDER_FLAG(0), None) };
        match known {
            Ok(pwstr) => {
                // SAFETY: pwstr is the NUL-terminated CoTaskMem string
                // returned above; it stays valid until freed below.
                let text = unsafe { pwstr.to_string() };
                // SAFETY: pointer came from SHGetKnownFolderPath above.
                unsafe { CoTaskMemFree(Some(pwstr.0 as *const std::ffi::c_void)) };
                let base = text
                    .map_err(|e| AppError::Message(format!("invalid Local AppData path: {e}")))?;
                if !base.is_empty() {
                    return Ok(Self::new(PathBuf::from(base).join(APP_NAME)));
                }
                Err(AppError::Message(
                    "Local AppData folder resolved to an empty path".into(),
                ))
            }
            Err(_) => match std::env::var_os("LOCALAPPDATA") {
                Some(v) if !v.is_empty() => Ok(Self::new(PathBuf::from(v).join(APP_NAME))),
                _ => Err(AppError::Message(
                    "could not determine the Local AppData folder".into(),
                )),
            },
        }
    }

    pub fn ensure_layout(&self) -> Result<()> {
        for dir in [
            &self.shortcuts_dir,
            &self.incoming_dir,
            &self.backups_dir,
            &self.logs_dir,
        ] {
            std::fs::create_dir_all(dir)?;
        }
        Ok(())
    }
}
