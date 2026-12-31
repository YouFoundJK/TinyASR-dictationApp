use std::env;
use std::fs;
use std::path::PathBuf;
use std::process::Command;

const ICON_SIZES: [u32; 5] = [16, 32, 48, 64, 128];

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    if env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("windows") {
        return;
    }

    let out_dir = PathBuf::from(env::var("OUT_DIR").expect("OUT_DIR not set"));
    let res_path = out_dir.join("tinyasr_icon.res");

    let mut icons: Vec<(u32, Vec<u8>)> = Vec::with_capacity(ICON_SIZES.len());
    for &sz in &ICON_SIZES {
        icons.push((sz, build_icon_dib(sz)));
    }

    let res_bytes = build_win32_res(&icons);
    fs::write(&res_path, res_bytes).expect("failed to write tinyasr_icon.res");

    if env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins={}", res_path.display());
    } else {
        let obj_path = out_dir.join("tinyasr_icon.o");
        let converted = ["windres", "llvm-windres"].iter().any(|tool| {
            Command::new(tool)
                .args([
                    "-J",
                    "res",
                    "-i",
                    &res_path.to_string_lossy(),
                    "-O",
                    "coff",
                    "-o",
                    &obj_path.to_string_lossy(),
                ])
                .status()
                .is_ok_and(|s| s.success())
        });
        if converted {
            println!("cargo:rustc-link-arg-bins={}", obj_path.display());
        } else {
            println!(
                "cargo:warning=Could not convert tinyasr_icon.res to COFF (windres/llvm-windres not found); exe will have no embedded icon."
            );
        }
    }
}

