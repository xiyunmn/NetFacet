//! Native Windows executable icon extraction (`SHGetFileInfoW` + `GetDIBits`) with a strictly
//! bounded true-LRU in-memory cache (`MAX_ICON_CACHE_ENTRIES = 256`) and asynchronous,
//! bounded in-flight background extraction (zero synchronous Shell/disk I/O during render).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::Arc,
};

use gpui_kit::{Image, ImageFormat};

pub const MAX_ICON_CACHE_ENTRIES: usize = 256;
pub const MAX_ICON_IN_FLIGHT: usize = 4;
pub const MAX_ICON_PENDING_QUEUE: usize = 64;

pub type IconExtractor = Arc<dyn Fn(&Path) -> Option<Arc<Image>> + Send + Sync>;

#[derive(Clone)]
struct LruEntry {
    value: Option<Arc<Image>>,
    last_used: u64,
}

#[derive(Clone)]
pub enum IconLookup {
    /// Entry is present in cache (either a decoded icon or a cached negative lookup).
    Hit(Option<Arc<Image>>),
    /// Entry was not in cache and has just been queued for background extraction.
    Enqueued,
    /// Entry is already queued or currently extracting in the background.
    Pending,
    /// Empty path; nothing to load.
    Empty,
}

/// Strictly bounded true-LRU cache + deduplicated bounded async work queue for executable icons.
///
/// Render paths MUST ONLY call `lookup_for_render` (pure in-memory lookup + enqueue, zero Shell
/// or filesystem I/O). Background tasks consume `take_next_loads()` and publish results via
/// `finish_load()`.
pub struct ExeIconCache {
    max_entries: usize,
    max_in_flight: usize,
    max_pending: usize,
    access_tick: u64,
    entries: HashMap<String, LruEntry>,
    in_flight: HashSet<String>,
    pending_set: HashSet<String>,
    pending_queue: VecDeque<(String, PathBuf)>,
    extractor: IconExtractor,
}

impl Default for ExeIconCache {
    fn default() -> Self {
        Self::with_capacity(MAX_ICON_CACHE_ENTRIES)
    }
}

impl ExeIconCache {
    pub fn with_capacity(max_entries: usize) -> Self {
        Self::with_config(
            max_entries,
            MAX_ICON_IN_FLIGHT,
            MAX_ICON_PENDING_QUEUE,
            Arc::new(load_exe_icon_image),
        )
    }

    pub fn with_config(
        max_entries: usize,
        max_in_flight: usize,
        max_pending: usize,
        extractor: IconExtractor,
    ) -> Self {
        let cap = max_entries.max(1);
        Self {
            max_entries: cap,
            max_in_flight: max_in_flight.max(1),
            max_pending: max_pending.max(1),
            access_tick: 0,
            entries: HashMap::with_capacity(cap.min(64)),
            in_flight: HashSet::new(),
            pending_set: HashSet::new(),
            pending_queue: VecDeque::new(),
            extractor,
        }
    }

    pub fn set_extractor(&mut self, extractor: IconExtractor) {
        self.extractor = extractor;
    }

