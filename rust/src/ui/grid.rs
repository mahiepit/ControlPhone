use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{
    Align2, Color32, ColorImage, CornerRadius, FontId, Key, Modifiers, MouseWheelUnit,
    PointerButton, Pos2, Rect, Sense, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, Vec2,
};

static TOUCH_SEQ: AtomicU64 = AtomicU64::new(1);

pub fn next_touch_seq() -> u64 {
    TOUCH_SEQ.fetch_add(1, Ordering::AcqRel) + 1
}

use crate::helpers;
use crate::manager::{DeviceManager, PhoneDevice};
use crate::scrcpy::msg;
use crate::tr;
use crate::ui::{icon, Palette};

/// Giữ thứ tự ô ổn định bằng Longest Increasing Subsequence (đổi số 1 máy chỉ dời đúng 1 ô).
pub fn sync_grid_order(shown: &mut Vec<String>, target: &[String]) -> usize {
    let mut ops = 0usize;
    let want: HashSet<&str> = target.iter().map(|s| s.as_str()).collect();
    for i in (0..shown.len()).rev() {
        if !want.contains(shown[i].as_str()) {
            shown.remove(i);
            ops += 1;
        }
    }
    let mut pos: HashMap<&str, usize> = HashMap::with_capacity(shown.len());
    for (i, s) in shown.iter().enumerate() {
        pos.insert(s.as_str(), i);
    }
    let present: Vec<&str> = target
        .iter()
        .map(|s| s.as_str())
        .filter(|s| pos.contains_key(s))
        .collect();
    let indices: Vec<usize> = present.iter().map(|s| pos[s]).collect();
    let keep: HashSet<String> = lis_indices(&indices)
        .into_iter()
        .map(|k| present[k].to_string())
        .collect();

    for &id in &present {
        if keep.contains(id) {
            continue;
        }
        if let Some(j) = shown.iter().position(|x| x == id) {
            if j + 1 != shown.len() {
                let v = shown.remove(j);
                shown.push(v);
                ops += 1;
            }
        }
    }
    for (i, want_id) in target.iter().enumerate() {
        if i < shown.len() && &shown[i] == want_id {
            continue;
        }
        if let Some(j) = shown.iter().position(|x| x == want_id) {
            let v = shown.remove(j);
            shown.insert(i, v);
        } else {
            shown.insert(i, want_id.clone());
        }
        ops += 1;
    }
    ops
}

fn lis_indices(a: &[usize]) -> Vec<usize> {
    if a.is_empty() {
        return Vec::new();
    }
    let mut tails: Vec<usize> = Vec::new();
    let mut prev: Vec<isize> = vec![-1; a.len()];
    for i in 0..a.len() {
        let mut lo = 0usize;
        let mut hi = tails.len();
        while lo < hi {
            let m = (lo + hi) / 2;
            if a[tails[m]] < a[i] {
                lo = m + 1;
            } else {
                hi = m;
            }
        }
        prev[i] = if lo > 0 { tails[lo - 1] as isize } else { -1 };
        if lo == tails.len() {
            tails.push(i);
        } else {
            tails[lo] = i;
        }
    }
    let mut res = Vec::new();
    let mut k = tails.last().map(|&x| x as isize).unwrap_or(-1);
    while k >= 0 {
        res.push(k as usize);
        k = prev[k as usize];
    }
    res
}

pub struct TouchDragState {
    pub seq: u64,
    pub targets: Vec<Arc<PhoneDevice>>,
    pub screen_rect: Rect,
    pub pinch: bool,
    pub viewer: bool,
    pub lifted: bool,
    pub pending: Option<Pos2>,
    pub last_move_ms: f64,
    pub track: Vec<(f64, Pos2)>,
}

pub struct MarqueeDragState {
    pub start: Pos2,
    pub current: Pos2,
    pub add: bool,
    pub base: HashSet<String>,
    pub click_id: Option<String>,
    pub moved: bool,
}

pub struct TileTexture {
    pub handle: TextureHandle,
    pub w: u32,
    pub h: u32,
}

#[derive(Default)]
pub struct GridInteractionOut {
    pub open_viewer: Option<String>,
    pub context_menu_device: Option<(String, Pos2)>,
    pub zoom_tile_factor: Option<f32>,
}

