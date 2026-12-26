//! Manual backup & restore (Phase 5).
//!
//! A backup is a folder under the managed `backups\` directory:
//! `launcher.db` (consistent snapshot via the SQLite online Backup
//! API), `shortcuts\` (copies of every managed `.lnk`), and a
//! `manifest.txt` written last as the completion marker.
//!
//! Restore is a staged, marker-guarded swap:
//!   1. validate the backup (manifest, schema version, DB integrity,
//!      managed-file presence) and check free disk space;
//!   2. take + validate a pre-restore safety backup (abort if it fails);
//!   3. write `restore-marker.txt` (phase = last completed step) and
//!      stage the incoming DB/shortcuts next to the live ones;
//!   4. close the DB, rename old shortcuts aside, new shortcuts in,
//!      old DB aside, new DB in (marker updated after each step);
//!   5. reopen + migrate + integrity-check; any failure rolls back to
//!      the safety copies via the same recovery path used after a crash.
//!
//! `recover_interrupted` runs at startup and deterministically resolves
//! every interruption point: data is never deleted, only moved aside
//! into `backups\orphans-<ts>\`. It is idempotent (safe to re-run).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};
use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
use windows::Win32::System::SystemInformation::GetLocalTime;
use windows::core::PCWSTR;

use crate::app::App;
use crate::db::{Database, SCHEMA_VERSION};
use crate::error::{AppError, Result};
use crate::icons::wide_path;
use crate::paths::AppPaths;
use crate::settings;

pub const MANIFEST_NAME: &str = "manifest.txt";
pub const RESTORE_MARKER: &str = "restore-marker.txt";
pub const RESTORE_TMP_DB: &str = "launcher.db.restore-tmp";
pub const RESTORE_STAGING_DIR: &str = "shortcuts.restore-staging";
/// Name of the moved-aside live shortcuts inside a safety backup
/// (distinct from the safety backup's own `shortcuts\` copies, since
/// Windows cannot rename a directory onto an existing one).
const PRE_RESTORE_SHORTCUTS: &str = "pre-restore-shortcuts";
const FORMAT_NAME: &str = "traystart-backup";
const FORMAT_VERSION: i64 = 1;

#[derive(Debug, Clone)]
pub struct BackupInfo {
    pub dir: PathBuf,
    pub created: String,
    pub schema_version: i64,
    pub categories: i64,
    pub shortcuts: i64,
    pub missing_shortcuts: usize,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
}

impl BackupInfo {
    pub fn is_valid(&self) -> bool {
        self.errors.is_empty()
    }
    pub fn summary(&self) -> String {
        let mut s = format!(
            "Created: {}\nSchema version: {}\n{} categories, {} shortcuts",
            if self.created.is_empty() {
                "(unknown)"
            } else {
                &self.created
            },
            self.schema_version,
            self.categories,
            self.shortcuts
        );
        if self.missing_shortcuts > 0 {
            s.push_str(&format!(
                "\nWarning: {} shortcut file(s) are missing from this backup.",
                self.missing_shortcuts
            ));
        }
        s
    }
}

// --- small helpers ---------------------------------------------------------

fn local_stamp() -> (String, String) {
    // SAFETY: GetLocalTime fills and returns a SYSTEMTIME by value.
    let st = unsafe { GetLocalTime() };
    (
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        ),
        format!(
            "{:04}{:02}{:02}-{:02}{:02}{:02}",
            st.wYear, st.wMonth, st.wDay, st.wHour, st.wMinute, st.wSecond
        ),
    )
}

fn unique_stamp() -> u128 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
}

fn sync_file(path: &Path) -> Result<()> {
    let f = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(path)?;
    f.sync_all()?;
    Ok(())
}

pub fn free_space_for(dir: &Path) -> Result<u64> {
    let root: PathBuf = dir
        .ancestors()
        .last()
        .map(|a| a.to_path_buf())
        .unwrap_or_else(|| dir.to_path_buf());
    let wide = wide_path(&root);
    let mut available: u64 = 0;
    // SAFETY: out-pointers valid for the call.
    unsafe {
        GetDiskFreeSpaceExW(
            PCWSTR(wide.as_ptr()),
            Some(&mut available as *mut u64),
            None,
            None,
        )
    }?;
    Ok(available)
}

fn dir_file_size(dir: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            if entry.path().is_file() {
                total += entry.metadata().map(|m| m.len()).unwrap_or(0);
            }
        }
    }
    total
}

fn db_integrity_ok(path: &Path) -> bool {
    let Ok(conn) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) else {
        return false;
    };
    let report: std::result::Result<String, _> =
        conn.query_row("PRAGMA integrity_check", [], |r| r.get(0));
    matches!(report, Ok(r) if r == "ok")
}

fn parse_manifest(text: &str) -> HashMap<String, String> {
    let mut map = HashMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    map
}

// --- validation ---------------------------------------------------------------

