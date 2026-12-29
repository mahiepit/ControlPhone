use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use base64::Engine;
use chrono::Local;
use parking_lot::Mutex;
use regex::Regex;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::task::AbortHandle;

use crate::adb;
use crate::recovery::{self, RecoverySession};
use crate::scrcpy::{key, msg, ScrcpySession};
use crate::store::store;
use crate::win32::find_asset;

/// Giữ 1 chỗ trong Semaphore nhưng tự động nhả sau `max_ms` để máy/cáp bị treo không làm nghẽn cả dàn 100 máy;
/// tự huỷ timer ngay khi xong sớm để không tích luỹ task ngủ trong Tokio!
pub struct TimedSlot {
    permit: Arc<Mutex<Option<OwnedSemaphorePermit>>>,
    abort: AbortHandle,
}

impl TimedSlot {
    pub async fn acquire(sem: &Arc<Semaphore>, max_ms: u64) -> Option<Self> {
        let p = sem.clone().acquire_owned().await.ok()?;
        let holder = Arc::new(Mutex::new(Some(p)));
        let h2 = holder.clone();
        let jh = tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(max_ms)).await;
            let _ = h2.lock().take();
        });
        Some(Self {
            permit: holder,
            abort: jh.abort_handle(),
        })
    }

    pub fn release(&self) {
        self.abort.abort();
        let _ = self.permit.lock().take();
    }
}

impl Drop for TimedSlot {
    fn drop(&mut self) {
        self.release();
    }
}

