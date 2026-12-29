use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicUsize, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use chrono::{Local, TimeZone};
use parking_lot::{Mutex, RwLock};
use regex::Regex;
use tokio::sync::Semaphore;

use crate::adb;
use crate::helpers::{self, ApkBundle};
use crate::manager::{DeviceManager, PhoneDevice};
use crate::scrcpy::msg;
use crate::store::store;
use crate::tr;
use crate::win32::{find_asset, CommandNoWindowExt};

static TASK_SEQ: AtomicI32 = AtomicI32::new(1);

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct TaskResult {
    pub id: String,
    pub vid: i32,
    pub name: String,
    pub ok: bool,
    pub msg: String,
}

pub struct BatchTask {
    pub id: i32,
    pub op: String,
    pub title: String,
    pub total: usize,
    pub open_results: bool,
    pub inner: RwLock<BatchTaskState>,
}

#[derive(Clone, Debug, Default)]
pub struct BatchTaskState {
    pub done: usize,
    pub ok_count: usize,
    pub fail: usize,
    pub finished: bool,
    pub results: Vec<TaskResult>,
    pub opened_once: bool,
    pub finish_at_ms: u64,
}

impl BatchTask {
    pub fn progress(&self) -> f32 {
        if self.total == 0 {
            1.0
        } else {
            self.inner.read().done as f32 / self.total as f32
        }
    }
}

#[derive(Clone, Default)]
pub struct BatchParams {
    pub str_map: HashMap<String, String>,
    pub bool_map: HashMap<String, bool>,
    pub bundle: Option<Arc<ApkBundle>>,
}

impl BatchParams {
    pub fn s(&self, k: &str) -> &str {
        self.str_map.get(k).map(|x| x.as_str()).unwrap_or("")
    }
    pub fn b(&self, k: &str) -> bool {
        self.bool_map.get(k).copied().unwrap_or(false)
    }
}

#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct FileItem {
    pub name: String,
    pub dir: bool,
    pub link: bool,
    pub size: u64,
    pub mtime: String,
}

pub struct Actions {
    pub manager: Arc<DeviceManager>,
    pub running_tasks: AtomicUsize,
    pub tasks: RwLock<Vec<Arc<BatchTask>>>,
    scrcpy_children: Mutex<Vec<std::process::Child>>,
    on_task_update: Mutex<Option<Arc<dyn Fn(Arc<BatchTask>) + Send + Sync>>>,
}

impl Actions {
    pub fn new(manager: Arc<DeviceManager>) -> Arc<Self> {
        Arc::new(Self {
            manager,
            running_tasks: AtomicUsize::new(0),
            tasks: RwLock::new(Vec::new()),
            scrcpy_children: Mutex::new(Vec::new()),
            on_task_update: Mutex::new(None),
        })
    }

    pub fn set_on_task_update(&self, cb: Arc<dyn Fn(Arc<BatchTask>) + Send + Sync>) {
        *self.on_task_update.lock() = Some(cb);
    }

    fn notify_task(&self, t: &Arc<BatchTask>) {
        if let Some(cb) = self.on_task_update.lock().as_ref() {
            cb(t.clone());
        }
    }

    pub fn has_open_scrcpy_children(&self) -> bool {
        let mut g = self.scrcpy_children.lock();
        g.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
        !g.is_empty()
    }

    fn prune_finished_tasks(&self) {
        let mut list = self.tasks.write();
        while list.len() > 6 {
            if let Some(pos) = list.iter().rposition(|x| x.inner.read().finished) {
                list.remove(pos);
            } else {
                // Không bao giờ xoá tác vụ đang chạy dở!
                break;
            }
        }
    }

