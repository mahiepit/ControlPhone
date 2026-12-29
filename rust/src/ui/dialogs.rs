use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use egui::{Color32, CornerRadius, Pos2, RichText, ScrollArea, Stroke, Ui, Vec2};
use parking_lot::Mutex;

use crate::actions::{self, BatchTask, FileItem};
use crate::adb::{self, AdbDevice};
use crate::manager::DeviceManager;
use crate::store::{find_previous_data, import_previous_data, store, ImportCandidate, Settings};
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

// ==================== MODE PICKER SCREEN (Chế độ mở app) ====================

pub struct ModePickerState {
    pub show_list: bool,
    pub can_cancel: bool,
    pub cancelled: bool,
    pub search: String,
    search_focused: bool,
    pub devices: Arc<Mutex<Vec<AdbDevice>>>,
    pub models: Arc<Mutex<HashMap<String, String>>>,
    pub usb_serials: Arc<Mutex<HashMap<String, String>>>,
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
            search_focused: false,
            devices: Arc::new(Mutex::new(Vec::new())),
            models: Arc::new(Mutex::new(HashMap::new())),
            usb_serials: Arc::new(Mutex::new(HashMap::new())),
            stop: Arc::new(AtomicBool::new(false)),
            tracking_started: false,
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
        let models = self.models.clone();
        let usb_sns = self.usb_serials.clone();
        let stop = self.stop.clone();

        tokio::spawn(async move {
            let _ = adb::start_server().await;
            let ctx2 = ctx.clone();
            adb::track_devices(
                move |list| {
                    *devs.lock() = list.clone();
                    for d in list.into_iter().filter(|x| x.state == "device") {
                        let already = models.lock().contains_key(&d.addr);
                        if !already {
                            models.lock().insert(d.addr.clone(), String::new());
                            let addr = d.addr.clone();
                            let net = adb::is_wifi_serial(&addr);
                            let m_map = models.clone();
                            let u_map = usb_sns.clone();
                            let c3 = ctx2.clone();
                            tokio::spawn(async move {
                                let cmd = if net {
                                    "getprop ro.product.model; echo \"USBSN=$(su -c 'cat /config/usb_gadget/*/strings/0x409/serialnumber /sys/class/android_usb/android0/iSerial' 2>/dev/null | head -n1)\""
                                } else {
                                    "getprop ro.product.model"
                                };
                                if let Ok(o) = adb::shell(&addr, cmd, 10_000).await {
                                    let lines: Vec<&str> = o.lines().map(|s| s.trim()).collect();
                                    let mdl = lines
                                        .iter()
                                        .copied()
                                        .find(|s| !s.starts_with("USBSN="))
                                        .unwrap_or("")
                                        .to_string();
                                    let sn = lines
                                        .iter()
                                        .find_map(|s| s.strip_prefix("USBSN="))
                                        .unwrap_or("")
                                        .to_string();
                                    m_map.lock().insert(addr.clone(), mdl);
                                    if sn.len() >= 6 {
                                        u_map.lock().insert(addr, sn);
                                    }
                                    c3.request_repaint();
                                }
                            });
                        }
                    }
                    ctx2.request_repaint();
                },
                |_| {},
                stop,
            )
            .await;
        });
    }

    pub fn stop_tracking(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// Trả về `Some(None)` = chọn Điều khiển tất cả; `Some(Some(addr))` = chọn 1 máy `addr`.
    pub fn render(&mut self, ui: &mut Ui, pal: &Palette) -> Option<Option<String>> {
        let mut chosen: Option<Option<String>> = None;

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
                    });
                });
                ui.add_space(10.0);
                let te = ui.add(
                    egui::TextEdit::singleline(&mut self.search)
                        .hint_text(tr!("Tìm số, tên, model, serial…"))
                        .desired_width(f32::INFINITY),
                );
                if !self.search_focused {
                    te.request_focus();
                    self.search_focused = true;
                }
                ui.add_space(10.0);

                let devs = self.devices.lock().clone();
                let models = self.models.lock().clone();
                let usb_sns = self.usb_serials.lock().clone();
                let last = store().ui.read().last_single.clone();
                let q = self.search.trim().to_ascii_lowercase();

                let st = store().state.read();
                let mut rows = Vec::new();
                for d in &devs {
                    let meta = if !adb::is_wifi_serial(&d.addr) {
                        let s = adb::split_addr(&d.addr).0;
                        st.devices.get(s).or_else(|| {
                            let p = format!("{s}#");
                            st.devices.iter().find(|(k, _)| k.starts_with(&p)).map(|(_, v)| v)
                        })
                    } else if let Some(sn) = usb_sns.get(&d.addr) {
                        st.devices.get(sn).or_else(|| {
                            let p = format!("{sn}#");
                            st.devices.iter().find(|(k, _)| k.starts_with(&p)).map(|(_, v)| v)
                        })
                    } else {
                        let hits: Vec<_> = st
                            .devices
                            .values()
                            .filter(|m| m.wifi.as_deref() == Some(d.addr.as_str()))
                            .take(2)
                            .collect();
                        if hits.len() == 1 { Some(hits[0]) } else { None }
                    };
                    let num = meta.map(|m| m.num).unwrap_or(0);
                    let lbl = meta.map(|m| m.label.clone()).unwrap_or_default();
                    let mdl = models.get(&d.addr).cloned().unwrap_or_default();
                    let sn_str = usb_sns.get(&d.addr).cloned().unwrap_or_default();
                    let hay = format!(
                        "{} {lbl} {mdl} {} {sn_str}",
                        if num > 0 { format!("#{num} h{num}") } else { String::new() },
                        d.addr
                    )
                    .to_ascii_lowercase();
                    if q.is_empty() || hay.contains(&q) {
                        rows.push((d.clone(), num, lbl, mdl, sn_str, d.addr == last));
                    }
                }
                drop(st);

                rows.sort_by(|a, b| {
                    b.5.cmp(&a.5)
                        .then_with(|| {
                            let na = if a.1 > 0 { a.1 } else { i32::MAX };
                            let nb = if b.1 > 0 { b.1 } else { i32::MAX };
                            na.cmp(&nb)
                        })
                        .then_with(|| a.0.addr.cmp(&b.0.addr))
                });

                if devs.is_empty() || rows.is_empty() {
                    ui.add_space(28.0);
                    ui.vertical_centered(|ui| {
                        ui.label(
                            RichText::new(if devs.is_empty() {
                                tr!("Đang tìm điện thoại… (cắm USB và bật Gỡ lỗi USB)")
                            } else {
                                tr!("Không có máy nào khớp.")
                            })
                            .color(pal.muted),
                        );
                    });
                } else {
                    ScrollArea::vertical().id_salt("mode_phone_list").show(ui, |ui| {
                        for (d, num, lbl, mdl, sn, is_last) in rows {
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
                                        ui.allocate_ui(Vec2::new(62.0, 32.0), |ui| {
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
                                                    if adb::is_wifi_serial(&d.addr) {
                                                        "WiFi"
                                                    } else {
                                                        "USB"
                                                    }
                                                } else {
                                                    &d.state
                                                };
                                                ui.label(
                                                    RichText::new(st_lbl)
                                                        .size(11.5)
                                                        .color(if ready { pal.ok } else { pal.warn }),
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
