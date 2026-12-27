//! Native icon extraction and caching.
//!
//! Icons are extracted once per unique target path at the size requested for
//! the current DPI and cached as owned `HICON`s. The cache owns every handle
//! it returns and must be destroyed on shutdown (`DestroyIcon`).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
use windows::Win32::UI::Shell::{
    ExtractIconExW, SHFILEINFOW, SHGFI_ICON, SHGFI_LARGEICON, SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, HICON};
use windows::core::PCWSTR;

/// UTF-16 NUL-terminated copy of a path's OsStr.
pub fn wide_path(path: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let mut v: Vec<u16> = path.as_os_str().encode_wide().collect();
    v.push(0);
    v
}

pub fn wide_str(s: &str) -> Vec<u16> {
    let mut v: Vec<u16> = s.encode_utf16().collect();
    v.push(0);
    v
}

#[derive(Default)]
pub struct IconCache {
    apps: HashMap<PathBuf, HICON>,
    folder: HashMap<i32, HICON>,
}

impl IconCache {
    pub fn new() -> Self {
        Self::default()
    }

    /// Owned icon for an executable or managed `.lnk`, extracted at
    /// `icon_px` physical pixels. For a `.lnk` the icon is taken from its
    /// resolved target when possible, falling back to the link itself.
    pub fn icon_for(&mut self, exe: &Path, icon_px: i32) -> Option<HICON> {
        if let Some(h) = self.apps.get(exe) {
            return Some(*h);
        }
        let owned = self.extract_uncached(exe, icon_px);
        if let Some(h) = owned {
            self.apps.insert(exe.to_path_buf(), h);
        }
        owned
    }

    /// Destroy every cached icon (used after a restore swaps all files).
    pub fn clear_all(&mut self) {
        for (_, h) in self.apps.drain() {
            // SAFETY: owned solely by this cache.
            unsafe {
                let _ = DestroyIcon(h);
            }
        }
        for (_, h) in self.folder.drain() {
            // SAFETY: same as above.
            unsafe {
                let _ = DestroyIcon(h);
            }
        }
    }

    /// Insert an externally obtained icon into the cache (owned here).
    pub fn insert_cached(&mut self, key: PathBuf, icon: HICON) {
        if let Some(old) = self.apps.insert(key, icon) {
            // SAFETY: replaced handle was owned solely by this cache.
            unsafe {
                let _ = DestroyIcon(old);
            }
        }
    }

    /// Drop any cached icon for `path` (e.g. after its target changed),
    /// destroying the owned `HICON`.
    pub fn invalidate(&mut self, path: &Path) {
        if let Some(h) = self.apps.remove(path) {
            // SAFETY: handle is owned solely by this cache.
            unsafe {
                let _ = DestroyIcon(h);
            }
        }
    }

    /// Extract an icon without caching; the caller owns the returned
    /// `HICON` and must destroy it. Used for small editor imagelist icons.
    pub fn icon_small_owned(&self, path: &Path, icon_px: i32) -> Option<HICON> {
        self.extract_uncached(path, icon_px)
    }

    fn extract_uncached(&self, path: &Path, icon_px: i32) -> Option<HICON> {
        // Internet shortcuts may name an explicit icon file.
        let is_url = path
            .extension()
            .map(|e| e.to_string_lossy().eq_ignore_ascii_case("url"))
            .unwrap_or(false);
        if is_url && let Some(icon_file) = crate::shortcuts::url_icon_file(path) {
            let icon_path = {
                let p = PathBuf::from(&icon_file);
                if p.is_absolute() {
                    p
                } else {
                    path.parent().map(|d| d.join(&p)).unwrap_or(p)
                }
            };
            if let Some(icon) = extract_exe_icon(&icon_path, icon_px)
                .or_else(|| extract_sh_get_file_info(&icon_path))
            {
                return Some(icon);
            }
        }
        let is_lnk = path
            .extension()
            .map(|e| e.to_string_lossy().eq_ignore_ascii_case("lnk"))
            .unwrap_or(false);
        if is_lnk
            && let Ok(Some(target)) = crate::shortcuts::resolve_lnk_target(path)
            && target.is_absolute()
            && let Some(icon) =
                extract_exe_icon(&target, icon_px).or_else(|| extract_sh_get_file_info(&target))
        {
            return Some(icon);
        }
        extract_exe_icon(path, icon_px).or_else(|| extract_sh_get_file_info(path))
    }

    /// Traditional Windows folder icon, extracted against the Windows
    /// directory itself (which yields the generic closed-folder glyph).
    pub fn folder_icon(&mut self, windows_dir: &Path, icon_px: i32) -> Option<HICON> {
        if let Some(h) = self.folder.get(&icon_px) {
            return Some(*h);
        }
        let wide = wide_path(windows_dir);
        let mut shfi = SHFILEINFOW::default();
        // SAFETY: `wide` is NUL-terminated and outlives the call; `shfi` is a
        // valid, correctly-sized output buffer.
        let ok = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut shfi as *mut SHFILEINFOW),
                std::mem::size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_LARGEICON,
            )
        };
        let _ = icon_px; // SHGFI_LARGEICON is the SM_CXICON size; cache key kept for Phase 6 DPI::/re-extract.
        if ok != 0 && !shfi.hIcon.is_invalid() {
            self.folder.insert(icon_px, shfi.hIcon);
            return Some(shfi.hIcon);
        }
        None
    }

    /// Destroy every owned icon exactly once. Call after the tray icon is
    /// removed from the shell.
    pub fn destroy_all(&mut self) {
        for (_, h) in self.apps.drain() {
            // SAFETY: handle came from this cache and is owned solely by it.
            unsafe {
                let _ = DestroyIcon(h);
            }
        }
        for (_, h) in self.folder.drain() {
            // SAFETY: same as above.
            unsafe {
                let _ = DestroyIcon(h);
            }
        }
    }
}

fn extract_exe_icon(exe: &Path, icon_px: i32) -> Option<HICON> {
    let wide = wide_path(exe);
    let mut large = HICON::default();
    // SAFETY: path is NUL-terminated and borrowed for the call only;
    // `large` is a valid out-pointer for the large icon.
    let count = unsafe {
        ExtractIconExW(
            PCWSTR(wide.as_ptr()),
            0,
            Some(&mut large as *mut HICON),
            None,
            1,
        )
    };
    let _ = icon_px; // ExtractIconExW returns the largest available size; DrawIconEx scales. Exact-size extraction is a Phase 6 refinement.
    if count >= 1 && !large.is_invalid() {
        Some(large)
    } else {
        None
    }
}

fn extract_sh_get_file_info(path: &Path) -> Option<HICON> {
    let wide = wide_path(path);
    let mut shfi = SHFILEINFOW::default();
    // SAFETY: see folder_icon.
    let ok = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut shfi as *mut SHFILEINFOW),
            std::mem::size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    if ok != 0 && !shfi.hIcon.is_invalid() {
        Some(shfi.hIcon)
    } else {
        None
    }
}
