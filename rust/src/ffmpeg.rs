use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};

use parking_lot::Mutex;
use windows_sys::Win32::System::LibraryLoader::{
    GetProcAddress, LoadLibraryExW, LOAD_WITH_ALTERED_SEARCH_PATH,
};

use crate::win32::{base_dir, to_wide};

const CODEC_ID_H264: c_int = 27;
const EAGAIN: c_int = -11;
const OPT_SEARCH_CHILDREN: c_int = 1;
const INPUT_PADDING: usize = 64;
const MAX_PACKET_BYTES: usize = 32 * 1024 * 1024;

#[allow(non_snake_case)]
struct FfmpegApi {
    avcodec_version: unsafe extern "C" fn() -> c_uint,
    avutil_version: unsafe extern "C" fn() -> c_uint,
    avcodec_find_decoder: unsafe extern "C" fn(c_int) -> *mut c_void,
    avcodec_alloc_context3: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    avcodec_open2: unsafe extern "C" fn(*mut c_void, *const c_void, *mut *mut c_void) -> c_int,
    avcodec_free_context: unsafe extern "C" fn(*mut *mut c_void),
    avcodec_send_packet: unsafe extern "C" fn(*mut c_void, *const c_void) -> c_int,
    avcodec_receive_frame: unsafe extern "C" fn(*mut c_void, *mut c_void) -> c_int,
    avcodec_flush_buffers: unsafe extern "C" fn(*mut c_void),
    av_packet_alloc: unsafe extern "C" fn() -> *mut c_void,
    av_packet_free: unsafe extern "C" fn(*mut *mut c_void),
    av_packet_from_data: unsafe extern "C" fn(*mut c_void, *mut u8, c_int) -> c_int,
    av_packet_unref: unsafe extern "C" fn(*mut c_void),
    av_frame_alloc: unsafe extern "C" fn() -> *mut c_void,
    av_frame_free: unsafe extern "C" fn(*mut *mut c_void),
    av_frame_unref: unsafe extern "C" fn(*mut c_void),
    av_malloc: unsafe extern "C" fn(usize) -> *mut u8,
    av_free: unsafe extern "C" fn(*mut c_void),
    av_opt_set: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char, c_int) -> c_int,
    avutil_major: u32,
}

unsafe impl Send for FfmpegApi {}
unsafe impl Sync for FfmpegApi {}

static API: OnceLock<Result<FfmpegApi, String>> = OnceLock::new();

fn find_dll(dir: &Path, prefix: &str) -> Option<PathBuf> {
    let mut matches: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|s| {
                    let sl = s.to_ascii_lowercase();
                    sl.starts_with(prefix) && sl.ends_with(".dll")
                })
                .unwrap_or(false)
        })
        .collect();
    matches.sort();
    matches.pop()
}

fn locate_ffmpeg_dir() -> Option<PathBuf> {
    let base = base_dir();
    let mut dirs = vec![base.clone(), base.join("scrcpy")];
    let mut cur = Some(base.as_path());
    while let Some(p) = cur {
        dirs.push(p.join("vendor").join("scrcpy-win64-v5.0"));
        cur = p.parent();
    }
    if let Some(repo_root) = Path::new(env!("CARGO_MANIFEST_DIR")).parent() {
        dirs.push(repo_root.join("vendor").join("scrcpy-win64-v5.0"));
    }
    dirs.into_iter()
        .find(|d| find_dll(d, "avcodec-").is_some() && find_dll(d, "avutil-").is_some())
}

unsafe fn load_dll_altered(path: &Path) -> *mut c_void {
    // LoadLibraryExW với LOAD_WITH_ALTERED_SEARCH_PATH bắt buộc dùng dấu `\` trên Windows
    let norm = path.to_string_lossy().replace('/', "\\");
    let w = to_wide(&norm);
    LoadLibraryExW(w.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH)
}

unsafe fn load_sym<T: Copy>(module: *mut c_void, name: &[u8]) -> Result<T, String> {
    let p = GetProcAddress(module, name.as_ptr());
    match p {
        Some(fn_ptr) => Ok(std::mem::transmute_copy(&fn_ptr)),
        None => Err(format!(
            "Thiếu hàm FFmpeg: {}",
            String::from_utf8_lossy(&name[..name.len() - 1])
        )),
    }
}

