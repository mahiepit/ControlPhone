use std::collections::{BTreeSet, HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

use egui::{Color32, CornerRadius, Pos2, RichText, ScrollArea, Stroke, Ui, Vec2};
use parking_lot::Mutex;
use tokio::sync::Semaphore;

use crate::actions::{self, BatchTask, FileItem};
use crate::adb::{self, AdbDevice};
use crate::manager::DeviceManager;
use crate::store::{
    find_previous_data, import_previous_data, store, DeviceMeta, ImportCandidate, Settings,
};
use crate::tr;
use crate::ui::{fmt_size, icon, styled_btn, BtnKind, Palette};
use crate::win32;

pub struct AdbPreset {
    pub label: &'static str,
    pub icon: &'static str,
    pub cmd: &'static str,
    pub show_results: bool,
    pub confirm: Option<&'static str>,
}

pub const ADB_PRESETS: &[Option<AdbPreset>] = &[
    Some(AdbPreset {
        label: "Thông tin máy",
        icon: "info",
        cmd: "echo \"Model: $(getprop ro.product.model)\"; echo \"Android: $(getprop ro.build.version.release) (SDK $(getprop ro.build.version.sdk))\"; echo \"Serial: $(getprop ro.serialno)\"; echo \"Bản ROM: $(getprop ro.build.display.id)\"",
        show_results: true,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Pin & nhiệt độ",
        icon: "zap",
        cmd: "dumpsys battery | grep -E 'level|temperature|status|powered|health'",
        show_results: true,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Bộ nhớ trong",
        icon: "folder",
        cmd: "df -h /data /sdcard 2>/dev/null",
        show_results: true,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "RAM",
        icon: "grid",
        cmd: "grep -E 'MemTotal|MemAvailable' /proc/meminfo",
        show_results: true,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "IP / WiFi đang kết nối",
        icon: "wifi",
        cmd: "ip -f inet addr show wlan0 | grep inet; dumpsys wifi | grep -m1 'mWifiInfo' | sed 's/, /\\n/g' | grep -E 'SSID|RSSI|Link speed'",
        show_results: true,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Ứng dụng đang mở",
        icon: "apps",
        cmd: "dumpsys activity activities | grep -m1 -E 'mResumedActivity|topResumedActivity'",
        show_results: true,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Danh sách ứng dụng đã cài",
        icon: "package",
        cmd: "pm list packages -3 | sed 's/package://' | sort",
        show_results: true,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Độ phân giải màn hình",
        icon: "phone",
        cmd: "wm size; wm density",
        show_results: true,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Thời gian chạy (uptime)",
        icon: "refresh",
        cmd: "uptime",
        show_results: true,
        confirm: None,
    }),
    None,
    Some(AdbPreset {
        label: "Ẩn thanh 3 nút cho ứng dụng đang mở (Android 10)",
        icon: "phone",
        cmd: "if [ \"$(getprop ro.build.version.sdk)\" -ge 30 ]; then echo \"Android 11+: không cần/không hỗ trợ (game tự ẩn thanh điều hướng)\"; else P=$(dumpsys window | grep -m1 mCurrentFocus | sed 's/.* \\([^ /]*\\)\\/.*/\\1/'); case \"$P\" in *mCurrentFocus*|\"\") echo \"Không xác định được ứng dụng đang mở\";; *) C=$(settings get global policy_control); case \"$C\" in immersive.navigation=*) L=${C#immersive.navigation=};; *) L=\"\";; esac; case \",$L,\" in *\",$P,\"*) ;; *) L=\"${L:+$L,}$P\";; esac; settings put global policy_control \"immersive.navigation=$L\"; echo \"Đã ẩn thanh 3 nút trong: $L\";; esac; fi",
        show_results: true,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Hiện lại thanh 3 nút (Android 10)",
        icon: "phone",
        cmd: "settings delete global policy_control >/dev/null; echo \"Đã hiện lại thanh điều hướng ở mọi ứng dụng\"",
        show_results: true,
        confirm: None,
    }),
    None,
    Some(AdbPreset {
        label: "Bật WiFi",
        icon: "wifi",
        cmd: "svc wifi enable && echo \"Đã bật WiFi\"",
        show_results: false,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Tắt WiFi",
        icon: "wifioff",
        cmd: "svc wifi disable && echo \"Đã tắt WiFi\"",
        show_results: false,
        confirm: Some("Máy đang nối ADB qua WiFi sẽ mất kết nối."),
    }),
    Some(AdbPreset {
        label: "Bật dữ liệu di động",
        icon: "zap",
        cmd: "svc data enable && echo \"Đã bật dữ liệu\"",
        show_results: false,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Tắt dữ liệu di động",
        icon: "stop",
        cmd: "svc data disable && echo \"Đã tắt dữ liệu\"",
        show_results: false,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Dọn bộ nhớ đệm (cache) ứng dụng",
        icon: "eraser",
        cmd: "pm trim-caches 999G && echo \"Đã dọn cache\"",
        show_results: false,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Đóng ứng dụng chạy nền",
        icon: "stop",
        cmd: "am kill-all && echo \"Đã đóng ứng dụng nền\"",
        show_results: false,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Đặt pin 100% (giả lập)",
        icon: "zap",
        cmd: "dumpsys battery set level 100 && echo \"Đã đặt pin 100%\"",
        show_results: false,
        confirm: None,
    }),
    Some(AdbPreset {
        label: "Khôi phục pin thật",
        icon: "refresh",
        cmd: "dumpsys battery reset && echo \"Đã khôi phục pin thật\"",
        show_results: false,
        confirm: None,
    }),
];

// ==================== MODE PICKER SCREEN (Chế độ mở app & chọn 1 máy) ====================

#[derive(Clone, Default)]
pub struct PickerProbeInfo {
    pub model: String,
    pub serial_no: String,
    pub android_id: String,
    pub usb_sn: String,
}

pub struct ModePickerState {
    pub show_list: bool,
    pub can_cancel: bool,
    pub cancelled: bool,
    pub search: String,
    pub transport_filter: &'static str, // "all" | "usb" | "net"
    search_focused: bool,
    pub devices: Arc<Mutex<Vec<AdbDevice>>>,
    pub probed: Arc<Mutex<HashMap<String, PickerProbeInfo>>>,
    probing: Arc<Mutex<HashSet<String>>>,
    probe_sem: Arc<Semaphore>,
    pub net_scanning: Arc<AtomicBool>,
    pub direct_connecting: Arc<AtomicBool>,
    pub direct_result: Arc<Mutex<Option<Result<String, String>>>>,
    pub direct_error: Option<String>,
    pub stop: Arc<AtomicBool>,
    tracking_started: bool,
}

impl ModePickerState {
    pub fn new(start_with_list: bool, can_cancel: bool) -> Self {
        Self {
            show_list: start_with_list,
            can_cancel,
            cancelled: false,
            search: String::new(),
            transport_filter: "all",
            search_focused: false,
            devices: Arc::new(Mutex::new(Vec::new())),
            probed: Arc::new(Mutex::new(HashMap::new())),
            probing: Arc::new(Mutex::new(HashSet::new())),
            probe_sem: Arc::new(Semaphore::new(12)),
            net_scanning: Arc::new(AtomicBool::new(false)),
            direct_connecting: Arc::new(AtomicBool::new(false)),
            direct_result: Arc::new(Mutex::new(None)),
            direct_error: None,
            stop: Arc::new(AtomicBool::new(false)),
            tracking_started: false,
        }
    }

    fn parse_host_port_opt(addr: &str) -> Option<(String, u16)> {
        let clean = addr.split("@t").next()?.trim();
        if let Some(colon) = clean.rfind(':') {
            let host = clean[..colon].trim();
            let port = clean[colon + 1..].trim().parse::<u16>().ok()?;
            if !host.is_empty() && port > 0 && host.parse::<IpAddr>().is_ok() {
                return Some((host.to_string(), port));
            }
            None
        } else if clean.parse::<IpAddr>().is_ok() {
            let def_port =
                DeviceManager::parse_ports(&store().state.read().settings.lan_ports)[0];
            Some((clean.to_string(), def_port))
        } else {
            None
        }
    }

    /// Tự động nối lại các địa chỉ WiFi đã nhớ VÀ quét mạng LAN tìm thiết bị OTG/LAN & WiFi (cổng 5555 / lan_ports).
    pub fn trigger_net_discovery(&self, ctx: egui::Context, force_lan: bool) {
        if std::env::var("CP_NO_ADB").map(|v| v == "1").unwrap_or(false) {
            return;
        }
        if self.net_scanning.swap(true, Ordering::AcqRel) {
            return;
        }
        let devs = self.devices.clone();
        let stop = self.stop.clone();
        let busy = self.net_scanning.clone();

        tokio::spawn(async move {
            let _ = adb::start_server().await;
            Self::run_net_discovery_once(&devs, &stop, &ctx, force_lan).await;
            busy.store(false, Ordering::Release);
            ctx.request_repaint();
        });
    }

    async fn run_net_discovery_once(
        devs: &Arc<Mutex<Vec<AdbDevice>>>,
        stop: &Arc<AtomicBool>,
        ctx: &egui::Context,
        force_lan: bool,
    ) {
        if stop.load(Ordering::Relaxed) {
            return;
        }

        let (auto_wifi, lan_auto, lan_ports_str, has_lan_ready, saved_addrs) = {
            let st = store().state.read();
            let mut set = BTreeSet::new();
            let mut any_lan_ready = false;
            for m in st.devices.values() {
                if m.lan_ready {
                    any_lan_ready = true;
                }
                if let Some(w) = m.wifi.as_deref() {
                    let wt = w.trim();
                    if !wt.is_empty() {
                        set.insert(wt.to_string());
                    }
                }
            }
            for h in &st.wifi_history {
                let ht = h.trim();
                if !ht.is_empty() {
                    set.insert(ht.to_string());
                }
            }
            (
                st.settings.auto_reconnect_wifi,
                st.settings.lan_auto,
                st.settings.lan_ports.clone(),
                any_lan_ready,
                set,
            )
        };

        let (online_addrs, online_ips, offline_net_addrs) = {
            let cur = devs.lock();
            let mut on_a = HashSet::new();
            let mut on_ip = HashSet::new();
            let mut off_a = Vec::new();
            for d in cur.iter() {
                if d.state == "device" {
                    on_a.insert(d.addr.clone());
                    on_a.insert(d.serial.clone());
                    if adb::is_wifi_serial(&d.addr) {
                        if let Some((ip, _)) = Self::parse_host_port_opt(&d.addr) {
                            on_ip.insert(ip);
                        }
                    }
                } else if d.state == "offline" && adb::is_wifi_serial(&d.addr) {
                    off_a.push(d.serial.clone());
                }
            }
            (on_a, on_ip, off_a)
        };

        // Gỡ các socket TCP bị kẹt trạng thái "offline" cũ để `adb connect` tạo phiên sạch
        for dead in offline_net_addrs {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            let _ = adb::run_adb(&["disconnect".to_string(), dead], 4000, Some(stop)).await;
        }

        let mut probed_hp: HashSet<(String, u16)> = HashSet::new();

        // Bước 1 (<0.5s): Kiểm tra & kết nối nhanh toàn bộ địa chỉ WiFi / LAN từng lưu trong config.json
        if (auto_wifi || lan_auto || has_lan_ready || force_lan) && !saved_addrs.is_empty() {
            let mut ip_targets = Vec::new();
            let mut host_targets = Vec::new();
            for addr in saved_addrs {
                if online_addrs.contains(&addr) {
                    continue;
                }
                if let Some((ip, port)) = Self::parse_host_port_opt(&addr) {
                    if online_ips.contains(&ip) {
                        continue;
                    }
                    if probed_hp.insert((ip.clone(), port)) {
                        ip_targets.push((ip, port));
                    }
                } else {
                    host_targets.push(addr);
                }
            }

            let mut to_connect = host_targets;
            if !ip_targets.is_empty() && !stop.load(Ordering::Relaxed) {
                let open = adb::scan_tcp_ports(ip_targets, 450, stop).await;
                for (ip, p) in open {
                    to_connect.push(format!("{ip}:{p}"));
                }
            }

            Self::connect_batch(to_connect, stop, ctx).await;
        }

        if stop.load(Ordering::Relaxed) {
            return;
        }

        // Bước 2 (~0.8-1.5s): Quét dải mạng LAN của PC để tìm các máy gắn trên Box OTG/LAN hoặc máy WiFi mới mở cổng ADB (5555 / lan_ports)
        if lan_auto || has_lan_ready || force_lan {
            let mut ports = DeviceManager::parse_ports(&lan_ports_str);
            if !ports.contains(&5555) {
                ports.push(5555);
            }
            let cur_online_ips: HashSet<String> = {
                let cur = devs.lock();
                cur.iter()
                    .filter(|d| d.state == "device" && adb::is_wifi_serial(&d.addr))
                    .filter_map(|d| Self::parse_host_port_opt(&d.addr).map(|(ip, _)| ip))
                    .collect()
            };

            let hosts = actions::local_hosts_async().await;
            let mut scan_targets = Vec::with_capacity(hosts.len() * ports.len());
            for h in hosts {
                if cur_online_ips.contains(&h) {
                    continue;
                }
                for &p in &ports {
                    if probed_hp.insert((h.clone(), p)) {
                        scan_targets.push((h.clone(), p));
                    }
                }
            }

            if !scan_targets.is_empty() && !stop.load(Ordering::Relaxed) {
                let open = adb::scan_tcp_ports(scan_targets, 450, stop).await;
                let picked = DeviceManager::pick_lan_targets(&open, &ports);
                Self::connect_batch(picked, stop, ctx).await;
            }
        }
    }

    async fn connect_batch(targets: Vec<String>, stop: &Arc<AtomicBool>, ctx: &egui::Context) {
        if targets.is_empty() || stop.load(Ordering::Relaxed) {
            return;
        }
        let sem = Arc::new(Semaphore::new(8));
        let mut tasks = Vec::with_capacity(targets.len());
        for t in targets {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let sem = sem.clone();
            let stop2 = stop.clone();
            let ctx2 = ctx.clone();
            tasks.push(tokio::spawn(async move {
                let Ok(_p) = sem.acquire().await else { return };
                if stop2.load(Ordering::Relaxed) {
                    return;
                }
                let (_, out) =
                    adb::run_adb(&["connect".to_string(), t], 5500, Some(&stop2)).await;
                if out.to_ascii_lowercase().contains("connected to") {
                    ctx2.request_repaint();
                }
            }));
        }
        for tk in tasks {
            let _ = tk.await;
        }
    }

    pub fn ensure_tracking(&mut self, ctx: egui::Context) {
        if self.tracking_started {
            return;
        }
        self.tracking_started = true;
        if std::env::var("CP_NO_ADB").map(|v| v == "1").unwrap_or(false) {
            return;
        }
        let devs = self.devices.clone();
        let probed = self.probed.clone();
        let probing = self.probing.clone();
        let probe_sem = self.probe_sem.clone();
        let stop = self.stop.clone();

        // Luồng 1: Theo dõi danh sách thiết bị theo thời gian thực qua `host:track-devices-l`
        {
            let ctx_track = ctx.clone();
            let devs_track = devs.clone();
            let stop_track = stop.clone();
            tokio::spawn(async move {
                let _ = adb::start_server().await;
                let ctx2 = ctx_track.clone();
                let stop_cb = stop_track.clone();
                adb::track_devices(
                    move |list| {
                        *devs_track.lock() = list.clone();
                        for d in list.into_iter().filter(|x| x.state == "device") {
                            let should_probe = !probed.lock().contains_key(&d.addr)
                                && probing.lock().insert(d.addr.clone());
                            if should_probe {
                                let addr = d.addr.clone();
                                let net = adb::is_wifi_serial(&addr);
                                let p_map = probed.clone();
                                let p_set = probing.clone();
                                let sem = probe_sem.clone();
                                let stop_p = stop_cb.clone();
                                let c3 = ctx2.clone();
                                tokio::spawn(async move {
                                    let Ok(_permit) = sem.acquire().await else {
                                        p_set.lock().remove(&addr);
                                        return;
                                    };
                                    if stop_p.load(Ordering::Relaxed) {
                                        p_set.lock().remove(&addr);
                                        return;
                                    }
                                    let cmd = if net {
                                        "getprop ro.product.model; \
                                         echo \"SN=$(getprop ro.serialno)\"; \
                                         echo \"AID=$(settings get secure android_id 2>/dev/null)\"; \
                                         echo \"USBSN=$(su -c 'cat /config/usb_gadget/*/strings/0x409/serialnumber /sys/class/android_usb/android0/iSerial' 2>/dev/null | head -n1)\""
                                    } else {
                                        "getprop ro.product.model; \
                                         echo \"SN=$(getprop ro.serialno)\"; \
                                         echo \"AID=$(settings get secure android_id 2>/dev/null)\""
                                    };
                                    if let Ok(o) = adb::shell(&addr, cmd, 10_000).await {
                                        let lines: Vec<&str> =
                                            o.lines().map(|s| s.trim()).collect();
                                        let mdl = lines
                                            .iter()
                                            .copied()
                                            .find(|s| {
                                                !s.starts_with("SN=")
                                                    && !s.starts_with("AID=")
                                                    && !s.starts_with("USBSN=")
                                            })
                                            .unwrap_or("")
                                            .to_string();
                                        let sn = lines
                                            .iter()
                                            .find_map(|s| s.strip_prefix("SN="))
                                            .filter(|s| !s.is_empty() && *s != "unknown")
                                            .unwrap_or("")
                                            .to_string();
                                        let aid = lines
                                            .iter()
                                            .find_map(|s| s.strip_prefix("AID="))
                                            .filter(|s| s.len() >= 6 && *s != "null")
                                            .map(|s| s.to_ascii_lowercase())
                                            .unwrap_or_default();
                                        let usb_sn = lines
                                            .iter()
                                            .find_map(|s| s.strip_prefix("USBSN="))
                                            .filter(|s| s.len() >= 6)
                                            .unwrap_or("")
                                            .to_string();
                                        if !mdl.is_empty() || !sn.is_empty() || !usb_sn.is_empty() {
                                            p_map.lock().insert(
                                                addr.clone(),
                                                PickerProbeInfo {
                                                    model: mdl,
                                                    serial_no: sn,
                                                    android_id: aid,
                                                    usb_sn,
                                                },
                                            );
                                            c3.request_repaint();
                                        }
                                    }
                                    p_set.lock().remove(&addr);
                                });
                            }
                        }
                        ctx2.request_repaint();
                    },
                    |_| {},
                    stop_track,
                )
                .await;
            });
        }

        // Luồng 2: Khởi chạy dò thiết bị WiFi & OTG/LAN ngay lập tức và lặp nhẹ mỗi 12 giây khi còn ở màn hình chọn máy
        {
            let devs_net = devs;
            let stop_net = stop;
            let busy_net = self.net_scanning.clone();
            let ctx_net = ctx;
            tokio::spawn(async move {
                loop {
                    if stop_net.load(Ordering::Relaxed) {
                        break;
                    }
                    if !busy_net.swap(true, Ordering::AcqRel) {
                        Self::run_net_discovery_once(&devs_net, &stop_net, &ctx_net, false).await;
                        busy_net.store(false, Ordering::Release);
                        ctx_net.request_repaint();
                    }
                    for _ in 0..24 {
                        if stop_net.load(Ordering::Relaxed) {
                            return;
                        }
                        tokio::time::sleep(Duration::from_millis(500)).await;
                    }
                }
            });
        }
    }

    pub fn stop_tracking(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    pub fn resolve_picker_meta<'a>(
        devices: &'a std::collections::BTreeMap<String, DeviceMeta>,
        addr: &str,
        info: Option<&PickerProbeInfo>,
    ) -> Option<&'a DeviceMeta> {
        let aid = info.map(|i| i.android_id.as_str()).unwrap_or("");
        let aid12: String = aid.chars().take(12).collect();

        if !adb::is_wifi_serial(addr) {
            let s = adb::split_addr(addr).0;
            if !aid12.is_empty() {
                if let Some(m) = devices.get(&format!("{s}#{aid12}")) {
                    return Some(m);
                }
            }
            if let Some(m) = devices.get(s) {
                if aid.is_empty()
                    || m.android_id.as_deref().unwrap_or("").is_empty()
                    || m.android_id.as_deref() == Some(aid)
                {
                    return Some(m);
                }
            }
            let p = format!("{s}#");
            return devices
                .iter()
                .find(|(k, m)| {
                    k.starts_with(&p)
                        && (aid.is_empty()
                            || m.android_id.as_deref().unwrap_or("").is_empty()
                            || m.android_id.as_deref() == Some(aid))
                })
                .map(|(_, v)| v)
                .or_else(|| devices.get(s));
        }

        // Thiết bị WiFi / Box OTG-LAN: ưu tiên khớp theo USB serial thật + Android ID (chính xác 100% kể cả ROM nhân bản)
        if let Some(sn) = info.map(|i| i.usb_sn.as_str()).filter(|s| !s.is_empty()) {
            if !aid12.is_empty() {
                if let Some(m) = devices.get(&format!("{sn}#{aid12}")) {
                    return Some(m);
                }
            }
            let p = format!("{sn}#");
            if !aid.is_empty() {
                if let Some((_, m)) = devices
                    .iter()
                    .find(|(k, m)| k.starts_with(&p) && m.android_id.as_deref() == Some(aid))
                {
                    return Some(m);
                }
            }
            if let Some(m) = devices.get(sn) {
                return Some(m);
            }
            if let Some((_, m)) = devices.iter().find(|(k, _)| k.starts_with(&p)) {
                return Some(m);
            }
        }

        // Tiếp theo: khớp theo địa chỉ WiFi / LAN đã nhớ (kiểm tra chéo android_id nếu có để tránh trùng IP DHCP cũ)
        let wifi_hits: Vec<&DeviceMeta> = devices
            .values()
            .filter(|m| {
                m.wifi.as_deref() == Some(addr)
                    && (aid.is_empty()
                        || m.android_id.as_deref().unwrap_or("").is_empty()
                        || m.android_id.as_deref() == Some(aid))
            })
            .take(2)
            .collect();
        if wifi_hits.len() == 1 {
            return Some(wifi_hits[0]);
        }

        // Cuối cùng: khớp theo ro.serialno + android_id (hỗ trợ cả máy không root kết nối qua WiFi)
        if let Some(sno) = info.map(|i| i.serial_no.as_str()).filter(|s| !s.is_empty()) {
            if !aid.is_empty() {
                if let Some(m) = devices.values().find(|m| {
                    m.serial_no.as_deref() == Some(sno) && m.android_id.as_deref() == Some(aid)
                }) {
                    return Some(m);
                }
            }
            if !aid12.is_empty() {
                if let Some(m) = devices.get(&format!("{sno}#{aid12}")) {
                    return Some(m);
                }
            }
            if let Some(m) = devices.get(sno) {
                if aid.is_empty()
                    || m.android_id.as_deref().unwrap_or("").is_empty()
                    || m.android_id.as_deref() == Some(aid)
                {
                    return Some(m);
                }
            }
        }
        None
    }

    /// Trả về `Some(None)` = chọn Điều khiển tất cả; `Some(Some(addr))` = chọn 1 máy `addr`.
    pub fn render(&mut self, ui: &mut Ui, pal: &Palette) -> Option<Option<String>> {
        let mut chosen: Option<Option<String>> = None;

        if let Some(res) = self.direct_result.lock().take() {
            match res {
                Ok(addr) => {
                    store().ui.write().last_single = addr.clone();
                    store().save_ui();
                    return Some(Some(addr));
                }
                Err(e) => {
                    self.direct_error = Some(if e.trim().is_empty() {
                        tr!("Không kết nối được tới địa chỉ này")
                    } else {
                        e
                    });
                }
            }
        }

        if !self.show_list {
            ui.vertical_centered(|ui| {
                let top_pad = ((ui.available_height() - 280.0) * 0.5).max(24.0);
                ui.add_space(top_pad);
                ui.label(RichText::new("ControlPhone").size(26.0).strong().color(pal.text));
                ui.add_space(4.0);
                ui.label(RichText::new(tr!("Chọn cách làm việc")).size(13.5).color(pal.muted));
                ui.add_space(22.0);

                ui.horizontal(|ui| {
                    let total_w = 640.0;
                    let side = ((ui.available_width() - total_w) * 0.5).max(12.0);
                    ui.add_space(side);
                    if mode_card(
                        ui,
                        pal,
                        "grid",
                        &tr!("Điều khiển tất cả máy"),
                        &tr!("Kết nối cả dàn điện thoại, xem lưới, điều khiển đồng bộ nhiều máy cùng lúc."),
                    ) {
                        chosen = Some(None);
                    }
                    ui.add_space(16.0);
                    if mode_card(
                        ui,
                        pal,
                        "phone",
                        &tr!("Chỉ hiển thị 1 điện thoại"),
                        &tr!("Chọn 1 máy trong danh sách — chỉ kết nối máy đó, hiện 1 màn hình lớn, mượt nhất."),
                    ) {
                        self.show_list = true;
                        self.ensure_tracking(ui.ctx().clone());
                    }
                });
            });
            return chosen;
        }

        self.ensure_tracking(ui.ctx().clone());
        if ui.input(|i| i.key_pressed(egui::Key::Escape)) {
            if self.can_cancel {
                self.cancelled = true;
            } else {
                self.show_list = false;
                self.search_focused = false;
            }
            return None;
        }

        let scanning = self.net_scanning.load(Ordering::Acquire);
        let direct_busy = self.direct_connecting.load(Ordering::Acquire);

        egui::Frame::NONE
            .inner_margin(egui::Margin::same(22))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    if styled_btn(ui, pal, Some("back"), &tr!("Quay lại"), BtnKind::Ghost).clicked() {
                        if self.can_cancel {
                            self.cancelled = true;
                        } else {
                            self.show_list = false;
                            self.search_focused = false;
                        }
                    }
                    ui.label(
                        RichText::new(tr!("Chọn điện thoại muốn hiển thị"))
                            .size(16.0)
                            .strong(),
                    );
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if styled_btn(ui, pal, Some("grid"), &tr!("Điều khiển tất cả máy"), BtnKind::Default).clicked() {
                            chosen = Some(None);
                        }
                        let scan_lbl = if scanning {
                            tr!("Đang dò WiFi / LAN…")
                        } else {
                            tr!("Quét mạng LAN")
                        };
                        if ui
                            .add_enabled_ui(!scanning, |ui| {
                                styled_btn(ui, pal, Some("scan"), &scan_lbl, BtnKind::Default)
                            })
                            .inner
                            .on_hover_text(tr!(
                                "Tự tìm điện thoại kết nối qua WiFi hoặc Box OTG/LAN trong mạng nội bộ"
                            ))
                            .clicked()
                        {
                            self.trigger_net_discovery(ui.ctx().clone(), true);
                        }
                    });
                });
                ui.add_space(10.0);

                let direct_ip_target = Self::parse_host_port_opt(self.search.trim())
                    .map(|(h, p)| format!("{h}:{p}"));
                let mut trigger_direct = false;

                ui.horizontal(|ui| {
                    let reserve_w = if direct_ip_target.is_some() { 190.0 } else { 0.0 };
                    let te = ui.add(
                        egui::TextEdit::singleline(&mut self.search)
                            .hint_text(tr!("Tìm số, tên, model, serial, hoặc nhập IP:5555…"))
                            .desired_width((ui.available_width() - reserve_w).max(160.0)),
                    );
                    if !self.search_focused {
                        te.request_focus();
                        self.search_focused = true;
                    }
                    if te.changed() {
                        self.direct_error = None;
                    }
                    if te.lost_focus()
                        && ui.input(|i| i.key_pressed(egui::Key::Enter))
                        && direct_ip_target.is_some()
                    {
                        trigger_direct = true;
                    }
                    if let Some(ref ip_addr) = direct_ip_target {
                        let btn_lbl = if direct_busy {
                            tr!("Đang kết nối…")
                        } else {
                            format!("{} {ip_addr}", tr!("Kết nối"))
                        };
                        if ui
                            .add_enabled_ui(!direct_busy, |ui| {
                                styled_btn(ui, pal, Some("wifi"), &btn_lbl, BtnKind::Primary)
                            })
                            .inner
                            .clicked()
                        {
                            trigger_direct = true;
                        }
                    }
                });

                if trigger_direct {
                    if let Some(target) = direct_ip_target {
                        if !self.direct_connecting.swap(true, Ordering::AcqRel) {
                            self.direct_error = None;
                            let stop2 = self.stop.clone();
                            let busy2 = self.direct_connecting.clone();
                            let res2 = self.direct_result.clone();
                            let ctx2 = ui.ctx().clone();
                            tokio::spawn(async move {
                                let _ = adb::start_server().await;
                                let (_, out) = adb::run_adb(
                                    &["connect".to_string(), target.clone()],
                                    6000,
                                    Some(&stop2),
                                )
                                .await;
                                let low = out.to_ascii_lowercase();
                                if low.contains("connected to") && !low.contains("unable") {
                                    *res2.lock() = Some(Ok(target));
                                } else {
                                    *res2.lock() = Some(Err(out));
                                }
                                busy2.store(false, Ordering::Release);
                                ctx2.request_repaint();
                            });
                        }
                    }
                }

                if let Some(ref err_txt) = self.direct_error {
                    ui.add_space(4.0);
                    ui.label(RichText::new(err_txt).size(11.8).color(pal.bad));
                }

                ui.add_space(8.0);
                let devs = self.devices.lock().clone();
                let probed = self.probed.lock().clone();
                let last = store().ui.read().last_single.clone();
                let q = self.search.trim().to_ascii_lowercase();

                let usb_total = devs.iter().filter(|d| !adb::is_wifi_serial(&d.addr)).count();
                let net_total = devs.iter().filter(|d| adb::is_wifi_serial(&d.addr)).count();

                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 6.0;
                    for (key, ic, lbl) in [
                        ("all", "grid", format!("{} ({})", tr!("Tất cả"), devs.len())),
                        ("usb", "usb", format!("USB ({usb_total})")),
                        ("net", "wifi", format!("WiFi / OTG-LAN ({net_total})")),
                    ] {
                        let kind = if self.transport_filter == key {
                            BtnKind::Primary
                        } else {
                            BtnKind::Default
                        };
                        if styled_btn(ui, pal, Some(ic), &lbl, kind).clicked() {
                            self.transport_filter = key;
                        }
                    }
                    if scanning {
                        ui.add_space(6.0);
                        ui.label(
                            RichText::new(tr!("Đang dò thiết bị WiFi / OTG-LAN…"))
                                .size(11.8)
                                .color(pal.muted),
                        );
                    }
                });

                ui.add_space(8.0);

                let st = store().state.read();
                let mut rows = Vec::new();
                for d in &devs {
                    let is_net = adb::is_wifi_serial(&d.addr);
                    if self.transport_filter == "usb" && is_net {
                        continue;
                    }
                    if self.transport_filter == "net" && !is_net {
                        continue;
                    }
                    let info = probed.get(&d.addr);
                    let meta = Self::resolve_picker_meta(&st.devices, &d.addr, info);
                    let num = meta.map(|m| m.num).unwrap_or(0);
                    let lbl = meta.map(|m| m.label.clone()).unwrap_or_default();
                    let mdl = info
                        .map(|i| i.model.as_str())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| d.model_hint.clone());
                    let sn_str = info
                        .and_then(|i| {
                            if !i.usb_sn.is_empty() {
                                Some(i.usb_sn.as_str())
                            } else if !i.serial_no.is_empty() && is_net {
                                Some(i.serial_no.as_str())
                            } else {
                                None
                            }
                        })
                        .unwrap_or("")
                        .to_string();
                    let hay = format!(
                        "{} {lbl} {mdl} {} {sn_str} {}",
                        if num > 0 { format!("#{num} h{num}") } else { String::new() },
                        d.addr,
                        if is_net { "wifi lan otg" } else { "usb" }
                    )
                    .to_ascii_lowercase();
                    if q.is_empty() || hay.contains(&q) {
                        rows.push((d.clone(), num, lbl, mdl, sn_str, is_net, d.addr == last));
                    }
                }
                drop(st);

                rows.sort_by(|a, b| {
                    b.6.cmp(&a.6)
                        .then_with(|| {
                            let na = if a.1 > 0 { a.1 } else { i32::MAX };
                            let nb = if b.1 > 0 { b.1 } else { i32::MAX };
                            na.cmp(&nb)
                        })
                        .then_with(|| a.5.cmp(&b.5))
                        .then_with(|| a.0.addr.cmp(&b.0.addr))
                });

                if devs.is_empty() || rows.is_empty() {
                    ui.add_space(28.0);
                    ui.vertical_centered(|ui| {
                        let empty_msg = if devs.is_empty() {
                            if scanning {
                                tr!("Đang dò điện thoại USB, WiFi và Box OTG/LAN…")
                            } else {
                                tr!("Đang tìm điện thoại… (cắm USB, bật WiFi/OTG-LAN hoặc bấm Quét mạng LAN)")
                            }
                        } else {
                            tr!("Không có máy nào khớp.")
                        };
                        ui.label(RichText::new(empty_msg).color(pal.muted));
                    });
                } else {
                    ScrollArea::vertical().id_salt("mode_phone_list").show(ui, |ui| {
                        for (d, num, lbl, mdl, sn, is_net, is_last) in rows {
                            let ready = d.state == "device";
                            let border = if is_last { pal.accent } else { pal.line };
                            let frame = egui::Frame::NONE
                                .fill(pal.bg2)
                                .stroke(Stroke::new(1.0_f32, border))
                                .corner_radius(CornerRadius::same(8))
                                .inner_margin(egui::Margin::symmetric(12, 9));
                            let resp = frame
                                .show(ui, |ui| {
                                    ui.horizontal(|ui| {
                                        ui.allocate_ui(Vec2::new(66.0, 32.0), |ui| {
                                            ui.label(
                                                RichText::new(if num > 0 {
                                                    format!("#{num:02}")
                                                } else {
                                                    "#—".to_string()
                                                })
                                                .size(16.0)
                                                .strong()
                                                .color(pal.accent),
                                            );
                                        });
                                        ui.vertical(|ui| {
                                            let title = if !lbl.is_empty() {
                                                &lbl
                                            } else if !mdl.is_empty() {
                                                &mdl
                                            } else {
                                                &d.addr
                                            };
                                            ui.label(RichText::new(title).strong().color(pal.text));
                                            let mut sub = String::new();
                                            if !lbl.is_empty() && !mdl.is_empty() {
                                                sub.push_str(&mdl);
                                                sub.push_str(" · ");
                                            }
                                            sub.push_str(&d.addr);
                                            if !sn.is_empty() {
                                                sub.push_str("  ·  SN ");
                                                sub.push_str(&sn);
                                            }
                                            if is_last {
                                                sub.push_str("  ·  ");
                                                sub.push_str(&tr!("dùng lần trước"));
                                            }
                                            ui.label(RichText::new(sub).size(11.5).color(pal.muted));
                                        });
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                let st_lbl = if ready {
                                                    if is_net {
                                                        "WiFi / LAN"
                                                    } else {
                                                        "USB"
                                                    }
                                                } else {
                                                    &d.state
                                                };
                                                let badge_col = if !ready {
                                                    pal.warn
                                                } else if is_net {
                                                    pal.accent
                                                } else {
                                                    pal.ok
                                                };
                                                ui.label(
                                                    RichText::new(st_lbl)
                                                        .size(11.5)
                                                        .strong()
                                                        .color(badge_col),
                                                );
                                            },
                                        );
                                    });
                                })
                                .response
                                .interact(egui::Sense::click());
                            if ready && resp.hovered() {
                                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            }
                            if ready && resp.clicked() {
                                store().ui.write().last_single = d.addr.clone();
                                store().save_ui();
                                chosen = Some(Some(d.addr));
                            }
                            ui.add_space(4.0);
                        }
                    });
                }
            });

        chosen
    }
}

