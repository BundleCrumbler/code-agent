use serde_json::Value;
use std::collections::HashMap;
use std::f32::consts::PI;

pub fn validate_svg(svg: &str) -> Result<String, String> {
    let trimmed = svg.trim();
    if !trimmed.starts_with("<svg") || !trimmed.contains("</svg>") {
        return Err("SVG markup must start with <svg and close with </svg>.".to_string());
    }
    Ok(trimmed.to_string())
}

pub fn decode_base64(input: &str) -> Result<Vec<u8>, String> {
    let stripped = match input.find(";base64,") {
        Some(idx) => &input[idx + 8..],
        None => input,
    };

    fn val(b: u8) -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }

    let mut out = Vec::with_capacity(stripped.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits: u32 = 0;
    for &b in stripped.as_bytes() {
        if b.is_ascii_whitespace() || b == b'=' {
            continue;
        }
        let v = val(b).ok_or_else(|| format!("Invalid base64 character: {}", b as char))?;
        buf = (buf << 6) | (v as u32);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push(((buf >> bits) & 0xff) as u8);
        }
    }
    Ok(out)
}

fn parse_hex_color(hex: &str) -> Result<[u8; 4], String> {
    let s = hex.trim().trim_start_matches('#');
    if s.eq_ignore_ascii_case("transparent") {
        return Ok([0, 0, 0, 0]);
    }
    match s.len() {
        3 => {
            let r = u8::from_str_radix(&s[0..1], 16).map_err(|_| format!("Bad color: {hex}"))? * 17;
            let g = u8::from_str_radix(&s[1..2], 16).map_err(|_| format!("Bad color: {hex}"))? * 17;
            let b = u8::from_str_radix(&s[2..3], 16).map_err(|_| format!("Bad color: {hex}"))? * 17;
            Ok([r, g, b, 255])
        }
        6 => {
            let r = u8::from_str_radix(&s[0..2], 16).map_err(|_| format!("Bad color: {hex}"))?;
            let g = u8::from_str_radix(&s[2..4], 16).map_err(|_| format!("Bad color: {hex}"))?;
            let b = u8::from_str_radix(&s[4..6], 16).map_err(|_| format!("Bad color: {hex}"))?;
            Ok([r, g, b, 255])
        }
        8 => {
            let r = u8::from_str_radix(&s[0..2], 16).map_err(|_| format!("Bad color: {hex}"))?;
            let g = u8::from_str_radix(&s[2..4], 16).map_err(|_| format!("Bad color: {hex}"))?;
            let b = u8::from_str_radix(&s[4..6], 16).map_err(|_| format!("Bad color: {hex}"))?;
            let a = u8::from_str_radix(&s[6..8], 16).map_err(|_| format!("Bad color: {hex}"))?;
            Ok([r, g, b, a])
        }
        _ => Err(format!("Unsupported color format: {hex}")),
    }
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc: u32 = 0xffff_ffff;
    for &b in data {
        crc ^= b as u32;
        for _ in 0..8 {
            if crc & 1 != 0 {
                crc = (crc >> 1) ^ 0xedb8_8320;
            } else {
                crc >>= 1;
            }
        }
    }
    !crc
}

fn adler32(data: &[u8]) -> u32 {
    let mut a: u32 = 1;
    let mut b: u32 = 0;
    for &byte in data {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

fn write_png_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(chunk_type);
    crc_input.extend_from_slice(data);
    out.extend_from_slice(&crc32(&crc_input).to_be_bytes());
}

/// Self-contained zero-dependency PNG encoder (RGBA8 using zlib stored DEFLATE blocks).
pub fn encode_png_rgba(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, String> {
    let expected = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| "PNG dimensions overflow.".to_string())?;
    if rgba.len() != expected {
        return Err(format!("Expected {expected} RGBA bytes, got {}.", rgba.len()));
    }

    let stride = (width as usize) * 4;
    let mut raw = Vec::with_capacity((stride + 1) * (height as usize));
    for y in 0..(height as usize) {
        raw.push(0); // filter type 0 (None)
        raw.extend_from_slice(&rgba[y * stride..(y + 1) * stride]);
    }

    // Wrap raw scanlines in a valid zlib stream using uncompressed DEFLATE blocks (<= 65535 bytes each).
    let mut zlib = Vec::with_capacity(raw.len() + (raw.len() / 65535 + 1) * 5 + 6);
    zlib.push(0x78); // CMF
    zlib.push(0x01); // FLG (no dict, fastest)
    let mut offset = 0usize;
    let max_block = 65535usize;
    loop {
        let end = (offset + max_block).min(raw.len());
        let is_final = end == raw.len();
        let len = (end - offset) as u16;
        zlib.push(if is_final { 0x01 } else { 0x00 });
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..end]);
        offset = end;
        if is_final {
            break;
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = Vec::with_capacity(zlib.len() + 64);
    png.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]); // PNG signature

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8); // bit depth
    ihdr.push(6); // color type RGBA
    ihdr.push(0); // compression
    ihdr.push(0); // filter
    ihdr.push(0); // interlace
    write_png_chunk(&mut png, b"IHDR", &ihdr);
    write_png_chunk(&mut png, b"IDAT", &zlib);
    write_png_chunk(&mut png, b"IEND", &[]);
    Ok(png)
}

