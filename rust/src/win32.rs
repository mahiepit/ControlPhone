use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, GlobalFree, BOOL, ERROR_ALREADY_EXISTS, ERROR_INSUFFICIENT_BUFFER,
    HANDLE, HWND, LPARAM, TRUE, WAIT_ABANDONED, WAIT_OBJECT_0,
};
use windows_sys::Win32::Globalization::GetUserDefaultLocaleName;
use windows_sys::Win32::Graphics::Dwm::DwmSetWindowAttribute;
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, RegisterClipboardFormatW,
    SetClipboardData,
};
use windows_sys::Win32::System::Memory::{
    GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock, GMEM_MOVEABLE,
};
use windows_sys::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, ReleaseMutex, TerminateProcess, WaitForSingleObject,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
};
use windows_sys::Win32::UI::Shell::ShellExecuteW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible,
    SetForegroundWindow, ShowWindow, SW_RESTORE, SW_SHOW, SW_SHOWNORMAL,
};

#[link(name = "kernel32")]
extern "system" {
    fn CreateMutexW(
        lp_mutex_attributes: *const std::ffi::c_void,
        b_initial_owner: BOOL,
        lp_name: *const u16,
    ) -> HANDLE;
}

#[link(name = "iphlpapi")]
extern "system" {
    fn GetExtendedTcpTable(
        p_tcp_table: *mut u8,
        pdw_size: *mut u32,
        b_order: BOOL,
        ul_af: u32,
        table_class: i32,
        reserved: u32,
    ) -> u32;
}

pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;
const CF_DIB: u32 = 8;
const CF_UNICODETEXT: u32 = 13;
const DWMWA_USE_IMMERSIVE_DARK_MODE: u32 = 20;
const AF_INET_V4: u32 = 2;
const TCP_TABLE_OWNER_PID_ALL: i32 = 5;
pub const MIB_TCP_STATE_LISTEN: u32 = 2;
#[allow(dead_code)]
pub const MIB_TCP_STATE_ESTAB: u32 = 5;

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

/// Tạo biểu tượng RGBA 64x64 sắc nét cho thanh tiêu đề cửa sổ & thanh tác vụ Windows.
pub fn app_icon_rgba_64() -> Vec<u8> {
    let size = 64u32;
    let mut rgba = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let r = s * 0.22;
    for y_px in 0..size {
        let y = y_px as f32 + 0.5;
        for x_px in 0..size {
            let x = x_px as f32 + 0.5;
            let m = s * 0.04;
            let half = (s * 0.5) - m - r;
            let dx = (x - s * 0.5).abs() - half;
            let dy = (y - s * 0.5).abs() - half;
            let dist = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.min(dy).min(0.0) - r;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }

            let t = (y / s).clamp(0.0, 1.0);
            let mut cr = (0x57 as f32 * (1.0 - t) + 0x36 as f32 * t) as u8;
            let mut cg = (0x86 as f32 * (1.0 - t) + 0x62 as f32 * t) as u8;
            let mut cb = (0xFF as f32 * (1.0 - t) + 0xEE as f32 * t) as u8;

            let nx = x / s;
            let ny = y / s;
            let in_outer = (0.28..=0.72).contains(&nx) && (0.16..=0.84).contains(&ny);
            let in_inner = (0.335..=0.665).contains(&nx) && (0.23..=0.74).contains(&ny);
            let in_home = (0.44..=0.56).contains(&nx) && (0.775..=0.805).contains(&ny);
            let in_spkr = (0.45..=0.55).contains(&nx) && (0.188..=0.208).contains(&ny);
            if ((in_outer && !in_inner) || in_home) && !in_spkr {
                cr = 255;
                cg = 255;
                cb = 255;
            }

            let idx = ((y_px * size + x_px) * 4) as usize;
            rgba[idx] = cr;
            rgba[idx + 1] = cg;
            rgba[idx + 2] = cb;
            rgba[idx + 3] = (cov * 255.0).round() as u8;
        }
    }
    rgba
}

/// Kết thúc tức thì một tiến trình theo PID qua Win32 `TerminateProcess` (<0.02 ms, không sinh tiến trình con `taskkill.exe`).
pub fn terminate_pid(pid: u32) -> bool {
    if pid == 0 || pid == 4 || pid == std::process::id() {
        return false;
    }
    unsafe {
        let h = OpenProcess(PROCESS_TERMINATE, 0, pid);
        if h.is_null() {
            return false;
        }
        let ok = TerminateProcess(h, 1) != 0;
        CloseHandle(h);
        ok
    }
}

