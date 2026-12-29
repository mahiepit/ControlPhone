use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use regex::Regex;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::mpsc;

use crate::adb;
use crate::ffmpeg::FrameBuffer;
use crate::scrcpy::msg;
use crate::win32::find_asset;

pub const KEY_POWER: u16 = 116;
pub const KEY_VOLUME_UP: u16 = 115;
pub const KEY_VOLUME_DOWN: u16 = 114;
pub const KEY_HOME: u16 = 102;
pub const KEY_BACK: u16 = 158;

pub struct RecoverySession {
    pub addr: String,
    pub output: Arc<FrameBuffer>,
    pub hq_output: Arc<FrameBuffer>,
    pub screen_w: AtomicU32,
    pub screen_h: AtomicU32,
    pub touch_mode: AtomicU8,
    pub has_keys: AtomicBool,
    pub name: Mutex<String>,
    pub device: Mutex<String>,
    pub running: AtomicBool,
    closed: AtomicBool,
    pub frames: AtomicU64,
    send_tx: Mutex<Option<mpsc::UnboundedSender<[u8; 8]>>>,
    on_info: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    on_ended: Mutex<Option<Box<dyn Fn(String) + Send + Sync>>>,
    close_notify: tokio::sync::Notify,
}

impl RecoverySession {
    pub fn new(
        addr: String,
        on_info: Box<dyn Fn() + Send + Sync>,
        on_ended: Box<dyn Fn(String) + Send + Sync>,
    ) -> Arc<Self> {
        Arc::new(Self {
            addr,
            output: Arc::new(FrameBuffer::new()),
            hq_output: Arc::new(FrameBuffer::new()),
            screen_w: AtomicU32::new(0),
            screen_h: AtomicU32::new(0),
            touch_mode: AtomicU8::new(0),
            has_keys: AtomicBool::new(false),
            name: Mutex::new("Recovery".to_string()),
            device: Mutex::new(String::new()),
            running: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            frames: AtomicU64::new(0),
            send_tx: Mutex::new(None),
            on_info: Mutex::new(Some(on_info)),
            on_ended: Mutex::new(Some(on_ended)),
            close_notify: tokio::sync::Notify::new(),
        })
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        let info = adb::shell(
            &self.addr,
            "echo \"ARCH=$(uname -m)\"; echo \"TWRP=$(getprop ro.twrp.version)\"; echo \"DEV=$(getprop ro.product.device)\"",
            10_000,
        )
        .await?;

        let val = |k: &str| -> String {
            Regex::new(&format!(r"{k}=(\S*)"))
                .ok()
                .and_then(|re| re.captures(&info))
                .and_then(|c| c.get(1))
                .map(|m| m.as_str().to_string())
                .unwrap_or_default()
        };

        let twrp = val("TWRP");
        if !twrp.is_empty() {
            *self.name.lock() = format!("TWRP {twrp}");
        }
        *self.device.lock() = val("DEV");
        let arch = val("ARCH");
        let arm64 = arch.contains("64");
        if !arch.is_empty() && !arm64 && !arch.starts_with("arm") {
            return Err(format!("Recovery trên CPU {arch} chưa được hỗ trợ"));
        }

        let helper_candidates: &[&str] = if arm64 {
            &["recovery/cprec-arm64", "native/recovery/cprec-arm64"]
        } else {
            &["recovery/cprec-arm", "native/recovery/cprec-arm"]
        };
        let local = find_asset(helper_candidates)
            .ok_or_else(|| format!("Thiếu tệp helper {}", helper_candidates[0]))?;
        if self.closed.load(Ordering::Acquire) {
            return Err("disposed".to_string());
        }

        let remote = "/tmp/cprec";
        let mut push_args = adb::sel(&self.addr);
        push_args.extend([
            "push".to_string(),
            local.to_string_lossy().into_owned(),
            remote.to_string(),
        ]);
        let (code, out) = adb::run_adb(&push_args, 30_000, None).await;
        if code != 0 {
            return Err(format!("Không đẩy được helper lên máy: {out}"));
        }
        adb::shell(&self.addr, &format!("chmod 755 {remote}"), 8000).await?;
        if self.closed.load(Ordering::Acquire) {
            return Err("disposed".to_string());
        }

        let sock = adb::open_service(Some(&self.addr), &format!("exec:{remote} stream 1600 120"), 15_000).await?;
        let (rd, mut wr) = sock.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<[u8; 8]>();
        *self.send_tx.lock() = Some(tx);
        self.running.store(true, Ordering::Release);

        // Writer
        {
            let me = self.clone();
            tokio::spawn(async move {
                loop {
                    tokio::select! {
                        _ = me.close_notify.notified() => break,
                        cmd = rx.recv() => match cmd {
                            Some(pkt) => { if wr.write_all(&pkt).await.is_err() { break; } }
                            None => break,
                        }
                    }
                }
            });
        }

        // Reader
        {
            let me = self.clone();
            tokio::spawn(async move {
                me.read_loop(rd).await;
            });
        }

        Ok(())
    }

