<div align="center">

# 📱 ControlPhone

**Free, open-source control center for many Android phones at once — view every screen live, control one phone or a whole group in sync.**

**Unlimited devices · No ads · No hidden background tasks · Optimized to be as light as possible**

[Tiếng Việt](README.vi.md) · English

UI languages: English · Tiếng Việt · 简体中文 · 繁體中文 · Deutsch · Français

![ControlPhone](docs/screenshot-grid.jpg)

<sub>Phone screens in the screenshots are placeholders.</sub>

</div>

---

> **🆕 ControlPhone 3 — 100% native Rust + Direct3D 12 GPU UI.** Starting with version 3.0, ControlPhone's native Windows app is rewritten from the ground up in **100% Rust** with **Direct3D 12 GPU rendering (`egui`/`wgpu`)** and **FFmpeg + AVX2 SIMD** video conversion (**~3× faster** pixel pipeline, **zero garbage-collection pauses**, eliminating the 200–500 ms WPF UI stalls on 100+ phone farms, automatic off-screen FFmpeg memory parking, and instant live language switching without restarting). Download **`ControlPhone-v3.x-win64.zip`** (~15 MB — over 5× smaller than 2.x) from [Releases](https://github.com/mahiepit/ControlPhone/releases), extract and run **`ControlPhone.exe`** — no `.NET`, no `Node.js`, and no browser required. Your phone numbers, names, groups, and settings from 1.x / 2.x stay 100% compatible (copy your `data` folder over or use *Import data from an older version…*). Source: [`rust/`](rust/) (the 2.x C#/WPF source in [`native/`](native/) and 1.x web version `ControlPhone.bat` remain in this repository).

## ✨ Why ControlPhone

| | |
|---|---|
| ♾️ **Unlimited devices** | No device cap, no license key, no "pro" version. Designed for 100+ phones on one PC (tested live with 20 phones, benchmarked at 100 streams). |
| 🚫 **No ads, no tracking** | No ads, no telemetry, no account. The app talks only to your phones and your own PC (Internet is used once, to download scrcpy during setup). |
| 💤 **No hidden background tasks** | Nothing is installed as a service, nothing starts with Windows. Close the app window and ControlPhone stops. The ADB server is **left running** so other tools and scripts keep their phone connections (ControlPhone 2.0.10+; tick *Settings → Stop ADB when ControlPhone exits* if you want it stopped too). No app is installed on the phones either — the screen server (one small file in `/data/local/tmp`) runs only while connected. |
| 🪶 **Lightweight by design** | Hardware H.264 encoding on the phone, decoding in your browser (WebCodecs). Idle phones cost ~6 kbps each; phones that are off-screen or paused send nothing. |
| 🆓 **Free & open source** | MIT license. Use it, modify it, share it. |

## 🚀 Features

**Live screen grid**
- See every phone live in a resizable grid, "fit to screen" in one click.
- Light grid streams (360p–720p, adjustable) + a sharp large view (up to 1280px / 30 fps) for the phone you are working on.
- While a phone is enlarged (ControlPhone 2.2+), the grid is hidden and the other phones are neither decoded nor drawn — the PC only processes that one phone. Their sessions stay open, so synced control still reaches them and the grid is back at once when you close the large view (can be turned off in Settings).
- Only visible tiles are decoded; minimizing the window pauses everything.
- **Pause viewing** for one phone or a group (the phone stops streaming but stays controllable).
- **Show only these phones**: hide and pause every other phone, restore with one click.

**Control — directly on the small screens**
- Mouse = finger on any tile: tap, swipe, long-press. Middle click = Home, side button = Back, Shift + wheel = scroll, Alt + drag = pinch zoom.
- Type on the keyboard while hovering a phone; **Ctrl+V pastes your PC clipboard into all selected phones** (any language, emoji).
- **Click** = select one phone · **Ctrl+click** = add/remove to the group · drag a box to select many · Ctrl+A = all.
- **Group sync is automatic**: when 2+ phones are selected, anything you do on one of them is repeated on the whole group (F3 to pause sync).
- Turn the **physical screen off** while you keep viewing and controlling (saves battery; restored when you exit). Enabled by default.

