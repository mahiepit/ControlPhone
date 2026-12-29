use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, Instant};

use parking_lot::Mutex;
use regex::Regex;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch};

use crate::adb;
use crate::win32::find_asset;

pub const SERVER_VERSION: &str = "5.0";
pub const SERVER_REMOTE: &str = "/data/local/tmp/controlphone-server.jar";
pub const CMDLINE_BUDGET: usize = 240;
const CMDLINE_PREFIX: &str = "app_process / com.genymobile.scrcpy.Server ";

pub fn truncate_utf8(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

#[allow(dead_code)]
pub mod msg {
    use std::sync::atomic::{AtomicI64, Ordering};

    pub const INJECT_KEYCODE: u8 = 0;
    pub const INJECT_TEXT: u8 = 1;
    pub const INJECT_TOUCH: u8 = 2;
    pub const INJECT_SCROLL: u8 = 3;
    pub const BACK_OR_SCREEN_ON: u8 = 4;
    pub const EXPAND_NOTIFICATION_PANEL: u8 = 5;
    pub const EXPAND_SETTINGS_PANEL: u8 = 6;
    pub const COLLAPSE_PANELS: u8 = 7;
    pub const GET_CLIPBOARD: u8 = 8;
    pub const SET_CLIPBOARD: u8 = 9;
    pub const SET_DISPLAY_POWER: u8 = 10;
    pub const ROTATE_DEVICE: u8 = 11;
    pub const START_APP: u8 = 16;
    pub const RESET_VIDEO: u8 = 17;

    pub const POINTER_ID_GENERIC_FINGER: i64 = -2;
    pub const ACTION_DOWN: u8 = 0;
    pub const ACTION_UP: u8 = 1;
    pub const ACTION_MOVE: u8 = 2;

    /// Giới hạn an toàn dưới ngưỡng 262.130 byte của ControlMessageReader trong scrcpy-server v5.0.
    pub const MAX_CLIPBOARD_BYTES: usize = 250_000;
    pub const MAX_TEXT_BYTES: usize = 300;

    static CLIP_SEQ: AtomicI64 = AtomicI64::new(1);

    pub fn keycode(action: u8, code: i32, repeat: i32, meta: i32) -> Vec<u8> {
        let mut b = Vec::with_capacity(14);
        b.push(INJECT_KEYCODE);
        b.push(action);
        b.extend_from_slice(&code.to_be_bytes());
        b.extend_from_slice(&repeat.to_be_bytes());
        b.extend_from_slice(&meta.to_be_bytes());
        b
    }

    pub fn text(s: &str) -> Vec<u8> {
        let body = super::truncate_utf8(s, MAX_TEXT_BYTES).as_bytes();
        let mut b = Vec::with_capacity(5 + body.len());
        b.push(INJECT_TEXT);
        b.extend_from_slice(&(body.len() as u32).to_be_bytes());
        b.extend_from_slice(body);
        b
    }

    pub fn touch(
        action: u8,
        pointer_id: i64,
        x: i32,
        y: i32,
        w: u16,
        h: u16,
        pressure: f32,
    ) -> Vec<u8> {
        let mut b = vec![0u8; 32];
        b[0] = INJECT_TOUCH;
        b[1] = action;
        b[2..10].copy_from_slice(&pointer_id.to_be_bytes());
        b[10..14].copy_from_slice(&x.to_be_bytes());
        b[14..18].copy_from_slice(&y.to_be_bytes());
        b[18..20].copy_from_slice(&w.to_be_bytes());
        b[20..22].copy_from_slice(&h.to_be_bytes());
        let p = if pressure >= 1.0 {
            0xffffu16
        } else if pressure <= 0.0 {
            0u16
        } else {
            (pressure * 65536.0).round().clamp(0.0, 65535.0) as u16
        };
        b[22..24].copy_from_slice(&p.to_be_bytes());
        b
    }

    fn to_i16_fixed(v: f32) -> i16 {
        let f = (v / 16.0).clamp(-1.0, 1.0);
        (f * 32768.0).round().clamp(-32768.0, 32767.0) as i16
    }

    pub fn scroll(x: i32, y: i32, w: u16, h: u16, h_scroll: f32, v_scroll: f32) -> Vec<u8> {
        let mut b = vec![0u8; 21];
        b[0] = INJECT_SCROLL;
        b[1..5].copy_from_slice(&x.to_be_bytes());
        b[5..9].copy_from_slice(&y.to_be_bytes());
        b[9..11].copy_from_slice(&w.to_be_bytes());
        b[11..13].copy_from_slice(&h.to_be_bytes());
        b[13..15].copy_from_slice(&to_i16_fixed(h_scroll).to_be_bytes());
        b[15..17].copy_from_slice(&to_i16_fixed(v_scroll).to_be_bytes());
        b
    }

    pub fn empty(t: u8) -> Vec<u8> {
        vec![t]
    }

    pub fn back_or_screen_on(action: u8) -> Vec<u8> {
        vec![BACK_OR_SCREEN_ON, action]
    }

    pub fn get_clipboard(copy_key: u8) -> Vec<u8> {
        vec![GET_CLIPBOARD, copy_key]
    }

    pub fn start_app(name: &str) -> Vec<u8> {
        let safe = super::truncate_utf8(name, 255);
        let raw = safe.as_bytes();
        let mut b = Vec::with_capacity(2 + raw.len());
        b.push(START_APP);
        b.push(raw.len() as u8);
        b.extend_from_slice(raw);
        b
    }

    pub fn display_power(on: bool) -> Vec<u8> {
        vec![SET_DISPLAY_POWER, if on { 1 } else { 0 }]
    }

    pub fn set_clipboard(s: &str, paste: bool) -> Vec<u8> {
        let body = super::truncate_utf8(s, MAX_CLIPBOARD_BYTES).as_bytes();
        let seq = CLIP_SEQ.fetch_add(1, Ordering::Relaxed);
        let mut b = Vec::with_capacity(14 + body.len());
        b.push(SET_CLIPBOARD);
        b.extend_from_slice(&seq.to_be_bytes());
        b.push(if paste { 1 } else { 0 });
        b.extend_from_slice(&(body.len() as u32).to_be_bytes());
        b.extend_from_slice(body);
        b
    }
}

#[allow(dead_code)]
pub mod key {
    pub const HOME: i32 = 3;
    pub const BACK: i32 = 4;
    pub const VOLUME_UP: i32 = 24;
    pub const VOLUME_DOWN: i32 = 25;
    pub const POWER: i32 = 26;
    pub const ENTER: i32 = 66;
    pub const DEL: i32 = 67;
    pub const MENU: i32 = 82;
    pub const ESCAPE: i32 = 111;
    pub const FORWARD_DEL: i32 = 112;
    pub const APP_SWITCH: i32 = 187;
    pub const SLEEP: i32 = 223;
    pub const WAKEUP: i32 = 224;
}

#[derive(Clone, Debug)]
pub struct ScrcpyOptions {
    pub max_size: u32,
    pub bit_rate: u32,
    pub max_fps: u32,
    pub power_on: bool,
    pub stay_awake: bool,
    pub video: bool,
    pub encoder: Option<String>,
    pub prefer_hardware: bool,
    pub codec_options: bool,
}

impl Default for ScrcpyOptions {
    fn default() -> Self {
        Self {
            max_size: 480,
            bit_rate: 600_000,
            max_fps: 15,
            power_on: true,
            stay_awake: false,
            video: true,
            encoder: None,
            prefer_hardware: true,
            codec_options: true,
        }
    }
}

static EPOCH: OnceLock<Instant> = OnceLock::new();
pub fn now_ms() -> u64 {
    EPOCH.get_or_init(Instant::now).elapsed().as_millis() as u64
}

fn server_local() -> PathBuf {
    static PATH: OnceLock<PathBuf> = OnceLock::new();
    PATH.get_or_init(|| {
        find_asset(&[
            "scrcpy-server",
            "scrcpy/scrcpy-server",
            "vendor/scrcpy-win64-v5.0/scrcpy-server",
        ])
        .unwrap_or_else(|| PathBuf::from("scrcpy-server"))
    })
    .clone()
}

static PUSHED: OnceLock<Mutex<HashMap<String, bool>>> = OnceLock::new();
static PUSH_GATES: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
static ENC_GATES: OnceLock<Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>> = OnceLock::new();
static HW_ENCODERS: OnceLock<Mutex<HashMap<String, Option<String>>>> = OnceLock::new();
static DEFAULT_ENCODERS: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
static LIVE_SESSIONS: OnceLock<Mutex<Vec<Weak<ScrcpySession>>>> = OnceLock::new();
static KEEPALIVE_STARTED: AtomicBool = AtomicBool::new(false);

fn pushed_map() -> &'static Mutex<HashMap<String, bool>> {
    PUSHED.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn forget_pushed(addr: &str) {
    pushed_map().lock().remove(addr);
    if let Some(m) = PUSH_GATES.get() {
        m.lock().remove(addr);
    }
    if let Some(m) = ENC_GATES.get() {
        m.lock().remove(addr);
    }
}

async fn ensure_server_pushed(addr: &str) -> Result<(), String> {
    if pushed_map().lock().get(addr).copied().unwrap_or(false) {
        return Ok(());
    }
    let gate = {
        let map = PUSH_GATES.get_or_init(|| Mutex::new(HashMap::new()));
        map.lock()
            .entry(addr.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    };
    let _guard = gate.lock().await;
    if pushed_map().lock().get(addr).copied().unwrap_or(false) {
        return Ok(());
    }

    let local = server_local();
    let local_size = std::fs::metadata(&local)
        .map(|m| m.len() as i64)
        .unwrap_or(-1);
    if local_size <= 0 {
        return Err(format!("Không thấy {}", local.display()));
    }

    let mut remote_size = -1i64;
    // Chỉ xoá các tệp tạm controlphone-*.jar đã cũ (> 5 phút) nếu có, không bao giờ xoá jar của phiên anh em đang mở cùng lúc!
    if let Ok(o) = adb::shell(
        addr,
        &format!(
            "find /data/local/tmp -maxdepth 1 -name 'controlphone-????????.jar' -mmin +5 -delete 2>/dev/null; \
             stat -c %s {SERVER_REMOTE} 2>/dev/null"
        ),
        8000,
    )
    .await
    {
        remote_size = o.trim().parse::<i64>().unwrap_or(-1);
    }

    if remote_size != local_size {
        let tmp_remote = format!("{SERVER_REMOTE}.tmp.{}", std::process::id());
        let mut args = adb::sel(addr);
        args.extend([
            "push".to_string(),
            local.to_string_lossy().into_owned(),
            tmp_remote.clone(),
        ]);
        let (code, out) = adb::run_adb(&args, 60_000, None).await;
        if code != 0 {
            return Err(format!("Không push được scrcpy-server: {out}"));
        }
        let _ = adb::shell(addr, &format!("mv -f {tmp_remote} {SERVER_REMOTE}"), 8000).await?;
    }
    pushed_map().lock().insert(addr.to_string(), true);
    Ok(())
}

pub fn is_software_encoder(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.starts_with("c2.android.") || lower.starts_with("omx.google.")
}

pub fn pick_hardware_encoder(listing: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| {
        Regex::new(r"--video-codec=h264\s+--video-encoder=(\S+)\s*(?:\((\w+)\))?").unwrap()
    });
    let mut fallback = None;
    for line in listing.lines() {
        if let Some(m) = re.captures(line) {
            let name = m.get(1)?.as_str();
            if is_software_encoder(name) {
                continue;
            }
            if m.get(2).map(|g| g.as_str()) == Some("hw") {
                return Some(name.to_string());
            }
            if fallback.is_none() {
                fallback = Some(name.to_string());
            }
        }
    }
    fallback
}

pub fn first_h264_encoder(listing: &str) -> Option<String> {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r"--video-codec=h264\s+--video-encoder=(\S+)").unwrap());
    re.captures(listing)
        .and_then(|c| c.get(1))
        .map(|m| m.as_str().to_string())
}

