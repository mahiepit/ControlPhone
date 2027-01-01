use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::OnceLock;
use std::time::{Duration, Instant, SystemTime};

use chrono::Local;
use parking_lot::{Condvar, Mutex, RwLock};
use serde::{Deserialize, Deserializer, Serialize};

use crate::win32::base_dir;

fn null_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

fn null_lan_ports<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "5555".to_string()))
}

fn null_prefer_transport<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "usb".to_string()))
}

fn null_sort<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "num".to_string()))
}

fn null_filter<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "all".to_string()))
}

fn null_theme<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "dark".to_string()))
}

fn null_push_dir<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/sdcard/Download/".to_string()))
}

fn null_files_path<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/sdcard/".to_string()))
}

fn null_true<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    Ok(Option::<bool>::deserialize(d)?.unwrap_or(true))
}

fn default_thumb_max_size() -> u32 { 480 }
fn default_thumb_bit_rate() -> u32 { 600_000 }
fn default_thumb_fps() -> u32 { 15 }
fn default_lan_ports() -> String { "5555".to_string() }
fn default_true() -> bool { true }
fn default_hq_max_size() -> u32 { 1280 }
fn default_hq_bit_rate() -> u32 { 4_000_000 }
fn default_hq_fps() -> u32 { 30 }
fn default_prefer_transport() -> String { "usb".to_string() }
fn default_max_parallel_start() -> usize { 6 }
fn default_max_parallel_jobs() -> usize { 10 }
fn default_next_num() -> i32 { 1 }
fn default_tile_w() -> f32 { 180.0 }
fn default_sort() -> String { "num".to_string() }
fn default_filter() -> String { "all".to_string() }
fn default_theme() -> String { "dark".to_string() }
fn default_push_dir() -> String { "/sdcard/Download/".to_string() }
fn default_files_path() -> String { "/sdcard/".to_string() }

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Settings {
    #[serde(default = "default_thumb_max_size")]
    pub thumb_max_size: u32,
    #[serde(default = "default_thumb_bit_rate")]
    pub thumb_bit_rate: u32,
    #[serde(default = "default_thumb_fps")]
    pub thumb_fps: u32,
    #[serde(default, deserialize_with = "null_default")]
    pub software_encoder: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub rev: i32,
    #[serde(default, deserialize_with = "null_default")]
    pub lan_auto: bool,
    #[serde(default = "default_lan_ports", deserialize_with = "null_lan_ports")]
    pub lan_ports: String,
    #[serde(default = "default_true")]
    pub focus_viewer: bool,
    #[serde(default = "default_hq_max_size")]
    pub hq_max_size: u32,
    #[serde(default = "default_hq_bit_rate")]
    pub hq_bit_rate: u32,
    #[serde(default = "default_hq_fps")]
    pub hq_fps: u32,
    #[serde(default = "default_true")]
    pub power_on_connect: bool,
    #[serde(default = "default_true")]
    pub screen_off_on_connect: bool,
    #[serde(default = "default_prefer_transport", deserialize_with = "null_prefer_transport")]
    pub prefer_transport: String,
    #[serde(default = "default_true")]
    pub auto_reconnect_wifi: bool,
    #[serde(default = "default_true", deserialize_with = "null_true")]
    pub kill_adb_on_exit: bool,
    #[serde(default = "default_true")]
    pub auto_persist_key: bool,
    #[serde(default = "default_max_parallel_start")]
    pub max_parallel_start: usize,
    #[serde(default = "default_max_parallel_jobs")]
    pub max_parallel_jobs: usize,
    #[serde(default, deserialize_with = "null_default")]
    pub screenshot_dir: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            thumb_max_size: 480,
            thumb_bit_rate: 600_000,
            thumb_fps: 15,
            software_encoder: false,
            rev: 5,
            lan_auto: false,
            lan_ports: "5555".to_string(),
            focus_viewer: true,
            hq_max_size: 1280,
            hq_bit_rate: 4_000_000,
            hq_fps: 30,
            power_on_connect: true,
            screen_off_on_connect: true,
            prefer_transport: "usb".to_string(),
            auto_reconnect_wifi: true,
            kill_adb_on_exit: true,
            auto_persist_key: true,
            max_parallel_start: 6,
            max_parallel_jobs: 10,
            screenshot_dir: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceMeta {
    #[serde(default, deserialize_with = "null_default")]
    pub label: String,
    #[serde(default, deserialize_with = "null_default")]
    pub num: i32,
    #[serde(default, deserialize_with = "null_default")]
    pub groups: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub android_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub serial_no: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wifi: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prefer: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub paused: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub key_pushed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub xwdb: Option<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub lan_ready: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub pc_keyboard: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub prev_ime: Option<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoreState {
    #[serde(default, deserialize_with = "null_default")]
    pub settings: Settings,
    #[serde(default, deserialize_with = "null_default")]
    pub devices: BTreeMap<String, DeviceMeta>,
    #[serde(default, deserialize_with = "null_default")]
    pub groups: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub wifi_history: Vec<String>,
    #[serde(default = "default_next_num")]
    pub next_num: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub solo: Option<Vec<String>>,
    #[serde(default, deserialize_with = "null_default")]
    pub dup_serials: Vec<String>,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for StoreState {
    fn default() -> Self {
        Self {
            settings: Settings::default(),
            devices: BTreeMap::new(),
            groups: Vec::new(),
            wifi_history: Vec::new(),
            next_num: 1,
            solo: None,
            dup_serials: Vec::new(),
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UiPrefs {
    #[serde(default = "default_tile_w")]
    pub tile_w: f32,
    #[serde(default, deserialize_with = "null_default")]
    pub tile_w_before_solo: f32,
    #[serde(default = "default_sort", deserialize_with = "null_sort")]
    pub sort: String,
    #[serde(default = "default_filter", deserialize_with = "null_filter")]
    pub filter: String,
    #[serde(default = "default_theme", deserialize_with = "null_theme")]
    pub theme: String,
    #[serde(default, deserialize_with = "null_default")]
    pub lang: String,
    #[serde(default, deserialize_with = "null_default")]
    pub sync_off: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub hide_offline: bool,
    #[serde(default = "default_true")]
    pub sidebar: bool,
    #[serde(default, deserialize_with = "null_default")]
    pub shell_hist: Vec<String>,
    #[serde(default = "default_push_dir", deserialize_with = "null_push_dir")]
    pub push_dir: String,
    #[serde(default = "default_files_path", deserialize_with = "null_files_path")]
    pub files_path: String,
    #[serde(default, deserialize_with = "null_default")]
    pub selected: Vec<String>,
    #[serde(default, deserialize_with = "null_default")]
    pub last_single: String,
    #[serde(flatten)]
    pub extra: BTreeMap<String, serde_json::Value>,
}

impl Default for UiPrefs {
    fn default() -> Self {
        Self {
            tile_w: 180.0,
            tile_w_before_solo: 0.0,
            sort: "num".to_string(),
            filter: "all".to_string(),
            theme: "dark".to_string(),
            lang: String::new(),
            sync_off: false,
            hide_offline: false,
            sidebar: true,
            shell_hist: Vec::new(),
            push_dir: "/sdcard/Download/".to_string(),
            files_path: "/sdcard/".to_string(),
            selected: Vec::new(),
            last_single: String::new(),
            extra: BTreeMap::new(),
        }
    }
}

#[derive(Default)]
struct SaveSchedule {
    cfg_due: Option<(Instant, u8)>,
    ui_due: Option<(Instant, u8)>,
}

pub struct StoreManager {
    pub data_dir: PathBuf,
    pub config_path: PathBuf,
    pub ui_path: PathBuf,
    pub state: RwLock<StoreState>,
    pub ui: RwLock<UiPrefs>,
    pub load_error: RwLock<Option<String>>,
    save_blocked: AtomicBool,
    ui_blocked: AtomicBool,
    session_backup_done: AtomicBool,
    write_gate: Mutex<()>,
    save_seq: AtomicU64,
    ui_seq: AtomicU64,
    sched: Mutex<SaveSchedule>,
    sched_cv: Condvar,
    worker_started: AtomicBool,
}

static STORE: OnceLock<StoreManager> = OnceLock::new();

pub fn find_data_dir() -> PathBuf {
    if let Ok(env) = std::env::var("CP_DATA_DIR") {
        if !env.trim().is_empty() {
            return PathBuf::from(env);
        }
    }
    let base = base_dir();
    let mut cur = Some(base.as_path());
    while let Some(d) = cur {
        let cand = d.join("data");
        if cand.join("config.json").exists() {
            return cand;
        }
        cur = d.parent();
    }
    base.join("data")
}

pub fn store() -> &'static StoreManager {
    STORE.get_or_init(|| StoreManager::new(find_data_dir()))
}

impl StoreManager {
    pub fn new(data_dir: PathBuf) -> Self {
        let config_path = data_dir.join("config.json");
        let ui_path = data_dir.join("native-ui.json");
        Self {
            data_dir,
            config_path,
            ui_path,
            state: RwLock::new(StoreState::default()),
            ui: RwLock::new(UiPrefs::default()),
            load_error: RwLock::new(None),
            save_blocked: AtomicBool::new(false),
            ui_blocked: AtomicBool::new(false),
            session_backup_done: AtomicBool::new(false),
            write_gate: Mutex::new(()),
            save_seq: AtomicU64::new(0),
            ui_seq: AtomicU64::new(0),
            sched: Mutex::new(SaveSchedule::default()),
            sched_cv: Condvar::new(),
            worker_started: AtomicBool::new(false),
        }
    }

    pub fn suspend_saving(&self) {
        self.save_blocked.store(true, Ordering::SeqCst);
        self.ui_blocked.store(true, Ordering::SeqCst);
        self.save_seq.fetch_add(1, Ordering::SeqCst);
        self.ui_seq.fetch_add(1, Ordering::SeqCst);
        let mut s = self.sched.lock();
        s.cfg_due = None;
        s.ui_due = None;
    }

    fn read_with_retry(path: &Path) -> Result<Option<String>, std::io::Error> {
        for i in 0..=10 {
            if !path.exists() {
                return Ok(None);
            }
            match std::fs::read_to_string(path) {
                Ok(s) => return Ok(Some(s)),
                Err(e) if i < 10 => {
                    let _ = e;
                    std::thread::sleep(Duration::from_millis(150));
                }
                Err(e) => return Err(e),
            }
        }
        Ok(None)
    }

    pub fn load(&self) {
        self.save_blocked.store(false, Ordering::SeqCst);
        self.ui_blocked.store(false, Ordering::SeqCst);
        *self.load_error.write() = None;

        let mut loaded = StoreState::default();
        match Self::read_with_retry(&self.config_path) {
            Ok(Some(json)) => match serde_json::from_str::<StoreState>(&json) {
                Ok(st) => loaded = st,
                Err(e) => {
                    self.save_blocked.store(true, Ordering::SeqCst);
                    *self.load_error.write() = Some(e.to_string());
                    let bak = format!(
                        "{}.unreadable-{}",
                        self.config_path.display(),
                        Local::now().format("%Y%m%d-%H%M%S")
                    );
                    let _ = std::fs::write(bak, json);
                }
            },
            Ok(None) => {}
            Err(e) => {
                self.save_blocked.store(true, Ordering::SeqCst);
                *self.load_error.write() = Some(e.to_string());
            }
        }

        let mut migrated = false;
        if loaded.settings.rev < 3 {
            let st = &mut loaded.settings;
            if st.thumb_max_size == 480
                && ((st.thumb_bit_rate == 300_000 && st.thumb_fps == 10)
                    || (st.thumb_bit_rate == 150_000 && st.thumb_fps == 5))
            {
                st.thumb_bit_rate = 600_000;
                st.thumb_fps = 15;
            }
            st.rev = 3;
            migrated = true;
        }
        if loaded.settings.rev < 4 {
            loaded.settings.software_encoder = false;
            loaded.settings.rev = 4;
            migrated = true;
        }
        if loaded.settings.rev < 5 {
            // Mặc định mới (rev 5): tự tắt ADB khi thoát ControlPhone để tránh adb chạy ngầm + Chrome poll gây lag máy
            loaded.settings.kill_adb_on_exit = true;
            loaded.settings.rev = 5;
            migrated = true;
        }
        if loaded.settings.screenshot_dir.trim().is_empty() {
            let parent = self
                .data_dir
                .parent()
                .map(|p| p.to_path_buf())
                .unwrap_or_else(base_dir);
            loaded.settings.screenshot_dir = parent.join("screenshots").to_string_lossy().into_owned();
        }
        if !loaded.dup_serials.is_empty() {
            loaded.dup_serials.clear();
        }

        *self.state.write() = loaded;
        if migrated && !self.save_blocked.load(Ordering::SeqCst) && self.config_path.exists() {
            self.save();
        }

        let ui_prefs = std::fs::read_to_string(&self.ui_path)
            .ok()
            .and_then(|s| serde_json::from_str::<UiPrefs>(&s).ok())
            .unwrap_or_default();
        *self.ui.write() = ui_prefs;
    }

    // ---- Các hàm đọc siêu nhẹ 0-clone phục vụ vòng lặp vẽ 60fps trên dàn 200 máy ----

    pub fn num_of(&self, hw_id: &str) -> Option<i32> {
        self.state.read().devices.get(hw_id).map(|m| m.num)
    }

    pub fn paused_of(&self, hw_id: &str) -> bool {
        self.state
            .read()
            .devices
            .get(hw_id)
            .map(|m| m.paused)
            .unwrap_or(false)
    }

    pub fn pc_kbd_of(&self, hw_id: &str) -> bool {
        self.state
            .read()
            .devices
            .get(hw_id)
            .map(|m| m.pc_keyboard)
            .unwrap_or(false)
    }

    pub fn label_str_of(&self, hw_id: &str) -> String {
        self.state
            .read()
            .devices
            .get(hw_id)
            .map(|m| m.label.clone())
            .unwrap_or_default()
    }

    pub fn groups_of(&self, hw_id: &str) -> Vec<String> {
        self.state
            .read()
            .devices
            .get(hw_id)
            .map(|m| m.groups.clone())
            .unwrap_or_default()
    }

    pub fn in_group(&self, hw_id: &str, grp: &str) -> bool {
        self.state
            .read()
            .devices
            .get(hw_id)
            .map(|m| m.groups.iter().any(|g| g == grp))
            .unwrap_or(false)
    }

    pub fn meta(&self, hw_id: &str) -> DeviceMeta {
        {
            let r = self.state.read();
            if let Some(m) = r.devices.get(hw_id) {
                return m.clone();
            }
        }
        let mut w = self.state.write();
        if let Some(m) = w.devices.get(hw_id) {
            return m.clone();
        }
        let max_existing = w.devices.values().map(|x| x.num).max().unwrap_or(0);
        let next = w.next_num.max(if w.devices.is_empty() { 1 } else { max_existing + 1 });
        let m = DeviceMeta {
            num: next,
            ..Default::default()
        };
        w.devices.insert(hw_id.to_string(), m.clone());
        w.next_num = next + 1;
        drop(w);
        self.save();
        m
    }

    pub fn update_meta<F: FnOnce(&mut DeviceMeta)>(&self, hw_id: &str, f: F) {
        let _ = self.meta(hw_id);
        {
            let mut w = self.state.write();
            if let Some(m) = w.devices.get_mut(hw_id) {
                f(m);
            }
        }
        self.save();
    }

    fn ensure_worker(global: &'static StoreManager) {
        if global.worker_started.swap(true, Ordering::SeqCst) {
            return;
        }
        let _ = std::thread::Builder::new()
            .name("cp-store-writer".to_string())
            .spawn(move || loop {
                let mut do_cfg: Option<u8> = None;
                let mut do_ui: Option<u8> = None;
                {
                    let mut s = global.sched.lock();
                    loop {
                        let now = Instant::now();
                        if let Some((due, tries)) = s.cfg_due {
                            if now >= due {
                                do_cfg = Some(tries);
                                s.cfg_due = None;
                            }
                        }
                        if let Some((due, tries)) = s.ui_due {
                            if now >= due {
                                do_ui = Some(tries);
                                s.ui_due = None;
                            }
                        }
                        if do_cfg.is_some() || do_ui.is_some() {
                            break;
                        }
                        let next_due = match (s.cfg_due, s.ui_due) {
                            (Some((a, _)), Some((b, _))) => Some(a.min(b)),
                            (Some((a, _)), None) => Some(a),
                            (None, Some((b, _))) => Some(b),
                            (None, None) => None,
                        };
                        match next_due {
                            Some(target) => {
                                let wait = target.saturating_duration_since(now);
                                global.sched_cv.wait_for(&mut s, wait);
                            }
                            None => {
                                global.sched_cv.wait(&mut s);
                            }
                        }
                    }
                }
                if let Some(tries) = do_cfg {
                    if !global.flush_core() && tries < 5 && !global.save_blocked.load(Ordering::SeqCst) {
                        let mut s = global.sched.lock();
                        if s.cfg_due.is_none() {
                            s.cfg_due = Some((Instant::now() + Duration::from_secs(2), tries + 1));
                        }
                    }
                }
                if let Some(tries) = do_ui {
                    if !global.flush_ui_core() && tries < 5 && !global.ui_blocked.load(Ordering::SeqCst) {
                        let mut s = global.sched.lock();
                        if s.ui_due.is_none() {
                            s.ui_due = Some((Instant::now() + Duration::from_secs(2), tries + 1));
                        }
                    }
                }
            });
    }

    pub fn save(&self) {
        if let Some(global) = STORE.get() {
            if std::ptr::eq(self, global) {
                Self::ensure_worker(global);
                global.save_seq.fetch_add(1, Ordering::Relaxed);
                let mut s = global.sched.lock();
                s.cfg_due = Some((Instant::now() + Duration::from_millis(300), 0));
                global.sched_cv.notify_one();
                return;
            }
        }
        self.flush();
    }

    pub fn save_ui(&self) {
        if let Some(global) = STORE.get() {
            if std::ptr::eq(self, global) {
                Self::ensure_worker(global);
                global.ui_seq.fetch_add(1, Ordering::Relaxed);
                let mut s = global.sched.lock();
                s.ui_due = Some((Instant::now() + Duration::from_millis(450), 0));
                global.sched_cv.notify_one();
                return;
            }
        }
        self.flush_ui();
    }

    pub fn flush(&self) {
        let _ = self.flush_core();
    }

    fn flush_core(&self) -> bool {
        if self.save_blocked.load(Ordering::SeqCst) {
            return true;
        }
        let _g = self.write_gate.lock();
        if self.save_blocked.load(Ordering::SeqCst) {
            return true;
        }
        let json = {
            let r = self.state.read();
            match serde_json::to_string_pretty(&*r) {
                Ok(j) => j,
                Err(_) => return false,
            }
        };
        if self.config_path.exists() {
            if !self.session_backup_done.swap(true, Ordering::SeqCst) {
                let sb = format!("{}.session.bak", self.config_path.display());
                let _ = std::fs::copy(&self.config_path, sb);
            }
            let bak = format!("{}.bak", self.config_path.display());
            let _ = std::fs::copy(&self.config_path, bak);
        }
        Self::write_atomic(&self.data_dir, &self.config_path, &json)
    }

    pub fn flush_ui(&self) {
        let _ = self.flush_ui_core();
    }

    fn flush_ui_core(&self) -> bool {
        if self.ui_blocked.load(Ordering::SeqCst) {
            return true;
        }
        let _g = self.write_gate.lock();
        if self.ui_blocked.load(Ordering::SeqCst) {
            return true;
        }
        let json = {
            let r = self.ui.read();
            match serde_json::to_string_pretty(&*r) {
                Ok(j) => j,
                Err(_) => return false,
            }
        };
        Self::write_atomic(&self.data_dir, &self.ui_path, &json)
    }

    fn write_atomic(dir: &Path, file: &Path, json: &str) -> bool {
        for i in 0..5 {
            let _ = std::fs::create_dir_all(dir);
            let tmp = PathBuf::from(format!("{}.tmp", file.display()));
            if std::fs::write(&tmp, json).is_ok() && std::fs::rename(&tmp, file).is_ok() {
                return true;
            }
            if i < 4 {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
        false
    }
}

#[derive(Clone, Debug)]
pub struct ImportCandidate {
    pub dir: PathBuf,
    pub phones: usize,
    pub modified: SystemTime,
    pub modified_text: String,
}

fn norm_path(p: &Path) -> String {
    std::fs::canonicalize(p)
        .unwrap_or_else(|_| p.to_path_buf())
        .to_string_lossy()
        .trim_end_matches(['\\', '/'])
        .to_ascii_lowercase()
}

pub fn find_previous_data(
    exe_dir: Option<&Path>,
    own_data_dir: Option<&Path>,
    user_folders: bool,
) -> Vec<ImportCandidate> {
    let own = norm_path(own_data_dir.unwrap_or(&store().data_dir));
    let mut found: BTreeMap<String, ImportCandidate> = BTreeMap::new();
    let exe = exe_dir.map(|p| p.to_path_buf()).unwrap_or_else(base_dir);

    for root in [exe.parent(), exe.parent().and_then(|p| p.parent())]
        .into_iter()
        .flatten()
    {
        scan_for_data(root, false, &own, &mut found);
    }
    if user_folders {
        if let Ok(home) = std::env::var("USERPROFILE") {
            let hp = PathBuf::from(home);
            for sub in [
                "Downloads",
                "Desktop",
                "Documents",
                "OneDrive\\Desktop",
                "OneDrive\\Documents",
            ] {
                let r = hp.join(sub);
                if r.exists() {
                    scan_for_data(&r, true, &own, &mut found);
                }
            }
        }
    }
    let mut list: Vec<ImportCandidate> = found.into_values().collect();
    list.sort_by(|a, b| b.modified.cmp(&a.modified));
    list
}

fn scan_for_data(
    root: &Path,
    name_filter: bool,
    own: &str,
    found: &mut BTreeMap<String, ImportCandidate>,
) {
    let mut try_dir = |dir: &Path| {
        let data = dir.join("data");
        let cfg = data.join("config.json");
        if !cfg.exists() {
            return;
        }
        let key = norm_path(&data);
        if key == own || found.contains_key(&key) {
            return;
        }
        let Ok(raw) = std::fs::read_to_string(&cfg) else {
            return;
        };
        let Ok(val) = serde_json::from_str::<serde_json::Value>(&raw) else {
            return;
        };
        let phones = val
            .get("devices")
            .and_then(|d| d.as_object())
            .map(|o| o.len())
            .unwrap_or(0);
        if phones == 0 {
            return;
        }
        let modified = std::fs::metadata(&cfg)
            .and_then(|m| m.modified())
            .unwrap_or(SystemTime::UNIX_EPOCH);
        let dt: chrono::DateTime<Local> = modified.into();
        found.insert(
            key,
            ImportCandidate {
                dir: data,
                phones,
                modified,
                modified_text: dt.format("%d/%m/%Y %H:%M").to_string(),
            },
        );
    };

    if !name_filter {
        try_dir(root);
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for x in entries.flatten().take(300) {
        let xp = x.path();
        if !xp.is_dir() {
            continue;
        }
        if name_filter {
            let name = xp
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            if !name.contains("controlphone") {
                continue;
            }
        }
        try_dir(&xp);
        if let Ok(sub) = std::fs::read_dir(&xp) {
            for y in sub.flatten().take(50) {
                let yp = y.path();
                if yp.is_dir() {
                    try_dir(&yp);
                }
            }
        }
    }
}

pub fn import_previous_data(
    from_data_dir: &Path,
    to_data_dir: Option<&Path>,
) -> Result<(), String> {
    let _gate = if to_data_dir.is_none() {
        Some(store().write_gate.lock())
    } else {
        None
    };
    let to = to_data_dir.unwrap_or(&store().data_dir);
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    let stamp = Local::now().format("%Y%m%d-%H%M%S").to_string();
    for name in ["config.json", "native-ui.json"] {
        let src = from_data_dir.join(name);
        if !src.exists() {
            continue;
        }
        let dst = to.join(name);
        if dst.exists() {
            let bak = to.join(format!("{name}.before-import-{stamp}"));
            let _ = std::fs::copy(&dst, bak);
        }
        std::fs::copy(&src, &dst).map_err(|e| e.to_string())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_config_is_backed_up_and_never_overwritten() {
        let tmp = std::env::temp_dir().join(format!("cp-rust-store-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let cfg = tmp.join("config.json");
        let broken = "{ \"devices\": { \"abc\": { \"num\": 7 } }, ";
        std::fs::write(&cfg, broken).unwrap();

        let mgr = StoreManager::new(tmp.clone());
        mgr.load();
        assert!(mgr.load_error.read().is_some());
        let _ = mgr
            .state
            .write()
            .devices
            .insert("new".to_string(), DeviceMeta::default());
        mgr.flush();
        assert_eq!(std::fs::read_to_string(&cfg).unwrap(), broken);
        let unreadables: Vec<_> = std::fs::read_dir(&tmp)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.json.unreadable-")
            })
            .collect();
        assert_eq!(unreadables.len(), 1);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn explicit_json_nulls_deserialize_cleanly() {
        let raw = r#"{
            "settings": { "lanPorts": null, "screenshotDir": null, "preferTransport": null },
            "devices": { "d1": { "label": null, "num": 9, "groups": null } },
            "groups": null,
            "wifiHistory": null,
            "dupSerials": null
        }"#;
        let st: StoreState = serde_json::from_str(raw).expect("nulls must deserialize");
        assert_eq!(st.settings.lan_ports, "5555");
        assert_eq!(st.settings.prefer_transport, "usb");
        assert_eq!(st.devices["d1"].num, 9);
        assert!(st.devices["d1"].groups.is_empty());

        let ui_raw = r#"{ "lang": null, "shellHist": null, "selected": null, "lastSingle": null, "futureKey": 123 }"#;
        let ui: UiPrefs = serde_json::from_str(ui_raw).expect("ui nulls must deserialize");
        assert_eq!(ui.sort, "num");
        assert!(ui.extra.contains_key("futureKey"));
    }

    #[test]
    fn normal_save_creates_bak_and_session_bak() {
        let tmp = std::env::temp_dir().join(format!("cp-rust-bak-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();
        let mgr = StoreManager::new(tmp.clone());
        mgr.load();
        mgr.flush();
        mgr.state.write().next_num = 5;
        mgr.flush();
        assert!(tmp.join("config.json.bak").exists());
        assert!(tmp.join("config.json.session.bak").exists());
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn find_and_import_previous_data_roundtrip() {
        let outer = std::env::temp_dir().join(format!("cp-rust-import-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&outer);
        let root = outer.join("workspace");
        let old_app = root.join("ControlPhone-v2.2.7-win64").join("data");
        let new_exe = root.join("ControlPhone-v3.0.1-win64");
        let new_data = new_exe.join("data");
        std::fs::create_dir_all(&old_app).unwrap();
        std::fs::create_dir_all(&new_data).unwrap();

        std::fs::write(
            old_app.join("config.json"),
            r#"{"devices":{"R58M1":{"num":1,"label":"Máy 1"},"R58M2":{"num":2,"label":"Máy 2"}},"groups":["Farm A"],"nextNum":3}"#,
        )
        .unwrap();
        std::fs::write(
            old_app.join("native-ui.json"),
            r#"{"theme":"light","tileW":210}"#,
        )
        .unwrap();
        std::fs::write(new_data.join("config.json"), r#"{"devices":{}}"#).unwrap();

        let found = find_previous_data(Some(&new_exe), Some(&new_data), false);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].phones, 2);

        import_previous_data(&found[0].dir, Some(&new_data)).unwrap();
        let mgr = StoreManager::new(new_data.clone());
        mgr.load();
        assert_eq!(mgr.state.read().devices.len(), 2);
        assert_eq!(mgr.ui.read().theme, "light");

        let before_baks: Vec<_> = std::fs::read_dir(&new_data)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("config.json.before-import-")
            })
            .collect();
        assert_eq!(before_baks.len(), 1);
        let _ = std::fs::remove_dir_all(&outer);
    }

    #[test]
    fn real_production_config_parses_cleanly_readonly() {
        let prod_cfg = PathBuf::from(r"d:\ControlPhone\data\config.json");
        if prod_cfg.exists() {
            let raw = std::fs::read_to_string(&prod_cfg).expect("read prod config.json");
            let st: StoreState = serde_json::from_str(&raw).expect("parse prod config.json");
            assert!(!st.devices.is_empty());
            let round = serde_json::to_string(&st).expect("serialize prod config.json");
            let st2: StoreState = serde_json::from_str(&round).expect("roundtrip prod config.json");
            assert_eq!(st.devices.len(), st2.devices.len());
        }
        let prod_ui = PathBuf::from(r"d:\ControlPhone\data\native-ui.json");
        if prod_ui.exists() {
            let raw = std::fs::read_to_string(&prod_ui).expect("read prod native-ui.json");
            let ui: UiPrefs = serde_json::from_str(&raw).expect("parse prod native-ui.json");
            let round = serde_json::to_string(&ui).expect("serialize prod native-ui.json");
            let _ui2: UiPrefs = serde_json::from_str(&round).expect("roundtrip prod native-ui.json");
        }
    }

    #[test]
    fn rev_4_migrates_kill_adb_on_exit_to_true_and_rev_5_preserves_manual_choice() {
        let tmp = std::env::temp_dir().join(format!("cp-rust-rev5-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        // 1) Cấu hình cũ rev=4 có killAdbOnExit=false -> tự nâng cấp lên rev=5, kill_adb_on_exit=true
        std::fs::write(
            tmp.join("config.json"),
            r#"{"settings":{"rev":4,"killAdbOnExit":false},"devices":{}}"#,
        )
        .unwrap();
        let mgr = StoreManager::new(tmp.clone());
        mgr.load();
        assert_eq!(mgr.state.read().settings.rev, 5);
        assert!(mgr.state.read().settings.kill_adb_on_exit);

        // 2) Nếu người dùng đã ở rev=5 và chủ động tắt killAdbOnExit=false -> giữ nguyên false
        mgr.state.write().settings.kill_adb_on_exit = false;
        mgr.flush();
        let mgr2 = StoreManager::new(tmp.clone());
        mgr2.load();
        assert_eq!(mgr2.state.read().settings.rev, 5);
        assert!(!mgr2.state.read().settings.kill_adb_on_exit);

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