    pub fn extractor(&self) -> IconExtractor {
        Arc::clone(&self.extractor)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn in_flight_count(&self) -> usize {
        self.in_flight.len()
    }

    pub fn pending_count(&self) -> usize {
        self.pending_queue.len()
    }

    pub fn has_pending_work(&self) -> bool {
        !self.pending_queue.is_empty() && self.in_flight.len() < self.max_in_flight
    }

    /// Pure read-only cache inspection (does not mutate LRU recency or enqueue work).
    pub fn get_cached(&self, exe_path: &str) -> Option<Option<Arc<Image>>> {
        let key = normalize_cache_key(exe_path);
        self.entries.get(&key).map(|e| e.value.clone())
    }

    /// Render-thread entry point: strictly in-memory LRU hit/touch or bounded async enqueue.
    /// NEVER performs Shell32 or filesystem I/O synchronously.
    pub fn lookup_for_render(&mut self, exe_path: &str) -> IconLookup {
        let key = normalize_cache_key(exe_path);
        if key.is_empty() {
            return IconLookup::Empty;
        }
        if let Some(entry) = self.entries.get_mut(&key) {
            self.access_tick = self.access_tick.saturating_add(1);
            entry.last_used = self.access_tick;
            return IconLookup::Hit(entry.value.clone());
        }
        if self.in_flight.contains(&key) || self.pending_set.contains(&key) {
            return IconLookup::Pending;
        }
        // Keep queue strictly bounded during rapid scrolling by dropping the stalest unstarted item.
        while self.pending_queue.len() >= self.max_pending {
            if let Some((dropped_key, _)) = self.pending_queue.pop_front() {
                self.pending_set.remove(&dropped_key);
            } else {
                break;
            }
        }
        self.pending_set.insert(key.clone());
        self.pending_queue
            .push_back((key, PathBuf::from(exe_path.trim())));
        IconLookup::Enqueued
    }

    /// Drains up to `max_in_flight - in_flight.len()` queued paths to spawn on background workers.
    pub fn take_next_loads(&mut self) -> Vec<(String, PathBuf)> {
        let mut batch = Vec::new();
        while self.in_flight.len() < self.max_in_flight {
            let Some((key, path)) = self.pending_queue.pop_front() else {
                break;
            };
            self.pending_set.remove(&key);
            if self.entries.contains_key(&key) || self.in_flight.contains(&key) {
                continue;
            }
            self.in_flight.insert(key.clone());
            batch.push((key, path));
        }
        batch
    }

    /// Records the result of a completed background extraction and updates LRU state.
    pub fn finish_load(&mut self, key: &str, image: Option<Arc<Image>>) {
        self.in_flight.remove(key);
        if !key.is_empty() {
            self.insert_key(key.to_string(), image);
        }
    }

    pub fn insert_for_test(&mut self, exe_path: &str, img: Option<Arc<Image>>) {
        let key = normalize_cache_key(exe_path);
        if !key.is_empty() {
            self.insert_key(key, img);
        }
    }

    fn insert_key(&mut self, key: String, val: Option<Arc<Image>>) {
        self.access_tick = self.access_tick.saturating_add(1);
        let tick = self.access_tick;
        if let Some(entry) = self.entries.get_mut(&key) {
            entry.value = val;
            entry.last_used = tick;
            return;
        }
        while self.entries.len() >= self.max_entries {
            if let Some(lru_key) = self
                .entries
                .iter()
                .min_by_key(|(_, e)| e.last_used)
                .map(|(k, _)| k.clone())
            {
                self.entries.remove(&lru_key);
            } else {
                break;
            }
        }
        self.entries.insert(
            key,
            LruEntry {
                value: val,
                last_used: tick,
            },
        );
    }
}

/// Strips Windows verbatim/NT device prefixes (`\\?\`, `\\?\UNC\`, `\??\`) returned by
/// `GetFinalPathNameByHandleW` / kernel queries so Win32 Shell APIs (`SHGetFileInfoW`)
/// and cache keys treat verbatim and standard paths uniformly.
pub fn strip_win32_verbatim_prefix(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(r"\\?\UNC\"))
    {
        return format!(r"\\{}", &trimmed[8..]);
    }
    if let Some(rest) = trimmed.strip_prefix(r"\\?\") {
        return rest.to_string();
    }
    if let Some(rest) = trimmed.strip_prefix(r"\??\") {
        return rest.to_string();
    }
    trimmed.to_string()
}

pub fn normalize_cache_key(path: &str) -> String {
    strip_win32_verbatim_prefix(path).to_ascii_lowercase()
}

pub fn load_exe_icon_image(path: &Path) -> Option<Arc<Image>> {
    let (w, h, rgba) = extract_exe_icon_rgba(path)?;
    let png = encode_rgba_png(w, h, &rgba);
    Some(Arc::new(Image::from_bytes(ImageFormat::Png, png)))
}

/// Encodes a top-down RGBA8 pixel buffer into a standards-compliant uncompressed PNG.
/// Avoids pulling in external PNG/zlib crates while keeping 32x32 icons tiny (~4 KiB) and instant.
pub fn encode_rgba_png(width: u32, height: u32, rgba: &[u8]) -> Vec<u8> {
    let expected = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(4);
    assert_eq!(rgba.len(), expected, "RGBA buffer length mismatch");

    let row_bytes = (width as usize) * 4;
    let raw_len = (row_bytes + 1) * (height as usize);
    let mut raw = Vec::with_capacity(raw_len);
    for y in 0..height as usize {
        raw.push(0u8); // filter type 0 (None)
        let start = y * row_bytes;
        raw.extend_from_slice(&rgba[start..start + row_bytes]);
    }

    // Zlib stream using uncompressed DEFLATE stored blocks (max 65535 bytes per block).
    let mut zlib = Vec::with_capacity(raw.len() + 32);
    zlib.push(0x78); // CMF: DEFLATE, 32K window
    zlib.push(0x01); // FLG: no dict, FCHECK valid (0x7801 % 31 == 0)
    let mut offset = 0usize;
    while offset < raw.len() {
        let take = (raw.len() - offset).min(65535);
        let is_final = offset + take >= raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len = take as u16;
        let nlen = !len;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&nlen.to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + take]);
        offset += take;
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = Vec::with_capacity(zlib.len() + 64);
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]); // PNG signature

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&height.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 6; // color type: RGBA
    ihdr[10] = 0; // compression
    ihdr[11] = 0; // filter
    ihdr[12] = 0; // interlace
    write_png_chunk(&mut out, b"IHDR", &ihdr);
    write_png_chunk(&mut out, b"IDAT", &zlib);
    write_png_chunk(&mut out, b"IEND", &[]);
    out
}

