//! Native cascading popup-menu construction and placement.
//!
//! Menus are built with `CreatePopupMenu` + `InsertMenuItemW`. Application
//! and category rows are owner-drawn (`MFT_OWNERDRAW`); the menu tree is
//! mapped to stable, globally-unique command IDs for `TPM_RETURNCMD`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{POINT, RECT};
use windows::Win32::UI::WindowsAndMessaging::HICON;
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, HMENU, InsertMenuItemW, MENUITEMINFOW, MFT_OWNERDRAW, MIIM_DATA, MIIM_FTYPE,
    MIIM_ID, MIIM_SUBMENU,
};
use windows::core::PWSTR;

use crate::error::Result;
use crate::icons::IconCache;
use crate::model::MenuNode;

/// Data a `WM_MEASUREITEM`/`WM_DRAWITEM` handler needs for one row.
/// Owned by the caller in a `Vec<Box<…>>` so addresses stay stable while
/// the modal menu loop runs.
#[derive(Debug)]
pub struct ItemRecord {
    pub text: String,
    pub icon: HICON,
    pub is_category: bool,
}

/// Scale a logical (96-DPI) measurement to physical pixels, rounded.
pub fn scale(logical: i32, dpi: u32) -> i32 {
    (((logical as i64 * dpi as i64) + 48) / 96) as i32
}

pub const ICON_LOGICAL_PX: i32 = 32;
pub const ROW_LOGICAL_PX: i32 = 44;

/// Where/how to ask `TrackPopupMenuEx` to show a popup.
// `flags` is the raw TPM_* bitmask consumed by TrackPopupMenuEx.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub x: i32,
    pub y: i32,
    pub flags: u32,
}

/// Choose popup alignment from a tray/cursor point and the monitor's work
/// area. Taskbar-adjacent points sit outside `rcWork`, which is how the
/// bottom/top taskbar cases are detected.
pub fn placement_for_point(point: POINT, work: RECT, dpi: u32) -> Placement {
    use windows::Win32::UI::WindowsAndMessaging::{
        TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTALIGN, TPM_TOPALIGN, TPM_WORKAREA,
    };

    let (y, vertical) = if point.y >= work.bottom {
        (work.bottom, TPM_BOTTOMALIGN)
    } else if point.y < work.top {
        (work.top, TPM_TOPALIGN)
    } else if point.y > (work.top + work.bottom) / 2 {
        (point.y, TPM_BOTTOMALIGN)
    } else {
        (point.y, TPM_TOPALIGN)
    };

    let right_margin = scale(340, dpi);
    let (x, horizontal) = if point.x > work.right - right_margin {
        (work.right, TPM_RIGHTALIGN)
    } else {
        (point.x, TPM_LEFTALIGN)
    };

    Placement {
        x,
        y,
        flags: (TPM_WORKAREA | vertical | horizontal).0,
    }
}

/// Build the native menu tree. Returns the root `HMENU`; destroying the
/// root destroys all submenus (standard Win32 semantics).
// Boxing is load-bearing: dwItemData pointers must not move during build.
#[allow(clippy::vec_box)]
pub fn build_menu(
    nodes: &[MenuNode],
    icons: &mut IconCache,
    windows_dir: &Path,
    dpi: u32,
    records: &mut Vec<Box<ItemRecord>>,
    actions: &mut HashMap<u32, PathBuf>,
) -> Result<HMENU> {
    let root = unsafe { CreatePopupMenu() }?;
    let icon_px = scale(ICON_LOGICAL_PX, dpi);
    let folder_icon = icons.folder_icon(windows_dir, icon_px).unwrap_or_default();
    let mut next_id: u32 = 1000;
    build_into(
        root,
        nodes,
        icons,
        folder_icon,
        icon_px,
        &mut next_id,
        records,
        actions,
    )?;
    Ok(root)
}

#[allow(clippy::too_many_arguments, clippy::vec_box)]
fn build_into(
    parent: HMENU,
    nodes: &[MenuNode],
    icons: &mut IconCache,
    folder_icon: HICON,
    icon_px: i32,
    next_id: &mut u32,
    records: &mut Vec<Box<ItemRecord>>,
    actions: &mut HashMap<u32, PathBuf>,
) -> Result<()> {
    // Position is the running index: InsertMenuItemW with by-position
    // inserts AT that index, so 0 would prepend and reverse the menu.
    for (pos, node) in nodes.iter().enumerate() {
        let id = *next_id;
        *next_id += 1;

        match node {
            MenuNode::App { name, path } => {
                let icon = icons.icon_for(path, icon_px).unwrap_or_default();
                let ptr = push_record(records, name, icon, false);
                insert_owner_drawn(parent, None, id, ptr, pos as u32)?;
                actions.insert(id, path.clone());
            }
            MenuNode::Category { name, children } => {
                let sub = unsafe { CreatePopupMenu() }?;
                if let Err(e) = build_into(
                    sub,
                    children,
                    icons,
                    folder_icon,
                    icon_px,
                    next_id,
                    records,
                    actions,
                ) {
                    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyMenu(sub) };
                    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyMenu(parent) };
                    return Err(e);
                }
                let ptr = push_record(records, name, folder_icon, true);
                if let Err(e) = insert_owner_drawn(parent, Some(sub), id, ptr, pos as u32) {
                    let _ = unsafe { windows::Win32::UI::WindowsAndMessaging::DestroyMenu(sub) };
                    return Err(e);
                }
            }
        }
    }
    Ok(())
}