    pub fn run_batch(
        self: &Arc<Self>,
        op: &str,
        ids: &[String],
        params: BatchParams,
        title: String,
        open_results: bool,
    ) -> Option<Arc<BatchTask>> {
        let devices: Vec<Arc<PhoneDevice>> = ids
            .iter()
            .filter_map(|id| self.manager.get(id))
            .filter(|d| !d.pending && d.active_addr().is_some())
            .collect();
        if devices.is_empty() {
            return None;
        }

        let task = Arc::new(BatchTask {
            id: TASK_SEQ.fetch_add(1, Ordering::Relaxed),
            op: op.to_string(),
            title,
            total: devices.len(),
            open_results,
            inner: RwLock::new(BatchTaskState::default()),
        });

        self.tasks.write().insert(0, task.clone());
        self.prune_finished_tasks();
        self.notify_task(&task);
        self.running_tasks.fetch_add(1, Ordering::Relaxed);

        let max_jobs = store().state.read().settings.max_parallel_jobs.max(1);
        let lim = Arc::new(Semaphore::new(max_jobs));
        let me = self.clone();
        let task2 = task.clone();
        let op_str = op.to_string();

        tokio::spawn(async move {
            let mut handles = Vec::with_capacity(devices.len());
            for d in devices {
                let lim = lim.clone();
                let me = me.clone();
                let task = task2.clone();
                let op = op_str.clone();
                let p = params.clone();
                handles.push(tokio::spawn(async move {
                    let Ok(_permit) = lim.acquire().await else {
                        return;
                    };
                    let (ok, msg_out) = match d.active_addr() {
                        Some(addr) => me.exec_op(&op, &d, &addr, &p).await,
                        None => (false, "Máy đã mất kết nối".to_string()),
                    };
                    let cut: String = msg_out.chars().take(4000).collect();
                    {
                        let mut st = task.inner.write();
                        st.done += 1;
                        if ok {
                            st.ok_count += 1;
                        } else {
                            st.fail += 1;
                        }
                        st.results.push(TaskResult {
                            id: d.id.clone(),
                            vid: d.vid,
                            name: me.manager.label_of(&d),
                            ok,
                            msg: cut,
                        });
                    }
                    me.notify_task(&task);
                }));
            }
            for h in handles {
                let _ = h.await;
            }
            me.running_tasks.fetch_sub(1, Ordering::Relaxed);
            let ok_cnt = {
                let mut st = task2.inner.write();
                st.finished = true;
                st.finish_at_ms = crate::scrcpy::now_ms();
                st.ok_count
            };
            me.prune_finished_tasks();
            if task2.op == "screenshot" && ok_cnt > 0 {
                me.manager.toast(tr!("Đã lưu {0} ảnh chụp", ok_cnt), false);
            }
            me.notify_task(&task2);
        });

        Some(task)
    }

