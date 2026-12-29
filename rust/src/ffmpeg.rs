use std::ffi::{c_char, c_int, c_uint, c_void, CString};
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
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

#[allow(non_snake_case)]
struct FfmpegApi {
    avcodec_version: unsafe extern "C" fn() -> c_uint,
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
        // Nạp swresample nếu có (avcodec phụ thuộc nó)
        if let Some(swr) = find_dll(&dir, "swresample-") {
            let w = to_wide(&swr.to_string_lossy());
            let _ = LoadLibraryExW(w.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH);
        }
        let wu = to_wide(&avutil_path.to_string_lossy());
        let h_util = LoadLibraryExW(wu.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH);
        if h_util.is_null() {
            return Err(format!("Không nạp được {}", avutil_path.display()));
        }
        let wc = to_wide(&avcodec_path.to_string_lossy());
        let h_codec = LoadLibraryExW(wc.as_ptr(), null_mut(), LOAD_WITH_ALTERED_SEARCH_PATH);
        if h_codec.is_null() {
            return Err(format!("Không nạp được {}", avcodec_path.display()));
        }
        Ok(FfmpegApi {
            avcodec_version: load_sym(h_codec, b"avcodec_version\0")?,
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
        })
    })
    .as_ref()
    .map_err(|e| e.clone())
}

pub fn version_string() -> Result<String, String> {
    let f = api()?;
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

struct FrameInner {
    front: Vec<u8>,
    back: Vec<u8>,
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
                back: Vec::new(),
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
            // thu hồi bộ đệm cũ nếu chênh lệch kích thước để không giữ RAM thừa
            if g.back.capacity() > need * 2 {
                g.back = Vec::new();
            }
        }
        if wb.capacity() > need * 2 {
            wb.shrink_to(need);
        }
        self.frames.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// Nếu có khung mới, gọi `f(rgba_bytes, w, h)` và xoá cờ dirty.
    pub fn try_take<F: FnOnce(&[u8], u32, u32)>(&self, f: F) -> bool {
        let mut g = self.inner.lock();
        if !g.dirty || g.front.is_empty() {
            return false;
        }
        g.dirty = false;
        let (w, h) = (g.front_w, g.front_h);
        f(&g.front, w, h);
        true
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
            g.back = Vec::new();
            g.dirty = false;
        }
        *self.write_buf.lock() = Vec::new();
    }
}

