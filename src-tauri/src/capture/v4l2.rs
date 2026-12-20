// Livecore Studio V1.2 — captura de webcam V4L2 nativa (mmap + YUV/RGB/MJPG -> RGBA).
// Roda livre na taxa do dispositivo; o slot guarda apenas o último frame (latest wins).
//
// Formatos suportados:
//  - MJPG (convenção UVC)
//  - YUYV / UYVY (packed 4:2:2)
//  - YU12 (I420) / YV12 (planar 4:2:0) — usado pelo v4l2loopback / Camcore Virtual Cam
//  - NV12 / NV21 (semi-planar 4:2:0)
//  - RGB24 / BGR24

use super::{decode_jpeg, FrameSlot};
use serde_json::{json, Value};
use std::fs;
use std::io::ErrorKind;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;
use tauri::{AppHandle, Emitter};
use v4l::buffer::Type;
use v4l::io::mmap::Stream as MmapStream;
use v4l::io::traits::CaptureStream;
use v4l::prelude::*;
use v4l::video::Capture;
use v4l::FourCC;

pub const FMT_MJPG: [u8; 4] = *b"MJPG";
pub const FMT_JPEG: [u8; 4] = *b"JPEG";
pub const FMT_YUYV: [u8; 4] = *b"YUYV";
pub const FMT_UYVY: [u8; 4] = *b"UYVY";
pub const FMT_YU12: [u8; 4] = *b"YU12";
pub const FMT_YV12: [u8; 4] = *b"YV12";
pub const FMT_NV12: [u8; 4] = *b"NV12";
pub const FMT_NV21: [u8; 4] = *b"NV21";
pub const FMT_RGB3: [u8; 4] = *b"RGB3";
pub const FMT_BGR3: [u8; 4] = *b"BGR3";

fn is_supported(fourcc: FourCC) -> bool {
    matches!(
        &fourcc.repr,
        b"MJPG" | b"JPEG" | b"YUYV" | b"UYVY" | b"YU12" | b"YV12" | b"NV12" | b"NV21" | b"RGB3" | b"BGR3"
    )
}

fn fmt_name(fourcc: FourCC) -> String {
    match &fourcc.repr {
        b"YU12" => "YU12/I420".to_string(),
        b"YV12" => "YV12".to_string(),
        b"NV12" => "NV12".to_string(),
        b"NV21" => "NV21".to_string(),
        b"MJPG" | b"JPEG" => "MJPG".to_string(),
        _ => fourcc.to_string(),
    }
}

pub fn spawn(device: String, slot: Arc<FrameSlot>, stop: Arc<AtomicBool>, app: AppHandle, key: String) -> std::io::Result<JoinHandle<()>> {
    thread::Builder::new().name(format!("lc-webcam-{}", device)).spawn(move || {
        match run(&device, &slot, &stop) {
            Ok((w, h, fmt)) => {
                crate::util::log_line("webcam", &format!("{}: {}x{} {} (captura livre)", device, w, h, fmt));
                let _ = app.emit("webcam-status", json!({"device": device, "key": key, "ok": true, "width": w, "height": h, "format": fmt}));
            }
            Err(e) => {
                crate::util::log_line("webcam", &format!("{}: {}", device, e));
                let _ = app.emit("webcam-status", json!({"device": device, "key": key, "ok": false, "error": e}));
            }
        }
    })
}

