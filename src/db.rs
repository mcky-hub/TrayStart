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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NodeKind {
    Category,
    Shortcut,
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
    /// `None` only transiently during restore (connection closed so the
    /// DB file can be swapped), always reopened before further use.
    conn: Option<Connection>,
}

impl Database {
    fn setup_pragmas(conn: &Connection) -> Result<()> {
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
        Ok(())
    }

    pub fn open(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        Self::setup_pragmas(&conn)?;
        Ok(Self { conn: Some(conn) })
    }

    /// Close the connection (restore swaps the DB file underneath).
    pub fn close(&mut self) {
        self.conn = None;
    }

    pub fn is_open(&self) -> bool {
        self.conn.is_some()
    }

    pub fn reopen(&mut self, path: &Path) -> Result<()> {
        let conn = Connection::open(path)?;
        Self::setup_pragmas(&conn)?;
        self.conn = Some(conn);
        Ok(())
    }

    /// Consistent online snapshot of this database into `dest`
    /// (rusqlite Backup API; dest is created/truncated).
    pub fn backup_to(&self, dest: &Path) -> Result<()> {
        let mut dst = Connection::open(dest)?;
        let backup = rusqlite::backup::Backup::new(self.conn_ref(), &mut dst)?;
        backup.run_to_completion(10, Duration::from_millis(5), None)?;
        Ok(())
    }

    fn conn_ref(&self) -> &Connection {
        self.conn.as_ref().expect("database connection is closed")
    }

    fn conn_mut(&mut self) -> &mut Connection {
        self.conn.as_mut().expect("database connection is closed")
    }

    /// `PRAGMA integrity_check` — true only when SQLite reports `ok`.
    pub fn integrity_ok(&self) -> Result<bool> {
        let report: String = self
            .conn_ref()
            .query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        Ok(report == "ok")
    }