struct DecState {
    codec: *mut c_void,
    ctx: *mut c_void,
    pkt: *mut c_void,
    frame: *mut c_void,
    threads: u32,
    config: Option<Vec<u8>>,
    wait_key: bool,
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
        if !self.ctx.is_null() {
            return Ok(());
        }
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
            self.ctx = ctx;
            self.pkt = (f.av_packet_alloc)();
            self.frame = (f.av_frame_alloc)();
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
    parked: AtomicBool,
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
                disposed: false,
                error: None,
            }),
            output: Arc::new(FrameBuffer::new()),
            need_keyframe: Mutex::new(None),
            parked: AtomicBool::new(true),
        }
    }

    pub fn set_need_keyframe<F: Fn() + Send + Sync + 'static>(&self, cb: F) {
        *self.need_keyframe.lock() = Some(Box::new(cb));
    }

    pub fn resume(&self) {
        self.state.lock().wait_key = true;
    }

    /// Giải phóng bộ ngữ cảnh FFmpeg (~5–7 MB DPB H.264 mỗi máy) khi ô cuộn ra ngoài vùng nhìn / tạm dừng / đang ẩn khi phóng to.
    /// Giữ lại gói SPS/PPS (`config`), khi ô hiện lại sẽ tự mở lại ngay ở keyframe kế tiếp!
    pub fn park(&self) {
        if !self.parked.swap(true, Ordering::Relaxed) {
            let mut st = self.state.lock();
            st.free_ctx();
            st.wait_key = true;
            drop(st);
            self.output.shrink_buffers();
        }
    }

    pub fn dispose(&self) {
        let mut st = self.state.lock();
        st.disposed = true;
        st.free_ctx();
        drop(st);
        self.output.shrink_buffers();
    }

    pub fn feed(&self, is_config: bool, is_key: bool, data: &[u8]) {
        let mut ask_kf = false;
        {
            let mut st = self.state.lock();
            if st.disposed {
                return;
            }
            if is_config {
                st.config = Some(data.to_vec());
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
            self.parked.store(false, Ordering::Relaxed);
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
            let size = extra + data.len();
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
                let r = (f.avcodec_send_packet)(st.ctx, st.pkt);
                (f.av_packet_unref)(st.pkt);
                if r < 0 && r != EAGAIN {
                    st.error = Some(format!("send_packet {r}"));
                    (f.avcodec_flush_buffers)(st.ctx);
                    st.wait_key = true;
                    ask_kf = true;
                } else {
                    while (f.avcodec_receive_frame)(st.ctx, st.frame) == 0 {
                        let fr = st.frame;
                        let w = frame_width(fr);
                        let h = frame_height(fr);
                        let fmt = frame_format(fr);
                        let ls0 = frame_linesize(fr, 0);
                        let ls1 = frame_linesize(fr, 1);
                        let ls2 = frame_linesize(fr, 2);
                        if w > 0 && h > 0 && w <= 8192 && h <= 8192 && ls0 >= w && (fmt == 0 || fmt == 12) {
                            let py = frame_data(fr, 0);
                            let pu = frame_data(fr, 1);
                            let pv = frame_data(fr, 2);
                            let full = fmt == 12;
                            self.output.write_with(w as u32, h as u32, |dst| {
                                convert_yuv420_to_rgba(
                                    py, ls0 as usize,
                                    pu, ls1 as usize,
                                    pv, ls2 as usize,
                                    w as usize, h as usize,
                                    full, dst,
                                );
                                true
                            });
                        } else {
                            st.error = Some(format!("khung không hỗ trợ ({w}x{h} fmt {fmt})"));
                        }
                        (f.av_frame_unref)(fr);
                    }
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

/// Đổi màu YUV420p (dải 16..235) hoặc YUVJ420p (dải đầy đủ 0..255) sang RGBA8 bằng AVX2 SIMD (tự động fallback scalar).
pub unsafe fn convert_yuv420_to_rgba(
    py: *const u8, ls_y: usize,
    pu: *const u8, ls_u: usize,
    pv: *const u8, ls_v: usize,
    w: usize, h: usize,
    full_range: bool,
    dst: &mut [u8],
) {
    #[cfg(target_arch = "x86_64")]
    {
        if std::is_x86_feature_detected!("avx2") {
            convert_yuv420_to_rgba_avx2(py, ls_y, pu, ls_u, pv, ls_v, w, h, full_range, dst);
            return;
        }
    }
    convert_yuv420_to_rgba_scalar(py, ls_y, pu, ls_u, pv, ls_v, w, h, full_range, dst);
}

pub unsafe fn convert_yuv420_to_rgba_scalar(
    py: *const u8, ls_y: usize,
    pu: *const u8, ls_u: usize,
    pv: *const u8, ls_v: usize,
    w: usize, h: usize,
    full: bool,
    dst: &mut [u8],
) {
    let (cy, y_off, crv, cgu, cgv, cbu) = if full {
        (256i32, 0i32, 359i32, -88i32, -183i32, 454i32)
    } else {
        (298i32, 16i32, 409i32, -100i32, -208i32, 516i32)
    };
    for row in 0..h {
        let yr = py.add(row * ls_y);
        let ur = pu.add((row >> 1) * ls_u);
        let vr = pv.add((row >> 1) * ls_v);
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

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "avx2")]
unsafe fn convert_yuv420_to_rgba_avx2(
    py: *const u8, ls_y: usize,
    pu: *const u8, ls_u: usize,
    pv: *const u8, ls_v: usize,
    w: usize, h: usize,
    full: bool,
    dst: &mut [u8],
) {
    use std::arch::x86_64::*;

    let (cy_s, y_off_s, crv_s, cgu_s, cgv_s, cbu_s) = if full {
        (256i32, 0i32, 359i32, -88i32, -183i32, 454i32)
    } else {
        (298i32, 16i32, 409i32, -100i32, -208i32, 516i32)
    };

    let c128_16 = _mm256_set1_epi16(128);
    let y_off_32 = _mm256_set1_epi32(y_off_s);
    let cy_32 = _mm256_set1_epi32(cy_s);
    let crv_32 = _mm256_set1_epi32(crv_s);
    let cgu_32 = _mm256_set1_epi32(cgu_s);
    let cgv_32 = _mm256_set1_epi32(cgv_s);
    let cbu_32 = _mm256_set1_epi32(cbu_s);
    let rnd_32 = _mm256_set1_epi32(128);
    let a8 = _mm_set1_epi8(-1i8);

    for row in 0..h {
        let yr = py.add(row * ls_y);
        let ur = pu.add((row >> 1) * ls_u);
        let vr = pv.add((row >> 1) * ls_v);
        let out_row = dst.as_mut_ptr().add(row * w * 4);

        let mut x = 0usize;
        while x + 16 <= w {
            let y_bytes = _mm_loadu_si128(yr.add(x) as *const __m128i);
            let y16 = _mm256_cvtepu8_epi16(y_bytes);

            let u8_raw = _mm_loadl_epi64(ur.add(x >> 1) as *const __m128i);
            let v8_raw = _mm_loadl_epi64(vr.add(x >> 1) as *const __m128i);
            let u_dup = _mm_unpacklo_epi8(u8_raw, u8_raw);
            let v_dup = _mm_unpacklo_epi8(v8_raw, v8_raw);
            let u16 = _mm256_sub_epi16(_mm256_cvtepu8_epi16(u_dup), c128_16);
            let v16 = _mm256_sub_epi16(_mm256_cvtepu8_epi16(v_dup), c128_16);

            let y_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(y16));
            let y_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256(y16, 1));
            let u_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(u16));
            let u_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256(u16, 1));
            let v_lo = _mm256_cvtepi16_epi32(_mm256_castsi256_si128(v16));
            let v_hi = _mm256_cvtepi16_epi32(_mm256_extracti128_si256(v16, 1));

            let l_lo = _mm256_add_epi32(_mm256_mullo_epi32(_mm256_sub_epi32(y_lo, y_off_32), cy_32), rnd_32);
            let l_hi = _mm256_add_epi32(_mm256_mullo_epi32(_mm256_sub_epi32(y_hi, y_off_32), cy_32), rnd_32);

            let r_lo = _mm256_srai_epi32(_mm256_add_epi32(l_lo, _mm256_mullo_epi32(v_lo, crv_32)), 8);
            let r_hi = _mm256_srai_epi32(_mm256_add_epi32(l_hi, _mm256_mullo_epi32(v_hi, crv_32)), 8);
            let g_lo = _mm256_srai_epi32(
                _mm256_add_epi32(
                    l_lo,
                    _mm256_add_epi32(_mm256_mullo_epi32(u_lo, cgu_32), _mm256_mullo_epi32(v_lo, cgv_32)),
                ),
                8,
            );
            let g_hi = _mm256_srai_epi32(
                _mm256_add_epi32(
                    l_hi,
                    _mm256_add_epi32(_mm256_mullo_epi32(u_hi, cgu_32), _mm256_mullo_epi32(v_hi, cgv_32)),
                ),
                8,
            );
            let b_lo = _mm256_srai_epi32(_mm256_add_epi32(l_lo, _mm256_mullo_epi32(u_lo, cbu_32)), 8);
            let b_hi = _mm256_srai_epi32(_mm256_add_epi32(l_hi, _mm256_mullo_epi32(u_hi, cbu_32)), 8);

            let r16 = _mm256_permute4x64_epi64(_mm256_packs_epi32(r_lo, r_hi), 0b11_01_10_00);
            let g16 = _mm256_permute4x64_epi64(_mm256_packs_epi32(g_lo, g_hi), 0b11_01_10_00);
            let b16 = _mm256_permute4x64_epi64(_mm256_packs_epi32(b_lo, b_hi), 0b11_01_10_00);

            let r8 = _mm_packus_epi16(_mm256_castsi256_si128(r16), _mm256_extracti128_si256(r16, 1));
            let g8 = _mm_packus_epi16(_mm256_castsi256_si128(g16), _mm256_extracti128_si256(g16, 1));
            let b8 = _mm_packus_epi16(_mm256_castsi256_si128(b16), _mm256_extracti128_si256(b16, 1));

            // Đóng gói thẳng thành [R, G, B, 255] cho egui::ColorImage (không cần đảo kênh trên CPU!)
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
    fn avx2_matches_scalar_both_ranges() {
        for &(w, h, full) in &[(232usize, 480usize, false), (235, 481, true), (592, 1280, false)] {
            let y: Vec<u8> = (0..w * h).map(|i| ((i * 37 + 13) % 256) as u8).collect();
            let u: Vec<u8> = (0..((w + 1) / 2) * ((h + 1) / 2)).map(|i| ((i * 53) % 256) as u8).collect();
            let v: Vec<u8> = (0..((w + 1) / 2) * ((h + 1) / 2)).map(|i| ((i * 71) % 256) as u8).collect();
            let mut s_out = vec![0u8; w * h * 4];
            let mut a_out = vec![0u8; w * h * 4];
            let lsu = (w + 1) / 2;
            unsafe {
                convert_yuv420_to_rgba_scalar(y.as_ptr(), w, u.as_ptr(), lsu, v.as_ptr(), lsu, w, h, full, &mut s_out);
                convert_yuv420_to_rgba(y.as_ptr(), w, u.as_ptr(), lsu, v.as_ptr(), lsu, w, h, full, &mut a_out);
            }
            assert_eq!(s_out, a_out, "mismatch for {w}x{h} full={full}");
        }
    }

    #[test]
    fn ffmpeg_dll_loads_and_reports_version() {
        let ver = version_string().expect("should load bundled avcodec/avutil");
        assert!(ver.contains('.'), "version: {ver}");
    }
}
