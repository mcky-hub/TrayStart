//! Application shell: hidden message-only window, tray icon, message loop,
//! owner-draw handlers, and popup display.
//!
//! All COM/Win32 work happens on the single UI thread that owns the hidden
//! window. `wnd_proc` is the only `extern "system"` boundary and is wrapped
//! in `catch_unwind` so no panic can cross into native code.

use std::collections::HashMap;
use std::path::PathBuf;
use std::ptr::NonNull;

use windows::Win32::Foundation::{
    COLORREF, CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, HINSTANCE, HWND, LPARAM,
    LRESULT, POINT, RECT, WPARAM,
};
use windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST;
use windows::Win32::Graphics::Gdi::{
    COLOR_HIGHLIGHT, COLOR_HIGHLIGHTTEXT, COLOR_MENU, COLOR_MENUTEXT, CreateFontIndirectW,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DeleteObject,
    DrawTextW, FillRect, GetDC, GetMonitorInfoW, GetStockObject, GetSysColor, GetSysColorBrush,
    GetTextExtentPoint32W, HFONT, MONITORINFO, MonitorFromPoint, MonitorFromRect, ReleaseDC,
    SYSTEM_FONT, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::Controls::{
    CloseThemeData, DRAWITEMSTRUCT, DrawThemeBackground, HTHEME, MEASUREITEMSTRUCT, MENU_POPUPITEM,
    MPI_HOT, ODS_SELECTED, OpenThemeData,
};

use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForSystem, GetDpiForWindow,
    SetProcessDpiAwarenessContext,
};
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, NOTIFYICONIDENTIFIER,
    Shell_NotifyIconGetRect, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DI_NORMAL, DefWindowProcW, DestroyMenu, DestroyWindow, DispatchMessageW,
    DrawIconEx, GWLP_USERDATA, GetCursorPos, GetDlgItem, GetMenuItemCount, GetMenuItemInfoW,
    GetMessageW, GetWindowLongPtrW, HWND_MESSAGE, KillTimer, MB_ICONERROR, MB_OK, MENU_ITEM_STATE,
    MENUITEMINFOW, MFS_DISABLED, MFS_GRAYED, MFT_STRING, MIIM_DATA, MIIM_FTYPE, MIIM_ID,
    MIIM_STATE, MIIM_STRING, MSG, MessageBoxW, NONCLIENTMETRICSW, PostMessageW, PostQuitMessage,
    RegisterClassW, RegisterWindowMessageW, SPI_GETNONCLIENTMETRICS, STM_SETICON,
    SW_SHOWNOACTIVATE, SendMessageW, SetForegroundWindow, SetTimer, SetWindowLongPtrW,
    SetWindowTextW, SystemParametersInfoW, TPM_RETURNCMD, TrackPopupMenuEx, TranslateMessage,
    WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_DESTROY, WM_DRAWITEM, WM_HOTKEY, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MEASUREITEM, WM_NULL, WM_RBUTTONUP, WM_SETFONT, WM_TIMER, WNDCLASSW, WS_CHILD,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
};
use windows::core::{PCWSTR, PWSTR, w};

use crate::db::Database;
use crate::error::{AppError, Result};
use crate::icons::{IconCache, wide_str};
use crate::launch;
use crate::launcher::{
    ItemRecord, build_menu, find_record, placement_for_point, placement_for_tray_rect, scale,
};
use crate::model::{MenuNode, build_tree};
use crate::paths::AppPaths;

pub const WM_TRAYICON_MSG: u32 = WM_APP + 1;
const TRAY_ICON_ID: u32 = 1;
const TRAY_CMD_EDITOR: u32 = 9001;
const TRAY_CMD_SETTINGS: u32 = 9002;
const TRAY_CMD_ABOUT: u32 = 9003;
const TRAY_CMD_EXIT: u32 = 9004;
const CLASS_NAME: PCWSTR = w!("TrayStartHiddenWindow");
const MUTEX_NAME: PCWSTR = w!("Local\\TrayStart.SingleInstance");

pub struct App {
    pub(crate) hwnd: HWND,
    nid: NOTIFYICONDATAW,
    mutex: HANDLE,
    pub(crate) db: Database,
    pub(crate) paths: AppPaths,
    // --- Shortcut Editor state (Phase 3) ---
    pub editor_hwnd: HWND,
    pub editor_tree: HWND,
    pub editor_list: HWND,
    pub editor_status: HWND,
    pub editor_buttons: Vec<HWND>,
    pub editor_selected: Option<i64>,
    pub editor_rows: Vec<crate::editor::EditorRow>,
    pub editor_expanded: std::collections::HashSet<i64>,
    pub editor_tree_map: std::collections::HashMap<isize, i64>,
    pub editor_focus_list: bool,
    pub dialog: Option<Box<crate::editor::DialogState>>,
    // --- Settings / hotkey state (Phase 4) ---
    pub hotkey: Option<crate::settings::Hotkey>,
    pub hotkey_desired: Option<crate::settings::Hotkey>,
    /// Settings toggle: compact (small) launcher icons/rows.
    pub small_launcher_icons: bool,
    pub launcher_open: bool,
    // --- Phase 6: menu font + theme caches ---
    pub menu_font: HFONT,
    pub menu_font_owned: bool,
    pub menu_font_dpi: u32,
    /// Dialog/editor font (lfMessageFont), cached per DPI (Phase A
    /// visual refresh). The launcher popup keeps using menu_font.
    pub dialog_font: HFONT,
    pub dialog_font_owned: bool,
    pub dialog_font_dpi: u32,
    pub menu_theme: HTHEME,
    pub(crate) icons: IconCache,
    pub(crate) windows_dir: PathBuf,
    pub(crate) dpi: u32,
    taskbar_created: u32,
    // Boxed so record addresses stay stable while menu dwItemData pointers
    // to them are built (Vec reallocations must not move pointees).
    #[allow(clippy::vec_box)]
    current_records: Vec<Box<ItemRecord>>,
    com_initialized: bool,
}

