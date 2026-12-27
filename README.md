# ↑ TrayStart

![Shortcut Editor](docs/images/editor.png)
**Your apps, one click from the system tray.**

TrayStart is a lightweight native Windows 11 system-tray application launcher
with cascading category menus — written in Rust against raw Win32/COM, no
frameworks, no web views, no installer. Run the single portable exe, click the
tray icon, pick your app. Done.

## Features

- **Cascading tray launcher** — nested categories, single-click launch,
  optional global hotkey (you choose the combo; there's no default)
- **Native Shortcut Editor** — categories & subcategories, drag-and-drop or
  browse to add shortcuts, rename/move/reorder/delete, full keyboard support
- **Add Folder…** — point it at a folder tree and it mirrors it: sub-folders
  become subcategories, `.exe`, `.lnk` and `.url` (Steam-style Internet
  Shortcuts) are imported, everything else ignored
- **Internet Shortcut (.url) support** — URL shown in the editor, launches
  via the shell (browser, Steam)
- **Duplicate guard** — the same name twice in one category/parent is
  rejected (case-insensitive); the same name elsewhere is fine
- **Settings** — launch at sign-in (Startup-folder shortcut, no registry
  hacks), global hotkey with conflict handling, normal or compact
  (small-icon) launcher menus
- **Backup & restore** — validated snapshots of your categories, shortcuts
  and settings, with an automatic safety backup before every restore
- **Startup popup** — a small “Loading… → TrayStart is ready” card so you
  always know when it's awake
- **Privacy:** no telemetry, no analytics, no network connections. The only
  outbound action in the app is clicking the GitHub link in About.

## Download & run

1. Grab `TrayStart.exe` from [`dist/`](dist/) in this repo (or from a
   [GitHub Release](../../releases)).
2. Run it. That's the install. It sits in your system tray; left-click for
   the launcher, right-click for the Editor / Settings / About / Exit.

Windows 11, 64-bit. No administrator rights, no VC++ redistributable (static
CRT — inbox system DLLs only).

## Documentation

See [**TrayStart-User-Guide.pdf**](TrayStart-User-Guide.pdf) — quick start,
Editor tour, Settings, backup/restore, and troubleshooting, with screenshots.
Source: [`TrayStart-User-Guide.html`](TrayStart-User-Guide.html).

## First run

A fresh start seeds a small set of inbox Windows tools so you can feel it
immediately:

- Root: Notepad, Command Prompt
- **System Tools** → Windows PowerShell → **Windows Utilities**
  (Registry Editor, System Configuration → **Management**: Task Manager,
  Control Panel)
- **Accessories** → File Explorer → **Command Utilities** (Character Map,
  Command Prompt)

All data (database, managed shortcut copies, backups) lives in
`%LOCALAPPDATA%\TrayStart\` — deleting the exe leaves it behind, deleting
that folder too gives you a clean slate. Editing or deleting an entry never
touches your original files.

## Build from source

Prerequisites:

- Rust (stable, MSVC toolchain)
- Windows 11 SDK (for `rc.exe`, used by `build.rs` to embed the icon and
  version info)

```powershell
cargo build --release
.\target\release\traystart.exe   # appears in the system tray; no window
```

The release binary statically links the CRT (`.cargo/config.toml`), so the
resulting exe runs anywhere with no redistributable. `PROJECT.md` is the
full design/decision log behind the app.

## Acknowledgements

TrayStart was inspired by [Quick Pop Menu](https://en.michaeluno.jp/quick-pop-menu/), a lightweight Windows application launcher created by Michael Uno.
Having used and appreciated Quick Pop Menu, I wanted to create a modern, lightweight alternative for Windows 11, with an emphasis on reliable single-click launching, native performance and ease of use.
My sincere thanks to Michael Uno for creating the original application that inspired this project.
TrayStart is an independently developed, open-source project and is not affiliated with or endorsed by Michael Uno.

## License

MIT — see [LICENSE](LICENSE). Made by [Mcky](https://github.com/mcky-hub).