fn run(device: &str, slot: &Arc<FrameSlot>, stop: &Arc<AtomicBool>) -> Result<(u32, u32, String), String> {
    let dev = Device::with_path(device).map_err(|e| format!("não foi possível abrir {}: {}", device, e))?;
    let cur = dev.format().map_err(|e| format!("formato indisponível: {}", e))?;
    let formats: Vec<FourCC> = dev.enum_formats().map(|v| v.into_iter().map(|d| d.fourcc).collect()).unwrap_or_default();
    let mut fmt = cur.clone();
    if !is_supported(cur.fourcc) || cur.width == 0 || cur.height == 0 {
        // Formato atual desconhecido: procura um dos suportados. Nunca troca o
        // formato quando o atual já é suportado (no v4l2loopback do Camcore a
        // troca quebra a escrita do cliente/produtor).
        let desired = [
            FourCC::new(&FMT_MJPG),
            FourCC::new(&FMT_YUYV),
            FourCC::new(&FMT_YU12),
            FourCC::new(&FMT_NV12),
            FourCC::new(&FMT_YV12),
            FourCC::new(&FMT_NV21),
            FourCC::new(&FMT_UYVY),
            FourCC::new(&FMT_RGB3),
            FourCC::new(&FMT_BGR3),
        ];
        let mut chosen = None;
        let mut sizes: Vec<(u32, u32)> = Vec::new();
        if cur.width > 0 && cur.height > 0 {
            sizes.push((cur.width, cur.height));
        }
        for s in [(1280u32, 720u32), (640, 480), (1920, 1080)] {
            if !sizes.contains(&s) {
                sizes.push(s);
            }
        }
        'outer: for want in desired {
            if !formats.is_empty() && !formats.iter().any(|f| *f == want) {
                continue;
            }
            for (wd, hg) in &sizes {
                let mut f = cur.clone();
                f.fourcc = want;
                f.width = *wd;
                f.height = *hg;
                if let Ok(applied) = dev.set_format(&f) {
                    if applied.width == *wd && applied.height == *hg && applied.fourcc == want {
                        chosen = Some(applied);
                        break 'outer;
                    }
                }
            }
        }
        fmt = chosen.ok_or_else(|| {
            let names: Vec<String> = formats.iter().map(|f| f.to_string()).collect();
            format!(
                "nenhum formato suportado (MJPG/YUYV/YU12/NV12/YV12/NV21/UYVY/RGB24/BGR24) aceito por {} (formato atual {:?}, formatos: {:?})",
                device, cur.fourcc.repr, names
            )
        })?;
    }
    let fourcc = fmt.fourcc;
    let (w, h) = (fmt.width, fmt.height);
    let fname = fmt_name(fourcc);
    let mut stream = MmapStream::with_buffers(&dev, Type::VideoCapture, 4).map_err(|e| format!("stream V4L2: {}", e))?;
    stream.set_timeout(Duration::from_millis(400));
    let mut frames: u64 = 0;
    loop {
        if stop.load(Ordering::Relaxed) {
            break;
        }
        match stream.next() {
            Ok((buf, meta)) => {
                let used = (meta.bytesused as usize).min(buf.len());
                // Para formatos compactados (MJPG), o buffer tem o tamanho cheio do
                // formato; os bytes válidos são os `bytesused`. Para os demais,
                // usa o buffer inteiro (o decodificador confere o mínimo necessário).
                let is_mjpeg = matches!(&fourcc.repr, b"MJPG" | b"JPEG");
                let data = if is_mjpeg && used > 0 { &buf[..used] } else { &buf[..] };
                match decode_frame(data, fourcc, w, h, fmt.stride) {
                    Ok((fw, fh, rgba)) => {
                        slot.publish(fw, fh, rgba, 1);
                        frames += 1;
                    }
                    Err(e) => {
                        if frames == 0 {
                            return Err(format!("frame inválido de {}: {}", device, e));
                        }
                        // Frame corrompido isolado: ignora e segue (latest wins).
                    }
                }
            }
            Err(e) => match e.kind() {
                ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted => continue,
                _ => return Err(format!("captura V4L2: {}", e)),
            },
        }
    }
    Ok((w, h, fname))
}

/* ========================================================================== */
/* Decodificação de formatos V4L2 -> RGBA8888                                 */
/* ========================================================================== */

#[inline]
fn clamp_u8(v: i32) -> u8 {
    if v < 0 {
        0
    } else if v > 255 {
        255
    } else {
        v as u8
    }
}