fn rounded_rect_sdf(px: f32, py: f32, cx: f32, cy: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = (px - cx).abs() - hx + r;
    let qy = (py - cy).abs() - hy + r;
    let out = (qx.max(0.0).powi(2) + qy.max(0.0).powi(2)).sqrt();
    let inside = qx.max(qy).min(0.0);
    out + inside - r
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn blend_rgba(dst: &mut [f32; 4], r: f32, g: f32, b: f32, a: f32) {
    let a = a.clamp(0.0, 1.0);
    if a <= 0.0 {
        return;
    }
    let out_a = a + dst[3] * (1.0 - a);
    if out_a <= 0.0 {
        return;
    }
    dst[0] = (r * a + dst[0] * dst[3] * (1.0 - a)) / out_a;
    dst[1] = (g * a + dst[1] * dst[3] * (1.0 - a)) / out_a;
    dst[2] = (b * a + dst[2] * dst[3] * (1.0 - a)) / out_a;
    dst[3] = out_a;
}

/// Renders a crisp anti-aliased microphone badge in normalized 32x32 SDF space
/// and encodes it as a standard 32-bit bottom-up BGRA DIB + 1bpp AND mask.
fn build_icon_dib(size: u32) -> Vec<u8> {
    let s = size as f32;
    let scale = 32.0 / s; // map pixel coordinates into the 32x32 design grid
    let aa = (0.55 * scale).max(0.22); // crisp anti-aliasing across 16..128 px
    let center = 15.5f32;

    let mut xor_pixels = vec![0u8; (size * size * 4) as usize];
    let and_stride = ((size + 31) / 32) * 4;
    let mut and_mask = vec![0u8; (and_stride * size) as usize];

    for y in 0..size {
        // DIB pixel rows are stored bottom-up.
        let dst_row = (size - 1 - y) as usize;
        let fy = (y as f32 + 0.5) * scale - 0.5;
        let grad_t = (y as f32 / (s - 1.0).max(1.0)).clamp(0.0, 1.0);

        for x in 0..size {
            let fx = (x as f32 + 0.5) * scale - 0.5;
            let mut px = [0.0f32; 4]; // RGBA 0..255, A 0..1

            // Rounded-square dark navy -> slate badge background
            let d_bg = rounded_rect_sdf(fx, fy, center, center, 14.5, 14.5, 7.0);
            let a_bg = (0.5 - d_bg / aa).clamp(0.0, 1.0);
            if a_bg > 0.0 {
                let bg_r = lerp(0x1B as f32, 0x0F as f32, grad_t);
                let bg_g = lerp(0x27 as f32, 0x17 as f32, grad_t);
                let bg_b = lerp(0x40 as f32, 0x2A as f32, grad_t);
                blend_rgba(&mut px, bg_r, bg_g, bg_b, a_bg);

                // Subtle crisp inner highlight rim
                let rim_w = 0.65 * scale.max(0.5);
                let rim = (1.0 - (d_bg + rim_w).abs() / rim_w).clamp(0.0, 1.0) * 0.24;
                blend_rgba(&mut px, 0xFF as f32, 0xFF as f32, 0xFF as f32, rim * a_bg);

                // Pure white microphone capsule
                let d_cap = rounded_rect_sdf(fx, fy, center, 12.1, 3.6, 6.2, 3.6);
                let a_cap = (0.5 - d_cap / aa).clamp(0.0, 1.0);
                blend_rgba(&mut px, 0xF8 as f32, 0xFA as f32, 0xFC as f32, a_cap);

                // Teal -> sky-blue accent for cradle arc, stem, and base
                let ac_t = ((fx - 8.0) / 16.0).clamp(0.0, 1.0);
                let ac_r = lerp(0x2D as f32, 0x38 as f32, ac_t);
                let ac_g = lerp(0xD4 as f32, 0xBD as f32, ac_t);
                let ac_b = lerp(0xBF as f32, 0xF8 as f32, ac_t);

                // Cradle arc beneath capsule
                if fy >= 12.8 {
                    let dx = fx - center;
                    let dy = fy - 14.2;
                    let r_arc = (dx * dx + dy * dy).sqrt();
                    let d_arc = (r_arc - 6.6).abs() - 1.1;
                    let a_arc = (0.5 - d_arc / aa).clamp(0.0, 1.0);
                    blend_rgba(&mut px, ac_r, ac_g, ac_b, a_arc);
                }

                // Vertical stem
                let d_stem = rounded_rect_sdf(fx, fy, center, 22.8, 1.1, 2.6, 0.55);
                let a_stem = (0.5 - d_stem / aa).clamp(0.0, 1.0);
                blend_rgba(&mut px, ac_r, ac_g, ac_b, a_stem);

                // Rounded horizontal base
                let d_base = rounded_rect_sdf(fx, fy, center, 25.0, 4.6, 1.1, 1.05);
                let a_base = (0.5 - d_base / aa).clamp(0.0, 1.0);
                blend_rgba(&mut px, ac_r, ac_g, ac_b, a_base);
            }

            let off = (dst_row * size as usize + x as usize) * 4;
            xor_pixels[off] = px[2].clamp(0.0, 255.0) as u8; // B
            xor_pixels[off + 1] = px[1].clamp(0.0, 255.0) as u8; // G
            xor_pixels[off + 2] = px[0].clamp(0.0, 255.0) as u8; // R
            let alpha = (px[3] * 255.0).clamp(0.0, 255.0) as u8;
            xor_pixels[off + 3] = alpha; // A

            if alpha < 8 {
                let byte_idx = dst_row * and_stride as usize + (x as usize / 8);
                and_mask[byte_idx] |= 0x80 >> (x % 8);
            }
        }
    }

    // Standard BITMAPINFOHEADER (40 bytes) with doubled height for XOR + AND masks.
    let mut dib = Vec::with_capacity(40 + xor_pixels.len() + and_mask.len());
    dib.extend_from_slice(&40u32.to_le_bytes()); // biSize
    dib.extend_from_slice(&(size as i32).to_le_bytes()); // biWidth
    dib.extend_from_slice(&((size * 2) as i32).to_le_bytes()); // biHeight
    dib.extend_from_slice(&1u16.to_le_bytes()); // biPlanes
    dib.extend_from_slice(&32u16.to_le_bytes()); // biBitCount
    dib.extend_from_slice(&0u32.to_le_bytes()); // biCompression (BI_RGB)
    dib.extend_from_slice(&((xor_pixels.len() + and_mask.len()) as u32).to_le_bytes()); // biSizeImage
    dib.extend_from_slice(&0i32.to_le_bytes()); // biXPelsPerMeter
    dib.extend_from_slice(&0i32.to_le_bytes()); // biYPelsPerMeter
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrUsed
    dib.extend_from_slice(&0u32.to_le_bytes()); // biClrImportant
    dib.extend_from_slice(&xor_pixels);
    dib.extend_from_slice(&and_mask);
    dib
}

fn push_res_entry(out: &mut Vec<u8>, type_id: u16, name_id: u16, data: &[u8]) {
    let header_size = 32u32; // 8 + 4 + 4 + 4 + 2 + 2 + 4 + 4
    out.extend_from_slice(&(data.len() as u32).to_le_bytes()); // DataSize
    out.extend_from_slice(&header_size.to_le_bytes()); // HeaderSize
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // TYPE numeric marker
    out.extend_from_slice(&type_id.to_le_bytes());
    out.extend_from_slice(&0xFFFFu16.to_le_bytes()); // NAME numeric marker
    out.extend_from_slice(&name_id.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes()); // DataVersion
    out.extend_from_slice(&0x1010u16.to_le_bytes()); // MemoryFlags (MOVEABLE | DISCARDABLE)
    out.extend_from_slice(&0x0409u16.to_le_bytes()); // LanguageId (en-US)
    out.extend_from_slice(&0u32.to_le_bytes()); // Version
    out.extend_from_slice(&0u32.to_le_bytes()); // Characteristics
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
}

fn build_win32_res(icons: &[(u32, Vec<u8>)]) -> Vec<u8> {
    let mut res = Vec::new();
    // Empty 32-byte resource header required by Windows .res format.
    res.extend_from_slice(&0u32.to_le_bytes()); // DataSize
    res.extend_from_slice(&32u32.to_le_bytes()); // HeaderSize
    res.extend_from_slice(&0xFFFFu16.to_le_bytes());
    res.extend_from_slice(&0u16.to_le_bytes());
    res.extend_from_slice(&0xFFFFu16.to_le_bytes());
    res.extend_from_slice(&0u16.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes());
    res.extend_from_slice(&0u16.to_le_bytes());
    res.extend_from_slice(&0u16.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes());
    res.extend_from_slice(&0u32.to_le_bytes());

    // RT_ICON (3) entries
    for (idx, (_, dib)) in icons.iter().enumerate() {
        push_res_entry(&mut res, 3, (idx + 1) as u16, dib);
    }

    // RT_GROUP_ICON (14) entry
    let mut grp = Vec::with_capacity(6 + icons.len() * 14);
    grp.extend_from_slice(&0u16.to_le_bytes()); // idReserved
    grp.extend_from_slice(&1u16.to_le_bytes()); // idType (1 = icon)
    grp.extend_from_slice(&(icons.len() as u16).to_le_bytes()); // idCount
    for (idx, (sz, dib)) in icons.iter().enumerate() {
        let dim = if *sz >= 256 { 0u8 } else { *sz as u8 };
        grp.push(dim); // bWidth
        grp.push(dim); // bHeight
        grp.push(0u8); // bColorCount
        grp.push(0u8); // bReserved
        grp.extend_from_slice(&1u16.to_le_bytes()); // wPlanes
        grp.extend_from_slice(&32u16.to_le_bytes()); // wBitCount
        grp.extend_from_slice(&(dib.len() as u32).to_le_bytes()); // dwBytesInRes
        grp.extend_from_slice(&((idx + 1) as u16).to_le_bytes()); // nID
    }
    push_res_entry(&mut res, 14, 1, &grp);

    res
}
