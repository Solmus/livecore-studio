// Livecore Studio V1.2 — compositor nativo da cena (tiny-skia + fontdue).
//
// Recebe a cena serializada pela UI (mesmas coordenadas do palco do V1.1, com escala S=2)
// e desenha o quadro RGBA na resolução real da cena. Fontes de captura vêm dos slots
// "latest frame wins" (crate::capture); imagens vêm de data URLs/arquivos em cache.
// O WebView não participa da composição: nada de Canvas/captureStream no caminho de saída.

use crate::capture::Frame;
use base64::Engine as _;
use fontdue::{Font, FontSettings};
use parking_lot::Mutex;
use serde_json::Value;
use std::collections::HashMap;
use std::fs;
use std::sync::Arc;
use tiny_skia::{
    Color, FillRule, GradientStop, IntSize, LinearGradient, Mask, Paint, PathBuilder, Pixmap, PixmapMut,
    PixmapPaint, PixmapRef, Point, Rect, SpreadMode, Stroke, Transform,
};

const S: f32 = 2.0;

/* ========================================================================== */
/* Cores                                                                      */
/* ========================================================================== */

pub fn parse_color(s: &str) -> Option<[u8; 4]> {
    let t = s.trim();
    if let Some(h) = t.strip_prefix('#') {
        let hex: Vec<u8> = h.bytes().collect();
        let hv = |b: u8| -> Option<u8> {
            match b {
                b'0'..=b'9' => Some(b - b'0'),
                b'a'..=b'f' => Some(b - b'a' + 10),
                b'A'..=b'F' => Some(b - b'A' + 10),
                _ => None,
            }
        };
        return match hex.len() {
            3 | 4 => {
                let mut out = [255u8; 4];
                for (i, b) in hex.iter().take(3).enumerate() {
                    let v = hv(*b)?;
                    out[i] = v * 17;
                }
                if hex.len() == 4 {
                    out[3] = hv(hex[3])? * 17;
                }
                Some(out)
            }
            6 | 8 => {
                let mut out = [255u8; 4];
                for i in 0..hex.len() / 2 {
                    out[i] = hv(hex[i * 2])? * 16 + hv(hex[i * 2 + 1])?;
                }
                Some(out)
            }
            _ => None,
        };
    }
    let lower = t.to_ascii_lowercase();
    if lower.starts_with("rgb") {
        let open = lower.find('(')?;
        let close = lower.rfind(')')?;
        let inner = &lower[open + 1..close];
        let parts: Vec<&str> = inner.split(|c| c == ',' || c == '/' || c == ' ').filter(|p| !p.trim().is_empty()).collect();
        if parts.len() >= 3 {
            let ch = |p: &str| -> u8 {
                let p = p.trim();
                if let Some(pc) = p.strip_suffix('%') {
                    (pc.parse::<f32>().unwrap_or(0.0) * 2.55).clamp(0.0, 255.0) as u8
                } else {
                    p.parse::<f32>().unwrap_or(0.0).clamp(0.0, 255.0) as u8
                }
            };
            let r = ch(parts[0]);
            let g = ch(parts[1]);
            let b = ch(parts[2]);
            let a = if parts.len() >= 4 {
                let p = parts[3].trim();
                if let Some(pc) = p.strip_suffix('%') {
                    (pc.parse::<f32>().unwrap_or(100.0) * 2.55).clamp(0.0, 255.0) as u8
                } else {
                    (p.parse::<f32>().unwrap_or(1.0) * 255.0).clamp(0.0, 255.0) as u8
                }
            } else {
                255
            };
            return Some([r, g, b, a]);
        }
    }
    match lower.as_str() {
        "black" => Some([0, 0, 0, 255]),
        "white" => Some([255, 255, 255, 255]),
        "red" => Some([255, 0, 0, 255]),
        "green" => Some([0, 128, 0, 255]),
        "blue" => Some([0, 0, 255, 255]),
        "transparent" => Some([0, 0, 0, 0]),
        _ => None,
    }
}

fn color(c: [u8; 4]) -> Color {
    Color::from_rgba8(c[0], c[1], c[2], c[3])
}

/// Extrai as cores (hex/rgb/rgba) de um gradiente CSS simples, como o `parseGradient` do V1.1.
pub fn parse_gradient(s: &str) -> ([u8; 4], [u8; 4]) {
    let bytes = s.as_bytes();
    let mut cols: Vec<[u8; 4]> = Vec::new();
    let mut i = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'#' {
            let mut j = i + 1;
            while j < bytes.len() && bytes[j].is_ascii_hexdigit() {
                j += 1;
            }
            if let Some(c) = parse_color(&s[i..j]) {
                cols.push(c);
            }
            i = j;
        } else if i + 3 <= bytes.len() && s[i..].to_ascii_lowercase().starts_with("rgb") {
            if let Some(open) = s[i..].find('(') {
                if let Some(close) = s[i + open..].find(')') {
                    let end = i + open + close + 1;
                    if let Some(c) = parse_color(&s[i..end]) {
                        cols.push(c);
                    }
                    i = end;
                    continue;
                }
            }
            i += 3;
        } else {
            i += 1;
        }
    }
    match cols.len() {
        0 => ([0x16, 0x19, 0x22, 255], [0x26, 0x2c, 0x3a, 255]),
        1 => (cols[0], cols[0]),
        _ => (cols[0], cols[cols.len() - 1]),
    }
}

fn is_solid_hex(s: &str) -> bool {
    let t = s.trim();
    if let Some(h) = t.strip_prefix('#') {
        (h.len() == 3 || h.len() == 4 || h.len() == 6 || h.len() == 8) && h.bytes().all(|b| b.is_ascii_hexdigit())
    } else {
        false
    }
}

/* ========================================================================== */
/* Fonte e texto                                                              */
/* ========================================================================== */

pub struct FontStore {
    font: Option<Font>,
    name: String,
    variants: HashMap<String, Option<Font>>,
}

impl FontStore {
    pub fn new() -> Self {
        let candidates = [
            "/usr/share/fonts/truetype/dejavu/DejaVuSans-Bold.ttf",
            "/usr/share/fonts/truetype/ubuntu/Ubuntu-B.ttf",
            "/usr/share/fonts/truetype/liberation/LiberationSans-Bold.ttf",
            "/usr/share/fonts/truetype/freefont/FreeSansBold.ttf",
            "/usr/share/fonts/truetype/noto/NotoSans-Bold.ttf",
        ];
        for path in candidates {
            if let Ok(data) = fs::read(path) {
                if let Ok(f) = Font::from_bytes(data, FontSettings::default()) {
                    return FontStore { font: Some(f), name: path.to_string(), variants: HashMap::new() };
                }
            }
        }
        // Última tentativa: procura qualquer .ttf em /usr/share/fonts (limite de 400 arquivos).
        if let Some(p) = find_any_ttf() {
            if let Ok(data) = fs::read(&p) {
                if let Ok(f) = Font::from_bytes(data, FontSettings::default()) {
                    return FontStore { font: Some(f), name: p, variants: HashMap::new() };
                }
            }
        }
        FontStore { font: None, name: String::new(), variants: HashMap::new() }
    }

    pub fn label(&self) -> &str {
        &self.name
    }

    /// Devolve a fonte para a família/estilo pedidos (com fallback para a fonte padrão).
    pub fn font_for(&mut self, family: &str, bold: bool, italic: bool) -> Option<&Font> {
        let key = format!("{}|{}|{}", family.to_ascii_lowercase(), bold, italic);
        if !self.variants.contains_key(&key) {
            let loaded = resolve_font_path(family, bold, italic)
                .and_then(|p| fs::read(&p).ok())
                .and_then(|data| Font::from_bytes(data, FontSettings::default()).ok());
            self.variants.insert(key.clone(), loaded);
        }
        if self.variants.get(&key).map(|v| v.is_some()).unwrap_or(false) {
            return self.variants.get(&key).and_then(|v| v.as_ref());
        }
        self.font.as_ref()
    }
}

fn resolve_font_path(family: &str, bold: bool, italic: bool) -> Option<String> {
    let fam = family.to_ascii_lowercase();
    let (dir, base): (&str, &str) = if fam.contains("mono") || fam.contains("courier") || fam.contains("code") {
        ("/usr/share/fonts/truetype/dejavu/", "DejaVuSansMono")
    } else if fam.contains("serif") && !fam.contains("sans") {
        ("/usr/share/fonts/truetype/dejavu/", "DejaVuSerif")
    } else if fam.contains("liberation") || fam.contains("arial") {
        ("/usr/share/fonts/truetype/liberation/", "LiberationSans")
    } else if fam.contains("noto") {
        ("/usr/share/fonts/truetype/noto/", "NotoSans")
    } else if fam.contains("free") {
        ("/usr/share/fonts/truetype/freefont/", "FreeSans")
    } else {
        ("/usr/share/fonts/truetype/dejavu/", "DejaVuSans")
    };
    let suffix = if base.starts_with("Liberation") || base.starts_with("NotoSans") {
        match (bold, italic) {
            (true, true) => "-BoldItalic",
            (true, false) => "-Bold",
            (false, true) => "-Italic",
            (false, false) => "-Regular",
        }
    } else {
        match (bold, italic) {
            (true, true) => "-BoldOblique",
            (true, false) => "-Bold",
            (false, true) => "-Oblique",
            (false, false) => "",
        }
    };
    // DejaVuSerif usa "-Italic" (não "-Oblique").
    let suffix = if base == "DejaVuSerif" && italic {
        match (bold, italic) {
            (true, true) => "-BoldItalic",
            (true, false) => "-Bold",
            (false, true) => "-Italic",
            (false, false) => "",
        }
    } else {
        suffix
    };
    let path = format!("{}{}{}.ttf", dir, base, suffix);
    if std::path::Path::new(&path).exists() {
        Some(path)
    } else {
        // Regular como último recurso dentro da mesma família.
        let fallback = format!("{}{}.ttf", dir, base);
        if std::path::Path::new(&fallback).exists() { Some(fallback) } else { None }
    }
}