pub fn safe_name(s: &str) -> String {
    static RE: OnceLock<Regex> = OnceLock::new();
    let re = RE.get_or_init(|| Regex::new(r#"[\\/:*?"<>|\s]+"#).unwrap());
    let cleaned = re.replace_all(s, "_");
    cleaned.chars().take(80).collect()
}

// ==================== AUTOBOOT (box phone không nút nguồn) ====================

pub const AUTOBOOT_RC: &str = concat!(
    "# Boxphone: no power button. If the phone ever lands in charger mode (LPM)\n",
    "# because the cable is plugged in, reboot straight into Android.\n",
    "# Plain \"reboot\" (no reason): the Samsung bootloader treats it as a normal boot.\n",
    "on charger\n",
    "    setprop sys.powerctl reboot\n",
);

const AUTOBOOT_SCRIPT: &str = concat!(
    "SRC=${1:-/data/local/tmp/n9autoboot.rc}\n",
    "DST=/system/etc/init/n9autoboot.rc\n",
    "[ -s \"$SRC\" ] || { echo \"FAIL: missing $SRC\"; exit 1; }\n",
    "[ -d /system/etc/init ] || { echo \"FAIL: no /system/etc/init\"; exit 1; }\n",
    "if cmp -s \"$SRC\" \"$DST\" 2>/dev/null; then echo \"OK: da co san\"; exit 0; fi\n",
    "MP=/; grep -q ' /system ' /proc/mounts && MP=/system\n",
    "RW=0; grep \" $MP \" /proc/mounts | grep -qE '[ ,]rw[ ,]' && RW=1\n",
    "[ $RW = 1 ] || mount -o rw,remount $MP || { echo \"FAIL: remount $MP\"; exit 1; }\n",
    "cat \"$SRC\" > \"$DST\" && chmod 644 \"$DST\" && chown 0:0 \"$DST\" && chcon u:object_r:system_file:s0 \"$DST\"\n",
    "sync\n",
    "[ $RW = 1 ] || mount -o ro,remount $MP 2>/dev/null\n",
    "cmp -s \"$SRC\" \"$DST\" && echo \"OK: da cai $(ls -lZ $DST)\" || echo \"FAIL: verify\"\n",
);

static AUTOBOOT_DONE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
static AUTOBOOT_RUNNING: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

struct AutobootRunGuard(String);
impl Drop for AutobootRunGuard {
    fn drop(&mut self) {
        if let Some(m) = AUTOBOOT_RUNNING.get() {
            m.lock().remove(&self.0);
        }
    }
}

pub fn autoboot_applies(root: bool, sdk: i32) -> bool {
    root && sdk >= 24
}

pub fn autoboot_done(id: &str) -> bool {
    AUTOBOOT_DONE
        .get_or_init(|| Mutex::new(HashSet::new()))
        .lock()
        .contains(id)
}

pub async fn autoboot_ensure(id: &str, addr: &str) -> (bool, String) {
    if autoboot_done(id) {
        return (true, "OK: da co san".to_string());
    }
    {
        let mut run = AUTOBOOT_RUNNING
            .get_or_init(|| Mutex::new(HashSet::new()))
            .lock();
        if !run.insert(id.to_string()) {
            return (false, "đang cài".to_string());
        }
    }
    let _run_guard = AutobootRunGuard(id.to_string());

    let b64 = base64::engine::general_purpose::STANDARD;
    let cmd = format!(
        "echo {} | base64 -d > /data/local/tmp/n9autoboot.rc && \
         echo {} | base64 -d > /data/local/tmp/install-autoboot.sh && \
         su -c 'sh /data/local/tmp/install-autoboot.sh /data/local/tmp/n9autoboot.rc' 2>&1",
        b64.encode(AUTOBOOT_RC.as_bytes()),
        b64.encode(AUTOBOOT_SCRIPT.as_bytes()),
    );
    let o = adb::shell(addr, &cmd, 30_000)
        .await
        .unwrap_or_else(|e| format!("FAIL: {e}"));

    let line = o
        .lines()
        .map(|l| l.trim())
        .rev()
        .find(|l| l.starts_with("OK:") || l.starts_with("FAIL:"))
        .map(|s| s.to_string())
        .unwrap_or_else(|| format!("FAIL: {}", o.trim()));
    let ok = line.starts_with("OK:");
    if ok {
        AUTOBOOT_DONE
            .get_or_init(|| Mutex::new(HashSet::new()))
            .lock()
            .insert(id.to_string());
    }
    if !ok || !line.starts_with("OK: da co san") {
        let log_dir = store().data_dir.join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let entry = format!(
            "{} · {id} ({addr}): {line}\n",
            Local::now().format("%Y-%m-%d %H:%M:%S")
        );
        let _ = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_dir.join("autoboot.log"))
            .and_then(|mut f| std::io::Write::write_all(&mut f, entry.as_bytes()));
    }
    (ok, line)
}

// ==================== PC KEYBOARD ("chỉ nhập từ PC") ====================

pub const PC_KBD_PKG: &str = "com.controlphone.keyboard";
pub const PC_KBD_IME: &str = "com.controlphone.keyboard/.PcKeyboard";

fn pc_kbd_apk() -> Option<PathBuf> {
    find_asset(&[
        "ControlPhoneKeyboard.apk",
        "native/keyboard/ControlPhoneKeyboard.apk",
    ])
}

pub async fn pckbd_current_ime(addr: &str) -> String {
    adb::shell(addr, "settings get secure default_input_method", 15_000)
        .await
        .unwrap_or_default()
        .trim()
        .to_string()
}

pub async fn pckbd_enable(addr: &str) -> (bool, String, Option<String>) {
    let prev = pckbd_current_ime(addr).await;
    let pm_path = adb::shell(addr, &format!("pm path {PC_KBD_PKG}"), 15_000)
        .await
        .unwrap_or_default();
    if pm_path.trim().is_empty() {
        let Some(apk) = pc_kbd_apk() else {
            return (false, "Không thấy ControlPhoneKeyboard.apk".to_string(), None);
        };
        let mut args = adb::sel(addr);
        args.extend([
            "install".to_string(),
            "-r".to_string(),
            apk.to_string_lossy().into_owned(),
        ]);
        let (_, out) = adb::run_adb(&args, 120_000, None).await;
        if !out.contains("Success") {
            return (false, format!("Không cài được bàn phím: {out}"), None);
        }
    }
    let mut o = String::new();
    for _ in 0..15 {
        o = adb::shell(addr, &format!("ime enable {PC_KBD_IME} 2>&1"), 15_000)
            .await
            .unwrap_or_default();
        if !o.contains("Unknown input method") {
            break;
        }
        tokio::time::sleep(Duration::from_millis(1000)).await;
    }
    if o.contains("Unknown input method") {
        return (false, o.trim().to_string(), None);
    }
    let _ = adb::shell(addr, &format!("ime set {PC_KBD_IME} 2>&1"), 15_000).await;
    let now = pckbd_current_ime(addr).await;
    if now != PC_KBD_IME {
        return (false, format!("Không chọn được bàn phím: {now}"), None);
    }
    (
        true,
        "Đã tắt bàn phím điện thoại — chỉ nhập từ PC".to_string(),
        if prev == PC_KBD_IME || prev.is_empty() || prev == "null" {
            None
        } else {
            Some(prev)
        },
    )
}

pub async fn pckbd_disable(addr: &str, prev: Option<&str>) -> (bool, String) {
    let list_raw = adb::shell(addr, "ime list -s", 15_000)
        .await
        .unwrap_or_default();
    let enabled: Vec<String> = list_raw
        .lines()
        .map(|l| l.trim().to_string())
        .filter(|l| !l.is_empty() && l != PC_KBD_IME)
        .collect();
    let target = prev
        .filter(|p| !p.is_empty() && *p != "null" && *p != PC_KBD_IME)
        .map(|s| s.to_string())
        .or_else(|| {
            enabled
                .iter()
                .find(|x| !x.to_ascii_lowercase().contains("voice"))
                .cloned()
        })
        .or_else(|| enabled.first().cloned());
    let Some(target) = target else {
        return (false, "Không có bàn phím nào khác đang bật".to_string());
    };
    let q_target = adb::shell_quote(&target);
    if !enabled.contains(&target) {
        let _ = adb::shell(addr, &format!("ime enable {q_target} 2>&1"), 15_000).await;
    }
    let _ = adb::shell(addr, &format!("ime set {q_target} 2>&1"), 15_000).await;
    let _ = adb::shell(addr, &format!("ime disable {PC_KBD_IME} 2>&1"), 15_000).await;
    let now = pckbd_current_ime(addr).await;
    if now == target {
        (true, format!("Đã bật lại bàn phím điện thoại: {target}"))
    } else {
        (false, format!("Không chọn lại được bàn phím: {now}"))
    }
}

pub async fn pckbd_ensure(addr: &str) {
    if pckbd_current_ime(addr).await != PC_KBD_IME {
        let _ = pckbd_enable(addr).await;
    }
}

// ==================== APK BUNDLE (.apks / .xapk / .apkm + OBB) ====================

static BUNDLE_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct ApkBundle {
    pub apks: Vec<PathBuf>,
    pub obbs: Vec<(PathBuf, String)>,
    dir: PathBuf,
}

impl ApkBundle {
    pub fn is_bundle(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| matches!(e.to_ascii_lowercase().as_str(), "apks" | "xapk" | "apkm"))
            .unwrap_or(false)
    }

    pub fn is_installable(path: &Path) -> bool {
        path.extension()
            .and_then(|e| e.to_str())
            .map(|e| matches!(e.to_ascii_lowercase().as_str(), "apk" | "apks" | "xapk" | "apkm"))
            .unwrap_or(false)
    }

    pub fn extract(file: &Path) -> Result<Arc<Self>, String> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_millis())
            .unwrap_or(0);
        let seq = BUNDLE_SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir()
            .join("ControlPhone-apk")
            .join(format!("{}-{stamp}-{seq}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;

        let res = Self::extract_into(file, &dir);
        match res {
            Ok((apks, obbs)) => Ok(Arc::new(Self { apks, obbs, dir })),
            Err(e) => {
                let _ = std::fs::remove_dir_all(&dir);
                Err(e)
            }
        }
    }

    fn extract_into(
        file: &Path,
        dir: &Path,
    ) -> Result<(Vec<PathBuf>, Vec<(PathBuf, String)>), String> {
        let f = std::fs::File::open(file).map_err(|e| e.to_string())?;
        let mut zip = zip::ZipArchive::new(f).map_err(|e| format!("Tệp gói lỗi: {e}"))?;

        let has_toc = (0..zip.len()).any(|i| {
            zip.by_index(i)
                .ok()
                .map(|e| e.name().trim_start_matches(['/', '\\']) == "toc.pb")
                .unwrap_or(false)
        });

        static PKG_RE: OnceLock<Regex> = OnceLock::new();
        static FILE_RE: OnceLock<Regex> = OnceLock::new();
        let pkg_re = PKG_RE.get_or_init(|| Regex::new(r"^[A-Za-z]\w*(\.\w+)+$").unwrap());
        let file_re = FILE_RE.get_or_init(|| Regex::new(r"^[\w.\-]+$").unwrap());

        let mut apks = Vec::new();
        let mut obbs = Vec::new();
        let mut n = 0usize;

        for i in 0..zip.len() {
            let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
            if entry.is_dir() {
                continue;
            }
            let full_name = entry.name().replace('\\', "/");
            let base = full_name.rsplit('/').next().unwrap_or(&full_name).to_string();
            let lower = base.to_ascii_lowercase();

            if lower.ends_with(".apk") && base.len() > 4 {
                if has_toc && lower != "universal.apk" {
                    continue;
                }
                let stem = &base[..base.len() - 4];
                let local = dir.join(format!("{n:02}_{}.apk", safe_name(stem)));
                n += 1;
                let mut out = std::fs::File::create(&local).map_err(|e| e.to_string())?;
                std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
                apks.push(local);
                if has_toc {
                    break;
                }
            } else if lower.ends_with(".obb") {
                let parts: Vec<&str> = full_name.split('/').collect();
                let pkg = if parts.len() >= 2 {
                    parts[parts.len() - 2]
                } else {
                    ""
                };
                if !pkg_re.is_match(pkg) || !file_re.is_match(&base) {
                    continue;
                }
                let local = dir.join(format!("{n:02}.obb"));
                n += 1;
                let mut out = std::fs::File::create(&local).map_err(|e| e.to_string())?;
                std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
                obbs.push((local, format!("/sdcard/Android/obb/{pkg}/{base}")));
            }
        }

        if apks.is_empty() {
            return Err(
                "Gói này không có APK cài được cho mọi máy (hãy dùng bản .apk, .xapk hoặc .apks xuất từ SAI)"
                    .to_string(),
            );
        }
        Ok((apks, obbs))
    }
}