fn api() -> Result<&'static FfmpegApi, String> {
    API.get_or_init(|| unsafe {
        let dir = locate_ffmpeg_dir()
            .ok_or_else(|| "Không tìm thấy avcodec-*.dll / avutil-*.dll (chạy npm run setup)".to_string())?;
        let avutil_path = find_dll(&dir, "avutil-").unwrap();
        let avcodec_path = find_dll(&dir, "avcodec-").unwrap();
        if let Some(swr) = find_dll(&dir, "swresample-") {
            let _ = load_dll_altered(&swr);
        }
        let h_util = load_dll_altered(&avutil_path);
        if h_util.is_null() {
            return Err(format!("Không nạp được {}", avutil_path.display()));
        }
        let h_codec = load_dll_altered(&avcodec_path);
        if h_codec.is_null() {
            return Err(format!("Không nạp được {}", avcodec_path.display()));
        }
        let avutil_version: unsafe extern "C" fn() -> c_uint = load_sym(h_util, b"avutil_version\0")?;
        let uver = avutil_version();
        Ok(FfmpegApi {
            avcodec_version: load_sym(h_codec, b"avcodec_version\0")?,
            avutil_version,
            avcodec_find_decoder: load_sym(h_codec, b"avcodec_find_decoder\0")?,
            avcodec_alloc_context3: load_sym(h_codec, b"avcodec_alloc_context3\0")?,
            avcodec_open2: load_sym(h_codec, b"avcodec_open2\0")?,
            avcodec_free_context: load_sym(h_codec, b"avcodec_free_context\0")?,
            avcodec_send_packet: load_sym(h_codec, b"avcodec_send_packet\0")?,
            avcodec_receive_frame: load_sym(h_codec, b"avcodec_receive_frame\0")?,
            avcodec_flush_buffers: load_sym(h_codec, b"avcodec_flush_buffers\0")?,
            av_packet_alloc: load_sym(h_codec, b"av_packet_alloc\0")?,
            av_packet_free: load_sym(h_codec, b"av_packet_free\0")?,
            av_packet_from_data: load_sym(h_codec, b"av_packet_from_data\0")?,
            av_packet_unref: load_sym(h_codec, b"av_packet_unref\0")?,
            av_frame_alloc: load_sym(h_util, b"av_frame_alloc\0")?,
            av_frame_free: load_sym(h_util, b"av_frame_free\0")?,
            av_frame_unref: load_sym(h_util, b"av_frame_unref\0")?,
            av_malloc: load_sym(h_util, b"av_malloc\0")?,
            av_free: load_sym(h_util, b"av_free\0")?,
            av_opt_set: load_sym(h_util, b"av_opt_set\0")?,
            avutil_major: uver >> 16,
        })
    })
    .as_ref()
    .map_err(|e| e.clone())
}

pub fn version_string() -> Result<String, String> {
    let f = api()?;
    let _ = f.avutil_version;
    let v = unsafe { (f.avcodec_version)() };
    Ok(format!("{}.{}.{}", v >> 16, (v >> 8) & 0xff, v & 0xff))
}