pub async fn hardware_encoder(addr: &str) -> Option<String> {
    let key = addr.to_string();
    let cache = HW_ENCODERS.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(v) = cache.lock().get(&key).cloned() {
        return v;
    }
    let gate = {
        let map = ENC_GATES.get_or_init(|| Mutex::new(HashMap::new()));
        map.lock()
            .entry(key.clone())
            .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
            .clone()
    };
    let _guard = gate.lock().await;
    if let Some(v) = cache.lock().get(&key).cloned() {
        return v;
    }

    ensure_server_pushed(addr).await.ok()?;
    let cmd = format!(
        "CLASSPATH={SERVER_REMOTE} app_process / com.genymobile.scrcpy.Server {SERVER_VERSION} list_encoders=true cleanup=false log_level=info 2>&1"
    );
    let o = adb::shell(addr, &cmd, 15_000).await.ok()?;
    // Chỉ lưu cache khi câu lệnh list_encoders thực sự trả về danh sách bộ mã hoá H.264 (không cache lỗi khởi động tạm thời!)
    if let Some(first) = first_h264_encoder(&o) {
        DEFAULT_ENCODERS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .insert(key.clone(), first);
        let picked = pick_hardware_encoder(&o);
        cache.lock().insert(key, picked.clone());
        picked
    } else {
        None
    }
}

