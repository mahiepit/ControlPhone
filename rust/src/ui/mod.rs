pub mod app;
pub mod dialogs;
pub mod grid;
pub mod viewer;

use std::path::Path;
use std::sync::Arc;

use egui::{Color32, Context, CornerRadius, FontData, FontDefinitions, FontFamily, RichText, Stroke, Ui, Visuals};

#[derive(Clone, Copy, Debug)]
pub struct Palette {
    pub dark: bool,
    pub bg: Color32,
    pub bg2: Color32,
    pub bg3: Color32,
    pub line: Color32,
    pub text: Color32,
    pub muted: Color32,
    pub accent: Color32,
    pub accent_soft: Color32,
    pub ok: Color32,
    pub warn: Color32,
    pub bad: Color32,
    pub hover: Color32,
}

impl Palette {
    pub fn from_theme(theme: &str) -> Self {
        if theme == "light" {
            Self {
                dark: false,
                bg: Color32::from_rgb(0xF4, 0xF6, 0xFA),
                bg2: Color32::from_rgb(0xFF, 0xFF, 0xFF),
                bg3: Color32::from_rgb(0xEE, 0xF1, 0xF6),
                line: Color32::from_rgb(0xD8, 0xDD, 0xE7),
                text: Color32::from_rgb(0x1B, 0x1F, 0x29),
                muted: Color32::from_rgb(0x6A, 0x71, 0x83),
                accent: Color32::from_rgb(0x33, 0x66, 0xFF),
                accent_soft: Color32::from_rgba_unmultiplied(0x33, 0x66, 0xFF, 0x26),
                ok: Color32::from_rgb(0x1E, 0x9E, 0x58),
                warn: Color32::from_rgb(0xE0, 0x86, 0x00),
                bad: Color32::from_rgb(0xD9, 0x3C, 0x39),
                hover: Color32::from_rgb(0xE3, 0xE8, 0xF2),
            }
        } else {
            Self {
                dark: true,
                bg: Color32::from_rgb(0x0F, 0x11, 0x15),
                bg2: Color32::from_rgb(0x17, 0x1A, 0x21),
                bg3: Color32::from_rgb(0x1F, 0x23, 0x2C),
                line: Color32::from_rgb(0x2A, 0x2F, 0x3B),
                text: Color32::from_rgb(0xE6, 0xE8, 0xEE),
                muted: Color32::from_rgb(0x8A, 0x90, 0xA2),
                accent: Color32::from_rgb(0x4F, 0x7C, 0xFF),
                accent_soft: Color32::from_rgba_unmultiplied(0x4F, 0x7C, 0xFF, 0x33),
                ok: Color32::from_rgb(0x2F, 0xBF, 0x71),
                warn: Color32::from_rgb(0xFF, 0x9F, 0x1C),
                bad: Color32::from_rgb(0xF2, 0x5F, 0x5C),
                hover: Color32::from_rgb(0x26, 0x2B, 0x36),
            }
        }
    }