pub fn validate_backup(dir: &Path) -> BackupInfo {
    let mut info = BackupInfo {
        dir: dir.to_path_buf(),
        created: String::new(),
        schema_version: 0,
        categories: 0,
        shortcuts: 0,
        missing_shortcuts: 0,
        errors: Vec::new(),
        warnings: Vec::new(),
    };
    if !dir.is_dir() {
        info.errors
            .push(format!("Backup folder not found: {}", dir.display()));
        return info;
    }
    let manifest_path = dir.join(MANIFEST_NAME);
    let manifest_text = match std::fs::read_to_string(&manifest_path) {
        Ok(t) => t,
        Err(_) => {
            info.errors
                .push("Backup manifest is missing (backup may be incomplete).".into());
            return info;
        }
    };
    let manifest = parse_manifest(&manifest_text);
    info.created = manifest.get("created").cloned().unwrap_or_default();
    if manifest.get("format").map(String::as_str) != Some(FORMAT_NAME) {
        info.errors
            .push("Manifest format is not a TrayStart backup.".into());
        return info;
    }
    let format_version: i64 = manifest
        .get("format_version")
        .and_then(|v| v.parse().ok())
        .unwrap_or(-1);
    if format_version != FORMAT_VERSION {
        info.errors.push(format!(
            "Unsupported backup format version {format_version}."
        ));
        return info;
    }

    let db_path = dir.join("launcher.db");
    if !db_path.is_file() {
        info.errors.push("Backup database file is missing.".into());
        return info;
    }
    let conn = match Connection::open_with_flags(&db_path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        Ok(c) => c,
        Err(e) => {
            info.errors
                .push(format!("Backup database cannot be opened: {e}"));
            return info;
        }
    };
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap_or_default();
    if integrity != "ok" {
        info.errors
            .push("Backup database failed its integrity check.".into());
        return info;
    }
    info.schema_version = conn
        .query_row("PRAGMA user_version", [], |r| r.get(0))
        .unwrap_or(0);
    if info.schema_version < 1 || info.schema_version > SCHEMA_VERSION {
        info.errors.push(format!(
            "Backup schema version {} is not compatible with this build (supported: 1).",
            info.schema_version
        ));
        return info;
    }
    info.categories = conn
        .query_row("SELECT COUNT(*) FROM categories", [], |r| r.get(0))
        .unwrap_or(-1);
    info.shortcuts = conn
        .query_row("SELECT COUNT(*) FROM shortcuts", [], |r| r.get(0))
        .unwrap_or(-1);
    if info.categories < 0 || info.shortcuts < 0 {
        info.errors
            .push("Backup database tables are missing or unreadable.".into());
        return info;
    }
    if let (Some(mc), Some(ms)) = (
        manifest
            .get("categories")
            .and_then(|v| v.parse::<i64>().ok()),
        manifest
            .get("shortcuts")
            .and_then(|v| v.parse::<i64>().ok()),
    ) && (mc != info.categories || ms != info.shortcuts)
    {
        info.warnings
            .push("Manifest counts differ from the database contents.".into());
    }
    // Managed-file presence (statement-level, no execution).
    let mut stmt = match conn.prepare("SELECT lnk_filename FROM shortcuts") {
        Ok(s) => s,
        Err(e) => {
            info.errors
                .push(format!("Cannot list backup shortcuts: {e}"));
            return info;
        }
    };
    let names: Vec<String> = match stmt.query_map([], |r| r.get::<_, String>(0)) {
        Ok(rows) => rows.filter_map(|r| r.ok()).collect(),
        Err(e) => {
            info.errors
                .push(format!("Cannot list backup shortcuts: {e}"));
            return info;
        }
    };
    drop(stmt);
    for name in &names {
        if !dir.join("shortcuts").join(name).is_file() {
            info.missing_shortcuts += 1;
        }
    }
    if info.missing_shortcuts > 0 {
        info.warnings.push(format!(
            "{} shortcut file(s) are missing from this backup; those entries will \
             show as unavailable after restore.",
            info.missing_shortcuts
        ));
    }
    info
}

pub fn list_backups(paths: &AppPaths) -> Vec<PathBuf> {
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Ok(entries) = std::fs::read_dir(&paths.backups_dir) {
        for entry in entries.flatten() {
            let path = entry.path();
            let name = entry.file_name().to_string_lossy().into_owned();
            if path.is_dir() && name.starts_with("backup-") {
                dirs.push(path);
            }
        }
    }
    dirs.sort_by(|a, b| b.cmp(a));
    dirs
}

// --- creation -------------------------------------------------------------------

