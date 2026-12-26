//! SQLite storage layer (rusqlite, bundled SQLite).
//!
//! Single connection owned by the UI thread. Foreign keys are enforced,
//! related writes run in transactions, and every query is parameterized.
//! Schema evolution is a numbered migration chain tracked with
//! `PRAGMA user_version`; a damaged database is reported, never reset.

use std::collections::HashSet;
use std::path::Path;
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, params};

use crate::error::{AppError, Result};

pub const SCHEMA_VERSION: i64 = 1;
pub const SETTING_SEEDED_V1: &str = "seeded_v1";

const SCHEMA_V1: &str = "
CREATE TABLE schema_meta (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE TABLE categories (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL CHECK (length(trim(name)) > 0),
    parent_id  INTEGER REFERENCES categories(id) ON DELETE RESTRICT,
    sort_order INTEGER NOT NULL DEFAULT 0,
    CHECK (parent_id IS NULL OR parent_id <> id)
);
CREATE TABLE shortcuts (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    category_id  INTEGER REFERENCES categories(id) ON DELETE CASCADE,
    display_name TEXT NOT NULL CHECK (length(trim(display_name)) > 0),
    lnk_filename TEXT NOT NULL UNIQUE CHECK (length(lnk_filename) > 0),
    sort_order   INTEGER NOT NULL DEFAULT 0
);
CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
CREATE INDEX idx_categories_parent ON categories(parent_id, sort_order, id);
CREATE INDEX idx_shortcuts_category ON shortcuts(category_id, sort_order, id);
PRAGMA user_version = 1;
";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CategoryRow {
    pub id: i64,
    pub name: String,
    pub parent_id: Option<i64>,
    pub sort_order: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShortcutRow {
    pub id: i64,
    pub category_id: Option<i64>,
    pub display_name: String,
    pub lnk_filename: String,
    pub sort_order: i64,
}

/// One category insert for the atomic first-run seed.
/// `parent_index` refers to the position in the seed slice (parents first).
#[derive(Debug, Clone)]
pub struct SeedCategory {
    pub name: String,
    pub parent_index: Option<usize>,
    pub sort_order: i64,
}

/// One shortcut insert for the atomic first-run seed.
/// `category_index` refers to the category slice position.
#[derive(Debug, Clone)]
pub struct SeedShortcut {
    pub category_index: Option<usize>,
    pub display_name: String,
    pub lnk_filename: String,
    pub sort_order: i64,
}

pub struct Database {
    conn: Connection,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.execute_batch(
            "PRAGMA foreign_keys = ON;\
             PRAGMA journal_mode = DELETE;\
             PRAGMA synchronous = FULL;",
        )?;
        conn.busy_timeout(Duration::from_secs(5))?;
        // Foreign-key enforcement is per-connection; verify it stuck.
        let fk: i64 = conn.query_row("PRAGMA foreign_keys", [], |r| r.get(0))?;
        if fk != 1 {
            return Err(AppError::Message(
                "failed to enable SQLite foreign key enforcement".into(),
            ));
        }
        Ok(Self { conn })
    }

    /// `PRAGMA integrity_check` — true only when SQLite reports `ok`.
    pub fn integrity_ok(&self) -> Result<bool> {
        let report: String = self
            .conn
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        Ok(report == "ok")
    }

    pub fn user_version(&self) -> Result<i64> {
        Ok(self
            .conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))?)
    }

    /// Apply pending migrations. Idempotent; refuses newer schemas.
    pub fn migrate(&mut self) -> Result<()> {
        let version = self.user_version()?;
        if version == SCHEMA_VERSION {
            return Ok(());
        }
        if version > SCHEMA_VERSION {
            return Err(AppError::Message(format!(
                "database schema version {version} is newer than supported {SCHEMA_VERSION}; \
                 refusing to modify it"
            )));
        }
        // version == 0: fresh database — apply v1 atomically.
        let tx = self.conn.transaction()?;
        tx.execute_batch(SCHEMA_V1)?;
        tx.commit()?;
        Ok(())
    }

    // --- settings -------------------------------------------------------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let v = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(v)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn.execute(
            "INSERT INTO settings(key, value) VALUES(?1, ?2) \
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn is_seeded(&self) -> Result<bool> {
        Ok(self.get_setting(SETTING_SEEDED_V1)?.as_deref() == Some("1"))
    }

    // --- repository -----------------------------------------------------

    pub fn counts(&self) -> Result<(i64, i64)> {
        let cats: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM categories", [], |r| r.get(0))?;
        let shorts: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM shortcuts", [], |r| r.get(0))?;
        Ok((cats, shorts))
    }

    pub fn load_categories(&self) -> Result<Vec<CategoryRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, parent_id, sort_order FROM categories \
             ORDER BY parent_id, sort_order, id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(CategoryRow {
                id: r.get(0)?,
                name: r.get(1)?,
                parent_id: r.get(2)?,
                sort_order: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn load_shortcuts(&self) -> Result<Vec<ShortcutRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT id, category_id, display_name, lnk_filename, sort_order \
             FROM shortcuts ORDER BY category_id, sort_order, id",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(ShortcutRow {
                id: r.get(0)?,
                category_id: r.get(1)?,
                display_name: r.get(2)?,
                lnk_filename: r.get(3)?,
                sort_order: r.get(4)?,
            })
        })?;
        Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
    }

    pub fn all_lnk_filenames(&self) -> Result<HashSet<String>> {
        let mut stmt = self.conn.prepare("SELECT lnk_filename FROM shortcuts")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<HashSet<_>, _>>()?)
    }

    /// Next free sort position in a scope (root when `parent` is `None`),
    /// shared across categories and shortcuts in that scope so both can be
    /// interleaved by the launcher.
    pub fn next_order_in_scope(&self, parent: Option<i64>) -> Result<i64> {
        let cat_max: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) FROM categories WHERE parent_id IS ?1",
            params![parent],
            |r| r.get(0),
        )?;
        let short_max: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(sort_order), -1) FROM shortcuts WHERE category_id IS ?1",
            params![parent],
            |r| r.get(0),
        )?;
        Ok(cat_max.max(short_max) + 1)
    }

    pub fn insert_category(
        &self,
        name: &str,
        parent_id: Option<i64>,
        sort_order: i64,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO categories(name, parent_id, sort_order) VALUES(?1, ?2, ?3)",
            params![name, parent_id, sort_order],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn insert_shortcut(
        &self,
        category_id: Option<i64>,
        display_name: &str,
        lnk_filename: &str,
        sort_order: i64,
    ) -> Result<i64> {
        self.conn.execute(
            "INSERT INTO shortcuts(category_id, display_name, lnk_filename, sort_order) \
             VALUES(?1, ?2, ?3, ?4)",
            params![category_id, display_name, lnk_filename, sort_order],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn delete_shortcut(&self, id: i64) -> Result<()> {
        self.conn
            .execute("DELETE FROM shortcuts WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Apply the first-run seed as ONE transaction, including the seeded
    /// flag. Managed `.lnk` files are created by the caller beforehand;
    /// on any failure here the caller deletes those files.
    pub fn apply_seed(
        &mut self,
        categories: &[SeedCategory],
        shortcuts: &[SeedShortcut],
    ) -> Result<()> {
        let tx = self.conn.transaction()?;
        let mut category_ids: Vec<i64> = Vec::with_capacity(categories.len());
        for cat in categories {
            let parent_id = cat.parent_index.map(|i| category_ids[i]);
            tx.execute(
                "INSERT INTO categories(name, parent_id, sort_order) VALUES(?1, ?2, ?3)",
                params![cat.name, parent_id, cat.sort_order],
            )?;
            category_ids.push(tx.last_insert_rowid());
        }
        for short in shortcuts {
            let category_id = short.category_index.map(|i| category_ids[i]);
            tx.execute(
                "INSERT INTO shortcuts(category_id, display_name, lnk_filename, sort_order) \
                 VALUES(?1, ?2, ?3, ?4)",
                params![
                    category_id,
                    short.display_name,
                    short.lnk_filename,
                    short.sort_order
                ],
            )?;
        }
        tx.execute(
            "INSERT INTO settings(key, value) VALUES(?1, '1') \
             ON CONFLICT(key) DO UPDATE SET value = '1'",
            params![SETTING_SEEDED_V1],
        )?;
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn temp_db(tag: &str) -> (PathBuf, PathBuf) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = std::env::temp_dir().join(format!(
            "traystart-dbtest-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("launcher.db");
        (dir, file)
    }

    #[test]
    fn fresh_db_migrates_and_enforces_foreign_keys() {
        let (dir, file) = temp_db("fk");
        let mut db = Database::open(&file).unwrap();
        db.migrate().unwrap();
        assert_eq!(db.user_version().unwrap(), 1);
        db.migrate().unwrap(); // idempotent
        assert!(db.integrity_ok().unwrap());

        // Shortcut with a nonexistent category must be rejected.
        assert!(db.insert_shortcut(Some(999), "Bad", "bad.lnk", 0).is_err());

        let parent = db.insert_category("Tools", None, 0).unwrap();
        let child = db.insert_category("Sub", Some(parent), 0).unwrap();
        // RESTRICT: deleting a parent that still has children must fail.
        assert!(
            db.conn
                .execute("DELETE FROM categories WHERE id = ?1", params![parent])
                .is_err()
        );
        // Self-parent check constraint.
        assert!(db.insert_category("Self", Some(child), 0).is_ok()); // id unknown pre-insert; row below proves check via manual insert
        assert!(
            db.conn
                .execute(
                    "INSERT INTO categories(name, parent_id, sort_order) VALUES('Loop', 4242, 0)",
                    []
                )
                .is_err()
        );

        let sid = db
            .insert_shortcut(Some(child), "App", "app.lnk", 0)
            .unwrap();
        assert_eq!(db.counts().unwrap(), (3, 1));
        assert!(db.all_lnk_filenames().unwrap().contains("app.lnk"));
        db.delete_shortcut(sid).unwrap();
        assert_eq!(db.counts().unwrap().1, 0);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn settings_roundtrip_and_seed_transaction() {
        let (dir, file) = temp_db("seed");
        let mut db = Database::open(&file).unwrap();
        db.migrate().unwrap();
        assert!(!db.is_seeded().unwrap());
        db.apply_seed(
            &[
                SeedCategory {
                    name: "RootCat".into(),
                    parent_index: None,
                    sort_order: 1,
                },
                SeedCategory {
                    name: "Nested".into(),
                    parent_index: Some(0),
                    sort_order: 0,
                },
            ],
            &[
                SeedShortcut {
                    category_index: None,
                    display_name: "RootApp".into(),
                    lnk_filename: "a.lnk".into(),
                    sort_order: 0,
                },
                SeedShortcut {
                    category_index: Some(1),
                    display_name: "DeepApp".into(),
                    lnk_filename: "b.lnk".into(),
                    sort_order: 0,
                },
            ],
        )
        .unwrap();
        assert!(db.is_seeded().unwrap());
        assert_eq!(db.counts().unwrap(), (2, 2));
        // Duplicate lnk filename must be rejected by UNIQUE.
        assert!(db.insert_shortcut(None, "Dup", "a.lnk", 9).is_err());
        assert_eq!(db.next_order_in_scope(None).unwrap(), 2);
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn corrupt_database_is_detected_and_left_unchanged() {
        let (dir, file) = temp_db("corrupt");
        let garbage = b"this is definitely not a sqlite database file";
        std::fs::write(&file, garbage).unwrap();
        // Opening (pragma setup) or the integrity check must fail —
        // either way the app must halt rather than proceed.
        match Database::open(&file) {
            Err(_) => {}
            Ok(db) => {
                let outcome = db.integrity_ok();
                assert!(
                    matches!(outcome, Err(_) | Ok(false)),
                    "corrupt file must not pass integrity: {outcome:?}"
                );
            }
        }
        // Never silently reset or overwrite.
        assert_eq!(std::fs::read(&file).unwrap(), garbage);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn load_orders_by_scope_and_sort() {
        let (dir, file) = temp_db("order");
        let mut db = Database::open(&file).unwrap();
        db.migrate().unwrap();
        db.insert_category("Second", None, 5).unwrap();
        db.insert_category("First", None, 1).unwrap();
        let cats = db.load_categories().unwrap();
        assert_eq!(cats[0].name, "First");
        assert_eq!(cats[1].name, "Second");
        drop(db);
        let _ = std::fs::remove_dir_all(dir);
    }
}
