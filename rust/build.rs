use std::path::PathBuf;

fn render_icon_bgra(size: u32) -> Vec<u8> {
    // DIB inside .ico is stored bottom-up in BGRA order
    let mut bgra = vec![0u8; (size * size * 4) as usize];
    let s = size as f32;
    let r = s * 0.22;
    for y_dib in 0..size {
        let y = (size - 1 - y_dib) as f32 + 0.5;
        for x_px in 0..size {
            let x = x_px as f32 + 0.5;
            // Signed distance to rounded square [margin..s-margin]
            let m = s * 0.04;
            let half = (s * 0.5) - m - r;
            let dx = (x - s * 0.5).abs() - half;
            let dy = (y - s * 0.5).abs() - half;
            let dist = (dx.max(0.0).powi(2) + dy.max(0.0).powi(2)).sqrt() + dx.min(dy).min(0.0) - r;
            let cov = (0.5 - dist).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }

            // Blue gradient background (#3B68F5 -> #5785FF)
            let t = (y / s).clamp(0.0, 1.0);
            let mut cr = (0x57 as f32 * (1.0 - t) + 0x36 as f32 * t) as u8;
            let mut cg = (0x86 as f32 * (1.0 - t) + 0x62 as f32 * t) as u8;
            let mut cb = (0xFF as f32 * (1.0 - t) + 0xEE as f32 * t) as u8;

            // White rounded phone outline + home pill
            let nx = x / s;
            let ny = y / s;
            let in_outer = (0.28..=0.72).contains(&nx) && (0.16..=0.84).contains(&ny);
            let in_inner = (0.335..=0.665).contains(&nx) && (0.23..=0.74).contains(&ny);
            let in_home = (0.44..=0.56).contains(&nx) && (0.775..=0.805).contains(&ny);
            let in_spkr = (0.45..=0.55).contains(&nx) && (0.188..=0.208).contains(&ny);
            if (in_outer && !in_inner) || in_home {
                if !in_spkr {
                    cr = 255;
                    cg = 255;
                    cb = 255;
                }
            }

            let idx = ((y_dib * size + x_px) * 4) as usize;
            let a = (cov * 255.0).round() as u8;
            bgra[idx] = cb;
            bgra[idx + 1] = cg;
            bgra[idx + 2] = cr;
            bgra[idx + 3] = a;
        }
    }
    bgra
}

fn build_ico_bytes() -> Vec<u8> {
    let sizes = [32u32, 64u32];
    let mut images = Vec::new();
    for &sz in &sizes {
        let bgra = render_icon_bgra(sz);
        let mask_row = ((sz + 31) / 32) * 4;
        let and_mask = vec![0u8; (mask_row * sz) as usize];
        let mut dib = Vec::with_capacity(40 + bgra.len() + and_mask.len());
        dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
        dib.extend_from_slice(&(sz as i32).to_le_bytes()); // biWidth
        dib.extend_from_slice(&((sz * 2) as i32).to_le_bytes()); // biHeight (XOR + AND)
        dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
        dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
        dib.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
        dib.extend_from_slice(&(bgra.len() as u32).to_le_bytes());
        dib.extend_from_slice(&0i32.to_le_bytes());
        dib.extend_from_slice(&0i32.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&0u32.to_le_bytes());
        dib.extend_from_slice(&bgra);
        dib.extend_from_slice(&and_mask);
        images.push((sz, dib));
    }

    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = ICO
    ico.extend_from_slice(&(images.len() as u16).to_le_bytes());

    let mut offset = (6 + images.len() * 16) as u32;
    for (sz, dib) in &images {
        ico.push(*sz as u8);
        ico.push(*sz as u8);
        ico.push(0); // palette
        ico.push(0); // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
        ico.extend_from_slice(&(dib.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += dib.len() as u32;
    }
    for (_, dib) in &images {
        ico.extend_from_slice(dib);
    }
    ico
}

fn main() {
    #[cfg(windows)]
    {
        let out_dir = PathBuf::from(std::env::var("OUT_DIR").unwrap_or_else(|_| ".".to_string()));
        let ico_path = out_dir.join("controlphone.ico");
        let _ = std::fs::write(&ico_path, build_ico_bytes());

        let mut res = winresource::WindowsResource::new();
        if ico_path.exists() {
            res.set_icon(&ico_path.to_string_lossy());
        }
        res.set("ProductName", "ControlPhone");
        res.set("FileDescription", "ControlPhone 3 — Multi-phone Android Control Center (Rust / Direct3D 12)");
        res.set("LegalCopyright", "MIT © Thảo Gia");
        res.set("FileVersion", "3.0.4.0");
        res.set("ProductVersion", "3.0.4");
        // PerMonitorV2 High-DPI manifest so text & phone screens stay razor-sharp on 125%/150%/200% Windows scaling
        res.set_manifest(
            r#"
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0" xmlns:asmv3="urn:schemas-microsoft-com:asm.v3">
  <asmv3:application>
    <asmv3:windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
    </asmv3:windowsSettings>
  </asmv3:application>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security>
      <requestedPrivileges>
        <requestedExecutionLevel level="asInvoker" uiAccess="false" />
      </requestedPrivileges>
    </security>
  </trustInfo>
</assembly>
"#,
        );
        let _ = res.compile();
    }
}
