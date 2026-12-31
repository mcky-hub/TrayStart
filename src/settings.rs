//! Settings & Windows integration (Phase 4): Startup-folder autostart,
//! the global hotkey, and the About dialog.
//!
//! Settings are applied to the OS first and persisted to the database
//! only after the OS operation succeeds. A registered hotkey is never
//! dropped without first trying to restore it on failure.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetKeyState, HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey, UnregisterHotKey, VK_CONTROL,
    VK_LWIN, VK_MENU, VK_RWIN, VK_SHIFT,
};
use windows::Win32::UI::Shell::{FOLDERID_Startup, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath};
use windows::Win32::UI::WindowsAndMessaging::{
    BM_GETCHECK, DestroyIcon, HICON, IMAGE_FLAGS, IMAGE_ICON, LoadImageW, STM_SETICON, WS_BORDER,
    WS_CHILD, WS_TABSTOP, WS_VISIBLE,
};
use windows::core::PCWSTR;

use crate::app::App;
use crate::db::Database;
use crate::editor::DialogKind;
use crate::error::{AppError, Result};
use crate::launcher::scale;
use crate::shortcuts;

pub const SETTING_STARTUP_ENABLED: &str = "startup_enabled";
pub const SETTING_HOTKEY_ENABLED: &str = "hotkey_enabled";
pub const SETTING_HOTKEY: &str = "hotkey";
pub const SETTING_SMALL_ICONS: &str = "small_launcher_icons";

/// Control ID of the GitHub link in the About dialog.
pub(crate) const ABOUT_LINK_ID: u32 = 40;

/// Launcher icon-size toggle (default off = normal 32px icons).
pub fn load_small_launcher_icons(db: &Database) -> bool {
    db.get_setting(SETTING_SMALL_ICONS)
        .ok()
        .flatten()
        .as_deref()
        == Some("1")
}

pub const HOTKEY_ID: i32 = 1;

const MOD_CTRL: u32 = 0x0002;
const MOD_ALT_V: u32 = 0x0001;
const MOD_SHIFT_V: u32 = 0x0004;
const MOD_WIN_V: u32 = 0x0008;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Hotkey {
    /// MOD_* bits, WITHOUT MOD_NOREPEAT (added at registration).
    pub modifiers: u32,
    pub vk: u32,
}

pub fn encode_hotkey(hk: Hotkey) -> String {
    let mut parts: Vec<&str> = Vec::new();
    if hk.modifiers & MOD_CTRL != 0 {
        parts.push("ctrl");
    }
    if hk.modifiers & MOD_ALT_V != 0 {
        parts.push("alt");
    }
    if hk.modifiers & MOD_SHIFT_V != 0 {
        parts.push("shift");
    }
    if hk.modifiers & MOD_WIN_V != 0 {
        parts.push("win");
    }
    parts.push("");
    let mut s = parts.join("+");
    s.push_str(&hk.vk.to_string());
    s.trim_start_matches('+').to_string()
}

pub fn decode_hotkey(text: &str) -> Option<Hotkey> {
    let mut modifiers = 0u32;
    let mut vk: Option<u32> = None;
    for part in text.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => modifiers |= MOD_CTRL,
            "alt" => modifiers |= MOD_ALT_V,
            "shift" => modifiers |= MOD_SHIFT_V,
            "win" | "windows" | "meta" => modifiers |= MOD_WIN_V,
            other => {
                vk = Some(other.parse::<u32>().ok()?);
            }
        }
    }
    Some(Hotkey { modifiers, vk: vk? })
}