    async fn exec_op(
        &self,
        op: &str,
        d: &Arc<PhoneDevice>,
        addr: &str,
        p: &BatchParams,
    ) -> (bool, String) {
        match op {
            "shell" => {
                // Người dùng thường gõ cả tiền tố "adb shell ..." vào ô lệnh ADB shell (vd "adb shell wm size 1080x2220")
                let mut raw = p.s("cmd").trim();
                if let Some(rest) = raw.strip_prefix("adb ") {
                    let rt = rest.trim_start();
                    if let Some(after_sh) = rt.strip_prefix("shell ") {
                        raw = after_sh.trim_start();
                    }
                }
                let cmd = if p.b("root") {
                    format!("su -c {}", adb::shell_quote(raw))
                } else {
                    raw.to_string()
                };
                match adb::shell(addr, &format!("{cmd} 2>&1"), 60_000).await {
                    Ok(o) => (true, o.trim().to_string()),
                    Err(e) => (false, e),
                }
            }
            "install" => {
                let mut args = adb::sel(addr);
                if let Some(b) = &p.bundle {
                    if b.apks.len() > 1 {
                        args.extend([
                            "install-multiple".to_string(),
                            "-r".to_string(),
                            "-d".to_string(),
                        ]);
                        for a in &b.apks {
                            args.push(a.to_string_lossy().into_owned());
                        }
                    } else {
                        args.extend([
                            "install".to_string(),
                            "-r".to_string(),
                            "-d".to_string(),
                            b.apks[0].to_string_lossy().into_owned(),
                        ]);
                    }
                } else {
                    args.extend([
                        "install".to_string(),
                        "-r".to_string(),
                        "-d".to_string(),
                        p.s("file").to_string(),
                    ]);
                }
                let (_, out) = adb::run_adb(&args, 10 * 60 * 1000, None).await;
                let tail: Vec<&str> = out
                    .lines()
                    .rev()
                    .take(2)
                    .collect::<Vec<_>>()
                    .into_iter()
                    .rev()
                    .collect();
                let summary = tail.join(" ").trim().to_string();
                if !out.contains("Success") {
                    return (false, summary);
                }
                if let Some(b) = &p.bundle {
                    for (local, remote) in &b.obbs {
                        if let Some((parent, _)) = remote.rsplit_once('/') {
                            let _ = adb::shell(
                                addr,
                                &format!("mkdir -p {}", adb::shell_quote(parent)),
                                10_000,
                            )
                            .await;
                        }
                        let mut p_args = adb::sel(addr);
                        p_args.extend([
                            "push".to_string(),
                            local.to_string_lossy().into_owned(),
                            remote.clone(),
                        ]);
                        let (c, o) = adb::run_adb(&p_args, 20 * 60 * 1000, None).await;
                        if c != 0 {
                            return (
                                false,
                                tr!("Đã cài ứng dụng nhưng không chép được dữ liệu OBB: {0}", o),
                            );
                        }
                    }
                }
                (true, summary)
            }
            "uninstall" => {
                let o = adb::shell(
                    addr,
                    &format!("pm uninstall {} 2>&1", adb::shell_quote(p.s("pkg"))),
                    60_000,
                )
                .await
                .unwrap_or_else(|e| e);
                (o.contains("Success"), o.trim().to_string())
            }
            "push" => {
                let mut dir = p.s("dir").trim_end_matches('/').to_string();
                if dir.is_empty() {
                    dir = "/sdcard/Download".to_string();
                }
                dir.push('/');
                let file = p.s("file");
                let name = if !p.s("name").is_empty() {
                    p.s("name").to_string()
                } else {
                    Path::new(file)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("file")
                        .to_string()
                };
                let remote = format!("{dir}{name}");
                let mut args = adb::sel(addr);
                args.extend(["push".to_string(), file.to_string(), remote.clone()]);
                let (code, out) = adb::run_adb(&args, 10 * 60 * 1000, None).await;
                if code == 0 {
                    let a2 = addr.to_string();
                    let r2 = remote.clone();
                    tokio::spawn(async move {
                        let _ = adb::shell(
                            &a2,
                            &format!(
                                "am broadcast -a android.intent.action.MEDIA_SCANNER_SCAN_FILE -d {} >/dev/null 2>&1",
                                adb::shell_quote(&format!("file://{r2}"))
                            ),
                            10_000,
                        )
                        .await;
                    });
                    (true, remote)
                } else {
                    (false, out)
                }
            }
            "url" => {
                let o = adb::shell(
                    addr,
                    &format!(
                        "am start -a android.intent.action.VIEW -d {} 2>&1",
                        adb::shell_quote(p.s("url"))
                    ),
                    15_000,
                )
                .await
                .unwrap_or_else(|e| e);
                let last = o.trim().lines().last().unwrap_or("").to_string();
                (!o.contains("Error"), last)
            }
            "launch" => {
                let pkg = p.s("pkg");
                if let Some(s) = d.control_session() {
                    s.send(msg::start_app(pkg));
                    return (true, "đã gửi lệnh mở".to_string());
                }
                let o = adb::shell(
                    addr,
                    &format!(
                        "monkey -p {} -c android.intent.category.LAUNCHER 1 2>&1",
                        adb::shell_quote(pkg)
                    ),
                    15_000,
                )
                .await
                .unwrap_or_else(|e| e);
                let ok = !o.contains("No activities") && !o.contains("Error");
                (ok, o.trim().lines().last().unwrap_or("").to_string())
            }
            "stopapp" => {
                let _ = adb::shell(
                    addr,
                    &format!("am force-stop {}", adb::shell_quote(p.s("pkg"))),
                    15_000,
                )
                .await;
                (true, "đã dừng".to_string())
            }
            "clearapp" => {
                let o = adb::shell(
                    addr,
                    &format!("pm clear {} 2>&1", adb::shell_quote(p.s("pkg"))),
                    30_000,
                )
                .await
                .unwrap_or_else(|e| e);
                (o.contains("Success"), o.trim().to_string())
            }
            "reboot" => {
                let mut args = adb::sel(addr);
                args.push("reboot".to_string());
                let _ = adb::run_adb(&args, 20_000, None).await;
                (true, "đang khởi động lại".to_string())
            }
            "rebootrecovery" => {
                let mut args = adb::sel(addr);
                args.extend(["reboot".to_string(), "recovery".to_string()]);
                let _ = adb::run_adb(&args, 20_000, None).await;
                (true, "đang khởi động vào recovery".to_string())
            }
            "screenshot" => {
                let png = match adb::exec_out(addr, "screencap -p", 30_000).await {
                    Ok(b) if b.len() >= 100 && b[1] == 0x50 => b,
                    Ok(_) => return (false, "ảnh không hợp lệ".to_string()),
                    Err(e) => return (false, e),
                };
                let dir = PathBuf::from(&store().state.read().settings.screenshot_dir);
                let _ = std::fs::create_dir_all(&dir);
                let lbl = d.label();
                let mdl = d.inner.read().model.clone();
                let base = if !lbl.is_empty() {
                    lbl
                } else if !mdl.is_empty() {
                    mdl
                } else {
                    d.id.clone()
                };
                let file = dir.join(format!(
                    "{:03}_{}_{}.png",
                    d.num(),
                    helpers::safe_name(&base),
                    Local::now().format("%Y%m%d-%H%M%S")
                ));
                match tokio::fs::write(&file, &png).await {
                    Ok(()) => (true, file.to_string_lossy().into_owned()),
                    Err(e) => (false, e.to_string()),
                }
            }
            "tcpip" => self.manager.switch_to_wifi(d, addr).await,
            "tousb" => self.manager.switch_to_usb(d).await,
            "lanprep" => self.manager.prepare_lan(d, addr).await,
            "rootadbwifi" => {
                if !d.inner.read().root {
                    return (false, "Máy không có root".to_string());
                }
                let o = adb::shell(
                    addr,
                    "su -c 'setprop persist.adb.tcp.port 5555; setprop service.adb.tcp.port 5555; echo SET; setprop ctl.restart adbd' 2>&1",
                    20_000,
                )
                .await
                .unwrap_or_else(|e| format!("SET {e}"));
                if !o.contains("SET") {
                    return (false, o.trim().to_string());
                }
                tokio::time::sleep(Duration::from_secs(5)).await;
                let ip = d.inner.read().ip.clone();
                if ip.is_empty() {
                    return (true, "Đã đặt cổng 5555 (máy chưa có IP WiFi)".to_string());
                }
                let target = format!("{ip}:5555");
                let (_, out) =
                    adb::run_adb(&["connect".to_string(), target.clone()], 10_000, None).await;
                let ok = out.contains("connected to");
                if ok {
                    DeviceManager::remember_wifi(&d.id, &target);
                }
                (
                    ok,
                    if ok {
                        format!("Đã bật ADB WiFi cố định: {target}")
                    } else {
                        format!(
                            "Đã đặt cổng 5555 nhưng không kết nối được ({out}). ROM có thể chặn ADB TCP."
                        )
                    },
                )
            }
            "rootcheck" => {
                let o = adb::shell(addr, "su -c 'id' 2>&1", 15_000)
                    .await
                    .unwrap_or_else(|e| e);
                let ok = o.contains("uid=0");
                d.inner.write().root = ok;
                (
                    ok,
                    if ok {
                        "Có quyền root".to_string()
                    } else {
                        format!("Không có root: {}", o.trim())
                    },
                )
            }
            "pushkey" => {
                if !d.inner.read().root {
                    return (
                        false,
                        "Máy không có root — hãy tick \"Luôn cho phép từ máy tính này\" một lần trên máy"
                            .to_string(),
                    );
                }
                adb::persist_adb_key(addr).await
            }
            "pckbd" => {
                let (ok, m, prev) = helpers::pckbd_enable(addr).await;
                if ok {
                    store().update_meta(&d.id, |meta| {
                        meta.pc_keyboard = true;
                        if prev.is_some() {
                            meta.prev_ime = prev;
                        }
                    });
                }
                (ok, m)
            }
            "phonekbd" => {
                let prev = store().meta(&d.id).prev_ime;
                let (ok, m) = helpers::pckbd_disable(addr, prev.as_deref()).await;
                if ok {
                    store().update_meta(&d.id, |meta| meta.pc_keyboard = false);
                }
                (ok, m)
            }
            "stayawake" => {
                let val = if p.b("on") { 7 } else { 0 };
                let _ = adb::shell(
                    addr,
                    &format!("settings put global stay_on_while_plugged_in {val}"),
                    10_000,
                )
                .await;
                (
                    true,
                    if p.b("on") {
                        "Luôn sáng khi cắm sạc".to_string()
                    } else {
                        "Tắt luôn sáng".to_string()
                    },
                )
            }
            "brightness" => {
                let v = p.s("value").parse::<i32>().unwrap_or(40).clamp(0, 255);
                let _ = adb::shell(
                    addr,
                    &format!(
                        "settings put system screen_brightness_mode 0; settings put system screen_brightness {v}"
                    ),
                    10_000,
                )
                .await;
                (true, format!("Độ sáng {v}"))
            }
            _ => (false, format!("Thao tác không hỗ trợ: {op}")),
        }
    }