/// Entry point. Returns `Ok` on clean exit and when another instance is
/// already running.
pub fn run() -> Result<()> {
    let started = std::time::Instant::now();
    // Per-monitor DPI awareness V2, before any window exists.
    let dpi_hr =
        unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
    crate::dbglog::log(&format!("SetProcessDpiAwarenessContext -> {dpi_hr:?}"));

    // Single-instance enforcement.
    // SAFETY: name is a static NUL-terminated wide string.
    let mutex = unsafe { CreateMutexW(None, false, MUTEX_NAME) }?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        // SAFETY: handle returned above is ours.
        unsafe {
            let _ = CloseHandle(mutex);
        }
        return Ok(());
    }

    // STA COM for shell APIs used during the session.
    // SAFETY: called once on the UI thread before any other COM use.
    let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let com_initialized = hr.is_ok();

    // Common-controls classes (list/tree views, SysLink) must be
    // registered before any dialog creates them — About can be the
    // first window shown (tray menu) without the Editor ever opening.
    crate::editor::init_common_controls();

    let windows_dir = windows_dir();

    // Persistent storage: resolve layout, open + validate the database
    // (a damaged file aborts startup untouched), migrate, seed a fresh
    // database, then reconcile any interrupted file operations.
    let paths = AppPaths::resolve()?;
    paths.ensure_layout()?;
    // Loading popup (best-effort): visible during DB/seed work below.
    let startup_popup = show_startup_popup("Loading TrayStart\u{2026}");
    // Resolve any interrupted restore before touching the database.
    let recovered = crate::backup::recover_interrupted(&paths).unwrap_or_else(|e| {
        crate::dbglog::log(&format!("restore recovery failed (continuing): {e}"));
        0
    });
    if recovered > 0 {
        crate::dbglog::log(&format!("startup recovery performed {recovered} action(s)"));
    }
    let db_existed = paths.db_file.is_file()
        && std::fs::metadata(&paths.db_file)
            .map(|m| m.len() > 0)
            .unwrap_or(false);
    let mut db = Database::open(&paths.db_file)?;
    if db_existed {
        match db.integrity_ok() {
            Ok(true) => {}
            Ok(false) => {
                return Err(AppError::Message(format!(
                    "The TrayStart database appears damaged (integrity check failed) \
                     and was left unchanged:\n{}\nRestore it from a backup, or remove \
                     it manually to start over.",
                    paths.db_file.display()
                )));
            }
            Err(e) => {
                return Err(AppError::Message(format!(
                    "The TrayStart database could not be verified and was left \
                     unchanged:\n{}\n{e}",
                    paths.db_file.display()
                )));
            }
        }
    }
    db.migrate()?;
    crate::shortcuts::seed_if_needed(&mut db, &paths, &windows_dir)?;
    let orphans = crate::shortcuts::reconcile_orphans(&db, &paths).unwrap_or_else(|e| {
        crate::dbglog::log(&format!("orphan reconcile failed (continuing): {e}"));
        0
    });
    crate::dbglog::log(&format!(
        "startup: database ready, orphans_reconciled={orphans}"
    ));
    crate::settings::reconcile_startup(&db);

    let hinstance = HINSTANCE(
        unsafe { GetModuleHandleW(PCWSTR::null()) }
            .map_err(AppError::from)?
            .0,
    );

    let wc = WNDCLASSW {
        lpfnWndProc: Some(wnd_proc),
        hInstance: hinstance,
        lpszClassName: CLASS_NAME,
        ..Default::default()
    };
    // SAFETY: `wc` is fully initialised and borrowed only for the call.
    let atom = unsafe { RegisterClassW(&wc) };
    if atom == 0 {
        if com_initialized {
            unsafe { CoUninitialize() };
        }
        unsafe {
            let _ = CloseHandle(mutex);
        }
        return Err(AppError::Message("RegisterClassW failed".into()));
    }

    let hwnd = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            w!("TrayStart"),
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            Some(hinstance),
            None,
        )
    }?;

    let mut icons = IconCache::new();
    // Prefer the embedded application icon (resource id 1, compiled by
    // build.rs from assets/tray.ico); fall back to extracting Notepad's
    // icon on unexpected failure.
    let tray_icon = {
        let dpi_now = unsafe { GetDpiForWindow(hwnd) };
        let size = scale(32, if dpi_now == 0 { 96 } else { dpi_now });
        // MAKEINTRESOURCEW(1) is a small-integer-as-pointer; the lint
        // suggestion (ptr::dangling) would give the wrong value.
        #[allow(clippy::manual_dangling_ptr)]
        let loaded = unsafe {
            windows::Win32::UI::WindowsAndMessaging::LoadImageW(
                Some(hinstance),
                PCWSTR(1 as *const u16),
                windows::Win32::UI::WindowsAndMessaging::IMAGE_ICON,
                size,
                size,
                windows::Win32::UI::WindowsAndMessaging::IMAGE_FLAGS(0),
            )
        };
        match loaded {
            Ok(handle) => {
                let icon = windows::Win32::UI::WindowsAndMessaging::HICON(handle.0);
                if !icon.is_invalid() {
                    icons.insert_cached(PathBuf::from("TrayStart.exe"), icon);
                    icon
                } else {
                    let tray_icon_path = windows_dir.join("System32").join("notepad.exe");
                    icons.icon_for(&tray_icon_path, 32).unwrap_or_default()
                }
            }
            Err(_) => {
                let tray_icon_path = windows_dir.join("System32").join("notepad.exe");
                icons.icon_for(&tray_icon_path, 32).unwrap_or_default()
            }
        }
    };

    let mut nid = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_ICON_ID,
        uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
        uCallbackMessage: WM_TRAYICON_MSG,
        hIcon: tray_icon,
        ..Default::default()
    };
    for (i, u) in "TrayStart".encode_utf16().enumerate() {
        nid.szTip[i] = u;
    }

    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };

    let app = Box::new(App {
        hwnd,
        nid,
        mutex,
        db,
        paths,
        editor_hwnd: HWND::default(),
        editor_tree: HWND::default(),
        editor_list: HWND::default(),
        editor_status: HWND::default(),
        editor_buttons: Vec::new(),
        editor_selected: None,
        editor_rows: Vec::new(),
        editor_expanded: std::collections::HashSet::new(),
        editor_tree_map: std::collections::HashMap::new(),
        editor_focus_list: false,
        dialog: None,
        hotkey: None,
        hotkey_desired: None,
        small_launcher_icons: false,
        launcher_open: false,
        menu_font: HFONT::default(),
        menu_font_owned: false,
        menu_font_dpi: 0,
        dialog_font: HFONT::default(),
        dialog_font_owned: false,
        dialog_font_dpi: 0,
        menu_theme: HTHEME(0),
        icons,
        windows_dir,
        dpi: 96,
        taskbar_created,
        current_records: Vec::new(),
        com_initialized,
    });
    let app_ptr = Box::into_raw(app);

    // Associate the App with the hidden window before the loop starts, so
    // no tray callback can arrive before the pointer is installed.
    let _ = unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, app_ptr as isize) };

    // SAFETY: app_ptr points at the live App for the duration of the loop.
    let app_ref = unsafe { &*app_ptr };
    let added = unsafe { Shell_NotifyIconW(NIM_ADD, &app_ref.nid) };
    crate::dbglog::log(&format!(
        "tray add={} tray_icon_invalid={} window_dpi={} gle={:?}",
        added.as_bool(),
        tray_icon.is_invalid(),
        unsafe { GetDpiForWindow(hwnd) },
        unsafe { GetLastError() },
    ));
    crate::dbglog::log(&format!(
        "startup tray ready in {} ms",
        started.elapsed().as_millis()
    ));
    // Pre-warm popup caches (menu font/theme + every item icon) so
    // the first real popup after a cold boot does not pay cold
    // extraction costs mid-click. Runs under the startup popup's
    // "Loading..." phase; failures are non-fatal.
    {
        // SAFETY: app_ptr is the live App.
        let app_mut = unsafe { &mut *app_ptr };
        app_mut.ensure_menu_font();
        app_mut.ensure_menu_theme();
        let prewarm_dpi = app_mut.dpi;
        let icon_logical = app_mut.launcher_icon_logical();
        match app_mut.load_tree() {
            Ok(tree) => {
                let mut records: Vec<Box<crate::launcher::ItemRecord>> = Vec::new();
                let mut actions: HashMap<u32, PathBuf> = HashMap::new();
                match build_menu(
                    &tree,
                    &mut app_mut.icons,
                    &app_mut.windows_dir,
                    prewarm_dpi,
                    icon_logical,
                    &mut records,
                    &mut actions,
                ) {
                    Ok(built) => built.destroy_all(),
                    Err(e) => {
                        crate::dbglog::log(&format!("popup prewarm build failed (continuing): {e}"))
                    }
                }
            }
            Err(e) => crate::dbglog::log(&format!("popup prewarm load failed (continuing): {e}")),
        }
        crate::dbglog::log_always(&format!(
            "popup prewarm done at {} ms",
            started.elapsed().as_millis()
        ));
    }
    startup_popup_ready(startup_popup);
    if !added.as_bool() {
        if !startup_popup.is_invalid() {
            // SAFETY: popup created above on this thread.
            unsafe {
                let _ = DestroyWindow(startup_popup);
            }
        }
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) };
        let _ = unsafe { Box::from_raw(app_ptr) };
        // Fields dropped here own nothing yet except mutex/icons (empty);
        // close the mutex explicitly because App has no Drop impl in Phase 1.
        return Err(AppError::Message(
            "Shell_NotifyIconW(NIM_ADD) failed".into(),
        ));
    }

    // Register the persisted global hotkey (if any). A startup conflict
    // is logged and kept as desired-but-inactive; Settings shows it.
    {
        // SAFETY: app_ptr is the live App.
        let app_mut = unsafe { &mut *app_ptr };
        let desired = crate::settings::load_desired_hotkey(&app_mut.db);
        app_mut.hotkey_desired = desired;
        app_mut.small_launcher_icons = crate::settings::load_small_launcher_icons(&app_mut.db);
        if let Some(hk) = desired {
            match app_mut.register_hotkey(hk) {
                Ok(()) => app_mut.hotkey = Some(hk),
                Err(e) => crate::dbglog::log(&format!("startup hotkey registration failed: {e}")),
            }
        }
    }

    // Debug reproduction hook: display one menu before entering the loop.
    match crate::dbglog::show_requested().as_deref() {
        Some("launcher") => {
            // SAFETY: app_ptr is the live App; pointer installed above.
            unsafe { &mut *app_ptr }.show_launcher();
        }
        Some("tray") => {
            // SAFETY: same as above.
            unsafe { &mut *app_ptr }.show_tray_menu();
        }
        Some("editor") => {
            // SAFETY: same as above.
            unsafe { &mut *app_ptr }.open_editor();
        }
        Some("settings") => {
            // SAFETY: same as above.
            unsafe { &mut *app_ptr }.open_settings();
        }
        Some("about") => {
            // SAFETY: same as above.
            unsafe { &mut *app_ptr }.open_about();
        }
        Some("props") => {
            // SAFETY: same as above.
            let app = unsafe { &mut *app_ptr };
            app.open_editor();
            if let Ok(shortcuts) = app.db.load_shortcuts()
                && let Some(first) = shortcuts.first()
            {
                app.edit_shortcut_props(first.id);
            }
        }
        _ => {}
    }

    message_loop();

    if !startup_popup.is_invalid() {
        // SAFETY: popup created above on this thread (may already be
        // timer-destroyed; DestroyWindow on a dead HWND fails soft).
        unsafe {
            let _ = DestroyWindow(startup_popup);
        }
    }
    // Clean shutdown, in ownership order: tray icon, cached GDI icons,
    // the leaked App box, the mutex handle, then COM.
    // SAFETY: app_ptr is still the live App.
    let app_ref = unsafe { &*app_ptr };
    if let Some(dialog) = &app_ref.dialog {
        let _ = unsafe { DestroyWindow(dialog.hwnd) };
    }
    if !app_ref.editor_hwnd.is_invalid() {
        // Editor WM_DESTROY cleanup runs synchronously during destroy.
        let _ = unsafe { DestroyWindow(app_ref.editor_hwnd) };
    }
    let _ = unsafe { Shell_NotifyIconW(NIM_DELETE, &app_ref.nid) };
    // SAFETY: same as above; no other thread touches the App.
    let mut app_owned = unsafe { Box::from_raw(app_ptr) };
    app_owned.unregister_hotkey();
    if app_owned.menu_font_owned && !app_owned.menu_font.is_invalid() {
        // SAFETY: handle created by ensure_menu_font.
        let _ = unsafe { DeleteObject(app_owned.menu_font.into()) };
    }
    if app_owned.dialog_font_owned && !app_owned.dialog_font.is_invalid() {
        // SAFETY: handle created by ensure_dialog_font.
        let _ = unsafe { DeleteObject(app_owned.dialog_font.into()) };
    }
    if app_owned.menu_theme.0 != 0 {
        // SAFETY: handle opened by ensure_menu_theme.
        let _ = unsafe { CloseThemeData(app_owned.menu_theme) };
    }
    app_owned.icons.destroy_all();
    let mutex = app_owned.mutex;
    let com_initialized = app_owned.com_initialized;
    drop(app_owned);
    // SAFETY: mutex handle from CreateMutexW is owned by us.
    unsafe {
        let _ = CloseHandle(mutex);
    }
    if com_initialized {
        // SAFETY: balanced with the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
    Ok(())
}

