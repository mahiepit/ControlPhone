use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use chrono::Local;
use egui::{
    Align2, Color32, ColorImage, CornerRadius, FontId, PointerButton, Pos2, Rect, RichText, Sense,
    TextureOptions, Ui, Vec2,
};

use crate::adb;
use crate::helpers;
use crate::manager::{DeviceManager, PhoneDevice};
use crate::scrcpy::msg;
use crate::store::store;
use crate::tr;
use crate::ui::grid::{
    consume_wheel_events, drag_touch_step, end_touch_step, next_touch_seq, norm_in_rect,
    peek_raw_wheel_notches, send_touch, targets_for, TileTexture, TouchDragState,
};
use crate::ui::{icon, icon_btn, styled_btn, BtnKind, Palette};
use crate::win32;

#[derive(Default)]
pub struct ViewerActionOut {
    pub close: bool,
    pub step: i32,
    pub pick_apks: Option<Vec<String>>,
    pub open_apps: Option<(Vec<String>, String)>,
    pub open_files: Option<String>,
    pub open_info: Option<String>,
    pub open_scrcpy: Option<String>,
    pub paste_targets: Option<Vec<Arc<PhoneDevice>>>,
}

pub fn update_viewer_texture(
    ctx: &egui::Context,
    dev: &PhoneDevice,
    v_tex: &mut Option<(String, TileTexture)>,
    scratch_rgba: &mut Vec<u8>,
) {
    if v_tex.as_ref().map(|(id, _)| id != &dev.id).unwrap_or(false) {
        *v_tex = None;
    }
    let Some(fb) = dev.hq_frames() else { return };
    if let Some((w, h)) = fb.take_into(scratch_rgba) {
        let img = ColorImage::from_rgba_premultiplied([w as usize, h as usize], scratch_rgba);
        match v_tex {
            Some((_, tex)) => {
                tex.handle.set(img, TextureOptions::LINEAR);
                tex.w = w;
                tex.h = h;
            }
            None => {
                let handle =
                    ctx.load_texture(format!("viewer_{}", dev.id), img, TextureOptions::LINEAR);
                *v_tex = Some((dev.id.clone(), TileTexture { handle, w, h }));
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn render_viewer(
    ui: &mut Ui,
    pal: &Palette,
    clock_epoch: Instant,
    manager: &Arc<DeviceManager>,
    dev: Option<&Arc<PhoneDevice>>,
    single_addr: Option<&str>,
    selected: &HashSet<String>,
    sync_active: bool,
    v_tex: &Option<(String, TileTexture)>,
    touch_state: &mut Option<TouchDragState>,
    shot_busy: &Arc<AtomicBool>,
    hovered_viewer: &mut bool,
    popup_open: bool,
) -> ViewerActionOut {
    let mut out = ViewerActionOut::default();
    *hovered_viewer = false;
    let is_single = single_addr.is_some();

    let targets: Vec<Arc<PhoneDevice>> = match dev {
        Some(d) => targets_for(d, manager, selected, sync_active),
        None => Vec::new(),
    };
    let menu_ids: Vec<String> = targets.iter().map(|x| x.id.clone()).collect();

    // Header
    egui::Frame::NONE
        .fill(pal.bg2)
        .inner_margin(egui::Margin::symmetric(8, 6))
        .show(ui, |ui| {
            ui.horizontal(|ui| {
                if !is_single && icon_btn(ui, pal, "left", true).on_hover_text(tr!("Máy trước")).clicked() {
                    out.step = -1;
                }
                ui.vertical(|ui| {
                    ui.spacing_mut().item_spacing.y = 1.0;
                    if let Some(d) = dev {
                        ui.label(
                            RichText::new(format!("#{:02} {}", d.num(), d.display_name()))
                                .strong()
                                .size(13.0)
                                .color(pal.text),
                        );
                        let di = d.inner.read();
                        let tr_str = d
                            .transport()
                            .map(|s| s.to_ascii_uppercase())
                            .unwrap_or_else(|| "—".to_string());
                        let bat_str = di
                            .battery
                            .map(|b| format!(" · {b}%"))
                            .unwrap_or_default();
                        ui.label(
                            RichText::new(format!(
                                "{} · Android {} · {tr_str}{bat_str}",
                                di.model, di.android
                            ))
                            .size(11.0)
                            .color(pal.muted),
                        );
                    } else {
                        ui.label(RichText::new(tr!("Đang kết nối…")).strong().size(13.0));
                        ui.label(
                            RichText::new(single_addr.unwrap_or(""))
                                .size(11.0)
                                .color(pal.muted),
                        );
                    }
                });

                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if !is_single && icon_btn(ui, pal, "x", true).on_hover_text(tr!("Đóng (Esc)")).clicked() {
                        out.close = true;
                    }
                    if !is_single && icon_btn(ui, pal, "right", true).on_hover_text(tr!("Máy sau")).clicked() {
                        out.step = 1;
                    }
                    if targets.len() > 1 {
                        egui::Frame::NONE
                            .fill(Color32::from_rgba_unmultiplied(0xFF, 0x9F, 0x1C, 0x26))
                            .corner_radius(CornerRadius::same(9))
                            .inner_margin(egui::Margin::symmetric(8, 3))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(tr!("Đồng bộ {0} máy", targets.len()))
                                        .size(11.0)
                                        .color(pal.warn),
                                );
                            });
                    }
                });
            });
        });
    ui.painter().hline(
        ui.max_rect().x_range(),
        ui.cursor().top(),
        egui::Stroke::new(1.0_f32, pal.line),
    );

    // Đặt chân màn hình lớn bằng TopBottomPanel::bottom trước để không bao giờ bị cắt mất dòng nút thứ 2 khi khung hẹp!
    egui::TopBottomPanel::bottom("viewer_footer_panel")
        .frame(
            egui::Frame::NONE
                .fill(pal.bg2)
                .stroke(egui::Stroke::new(1.0_f32, pal.line))
                .inner_margin(egui::Margin::symmetric(8, 6)),
        )
        .show_inside(ui, |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.add_enabled_ui(dev.is_some(), |ui| {
                    if styled_btn(ui, pal, Some("package"), &tr!("Cài APK"), BtnKind::Default)
                        .on_hover_text(tr!("Cài APK vào máy đang phóng to (đang đồng bộ: cài cho cả nhóm). Có thể kéo thả tệp APK vào cửa sổ."))
                        .clicked()
                    {
                        out.pick_apks = Some(menu_ids.clone());
                    }
                    if styled_btn(ui, pal, Some("apps"), &tr!("Ứng dụng"), BtnKind::Default).clicked() {
                        if let Some(d) = dev {
                            out.open_apps = Some((vec![d.id.clone()], d.id.clone()));
                        }
                    }
                    if styled_btn(ui, pal, Some("folder"), &tr!("Tệp"), BtnKind::Default).clicked() {
                        if let Some(d) = dev {
                            out.open_files = Some(d.id.clone());
                        }
                    }
                    if styled_btn(ui, pal, Some("info"), &tr!("Thông tin"), BtnKind::Default).clicked() {
                        if let Some(d) = dev {
                            out.open_info = Some(d.id.clone());
                        }
                    }
                    if styled_btn(ui, pal, Some("monitor"), "scrcpy", BtnKind::Default)
                        .on_hover_text(tr!("Mở cửa sổ scrcpy gốc"))
                        .clicked()
                    {
                        if let Some(d) = dev {
                            out.open_scrcpy = Some(d.id.clone());
                        }
                    }
                });
            });
        });

    let body_h = ui.available_height().max(160.0);
    let body_w = ui.available_width();

    ui.allocate_ui(Vec2::new(body_w, body_h), |ui| {
        ui.add_space(6.0);
        ui.horizontal(|ui| {
            let (vw, vh) = v_tex
                .as_ref()
                .map(|(_, t)| (t.w.max(1) as f32, t.h.max(1) as f32))
                .or_else(|| {
                    dev.and_then(|d| {
                        let w = d.video_w.load(Ordering::Relaxed);
                        let h = d.video_h.load(Ordering::Relaxed);
                        if w > 0 && h > 0 {
                            Some((w as f32, h as f32))
                        } else {
                            None
                        }
                    })
                })
                .unwrap_or((9.0, 18.5));
            let avail_h = (body_h - 16.0).max(180.0);
            let max_w = (body_w - 64.0).max(180.0);
            let mut scr_h = avail_h;
            let mut scr_w = scr_h * vw / vh;
            if scr_w > max_w {
                scr_w = max_w;
                scr_h = scr_w * vh / vw;
            }
            let total_group_w = scr_w + 46.0;
            let pad_left = ((body_w - total_group_w) * 0.5).max(8.0);
            ui.add_space(pad_left);

            // Khung màn hình lớn
            let (screen_rect, scr_resp) =
                ui.allocate_exact_size(Vec2::new(scr_w.round(), scr_h.round()), Sense::click_and_drag());
            let painter = ui.painter_at(screen_rect);
            painter.rect_filled(screen_rect, CornerRadius::same(8), Color32::BLACK);

            let has_tex = if let Some((_, tex)) = v_tex {
                painter.image(
                    tex.handle.id(),
                    screen_rect,
                    Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                    Color32::WHITE,
                );
                true
            } else {
                false
            };

            // Lớp phủ chờ kết nối / mở luồng nét
            let wait_msg: Option<String> = if let Some(d) = dev {
                let st = d.inner.read().status.clone();
                let err = d.inner.read().error.clone();
                if st == "offline" {
                    Some(tr!("Mất kết nối — đang chờ máy kết nối lại…"))
                } else if !d.is_online() && !err.is_empty() {
                    Some(tr!(&err))
                } else if !has_tex {
                    Some(tr!("Đang mở luồng nét…"))
                } else {
                    None
                }
            } else {
                let pend = manager.devices().into_iter().find(|x| x.pending);
                if let Some(p) = pend {
                    let e = p.inner.read().error.clone();
                    Some(if !e.is_empty() {
                        tr!(&e)
                    } else {
                        tr!("Đang chờ điện thoại… (cắm USB và bật Gỡ lỗi USB)")
                    })
                } else {
                    Some(tr!("Đang chờ điện thoại… (cắm USB và bật Gỡ lỗi USB)"))
                }
            };

            if let Some(msg_txt) = wait_msg {
                painter.rect_filled(
                    screen_rect,
                    CornerRadius::same(8),
                    Color32::from_rgba_unmultiplied(0, 0, 0, 0x99),
                );
                let gal = painter.layout(
                    msg_txt,
                    FontId::proportional(12.5),
                    Color32::from_rgb(0xCC, 0xD0, 0xDD),
                    (screen_rect.width() - 24.0).max(80.0),
                );
                painter.galley(
                    Pos2::new(
                        screen_rect.center().x - gal.size().x * 0.5,
                        screen_rect.center().y - gal.size().y * 0.5,
                    ),
                    gal,
                    Color32::from_rgb(0xCC, 0xD0, 0xDD),
                );
            }

            // Tương tác chuột trên màn hình lớn
            if !popup_open && scr_resp.hovered() {
                *hovered_viewer = true;
                ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                let notches = peek_raw_wheel_notches(ui.ctx());
                if notches.abs() > 0.05 {
                    consume_wheel_events(ui.ctx());
                    if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                        let (nx, ny) = norm_in_rect(screen_rect, pos, true);
                        let v = notches.clamp(-16.0, 16.0);
                        for t in &targets {
                            if let Some(s) = t.control_session() {
                                s.scroll(nx, ny, 0.0, v);
                            }
                        }
                    }
                }
            }
            if !popup_open && (scr_resp.secondary_clicked() || scr_resp.clicked_by(PointerButton::Extra1)) {
                act_targets(&targets, "back");
            }
            if !popup_open && scr_resp.middle_clicked() {
                act_targets(&targets, "home");
            }
            if !popup_open
                && dev.is_some()
                && touch_state.is_none()
                && (scr_resp.drag_started_by(PointerButton::Primary)
                    || (scr_resp.is_pointer_button_down_on()
                        && ui.input(|i| i.pointer.primary_pressed())))
            {
                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                    let pinch = ui.input(|i| i.modifiers.alt);
                    let (nx, ny) = norm_in_rect(screen_rect, pos, true);
                    let now = clock_epoch.elapsed().as_secs_f64() * 1000.0;
                    let seq = next_touch_seq();
                    send_touch(&targets, pinch, msg::ACTION_DOWN, nx, ny);
                    *touch_state = Some(TouchDragState {
                        seq,
                        targets: targets.clone(),
                        screen_rect,
                        pinch,
                        viewer: true,
                        lifted: false,
                        pending: None,
                        last_move_ms: now,
                        track: vec![(now, Pos2::new(nx as f32, ny as f32))],
                    });
                }
            }

            // Cột nút công cụ bên phải màn hình lớn
            ui.add_space(6.0);
            egui::ScrollArea::vertical()
                .id_salt("viewer_tools")
                .max_height(scr_h)
                .show(ui, |ui| {
                    ui.vertical(|ui| {
                        ui.spacing_mut().item_spacing.y = 4.0;
                        let tools: &[Option<(&str, &str, &str)>] = &[
                            Some(("back", "back", "Quay lại (chuột phải)")),
                            Some(("home", "home", "Màn hình chính (chuột giữa)")),
                            Some(("recents", "recents", "Đa nhiệm")),
                            None,
                            Some(("power", "power", "Nguồn")),
                            Some(("volup", "volup", "Tăng âm lượng")),
                            Some(("voldown", "voldown", "Giảm âm lượng")),
                            Some(("rotate", "rotate", "Xoay màn hình")),
                            None,
                            Some(("notif", "bell", "Kéo thanh thông báo")),
                            Some(("unlock", "unlock", "Bật màn hình + vuốt mở khoá")),
                            Some(("screenoff", "screenoff", "Tắt màn hình thật (vẫn xem)")),
                            Some(("screenon", "sun", "Bật màn hình thật")),
                            None,
                            Some(("@paste", "clipboard", "Dán clipboard máy tính (Ctrl+V)")),
                            Some(("@shotclip", "shotcopy", "Chụp màn hình vào clipboard (dán bằng Ctrl+V)")),
                            Some(("@shot", "camera", "Chụp và tải ảnh")),
                        ];
                        let busy = shot_busy.load(Ordering::Relaxed);
                        for item in tools {
                            let Some((act, ic, tip)) = item else {
                                ui.add_space(6.0);
                                continue;
                            };
                            let is_shot = *act == "@shotclip" || *act == "@shot";
                            let resp = ui
                                .add_enabled_ui(!(is_shot && busy) && dev.is_some(), |ui| {
                                    let b = egui::Button::new(
                                        RichText::new(icon(ic)).size(14.0).color(pal.text),
                                    )
                                    .fill(pal.bg3)
                                    .stroke(egui::Stroke::new(1.0_f32, pal.line))
                                    .corner_radius(CornerRadius::same(7))
                                    .min_size(Vec2::new(36.0, 33.0));
                                    ui.add(b)
                                })
                                .inner
                                .on_hover_text(tr!(tip));

                            if resp.clicked() {
                                match *act {
                                    "@paste" => {
                                        out.paste_targets = Some(targets.clone());
                                    }
                                    "@shotclip" => {
                                        if let Some(d) = dev {
                                            spawn_shot_to_clipboard(manager.clone(), d.clone(), shot_busy.clone());
                                        }
                                    }
                                    "@shot" => {
                                        if let Some(d) = dev {
                                            spawn_save_shot(manager.clone(), d.clone(), false, shot_busy.clone());
                                        }
                                    }
                                    named => act_targets(&targets, named),
                                }
                            }
                        }
                    });
                });
        });
    });

    // Kéo chạm trên màn hình lớn
    if touch_state.as_ref().map(|t| t.viewer).unwrap_or(false) {
        let primary_down = ui.input(|i| i.pointer.primary_down());
        let cur_pos = ui.input(|i| i.pointer.latest_pos());
        let now = clock_epoch.elapsed().as_secs_f64() * 1000.0;
        if primary_down {
            if let (Some(t), Some(pos)) = (touch_state.as_mut(), cur_pos) {
                let (nx, ny) = norm_in_rect(t.screen_rect, pos, false);
                drag_touch_step(t, nx, ny, now);
            }
        } else if let Some(t) = touch_state.take() {
            let (nx, ny) = cur_pos
                .map(|p| norm_in_rect(t.screen_rect, p, true))
                .unwrap_or((0.5, 0.5));
            end_touch_step(t, nx, ny, now);
        }
    }

    let _ = Align2::CENTER_CENTER;
    out
}