pub fn key_label(vk: u32) -> String {
    match vk {
        0x41..=0x5A => ((vk as u8) as char).to_string(),
        0x30..=0x39 => ((vk as u8) as char).to_string(),
        0x70..=0x7B => format!("F{}", vk - 0x70 + 1),
        0x20 => "Space".to_string(),
        0x0D => "Enter".to_string(),
        0x09 => "Tab".to_string(),
        0x1B => "Esc".to_string(),
        0xBA => ";".to_string(),
        0xBB => "=".to_string(),
        0xBC => ",".to_string(),
        0xBD => "-".to_string(),
        0xBE => ".".to_string(),
        0xBF => "/".to_string(),
        0xDE => "'".to_string(),
        0xDB => "[".to_string(),
        0xDC => "\\".to_string(),
        0xDD => "]".to_string(),
        0xC0 => "`".to_string(),
        _ => format!("VK_{vk:02X}"),
    }
}

pub fn format_hotkey(hk: Hotkey) -> String {
    let mut parts: Vec<String> = Vec::new();
    if hk.modifiers & MOD_CTRL != 0 {
        parts.push("Ctrl".into());
    }
    if hk.modifiers & MOD_ALT_V != 0 {
        parts.push("Alt".into());
    }
    if hk.modifiers & MOD_SHIFT_V != 0 {
        parts.push("Shift".into());
    }
    if hk.modifiers & MOD_WIN_V != 0 {
        parts.push("Win".into());
    }
    parts.push(key_label(hk.vk));
    parts.join("+")
}

fn is_modifier_vk(vk: u32) -> bool {
    matches!(
        vk,
        0x10 | 0x11 | 0x12 | 0x5B | 0x5C | 0xA0 | 0xA1 | 0xA2 | 0xA3 | 0xA4 | 0xA5
    )
}

pub fn validate_hotkey(hk: Hotkey) -> std::result::Result<(), String> {
    if hk.modifiers & (MOD_CTRL | MOD_ALT_V | MOD_WIN_V) == 0 {
        return Err("Choose a combination with at least one of Ctrl, Alt or Win.".to_string());
    }
    if hk.vk == 0 || is_modifier_vk(hk.vk) {
        return Err("Press a non-modifier key together with Ctrl, Alt or Win.".to_string());
    }
    Ok(())
}

pub fn load_desired_hotkey(db: &Database) -> Option<Hotkey> {
    let enabled = db.get_setting(SETTING_HOTKEY_ENABLED).ok().flatten()?;
    if enabled != "1" {
        return None;
    }
    let text = db.get_setting(SETTING_HOTKEY).ok().flatten()?;
    decode_hotkey(&text)
}

// --- Startup folder integration ------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartupState {
    Absent,
    Current,
    /// Shortcut exists but points elsewhere (exe relocated) or is unreadable.
    Stale,
}

pub fn classify_startup(exists: bool, resolved: Option<&Path>, current_exe: &Path) -> StartupState {
    if !exists {
        return StartupState::Absent;
    }
    match resolved {
        Some(target) if paths_equal(target, current_exe) => StartupState::Current,
        _ => StartupState::Stale,
    }
}

fn paths_equal(a: &Path, b: &Path) -> bool {
    if let (Ok(ca), Ok(cb)) = (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        return ca == cb;
    }
    a.to_string_lossy()
        .eq_ignore_ascii_case(&b.to_string_lossy())
}

pub fn startup_folder() -> Result<PathBuf> {
    // SAFETY: GUID pointer valid for the call; returned PWSTR is freed below.
    let known = unsafe { SHGetKnownFolderPath(&FOLDERID_Startup, KNOWN_FOLDER_FLAG(0), None) };
    match known {
        Ok(pwstr) => {
            // SAFETY: CoTaskMem string from the call above.
            let text = unsafe { pwstr.to_string() };
            // SAFETY: balanced free of the allocation above.
            unsafe { CoTaskMemFree(Some(pwstr.0 as *const std::ffi::c_void)) };
            let text = text.map_err(|e| AppError::Message(format!("invalid Startup path: {e}")))?;
            Ok(PathBuf::from(text))
        }
        Err(e) => Err(AppError::Message(format!(
            "could not resolve the Startup folder: {e}"
        ))),
    }
}

pub fn startup_link_path() -> Result<PathBuf> {
    Ok(startup_folder()?.join("TrayStart.lnk"))
}