// --- startup popup (loading -> ready, auto-dismiss) -----------------------

const POPUP_TEXT_ID: i32 = 1;
const POPUP_TIMER_ID: usize = 1;

extern "system" fn startup_popup_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_TIMER | WM_LBUTTONDOWN => {
            // SAFETY: our own popup window.
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: matching KillTimer for the SetTimer in ready().
            unsafe {
                let _ = KillTimer(Some(hwnd), POPUP_TIMER_ID);
            }
            LRESULT(0)
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Show the borderless startup popup (bottom-right, no activation).
/// Returns its HWND (invalid on failure; startup continues either way).
fn show_startup_popup(text: &str) -> HWND {
    use windows::Win32::Graphics::Gdi::{
        COLOR_WINDOW, DEFAULT_GUI_FONT, GetStockObject, GetSysColorBrush,
    };
    let dpi = unsafe { GetDpiForSystem() };
    let dpi = if dpi == 0 { 96 } else { dpi };
    let hinstance = match unsafe { GetModuleHandleW(PCWSTR::null()) } {
        Ok(m) => HINSTANCE(m.0),
        Err(_) => return HWND::default(),
    };
    let class_icon = crate::settings::load_embedded_icon(32).unwrap_or_default();
    let wc = WNDCLASSW {
        lpfnWndProc: Some(startup_popup_proc),
        hInstance: hinstance,
        hIcon: class_icon,
        lpszClassName: w!("TrayStartStartupPopup"),
        hbrBackground: unsafe { GetSysColorBrush(COLOR_WINDOW) },
        ..Default::default()
    };
    // SAFETY: wc fully initialized; re-registration failure (already
    // registered) is harmless.
    let _ = unsafe { RegisterClassW(&wc) };

    let w = scale(330, dpi);
    let h = scale(64, dpi);
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTONEAREST) };
    let work = if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
        info.rcWork
    } else {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }
    };
    let x = work.right - w - scale(12, dpi);
    let y = work.bottom - h - scale(12, dpi);

    let popup = match unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(WS_EX_TOPMOST.0 | WS_EX_TOOLWINDOW.0),
            w!("TrayStartStartupPopup"),
            w!("TrayStart"),
            WINDOW_STYLE(WS_POPUP.0),
            x,
            y,
            w,
            h,
            None,
            None,
            Some(hinstance),
            None,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            crate::dbglog::log(&format!("startup popup create failed: {e}"));
            return HWND::default();
        }
    };

    let icon_px = scale(32, dpi);
    let icon_static = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            w!(""),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0 | 0x0003), // SS_ICON
            scale(10, dpi),
            (h - icon_px) / 2,
            icon_px,
            icon_px,
            Some(popup),
            None,
            Some(hinstance),
            None,
        )
    };
    if let Ok(icon_static) = icon_static
        && let Some(hicon) = crate::settings::load_embedded_icon(icon_px)
    {
        // SAFETY: valid control + icon handle borrowed for the call.
        unsafe {
            let _ = SendMessageW(
                icon_static,
                STM_SETICON,
                Some(WPARAM(hicon.0 as usize)),
                Some(LPARAM(0)),
            );
        }
    }

    let text_wide = wide_str(text);
    let text_static = unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("STATIC"),
            PCWSTR(text_wide.as_ptr()),
            WINDOW_STYLE(WS_CHILD.0 | WS_VISIBLE.0),
            scale(52, dpi),
            0,
            w - scale(52, dpi),
            h,
            Some(popup),
            Some(windows::Win32::UI::WindowsAndMessaging::HMENU(
                POPUP_TEXT_ID as *mut core::ffi::c_void,
            )),
            Some(hinstance),
            None,
        )
    };
    if let Ok(text_static) = text_static {
        // SAFETY: stock font handle is shared, never deleted by us.
        unsafe {
            let _ = SendMessageW(
                text_static,
                WM_SETFONT,
                Some(WPARAM(GetStockObject(DEFAULT_GUI_FONT).0 as usize)),
                Some(LPARAM(1)),
            );
        }
    }
    // SAFETY: popup is a valid created window.
    unsafe {
        let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(popup, SW_SHOWNOACTIVATE);
        // Force an immediate synchronous paint: startup continues
        // on this thread before the message loop runs, so queued
        // WM_PAINTs would otherwise wait and the card would sit
        // blank (unpainted) during the loading phase after a cold
        // boot. RedrawWindow+RDW_UPDATENOW paints now (incl.
        // children), no message pumping required.
        force_paint_now(popup);
    }
    popup
}