    pub async fn connect(&self, raw_addr: &str) -> (bool, String) {
        let mut addr = raw_addr.trim().to_string();
        if addr.is_empty() {
            return (false, "Thiếu địa chỉ".to_string());
        }
        static PORT_RE: OnceLock<Regex> = OnceLock::new();
        if !PORT_RE
            .get_or_init(|| Regex::new(r":\d+$").unwrap())
            .is_match(&addr)
        {
            addr.push_str(":5555");
        }
        let (_, out) = adb::run_adb(&["connect".to_string(), addr.clone()], 12_000, None).await;
        let ok = out.contains("connected to");
        if ok {
            let mut st = store().state.write();
            if !st.wifi_history.iter().any(|x| x == &addr) {
                st.wifi_history.push(addr);
                drop(st);
                store().save();
            }
        }
        (ok, out)
    }

    pub async fn pair(&self, addr: &str, code: &str) -> (bool, String) {
        let (_, out) = adb::run_adb(
            &[
                "pair".to_string(),
                addr.trim().to_string(),
                code.trim().to_string(),
            ],
            20_000,
            None,
        )
        .await;
        let ok = out.to_ascii_lowercase().contains("successfully paired");
        (ok, out)
    }

    pub async fn scan(&self, subnet: &str, port: u16) -> (usize, Vec<(String, bool, String)>) {
        let targets: Vec<(String, u16)> = (1..=254)
            .map(|i| (format!("{subnet}.{i}"), port))
            .collect();
        let mut open = adb::scan_tcp_ports(targets, 500, &self.manager.stopping).await;
        open.sort_by(|a, b| a.0.cmp(&b.0));
        let found = open.len();
        let mut results = Vec::with_capacity(found);
        for (ip, p) in open {
            let addr = format!("{ip}:{p}");
            let already = self
                .manager
                .devices()
                .iter()
                .any(|d| d.inner.read().transports.contains_key(&addr));
            if already {
                results.push((addr, true, "đã kết nối sẵn".to_string()));
                continue;
            }
            let (ok, msg) = self.connect(&addr).await;
            results.push((addr, ok, msg));
        }
        (found, results)
    }

