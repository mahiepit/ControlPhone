#![cfg_attr(not(test), windows_subsystem = "windows")]

mod actions;
mod adb;
mod ffmpeg;
mod helpers;
mod i18n;
mod manager;
mod recovery;
mod scrcpy;
mod store;
mod ui;
mod win32;

use std::sync::OnceLock;
use std::time::Duration;

use chrono::Local;
use parking_lot::Mutex;

use crate::store::store;
use crate::ui::app::{ControlPhoneApp, StartupMode};

static LAST_ERR: OnceLock<Mutex<(String, u64)>> = OnceLock::new();

pub fn log_error(where_tag: &str, err_msg: &str) {
    let text = format!("{where_tag}: {err_msg}");
    let now = scrcpy::now_ms();
    {
        let mut g = LAST_ERR
            .get_or_init(|| Mutex::new((String::new(), 0)))
            .lock();
        if g.0 == text && now.saturating_sub(g.1) < 10_000 {
            return;
        }
        *g = (text.clone(), now);
    }
    let dir = store().data_dir.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    let file = dir.join("errors.log");
    if file.metadata().map(|m| m.len() > 512 * 1024).unwrap_or(false) {
        let _ = std::fs::remove_file(&file);
    }
    let entry = format!(
        "===== {} · v3.0.4 (Rust) · {text}\n\n",
        Local::now().format("%Y-%m-%d %H:%M:%S")
    );
    let _ = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(file)
        .and_then(|mut f| std::io::Write::write_all(&mut f, entry.as_bytes()));
}

fn parse_startup_args() -> (bool, StartupMode) {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let is_restart = args.iter().any(|a| a == "--restart");
    let mut mode = StartupMode::Ask;
    if let Some(i) = args.iter().position(|a| a == "--mode") {
        match args.get(i + 1).map(|s| s.as_str()) {
            Some("all") => mode = StartupMode::All,
            Some("pick") => mode = StartupMode::Pick,
            Some("single") => {
                if let Some(addr) = args.get(i + 2) {
                    mode = StartupMode::Single(addr.clone());
                } else {
                    mode = StartupMode::Pick;
                }
            }
            _ => {}
        }
    }
    (is_restart, mode)
}

fn main() {
    let (is_restart, startup_mode) = parse_startup_args();
    let selftest = std::env::var("CP_SELFTEST")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .is_some();

    let _single_guard = if !selftest {
        match win32::SingleInstance::acquire(is_restart) {
            Some(g) => Some(g),
            None => return,
        }
    } else {
        None
    };

    std::panic::set_hook(Box::new(|info| {
        let bt = std::backtrace::Backtrace::force_capture();
        log_error("panic", &format!("{info}\n{bt}"));
    }));

    store().load();
    let pref_lang = store().ui.read().lang.clone();
    i18n::init(if pref_lang.is_empty() {
        None
    } else {
        Some(pref_lang.as_str())
    });

    // Khởi tạo runtime đa luồng Tokio cho toàn bộ kết nối ADB, Scrcpy, FFmpeg blocking pool và quét LAN
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .thread_name("cp-worker")
        .build()
        .expect("Tokio runtime");
    let _rt_guard = rt.enter();

    let icon = std::sync::Arc::new(egui::IconData {
        rgba: win32::app_icon_rgba_64(),
        width: 64,
        height: 64,
    });
    let mut viewport = egui::ViewportBuilder::default()
        .with_title("ControlPhone")
        .with_icon(icon)
        .with_inner_size([1500.0, 920.0])
        .with_min_inner_size([900.0, 560.0])
        .with_drag_and_drop(true);

    if selftest {
        viewport = viewport
            .with_maximized(false)
            .with_inner_size([1600.0, 960.0])
            .with_position([40.0, 40.0]);
    } else {
        viewport = viewport.with_maximized(true);
    }

    let native_options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Wgpu,
        ..Default::default()
    };

    let _ = eframe::run_native(
        "ControlPhone",
        native_options,
        Box::new(move |cc| Ok(Box::new(ControlPhoneApp::new(cc, startup_mode)))),
    );

    store().flush();
    store().flush_ui();
    if !selftest && store().state.read().settings.kill_adb_on_exit {
        let _ = rt.block_on(async {
            tokio::time::timeout(Duration::from_secs(3), adb::shutdown_server_on_exit()).await
        });
    } else {
        adb::kill_all_running_procs();
    }
    rt.shutdown_timeout(Duration::from_millis(500));
}
