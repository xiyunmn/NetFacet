//! Shared NetFacet brand assets (user-selected `NetFacet.svg` / `NetFacet.ico`),
//! composite `AssetSource` combining GPUI Kit defaults + curated Lucide icons,
//! and native Windows tray/window `HICON` loaders.

use std::{
    borrow::Cow,
    sync::{Arc, OnceLock},
};

use gpui_kit::{
    AssetSource, Image, ImageFormat, Result, SharedString,
    assets::{Assets as KitDefaultAssets, IconName, icon_assets},
    component::Icon,
    prelude::*,
    px,
};

pub const BRAND_ICO_BYTES: &[u8] = include_bytes!("../assets/NetFacet.ico");
const TASKBAR_ICO: &[u8] = include_bytes!("../assets/NetFacet-taskbar.ico");
pub const BRAND_SVG_BYTES: &[u8] = include_bytes!("../assets/NetFacet.svg");
pub const BRAND_SMALL_SVG_BYTES: &[u8] = include_bytes!("../assets/NetFacet-small.svg");
pub const BRAND_PNG_BYTES: &[u8] = include_bytes!("../assets/NetFacet.png");

icon_assets!(
    ExtraLucideAssets,
    [
        Activity,
        ChartColumn,
        ChartLine,
        Clock,
        Columns2,
        Columns3,
        Database,
        Download,
        Gauge,
        Layers,
        List,
        ListFilter,
        Lock,
        Monitor,
        Minus,
        Pause,
        Pencil,
        Play,
        Plus,
        Power,
        RefreshCw,
        Rows2,
        Search,
        Server,
        Shield,
        ShieldCheck,
        SlidersHorizontal,
        Trash,
        TrendingUp,
        Upload,
        Wifi,
        X,
        Zap,
    ]
);

/// Composite GPUI `AssetSource` serving GPUI Kit's default component bundle,
/// our curated Lucide icons, and the embedded `NetFacet.svg` brand asset.
#[derive(Clone, Copy, Debug, Default)]
pub struct NetFacetAssets;

impl AssetSource for NetFacetAssets {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        if path.is_empty() {
            return Ok(None);
        }
        if path == "brand/netfacet.svg" {
            return Ok(Some(Cow::Borrowed(BRAND_SVG_BYTES)));
        }
        if path == "brand/netfacet-small.svg" {
            return Ok(Some(Cow::Borrowed(BRAND_SMALL_SVG_BYTES)));
        }
        if path == "brand/netfacet.png" {
            return Ok(Some(Cow::Borrowed(BRAND_PNG_BYTES)));
        }
        if let Ok(Some(bytes)) = ExtraLucideAssets.load(path) {
            return Ok(Some(bytes));
        }
        KitDefaultAssets.load(path)
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        let mut items = KitDefaultAssets.list(path)?;
        if let Ok(extra) = ExtraLucideAssets.list(path) {
            for item in extra {
                if !items.contains(&item) {
                    items.push(item);
                }
            }
        }
        for asset in [
            "brand/netfacet.svg",
            "brand/netfacet-small.svg",
            "brand/netfacet.png",
        ] {
            if asset.starts_with(path) {
                items.push(asset.into());
            }
        }
        Ok(items)
    }
}

/// Renders a crisp Lucide UI icon at an explicit pixel size and color.
pub fn ui_icon(name: IconName, size_px: f32, color: gpui_kit::Hsla) -> impl IntoElement {
    Icon::new(name).size(px(size_px)).text_color(color)
}