pub fn current_exe() -> Result<PathBuf> {
    std::env::current_exe().map_err(AppError::from)
}

pub fn startup_state() -> StartupState {
    let Ok(dest) = startup_link_path() else {
        return StartupState::Absent;
    };
    let exists = dest.exists();
    let resolved = if exists {
        shortcuts::resolve_lnk_target(&dest).ok().flatten()
    } else {
        None
    };
    let current = current_exe().unwrap_or_default();
    classify_startup(exists, resolved.as_deref(), &current)
}

fn enable_startup() -> std::result::Result<(), String> {
    let dest = startup_link_path().map_err(|e| e.to_string())?;
    let exe = current_exe().map_err(|e| e.to_string())?;
    shortcuts::create_lnk_from_exe(&exe, &dest, Some("TrayStart"))
        .map_err(|e| format!("could not create the Startup shortcut: {e}"))
}

fn disable_startup() -> std::result::Result<(), String> {
    let dest = startup_link_path().map_err(|e| e.to_string())?;
    match std::fs::remove_file(&dest) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("could not remove the Startup shortcut: {e}")),
    }
}

/// Startup-time reconciliation per the approved policy:
/// enabled + stale shortcut → repair in place; enabled + missing
/// shortcut → report only, NEVER silently recreate (the user may have
/// deliberately removed it); disabled → leave the filesystem alone.
pub fn reconcile_startup(db: &Database) {
    let enabled = db
        .get_setting(SETTING_STARTUP_ENABLED)
        .ok()
        .flatten()
        .as_deref()
        == Some("1");
    if !enabled {
        return;
    }
    match startup_state() {
        StartupState::Current => {}
        StartupState::Stale => match enable_startup() {
            Ok(()) => crate::dbglog::log("startup shortcut repaired (stale target)"),
            Err(e) => crate::dbglog::log(&format!("startup shortcut repair failed: {e}")),
        },
        StartupState::Absent => crate::dbglog::log(
            "startup enabled in settings but the Startup shortcut is missing; \
             not recreating it automatically (may have been deliberately removed)",
        ),
    }
}

// --- App integration -------------------------------------------------------------

impl App {
    pub(crate) fn register_hotkey(&self, hk: Hotkey) -> std::result::Result<(), String> {
        let modifiers = HOT_KEY_MODIFIERS(hk.modifiers) | MOD_NOREPEAT;
        // SAFETY: HWND is our live hidden window.
        let ok = unsafe { RegisterHotKey(Some(self.hwnd), HOTKEY_ID, modifiers, hk.vk) };
        if ok.is_ok() {
            Ok(())
        } else {
            let err = unsafe { windows::Win32::Foundation::GetLastError() };
            Err(format!(
                "Windows refused the hotkey {} (error {}). It is probably already \
                 in use by another application or reserved by the system.",
                format_hotkey(hk),
                err.0
            ))
        }
    }

    pub(crate) fn unregister_hotkey(&mut self) {
        if self.hotkey.is_some() {
            // SAFETY: matching the registration made with this id/HWND.
            let _ = unsafe { UnregisterHotKey(Some(self.hwnd), HOTKEY_ID) };
            self.hotkey = None;
        }
    }

    /// Swap the active hotkey, restoring the previous one on failure.
    pub(crate) fn apply_hotkey(&mut self, new: Option<Hotkey>) -> std::result::Result<(), String> {
        if new == self.hotkey {
            return Ok(());
        }
        let old = self.hotkey;
        self.unregister_hotkey();
        match new {
            None => {
                self.hotkey_desired = None;
                Ok(())
            }
            Some(hk) => match self.register_hotkey(hk) {
                Ok(()) => {
                    self.hotkey = Some(hk);
                    self.hotkey_desired = Some(hk);
                    Ok(())
                }
                Err(e) => {
                    // Preserve the previous working hotkey.
                    if let Some(old_hk) = old
                        && self.register_hotkey(old_hk).is_ok()
                    {
                        self.hotkey = Some(old_hk);
                    }
                    Err(e)
                }
            },
        }
    }