/// Find the record whose *pointee* address equals the `dwItemData` value
/// stored in the menu item. (through `find`, items arrive as `&&Box<_>`;
// taking the address of `**b` there yields the Vec slot, not the pointee.)
pub fn find_record(records: &[Box<ItemRecord>], data: usize) -> Option<&ItemRecord> {
    records
        .iter()
        .find(|b| {
            let item: &ItemRecord = b;
            std::ptr::from_ref(item) as usize == data
        })
        .map(|b| &**b)
}

#[allow(clippy::vec_box)]
fn push_record(
    records: &mut Vec<Box<ItemRecord>>,
    text: &str,
    icon: HICON,
    is_category: bool,
) -> usize {
    let boxed = Box::new(ItemRecord {
        text: text.to_string(),
        icon,
        is_category,
    });
    let ptr = &*boxed as *const ItemRecord as usize;
    records.push(boxed);
    ptr
}

fn insert_owner_drawn(
    parent: HMENU,
    submenu: Option<HMENU>,
    id: u32,
    data: usize,
    position: u32,
) -> Result<()> {
    let mut mask = MIIM_FTYPE | MIIM_DATA;
    if let Some(sub) = submenu {
        mask |= MIIM_SUBMENU;
        let _ = sub;
    } else {
        mask |= MIIM_ID;
    }
    let mii = MENUITEMINFOW {
        cbSize: std::mem::size_of::<MENUITEMINFOW>() as u32,
        fMask: mask,
        fType: MFT_OWNERDRAW,
        fState: Default::default(),
        wID: id,
        hSubMenu: submenu.unwrap_or_default(),
        hbmpChecked: Default::default(),
        hbmpUnchecked: Default::default(),
        dwItemData: data,
        dwTypeData: PWSTR::null(),
        cch: 0,
        hbmpItem: Default::default(),
    };
    // SAFETY: `mii` is fully initialised and borrowed for the call only.
    unsafe { InsertMenuItemW(parent, position, true, &mii) }?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        TPM_BOTTOMALIGN, TPM_LEFTALIGN, TPM_RIGHTALIGN, TPM_TOPALIGN,
    };

    fn work() -> RECT {
        RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        }
    }

    #[test]
    fn scale_rounds_at_96_125_150_200() {
        assert_eq!(scale(32, 96), 32);
        assert_eq!(scale(32, 120), 40);
        assert_eq!(scale(32, 144), 48);
        assert_eq!(scale(32, 192), 64);
        assert_eq!(scale(44, 192), 88);
    }

    #[test]
    fn bottom_taskbar_point_aligns_above_work_area() {
        // Point is inside the bottom taskbar (below rcWork.bottom).
        let p = placement_for_point(POINT { x: 1800, y: 1065 }, work(), 96);
        assert_eq!(p.y, 1040);
        assert_ne!(p.flags & TPM_BOTTOMALIGN.0, 0);
    }

    #[test]
    fn top_taskbar_point_aligns_below_work_area() {
        let p = placement_for_point(POINT { x: 100, y: 20 }, RECT { top: 40, ..work() }, 96);
        assert_eq!(p.y, 40);
        // TPM_TOPALIGN is 0x0000 in Win32; assert by absence of BOTTOMALIGN.
        assert_eq!(TPM_TOPALIGN.0, 0);
        assert_eq!(p.flags & TPM_BOTTOMALIGN.0, 0);
    }

    #[test]
    fn near_right_edge_right_aligns() {
        let p = placement_for_point(POINT { x: 1850, y: 1065 }, work(), 96);
        assert_eq!(p.x, 1920);
        assert_ne!(p.flags & TPM_RIGHTALIGN.0, 0);
    }

    #[test]
    fn find_record_matches_pointee_address() {
        let records: Vec<Box<ItemRecord>> = vec![
            Box::new(ItemRecord {
                text: "a".into(),
                icon: HICON::default(),
                is_category: false,
            }),
            Box::new(ItemRecord {
                text: "b".into(),
                icon: HICON::default(),
                is_category: true,
            }),
        ];
        let addr = std::ptr::from_ref(&*records[1]) as usize;
        let hit = find_record(&records, addr).expect("pointee address must match");
        assert_eq!(hit.text, "b");
        assert!(hit.is_category);
        assert!(find_record(&records, addr + 1).is_none());
        assert!(find_record(&records, 0).is_none());
    }

    #[test]
    fn left_side_left_aligns_at_point() {
        let p = placement_for_point(POINT { x: 300, y: 1065 }, work(), 96);
        assert_eq!(p.x, 300);
        // TPM_LEFTALIGN is 0x0000 in Win32; assert by absence of RIGHTALIGN.
        assert_eq!(TPM_LEFTALIGN.0, 0);
        assert_eq!(p.flags & TPM_RIGHTALIGN.0, 0);
    }
}