fn mode_card(ui: &mut Ui, pal: &Palette, ic: &str, title: &str, desc: &str) -> bool {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(304.0, 178.0), egui::Sense::click());
    if resp.hovered() {
        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
    }
    let border = if resp.hovered() { pal.accent } else { pal.line };
    let fill = if resp.hovered() { pal.hover } else { pal.bg2 };
    let painter = ui.painter_at(rect);
    painter.rect_filled(rect, CornerRadius::same(12), fill);
    painter.rect_stroke(
        rect,
        CornerRadius::same(12),
        Stroke::new(1.0_f32, border),
        egui::StrokeKind::Inside,
    );

    let mut child = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect.shrink2(Vec2::new(22.0, 22.0)))
            .layout(egui::Layout::top_down(egui::Align::LEFT)),
    );
    child.label(RichText::new(icon(ic)).size(32.0).color(pal.accent));
    child.add_space(10.0);
    child.label(RichText::new(title).size(16.5).strong().color(pal.text));
    child.add_space(6.0);
    child.label(RichText::new(desc).size(12.5).color(pal.muted));
    resp.clicked()
}

// ==================== MODAL & NON-MODAL DIALOG STATES ====================

pub enum ConfirmAction {
    RestartAdb,
    DeleteGroup(String),
    AddSelectedToNewGroup(String),
    RenumberAll(Vec<String>),
    Reboot(Vec<String>),
    RebootRecovery(String),
    ToWifi(Vec<String>),
    ToUsb(Vec<String>),
    LanPrep(Vec<String>),
    RootAdbWifi(Vec<String>),
    AdbPreset {
        ids: Vec<String>,
        label: String,
        cmd: String,
        show: bool,
    },
    UninstallPkg {
        ids: Vec<String>,
        pkg: String,
    },
    ClearPkg {
        ids: Vec<String>,
        pkg: String,
    },
    DeleteRemoteFile {
        addr: String,
        full_path: String,
        reload_dir: String,
    },
    ReleaseOtherAdb {
        port: u16,
        count: usize,
    },
    ImportOldData(PathBuf),
}