pub fn act_targets(targets: &[Arc<PhoneDevice>], act: &str) {
    for d in targets {
        if let Some(rec) = d.inner.read().recovery.clone() {
            helpers::act_on_recovery(&rec, act);
        } else if let Some(s) = d.control_session() {
            helpers::act_on_session(&s, act);
        }
    }
}

async fn capture_png(d: &PhoneDevice) -> Result<Vec<u8>, String> {
    let addr = d
        .active_addr()
        .ok_or_else(|| tr!("Máy đang mất kết nối"))?;
    let png = adb::exec_out(&addr, "screencap -p", 30_000).await?;
    if png.len() < 100 || png[1] != 0x50 {
        return Err(tr!("ảnh không hợp lệ"));
    }
    Ok(png)
}

pub fn spawn_shot_to_clipboard(
    mgr: Arc<DeviceManager>,
    d: Arc<PhoneDevice>,
    busy: Arc<AtomicBool>,
) {
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        match capture_png(&d).await {
            Ok(png) => match win32::clipboard_set_png_and_dib(&png) {
                Ok(()) => mgr.toast(tr!("Đã chép ảnh màn hình — dán bằng Ctrl+V"), false),
                Err(e) => mgr.toast(format!("{}{e}", tr!("Không chép được ảnh vào clipboard: ")), true),
            },
            Err(e) => mgr.toast(format!("{}{e}", tr!("Không chép được ảnh vào clipboard: ")), true),
        }
        busy.store(false, Ordering::Release);
    });
}

pub fn spawn_save_shot(
    mgr: Arc<DeviceManager>,
    d: Arc<PhoneDevice>,
    open_after: bool,
    busy: Arc<AtomicBool>,
) {
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        match capture_png(&d).await {
            Ok(png) => {
                let dir = PathBuf::from(&store().state.read().settings.screenshot_dir);
                let _ = std::fs::create_dir_all(&dir);
                let lbl = d.label();
                let mdl = d.inner.read().model.clone();
                let name = if !lbl.is_empty() { lbl } else { mdl };
                let file = dir.join(format!(
                    "{:03}_{}_{}.png",
                    d.num(),
                    helpers::safe_name(&name),
                    Local::now().format("%Y%m%d-%H%M%S")
                ));
                match tokio::fs::write(&file, &png).await {
                    Ok(()) => {
                        let s = file.to_string_lossy().into_owned();
                        if open_after {
                            win32::open_in_shell(&s);
                        } else {
                            mgr.toast(tr!("Đã lưu ảnh: {0}", s), false);
                        }
                    }
                    Err(e) => mgr.toast(e.to_string(), true),
                }
            }
            Err(e) => mgr.toast(e, true),
        }
        busy.store(false, Ordering::Release);
    });
}