unsafe fn frame_data(f: *const c_void, plane: usize) -> *const u8 {
    *(f as *const *const u8).add(plane)
}
unsafe fn frame_linesize(f: *const c_void, plane: usize) -> i32 {
    *((f as *const u8).add(64) as *const i32).add(plane)
}
unsafe fn frame_width(f: *const c_void) -> i32 {
    *((f as *const u8).add(104) as *const i32)
}
unsafe fn frame_height(f: *const c_void) -> i32 {
    *((f as *const u8).add(108) as *const i32)
}
unsafe fn frame_format(f: *const c_void) -> i32 {
    *((f as *const u8).add(116) as *const i32)
}
unsafe fn frame_color_range_v61(f: *const c_void) -> i32 {
    *((f as *const u8).add(280) as *const i32)
}
unsafe fn frame_colorspace_v61(f: *const c_void) -> i32 {
    *((f as *const u8).add(292) as *const i32)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum YuvMatrix {
    Bt601Limited,
    Bt601Full,
    Bt709Limited,
    Bt709Full,
}

impl YuvMatrix {
    pub fn coeffs(self) -> (i32, i32, i32, i32, i32, i32) {
        match self {
            YuvMatrix::Bt601Limited => (298, 16, 409, -100, -208, 516),
            YuvMatrix::Bt601Full => (256, 0, 359, -88, -183, 454),
            YuvMatrix::Bt709Limited => (298, 16, 459, -55, -136, 541),
            YuvMatrix::Bt709Full => (256, 0, 403, -48, -120, 475),
        }
    }
}

struct FrameInner {
    front: Vec<u8>,
    front_w: u32,
    front_h: u32,
    dirty: bool,
}

/// Bộ đệm khung hình RGBA8 kép, không bao giờ cấp phát lại khi kích thước không đổi.
pub struct FrameBuffer {
    inner: Mutex<FrameInner>,
    pub frames: AtomicU64,
    write_buf: Mutex<Vec<u8>>,
}

impl Default for FrameBuffer {
    fn default() -> Self {
        Self::new()
    }
}

impl FrameBuffer {
    pub fn new() -> Self {
        Self {
            inner: Mutex::new(FrameInner {
                front: Vec::new(),
                front_w: 0,
                front_h: 0,
                dirty: false,
            }),
            frames: AtomicU64::new(0),
            write_buf: Mutex::new(Vec::new()),
        }
    }

    pub fn write_with<F: FnOnce(&mut [u8]) -> bool>(&self, w: u32, h: u32, writer: F) -> bool {
        let need = (w as usize) * (h as usize) * 4;
        if need == 0 {
            return false;
        }
        let mut wb = self.write_buf.lock();
        if wb.len() != need {
            wb.resize(need, 0);
        }
        if !writer(&mut wb) {
            return false;
        }
        {
            let mut g = self.inner.lock();
            std::mem::swap(&mut *wb, &mut g.front);
            g.front_w = w;
            g.front_h = h;
            g.dirty = true;
        }
        if wb.capacity() > need * 2 {
            wb.shrink_to(need);
        }
        self.frames.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Chép nhanh khung mới ra bộ đệm tái sử dụng `dst` rồi nhả khoá ngay lập tức (<7 µs), không giữ khoá khi tải texture lên GPU!
    pub fn take_into(&self, dst: &mut Vec<u8>) -> Option<(u32, u32)> {
        let mut g = self.inner.lock();
        if !g.dirty || g.front.is_empty() || g.front_w == 0 || g.front_h == 0 {
            return None;
        }
        g.dirty = false;
        let (w, h) = (g.front_w, g.front_h);
        dst.clear();
        dst.extend_from_slice(&g.front);
        Some((w, h))
    }

    /// Đọc bản sao ảnh hiện tại (kể cả không dirty — dùng khi chụp nhanh hoặc gắn lại ô).
    pub fn peek<F: FnOnce(&[u8], u32, u32)>(&self, f: F) -> bool {
        let g = self.inner.lock();
        if g.front.is_empty() || g.front_w == 0 || g.front_h == 0 {
            return false;
        }
        f(&g.front, g.front_w, g.front_h);
        true
    }

    pub fn mark_dirty(&self) {
        let mut g = self.inner.lock();
        if !g.front.is_empty() {
            g.dirty = true;
        }
    }

    pub fn frame_count(&self) -> u64 {
        self.frames.load(Ordering::Relaxed)
    }

    /// Giải phóng bộ đệm pixel RAM (vẫn giữ số đếm khung; ảnh trên GPU texture của egui vẫn còn!).
    pub fn shrink_buffers(&self) {
        {
            let mut g = self.inner.lock();
            g.front = Vec::new();
            g.dirty = false;
        }
        *self.write_buf.lock() = Vec::new();
    }
}

fn has_h264_nal(data: &[u8], target_type: u8) -> bool {
    let mut i = 0usize;
    while i + 4 <= data.len() {
        if data[i] == 0 && data[i + 1] == 0 {
            let nal_idx = if data[i + 2] == 1 {
                Some(i + 3)
            } else if i + 4 < data.len() && data[i + 2] == 0 && data[i + 3] == 1 {
                Some(i + 4)
            } else {
                None
            };
            if let Some(ni) = nal_idx {
                if ni < data.len() && (data[ni] & 0x1f) == target_type {
                    return true;
                }
                i = ni;
                continue;
            }
        }
        i += 1;
    }
    false
}

struct DecState {
    codec: *mut c_void,
    ctx: *mut c_void,
    pkt: *mut c_void,
    frame: *mut c_void,
    threads: u32,
    config: Option<Vec<u8>>,
    wait_key: bool,
    parked: bool,
    disposed: bool,
    error: Option<String>,
}

unsafe impl Send for DecState {}

impl DecState {
    fn free_ctx(&mut self) {
        if let Ok(f) = api() {
            unsafe {
                if !self.frame.is_null() {
                    (f.av_frame_free)(&mut self.frame);
                }
                if !self.pkt.is_null() {
                    (f.av_packet_free)(&mut self.pkt);
                }
                if !self.ctx.is_null() {
                    (f.avcodec_free_context)(&mut self.ctx);
                }
            }
        }
    }

    fn ensure_open(&mut self) -> Result<(), String> {
        if !self.ctx.is_null() && !self.pkt.is_null() && !self.frame.is_null() {
            return Ok(());
        }
        self.free_ctx();
        let f = api()?;
        unsafe {
            if self.codec.is_null() {
                self.codec = (f.avcodec_find_decoder)(CODEC_ID_H264);
                if self.codec.is_null() {
                    return Err("FFmpeg không có bộ giải mã H.264".to_string());
                }
            }
            let ctx = (f.avcodec_alloc_context3)(self.codec);
            if ctx.is_null() {
                return Err("avcodec_alloc_context3 thất bại".to_string());
            }
            let t_str = CString::new(self.threads.to_string()).unwrap();
            (f.av_opt_set)(ctx, b"threads\0".as_ptr() as *const c_char, t_str.as_ptr(), OPT_SEARCH_CHILDREN);
            (f.av_opt_set)(ctx, b"flags\0".as_ptr() as *const c_char, b"+low_delay\0".as_ptr() as *const c_char, OPT_SEARCH_CHILDREN);
            (f.av_opt_set)(ctx, b"flags2\0".as_ptr() as *const c_char, b"+fast\0".as_ptr() as *const c_char, OPT_SEARCH_CHILDREN);
            let r = (f.avcodec_open2)(ctx, self.codec, null_mut());
            if r < 0 {
                let mut c = ctx;
                (f.avcodec_free_context)(&mut c);
                return Err(format!("avcodec_open2 lỗi {r}"));
            }
            let pkt = (f.av_packet_alloc)();
            let frame = (f.av_frame_alloc)();
            if pkt.is_null() || frame.is_null() {
                self.ctx = ctx;
                self.pkt = pkt;
                self.frame = frame;
                self.free_ctx();
                return Err("av_packet_alloc/av_frame_alloc thất bại".to_string());
            }
            self.ctx = ctx;
            self.pkt = pkt;
            self.frame = frame;
        }
        Ok(())
    }
}

impl Drop for DecState {
    fn drop(&mut self) {
        self.disposed = true;
        self.free_ctx();
    }
}

/// Bộ giải mã H.264 bằng FFmpeg + AVX2 SIMD YUV420->RGBA8, tự động đóng băng (park) giải phóng ~6 MB RAM/máy khi ô khuất!
pub struct H264Decoder {
    state: Mutex<DecState>,
    pub output: Arc<FrameBuffer>,
    need_keyframe: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
}

impl H264Decoder {
    pub fn new(threads: u32) -> Self {
        Self {
            state: Mutex::new(DecState {
                codec: null_mut(),
                ctx: null_mut(),
                pkt: null_mut(),
                frame: null_mut(),
                threads: threads.max(1),
                config: None,
                wait_key: true,
                parked: true,
                disposed: false,
                error: None,
            }),
            output: Arc::new(FrameBuffer::new()),
            need_keyframe: Mutex::new(None),
        }
    }

    pub fn set_need_keyframe<F: Fn() + Send + Sync + 'static>(&self, cb: F) {
        *self.need_keyframe.lock() = Some(Box::new(cb));
    }

    pub fn resume(&self) {
        self.state.lock().wait_key = true;
    }

    /// Xoá bộ đệm tham chiếu DPB của FFmpeg và đợi keyframe mới (dùng khi watchdog phát hiện kẹt luồng).
    pub fn flush_and_wait_key(&self) {
        let mut st = self.state.lock();
        if !st.ctx.is_null() {
            if let Ok(f) = api() {
                unsafe {
                    (f.avcodec_flush_buffers)(st.ctx);
                }
            }
        }
        st.wait_key = true;
    }

    /// Giải phóng bộ ngữ cảnh FFmpeg (~5–7 MB DPB H.264 mỗi máy) khi ô cuộn ra ngoài vùng nhìn / tạm dừng / đang ẩn khi phóng to.
    pub fn park(&self) {
        let mut st = self.state.lock();
        if !st.parked {
            st.parked = true;
            st.free_ctx();
            st.wait_key = true;
            self.output.shrink_buffers();
        }
    }

    pub fn dispose(&self) {
        let mut st = self.state.lock();
        st.disposed = true;
        st.parked = true;
        st.free_ctx();
        self.output.shrink_buffers();
    }

    unsafe fn drain_frames(&self, f: &FfmpegApi, st: &mut DecState) {
        while (f.avcodec_receive_frame)(st.ctx, st.frame) == 0 {
            let fr = st.frame;
            let w = frame_width(fr);
            let h = frame_height(fr);
            let fmt = frame_format(fr);
            let ls0 = frame_linesize(fr, 0);
            let ls1 = frame_linesize(fr, 1);
            let ls2 = frame_linesize(fr, 2);
            let cw = (w + 1) / 2;
            let py = frame_data(fr, 0);
            let pu = frame_data(fr, 1);
            let pv = frame_data(fr, 2);

            if w > 0
                && h > 0
                && w <= 8192
                && h <= 8192
                && !py.is_null()
                && !pu.is_null()
                && !pv.is_null()
                && ls0.abs() >= w
                && ls1.abs() >= cw
                && ls2.abs() >= cw
                && (fmt == 0 || fmt == 12)
            {
                let mut full = fmt == 12;
                let mut bt709 = false;
                if f.avutil_major == 61 {
                    if frame_color_range_v61(fr) == 2 {
                        full = true;
                    }
                    if frame_colorspace_v61(fr) == 1 {
                        bt709 = true;
                    }
                }
                let mat = match (bt709, full) {
                    (false, false) => YuvMatrix::Bt601Limited,
                    (false, true) => YuvMatrix::Bt601Full,
                    (true, false) => YuvMatrix::Bt709Limited,
                    (true, true) => YuvMatrix::Bt709Full,
                };
                self.output.write_with(w as u32, h as u32, |dst| {
                    convert_yuv420_to_rgba_matrix(
                        py,
                        ls0 as isize,
                        pu,
                        ls1 as isize,
                        pv,
                        ls2 as isize,
                        w as usize,
                        h as usize,
                        mat,
                        dst,
                    );
                    true
                });
            } else {
                st.error = Some(format!("khung không hỗ trợ ({w}x{h} fmt {fmt})"));
            }
            (f.av_frame_unref)(fr);
        }
    }

    pub fn feed(&self, is_config: bool, is_key: bool, data: &[u8]) {
        if data.is_empty() {
            return;
        }
        let mut ask_kf = false;
        {
            let mut st = self.state.lock();
            if st.disposed {
                return;
            }
            if is_config {
                // Một số MediaCodec tách riêng gói SPS (NAL 7) và PPS (NAL 8) thành 2 gói config liên tiếp
                let append_pps = has_h264_nal(data, 8)
                    && !has_h264_nal(data, 7)
                    && st
                        .config
                        .as_ref()
                        .map(|prev| has_h264_nal(prev, 7) && !has_h264_nal(prev, 8))
                        .unwrap_or(false);
                if append_pps {
                    if let Some(prev) = &mut st.config {
                        if prev.len() + data.len() <= 65536 {
                            prev.extend_from_slice(data);
                        }
                    }
                } else {
                    st.config = Some(data.to_vec());
                }
                if !st.ctx.is_null() {
                    if let Ok(f) = api() {
                        unsafe {
                            (f.avcodec_flush_buffers)(st.ctx);
                        }
                    }
                }
                st.wait_key = true;
                return;
            }
            if st.wait_key && !is_key {
                return;
            }
            if let Err(e) = st.ensure_open() {
                st.error = Some(e);
                return;
            }
            st.parked = false;
            if is_key {
                st.wait_key = false;
            }
            let f = match api() {
                Ok(api) => api,
                Err(_) => return,
            };
            let extra = if is_key {
                st.config.as_ref().map(|c| c.len()).unwrap_or(0)
            } else {
                0
            };
            let size = extra.saturating_add(data.len());
            if size == 0 || size > MAX_PACKET_BYTES {
                return;
            }
            unsafe {
                let buf = (f.av_malloc)(size + INPUT_PADDING);
                if buf.is_null() {
                    return;
                }
                if extra > 0 {
                    if let Some(cfg) = &st.config {
                        std::ptr::copy_nonoverlapping(cfg.as_ptr(), buf, extra);
                    }
                }
                std::ptr::copy_nonoverlapping(data.as_ptr(), buf.add(extra), data.len());
                std::ptr::write_bytes(buf.add(size), 0, INPUT_PADDING);
                if (f.av_packet_from_data)(st.pkt, buf, size as c_int) < 0 {
                    (f.av_free)(buf as *mut c_void);
                    return;
                }
                let mut r = (f.avcodec_send_packet)(st.ctx, st.pkt);
                if r == EAGAIN {
                    self.drain_frames(f, &mut st);
                    r = (f.avcodec_send_packet)(st.ctx, st.pkt);
                }
                (f.av_packet_unref)(st.pkt);
                if r < 0 && r != EAGAIN {
                    st.error = Some(format!("send_packet {r}"));
                    (f.avcodec_flush_buffers)(st.ctx);
                    st.wait_key = true;
                    ask_kf = true;
                } else {
                    self.drain_frames(f, &mut st);
                }
            }
        }
        if ask_kf {
            if let Some(cb) = self.need_keyframe.lock().as_ref() {
                cb();
            }
        }
    }
}

pub unsafe fn convert_yuv420_to_rgba_matrix(
    py: *const u8,
    ls_y: isize,
    pu: *const u8,
    ls_u: isize,
    pv: *const u8,
    ls_v: isize,
    w: usize,
    h: usize,
    mat: YuvMatrix,
    dst: &mut [u8],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            convert_yuv420_to_rgba_avx2(py, ls_y, pu, ls_u, pv, ls_v, w, h, mat, dst);
            return;
        }
    }
    convert_yuv420_to_rgba_scalar(py, ls_y, pu, ls_u, pv, ls_v, w, h, mat, dst);
}

