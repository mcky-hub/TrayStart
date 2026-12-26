//! Hardcoded Phase 1 menu model.
//!
//! Paths are resolved from the Windows directory (`%SystemRoot%`), never
//! assumed to live on a fixed drive. Every fixture is a stock Windows
//! executable, so the proof of concept launches nothing exotic.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MenuNode {
    App {
        name: String,
        exe: PathBuf,
    },
    Category {
        name: String,
        children: Vec<MenuNode>,
    },
}

fn app(name: &str, exe: PathBuf) -> MenuNode {
    MenuNode::App {
        name: name.to_string(),
        exe,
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
                    MenuNode::App { exe, .. } => {
                        assert!(exe.starts_with(r"C:\Windows"), "unexpected path {exe:?}");
                        assert_eq!(exe.extension().unwrap(), "exe");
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
}