pub fn create_backup_with_suffix(db: &Database, paths: &AppPaths, suffix: &str) -> Result<PathBuf> {
    let referenced = db.all_lnk_filenames()?;
    let mut needed: u64 = std::fs::metadata(&paths.db_file)
        .map(|m| m.len())
        .unwrap_or(0);
    for name in &referenced {
        needed += std::fs::metadata(paths.shortcuts_dir.join(name))
            .map(|m| m.len())
            .unwrap_or(0);
    }
    needed += 1024 * 1024; // margin
    let free = free_space_for(&paths.backups_dir)?;
    if free < needed {
        return Err(AppError::Message(format!(
            "Not enough free disk space to create a backup (need about {} MB, {} MB available).",
            needed / (1024 * 1024) + 1,
            free / (1024 * 1024)
        )));
    }

    let staging = paths
        .backups_dir
        .join(format!(".staging-{:x}", unique_stamp()));
    std::fs::create_dir_all(staging.join("shortcuts"))?;

    let result = (|| -> Result<PathBuf> {
        let staged_db = staging.join("launcher.db");
        db.backup_to(&staged_db)?;
        sync_file(&staged_db)?;

        let mut missing = 0usize;
        for name in &referenced {
            let src = paths.shortcuts_dir.join(name);
            if src.is_file() {
                let dest = staging.join("shortcuts").join(name);
                let copied = std::fs::copy(&src, &dest)?;
                let expected = std::fs::metadata(&src).map(|m| m.len()).unwrap_or(0);
                if copied != expected {
                    return Err(AppError::Message(format!(
                        "copying {name} was incomplete ({copied} of {expected} bytes)"
                    )));
                }
                sync_file(&dest)?;
            } else {
                missing += 1;
            }
        }

        let (created, compact) = local_stamp();
        let (cats, shorts) = db.counts()?;
        let manifest = format!(
            "format={FORMAT_NAME}\nformat_version={FORMAT_VERSION}\ncreated={created}\nschema_version={}\ncategories={cats}\nshortcuts={shorts}\nmissing_shortcuts={missing}\n",
            db.user_version()?
        );
        let manifest_path = staging.join(MANIFEST_NAME);
        std::fs::write(&manifest_path, manifest)?;
        sync_file(&manifest_path)?;

        // Publish atomically-ish by rename within the same volume.
        let mut final_dir = paths.backups_dir.join(format!("backup-{compact}{suffix}"));
        let mut n = 2;
        while final_dir.exists() {
            final_dir = paths
                .backups_dir
                .join(format!("backup-{compact}{suffix}-{n}"));
            n += 1;
        }
        std::fs::rename(&staging, &final_dir)?;
        Ok(final_dir)
    })();

    if result.is_err() {
        let _ = std::fs::remove_dir_all(&staging);
    }
    result
}

pub fn create_backup(db: &Database, paths: &AppPaths) -> Result<PathBuf> {
    create_backup_with_suffix(db, paths, "")
}

// --- restore marker + recovery -----------------------------------------------------

struct Marker {
    phase: i64,
    safety_name: String,
}

fn write_marker(paths: &AppPaths, phase: i64, safety_name: &str, backup_name: &str) -> Result<()> {
    let path = paths.root.join(RESTORE_MARKER);
    std::fs::write(
        &path,
        format!("phase={phase}\nsafety={safety_name}\nbackup={backup_name}\n"),
    )?;
    sync_file(&path)
}

fn read_marker(paths: &AppPaths) -> Option<Marker> {
    let text = std::fs::read_to_string(paths.root.join(RESTORE_MARKER)).ok()?;
    let map = parse_manifest(&text);
    Some(Marker {
        phase: map.get("phase").and_then(|v| v.parse().ok()).unwrap_or(0),
        safety_name: map.get("safety").cloned().unwrap_or_default(),
    })
}

fn remove_marker(paths: &AppPaths) {
    let _ = std::fs::remove_file(paths.root.join(RESTORE_MARKER));
}

fn move_to_orphans(paths: &AppPaths, src: &Path) -> Result<()> {
    let dir = paths
        .backups_dir
        .join(format!("orphans-{:x}", unique_stamp()));
    std::fs::create_dir_all(&dir)?;
    let name = src.file_name().unwrap_or_default();
    let mut dest = dir.join(name);
    let mut n = 2;
    while dest.exists() {
        let stem = src
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        let ext = src
            .extension()
            .map(|e| format!(".{}", e.to_string_lossy()))
            .unwrap_or_default();
        dest = dir.join(format!("{stem}-{n}{ext}"));
        n += 1;
    }
    Ok(std::fs::rename(src, &dest)?)
}

/// The moved-aside live shortcuts inside a safety backup dir
/// (falling back to its own `shortcuts\` copies for robustness).
fn safety_shortcuts_dir(safety: &Path) -> Option<PathBuf> {
    let pre = safety.join(PRE_RESTORE_SHORTCUTS);
    if pre.is_dir() {
        return Some(pre);
    }
    let own = safety.join("shortcuts");
    own.is_dir().then_some(own)
}