/// Rút gọn tham số server vừa giới hạn 240 byte (tránh tràn bộ đệm stack ~256 byte trên Samsung S20+ Exynos).
pub fn build_args(
    o: &ScrcpyOptions,
    scid: &str,
    mut enc: Option<String>,
    default_enc: Option<&str>,
) -> (Vec<String>, Option<String>) {
    let mut codec_opts: Vec<&str> = if o.video && o.codec_options {
        vec![
            "i-frame-interval:int=20",
            "repeat-previous-frame-after:long=1000000",
        ]
    } else {
        Vec::new()
    };
    let mut log_level = true;
    let mut enc_arg = o.video && enc.is_some();

    let mk = |codec_opts: &[&str], log_level: bool, enc_arg: bool, enc: &Option<String>| {
        let mut a = vec![
            SERVER_VERSION.to_string(),
            format!("scid={scid}"),
            "audio=false".to_string(),
        ];
        if o.video {
            a.push(format!("max_size={}", o.max_size));
            a.push(format!("video_bit_rate={}", o.bit_rate));
            a.push(format!("max_fps={}", o.max_fps));
            if enc_arg {
                if let Some(e) = enc {
                    a.push(format!("video_encoder={e}"));
                }
            }
        } else {
            a.push("video=false".to_string());
            a.push("send_device_meta=false".to_string());
        }
        a.push("tunnel_forward=true".to_string());
        a.push("clipboard_autosync=false".to_string());
        if !o.power_on {
            a.push("power_on=false".to_string());
        }
        if o.stay_awake {
            a.push("stay_awake=true".to_string());
        }
        if log_level {
            a.push("log_level=info".to_string());
        }
        if !codec_opts.is_empty() {
            a.push(format!("video_codec_options={}", codec_opts.join(",")));
        }
        a
    };
    let fits = |a: &[String]| CMDLINE_PREFIX.len() + a.join(" ").len() + 1 <= CMDLINE_BUDGET;

    if !fits(&mk(&codec_opts, log_level, enc_arg, &enc)) {
        codec_opts.retain(|&x| x != "i-frame-interval:int=20");
    }
    if !fits(&mk(&codec_opts, log_level, enc_arg, &enc)) {
        log_level = false;
    }
    if !fits(&mk(&codec_opts, log_level, enc_arg, &enc))
        && enc_arg
        && enc.as_deref() == default_enc
    {
        enc_arg = false;
    }
    if !fits(&mk(&codec_opts, log_level, enc_arg, &enc)) {
        codec_opts.clear();
    }
    if !fits(&mk(&codec_opts, log_level, enc_arg, &enc)) && enc_arg {
        enc_arg = false;
        enc = None;
    }
    let args = mk(&codec_opts, log_level, enc_arg, &enc);
    (args, if o.video { enc } else { None })
}