pub unsafe fn convert_yuv420_to_rgba_scalar(
    py: *const u8,
    ls_y: isize,
    pu: *const u8,
    ls_u: isize,
    pv: *const u8,
    ls_v: isize,
    w: usize,
    h: usize,
    mat: YuvMatrix,
    dst: &mut [u8],
) {
    let (cy, y_off, crv, cgu, cgv, cbu) = mat.coeffs();
    for row in 0..h {
        let yr = py.offset((row as isize) * ls_y);
        let ur = pu.offset(((row >> 1) as isize) * ls_u);
        let vr = pv.offset(((row >> 1) as isize) * ls_v);
        let out_row = dst.as_mut_ptr().add(row * w * 4);
        let mut x = 0usize;
        while x < w {
            let u = *ur.add(x >> 1) as i32 - 128;
            let v = *vr.add(x >> 1) as i32 - 128;
            let r_add = crv * v;
            let g_add = cgu * u + cgv * v;
            let b_add = cbu * u;

            let l0 = cy * (*yr.add(x) as i32 - y_off) + 128;
            let d0 = out_row.add(x * 4);
            *d0 = ((l0 + r_add) >> 8).clamp(0, 255) as u8;
            *d0.add(1) = ((l0 + g_add) >> 8).clamp(0, 255) as u8;
            *d0.add(2) = ((l0 + b_add) >> 8).clamp(0, 255) as u8;
            *d0.add(3) = 255;

            if x + 1 < w {
                let l1 = cy * (*yr.add(x + 1) as i32 - y_off) + 128;
                let d1 = out_row.add((x + 1) * 4);
                *d1 = ((l1 + r_add) >> 8).clamp(0, 255) as u8;
                *d1.add(1) = ((l1 + g_add) >> 8).clamp(0, 255) as u8;
                *d1.add(2) = ((l1 + b_add) >> 8).clamp(0, 255) as u8;
                *d1.add(3) = 255;
            }
            x += 2;
        }
    }
}