fn find_any_ttf() -> Option<String> {
    let mut stack = vec![std::path::PathBuf::from("/usr/share/fonts/truetype")];
    let mut seen = 0;
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            seen += 1;
            if seen > 2000 {
                return None;
            }
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else if let Some(ext) = p.extension() {
                if ext.eq_ignore_ascii_case("ttf") {
                    return Some(p.to_string_lossy().to_string());
                }
            }
        }
    }
    None
}

/// Mistura "source over" de um pixel RGBA straight (com alpha `a` 0..1) sobre buffer RGBA.
#[inline]
fn blend_px(buf: &mut [u8], idx: usize, r: u8, g: u8, b: u8, a: f32) {
    if a <= 0.0 {
        return;
    }
    let da = buf[idx + 3] as f32 / 255.0;
    let out_a = a + da * (1.0 - a);
    if out_a <= 0.0 {
        return;
    }
    let src = |s: u8| s as f32 * a;
    let dst = |d: u8| d as f32 * da * (1.0 - a);
    buf[idx] = ((src(r) + dst(buf[idx])) / out_a).clamp(0.0, 255.0) as u8;
    buf[idx + 1] = ((src(g) + dst(buf[idx + 1])) / out_a).clamp(0.0, 255.0) as u8;
    buf[idx + 2] = ((src(b) + dst(buf[idx + 2])) / out_a).clamp(0.0, 255.0) as u8;
    buf[idx + 3] = (out_a * 255.0).clamp(0.0, 255.0) as u8;
}

fn draw_text_raw (
    buf: &mut [u8],
    bw: u32,
    bh: u32,
    font: &Font,
    text: &str,
    px: f32,
    rgb: [u8; 3],
    alpha: f32,
    center_x: f32,
    center_y: f32,
    max_w: f32,
    shadow: bool,
) {
    if text.is_empty() || px < 4.0 {
        return;
    }
    let chars: Vec<char> = text.chars().filter(|c| *c != '\n' && *c != '\r').take(240).collect();
    if chars.is_empty() {
        return;
    }
    let mut scale = 1.0f32;
    let measure = |px: f32, scale: f32| -> f32 {
        chars.iter().map(|c| font.metrics(*c, px).advance_width * scale).sum()
    };
    let mut total = measure(px, 1.0);
    if max_w > 0.0 && total > max_w {
        scale = (max_w / total).max(0.1);
        total = measure(px, scale);
    }
    let eff_px = px * scale;
    let start_x = center_x - total / 2.0;
    let baseline = center_y + eff_px * 0.34;

    let passes: &[(i32, i32, [u8; 3], f32)] = if shadow {
        &[(0, (eff_px * 0.05).max(2.0) as i32, [0, 0, 0], alpha * 0.75), (0, 0, rgb, alpha)]
    } else {
        &[(0, 0, rgb, alpha)]
    };
    for (ox, oy, col, a_mul) in passes {
        let mut pen_x = start_x + *ox as f32;
        for ch in &chars {
            let (m, bm) = font.rasterize(*ch, eff_px);
            if m.width > 0 && m.height > 0 && bm.len() == m.width * m.height {
                let gx = pen_x + m.xmin as f32;
                let gy = baseline - (m.ymin + m.height as i32) as f32 + *oy as f32;
                let gx0 = gx.round() as i32;
                let gy0 = gy.round() as i32;
                for row in 0..m.height {
                    let py = gy0 + row as i32;
                    if py < 0 || py >= bh as i32 {
                        continue;
                    }
                    for col_i in 0..m.width {
                        let cov = bm[row * m.width + col_i];
                        if cov == 0 {
                            continue;
                        }
                        let pxx = gx0 + col_i as i32;
                        if pxx < 0 || pxx >= bw as i32 {
                            continue;
                        }
                        let a = a_mul * (cov as f32 / 255.0);
                        let idx = ((py as u32) * bw + pxx as u32) as usize * 4;
                        blend_px(buf, idx, col[0], col[1], col[2], a);
                    }
                }
            }
            pen_x += m.advance_width;
        }
    }
}


#[derive(Clone)]
struct StyledText {
    color: [u8; 3],
    alpha: f32,
    outline: Option<([u8; 3], f32)>,
    shadow: Option<([u8; 3], f32, f32, f32, f32)>, // cor, alpha, blur, dx, dy
    glow: Option<([u8; 3], f32)>,                  // cor, raio
    align: String,
    transform: String,
}

fn draw_text_line(
    buf: &mut [u8],
    bw: u32,
    bh: u32,
    font: &Font,
    line: &str,
    px: f32,
    start_x: f32,
    baseline: f32,
    rgb: [u8; 3],
    alpha: f32,
    ox: f32,
    oy: f32,
) {
    let mut pen_x = start_x + ox;
    let base_y = baseline + oy;
    for ch in line.chars() {
        let (m, bm) = font.rasterize(ch, px);
        if m.width > 0 && m.height > 0 && bm.len() == m.width * m.height {
            let gx = (pen_x + m.xmin as f32).round() as i32;
            let gy = (base_y - (m.ymin + m.height as i32) as f32).round() as i32;
            for row in 0..m.height {
                let py = gy + row as i32;
                if py < 0 || py >= bh as i32 { continue; }
                for col_i in 0..m.width {
                    let cov = bm[row * m.width + col_i];
                    if cov == 0 { continue; }
                    let pxx = gx + col_i as i32;
                    if pxx < 0 || pxx >= bw as i32 { continue; }
                    let a = alpha * (cov as f32 / 255.0);
                    let idx = ((py as u32) * bw + pxx as u32) as usize * 4;
                    blend_px(buf, idx, rgb[0], rgb[1], rgb[2], a);
                }
            }
        }
        pen_x += m.advance_width;
    }
}

fn draw_text_styled(
    buf: &mut [u8],
    bw: u32,
    bh: u32,
    font: &Font,
    text: &str,
    px: f32,
    style: &StyledText,
) {
    if text.is_empty() || px < 4.0 { return; }
    let transformed: String = match style.transform.as_str() {
        "uppercase" => text.to_uppercase(),
        "lowercase" => text.to_lowercase(),
        _ => text.to_string(),
    };
    let lines: Vec<String> = transformed
        .split('\n')
        .map(|l| l.trim_end_matches('\r').chars().take(240).collect::<String>())
        .collect();
    if lines.is_empty() { return; }
    let max_w = (bw as f32 - 24.0).max(10.0);
    let measure = |px: f32, lines: &[String]| -> Vec<f32> {
        lines.iter().map(|l| {
            l.chars().map(|c| {
                let (m, _) = font.rasterize(c, px);
                m.advance_width
            }).sum()
        }).collect()
    };
    let mut eff_px = px.max(4.0);
    let mut widths = measure(eff_px, &lines);
    let max_line = widths.iter().cloned().fold(0.0f32, f32::max);
    if max_line > max_w && max_line > 0.0 {
        let scale = (max_w / max_line).max(0.1);
        eff_px = (eff_px * scale).max(4.0);
        widths = measure(eff_px, &lines);
    }
    let line_h = eff_px * 1.18;
    let total_h = line_h * lines.len() as f32;
    let first_center_y = (bh as f32) / 2.0 - total_h / 2.0 + line_h / 2.0;
    let pad_x = 12.0f32;
    let start_for = |line_w: f32| -> f32 {
        match style.align.as_str() {
            "left" => pad_x,
            "right" => (bw as f32 - pad_x - line_w).max(pad_x),
            _ => (bw as f32 - line_w) / 2.0,
        }
    };

    // Passes: brilho (glow), sombra, contorno e preenchimento.
    if let Some((gcol, grad)) = style.glow {
        let radius = grad.max(1.0).min(64.0);
        for ring in 0..2 {
            let r = if ring == 0 { radius * 0.55 } else { radius };
            let a = if ring == 0 { 0.28 } else { 0.16 };
            for k in 0..8 {
                let ang = (k as f32) * std::f32::consts::TAU / 8.0;
                let ox = ang.cos() * r;
                let oy = ang.sin() * r;
                for (i, line) in lines.iter().enumerate() {
                    if line.is_empty() { continue; }
                    let cy = first_center_y + i as f32 * line_h;
                    let baseline = cy + eff_px * 0.34;
                    draw_text_line(buf, bw, bh, font, line, eff_px, start_for(widths[i]), baseline, gcol, a, ox, oy);
                }
            }
        }
    }
    if let Some((scol, sa, blur, dx, dy)) = style.shadow {
        let mut offsets: Vec<(f32, f32, f32)> = vec![(dx, dy, sa)];
        if blur > 0.5 {
            let r = blur.min(40.0) * 0.35;
            for k in 0..4 {
                let ang = (k as f32) * std::f32::consts::TAU / 4.0;
                offsets.push((dx + ang.cos() * r, dy + ang.sin() * r, sa * 0.35));
            }
        }
        for (ox, oy, a) in offsets {
            for (i, line) in lines.iter().enumerate() {
                if line.is_empty() { continue; }
                let cy = first_center_y + i as f32 * line_h;
                let baseline = cy + eff_px * 0.34;
                draw_text_line(buf, bw, bh, font, line, eff_px, start_for(widths[i]), baseline, scol, a, ox, oy);
            }
        }
    }
    if let Some((ocol, owidth)) = style.outline {
        let r = owidth.max(0.5).min(24.0);
        let mut offsets: Vec<(f32, f32)> = Vec::with_capacity(9);
        for k in 0..8 {
            let ang = (k as f32) * std::f32::consts::TAU / 8.0;
            offsets.push((ang.cos() * r, ang.sin() * r));
        }
        if r > 1.5 {
            for k in 0..8 {
                let ang = (k as f32 + 0.5) * std::f32::consts::TAU / 8.0;
                offsets.push((ang.cos() * r * 0.55, ang.sin() * r * 0.55));
            }
        }
        for (ox, oy) in offsets {
            for (i, line) in lines.iter().enumerate() {
                if line.is_empty() { continue; }
                let cy = first_center_y + i as f32 * line_h;
                let baseline = cy + eff_px * 0.34;
                draw_text_line(buf, bw, bh, font, line, eff_px, start_for(widths[i]), baseline, ocol, style.alpha, ox, oy);
            }
        }
    }
    for (i, line) in lines.iter().enumerate() {
        if line.is_empty() { continue; }
        let cy = first_center_y + i as f32 * line_h;
        let baseline = cy + eff_px * 0.34;
        draw_text_line(buf, bw, bh, font, line, eff_px, start_for(widths[i]), baseline, style.color, style.alpha, 0.0, 0.0);
    }
}

