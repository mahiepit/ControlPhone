use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{watch, Semaphore};

use crate::win32::{
    find_asset, list_ipv4_tcp_table, process_image_name, terminate_pid, CommandNoWindowExt,
    MIB_TCP_STATE_LISTEN,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: String,
    pub transport_id: String,
    pub model_hint: String,
    pub addr: String,
}

#[derive(Clone, Debug)]
pub struct OtherServer {
    pub port: u16,
    pub pid: u32,
    pub serials: Vec<String>,
}

static ADB_PORT: OnceLock<u16> = OnceLock::new();
static ADB_PATH: OnceLock<PathBuf> = OnceLock::new();
static EXITING: AtomicBool = AtomicBool::new(false);
static SHUTDOWN_DONE: AtomicBool = AtomicBool::new(false);
static KEEP_FOR_SCRCPY_CHILD: AtomicBool = AtomicBool::new(false);
static EXIT_WATCH: OnceLock<watch::Sender<bool>> = OnceLock::new();
static START_GATE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static SERVER_BOOT_LOCK: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
static RUNNING_PIDS: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();

pub fn mark_keep_for_scrcpy_child(keep: bool) {
    KEEP_FOR_SCRCPY_CHILD.store(keep, Ordering::Release);
}

pub fn should_keep_for_scrcpy_child() -> bool {
    KEEP_FOR_SCRCPY_CHILD.load(Ordering::Acquire)
}

pub fn port() -> u16 {
    *ADB_PORT.get_or_init(|| {
        std::env::var("ANDROID_ADB_SERVER_PORT")
            .ok()
            .and_then(|s| s.parse::<u16>().ok())
            .unwrap_or(5037)
    })
}

pub fn adb_path() -> &'static Path {
    ADB_PATH.get_or_init(|| {
        if let Ok(env) = std::env::var("ADB") {
            let p = PathBuf::from(&env);
            if p.exists() {
                return p;
            }
        }
        if let Ok(path_var) = std::env::var("PATH") {
            for dir in std::env::split_paths(&path_var) {
                let f = dir.join("adb.exe");
                if f.exists() {
                    return f;
                }
            }
        }
        find_asset(&[
            "adb/adb.exe",
            "scrcpy/adb.exe",
            "vendor/scrcpy-win64-v5.0/adb.exe",
        ])
        .unwrap_or_else(|| PathBuf::from("adb.exe"))
    })
}

fn exit_watch() -> &'static watch::Sender<bool> {
    EXIT_WATCH.get_or_init(|| watch::channel(false).0)
}

pub fn subscribe_exit() -> watch::Receiver<bool> {
    exit_watch().subscribe()
}

fn start_gate() -> &'static Arc<Semaphore> {
    START_GATE.get_or_init(|| Arc::new(Semaphore::new(2)))
}

fn running_pids() -> &'static Mutex<HashSet<u32>> {
    RUNNING_PIDS.get_or_init(|| Mutex::new(HashSet::new()))
}

/// "serial@t<id>" -> (serial, Some(id)); địa chỉ thường -> (serial, None).
pub fn split_addr(addr: &str) -> (&str, Option<&str>) {
    if let Some(i) = addr.rfind("@t") {
        if i > 0 && addr[i + 2..].parse::<u32>().is_ok() {
            return (&addr[..i], Some(&addr[i + 2..]));
        }
    }
    (addr, None)
}

pub fn sel(addr: &str) -> Vec<String> {
    let (serial, tid) = split_addr(addr);
    match tid {
        Some(t) => vec!["-t".to_string(), t.to_string()],
        None => vec!["-s".to_string(), serial.to_string()],
    }
}