/// Deterministic, idempotent crash recovery for interrupted restores.
/// Runs before the database is opened. Moves leftovers aside under
/// `backups\orphans-<ts>\`; never deletes recoverable data.
pub fn recover_interrupted(paths: &AppPaths) -> Result<usize> {
    let mut actions = 0usize;
    let tmp_db = paths.root.join(RESTORE_TMP_DB);
    let staging = paths.root.join(RESTORE_STAGING_DIR);
    let marker = read_marker(paths);

    if let Some(marker) = &marker {
        let safety = paths.backups_dir.join(&marker.safety_name);
        let safety_shortcuts =
            safety_shortcuts_dir(&safety).unwrap_or_else(|| safety.join(PRE_RESTORE_SHORTCUTS));
        let safety_db = safety.join("launcher.db");
        let have_safety_shortcuts = safety_shortcuts.is_dir();
        let have_safety_db = safety_db.is_file();
        let shortcuts_now = paths.shortcuts_dir.is_dir();

        if !paths.db_file.exists() {
            if tmp_db.is_file() {
                // Swap had reached the DB move (or was about to): the
                // staged DB was validated before staging finished.
                std::fs::rename(&tmp_db, &paths.db_file)?;
                actions += 1;
            } else if have_safety_db {
                std::fs::rename(&safety_db, &paths.db_file)?;
                actions += 1;
                if have_safety_shortcuts {
                    if shortcuts_now {
                        move_to_orphans(paths, &paths.shortcuts_dir)?;
                        actions += 1;
                    }
                    std::fs::rename(&safety_shortcuts, &paths.shortcuts_dir)?;
                    actions += 1;
                }
            }
        } else if !tmp_db.is_file() {
            // Staged DB was consumed (swap reached the DB rename) or
            // staging never produced one. Reality check beats the
            // marker phase (which can lag one step behind a crash):
            // a valid DB in place is kept (forward-complete, or a
            // no-op if the swap never started); a corrupt one is
            // rolled back from the safety copies when they exist.
            if db_integrity_ok(&paths.db_file) {
                // Keep current DB; safety dir stays as an ordinary backup.
            } else if have_safety_db {
                if shortcuts_now {
                    move_to_orphans(paths, &paths.shortcuts_dir)?;
                    actions += 1;
                }
                if have_safety_shortcuts {
                    std::fs::rename(&safety_shortcuts, &paths.shortcuts_dir)?;
                    actions += 1;
                }
                move_to_orphans(paths, &paths.db_file)?;
                actions += 1;
                std::fs::rename(&safety_db, &paths.db_file)?;
                actions += 1;
            }
        } else {
            // Swap incomplete (phases 1-4): roll shortcuts back if the
            // new ones were already moved in (staging consumed proves it).
            let swapped = !staging.exists() && have_safety_shortcuts;
            if swapped && shortcuts_now {
                move_to_orphans(paths, &paths.shortcuts_dir)?;
                std::fs::rename(&safety_shortcuts, &paths.shortcuts_dir)?;
                actions += 2;
            } else if !shortcuts_now && have_safety_shortcuts {
                std::fs::rename(&safety_shortcuts, &paths.shortcuts_dir)?;
                actions += 1;
            }
        }
        remove_marker(paths);
    }

    // Staging leftovers (also covers marker-absent crashes mid-stage).
    if tmp_db.exists() && paths.db_file.exists() {
        move_to_orphans(paths, &tmp_db)?;
        actions += 1;
    }
    if staging.exists() {
        move_to_orphans(paths, &staging)?;
        actions += 1;
    }
    if let Ok(entries) = std::fs::read_dir(&paths.backups_dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.starts_with(".staging-") && entry.path().is_dir() {
                move_to_orphans(paths, &entry.path())?;
                actions += 1;
            }
        }
    }
    if actions > 0 {
        crate::dbglog::log(&format!(
            "recover_interrupted performed {actions} action(s)"
        ));
    }
    Ok(actions)
}

// --- restore ------------------------------------------------------------------------

/// Full restore of `backup_dir` into `paths`, with a validated
/// pre-restore safety backup and rollback on any swap/integrity failure.
/// On success returns a human-readable summary (including the safety
/// backup location). The database is closed/reopened around the swap.
pub fn restore_into(
    db: &mut Database,
    paths: &AppPaths,
    backup_dir: &Path,
) -> std::result::Result<String, String> {
    let info = validate_backup(backup_dir);
    if !info.is_valid() {
        return Err(format!(
            "This backup cannot be restored:\n{}",
            info.errors.join("\n")
        ));
    }
    // Disk space for staging.
    let needed = std::fs::metadata(backup_dir.join("launcher.db"))
        .map(|m| m.len())
        .unwrap_or(0)
        + dir_file_size(&backup_dir.join("shortcuts"))
        + 1024 * 1024;
    let free = free_space_for(&paths.root).map_err(|e| e.to_string())?;
    if free < needed {
        return Err(format!(
            "Not enough free disk space to restore (need about {} MB, {} MB available).",
            needed / (1024 * 1024) + 1,
            free / (1024 * 1024)
        ));
    }

    // (c) Always take + validate a safety backup first; abort otherwise.
    let safety_dir = create_backup_with_suffix(db, paths, "-prerestore")
        .map_err(|e| format!("Restore aborted — the pre-restore safety backup failed: {e}"))?;
    let safety_info = validate_backup(&safety_dir);
    if !safety_info.is_valid() {
        return Err(format!(
            "Restore aborted — the pre-restore safety backup failed validation:\n{}",
            safety_info.errors.join("\n")
        ));
    }
    let safety_name = safety_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let backup_name = backup_dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();

    let tmp_db = paths.root.join(RESTORE_TMP_DB);
    let staging = paths.root.join(RESTORE_STAGING_DIR);

    // Staged, marker-guarded swap. Any failure runs recovery (deterministic
    // rollback/forward-complete) and reopens whatever DB is in place.
    let swap: std::result::Result<(), String> = (|| {
        write_marker(paths, 1, &safety_name, &backup_name).map_err(|e| e.to_string())?;

        // Stage incoming files next to the live ones.
        let staged_db = tmp_db.clone();
        std::fs::copy(backup_dir.join("launcher.db"), &staged_db).map_err(|e| e.to_string())?;
        sync_file(&staged_db).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(&staging).map_err(|e| e.to_string())?;
        if let Ok(entries) = std::fs::read_dir(backup_dir.join("shortcuts")) {
            for entry in entries.flatten() {
                if entry.path().is_file() {
                    let dest = staging.join(entry.file_name());
                    std::fs::copy(entry.path(), &dest).map_err(|e| e.to_string())?;
                    sync_file(&dest).map_err(|e| e.to_string())?;
                }
            }
        }
        write_marker(paths, 2, &safety_name, &backup_name).map_err(|e| e.to_string())?;

        db.close();

        std::fs::rename(&paths.shortcuts_dir, safety_dir.join(PRE_RESTORE_SHORTCUTS))
            .map_err(|e| format!("could not move current shortcuts aside: {e}"))?;
        write_marker(paths, 3, &safety_name, &backup_name).map_err(|e| e.to_string())?;

        std::fs::rename(&staging, &paths.shortcuts_dir)
            .map_err(|e| format!("could not install restored shortcuts: {e}"))?;
        write_marker(paths, 4, &safety_name, &backup_name).map_err(|e| e.to_string())?;

        std::fs::rename(&paths.db_file, safety_dir.join("launcher.db"))
            .map_err(|e| format!("could not move current database aside: {e}"))?;
        write_marker(paths, 5, &safety_name, &backup_name).map_err(|e| e.to_string())?;

        std::fs::rename(&tmp_db, &paths.db_file)
            .map_err(|e| format!("could not install restored database: {e}"))?;
        Ok(())
    })();

    if let Err(e) = swap {
        let _ = recover_interrupted(paths);
        let reopened = db.reopen(&paths.db_file).is_ok();
        return Err(if reopened {
            format!("Restore failed ({e}). Your previous data was restored from the safety backup.")
        } else {
            format!(
                "Restore failed ({e}) and the database could not be reopened automatically. \
                 Your previous data is preserved in {} — see the backups folder.",
                safety_dir.display()
            )
        });
    }

    // Reopen + migrate + verify the restored database.
    let verified = db
        .reopen(&paths.db_file)
        .map_err(|e| e.to_string())
        .and_then(|()| db.migrate().map_err(|e| e.to_string()))
        .and_then(|()| {
            if db.integrity_ok().unwrap_or(false) {
                Ok(())
            } else {
                Err("integrity check failed".to_string())
            }
        });
    if let Err(e) = verified {
        db.close();
        let _ = recover_interrupted(paths);
        let _ = db.reopen(&paths.db_file);
        return Err(format!(
            "The restored database failed verification ({e}). Your previous data was restored from the safety backup."
        ));
    }

    remove_marker(paths);
    Ok(format!(
        "Restored backup \"{}\" ({} categories, {} shortcuts).\n\nA safety backup of your \
         previous data was kept at:\n{}",
        backup_name,
        info.categories,
        info.shortcuts,
        safety_dir.display()
    ))
}

