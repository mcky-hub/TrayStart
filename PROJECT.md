# TrayStart — Project Documentation

Native Windows system-tray application launcher, written in Rust against
Win32 (`windows` crate). No web technologies, no services, no telemetry, no
administrator privileges for normal operation.

See the original specification (project brief) for full requirements.
This document is updated after every completed phase so a future session
can resume without the original conversation.

## Status

| Phase | State |
|---|---|
| 1 — Native proof of concept (tray, hardcoded cascading menus) | **Complete (pending user manual-UI approval)** |
| 2 — SQLite + shortcut management | Not started |
| 3 — Native Shortcut Editor | Not started |
| 4 — Settings, hotkey, startup, Explorer-restart hardening | Not started (basic TaskbarCreated re-add present since Phase 1) |
| 5 — Backup / recovery | Not started |
| 6 — UI polish / performance | Not started |
| 7 — Production-readiness audit / release hardening | Not started |

## Environment (verified 2026-12-26)

- Windows 11 Pro, build 26300, AMD64
- rustc/cargo 1.101.0, stable `x86_64-pc-windows-msvc` (only installed target)
- Visual Studio Build Tools with VC x86/x64 tools (`vswhere`); Windows SDKs
  10.0.19041.0 / 10.0.22621.0 / 10.0.26100.0
- `cl`/`link`/`rc` are **not** on PATH, but rustc locates the MSVC linker
  itself — verified by successful builds. No installation was required.

## Dependencies

| Crate | Purpose |
|---|---|
| `windows` 0.101.0 (`default-features = false`) | All Win32/COM bindings. Features: `Win32_Foundation`, `Win32_Graphics_Gdi`, `Win32_Security`, `Win32_Storage_FileSystem`, `Win32_System_Com`, `Win32_System_LibraryLoader`, `Win32_System_Registry`, `Win32_System_Threading`, `Win32_UI_Controls`, `Win32_UI_HiDpi`, `Win32_UI_Shell`, `Win32_UI_WindowsAndMessaging` |

No other runtime crates in Phase 1. `Cargo.lock` is committed.
Planned (Phase 2, not yet added): `rusqlite` with bundled SQLite.

## Architecture (Phase 1)

Single UI thread, event-driven, no polling, no worker threads.

```
src/
├── main.rs      windows_subsystem="windows"; startup panic guard; error MessageBox
├── app.rs       hidden HWND_MESSAGE window, wndproc (catch_unwind boundary),
│                tray add/remove, TaskbarCreated recovery, single-instance
│                mutex, COM STA init, popup display, owner-draw handlers
├── dbglog.rs    opt-in diagnostic log (env TRAYSTART_DEBUG; local temp file)
├── launcher.rs  HMENU tree construction (owner-drawn items), DPI scaling,
│                pure popup-placement logic
├── model.rs     hardcoded prototype menu tree (Phase 1 only)
├── icons.rs     ExtractIconExW / SHGetFileInfoW extraction + HICON cache
├── launch.rs    ShellExecuteExW wrapper
└── error.rs     unified AppError
```

Key decisions:

- Menus via `CreatePopupMenu` + `InsertMenuItemW` with `MFT_OWNERDRAW`
  rows; `WM_MEASUREITEM`/`WM_DRAWITEM` render a 32-logical-px icon, text,
  and a manually drawn `›` chevron for categories. Selection returns via
  `TPM_RETURNCMD` with globally unique IDs mapped to targets.
- `DestroyMenu(root)` only — Win32 destroys associated submenus with it.
- Row records are `Box`ed so `dwItemData` pointers stay stable while the
  tree is being built.
- Placement is a pure function of cursor point + monitor `rcWork`
  (`TPM_WORKAREA`), detecting bottom/top taskbars; unit-tested.
- DPI: `SetProcessDpiAwarenessContext(PER_MONITOR_AWARE_V2)` at runtime.
  No embedded manifest yet (Phase 6/7).
- Tray icon is extracted from `notepad.exe` for the POC; the production
  embedded application icon arrives in Phase 7.
- Single instance: named mutex `Local\TrayStart.SingleInstance`
  (`ERROR_ALREADY_EXISTS` → silent exit 0).
- Fixture paths resolve from `%SystemRoot%` (env), never a fixed drive.
  Note: `regedit.exe` lives in `%SystemRoot%`, not `System32` (fixed
  during Phase 1 after an existence check caught it).
- `SEE_MASK_NOINHERITCLASS` (0x80) is a local constant; windows 0.101
  does not generate it.
- `ExtractIconExW` returns the largest available icon size and
  `DrawIconEx` scales it to the row size. Exact-size extraction per DPI
  is a Phase 6 refinement (possible softness above 100% DPI).