pub fn render_pixel_art_png(
    palette: &HashMap<String, String>,
    rows: &[String],
    scale: u32,
) -> Result<(Vec<u8>, u32, u32), String> {
    if rows.is_empty() {
        return Err("rows must be a non-empty array of equal-length strings.".to_string());
    }
    let src_h = rows.len();
    let src_w = rows[0].chars().count();
    if src_w == 0 {
        return Err("rows[0] cannot be empty.".to_string());
    }
    for (y, r) in rows.iter().enumerate() {
        if r.chars().count() != src_w {
            return Err(format!("Row {y} has length {}, expected {src_w}.", r.chars().count()));
        }
    }
    let s = scale.clamp(1, 32) as usize;
    let out_w = (src_w * s) as u32;
    let out_h = (src_h * s) as u32;
    let mut rgba = vec![0u8; (out_w as usize) * (out_h as usize) * 4];

    for (y, row) in rows.iter().enumerate() {
        for (x, ch) in row.chars().enumerate() {
            if ch == '.' || ch == ' ' {
                continue;
            }
            let key = ch.to_string();
            let Some(hex) = palette.get(&key) else {
                continue;
            };
            let color = parse_hex_color(hex)?;
            for dy in 0..s {
                for dx in 0..s {
                    let px = x * s + dx;
                    let py = y * s + dy;
                    let idx = (py * (out_w as usize) + px) * 4;
                    rgba[idx..idx + 4].copy_from_slice(&color);
                }
            }
        }
    }

    let png = encode_png_rgba(out_w, out_h, &rgba)?;
    Ok((png, out_w, out_h))
}

fn read_vec3(v: Option<&Value>, default: [f32; 3]) -> [f32; 3] {
    let Some(arr) = v.and_then(|x| x.as_array()) else {
        return default;
    };
    [
        arr.first().and_then(|n| n.as_f64()).map(|n| n as f32).unwrap_or(default[0]),
        arr.get(1).and_then(|n| n.as_f64()).map(|n| n as f32).unwrap_or(default[1]),
        arr.get(2).and_then(|n| n.as_f64()).map(|n| n as f32).unwrap_or(default[2]),
    ]
}

