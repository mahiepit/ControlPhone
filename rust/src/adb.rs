use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{Notify, Semaphore};

use crate::win32::{find_asset, CommandNoWindowExt};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdbDevice {
    pub serial: String,
    pub state: String,
    pub transport_id: String,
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
static EXIT_NOTIFY: OnceLock<Arc<Notify>> = OnceLock::new();
static START_GATE: OnceLock<Arc<Semaphore>> = OnceLock::new();
static RUNNING_PIDS: OnceLock<Mutex<HashSet<u32>>> = OnceLock::new();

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

fn exit_notify() -> &'static Arc<Notify> {
    EXIT_NOTIFY.get_or_init(|| Arc::new(Notify::new()))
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
        return colon > 0 && !serial[colon + 1..].is_empty() && serial[colon + 1..].bytes().all(|b| b.is_ascii_digit());
    }
    false
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn encode_cmd(cmd: &str) -> Vec<u8> {
    let body = cmd.as_bytes();
    let mut out = Vec::with_capacity(4 + body.len());
    out.extend_from_slice(format!("{:04x}", body.len()).as_bytes());
    out.extend_from_slice(body);
    out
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
pub async fn open_service(addr: Option<&str>, service: &str, timeout_ms: u64) -> Result<TcpStream, String> {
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
            sock.write_all(&encode_cmd(&tcmd))
                .await
                .map_err(|e| e.to_string())?;
            expect_okay(&mut sock).await?;
        }
        sock.write_all(&encode_cmd(service))
            .await
            .map_err(|e| e.to_string())?;
        expect_okay(&mut sock).await?;
        Ok(sock)
    };
    tokio::time::timeout(Duration::from_millis(timeout_ms), fut)
        .await
        .map_err(|_| format!("adb timeout: {service}"))?
}

pub async fn shell(addr: &str, cmd: &str, timeout_ms: u64) -> Result<String, String> {
    let mut sock = open_service(Some(addr), &format!("shell:{cmd}"), timeout_ms).await?;
    let mut buf = Vec::new();
    match tokio::time::timeout(Duration::from_millis(timeout_ms), sock.read_to_end(&mut buf)).await {
        Ok(Ok(_)) | Ok(Err(_)) => Ok(String::from_utf8_lossy(&buf).replace("\r\n", "\n")),
        Err(_) => Err("Hết thời gian chờ lệnh".to_string()),
    }
}

pub async fn exec_out(addr: &str, cmd: &str, timeout_ms: u64) -> Result<Vec<u8>, String> {
    let mut sock = open_service(Some(addr), &format!("exec:{cmd}"), timeout_ms).await?;
    let mut buf = Vec::new();
    match tokio::time::timeout(Duration::from_millis(timeout_ms), sock.read_to_end(&mut buf)).await {
        Ok(Ok(_)) | Ok(Err(_)) => Ok(buf),
        Err(_) => Err("Hết thời gian chờ lệnh".to_string()),
    }
}

pub async fn exec_to_file(addr: &str, cmd: &str, file: &Path) -> Result<(), String> {
    let mut sock = open_service(Some(addr), &format!("exec:{cmd}"), 15_000).await?;
    let mut fs = tokio::fs::File::create(file)
        .await
        .map_err(|e| e.to_string())?;
    let _ = tokio::io::copy(&mut sock, &mut fs).await;
    Ok(())
}

/// Dừng toàn bộ tiến trình con adb.exe đang chạy (dùng khi đổi chế độ / Dispose).
pub fn cancel_all_running_procs() {
    let pids: Vec<u32> = running_pids().lock().drain().collect();
    for pid in pids {
        kill_pid_tree(pid);
    }
}

/// Khoá cờ thoát toàn cục và diệt sạch toàn bộ tiến trình con adb.exe để không rò rỉ cổng 5037 khi thoát app.
pub fn kill_all_running_procs() {
    EXITING.store(true, Ordering::SeqCst);
    exit_notify().notify_waiters();
    cancel_all_running_procs();
}