/* ========================================================================== */
/* Assets (imagens em cache)                                                  */
/* ========================================================================== */

pub struct Asset {
    pub w: u32,
    pub h: u32,
    pub rgba: Vec<u8>,
}

#[derive(Default)]
pub struct AssetCache {
    map: HashMap<u64, Option<Arc<Asset>>>,
}

impl AssetCache {
    fn get(&mut self, key: &str) -> Option<Arc<Asset>> {
        let h = crate::util::fnv1a(key);
        if let Some(hit) = self.map.get(&h) {
            return hit.clone();
        }
        let loaded = load_asset(key).map(Arc::new);
        if self.map.len() > 96 {
            self.map.clear();
        }
        self.map.insert(h, loaded.clone());
        loaded
    }
}

fn decode_data_url(url: &str) -> Option<Vec<u8>> {
    let rest = url.strip_prefix("data:")?;
    let comma = rest.find(',')?;
    let meta = &rest[..comma];
    let body = &rest[comma + 1..];
    if meta.contains(";base64") {
        base64::engine::general_purpose::STANDARD
            .decode(body.trim())
            .ok()
    } else {
        Some(body.as_bytes().to_vec())
    }
}

fn read_image_bytes(key: &str) -> Option<Vec<u8>> {
    if key.starts_with("data:") {
        return decode_data_url(key);
    }
    let path = if let Some(p) = key.strip_prefix("file://") {
        let decoded = percent_decode(p);
        std::path::PathBuf::from(decoded)
    } else if key.starts_with('/') || key.starts_with("~/") {
        crate::util::expand_home(key)
    } else {
        return None;
    };
    fs::read(path).ok()
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hv = |c: u8| -> Option<u8> {
                match c {
                    b'0'..=b'9' => Some(c - b'0'),
                    b'a'..=b'f' => Some(c - b'a' + 10),
                    b'A'..=b'F' => Some(c - b'A' + 10),
                    _ => None,
                }
            };
            if let (Some(a), Some(c)) = (hv(b[i + 1]), hv(b[i + 2])) {
                out.push(a * 16 + c);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).to_string()
}

fn load_asset(key: &str) -> Option<Asset> {
    let bytes = read_image_bytes(key)?;
    let img = image::load_from_memory(&bytes).ok()?;
    let rgba = img.to_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    if w == 0 || h == 0 || w > 8192 || h > 8192 {
        return None;
    }
    Some(Asset { w, h, rgba: rgba.into_raw() })
}

/* ========================================================================== */
/* Escala/blit com alpha (contain, bilinear)                                  */
/* ========================================================================== */

/// Desenha `src` (RGBA straight, sw×sh) dentro de `rect` (rx, ry, rw, rh) do buffer `dst`
/// (dw×dh, RGBA straight), preservando proporção (contain) e usando bilinear.
/// `src_crop` opcional: retângulo normalizado (x, y, w, h em 0..1) da fonte a exibir
/// (usado para recortar a janela dentro do quadro do monitor).
fn blit_contain(
    dst: &mut [u8],
    dw: u32,
    dh: u32,
    rect: (f32, f32, f32, f32),
    src: &[u8],
    sw: u32,
    sh: u32,
    src_crop: Option<[f32; 4]>,
    opaque: bool,
) {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return;
    }
    let (rx, ry, rw, rh) = rect;
    if rw <= 0.0 || rh <= 0.0 {
        return;
    }
    // Região de origem em pixels da fonte (padrão: quadro inteiro).
    let (sx0, sy0, cw, ch) = match src_crop {
        Some(c) => {
            let cx = if c[0].is_finite() { c[0].clamp(0.0, 1.0) } else { 0.0 };
            let cy = if c[1].is_finite() { c[1].clamp(0.0, 1.0) } else { 0.0 };
            let cwf = if c[2].is_finite() { c[2].clamp(0.0, 1.0 - cx) } else { 1.0 };
            let chf = if c[3].is_finite() { c[3].clamp(0.0, 1.0 - cy) } else { 1.0 };
            if cwf <= 0.0 || chf <= 0.0 {
                return;
            }
            (cx * sw as f32, cy * sh as f32, cwf * sw as f32, chf * sh as f32)
        }
        None => (0.0, 0.0, sw as f32, sh as f32),
    };
    let cw = cw.max(1.0);
    let ch = ch.max(1.0);
    let scale = (rw / cw).min(rh / ch);
    let out_w = (cw * scale).max(1.0);
    let out_h = (ch * scale).max(1.0);
    let ox = rx + (rw - out_w) / 2.0;
    let oy = ry + (rh - out_h) / 2.0;

    let x0 = ox.floor().max(0.0) as i64;
    let y0 = oy.floor().max(0.0) as i64;
    let x1 = ((ox + out_w).ceil() as i64).min(dw as i64);
    let y1 = ((oy + out_h).ceil() as i64).min(dh as i64);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let inv = 1.0 / scale;
    let sw_us = sw as usize;
    let sh_us = sh as usize;
    let max_sx = (sw as f32 - 1.0).max(0.0);
    let max_sy = (sh as f32 - 1.0).max(0.0);
    let lo_x = sx0.clamp(0.0, max_sx);
    let hi_x = (sx0 + cw - 1.0).clamp(lo_x, max_sx);
    let lo_y = sy0.clamp(0.0, max_sy);
    let hi_y = (sy0 + ch - 1.0).clamp(lo_y, max_sy);

    // Tabela horizontal (índices de origem + peso 16.16), calculada uma vez por blit.
    let ncols = (x1 - x0) as usize;
    let mut cols: Vec<(usize, usize, u32)> = Vec::with_capacity(ncols);
    for px in x0..x1 {
        let fx = (sx0 + (px as f32 + 0.5 - ox) * inv - 0.5).clamp(lo_x, hi_x);
        let ix = (fx.floor() as usize).min(sw_us.saturating_sub(1));
        let ix1 = (ix + 1).min(sw_us.saturating_sub(1));
        let wx = (((fx - ix as f32).clamp(0.0, 1.0)) * 65536.0) as u32;
        cols.push((ix, ix1, wx));
    }
    let src_stride = sw_us * 4;
    let dst_stride = dw as usize * 4;
    if cols.is_empty() {
        return;
    }
    let col_lo = cols.iter().map(|c| c.0).min().unwrap_or(0);
    let col_hi = cols.iter().map(|c| c.1).max().unwrap_or(0);
    let vbase = col_lo * 4;

    // Fonte opaca (capturas/webcam): alpha é sempre 255; interpola só RGB e
    // escreve direto com alpha 255 (caminho mais rápido, sem blend).
    if opaque && src.len() >= sw_us * sh_us * 4 {
        let nsrc = col_hi - col_lo + 1;
        let mut vrow: Vec<u8> = vec![0u8; nsrc * 3];
        for py in y0..y1 {
            let fy = (sy0 + (py as f32 + 0.5 - oy) * inv - 0.5).clamp(lo_y, hi_y);
            let iy = (fy.floor() as usize).min(sh_us.saturating_sub(1));
            let iy1 = (iy + 1).min(sh_us.saturating_sub(1));
            let wy = (((fy - iy as f32).clamp(0.0, 1.0)) * 65536.0) as u32;
            let r0 = (iy * sw_us + col_lo) * 4;
            let r1 = (iy1 * sw_us + col_lo) * 4;
            if wy == 0 || iy == iy1 {
                for (ci, o) in vrow.chunks_exact_mut(3).enumerate() {
                    let s = r0 + ci * 4;
                    o[0] = src[s];
                    o[1] = src[s + 1];
                    o[2] = src[s + 2];
                }
            } else {
                let wy0 = 65536u32 - wy;
                for (ci, o) in vrow.chunks_exact_mut(3).enumerate() {
                    let s0 = r0 + ci * 4;
                    let s1 = r1 + ci * 4;
                    o[0] = ((src[s0] as u32 * wy0 + src[s1] as u32 * wy + 32768) >> 16) as u8;
                    o[1] = ((src[s0 + 1] as u32 * wy0 + src[s1 + 1] as u32 * wy + 32768) >> 16) as u8;
                    o[2] = ((src[s0 + 2] as u32 * wy0 + src[s1 + 2] as u32 * wy + 32768) >> 16) as u8;
                }
            }
            let drow = (py as usize) * dst_stride + (x0 as usize) * 4;
            for (ci, &(ix, ix1, wx)) in cols.iter().enumerate() {
                let di = drow + ci * 4;
                let p0 = (ix - col_lo) * 3;
                let p1 = (ix1 - col_lo) * 3;
                if wx == 0 {
                    dst[di] = vrow[p0];
                    dst[di + 1] = vrow[p0 + 1];
                    dst[di + 2] = vrow[p0 + 2];
                } else {
                    let wx0 = 65536u32 - wx;
                    dst[di] = ((vrow[p0] as u32 * wx0 + vrow[p1] as u32 * wx + 32768) >> 16) as u8;
                    dst[di + 1] = ((vrow[p0 + 1] as u32 * wx0 + vrow[p1 + 1] as u32 * wx + 32768) >> 16) as u8;
                    dst[di + 2] = ((vrow[p0 + 2] as u32 * wx0 + vrow[p1 + 2] as u32 * wx + 32768) >> 16) as u8;
                }
                dst[di + 3] = 255;
            }
        }
        return;
    }

    // Interpolação separável: por linha de saída, mistura verticalmente as duas
    // linhas de origem apenas nas colunas usadas (buffer contíguo, vetorizável)
    // e depois aplica a mistura horizontal em cada coluna de saída.
    let vlen = (col_hi - col_lo + 1) * 4;
    let mut vrow: Vec<u8> = vec![0u8; vlen];
    for py in y0..y1 {
        let fy = (sy0 + (py as f32 + 0.5 - oy) * inv - 0.5).clamp(lo_y, hi_y);
        let iy = (fy.floor() as usize).min(sh_us.saturating_sub(1));
        let iy1 = (iy + 1).min(sh_us.saturating_sub(1));
        let wy = (((fy - iy as f32).clamp(0.0, 1.0)) * 65536.0) as u32;
        let r0 = iy * src_stride + vbase;
        let r1 = iy1 * src_stride + vbase;
        if wy == 0 || iy == iy1 {
            vrow.copy_from_slice(&src[r0..r0 + vlen]);
        } else {
            let wy0 = 65536u32 - wy;
            let s0 = &src[r0..r0 + vlen];
            let s1 = &src[r1..r1 + vlen];
            for ((o, &a), &b) in vrow.iter_mut().zip(s0.iter()).zip(s1.iter()) {
                *o = ((a as u32 * wy0 + b as u32 * wy + 32768) >> 16) as u8;
            }
        }
        let drow = (py as usize) * dst_stride + (x0 as usize) * 4;
        for (ci, &(ix, ix1, wx)) in cols.iter().enumerate() {
            let di = drow + ci * 4;
            let p0 = (ix - col_lo) * 4;
            let p1 = (ix1 - col_lo) * 4;
            if wx == 0 {
                let s = &vrow[p0..p0 + 4];
                let (r, g, b, a) = (s[0], s[1], s[2], s[3]);
                if a == 255 {
                    dst[di] = r; dst[di + 1] = g; dst[di + 2] = b; dst[di + 3] = 255;
                } else if a > 0 {
                    blend_px(dst, di, r, g, b, a as f32 / 255.0);
                }
                continue;
            }
            let wx0 = 65536u32 - wx;
            let s0 = &vrow[p0..p0 + 4];
            let s1 = &vrow[p1..p1 + 4];
            let mix = |k: usize| -> u8 {
                ((s0[k] as u32 * wx0 + s1[k] as u32 * wx + 32768) >> 16) as u8
            };
            let r = mix(0);
            let g = mix(1);
            let b = mix(2);
            let a = mix(3);
            if a == 255 {
                dst[di] = r;
                dst[di + 1] = g;
                dst[di + 2] = b;
                dst[di + 3] = 255;
            } else if a > 0 {
                blend_px(dst, di, r, g, b, a as f32 / 255.0);
            }
        }
    }
}