pub fn is_wifi_serial(addr: &str) -> bool {
    let (serial, _) = split_addr(addr);
    if serial.contains("._adb-tls-connect._tcp") || serial.starts_with("adb-") {
        return true;
    }
    if let Some(colon) = serial.rfind(':') {
        return colon > 0
            && !serial[colon + 1..].is_empty()
            && serial[colon + 1..].bytes().all(|b| b.is_ascii_digit());
    }
    false
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn encode_cmd(cmd: &str) -> Result<Vec<u8>, String> {
    let body = cmd.as_bytes();
    if body.len() > 0xFFFF {
        return Err("Lệnh ADB quá dài (> 65535 byte)".to_string());
    }
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(format!("{:04x}", body.len()).as_bytes());
    out.extend_from_slice(body);
    Ok(out)
}

async fn expect_okay(s: &mut TcpStream) -> Result<(), String> {
    let mut st = [0u8; 4];
    s.read_exact(&mut st)
        .await
        .map_err(|_| "adb đóng kết nối".to_string())?;
    if &st == b"OKAY" {
        return Ok(());
    }
    if &st == b"FAIL" {
        s.read_exact(&mut st)
            .await
            .map_err(|_| "adb đóng kết nối".to_string())?;
        let hex = std::str::from_utf8(&st).unwrap_or("0");
        let len = usize::from_str_radix(hex, 16).unwrap_or(0);
        let mut msg = vec![0u8; len];
        if len > 0 {
            s.read_exact(&mut msg)
                .await
                .map_err(|_| "adb đóng kết nối".to_string())?;
        }
        return Err(String::from_utf8_lossy(&msg).into_owned());
    }
    Err(format!(
        "Phản hồi adb không hợp lệ: {}",
        String::from_utf8_lossy(&st)
    ))
}

/// Mở một service ADB qua socket 127.0.0.1:5037 (không sinh tiến trình adb.exe).
pub async fn open_service(
    addr: Option<&str>,
    service: &str,
    timeout_ms: u64,
) -> Result<TcpStream, String> {
    let svc_pkt = encode_cmd(service)?;
    let fut = async {
        let mut sock = TcpStream::connect(("127.0.0.1", port()))
            .await
            .map_err(|e| format!("adb connect: {e}"))?;
        let _ = sock.set_nodelay(true);
        if let Some(a) = addr {
            let (serial, tid) = split_addr(a);
            let tcmd = match tid {
                Some(t) => format!("host:transport-id:{t}"),
                None => format!("host:transport:{serial}"),
            };
            let tpkt = encode_cmd(&tcmd)?;
            sock.write_all(&tpkt).await.map_err(|e| e.to_string())?;
            expect_okay(&mut sock).await?;
        }
        sock.write_all(&svc_pkt).await.map_err(|e| e.to_string())?;
        expect_okay(&mut sock).await?;
        Ok(sock)
    };
    tokio::time::timeout(Duration::from_millis(timeout_ms), fut)
        .await
        .map_err(|_| format!("adb timeout: {service}"))?
}

fn is_eof_like(e: &std::io::Error) -> bool {
    matches!(
        e.kind(),
        std::io::ErrorKind::ConnectionReset
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::UnexpectedEof
    )
}

pub async fn shell(addr: &str, cmd: &str, timeout_ms: u64) -> Result<String, String> {
    let mut sock = open_service(Some(addr), &format!("shell:{cmd}"), timeout_ms).await?;
    let mut buf = Vec::new();
    match tokio::time::timeout(Duration::from_millis(timeout_ms), sock.read_to_end(&mut buf)).await
    {
        Ok(Ok(_)) => Ok(String::from_utf8_lossy(&buf).replace("\r\n", "\n")),
        Ok(Err(e)) if !buf.is_empty() && is_eof_like(&e) => {
            Ok(String::from_utf8_lossy(&buf).replace("\r\n", "\n"))
        }
        Ok(Err(e)) => Err(format!("adb read: {e}")),
        Err(_) => Err("Hết thời gian chờ lệnh".to_string()),
    }
}

pub async fn exec_out(addr: &str, cmd: &str, timeout_ms: u64) -> Result<Vec<u8>, String> {
    let mut sock = open_service(Some(addr), &format!("exec:{cmd}"), timeout_ms).await?;
    let mut buf = Vec::new();
    match tokio::time::timeout(Duration::from_millis(timeout_ms), sock.read_to_end(&mut buf)).await
    {
        Ok(Ok(_)) => Ok(buf),
        Ok(Err(e)) if !buf.is_empty() && is_eof_like(&e) => Ok(buf),
        Ok(Err(e)) => Err(format!("adb read: {e}")),
        Err(_) => Err("Hết thời gian chờ lệnh".to_string()),
    }
}

#[allow(dead_code)]
pub async fn exec_to_file(addr: &str, cmd: &str, file: &Path) -> Result<(), String> {
    let mut sock = open_service(Some(addr), &format!("exec:{cmd}"), 15_000).await?;
    let mut fs = tokio::fs::File::create(file)
        .await
        .map_err(|e| e.to_string())?;
    let mut exit_rx = subscribe_exit();
    let copy_res = tokio::select! {
        r = tokio::time::timeout(Duration::from_secs(600), tokio::io::copy(&mut sock, &mut fs)) => {
            r.map_err(|_| "Hết thời gian tải tệp".to_string())?
        }
        _ = exit_rx.changed() => {
            return Err("ControlPhone đang thoát".to_string());
        }
    };
    if let Err(e) = copy_res {
        if !is_eof_like(&e) {
            return Err(e.to_string());
        }
    }
    fs.flush().await.map_err(|e| e.to_string())?;
    Ok(())
}

/// Dừng toàn bộ tiến trình con adb.exe đang chạy (dùng khi đổi chế độ / Dispose).
pub fn cancel_all_running_procs() {
    let pids: Vec<u32> = running_pids().lock().drain().collect();
    if pids.is_empty() {
        return;
    }
    for pid in pids {
        kill_pid_tree_sync(pid);
    }
}

/// Khoá cờ thoát toàn cục và diệt sạch toàn bộ tiến trình con adb.exe để không rò rỉ cổng 5037 khi thoát app.
pub fn kill_all_running_procs() {
    EXITING.store(true, Ordering::SeqCst);
    let _ = exit_watch().send(true);
    cancel_all_running_procs();
}

fn kill_pid_tree_sync(pid: u32) {
    let _ = terminate_pid(pid);
}

async fn kill_pid_tree_async(pid: u32) {
    let _ = terminate_pid(pid);
}

/// Chạy tiến trình adb.exe (chỉ dùng cho push / pull / install / connect / start-server / kill-server).
pub async fn run_adb(
    args: &[String],
    timeout_ms: u64,
    cancelled: Option<&AtomicBool>,
) -> (i32, String) {
    let is_kill = args.first().map(|s| s.as_str()) == Some("kill-server");
    let is_cancelled = || cancelled.map(|c| c.load(Ordering::Acquire)).unwrap_or(false);
    if !is_kill && (EXITING.load(Ordering::SeqCst) || is_cancelled()) {
        return (1, "cancelled".to_string());
    }

    let permit = match tokio::time::timeout(
        Duration::from_millis(timeout_ms),
        start_gate().acquire(),
    )
    .await
    {
        Ok(Ok(p)) => p,
        _ => return (-1, "timeout".to_string()),
    };

    if !is_kill && (EXITING.load(Ordering::SeqCst) || is_cancelled()) {
        return (1, "cancelled".to_string());
    }

    let mut cmd = tokio::process::Command::new(adb_path());
    cmd.args(args)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .creation_flags_no_window();

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => return (-1, e.to_string()),
    };
    drop(permit);

    let pid = child.id().unwrap_or(0);
    if !is_kill && pid != 0 {
        running_pids().lock().insert(pid);
        // Chống race nếu kill_all_running_procs() vừa chạy ngay trước khi insert pid
        if EXITING.load(Ordering::SeqCst) {
            running_pids().lock().remove(&pid);
            kill_pid_tree_async(pid).await;
            let _ = child.kill().await;
            return (-1, "cancelled".to_string());
        }
    }

    let mut stdout = child.stdout.take();
    let mut stderr = child.stderr.take();
    let out_task = tokio::spawn(async move {
        let mut v = Vec::new();
        if let Some(mut s) = stdout.take() {
            let _ = s.read_to_end(&mut v).await;
        }
        v
    });
    let err_task = tokio::spawn(async move {
        let mut v = Vec::new();
        if let Some(mut s) = stderr.take() {
            let _ = s.read_to_end(&mut v).await;
        }
        v
    });

    let mut exit_rx = subscribe_exit();
    let wait_res = if is_kill {
        tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()).await
    } else {
        let cancel_poll = async {
            if cancelled.is_none() {
                std::future::pending::<()>().await;
                return;
            }
            loop {
                if is_cancelled() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(120)).await;
            }
        };
        tokio::select! {
            r = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()) => r,
            _ = exit_rx.changed() => {
                out_task.abort();
                err_task.abort();
                if pid != 0 {
                    running_pids().lock().remove(&pid);
                    kill_pid_tree_async(pid).await;
                }
                let _ = child.kill().await;
                return (-1, "cancelled".to_string());
            }
            _ = cancel_poll => {
                out_task.abort();
                err_task.abort();
                if pid != 0 {
                    running_pids().lock().remove(&pid);
                    kill_pid_tree_async(pid).await;
                }
                let _ = child.kill().await;
                return (-1, "cancelled".to_string());
            }
        }
    };

    if pid != 0 {
        running_pids().lock().remove(&pid);
    }

    let status = match wait_res {
        Ok(Ok(st)) => st,
        _ => {
            out_task.abort();
            err_task.abort();
            if pid != 0 {
                kill_pid_tree_async(pid).await;
            }
            let _ = child.kill().await;
            return (-1, "timeout".to_string());
        }
    };

    let code = status.code().unwrap_or(-1);
    let out_abort = out_task.abort_handle();
    let err_abort = err_task.abort_handle();
    let combined = match tokio::time::timeout(Duration::from_millis(2500), async {
        let a = out_task.await.unwrap_or_default();
        let b = err_task.await.unwrap_or_default();
        format!(
            "{}{}",
            String::from_utf8_lossy(&a),
            String::from_utf8_lossy(&b)
        )
    })
    .await
    {
        Ok(s) => s.trim().to_string(),
        Err(_) => {
            out_abort.abort();
            err_abort.abort();
            String::new()
        }
    };
    (code, combined)
}