fn write_png_chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = 0xFFFF_FFFFu32;
    crc = crc32_update(crc, kind);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65521;
    let mut s1 = 1u32;
    let mut s2 = 0u32;
    for &b in bytes {
        s1 = (s1 + u32::from(b)) % MOD;
        s2 = (s2 + s1) % MOD;
    }
    (s2 << 16) | s1
}

#[cfg(not(windows))]
pub fn extract_exe_icon_rgba(_path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    None
}

#[cfg(windows)]
pub fn extract_exe_icon_rgba(path: &Path) -> Option<(u32, u32, Vec<u8>)> {
    use std::mem::size_of;
    use windows::{
        Win32::{
            Graphics::Gdi::*,
            Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES,
            UI::{Shell::*, WindowsAndMessaging::*},
        },
        core::PCWSTR,
    };

    let shell_path_str = strip_win32_verbatim_prefix(&path.to_string_lossy());
    if shell_path_str.is_empty() {
        return None;
    }
    let shell_path = Path::new(&shell_path_str);
    if !path.is_file() && !shell_path.is_file() {
        return None;
    }

    struct IconGuard(HICON);
    impl Drop for IconGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DestroyIcon(self.0);
                }
            }
        }
    }

    struct BitmapGuard(HBITMAP);
    impl Drop for BitmapGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = DeleteObject(HGDIOBJ(self.0.0));
                }
            }
        }
    }

    struct ScreenDcGuard(HDC);
    impl Drop for ScreenDcGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = ReleaseDC(None, self.0);
                }
            }
        }
    }

    let wide: Vec<u16> = shell_path_str.encode_utf16().chain(Some(0)).collect();

    let mut shfi = SHFILEINFOW::default();
    let res = unsafe {
        SHGetFileInfoW(
            PCWSTR(wide.as_ptr()),
            FILE_FLAGS_AND_ATTRIBUTES(0),
            Some(&mut shfi),
            size_of::<SHFILEINFOW>() as u32,
            SHGFI_ICON | SHGFI_LARGEICON,
        )
    };
    let hicon = if res != 0 && !shfi.hIcon.is_invalid() {
        shfi.hIcon
    } else {
        // Fallback for non-COM background worker threads or restricted Shell paths.
        let mut large = HICON::default();
        let extracted =
            unsafe { ExtractIconExW(PCWSTR(wide.as_ptr()), 0, Some(&mut large), None, 1) };
        if extracted > 0 && !large.is_invalid() {
            large
        } else {
            return None;
        }
    };
    let _icon = IconGuard(hicon);

    let mut info = ICONINFO::default();
    if unsafe { GetIconInfo(hicon, &mut info) }.is_err() {
        return None;
    }
    let color_bmp = BitmapGuard(info.hbmColor);
    let mask_bmp = BitmapGuard(info.hbmMask);

    if color_bmp.0.is_invalid() {
        return None;
    }

    let mut bm = BITMAP::default();
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(color_bmp.0.0),
            size_of::<BITMAP>() as i32,
            Some((&mut bm as *mut BITMAP).cast()),
        )
    };
    if got == 0 || bm.bmWidth <= 0 || bm.bmHeight <= 0 || bm.bmWidth > 256 || bm.bmHeight > 256 {
        return None;
    }
    let w = bm.bmWidth as u32;
    let h = bm.bmHeight as u32;

    let hdc = ScreenDcGuard(unsafe { GetDC(None) });
    if hdc.0.is_invalid() {
        return None;
    }

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32), // top-down DIB
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };

    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    let lines = unsafe {
        GetDIBits(
            hdc.0,
            color_bmp.0,
            0,
            h,
            Some(bgra.as_mut_ptr().cast()),
            &mut bmi,
            DIB_RGB_COLORS,
        )
    };
    if lines == 0 {
        return None;
    }

    let has_alpha = bgra.chunks_exact(4).any(|px| px[3] != 0);
    let mut rgba = Vec::with_capacity(bgra.len());
    if has_alpha {
        for px in bgra.chunks_exact(4) {
            rgba.push(px[2]); // R
            rgba.push(px[1]); // G
            rgba.push(px[0]); // B
            rgba.push(px[3]); // A
        }
    } else if !mask_bmp.0.is_invalid() {
        let mut mask_bgra = vec![0u8; (w as usize) * (h as usize) * 4];
        let mask_lines = unsafe {
            GetDIBits(
                hdc.0,
                mask_bmp.0,
                0,
                h,
                Some(mask_bgra.as_mut_ptr().cast()),
                &mut bmi,
                DIB_RGB_COLORS,
            )
        };
        for (px, mpx) in bgra.chunks_exact(4).zip(mask_bgra.chunks_exact(4)) {
            let alpha = if mask_lines > 0 && mpx[0] > 127 {
                0u8
            } else {
                255u8
            };
            rgba.push(px[2]);
            rgba.push(px[1]);
            rgba.push(px[0]);
            rgba.push(alpha);
        }
    } else {
        for px in bgra.chunks_exact(4) {
            rgba.push(px[2]);
            rgba.push(px[1]);
            rgba.push(px[0]);
            rgba.push(255);
        }
    }

    Some((w, h, rgba))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn unicode_paths_never_slice_through_a_character_boundary() {
        for path in [
            r"C:\应用程序\工具.exe",
            r"E:\a中文\程序.exe",
            r"\\?\E:\中文目录\应用.exe",
            r"\\?\unc\服务器\共享\应用.exe",
            r"\??\D:\软件\工具.exe",
            "工具🛠️.exe",
            "中",
        ] {
            let ordinary = path
                .strip_prefix(r"\\?\")
                .or_else(|| path.strip_prefix(r"\??\"))
                .unwrap_or(path);
            let expected = if let Some(rest) = ordinary.strip_prefix("unc\\") {
                format!(r"\\{rest}")
            } else {
                ordinary.to_string()
            };
            assert_eq!(strip_win32_verbatim_prefix(path), expected);
            let mut cache = ExeIconCache::with_capacity(8);
            assert!(matches!(
                cache.lookup_for_render(path),
                IconLookup::Enqueued
            ));
        }
    }

    #[test]
    fn true_lru_retains_hot_visible_working_set_across_over_256_paths() {
        let mut cache = ExeIconCache::with_capacity(MAX_ICON_CACHE_ENTRIES);
        // Load 20 hot visible rows first
        for i in 0..20 {
            cache.insert_for_test(&format!(r"C:\Apps\hot_{i}.exe"), None);
        }
        // Stream 300 cold rows while repeatedly touching the 20 hot visible rows
        for c in 0..300 {
            for i in 0..20 {
                assert!(matches!(
                    cache.lookup_for_render(&format!(r"C:\Apps\hot_{i}.exe")),
                    IconLookup::Hit(_)
                ));
            }
            cache.insert_for_test(&format!(r"C:\Apps\cold_{c}.exe"), None);
        }
        assert_eq!(cache.len(), MAX_ICON_CACHE_ENTRIES);
        for i in 0..20 {
            assert!(
                cache.get_cached(&format!(r"C:\Apps\hot_{i}.exe")).is_some(),
                "hot visible entry hot_{i}.exe must NOT be evicted by cold path churn"
            );
        }
    }

    #[test]
    fn render_lookup_performs_zero_sync_io_and_dedups_bounded_inflight() {
        let extractor_calls = Arc::new(AtomicUsize::new(0));
        let calls_bg = Arc::clone(&extractor_calls);
        let mut cache = ExeIconCache::with_config(
            8,
            2,
            4,
            Arc::new(move |_| {
                calls_bg.fetch_add(1, Ordering::SeqCst);
                None
            }),
        );

        // Lookup same path multiple times on render thread -> 0 extractor calls, deduplicated!
        assert!(matches!(
            cache.lookup_for_render(r"C:\Apps\Alpha.exe"),
            IconLookup::Enqueued
        ));
        assert!(matches!(
            cache.lookup_for_render(r"c:\apps\alpha.exe"),
            IconLookup::Pending
        ));
        assert_eq!(cache.pending_count(), 1);
        assert_eq!(extractor_calls.load(Ordering::SeqCst), 0);

        // Enqueue 5 more distinct paths (queue cap=4 -> keeps newest 4, never unbounded)
        for i in 0..5 {
            let _ = cache.lookup_for_render(&format!(r"C:\Apps\app_{i}.exe"));
        }
        assert_eq!(cache.pending_count(), 4);
        assert_eq!(extractor_calls.load(Ordering::SeqCst), 0);

        // Bounded in-flight = 2
        let batch1 = cache.take_next_loads();
        assert_eq!(batch1.len(), 2);
        assert_eq!(cache.in_flight_count(), 2);
        // Taking again while 2 are in flight returns empty
        assert!(cache.take_next_loads().is_empty());
        // Looking up an in-flight path returns Pending without re-queuing
        assert!(matches!(
            cache.lookup_for_render(&batch1[0].1.to_string_lossy()),
            IconLookup::Pending
        ));
        assert_eq!(cache.pending_count(), 2);

        // Complete first load -> enters cache and frees 1 slot
        cache.finish_load(&batch1[0].0, None);
        assert_eq!(cache.in_flight_count(), 1);
        assert!(matches!(
            cache.lookup_for_render(&batch1[0].1.to_string_lossy()),
            IconLookup::Hit(None)
        ));
        assert_eq!(cache.take_next_loads().len(), 1);
    }

    #[test]
    fn png_encoder_produces_valid_png_signature_and_chunks() {
        let rgba = vec![
            255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 128,
        ];
        let png = encode_rgba_png(2, 2, &rgba);
        assert_eq!(&png[0..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        assert!(png.windows(4).any(|w| w == b"IEND"));
    }

    #[test]
    fn strip_win32_verbatim_prefix_handles_drive_unc_and_nt_paths() {
        assert_eq!(
            strip_win32_verbatim_prefix(r"\\?\C:\Windows\System32\notepad.exe"),
            r"C:\Windows\System32\notepad.exe"
        );
        assert_eq!(
            strip_win32_verbatim_prefix(r"\\?\UNC\fileserver\share\app.exe"),
            r"\\fileserver\share\app.exe"
        );
        assert_eq!(
            strip_win32_verbatim_prefix(r"\??\C:\Program Files\App\app.exe"),
            r"C:\Program Files\App\app.exe"
        );
        assert_eq!(
            normalize_cache_key(r"\\?\C:\Apps\Demo.exe"),
            normalize_cache_key(r"c:\apps\demo.exe")
        );
    }

    #[test]
    #[cfg(windows)]
    fn extracts_real_windows_system_exe_icon_safely() {
        let notepad = Path::new(r"C:\Windows\System32\notepad.exe");
        if notepad.is_file() {
            let extracted = extract_exe_icon_rgba(notepad).expect("notepad.exe icon");
            assert!(extracted.0 >= 16 && extracted.1 >= 16);
            assert_eq!(extracted.2.len(), (extracted.0 * extracted.1 * 4) as usize);

            // Real service final_path carries `\\?\` verbatim prefix — must extract identically.
            let verbatim = Path::new(r"\\?\C:\Windows\System32\notepad.exe");
            let extracted_v =
                extract_exe_icon_rgba(verbatim).expect(r"\\?\ verbatim path notepad.exe icon");
            assert_eq!(extracted_v.0, extracted.0);
            assert_eq!(extracted_v.1, extracted.1);
            assert!(
                extracted_v.2.chunks_exact(4).any(|px| px[3] > 0),
                "extracted icon must contain visible pixels"
            );
        }
        assert!(extract_exe_icon_rgba(Path::new(r"C:\NonExistent\FakeNetFacet.exe")).is_none());
    }
}