    pub fn launch_scrcpy(
        &self,
        addr: Option<&str>,
        extra: &[&str],
        title: Option<&str>,
    ) -> (bool, String) {
        let Some(exe) = find_asset(&["scrcpy/scrcpy.exe", "vendor/scrcpy-win64-v5.0/scrcpy.exe"])
        else {
            return (false, "Không thấy scrcpy.exe".to_string());
        };
        let mut cmd = std::process::Command::new(&exe);
        if let Some(dir) = exe.parent() {
            cmd.current_dir(dir);
        }
        let mut shown_args = Vec::new();
        if let Some(a) = addr {
            let ser = a.split("@t").next().unwrap_or(a);
            cmd.args(["-s", ser]);
            shown_args.extend(["-s".to_string(), ser.to_string()]);
        }
        for &e in extra {
            cmd.arg(e);
            shown_args.push(e.to_string());
        }
        if let Some(t) = title {
            cmd.args(["--window-title", t]);
            shown_args.extend(["--window-title".to_string(), t.to_string()]);
        }
        cmd.env("ADB", adb::adb_path());
        match cmd.spawn() {
            Ok(child) => {
                let mut g = self.scrcpy_children.lock();
                // Dọn ngay các tiến trình scrcpy.exe đã đóng để không rò rỉ HANDLE Windows khi chạy 24/7
                g.retain_mut(|c| matches!(c.try_wait(), Ok(None)));
                g.push(child);
                (true, format!("Đã mở scrcpy {}", shown_args.join(" ")))
            }
            Err(e) => (false, e.to_string()),
        }
    }
}