pub struct ConfirmDialog {
    pub title: String,
    pub message: String,
    pub ok_label: String,
    pub danger: bool,
    pub action: ConfirmAction,
}

pub enum PromptAction {
    NewGroup,
    RenameDevice(String),
    RenumberDevice(String),
}

pub struct PromptDialog {
    pub title: String,
    pub label: String,
    pub value: String,
    pub hint: String,
    pub action: PromptAction,
    pub focused: bool,
}

pub struct TextDialog {
    pub text: String,
    pub press_enter: bool,
    pub focused: bool,
}

pub struct UrlDialog {
    pub url: String,
    pub focused: bool,
}

pub struct ShellDialog {
    pub ids: Vec<String>,
    pub cmd: String,
    pub root: bool,
    pub any_root: bool,
    pub focused: bool,
}

pub struct BrightnessDialog {
    pub value: i32,
}

pub struct PushDialog {
    pub ids: Vec<String>,
    pub files: Vec<PathBuf>,
    pub remote_dir: String,
}

pub struct GroupDialog {
    pub ids: Vec<String>,
    pub remove: bool,
    pub name: String,
    pub focused: bool,
}

pub struct AppsDialog {
    pub ids: Vec<String>,
    pub source_id: Option<String>,
    pub source_label: String,
    pub filter: String,
    pub loading: Arc<AtomicBool>,
    pub apps: Arc<Mutex<Result<Vec<String>, String>>>,
}