**Right-click menu on any phone**

![Right-click menu](docs/screenshot-menu.jpg)

1. Zoom (large view of that phone; group sync still applies)
2. Install APK
3. Import file to the phone
4. Export file to the PC
5. ADB commands ▸ (device info, battery, storage, RAM, IP/Wi-Fi, current app, installed apps, show/hide navigation bar, Wi-Fi/data on/off, clear cache, close background apps, set battery to 100% / restore real battery, custom command, reboot)
6. Open network settings
7. Open Settings

**Batch tools (for all selected phones)**
- Back / Home / Recents / Power / Volume / unlock / screen off-on
- Send text, paste, open URL, launch / stop / clear / uninstall apps
- Install APK — `.apk` or split packages (`.apks`, `.xapk`, `.apkm`) — from the toolbar, from the zoom view, or by drag & drop; push files, file browser (download / upload / delete)
- ADB shell (optionally as root) with per-phone results, batch screenshots
- Zoom view: one click copies a full-resolution screenshot to the PC clipboard — just paste it anywhere with Ctrl+V
- Rename, renumber, groups, filters, search, battery & temperature at a glance

**Connections**
- **USB** — detected instantly.
- **Wi-Fi** — USB → Wi-Fi / LAN in one click (and back to USB), for one phone or for all selected phones at once (*Connect* button in the toolbar); each phone remembers its choice. Connect by IP, LAN scan, Android 11+ pairing code. A phone connected by both USB and Wi-Fi appears once and fails over automatically; Wi-Fi phones reconnect automatically.
- **Two modes on launch (ControlPhone 2.1+)** — *Control All Devices* (the whole set of phones, grid + sync) or *Show only 1 phone*: pick a phone from the list and ControlPhone connects only to that phone and shows it large — the smoothest way to work on one phone. Switch any time from the top bar.
- **Root** — detected automatically; root shell, permanent ADB over Wi-Fi, and auto-installs this PC's ADB key into `/data/misc/adb/adb_keys` so rooted phones never ask "Allow USB debugging?" again (ideal for screenless box phones). The key is re-checked every time a phone connects and put back if Android removed it, and on Android 11+ the automatic 7-day revocation of USB debugging authorizations is turned off (`adb_allowed_connection_time = 0`). If a phone that runs Xiaowei's `xwdb` module (its own root adbd on Wi-Fi port 15555) still ends up waiting for "Allow USB debugging?", ControlPhone goes in through xwdb, puts the key back, reconnects USB and closes the leftover dialog — the phone is back in a few seconds without anyone tapping Allow. A new phone whose xwdb address is not known yet is found by scanning port 15555 on the PC's local networks and matching its USB serial.
- **Autoboot (rooted, Android 7+, ControlPhone 2.1.2+)** — box phones have no power button: a phone that powers off with the cable in (or sometimes after a reboot) stops on the charging screen and disappears from USB. ControlPhone installs `/system/etc/init/n9autoboot.rc` once per phone (skipped if already there, no reboot), so a phone that lands in charging mode boots straight into Android. Installs are logged to `data\logs\autoboot.log`.
- **OTG / LAN boxes (ControlPhone 2.2+, opt-in)** — phone-farm boxes that switch the phones to Ethernet ("OTG mode") leave no USB link to the PC. With *OTG/LAN mode* on (Settings), ControlPhone scans the PC's local networks every 20 s for phones with ADB over network (port 5555, configurable) and connects them by itself — plug a phone into the box and it appears, no IP to type and no scan button. *OTG/LAN: enable ADB over network* prepares the USB-connected phones first (rooted phones keep the port after a reboot, and rooted phones plugged in for the first time are prepared automatically). A phone reached over the network lands on the same tile and number it has over USB: ControlPhone reads its real USB serial (rooted phones), which also works on ROMs that clone `ro.serialno`. The scan follows the PC's network mask (up to /22), so a 200-phone farm on a /23 is covered. [`tools/mikrotik/farm-router.rsc`](tools/mikrotik/farm-router.rsc) is a one-shot MikroTik (RouterOS 7) config for such a farm: router 192.168.1.1, LAN 192.168.0.0/23 with a single DHCP server for all boxes, NAT to the ISP modem.
- **Recovery / TWRP (ControlPhone 2.2+)** — a phone that boots into recovery keeps its tile and number and shows the recovery screen, with touch, in the grid and in the large view. There is no Android in recovery, so ControlPhone pushes a small native helper (`native/recovery/cprec.c`) to `/tmp`: it reads the framebuffer and injects touch/keys. Boards without a screen have no touch device, so the helper creates a virtual one. *Reboot to Recovery (TWRP)* / *Reboot to Android* are in the tile menu. Framebuffer (fbdev) recoveries only for now.
- **OTG** — launches `scrcpy --otg` (keyboard/mouse over USB without USB debugging).
- Native scrcpy window for any phone as a fallback.

