<div align="center">

# 📱 ControlPhone

**Phần mềm miễn phí, mã nguồn mở để xem và điều khiển hàng loạt điện thoại Android cùng lúc — xem trực tiếp mọi màn hình, điều khiển 1 máy hoặc cả nhóm đồng bộ.**

**Không giới hạn thiết bị · Không quảng cáo · Không tác vụ chạy ngầm · Đã tối ưu để nhẹ nhàng nhất**

Tiếng Việt · [English](README.md)

Ngôn ngữ giao diện: Tiếng Việt · English · 简体中文 · 繁體中文 · Deutsch · Français

![ControlPhone](docs/screenshot-grid.jpg)

<sub>Màn hình điện thoại trong ảnh là hình minh hoạ.</sub>

</div>

---

> **🆕 ControlPhone 3 — 100% Rust thuần + GPU Direct3D 12.** Từ bản 3.0, toàn bộ ứng dụng Windows của ControlPhone được viết lại bằng **Rust thuần** kết hợp dựng hình trực tiếp trên **GPU Direct3D 12 (`egui`/`wgpu`)** và giải mã video **FFmpeg + tập lệnh SIMD AVX2** (nhanh gần **3×**, **0 thu gom rác GC**, loại bỏ hoàn toàn hiện tượng khựng giao diện 200–500 ms của WPF trên dàn 100+ máy, tự giải phóng RAM của máy đang cuộn khuất / tạm dừng, đổi ngôn ngữ tức thì không cần khởi động lại). Tải **`ControlPhone-v3.x-win64.zip`** (~15 MB, nhẹ hơn 5× so với bản 2.x) ở mục [Releases](https://github.com/mahiepit/ControlPhone/releases), giải nén và chạy **`ControlPhone.exe`** — không cần cài `.NET`, không cần `Node.js` hay trình duyệt. Tên, số thứ tự, nhóm và cài đặt của bản 1.x / 2.x được giữ nguyên 100% (chép thư mục `data` cũ sang hoặc dùng *Nhập dữ liệu từ bản cũ…*). Mã nguồn: [`rust/`](rust/) (bản 2.x C#/WPF ở [`native/`](native/) và bản 1.x web `ControlPhone.bat` vẫn giữ trong kho mã).

## ✨ Điểm nổi bật

| | |
|---|---|
| ♾️ **Không giới hạn thiết bị** | Không giới hạn số máy, không key bản quyền, không bản "Pro". Thiết kế cho 100+ máy trên một máy tính (đã chạy thật 20 máy, đo thử 100 luồng hình). |
| 🚫 **Không quảng cáo, không theo dõi** | Không quảng cáo, không thu thập dữ liệu, không cần tài khoản. Phần mềm chỉ làm việc với điện thoại và máy tính của bạn (chỉ dùng Internet một lần để tải scrcpy khi cài đặt). |
| 💤 **Không tác vụ chạy ngầm** | Không cài dịch vụ, không tự chạy cùng Windows. Đóng cửa sổ ứng dụng là ControlPhone dừng hẳn. ADB server **vẫn được giữ chạy** để các công cụ / script khác không mất kết nối tới điện thoại (từ ControlPhone 2.0.10; muốn tắt luôn ADB thì chọn *Cài đặt → Tắt ADB khi thoát ControlPhone*). Không cài ứng dụng nào lên điện thoại — trình truyền hình (1 tệp nhỏ trong `/data/local/tmp`) chỉ chạy khi đang kết nối. |
| 🪶 **Tối ưu nhẹ nhất** | Điện thoại mã hoá H.264 bằng phần cứng, máy tính giải mã ngay trong trình duyệt (WebCodecs). Máy đứng yên chỉ tốn khoảng 6 kbps; máy bị cuộn khuất hoặc tạm dừng không gửi gì. |
| 🆓 **Miễn phí, mã nguồn mở** | Giấy phép MIT: dùng, sửa, chia sẻ thoải mái. |

## 🚀 Tính năng

**Lưới màn hình trực tiếp**
- Xem tất cả máy trong lưới, đổi kích thước ô, "vừa khít màn hình" bằng 1 nút.
- Lưới dùng luồng nhẹ (360p–720p, tuỳ chỉnh); màn hình lớn dùng luồng nét riêng (tới 1280px / 30 fps).
- Khi đang phóng to 1 máy (ControlPhone 2.2+), lưới được ẩn và các máy khác không được giải mã hay vẽ nữa, máy tính chỉ xử lý hình của đúng máy đó. Phiên của các máy khác vẫn mở, nên thao tác đồng bộ vẫn tới đủ máy và đóng màn hình lớn là lưới có hình lại ngay (tắt được trong Cài đặt).
- Chỉ giải mã các ô đang nhìn thấy; thu nhỏ cửa sổ là tạm dừng hết.
- **Tạm dừng xem** 1 máy hoặc 1 nhóm (máy ngừng gửi hình nhưng vẫn điều khiển được).
- **Chỉ hiển thị các máy này**: ẩn và tạm dừng mọi máy khác, bấm 1 nút để trở lại.

**Điều khiển trực tiếp trên màn hình nhỏ**
- Chuột = ngón tay trên mọi ô: chạm, vuốt, nhấn giữ. Chuột giữa = Home, nút bên chuột = Quay lại, Shift + lăn chuột = cuộn, Alt + kéo = thu phóng 2 ngón.
- Gõ phím khi trỏ chuột vào máy; **Ctrl+V dán clipboard máy tính vào tất cả máy đang chọn** (mọi ngôn ngữ, emoji).
- **Click** = chọn 1 máy · **Ctrl+click** = thêm/bớt máy vào nhóm · kéo khung = chọn nhiều · Ctrl+A = tất cả.
- **Tự động đồng bộ**: khi chọn từ 2 máy, thao tác trên một máy trong nhóm được lặp lại trên cả nhóm (F3 để tạm tắt).
- **Tắt màn hình thật** của điện thoại mà vẫn xem và điều khiển được (tiết kiệm pin; thoát app màn hình tự bật lại). Bật sẵn mặc định.

**Menu chuột phải trên mỗi máy**

![Menu chuột phải](docs/screenshot-menu.jpg)

1. Phóng to (màn hình lớn của máy đó; nếu thuộc nhóm vẫn đồng bộ)
2. Cài APK
3. Nhập tệp vào máy
4. Xuất tệp ra máy tính
5. Lệnh ADB ▸ (thông tin máy, pin, bộ nhớ, RAM, IP/WiFi, ứng dụng đang mở, danh sách ứng dụng, ẩn/hiện thanh 3 nút, bật/tắt WiFi & dữ liệu, dọn cache, đóng app nền, đặt pin 100% / khôi phục pin thật, lệnh tuỳ chỉnh, khởi động lại)
6. Mở cài đặt mạng
7. Mở Cài đặt

**Thao tác hàng loạt (cho các máy đang chọn)**
- Quay lại / Home / Đa nhiệm / Nguồn / Âm lượng / Mở khoá / Tắt-bật màn hình
- Gửi văn bản, dán, mở URL, mở / dừng / xoá dữ liệu / gỡ ứng dụng
- Cài APK (hoặc kéo thả tệp `.apk` vào cửa sổ), gửi tệp, trình duyệt tệp (tải về / tải lên / xoá)
- ADB shell (có thể chạy root) kèm kết quả từng máy, chụp màn hình hàng loạt
- Màn hình phóng to: bấm 1 nút là ảnh chụp màn hình (độ phân giải gốc) đã nằm trong clipboard máy tính — chỉ cần Ctrl+V để dán
- Đổi tên, đánh số, nhóm, bộ lọc, tìm kiếm, xem pin & nhiệt độ

**Kết nối**
- **USB** — nhận máy ngay khi cắm.
- **WiFi** — USB → WiFi bằng 1 nút (và WiFi → USB để chuyển lại), kết nối theo IP, quét mạng LAN, ghép nối mã (Android 11+). Máy có cả USB và WiFi chỉ hiện 1 ô và tự chuyển khi mất kết nối; máy WiFi tự kết nối lại.
- **2 chế độ khi mở app (ControlPhone 2.1+)** — *Điều khiển tất cả máy* (cả dàn, lưới + đồng bộ) hoặc *Chỉ hiển thị 1 điện thoại*: chọn 1 máy trong danh sách, ControlPhone chỉ kết nối máy đó và hiện màn hình lớn — mượt nhất khi làm việc với 1 máy. Đổi chế độ bất cứ lúc nào trên thanh trên cùng.
- **Root** — tự nhận; shell root, bật ADB WiFi cố định, và tự cấy khoá ADB của máy tính vào `/data/misc/adb/adb_keys` để máy root không bao giờ hỏi "Cho phép gỡ lỗi USB" lại (rất hợp cho box phone không màn hình). Khoá được kiểm tra lại mỗi lần máy kết nối và cấy lại nếu Android đã xoá. Trên Android 11+, ControlPhone tắt việc tự thu hồi uỷ quyền gỡ lỗi USB sau 7 ngày (`adb_allowed_connection_time = 0`). Nếu máy có module `xwdb` của Xiaowei (adbd riêng chạy root, cổng WiFi 15555) mà vẫn bị hỏi "Cho phép gỡ lỗi USB", ControlPhone tự sửa trong vài giây, không cần ai bấm Cho phép:
  1. vào máy qua xwdb;
  2. cấy lại khoá;
  3. kết nối lại USB;
  4. đóng hộp thoại còn treo.

  Máy mới, chưa biết địa chỉ xwdb, được tìm bằng cách quét cổng 15555 trong mạng LAN của máy tính và ghép theo serial USB.
- **Box OTG / LAN (ControlPhone 2.2+, tự bật khi cần)** — box phone farm chuyển điện thoại sang cổng mạng dây ("chế độ OTG") thì không còn cáp USB tới máy tính. Khi bật *Chế độ OTG/LAN* (Cài đặt):
  - ControlPhone quét mạng LAN của máy tính 20 giây một lần, tìm điện thoại đang mở ADB qua mạng (cổng 5555, đổi được) và tự kết nối. Cắm máy vào box là máy tự hiện, không phải nhập IP hay bấm quét.
  - Mục *OTG/LAN: bật ADB qua mạng* chuẩn bị các máy đang cắm USB trước khi gạt box sang OTG. Máy root giữ cổng sau khi khởi động lại, và máy root cắm USB lần đầu được tự chuẩn bị.
  - Máy kết nối qua mạng vẫn về đúng ô và số thứ tự như khi cắm USB: ControlPhone đọc serial USB thật của máy (máy root), đúng cả với ROM nhân bản `ro.serialno`.
  - Phạm vi quét theo đúng mặt nạ mạng của PC (tới /22), nên farm 200 máy dùng mạng /23 vẫn quét đủ.
  - [`tools/mikrotik/farm-router.rsc`](tools/mikrotik/farm-router.rsc) là cấu hình MikroTik (RouterOS 7) nạp một lần cho farm cỡ đó:
    - router `192.168.1.1`;
    - mạng `192.168.0.0/23`, chỉ một nơi cấp IP cho mọi box;
    - NAT ra modem nhà mạng.
- **Recovery / TWRP (ControlPhone 2.2+)** — máy khởi động vào recovery vẫn giữ ô và số thứ tự, và hiện màn hình recovery, chạm được, cả trên lưới lẫn màn hình lớn.
  - Recovery không có Android, nên ControlPhone đẩy một helper native nhỏ (`native/recovery/cprec.c`) lên `/tmp` để đọc framebuffer và bơm chạm/phím.
  - Board không màn hình không có thiết bị cảm ứng, nên helper tạo cảm ứng ảo.
  - Menu của ô có *Khởi động vào Recovery (TWRP)* và *Khởi động lại vào Android*.
  - Hiện chỉ hỗ trợ recovery dùng framebuffer (fbdev).
- **Autoboot (máy root, Android 7+, ControlPhone 2.1.2+)** — box phone không có nút nguồn: máy tắt khi đang cắm cáp (hoặc đôi khi sau khi khởi động lại) sẽ dừng ở màn hình sạc và biến mất khỏi USB. ControlPhone tự cài `/system/etc/init/n9autoboot.rc` một lần cho mỗi máy (đã có thì bỏ qua, không khởi động lại máy), để máy rơi vào chế độ sạc sẽ tự khởi động thẳng vào Android. Nhật ký cài ở `data\logs\autoboot.log`.
- **OTG** — mở `scrcpy --otg` (bàn phím/chuột qua USB, không cần Gỡ lỗi USB).
- Mở cửa sổ scrcpy gốc cho từng máy khi cần.

## 📥 Cài đặt

### Cách 1 — Bản ZIP Windows native (khuyên dùng, không cần cài thêm gì)
1. Tải `ControlPhone-v3.x.y-win64.zip` ở mục [Releases](https://github.com/mahiepit/ControlPhone/releases).
2. Giải nén ra thư mục bất kỳ.
3. Nhấp đúp **`ControlPhone.exe`**.

Bản ZIP (~15 MB) là ứng dụng Rust thuần chạy trực tiếp, đã kèm sẵn ADB và scrcpy/FFmpeg chính hãng.

### Cách 2 — Biên dịch từ mã nguồn Rust (bản 3.x) hoặc chạy bản Web (1.x)
**Bản Rust 3.x** (yêu cầu Windows 10/11 64-bit, [Rust toolchain](https://rustup.rs) + Node.js để tải `vendor/scrcpy` lần đầu):
```bash
git clone https://github.com/mahiepit/ControlPhone.git
cd ControlPhone
npm install && npm run setup
npm run pack:rust
```
Gói phát hành hoàn chỉnh được xuất ra tại `dist/ControlPhone-v3.x.y-win64.zip`.

**Bản Web 1.x** (yêu cầu Node.js 18+, Microsoft Edge hoặc Google Chrome):
```bash
npm install
npm run setup
npm start
```
`npm run setup` tải scrcpy v5.0 từ trang phát hành chính thức trên GitHub và kiểm tra mã SHA-256.

### Trên mỗi điện thoại
Android 5.0 trở lên (yêu cầu tối thiểu của scrcpy-server 5.0).

1. Bật **Tuỳ chọn nhà phát triển** → **Gỡ lỗi USB**.
2. Cắm USB và bấm **Cho phép** trên điện thoại.

Xong — vài giây sau máy hiện trong lưới. Không cài ứng dụng nào lên điện thoại.

## 🖱️ Thao tác nhanh

| Việc | Cách làm |
|---|---|
| Chọn 1 máy | Click thanh tiêu đề ô (hoặc chạm vào máy nằm ngoài nhóm) |
| Tạo nhóm | Ctrl+click các máy, kéo khung, hoặc Ctrl+A |
| Điều khiển cả nhóm | Thao tác trên bất kỳ máy nào trong nhóm (tự đồng bộ, F3 để tạm tắt) |
| Màn hình lớn | Chuột phải → Phóng to, hoặc nhấp đúp thanh tiêu đề ô |
| Dán vào các máy đang chọn | Ctrl+V |
| Menu của máy | Chuột phải vào máy |
| Tạm dừng 1 máy / 1 nhóm | Chuột phải → Tạm dừng xem |
| Chỉ xem vài máy | Chuột phải → Chỉ hiển thị máy này / nhóm này (nút tím trên cùng để trở lại) |
| Đổi ngôn ngữ | Ô chọn ngôn ngữ ở góc trên bên phải |
| Chất lượng & tuỳ chọn | ⚙ Cài đặt |

## ⚡ Hiệu năng

Đo trên máy tính Windows 22 luồng CPU, 20 điện thoại đang chạy game 3D (máy nào cũng chạy kịch trần 15 khung/giây):

| | 20 máy (Cân bằng) | 20 máy (Siêu nhẹ) | Ước tính 100 máy (Siêu nhẹ) |
|---|---|---|---|
| Tổng băng thông hình | 12 Mbps | 6,3 Mbps | ~32 Mbps |
| Trình duyệt (giải mã + vẽ) | 0,8 nhân | 0,6 nhân | ~3 nhân |
| Máy chủ ControlPhone | 0,1 nhân, ~100 MB RAM | 0,07 nhân | ~0,35 nhân |
| Trên điện thoại (scrcpy) | 1,5–3 % CPU | — | — |

Thử giải mã: 100 luồng × 15 khung/giây (1.500 khung/giây) mà giao diện vẫn 60 khung/giây.
Máy đứng yên chỉ tốn khoảng 6 kbps.

**Mẹo cho 100 máy:** dùng mức *Siêu nhẹ*, chia điện thoại ra nhiều bộ điều khiển USB (mỗi bộ thường chỉ nhận được vài chục máy), và tạm dừng xem các máy không cần theo dõi.

## ❓ Khắc phục sự cố

- **Ô báo "Đang kết nối…" mãi** — chuột phải → Kết nối lại luồng hình, hoặc *Khởi động lại ADB* ở thanh bên.
- **"Không khởi động được scrcpy trên máy này"** — scrcpy-server lỗi 3 lần liên tiếp trên máy đó; ControlPhone 2 tự thử lại mỗi phút và ghi dòng lệnh + đầu ra của server vào `data\logs\scrcpy-<serial>.log`. Hãy gửi kèm tệp này khi [báo lỗi](https://github.com/mahiepit/ControlPhone/issues).
- **Mất số thứ tự / tên máy sau khi cập nhật ControlPhone** — bản mới được giải nén ra thư mục mới, không có thư mục `data` cũ. Từ 2.0.9, lần chạy đầu app tự hỏi để mang dữ liệu cũ sang; hoặc làm bất cứ lúc nào ở Cài đặt → *Nhập dữ liệu từ bản cũ…*.
- **Màn hình đen** — màn hình điện thoại đang ngủ: bấm *Mở khoá* hoặc *Bật màn hình*.
- **Gõ phím không vào máy** — trỏ chuột vào máy (hoặc click màn hình lớn) trước; chạm vào ô nhập trên điện thoại.
- **Kết nối WiFi bị từ chối** — một số ROM chặn ADB qua TCP (hay gặp ở Samsung Android 11+); dùng *Ghép nối mã (Android 11+)*.
- **Android 10 vẫn hiện thanh 3 nút trong game** — chọn các máy → chuột phải → Lệnh ADB → *Ẩn thanh 3 nút cho ứng dụng đang mở*.
- **Không thấy hình** — dùng Microsoft Edge hoặc Google Chrome bản mới (cần WebCodecs).

## ❤️ Ủng hộ dự án

ControlPhone miễn phí và sẽ luôn miễn phí. Nếu phần mềm giúp bạn tiết kiệm thời gian hay chi phí, hãy ủng hộ để dự án được duy trì và phát triển. Cảm ơn bạn!

<table>
<tr>
<td align="center"><b>PayPal</b><br><img src="public/img/donate-paypal.svg" width="180" alt="PayPal QR"><br><a href="https://paypal.me/thaogia">paypal.me/thaogia</a></td>
<td align="center"><b>BNB (BEP-20) / ETH (ERC-20)</b><br><img src="public/img/donate-crypto.svg" width="180" alt="BNB / ETH QR"><br><code>0xd09c2E60cbC8526976C436e316630FA64296E824</code></td>
</tr>
</table>

Hãy kiểm tra đúng mạng (BNB Smart Chain hoặc Ethereum) trước khi gửi tiền mã hoá.

## 🔗 Dự án khác

- **[open-phone-database](https://github.com/mahiepit/open-phone-database)**: tra mã máy, thông số, User-Agent của điện thoại Android và iOS, kiểm tra máy thật
- **[ChuotVan](https://github.com/mahiepit/ChuotVan)**: biến văn AI, văn dịch máy thành tiếng Việt tự nhiên
- **[DiaChiMoi](https://github.com/mahiepit/DiaChiMoi)**: chuyển địa chỉ cũ sang đơn vị hành chính mới sau sáp nhập 2025
- **[SkillLint](https://github.com/mahiepit/SkillLint)**: kiểm tra SKILL.md có hợp lệ và chạy được trên mọi agent
- **[PaperViet](https://github.com/mahiepit/PaperViet)**: đọc bài báo khoa học tiếng Anh bằng tiếng Việt

## 📄 Giấy phép

[MIT](LICENSE) © Thảo Gia. Thành phần bên thứ ba (scrcpy, adb, ws, Node.js) được liệt kê trong [NOTICE.md](NOTICE.md).
ControlPhone là dự án độc lập, không liên quan tới Genymobile hay Google.
Hãy sử dụng có trách nhiệm và tuân thủ điều khoản của các ứng dụng, dịch vụ bạn dùng.