/// Synchronously paint a window (and children) now, without
/// pumping the message queue. `UpdateWindow` has no generated
/// binding in windows 0.101, so this uses the documented
/// `RedrawWindow` + `RDW_UPDATENOW` equivalent.
fn force_paint_now(hwnd: HWND) {
    use windows::Win32::Graphics::Gdi::{
        RDW_ALLCHILDREN, RDW_ERASE, RDW_INVALIDATE, RDW_UPDATENOW, REDRAW_WINDOW_FLAGS,
        RedrawWindow,
    };
    // SAFETY: hwnd is a live window owned by this process.
    let ok = unsafe {
        RedrawWindow(
            Some(hwnd),
            None,
            None,
            REDRAW_WINDOW_FLAGS(
                RDW_INVALIDATE.0 | RDW_ERASE.0 | RDW_UPDATENOW.0 | RDW_ALLCHILDREN.0,
            ),
        )
    };
    crate::dbglog::log(&format!(
        "force_paint_now hwnd={hwnd:?} -> {}",
        ok.as_bool()
    ));
}

/// Swap the startup popup to its ready state and arm the
/// auto-dismiss timer (2.5s; click also dismisses).
fn startup_popup_ready(popup: HWND) {
    if popup.is_invalid() {
        return;
    }
    let child = unsafe { GetDlgItem(Some(popup), POPUP_TEXT_ID) }.unwrap_or_default();
    if !child.is_invalid() {
        let wide = wide_str("TrayStart is ready");
        // SAFETY: valid child control, NUL-terminated text.
        unsafe {
            let _ = SetWindowTextW(child, PCWSTR(wide.as_ptr()));
            // Paint the swap synchronously (message loop may not
            // have started yet — see show_startup_popup).
            force_paint_now(popup);
        }
    }
    // SAFETY: valid popup window on this thread.
    unsafe {
        let _ = SetTimer(Some(popup), POPUP_TIMER_ID, 2500, None);
    }
}

fn windows_dir() -> PathBuf {
    std::env::var_os("SystemRoot")
        .or_else(|| std::env::var_os("windir"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Windows"))
}

fn message_loop() {
    let mut msg = MSG::default();
    loop {
        // SAFETY: `msg` is a valid out-parameter; standard pump.
        let got = unsafe { GetMessageW(&mut msg, None, 0, 0) };
        if got.0 == 0 || got.0 == -1 {
            break;
        }
        unsafe {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

pub(crate) extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        // SAFETY: hwnd/wparam/lparam originate from the native dispatcher.
        unsafe { dispatch(hwnd, msg, wparam, lparam) }
    }));
    result.unwrap_or(LRESULT(0))
}

unsafe fn dispatch(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) };
    if ptr == 0 {
        if msg == WM_DESTROY {
            unsafe { PostQuitMessage(0) };
        }
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    // SAFETY: pointer installed by run() and valid until after the loop.
    let app = unsafe { &mut *(ptr as *mut App) };
    app.handle_message(hwnd, msg, wparam, lparam)
}