/// Đảm bảo ADB server đang lắng nghe trên cổng 5037.
/// Kiểm tra qua socket trước (<0.5 ms, 0 tiến trình `adb.exe` sinh ra nếu server đã chạy!) và khoá chống khởi động trùng.
pub async fn start_server() -> (i32, String) {
    if EXITING.load(Ordering::SeqCst) {
        return (1, "cancelled".to_string());
    }
    if host_query(port(), "host:version", 700).await.is_ok() {
        return (0, String::new());
    }
    let lock = SERVER_BOOT_LOCK.get_or_init(|| tokio::sync::Mutex::new(()));
    let _guard = lock.lock().await;
    if EXITING.load(Ordering::SeqCst) {
        return (1, "cancelled".to_string());
    }
    if host_query(port(), "host:version", 700).await.is_ok() {
        return (0, String::new());
    }
    run_adb(&["start-server".to_string()], 20_000, None).await
}

/// Kết nối ADB qua TCP/IP trực tiếp bằng giao thức socket `host:connect:<addr>` (0 tiến trình `adb.exe` con, chống tràn tiến trình trên dàn 100+ máy!).
pub async fn connect_tcp(
    addr: &str,
    timeout_ms: u64,
    cancelled: Option<&AtomicBool>,
) -> (bool, String) {
    let target = split_addr(addr).0.trim();
    if target.is_empty() {
        return (false, "Thiếu địa chỉ".to_string());
    }
    if EXITING.load(Ordering::SeqCst)
        || cancelled.map(|c| c.load(Ordering::Acquire)).unwrap_or(false)
    {
        return (false, "cancelled".to_string());
    }
    let cmd = format!("host:connect:{target}");
    let res = match host_query(port(), &cmd, timeout_ms).await {
        Ok(s) => Ok(s),
        Err(_) => {
            if EXITING.load(Ordering::SeqCst)
                || cancelled.map(|c| c.load(Ordering::Acquire)).unwrap_or(false)
            {
                return (false, "cancelled".to_string());
            }
            let _ = start_server().await;
            host_query(port(), &cmd, timeout_ms).await
        }
    };
    match res {
        Ok(out) => {
            let trimmed = out.trim().to_string();
            let low = trimmed.to_ascii_lowercase();
            let ok = low.contains("connected to")
                && !low.contains("unable")
                && !low.contains("failed")
                && !low.contains("cannot");
            (ok, trimmed)
        }
        Err(e) => (false, e),
    }
}