fn clock_ms(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

pub fn send_touch(targets: &[Arc<PhoneDevice>], pinch: bool, action: u8, nx: f64, ny: f64) {
    for d in targets {
        if let Some(rec) = d.inner.read().recovery.clone() {
            rec.touch(action, nx, ny);
            continue;
        }
        if let Some(s) = d.control_session() {
            if pinch {
                s.touch(action, nx, ny, 1);
                s.touch(action, 1.0 - nx, 1.0 - ny, 2);
            } else {
                s.touch(action, nx, ny, msg::POINTER_ID_GENERIC_FINGER);
            }
        }
    }
}

pub fn drag_touch_step(t: &mut TouchDragState, raw_nx: f64, raw_ny: f64, now_ms: f64) {
    if t.lifted {
        return;
    }
    let cx = raw_nx.clamp(0.0, 1.0);
    let cy = raw_ny.clamp(0.0, 1.0);
    let m = 0.01;
    if raw_nx < -m || raw_nx > 1.0 + m || raw_ny < -m || raw_ny > 1.0 + m {
        t.pending = None;
        send_touch(&t.targets, t.pinch, msg::ACTION_MOVE, cx, cy);
        send_touch(&t.targets, t.pinch, msg::ACTION_UP, cx, cy);
        t.lifted = true;
        return;
    }
    let pt = Pos2::new(cx as f32, cy as f32);
    t.track.push((now_ms, pt));
    while t.track.len() > 2 && now_ms - t.track[0].0 > 200.0 {
        t.track.remove(0);
    }
    t.pending = Some(pt);
    if now_ms - t.last_move_ms < 8.0 {
        return;
    }
    t.last_move_ms = now_ms;
    t.pending = None;
    send_touch(&t.targets, t.pinch, msg::ACTION_MOVE, cx, cy);
}

pub fn end_touch_step(mut t: TouchDragState, raw_nx: f64, raw_ny: f64, now_ms: f64) {
    if t.lifted {
        return;
    }
    let mut cx = raw_nx.clamp(0.0, 1.0);
    let mut cy = raw_ny.clamp(0.0, 1.0);
    if let Some(pend) = t.pending.take() {
        cx = pend.x as f64;
        cy = pend.y as f64;
        send_touch(&t.targets, t.pinch, msg::ACTION_MOVE, cx, cy);
    }
    if let Some((vx, vy)) = fling_velocity(&t, now_ms) {
        let last = t.track.last().unwrap().1;
        let targets = t.targets;
        let pinch = t.pinch;
        let seq = t.seq;
        tokio::spawn(async move {
            let mut px = last.x as f64;
            let mut py = last.y as f64;
            for i in 0..3 {
                if i > 0 {
                    tokio::time::sleep(Duration::from_millis(12)).await;
                }
                // Nếu người dùng vừa đặt ngón tay cho cú vuốt tiếp theo thì dừng ngay để không gửi ACTION_UP nhầm giữa chừng!
                if TOUCH_SEQ.load(Ordering::Acquire) != seq {
                    return;
                }
                let dt = 0.012;
                px = (px + vx * dt).clamp(0.0, 1.0);
                py = (py + vy * dt).clamp(0.0, 1.0);
                send_touch(&targets, pinch, msg::ACTION_MOVE, px, py);
            }
            if TOUCH_SEQ.load(Ordering::Acquire) == seq {
                send_touch(&targets, pinch, msg::ACTION_UP, px, py);
            }
        });
    } else {
        send_touch(&t.targets, t.pinch, msg::ACTION_UP, cx, cy);
    }
}

fn fling_velocity(t: &TouchDragState, now_ms: f64) -> Option<(f64, f64)> {
    if t.track.len() < 3 {
        return None;
    }
    let &(last_t, last_p) = t.track.last()?;
    if now_ms - last_t > 90.0 {
        return None;
    }
    let mut first = t.track[0];
    for i in (0..t.track.len() - 1).rev() {
        first = t.track[i];
        if last_t - first.0 >= 40.0 {
            break;
        }
    }
    let dt = (last_t - first.0) / 1000.0;
    if dt < 0.015 {
        return None;
    }
    let vx = (last_p.x - first.1.x) as f64 / dt;
    let vy = (last_p.y - first.1.y) as f64 / dt;
    let speed = (vx * vx + vy * vy).sqrt();
    if speed >= 1.2 {
        Some((vx, vy))
    } else {
        None
    }
}

/// Đọc nấc lăn chuột vật lý trực tiếp từ hàng đợi sự kiện (không bị `egui` nuốt khi giữ Ctrl hoặc Shift!).
pub fn peek_raw_wheel_notches(ctx: &egui::Context) -> f32 {
    ctx.input(|i| {
        let mut notches = 0.0f32;
        for ev in &i.events {
            if let egui::Event::MouseWheel { unit, delta, .. } = ev {
                let raw = if delta.y.abs() >= delta.x.abs() {
                    delta.y
                } else {
                    delta.x
                };
                notches += match unit {
                    MouseWheelUnit::Line => raw,
                    MouseWheelUnit::Point => raw / 40.0,
                    MouseWheelUnit::Page => raw * 6.0,
                };
            }
        }
        notches
    })
}

pub fn consume_wheel_events(ctx: &egui::Context) {
    ctx.input_mut(|i| {
        i.smooth_scroll_delta = Vec2::ZERO;
        i.raw_scroll_delta = Vec2::ZERO;
        i.events
            .retain(|ev| !matches!(ev, egui::Event::MouseWheel { .. } | egui::Event::Zoom(_)));
    });
}

/// Cập nhật GPU textures cho các ô có khung hình mới, nhả khoá FrameBuffer trong <7 µs và dùng `from_rgba_premultiplied` (0 phép chia/pixel), giới hạn 6ms/nhịp!
pub fn upload_dirty_textures(
    ctx: &egui::Context,
    manager: &DeviceManager,
    devices: &[Arc<PhoneDevice>],
    textures: &mut HashMap<String, TileTexture>,
    rr_cursor: &mut usize,
    scratch_rgba: &mut Vec<u8>,
) {
    if devices.is_empty()
        || !manager.live.load(Ordering::Relaxed)
        || manager.minimized.load(Ordering::Relaxed)
    {
        return;
    }
    let count = devices.len();
    if *rr_cursor >= count {
        *rr_cursor = 0;
    }
    let start = Instant::now();
    for step in 0..count {
        let idx = (*rr_cursor + step) % count;
        let d = &devices[idx];
        let mut uploaded = false;
        if let Some(fb) = d.frames() {
            if let Some((w, h)) = fb.take_into(scratch_rgba) {
                let img = ColorImage::from_rgba_premultiplied([w as usize, h as usize], scratch_rgba);
                match textures.get_mut(&d.id) {
                    Some(tex) => {
                        tex.handle.set(img, TextureOptions::LINEAR);
                        tex.w = w;
                        tex.h = h;
                    }
                    None => {
                        let handle =
                            ctx.load_texture(format!("tile_{}", d.id), img, TextureOptions::LINEAR);
                        textures.insert(d.id.clone(), TileTexture { handle, w, h });
                    }
                }
                uploaded = true;
            }
        }
        if uploaded && start.elapsed() >= Duration::from_millis(6) {
            *rr_cursor = (idx + 1) % count;
            ctx.request_repaint();
            return;
        }
    }
    *rr_cursor = 0;
}

#[allow(clippy::too_many_arguments)]
pub fn render_grid(
    ui: &mut Ui,
    pal: &Palette,
    clock_epoch: Instant,
    manager: &Arc<DeviceManager>,
    shown_devices: &[Arc<PhoneDevice>],
    selected: &mut HashSet<String>,
    last_clicked_id: &mut Option<String>,
    last_plain_click: &mut Option<(String, HashSet<String>, Instant)>,
    sync_active: bool,
    viewer_id: Option<&str>,
    tile_w: f32,
    textures: &HashMap<String, TileTexture>,
    touch_state: &mut Option<TouchDragState>,
    marquee_state: &mut Option<MarqueeDragState>,
    hover_dev_id: &mut Option<String>,
    hover_since: &mut Option<Instant>,
    boosted_id: &mut Option<String>,
    popup_open: bool,
) -> GridInteractionOut {
    let mut out = GridInteractionOut::default();
    let modifiers = ui.input(|i| i.modifiers);
    let wheel_notches = if !popup_open {
        peek_raw_wheel_notches(ui.ctx())
    } else {
        0.0
    };

    // Ctrl + lăn chuột: phóng to / thu nhỏ ô trên lưới
    if !popup_open
        && modifiers.ctrl
        && wheel_notches.abs() > 0.05
        && ui.rect_contains_pointer(ui.max_rect())
    {
        consume_wheel_events(ui.ctx());
        out.zoom_tile_factor = Some(if wheel_notches > 0.0 { 1.1 } else { 1.0 / 1.1 });
    }

    let avail_w = (ui.available_width() - 12.0).max(tile_w + 10.0);
    let cols = ((avail_w / (tile_w + 10.0)).floor() as usize).max(1);
    let live = manager.live.load(Ordering::Relaxed);
    let minimized = ui.ctx().input(|i| i.viewport().minimized.unwrap_or(false));

    let mut tile_rects: Vec<(String, Rect)> = Vec::with_capacity(shown_devices.len());
    let mut visible_ids: HashSet<String> = HashSet::new();
    let mut new_hovered_screen: Option<Arc<PhoneDevice>> = None;
    let mut any_spinning = false;

    let scroll_out = egui::ScrollArea::vertical()
        .id_salt("phone_grid_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            let clip = ui.clip_rect().expand2(Vec2::new(0.0, 150.0));
            ui.add_space(4.0);

            for chunk in shown_devices.chunks(cols) {
                ui.horizontal(|ui| {
                    ui.add_space(4.0);
                    ui.spacing_mut().item_spacing = Vec2::new(10.0, 10.0);
                    for d in chunk {
                        let aspect = if let Some(tex) = textures.get(&d.id) {
                            if tex.w > 0 {
                                tex.h as f32 / tex.w as f32
                            } else {
                                2.055
                            }
                        } else {
                            let vw = d.video_w.load(Ordering::Relaxed);
                            let vh = d.video_h.load(Ordering::Relaxed);
                            if vw > 0 && vh > 0 {
                                vh as f32 / vw as f32
                            } else {
                                2.055
                            }
                        };
                        let inner_w = (tile_w - 4.0).max(40.0);
                        let screen_h = (inner_w * aspect).round().max(60.0);
                        let total_h = 22.0 + screen_h + 4.0;

                        let (tile_rect, _) =
                            ui.allocate_exact_size(Vec2::new(tile_w, total_h), Sense::hover());
                        tile_rects.push((d.id.clone(), tile_rect));

                        let in_view = !minimized && tile_rect.intersects(clip);
                        if in_view {
                            visible_ids.insert(d.id.clone());
                        }
                        if !tile_rect.intersects(clip.expand(200.0)) {
                            continue;
                        }

                        let is_sel = selected.contains(&d.id);
                        let is_act = viewer_id == Some(d.id.as_str());
                        let (border_w, border_col): (f32, Color32) = if is_act {
                            (2.0, pal.ok)
                        } else if is_sel {
                            (2.0, if sync_active { pal.warn } else { pal.accent })
                        } else {
                            (1.0, pal.line)
                        };

                        let painter = ui.painter_at(tile_rect);
                        painter.rect_filled(tile_rect, CornerRadius::same(5), pal.bg2);

                        let head_rect = Rect::from_min_size(
                            tile_rect.min + Vec2::new(2.0, 2.0),
                            Vec2::new(tile_w - 4.0, 22.0),
                        );
                        let screen_rect = Rect::from_min_size(
                            Pos2::new(tile_rect.min.x + 2.0, head_rect.max.y),
                            Vec2::new(tile_w - 4.0, screen_h),
                        );

                        // Vẽ thanh tiêu đề ô
                        draw_tile_header(ui, &painter, pal, d, head_rect);

                        // Vẽ màn hình điện thoại (GPU Direct3D 12 texture!)
                        painter.rect_filled(screen_rect, CornerRadius::ZERO, pal.bg3);
                        if let Some(tex) = textures.get(&d.id) {
                            painter.image(
                                tex.handle.id(),
                                screen_rect,
                                Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                                Color32::WHITE,
                            );
                        }

                        // Vẽ lớp phủ trạng thái (nếu có)
                        let (ov_kind, ov_title, ov_sub) = d.overlay_info(live);
                        if !ov_kind.is_empty() {
                            if ov_kind == "spin" {
                                any_spinning = true;
                            }
                            draw_tile_overlay(ui, &painter, pal, d, screen_rect, &ov_kind, &ov_title, &ov_sub);
                        }

                        painter.rect_stroke(
                            tile_rect,
                            CornerRadius::same(5),
                            Stroke::new(border_w, border_col),
                            StrokeKind::Inside,
                        );

                        // Tương tác thanh tiêu đề ô
                        let head_resp = ui.interact(
                            head_rect,
                            ui.id().with(("tile_head", &d.id)),
                            Sense::click_and_drag(),
                        );
                        if head_resp.hovered() {
                            let di = d.inner.read();
                            let tip = format!(
                                "{}\n{} · Android {}\n{}{}\n\n{}",
                                d.display_name(),
                                di.model,
                                di.android,
                                di.transports
                                    .iter()
                                    .map(|(k, v)| format!("{}: {k}", v.to_ascii_uppercase()))
                                    .collect::<Vec<_>>()
                                    .join("\n"),
                                if di.ip.is_empty() {
                                    String::new()
                                } else {
                                    format!("\nIP: {}", di.ip)
                                },
                                tr!("Click: chọn máy này · Ctrl+click: thêm/bớt vào nhóm · Nhấp đúp: mở lớn · Chuột phải: menu")
                            );
                            drop(di);
                            head_resp.clone().on_hover_text(tip);
                        }
                        if !popup_open {
                            if head_resp.secondary_clicked() {
                                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                                    out.context_menu_device = Some((d.id.clone(), pos));
                                }
                            } else if head_resp.double_clicked() && !d.pending {
                                // Khôi phục nhóm chọn trước cú click đầu tiên của nhấp đúp (giữ đồng bộ nhóm khi mở màn hình lớn!)
                                if let Some((prev_id, prev_sel, ts)) = last_plain_click.take() {
                                    if prev_id == d.id && ts.elapsed() <= Duration::from_millis(700) {
                                        *selected = prev_sel;
                                    }
                                }
                                out.open_viewer = Some(d.id.clone());
                            } else if head_resp.clicked() && !d.pending {
                                if !modifiers.ctrl && !modifiers.shift {
                                    *last_plain_click =
                                        Some((d.id.clone(), selected.clone(), Instant::now()));
                                } else {
                                    *last_plain_click = None;
                                }
                                handle_select_click(
                                    &d.id,
                                    modifiers,
                                    shown_devices,
                                    selected,
                                    last_clicked_id,
                                );
                            } else if head_resp.drag_started_by(PointerButton::Primary) {
                                if let Some(pos) = ui.input(|i| i.pointer.press_origin()) {
                                    *marquee_state = Some(MarqueeDragState {
                                        start: pos,
                                        current: pos,
                                        add: modifiers.ctrl || modifiers.shift,
                                        base: selected.clone(),
                                        click_id: if d.pending { None } else { Some(d.id.clone()) },
                                        moved: false,
                                    });
                                }
                            }
                        }

                        // Tương tác màn hình điện thoại (chuột = ngón tay!)
                        let scr_resp = ui.interact(
                            screen_rect,
                            ui.id().with(("tile_scr", &d.id)),
                            Sense::click_and_drag(),
                        );
                        if !popup_open && scr_resp.hovered() && d.is_online() {
                            ui.ctx().set_cursor_icon(egui::CursorIcon::PointingHand);
                            new_hovered_screen = Some(d.clone());

                            // Shift + lăn chuột = cuộn dọc trong điện thoại
                            if modifiers.shift && !modifiers.ctrl && wheel_notches.abs() > 0.05 {
                                consume_wheel_events(ui.ctx());
                                if let Some(pos) = ui.input(|i| i.pointer.hover_pos()) {
                                    let (nx, ny) = norm_in_rect(screen_rect, pos, true);
                                    let v = wheel_notches.clamp(-16.0, 16.0);
                                    for t in targets_for(d, manager, selected, sync_active) {
                                        if let Some(s) = t.control_session() {
                                            s.scroll(nx, ny, 0.0, v);
                                        }
                                    }
                                }
                            }
                        }
                        if !popup_open && scr_resp.secondary_clicked() {
                            if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                                out.context_menu_device = Some((d.id.clone(), pos));
                            }
                        }
                        if !popup_open && scr_resp.middle_clicked() && !d.pending && d.is_online() {
                            if !selected.contains(&d.id) {
                                selected.clear();
                                selected.insert(d.id.clone());
                                *last_clicked_id = Some(d.id.clone());
                            }
                            for t in targets_for(d, manager, selected, sync_active) {
                                if let Some(rec) = t.inner.read().recovery.clone() {
                                    helpers::act_on_recovery(&rec, "home");
                                } else if let Some(s) = t.control_session() {
                                    helpers::act_on_session(&s, "home");
                                }
                            }
                        }
                        if !popup_open
                            && scr_resp.clicked_by(PointerButton::Extra1)
                            && !d.pending
                            && d.is_online()
                        {
                            for t in targets_for(d, manager, selected, sync_active) {
                                if let Some(rec) = t.inner.read().recovery.clone() {
                                    helpers::act_on_recovery(&rec, "back");
                                } else if let Some(s) = t.control_session() {
                                    helpers::act_on_session(&s, "back");
                                }
                            }
                        }

                        if !popup_open && (modifiers.ctrl || modifiers.shift) {
                            if scr_resp.clicked() && !d.pending {
                                handle_select_click(
                                    &d.id,
                                    modifiers,
                                    shown_devices,
                                    selected,
                                    last_clicked_id,
                                );
                            } else if scr_resp.drag_started_by(PointerButton::Primary) {
                                if let Some(pos) = ui.input(|i| i.pointer.press_origin()) {
                                    *marquee_state = Some(MarqueeDragState {
                                        start: pos,
                                        current: pos,
                                        add: true,
                                        base: selected.clone(),
                                        click_id: if d.pending { None } else { Some(d.id.clone()) },
                                        moved: false,
                                    });
                                }
                            }
                        } else if !popup_open
                            && !d.pending
                            && touch_state.is_none()
                            && marquee_state.is_none()
                            && (scr_resp.drag_started_by(PointerButton::Primary)
                                || (scr_resp.is_pointer_button_down_on()
                                    && ui.input(|i| i.pointer.primary_pressed())))
                        {
                            if !selected.contains(&d.id) {
                                selected.clear();
                                selected.insert(d.id.clone());
                                *last_clicked_id = Some(d.id.clone());
                            }
                            if d.is_online() {
                                if let Some(pos) = ui.input(|i| i.pointer.interact_pos()) {
                                    let targets = targets_for(d, manager, selected, sync_active);
                                    let pinch = modifiers.alt;
                                    let (nx, ny) = norm_in_rect(screen_rect, pos, true);
                                    manager.set_boost(d, true);
                                    *boosted_id = Some(d.id.clone());
                                    let now = clock_ms(clock_epoch);
                                    let seq = next_touch_seq();
                                    send_touch(&targets, pinch, msg::ACTION_DOWN, nx, ny);
                                    *touch_state = Some(TouchDragState {
                                        seq,
                                        targets,
                                        screen_rect,
                                        pinch,
                                        viewer: false,
                                        lifted: false,
                                        pending: None,
                                        last_move_ms: now,
                                        track: vec![(now, Pos2::new(nx as f32, ny as f32))],
                                    });
                                }
                            }
                        }
                    }
                });
                ui.add_space(10.0);
            }

            // Kéo trên khoảng trống của lưới -> bắt đầu chọn khung (marquee) hoặc bấm bỏ chọn
            let bg_space = ui.available_rect_before_wrap();
            if !popup_open && bg_space.height() > 4.0 {
                let bg_resp = ui.allocate_rect(bg_space, Sense::click_and_drag());
                if bg_resp.clicked() && !modifiers.ctrl && !modifiers.shift {
                    selected.clear();
                } else if bg_resp.drag_started_by(PointerButton::Primary) {
                    if let Some(pos) = ui.input(|i| i.pointer.press_origin()) {
                        *marquee_state = Some(MarqueeDragState {
                            start: pos,
                            current: pos,
                            add: modifiers.ctrl || modifiers.shift,
                            base: selected.clone(),
                            click_id: None,
                            moved: false,
                        });
                    }
                }
            }
        });

    if any_spinning && !minimized {
        ui.ctx().request_repaint_after(Duration::from_millis(50));
    }

    // Cập nhật trạng thái visible cho từng máy (tự đóng băng FFmpeg decoder cho ô khuất!)
    for d in manager.devices() {
        let vis = visible_ids.contains(&d.id);
        manager.set_visible(&d, vis);
    }

    // Xử lý kéo chạm đang diễn ra trên ô lưới
    if touch_state.as_ref().map(|t| !t.viewer).unwrap_or(false) {
        let primary_down = ui.input(|i| i.pointer.primary_down());
        let cur_pos = ui.input(|i| i.pointer.latest_pos());
        let now = clock_ms(clock_epoch);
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

    // Xử lý kéo khung chọn nhiều máy (marquee) — nếu chuột chỉ rung nhẹ < 6px thì coi như cú click chọn bình thường!
    if let Some(mq) = marquee_state.as_mut() {
        if let Some(pos) = ui.input(|i| i.pointer.latest_pos()) {
            mq.current = pos;
        }
        let box_rect = Rect::from_two_pos(mq.start, mq.current);
        if box_rect.width() >= 6.0 || box_rect.height() >= 6.0 {
            mq.moved = true;
        }
        if mq.moved {
            selected.clear();
            if mq.add {
                selected.extend(mq.base.iter().cloned());
            }
            for (id, r) in &tile_rects {
                if r.intersects(box_rect) {
                    if let Some(d) = manager.get(id) {
                        if !d.pending {
                            selected.insert(id.clone());
                        }
                    }
                }
            }
            let painter = ui.painter_at(scroll_out.inner_rect);
            painter.rect_filled(box_rect, CornerRadius::same(3), pal.accent_soft);
            painter.rect_stroke(
                box_rect,
                CornerRadius::same(3),
                Stroke::new(1.0_f32, pal.accent),
                StrokeKind::Inside,
            );
        }
        if !ui.input(|i| i.pointer.primary_down()) {
            let finished = marquee_state.take().unwrap();
            if !finished.moved {
                if let Some(cid) = finished.click_id {
                    if !modifiers.ctrl && !modifiers.shift {
                        *last_plain_click =
                            Some((cid.clone(), finished.base, Instant::now()));
                    }
                    handle_select_click(
                        &cid,
                        modifiers,
                        shown_devices,
                        selected,
                        last_clicked_id,
                    );
                } else if !finished.add {
                    selected.clear();
                }
            }
        }
    }

    // Hover dwell 150 ms -> bật luồng tăng tốc 30 fps cho máy dưới con trỏ
    let new_id = new_hovered_screen.as_ref().map(|d| d.id.clone());
    if new_id != *hover_dev_id {
        if let Some(old_id) = boosted_id.take() {
            if Some(&old_id) != new_id.as_ref() {
                if let Some(old_d) = manager.get(&old_id) {
                    manager.set_boost(&old_d, false);
                }
            }
        }
        *hover_dev_id = new_id;
        *hover_since = new_hovered_screen.as_ref().map(|_| Instant::now());
    }
    if let (Some(d), Some(since)) = (&new_hovered_screen, *hover_since) {
        if boosted_id.as_deref() != Some(d.id.as_str()) {
            if since.elapsed().as_millis() >= 150 {
                manager.set_boost(d, true);
                *boosted_id = Some(d.id.clone());
            } else {
                ui.ctx()
                    .request_repaint_after(std::time::Duration::from_millis(80));
            }
        }
    }

    out
}

