use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{
    Align, Color32, Context, CornerRadius, Frame, Id, Key, Layout, Margin, Order, Pos2, Rect,
    RichText, ScrollArea, Stroke, TextEdit, Vec2,
};
use parking_lot::Mutex;

use crate::actions::{self, Actions, BatchParams, BatchTask};
use crate::adb::{self, OtherServer};
use crate::ffmpeg;
use crate::helpers::ApkBundle;
use crate::i18n::{self, LANGS};
use crate::manager::{DeviceManager, PhoneDevice};
use crate::scrcpy::{msg, now_ms};
use crate::store::{find_previous_data, store, ImportCandidate};
use crate::tr;
use crate::ui::dialogs::*;
use crate::ui::grid::*;
use crate::ui::viewer::*;
use crate::ui::{fmt_size, icon, icon_btn, setup_fonts, styled_btn, BtnKind, Palette};
use crate::win32;

pub enum StartupMode {
    Ask,
    Pick,
    All,
    Single(String),
}

struct ToastItem {
    msg: String,
    kind: String, // "" | "ok" | "err"
    expires_at: Instant,
}

pub struct ControlPhoneApp {
    pub manager: Arc<DeviceManager>,
    pub actions: Arc<Actions>,
    mode_picker: Option<ModePickerState>,
    offer_import: Option<ImportCandidate>,

    shown_ids: Vec<String>,
    selected: HashSet<String>,
    last_clicked_id: Option<String>,
    last_plain_click: Option<(String, HashSet<String>, Instant)>,
    filter: String,
    search: String,
    sort: String,
    sync_off: bool,
    hide_offline: bool,
    sidebar_open: bool,
    tile_w: f32,
    pending_auto_fit: bool,
    theme: String,
    palette: Palette,
    titlebar_synced_dark: Option<bool>,

    conn_addr: String,
    viewer_id: Option<String>,
    viewer_tex: Option<(String, TileTexture)>,
    last_viewer_rect: Option<Rect>,
    textures: HashMap<String, TileTexture>,
    scratch_rgba: Vec<u8>,
    rr_cursor: usize,

    touch_state: Option<TouchDragState>,
    marquee_state: Option<MarqueeDragState>,
    hover_dev_id: Option<String>,
    hover_since: Option<Instant>,
    boosted_id: Option<String>,
    hovered_viewer: bool,

    // Gõ chữ / tiếng Việt Unikey trực tiếp vào máy (gom 25 ms)
    text_buf: String,
    text_targets: Vec<Arc<PhoneDevice>>,
    text_due: Option<Instant>,
    captured_phone_events: Vec<egui::Event>,
    suppress_keyup: HashSet<Key>,

    popup_menu: Option<ActivePopupMenu>,
    dialogs: DialogBag,

    toasts: Arc<Mutex<Vec<ToastItem>>>,
    pending_clip_from_phone: Arc<Mutex<Option<String>>>,
    auto_open_task: Arc<Mutex<Option<Arc<BatchTask>>>>,
    other_adb: Arc<Mutex<Vec<OtherServer>>>,
    shot_busy: Arc<AtomicBool>,

    clock_epoch: Instant,
    last_bw_check: Instant,
    last_bw_bytes: u64,
    bw_text: String,
    last_watch_tick: Instant,
    last_other_adb_check: Instant,
    side_foot: String,

    // Thoát gọn
    closing_started: bool,
    ready_to_close: Arc<AtomicBool>,

    // Tự kiểm tra giao diện (CP_SELFTEST=<thư mục>)
    selftest_dir: Option<PathBuf>,
    selftest_step: usize,
    selftest_armed: bool,
    selftest_next_at: Instant,
    selftest_pending_name: Option<String>,
    selftest_logs: Vec<String>,
}

impl ControlPhoneApp {
    pub fn new(cc: &eframe::CreationContext<'_>, startup: StartupMode) -> Self {
        setup_fonts(&cc.egui_ctx);
        cc.egui_ctx.options_mut(|o| {
            o.zoom_with_keyboard = false;
        });

        let ui_prefs = store().ui.read().clone();
        let theme = if ui_prefs.theme == "light" {
            "light".to_string()
        } else {
            "dark".to_string()
        };
        let palette = Palette::from_theme(&theme);
        palette.apply_to_ctx(&cc.egui_ctx);

        let selftest_dir = std::env::var("CP_SELFTEST")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from);

        let (single_init, mode_picker) = if selftest_dir.is_some() {
            (None, None)
        } else {
            match startup {
                StartupMode::Ask => (None, Some(ModePickerState::new(false, false))),
                StartupMode::Pick => (None, Some(ModePickerState::new(true, false))),
                StartupMode::All => (None, None),
                StartupMode::Single(a) => (Some(a), None),
            }
        };

        let manager = DeviceManager::new(single_init);
        let actions = Actions::new(manager.clone());

        let toasts: Arc<Mutex<Vec<ToastItem>>> = Arc::new(Mutex::new(Vec::new()));
        let pending_clip = Arc::new(Mutex::new(None));
        let auto_open_task = Arc::new(Mutex::new(None));

        {
            let toasts_cb = toasts.clone();
            let ctx1 = cc.egui_ctx.clone();
            let clip_cb = pending_clip.clone();
            let ctx2 = cc.egui_ctx.clone();
            let ctx3 = cc.egui_ctx.clone();
            manager.set_callbacks(
                Arc::new(move |msg, is_err| {
                    Self::push_toast_vec(
                        &toasts_cb,
                        msg,
                        if is_err { "err" } else { "" },
                        if is_err { 5000 } else { 3200 },
                    );
                    ctx1.request_repaint();
                }),
                Arc::new(move |txt| {
                    *clip_cb.lock() = Some(txt);
                    ctx2.request_repaint();
                }),
                Arc::new(move || {
                    ctx3.request_repaint();
                }),
            );
        }

        {
            let auto_open = auto_open_task.clone();
            let ctx_t = cc.egui_ctx.clone();
            actions.set_on_task_update(Arc::new(move |task| {
                let mut st = task.inner.write();
                if st.finished && task.open_results && !st.opened_once {
                    st.opened_once = true;
                    *auto_open.lock() = Some(task.clone());
                }
                drop(st);
                ctx_t.request_repaint();
            }));
        }

        let no_adb = std::env::var("CP_NO_ADB").map(|v| v == "1").unwrap_or(false);
        if no_adb {
            manager.stopping.store(true, Ordering::Relaxed);
        } else if mode_picker.is_none() {
            manager.start();
        }

        let ff_ver = ffmpeg::version_string()
            .map(|v| format!(" · FFmpeg {v}"))
            .unwrap_or_default();
        let side_foot = format!(
            "ControlPhone v3.0.4 (Rust · Direct3D 12)\nADB: {}\nscrcpy-server 5.0{ff_ver}",
            adb::adb_path().display()
        );

        if let Some(err) = store().load_error.read().clone() {
            Self::push_toast_vec(
                &toasts,
                tr!("Không đọc được data/config.json ({0}) — tệp gốc được giữ nguyên, thay đổi trong phiên này sẽ không được lưu.", err),
                "err",
                15_000,
            );
        }

        let offer_import = if selftest_dir.is_none()
            && std::env::var_os("CP_DATA_DIR").is_none()
            && !store().config_path.exists()
        {
            find_previous_data(None, None, true).into_iter().next()
        } else {
            None
        };

        let mut selected = HashSet::new();
        for id in &ui_prefs.selected {
            selected.insert(id.clone());
        }