    pub fn apply_to_ctx(&self, ctx: &Context) {
        let mut vis = if self.dark {
            Visuals::dark()
        } else {
            Visuals::light()
        };
        vis.panel_fill = self.bg;
        vis.window_fill = self.bg2;
        vis.extreme_bg_color = self.bg;
        vis.faint_bg_color = self.bg3;
        vis.override_text_color = Some(self.text);
        vis.window_stroke = Stroke::new(1.0_f32, self.line);
        vis.window_corner_radius = CornerRadius::same(10);
        vis.menu_corner_radius = CornerRadius::same(8);

        vis.widgets.noninteractive.bg_fill = self.bg2;
        vis.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, self.line);
        vis.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, self.text);
        vis.widgets.noninteractive.corner_radius = CornerRadius::same(7);

        vis.widgets.inactive.bg_fill = self.bg3;
        vis.widgets.inactive.weak_bg_fill = self.bg3;
        vis.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, self.line);
        vis.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, self.text);
        vis.widgets.inactive.corner_radius = CornerRadius::same(7);

        vis.widgets.hovered.bg_fill = self.hover;
        vis.widgets.hovered.weak_bg_fill = self.hover;
        vis.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, self.accent);
        vis.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, self.text);
        vis.widgets.hovered.corner_radius = CornerRadius::same(7);

        vis.widgets.active.bg_fill = self.accent;
        vis.widgets.active.weak_bg_fill = self.accent;
        vis.widgets.active.bg_stroke = Stroke::new(1.0_f32, self.accent);
        vis.widgets.active.fg_stroke = Stroke::new(1.0_f32, self.text);
        vis.widgets.active.corner_radius = CornerRadius::same(7);

        vis.selection.bg_fill = self.accent;
        vis.selection.stroke = Stroke::new(1.0_f32, Color32::WHITE);
        ctx.set_visuals(vis);

        let mut style = (*ctx.style()).clone();
        style.spacing.item_spacing = egui::vec2(6.0, 6.0);
        style.spacing.button_padding = egui::vec2(9.0, 5.0);
        ctx.set_style(style);
    }
}