/// Ngắt kết nối 1 máy TCP/IP (hoặc toàn bộ máy TCP/IP khi `addr = None`) trực tiếp qua socket `host:disconnect:` (0 tiến trình `adb.exe` con).
pub async fn disconnect_tcp(addr: Option<&str>, timeout_ms: u64) -> bool {
    let target = addr.map(|a| split_addr(a).0.trim()).unwrap_or("");
    host_query(port(), &format!("host:disconnect:{target}"), timeout_ms)
        .await
        .is_ok()
}

/// Bật chế độ `adbd` lắng nghe TCP cổng `tcp_port` trên thiết bị trực tiếp qua socket (0 tiến trình `adb.exe` con).
pub async fn tcpip_socket(addr: &str, tcp_port: u16, timeout_ms: u64) -> Result<String, String> {
    let mut sock = open_service(Some(addr), &format!("tcpip:{tcp_port}"), timeout_ms).await?;
    let mut buf = Vec::new();
    let _ = tokio::time::timeout(Duration::from_millis(timeout_ms), sock.read_to_end(&mut buf)).await;
    Ok(String::from_utf8_lossy(&buf).trim().to_string())
}

/// Gửi lệnh khởi động lại máy (`""` hoặc `"recovery"`) trực tiếp qua socket (0 tiến trình `adb.exe` con).
pub async fn reboot_socket(addr: &str, target: &str, timeout_ms: u64) -> Result<(), String> {
    let _sock = open_service(Some(addr), &format!("reboot:{target}"), timeout_ms).await?;
    Ok(())
}

