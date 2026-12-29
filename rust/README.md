# ControlPhone 3 (Rust + Direct3D 12)

ControlPhone viết bằng **100% Rust thuần** và vẽ bằng **GPU Direct3D 12 (`egui` / `wgpu`)**, không phụ thuộc runtime `.NET` / `WPF` hay `Node.js` / trình duyệt.

- **Không Garbage Collector, không khựng giao diện WPF**: mỗi luồng video đọc socket bằng bộ đệm tái sử dụng, giải mã bằng FFmpeg native (`avcodec`/`avutil`), đổi màu YUV420p/YUVJ420p → RGBA8 trực tiếp bằng **AVX2 SIMD** và đẩy lên texture Direct3D 12.
- **Tự đóng băng (park) bộ giải mã cho ô khuất**: máy cuộn ra ngoài vùng nhìn, đang tạm dừng xem, hoặc bị ẩn khi phóng to 1 máy (`FocusViewer`) được tự động giải phóng ngữ cảnh FFmpeg (~6 MB RAM/máy) và tự mở lại ngay khi nhận keyframe mới.
- **Đầy đủ 100% tính năng thực chiến của bản 2.x**: giao thức socket ADB trực tiếp, định danh serial USB thật qua cả mạng LAN/WiFi, tự cấp lại quyền ADB qua `xwdb` (`:15555`), tự động khám phá OTG/LAN (`/22`..`/30`), màn hình + cảm ứng ảo TWRP Recovery (`cprec`), Autoboot cho box không nút nguồn, bàn phím "chỉ nhập từ PC", cài gói `.apk`/`.apks`/`.xapk`/`.apkm` + OBB, 6 ngôn ngữ (đổi tức thì không cần khởi động lại app).
- **Tương thích ngược 100% dữ liệu**: dùng chung `data/config.json`, `data/native-ui.json` và `public/js/lang/*.js` với các bản 1.x / 2.x.

## Cấu trúc

| Tệp | Nội dung |
|---|---|
| `src/adb.rs` | Giao thức socket ADB trực tiếp (`127.0.0.1:5037`), quản lý vòng đời tiến trình `adb.exe` con, cấy khoá root, quét cổng TCP LAN hàng loạt |
| `src/ffmpeg.rs` | Nạp động `avcodec`/`avutil`, bộ giải mã H.264 an toàn đa luồng, AVX2 SIMD YUV420 → RGBA8, tự đóng băng ngữ cảnh khi ô khuất |
| `src/scrcpy.rs` | Phiên `scrcpy-server 5.0`, giới hạn lệnh 240 byte cho Samsung, giữ kết nối USB khi đứng yên, gom lô lệnh chạm/di chuyển (`is_stale_move`) |
| `src/recovery.rs` | Phiên Recovery / TWRP (`cprec-arm` / `cprec-arm64`), giải nén RLE và bơm cảm ứng ảo `uinput` |
| `src/helpers.rs` | Autoboot (`n9autoboot.rc`), bàn phím PC (`ControlPhoneKeyboard.apk`), giải nén gói `.xapk`/`.apks` + OBB, thao tác điều khiển nhanh |
| `src/store.rs`, `src/i18n.rs` | Lưu trữ `data/config.json` nguyên tử (chống ghi đè khi tệp hỏng, tự sao lưu `.bak`), nhập dữ liệu bản cũ, dịch 6 ngôn ngữ |
| `src/manager.rs`, `src/actions.rs` | Quản lý thiết bị, chuyển USB ↔ WiFi/LAN, OTG/LAN, tự cứu `xwdb`, luồng tăng tốc 30 fps khi trỏ chuột, 19 thao tác hàng loạt |
| `src/ui/*`, `src/win32.rs` | Giao diện Direct3D 12, màn hình chọn chế độ, lưới ô máy, phóng to, menu chuột phải, 18 hộp thoại, clipboard đôi PNG+DIB, `CP_SELFTEST` |

## Build & Kiểm thử

```powershell
# Chạy kiểm thử tự động
cargo test --manifest-path rust/Cargo.toml

# Tự kiểm tra & chụp ảnh giao diện ra thư mục tạm
$env:CP_SELFTEST = "$env:TEMP\cp-selftest"; cargo run --release --manifest-path rust/Cargo.toml

# Đóng gói bản phát hành gọn nhẹ (dist/ControlPhone-v3.0.0-win64.zip)
node tools/pack-rust.js
```