/// Lấy tên tệp thực thi (chữ thường, vd `"controlphone.exe"`, `"adb.exe"`) của tiến trình `pid` trực tiếp bằng Win32 (<0.02 ms, không gọi `tasklist.exe`).
pub fn process_image_name(pid: u32) -> Option<String> {
    if pid == 0 || pid == 4 {
        return None;
    }
    unsafe {
        let h = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if h.is_null() {
            return None;
        }
        let mut buf = [0u16; 520];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(h, 0, buf.as_mut_ptr(), &mut len);
        CloseHandle(h);
        if ok == 0 || len == 0 {
            return None;
        }
        let full = String::from_utf16_lossy(&buf[..len as usize]);
        full.rsplit(['\\', '/'])
            .next()
            .map(|s| s.to_ascii_lowercase())
    }
}

#[allow(dead_code)]
#[derive(Clone, Copy, Debug)]
pub struct TcpRowV4 {
    pub state: u32,
    pub local_ip: [u8; 4],
    pub local_port: u16,
    pub remote_ip: [u8; 4],
    pub remote_port: u16,
    pub pid: u32,
}

/// Đọc bảng kết nối TCP IPv4 trực tiếp từ nhân Windows (`GetExtendedTcpTable`), chạy <0.1 ms, không phụ thuộc ngôn ngữ hệ điều hành (Đức/Pháp/Trung/Việt).
pub fn list_ipv4_tcp_table() -> Vec<TcpRowV4> {
    unsafe {
        let mut size: u32 = 0;
        let r0 = GetExtendedTcpTable(null_mut(), &mut size, 0, AF_INET_V4, TCP_TABLE_OWNER_PID_ALL, 0);
        if r0 != ERROR_INSUFFICIENT_BUFFER || size < 4 {
            return Vec::new();
        }
        let mut buf = vec![0u8; (size as usize) + 1024];
        let mut cap = buf.len() as u32;
        let r1 = GetExtendedTcpTable(
            buf.as_mut_ptr(),
            &mut cap,
            0,
            AF_INET_V4,
            TCP_TABLE_OWNER_PID_ALL,
            0,
        );
        if r1 != 0 || (cap as usize) < 4 {
            return Vec::new();
        }
        let count = u32::from_ne_bytes([buf[0], buf[1], buf[2], buf[3]]) as usize;
        let row_size = 24usize; // MIB_TCPROW_OWNER_PID: 6 * u32
        let avail = buf.len().saturating_sub(4) / row_size;
        let n = count.min(avail);
        let mut out = Vec::with_capacity(n);
        for i in 0..n {
            let off = 4 + i * row_size;
            let state = u32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
            let local_ip = [buf[off + 4], buf[off + 5], buf[off + 6], buf[off + 7]];
            // dwLocalPort & dwRemotePort are stored in network byte order in the low 16 bits
            let local_port = u16::from_be_bytes([buf[off + 8], buf[off + 9]]);
            let remote_ip = [buf[off + 12], buf[off + 13], buf[off + 14], buf[off + 15]];
            let remote_port = u16::from_be_bytes([buf[off + 16], buf[off + 17]]);
            let pid = u32::from_ne_bytes([buf[off + 20], buf[off + 21], buf[off + 22], buf[off + 23]]);
            out.push(TcpRowV4 {
                state,
                local_ip,
                local_port,
                remote_ip,
                remote_port,
                pid,
            });
        }
        out
    }
}

/// Chỉ cho phép chạy 1 bản ControlPhone: mở lần 2 sẽ đưa cửa sổ đang chạy lên trước; `--restart` chờ bản cũ thoát.
pub struct SingleInstance {
    handle: HANDLE,
    owned: bool,
}

unsafe impl Send for SingleInstance {}
unsafe impl Sync for SingleInstance {}