pub fn norm_in_rect(r: Rect, p: Pos2, clamp: bool) -> (f64, f64) {
    let w = r.width().max(1.0) as f64;
    let h = r.height().max(1.0) as f64;
    let nx = (p.x - r.min.x) as f64 / w;
    let ny = (p.y - r.min.y) as f64 / h;
    if clamp {
        (nx.clamp(0.0, 1.0), ny.clamp(0.0, 1.0))
    } else {
        (nx, ny)
    }
}

pub fn targets_for(
    d: &Arc<PhoneDevice>,
    manager: &Arc<DeviceManager>,
    selected: &HashSet<String>,
    sync_active: bool,
) -> Vec<Arc<PhoneDevice>> {
    let mut res = vec![d.clone()];
    if sync_active && selected.contains(&d.id) {
        for id in selected {
            if id != &d.id {
                if let Some(other) = manager.get(id) {
                    if other.is_online() {
                        res.push(other);
                    }
                }
            }
        }
    }
    res
}

fn handle_select_click(
    id: &str,
    modifiers: Modifiers,
    shown_devices: &[Arc<PhoneDevice>],
    selected: &mut HashSet<String>,
    last_clicked_id: &mut Option<String>,
) {
    if modifiers.shift {
        if let Some(prev) = last_clicked_id.as_deref() {
            let a = shown_devices.iter().position(|d| d.id == prev);
            let b = shown_devices.iter().position(|d| d.id == id);
            if let (Some(a), Some(b)) = (a, b) {
                if !modifiers.ctrl {
                    selected.clear();
                }
                for d in &shown_devices[a.min(b)..=a.max(b)] {
                    if !d.pending {
                        selected.insert(d.id.clone());
                    }
                }
                *last_clicked_id = Some(id.to_string());
                return;
            }
        }
    }
    if modifiers.ctrl {
        if !selected.remove(id) {
            selected.insert(id.to_string());
        }
    } else {
        selected.clear();
        selected.insert(id.to_string());
    }
    *last_clicked_id = Some(id.to_string());
}

