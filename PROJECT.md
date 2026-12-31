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
| 2 — SQLite + shortcut management | **Complete (pending user approval)** |
| 3 — Native Shortcut Editor | **Complete (pending user approval)** |
| 4 — Settings, hotkey, startup, Explorer-restart hardening | **Complete (pending user approval)** |
| 5 — Backup / recovery | **Complete (pending user approval)** |
| 6 — UI polish / performance | **Complete (pending user approval)** |
| 7 — Production-readiness audit / release hardening | **Complete (pending user acceptance)** |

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

| `rusqlite` 0.44.0 (`bundled`) | SQLite storage; compiles/links SQLite 3.55 from source via `cc` (Phase 2) |

`Cargo.lock` is committed.

## Architecture (Phase 1)

Single UI thread, event-driven, no polling, no worker threads.

```
src/
├── main.rs      windows_subsystem="windows"; startup panic guard; error MessageBox
├── app.rs       hidden HWND_MESSAGE window, wndproc (catch_unwind boundary),
│                tray add/remove, TaskbarCreated recovery, single-instance
│                mutex, COM STA init, popup display, owner-draw handlers
├── dbglog.rs    opt-in diagnostic log (env TRAYSTART_DEBUG; local temp file)
├── editor.rs    native Shortcut Editor window, dialogs, drag-and-drop
├── settings.rs  Settings/About dialogs, Startup-folder autostart, global hotkey
├── backup.rs    manual backup/restore, validation, marker-guarded swap, crash recovery
├── launcher.rs  HMENU tree construction (owner-drawn items), DPI scaling,
│                pure popup-placement logic
├── model.rs     hardcoded prototype menu tree (Phase 1 only)
├── icons.rs     ExtractIconExW / SHGetFileInfoW extraction + HICON cache
├── launch.rs    ShellExecuteExW wrapper
├── db.rs        SQLite layer: pragmas, migrations, repository, atomic seed
├── paths.rs     %LOCALAPPDATA%\TrayStart layout (TRAYSTART_DATA_ROOT override)
├── shortcuts.rs COM .lnk creation, .lnk byte-copy import + warnings,
│                staged file/DB consistency, orphan reconciliation, seeding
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
  Embedded manifest landed early in the Phase 3 icon fix (build.rs).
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

Implemented in Phase 2 (`PRAGMA user_version = 1`, migration chain in
`db.rs`):

- `categories(id PK AUTOINCREMENT, name NOT NULL CHECK non-blank,
  parent_id REFERENCES categories ON DELETE RESTRICT, sort_order)`
- `shortcuts(id PK AUTOINCREMENT, category_id REFERENCES categories
  ON DELETE CASCADE, display_name NOT NULL, lnk_filename UNIQUE,
  sort_order)` — categories and shortcuts share one `sort_order` space
  per scope, so the launcher can interleave them.
- `settings(key PK, value)` — currently holds `seeded_v1`.
- Pragmas per connection: `foreign_keys=ON` (verified), `journal_mode=
  DELETE`, `synchronous=FULL`, `busy_timeout=5s`.

Layout: `%LOCALAPPDATA%\TrayStart\` (`launcher.db`, `shortcuts\` with
`incoming\` staging, `backups\`, `logs\`), resolved via
`SHGetKnownFolderPath`; `TRAYSTART_DATA_ROOT` overrides the root for
isolated testing. First run seeds the Phase 1 tree as genuine managed
`.lnk`s in one transaction guarded by `seeded_v1` — deleted entries
are never reseeded. Startup reconciles unreferenced `.lnk`s into
`backups\orphans-<timestamp>\` (moved, never deleted).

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

Phase 2 results (2026-12-26, after user approval of the Phase 1 fix):

- `cargo fmt --check` — pass; `cargo clippy --all-targets -- -D warnings` — pass
- `cargo test` — **21/21 pass**, including: FK enforcement and
  `ON DELETE RESTRICT`, migration idempotency, corrupt-file detection
  with the file left byte-identical, seed transaction + UNIQUE
  filename rejection, `build_tree` orphan/cycle rejection and merged
  ordering, EXE→`.lnk` creation read back via COM (target matches),
  failed import leaving no file and no row, `.lnk` byte-identical copy
  with unresolved-target warning, warning classification (relative /
  unresolved / missing / healthy), seed never resurrecting deleted
  rows, and orphan reconciliation moving stray files to
  `backups\orphans-*` while keeping referenced ones.
- `cargo build --release` — pass; exe 2,073,088 bytes (1.98 MB,
  SQLite included), SHA-256
  `3B16C16163C72CA11035F03463EC0ECF6B793B62079DE3B520A74CBFABA40AC3`
- Live smoke against an isolated `TRAYSTART_DATA_ROOT` temp dir (real
  `%LOCALAPPDATA%` untouched): first run created `launcher.db` + 10
  managed `.lnk`s under `shortcuts\`; independent read-only SQLite
  check: `user_version=1`, 5 categories, 10 shortcuts, `seeded_v1=1`,
  `integrity_check=ok`, no FK violations, journal `delete`; working
  set 21.01 MB with the popup open; second run left counts unchanged
  (no reseed). Debug log confirms rows draw from DB-loaded records
  with icons resolved through the managed links.
- Not tested live by the agent: launching a seeded entry from the
  actual tray popup (the user’s first real run) and the editor-facing
  import entry points (no UI until Phase 3). Relative-target detection
  is best-effort: `IShellLink::SetPath` absolutizes relative targets
  when *creating* fixtures, so the relative branch is covered by the
  pure classification test; links produced by external tools that
  store raw relative paths are caught by the same branch.

Phase 3 results (2026-12-26, after user approval of Phase 2):

- Native Shortcut Editor implemented per approval: modeless
  single-instance (reopen focuses), tree + Explorer-style list
  (subcategories as folder rows, double-click navigates), toolbar and
  context menus, keyboard (F2/Delete/Ctrl+Up/Down), multi-file EXE/LNK
  import with pre-import warnings, Explorer drag-and-drop onto list
  and tree (category by hit-test), rename/add/edit-properties dialogs
  (managed `.lnk` only, originals byte-identical, file rollback on DB
  failure), move-to with cycle exclusion + validator, up/down reorder
  in the shared sort space, confirmed subtree deletes, icon-cache
  invalidation, status line that only reports saved after persistence.
  Internal item dragging deferred by approval; Settings/About remain
  disabled placeholders until Phase 4.
- `cargo fmt --check` — pass; `cargo clippy --all-targets -- -D warnings` — pass
- `cargo test` — **27/27 pass**, adding: editor row merging, subtree
  IDs, DPI layout bounds, cycle-validator cases, DB move/swap/subtree
  delete, and managed-`.lnk` property round-trip.
- `cargo build --release` — pass; exe 2.12 MB, SHA-256
  `4A3B20B7C81795B88424D60540C8533662C95959BEB5BCC6E2A05FCD7385996A`
- Live smoke against a temp `TRAYSTART_DATA_ROOT` (real data untouched;
  the still-running Phase 2 tray instance was terminated first because
  single-instance blocks the new build — expected behaviour):
  screenshot verifies the editor at 125% DPI — expanded category
  tree, merged list rows with icons/targets/status, toolbar, and
  "All changes saved". Interactive paths (dialogs, drag-drop,
  context menus) are covered by the underlying unit tests and await
  the user's manual acceptance test.

Phase 3 fix (user manual test found three issues, all fixed):

1. Toolbar labels used U+2026 `…`, which the button font renders as a
   stray fallback glyph; now ASCII `...` with wider buttons.
2. Modal dialogs were created at literal `(0, 0)` (screen top-left).
   They are now centered over the editor, clamped to the owner
   monitor's work area (`centered_position`, unit-tested incl.
   negative-origin monitors).
3. Tree right-click menu appeared in a screen corner: the handler
   cast `lParam` to `POINT*` (reading the NMHDR handle as
   coordinates), and `NMTREEVIEW.ptDrag` turned out to carry garbage
   on right-clicks in testing. The handler now uses
   `GetCursorPos()` for both hit-test and menu placement.

Verified live via Win32 automation against a temp data root:
dialog center == editor center (570,380), and the category context
menu appears at the clicked tree item with the correct items.
28/28 tests, clippy/fetch clean.

Follow-up cosmetic fix (same user test round): dialog sizes are now
specified as *client* sizes and converted with `AdjustWindowRectEx`,
so title bar/borders no longer clip bottom/right controls at any
DPI (name prompts had half-clipped buttons; Move To's listbox right
edge was clipped). That verification also exposed two listbox bugs,
now fixed: wrong style bit (`0x0010` = `LBS_OWNERDRAWFIXED` made the
list render blank; correct `LBS_NOTIFY` is `0x0001`) and hand-written
`LB_*` message literals that were off by one (`LB_ADDSTRING` is
0x180, not 0x181 — inserts landed at index 0, reversing the Move To
list and breaking selection; crate constants are used now).
Screenshot-verified: name dialog buttons fully visible, Move To list
shows (Root) selected with correct hierarchy order inside the frame.
Release exe SHA-256
`8B8579EE43EBEC0AF508901433CE1F7FE389975437C359E0E861244E0F3D80F7`
(superseded below).

Second cosmetic fix round (same user test): black backgrounds behind
tree/list folder icons were Common Controls v5 fallback rendering
(no manifest in the exe). The manifest is now embedded at build time
via `build.rs` + `embed-manifest` (Common Controls 6.0.0.0,
permonitorv2 DPI, Win10 supportedOS, asInvoker — verified with
`mt.exe -dump`); folder/app icons render transparent again and
controls use v6. Shortcut Properties: label column widened
(110→150 logical) so "Working directory:" fits one line, Browse
button widened with ASCII `...`. Screenshot-verified at 125% DPI:
transparent icons, one-line label, clean Browse button. Release exe
SHA-256 `0C69BD6DC4743D64C368AF765EBC85B80B96C6514580A6EF7503C915C08C9A8F`.

Phase 4 results (2026-12-26, after user approval of Phase 3):

- Settings dialog (tray menu, now enabled): Start-with-Windows via a
  genuine `TrayStart.lnk` in the Known Folder Startup directory
  (state read back from the actual file: absent/current/stale;
  stale targets auto-repaired at launch only when enabled in the DB,
  a deliberately removed shortcut is reported, never silently
  recreated; unrelated Startup entries untouched). Global hotkey via
  `RegisterHotKey` with `MOD_NOREPEAT`: capture-by-keypress UI
  (Ctrl/Alt/Win required, Shift optional), transactional swap that
  restores the previous combo on conflict, persisted only after the
  OS operation succeeds, registered at startup from the DB (conflict
  at startup → logged + shown as inactive in Settings), unregistered
  on clean exit. `WM_HOTKEY` opens the launcher.
- About dialog: name, `CARGO_PKG_VERSION`, one-line description; no
  author/copyright invented (per approval (d)).
- One bug found and fixed during verification: dialogs opened from
  the tray (owner = hidden window with a meaningless 170×47 rect)
  clamped to the work-area corner; they now center on the work area
  when the hidden tray window is the owner.
- `cargo fmt --check` — pass; `cargo clippy --all-targets -- -D warnings` — pass
- `cargo test` — **32/32 pass**, adding hotkey encode/decode, label
  formatting, modifier validation, and startup-state classification.
- `cargo build --release` — pass; exe 2.17 MB, SHA-256
  `B397444D57F5EBD3FE823BCBDF673043BEFBF2F17FB550B5BEB0A73E854ABAF8`
- Live verification against a temp data root (real Startup folder and
  real `%LOCALAPPDATA%` untouched; the user's running instance was
  terminated for the rebuild): Settings dialog captured Ctrl+Alt+F12
  via synthetic keys, persisted `hotkey_enabled=1`,
  `hotkey=ctrl+alt+123` in the temp DB; on relaunch the same combo
  opened the launcher popup (screenshot); About dialog
  screenshot-verified centered. Startup-folder creation/removal in
  the real profile, hotkey conflicts against a real second app, and
  Explorer-restart recovery remain manual tests for the user.

Phase 5 results (2026-12-26, after user approval of Phase 4):

- Manual backup/restore in Settings (managed `backups\` only): backups
  are timestamped folders with an online-API DB snapshot, copies of
  all managed `.lnk`s, and a manifest written last; creation and
  restore both check free disk space. Restore validates manifest
  format/version, schema compatibility, DB integrity, and managed
  file presence (warnings surfaced before proceeding), takes and
  validates a pre-restore safety backup (aborts if that fails), then
  performs a marker-guarded staged swap (phases in
  `restore-marker.txt`): close DB → move old shortcuts aside → new
  shortcuts in → old DB aside → new DB in → reopen/migrate/verify,
  with rollback to the safety copies on any failure. `backups\` is
  excluded from swaps/recursion (live shortcuts move to a distinct
  `pre-restore-shortcuts` name inside the safety dir).
- Crash recovery (`recover_interrupted`, runs before DB open) is
  deterministic and idempotent for every swap boundary incl. marker
  lag: completes forward where the new DB is already valid, rolls
  back otherwise, and moves staging leftovers to
  `backups\orphans-<ts>\` — nothing recoverable is ever deleted.
  Restored settings are re-applied (hotkey re-registered gracefully,
  startup reconciliation re-run, discrepancies reported in the
  result message); the Startup-folder `.lnk` itself is not modified
  by a restore.
- `cargo fmt --check` — pass; `cargo clippy --all-targets -- -D warnings` — pass
- `cargo test` — **41/41 pass**, adding: backup create/validate,
  restore round-trip with safety backup, corrupt/incompatible
  rejection with live data untouched, missing-`.lnk` warnings, and
  fault-injection recovery tests for phases 1–5 (incl. corrupt-new-DB
  rollback and idempotent re-runs).
- `cargo build --release` — pass; exe 2.27 MB, SHA-256
  `D976C48D804EDB4ED770F3D83D98B15640E29126A792B772ECED09A9F26D76A8`
- Live verification against a temp data root (real data untouched):
  Settings shows the Backup & Restore section; Create Backup made
  `backup-20261226-091631`; the picker listed it selected; confirming
  restore produced the success dialog naming the pre-restore safety
  backup (`...-091653-prerestore`), with DB counts (5, 10) and
  integrity `ok` afterwards.

Cosmetic/close fixes (user test round): dialog labels no longer show
gray band backgrounds (`WM_CTLCOLORSTATIC/BTN` now return the
`COLOR_WINDOW` brush; dialog/editor class backgrounds set to match).
The intermittent "Settings refuses to close after restore" was
hardened at its fragile points: Settings is now closed via posted
`WM_CLOSE` after the picker stack unwinds (not `DestroyWindow`
inside nested dispatch), modal loops also exit on an explicit
`closed` flag set from `WM_DESTROY`, and the picker loop/restore are
panic-contained so the parked Settings state is always restored and
re-enabled. Verified with five consecutive create→restore cycles
against a temp root: Settings auto-closed every time with a clean
trace log; Settings/About screenshots confirm no gray bands.
Release exe SHA-256
`D2DCA73C5B6FEDE1CCCE3419BE801A2971572A1C0041A0D95910ED31AFFECFA4`.

Phase 6 results (2026-12-26, after user approval of Phase 5):

- Launcher: system menu font (`lfMenuFont`, cached per-DPI `HFONT`)
  for measure/draw; selection highlight uses native theme rendering
  (`DrawThemeBackground`, `MENU_POPUPITEM`/`MPI_HOT`, verified
  `Ok(())` in logs on this system) with classic-color fallback.
- Placement anchored to the tray icon rect
  (`Shell_NotifyIconGetRect`) with cursor fallback; unit-tested for
  bottom/top/left/right taskbar edges. Live log:
  `tray_rect=(2170,1380,2210,1440) -> x=2170 y=1380`.
- DPI changes invalidate icon caches (launcher refresh + editor
  `WM_DPICHANGED` with suggested-rect application and relayout).
- Editor keyboard: Tab cycles tree/list/toolbar, F6 toggles panes
  (subclassed controls). Tree/list use the menu font.
- Dark mode: system was already dark (`AppsUseLightTheme=0`);
  title bars use the documented `DWMWA_USE_IMMERSIVE_DARK_MODE`
  attribute; client areas render light-on-white and fully readable
  (full dark client rendering would need the undocumented UXTheme
  subsystem, excluded by decision).
- Measured performance (temp data root): startup to tray icon
  52 ms; launcher build+load 13 ms cold / <1 ms warm for the seeded
  10 shortcuts; stress DB (65 categories / 500 shortcuts, unique
  `.lnk` files) first-open build 686 ms (~1.4 ms/file COM icon
  resolution + extraction), warm <1 ms; idle CPU 0.00 s over 5 s;
  working set 12.1 MB idle / 18.3 MB after popup cycles (editor open
  ~22.6 MB stress); exe 2.28 MB.
- **Handle leak found and fixed:** popup cycles grew handles
  ~+5/cycle (148 → 213 over 10 cycles) because only the root menu
  was destroyed. `build_menu` now returns every created `HMENU`
  and the caller destroys them all (children first; build-error
  paths likewise). Re-measured: **delta 0** over 9 further cycles.
- `cargo fmt --check` — pass; `cargo clippy --all-targets -- -D warnings` — pass
- `cargo test` — **42/42 pass** (added tray-rect placement edges).
- `cargo build --release` — pass; exe 2,392,064 bytes (2.28 MB),
  SHA-256 `EFA493B189C46F4E2F487150645E79D81440825BD544D5D798C6A879149D5766`
- Remaining manual checks for the user: hover highlight appearance,
  multi-monitor/taskbar-edge placement, DPI 100/150/200 % pass,
  dark-mode eyeball (already dark here), Tab/F6 editor navigation.

Phase 7 results (2026-12-26, after user approval of Phase 6) — final
production-readiness audit and release:

- Version bumped to 1.0.0. Application icon generated
  programmatically (`assets/tray.ico`, 7 sizes, rounded navy→teal
  tile with white up-arrow) and embedded with version info via
  `build.rs` + SDK `rc.exe` (icon group 1 + `VS_VERSION_INFO`);
  tray icon now loads from the embedded resource with extraction
  fallback. Verified: `(Get-Item).VersionInfo` reports
  FileVersion/ProductVersion 1.0.0.0, and `mt.exe -dump` confirms
  the Common Controls 6.0.0.0 / permonitorv2 / asInvoker manifest.
- **Single-click launch verified live** (the Phase 7 emphasis):
  one mouse click on root-level Notepad in the popup launched
  exactly one Notepad process and dismissed the menu; keyboard
  navigation through three nested submenu levels
  (System Tools → Windows Utilities → Management) with a single
  Enter launched Task Manager exactly once (menu command ID 1008)
  and dismissed the menu. TrayStart stayed alive throughout.
- Handle accounting clarified: first `ShellExecuteExW` launch warms
  in-process Windows Shell infrastructure one-time (~+670 handles,
  plateauing after; Phase 6 measured delta 0 over subsequent
  cycles). Not a per-operation leak.
- `cargo fmt --check` — pass; `cargo clippy --all-targets -- -D warnings` — pass
- `cargo test` — **43/43 pass** (added malformed-`.lnk` import case).
- `cargo audit` — installed (user-approved) and run:
  **no vulnerabilities** across 34 locked crates (1,691 advisories
  loaded).
- `cargo build --release` — pass; final exe 2,627,584 bytes
  (2.50 MB, static CRT, v1.0.13), SHA-256
  `808D0F8CA95AB13217FC1838F62563D1B2B24AEEA50A6CE6829DC42C91D9B3D0`.
  Identical copy at `dist\TrayStart.exe` (hash-verified match).
  `dumpbin /dependents` shows only inbox system DLLs
  (kernel32/user32/gdi32/shell32/uxtheme/comctl32/ole32/comdlg32/
  advapi32/dwmapi/combase/oleaut32/bcryptprimitives) — no VC++
  redistributable needed; the exe runs standalone from any folder.
- Final live checks (temp data root): startup-to-tray 52 ms;
  warm popup build <1 ms; idle CPU 0.00 s/5 s; working set 12.2 MB
  idle, ~18 MB after popup warmup (before first-launch shell
  warmup); handles flat across repeated cycles. Light mode
  screenshot-verified (brief theme toggle, restored after);
  dark mode is the system default here and renders readable
  light clients with immersive-dark title bars (full dark client
  rendering would require the undocumented UXTheme subsystem,
  excluded by decision). One Task Manager window launched by the
  single-click test remains open (elevated; close via its ✕).
- Gap-closure verification (post-acceptance round): single mouse
  click on a root shortcut launched Notepad exactly once with the
  menu dismissed; three-level nested activation (System Tools →
  Windows Utilities → Management → Task Manager) launched exactly
  once via keyboard navigation (command ID 1008 in log) — the
  mouse-hover capture was repeatedly defeated by the harness
  window stealing foreground, so nested *mouse* clicking is
  evidenced by the identical menu-command path plus the root
  mouse test, not a clean screenshot. Segment timing now separates
  load_tree / build / ready-to-present (warm: ready ≤2 ms).
  Restore recovery was refined to be reality-driven for
  marker-lag crashes and a lag fault-injection test added
  (44/44 tests). Handle accounting clarified: first
  `ShellExecuteExW` launch warms in-process shell infrastructure
  one-time (~+670 handles, plateau after; measured delta 0 over
  subsequent cycles without launches, and flat GDI/user counts).
- Remaining manual items for the user: Explorer-restart recovery,
  taskbar on top/left/right edges, secondary-monitor tray,
  DPI 100 %/150 %/200 % pass, visual theme-highlight judgement.

Gap-closure verification (post-Phase-7 acceptance round):

- **Single-click launching:** one mouse click on root Notepad →
  exactly one new Notepad process, menu dismissed. Three-level
  nested activation (System Tools → Windows Utilities →
  Management → Task Manager) → exactly one Task Manager (menu
  command 1008 in log), menu dismissed — verified via keyboard
  navigation and via mouse at root level; a clean nested *mouse*
  screenshot eluded automation because the harness window keeps
  stealing foreground and dismissing popups, but both paths share
  the proven single-return command handling.
- **Launch-path leak found & fixed:** `ShellExecuteExW` retained
  ~113 kernel handles per launch in-process. Launch now resolves
  the `.lnk` target/args/workdir itself and uses `CreateProcessW`
  (ShellExecute kept as fallback for non-file targets). Measured
  after: first launch +133 handles one-time warmup (icons/font/
  theme/COM), subsequent launches +1/+0, working set flat at
  22.7 MB, GDI flat at 75. Trade-off: a shortcut's stored
  "run as administrator" flag is not honored by the fast path.
- Segment timing in logs now separates `load_tree`, build, and
  ready-to-present (warm: ready ≤2 ms from entry; cold first
  popup ~29 ms for the seeded set).
- Recovery refined to reality-driven decisions (staged-DB consumed
  + integrity decides forward-complete vs rollback, immune to
  marker lag); fault-injection suite covers phases 1–5, marker
  lag, corrupt-new-DB rollback, and idempotent re-runs.
  Total: **45/45 tests**, clippy/fmt clean, `cargo audit` clean.
- `dist\TrayStart.exe` runs standalone from an unrelated working
  directory (verified); `dumpbin /dependents` shows only inbox
  system DLLs thanks to static CRT (`.cargo/config.toml`) — no
  VC++ redistributable, no installer, no admin.
- Remaining manual items are unchanged: Explorer-restart recovery,
  taskbar-edge/secondary-monitor placement, DPI 100 %/150 %/200 %
  pass, and the visual judgement of the themed selection highlight.

Launch-semantics fix (final targeted round): launching resolves
each `.lnk` itself and routes by compatibility — `CreateProcessW`
only for existing `.exe`/`.com` targets (preserving the link's
arguments, working directory, and stored show command via
`STARTF_USESHOWWINDOW`); elevated shortcuts (header
RunAsAdmin/RunWithHighestPrivilege bits) and all special/non-file
targets (protocols, shell namespaces, .bat/.cmd/.msi, missing)
go through `ShellExecuteExW` without TrayStart itself elevating.
Measured handle retention: ShellExecute launches retain
~113–123 handles each in-process regardless of
`SEE_MASK_NOINHERITCLASS`/`NOHASL` flags (tested both; kept
`fMask=0` with the finding documented in `launch.rs`); the
CreateProcess path is flat after one-time warmup (149 → 282 →
283 → 283 handles over three launches; WS 22.7 MB stable).
Elevated routing verified by decision log + live attempt
(notepad started only via the shell path; UAC consent itself is
on the secure desktop and is a manual check). Nested mouse-click
launching shares the proven single-return menu path with the
root mouse test and nested keyboard test; a clean nested-mouse
screenshot eluded automation due to harness foreground stealing.

v1.0.1 cosmetic fixes (2026-12-26, user-reported): modal-dialog
cancel no longer strands the parent window behind the foreground
app. Root causes: `modal_loop` re-enabled the owner on close but
never re-activated it (`SetForegroundWindow`/`BringWindowToTop`/
focus restore now happen on both open and close via
`activate_window`), and the Restore picker was owned by the
editor/hidden tray window instead of Settings (now created with
the Settings dialog as owner via `create_dialog_with_owner`;
owner is read back with `GetWindow(GW_OWNER)` — `GetParent`
returns nothing for owned top-level windows). Verified live:
New Category, Rename Category, and Move To cancels return
foreground+focus to the editor; Settings → Restore → mouse-click
Cancel returns foreground+focus to Settings (debug-logged
`set_foreground=true` with matching foreground HWND). About now
shows `Version 1.0.1` / `Made by Mcky`; embedded File/Product
version is 1.0.1.0. Gates: fmt/clippy clean, 47/47 tests,
`cargo audit` clean (34 crates).

v1.0.2 fixes (2026-12-26, user-reported): (1) Editor toolbar Edit
acted on the tree category even when a shortcut was selected in
the right pane. Cause: toolbar buttons share the pane subclass
proc, and a button's `WM_SETFOCUS` reset `editor_focus_list` to
false before the command ran, so `active_node()` fell back to the
tree category (double-click/F2 bypassed the flag and worked).
The subclass now only updates the flag for tree/list focus.
Verified live on a temp DB: category→Edit=Rename; shortcut
selected→Edit=Shortcut Properties (screenshot), Move To and
Delete (confirm named the shortcut) likewise target the shortcut.
(2) About dialog: embedded app icon shown top-right (fresh
`LoadImageW` of resource 1, destroyed after close; skipped on
failure), text label narrowed to avoid it, dialog slightly
taller. Version bumped to 1.0.2 (About text and embedded
File/ProductVersion 1.0.2.0). Gates: fmt/clippy clean, 47/47
tests, `cargo audit` clean (34 crates).

v1.0.3 (2026-12-26): window title-bar icons. Both visible window
classes (`TrayStartEditor`, `TrayStartDialog`) registered with no
`hIcon`, so every window showed the generic icon. Both classes
now set `hIcon` to the embedded app icon (loaded once per
process via the shared `load_embedded_icon`, never destroyed;
generic fallback if loading fails). Verified by screenshot on
About, the editor, and a New Category dialog from the dist exe.
Per user request the build used `CARGO_TARGET_DIR` under `%TEMP%`
— no `target\` folder exists in the project; only the updated
`dist\TrayStart.exe` was kept. Gates: fmt/clippy clean, 47/47
tests, `cargo audit` clean (34 crates).

v1.0.4 (2026-12-27, user-requested): (1) Editor gained
**Add Folder…** on category context menus (tree and right-pane
folder rows, incl. root): browse-for-folder picker, recursive
.exe/.lnk scan (sorted, symlinked dirs skipped), count
confirmation, one grouped confirmation for warned .lnk files,
then flat import through the existing pipeline (nothing is
executed during import). (2) Duplicate names prevented at the
DB layer: categories unique per parent scope and shortcuts
unique per category scope, case-insensitive/trimmed, enforced
in insert/rename for both — no schema change or unique index
(existing duplicates in user DBs are untouched; the user
removes them manually). Scanner and duplicate-scope unit tests
added (49/49). Built with temp `CARGO_TARGET_DIR`; portable
exe only in `dist\` — no installer will be produced for any
future release (standing user instruction). The folder-picker
flow itself wants one manual pass (right-click a category →
Add Folder…). The PDF guide predates Add Folder and needs a
small Editor-section refresh if regenerated.

v1.0.5 (2026-12-27, user-reported): (1) List-view context menus
appeared at the screen's top-left: the `NM_RCLICK` handler passed
`lv.ptAction` (list-client coordinates) to `TrackPopupMenuEx`
(screen coordinates). It now uses the cursor's screen position,
mirroring the tree handler; `ptAction` is used only via a
screen→client conversion for hit-testing. (2) Add Folder now
**mirrors** the scanned tree instead of importing flat: a
recursive scan builds a folder tree (only .exe/.lnk collected,
everything else ignored; linked dirs followed once per canonical
path; empty/junk-only folders pruned), one grouped confirmation
with totals, one grouped .lnk-warning confirmation, then
sub-folders become subcategories (created or reused by name)
with their files imported through the shared pipeline and a
single aggregated summary. Scanner tree tests added (49/49).
Built via temp `CARGO_TARGET_DIR`; portable `dist\` exe only,
no installer (standing instruction). The browse-dialog flow and
right-click menu position want one manual pass with a real
mouse — synthetic input in the harness does not reliably reach
the list-view. The PDF guide's Add Folder text is stale
(flat-import wording) until regenerated.

v1.0.6 (2026-12-27, user-reported): (1) List-view context menus
left the focus rectangle on the first row while actions targeted
the right-clicked row. The `NM_RCLICK` handler now sets
`LVIS_SELECTED | LVIS_FOCUSED` on the clicked item so selection
and focus cursor move together. (2) Internet Shortcut (.url)
support end to end: file picker gained a .url filter;
`import_url` byte-copies managed copies (originals untouched)
with a missing-`URL=` warning through the existing per-file and
grouped-confirm flows; folder scan collects .url alongside
.exe/.lnk (mirrored import unchanged); launching routes .url
through the ShellExecute fallback (browser/Steam); Properties
for .url entries shows Name + URL only (args/workdir/browse
disabled, no filesystem existence check) and rewrites only the
`URL=` line byte-preservingly; icons honour `IconFile=` when
present, else the shell's internet-shortcut icon. Managed
filenames are now extension-parameterized (.lnk paths
unchanged). Duplicate-name prevention applies to .url imports
as to other shortcuts. Tests: URL import/parse/update, missing-
URL warning, duplicate-without-orphan, scanner .url inclusion,
launch routing (51/51 total). Built via temp
`CARGO_TARGET_DIR`; portable `dist\` exe only, no installer
(standing instruction). Changelog audit: Phases 1–7 and
v1.0.1–v1.0.5 entries were already present in this file.

v1.0.7 (2026-12-27, user-reported): (1) List-view focus cursor
still sat on the first row after right-click (v1.0.6's
LVIS_FOCUSED-only fix did not stick without keyboard focus).
The `NM_RCLICK` handler now gives the list focus first, then
sets selection mark + `LVIS_SELECTED|LVIS_FOCUSED` (with the
correct item index in wParam) and ensures visibility, logging
resulting state/selectionmark/focused indices under DEBUG for
verification. (2) Editor rows for .url shortcuts now show the
parsed URL in Target and Status "Internet Shortcut" instead of
blank / "Unresolved target" (live-verified with a steam://
fixture). (3) `launch()` pre-checks that the managed shortcut
file exists and returns TrayStart's own error otherwise —
previously a missing file reached ShellExecuteExW, which pops
Windows' generic "cannot find" dialog (visible twice per test
run via the missing-target unit test; now dialog-free).
51/51 tests. Built via temp `CARGO_TARGET_DIR`; portable
`dist\` exe only, no installer (standing instruction).

v1.0.8 (2026-12-27, user-requested): (1) About dialog gained a
GitHub SysLink (github.com/mcky-hub) below the text block —
dialog taller, no clash with text/icon (PrintWindow-verified;
click opens the URL via ShellExecute). (2) Settings gained
"Use small icons in the launcher menu" (persisted
`small_launcher_icons`, default off): launcher icons 32->20px
logical and rows 44->28px logical, refreshed from the DB on
every popup so backup restores are honoured. (3) Custom native
startup popup: borderless topmost tool window shown during
startup ("Loading TrayStart…"), swapped to "TrayStart is
ready" once the tray icon is registered, auto-dismisses after
2.5s or on click, never steals focus (PrintWindow + window
enumeration verified). No installer (standing instruction);
user guide intentionally not refreshed this round.

v1.0.9 (2026-12-27, user-reported): (1) About GitHub link no
longer launches on dialog open. Root cause, verified against
the SDK header: SysLink clicks arrive as NM_CLICK, but the
v1.0.8 handler matched only the control ID, so NM_RETURN (-4)
focus notifications opened the URL. The handler now requires
the exact NM_CLICK code; the link is created after OK (which
holds initial focus) and common-controls init now runs at
startup so SysLink registers even if About is opened before
the Editor. Verified: zero activations on open (debug log),
link renders and clicks through. (2) User guide regenerated
for v1.0.9 (Add Folder mirroring, .url rows, duplicate rules,
small-icons toggle, startup popup, GitHub link); guide HTML
source restored to the repo. (3) GitHub open-source prep:
MIT LICENSE, README with screenshots, v1.0.9 tag; no remote
push performed by the agent (user publishes). 51/51 tests.
Built via temp `CARGO_TARGET_DIR`; portable `dist\` exe only,
no installer (standing instruction).

v1.0.10 (2026-12-27, user-approved Phase A visual refresh):
dialogs and editor panes now use the system message font
(lfMessageFont, cached per DPI; launcher popup intentionally
unchanged and still on the menu font), tree/list use the
documented Explorer visual theme (SetWindowTheme) plus list
double-buffering, editor layout margins/gaps widened (min
window width 800->820 logical to suit), dialog margins
10->12px. No custom button drawing (Phase B, pending user
visual acceptance), no undocumented APIs, no logic/schema/
popup changes. Verified with before/after screenshots in
dark and light app themes (theme restored intact), no
clipping at 125% DPI; other scales rely on the existing
scale() machinery + user spot-check. 51/51 tests. Built via
temp `CARGO_TARGET_DIR`; portable `dist\` exe only, no
installer (standing instruction). Guide PDF not refreshed
this round (visual-only change; text remains accurate).

Project freeze (2026-12-30): Phase A accepted by the user
after manual visual/functional testing. Phase B (owner-drawn
rounded buttons) assessed at difficulty 6/10 and **declined
(NO-GO)** — current visuals satisfactory; stability and
maintainability preferred over further cosmetic complexity.
Development is complete and the implementation is frozen at
v1.0.10. No further code changes, builds, or releases planned.
Standing rules remain: portable `dist\` exe only, no
installer, ever.

v1.0.11 (2026-12-31, user-reported cold-boot bug): after a
fresh Windows reboot with autostart, the first tray click
showed nothing, the second showed a blank menu (chevrons
only), the third was normal; relaunching the app cleared it.
Fixes (diagnostic-first): (1) unconditional first-three-popups
diagnostics (font/theme/icon validity, SetForegroundWindow
result, TrackPopupMenuEx result+timing) to %TEMP% log even
without TRAYSTART_DEBUG; (2) startup pre-warm — menu font,
theme, and every item icon are built once under the "Loading"
popup before "ready", so the first real popup pays no cold
extraction cost; (3) if TrackPopupMenuEx returns 0 within
100ms (cold foreground failure, cannot be a human dismiss),
re-foreground and retry once; (4) menu-font stock fallback is
no longer cached as valid for the DPI (retried next popup).
Local cold-launch simulation: prewarm completed in 86ms with
font valid, theme live, 0 invalid icons. The reboot scenario
itself remains the user's final check (send the %TEMP% log
lines if it recurs). 51/51 tests. Built via temp
`CARGO_TARGET_DIR`; portable `dist\` exe only, no installer
(standing instruction). Note: unfreezes v1.0.10 freeze for
this bugfix only; Phase B remains declined.

v1.0.12 (2026-12-31, user-reported): the startup popup showed
as a blank white card during the loading phase after a cold
boot — the popup is shown before the message loop starts, so
its WM_PAINT sat queued while startup ran synchronously,
leaving the window unpainted until the loop began (at which
point "TrayStart is ready" appeared correctly). Fix: force a
synchronous paint via RedrawWindow(RDW_INVALIDATE|RDW_ERASE|
RDW_UPDATENOW|RDW_ALLCHILDREN) after showing the popup and
after the ready-text swap (UpdateWindow has no generated
binding in windows 0.101). Verified locally: both paint calls
return true during startup (debug log); on-screen capture is
occluded by the harness chat window, so the painted Loading
state itself is confirmed by API result + window enumeration
rather than screenshot. 51/51 tests. Built via temp
`CARGO_TARGET_DIR`; portable `dist\` exe only, no installer
(standing instruction). (v1.0.11 build line superseded; the
freeze exception for the cold-boot bugfix continues.)

v1.0.13 (2026-12-31, user-requested): (1) About dialog: link
now points to github.com/mcky-hub/TrayStart and an
acknowledgment line thanks Michael Uno's Quick Pop Menu for
the inspiration (dialog taller, layout screenshot-verified).
(2) Editor toolbar gained an "Add Folder..." button (same
command as the context menus; min window width 820->928
logical to fit). (3) Selection integrity: list selection is
now read via LVNI_SELECTED instead of the selection mark
(which stays stale after clicking empty space and made
toolbar actions hit the previously-selected row), and the
last-active pane decides the action target with no tree
fallback when the list has no selection; after Up/Down
reorder the moved row is re-selected in the rebuilt list.
Guide PDF not refreshed this round (About/toolbar screenshots
stale; text largely accurate). 53/53 tests. Built via temp
`CARGO_TARGET_DIR`; portable `dist\` exe only, no installer
(standing instruction). Pushed to GitHub with v1.0.13 release.

Not yet verified by the agent (requires human eyes on the desktop) —
see manual instructions in the Phase 1 report: visual match to the
reference screenshot, icon sharpness, submenu hover/click behaviour,
keyboard navigation, Escape/outside-click dismissal, multi-monitor and
DPI behaviour, per-fixture launching, right-click menu + Exit cleanup,
Explorer-restart recovery, repeated open/close resource growth.

## Known limitations (Phase 1)

- Internal drag-and-drop reordering inside the editor is deferred
  (approved in Phase 3): use Move To…, Up/Down, and Ctrl+Up/Down.
  External Explorer file drag-and-drop is supported.
- Shortcut Editor / Settings / About tray items are all functional
  (removed placeholder limitation).
- Application icon + version info are embedded since Phase 7
  (`assets/tray.ico` via `build.rs`/`rc.exe`); manifest has been
  embedded since the Phase 3 icon-transparency fix.
- Single-click category expansion is native hover behaviour (to be
  judged against the screenshot during manual testing — gate item).
- Icon caches are invalidated on DPI change (Phase 6); icons are
  extracted at the largest available size and scaled by
  `DrawIconEx`, so very old icons without a large size may soften
  slightly above 100 % DPI.
- Popup placement anchors to the tray icon rect with cursor
  fallback (Phase 6).
- `.url` shortcut icons come from `IconFile=` when present, else
  the shell's generic internet-shortcut icon (v1.0.6).
- Add Folder import follows linked sub-folders once per canonical
  path (cycle-guarded) and prunes folders with no matching files
  (v1.0.5).
- User guide: `TrayStart-User-Guide.pdf` (source:
  `TrayStart-User-Guide.html`, self-contained with embedded
  screenshots).

## Build & run

```powershell
cargo build --release
.\target\release\traystart.exe   # appears in the system tray; no window
# Release copy (v1.0.13): .\dist\TrayStart.exe
```

Deploy: copy the exe anywhere (no installer, no admin needed).
Uninstall: disable the hotkey/autostart in Settings (or stop
TrayStart), delete the exe, and remove
`%LOCALAPPDATA%\TrayStart\` and the Startup-folder `TrayStart.lnk`
if present. All data is per-user under `%LOCALAPPDATA%\TrayStart\`;
`TRAYSTART_DATA_ROOT` overrides it for testing, `TRAYSTART_DEBUG=1`
enables local debug logging to `%TEMP%\traystart-debug.log`.

Left-click tray icon → launcher popup. Right-click → menu (Exit quits).