## Database schema

Phase 2 (not yet implemented). Planned: `categories(id, name,
parent_id, display_order)`, `shortcuts(id, category_id, display_name,
managed_lnk, display_order)`, `settings(key, value)`, schema-version
table; foreign keys enforced; `%LOCALAPPDATA%\TrayStart\` layout with
`launcher.db`, `shortcuts\`, `backups\`, `logs\`.

## Windows API integration (Phase 1)

`Shell_NotifyIconW` (add/delete, `TaskbarCreated` re-add),
`TrackPopupMenuEx`, `InsertMenuItemW`, `CreatePopupMenu`/`DestroyMenu`,
`ShellExecuteExW`, `ExtractIconExW`, `SHGetFileInfoW`, `CreateMutexW`,
`RegisterWindowMessageW`, `MonitorFromPoint`/`GetMonitorInfoW`,
`GetDpiForWindow`, `CoInitializeEx(STA)`. All `unsafe` is isolated in
small helpers with `// SAFETY:` comments; the `extern "system"` wndproc
wraps dispatch in `catch_unwind`.

## Phase 1 test results (actual, 2026-12-26)

Automated:

- `cargo fmt --check` — pass
- `cargo clippy --all-targets -- -D warnings` — pass
- `cargo test` — **9/9 pass** (menu-tree shape/depth; fixture paths rooted
  under `%SystemRoot%`; DPI scaling at 96/120/144/192; popup placement
  for bottom/top taskbar and left/right edges; owner-draw record
  pointee-address lookup regression test)
- `cargo build --release` — pass; `target\release\traystart.exe`
  220,160 bytes (0.21 MB), SHA-256
  `012DD0184CC1C6FE15D1ABE0C76CB17E5876E3081326908B1DB3B1E4E6CB932E`
  (supersedes the pre-fix 193,536-byte build below)
- Live smoke (release exe): starts and stays alive; working set
  11.27 MB; no main window (`MainWindowHandle = 0`, no console);
  second instance exits immediately with code 0 leaving exactly one
  process; idle CPU 0.00 s over a 3 s sample. (Test harness then forced
  termination; the app's own Exit path is covered by manual test below.)
- Fixture existence on this machine: notepad, cmd, msconfig, taskmgr,
  control, charmap, explorer, powershell, regedit (windows root) — all
  present. No fixture was launched by automated tests.

Blank-menu fix (after first user manual test — menus opened but showed
no text/icons): three root causes, all fixed and verified locally with
opt-in debug logging plus screenshots of the displayed popup:

1. `record_for` compared `dwItemData` against the address of the `Box`
   slot in the Vec (`&&Box` through `Iterator::find`) instead of the
   pointee, so every `WM_MEASUREITEM`/`WM_DRAWITEM` lookup missed.
   Fixed via `launcher::find_record` + regression test.
2. Tray-menu `MENUITEMINFOW` lacked `MIIM_STRING`, so `dwTypeData`
   strings were never stored (items inserted `Ok` but empty).
3. `InsertMenuItemW(..., 0, true, ...)` prepends at position 0, which
   reversed both menus; now inserts at the running index.

Re-verified after the fix: fmt/clippy `-D warnings` clean, 9/9 tests,
release build + smoke (10.5 MB working set, single-instance, no
leftover process), debug log shows lookup hits with `DrawIconEx` Ok
and `DrawText` drawing all rows, tray string readback returns "Exit",
and screenshots show correct order (Notepad → Accessories) with icons
and text at 125% DPI. User re-test of the tray-click experience is
still the acceptance gate for Phase 1.

Not yet verified by the agent (requires human eyes on the desktop) —
see manual instructions in the Phase 1 report: visual match to the
reference screenshot, icon sharpness, submenu hover/click behaviour,
keyboard navigation, Escape/outside-click dismissal, multi-monitor and
DPI behaviour, per-fixture launching, right-click menu + Exit cleanup,
Explorer-restart recovery, repeated open/close resource growth.

## Known limitations (Phase 1)

- Hardcoded menu tree; no SQLite, editor, settings, or hotkey yet.
- Shortcut Editor / Settings / About tray items are disabled placeholders.
- No embedded manifest or application icon resource yet.
- Single-click category expansion is native hover behaviour (to be
  judged against the screenshot during manual testing — gate item).
- Icon cache is keyed by path at first-use DPI; DPI-change refresh is
  deferred to Phase 6.
- Placement uses the cursor point (tray-icon rect refinement possible
  later).

## Build & run

```powershell
cargo build --release
.\target\release\traystart.exe   # appears in the system tray; no window
```

Left-click tray icon → launcher popup. Right-click → menu (Exit quits).