impl App {
    fn handle_message(&mut self, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
        if hwnd != self.hwnd {
            // Editor window, its controls, or a modal dialog.
            return match self.handle_editor_message(hwnd, msg, wparam, lparam) {
                Some(result) => result,
                None => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
            };
        }
        if self.taskbar_created != 0 && msg == self.taskbar_created {
            // Explorer restarted: re-add the tray icon.
            let _ = unsafe { Shell_NotifyIconW(NIM_ADD, &self.nid) };
            return LRESULT(0);
        }
        match msg {
            WM_HOTKEY => {
                if !self.launcher_open {
                    self.show_launcher();
                }
                LRESULT(0)
            }
            WM_DESTROY => {
                unsafe { PostQuitMessage(0) };
                LRESULT(0)
            }
            WM_MEASUREITEM => {
                self.on_measure(lparam.0 as *mut MEASUREITEMSTRUCT);
                LRESULT(1)
            }
            WM_DRAWITEM => {
                self.on_draw(lparam.0 as *const DRAWITEMSTRUCT);
                LRESULT(1)
            }
            x if x == WM_TRAYICON_MSG => {
                self.on_tray_event(lparam);
                LRESULT(0)
            }
            _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
        }
    }

    fn on_tray_event(&mut self, lparam: LPARAM) {
        let event = (lparam.0 & 0xFFFF) as u32;
        crate::dbglog::log(&format!("tray event={event:#x}"));
        match event {
            x if x == WM_LBUTTONUP => self.show_launcher(),
            x if x == WM_RBUTTONUP => self.show_tray_menu(),
            _ => {}
        }
    }

    fn refresh_dpi(&mut self) {
        let dpi = unsafe { GetDpiForWindow(self.hwnd) };
        if dpi != 0 && dpi != self.dpi {
            self.dpi = dpi;
            // Icons extracted at the old DPI would be scaled/blurry.
            self.icons.clear_all();
            if !self.editor_hwnd.is_invalid() {
                self.apply_editor_layout();
                self.refresh_editor(None);
            }
        }
    }