        Self {
            manager,
            actions,
            mode_picker,
            offer_import,
            shown_ids: Vec::new(),
            selected,
            last_clicked_id: None,
            last_plain_click: None,
            filter: ui_prefs.filter,
            search: String::new(),
            sort: ui_prefs.sort,
            sync_off: ui_prefs.sync_off,
            hide_offline: ui_prefs.hide_offline,
            sidebar_open: ui_prefs.sidebar,
            tile_w: ui_prefs.tile_w.clamp(110.0, 520.0),
            pending_auto_fit: false,
            theme,
            palette,
            titlebar_synced_dark: None,
            conn_addr: String::new(),
            viewer_id: None,
            viewer_tex: None,
            last_viewer_rect: None,
            textures: HashMap::new(),
            scratch_rgba: Vec::new(),
            rr_cursor: 0,
            touch_state: None,
            marquee_state: None,
            hover_dev_id: None,
            hover_since: None,
            boosted_id: None,
            hovered_viewer: false,
            text_buf: String::new(),
            text_targets: Vec::new(),
            text_due: None,
            captured_phone_events: Vec::new(),
            suppress_keyup: HashSet::new(),
            popup_menu: None,
            dialogs: DialogBag::default(),
            toasts,
            pending_clip_from_phone: pending_clip,
            auto_open_task,
            other_adb: Arc::new(Mutex::new(Vec::new())),
            shot_busy: Arc::new(AtomicBool::new(false)),
            clock_epoch: Instant::now(),
            last_bw_check: Instant::now(),
            last_bw_bytes: 0,
            bw_text: "0 kbps".to_string(),
            last_watch_tick: Instant::now(),
            last_other_adb_check: Instant::now() - Duration::from_secs(14),
            side_foot,
            closing_started: false,
            ready_to_close: Arc::new(AtomicBool::new(false)),
            selftest_dir,
            selftest_step: 0,
            selftest_armed: false,
            selftest_next_at: Instant::now() + Duration::from_millis(500),
            selftest_pending_name: None,
            selftest_logs: Vec::new(),
        }
    }

    fn push_toast_vec(list: &Arc<Mutex<Vec<ToastItem>>>, msg: String, kind: &str, ms: u64) {
        let mut g = list.lock();
        g.push(ToastItem {
            msg,
            kind: kind.to_string(),
            expires_at: Instant::now() + Duration::from_millis(ms),
        });
        while g.len() > 5 {
            g.remove(0);
        }
    }

    fn toast(&self, msg: impl Into<String>, kind: &str) {
        let ms = if kind == "err" { 5000 } else { 3200 };
        Self::push_toast_vec(&self.toasts, msg.into(), kind, ms);
    }

    fn sync_active(&self) -> bool {
        !self.sync_off && self.selected.len() > 1
    }

    fn match_filter(&self, d: &PhoneDevice) -> bool {
        if d.solo_hidden() {
            return false;
        }
        if self.hide_offline && d.inner.read().status == "offline" {
            return false;
        }
        let f = self.filter.as_str();
        if f == "sel" && !self.selected.contains(&d.id) {
            return false;
        }
        if f == "usb" && d.transport().as_deref() != Some("usb") {
            return false;
        }
        if f == "wifi" && d.transport().as_deref() != Some("wifi") {
            return false;
        }
        if f == "bad" && d.is_online() {
            return false;
        }
        if f == "paused" && !store().paused_of(&d.id) {
            return false;
        }
        if let Some(grp) = f.strip_prefix("group:") {
            if !store().in_group(&d.id, grp) {
                return false;
            }
        }
        let q_trim = self.search.trim();
        if !q_trim.is_empty() {
            let q = q_trim.to_ascii_lowercase();
            let di = d.inner.read();
            let num = store().num_of(&d.id).unwrap_or(0);
            let lbl = store().label_str_of(&d.id).to_ascii_lowercase();
            let num_s = num.to_string();
            let matched = d.id.to_ascii_lowercase().contains(&q)
                || lbl.contains(&q)
                || (num > 0
                    && (num_s.contains(&q)
                        || format!("#{num}").contains(&q)
                        || format!("h{num}").contains(&q)))
                || di.model.to_ascii_lowercase().contains(&q)
                || di.ip.to_ascii_lowercase().contains(&q)
                || di
                    .transports
                    .keys()
                    .any(|k| k.to_ascii_lowercase().contains(&q));
            if !matched {
                return false;
            }
        }
        true
    }

    fn refresh_shown_devices(&mut self) -> Vec<Arc<PhoneDevice>> {
        self.selected.retain(|id| {
            self.manager
                .get(id)
                .map(|d| !d.solo_hidden())
                .unwrap_or(true)
        });
        let all = self.manager.devices();
        let mut filtered: Vec<Arc<PhoneDevice>> = all
            .into_iter()
            .filter(|d| self.match_filter(d))
            .collect();

        let sort_mode = self.sort.clone();
        filtered.sort_by(|a, b| {
            a.pending
                .cmp(&b.pending)
                .then_with(|| match sort_mode.as_str() {
                    "name" => a
                        .display_name()
                        .to_ascii_lowercase()
                        .cmp(&b.display_name().to_ascii_lowercase()),
                    "status" => {
                        let rank = |d: &PhoneDevice| match d.inner.read().status.as_str() {
                            "online" => 0,
                            "connecting" => 1,
                            _ => 2,
                        };
                        rank(a).cmp(&rank(b))
                    }
                    "battery" => {
                        let ba = a.inner.read().battery.unwrap_or(999);
                        let bb = b.inner.read().battery.unwrap_or(999);
                        ba.cmp(&bb)
                    }
                    _ => std::cmp::Ordering::Equal,
                })
                .then_with(|| a.num().cmp(&b.num()))
                .then_with(|| a.id.cmp(&b.id))
        });

        let target_ids: Vec<String> = filtered.iter().map(|d| d.id.clone()).collect();
        sync_grid_order(&mut self.shown_ids, &target_ids);

        self.shown_ids
            .iter()
            .filter_map(|id| self.manager.get(id))
            .collect()
    }

    fn sel_ids(&self, quiet: bool) -> Vec<String> {
        let ids: Vec<String> = self
            .selected
            .iter()
            .filter(|id| {
                self.manager
                    .get(id)
                    .map(|d| !d.pending && d.inner.read().status != "offline")
                    .unwrap_or(false)
            })
            .cloned()
            .collect();
        if ids.is_empty() && !quiet {
            let any_known = self.selected.iter().any(|id| self.manager.get(id).is_some());
            self.toast(
                if any_known {
                    tr!("Máy đang mất kết nối")
                } else {
                    tr!("Hãy chọn ít nhất 1 máy (click vào ô, kéo khung, hoặc Ctrl+A)")
                },
                "err",
            );
        }
        ids
    }

    fn sel_online(&self) -> Vec<Arc<PhoneDevice>> {
        self.sel_ids(false)
            .into_iter()
            .filter_map(|id| self.manager.get(&id))
            .filter(|d| d.is_online())
            .collect()
    }

    fn menu_targets(&self, d: &Arc<PhoneDevice>) -> Vec<String> {
        targets_for(d, &self.manager, &self.selected, self.sync_active())
            .into_iter()
            .map(|x| x.id.clone())
            .collect()
    }

    fn conn_targets(&self, d: &PhoneDevice) -> Vec<String> {
        if self.selected.len() > 1 && self.selected.contains(&d.id) {
            self.sel_ids(true)
        } else {
            vec![d.id.clone()]
        }
    }

    fn open_viewer(&mut self, id: &str) {
        let Some(d) = self.manager.get(id) else { return };
        if d.pending {
            return;
        }
        if self.viewer_id.as_deref() == Some(id) {
            return;
        }
        if let Some(bid) = self.boosted_id.take() {
            if let Some(bd) = self.manager.get(&bid) {
                self.manager.clear_boost(&bd);
            }
        }
        if let Some(old_id) = self.viewer_id.take() {
            if let Some(old_d) = self.manager.get(&old_id) {
                self.manager.release_hq(&old_d);
            }
        }
        self.viewer_id = Some(id.to_string());
        self.viewer_tex = None;
        if let Some(hqf) = d.hq_frames() {
            hqf.mark_dirty();
        }
        self.manager.acquire_hq(&d);
        if store().state.read().settings.focus_viewer {
            for other in self.manager.devices() {
                self.manager.set_visible(&other, false);
            }
        }
    }

    fn close_viewer(&mut self) {
        if let Some(old_id) = self.viewer_id.take() {
            if let Some(old_d) = self.manager.get(&old_id) {
                self.manager.release_hq(&old_d);
            }
        }
        self.viewer_tex = None;
    }

    fn step_viewer(&mut self, dir: i32) {
        let ids: Vec<String> = self
            .shown_ids
            .iter()
            .filter(|id| self.manager.get(id).map(|d| !d.pending).unwrap_or(false))
            .cloned()
            .collect();
        if ids.is_empty() {
            return;
        }
        let cur = self
            .viewer_id
            .as_ref()
            .and_then(|v| ids.iter().position(|x| x == v))
            .map(|i| i as i32)
            .unwrap_or(-1);
        let n = ids.len() as i32;
        let next = (((cur + dir) % n) + n) % n;
        let target = ids[next as usize].clone();
        self.open_viewer(&target);
    }

    fn fit_tiles(&mut self, grid_rect: Rect) {
        let n = self.shown_ids.len().max(1);
        let w_avail = (grid_rect.width() - 24.0).max(120.0);
        let h_avail = (grid_rect.height() - 12.0).max(160.0);
        let mut ratio_sum = 0.0f32;
        let mut ratio_cnt = 0usize;
        for id in &self.shown_ids {
            if let Some(tex) = self.textures.get(id) {
                if tex.w > 0 && tex.h > 0 {
                    ratio_sum += (tex.h as f32 / tex.w as f32).clamp(0.5, 2.6);
                    ratio_cnt += 1;
                    continue;
                }
            }
            if let Some(d) = self.manager.get(id) {
                let vw = d.video_w.load(Ordering::Relaxed);
                let vh = d.video_h.load(Ordering::Relaxed);
                if vw > 0 && vh > 0 {
                    ratio_sum += (vh as f32 / vw as f32).clamp(0.5, 2.6);
                    ratio_cnt += 1;
                }
            }
        }
        let ratio = if ratio_cnt > 0 {
            (ratio_sum / ratio_cnt as f32).clamp(0.5, 2.6)
        } else {
            2.055f32
        };
        let mut best = 110.0f32;
        for cols in 1..=n {
            let rows = (n + cols - 1) / cols;
            let by_w = w_avail / (cols as f32) - 10.0;
            let by_h = (h_avail / (rows as f32) - 36.0) / ratio + 4.0;
            best = best.max(by_w.min(by_h));
        }
        self.set_tile_w((best.floor() - 1.0).clamp(110.0, 520.0));
    }

    fn set_tile_w(&mut self, w: f32) {
        let clamped = w.round().clamp(110.0, 520.0);
        if (self.tile_w - clamped).abs() > 0.2 {
            self.tile_w = clamped;
            store().ui.write().tile_w = clamped;
            store().save_ui();
        }
    }

    fn set_solo(&mut self, ids: Option<Vec<String>>) {
        if let Some(list) = ids.filter(|x| !x.is_empty()) {
            if store().state.read().solo.is_none() {
                store().ui.write().tile_w_before_solo = self.tile_w;
                store().save_ui();
            }
            let cnt = list.len();
            self.manager.set_solo(Some(list));
            self.pending_auto_fit = true;
            self.toast(
                tr!("Chỉ hiển thị {0} máy — các máy khác đã ẩn và tạm dừng xem", cnt),
                "ok",
            );
        } else {
            self.pending_auto_fit = false;
            self.manager.set_solo(None);
            self.toast(tr!("Đã hiển thị lại tất cả máy"), "ok");
            let prev = store().ui.read().tile_w_before_solo;
            if prev >= 110.0 {
                self.set_tile_w(prev);
            }
        }
    }

    fn run_batch(
        &self,
        op: &str,
        ids: &[String],
        params: BatchParams,
        title: String,
        open_results: bool,
    ) -> Option<Arc<BatchTask>> {
        if ids.is_empty() {
            return None;
        }
        let task = self.actions.run_batch(op, ids, params, title, open_results);
        match &task {
            None => self.toast(tr!("Máy đang mất kết nối"), "err"),
            Some(t) if t.total < ids.len() => {
                self.toast(
                    tr!("{0} máy đang mất kết nối: không nhận được lệnh này", ids.len() - t.total),
                    "err",
                );
            }
            _ => {}
        }
        task
    }

    fn pick_and_install_apks(&self, target_ids: Option<Vec<String>>) {
        let ids = target_ids.unwrap_or_else(|| self.sel_ids(false));
        if ids.is_empty() {
            return;
        }
        let title_suffix = if ids.len() == 1 {
            self.manager
                .get(&ids[0])
                .map(|d| format!(" — {}", self.manager.label_of(&d)))
                .unwrap_or_default()
        } else {
            tr!(" ({0} máy)", ids.len())
        };
        if let Some(files) = rfd::FileDialog::new()
            .set_title(format!("{}{title_suffix}", tr!("Cài APK")))
            .add_filter("APK (*.apk;*.apks;*.xapk;*.apkm)", &["apk", "apks", "xapk", "apkm"])
            .pick_files()
        {
            self.install_apk_files(files, ids);
        }
    }

    fn install_apk_files(&self, files: Vec<PathBuf>, ids: Vec<String>) {
        if ids.is_empty() || files.is_empty() {
            return;
        }
        let any_online = ids.iter().any(|id| {
            self.manager
                .get(id)
                .map(|d| !d.pending && d.active_addr().is_some())
                .unwrap_or(false)
        });
        if !any_online {
            self.toast(tr!("Máy đang mất kết nối"), "err");
            return;
        }
        let suffix = if ids.len() > 1 {
            tr!(" ({0} máy)", ids.len())
        } else {
            String::new()
        };
        for f in files {
            let fname = f
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("app.apk")
                .to_string();
            let title = format!("{}{suffix}", tr!("Cài {0}", fname));
            if ApkBundle::is_bundle(&f) {
                let actions = self.actions.clone();
                let mgr = self.manager.clone();
                let ids2 = ids.clone();
                tokio::spawn(async move {
                    let f_cl = f.clone();
                    match tokio::task::spawn_blocking(move || ApkBundle::extract(&f_cl)).await {
                        Ok(Ok(bundle)) => {
                            let mut p = BatchParams::default();
                            p.bundle = Some(bundle);
                            actions.run_batch("install", &ids2, p, title, false);
                        }
                        Ok(Err(e)) => mgr.toast(format!("{fname}: {}", tr!(&e)), true),
                        Err(e) => mgr.toast(format!("{fname}: {e}"), true),
                    }
                });
            } else {
                let mut p = BatchParams::default();
                p.str_map
                    .insert("file".to_string(), f.to_string_lossy().into_owned());
                self.run_batch("install", &ids, p, title, false);
            }
        }
    }

    fn paste_to_phones(&mut self, targets: &[Arc<PhoneDevice>], text: &str, enter: bool) {
        if text.is_empty() {
            self.toast(
                tr!("Clipboard máy tính đang trống (chỉ dán được văn bản)"),
                "err",
            );
            return;
        }
        self.flush_text_buf();
        let mut sent = 0usize;
        for d in targets {
            if let Some(s) = d.control_session() {
                s.type_text(text, true);
                sent += 1;
                if enter {
                    let s2 = s.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(150)).await;
                        s2.key_press(crate::scrcpy::key::ENTER, 0);
                    });
                }
            }
        }
        let preview: String = if text.chars().count() > 40 {
            format!("{}…", text.chars().take(40).collect::<String>())
        } else {
            text.to_string()
        };
        self.toast(tr!("Đã dán vào {0} máy: \"{1}\"", sent, preview), "ok");
    }

    fn flush_text_buf(&mut self) -> bool {
        self.text_due = None;
        let mut used_paste = false;
        if !self.text_buf.is_empty() && !self.text_targets.is_empty() {
            for d in &self.text_targets {
                if let Some(s) = d.control_session() {
                    if s.type_text(&self.text_buf, false) {
                        used_paste = true;
                    }
                }
            }
        }
        self.text_buf.clear();
        self.text_targets.clear();
        used_paste
    }

    fn keyboard_target(&self) -> Option<Arc<PhoneDevice>> {
        if let Some(vid) = &self.viewer_id {
            if self.hovered_viewer || self.manager.single_addr.read().is_some() || store().state.read().settings.focus_viewer {
                return self.manager.get(vid);
            }
        }
        self.hover_dev_id
            .as_deref()
            .and_then(|id| self.manager.get(id))
    }

    fn is_routing_keys_to_phone(&self, ctx: &Context) -> bool {
        self.mode_picker.is_none()
            && self.offer_import.is_none()
            && self.popup_menu.is_none()
            && !self.dialogs.any_open()
            && ctx.memory(|m| m.focused().is_none())
            && self
                .keyboard_target()
                .map(|d| d.is_online())
                .unwrap_or(false)
    }

    fn push_phone_text(&mut self, ctx: &Context, kd: &Arc<PhoneDevice>, raw_txt: &str) {
        let clean: String = raw_txt.chars().filter(|c| !c.is_control()).collect();
        if clean.is_empty() {
            return;
        }
        let targets = targets_for(kd, &self.manager, &self.selected, self.sync_active());
        let same = self.text_targets.len() == targets.len()
            && self
                .text_targets
                .iter()
                .zip(targets.iter())
                .all(|(a, b)| a.id == b.id);
        if !self.text_targets.is_empty() && !same {
            self.flush_text_buf();
        }
        self.text_targets = targets;
        self.text_buf.push_str(&clean);
        self.text_due = Some(Instant::now() + Duration::from_millis(25));
        ctx.request_repaint_after(Duration::from_millis(26));
    }

    fn handle_global_keyboard(&mut self, ctx: &Context) {
        if let Some(due) = self.text_due {
            if Instant::now() >= due {
                self.flush_text_buf();
            } else {
                ctx.request_repaint_after(Duration::from_millis(15));
            }
        }

        if self.mode_picker.is_some() {
            self.captured_phone_events.clear();
            self.suppress_keyup.clear();
            return;
        }

        let mut events = std::mem::take(&mut self.captured_phone_events);
        let ui_events = ctx.input(|i| i.events.clone());
        events.extend(ui_events);

        let single_mode = self.manager.single_addr.read().is_some();

        // 1) Xử lý phím Escape ưu tiên trước wants_keyboard_input() để luôn đóng được menu / hộp thoại đang mở!
        let has_esc = events.iter().any(|ev| {
            matches!(
                ev,
                egui::Event::Key {
                    key: Key::Escape,
                    pressed: true,
                    ..
                }
            )
        });
        if has_esc {
            let consume_esc = |ctx: &Context| {
                ctx.input_mut(|i| {
                    i.events.retain(|ev| {
                        !matches!(ev, egui::Event::Key { key: Key::Escape, .. })
                    });
                });
            };
            if self.popup_menu.take().is_some() {
                consume_esc(ctx);
                return;
            }
            if self.offer_import.take().is_some() {
                consume_esc(ctx);
                return;
            }
            if self.dialogs.close_topmost_on_esc() {
                consume_esc(ctx);
                return;
            }
            if !ctx.wants_keyboard_input() {
                if self.viewer_id.is_some() && !single_mode {
                    self.close_viewer();
                    consume_esc(ctx);
                    return;
                }
                if !self.selected.is_empty() {
                    self.selected.clear();
                    consume_esc(ctx);
                    return;
                }
            }
        }

        if ctx.wants_keyboard_input()
            || self.offer_import.is_some()
            || self.popup_menu.is_some()
            || self.dialogs.any_open()
        {
            self.suppress_keyup.clear();
            return;
        }

        let mods = ctx.input(|i| i.modifiers);

        for ev in events {
            match ev {
                egui::Event::Paste(pasted) => {
                    let targets = self.paste_targets();
                    if !targets.is_empty() {
                        let txt = if pasted.is_empty() {
                            win32::clipboard_get_text().unwrap_or_default()
                        } else {
                            pasted
                        };
                        self.paste_to_phones(&targets, &txt, false);
                    }
                }
                egui::Event::Copy => {
                    if let Some(kd) = self.keyboard_target() {
                        if kd.is_online() {
                            act_targets(&[kd], "copy");
                        }
                    }
                }
                egui::Event::Cut => {
                    if let Some(kd) = self.keyboard_target() {
                        if kd.is_online() {
                            let targets =
                                targets_for(&kd, &self.manager, &self.selected, self.sync_active());
                            act_targets(&targets, "cut");
                        }
                    }
                }
                egui::Event::Text(txt) => {
                    if mods.ctrl || mods.alt {
                        continue;
                    }
                    if let Some(kd) = self.keyboard_target() {
                        if kd.is_online() {
                            self.push_phone_text(ctx, &kd, &txt);
                        }
                    }
                }
                egui::Event::Ime(egui::ImeEvent::Commit(txt)) => {
                    if mods.ctrl || mods.alt {
                        continue;
                    }
                    if let Some(kd) = self.keyboard_target() {
                        if kd.is_online() {
                            self.push_phone_text(ctx, &kd, &txt);
                        }
                    }
                }
                egui::Event::Key {
                    key,
                    pressed,
                    modifiers,
                    ..
                } => {
                    if !pressed && self.suppress_keyup.remove(&key) {
                        continue;
                    }
                    if pressed && key == Key::Escape {
                        continue;
                    }
                    if pressed && key == Key::F3 {
                        self.toggle_sync();
                        continue;
                    }
                    if modifiers.ctrl && !modifiers.alt && matches!(key, Key::C | Key::V | Key::X) {
                        if pressed && key == Key::V {
                            let targets = self.paste_targets();
                            if !targets.is_empty() {
                                let txt = win32::clipboard_get_text().unwrap_or_default();
                                self.paste_to_phones(&targets, &txt, false);
                            }
                        } else if pressed && key == Key::C {
                            if let Some(kd) = self.keyboard_target() {
                                if kd.is_online() {
                                    act_targets(&[kd], "copy");
                                }
                            }
                        } else if pressed && key == Key::X {
                            if let Some(kd) = self.keyboard_target() {
                                if kd.is_online() {
                                    let targets = targets_for(
                                        &kd,
                                        &self.manager,
                                        &self.selected,
                                        self.sync_active(),
                                    );
                                    act_targets(&targets, "cut");
                                }
                            }
                        }
                        if pressed {
                            self.suppress_keyup.insert(key);
                        }
                        continue;
                    }
                    if pressed && modifiers.ctrl && !modifiers.alt && key == Key::A {
                        let online_target = self
                            .keyboard_target()
                            .map(|d| d.is_online())
                            .unwrap_or(false);
                        if !online_target {
                            self.selected.clear();
                            for d in self.manager.devices() {
                                if !d.pending && self.match_filter(&d) {
                                    self.selected.insert(d.id.clone());
                                }
                            }
                            self.suppress_keyup.insert(Key::A);
                            continue;
                        }
                    }

                    if let Some(kd) = self.keyboard_target() {
                        if kd.is_online()
                            && !matches!(key, Key::F3 | Key::F5 | Key::F11 | Key::F12)
                        {
                            // Hỗ trợ bộ gõ tiếng Việt Unikey/EVKey: khi Unikey gửi Backspace ngay trong 25ms để thay nguyên âm có dấu,
                            // cắt ký tự cuối trong text_buf thay vì gửi dư phím xoá xuống Android!
                            if pressed && key == Key::Backspace && !self.text_buf.is_empty() {
                                self.text_buf.pop();
                                self.suppress_keyup.insert(Key::Backspace);
                                continue;
                            }
                            let code = special_android_keycode(key, modifiers);
                            if code != 0 {
                                let pasted_vn = if pressed {
                                    self.flush_text_buf()
                                } else {
                                    false
                                };
                                let meta = android_meta_state(modifiers);
                                let targets = targets_for(
                                    &kd,
                                    &self.manager,
                                    &self.selected,
                                    self.sync_active(),
                                );
                                // Nếu vừa dán tiếng Việt qua clipboard ngay trước khi bấm Enter/Tab, trễ 85ms để ứng dụng Android dán xong chữ cuối trước khi gửi!
                                if pressed && pasted_vn && matches!(key, Key::Enter | Key::Tab) {
                                    self.suppress_keyup.insert(key);
                                    for d in targets {
                                        if let Some(s) = d.control_session() {
                                            tokio::spawn(async move {
                                                tokio::time::sleep(Duration::from_millis(85)).await;
                                                s.key_press(code, meta);
                                            });
                                        }
                                    }
                                } else {
                                    let action = if pressed { 0 } else { 1 };
                                    for d in targets {
                                        if let Some(s) = d.control_session() {
                                            s.send(msg::keycode(action, code, 0, meta));
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                _ => {}
            }
        }
    }

    fn paste_targets(&self) -> Vec<Arc<PhoneDevice>> {
        let kd = self.keyboard_target();
        if self.sync_off {
            if let Some(k) = kd {
                return vec![k];
            }
        }
        let mut set: Vec<Arc<PhoneDevice>> = self
            .selected
            .iter()
            .filter_map(|id| self.manager.get(id))
            .filter(|d| d.is_online())
            .collect();
        if set.is_empty() {
            if let Some(k) = kd {
                if k.is_online() {
                    set.push(k);
                }
            }
        }
        set
    }

    fn toggle_sync(&mut self) {
        self.sync_off = !self.sync_off;
        store().ui.write().sync_off = self.sync_off;
        store().save_ui();
        if !self.sync_off && self.selected.len() < 2 {
            self.toast(
                tr!("Đồng bộ tự bật khi chọn nhóm từ 2 máy (Ctrl+click)"),
                "",
            );
        }
    }

    fn switch_to_wifi_ask(&mut self, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let no_root = ids
            .iter()
            .filter(|id| {
                self.manager
                    .get(id)
                    .map(|d| !d.inner.read().root)
                    .unwrap_or(false)
            })
            .count();
        let mut ask = Vec::new();
        if ids.len() > 1 {
            ask.push(tr!("Chuyển {0} máy sang kết nối WiFi / LAN? Máy nào không nối được qua mạng thì giữ nguyên USB.", ids.len()));
        }
        if no_root > 0 {
            ask.push(tr!("{0} máy không root: chuyển WiFi sẽ khởi động lại ADB trên máy. Nếu lúc cho phép gỡ lỗi chưa tick \"Luôn cho phép từ máy tính này\", máy sẽ hỏi uỷ quyền lại (máy không màn hình sẽ mất kết nối). Tiếp tục?", no_root));
        }
        if !ask.is_empty() {
            self.dialogs.confirm = Some(ConfirmDialog {
                title: "USB → WiFi / LAN".to_string(),
                message: ask.join("\n\n"),
                ok_label: tr!("Chuyển WiFi"),
                danger: no_root > 0,
                action: ConfirmAction::ToWifi(ids),
            });
        } else {
            self.run_batch("tcpip", &ids, BatchParams::default(), "USB → WiFi / LAN".to_string(), true);
        }
    }

    fn switch_to_usb_ask(&mut self, ids: Vec<String>) {
        if ids.is_empty() {
            return;
        }
        let no_cable = ids
            .iter()
            .filter(|id| self.manager.get(id).map(|d| !d.has_usb()).unwrap_or(false))
            .count();
        let mut ask = Vec::new();
        if ids.len() > 1 {
            ask.push(tr!("Chuyển {0} máy về kết nối USB?", ids.len()));
        }
        if no_cable > 0 {
            ask.push(tr!("{0} máy chưa cắm cáp USB: vẫn giữ kết nối mạng, sẽ tự chuyển sang USB ngay khi cắm cáp.", no_cable));
        }
        if !ask.is_empty() {
            self.dialogs.confirm = Some(ConfirmDialog {
                title: "WiFi / LAN → USB".to_string(),
                message: ask.join("\n\n"),
                ok_label: tr!("Chuyển về USB"),
                danger: false,
                action: ConfirmAction::ToUsb(ids),
            });
        } else {
            self.run_batch("tousb", &ids, BatchParams::default(), "WiFi / LAN → USB".to_string(), true);
        }
    }

    fn lan_prep_ask(&mut self) {
        let ids: Vec<String> = self
            .sel_ids(false)
            .into_iter()
            .filter(|id| self.manager.get(id).map(|d| d.has_usb()).unwrap_or(false))
            .collect();
        if ids.is_empty() {
            self.toast(tr!("Hãy chọn các máy đang cắm USB trước"), "err");
            return;
        }
        let no_root = ids
            .iter()
            .filter(|id| {
                self.manager
                    .get(id)
                    .map(|d| !d.inner.read().root)
                    .unwrap_or(false)
            })
            .count();
        let mut msg = tr!("Bật ADB qua mạng trên {0} máy đang cắm USB? ADB trên máy khởi động lại 1 lần (mất kết nối vài giây). Sau đó chuyển box sang OTG/LAN là ControlPhone tự kết nối lại qua mạng.", ids.len());
        if no_root > 0 {
            msg.push_str("\n\n");
            msg.push_str(&tr!("{0} máy không root: chỉ giữ tới khi máy khởi động lại, và nếu lúc cho phép gỡ lỗi chưa tick \"Luôn cho phép từ máy tính này\" thì máy sẽ hỏi uỷ quyền lại.", no_root));
        }
        self.dialogs.confirm = Some(ConfirmDialog {
            title: "OTG/LAN".to_string(),
            message: msg,
            ok_label: tr!("Bật"),
            danger: no_root > 0,
            action: ConfirmAction::LanPrep(ids),
        });
    }

    fn open_apps_dialog(&mut self, ids: Vec<String>, source_id: Option<String>, ctx: Context) {
        let src_id = source_id.clone().unwrap_or_else(|| ids[0].clone());
        let Some(src) = self.manager.get(&src_id) else { return };
        let Some(addr) = src.active_addr() else { return };
        let loading = Arc::new(AtomicBool::new(true));
        let apps = Arc::new(Mutex::new(Ok(Vec::new())));
        let l2 = loading.clone();
        let a2 = apps.clone();
        tokio::spawn(async move {
            *a2.lock() = actions::list_apps(&addr).await;
            l2.store(false, Ordering::Release);
            ctx.request_repaint();
        });
        self.dialogs.apps = Some(AppsDialog {
            ids,
            source_id,
            source_label: format!("#{} {}", src.num(), src.display_name()),
            filter: String::new(),
            loading,
            apps,
        });
    }

    fn open_files_dialog(&mut self, dev_id: &str, ctx: Context) {
        let Some(dev) = self.manager.get(dev_id) else { return };
        let Some(addr) = dev.active_addr() else { return };
        let start_dir = store().ui.read().files_path.clone();
        let dlg = FilesDialog {
            dev_id: dev.id.clone(),
            dev_label: format!("#{} {}", dev.num(), dev.display_name()),
            addr,
            path_input: start_dir.clone(),
            current_dir: Arc::new(Mutex::new(start_dir.clone())),
            upload_all_selected: false,
            loading: Arc::new(AtomicBool::new(true)),
            items: Arc::new(Mutex::new(Ok(Vec::new()))),
        };
        dlg.load_dir(start_dir, ctx);
        self.dialogs.files = Some(dlg);
    }

    fn periodic_maintenance(&mut self, ctx: &Context) {
        if let Some(txt) = self.pending_clip_from_phone.lock().take() {
            if win32::clipboard_set_text(&txt) {
                self.toast(tr!("Đã sao chép clipboard từ điện thoại"), "ok");
            }
        }
        if let Some(task) = self.auto_open_task.lock().take() {
            self.dialogs.task_results = Some(task);
        }

        // Băng thông mỗi 2 giây
        if self.last_bw_check.elapsed() >= Duration::from_secs(2) {
            let sec = self.last_bw_check.elapsed().as_secs_f64().max(0.1);
            self.last_bw_check = Instant::now();
            let mut total_bytes = 0u64;
            for d in self.manager.devices() {
                let di = d.inner.read();
                if let Some(t) = &di.thumb {
                    total_bytes += t.bytes_received.load(Ordering::Relaxed);
                }
                if let Some(h) = &di.hq {
                    total_bytes += h.bytes_received.load(Ordering::Relaxed);
                }
                if let Some(b) = &di.boost {
                    total_bytes += b.bytes_received.load(Ordering::Relaxed);
                }
            }
            let diff = total_bytes.saturating_sub(self.last_bw_bytes);
            self.last_bw_bytes = total_bytes;
            let kbps = (diff as f64 * 8.0) / sec / 1000.0;
            self.bw_text = if kbps >= 1000.0 {
                format!("{:.1} Mbps", kbps / 1000.0)
            } else {
                format!("{kbps:.0} kbps")
            };

            // Dọn GPU texture của các máy đã bị xoá khỏi danh sách
            self.textures
                .retain(|id, _| self.manager.get(id).is_some());

            // Lưu danh sách chọn nếu thay đổi
            let cur_sel: Vec<String> = self.selected.iter().cloned().collect();
            let changed = {
                let u = store().ui.read();
                u.selected.len() != cur_sel.len() || !u.selected.iter().all(|x| self.selected.contains(x))
            };
            if changed {
                store().ui.write().selected = cur_sel;
                store().save_ui();
            }
        }

        // Watchdog keyframe mỗi 1 giây
        if self.last_watch_tick.elapsed() >= Duration::from_secs(1) {
            self.last_watch_tick = Instant::now();
            self.manager.watch_tick();
        }

        // Dò adb server khác mỗi 20 giây
        if self.selftest_dir.is_none()
            && self.mode_picker.is_none()
            && self.last_other_adb_check.elapsed() >= Duration::from_secs(20)
        {
            self.last_other_adb_check = Instant::now();
            let holder = self.other_adb.clone();
            let c2 = ctx.clone();
            tokio::spawn(async move {
                let found = adb::find_other_servers().await;
                *holder.lock() = found;
                c2.request_repaint();
            });
        }
    }
}

impl eframe::App for ControlPhoneApp {
    fn raw_input_hook(&mut self, ctx: &Context, raw_input: &mut egui::RawInput) {
        if self.is_routing_keys_to_phone(ctx) {
            let mut rest = Vec::with_capacity(raw_input.events.len());
            for ev in raw_input.events.drain(..) {
                match ev {
                    egui::Event::Paste(_)
                    | egui::Event::Copy
                    | egui::Event::Cut
                    | egui::Event::Text(_)
                    | egui::Event::Ime(egui::ImeEvent::Commit(_))
                    | egui::Event::Key { .. } => {
                        self.captured_phone_events.push(ev);
                    }
                    other => rest.push(other),
                }
            }
            raw_input.events = rest;
        }
    }

    fn update(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        if ctx.style().visuals.panel_fill != self.palette.bg {
            self.palette.apply_to_ctx(ctx);
        }
        if self.titlebar_synced_dark != Some(self.palette.dark) {
            self.palette.apply_to_ctx(ctx);
            if win32::apply_dark_title_bar(self.palette.dark) {
                self.titlebar_synced_dark = Some(self.palette.dark);
            }
        }

        // Xử lý thoát gọn (ẩn cửa sổ ngay, chờ điện thoại bật lại màn hình thật + tắt sạch ADB server để không chạy ngầm gây lag)
        if ctx.input(|i| i.viewport().close_requested()) && !self.ready_to_close.load(Ordering::Acquire) {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            if !self.closing_started {
                self.closing_started = true;
                if let Some(picker) = self.mode_picker.take() {
                    picker.stop_tracking();
                }
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
                self.close_viewer();
                self.manager.dispose();
                store().flush();
                store().flush_ui();
                let scrcpy_open = self.actions.has_open_scrcpy_children();
                adb::mark_keep_for_scrcpy_child(scrcpy_open);
                let kill_adb = store().state.read().settings.kill_adb_on_exit
                    && self.selftest_dir.is_none()
                    && !scrcpy_open;
                let ready = self.ready_to_close.clone();
                let ctx_close = ctx.clone();
                tokio::spawn(async move {
                    if kill_adb {
                        tokio::time::sleep(Duration::from_millis(550)).await;
                        let _ = tokio::time::timeout(
                            Duration::from_secs(4),
                            adb::shutdown_server_on_exit(),
                        )
                        .await;
                    } else {
                        adb::kill_all_running_procs();
                        tokio::time::sleep(Duration::from_millis(450)).await;
                    }
                    ready.store(true, Ordering::Release);
                    ctx_close.send_viewport_cmd(egui::ViewportCommand::Close);
                    ctx_close.request_repaint();
                });
            }
            return;
        }

        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        self.manager.set_minimized(minimized);
        if minimized && self.selftest_dir.is_none() {
            self.captured_phone_events.clear();
            self.periodic_maintenance(ctx);
            return;
        }

        self.periodic_maintenance(ctx);
        self.handle_global_keyboard(ctx);

        // Chụp ảnh màn hình trong chế độ CP_SELFTEST
        self.poll_selftest_screenshots(ctx);

        // Hộp thoại hỏi nhập dữ liệu từ bản cũ khi chạy lần đầu ở thư mục mới
        if let Some(cand) = self.offer_import.clone() {
            let mut close_offer = false;
            let mut accept_offer = false;
            egui::Window::new("ControlPhone")
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .default_width(520.0)
                .show(ctx, |ui| {
                    ui.label(format!(
                        "Tìm thấy dữ liệu của ControlPhone bản cũ:\n{}\n{} máy · sửa lần cuối {}\n\n\
                         Dùng dữ liệu này cho bản mới (giữ số thứ tự, tên, nhóm, cài đặt)?\n\n\
                         Found data from an older ControlPhone (above). Use it for this version?",
                        cand.dir.display(),
                        cand.phones,
                        cand.modified_text
                    ));
                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if styled_btn(ui, &self.palette, Some("check"), &tr!("Đồng ý"), BtnKind::Primary).clicked() {
                            accept_offer = true;
                            close_offer = true;
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Huỷ"), BtnKind::Default).clicked() {
                            close_offer = true;
                        }
                    });
                });
            if accept_offer {
                if let Err(e) = import_and_reload_data(&cand.dir, &self.manager) {
                    self.toast(e, "err");
                } else {
                    self.toast(tr!("Đã nhập dữ liệu từ bản cũ"), "ok");
                }
            }
            if close_offer {
                self.offer_import = None;
            }
        }

        // Màn hình chọn chế độ khi khởi động hoặc chuyển máy giữa phiên
        if let Some(mut picker) = self.mode_picker.take() {
            let mut pick_result = None;
            egui::CentralPanel::default()
                .frame(Frame::NONE.fill(self.palette.bg))
                .show(ctx, |ui| {
                    pick_result = picker.render(ui, &self.palette);
                });
            if picker.cancelled {
                picker.stop_tracking();
            } else if let Some(choice) = pick_result {
                picker.stop_tracking();
                if let Some(ref addr) = choice {
                    store().ui.write().last_single = addr.clone();
                    store().save_ui();
                }
                if self.manager.is_started() {
                    self.close_viewer();
                    self.manager.set_single_mode(choice.clone());
                    self.textures.clear();
                } else {
                    *self.manager.single_addr.write() = choice.clone();
                    let no_adb = std::env::var("CP_NO_ADB").map(|v| v == "1").unwrap_or(false);
                    if !no_adb {
                        self.manager.start();
                    }
                }
                let title = if choice.is_some() {
                    format!("ControlPhone — {}", tr!("Chỉ hiển thị 1 điện thoại"))
                } else {
                    "ControlPhone".to_string()
                };
                ctx.send_viewport_cmd(egui::ViewportCommand::Title(title));
            } else {
                self.mode_picker = Some(picker);
            }
            self.drive_selftest(ctx);
            return;
        }

        let single_addr = self.manager.single_addr.read().clone();
        let is_single = single_addr.is_some();

        // Chế độ 1 máy: tự động mở viewer đúng máy đã chọn khi máy đã được nhận
        if let Some(ref saddr) = single_addr {
            let all_devs = self.manager.devices();
            let target_dev = all_devs
                .iter()
                .find(|x| {
                    !x.pending
                        && (x.active_addr().as_deref() == Some(saddr.as_str())
                            || x.inner.read().transports.contains_key(saddr))
                })
                .or_else(|| all_devs.iter().find(|x| !x.pending && x.active_addr().is_some()))
                .cloned();
            if let Some(d) = target_dev {
                if self.viewer_id.as_deref() != Some(d.id.as_str()) {
                    self.open_viewer(&d.id);
                }
            }
        } else if let Some(vid) = self.viewer_id.clone() {
            if self.manager.get(&vid).is_none() {
                self.close_viewer();
            }
        }

        let shown_devices = self.refresh_shown_devices();

        // Tải lên GPU các khung hình mới
        if let Some(vid) = &self.viewer_id {
            if let Some(vd) = self.manager.get(vid) {
                update_viewer_texture(ctx, &vd, &mut self.viewer_tex, &mut self.scratch_rgba);
            }
        }
        let focus_hides_grid =
            is_single || (self.viewer_id.is_some() && store().state.read().settings.focus_viewer);
        if !focus_hides_grid {
            upload_dirty_textures(
                ctx,
                &self.manager,
                &shown_devices,
                &mut self.textures,
                &mut self.rr_cursor,
                &mut self.scratch_rgba,
            );
        }

        // ==================== THANH TRÊN ====================
        let mut request_fit = false;
        egui::TopBottomPanel::top("topbar")
            .frame(
                Frame::NONE
                    .fill(self.palette.bg2)
                    .stroke(Stroke::new(1.0_f32, self.palette.line))
                    .inner_margin(Margin::symmetric(8, 6)),
            )
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    if !is_single
                        && icon_btn(ui, &self.palette, "sidebar", true)
                            .on_hover_text(tr!("Ẩn/hiện thanh bên"))
                            .clicked()
                    {
                        self.sidebar_open = !self.sidebar_open;
                        store().ui.write().sidebar = self.sidebar_open;
                        store().save_ui();
                    }

                    // Logo + tên ứng dụng
                    let (logo_r, _) = ui.allocate_exact_size(Vec2::new(24.0, 24.0), egui::Sense::hover());
                    ui.painter().rect_filled(logo_r, CornerRadius::same(6), self.palette.accent);
                    ui.painter().text(
                        logo_r.center(),
                        egui::Align2::CENTER_CENTER,
                        icon("phone"),
                        egui::FontId::proportional(13.0),
                        Color32::WHITE,
                    );
                    ui.label(RichText::new("ControlPhone").size(15.0).strong().color(self.palette.text));
                    ui.add_space(6.0);

                    let all_real: Vec<_> = self
                        .manager
                        .devices()
                        .into_iter()
                        .filter(|d| !d.pending)
                        .collect();
                    let online_cnt = all_real.iter().filter(|d| d.is_online()).count();

                    // Huy hiệu online / tổng
                    Frame::NONE
                        .fill(self.palette.bg3)
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::symmetric(9, 4))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                let (dot, _) =
                                    ui.allocate_exact_size(Vec2::new(10.0, 14.0), egui::Sense::hover());
                                ui.painter().circle_filled(dot.center(), 4.0, self.palette.ok);
                                ui.label(
                                    RichText::new(online_cnt.to_string())
                                        .strong()
                                        .color(self.palette.text),
                                );
                                ui.label(
                                    RichText::new(format!("/ {} online", all_real.len()))
                                        .color(self.palette.muted),
                                );
                            });
                        });

                    if !is_single {
                        Frame::NONE
                            .fill(self.palette.bg3)
                            .corner_radius(CornerRadius::same(7))
                            .inner_margin(Margin::symmetric(9, 4))
                            .show(ui, |ui| {
                                ui.label(tr!("{0} đã chọn", self.selected.len()));
                            });
                    }

                    Frame::NONE
                        .fill(self.palette.bg3)
                        .corner_radius(CornerRadius::same(7))
                        .inner_margin(Margin::symmetric(9, 4))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new(format!("{}  {}", icon("download"), self.bw_text))
                                    .strong(),
                            );
                        });

                    if !is_single {
                        let sync_on = self.sync_active();
                        let sw_lbl = format!(
                            "{}{}",
                            tr!("Đồng bộ"),
                            if sync_on {
                                format!(" ({})", self.selected.len())
                            } else if self.sync_off {
                                tr!(": tắt")
                            } else {
                                String::new()
                            }
                        );
                        let sw_col = if sync_on {
                            self.palette.warn
                        } else if self.sync_off {
                            self.palette.bad
                        } else {
                            self.palette.muted
                        };
                        if ui
                            .add(
                                egui::Button::new(
                                    RichText::new(format!(
                                        "{} {}",
                                        if sync_on { "●" } else { "○" },
                                        sw_lbl
                                    ))
                                    .color(sw_col),
                                )
                                .fill(Color32::TRANSPARENT)
                                .corner_radius(CornerRadius::same(7)),
                            )
                            .on_hover_text(if self.sync_off {
                                tr!("Đồng bộ đang TẮT — thao tác chỉ áp dụng cho máy đang chạm. Bấm (F3) để bật lại.")
                            } else {
                                tr!("Tự động đồng bộ khi chọn từ 2 máy trở lên (Ctrl+click để chọn nhóm). Bấm (F3) để tắt tạm.")
                            })
                            .clicked()
                        {
                            self.toggle_sync();
                        }

                        if let Some(solo) = store().state.read().solo.clone() {
                            if !solo.is_empty()
                                && styled_btn(
                                    ui,
                                    &self.palette,
                                    None,
                                    &format!("{}  ✕", tr!("Chỉ hiển thị {0} máy", solo.len())),
                                    BtnKind::Primary,
                                )
                                .clicked()
                            {
                                self.set_solo(None);
                            }
                        }
                    }

                    // Nút cảnh báo ADB server khác đang giữ máy
                    let other_list = self.other_adb.lock().clone();
                    let held_cnt: usize = other_list.iter().map(|o| o.serials.len()).sum();
                    if held_cnt > 0 {
                        let lbl = format!(
                            "{}  {}",
                            icon("warn"),
                            tr!("{0} máy bị chương trình khác giữ — Giải phóng", held_cnt)
                        );
                        if ui
                            .add(
                                egui::Button::new(RichText::new(lbl).color(self.palette.warn))
                                    .fill(Color32::TRANSPARENT),
                            )
                            .clicked()
                        {
                            if let Some(first_o) = other_list.first() {
                                let msg = format!(
                                    "{}\n\n{}",
                                    tr!("Có {0} máy đang bị một adb server khác giữ (cổng {1}, mở lúc {2}). Mỗi máy chỉ kết nối được với 1 adb server nên ControlPhone không thấy các máy này.", first_o.serials.len(), first_o.port, format!("PID {}", first_o.pid)),
                                    tr!("Giải phóng để ControlPhone nhận đủ máy? Chương trình đang dùng adb server đó (nếu có) sẽ mất kết nối tới các máy này.")
                                );
                                self.dialogs.confirm = Some(ConfirmDialog {
                                    title: tr!("Có máy bị chương trình khác giữ"),
                                    message: msg,
                                    ok_label: tr!("Giải phóng"),
                                    danger: false,
                                    action: ConfirmAction::ReleaseOtherAdb {
                                        port: first_o.port,
                                        count: first_o.serials.len(),
                                    },
                                });
                            }
                        }
                    }

                    // Nút chuyển chế độ 1 máy <-> tất cả máy (tức thì, không cần khởi động lại!)
                    if !is_single {
                        if styled_btn(ui, &self.palette, Some("phone"), &tr!("Chỉ 1 máy"), BtnKind::Ghost)
                            .on_hover_text(tr!("Chỉ kết nối và hiển thị 1 điện thoại (mượt nhất)"))
                            .clicked()
                        {
                            self.mode_picker = Some(ModePickerState::new(true, true));
                        }
                    } else {
                        if styled_btn(ui, &self.palette, Some("phone"), &tr!("Chọn máy khác"), BtnKind::Ghost)
                            .clicked()
                        {
                            self.mode_picker = Some(ModePickerState::new(true, true));
                        }
                        if styled_btn(
                            ui,
                            &self.palette,
                            Some("grid"),
                            &tr!("Điều khiển tất cả"),
                            BtnKind::Primary,
                        )
                        .clicked()
                        {
                            self.close_viewer();
                            self.manager.set_single_mode(None);
                            self.textures.clear();
                            ctx.send_viewport_cmd(egui::ViewportCommand::Title(
                                "ControlPhone".to_string(),
                            ));
                        }
                    }

                    // Bên phải thanh trên
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if icon_btn(ui, &self.palette, "settings", true)
                            .on_hover_text(tr!("Cài đặt"))
                            .clicked()
                        {
                            self.dialogs.settings = Some(SettingsDraft::from_current());
                        }
                        let theme_ic = if self.theme == "light" { "moon" } else { "sun" };
                        if icon_btn(ui, &self.palette, theme_ic, true)
                            .on_hover_text(tr!("Sáng/Tối"))
                            .clicked()
                        {
                            self.theme = if self.theme == "light" {
                                "dark".to_string()
                            } else {
                                "light".to_string()
                            };
                            self.palette = Palette::from_theme(&self.theme);
                            self.palette.apply_to_ctx(ctx);
                            store().ui.write().theme = self.theme.clone();
                            store().save_ui();
                        }
                        if styled_btn(ui, &self.palette, Some("heart"), &tr!("Ủng hộ"), BtnKind::Ghost)
                            .on_hover_text(tr!("Ủng hộ tác giả"))
                            .clicked()
                        {
                            self.dialogs.donate = true;
                        }

                        // Chọn ngôn ngữ (đổi tức thì không cần khởi động lại!)
                        let cur_lang = i18n::current_lang();
                        let cur_lang_name = LANGS
                            .iter()
                            .find(|(c, _)| *c == cur_lang)
                            .map(|(_, n)| *n)
                            .unwrap_or("Tiếng Việt");
                        egui::ComboBox::from_id_salt("lang_sel")
                            .width(112.0)
                            .selected_text(cur_lang_name)
                            .show_ui(ui, |ui| {
                                for &(code, name) in LANGS {
                                    if ui.selectable_label(cur_lang == code, name).clicked() && cur_lang != code {
                                        i18n::init(Some(code));
                                        store().ui.write().lang = code.to_string();
                                        store().save_ui();
                                    }
                                }
                            });

                        if !is_single {
                            let sort_label = match self.sort.as_str() {
                                "name" => tr!("Theo tên"),
                                "status" => tr!("Theo trạng thái"),
                                "battery" => tr!("Theo pin"),
                                _ => tr!("Theo số thứ tự"),
                            };
                            egui::ComboBox::from_id_salt("sort_sel")
                                .width(138.0)
                                .selected_text(sort_label)
                                .show_ui(ui, |ui| {
                                    for (k, lbl) in [
                                        ("num", tr!("Theo số thứ tự")),
                                        ("name", tr!("Theo tên")),
                                        ("status", tr!("Theo trạng thái")),
                                        ("battery", tr!("Theo pin")),
                                    ] {
                                        if ui.selectable_label(self.sort == k, lbl).clicked() {
                                            self.sort = k.to_string();
                                            store().ui.write().sort = self.sort.clone();
                                            store().save_ui();
                                        }
                                    }
                                });

                            let off_cnt = all_real
                                .iter()
                                .filter(|d| !d.solo_hidden() && d.inner.read().status == "offline")
                                .count();
                            let hide_lbl = if self.hide_offline && off_cnt > 0 {
                                tr!("Ẩn máy mất kết nối ({0})", off_cnt)
                            } else {
                                tr!("Ẩn máy mất kết nối")
                            };
                            if styled_btn(
                                ui,
                                &self.palette,
                                Some("plug"),
                                &hide_lbl,
                                if self.hide_offline {
                                    BtnKind::Primary
                                } else {
                                    BtnKind::Ghost
                                },
                            )
                            .clicked()
                            {
                                self.hide_offline = !self.hide_offline;
                                store().ui.write().hide_offline = self.hide_offline;
                                store().save_ui();
                                self.toast(
                                    if self.hide_offline {
                                        tr!("Chỉ hiển thị máy đang kết nối — đang ẩn {0} máy mất kết nối", off_cnt)
                                    } else {
                                        tr!("Đã hiển thị lại tất cả máy")
                                    },
                                    "ok",
                                );
                            }

                            if icon_btn(ui, &self.palette, "fit", true)
                                .on_hover_text(tr!("Vừa khít màn hình"))
                                .clicked()
                            {
                                request_fit = true;
                            }

                            let mut w_val = self.tile_w;
                            if ui
                                .add(
                                    egui::Slider::new(&mut w_val, 110.0..=520.0)
                                        .show_value(false)
                                        .trailing_fill(true),
                                )
                                .on_hover_text(tr!("Kích thước ô"))
                                .changed()
                            {
                                self.set_tile_w(w_val);
                            }

                            let live_on = self.manager.live.load(Ordering::Relaxed);
                            if styled_btn(
                                ui,
                                &self.palette,
                                Some(if live_on { "eye" } else { "pause" }),
                                &tr!(if live_on { "Đang xem" } else { "Đã tạm dừng" }),
                                if live_on { BtnKind::Ghost } else { BtnKind::Primary },
                            )
                            .clicked()
                            {
                                self.manager.set_live(!live_on);
                            }
                        }
                    });
                });
            });

        // ==================== THANH BÊN TRÁI ====================
        if !is_single && self.sidebar_open {
            egui::SidePanel::left("sidebar")
                .exact_width(250.0)
                .resizable(false)
                .frame(
                    Frame::NONE
                        .fill(self.palette.bg2)
                        .stroke(Stroke::new(1.0_f32, self.palette.line))
                        .inner_margin(Margin::symmetric(10, 10)),
                )
                .show(ctx, |ui| {
                    let foot_h = 54.0;
                    let main_h = (ui.available_height() - foot_h).max(120.0);
                    ui.allocate_ui(Vec2::new(ui.available_width(), main_h), |ui| {
                        ScrollArea::vertical().id_salt("sidebar_scroll").show(ui, |ui| {
                            ui.add(
                                TextEdit::singleline(&mut self.search)
                                    .hint_text(tr!("Tìm số, tên, IP, serial…"))
                                    .desired_width(f32::INFINITY),
                            );
                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(tr!("Bộ lọc"))
                                    .size(11.0)
                                    .strong()
                                    .color(self.palette.muted),
                            );

                            let devs: Vec<_> = self
                                .manager
                                .devices()
                                .into_iter()
                                .filter(|d| !d.solo_hidden())
                                .collect();
                            let filters = [
                                ("all", "grid", tr!("Tất cả"), devs.len()),
                                ("sel", "checksq", tr!("Đang chọn"), self.selected.len()),
                                (
                                    "usb",
                                    "usb",
                                    "USB".to_string(),
                                    devs.iter().filter(|d| d.transport().as_deref() == Some("usb")).count(),
                                ),
                                (
                                    "wifi",
                                    "wifi",
                                    "WiFi".to_string(),
                                    devs.iter().filter(|d| d.transport().as_deref() == Some("wifi")).count(),
                                ),
                                (
                                    "bad",
                                    "plug",
                                    tr!("Lỗi / mất kết nối"),
                                    devs.iter().filter(|d| !d.is_online()).count(),
                                ),
                                (
                                    "paused",
                                    "pause",
                                    tr!("Đang tạm dừng xem"),
                                    devs.iter().filter(|d| d.paused()).count(),
                                ),
                            ];

                            for (k, ic, lbl, cnt) in filters {
                                self.render_filter_row(ui, k, ic, &lbl, cnt, k != "sel", None);
                            }

                            ui.add_space(10.0);
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(tr!("Nhóm"))
                                        .size(11.0)
                                        .strong()
                                        .color(self.palette.muted),
                                );
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    if icon_btn(ui, &self.palette, "plus", true)
                                        .on_hover_text(tr!("Tạo nhóm"))
                                        .clicked()
                                    {
                                        self.dialogs.prompt = Some(PromptDialog {
                                            title: tr!("Tạo nhóm"),
                                            label: tr!("Tên nhóm"),
                                            value: String::new(),
                                            hint: tr!("vd: Nhóm A"),
                                            action: PromptAction::NewGroup,
                                            focused: false,
                                        });
                                    }
                                });
                            });

                            let groups = store().state.read().groups.clone();
                            if groups.is_empty() {
                                ui.label(
                                    RichText::new(tr!("Chưa có nhóm. Chọn máy → ⋯ → Thêm vào nhóm."))
                                        .size(11.5)
                                        .color(self.palette.muted),
                                );
                            } else {
                                for g in groups {
                                    let cnt = devs
                                        .iter()
                                        .filter(|d| d.groups().iter().any(|x| x == &g))
                                        .count();
                                    let key = format!("group:{g}");
                                    self.render_filter_row(ui, &key, "tag", &g, cnt, true, Some(g.clone()));
                                }
                            }

                            ui.add_space(10.0);
                            ui.label(
                                RichText::new(tr!("Kết nối"))
                                    .size(11.0)
                                    .strong()
                                    .color(self.palette.muted),
                            );
                            ui.horizontal(|ui| {
                                let te = ui.add(
                                    TextEdit::singleline(&mut self.conn_addr)
                                        .hint_text("192.168.1.10:5555")
                                        .desired_width((ui.available_width() - 68.0).max(60.0)),
                                );
                                let enter = te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                                let hist_resp = icon_btn(ui, &self.palette, "chevdown", false)
                                    .on_hover_text(tr!("Địa chỉ đã dùng"));
                                if hist_resp.clicked() {
                                    let hist = store().state.read().wifi_history.clone();
                                    if hist.is_empty() {
                                        self.toast(tr!("Chưa có địa chỉ nào"), "");
                                    } else {
                                        self.popup_menu = Some(ActivePopupMenu {
                                            pos: hist_resp.rect.left_bottom(),
                                            kind: PopupMenuKind::WifiHistory,
                                        });
                                    }
                                }
                                let conn_clicked =
                                    styled_btn(ui, &self.palette, Some("wifi"), "", BtnKind::Primary)
                                        .on_hover_text(tr!("Kết nối qua WiFi"))
                                        .clicked();
                                if enter || conn_clicked {
                                    let addr = self.conn_addr.trim().to_string();
                                    if addr.is_empty() {
                                        self.toast(tr!("Nhập địa chỉ IP (vd 192.168.1.10:5555)"), "err");
                                    } else {
                                        let act = self.actions.clone();
                                        let mgr = self.manager.clone();
                                        tokio::spawn(async move {
                                            let (ok, m) = act.connect(&addr).await;
                                            mgr.toast(
                                                if !m.is_empty() {
                                                    m
                                                } else if ok {
                                                    tr!("Đã kết nối")
                                                } else {
                                                    tr!("Lỗi")
                                                },
                                                !ok,
                                            );
                                        });
                                    }
                                }
                            });

                            ui.add_space(4.0);
                            let pal_copy = self.palette;
                            let side_btn = |ui: &mut egui::Ui, lbl: &str, ic: &str| -> bool {
                                ui.add_sized(
                                    [ui.available_width(), 29.0],
                                    egui::Button::new(
                                        RichText::new(format!("{}  {}", icon(ic), lbl))
                                            .size(12.2)
                                            .color(pal_copy.text),
                                    )
                                    .fill(pal_copy.bg3)
                                    .stroke(Stroke::new(1.0_f32, pal_copy.line))
                                    .corner_radius(CornerRadius::same(7)),
                                )
                                .clicked()
                            };

                            if side_btn(ui, &tr!("USB → WiFi (máy đã chọn)"), "wifi") {
                                let ids = self.sel_ids(false);
                                self.switch_to_wifi_ask(ids);
                            }
                            if side_btn(ui, &tr!("WiFi → USB (máy đã chọn)"), "usb") {
                                let ids = self.sel_ids(false);
                                self.switch_to_usb_ask(ids);
                            }
                            if side_btn(ui, &tr!("Quét mạng LAN"), "scan") {
                                self.open_scan_dialog();
                            }
                            if side_btn(ui, &tr!("Ghép nối mã (Android 11+)"), "key") {
                                self.dialogs.pair = Some(PairDialog {
                                    pair_addr: String::new(),
                                    code: String::new(),
                                    connect_addr: String::new(),
                                    busy: Arc::new(AtomicBool::new(false)),
                                });
                            }
                            if side_btn(ui, &tr!("Chế độ OTG (scrcpy)"), "usb") {
                                let usb = self
                                    .selected
                                    .iter()
                                    .filter_map(|id| self.manager.get(id))
                                    .find_map(|d| {
                                        d.inner
                                            .read()
                                            .transports
                                            .iter()
                                            .find(|(_, v)| v.as_str() == "usb")
                                            .map(|(k, _)| k.clone())
                                    })
                                    .unwrap_or_default();
                                self.dialogs.otg = Some(OtgDialog { serial: usb });
                            }
                            if side_btn(ui, &tr!("Khởi động lại ADB"), "refresh") {
                                self.dialogs.confirm = Some(ConfirmDialog {
                                    title: tr!("Khởi động lại ADB"),
                                    message: tr!("Tất cả kết nối sẽ bị ngắt và tự kết nối lại sau vài giây."),
                                    ok_label: tr!("Khởi động lại"),
                                    danger: false,
                                    action: ConfirmAction::RestartAdb,
                                });
                            }
                            if side_btn(ui, &tr!("Chẩn đoán kết nối"), "info") {
                                self.open_diag_dialog(ctx.clone());
                            }
                            if side_btn(ui, &tr!("Xoá máy mất kết nối"), "eraser") {
                                self.manager.remove_offline();
                                self.toast(tr!("Đã xoá các máy mất kết nối khỏi danh sách"), "ok");
                            }
                        });
                    });

                    ui.add_space(4.0);
                    ui.label(
                        RichText::new(&self.side_foot)
                            .size(10.8)
                            .color(self.palette.muted),
                    );
                });
        }

        // ==================== MÀN HÌNH LỚN BÊN PHẢI (khi không ẩn lưới) ====================
        let popup_open = self.popup_menu.is_some();
        let mut viewer_out = ViewerActionOut::default();
        if !focus_hides_grid && self.viewer_id.is_some() {
            let max_side_w = (ctx.screen_rect().width() - 320.0).clamp(340.0, 920.0);
            let side_w = (ctx.screen_rect().width() * 0.42).clamp(340.0, max_side_w.min(620.0));
            let pane_resp = egui::SidePanel::right("viewer_side_pane")
                .default_width(side_w)
                .width_range(320.0..=max_side_w)
                .resizable(true)
                .frame(
                    Frame::NONE
                        .fill(self.palette.bg2)
                        .stroke(Stroke::new(1.0_f32, self.palette.line)),
                )
                .show(ctx, |ui| {
                    let vdev = self
                        .viewer_id
                        .as_deref()
                        .and_then(|id| self.manager.get(id));
                    viewer_out = render_viewer(
                        ui,
                        &self.palette,
                        self.clock_epoch,
                        &self.manager,
                        vdev.as_ref(),
                        single_addr.as_deref(),
                        &self.selected,
                        self.sync_active(),
                        &self.viewer_tex,
                        &mut self.touch_state,
                        &self.shot_busy,
                        &mut self.hovered_viewer,
                        popup_open,
                    );
                });
            self.last_viewer_rect = Some(pane_resp.response.rect);
        } else {
            self.last_viewer_rect = None;
        }

        // ==================== KHU CHÍNH (Lưới hoặc Màn hình lớn toàn vùng) ====================
        let mut grid_out = GridInteractionOut::default();
        let mut grid_area_rect = Rect::NOTHING;
        egui::CentralPanel::default()
            .frame(Frame::NONE.fill(self.palette.bg))
            .show(ctx, |ui| {
                if focus_hides_grid {
                    let vdev = self
                        .viewer_id
                        .as_deref()
                        .and_then(|id| self.manager.get(id));
                    viewer_out = render_viewer(
                        ui,
                        &self.palette,
                        self.clock_epoch,
                        &self.manager,
                        vdev.as_ref(),
                        single_addr.as_deref(),
                        &self.selected,
                        self.sync_active(),
                        &self.viewer_tex,
                        &mut self.touch_state,
                        &self.shot_busy,
                        &mut self.hovered_viewer,
                        popup_open,
                    );
                    return;
                }

                // Thanh thao tác hàng loạt
                Frame::NONE
                    .fill(self.palette.bg)
                    .inner_margin(Margin::symmetric(8, 6))
                    .show(ui, |ui| {
                        self.render_action_bar(ui);
                    });
                ui.painter().hline(
                    ui.max_rect().x_range(),
                    ui.cursor().top(),
                    Stroke::new(1.0_f32, self.palette.line),
                );

                grid_area_rect = ui.available_rect_before_wrap();
                if shown_devices.is_empty() {
                    let total_cnt = self.manager.devices().len();
                    ui.vertical_centered(|ui| {
                        ui.add_space((grid_area_rect.height() * 0.32).max(40.0));
                        ui.label(
                            RichText::new(icon(if total_cnt == 0 { "phone" } else { "search" }))
                                .size(42.0)
                                .color(self.palette.muted),
                        );
                        ui.add_space(10.0);
                        if total_cnt == 0 {
                            ui.label(
                                RichText::new(tr!("Chưa có thiết bị"))
                                    .size(15.5)
                                    .strong(),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(tr!("Cắm điện thoại qua USB (bật Gỡ lỗi USB) hoặc kết nối WiFi ở thanh bên."))
                                    .color(self.palette.muted),
                            );
                        } else {
                            ui.label(
                                RichText::new(tr!("Không có máy nào khớp bộ lọc."))
                                    .color(self.palette.muted),
                            );
                        }
                    });
                } else {
                    let sync_on = self.sync_active();
                    let vid = self.viewer_id.clone();
                    grid_out = render_grid(
                        ui,
                        &self.palette,
                        self.clock_epoch,
                        &self.manager,
                        &shown_devices,
                        &mut self.selected,
                        &mut self.last_clicked_id,
                        &mut self.last_plain_click,
                        sync_on,
                        vid.as_deref(),
                        self.tile_w,
                        &self.textures,
                        &mut self.touch_state,
                        &mut self.marquee_state,
                        &mut self.hover_dev_id,
                        &mut self.hover_since,
                        &mut self.boosted_id,
                        popup_open,
                    );
                }
            });

        if (request_fit || self.pending_auto_fit) && grid_area_rect.width() > 50.0 {
            self.pending_auto_fit = false;
            self.fit_tiles(grid_area_rect);
        }
        if let Some(factor) = grid_out.zoom_tile_factor {
            self.set_tile_w(self.tile_w * factor);
        }
        if let Some(vid) = grid_out.open_viewer {
            self.open_viewer(&vid);
        }
        if let Some((did, pos)) = grid_out.context_menu_device {
            self.popup_menu = Some(ActivePopupMenu {
                pos,
                kind: PopupMenuKind::Tile {
                    dev_id: did,
                    show_adb_sub: false,
                },
            });
        }

        // Xử lý sự kiện từ Viewer
        if viewer_out.close {
            self.close_viewer();
        }
        if viewer_out.step != 0 {
            self.step_viewer(viewer_out.step);
        }
        if let Some(ids) = viewer_out.pick_apks {
            self.pick_and_install_apks(Some(ids));
        }
        if let Some((ids, src)) = viewer_out.open_apps {
            self.open_apps_dialog(ids, Some(src), ctx.clone());
        }
        if let Some(did) = viewer_out.open_files {
            self.open_files_dialog(&did, ctx.clone());
        }
        if let Some(did) = viewer_out.open_info {
            self.dialogs.info_id = Some(did);
        }
        if let Some(did) = viewer_out.open_scrcpy {
            if let Some(d) = self.manager.get(&did) {
                let (ok, m) = self.actions.launch_scrcpy(
                    d.active_addr().as_deref(),
                    &["--max-size", "1280", "--no-audio"],
                    Some(&self.manager.label_of(&d)),
                );
                self.toast(m, if ok { "" } else { "err" });
            }
        }
        if let Some(targets) = viewer_out.paste_targets {
            let txt = win32::clipboard_get_text().unwrap_or_default();
            self.paste_to_phones(&targets, &txt, false);
        }

        // ==================== MENU POPUP & HỘP THOẠI & TOAST & KÉO THẢ ====================
        self.render_popup_menu(ctx);
        self.render_all_dialogs(ctx);
        self.render_toasts_and_tasks(ctx);
        self.handle_drag_and_drop(ctx, focus_hides_grid);

        // Tiến kịch bản CP_SELFTEST nếu đang bật
        self.drive_selftest(ctx);
    }
}