pub fn build_procedural_obj(primitives: &[Value]) -> String {
    let mut out = vec!["# Generated by Code Helper (Wavefront OBJ)".to_string()];
    let mut v_off = 1usize;
    let mut n_off = 1usize;

    for (idx, p) in primitives.iter().enumerate() {
        let ptype = p
            .get("type")
            .or_else(|| p.get("shape"))
            .and_then(|v| v.as_str())
            .unwrap_or("box")
            .to_lowercase();
        let name = p
            .get("name")
            .and_then(|v| v.as_str())
            .map(|s| s.replace(' ', "_"))
            .unwrap_or_else(|| format!("{ptype}_{}", idx + 1));
        let [px, py, pz] = read_vec3(p.get("position"), [0.0, 0.0, 0.0]);
        let [sx, sy, sz] = read_vec3(p.get("scale"), [1.0, 1.0, 1.0]);
        let (hx, hy, hz) = (sx / 2.0, sy / 2.0, sz / 2.0);

        out.push(format!("o {name}"));

        match ptype.as_str() {
            "plane" => {
                out.push(format!("v {:.4} {:.4} {:.4}", px - hx, py, pz + hz));
                out.push(format!("v {:.4} {:.4} {:.4}", px + hx, py, pz + hz));
                out.push(format!("v {:.4} {:.4} {:.4}", px + hx, py, pz - hz));
                out.push(format!("v {:.4} {:.4} {:.4}", px - hx, py, pz - hz));
                out.push("vn 0 1 0".to_string());
                out.push(format!(
                    "f {}//{} {}//{} {}//{} {}//{}",
                    v_off, n_off, v_off + 1, n_off, v_off + 2, n_off, v_off + 3, n_off
                ));
                v_off += 4;
                n_off += 1;
            }
            "cylinder" => {
                let segs = 16usize;
                let bot_start = v_off;
                for i in 0..segs {
                    let a = (i as f32 / segs as f32) * PI * 2.0;
                    let (cx, cz) = (a.cos(), a.sin());
                    out.push(format!("v {:.4} {:.4} {:.4}", px + cx * hx, py - hy, pz + cz * hz));
                    out.push(format!("v {:.4} {:.4} {:.4}", px + cx * hx, py + hy, pz + cz * hz));
                    let nx = cx / hx.max(1e-4);
                    let nz = cz / hz.max(1e-4);
                    let nl = (nx * nx + nz * nz).sqrt().max(1e-4);
                    out.push(format!("vn {:.4} 0 {:.4}", nx / nl, nz / nl));
                }
                let bot_c = bot_start + segs * 2;
                let top_c = bot_c + 1;
                out.push(format!("v {:.4} {:.4} {:.4}", px, py - hy, pz));
                out.push(format!("v {:.4} {:.4} {:.4}", px, py + hy, pz));
                let n_bot = n_off + segs;
                let n_top = n_bot + 1;
                out.push("vn 0 -1 0".to_string());
                out.push("vn 0 1 0".to_string());
                for i in 0..segs {
                    let j = (i + 1) % segs;
                    let b0 = bot_start + i * 2;
                    let t0 = b0 + 1;
                    let b1 = bot_start + j * 2;
                    let t1 = b1 + 1;
                    let ni = n_off + i;
                    let nj = n_off + j;
                    out.push(format!("f {b0}//{ni} {b1}//{nj} {t1}//{nj} {t0}//{ni}"));
                    out.push(format!("f {bot_c}//{n_bot} {b1}//{n_bot} {b0}//{n_bot}"));
                    out.push(format!("f {top_c}//{n_top} {t0}//{n_top} {t1}//{n_top}"));
                }
                v_off += segs * 2 + 2;
                n_off += segs + 2;
            }
            "cone" => {
                let segs = 16usize;
                let ring_start = v_off;
                for i in 0..segs {
                    let a = (i as f32 / segs as f32) * PI * 2.0;
                    let (cx, cz) = (a.cos(), a.sin());
                    out.push(format!("v {:.4} {:.4} {:.4}", px + cx * hx, py - hy, pz + cz * hz));
                    let ny = hx.max(hz) / sy.max(1e-4);
                    let len = (cx * cx + ny * ny + cz * cz).sqrt().max(1e-4);
                    out.push(format!("vn {:.4} {:.4} {:.4}", cx / len, ny / len, cz / len));
                }
                let apex = ring_start + segs;
                let base_c = apex + 1;
                out.push(format!("v {:.4} {:.4} {:.4}", px, py + hy, pz));
                out.push(format!("v {:.4} {:.4} {:.4}", px, py - hy, pz));
                let n_base = n_off + segs;
                out.push("vn 0 -1 0".to_string());
                for i in 0..segs {
                    let j = (i + 1) % segs;
                    let v0 = ring_start + i;
                    let v1 = ring_start + j;
                    let ni = n_off + i;
                    let nj = n_off + j;
                    out.push(format!("f {v0}//{ni} {v1}//{nj} {apex}//{ni}"));
                    out.push(format!("f {base_c}//{n_base} {v1}//{n_base} {v0}//{n_base}"));
                }
                v_off += segs + 2;
                n_off += segs + 1;
            }
            "sphere" => {
                let (stacks, slices) = (10usize, 16usize);
                let base = v_off;
                for st in 0..=stacks {
                    let phi = (st as f32 / stacks as f32) * PI;
                    let (y, r) = (phi.cos(), phi.sin());
                    for sl in 0..slices {
                        let theta = (sl as f32 / slices as f32) * PI * 2.0;
                        let x = r * theta.cos();
                        let z = r * theta.sin();
                        out.push(format!("v {:.4} {:.4} {:.4}", px + x * hx, py + y * hy, pz + z * hz));
                        out.push(format!("vn {:.4} {:.4} {:.4}", x, y, z));
                    }
                }
                for st in 0..stacks {
                    for sl in 0..slices {
                        let sl2 = (sl + 1) % slices;
                        let a = base + st * slices + sl;
                        let b = base + st * slices + sl2;
                        let c = base + (st + 1) * slices + sl2;
                        let d = base + (st + 1) * slices + sl;
                        out.push(format!(
                            "f {}//{} {}//{} {}//{} {}//{}",
                            a,
                            a - base + n_off,
                            d,
                            d - base + n_off,
                            c,
                            c - base + n_off,
                            b,
                            b - base + n_off
                        ));
                    }
                }
                let total = (stacks + 1) * slices;
                v_off += total;
                n_off += total;
            }
            _ => {
                let verts = [
                    [px - hx, py - hy, pz + hz], [px + hx, py - hy, pz + hz],
                    [px + hx, py + hy, pz + hz], [px - hx, py + hy, pz + hz],
                    [px - hx, py - hy, pz - hz], [px + hx, py - hy, pz - hz],
                    [px + hx, py + hy, pz - hz], [px - hx, py + hy, pz - hz],
                ];
                for v in verts {
                    out.push(format!("v {:.4} {:.4} {:.4}", v[0], v[1], v[2]));
                }
                let norms = [
                    [0, 0, 1], [0, 0, -1], [0, 1, 0], [0, -1, 0], [1, 0, 0], [-1, 0, 0],
                ];
                for n in norms {
                    out.push(format!("vn {} {} {}", n[0], n[1], n[2]));
                }
                let faces: [([usize; 4], usize); 6] = [
                    ([0, 1, 2, 3], 0), ([5, 4, 7, 6], 1), ([3, 2, 6, 7], 2),
                    ([4, 5, 1, 0], 3), ([1, 5, 6, 2], 4), ([4, 0, 3, 7], 5),
                ];
                for (idxs, ni) in faces {
                    let n = n_off + ni;
                    out.push(format!(
                        "f {}//{n} {}//{n} {}//{n} {}//{n}",
                        v_off + idxs[0], v_off + idxs[1], v_off + idxs[2], v_off + idxs[3]
                    ));
                }
                v_off += 8;
                n_off += 6;
            }
        }
    }

    let mut result = out.join("\n");
    result.push('\n');
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn svg_validation_works() {
        assert!(validate_svg("<svg viewBox='0 0 10 10'></svg>").is_ok());
        assert!(validate_svg("<div>nope</div>").is_err());
    }

    #[test]
    fn pixel_art_png_signature_valid() {
        let mut pal = HashMap::new();
        pal.insert("#".to_string(), "#c08a70".to_string());
        let rows = vec!["#.".to_string(), ".#".to_string()];
        let (png, w, h) = render_pixel_art_png(&pal, &rows, 4).unwrap();
        assert_eq!((w, h), (8, 8));
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
    }

    #[test]
    fn obj_builder_emits_v_vn_f() {
        let obj = build_procedural_obj(&[
            json!({ "type": "box", "name": "trunk", "position": [0, 0, 0], "scale": [1, 2, 1] }),
            json!({ "type": "cone", "name": "leaves", "position": [0, 2, 0], "scale": [3, 3, 3] }),
        ]);
        assert!(obj.contains("o trunk"));
        assert!(obj.contains("o leaves"));
        assert!(obj.contains("\nv "));
        assert!(obj.contains("\nvn "));
        assert!(obj.contains("\nf "));
    }

    #[test]
    fn base64_decoder_handles_data_url() {
        let bytes = decode_base64("data:text/plain;base64,aGVsbG8=").unwrap();
        assert_eq!(bytes, b"hello");
    }
}