    /// The system menu font (lfMenuFont), created once per DPI and
    /// cached; falls back to the stock system font.
    pub(crate) fn ensure_menu_font(&mut self) -> HFONT {
        if !self.menu_font.is_invalid() && self.menu_font_dpi == self.dpi {
            return self.menu_font;
        }
        if self.menu_font_owned && !self.menu_font.is_invalid() {
            // SAFETY: handle created by CreateFontIndirectW below.
            let _ = unsafe { DeleteObject(self.menu_font.into()) };
            self.menu_font = HFONT::default();
            self.menu_font_owned = false;
        }
        let mut ncm = NONCLIENTMETRICSW {
            cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        // SAFETY: ncm is a valid, correctly-sized out-buffer.
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETNONCLIENTMETRICS,
                std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
                Some(&mut ncm as *mut NONCLIENTMETRICSW as *mut std::ffi::c_void),
                windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        if ok.is_ok() {
            // SAFETY: LOGFONTW from the system metrics call.
            let hf = unsafe { CreateFontIndirectW(&ncm.lfMenuFont) };
            if !hf.is_invalid() {
                self.menu_font = hf;
                self.menu_font_owned = true;
                self.menu_font_dpi = self.dpi;
                return hf;
            }
        }
        self.menu_font = HFONT(unsafe { GetStockObject(SYSTEM_FONT) }.0);
        self.menu_font_owned = false;
        // Deliberately do NOT cache the DPI: if font creation failed
        // transiently (e.g. cold boot), retry on the next popup
        // instead of pinning the fallback for the whole session.
        self.menu_font
    }

    /// Dialog/editor font: the system message font (lfMessageFont),
    /// cached per DPI like the menu font. Used for editor panes,
    /// toolbar/status controls, and all modal dialog children.
    /// The launcher popup keeps using ensure_menu_font.
    pub(crate) fn ensure_dialog_font(&mut self) -> HFONT {
        if !self.dialog_font.is_invalid() && self.dialog_font_dpi == self.dpi {
            return self.dialog_font;
        }
        if self.dialog_font_owned && !self.dialog_font.is_invalid() {
            // SAFETY: handle created by CreateFontIndirectW below.
            let _ = unsafe { DeleteObject(self.dialog_font.into()) };
            self.dialog_font = HFONT::default();
            self.dialog_font_owned = false;
        }
        let mut ncm = NONCLIENTMETRICSW {
            cbSize: std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
            ..Default::default()
        };
        // SAFETY: ncm is a valid, correctly-sized out-buffer.
        let ok = unsafe {
            SystemParametersInfoW(
                SPI_GETNONCLIENTMETRICS,
                std::mem::size_of::<NONCLIENTMETRICSW>() as u32,
                Some(&mut ncm as *mut NONCLIENTMETRICSW as *mut std::ffi::c_void),
                windows::Win32::UI::WindowsAndMessaging::SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        if ok.is_ok() {
            // SAFETY: LOGFONTW from the system metrics call.
            let hf = unsafe { CreateFontIndirectW(&ncm.lfMessageFont) };
            if !hf.is_invalid() {
                self.dialog_font = hf;
                self.dialog_font_owned = true;
                self.dialog_font_dpi = self.dpi;
                return hf;
            }
        }
        self.dialog_font = HFONT(unsafe { GetStockObject(SYSTEM_FONT) }.0);
        self.dialog_font_owned = false;
        self.dialog_font_dpi = self.dpi;
        self.dialog_font
    }

    pub(crate) fn ensure_menu_theme(&mut self) -> HTHEME {
        if self.menu_theme.0 == 0 {
            self.menu_theme = unsafe { OpenThemeData(Some(self.hwnd), w!("Menu")) };
        }
        self.menu_theme
    }

    /// Load the launcher tree fresh from the database, so changes are
    /// reflected on the next popup without restarting the app.
    pub(crate) fn load_tree(&self) -> Result<Vec<MenuNode>> {
        let categories = self.db.load_categories()?;
        let shortcuts = self.db.load_shortcuts()?;
        build_tree(&categories, &shortcuts, &self.paths.shortcuts_dir)
    }

    fn show_launcher(&mut self) {
        let build_started = std::time::Instant::now();
        // Refresh the icon-size toggle from the DB each popup (also
        // covers values changed by a backup restore).
        self.small_launcher_icons = crate::settings::load_small_launcher_icons(&self.db);
        self.refresh_dpi();
        self.current_records.clear();
        let mut actions: HashMap<u32, PathBuf> = HashMap::new();

        let load_started = std::time::Instant::now();
        let tree = match self.load_tree() {
            Ok(tree) => tree,
            Err(e) => {
                show_error(self.hwnd, &format!("Failed to load launcher data:\n{e}"));
                return;
            }
        };

        let icon_logical = self.launcher_icon_logical();
        let built = match build_menu(
            &tree,
            &mut self.icons,
            &self.windows_dir,
            self.dpi,
            icon_logical,
            &mut self.current_records,
            &mut actions,
        ) {
            Ok(m) => m,
            Err(e) => {
                self.current_records.clear();
                show_error(self.hwnd, &format!("Failed to build launcher menu:\n{e}"));
                return;
            }
        };

        crate::dbglog::log(&format!(
            "launcher load_tree took {} ms; build+load took {} ms ({} records)",
            load_started.elapsed().as_millis(),
            build_started.elapsed().as_millis(),
            self.current_records.len()
        ));
        for (i, b) in self.current_records.iter().enumerate() {
            crate::dbglog::log(&format!(
                "record[{i}] addr={:#x} text={:?} cat={} icon_invalid={} dpi={}",
                std::ptr::addr_of!(**b) as usize,
                b.text,
                b.is_category,
                b.icon.is_invalid(),
                self.dpi
            ));
        }
        crate::dbglog::log(&format!(
            "show_launcher actions={} records={}",
            actions.len(),
            self.current_records.len()
        ));

        let (x, y, flags) = self.popup_placement();
        // First-popups diagnostics (cold-boot blank-menu reports):
        // logged unconditionally for the first few popups so a
        // post-reboot autostart instance leaves evidence even
        // without TRAYSTART_DEBUG set.
        static POPUP_SEQ: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let popup_n = POPUP_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        let diag = popup_n <= 3;
        if diag {
            let font = self.ensure_menu_font();
            let theme = self.ensure_menu_theme();
            let invalid_icons = self
                .current_records
                .iter()
                .filter(|r| r.icon.is_invalid())
                .count();
            crate::dbglog::log_always(&format!(
                "popup#{popup_n} pre-present dpi={} font_invalid={} theme={:#x} records={} icons_invalid={invalid_icons} built_ms={}",
                self.dpi,
                font.is_invalid(),
                theme.0,
                self.current_records.len(),
                build_started.elapsed().as_millis()
            ));
        }
        // Tray-menu idiom: foreground the owner so the popup dismisses
        // correctly on outside clicks.
        let fg_ok = unsafe { SetForegroundWindow(self.hwnd) };
        if diag {
            crate::dbglog::log_always(&format!(
                "popup#{popup_n} SetForegroundWindow -> {}",
                fg_ok.as_bool()
            ));
        }
        // Construction-vs-presentation split: everything before the
        // TrackPopupMenuEx call is the visible-popup latency budget
        // (the call itself makes the menu visible immediately after).
        crate::dbglog::log(&format!(
            "launcher ready to present at {} ms from entry",
            build_started.elapsed().as_millis()
        ));
        // SAFETY: root is a live popup menu; records/actions outlive the call.
        self.launcher_open = true;
        let track_started = std::time::Instant::now();
        let mut ret =
            unsafe { TrackPopupMenuEx(built.root, flags | TPM_RETURNCMD.0, x, y, self.hwnd, None) };
        // Cold-boot first-click failure: TrackPopupMenuEx can return
        // instantly without showing (foreground acquisition not yet
        // effective). A human dismiss (Esc/outside click) takes far
        // longer, so an instant 0 is safe to retry once, re-foregrounding
        // first. This also warms caches for the retry's draw pass.
        if ret.0 == 0 && track_started.elapsed() < std::time::Duration::from_millis(100) {
            if diag {
                crate::dbglog::log_always(&format!(
                    "popup#{popup_n} TrackPopupMenuEx instant-fail ({} ms), retrying once",
                    track_started.elapsed().as_millis()
                ));
            }
            let _ = unsafe { SetForegroundWindow(self.hwnd) };
            ret = unsafe {
                TrackPopupMenuEx(built.root, flags | TPM_RETURNCMD.0, x, y, self.hwnd, None)
            };
        }
        self.launcher_open = false;
        crate::dbglog::log(&format!(
            "launcher TrackPopupMenuEx -> {} gle={:?}",
            ret.0,
            unsafe { GetLastError() }
        ));
        if diag {
            crate::dbglog::log_always(&format!(
                "popup#{popup_n} TrackPopupMenuEx -> {} gle={:?} after {} ms",
                ret.0,
                unsafe { GetLastError() },
                track_started.elapsed().as_millis()
            ));
        }
        let _ = unsafe { PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
        // Destroy every created menu (children first): destroying only
        // the root leaked the submenus (~5 handles per popup).
        built.destroy_all();
        self.current_records.clear();

        let cmd = ret.0 as u32;
        if cmd != 0
            && let Some(exe) = actions.get(&cmd)
            && let Err(e) = launch::launch(exe, self.hwnd)
        {
            show_error(
                self.hwnd,
                &format!("Failed to launch:\n{}\n\n{e}", exe.display()),
            );
        }
    }

    fn show_tray_menu(&mut self) {
        let menu = match unsafe { windows::Win32::UI::WindowsAndMessaging::CreatePopupMenu() } {
            Ok(m) => m,
            Err(e) => {
                show_error(self.hwnd, &format!("Failed to create tray menu:\n{e}"));
                return;
            }
        };

        struct Item {
            label: &'static str,
            id: u32,
            disabled: bool,
        }
        let items = [
            Item {
                label: "Shortcut Editor",
                id: TRAY_CMD_EDITOR,
                disabled: false,
            },
            Item {
                label: "Settings",
                id: TRAY_CMD_SETTINGS,
                disabled: false,
            },
            Item {
                label: "About",
                id: TRAY_CMD_ABOUT,
                disabled: false,
            },
            Item {
                label: "Exit",
                id: TRAY_CMD_EXIT,
                disabled: false,
            },
        ];
        let mut buffers: Vec<Vec<u16>> = Vec::new();
        let mut ok = true;
        for (idx, item) in items.iter().enumerate() {
            let mut buf = wide_str(item.label);
            let len = buf.len() as u32 - 1;
            buffers.push(std::mem::take(&mut buf));
            let buf = buffers.last().unwrap();
            let mut state = MENU_ITEM_STATE(0);
            if item.disabled {
                state |= MFS_DISABLED | MFS_GRAYED;
            }
            let mii = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                // MIIM_STRING is required for dwTypeData to be stored;
                // without it items are inserted with empty text.
                fMask: MIIM_FTYPE | MIIM_ID | MIIM_STATE | MIIM_DATA | MIIM_STRING,
                fType: MFT_STRING,
                fState: state,
                wID: item.id,
                hSubMenu: Default::default(),
                hbmpChecked: Default::default(),
                hbmpUnchecked: Default::default(),
                dwItemData: 0,
                dwTypeData: PWSTR(buf.as_ptr() as *mut u16),
                cch: len,
                hbmpItem: Default::default(),
            };
            // SAFETY: `buf` is owned by `buffers` and outlives the call;
            // `mii` is fully initialised.
            let ins = unsafe {
                windows::Win32::UI::WindowsAndMessaging::InsertMenuItemW(
                    menu, idx as u32, true, &mii,
                )
            };
            crate::dbglog::log(&format!(
                "tray insert {:?} -> {ins:?} gle={:?}",
                item.label,
                unsafe { GetLastError() }
            ));
            if ins.is_err() {
                ok = false;
                break;
            }
        }

        crate::dbglog::log(&format!("tray menu item count={}", unsafe {
            GetMenuItemCount(Some(menu))
        }));
        if crate::dbglog::is_enabled() {
            // Verify strings were stored (MIIM_STRING) by reading one back.
            let mut buf = vec![0u16; 64];
            let mut q = MENUITEMINFOW {
                cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
                fMask: MIIM_STRING,
                dwTypeData: PWSTR(buf.as_mut_ptr()),
                cch: buf.len() as u32,
                ..Default::default()
            };
            // SAFETY: buffer/measure are valid for the call.
            let r = unsafe { GetMenuItemInfoW(menu, TRAY_CMD_EXIT, false, &mut q) };
            let text = String::from_utf16_lossy(&buf[..(q.cch as usize).min(buf.len())]);
            crate::dbglog::log(&format!("tray stored Exit string -> {r:?} {text:?}"));
        }
        let (x, y, flags) = self.popup_placement();
        let mut cmd: u32 = 0;
        if ok {
            let _ = unsafe { SetForegroundWindow(self.hwnd) };
            // SAFETY: menu is live; buffers outlive the call.
            let ret =
                unsafe { TrackPopupMenuEx(menu, flags | TPM_RETURNCMD.0, x, y, self.hwnd, None) };
            let _ = unsafe { PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0)) };
            cmd = ret.0 as u32;
            crate::dbglog::log(&format!(
                "tray TrackPopupMenuEx -> {cmd} gle={:?}",
                unsafe { GetLastError() }
            ));
        }
        let _ = unsafe { DestroyMenu(menu) };

        match cmd {
            TRAY_CMD_EXIT => unsafe { PostQuitMessage(0) },
            TRAY_CMD_EDITOR => self.open_editor(),
            TRAY_CMD_SETTINGS => self.open_settings(),
            TRAY_CMD_ABOUT => self.open_about(),
            _ => {}
        }
    }

    fn popup_placement(&self) -> (i32, i32, u32) {
        // Preferred: anchor to the tray icon's own rectangle (works for
        // tray clicks and for global-hotkey invocation alike).
        let ident = NOTIFYICONIDENTIFIER {
            cbSize: std::mem::size_of::<NOTIFYICONIDENTIFIER>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ICON_ID,
            guidItem: Default::default(),
        };
        if let Ok(rect) = unsafe { Shell_NotifyIconGetRect(&ident) }
            && rect.right > rect.left
            && rect.bottom > rect.top
        {
            let monitor = unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) };
            let mut mi = MONITORINFO {
                cbSize: std::mem::size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
                let p = placement_for_tray_rect(rect, mi.rcWork, self.dpi);
                crate::dbglog::log(&format!(
                    "placement tray_rect=({},{},{},{}) work=({},{},{},{}) -> x={} y={} flags={:#x}",
                    rect.left,
                    rect.top,
                    rect.right,
                    rect.bottom,
                    mi.rcWork.left,
                    mi.rcWork.top,
                    mi.rcWork.right,
                    mi.rcWork.bottom,
                    p.x,
                    p.y,
                    p.flags
                ));
                return (p.x, p.y, p.flags);
            }
        }
        let mut point = POINT::default();
        let _ = unsafe { GetCursorPos(&mut point) };
        let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let work = if unsafe { GetMonitorInfoW(monitor, &mut mi) }.as_bool() {
            mi.rcWork
        } else {
            RECT {
                left: point.x,
                top: point.y,
                right: point.x + 800,
                bottom: point.y + 600,
            }
        };
        let p = placement_for_point(point, work, self.dpi);
        crate::dbglog::log(&format!(
            "placement point=({},{}) work=({},{},{},{}) dpi={} -> x={} y={} flags={:#x}",
            point.x,
            point.y,
            work.left,
            work.top,
            work.right,
            work.bottom,
            self.dpi,
            p.x,
            p.y,
            p.flags
        ));
        (p.x, p.y, p.flags)
    }

    fn record_for(&self, data: usize) -> Option<&ItemRecord> {
        find_record(&self.current_records, data)
    }

    pub(crate) fn launcher_icon_logical(&self) -> i32 {
        if self.small_launcher_icons {
            crate::launcher::SMALL_ICON_LOGICAL_PX
        } else {
            crate::launcher::ICON_LOGICAL_PX
        }
    }

    pub(crate) fn launcher_row_logical(&self) -> i32 {
        if self.small_launcher_icons {
            crate::launcher::SMALL_ROW_LOGICAL_PX
        } else {
            crate::launcher::ROW_LOGICAL_PX
        }
    }

    fn on_measure(&mut self, mis: *mut MEASUREITEMSTRUCT) {
        if mis.is_null() {
            return;
        }
        // SAFETY: the system hands us a valid MEASUREITEMSTRUCT for the call.
        let mis = unsafe { &mut *mis };
        let row_h = scale(self.launcher_row_logical(), self.dpi) as u32;
        mis.itemHeight = row_h;
        let font = self.ensure_menu_font();
        let record = self.record_for(mis.itemData);
        crate::dbglog::log(&format!(
            "MEASURE CtlID={} itemID={} itemData={:#x} hit={:?} dpi={}",
            mis.CtlID,
            mis.itemID,
            mis.itemData,
            record.map(|r| r.text.as_str()),
            self.dpi
        ));
        let text_w = match record {
            Some(r) => self.measure_text_width(font, &r.text),
            None => scale(220, self.dpi),
        };
        let icon_px = scale(self.launcher_icon_logical(), self.dpi);
        let mut width =
            scale(10, self.dpi) + icon_px + scale(8, self.dpi) + text_w + scale(12, self.dpi);
        if record.is_some_and(|r| r.is_category) {
            width += scale(24, self.dpi);
        }
        width = width.clamp(scale(240, self.dpi), scale(640, self.dpi));
        mis.itemWidth = width as u32;
    }

    fn measure_text_width(&self, font: HFONT, text: &str) -> i32 {
        // SAFETY: DC and font are released/deselected before return.
        unsafe {
            let dc = GetDC(Some(self.hwnd));
            if dc.is_invalid() {
                return scale(160, self.dpi);
            }
            let old = SelectObject(dc, font.into());
            let wide: Vec<u16> = text.encode_utf16().collect();
            let mut size = windows::Win32::Foundation::SIZE::default();
            let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
            SelectObject(dc, old);
            ReleaseDC(Some(self.hwnd), dc);
            size.cx
        }
    }

    fn on_draw(&mut self, dis: *const DRAWITEMSTRUCT) {
        if dis.is_null() {
            return;
        }
        // SAFETY: the system hands us a valid DRAWITEMSTRUCT for the call.
        let dis = unsafe { &*dis };
        let font = self.ensure_menu_font();
        let theme = self.ensure_menu_theme();
        let record_opt = self.record_for(dis.itemData);
        crate::dbglog::log(&format!(
            "DRAW CtlID={} itemID={} itemData={:#x} state={:#x} rc=({},{},{},{}) hit={:?}",
            dis.CtlID,
            dis.itemID,
            dis.itemData,
            dis.itemState.0,
            dis.rcItem.left,
            dis.rcItem.top,
            dis.rcItem.right,
            dis.rcItem.bottom,
            record_opt.map(|r| r.text.as_str())
        ));
        let Some(record) = record_opt else {
            return;
        };

        let selected = dis.itemState.0 & ODS_SELECTED.0 != 0;
        let bg = if selected {
            COLOR_HIGHLIGHT
        } else {
            COLOR_MENU
        };
        let fg = if selected {
            COLOR_HIGHLIGHTTEXT
        } else {
            COLOR_MENUTEXT
        };

        // SAFETY: all GDI objects used here are either borrowed from the
        // DRAWITEMSTRUCT, cached here (not deleted), or stock objects.
        unsafe {
            // Selected rows prefer the native Menu theme rendering
            // (Win11 popup highlight); fall back to the classic color.
            let themed = if selected && theme.0 != 0 {
                let r = DrawThemeBackground(
                    theme,
                    dis.hDC,
                    MENU_POPUPITEM.0,
                    MPI_HOT.0,
                    &dis.rcItem,
                    None,
                );
                crate::dbglog::log(&format!("theme hot draw -> {r:?}"));
                r.is_ok()
            } else {
                false
            };
            if !themed {
                let _ = FillRect(dis.hDC, &dis.rcItem, GetSysColorBrush(bg));
            }
            let old = SelectObject(dis.hDC, font.into());
            SetBkMode(dis.hDC, TRANSPARENT);
            SetTextColor(dis.hDC, COLORREF(GetSysColor(fg)));

            let icon_px = scale(self.launcher_icon_logical(), self.dpi);
            let ix = dis.rcItem.left + scale(10, self.dpi);
            let iy = dis.rcItem.top + ((dis.rcItem.bottom - dis.rcItem.top) - icon_px) / 2;
            if !record.icon.is_invalid() {
                let r = DrawIconEx(
                    dis.hDC,
                    ix,
                    iy,
                    record.icon,
                    icon_px,
                    icon_px,
                    0,
                    None,
                    DI_NORMAL,
                );
                crate::dbglog::log(&format!(
                    "DrawIconEx -> {r:?} gle={:?} font_invalid={} old_invalid={}",
                    GetLastError(),
                    font.is_invalid(),
                    old.is_invalid()
                ));
            } else {
                crate::dbglog::log("DrawIconEx skipped: icon invalid");
            }

            let mut text_rect = dis.rcItem;
            text_rect.left = ix + icon_px + scale(8, self.dpi);
            text_rect.right -= if record.is_category {
                scale(30, self.dpi)
            } else {
                scale(10, self.dpi)
            };
            let mut wide: Vec<u16> = record.text.encode_utf16().collect();
            let drawn = DrawTextW(
                dis.hDC,
                &mut wide,
                &mut text_rect as *mut RECT,
                DT_LEFT | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS | DT_NOPREFIX,
            );
            crate::dbglog::log(&format!(
                "DrawText {:?} -> {} gle={:?} rect=({},{},{},{}) fg={:#x}",
                record.text,
                drawn,
                GetLastError(),
                text_rect.left,
                text_rect.top,
                text_rect.right,
                text_rect.bottom,
                GetSysColor(fg)
            ));

            if record.is_category {
                let mut chevron_rect = dis.rcItem;
                chevron_rect.left = chevron_rect.right - scale(30, self.dpi);
                chevron_rect.right -= scale(6, self.dpi);
                let mut chevron: [u16; 1] = [0x203A]; // '›'
                DrawTextW(
                    dis.hDC,
                    &mut chevron,
                    &mut chevron_rect as *mut RECT,
                    DT_RIGHT | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                );
            }

            SelectObject(dis.hDC, old);
        }
    }
}