/// YUV (BT.601 limited range) -> RGB, mesma fórmula dos decodificadores YUV2RGB.
#[inline]
fn yuv_to_rgb(y: u8, u: u8, v: u8) -> (u8, u8, u8) {
    let c = y as i32 - 16;
    let d = u as i32 - 128;
    let e = v as i32 - 128;
    let r = clamp_u8((298 * c + 409 * e + 128) >> 8);
    let g = clamp_u8((298 * c - 100 * d - 208 * e + 128) >> 8);
    let b = clamp_u8((298 * c + 516 * d + 128) >> 8);
    (r, g, b)
}

pub fn decode_frame(buf: &[u8], fourcc: FourCC, w: u32, h: u32, stride: u32) -> Result<(u32, u32, Vec<u8>), String> {
    if w == 0 || h == 0 {
        return Err(format!("dimensões inválidas: {}x{}", w, h));
    }
    match &fourcc.repr {
        b"MJPG" | b"JPEG" => decode_jpeg(buf),
        b"YUYV" => yuyv_to_rgba_stride(buf, w, h, stride),
        b"UYVY" => uyvy_to_rgba(buf, w, h, stride),
        b"YU12" => yuv420_planar_to_rgba(buf, w, h, stride, false),
        b"YV12" => yuv420_planar_to_rgba(buf, w, h, stride, true),
        b"NV12" => nv12_to_rgba(buf, w, h, stride, false),
        b"NV21" => nv12_to_rgba(buf, w, h, stride, true),
        b"RGB3" => rgb24_to_rgba(buf, w, h, stride, false),
        b"BGR3" => rgb24_to_rgba(buf, w, h, stride, true),
        _ => Err(format!("formato {} não suportado pelo motor nativo", fourcc)),
    }
}

/// YUYV (YUY2) empacotado -> RGBA8888 (stride em bytes, 0 = w*2).
pub fn yuyv_to_rgba(buf: &[u8], w: u32, h: u32) -> Result<(u32, u32, Vec<u8>), String> {
    yuyv_to_rgba_stride(buf, w, h, 0)
}

fn yuyv_to_rgba_stride(buf: &[u8], w: u32, h: u32, stride: u32) -> Result<(u32, u32, Vec<u8>), String> {
    packed422_to_rgba(buf, w, h, stride, false)
}

fn uyvy_to_rgba(buf: &[u8], w: u32, h: u32, stride: u32) -> Result<(u32, u32, Vec<u8>), String> {
    packed422_to_rgba(buf, w, h, stride, true)
}

/// YUYV (UYVY=false: Y0 U Y1 V) ou UYVY (true: U Y0 V Y1) -> RGBA.
fn packed422_to_rgba(buf: &[u8], w: u32, h: u32, stride: u32, uyvy: bool) -> Result<(u32, u32, Vec<u8>), String> {
    let (wu, hu) = (w as usize, h as usize);
    let row_bytes = wu * 2;
    let row_stride = if (stride as usize) >= row_bytes { stride as usize } else { row_bytes };
    if buf.len() < row_stride * hu {
        return Err(format!("buffer 4:2:2 curto: {} < {}", buf.len(), row_stride * hu));
    }
    let mut out = vec![0xFFu8; wu * hu * 4];
    for row in 0..hu {
        let src = &buf[row * row_stride..row * row_stride + row_bytes];
        let dst_row = row * wu * 4;
        let mut x = 0;
        while x < wu {
            let base = (x / 2) * 4;
            let (y0, u, y1, v) = if uyvy {
                (src[base + 1], src[base], src[base + 3], src[base + 2])
            } else {
                (src[base], src[base + 1], src[base + 2], src[base + 3])
            };
            let (r, g, b) = yuv_to_rgb(y0, u, v);
            let o = dst_row + x * 4;
            out[o] = r;
            out[o + 1] = g;
            out[o + 2] = b;
            if x + 1 < wu {
                let (r, g, b) = yuv_to_rgb(y1, u, v);
                let o = o + 4;
                out[o] = r;
                out[o + 1] = g;
                out[o + 2] = b;
            }
            x += 2;
        }
    }
    Ok((w, h, out))
}

