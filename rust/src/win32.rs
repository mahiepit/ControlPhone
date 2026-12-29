use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, BOOL, ERROR_ALREADY_EXISTS, HANDLE, HWND, LPARAM, TRUE};
use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW, SetClipboardData,
};
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::Threading::WaitForSingleObject;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, SetForegroundWindow, ShowWindow, SW_RESTORE,
};

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        lp_mutex_attributes: *const std::ffi::c_void,
        b_initial_owner: BOOL,
        lp_name: *const u16,
    ) -> HANDLE;
}

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;

pub fn to_wide(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

pub fn base_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
}

/// Tìm tệp đi kèm app: ưu tiên cạnh ControlPhone.exe (bản đóng gói), sau đó tìm ngược lên thư mục gốc kho mã (khi chạy `cargo run`/`cargo test`).
pub fn find_asset(candidates: &[&str]) -> Option<PathBuf> {
    let base = base_dir();
    let mut roots = Vec::new();
    let mut cur = Some(base.as_path());
    while let Some(d) = cur {
        roots.push(d.to_path_buf());
        cur = d.parent();
    }
    if let Some(repo_root) = Path::new(env!("CARGO_MANIFEST_DIR")).parent() {
        if !roots.iter().any(|r| r == repo_root) {
            roots.push(repo_root.to_path_buf());
        }
    }
    for root in &roots {
        for rel in candidates {
            let p = root.join(rel);
            if p.exists() {
                return Some(p);
            }
        }
    }
    None
}

/// Chỉ cho phép chạy 1 bản ControlPhone: mở lần 2 sẽ đưa cửa sổ đang chạy lên trước; `--restart` chờ bản cũ thoát.
pub struct SingleInstance {
    handle: HANDLE,
}

unsafe impl Send for SingleInstance {}
unsafe impl Sync for SingleInstance {}

impl SingleInstance {
    pub fn acquire(is_restart: bool) -> Option<Self> {
        let name = to_wide("ControlPhone.Native.SingleInstance");
        unsafe {
            let h = CreateMutexW(null(), 1, name.as_ptr());
            if h.is_null() {
                return Some(Self { handle: null_mut() });
            }
            let already = GetLastError() == ERROR_ALREADY_EXISTS;
            if already && !is_restart {
                bring_existing_window_to_front();
                CloseHandle(h);
                return None;
            }
            if already && is_restart {
                WaitForSingleObject(h, 10_000);
            }
            Some(Self { handle: h })
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                CloseHandle(self.handle);
            }
        }
    }
}

unsafe extern "system" fn enum_bring_front(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let my_pid = lparam as u32;
    if IsWindowVisible(hwnd) == 0 {
        return TRUE;
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == my_pid {
        return TRUE;
    }
    let mut buf = [0u16; 128];
    let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if len > 0 {
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title == "ControlPhone" || title.starts_with("ControlPhone —") {
            ShowWindow(hwnd, SW_RESTORE);
            SetForegroundWindow(hwnd);
            return 0;
        }
    }
    TRUE
}

fn bring_existing_window_to_front() {
    unsafe {
        EnumWindows(Some(enum_bring_front), std::process::id() as LPARAM);
    }
}

struct DarkCtx {
    pid: u32,
    dark: i32,
}

unsafe extern "system" fn enum_dark_titlebar(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &*(lparam as *const DarkCtx);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == ctx.pid && IsWindowVisible(hwnd) != 0 {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &ctx.dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
    }
    TRUE
}

pub fn apply_dark_title_bar(dark: bool) {
    let ctx = DarkCtx {
        pid: std::process::id(),
        dark: if dark { 1 } else { 0 },
    };
    unsafe {
        EnumWindows(Some(enum_dark_titlebar), &ctx as *const DarkCtx as LPARAM);
    }
}

pub fn detect_ui_lang() -> String {
    let mut buf = [0u16; 85];
    let len = unsafe { GetUserDefaultLocaleName(buf.as_mut_ptr(), buf.len() as i32) };
    if len <= 0 {
        return "en".to_string();
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(len as usize);
    let c = String::from_utf16_lossy(&buf[..end]).to_ascii_lowercase();
    if c.starts_with("vi") {
        "vi".to_string()
    } else if c.starts_with("zh") {
        if c.contains("tw") || c.contains("hk") || c.contains("mo") || c.contains("hant") {
            "zh-TW".to_string()
        } else {
            "zh-CN".to_string()
        }
    } else if c.starts_with("de") {
        "de".to_string()
    } else if c.starts_with("fr") {
        "fr".to_string()
    } else {
        "en".to_string()
    }
}

/// Đọc văn bản Unicode từ Clipboard Windows.
pub fn clipboard_get_text() -> Option<String> {
    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return None;
        }
        let res = (|| {
            let h = GetClipboardData(CF_UNICODETEXT);
            if h.is_null() {
                return None;
            }
            let ptr = GlobalLock(h) as *const u16;
            if ptr.is_null() {
                return None;
            }
            let max_u16 = GlobalSize(h) / 2;
            let mut len = 0usize;
            while len < max_u16 && *ptr.add(len) != 0 {
                len += 1;
            }
            let s = String::from_utf16_lossy(std::slice::from_raw_parts(ptr, len));
            GlobalUnlock(h);
            if s.is_empty() { None } else { Some(s) }
        })();
        CloseClipboard();
        res
    }
}