impl SingleInstance {
    pub fn acquire(is_restart: bool) -> Option<Self> {
        let name = to_wide("ControlPhone.Native.SingleInstance");
        unsafe {
            let h = CreateMutexW(null(), 1, name.as_ptr());
            if h.is_null() {
                return Some(Self {
                    handle: null_mut(),
                    owned: false,
                });
            }
            let already = GetLastError() == ERROR_ALREADY_EXISTS;
            if !already {
                return Some(Self {
                    handle: h,
                    owned: true,
                });
            }
            if !is_restart {
                bring_existing_window_to_front();
                CloseHandle(h);
                return None;
            }
            let wait = WaitForSingleObject(h, 10_000);
            if wait == WAIT_OBJECT_0 || wait == WAIT_ABANDONED {
                Some(Self {
                    handle: h,
                    owned: true,
                })
            } else {
                bring_existing_window_to_front();
                CloseHandle(h);
                None
            }
        }
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                if self.owned {
                    let _ = ReleaseMutex(self.handle);
                }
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
    // Kiểm tra đúng tiến trình ControlPhone.exe (tránh nhầm cửa sổ File Explorer đang mở thư mục D:\ControlPhone)
    let is_cp_exe = process_image_name(pid)
        .map(|n| n == "controlphone.exe")
        .unwrap_or(false);
    if !is_cp_exe {
        return TRUE;
    }
    let mut buf = [0u16; 128];
    let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), buf.len() as i32);
    if len > 0 {
        let title = String::from_utf16_lossy(&buf[..len as usize]);
        if title == "ControlPhone" || title.starts_with("ControlPhone —") {
            // Chỉ SW_RESTORE khi cửa sổ đang bị thu nhỏ (tránh làm cửa sổ đang phóng to toàn màn hình bị thu bé lại!)
            let cmd = if IsIconic(hwnd) != 0 { SW_RESTORE } else { SW_SHOW };
            ShowWindow(hwnd, cmd);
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
    applied: bool,
}

unsafe extern "system" fn enum_dark_titlebar(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let ctx = &mut *(lparam as *mut DarkCtx);
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, &mut pid);
    if pid == ctx.pid && IsWindowVisible(hwnd) != 0 {
        let hr = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            &ctx.dark as *const i32 as *const _,
            std::mem::size_of::<i32>() as u32,
        );
        if hr == 0 {
            ctx.applied = true;
        }
    }
    TRUE
}

pub fn apply_dark_title_bar(dark: bool) -> bool {
    let mut ctx = DarkCtx {
        pid: std::process::id(),
        dark: if dark { 1 } else { 0 },
        applied: false,
    };
    unsafe {
        EnumWindows(Some(enum_dark_titlebar), &mut ctx as *mut DarkCtx as LPARAM);
    }
    ctx.applied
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

unsafe fn open_clipboard_retry() -> bool {
    for i in 0..5 {
        if OpenClipboard(null_mut()) != 0 {
            return true;
        }
        if i < 4 {
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    false
}

/// Đọc văn bản Unicode từ Clipboard Windows.
pub fn clipboard_get_text() -> Option<String> {
    unsafe {
        if !open_clipboard_retry() {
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

/// Ghi văn bản Unicode vào Clipboard Windows (giải phóng HGLOBAL đúng chuẩn MSDN nếu lỗi).
pub fn clipboard_set_text(text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let bytes = wide.len() * 2;
    unsafe {
        if !open_clipboard_retry() {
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
            let _ = GlobalFree(h);
            CloseClipboard();
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr() as *const u8, dst, bytes);
        GlobalUnlock(h);
        let ok = !SetClipboardData(CF_UNICODETEXT, h).is_null();
        if !ok {
            let _ = GlobalFree(h);
        }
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
        if !open_clipboard_retry() {
            return Err("Không mở được clipboard".to_string());
        }
        EmptyClipboard();

        // 1) CF_DIB
        let mut dib_ok = false;
        let h_dib = GlobalAlloc(GMEM_MOVEABLE, dib.len());
        if !h_dib.is_null() {
            let p = GlobalLock(h_dib) as *mut u8;
            if !p.is_null() {
                std::ptr::copy_nonoverlapping(dib.as_ptr(), p, dib.len());
                GlobalUnlock(h_dib);
                if !SetClipboardData(CF_DIB, h_dib).is_null() {
                    dib_ok = true;
                } else {
                    let _ = GlobalFree(h_dib);
                }
            } else {
                let _ = GlobalFree(h_dib);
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
                    if SetClipboardData(fmt_png, h_png).is_null() {
                        let _ = GlobalFree(h_png);
                    }
                } else {
                    let _ = GlobalFree(h_png);
                }
            }
        }

        CloseClipboard();
        if !dib_ok {
            return Err("Không ghi được ảnh vào clipboard".to_string());
        }
    }
    Ok(())
}

/// Mở URL hoặc đường dẫn bằng ShellExecuteW (an toàn với ký tự `&`, `|`, `%` trong URL, không qua `cmd.exe`).
pub fn open_in_shell(target: &str) {
    let op = to_wide("open");
    let tgt = to_wide(target);
    unsafe {
        ShellExecuteW(null_mut(), op.as_ptr(), tgt.as_ptr(), null(), null(), SW_SHOWNORMAL);
    }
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