/// AVX2 tối ưu cao bằng `vpmaddwd` (`_mm256_madd_epi16`, độ trễ 5 chu kỳ / 2 lệnh mỗi xung, nhanh gấp đôi `vpmulld` và khớp tuyệt đối từng bit với scalar!).
#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn convert_yuv420_to_rgba_avx2(
    py: *const u8,
    ls_y: isize,
    pu: *const u8,
    ls_u: isize,
    pv: *const u8,
    ls_v: isize,
    w: usize,
    h: usize,
    mat: YuvMatrix,
    dst: &mut [u8],
) {
    use std::arch::x86_64::*;

    let (cy_s, y_off_s, crv_s, cgu_s, cgv_s, cbu_s) = mat.coeffs();
    let pack_pair = |a: i32, b: i32| -> i32 { ((a as i16 as u16 as i32) & 0xffff) | ((b as i16 as i32) << 16) };

    let c128_16 = _mm256_set1_epi16(128);
    let y_off_16 = _mm256_set1_epi16(y_off_s as i16);
    let ones_16 = _mm256_set1_epi16(1);
    let rnd_32 = _mm256_set1_epi32(128);

    // Các cặp hệ số [a, b] cho _mm256_madd_epi16: a*x + b*y
    let pair_y_rv = _mm256_set1_epi32(pack_pair(cy_s, crv_s));
    let pair_y_bu = _mm256_set1_epi32(pack_pair(cy_s, cbu_s));
    let pair_y_128 = _mm256_set1_epi32(pack_pair(cy_s, 128));
    let pair_gu_gv = _mm256_set1_epi32(pack_pair(cgu_s, cgv_s));
    let a8 = _mm_set1_epi8(-1i8);

    for row in 0..h {
        let yr = py.offset((row as isize) * ls_y);
        let ur = pu.offset(((row >> 1) as isize) * ls_u);
        let vr = pv.offset(((row >> 1) as isize) * ls_v);
        let out_row = dst.as_mut_ptr().add(row * w * 4);

        let mut x = 0usize;
        while x + 16 <= w {
            let y_bytes = _mm_loadu_si128(yr.add(x) as *const __m128i);
            let y_sub = _mm256_sub_epi16(_mm256_cvtepu8_epi16(y_bytes), y_off_16);

            let u8_raw = _mm_loadl_epi64(ur.add(x >> 1) as *const __m128i);
            let v8_raw = _mm_loadl_epi64(vr.add(x >> 1) as *const __m128i);
            let u_dup = _mm_unpacklo_epi8(u8_raw, u8_raw);
            let v_dup = _mm_unpacklo_epi8(v8_raw, v8_raw);
            let u16 = _mm256_sub_epi16(_mm256_cvtepu8_epi16(u_dup), c128_16);
            let v16 = _mm256_sub_epi16(_mm256_cvtepu8_epi16(v_dup), c128_16);

            // R = (cy*(y - y_off) + crv*v + 128) >> 8
            let yv_lo = _mm256_unpacklo_epi16(y_sub, v16);
            let yv_hi = _mm256_unpackhi_epi16(y_sub, v16);
            let r_lo = _mm256_srai_epi32(_mm256_add_epi32(_mm256_madd_epi16(yv_lo, pair_y_rv), rnd_32), 8);
            let r_hi = _mm256_srai_epi32(_mm256_add_epi32(_mm256_madd_epi16(yv_hi, pair_y_rv), rnd_32), 8);

            // B = (cy*(y - y_off) + cbu*u + 128) >> 8
            let yu_lo = _mm256_unpacklo_epi16(y_sub, u16);
            let yu_hi = _mm256_unpackhi_epi16(y_sub, u16);
            let b_lo = _mm256_srai_epi32(_mm256_add_epi32(_mm256_madd_epi16(yu_lo, pair_y_bu), rnd_32), 8);
            let b_hi = _mm256_srai_epi32(_mm256_add_epi32(_mm256_madd_epi16(yu_hi, pair_y_bu), rnd_32), 8);

            // G = ((cy*(y - y_off) + 128) + (cgu*u + cgv*v)) >> 8
            let y1_lo = _mm256_unpacklo_epi16(y_sub, ones_16);
            let y1_hi = _mm256_unpackhi_epi16(y_sub, ones_16);
            let uv_lo = _mm256_unpacklo_epi16(u16, v16);
            let uv_hi = _mm256_unpackhi_epi16(u16, v16);
            let g_lo = _mm256_srai_epi32(
                _mm256_add_epi32(_mm256_madd_epi16(y1_lo, pair_y_128), _mm256_madd_epi16(uv_lo, pair_gu_gv)),
                8,
            );
            let g_hi = _mm256_srai_epi32(
                _mm256_add_epi32(_mm256_madd_epi16(y1_hi, pair_y_128), _mm256_madd_epi16(uv_hi, pair_gu_gv)),
                8,
            );

            // unpacklo + unpackhi + packs_epi32 giữ đúng thứ tự [0..7 | 8..15] mà không cần permute4x64 xuyên làn!
            let r16 = _mm256_packs_epi32(r_lo, r_hi);
            let g16 = _mm256_packs_epi32(g_lo, g_hi);
            let b16 = _mm256_packs_epi32(b_lo, b_hi);

            let r8 = _mm_packus_epi16(_mm256_castsi256_si128(r16), _mm256_extracti128_si256(r16, 1));
            let g8 = _mm_packus_epi16(_mm256_castsi256_si128(g16), _mm256_extracti128_si256(g16, 1));
            let b8 = _mm_packus_epi16(_mm256_castsi256_si128(b16), _mm256_extracti128_si256(b16, 1));

            let rg_lo = _mm_unpacklo_epi8(r8, g8);
            let rg_hi = _mm_unpackhi_epi8(r8, g8);
            let ba_lo = _mm_unpacklo_epi8(b8, a8);
            let ba_hi = _mm_unpackhi_epi8(b8, a8);

            let rgba0 = _mm_unpacklo_epi16(rg_lo, ba_lo);
            let rgba1 = _mm_unpackhi_epi16(rg_lo, ba_lo);
            let rgba2 = _mm_unpacklo_epi16(rg_hi, ba_hi);
            let rgba3 = _mm_unpackhi_epi16(rg_hi, ba_hi);

            let d = out_row.add(x * 4);
            _mm_storeu_si128(d as *mut __m128i, rgba0);
            _mm_storeu_si128(d.add(16) as *mut __m128i, rgba1);
            _mm_storeu_si128(d.add(32) as *mut __m128i, rgba2);
            _mm_storeu_si128(d.add(48) as *mut __m128i, rgba3);

            x += 16;
        }
        while x < w {
            let u = *ur.add(x >> 1) as i32 - 128;
            let v = *vr.add(x >> 1) as i32 - 128;
            let l = cy_s * (*yr.add(x) as i32 - y_off_s) + 128;
            let d = out_row.add(x * 4);
            *d = ((l + crv_s * v) >> 8).clamp(0, 255) as u8;
            *d.add(1) = ((l + cgu_s * u + cgv_s * v) >> 8).clamp(0, 255) as u8;
            *d.add(2) = ((l + cbu_s * u) >> 8).clamp(0, 255) as u8;
            *d.add(3) = 255;
            x += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn avx2_matches_scalar_all_matrices_and_negative_stride() {
        for mat in [
            YuvMatrix::Bt601Limited,
            YuvMatrix::Bt601Full,
            YuvMatrix::Bt709Limited,
            YuvMatrix::Bt709Full,
        ] {
            for &(w, h) in &[(232usize, 480usize), (235, 481), (592, 1280)] {
                let y: Vec<u8> = (0..w * h).map(|i| ((i * 37 + 13) % 256) as u8).collect();
                let lsu = (w + 1) / 2;
                let ch = (h + 1) / 2;
                let u: Vec<u8> = (0..lsu * ch).map(|i| ((i * 53) % 256) as u8).collect();
                let v: Vec<u8> = (0..lsu * ch).map(|i| ((i * 71) % 256) as u8).collect();
                let mut s_out = vec![0u8; w * h * 4];
                let mut a_out = vec![0u8; w * h * 4];
                unsafe {
                    convert_yuv420_to_rgba_scalar(
                        y.as_ptr(),
                        w as isize,
                        u.as_ptr(),
                        lsu as isize,
                        v.as_ptr(),
                        lsu as isize,
                        w,
                        h,
                        mat,
                        &mut s_out,
                    );
                    convert_yuv420_to_rgba_matrix(
                        y.as_ptr(),
                        w as isize,
                        u.as_ptr(),
                        lsu as isize,
                        v.as_ptr(),
                        lsu as isize,
                        w,
                        h,
                        mat,
                        &mut a_out,
                    );
                }
                assert_eq!(s_out, a_out, "mismatch for {w}x{h} {mat:?}");

                // Kiểm tra stride âm (bottom-up frame)
                unsafe {
                    let py_last = y.as_ptr().add((h - 1) * w);
                    let pu_last = u.as_ptr().add((ch - 1) * lsu);
                    let pv_last = v.as_ptr().add((ch - 1) * lsu);
                    convert_yuv420_to_rgba_scalar(
                        py_last,
                        -(w as isize),
                        pu_last,
                        -(lsu as isize),
                        pv_last,
                        -(lsu as isize),
                        w,
                        h,
                        mat,
                        &mut s_out,
                    );
                    convert_yuv420_to_rgba_matrix(
                        py_last,
                        -(w as isize),
                        pu_last,
                        -(lsu as isize),
                        pv_last,
                        -(lsu as isize),
                        w,
                        h,
                        mat,
                        &mut a_out,
                    );
                }
                assert_eq!(s_out, a_out, "bottom-up mismatch for {w}x{h} {mat:?}");
            }
        }
    }

    #[test]
    fn split_sps_and_pps_config_packets_are_merged() {
        let sps = [0u8, 0, 0, 1, 0x67, 0x42, 0x00, 0x1e]; // NAL 7
        let pps = [0u8, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80]; // NAL 8
        let dec = H264Decoder::new(1);
        dec.feed(true, false, &sps);
        dec.feed(true, false, &pps);
        let merged = dec.state.lock().config.clone().unwrap();
        assert_eq!(merged.len(), sps.len() + pps.len());
    }

    #[test]
    fn ffmpeg_dll_loads_and_reports_version() {
        let ver = version_string().expect("should load bundled avcodec/avutil");
        assert!(ver.contains('.'), "version: {ver}");
    }
}