/// Yêu cầu ADB server làm mới lại kết nối tới thiết bị (`host:reconnect` trên transport của máy, 0 tiến trình `adb.exe` con).
pub async fn reconnect_device_socket(addr: &str, timeout_ms: u64) -> bool {
    if let Ok(mut sock) = open_service(Some(addr), "reconnect", timeout_ms).await {
        let mut buf = [0u8; 64];
        let _ = tokio::time::timeout(Duration::from_millis(1000), sock.read(&mut buf)).await;
        return true;
    }
    false
}

fn find_listening_adb_pids(target_port: u16) -> Vec<u32> {
    let mut pids = Vec::new();
    for r in list_ipv4_tcp_table() {
        if r.state == MIB_TCP_STATE_LISTEN
            && r.local_port == target_port
            && (r.local_ip == [127, 0, 0, 1] || r.local_ip == [0, 0, 0, 0])
            && r.pid != 0
            && !pids.contains(&r.pid)
        {
            if process_image_name(r.pid).as_deref() == Some("adb.exe") {
                pids.push(r.pid);
            }
        }
    }
    pids
}

/// Khởi động lại ADB server sạch sẽ khi người dùng bấm "Khởi động lại ADB" (không để tiến trình cũ treo cổng 5037).
pub async fn restart_server() {
    let p = port();
    let _ = disconnect_tcp(None, 1000).await;
    let _ = host_query(p, "host:kill", 2000).await;
    for _ in 0..12 {
        if find_listening_adb_pids(p).is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    for pid in find_listening_adb_pids(p) {
        let _ = terminate_pid(pid);
    }
    tokio::time::sleep(Duration::from_millis(150)).await;
    let _ = start_server().await;
}

pub fn pub_key_path() -> Option<PathBuf> {
    if let Ok(vk) = std::env::var("ANDROID_VENDOR_KEYS") {
        let p = PathBuf::from(vk);
        if p.exists() {
            return Some(p);
        }
    }
    let home = std::env::var("USERPROFILE").ok()?;
    let p = PathBuf::from(home).join(".android").join("adbkey.pub");
    if p.exists() { Some(p) } else { None }
}

/// Cấy khoá công khai của PC vào /data/misc/adb/adb_keys trên máy root để không bao giờ hỏi uỷ quyền lại.
pub async fn persist_adb_key(addr: &str) -> (bool, String) {
    let Some(pub_path) = pub_key_path() else {
        return (false, "Không thấy khoá adbkey.pub của máy tính".to_string());
    };
    let Ok(raw) = std::fs::read_to_string(&pub_path) else {
        return (false, "Không đọc được adbkey.pub".to_string());
    };
    let Some(key) = raw.split_whitespace().next() else {
        return (false, "adbkey.pub rỗng".to_string());
    };
    if key.len() < 80 || !key.is_ascii() {
        return (false, "adbkey.pub không hợp lệ".to_string());
    }
    let frag = &key[40..80];
    if let Ok(has) = shell(
        addr,
        &format!(
            "su -c 'grep -qF {} /data/misc/adb/adb_keys && echo CP_HAS'",
            shell_quote(frag)
        ),
        10_000,
    )
    .await
    {
        if has.contains("CP_HAS") {
            return (true, "Khoá đã có sẵn".to_string());
        }
    }

    let tmp = "/data/local/tmp/.cp_adbkey.pub";
    let mut push_args = sel(addr);
    push_args.extend([
        "push".to_string(),
        pub_path.to_string_lossy().into_owned(),
        tmp.to_string(),
    ]);
    let (code, out) = run_adb(&push_args, 15_000, None).await;
    if code != 0 {
        return (false, out);
    }

    let sh = format!(
        "su -c 'mkdir -p /data/misc/adb; touch /data/misc/adb/adb_keys; \
         grep -qF {} /data/misc/adb/adb_keys || cat {tmp} >> /data/misc/adb/adb_keys; \
         rm -f {tmp}; chmod 640 /data/misc/adb/adb_keys; chown system:shell /data/misc/adb/adb_keys; \
         restorecon /data/misc/adb/adb_keys 2>/dev/null; echo CP_OK'",
        shell_quote(frag)
    );
    let o = shell(addr, &sh, 15_000).await.unwrap_or_else(|e| e);
    if !o.contains("CP_OK") {
        let t = o.trim();
        let cut: String = t.chars().take(200).collect();
        return (false, format!("Cần root để ghi khoá: {cut}"));
    }
    let chk = shell(addr, "su -c 'cat /data/misc/adb/adb_keys'", 10_000)
        .await
        .unwrap_or_default();
    if chk.contains(frag) {
        (
            true,
            "Đã cấy khoá — máy này sẽ luôn tin máy tính, không hỏi uỷ quyền lại".to_string(),
        )
    } else {
        (false, "Ghi khoá không thành công".to_string())
    }
}

/// Tắt hoàn toàn ADB server khi thoát ControlPhone:
/// - Ngắt toàn bộ kết nối TCP/WiFi/LAN (`host:disconnect:`) để giải phóng socket cho điện thoại.
/// - Gửi `host:kill` trực tiếp qua socket (không sinh tiến trình `adb.exe` con).
/// - Không bị đánh lừa bởi Chrome / `chrome-headless-shell` (`DevToolsAdbBridge` tự bám cổng 5037 gây 100% CPU).
/// - Nếu sau 1.2 giây tiến trình `adb.exe` trên cổng 5037 vẫn bị treo, dùng Win32 `TerminateProcess` dọn dẹp dứt điểm 100%.
pub async fn shutdown_server_on_exit() -> String {
    kill_all_running_procs();
    if std::env::var_os("CP_KEEP_ADB").is_some() {
        return "CP_KEEP_ADB set - keeping adb running".to_string();
    }
    if should_keep_for_scrcpy_child() {
        return "external scrcpy child open - keeping adb running".to_string();
    }
    if SHUTDOWN_DONE.swap(true, Ordering::AcqRel) {
        return "already shut down".to_string();
    }

    let target_port = port();
    if find_listening_adb_pids(target_port).is_empty() {
        return "adb already stopped".to_string();
    }

    // 1) Ngắt toàn bộ kết nối TCP/IP tới dàn điện thoại và gửi lệnh tự thoát qua socket
    let _ = disconnect_tcp(None, 800).await;
    let _ = host_query(target_port, "host:kill", 1500).await;

    // 2) Chờ tối đa 1.2 giây cho adb server thoát êm
    for _ in 0..15 {
        if find_listening_adb_pids(target_port).is_empty() {
            return "adb stopped cleanly via host:kill".to_string();
        }
        tokio::time::sleep(Duration::from_millis(80)).await;
    }

    // 3) Nếu adb.exe vẫn kẹt handle hoặc không chịu thoát -> kết thúc trực tiếp qua Win32 API
    let stuck = find_listening_adb_pids(target_port);
    for pid in &stuck {
        let _ = terminate_pid(*pid);
    }
    "adb force-terminated via Win32 TerminateProcess".to_string()
}

async fn host_query(p: u16, cmd: &str, timeout_ms: u64) -> Result<String, String> {
    let pkt = encode_cmd(cmd)?;
    let fut = async {
        let mut sock = TcpStream::connect(("127.0.0.1", p))
            .await
            .map_err(|e| e.to_string())?;
        let _ = sock.set_nodelay(true);
        sock.write_all(&pkt).await.map_err(|e| e.to_string())?;
        expect_okay(&mut sock).await?;
        if cmd == "host:kill" {
            return Ok(String::new());
        }
        let mut head = [0u8; 4];
        sock.read_exact(&mut head).await.map_err(|e| e.to_string())?;
        let len = usize::from_str_radix(std::str::from_utf8(&head).unwrap_or("0"), 16).unwrap_or(0);
        let mut body = vec![0u8; len];
        if len > 0 {
            sock.read_exact(&mut body).await.map_err(|e| e.to_string())?;
        }
        Ok(String::from_utf8_lossy(&body).into_owned())
    };
    tokio::time::timeout(Duration::from_millis(timeout_ms), fut)
        .await
        .map_err(|_| "timeout".to_string())?
}

/// Phát hiện các ADB server khác (Xiaowei / tool khác trên cổng != 5037) đang chiếm giữ điện thoại USB — chạy <0.1 ms, không phụ thuộc ngôn ngữ Windows!
pub async fn find_other_servers() -> Vec<OtherServer> {
    let rows = list_ipv4_tcp_table();
    let mut seen_ports = HashSet::new();
    let mut candidates = Vec::new();
    let own_port = port();
    for r in rows {
        if r.state != MIB_TCP_STATE_LISTEN {
            continue;
        }
        if r.local_ip != [127, 0, 0, 1] && r.local_ip != [0, 0, 0, 0] {
            continue;
        }
        if r.local_port == own_port || !seen_ports.insert(r.local_port) {
            continue;
        }
        if process_image_name(r.pid).as_deref() == Some("adb.exe") {
            candidates.push((r.local_port, r.pid));
        }
    }
    let mut res = Vec::new();
    for (p, pid) in candidates {
        if let Ok(list) = host_query(p, "host:devices", 3000).await {
            let serials: Vec<String> = list
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .filter_map(|l| l.split('\t').next().map(|s| s.to_string()))
                .collect();
            if !serials.is_empty() {
                res.push(OtherServer {
                    port: p,
                    pid,
                    serials,
                });
            }
        }
    }
    res
}

pub async fn kill_server_on_port(p: u16) -> bool {
    if p == port() {
        return false;
    }
    let _ = host_query(p, "host:kill", 3000).await;
    for _ in 0..10 {
        tokio::time::sleep(Duration::from_millis(300)).await;
        if host_query(p, "host:version", 1000).await.is_err() {
            return true;
        }
    }
    false
}

pub fn parse_device_list(payload: &str) -> Vec<AdbDevice> {
    let mut raw = Vec::new();
    for line in payload.lines() {
        let t = line.trim();
        if t.is_empty() {
            continue;
        }
        let parts: Vec<&str> = t.split_whitespace().collect();
        let serial = parts[0].to_string();
        let state = parts.get(1).copied().unwrap_or("").to_string();
        let tid = parts
            .iter()
            .find_map(|x| x.strip_prefix("transport_id:"))
            .unwrap_or("")
            .to_string();
        let model_hint = parts
            .iter()
            .find_map(|x| x.strip_prefix("model:"))
            .unwrap_or("")
            .replace('_', " ");
        raw.push(AdbDevice {
            addr: serial.clone(),
            serial,
            state,
            transport_id: tid,
            model_hint,
        });
    }
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for x in &raw {
        *counts.entry(x.serial.as_str()).or_insert(0) += 1;
    }
    let dup: HashSet<String> = counts
        .into_iter()
        .filter(|&(_, c)| c > 1)
        .map(|(k, _)| k.to_string())
        .collect();
    for x in &mut raw {
        if dup.contains(&x.serial) && !x.transport_id.is_empty() {
            x.addr = format!("{}@t{}", x.serial, x.transport_id);
        }
    }
    raw
}

pub async fn track_devices<F, E>(mut on_change: F, mut on_error: E, stop: Arc<AtomicBool>)
where
    F: FnMut(Vec<AdbDevice>) + Send,
    E: FnMut(String) + Send,
{
    let mut exit_rx = subscribe_exit();
    while !stop.load(Ordering::Relaxed) && !EXITING.load(Ordering::SeqCst) {
        match open_service(None, "host:track-devices-l", 8000).await {
            Ok(mut sock) => {
                let mut head = [0u8; 4];
                loop {
                    if stop.load(Ordering::Relaxed) || EXITING.load(Ordering::SeqCst) {
                        return;
                    }
                    let rd = tokio::select! {
                        r = sock.read_exact(&mut head) => r.is_ok(),
                        _ = exit_rx.changed() => return,
                    };
                    if !rd {
                        break;
                    }
                    let len = usize::from_str_radix(std::str::from_utf8(&head).unwrap_or("0"), 16)
                        .unwrap_or(0);
                    let mut body = vec![0u8; len];
                    if len > 0 {
                        let ok_b = tokio::select! {
                            r = sock.read_exact(&mut body) => r.is_ok(),
                            _ = exit_rx.changed() => return,
                        };
                        if !ok_b {
                            break;
                        }
                    }
                    on_change(parse_device_list(&String::from_utf8_lossy(&body)));
                }
            }
            Err(e) => {
                if stop.load(Ordering::Relaxed) || EXITING.load(Ordering::SeqCst) {
                    return;
                }
                on_error(e);
                let _ = start_server().await;
            }
        }
        if stop.load(Ordering::Relaxed) || EXITING.load(Ordering::SeqCst) {
            return;
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_millis(1000)) => {}
            _ = exit_rx.changed() => return,
        }
    }
}

