use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::Duration;

use chrono::Local;
use parking_lot::{Mutex, RwLock};
use regex::Regex;
use tokio::sync::Semaphore;

use crate::actions;
use crate::adb::{self, AdbDevice};
use crate::ffmpeg::{FrameBuffer, H264Decoder};
use crate::helpers::{self, TimedSlot};
use crate::recovery::RecoverySession;
use crate::scrcpy::{self, msg, now_ms, ScrcpyCallbacks, ScrcpyOptions, ScrcpySession};
use crate::store::{store, DeviceMeta};
use crate::tr;

static VID_SEQ: AtomicI32 = AtomicI32::new(1);

pub struct DeviceMutable {
    pub transports: BTreeMap<String, String>, // addr -> "usb" | "wifi"
    pub active_addr: Option<String>,
    pub model: String,
    pub manufacturer: String,
    pub android: String,
    pub sdk: i32,
    pub root: bool,
    pub android_id: String,
    pub battery: Option<i32>,
    pub charging: bool,
    pub temp: Option<f64>,
    pub ip: String,
    pub screen_on: Option<bool>,
    pub autoboot_target: bool,
    pub autoboot_ok: bool,
    pub status: String, // online | connecting | offline | unauthorized | error
    pub error: String,
    pub restart_delay_ms: u64,
    pub start_fails: u32,
    pub last_start_error: String,
    pub hq_fails: u32,
    pub probe_fails: u32,
    pub no_sw_encoder: bool,
    pub no_codec_options: bool,
    pub thumb: Option<Arc<ScrcpySession>>,
    pub prev_thumb: Option<Arc<ScrcpySession>>,
    pub hq: Option<Arc<ScrcpySession>>,
    pub boost: Option<Arc<ScrcpySession>>,
    pub thumb_decoder: Option<Arc<H264Decoder>>,
    pub hq_decoder: Option<Arc<H264Decoder>>,
    pub boost_decoder: Option<Arc<H264Decoder>>,
    pub recovery: Option<Arc<RecoverySession>>,
    pub boost_since: u64,
    pub boost_off_seq: u64,
    pub restart_seq: u64,
    pub watch_since: u64,
    pub watch_frames: u64,
    pub watch_kf: bool,
    pub watch_resets: u32,
    pub watching: bool,
}

pub struct PhoneDevice {
    pub id: String,
    pub vid: i32,
    pub pending: bool,
    pub inner: RwLock<DeviceMutable>,
    pub video_w: AtomicU32,
    pub video_h: AtomicU32,
    pub hq_refs: AtomicU32,
    pub visible: AtomicBool,
    pub has_frame: AtomicBool,
    pub boost_ready: AtomicBool,
    pub info_busy: AtomicBool,
    pub switch_seq: AtomicU32,
}

impl PhoneDevice {
    pub fn new(id: String, pending: bool) -> Arc<Self> {
        Arc::new(Self {
            id,
            vid: VID_SEQ.fetch_add(1, Ordering::Relaxed),
            pending,
            inner: RwLock::new(DeviceMutable {
                transports: BTreeMap::new(),
                active_addr: None,
                model: String::new(),
                manufacturer: String::new(),
                android: String::new(),
                sdk: 0,
                root: false,
                android_id: String::new(),
                battery: None,
                charging: false,
                temp: None,
                ip: String::new(),
                screen_on: None,
                autoboot_target: false,
                autoboot_ok: false,
                status: "offline".to_string(),
                error: String::new(),
                restart_delay_ms: 1000,
                start_fails: 0,
                last_start_error: String::new(),
                hq_fails: 0,
                probe_fails: 0,
                no_sw_encoder: false,
                no_codec_options: false,
                thumb: None,
                prev_thumb: None,
                hq: None,
                boost: None,
                thumb_decoder: None,
                hq_decoder: None,
                boost_decoder: None,
                recovery: None,
                boost_since: 0,
                boost_off_seq: 0,
                restart_seq: 0,
                watch_since: 0,
                watch_frames: 0,
                watch_kf: false,
                watch_resets: 0,
                watching: false,
            }),
            video_w: AtomicU32::new(0),
            video_h: AtomicU32::new(0),
            hq_refs: AtomicU32::new(0),
            visible: AtomicBool::new(true),
            has_frame: AtomicBool::new(false),
            boost_ready: AtomicBool::new(false),
            info_busy: AtomicBool::new(false),
            switch_seq: AtomicU32::new(0),
        })
    }

    pub fn meta(&self) -> DeviceMeta {
        if self.pending {
            DeviceMeta::default()
        } else {
            store().meta(&self.id)
        }
    }

    pub fn num(&self) -> i32 {
        if self.pending {
            0
        } else {
            store().num_of(&self.id).unwrap_or_else(|| self.meta().num)
        }
    }

    pub fn label(&self) -> String {
        if self.pending {
            String::new()
        } else {
            store().label_str_of(&self.id)
        }
    }

    pub fn groups(&self) -> Vec<String> {
        if self.pending {
            Vec::new()
        } else {
            store().groups_of(&self.id)
        }
    }

    pub fn paused(&self) -> bool {
        !self.pending && store().paused_of(&self.id)
    }

    pub fn solo_hidden(&self) -> bool {
        if self.pending {
            return false;
        }
        if let Some(solo) = &store().state.read().solo {
            if !solo.is_empty() && !solo.contains(&self.id) {
                return true;
            }
        }
        false
    }

    pub fn pc_keyboard_on(&self) -> bool {
        !self.pending && store().pc_kbd_of(&self.id)
    }

    pub fn zoomed(&self) -> bool {
        self.hq_refs.load(Ordering::Relaxed) > 0
    }

    pub fn is_online(&self) -> bool {
        self.inner.read().status == "online"
    }

    pub fn in_recovery(&self) -> bool {
        self.inner.read().recovery.is_some()
    }

    pub fn active_addr(&self) -> Option<String> {
        self.inner.read().active_addr.clone()
    }

    pub fn transport(&self) -> Option<String> {
        let g = self.inner.read();
        g.active_addr
            .as_ref()
            .and_then(|a| g.transports.get(a).cloned())
    }

    pub fn has_usb(&self) -> bool {
        self.inner.read().transports.values().any(|v| v == "usb")
    }

    pub fn has_wifi(&self) -> bool {
        self.inner.read().transports.values().any(|v| v == "wifi")
    }

    pub fn display_name(&self) -> String {
        let lbl = self.label();
        if !lbl.is_empty() {
            return lbl;
        }
        let g = self.inner.read();
        if !g.model.is_empty() {
            return g.model.clone();
        }
        g.active_addr
            .clone()
            .or_else(|| g.transports.keys().next().cloned())
            .unwrap_or_else(|| self.id.clone())
    }

    pub fn control_session(&self) -> Option<Arc<ScrcpySession>> {
        let g = self.inner.read();
        // Khi đang phóng to (hq_refs > 0), ưu tiên phiên HQ vì luồng HQ có video=true nên luôn cập nhật đúng kích thước xoay ngang/dọc!
        if self.hq_refs.load(Ordering::Relaxed) > 0 {
            if let Some(h) = &g.hq {
                if h.is_running() {
                    return Some(h.clone());
                }
            }
        }
        if let Some(t) = &g.thumb {
            if t.is_running() {
                return Some(t.clone());
            }
        }
        if let Some(p) = &g.prev_thumb {
            if p.is_running() {
                return Some(p.clone());
            }
        }
        if let Some(h) = &g.hq {
            if h.is_running() {
                return Some(h.clone());
            }
        }
        None
    }

    pub fn frames(&self) -> Option<Arc<FrameBuffer>> {
        let g = self.inner.read();
        if let Some(rec) = &g.recovery {
            return Some(rec.output.clone());
        }
        if self.boost_ready.load(Ordering::Acquire) {
            if let Some(bd) = &g.boost_decoder {
                return Some(bd.output.clone());
            }
        }
        g.thumb_decoder.as_ref().map(|d| d.output.clone())
    }

    pub fn hq_frames(&self) -> Option<Arc<FrameBuffer>> {
        let g = self.inner.read();
        if let Some(rec) = &g.recovery {
            return Some(rec.hq_output.clone());
        }
        g.hq_decoder.as_ref().map(|d| d.output.clone())
    }

    pub fn overlay_info(&self, live: bool) -> (String, String, String) {
        let g = self.inner.read();
        let in_rec = g.recovery.is_some();
        let online = g.status == "online";
        let has_frame = self.has_frame.load(Ordering::Relaxed);
        let zoomed = self.zoomed();
        let paused = self.paused();

        let kind = if self.pending || g.status == "offline" {
            "err"
        } else if g.status == "connecting" && g.start_fails >= 3 {
            "err"
        } else if in_rec && online {
            if has_frame { "" } else { "spin" }
        } else if (zoomed || paused) && online {
            "soft"
        } else if g.status == "connecting" || !has_frame {
            "spin"
        } else if live {
            ""
        } else {
            "pause"
        };

        if kind.is_empty() {
            return (String::new(), String::new(), String::new());
        }

        let title = if self.pending {
            tr!(&g.status)
        } else if g.status == "offline" {
            tr!("Mất kết nối")
        } else if g.status == "connecting" && g.start_fails >= 3 {
            tr!("Không khởi động được scrcpy trên máy này (Android {0})", g.android)
        } else if zoomed && online {
            tr!("Đang xem ở màn hình lớn")
        } else if paused && online {
            tr!("Tạm dừng xem")
        } else if g.status == "connecting" || !has_frame {
            if online && g.error.is_empty() {
                String::new()
            } else if !g.error.is_empty() {
                tr!(&g.error)
            } else {
                tr!("Đang kết nối…")
            }
        } else {
            tr!("Đã tạm dừng")
        };

        let sub = if self.pending {
            tr!(&g.error)
        } else if g.status == "connecting" && g.start_fails > 0 && !g.last_start_error.is_empty() {
            let cut: String = g.last_start_error.chars().take(220).collect();
            let mut s = tr!(&cut);
            if g.start_fails >= 3 {
                s.push('\n');
                s.push_str(&tr!("Tự thử lại (cách nhau tối đa 30 giây) · nhật ký: data\\logs"));
            }
            s
        } else if paused && online && !zoomed {
            tr!("Vẫn điều khiển được")
        } else if g.status == "offline" && g.autoboot_target && !g.autoboot_ok {
            tr!("Chưa có autoboot: máy có thể đang ở màn hình sạc — bấm nút nguồn máy này một lần")
        } else {
            String::new()
        };

        (kind.to_string(), title, sub)
    }

    pub fn dispose_decoders(&self) {
        self.boost_ready.store(false, Ordering::Release);
        let (td, hd, bd) = {
            let mut g = self.inner.write();
            (
                g.thumb_decoder.take(),
                g.hq_decoder.take(),
                g.boost_decoder.take(),
            )
        };
        if let Some(d) = td {
            d.dispose();
        }
        if let Some(d) = hd {
            d.dispose();
        }
        if let Some(d) = bd {
            d.dispose();
        }
    }
}

#[derive(Clone, Debug)]
pub struct DiagRow {
    pub addr: String,
    pub state: String,
    pub tid: String,
    pub tile: String,
    pub ok: bool,
    pub note: String,
}

struct ManagerInner {
    devices: Vec<Arc<PhoneDevice>>,
    by_id: HashMap<String, Arc<PhoneDevice>>,
    serial_to_id: HashMap<String, String>,
    serial_states: HashMap<String, String>,
    probing: HashSet<String>,
    probe_errors: HashMap<String, String>,
    recovery_addrs: HashMap<String, String>,
    net_offline_since: HashMap<String, u64>,
    last_heal: HashMap<String, u64>,
    wifi_backoff: HashMap<String, (u32, u64)>,
    lan_backoff: HashMap<String, (u32, u64)>,
    hq_recent: Vec<String>,
    last_track: Vec<AdbDevice>,
    discovering: bool,
    last_discover: Option<u64>,
    lan_busy: bool,
    wifi_busy: bool,
}

pub struct DeviceManager {
    inner: RwLock<ManagerInner>,
    pub single_addr: RwLock<Option<String>>,
    pub live: AtomicBool,
    pub minimized: AtomicBool,
    pub stopping: AtomicBool,
    started: AtomicBool,
    key_checked: Mutex<HashSet<String>>,
    healing: Mutex<HashSet<String>>,
    probe_limiter: Arc<Semaphore>,
    info_limiter: Arc<Semaphore>,
    start_limiter: RwLock<Arc<Semaphore>>,
    on_toast: Mutex<Option<Arc<dyn Fn(String, bool) + Send + Sync>>>,
    on_clipboard: Mutex<Option<Arc<dyn Fn(String) + Send + Sync>>>,
    on_repaint: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

const SLOT_MS: u64 = 8000;
const SW_ENCODER: &str = "OMX.google.h264.encoder";
const BOOST_FPS: u32 = 30;
const MAX_BOOSTS: usize = 2;
const KEEP_HQ_DECODERS: usize = 3;

impl DeviceManager {
    pub fn new(single_addr: Option<String>) -> Arc<Self> {
        let mps = store().state.read().settings.max_parallel_start.max(1);
        Arc::new(Self {
            inner: RwLock::new(ManagerInner {
                devices: Vec::new(),
                by_id: HashMap::new(),
                serial_to_id: HashMap::new(),
                serial_states: HashMap::new(),
                probing: HashSet::new(),
                probe_errors: HashMap::new(),
                recovery_addrs: HashMap::new(),
                net_offline_since: HashMap::new(),
                last_heal: HashMap::new(),
                wifi_backoff: HashMap::new(),
                lan_backoff: HashMap::new(),
                hq_recent: Vec::new(),
                last_track: Vec::new(),
                discovering: false,
                last_discover: None,
                lan_busy: false,
                wifi_busy: false,
            }),
            single_addr: RwLock::new(single_addr),
            live: AtomicBool::new(true),
            minimized: AtomicBool::new(false),
            stopping: AtomicBool::new(false),
            started: AtomicBool::new(false),
            key_checked: Mutex::new(HashSet::new()),
            healing: Mutex::new(HashSet::new()),
            probe_limiter: Arc::new(Semaphore::new(8)),
            info_limiter: Arc::new(Semaphore::new(8)),
            start_limiter: RwLock::new(Arc::new(Semaphore::new(mps))),
            on_toast: Mutex::new(None),
            on_clipboard: Mutex::new(None),
            on_repaint: Mutex::new(None),
        })
    }

    pub fn set_callbacks(
        &self,
        on_toast: Arc<dyn Fn(String, bool) + Send + Sync>,
        on_clipboard: Arc<dyn Fn(String) + Send + Sync>,
        on_repaint: Arc<dyn Fn() + Send + Sync>,
    ) {
        *self.on_toast.lock() = Some(on_toast);
        *self.on_clipboard.lock() = Some(on_clipboard);
        *self.on_repaint.lock() = Some(on_repaint);
    }

    fn repaint(&self) {
        if let Some(cb) = self.on_repaint.lock().as_ref() {
            cb();
        }
    }

    pub fn toast(&self, msg: String, err: bool) {
        if let Some(cb) = self.on_toast.lock().as_ref() {
            cb(msg, err);
        }
        self.repaint();
    }

    pub fn devices(&self) -> Vec<Arc<PhoneDevice>> {
        self.inner.read().devices.clone()
    }

    pub fn get(&self, id: &str) -> Option<Arc<PhoneDevice>> {
        self.inner.read().by_id.get(id).cloned()
    }

    pub fn label_of(&self, d: &PhoneDevice) -> String {
        let lbl = d.label();
        let model = d.inner.read().model.clone();
        let name = if !lbl.is_empty() {
            lbl
        } else if !model.is_empty() {
            model
        } else {
            d.id.clone()
        };
        format!("#{} {name}", d.num())
    }

    pub fn reset_start_limiter(&self) {
        let mps = store().state.read().settings.max_parallel_start.max(1);
        *self.start_limiter.write() = Arc::new(Semaphore::new(mps));
    }

    pub fn is_started(&self) -> bool {
        self.started.load(Ordering::Acquire)
    }

    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let me = self.clone();
        let stop_track = stop.clone();
        tokio::spawn(async move {
            let _ = adb::start_server().await;
            let me_chg = me.clone();
            let me_err = me.clone();
            adb::track_devices(
                move |list| {
                    if me_chg.stopping.load(Ordering::Relaxed) {
                        stop_track.store(true, Ordering::Relaxed);
                        return;
                    }
                    me_chg.on_track(list);
                },
                move |e| {
                    if !me_err.stopping.load(Ordering::Relaxed) {
                        me_err.toast(format!("adb: {e}"), true);
                    }
                },
                stop,
            )
            .await;
        });