impl ControlPhoneApp {
    fn render_filter_row(
        &mut self,
        ui: &mut egui::Ui,
        key: &str,
        ic: &str,
        label: &str,
        count: usize,
        select_btn: bool,
        group_name: Option<String>,
    ) {
        let active = self.filter == key;
        let bg = if active {
            self.palette.accent_soft
        } else {
            self.palette.bg2
        };
        let frame = Frame::NONE
            .fill(bg)
            .corner_radius(CornerRadius::same(7))
            .inner_margin(Margin::symmetric(8, 5));
        let mut clicked_row = false;
        let mut child_btn_clicked = false;
        let mut child_btn_hovered = false;
        let inner = frame.show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(RichText::new(icon(ic)).size(13.0).color(self.palette.muted));
                let lbl_resp = ui.add(
                    egui::Label::new(RichText::new(label).color(self.palette.text))
                        .truncate()
                        .sense(egui::Sense::click()),
                );
                if lbl_resp.clicked() {
                    clicked_row = true;
                }
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    ui.label(
                        RichText::new(count.to_string())
                            .size(11.5)
                            .color(self.palette.muted),
                    );
                    if let Some(g) = &group_name {
                        let del_btn = ui
                            .small_button(icon("x"))
                            .on_hover_text(tr!("Xoá nhóm"));
                        if del_btn.hovered() {
                            child_btn_hovered = true;
                        }
                        if del_btn.clicked() {
                            child_btn_clicked = true;
                            self.dialogs.confirm = Some(ConfirmDialog {
                                title: tr!("Xoá nhóm"),
                                message: tr!("Xoá nhóm \"{0}\"? (Không ảnh hưởng tới máy)", g),
                                ok_label: tr!("Xoá"),
                                danger: true,
                                action: ConfirmAction::DeleteGroup(g.clone()),
                            });
                        }
                    }
                    if select_btn {
                        let sel_btn = ui.small_button(tr!("chọn"));
                        if sel_btn.hovered() {
                            child_btn_hovered = true;
                        }
                        if sel_btn.clicked() {
                            child_btn_clicked = true;
                            self.selected.clear();
                            for d in self.manager.devices() {
                                if d.pending || d.solo_hidden() {
                                    continue;
                                }
                                let ok = match key {
                                    "all" => true,
                                    "usb" => d.transport().as_deref() == Some("usb"),
                                    "wifi" => d.transport().as_deref() == Some("wifi"),
                                    "bad" => !d.is_online(),
                                    "paused" => store().paused_of(&d.id),
                                    k if k.starts_with("group:") => {
                                        let gn = &k[6..];
                                        store().in_group(&d.id, gn)
                                    }
                                    _ => false,
                                };
                                if ok {
                                    self.selected.insert(d.id.clone());
                                }
                            }
                            self.toast(tr!("Đã chọn {0} máy", self.selected.len()), "");
                        }
                    }
                });
            });
        });
        let row_rect = inner.response.rect;
        let row_hovered = !child_btn_hovered && ui.rect_contains_pointer(row_rect);
        if row_hovered {
            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
        }
        let bg_clicked = row_hovered && ui.input(|i| i.pointer.primary_clicked());
        if !child_btn_clicked && (clicked_row || bg_clicked) {
            self.filter = key.to_string();
            store().ui.write().filter = self.filter.clone();
            store().save_ui();
        }
    }

    fn render_action_bar(&mut self, ui: &mut egui::Ui) {
        ui.horizontal_wrapped(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(4.0, 4.0);
            ui.label(
                RichText::new(tr!("Áp dụng cho {0} máy:", self.selected.len()))
                    .color(self.palette.muted),
            );
            ui.add_space(4.0);

            if icon_btn(ui, &self.palette, "checksq", false)
                .on_hover_text(tr!("Chọn tất cả (Ctrl+A)"))
                .clicked()
            {
                self.selected.clear();
                for d in self.manager.devices() {
                    if !d.pending && self.match_filter(&d) {
                        self.selected.insert(d.id.clone());
                    }
                }
            }
            if icon_btn(ui, &self.palette, "square", false)
                .on_hover_text(tr!("Bỏ chọn (Esc)"))
                .clicked()
            {
                self.selected.clear();
            }
            if icon_btn(ui, &self.palette, "invert", false)
                .on_hover_text(tr!("Đảo chọn"))
                .clicked()
            {
                let next: HashSet<String> = self
                    .manager
                    .devices()
                    .into_iter()
                    .filter(|d| !d.pending && self.match_filter(d) && !self.selected.contains(&d.id))
                    .map(|d| d.id.clone())
                    .collect();
                self.selected = next;
            }

            ui.separator();
            for (act, ic, tip) in [
                ("back", "back", "Quay lại"),
                ("home", "home", "Màn hình chính"),
                ("recents", "recents", "Đa nhiệm"),
                ("power", "power", "Nút nguồn"),
                ("voldown", "voldown", "Giảm âm lượng"),
                ("volup", "volup", "Tăng âm lượng"),
                ("unlock", "unlock", "Bật màn hình + vuốt mở khoá"),
                ("screenoff", "screenoff", "Tắt màn hình thật (vẫn xem được, tiết kiệm pin)"),
                ("screenon", "sun", "Bật lại màn hình thật"),
            ] {
                if icon_btn(ui, &self.palette, ic, false)
                    .on_hover_text(tr!(tip))
                    .clicked()
                {
                    let v = self.sel_online();
                    if !v.is_empty() {
                        act_targets(&v, act);
                    }
                }
            }

            ui.separator();
            if styled_btn(ui, &self.palette, Some("type"), &tr!("Văn bản"), BtnKind::Default)
                .on_hover_text(tr!("Gửi văn bản (hỗ trợ tiếng Việt)"))
                .clicked()
            {
                if !self.sel_online().is_empty() {
                    self.dialogs.text = Some(TextDialog {
                        text: String::new(),
                        press_enter: false,
                        focused: false,
                    });
                }
            }
            if styled_btn(ui, &self.palette, Some("clipboard"), &tr!("Dán"), BtnKind::Default)
                .on_hover_text(tr!("Dán clipboard máy tính vào tất cả máy đang chọn (Ctrl+V)"))
                .clicked()
            {
                let v = self.sel_online();
                if !v.is_empty() {
                    let txt = win32::clipboard_get_text().unwrap_or_default();
                    self.paste_to_phones(&v, &txt, false);
                }
            }
            if styled_btn(ui, &self.palette, Some("apps"), &tr!("Ứng dụng"), BtnKind::Default)
                .clicked()
            {
                let ids = self.sel_ids(false);
                if !ids.is_empty() {
                    self.open_apps_dialog(ids, None, ui.ctx().clone());
                }
            }
            if styled_btn(ui, &self.palette, Some("package"), &tr!("Cài APK"), BtnKind::Default)
                .clicked()
            {
                if !self.sel_ids(false).is_empty() {
                    self.pick_and_install_apks(None);
                }
            }
            if styled_btn(ui, &self.palette, Some("upload"), &tr!("Gửi tệp"), BtnKind::Default)
                .clicked()
            {
                let ids = self.sel_ids(false);
                if !ids.is_empty() {
                    self.dialogs.push = Some(PushDialog {
                        ids,
                        files: Vec::new(),
                        remote_dir: store().ui.read().push_dir.clone(),
                    });
                }
            }
            if styled_btn(ui, &self.palette, Some("link"), "URL", BtnKind::Default).clicked() {
                if !self.sel_ids(false).is_empty() {
                    self.dialogs.url = Some(UrlDialog {
                        url: String::new(),
                        focused: false,
                    });
                }
            }
            if styled_btn(ui, &self.palette, Some("terminal"), "Shell", BtnKind::Default).clicked() {
                let ids = self.sel_ids(false);
                if !ids.is_empty() {
                    let any_root = ids.iter().any(|id| {
                        self.manager
                            .get(id)
                            .map(|d| d.inner.read().root)
                            .unwrap_or(false)
                    });
                    self.dialogs.shell = Some(ShellDialog {
                        ids,
                        cmd: String::new(),
                        root: false,
                        any_root,
                        focused: false,
                    });
                }
            }
            if styled_btn(ui, &self.palette, Some("camera"), &tr!("Chụp"), BtnKind::Default)
                .on_hover_text(tr!("Chụp màn hình các máy đã chọn"))
                .clicked()
            {
                let ids = self.sel_ids(false);
                self.run_batch("screenshot", &ids, BatchParams::default(), tr!("Chụp màn hình"), false);
            }

            let conn_btn = styled_btn(ui, &self.palette, Some("wifi"), &tr!("Kết nối"), BtnKind::Default)
                .on_hover_text(tr!("Chuyển USB ↔ WiFi / LAN cho tất cả máy đang chọn"));
            if conn_btn.clicked() && !self.sel_ids(false).is_empty() {
                self.popup_menu = Some(ActivePopupMenu {
                    pos: conn_btn.rect.left_bottom(),
                    kind: PopupMenuKind::ActionConn,
                });
            }

            let more_btn = icon_btn(ui, &self.palette, "more", false).on_hover_text(tr!("Thêm"));
            if more_btn.clicked() {
                self.popup_menu = Some(ActivePopupMenu {
                    pos: more_btn.rect.left_bottom(),
                    kind: PopupMenuKind::More,
                });
            }
        });
    }

    fn open_scan_dialog(&mut self) {
        let subs = actions::local_subnets();
        let def_sub = subs
            .first()
            .map(|x| x.2.clone())
            .unwrap_or_else(|| "192.168.1".to_string());
        let note = format!(
            "{} {}\n{}",
            tr!("Máy tính:"),
            if subs.is_empty() {
                tr!("không tìm thấy mạng")
            } else {
                subs.iter()
                    .map(|(n, a, _)| format!("{n} {a}"))
                    .collect::<Vec<_>>()
                    .join(" · ")
            },
            tr!("Điện thoại cần bật ADB qua TCP (đã từng \"USB → WiFi\" hoặc root \"ADB WiFi cố định\").")
        );
        self.dialogs.scan = Some(ScanDialog {
            subnet: def_sub,
            port: "5555".to_string(),
            subnets_note: note,
            scanning: Arc::new(AtomicBool::new(false)),
            results: Arc::new(Mutex::new(None)),
        });
    }

    fn open_diag_dialog(&mut self, ctx: Context) {
        let ver = Arc::new(Mutex::new(String::new()));
        let v2 = ver.clone();
        tokio::spawn(async move {
            let (_, out) = adb::run_adb(&["version".to_string()], 10_000, None).await;
            let short = out.lines().take(2).collect::<Vec<_>>().join(" ");
            *v2.lock() = short;
            ctx.request_repaint();
        });
        self.dialogs.diag = Some(DiagDialog { adb_version: ver });
    }
}