    pub(crate) fn capture_hotkey_key(&mut self, vk: u32) {
        if is_modifier_vk(vk) {
            return; // wait for the non-modifier key
        }
        fn key_down(vk: u32) -> bool {
            let state = unsafe { GetKeyState(vk as i32) };
            state < 0
        }
        let mut modifiers = 0u32;
        if key_down(VK_CONTROL.0 as u32) {
            modifiers |= MOD_CTRL;
        }
        if key_down(VK_MENU.0 as u32) {
            modifiers |= MOD_ALT_V;
        }
        if key_down(VK_SHIFT.0 as u32) {
            modifiers |= MOD_SHIFT_V;
        }
        if key_down(VK_LWIN.0 as u32) || key_down(VK_RWIN.0 as u32) {
            modifiers |= MOD_WIN_V;
        }
        let hk = Hotkey { modifiers, vk };
        let Some(state) = &mut self.dialog else {
            return;
        };
        if validate_hotkey(hk).is_ok() {
            state.settings_target = Some(hk);
            set_text(state.settings_capture, &format_hotkey(hk));
        } else {
            set_text(
                state.settings_capture,
                "Hold Ctrl, Alt or Win, then press a key",
            );
        }
    }

    pub(crate) fn apply_settings_from_dialog(&mut self) -> std::result::Result<(), String> {
        let (startup_on, hotkey_on, small_icons_on, captured) = {
            let state = self.dialog.as_ref().ok_or("settings dialog missing")?;
            (
                checkbox_checked(state.settings_startup_check),
                checkbox_checked(state.settings_hotkey_check),
                checkbox_checked(state.settings_small_check),
                state.settings_target,
            )
        };

        // 1) Startup shortcut (filesystem), only if the desired state
        //    differs from reality.
        match startup_state() {
            StartupState::Current => {
                if !startup_on {
                    disable_startup()?;
                }
            }
            StartupState::Stale => {
                if startup_on {
                    enable_startup()?;
                } else {
                    disable_startup()?;
                }
            }
            StartupState::Absent => {
                if startup_on {
                    enable_startup()?;
                }
            }
        }

        // 2) Hotkey swap (restores the old combo on failure).
        let desired = if hotkey_on {
            captured.or(self.hotkey_desired)
        } else {
            None
        };
        if let Some(hk) = desired {
            validate_hotkey(hk)?;
        }
        self.apply_hotkey(desired)?;

        // 3) Persist only after the OS operations succeeded.
        self.db
            .set_setting(SETTING_STARTUP_ENABLED, if startup_on { "1" } else { "0" })
            .map_err(|e| e.to_string())?;
        self.db
            .set_setting(SETTING_HOTKEY_ENABLED, if hotkey_on { "1" } else { "0" })
            .map_err(|e| e.to_string())?;
        self.db
            .set_setting(
                SETTING_HOTKEY,
                &desired.map(encode_hotkey).unwrap_or_default(),
            )
            .map_err(|e| e.to_string())?;
        self.db
            .set_setting(SETTING_SMALL_ICONS, if small_icons_on { "1" } else { "0" })
            .map_err(|e| e.to_string())?;
        self.small_launcher_icons = small_icons_on;
        self.hotkey_desired = desired;
        Ok(())
    }