/// Lê `captureCrop` do item (retângulo normalizado x,y,w,h em 0..1) quando presente.
fn item_src_crop(item: &Value) -> Option<[f32; 4]> {
    let c = item.get("captureCrop")?;
    let x = c.get("x")?.as_f64()? as f32;
    let y = c.get("y")?.as_f64()? as f32;
    let w = c.get("w")?.as_f64()? as f32;
    let h = c.get("h")?.as_f64()? as f32;
    if !x.is_finite() || !y.is_finite() || !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return None;
    }
    Some([x, y, w, h])
}

/// Preenche de cor sólida opaca (alpha 255) o retângulo (x, y, w, h) do buffer RGBA.
fn fill_rect_opaque(buf: &mut [u8], dw: u32, dh: u32, x: f32, y: f32, w: f32, h: f32, col: [u8; 4]) {
    if dw == 0 || dh == 0 || w <= 0.0 || h <= 0.0 {
        return;
    }
    let x0 = x.round().max(0.0) as u32;
    let y0 = y.round().max(0.0) as u32;
    let x1 = (x.round() + w.round()).clamp(0.0, dw as f32) as u32;
    let y1 = (y.round() + h.round()).clamp(0.0, dh as f32) as u32;
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let stride = dw as usize * 4;
    if buf.len() < stride * dh as usize {
        return;
    }
    for py in y0..y1 {
        let start = py as usize * stride + x0 as usize * 4;
        let end = py as usize * stride + x1 as usize * 4;
        for px in buf[start..end].chunks_exact_mut(4) {
            px[0] = col[0];
            px[1] = col[1];
            px[2] = col[2];
            px[3] = 255;
        }
    }
}

/// Preenche de preto opaco o retângulo (x, y, w, h) do buffer RGBA (recortado ao buffer).
fn fill_black_rect(buf: &mut [u8], dw: u32, dh: u32, x: f32, y: f32, w: f32, h: f32) {
    fill_rect_opaque(buf, dw, dh, x, y, w, h, [0, 0, 0, 255]);
}

/// Gradiente linear opaco de (0,0) a (w,h) no retângulo do item (mesma geometria
/// do LinearGradient do tiny-skia), via LUT de 257 níveis e passo fixo por linha.
fn fill_rect_linear_gradient(
    buf: &mut [u8], dw: u32, dh: u32, x: f32, y: f32, w: f32, h: f32, c0: [u8; 4], c1: [u8; 4],
) {
    if dw == 0 || dh == 0 || w <= 0.0 || h <= 0.0 || buf.len() < dw as usize * dh as usize * 4 {
        return;
    }
    let xr = x.round();
    let yr = y.round();
    let wr = w.round().max(2.0);
    let hr = h.round().max(2.0);
    let x0 = xr.max(0.0) as i64;
    let y0 = yr.max(0.0) as i64;
    let x1 = ((xr + wr) as i64).clamp(0, dw as i64);
    let y1 = ((yr + hr) as i64).clamp(0, dh as i64);
    if x1 <= x0 || y1 <= y0 {
        return;
    }
    let mut lut = [[0u8; 4]; 257];
    for (i, slot) in lut.iter_mut().enumerate() {
        let t = i as f32 / 256.0;
        let f = |a: u8, b: u8| -> u8 {
            (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8
        };
        *slot = [f(c0[0], c1[0]), f(c0[1], c1[1]), f(c0[2], c1[2]), 255];
    }
    let denom = (wr * wr + hr * hr).max(1.0);
    let step_t_fp = (wr / denom) * 65536.0; // t em 16.16 por pixel em x
    let stride = dw as usize * 4;
    for py in y0..y1 {
        let ly = py as f32 + 0.5 - yr;
        let lx0 = x0 as f32 + 0.5 - xr;
        let mut t_fp = ((lx0 * wr + ly * hr) / denom) * 65536.0;
        let row = py as usize * stride;
        let start = row + x0 as usize * 4;
        let end = row + x1 as usize * 4;
        for px in buf[start..end].chunks_exact_mut(4) {
            let idx = (t_fp.clamp(0.0, 65536.0) as usize) >> 8;
            let c = lut[idx.min(256)];
            px[0] = c[0];
            px[1] = c[1];
            px[2] = c[2];
            px[3] = 255;
            t_fp += step_t_fp;
        }
    }
}

/* ========================================================================== */
/* Caminhos                                                                   */
/* ========================================================================== */

fn round_rect_path(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<tiny_skia::Path> {
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let rr = r.max(0.0).min(w / 2.0).min(h / 2.0);
    let mut pb = PathBuilder::new();
    if rr <= 0.01 {
        pb.push_rect(Rect::from_xywh(x, y, w, h)?);
    } else {
        let k = 0.5522848;
        let c = rr * k;
        pb.move_to(x + rr, y);
        pb.line_to(x + w - rr, y);
        pb.cubic_to(x + w - rr + c, y, x + w, y + rr - c, x + w, y + rr);
        pb.line_to(x + w, y + h - rr);
        pb.cubic_to(x + w, y + h - rr + c, x + w - rr + c, y + h, x + w - rr, y + h);
        pb.line_to(x + rr, y + h);
        pb.cubic_to(x + rr - c, y + h, x, y + h - rr + c, x, y + h - rr);
        pb.line_to(x, y + rr);
        pb.cubic_to(x, y + rr - c, x + rr - c, y, x + rr, y);
        pb.close();
    }
    pb.finish()
}

fn triangle_path(x: f32, y: f32, w: f32, h: f32) -> Option<tiny_skia::Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(x + w / 2.0, y);
    pb.line_to(x + w, y + h);
    pb.line_to(x, y + h);
    pb.close();
    pb.finish()
}

fn tool_color(t: &str) -> [u8; 4] {
    match t {
        "video" => [0x3b, 0x82, 0xf6, 255],
        "audio" => [0x10, 0xb9, 0x81, 255],
        "cam" => [0x8b, 0x5c, 0xf6, 255],
        "image" => [0x0e, 0xa5, 0xe9, 255],
        "slides" => [0x14, 0xb8, 0xa6, 255],
        "window" => [0xf5, 0x9e, 0x0b, 255],
        "text" => [0xe0, 0x5a, 0x47, 255],
        "bg" => [0x33, 0x41, 0x55, 255],
        _ => [0x25, 0x63, 0xeb, 255],
    }
}

fn tool_label(t: &str) -> &'static str {
    match t {
        "video" => "Vídeo",
        "audio" => "Áudio",
        "cam" => "Webcam",
        "image" => "Imagem",
        "slides" => "Slides",
        "window" => "Janela",
        "text" => "Texto",
        "bg" => "Fundo",
        _ => "Camada",
    }
}