impl Drop for ApkBundle {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

// ==================== THAO TÁC NHANH TRÊN PHIÊN SCRCPY / RECOVERY ====================

pub fn act_on_session(s: &Arc<ScrcpySession>, name: &str) {
    match name {
        "home" => s.key_press(key::HOME, 0),
        "back" => s.key_press(key::BACK, 0),
        "recents" => s.key_press(key::APP_SWITCH, 0),
        "power" => s.key_press(key::POWER, 0),
        "wake" => s.key_press(key::WAKEUP, 0),
        "sleep" => s.key_press(key::SLEEP, 0),
        "volup" => s.key_press(key::VOLUME_UP, 0),
        "voldown" => s.key_press(key::VOLUME_DOWN, 0),
        "menu" => s.key_press(key::MENU, 0),
        "enter" => s.key_press(key::ENTER, 0),
        "notif" => {
            s.send(msg::empty(msg::EXPAND_NOTIFICATION_PANEL));
        }
        "qs" => {
            s.send(msg::empty(msg::EXPAND_SETTINGS_PANEL));
        }
        "collapse" => {
            s.send(msg::empty(msg::COLLAPSE_PANELS));
        }
        "rotate" => {
            s.send(msg::empty(msg::ROTATE_DEVICE));
        }
        "screenoff" => {
            s.send(msg::display_power(false));
        }
        "screenon" => {
            s.send(msg::display_power(true));
        }
        "copy" => {
            s.send(msg::get_clipboard(1));
        }
        "cut" => {
            s.send(msg::get_clipboard(2));
        }
        "getclip" => {
            s.send(msg::get_clipboard(0));
        }
        "unlock" => {
            let s2 = s.clone();
            tokio::spawn(async move {
                s2.key_press(key::WAKEUP, 0);
                tokio::time::sleep(Duration::from_millis(350)).await;
                s2.touch(msg::ACTION_DOWN, 0.5, 0.85, msg::POINTER_ID_GENERIC_FINGER);
                for i in 1..=8 {
                    tokio::time::sleep(Duration::from_millis(16)).await;
                    let y = 0.85 - 0.55 * (i as f64) / 8.0;
                    let act = if i == 8 {
                        msg::ACTION_UP
                    } else {
                        msg::ACTION_MOVE
                    };
                    s2.touch(act, 0.5, y, msg::POINTER_ID_GENERIC_FINGER);
                }
            });
        }
        _ => {}
    }
}

pub fn act_on_recovery(r: &Arc<RecoverySession>, name: &str) {
    match name {
        "home" => r.key_press(recovery::KEY_HOME),
        "back" => r.key_press(recovery::KEY_BACK),
        "power" | "wake" | "sleep" => r.key_press(recovery::KEY_POWER),
        "volup" => r.key_press(recovery::KEY_VOLUME_UP),
        "voldown" => r.key_press(recovery::KEY_VOLUME_DOWN),
        "unlock" => r.swipe(0.10, 0.865, 0.93, 0.865),
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autoboot_rc_is_exact_264_bytes_lf() {
        assert_eq!(AUTOBOOT_RC.as_bytes().len(), 264);
        assert!(!AUTOBOOT_RC.contains('\r'));
        assert!(AUTOBOOT_RC.ends_with("on charger\n    setprop sys.powerctl reboot\n"));
    }

    #[test]
    fn apk_bundle_extracts_xapk_obb_and_toc_universal() {
        use std::io::Write;
        let tmp = std::env::temp_dir().join(format!("cp-apkbundle-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        std::fs::create_dir_all(&tmp).unwrap();

        let xapk_path = tmp.join("game.xapk");
        {
            let f = std::fs::File::create(&xapk_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("base.Apk", opts).unwrap();
            zw.write_all(b"PK_BASE").unwrap();
            zw.start_file("config.arm64_v8a.apk", opts).unwrap();
            zw.write_all(b"PK_ARM64").unwrap();
            zw.start_file(
                "Android/obb/com.demo.game/main.1.com.demo.game.obb",
                opts,
            )
            .unwrap();
            zw.write_all(b"OBB_DATA").unwrap();
            zw.start_file("Android/obb/..evil/bad.obb", opts).unwrap();
            zw.write_all(b"BAD").unwrap();
            zw.finish().unwrap();
        }
        let extracted_dir;
        {
            let b = ApkBundle::extract(&xapk_path).unwrap();
            assert_eq!(b.apks.len(), 2);
            assert_eq!(b.obbs.len(), 1);
            assert_eq!(
                b.obbs[0].1,
                "/sdcard/Android/obb/com.demo.game/main.1.com.demo.game.obb"
            );
            extracted_dir = b.dir.clone();
            assert!(extracted_dir.exists());
        }
        assert!(
            !extracted_dir.exists(),
            "temp bundle dir must be removed on Drop"
        );

        let apks_path = tmp.join("bundletool.apks");
        {
            let f = std::fs::File::create(&apks_path).unwrap();
            let mut zw = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            zw.start_file("toc.pb", opts).unwrap();
            zw.write_all(b"TOC").unwrap();
            zw.start_file("splits/base-master.apk", opts).unwrap();
            zw.write_all(b"SPLIT").unwrap();
            zw.start_file("universal.apk", opts).unwrap();
            zw.write_all(b"UNIV").unwrap();
            zw.finish().unwrap();
        }
        let b2 = ApkBundle::extract(&apks_path).unwrap();
        assert_eq!(b2.apks.len(), 1);
        assert!(b2.apks[0]
            .file_name()
            .unwrap()
            .to_string_lossy()
            .contains("universal"));

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