fn draw_tile_header(
    _ui: &Ui,
    painter: &egui::Painter,
    pal: &Palette,
    d: &PhoneDevice,
    rect: Rect,
) {
    let cy = rect.center().y;
    let num_str = if d.pending {
        "?".to_string()
    } else {
        format!("{:02}", d.num())
    };
    let num_galley = painter.layout_no_wrap(num_str, FontId::proportional(12.0), pal.accent);
    let num_w = num_galley.size().x;
    painter.galley(
        Pos2::new(rect.min.x + 6.0, cy - num_galley.size().y * 0.5),
        num_galley,
        pal.accent,
    );

    // Các huy hiệu bên phải (vẽ từ phải sang trái)
    let mut right_x = rect.max.x - 5.0;
    let di = d.inner.read();

    // Pin %
    if let Some(bat) = di.battery {
        let bat_col = if di.charging {
            pal.ok
        } else if bat <= 20 {
            pal.bad
        } else {
            pal.muted
        };
        let b_gal = painter.layout_no_wrap(format!("{bat}%"), FontId::proportional(11.0), bat_col);
        right_x -= b_gal.size().x;
        painter.galley(
            Pos2::new(right_x, cy - b_gal.size().y * 0.5),
            b_gal,
            bat_col,
        );
        right_x -= 4.0;
    }

    // Huy hiệu Root "R"
    if di.root {
        let pill = Rect::from_min_size(Pos2::new(right_x - 14.0, cy - 7.0), Vec2::new(14.0, 14.0));
        painter.rect_filled(
            pill,
            CornerRadius::same(3),
            Color32::from_rgba_unmultiplied(0xFF, 0x9F, 0x1C, 0x33),
        );
        painter.text(
            pill.center(),
            Align2::CENTER_CENTER,
            "R",
            FontId::proportional(10.0),
            pal.warn,
        );
        right_x -= 18.0;
    }

    let has_wifi = di.transports.values().any(|v| v == "wifi");
    let has_usb = di.transports.values().any(|v| v == "usb");
    let act_type = di
        .active_addr
        .as_ref()
        .and_then(|a| di.transports.get(a))
        .cloned();
    drop(di);

    // Biểu tượng WiFi
    if has_wifi {
        let col = if act_type.as_deref() == Some("wifi") {
            pal.accent
        } else {
            pal.muted.gamma_multiply(0.45)
        };
        right_x -= 13.0;
        painter.text(
            Pos2::new(right_x + 6.0, cy),
            Align2::CENTER_CENTER,
            icon("wifi"),
            FontId::proportional(11.5),
            col,
        );
        right_x -= 3.0;
    }

    // Biểu tượng USB
    if has_usb {
        let col = if act_type.as_deref() == Some("usb") {
            pal.text
        } else {
            pal.muted.gamma_multiply(0.45)
        };
        right_x -= 13.0;
        painter.text(
            Pos2::new(right_x + 6.0, cy),
            Align2::CENTER_CENTER,
            icon("usb"),
            FontId::proportional(11.5),
            col,
        );
        right_x -= 3.0;
    }

    // Biểu tượng Bàn phím PC
    if d.pc_keyboard_on() {
        right_x -= 14.0;
        painter.text(
            Pos2::new(right_x + 6.0, cy),
            Align2::CENTER_CENTER,
            icon("keyboard"),
            FontId::proportional(11.5),
            pal.accent,
        );
        right_x -= 3.0;
    }

    // Tên hiển thị ở giữa (cắt gọn nếu hẹp)
    let name_left = rect.min.x + 11.0 + num_w;
    let max_name_w = (right_x - name_left - 4.0).max(10.0);
    let mut job = egui::text::LayoutJob::simple_singleline(
        d.display_name(),
        FontId::proportional(12.0),
        pal.text,
    );
    job.wrap.max_width = max_name_w;
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    let galley = painter.layout_job(job);
    painter.galley(
        Pos2::new(name_left, cy - galley.size().y * 0.5),
        galley,
        pal.text,
    );
}