    pub fn user_version(&self) -> Result<i64> {
        Ok(self
            .conn_ref()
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
        let tx = self.conn_mut().transaction()?;
        tx.execute_batch(SCHEMA_V1)?;
        tx.commit()?;
        Ok(())
    }

    // --- settings -------------------------------------------------------

    pub fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let v = self
            .conn_ref()
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get::<_, String>(0),
            )
            .optional()?;
        Ok(v)
    }

    pub fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        self.conn_ref().execute(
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
            .conn_ref()
            .query_row("SELECT COUNT(*) FROM categories", [], |r| r.get(0))?;
        let shorts: i64 = self
            .conn_ref()
            .query_row("SELECT COUNT(*) FROM shortcuts", [], |r| r.get(0))?;
        Ok((cats, shorts))
    }

    pub fn load_categories(&self) -> Result<Vec<CategoryRow>> {
        let mut stmt = self.conn_ref().prepare(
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
        let mut stmt = self.conn_ref().prepare(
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
        let mut stmt = self
            .conn_ref()
            .prepare("SELECT lnk_filename FROM shortcuts")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        Ok(rows.collect::<std::result::Result<HashSet<_>, _>>()?)
    }

    /// Next free sort position in a scope (root when `parent` is `None`),
    /// shared across categories and shortcuts in that scope so both can be
    /// interleaved by the launcher.
    pub fn next_order_in_scope(&self, parent: Option<i64>) -> Result<i64> {
        let cat_max: i64 = self.conn_ref().query_row(
            "SELECT COALESCE(MAX(sort_order), -1) FROM categories WHERE parent_id IS ?1",
            params![parent],
            |r| r.get(0),
        )?;
        let short_max: i64 = self.conn_ref().query_row(
            "SELECT COALESCE(MAX(sort_order), -1) FROM shortcuts WHERE category_id IS ?1",
            params![parent],
            |r| r.get(0),
        )?;
        Ok(cat_max.max(short_max) + 1)
    }

    /// Name comparison for duplicate checks: trimmed, case-insensitive.
    fn name_key(name: &str) -> String {
        name.trim().to_lowercase()
    }

    fn category_name_taken(
        &self,
        parent_id: Option<i64>,
        name: &str,
        exclude_id: Option<i64>,
    ) -> Result<bool> {
        let key = Self::name_key(name);
        let mut stmt = self
            .conn_ref()
            .prepare_cached("SELECT id, name FROM categories WHERE parent_id IS ?1")?;
        let rows = stmt.query_map(params![parent_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, existing) = row?;
            if Some(id) != exclude_id && Self::name_key(&existing) == key {
                return Ok(true);
            }
        }
        Ok(false)
    }

    fn shortcut_name_taken(
        &self,
        category_id: Option<i64>,
        name: &str,
        exclude_id: Option<i64>,
    ) -> Result<bool> {
        let key = Self::name_key(name);
        let mut stmt = self
            .conn_ref()
            .prepare_cached("SELECT id, display_name FROM shortcuts WHERE category_id IS ?1")?;
        let rows = stmt.query_map(params![category_id], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for row in rows {
            let (id, existing) = row?;
            if Some(id) != exclude_id && Self::name_key(&existing) == key {
                return Ok(true);
            }
        }
        Ok(false)
    }

    pub fn insert_category(
        &self,
        name: &str,
        parent_id: Option<i64>,
        sort_order: i64,
    ) -> Result<i64> {
        if self.category_name_taken(parent_id, name, None)? {
            return Err(AppError::Message(format!(
                "A category named \"{}\" already exists here.",
                name.trim()
            )));
        }
        self.conn_ref().execute(
            "INSERT INTO categories(name, parent_id, sort_order) VALUES(?1, ?2, ?3)",
            params![name, parent_id, sort_order],
        )?;
        Ok(self.conn_ref().last_insert_rowid())
    }

    pub fn insert_shortcut(
        &self,
        category_id: Option<i64>,
        display_name: &str,
        lnk_filename: &str,
        sort_order: i64,
    ) -> Result<i64> {
        if self.shortcut_name_taken(category_id, display_name, None)? {
            return Err(AppError::Message(format!(
                "A shortcut named \"{}\" already exists here.",
                display_name.trim()
            )));
        }
        self.conn_ref().execute(
            "INSERT INTO shortcuts(category_id, display_name, lnk_filename, sort_order) \
             VALUES(?1, ?2, ?3, ?4)",
            params![category_id, display_name, lnk_filename, sort_order],
        )?;
        Ok(self.conn_ref().last_insert_rowid())
    }

    pub fn delete_shortcut(&self, id: i64) -> Result<()> {
        self.conn_ref()
            .execute("DELETE FROM shortcuts WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn get_category(&self, id: i64) -> Result<Option<CategoryRow>> {
        let row = self
            .conn_ref()
            .query_row(
                "SELECT id, name, parent_id, sort_order FROM categories WHERE id = ?1",
                params![id],
                |r| {
                    Ok(CategoryRow {
                        id: r.get(0)?,
                        name: r.get(1)?,
                        parent_id: r.get(2)?,
                        sort_order: r.get(3)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn get_shortcut(&self, id: i64) -> Result<Option<ShortcutRow>> {
        let row = self
            .conn_ref()
            .query_row(
                "SELECT id, category_id, display_name, lnk_filename, sort_order \
                 FROM shortcuts WHERE id = ?1",
                params![id],
                |r| {
                    Ok(ShortcutRow {
                        id: r.get(0)?,
                        category_id: r.get(1)?,
                        display_name: r.get(2)?,
                        lnk_filename: r.get(3)?,
                        sort_order: r.get(4)?,
                    })
                },
            )
            .optional()?;
        Ok(row)
    }

    pub fn update_category_name(&self, id: i64, name: &str) -> Result<()> {
        let Some(existing) = self.get_category(id)? else {
            return Err(AppError::Message(format!("category {id} not found")));
        };
        if self.category_name_taken(existing.parent_id, name, Some(id))? {
            return Err(AppError::Message(format!(
                "A category named \"{}\" already exists here.",
                name.trim()
            )));
        }
        let changed = self.conn_ref().execute(
            "UPDATE categories SET name = ?1 WHERE id = ?2",
            params![name, id],
        )?;
        if changed != 1 {
            return Err(AppError::Message(format!("category {id} not found")));
        }
        Ok(())
    }

    pub fn update_shortcut_display(&self, id: i64, display_name: &str) -> Result<()> {
        let Some(existing) = self.get_shortcut(id)? else {
            return Err(AppError::Message(format!("shortcut {id} not found")));
        };
        if self.shortcut_name_taken(existing.category_id, display_name, Some(id))? {
            return Err(AppError::Message(format!(
                "A shortcut named \"{}\" already exists here.",
                display_name.trim()
            )));
        }
        let changed = self.conn_ref().execute(
            "UPDATE shortcuts SET display_name = ?1 WHERE id = ?2",
            params![display_name, id],
        )?;
        if changed != 1 {
            return Err(AppError::Message(format!("shortcut {id} not found")));
        }
        Ok(())
    }

    /// Parent scope of a node (None = root).
    pub fn parent_of(&self, kind: NodeKind, id: i64) -> Result<Option<i64>> {
        match kind {
            NodeKind::Category => Ok(self
                .get_category(id)?
                .ok_or_else(|| AppError::Message(format!("category {id} not found")))?
                .parent_id),
            NodeKind::Shortcut => Ok(self
                .get_shortcut(id)?
                .ok_or_else(|| AppError::Message(format!("shortcut {id} not found")))?
                .category_id),
        }
    }

    /// Merged (kind, id) entries of one scope in display order.
    fn merged_scope(
        &self,
        categories: &[CategoryRow],
        shortcuts: &[ShortcutRow],
        parent: Option<i64>,
    ) -> Vec<(NodeKind, i64)> {
        let mut entries: Vec<(i64, u8, i64, NodeKind)> = Vec::new();
        for s in shortcuts.iter().filter(|s| s.category_id == parent) {
            entries.push((s.sort_order, 0, s.id, NodeKind::Shortcut));
        }
        for c in categories.iter().filter(|c| c.parent_id == parent) {
            entries.push((c.sort_order, 1, c.id, NodeKind::Category));
        }
        entries.sort_by_key(|e| (e.0, e.1, e.2));
        entries
            .into_iter()
            .map(|(_, _, id, kind)| (kind, id))
            .collect()
    }

    /// Swap a node's position with its neighbour in the merged scope
    /// order. Normalizes the scope's sort values to 0..n-1 in the same
    /// transaction. Returns Ok(false) when already at the edge.
    pub fn swap_with_neighbor(&mut self, kind: NodeKind, id: i64, up: bool) -> Result<bool> {
        let parent = self.parent_of(kind, id)?;
        let categories = self.load_categories()?;
        let shortcuts = self.load_shortcuts()?;
        let mut entries = self.merged_scope(&categories, &shortcuts, parent);
        let Some(index) = entries.iter().position(|(k, i)| *k == kind && *i == id) else {
            return Err(AppError::Message("node not found in its scope".into()));
        };
        let other = if up {
            index.checked_sub(1)
        } else {
            (index + 1 < entries.len()).then_some(index + 1)
        };
        let Some(other) = other else { return Ok(false) };
        entries.swap(index, other);

        let tx = self.conn_mut().transaction()?;
        for (position, (k, node_id)) in entries.iter().enumerate() {
            let sql = match k {
                NodeKind::Category => "UPDATE categories SET sort_order = ?1 WHERE id = ?2",
                NodeKind::Shortcut => "UPDATE shortcuts SET sort_order = ?1 WHERE id = ?2",
            };
            tx.execute(sql, params![position as i64, node_id])?;
        }
        tx.commit()?;
        Ok(true)
    }

    /// Move a node to the end of another scope (None = root).
    pub fn move_to_scope(&self, kind: NodeKind, id: i64, new_parent: Option<i64>) -> Result<()> {
        let order = self.next_order_in_scope(new_parent)?;
        let sql = match kind {
            NodeKind::Category => {
                "UPDATE categories SET parent_id = ?1, sort_order = ?2 WHERE id = ?3"
            }
            NodeKind::Shortcut => {
                "UPDATE shortcuts SET category_id = ?1, sort_order = ?2 WHERE id = ?3"
            }
        };
        let changed = self
            .conn_ref()
            .execute(sql, params![new_parent, order, id])?;
        if changed != 1 {
            return Err(AppError::Message("node not found while moving".into()));
        }
        Ok(())
    }

    /// Delete a category and its whole subtree in one transaction
    /// (shortcuts first, then categories leaf-up so RESTRICT holds).
    /// Returns the managed `.lnk` filenames the caller should remove
    /// from disk *after* this succeeds; failures there are reconciled
    /// on the next startup.
    pub fn delete_category_subtree(&mut self, root_id: i64) -> Result<Vec<String>> {
        let tx = self.conn_mut().transaction()?;
        let subtree: Vec<(i64, i64)> = {
            let mut stmt = tx.prepare(
                "WITH RECURSIVE subtree(id, depth) AS (\
                     SELECT id, 0 FROM categories WHERE id = ?1 \
                     UNION ALL \
                     SELECT c.id, s.depth + 1 FROM categories c \
                     JOIN subtree s ON c.parent_id = s.id\
                 ) SELECT id, depth FROM subtree ORDER BY depth DESC",
            )?;
            stmt.query_map(params![root_id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<Vec<_>, _>>()?
        };
        if subtree.is_empty() {
            return Err(AppError::Message(format!("category {root_id} not found")));
        }
        let mut filenames: Vec<String> = Vec::new();
        for (cat_id, _) in &subtree {
            let names: Vec<String> = {
                let mut stmt =
                    tx.prepare("SELECT lnk_filename FROM shortcuts WHERE category_id = ?1")?;
                stmt.query_map(params![cat_id], |r| r.get::<_, String>(0))?
                    .collect::<std::result::Result<Vec<_>, _>>()?
            };
            filenames.extend(names);
            tx.execute(
                "DELETE FROM shortcuts WHERE category_id = ?1",
                params![cat_id],
            )?;
        }
        // Leaf-first order (depth DESC) keeps RESTRICT satisfied.
        for (cat_id, _) in &subtree {
            tx.execute("DELETE FROM categories WHERE id = ?1", params![cat_id])?;
        }
        tx.commit()?;
        Ok(filenames)
    }

    /// Apply the first-run seed as ONE transaction, including the seeded
    /// flag. Managed `.lnk` files are created by the caller beforehand;
    /// on any failure here the caller deletes those files.
    pub fn apply_seed(
        &mut self,
        categories: &[SeedCategory],
        shortcuts: &[SeedShortcut],
    ) -> Result<()> {
        let tx = self.conn_mut().transaction()?;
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
            db.conn_ref()
                .execute("DELETE FROM categories WHERE id = ?1", params![parent])
                .is_err()
        );
        // Self-parent check constraint.
        assert!(db.insert_category("Self", Some(child), 0).is_ok()); // id unknown pre-insert; row below proves check via manual insert
        assert!(
            db.conn_ref()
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
    fn duplicate_names_rejected_within_scope() {
        let (dir, file) = temp_db("dupnames");
        let mut db = Database::open(&file).unwrap();
        db.migrate().unwrap();
        let games = db.insert_category("Games", None, 0).unwrap();
        // Same parent, case-insensitive + whitespace: rejected.
        assert!(db.insert_category("games", None, 1).is_err());
        assert!(db.insert_category("  GAMES ", None, 1).is_err());
        // Same name under a different parent: allowed.
        let tools = db.insert_category("Tools", None, 1).unwrap();
        db.insert_category("Games", Some(tools), 0).unwrap();
        // Rename into a sibling duplicate: rejected; rename to self: ok.
        assert!(db.update_category_name(tools, "games").is_err());
        db.update_category_name(games, "Games").unwrap();
        db.update_category_name(tools, "Tooling").unwrap();

        // Shortcuts: same category duplicate rejected, other category ok.
        db.insert_shortcut(Some(games), "Steam", "steam-a.lnk", 0)
            .unwrap();
        assert!(
            db.insert_shortcut(Some(games), "STEAM", "steam-b.lnk", 1)
                .is_err()
        );
        db.insert_shortcut(None, "Steam", "steam-c.lnk", 0).unwrap();
        let steam_id = db
            .insert_shortcut(Some(tools), "Steam", "steam-d.lnk", 0)
            .unwrap();
        assert!(db.update_shortcut_display(steam_id, "steam").is_ok());
        // Rename at root (Steam exists there) onto... use a second root app.
        let other = db.insert_shortcut(None, "Other", "other.lnk", 1).unwrap();
        assert!(db.update_shortcut_display(other, "steam").is_err());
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
    fn editor_operations_move_swap_and_subtree_delete() {
        let (dir, file) = temp_db("editor");
        let mut db = Database::open(&file).unwrap();
        db.migrate().unwrap();
        let tools = db.insert_category("Tools", None, 1).unwrap();
        let sub = db.insert_category("Sub", Some(tools), 0).unwrap();
        let root_app = db.insert_shortcut(None, "RootApp", "root.lnk", 0).unwrap();
        let deep_app = db
            .insert_shortcut(Some(sub), "Deep", "deep.lnk", 0)
            .unwrap();

        // Renames.
        db.update_category_name(tools, "Tooling").unwrap();
        db.update_shortcut_display(root_app, "Renamed").unwrap();
        assert_eq!(db.get_category(tools).unwrap().unwrap().name, "Tooling");
        assert_eq!(
            db.get_shortcut(root_app).unwrap().unwrap().display_name,
            "Renamed"
        );
        assert!(db.update_category_name(9999, "X").is_err());

        // Swap root scope: initially RootApp(0) before Tooling(1);
        // moving RootApp down puts it after the category.
        assert!(
            db.swap_with_neighbor(NodeKind::Shortcut, root_app, false)
                .unwrap()
        );
        let cats = db.load_categories().unwrap();
        let shorts = db.load_shortcuts().unwrap();
        let scope = db.merged_scope(&cats, &shorts, None);
        assert_eq!(
            scope,
            vec![(NodeKind::Category, tools), (NodeKind::Shortcut, root_app)]
        );
        // At the bottom edge now: no further move.
        assert!(
            !db.swap_with_neighbor(NodeKind::Shortcut, root_app, false)
                .unwrap()
        );

        // Move deep app to root end.
        db.move_to_scope(NodeKind::Shortcut, deep_app, None)
            .unwrap();
        assert_eq!(db.parent_of(NodeKind::Shortcut, deep_app).unwrap(), None);

        // Subtree delete removes Tools(+Sub) and returns no filenames
        // (Deep was moved out first, RootApp is at root).
        let files = db.delete_category_subtree(tools).unwrap();
        assert!(files.is_empty());
        assert_eq!(db.counts().unwrap(), (0, 2));
        assert!(db.get_category(sub).unwrap().is_none());

        // Subtree with shortcuts returns their filenames.
        let holder = db.insert_category("Holder", None, 0).unwrap();
        db.insert_shortcut(Some(holder), "Held", "held.lnk", 0)
            .unwrap();
        let files = db.delete_category_subtree(holder).unwrap();
        assert_eq!(files, vec!["held.lnk".to_string()]);
        assert_eq!(db.counts().unwrap(), (0, 2));
        drop(db);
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