    pub fn open_settings(&mut self) {
        let dpi = self.editor_dpi();
        let dlg = self.create_dialog("TrayStart Settings", 460, 396, DialogKind::Settings);
        if !valid_hwnd(dlg) {
            return;
        }
        let m = scale(12, dpi);
        let row_h = scale(24, dpi);
        let gap = scale(8, dpi);
        let width = scale(436, dpi);

        self.dialog_label(
            dlg,
            "On signing in to Windows:",
            RECT {
                left: m,
                top: m,
                right: m + width,
                bottom: m + row_h,
            },
        );
        let startup_check = create_child_typed(
            dlg,
            windows::core::w!("BUTTON"),
            "Start TrayStart automatically",
            WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | 0x0003, // BS_AUTOCHECKBOX
            30,
            RECT {
                left: m,
                top: m + row_h + gap,
                right: m + width,
                bottom: m + row_h + gap + row_h,
            },
        );
        let state = startup_state();
        let db_enabled = self
            .db
            .get_setting(SETTING_STARTUP_ENABLED)
            .ok()
            .flatten()
            .as_deref()
            == Some("1");
        set_checked(startup_check, state != StartupState::Absent);
        let status_text = match (&state, db_enabled) {
            (StartupState::Current, _) => "Startup shortcut: active (points to this executable).",
            (StartupState::Stale, _) => {
                "Startup shortcut points to an old location; saving will repair it."
            }
            (StartupState::Absent, true) => {
                "Startup shortcut is missing (removed outside TrayStart). Tick and save to recreate it."
            }
            (StartupState::Absent, false) => "Startup shortcut: none.",
        };
        let status_y = m + row_h * 2 + gap * 2;
        self.dialog_label(
            dlg,
            status_text,
            RECT {
                left: m,
                top: status_y,
                right: m + width,
                bottom: status_y + row_h,
            },
        );

        let hk_y = status_y + row_h + scale(16, dpi);
        self.dialog_label(
            dlg,
            "Global hotkey (opens the launcher):",
            RECT {
                left: m,
                top: hk_y,
                right: m + width,
                bottom: hk_y + row_h,
            },
        );
        let hotkey_check = create_child_typed(
            dlg,
            windows::core::w!("BUTTON"),
            "Enable global hotkey",
            WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | 0x0003,
            31,
            RECT {
                left: m,
                top: hk_y + row_h + gap,
                right: m + width,
                bottom: hk_y + row_h + gap + row_h,
            },
        );
        let initial_target = self.hotkey_desired;
        set_checked(hotkey_check, initial_target.is_some());
        let capture_y = hk_y + row_h * 2 + gap * 2;
        let capture_text = match initial_target {
            Some(hk) if Some(hk) == self.hotkey => format_hotkey(hk),
            Some(hk) => format!(
                "{} (not active: registration failed at startup)",
                format_hotkey(hk)
            ),
            None => "Click here and press a combination...".to_string(),
        };
        let capture_edit = create_child_typed(
            dlg,
            windows::core::w!("EDIT"),
            &capture_text,
            WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_TABSTOP.0 | 0x0800, // ES_READONLY
            32,
            RECT {
                left: m,
                top: capture_y,
                right: m + width,
                bottom: capture_y + row_h,
            },
        );

        // Launcher icon size (v1.0.8): default off = normal icons.
        let small_check_y = capture_y + row_h + gap;
        let small_check = create_child_typed(
            dlg,
            windows::core::w!("BUTTON"),
            "Use small icons in the launcher menu",
            WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0 | 0x0003, // BS_AUTOCHECKBOX
            36,
            RECT {
                left: m,
                top: small_check_y,
                right: m + width,
                bottom: small_check_y + row_h,
            },
        );
        set_checked(small_check, self.small_launcher_icons);

        // Backup & Restore section (Phase 5).
        let section_y = small_check_y + row_h + scale(16, dpi);
        self.dialog_label(
            dlg,
            "Backup & Restore:",
            RECT {
                left: m,
                top: section_y,
                right: m + width,
                bottom: section_y + row_h,
            },
        );
        let backup_y = section_y + row_h + gap;
        let backup_create = create_child_typed(
            dlg,
            windows::core::w!("BUTTON"),
            "Create Backup",
            WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0,
            33,
            RECT {
                left: m,
                top: backup_y,
                right: m + scale(140, dpi),
                bottom: backup_y + row_h,
            },
        );
        let backup_restore = create_child_typed(
            dlg,
            windows::core::w!("BUTTON"),
            "Restore...",
            WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0,
            34,
            RECT {
                left: m + scale(150, dpi),
                top: backup_y,
                right: m + scale(290, dpi),
                bottom: backup_y + row_h,
            },
        );
        let backup_status_y = backup_y + row_h + gap;
        let latest = crate::backup::list_backups(&self.paths).first().map(|p| {
            p.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        });
        let backup_status = create_child_typed(
            dlg,
            windows::core::w!("STATIC"),
            &latest
                .as_ref()
                .map(|n| format!("Latest backup: {n}"))
                .unwrap_or_else(|| "No backups yet.".to_string()),
            WS_CHILD.0 | WS_VISIBLE.0,
            35,
            RECT {
                left: m,
                top: backup_status_y,
                right: m + width,
                bottom: backup_status_y + row_h,
            },
        );

        let by = backup_status_y + row_h + scale(16, dpi);
        let mut focus = vec![
            startup_check,
            hotkey_check,
            capture_edit,
            small_check,
            backup_create,
            backup_restore,
        ];
        self.dialog_button(
            dlg,
            "OK",
            1,
            RECT {
                left: m,
                top: by,
                right: m + scale(80, dpi),
                bottom: by + row_h,
            },
            &mut focus,
        );
        self.dialog_button(
            dlg,
            "Cancel",
            2,
            RECT {
                left: m + scale(90, dpi),
                top: by,
                right: m + scale(170, dpi),
                bottom: by + row_h,
            },
            &mut focus,
        );
        if let Some(state) = &mut self.dialog {
            state.settings_startup_check = startup_check;
            state.settings_hotkey_check = hotkey_check;
            state.settings_small_check = small_check;
            state.settings_capture = capture_edit;
            state.settings_status = backup_status;
            state.settings_target = initial_target;
            state.focus_order = focus;
        }
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                dlg,
                windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
            );
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(startup_check));
        }
        self.modal_loop(dlg);
        let was_saved = self.dialog.as_ref().is_some_and(|s| s.accepted);
        crate::dbglog::log(&format!("settings modal_loop exited saved={was_saved}"));
        self.dialog.take();
        if was_saved {
            crate::dbglog::log("settings saved");
        }
    }

    pub fn open_about(&mut self) {
        let dpi = self.editor_dpi();
        let dlg = self.create_dialog("About TrayStart", 400, 272, DialogKind::About);
        if !valid_hwnd(dlg) {
            return;
        }
        let m = scale(12, dpi);
        let text = format!(
            "TrayStart\nVersion {}\nMade by Mcky\n\nA lightweight native Windows system tray \
             application launcher with cascading category menus.",
            env!("CARGO_PKG_VERSION")
        );
        // Text stops short of the icon on the right (340..388 logical)
        // so the two never clash.
        self.dialog_label(
            dlg,
            &text,
            RECT {
                left: m,
                top: m,
                right: scale(328, dpi),
                bottom: m + scale(112, dpi),
            },
        );
        // Acknowledgment line under the description (same narrowed
        // width as the text block, clear of the icon).
        self.dialog_label(
            dlg,
            "Thanks to Michael Uno's Quick Pop Menu for the inspiration of this software.",
            RECT {
                left: m,
                top: m + scale(118, dpi),
                right: scale(328, dpi),
                bottom: m + scale(156, dpi),
            },
        );
        // App icon (embedded resource 1, as in the tray) at the top
        // right. Loaded fresh for this dialog and destroyed below;
        // SS_ICON (3) is not generated by windows 0.101.
        let icon = load_embedded_icon(scale(48, dpi));
        if let Some(hicon) = icon {
            let icon_static = create_child_typed(
                dlg,
                windows::core::w!("STATIC"),
                "",
                WS_CHILD.0 | WS_VISIBLE.0 | 0x0003, /* SS_ICON */
                0,
                RECT {
                    left: scale(340, dpi),
                    top: m,
                    right: scale(340, dpi) + scale(48, dpi),
                    bottom: m + scale(48, dpi),
                },
            );
            if valid_hwnd(icon_static) {
                crate::editor::send(icon_static, STM_SETICON, hicon.0 as usize, 0);
            }
        }
        let by = m + scale(196, dpi);
        let row_h = scale(24, dpi);
        // NOTE: the GitHub link is created AFTER the OK button and
        // placed last in tab order, with OK holding initial focus.
        // When it was first-created/first-in-focus-order, SysLink
        // held keyboard focus on open and could activate on
        // focus/Enter before the user chose anything (v1.0.8 bug).
        let mut focus = Vec::new();
        self.dialog_button(
            dlg,
            "OK",
            1,
            RECT {
                left: m,
                top: by,
                right: m + scale(80, dpi),
                bottom: by + row_h,
            },
            &mut focus,
        );
        // GitHub link (SysLink) below the text block, above OK.
        // Created after OK so OK holds initial focus; the link is
        // last in tab order. (The handler matches NM_CLICK exactly
        // — see editor.rs — so focus notifications can't fire it.)
        let link = create_child_typed(
            dlg,
            windows::core::w!("SysLink"),
            "<a href=\"https://github.com/mcky-hub/TrayStart\">github.com/mcky-hub/TrayStart</a>",
            WS_CHILD.0 | WS_VISIBLE.0 | WS_TABSTOP.0,
            ABOUT_LINK_ID,
            RECT {
                left: m,
                top: m + scale(164, dpi),
                right: m + scale(300, dpi),
                bottom: m + scale(184, dpi),
            },
        );
        if valid_hwnd(link) {
            focus.push(link);
        }
        if let Some(state) = &mut self.dialog {
            state.focus_order = focus;
        }
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(
                dlg,
                windows::Win32::UI::WindowsAndMessaging::SW_SHOW,
            );
            // Initial focus explicitly on OK (focus_order[0]).
            if let Some(state) = &self.dialog
                && let Some(first) = state.focus_order.first()
            {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(*first));
            }
        }
        self.modal_loop(dlg);
        self.dialog.take();
        if let Some(hicon) = icon {
            // SAFETY: icon was loaded by load_embedded_icon for this
            // dialog only, and the dialog (holding its reference) is gone.
            unsafe {
                let _ = DestroyIcon(hicon);
            }
        }
    }
}