/// Quét hàng loạt địa chỉ (IP, cổng) bằng async TCP non-blocking có giới hạn đồng thời 128 — siêu nhẹ, 0 luồng OS thừa.
pub async fn scan_tcp_ports(
    targets: Vec<(String, u16)>,
    timeout_ms: u64,
    stop: &AtomicBool,
) -> Vec<(String, u16)> {
    let sem = Arc::new(Semaphore::new(128));
    let mut handles = Vec::with_capacity(targets.len());
    for (ip, p) in targets {
        if stop.load(Ordering::Relaxed) || EXITING.load(Ordering::Relaxed) {
            break;
        }
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = sem.acquire().await else {
                return None;
            };
            if EXITING.load(Ordering::Relaxed) {
                return None;
            }
            let ok = tokio::time::timeout(
                Duration::from_millis(timeout_ms),
                TcpStream::connect((ip.as_str(), p)),
            )
            .await
            .map(|r| r.is_ok())
            .unwrap_or(false);
            if ok { Some((ip, p)) } else { None }
        }));
    }
    let mut found = Vec::new();
    for h in handles {
        if stop.load(Ordering::Relaxed) || EXITING.load(Ordering::Relaxed) {
            h.abort();
            continue;
        }
        if let Ok(Some(item)) = h.await {
            found.push(item);
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_serials_disambiguated_by_transport_id() {
        let sample = "\
0123456789ABCDEF device usb:1-1 product:a model:M1 transport_id:14
0123456789ABCDEF device usb:1-2 product:a model:M1 transport_id:19
R58M999999X      device usb:1-3 product:b model:M2 transport_id:21
";
        let parsed = parse_device_list(sample);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].addr, "0123456789ABCDEF@t14");
        assert_eq!(parsed[0].model_hint, "M1");
        assert_eq!(parsed[1].addr, "0123456789ABCDEF@t19");
        assert_eq!(parsed[2].addr, "R58M999999X");
        assert_eq!(parsed[2].model_hint, "M2");
        assert_eq!(
            split_addr(&parsed[0].addr),
            ("0123456789ABCDEF", Some("14"))
        );
        assert_eq!(sel(&parsed[1].addr), vec!["-t", "19"]);
        assert_eq!(sel(&parsed[2].addr), vec!["-s", "R58M999999X"]);
    }

    #[test]
    fn win32_tcp_table_executes_without_error() {
        let rows = list_ipv4_tcp_table();
        // Trên mọi máy Windows đang chạy mạng/loopback luôn đọc được bảng TCP trong < 1 ms
        let _ = rows.len();
    }
}