impl ControlPhoneApp {
    fn conn_menu_items(&self, ids: &[String]) -> (Vec<String>, Vec<String>) {
        let online: Vec<_> = ids
            .iter()
            .filter_map(|id| self.manager.get(id))
            .filter(|d| !d.pending && d.active_addr().is_some() && !d.in_recovery())
            .collect();
        let usb: Vec<String> = online
            .iter()
            .filter(|d| d.transport().as_deref() == Some("usb"))
            .map(|d| d.id.clone())
            .collect();
        let net: Vec<String> = online
            .iter()
            .filter(|d| d.transport().as_deref() == Some("wifi"))
            .map(|d| d.id.clone())
            .collect();
        (usb, net)
    }

    fn render_popup_menu(&mut self, ctx: &Context) {
        let Some(active) = self.popup_menu.take() else {
            return;
        };
        let mut keep = true;
        let mut switch_to_adb_sub: Option<String> = None;
        let mut back_to_tile_main: Option<String> = None;

        let screen = ctx.screen_rect();
        let pos = Pos2::new(
            active.pos.x.clamp(8.0, (screen.max.x - 356.0).max(8.0)),
            active.pos.y.clamp(8.0, (screen.max.y - 520.0).max(8.0)),
        );
        let scroll_salt = match &active.kind {
            PopupMenuKind::WifiHistory => "popup_wifi_hist",
            PopupMenuKind::ActionConn => "popup_act_conn",
            PopupMenuKind::More => "popup_more",
            PopupMenuKind::Tile { show_adb_sub, .. } => {
                if *show_adb_sub {
                    "popup_tile_adb"
                } else {
                    "popup_tile_main"
                }
            }
        };

        let area_resp = egui::Area::new(Id::new("cp_popup_menu"))
            .order(Order::Foreground)
            .fixed_pos(pos)
            .constrain_to(screen.shrink(8.0))
            .show(ctx, |ui| {
                Frame::NONE
                    .fill(self.palette.bg3)
                    .stroke(Stroke::new(1.0_f32, self.palette.line))
                    .corner_radius(CornerRadius::same(9))
                    .inner_margin(Margin::same(5))
                    .show(ui, |ui| {
                        ui.set_max_width(340.0);
                        ScrollArea::vertical()
                            .id_salt(scroll_salt)
                            .max_height((screen.height() - pos.y - 24.0).max(240.0))
                            .show(ui, |ui| {
                                ui.spacing_mut().item_spacing.y = 2.0;
                                match &active.kind {
                                    PopupMenuKind::WifiHistory => {
                                        let hist: Vec<String> = store()
                                            .state
                                            .read()
                                            .wifi_history
                                            .iter()
                                            .rev()
                                            .take(20)
                                            .cloned()
                                            .collect();
                                        for h in hist {
                                            if menu_row(ui, &self.palette, "wifi", &h, false) {
                                                self.conn_addr = h;
                                                keep = false;
                                            }
                                        }
                                    }
                                    PopupMenuKind::ActionConn => {
                                        let ids = self.sel_ids(true);
                                        let (usb, net) = self.conn_menu_items(&ids);
                                        if !usb.is_empty() {
                                            let lbl = format!(
                                                "{}{}",
                                                tr!("USB → WiFi / LAN"),
                                                if ids.len() > 1 { tr!(" ({0} máy)", usb.len()) } else { String::new() }
                                            );
                                            if menu_row(ui, &self.palette, "wifi", &lbl, false) {
                                                self.switch_to_wifi_ask(usb);
                                                keep = false;
                                            }
                                        }
                                        if !net.is_empty() {
                                            let lbl = format!(
                                                "{}{}",
                                                tr!("WiFi / LAN → USB"),
                                                if ids.len() > 1 { tr!(" ({0} máy)", net.len()) } else { String::new() }
                                            );
                                            if menu_row(ui, &self.palette, "usb", &lbl, false) {
                                                self.switch_to_usb_ask(net);
                                                keep = false;
                                            }
                                        }
                                        ui.separator();
                                        if menu_row(ui, &self.palette, "wifi", &tr!("OTG/LAN: bật ADB qua mạng (trước khi chuyển box sang OTG)"), false) {
                                            self.lan_prep_ask();
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "shield", &tr!("ROOT: bật ADB WiFi cố định (cổng 5555)"), false) {
                                            let s = self.sel_ids(false);
                                            if !s.is_empty() {
                                                self.dialogs.confirm = Some(ConfirmDialog {
                                                    title: tr!("ADB WiFi cố định (root)"),
                                                    message: tr!("Bật ADB qua WiFi cố định (cổng 5555) trên {0} máy có root? ADB sẽ khởi động lại (mất kết nối vài giây), sau đó có thể kết nối WiFi ngay cả sau khi khởi động lại máy.", s.len()),
                                                    ok_label: tr!("Đồng ý"),
                                                    danger: false,
                                                    action: ConfirmAction::RootAdbWifi(s),
                                                });
                                            }
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "refresh", &tr!("Kết nối lại luồng hình"), false) {
                                            for id in self.sel_ids(false) {
                                                if let Some(d) = self.manager.get(&id) {
                                                    self.manager.restart_sessions(&d);
                                                }
                                            }
                                            self.toast(tr!("Đang kết nối lại…"), "");
                                            keep = false;
                                        }
                                    }
                                    PopupMenuKind::More => {
                                        if menu_row(ui, &self.palette, "tag", &tr!("Thêm vào nhóm…"), false) {
                                            let ids = self.sel_ids(false);
                                            if !ids.is_empty() {
                                                self.dialogs.group = Some(GroupDialog { ids, remove: false, name: String::new(), focused: false });
                                            }
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "tag", &tr!("Bỏ khỏi nhóm…"), false) {
                                            let ids = self.sel_ids(false);
                                            if !ids.is_empty() {
                                                self.dialogs.group = Some(GroupDialog { ids, remove: true, name: String::new(), focused: false });
                                            }
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "hash", &tr!("Đánh số lại theo thứ tự đang hiển thị"), false) {
                                            let ids: Vec<String> = self
                                                .shown_ids
                                                .iter()
                                                .filter(|id| self.manager.get(id).map(|d| !d.pending).unwrap_or(false))
                                                .cloned()
                                                .collect();
                                            if !ids.is_empty() {
                                                self.dialogs.confirm = Some(ConfirmDialog {
                                                    title: tr!("Đánh số lại"),
                                                    message: tr!("Đánh số lại {0} máy theo thứ tự đang hiển thị (1 → {1})?", ids.len(), ids.len()),
                                                    ok_label: tr!("Đồng ý"),
                                                    danger: false,
                                                    action: ConfirmAction::RenumberAll(ids),
                                                });
                                            }
                                            keep = false;
                                        }
                                        ui.separator();
                                        if menu_row(ui, &self.palette, "clipboard", &tr!("Gửi clipboard máy tính tới máy chọn"), false) {
                                            let v = self.sel_online();
                                            if !v.is_empty() {
                                                if let Some(txt) = win32::clipboard_get_text() {
                                                    for d in &v {
                                                        if let Some(s) = d.control_session() {
                                                            s.send(msg::set_clipboard(&txt, false));
                                                        }
                                                    }
                                                    self.toast(tr!("Đã gửi clipboard tới {0} máy", v.len()), "ok");
                                                } else {
                                                    self.toast(tr!("Không đọc được clipboard"), "err");
                                                }
                                            }
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "bell", &tr!("Kéo thanh thông báo"), false) {
                                            act_targets(&self.sel_online(), "notif");
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "rotate", &tr!("Xoay màn hình"), false) {
                                            act_targets(&self.sel_online(), "rotate");
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "sun", &tr!("Luôn sáng khi cắm sạc: BẬT"), false) {
                                            let ids = self.sel_ids(false);
                                            let mut p = BatchParams::default();
                                            p.bool_map.insert("on".to_string(), true);
                                            self.run_batch("stayawake", &ids, p, tr!("Luôn sáng"), false);
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "moon", &tr!("Luôn sáng khi cắm sạc: TẮT"), false) {
                                            let ids = self.sel_ids(false);
                                            let mut p = BatchParams::default();
                                            p.bool_map.insert("on".to_string(), false);
                                            self.run_batch("stayawake", &ids, p, tr!("Tắt luôn sáng"), false);
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "sun", &tr!("Độ sáng màn hình…"), false) {
                                            if !self.sel_ids(false).is_empty() {
                                                self.dialogs.brightness = Some(BrightnessDialog { value: 40 });
                                            }
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "keyboard", &tr!("Bàn phím điện thoại: TẮT (chỉ nhập từ PC)"), false) {
                                            let ids = self.sel_ids(false);
                                            self.run_batch("pckbd", &ids, BatchParams::default(), tr!("Chỉ nhập từ PC"), true);
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "keyboard", &tr!("Bàn phím điện thoại: BẬT lại"), false) {
                                            let ids = self.sel_ids(false);
                                            self.run_batch("phonekbd", &ids, BatchParams::default(), tr!("Bật lại bàn phím điện thoại"), true);
                                            keep = false;
                                        }
                                        ui.separator();
                                        let q_ids = self.sel_ids(true);
                                        let (usb, net) = self.conn_menu_items(&q_ids);
                                        if !usb.is_empty() && menu_row(ui, &self.palette, "wifi", &tr!("USB → WiFi / LAN"), false) {
                                            self.switch_to_wifi_ask(usb);
                                            keep = false;
                                        }
                                        if !net.is_empty() && menu_row(ui, &self.palette, "usb", &tr!("WiFi / LAN → USB"), false) {
                                            self.switch_to_usb_ask(net);
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "shield", &tr!("ROOT: kiểm tra quyền root"), false) {
                                            let ids = self.sel_ids(false);
                                            self.run_batch("rootcheck", &ids, BatchParams::default(), tr!("Kiểm tra root"), true);
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "key", &tr!("ROOT: cấy khoá uỷ quyền (khỏi hỏi \"Cho phép gỡ lỗi USB\")"), false) {
                                            let ids = self.sel_ids(false);
                                            self.run_batch("pushkey", &ids, BatchParams::default(), tr!("Cấy khoá uỷ quyền"), true);
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "shield", &tr!("ROOT: bật ADB WiFi cố định (cổng 5555)"), false) {
                                            let s = self.sel_ids(false);
                                            if !s.is_empty() {
                                                self.dialogs.confirm = Some(ConfirmDialog {
                                                    title: tr!("ADB WiFi cố định (root)"),
                                                    message: tr!("Bật ADB qua WiFi cố định (cổng 5555) trên {0} máy có root? ADB sẽ khởi động lại (mất kết nối vài giây), sau đó có thể kết nối WiFi ngay cả sau khi khởi động lại máy.", s.len()),
                                                    ok_label: tr!("Đồng ý"),
                                                    danger: false,
                                                    action: ConfirmAction::RootAdbWifi(s),
                                                });
                                            }
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "wifi", &tr!("OTG/LAN: bật ADB qua mạng (trước khi chuyển box sang OTG)"), false) {
                                            self.lan_prep_ask();
                                            keep = false;
                                        }
                                        ui.separator();
                                        if menu_row(ui, &self.palette, "eye", &tr!("Chỉ hiển thị các máy đã chọn"), false) {
                                            let ids = self.sel_ids(false);
                                            if !ids.is_empty() {
                                                self.set_solo(Some(ids));
                                            }
                                            keep = false;
                                        }
                                        let has_solo = store().state.read().solo.is_some();
                                        if has_solo && menu_row(ui, &self.palette, "grid", &tr!("Hiện lại tất cả máy"), false) {
                                            self.set_solo(None);
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "pause", &tr!("Tạm dừng xem các máy đã chọn"), false) {
                                            let ids = self.sel_ids(false);
                                            if !ids.is_empty() {
                                                let n = self.manager.set_paused(&ids, true);
                                                self.toast(tr!("Đã tạm dừng xem {0} máy (vẫn điều khiển được)", n), "ok");
                                            }
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "play", &tr!("Tiếp tục xem các máy đã chọn"), false) {
                                            let ids = self.sel_ids(false);
                                            if !ids.is_empty() {
                                                let n = self.manager.set_paused(&ids, false);
                                                self.toast(tr!("Đã tiếp tục xem {0} máy", n), "ok");
                                            }
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "refresh", &tr!("Kết nối lại luồng hình"), false) {
                                            for id in self.sel_ids(false) {
                                                if let Some(d) = self.manager.get(&id) {
                                                    self.manager.restart_sessions(&d);
                                                }
                                            }
                                            self.toast(tr!("Đang kết nối lại…"), "");
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "power", &tr!("Khởi động lại điện thoại…"), true) {
                                            let ids = self.sel_ids(false);
                                            if !ids.is_empty() {
                                                self.dialogs.confirm = Some(ConfirmDialog {
                                                    title: tr!("Khởi động lại"),
                                                    message: tr!("Khởi động lại {0} máy?", ids.len()),
                                                    ok_label: tr!("Khởi động lại"),
                                                    danger: true,
                                                    action: ConfirmAction::Reboot(ids),
                                                });
                                            }
                                            keep = false;
                                        }
                                    }
                                    PopupMenuKind::Tile { dev_id, show_adb_sub } => {
                                        let Some(d) = self.manager.get(dev_id) else {
                                            keep = false;
                                            return;
                                        };
                                        if d.pending {
                                            let di = d.inner.read();
                                            let txt = if !di.error.is_empty() { &di.error } else { &di.status };
                                            ui.label(RichText::new(tr!(txt)).color(self.palette.muted));
                                            return;
                                        }
                                        let one = vec![d.id.clone()];
                                        if d.in_recovery() {
                                            if menu_row(ui, &self.palette, "maximize", &tr!("Phóng to #{0}", d.num()), false) {
                                                self.open_viewer(&d.id);
                                                keep = false;
                                            }
                                            if menu_row(ui, &self.palette, "unlock", &tr!("TWRP: vuốt mở khoá màn hình"), false) {
                                                act_targets(&[d.clone()], "unlock");
                                                keep = false;
                                            }
                                            if menu_row(ui, &self.palette, "terminal", &tr!("Lệnh tuỳ chỉnh…"), false) {
                                                self.dialogs.shell = Some(ShellDialog { ids: one.clone(), cmd: String::new(), root: false, any_root: false, focused: false });
                                                keep = false;
                                            }
                                            if menu_row(ui, &self.palette, "type", &tr!("Đổi tên…"), false) {
                                                self.dialogs.prompt = Some(PromptDialog {
                                                    title: tr!("Đổi tên máy"),
                                                    label: tr!("Tên hiển thị cho #{0} ({1})", d.num(), d.inner.read().model),
                                                    value: d.label(),
                                                    hint: d.inner.read().model.clone(),
                                                    action: PromptAction::RenameDevice(d.id.clone()),
                                                    focused: false,
                                                });
                                                keep = false;
                                            }
                                            ui.separator();
                                            if menu_row(ui, &self.palette, "refresh", &tr!("Kết nối lại luồng hình"), false) {
                                                self.manager.restart_sessions(&d);
                                                keep = false;
                                            }
                                            if menu_row(ui, &self.palette, "refresh", &tr!("Khởi động lại vào Recovery"), false) {
                                                self.run_batch("rebootrecovery", &one, BatchParams::default(), tr!("Khởi động vào Recovery"), false);
                                                keep = false;
                                            }
                                            if menu_row(ui, &self.palette, "power", &tr!("Khởi động lại vào Android"), true) {
                                                self.dialogs.confirm = Some(ConfirmDialog {
                                                    title: tr!("Khởi động lại"),
                                                    message: tr!("Khởi động lại máy \"{0}\"?", d.display_name()),
                                                    ok_label: tr!("Khởi động lại"),
                                                    danger: true,
                                                    action: ConfirmAction::Reboot(one),
                                                });
                                                keep = false;
                                            }
                                            return;
                                        }

                                        let ids = self.menu_targets(&d);
                                        let n_suf = if ids.len() > 1 {
                                            tr!(" ({0} máy)", ids.len())
                                        } else {
                                            String::new()
                                        };

                                        if *show_adb_sub {
                                            if menu_row(ui, &self.palette, "back", &tr!("Quay lại"), false) {
                                                back_to_tile_main = Some(d.id.clone());
                                            }
                                            ui.separator();
                                            for p_opt in ADB_PRESETS {
                                                let Some(p) = p_opt else {
                                                    ui.separator();
                                                    continue;
                                                };
                                                if menu_row(ui, &self.palette, p.icon, &tr!(p.label), false) {
                                                    if let Some(cfm) = p.confirm {
                                                        self.dialogs.confirm = Some(ConfirmDialog {
                                                            title: tr!(p.label),
                                                            message: format!("{}\n{}", tr!(cfm), tr!("Thực hiện trên {0} máy?", ids.len())),
                                                            ok_label: tr!("Thực hiện"),
                                                            danger: true,
                                                            action: ConfirmAction::AdbPreset {
                                                                ids: ids.clone(),
                                                                label: tr!(p.label),
                                                                cmd: p.cmd.to_string(),
                                                                show: p.show_results,
                                                            },
                                                        });
                                                    } else {
                                                        let mut bp = BatchParams::default();
                                                        bp.str_map.insert("cmd".to_string(), p.cmd.to_string());
                                                        let title = format!(
                                                            "{}{}",
                                                            tr!(p.label),
                                                            if ids.len() > 1 { tr!(" — {0} máy", ids.len()) } else { String::new() }
                                                        );
                                                        self.run_batch("shell", &ids, bp, title, p.show_results);
                                                    }
                                                    keep = false;
                                                }
                                            }
                                            ui.separator();
                                            if menu_row(ui, &self.palette, "terminal", &tr!("Lệnh tuỳ chỉnh…"), false) {
                                                let any_root = ids.iter().any(|id| self.manager.get(id).map(|x| x.inner.read().root).unwrap_or(false));
                                                self.dialogs.shell = Some(ShellDialog { ids: ids.clone(), cmd: String::new(), root: false, any_root, focused: false });
                                                keep = false;
                                            }
                                            if menu_row(ui, &self.palette, "power", &tr!("Khởi động lại máy…"), true) {
                                                self.dialogs.confirm = Some(ConfirmDialog {
                                                    title: tr!("Khởi động lại"),
                                                    message: tr!("Khởi động lại {0} máy?", ids.len()),
                                                    ok_label: tr!("Khởi động lại"),
                                                    danger: true,
                                                    action: ConfirmAction::Reboot(ids.clone()),
                                                });
                                                keep = false;
                                            }
                                            return;
                                        }

                                        if menu_row(ui, &self.palette, "maximize", &tr!("Phóng to #{0}", d.num()), false) {
                                            self.open_viewer(&d.id);
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "package", &format!("{}{n_suf}…", tr!("Cài APK")), false) {
                                            self.pick_and_install_apks(Some(ids.clone()));
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "upload", &format!("{}{n_suf}…", tr!("Nhập tệp vào máy")), false) {
                                            self.dialogs.push = Some(PushDialog {
                                                ids: ids.clone(),
                                                files: Vec::new(),
                                                remote_dir: store().ui.read().push_dir.clone(),
                                            });
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "download", &tr!("Xuất tệp ra máy tính…"), false) {
                                            self.open_files_dialog(&d.id, ctx.clone());
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "terminal", &format!("{}{n_suf}  ▸", tr!("Lệnh ADB")), false) {
                                            switch_to_adb_sub = Some(d.id.clone());
                                        }
                                        if menu_row(ui, &self.palette, "wifi", &format!("{}{n_suf}", tr!("Mở cài đặt mạng")), false) {
                                            let mut bp = BatchParams::default();
                                            bp.str_map.insert("cmd".to_string(), "am start -a android.settings.WIRELESS_SETTINGS 2>&1 | tail -1".to_string());
                                            self.run_batch("shell", &ids, bp, format!("{}{n_suf}", tr!("Cài đặt mạng")), false);
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "settings", &format!("{}{n_suf}", tr!("Mở Cài đặt")), false) {
                                            let mut bp = BatchParams::default();
                                            bp.str_map.insert("cmd".to_string(), "am start -a android.settings.SETTINGS 2>&1 | tail -1".to_string());
                                            self.run_batch("shell", &ids, bp, format!("{}{n_suf}", tr!("Cài đặt")), false);
                                            keep = false;
                                        }
                                        if d.paused() {
                                            if menu_row(ui, &self.palette, "play", &format!("{}{n_suf}", tr!("Tiếp tục xem")), false) {
                                                let c = self.manager.set_paused(&ids, false);
                                                self.toast(tr!("Đã tiếp tục xem {0} máy", c), "ok");
                                                keep = false;
                                            }
                                        } else if menu_row(ui, &self.palette, "pause", &format!("{}{n_suf}", tr!("Tạm dừng xem")), false) {
                                            let c = self.manager.set_paused(&ids, true);
                                            self.toast(tr!("Đã tạm dừng xem {0} máy (vẫn điều khiển được)", c), "ok");
                                            keep = false;
                                        }
                                        if d.pc_keyboard_on() {
                                            if menu_row(ui, &self.palette, "keyboard", &format!("{}{n_suf}", tr!("Bàn phím điện thoại: BẬT lại")), false) {
                                                self.run_batch("phonekbd", &ids, BatchParams::default(), tr!("Bật lại bàn phím điện thoại"), true);
                                                keep = false;
                                            }
                                        } else if menu_row(ui, &self.palette, "keyboard", &format!("{}{n_suf}", tr!("Bàn phím điện thoại: TẮT (chỉ nhập từ PC)")), false) {
                                            self.run_batch("pckbd", &ids, BatchParams::default(), tr!("Chỉ nhập từ PC"), true);
                                            keep = false;
                                        }
                                        let solo_lbl = if ids.len() > 1 {
                                            tr!("Chỉ hiển thị nhóm này ({0} máy)", ids.len())
                                        } else {
                                            tr!("Chỉ hiển thị máy này")
                                        };
                                        if menu_row(ui, &self.palette, "eye", &solo_lbl, false) {
                                            self.set_solo(Some(ids.clone()));
                                            keep = false;
                                        }
                                        let has_solo = store().state.read().solo.is_some();
                                        if has_solo && menu_row(ui, &self.palette, "grid", &tr!("Hiện lại tất cả máy"), false) {
                                            self.set_solo(None);
                                            keep = false;
                                        }
                                        ui.separator();
                                        if menu_row(ui, &self.palette, "type", &tr!("Đổi tên…"), false) {
                                            self.dialogs.prompt = Some(PromptDialog {
                                                title: tr!("Đổi tên máy"),
                                                label: tr!("Tên hiển thị cho #{0} ({1})", d.num(), d.inner.read().model),
                                                value: d.label(),
                                                hint: d.inner.read().model.clone(),
                                                action: PromptAction::RenameDevice(d.id.clone()),
                                                focused: false,
                                            });
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "hash", &tr!("Đổi số thứ tự…"), false) {
                                            self.dialogs.prompt = Some(PromptDialog {
                                                title: tr!("Đổi số thứ tự"),
                                                label: tr!("Số thứ tự mới"),
                                                value: d.num().to_string(),
                                                hint: String::new(),
                                                action: PromptAction::RenumberDevice(d.id.clone()),
                                                focused: false,
                                            });
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "tag", &tr!("Thêm vào nhóm…"), false) {
                                            self.dialogs.group = Some(GroupDialog { ids: one.clone(), remove: false, name: String::new(), focused: false });
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "apps", &tr!("Ứng dụng…"), false) {
                                            self.open_apps_dialog(one.clone(), Some(d.id.clone()), ctx.clone());
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "info", &tr!("Thông tin"), false) {
                                            self.dialogs.info_id = Some(d.id.clone());
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "camera", &tr!("Xem ảnh chụp màn hình"), false) {
                                            spawn_save_shot(self.manager.clone(), d.clone(), true, self.shot_busy.clone());
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "monitor", &tr!("Mở bằng scrcpy gốc"), false) {
                                            let (ok, m) = self.actions.launch_scrcpy(
                                                d.active_addr().as_deref(),
                                                &["--max-size", "1280", "--no-audio"],
                                                Some(&self.manager.label_of(&d)),
                                            );
                                            self.toast(m, if ok { "" } else { "err" });
                                            keep = false;
                                        }
                                        ui.separator();
                                        let ct = self.conn_targets(&d);
                                        let (usb, net) = self.conn_menu_items(&ct);
                                        if !usb.is_empty() {
                                            let l = format!(
                                                "{}{}",
                                                tr!("USB → WiFi / LAN"),
                                                if ct.len() > 1 { tr!(" ({0} máy)", usb.len()) } else { String::new() }
                                            );
                                            if menu_row(ui, &self.palette, "wifi", &l, false) {
                                                self.switch_to_wifi_ask(usb);
                                                keep = false;
                                            }
                                        }
                                        if !net.is_empty() {
                                            let l = format!(
                                                "{}{}",
                                                tr!("WiFi / LAN → USB"),
                                                if ct.len() > 1 { tr!(" ({0} máy)", net.len()) } else { String::new() }
                                            );
                                            if menu_row(ui, &self.palette, "usb", &l, false) {
                                                self.switch_to_usb_ask(net);
                                                keep = false;
                                            }
                                        }
                                        if menu_row(ui, &self.palette, "refresh", &tr!("Kết nối lại luồng hình"), false) {
                                            self.manager.restart_sessions(&d);
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "power", &tr!("Khởi động lại máy"), true) {
                                            self.dialogs.confirm = Some(ConfirmDialog {
                                                title: tr!("Khởi động lại"),
                                                message: tr!("Khởi động lại máy \"{0}\"?", d.display_name()),
                                                ok_label: tr!("Khởi động lại"),
                                                danger: true,
                                                action: ConfirmAction::Reboot(one.clone()),
                                            });
                                            keep = false;
                                        }
                                        if menu_row(ui, &self.palette, "refresh", &tr!("Khởi động vào Recovery (TWRP)"), true) {
                                            self.dialogs.confirm = Some(ConfirmDialog {
                                                title: tr!("Khởi động vào Recovery"),
                                                message: tr!("Khởi động máy \"{0}\" vào Recovery (TWRP)? ControlPhone sẽ hiện màn hình recovery và điều khiển được; muốn quay lại thì chọn \"Khởi động lại vào Android\".", d.display_name()),
                                                ok_label: tr!("Vào Recovery"),
                                                danger: true,
                                                action: ConfirmAction::RebootRecovery(d.id.clone()),
                                            });
                                            keep = false;
                                        }
                                    }
                                }
                            });
                    });
            });

        // Đóng menu khi click ra ngoài vùng menu
        if ctx.input(|i| i.pointer.any_pressed()) {
            if let Some(p) = ctx.input(|i| i.pointer.interact_pos()) {
                if !area_resp.response.rect.contains(p) {
                    keep = false;
                }
            }
        }

        if let Some(did) = switch_to_adb_sub {
            self.popup_menu = Some(ActivePopupMenu {
                pos: active.pos,
                kind: PopupMenuKind::Tile {
                    dev_id: did,
                    show_adb_sub: true,
                },
            });
        } else if let Some(did) = back_to_tile_main {
            self.popup_menu = Some(ActivePopupMenu {
                pos: active.pos,
                kind: PopupMenuKind::Tile {
                    dev_id: did,
                    show_adb_sub: false,
                },
            });
        } else if keep {
            self.popup_menu = Some(active);
        }
    }
}