/// Extracts the PNG payload from `BRAND_ICO_BYTES` whose dimension best matches `preferred_px`
/// (preferring the smallest entry `>= preferred_px`, or the largest available entry).
pub fn extract_ico_png_slice(ico: &[u8], preferred_px: u32) -> Option<&[u8]> {
    if ico.len() < 6 {
        return None;
    }
    let reserved = u16::from_le_bytes([ico[0], ico[1]]);
    let img_type = u16::from_le_bytes([ico[2], ico[3]]);
    let count = u16::from_le_bytes([ico[4], ico[5]]) as usize;
    if reserved != 0 || img_type != 1 || count == 0 || ico.len() < 6 + count * 16 {
        return None;
    }

    let mut best_ge: Option<(u32, &[u8])> = None;
    let mut best_any: Option<(u32, &[u8])> = None;

    for i in 0..count {
        let off = 6 + i * 16;
        let w = if ico[off] == 0 {
            256
        } else {
            u32::from(ico[off])
        };
        let h = if ico[off + 1] == 0 {
            256
        } else {
            u32::from(ico[off + 1])
        };
        let dim = w.min(h);
        let size =
            u32::from_le_bytes([ico[off + 8], ico[off + 9], ico[off + 10], ico[off + 11]]) as usize;
        let data_off =
            u32::from_le_bytes([ico[off + 12], ico[off + 13], ico[off + 14], ico[off + 15]])
                as usize;
        let Some(slice) = ico.get(data_off..data_off.checked_add(size)?) else {
            continue;
        };
        // Only treat PNG-encoded entries as PNG slices for GPUI Image::from_bytes(Png).
        if slice.len() < 8 || &slice[0..8] != b"\x89PNG\r\n\x1a\n" {
            continue;
        }
        if dim >= preferred_px && best_ge.is_none_or(|(d, _)| dim < d) {
            best_ge = Some((dim, slice));
        }
        if best_any.is_none_or(|(d, _)| dim > d) {
            best_any = Some((dim, slice));
        }
    }

    best_ge.or(best_any).map(|(_, s)| s)
}

/// Select a native-size title-bar frame, including fractional Windows DPI steps.
pub fn brand_icon_small(device_px: u32) -> Arc<Image> {
    static FRAMES: [OnceLock<Arc<Image>>; 9] = [const { OnceLock::new() }; 9];
    let sizes = [24, 30, 36, 44, 48, 60, 72, 96, 128];
    let index = sizes.partition_point(|&n| n < device_px).min(sizes.len() - 1);
    Arc::clone(FRAMES[index].get_or_init(|| {
        let frame = extract_ico_png_slice(TASKBAR_ICO, sizes[index]).expect("embedded title icon");
        Arc::new(Image::from_bytes(ImageFormat::Png, frame.to_vec()))
    }))
}

/// Cached original full-color PNG for the About page.
pub fn brand_icon_large() -> Option<Arc<Image>> {
    static LARGE: OnceLock<Option<Arc<Image>>> = OnceLock::new();
    LARGE
        .get_or_init(|| {
            Some(Arc::new(Image::from_bytes(
                ImageFormat::Png,
                BRAND_PNG_BYTES.to_vec(),
            )))
        })
        .clone()
}

/// Loads a native Win32 `HICON` from the taskbar artwork at `desired_px`
/// (supports 16/20/24/32/48/64/96/128/256px crisp multi-DPI scaling).
#[cfg(windows)]
pub fn create_brand_hicon(
    desired_px: i32,
) -> Option<windows::Win32::UI::WindowsAndMessaging::HICON> {
    use windows::Win32::UI::WindowsAndMessaging::{CreateIconFromResourceEx, LR_DEFAULTCOLOR};

    let target = desired_px.max(16) as u32;
    let png = extract_ico_png_slice(TASKBAR_ICO, target)?;
    let icon = unsafe {
        CreateIconFromResourceEx(
            png,
            true,
            0x0003_0000,
            desired_px.max(16),
            desired_px.max(16),
            LR_DEFAULTCOLOR,
        )
    }
    .ok()?;
    if icon.is_invalid() { None } else { Some(icon) }
}