/* ========================================================================== */
/* Compositor                                                                 */
/* ========================================================================== */

pub struct Composer {
    pub fonts: FontStore,
    assets: Mutex<AssetCache>,
    scratch: Vec<u8>,
    canvas: Option<Pixmap>,
    pub stats: ComposerStats,
    pub last_warnings: Vec<String>,
}

#[derive(Default, Clone)]
pub struct ComposerStats {
    pub composed: u64,
    pub last_cost_ms: f32,
    pub avg_cost_ms: f32,
    pub assets_loaded: u64,
}

type FrameLookup<'a> = &'a dyn Fn(&str) -> Option<Arc<Frame>>;

impl Composer {
    pub fn new() -> Self {
        let fonts = FontStore::new();
        let label = fonts.label().to_string();
        if label.is_empty() {
            crate::util::log_line("compose", "nenhuma fonte TTF encontrada em /usr/share/fonts; textos sairão vazios");
        } else {
            crate::util::log_line("compose", &format!("fonte de texto: {}", label));
        }
        Composer {
            fonts,
            assets: Mutex::new(AssetCache::default()),
            scratch: Vec::new(),
            canvas: None,
            stats: ComposerStats::default(),
            last_warnings: Vec::new(),
        }
    }

    fn warn(&mut self, msg: String) {
        if self.last_warnings.len() < 32 && !self.last_warnings.contains(&msg) {
            crate::util::log_line("compose", &msg);
            self.last_warnings.push(msg);
        }
    }

    /// Desenha a cena e devolve (largura, altura, RGBA straight) num Vec novo.
    pub fn render(&mut self, scene: &Value, lookup: FrameLookup) -> (u32, u32, Vec<u8>) {
        let mut out = Vec::new();
        let (w, h) = self.render_into(scene, lookup, &mut out);
        (w, h, out)
    }

    /// Como `render`, mas reaproveita o Pixmap interno e grava o RGBA final em
    /// `out` (sem alocar/copiar um Vec novo a cada quadro).
    pub fn render_into(&mut self, scene: &Value, lookup: FrameLookup, out: &mut Vec<u8>) -> (u32, u32) {
        let rw = scene.pointer("/resolution/w").and_then(|v| v.as_i64()).unwrap_or(1920);
        let rh = scene.pointer("/resolution/h").and_then(|v| v.as_i64()).unwrap_or(1080);
        let w = rw.clamp(160, 3840) as u32;
        let h = rh.clamp(120, 2160) as u32;
        self.render_into_target(scene, lookup, out, w, h)
    }

    /// Renderiza a cena diretamente na resolução de saída `tw`×`th` (escala
    /// proporcional da geometria/fontes). Usado na gravação com resolução
    /// reduzida: compõe em 720p em vez de compor em 1080p e escalar no FFmpeg,
    /// cortando custo de composição, cópia e pipe.
    pub fn render_into_target(&mut self, scene: &Value, lookup: FrameLookup, out: &mut Vec<u8>, tw: u32, th: u32) -> (u32, u32) {
        let t0 = std::time::Instant::now();
        let rw = scene.pointer("/resolution/w").and_then(|v| v.as_i64()).unwrap_or(1920);
        let rh = scene.pointer("/resolution/h").and_then(|v| v.as_i64()).unwrap_or(1080);
        let sw = rw.clamp(160, 3840) as u32;
        let sh = rh.clamp(120, 2160) as u32;
        let w = if tw >= 16 { tw.clamp(160, 3840) } else { sw };
        let h = if th >= 16 { th.clamp(120, 2160) } else { sh };
        let sc = S * (w as f32 / sw as f32).min(h as f32 / sh as f32);
        let light = scene.get("theme").and_then(|v| v.as_str()) == Some("light");
        let bg = if light { [0xf8, 0xfa, 0xfc, 255] } else { [0x17, 0x1a, 0x1f, 255] };
        let mut canvas = match self.canvas.take() {
            Some(c) if c.width() == w && c.height() == h => c,
            _ => match Pixmap::new(w, h) {
                Some(p) => p,
                None => return (w, h),
            },
        };
        {
            // Fundo do palco direto no buffer (evita o custo do fill do tiny-skia).
            let data = canvas.data_mut();
            for px in data.chunks_exact_mut(4) {
                px[0] = bg[0];
                px[1] = bg[1];
                px[2] = bg[2];
                px[3] = 255;
            }
        }

        let items = scene.get("items").and_then(|v| v.as_array()).cloned().unwrap_or_default();
        for item in &items {
            if item.get("visible").and_then(|v| v.as_bool()) == Some(false) {
                continue;
            }
            self.draw_item(&mut canvas, item, lookup, sc);
        }

        let cost = t0.elapsed().as_secs_f32() * 1000.0;
        self.stats.composed += 1;
        self.stats.last_cost_ms = cost;
        let n = self.stats.composed as f32;
        self.stats.avg_cost_ms = if n <= 1.0 { cost } else { self.stats.avg_cost_ms + (cost - self.stats.avg_cost_ms) / n.min(120.0) };
        // Copia o RGBA final para o buffer de saída reutilizável e guarda o Pixmap.
        out.clear();
        out.extend_from_slice(canvas.data());
        self.canvas = Some(canvas);
        (w, h)
    }