impl ControlPhoneApp {
    fn group_apply(&mut self, ids: &[String], name: &str, remove: bool) {
        let mut st = store().state.write();
        if !remove && !st.groups.iter().any(|g| g == name) {
            st.groups.push(name.to_string());
        }
        for id in ids {
            if let Some(m) = st.devices.get_mut(id) {
                m.groups.retain(|g| g != name);
                if !remove {
                    m.groups.push(name.to_string());
                }
            } else if !remove {
                drop(st);
                let _ = store().meta(id);
                st = store().state.write();
                if let Some(m) = st.devices.get_mut(id) {
                    m.groups.push(name.to_string());
                }
            }
        }
        drop(st);
        store().save();
    }

    fn execute_confirm(&mut self, act: ConfirmAction, ctx: &Context) {
        match act {
            ConfirmAction::RestartAdb => {
                let mgr = self.manager.clone();
                tokio::spawn(async move {
                    adb::restart_server().await;
                    mgr.toast(tr!("ADB đã khởi động lại"), false);
                });
            }
            ConfirmAction::DeleteGroup(g) => {
                {
                    let mut st = store().state.write();
                    st.groups.retain(|x| x != &g);
                    for m in st.devices.values_mut() {
                        m.groups.retain(|x| x != &g);
                    }
                }
                store().save();
                if self.filter == format!("group:{g}") {
                    self.filter = "all".to_string();
                    store().ui.write().filter = "all".to_string();
                    store().save_ui();
                }
            }
            ConfirmAction::AddSelectedToNewGroup(g) => {
                let ids: Vec<String> = self.selected.iter().cloned().collect();
                self.group_apply(&ids, &g, false);
            }
            ConfirmAction::RenumberAll(ids) => {
                {
                    let mut st = store().state.write();
                    let mut n = 1i32;
                    for id in &ids {
                        st.devices.entry(id.clone()).or_default().num = n;
                        n += 1;
                    }
                    let mx = st.devices.values().map(|m| m.num).max().unwrap_or(0);
                    st.next_num = n.max(mx + 1);
                }
                store().save();
                self.toast(tr!("Đã đánh số lại"), "ok");
            }
            ConfirmAction::Reboot(ids) => {
                self.run_batch("reboot", &ids, BatchParams::default(), tr!("Khởi động lại"), false);
            }
            ConfirmAction::RebootRecovery(id) => {
                self.run_batch(
                    "rebootrecovery",
                    &[id],
                    BatchParams::default(),
                    tr!("Khởi động vào Recovery"),
                    false,
                );
            }
            ConfirmAction::ToWifi(ids) => {
                self.run_batch("tcpip", &ids, BatchParams::default(), "USB → WiFi / LAN".to_string(), true);
            }
            ConfirmAction::ToUsb(ids) => {
                self.run_batch("tousb", &ids, BatchParams::default(), "WiFi / LAN → USB".to_string(), true);
            }
            ConfirmAction::LanPrep(ids) => {
                if !store().state.read().settings.lan_auto {
                    store().state.write().settings.lan_auto = true;
                    store().save();
                    self.toast(tr!("Đã bật chế độ OTG/LAN: tự tìm máy trong mạng LAN"), "ok");
                }
                self.run_batch("lanprep", &ids, BatchParams::default(), tr!("OTG/LAN: bật ADB qua mạng"), true);
            }
            ConfirmAction::RootAdbWifi(ids) => {
                self.run_batch("rootadbwifi", &ids, BatchParams::default(), tr!("ADB WiFi cố định"), true);
            }
            ConfirmAction::AdbPreset {
                ids,
                label,
                cmd,
                show,
            } => {
                let mut bp = BatchParams::default();
                bp.str_map.insert("cmd".to_string(), cmd);
                let title = format!(
                    "{label}{}",
                    if ids.len() > 1 { tr!(" — {0} máy", ids.len()) } else { String::new() }
                );
                self.run_batch("shell", &ids, bp, title, show);
            }
            ConfirmAction::UninstallPkg { ids, pkg } => {
                let mut bp = BatchParams::default();
                bp.str_map.insert("pkg".to_string(), pkg.clone());
                self.run_batch("uninstall", &ids, bp, format!("{} {pkg}", tr!("Gỡ")), true);
                if let Some(ad) = &mut self.dialogs.apps {
                    if let Ok(list) = ad.apps.lock().as_mut() {
                        list.retain(|x| x != &pkg);
                    }
                }
            }
            ConfirmAction::ClearPkg { ids, pkg } => {
                let mut bp = BatchParams::default();
                bp.str_map.insert("pkg".to_string(), pkg.clone());
                self.run_batch("clearapp", &ids, bp, format!("{} {pkg}", tr!("Xoá dữ liệu")), true);
            }
            ConfirmAction::DeleteRemoteFile {
                addr,
                full_path,
                reload_dir,
            } => {
                let mgr = self.manager.clone();
                let ctx2 = ctx.clone();
                let fd_ref = self.dialogs.files.as_ref().map(|f| {
                    (
                        f.addr.clone(),
                        f.current_dir.clone(),
                        f.items.clone(),
                        f.loading.clone(),
                    )
                });
                tokio::spawn(async move {
                    match actions::delete_path(&addr, &full_path).await {
                        Ok(_) => {
                            if let Some((a2, cur, items, loading)) = fd_ref {
                                loading.store(true, Ordering::Release);
                                if let Ok((np, list)) = actions::list_files(&a2, &reload_dir).await {
                                    *cur.lock() = np;
                                    *items.lock() = Ok(list);
                                }
                                loading.store(false, Ordering::Release);
                            }
                        }
                        Err(e) => mgr.toast(e, true),
                    }
                    ctx2.request_repaint();
                });
            }
            ConfirmAction::ReleaseOtherAdb { port, count } => {
                let mgr = self.manager.clone();
                let holder = self.other_adb.clone();
                let ctx2 = ctx.clone();
                tokio::spawn(async move {
                    let ok = adb::kill_server_on_port(port).await;
                    mgr.toast(
                        if ok {
                            tr!("Đã giải phóng {0} máy — ControlPhone sẽ nhận trong vài giây", count)
                        } else {
                            tr!("Không tắt được adb server ở cổng {0}", port)
                        },
                        !ok,
                    );
                    *holder.lock() = adb::find_other_servers().await;
                    ctx2.request_repaint();
                });
            }
            ConfirmAction::ImportOldData(dir) => match import_and_reload_data(&dir, &self.manager) {
                Ok(()) => {
                    self.dialogs.settings = None;
                    self.toast(tr!("Đã nhập dữ liệu từ bản cũ"), "ok");
                }
                Err(e) => self.toast(e, "err"),
            },
        }
    }

    fn execute_prompt(&mut self, act: PromptAction, raw_val: String) {
        let val = raw_val.trim().to_string();
        match act {
            PromptAction::NewGroup => {
                if val.is_empty() {
                    return;
                }
                let name: String = val.chars().take(30).collect();
                {
                    let mut st = store().state.write();
                    if !st.groups.contains(&name) {
                        st.groups.push(name.clone());
                    }
                }
                store().save();
                if !self.selected.is_empty() {
                    self.dialogs.confirm = Some(ConfirmDialog {
                        title: tr!("Thêm máy"),
                        message: tr!("Thêm {0} máy đang chọn vào nhóm \"{1}\"?", self.selected.len(), name),
                        ok_label: tr!("Thêm"),
                        danger: false,
                        action: ConfirmAction::AddSelectedToNewGroup(name),
                    });
                }
            }
            PromptAction::RenameDevice(id) => {
                let cut: String = val.chars().take(40).collect();
                store().update_meta(&id, |m| m.label = cut);
            }
            PromptAction::RenumberDevice(id) => {
                let Ok(n) = val.parse::<i32>() else {
                    self.toast(tr!("Số không hợp lệ"), "err");
                    return;
                };
                if n <= 0 {
                    self.toast(tr!("Số không hợp lệ"), "err");
                    return;
                }
                let old_num = store().meta(&id).num;
                {
                    let mut st = store().state.write();
                    for (other_id, m) in st.devices.iter_mut() {
                        if other_id != &id && m.num == n {
                            m.num = old_num;
                        }
                    }
                    st.devices.entry(id).or_default().num = n;
                    st.next_num = st.next_num.max(n + 1);
                }
                store().save();
            }
        }
    }

