// Đóng gói bản phát hành ControlPhone 3 (100% Rust + Direct3D 12): dist/ControlPhone-v<version>-win64.zip
// Chạy: node tools/pack-rust.js
'use strict';
const fs = require('fs');
const path = require('path');
const { execFileSync } = require('child_process');

const ROOT = path.join(__dirname, '..');
const cargoToml = fs.readFileSync(path.join(ROOT, 'rust', 'Cargo.toml'), 'utf8');
const verMatch = cargoToml.match(/^version\s*=\s*"([^"]+)"/m);
if (!verMatch) throw new Error('Không đọc được version trong rust/Cargo.toml');
const version = verMatch[1];

const cargoHome = process.env.CARGO_HOME || path.join(process.env.USERPROFILE || '', '.cargo');
const cargoBin = fs.existsSync(path.join(cargoHome, 'bin', 'cargo.exe'))
  ? path.join(cargoHome, 'bin', 'cargo.exe')
  : 'cargo';

console.log(`Đang biên dịch ControlPhone v${version} (Rust release)...`);
execFileSync(cargoBin, ['build', '--release', '--manifest-path', path.join(ROOT, 'rust', 'Cargo.toml')], {
  stdio: 'inherit',
});

const exeSrc = path.join(ROOT, 'rust', 'target', 'release', 'ControlPhone.exe');
if (!fs.existsSync(exeSrc)) throw new Error('Không thấy ControlPhone.exe sau khi build');

const name = `ControlPhone-v${version}-win64`;
const DIST = path.join(ROOT, 'dist');
const STAGE = path.join(DIST, name);
const VENDOR = path.join(ROOT, 'vendor', 'scrcpy-win64-v5.0');
if (!fs.existsSync(VENDOR)) throw new Error('Thiếu vendor/scrcpy-win64-v5.0 — hãy chạy npm run setup trước');

fs.rmSync(STAGE, { recursive: true, force: true });
fs.mkdirSync(path.join(STAGE, 'adb'), { recursive: true });
fs.mkdirSync(path.join(STAGE, 'scrcpy'), { recursive: true });
fs.mkdirSync(path.join(STAGE, 'recovery'), { recursive: true });
fs.mkdirSync(path.join(STAGE, 'lang'), { recursive: true });

// 1) Thực thi chính (1 file Rust thuần, không cần cài .NET hay Node.js)
fs.copyFileSync(exeSrc, path.join(STAGE, 'ControlPhone.exe'));

// 2) Bàn phím Android "chỉ nhập từ PC" + helper Recovery (TWRP)
fs.copyFileSync(
  path.join(ROOT, 'native', 'keyboard', 'ControlPhoneKeyboard.apk'),
  path.join(STAGE, 'ControlPhoneKeyboard.apk')
);
for (const f of ['cprec-arm64', 'cprec-arm']) {
  fs.copyFileSync(path.join(ROOT, 'native', 'recovery', f), path.join(STAGE, 'recovery', f));
}

// 3) Bản dịch đa ngôn ngữ
const langDir = path.join(ROOT, 'public', 'js', 'lang');
for (const f of fs.readdirSync(langDir)) {
  if (f.endsWith('.js')) fs.copyFileSync(path.join(langDir, f), path.join(STAGE, 'lang', f));
}

// 4) ADB (1 bản duy nhất trong adb/)
for (const f of ['adb.exe', 'AdbWinApi.dll', 'AdbWinUsbApi.dll']) {
  fs.copyFileSync(path.join(VENDOR, f), path.join(STAGE, 'adb', f));
}

// 5) scrcpy + FFmpeg (1 bản duy nhất trong scrcpy/, không nhân đôi ra thư mục gốc)
for (const f of fs.readdirSync(VENDOR)) {
  if (/^(scrcpy\.exe|scrcpy-server|SDL3\.dll|libusb-1\.0\.dll|avcodec-.*\.dll|avutil-.*\.dll|avformat-.*\.dll|swresample-.*\.dll|scrcpy\.png|disconnected\.png|LICENSE\.txt)$/i.test(f)) {
    fs.copyFileSync(path.join(VENDOR, f), path.join(STAGE, 'scrcpy', f));
  }
}

// 6) Tài liệu & giấy phép
for (const f of ['README.md', 'README.vi.md', 'LICENSE', 'NOTICE.md']) {
  fs.copyFileSync(path.join(ROOT, f), path.join(STAGE, f));
}

const zip = path.join(DIST, `${name}.zip`);
fs.rmSync(zip, { force: true });
try {
  execFileSync('tar', ['-a', '-c', '-f', zip, '-C', DIST, name], { stdio: 'inherit' });
} catch {
  fs.rmSync(zip, { force: true });
  execFileSync(
    'powershell',
    ['-NoProfile', '-Command', `Compress-Archive -Path '${STAGE}' -DestinationPath '${zip}' -CompressionLevel Optimal`],
    { stdio: 'inherit' }
  );
}

const exeMb = (fs.statSync(exeSrc).size / 1048576).toFixed(2);
const zipMb = (fs.statSync(zip).size / 1048576).toFixed(2);
console.log(`Đã đóng gói ${zip} (${zipMb} MB · ControlPhone.exe ${exeMb} MB)`);