/// Nạp font hệ thống Windows: Segoe UI (tiếng Việt sắc nét) + Segoe Fluent/MDL2 Icons + Microsoft YaHei/JhengHei (tiếng Trung).
pub fn setup_fonts(ctx: &Context) {
    let mut fonts = FontDefinitions::default();
    let win_fonts = Path::new(r"C:\Windows\Fonts");

    if let Ok(bytes) = std::fs::read(win_fonts.join("segoeui.ttf")) {
        fonts
            .font_data
            .insert("segoeui".to_string(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Proportional)
            .or_default()
            .insert(0, "segoeui".to_string());
    }

    // Font biểu tượng Segoe Fluent Icons (Win11) hoặc Segoe MDL2 Assets (Win10/11)
    for icon_file in ["SegIcons.ttf", "segmdl2.ttf"] {
        let p = win_fonts.join(icon_file);
        if let Ok(bytes) = std::fs::read(&p) {
            fonts
                .font_data
                .insert("segicons".to_string(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .push("segicons".to_string());
            fonts
                .families
                .insert(FontFamily::Name("icons".into()), vec!["segicons".to_string()]);
            break;
        }
    }

    // Fallback chữ Hán (zh-CN / zh-TW) từ Windows (không làm phình kích thước file exe)
    for cjk_file in ["msyh.ttc", "msjh.ttc"] {
        let p = win_fonts.join(cjk_file);
        if let Ok(bytes) = std::fs::read(&p) {
            fonts
                .font_data
                .insert(cjk_file.to_string(), Arc::new(FontData::from_owned(bytes)));
            fonts
                .families
                .entry(FontFamily::Proportional)
                .or_default()
                .push(cjk_file.to_string());
            break;
        }
    }

    if let Ok(bytes) = std::fs::read(win_fonts.join("consola.ttf")) {
        fonts
            .font_data
            .insert("consolas".to_string(), Arc::new(FontData::from_owned(bytes)));
        fonts
            .families
            .entry(FontFamily::Monospace)
            .or_default()
            .insert(0, "consolas".to_string());
    }

    ctx.set_fonts(fonts);
}

pub fn icon(name: &str) -> &'static str {
    match name {
        "sidebar" => "\u{E700}",
        "phone" => "\u{E8EA}",
        "download" => "\u{E896}",
        "eye" => "\u{E890}",
        "pause" => "\u{E769}",
        "play" => "\u{E768}",
        "grid" => "\u{F0E2}",
        "fit" => "\u{E9A6}",
        "heart" => "\u{EB51}",
        "moon" => "\u{E708}",
        "sun" => "\u{E706}",
        "settings" => "\u{E713}",
        "search" => "\u{E721}",
        "checksq" => "\u{E8B3}",
        "square" => "\u{E739}",
        "invert" => "\u{E8AB}",
        "back" => "\u{E72B}",
        "home" => "\u{E80F}",
        "recents" => "\u{E8A9}",
        "power" => "\u{E7E8}",
        "voldown" => "\u{E993}",
        "volup" => "\u{E995}",
        "unlock" => "\u{E785}",
        "screenoff" => "\u{E7F4}",
        "type" => "\u{E8D2}",
        "clipboard" => "\u{E77F}",
        "apps" => "\u{E71D}",
        "package" => "\u{E7B8}",
        "upload" => "\u{E898}",
        "link" => "\u{E71B}",
        "terminal" => "\u{E756}",
        "camera" => "\u{E722}",
        "more" => "\u{E712}",
        "left" => "\u{E76B}",
        "right" => "\u{E76C}",
        "x" => "\u{E711}",
        "rotate" => "\u{E7AD}",
        "bell" => "\u{EA8F}",
        "shotcopy" => "\u{E8C8}",
        "folder" => "\u{E8B7}",
        "info" => "\u{E946}",
        "monitor" => "\u{E7F4}",
        "wifi" => "\u{E701}",
        "wifioff" => "\u{EB5E}",
        "usb" => "\u{E88E}",
        "scan" => "\u{E8FE}",
        "key" => "\u{E8D7}",
        "refresh" => "\u{E72C}",
        "eraser" => "\u{E75C}",
        "tag" => "\u{E8EC}",
        "plus" => "\u{E710}",
        "plug" => "\u{E7BA}",
        "hash" => "\u{E8EF}",
        "shield" => "\u{EA18}",
        "trash" => "\u{E74D}",
        "file" => "\u{E8A5}",
        "check" => "\u{E73E}",
        "copy" => "\u{E8C8}",
        "zap" => "\u{E945}",
        "stop" => "\u{E71A}",
        "maximize" => "\u{E740}",
        "globe" => "\u{E774}",
        "up" => "\u{E74A}",
        "mute" => "\u{E74F}",
        "warn" => "\u{E7BA}",
        "keyboard" => "\u{E765}",
        "chevdown" => "\u{E70D}",
        _ => "\u{E10C}",
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum BtnKind {
    Default,
    Primary,
    Danger,
    DangerFill,
    Ghost,
}

pub fn styled_btn(
    ui: &mut Ui,
    pal: &Palette,
    ic: Option<&str>,
    label: &str,
    kind: BtnKind,
) -> egui::Response {
    let text = match ic {
        Some(i) if !label.is_empty() => format!("{}  {}", icon(i), label),
        Some(i) => icon(i).to_string(),
        None => label.to_string(),
    };
    let (fill, fg, border) = match kind {
        BtnKind::Default => (pal.bg3, pal.text, pal.line),
        BtnKind::Primary => (pal.accent, Color32::WHITE, pal.accent),
        BtnKind::Danger => (pal.bg3, pal.bad, pal.line),
        BtnKind::DangerFill => (pal.bad, Color32::WHITE, pal.bad),
        BtnKind::Ghost => (Color32::TRANSPARENT, pal.text, Color32::TRANSPARENT),
    };
    let btn = egui::Button::new(RichText::new(text).size(12.5).color(fg))
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(7))
        .min_size(egui::vec2(0.0, 29.0));
    ui.add(btn)
}

pub fn icon_btn(ui: &mut Ui, pal: &Palette, ic: &str, ghost: bool) -> egui::Response {
    let fill = if ghost { Color32::TRANSPARENT } else { pal.bg3 };
    let border = if ghost { Color32::TRANSPARENT } else { pal.line };
    let btn = egui::Button::new(RichText::new(icon(ic)).size(14.0).color(pal.text))
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(7))
        .min_size(egui::vec2(31.0, 29.0));
    ui.add(btn)
}

pub fn fmt_size(n: u64) -> String {
    if n < 1024 {
        format!("{n} B")
    } else if n < 1048576 {
        format!("{:.1} KB", n as f64 / 1024.0)
    } else if n < 1073741824 {
        format!("{:.1} MB", n as f64 / 1048576.0)
    } else {
        format!("{:.2} GB", n as f64 / 1073741824.0)
    }
}
