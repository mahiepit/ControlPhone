use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::Arc;
use std::time::Duration;

use parking_lot::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::sync::{mpsc, watch};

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
    hq_active: AtomicBool,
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
    on_info: Option<Arc<dyn Fn() + Send + Sync>>,
    on_frame: Option<Arc<dyn Fn() + Send + Sync>>,
    on_ended: Mutex<Option<Box<dyn Fn(String) + Send + Sync>>>,
    close_tx: watch::Sender<bool>,
}

impl RecoverySession {
    pub fn new(
        addr: String,
        on_info: Box<dyn Fn() + Send + Sync>,
        on_frame: Box<dyn Fn() + Send + Sync>,
        on_ended: Box<dyn Fn(String) + Send + Sync>,
    ) -> Arc<Self> {
        let (close_tx, _) = watch::channel(false);
        Arc::new(Self {
            addr,
            output: Arc::new(FrameBuffer::new()),
            hq_output: Arc::new(FrameBuffer::new()),
            hq_active: AtomicBool::new(false),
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
            on_info: Some(Arc::from(on_info)),
            on_frame: Some(Arc::from(on_frame)),
            on_ended: Mutex::new(Some(on_ended)),
            close_tx,
        })
    }

    /// Bật/tắt sao chép khung sang `hq_output` (chỉ cấp phát bộ đệm HQ ~5.7 MB khi thực sự đang mở màn hình phóng to!).
    pub fn set_hq_active(&self, active: bool) {
        self.hq_active.store(active, Ordering::Release);
        if active {
            self.output.peek(|px, pw, ph| {
                self.hq_output.write_with(pw, ph, |dst| {
                    dst.copy_from_slice(px);
                    true
                });
            });
        } else {
            self.hq_output.shrink_buffers();
        }
    }

    pub async fn start(self: &Arc<Self>) -> Result<(), String> {
        let info = adb::shell(
            &self.addr,
            "echo \"ARCH=$(uname -m)\"; echo \"TWRP=$(getprop ro.twrp.version)\"; echo \"DEV=$(getprop ro.product.device)\"",
            10_000,
        )
        .await?;

        let val = |k: &str| -> String {
            let prefix = format!("{k}=");
            info.lines()
                .find_map(|l| l.trim().strip_prefix(&prefix))
                .and_then(|rest| rest.split_whitespace().next())
                .unwrap_or("")
                .to_string()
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

        let sock = adb::open_service(
            Some(&self.addr),
            &format!("exec:{remote} stream 1600 120"),
            15_000,
        )
        .await?;
        if self.closed.load(Ordering::Acquire) {
            return Err("disposed".to_string());
        }

        let (rd, mut wr) = sock.into_split();
        let (tx, mut rx) = mpsc::unbounded_channel::<[u8; 8]>();
        *self.send_tx.lock() = Some(tx);
        self.running.store(true, Ordering::Release);
        if self.closed.load(Ordering::Acquire) {
            self.running.store(false, Ordering::Release);
            *self.send_tx.lock() = None;
            return Err("disposed".to_string());
        }

        // Writer
        {
            let me = self.clone();
            let mut close_rx = self.close_tx.subscribe();
            tokio::spawn(async move {
                if *close_rx.borrow() {
                    return;
                }
                loop {
                    tokio::select! {
                        _ = close_rx.changed() => break,
                        cmd = rx.recv() => match cmd {
                            Some(pkt) => {
                                if wr.write_all(&pkt).await.is_err() {
                                    me.close("recovery đóng kết nối");
                                    break;
                                }
                            }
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
        let mut rle_buf: Vec<u8> = Vec::with_capacity(32 * 1024);
        let mut uinput_asked = false;
        let mut close_rx = self.close_tx.subscribe();

        while !self.closed.load(Ordering::Acquire) && !*close_rx.borrow() {
            let ok = tokio::select! {
                _ = close_rx.changed() => false,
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
                if let Some(cb) = &self.on_info {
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
            if rle_buf.len() < len {
                rle_buf.resize(len, 0);
            }
            let body_ok = tokio::select! {
                _ = close_rx.changed() => false,
                r = s.read_exact(&mut rle_buf[..len]) => r.is_ok(),
            };
            if !body_ok {
                break;
            }

            // Giải nén trên blocking pool và trả lại rle_buf để tái sử dụng 0 cấp phát!
            let me = self.clone();
            let mut moved_rle = std::mem::take(&mut rle_buf);
            let dec_res = tokio::task::spawn_blocking(move || {
                let ok = me
                    .output
                    .write_with(w, h, |px| decode_rle_to_rgba(&moved_rle[..len], px));
                if ok && me.hq_active.load(Ordering::Acquire) {
                    me.output.peek(|px, pw, ph| {
                        me.hq_output.write_with(pw, ph, |dst| {
                            dst.copy_from_slice(px);
                            true
                        });
                    });
                }
                moved_rle.clear();
                (ok, moved_rle)
            })
            .await;

            let Ok((ok_dec, returned_buf)) = dec_res else {
                break;
            };
            rle_buf = returned_buf;
            if !ok_dec {
                reason = "dữ liệu khung hình không hợp lệ".to_string();
                break;
            }
            self.frames.fetch_add(1, Ordering::Relaxed);
            if let Some(cb) = &self.on_frame {
                cb();
            }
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
        if !nx.is_finite() || !ny.is_finite() {
            return false;
        }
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
        let _ = self.close_tx.send(true);
        self.output.shrink_buffers();
        self.hq_output.shrink_buffers();
        if let Some(cb) = self.on_ended.lock().take() {
            cb(reason.to_string());
        }
    }

    pub fn dispose(&self) {
        self.close("dừng");
    }
}

/// Giải nén RLE (count, B, G, R) của helper cprec sang RGBA8 [R, G, B, 255] — 100% safe Rust (không vi phạm căn lề u32, tự vector hoá SIMD!).
pub fn decode_rle_to_rgba(rle: &[u8], px: &mut [u8]) -> bool {
    if (rle.len() & 3) != 0 || (px.len() & 3) != 0 {
        return false;
    }
    let mut o = 0usize;
    for chunk in rle.chunks_exact(4) {
        let n = chunk[0] as usize;
        let (b, g, r) = (chunk[1], chunk[2], chunk[3]);
        let span = n * 4;
        if n == 0 || o + span > px.len() {
            return false;
        }
        let rgba = [r, g, b, 255];
        for dst_px in px[o..o + span].chunks_exact_mut(4) {
            dst_px.copy_from_slice(&rgba);
        }
        o += span;
    }
    o == px.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rle_decode_valid_unaligned_and_invalid_lengths() {
        let rle = [3u8, 10, 20, 30, 1, 1, 2, 3]; // B=10,G=20,R=30 -> RGBA=[30,20,10,255]
        let mut raw = [0u8; 17]; // kiểm tra cả mảng lệch căn lề 1 byte (&mut raw[1..17])!
        let px = &mut raw[1..17];
        let mut bad = [0u8; 12];
        assert!(decode_rle_to_rgba(&rle, px));
        assert_eq!(&px[0..4], &[30, 20, 10, 255]);
        assert_eq!(&px[12..16], &[3, 2, 1, 255]);
        assert!(!decode_rle_to_rgba(&rle, &mut bad));
        assert!(!decode_rle_to_rgba(&[0, 1, 2, 3], &mut [0u8; 4]));
    }
}