pub(crate) fn show_info(hwnd: HWND, title: &str, message: &str) {
    let text = wide_str(message);
    let caption = wide_str(title);
    // SAFETY: strings are NUL-terminated and borrowed only for the call.
    let _ = unsafe {
        MessageBoxW(
            Some(hwnd),
            PCWSTR(text.as_ptr()),
            PCWSTR(caption.as_ptr()),
            MB_OK | windows::Win32::UI::WindowsAndMessaging::MB_ICONINFORMATION,
        )
    };
}

pub(crate) fn confirm(hwnd: HWND, message: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{IDYES, MB_ICONWARNING, MB_YESNO};
    let text = wide_str(message);
    // SAFETY: string is NUL-terminated and borrowed only for the call.
    let result = unsafe {
        MessageBoxW(
            Some(hwnd),
            PCWSTR(text.as_ptr()),
            w!("TrayStart"),
            MB_YESNO | MB_ICONWARNING,
        )
    };
    result == IDYES
}

pub(crate) fn show_error(hwnd: HWND, message: &str) {
    let text = wide_str(message);
    // SAFETY: strings are NUL-terminated and borrowed only for the call.
    let _ = unsafe {
        MessageBoxW(
            Some(hwnd),
            PCWSTR(text.as_ptr()),
            w!("TrayStart"),
            MB_ICONERROR | MB_OK,
        )
    };
}

// Keep NonNull referenced for future window-association work (Phase 3+).
#[allow(dead_code)]
fn _assert_nonnull(_: NonNull<App>) {}