pub struct FilesDialog {
    pub dev_id: String,
    pub dev_label: String,
    pub addr: String,
    pub path_input: String,
    pub current_dir: Arc<Mutex<String>>,
    pub upload_all_selected: bool,
    pub loading: Arc<AtomicBool>,
    pub items: Arc<Mutex<Result<Vec<FileItem>, String>>>,
}

impl FilesDialog {
    pub fn load_dir(&self, dir: String, ctx: egui::Context) {
        self.loading.store(true, Ordering::Release);
        let addr = self.addr.clone();
        let cur = self.current_dir.clone();
        let items = self.items.clone();
        let loading = self.loading.clone();
        tokio::spawn(async move {
            match actions::list_files(&addr, &dir).await {
                Ok((np, list)) => {
                    *cur.lock() = np.clone();
                    store().ui.write().files_path = np;
                    store().save_ui();
                    *items.lock() = Ok(list);
                }
                Err(e) => {
                    *items.lock() = Err(e);
                }
            }
            loading.store(false, Ordering::Release);
            ctx.request_repaint();
        });
    }
}

pub struct SettingsDraft {
    pub thumb_max: String,
    pub thumb_br_kbps: String,
    pub thumb_fps: String,
    pub hq_max: String,
    pub hq_br_kbps: String,
    pub hq_fps: String,
    pub prefer_transport: String,
    pub max_parallel_start: String,
    pub max_parallel_jobs: String,
    pub screenshot_dir: String,
    pub software_encoder: bool,
    pub screen_off_on_connect: bool,
    pub power_on_connect: bool,
    pub auto_reconnect_wifi: bool,
    pub kill_adb_on_exit: bool,
    pub auto_persist_key: bool,
    pub focus_viewer: bool,
    pub lan_auto: bool,
    pub lan_ports: String,
    pub candidates: Vec<ImportCandidate>,
    pub show_import_menu: bool,
}