impl App {
    /// Modal picker over the managed backups; on success restores and
    /// returns true (caller closes the Settings dialog). The Settings
    /// dialog state is parked while the picker is open.
    pub(crate) fn open_restore_picker(&mut self) -> bool {
        use crate::app::{show_error, show_info};
        use crate::editor::DialogKind;
        use crate::launcher::scale;
        use windows::Win32::Foundation::RECT;
        use windows::Win32::UI::WindowsAndMessaging::{
            LBS_NOTIFY, SW_SHOW, WS_BORDER, WS_CHILD, WS_TABSTOP, WS_VISIBLE,
        };

        let backups = list_backups(&self.paths);
        let host = if valid(self.editor_hwnd) {
            self.editor_hwnd
        } else {
            self.hwnd
        };
        if backups.is_empty() {
            show_info(
                host,
                "TrayStart",
                "No backups yet. Use Create Backup first.",
            );
            return false;
        }

        let saved_state = self.dialog.take();
        let saved_hwnd = saved_state.as_ref().map(|s| s.hwnd);
        // Settings disable/enable is handled by modal_loop via the
        // picker's real parent (below); no manual toggling here.

        let dpi = self.editor_dpi();
        // Owned by the Settings dialog so activation/z-order on
        // close return to Settings, not to an unrelated foreground app.
        let dlg = self.create_dialog_with_owner(
            "Restore Backup",
            420,
            320,
            DialogKind::BackupPicker,
            saved_hwnd,
        );
        if !valid(dlg) {
            self.dialog = saved_state;
            return false;
        }
        let m = crate::launcher::scale(10, dpi);
        let list_h = crate::launcher::scale(230, dpi);
        let listbox = crate::editor::create_child(
            dlg,
            windows::core::w!("LISTBOX"),
            "",
            WS_CHILD.0 | WS_VISIBLE.0 | WS_BORDER.0 | WS_TABSTOP.0 | LBS_NOTIFY as u32,
            20,
            RECT {
                left: m,
                top: m,
                right: m + crate::launcher::scale(400, dpi),
                bottom: m + list_h,
            },
        );
        for dir in &backups {
            let name = dir
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            let w = crate::icons::wide_str(&name);
            let _ = crate::editor::send(
                listbox,
                windows::Win32::UI::WindowsAndMessaging::LB_ADDSTRING,
                0,
                w.as_ptr() as isize,
            );
        }
        let _ = crate::editor::send(
            listbox,
            windows::Win32::UI::WindowsAndMessaging::LB_SETCURSEL,
            0,
            0,
        );
        let by = m + list_h + scale(10, dpi);
        let row_h = scale(24, dpi);
        let mut focus = vec![listbox];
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
            state.listbox = listbox;
            state.backup_options = backups;
            state.focus_order = focus;
        }
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::ShowWindow(dlg, SW_SHOW);
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetFocus(Some(listbox));
        }
        // Contain any panic in the picker loop: the parked Settings
        // state must always be restored below, or the still-open
        // Settings window would keep routing to a dead picker state
        // (symptom: Settings buttons stop responding after restore).
        let loop_result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| self.modal_loop(dlg)));
        if loop_result.is_err() {
            crate::dbglog::log("restore picker modal loop panicked; restoring settings state");
        }

        let picker_state = self.dialog.take();
        self.dialog = saved_state;
        if let Some(h) = saved_hwnd {
            // modal_loop normally re-enables and re-activates the
            // parent (Settings) on exit; repeat the enable here so a
            // picker-loop panic cannot leave Settings disabled, then
            // re-activate explicitly now that the parked Settings
            // state (and its focus order) is current again. This is
            // what keeps Settings in front after Cancel.
            unsafe {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow(h, true);
            }
            let focus = self
                .dialog
                .as_ref()
                .filter(|s| s.hwnd == h)
                .and_then(|s| s.focus_order.first().copied());
            crate::editor::activate_window(h, "settings-after-restore-picker", focus);
        }
        let Some(state) = picker_state else {
            crate::dbglog::log("restore picker: no dialog state after loop");
            return false;
        };
        crate::dbglog::log(&format!(
            "restore picker done accepted={} closed={}",
            state.accepted, state.closed
        ));
        if !state.accepted {
            return false;
        }
        let Some(target) = state.backup_target else {
            return false;
        };
        let restore_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            self.restore_from_backup(&target)
        }));
        match restore_result {
            Ok(Ok(message)) => {
                show_info(host, "TrayStart", &message);
                true
            }
            Ok(Err(e)) => {
                show_error(host, &e);
                false
            }
            Err(_) => {
                crate::dbglog::log("restore panicked; attempting recovery reopen");
                if !self.db.is_open() {
                    let _ = recover_interrupted(&self.paths);
                    let _ = self.db.reopen(&self.paths.db_file);
                }
                show_error(
                    host,
                    "Restore hit an internal error. Your previous data was preserved \
                     in the backups folder; please check Settings and restart TrayStart \
                     if the launcher does not respond.",
                );
                false
            }
        }
    }

    /// Restore flow used by the Settings dialog: swap data, clear icon
    /// caches, re-apply the restored hotkey/startup settings, refresh UI.
    pub(crate) fn restore_from_backup(
        &mut self,
        backup_dir: &Path,
    ) -> std::result::Result<String, String> {
        let mut message = restore_into(&mut self.db, &self.paths, backup_dir)?;

        self.icons.clear_all();
        let desired = settings::load_desired_hotkey(&self.db);
        self.hotkey_desired = desired;
        if let Err(e) = self.apply_hotkey(desired) {
            message.push_str(&format!(
                "\n\nNote: the restored hotkey could not be activated ({e}). \
                 You can set a different one in Settings."
            ));
        }
        settings::reconcile_startup(&self.db);
        let startup_enabled = self
            .db
            .get_setting(settings::SETTING_STARTUP_ENABLED)
            .ok()
            .flatten()
            .as_deref()
            == Some("1");
        if startup_enabled && settings::startup_state() == settings::StartupState::Absent {
            message.push_str(
                "\n\nNote: the restored settings enable automatic startup, but no \
                 Startup shortcut exists (it may have been removed). Tick \
                 \"Start TrayStart automatically\" in Settings to recreate it.",
            );
        }
        if valid(self.editor_hwnd) {
            self.refresh_editor(None);
        }
        Ok(message)
    }
}