/// Ghi văn bản Unicode vào Clipboard Windows.
pub fn clipboard_set_text(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return false;
        }
        EmptyClipboard();
        let h = GlobalAlloc(GMEM_MOVEABLE, bytes);
        if h.is_null() {
            CloseClipboard();
            return false;
        }
        let dst = GlobalLock(h) as *mut u8;
        if dst.is_null() {
            CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, dst, bytes);
        GlobalUnlock(h);
        let ok = !SetClipboardData(CF_UNICODETEXT, h).is_null();
        CloseClipboard();
        ok
    }
}

/// Ghi đồng thời ảnh DIB (cho mọi ứng dụng Windows) và luồng PNG gốc (cho Zalo, Telegram, trình duyệt giữ nguyên chất lượng).
pub fn clipboard_set_png_and_dib(png_bytes: &[u8]) -> Result<(), String> {
    let img = image::load_from_memory_with_format(png_bytes, image::ImageFormat::Png)
        .map_err(|e| format!("PNG lỗi: {e}"))?
        .to_rgba8();
    let (w, h) = (img.width() as usize, img.height() as usize);
    if w == 0 || h == 0 {
        return Err("Ảnh trống".to_string());
    }

    // Tạo CF_DIB (BITMAPINFOHEADER 40 byte + dòng ảnh BGRA từ dưới lên)
    let row_bytes = w * 4;
    let pixel_bytes = row_bytes * h;
    let mut dib = Vec::with_capacity(40 + pixel_bytes);
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&(w as i32).to_le_bytes()); // biWidth
    dib.extend_from_slice(&(h as i32).to_le_bytes()); // biHeight (dương = bottom-up)
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression = BI_RGB
    dib.extend_from_slice(&(pixel_bytes as u32).to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&3780i32.to_le_bytes()); // 96 DPI
    dib.extend_from_slice(&3780i32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());
    dib.extend_from_slice(&0u32.to_le_bytes());

    let raw = img.as_raw();
    for y in (0..h).rev() {
        let src_row = &raw[y * row_bytes..(y + 1) * row_bytes];
        for px in src_row.chunks_exact(4) {
            dib.push(px[2]); // B
            dib.push(px[1]); // G
            dib.push(px[0]); // R
            dib.push(px[3]); // A
        }
    }

    unsafe {
        if OpenClipboard(null_mut()) == 0 {
            return Err("Không mở được clipboard".to_string());
        }
        EmptyClipboard();

        // 1) CF_DIB
        let h_dib = GlobalAlloc(GMEM_MOVEABLE, dib.len());
        if !h_dib.is_null() {
            let p = GlobalLock(h_dib) as *mut u8;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(dib.as_ptr(), p, dib.len());
                GlobalUnlock(h_dib);
                let _ = SetClipboardData(CF_DIB, h_dib);
            }
        }

        // 2) "PNG" format
        let png_name = to_wide("PNG");
        let fmt_png = RegisterClipboardFormatW(png_name.as_ptr());
        if fmt_png != 0 {
            let h_png = GlobalAlloc(GMEM_MOVEABLE, png_bytes.len());
            if !h_png.is_null() {
                let p = GlobalLock(h_png) as *mut u8;
                if !p.is_null() {
                    std::ptr::copy_nonoverlapping(png_bytes.as_ptr(), p, png_bytes.len());
                    GlobalUnlock(h_png);
                    let _ = SetClipboardData(fmt_png, h_png);
                }
            }
        }

        CloseClipboard();
    }
    Ok(())
}

pub fn open_in_shell(target: &str) {
    let _ = std::process::Command::new("cmd")
        .args(["/C", "start", "", target])
        .creation_flags_no_window()
        .spawn();
}

pub fn open_folder(dir: &Path) {
    let _ = std::fs::create_dir_all(dir);
    let _ = std::process::Command::new("explorer.exe").arg(dir).spawn();
}

pub trait CommandNoWindowExt {
    fn creation_flags_no_window(&mut self) -> &mut Self;
}

impl CommandNoWindowExt for std::process::Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        use std::os::windows::process::CommandExt;
        self.creation_flags(CREATE_NO_WINDOW)
    }
}

impl CommandNoWindowExt for tokio::process::Command {
    fn creation_flags_no_window(&mut self) -> &mut Self {
        self.creation_flags(CREATE_NO_WINDOW)
    }
}