fn is_touch(m: &[u8]) -> bool {
    m.len() == 32 && m[0] == msg::INJECT_TOUCH
}

/// Điểm di chuyển mà ngay sau đó trong cùng lô còn một điểm di chuyển mới hơn của cùng ngón -> bỏ được.
pub fn is_stale_move(batch: &[Vec<u8>], i: usize) -> bool {
    let m = &batch[i];
    if !is_touch(m) || m[1] != msg::ACTION_MOVE {
        return false;
    }
    let pid = &m[2..10];
    for n in &batch[i + 1..] {
        if is_touch(n) && &n[2..10] == pid {
            return n[1] == msg::ACTION_MOVE;
        }
    }
    false
}

fn ensure_keepalive_task() {
    if KEEPALIVE_STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_millis(1000));
        loop {
            tick.tick().await;
            let now = now_ms();
            let list = {
                let mut g = LIVE_SESSIONS
                    .get_or_init(|| Mutex::new(Vec::new()))
                    .lock();
                g.retain(|w| w.strong_count() > 0);
                g.iter().filter_map(|w| w.upgrade()).collect::<Vec<_>>()
            };
            for s in list {
                if s.is_running()
                    && now.saturating_sub(s.last_io.load(Ordering::Relaxed)) >= 900
                    && s.send(msg::text(""))
                {
                    s.keep_alives.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    });
}

#[derive(Default)]
pub struct ScrcpyCallbacks {
    /// Kiểm tra nhanh không khoá ngay trong `video_loop` trước khi chép gói & đẩy sang blocking pool!
    pub should_decode: Option<Box<dyn Fn(bool) -> bool + Send + Sync>>,
    pub on_packet: Option<Box<dyn Fn(bool, bool, &[u8]) + Send + Sync>>,
    pub on_size: Option<Box<dyn Fn(u32, u32) + Send + Sync>>,
    pub on_clipboard: Option<Box<dyn Fn(String) + Send + Sync>>,
    pub on_ended: Option<Box<dyn Fn(String) + Send + Sync>>,
}

pub struct ScrcpySession {
    pub addr: String,
    pub options: ScrcpyOptions,
    /// Đóng gói nguyên tử `(width << 32) | height` để khi xoay ngang/dọc không bao giờ đọc lệch `(new_w, old_h)`!
    size_wh: AtomicU64,
    running: AtomicBool,
    closed: AtomicBool,
    started: AtomicBool,
    disposed: AtomicBool,
    server_exited: AtomicBool,
    pub bytes_received: AtomicU64,
    pub packets_received: AtomicU64,
    pub keep_alives: AtomicU64,
    pub control_writes: AtomicU64,
    pub last_pts_us: AtomicI64,
    last_io: AtomicU64,
    last_reset_at: AtomicU64,
    pub device_name: Mutex<String>,
    used_encoder: Mutex<Option<String>>,
    cmdline: Mutex<String>,
    log_tail: Mutex<VecDeque<String>>,
    send_tx: Mutex<Option<mpsc::UnboundedSender<Vec<u8>>>>,
    should_decode: Option<Arc<dyn Fn(bool) -> bool + Send + Sync>>,
    on_packet: Option<Arc<dyn Fn(bool, bool, &[u8]) + Send + Sync>>,
    on_size: Option<Arc<dyn Fn(u32, u32) + Send + Sync>>,
    on_clipboard: Option<Arc<dyn Fn(String) + Send + Sync>>,
    on_ended: Mutex<Option<Box<dyn Fn(String) + Send + Sync>>>,
    close_tx: watch::Sender<bool>,
}

impl ScrcpySession {
    pub fn new(addr: String, options: ScrcpyOptions, callbacks: ScrcpyCallbacks) -> Arc<Self> {
        let (close_tx, _) = watch::channel(false);
        Arc::new(Self {
            addr,
            options,
            size_wh: AtomicU64::new(0),
            running: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            started: AtomicBool::new(false),
            disposed: AtomicBool::new(false),
            server_exited: AtomicBool::new(false),
            bytes_received: AtomicU64::new(0),
            packets_received: AtomicU64::new(0),
            keep_alives: AtomicU64::new(0),
            control_writes: AtomicU64::new(0),
            last_pts_us: AtomicI64::new(0),
            last_io: AtomicU64::new(now_ms()),
            last_reset_at: AtomicU64::new(0),
            device_name: Mutex::new(String::new()),
            used_encoder: Mutex::new(None),
            cmdline: Mutex::new(String::new()),
            log_tail: Mutex::new(VecDeque::with_capacity(32)),
            send_tx: Mutex::new(None),
            should_decode: callbacks.should_decode.map(Arc::from),
            on_packet: callbacks.on_packet.map(Arc::from),
            on_size: callbacks.on_size.map(Arc::from),
            on_clipboard: callbacks.on_clipboard.map(Arc::from),
            on_ended: Mutex::new(callbacks.on_ended),
            close_tx,
        })
    }

    pub fn dimensions(&self) -> (u32, u32) {
        let packed = self.size_wh.load(Ordering::Relaxed);
        ((packed >> 32) as u32, (packed & 0xffff_ffff) as u32)
    }