## 📥 Install

### Option 1 — Native Windows Release ZIP (recommended, nothing else to install)
1. Download `ControlPhone-v3.x.y-win64.zip` from [Releases](https://github.com/mahiepit/ControlPhone/releases).
2. Extract it anywhere.
3. Double-click **`ControlPhone.exe`**.

The ~15 MB ZIP is a standalone native Rust executable bundled with the official ADB and scrcpy/FFmpeg binaries.

### Option 2 — From source (Rust 3.x or Web 1.x)
**Native Rust 3.x** (Windows 10/11 x64, [Rust toolchain](https://rustup.rs), plus Node.js once to fetch `vendor/scrcpy`):
```bash
git clone https://github.com/mahiepit/ControlPhone.git
cd ControlPhone
npm install && npm run setup
npm run pack:rust
```
This builds `dist/ControlPhone-v3.x.y-win64.zip`.

**Web edition 1.x** (Windows 10/11, [Node.js 18+](https://nodejs.org), Microsoft Edge or Google Chrome):
```bash
npm install
npm run setup
npm start
```
`npm run setup` downloads scrcpy v5.0 from the official GitHub release and verifies its SHA-256.

### On each phone
Android 5.0 or newer (the minimum of scrcpy-server 5.0).

1. Enable **Developer options** → **USB debugging**.
2. Plug it in and tap **Allow** on the phone.

That's it — the phone appears in the grid within a few seconds. No app is installed on the phone.

## 🖱️ Quick reference

| Action | How |
|---|---|
| Select one phone | Click its tile header (or tap a phone outside the current group) |
| Build a group | Ctrl+click phones, drag a box, or Ctrl+A |
| Control the group | Just operate any phone of the group (sync is automatic, F3 to pause) |
| Large view | Right-click → Zoom, or double-click the tile header |
| Paste to all selected | Ctrl+V |
| Phone menu | Right-click the phone |
| Pause one phone / group | Right-click → Pause viewing |
| Focus on a few phones | Right-click → Show only these phones (purple button at the top to restore) |
| Change language | Language selector at the top right |
| Quality & options | ⚙ Settings |

## ⚡ Performance

Measured on a Windows PC (22 threads) with 20 phones running a 3D game (every phone at its 15 fps cap):

| | 20 phones (Balanced) | 20 phones (Ultra-light) | Estimated 100 phones (Ultra-light) |
|---|---|---|---|
| Total video bandwidth | 12 Mbps | 6.3 Mbps | ~32 Mbps |
| Browser (decode + draw) | 0.8 core | 0.6 core | ~3 cores |
| ControlPhone server | 0.1 core, ~100 MB RAM | 0.07 core | ~0.35 core |
| On the phone (scrcpy) | 1.5–3 % CPU | — | — |

Decoding benchmark: 100 streams × 15 fps (1,500 frames/s) decoded with the UI still at 60 fps.
Idle phones (static screen) cost about 6 kbps each.

**Tips for 100 phones:** use the *Ultra-light* preset, spread the phones over several USB controllers (a single USB controller usually handles only a few dozen phones), and pause viewing for phones you don't need to watch.

## ❓ Troubleshooting

- **Tile stuck on "Connecting…"** — right-click → Reconnect stream, or *Restart ADB* in the sidebar.
- **"Could not start scrcpy on this phone"** — scrcpy-server failed 3 times in a row on that phone; ControlPhone 2 keeps retrying every minute and writes the server's command line and output to `data\logs\scrcpy-<serial>.log`. Please attach that file when [opening an issue](https://github.com/mahiepit/ControlPhone/issues).
- **Phone numbers / names lost after updating ControlPhone** — the new version was extracted into a new folder without your `data`. ControlPhone 2.0.9+ offers to bring the old data over on first start; you can also do it any time in Settings → *Import data from an older version…*.
- **Black screen** — the phone's screen is asleep: use *Unlock* or *Screen on*.
- **Keyboard input not reaching the phone** — hover the phone (or click the large view) first; tap a text field on the phone.
- **Wi-Fi connection refused** — some ROMs block ADB over TCP (common on Samsung Android 11+); use *Pairing code (Android 11+)* instead.
- **Navigation bar visible in games on Android 10** — select the phones → right-click → ADB commands → *Hide 3-button bar for the current app*.
- **No video in the browser** — use a recent Microsoft Edge or Google Chrome (WebCodecs required).

## ❤️ Support the project

ControlPhone is free and always will be. If it saves you time or money, a donation keeps it maintained and improving. Thank you!

<table>
<tr>
<td align="center"><b>PayPal</b><br><img src="public/img/donate-paypal.svg" width="180" alt="PayPal QR"><br><a href="https://paypal.me/thaogia">paypal.me/thaogia</a></td>
<td align="center"><b>BNB (BEP-20) / ETH (ERC-20)</b><br><img src="public/img/donate-crypto.svg" width="180" alt="BNB / ETH QR"><br><code>0xd09c2E60cbC8526976C436e316630FA64296E824</code></td>
</tr>
</table>

Please double-check the network (BNB Smart Chain or Ethereum) before sending crypto.

## 🔗 More projects

- **[open-phone-database](https://github.com/mahiepit/open-phone-database)**: Android and iOS device models, specs and User-Agents, with a real-device check
- **[ChuotVan](https://github.com/mahiepit/ChuotVan)**: turn AI-sounding Vietnamese into natural Vietnamese
- **[DiaChiMoi](https://github.com/mahiepit/DiaChiMoi)**: convert old Vietnamese addresses to the 2025 administrative units
- **[SkillLint](https://github.com/mahiepit/SkillLint)**: lint Agent Skills (SKILL.md) for every coding agent
- **[PaperViet](https://github.com/mahiepit/PaperViet)**: read English research papers in Vietnamese

## 🧩 How it works

```
Phone (scrcpy-server, H.264 hardware encoder) ──adb──► ControlPhone.exe (Rust + Tokio + FFmpeg AVX2) ──► Direct3D 12 GPU UI (egui / wgpu)
                         ▲                                                                                          │
                         └────────────────────── touch / keys / text / batch commands ◄─────────────────────────────┘
```

```
rust/                   ControlPhone 3.x native Windows app (100% Rust + Direct3D 12 egui/wgpu)
tools/pack-rust.js      builds the ControlPhone 3.x release ZIP (~15 MB)
native/                 ControlPhone 2.x C#/WPF source + Android helper keyboard & TWRP recovery helper
server/ & public/       ControlPhone 1.x Web edition + shared language dictionaries (public/js/lang/)
tools/setup.js          downloads & SHA-256 verifies official scrcpy v5.0
```

Want to add a language? Copy `public/js/lang/en.js`, translate the values, add it to `LANGS` in `public/js/i18n.js`, and run `npm run i18n:check`.

## 📄 License

[MIT](LICENSE) © Thảo Gia. Third-party components (scrcpy, adb, ws, Node.js) are listed in [NOTICE.md](NOTICE.md).
ControlPhone is an independent project, not affiliated with Genymobile or Google.
Use it responsibly and in accordance with the terms of the apps and services you use.