    fn draw_item(&mut self, canvas: &mut Pixmap, item: &Value, lookup: FrameLookup, sc: f32) {
        let (cw_full, ch_full) = (canvas.width(), canvas.height());
        let num = |k: &str| item.get(k).and_then(|v| v.as_f64()).unwrap_or(0.0) as f32;
        // Geometria da UI: x/y/w/h é a área visível (contorno/alças) e `crop`
        // guarda as margens ocultas FORA dela. O conteúdo é renderizado por
        // inteiro e recortado como uma janela, para que reduzir o crop reexponha
        // o conteúdo sem redimensioná-lo.
        let x = num("x") * sc;
        let y = num("y") * sc;
        let w = num("w") * sc;
        let h = num("h") * sc;
        if w <= 1.0 || h <= 1.0 {
            return;
        }
        let crop = item.get("crop");
        let cn = |k: &str| crop.and_then(|c| c.get(k)).and_then(|v| v.as_f64()).unwrap_or(0.0).max(0.0) as f32 * sc;
        let (c_top, c_right, c_bottom, c_left) = (cn("top"), cn("right"), cn("bottom"), cn("left"));
        let cw = (w + c_left + c_right).max(2.0);
        let ch = (h + c_top + c_bottom).max(2.0);
        let qx = x - c_left;
        let qy = y - c_top;
        let radius = num("borderRadius") * sc;
        let itype = item.get("type").and_then(|v| v.as_str()).unwrap_or("").to_string();

        // Fora da tela? (área visível)
        if x >= cw_full as f32 || y >= ch_full as f32 || x + w <= 0.0 || y + h <= 0.0 {
            return;
        }
        // Caminho rápido para captura/webcam: o item típico de captura é opaco,
        // sem máscara/moldura/crop de UI. Desenha direto no canvas (evita
        // scratch + preenchimentos + composição extra do tiny-skia por quadro).
        let mask_early = item.get("mask").and_then(|v| v.as_str()).unwrap_or("none");
        let frame_early = item.get("frame").and_then(|v| v.as_str()).unwrap_or("none");
        let fast_media = (itype == "window" || itype == "cam" || itype == "capture")
            && mask_early == "none"
            && radius <= 0.5
            && (frame_early.is_empty() || frame_early == "none")
            && c_top <= 0.01 && c_right <= 0.01 && c_bottom <= 0.01 && c_left <= 0.01;
        if fast_media {
            let key = item.get("captureKey").and_then(|v| v.as_str()).unwrap_or("");
            if !key.is_empty() {
                if let Some(f) = lookup(key) {
                    if f.width > 0 && f.height > 0 && f.rgba.len() >= (f.width as usize) * (f.height as usize) * 4 {
                        fill_black_rect(canvas.data_mut(), cw_full, ch_full, x, y, w, h);
                        blit_contain(
                            canvas.data_mut(), cw_full, ch_full, (x, y, w, h),
                            &f.rgba, f.width, f.height, item_src_crop(item), true,
                        );
                        return;
                    }
                }
            }
        }
        // Caminho rápido para o fundo (bg) opaco: preenche direto no canvas com
        // cor sólida ou gradiente linear (o shader do tiny-skia é lento em 1080x1920).
        let simple_shape = mask_early == "none"
            && radius <= 0.5
            && (frame_early.is_empty() || frame_early == "none")
            && c_top <= 0.01 && c_right <= 0.01 && c_bottom <= 0.01 && c_left <= 0.01;
        if itype == "bg" && simple_shape {
            let grad = item.get("bgGradient").and_then(|v| v.as_str()).unwrap_or("");
            let solid = is_solid_hex(grad);
            let (c0, c1) = if solid {
                match parse_color(grad) {
                    Some(c) => (c, c),
                    None => ([0, 0, 0, 0], [0, 0, 0, 0]),
                }
            } else {
                parse_gradient(grad)
            };
            if c0[3] == 255 && c1[3] == 255 {
                if solid || (c0[0] == c1[0] && c0[1] == c1[1] && c0[2] == c1[2]) {
                    fill_rect_opaque(canvas.data_mut(), cw_full, ch_full, x, y, w, h, c0);
                } else {
                    fill_rect_linear_gradient(canvas.data_mut(), cw_full, ch_full, x, y, w, h, c0, c1);
                }
                return;
            }
        }
        let fw = (cw.round() as u32).max(2);
        let fh = (ch.round() as u32).max(2);
        let full_n = (fw as usize) * (fh as usize) * 4;
        if self.scratch.len() < full_n {
            self.scratch.resize(full_n, 0);
        }
        self.scratch[..full_n].fill(0);
        let mut buf = std::mem::take(&mut self.scratch);
        {
            let mut pm_opt = match PixmapMut::from_bytes(&mut buf[..full_n], fw, fh) {
                Some(p) => Some(p),
                None => None,
            };
            if pm_opt.is_none() {
                self.scratch = buf;
                return;
            }
            match itype.as_str() {
                "bg" => {
                    let mut pm = pm_opt.take().unwrap();
                    let grad = item.get("bgGradient").and_then(|v| v.as_str()).unwrap_or("");
                    let full = Rect::from_xywh(0.0, 0.0, fw as f32, fh as f32).unwrap();
                    if is_solid_hex(grad) {
                        if let Some(c) = parse_color(grad) {
                            let mut paint = Paint::default();
                            paint.set_color(color(c));
                            pm.fill_rect(full, &paint, Transform::identity(), None);
                        }
                    } else {
                        let (c0, c1) = parse_gradient(grad);
                        let mut paint = Paint::default();
                        let sh = LinearGradient::new(
                            Point::from_xy(0.0, 0.0),
                            Point::from_xy(fw as f32, fh as f32),
                            vec![GradientStop::new(0.0, color(c0)), GradientStop::new(1.0, color(c1))],
                            SpreadMode::Pad,
                            Transform::identity(),
                        );
                        match sh {
                            Some(sh) => {
                                paint.shader = sh;
                                pm.fill_rect(full, &paint, Transform::identity(), None);
                            }
                            None => {
                                paint.set_color(color(c0));
                                pm.fill_rect(full, &paint, Transform::identity(), None);
                            }
                        }
                    }
                }
                "text" => {
                    {
                        let mut pm = pm_opt.take().unwrap();
                        let mut paint = Paint::default();
                        paint.set_color(Color::from_rgba8(0, 0, 0, 46));
                        if let Some(full) = Rect::from_xywh(0.0, 0.0, fw as f32, fh as f32) {
                            pm.fill_rect(full, &paint, Transform::identity(), None);
                        }
                    }
                    let txt = item
                        .get("textContent")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.is_empty())
                        .or_else(|| item.get("name").and_then(|v| v.as_str()))
                        .unwrap_or("")
                        .to_string();
                    let ts = item.get("textStyle");
                    let ts_str = |k: &str, d: &str| -> String {
                        ts.and_then(|s| s.get(k)).and_then(|v| v.as_str()).unwrap_or(d).to_string()
                    };
                    let ts_f = |k: &str, d: f32| -> f32 {
                        ts.and_then(|s| s.get(k)).and_then(|v| v.as_f64()).map(|v| v as f32).unwrap_or(d)
                    };
                    let ts_b = |k: &str, d: bool| -> bool {
                        ts.and_then(|s| s.get(k)).and_then(|v| v.as_bool()).unwrap_or(d)
                    };
                    let family = ts_str("fontFamily", "DejaVu Sans");
                    let bold = ts_b("bold", true);
                    let italic = ts_b("italic", false);
                    let col4 = parse_color(&ts_str("color", "#ffffff")).unwrap_or([255, 255, 255, 255]);
                    let alpha = col4[3] as f32 / 255.0;
                    let outline = if ts_b("outlineEnabled", false) && ts_f("outlineWidth", 0.0) > 0.0 {
                        let oc = parse_color(&ts_str("outlineColor", "#000000")).unwrap_or([0, 0, 0, 255]);
                        Some(([oc[0], oc[1], oc[2]], (ts_f("outlineWidth", 0.0) * sc).max(0.5)))
                    } else { None };
                    let shadow = if ts_b("shadowEnabled", true) {
                        let shc = parse_color(&ts_str("shadowColor", "#000000")).unwrap_or([0, 0, 0, 255]);
                        Some(([shc[0], shc[1], shc[2]], (shc[3] as f32 / 255.0) * 0.75, ts_f("shadowBlur", 0.0) * sc, ts_f("shadowOffsetX", 0.0) * sc, ts_f("shadowOffsetY", 2.0) * sc))
                    } else { None };
                    let glow = if ts_b("glowEnabled", false) && ts_f("glowBlur", 0.0) > 0.0 {
                        let gc = parse_color(&ts_str("glowColor", "#38bdf8")).unwrap_or([56, 189, 248, 255]);
                        Some(([gc[0], gc[1], gc[2]], ts_f("glowBlur", 14.0) * sc))
                    } else { None };
                    let style = StyledText {
                        color: [col4[0], col4[1], col4[2]],
                        alpha,
                        outline,
                        shadow,
                        glow,
                        align: ts_str("align", "center"),
                        transform: ts_str("transform", "none"),
                    };
                    let fs = ts_f("fontSize", 0.0);
                    let px = if fs > 0.0 { (fs * sc).max(6.0) } else { (fh as f32 * 0.36).max(12.0) };
                    if let Some(font) = self.fonts.font_for(&family, bold, italic) {
                        draw_text_styled(&mut buf[..full_n], fw, fh, font, &txt, px, &style);
                    }
                }
                "audio" => {
                    drop(pm_opt.take());
                    draw_waveform(&mut buf[..full_n], fw, fh, item);
                }
                _ => {
                    drop(pm_opt.take());
                    self.draw_media(&mut buf[..full_n], fw, fh, item, &itype, lookup);
                }
            }
        }
        // Recorta a janela visível do buffer de conteúdo (in-place, linha a linha).
        let ox = ((x - qx).round().max(0.0) as u32).min(fw - 1);
        let oy = ((y - qy).round().max(0.0) as u32).min(fh - 1);
        let bw = (w.round() as u32).max(2).min(fw - ox);
        let bh = (h.round() as u32).max(2).min(fh - oy);
        if ox != 0 || oy != 0 {
            let row_bytes = (bw as usize) * 4;
            for row in 0..bh as usize {
                let src_start = (((row + oy as usize) * fw as usize) + ox as usize) * 4;
                let dst_start = row * row_bytes;
                buf.copy_within(src_start..src_start + row_bytes, dst_start);
            }
        }
        let n = (bw as usize) * (bh as usize) * 4;
        self.scratch = buf;

        // Máscara de recorte (cantos arredondados / círculo / triângulo) sobre a área visível.
        let mask_kind = item.get("mask").and_then(|v| v.as_str()).unwrap_or("none");
        let need_mask = radius > 0.5 || mask_kind == "circle" || mask_kind == "triangle";
        let mask = if need_mask {
            let mut m = match Mask::new(cw_full, ch_full) {
                Some(m) => m,
                None => return,
            };
            let path = if mask_kind == "circle" {
                let mut pb = PathBuilder::new();
                if let Some(r) = Rect::from_xywh(x, y, bw as f32, bh as f32) {
                    pb.push_oval(r);
                }
                pb.finish()
            } else if mask_kind == "triangle" {
                triangle_path(x, y, bw as f32, bh as f32)
            } else {
                round_rect_path(x, y, bw as f32, bh as f32, radius)
            };
            if let Some(p) = path {
                m.fill_path(&p, FillRule::Winding, true, Transform::identity());
                Some(m)
            } else {
                None
            }
        } else {
            None
        };

        {
            let src = match PixmapRef::from_bytes(&self.scratch[..n], bw, bh) {
                Some(p) => p,
                None => return,
            };
            let size = match IntSize::from_wh(bw, bh) {
                Some(s) => s,
                None => return,
            };
            let _ = size;
            let paint = PixmapPaint { opacity: 1.0, blend_mode: tiny_skia::BlendMode::SourceOver, quality: tiny_skia::FilterQuality::Nearest };
            canvas.draw_pixmap(x.round() as i32, y.round() as i32, src, &paint, Transform::identity(), mask.as_ref());
        }