impl SettingsDraft {
    pub fn from_current() -> Self {
        let s: Settings = store().state.read().settings.clone();
        Self {
            thumb_max: s.thumb_max_size.to_string(),
            thumb_br_kbps: (s.thumb_bit_rate / 1000).to_string(),
            thumb_fps: s.thumb_fps.to_string(),
            hq_max: s.hq_max_size.to_string(),
            hq_br_kbps: (s.hq_bit_rate / 1000).to_string(),
            hq_fps: s.hq_fps.to_string(),
            prefer_transport: if s.prefer_transport == "wifi" {
                "wifi".to_string()
            } else {
                "usb".to_string()
            },
            max_parallel_start: s.max_parallel_start.to_string(),
            max_parallel_jobs: s.max_parallel_jobs.to_string(),
            screenshot_dir: s.screenshot_dir,
            software_encoder: s.software_encoder,
            screen_off_on_connect: s.screen_off_on_connect,
            power_on_connect: s.power_on_connect,
            auto_reconnect_wifi: s.auto_reconnect_wifi,
            kill_adb_on_exit: s.kill_adb_on_exit,
            auto_persist_key: s.auto_persist_key,
            focus_viewer: s.focus_viewer,
            lan_auto: s.lan_auto,
            lan_ports: s.lan_ports,
            candidates: find_previous_data(None, None, true),
            show_import_menu: false,
        }
    }
}