fn kill_pid_tree(pid: u32) {
    let _ = std::process::Command::new("taskkill")
        .args(["/F", "/T", "/PID", &pid.to_string()])
        .creation_flags_no_window()
        .status();
}

/// Chạy tiến trình adb.exe (chỉ dùng cho push / install / connect / start-server / kill-server).
pub async fn run_adb(args: &[String], timeout_ms: u64, cancelled: Option<&AtomicBool>) -> (i32, String) {
    let is_kill = args.first().map(|s| s.as_str()) == Some("kill-server");
    if !is_kill && (EXITING.load(Ordering::SeqCst) || cancelled.map(|c| c.load(Ordering::SeqCst)).unwrap_or(false)) {
        return (1, "ControlPhone is exiting".to_string());
    }

    let permit = match tokio::time::timeout(Duration::from_millis(timeout_ms), start_gate().acquire()).await {
        Ok(Ok(p)) => p,
        _ => return (-1, "timeout".to_string()),
    };

    if !is_kill && (EXITING.load(Ordering::SeqCst) || cancelled.map(|c| c.load(Ordering::SeqCst)).unwrap_or(false)) {
        return (1, "ControlPhone is exiting".to_string());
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

    let notify = exit_notify().clone();
    let wait_res = if is_kill {
        tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()).await
    } else {
        tokio::select! {
            r = tokio::time::timeout(Duration::from_millis(timeout_ms), child.wait()) => r,
            _ = notify.notified() => {
                if pid != 0 { kill_pid_tree(pid); }
                let _ = child.kill().await;
                if pid != 0 { running_pids().lock().remove(&pid); }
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
            if pid != 0 {
                kill_pid_tree(pid);
            }
            let _ = child.kill().await;
            return (-1, "timeout".to_string());
        }
    };

    let code = status.code().unwrap_or(-1);
    let combined = match tokio::time::timeout(Duration::from_millis(3000), async {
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
        Err(_) => String::new(),
    };
    (code, combined)
}

pub async fn start_server() -> (i32, String) {
    run_adb(&["start-server".to_string()], 20_000, None).await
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
    if key.len() < 80 {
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
         chmod 640 /data/misc/adb/adb_keys; chown system:shell /data/misc/adb/adb_keys; \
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

fn netstat_tcp() -> Vec<Vec<String>> {
    let Ok(out) = std::process::Command::new("netstat")
        .args(["-ano", "-p", "tcp"])
        .creation_flags_no_window()
        .output()
    else {
        return Vec::new();
    };
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| l.split_whitespace().map(|s| s.to_string()).collect::<Vec<_>>())
        .filter(|f| f.len() >= 5 && f[0] == "TCP")
        .collect()
}

pub async fn stop_server_if_unused() -> String {
    kill_all_running_procs();
    if std::env::var_os("CP_KEEP_ADB").is_some() {
        return "CP_KEEP_ADB set - keeping adb running".to_string();
    }
    let suffix = format!(":{}", port());
    let my_pid = std::process::id();
    for attempt in 0..3 {
        let rows = tokio::task::spawn_blocking(netstat_tcp).await.unwrap_or_default();
        let Some(listen) = rows.iter().find(|f| {
            f[1].ends_with(&suffix)
                && (f[1].starts_with("127.0.0.1") || f[1].starts_with("0.0.0.0"))
                && f[3] == "LISTENING"
        }) else {
            return if attempt > 0 {
                format!("adb stopped (restarted {attempt}x, stopped again)")
            } else {
                "adb already stopped".to_string()
            };
        };
        let adb_pid: u32 = listen[4].parse().unwrap_or(0);
        let peer_target = format!("127.0.0.1{suffix}");
        let others: HashSet<u32> = rows
            .iter()
            .filter(|f| f[2] == peer_target && f[3] == "ESTABLISHED")
            .filter_map(|f| f[4].parse::<u32>().ok())
            .filter(|&p| p != 0 && p != my_pid && p != adb_pid)
            .collect();
        if !others.is_empty() {
            return format!("adb is in use by {:?} - keeping it running", others);
        }
        let _ = run_adb(&["kill-server".to_string()], 8_000, None).await;
        tokio::time::sleep(Duration::from_millis(1200)).await;
    }
    "adb keeps restarting - left running".to_string()
}

async fn host_query(p: u16, cmd: &str, timeout_ms: u64) -> Result<String, String> {
    let fut = async {
        let mut sock = TcpStream::connect(("127.0.0.1", p))
            .await
            .map_err(|e| e.to_string())?;
        let _ = sock.set_nodelay(true);
        sock.write_all(&encode_cmd(cmd)).await.map_err(|e| e.to_string())?;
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

fn is_adb_pid(pid: u32) -> bool {
    let Ok(out) = std::process::Command::new("tasklist")
        .args(["/FI", &format!("PID eq {pid}"), "/NH", "/FO", "CSV"])
        .creation_flags_no_window()
        .output()
    else {
        return false;
    };
    let s = String::from_utf8_lossy(&out.stdout).to_ascii_lowercase();
    s.contains("\"adb.exe\"")
}

pub async fn find_other_servers() -> Vec<OtherServer> {
    let rows = tokio::task::spawn_blocking(netstat_tcp).await.unwrap_or_default();
    let mut seen_ports = HashSet::new();
    let mut res = Vec::new();
    let own_port = port();
    for f in rows {
        if f[3] != "LISTENING" || !f[1].starts_with("127.0.0.1:") {
            continue;
        }
        let Some(p) = f[1].rsplit(':').next().and_then(|x| x.parse::<u16>().ok()) else {
            continue;
        };
        if p == own_port || !seen_ports.insert(p) {
            continue;
        }
        let Some(pid) = f[4].parse::<u32>().ok() else {
            continue;
        };
        if !tokio::task::spawn_blocking(move || is_adb_pid(pid)).await.unwrap_or(false) {
            continue;
        }
        if let Ok(list) = host_query(p, "host:devices", 3000).await {
            let serials: Vec<String> = list
                .lines()
                .map(|l| l.trim())
                .filter(|l| !l.is_empty())
                .filter_map(|l| l.split('\t').next().map(|s| s.to_string()))
                .collect();
            if !serials.is_empty() {
                res.push(OtherServer { port: p, pid, serials });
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
        raw.push(AdbDevice {
            addr: serial.clone(),
            serial,
            state,
            transport_id: tid,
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
    while !stop.load(Ordering::Relaxed) && !EXITING.load(Ordering::SeqCst) {
        match open_service(None, "host:track-devices-l", 8000).await {
            Ok(mut sock) => {
                let mut head = [0u8; 4];
                loop {
                    if stop.load(Ordering::Relaxed) || EXITING.load(Ordering::SeqCst) {
                        return;
                    }
                    if sock.read_exact(&mut head).await.is_err() {
                        break;
                    }
                    let len = usize::from_str_radix(std::str::from_utf8(&head).unwrap_or("0"), 16)
                        .unwrap_or(0);
                    let mut body = vec![0u8; len];
                    if len > 0 && sock.read_exact(&mut body).await.is_err() {
                        break;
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
        tokio::time::sleep(Duration::from_millis(1000)).await;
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
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let sem = sem.clone();
        handles.push(tokio::spawn(async move {
            let Ok(_permit) = sem.acquire().await else {
                return None;
            };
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
    let mut open = Vec::new();
    for h in handles {
        if let Ok(Some(hit)) = h.await {
            open.push(hit);
        }
    }
    open
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_serials_disambiguated_by_transport_id() {
        let payload = "0123456789ABCDEF device product:a model:M transport_id:4\n\
                       0123456789ABCDEF device product:a model:M transport_id:9\n\
                       192.168.1.20:5555 device transport_id:11\n";
        let list = parse_device_list(payload);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].addr, "0123456789ABCDEF@t4");
        assert_eq!(list[1].addr, "0123456789ABCDEF@t9");
        assert_eq!(list[2].addr, "192.168.1.20:5555");
        assert_eq!(split_addr(&list[0].addr), ("0123456789ABCDEF", Some("4")));
        assert!(is_wifi_serial(&list[2].addr));
        assert!(!is_wifi_serial(&list[0].addr));
    }
}