/// YU12/I420 (swap_uv=false: Y U V) ou YV12 (swap_uv=true: Y V U) -> RGBA.
fn yuv420_planar_to_rgba(buf: &[u8], w: u32, h: u32, stride: u32, swap_uv: bool) -> Result<(u32, u32, Vec<u8>), String> {
    let (wu, hu) = (w as usize, h as usize);
    let y_stride = if (stride as usize) >= wu { stride as usize } else { wu };
    let ch = (hu + 1) / 2;
    let c_stride = (y_stride + 1) / 2;
    let y_size = y_stride * hu;
    let c_size = c_stride * ch;
    let need = y_size + 2 * c_size;
    if buf.len() < need {
        return Err(format!("buffer YUV420 planar curto: {} < {} ({}x{} stride {})", buf.len(), need, wu, hu, y_stride));
    }
    let (u_plane, v_plane) = if swap_uv {
        (&buf[y_size + c_size..y_size + 2 * c_size], &buf[y_size..y_size + c_size])
    } else {
        (&buf[y_size..y_size + c_size], &buf[y_size + c_size..y_size + 2 * c_size])
    };
    let y_plane = &buf[..y_size];
    let mut out = vec![0xFFu8; wu * hu * 4];
    for row in 0..hu {
        let y_row = &y_plane[row * y_stride..row * y_stride + wu];
        let c_row = (row / 2) * c_stride;
        let dst_row = row * wu * 4;
        for col in 0..wu {
            let ci = c_row + col / 2;
            let (r, g, b) = yuv_to_rgb(y_row[col], u_plane[ci], v_plane[ci]);
            let o = dst_row + col * 4;
            out[o] = r;
            out[o + 1] = g;
            out[o + 2] = b;
        }
    }
    Ok((w, h, out))
}

/// NV12 (swap_uv=false: Y + UV) ou NV21 (shift_uv=true: Y + VU) -> RGBA.
fn nv12_to_rgba(buf: &[u8], w: u32, h: u32, stride: u32, swap_uv: bool) -> Result<(u32, u32, Vec<u8>), String> {
    let (wu, hu) = (w as usize, h as usize);
    let y_stride = if (stride as usize) >= wu { stride as usize } else { wu };
    let ch = (hu + 1) / 2;
    let y_size = y_stride * hu;
    let uv_stride = y_stride;
    let need = y_size + uv_stride * ch;
    if buf.len() < need {
        return Err(format!("buffer NV12/NV21 curto: {} < {} ({}x{} stride {})", buf.len(), need, wu, hu, y_stride));
    }
    let y_plane = &buf[..y_size];
    let uv_plane = &buf[y_size..y_size + uv_stride * ch];
    let mut out = vec![0xFFu8; wu * hu * 4];
    for row in 0..hu {
        let y_row = &y_plane[row * y_stride..row * y_stride + wu];
        let uv_row = (row / 2) * uv_stride;
        let dst_row = row * wu * 4;
        for col in 0..wu {
            let ci = uv_row + (col / 2) * 2;
            let (u, v) = if swap_uv {
                (uv_plane[ci + 1], uv_plane[ci])
            } else {
                (uv_plane[ci], uv_plane[ci + 1])
            };
            let (r, g, b) = yuv_to_rgb(y_row[col], u, v);
            let o = dst_row + col * 4;
            out[o] = r;
            out[o + 1] = g;
            out[o + 2] = b;
        }
    }
    Ok((w, h, out))
}