pub struct ScanDialog {
    pub subnet: String,
    pub port: String,
    pub subnets_note: String,
    pub scanning: Arc<AtomicBool>,
    pub results: Arc<Mutex<Option<(usize, Vec<(String, bool, String)>)>>>,
}

pub struct PairDialog {
    pub pair_addr: String,
    pub code: String,
    pub connect_addr: String,
    pub busy: Arc<AtomicBool>,
}

pub struct OtgDialog {
    pub serial: String,
}

pub struct DiagDialog {
    pub adb_version: Arc<Mutex<String>>,
}

#[derive(Default)]
pub struct DialogBag {
    pub confirm: Option<ConfirmDialog>,
    pub prompt: Option<PromptDialog>,
    pub text: Option<TextDialog>,
    pub url: Option<UrlDialog>,
    pub shell: Option<ShellDialog>,
    pub brightness: Option<BrightnessDialog>,
    pub push: Option<PushDialog>,
    pub group: Option<GroupDialog>,
    pub info_id: Option<String>,
    pub settings: Option<SettingsDraft>,
    pub scan: Option<ScanDialog>,
    pub pair: Option<PairDialog>,
    pub otg: Option<OtgDialog>,
    pub diag: Option<DiagDialog>,
    pub donate: bool,
    pub apps: Option<AppsDialog>,
    pub files: Option<FilesDialog>,
    pub task_results: Option<Arc<BatchTask>>,
}