#[allow(clippy::too_many_arguments)]
fn draw_tile_overlay(
    ui: &Ui,
    painter: &egui::Painter,
    _pal: &Palette,
    d: &PhoneDevice,
    rect: Rect,
    kind: &str,
    title: &str,
    sub: &str,
) {
    let alpha = if kind == "soft" { 0x88 } else { 0xB8 };
    painter.rect_filled(
        rect,
        CornerRadius::ZERO,
        Color32::from_rgba_unmultiplied(0, 0, 0, alpha),
    );
    let center = rect.center();
    let fg = Color32::from_rgb(0xE6, 0xE8, 0xEE);
    let sub_fg = Color32::from_rgb(0xAA, 0xB0, 0xC0);

    if kind == "spin" {
        let t = ui.input(|i| i.time) as f32;
        let base_ang = t * 5.2;
        let r = 11.0f32;
        let c = Pos2::new(center.x, center.y - 16.0);
        let pts: Vec<Pos2> = (0..=18)
            .map(|k| {
                let a = base_ang + (k as f32 / 18.0) * 4.4;
                Pos2::new(c.x + r * a.cos(), c.y + r * a.sin())
            })
            .collect();
        painter.add(egui::Shape::line(pts, Stroke::new(2.4_f32, fg)));
    } else {
        let ic = match kind {
            "err" => {
                if d.pending {
                    icon("shield")
                } else {
                    icon("plug")
                }
            }
            "soft" => {
                if d.zoomed() {
                    icon("maximize")
                } else {
                    icon("pause")
                }
            }
            _ => icon("pause"),
        };
        painter.text(
            Pos2::new(center.x, center.y - 18.0),
            Align2::CENTER_CENTER,
            ic,
            FontId::proportional(20.0),
            fg,
        );
    }

    let max_w = (rect.width() - 16.0).max(40.0);
    let mut y = center.y + 2.0;
    if !title.is_empty() {
        let gal = painter.layout(title.to_string(), FontId::proportional(11.5), fg, max_w);
        let h = gal.size().y;
        painter.galley(Pos2::new(center.x - gal.size().x * 0.5, y), gal, fg);
        y += h + 3.0;
    }
    if !sub.is_empty() {
        let gal = painter.layout(sub.to_string(), FontId::proportional(10.5), sub_fg, max_w);
        painter.galley(Pos2::new(center.x - gal.size().x * 0.5, y), gal, sub_fg);
    }
}