/// Load embedded application icon resource 1 at `size` physical px.
/// Caller owns the handle. `None` on any failure (About then simply
/// shows no icon).
pub(crate) fn load_embedded_icon(size: i32) -> Option<HICON> {
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.ok()?;
    let hinstance = windows::Win32::Foundation::HINSTANCE(module.0);
    // MAKEINTRESOURCEW(1): small-integer-as-pointer (see app.rs tray icon).
    #[allow(clippy::manual_dangling_ptr)]
    let handle = unsafe {
        LoadImageW(
            Some(hinstance),
            PCWSTR(1 as *const u16),
            IMAGE_ICON,
            size,
            size,
            IMAGE_FLAGS(0),
        )
    }
    .ok()?;
    let icon = HICON(handle.0);
    (!icon.is_invalid()).then_some(icon)
}

fn valid_hwnd(hwnd: HWND) -> bool {
    !hwnd.is_invalid()
}

fn create_child_typed(
    parent: HWND,
    class: PCWSTR,
    text: &str,
    style: u32,
    id: u32,
    rect: RECT,
) -> HWND {
    crate::editor::create_child(parent, class, text, style, id, rect)
}

fn checkbox_checked(hwnd: HWND) -> bool {
    if !valid_hwnd(hwnd) {
        return false;
    }
    // SAFETY: BM_GETCHECK against our own checkbox.
    let v = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            hwnd,
            BM_GETCHECK,
            Some(windows::Win32::Foundation::WPARAM(0)),
            Some(windows::Win32::Foundation::LPARAM(0)),
        )
    };
    v.0 == 1 // BST_CHECKED
}