impl DialogBag {
    pub fn close_topmost_on_esc(&mut self) -> bool {
        if self.confirm.take().is_some() { return true; }
        if self.prompt.take().is_some() { return true; }
        if self.text.take().is_some() { return true; }
        if self.url.take().is_some() { return true; }
        if self.shell.take().is_some() { return true; }
        if self.brightness.take().is_some() { return true; }
        if self.push.take().is_some() { return true; }
        if self.group.take().is_some() { return true; }
        if self.info_id.take().is_some() { return true; }
        if self.settings.take().is_some() { return true; }
        if self.scan.take().is_some() { return true; }
        if self.pair.take().is_some() { return true; }
        if self.otg.take().is_some() { return true; }
        if self.diag.take().is_some() { return true; }
        if self.donate { self.donate = false; return true; }
        if self.task_results.take().is_some() { return true; }
        if self.apps.take().is_some() { return true; }
        if self.files.take().is_some() { return true; }
        false
    }

    pub fn any_modal_open(&self) -> bool {
        self.confirm.is_some()
            || self.prompt.is_some()
            || self.text.is_some()
            || self.url.is_some()
            || self.shell.is_some()
            || self.brightness.is_some()
            || self.push.is_some()
            || self.group.is_some()
            || self.info_id.is_some()
            || self.settings.is_some()
            || self.scan.is_some()
            || self.pair.is_some()
            || self.otg.is_some()
            || self.diag.is_some()
            || self.donate
    }