    async fn read_loop(self: Arc<Self>, rd: tokio::net::tcp::OwnedReadHalf) {
        let mut reason = "recovery đóng kết nối".to_string();
        let mut s = BufReader::with_capacity(64 * 1024, rd);
        let mut head = [0u8; 12];
        let mut rle: Vec<u8> = Vec::new();
        let mut uinput_asked = false;

        while !self.closed.load(Ordering::Acquire) {
            let ok = tokio::select! {
                _ = self.close_notify.notified() => false,
                r = s.read_exact(&mut head) => r.is_ok(),
            };
            if !ok {
                break;
            }
            if &head[0..4] == b"CPI1" {
                let sw = u16::from_le_bytes([head[4], head[5]]) as u32;
                let sh = u16::from_le_bytes([head[6], head[7]]) as u32;
                self.screen_w.store(sw, Ordering::Relaxed);
                self.screen_h.store(sh, Ordering::Relaxed);
                let tm = head[8];
                self.touch_mode.store(tm, Ordering::Relaxed);
                self.has_keys.store(head[9] != 0, Ordering::Relaxed);
                if tm == 0 && !uinput_asked {
                    uinput_asked = true;
                    self.send_cmd(b'U', 0, 0, 0);
                }
                if let Some(cb) = self.on_info.lock().as_ref() {
                    cb();
                }
                continue;
            }
            if &head[0..4] != b"CPF1" {
                let mut rest = [0u8; 400];
                let n = tokio::time::timeout(Duration::from_millis(500), s.read(&mut rest))
                    .await
                    .ok()
                    .and_then(|r| r.ok())
                    .unwrap_or(0);
                let mut err_str = format!(
                    "{}{}",
                    String::from_utf8_lossy(&head),
                    String::from_utf8_lossy(&rest[..n])
                )
                .replace("CPREC_ERR", "")
                .trim()
                .to_string();
                if err_str.contains("fb:") {
                    err_str = format!("Không đọc được màn hình của recovery này ({err_str})");
                }
                reason = err_str;
                break;
            }

            let w = u16::from_le_bytes([head[4], head[5]]) as u32;
            let h = u16::from_le_bytes([head[6], head[7]]) as u32;
            let len = u32::from_le_bytes([head[8], head[9], head[10], head[11]]) as usize;
            let max_bytes = (w as usize) * (h as usize) * 4;
            if w == 0 || h == 0 || len == 0 || len > max_bytes || (len & 3) != 0 {
                reason = "dữ liệu khung hình không hợp lệ".to_string();
                break;
            }
            if rle.len() < len {
                rle.resize(len, 0);
            }
            if s.read_exact(&mut rle[..len]).await.is_err() {
                break;
            }
            let rle_slice = &rle[..len];
            let ok_dec = self
                .output
                .write_with(w, h, |px| decode_rle_to_rgba(rle_slice, px));
            if !ok_dec {
                reason = "dữ liệu khung hình không hợp lệ".to_string();
                break;
            }
            self.output.peek(|px, pw, ph| {
                self.hq_output.write_with(pw, ph, |dst| {
                    dst.copy_from_slice(px);
                    true
                });
            });
            self.frames.fetch_add(1, Ordering::Relaxed);
        }
        self.close(&reason);
    }