    pub fn set_dimensions(&self, w: u32, h: u32) {
        let packed = ((w as u64) << 32) | (h as u64);
        self.size_wh.store(packed, Ordering::Relaxed);
    }

    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Acquire)
    }
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
    pub fn was_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }
    pub fn is_disposed(&self) -> bool {
        self.disposed.load(Ordering::Acquire)
    }
    pub fn used_encoder(&self) -> Option<String> {
        self.used_encoder.lock().clone()
    }

    pub fn log_text(&self) -> String {
        let cmd = self.cmdline.lock().clone();
        let tail: Vec<String> = self.log_tail.lock().iter().cloned().collect();
        format!("$ {cmd}\n{}", tail.join("\n"))
    }

    pub async fn start(
        self: &Arc<Self>,
        on_launched: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<(), String> {
        ensure_keepalive_task();
        let res = self.start_core(on_launched).await;
        if let Err(e) = res {
            self.close_internal("start_failed", false);
            if self.is_disposed() {
                return Err("disposed".to_string());
            }
            return Err(e);
        }
        Ok(())
    }

    async fn start_core(
        self: &Arc<Self>,
        on_launched: Option<Box<dyn FnOnce() + Send>>,
    ) -> Result<(), String> {
        ensure_server_pushed(&self.addr).await?;
        if self.is_closed() {
            return Err("disposed".to_string());
        }
        let scid = format!("{:08x}", (rand_u32() & 0x7fff_ffff));
        let mut enc = self.options.encoder.clone();
        if enc.is_none() && self.options.video && self.options.prefer_hardware {
            enc = hardware_encoder(&self.addr).await;
        }
        if self.is_closed() {
            return Err("disposed".to_string());
        }
        let def_enc = DEFAULT_ENCODERS
            .get_or_init(|| Mutex::new(HashMap::new()))
            .lock()
            .get(&self.addr)
            .cloned();
        let (args, used_enc) = build_args(&self.options, &scid, enc, def_enc.as_deref());
        *self.used_encoder.lock() = used_enc;

        let jar = format!("/data/local/tmp/controlphone-{scid}.jar");
        let cmd = format!(
            "cp {SERVER_REMOTE} {jar} && CLASSPATH={jar} app_process / com.genymobile.scrcpy.Server {}",
            args.join(" ")
        );
        *self.cmdline.lock() = cmd.clone();

        let shell_sock = adb::open_service(Some(&self.addr), &format!("shell:{cmd}"), 30_000).await?;
        if let Some(cb) = on_launched {
            cb();
        }
        if self.is_closed() {
            return Err("disposed".to_string());
        }

        // Luồng đọc log server bất đồng bộ (watch channel level-triggered: đóng ngay lập tức kể cả khi dispose gọi sớm!)
        {
            let me = self.clone();
            let mut close_rx = self.close_tx.subscribe();
            tokio::spawn(async move {
                if !*close_rx.borrow() {
                    let mut reader = BufReader::new(shell_sock).lines();
                    loop {
                        tokio::select! {
                            _ = close_rx.changed() => break,
                            line = reader.next_line() => {
                                match line {
                                    Ok(Some(l)) => {
                                        let mut q = me.log_tail.lock();
                                        q.push_back(l);
                                        while q.len() > 30 { q.pop_front(); }
                                    }
                                    _ => break,
                                }
                            }
                        }
                    }
                }
                me.server_exited.store(true, Ordering::Release);
                me.close("server đã thoát");
            });
        }

        let sock_name = format!("localabstract:scrcpy_{scid}");
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut first_sock: Option<TcpStream> = None;
        let mut close_rx = self.close_tx.subscribe();
        for i in 0..100 {
            if self.is_closed() || *close_rx.borrow() || Instant::now() >= deadline {
                break;
            }
            let open_res = tokio::select! {
                _ = close_rx.changed() => break,
                r = adb::open_service(Some(&self.addr), &sock_name, 4000) => r,
            };
            if let Ok(mut s) = open_res {
                let mut one = [0u8; 1];
                let rd_one = tokio::select! {
                    _ = close_rx.changed() => break,
                    r = tokio::time::timeout(Duration::from_millis(3000), s.read(&mut one)) => r,
                };
                if let Ok(Ok(1)) = rd_one {
                    first_sock = Some(s);
                    break;
                }
            }
            let wait_ms = if i < 20 { 100 } else { 250 };
            tokio::select! {
                _ = close_rx.changed() => break,
                _ = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
            }
        }

        let Some(first) = first_sock else {
            if self.is_disposed() {
                return Err("disposed".to_string());
            }
            let tail: Vec<String> = self
                .log_tail
                .lock()
                .iter()
                .rev()
                .take(3)
                .cloned()
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let exited = self.server_exited.load(Ordering::Acquire);
            self.close("không kết nối được video");
            let prefix = if exited {
                "scrcpy-server đã thoát trước khi mở kết nối"
            } else {
                "scrcpy-server không mở kết nối (vẫn chạy nhưng không phản hồi)"
            };
            return Err(if tail.is_empty() {
                prefix.to_string()
            } else {
                format!("{prefix}: {}", tail.join(" | "))
            });
        };

        let (video_sock, control_sock) = if !self.options.video {
            self.refresh_screen_size().await;
            (None, first)
        } else {
            let ctl = tokio::select! {
                _ = close_rx.changed() => return Err("disposed".to_string()),
                r = adb::open_service(Some(&self.addr), &sock_name, 8000) => r?,
            };
            (Some(first), ctl)
        };

        if self.is_closed() {
            return Err("disposed".to_string());
        }

        let (ctl_rd, ctl_wr) = control_sock.into_split();
        let (tx, rx) = mpsc::unbounded_channel::<Vec<u8>>();
        *self.send_tx.lock() = Some(tx);

        self.running.store(true, Ordering::Release);
        self.started.store(true, Ordering::Release);
        if self.is_closed() {
            self.running.store(false, Ordering::Release);
            self.started.store(false, Ordering::Release);
            *self.send_tx.lock() = None;
            return Err("scrcpy-server đã thoát trước khi mở kết nối".to_string());
        }
        LIVE_SESSIONS
            .get_or_init(|| Mutex::new(Vec::new()))
            .lock()
            .push(Arc::downgrade(self));

        // Writer loop (gom lô lệnh chạm/phím)
        {
            let me = self.clone();
            tokio::spawn(async move {
                me.writer_loop(ctl_wr, rx).await;
            });
        }

        // Control reader loop (clipboard từ điện thoại)
        {
            let me = self.clone();
            tokio::spawn(async move {
                me.control_loop(ctl_rd).await;
            });
        }

        // Video loop
        if let Some(vs) = video_sock {
            let me = self.clone();
            tokio::spawn(async move {
                me.video_loop(vs).await;
            });
        }

        Ok(())
    }

    pub async fn refresh_screen_size(&self) {
        static RE_CUR: OnceLock<Regex> = OnceLock::new();
        static RE_OVR: OnceLock<Regex> = OnceLock::new();
        static RE_PHY: OnceLock<Regex> = OnceLock::new();
        let re_cur = RE_CUR.get_or_init(|| Regex::new(r"cur=(\d+)x(\d+)").unwrap());
        let re_ovr = RE_OVR.get_or_init(|| Regex::new(r"Override size:\s*(\d+)x(\d+)").unwrap());
        let re_phy = RE_PHY.get_or_init(|| Regex::new(r"Physical size:\s*(\d+)x(\d+)").unwrap());

        if let Ok(o) = adb::shell(
            &self.addr,
            "dumpsys window displays | grep -m1 -oE 'cur=[0-9]+x[0-9]+'; wm size",
            8000,
        )
        .await
        {
            let cap = re_cur
                .captures(&o)
                .or_else(|| re_ovr.captures(&o))
                .or_else(|| re_phy.captures(&o));
            if let Some(m) = cap {
                if let (Ok(w), Ok(h)) = (m[1].parse::<u32>(), m[2].parse::<u32>()) {
                    if w > 0 && h > 0 {
                        self.set_dimensions(w, h);
                    }
                }
            }
        }
        if self.dimensions().0 == 0 {
            self.set_dimensions(1080, 2220);
        }
    }

    async fn video_loop(self: Arc<Self>, sock: TcpStream) {
        let mut s = BufReader::with_capacity(64 * 1024, sock);
        let mut head = [0u8; 68];
        let mut close_rx = self.close_tx.subscribe();
        let ok = if *close_rx.borrow() {
            false
        } else {
            tokio::select! {
                _ = close_rx.changed() => false,
                r = s.read_exact(&mut head) => r.is_ok(),
            }
        };
        if !ok {
            self.close("video đóng");
            return;
        }
        let name_end = head[..64].iter().position(|&b| b == 0).unwrap_or(64);
        let dev_name = String::from_utf8_lossy(&head[..name_end]).trim().to_string();
        if !dev_name.is_empty() {
            *self.device_name.lock() = dev_name;
        }
        let codec = u32::from_be_bytes([head[64], head[65], head[66], head[67]]);
        if codec == 0 || codec == 1 {
            self.close("thiết bị từ chối luồng video");
            return;
        }

        let mut h12 = [0u8; 12];
        let mut pkt_buf: Vec<u8> = Vec::with_capacity(64 * 1024);

        while !self.is_closed() && !*close_rx.borrow() {
            let rd = tokio::select! {
                _ = close_rx.changed() => break,
                r = s.read_exact(&mut h12) => r,
            };
            if rd.is_err() {
                break;
            }
            let hi = u32::from_be_bytes([h12[0], h12[1], h12[2], h12[3]]);
            if (hi & 0x8000_0000) != 0 {
                let w = u32::from_be_bytes([h12[4], h12[5], h12[6], h12[7]]);
                let h = u32::from_be_bytes([h12[8], h12[9], h12[10], h12[11]]);
                if w > 0 && h > 0 {
                    self.set_dimensions(w, h);
                    if let Some(cb) = &self.on_size {
                        cb(w, h);
                    }
                }
                continue;
            }
            let size = u32::from_be_bytes([h12[8], h12[9], h12[10], h12[11]]) as usize;
            if size > 16 * 1024 * 1024 {
                break;
            }
            if size == 0 {
                continue;
            }
            if pkt_buf.len() < size {
                pkt_buf.resize(size, 0);
            }
            let rd_body = tokio::select! {
                _ = close_rx.changed() => break,
                r = s.read_exact(&mut pkt_buf[..size]) => r,
            };
            if rd_body.is_err() {
                break;
            }
            self.bytes_received
                .fetch_add((size + 12) as u64, Ordering::Relaxed);
            self.packets_received.fetch_add(1, Ordering::Relaxed);
            self.last_io.store(now_ms(), Ordering::Relaxed);
            let pts_raw = u64::from_be_bytes([
                h12[0], h12[1], h12[2], h12[3], h12[4], h12[5], h12[6], h12[7],
            ]);
            self.last_pts_us
                .store((pts_raw & 0x3FFF_FFFF_FFFF_FFFF) as i64, Ordering::Relaxed);

            let is_cfg = (hi & 0x4000_0000) != 0;
            let is_key = (hi & 0x2000_0000) != 0;

            // Ô bị cuộn khuất / thu nhỏ / đang ẩn khi phóng to: bỏ qua ngay tại đây (0 cấp phát Vec, 0 spawn_blocking, 0 khoá Mutex!)
            if let Some(pred) = &self.should_decode {
                if !pred(is_cfg) {
                    continue;
                }
            }

            if let Some(cb) = &self.on_packet {
                let cb = cb.clone();
                let moved_buf = std::mem::take(&mut pkt_buf);
                let res = tokio::task::spawn_blocking(move || {
                    cb(is_cfg, is_key, &moved_buf[..size]);
                    moved_buf
                })
                .await;
                match res {
                    Ok(returned) => pkt_buf = returned,
                    Err(_) => break,
                }
            }
        }
        self.close("video đóng");
    }

    async fn control_loop(self: Arc<Self>, sock: tokio::net::tcp::OwnedReadHalf) {
        let mut s = BufReader::new(sock);
        let mut h8 = [0u8; 8];
        let mut close_rx = self.close_tx.subscribe();
        while !self.is_closed() && !*close_rx.borrow() {
            let mut ty = [0u8; 1];
            let ok = tokio::select! {
                _ = close_rx.changed() => false,
                r = s.read_exact(&mut ty) => r.is_ok(),
            };
            if !ok {
                break;
            }
            self.last_io.store(now_ms(), Ordering::Relaxed);
            match ty[0] {
                0 => {
                    if s.read_exact(&mut h8[..4]).await.is_err() {
                        break;
                    }
                    let len = u32::from_be_bytes([h8[0], h8[1], h8[2], h8[3]]) as usize;
                    if len > 4 * 1024 * 1024 {
                        break;
                    }
                    let mut buf = vec![0u8; len];
                    if s.read_exact(&mut buf).await.is_err() {
                        break;
                    }
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if let Some(cb) = &self.on_clipboard {
                        cb(text);
                    }
                }
                1 => {
                    if s.read_exact(&mut h8).await.is_err() {
                        break;
                    }
                }
                2 => {
                    if s.read_exact(&mut h8[..4]).await.is_err() {
                        break;
                    }
                    let len = u16::from_be_bytes([h8[2], h8[3]]) as usize;
                    let mut buf = vec![0u8; len];
                    if s.read_exact(&mut buf).await.is_err() {
                        break;
                    }
                }
                _ => break,
            }
        }
        self.close("control đóng");
    }

    async fn writer_loop(
        self: Arc<Self>,
        mut wr: tokio::net::tcp::OwnedWriteHalf,
        mut rx: mpsc::UnboundedReceiver<Vec<u8>>,
    ) {
        let mut batch: Vec<Vec<u8>> = Vec::with_capacity(64);
        let mut buf: Vec<u8> = Vec::with_capacity(4096);
        let mut close_rx = self.close_tx.subscribe();
        while !*close_rx.borrow() {
            let first = tokio::select! {
                _ = close_rx.changed() => break,
                m = rx.recv() => match m {
                    Some(v) => v,
                    None => break,
                }
            };
            batch.clear();
            batch.push(first);
            while batch.len() < 1024 {
                match rx.try_recv() {
                    Ok(m) => batch.push(m),
                    Err(_) => break,
                }
            }
            buf.clear();
            for i in 0..batch.len() {
                if !is_stale_move(&batch, i) {
                    buf.extend_from_slice(&batch[i]);
                }
            }
            if wr.write_all(&buf).await.is_err() {
                self.close("control đóng");
                break;
            }
            self.control_writes.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn send(&self, m: Vec<u8>) -> bool {
        if !self.is_running() {
            return false;
        }
        let ok = self
            .send_tx
            .lock()
            .as_ref()
            .map(|tx| tx.send(m).is_ok())
            .unwrap_or(false);
        if ok {
            self.last_io.store(now_ms(), Ordering::Relaxed);
        }
        ok
    }

    pub fn request_key_frame(&self) {
        if !self.options.video {
            return;
        }
        let now = now_ms();
        let prev = self.last_reset_at.load(Ordering::Relaxed);
        if now.saturating_sub(prev) < 800 {
            return;
        }
        if self.send(msg::empty(msg::RESET_VIDEO)) {
            self.last_reset_at.store(now, Ordering::Relaxed);
        }
    }

    pub fn touch(&self, action: u8, nx: f64, ny: f64, pointer_id: i64) -> bool {
        if !nx.is_finite() || !ny.is_finite() {
            return false;
        }
        let (w, h) = self.dimensions();
        if w == 0 || h == 0 || w > 65535 || h > 65535 {
            return false;
        }
        let x = (nx.clamp(0.0, 1.0) * (w.saturating_sub(1) as f64)).round() as i32;
        let y = (ny.clamp(0.0, 1.0) * (h.saturating_sub(1) as f64)).round() as i32;
        let p = if action == msg::ACTION_UP { 0.0 } else { 1.0 };
        self.send(msg::touch(action, pointer_id, x, y, w as u16, h as u16, p))
    }

    pub fn scroll(&self, nx: f64, ny: f64, h_scroll: f32, v_scroll: f32) -> bool {
        if !nx.is_finite() || !ny.is_finite() || !h_scroll.is_finite() || !v_scroll.is_finite() {
            return false;
        }
        let (w, h) = self.dimensions();
        if w == 0 || h == 0 || w > 65535 || h > 65535 {
            return false;
        }
        let x = (nx.clamp(0.0, 1.0) * (w.saturating_sub(1) as f64)) as i32;
        let y = (ny.clamp(0.0, 1.0) * (h.saturating_sub(1) as f64)) as i32;
        self.send(msg::scroll(x, y, w as u16, h as u16, h_scroll, v_scroll))
    }

    pub fn key_press(&self, code: i32, meta: i32) {
        self.send(msg::keycode(0, code, 0, meta));
        self.send(msg::keycode(1, code, 0, meta));
    }

    /// Trả về `true` nếu đã gửi bằng `SET_CLIPBOARD(paste=true)` (để phím Enter/Tab ngay sau đó biết chờ 90ms cho Android dán xong!).
    pub fn type_text(&self, s: &str, paste: bool) -> bool {
        if s.is_empty() {
            return false;
        }
        let ascii = s.chars().all(|c| ('\x20'..='\x7e').contains(&c));
        if ascii && !paste && s.len() <= msg::MAX_TEXT_BYTES {
            self.send(msg::text(s));
            false
        } else {
            self.send(msg::set_clipboard(s, true));
            true
        }
    }

    fn close_internal(&self, reason: &str, fire_ended: bool) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.running.store(false, Ordering::Release);
        *self.send_tx.lock() = None;
        let _ = self.close_tx.send(true);
        if fire_ended {
            if let Some(cb) = self.on_ended.lock().take() {
                cb(reason.to_string());
            }
        }
    }

    pub fn close(&self, reason: &str) {
        self.close_internal(reason, true);
    }

    pub fn dispose(&self) {
        self.disposed.store(true, Ordering::Release);
        self.close("dừng");
    }
}

fn rand_u32() -> u32 {
    static SEED: OnceLock<AtomicU64> = OnceLock::new();
    let gen = SEED.get_or_init(|| {
        let init = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0x1234_5678_9abc_def0)
            ^ ((std::process::id() as u64) << 32);
        AtomicU64::new(init.max(1))
    });
    let mut x = gen
        .fetch_add(0x9E37_79B9_7F4A_7C15, Ordering::Relaxed)
        .wrapping_add(0x9E37_79B9_7F4A_7C15);
    x ^= x >> 12;
    x ^= x << 25;
    x ^= x >> 27;
    (x.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 32) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cmdline_budget_fits_worst_case_samsung() {
        let worst = ScrcpyOptions {
            max_size: 1280,
            bit_rate: 12_000_000,
            max_fps: 60,
            power_on: false,
            stay_awake: true,
            video: true,
            encoder: None,
            prefer_hardware: true,
            codec_options: true,
        };
        let (args, _) = build_args(
            &worst,
            "7fffffff",
            Some("c2.qti.avc.encoder.low_latency.secure".to_string()),
            Some("OMX.google.h264.encoder"),
        );
        let len = CMDLINE_PREFIX.len() + args.join(" ").len() + 1;
        assert!(len <= CMDLINE_BUDGET, "len={len}: {}", args.join(" "));
    }

    #[test]
    fn pick_hw_encoder_skips_google_and_c2_android() {
        let s9 = "  --video-codec=h264 --video-encoder=OMX.Exynos.AVC.Encoder (hw)\n\
                  --video-codec=h264 --video-encoder=c2.android.avc.encoder (sw)\n\
                  --video-codec=h264 --video-encoder=OMX.google.h264.encoder (sw)\n";
        assert_eq!(
            pick_hardware_encoder(s9).as_deref(),
            Some("OMX.Exynos.AVC.Encoder")
        );
    }

    #[test]
    fn stale_move_coalescing_preserves_down_up_and_order() {
        let t = |act: u8, pid: i64, x: i32| msg::touch(act, pid, x, 0, 1000, 2000, 1.0);
        let list = vec![
            t(msg::ACTION_DOWN, 1, 0),
            t(msg::ACTION_MOVE, 1, 10),
            t(msg::ACTION_MOVE, 1, 20),
            t(msg::ACTION_MOVE, 2, 5),
            msg::text("a"),
            t(msg::ACTION_MOVE, 1, 30),
            t(msg::ACTION_UP, 1, 30),
            t(msg::ACTION_MOVE, 2, 6),
            t(msg::ACTION_DOWN, 1, 40),
            t(msg::ACTION_MOVE, 1, 50),
        ];
        let kept: Vec<usize> = (0..list.len()).filter(|&i| !is_stale_move(&list, i)).collect();
        assert_eq!(kept, vec![0, 4, 5, 6, 7, 8, 9]);
    }

    #[test]
    fn utf8_truncation_and_clipboard_cap_are_safe() {
        let vi = "Xin chào Việt Nam ".repeat(20_000);
        let pkt = msg::set_clipboard(&vi, true);
        assert!(pkt.len() <= 14 + msg::MAX_CLIPBOARD_BYTES);
        let app = msg::start_app(&"Ứng dụng ".repeat(40));
        assert!(app.len() <= 257);
    }
}
