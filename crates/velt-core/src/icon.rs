use std::collections::{HashMap, VecDeque};
use std::ffi::c_void;
use std::sync::{Arc, OnceLock};

use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits, GetObjectW, HBITMAP, HDC, HGDIOBJ,
};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_NORMAL;
use windows::Win32::UI::Shell::{
    ExtractIconExW, SHFILEINFOW, SHGFI_ICON, SHGFI_SMALLICON, SHGFI_USEFILEATTRIBUTES,
    SHGetFileInfoW,
};
use windows::Win32::UI::WindowsAndMessaging::{DestroyIcon, GetIconInfo, HICON, ICONINFO};
use windows::core::{PCWSTR, w};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IconPixels {
    pub width: u32,
    pub height: u32,
    /// 32-bit RGBA pixels (R, G, B, A), top-down, length = width * height * 4.
    pub rgba: Vec<u8>,
}

#[derive(Default)]
pub struct IconCache {
    entries: HashMap<String, Option<Arc<IconPixels>>>,
    order: VecDeque<String>,
}

const ICON_CACHE_LIMIT: usize = 512;

impl IconCache {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn get_or_extract(&mut self, exe_path: &str) -> Option<Arc<IconPixels>> {
        if exe_path.is_empty() {
            return None;
        }
        let key = exe_path.to_ascii_lowercase();
        if let Some(cached) = self.entries.get(&key) {
            return cached.clone();
        }
        let extracted = extract_exe_icon(exe_path).map(Arc::new);
        self.insert_entry(key, extracted.clone());
        extracted
    }

    pub fn get_cached(&self, exe_path: &str) -> Option<Option<Arc<IconPixels>>> {
        if exe_path.is_empty() {
            return Some(None);
        }
        self.entries.get(&exe_path.to_ascii_lowercase()).cloned()
    }

    pub fn get_cached_key(&self, lowercase_path: &str) -> Option<Option<Arc<IconPixels>>> {
        self.entries.get(lowercase_path).cloned()
    }

    pub fn insert(&mut self, exe_path: &str, pixels: Option<IconPixels>) {
        if exe_path.is_empty() {
            return;
        }
        self.insert_entry(exe_path.to_ascii_lowercase(), pixels.map(Arc::new));
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.order.clear();
        self.order.shrink_to_fit();
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn insert_entry(&mut self, key: String, pixels: Option<Arc<IconPixels>>) {
        if !self.entries.contains_key(&key) {
            if self.entries.len() == ICON_CACHE_LIMIT
                && let Some(oldest) = self.order.pop_front()
            {
                self.entries.remove(&oldest);
            }
            self.order.push_back(key.clone());
        }
        self.entries.insert(key, pixels);
    }
}

struct OwnedIcon(HICON);
impl Drop for OwnedIcon {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: self.0 is a valid HICON owned by this wrapper.
            unsafe {
                let _ = DestroyIcon(self.0);
            }
        }
    }
}

struct OwnedBitmap(HBITMAP);
impl Drop for OwnedBitmap {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: self.0 is a valid GDI bitmap owned by this wrapper.
            unsafe {
                let _ = DeleteObject(HGDIOBJ(self.0.0));
            }
        }
    }
}

struct OwnedDc(HDC);
impl Drop for OwnedDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: self.0 is a memory DC created by CreateCompatibleDC.
            unsafe {
                let _ = DeleteDC(self.0);
            }
        }
    }
}