        // Moldura da camada (segue a área visível recortada)
        let frame = item.get("frame").and_then(|v| v.as_str()).unwrap_or("none");
        if !frame.is_empty() && frame != "none" {
            if let Some(path) = round_rect_path(x + 2.0, y + 2.0, bw as f32 - 4.0, bh as f32 - 4.0, radius) {
                let mut paint = Paint::default();
                let col = if frame == "glow" || frame == "neon" { [0xe0, 0x5a, 0x47, 255] } else { [255, 255, 255, 217] };
                paint.set_color(color(col));
                let stroke = Stroke { width: 6.0, ..Default::default() };
                canvas.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_media(
        &mut self,
        buf: &mut [u8],
        bw: u32,
        bh: u32,
        item: &Value,
        itype: &str,
        lookup: FrameLookup,
    ) {
        let mut drawn = false;
        // 1) Captura/Webcam: slot nativo "latest frame wins".
        let key = item.get("captureKey").and_then(|v| v.as_str()).unwrap_or("");
        if !key.is_empty() && (itype == "window" || itype == "cam" || itype == "capture") {
            if let Some(f) = lookup(key) {
                if f.width > 0 && f.height > 0 && !f.rgba.is_empty() {
                    fill_black_raw(buf, bw, bh);
                    blit_contain(buf, bw, bh, (0.0, 0.0, bw as f32, bh as f32), &f.rgba, f.width, f.height, item_src_crop(item), true);
                    drawn = true;
                }
            }
        }
        // 2) Imagem/slides (ou thumb da captura): asset em cache.
        if !drawn {
            let url = item
                .get("mediaDataUrl")
                .and_then(|v| v.as_str())
                .filter(|s| !s.is_empty())
                .or_else(|| item.get("mediaUrl").and_then(|v| v.as_str()).filter(|s| !s.is_empty() && !s.starts_with("blob:")));
            let thumb_url = item.get("captureThumb").and_then(|v| v.as_str()).filter(|s| !s.is_empty());
            let mut used_key: Option<String> = None;
            if itype == "image" || itype == "slides" {
                if let Some(u) = url {
                    used_key = Some(u.to_string());
                } else if let Some(t) = thumb_url {
                    used_key = Some(t.to_string());
                }
            } else if itype == "video" {
                // Vídeo: pôster/thumb quando houver; decodificação nativa de vídeo é fase posterior.
                if let Some(t) = thumb_url {
                    used_key = Some(t.to_string());
                }
            } else if let Some(t) = thumb_url {
                used_key = Some(t.to_string());
            }
            if let Some(k) = used_key {
                let asset = self.assets.lock().get(&k);
                if let Some(a) = asset {
                    fill_black_raw(buf, bw, bh);
                    blit_contain(buf, bw, bh, (0.0, 0.0, bw as f32, bh as f32), &a.rgba, a.w, a.h, None, false);
                    self.stats.assets_loaded += 1;
                    drawn = true;
                } else if k.starts_with("data:") || k.starts_with('/') || k.starts_with("file://") || k.starts_with("~/") {
                    self.warn(format!("não foi possível decodificar asset de '{}' ({})", item.get("name").and_then(|v| v.as_str()).unwrap_or(""), itype));
                }
            }
        }
        if drawn {
            return;
        }
        // 3) Placeholder tracejado com rótulo (igual ao V1.1). O buffer é RGBA pré-multiplicado.
        let col = tool_color(itype);
        let a = 0x33u32;
        let pr = (col[0] as u32 * a / 255) as u8;
        let pg = (col[1] as u32 * a / 255) as u8;
        let pb = (col[2] as u32 * a / 255) as u8;
        let total = (bw as usize) * (bh as usize);
        for i in 0..total {
            let px = i % bw as usize;
            let py = i / bw as usize;
            let edge = px < 4 || py < 4 || px >= bw as usize - 4 || py >= bh as usize - 4;
            let (r, g, b, al) = if edge { (col[0], col[1], col[2], 255u8) } else { (pr, pg, pb, a as u8) };
            let idx = i * 4;
            // Compõe "source over" sobre o que já existe (normalmente transparente).
            let da = buf[idx + 3] as f32 / 255.0;
            let sa = al as f32 / 255.0;
            let oa = sa + da * (1.0 - sa);
            if oa > 0.0 {
                // vals já pré-multiplicados quando al < 255 (pr,pg,pb); para edge al=255.
                let sr = if al == 255 { r as f32 } else { pr as f32 };
                let sg = if al == 255 { g as f32 } else { pg as f32 };
                let sb = if al == 255 { b as f32 } else { pb as f32 };
                buf[idx] = ((sr + buf[idx] as f32 * da * (1.0 - sa)) / oa).clamp(0.0, 255.0) as u8;
                buf[idx + 1] = ((sg + buf[idx + 1] as f32 * da * (1.0 - sa)) / oa).clamp(0.0, 255.0) as u8;
                buf[idx + 2] = ((sb + buf[idx + 2] as f32 * da * (1.0 - sa)) / oa).clamp(0.0, 255.0) as u8;
                buf[idx + 3] = (oa * 255.0).clamp(0.0, 255.0) as u8;
            }
        }
        let label = item
            .get("name")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| tool_label(itype));
        let px = (bh as f32 * 0.12).max(22.0);
        if let Some(font) = self.fonts.font.as_ref() {
            draw_text_raw(buf, bw, bh, font, label, px, [255, 255, 255], 0.9, bw as f32 / 2.0, bh as f32 / 2.0, bw as f32 - 30.0, false);
        }
    }
}

fn fill_black_raw(buf: &mut [u8], bw: u32, bh: u32) {
    let total = (bw as usize) * (bh as usize);
    for i in 0..total {
        let idx = i * 4;
        buf[idx] = 0;
        buf[idx + 1] = 0;
        buf[idx + 2] = 0;
        buf[idx + 3] = 255;
    }
}

fn draw_waveform(buf: &mut [u8], bw: u32, bh: u32, item: &Value) {
    let default_peaks = [22u32, 48, 76, 38, 92, 65, 84, 30, 58, 95, 72, 44, 88, 60, 35, 79, 91, 52, 68, 40, 85, 62, 49, 73];
    let peaks: Vec<f32> = item
        .get("waveformPeaks")
        .and_then(|v| v.as_array())
        .filter(|a| !a.is_empty())
        .map(|a| a.iter().map(|v| v.as_f64().unwrap_or(50.0) as f32).collect())
        .unwrap_or_else(|| default_peaks.iter().map(|v| *v as f32).collect());
    let n = peaks.len().max(1);
    let bwf = bw as f32 / n as f32;
    let bar_w = (bwf * 0.64).max(1.0);
    let r = (bar_w * 0.2).min(6.0);
    for (i, p) in peaks.iter().enumerate() {
        let v = p.clamp(8.0, 96.0);
        let bar_h = bh as f32 * v / 100.0;
        let bx = i as f32 * bwf + bwf * 0.18;
        let by = (bh as f32 - bar_h) / 2.0;
        let _ = r;
        let alpha = 0.88f32;
        let x0 = bx.floor().max(0.0) as u32;
        let x1 = ((bx + bar_w).ceil() as u32).min(bw);
        let y0 = by.floor().max(0.0) as u32;
        let y1 = ((by + bar_h).ceil() as u32).min(bh);
        for py in y0..y1 {
            for px in x0..x1 {
                let idx = ((py * bw + px) * 4) as usize;
                // Buffer do PixmapMut é RGBA pré-multiplicado.
                buf[idx] = (52.0 * alpha) as u8;
                buf[idx + 1] = (211.0 * alpha) as u8;
                buf[idx + 2] = (153.0 * alpha) as u8;
                buf[idx + 3] = (alpha * 255.0) as u8;
            }
        }
    }
}

/// Barra de status: usado apenas nos testes unitários.
pub fn self_test() -> bool {
    let mut c = Composer::new();
    let scene = serde_json::json!({
        "theme": "dark",
        "resolution": {"w": 640, "h": 360},
        "items": [
            {"id":"t","type":"text","name":"Teste","x":40,"y":60,"w":240,"h":60,"visible":true,"textContent":"Livecore 60 fps","mask":"none","borderRadius":0,"frame":"none"},
            {"id":"a","type":"audio","name":"Áudio","x":40,"y":140,"w":240,"h":40,"visible":true}
        ]
    });
    let (w, h, rgba) = c.render(&scene, &|_k| None);
    w == 640 && h == 360 && rgba.len() == 640 * 360 * 4 && rgba.iter().any(|b| *b > 30)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn styled_text_renders_fill_outline_and_glow_layers() {
        let mut c = Composer::new();
        let scene = serde_json::json!({
            "theme": "dark",
            "resolution": {"w": 640, "h": 360},
            "items": [{
                "id": "tx", "type": "text", "name": "Título",
                "x": 30, "y": 40, "w": 560, "h": 120, "visible": true,
                "textContent": "Livecore estilizado", "mask": "none", "borderRadius": 0, "frame": "none",
                "textStyle": {
                    "fontFamily": "DejaVu Serif", "fontSize": 46, "bold": true, "italic": true,
                    "color": "#ff2020",
                    "outlineEnabled": true, "outlineColor": "#20ff20", "outlineWidth": 3,
                    "shadowEnabled": true, "shadowColor": "#2040ff", "shadowBlur": 6, "shadowOffsetX": 3, "shadowOffsetY": 4,
                    "glowEnabled": true, "glowColor": "#ffff20", "glowBlur": 10,
                    "align": "left", "transform": "uppercase"
                }
            }]
        });
        let (w, h, rgba) = c.render(&scene, &|_k| None);
        assert_eq!((w, h), (640, 360));
        assert_eq!(rgba.len(), (w * h * 4) as usize);
        let mut red_fill = 0usize;
        let mut green_outline = 0usize;
        let mut bluish_shadow = 0usize;
        let mut yellow_glow = 0usize;
        for px in rgba.chunks_exact(4) {
            let (r, g, b) = (px[0], px[1], px[2]);
            if r > 170 && g < 110 && b < 110 { red_fill += 1; }
            if g > 150 && r < 140 && b < 140 { green_outline += 1; }
            if b > 130 && r < 140 { bluish_shadow += 1; }
            if r > 150 && g > 140 && b < 120 { yellow_glow += 1; }
        }
        assert!(red_fill > 200, "esperava preenchimento vermelho visível, veio {red_fill}");
        assert!(green_outline > 80, "esperava contorno verde visível, veio {green_outline}");
        assert!(bluish_shadow > 40, "esperava sombra azulada visível, veio {bluish_shadow}");
        assert!(yellow_glow > 20, "esperava brilho amarelo visível, veio {yellow_glow}");
    }

    #[test]
    fn crop_is_visible_window_over_full_content() {
        let mut c = Composer::new();
        let scene = serde_json::json!({
            "theme": "dark",
            "resolution": {"w": 640, "h": 360},
            "items": [{
                "id": "bg", "type": "bg", "name": "BG",
                "x": 100, "y": 50, "w": 120, "h": 80, "visible": true,
                "crop": {"left": 20, "top": 10, "right": 30, "bottom": 10},
                "bgGradient": "linear-gradient(135deg, #ff0000 0%, #0000ff 100%)",
                "mask": "none", "borderRadius": 0, "frame": "none"
            }]
        });
        let (w, _h, rgba) = c.render(&scene, &|_k| None);
        let px = |sx: u32, sy: u32| -> (u8, u8, u8) {
            let idx = (((sy * 2) * w + sx * 2) * 4) as usize;
            (rgba[idx], rgba[idx + 1], rgba[idx + 2])
        };
        // O canto superior esquerdo visível (x=100,y=50) corresponde ao offset
        // (20,10) do conteúdo total (170x100): o gradiente já avançou para o azul.
        let (r, _g, b) = px(102, 52);
        assert!(b > 10, "crop deve expor o conteúdo deslocado, azul veio {b}");
        assert!(r < 250, "gradiente deve avançar nas coordenadas do conteúdo, vermelho veio {r}");
        // Fora da área visível permanece o fundo escuro do palco.
        let bg = px(98, 55);
        assert_eq!(bg, (0x17, 0x1a, 0x1f), "fora do contorno visível deve ficar o fundo");
        let bg2 = px(225, 90);
        assert_eq!(bg2, (0x17, 0x1a, 0x1f), "além da borda visível não deve pintar conteúdo");
        // Dentro da área visível, perto da borda direita, o conteúdo continua desenhado.
        let (r2, _g2, b2) = px(218, 90);
        assert!(b2 > r2, "conteúdo deve continuar visível até a borda recortada (r={r2}, b={b2})");
    }

    #[test]
    fn blit_contain_applies_source_crop() {
        // Fonte 8x4: metade esquerda vermelha, metade direita azul (opaca).
        let mut src = vec![0u8; 8 * 4 * 4];
        for y in 0..4 {
            for x in 0..8 {
                let i = (y * 8 + x) * 4;
                if x < 4 {
                    src[i] = 255;
                } else {
                    src[i + 2] = 255;
                }
                src[i + 3] = 255;
            }
        }
        let px = |dst: &[u8], x: usize, y: usize| -> [u8; 4] {
            let i = (y * 16 + x) * 4;
            [dst[i], dst[i + 1], dst[i + 2], dst[i + 3]]
        };
        // Com crop na metade direita, o quadro inteiro fica azul.
        let mut dst = vec![0u8; 16 * 16 * 4];
        // A fonte destes testes é opaca (alpha 255).
        blit_contain(&mut dst, 16, 16, (0.0, 0.0, 16.0, 16.0), &src, 8, 4, Some([0.5, 0.0, 0.5, 1.0]), true);
        assert_eq!(px(&dst, 0, 0), [0, 0, 255, 255]);
        assert_eq!(px(&dst, 8, 8), [0, 0, 255, 255]);
        assert_eq!(px(&dst, 15, 15), [0, 0, 255, 255]);
        // Sem crop, esquerda vermelha e direita azul.
        let mut dst2 = vec![0u8; 16 * 16 * 4];
        blit_contain(&mut dst2, 16, 16, (0.0, 0.0, 16.0, 16.0), &src, 8, 4, None, true);
        assert_eq!(px(&dst2, 2, 8), [255, 0, 0, 255]);
        assert_eq!(px(&dst2, 13, 8), [0, 0, 255, 255]);
    }

    #[test]
    fn capture_item_crop_is_applied_by_composer() {
        // Fonte 800x450: esquerda vermelha, direita verde (como um monitor com
        // a janela do jogo na metade direita).
        let sw = 800u32;
        let sh = 450u32;
        let mut frame = vec![0u8; (sw * sh * 4) as usize];
        for y in 0..sh {
            for x in 0..sw {
                let i = ((y * sw + x) * 4) as usize;
                if x < sw / 2 {
                    frame[i] = 255;
                } else {
                    frame[i + 1] = 255;
                }
                frame[i + 3] = 255;
            }
        }
        let frame = Arc::new(Frame {
            width: sw, height: sh, rgba: frame, seq: 1, generation: 1, at: std::time::Instant::now(),
        });
        let mut c = Composer::new();
        let scene = serde_json::json!({
            "theme": "dark",
            "resolution": {"w": 640, "h": 360},
            "items": [{
                "id": "cap", "type": "window", "name": "Jogo",
                "x": 0, "y": 0, "w": 320, "h": 180, "visible": true,
                "captureKey": "monitor:DP-2",
                "captureCrop": {"x": 0.5, "y": 0.25, "w": 0.5, "h": 0.5},
                "mask": "none", "borderRadius": 0, "frame": "none"
            }]
        });
        let (w, h, rgba) = c.render(&scene, &|key| {
            if key == "monitor:DP-2" {
                Some(frame.clone())
            } else {
                None
            }
        });
        assert_eq!((w, h), (640, 360));
        let p = |x: u32, y: u32| -> (u8, u8, u8) {
            let i = ((y * w + x) * 4) as usize;
            (rgba[i], rgba[i + 1], rgba[i + 2])
        };
        // Toda a área do item deve exibir a metade direita (verde), sem a vermelha.
        assert_eq!(p(20, 180), (0, 255, 0), "borda esquerda deve ser o crop verde");
        assert_eq!(p(320, 180), (0, 255, 0), "centro deve ser o crop verde");
        assert_eq!(p(620, 180), (0, 255, 0), "borda direita deve ser o crop verde");
    }

    #[test]
    #[ignore]
    fn bench_capture_compose_1080p_to_vertical() {
        let sw = 1920u32;
        let sh = 1080u32;
        let frame = Arc::new(Frame {
            width: sw, height: sh, rgba: vec![120u8; (sw * sh * 4) as usize],
            seq: 1, generation: 1, at: std::time::Instant::now(),
        });
        let cam = Arc::new(Frame {
            width: 1280, height: 720, rgba: vec![200u8; (1280 * 720 * 4) as usize],
            seq: 1, generation: 1, at: std::time::Instant::now(),
        });
        let mut c = Composer::new();
        let scene = serde_json::json!({
            "theme": "dark",
            "resolution": {"w": 1080, "h": 1920},
            "items": [{
                "id": "bg", "type": "bg", "name": "Fundo",
                "x": 0, "y": 0, "w": 540, "h": 960, "visible": true,
                "bgGradient": "linear-gradient(135deg,#0f172a,#1d4ed8)",
                "mask": "none", "borderRadius": 0, "frame": "none"
            }, {
                "id": "cap", "type": "window", "name": "Jogo",
                "x": 0, "y": 100, "w": 540, "h": 304, "visible": true,
                "captureKey": "monitor:DP-2",
                "captureCrop": {"x": 0.04, "y": 0.02, "w": 0.74, "h": 0.74},
                "mask": "none", "borderRadius": 0, "frame": "none"
            }, {
                "id": "cam", "type": "cam", "name": "Webcam",
                "x": 320, "y": 600, "w": 180, "h": 150, "visible": true,
                "captureKey": "webcam:/dev/video0",
                "mask": "none", "borderRadius": 0, "frame": "none"
            }, {
                "id": "title", "type": "text", "name": "Título",
                "x": 20, "y": 40, "w": 500, "h": 44, "visible": true,
                "textContent": "Livecore V1.2 — 60 fps CFR",
                "mask": "none", "borderRadius": 0, "frame": "none",
                "textStyle": {"fontFamily": "DejaVu Sans", "fontSize": 22, "bold": true,
                    "color": "#ffffff", "shadowEnabled": true, "shadowBlur": 3,
                    "shadowOffsetX": 0, "shadowOffsetY": 2, "align": "center"}
            }, {
                "id": "audio", "type": "audio", "name": "Áudio",
                "x": 20, "y": 720, "w": 220, "h": 56, "visible": true,
                "waveformPeaks": [22, 48, 76, 38, 92, 65, 84, 30, 58, 95, 72, 44, 88, 60, 35, 79]
            }]
        });
        let lookup = |key: &str| -> Option<Arc<Frame>> {
            if key == "monitor:DP-2" {
                Some(frame.clone())
            } else {
                Some(cam.clone())
            }
        };
        // Aquecimento
        let _ = c.render(&scene, &lookup);
        let n = 20;
        let all_items = scene["items"].as_array().cloned().unwrap_or_default();
        for n in 1..=all_items.len() {
            let mut sc = scene.clone();
            sc["items"] = serde_json::json!(all_items[..n].to_vec());
            let _ = c.render(&sc, &lookup);
            let t = std::time::Instant::now();
            for _ in 0..10 {
                let _ = c.render(&sc, &lookup);
            }
            let dt = t.elapsed().as_secs_f64() * 1000.0 / 10.0;
            eprintln!("  {} itens ({}): {:.2} ms", n, all_items[n - 1].get("id").and_then(|v| v.as_str()).unwrap_or(""), dt);
        }
        let t0 = std::time::Instant::now();
        for _ in 0..n {
            let _ = c.render(&scene, &lookup);
        }
        let ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
        eprintln!("bench_capture_compose_1080p_to_vertical: {:.2} ms/frame", ms);
        let mut canvas_buf = vec![0u8; 1080 * 1920 * 4];
        let t1 = std::time::Instant::now();
        for _ in 0..n {
            blit_contain(
                &mut canvas_buf, 1080, 1920, (0.0, 200.0, 1080.0, 608.0),
                &frame.rgba, sw, sh, Some([0.04, 0.02, 0.74, 0.74]), true,
            );
        }
        eprintln!("  blit capture only: {:.2} ms", t1.elapsed().as_secs_f64() * 1000.0 / n as f64);
        let t2 = std::time::Instant::now();
        for _ in 0..n {
            let _ = c.render(&scene, &lookup);
        }
        eprintln!("  render total: {:.2} ms", t2.elapsed().as_secs_f64() * 1000.0 / n as f64);
    }

    #[test]
    fn font_families_resolve_all_basic_styles() {
        for fam in ["DejaVu Sans", "DejaVu Serif", "DejaVu Sans Mono", "Liberation Sans", "Noto Sans", "FreeSans"] {
            for (bold, italic) in [(false, false), (true, false), (false, true), (true, true)] {
                let path = resolve_font_path(fam, bold, italic);
                assert!(path.is_some(), "fonte ausente para {fam} bold={bold} italic={italic}");
                if let Some(p) = path {
                    let data = fs::read(&p).expect("ler ttf");
                    assert!(Font::from_bytes(data, FontSettings::default()).is_ok(), "ttf inválido: {p}");
                }
            }
        }
    }
}