    fn send_cmd(&self, cmd: u8, a: u8, x: u16, y: u16) -> bool {
        if self.closed.load(Ordering::Acquire) {
            return false;
        }
        let mut p = [0u8; 8];
        p[0] = cmd;
        p[1] = a;
        p[2..4].copy_from_slice(&x.to_le_bytes());
        p[4..6].copy_from_slice(&y.to_le_bytes());
        self.send_tx
            .lock()
            .as_ref()
            .map(|tx| tx.send(p).is_ok())
            .unwrap_or(false)
    }

    pub fn touch(&self, action: u8, nx: f64, ny: f64) -> bool {
        let a = match action {
            msg::ACTION_DOWN => 0,
            msg::ACTION_UP => 2,
            _ => 1,
        };
        let x = (nx.clamp(0.0, 1.0) * 65535.0).round() as u16;
        let y = (ny.clamp(0.0, 1.0) * 65535.0).round() as u16;
        self.send_cmd(b'T', a, x, y)
    }

    pub fn key(&self, linux_code: u16, down: bool) -> bool {
        self.send_cmd(b'K', if down { 1 } else { 0 }, linux_code, 0)
    }

    pub fn key_press(&self, linux_code: u16) {
        self.key(linux_code, true);
        self.key(linux_code, false);
    }

    pub fn swipe(self: &Arc<Self>, x1: f64, y1: f64, x2: f64, y2: f64) {
        let me = self.clone();
        tokio::spawn(async move {
            let steps = 16;
            me.touch(msg::ACTION_DOWN, x1, y1);
            for i in 1..=steps {
                tokio::time::sleep(Duration::from_millis(20)).await;
                let t = i as f64 / steps as f64;
                me.touch(msg::ACTION_MOVE, x1 + (x2 - x1) * t, y1 + (y2 - y1) * t);
            }
            tokio::time::sleep(Duration::from_millis(40)).await;
            me.touch(msg::ACTION_UP, x2, y2);
        });
    }

    pub fn close(&self, reason: &str) {
        if self.closed.swap(true, Ordering::AcqRel) {
            return;
        }
        self.running.store(false, Ordering::Release);
        *self.send_tx.lock() = None;
        self.close_notify.notify_waiters();
        if let Some(cb) = self.on_ended.lock().take() {
            cb(reason.to_string());
        }
    }

    pub fn dispose(&self) {
        self.close("dừng");
    }
}

/// Giải nén RLE (count, B, G, R) của helper cprec sang RGBA8 [R, G, B, 255].
pub fn decode_rle_to_rgba(rle: &[u8], px: &mut [u8]) -> bool {
    if (rle.len() & 3) != 0 {
        return false;
    }
    let mut o = 0usize;
    for chunk in rle.chunks_exact(4) {
        let n = chunk[0] as usize;
        let (b, g, r) = (chunk[1], chunk[2], chunk[3]);
        if n == 0 || o + n * 4 > px.len() {
            return false;
        }
        let pixel = u32::from_ne_bytes([r, g, b, 255]);
        let dst_u32 = unsafe {
            std::slice::from_raw_parts_mut(px.as_mut_ptr().add(o) as *mut u32, n)
        };
        dst_u32.fill(pixel);
        o += n * 4;
    }
    o == px.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rle_decode_valid_and_invalid_lengths() {
        let rle = [3u8, 10, 20, 30, 1, 1, 2, 3]; // B=10,G=20,R=30 -> RGBA=[30,20,10,255]
        let mut px = [0u8; 16];
        let mut bad = [0u8; 12];
        assert!(decode_rle_to_rgba(&rle, &mut px));
        assert_eq!(
            px,
            [30, 20, 10, 255, 30, 20, 10, 255, 30, 20, 10, 255, 3, 2, 1, 255]
        );
        assert!(!decode_rle_to_rgba(&rle, &mut bad));
    }
}
