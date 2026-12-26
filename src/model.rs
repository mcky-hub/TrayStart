//! Hardcoded Phase 1 menu model.
//!
//! Paths are resolved from the Windows directory (`%SystemRoot%`), never
//! assumed to live on a fixed drive. Every fixture is a stock Windows
//! executable, so the proof of concept launches nothing exotic.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

use crate::db::{CategoryRow, ShortcutRow};
use crate::error::{AppError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuNode {
    /// `path` is the launchable file shown in the menu: a managed `.lnk`
    /// for database-backed entries, a source `.exe` in the seed spec.
    App { name: String, path: PathBuf },
    Category {
        name: String,
        children: Vec<MenuNode>,
    },
}

fn app(name: &str, exe: PathBuf) -> MenuNode {
    MenuNode::App {
        name: name.to_string(),
        path: exe,
    }
}

fn category(name: &str, children: Vec<MenuNode>) -> MenuNode {
    MenuNode::Category {
        name: name.to_string(),
        children,
    }
}

/// Build the hardcoded prototype tree rooted at the launcher popup.
///
/// Category nesting reaches three levels
/// (System Tools > Windows Utilities > Management) to validate cascading.
pub fn hardcoded_model(windows_dir: &Path) -> Vec<MenuNode> {
    let system32 = windows_dir.join("System32");
    let powershell = system32
        .join("WindowsPowerShell")
        .join("v1.0")
        .join("powershell.exe");
    let notepad = system32.join("notepad.exe");
    let cmd = system32.join("cmd.exe");
    let explorer = windows_dir.join("explorer.exe");
    // regedit.exe lives in the Windows directory itself, not System32.
    let regedit = windows_dir.join("regedit.exe");
    let msconfig = system32.join("msconfig.exe");
    let taskmgr = system32.join("taskmgr.exe");
    let control = system32.join("control.exe");
    let charmap = system32.join("charmap.exe");

    vec![
        app("Notepad", notepad.clone()),
        app("Command Prompt", cmd.clone()),
        category(
            "System Tools",
            vec![
                app("Windows PowerShell", powershell),
                category(
                    "Windows Utilities",
                    vec![
                        app("Registry Editor", regedit),
                        app("System Configuration", msconfig),
                        category(
                            "Management",
                            vec![app("Task Manager", taskmgr), app("Control Panel", control)],
                        ),
                    ],
                ),
            ],
        ),
        category(
            "Accessories",
            vec![
                app("File Explorer", explorer),
                category(
                    "Command Utilities",
                    vec![app("Character Map", charmap), app("Command Prompt", cmd)],
                ),
            ],
        ),
    ]
}

/// Assemble the display tree from database rows.
///
/// Children of each scope are merged across shortcuts and categories by
/// their shared `sort_order` space. Orphaned rows and parent cycles are
/// hard errors — the caller must surface them, never render a partial
/// tree silently.
pub fn build_tree(
    categories: &[CategoryRow],
    shortcuts: &[ShortcutRow],
    shortcuts_dir: &Path,
) -> Result<Vec<MenuNode>> {
    let cat_ids: HashSet<i64> = categories.iter().map(|c| c.id).collect();

    for cat in categories {
        if let Some(parent) = cat.parent_id
            && !cat_ids.contains(&parent)
        {
            return Err(AppError::Message(format!(
                "category {} ({:?}) references missing parent {parent}",
                cat.id, cat.name
            )));
        }
    }
    for short in shortcuts {
        if let Some(cat) = short.category_id
            && !cat_ids.contains(&cat)
        {
            return Err(AppError::Message(format!(
                "shortcut {} ({:?}) references missing category {cat}",
                short.id, short.display_name
            )));
        }
    }

    // Cycle detection: walk each parent chain with a visited set.
    let parent_of: HashMap<i64, Option<i64>> =
        categories.iter().map(|c| (c.id, c.parent_id)).collect();
    for cat in categories {
        let mut seen: HashSet<i64> = HashSet::new();
        let mut cursor = Some(cat.id);
        while let Some(id) = cursor {
            if !seen.insert(id) {
                return Err(AppError::Message(format!(
                    "cycle detected in category hierarchy at category {id}"
                )));
            }
            cursor = parent_of.get(&id).copied().flatten();
        }
    }

    fn level(
        parent: Option<i64>,
        categories: &[CategoryRow],
        shortcuts: &[ShortcutRow],
        shortcuts_dir: &Path,
    ) -> Vec<MenuNode> {
        // kind rank: shortcuts (0) before categories (1) on equal order.
        let mut entries: Vec<(i64, u8, i64, MenuNode)> = Vec::new();
        for short in shortcuts.iter().filter(|s| s.category_id == parent) {
            entries.push((
                short.sort_order,
                0,
                short.id,
                MenuNode::App {
                    name: short.display_name.clone(),
                    path: shortcuts_dir.join(&short.lnk_filename),
                },
            ));
        }
        for cat in categories.iter().filter(|c| c.parent_id == parent) {
            entries.push((
                cat.sort_order,
                1,
                cat.id,
                MenuNode::Category {
                    name: cat.name.clone(),
                    children: level(Some(cat.id), categories, shortcuts, shortcuts_dir),
                },
            ));
        }
        entries.sort_by_key(|(order, kind, id, _)| (*order, *kind, *id));
        entries.into_iter().map(|(_, _, _, node)| node).collect()
    }

    Ok(level(None, categories, shortcuts, shortcuts_dir))
}

/// Would setting `category_id`'s parent to `new_parent` create a cycle
/// (or reference a missing category)? Used by editor move operations;
/// the picker already excludes descendants, this is the safety net.
pub fn would_create_cycle(
    categories: &[CategoryRow],
    category_id: i64,
    new_parent: Option<i64>,
) -> bool {
    let Some(mut cursor) = new_parent else {
        return false;
    };
    let parent_of: HashMap<i64, Option<i64>> =
        categories.iter().map(|c| (c.id, c.parent_id)).collect();
    loop {
        if cursor == category_id {
            return true;
        }
        match parent_of.get(&cursor) {
            Some(Some(parent)) => cursor = *parent,
            Some(None) => return false,
            None => return true, // missing parent: invalid move
        }
    }
}

/// Maximum depth of nested *categories* (root-level apps alone = 0).
#[cfg(test)]
pub fn max_category_depth(nodes: &[MenuNode]) -> usize {
    nodes
        .iter()
        .map(|n| match n {
            MenuNode::App { .. } => 0,
            MenuNode::Category { children, .. } => 1 + max_category_depth(children),
        })
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
pub fn count_apps(nodes: &[MenuNode]) -> usize {
    nodes
        .iter()
        .map(|n| match n {
            MenuNode::App { .. } => 1,
            MenuNode::Category { children, .. } => count_apps(children),
        })
        .sum()
}

#[cfg(test)]
pub fn count_categories(nodes: &[MenuNode]) -> usize {
    nodes
        .iter()
        .map(|n| match n {
            MenuNode::App { .. } => 0,
            MenuNode::Category { children, .. } => 1 + count_categories(children),
        })
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn model() -> Vec<MenuNode> {
        hardcoded_model(&PathBuf::from(r"C:\Windows"))
    }

    #[test]
    fn paths_are_rooted_under_windows_dir() {
        fn walk(nodes: &[MenuNode]) {
            for n in nodes {
                match n {
                    MenuNode::App { path, .. } => {
                        assert!(path.starts_with(r"C:\Windows"), "unexpected path {path:?}");
                        assert_eq!(path.extension().unwrap(), "exe");
                    }
                    MenuNode::Category { children, .. } => walk(children),
                }
            }
        }
        walk(&model());
    }

    #[test]
    fn has_root_apps_and_three_category_levels() {
        let m = model();
        assert!(
            matches!(m[0], MenuNode::App { .. }),
            "first root entry must be an app"
        );
        assert!(
            matches!(m[1], MenuNode::App { .. }),
            "second root entry must be an app"
        );
        assert_eq!(max_category_depth(&m), 3);
        assert!(count_categories(&m) >= 5);
        assert!(count_apps(&m) >= 8);
    }

    #[test]
    fn deepest_level_contains_launchable_apps() {
        fn deepest(nodes: &[MenuNode], depth: usize) -> Option<&[MenuNode]> {
            if depth == 3 {
                return Some(nodes);
            }
            nodes.iter().find_map(|n| match n {
                MenuNode::Category { children, .. } => deepest(children, depth + 1),
                MenuNode::App { .. } => None,
            })
        }
        let m = model();
        let level = deepest(&m, 0).expect("three-level category chain");
        assert!(level.iter().all(|n| matches!(n, MenuNode::App { .. })));
    }

    fn cat(id: i64, name: &str, parent: Option<i64>, sort: i64) -> CategoryRow {
        CategoryRow {
            id,
            name: name.into(),
            parent_id: parent,
            sort_order: sort,
        }
    }

    fn short(id: i64, category: Option<i64>, name: &str, file: &str, sort: i64) -> ShortcutRow {
        ShortcutRow {
            id,
            category_id: category,
            display_name: name.into(),
            lnk_filename: file.into(),
            sort_order: sort,
        }
    }

    #[test]
    fn build_tree_merges_kinds_by_shared_order() {
        let cats = vec![cat(1, "Tools", None, 1), cat(2, "Sub", Some(1), 0)];
        let shorts = vec![
            short(10, None, "RootApp", "root.lnk", 0),
            short(11, Some(1), "NestedApp", "nested.lnk", 0),
            short(12, None, "LastApp", "last.lnk", 2),
        ];
        let dir = PathBuf::from(r"C:\data\shortcuts");
        let tree = build_tree(&cats, &shorts, &dir).unwrap();
        let names: Vec<&str> = tree
            .iter()
            .map(|n| match n {
                MenuNode::App { name, .. } => name.as_str(),
                MenuNode::Category { name, .. } => name.as_str(),
            })
            .collect();
        assert_eq!(names, vec!["RootApp", "Tools", "LastApp"]);
        match &tree[0] {
            MenuNode::App { path, .. } => assert_eq!(path, &dir.join("root.lnk")),
            _ => unreachable!(),
        }
        match &tree[1] {
            MenuNode::Category { children, .. } => {
                assert!(matches!(children[0], MenuNode::App { .. }));
                assert!(matches!(children[1], MenuNode::Category { .. }));
            }
            _ => unreachable!(),
        }
    }

    #[test]
    fn would_create_cycle_detects_self_and_descendant_moves() {
        let cats = vec![
            cat(1, "A", None, 0),
            cat(2, "B", Some(1), 0),
            cat(3, "C", Some(2), 0),
        ];
        assert!(would_create_cycle(&cats, 1, Some(1))); // self
        assert!(would_create_cycle(&cats, 1, Some(3))); // descendant
        assert!(would_create_cycle(&cats, 1, Some(99))); // missing parent
        assert!(!would_create_cycle(&cats, 1, None)); // to root
        assert!(!would_create_cycle(&cats, 3, Some(1))); // leaf up to A
        assert!(!would_create_cycle(&cats, 2, None));
    }

    #[test]
    fn build_tree_rejects_orphans_and_cycles() {
        let dir = PathBuf::from(r"C:\data\shortcuts");
        // Orphan category parent.
        assert!(build_tree(&[cat(1, "A", Some(99), 0)], &[], &dir).is_err());
        // Orphan shortcut category.
        assert!(build_tree(&[], &[short(1, Some(99), "S", "s.lnk", 0)], &dir).is_err());
        // Cycle 1 -> 2 -> 1.
        assert!(
            build_tree(
                &[cat(1, "A", Some(2), 0), cat(2, "B", Some(1), 0)],
                &[],
                &dir
            )
            .is_err()
        );
    }
}