/// Đọc danh sách card mạng IPv4 thật của PC (hỗ trợ mạng farm /22../30, kiểm tra cả Description trong `ipconfig /all` để bỏ VirtualBox/VMware/WSL/Hyper-V/TAP).
pub fn local_interfaces() -> Vec<(String, [u8; 4], u8)> {
    let Ok(out) = std::process::Command::new("ipconfig")
        .arg("/all")
        .creation_flags_no_window()
        .output()
    else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&out.stdout);
    static VIRT_RE: OnceLock<Regex> = OnceLock::new();
    static IP4_RE: OnceLock<Regex> = OnceLock::new();
    let virt_re = VIRT_RE.get_or_init(|| {
        Regex::new(r"(?i)vEthernet|VirtualBox|VMware|WSL|Hyper-V|Loopback|TAP-Windows|ZeroTier|Tailscale").unwrap()
    });
    let ip4_re = IP4_RE.get_or_init(|| Regex::new(r"(\d+\.\d+\.\d+\.\d+)").unwrap());

    let mut res = Vec::new();
    let mut cur_adapter = String::new();
    let mut cur_skip = false;
    let mut cur_ip: Option<[u8; 4]> = None;

    for line in text.lines() {
        let trimmed = line.trim();
        if !line.starts_with(' ') && !line.starts_with('\t') && trimmed.ends_with(':') {
            cur_adapter = trimmed.trim_end_matches(':').to_string();
            cur_skip = virt_re.is_match(&cur_adapter);
            cur_ip = None;
            continue;
        }
        if cur_skip {
            continue;
        }
        let low = trimmed.to_ascii_lowercase();
        if (low.starts_with("description") || low.contains(". :")) && virt_re.is_match(trimmed) {
            cur_skip = true;
            cur_ip = None;
            continue;
        }
        if low.contains("ipv4") {
            if let Some(m) = ip4_re.captures(trimmed) {
                let octs: Vec<u8> = m[1].split('.').filter_map(|x| x.parse().ok()).collect();
                if octs.len() == 4 && octs[0] != 127 && !(octs[0] == 169 && octs[1] == 254) {
                    cur_ip = Some([octs[0], octs[1], octs[2], octs[3]]);
                }
            }
        } else if (low.contains("subnet mask") || low.contains("255.")) && cur_ip.is_some() {
            if let Some(m) = ip4_re.captures(trimmed) {
                let octs: Vec<u8> = m[1].split('.').filter_map(|x| x.parse().ok()).collect();
                if octs.len() == 4 && octs[0] == 255 {
                    let mask = u32::from_be_bytes([octs[0], octs[1], octs[2], octs[3]]);
                    let prefix = mask.count_ones() as u8;
                    if let Some(ip) = cur_ip.take() {
                        res.push((cur_adapter.clone(), ip, prefix));
                    }
                }
            }
        }
    }
    res
}

pub fn local_subnets() -> Vec<(String, String, String)> {
    local_interfaces()
        .into_iter()
        .map(|(name, ip, _)| {
            (
                name,
                format!("{}.{}.{}.{}", ip[0], ip[1], ip[2], ip[3]),
                format!("{}.{}.{}", ip[0], ip[1], ip[2]),
            )
        })
        .collect()
}

pub fn local_hosts() -> Vec<String> {
    let mut set = HashSet::new();
    let mut list = Vec::new();
    for (_, ip_b, raw_prefix) in local_interfaces() {
        let prefix = raw_prefix.clamp(22, 30);
        let ip = u32::from_be_bytes(ip_b);
        let mask = u32::MAX << (32 - prefix);
        let net = ip & mask;
        let bcast = net | !mask;
        for h in (net + 1)..bcast {
            if h != ip {
                let s = format!(
                    "{}.{}.{}.{}",
                    (h >> 24) & 255,
                    (h >> 16) & 255,
                    (h >> 8) & 255,
                    h & 255
                );
                if set.insert(s.clone()) {
                    list.push(s);
                }
            }
        }
    }
    list
}

pub async fn local_hosts_async() -> Vec<String> {
    tokio::task::spawn_blocking(local_hosts)
        .await
        .unwrap_or_default()
}