    fn render_all_dialogs(&mut self, ctx: &Context) {
        // 1) Confirm
        if let Some(cfm) = self.dialogs.confirm.take() {
            let mut open = true;
            let mut confirmed = false;
            let mut cancelled = false;
            egui::Window::new(&cfm.title)
                .id(Id::new("dlg_confirm"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .default_width(480.0)
                .show(ctx, |ui| {
                    ui.label(&cfm.message);
                    ui.add_space(14.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let k = if cfm.danger {
                            BtnKind::DangerFill
                        } else {
                            BtnKind::Primary
                        };
                        if styled_btn(ui, &self.palette, None, &cfm.ok_label, k).clicked() {
                            confirmed = true;
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Huỷ"), BtnKind::Default).clicked() {
                            cancelled = true;
                        }
                    });
                });
            if confirmed {
                self.execute_confirm(cfm.action, ctx);
            } else if open && !cancelled {
                self.dialogs.confirm = Some(cfm);
            }
        }

        // 2) Prompt
        if let Some(mut pr) = self.dialogs.prompt.take() {
            let mut open = true;
            let mut saved = false;
            let mut cancelled = false;
            egui::Window::new(&pr.title)
                .id(Id::new("dlg_prompt"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .default_width(460.0)
                .show(ctx, |ui| {
                    field_label(ui, &self.palette, &pr.label);
                    let mut te_out = TextEdit::singleline(&mut pr.value)
                        .hint_text(&pr.hint)
                        .desired_width(f32::INFINITY)
                        .show(ui);
                    if !pr.focused {
                        te_out.response.request_focus();
                        let end = pr.value.chars().count();
                        te_out
                            .state
                            .cursor
                            .set_char_range(Some(egui::text::CCursorRange::two(
                                egui::text::CCursor::new(0),
                                egui::text::CCursor::new(end),
                            )));
                        te_out.state.store(ctx, te_out.response.id);
                        pr.focused = true;
                    }
                    if te_out.response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                        saved = true;
                    }
                    ui.add_space(12.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if styled_btn(ui, &self.palette, None, &tr!("Lưu"), BtnKind::Primary).clicked() {
                            saved = true;
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Huỷ"), BtnKind::Default).clicked() {
                            cancelled = true;
                        }
                    });
                });
            if saved {
                self.execute_prompt(pr.action, pr.value);
            } else if open && !cancelled {
                self.dialogs.prompt = Some(pr);
            }
        }

        // 3) DlgText
        if let Some(mut d) = self.dialogs.text.take() {
            let mut open = true;
            let mut close_btn = false;
            let cnt = self.sel_online().len();
            egui::Window::new(tr!("Gửi văn bản tới {0} máy", cnt))
                .id(Id::new("dlg_text"))
                .open(&mut open)
                .collapsible(false)
                .default_width(520.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    field_label(
                        ui,
                        &self.palette,
                        &tr!("Nội dung (hỗ trợ tiếng Việt, emoji). Hãy chạm vào ô nhập trên điện thoại trước."),
                    );
                    let te = ui.add(
                        TextEdit::multiline(&mut d.text)
                            .desired_rows(4)
                            .desired_width(f32::INFINITY),
                    );
                    if !d.focused {
                        te.request_focus();
                        d.focused = true;
                    }
                    ui.checkbox(&mut d.press_enter, tr!("Nhấn Enter sau khi gửi"));
                    note_box(
                        ui,
                        &self.palette,
                        &tr!("Văn bản được dán qua clipboard nên gõ được mọi ký tự có dấu."),
                    );
                    ui.add_space(8.0);
                    let ctrl_enter =
                        ui.input(|i| i.modifiers.ctrl && i.key_pressed(Key::Enter));
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if (styled_btn(ui, &self.palette, Some("type"), &tr!("Gửi"), BtnKind::Primary).clicked()
                            || ctrl_enter)
                            && !d.text.is_empty()
                        {
                            let t = self.sel_online();
                            self.paste_to_phones(&t, &d.text, d.press_enter);
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Đóng"), BtnKind::Default).clicked() {
                            close_btn = true;
                        }
                    });
                });
            if open && !close_btn {
                self.dialogs.text = Some(d);
            }
        }

        // 4) DlgUrl
        if let Some(mut d) = self.dialogs.url.take() {
            let mut open = true;
            let mut done = false;
            let cnt = self.sel_ids(true).len();
            egui::Window::new(tr!("Mở URL trên {0} máy", cnt))
                .id(Id::new("dlg_url"))
                .open(&mut open)
                .collapsible(false)
                .default_width(500.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    field_label(ui, &self.palette, &tr!("Đường dẫn"));
                    let te = ui.add(
                        TextEdit::singleline(&mut d.url)
                            .hint_text("https://...")
                            .desired_width(f32::INFINITY),
                    );
                    if !d.focused {
                        te.request_focus();
                        d.focused = true;
                    }
                    let enter = te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if (styled_btn(ui, &self.palette, None, &tr!("Mở"), BtnKind::Primary).clicked() || enter)
                            && !d.url.trim().is_empty()
                        {
                            let mut u = d.url.trim().to_string();
                            if !u.contains("://") {
                                u = format!("https://{u}");
                            }
                            let ids = self.sel_ids(false);
                            let mut bp = BatchParams::default();
                            bp.str_map.insert("url".to_string(), u);
                            self.run_batch("url", &ids, bp, tr!("Mở URL"), false);
                            done = true;
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Huỷ"), BtnKind::Default).clicked() {
                            done = true;
                        }
                    });
                });
            if open && !done {
                self.dialogs.url = Some(d);
            }
        }

        // 5) DlgShell
        if let Some(mut d) = self.dialogs.shell.take() {
            let mut open = true;
            let mut done = false;
            egui::Window::new(tr!("ADB shell trên {0} máy", d.ids.len()))
                .id(Id::new("dlg_shell"))
                .open(&mut open)
                .collapsible(false)
                .default_width(560.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    field_label(ui, &self.palette, &tr!("Lệnh"));
                    let hist = store().ui.read().shell_hist.clone();
                    let mut enter = false;
                    ui.horizontal(|ui| {
                        let te = ui.add(
                            TextEdit::singleline(&mut d.cmd)
                                .hint_text(tr!("vd: getprop ro.build.version.release"))
                                .desired_width((ui.available_width() - 42.0).max(100.0)),
                        );
                        if !d.focused {
                            te.request_focus();
                            d.focused = true;
                        }
                        if te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)) {
                            enter = true;
                        }
                        egui::ComboBox::from_id_salt("shell_hist_cb")
                            .width(34.0)
                            .selected_text(icon("more"))
                            .show_ui(ui, |ui| {
                                for h in &hist {
                                    let short: String = if h.chars().count() > 80 {
                                        format!("{}…", h.chars().take(80).collect::<String>())
                                    } else {
                                        h.clone()
                                    };
                                    if ui.selectable_label(false, short).clicked() {
                                        d.cmd = h.clone();
                                    }
                                }
                            });
                    });
                    let root_lbl = format!(
                        "{}{}",
                        tr!("Chạy với quyền root (su -c)"),
                        if d.any_root {
                            String::new()
                        } else {
                            format!(" {}", tr!("— không có máy root"))
                        }
                    );
                    ui.add_enabled(d.any_root, egui::Checkbox::new(&mut d.root, root_lbl));
                    note_box(
                        ui,
                        &self.palette,
                        &tr!("Kết quả của từng máy sẽ hiện ra khi chạy xong."),
                    );
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if (styled_btn(ui, &self.palette, Some("terminal"), &tr!("Chạy"), BtnKind::Primary).clicked()
                            || enter)
                            && !d.cmd.trim().is_empty()
                        {
                            let cmd = d.cmd.trim().to_string();
                            {
                                let mut u = store().ui.write();
                                u.shell_hist.retain(|x| x != &cmd);
                                u.shell_hist.insert(0, cmd.clone());
                                u.shell_hist.truncate(30);
                            }
                            store().save_ui();
                            let mut bp = BatchParams::default();
                            bp.str_map.insert("cmd".to_string(), cmd.clone());
                            bp.bool_map.insert("root".to_string(), d.root);
                            let short: String = cmd.chars().take(40).collect();
                            self.run_batch("shell", &d.ids, bp, format!("Shell: {short}"), true);
                            done = true;
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Huỷ"), BtnKind::Default).clicked() {
                            done = true;
                        }
                    });
                });
            if open && !done {
                self.dialogs.shell = Some(d);
            }
        }

        // 6) DlgBrightness
        if let Some(mut d) = self.dialogs.brightness.take() {
            let mut open = true;
            let mut done = false;
            let cnt = self.sel_ids(true).len();
            egui::Window::new(tr!("Độ sáng ({0} máy)", cnt))
                .id(Id::new("dlg_brightness"))
                .open(&mut open)
                .collapsible(false)
                .default_width(480.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    field_label(
                        ui,
                        &self.palette,
                        &tr!("Mức sáng (0–255). Mức thấp giúp tiết kiệm pin khi treo máy."),
                    );
                    ui.add(egui::Slider::new(&mut d.value, 0..=255));
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if styled_btn(ui, &self.palette, None, &tr!("Áp dụng"), BtnKind::Primary).clicked() {
                            let ids = self.sel_ids(false);
                            let mut bp = BatchParams::default();
                            bp.str_map.insert("value".to_string(), d.value.to_string());
                            self.run_batch("brightness", &ids, bp, tr!("Độ sáng"), false);
                            done = true;
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Huỷ"), BtnKind::Default).clicked() {
                            done = true;
                        }
                    });
                });
            if open && !done {
                self.dialogs.brightness = Some(d);
            }
        }

        // 7) DlgPush
        if let Some(mut d) = self.dialogs.push.take() {
            let mut open = true;
            let mut done = false;
            egui::Window::new(tr!("Gửi tệp tới {0} máy", d.ids.len()))
                .id(Id::new("dlg_push"))
                .open(&mut open)
                .collapsible(false)
                .default_width(540.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    field_label(ui, &self.palette, &tr!("Tệp"));
                    ui.horizontal_wrapped(|ui| {
                        if styled_btn(ui, &self.palette, Some("file"), &tr!("Chọn tệp…"), BtnKind::Default).clicked() {
                            if let Some(picked) = rfd::FileDialog::new().pick_files() {
                                d.files = picked;
                            }
                        }
                        let desc = if d.files.is_empty() {
                            tr!("chưa chọn")
                        } else {
                            d.files
                                .iter()
                                .map(|f| {
                                    let sz = f.metadata().map(|m| m.len()).unwrap_or(0);
                                    let nm = f.file_name().and_then(|n| n.to_str()).unwrap_or("file");
                                    format!("{nm} ({})", fmt_size(sz))
                                })
                                .collect::<Vec<_>>()
                                .join(", ")
                        };
                        ui.label(RichText::new(desc).color(self.palette.muted));
                    });
                    ui.add_space(6.0);
                    field_label(ui, &self.palette, &tr!("Thư mục trên điện thoại"));
                    ui.add(TextEdit::singleline(&mut d.remote_dir).desired_width(f32::INFINITY));
                    note_box(
                        ui,
                        &self.palette,
                        &tr!("Mẹo: kéo thả tệp bất kỳ vào cửa sổ để gửi nhanh (tệp .apk sẽ được cài đặt)."),
                    );
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if styled_btn(ui, &self.palette, Some("upload"), &tr!("Gửi"), BtnKind::Primary).clicked() {
                            if d.files.is_empty() {
                                self.toast(tr!("Chưa chọn tệp"), "err");
                            } else {
                                let mut dd = d.remote_dir.trim().to_string();
                                if dd.is_empty() {
                                    dd = "/sdcard/Download/".to_string();
                                }
                                store().ui.write().push_dir = dd.clone();
                                store().save_ui();
                                for f in &d.files {
                                    let nm = f
                                        .file_name()
                                        .and_then(|n| n.to_str())
                                        .unwrap_or("file")
                                        .to_string();
                                    let mut bp = BatchParams::default();
                                    bp.str_map.insert("file".to_string(), f.to_string_lossy().into_owned());
                                    bp.str_map.insert("dir".to_string(), dd.clone());
                                    bp.str_map.insert("name".to_string(), nm.clone());
                                    self.run_batch("push", &d.ids, bp, tr!("Gửi {0}", nm), false);
                                }
                                done = true;
                            }
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Huỷ"), BtnKind::Default).clicked() {
                            done = true;
                        }
                    });
                });
            if open && !done {
                self.dialogs.push = Some(d);
            }
        }

        // 8) DlgGroup
        if let Some(mut d) = self.dialogs.group.take() {
            let mut open = true;
            let mut done = false;
            let title = if d.remove {
                tr!("Bỏ {0} máy khỏi nhóm", d.ids.len())
            } else {
                tr!("Thêm {0} máy vào nhóm", d.ids.len())
            };
            egui::Window::new(title)
                .id(Id::new("dlg_group"))
                .open(&mut open)
                .collapsible(false)
                .default_width(480.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    field_label(
                        ui,
                        &self.palette,
                        &if d.remove {
                            tr!("Chọn nhóm")
                        } else {
                            tr!("Chọn nhóm có sẵn hoặc nhập tên nhóm mới")
                        },
                    );
                    let te = ui.add(
                        TextEdit::singleline(&mut d.name)
                            .hint_text(tr!("vd: Nhóm A"))
                            .desired_width(f32::INFINITY),
                    );
                    if !d.focused {
                        te.request_focus();
                        d.focused = true;
                    }
                    let enter = te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                    let existing = store().state.read().groups.clone();
                    if !existing.is_empty() {
                        ui.horizontal_wrapped(|ui| {
                            for g in existing {
                                if styled_btn(ui, &self.palette, Some("tag"), &g, BtnKind::Default).clicked() {
                                    d.name = g;
                                }
                            }
                        });
                    }
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        let ok_lbl = if d.remove {
                            tr!("Bỏ khỏi nhóm")
                        } else {
                            tr!("Thêm")
                        };
                        if (styled_btn(ui, &self.palette, None, &ok_lbl, BtnKind::Primary).clicked()
                            || enter)
                            && !d.name.trim().is_empty()
                        {
                            let nm: String = d.name.trim().chars().take(30).collect();
                            self.group_apply(&d.ids, &nm, d.remove);
                            self.toast(
                                if d.remove {
                                    tr!("Đã bỏ khỏi nhóm")
                                } else {
                                    tr!("Đã thêm vào nhóm \"{0}\"", nm)
                                },
                                "ok",
                            );
                            done = true;
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Huỷ"), BtnKind::Default).clicked() {
                            done = true;
                        }
                    });
                });
            if open && !done {
                self.dialogs.group = Some(d);
            }
        }

        // 9) DlgInfo
        if let Some(dev_id) = self.dialogs.info_id.take() {
            let mut open = true;
            let mut close_btn = false;
            if let Some(dev) = self.manager.get(&dev_id) {
                egui::Window::new(tr!("Thông tin #{0}", dev.num()))
                    .id(Id::new("dlg_info"))
                    .open(&mut open)
                    .collapsible(false)
                    .default_width(540.0)
                    .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                    .show(ctx, |ui| {
                        let di = dev.inner.read();
                        let vw = dev.video_w.load(Ordering::Relaxed);
                        let vh = dev.video_h.load(Ordering::Relaxed);
                        let rows = [
                            (tr!("Số thứ tự"), dev.num().to_string()),
                            (
                                tr!("Tên"),
                                if dev.label().is_empty() { "—".to_string() } else { dev.label() },
                            ),
                            ("Model".to_string(), format!("{} {}", di.manufacturer, di.model)),
                            ("Android".to_string(), format!("{} (SDK {})", di.android, di.sdk)),
                            (tr!("Serial phần cứng"), dev.id.clone()),
                            (
                                tr!("Kết nối"),
                                di.transports
                                    .iter()
                                    .map(|(k, v)| format!("{}: {k}", v.to_ascii_uppercase()))
                                    .collect::<Vec<_>>()
                                    .join(" | "),
                            ),
                            (
                                tr!("Đang dùng"),
                                dev.transport()
                                    .map(|t| {
                                        format!(
                                            "{} · {}",
                                            t.to_ascii_uppercase(),
                                            di.active_addr.as_deref().unwrap_or("")
                                        )
                                    })
                                    .unwrap_or_else(|| "—".to_string()),
                            ),
                            (
                                tr!("IP WiFi"),
                                if di.ip.is_empty() { "—".to_string() } else { di.ip.clone() },
                            ),
                            (
                                tr!("Pin"),
                                di.battery
                                    .map(|b| {
                                        format!(
                                            "{b}%{}{}",
                                            if di.charging { format!(" {}", tr!("(đang sạc)")) } else { String::new() },
                                            di.temp.map(|t| format!(" · {t:.1}°C")).unwrap_or_default()
                                        )
                                    })
                                    .unwrap_or_else(|| "—".to_string()),
                            ),
                            (
                                tr!("Màn hình"),
                                match di.screen_on {
                                    None => "—".to_string(),
                                    Some(true) => tr!("Đang bật"),
                                    Some(false) => tr!("Đang tắt"),
                                },
                            ),
                            ("Root".to_string(), tr!(if di.root { "Có" } else { "Không" })),
                            (
                                tr!("Luồng lưới"),
                                if vw > 0 { format!("{vw}×{vh}") } else { "—".to_string() },
                            ),
                            (
                                tr!("Nhóm"),
                                if dev.groups().is_empty() {
                                    "—".to_string()
                                } else {
                                    dev.groups().join(", ")
                                },
                            ),
                            (
                                tr!("Trạng thái"),
                                if di.error.is_empty() {
                                    di.status.clone()
                                } else {
                                    format!("{} — {}", di.status, tr!(&di.error))
                                },
                            ),
                        ];
                        drop(di);

                        egui::Grid::new("info_grid")
                            .num_columns(2)
                            .spacing([14.0, 6.0])
                            .show(ui, |ui| {
                                for (k, v) in rows {
                                    ui.label(RichText::new(k).color(self.palette.muted));
                                    ui.label(v);
                                    ui.end_row();
                                }
                            });
                        ui.add_space(12.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if styled_btn(ui, &self.palette, None, &tr!("Đóng"), BtnKind::Primary).clicked() {
                                close_btn = true;
                            }
                            if styled_btn(ui, &self.palette, Some("refresh"), &tr!("Cập nhật"), BtnKind::Default).clicked() {
                                self.manager.refresh_info(&dev);
                                self.toast(tr!("Đang cập nhật…"), "");
                            }
                        });
                    });
                if open && !close_btn {
                    self.dialogs.info_id = Some(dev_id);
                }
            }
        }

        // 10) DlgSettings
        if let Some(mut s) = self.dialogs.settings.take() {
            let mut open = true;
            let mut done = false;
            let mut import_target: Option<PathBuf> = None;
            let max_w = (ctx.screen_rect().width() - 48.0).clamp(480.0, 740.0);
            let scroll_h = (ctx.screen_rect().height() - 150.0).clamp(240.0, 560.0);
            egui::Window::new(tr!("Cài đặt"))
                .id(Id::new("dlg_settings"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .fixed_size(Vec2::new(max_w, scroll_h + 52.0))
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.set_max_width(max_w);
                    ScrollArea::vertical().max_height(scroll_h).show(ui, |ui| {
                        ui.set_max_width(max_w - 16.0);
                        field_label(
                            ui,
                            &self.palette,
                            &tr!("Chất lượng lưới (xem nhiều máy) — mức nhẹ giúp chạy được 100 máy"),
                        );
                        ui.horizontal_wrapped(|ui| {
                            for (lbl, mx, br, fps) in [
                                ("Như Xiaowei (480p/2fps)", 480, 50, 2),
                                ("Nhẹ (480p/10fps)", 480, 300, 10),
                                ("Cân bằng (480p/15fps)", 480, 600, 15),
                                ("Rõ nét (720p/24fps)", 720, 1500, 24),
                            ] {
                                if styled_btn(ui, &self.palette, None, &tr!(lbl), BtnKind::Default).clicked() {
                                    s.thumb_max = mx.to_string();
                                    s.thumb_br_kbps = br.to_string();
                                    s.thumb_fps = fps.to_string();
                                }
                            }
                        });

                        ui.columns(3, |cols| {
                            field_label(&mut cols[0], &self.palette, &tr!("Độ phân giải tối đa (px cạnh dài)"));
                            cols[0].add(TextEdit::singleline(&mut s.thumb_max).desired_width(f32::INFINITY));
                            field_label(&mut cols[1], &self.palette, &tr!("Bitrate (kbps)"));
                            cols[1].add(TextEdit::singleline(&mut s.thumb_br_kbps).desired_width(f32::INFINITY));
                            field_label(&mut cols[2], &self.palette, &tr!("FPS tối đa"));
                            cols[2].add(TextEdit::singleline(&mut s.thumb_fps).desired_width(f32::INFINITY));
                        });

                        ui.add_space(6.0);
                        field_label(ui, &self.palette, &tr!("Màn hình lớn (1 máy)"));
                        ui.columns(3, |cols| {
                            field_label(&mut cols[0], &self.palette, &tr!("Độ phân giải tối đa"));
                            cols[0].add(TextEdit::singleline(&mut s.hq_max).desired_width(f32::INFINITY));
                            field_label(&mut cols[1], &self.palette, &tr!("Bitrate (kbps)"));
                            cols[1].add(TextEdit::singleline(&mut s.hq_br_kbps).desired_width(f32::INFINITY));
                            field_label(&mut cols[2], &self.palette, &tr!("FPS tối đa"));
                            cols[2].add(TextEdit::singleline(&mut s.hq_fps).desired_width(f32::INFINITY));
                        });

                        ui.add_space(6.0);
                        ui.columns(3, |cols| {
                            field_label(&mut cols[0], &self.palette, &tr!("Ưu tiên kết nối khi máy có cả USB và WiFi"));
                            egui::ComboBox::from_id_salt("pref_tr_cb")
                                .selected_text(if s.prefer_transport == "wifi" {
                                    "WiFi".to_string()
                                } else {
                                    tr!("USB (ổn định hơn)")
                                })
                                .show_ui(&mut cols[0], |ui| {
                                    ui.selectable_value(&mut s.prefer_transport, "usb".to_string(), tr!("USB (ổn định hơn)"));
                                    ui.selectable_value(&mut s.prefer_transport, "wifi".to_string(), "WiFi");
                                });
                            field_label(&mut cols[1], &self.palette, &tr!("Số máy khởi động luồng cùng lúc"));
                            cols[1].add(TextEdit::singleline(&mut s.max_parallel_start).desired_width(f32::INFINITY));
                            field_label(&mut cols[2], &self.palette, &tr!("Số máy chạy thao tác cùng lúc (cài APK…)"));
                            cols[2].add(TextEdit::singleline(&mut s.max_parallel_jobs).desired_width(f32::INFINITY));
                        });

                        ui.add_space(6.0);
                        field_label(ui, &self.palette, &tr!("Thư mục lưu ảnh chụp"));
                        ui.horizontal(|ui| {
                            ui.add(
                                TextEdit::singleline(&mut s.screenshot_dir)
                                    .desired_width((ui.available_width() - 42.0).max(120.0)),
                            );
                            if icon_btn(ui, &self.palette, "folder", false).clicked() {
                                if let Some(dir) = rfd::FileDialog::new().pick_folder() {
                                    s.screenshot_dir = dir.to_string_lossy().into_owned();
                                }
                            }
                        });

                        field_label(ui, &self.palette, &tr!("Thư mục dữ liệu (số thứ tự, tên, nhóm máy)"));
                        ui.horizontal(|ui| {
                            let mut dp = store().data_dir.to_string_lossy().into_owned();
                            ui.add_enabled(
                                false,
                                TextEdit::singleline(&mut dp)
                                    .desired_width((ui.available_width() - 235.0).max(120.0)),
                            );
                            if styled_btn(
                                ui,
                                &self.palette,
                                Some("upload"),
                                &tr!("Nhập dữ liệu từ bản cũ…"),
                                BtnKind::Default,
                            )
                            .clicked()
                            {
                                s.show_import_menu = !s.show_import_menu;
                            }
                        });
                        if s.show_import_menu {
                            Frame::NONE
                                .fill(self.palette.bg3)
                                .corner_radius(CornerRadius::same(7))
                                .inner_margin(Margin::same(8))
                                .show(ui, |ui| {
                                    for c in s.candidates.iter().take(8) {
                                        let lbl = format!(
                                            "{}  ·  {}  ·  {}",
                                            c.dir.display(),
                                            tr!("{0} máy", c.phones),
                                            c.modified_text
                                        );
                                        if menu_row(ui, &self.palette, "folder", &lbl, false) {
                                            import_target = Some(c.dir.clone());
                                        }
                                    }
                                    if menu_row(ui, &self.palette, "file", &tr!("Chọn tệp config.json khác…"), false) {
                                        if let Some(f) = rfd::FileDialog::new()
                                            .add_filter("config.json", &["json"])
                                            .pick_file()
                                        {
                                            if let Some(parent) = f.parent() {
                                                import_target = Some(parent.to_path_buf());
                                            }
                                        }
                                    }
                                });
                        }

                        ui.add_space(6.0);
                        ui.checkbox(
                            &mut s.software_encoder,
                            tr!("Lưới dùng bộ mã hoá phần mềm trên điện thoại (mặc định: bộ mã hoá phần cứng, tự chọn theo danh sách encoder của máy)"),
                        );
                        ui.checkbox(
                            &mut s.screen_off_on_connect,
                            tr!("Tự tắt màn hình điện thoại khi kết nối (vẫn xem & điều khiển được, tiết kiệm pin — thoát app màn hình tự bật lại)"),
                        );
                        ui.checkbox(&mut s.power_on_connect, tr!("Đánh thức điện thoại khi kết nối"));
                        ui.checkbox(&mut s.auto_reconnect_wifi, tr!("Tự kết nối lại các máy WiFi đã từng kết nối"));
                        ui.checkbox(
                            &mut s.kill_adb_on_exit,
                            tr!("Tắt ADB khi thoát ControlPhone (mặc định bật — tránh adb chạy ngầm gây lag máy; bỏ chọn nếu có phần mềm khác đang dùng chung ADB)"),
                        );
                        ui.checkbox(
                            &mut s.auto_persist_key,
                            tr!("ROOT: tự cấy khoá uỷ quyền khi máy kết nối (khỏi hỏi \"Cho phép gỡ lỗi USB\")"),
                        );
                        ui.checkbox(
                            &mut s.focus_viewer,
                            tr!("Khi phóng to 1 máy: ẩn các máy khác và ngừng giải mã / vẽ hình của chúng (vẫn điều khiển đồng bộ)"),
                        );
                        ui.checkbox(
                            &mut s.lan_auto,
                            tr!("Chế độ OTG/LAN: tự tìm và kết nối điện thoại trong mạng LAN (box chuyển máy sang cổng mạng, không còn cáp USB tới máy tính); máy root cắm USB lần đầu được tự bật ADB qua mạng"),
                        );
                        field_label(
                            ui,
                            &self.palette,
                            &tr!("OTG/LAN: cổng ADB qua mạng cần tìm (vd. 5555, hoặc 5555,15555)"),
                        );
                        ui.add(TextEdit::singleline(&mut s.lan_ports).desired_width(f32::INFINITY));

                        ui.add_space(6.0);
                        let tips = [
                            "Thay đổi chất lượng lưới sẽ kết nối lại luồng của tất cả máy.",
                            "Chuột trên màn hình nhỏ = ngón tay (chạm, vuốt, nhấn giữ).",
                            "Chuột phải: menu (Phóng to, Cài APK, Nhập/Xuất tệp, Lệnh ADB, Cài đặt).",
                            "Nút bên chuột: Quay lại · Chuột giữa: Home.",
                            "Shift + lăn chuột: cuộn trong điện thoại · Alt + kéo: thu phóng 2 ngón.",
                            "Ctrl + lăn chuột: phóng to / thu nhỏ các ô điện thoại.",
                            "Gõ phím khi trỏ chuột trên ô: chữ được gửi vào máy đó.",
                            "Click: chọn 1 máy · Ctrl + click: thêm/bớt máy vào nhóm · Kéo khung: chọn nhiều máy.",
                            "Khi chọn từ 2 máy, thao tác trên một máy trong nhóm sẽ tự đồng bộ cho cả nhóm (F3: tắt/bật tạm).",
                            "Ctrl + A: chọn tất cả · Esc: bỏ chọn · Ctrl + V: dán vào các máy đang chọn.",
                        ]
                        .into_iter()
                        .map(|x| format!("• {}", tr!(x)))
                        .collect::<Vec<_>>()
                        .join("\n");
                        note_box(ui, &self.palette, &tips);
                    });

                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if styled_btn(ui, &self.palette, None, &tr!("Lưu"), BtnKind::Primary).clicked() {
                            let parse_clamped = |txt: &str, def: u32, min: u32, max: u32| {
                                txt.trim().parse::<u32>().unwrap_or(def).clamp(min, max)
                            };
                            let (restart_grid, restart_hq, reapply_pref) = {
                                let mut st = store().state.write();
                                let cur = &mut st.settings;
                                let before_grid = (
                                    cur.thumb_max_size,
                                    cur.thumb_bit_rate,
                                    cur.thumb_fps,
                                    cur.power_on_connect,
                                    cur.screen_off_on_connect,
                                    cur.software_encoder,
                                );
                                let before_hq = (cur.hq_max_size, cur.hq_bit_rate, cur.hq_fps);
                                let before_pref = cur.prefer_transport.clone();

                                cur.thumb_max_size = parse_clamped(&s.thumb_max, 480, 160, 1920);
                                cur.thumb_bit_rate = parse_clamped(&s.thumb_br_kbps, 600, 30, 20000) * 1000;
                                cur.thumb_fps = parse_clamped(&s.thumb_fps, 15, 1, 60);
                                cur.hq_max_size = parse_clamped(&s.hq_max, 1280, 320, 2560);
                                cur.hq_bit_rate = parse_clamped(&s.hq_br_kbps, 4000, 500, 40000) * 1000;
                                cur.hq_fps = parse_clamped(&s.hq_fps, 30, 5, 60);
                                cur.prefer_transport = s.prefer_transport.clone();
                                cur.max_parallel_start = parse_clamped(&s.max_parallel_start, 6, 1, 30) as usize;
                                cur.max_parallel_jobs = parse_clamped(&s.max_parallel_jobs, 10, 1, 50) as usize;
                                if !s.screenshot_dir.trim().is_empty() {
                                    cur.screenshot_dir = s.screenshot_dir.trim().to_string();
                                }
                                cur.software_encoder = s.software_encoder;
                                cur.screen_off_on_connect = s.screen_off_on_connect;
                                cur.power_on_connect = s.power_on_connect;
                                cur.auto_reconnect_wifi = s.auto_reconnect_wifi;
                                cur.kill_adb_on_exit = s.kill_adb_on_exit;
                                cur.auto_persist_key = s.auto_persist_key;
                                cur.focus_viewer = s.focus_viewer;
                                cur.lan_auto = s.lan_auto;
                                cur.lan_ports = DeviceManager::parse_ports(&s.lan_ports)
                                    .into_iter()
                                    .map(|p| p.to_string())
                                    .collect::<Vec<_>>()
                                    .join(",");

                                (
                                    before_grid
                                        != (
                                            cur.thumb_max_size,
                                            cur.thumb_bit_rate,
                                            cur.thumb_fps,
                                            cur.power_on_connect,
                                            cur.screen_off_on_connect,
                                            cur.software_encoder,
                                        ),
                                    before_hq != (cur.hq_max_size, cur.hq_bit_rate, cur.hq_fps),
                                    before_pref != cur.prefer_transport,
                                )
                            };
                            store().save();
                            self.manager.reset_start_limiter();
                            if restart_grid {
                                self.manager.restart_all();
                            } else if restart_hq {
                                if let Some(vid) = self.viewer_id.clone() {
                                    if let Some(vd) = self.manager.get(&vid) {
                                        self.manager.release_hq(&vd);
                                        self.manager.acquire_hq(&vd);
                                    }
                                }
                            }
                            if reapply_pref {
                                self.manager.reapply_transport_preference();
                            }
                            self.toast(tr!("Đã lưu cài đặt"), "ok");
                            done = true;
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Huỷ"), BtnKind::Default).clicked() {
                            done = true;
                        }
                    });
                });

            if let Some(dir) = import_target {
                self.dialogs.confirm = Some(ConfirmDialog {
                    title: tr!("Nhập dữ liệu từ bản cũ"),
                    message: tr!(
                        "Dùng dữ liệu (số thứ tự, tên, nhóm, cài đặt) trong:\n{0}\n\nDữ liệu hiện tại được sao lưu (.before-import-…).",
                        dir.display()
                    ),
                    ok_label: tr!("Đồng ý"),
                    danger: false,
                    action: ConfirmAction::ImportOldData(dir),
                });
            }
            if open && !done {
                self.dialogs.settings = Some(s);
            }
        }

        // 11) DlgScan
        if let Some(mut d) = self.dialogs.scan.take() {
            let mut open = true;
            let mut close_btn = false;
            egui::Window::new(tr!("Quét mạng LAN tìm điện thoại"))
                .id(Id::new("dlg_scan"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(580.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.columns(2, |cols| {
                        field_label(&mut cols[0], &self.palette, &tr!("Dải mạng (3 số đầu)"));
                        cols[0].add(TextEdit::singleline(&mut d.subnet).desired_width(f32::INFINITY));
                        field_label(&mut cols[1], &self.palette, &tr!("Cổng ADB"));
                        cols[1].add(TextEdit::singleline(&mut d.port).desired_width(f32::INFINITY));
                    });
                    note_box(ui, &self.palette, &d.subnets_note);
                    let busy = d.scanning.load(Ordering::Acquire);
                    if busy {
                        ui.label(tr!("Đang quét 254 địa chỉ…"));
                    } else if let Some((found, rows)) = d.results.lock().as_ref() {
                        ui.label(tr!("Tìm thấy {0} thiết bị mở cổng ADB.", found));
                        ScrollArea::vertical().max_height(260.0).show(ui, |ui| {
                            for (addr, ok, msg) in rows {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(icon(if *ok { "check" } else { "x" }))
                                            .color(if *ok { self.palette.ok } else { self.palette.bad }),
                                    );
                                    ui.label(RichText::new(addr).strong());
                                    ui.label(RichText::new(msg).monospace().size(11.5));
                                });
                            }
                        });
                    }
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled_ui(!busy, |ui| {
                                styled_btn(ui, &self.palette, Some("scan"), &tr!("Quét"), BtnKind::Primary)
                            })
                            .inner
                            .clicked()
                        {
                            d.scanning.store(true, Ordering::Release);
                            let act = self.actions.clone();
                            let sn = d.subnet.trim().to_string();
                            let port = d.port.trim().parse::<u16>().unwrap_or(5555);
                            let flag = d.scanning.clone();
                            let res = d.results.clone();
                            let c2 = ctx.clone();
                            tokio::spawn(async move {
                                let out = act.scan(&sn, port).await;
                                *res.lock() = Some(out);
                                flag.store(false, Ordering::Release);
                                c2.request_repaint();
                            });
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Đóng"), BtnKind::Default).clicked() {
                            close_btn = true;
                        }
                    });
                });
            if open && !close_btn {
                self.dialogs.scan = Some(d);
            }
        }

        // 12) DlgPair
        if let Some(mut d) = self.dialogs.pair.take() {
            let mut open = true;
            let mut done = false;
            egui::Window::new(tr!("Ghép nối gỡ lỗi không dây (Android 11+)"))
                .id(Id::new("dlg_pair"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(580.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    note_box(
                        ui,
                        &self.palette,
                        &tr!("Trên điện thoại: Tuỳ chọn nhà phát triển → Gỡ lỗi không dây → Ghép nối thiết bị bằng mã ghép nối. Nhập IP:cổng và mã 6 số hiển thị."),
                    );
                    field_label(ui, &self.palette, &tr!("IP:cổng ghép nối"));
                    ui.add(TextEdit::singleline(&mut d.pair_addr).hint_text("192.168.1.20:37099").desired_width(f32::INFINITY));
                    field_label(ui, &self.palette, &tr!("Mã ghép nối"));
                    ui.add(TextEdit::singleline(&mut d.code).hint_text("123456").desired_width(f32::INFINITY));
                    field_label(ui, &self.palette, &tr!("Sau khi ghép: IP:cổng kết nối (ở màn hình Gỡ lỗi không dây)"));
                    ui.add(TextEdit::singleline(&mut d.connect_addr).hint_text("192.168.1.20:41234").desired_width(f32::INFINITY));
                    ui.add_space(10.0);
                    let busy = d.busy.load(Ordering::Acquire);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if ui
                            .add_enabled_ui(!busy, |ui| {
                                styled_btn(ui, &self.palette, None, &tr!("Ghép nối & kết nối"), BtnKind::Primary)
                            })
                            .inner
                            .clicked()
                        {
                            d.busy.store(true, Ordering::Release);
                            let act = self.actions.clone();
                            let mgr = self.manager.clone();
                            let pa = d.pair_addr.clone();
                            let pc = d.code.clone();
                            let pk = d.connect_addr.trim().to_string();
                            let b2 = d.busy.clone();
                            tokio::spawn(async move {
                                let (ok, m) = act.pair(&pa, &pc).await;
                                mgr.toast(m, !ok);
                                if ok && !pk.is_empty() {
                                    let (cok, cm) = act.connect(&pk).await;
                                    mgr.toast(cm, !cok);
                                }
                                b2.store(false, Ordering::Release);
                            });
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Đóng"), BtnKind::Default).clicked() {
                            done = true;
                        }
                    });
                });
            if open && !done {
                self.dialogs.pair = Some(d);
            }
        }

        // 13) DlgOtg
        if let Some(mut d) = self.dialogs.otg.take() {
            let mut open = true;
            let mut close_btn = false;
            egui::Window::new(tr!("Chế độ OTG (giả lập bàn phím/chuột qua USB)"))
                .id(Id::new("dlg_otg"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(580.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    let note = format!(
                        "{}\n{}\n\n{}",
                        tr!("OTG (scrcpy --otg) điều khiển điện thoại qua USB như bàn phím và chuột vật lý, không cần bật Gỡ lỗi USB."),
                        tr!("Không có hình ảnh: hãy nhìn trực tiếp màn hình điện thoại. Hữu ích cho máy chưa bật ADB hoặc bị khoá ADB."),
                        tr!("Lưu ý Windows: thiết bị không được đồng thời bị ADB chiếm. Nếu báo lỗi truy cập USB, hãy rút các kết nối ADB của máy đó hoặc bấm \"Khởi động lại ADB\" sau khi tắt Gỡ lỗi USB.")
                    );
                    note_box(ui, &self.palette, &note);
                    field_label(ui, &self.palette, &tr!("Serial USB (để trống nếu chỉ cắm 1 máy)"));
                    ui.add(TextEdit::singleline(&mut d.serial).desired_width(f32::INFINITY));
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if styled_btn(ui, &self.palette, Some("usb"), &tr!("Mở OTG"), BtnKind::Primary).clicked() {
                            let s = d.serial.trim();
                            let (ok, m) = self.actions.launch_scrcpy(
                                if s.is_empty() { None } else { Some(s) },
                                &["--otg"],
                                None,
                            );
                            self.toast(m, if ok { "" } else { "err" });
                        }
                        if styled_btn(ui, &self.palette, None, &tr!("Đóng"), BtnKind::Default).clicked() {
                            close_btn = true;
                        }
                    });
                });
            if open && !close_btn {
                self.dialogs.otg = Some(d);
            }
        }

        // 14) DlgDiag
        if let Some(d) = self.dialogs.diag.take() {
            let mut open = true;
            let mut close_btn = false;
            egui::Window::new(tr!("Chẩn đoán kết nối"))
                .id(Id::new("dlg_diag"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(720.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    note_box(
                        ui,
                        &self.palette,
                        &tr!("Nếu thiếu máy: chụp bảng này hoặc bấm Sao chép báo cáo rồi gửi cho tác giả."),
                    );
                    let (adb_c, dev_c, tiles, dups, rows) = self.manager.diagnostics();
                    ui.label(format!(
                        "{}: {adb_c}    {}: {dev_c}    {}: {tiles}    {}: {dups}",
                        tr!("Kết nối ADB"),
                        tr!("Máy sẵn sàng"),
                        tr!("Số ô trên màn hình"),
                        tr!("Serial bị trùng")
                    ));
                    let ver = d.adb_version.lock().clone();
                    ui.label(
                        RichText::new(format!("{}\n{ver}", adb::adb_path().display()))
                            .size(11.5)
                            .color(self.palette.muted),
                    );
                    if !rows.is_empty() {
                        ui.add_space(6.0);
                        ScrollArea::vertical().max_height(280.0).show(ui, |ui| {
                            for x in &rows {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new(icon(if x.ok { "check" } else { "info" }))
                                            .color(if x.ok { self.palette.ok } else { self.palette.warn }),
                                    );
                                    ui.add_sized([220.0, 20.0], egui::Label::new(RichText::new(&x.addr).monospace()).truncate());
                                    let st = if x.tid.is_empty() {
                                        x.state.clone()
                                    } else {
                                        format!("{} · t{}", x.state, x.tid)
                                    };
                                    ui.add_sized([120.0, 20.0], egui::Label::new(RichText::new(st).color(self.palette.muted)));
                                    ui.add_sized([46.0, 20.0], egui::Label::new(&x.tile));
                                    ui.label(tr!(&x.note));
                                });
                            }
                        });
                    }
                    ui.add_space(10.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if styled_btn(ui, &self.palette, None, &tr!("Đóng"), BtnKind::Primary).clicked() {
                            close_btn = true;
                        }
                        if styled_btn(ui, &self.palette, Some("copy"), &tr!("Sao chép báo cáo"), BtnKind::Default).clicked() {
                            let mut rep = vec![
                                format!("ControlPhone v3.0.4 (Rust) diag — adb={adb_c} device={dev_c} tiles={tiles} dupSerials={dups}"),
                                adb::adb_path().to_string_lossy().into_owned(),
                                ver,
                            ];
                            for x in &rows {
                                rep.push(format!("{}\t{}\tt{}\t{}\t{}", x.addr, x.state, x.tid, x.tile, x.note));
                            }
                            if win32::clipboard_set_text(&rep.join("\n")) {
                                self.toast(tr!("Đã sao chép báo cáo"), "ok");
                            }
                        }
                    });
                });
            if open && !close_btn {
                self.dialogs.diag = Some(d);
            }
        }

        // 15) DlgDonate
        if self.dialogs.donate {
            let mut open = true;
            let mut close_btn = false;
            const PAYPAL: &str = "https://paypal.me/thaogia";
            const EVM: &str = "0xd09c2E60cbC8526976C436e316630FA64296E824";
            const GITHUB: &str = "https://github.com/mahiepit/ControlPhone";
            egui::Window::new(tr!("Ủng hộ tác giả"))
                .id(Id::new("dlg_donate"))
                .open(&mut open)
                .collapsible(false)
                .resizable(false)
                .default_width(580.0)
                .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(tr!("ControlPhone miễn phí và mã nguồn mở."));
                    ui.label(tr!("Nếu phần mềm giúp ích cho bạn, hãy ủng hộ để tác giả có thêm động lực duy trì và phát triển. Cảm ơn bạn!"));
                    ui.add_space(8.0);

                    Frame::NONE
                        .fill(self.palette.bg3)
                        .stroke(Stroke::new(1.0_f32, self.palette.line))
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.label(RichText::new("PayPal").size(14.0).strong());
                            ui.label(RichText::new(PAYPAL).monospace());
                            ui.horizontal(|ui| {
                                if styled_btn(ui, &self.palette, Some("heart"), &tr!("Mở PayPal"), BtnKind::Primary).clicked() {
                                    win32::open_in_shell(PAYPAL);
                                }
                                if styled_btn(ui, &self.palette, Some("copy"), &tr!("Sao chép"), BtnKind::Default).clicked()
                                    && win32::clipboard_set_text(PAYPAL)
                                {
                                    self.toast(tr!("Đã sao chép"), "ok");
                                }
                            });
                        });
                    ui.add_space(6.0);
                    Frame::NONE
                        .fill(self.palette.bg3)
                        .stroke(Stroke::new(1.0_f32, self.palette.line))
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(Margin::same(12))
                        .show(ui, |ui| {
                            ui.label(RichText::new("BNB / ETH").size(14.0).strong());
                            ui.label(RichText::new(EVM).monospace());
                            if styled_btn(ui, &self.palette, Some("copy"), &tr!("Sao chép địa chỉ"), BtnKind::Primary).clicked()
                                && win32::clipboard_set_text(EVM)
                            {
                                self.toast(tr!("Đã sao chép"), "ok");
                            }
                            ui.label(
                                RichText::new(tr!("Mạng: BNB Smart Chain (BEP-20) hoặc Ethereum (ERC-20). Hãy kiểm tra đúng mạng trước khi gửi."))
                                    .size(11.5)
                                    .color(self.palette.muted),
                            );
                        });
                    ui.add_space(6.0);
                    if ui
                        .link(RichText::new("github.com/mahiepit/ControlPhone").color(self.palette.accent))
                        .clicked()
                    {
                        win32::open_in_shell(GITHUB);
                    }
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if styled_btn(ui, &self.palette, None, &tr!("Đóng"), BtnKind::Primary).clicked() {
                            close_btn = true;
                        }
                    });
                });
            self.dialogs.donate = open && !close_btn;
        }

        // 16) DlgApps (không chặn)
        if let Some(mut d) = self.dialogs.apps.take() {
            let mut open = true;
            let mut close_btn = false;
            let target_ids = if let Some(sid) = &d.source_id {
                self.manager
                    .get(sid)
                    .map(|dv| self.menu_targets(&dv))
                    .unwrap_or_else(|| d.ids.clone())
            } else {
                d.ids.clone()
            };
            egui::Window::new(tr!("Ứng dụng"))
                .id(Id::new("dlg_apps"))
                .open(&mut open)
                .collapsible(false)
                .default_width(740.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        ui.add(
                            TextEdit::singleline(&mut d.filter)
                                .hint_text(tr!("Lọc hoặc nhập tên gói (vd: com.android.chrome)"))
                                .desired_width((ui.available_width() - 150.0).max(150.0)),
                        );
                        if styled_btn(ui, &self.palette, Some("play"), &tr!("Mở gói đã nhập"), BtnKind::Primary).clicked() {
                            let pkg = d.filter.trim().to_string();
                            if !pkg.is_empty() {
                                let mut bp = BatchParams::default();
                                bp.str_map.insert("pkg".to_string(), pkg.clone());
                                self.run_batch("launch", &target_ids, bp, format!("{} {pkg}", tr!("Mở")), false);
                            }
                        }
                    });
                    note_box(
                        ui,
                        &self.palette,
                        &format!(
                            "{}\n{} {}",
                            tr!("Danh sách lấy từ máy {0}", d.source_label),
                            tr!("Áp dụng cho:"),
                            tr!("{0} máy", target_ids.len())
                        ),
                    );
                    if d.loading.load(Ordering::Acquire) {
                        ui.label(tr!("Đang tải…"));
                    } else {
                        let data = d.apps.lock().clone();
                        match data {
                            Err(e) => {
                                ui.label(RichText::new(e).color(self.palette.bad));
                            }
                            Ok(list) => {
                                let q = d.filter.trim().to_ascii_lowercase();
                                let shown: Vec<&String> = list
                                    .iter()
                                    .filter(|a| q.is_empty() || a.to_ascii_lowercase().contains(&q))
                                    .collect();
                                ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
                                    if shown.is_empty() {
                                        ui.label(tr!("Không có ứng dụng (người dùng cài) nào."));
                                    }
                                    for pkg in shown {
                                        ui.horizontal(|ui| {
                                            ui.label(RichText::new(icon("package")).color(self.palette.muted));
                                            ui.label(pkg);
                                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                if styled_btn(ui, &self.palette, Some("trash"), &tr!("Gỡ"), BtnKind::Danger).clicked() {
                                                    self.dialogs.confirm = Some(ConfirmDialog {
                                                        title: tr!("Gỡ cài đặt"),
                                                        message: tr!("Gỡ \"{0}\" trên {1} máy?", pkg, target_ids.len()),
                                                        ok_label: tr!("Gỡ"),
                                                        danger: true,
                                                        action: ConfirmAction::UninstallPkg {
                                                            ids: target_ids.clone(),
                                                            pkg: pkg.clone(),
                                                        },
                                                    });
                                                }
                                                if styled_btn(ui, &self.palette, Some("eraser"), &tr!("Xoá dữ liệu"), BtnKind::Default).clicked() {
                                                    self.dialogs.confirm = Some(ConfirmDialog {
                                                        title: tr!("Xoá dữ liệu"),
                                                        message: tr!("Xoá toàn bộ dữ liệu của \"{0}\" trên {1} máy?", pkg, target_ids.len()),
                                                        ok_label: tr!("Xoá"),
                                                        danger: true,
                                                        action: ConfirmAction::ClearPkg {
                                                            ids: target_ids.clone(),
                                                            pkg: pkg.clone(),
                                                        },
                                                    });
                                                }
                                                if styled_btn(ui, &self.palette, Some("stop"), &tr!("Dừng"), BtnKind::Default).clicked() {
                                                    let mut bp = BatchParams::default();
                                                    bp.str_map.insert("pkg".to_string(), pkg.clone());
                                                    self.run_batch("stopapp", &target_ids, bp, format!("{} {pkg}", tr!("Dừng")), false);
                                                }
                                                if styled_btn(ui, &self.palette, Some("play"), &tr!("Mở"), BtnKind::Default).clicked() {
                                                    let mut bp = BatchParams::default();
                                                    bp.str_map.insert("pkg".to_string(), pkg.clone());
                                                    self.run_batch("launch", &target_ids, bp, format!("{} {pkg}", tr!("Mở")), false);
                                                }
                                            });
                                        });
                                    }
                                });
                            }
                        }
                    }
                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if styled_btn(ui, &self.palette, None, &tr!("Đóng"), BtnKind::Primary).clicked() {
                            close_btn = true;
                        }
                    });
                });
            if open && !close_btn {
                self.dialogs.apps = Some(d);
            }
        }

        // 17) DlgFiles (không chặn)
        if let Some(mut d) = self.dialogs.files.take() {
            let mut open = true;
            let mut close_btn = false;
            if let Some(live_addr) = self
                .manager
                .get(&d.dev_id)
                .and_then(|dv| dv.active_addr())
            {
                d.addr = live_addr;
            }
            let cur_dir = d.current_dir.lock().clone();
            if !d.loading.load(Ordering::Acquire) && d.path_input.is_empty() {
                d.path_input = cur_dir.clone();
            }
            egui::Window::new(tr!("Tệp — {0}", d.dev_label))
                .id(Id::new("dlg_files"))
                .open(&mut open)
                .collapsible(false)
                .default_width(800.0)
                .show(ctx, |ui| {
                    ui.horizontal(|ui| {
                        if icon_btn(ui, &self.palette, "up", false)
                            .on_hover_text(tr!("Lên thư mục cha"))
                            .clicked()
                        {
                            let p = cur_dir.trim_end_matches('/');
                            let parent = match p.rfind('/') {
                                Some(idx) => format!("{}/", &p[..idx]),
                                None => "/".to_string(),
                            };
                            d.path_input = parent.clone();
                            d.load_dir(parent, ctx.clone());
                        }
                        let te = ui.add(
                            TextEdit::singleline(&mut d.path_input)
                                .desired_width((ui.available_width() - 180.0).max(160.0)),
                        );
                        if (te.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter)))
                            || icon_btn(ui, &self.palette, "refresh", false)
                                .on_hover_text(tr!("Làm mới"))
                                .clicked()
                        {
                            let target = d.path_input.trim().to_string();
                            d.load_dir(target, ctx.clone());
                        }
                        if styled_btn(ui, &self.palette, Some("upload"), &tr!("Tải lên đây"), BtnKind::Primary).clicked() {
                            let ids = if d.upload_all_selected {
                                self.sel_ids(false)
                            } else if self
                                .manager
                                .get(&d.dev_id)
                                .and_then(|dv| dv.active_addr())
                                .is_some()
                            {
                                vec![d.dev_id.clone()]
                            } else {
                                self.toast(tr!("Máy đang mất kết nối"), "err");
                                Vec::new()
                            };
                            if !ids.is_empty() {
                                if let Some(picked) = rfd::FileDialog::new().pick_files() {
                                    let mut upload_tasks = Vec::new();
                                    for f in picked {
                                        let nm = f
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .unwrap_or("file")
                                            .to_string();
                                        let mut bp = BatchParams::default();
                                        bp.str_map.insert("file".to_string(), f.to_string_lossy().into_owned());
                                        bp.str_map.insert("dir".to_string(), cur_dir.clone());
                                        bp.str_map.insert("name".to_string(), nm.clone());
                                        if let Some(t) = self.run_batch("push", &ids, bp, tr!("Gửi {0}", nm), false) {
                                            upload_tasks.push(t);
                                        }
                                    }
                                    if !upload_tasks.is_empty() {
                                        let reload_addr = d.addr.clone();
                                        let reload_dir = cur_dir.clone();
                                        let cur_arc = d.current_dir.clone();
                                        let items_arc = d.items.clone();
                                        let loading_arc = d.loading.clone();
                                        let ctx_up = ctx.clone();
                                        tokio::spawn(async move {
                                            for _ in 0..600 {
                                                if upload_tasks.iter().all(|t| t.inner.read().finished) {
                                                    break;
                                                }
                                                tokio::time::sleep(Duration::from_millis(200)).await;
                                            }
                                            loading_arc.store(true, Ordering::Release);
                                            if let Ok((np, list)) = actions::list_files(&reload_addr, &reload_dir).await {
                                                *cur_arc.lock() = np;
                                                *items_arc.lock() = Ok(list);
                                            }
                                            loading_arc.store(false, Ordering::Release);
                                            ctx_up.request_repaint();
                                        });
                                    }
                                }
                            }
                        }
                    });
                    ui.checkbox(
                        &mut d.upload_all_selected,
                        tr!(
                            "Khi tải lên: gửi tới tất cả máy đang chọn ({0}) thay vì chỉ máy này",
                            self.selected.len()
                        ),
                    );

                    if d.loading.load(Ordering::Acquire) {
                        ui.label(tr!("Đang tải…"));
                    } else {
                        let res = d.items.lock().clone();
                        match res {
                            Err(e) => {
                                ui.label(RichText::new(e).color(self.palette.bad));
                            }
                            Ok(items) => {
                                let mut nav_to: Option<String> = None;
                                ScrollArea::vertical().max_height(400.0).show(ui, |ui| {
                                    if items.is_empty() {
                                        ui.label(tr!("(Thư mục trống)"));
                                    }
                                    for it in items {
                                        let full = format!("{cur_dir}{}", it.name);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(icon(if it.dir { "folder" } else { "file" }))
                                                    .color(if it.dir {
                                                        self.palette.accent
                                                    } else {
                                                        self.palette.muted
                                                    }),
                                            );
                                            if it.dir {
                                                if ui
                                                    .add(
                                                        egui::Label::new(
                                                            RichText::new(&it.name).color(self.palette.text),
                                                        )
                                                        .sense(egui::Sense::click()),
                                                    )
                                                    .clicked()
                                                {
                                                    nav_to = Some(format!("{full}/"));
                                                }
                                            } else {
                                                ui.label(&it.name);
                                            }
                                            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                                if icon_btn(ui, &self.palette, "trash", false).clicked() {
                                                    self.dialogs.confirm = Some(ConfirmDialog {
                                                        title: tr!("Xoá"),
                                                        message: tr!("Xoá \"{0}\" trên máy này?", full),
                                                        ok_label: tr!("Xoá"),
                                                        danger: true,
                                                        action: ConfirmAction::DeleteRemoteFile {
                                                            addr: d.addr.clone(),
                                                            full_path: full.clone(),
                                                            reload_dir: cur_dir.clone(),
                                                        },
                                                    });
                                                }
                                                if !it.dir && icon_btn(ui, &self.palette, "download", false).clicked() {
                                                    if let Some(save_to) = rfd::FileDialog::new()
                                                        .set_file_name(&it.name)
                                                        .save_file()
                                                    {
                                                        let addr = d.addr.clone();
                                                        let remote = full.clone();
                                                        let mgr = self.manager.clone();
                                                        tokio::spawn(async move {
                                                            match actions::pull_file(&addr, &remote, &save_to).await {
                                                                Ok(()) => mgr.toast(
                                                                    tr!("Đã lưu: {0}", save_to.display()),
                                                                    false,
                                                                ),
                                                                Err(e) => mgr.toast(e, true),
                                                            }
                                                        });
                                                    }
                                                }
                                                let meta_txt = format!(
                                                    "{}   {}",
                                                    if it.dir { String::new() } else { fmt_size(it.size) },
                                                    it.mtime
                                                );
                                                ui.label(RichText::new(meta_txt).size(11.5).color(self.palette.muted));
                                            });
                                        });
                                    }
                                });
                                if let Some(next_dir) = nav_to {
                                    d.path_input = next_dir.clone();
                                    d.load_dir(next_dir, ctx.clone());
                                }
                            }
                        }
                    }

                    ui.add_space(8.0);
                    ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                        if styled_btn(ui, &self.palette, None, &tr!("Đóng"), BtnKind::Primary).clicked() {
                            close_btn = true;
                        }
                    });
                });
            if open && !close_btn {
                self.dialogs.files = Some(d);
            }
        }

        // 18) DlgTaskResults
        if let Some(task) = self.dialogs.task_results.take() {
            let mut open = true;
            let mut close_btn = false;
            let st = task.inner.read().clone();
            let mut rows = st.results.clone();
            rows.sort_by(|a, b| a.ok.cmp(&b.ok).then_with(|| a.name.cmp(&b.name)));
            egui::Window::new(tr!(
                "{0} — {1}/{2} thành công",
                task.title,
                st.ok_count,
                task.total
            ))
            .id(Id::new("dlg_task_results"))
            .open(&mut open)
            .collapsible(false)
            .default_width(780.0)
            .show(ctx, |ui| {
                ScrollArea::vertical().max_height(420.0).show(ui, |ui| {
                    for r in &rows {
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(icon(if r.ok { "check" } else { "x" }))
                                    .color(if r.ok { self.palette.ok } else { self.palette.bad }),
                            );
                            ui.add_sized([180.0, 20.0], egui::Label::new(RichText::new(&r.name).strong()));
                            let m = if r.msg.is_empty() {
                                tr!(if r.ok { "OK" } else { "Lỗi" })
                            } else {
                                tr!(&r.msg)
                            };
                            ui.label(RichText::new(m).monospace().size(11.5));
                        });
                    }
                });
                ui.add_space(10.0);
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if styled_btn(ui, &self.palette, None, &tr!("Đóng"), BtnKind::Primary).clicked() {
                        close_btn = true;
                    }
                    if st.fail > 0
                        && styled_btn(ui, &self.palette, None, &tr!("Chọn các máy lỗi"), BtnKind::Default).clicked()
                    {
                        self.selected.clear();
                        for r in st.results.iter().filter(|x| !x.ok) {
                            self.selected.insert(r.id.clone());
                        }
                        close_btn = true;
                    }
                    if task.op == "screenshot"
                        && styled_btn(ui, &self.palette, Some("folder"), &tr!("Mở thư mục ảnh"), BtnKind::Default).clicked()
                    {
                        let dir = PathBuf::from(&store().state.read().settings.screenshot_dir);
                        win32::open_folder(&dir);
                    }
                });
            });
            if open && !close_btn {
                self.dialogs.task_results = Some(task);
            }
        }
    }

    fn render_toasts_and_tasks(&mut self, ctx: &Context) {
        let now = Instant::now();
        let active_toasts: Vec<ToastItem> = {
            let mut g = self.toasts.lock();
            g.retain(|t| t.expires_at > now);
            g.iter()
                .map(|t| ToastItem {
                    msg: t.msg.clone(),
                    kind: t.kind.clone(),
                    expires_at: t.expires_at,
                })
                .collect()
        };

        // Tự dọn các thẻ tiến trình đã hoàn thành mà không lỗi sau 8 giây
        let now_m = now_ms();
        {
            let mut tl = self.actions.tasks.write();
            tl.retain(|t| {
                let st = t.inner.read();
                !(st.finished && st.fail == 0 && now_m.saturating_sub(st.finish_at_ms) > 8000)
            });
        }
        let tasks = self.actions.tasks.read().clone();

        if active_toasts.is_empty() && tasks.is_empty() {
            return;
        }
        ctx.request_repaint_after(Duration::from_millis(250));

        let screen = ctx.screen_rect();
        egui::Area::new(Id::new("cp_toasts_tasks"))
            .order(Order::Foreground)
            .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-16.0, -16.0))
            .show(ctx, |ui| {
                ui.set_width(340.0_f32.min(screen.width() - 32.0));
                for (idx, t) in active_toasts.iter().enumerate() {
                    let bg = match t.kind.as_str() {
                        "ok" => Color32::from_rgb(0x1E, 0x7A, 0x4C),
                        "err" => Color32::from_rgb(0xA8, 0x3A, 0x38),
                        _ => Color32::from_rgb(0x2B, 0x31, 0x40),
                    };
                    let resp = Frame::NONE
                        .fill(bg)
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.set_width(ui.available_width());
                            ui.label(RichText::new(&t.msg).color(Color32::WHITE).size(12.5));
                        })
                        .response
                        .interact(egui::Sense::click());
                    if resp.clicked() {
                        let mut g = self.toasts.lock();
                        if idx < g.len() {
                            g.remove(idx);
                        }
                    }
                    ui.add_space(4.0);
                }

                let mut remove_task_id: Option<i32> = None;
                for task in tasks {
                    let st = task.inner.read().clone();
                    let border = if st.finished {
                        if st.fail > 0 {
                            self.palette.bad
                        } else {
                            self.palette.ok
                        }
                    } else {
                        self.palette.line
                    };
                    let mut close_clicked = false;
                    let mut close_hovered = false;
                    let inner = Frame::NONE
                        .fill(self.palette.bg2)
                        .stroke(Stroke::new(1.0_f32, border))
                        .corner_radius(CornerRadius::same(9))
                        .inner_margin(Margin::symmetric(12, 9))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.add(egui::Label::new(RichText::new(&task.title).strong()).truncate());
                                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                                    let x_btn = ui.small_button(icon("x"));
                                    if x_btn.hovered() {
                                        close_hovered = true;
                                    }
                                    if x_btn.clicked() {
                                        close_clicked = true;
                                    }
                                });
                            });
                            ui.add(
                                egui::ProgressBar::new(task.progress())
                                    .desired_height(4.0)
                                    .fill(self.palette.accent),
                            );
                            ui.horizontal(|ui| {
                                ui.label(
                                    RichText::new(format!("{}/{}", st.done, task.total))
                                        .size(11.5)
                                        .color(self.palette.muted),
                                );
                                ui.label(
                                    RichText::new(format!("✓ {}", st.ok_count))
                                        .size(11.5)
                                        .color(self.palette.ok),
                                );
                                if st.fail > 0 {
                                    ui.label(
                                        RichText::new(format!("✗ {}", st.fail))
                                            .size(11.5)
                                            .color(self.palette.bad),
                                    );
                                }
                                ui.label(
                                    RichText::new(if st.finished {
                                        tr!("Xong · bấm để xem")
                                    } else {
                                        tr!("Đang chạy…")
                                    })
                                    .size(11.5)
                                    .color(self.palette.muted),
                                );
                            });
                        });
                    let card_rect = inner.response.rect;
                    let card_hovered = !close_hovered && ui.rect_contains_pointer(card_rect);
                    if card_hovered {
                        ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                    }
                    let card_clicked = card_hovered && ui.input(|i| i.pointer.primary_clicked());
                    if close_clicked {
                        remove_task_id = Some(task.id);
                    } else if card_clicked {
                        self.dialogs.task_results = Some(task.clone());
                    }
                    ui.add_space(4.0);
                }
                if let Some(tid) = remove_task_id {
                    self.actions.tasks.write().retain(|x| x.id != tid);
                }
            });
    }

    fn handle_drag_and_drop(&mut self, ctx: &Context, focus_hides_grid: bool) {
        let hovering = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });

        let (viewer_dev, target_ids) = if let Some(vid) = &self.viewer_id {
            if let Some(vd) = self.manager.get(vid) {
                let over_viewer = focus_hides_grid
                    || ctx
                        .input(|i| i.pointer.hover_pos())
                        .and_then(|p| self.last_viewer_rect.map(|r| r.contains(p)))
                        .unwrap_or(false);
                if over_viewer {
                    (Some(vd.clone()), self.menu_targets(&vd))
                } else {
                    (None, self.sel_ids(true))
                }
            } else {
                (None, self.sel_ids(true))
            }
        } else {
            (None, self.sel_ids(true))
        };

        if hovering {
            let banner = match &viewer_dev {
                Some(vd) if target_ids.len() == 1 => tr!(
                    "Thả tệp: .apk → cài đặt · tệp khác → gửi vào /sdcard/Download (máy đang phóng to: {0})",
                    self.manager.label_of(vd)
                ),
                Some(_) => tr!(
                    "Thả tệp: .apk → cài đặt · tệp khác → gửi vào /sdcard/Download ({0} máy đang đồng bộ)",
                    target_ids.len()
                ),
                None => tr!(
                    "Thả tệp: .apk → cài đặt · tệp khác → gửi vào /sdcard/Download ({0} máy đang chọn)",
                    target_ids.len()
                ),
            };
            let scr = ctx.screen_rect();
            let p = ctx.layer_painter(egui::LayerId::new(Order::Foreground, Id::new("drop_ov")));
            p.rect_filled(scr, CornerRadius::ZERO, Color32::from_rgba_unmultiplied(15, 17, 21, 210));
            let inner = scr.shrink(30.0);
            p.rect_stroke(
                inner,
                CornerRadius::same(14),
                Stroke::new(2.0_f32, self.palette.accent),
                egui::StrokeKind::Inside,
            );
            p.text(
                inner.center(),
                egui::Align2::CENTER_CENTER,
                banner,
                egui::FontId::proportional(17.0),
                Color32::WHITE,
            );
        }

        if !dropped.is_empty() {
            let ids = if viewer_dev.is_some() {
                target_ids
            } else {
                self.sel_ids(false)
            };
            if ids.is_empty() {
                return;
            }
            let mut apks = Vec::new();
            let mut others = Vec::new();
            for f in dropped {
                if f.exists() {
                    if ApkBundle::is_installable(&f) {
                        apks.push(f);
                    } else {
                        others.push(f);
                    }
                }
            }
            if !apks.is_empty() {
                self.install_apk_files(apks, ids.clone());
            }
            if !others.is_empty() {
                self.dialogs.push = Some(PushDialog {
                    ids,
                    files: others,
                    remote_dir: store().ui.read().push_dir.clone(),
                });
            }
        }
    }

    // ==================== CP_SELFTEST (Tự mở giao diện & chụp PNG) ====================

    fn poll_selftest_screenshots(&mut self, ctx: &Context) {
        let Some(dir) = self.selftest_dir.clone() else {
            return;
        };
        let shots: Vec<Arc<egui::ColorImage>> = ctx.input(|i| {
            i.events
                .iter()
                .filter_map(|e| match e {
                    egui::Event::Screenshot { image, .. } => Some(image.clone()),
                    _ => None,
                })
                .collect()
        });
        for img in shots {
            if let Some(name) = self.selftest_pending_name.take() {
                let _ = std::fs::create_dir_all(&dir);
                let w = img.width() as u32;
                let h = img.height() as u32;
                let raw: Vec<u8> = img
                    .pixels
                    .iter()
                    .flat_map(|c| [c.r(), c.g(), c.b(), c.a()])
                    .collect();
                let out_path = dir.join(format!("{name}.png"));
                if let Some(rgba) = image::RgbaImage::from_raw(w, h, raw) {
                    match rgba.save(&out_path) {
                        Ok(()) => self
                            .selftest_logs
                            .push(format!("OK  {name}.png ({w}x{h})")),
                        Err(e) => self
                            .selftest_logs
                            .push(format!("ERR save {name}: {e}")),
                    }
                }
            }
        }
    }

    fn request_selftest_shot(&mut self, ctx: &Context, name: &str) {
        self.selftest_pending_name = Some(name.to_string());
        ctx.send_viewport_cmd(egui::ViewportCommand::Screenshot(egui::UserData::default()));
    }

    fn drive_selftest(&mut self, ctx: &Context) {
        let Some(dir) = self.selftest_dir.clone() else {
            return;
        };
        ctx.request_repaint_after(Duration::from_millis(40));
        if self.selftest_pending_name.is_some() || Instant::now() < self.selftest_next_at {
            return;
        }

        const SHOT_NAMES: &[&str] = &[
            "00_mode_picker",
            "01_grid_dark",
            "02_dlg_settings",
            "03_dlg_scan",
            "04_dlg_diag",
            "05_light_donate",
            "06_english_grid",
            "07_zoom_viewer",
            "08_mode_picker_list",
        ];

        if self.selftest_step >= SHOT_NAMES.len() {
            self.close_viewer();
            self.selftest_logs.push("DONE".to_string());
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(dir.join("selftest.log"), self.selftest_logs.join("\n"));
            self.ready_to_close.store(true, Ordering::Release);
            ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            return;
        }

        if self.selftest_armed {
            self.request_selftest_shot(ctx, SHOT_NAMES[self.selftest_step]);
            self.selftest_armed = false;
            self.selftest_step += 1;
            self.selftest_next_at = Instant::now() + Duration::from_millis(180);
            ctx.request_repaint();
            return;
        }

        match self.selftest_step {
            0 => {
                i18n::init(Some("vi"));
                self.mode_picker = Some(ModePickerState::new(false, false));
            }
            1 => {
                self.mode_picker = None;
                let no_adb = std::env::var("CP_NO_ADB").map(|v| v == "1").unwrap_or(false);
                if no_adb || self.manager.devices().is_empty() {
                    self.manager.populate_selftest_mock();
                    self.selected.insert("R58M99001".to_string());
                    self.selected.insert("R58M99002".to_string());
                }
            }
            2 => {
                self.dialogs.settings = Some(SettingsDraft::from_current());
            }
            3 => {
                self.dialogs.settings = None;
                self.open_scan_dialog();
            }
            4 => {
                self.dialogs.scan = None;
                self.open_diag_dialog(ctx.clone());
            }
            5 => {
                self.dialogs.diag = None;
                self.theme = "light".to_string();
                self.palette = Palette::from_theme("light");
                self.palette.apply_to_ctx(ctx);
                self.dialogs.donate = true;
            }
            6 => {
                self.dialogs.donate = false;
                self.theme = store().ui.read().theme.clone();
                self.palette = Palette::from_theme(&self.theme);
                self.palette.apply_to_ctx(ctx);
                i18n::init(Some("en"));
            }
            7 => {
                i18n::init(Some("vi"));
                if self.manager.get("R58M99001").is_some() {
                    self.open_viewer("R58M99001");
                }
            }
            8 => {
                self.close_viewer();
                let picker = ModePickerState::new(true, true);
                *picker.devices.lock() = adb::parse_device_list(
                    "R58M99001 device product:crownlte model:SM_N960F transport_id:1\n\
                     192.168.1.22:5555 device product:beyond1lte model:SM_G973F transport_id:2\n\
                     192.168.0.52:5555 device product:star2lte model:SM_G965F transport_id:3\n",
                );
                picker.probed.lock().insert(
                    "192.168.1.22:5555".to_string(),
                    PickerProbeInfo {
                        model: "SM-G973F".to_string(),
                        serial_no: "R58M99002".to_string(),
                        android_id: "bbbb2222cccc3333".to_string(),
                        usb_sn: "R58M99002".to_string(),
                    },
                );
                self.mode_picker = Some(picker);
            }
            _ => {}
        }
        self.selftest_armed = true;
        self.selftest_next_at = Instant::now() + Duration::from_millis(220);
        ctx.request_repaint();
    }
}