fn valid(hwnd: windows::Win32::Foundation::HWND) -> bool {
    !hwnd.is_invalid()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shortcuts;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx};

    fn com_init() {
        let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    }

    fn setup(tag: &str) -> (PathBuf, AppPaths, Database) {
        com_init();
        let nanos = unique_stamp();
        let root = std::env::temp_dir().join(format!(
            "traystart-backup-{tag}-{}-{nanos}",
            std::process::id()
        ));
        let paths = AppPaths::new(root.clone());
        paths.ensure_layout().unwrap();
        let mut db = Database::open(&paths.db_file).unwrap();
        db.migrate().unwrap();
        let windows_dir =
            PathBuf::from(std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".into()));
        shortcuts::seed_if_needed(&mut db, &paths, &windows_dir).unwrap();
        (root, paths, db)
    }

    #[test]
    fn create_and_validate_backup() {
        let (root, paths, db) = setup("create");
        let dir = create_backup(&db, &paths).unwrap();
        assert!(dir.join("launcher.db").is_file());
        assert!(dir.join(MANIFEST_NAME).is_file());
        let info = validate_backup(&dir);
        assert!(info.is_valid(), "errors: {:?}", info.errors);
        assert_eq!(info.categories, 5);
        assert_eq!(info.shortcuts, 10);
        assert_eq!(info.missing_shortcuts, 0);
        assert_eq!(info.schema_version, 1);
        assert_eq!(list_backups(&paths).len(), 1);
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn restore_roundtrip_with_safety_backup() {
        let (root, paths, mut db) = setup("restore");
        let backup = create_backup(&db, &paths).unwrap();

        // Mutate live state: delete a shortcut row + file, add a category.
        let first = db.load_shortcuts().unwrap().into_iter().next().unwrap();
        db.delete_shortcut(first.id).unwrap();
        let _ = std::fs::remove_file(paths.shortcuts_dir.join(&first.lnk_filename));
        db.insert_category("Temporary", None, 99).unwrap();
        assert_eq!(db.counts().unwrap(), (6, 9));

        let message = restore_into(&mut db, &paths, &backup).unwrap();
        assert!(message.contains("safety backup"), "{message}");
        assert_eq!(db.counts().unwrap(), (5, 10));
        assert!(paths.shortcuts_dir.join(&first.lnk_filename).is_file());
        assert!(db.is_open());
        // A's safety (pre-restore) backup exists alongside the original.
        let backups = list_backups(&paths);
        assert_eq!(backups.len(), 2, "backups: {backups:?}");
        assert!(
            backups
                .iter()
                .any(|b| b.to_string_lossy().contains("prerestore"))
        );
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn corrupt_or_incompatible_backup_rejected_without_touching_live_data() {
        let (root, paths, mut db) = setup("corrupt");
        let backup = create_backup(&db, &paths).unwrap();
        // Corrupt the backup DB.
        std::fs::write(backup.join("launcher.db"), b"garbage not sqlite").unwrap();
        let info = validate_backup(&backup);
        assert!(!info.is_valid());
        assert!(restore_into(&mut db, &paths, &backup).is_err());
        assert_eq!(db.counts().unwrap(), (5, 10));
        assert!(!paths.root.join(RESTORE_MARKER).exists());

        // Incompatible manifest version.
        let backup2 = create_backup(&db, &paths).unwrap();
        let manifest_path = backup2.join(MANIFEST_NAME);
        let mut text = std::fs::read_to_string(&manifest_path).unwrap();
        text = text.replace("format_version=1", "format_version=99");
        std::fs::write(&manifest_path, text).unwrap();
        let info2 = validate_backup(&backup2);
        assert!(!info2.is_valid());
        assert!(info2.errors.iter().any(|e| e.contains("format version")));
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn missing_lnk_in_backup_warns_but_validates() {
        let (root, paths, db) = setup("missing");
        let backup = create_backup(&db, &paths).unwrap();
        let some_lnk = std::fs::read_dir(backup.join("shortcuts"))
            .unwrap()
            .flatten()
            .next()
            .unwrap()
            .path();
        std::fs::remove_file(&some_lnk).unwrap();
        let info = validate_backup(&backup);
        assert!(info.is_valid(), "errors: {:?}", info.errors);
        assert_eq!(info.missing_shortcuts, 1);
        assert!(info.warnings.iter().any(|w| w.contains("missing")));
        drop(db);
        let _ = std::fs::remove_dir_all(root);
    }

    // --- interruption simulation ---------------------------------------------
    // Build a root whose live DB/shortcuts are tagged ("old"/"new") and a
    // safety dir with the old copies, then break the swap at a boundary.

    fn tagged_db(path: &Path, tag: &str) {
        let mut db = Database::open(path).unwrap();
        db.migrate().unwrap();
        db.set_setting("origin", tag).unwrap();
        db.close();
    }

    fn db_origin(path: &Path) -> Option<String> {
        let db = Database::open(path).ok()?;
        db.get_setting("origin").ok().flatten()
    }

    fn write_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    fn marker(paths: &AppPaths, phase: i64) {
        write_marker(paths, phase, "backup-safety", "backup-source").unwrap();
    }

    fn safety_dir(paths: &AppPaths) -> PathBuf {
        paths.backups_dir.join("backup-safety")
    }

    #[test]
    fn recovery_phase1_staging_only_keeps_originals() {
        let (root, paths, db) = setup("rec1");
        drop(db);
        // Simulate: marker=1, staging + tmp present, live data intact.
        marker(&paths, 1);
        write_file(&paths.root.join(RESTORE_TMP_DB), "staged-db");
        write_file(
            &paths.root.join(RESTORE_STAGING_DIR).join("x.lnk"),
            "staged",
        );
        let before = paths.db_file.clone();
        let n = recover_interrupted(&paths).unwrap();
        assert!(n >= 2, "actions={n}");
        assert!(before.exists());
        assert!(!paths.root.join(RESTORE_MARKER).exists());
        assert!(!paths.root.join(RESTORE_STAGING_DIR).exists());
        let again = recover_interrupted(&paths).unwrap();
        assert_eq!(again, 0, "recovery must be idempotent");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recovery_phase2_shortcuts_missing_rolls_back() {
        let (root, paths, db) = setup("rec2");
        drop(db);
        let safety = safety_dir(&paths);
        // Old shortcuts moved into safety; live shortcuts dir is gone.
        std::fs::create_dir_all(&safety).unwrap();
        std::fs::rename(&paths.shortcuts_dir, safety.join(PRE_RESTORE_SHORTCUTS)).unwrap();
        marker(&paths, 2);
        write_file(&paths.root.join(RESTORE_TMP_DB), "staged-db");
        recover_interrupted(&paths).unwrap();
        assert!(paths.shortcuts_dir.is_dir());
        assert!(paths.shortcuts_dir.join("incoming").is_dir());
        assert!(!paths.root.join(RESTORE_MARKER).exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recovery_phase3_new_shortcuts_in_db_old_rolls_back_shortcuts() {
        let (root, paths, db) = setup("rec3");
        drop(db);
        let safety = safety_dir(&paths);
        // Swap shortcuts: old -> safety, new (marker file) -> live.
        std::fs::create_dir_all(&safety).unwrap();
        std::fs::rename(&paths.shortcuts_dir, safety.join(PRE_RESTORE_SHORTCUTS)).unwrap();
        std::fs::create_dir_all(&paths.shortcuts_dir).unwrap();
        write_file(&paths.shortcuts_dir.join("new.lnk"), "new");
        write_file(&paths.root.join(RESTORE_TMP_DB), "staged-db");
        marker(&paths, 3);
        recover_interrupted(&paths).unwrap();
        assert!(!paths.shortcuts_dir.join("new.lnk").exists());
        assert!(paths.shortcuts_dir.join("incoming").is_dir());
        assert!(!paths.root.join(RESTORE_MARKER).exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recovery_phase4_db_missing_forwards_from_staged() {
        let (root, paths, db) = setup("rec4");
        drop(db);
        let safety = safety_dir(&paths);
        // New shortcuts in, old DB aside in safety, staged DB pending.
        std::fs::create_dir_all(&safety).unwrap();
        std::fs::rename(&paths.shortcuts_dir, safety.join(PRE_RESTORE_SHORTCUTS)).unwrap();
        std::fs::create_dir_all(&paths.shortcuts_dir).unwrap();
        write_file(&paths.shortcuts_dir.join("new.lnk"), "new");
        std::fs::rename(&paths.db_file, safety.join("launcher.db")).unwrap();
        tagged_db(paths.root.join(RESTORE_TMP_DB).as_path(), "new");
        marker(&paths, 4);
        recover_interrupted(&paths).unwrap();
        assert_eq!(db_origin(&paths.db_file).as_deref(), Some("new"));
        assert!(paths.shortcuts_dir.join("new.lnk").exists());
        assert!(!paths.root.join(RESTORE_MARKER).exists());
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recovery_marker_lag_after_db_swap_completes_forward() {
        // Crash after the DB rename but before the marker rewrite:
        // marker still says phase 3, yet the new DB is already in
        // place and the staged file was consumed. Reality (no tmp DB,
        // valid integrity) must win over the lagging phase value.
        let (root, paths, db) = setup("lag");
        drop(db);
        let safety = safety_dir(&paths);
        std::fs::create_dir_all(&safety).unwrap();
        std::fs::rename(&paths.shortcuts_dir, safety.join(PRE_RESTORE_SHORTCUTS)).unwrap();
        std::fs::create_dir_all(&paths.shortcuts_dir).unwrap();
        write_file(&paths.shortcuts_dir.join("new.lnk"), "new");
        std::fs::rename(&paths.db_file, safety.join("launcher.db")).unwrap();
        tagged_db(paths.root.join(RESTORE_TMP_DB).as_path(), "new");
        std::fs::rename(paths.root.join(RESTORE_TMP_DB), &paths.db_file).unwrap();
        marker(&paths, 3); // lagging phase on purpose
        recover_interrupted(&paths).unwrap();
        assert_eq!(db_origin(&paths.db_file).as_deref(), Some("new"));
        assert!(paths.shortcuts_dir.join("new.lnk").exists());
        assert!(!paths.root.join(RESTORE_MARKER).exists());
        let again = recover_interrupted(&paths).unwrap();
        assert_eq!(again, 0, "recovery must be idempotent");
        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn recovery_phase5_good_db_completes_and_bad_db_rolls_back() {
        // Good new DB in place -> forward-complete, marker cleared.
        let (root, paths, db) = setup("rec5ok");
        drop(db);
        let safety = safety_dir(&paths);
        std::fs::create_dir_all(&safety).unwrap();
        std::fs::rename(&paths.shortcuts_dir, safety.join(PRE_RESTORE_SHORTCUTS)).unwrap();
        std::fs::create_dir_all(&paths.shortcuts_dir).unwrap();
        write_file(&paths.shortcuts_dir.join("new.lnk"), "new");
        std::fs::rename(&paths.db_file, safety.join("launcher.db")).unwrap();
        tagged_db(paths.root.join(RESTORE_TMP_DB).as_path(), "new");
        std::fs::rename(paths.root.join(RESTORE_TMP_DB), &paths.db_file).unwrap();
        marker(&paths, 5);
        recover_interrupted(&paths).unwrap();
        assert_eq!(db_origin(&paths.db_file).as_deref(), Some("new"));
        assert!(!paths.root.join(RESTORE_MARKER).exists());
        assert!(
            safety.join("launcher.db").is_file(),
            "safety kept as backup"
        );
        let _ = std::fs::remove_dir_all(root);

        // Corrupt new DB in place -> rollback to safety copies.
        let (root, paths, db) = setup("rec5bad");
        drop(db);
        let safety = safety_dir(&paths);
        std::fs::create_dir_all(&safety).unwrap();
        std::fs::rename(&paths.shortcuts_dir, safety.join(PRE_RESTORE_SHORTCUTS)).unwrap();
        std::fs::create_dir_all(&paths.shortcuts_dir).unwrap();
        write_file(&paths.shortcuts_dir.join("new.lnk"), "new");
        std::fs::rename(&paths.db_file, safety.join("launcher.db")).unwrap();
        std::fs::write(&paths.db_file, b"corrupt not sqlite").unwrap();
        marker(&paths, 5);
        recover_interrupted(&paths).unwrap();
        // Old (seeded) DB restored: it has the seeded marker + full counts.
        let restored = Database::open(&paths.db_file).unwrap();
        assert_eq!(restored.counts().unwrap(), (5, 10));
        assert!(restored.is_seeded().unwrap());
        drop(restored);
        assert!(!paths.shortcuts_dir.join("new.lnk").exists());
        assert!(paths.shortcuts_dir.join("incoming").is_dir());
        assert!(!paths.root.join(RESTORE_MARKER).exists());
        let _ = std::fs::remove_dir_all(root);
    }
}