/// Loads the DPI-appropriate small system tray icon (16px at 100%, 20px at 125%, 24px at 150%)
/// returning `(HICON, owned)` so the caller knows whether to call `DestroyIcon`.
#[cfg(windows)]
pub fn load_tray_hicon() -> (windows::Win32::UI::WindowsAndMessaging::HICON, bool) {
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, IDI_APPLICATION, LoadIconW, SM_CXSMICON,
    };

    let sm_cx = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
    if let Some(icon) = create_brand_hicon(sm_cx) {
        return (icon, true);
    }
    let fallback = unsafe { LoadIconW(None, IDI_APPLICATION).unwrap_or_default() };
    (fallback, false)
}

/// Applies the embedded NetFacet brand icon to a top-level Win32 window (`WM_SETICON`)
/// so both taskbar and Alt-Tab always display the NetFacet icon even during debug runs.
#[cfg(windows)]
pub fn apply_window_brand_icon(hwnd_raw: isize) {
    use windows::Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::{
            GetSystemMetrics, ICON_BIG, ICON_SMALL, SM_CXICON, SM_CXSMICON, SendMessageW,
            WM_SETICON,
        },
    };

    if hwnd_raw == 0 {
        return;
    }
    static SMALL_ICON: OnceLock<isize> = OnceLock::new();
    static BIG_ICON: OnceLock<isize> = OnceLock::new();

    let small_raw = *SMALL_ICON.get_or_init(|| {
        let sm = unsafe { GetSystemMetrics(SM_CXSMICON) }.max(16);
        create_brand_hicon(sm).map_or(0, |h| h.0 as isize)
    });
    let big_raw = *BIG_ICON.get_or_init(|| {
        let lg = unsafe { GetSystemMetrics(SM_CXICON) }.max(32);
        create_brand_hicon(lg).map_or(0, |h| h.0 as isize)
    });

    let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
    unsafe {
        if small_raw != 0 {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small_raw)),
            );
        }
        if big_raw != 0 {
            let _ = SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(big_raw)),
            );
        }
    }
}

#[cfg(not(windows))]
pub fn apply_window_brand_icon(_hwnd_raw: isize) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_brand_ico_provides_valid_png_entries_for_small_and_large() {
        for n in [24, 30, 36, 44, 48, 60, 72, 96, 128] {
            let frame = extract_ico_png_slice(TASKBAR_ICO, n).unwrap();
            assert_eq!(u32::from_be_bytes(frame[16..20].try_into().unwrap()), n);
            assert_eq!(u32::from_be_bytes(frame[20..24].try_into().unwrap()), n);
        }
        assert!(brand_icon_large().is_some());
        let p16 = extract_ico_png_slice(BRAND_ICO_BYTES, 16).expect("16px entry");
        assert_eq!(&p16[0..8], b"\x89PNG\r\n\x1a\n");
    }

    #[test]
    fn netfacet_assets_loads_brand_svg_and_curated_lucide_icons() {
        let assets = NetFacetAssets;
        let svg = assets
            .load("brand/netfacet.svg")
            .unwrap()
            .expect("brand svg");
        assert!(std::str::from_utf8(&svg).unwrap().contains("<svg"));
        for icon in [
            IconName::LayoutDashboard,
            IconName::Layers,
            IconName::ChartLine,
            IconName::Globe,
            IconName::Shield,
            IconName::Monitor,
            IconName::Bell,
            IconName::Settings,
            IconName::Info,
            IconName::Calendar,
            IconName::Columns3,
            IconName::Search,
            IconName::Minus,
            IconName::Plus,
        ] {
            let path = icon.path();
            assert!(
                assets.load(&path).ok().flatten().is_some(),
                "missing bundled icon {path}"
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_brand_hicon_loads_for_tray_and_window() {
        use windows::Win32::UI::WindowsAndMessaging::DestroyIcon;
        let (hicon, owned) = load_tray_hicon();
        assert!(!hicon.is_invalid());
        assert!(owned, "tray icon should load from embedded NetFacet.ico");
        unsafe {
            let _ = DestroyIcon(hicon);
        }
    }
}