pub fn special_android_keycode(k: Key, mods: Modifiers) -> i32 {
    match k {
        Key::Enter => 66,
        Key::Backspace => 67,
        Key::Delete => 112,
        Key::Tab => 61,
        Key::ArrowUp => 19,
        Key::ArrowDown => 20,
        Key::ArrowLeft => 21,
        Key::ArrowRight => 22,
        Key::Home => 122,
        Key::End => 123,
        Key::PageUp => 92,
        Key::PageDown => 93,
        Key::Insert => 124,
        _ if mods.ctrl || mods.alt => {
            // A..Z -> 29..54, Num0..Num9 -> 7..16
            let letters = [
                Key::A, Key::B, Key::C, Key::D, Key::E, Key::F, Key::G, Key::H, Key::I, Key::J,
                Key::K, Key::L, Key::M, Key::N, Key::O, Key::P, Key::Q, Key::R, Key::S, Key::T,
                Key::U, Key::V, Key::W, Key::X, Key::Y, Key::Z,
            ];
            if let Some(pos) = letters.iter().position(|x| *x == k) {
                return 29 + pos as i32;
            }
            let digits = [
                Key::Num0, Key::Num1, Key::Num2, Key::Num3, Key::Num4, Key::Num5, Key::Num6,
                Key::Num7, Key::Num8, Key::Num9,
            ];
            if let Some(pos) = digits.iter().position(|x| *x == k) {
                return 7 + pos as i32;
            }
            0
        }
        _ => 0,
    }
}

pub fn android_meta_state(mods: Modifiers) -> i32 {
    (if mods.shift { 0x41 } else { 0 })
        | (if mods.ctrl { 0x3000 } else { 0 })
        | (if mods.alt { 0x12 } else { 0 })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_order_lis_moves_only_changed_items() {
        let names: Vec<String> = (1..=39).map(|i| format!("x{i}")).collect();
        let mut col = names.clone();
        let mut t1 = col.clone();
        let moved = t1.remove(5);
        t1.insert(30, moved);
        let ops = sync_grid_order(&mut col, &t1);
        assert_eq!(col, t1);
        assert!(ops <= 2, "ops={ops}");

        assert_eq!(sync_grid_order(&mut col, &t1), 0);

        // 200 random shuffles/insertions/removals always converge to exact target
        let mut seed = 7u64;
        let mut next_rnd = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as usize
        };
        for _ in 0..200 {
            let take = next_rnd() % 39;
            let mut target = Vec::new();
            for i in 0..take {
                let cand = format!("x{}", (next_rnd() + i) % 50);
                if !target.contains(&cand) {
                    target.push(cand);
                }
            }
            sync_grid_order(&mut col, &target);
            assert_eq!(col, target);
        }
    }
}