pub async fn list_files(addr: &str, raw_dir: &str) -> Result<(String, Vec<FileItem>), String> {
    let dir = if raw_dir.trim().is_empty() {
        "/sdcard/"
    } else {
        raw_dir.trim()
    };
    // Dùng `find . -maxdepth 1 -mindepth 1 -exec stat ... {} +` để không bị lỗi tràn ARG_MAX trên thư mục Camera hàng vạn ảnh!
    let o = adb::shell(
        addr,
        &format!(
            "cd {} 2>&1 && find . -maxdepth 1 -mindepth 1 -exec stat -c '%F|%s|%Y|%n' {{}} + 2>/dev/null",
            adb::shell_quote(dir)
        ),
        20_000,
    )
    .await?;
    let first = o.lines().next().unwrap_or("");
    if first.contains("No such file")
        || first.contains("Permission denied")
        || first.contains("Not a directory")
        || first.contains("can't cd")
    {
        return Err(o.trim().to_string());
    }
    let mut items = Vec::new();
    for line in o.lines() {
        let parts: Vec<&str> = line.split('|').collect();
        if parts.len() < 4 {
            continue;
        }
        let raw_name = parts[3..].join("|");
        let name = raw_name
            .strip_prefix("./")
            .unwrap_or(&raw_name)
            .to_string();
        if matches!(name.as_str(), "" | "." | ".." | "*" | ".[!.]*") {
            continue;
        }
        let is_dir = parts[0].contains("directory") || parts[0].contains("symbolic link");
        let is_link = parts[0].contains("symbolic link");
        let sz = parts[1].parse::<u64>().unwrap_or(0);
        let mtime = parts[2]
            .parse::<i64>()
            .ok()
            .filter(|&t| t > 0)
            .and_then(|t| Local.timestamp_opt(t, 0).single())
            .map(|dt| dt.format("%d/%m/%Y %H:%M").to_string())
            .unwrap_or_default();
        items.push(FileItem {
            name,
            dir: is_dir,
            link: is_link,
            size: sz,
            mtime,
        });
    }
    items.sort_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| a.name.to_ascii_lowercase().cmp(&b.name.to_ascii_lowercase()))
    });
    Ok((format!("{}/", dir.trim_end_matches('/')), items))
}

pub async fn pull_file(addr: &str, remote: &str, local: &Path) -> Result<(), String> {
    let mut args = adb::sel(addr);
    args.extend([
        "pull".to_string(),
        remote.to_string(),
        local.to_string_lossy().into_owned(),
    ]);
    let (code, out) = adb::run_adb(&args, 15 * 60 * 1000, None).await;
    if code == 0 && local.exists() {
        Ok(())
    } else {
        Err(if out.is_empty() {
            "Không tải được tệp".to_string()
        } else {
            out
        })
    }
}

pub async fn delete_path(addr: &str, p: &str) -> Result<String, String> {
    let norm = p.trim();
    let has_dotdot = norm.split('/').any(|seg| seg == "..");
    let is_root_dir = matches!(
        norm.trim_end_matches('/'),
        "" | "/" | "/sdcard" | "/storage" | "/data" | "/data/local" | "/data/local/tmp"
    );
    let allowed_prefix = norm.starts_with("/sdcard/")
        || norm.starts_with("/storage/")
        || norm.starts_with("/data/local/tmp/");
    if has_dotdot || is_root_dir || !allowed_prefix {
        return Err("Chỉ cho phép xoá tệp/thư mục con trong /sdcard, /storage hoặc /data/local/tmp".to_string());
    }
    let out = adb::shell(addr, &format!("rm -rf {} 2>&1", adb::shell_quote(norm)), 30_000).await?;
    let trimmed = out.trim();
    if !trimmed.is_empty() {
        return Err(trimmed.to_string());
    }
    Ok(String::new())
}

pub async fn list_apps(addr: &str) -> Result<Vec<String>, String> {
    let o = adb::shell(addr, "pm list packages -3 2>/dev/null", 20_000).await?;
    let mut apps: Vec<String> = o
        .lines()
        .map(|l| l.replace("package:", "").trim().to_string())
        .filter(|l| !l.is_empty())
        .collect();
    apps.sort();
    Ok(apps)
}