fn set_checked(hwnd: HWND, checked: bool) {
    if !valid_hwnd(hwnd) {
        return;
    }
    // SAFETY: BM_SETCHECK against our own checkbox.
    let _ = unsafe {
        windows::Win32::UI::WindowsAndMessaging::SendMessageW(
            hwnd,
            windows::Win32::UI::WindowsAndMessaging::BM_SETCHECK,
            Some(windows::Win32::Foundation::WPARAM(checked as usize)),
            Some(windows::Win32::Foundation::LPARAM(0)),
        )
    };
}

fn set_text(hwnd: HWND, text: &str) {
    if valid_hwnd(hwnd) {
        crate::editor::set_text(hwnd, text);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_encode_decode_roundtrip() {
        for hk in [
            Hotkey {
                modifiers: MOD_CTRL,
                vk: 0x54,
            },
            Hotkey {
                modifiers: MOD_CTRL | MOD_ALT_V,
                vk: 0x20,
            },
            Hotkey {
                modifiers: MOD_WIN_V | MOD_SHIFT_V,
                vk: 0x7B,
            },
        ] {
            let encoded = encode_hotkey(hk);
            assert_eq!(decode_hotkey(&encoded), Some(hk), "encoded: {encoded}");
        }
        assert_eq!(decode_hotkey(""), None);
        assert_eq!(decode_hotkey("ctrl+alt"), None);
        assert_eq!(decode_hotkey("garbage"), None);
        assert_eq!(
            decode_hotkey("Control+Shift+65"),
            Some(Hotkey {
                modifiers: MOD_CTRL | MOD_SHIFT_V,
                vk: 65
            })
        );
    }

    #[test]
    fn hotkey_validation_requires_main_modifier() {
        assert!(
            validate_hotkey(Hotkey {
                modifiers: 0,
                vk: 0x54
            })
            .is_err()
        );
        assert!(
            validate_hotkey(Hotkey {
                modifiers: MOD_SHIFT_V,
                vk: 0x54
            })
            .is_err()
        );
        assert!(
            validate_hotkey(Hotkey {
                modifiers: MOD_CTRL,
                vk: 0x54
            })
            .is_ok()
        );
        assert!(
            validate_hotkey(Hotkey {
                modifiers: MOD_ALT_V | MOD_SHIFT_V,
                vk: 0x41
            })
            .is_ok()
        );
        assert!(
            validate_hotkey(Hotkey {
                modifiers: MOD_CTRL,
                vk: 0x11
            })
            .is_err()
        );
        assert!(
            validate_hotkey(Hotkey {
                modifiers: MOD_CTRL,
                vk: 0
            })
            .is_err()
        );
    }

    #[test]
    fn hotkey_label_formats() {
        assert_eq!(
            format_hotkey(Hotkey {
                modifiers: MOD_CTRL | MOD_ALT_V,
                vk: 0x54
            }),
            "Ctrl+Alt+T"
        );
        assert_eq!(
            format_hotkey(Hotkey {
                modifiers: MOD_WIN_V,
                vk: 0x20
            }),
            "Win+Space"
        );
        assert_eq!(
            format_hotkey(Hotkey {
                modifiers: MOD_CTRL | MOD_SHIFT_V,
                vk: 0x7B
            }),
            "Ctrl+Shift+F12"
        );
    }

    #[test]
    fn startup_classification() {
        let exe = Path::new(r"C:\Apps\TrayStart.exe");
        assert_eq!(classify_startup(false, None, exe), StartupState::Absent);
        assert_eq!(
            classify_startup(true, Some(Path::new(r"c:\apps\traystart.EXE")), exe),
            StartupState::Current
        );
        assert_eq!(
            classify_startup(true, Some(Path::new(r"D:\Old\TrayStart.exe")), exe),
            StartupState::Stale
        );
        assert_eq!(classify_startup(true, None, exe), StartupState::Stale);
    }
}