fn rgb24_to_rgba(buf: &[u8], w: u32, h: u32, stride: u32, bgr: bool) -> Result<(u32, u32, Vec<u8>), String> {
    let (wu, hu) = (w as usize, h as usize);
    let row_bytes = wu * 3;
    let row_stride = if (stride as usize) >= row_bytes { stride as usize } else { row_bytes };
    if buf.len() < row_stride * hu {
        return Err(format!("buffer RGB24 curto: {} < {}", buf.len(), row_stride * hu));
    }
    let mut out = vec![0xFFu8; wu * hu * 4];
    for row in 0..hu {
        let src_row = &buf[row * row_stride..row * row_stride + row_bytes];
        let dst_row = row * wu * 4;
        for col in 0..wu {
            let s = col * 3;
            let o = dst_row + col * 4;
            if bgr {
                out[o] = src_row[s + 2];
                out[o + 1] = src_row[s + 1];
                out[o + 2] = src_row[s];
            } else {
                out[o] = src_row[s];
                out[o + 1] = src_row[s + 1];
                out[o + 2] = src_row[s + 2];
            }
        }
    }
    Ok((w, h, out))
}

/// Lista câmeras V4L2 (mesmo formato do `hardware:detect` do V1.1).
pub fn list_cameras() -> Vec<Value> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir("/sys/class/video4linux") else { return out };
    let mut names: Vec<String> = rd
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .filter(|n| n.starts_with("video"))
        .collect();
    names.sort();
    for d in names {
        let name = fs::read_to_string(format!("/sys/class/video4linux/{}/name", d))
            .map(|s| s.trim().to_string())
            .ok()
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| d.clone());
        let vendor = if name.to_lowercase().contains("camcore") { "camcore" } else { "" };
        out.push(json!({
            "id": format!("/dev/{}", d),
            "label": format!("{} ({})", name, d),
            "kind": "videoinput",
            "vendor": vendor
        }));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yu12_solid_color_decodes_to_rgba() {
        // 2x2: Y=81 (cinza claro), U=V=90 (RGB ~ 54?); só valida tamanho e canais.
        let w = 2u32;
        let h = 2u32;
        let buf = vec![81u8, 81, 81, 81, 90, 90];
        let (fw, fh, rgba) = yuv420_planar_to_rgba(&buf, w, h, 2, false).unwrap();
        assert_eq!((fw, fh), (2, 2));
        assert_eq!(rgba.len(), 16);
        for px in rgba.chunks_exact(4) {
            assert_eq!(px[3], 255);
            // pixels da mesma linha/croma devem ser idênticos
        }
        assert_eq!(rgba[0..3], rgba[4..7]);
    }

    #[test]
    fn yu12_red_grid_matches_yuv_formula() {
        // 2x2 YU12: Y=81, U=90, V=240 => R alto, G baixo, B baixo.
        let buf = vec![81u8, 81, 81, 81, 90, 240];
        let (_, _, rgba) = yuv420_planar_to_rgba(&buf, 2, 2, 0, false).unwrap();
        // V=240 => E=112; R=(298*65+409*112+128)>>8 = (19370+45808+128)>>8 = 255
        assert_eq!(rgba[0], 255);
        assert!(rgba[2] < 140);
    }

    #[test]
    fn nv12_and_nv21_swap_chroma() {
        let mut nv12 = vec![81u8; 4];
        nv12.extend_from_slice(&[90, 240]); // 2x2: 1 par UV
        let (_, _, rgba12) = nv12_to_rgba(&nv12, 2, 2, 2, false).unwrap();
        let (_, _, rgba21) = nv12_to_rgba(&nv12, 2, 2, 2, true).unwrap();
        assert_ne!(rgba12[0..3], rgba21[0..3]);
        assert_eq!(rgba12.len(), 16);
    }

    #[test]
    fn yuyv_and_uyvy_match_for_gray() {
        // U=V=128 => sem croma; Y=81 => RGB cinza (~59)
        let yuyv = vec![81u8, 128, 81, 128, 81, 128, 81, 128];
        let uyvy = vec![128u8, 81, 128, 81, 128, 81, 128, 81];
        let (_, _, a) = yuyv_to_rgba(&yuyv, 4, 1).unwrap();
        let (_, _, b) = uyvy_to_rgba(&uyvy, 4, 1, 0).unwrap();
        assert_eq!(a, b);
        let (_, _, c) = packed422_to_rgba(&yuyv, 4, 1, 0, false).unwrap();
        assert_eq!(a, c);
    }

    #[test]
    fn yu12_with_stride_padding() {
        // 2x2 com stride 4 (2 bytes de padding por linha de Y).
        let buf = vec![
            81, 81, 0, 0,
            81, 81, 0, 0,
            90, 90, // cromas 2x1 com stride 2
            240, 240,
        ];
        let (_, _, rgba) = yuv420_planar_to_rgba(&buf, 2, 2, 4, false).unwrap();
        assert_eq!(rgba.len(), 16);
        assert_eq!(rgba[0], 255);
    }

    #[test]
    fn rgb24_and_bgr24() {
        let rgb = vec![10u8, 20, 30, 40, 50, 60];
        let (_, _, a) = rgb24_to_rgba(&rgb, 2, 1, 0, false).unwrap();
        assert_eq!(&a[0..3], &[10, 20, 30]);
        assert_eq!(&a[4..7], &[40, 50, 60]);
        let (_, _, b) = rgb24_to_rgba(&rgb, 2, 1, 0, true).unwrap();
        assert_eq!(&b[0..3], &[30, 20, 10]);
    }

    /// Teste de hardware real: abre /dev/video10 (ou LIVECORE_TEST_WEBCAM) e lê 1 frame.
    /// Rodar com: cargo test --release --lib live_v4l2_device -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_v4l2_device() {
        let device = std::env::var("LIVECORE_TEST_WEBCAM").unwrap_or_else(|_| "/dev/video10".to_string());
        let dev = Device::with_path(&device).expect("abrir device");
        let fmt = dev.format().expect("formato");
        println!("device={} formato={} {}x{} stride={}", device, fmt_name(fmt.fourcc), fmt.width, fmt.height, fmt.stride);
        if !is_supported(fmt.fourcc) {
            // tenta negociar
            let mut f = fmt.clone();
            f.fourcc = FourCC::new(&FMT_YU12);
            let applied = dev.set_format(&f).expect("set_format YU12");
            println!("aplicado={} {}x{}", fmt_name(applied.fourcc), applied.width, applied.height);
        }
        let fmt = dev.format().unwrap();
        let mut stream = MmapStream::with_buffers(&dev, Type::VideoCapture, 4).expect("stream");
        stream.set_timeout(Duration::from_millis(2000));
        for _ in 0..5 {
            let (buf, meta) = stream.next().expect("frame");
            let used = (meta.bytesused as usize).min(buf.len());
            let is_mjpeg = matches!(&fmt.fourcc.repr, b"MJPG" | b"JPEG");
            let data = if is_mjpeg && used > 0 { &buf[..used] } else { &buf[..] };
            match decode_frame(data, fmt.fourcc, fmt.width, fmt.height, fmt.stride) {
                Ok((w, h, rgba)) => {
                    let n = (w * h) as usize;
                    let mut min = 255u8;
                    let mut max = 0u8;
                    let mut sum = 0u64;
                    for px in rgba.chunks_exact(4) {
                        let l = ((px[0] as u32 + px[1] as u32 + px[2] as u32) / 3) as u8;
                        min = min.min(l);
                        max = max.max(l);
                        sum += l as u64;
                    }
                    println!(
                        "frame OK {}x{} {} rgba={} bytes bytesused={} lum min={} max={} avg={:.1}",
                        w, h, fmt_name(fmt.fourcc), rgba.len(), used, min, max, sum as f64 / n as f64
                    );
                    return;
                }
                Err(e) => println!("decode falhou: {}", e),
            }
        }
        panic!("nenhum frame decodificou");
    }
}