    pub fn any_open(&self) -> bool {
        self.any_modal_open()
            || self.apps.is_some()
            || self.files.is_some()
            || self.task_results.is_some()
    }
}

pub fn note_box(ui: &mut Ui, pal: &Palette, text: &str) {
    egui::Frame::NONE
        .fill(pal.bg3)
        .corner_radius(CornerRadius::same(7))
        .inner_margin(egui::Margin::symmetric(10, 8))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.label(RichText::new(text).size(12.0).color(pal.muted));
        });
}

pub fn field_label(ui: &mut Ui, pal: &Palette, text: &str) {
    ui.label(RichText::new(text).size(12.0).color(pal.muted));
}

pub enum PopupMenuKind {
    Tile { dev_id: String, show_adb_sub: bool },
    More,
    ActionConn,
    WifiHistory,
}

pub struct ActivePopupMenu {
    pub pos: Pos2,
    pub kind: PopupMenuKind,
}

pub fn menu_row(ui: &mut Ui, pal: &Palette, ic: &str, label: &str, danger: bool) -> bool {
    let fg = if danger { pal.bad } else { pal.text };
    let text = format!("{}   {}", icon(ic), label);
    let btn = egui::Button::new(RichText::new(text).size(12.5).color(fg))
        .fill(Color32::TRANSPARENT)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(6))
        .min_size(Vec2::new(240.0, 28.0));
    ui.add(btn).clicked()
}

pub fn import_and_reload_data(
    from_dir: &PathBuf,
    mgr: &Arc<DeviceManager>,
) -> Result<(), String> {
    let cur = std::fs::canonicalize(&store().data_dir).unwrap_or_else(|_| store().data_dir.clone());
    let src = std::fs::canonicalize(from_dir).unwrap_or_else(|_| from_dir.clone());
    if cur.to_string_lossy().eq_ignore_ascii_case(&src.to_string_lossy()) {
        return Err(tr!("Đây chính là thư mục dữ liệu đang dùng"));
    }
    store().suspend_saving();
    import_previous_data(from_dir, None)?;
    store().load();
    crate::i18n::init(Some(&store().ui.read().lang.clone()));
    // Nạp lại danh sách máy với số thứ tự/tên vừa nhập mà không cần tắt app!
    let single = mgr.single_addr.read().clone();
    mgr.set_single_mode(single);
    let _ = fmt_size;
    let _ = win32::base_dir;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeMap;

    #[test]
    fn picker_meta_resolves_cloned_otg_lan_wifi_and_usb_accurately() {
        let mut devs = BTreeMap::new();
        devs.insert(
            "CLONESN#aaaa1111bbbb".to_string(),
            DeviceMeta {
                num: 11,
                label: "Clone A".to_string(),
                android_id: Some("aaaa1111bbbb2222".to_string()),
                wifi: Some("192.168.0.51:5555".to_string()),
                lan_ready: true,
                ..Default::default()
            },
        );
        devs.insert(
            "CLONESN#cccc3333dddd".to_string(),
            DeviceMeta {
                num: 12,
                label: "Clone B".to_string(),
                android_id: Some("cccc3333dddd4444".to_string()),
                wifi: Some("192.168.0.52:5555".to_string()),
                lan_ready: true,
                ..Default::default()
            },
        );
        devs.insert(
            "1a614b0304027ece".to_string(),
            DeviceMeta {
                num: 106,
                label: "Note 9 OTG".to_string(),
                serial_no: Some("1a614b0304027ece".to_string()),
                android_id: Some("d09d36d38d07d1cb".to_string()),
                wifi: Some("192.168.0.88:5555".to_string()),
                lan_ready: true,
                ..Default::default()
            },
        );

        // 1) Ngay khi chưa chạy xong adb shell (info = None), máy WiFi/LAN đã lưu IP vẫn hiện đúng số #106 tức thì
        let m_fast = ModePickerState::resolve_picker_meta(&devs, "192.168.0.88:5555", None).unwrap();
        assert_eq!(m_fast.num, 106);

        // 2) Hai máy ROM nhân bản cùng USB serial `CLONESN` trên Box OTG/LAN với IP DHCP mới vẫn nhận đúng #11 và #12
        let info_b = PickerProbeInfo {
            model: "SM-G965F".to_string(),
            serial_no: "CLONESN".to_string(),
            android_id: "cccc3333dddd4444".to_string(),
            usb_sn: "CLONESN".to_string(),
        };
        let m_b = ModePickerState::resolve_picker_meta(&devs, "192.168.0.199:5555", Some(&info_b)).unwrap();
        assert_eq!(m_b.num, 12);
        assert_eq!(m_b.label, "Clone B");

        // 3) Máy không root (usb_sn rỗng) đổi IP DHCP trên WiFi vẫn khớp đúng #106 nhờ serial_no + android_id
        let info_nonroot = PickerProbeInfo {
            model: "SM-N960F".to_string(),
            serial_no: "1a614b0304027ece".to_string(),
            android_id: "d09d36d38d07d1cb".to_string(),
            usb_sn: String::new(),
        };
        let m_nr = ModePickerState::resolve_picker_meta(&devs, "192.168.0.210:5555", Some(&info_nonroot)).unwrap();
        assert_eq!(m_nr.num, 106);
    }
}