        // Hẹn giờ 5 giây cho chế độ "Chỉ 1 máy" qua WiFi / OTG-LAN: tự nối lại đúng máy đó nếu rớt mạng hoặc khởi động lại
        {
            let me = self.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(5));
                tick.tick().await;
                loop {
                    tick.tick().await;
                    if me.stopping.load(Ordering::Relaxed) {
                        break;
                    }
                    let Some(saddr) = me.single_addr.read().clone() else {
                        continue;
                    };
                    if !adb::is_wifi_serial(&saddr) {
                        continue;
                    }
                    let state = me.inner.read().serial_states.get(&saddr).cloned();
                    if state.as_deref() == Some("device") {
                        continue;
                    }
                    let base = adb::split_addr(&saddr).0.to_string();
                    if state.as_deref() == Some("offline") {
                        let _ = adb::run_adb(
                            &["disconnect".to_string(), base.clone()],
                            5000,
                            Some(&me.stopping),
                        )
                        .await;
                    }
                    let reachable = if let Some((h, p)) = Self::try_parse_host_port(&base) {
                        if h.parse::<IpAddr>().is_ok() {
                            !adb::scan_tcp_ports(vec![(h.to_string(), p)], 500, &me.stopping)
                                .await
                                .is_empty()
                        } else {
                            true
                        }
                    } else {
                        true
                    };
                    if reachable && !me.stopping.load(Ordering::Relaxed) {
                        let _ =
                            adb::run_adb(&["connect".to_string(), base], 6000, Some(&me.stopping))
                                .await;
                    }
                }
            });
        }

        // Hẹn giờ 20 giây: cập nhật pin/IP, tự cấp quyền xwdb, dọn đường mạng chết, dọn cache backoff, tự nối lại WiFi & OTG/LAN
        {
            let me = self.clone();
            tokio::spawn(async move {
                let mut tick = tokio::time::interval(Duration::from_secs(20));
                tick.tick().await;
                loop {
                    tick.tick().await;
                    if me.stopping.load(Ordering::Relaxed) {
                        break;
                    }
                    me.prune_stale_maps();
                    me.refresh_all_info();
                    me.heal_unauthorized();
                    me.drop_dead_net_transports();
                    let m1 = me.clone();
                    tokio::spawn(async move {
                        m1.auto_reconnect_wifi().await;
                    });
                    let m2 = me.clone();
                    tokio::spawn(async move {
                        m2.lan_discover().await;
                    });
                }
            });
        }

        // Tự nối lại các máy WiFi đã lưu ngay sau 1.2 giây khi mở app (không phải đợi chu kỳ 20 giây đầu tiên)
        if store().state.read().settings.auto_reconnect_wifi {
            let me = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1200)).await;
                if !me.stopping.load(Ordering::Relaxed) {
                    me.auto_reconnect_wifi().await;
                }
            });
        }

        // Quét OTG/LAN lần đầu sau 2.5 giây
        if store().state.read().settings.lan_auto {
            let me = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(2500)).await;
                if !me.stopping.load(Ordering::Relaxed) {
                    me.lan_discover().await;
                }
            });
        }
    }

    fn prune_stale_maps(&self) {
        let now = now_ms();
        let mut g = self.inner.write();
        g.wifi_backoff
            .retain(|_, (_, next)| now < next.saturating_add(900_000));
        g.lan_backoff
            .retain(|_, (_, next)| now < next.saturating_add(900_000));
        g.last_heal
            .retain(|_, &mut ts| now.saturating_sub(ts) < 900_000);
    }

    pub fn set_single_mode(self: &Arc<Self>, single: Option<String>) {
        // BẮT BUỘC nhả khoá write của `self.inner` trước khi đóng phiên để `on_thumb_ended`/`on_recovery_ended` không bị deadlock RwLock!
        let devs = {
            let mut g = self.inner.write();
            let devs = std::mem::take(&mut g.devices);
            g.by_id.clear();
            g.serial_to_id.clear();
            g.serial_states.clear();
            g.probing.clear();
            g.probe_errors.clear();
            g.recovery_addrs.clear();
            devs
        };
        for d in devs {
            self.stop_sessions_on(&d);
            let rec = d.inner.write().recovery.take();
            if let Some(r) = rec {
                r.dispose();
            }
            d.dispose_decoders();
        }
        *self.single_addr.write() = single.clone();
        let last = self.inner.read().last_track.clone();
        if !last.is_empty() {
            self.on_track(last.clone());
        }
        if !self.stopping.load(Ordering::Relaxed) {
            match single {
                None => {
                    let m1 = self.clone();
                    tokio::spawn(async move {
                        m1.auto_reconnect_wifi().await;
                    });
                    let m2 = self.clone();
                    tokio::spawn(async move {
                        m2.lan_discover().await;
                    });
                }
                Some(saddr) if adb::is_wifi_serial(&saddr) => {
                    let already_online = last
                        .iter()
                        .any(|d| d.addr == saddr && d.state == "device");
                    if !already_online {
                        let stop_ref = self.clone();
                        let base = adb::split_addr(&saddr).0.to_string();
                        tokio::spawn(async move {
                            let _ = adb::run_adb(
                                &["connect".to_string(), base],
                                6000,
                                Some(&stop_ref.stopping),
                            )
                            .await;
                        });
                    }
                }
                _ => {}
            }
        }
        self.repaint();
    }

    fn is_single_target(&self, addr: &str) -> bool {
        let g = self.single_addr.read();
        let Some(s) = g.as_deref() else { return true };
        addr == s || adb::split_addr(addr).0 == adb::split_addr(s).0
    }

    pub fn on_track(self: &Arc<Self>, mut full_list: Vec<AdbDevice>) {
        if self.stopping.load(Ordering::Relaxed) {
            return;
        }
        self.inner.write().last_track = full_list.clone();

        if self.single_addr.read().is_some() {
            full_list.retain(|x| self.is_single_target(&x.addr));
        }
        {
            let healing = self.healing.lock();
            if !healing.is_empty() {
                full_list.retain(|x| !healing.contains(&x.addr));
            }
        }

        let seen: HashMap<String, String> = full_list
            .iter()
            .map(|x| (x.addr.clone(), x.state.clone()))
            .collect();

        let mut to_detach: Vec<(Arc<PhoneDevice>, String)> = Vec::new();
        let mut rec_to_detach: Vec<String> = Vec::new();
        let mut to_probe: Vec<String> = Vec::new();
        let mut to_rec: Vec<String> = Vec::new();
        let mut unauth_heal: Vec<String> = Vec::new();

        {
            let mut g = self.inner.write();
            let s2id: Vec<(String, String)> = g
                .serial_to_id
                .iter()
                .map(|(a, i)| (a.clone(), i.clone()))
                .collect();
            for (addr, id) in s2id {
                if seen.get(&addr).map(|s| s.as_str()) == Some("device") {
                    continue;
                }
                g.serial_to_id.remove(&addr);
                scrcpy::forget_pushed(&addr);
                if let Some(d) = g.by_id.get(&id).cloned() {
                    to_detach.push((d, addr));
                }
            }

            for addr in g.recovery_addrs.keys().cloned().collect::<Vec<_>>() {
                if seen.get(&addr).map(|s| s.as_str()) != Some("recovery") {
                    rec_to_detach.push(addr);
                }
            }

            // Xoá ô pending không còn khớp
            let pendings: Vec<Arc<PhoneDevice>> = g
                .devices
                .iter()
                .filter(|x| x.pending)
                .cloned()
                .collect();
            for d in pendings {
                let act = d.active_addr().unwrap_or_default();
                let st = seen.get(&act).map(|s| s.as_str());
                let cur_status = d.inner.read().status.clone();
                let probe_err_valid = cur_status == "error" && st == Some("device");
                if !probe_err_valid && st != Some(cur_status.as_str()) {
                    d.inner.write().restart_seq += 1;
                    Self::remove_locked(&mut g, &d.id);
                }
            }

            let now = now_ms();
            g.net_offline_since
                .retain(|k, _| seen.get(k).map(|s| s.as_str()) == Some("offline"));
            for x in &full_list {
                if x.state == "offline" && adb::is_wifi_serial(&x.addr) {
                    g.net_offline_since.entry(x.addr.clone()).or_insert(now);
                }
            }

            for x in &full_list {
                if x.state == "offline" && adb::is_wifi_serial(&x.addr) {
                    continue;
                }
                if x.state == "device" {
                    if !g.serial_to_id.contains_key(&x.addr) && !g.probing.contains(&x.addr) {
                        g.probing.insert(x.addr.clone());
                        to_probe.push(x.addr.clone());
                    }
                } else if x.state == "recovery" {
                    if !g.recovery_addrs.contains_key(&x.addr) {
                        to_rec.push(x.addr.clone());
                    }
                } else {
                    let pid = format!("pending:{}", x.addr);
                    let d = if let Some(existing) = g.by_id.get(&pid).cloned() {
                        existing
                    } else {
                        let nd = PhoneDevice::new(pid.clone(), true);
                        {
                            let mut di = nd.inner.write();
                            di.active_addr = Some(x.addr.clone());
                            di.model = x.addr.clone();
                            di.transports.insert(
                                x.addr.clone(),
                                if adb::is_wifi_serial(&x.addr) { "wifi" } else { "usb" }.to_string(),
                            );
                        }
                        Self::add_locked(&mut g, nd.clone());
                        nd
                    };
                    {
                        let mut di = d.inner.write();
                        di.status = x.state.clone();
                        di.error = if x.state == "unauthorized" {
                            "Hãy bấm \"Cho phép gỡ lỗi USB\" trên điện thoại".to_string()
                        } else {
                            format!("Thiết bị đang {}", x.state)
                        };
                    }
                    if x.state == "unauthorized" {
                        unauth_heal.push(x.addr.clone());
                    }
                }
            }

            g.probe_errors
                .retain(|k, _| seen.get(k).map(|s| s.as_str()) == Some("device"));
            g.serial_states.retain(|k, _| seen.contains_key(k));
            for (k, v) in seen {
                g.serial_states.insert(k, v);
            }
        }

        for (d, addr) in to_detach {
            self.detach(&d, &addr);
        }
        for addr in rec_to_detach {
            self.detach_recovery(&addr);
        }
        for addr in to_rec {
            self.attach_recovery(&addr);
        }
        for addr in unauth_heal {
            if self.try_heal_via_xwdb(&addr) {
                if let Some(d) = self.get(&format!("pending:{addr}")) {
                    d.inner.write().error = "Đang tự cấp lại quyền ADB qua xwdb…".to_string();
                }
            }
        }
        for addr in to_probe {
            let me = self.clone();
            tokio::spawn(async move {
                me.probe_async(addr).await;
            });
        }
        self.repaint();
    }

    fn add_locked(g: &mut ManagerInner, d: Arc<PhoneDevice>) {
        g.by_id.insert(d.id.clone(), d.clone());
        g.devices.push(d);
    }

    fn remove_locked(g: &mut ManagerInner, id: &str) {
        g.by_id.remove(id);
        g.devices.retain(|x| x.id != id);
    }

    async fn probe_async(self: Arc<Self>, addr: String) {
        let mut text = String::new();
        let mut last_err = String::new();
        let mut booting = false;

        let res: Result<(), String> = async {
            let _slot = TimedSlot::acquire(&self.probe_limiter, SLOT_MS).await;
            for _ in 0..3 {
                if self.stopping.load(Ordering::Relaxed) {
                    return Err("stopping".to_string());
                }
                match adb::shell(
                    &addr,
                    "getprop ro.serialno; getprop ro.product.model; getprop ro.product.manufacturer; \
                     getprop ro.build.version.release; getprop ro.build.version.sdk; \
                     echo \"SU=$(which su 2>/dev/null)\"; echo \"UID=$(id -u)\"; \
                     echo \"BOOT=$(getprop sys.boot_completed)\"",
                    20_000,
                )
                .await
                {
                    Ok(t) if !t.trim().is_empty() => {
                        text = t;
                        break;
                    }
                    Ok(_) => last_err = "không đọc được thông tin".to_string(),
                    Err(e) => last_err = e,
                }
                tokio::time::sleep(Duration::from_millis(1500)).await;
            }
            if text.is_empty() {
                return Err(if last_err.is_empty() {
                    "không đọc được thông tin".to_string()
                } else {
                    last_err
                });
            }
            booting = text.contains("BOOT=") && !text.contains("BOOT=1");
            if !booting {
                if let Ok(aid_out) = adb::shell(
                    &addr,
                    "echo \"AID=$(settings get secure android_id 2>/dev/null)\"",
                    15_000,
                )
                .await
                {
                    text.push('\n');
                    text.push_str(&aid_out);
                }
                if adb::is_wifi_serial(&addr) {
                    if let Ok(usbsn_out) = adb::shell(
                        &addr,
                        "echo \"USBSN=$(su -c 'cat /config/usb_gadget/*/strings/0x409/serialnumber /sys/class/android_usb/android0/iSerial' 2>/dev/null | head -n1)\"",
                        10_000,
                    )
                    .await
                    {
                        text.push('\n');
                        text.push_str(&usbsn_out);
                    }
                }
            }
            Ok(())
        }
        .await;

        self.inner.write().probing.remove(&addr);

        if self.stopping.load(Ordering::Relaxed) {
            return;
        }
        if let Err(e) = res {
            if self.inner.read().serial_states.get(&addr).map(|s| s.as_str()) == Some("device") {
                self.set_probe_error(&addr, &e);
            }
            return;
        }
        if self.inner.read().serial_states.get(&addr).map(|s| s.as_str()) != Some("device") {
            return;
        }
        if booting {
            self.show_booting(&addr);
            return;
        }

        self.clear_probe_error(&addr);
        let lines: Vec<&str> = text.lines().map(|s| s.trim()).collect();
        static RE_AID: OnceLock<Regex> = OnceLock::new();
        static RE_USBSN: OnceLock<Regex> = OnceLock::new();
        static RE_SU: OnceLock<Regex> = OnceLock::new();
        let re_aid = RE_AID.get_or_init(|| Regex::new(r"(?i)AID=([0-9a-f]{6,})").unwrap());
        let re_usbsn = RE_USBSN.get_or_init(|| Regex::new(r"USBSN=([0-9A-Za-z]{6,})").unwrap());
        let re_su = RE_SU.get_or_init(|| Regex::new(r"SU=\S+").unwrap());

        let android_id = re_aid
            .captures(&text)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str().to_ascii_lowercase())
            .unwrap_or_default();
        let usb_sn = re_usbsn
            .captures(&text)
            .and_then(|c| c.get(1))
            .map(|m| m.as_str())
            .unwrap_or("");
        let t_type = if adb::is_wifi_serial(&addr) { "wifi" } else { "usb" };
        let hw_id = self.resolve_id(
            lines.first().copied().unwrap_or(""),
            &android_id,
            t_type,
            &addr,
            usb_sn,
        );

        let dev = {
            let mut g = self.inner.write();
            Self::remove_locked(&mut g, &format!("pending:{addr}"));
            let d = if let Some(existing) = g.by_id.get(&hw_id).cloned() {
                existing
            } else {
                let nd = PhoneDevice::new(hw_id.clone(), false);
                Self::add_locked(&mut g, nd.clone());
                nd
            };
            g.serial_to_id.insert(addr.clone(), hw_id.clone());
            d
        };

        let sdk = lines.get(4).and_then(|s| s.parse::<i32>().ok()).unwrap_or(0);
        let is_root = re_su.is_match(&text) || text.contains("UID=0");
        let ab_target = helpers::autoboot_applies(is_root, sdk);
        let ab_done = ab_target && helpers::autoboot_done(&hw_id);
        {
            let mut di = dev.inner.write();
            di.model = lines.get(1).copied().unwrap_or("").to_string();
            di.manufacturer = lines.get(2).copied().unwrap_or("").to_string();
            di.android = lines.get(3).copied().unwrap_or("").to_string();
            di.sdk = sdk;
            di.root = is_root;
            di.android_id = android_id.clone();
            di.transports.insert(addr.clone(), t_type.to_string());
            di.autoboot_target = ab_target;
            if ab_done {
                di.autoboot_ok = true;
            }
        }

        let meta = store().meta(&hw_id);
        if !android_id.is_empty() && meta.android_id.as_deref() != Some(android_id.as_str()) {
            store().update_meta(&hw_id, |m| m.android_id = Some(android_id.clone()));
        }
        if t_type == "wifi" {
            Self::remember_wifi(&hw_id, &addr);
        }

        let settings = store().state.read().settings.clone();

        // OTG/LAN: dừng gnirehtet nếu máy đã có mạng dây eth0
        if t_type == "wifi" && settings.lan_auto {
            let a2 = addr.clone();
            tokio::spawn(async move {
                let _ = adb::shell(
                    &a2,
                    "ip -o -f inet addr show eth0 2>/dev/null | grep -q inet && \
                     ip -o link show tun0 >/dev/null 2>&1 && \
                     pidof com.genymobile.gnirehtet >/dev/null && \
                     am force-stop com.genymobile.gnirehtet; true",
                    15_000,
                )
                .await;
            });
        }

        if settings.lan_auto && t_type == "usb" && is_root && !meta.lan_ready {
            let me = self.clone();
            let d2 = dev.clone();
            let a2 = addr.clone();
            tokio::spawn(async move {
                let _ = me.prepare_lan(&d2, &a2).await;
            });
        }

        let first_key_check = self.key_checked.lock().insert(hw_id.clone());
        if first_key_check {
            let me = self.clone();
            let hw2 = hw_id.clone();
            let a2 = addr.clone();
            let auto_key = settings.auto_persist_key;
            let is_usb = t_type == "usb";
            tokio::spawn(async move {
                if sdk >= 30 {
                    let _ = adb::shell(
                        &a2,
                        "[ \"$(settings get global adb_allowed_connection_time)\" = 0 ] || settings put global adb_allowed_connection_time 0",
                        10_000,
                    )
                    .await;
                }
                if !is_root || !auto_key {
                    return;
                }
                if is_usb {
                    if let Ok(xw) = adb::shell(
                        &a2,
                        "su -c 'pidof xwdb >/dev/null && ip -f inet addr show wlan0 | grep -m1 -o \"inet [0-9.]*\"'; echo XW_DONE",
                        10_000,
                    )
                    .await
                    {
                        if xw.contains("XW_DONE") {
                            let xw_addr = Regex::new(r"inet ([\d.]+)")
                                .ok()
                                .and_then(|re| re.captures(&xw))
                                .and_then(|c| c.get(1))
                                .map(|m| format!("{}:15555", m.as_str()));
                            store().update_meta(&hw2, |m| {
                                if m.xwdb != xw_addr {
                                    m.xwdb = xw_addr;
                                }
                            });
                        }
                    }
                }
                let (ok, _) = adb::persist_adb_key(&a2).await;
                if ok {
                    store().update_meta(&hw2, |m| m.key_pushed = true);
                } else {
                    me.key_checked.lock().remove(&hw2);
                }
            });
        }

        if ab_target && !ab_done {
            let me = self.clone();
            let d2 = dev.clone();
            let hw2 = hw_id.clone();
            let a2 = addr.clone();
            tokio::spawn(async move {
                let (ok, _) = helpers::autoboot_ensure(&hw2, &a2).await;
                if ok {
                    d2.inner.write().autoboot_ok = true;
                    me.repaint();
                }
            });
        }

        if meta.pc_keyboard {
            let a2 = addr.clone();
            tokio::spawn(async move {
                helpers::pckbd_ensure(&a2).await;
            });
        }

        if settings.screen_off_on_connect {
            let a2 = addr.clone();
            tokio::spawn(async move {
                let _ = adb::shell(
                    &a2,
                    "[ \"$(settings get global stay_on_while_plugged_in)\" = 0 ] && settings put global stay_on_while_plugged_in 7; true",
                    10_000,
                )
                .await;
            });
        }

        self.choose_transport(&dev);
        self.refresh_info(&dev);
        self.repaint();
    }

    fn show_booting(self: &Arc<Self>, addr: &str) {
        let seq = {
            let mut g = self.inner.write();
            let pid = format!("pending:{addr}");
            let d = if let Some(ex) = g.by_id.get(&pid).cloned() {
                ex
            } else {
                let nd = PhoneDevice::new(pid, true);
                {
                    let mut di = nd.inner.write();
                    di.active_addr = Some(addr.to_string());
                    di.model = addr.to_string();
                    di.transports.insert(
                        addr.to_string(),
                        if adb::is_wifi_serial(addr) { "wifi" } else { "usb" }.to_string(),
                    );
                }
                Self::add_locked(&mut g, nd.clone());
                nd
            };
            let mut di = d.inner.write();
            di.status = "error".to_string();
            di.error = "Máy đang khởi động… (chờ Android chạy xong rồi tự kết nối)".to_string();
            di.restart_seq += 1;
            di.restart_seq
        };
        self.schedule_reprobe(addr.to_string(), 3000, seq);
        self.repaint();
    }

    fn set_probe_error(self: &Arc<Self>, addr: &str, msg: &str) {
        let (delay, seq) = {
            let mut g = self.inner.write();
            g.probe_errors.insert(addr.to_string(), msg.to_string());
            let pid = format!("pending:{addr}");
            let d = if let Some(ex) = g.by_id.get(&pid).cloned() {
                ex
            } else {
                let nd = PhoneDevice::new(pid, true);
                {
                    let mut di = nd.inner.write();
                    di.active_addr = Some(addr.to_string());
                    di.model = addr.to_string();
                    di.transports.insert(
                        addr.to_string(),
                        if adb::is_wifi_serial(addr) { "wifi" } else { "usb" }.to_string(),
                    );
                }
                Self::add_locked(&mut g, nd.clone());
                nd
            };
            let mut di = d.inner.write();
            di.status = "error".to_string();
            di.probe_fails += 1;
            di.error = format!("Không đọc được thông tin máy ({msg}) — đang thử lại…");
            di.restart_seq += 1;
            let delay = ((5000 * di.probe_fails as u64).min(30_000)).max(3000);
            (delay, di.restart_seq)
        };
        self.schedule_reprobe(addr.to_string(), delay, seq);
        self.repaint();
    }

    fn schedule_reprobe(self: &Arc<Self>, addr: String, delay_ms: u64, expect_seq: u64) {
        let me = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            if me.stopping.load(Ordering::Relaxed) {
                return;
            }
            let should_run = {
                let mut g = me.inner.write();
                let seq_ok = g
                    .by_id
                    .get(&format!("pending:{addr}"))
                    .map(|d| d.inner.read().restart_seq == expect_seq)
                    .unwrap_or(false);
                if seq_ok
                    && g.serial_states.get(&addr).map(|s| s.as_str()) == Some("device")
                    && !g.serial_to_id.contains_key(&addr)
                    && !g.probing.contains(&addr)
                {
                    g.probing.insert(addr.clone());
                    true
                } else {
                    false
                }
            };
            if should_run {
                me.probe_async(addr).await;
            }
        });
    }

    fn clear_probe_error(&self, addr: &str) {
        let mut g = self.inner.write();
        g.probe_errors.remove(addr);
        let pid = format!("pending:{addr}");
        if let Some(d) = g.by_id.get(&pid) {
            d.inner.write().restart_seq += 1;
        }
        Self::remove_locked(&mut g, &pid);
    }

    pub fn resolve_id(
        &self,
        raw_serialno: &str,
        aid: &str,
        t_type: &str,
        addr: &str,
        usb_sn: &str,
    ) -> String {
        let mut serialno = raw_serialno.trim();
        if serialno == "unknown" {
            serialno = "";
        }
        let aid12: String = aid.chars().take(12).collect();

        if t_type == "usb" {
            let (usb, tid) = adb::split_addr(addr);
            let known_cloned = !aid12.is_empty() && {
                let p = format!("{usb}#");
                store()
                    .state
                    .read()
                    .devices
                    .keys()
                    .any(|k| k.starts_with(&p))
            };
            let id = match tid {
                None if known_cloned => format!("{usb}#{aid12}"),
                None => usb.to_string(),
                Some(t) => format!(
                    "{usb}#{}",
                    if !aid12.is_empty() {
                        aid12.clone()
                    } else {
                        format!("t{t}")
                    }
                ),
            };
            self.migrate_old_entries(&id, usb, serialno, aid, &aid12);
            let _ = store().meta(&id);
            if !serialno.is_empty() {
                store().update_meta(&id, |m| {
                    if m.serial_no.as_deref() != Some(serialno) {
                        m.serial_no = Some(serialno.to_string());
                    }
                });
            }
            return id;
        }

        let st = store().state.read();
        if !usb_sn.is_empty() {
            if !aid12.is_empty() {
                let exact = format!("{usb_sn}#{aid12}");
                if st.devices.contains_key(&exact) {
                    return exact;
                }
            }
            let prefix = format!("{usb_sn}#");
            if !aid.is_empty() {
                if let Some((k, _)) = st
                    .devices
                    .iter()
                    .find(|(k, m)| k.starts_with(&prefix) && m.android_id.as_deref() == Some(aid))
                {
                    return k.clone();
                }
            }
            if let Some(k) = st.devices.keys().find(|k| k.starts_with(&prefix)) {
                return k.clone();
            }
            return usb_sn.to_string();
        }
        for (k, m) in &st.devices {
            if m.wifi.as_deref() == Some(addr)
                && (aid.is_empty()
                    || m.android_id.as_deref().unwrap_or("").is_empty()
                    || m.android_id.as_deref() == Some(aid))
            {
                return k.clone();
            }
        }
        if !serialno.is_empty() && !aid.is_empty() {
            for (k, m) in &st.devices {
                if m.serial_no.as_deref() == Some(serialno) && m.android_id.as_deref() == Some(aid) {
                    return k.clone();
                }
            }
        }
        if !serialno.is_empty() {
            format!("wifi:{serialno}#{aid12}")
        } else {
            format!("wifi:{addr}")
        }
    }

    fn migrate_old_entries(&self, id: &str, usb: &str, serialno: &str, aid: &str, aid12: &str) {
        let active_ids: HashSet<String> = self.inner.read().by_id.keys().cloned().collect();
        let mut st = store().state.write();
        let p_hash = format!("{usb}#");
        let p_tilde = format!("{usb}~");
        let sn_aid = format!("{serialno}#{aid12}");
        let aid_key = format!("aid:{aid}");

        let old: Vec<(String, DeviceMeta)> = st
            .devices
            .iter()
            .filter(|(k, m)| {
                if k.as_str() == id || active_ids.contains(*k) {
                    return false;
                }
                // Không bao giờ gộp/xoá mục của một điện thoại vật lý KHÁC đang dùng chung serial USB nhân bản!
                if !aid.is_empty() {
                    if let Some(other_aid) = m.android_id.as_deref() {
                        if !other_aid.is_empty() && other_aid != aid {
                            return false;
                        }
                    }
                }
                let is_same_usb_legacy = if let Some(suf) = k
                    .strip_prefix(&p_hash)
                    .or_else(|| k.strip_prefix(&p_tilde))
                {
                    let is_temp_tid =
                        suf.starts_with('t') && suf[1..].bytes().all(|b| b.is_ascii_digit());
                    is_temp_tid || aid12.is_empty() || suf == aid12
                } else {
                    false
                };
                is_same_usb_legacy
                    || (!serialno.is_empty() && !aid12.is_empty() && k.as_str() == sn_aid)
                    || (!serialno.is_empty()
                        && k.as_str() == serialno
                        && serialno != usb
                        && (m.android_id.as_deref().unwrap_or("").is_empty()
                            || m.android_id.as_deref() == Some(aid)))
                    || (!aid.is_empty() && k.as_str() == aid_key)
            })
            .map(|(k, m)| (k.clone(), m.clone()))
            .collect();

        if old.is_empty() {
            return;
        }
        if !st.devices.contains_key(id) {
            let mut keep = old
                .iter()
                .min_by_key(|(_, m)| if m.num > 0 { m.num } else { i32::MAX })
                .unwrap()
                .1
                .clone();
            if keep.label.is_empty() {
                if let Some(lbl) = old.iter().map(|(_, m)| m.label.as_str()).find(|l| !l.is_empty()) {
                    keep.label = lbl.to_string();
                }
            }
            keep.key_pushed |= old.iter().any(|(_, m)| m.key_pushed);
            st.devices.insert(id.to_string(), keep);
        }
        for (k, _) in &old {
            st.devices.remove(k);
            if let Some(solo) = &mut st.solo {
                for x in solo.iter_mut() {
                    if x == k {
                        *x = id.to_string();
                    }
                }
                solo.dedup();
            }
        }
        drop(st);
        store().save();
    }

    pub fn remember_wifi(hw_id: &str, addr: &str) {
        let _ = store().meta(hw_id);
        {
            let mut st = store().state.write();
            for (k, m) in st.devices.iter_mut() {
                if k != hw_id && m.wifi.as_deref() == Some(addr) {
                    m.wifi = None;
                }
            }
            if let Some(m) = st.devices.get_mut(hw_id) {
                m.wifi = Some(addr.to_string());
            }
            if !st.wifi_history.iter().any(|x| x == addr) {
                st.wifi_history.push(addr.to_string());
            }
        }
        store().save();
    }

    fn detach(self: &Arc<Self>, d: &Arc<PhoneDevice>, addr: &str) {
        let was_active = {
            let mut di = d.inner.write();
            di.transports.remove(addr);
            if di.active_addr.as_deref() == Some(addr) {
                di.active_addr = None;
                true
            } else {
                false
            }
        };
        if was_active {
            self.stop_sessions_on(d);
        }
        self.choose_transport(d);
        self.repaint();
    }

    pub fn choose_transport(self: &Arc<Self>, d: &Arc<PhoneDevice>) {
        let (own_pref, global_pref) = {
            let st = store().state.read();
            let own = if d.pending {
                None
            } else {
                st.devices.get(&d.id).and_then(|m| m.prefer.clone())
            };
            (own, st.settings.prefer_transport.clone())
        };
        let prefer = if own_pref.as_deref().unwrap_or(&global_pref) == "wifi" {
            "wifi"
        } else {
            "usb"
        };

        let (prev_active, best, hq_refs) = {
            let di = d.inner.read();
            let mut best: Option<String> = None;
            for (addr, ty) in &di.transports {
                match &best {
                    None => best = Some(addr.clone()),
                    Some(cur) => {
                        if ty == prefer && di.transports.get(cur).map(|s| s.as_str()) != Some(prefer) {
                            best = Some(addr.clone());
                        }
                    }
                }
            }
            (di.active_addr.clone(), best, d.hq_refs.load(Ordering::Relaxed))
        };

        if best == prev_active {
            if best.is_none() {
                let mut di = d.inner.write();
                di.status = "offline".to_string();
                di.error = "Mất kết nối".to_string();
                drop(di);
                // Giải phóng decoder RAM khi máy mất kết nối
                if let Some(dec) = d.inner.read().thumb_decoder.clone() {
                    dec.park();
                }
            }
            return;
        }

        if prev_active.is_some() {
            self.stop_sessions_on(d);
        }
        {
            let mut di = d.inner.write();
            di.active_addr = best.clone();
            if best.is_none() {
                di.status = "offline".to_string();
                di.error = "Mất kết nối".to_string();
                drop(di);
                if let Some(dec) = d.inner.read().thumb_decoder.clone() {
                    dec.park();
                }
                return;
            }
            di.restart_delay_ms = 1000;
            di.start_fails = 0;
            di.hq_fails = 0;
        }
        self.ensure_thumb(d);
        if hq_refs > 0 {
            self.ensure_hq(d);
        }
    }

    pub fn reapply_transport_preference(self: &Arc<Self>) {
        {
            let mut st = store().state.write();
            for m in st.devices.values_mut() {
                m.prefer = None;
            }
        }
        store().save();
        for d in self.devices().into_iter().filter(|x| !x.pending) {
            self.choose_transport(&d);
        }
        self.repaint();
    }

    pub fn set_preferred_transport(self: &Arc<Self>, d: &Arc<PhoneDevice>, t_type: &str) {
        store().update_meta(&d.id, |m| m.prefer = Some(t_type.to_string()));
        self.choose_transport(d);
        self.repaint();
    }

    // ==================== SCRCPY SESSIONS ====================

    fn thumb_wants_video(&self, d: &PhoneDevice) -> bool {
        self.single_addr.read().is_none()
            && !d.paused()
            && !d.solo_hidden()
            && d.hq_refs.load(Ordering::Relaxed) == 0
    }

    fn thumb_options(&self, d: &PhoneDevice) -> ScrcpyOptions {
        let s = store().state.read().settings.clone();
        let di = d.inner.read();
        let enc = if s.software_encoder && !di.no_sw_encoder {
            Some(SW_ENCODER.to_string())
        } else {
            None
        };
        let prefer_hw = !s.software_encoder && !di.no_sw_encoder;
        let codec_opts = !di.no_codec_options;
        drop(di);
        ScrcpyOptions {
            max_size: s.thumb_max_size,
            bit_rate: s.thumb_bit_rate,
            max_fps: s.thumb_fps,
            power_on: s.power_on_connect,
            stay_awake: false,
            video: self.thumb_wants_video(d),
            encoder: enc,
            prefer_hardware: prefer_hw,
            codec_options: codec_opts,
        }
    }

    fn hq_options(&self, d: &PhoneDevice) -> ScrcpyOptions {
        let s = store().state.read().settings.clone();
        let di = d.inner.read();
        ScrcpyOptions {
            max_size: s.hq_max_size,
            bit_rate: s.hq_bit_rate,
            max_fps: s.hq_fps,
            power_on: s.power_on_connect,
            stay_awake: false,
            video: true,
            encoder: None,
            prefer_hardware: !di.no_sw_encoder,
            codec_options: !di.no_codec_options,
        }
    }

    fn learn_from_failure(d: &PhoneDevice, s: &ScrcpySession, error: &str) -> bool {
        let full = format!("{error}\n{}", s.log_text());
        let lower = full.to_ascii_lowercase();
        if s.used_encoder().is_some() && lower.contains("encoder") && lower.contains("not found") {
            d.inner.write().no_sw_encoder = true;
            return true;
        }
        static CRASH_RE: OnceLock<Regex> = OnceLock::new();
        let crash_re = CRASH_RE.get_or_init(|| {
            Regex::new(r"stack corruption|Fatal signal|\bAborted\b|SIGSEGV|SIGABRT").unwrap()
        });
        if s.options.video && s.options.codec_options && crash_re.is_match(&full) {
            d.inner.write().no_codec_options = true;
            return true;
        }
        false
    }

    pub fn ensure_thumb(self: &Arc<Self>, d: &Arc<PhoneDevice>) {
        if self.stopping.load(Ordering::Relaxed) || d.pending {
            return;
        }
        let opts = self.thumb_options(d);
        let addr = {
            let di = d.inner.read();
            if di.thumb.is_some() || di.recovery.is_some() {
                return;
            }
            match &di.active_addr {
                Some(a) => a.clone(),
                None => return,
            }
        };

        let dec = {
            let mut di = d.inner.write();
            di.restart_seq += 1;
            if di.thumb_decoder.is_none() {
                let nd = Arc::new(H264Decoder::new(1));
                let weak_d: Weak<PhoneDevice> = Arc::downgrade(d);
                nd.set_need_keyframe(move || {
                    if let Some(dv) = weak_d.upgrade() {
                        let t = dv.inner.read().thumb.clone();
                        if let Some(t) = t {
                            t.request_key_frame();
                        }
                    }
                });
                di.thumb_decoder = Some(nd);
            }
            let dec = di.thumb_decoder.as_ref().unwrap().clone();
            if !opts.video {
                dec.park();
            } else {
                dec.resume();
            }
            di.status = "connecting".to_string();
            di.error.clear();
            dec
        };

        let sess_slot: Arc<Mutex<Option<Weak<ScrcpySession>>>> = Arc::new(Mutex::new(None));
        let sess = {
            let d_pkt = d.clone();
            let mgr_pkt = self.clone();
            let dec_pkt = dec.clone();
            let slot_pkt = sess_slot.clone();

            let d_sz = d.clone();
            let mgr_sz = self.clone();

            let mgr_clip = self.clone();

            let d_end = d.clone();
            let mgr_end = self.clone();
            let slot_end = sess_slot.clone();

            let d_vis = d.clone();
            let mgr_vis = self.clone();
            let dec_vis = dec.clone();

            ScrcpySession::new(
                addr,
                opts,
                ScrcpyCallbacks {
                    should_decode: Some(Box::new(move |is_cfg| {
                        if is_cfg
                            || (d_vis.visible.load(Ordering::Relaxed)
                                && mgr_vis.live.load(Ordering::Relaxed)
                                && !mgr_vis.minimized.load(Ordering::Relaxed))
                        {
                            true
                        } else {
                            dec_vis.park();
                            false
                        }
                    })),
                    on_packet: Some(Box::new(move |is_cfg, is_key, data| {
                        let is_current = {
                            let cur = d_pkt.inner.read().thumb.as_ref().map(Arc::as_ptr);
                            let me = slot_pkt
                                .lock()
                                .as_ref()
                                .and_then(|w| w.upgrade())
                                .map(|a| Arc::as_ptr(&a));
                            cur.is_some() && cur == me
                        };
                        if !is_current {
                            return;
                        }
                        let prev_frames = dec_pkt.output.frame_count();
                        dec_pkt.feed(is_cfg, is_key, data);
                        if dec_pkt.output.frame_count() > prev_frames {
                            d_pkt.has_frame.store(true, Ordering::Relaxed);
                            mgr_pkt.repaint();
                        }
                    })),
                    on_size: Some(Box::new(move |w, h| {
                        d_sz.video_w.store(w, Ordering::Relaxed);
                        d_sz.video_h.store(h, Ordering::Relaxed);
                        mgr_sz.repaint();
                    })),
                    on_clipboard: Some(Box::new(move |txt| {
                        if let Some(cb) = mgr_clip.on_clipboard.lock().as_ref() {
                            cb(txt);
                        }
                    })),
                    on_ended: Some(Box::new(move |reason| {
                        let Some(me) = slot_end.lock().as_ref().and_then(|w| w.upgrade()) else {
                            return;
                        };
                        if me.was_started() {
                            mgr_end.on_thumb_ended(&d_end, &me, &reason);
                        }
                    })),
                },
            )
        };
        *sess_slot.lock() = Some(Arc::downgrade(&sess));
        d.inner.write().thumb = Some(sess.clone());
        self.repaint();

        let me = self.clone();
        let d2 = d.clone();
        tokio::spawn(async move {
            let lim = me.start_limiter.read().clone();
            let slot = TimedSlot::acquire(&lim, SLOT_MS).await;
            let res = if !sess.is_closed() {
                let slot_ref = slot;
                sess.start(Some(Box::new(move || {
                    drop(slot_ref);
                })))
                .await
            } else {
                Err("disposed".to_string())
            };

            match res {
                Ok(()) => {
                    let screen_off = store().state.read().settings.screen_off_on_connect;
                    let mut is_cur = false;
                    let mut prev_to_dispose: Option<Arc<ScrcpySession>> = None;
                    {
                        let mut di = d2.inner.write();
                        if di.thumb.as_ref().map(|x| Arc::ptr_eq(x, &sess)).unwrap_or(false) {
                            is_cur = true;
                            di.status = "online".to_string();
                            di.error.clear();
                            di.restart_delay_ms = 1000;
                            di.start_fails = 0;
                            di.last_start_error.clear();
                            prev_to_dispose = di.prev_thumb.take();
                            if !sess.options.video && d2.video_w.load(Ordering::Relaxed) == 0 {
                                let (sw, sh) = sess.dimensions();
                                d2.video_w.store(sw, Ordering::Relaxed);
                                d2.video_h.store(sh, Ordering::Relaxed);
                            }
                        }
                    }
                    if let Some(p) = prev_to_dispose {
                        p.dispose();
                    }
                    if is_cur {
                        Self::start_watch(&d2);
                        me.repaint();
                        if screen_off {
                            tokio::time::sleep(Duration::from_millis(600)).await;
                            sess.send(msg::display_power(false));
                        }
                    }
                }
                Err(_) if sess.is_disposed() || me.stopping.load(Ordering::Relaxed) => {
                    sess.dispose();
                }
                Err(e) => {
                    scrcpy::forget_pushed(&sess.addr);
                    let mut current = false;
                    let mut prev_to_dispose: Option<Arc<ScrcpySession>> = None;
                    let learned = Self::learn_from_failure(&d2, &sess, &e);
                    {
                        let mut di = d2.inner.write();
                        if di.thumb.as_ref().map(|x| Arc::ptr_eq(x, &sess)).unwrap_or(false) {
                            current = true;
                            prev_to_dispose = di.prev_thumb.take();
                            if learned {
                                di.restart_delay_ms = 300;
                            } else {
                                di.error = e.clone();
                                di.start_fails += 1;
                                di.last_start_error = e.clone();
                                if di.start_fails >= 3 {
                                    di.restart_delay_ms =
                                        (5000 * (di.start_fails as u64 - 2)).min(30_000);
                                }
                            }
                        }
                    }
                    if let Some(p) = prev_to_dispose {
                        p.dispose();
                    }
                    if current {
                        me.on_thumb_ended(&d2, &sess, &e);
                        Self::write_start_log(&d2, &sess, &e);
                    }
                    sess.dispose();
                }
            }
        });
    }

    fn write_start_log(d: &PhoneDevice, sess: &ScrcpySession, error: &str) {
        let dir = store().data_dir.join("logs");
        let _ = std::fs::create_dir_all(&dir);
        let name: String = sess
            .addr
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' { c } else { '_' })
            .collect();
        let file = dir.join(format!("scrcpy-{name}.log"));
        if file.metadata().map(|m| m.len() > 256 * 1024).unwrap_or(false) {
            let _ = std::fs::remove_file(&file);
        }
        let di = d.inner.read();
        let entry = format!(
            "===== {} · ControlPhone 3.0.1 (Rust) · {} {} · Android {} (SDK {}) · lần lỗi liên tiếp: {}\nLỗi: {error}\n{}\n\n",
            Local::now().format("%Y-%m-%d %H:%M:%S"),
            di.manufacturer,
            di.model,
            di.android,
            di.sdk,
            di.start_fails,
            sess.log_text()
        );
        drop(di);
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .and_then(|mut f| std::io::Write::write_all(&mut f, entry.as_bytes()));
    }

    fn on_thumb_ended(self: &Arc<Self>, d: &Arc<PhoneDevice>, sess: &Arc<ScrcpySession>, reason: &str) {
        let is_cur_fast = d
            .inner
            .read()
            .thumb
            .as_ref()
            .map(|x| Arc::ptr_eq(x, sess))
            .unwrap_or(false);
        if !is_cur_fast {
            return;
        }
        let learned = Self::learn_from_failure(d, sess, reason);

        let mut schedule: Option<(u64, u64)> = None;
        {
            let g = self.inner.read();
            let mut di = d.inner.write();
            if di.thumb.as_ref().map(|x| Arc::ptr_eq(x, sess)).unwrap_or(false) {
                if learned {
                    di.restart_delay_ms = 300;
                }
                di.thumb = None;
                if !self.stopping.load(Ordering::Relaxed) {
                    if let Some(act) = &di.active_addr {
                        if g.serial_to_id.contains_key(act) {
                            di.status = "connecting".to_string();
                            if di.error.is_empty() {
                                di.error = format!("Đang kết nối lại ({reason})");
                            }
                            let delay = di.restart_delay_ms;
                            di.restart_delay_ms = (di.restart_delay_ms * 2).min(15_000);
                            di.restart_seq += 1;
                            schedule = Some((delay, di.restart_seq));
                        }
                    }
                }
            }
        }

        if let Some((delay, seq)) = schedule {
            let me = self.clone();
            let d2 = d.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(delay)).await;
                if me.stopping.load(Ordering::Relaxed) {
                    return;
                }
                let ok = d2.inner.read().restart_seq == seq && d2.inner.read().thumb.is_none();
                if ok {
                    me.ensure_thumb(&d2);
                }
            });
        }
        self.repaint();
    }

    pub fn ensure_hq(self: &Arc<Self>, d: &Arc<PhoneDevice>) {
        if self.stopping.load(Ordering::Relaxed) || d.pending {
            return;
        }
        let opts = self.hq_options(d);
        let addr = {
            let di = d.inner.read();
            if di.hq.is_some() || di.recovery.is_some() {
                return;
            }
            match &di.active_addr {
                Some(a) => a.clone(),
                None => return,
            }
        };

        let dec = {
            let mut di = d.inner.write();
            if di.hq_decoder.is_none() {
                let nd = Arc::new(H264Decoder::new(2));
                let weak_d = Arc::downgrade(d);
                nd.set_need_keyframe(move || {
                    if let Some(dv) = weak_d.upgrade() {
                        let h = dv.inner.read().hq.clone();
                        if let Some(h) = h {
                            h.request_key_frame();
                        }
                    }
                });
                di.hq_decoder = Some(nd);
            }
            let dec = di.hq_decoder.as_ref().unwrap().clone();
            dec.resume();
            dec
        };

        let sess_slot: Arc<Mutex<Option<Weak<ScrcpySession>>>> = Arc::new(Mutex::new(None));
        let sess = {
            let d_pkt = d.clone();
            let mgr_pkt = self.clone();
            let dec_pkt = dec.clone();
            let slot_pkt = sess_slot.clone();

            let mgr_clip = self.clone();

            let d_end = d.clone();
            let mgr_end = self.clone();
            let slot_end = sess_slot.clone();

            let mgr_vis = self.clone();
            let dec_vis = dec.clone();
            let d_sz = d.clone();
            let mgr_sz = self.clone();

            ScrcpySession::new(
                addr,
                opts,
                ScrcpyCallbacks {
                    should_decode: Some(Box::new(move |is_cfg| {
                        if is_cfg || !mgr_vis.minimized.load(Ordering::Relaxed) {
                            true
                        } else {
                            dec_vis.resume();
                            false
                        }
                    })),
                    on_packet: Some(Box::new(move |is_cfg, is_key, data| {
                        let is_current = {
                            let cur = d_pkt.inner.read().hq.as_ref().map(Arc::as_ptr);
                            let me = slot_pkt
                                .lock()
                                .as_ref()
                                .and_then(|w| w.upgrade())
                                .map(|a| Arc::as_ptr(&a));
                            cur.is_some() && cur == me
                        };
                        if is_current {
                            let prev = dec_pkt.output.frame_count();
                            dec_pkt.feed(is_cfg, is_key, data);
                            if dec_pkt.output.frame_count() > prev {
                                mgr_pkt.repaint();
                            }
                        }
                    })),
                    on_size: Some(Box::new(move |w, h| {
                        d_sz.video_w.store(w, Ordering::Relaxed);
                        d_sz.video_h.store(h, Ordering::Relaxed);
                        if let Some(t) = d_sz.inner.read().thumb.as_ref() {
                            t.set_dimensions(w, h);
                        }
                        mgr_sz.repaint();
                    })),
                    on_clipboard: Some(Box::new(move |txt| {
                        if let Some(cb) = mgr_clip.on_clipboard.lock().as_ref() {
                            cb(txt);
                        }
                    })),
                    on_ended: Some(Box::new(move |reason| {
                        let Some(me) = slot_end.lock().as_ref().and_then(|w| w.upgrade()) else {
                            return;
                        };
                        let (is_cur, act_addr) = {
                            let mut di = d_end.inner.write();
                            if di.hq.as_ref().map(|x| Arc::ptr_eq(x, &me)).unwrap_or(false) {
                                di.hq = None;
                                (true, di.active_addr.clone())
                            } else {
                                (false, None)
                            }
                        };
                        if !is_cur {
                            return;
                        }
                        let still_attached = act_addr
                            .as_ref()
                            .map(|a| mgr_end.inner.read().serial_to_id.contains_key(a))
                            .unwrap_or(false);
                        let learned = Self::learn_from_failure(&d_end, &me, &reason);
                        let retry = still_attached
                            && !mgr_end.stopping.load(Ordering::Relaxed)
                            && d_end.hq_refs.load(Ordering::Relaxed) > 0
                            && d_end.inner.read().hq_fails < 3;
                        if retry {
                            let m2 = mgr_end.clone();
                            let d2 = d_end.clone();
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(if learned {
                                    300
                                } else {
                                    1500
                                }))
                                .await;
                                if d2.hq_refs.load(Ordering::Relaxed) > 0 {
                                    m2.ensure_hq(&d2);
                                }
                            });
                        }
                    })),
                },
            )
        };
        *sess_slot.lock() = Some(Arc::downgrade(&sess));
        d.inner.write().hq = Some(sess.clone());

        let me = self.clone();
        let d2 = d.clone();
        tokio::spawn(async move {
            match sess.start(None).await {
                Ok(()) => {
                    let mut di = d2.inner.write();
                    di.hq_fails = 0;
                    if me.single_addr.read().is_some() {
                        di.status = "online".to_string();
                        di.error.clear();
                    }
                    drop(di);
                    me.repaint();
                }
                Err(_) if sess.is_disposed() || me.stopping.load(Ordering::Relaxed) => {
                    let mut di = d2.inner.write();
                    if di.hq.as_ref().map(|x| Arc::ptr_eq(x, &sess)).unwrap_or(false) {
                        di.hq = None;
                    }
                    drop(di);
                    sess.dispose();
                }
                Err(e) => {
                    scrcpy::forget_pushed(&sess.addr);
                    let learned = Self::learn_from_failure(&d2, &sess, &e);
                    let was_cur = {
                        let mut di = d2.inner.write();
                        if di.hq.as_ref().map(|x| Arc::ptr_eq(x, &sess)).unwrap_or(false) {
                            di.hq = None;
                            if !learned {
                                di.hq_fails += 1;
                            }
                            true
                        } else {
                            false
                        }
                    };
                    sess.dispose();
                    if !was_cur {
                        return;
                    }
                    if learned {
                        tokio::time::sleep(Duration::from_millis(300)).await;
                        if d2.hq_refs.load(Ordering::Relaxed) > 0 {
                            me.ensure_hq(&d2);
                        }
                        return;
                    }
                    me.toast(
                        format!("Không mở được luồng nét ({}): {e}", me.label_of(&d2)),
                        true,
                    );
                }
            }
        });
    }

    pub fn set_boost(self: &Arc<Self>, d: &Arc<PhoneDevice>, on: bool) {
        if !on {
            let seq = {
                let mut di = d.inner.write();
                if di.boost.is_none() {
                    return;
                }
                di.boost_off_seq += 1;
                di.boost_off_seq
            };
            let me = self.clone();
            let d2 = d.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(4)).await;
                if d2.inner.read().boost_off_seq == seq {
                    me.clear_boost(&d2);
                }
            });
            return;
        }

        d.inner.write().boost_off_seq += 1;
        if self.stopping.load(Ordering::Relaxed)
            || d.pending
            || !d.is_online()
            || !self.thumb_wants_video(d)
            || d.in_recovery()
        {
            return;
        }
        let s = store().state.read().settings.clone();
        if s.thumb_fps >= 20 {
            return;
        }
        if d.inner.read().boost.is_some() {
            return;
        }

        // Giới hạn tối đa MAX_BOOSTS máy tăng tốc cùng lúc
        let mut active_boosts: Vec<(u64, Arc<PhoneDevice>)> = self
            .devices()
            .into_iter()
            .filter_map(|x| {
                let di = x.inner.read();
                di.boost.as_ref().map(|_| (di.boost_since, x.clone()))
            })
            .collect();
        active_boosts.sort_by_key(|x| x.0);
        while active_boosts.len() >= MAX_BOOSTS {
            let (_, old) = active_boosts.remove(0);
            self.clear_boost(&old);
        }

        let (addr, enc, prefer_hw, codec_opts, dec) = {
            let mut di = d.inner.write();
            let Some(a) = di.active_addr.clone() else { return };
            let enc = if s.software_encoder && !di.no_sw_encoder {
                Some(SW_ENCODER.to_string())
            } else {
                None
            };
            let prefer_hw = !s.software_encoder && !di.no_sw_encoder;
            let codec_opts = !di.no_codec_options;
            if di.boost_decoder.is_none() {
                di.boost_decoder = Some(Arc::new(H264Decoder::new(1)));
            }
            let dec = di.boost_decoder.as_ref().unwrap().clone();
            dec.resume();
            di.boost_since = now_ms();
            (a, enc, prefer_hw, codec_opts, dec)
        };

        let frames0 = dec.output.frame_count();
        let ready_flag = Arc::new(AtomicBool::new(false));
        let sess_slot: Arc<Mutex<Option<Weak<ScrcpySession>>>> = Arc::new(Mutex::new(None));
        let sess = {
            let d_pkt = d.clone();
            let mgr_pkt = self.clone();
            let dec_pkt = dec.clone();
            let slot_pkt = sess_slot.clone();
            let rf = ready_flag.clone();

            let d_end = d.clone();
            let mgr_end = self.clone();
            let slot_end = sess_slot.clone();

            let d_vis = d.clone();
            let mgr_vis = self.clone();

            ScrcpySession::new(
                addr,
                ScrcpyOptions {
                    max_size: s.thumb_max_size,
                    bit_rate: s.thumb_bit_rate.max(1_000_000),
                    max_fps: BOOST_FPS,
                    power_on: false,
                    stay_awake: false,
                    video: true,
                    encoder: enc,
                    prefer_hardware: prefer_hw,
                    codec_options: codec_opts,
                },
                ScrcpyCallbacks {
                    should_decode: Some(Box::new(move |is_cfg| {
                        is_cfg
                            || (d_vis.visible.load(Ordering::Relaxed)
                                && mgr_vis.live.load(Ordering::Relaxed)
                                && !mgr_vis.minimized.load(Ordering::Relaxed))
                    })),
                    on_packet: Some(Box::new(move |is_cfg, is_key, data| {
                        let is_cur = {
                            let cur = d_pkt.inner.read().boost.as_ref().map(Arc::as_ptr);
                            let me = slot_pkt.lock().as_ref().and_then(|w| w.upgrade()).map(|a| Arc::as_ptr(&a));
                            cur.is_some() && cur == me
                        };
                        if !is_cur {
                            return;
                        }
                        dec_pkt.feed(is_cfg, is_key, data);
                        if !rf.load(Ordering::Relaxed) && dec_pkt.output.frame_count() > frames0 {
                            rf.store(true, Ordering::Relaxed);
                            d_pkt.boost_ready.store(true, Ordering::Release);
                            dec_pkt.output.mark_dirty();
                        }
                        mgr_pkt.repaint();
                    })),
                    on_size: None,
                    on_clipboard: None,
                    on_ended: Some(Box::new(move |reason| {
                        let Some(me) = slot_end.lock().as_ref().and_then(|w| w.upgrade()) else {
                            return;
                        };
                        Self::learn_from_failure(&d_end, &me, &reason);
                        let is_cur = d_end
                            .inner
                            .read()
                            .boost
                            .as_ref()
                            .map(|x| Arc::ptr_eq(x, &me))
                            .unwrap_or(false);
                        if is_cur {
                            mgr_end.clear_boost(&d_end);
                        }
                    })),
                },
            )
        };
        *sess_slot.lock() = Some(Arc::downgrade(&sess));
        d.inner.write().boost = Some(sess.clone());

        let me = self.clone();
        let d2 = d.clone();
        tokio::spawn(async move {
            if let Err(e) = sess.start(None).await {
                Self::learn_from_failure(&d2, &sess, &e);
                let is_cur = d2
                    .inner
                    .read()
                    .boost
                    .as_ref()
                    .map(|x| Arc::ptr_eq(x, &sess))
                    .unwrap_or(false);
                if is_cur {
                    me.clear_boost(&d2);
                }
                sess.dispose();
            }
        });
    }

    pub fn clear_boost(&self, d: &Arc<PhoneDevice>) {
        d.boost_ready.store(false, Ordering::Release);
        let (b, dec, tdec) = {
            let mut di = d.inner.write();
            let b = di.boost.take();
            let dec = di.boost_decoder.take();
            di.boost_off_seq += 1;
            (b, dec, di.thumb_decoder.clone())
        };
        if let Some(td) = tdec {
            td.output.mark_dirty();
        }
        if let Some(b) = b {
            b.dispose();
        }
        if let Some(dec) = dec {
            dec.dispose();
        }
        self.repaint();
    }

    fn trim_hq_decoders(&self, just_closed: &PhoneDevice) {
        let mut to_dispose = Vec::new();
        {
            let mut g = self.inner.write();
            g.hq_recent.retain(|x| x != &just_closed.id);
            g.hq_recent.push(just_closed.id.clone());
            let mut i = 0;
            while i < g.hq_recent.len() && g.hq_recent.len() > KEEP_HQ_DECODERS {
                let id = g.hq_recent[i].clone();
                if let Some(dev) = g.by_id.get(&id).cloned() {
                    if dev.hq_refs.load(Ordering::Relaxed) > 0 {
                        i += 1;
                        continue;
                    }
                    g.hq_recent.remove(i);
                    if let Some(dec) = dev.inner.write().hq_decoder.take() {
                        to_dispose.push(dec);
                    }
                } else {
                    g.hq_recent.remove(i);
                }
            }
        }
        for dec in to_dispose {
            dec.dispose();
        }
    }

    fn sync_thumb_mode(self: &Arc<Self>, d: &Arc<PhoneDevice>) {
        if d.pending || d.active_addr().is_none() || d.in_recovery() {
            return;
        }
        let want_video = self.thumb_wants_video(d);
        if !want_video {
            self.clear_boost(d);
        }
        let cur_same = d
            .inner
            .read()
            .thumb
            .as_ref()
            .map(|t| t.options.video == want_video)
            .unwrap_or(false);
        if cur_same {
            return;
        }

        // Mở rồi đóng phóng to thật nhanh: phiên cũ PrevThumb còn chạy và khớp chế độ -> tận dụng lại luôn!
        let reused = {
            let mut di = d.inner.write();
            di.restart_seq += 1;
            if di
                .prev_thumb
                .as_ref()
                .map(|p| p.is_running() && p.options.video == want_video)
                .unwrap_or(false)
            {
                let prev = di.prev_thumb.take().unwrap();
                let old_t = di.thumb.replace(prev.clone());
                di.status = "online".to_string();
                di.error.clear();
                let mut has_prev_frame = false;
                if let Some(td) = &di.thumb_decoder {
                    td.resume();
                    has_prev_frame = td.output.frame_count() > 0;
                }
                Some((prev, old_t, has_prev_frame))
            } else {
                None
            }
        };
        if let Some((prev, old_t, has_prev_frame)) = reused {
            if let Some(t) = old_t {
                t.dispose();
            }
            if has_prev_frame {
                d.has_frame.store(true, Ordering::Relaxed);
            }
            prev.request_key_frame();
            Self::start_watch(d);
            self.repaint();
            return;
        }

        let (to_dispose_prev, to_dispose_cur) = {
            let mut di = d.inner.write();
            let t = di.thumb.take();
            if !want_video {
                if let Some(td) = &di.thumb_decoder {
                    td.park();
                }
            }
            match t {
                Some(cur) if cur.is_running() => {
                    let old_p = di.prev_thumb.replace(cur);
                    (old_p, None)
                }
                other => (None, other),
            }
        };
        if let Some(p) = to_dispose_prev {
            p.dispose();
        }
        if let Some(c) = to_dispose_cur {
            c.dispose();
        }
        d.has_frame.store(false, Ordering::Relaxed);
        self.ensure_thumb(d);
        self.repaint();
    }

    fn stop_sessions_on(&self, d: &Arc<PhoneDevice>) {
        self.clear_boost(d);
        let (p, t, h) = {
            let mut di = d.inner.write();
            di.restart_seq += 1;
            (di.prev_thumb.take(), di.thumb.take(), di.hq.take())
        };
        if let Some(x) = p { x.dispose(); }
        if let Some(x) = t { x.dispose(); }
        if let Some(x) = h { x.dispose(); }
    }

    pub fn restart_sessions(self: &Arc<Self>, d: &Arc<PhoneDevice>) {
        if d.in_recovery() {
            let (old, addr) = {
                let mut di = d.inner.write();
                (di.recovery.take(), di.active_addr.clone())
            };
            if let Some(r) = old {
                r.dispose();
            }
            if let Some(a) = addr {
                self.start_recovery(d, &a);
            }
            return;
        }
        self.stop_sessions_on(d);
        {
            let mut di = d.inner.write();
            di.restart_delay_ms = 1000;
            di.start_fails = 0;
        }
        d.has_frame.store(false, Ordering::Relaxed);
        self.ensure_thumb(d);
        if d.hq_refs.load(Ordering::Relaxed) > 0 {
            self.ensure_hq(d);
        }
    }

    pub fn restart_all(self: &Arc<Self>) {
        for d in self
            .devices()
            .into_iter()
            .filter(|x| !x.pending && x.active_addr().is_some())
        {
            self.restart_sessions(&d);
        }
    }

    pub fn acquire_hq(self: &Arc<Self>, d: &Arc<PhoneDevice>) {
        self.clear_boost(d);
        let prev = d.hq_refs.fetch_add(1, Ordering::AcqRel);
        let rec = {
            let mut di = d.inner.write();
            di.hq_fails = 0;
            di.recovery.clone()
        };
        if let Some(r) = rec {
            r.set_hq_active(true);
        } else {
            self.ensure_hq(d);
        }
        if prev == 0 {
            self.sync_thumb_mode(d);
        }
        self.repaint();
    }

    pub fn release_hq(self: &Arc<Self>, d: &Arc<PhoneDevice>) {
        let prev = d.hq_refs.load(Ordering::Acquire);
        if prev == 0 {
            return;
        }
        let next = prev - 1;
        d.hq_refs.store(next, Ordering::Release);
        if next == 0 {
            let (h, rec) = {
                let mut di = d.inner.write();
                (di.hq.take(), di.recovery.clone())
            };
            if let Some(r) = rec {
                r.set_hq_active(false);
            }
            if let Some(h) = h {
                h.dispose();
            }
            self.trim_hq_decoders(d);
            self.sync_thumb_mode(d);
        }
        self.repaint();
    }

    pub fn set_paused(self: &Arc<Self>, ids: &[String], paused: bool) -> usize {
        let mut changed = 0usize;
        for id in ids {
            let Some(d) = self.get(id) else { continue };
            if d.pending {
                continue;
            }
            let cur = store().meta(id).paused;
            if cur == paused {
                continue;
            }
            store().update_meta(id, |m| m.paused = paused);
            changed += 1;
            if d.active_addr().is_some() {
                self.sync_thumb_mode(&d);
            }
        }
        self.repaint();
        changed
    }

    pub fn set_solo(self: &Arc<Self>, ids: Option<Vec<String>>) {
        {
            let mut st = store().state.write();
            st.solo = ids.filter(|v| !v.is_empty()).map(|mut v| {
                v.dedup();
                v
            });
        }
        store().save();
        for d in self
            .devices()
            .into_iter()
            .filter(|x| !x.pending && x.active_addr().is_some())
        {
            self.sync_thumb_mode(&d);
        }
        self.repaint();
    }

    pub fn remove_offline(&self) {
        let offline: Vec<Arc<PhoneDevice>> = self
            .devices()
            .into_iter()
            .filter(|x| !x.pending && x.active_addr().is_none())
            .collect();
        for d in offline {
            self.stop_sessions_on(&d);
            {
                let mut g = self.inner.write();
                g.hq_recent.retain(|x| x != &d.id);
                Self::remove_locked(&mut g, &d.id);
            }
            d.dispose_decoders();
        }
        self.repaint();
    }

    // ==================== VISIBILITY & WATCHDOG ====================

    fn start_watch(d: &PhoneDevice) {
        let fc = d.frames().map(|f| f.frame_count()).unwrap_or(0);
        let mut di = d.inner.write();
        di.watching = true;
        di.watch_since = now_ms();
        di.watch_frames = fc;
        di.watch_kf = false;
        di.watch_resets = 0;
    }

    pub fn set_visible(&self, d: &Arc<PhoneDevice>, vis: bool) {
        let old = d.visible.swap(vis, Ordering::Relaxed);
        if old == vis {
            return;
        }
        if vis {
            let (td, t) = {
                let di = d.inner.read();
                (di.thumb_decoder.clone(), di.thumb.clone())
            };
            if let Some(td) = td {
                td.resume();
            }
            if let Some(t) = t {
                t.request_key_frame();
            }
            Self::start_watch(d);
        } else {
            self.clear_boost(d);
            let td = d.inner.read().thumb_decoder.clone();
            if let Some(td) = td {
                td.park();
            }
        }
    }

    pub fn set_live(&self, live: bool) {
        self.live.store(live, Ordering::Relaxed);
        for d in self.devices() {
            if live && d.visible.load(Ordering::Relaxed) {
                let (td, t) = {
                    let di = d.inner.read();
                    (di.thumb_decoder.clone(), di.thumb.clone())
                };
                if let Some(td) = td {
                    td.resume();
                }
                if let Some(t) = t {
                    t.request_key_frame();
                }
                Self::start_watch(&d);
            } else if !live {
                self.clear_boost(&d);
                let td = d.inner.read().thumb_decoder.clone();
                if let Some(td) = td {
                    td.park();
                }
            }
        }
        self.repaint();
    }

    pub fn set_minimized(&self, min: bool) {
        let prev = self.minimized.swap(min, Ordering::AcqRel);
        if prev == min {
            return;
        }
        for d in self.devices() {
            if min {
                self.clear_boost(&d);
                let td = d.inner.read().thumb_decoder.clone();
                if let Some(td) = td {
                    td.park();
                }
            } else {
                if d.visible.load(Ordering::Relaxed) && self.live.load(Ordering::Relaxed) {
                    let (td, t) = {
                        let di = d.inner.read();
                        (di.thumb_decoder.clone(), di.thumb.clone())
                    };
                    if let Some(td) = td {
                        td.resume();
                    }
                    if let Some(t) = t {
                        t.request_key_frame();
                    }
                    Self::start_watch(&d);
                }
                if d.hq_refs.load(Ordering::Relaxed) > 0 {
                    let (hd, h) = {
                        let di = d.inner.read();
                        (di.hq_decoder.clone(), di.hq.clone())
                    };
                    if let Some(hd) = hd {
                        hd.resume();
                    }
                    if let Some(h) = h {
                        h.request_key_frame();
                    }
                }
            }
        }
        if !min {
            self.repaint();
        }
    }

    pub fn watch_tick(&self) {
        if self.minimized.load(Ordering::Relaxed) {
            return;
        }
        let now = now_ms();
        let live = self.live.load(Ordering::Relaxed);
        for d in self.devices() {
            let vis = d.visible.load(Ordering::Relaxed);
            let zoomed = d.zoomed();
            let paused = d.paused();

            let mut ask_kf: Option<(Option<Arc<H264Decoder>>, Arc<ScrcpySession>)> = None;
            {
                let mut di = d.inner.write();
                if !di.watching {
                    continue;
                }
                let video_thumb = di.thumb.as_ref().filter(|t| t.options.video).cloned();
                if !vis || !live || zoomed || paused || d.pending || video_thumb.is_none() {
                    di.watching = false;
                    continue;
                }
                if di.status != "online" {
                    di.watch_since = now;
                    di.watch_kf = false;
                    continue;
                }
                let cur_frames = di
                    .thumb_decoder
                    .as_ref()
                    .map(|td| td.output.frame_count())
                    .unwrap_or(0);
                if cur_frames > di.watch_frames {
                    di.watching = false;
                    continue;
                }
                let age = now.saturating_sub(di.watch_since);
                let t = video_thumb.unwrap();
                if age > 6000 {
                    if di.watch_resets >= 3 {
                        di.watching = false;
                        continue;
                    }
                    di.watch_since = now;
                    di.watch_kf = true;
                    di.watch_resets += 1;
                    ask_kf = Some((di.thumb_decoder.clone(), t));
                } else if age > 2500 && !di.watch_kf {
                    di.watch_kf = true;
                    ask_kf = Some((None, t));
                }
            }
            if let Some((dec, t)) = ask_kf {
                if let Some(dec) = dec {
                    dec.flush_and_wait_key();
                }
                t.request_key_frame();
            }
        }
    }

    // ==================== RECOVERY (TWRP) ====================

    fn attach_recovery(self: &Arc<Self>, addr: &str) {
        let wifi = adb::is_wifi_serial(addr);
        let id = if wifi {
            store()
                .state
                .read()
                .devices
                .iter()
                .find(|(_, m)| m.wifi.as_deref() == Some(addr))
                .map(|(k, _)| k.clone())
                .unwrap_or_else(|| format!("wifi:{addr}"))
        } else {
            adb::split_addr(addr).0.to_string()
        };

        let d = {
            let mut g = self.inner.write();
            if g.recovery_addrs.contains_key(addr) {
                return;
            }
            Self::remove_locked(&mut g, &format!("pending:{addr}"));
            let d = if let Some(ex) = g.by_id.get(&id).cloned() {
                ex
            } else {
                let nd = PhoneDevice::new(id.clone(), false);
                Self::add_locked(&mut g, nd.clone());
                nd
            };
            g.recovery_addrs.insert(addr.to_string(), id);
            d
        };
        self.stop_sessions_on(&d);
        {
            let mut di = d.inner.write();
            di.transports
                .insert(addr.to_string(), if wifi { "wifi" } else { "usb" }.to_string());
            di.active_addr = Some(addr.to_string());
        }
        self.start_recovery(&d, addr);
    }

    fn start_recovery(self: &Arc<Self>, d: &Arc<PhoneDevice>, addr: &str) {
        let rec_slot: Arc<Mutex<Option<Weak<RecoverySession>>>> = Arc::new(Mutex::new(None));
        let rec = {
            let d_info = d.clone();
            let mgr_info = self.clone();
            let slot_info = rec_slot.clone();

            let d_frm = d.clone();
            let mgr_frm = self.clone();

            let d_end = d.clone();
            let mgr_end = self.clone();
            let slot_end = rec_slot.clone();

            RecoverySession::new(
                addr.to_string(),
                Box::new(move || {
                    let Some(me) = slot_info.lock().as_ref().and_then(|w| w.upgrade()) else {
                        return;
                    };
                    if d_info
                        .inner
                        .read()
                        .recovery
                        .as_ref()
                        .map(|x| Arc::ptr_eq(x, &me))
                        .unwrap_or(false)
                    {
                        d_info
                            .video_w
                            .store(me.screen_w.load(Ordering::Relaxed), Ordering::Relaxed);
                        d_info
                            .video_h
                            .store(me.screen_h.load(Ordering::Relaxed), Ordering::Relaxed);
                        mgr_info.repaint();
                    }
                }),
                Box::new(move || {
                    d_frm.has_frame.store(true, Ordering::Relaxed);
                    mgr_frm.repaint();
                }),
                Box::new(move |reason| {
                    let Some(me) = slot_end.lock().as_ref().and_then(|w| w.upgrade()) else {
                        return;
                    };
                    mgr_end.on_recovery_ended(&d_end, &me, &reason);
                }),
            )
        };
        rec.set_hq_active(d.hq_refs.load(Ordering::Relaxed) > 0);
        *rec_slot.lock() = Some(Arc::downgrade(&rec));
        {
            let mut di = d.inner.write();
            di.recovery = Some(rec.clone());
            di.status = "connecting".to_string();
            di.error.clear();
        }
        d.has_frame.store(false, Ordering::Relaxed);
        self.repaint();

        let me = self.clone();
        let d2 = d.clone();
        tokio::spawn(async move {
            match rec.start().await {
                Ok(()) => {
                    let mut di = d2.inner.write();
                    if di.recovery.as_ref().map(|x| Arc::ptr_eq(x, &rec)).unwrap_or(false) {
                        di.status = "online".to_string();
                        di.error.clear();
                        let nm = rec.name.lock().clone();
                        let dv = rec.device.lock().clone();
                        di.model = if dv.is_empty() { nm } else { format!("{nm} · {dv}") };
                        di.android.clear();
                        di.battery = None;
                    }
                    drop(di);
                    me.repaint();
                }
                Err(e) => {
                    if d2
                        .inner
                        .read()
                        .recovery
                        .as_ref()
                        .map(|x| Arc::ptr_eq(x, &rec))
                        .unwrap_or(false)
                    {
                        d2.inner.write().error = e;
                    }
                    rec.dispose();
                }
            }
        });
    }

    fn on_recovery_ended(
        self: &Arc<Self>,
        d: &Arc<PhoneDevice>,
        rec: &Arc<RecoverySession>,
        reason: &str,
    ) {
        let is_cur_fast = d
            .inner
            .read()
            .recovery
            .as_ref()
            .map(|x| Arc::ptr_eq(x, rec))
            .unwrap_or(false);
        if !is_cur_fast {
            return;
        }
        let addr = rec.addr.clone();
        let should_retry = {
            let g = self.inner.read();
            let mut di = d.inner.write();
            if !di.recovery.as_ref().map(|x| Arc::ptr_eq(x, rec)).unwrap_or(false) {
                return;
            }
            di.recovery = None;
            if self.stopping.load(Ordering::Relaxed) || !g.recovery_addrs.contains_key(&addr) {
                false
            } else {
                di.status = "connecting".to_string();
                if di.error.is_empty() {
                    di.error = reason.to_string();
                }
                true
            }
        };
        d.has_frame.store(false, Ordering::Relaxed);
        self.repaint();
        if should_retry {
            let me = self.clone();
            let d2 = d.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(4)).await;
                if me.stopping.load(Ordering::Relaxed) {
                    return;
                }
                let ok = me.inner.read().recovery_addrs.contains_key(&addr)
                    && d2.inner.read().recovery.is_none()
                    && d2.active_addr().as_deref() == Some(addr.as_str());
                if ok {
                    me.start_recovery(&d2, &addr);
                }
            });
        }
    }

    fn detach_recovery(self: &Arc<Self>, addr: &str) {
        let Some(d) = ({
            let mut g = self.inner.write();
            g.recovery_addrs
                .remove(addr)
                .and_then(|id| g.by_id.get(&id).cloned())
        }) else {
            return;
        };
        let r = {
            let mut di = d.inner.write();
            let r = di.recovery.take();
            di.transports.remove(addr);
            if di.active_addr.as_deref() == Some(addr) {
                di.active_addr = None;
            }
            r
        };
        if let Some(r) = r {
            r.dispose();
        }
        d.has_frame.store(false, Ordering::Relaxed);
        self.choose_transport(&d);
        self.repaint();
    }

    // ==================== BATTERY / IP / SCREEN INFO ====================

    pub fn refresh_all_info(self: &Arc<Self>) {
        for d in self
            .devices()
            .into_iter()
            .filter(|x| !x.pending && x.active_addr().is_some())
        {
            self.refresh_info(&d);
        }
    }

    pub fn refresh_info(self: &Arc<Self>, d: &Arc<PhoneDevice>) {
        if d.info_busy.swap(true, Ordering::AcqRel) {
            return;
        }
        let Some(addr) = d.active_addr() else {
            d.info_busy.store(false, Ordering::Release);
            return;
        };
        if d.in_recovery() {
            d.info_busy.store(false, Ordering::Release);
            return;
        }

        let me = self.clone();
        let d2 = d.clone();
        tokio::spawn(async move {
            let res = async {
                let _slot = TimedSlot::acquire(&me.info_limiter, 3000).await;
                adb::shell(
                    &addr,
                    "dumpsys battery | grep -E '^  (level|AC powered|USB powered|Wireless powered|temperature):'; \
                     ip -o -f inet addr show scope global 2>/dev/null | awk '{print \"IF=\" $2 \" \" $4}'; \
                     dumpsys power | grep -m1 -E 'mWakefulness='",
                    10_000,
                )
                .await
            }
            .await;

            if let Ok(o) = res {
                static RE_LVL: OnceLock<Regex> = OnceLock::new();
                static RE_TMP: OnceLock<Regex> = OnceLock::new();
                static RE_WAKE: OnceLock<Regex> = OnceLock::new();
                static RE_PWR: OnceLock<Regex> = OnceLock::new();

                let level = RE_LVL
                    .get_or_init(|| Regex::new(r"level:\s*(\d+)").unwrap())
                    .captures(&o)
                    .and_then(|c| c[1].parse::<i32>().ok());
                let temp = RE_TMP
                    .get_or_init(|| Regex::new(r"temperature:\s*(-?\d+)").unwrap())
                    .captures(&o)
                    .and_then(|c| c[1].parse::<i32>().ok())
                    .filter(|&t| t > 0)
                    .map(|t| t as f64 / 10.0);
                let charging = RE_PWR
                    .get_or_init(|| Regex::new(r"(AC|USB|Wireless) powered:\s*true").unwrap())
                    .is_match(&o);
                let ip = Self::extract_eth_or_wlan_ip(&o);
                let screen_on = RE_WAKE
                    .get_or_init(|| Regex::new(r"mWakefulness=(\w+)").unwrap())
                    .captures(&o)
                    .map(|c| &c[1] == "Awake");

                let changed = {
                    let mut di = d2.inner.write();
                    let before = (di.battery, di.charging, di.ip.clone(), di.screen_on);
                    di.battery = level;
                    di.temp = temp;
                    di.charging = charging;
                    // Xoá luôn IP cũ nếu máy đã tắt WiFi/mạng để không chặn quét LAN khi router cấp lại IP đó cho máy khác!
                    di.ip = ip.clone();
                    di.screen_on = screen_on;
                    before != (di.battery, di.charging, di.ip.clone(), di.screen_on)
                };

                if !ip.is_empty() {
                    let new_xw = format!("{ip}:15555");
                    let need_upd = store()
                        .state
                        .read()
                        .devices
                        .get(&d2.id)
                        .and_then(|m| m.xwdb.as_ref())
                        .map(|xw| xw != &new_xw)
                        .unwrap_or(false);
                    if need_upd {
                        store().update_meta(&d2.id, |m| m.xwdb = Some(new_xw));
                    }
                }
                if changed {
                    me.repaint();
                }
            }
            d2.info_busy.store(false, Ordering::Release);
        });
    }

    // ==================== OTG / LAN & WIFI RECONNECT & XWDB HEAL ====================

    pub fn parse_ports(s: &str) -> Vec<u16> {
        let mut out = Vec::new();
        for tok in s.split([',', ' ', ';']) {
            if let Ok(v) = tok.trim().parse::<u32>() {
                if (1..65536).contains(&v) && !out.contains(&(v as u16)) {
                    out.push(v as u16);
                }
            }
        }
        if out.is_empty() {
            vec![5555]
        } else {
            out
        }
    }

    pub fn pick_lan_targets(open: &[(String, u16)], ports: &[u16]) -> Vec<String> {
        let mut by_ip: BTreeMap<&str, u16> = BTreeMap::new();
        for (ip, p) in open {
            let rank = ports.iter().position(|x| x == p).unwrap_or(usize::MAX);
            match by_ip.get(ip.as_str()) {
                None => {
                    by_ip.insert(ip.as_str(), *p);
                }
                Some(prev) => {
                    let prev_rank = ports.iter().position(|x| x == prev).unwrap_or(usize::MAX);
                    if rank < prev_rank {
                        by_ip.insert(ip.as_str(), *p);
                    }
                }
            }
        }
        by_ip
            .into_iter()
            .map(|(ip, p)| format!("{ip}:{p}"))
            .collect()
    }

    fn try_parse_host_port(addr: &str) -> Option<(&str, u16)> {
        let clean = addr.split("@t").next()?.trim();
        let colon = clean.rfind(':')?;
        if colon == 0 || colon + 1 >= clean.len() {
            return None;
        }
        let host = clean[..colon].trim();
        let port = clean[colon + 1..].parse::<u16>().ok()?;
        if host.is_empty() || port == 0 {
            return None;
        }
        Some((host, port))
    }

    pub fn select_wifi_reconnect_targets(
        devices: &BTreeMap<String, DeviceMeta>,
        active_by_id: &HashMap<String, Arc<PhoneDevice>>,
        serial_states: &HashMap<String, String>,
        backoff: &HashMap<String, (u32, u64)>,
        now_ms: u64,
    ) -> Vec<String> {
        let usb_ips: HashSet<String> = active_by_id
            .values()
            .filter(|d| d.has_usb())
            .map(|d| d.inner.read().ip.to_ascii_lowercase())
            .filter(|ip| !ip.is_empty())
            .collect();
        let wifi_ips: HashSet<String> = serial_states
            .keys()
            .filter(|a| adb::is_wifi_serial(a))
            .filter_map(|a| a.split(':').next().map(|s| s.to_ascii_lowercase()))
            .collect();

        let mut seen = HashSet::new();
        let mut targets = Vec::new();
        for (id, meta) in devices {
            let Some(wifi) = meta.wifi.as_deref() else { continue };
            if wifi.is_empty() || serial_states.contains_key(wifi) {
                continue;
            }
            let d = active_by_id.get(id);
            let has_active = d.map(|x| x.active_addr().is_some()).unwrap_or(false);
            let prefer_wifi = d
                .map(|x| has_active && meta.prefer.as_deref() == Some("wifi") && !x.has_wifi())
                .unwrap_or(false);
            if has_active && !prefer_wifi {
                continue;
            }
            if !prefer_wifi {
                if let Some((host, _)) = Self::try_parse_host_port(wifi) {
                    let hl = host.to_ascii_lowercase();
                    if usb_ips.contains(&hl) || wifi_ips.contains(&hl) {
                        continue;
                    }
                }
            }
            if let Some((_, next_at)) = backoff.get(wifi) {
                if now_ms < *next_at {
                    continue;
                }
            }
            if seen.insert(wifi.to_ascii_lowercase()) {
                targets.push(wifi.to_string());
            }
        }
        targets
    }

    async fn auto_reconnect_wifi(self: &Arc<Self>) {
        if !store().state.read().settings.auto_reconnect_wifi
            || self.stopping.load(Ordering::Relaxed)
            || self.single_addr.read().is_some()
        {
            return;
        }
        {
            let mut g = self.inner.write();
            if g.wifi_busy {
                return;
            }
            g.wifi_busy = true;
        }

        // Không bao giờ lồng khoá `store().state` và `self.inner` (tránh ABBA deadlock!)
        let devices_snapshot = store().state.read().devices.clone();
        let targets = {
            let g = self.inner.read();
            Self::select_wifi_reconnect_targets(
                &devices_snapshot,
                &g.by_id,
                &g.serial_states,
                &g.wifi_backoff,
                now_ms(),
            )
        };

        if !targets.is_empty() {
            let mut ip_probes = Vec::new();
            let mut non_ip = Vec::new();
            let mut orig_map: HashMap<(String, u16), String> = HashMap::new();
            for t in targets {
                if let Some((h, p)) = Self::try_parse_host_port(&t) {
                    if h.parse::<IpAddr>().is_ok() {
                        let hs = h.to_string();
                        orig_map.insert((hs.clone(), p), t);
                        ip_probes.push((hs, p));
                    } else {
                        non_ip.push(t);
                    }
                }
            }

            let open_set: HashSet<(String, u16)> =
                adb::scan_tcp_ports(ip_probes.clone(), 500, &self.stopping)
                    .await
                    .into_iter()
                    .collect();

            let mut reachable = non_ip;
            {
                let mut g = self.inner.write();
                let ts = now_ms();
                for hp in ip_probes {
                    if let Some(orig) = orig_map.remove(&hp) {
                        if open_set.contains(&hp) {
                            reachable.push(orig);
                        } else {
                            let fails = g.wifi_backoff.get(&orig).map(|x| x.0 + 1).unwrap_or(1);
                            let wait = (20_000u64 << fails.min(5)).min(600_000);
                            g.wifi_backoff.insert(orig, (fails, ts + wait));
                        }
                    }
                }
            }

            let sem = Arc::new(Semaphore::new(4));
            let mut tasks = Vec::new();
            for t in reachable {
                if self.stopping.load(Ordering::Relaxed) {
                    break;
                }
                let sem = sem.clone();
                let me = self.clone();
                tasks.push(tokio::spawn(async move {
                    let Ok(_p) = sem.acquire().await else { return };
                    if me.stopping.load(Ordering::Relaxed) {
                        return;
                    }
                    let (_, out) =
                        adb::run_adb(&["connect".to_string(), t.clone()], 6000, Some(&me.stopping))
                            .await;
                    let low = out.to_ascii_lowercase();
                    let ok = low.contains("connected to") && !low.contains("unable");
                    let mut g = me.inner.write();
                    if ok {
                        g.wifi_backoff.remove(&t);
                    } else {
                        let fails = g.wifi_backoff.get(&t).map(|x| x.0 + 1).unwrap_or(1);
                        let wait = (20_000u64 << fails.min(5)).min(600_000);
                        g.wifi_backoff.insert(t, (fails, now_ms() + wait));
                    }
                }));
            }
            for tk in tasks {
                let _ = tk.await;
            }
        }

        self.inner.write().wifi_busy = false;
    }

    async fn lan_discover(self: &Arc<Self>) {
        let (lan_auto, lan_ports) = {
            let s = &store().state.read().settings;
            (s.lan_auto, s.lan_ports.clone())
        };
        if !lan_auto
            || self.stopping.load(Ordering::Relaxed)
            || self.single_addr.read().is_some()
        {
            return;
        }
        {
            let mut g = self.inner.write();
            if g.lan_busy {
                return;
            }
            g.lan_busy = true;
        }

        let ports = Self::parse_ports(&lan_ports);
        let skip: HashSet<String> = {
            let g = self.inner.read();
            let mut sk: HashSet<String> = g
                .by_id
                .values()
                .filter(|d| d.has_usb())
                .map(|d| d.inner.read().ip.clone())
                .filter(|ip| !ip.is_empty())
                .collect();
            for a in g.serial_states.keys().filter(|a| adb::is_wifi_serial(a)) {
                if let Some(ip) = a.split(':').next() {
                    sk.insert(ip.to_string());
                }
            }
            sk
        };

        let hosts: Vec<String> = actions::local_hosts_async()
            .await
            .into_iter()
            .filter(|h| !skip.contains(h))
            .collect();
        let mut scan_targets = Vec::with_capacity(hosts.len() * ports.len());
        for h in &hosts {
            for &p in &ports {
                scan_targets.push((h.clone(), p));
            }
        }

        let open = adb::scan_tcp_ports(scan_targets, 500, &self.stopping).await;
        if !self.stopping.load(Ordering::Relaxed) {
            let now = now_ms();
            let healing = self.healing.lock().clone();
            let targets: Vec<String> = {
                let g = self.inner.read();
                Self::pick_lan_targets(&open, &ports)
                    .into_iter()
                    .filter(|a| {
                        !healing.contains(a)
                            && !g
                                .lan_backoff
                                .get(a)
                                .map(|(_, next)| now < *next)
                                .unwrap_or(false)
                    })
                    .collect()
            };

            let sem = Arc::new(Semaphore::new(4));
            let mut tasks = Vec::new();
            for t in targets {
                let sem = sem.clone();
                let me = self.clone();
                tasks.push(tokio::spawn(async move {
                    let Ok(_p) = sem.acquire().await else { return };
                    if me.stopping.load(Ordering::Relaxed) {
                        return;
                    }
                    let (_, out) =
                        adb::run_adb(&["connect".to_string(), t.clone()], 8000, Some(&me.stopping))
                            .await;
                    let low = out.to_ascii_lowercase();
                    let ok = low.contains("connected to") && !low.contains("unable");
                    let mut g = me.inner.write();
                    if ok {
                        g.lan_backoff.remove(&t);
                        g.wifi_backoff.remove(&t);
                    } else {
                        let fails = g.lan_backoff.get(&t).map(|x| x.0 + 1).unwrap_or(1);
                        let wait = (20_000u64 << fails.min(3)).min(120_000);
                        g.lan_backoff.insert(t, (fails, now_ms() + wait));
                    }
                }));
            }
            for tk in tasks {
                let _ = tk.await;
            }
        }

        self.inner.write().lan_busy = false;
    }

    pub async fn prepare_lan(&self, d: &Arc<PhoneDevice>, addr: &str) -> (bool, String) {
        let port = Self::parse_ports(&store().state.read().settings.lan_ports)[0];
        if adb::is_wifi_serial(addr) {
            return (true, "Máy đang kết nối qua mạng sẵn rồi".to_string());
        }
        let st = match adb::shell(
            addr,
            "echo \"P=$(getprop service.adb.tcp.port)/$(getprop persist.adb.tcp.port)\"; \
             ip -o -f inet addr show scope global 2>/dev/null | awk '{print \"IF=\" $2 \" \" $4}'",
            10_000,
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return (false, e),
        };

        let ip = Self::extract_eth_or_wlan_ip(&st);
        let p_re = Regex::new(r"P=(\d*)/(\d*)").unwrap();
        let (svc_p, per_p) = p_re
            .captures(&st)
            .map(|c| (c[1].to_string(), c[2].to_string()))
            .unwrap_or_default();
        let port_s = port.to_string();
        let persistent = per_p == port_s;
        let listening = svc_p == port_s || (svc_p.is_empty() && persistent);
        let is_root = d.inner.read().root;

        if is_root {
            let (kok, kmsg) = adb::persist_adb_key(addr).await;
            if !kok {
                return (false, format!("Chưa bật (tránh bị hỏi uỷ quyền qua mạng): {kmsg}"));
            }
            if listening && !persistent {
                let o = adb::shell(
                    addr,
                    &format!("su -c 'setprop persist.adb.tcp.port {port}; echo SET' 2>&1"),
                    15_000,
                )
                .await
                .unwrap_or_else(|e| e);
                if !o.contains("SET") {
                    return (false, o.trim().to_string());
                }
            } else if !listening {
                store().update_meta(&d.id, |m| m.lan_ready = true);
                let o = adb::shell(
                    addr,
                    &format!("su -c 'setprop persist.adb.tcp.port {port}; setprop service.adb.tcp.port {port}; echo SET; setprop ctl.restart adbd' 2>&1"),
                    20_000,
                )
                .await
                .unwrap_or_else(|e| format!("SET {e}"));
                if !o.contains("SET") {
                    return (false, o.trim().to_string());
                }
            }
        } else if !listening {
            let mut args = adb::sel(addr);
            args.extend(["tcpip".to_string(), port_s]);
            let (code, out) = adb::run_adb(&args, 15_000, None).await;
            if code != 0 {
                return (false, out);
            }
        }

        store().update_meta(&d.id, |m| {
            m.lan_ready = true;
        });
        if !ip.is_empty() {
            Self::remember_wifi(&d.id, &format!("{ip}:{port}"));
        }

        let head = if !ip.is_empty() {
            tr!("Đã bật ADB qua mạng: {0}:{1}", ip, port)
        } else {
            tr!("Đã bật ADB qua mạng (cổng {0}) — máy chưa có IP", port)
        };
        let tail = if is_root {
            tr!("giữ sau khi khởi động lại")
        } else {
            tr!("mất khi máy khởi động lại")
        };
        (true, format!("{head} · {tail}"))
    }

    fn extract_eth_or_wlan_ip(st: &str) -> String {
        static RE: OnceLock<Regex> = OnceLock::new();
        let re = RE.get_or_init(|| Regex::new(r"IF=(\S+) (\d+\.\d+\.\d+\.\d+)").unwrap());
        let mut hits: Vec<(&str, &str)> = re
            .captures_iter(st)
            .filter_map(|c| {
                let iface = c.get(1)?.as_str();
                let ip = c.get(2)?.as_str();
                if iface.starts_with("eth") || iface.starts_with("wlan") {
                    Some((iface, ip))
                } else {
                    None
                }
            })
            .collect();
        hits.sort_by_key(|(iface, _)| if iface.starts_with("eth") { 0 } else { 1 });
        hits.first().map(|(_, ip)| ip.to_string()).unwrap_or_default()
    }

    pub async fn switch_to_wifi(self: &Arc<Self>, d: &Arc<PhoneDevice>, addr: &str) -> (bool, String) {
        const REPLACED: &str = "Đã bỏ qua: máy này vừa nhận lệnh đổi kết nối khác";
        let seq = d.switch_seq.fetch_add(1, Ordering::SeqCst) + 1;
        let existing_net = d
            .inner
            .read()
            .transports
            .iter()
            .find(|(_, v)| v.as_str() == "wifi")
            .map(|(k, _)| k.clone());
        if let Some(net) = existing_net {
            Self::remember_wifi(&d.id, &net);
            self.set_preferred_transport(d, "wifi");
            return (true, tr!("Đã chuyển sang WiFi / LAN: {0}", net));
        }

        let st = match adb::shell(
            addr,
            "echo \"P=$(getprop service.adb.tcp.port)/$(getprop persist.adb.tcp.port)\"; \
             ip -o -f inet addr show scope global 2>/dev/null | awk '{print \"IF=\" $2 \" \" $4}'",
            10_000,
        )
        .await
        {
            Ok(s) => s,
            Err(e) => return (false, e),
        };
        let ip = Self::extract_eth_or_wlan_ip(&st);
        if ip.is_empty() {
            return (false, "Máy chưa kết nối WiFi / mạng LAN".to_string());
        }
        let p_re = Regex::new(r"P=(\d*)/(\d*)").unwrap();
        let (svc_p, per_p) = p_re
            .captures(&st)
            .map(|c| (c[1].to_string(), c[2].to_string()))
            .unwrap_or_default();
        let listening = svc_p == "5555" || (svc_p.is_empty() && per_p == "5555");
        let target = format!("{ip}:5555");

        if d.inner.read().root {
            let (kok, kmsg) = adb::persist_adb_key(addr).await;
            if !kok {
                return (false, format!("Chưa chuyển WiFi (tránh mất uỷ quyền): {kmsg}"));
            }
        }
        if d.switch_seq.load(Ordering::SeqCst) != seq {
            return (false, REPLACED.to_string());
        }
        if !listening {
            let mut args = adb::sel(addr);
            args.extend(["tcpip".to_string(), "5555".to_string()]);
            let _ = adb::run_adb(&args, 15_000, None).await;
            tokio::time::sleep(Duration::from_millis(2500)).await;
        }
        let mut last_out = String::new();
        let mut ok = false;
        for i in 0..4 {
            if i > 0 {
                tokio::time::sleep(Duration::from_millis(1500)).await;
            }
            if d.switch_seq.load(Ordering::SeqCst) != seq {
                return (false, REPLACED.to_string());
            }
            let (_, out) = adb::run_adb(&["connect".to_string(), target.clone()], 10_000, None).await;
            ok = out.contains("connected to");
            last_out = out;
            if ok {
                break;
            }
        }
        if !ok {
            if last_out.contains("refused") || last_out.contains("10061") {
                last_out.push_str("\n→ ROM của máy này chặn ADB qua TCP (hay gặp ở Samsung Android 11+). Hãy bật \"Gỡ lỗi không dây\" trong Tuỳ chọn nhà phát triển rồi dùng \"Ghép nối mã\".");
            }
            return (false, last_out);
        }
        if d.switch_seq.load(Ordering::SeqCst) != seq {
            if store().meta(&d.id).prefer.as_deref() == Some("usb") {
                let _ = adb::run_adb(&["disconnect".to_string(), target.clone()], 8000, None).await;
                store().update_meta(&d.id, |m| {
                    if m.prefer.as_deref() == Some("usb") && m.wifi.as_deref() == Some(target.as_str()) {
                        m.wifi = None;
                    }
                });
            }
            return (false, REPLACED.to_string());
        }
        Self::remember_wifi(&d.id, &target);
        self.set_preferred_transport(d, "wifi");
        for _ in 0..30 {
            if d.switch_seq.load(Ordering::SeqCst) != seq {
                return (false, REPLACED.to_string());
            }
            if d.transport().as_deref() == Some("wifi") {
                return (true, tr!("Đã chuyển sang WiFi / LAN: {0}", target));
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        (
            false,
            tr!("Đã nối {0} nhưng máy chưa sẵn sàng qua mạng — sẽ tự chuyển khi nhận được", target),
        )
    }

    pub async fn switch_to_usb(self: &Arc<Self>, d: &Arc<PhoneDevice>) -> (bool, String) {
        const REPLACED: &str = "Đã bỏ qua: máy này vừa nhận lệnh đổi kết nối khác";
        let seq = d.switch_seq.fetch_add(1, Ordering::SeqCst) + 1;
        self.set_preferred_transport(d, "usb");
        let (usb, nets) = {
            let di = d.inner.read();
            let u = di
                .transports
                .iter()
                .find(|(_, v)| v.as_str() == "usb")
                .map(|(k, _)| k.clone());
            let n: Vec<String> = di
                .transports
                .iter()
                .filter(|(_, v)| v.as_str() == "wifi")
                .map(|(k, _)| k.clone())
                .collect();
            (u, n)
        };
        let Some(usb) = usb else {
            return (
                false,
                "Chưa cắm cáp USB: vẫn giữ kết nối mạng, sẽ tự chuyển sang USB ngay khi cắm cáp"
                    .to_string(),
            );
        };
        if d.switch_seq.load(Ordering::SeqCst) == seq {
            store().update_meta(&d.id, |m| m.wifi = None);
        }
        if nets.is_empty() {
            return (true, "Đang dùng USB".to_string());
        }
        let wl = adb::shell(&usb, "settings get global adb_wifi_enabled 2>/dev/null", 8000)
            .await
            .unwrap_or_default();
        if d.switch_seq.load(Ordering::SeqCst) != seq {
            return (false, REPLACED.to_string());
        }
        if wl.trim() == "1" {
            let _ = adb::shell(&usb, "settings put global adb_wifi_enabled 0", 8000).await;
        }
        for s in nets {
            if d.switch_seq.load(Ordering::SeqCst) != seq {
                return (false, REPLACED.to_string());
            }
            let base = s.split("@t").next().unwrap_or(&s).to_string();
            let _ = adb::run_adb(&["disconnect".to_string(), base], 8000, None).await;
        }
        (true, "Đã chuyển về USB".to_string())
    }

    fn drop_dead_net_transports(&self) {
        let now = now_ms();
        let dead: Vec<String> = {
            let mut g = self.inner.write();
            let keys: Vec<String> = g
                .net_offline_since
                .iter()
                .filter(|(_, &since)| now.saturating_sub(since) > 30_000)
                .map(|(k, _)| k.clone())
                .collect();
            for k in &keys {
                g.net_offline_since.remove(k);
            }
            keys
        };
        for addr in dead {
            tokio::spawn(async move {
                let _ = adb::run_adb(&["disconnect".to_string(), addr], 8000, None).await;
            });
        }
    }

    fn heal_unauthorized(self: &Arc<Self>) {
        if self.stopping.load(Ordering::Relaxed) {
            return;
        }
        let unauth: Vec<String> = self
            .inner
            .read()
            .serial_states
            .iter()
            .filter(|(_, v)| v.as_str() == "unauthorized")
            .map(|(k, _)| k.clone())
            .collect();
        for addr in unauth {
            self.try_heal_via_xwdb(&addr);
        }
    }

    fn try_heal_via_xwdb(self: &Arc<Self>, addr: &str) -> bool {
        if adb::is_wifi_serial(addr) {
            return false;
        }
        let serial = adb::split_addr(addr).0.to_string();
        let meta_opt = {
            let st = store().state.read();
            st.devices.get(&serial).cloned().or_else(|| {
                let prefix = format!("{serial}#");
                let mut matches = st
                    .devices
                    .iter()
                    .filter(|(k, m)| k.starts_with(&prefix) && m.xwdb.is_some());
                let first = matches.next().map(|(_, m)| m.clone());
                if matches.next().is_none() {
                    first
                } else {
                    None
                }
            })
        };
        let Some((xw, expect_aid)) = meta_opt.and_then(|m| m.xwdb.map(|x| (x, m.android_id))) else {
            return self.discover_xwdb();
        };
        if self.healing.lock().contains(&xw) {
            return true;
        }
        let now = now_ms();
        {
            let mut g = self.inner.write();
            if let Some(&t) = g.last_heal.get(&serial) {
                if now.saturating_sub(t) < 60_000 {
                    return false;
                }
            }
            g.last_heal.insert(serial.clone(), now);
        }
        self.healing.lock().insert(xw.clone());

        let me = self.clone();
        let usb_addr = addr.to_string();
        tokio::spawn(async move {
            let res = Self::heal_via_xwdb(&usb_addr, &xw, expect_aid.as_deref()).await;
            me.healing.lock().remove(&xw);
            let ok = res.is_empty();
            let msg = if ok {
                tr!("Đã tự cấp lại quyền ADB cho {0} qua xwdb", serial)
            } else {
                tr!("Không tự cấp lại quyền ADB cho {0} qua xwdb: {1}", serial, res)
            };
            me.toast(msg, !ok);
        });
        true
    }

    fn discover_xwdb(self: &Arc<Self>) -> bool {
        let now = now_ms();
        let want: HashSet<String> = {
            let mut g = self.inner.write();
            if g.discovering {
                return true;
            }
            if let Some(last) = g.last_discover {
                if now.saturating_sub(last) < 120_000 {
                    return false;
                }
            }
            let w: HashSet<String> = g
                .serial_states
                .iter()
                .filter(|(k, v)| v.as_str() == "unauthorized" && !adb::is_wifi_serial(k))
                .map(|(k, _)| adb::split_addr(k).0.to_string())
                .collect();
            if w.is_empty() {
                return false;
            }
            g.discovering = true;
            g.last_discover = Some(now);
            w
        };

        let mut known: HashSet<String> = store()
            .state
            .read()
            .devices
            .values()
            .filter_map(|m| m.xwdb.as_deref()?.split(':').next().map(|s| s.to_string()))
            .collect();
        for d in self.devices() {
            let ip = d.inner.read().ip.clone();
            if !ip.is_empty() {
                known.insert(ip);
            }
        }

        let me = self.clone();
        tokio::spawn(async move {
            let targets: Vec<(String, u16)> = actions::local_hosts_async()
                .await
                .into_iter()
                .filter(|h| !known.contains(h))
                .map(|h| (h, 15555))
                .collect();
            let open = adb::scan_tcp_ports(targets, 500, &me.stopping).await;
            let mut found: HashMap<String, (String, String)> = HashMap::new();
            for (ip, _) in open {
                if found.len() == want.len() || me.stopping.load(Ordering::Relaxed) {
                    break;
                }
                let a = format!("{ip}:15555");
                me.healing.lock().insert(a.clone());
                let (_, out) = adb::run_adb(&["connect".to_string(), a.clone()], 8000, None).await;
                if out.contains("connected to") {
                    let mut ids = String::new();
                    for _ in 0..3 {
                        if let Ok(s) = adb::shell(
                            &a,
                            "echo \"AID=$(settings get secure android_id)\"; su -c 'cat /config/usb_gadget/*/strings/0x409/serialnumber' 2>/dev/null; getprop ro.boot.serialno; getprop ro.serialno",
                            8000,
                        )
                        .await
                        {
                            if !s.trim().is_empty() {
                                ids = s;
                                break;
                            }
                        }
                        tokio::time::sleep(Duration::from_millis(800)).await;
                    }
                    let aid = ids
                        .lines()
                        .find_map(|l| l.trim().strip_prefix("AID="))
                        .unwrap_or("")
                        .to_string();
                    if let Some(hit) = ids
                        .lines()
                        .map(|l| l.trim())
                        .filter(|l| !l.starts_with("AID="))
                        .find(|l| want.contains(*l))
                    {
                        found.insert(hit.to_string(), (a.clone(), aid));
                    }
                }
                let _ = adb::run_adb(&["disconnect".to_string(), a.clone()], 5000, None).await;
                me.healing.lock().remove(&a);
            }

            me.inner.write().discovering = false;
            if !found.is_empty() {
                for (s, (a, aid)) in &found {
                    let target_key = {
                        let st = store().state.read();
                        let aid12: String = aid.chars().take(12).collect();
                        let exact = format!("{s}#{aid12}");
                        if !aid12.is_empty() && st.devices.contains_key(&exact) {
                            exact
                        } else {
                            s.clone()
                        }
                    };
                    store().update_meta(&target_key, |m| m.xwdb = Some(a.clone()));
                }
                let unauth: Vec<String> = me
                    .inner
                    .read()
                    .serial_states
                    .iter()
                    .filter(|(k, v)| {
                        v.as_str() == "unauthorized" && found.contains_key(adb::split_addr(k).0)
                    })
                    .map(|(k, _)| k.clone())
                    .collect();
                for addr in unauth {
                    me.try_heal_via_xwdb(&addr);
                }
            }
        });
        true
    }

    pub async fn heal_via_xwdb(usb_addr: &str, xw: &str, expect_aid: Option<&str>) -> String {
        let r = async {
            let (_, out) = adb::run_adb(&["connect".to_string(), xw.to_string()], 10_000, None).await;
            if !out.contains("connected to") {
                return out;
            }
            let mut aid = String::new();
            for _ in 0..5 {
                if let Ok(s) = adb::shell(xw, "settings get secure android_id", 8000).await {
                    let t = s.trim();
                    if !t.is_empty() {
                        aid = t.to_string();
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(1000)).await;
            }
            if aid.is_empty() {
                return "xwdb không trả lời".to_string();
            }
            if let Some(exp) = expect_aid {
                if !exp.is_empty() && !aid.eq_ignore_ascii_case(exp) {
                    return format!("{xw} là máy khác");
                }
            }
            let _ = adb::shell(xw, "settings put global adb_allowed_connection_time 0", 8000).await;
            let (ok, msg) = adb::persist_adb_key(xw).await;
            if ok { String::new() } else { msg }
        }
        .await;
        let _ = adb::run_adb(&["disconnect".to_string(), xw.to_string()], 8000, None).await;
        if !r.is_empty() {
            return r;
        }
        let mut rec_args = adb::sel(usb_addr);
        rec_args.push("reconnect".to_string());
        let _ = adb::run_adb(&rec_args, 8000, None).await;
        for _ in 0..15 {
            tokio::time::sleep(Duration::from_millis(1000)).await;
            if let Ok(top) = adb::shell(
                usb_addr,
                "dumpsys activity activities | grep -m1 -E 'mResumedActivity|ResumedActivity:'",
                8000,
            )
            .await
            {
                if top.contains("UsbDebuggingActivity") {
                    let _ = adb::shell(usb_addr, "input keyevent 4", 8000).await;
                }
                return String::new();
            }
        }
        "USB vẫn chưa được cho phép sau khi cấy khoá".to_string()
    }

    pub fn diagnostics(&self) -> (usize, usize, usize, usize, Vec<DiagRow>) {
        // Lấy bảng số thứ tự trước khi khoá `self.inner` để tuyệt đối không lồng khoá `self.inner -> store().state`
        let nums: HashMap<String, i32> = store()
            .state
            .read()
            .devices
            .iter()
            .map(|(k, m)| (k.clone(), m.num))
            .collect();
        let g = self.inner.read();
        let mut rows = Vec::new();
        for x in &g.last_track {
            let d = g
                .serial_to_id
                .get(&x.addr)
                .and_then(|id| g.by_id.get(id))
                .or_else(|| g.by_id.get(&format!("pending:{}", x.addr)));
            let ok = x.state == "device" && d.map(|dv| dv.is_online()).unwrap_or(false);
            let note = if g.probing.contains(&x.addr) {
                "Đang đọc thông tin…".to_string()
            } else if let Some(pe) = g.probe_errors.get(&x.addr) {
                pe.clone()
            } else if let Some(dv) = d {
                let di = dv.inner.read();
                if di.status == "online" || di.error.is_empty() {
                    di.status.clone()
                } else {
                    di.error.clone()
                }
            } else {
                "Chưa có ô".to_string()
            };
            let tile = match d {
                Some(dv) if !dv.pending => {
                    let n = nums.get(&dv.id).copied().unwrap_or(0);
                    if n > 0 {
                        format!("#{n:02}")
                    } else {
                        "—".to_string()
                    }
                }
                _ => "—".to_string(),
            };
            rows.push(DiagRow {
                addr: x.addr.clone(),
                state: x.state.clone(),
                tid: x.transport_id.clone(),
                tile,
                ok,
                note,
            });
        }
        let distinct_serials: HashSet<&str> = g.last_track.iter().map(|x| x.serial.as_str()).collect();
        let dup = g.last_track.len().saturating_sub(distinct_serials.len());
        let dev_conns = rows.iter().filter(|r| r.state == "device").count();
        (rows.len(), dev_conns, g.by_id.len(), dup, rows)
    }

    pub fn dispose(&self) {
        self.stopping.store(true, Ordering::SeqCst);
        adb::cancel_all_running_procs();
        for d in self.devices() {
            self.stop_sessions_on(&d);
            let r = d.inner.write().recovery.take();
            if let Some(r) = r {
                r.dispose();
            }
            d.dispose_decoders();
        }
    }

    /// Tạo dữ liệu thiết bị mô phỏng đầy đủ bộ đệm khung hình RGBA8 cho chế độ tự kiểm tra giao diện (`CP_SELFTEST` + `CP_NO_ADB=1`).
    pub fn populate_selftest_mock(&self) {
        fn make_mock_screen(buf: &crate::ffmpeg::FrameBuffer, w: u32, h: u32, hue: u8) {
            buf.write_with(w, h, |rgba| {
                for y in 0..h {
                    for x in 0..w {
                        let idx = ((y * w + x) * 4) as usize;
                        // Thanh trạng thái trên cùng & thanh điều hướng dưới
                        if y < h / 22 || y > h * 20 / 21 {
                            rgba[idx] = 16;
                            rgba[idx + 1] = 20;
                            rgba[idx + 2] = 28;
                            rgba[idx + 3] = 255;
                            continue;
                        }
                        // Lưới icon ứng dụng mô phỏng màn hình chính Android
                        let gx = (x * 4) / w;
                        let gy = (y * 7) / h;
                        let cx = ((gx * 2 + 1) * w) / 8;
                        let cy = ((gy * 2 + 1) * h) / 14;
                        let dx = (x as i32 - cx as i32).abs() as u32;
                        let dy = (y as i32 - cy as i32).abs() as u32;
                        let icon_r = w / 12;
                        if (1..=4).contains(&gy) && dx < icon_r && dy < icon_r {
                            rgba[idx] = hue.wrapping_add((gx * 38) as u8);
                            rgba[idx + 1] = 140u8.wrapping_add((gy * 22) as u8);
                            rgba[idx + 2] = 235;
                            rgba[idx + 3] = 255;
                        } else {
                            let v = ((y * 70) / h) as u8;
                            rgba[idx] = 22 + v / 2 + hue / 6;
                            rgba[idx + 1] = 32 + v;
                            rgba[idx + 2] = 68 + v;
                            rgba[idx + 3] = 255;
                        }
                    }
                }
                true
            });
        }

        let configs = [
            ("R58M99001", "Galaxy Note 9", "usb", "R58M99001", 96, 34.5_f64, 30u8, false),
            ("R58M99002", "Galaxy S10", "wifi", "192.168.1.22:5555", 88, 36.2_f64, 110u8, false),
            ("R58M99003", "Note 8 Farm", "usb", "R58M99003", 100, 33.0_f64, 180u8, true),
        ];

        store().state.write().groups = vec!["Farm A".to_string(), "Box LAN".to_string()];
        for (i, (id, _, _, _, _, _, _, paused)) in configs.iter().enumerate() {
            store().update_meta(id, |m| {
                m.num = (i + 1) as i32;
                m.groups = vec!["Farm A".to_string()];
                m.paused = *paused;
            });
        }

        let mut g = self.inner.write();
        g.devices.clear();
        g.by_id.clear();
        g.serial_to_id.clear();

        for (i, (id, model, tr_kind, addr, bat, tmp, hue, _)) in configs.iter().enumerate() {
            let dev = PhoneDevice::new((*id).to_string(), false);
            dev.video_w.store(1080, Ordering::Relaxed);
            dev.video_h.store(2220, Ordering::Relaxed);
            dev.has_frame.store(true, Ordering::Relaxed);
            let td = Arc::new(H264Decoder::new(1));
            make_mock_screen(&td.output, 360, 740, *hue);
            let hd = Arc::new(H264Decoder::new(1));
            make_mock_screen(&hd.output, 540, 1110, *hue);
            {
                let mut di = dev.inner.write();
                di.transports.insert((*addr).to_string(), (*tr_kind).to_string());
                di.active_addr = Some((*addr).to_string());
                di.model = (*model).to_string();
                di.manufacturer = "samsung".to_string();
                di.android = "13".to_string();
                di.sdk = 33;
                di.root = true;
                di.battery = Some(*bat);
                di.charging = true;
                di.temp = Some(*tmp);
                di.ip = format!("192.168.1.{}", 21 + i);
                di.autoboot_target = true;
                di.autoboot_ok = true;
                di.status = "online".to_string();
                di.thumb_decoder = Some(td);
                di.hq_decoder = Some(hd);
            }
            g.serial_to_id.insert((*addr).to_string(), (*id).to_string());
            g.by_id.insert((*id).to_string(), dev.clone());
            g.devices.push(dev);
        }

        let unauth = PhoneDevice::new("pending:MOCK_UNAUTH".to_string(), true);
        {
            let mut di = unauth.inner.write();
            di.transports.insert("MOCK_UNAUTH".to_string(), "usb".to_string());
            di.active_addr = Some("MOCK_UNAUTH".to_string());
            di.status = "unauthorized".to_string();
            di.error = "Hãy bấm \"Cho phép gỡ lỗi USB\" trên điện thoại".to_string();
        }
        g.by_id.insert(unauth.id.clone(), unauth.clone());
        g.devices.push(unauth);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lan_ports_and_target_picking_and_wifi_reconnect_filter() {
        assert_eq!(
            DeviceManager::parse_ports("5555, 15555;5555 abc 70000"),
            vec![5555, 15555]
        );
        assert_eq!(DeviceManager::parse_ports(""), vec![5555]);

        let picked = DeviceManager::pick_lan_targets(
            &[
                ("192.168.1.9".to_string(), 15555),
                ("192.168.1.9".to_string(), 5555),
                ("192.168.1.7".to_string(), 15555),
            ],
            &[5555, 15555],
        );
        assert_eq!(
            picked,
            vec![
                "192.168.1.7:15555".to_string(),
                "192.168.1.9:5555".to_string()
            ]
        );

        let u1 = PhoneDevice::new("usb1".to_string(), false);
        {
            let mut di = u1.inner.write();
            di.active_addr = Some("usb1".to_string());
            di.ip = "192.168.0.57".to_string();
            di.transports.insert("usb1".to_string(), "usb".to_string());
        }
        let u2 = PhoneDevice::new("usb2".to_string(), false);
        {
            let mut di = u2.inner.write();
            di.active_addr = Some("usb2".to_string());
            di.ip = "192.168.0.58".to_string();
            di.transports.insert("usb2".to_string(), "usb".to_string());
        }
        let mut hist = BTreeMap::new();
        hist.insert("old1".to_string(), DeviceMeta { wifi: Some("192.168.0.160:5555".to_string()), ..Default::default() });
        hist.insert("old2".to_string(), DeviceMeta { wifi: Some("192.168.0.160:5555".to_string()), ..Default::default() });
        hist.insert("old3".to_string(), DeviceMeta { wifi: Some("192.168.0.57:5555".to_string()), ..Default::default() });
        hist.insert("old4".to_string(), DeviceMeta { wifi: Some("192.168.0.44:5555".to_string()), ..Default::default() });
        hist.insert("usb2".to_string(), DeviceMeta { wifi: Some("192.168.0.58:5555".to_string()), prefer: Some("wifi".to_string()), ..Default::default() });

        let mut active = HashMap::new();
        active.insert("usb1".to_string(), u1);
        active.insert("usb2".to_string(), u2);
        let mut states = HashMap::new();
        states.insert("usb1".to_string(), "device".to_string());
        states.insert("usb2".to_string(), "device".to_string());
        states.insert("192.168.0.44:5555".to_string(), "device".to_string());

        let targets = DeviceManager::select_wifi_reconnect_targets(
            &hist,
            &active,
            &states,
            &HashMap::new(),
            1000,
        );
        assert_eq!(targets.len(), 2);
        assert!(targets.contains(&"192.168.0.160:5555".to_string()));
        assert!(targets.contains(&"192.168.0.58:5555".to_string()));
    }

    #[test]
    fn duplicate_usb_serial_migration_never_deletes_sibling_phone() {
        let mgr = DeviceManager::new(None);
        mgr.stopping.store(true, Ordering::Relaxed);

        // Máy clone #1 cắm trước với cùng USB serial `CLONESN01` (aid = aaaa1111bbbb2222)
        let id1 = mgr.resolve_id("CLONESN01", "aaaa1111bbbb2222", "usb", "CLONESN01", "CLONESN01");
        assert_eq!(id1, "CLONESN01");
        store().update_meta(&id1, |m| {
            m.label = "Clone 1".to_string();
            m.xwdb = Some("1111".to_string());
        });
        let num1 = store().num_of(&id1);

        // Máy clone #2 cắm cùng lúc (có @t5 từ `adb devices -l`, aid = cccc3333dddd4444) -> không được xoá nhầm dữ liệu của Clone 1!
        let id2 = mgr.resolve_id(
            "CLONESN01",
            "cccc3333dddd4444",
            "usb",
            "CLONESN01@t5",
            "CLONESN01",
        );
        assert_eq!(id2, "CLONESN01#cccc3333dddd");
        assert!(store().state.read().devices.contains_key("CLONESN01"));
        assert!(store().state.read().devices.contains_key("CLONESN01#cccc3333dddd"));
        assert_eq!(store().num_of("CLONESN01"), num1);
        assert_eq!(store().label_str_of("CLONESN01"), "Clone 1");
        assert_ne!(store().num_of(&id2), num1);
    }

    #[tokio::test]
    async fn set_single_mode_does_not_deadlock_with_populated_devices() {
        let mgr = DeviceManager::new(None);
        mgr.stopping.store(true, Ordering::Relaxed);
        mgr.populate_selftest_mock();
        assert!(!mgr.devices().is_empty());

        mgr.set_single_mode(Some("R58M99001".to_string()));
        assert_eq!(mgr.single_addr.read().as_deref(), Some("R58M99001"));
        assert!(mgr.devices().is_empty());

        mgr.set_single_mode(None);
        assert!(mgr.single_addr.read().is_none());
    }
}