fn extract_default_exe_hicon() -> Option<OwnedIcon> {
    let mut shfi = SHFILEINFOW::default();
    // SAFETY: "a.exe" is a static NUL-terminated wide string; shfi is writable with exact struct size.
    let ok = unsafe {
        SHGetFileInfoW(
            w!("a.exe"),
            FILE_ATTRIBUTE_NORMAL,
            Some(&mut shfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_SMALLICON | SHGFI_USEFILEATTRIBUTES,
        )
    };
    (ok != 0 && !shfi.hIcon.is_invalid()).then_some(OwnedIcon(shfi.hIcon))
}

fn default_exe_icon() -> Option<IconPixels> {
    static DEFAULT_EXE_ICON: OnceLock<Option<IconPixels>> = OnceLock::new();
    DEFAULT_EXE_ICON
        .get_or_init(|| {
            let hicon = extract_default_exe_hicon()?;
            hicon_to_pixels(hicon.0)
        })
        .clone()
}

pub fn extract_exe_icon(exe_path: &str) -> Option<IconPixels> {
    if exe_path.is_empty() {
        return None;
    }
    let wide = crate::to_wide_null(exe_path);
    let mut small = HICON::default();
    // SAFETY: wide is NUL-terminated; small receives 1 small icon handle if available.
    let count = unsafe { ExtractIconExW(PCWSTR(wide.as_ptr()), 0, None, Some(&mut small), 1) };
    let hicon = if count > 0 && !small.is_invalid() {
        OwnedIcon(small)
    } else {
        let mut shfi = SHFILEINFOW::default();
        // SAFETY: wide is NUL-terminated; shfi is writable with exact struct size.
        let ok = unsafe {
            SHGetFileInfoW(
                PCWSTR(wide.as_ptr()),
                windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES(0),
                Some(&mut shfi),
                size_of::<SHFILEINFOW>() as u32,
                SHGFI_ICON | SHGFI_SMALLICON,
            )
        };
        if ok != 0 && !shfi.hIcon.is_invalid() {
            OwnedIcon(shfi.hIcon)
        } else if std::path::Path::new(exe_path).is_file() {
            return default_exe_icon();
        } else {
            return None;
        }
    };

    hicon_to_pixels(hicon.0)
}

fn hicon_to_pixels(hicon: HICON) -> Option<IconPixels> {
    let mut info = ICONINFO::default();
    // SAFETY: hicon is a valid icon handle; info is writable.
    if unsafe { GetIconInfo(hicon, &mut info) }.is_err() {
        return None;
    }
    let color = OwnedBitmap(info.hbmColor);
    let mask = OwnedBitmap(info.hbmMask);

    let target_bm = if !color.0.is_invalid() {
        color.0
    } else {
        mask.0
    };
    if target_bm.is_invalid() {
        return None;
    }

    let mut bm = BITMAP::default();
    // SAFETY: target_bm is a valid HBITMAP; bm is writable.
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(target_bm.0),
            size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast::<c_void>()),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 {
        return None;
    }
    let width = bm.bmWidth as u32;
    let height = if color.0.is_invalid() {
        (bm.bmHeight / 2).max(1) as u32
    } else {
        bm.bmHeight as u32
    };

    // SAFETY: CreateCompatibleDC(None) creates a screen-compatible memory DC.
    let dc = OwnedDc(unsafe { CreateCompatibleDC(None) });
    if dc.0.is_invalid() {
        return None;
    }

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width as i32,
            biHeight: -(height as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let byte_len = width.checked_mul(height)?.checked_mul(4)? as usize;
    let mut pixels = vec![0u8; byte_len];
    // SAFETY: dc.0 and target_bm are valid; pixels has exact size width*height*4.
    let scanlines = unsafe {
        GetDIBits(
            dc.0,
            target_bm,
            0,
            height,
            Some(pixels.as_mut_ptr().cast::<c_void>()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if scanlines == 0 {
        return None;
    }

    convert_bgra_to_rgba(&mut pixels);
    Some(IconPixels {
        width,
        height,
        rgba: pixels,
    })
}

pub(crate) fn convert_bgra_to_rgba(pixels: &mut [u8]) {
    let mut all_alpha_zero = true;
    for px in pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
        if px[3] != 0 {
            all_alpha_zero = false;
        }
    }
    if all_alpha_zero {
        for px in pixels.as_chunks_mut::<4>().0 {
            if px[0] != 0 || px[1] != 0 || px[2] != 0 {
                px[3] = 255;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn icon_cache_evicts_oldest_and_allows_reloading() {
        let mut cache = IconCache::new();
        for idx in 0..ICON_CACHE_LIMIT {
            cache.insert(&format!("C:\\App\\{idx}.exe"), None);
        }
        cache.insert(
            "C:\\APP\\1.EXE",
            Some(IconPixels {
                width: 1,
                height: 1,
                rgba: vec![1, 2, 3, 255],
            }),
        );
        cache.insert("C:\\App\\new.exe", None);
        assert_eq!(cache.entries.len(), ICON_CACHE_LIMIT);
        assert_eq!(cache.order.len(), ICON_CACHE_LIMIT);
        assert!(cache.get_cached("C:\\App\\0.exe").is_none());
        assert!(cache.get_cached("C:\\App\\1.exe").flatten().is_some());
        cache.insert("C:\\App\\0.exe", None);
        assert_eq!(cache.get_cached("C:\\App\\0.exe"), Some(None));
        assert!(cache.get_cached("C:\\App\\1.exe").is_none());
    }

    #[test]
    fn bgra_to_rgba_swaps_red_and_blue_and_fixes_opaque_alpha() {
        let mut raw = vec![10, 20, 30, 0, 0, 0, 0, 0];
        convert_bgra_to_rgba(&mut raw);
        assert_eq!(raw, vec![30, 20, 10, 255, 0, 0, 0, 0]);

        let mut with_alpha = vec![10, 20, 30, 128];
        convert_bgra_to_rgba(&mut with_alpha);
        assert_eq!(with_alpha, vec![30, 20, 10, 128]);
    }

    #[test]
    fn icon_cache_caches_missing_and_existing_paths() {
        let mut cache = IconCache::new();
        assert!(cache.get_or_extract("").is_none());
        assert!(
            cache
                .get_or_extract("C:\\Definitely\\Missing\\velt_nope.exe")
                .is_none()
        );
        if let Ok(exe) = std::env::current_exe() {
            let path = exe.to_string_lossy().into_owned();
            let first = cache.get_or_extract(&path);
            let second = cache.get_or_extract(&path.to_uppercase());
            assert_eq!(first.is_some(), second.is_some());
            let icon = first.expect(
                "existing executable without embedded icon should fall back to default exe icon",
            );
            assert!(icon.width > 0 && icon.height > 0);
            assert_eq!(icon.rgba.len(), (icon.width * icon.height * 4) as usize);
        }
    }
}
