mod audio;
mod audio_ui;
mod capture;
mod engine;
mod fx_ui;
mod sysopt;

use gtk::prelude::*;
use gtk::{cairo, gdk, gio, glib, Orientation::{Horizontal as H, Vertical as V}};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    process::Command,
    rc::Rc,
    sync::{atomic::Ordering, Arc},
    time::{Duration, Instant},
};

// Tema escuro: todos os fundos em preto e os botões em cinza escuro.
const DARK: &str = "@define-color bg #000000; @define-color panel #000000; @define-color alt #000000;
@define-color elev #2b2e34; @define-color hover #3b3f47; @define-color line #3a3d44;
@define-color stage #000000; @define-color fg #f1f3f5; @define-color dim #9aa3b2;
@define-color accent #e05a47;";
// Tema claro: todos os fundos no cinza claro atual e os botões em cinza quase branco.
const LIGHT: &str = "@define-color bg #eef1f5; @define-color panel #eef1f5; @define-color alt #eef1f5;
@define-color elev #f8f9fb; @define-color hover #ffffff; @define-color line #cfd6e0;
@define-color stage #eef1f5; @define-color fg #181c22; @define-color dim #4c5666;
@define-color accent #e05a47;";

// Cor de destaque padrão do tema (contorno de hover/seleção), também usada no canvas.
const ACCENT: (f64, f64, f64) = (0.878, 0.353, 0.278);

const ACCENT_CHOICES: [(&str, &str, &str); 7] = [
    ("#e05a47", "Coral (padrão)", "Coral (default)"),
    ("#2563eb", "Azul", "Blue"),
    ("#10b981", "Verde", "Green"),
    ("#8b5cf6", "Violeta", "Violet"),
    ("#f59e0b", "Âmbar", "Amber"),
    ("#f472b6", "Rosa", "Pink"),
    ("#38bdf8", "Ciano", "Cyan"),
];

const FONT_CHOICES: [(&str, &str); 3] = [
    ("Inter", "\"Inter\", \"Ubuntu\", sans-serif"),
    ("Ubuntu", "\"Ubuntu\", \"Inter\", sans-serif"),
    ("JetBrains Mono", "\"JetBrains Mono\", monospace"),
];

const SCALES: [u32; 5] = [80, 90, 100, 115, 130];

fn parse_hex(hex: &str) -> Option<(f64, f64, f64)> {
    let h = hex.trim().trim_start_matches('#');
    if h.len() != 6 || !h.chars().all(|c| c.is_ascii_hexdigit()) { return None; }
    let r = u8::from_str_radix(&h[0..2], 16).ok()? as f64 / 255.0;
    let g = u8::from_str_radix(&h[2..4], 16).ok()? as f64 / 255.0;
    let b = u8::from_str_radix(&h[4..6], 16).ok()? as f64 / 255.0;
    Some((r, g, b))
}

const LIVE_PLATFORMS: [&str; 12] = [
    "YouTube", "Twitch", "Kick", "TikTok", "Instagram", "X", "RTMP/SRT Personalizado",
    "Restream", "Meta/Instagram", "Facebook", "Discord", "RTMP Personalizado",
];

const FPS_VALUES: [u32; 6] = [15, 24, 25, 30, 50, 60];

/// Bitrates de vídeo padrão (kbps): degraus limpos de 1000 entre 1000 e
/// 25000, cobrindo 2000/4000/6000/8000/10000... sem valores quebrados.
const VIDEO_BITRATE_OPTIONS: [u32; 25] = [
    1_000, 2_000, 3_000, 4_000, 5_000, 6_000, 7_000, 8_000, 9_000, 10_000,
    11_000, 12_000, 13_000, 14_000, 15_000, 16_000, 17_000, 18_000, 19_000, 20_000,
    21_000, 22_000, 23_000, 24_000, 25_000,
];

/// Bitrates de áudio padrão da indústria (kbps): 32, 64, 96, 128, 160,
/// 192, 256 e 320 (AAC/MP3/Opus).
const AUDIO_BITRATE_OPTIONS: [u32; 8] = [32, 64, 96, 128, 160, 192, 256, 320];

/// Bitrates de áudio aceites na live (inclui Opus acima de 320 kbps).
const LIVE_AUDIO_BITRATE_OPTIONS: [u32; 10] =
    [32, 64, 96, 128, 160, 192, 256, 320, 384, 512];

/// Taxas de amostragem padrão da indústria (Hz).
const AUDIO_SAMPLE_RATE_OPTIONS: [u32; 12] = [
    8_000, 11_025, 16_000, 22_050, 24_000, 32_000, 44_100, 48_000, 88_200, 96_000, 176_400,
    192_000,
];

/// Atraso entre tentativas de reconexão (segundos).
const RECONNECT_DELAY_OPTIONS: [u32; 8] = [1, 2, 3, 5, 10, 15, 20, 30];

/// Número máximo de tentativas de reconexão.
const RECONNECT_ATTEMPTS_OPTIONS: [u32; 7] = [1, 2, 3, 5, 10, 15, 20];

/// Intervalo de keyframe (GOP) em segundos: valores comerciais usuais.
const GOP_SECONDS_OPTIONS: [u32; 8] = [1, 2, 3, 4, 5, 6, 8, 10];

/// Stream Delay padrão (segundos) de 0 a 300.
const STREAM_DELAY_OPTIONS: [u32; 16] = [
    0, 1, 2, 3, 5, 10, 15, 20, 30, 45, 60, 90, 120, 180, 240, 300,
];

/// Níveis padronizados de CQ/CRF (0 = sem perdas; 18–24 = equilíbrio usual).
const CQ_CRF_OPTIONS: [u32; 15] = [
    0, 10, 15, 18, 20, 22, 23, 24, 26, 28, 30, 35, 40, 45, 51,
];

/// Qualidade JPEG do preview em degraus de 5%.
const JPEG_QUALITY_OPTIONS: [u32; 12] = [40, 45, 50, 55, 60, 65, 70, 75, 80, 85, 90, 95];

/// Índice do preset mais próximo de `value` (para carregar/escrever sliders
/// discretos e normalizar definições antigas com valores quebrados).
fn option_index(options: &[u32], value: f64) -> usize {
    if options.is_empty() {
        return 0;
    }
    let mut best = 0usize;
    let mut best_diff = f64::INFINITY;
    for (i, &v) in options.iter().enumerate() {
        let d = (v as f64 - value).abs();
        if d < best_diff {
            best_diff = d;
            best = i;
        }
    }
    best
}

/// Índice a partir do valor de um GtkScale discreto (0..=len-1).
fn option_index_from_scale(options: &[u32], value: f64) -> usize {
    if options.is_empty() {
        return 0;
    }
    let last = options.len() - 1;
    (value.round().max(0.0) as usize).min(last)
}

/// Valor real correspondente ao índice atual de um slider discreto.
fn option_value(options: &[u32], value: f64) -> u32 {
    if options.is_empty() {
        return 0;
    }
    options[option_index_from_scale(options, value)]
}

/// Aproxima `value` ao preset mais próximo de `options`.
fn snap_option(options: &[u32], value: u32) -> u32 {
    if options.is_empty() {
        return value;
    }
    options[option_index(options, value as f64)]
}

/// SpinButton cujo ajustamento é um índice em `options` (0..len-1) mas que
/// mostra e aceita o valor real da lista (ex.: 48000 Hz, 192 kbps).
fn option_spin_button(adj: &gtk::Adjustment, options: &'static [u32]) -> gtk::SpinButton {
    let spin = gtk::SpinButton::new(Some(adj), 1.0, 0);
    spin.set_numeric(true);
    spin.set_width_chars(8);
    let adj_out = adj.clone();
    spin.connect_output(move |s| {
        let idx = option_index_from_scale(options, adj_out.value());
        let val = options.get(idx).copied().unwrap_or(0);
        s.set_text(&val.to_string());
        glib::Propagation::Stop
    });
    spin.connect_input(move |s| {
        let parsed = s.text().trim().parse::<f64>().ok()?;
        if !parsed.is_finite() {
            return None;
        }
        Some(Ok(option_index(options, parsed) as f64))
    });
    spin
}

fn json_text(v: &serde_json::Value, key: &str) -> Option<String> {
    match v.get(key)? {
        serde_json::Value::String(s) => Some(s.trim().to_string()),
        serde_json::Value::Number(n) => Some(n.to_string()),
        serde_json::Value::Bool(b) => Some(b.to_string()),
        _ => None,
    }
}

fn json_bool(v: &serde_json::Value, key: &str) -> Option<bool> {
    match v.get(key)? {
        serde_json::Value::Bool(b) => Some(*b),
        serde_json::Value::String(s) => match s.trim().to_lowercase().as_str() {
            "true" | "1" | "sim" | "yes" => Some(true),
            "false" | "0" | "nao" | "não" | "no" => Some(false),
            _ => None,
        },
        serde_json::Value::Number(n) => n.as_f64().map(|x| x != 0.0),
        _ => None,
    }
}

fn json_i32(v: &serde_json::Value, key: &str) -> Option<i32> {
    if let Some(n) = v.get(key).and_then(|x| x.as_f64()) {
        if n.is_finite() {
            return Some(n.round() as i32);
        }
    }
    if let Some(t) = v.get(key).and_then(|x| x.as_str()) {
        if let Ok(n) = t.trim().parse::<f64>() {
            if n.is_finite() {
                return Some(n.round() as i32);
            }
        }
    }
    None
}

fn json_f64(v: &serde_json::Value, key: &str) -> Option<f64> {
    match v.get(key)? {
        serde_json::Value::Number(n) => n.as_f64(),
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok(),
        _ => None,
    }
}

fn read_u32(v: &serde_json::Value, key: &str, lo: u32, hi: u32, default: u32) -> u32 {
    match json_f64(v, key) {
        Some(n) if n.is_finite() => n.round().clamp(lo as f64, hi as f64) as u32,
        _ => default,
    }
}

fn live_pick(raw: &str, allowed: &[&str], default: &str) -> String {
    let low = raw.trim().to_lowercase();
    if allowed.contains(&low.as_str()) { low } else { default.to_string() }
}

fn normalize_res(raw: &str) -> Option<String> {
    let s = raw.trim().to_lowercase().replace('×', "x");
    let mut parts = s.split('x');
    let w: f64 = parts.next()?.trim().parse().ok()?;
    let h: f64 = parts.next()?.trim().parse().ok()?;
    if parts.next().is_some() || !w.is_finite() || !h.is_finite() { return None; }
    let w = (w.round() as i64).clamp(320, 3840) & !1;
    let h = (h.round() as i64).clamp(240, 2160) & !1;
    Some(format!("{}x{}", w, h))
}

/// Proporção (largura/altura) de uma resolução de canvas, com fallback 16:9.
fn canvas_aspect(canvas: &str) -> f64 {
    let mut parts = canvas.trim().trim_end_matches(|c: char| !c.is_ascii_digit()).split('x');
    let w = parts.next().and_then(|s| s.trim().parse::<f64>().ok()).unwrap_or(0.0);
    let h = parts.next().and_then(|s| s.trim().parse::<f64>().ok()).unwrap_or(0.0);
    if w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite() {
        (w / h).clamp(0.25, 4.0)
    } else {
        16.0 / 9.0
    }
}

#[derive(Clone, Debug, PartialEq)]
struct LiveSettings {
    platform: String,
    server_url: String,
    stream_key: String,
    protocol: String,
    auto_reconnect: bool,
    reconnect_delay_seconds: u32,
    reconnect_max_attempts: u32,
    encoder: String,
    codec: String,
    nvenc_preset: String,
    x264_preset: String,
    rate_control: String,
    bitrate_kbps: u32,
    gop_seconds: u32,
    profile: String,
    tuning: String,
    canvas: String,
    scale: String,
    downscale_filter: String,
    fps: u32,
    color_format: String,
    color_space: String,
    color_range: String,
    sample_rate: u32,
    channels: u32,
    audio_codec: String,
    audio_bitrate_kbps: u32,
    mic_device_id: String,
    desktop_device_id: String,
    monitor_output_id: String,
    dynamic_bitrate: bool,
    network_interface: String,
    bind_address: String,
    stream_delay_seconds: u32,
    record_simultaneous: bool,
    record_mode: String,
    /// Backend de captura de tela: auto (Portal em Wayland, X11 em X11),
    /// portal (ScreenCast/PipeWire) ou x11 (x11grab).
    capture_backend: String,
}

impl Default for LiveSettings {
    fn default() -> Self {
        Self {
            platform: "YouTube".into(),
            server_url: String::new(),
            stream_key: String::new(),
            protocol: "rtmp".into(),
            auto_reconnect: true,
            reconnect_delay_seconds: 2,
            reconnect_max_attempts: 3,
            encoder: "auto".into(),
            codec: "h264".into(),
            nvenc_preset: "p4".into(),
            x264_preset: "veryfast".into(),
            rate_control: "cbr".into(),
            bitrate_kbps: 6000,
            gop_seconds: 2,
            profile: "high".into(),
            tuning: "ll".into(),
            canvas: "1920x1080".into(),
            scale: "native".into(),
            downscale_filter: "bilinear".into(),
            fps: 60,
            color_format: "nv12".into(),
            color_space: "bt709".into(),
            color_range: "tv".into(),
            sample_rate: 48000,
            channels: 2,
            audio_codec: "aac".into(),
            audio_bitrate_kbps: 160,
            mic_device_id: String::new(),
            desktop_device_id: "@DEFAULT_MONITOR@".into(),
            monitor_output_id: "default".into(),
            dynamic_bitrate: false,
            network_interface: String::new(),
            bind_address: String::new(),
            stream_delay_seconds: 0,
            record_simultaneous: false,
            record_mode: "same_as_live".into(),
            capture_backend: "auto".into(),
        }
    }
}

impl LiveSettings {
    fn normalize(&mut self) {
        let platform = self.platform.trim();
        self.platform = if LIVE_PLATFORMS.contains(&platform) { platform.to_string() } else { "YouTube".into() };
        self.server_url = self.server_url.trim().to_string();
        self.stream_key = self.stream_key.trim().to_string();
        self.protocol = live_pick(&self.protocol, &["rtmp", "rtmps", "srt", "whip"], "rtmp");
        self.reconnect_delay_seconds = snap_option(&RECONNECT_DELAY_OPTIONS, self.reconnect_delay_seconds);
        self.reconnect_max_attempts = snap_option(&RECONNECT_ATTEMPTS_OPTIONS, self.reconnect_max_attempts);
        self.encoder = live_pick(&self.encoder, &["auto", "nvenc", "amf", "quicksync", "vaapi", "mediacodec", "x264"], "auto");
        self.codec = live_pick(&self.codec, &["h264", "hevc", "av1"], "h264");
        self.nvenc_preset = live_pick(&self.nvenc_preset, &["p1", "p2", "p3", "p4", "p5", "p6", "p7"], "p4");
        self.x264_preset = live_pick(
            &self.x264_preset,
            &["ultrafast", "superfast", "veryfast", "faster", "fast", "medium", "slow", "slower", "veryslow"],
            "veryfast",
        );
        self.rate_control = live_pick(&self.rate_control, &["cbr", "vbr"], "cbr");
        self.bitrate_kbps = snap_option(&VIDEO_BITRATE_OPTIONS, self.bitrate_kbps);
        self.gop_seconds = snap_option(&GOP_SECONDS_OPTIONS, self.gop_seconds);
        self.profile = live_pick(&self.profile, &["baseline", "main", "high"], "high");
        self.tuning = live_pick(&self.tuning, &["hq", "ll", "ull"], "ll");
        self.canvas = normalize_res(&self.canvas).unwrap_or_else(|| "1920x1080".into());
        let sc = self.scale.trim().to_lowercase();
        self.scale = if sc == "native" { "native".into() } else { normalize_res(&sc).unwrap_or_else(|| "native".into()) };
        self.downscale_filter = live_pick(&self.downscale_filter, &["bilinear", "bicubic", "lanczos"], "bilinear");
        self.fps = snap_option(&FPS_VALUES, self.fps);
        self.color_format = live_pick(&self.color_format, &["nv12", "i420"], "nv12");
        self.color_space = live_pick(&self.color_space, &["bt709", "bt601", "bt2020"], "bt709");
        let cr = self.color_range.trim().to_lowercase();
        self.color_range = if matches!(cr.as_str(), "full" | "pc" | "completa") { "full".into() } else { "tv".into() };
        if self.sample_rate != 44100 { self.sample_rate = 48000; }
        if !matches!(self.channels, 1 | 2 | 6) { self.channels = 2; }
        self.audio_codec = live_pick(&self.audio_codec, &["aac", "opus"], "aac");
        self.audio_bitrate_kbps = snap_option(&LIVE_AUDIO_BITRATE_OPTIONS, self.audio_bitrate_kbps);
        self.mic_device_id = self.mic_device_id.trim().to_string();
        self.desktop_device_id = self.desktop_device_id.trim().to_string();
        if self.desktop_device_id.is_empty() { self.desktop_device_id = "@DEFAULT_MONITOR@".into(); }
        self.monitor_output_id = self.monitor_output_id.trim().to_string();
        if self.monitor_output_id.is_empty() { self.monitor_output_id = "default".into(); }
        self.network_interface = self.network_interface.trim().to_string();
        self.bind_address = self.bind_address.trim().to_string();
        self.stream_delay_seconds = snap_option(&STREAM_DELAY_OPTIONS, self.stream_delay_seconds);
        self.record_mode = live_pick(&self.record_mode, &["same_as_live", "higher_quality", "same_as_record"], "same_as_live");
        self.capture_backend = live_pick(&self.capture_backend, &["auto", "portal", "x11"], "auto");
    }

    fn from_root(root: &serde_json::Value) -> Self {
        let mut s = Self::default();
        if let Some(lv) = root.get("liveSettings") {
            if lv.is_object() {
                if let Some(x) = json_text(lv, "platform") { s.platform = x; }
                if let Some(x) = json_text(lv, "serverUrl") { s.server_url = x; }
                if let Some(x) = json_text(lv, "streamKey") { s.stream_key = x; }
                if let Some(x) = json_text(lv, "protocol") { s.protocol = x; }
                if let Some(x) = json_bool(lv, "autoReconnect") { s.auto_reconnect = x; }
                s.reconnect_delay_seconds = read_u32(lv, "reconnectDelaySeconds", 1, 30, s.reconnect_delay_seconds);
                s.reconnect_max_attempts = read_u32(lv, "reconnectMaxAttempts", 1, 20, s.reconnect_max_attempts);
                if let Some(x) = json_text(lv, "encoder") { s.encoder = x; }
                if let Some(x) = json_text(lv, "codec") { s.codec = x; }
                if let Some(x) = json_text(lv, "nvencPreset") { s.nvenc_preset = x; }
                if let Some(x) = json_text(lv, "x264Preset") { s.x264_preset = x; }
                if let Some(x) = json_text(lv, "rateControl") { s.rate_control = x; }
                s.bitrate_kbps = read_u32(lv, "bitrateKbps", 1_000, 25_000, s.bitrate_kbps);
                s.gop_seconds = read_u32(lv, "gopSeconds", 1, 10, s.gop_seconds);
                if let Some(x) = json_text(lv, "profile") { s.profile = x; }
                if let Some(x) = json_text(lv, "tuning") { s.tuning = x; }
                if let Some(x) = json_text(lv, "canvas") { s.canvas = x; }
                if let Some(x) = json_text(lv, "scale") { s.scale = x; }
                if let Some(x) = json_text(lv, "downscaleFilter") { s.downscale_filter = x; }
                if let Some(n) = json_f64(lv, "fps") { s.fps = n.round().max(0.0) as u32; }
                if let Some(x) = json_text(lv, "colorFormat") { s.color_format = x; }
                if let Some(x) = json_text(lv, "colorSpace") { s.color_space = x; }
                if let Some(x) = json_text(lv, "colorRange") { s.color_range = x; }
                if let Some(n) = json_f64(lv, "sampleRate") { s.sample_rate = n.round().max(0.0) as u32; }
                if let Some(n) = json_f64(lv, "channels") { s.channels = n.round().max(0.0) as u32; }
                if let Some(x) = json_text(lv, "audioCodec") { s.audio_codec = x; }
                s.audio_bitrate_kbps = read_u32(lv, "audioBitrateKbps", 32, 512, s.audio_bitrate_kbps);
                if let Some(x) = json_text(lv, "micDeviceId") { s.mic_device_id = x; }
                if let Some(x) = json_text(lv, "desktopDeviceId") { s.desktop_device_id = x; }
                if let Some(x) = json_text(lv, "monitorOutputId") { s.monitor_output_id = x; }
                if let Some(x) = json_bool(lv, "dynamicBitrate") { s.dynamic_bitrate = x; }
                if let Some(x) = json_text(lv, "networkInterface") { s.network_interface = x; }
                if let Some(x) = json_text(lv, "bindAddress") { s.bind_address = x; }
                s.stream_delay_seconds = read_u32(lv, "streamDelaySeconds", 0, 300, s.stream_delay_seconds);
                if let Some(x) = json_bool(lv, "recordSimultaneous") { s.record_simultaneous = x; }
                if let Some(x) = json_text(lv, "recordMode") { s.record_mode = x; }
                if let Some(x) = json_text(lv, "captureBackend") { s.capture_backend = x; }
            }
        }
        // Compatibilidade com o formato antigo: algumas chaves ficavam na raiz.
        if let Some(x) = json_text(root, "platform") { if !x.is_empty() { s.platform = x; } }
        if let Some(x) = json_text(root, "rtmpUrl") { if !x.is_empty() { s.server_url = x; } }
        if let Some(x) = json_text(root, "streamKey") { if !x.is_empty() { s.stream_key = x; } }
        s.normalize();
        s
    }

    fn write_json(&self, root: &mut serde_json::Value) {
        let Some(obj) = root.as_object_mut() else { return; };
        let mut lv = match obj.get("liveSettings") {
            Some(serde_json::Value::Object(m)) => m.clone(),
            _ => serde_json::Map::new(),
        };
        lv.insert("platform".into(), serde_json::json!(self.platform));
        lv.insert("serverUrl".into(), serde_json::json!(self.server_url));
        lv.insert("streamKey".into(), serde_json::json!(self.stream_key));
        lv.insert("protocol".into(), serde_json::json!(self.protocol));
        lv.insert("autoReconnect".into(), serde_json::json!(self.auto_reconnect));
        lv.insert("reconnectDelaySeconds".into(), serde_json::json!(self.reconnect_delay_seconds));
        lv.insert("reconnectMaxAttempts".into(), serde_json::json!(self.reconnect_max_attempts));
        lv.insert("encoder".into(), serde_json::json!(self.encoder));
        lv.insert("codec".into(), serde_json::json!(self.codec));
        lv.insert("nvencPreset".into(), serde_json::json!(self.nvenc_preset));
        lv.insert("x264Preset".into(), serde_json::json!(self.x264_preset));
        lv.insert("rateControl".into(), serde_json::json!(self.rate_control));
        lv.insert("bitrateKbps".into(), serde_json::json!(self.bitrate_kbps));
        lv.insert("gopSeconds".into(), serde_json::json!(self.gop_seconds));
        lv.insert("profile".into(), serde_json::json!(self.profile));
        lv.insert("tuning".into(), serde_json::json!(self.tuning));
        lv.insert("canvas".into(), serde_json::json!(self.canvas));
        lv.insert("scale".into(), serde_json::json!(self.scale));
        lv.insert("downscaleFilter".into(), serde_json::json!(self.downscale_filter));
        lv.insert("fps".into(), serde_json::json!(self.fps));
        lv.insert("colorFormat".into(), serde_json::json!(self.color_format));
        lv.insert("colorSpace".into(), serde_json::json!(self.color_space));
        lv.insert("colorRange".into(), serde_json::json!(self.color_range));
        lv.insert("sampleRate".into(), serde_json::json!(self.sample_rate));
        lv.insert("channels".into(), serde_json::json!(self.channels));
        lv.insert("audioCodec".into(), serde_json::json!(self.audio_codec));
        lv.insert("audioBitrateKbps".into(), serde_json::json!(self.audio_bitrate_kbps));
        lv.insert("micDeviceId".into(), serde_json::json!(self.mic_device_id));
        lv.insert("desktopDeviceId".into(), serde_json::json!(self.desktop_device_id));
        lv.insert("monitorOutputId".into(), serde_json::json!(self.monitor_output_id));
        lv.insert("dynamicBitrate".into(), serde_json::json!(self.dynamic_bitrate));
        lv.insert("networkInterface".into(), serde_json::json!(self.network_interface));
        lv.insert("bindAddress".into(), serde_json::json!(self.bind_address));
        lv.insert("streamDelaySeconds".into(), serde_json::json!(self.stream_delay_seconds));
        lv.insert("recordSimultaneous".into(), serde_json::json!(self.record_simultaneous));
        lv.insert("recordMode".into(), serde_json::json!(self.record_mode));
        lv.insert("captureBackend".into(), serde_json::json!(self.capture_backend));
        obj.insert("liveSettings".into(), serde_json::Value::Object(lv));
        obj.insert("platform".into(), serde_json::json!(self.platform));
        obj.insert("rtmpUrl".into(), serde_json::json!(self.server_url));
        obj.insert("streamKey".into(), serde_json::json!(self.stream_key));
    }
}

const RECORD_SCALE_OPTIONS: [&str; 5] =
    ["native", "1920x1080", "1280x720", "854x480", "640x360"];
const RECORD_ENCODER_OPTIONS: [&str; 4] = ["auto", "nvenc", "vaapi", "x264"];
const RECORD_CODEC_OPTIONS: [&str; 2] = ["hevc", "h264"];
const RECORD_NVENC_PRESETS: [&str; 7] = ["p1", "p2", "p3", "p4", "p5", "p6", "p7"];
const RECORD_X264_PRESETS: [&str; 7] = [
    "ultrafast", "superfast", "veryfast", "faster", "fast", "medium", "slow",
];
const DEFAULT_RECORDINGS_DIR: &str = "~/Vídeos/Livecore";

#[derive(Clone, Debug, PartialEq)]
struct RecordSettings {
    fps: u32,
    scale: String,
    encoder: String,
    codec: String,
    nvenc_preset: String,
    x264_preset: String,
    quality: u32,
    gop_seconds: u32,
    audio_kbps: u32,
    output_dir: String,
}

impl Default for RecordSettings {
    fn default() -> Self {
        Self {
            fps: 60,
            scale: "native".into(),
            encoder: "auto".into(),
            codec: "hevc".into(),
            nvenc_preset: "p5".into(),
            x264_preset: "veryfast".into(),
            quality: 20,
            gop_seconds: 2,
            audio_kbps: 160,
            output_dir: DEFAULT_RECORDINGS_DIR.into(),
        }
    }
}

impl RecordSettings {
    fn normalize(&mut self) {
        self.fps = snap_option(&FPS_VALUES, self.fps);
        self.scale = live_pick(&self.scale, &RECORD_SCALE_OPTIONS, "native");
        self.encoder = live_pick(&self.encoder, &RECORD_ENCODER_OPTIONS, "auto");
        self.codec = live_pick(&self.codec, &RECORD_CODEC_OPTIONS, "hevc");
        if self.encoder == "x264" {
            self.codec = "h264".into();
        }
        self.nvenc_preset = live_pick(&self.nvenc_preset, &RECORD_NVENC_PRESETS, "p5");
        self.x264_preset = live_pick(&self.x264_preset, &RECORD_X264_PRESETS, "veryfast");
        self.quality = snap_option(&CQ_CRF_OPTIONS, self.quality);
        self.gop_seconds = snap_option(&GOP_SECONDS_OPTIONS, self.gop_seconds);
        self.audio_kbps = snap_option(&AUDIO_BITRATE_OPTIONS, self.audio_kbps);
        self.output_dir = self.output_dir.trim().to_string();
        if self.output_dir.is_empty() {
            self.output_dir = DEFAULT_RECORDINGS_DIR.into();
        }
    }

    fn from_root(root: &serde_json::Value) -> Self {
        let mut s = Self::default();
        if let Some(rv) = root.get("recordSettings") {
            if rv.is_object() {
                s.fps = read_u32(rv, "fps", 10, 60, s.fps);
                if let Some(x) = json_text(rv, "scale") { s.scale = x; }
                if let Some(x) = json_text(rv, "encoder") { s.encoder = x; }
                if let Some(x) = json_text(rv, "codec") { s.codec = x; }
                if let Some(x) = json_text(rv, "nvencPreset") { s.nvenc_preset = x; }
                if let Some(x) = json_text(rv, "x264Preset") { s.x264_preset = x; }
                s.quality = read_u32(rv, "quality", 0, 51, s.quality);
                s.gop_seconds = read_u32(rv, "gopSeconds", 1, 10, s.gop_seconds);
                s.audio_kbps = read_u32(rv, "audioKbps", 32, 320, s.audio_kbps);
                if let Some(x) = json_text(rv, "outputDir") {
                    if !x.is_empty() { s.output_dir = x; }
                }
            }
        }
        if let Some(x) = json_text(root, "recordingsDir") {
            if !x.is_empty() { s.output_dir = x; }
        }
        s.normalize();
        s
    }

    fn write_json(&self, root: &mut serde_json::Value) {
        let Some(obj) = root.as_object_mut() else { return; };
        let mut rv = match obj.get("recordSettings") {
            Some(serde_json::Value::Object(m)) => m.clone(),
            _ => serde_json::Map::new(),
        };
        rv.insert("fps".into(), serde_json::json!(self.fps));
        rv.insert("scale".into(), serde_json::json!(self.scale));
        rv.insert("encoder".into(), serde_json::json!(self.encoder));
        rv.insert("codec".into(), serde_json::json!(self.codec));
        rv.insert("nvencPreset".into(), serde_json::json!(self.nvenc_preset));
        rv.insert("x264Preset".into(), serde_json::json!(self.x264_preset));
        rv.insert("quality".into(), serde_json::json!(self.quality));
        rv.insert("gopSeconds".into(), serde_json::json!(self.gop_seconds));
        rv.insert("audioKbps".into(), serde_json::json!(self.audio_kbps));
        rv.insert("outputDir".into(), serde_json::json!(self.output_dir));
        obj.insert("recordSettings".into(), serde_json::Value::Object(rv));
        obj.insert("recordingsDir".into(), serde_json::json!(self.output_dir));
    }
}

fn live_default_ingest(platform: &str) -> &'static str {
    match platform {
        "YouTube" => "rtmp://a.rtmp.youtube.com/live2",
        "Twitch" => "rtmp://live.twitch.tv/app",
        "Kick" => "rtmps://fa723fc1b171.global-contribute.live-video.net/app",
        "TikTok" => "rtmp://push.tiktok.com/live/",
        "Instagram" => "rtmps://live-api-s.facebook.com:443/rtmp/",
        "Restream" => "rtmp://live.restream.io/live",
        "Meta/Instagram" => "rtmps://live-api-s.facebook.com:443/rtmp/",
        "Facebook" => "rtmps://live-api-s.facebook.com:443/rtmp/",
        "X" => "rtmps://ingest-rtmp.x.com/x",
        _ => "",
    }
}

const AUDIO_BIT_DEPTH_OPTIONS: [&str; 6] = [
    "8-bit",
    "16-bit",
    "24-bit",
    "32-bit (inteiro)",
    "32-bit float (ponto flutuante)",
    "64-bit float",
];
const AUDIO_LATENCY_OPTIONS: [&str; 6] = [
    "0,7–1,5 ms",
    "1,5–5 ms",
    "5–10 ms",
    "10–20 ms",
    "20–40 ms",
    "50–100+ ms",
];
const AUDIO_BUFFER_OPTIONS: [u32; 9] = [16, 32, 64, 128, 256, 512, 1024, 2048, 4096];
const AUDIO_LOSSY_FORMATS: [&str; 4] = ["AAC", "MP3", "OGG Vorbis", "Opus"];
const AUDIO_LOSSLESS_FORMATS: [&str; 4] = ["WAV", "FLAC", "ALAC", "AIFF"];
const AUDIO_MIDI_OPTIONS: [&str; 9] = [
    "Nenhum / Desativado",
    "Padrão (Windows MIDI / MME)",
    "WinRT MIDI (Windows 10/11)",
    "CoreMIDI (macOS)",
    "ALSA MIDI (Linux)",
    "JACK MIDI (Linux)",
    "MIDI 2.0 (UMP)",
    "RTP-MIDI (Rede / Wi-Fi)",
    "BLE MIDI (Bluetooth)",
];
const AUDIO_DRIVER_OPTIONS: [&str; 11] = [
    "ASIO (Baixa Latência)",
    "ASIO4ALL",
    "WASAPI (Exclusivo)",
    "WASAPI (Compartilhado)",
    "CoreAudio (macOS)",
    "PipeWire (Linux)",
    "JACK (Linux)",
    "ALSA (Linux)",
    "PulseAudio (Linux)",
    "DirectSound",
    "MME / WDM",
];

/// Estado persistido dos efeitos (bypass + parâmetros) por canal/efeito.
#[derive(Clone, Debug, PartialEq)]
struct AudioFxState {
    bypass: [[bool; audio::FX_COUNT]; audio::CHANNELS],
    params: [[[f32; audio::MAX_PARAMS]; audio::FX_COUNT]; audio::CHANNELS],
}

impl Default for AudioFxState {
    fn default() -> Self {
        Self {
            bypass: std::array::from_fn(|ch| std::array::from_fn(|fx| audio::default_bypass(ch, fx))),
            params: std::array::from_fn(|_ch| {
                std::array::from_fn(|fx| std::array::from_fn(|p| audio::param_default(fx, p)))
            }),
        }
    }
}

impl AudioFxState {
    fn normalize(&mut self) {
        for ch in 0..audio::CHANNELS {
            for fx in 0..audio::FX_COUNT {
                let specs = audio::EFFECTS[fx].params;
                for p in 0..audio::MAX_PARAMS {
                    if let Some(spec) = specs.get(p) {
                        self.params[ch][fx][p] = audio::sanitize_param(spec, self.params[ch][fx][p]);
                    } else {
                        self.params[ch][fx][p] = 0.0;
                    }
                }
            }
        }
    }

    fn from_root(ac: &serde_json::Value) -> Self {
        let mut fx = Self::default();
        let Some(f) = ac.get("fx") else { return fx; };
        if let Some(chs) = f.get("bypass").and_then(|v| v.as_array()) {
            for (ch, cv) in chs.iter().take(audio::CHANNELS).enumerate() {
                if let Some(arr) = cv.as_array() {
                    for (i, bv) in arr.iter().take(audio::FX_COUNT).enumerate() {
                        if let Some(b) = bv.as_bool() {
                            fx.bypass[ch][i] = b;
                        } else if let Some(n) = bv.as_f64() {
                            fx.bypass[ch][i] = n != 0.0;
                        }
                    }
                }
            }
        }
        if let Some(chs) = f.get("params").and_then(|v| v.as_array()) {
            for (ch, cv) in chs.iter().take(audio::CHANNELS).enumerate() {
                let Some(fxs) = cv.as_array() else { continue; };
                for (i, fv) in fxs.iter().take(audio::FX_COUNT).enumerate() {
                    let Some(arr) = fv.as_array() else { continue; };
                    for (p, pv) in arr.iter().take(audio::MAX_PARAMS).enumerate() {
                        if let Some(n) = pv.as_f64() {
                            fx.params[ch][i][p] = n as f32;
                        }
                    }
                }
            }
        }
        fx.normalize();
        fx
    }

    fn write_json(&self, ac: &mut serde_json::Map<String, serde_json::Value>) {
        let mut f = match ac.get("fx") {
            Some(serde_json::Value::Object(m)) => m.clone(),
            _ => serde_json::Map::new(),
        };
        f.insert("bypass".into(), serde_json::json!(self.bypass));
        f.insert("params".into(), serde_json::json!(self.params));
        ac.insert("fx".into(), serde_json::Value::Object(f));
    }
}

/// Configuração da janela "Configuração de Áudio" (aba Dispositivos/MIDI/Drivers + FX).
#[derive(Clone, Debug, PartialEq)]
struct AudioSettings {
    selected_device_id: String,
    selected_output_id: String,
    sample_rate: u32,
    bit_depth: String,
    latency: String,
    bitrate: u32,
    buffer: u32,
    channels: u32,
    lossy_format: String,
    lossless_format: String,
    mode: String,
    midi_backend: String,
    driver_backend: String,
    /// Ajuste manual de sincronização A/V (ms): positivo atrasa o áudio.
    av_sync_audio_ms: i32,
    /// Ajuste manual de sincronização A/V (ms): positivo atrasa o vídeo.
    av_sync_video_ms: i32,
    fx: AudioFxState,
}

impl Default for AudioSettings {
    fn default() -> Self {
        Self {
            selected_device_id: "default".into(),
            selected_output_id: "default".into(),
            sample_rate: 48_000,
            bit_depth: "24-bit".into(),
            latency: "5–10 ms".into(),
            bitrate: 320,
            buffer: 256,
            channels: 2,
            lossy_format: "AAC".into(),
            lossless_format: "WAV".into(),
            mode: "lossy".into(),
            midi_backend: "Padrão (Windows MIDI / MME)".into(),
            driver_backend: "PipeWire (Linux)".into(),
            av_sync_audio_ms: 0,
            av_sync_video_ms: 0,
            fx: AudioFxState::default(),
        }
    }
}

impl AudioSettings {
    fn pick(raw: &str, options: &[&str], default: &str) -> String {
        let t = raw.trim();
        if options.iter().any(|o| *o == t) {
            t.to_string()
        } else {
            default.to_string()
        }
    }

    fn normalize(&mut self) {
        self.selected_device_id = self.selected_device_id.trim().to_string();
        if self.selected_device_id.is_empty() {
            self.selected_device_id = "default".into();
        }
        self.selected_output_id = self.selected_output_id.trim().to_string();
        if self.selected_output_id.is_empty() {
            self.selected_output_id = "default".into();
        }
        self.sample_rate = snap_option(&AUDIO_SAMPLE_RATE_OPTIONS, self.sample_rate);
        self.bit_depth = Self::pick(&self.bit_depth, &AUDIO_BIT_DEPTH_OPTIONS, "24-bit");
        self.latency = Self::pick(&self.latency, &AUDIO_LATENCY_OPTIONS, "5–10 ms");
        self.bitrate = snap_option(&AUDIO_BITRATE_OPTIONS, self.bitrate);
        self.buffer = snap_option(&AUDIO_BUFFER_OPTIONS, self.buffer);
        if !matches!(self.channels, 1 | 2) {
            self.channels = 2;
        }
        self.lossy_format = Self::pick(&self.lossy_format, &AUDIO_LOSSY_FORMATS, "AAC");
        self.lossless_format = Self::pick(&self.lossless_format, &AUDIO_LOSSLESS_FORMATS, "WAV");
        self.mode = if self.mode.trim().eq_ignore_ascii_case("lossless") { "lossless".into() } else { "lossy".into() };
        self.midi_backend = Self::pick(&self.midi_backend, &AUDIO_MIDI_OPTIONS, AUDIO_MIDI_OPTIONS[1]);
        self.driver_backend = Self::pick(&self.driver_backend, &AUDIO_DRIVER_OPTIONS, "PipeWire (Linux)");
        self.av_sync_audio_ms = self.av_sync_audio_ms.clamp(-2000, 2000);
        self.av_sync_video_ms = self.av_sync_video_ms.clamp(-2000, 2000);
        self.fx.normalize();
    }

    fn json_u32(v: &serde_json::Value, key: &str) -> Option<u32> {
        if let Some(n) = v.get(key).and_then(|x| x.as_f64()) {
            if n.is_finite() {
                return Some(n.round().max(0.0) as u32);
            }
        }
        if let Some(t) = v.get(key).and_then(|x| x.as_str()) {
            let digits: String = t.trim().chars().take_while(|c| c.is_ascii_digit()).collect();
            if let Ok(n) = digits.parse::<u32>() {
                return Some(n);
            }
        }
        None
    }

    fn from_root(root: &serde_json::Value) -> Self {
        let mut a = Self::default();
        let Some(ac) = root.get("audioConfig").filter(|v| v.is_object()) else { return a; };
        if let Some(x) = json_text(ac, "selectedDeviceId") { a.selected_device_id = x; }
        if let Some(x) = json_text(ac, "selectedOutputId") { a.selected_output_id = x; }
        if let Some(n) = Self::json_u32(ac, "sampleRate") { a.sample_rate = n; }
        if let Some(x) = json_text(ac, "bitDepth") { a.bit_depth = x; }
        if let Some(x) = json_text(ac, "latency") { a.latency = x; }
        if let Some(n) = Self::json_u32(ac, "bitrate") { a.bitrate = n; }
        if let Some(n) = Self::json_u32(ac, "buffer") { a.buffer = n; }
        if let Some(n) = Self::json_u32(ac, "channels") { a.channels = n; }
        if let Some(x) = json_text(ac, "lossyFormat") { a.lossy_format = x; }
        if let Some(x) = json_text(ac, "losslessFormat") { a.lossless_format = x; }
        if let Some(x) = json_text(ac, "mode") { a.mode = x; }
        if let Some(x) = json_text(ac, "midiBackend") { a.midi_backend = x; }
        if let Some(x) = json_text(ac, "driverBackend") { a.driver_backend = x; }
        if let Some(n) = json_i32(ac, "avSyncAudioMs") { a.av_sync_audio_ms = n; }
        if let Some(n) = json_i32(ac, "avSyncVideoMs") { a.av_sync_video_ms = n; }
        a.fx = AudioFxState::from_root(ac);
        a.normalize();
        a
    }

    fn write_json(&self, root: &mut serde_json::Value) {
        let Some(obj) = root.as_object_mut() else { return; };
        let mut ac = match obj.get("audioConfig") {
            Some(serde_json::Value::Object(m)) => m.clone(),
            _ => serde_json::Map::new(),
        };
        ac.insert("selectedDeviceId".into(), serde_json::json!(self.selected_device_id));
        ac.insert("selectedOutputId".into(), serde_json::json!(self.selected_output_id));
        ac.insert("sampleRate".into(), serde_json::json!(self.sample_rate));
        ac.insert("bitDepth".into(), serde_json::json!(self.bit_depth));
        ac.insert("latency".into(), serde_json::json!(self.latency));
        ac.insert("bitrate".into(), serde_json::json!(self.bitrate));
        ac.insert("buffer".into(), serde_json::json!(self.buffer));
        ac.insert("channels".into(), serde_json::json!(self.channels));
        ac.insert("lossyFormat".into(), serde_json::json!(self.lossy_format));
        ac.insert("losslessFormat".into(), serde_json::json!(self.lossless_format));
        ac.insert("mode".into(), serde_json::json!(self.mode));
        ac.insert("midiBackend".into(), serde_json::json!(self.midi_backend));
        ac.insert("driverBackend".into(), serde_json::json!(self.driver_backend));
        ac.insert("avSyncAudioMs".into(), serde_json::json!(self.av_sync_audio_ms));
        ac.insert("avSyncVideoMs".into(), serde_json::json!(self.av_sync_video_ms));
        self.fx.write_json(&mut ac);
        obj.insert("audioConfig".into(), serde_json::Value::Object(ac));
    }
}

fn apply_audio_fx(engine: &audio::EngineHandle, fx: &AudioFxState) {
    for ch in 0..audio::CHANNELS {
        for fxi in 0..audio::FX_COUNT {
            for p in 0..audio::EFFECTS[fxi].params.len().min(audio::MAX_PARAMS) {
                engine.set_param(ch, fxi, p, fx.params[ch][fxi][p]);
            }
            engine.set_bypass(ch, fxi, fx.bypass[ch][fxi]);
        }
    }
}

fn snapshot_audio_fx(engine: &audio::EngineHandle) -> AudioFxState {
    let mut fx = AudioFxState::default();
    for ch in 0..audio::CHANNELS {
        for fxi in 0..audio::FX_COUNT {
            let (params, bypass) = engine.snapshot_effect(ch, fxi);
            for (p, v) in params.iter().enumerate().take(audio::MAX_PARAMS) {
                fx.params[ch][fxi][p] = *v;
            }
            fx.bypass[ch][fxi] = bypass;
        }
    }
    fx.normalize();
    fx
}

/// Ativa/desativa (Bypass) um efeito de um canal do mixer em tempo real e
/// persiste a escolha em `audioConfig.fx.bypass`.
fn set_channel_fx_enabled(ui: &Ui, ch: usize, fx: usize, enabled: bool) {
    if ch >= audio::CHANNELS || fx >= audio::FX_COUNT {
        return;
    }
    let bypass = !enabled;
    ui.audio_engine.set_bypass(ch, fx, bypass);
    {
        let mut s = ui.settings.borrow_mut();
        s.audio.fx.bypass[ch][fx] = bypass;
    }
    if let Err(e) = persist_current_settings(ui) {
        eprintln!("[settings] falha ao salvar: {}", e);
    }
}

#[derive(Clone, Debug, PartialEq)]
struct Settings {
    language_pt: bool,
    accent: String,
    font: String,
    icon_outline: bool,
    /// Modo de exibição dos botões: 0 = Ícones + Textos, 1 = Somente ícones, 2 = Somente textos.
    display_mode: u8,
    scale_idx: usize,
    dark: bool,
    welcome_tpl: bool,
    live: LiveSettings,
    record: RecordSettings,
    audio: AudioSettings,
    capture: capture::CaptureSettings,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            language_pt: true,
            accent: ACCENT_CHOICES[0].0.to_string(),
            font: FONT_CHOICES[0].0.to_string(),
            icon_outline: true,
            display_mode: 0,
            scale_idx: 2, // 100%
            dark: true,
            welcome_tpl: true,
            live: LiveSettings::default(),
            record: RecordSettings::default(),
            audio: AudioSettings::default(),
            capture: capture::CaptureSettings::default(),
        }
    }
}

impl Settings {
    fn scale_percent(&self) -> u32 {
        SCALES[self.scale_idx.min(SCALES.len() - 1)]
    }

    fn accent_rgb(&self) -> (f64, f64, f64) {
        parse_hex(&self.accent).unwrap_or(ACCENT)
    }

    fn font_stack(&self) -> &'static str {
        FONT_CHOICES.iter().find(|(name, _)| *name == self.font).map(|(_, stack)| *stack)
            .unwrap_or(FONT_CHOICES[0].1)
    }

    fn font_index(&self) -> u32 {
        FONT_CHOICES.iter().position(|(name, _)| *name == self.font).unwrap_or(0) as u32
    }
}

fn scale_labels(lang_pt: bool) -> Vec<String> {
    let prefix = if lang_pt { "Escala" } else { "Scale" };
    SCALES.iter().map(|v| format!("{} {}%", prefix, v)).collect()
}

fn icon_style_labels(lang_pt: bool) -> Vec<String> {
    if lang_pt {
        vec!["Vetor Vazado".to_string(), "Vetor Preenchido".to_string()]
    } else {
        vec!["Outline Vector".to_string(), "Filled Vector".to_string()]
    }
}

fn theme_labels(lang_pt: bool) -> Vec<String> {
    if lang_pt {
        vec!["Escuro".to_string(), "Claro".to_string()]
    } else {
        vec!["Dark".to_string(), "Light".to_string()]
    }
}

fn view_labels(lang_pt: bool) -> Vec<String> {
    if lang_pt {
        vec!["Ícones + Textos".to_string(), "Somente ícones".to_string(), "Somente textos".to_string()]
    } else {
        vec!["Icons + Text".to_string(), "Icons only".to_string(), "Text only".to_string()]
    }
}

fn settings_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("livecore-studio").join("settings.json");
        }
    }
    glib::home_dir().join(".config").join("livecore-studio").join("settings.json")
}

fn load_settings() -> Settings {
    let mut s = Settings::default();
    let Ok(txt) = fs::read_to_string(settings_path()) else { return s; };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) else { return s; };

    if let Some(lang) = v.get("language").and_then(|x| x.as_str()) {
        s.language_pt = !lang.eq_ignore_ascii_case("en-US") && !lang.eq_ignore_ascii_case("en");
    }
    if let Some(acc) = v.get("accentColor").and_then(|x| x.as_str()) {
        let low = acc.trim().to_lowercase();
        if low.starts_with('#') && parse_hex(&low).is_some() {
            s.accent = low;
        }
    }
    if let Some(font) = v.get("fontFamily").and_then(|x| x.as_str()) {
        let low = font.to_lowercase();
        if low.contains("jetbrains") {
            s.font = "JetBrains Mono".to_string();
        } else if low.contains("ubuntu") {
            s.font = "Ubuntu".to_string();
        } else if low.contains("inter") {
            s.font = "Inter".to_string();
        }
    }
    if let Some(icon) = v.get("iconStyle").and_then(|x| x.as_str()) {
        s.icon_outline = !icon.eq_ignore_ascii_case("filled");
    }
    if let Some(dm) = v.get("displayMode").and_then(|x| x.as_str()) {
        s.display_mode = match dm.trim().to_ascii_lowercase().as_str() {
            "icons" | "icons-only" | "icon" => 1,
            "text" | "text-only" | "texts" => 2,
            _ => 0,
        };
    } else if let Some(dm) = v.get("displayMode").and_then(|x| x.as_u64()) {
        s.display_mode = (dm as u8).min(2);
    }
    if let Some(scale) = v.get("uiScale").and_then(|x| x.as_u64()) {
        if let Some(idx) = SCALES.iter().position(|&sc| sc as u64 == scale) {
            s.scale_idx = idx;
        }
    }
    if let Some(theme) = v.get("theme").and_then(|x| x.as_str()) {
        s.dark = !theme.eq_ignore_ascii_case("light");
    }
    if let Some(show) = v.get("showWelcomeTemplates").and_then(|x| x.as_bool()) {
        s.welcome_tpl = show;
    }
    s.live = LiveSettings::from_root(&v);
    s.record = RecordSettings::from_root(&v);
    s.audio = AudioSettings::from_root(&v);
    s.capture = capture::CaptureSettings::from_root(&v);
    s
}

fn save_settings(s: &Settings) -> Result<(), String> {
    let path = settings_path();
    let dir = path.parent().ok_or_else(|| "caminho de configurações inválido".to_string())?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));

    // Preserva outras chaves já existentes no settings.json (busca rasa, como no V1.2).
    let mut root = match fs::read_to_string(&path) {
        Ok(txt) => serde_json::from_str::<serde_json::Value>(&txt).unwrap_or_else(|_| serde_json::json!({})),
        Err(_) => serde_json::json!({}),
    };
    if !root.is_object() {
        root = serde_json::json!({});
    }
    if let Some(obj) = root.as_object_mut() {
        obj.insert("language".to_string(), serde_json::json!(if s.language_pt { "pt-BR" } else { "en-US" }));
        obj.insert("accentColor".to_string(), serde_json::json!(s.accent));
        obj.insert("fontFamily".to_string(), serde_json::json!(s.font));
        obj.insert("iconStyle".to_string(), serde_json::json!(if s.icon_outline { "outline" } else { "filled" }));
        obj.insert(
            "displayMode".to_string(),
            serde_json::json!(match s.display_mode {
                1 => "icons",
                2 => "text",
                _ => "both",
            }),
        );
        obj.insert("uiScale".to_string(), serde_json::json!(s.scale_percent()));
        obj.insert("theme".to_string(), serde_json::json!(if s.dark { "dark" } else { "light" }));
        obj.insert("showWelcomeTemplates".to_string(), serde_json::json!(s.welcome_tpl));
    }
    s.live.write_json(&mut root);
    s.record.write_json(&mut root);
    s.audio.write_json(&mut root);
    s.capture.write_json(&mut root);
    let txt = serde_json::to_string_pretty(&root).map_err(|e| e.to_string())?;
    let tmp = path.with_extension("json.tmp");
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        file.write_all(txt.as_bytes()).map_err(|e| e.to_string())?;
        let _ = file.sync_all();
    }
    fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(())
}

fn theme(css: &gtk::CssProvider, s: &Settings) {
    let colors = if s.dark { DARK } else { LIGHT };
    let colors = colors.replace("#e05a47", &s.accent);
    let mut extra = format!(
        "window, popover {{ font-family: {}; }}\nwindow {{ font-size: {}%; }}",
        s.font_stack(),
        s.scale_percent()
    );
    if !s.icon_outline {
        extra.push_str("\n.lc-root image { -gtk-icon-filter: drop-shadow(0 0 0.8px @fg); }");
    }
    css.load_from_data(&format!("{colors}\n{}\n{extra}", include_str!("style.css")));
    if let Some(settings) = gtk::Settings::default() {
        settings.set_gtk_application_prefer_dark_theme(s.dark);
    }
}

fn boxed(o: gtk::Orientation, gap: i32, class: &str) -> gtk::Box {
    let b = gtk::Box::new(o, gap);
    if !class.is_empty() { b.add_css_class(class); }
    b
}
fn label(text: &str, class: &str) -> gtk::Label {
    let l = gtk::Label::builder().label(text).xalign(0.0).build();
    if !class.is_empty() { l.add_css_class(class); }
    l
}
fn button(text: &str, class: &str) -> gtk::Button {
    let b = gtk::Button::with_label(text);
    if !class.is_empty() { b.add_css_class(class); }
    b
}
fn icon(name: &str, tip: &str) -> gtk::Button {
    let b = gtk::Button::from_icon_name(name);
    b.set_tooltip_text(Some(tip));
    b
}
fn spacer() -> gtk::Box {
    let b = boxed(H, 0, "");
    b.set_hexpand(true);
    b
}

// ---------------------------------------------------------------------------
// Menu de contexto reutilizável (botão direito)
// ---------------------------------------------------------------------------

struct CtxPositionButton {
    label: String,
    xk: u8,
    yk: u8,
    on_click: Rc<dyn Fn()>,
    on_enter: Rc<dyn Fn()>,
    on_leave: Rc<dyn Fn()>,
}

enum CtxItem {
    Action(String, Rc<dyn Fn()>),
    Disabled(String),
    Sep,
    /// Grelha compacta de ícones minimalistas de posicionamento (até duas
    /// linhas na horizontal). Cada botão pode atualizar uma prévia no palco.
    PositionGrid {
        columns: usize,
        accent: (f64, f64, f64),
        buttons: Vec<CtxPositionButton>,
    },
}

fn show_ctx<W: IsA<gtk::Widget>>(widget: &W, x: f64, y: f64, items: Vec<CtxItem>) {
    let long = items.len() > 14;
    let pop = gtk::Popover::new();
    pop.set_has_arrow(false);
    pop.add_css_class("ctx-pop");
    let bx = boxed(V, 2, "ctx-menu");
    let mut leaves: Vec<Rc<dyn Fn()>> = Vec::new();
    for item in items {
        match item {
            CtxItem::Action(text, action) => {
                let b = gtk::Button::with_label(&text);
                b.add_css_class("flat");
                b.set_halign(gtk::Align::Fill);
                b.set_tooltip_text(Some(&text));
                if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                    l.set_xalign(0.0);
                    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    l.set_max_width_chars(60);
                }
                let p = pop.clone();
                b.connect_clicked(move |_| {
                    p.popdown();
                    action();
                });
                bx.append(&b);
            }
            CtxItem::Disabled(text) => {
                let b = gtk::Button::with_label(&text);
                b.add_css_class("flat");
                b.add_css_class("ctx-disabled");
                b.set_halign(gtk::Align::Fill);
                b.set_sensitive(false);
                if let Some(l) = b.child().and_downcast::<gtk::Label>() {
                    l.set_xalign(0.0);
                    l.set_ellipsize(gtk::pango::EllipsizeMode::End);
                    l.set_max_width_chars(60);
                }
                bx.append(&b);
            }
            CtxItem::Sep => bx.append(&gtk::Separator::new(gtk::Orientation::Horizontal)),
            CtxItem::PositionGrid { columns, accent, buttons } => {
                let grid = gtk::Grid::new();
                grid.add_css_class("ctx-pos-grid");
                grid.set_column_spacing(2);
                grid.set_row_spacing(2);
                let cols = columns.max(1) as i32;
                for (i, item) in buttons.into_iter().enumerate() {
                    let btn = gtk::Button::new();
                    btn.add_css_class("flat");
                    btn.add_css_class("ctx-pos-btn");
                    btn.set_tooltip_text(Some(&item.label));
                    let (xk, yk) = (item.xk, item.yk);
                    let area = gtk::DrawingArea::new();
                    area.set_content_width(26);
                    area.set_content_height(26);
                    area.set_halign(gtk::Align::Center);
                    area.set_valign(gtk::Align::Center);
                    area.set_draw_func(move |_, cr, w, h| {
                        let wf = w as f64;
                        let hf = h as f64;
                        let pad = 3.0;
                        let rw = (wf - pad * 2.0).max(1.0);
                        let rh = (hf - pad * 2.0).max(1.0);
                        cr.set_source_rgba(accent.0, accent.1, accent.2, 0.38);
                        cr.set_line_width(1.0);
                        cr.rectangle(pad + 0.5, pad + 0.5, rw - 1.0, rh - 1.0);
                        let _ = cr.stroke();
                        let cw = (rw - 2.0) / 3.0;
                        let ch = (rh - 2.0) / 3.0;
                        let cx = pad + 1.0 + (xk as f64) * cw;
                        let cy = pad + 1.0 + (yk as f64) * ch;
                        cr.set_source_rgba(accent.0, accent.1, accent.2, 0.95);
                        cr.rectangle(cx + 0.5, cy + 0.5, (cw - 1.0).max(1.0), (ch - 1.0).max(1.0));
                        let _ = cr.fill();
                    });
                    btn.set_child(Some(&area));
                    let p = pop.clone();
                    let on_click = item.on_click.clone();
                    btn.connect_clicked(move |_| {
                        p.popdown();
                        on_click();
                    });
                    let enter = item.on_enter.clone();
                    let leave = item.on_leave.clone();
                    let motion = gtk::EventControllerMotion::new();
                    motion.connect_enter(move |_, _, _| enter());
                    let leave_motion = leave.clone();
                    motion.connect_leave(move |_| leave_motion());
                    btn.add_controller(motion);
                    leaves.push(leave);
                    grid.attach(&btn, (i as i32) % cols, (i as i32) / cols, 1, 1);
                }
                bx.append(&grid);
            }
        }
    }
    if long {
        let scroll = gtk::ScrolledWindow::builder()
            .child(&bx)
            .propagate_natural_height(true)
            .propagate_natural_width(true)
            .max_content_height(520)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .build();
        pop.set_child(Some(&scroll));
    } else {
        pop.set_child(Some(&bx));
    }
    pop.set_parent(widget);
    pop.set_pointing_to(Some(&gdk::Rectangle::new(x.round() as i32, y.round() as i32, 1, 1)));
    pop.connect_closed(move |p| {
        for leave in &leaves {
            leave();
        }
        p.unparent();
    });
    pop.popup();
}

// ---------------------------------------------------------------------------
// Modelo da cena / objetos
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Camera,
    Text,
    Image,
    Video,
    Audio,
    Window,
    Slides,
    Generic,
}

impl Kind {
    fn icon(self) -> &'static str {
        match self {
            Kind::Camera => "camera-web-symbolic",
            Kind::Text => "insert-text-symbolic",
            Kind::Image => "image-x-generic-symbolic",
            Kind::Video => "video-x-generic-symbolic",
            Kind::Audio => "audio-x-generic-symbolic",
            Kind::Window => "window-new-symbolic",
            Kind::Slides => "x-office-presentation-symbolic",
            Kind::Generic => "view-list-symbolic",
        }
    }
}

#[derive(Clone)]
struct SceneObject {
    id: u64,
    kind: Kind,
    name: String,
    source: Option<String>,
    x: f64,
    y: f64,
    w: f64,
    h: f64,
    visible: bool,
    mask: String,
    frame: String,
    effects: Vec<String>,
    fx: fx_ui::LayerFxState,
    /// Dispositivo V4L2 da câmera (ex.: /dev/video10) para reconexão
    /// automática ao restaurar a cena; None para as demais fontes.
    capture_device: Option<String>,
    /// Nome/cartão da câmera (ex.: Camcore Virtual Cam) usado se o
    /// dispositivo mudar de /dev/videoN entre sessões.
    capture_name: Option<String>,
}

// Tamanho mínimo de um objeto redimensionado (em fração do palco).
const MIN_OBJ_SIZE: f64 = 0.045;
// Área de captura das alças de redimensionamento, em pixels.
const HANDLE_HIT_PX: f64 = 11.0;
// Tamanho visual das alças de redimensionamento, em pixels.
const HANDLE_DRAW_PX: f64 = 8.0;
// Distância (em pixels de tela) para uma borda/centro "colar" numa guia magnética.
const GUIDE_SNAP_PX: f64 = 7.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Handle {
    Nw,
    N,
    Ne,
    E,
    Se,
    S,
    Sw,
    W,
}

impl Handle {
    const ALL: [Handle; 8] = [
        Handle::Nw,
        Handle::N,
        Handle::Ne,
        Handle::E,
        Handle::Se,
        Handle::S,
        Handle::Sw,
        Handle::W,
    ];

    fn position_px(self, obj: &SceneObject, w: f64, h: f64) -> (f64, f64) {
        let x = obj.x * w;
        let y = obj.y * h;
        let bw = obj.w * w;
        let bh = obj.h * h;
        match self {
            Handle::Nw => (x, y),
            Handle::N => (x + bw / 2.0, y),
            Handle::Ne => (x + bw, y),
            Handle::E => (x + bw, y + bh / 2.0),
            Handle::Se => (x + bw, y + bh),
            Handle::S => (x + bw / 2.0, y + bh),
            Handle::Sw => (x, y + bh),
            Handle::W => (x, y + bh / 2.0),
        }
    }

    fn touches_left(self) -> bool {
        matches!(self, Handle::Nw | Handle::W | Handle::Sw)
    }
    fn touches_right(self) -> bool {
        matches!(self, Handle::Ne | Handle::E | Handle::Se)
    }
    fn touches_top(self) -> bool {
        matches!(self, Handle::Nw | Handle::N | Handle::Ne)
    }
    fn touches_bottom(self) -> bool {
        matches!(self, Handle::Sw | Handle::S | Handle::Se)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragMode {
    Move,
    Resize(Handle),
}

#[derive(Clone)]
struct Snapshot {
    objects: Vec<SceneObject>,
    selected: HashSet<u64>,
    next_id: u64,
}

struct AppState {
    objects: Vec<SceneObject>,
    selected: HashSet<u64>,
    hovered: Option<u64>,
    dragging_objects: bool,
    layer_dragging: Option<u64>,
    dark: bool,
    accent: (f64, f64, f64),
    /// Guias magnéticas ativas durante o arraste (coordenadas normalizadas
    /// 0..1 do palco: verticais em `guide_x`, horizontais em `guide_y`).
    guide_x: Vec<f64>,
    guide_y: Vec<f64>,
    /// Pré-visualização (x, y, w, h normalizados) da posição de destino ao
    /// passar o mouse pelos botões de posicionamento do menu de contexto.
    preview_rect: Option<(f64, f64, f64, f64)>,
    next_id: u64,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            objects: Vec::new(),
            selected: HashSet::new(),
            hovered: None,
            dragging_objects: false,
            layer_dragging: None,
            dark: true,
            accent: ACCENT,
            guide_x: Vec::new(),
            guide_y: Vec::new(),
            preview_rect: None,
            next_id: 1,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }
}

/// Composição completa de uma cena. Cada cena guarda as suas próprias
/// camadas, histórico de desfazer/refazer e efeitos de áudio; a cena ativa é
/// mantida em `Ui::state` e sincronizada com esta cópia ao trocar de aba, ao
/// salvar e ao excluir.
#[derive(Clone)]
struct SceneEntry {
    id: u64,
    name: String,
    objects: Vec<SceneObject>,
    next_id: u64,
    undo: Vec<Snapshot>,
    redo: Vec<Snapshot>,
    audio_fx: AudioFxState,
}

impl SceneEntry {
    fn empty(id: u64, name: String, next_id: u64, audio_fx: AudioFxState) -> Self {
        Self {
            id,
            name,
            objects: Vec::new(),
            next_id,
            undo: Vec::new(),
            redo: Vec::new(),
            audio_fx,
        }
    }
}

/// Lista de cenas independentes que partilham a mesma saída de gravação/live.
/// `active` é o índice da cena carregada em `Ui::state`.
struct SceneStore {
    scenes: Vec<SceneEntry>,
    active: usize,
    next_scene_id: u64,
    /// Próximo id global de camada: garante ids únicos entre todas as cenas
    /// (capturas, filtros e janelas de efeitos são indexados por id).
    next_object_id: u64,
}

/// Procura o melhor alinhamento entre as três referências de um eixo
/// (início, centro, fim) e os alvos (bordas/centros da cena e de outros
/// objetos). Devolve o deslocamento de snap e todas as linhas de guia que
/// coincidem após esse deslocamento. Limite em fração do palco.
fn align_axis(edges: [f64; 3], targets: &[f64], threshold: f64) -> (f64, Vec<f64>) {
    let mut best: Option<(f64, f64)> = None;
    for &e in &edges {
        for &t in targets {
            let d = t - e;
            let ad = d.abs();
            if ad <= threshold && best.map_or(true, |(bd, _)| ad < bd) {
                best = Some((ad, d));
            }
        }
    }
    let Some((_, delta)) = best else { return (0.0, Vec::new()) };
    let moved = [edges[0] + delta, edges[1] + delta, edges[2] + delta];
    let mut lines: Vec<f64> = Vec::new();
    for &t in targets {
        if moved.iter().any(|e| (e - t).abs() <= 1e-6)
            && !lines.iter().any(|l| (l - t).abs() <= 1e-6)
        {
            lines.push(t);
        }
    }
    (delta, lines)
}

type CardFn = Rc<dyn Fn()>;
type FinishFn = Rc<dyn Fn(bool)>;

struct CanvasEdit {
    entry: gtk::Entry,
    id: u64,
    original: String,
}

// Estado de visualização do palco: zoom (1.0 = ajustado) e deslocamento em
// pixels de tela a partir do centro do palco.
#[derive(Clone, Copy)]
struct View {
    zoom: f64,
    pan_x: f64,
    pan_y: f64,
}

impl Default for View {
    fn default() -> Self {
        Self { zoom: 1.0, pan_x: 0.0, pan_y: 0.0 }
    }
}

const VIEW_ZOOM_MIN: f64 = 0.4;
const VIEW_ZOOM_MAX: f64 = 4.0;

#[derive(Clone)]
enum TrTarget {
    Label(gtk::Label),
    Button(gtk::Button),
}

struct TrEntry {
    target: TrTarget,
    pt: &'static str,
    en: &'static str,
}

#[derive(Clone)]
struct Panels {
    tools: gtk::Box,
    mixer: gtk::Box,
    layers: gtk::Box,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SettingsFocus {
    Language,
    Accent,
    Font,
    Icon,
    Scale,
    None,
}

struct AccentChoice {
    button: gtk::Button,
    label: gtk::Label,
    hex: String,
    name_pt: &'static str,
    name_en: &'static str,
}

struct SettingsDialogState {
    window: gtk::Window,
    snapshot: Settings,
    title: gtk::Label,
    hint: gtk::Label,
    lang_lbl: gtk::Label,
    lang: gtk::DropDown,
    accent_lbl: gtk::Label,
    accents: Vec<AccentChoice>,
    font_lbl: gtk::Label,
    font: gtk::DropDown,
    icon_lbl: gtk::Label,
    icon: gtk::DropDown,
    scale_lbl: gtk::Label,
    scale: gtk::DropDown,
    theme_lbl: gtk::Label,
    theme: gtk::DropDown,
    reset_btn: gtk::Button,
    status: gtk::Label,
    restore_btn: gtk::Button,
    cancel_btn: gtk::Button,
    apply_btn: gtk::Button,
    shown_lang_pt: Cell<bool>,
}

/// Par ícone + texto de um botão, registado para responder ao seletor global
/// de exibição (Ícones + Textos / Somente ícones / Somente textos).
#[derive(Clone)]
struct DisplayPair {
    icon: gtk::Image,
    label: gtk::Label,
}

/// Widgets da secção "Filtros" de uma camada no painel Camadas, para
/// sincronizar a seta, o contador e a lista vertical de filtros aplicados.
#[derive(Clone)]
struct FilterView {
    arrow: gtk::Button,
    count: gtk::Label,
    list: gtk::Box,
    last_effects: Vec<String>,
    last_open: bool,
}

// ---------------------------------------------------------------------------
// Controlos de transmissão/gravação da barra do palco
// ---------------------------------------------------------------------------

const ICON_CHAT: &[u8] = include_bytes!("../assets/icons/chat.png");
const ICON_CHAT_ACTIVE: &[u8] = include_bytes!("../assets/icons/chat_active.png");
const ICON_RECORD: &[u8] = include_bytes!("../assets/icons/record.png");
const ICON_PAUSE: &[u8] = include_bytes!("../assets/icons/pause.png");
const ICON_RESUME: &[u8] = include_bytes!("../assets/icons/resume.png");
const ICON_STOP: &[u8] = include_bytes!("../assets/icons/stop.png");
const ICON_LIVE: &[u8] = include_bytes!("../assets/icons/live.png");
const ICON_LIVE_ACTIVE: &[u8] = include_bytes!("../assets/icons/live_active.png");

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RecordState {
    Idle,
    Recording,
    Paused,
}

#[derive(Clone)]
struct MediaState {
    record: Rc<Cell<RecordState>>,
    live: Rc<Cell<bool>>,
    chat: Rc<Cell<bool>>,
    record_with_live: Rc<Cell<bool>>,
}

impl Default for MediaState {
    fn default() -> Self {
        Self {
            record: Rc::new(Cell::new(RecordState::Idle)),
            live: Rc::new(Cell::new(false)),
            chat: Rc::new(Cell::new(false)),
            record_with_live: Rc::new(Cell::new(false)),
        }
    }
}

#[derive(Clone)]
struct StageControls {
    chat_btn: gtk::ToggleButton,
    chat_img: gtk::Image,
    chat_lbl: gtk::Label,
    record_btn: gtk::Button,
    record_img: gtk::Image,
    record_lbl: gtk::Label,
    stop_btn: gtk::Button,
    stop_img: gtk::Image,
    stop_lbl: gtk::Label,
    live_btn: gtk::Button,
    live_img: gtk::Image,
    live_lbl: gtk::Label,
}

fn asset_texture(bytes: &'static [u8]) -> Option<gdk::Texture> {
    let b = glib::Bytes::from_static(bytes);
    gdk::Texture::from_bytes(&b).ok()
}

fn asset_image(bytes: &'static [u8], fallback: &str, size: i32) -> gtk::Image {
    let img = match asset_texture(bytes) {
        Some(tex) => gtk::Image::from_paintable(Some(&tex)),
        None => gtk::Image::from_icon_name(fallback),
    };
    img.set_pixel_size(size);
    img
}

fn set_image_asset(img: &gtk::Image, bytes: &'static [u8], fallback: &str) {
    match asset_texture(bytes) {
        Some(tex) => img.set_paintable(Some(&tex)),
        None => img.set_icon_name(Some(fallback)),
    }
    img.set_pixel_size(16);
}

fn stage_btn_content(img: &gtk::Image, lbl: &gtk::Label) -> gtk::Box {
    let row = boxed(H, 6, "btn-content");
    row.append(img);
    row.append(lbl);
    row
}

fn sync_stage_controls(ui: &Ui) {
    // Iniciar/terminar gravação ou live muda a necessidade de manter a
    // captura ativa mesmo sem foco (ver `capture::binding_demand`).
    capture::apply_capture_demand(ui);
    let ctrl = ui.stage_controls.borrow().clone();
    let Some(c) = ctrl else { return; };
    let pt = ui.settings.borrow().language_pt;
    let rec = ui.media.record.get();
    let live = ui.media.live.get();
    let chat = ui.media.chat.get();

    c.chat_btn.set_active(chat);
    set_image_asset(&c.chat_img, if chat { ICON_CHAT_ACTIVE } else { ICON_CHAT }, "user-available-symbolic");
    c.chat_lbl.set_text(if pt { "Mostrar Chat" } else { "Show Chat" });
    c.chat_btn.set_tooltip_text(Some(if pt {
        "Abrir/fechar o Chat da Live"
    } else {
        "Open/close Live Chat"
    }));

    match rec {
        RecordState::Idle => {
            c.record_lbl.set_text(if pt { "Gravar" } else { "Record" });
            set_image_asset(&c.record_img, ICON_RECORD, "media-record-symbolic");
            c.record_btn.remove_css_class("rec-active");
            c.record_btn.set_tooltip_text(Some(if pt { "Iniciar gravação" } else { "Start recording" }));
        }
        RecordState::Recording => {
            c.record_lbl.set_text(if pt { "Pausar" } else { "Pause" });
            set_image_asset(&c.record_img, ICON_PAUSE, "media-playback-pause-symbolic");
            c.record_btn.add_css_class("rec-active");
            c.record_btn.set_tooltip_text(Some(if pt { "Pausar gravação" } else { "Pause recording" }));
        }
        RecordState::Paused => {
            c.record_lbl.set_text(if pt { "Retomar" } else { "Resume" });
            set_image_asset(&c.record_img, ICON_RESUME, "media-playback-start-symbolic");
            c.record_btn.add_css_class("rec-active");
            c.record_btn.set_tooltip_text(Some(if pt { "Retomar gravação" } else { "Resume recording" }));
        }
    }
    c.stop_btn.set_visible(rec != RecordState::Idle);
    c.stop_lbl.set_text(if pt { "Parar" } else { "Stop" });
    set_image_asset(&c.stop_img, ICON_STOP, "media-playback-stop-symbolic");
    c.stop_btn.set_tooltip_text(Some(if pt {
        "Parar e salvar gravação"
    } else {
        "Stop and save recording"
    }));

    if live {
        c.live_lbl.set_text(if pt { "Encerrar Live" } else { "End Live" });
        set_image_asset(&c.live_img, ICON_LIVE_ACTIVE, "media-playback-stop-symbolic");
        c.live_btn.add_css_class("live-active");
        c.live_btn.set_tooltip_text(Some(if pt { "Encerrar transmissão ao vivo" } else { "End live stream" }));
    } else {
        c.live_lbl.set_text(if pt { "Iniciar Live" } else { "Start Live" });
        set_image_asset(&c.live_img, ICON_LIVE, "media-playback-start-symbolic");
        c.live_btn.remove_css_class("live-active");
        c.live_btn.set_tooltip_text(Some(if pt { "Iniciar transmissão ao vivo" } else { "Start live stream" }));
    }
}

fn start_recording_engine(ui: &Ui, from_live: bool) -> bool {
    if ui.media.record.get() != RecordState::Idle {
        return false;
    }
    let record = ui.settings.borrow().record.clone();
    match engine::start_record(ui, &record) {
        Ok(_) => {
            ui.media.record.set(RecordState::Recording);
            ui.media.record_with_live.set(from_live);
            sync_stage_controls(ui);
            true
        }
        Err(e) => {
            let pt = ui.settings.borrow().language_pt;
            info_dialog(
                ui,
                if pt { "Erro ao iniciar gravação" } else { "Could not start recording" },
                &e,
            );
            false
        }
    }
}

fn start_recording(ui: &Ui) {
    let _ = start_recording_engine(ui, false);
}

fn toggle_record_pause(ui: &Ui) {
    match ui.media.record.get() {
        RecordState::Idle => {
            start_recording(ui);
            return;
        }
        RecordState::Recording => match engine::set_record_paused(ui, true) {
            Ok(()) => ui.media.record.set(RecordState::Paused),
            Err(e) => {
                let pt = ui.settings.borrow().language_pt;
                info_dialog(
                    ui,
                    if pt { "Não foi possível pausar" } else { "Could not pause" },
                    &e,
                );
                return;
            }
        },
        RecordState::Paused => match engine::set_record_paused(ui, false) {
            Ok(()) => ui.media.record.set(RecordState::Recording),
            Err(e) => {
                let pt = ui.settings.borrow().language_pt;
                info_dialog(
                    ui,
                    if pt { "Não foi possível retomar" } else { "Could not resume" },
                    &e,
                );
                return;
            }
        },
    }
    sync_stage_controls(ui);
}

fn stop_recording(ui: &Ui) {
    if ui.media.record.get() == RecordState::Idle && ui.engine.recorder.borrow().is_none() {
        return;
    }
    ui.media.record.set(RecordState::Idle);
    ui.media.record_with_live.set(false);
    *ui.engine.rec_path.borrow_mut() = None;
    sync_stage_controls(ui);
    // Finalização do MP4 e diálogo correm fora da thread GTK; o estado visual
    // muda imediatamente para o botão responder ao clique.
    engine::stop_recorder_async(ui, true);
}
fn start_live(ui: &Ui, record_also: bool) {
    if ui.media.live.get() {
        return;
    }
    // O botão alterna imediatamente para "Encerrar Live" (feedback visual e
    // proteção contra cliques duplicados); o arranque do motor não bloqueia
    // a thread GTK.
    ui.media.live.set(true);
    ui.engine.live_attempts.set(0);
    *ui.engine.live_retry_at.borrow_mut() = None;
    sync_stage_controls(ui);
    let live = ui.settings.borrow().live.clone();
    match engine::start_stream(ui, &live) {
        Ok(()) => {
            if !ui.media.live.get() {
                return;
            }
            let auto_record = ui.settings.borrow().live.record_simultaneous;
            if (record_also || auto_record) && ui.media.record.get() == RecordState::Idle {
                let _ = start_recording_engine(ui, true);
            }
            sync_stage_controls(ui);
        }
        Err(e) => {
            ui.media.live.set(false);
            sync_stage_controls(ui);
            let pt = ui.settings.borrow().language_pt;
            info_dialog(
                ui,
                if pt { "Erro ao iniciar Live" } else { "Could not start Live" },
                &e,
            );
        }
    }
}

fn stop_live(ui: &Ui) {
    if !ui.media.live.get() {
        return;
    }
    ui.media.live.set(false);
    *ui.engine.live_retry_at.borrow_mut() = None;
    ui.engine.live_attempts.set(0);
    sync_stage_controls(ui);
    engine::stop_streamer_async(ui);
    if ui.media.record_with_live.get() {
        stop_recording(ui);
    } else {
        sync_stage_controls(ui);
    }
}
fn update_chat_window(ui: &Ui) {
    let active = ui.media.chat.get();
    if active {
        if let Some(w) = ui.chat_dialog.borrow().as_ref() {
            w.present();
            return;
        }
        let pt = ui.settings.borrow().language_pt;
        let win = gtk::Window::builder()
            .title(if pt { "Chat da Live" } else { "Live Chat" })
            .default_width(330)
            .default_height(380)
            .build();
        let root = boxed(V, 8, "panel");
        root.add_css_class("lc-root");
        root.set_margin_top(12);
        root.set_margin_bottom(12);
        root.set_margin_start(12);
        root.set_margin_end(12);
        root.append(&label(if pt { "Chat da Live" } else { "Live Chat" }, "title"));
        let hint = label(
            if pt {
                "Mensagens da transmissão aparecem aqui durante a Live."
            } else {
                "Stream messages appear here while you are live."
            },
            "dim",
        );
        hint.set_wrap(true);
        hint.set_xalign(0.0);
        root.append(&hint);
        let sample = boxed(V, 6, "live-subpanel");
        for (author, msg) in [
            ("Solmus", if pt { "Bem-vindos à transmissão no Livecore Studio!" } else { "Welcome to the Livecore Studio stream!" }),
            ("Lucas_BR", if pt { "Qualidade 1080p60 lisíssima!" } else { "Super smooth 1080p60 quality!" }),
        ] {
            let line = label(&format!("{}: {}", author, msg), "");
            line.set_wrap(true);
            line.set_xalign(0.0);
            sample.append(&line);
        }
        root.append(&sample);
        root.append(&spacer());
        let close_row = boxed(H, 6, "");
        close_row.append(&spacer());
        let close = button(if pt { "Fechar" } else { "Close" }, "accent");
        close_row.append(&close);
        root.append(&close_row);
        {
            let ui2 = ui.clone();
            let w2 = win.clone();
            close.connect_clicked(move |_| {
                {
                    let mut guard = ui2.chat_dialog.borrow_mut();
                    if guard.as_ref().map(|x| x == &w2).unwrap_or(false) {
                        *guard = None;
                    }
                }
                w2.close();
                if ui2.media.chat.get() {
                    ui2.media.chat.set(false);
                    sync_stage_controls(&ui2);
                }
            });
        }
        {
            let ui2 = ui.clone();
            let w2 = win.clone();
            win.connect_close_request(move |_| {
                {
                    let mut guard = ui2.chat_dialog.borrow_mut();
                    if guard.as_ref().map(|x| x == &w2).unwrap_or(false) {
                        *guard = None;
                    }
                }
                if ui2.media.chat.get() {
                    ui2.media.chat.set(false);
                    sync_stage_controls(&ui2);
                }
                glib::Propagation::Proceed
            });
        }
        win.set_child(Some(&root));
        keep_window(ui, win.clone());
        esc_closes(&win);
        *ui.chat_dialog.borrow_mut() = Some(win.clone());
        win.present();
    } else {
        let existing = ui.chat_dialog.borrow_mut().take();
        if let Some(w) = existing {
            w.close();
        }
    }
}

fn record_context_items(ui: &Ui) -> Vec<CtxItem> {
    let pt = ui.settings.borrow().language_pt;
    let rec = ui.media.record.get();
    let mut items = Vec::new();
    let start_label = if pt { "Iniciar gravação" } else { "Start recording" };
    if rec == RecordState::Idle {
        let u = ui.clone();
        items.push(CtxItem::Action(start_label.to_string(), Rc::new(move || start_recording(&u))));
    } else {
        items.push(CtxItem::Disabled(start_label.to_string()));
    }
    let pause_label = if rec == RecordState::Paused {
        if pt { "Retomar gravação" } else { "Resume recording" }
    } else if pt {
        "Pausar gravação"
    } else {
        "Pause recording"
    };
    if rec != RecordState::Idle {
        let u = ui.clone();
        items.push(CtxItem::Action(pause_label.to_string(), Rc::new(move || toggle_record_pause(&u))));
    } else {
        items.push(CtxItem::Disabled(pause_label.to_string()));
    }
    let stop_label = if pt { "Encerrar gravação" } else { "End recording" };
    if rec != RecordState::Idle {
        let u = ui.clone();
        items.push(CtxItem::Action(stop_label.to_string(), Rc::new(move || stop_recording(&u))));
    } else {
        items.push(CtxItem::Disabled(stop_label.to_string()));
    }
    items.push(CtxItem::Sep);
    {
        let u = ui.clone();
        items.push(CtxItem::Action(
            if pt { "Abrir pasta de destino" } else { "Open destination folder" }.to_string(),
            Rc::new(move || open_recordings_folder(&u)),
        ));
    }
    {
        let u = ui.clone();
        items.push(CtxItem::Action(
            if pt { "Configurar gravação..." } else { "Configure recording..." }.to_string(),
            Rc::new(move || open_record_settings_window(&u)),
        ));
    }
    items
}

fn live_context_items(ui: &Ui) -> Vec<CtxItem> {
    let pt = ui.settings.borrow().language_pt;
    let live = ui.media.live.get();
    let start_label = if pt { "Iniciar Live" } else { "Start Live" };
    let start_rec_label = if pt { "Iniciar e Gravar Live" } else { "Start and Record Live" };
    let end_label = if pt { "Encerrar Live" } else { "End Live" };
    let config_label = if pt { "Configuração da Live" } else { "Live Configuration" };
    let mut items = Vec::new();
    if !live {
        let u = ui.clone();
        items.push(CtxItem::Action(start_label.to_string(), Rc::new(move || start_live(&u, false))));
    } else {
        items.push(CtxItem::Disabled(start_label.to_string()));
    }
    if !live {
        let u = ui.clone();
        items.push(CtxItem::Action(start_rec_label.to_string(), Rc::new(move || start_live(&u, true))));
    } else {
        items.push(CtxItem::Disabled(start_rec_label.to_string()));
    }
    if live {
        let u = ui.clone();
        items.push(CtxItem::Action(end_label.to_string(), Rc::new(move || stop_live(&u))));
    } else {
        items.push(CtxItem::Disabled(end_label.to_string()));
    }
    {
        let u = ui.clone();
        items.push(CtxItem::Action(
            if pt { "Ir para servidor" } else { "Go to server" }.to_string(),
            Rc::new(move || open_live_server(&u)),
        ));
    }
    items.push(CtxItem::Sep);
    {
        let u = ui.clone();
        items.push(CtxItem::Action(config_label.to_string(), Rc::new(move || open_live_settings_window(&u))));
    }
    items
}

fn expand_user_path(raw: &str) -> PathBuf {
    let t = raw.trim();
    if t == "~" {
        glib::home_dir()
    } else if let Some(rest) = t.strip_prefix("~/") {
        glib::home_dir().join(rest)
    } else {
        PathBuf::from(t)
    }
}

fn open_recordings_folder(ui: &Ui) {
    let raw = ui.settings.borrow().record.output_dir.clone();
    let dir = expand_user_path(&raw);
    if let Err(e) = fs::create_dir_all(&dir) {
        let pt = ui.settings.borrow().language_pt;
        let msg = if pt {
            format!("Não foi possível criar a pasta de destino:\n{}\n\n{}", dir.display(), e)
        } else {
            format!("Could not create destination folder:\n{}\n\n{}", dir.display(), e)
        };
        info_dialog(ui, if pt { "Pasta de destino" } else { "Destination folder" }, &msg);
        return;
    }
    if let Err(e) = Command::new("xdg-open").arg(&dir).spawn() {
        let pt = ui.settings.borrow().language_pt;
        let msg = if pt {
            format!("Pasta de destino:\n{}\n\nNão foi possível abrir automaticamente: {}", dir.display(), e)
        } else {
            format!("Destination folder:\n{}\n\nCould not open automatically: {}", dir.display(), e)
        };
        info_dialog(ui, if pt { "Pasta de destino" } else { "Destination folder" }, &msg);
    }
}

#[derive(Clone)]
struct Ui {
    state: Rc<RefCell<AppState>>,
    area: gtk::DrawingArea,
    overlay: gtk::Overlay,
    layers: gtk::Box,
    cards: Rc<RefCell<HashMap<u64, gtk::Box>>>,
    titles: Rc<RefCell<HashMap<u64, gtk::Label>>>,
    card_starts: Rc<RefCell<HashMap<u64, CardFn>>>,
    card_finishes: Rc<RefCell<HashMap<u64, FinishFn>>>,
    editor: Rc<RefCell<Option<CanvasEdit>>>,
    extra_windows: Rc<RefCell<Vec<gtk::Window>>>,
    view: Rc<RefCell<View>>,
    zoom_label: Rc<RefCell<Option<gtk::Label>>>,
    css: Rc<gtk::CssProvider>,
    settings: Rc<RefCell<Settings>>,
    controls: Rc<RefCell<Option<TopControls>>>,
    settings_dialog: Rc<RefCell<Option<SettingsDialogState>>>,
    live_settings_dialog: Rc<RefCell<Option<gtk::Window>>>,
    stream_key_dialog: Rc<RefCell<Option<gtk::Window>>>,
    record_settings_dialog: Rc<RefCell<Option<gtk::Window>>>,
    chat_dialog: Rc<RefCell<Option<gtk::Window>>>,
    media: MediaState,
    engine: engine::EngineState,
    stage_controls: Rc<RefCell<Option<StageControls>>>,
    /// AspectFrame do palco (proporção acompanha o canvas horizontal/vertical).
    stage_frame: Rc<RefCell<Option<gtk::AspectFrame>>>,
    /// Janela "Nova Sessão" (templates iniciais) para evitar duplicados.
    welcome_dialog: Rc<RefCell<Option<gtk::Window>>>,
    audio_config_dialog: Rc<RefCell<Option<gtk::Window>>>,
    audio_engine: audio::EngineHandle,
    panels: Rc<RefCell<Option<Panels>>>,
    i18n: Rc<RefCell<Vec<TrEntry>>>,
    i18n_lang_pt: Rc<Cell<bool>>,
    syncing: Rc<Cell<bool>>,
    display_pairs: Rc<RefCell<Vec<DisplayPair>>>,
    /// Filtros expandidos por id de camada (seta ao lado de "Filtros").
    filters_open: Rc<RefCell<HashSet<u64>>>,
    filter_views: Rc<RefCell<HashMap<u64, FilterView>>>,
    /// Janela única de controlo dos efeitos de vídeo (Filtros).
    fx_window: Rc<RefCell<Option<fx_ui::FxWindowController>>>,
    /// Snapshots atómicos publicados para o pipeline de vídeo por camada.
    layer_fx_shared: Rc<RefCell<HashMap<u64, Arc<fx_ui::LayerFxShared>>>>,
    /// Barras de rolagem do palco quando o zoom ultrapassa a área visível.
    stage_scroll_h: gtk::Adjustment,
    stage_scroll_v: gtk::Adjustment,
    stage_scroll_bars: Rc<RefCell<Option<(gtk::Scrollbar, gtk::Scrollbar)>>>,
    scroll_syncing: Rc<Cell<bool>>,
    /// Última posição do ponteiro sobre o palco (âncora do zoom por scroll/+/-).
    pointer: Rc<RefCell<Option<(f64, f64)>>>,
    /// Modificadores (Ctrl/Shift/Alt) atualmente pressionados, para os atalhos
    /// de roda do mouse mesmo quando o backend não os informa no evento.
    mods: Rc<Cell<gdk::ModifierType>>,
    /// Captura ao vivo (auxiliar Python + frames decodificados).
    capture: capture::CaptureHub,
    capture_dialog: Rc<RefCell<Option<gtk::Window>>>,
    capture_bindings: Rc<RefCell<HashMap<u64, capture::CaptureBinding>>>,
    capture_surfaces: Rc<RefCell<HashMap<u64, capture::CaptureSurface>>>,
    capture_last_serial: Rc<Cell<u64>>,
    capture_sources_busy: Rc<Cell<bool>>,
    capture_info: Rc<RefCell<Option<serde_json::Value>>>,
    capture_window_active: Rc<Cell<bool>>,
    /// Camadas com um acquire em curso (evita pedidos duplicados).
    capture_pending: Rc<RefCell<HashSet<u64>>>,
    /// Próxima tentativa de reconexão automática de câmera por camada.
    camera_retry_after: Rc<RefCell<HashMap<u64, Instant>>>,
    /// Último JSON de cena gravado (para autosave só quando algo mudou).
    scene_saved: Rc<RefCell<String>>,
    /// Cenas independentes (cada uma com a sua composição) e respetiva cena ativa.
    scenes: Rc<RefCell<SceneStore>>,
    /// Contentor dos botões/abas de cena na barra de cenas.
    scene_bar_box: Rc<RefCell<Option<gtk::Box>>>,
    /// Evita disparar troca de cena ao atualizar os botões programaticamente.
    scene_bar_syncing: Rc<Cell<bool>>,
    /// Callbacks dos canais do mixer para refletir os efeitos de áudio (FX)
    /// da cena ativa sempre que se troca de cena ou se aplicam definições.
    audio_fx_sync: Rc<RefCell<Vec<Rc<dyn Fn()>>>>,
}

impl Ui {
    fn refresh(&self) {
        {
            let st = self.state.borrow();
            let cards = self.cards.borrow();
            let titles = self.titles.borrow();
            for obj in &st.objects {
                self.sync_layer_filters(obj.id);
                if let Some(card) = cards.get(&obj.id) {
                    if st.selected.contains(&obj.id) { card.add_css_class("selected"); } else { card.remove_css_class("selected"); }
                    if st.hovered == Some(obj.id) { card.add_css_class("hovered"); } else { card.remove_css_class("hovered"); }
                    let preview = (st.dragging_objects && st.selected.contains(&obj.id)) || st.layer_dragging == Some(obj.id);
                    card.set_opacity(if preview { 0.45 } else if !obj.visible { 0.55 } else { 1.0 });
                }
                if let Some(t) = titles.get(&obj.id) {
                    if t.text().as_str() != obj.name { t.set_text(&obj.name); }
                }
            }
        }
        self.area.queue_draw();
        self.sync_fx_window();
    }

    fn sync_fx_window(&self) {
        let ctrl = self.fx_window.borrow().as_ref().cloned();
        if let Some(ctrl) = ctrl {
            ctrl.sync_active(self);
        }
    }

    fn layer_fx_shared(&self, id: u64) -> Arc<fx_ui::LayerFxShared> {
        let existing = self.layer_fx_shared.borrow().get(&id).cloned();
        if let Some(s) = existing {
            return s;
        }
        let s = Arc::new(fx_ui::LayerFxShared::new());
        self.layer_fx_shared.borrow_mut().insert(id, s.clone());
        s
    }

    /// Publica o estado tipado (parâmetros + ativo/bypass) da camada no
    /// snapshot atómico lido pelo pipeline de vídeo.
    fn publish_layer_fx(&self, id: u64) {
        let Some(obj) = self.object(id) else { return; };
        let shared = self.layer_fx_shared(id);
        let enabled: [bool; fx_ui::FX_COUNT] =
            std::array::from_fn(|i| obj.effects.iter().any(|f| f == fx_ui::FX_DEFS[i].id));
        shared.store(&obj.fx, &enabled);
    }

    /// Abre/foca a janela única de FX na aba do filtro indicado.
    fn open_fx_window_for(&self, effect_kind: &str, layer_id: Option<u64>) {
        fx_ui::open_for_effect(self, effect_kind, layer_id);
    }

    fn layer_filters_open(&self, id: u64) -> bool {
        self.filters_open.borrow().contains(&id)
    }

    fn toggle_layer_filters(&self, id: u64) {
        if self.object(id).is_none() { return; }
        {
            let mut open = self.filters_open.borrow_mut();
            if !open.remove(&id) {
                open.insert(id);
            }
        }
        self.refresh();
    }

    /// Aplica/remove um filtro na camada e mantém o painel Camadas em sincronia.
    fn set_layer_filter(&self, id: u64, filter: &str, enabled: bool) {
        let Some(obj) = self.object(id) else { return; };
        let has = obj.effects.iter().any(|f| f == filter);
        if has == enabled {
            if enabled {
                self.filters_open.borrow_mut().insert(id);
                self.refresh();
            }
            return;
        }
        self.push_undo();
        {
            let mut st = self.state.borrow_mut();
            if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                if enabled {
                    if !o.effects.iter().any(|f| f == filter) {
                        o.effects.push(filter.to_string());
                    }
                } else if let Some(pos) = o.effects.iter().position(|f| f == filter) {
                    o.effects.remove(pos);
                }
            }
        }
        if enabled {
            self.filters_open.borrow_mut().insert(id);
        }
        self.publish_layer_fx(id);
        self.refresh();
    }

    /// Sincroniza a secção Filtros do cartão da camada (seta, contador e lista
    /// vertical de filtros inseridos), sem reconstruir o cartão inteiro.
    fn sync_layer_filters(&self, id: u64) {
        let Some(view) = self.filter_views.borrow().get(&id).cloned() else { return; };
        let effects = self.object(id).map(|o| o.effects).unwrap_or_default();
        let open = self.layer_filters_open(id);
        if view.last_open == open && view.last_effects == effects {
            return;
        }
        view.arrow.set_icon_name(if open { "pan-down-symbolic" } else { "pan-end-symbolic" });
        view.arrow.set_tooltip_text(Some(if open { "Retrair filtros" } else { "Expandir filtros" }));
        view.count.set_text(&format!("({})", effects.len()));
        view.count.set_visible(!effects.is_empty());
        view.list.set_visible(open);
        while let Some(c) = view.list.first_child() {
            view.list.remove(&c);
        }
        if open {
            if effects.is_empty() {
                let empty = label("Nenhum filtro aplicado", "dim");
                empty.set_halign(gtk::Align::Start);
                view.list.append(&empty);
            } else {
                for fx in &effects {
                    let row = boxed(H, 3, "layer-fx-row");
                    let open_btn = gtk::Button::new();
                    open_btn.add_css_class("flat");
                    open_btn.add_css_class("layer-fx-item");
                    open_btn.set_hexpand(true);
                    let content = boxed(H, 5, "layer-fx-item-row");
                    let fi = gtk::Image::from_icon_name("image-adjust-color-symbolic");
                    fi.set_pixel_size(13);
                    let fl = label(fx, "layer-fx-item-label");
                    fl.set_hexpand(true);
                    fl.set_xalign(0.0);
                    content.append(&fi);
                    content.append(&fl);
                    open_btn.set_child(Some(&content));
                    open_btn.set_tooltip_text(Some(&format!(
                        "Abrir parâmetros de {} (clique ou duplo clique) — configure na janela de Efeitos de Vídeo",
                        fx
                    )));
                    {
                        let ui_c = self.clone();
                        let fid = fx.clone();
                        open_btn.connect_clicked(move |_| {
                            ui_c.select_only(id);
                            ui_c.open_fx_window_for(&fid, Some(id));
                        });
                    }
                    let rm = gtk::Button::from_icon_name("window-close-symbolic");
                    rm.add_css_class("flat");
                    rm.add_css_class("layer-fx-remove");
                    rm.set_tooltip_text(Some(&format!("Remover filtro: {}", fx)));
                    {
                        let ui_c = self.clone();
                        let fid = fx.clone();
                        rm.connect_clicked(move |_| {
                            ui_c.set_layer_filter(id, &fid, false);
                        });
                    }
                    row.append(&open_btn);
                    row.append(&rm);
                    view.list.append(&row);
                }
            }
        }
        if let Some(v) = self.filter_views.borrow_mut().get_mut(&id) {
            v.last_effects = effects;
            v.last_open = open;
        }
    }

    // -----------------------------------------------------------------------
    // Cenas independentes (composição própria; saída de gravação/live comum)
    // -----------------------------------------------------------------------

    /// Sincroniza os chips de FX do mixer com o estado atual da engine de áudio
    /// (ex.: após trocar de cena, que aplica os efeitos de áudio daquela cena).
    fn sync_audio_fx_controls(&self) {
        let fns: Vec<Rc<dyn Fn()>> = self.audio_fx_sync.borrow().clone();
        for f in fns {
            f();
        }
    }

    /// Publica os efeitos de vídeo de todas as camadas da cena ativa.
    fn publish_all_layer_fx(&self) {
        let ids: Vec<u64> = self.state.borrow().objects.iter().map(|o| o.id).collect();
        for id in ids {
            self.publish_layer_fx(id);
        }
    }

    /// Todas as camadas de todas as cenas (a cena ativa vem de `Ui::state`;
    /// as restantes das cópias guardadas no `SceneStore`).
    fn all_scene_objects(&self) -> Vec<SceneObject> {
        let mut out = self.state.borrow().objects.clone();
        let store = self.scenes.borrow();
        for (i, sc) in store.scenes.iter().enumerate() {
            if i == store.active {
                continue;
            }
            out.extend(sc.objects.iter().cloned());
        }
        out
    }

    /// Procura uma camada em qualquer cena (ativa ou guardada).
    fn object_any_scene(&self, id: u64) -> Option<SceneObject> {
        if let Some(o) = self.object(id) {
            return Some(o);
        }
        let store = self.scenes.borrow();
        for (i, sc) in store.scenes.iter().enumerate() {
            if i == store.active {
                continue;
            }
            if let Some(o) = sc.objects.iter().find(|o| o.id == id) {
                return Some(o.clone());
            }
        }
        None
    }

    /// Aplica uma alteração a uma camada da cena ativa ou de uma cena inativa.
    /// Devolve `Some(true)` para a cena ativa, `Some(false)` para uma cena
    /// inativa e `None` se a camada já não existir.
    fn update_object_any_scene(&self, id: u64, f: impl FnOnce(&mut SceneObject)) -> Option<bool> {
        {
            let mut st = self.state.borrow_mut();
            if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                f(o);
                return Some(true);
            }
        }
        let mut store = self.scenes.borrow_mut();
        let active = store.active;
        for (i, sc) in store.scenes.iter_mut().enumerate() {
            if i == active {
                continue;
            }
            if let Some(o) = sc.objects.iter_mut().find(|o| o.id == id) {
                f(o);
                return Some(false);
            }
        }
        None
    }

    /// Copia a composição da cena ativa (`Ui::state` + efeitos de áudio da
    /// engine) para a entrada correspondente no `SceneStore`.
    fn sync_active_scene(&self, include_history: bool) {
        let fx = snapshot_audio_fx(&self.audio_engine);
        let st = self.state.borrow();
        let mut store = self.scenes.borrow_mut();
        let next_obj = store.next_object_id;
        let idx = store.active;
        if let Some(sc) = store.scenes.get_mut(idx) {
            sc.objects = st.objects.clone();
            sc.next_id = st.next_id.max(next_obj);
            sc.audio_fx = fx;
            if include_history {
                sc.undo = st.undo.clone();
                sc.redo = st.redo.clone();
            }
        }
    }

    /// Carrega a cena marcada como ativa no `SceneStore` para `Ui::state`,
    /// aplicando os respetivos efeitos de áudio sem tocar nos trabalhos de
    /// gravação/live em curso (o compositor lê o novo estado no próximo quadro).
    fn apply_store_active_scene(&self) {
        let (entry, global_next) = {
            let store = self.scenes.borrow();
            let Some(sc) = store.scenes.get(store.active) else { return; };
            (sc.clone(), store.next_object_id)
        };
        let max_obj_next = entry.objects.iter().map(|o| o.id.saturating_add(1)).max().unwrap_or(1);
        let next_id = entry.next_id.max(global_next).max(max_obj_next).max(1);
        {
            let mut st = self.state.borrow_mut();
            st.objects = entry.objects;
            st.selected.clear();
            st.hovered = None;
            st.layer_dragging = None;
            st.dragging_objects = false;
            st.guide_x.clear();
            st.guide_y.clear();
            st.preview_rect = None;
            st.next_id = next_id;
            st.undo = entry.undo;
            st.redo = entry.redo;
        }
        {
            let mut store = self.scenes.borrow_mut();
            if next_id > store.next_object_id {
                store.next_object_id = next_id;
            }
        }
        {
            let mut s = self.settings.borrow_mut();
            s.audio.fx = entry.audio_fx.clone();
        }
        apply_audio_fx(&self.audio_engine, &entry.audio_fx);
        self.sync_audio_fx_controls();
        self.publish_all_layer_fx();
        capture::mark_restored_cameras_waiting(self);
        self.rebuild_layers();
        self.refresh();
    }

    /// Ativa a cena de índice `index` (clique na aba, menu ou Alt+1..5).
    /// A gravação e a live continuam a correr: apenas a composição ativa muda.
    fn switch_scene(&self, index: usize) -> bool {
        if index >= self.scenes.borrow().scenes.len() {
            return false;
        }
        self.cancel_all_edits();
        if self.scenes.borrow().active == index {
            self.refresh_scene_bar();
            return true;
        }
        self.sync_active_scene(true);
        self.scenes.borrow_mut().active = index;
        self.apply_store_active_scene();
        self.refresh_scene_bar();
        true
    }

    fn refresh_scene_bar(&self) {
        let Some(bar) = self.scene_bar_box.borrow().clone() else { return; };
        let (active, names): (usize, Vec<String>) = {
            let store = self.scenes.borrow();
            (store.active, store.scenes.iter().map(|s| s.name.clone()).collect())
        };
        self.scene_bar_syncing.set(true);
        let mut cur = bar.first_child();
        let mut i = 0usize;
        while let Some(w) = cur {
            if let Some(b) = w.downcast_ref::<gtk::ToggleButton>() {
                if let Some(name) = names.get(i) {
                    let label = if i == active {
                        format!("🔴 {}", name)
                    } else {
                        name.clone()
                    };
                    if b.label().map(|s| s.to_string()).as_deref() != Some(label.as_str()) {
                        b.set_label(&label);
                    }
                    b.set_active(i == active);
                }
                i += 1;
            }
            cur = w.next_sibling();
        }
        self.scene_bar_syncing.set(false);
    }

    fn rebuild_scene_bar(&self) {
        let Some(bar) = self.scene_bar_box.borrow().clone() else { return; };
        while let Some(child) = bar.first_child() {
            bar.remove(&child);
        }
        let (active, names): (usize, Vec<String>) = {
            let store = self.scenes.borrow();
            (store.active, store.scenes.iter().map(|s| s.name.clone()).collect())
        };
        let mut buttons: Vec<gtk::ToggleButton> = Vec::with_capacity(names.len());
        for (i, name) in names.iter().enumerate() {
            let label = if i == active { format!("🔴 {}", name) } else { name.clone() };
            let b = gtk::ToggleButton::with_label(&label);
            if let Some(first) = buttons.first() {
                b.set_group(Some(first));
            }
            let ui = self.clone();
            b.connect_clicked(move |_| {
                if ui.scene_bar_syncing.get() {
                    return;
                }
                ui.switch_scene(i);
            });
            attach_scene_menu(self, &b, i);
            bar.append(&b);
            buttons.push(b);
        }
        self.scene_bar_syncing.set(true);
        for (i, b) in buttons.iter().enumerate() {
            b.set_active(i == active);
        }
        self.scene_bar_syncing.set(false);
    }

    fn release_scene_resources(&self, sc: &SceneEntry) {
        for o in &sc.objects {
            capture::release_object_binding(self, o.id);
            self.layer_fx_shared.borrow_mut().remove(&o.id);
            self.filters_open.borrow_mut().remove(&o.id);
            self.filter_views.borrow_mut().remove(&o.id);
            self.capture_pending.borrow_mut().remove(&o.id);
            self.camera_retry_after.borrow_mut().remove(&o.id);
        }
    }

    fn rename_scene(&self, index: usize, name: &str) {
        let clean = name.trim();
        if clean.is_empty() {
            return;
        }
        let changed = {
            let mut store = self.scenes.borrow_mut();
            match store.scenes.get_mut(index) {
                Some(sc) => {
                    sc.name = clean.to_string();
                    true
                }
                None => false,
            }
        };
        if changed {
            self.refresh_scene_bar();
        }
    }

    /// Cria uma nova cena independente (composição vazia e cópia dos efeitos
    /// de áudio atuais como ponto de partida) e ativa-a.
    fn add_scene(&self) {
        self.cancel_all_edits();
        self.sync_active_scene(true);
        let pt = self.settings.borrow().language_pt;
        let mut store = self.scenes.borrow_mut();
        let number = next_scene_number(&store);
        let name = if pt { format!("Cena {}", number) } else { format!("Scene {}", number) };
        let id = store.next_scene_id.max(1);
        store.next_scene_id = id + 1;
        let next_obj = store.next_object_id;
        let fx = store
            .scenes
            .get(store.active)
            .map(|sc| sc.audio_fx.clone())
            .unwrap_or_default();
        store.scenes.push(SceneEntry::empty(id, name, next_obj, fx));
        store.active = store.scenes.len() - 1;
        drop(store);
        self.apply_store_active_scene();
        self.rebuild_scene_bar();
        self.refresh();
    }

    /// Exclui a cena indicada (mantém sempre pelo menos duas abas, como antes).
    fn delete_scene(&self, index: usize) {
        let len = self.scenes.borrow().scenes.len();
        if len <= 2 || index >= len {
            return;
        }
        self.cancel_all_edits();
        self.sync_active_scene(true);
        let (old_active, removed) = {
            let mut store = self.scenes.borrow_mut();
            let old = store.active;
            let removed = store.scenes.remove(index);
            if index < old {
                store.active = old - 1;
            } else if index == old {
                store.active = index.min(store.scenes.len() - 1);
            }
            (old, removed)
        };
        self.release_scene_resources(&removed);
        if index == old_active {
            self.apply_store_active_scene();
        }
        self.rebuild_scene_bar();
        self.refresh();
    }

    /// "Resetar Padrão": remove as cenas extra e volta à Cena 1, preservando
    /// a composição independente das duas primeiras cenas.
    fn reset_scenes_default(&self) {
        self.cancel_all_edits();
        self.sync_active_scene(true);
        let (old_active, removed) = {
            let mut store = self.scenes.borrow_mut();
            let old = store.active;
            let extra = if store.scenes.len() > 2 {
                store.scenes.split_off(2)
            } else {
                Vec::new()
            };
            store.active = 0;
            (old, extra)
        };
        for sc in &removed {
            self.release_scene_resources(sc);
        }
        if old_active != 0 {
            self.apply_store_active_scene();
        }
        self.rebuild_scene_bar();
        self.refresh();
    }

    // -----------------------------------------------------------------------
    // Histórico (desfazer / refazer)
    // -----------------------------------------------------------------------

    fn snapshot(&self) -> Snapshot {
        let st = self.state.borrow();
        Snapshot {
            objects: st.objects.clone(),
            selected: st.selected.clone(),
            next_id: st.next_id,
        }
    }

    fn push_snapshot(&self, snap: Snapshot) {
        let mut st = self.state.borrow_mut();
        st.undo.push(snap);
        if st.undo.len() > 60 {
            st.undo.remove(0);
        }
        st.redo.clear();
    }

    fn push_undo(&self) {
        let snap = self.snapshot();
        self.push_snapshot(snap);
    }

    // Snapshot do estado atual, mas com o nome antigo da camada (para edições
    // inline que já alteraram o objeto ao vivo durante a digitação).
    fn push_undo_with_object_name(&self, id: u64, old_name: &str) {
        let mut snap = self.snapshot();
        if let Some(o) = snap.objects.iter_mut().find(|o| o.id == id) {
            o.name = old_name.to_string();
        }
        self.push_snapshot(snap);
    }

    fn rebuild_layers(&self) {
        self.cards.borrow_mut().clear();
        self.titles.borrow_mut().clear();
        self.card_starts.borrow_mut().clear();
        self.card_finishes.borrow_mut().clear();
        self.filter_views.borrow_mut().clear();
        while let Some(child) = self.layers.first_child() {
            self.layers.remove(&child);
        }
        let objs: Vec<SceneObject> = {
            let st = self.state.borrow();
            st.objects.iter().rev().cloned().collect()
        };
        for obj in &objs {
            let card = self.build_layer_card(obj);
            self.cards.borrow_mut().insert(obj.id, card.clone());
            self.layers.append(&card);
        }
        self.refresh();
    }

    fn restore_snapshot(&self, snap: Snapshot) {
        self.cancel_all_edits();
        {
            let mut st = self.state.borrow_mut();
            st.objects = snap.objects;
            st.selected = snap.selected;
            st.next_id = snap.next_id;
            st.hovered = None;
            st.layer_dragging = None;
            st.dragging_objects = false;
        }
        let ids: Vec<u64> = self.state.borrow().objects.iter().map(|o| o.id).collect();
        for id in ids {
            self.publish_layer_fx(id);
        }
        capture::prune_capture_bindings(self);
        self.rebuild_layers();
    }

    fn undo(&self) -> bool {
        self.cancel_all_edits();
        let prev = { self.state.borrow_mut().undo.pop() };
        let Some(prev) = prev else { return false; };
        let cur = self.snapshot();
        {
            let mut st = self.state.borrow_mut();
            st.redo.push(cur);
            if st.redo.len() > 60 { st.redo.remove(0); }
        }
        self.restore_snapshot(prev);
        true
    }

    fn redo(&self) -> bool {
        self.cancel_all_edits();
        let next = { self.state.borrow_mut().redo.pop() };
        let Some(next) = next else { return false; };
        let cur = self.snapshot();
        {
            let mut st = self.state.borrow_mut();
            st.undo.push(cur);
            if st.undo.len() > 60 { st.undo.remove(0); }
        }
        self.restore_snapshot(next);
        true
    }

    // -----------------------------------------------------------------------
    // Zoom / deslocamento do palco
    // -----------------------------------------------------------------------

    fn view(&self) -> View {
        *self.view.borrow()
    }

    /// Limites de deslocamento da cena. Independentes do zoom: mesmo em 100%
    /// (ou menos) a cena pode ser movida, ficando sempre ao menos metade
    /// visível; com zoom alto os limites acompanham o tamanho ampliado.
    fn pan_limits(&self, zoom: f64) -> (f64, f64) {
        let (w, h) = self.stage_extent();
        let mx = (w * (zoom - 1.0) / 2.0).max(w * 0.5);
        let my = (h * (zoom - 1.0) / 2.0).max(h * 0.5);
        (mx, my)
    }

    fn clamp_view(&self, v: &mut View) {
        v.zoom = v.zoom.clamp(VIEW_ZOOM_MIN, VIEW_ZOOM_MAX);
        let (mx, my) = self.pan_limits(v.zoom);
        v.pan_x = v.pan_x.clamp(-mx, mx);
        v.pan_y = v.pan_y.clamp(-my, my);
    }

    fn set_view(&self, zoom: f64, pan_x: f64, pan_y: f64) {
        let z = {
            let mut v = self.view.borrow_mut();
            v.zoom = zoom;
            v.pan_x = pan_x;
            v.pan_y = pan_y;
            self.clamp_view(&mut v);
            v.zoom
        };
        if let Some(l) = self.zoom_label.borrow().as_ref() {
            l.set_text(&format!("{:.0}%", (z * 100.0).round()));
        }
        self.update_stage_scrollbars();
        self.area.queue_draw();
    }

    /// Proporção atual do palco conforme o canvas horizontal/vertical.
    fn stage_aspect(&self) -> f64 {
        canvas_aspect(&self.settings.borrow().live.canvas)
    }

    /// Atualiza a proporção do AspectFrame do palco após mudar o canvas.
    fn update_stage_aspect(&self) {
        let ratio = self.stage_aspect();
        if let Some(frame) = self.stage_frame.borrow().as_ref() {
            frame.set_ratio(ratio as f32);
        }
    }

    /// Dimensões da área visível do palco (fallback 16:9 antes do primeiro layout).
    fn stage_extent(&self) -> (f64, f64) {
        let w = self.area.width() as f64;
        let h = self.area.height() as f64;
        (if w > 0.0 { w } else { 640.0 }, if h > 0.0 { h } else { 360.0 })
    }

    /// Mantém as barras de rolagem do palco sincronizadas com zoom/pan.
    /// Cada barra aparece quando a cena ultrapassa a área visível nesse eixo.
    fn update_stage_scrollbars(&self) {
        let v = self.view();
        let (w, h) = self.stage_extent();
        let (mx, my) = self.pan_limits(v.zoom);
        let hw = w * v.zoom / 2.0;
        let hh = h * v.zoom / 2.0;
        let left = w / 2.0 + v.pan_x - hw;
        let right = w / 2.0 + v.pan_x + hw;
        let top = h / 2.0 + v.pan_y - hh;
        let bottom = h / 2.0 + v.pan_y + hh;
        let overflow_h = left < -0.5 || right > w + 0.5;
        let overflow_v = top < -0.5 || bottom > h + 0.5;
        self.scroll_syncing.set(true);
        let sync = |adj: &gtk::Adjustment, value: f64, upper: f64, page: f64| {
            let page = page.max(1.0);
            let upper = upper.max(page).max(1.0);
            if (adj.upper() - upper).abs() > 0.01 {
                adj.set_upper(upper);
            }
            if (adj.page_size() - page).abs() > 0.01 {
                adj.set_page_size(page);
            }
            let value = value.clamp(0.0, (upper - page).max(0.0));
            if (adj.value() - value).abs() > 0.01 {
                adj.set_value(value);
            }
        };
        sync(&self.stage_scroll_h, mx - v.pan_x, 2.0 * mx + w, w);
        sync(&self.stage_scroll_v, my - v.pan_y, 2.0 * my + h, h);
        self.scroll_syncing.set(false);
        if let Some((hb, vb)) = self.stage_scroll_bars.borrow().as_ref() {
            if hb.is_visible() != overflow_h {
                hb.set_visible(overflow_h);
            }
            if vb.is_visible() != overflow_v {
                vb.set_visible(overflow_v);
            }
        }
    }

    /// Aplica zoom multiplicativo mantendo fixo o ponto (sx, sy) da tela —
    /// a área sob o ponteiro do mouse continua no mesmo lugar da cena.
    fn zoom_at(&self, sx: f64, sy: f64, factor: f64) {
        let (w, h) = self.stage_extent();
        let v = self.view();
        let z2 = (v.zoom * factor).clamp(VIEW_ZOOM_MIN, VIEW_ZOOM_MAX);
        if (z2 - v.zoom).abs() < 1e-9 {
            return;
        }
        let ax = sx.clamp(0.0, w);
        let ay = sy.clamp(0.0, h);
        let lx = (ax - w / 2.0 - v.pan_x) / v.zoom.max(0.01);
        let ly = (ay - h / 2.0 - v.pan_y) / v.zoom.max(0.01);
        let pan_x = ax - w / 2.0 - lx * z2;
        let pan_y = ay - h / 2.0 - ly * z2;
        self.set_view(z2, pan_x, pan_y);
    }

    fn zoom_step(&self, delta: f64) {
        let (w, h) = self.stage_extent();
        let (sx, sy) = self.pointer.borrow().unwrap_or((w / 2.0, h / 2.0));
        let factor = if delta >= 0.0 { 1.12 } else { 1.0 / 1.12 };
        self.zoom_at(sx, sy, factor);
    }

    fn view_fit(&self) {
        self.set_view(1.0, 0.0, 0.0);
    }

    fn pan_view_to(&self, pan_x: f64, pan_y: f64) {
        let v = self.view();
        self.set_view(v.zoom, pan_x, pan_y);
    }

    // Converte coordenadas de tela (pixels da área) em coordenadas lógicas do
    // palco (mesma escala usada por draw_scene antes do zoom).
    fn view_to_logical(&self, v: View, sx: f64, sy: f64, w: f64, h: f64) -> (f64, f64) {
        (
            (sx - w / 2.0 - v.pan_x) / v.zoom + w / 2.0,
            (sy - h / 2.0 - v.pan_y) / v.zoom + h / 2.0,
        )
    }

    fn view_to_screen(&self, v: View, lx: f64, ly: f64, w: f64, h: f64) -> (f64, f64) {
        (
            (lx - w / 2.0) * v.zoom + w / 2.0 + v.pan_x,
            (ly - h / 2.0) * v.zoom + h / 2.0 + v.pan_y,
        )
    }

    fn object(&self, id: u64) -> Option<SceneObject> {
        self.state.borrow().objects.iter().find(|o| o.id == id).cloned()
    }

    fn object_kind(&self, id: u64) -> Option<Kind> {
        self.object(id).map(|o| o.kind)
    }

    fn is_selected(&self, id: u64) -> bool {
        self.state.borrow().selected.contains(&id)
    }

    fn selected_origins(&self) -> Vec<(u64, f64, f64)> {
        let st = self.state.borrow();
        st.objects.iter().filter(|o| st.selected.contains(&o.id)).map(|o| (o.id, o.x, o.y)).collect()
    }

    fn select_only(&self, id: u64) {
        {
            let mut st = self.state.borrow_mut();
            st.selected.clear();
            st.selected.insert(id);
        }
        self.refresh();
    }

    fn add_select(&self, id: u64) {
        if self.state.borrow_mut().selected.insert(id) { self.refresh(); }
    }

    fn toggle_select(&self, id: u64) {
        {
            let mut st = self.state.borrow_mut();
            if !st.selected.remove(&id) { st.selected.insert(id); }
        }
        self.refresh();
    }

    fn select_all(&self) {
        {
            let mut st = self.state.borrow_mut();
            st.selected = st.objects.iter().map(|o| o.id).collect();
        }
        self.refresh();
    }

    fn clear_selection(&self) {
        self.state.borrow_mut().selected.clear();
        self.refresh();
    }

    fn set_objects_dragging(&self, on: bool) {
        {
            let mut st = self.state.borrow_mut();
            st.dragging_objects = on;
            if !on {
                st.guide_x.clear();
                st.guide_y.clear();
                st.preview_rect = None;
            }
        }
        self.refresh();
    }

    fn set_layer_drag(&self, id: Option<u64>) {
        self.state.borrow_mut().layer_dragging = id;
        self.refresh();
    }

    fn move_objects(&self, origins: &[(u64, f64, f64)], dx: f64, dy: f64) {
        let (aw, ah) = self.stage_extent();
        let z = self.view().zoom.max(0.01);
        // Limite de snap em fração do palco, constante em pixels de tela
        // independentemente do zoom.
        let thx = GUIDE_SNAP_PX / (aw * z);
        let thy = GUIDE_SNAP_PX / (ah * z);
        {
            let mut st = self.state.borrow_mut();
            // Caixa delimitadora da seleção na posição proposta.
            let mut min_x = f64::INFINITY;
            let mut min_y = f64::INFINITY;
            let mut max_x = f64::NEG_INFINITY;
            let mut max_y = f64::NEG_INFINITY;
            for (id, ox, oy) in origins {
                let Some(o) = st.objects.iter().find(|o| o.id == *id) else { continue };
                let nx = ox + dx;
                let ny = oy + dy;
                min_x = min_x.min(nx);
                min_y = min_y.min(ny);
                max_x = max_x.max(nx + o.w);
                max_y = max_y.max(ny + o.h);
            }
            if !min_x.is_finite() || !min_y.is_finite() {
                return;
            }
            // Alvos: bordas e centro do palco + bordas/centros dos demais
            // objetos visíveis que não estão sendo arrastados.
            let mut targets_x = vec![0.0, 0.5, 1.0];
            let mut targets_y = vec![0.0, 0.5, 1.0];
            for o in &st.objects {
                if !o.visible || st.selected.contains(&o.id) { continue; }
                targets_x.extend([o.x, o.x + o.w / 2.0, o.x + o.w]);
                targets_y.extend([o.y, o.y + o.h / 2.0, o.y + o.h]);
            }
            let (sdx, gx) = align_axis([min_x, (min_x + max_x) / 2.0, max_x], &targets_x, thx);
            let (sdy, gy) = align_axis([min_y, (min_y + max_y) / 2.0, max_y], &targets_y, thy);
            // Objetos podem ser arrastados para fora da resolução (ex.: deixar
            // apenas parte visível); o canvas assinala a parte cortada.
            for (id, ox, oy) in origins {
                if let Some(o) = st.objects.iter_mut().find(|o| o.id == *id) {
                    o.x = ox + dx + sdx;
                    o.y = oy + dy + sdy;
                }
            }
            st.guide_x = gx;
            st.guide_y = gy;
        }
        self.area.queue_draw();
    }

    // Procura a alça de redimensionamento sob o ponteiro (objetos selecionados,
    // do mais acima para o mais abaixo).
    fn handle_at(&self, sx: f64, sy: f64, w: f64, h: f64) -> Option<(u64, Handle)> {
        let (px, py) = self.view_to_logical(self.view(), sx, sy, w, h);
        let st = self.state.borrow();
        for obj in st.objects.iter().rev() {
            if !obj.visible || !st.selected.contains(&obj.id) { continue; }
            for handle in Handle::ALL {
                let (hx, hy) = handle.position_px(obj, w, h);
                let dx = px - hx;
                let dy = py - hy;
                if dx * dx + dy * dy <= HANDLE_HIT_PX * HANDLE_HIT_PX {
                    return Some((obj.id, handle));
                }
            }
        }
        None
    }

    // Redimensiona mantendo fixa a borda/canto oposto ao arrastado, com limite
    // mínimo e confinamento ao palco.
    fn resize_object(&self, id: u64, base: &SceneObject, handle: Handle, dxn: f64, dyn_: f64) {
        let mut left = base.x;
        let mut right = base.x + base.w;
        let mut top = base.y;
        let mut bottom = base.y + base.h;

        if handle.touches_left() {
            left = (base.x + dxn).clamp(0.0, (right - MIN_OBJ_SIZE).max(0.0));
        }
        if handle.touches_right() {
            right = (base.x + base.w + dxn).clamp((left + MIN_OBJ_SIZE).min(1.0), 1.0);
        }
        if handle.touches_top() {
            top = (base.y + dyn_).clamp(0.0, (bottom - MIN_OBJ_SIZE).max(0.0));
        }
        if handle.touches_bottom() {
            bottom = (base.y + base.h + dyn_).clamp((top + MIN_OBJ_SIZE).min(1.0), 1.0);
        }

        {
            let mut st = self.state.borrow_mut();
            if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                o.x = left;
                o.y = top;
                o.w = (right - left).max(MIN_OBJ_SIZE);
                o.h = (bottom - top).max(MIN_OBJ_SIZE);
            }
        }
        self.area.queue_draw();
    }

    fn default_rect(&self, kind: Kind) -> (f64, f64, f64, f64) {
        let n = self.state.borrow().objects.len() as f64;
        let off = (n % 6.0) * 0.035;
        let (x, y, w, h) = match kind {
            Kind::Camera => (0.66 - off, 0.62 - off, 0.28, 0.28),
            Kind::Text => (0.28 + off, 0.36 + off, 0.38, 0.15),
            Kind::Image => (0.10 + off, 0.12 + off, 0.40, 0.42),
            Kind::Video => (0.10 + off, 0.20 + off, 0.42, 0.28),
            Kind::Audio => (0.08 + off, 0.74 - off * 0.5, 0.28, 0.12),
            Kind::Window => (0.28 + off, 0.18 + off, 0.44, 0.34),
            Kind::Slides => (0.14 + off, 0.14 + off, 0.46, 0.36),
            Kind::Generic => (0.34 + off, 0.36 + off, 0.30, 0.20),
        };
        (x.clamp(0.0, 1.0 - w), y.clamp(0.0, 1.0 - h), w, h)
    }

    // Cria o objeto e sua camada, sem alterar a seleção.
    fn new_object(&self, kind: Kind, name: &str, source: Option<String>, rect: (f64, f64, f64, f64)) -> u64 {
        let id = {
            let mut st = self.state.borrow_mut();
            let mut store = self.scenes.borrow_mut();
            // Ids globalmente únicos entre cenas (a cena ativa pode ter sido
            // restaurada por undo/redo com um next_id mais antigo).
            let id = st.next_id.max(store.next_object_id);
            st.next_id = id + 1;
            store.next_object_id = id + 1;
            st.objects.push(SceneObject {
                id,
                kind,
                name: name.to_string(),
                source,
                x: rect.0,
                y: rect.1,
                w: rect.2,
                h: rect.3,
                visible: true,
                mask: "none".to_string(),
                frame: "none".to_string(),
                effects: Vec::new(),
                fx: fx_ui::LayerFxState::default(),
                capture_device: None,
                capture_name: None,
            });
            id
        };
        let obj = self.object(id).expect("objeto recém-criado");
        let card = self.build_layer_card(&obj);
        self.cards.borrow_mut().insert(id, card.clone());
        // O topo do painel mostra a camada da frente (objetos são desenhados
        // na ordem do vetor; o último é o mais à frente).
        self.layers.prepend(&card);
        self.publish_layer_fx(id);
        self.refresh();
        id
    }

    fn add_object(&self, kind: Kind, name: &str, source: Option<String>, rect: (f64, f64, f64, f64)) -> u64 {
        self.push_undo();
        let id = self.new_object(kind, name, source, rect);
        self.select_only(id);
        id
    }

    fn add_kind(&self, kind: Kind, name: &str, source: Option<String>) -> u64 {
        let rect = self.default_rect(kind);
        self.add_object(kind, name, source, rect)
    }

    fn rename_object(&self, id: u64, name: &str) {
        {
            let mut st = self.state.borrow_mut();
            if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                o.name = name.to_string();
            }
        }
        self.refresh();
    }

    fn duplicate_object(&self, id: u64) {
        if let Some(o) = self.object(id) {
            self.push_undo();
            let new_name = format!("{} (cópia)", o.name);
            let rect = ((o.x + 0.035).min(1.0 - o.w).max(0.0), (o.y + 0.035).min(1.0 - o.h).max(0.0), o.w, o.h);
            let new_id = self.new_object(o.kind, &new_name, o.source.clone(), rect);
            {
                let mut st = self.state.borrow_mut();
                if let Some(n) = st.objects.iter_mut().find(|x| x.id == new_id) {
                    n.mask = o.mask.clone();
                    n.frame = o.frame.clone();
                    n.effects = o.effects.clone();
                    n.fx = o.fx.clone();
                    n.capture_device = o.capture_device.clone();
                    n.capture_name = o.capture_name.clone();
                }
            }
            self.publish_layer_fx(new_id);
            self.select_only(new_id);
        }
    }

    fn duplicate_selected(&self) {
        let objs: Vec<SceneObject> = {
            let st = self.state.borrow();
            st.objects.iter().filter(|o| st.selected.contains(&o.id)).cloned().collect()
        };
        if objs.is_empty() { return; }
        self.push_undo();
        let mut new_ids = Vec::new();
        for o in &objs {
            let new_name = format!("{} (cópia)", o.name);
            let rect = ((o.x + 0.035).min(1.0 - o.w).max(0.0), (o.y + 0.035).min(1.0 - o.h).max(0.0), o.w, o.h);
            let new_id = self.new_object(o.kind, &new_name, o.source.clone(), rect);
            {
                let mut st = self.state.borrow_mut();
                if let Some(n) = st.objects.iter_mut().find(|x| x.id == new_id) {
                    n.mask = o.mask.clone();
                    n.frame = o.frame.clone();
                    n.effects = o.effects.clone();
                    n.fx = o.fx.clone();
                    n.capture_device = o.capture_device.clone();
                    n.capture_name = o.capture_name.clone();
                }
            }
            self.publish_layer_fx(new_id);
            new_ids.push(new_id);
        }
        {
            let mut st = self.state.borrow_mut();
            st.selected = new_ids.into_iter().collect();
        }
        self.refresh();
    }

    fn delete_object_raw(&self, id: u64) {
        {
            let mut st = self.state.borrow_mut();
            st.objects.retain(|o| o.id != id);
            st.selected.remove(&id);
            if st.hovered == Some(id) { st.hovered = None; }
            if st.layer_dragging == Some(id) { st.layer_dragging = None; }
        }
        self.card_starts.borrow_mut().remove(&id);
        self.card_finishes.borrow_mut().remove(&id);
        if let Some(card) = self.cards.borrow_mut().remove(&id) {
            self.layers.remove(&card);
        }
        self.titles.borrow_mut().remove(&id);
        self.filter_views.borrow_mut().remove(&id);
        self.filters_open.borrow_mut().remove(&id);
        self.layer_fx_shared.borrow_mut().remove(&id);
        capture::release_object_binding(self, id);
        self.capture_pending.borrow_mut().remove(&id);
        self.camera_retry_after.borrow_mut().remove(&id);
        self.refresh();
    }

    // Exclui as camadas indicadas. Exclusão normal grava um snapshot para
    // desfazer; exclusão permanente limpa o histórico (não pode ser desfeita).
    fn delete_ids(&self, ids: &[u64], permanent: bool) {
        if ids.is_empty() { return; }
        self.cancel_all_edits();
        if permanent {
            let mut st = self.state.borrow_mut();
            st.undo.clear();
            st.redo.clear();
        } else {
            self.push_undo();
        }
        for id in ids {
            self.delete_object_raw(*id);
        }
    }

    fn delete_object(&self, id: u64) {
        self.delete_ids(&[id], false);
    }

    fn delete_selected(&self) {
        let ids: Vec<u64> = {
            let st = self.state.borrow();
            st.objects.iter().filter(|o| st.selected.contains(&o.id)).map(|o| o.id).collect()
        };
        self.delete_ids(&ids, false);
    }

    fn bring_to_front(&self, id: u64) {
        let can = {
            let st = self.state.borrow();
            st.objects.iter().position(|o| o.id == id).map_or(false, |p| p + 1 < st.objects.len())
        };
        if !can { return; }
        self.push_undo();
        {
            let mut st = self.state.borrow_mut();
            if let Some(pos) = st.objects.iter().position(|o| o.id == id) {
                let o = st.objects.remove(pos);
                st.objects.push(o);
            }
        }
        if let Some(card) = self.cards.borrow().get(&id).cloned() {
            self.layers.reorder_child_after(&card, None::<&gtk::Widget>);
        }
        self.refresh();
    }

    fn send_to_back(&self, id: u64) {
        let can = {
            let st = self.state.borrow();
            st.objects.iter().position(|o| o.id == id).map_or(false, |p| p > 0)
        };
        if !can { return; }
        self.push_undo();
        {
            let mut st = self.state.borrow_mut();
            if let Some(pos) = st.objects.iter().position(|o| o.id == id) {
                let o = st.objects.remove(pos);
                st.objects.insert(0, o);
            }
        }
        if let Some(card) = self.cards.borrow().get(&id).cloned() {
            self.layers.remove(&card);
            self.layers.append(&card);
        }
        self.refresh();
    }

    // Sobe uma camada de nível (em direção à frente / topo do painel).
    fn move_layer_up(&self, id: u64) {
        let can = {
            let st = self.state.borrow();
            st.objects.iter().position(|o| o.id == id).map_or(false, |i| i + 1 < st.objects.len())
        };
        if !can { return; }
        self.push_undo();
        {
            let mut st = self.state.borrow_mut();
            if let Some(i) = st.objects.iter().position(|o| o.id == id) {
                st.objects.swap(i, i + 1);
            }
        }
        if let Some(card) = self.cards.borrow().get(&id).cloned() {
            if let Some(prev) = card.prev_sibling() {
                let prevprev = prev.prev_sibling();
                self.layers.reorder_child_after(&card, prevprev.as_ref());
            }
        }
        self.refresh();
    }

    // Desce uma camada de nível (em direção à base / final do painel).
    fn move_layer_down(&self, id: u64) {
        let can = {
            let st = self.state.borrow();
            st.objects.iter().position(|o| o.id == id).map_or(false, |i| i > 0)
        };
        if !can { return; }
        self.push_undo();
        {
            let mut st = self.state.borrow_mut();
            if let Some(i) = st.objects.iter().position(|o| o.id == id) {
                st.objects.swap(i, i - 1);
            }
        }
        if let Some(card) = self.cards.borrow().get(&id).cloned() {
            if let Some(next) = card.next_sibling() {
                self.layers.reorder_child_after(&card, Some(&next));
            }
        }
        self.refresh();
    }

    fn hit_test(&self, x: i32, y: i32) -> Option<u64> {
        let (w, h) = (self.area.width() as f64, self.area.height() as f64);
        if w <= 0.0 || h <= 0.0 { return None; }
        let (lx, ly) = self.view_to_logical(self.view(), x as f64, y as f64, w, h);
        let (rx, ry) = (lx / w, ly / h);
        let st = self.state.borrow();
        st.objects.iter().rev()
            .find(|o| o.visible && rx >= o.x && rx <= o.x + o.w && ry >= o.y && ry <= o.y + o.h)
            .map(|o| o.id)
    }

    // Edição inline do texto diretamente na área da live (canvas)
    fn start_canvas_edit(&self, id: u64) {
        let Some(obj) = self.object(id) else { return };
        if obj.kind != Kind::Text { return; }
        self.finish_canvas_edit(true);

        let aw = if self.area.width() > 0 { self.area.width() as f64 } else { 640.0 };
        let ah = if self.area.height() > 0 { self.area.height() as f64 } else { 360.0 };
        let entry = gtk::Entry::new();
        entry.add_css_class("canvas-edit");
        entry.set_text(&obj.name);
        let v = self.view();
        let (sx, sy) = self.view_to_screen(v, obj.x * aw, obj.y * ah, aw, ah);
        let px = sx.clamp(0.0, (aw - 80.0).max(0.0));
        let py = sy.clamp(0.0, (ah - 34.0).max(0.0));
        entry.set_halign(gtk::Align::Start);
        entry.set_valign(gtk::Align::Start);
        entry.set_margin_start(px.round() as i32);
        entry.set_margin_top(py.round() as i32);
        entry.set_size_request(((obj.w * aw * v.zoom) as f64).clamp(160.0, (aw - px).max(160.0)) as i32, -1);
        self.overlay.add_overlay(&entry);
        *self.editor.borrow_mut() = Some(CanvasEdit { entry: entry.clone(), id, original: obj.name.clone() });
        self.select_only(id);

        {
            let ui = self.clone();
            entry.connect_changed(move |e| {
                let t = e.text().trim().to_string();
                if !t.is_empty() { ui.rename_object(id, &t); }
            });
        }
        {
            let ui = self.clone();
            entry.connect_activate(move |_| ui.finish_canvas_edit(true));
        }
        {
            let ui = self.clone();
            let focus = gtk::EventControllerFocus::new();
            focus.connect_leave(move |_| ui.finish_canvas_edit(true));
            entry.add_controller(focus);
        }
        let e = entry.clone();
        glib::idle_add_local_once(move || {
            let _ = e.grab_focus();
            e.select_region(0, -1);
        });
    }

    fn finish_canvas_edit(&self, commit: bool) {
        let edit = self.editor.borrow_mut().take();
        if let Some(edit) = edit {
            clear_focus_if_inside(edit.entry.upcast_ref());
            self.overlay.remove_overlay(&edit.entry);
            let new_name = edit.entry.text().trim().to_string();
            if commit && !new_name.is_empty() {
                if new_name != edit.original {
                    self.push_undo_with_object_name(edit.id, &edit.original);
                }
                self.rename_object(edit.id, &new_name);
            } else {
                self.rename_object(edit.id, &edit.original);
            }
        }
    }

    fn cancel_all_edits(&self) {
        let finishes: Vec<FinishFn> = self.card_finishes.borrow().values().cloned().collect();
        for f in finishes { f(false); }
        self.finish_canvas_edit(false);
    }

    // Menu de contexto unificado: usado na área útil (canvas) e no painel de
    // camadas (botão direito), espelhando buildUnifiedLayerActions do protótipo.
    fn object_menu(&self, id: u64) -> Vec<CtxItem> {
        let mut items = Vec::new();
        let Some(obj) = self.object(id) else { return items };
        let (selected_count, idx, total) = {
            let st = self.state.borrow();
            let idx = st.objects.iter().position(|o| o.id == id).unwrap_or(0);
            (st.selected.len(), idx, st.objects.len())
        };

        // Importar / Alterar Fonte
        items.push(CtxItem::Action(
            format!("Importar / Alterar Fonte ({})", kind_label(obj.kind)),
            source_action(self, &obj),
        ));
        if obj.kind == Kind::Window {
            let ui = self.clone();
            items.push(CtxItem::Action(
                tr_text(self, "Configurar Captura...", "Capture Settings...").to_string(),
                Rc::new(move || capture::open_capture_config_window(&ui)),
            ));
        }
        items.push(CtxItem::Sep);

        // Alinhamentos múltiplos
        if selected_count >= 2 {
            let n = selected_count;
            for (text, mode) in [
                (format!("Alinhar Múltiplos ({}): Esquerda", n), "left"),
                (format!("Alinhar Múltiplos ({}): Centro Horizontal", n), "centerX"),
                (format!("Alinhar Múltiplos ({}): Direita", n), "right"),
                (format!("Alinhar Múltiplos ({}): Superior", n), "top"),
                (format!("Alinhar Múltiplos ({}): Inferior", n), "bottom"),
            ] {
                let ui = self.clone();
                items.push(CtxItem::Action(text, Rc::new(move || align_selected(&ui, mode))));
            }
            items.push(CtxItem::Sep);
        }

        if obj.kind == Kind::Text {
            let ui = self.clone();
            items.push(CtxItem::Action("Editar texto  (F2 / Duplo clique)".to_string(), Rc::new(move || ui.start_canvas_edit(id))));
            items.push(CtxItem::Sep);
        }

        if let Some(start) = self.card_starts.borrow().get(&id).cloned() {
            items.push(CtxItem::Action("Renomear Camada  (F2)".to_string(), Rc::new(move || start())));
        }
        {
            let ui = self.clone();
            items.push(CtxItem::Action("Duplicar".to_string(), Rc::new(move || ui.duplicate_selected())));
        }
        {
            let ui = self.clone();
            let visible = obj.visible;
            items.push(CtxItem::Action(if visible { "Ocultar" } else { "Mostrar" }.to_string(), Rc::new(move || {
                ui.push_undo();
                {
                    let mut st = ui.state.borrow_mut();
                    if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                        o.visible = !o.visible;
                    }
                }
                ui.refresh();
            })));
        }
        {
            let ui = self.clone();
            items.push(CtxItem::Action("Ajustar à janela (Tela Cheia)".to_string(), Rc::new(move || {
                ui.push_undo();
                {
                    let mut st = ui.state.borrow_mut();
                    if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                        o.x = 0.0; o.y = 0.0; o.w = 1.0; o.h = 1.0;
                    }
                }
                ui.refresh();
            })));
        }
        {
            let ui = self.clone();
            let kind = obj.kind;
            items.push(CtxItem::Action("Restaurar Padrão (Desfazer Corte)".to_string(), Rc::new(move || {
                ui.push_undo();
                let rect = ui.default_rect(kind);
                {
                    let mut st = ui.state.borrow_mut();
                    if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                        o.x = rect.0; o.y = rect.1; o.w = rect.2; o.h = rect.3;
                        o.mask = "none".to_string();
                        o.frame = "none".to_string();
                    }
                }
                ui.refresh();
            })));
        }
        {
            let ui = self.clone();
            let del_label = if selected_count > 1 { format!("Excluir seleção ({})", selected_count) } else { "Excluir".to_string() };
            items.push(CtxItem::Action(del_label, Rc::new(move || {
                if ui.is_selected(id) { ui.delete_selected(); } else { ui.delete_object(id); }
            })));
        }
        items.push(CtxItem::Sep);

        // Reordenação: só faz sentido conforme existirem camadas acima/abaixo.
        if total > 1 {
            if idx + 1 < total {
                let ui = self.clone();
                items.push(CtxItem::Action("Mover para Cima (1 nível)".to_string(), Rc::new(move || ui.move_layer_up(id))));
                let ui = self.clone();
                items.push(CtxItem::Action("Mover para o Topo  (Shift + [)".to_string(), Rc::new(move || ui.bring_to_front(id))));
            }
            if idx > 0 {
                let ui = self.clone();
                items.push(CtxItem::Action("Mover para Baixo (1 nível)".to_string(), Rc::new(move || ui.move_layer_down(id))));
                let ui = self.clone();
                items.push(CtxItem::Action("Mover para o Final (Base)  (Shift + ])".to_string(), Rc::new(move || ui.send_to_back(id))));
            }
            items.push(CtxItem::Sep);
        }

        let accent = self.state.borrow().accent;
        let mut pos_buttons: Vec<CtxPositionButton> = Vec::with_capacity(LAYER_POSITIONS.len());
        for (pos_label, xk, yk) in LAYER_POSITIONS {
            let ui_click = self.clone();
            let ui_enter = self.clone();
            let ui_leave = self.clone();
            pos_buttons.push(CtxPositionButton {
                label: format!("Posicionar: {}", pos_label),
                xk,
                yk,
                on_click: Rc::new(move || set_layer_position(&ui_click, id, xk, yk)),
                on_enter: Rc::new(move || set_layer_position_preview(&ui_enter, id, xk, yk)),
                on_leave: Rc::new(move || clear_layer_position_preview(&ui_leave)),
            });
        }
        items.push(CtxItem::PositionGrid { columns: 4, accent, buttons: pos_buttons });
        items.push(CtxItem::Sep);

        {
            let ui = self.clone();
            let cur = obj.mask.clone();
            items.push(CtxItem::Action(
                format!("Recorte: Redondo / Triangular / Estrela / Nenhum — atual: {}", cur),
                Rc::new(move || cycle_layer_field(&ui, id, "mask")),
            ));
        }
        {
            let ui = self.clone();
            let cur = obj.frame.clone();
            items.push(CtxItem::Action(
                format!("Moldura: Contorno / Degradê / Brilho / Sombra — atual: {}", cur),
                Rc::new(move || cycle_layer_field(&ui, id, "frame")),
            ));
        }
        if shows_video_effects(obj.kind) {
            {
                let ui = self.clone();
                let open = self.layer_filters_open(id);
                items.push(CtxItem::Action(
                    format!("{}Mostrar/Ocultar Filtros", if open { "✓ " } else { "" }),
                    Rc::new(move || ui.toggle_layer_filters(id)),
                ));
            }
            {
                let ui = self.clone();
                items.push(CtxItem::Action(
                    "Configurar Filtros (LUT, Chroma Key, Color Key, SDR→HDR, Correção de Cor, Nitidez, Remoção de Ruído)...".to_string(),
                    Rc::new(move || open_layer_fx_panel(&ui, Some(id))),
                ));
            }
            for (fid, _desc) in VIDEO_FILTERS_DEF {
                let checked = obj.effects.iter().any(|f| f == fid);
                let ui = self.clone();
                items.push(CtxItem::Action(
                    format!("{}Filtro: {} — abrir parâmetros", if checked { "✓ " } else { "• " }, fid),
                    Rc::new(move || open_layer_effect(&ui, id, fid)),
                ));
            }
            items.push(CtxItem::Sep);
        }

        {
            let ui = self.clone();
            items.push(CtxItem::Action("Cor da Camada (Paleta & Auto-Degradê)".to_string(), layer_color_action(&ui)));
        }
        items.push(CtxItem::Sep);

        {
            let ui = self.clone();
            items.push(CtxItem::Action("Selecionar tudo".to_string(), Rc::new(move || ui.select_all())));
        }
        {
            let ui = self.clone();
            items.push(CtxItem::Action("Limpar seleção".to_string(), Rc::new(move || ui.clear_selection())));
        }
        items
    }

    fn build_layer_card(&self, obj: &SceneObject) -> gtk::Box {
        let ui = self.clone();
        let id = obj.id;
        let card = boxed(V, 6, "lc-card");
        card.set_widget_name(&id.to_string());

        let row = boxed(H, 4, "");
        let kind_icon = gtk::Image::from_icon_name(obj.kind.icon());
        kind_icon.set_pixel_size(16);
        row.append(&kind_icon);
        let title = label(&obj.name, "title");
        title.set_hexpand(true);
        title.set_ellipsize(gtk::pango::EllipsizeMode::End);
        let entry = gtk::Entry::new();
        entry.set_visible(false);
        entry.set_hexpand(true);
        row.append(&title);
        row.append(&entry);
        self.titles.borrow_mut().insert(id, title.clone());

        // Visibilidade
        let eye = icon(if obj.visible { "view-reveal-symbolic" } else { "view-conceal-symbolic" }, "Visibilidade");
        {
            let ui = ui.clone();
            let eye2 = eye.clone();
            eye.connect_clicked(move |_| {
                ui.push_undo();
                let visible = {
                    let mut st = ui.state.borrow_mut();
                    if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                        o.visible = !o.visible;
                        o.visible
                    } else { true }
                };
                eye2.set_icon_name(if visible { "view-reveal-symbolic" } else { "view-conceal-symbolic" });
                ui.refresh();
            });
        }
        let dup = icon("edit-copy-symbolic", "Duplicar");
        {
            let ui = ui.clone();
            dup.connect_clicked(move |_| ui.duplicate_object(id));
        }
        let del = icon("user-trash-symbolic", "Excluir");
        {
            let ui = ui.clone();
            del.connect_clicked(move |_| ui.delete_object(id));
        }
        for b in [&eye, &dup, &del] { row.append(b); }
        card.append(&row);

        // Secção "Filtros": ícone próprio, seta para expandir/retrair a lista
        // vertical de filtros aplicados e combo box "Filtros" para escolher
        // efeitos (LUT, Nitidez, etc.) e aplicá-los a esta camada.
        let filters_open = ui.layer_filters_open(id);
        let fx_section = boxed(V, 3, "layer-fx-section");
        let fx_head = boxed(H, 4, "layer-fx-head");
        let fx_arrow = gtk::Button::from_icon_name(if filters_open { "pan-down-symbolic" } else { "pan-end-symbolic" });
        fx_arrow.add_css_class("flat");
        fx_arrow.add_css_class("layer-fx-arrow");
        fx_arrow.set_tooltip_text(Some(if filters_open { "Retrair filtros" } else { "Expandir filtros" }));
        {
            let ui_c = ui.clone();
            fx_arrow.connect_clicked(move |_| ui_c.toggle_layer_filters(id));
        }
        let fx_icon = gtk::Image::from_icon_name("image-adjust-color-symbolic");
        fx_icon.set_pixel_size(14);
        fx_icon.add_css_class("layer-fx-icon");
        let fx_title = label("Filtros", "layer-fx-title");
        let fx_count = label(&format!("({})", obj.effects.len()), "dim layer-fx-count");
        fx_count.set_visible(!obj.effects.is_empty());
        let mut fx_items: Vec<String> = Vec::with_capacity(VIDEO_FILTERS_DEF.len() + 1);
        fx_items.push("Filtros".to_string());
        for (fid, _desc) in VIDEO_FILTERS_DEF {
            fx_items.push(fid.to_string());
        }
        let fx_refs: Vec<&str> = fx_items.iter().map(String::as_str).collect();
        let fx_combo = gtk::DropDown::from_strings(&fx_refs);
        fx_combo.set_selected(0);
        fx_combo.set_hexpand(true);
        fx_combo.add_css_class("layer-fx-combo");
        fx_combo.set_tooltip_text(Some("Filtros: escolha um efeito para aplicar à camada selecionada"));
        {
            let ui_c = ui.clone();
            let resetting = Rc::new(Cell::new(false));
            fx_combo.connect_selected_notify(move |d| {
                if resetting.get() { return; }
                let sel = d.selected() as usize;
                if sel == 0 || sel > VIDEO_FILTERS_DEF.len() { return; }
                let fid = VIDEO_FILTERS_DEF[sel - 1].0;
                ui_c.select_only(id);
                ui_c.set_layer_filter(id, fid, true);
                resetting.set(true);
                d.set_selected(0);
                resetting.set(false);
            });
        }
        fx_head.append(&fx_arrow);
        fx_head.append(&fx_icon);
        fx_head.append(&fx_title);
        fx_head.append(&fx_count);
        fx_head.append(&fx_combo);
        fx_section.append(&fx_head);
        let fx_list = boxed(V, 2, "layer-fx-list");
        fx_list.set_visible(filters_open);
        fx_section.append(&fx_list);
        card.append(&fx_section);
        ui.filter_views.borrow_mut().insert(id, FilterView {
            arrow: fx_arrow,
            count: fx_count,
            list: fx_list,
            last_effects: Vec::new(),
            last_open: !filters_open,
        });
        ui.sync_layer_filters(id);

        // Edição inline do nome da camada (1 clique com o esquerdo)
        let editing = Rc::new(Cell::new(false));
        let name_before = Rc::new(RefCell::new(obj.name.clone()));
        let finish: FinishFn = {
            let (ui, title, entry, editing, name_before) = (ui.clone(), title.clone(), entry.clone(), editing.clone(), name_before.clone());
            Rc::new(move |commit: bool| {
                if !editing.replace(false) { return; }
                clear_focus_if_inside(entry.upcast_ref());
                entry.set_visible(false);
                title.set_visible(true);
                if commit {
                    let new_name = entry.text().trim().to_string();
                    if !new_name.is_empty() {
                        let old = name_before.borrow().clone();
                        if new_name != old {
                            ui.push_undo_with_object_name(id, &old);
                        }
                        ui.rename_object(id, &new_name);
                    } else {
                        let old = name_before.borrow().clone();
                        ui.rename_object(id, &old);
                    }
                } else {
                    let old = name_before.borrow().clone();
                    ui.rename_object(id, &old);
                }
            })
        };
        let start: CardFn = {
            let (ui, title, entry, editing, name_before) = (ui.clone(), title.clone(), entry.clone(), editing.clone(), name_before.clone());
            Rc::new(move || {
                if editing.get() { return; }
                let cur = ui.object(id).map(|o| o.name).unwrap_or_default();
                *name_before.borrow_mut() = cur.clone();
                title.set_visible(false);
                entry.set_text(&cur);
                entry.set_visible(true);
                editing.set(true);
                let e = entry.clone();
                glib::idle_add_local_once(move || {
                    let _ = e.grab_focus();
                    e.select_region(0, -1);
                });
            })
        };
        self.card_starts.borrow_mut().insert(id, start.clone());
        self.card_finishes.borrow_mut().insert(id, finish.clone());

        {
            let f = finish.clone();
            entry.connect_activate(move |_| f(true));
        }
        {
            let f = finish.clone();
            let focus = gtk::EventControllerFocus::new();
            focus.connect_leave(move |_| f(true));
            entry.add_controller(focus);
        }
        {
            let ui = ui.clone();
            let editing = editing.clone();
            entry.connect_changed(move |e| {
                if editing.get() {
                    let t = e.text().trim().to_string();
                    if !t.is_empty() { ui.rename_object(id, &t); }
                }
            });
        }

        // Clique esquerdo: 1 clique seleciona (Ctrl/Shift = múltipla);
        // 2 cliques editam o nome da camada.
        let mods = Rc::new(Cell::new(gdk::ModifierType::empty()));
        let gc = gtk::GestureClick::new();
        gc.set_button(1);
        {
            let (ui, mods) = (ui.clone(), mods.clone());
            gc.connect_pressed(move |g, _, _, _| {
                let m = g.current_event_state();
                mods.set(m);
                let ctrl = m.contains(gdk::ModifierType::CONTROL_MASK) || m.contains(gdk::ModifierType::META_MASK);
                let shift = m.contains(gdk::ModifierType::SHIFT_MASK);
                if ctrl {
                    ui.toggle_select(id);
                } else if shift {
                    ui.add_select(id);
                } else {
                    ui.select_only(id);
                }
            });
        }
        {
            let (mods, start) = (mods.clone(), start.clone());
            gc.connect_released(move |_, n_press, _, _| {
                let m = mods.get();
                let plain = !m.contains(gdk::ModifierType::CONTROL_MASK)
                    && !m.contains(gdk::ModifierType::META_MASK)
                    && !m.contains(gdk::ModifierType::SHIFT_MASK);
                if plain && n_press >= 2 { start(); }
            });
        }
        card.add_controller(gc);

        // Botão direito: menu de contexto da camada
        let rc = gtk::GestureClick::new();
        rc.set_button(3);
        {
            let ui = ui.clone();
            let card2 = card.clone();
            rc.connect_pressed(move |_, _, x, y| {
                if !ui.is_selected(id) { ui.select_only(id); }
                let items = ui.object_menu(id);
                show_ctx(&card2, x, y, items);
            });
        }
        card.add_controller(rc);

        // Arrastar camada: prévia em baixa opacidade, volta ao normal ao soltar
        let source = gtk::DragSource::new();
        let c = card.clone();
        source.connect_prepare(move |_, _, _| {
            let index = std::iter::successors(c.prev_sibling(), |w| w.prev_sibling()).count() as u32;
            Some(gdk::ContentProvider::for_value(&index.to_value()))
        });
        {
            let ui = ui.clone();
            source.connect_drag_begin(move |_, _| ui.set_layer_drag(Some(id)));
        }
        {
            let ui = ui.clone();
            source.connect_drag_end(move |_, _, _| ui.set_layer_drag(None));
        }
        card.add_controller(source);
        card
    }
}

// ---------------------------------------------------------------------------
// Desenho do canvas (área da live)
// ---------------------------------------------------------------------------

/// Instantâneo imutável da cena (Send) enviado à thread dedicada de render
/// dos trabalhos de gravação/live. Os pixels das capturas são partilhados por
/// `Arc`, pelo que atualizar o instantâneo na UI é barato e nunca bloqueia o
/// laço GTK com o desenho/composição dos quadros 1080p.
#[derive(Clone)]
struct SceneRenderSnapshot {
    objects: Vec<SceneObject>,
    dark: bool,
    accent: (f64, f64, f64),
    captures: HashMap<u64, capture::CaptureSurface>,
}

fn build_scene_render_snapshot(ui: &Ui) -> SceneRenderSnapshot {
    let st = ui.state.borrow();
    let caps = ui.capture_surfaces.borrow();
    // Apenas as capturas das camadas da cena ativa entram no quadro composto;
    // as capturas das cenas inativas continuam vivas no hub, mas não são
    // copiadas para o instantâneo de render a cada quadro.
    let captures: HashMap<u64, capture::CaptureSurface> = st
        .objects
        .iter()
        .filter_map(|o| caps.get(&o.id).cloned().map(|s| (o.id, s)))
        .collect();
    SceneRenderSnapshot {
        objects: st.objects.clone(),
        dark: st.dark,
        accent: st.accent,
        captures,
    }
}

/// Renderiza um instantâneo da cena composta para BGRX (`bgr0`) no buffer
/// fornecido, reaproveitando a sua memória (sem alocar um `Vec` novo por
/// quadro). Devolve `false` se o Cairo não conseguir criar a superfície.
fn render_scene_snapshot_into(
    snap: &SceneRenderSnapshot,
    w: u32,
    h: u32,
    buf: &mut Vec<u32>,
) -> bool {
    render_scene_content_into(
        &snap.objects,
        snap.dark,
        snap.accent,
        &snap.captures,
        w,
        h,
        buf,
    )
}

/// Renderiza a cena composta (sem seleção/hover/alças) para um buffer BGRX
/// pronto para codificação (FFmpeg `bgr0`). O palco 16:9 é mapeado para as
/// dimensões de saída pedidas, preservando ordem de camadas, geometria,
/// capturas ao vivo (janela + câmera) e fundo.
#[cfg(test)]
fn render_scene_output(
    st: &AppState,
    captures: &HashMap<u64, capture::CaptureSurface>,
    w: u32,
    h: u32,
) -> Option<Vec<u32>> {
    render_scene_content(&st.objects, st.dark, st.accent, captures, w, h)
}

#[cfg(test)]
fn render_scene_content(
    objects: &[SceneObject],
    dark: bool,
    accent: (f64, f64, f64),
    captures: &HashMap<u64, capture::CaptureSurface>,
    w: u32,
    h: u32,
) -> Option<Vec<u32>> {
    let mut buf = Vec::new();
    if render_scene_content_into(objects, dark, accent, captures, w, h, &mut buf) {
        Some(buf)
    } else {
        None
    }
}

/// Renderiza a cena para BGRX reaproveitando `buf` (redimensiona apenas se
/// ainda não tiver o tamanho certo; em regime estável não há alocação).
fn render_scene_content_into(
    objects: &[SceneObject],
    dark: bool,
    accent: (f64, f64, f64),
    captures: &HashMap<u64, capture::CaptureSurface>,
    w: u32,
    h: u32,
    buf: &mut Vec<u32>,
) -> bool {
    let w = w.max(2) & !1;
    let h = h.max(2) & !1;
    let stride = (w as i32) * 4;
    // `Vec<u32>` garante o alinhamento de 4 bytes exigido pelo Cairo Rgb24;
    // cada u32 contém os bytes B,G,R,X (little-endian) = FFmpeg `bgr0`.
    buf.resize((w as usize) * (h as usize), 0);
    let Ok(surface) = (unsafe {
        cairo::ImageSurface::create_for_data_unsafe(
            buf.as_mut_ptr() as *mut u8,
            cairo::Format::Rgb24,
            w as i32,
            h as i32,
            stride,
        )
    }) else {
        return false;
    };
    let Ok(cr) = cairo::Context::new(&surface) else {
        return false;
    };
    let wf = w as f64;
    let hf = h as f64;
    if dark {
        cr.set_source_rgb(43.0 / 255.0, 46.0 / 255.0, 52.0 / 255.0);
    } else {
        cr.set_source_rgb(248.0 / 255.0, 249.0 / 255.0, 251.0 / 255.0);
    }
    cr.rectangle(0.0, 0.0, wf, hf);
    let _ = cr.fill();
    let _ = cr.save();
    cr.rectangle(0.0, 0.0, wf, hf);
    cr.clip();
    cr.set_line_join(cairo::LineJoin::Round);
    for obj in objects {
        if !obj.visible {
            continue;
        }
        draw_object(&cr, obj, wf, hf, false, false, false, dark, accent, captures);
    }
    let _ = cr.restore();
    drop(cr);
    surface.flush();
    true
}

fn draw_scene(
    cr: &cairo::Context,
    st: &AppState,
    w: f64,
    h: f64,
    zoom: f64,
    captures: &HashMap<u64, capture::CaptureSurface>,
) {
    // Fundo da cena aplicado SOMENTE na área da resolução escolhida (retângulo
    // 16:9 do palco). A região fora dela mantém o fundo do tema da interface
    // pintado pelo canvas antes da transformação de zoom/pan.
    if st.dark {
        cr.set_source_rgb(43.0 / 255.0, 46.0 / 255.0, 52.0 / 255.0);
    } else {
        cr.set_source_rgb(248.0 / 255.0, 249.0 / 255.0, 251.0 / 255.0);
    }
    cr.rectangle(0.0, 0.0, w, h);
    let _ = cr.fill();
    cr.set_line_join(cairo::LineJoin::Round);

    // 1ª passada: conteúdo dos objetos, na ordem de empilhamento.
    for obj in &st.objects {
        if !obj.visible { continue; }
        let selected = st.selected.contains(&obj.id);
        let hovered = st.hovered == Some(obj.id);
        let preview = (st.dragging_objects && selected) || st.layer_dragging == Some(obj.id);
        draw_object(cr, obj, w, h, selected, hovered, preview, st.dark, st.accent, captures);
    }

    // 1ª b: camada de baixa opacidade (cor dos botões/tema) sobre a parte
    // de cada objeto que ficou fora da área da resolução — será cortada na
    // gravação/transmissão.
    for obj in &st.objects {
        if obj.visible {
            draw_out_of_stage_tint(cr, obj, w, h, st.accent);
        }
    }

    // 2ª passada: contornos e alças sempre por cima de todos os objetos.
    // Assim o contorno de seleção/hover não fica encoberto por camadas superiores.
    for obj in &st.objects {
        if !obj.visible || !st.selected.contains(&obj.id) { continue; }
        let hovered = st.hovered == Some(obj.id);
        let preview = st.dragging_objects || st.layer_dragging == Some(obj.id);
        draw_object_overlay(cr, obj, w, h, true, hovered, preview, st.accent);
    }
    for obj in &st.objects {
        if !obj.visible || st.selected.contains(&obj.id) || st.hovered != Some(obj.id) { continue; }
        draw_object_overlay(cr, obj, w, h, false, true, false, st.accent);
    }

    // Prévia de destino do posicionamento: retângulo de baixa opacidade na
    // cor do tema indicando exatamente onde a camada ficará.
    if let Some((px, py, pw, ph)) = st.preview_rect {
        let _ = cr.save();
        cr.rectangle(px * w, py * h, pw * w, ph * h);
        cr.set_source_rgba(st.accent.0, st.accent.1, st.accent.2, 0.16);
        let _ = cr.fill_preserve();
        cr.set_source_rgba(st.accent.0, st.accent.1, st.accent.2, 0.85);
        cr.set_line_width(2.0);
        let _ = cr.stroke();
        let _ = cr.restore();
    }

    // 3ª passada: guias magnéticas por cima de tudo, finas e na cor do tema.
    draw_guides(cr, &st.guide_x, &st.guide_y, w, h, st.accent, zoom);
}

/// Pinta com a cor de destaque (baixa opacidade) a porção do objeto que está
/// fora do retângulo 0..w × 0..h da resolução, indicando o que será cortado.
fn draw_out_of_stage_tint(
    cr: &cairo::Context,
    obj: &SceneObject,
    w: f64,
    h: f64,
    accent: (f64, f64, f64),
) {
    let x = obj.x * w;
    let y = obj.y * h;
    let bw = obj.w * w;
    let bh = obj.h * h;
    let eps = 0.01;
    if x >= -eps && y >= -eps && x + bw <= w + eps && y + bh <= h + eps {
        return;
    }
    let _ = cr.save();
    cr.rectangle(x, y, bw, bh);
    let _ = cr.clip();
    cr.set_fill_rule(cairo::FillRule::EvenOdd);
    let big = (w + h + bw + bh + 100.0) * 2.0;
    cr.rectangle(-big, -big, big * 2.0, big * 2.0);
    cr.rectangle(0.0, 0.0, w, h);
    cr.set_source_rgba(accent.0, accent.1, accent.2, 0.30);
    let _ = cr.fill();
    let _ = cr.restore();
}

/// Desenha as guias magnéticas: linhas de 1 px de tela (compensando o zoom),
/// na cor de destaque escolhida pelo usuário.
fn draw_guides(
    cr: &cairo::Context,
    xs: &[f64],
    ys: &[f64],
    w: f64,
    h: f64,
    accent: (f64, f64, f64),
    zoom: f64,
) {
    if xs.is_empty() && ys.is_empty() {
        return;
    }
    let _ = cr.save();
    cr.set_source_rgba(accent.0, accent.1, accent.2, 0.95);
    cr.set_line_width(1.0 / zoom.max(0.01));
    for &gx in xs {
        let x = gx * w;
        cr.move_to(x, 0.0);
        cr.line_to(x, h);
        let _ = cr.stroke();
    }
    for &gy in ys {
        let y = gy * h;
        cr.move_to(0.0, y);
        cr.line_to(w, y);
        let _ = cr.stroke();
    }
    let _ = cr.restore();
}

fn draw_object_overlay(
    cr: &cairo::Context,
    obj: &SceneObject,
    w: f64,
    h: f64,
    selected: bool,
    _hovered: bool,
    preview: bool,
    accent: (f64, f64, f64),
) {
    let x = obj.x * w;
    let y = obj.y * h;
    let bw = obj.w * w;
    let bh = obj.h * h;

    let _ = cr.save();
    cr.set_line_join(cairo::LineJoin::Round);
    cr.set_source_rgba(accent.0, accent.1, accent.2, 1.0);
    cr.set_line_width(if selected { 3.0 } else { 2.0 });
    cr.rectangle(x - 2.0, y - 2.0, bw + 4.0, bh + 4.0);
    let _ = cr.stroke();

    if selected && !preview {
        let hs = HANDLE_DRAW_PX;
        for handle in Handle::ALL {
            let (hx, hy) = handle.position_px(obj, w, h);
            cr.rectangle(hx - hs / 2.0, hy - hs / 2.0, hs, hs);
            cr.set_source_rgb(1.0, 1.0, 1.0);
            let _ = cr.fill_preserve();
            cr.set_source_rgba(accent.0, accent.1, accent.2, 1.0);
            cr.set_line_width(1.5);
            let _ = cr.stroke();
        }
    }
    let _ = cr.restore();
}

fn draw_centered(cr: &cairo::Context, text: &str, cx: f64, y: f64) {
    if let Ok(e) = cr.text_extents(text) {
        cr.move_to(cx - e.width() / 2.0 - e.x_bearing(), y);
        let _ = cr.show_text(text);
    }
}

fn draw_placeholder(cr: &cairo::Context, x: f64, y: f64, bw: f64, bh: f64, base: (f64, f64, f64), icon: &str, title: &str, sub: &str, alpha: f64) {
    cr.rectangle(x, y, bw, bh);
    cr.set_source_rgba(base.0, base.1, base.2, 0.62 * alpha);
    let _ = cr.fill_preserve();
    cr.set_source_rgba(0.88, 0.90, 0.94, 0.85 * alpha);
    cr.set_line_width(1.2);
    let _ = cr.stroke();

    let _ = cr.save();
    cr.rectangle(x + 3.0, y + 3.0, (bw - 6.0).max(1.0), (bh - 6.0).max(1.0));
    cr.clip();
    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    let cx = x + bw / 2.0;

    cr.set_font_size((bh * 0.20).clamp(12.0, 38.0));
    cr.set_source_rgba(0.96, 0.97, 0.99, alpha);
    draw_centered(cr, icon, cx, y + bh * 0.34);

    let size_t = (bh * 0.13).clamp(10.0, 22.0);
    cr.set_font_size(size_t);
    draw_centered(cr, title, cx, y + bh * 0.59);

    if !sub.is_empty() {
        cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Normal);
        cr.set_font_size((bh * 0.085).clamp(8.0, 14.0));
        cr.set_source_rgba(0.82, 0.85, 0.90, 0.9 * alpha);
        draw_centered(cr, sub, cx, y + bh * 0.78);
    }
    let _ = cr.restore();
}

fn draw_object(
    cr: &cairo::Context,
    obj: &SceneObject,
    w: f64,
    h: f64,
    selected: bool,
    hovered: bool,
    preview: bool,
    dark: bool,
    accent: (f64, f64, f64),
    captures: &HashMap<u64, capture::CaptureSurface>,
) {
    let x = obj.x * w;
    let y = obj.y * h;
    let bw = obj.w * w;
    let bh = obj.h * h;
    let alpha = if preview { 0.36 } else { 1.0 };

    let _ = cr.save();
    match obj.kind {
        Kind::Camera => {
            if let Some(surf) = captures.get(&obj.id) {
                capture::draw_surface(cr, x, y, bw, bh, surf, alpha);
            } else {
                let sub = obj.source.clone().unwrap_or_else(|| "fonte não configurada".into());
                draw_placeholder(cr, x, y, bw, bh, (0.55, 0.10, 0.10), "📷", &obj.name, &sub, alpha);
            }
        }
        Kind::Text => {
            if selected || hovered {
                cr.rectangle(x, y, bw, bh);
                cr.set_source_rgba(accent.0, accent.1, accent.2, 0.14);
                let _ = cr.fill();
            }
            if dark {
                cr.set_source_rgba(0.95, 0.96, 0.98, alpha);
            } else {
                cr.set_source_rgba(0.09, 0.11, 0.14, alpha);
            }
            cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
            let mut size = (bh * 0.55).clamp(14.0, 72.0);
            let avail = (bw - 16.0).max(24.0);
            loop {
                cr.set_font_size(size);
                match cr.text_extents(&obj.name) {
                    Ok(e) if e.width() <= avail || size <= 10.0 => {
                        cr.move_to(x + (bw - e.width()) / 2.0 - e.x_bearing(), y + bh / 2.0 + size * 0.35);
                        let _ = cr.show_text(&obj.name);
                        break;
                    }
                    Ok(_) => size -= 2.0,
                    Err(_) => break,
                }
            }
        }
        Kind::Image => {
            let sub = obj.source.as_deref().and_then(|p| p.rsplit('/').next()).unwrap_or("");
            draw_placeholder(cr, x, y, bw, bh, (0.12, 0.18, 0.26), "🖼", &obj.name, sub, alpha);
        }
        Kind::Video => {
            let sub = obj.source.as_deref().and_then(|p| p.rsplit('/').next()).unwrap_or("");
            draw_placeholder(cr, x, y, bw, bh, (0.16, 0.12, 0.24), "▶", &obj.name, sub, alpha);
        }
        Kind::Audio => {
            let sub = obj.source.as_deref().and_then(|p| p.rsplit('/').next()).unwrap_or("");
            draw_placeholder(cr, x, y, bw, bh, (0.10, 0.22, 0.16), "♪", &obj.name, sub, alpha);
        }
        Kind::Window => {
            if let Some(surf) = captures.get(&obj.id) {
                // Captura ao vivo: o frame mais recente ocupa o retângulo da
                // camada (clip + cover, preservando a proporção da fonte).
                capture::draw_surface(cr, x, y, bw, bh, surf, alpha);
            } else {
                let sub = obj.source.clone().unwrap_or_else(|| "janela capturada".into());
                draw_placeholder(cr, x, y, bw, bh, (0.16, 0.16, 0.22), "▣", &obj.name, &sub, alpha);
            }
        }
        Kind::Slides => {
            let sub = obj.source.as_deref().and_then(|p| p.rsplit('/').next()).unwrap_or("");
            draw_placeholder(cr, x, y, bw, bh, (0.20, 0.16, 0.12), "▤", &obj.name, sub, alpha);
        }
        Kind::Generic => {
            draw_placeholder(cr, x, y, bw, bh, (0.15, 0.17, 0.20), "◇", &obj.name, "", alpha);
        }
    }

    let _ = cr.restore();
}

// ---------------------------------------------------------------------------
// Diálogos auxiliares do painel esquerdo
// ---------------------------------------------------------------------------

fn keep_window(ui: &Ui, win: gtk::Window) {
    if let Some(parent) = ui.area.root().and_downcast::<gtk::Window>() {
        win.set_transient_for(Some(&parent));
    }
    ui.extra_windows.borrow_mut().push(win);
}

fn choice_dialog(ui: &Ui, title: &str, subtitle: &str, choices: Vec<(String, Rc<dyn Fn()>)>) {
    let win = gtk::Window::builder().title(title).modal(true).default_width(460).default_height(380).build();
    let root = boxed(V, 8, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(14); root.set_margin_bottom(14); root.set_margin_start(14); root.set_margin_end(14);
    root.append(&label(title, "title"));
    let sub = label(subtitle, "dim");
    sub.set_wrap(true);
    root.append(&sub);

    let list = boxed(V, 6, "");
    for (text, action) in choices {
        let b = button(&text, "");
        b.set_halign(gtk::Align::Fill);
        b.set_tooltip_text(Some(&text));
        if let Some(l) = b.child().and_downcast::<gtk::Label>() { l.set_ellipsize(gtk::pango::EllipsizeMode::End); }
        let w = win.clone();
        b.connect_clicked(move |_| {
            action();
            w.close();
        });
        list.append(&b);
    }
    let scroll = gtk::ScrolledWindow::builder().child(&list).vexpand(true).min_content_height(180).build();
    root.append(&scroll);
    let cancel = button("Cancelar", "");
    let w = win.clone();
    cancel.connect_clicked(move |_| w.close());
    root.append(&cancel);

    win.set_child(Some(&root));
    keep_window(ui, win.clone());
    esc_closes(&win);
    win.present();
}

fn prompt_dialog(ui: &Ui, title: &str, initial: &str, on_ok: Rc<dyn Fn(String)>) {
    let win = gtk::Window::builder().title(title).modal(true).default_width(360).build();
    let root = boxed(V, 10, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(14); root.set_margin_bottom(14); root.set_margin_start(14); root.set_margin_end(14);
    root.append(&label(title, "title"));
    let entry = gtk::Entry::new();
    entry.set_text(initial);
    entry.set_activates_default(true);
    root.append(&entry);
    let row = boxed(H, 6, "");
    row.set_halign(gtk::Align::End);
    let cancel = button("Cancelar", "");
    good_click_close(cancel.clone(), win.clone());
    let ok = button("OK", "accent");
    row.append(&cancel);
    row.append(&ok);
    root.append(&row);
    {
        let w = win.clone();
        let e = entry.clone();
        let cb = on_ok.clone();
        ok.connect_clicked(move |_| {
            cb(e.text().to_string());
            w.close();
        });
    }
    {
        let w = win.clone();
        let cb = on_ok.clone();
        entry.connect_activate(move |e| {
            cb(e.text().to_string());
            w.close();
        });
    }
    win.set_child(Some(&root));
    keep_window(ui, win.clone());
    esc_closes(&win);
    win.present();
    let e = entry.clone();
    glib::idle_add_local_once(move || { let _ = e.grab_focus(); e.select_region(0, -1); });
}

fn good_click_close(b: gtk::Button, win: gtk::Window) {
    b.connect_clicked(move |_| win.close());
}

fn esc_closes(win: &gtk::Window) {
    let ek = gtk::EventControllerKey::new();
    let w = win.clone();
    ek.connect_key_pressed(move |_, keyval, _, _| {
        if keyval == gdk::Key::Escape { w.close(); glib::Propagation::Stop } else { glib::Propagation::Proceed }
    });
    win.add_controller(ek);
}

// ---------------------------------------------------------------------------
// Aparência, configurações persistentes e janela Configurações
// ---------------------------------------------------------------------------

fn tr_text(ui: &Ui, pt: &'static str, en: &'static str) -> &'static str {
    if ui.settings.borrow().language_pt { pt } else { en }
}

fn tr_label(ui: &Ui, pt: &'static str, en: &'static str, class: &str) -> gtk::Label {
    let l = label(tr_text(ui, pt, en), class);
    ui.i18n.borrow_mut().push(TrEntry { target: TrTarget::Label(l.clone()), pt, en });
    l
}

fn tr_button(ui: &Ui, pt: &'static str, en: &'static str, class: &str) -> gtk::Button {
    let b = button(tr_text(ui, pt, en), class);
    ui.i18n.borrow_mut().push(TrEntry { target: TrTarget::Button(b.clone()), pt, en });
    b
}

/// Aplica o modo de exibição (0 = ícone+texto, 1 = só ícone, 2 = só texto)
/// a todos os botões registados (ferramentas, mixer, etc.).
fn apply_display_mode(ui: &Ui, mode: u8) {
    let show_icon = mode != 2;
    let show_text = mode != 1;
    for pair in ui.display_pairs.borrow().iter() {
        pair.icon.set_visible(show_icon);
        pair.label.set_visible(show_text);
    }
}

/// Regista um par ícone+texto para o seletor global de exibição e aplica o
/// modo atual de imediato.
fn register_display_pair(ui: &Ui, image: &gtk::Image, label: &gtk::Label) {
    let mode = ui.settings.borrow().display_mode.min(2);
    image.set_visible(mode != 2);
    label.set_visible(mode != 1);
    ui.display_pairs.borrow_mut().push(DisplayPair { icon: image.clone(), label: label.clone() });
}

fn menu_name_pair(name: &str) -> (&'static str, &'static str) {
    match name {
        "Arquivo" => ("Arquivo", "File"),
        "Editar" => ("Editar", "Edit"),
        "Painel" => ("Painel", "Panel"),
        "Cenas" => ("Cenas", "Scenes"),
        "Camadas" => ("Camadas", "Layers"),
        "Live" => ("Live", "Live"),
        "Gravação" => ("Gravação", "Recording"),
        "Filtros" => ("Filtros", "Filters"),
        "Áudio" => ("Áudio", "Audio"),
        "Plugins" => ("Plugins", "Plugins"),
        "Templates" => ("Templates", "Templates"),
        "Contas" => ("Contas", "Accounts"),
        "Ajuda" => ("Ajuda", "Help"),
        _ => ("Configurações", "Settings"),
    }
}

fn set_dropdown_items(d: &gtk::DropDown, items: &[String], selected: u32) {
    let refs: Vec<&str> = items.iter().map(String::as_str).collect();
    let model = gtk::StringList::new(&refs);
    d.set_model(Some(&model));
    let want = selected.min(items.len().saturating_sub(1) as u32);
    if d.selected() != want {
        d.set_selected(want);
    }
}

fn refresh_i18n(ui: &Ui, s: &Settings) {
    let pt = s.language_pt;
    {
        let entries = ui.i18n.borrow();
        for e in entries.iter() {
            let text = if pt { e.pt } else { e.en };
            match &e.target {
                TrTarget::Label(l) => l.set_text(text),
                TrTarget::Button(b) => b.set_label(text),
            }
        }
    }
    if ui.i18n_lang_pt.get() != pt {
        ui.i18n_lang_pt.set(pt);
        if let Some(c) = ui.controls.borrow().as_ref() {
            let view_sel = c.view.selected();
            let scale_sel = c.scale.selected();
            let mode_sel = c.mode.selected();
            set_dropdown_items(&c.view, &view_labels(pt), view_sel);
            set_dropdown_items(&c.scale, &scale_labels(pt), scale_sel);
            set_dropdown_items(&c.mode, &theme_labels(pt), mode_sel);
        }
    }
}

fn sync_top_controls(ui: &Ui, s: &Settings) {
    let controls = ui.controls.borrow();
    let Some(c) = controls.as_ref() else {
        apply_display_mode(ui, s.display_mode.min(2));
        return;
    };
    let view_idx = s.display_mode.min(2) as u32;
    if c.view.selected() != view_idx {
        c.view.set_selected(view_idx);
    }
    apply_display_mode(ui, view_idx as u8);
    let scale_idx = s.scale_idx.min(SCALES.len() - 1) as u32;
    if c.scale.selected() != scale_idx {
        c.scale.set_selected(scale_idx);
    }
    let mode_idx = if s.dark { 0 } else { 1 };
    if c.mode.selected() != mode_idx {
        c.mode.set_selected(mode_idx);
    }
}

fn sync_settings_dialog(ui: &Ui, s: &Settings) {
    let mut guard = ui.settings_dialog.borrow_mut();
    let Some(d) = guard.as_mut() else { return; };
    let pt = s.language_pt;

    d.window.set_title(Some(if pt { "Configurações" } else { "Settings" }));
    d.title.set_text(if pt { "Configurações" } else { "Settings" });
    d.hint.set_text(if pt {
        "As alterações são aplicadas ao vivo. Use Aplicar para salvar."
    } else {
        "Changes are applied live. Use Apply to save."
    });
    d.lang_lbl.set_text(if pt { "Idioma" } else { "Language" });
    d.accent_lbl.set_text(if pt { "Cor de destaque dos botões" } else { "Button accent color" });
    d.font_lbl.set_text(if pt { "Fontes do sistema" } else { "System fonts" });
    d.icon_lbl.set_text(if pt { "Estilo de ícones" } else { "Icon style" });
    d.scale_lbl.set_text(if pt { "Escala da Interface e Textos" } else { "Interface & Text Scale" });
    d.theme_lbl.set_text(if pt { "Tema" } else { "Theme" });
    d.reset_btn.set_label(if pt { "Resetar layout padrão do sistema" } else { "Reset system default layout" });
    d.restore_btn.set_label(if pt { "Restaurar padrões" } else { "Restore defaults" });
    d.cancel_btn.set_label(if pt { "Cancelar" } else { "Cancel" });
    d.apply_btn.set_label(if pt { "Aplicar" } else { "Apply" });

    for c in &d.accents {
        let active = c.hex == s.accent;
        let name = if pt { c.name_pt } else { c.name_en };
        c.label.set_text(&if active { format!("✓ {}", name) } else { name.to_string() });
        c.button.set_tooltip_text(Some(&format!("{} · {}", c.hex, name)));
        if active {
            c.button.add_css_class("accent");
        } else {
            c.button.remove_css_class("accent");
        }
    }

    if d.shown_lang_pt.get() != pt {
        d.shown_lang_pt.set(pt);
        let icon_sel = d.icon.selected();
        let scale_sel = d.scale.selected();
        let theme_sel = d.theme.selected();
        set_dropdown_items(&d.icon, &icon_style_labels(pt), icon_sel);
        set_dropdown_items(&d.scale, &scale_labels(pt), scale_sel);
        set_dropdown_items(&d.theme, &theme_labels(pt), theme_sel);
    }

    let lang_idx = if s.language_pt { 0 } else { 1 };
    if d.lang.selected() != lang_idx { d.lang.set_selected(lang_idx); }
    let font_idx = s.font_index();
    if d.font.selected() != font_idx { d.font.set_selected(font_idx); }
    let icon_idx = if s.icon_outline { 0 } else { 1 };
    if d.icon.selected() != icon_idx { d.icon.set_selected(icon_idx); }
    let scale_idx = s.scale_idx.min(SCALES.len() - 1) as u32;
    if d.scale.selected() != scale_idx { d.scale.set_selected(scale_idx); }
    let theme_idx = if s.dark { 0 } else { 1 };
    if d.theme.selected() != theme_idx { d.theme.set_selected(theme_idx); }
}

fn apply_settings(ui: &Ui, s: &Settings) {
    let prev_sync = ui.syncing.get();
    ui.syncing.set(true);
    *ui.settings.borrow_mut() = s.clone();
    {
        let mut st = ui.state.borrow_mut();
        st.dark = s.dark;
        st.accent = s.accent_rgb();
    }
    theme(&ui.css, s);
    sync_top_controls(ui, s);
    refresh_i18n(ui, s);
    sync_settings_dialog(ui, s);
    sync_stage_controls(ui);
    ui.sync_audio_fx_controls();
    ui.update_stage_aspect();
    capture::apply_capture_settings(ui, &s.capture);
    ui.area.queue_draw();
    ui.syncing.set(prev_sync);
}

fn persist_current_settings(ui: &Ui) -> Result<(), String> {
    let s = ui.settings.borrow().clone();
    save_settings(&s)
}

fn reset_layout_defaults(ui: &Ui, persist: bool) {
    if let Some(p) = ui.panels.borrow().as_ref() {
        p.tools.set_visible(true);
        p.mixer.set_visible(true);
        p.layers.set_visible(true);
    }
    ui.view_fit();
    let mut s = ui.settings.borrow().clone();
    s.scale_idx = 2; // 100%
    s.display_mode = 0; // Ícones + Textos
    apply_settings(ui, &s);
    if persist {
        let _ = persist_current_settings(ui);
    }
}

fn focus_settings_dialog(ui: &Ui, focus: SettingsFocus) {
    if focus == SettingsFocus::None { return; }
    let ui2 = ui.clone();
    glib::idle_add_local_once(move || {
        let accent = ui2.settings.borrow().accent.clone();
        let guard = ui2.settings_dialog.borrow();
        let Some(d) = guard.as_ref() else { return; };
        let widget: Option<gtk::Widget> = match focus {
            SettingsFocus::Language => Some(d.lang.clone().upcast()),
            SettingsFocus::Accent => d.accents.iter().find(|c| c.hex == accent)
                .or_else(|| d.accents.first())
                .map(|c| c.button.clone().upcast()),
            SettingsFocus::Font => Some(d.font.clone().upcast()),
            SettingsFocus::Icon => Some(d.icon.clone().upcast()),
            SettingsFocus::Scale => Some(d.scale.clone().upcast()),
            SettingsFocus::None => None,
        };
        if let Some(w) = widget {
            let _ = w.grab_focus();
        }
    });
}

fn open_settings_window(ui: &Ui, focus: SettingsFocus) {
    if let Some(d) = ui.settings_dialog.borrow().as_ref() {
        d.window.present();
        focus_settings_dialog(ui, focus);
        return;
    }

    let current = ui.settings.borrow().clone();
    let snapshot = current.clone();
    let lang_pt = current.language_pt;

    let win = gtk::Window::builder()
        .title(tr_text(ui, "Configurações", "Settings"))
        .modal(true)
        .default_width(620)
        .build();
    let root = boxed(V, 12, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(14); root.set_margin_bottom(14);
    root.set_margin_start(14); root.set_margin_end(14);

    let title = label(tr_text(ui, "Configurações", "Settings"), "title");
    root.append(&title);
    let hint = label(
        tr_text(ui, "As alterações são aplicadas ao vivo. Use Aplicar para salvar.", "Changes are applied live. Use Apply to save."),
        "dim",
    );
    hint.set_wrap(true);
    root.append(&hint);

    let grid = gtk::Grid::builder().row_spacing(10).column_spacing(14).build();
    grid.set_hexpand(true);

    let lang_lbl = label(tr_text(ui, "Idioma", "Language"), "");
    let lang = gtk::DropDown::from_strings(&["PT-BR", "EN-US"]);
    lang.set_selected(if current.language_pt { 0 } else { 1 });
    lang.set_hexpand(true);
    grid.attach(&lang_lbl, 0, 0, 1, 1);
    grid.attach(&lang, 1, 0, 1, 1);

    let accent_lbl = label(tr_text(ui, "Cor de destaque dos botões", "Button accent color"), "");
    accent_lbl.set_valign(gtk::Align::Start);
    let accent_flow = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .max_children_per_line(4)
        .column_spacing(6)
        .row_spacing(6)
        .halign(gtk::Align::Start)
        .hexpand(true)
        .build();
    let mut accents = Vec::new();
    for (hex, name_pt, name_en) in ACCENT_CHOICES {
        let b = gtk::Button::new();
        b.add_css_class("color-pick");
        if hex == current.accent { b.add_css_class("accent"); }
        b.set_tooltip_text(Some(&format!("{} · {}", hex, if lang_pt { name_pt } else { name_en })));
        let row = boxed(H, 6, "");
        row.set_valign(gtk::Align::Center);
        let sw = gtk::DrawingArea::builder()
            .content_width(16)
            .content_height(16)
            .valign(gtk::Align::Center)
            .build();
        let rgb = parse_hex(hex).unwrap_or(ACCENT);
        sw.set_draw_func(move |_, cr, w, h| {
            cr.set_source_rgb(rgb.0, rgb.1, rgb.2);
            cr.rectangle(0.0, 0.0, w as f64, h as f64);
            let _ = cr.fill();
            cr.set_source_rgba(0.5, 0.5, 0.5, 0.7);
            cr.set_line_width(1.0);
            cr.rectangle(0.5, 0.5, (w as f64 - 1.0).max(0.0), (h as f64 - 1.0).max(0.0));
            let _ = cr.stroke();
        });
        row.append(&sw);
        let lbl = label(if lang_pt { name_pt } else { name_en }, "");
        row.append(&lbl);
        b.set_child(Some(&row));
        accent_flow.insert(&b, -1);
        {
            let ui2 = ui.clone();
            let hex2 = hex.to_string();
            b.connect_clicked(move |_| {
                let mut s = ui2.settings.borrow().clone();
                if s.accent == hex2 { return; }
                s.accent = hex2.clone();
                apply_settings(&ui2, &s);
            });
        }
        accents.push(AccentChoice {
            button: b,
            label: lbl,
            hex: hex.to_string(),
            name_pt,
            name_en,
        });
    }
    grid.attach(&accent_lbl, 0, 1, 1, 1);
    grid.attach(&accent_flow, 1, 1, 1, 1);

    let font_lbl = label(tr_text(ui, "Fontes do sistema", "System fonts"), "");
    let font_names: Vec<&str> = FONT_CHOICES.iter().map(|(name, _)| *name).collect();
    let font = gtk::DropDown::from_strings(&font_names);
    font.set_selected(current.font_index());
    font.set_hexpand(true);
    grid.attach(&font_lbl, 0, 2, 1, 1);
    grid.attach(&font, 1, 2, 1, 1);

    let icon_lbl = label(tr_text(ui, "Estilo de ícones", "Icon style"), "");
    let icon_items = icon_style_labels(lang_pt);
    let icon_refs: Vec<&str> = icon_items.iter().map(String::as_str).collect();
    let icon = gtk::DropDown::from_strings(&icon_refs);
    icon.set_selected(if current.icon_outline { 0 } else { 1 });
    icon.set_hexpand(true);
    grid.attach(&icon_lbl, 0, 3, 1, 1);
    grid.attach(&icon, 1, 3, 1, 1);

    let scale_lbl = label(tr_text(ui, "Escala da Interface e Textos", "Interface & Text Scale"), "");
    let scale_items = scale_labels(lang_pt);
    let scale_refs: Vec<&str> = scale_items.iter().map(String::as_str).collect();
    let scale = gtk::DropDown::from_strings(&scale_refs);
    scale.set_selected(current.scale_idx.min(SCALES.len() - 1) as u32);
    scale.set_hexpand(true);
    grid.attach(&scale_lbl, 0, 4, 1, 1);
    grid.attach(&scale, 1, 4, 1, 1);

    let theme_lbl = label(tr_text(ui, "Tema", "Theme"), "");
    let theme_items = theme_labels(lang_pt);
    let theme_refs: Vec<&str> = theme_items.iter().map(String::as_str).collect();
    let theme_dd = gtk::DropDown::from_strings(&theme_refs);
    theme_dd.set_selected(if current.dark { 0 } else { 1 });
    theme_dd.set_hexpand(true);
    grid.attach(&theme_lbl, 0, 5, 1, 1);
    grid.attach(&theme_dd, 1, 5, 1, 1);

    root.append(&grid);

    let reset_row = boxed(H, 8, "");
    let reset_btn = button(tr_text(ui, "Resetar layout padrão do sistema", "Reset system default layout"), "");
    reset_row.append(&reset_btn);
    root.append(&reset_row);

    let status = label("", "dim");
    status.set_wrap(true);
    root.append(&status);

    let buttons = boxed(H, 8, "");
    let restore_btn = button(tr_text(ui, "Restaurar padrões", "Restore defaults"), "");
    buttons.append(&restore_btn);
    buttons.append(&spacer());
    let cancel_btn = button(tr_text(ui, "Cancelar", "Cancel"), "");
    let apply_btn = button(tr_text(ui, "Aplicar", "Apply"), "accent");
    buttons.append(&cancel_btn);
    buttons.append(&apply_btn);
    root.append(&buttons);

    // Handlers: aplicam ao vivo, sem gravar até clicar em Aplicar.
    {
        let ui2 = ui.clone();
        lang.connect_selected_notify(move |d| {
            if ui2.syncing.get() { return; }
            let new_pt = d.selected() == 0;
            let mut s = ui2.settings.borrow().clone();
            if s.language_pt == new_pt { return; }
            s.language_pt = new_pt;
            apply_settings(&ui2, &s);
        });
    }
    {
        let ui2 = ui.clone();
        font.connect_selected_notify(move |d| {
            if ui2.syncing.get() { return; }
            let idx = d.selected() as usize;
            let Some((name, _)) = FONT_CHOICES.get(idx) else { return; };
            let new_font = name.to_string();
            let mut s = ui2.settings.borrow().clone();
            if s.font == new_font { return; }
            s.font = new_font;
            apply_settings(&ui2, &s);
        });
    }
    {
        let ui2 = ui.clone();
        icon.connect_selected_notify(move |d| {
            if ui2.syncing.get() { return; }
            let new_outline = d.selected() == 0;
            let mut s = ui2.settings.borrow().clone();
            if s.icon_outline == new_outline { return; }
            s.icon_outline = new_outline;
            apply_settings(&ui2, &s);
        });
    }
    {
        let ui2 = ui.clone();
        scale.connect_selected_notify(move |d| {
            if ui2.syncing.get() { return; }
            let idx = (d.selected() as usize).min(SCALES.len() - 1);
            let mut s = ui2.settings.borrow().clone();
            if s.scale_idx == idx { return; }
            s.scale_idx = idx;
            apply_settings(&ui2, &s);
        });
    }
    {
        let ui2 = ui.clone();
        theme_dd.connect_selected_notify(move |d| {
            if ui2.syncing.get() { return; }
            let new_dark = d.selected() == 0;
            let mut s = ui2.settings.borrow().clone();
            if s.dark == new_dark { return; }
            s.dark = new_dark;
            apply_settings(&ui2, &s);
        });
    }
    {
        let ui2 = ui.clone();
        reset_btn.connect_clicked(move |_| {
            reset_layout_defaults(&ui2, false);
            if let Some(d) = ui2.settings_dialog.borrow().as_ref() {
                d.status.set_text(tr_text(&ui2, "Layout padrão do sistema restaurado. Clique em Aplicar para salvar.", "System default layout restored. Click Apply to save."));
            }
        });
    }
    {
        let ui2 = ui.clone();
        restore_btn.connect_clicked(move |_| {
            let mut defaults = Settings::default();
            defaults.live = ui2.settings.borrow().live.clone();
            apply_settings(&ui2, &defaults);
            if let Some(d) = ui2.settings_dialog.borrow().as_ref() {
                d.status.set_text(tr_text(&ui2, "Padrões restaurados. Clique em Aplicar para salvar.", "Defaults restored. Click Apply to save."));
            }
        });
    }
    {
        let (ui2, w) = (ui.clone(), win.clone());
        apply_btn.connect_clicked(move |_| match persist_current_settings(&ui2) {
            Ok(()) => {
                *ui2.settings_dialog.borrow_mut() = None;
                w.close();
            }
            Err(e) => {
                let msg = if ui2.settings.borrow().language_pt {
                    format!("Não foi possível salvar as configurações: {}", e)
                } else {
                    format!("Could not save settings: {}", e)
                };
                if let Some(d) = ui2.settings_dialog.borrow().as_ref() {
                    d.status.set_text(&msg);
                }
            }
        });
    }
    {
        let (ui2, w) = (ui.clone(), win.clone());
        cancel_btn.connect_clicked(move |_| {
            let snap = {
                let mut d = ui2.settings_dialog.borrow_mut();
                if d.as_ref().map(|d| d.window == w).unwrap_or(false) {
                    d.take().map(|d| d.snapshot)
                } else {
                    None
                }
            };
            if let Some(snap) = snap {
                apply_settings(&ui2, &snap);
            }
            w.close();
        });
    }
    {
        let (ui2, w) = (ui.clone(), win.clone());
        win.connect_close_request(move |_| {
            let snap = {
                let mut d = ui2.settings_dialog.borrow_mut();
                if d.as_ref().map(|d| d.window == w).unwrap_or(false) {
                    d.take().map(|d| d.snapshot)
                } else {
                    None
                }
            };
            if let Some(snap) = snap {
                let cur = ui2.settings.borrow().clone();
                if cur != snap {
                    apply_settings(&ui2, &snap);
                }
            }
            glib::Propagation::Proceed
        });
    }

    let dialog_state = SettingsDialogState {
        window: win.clone(),
        snapshot,
        title,
        hint,
        lang_lbl,
        lang,
        accent_lbl,
        accents,
        font_lbl,
        font,
        icon_lbl,
        icon,
        scale_lbl,
        scale,
        theme_lbl,
        theme: theme_dd,
        reset_btn,
        status,
        restore_btn,
        cancel_btn,
        apply_btn,
        shown_lang_pt: Cell::new(lang_pt),
    };
    *ui.settings_dialog.borrow_mut() = Some(dialog_state);

    win.set_child(Some(&root));
    keep_window(ui, win.clone());
    esc_closes(&win);
    win.present();
    focus_settings_dialog(ui, focus);
}

// ---------------------------------------------------------------------------
// Live > Configurações: Stream / Encoder / Resolução / Áudio / Rede
// ---------------------------------------------------------------------------

fn live_studio_url(platform: &str) -> &'static str {
    match platform {
        "YouTube" => "https://studio.youtube.com/",
        "Twitch" => "https://dashboard.twitch.tv/",
        "Kick" => "https://kick.com/dashboard/stream",
        "TikTok" => "https://www.tiktok.com/live",
        "Instagram" | "Meta/Instagram" => "https://www.instagram.com/",
        "Facebook" => "https://www.facebook.com/live/producer",
        "X" => "https://studio.x.com/",
        "Discord" => "https://discord.com/",
        "Restream" => "https://app.restream.io/shows/",
        _ => "",
    }
}

fn platform_label(platform: &str) -> &str {
    match platform {
        "Restream" => "Restream.io",
        other => other,
    }
}

/// URL do servidor efetivamente usada pela live (configurada ou padrão).
fn live_effective_server(live: &LiveSettings) -> String {
    let configured = live.server_url.trim();
    if !configured.is_empty() {
        configured.to_string()
    } else {
        live_default_ingest(&live.platform).to_string()
    }
}

fn open_url_external(url: &str) -> Result<(), String> {
    Command::new("xdg-open")
        .arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| format!("Não foi possível abrir o navegador: {}", e))
}

const HELP_DISCORD_URL: &str = "https://discord.gg/yp6xeVXNv";
const HELP_YOUTUBE_URL: &str = "https://www.youtube.com/@unityimport?sub_confirmation=1";
const HELP_CONTRIBUTE_URL: &str =
    "https://nubank.com.br/cobrar/d3f480/6afa139c-effe-4354-b8ea-a24f342aba33";
const HELP_REPORT_URL: &str = "https://www.github.com/solmus";
const HELP_UPDATE_URL: &str = "https://www.github.com/solmus";

const README_EMBEDDED: &str = include_str!("../README.md");

/// Destino de cada ação do menu Ajuda (mesmos ids do protótipo HTML).
fn help_url(action: &str) -> Option<&'static str> {
    match action {
        "help-discord" => Some(HELP_DISCORD_URL),
        "help-youtube" => Some(HELP_YOUTUBE_URL),
        "help-contribute" => Some(HELP_CONTRIBUTE_URL),
        "help-report" => Some(HELP_REPORT_URL),
        "help-update" => Some(HELP_UPDATE_URL),
        _ => None,
    }
}

/// Conteúdo do README.md: tenta o ficheiro junto ao executável/projeto e usa
/// a cópia embutida no binário como fallback (instalações empacotadas).
fn readme_text() -> String {
    let mut candidates: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            candidates.push(dir.join("README.md"));
            if let Some(parent) = dir.parent() {
                candidates.push(parent.join("README.md"));
                if let Some(grand) = parent.parent() {
                    candidates.push(grand.join("README.md"));
                }
            }
        }
    }
    if let Ok(cwd) = std::env::current_dir() {
        candidates.push(cwd.join("README.md"));
    }
    for path in candidates {
        if let Ok(text) = fs::read_to_string(&path) {
            if !text.trim().is_empty() {
                return text;
            }
        }
    }
    README_EMBEDDED.to_string()
}

fn open_about_window(ui: &Ui) {
    let pt = ui.settings.borrow().language_pt;
    let win = gtk::Window::builder()
        .title(if pt { "Sobre o Livecore Studio" } else { "About Livecore Studio" })
        .modal(true)
        .default_width(680)
        .default_height(520)
        .build();
    let root = boxed(V, 10, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);
    root.append(&label(
        if pt { "Sobre o Livecore Studio" } else { "About Livecore Studio" },
        "title",
    ));
    let sub = label("README.md • github.com/solmus", "dim");
    sub.set_xalign(0.0);
    root.append(&sub);

    let text_view = gtk::TextView::new();
    text_view.set_editable(false);
    text_view.set_cursor_visible(false);
    text_view.set_wrap_mode(gtk::WrapMode::WordChar);
    text_view.set_left_margin(12);
    text_view.set_right_margin(12);
    text_view.set_top_margin(10);
    text_view.set_bottom_margin(10);
    text_view.buffer().set_text(&readme_text());
    let scroll = gtk::ScrolledWindow::builder()
        .child(&text_view)
        .vexpand(true)
        .hexpand(true)
        .min_content_height(320)
        .build();
    root.append(&scroll);

    let close = button(if pt { "Fechar" } else { "Close" }, "accent");
    close.set_halign(gtk::Align::End);
    let w = win.clone();
    close.connect_clicked(move |_| w.close());
    root.append(&close);
    win.set_child(Some(&root));
    win.set_default_widget(Some(&close));
    keep_window(ui, win.clone());
    esc_closes(&win);
    win.present();
}

fn help_link_item(
    ui: &Ui,
    action: &'static str,
    label: &'static str,
    shortcut: &'static str,
) -> TopItem {
    let ui2 = ui.clone();
    TopItem::Action {
        label: label.to_string(),
        shortcut: Some(shortcut),
        checked: false,
        action: Rc::new(move || {
            if let Some(url) = help_url(action) {
                if let Err(e) = open_url_external(url) {
                    info_dialog(&ui2, tr_text(&ui2, "Ajuda", "Help"), &e);
                }
            }
        }),
    }
}

fn help_menu_items(ui: &Ui) -> Vec<TopItem> {
    let ui_about = ui.clone();
    vec![
        help_link_item(
            ui,
            "help-discord",
            tr_text(ui, "Discord (Comunidade)", "Discord (Community)"),
            "URL",
        ),
        help_link_item(
            ui,
            "help-youtube",
            tr_text(ui, "YouTube (@unityimport)", "YouTube (@unityimport)"),
            "URL",
        ),
        help_link_item(
            ui,
            "help-contribute",
            tr_text(ui, "Contribuir (Nubank)", "Contribute (Nubank)"),
            "URL",
        ),
        TopItem::Sep,
        help_link_item(
            ui,
            "help-report",
            tr_text(ui, "Reportar (GitHub Solmus)", "Report (GitHub Solmus)"),
            "GitHub",
        ),
        help_link_item(
            ui,
            "help-update",
            tr_text(ui, "Atualizar (GitHub Solmus)", "Update (GitHub Solmus)"),
            "GitHub",
        ),
        TopItem::Sep,
        top_action_s(
            tr_text(ui, "Sobre (README.md)", "About (README.md)"),
            "Docs",
            move || open_about_window(&ui_about),
        ),
    ]
}

fn server_link_dialog(ui: &Ui, url: &str) {
    let pt = ui.settings.borrow().language_pt;
    let win = gtk::Window::builder()
        .title(if pt { "Servidor da Live" } else { "Live Server" })
        .modal(true)
        .default_width(520)
        .build();
    let root = boxed(V, 10, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);
    root.append(&label(if pt { "Servidor da Live" } else { "Live Server" }, "title"));
    let entry = gtk::Entry::new();
    entry.set_text(url);
    entry.set_editable(false);
    entry.set_hexpand(true);
    root.append(&entry);
    let hint = label(
        if pt {
            "Endereço de ingest RTMP/RTMPS/SRT configurado. Copie ou abra a página do serviço para acompanhar a transmissão."
        } else {
            "Configured RTMP/RTMPS/SRT ingest address. Copy it or open the service page to follow the stream."
        },
        "dim",
    );
    hint.set_wrap(true);
    hint.set_xalign(0.0);
    root.append(&hint);
    let row = boxed(H, 8, "");
    let copy_btn = button(if pt { "Copiar URL" } else { "Copy URL" }, "");
    let open_btn = button(if pt { "Abrir mesmo assim" } else { "Open anyway" }, "");
    let ok_btn = button("OK", "accent");
    row.append(&copy_btn);
    row.append(&open_btn);
    row.append(&spacer());
    row.append(&ok_btn);
    root.append(&row);
    {
        let entry2 = entry.clone();
        let win2 = win.clone();
        copy_btn.connect_clicked(move |_| {
            if let Some(display) = gdk::Display::default() {
                display.clipboard().set_text(&entry2.text());
            }
            let _ = entry2.select_region(0, -1);
            let _ = win2;
        });
    }
    {
        let url2 = url.to_string();
        let win2 = win.clone();
        open_btn.connect_clicked(move |_| {
            let _ = open_url_external(&url2);
            win2.close();
        });
    }
    {
        let w = win.clone();
        ok_btn.connect_clicked(move |_| w.close());
    }
    win.set_child(Some(&root));
    win.set_default_widget(Some(&ok_btn));
    keep_window(ui, win.clone());
    esc_closes(&win);
    win.present();
}

/// “Ir para servidor”: abre o painel do serviço escolhido ou o URL configurado.
fn open_live_server(ui: &Ui) {
    let (platform, server_url, resolved) = {
        let s = ui.settings.borrow();
        (
            s.live.platform.clone(),
            s.live.server_url.trim().to_string(),
            live_effective_server(&s.live),
        )
    };
    let pt = ui.settings.borrow().language_pt;
    let studio = live_studio_url(&platform);
    let target: Option<String> = if server_url.starts_with("http://") || server_url.starts_with("https://") {
        Some(server_url.clone())
    } else if resolved.starts_with("http://") || resolved.starts_with("https://") {
        Some(resolved.clone())
    } else if !studio.is_empty() {
        Some(studio.to_string())
    } else {
        None
    };
    if let Some(url) = target {
        if let Err(e) = open_url_external(&url) {
            info_dialog(
                ui,
                if pt { "Ir para servidor" } else { "Go to server" },
                &format!("{}

{}

{}", url, e, resolved),
            );
        }
    } else {
        server_link_dialog(ui, if resolved.is_empty() { &server_url } else { &resolved });
    }
}

#[derive(Clone)]
struct LiveChoice {
    dd: gtk::DropDown,
    values: Rc<Vec<String>>,
}

impl LiveChoice {
    fn new(options: Vec<(String, String)>, current: &str, custom_hint: &str) -> Self {
        let mut opts = options;
        if !opts.iter().any(|(v, _)| v == current) {
            let label = if current.is_empty() {
                custom_hint.to_string()
            } else if custom_hint.is_empty() {
                current.to_string()
            } else {
                format!("{} ({})", current, custom_hint)
            };
            opts.push((current.to_string(), label));
        }
        let labels: Vec<&str> = opts.iter().map(|(_, l)| l.as_str()).collect();
        let dd = gtk::DropDown::from_strings(&labels);
        dd.set_hexpand(true);
        let idx = opts.iter().position(|(v, _)| v == current).unwrap_or(0) as u32;
        dd.set_selected(idx);
        let values = Rc::new(opts.into_iter().map(|(v, _)| v).collect());
        Self { dd, values }
    }

    fn value(&self) -> String {
        self.values
            .get(self.dd.selected() as usize)
            .cloned()
            .unwrap_or_default()
    }

    fn set_value(&self, value: &str) {
        if let Some(idx) = self.values.iter().position(|v| v == value) {
            let idx = idx as u32;
            if self.dd.selected() != idx {
                self.dd.set_selected(idx);
            }
        }
    }
}

struct LiveFormWidgets {
    platform: LiveChoice,
    protocol: LiveChoice,
    server_url: gtk::Entry,
    stream_key: gtk::Entry,
    auto_reconnect: gtk::CheckButton,
    reconnect_fields: gtk::Box,
    reconnect_delay: gtk::Scale,
    reconnect_max: gtk::Scale,
    encoder: LiveChoice,
    codec: LiveChoice,
    nvenc_preset: LiveChoice,
    x264_preset: LiveChoice,
    nvenc_box: gtk::Box,
    x264_box: gtk::Box,
    rate_control: LiveChoice,
    bitrate: gtk::Scale,
    gop: gtk::Scale,
    profile: LiveChoice,
    tuning: LiveChoice,
    canvas: LiveChoice,
    scale: LiveChoice,
    filter: LiveChoice,
    fps: gtk::Scale,
    color_format: LiveChoice,
    color_space: LiveChoice,
    color_range: LiveChoice,
    canvas_current: gtk::Label,
    sample_rate: LiveChoice,
    channels: LiveChoice,
    audio_codec: LiveChoice,
    audio_bitrate: gtk::Scale,
    mic: LiveChoice,
    desktop: LiveChoice,
    monitor: LiveChoice,
    dynamic_bitrate: gtk::CheckButton,
    network_interface: LiveChoice,
    bind_address: gtk::Entry,
    stream_delay: gtk::Scale,
    record_simultaneous: gtk::CheckButton,
    record_mode_box: gtk::Box,
    record_modes: Vec<(String, gtk::CheckButton)>,
    platform_hint: gtk::Label,
    whip_note: gtk::Label,
    capture_backend: LiveChoice,
    capture_warn: gtk::Label,
    syncing: Rc<Cell<bool>>,
    lang_pt: bool,
}

impl LiveFormWidgets {
    fn sync_conditional(&self) {
        let whip = self.protocol.value() == "whip";
        self.whip_note.set_visible(whip);
        self.reconnect_fields.set_sensitive(self.auto_reconnect.is_active());

        let enc = self.encoder.value();
        let show_nv = matches!(enc.as_str(), "auto" | "nvenc");
        let show_x264 = matches!(
            enc.as_str(),
            "auto" | "x264" | "vaapi" | "amf" | "quicksync" | "mediacodec"
        );
        self.nvenc_box.set_visible(show_nv);
        self.x264_box.set_visible(show_x264);
        self.profile.dd.set_sensitive(self.codec.value() == "h264");
        self.record_mode_box.set_sensitive(self.record_simultaneous.is_active());
        self.update_canvas_label();
        self.update_capture_warning();
    }

    fn update_capture_warning(&self) {
        let forced_x11 = self.capture_backend.value() == "x11";
        let warn = forced_x11 && engine::wayland_session();
        if warn {
            self.capture_warn.set_text(if self.lang_pt {
                "Atenção: nesta sessão Wayland o backend X11 (x11grab) pode gravar/transmitir imagem preta. Use Automático ou Portal (PipeWire)."
            } else {
                "Warning: on this Wayland session the X11 (x11grab) backend may record/stream a black image. Use Automatic or Portal (PipeWire)."
            });
        }
        self.capture_warn.set_visible(warn);
    }

    fn update_platform_hint(&self) {
        let platform = self.platform.value();
        let default_url = live_default_ingest(&platform);
        let hint = if !default_url.is_empty() {
            if self.lang_pt {
                format!("Servidor padrão de {}: {}", platform, default_url)
            } else {
                format!("Default {} server: {}", platform, default_url)
            }
        } else if platform.contains("Personalizado") || platform.contains("SRT") {
            if self.lang_pt {
                "Informe a URL completa do servidor (rtmp://, rtmps:// ou srt://) e a chave.".to_string()
            } else {
                "Enter the full server URL (rtmp://, rtmps:// or srt://) and the stream key.".to_string()
            }
        } else {
            let studio = live_studio_url(&platform);
            if !studio.is_empty() {
                if self.lang_pt {
                    format!("Consulte a chave de transmissão em {}", studio)
                } else {
                    format!("Get your stream key at {}", studio)
                }
            } else if self.lang_pt {
                "Informe a URL completa do servidor e a chave de transmissão.".to_string()
            } else {
                "Enter the full server URL and stream key.".to_string()
            }
        };
        self.platform_hint.set_text(&hint);
        let fallback = if self.lang_pt { "rtmp://servidor/live" } else { "rtmp://server/live" };
        let placeholder = if default_url.is_empty() { fallback } else { default_url };
        self.server_url.set_placeholder_text(Some(placeholder));
    }

    fn update_canvas_label(&self) {
        let pretty = self.canvas.value().replace('x', " × ");
        let text = if self.lang_pt {
            format!(
                "Canvas atual das cenas: {}. Alterar o canvas base recalcula posição, tamanho das camadas e fonte dos textos proporcionalmente.",
                pretty
            )
        } else {
            format!(
                "Current scene canvas: {}. Changing the base canvas proportionally recalculates layer position, size and text font sizes.",
                pretty
            )
        };
        self.canvas_current.set_text(&text);
    }

    fn set_from(&self, live: &LiveSettings) {
        self.syncing.set(true);
        self.platform.set_value(&live.platform);
        self.protocol.set_value(&live.protocol);
        self.server_url.set_text(&live.server_url);
        self.stream_key.set_text(&live.stream_key);
        self.auto_reconnect.set_active(live.auto_reconnect);
        self.reconnect_delay.set_value(option_index(&RECONNECT_DELAY_OPTIONS, live.reconnect_delay_seconds as f64) as f64);
        self.reconnect_max.set_value(option_index(&RECONNECT_ATTEMPTS_OPTIONS, live.reconnect_max_attempts as f64) as f64);
        self.encoder.set_value(&live.encoder);
        self.codec.set_value(&live.codec);
        self.nvenc_preset.set_value(&live.nvenc_preset);
        self.x264_preset.set_value(&live.x264_preset);
        self.rate_control.set_value(&live.rate_control);
        self.bitrate.set_value(option_index(&VIDEO_BITRATE_OPTIONS, live.bitrate_kbps as f64) as f64);
        self.gop.set_value(option_index(&GOP_SECONDS_OPTIONS, live.gop_seconds as f64) as f64);
        self.profile.set_value(&live.profile);
        self.tuning.set_value(&live.tuning);
        self.canvas.set_value(&live.canvas);
        self.scale.set_value(&live.scale);
        self.filter.set_value(&live.downscale_filter);
        self.fps.set_value(option_index(&FPS_VALUES, live.fps as f64) as f64);
        self.color_format.set_value(&live.color_format);
        self.color_space.set_value(&live.color_space);
        self.color_range.set_value(&live.color_range);
        self.sample_rate.set_value(&live.sample_rate.to_string());
        self.channels.set_value(&live.channels.to_string());
        self.audio_codec.set_value(&live.audio_codec);
        self.audio_bitrate.set_value(option_index(&LIVE_AUDIO_BITRATE_OPTIONS, live.audio_bitrate_kbps as f64) as f64);
        self.mic.set_value(&live.mic_device_id);
        self.desktop.set_value(&live.desktop_device_id);
        self.monitor.set_value(&live.monitor_output_id);
        self.dynamic_bitrate.set_active(live.dynamic_bitrate);
        self.network_interface.set_value(&live.network_interface);
        self.bind_address.set_text(&live.bind_address);
        self.stream_delay.set_value(option_index(&STREAM_DELAY_OPTIONS, live.stream_delay_seconds as f64) as f64);
        self.record_simultaneous.set_active(live.record_simultaneous);
        for (value, rb) in &self.record_modes {
            rb.set_active(value == &live.record_mode);
        }
        self.capture_backend.set_value(&live.capture_backend);
        self.syncing.set(false);
        self.sync_conditional();
        self.update_platform_hint();
    }

    fn collect(&self) -> LiveSettings {
        let mut live = LiveSettings {
            platform: self.platform.value(),
            server_url: self.server_url.text().trim().to_string(),
            stream_key: self.stream_key.text().trim().to_string(),
            protocol: self.protocol.value(),
            auto_reconnect: self.auto_reconnect.is_active(),
            reconnect_delay_seconds: option_value(&RECONNECT_DELAY_OPTIONS, self.reconnect_delay.value()),
            reconnect_max_attempts: option_value(&RECONNECT_ATTEMPTS_OPTIONS, self.reconnect_max.value()),
            encoder: self.encoder.value(),
            codec: self.codec.value(),
            nvenc_preset: self.nvenc_preset.value(),
            x264_preset: self.x264_preset.value(),
            rate_control: self.rate_control.value(),
            bitrate_kbps: option_value(&VIDEO_BITRATE_OPTIONS, self.bitrate.value()),
            gop_seconds: option_value(&GOP_SECONDS_OPTIONS, self.gop.value()),
            profile: self.profile.value(),
            tuning: self.tuning.value(),
            canvas: self.canvas.value(),
            scale: self.scale.value(),
            downscale_filter: self.filter.value(),
            fps: option_value(&FPS_VALUES, self.fps.value()),
            color_format: self.color_format.value(),
            color_space: self.color_space.value(),
            color_range: self.color_range.value(),
            sample_rate: self.sample_rate.value().parse().unwrap_or(48000),
            channels: self.channels.value().parse().unwrap_or(2),
            audio_codec: self.audio_codec.value(),
            audio_bitrate_kbps: option_value(&LIVE_AUDIO_BITRATE_OPTIONS, self.audio_bitrate.value()),
            mic_device_id: self.mic.value(),
            desktop_device_id: self.desktop.value(),
            monitor_output_id: self.monitor.value(),
            dynamic_bitrate: self.dynamic_bitrate.is_active(),
            network_interface: self.network_interface.value(),
            bind_address: self.bind_address.text().trim().to_string(),
            stream_delay_seconds: option_value(&STREAM_DELAY_OPTIONS, self.stream_delay.value()),
            record_simultaneous: self.record_simultaneous.is_active(),
            record_mode: self
                .record_modes
                .iter()
                .find(|(_, rb)| rb.is_active())
                .map(|(value, _)| value.clone())
                .unwrap_or_else(|| "same_as_live".to_string()),
            capture_backend: self.capture_backend.value(),
        };
        live.normalize();
        live
    }
}

fn live_section(ui: &Ui, pt: &'static str, en: &'static str) -> gtk::Label {
    let l = tr_label(ui, pt, en, "live-section");
    l.set_margin_top(4);
    l
}

fn live_note(ui: &Ui, pt: &'static str, en: &'static str) -> gtk::Label {
    let l = tr_label(ui, pt, en, "live-hint");
    l.set_wrap(true);
    l
}

fn live_grid() -> gtk::Grid {
    let g = gtk::Grid::builder()
        .column_spacing(12)
        .row_spacing(8)
        .hexpand(true)
        .build();
    g.set_column_homogeneous(true);
    g
}

fn live_field(lbl: gtk::Label, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    lbl.add_css_class("live-field-label");
    let b = boxed(V, 3, "live-field");
    b.append(&lbl);
    b.append(control);
    b
}

fn live_field_labeled(
    ui: &Ui,
    pt: &'static str,
    en: &'static str,
    control: &impl IsA<gtk::Widget>,
) -> gtk::Box {
    live_field(tr_label(ui, pt, en, ""), control)
}

fn live_check(text: &str, active: bool) -> gtk::CheckButton {
    let lbl = gtk::Label::builder()
        .label(text)
        .xalign(0.0)
        .wrap(true)
        .max_width_chars(82)
        .build();
    let cb = gtk::CheckButton::new();
    cb.set_child(Some(&lbl));
    cb.set_active(active);
    cb.add_css_class("live-check");
    cb
}

fn live_slider(
    ui: &Ui,
    pt: &'static str,
    en: &'static str,
    lo: f64,
    hi: f64,
    step: f64,
    initial: f64,
    format: Rc<dyn Fn(f64) -> String>,
) -> (gtk::Box, gtk::Scale) {
    let col = boxed(V, 3, "live-field");
    col.append(&tr_label(ui, pt, en, "live-field-label"));

    let scale = gtk::Scale::with_range(H, lo, hi, step);
    scale.set_hexpand(true);
    scale.set_draw_value(false);
    scale.set_digits(0);
    scale.set_value(initial);

    let value_lbl = label(&format(initial), "live-value");
    value_lbl.set_xalign(1.0);
    value_lbl.set_halign(gtk::Align::End);
    value_lbl.set_width_chars(12);

    let row = boxed(H, 8, "live-slider-row");
    row.append(&scale);
    row.append(&value_lbl);
    col.append(&row);

    {
        let value_lbl = value_lbl.clone();
        scale.connect_value_changed(move |s| {
            value_lbl.set_text(&format(s.value()));
        });
    }
    (col, scale)
}

/// Slider discreto sobre `options`: o GtkScale guarda apenas o índice
/// (0..len-1) e o rótulo mostra o valor real do preset selecionado.
fn live_option_slider(
    ui: &Ui,
    pt: &'static str,
    en: &'static str,
    options: &'static [u32],
    initial: u32,
    fmt_value: Rc<dyn Fn(u32) -> String>,
) -> (gtk::Box, gtk::Scale) {
    let idx = option_index(options, initial as f64) as f64;
    let (col, scale) = live_slider(
        ui,
        pt,
        en,
        0.0,
        options.len().saturating_sub(1) as f64,
        1.0,
        idx,
        Rc::new(move |v| fmt_value(option_value(options, v))),
    );
    (col, scale)
}

fn live_page() -> (gtk::ScrolledWindow, gtk::Box) {
    let content = boxed(V, 10, "live-page");
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    let sw = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .vscrollbar_policy(gtk::PolicyType::Automatic)
        .hexpand(true)
        .vexpand(true)
        .child(&content)
        .build();
    (sw, content)
}

/// Infere o protocolo de transmissão a partir do servidor informado ou do
/// ingest padrão da plataforma (quando o campo servidor fica vazio).
fn infer_live_protocol(platform: &str, server_url: &str) -> Option<&'static str> {
    let raw = if server_url.trim().is_empty() {
        live_default_ingest(platform)
    } else {
        server_url.trim()
    };
    let low = raw.to_lowercase();
    if low.starts_with("srt://") {
        Some("srt")
    } else if low.starts_with("rtmps://") {
        Some("rtmps")
    } else if low.starts_with("rtmp://") {
        Some("rtmp")
    } else {
        None
    }
}

/// Janela dedicada “Chave de Transmissão”: plataforma, servidor
/// RTMP/RTMPS/SRT (vazio = padrão da plataforma) e chave stream mascarada
/// (*****). Todos os campos são editáveis para colar chaves/endereços.
fn open_stream_key_window(ui: &Ui) {
    if let Some(existing) = ui.stream_key_dialog.borrow().as_ref() {
        existing.present();
        return;
    }
    let pt = ui.settings.borrow().language_pt;
    let current = ui.settings.borrow().live.clone();
    let win = gtk::Window::builder()
        .title(tr_text(ui, "Chave de Transmissão", "Stream Key"))
        .modal(true)
        .default_width(500)
        .build();
    let root = boxed(V, 10, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);

    root.append(&label(
        tr_text(ui, "Chave de Transmissão", "Stream Key"),
        "title",
    ));
    let intro = label(
        tr_text(
            ui,
            "Configure a plataforma, o endereço do servidor e a chave de transmissão. Os campos aceitam colar diretamente o endereço e a chave copiados do painel da plataforma.",
            "Set the platform, server address and stream key. The fields accept pasted addresses and keys copied from the provider dashboard.",
        ),
        "live-hint",
    );
    intro.set_wrap(true);
    intro.set_xalign(0.0);
    root.append(&intro);

    let platform_opts: Vec<(String, String)> = LIVE_PLATFORMS
        .iter()
        .map(|p| (p.to_string(), platform_label(p).to_string()))
        .collect();
    let platform = LiveChoice::new(platform_opts, &current.platform, "");

    let server_url = gtk::Entry::new();
    server_url.set_hexpand(true);
    server_url.set_text(&current.server_url);
    server_url.set_tooltip_text(Some(tr_text(
        ui,
        "Servidor RTMP/RTMPS/SRT. Deixe vazio para usar o padrão da plataforma.",
        "RTMP/RTMPS/SRT server. Leave empty to use the platform default.",
    )));

    let stream_key = gtk::Entry::new();
    stream_key.set_hexpand(true);
    stream_key.set_text(&current.stream_key);
    // Oculta a chave com asteriscos (*****) mantendo o campo editável/colável.
    stream_key.set_visibility(false);
    stream_key.set_invisible_char(Some('*'));
    stream_key.set_input_purpose(gtk::InputPurpose::Password);
    stream_key.set_tooltip_text(Some(tr_text(
        ui,
        "Chave stream oculta por segurança. Cole aqui a chave copiada da plataforma.",
        "Stream key hidden for security. Paste the key copied from your platform here.",
    )));

    root.append(&live_field_labeled(ui, "Plataforma", "Platform", &platform.dd));
    root.append(&live_field_labeled(
        ui,
        "Servidor RTMP, RTMPS ou SRT (vazio = padrão da plataforma)",
        "RTMP, RTMPS or SRT server (empty = platform default)",
        &server_url,
    ));
    root.append(&live_field_labeled(
        ui,
        "Chave stream (oculta)",
        "Stream key (hidden)",
        &stream_key,
    ));

    let server_hint = label("", "live-hint");
    server_hint.set_wrap(true);
    server_hint.set_xalign(0.0);
    root.append(&server_hint);
    root.append(&live_note(
        ui,
        "Por segurança a chave é exibida apenas como *****; o campo continua livre para colar/substituir a chave. Deixe o servidor vazio para usar o endereço padrão da plataforma.",
        "For security the key is displayed only as *****; the field remains editable to paste/replace it. Leave the server empty to use the platform's default address.",
    ));

    let status = label("", "dim");
    status.set_wrap(true);
    status.set_xalign(0.0);
    root.append(&status);

    let buttons = boxed(H, 8, "");
    let cancel_btn = tr_button(ui, "Cancelar", "Cancel", "");
    let save_btn = tr_button(ui, "Salvar", "Save", "accent");
    buttons.append(&spacer());
    buttons.append(&cancel_btn);
    buttons.append(&save_btn);
    root.append(&buttons);

    let update_hint = {
        let server_hint = server_hint.clone();
        let server_url = server_url.clone();
        let platform = platform.clone();
        move || {
            let plat = platform.value();
            let default_url = live_default_ingest(&plat);
            let fallback = if pt { "rtmp://servidor/live" } else { "rtmp://server/live" };
            let placeholder = if default_url.is_empty() { fallback } else { default_url };
            server_url.set_placeholder_text(Some(placeholder));
            let text = if !default_url.is_empty() {
                if pt {
                    format!(
                        "Vazio = padrão de {}: {}",
                        platform_label(&plat),
                        default_url
                    )
                } else {
                    format!(
                        "Empty = {} default: {}",
                        platform_label(&plat),
                        default_url
                    )
                }
            } else if pt {
                "Informe o servidor RTMP, RTMPS ou SRT (rtmp://, rtmps:// ou srt://).".to_string()
            } else {
                "Enter the RTMP, RTMPS or SRT server (rtmp://, rtmps:// or srt://).".to_string()
            };
            server_hint.set_text(&text);
        }
    };
    update_hint();
    {
        let update_hint = update_hint.clone();
        platform.dd.connect_selected_notify(move |_| update_hint());
    }

    {
        let (ui2, w) = (ui.clone(), win.clone());
        cancel_btn.connect_clicked(move |_| {
            {
                let mut guard = ui2.stream_key_dialog.borrow_mut();
                if guard.as_ref().map(|x| x == &w).unwrap_or(false) {
                    *guard = None;
                }
            }
            w.close();
        });
    }
    {
        let (ui2, w, platform, server_url, stream_key, status) = (
            ui.clone(),
            win.clone(),
            platform.clone(),
            server_url.clone(),
            stream_key.clone(),
            status.clone(),
        );
        save_btn.connect_clicked(move |_| {
            let plat = platform.value();
            let url = server_url.text().trim().to_string();
            let key = stream_key.text().trim().to_string();
            let pt_now = ui2.settings.borrow().language_pt;
            if !url.is_empty() {
                let low = url.to_lowercase();
                if !(low.starts_with("rtmp://") || low.starts_with("rtmps://") || low.starts_with("srt://")) {
                    status.set_text(if pt_now {
                        "URL do servidor inválida. Use rtmp://, rtmps:// ou srt:// (ou deixe vazio para o padrão da plataforma)."
                    } else {
                        "Invalid server URL. Use rtmp://, rtmps:// or srt:// (or leave empty for the platform default)."
                    });
                    return;
                }
            }
            let protocol = infer_live_protocol(&plat, &url);
            if protocol.is_none() && url.is_empty() {
                status.set_text(if pt_now {
                    "Informe o servidor RTMP, RTMPS ou SRT para esta plataforma."
                } else {
                    "Enter the RTMP, RTMPS or SRT server for this platform."
                });
                return;
            }
            let mut next = ui2.settings.borrow().clone();
            let mut live = next.live.clone();
            live.platform = plat;
            live.server_url = url;
            live.stream_key = key;
            if let Some(protocol) = protocol {
                live.protocol = protocol.to_string();
            }
            live.normalize();
            next.live = live;
            match save_settings(&next) {
                Ok(()) => {
                    apply_settings(&ui2, &next);
                    {
                        let mut guard = ui2.stream_key_dialog.borrow_mut();
                        if guard.as_ref().map(|x| x == &w).unwrap_or(false) {
                            *guard = None;
                        }
                    }
                    w.close();
                }
                Err(err) => {
                    status.set_text(&if pt_now {
                        format!("Não foi possível salvar a chave de transmissão: {}", err)
                    } else {
                        format!("Could not save stream key: {}", err)
                    });
                }
            }
        });
    }
    {
        let (ui2, w) = (ui.clone(), win.clone());
        win.connect_close_request(move |_| {
            let mut guard = ui2.stream_key_dialog.borrow_mut();
            if guard.as_ref().map(|x| x == &w).unwrap_or(false) {
                *guard = None;
            }
            glib::Propagation::Proceed
        });
    }

    win.set_child(Some(&root));
    win.set_default_widget(Some(&save_btn));
    keep_window(ui, win.clone());
    esc_closes(&win);
    *ui.stream_key_dialog.borrow_mut() = Some(win.clone());
    win.present();
}

fn open_live_settings_window(ui: &Ui) {
    if let Some(w) = ui.live_settings_dialog.borrow().as_ref() {
        w.present();
        return;
    }

    let (current, pt) = {
        let s = ui.settings.borrow();
        (s.live.clone(), s.language_pt)
    };
    let custom_word = tr_text(ui, "personalizado", "custom");
    let unavailable_word = tr_text(ui, "indisponível", "unavailable");

    let win = gtk::Window::builder()
        .title(tr_text(ui, "Configurações da Live", "Live Settings"))
        .modal(true)
        .default_width(800)
        .default_height(740)
        .build();
    let root = boxed(V, 10, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_margin_start(12);
    root.set_margin_end(12);
    root.append(&label(tr_text(ui, "Configurações da Live", "Live Settings"), "title"));
    let subtitle = label(
        tr_text(ui, "As alterações são salvas em settings.json ao clicar em Salvar.", "Changes are saved to settings.json when you click Save."),
        "dim",
    );
    subtitle.set_wrap(true);
    root.append(&subtitle);

    let notebook = gtk::Notebook::new();
    notebook.set_hexpand(true);
    notebook.set_vexpand(true);
    notebook.set_scrollable(true);

    // --------------------------- Stream ---------------------------
    let (sw_stream, p_stream) = live_page();
    p_stream.append(&live_section(ui, "Plataforma e Servidor", "Platform & Server"));

    let platform_opts: Vec<(String, String)> = LIVE_PLATFORMS
        .iter()
        .map(|p| (p.to_string(), platform_label(p).to_string()))
        .collect();
    let platform = LiveChoice::new(platform_opts, &current.platform, custom_word);
    let protocol = LiveChoice::new(
        vec![
            ("rtmp".into(), "RTMP".into()),
            ("rtmps".into(), tr_text(ui, "RTMPS (RTMP sobre TLS)", "RTMPS (RTMP over TLS)").into()),
            ("srt".into(), "SRT".into()),
            ("whip".into(), "WebRTC/WHIP".into()),
        ],
        &current.protocol,
        custom_word,
    );
    let server_url = gtk::Entry::new();
    server_url.set_hexpand(true);
    server_url.set_text(&current.server_url);
    server_url.set_tooltip_text(Some(tr_text(ui, "URL de ingest RTMP/RTMPS/SRT", "RTMP/RTMPS/SRT ingest URL")));
    let stream_key = gtk::Entry::new();
    stream_key.set_hexpand(true);
    stream_key.set_text(&current.stream_key);
    stream_key.set_visibility(false);
    stream_key.set_tooltip_text(Some(tr_text(ui, "Chave de transmissão", "Stream key")));
    let key_toggle = tr_button(ui, "Mostrar", "Show", "live-eye-btn");
    {
        let sk = stream_key.clone();
        let kb = key_toggle.clone();
        let show_lbl = tr_text(ui, "Mostrar", "Show");
        let hide_lbl = tr_text(ui, "Ocultar", "Hide");
        let key_visible = Rc::new(Cell::new(false));
        key_toggle.clone().connect_clicked(move |_| {
            let show = !key_visible.get();
            key_visible.set(show);
            sk.set_visibility(show);
            kb.set_label(if show { hide_lbl } else { show_lbl });
        });
    }

    let service_btn = tr_button(ui, "Ir para o site do serviço", "Open service page", "");
    service_btn.set_tooltip_text(Some(tr_text(
        ui,
        "Abre o painel/link do serviço escolhido (Restream.io, Facebook, Instagram, X, Twitch, YouTube, etc.)",
        "Opens the selected service dashboard/link (Restream.io, Facebook, Instagram, X, Twitch, YouTube, etc.)",
    )));
    let platform_col = boxed(V, 4, "");
    platform_col.set_hexpand(true);
    platform_col.append(&live_field_labeled(ui, "Serviço / Plataforma", "Service / Platform", &platform.dd));
    let service_row = boxed(H, 6, "");
    service_row.append(&service_btn);
    platform_col.append(&service_row);
    {
        let ui_b = ui.clone();
        let plat_choice = platform.clone();
        let entry_b = server_url.clone();
        service_btn.connect_clicked(move |_| {
            let plat = plat_choice.value();
            let studio = live_studio_url(&plat);
            if !studio.is_empty() {
                if let Err(e) = open_url_external(studio) {
                    let pt = ui_b.settings.borrow().language_pt;
                    info_dialog(
                        &ui_b,
                        if pt { "Ir para o site do serviço" } else { "Open service page" },
                        &format!("{}\n\n{}", studio, e),
                    );
                }
            } else {
                let url = entry_b.text().trim().to_string();
                if url.starts_with("http://") || url.starts_with("https://") {
                    let _ = open_url_external(&url);
                } else {
                    server_link_dialog(&ui_b, if url.is_empty() { live_default_ingest(&plat) } else { &url });
                }
            }
        });
    }

    let stream_grid = live_grid();
    stream_grid.attach(&platform_col, 0, 0, 1, 1);
    stream_grid.attach(&live_field_labeled(ui, "Protocolo", "Protocol", &protocol.dd), 1, 0, 1, 1);
    p_stream.append(&stream_grid);

    let platform_hint = label("", "live-hint");
    platform_hint.set_wrap(true);
    let server_col = boxed(V, 3, "live-field");
    server_col.append(&tr_label(ui, "URL do Servidor", "Server URL", "live-field-label"));
    server_col.append(&server_url);
    server_col.append(&platform_hint);
    p_stream.append(&server_col);

    let key_row = boxed(H, 6, "live-key-row");
    key_row.append(&stream_key);
    key_row.append(&key_toggle);
    let key_col = boxed(V, 3, "live-field");
    key_col.append(&tr_label(ui, "Chave de Transmissão", "Stream Key", "live-field-label"));
    key_col.append(&key_row);
    key_col.append(&live_note(
        ui,
        "A chave fica oculta por padrão; use “Mostrar” para conferir. Ela é salva junto com as configurações e nunca é exibida nos avisos.",
        "The key is hidden by default; use “Show” to reveal it. It is saved with the settings and never shown in notifications.",
    ));
    p_stream.append(&key_col);

    let whip_note = live_note(
        ui,
        "WebRTC/WHIP ainda não é suportado pelo muxer FFmpeg desta versão. Escolha RTMP, RTMPS ou SRT para transmitir.",
        "WebRTC/WHIP is not supported by this version's FFmpeg muxer yet. Choose RTMP, RTMPS or SRT to stream.",
    );
    whip_note.add_css_class("live-warn");
    whip_note.set_visible(false);
    p_stream.append(&whip_note);

    p_stream.append(&live_section(ui, "Reconexão Automática", "Automatic Reconnect"));
    let auto_reconnect = live_check(
        tr_text(ui, "Reconectar automaticamente se a transmissão cair", "Automatically reconnect if the stream drops"),
        current.auto_reconnect,
    );
    p_stream.append(&auto_reconnect);

    let (delay_box, reconnect_delay) = live_option_slider(
        ui,
        "Atraso entre tentativas (segundos)",
        "Delay between attempts (seconds)",
        &RECONNECT_DELAY_OPTIONS,
        current.reconnect_delay_seconds,
        Rc::new(|v| format!("{} s", v)),
    );
    let (attempts_box, reconnect_max) = live_option_slider(
        ui,
        "Máximo de tentativas",
        "Maximum attempts",
        &RECONNECT_ATTEMPTS_OPTIONS,
        current.reconnect_max_attempts,
        Rc::new(move |v| {
            if pt {
                format!("{} tentativas", v)
            } else {
                format!("{} attempts", v)
            }
        }),
    );
    let reconnect_grid = live_grid();
    reconnect_grid.attach(&delay_box, 0, 0, 1, 1);
    reconnect_grid.attach(&attempts_box, 1, 0, 1, 1);
    let reconnect_fields = boxed(V, 6, "live-reconnect-fields");
    reconnect_fields.append(&reconnect_grid);
    p_stream.append(&reconnect_fields);
    p_stream.append(&live_note(
        ui,
        "Ao atingir o máximo de tentativas, a transmissão é encerrada com aviso. A reconexão usa os mesmos parâmetros de vídeo e áudio.",
        "When the maximum attempts are reached, the stream ends with a warning. Reconnect uses the same video and audio parameters.",
    ));
    notebook.append_page(&sw_stream, Some(&tr_label(ui, "Stream", "Stream", "")));

    // --------------------------- Encoder ---------------------------
    let (sw_encoder, p_encoder) = live_page();
    p_encoder.append(&live_section(ui, "Codificação de Vídeo", "Video Encoding"));

    let encoder = LiveChoice::new(
        vec![
            ("auto".into(), tr_text(ui, "Automático (NVENC → VA-API → x264)", "Automatic (NVENC → VA-API → x264)").into()),
            ("nvenc".into(), tr_text(ui, "Hardware — NVIDIA NVENC (H.264/HEVC/AV1)", "Hardware — NVIDIA NVENC (H.264/HEVC/AV1)").into()),
            ("amf".into(), tr_text(ui, "Hardware — AMD AMF (VA-API no Linux)", "Hardware — AMD AMF (VA-API on Linux)").into()),
            ("quicksync".into(), tr_text(ui, "Hardware — Intel QuickSync (VA-API no Linux)", "Hardware — Intel QuickSync (VA-API on Linux)").into()),
            ("vaapi".into(), tr_text(ui, "Hardware — VA-API (AMD/Intel no Linux)", "Hardware — VA-API (AMD/Intel on Linux)").into()),
            ("mediacodec".into(), tr_text(ui, "Hardware — MediaCodec (Android)", "Hardware — MediaCodec (Android)").into()),
            ("x264".into(), tr_text(ui, "Software — x264 (CPU)", "Software — x264 (CPU)").into()),
        ],
        &current.encoder,
        unavailable_word,
    );
    let codec = LiveChoice::new(
        vec![
            ("h264".into(), tr_text(ui, "H.264 / AVC (compatível com tudo)", "H.264 / AVC (universal compatibility)").into()),
            ("hevc".into(), tr_text(ui, "H.265 / HEVC (mais eficiente)", "H.265 / HEVC (more efficient)").into()),
            ("av1".into(), tr_text(ui, "AV1 (requer GPU com suporte)", "AV1 (requires supported GPU)").into()),
        ],
        &current.codec,
        unavailable_word,
    );
    let encoder_grid = live_grid();
    encoder_grid.attach(&live_field_labeled(ui, "Codificador", "Encoder", &encoder.dd), 0, 0, 1, 1);
    encoder_grid.attach(&live_field_labeled(ui, "Codec de vídeo", "Video codec", &codec.dd), 1, 0, 1, 1);
    p_encoder.append(&encoder_grid);

    let nvenc_preset = LiveChoice::new(
        vec![
            ("p1".into(), format!("P1 — {}", tr_text(ui, "Mais rápido (menor uso de GPU)", "Fastest (lowest GPU usage)"))),
            ("p2".into(), format!("P2 — {}", tr_text(ui, "Rápido", "Fast"))),
            ("p3".into(), format!("P3 — {}", tr_text(ui, "Rápido / equilibrado", "Fast / balanced"))),
            ("p4".into(), format!("P4 — {}", tr_text(ui, "Equilibrado (padrão)", "Balanced (default)"))),
            ("p5".into(), format!("P5 — {}", tr_text(ui, "Qualidade", "Quality"))),
            ("p6".into(), format!("P6 — {}", tr_text(ui, "Alta qualidade", "High quality"))),
            ("p7".into(), format!("P7 — {}", tr_text(ui, "Máxima qualidade (mais lento)", "Maximum quality (slower)"))),
        ],
        &current.nvenc_preset,
        custom_word,
    );
    let x264_preset = LiveChoice::new(
        vec![
            ("ultrafast".into(), tr_text(ui, "Ultrafast (mais rápido)", "Ultrafast (faster)").into()),
            ("superfast".into(), "Superfast".into()),
            ("veryfast".into(), tr_text(ui, "Veryfast (padrão)", "Veryfast (default)").into()),
            ("faster".into(), "Faster".into()),
            ("fast".into(), "Fast".into()),
            ("medium".into(), tr_text(ui, "Medium (equilíbrio)", "Medium (balanced)").into()),
            ("slow".into(), "Slow".into()),
            ("slower".into(), "Slower".into()),
            ("veryslow".into(), tr_text(ui, "Veryslow (máxima compressão)", "Veryslow (maximum compression)").into()),
        ],
        &current.x264_preset,
        custom_word,
    );
    let nvenc_box = live_field_labeled(ui, "Preset NVENC", "NVENC preset", &nvenc_preset.dd);
    let x264_box = live_field_labeled(ui, "Preset x264", "x264 preset", &x264_preset.dd);
    let presets_row = boxed(H, 12, "live-presets-row");
    presets_row.append(&nvenc_box);
    presets_row.append(&x264_box);
    p_encoder.append(&presets_row);

    let rate_control = LiveChoice::new(
        vec![
            ("cbr".into(), tr_text(ui, "CBR — Taxa de bits constante", "CBR — Constant bitrate").into()),
            ("vbr".into(), tr_text(ui, "VBR — Taxa de bits variável", "VBR — Variable bitrate").into()),
        ],
        &current.rate_control,
        custom_word,
    );
    let (bitrate_box, bitrate) = live_option_slider(
        ui,
        "Bitrate (Kbps)",
        "Bitrate (Kbps)",
        &VIDEO_BITRATE_OPTIONS,
        current.bitrate_kbps,
        Rc::new(|v| format!("{} kbps", v)),
    );
    let rate_grid = live_grid();
    rate_grid.attach(&live_field_labeled(ui, "Rate Control", "Rate Control", &rate_control.dd), 0, 0, 1, 1);
    rate_grid.attach(&bitrate_box, 1, 0, 1, 1);
    p_encoder.append(&rate_grid);

    let profile = LiveChoice::new(
        vec![
            ("baseline".into(), "Baseline".into()),
            ("main".into(), "Main".into()),
            ("high".into(), "High".into()),
        ],
        &current.profile,
        custom_word,
    );
    let tuning = LiveChoice::new(
        vec![
            ("hq".into(), tr_text(ui, "Alta Qualidade (HQ)", "High Quality (HQ)").into()),
            ("ll".into(), tr_text(ui, "Baixa Latência (LL)", "Low Latency (LL)").into()),
            ("ull".into(), tr_text(ui, "Latência Ultrabaixa (ULL)", "Ultra-Low Latency (ULL)").into()),
        ],
        &current.tuning,
        custom_word,
    );
    let (gop_box, gop) = live_option_slider(
        ui,
        "Keyframe / GOP (segundos)",
        "Keyframe / GOP (seconds)",
        &GOP_SECONDS_OPTIONS,
        current.gop_seconds,
        Rc::new(|v| format!("{} s", v)),
    );
    let tune_grid = live_grid();
    tune_grid.attach(&gop_box, 0, 0, 1, 1);
    tune_grid.attach(&live_field_labeled(ui, "Perfil", "Profile", &profile.dd), 1, 0, 1, 1);
    tune_grid.attach(&live_field_labeled(ui, "Tuning", "Tuning", &tuning.dd), 2, 0, 1, 1);
    p_encoder.append(&tune_grid);
    p_encoder.append(&live_note(
        ui,
        "Hardware usa NVENC/VA-API quando disponível e cai para x264 automaticamente em caso de falha. AMF, QuickSync e MediaCodec são mapeados para VA-API (ou fallback) no Linux. Perfil é fixado em Main para HEVC/AV1.",
        "Hardware uses NVENC/VA-API when available and automatically falls back to x264 on failure. AMF, QuickSync and MediaCodec map to VA-API (or fallback) on Linux. Profile is fixed to Main for HEVC/AV1.",
    ));
    notebook.append_page(&sw_encoder, Some(&tr_label(ui, "Encoder", "Encoder", "")));

    // --------------------------- Resolução ---------------------------
    let (sw_resolution, p_resolution) = live_page();
    p_resolution.append(&live_section(ui, "Resolução e Quadros", "Resolution & Frames"));

    let canvas = LiveChoice::new(
        vec![
            ("1920x1080".into(), "1920 × 1080 (Horizontal 16:9 Full HD)".into()),
            ("2560x1440".into(), "2560 × 1440 (Horizontal 16:9 Quad HD)".into()),
            ("1280x720".into(), "1280 × 720 (Horizontal 16:9 HD)".into()),
            ("3840x2160".into(), "3840 × 2160 (Horizontal 16:9 4K UHD)".into()),
            ("1080x1920".into(), "1080 × 1920 (Vertical 9:16 Full HD)".into()),
            ("720x1280".into(), "720 × 1280 (Vertical 9:16 HD)".into()),
        ],
        &current.canvas,
        custom_word,
    );
    let scale = LiveChoice::new(
        vec![
            ("native".into(), tr_text(ui, "Nativa da cena (sem redimensionar)", "Scene native (no scaling)").into()),
            ("1920x1080".into(), "1920 × 1080 (Full HD)".into()),
            ("1280x720".into(), tr_text(ui, "1280 × 720 (HD — mais leve)", "1280 × 720 (HD — lighter)").into()),
            ("854x480".into(), "854 × 480 (SD)".into()),
            ("640x360".into(), tr_text(ui, "640 × 360 (baixa resolução)", "640 × 360 (low resolution)").into()),
        ],
        &current.scale,
        custom_word,
    );
    let canvas_col = boxed(V, 3, "live-field");
    canvas_col.append(&tr_label(ui, "Canvas base", "Base canvas", "live-field-label"));
    canvas_col.append(&canvas.dd);
    canvas_col.append(&live_note(
        ui,
        "Ao salvar, as cenas existentes são redimensionadas proporcionalmente para este canvas.",
        "When saved, existing scenes are proportionally resized to this canvas.",
    ));
    let scale_col = boxed(V, 3, "live-field");
    scale_col.append(&tr_label(ui, "Saída / Escala", "Output / Scale", "live-field-label"));
    scale_col.append(&scale.dd);
    scale_col.append(&live_note(
        ui,
        "Redimensiona a saída da transmissão sem alterar o canvas das cenas.",
        "Resizes the stream output without changing the scene canvas.",
    ));
    let res_grid = live_grid();
    res_grid.attach(&canvas_col, 0, 0, 1, 1);
    res_grid.attach(&scale_col, 1, 0, 1, 1);
    p_resolution.append(&res_grid);

    let filter = LiveChoice::new(
        vec![
            ("bilinear".into(), tr_text(ui, "Bilinear (mais rápido)", "Bilinear (faster)").into()),
            ("bicubic".into(), tr_text(ui, "Bicúbico", "Bicubic").into()),
            ("lanczos".into(), tr_text(ui, "Lanczos (mais nítido)", "Lanczos (sharper)").into()),
        ],
        &current.downscale_filter,
        custom_word,
    );
    let (fps_box, fps) = live_option_slider(
        ui,
        "FPS",
        "FPS",
        &FPS_VALUES,
        current.fps,
        Rc::new(|v| format!("{} fps", v)),
    );
    for (i, value) in FPS_VALUES.iter().enumerate() {
        let markup = value.to_string();
        fps.add_mark(i as f64, gtk::PositionType::Bottom, Some(&markup));
    }
    let color_format = LiveChoice::new(
        vec![
            ("nv12".into(), "NV12 (8-bit 4:2:0)".into()),
            ("i420".into(), "I420 / YUV 4:2:0".into()),
        ],
        &current.color_format,
        custom_word,
    );
    let video_grid = live_grid();
    video_grid.attach(&live_field_labeled(ui, "Filtro de downscale", "Downscale filter", &filter.dd), 0, 0, 1, 1);
    video_grid.attach(&fps_box, 1, 0, 1, 1);
    video_grid.attach(&live_field_labeled(ui, "Formato de cor", "Color format", &color_format.dd), 2, 0, 1, 1);
    p_resolution.append(&video_grid);

    let color_space = LiveChoice::new(
        vec![
            ("bt709".into(), "Rec. 709 (HD / streaming)".into()),
            ("bt601".into(), "Rec. 601 (SD)".into()),
            ("bt2020".into(), "Rec. 2020 (HDR / 4K)".into()),
        ],
        &current.color_space,
        custom_word,
    );
    let color_range = LiveChoice::new(
        vec![
            ("tv".into(), tr_text(ui, "Limitada (Partial / TV)", "Limited (Partial / TV)").into()),
            ("full".into(), tr_text(ui, "Completa (Full / PC)", "Full (Full / PC)").into()),
        ],
        &current.color_range,
        custom_word,
    );
    let color_grid = live_grid();
    color_grid.attach(&live_field_labeled(ui, "Espaço de cor", "Color space", &color_space.dd), 0, 0, 1, 1);
    color_grid.attach(&live_field_labeled(ui, "Faixa de cor", "Color range", &color_range.dd), 1, 0, 1, 1);
    p_resolution.append(&color_grid);

    p_resolution.append(&live_section(ui, "Captura de Tela (Avançado)", "Screen Capture (Advanced)"));
    let capture_backend = LiveChoice::new(
        vec![
            (
                "auto".into(),
                tr_text(
                    ui,
                    "Automático (recomendado: Portal/PipeWire em Wayland, X11 em X11)",
                    "Automatic (recommended: Portal/PipeWire on Wayland, X11 on X11)",
                )
                .into(),
            ),
            (
                "portal".into(),
                tr_text(
                    ui,
                    "Portal ScreenCast + PipeWire (Wayland)",
                    "Portal ScreenCast + PipeWire (Wayland)",
                )
                .into(),
            ),
            (
                "x11".into(),
                tr_text(
                    ui,
                    "X11 (x11grab — compatibilidade)",
                    "X11 (x11grab — compatibility)",
                )
                .into(),
            ),
        ],
        &current.capture_backend,
        custom_word,
    );
    p_resolution.append(&live_field_labeled(
        ui,
        "Backend de captura",
        "Capture backend",
        &capture_backend.dd,
    ));
    let capture_warn = live_note(
        ui,
        "Atenção: nesta sessão Wayland o backend X11 (x11grab) pode gravar/transmitir imagem preta. Use Automático ou Portal (PipeWire).",
        "Warning: on this Wayland session the X11 (x11grab) backend may record/stream a black image. Use Automatic or Portal (PipeWire).",
    );
    capture_warn.add_css_class("live-warn");
    capture_warn.set_visible(false);
    p_resolution.append(&capture_warn);
    p_resolution.append(&live_note(
        ui,
        "Aplica-se à gravação e à transmissão. Em Wayland, o Portal captura a tela real via PipeWire; em X11 é usado x11grab.",
        "Applies to recording and live streaming. On Wayland, the Portal captures the real screen via PipeWire; on X11 x11grab is used.",
    ));

    let canvas_current = label("", "live-hint");
    canvas_current.set_wrap(true);
    p_resolution.append(&canvas_current);
    notebook.append_page(&sw_resolution, Some(&tr_label(ui, "Resolução", "Resolution", "")));

    // --------------------------- Áudio ---------------------------
    let (sw_audio, p_audio) = live_page();
    p_audio.append(&live_section(ui, "Codificação de Áudio", "Audio Encoding"));

    let sample_rate = LiveChoice::new(
        vec![
            ("44100".into(), tr_text(ui, "44,1 kHz (música)", "44.1 kHz (music)").into()),
            ("48000".into(), tr_text(ui, "48 kHz (vídeo e live — recomendado)", "48 kHz (video & live — recommended)").into()),
        ],
        &current.sample_rate.to_string(),
        custom_word,
    );
    let channels = LiveChoice::new(
        vec![
            ("1".into(), tr_text(ui, "Mono (1.0)", "Mono (1.0)").into()),
            ("2".into(), tr_text(ui, "Estéreo (2.0)", "Stereo (2.0)").into()),
            ("6".into(), tr_text(ui, "Surround (5.1)", "Surround (5.1)").into()),
        ],
        &current.channels.to_string(),
        custom_word,
    );
    let audio_codec = LiveChoice::new(
        vec![
            ("aac".into(), "AAC".into()),
            ("opus".into(), "Opus (libopus)".into()),
        ],
        &current.audio_codec,
        unavailable_word,
    );
    let (audio_bitrate_box, audio_bitrate) = live_option_slider(
        ui,
        "Bitrate (kbps)",
        "Bitrate (kbps)",
        &LIVE_AUDIO_BITRATE_OPTIONS,
        current.audio_bitrate_kbps,
        Rc::new(|v| format!("{} kbps", v)),
    );
    let audio_grid = live_grid();
    audio_grid.attach(&live_field_labeled(ui, "Sample Rate", "Sample Rate", &sample_rate.dd), 0, 0, 1, 1);
    audio_grid.attach(&live_field_labeled(ui, "Canais", "Channels", &channels.dd), 1, 0, 1, 1);
    p_audio.append(&audio_grid);

    let audio_grid2 = live_grid();
    audio_grid2.attach(&live_field_labeled(ui, "Codec de áudio", "Audio codec", &audio_codec.dd), 0, 0, 1, 1);
    audio_grid2.attach(&audio_bitrate_box, 1, 0, 1, 1);
    p_audio.append(&audio_grid2);
    p_audio.append(&live_note(
        ui,
        "Opus é sempre codificado em 48 kHz (limitação do libopus); AAC segue o Sample Rate selecionado. Bitrate de áudio acima de 512 kbps é limitado pelo motor.",
        "Opus is always encoded at 48 kHz (libopus limitation); AAC follows the selected Sample Rate. Audio bitrate above 512 kbps is limited by the engine.",
    ));

    p_audio.append(&live_section(ui, "Dispositivos Globais", "Global Devices"));
    let mic_opts = vec![
        (String::new(), tr_text(ui, "Automático (seguir painel de Áudio)", "Automatic (follow Audio panel)").to_string()),
        ("default".to_string(), tr_text(ui, "Microfone Padrão do Sistema", "System Default Microphone").to_string()),
    ];
    let mic = LiveChoice::new(mic_opts, &current.mic_device_id, unavailable_word);
    let desktop = LiveChoice::new(
        vec![(
            "@DEFAULT_MONITOR@".to_string(),
            tr_text(ui, "Monitor padrão do sistema (recomendado)", "System default monitor (recommended)").to_string(),
        )],
        &current.desktop_device_id,
        unavailable_word,
    );
    let monitor = LiveChoice::new(
        vec![("default".to_string(), tr_text(ui, "Padrão do sistema", "System default").to_string())],
        &current.monitor_output_id,
        unavailable_word,
    );
    p_audio.append(&live_field_labeled(ui, "Microfone principal", "Main microphone", &mic.dd));
    p_audio.append(&live_field_labeled(ui, "Áudio do Sistema (Desktop)", "System Audio (Desktop)", &desktop.dd));
    p_audio.append(&live_field_labeled(ui, "Monitoramento (saída de áudio)", "Monitoring (audio output)", &monitor.dd));
    p_audio.append(&live_note(
        ui,
        "Os dispositivos globais são aplicados ao salvar e usados nas próximas transmissões e gravações.",
        "Global devices are applied on save and used in the next streams and recordings.",
    ));
    notebook.append_page(&sw_audio, Some(&tr_label(ui, "Áudio", "Audio", "")));

    // --------------------------- Rede ---------------------------
    let (sw_network, p_network) = live_page();
    p_network.append(&live_section(ui, "Rede e Latência", "Network & Latency"));

    let dynamic_bitrate = live_check(tr_text(ui, "Bitrate Dinâmico", "Dynamic Bitrate"), current.dynamic_bitrate);
    p_network.append(&dynamic_bitrate);
    p_network.append(&live_note(
        ui,
        "O estado é salvo e registrado nas estatísticas da transmissão; o ajuste automático de bitrate em tempo real ainda não é aplicado pelo motor FFmpeg desta versão.",
        "The state is saved and recorded in stream statistics; real-time automatic bitrate adjustment is not applied by this version's FFmpeg engine yet.",
    ));

    let network_interface = LiveChoice::new(
        vec![
            (String::new(), tr_text(ui, "Automática (padrão do sistema)", "Automatic (system default)").to_string()),
            ("ethernet".into(), tr_text(ui, "Cabo / Ethernet", "Wired / Ethernet").into()),
            ("wifi".into(), "Wi-Fi".into()),
            ("usb".into(), "USB Tethering".into()),
        ],
        &current.network_interface,
        unavailable_word,
    );
    let bind_address = gtk::Entry::new();
    bind_address.set_hexpand(true);
    bind_address.set_text(&current.bind_address);
    bind_address.set_placeholder_text(Some(tr_text(ui, "automático", "automatic")));
    let network_grid = live_grid();
    network_grid.attach(&live_field_labeled(ui, "Interface de Rede", "Network Interface", &network_interface.dd), 0, 0, 1, 1);
    network_grid.attach(&live_field_labeled(ui, "Bind to IP (endereço de origem)", "Bind to IP (source address)", &bind_address), 1, 0, 1, 1);
    p_network.append(&network_grid);
    p_network.append(&live_note(
        ui,
        "Escolha a interface de rede e, se necessário, informe o IP de origem em Bind to IP. Aplicado a RTMP/RTMPS/SRT.",
        "Choose the network interface and, if needed, enter the source IP in Bind to IP. Applied to RTMP/RTMPS/SRT.",
    ));

    let (stream_delay_box, stream_delay) = live_option_slider(
        ui,
        "Stream Delay (segundos)",
        "Stream Delay (seconds)",
        &STREAM_DELAY_OPTIONS,
        current.stream_delay_seconds,
        Rc::new(|v| format!("{} s", v)),
    );
    p_network.append(&stream_delay_box);
    p_network.append(&live_note(
        ui,
        "Atrasa vídeo e áudio enviados (0 = sem atraso). Útil para limitar o que aparece em caso de queda.",
        "Delays sent video and audio (0 = no delay). Useful to limit what appears if the stream drops.",
    ));

    p_network.append(&live_section(ui, "Gravação Simultânea", "Simultaneous Recording"));
    let record_simultaneous = live_check(
        tr_text(ui, "Iniciar gravação automaticamente junto com a transmissão", "Automatically start recording together with the stream"),
        current.record_simultaneous,
    );
    p_network.append(&record_simultaneous);

    let record_mode_box = boxed(V, 6, "live-subpanel");
    record_mode_box.append(&tr_label(ui, "Modo da gravação simultânea", "Simultaneous recording mode", "live-field-label"));
    let rb_same = live_check(
        tr_text(ui, "Mesma qualidade da live (espelha resolução, FPS, codec e áudio)", "Same quality as live (mirrors resolution, FPS, codec and audio)"),
        false,
    );
    let rb_high = live_check(
        tr_text(ui, "Qualidade superior (60 fps, HEVC, CQ 18, 256 kbps)", "Higher quality (60 fps, HEVC, CQ 18, 256 kbps)"),
        false,
    );
    let rb_record = live_check(
        tr_text(ui, "Utilizar a mesma configuração de gravação (definida em Gravação > Configurar)", "Use the same recording settings (set in Recording > Configure)"),
        false,
    );
    rb_high.set_group(Some(&rb_same));
    rb_record.set_group(Some(&rb_same));
    match current.record_mode.as_str() {
        "higher_quality" => rb_high.set_active(true),
        "same_as_record" => rb_record.set_active(true),
        _ => rb_same.set_active(true),
    }
    record_mode_box.append(&rb_same);
    record_mode_box.append(&rb_high);
    record_mode_box.append(&rb_record);
    p_network.append(&record_mode_box);
    p_network.append(&live_note(
        ui,
        "A gravação simultânea é encerrada automaticamente quando a transmissão termina. O arquivo é salvo na pasta de gravações configurada.",
        "Simultaneous recording stops automatically when the stream ends. The file is saved to the configured recordings folder.",
    ));
    let record_modes = vec![
        ("same_as_live".to_string(), rb_same.clone()),
        ("higher_quality".to_string(), rb_high.clone()),
        ("same_as_record".to_string(), rb_record.clone()),
    ];
    notebook.append_page(&sw_network, Some(&tr_label(ui, "Rede", "Network", "")));
    notebook.set_current_page(Some(0));

    root.append(&notebook);

    let status = label("", "dim");
    status.set_wrap(true);
    root.append(&status);

    let buttons = boxed(H, 8, "");
    let restore_btn = tr_button(ui, "Restaurar padrões", "Restore defaults", "");
    let cancel_btn = tr_button(ui, "Cancelar", "Cancel", "");
    let save_btn = tr_button(ui, "Salvar", "Save", "accent");
    buttons.append(&restore_btn);
    buttons.append(&spacer());
    buttons.append(&cancel_btn);
    buttons.append(&save_btn);
    root.append(&buttons);

    let form = Rc::new(LiveFormWidgets {
        platform,
        protocol,
        server_url,
        stream_key,
        auto_reconnect,
        reconnect_fields,
        reconnect_delay,
        reconnect_max,
        encoder,
        codec,
        nvenc_preset,
        x264_preset,
        nvenc_box,
        x264_box,
        rate_control,
        bitrate,
        gop,
        profile,
        tuning,
        canvas,
        scale,
        filter,
        fps,
        color_format,
        color_space,
        color_range,
        canvas_current,
        sample_rate,
        channels,
        audio_codec,
        audio_bitrate,
        mic,
        desktop,
        monitor,
        dynamic_bitrate,
        network_interface,
        bind_address,
        stream_delay,
        record_simultaneous,
        record_mode_box,
        record_modes,
        platform_hint,
        whip_note,
        capture_backend,
        capture_warn,
        syncing: Rc::new(Cell::new(false)),
        lang_pt: pt,
    });

    form.update_platform_hint();
    form.sync_conditional();

    // Platform change: fill the default server URL and adjust the protocol.
    {
        let f = form.clone();
        let dd = f.platform.dd.clone();
        dd.connect_selected_notify(move |_| {
            if f.syncing.get() { return; }
            let new_platform = f.platform.value();
            let current_url = f.server_url.text().trim().to_string();
            let new_default = live_default_ingest(&new_platform).to_string();
            let was_default = current_url.is_empty()
                || LIVE_PLATFORMS.iter().any(|p| live_default_ingest(p) == current_url.as_str());
            f.syncing.set(true);
            if was_default {
                f.server_url.set_text(&new_default);
            }
            if new_default.starts_with("srt://") {
                f.protocol.set_value("srt");
            } else if new_default.starts_with("rtmps://") {
                f.protocol.set_value("rtmps");
            } else if new_default.starts_with("rtmp://") {
                let protocol = f.protocol.value();
                if protocol == "rtmps" || protocol == "srt" {
                    f.protocol.set_value("rtmp");
                }
            }
            f.syncing.set(false);
            f.update_platform_hint();
            f.sync_conditional();
        });
    }
    // Server URL scheme adjusts the protocol automatically.
    {
        let f = form.clone();
        let entry = f.server_url.clone();
        entry.connect_changed(move |entry| {
            if f.syncing.get() { return; }
            let url = entry.text().trim().to_lowercase();
            let wanted = if url.starts_with("srt://") {
                Some("srt")
            } else if url.starts_with("rtmps://") {
                Some("rtmps")
            } else if url.starts_with("rtmp://") {
                Some("rtmp")
            } else {
                None
            };
            if let Some(protocol) = wanted {
                if f.protocol.value() != protocol {
                    f.syncing.set(true);
                    f.protocol.set_value(protocol);
                    f.syncing.set(false);
                    f.sync_conditional();
                }
            }
        });
    }
    {
        let f = form.clone();
        let dd = f.protocol.dd.clone();
        dd.connect_selected_notify(move |_| {
            if f.syncing.get() { return; }
            f.sync_conditional();
        });
    }
    {
        let f = form.clone();
        let cb = f.auto_reconnect.clone();
        cb.connect_toggled(move |_| {
            if f.syncing.get() { return; }
            f.sync_conditional();
        });
    }
    for dd in [
        form.encoder.dd.clone(),
        form.codec.dd.clone(),
        form.capture_backend.dd.clone(),
    ] {
        let f = form.clone();
        dd.connect_selected_notify(move |_| {
            if f.syncing.get() { return; }
            f.sync_conditional();
        });
    }
    {
        let f = form.clone();
        let dd = f.canvas.dd.clone();
        dd.connect_selected_notify(move |_| {
            if f.syncing.get() { return; }
            f.update_canvas_label();
        });
    }
    {
        let f = form.clone();
        let cb = f.record_simultaneous.clone();
        cb.connect_toggled(move |_| {
            if f.syncing.get() { return; }
            f.sync_conditional();
        });
    }

    {
        let f = form.clone();
        let status = status.clone();
        restore_btn.connect_clicked(move |_| {
            f.set_from(&LiveSettings::default());
            status.set_text(if pt {
                "Padrões restaurados. Clique em Salvar para aplicar."
            } else {
                "Defaults restored. Click Save to apply."
            });
        });
    }
    {
        let (ui2, w) = (ui.clone(), win.clone());
        cancel_btn.connect_clicked(move |_| {
            {
                let mut guard = ui2.live_settings_dialog.borrow_mut();
                if guard.as_ref().map(|x| x == &w).unwrap_or(false) {
                    *guard = None;
                }
            }
            w.close();
        });
    }
    {
        let (ui2, w, f, nb, status) = (ui.clone(), win.clone(), form.clone(), notebook.clone(), status.clone());
        save_btn.connect_clicked(move |_| {
            let mut draft = f.collect();
            let pt_now = ui2.settings.borrow().language_pt;
            let mut error: Option<String> = None;

            if draft.protocol == "whip" {
                error = Some(if pt_now {
                    "WebRTC/WHIP ainda não é suportado pelo FFmpeg desta versão. Escolha RTMP, RTMPS ou SRT.".to_string()
                } else {
                    "WebRTC/WHIP is not supported by this version's FFmpeg. Choose RTMP, RTMPS or SRT.".to_string()
                });
            }
            if error.is_none() && !draft.server_url.is_empty() {
                let low = draft.server_url.to_lowercase();
                if !(low.starts_with("rtmp://") || low.starts_with("rtmps://") || low.starts_with("srt://")) {
                    error = Some(if pt_now {
                        "URL do servidor inválida. Use rtmp://, rtmps:// ou srt://.".to_string()
                    } else {
                        "Invalid server URL. Use rtmp://, rtmps:// or srt://.".to_string()
                    });
                } else if draft.protocol == "srt" && !low.starts_with("srt://") {
                    error = Some(if pt_now {
                        "O protocolo selecionado é SRT: a URL do servidor deve começar com srt://.".to_string()
                    } else {
                        "Selected protocol is SRT: the server URL must start with srt://.".to_string()
                    });
                } else if draft.protocol == "rtmps" && low.starts_with("rtmp://") {
                    let rest = draft.server_url[7..].to_string();
                    draft.server_url = format!("rtmps://{}", rest);
                }
            } else if error.is_none() && draft.protocol == "srt" {
                error = Some(if pt_now {
                    "Informe a URL do servidor SRT (srt://...).".to_string()
                } else {
                    "Enter the SRT server URL (srt://...).".to_string()
                });
            }
            if let Some(msg) = error {
                status.set_text(&msg);
                nb.set_current_page(Some(0));
                return;
            }

            draft.normalize();
            let mut next = ui2.settings.borrow().clone();
            next.live = draft;
            match save_settings(&next) {
                Ok(()) => {
                    apply_settings(&ui2, &next);
                    {
                        let mut guard = ui2.live_settings_dialog.borrow_mut();
                        if guard.as_ref().map(|x| x == &w).unwrap_or(false) {
                            *guard = None;
                        }
                    }
                    w.close();
                }
                Err(err) => {
                    status.set_text(&if pt_now {
                        format!("Não foi possível salvar as configurações: {}", err)
                    } else {
                        format!("Could not save settings: {}", err)
                    });
                }
            }
        });
    }
    {
        let (ui2, w) = (ui.clone(), win.clone());
        win.connect_close_request(move |_| {
            let mut guard = ui2.live_settings_dialog.borrow_mut();
            if guard.as_ref().map(|x| x == &w).unwrap_or(false) {
                *guard = None;
            }
            glib::Propagation::Proceed
        });
    }

    win.set_child(Some(&root));
    win.set_default_widget(Some(&save_btn));
    keep_window(ui, win.clone());
    esc_closes(&win);
    *ui.live_settings_dialog.borrow_mut() = Some(win.clone());
    win.present();
}

#[derive(Clone)]
struct RecordDialogWidgets {
    draft: Rc<RefCell<RecordSettings>>,
    syncing: Rc<Cell<bool>>,
    scale: LiveChoice,
    encoder: LiveChoice,
    codec: LiveChoice,
    nvenc_preset: LiveChoice,
    x264_preset: LiveChoice,
    fps: gtk::Scale,
    quality: gtk::Scale,
    gop: gtk::Scale,
    audio: gtk::Scale,
    output_dir: gtk::Entry,
    status: gtk::Label,
}

impl RecordDialogWidgets {
    fn load(&self, r: &RecordSettings) {
        self.syncing.set(true);
        self.scale.set_value(&r.scale);
        self.encoder.set_value(&r.encoder);
        self.codec.set_value(&r.codec);
        self.nvenc_preset.set_value(&r.nvenc_preset);
        self.x264_preset.set_value(&r.x264_preset);
        self.fps.set_value(option_index(&FPS_VALUES, r.fps as f64) as f64);
        self.quality.set_value(option_index(&CQ_CRF_OPTIONS, r.quality as f64) as f64);
        self.gop.set_value(option_index(&GOP_SECONDS_OPTIONS, r.gop_seconds as f64) as f64);
        self.audio.set_value(option_index(&AUDIO_BITRATE_OPTIONS, r.audio_kbps as f64) as f64);
        self.output_dir.set_text(&r.output_dir);
        *self.draft.borrow_mut() = r.clone();
        self.syncing.set(false);
        self.sync_conditional();
    }

    fn sync_conditional(&self) {
        let enc = self.encoder.value();
        let is_x264 = enc == "x264";
        self.nvenc_preset.dd.set_sensitive(enc == "auto" || enc == "nvenc");
        self.x264_preset.dd.set_sensitive(enc == "auto" || is_x264);
        self.codec.dd.set_sensitive(!is_x264);
        if is_x264 && self.codec.value() != "h264" {
            self.codec.set_value("h264");
            self.draft.borrow_mut().codec = "h264".into();
        }
    }

    fn collect(&self) -> RecordSettings {
        let mut r = self.draft.borrow().clone();
        r.fps = option_value(&FPS_VALUES, self.fps.value());
        r.quality = option_value(&CQ_CRF_OPTIONS, self.quality.value());
        r.gop_seconds = option_value(&GOP_SECONDS_OPTIONS, self.gop.value());
        r.audio_kbps = option_value(&AUDIO_BITRATE_OPTIONS, self.audio.value());
        r.scale = self.scale.value();
        r.encoder = self.encoder.value();
        r.codec = self.codec.value();
        r.nvenc_preset = self.nvenc_preset.value();
        r.x264_preset = self.x264_preset.value();
        r.output_dir = self.output_dir.text().trim().to_string();
        r.normalize();
        r
    }
}

fn open_record_settings_window(ui: &Ui) {
    if let Some(w) = ui.record_settings_dialog.borrow().as_ref() {
        w.present();
        return;
    }
    let pt = ui.settings.borrow().language_pt;
    let mut current = ui.settings.borrow().record.clone();
    current.normalize();

    let win = gtk::Window::builder()
        .title(tr_text(ui, "Configurar Gravação", "Recording Settings"))
        .modal(true)
        .default_width(760)
        .default_height(700)
        .build();
    let root = boxed(V, 10, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_margin_start(12);
    root.set_margin_end(12);
    root.append(&tr_label(ui, "Configurar Gravação", "Recording Settings", "title"));
    let subtitle = tr_label(
        ui,
        "As alterações são salvas em settings.json e valem para a próxima gravação.",
        "Changes are saved to settings.json and apply to the next recording.",
        "dim",
    );
    subtitle.set_wrap(true);
    root.append(&subtitle);

    let page = boxed(V, 10, "live-page");
    page.set_margin_top(8);
    page.set_margin_bottom(8);
    page.set_margin_start(8);
    page.set_margin_end(8);

    page.append(&tr_label(ui, "Perfis rápidos", "Quick presets", "audio-section-title"));
    let profile_row = boxed(H, 8, "");
    let preset_perf = tr_button(ui, "Desempenho (jogo)", "Performance (game)", "");
    preset_perf.set_hexpand(true);
    let preset_bal = tr_button(ui, "Equilibrado", "Balanced", "");
    preset_bal.set_hexpand(true);
    let preset_qual = tr_button(ui, "Qualidade", "Quality", "");
    preset_qual.set_hexpand(true);
    profile_row.append(&preset_perf);
    profile_row.append(&preset_bal);
    profile_row.append(&preset_qual);
    page.append(&profile_row);
    page.append(&live_note(
        ui,
        "Dica: 30 fps + 720p + preset p1 reduzem bastante o custo durante jogos.",
        "Tip: 30 fps + 720p + p1 preset greatly reduces cost while gaming.",
    ));

    page.append(&live_section(ui, "Vídeo", "Video"));
    let scale_options = vec![
        ("native".to_string(), if pt { "Nativa da cena (sem redimensionar)".to_string() } else { "Scene native (no resize)".to_string() }),
        ("1920x1080".to_string(), "1920 × 1080 (Full HD)".to_string()),
        ("1280x720".to_string(), if pt { "1280 × 720 (HD — mais leve)".to_string() } else { "1280 × 720 (HD — lighter)".to_string() }),
        ("854x480".to_string(), if pt { "854 × 480 (SD — muito leve)".to_string() } else { "854 × 480 (SD — very light)".to_string() }),
        ("640x360".to_string(), if pt { "640 × 360 (baixa resolução)".to_string() } else { "640 × 360 (low resolution)".to_string() }),
    ];
    let encoder_options = vec![
        ("auto".to_string(), if pt { "Automático (NVENC → VA-API → x264)".to_string() } else { "Automatic (NVENC → VA-API → x264)".to_string() }),
        ("nvenc".to_string(), if pt { "NVIDIA NVENC (GPU)".to_string() } else { "NVIDIA NVENC (GPU)".to_string() }),
        ("vaapi".to_string(), if pt { "VA-API (AMD/Intel)".to_string() } else { "VA-API (AMD/Intel)".to_string() }),
        ("x264".to_string(), if pt { "CPU libx264 (usa mais CPU)".to_string() } else { "CPU libx264 (uses more CPU)".to_string() }),
    ];
    let codec_options = vec![
        ("hevc".to_string(), if pt { "H.265 / HEVC (arquivos menores)".to_string() } else { "H.265 / HEVC (smaller files)".to_string() }),
        ("h264".to_string(), if pt { "H.264 / AVC (compatível com tudo)".to_string() } else { "H.264 / AVC (plays everywhere)".to_string() }),
    ];
    let nvenc_options: Vec<(String, String)> = RECORD_NVENC_PRESETS.iter().map(|p| {
        let label = match *p {
            "p1" => if pt { "p1 — Mais rápido (menor uso de GPU)" } else { "p1 — Fastest (lowest GPU use)" },
            "p2" => if pt { "p2 — Rápido" } else { "p2 — Fast" },
            "p3" => if pt { "p3 — Rápido / Equilibrado" } else { "p3 — Fast / Balanced" },
            "p4" => if pt { "p4 — Equilibrado" } else { "p4 — Balanced" },
            "p5" => if pt { "p5 — Qualidade (padrão)" } else { "p5 — Quality (default)" },
            "p6" => if pt { "p6 — Qualidade alta" } else { "p6 — High quality" },
            _ => if pt { "p7 — Máxima qualidade" } else { "p7 — Maximum quality" },
        };
        (p.to_string(), label.to_string())
    }).collect();
    let x264_options: Vec<(String, String)> = RECORD_X264_PRESETS.iter().map(|p| {
        let label = match *p {
            "ultrafast" => if pt { "ultrafast — Mais rápido" } else { "ultrafast — Fastest" },
            "superfast" => if pt { "superfast — Muito rápido" } else { "superfast — Very fast" },
            "veryfast" => if pt { "veryfast — Recomendado" } else { "veryfast — Recommended" },
            "faster" => "faster",
            "fast" => "fast",
            "medium" => "medium",
            _ => if pt { "slow — Melhor compressão" } else { "slow — Best compression" },
        };
        (p.to_string(), label.to_string())
    }).collect();
    let scale = LiveChoice::new(scale_options, &current.scale, "");
    let encoder = LiveChoice::new(encoder_options, &current.encoder, "");
    let codec = LiveChoice::new(codec_options, &current.codec, "");
    let nvenc_preset = LiveChoice::new(nvenc_options, &current.nvenc_preset, "");
    let x264_preset = LiveChoice::new(x264_options, &current.x264_preset, "");

    let video_grid = live_grid();
    video_grid.attach(&live_field_labeled(ui, "Resolução de saída", "Output resolution", &scale.dd), 0, 0, 1, 1);
    video_grid.attach(&live_field_labeled(ui, "Codificador", "Encoder", &encoder.dd), 1, 0, 1, 1);
    video_grid.attach(&live_field_labeled(ui, "Codec de vídeo", "Video codec", &codec.dd), 0, 1, 1, 1);
    video_grid.attach(&live_field_labeled(ui, "Preset NVENC", "NVENC preset", &nvenc_preset.dd), 1, 1, 1, 1);
    video_grid.attach(&live_field_labeled(ui, "Preset x264", "x264 preset", &x264_preset.dd), 2, 1, 1, 1);
    page.append(&video_grid);

    let (fps_box, fps) = live_option_slider(
        ui,
        "Taxa de quadros (FPS)",
        "Frame rate (FPS)",
        &FPS_VALUES,
        current.fps,
        Rc::new(|v| format!("{} fps", v)),
    );
    let (quality_box, quality) = live_option_slider(
        ui,
        "Qualidade CQ / CRF",
        "Quality CQ / CRF",
        &CQ_CRF_OPTIONS,
        current.quality,
        Rc::new(|v| format!("{}", v)),
    );
    let (gop_box, gop) = live_option_slider(
        ui,
        "Intervalo de keyframe (GOP)",
        "Keyframe interval (GOP)",
        &GOP_SECONDS_OPTIONS,
        current.gop_seconds,
        Rc::new(|v| format!("{} s", v)),
    );
    let (audio_box, audio) = live_option_slider(
        ui,
        "Áudio AAC",
        "AAC audio",
        &AUDIO_BITRATE_OPTIONS,
        current.audio_kbps,
        Rc::new(|v| format!("{} kbps", v)),
    );
    let sliders_grid = live_grid();
    sliders_grid.attach(&fps_box, 0, 0, 1, 1);
    sliders_grid.attach(&quality_box, 1, 0, 1, 1);
    sliders_grid.attach(&gop_box, 0, 1, 1, 1);
    sliders_grid.attach(&audio_box, 1, 1, 1, 1);
    page.append(&sliders_grid);
    page.append(&live_note(
        ui,
        "O codificador x264 usa sempre H.264. CQ/CRF menor gera mais qualidade e arquivos maiores (18–24 é o equilíbrio usual).",
        "x264 always uses H.264. Lower CQ/CRF gives higher quality and larger files (18–24 is the usual balance).",
    ));

    page.append(&live_section(ui, "Arquivo", "File"));
    let dir_col = boxed(V, 3, "live-field");
    dir_col.append(&tr_label(ui, "Pasta de gravação", "Recording folder", "live-field-label"));
    let dir_row = boxed(H, 8, "");
    let output_dir = gtk::Entry::new();
    output_dir.set_hexpand(true);
    output_dir.set_text(&current.output_dir);
    output_dir.set_placeholder_text(Some(DEFAULT_RECORDINGS_DIR));
    let pick_dir = tr_button(ui, "Escolher...", "Choose...", "");
    dir_row.append(&output_dir);
    dir_row.append(&pick_dir);
    dir_col.append(&dir_row);
    page.append(&dir_col);
    page.append(&live_note(
        ui,
        "Use ~ para a pasta pessoal (ex.: ~/Vídeos/Livecore).",
        "Use ~ for your home folder (e.g. ~/Videos/Livecore).",
    ));

    let scroll = gtk::ScrolledWindow::builder()
        .child(&page)
        .vexpand(true)
        .hexpand(true)
        .min_content_height(420)
        .build();
    root.append(&scroll);

    let status = label("", "audio-note live-hint");
    status.set_wrap(true);
    status.set_xalign(0.0);
    root.append(&status);

    let buttons = boxed(H, 8, "");
    let open_folder_btn = tr_button(ui, "Abrir pasta de destino", "Open destination folder", "");
    buttons.append(&open_folder_btn);
    buttons.append(&spacer());
    let cancel_btn = tr_button(ui, "Cancelar", "Cancel", "");
    let save_btn = tr_button(ui, "Salvar", "Save", "accent");
    buttons.append(&cancel_btn);
    buttons.append(&save_btn);
    root.append(&buttons);

    let widgets = RecordDialogWidgets {
        draft: Rc::new(RefCell::new(current.clone())),
        syncing: Rc::new(Cell::new(false)),
        scale,
        encoder,
        codec,
        nvenc_preset,
        x264_preset,
        fps,
        quality,
        gop,
        audio,
        output_dir,
        status,
    };
    widgets.load(&current);

    {
        let w = widgets.clone();
        widgets.scale.dd.connect_selected_notify(move |_| {
            if w.syncing.get() { return; }
            w.draft.borrow_mut().scale = w.scale.value();
        });
    }
    {
        let w = widgets.clone();
        widgets.encoder.dd.connect_selected_notify(move |_| {
            if w.syncing.get() { return; }
            w.draft.borrow_mut().encoder = w.encoder.value();
            w.sync_conditional();
        });
    }
    {
        let w = widgets.clone();
        widgets.codec.dd.connect_selected_notify(move |_| {
            if w.syncing.get() { return; }
            w.draft.borrow_mut().codec = w.codec.value();
        });
    }
    {
        let w = widgets.clone();
        widgets.nvenc_preset.dd.connect_selected_notify(move |_| {
            if w.syncing.get() { return; }
            w.draft.borrow_mut().nvenc_preset = w.nvenc_preset.value();
        });
    }
    {
        let w = widgets.clone();
        widgets.x264_preset.dd.connect_selected_notify(move |_| {
            if w.syncing.get() { return; }
            w.draft.borrow_mut().x264_preset = w.x264_preset.value();
        });
    }
    {
        let w = widgets.clone();
        widgets.fps.connect_value_changed(move |s| {
            if w.syncing.get() { return; }
            w.draft.borrow_mut().fps = option_value(&FPS_VALUES, s.value());
        });
    }
    {
        let w = widgets.clone();
        widgets.quality.connect_value_changed(move |s| {
            if w.syncing.get() { return; }
            w.draft.borrow_mut().quality = option_value(&CQ_CRF_OPTIONS, s.value());
        });
    }
    {
        let w = widgets.clone();
        widgets.gop.connect_value_changed(move |s| {
            if w.syncing.get() { return; }
            w.draft.borrow_mut().gop_seconds = option_value(&GOP_SECONDS_OPTIONS, s.value());
        });
    }
    {
        let w = widgets.clone();
        widgets.audio.connect_value_changed(move |s| {
            if w.syncing.get() { return; }
            w.draft.borrow_mut().audio_kbps = option_value(&AUDIO_BITRATE_OPTIONS, s.value());
        });
    }
    {
        let w = widgets.clone();
        widgets.output_dir.connect_changed(move |e| {
            if w.syncing.get() { return; }
            w.draft.borrow_mut().output_dir = e.text().trim().to_string();
        });
    }

    for (btn, vals) in [
        (&preset_perf, (30u32, "1280x720", "p1", 23u32)),
        (&preset_bal, (60u32, "native", "p4", 22u32)),
        (&preset_qual, (60u32, "native", "p6", 18u32)),
    ] {
        let w = widgets.clone();
        btn.connect_clicked(move |_| {
            let mut r = w.draft.borrow().clone();
            r.fps = vals.0;
            r.scale = vals.1.to_string();
            r.encoder = "auto".to_string();
            r.codec = "hevc".to_string();
            r.nvenc_preset = vals.2.to_string();
            r.quality = vals.3;
            r.normalize();
            w.load(&r);
        });
    }

    {
        let w = widgets.clone();
        let win_c = win.clone();
        pick_dir.connect_clicked(move |_| {
            let dialog = gtk::FileDialog::builder()
                .title(if pt { "Escolher pasta de gravação" } else { "Choose recording folder" })
                .modal(true)
                .build();
            let start = expand_user_path(&w.output_dir.text());
            if start.exists() {
                dialog.set_initial_folder(Some(&gio::File::for_path(&start)));
            }
            let entry = w.output_dir.clone();
            dialog.select_folder(Some(&win_c), None::<&gio::Cancellable>, move |res| {
                if let Ok(file) = res {
                    if let Some(path) = file.path() {
                        entry.set_text(&path.to_string_lossy());
                    }
                }
            });
        });
    }

    {
        let ui2 = ui.clone();
        open_folder_btn.connect_clicked(move |_| open_recordings_folder(&ui2));
    }
    {
        let (ui2, w) = (ui.clone(), win.clone());
        cancel_btn.connect_clicked(move |_| {
            {
                let mut guard = ui2.record_settings_dialog.borrow_mut();
                if guard.as_ref().map(|x| x == &w).unwrap_or(false) {
                    *guard = None;
                }
            }
            w.close();
        });
    }
    {
        let (ui2, w, wd) = (ui.clone(), win.clone(), widgets.clone());
        save_btn.connect_clicked(move |_| {
            let rec = wd.collect();
            let mut next = ui2.settings.borrow().clone();
            next.record = rec;
            match save_settings(&next) {
                Ok(()) => {
                    apply_settings(&ui2, &next);
                    {
                        let mut guard = ui2.record_settings_dialog.borrow_mut();
                        if guard.as_ref().map(|x| x == &w).unwrap_or(false) {
                            *guard = None;
                        }
                    }
                    w.close();
                }
                Err(err) => {
                    wd.status.set_text(&if pt {
                        format!("Não foi possível salvar as configurações: {}", err)
                    } else {
                        format!("Could not save settings: {}", err)
                    });
                }
            }
        });
    }
    {
        let (ui2, w) = (ui.clone(), win.clone());
        win.connect_close_request(move |_| {
            let mut guard = ui2.record_settings_dialog.borrow_mut();
            if guard.as_ref().map(|x| x == &w).unwrap_or(false) {
                *guard = None;
            }
            glib::Propagation::Proceed
        });
    }

    win.set_child(Some(&root));
    win.set_default_widget(Some(&save_btn));
    keep_window(ui, win.clone());
    esc_closes(&win);
    *ui.record_settings_dialog.borrow_mut() = Some(win.clone());
    win.present();
}

fn open_file_dialog(ui: &Ui, kind: Kind, title: &str) {
    let dialog = gtk::FileDialog::builder().title(title).modal(true).build();
    let home = glib::home_dir();
    dialog.set_initial_folder(Some(&gio::File::for_path(&home)));
    let parent = ui.area.root().and_downcast::<gtk::Window>();
    let ui2 = ui.clone();
    let fallback = title.to_string();
    dialog.open(parent.as_ref(), None::<&gio::Cancellable>, move |res| {
        if let Ok(file) = res {
            let path = file.path();
            let name = path.as_ref()
                .and_then(|p| p.file_name())
                .map(|s| s.to_string_lossy().to_string())
                .unwrap_or(fallback);
            let source = path.map(|p| p.to_string_lossy().to_string());
            ui2.add_kind(kind, &name, source);
        }
    });
}

fn list_open_windows() -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(o) = Command::new("xprop").args(["-root", "_NET_CLIENT_LIST"]).output() {
        let txt = String::from_utf8_lossy(&o.stdout);
        if let Some((_, ids)) = txt.split_once('#') {
            for id in ids.split(',') {
                let id = id.trim();
                if !id.starts_with("0x") { continue; }
                if let Ok(p) = Command::new("xprop").args(["-id", id, "_NET_WM_NAME", "WM_NAME"]).output() {
                    let s = String::from_utf8_lossy(&p.stdout);
                    let mut title = None;
                    for line in s.lines() {
                        if let Some(start) = line.find('"') {
                            if let Some(end) = line.rfind('"') {
                                if end > start {
                                    title = Some(line[start + 1..end].to_string());
                                    break;
                                }
                            }
                        }
                    }
                    if let Some(t) = title {
                        if !t.is_empty() && !t.contains("Livecore Studio") && !out.contains(&t) {
                            out.push(t);
                        }
                    }
                }
            }
        }
    }
    out
}

fn open_window_chooser(ui: &Ui) {
    capture::choose_window_source(ui, None);
}

fn fit_source_rect_for_aspect(src_w: u32, src_h: u32, stage_aspect: f64) -> (f64, f64, f64, f64) {
    // x/y/w/h são frações da largura/altura do palco. Para a fonte preencher
    // o palco sem recorte (cover), a proporção normalizada divide-se pela
    // proporção atual do palco (16:9 no horizontal, 9:16 no vertical).
    let aspect = (src_w.max(1) as f64) / (src_h.max(1) as f64);
    let stage_aspect = if stage_aspect > 0.05 { stage_aspect } else { 16.0 / 9.0 };
    let norm_aspect = aspect / stage_aspect;
    let fill = 1.0;
    let (w, h) = if norm_aspect >= 1.0 {
        (fill, fill / norm_aspect)
    } else {
        (fill * norm_aspect, fill)
    };
    ((1.0 - w) / 2.0, (1.0 - h) / 2.0, w, h)
}

#[cfg(test)]
fn fit_source_rect(src_w: u32, src_h: u32) -> (f64, f64, f64, f64) {
    fit_source_rect_for_aspect(src_w, src_h, 16.0 / 9.0)
}

fn open_window_chooser_legacy(ui: &Ui, reason: &str) {
    let mut choices: Vec<(String, Rc<dyn Fn()>)> = Vec::new();
    for title in list_open_windows() {
        let ui2 = ui.clone();
        let t = title.clone();
        choices.push((title, Rc::new(move || { ui2.add_kind(Kind::Window, &t, Some(t.clone())); })));
    }
    let ui2 = ui.clone();
    choices.push(("Tela inteira (monitor principal)".to_string(), Rc::new(move || {
        ui2.add_kind(Kind::Window, "Tela inteira", Some("monitor".into()));
    })));
    let sub = format!("{}. Escolha uma janela aberta para inserir na cena:", reason);
    choice_dialog(ui, "Seleção de Janelas (GNOME)", &sub, choices);
}

fn detect_cameras() -> Vec<(String, String, String)> {
    let mut out: Vec<(String, String, String)> = Vec::new();
    if let Ok(o) = Command::new("v4l2-ctl").arg("--list-devices").output() {
        if o.status.success() {
            let txt = String::from_utf8_lossy(&o.stdout);
            let mut cur: Option<String> = None;
            let mut have_dev = false;
            for line in txt.lines() {
                if line.trim().is_empty() { cur = None; have_dev = false; continue; }
                let indented = line.chars().next().map(|c| c.is_whitespace()).unwrap_or(true);
                if !indented {
                    cur = Some(line.trim().trim_end_matches(':').to_string());
                    have_dev = false;
                } else if let Some(name) = &cur {
                    let dev = line.trim();
                    if !have_dev && dev.starts_with("/dev/video") {
                        let lower = name.to_lowercase();
                        let virt = ["loopback", "virtual", "dummy"].iter().any(|k| lower.contains(k));
                        out.push((name.clone(), dev.to_string(), if virt { "Virtual".into() } else { "Física".into() }));
                        have_dev = true;
                    }
                }
            }
        }
    }
    if out.is_empty() {
        if let Ok(rd) = std::fs::read_dir("/dev") {
            let mut devs: Vec<String> = rd.filter_map(|e| e.ok())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|n| n.starts_with("video"))
                .collect();
            devs.sort();
            for d in devs {
                out.push((format!("Câmera ({d})"), format!("/dev/{d}"), "Física".into()));
            }
        }
    }
    out
}

fn choose_camera_source(ui: &Ui, target: Option<u64>) {
    let cams = detect_cameras();
    if cams.is_empty() {
        let pt = ui.settings.borrow().language_pt;
        let msg = if pt {
            "Nenhuma câmera V4L2 encontrada. Verifique se a webcam (ou câmera virtual, ex.: Camcore) está conectada e ativa."
        } else {
            "No V4L2 camera found. Check that the webcam (or virtual camera, e.g. Camcore) is connected and running."
        };
        info_dialog(ui, tr_text(ui, "Câmera", "Camera"), msg);
        return;
    }
    let mut choices: Vec<(String, Rc<dyn Fn()>)> = Vec::new();
    for (name, dev, kind) in cams {
        let ui2 = ui.clone();
        let n = name.clone();
        let d = dev.clone();
        let k = kind.clone();
        choices.push((format!("{name}  ·  {kind}  ({dev})"), Rc::new(move || {
            let card = serde_json::json!({
                "id": format!("camera:{}", d),
                "name": n,
                "title": n,
                "captureType": "camera",
                "device": d,
                "kind": k,
            });
            capture::start_acquire(&ui2, target, card, n.clone());
        })));
    }
    choice_dialog(
        ui,
        tr_text(ui, "Selecionar Câmera", "Select Camera"),
        tr_text(ui, "Câmeras virtuais e físicas detectadas:", "Detected virtual and physical cameras:"),
        choices,
    );
}

fn open_camera_chooser(ui: &Ui) {
    choose_camera_source(ui, None);
}

// ---------------------------------------------------------------------------
// Barras e painéis
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// Menus superiores (itens espelhados do index.html)
// ---------------------------------------------------------------------------

const VIDEO_FILTERS_DEF: [(&str, &str); 7] = [
    ("LUT", "Perfil cinematográfico / curva de cor 3D"),
    ("Chroma Key", "Recorte de fundo verde/azul com tolerância"),
    ("Color Key", "Remoção seletiva por matiz específica"),
    ("SDR→HDR", "Expansão dinâmica de luminância e contraste"),
    ("Correção de Cor", "Brilho, contraste e saturação balanceados"),
    ("Nitidez", "Realce de microdetalhes e bordas"),
    ("Remoção de Ruído", "Suavização espacial de granulação ISO"),
];

const BUILTIN_PLUGINS: [(&str, &str); 9] = [
    ("Redução de Ruído", "Efeitos"),
    ("Compressor Dinâmico", "Efeitos"),
    ("Equalizador Paramétrico 8-Band", "Efeitos"),
    ("Reverb Studio Plate", "Efeitos"),
    ("Chorus Estéreo", "Efeitos"),
    ("Pitch Shifter / Modulador Vocal", "Efeitos"),
    ("Ganho & Limiter", "Efeitos"),
    ("Synth Pad Ambiental", "Instrumentos"),
    ("Piano Elétrico Rhodes VST", "Instrumentos"),
];

const TOP_MENU_NAMES: [&str; 13] = [
    "Arquivo", "Editar", "Painel", "Cenas", "Camadas", "Live", "Gravação",
    "Filtros", "Áudio", "Plugins", "Templates", "Contas", "Configurações",
];

// Posições: (rótulo, eixo X: 0=esquerda 1=centro 2=direita, eixo Y: 0=topo 1=centro 2=base)
const LAYER_POSITIONS: [(&str, u8, u8); 8] = [
    ("Superior Esquerda", 0, 0),
    ("Superior Centralizado", 1, 0),
    ("Superior Direita", 2, 0),
    ("Esquerdo Centralizado", 0, 1),
    ("Direito Centralizado", 2, 1),
    ("Inferior Esquerda", 0, 2),
    ("Inferior Centralizado", 1, 2),
    ("Inferior Direita", 2, 2),
];

#[derive(Clone)]
enum TopItem {
    Action { label: String, shortcut: Option<&'static str>, checked: bool, action: Rc<dyn Fn()> },
    Sep,
}

#[derive(Clone, Default)]
struct MenuFlags {
    connected: Rc<RefCell<Option<String>>>,
}

fn top_action(label: impl Into<String>, action: impl Fn() + 'static) -> TopItem {
    TopItem::Action { label: label.into(), shortcut: None, checked: false, action: Rc::new(action) }
}
fn top_action_s(label: impl Into<String>, shortcut: &'static str, action: impl Fn() + 'static) -> TopItem {
    TopItem::Action { label: label.into(), shortcut: Some(shortcut), checked: false, action: Rc::new(action) }
}
fn top_action_c(label: impl Into<String>, checked: bool, action: impl Fn() + 'static) -> TopItem {
    TopItem::Action { label: label.into(), shortcut: None, checked, action: Rc::new(action) }
}

fn info_dialog(ui: &Ui, title: &str, body: &str) {
    let win = gtk::Window::builder().title(title).modal(true).default_width(440).build();
    let root = boxed(V, 10, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(14); root.set_margin_bottom(14); root.set_margin_start(14); root.set_margin_end(14);
    root.append(&label(title, "title"));
    let msg = label(body, "");
    msg.set_wrap(true);
    msg.set_xalign(0.0);
    msg.set_max_width_chars(60);
    root.append(&msg);
    let ok = button("OK", "accent");
    ok.set_halign(gtk::Align::End);
    let w = win.clone();
    ok.connect_clicked(move |_| w.close());
    root.append(&ok);
    win.set_child(Some(&root));
    win.set_default_widget(Some(&ok));
    keep_window(ui, win.clone());
    esc_closes(&win);
    win.present();
}




// ---------------------------------------------------------------------------
// Janela "Nova Sessão" — templates iniciais Horizontal / Vertical
// ---------------------------------------------------------------------------

fn draw_template_thumb(cr: &cairo::Context, w: f64, h: f64, vertical: bool, accent: (f64, f64, f64)) {
    // Fundo do mini-palco.
    cr.set_source_rgb(0.055, 0.065, 0.09);
    cr.rectangle(0.0, 0.0, w, h);
    let _ = cr.fill();

    let (pw, ph) = if vertical {
        ((h - 8.0) * 9.0 / 16.0, h - 8.0)
    } else {
        (w - 16.0, (w - 16.0) * 9.0 / 16.0)
    };
    let px = (w - pw) / 2.0;
    let py = (h - ph) / 2.0;

    // Retângulo da cena (9:16 ou 16:9).
    cr.set_source_rgb(0.10, 0.13, 0.19);
    cr.rectangle(px, py, pw, ph);
    let _ = cr.fill();
    cr.set_source_rgb(0.32, 0.38, 0.48);
    cr.set_line_width(1.0);
    cr.rectangle(px + 0.5, py + 0.5, pw - 1.0, ph - 1.0);
    let _ = cr.stroke();

    // Bloco CAM e área de conteúdo.
    let (cam_x, cam_y, cam_w, cam_h, content_y, content_h) = if vertical {
        (
            px + pw * 0.10,
            py + ph * 0.06,
            pw * 0.80,
            ph * 0.34,
            py + ph * 0.46,
            ph * 0.46,
        )
    } else {
        (
            px + pw * 0.68,
            py + ph * 0.64,
            pw * 0.28,
            ph * 0.30,
            py + ph * 0.10,
            ph * 0.76,
        )
    };
    // Conteúdo/janela em tracejado.
    cr.set_source_rgba(0.70, 0.76, 0.84, 0.55);
    cr.set_dash(&[4.0, 3.0], 0.0);
    cr.set_line_width(1.0);
    cr.rectangle(px + pw * 0.08, content_y, pw * 0.84, content_h);
    let _ = cr.stroke();
    cr.set_dash(&[], 0.0);

    // Câmera em destaque.
    cr.set_source_rgb(accent.0, accent.1, accent.2);
    cr.rectangle(cam_x, cam_y, cam_w, cam_h);
    let _ = cr.fill();
    cr.set_source_rgb(1.0, 1.0, 1.0);
    cr.set_line_width(1.0);
    cr.rectangle(cam_x + 0.5, cam_y + 0.5, (cam_w - 1.0).max(0.0), (cam_h - 1.0).max(0.0));
    let _ = cr.stroke();

    cr.select_font_face("Sans", cairo::FontSlant::Normal, cairo::FontWeight::Bold);
    cr.set_font_size(8.0);
    cr.set_source_rgb(1.0, 1.0, 1.0);
    if let Ok(ext) = cr.text_extents("CAM") {
        cr.move_to(
            cam_x + (cam_w - ext.width()) / 2.0 - ext.x_bearing(),
            cam_y + (cam_h - ext.height()) / 2.0 - ext.y_bearing(),
        );
    } else {
        cr.move_to(cam_x + 4.0, cam_y + cam_h / 2.0);
    }
    let _ = cr.show_text("CAM");

    // Legenda da orientação no canto.
    cr.set_font_size(8.0);
    cr.set_source_rgba(0.76, 0.81, 0.88, 0.85);
    let label = if vertical { "9:16" } else { "16:9" };
    cr.move_to(px + 6.0, py + ph - 6.0);
    let _ = cr.show_text(label);
}

fn template_card(
    vertical: bool,
    accent: (f64, f64, f64),
    lang_pt: bool,
) -> (gtk::ToggleButton, gtk::Box) {
    let btn = gtk::ToggleButton::new();
    btn.add_css_class("tpl-card");
    btn.set_hexpand(true);
    btn.set_halign(gtk::Align::Fill);
    let content = boxed(V, 6, "");
    let title = if vertical {
        if lang_pt { "Vertical (1080×1920)" } else { "Vertical (1080×1920)" }
    } else {
        if lang_pt { "Horizontal (1920×1080)" } else { "Horizontal (1920×1080)" }
    };
    let title_lbl = label(title, "tpl-title");
    title_lbl.set_halign(gtk::Align::Center);
    content.append(&title_lbl);

    let area = gtk::DrawingArea::builder()
        .content_width(190)
        .content_height(108)
        .hexpand(true)
        .halign(gtk::Align::Center)
        .build();
    area.set_draw_func(move |_, cr, w, h| {
        draw_template_thumb(cr, w as f64, h as f64, vertical, accent);
    });
    content.append(&area);

    let hint_text = if vertical {
        if lang_pt { "TikTok • Reels • Shorts" } else { "TikTok • Reels • Shorts" }
    } else {
        if lang_pt { "YouTube • Twitch • Kick" } else { "YouTube • Twitch • Kick" }
    };
    let hint = label(hint_text, "tpl-hint");
    hint.set_halign(gtk::Align::Center);
    content.append(&hint);

    btn.set_child(Some(&content));
    (btn, content)
}

fn clear_welcome_dialog(ui: &Ui, win: &gtk::Window) {
    let mut guard = ui.welcome_dialog.borrow_mut();
    if guard.as_ref().map(|w| w == win).unwrap_or(false) {
        *guard = None;
    }
}

/// Aplica o layout do template (janela ao fundo, webcam à frente) preservando
/// as restantes camadas e respetivas fontes/capturas.
fn apply_scene_template(ui: &Ui, vertical: bool) {
    ui.push_undo();
    let cam_rect = if vertical {
        (0.10, 0.06, 0.80, 0.34)
    } else {
        (0.68, 0.66, 0.28, 0.28)
    };
    let (existing_win, existing_cam) = {
        let st = ui.state.borrow();
        (
            st.objects.iter().find(|o| o.kind == Kind::Window).map(|o| o.id),
            st.objects.iter().find(|o| o.kind == Kind::Camera).map(|o| o.id),
        )
    };
    let win_id = existing_win.unwrap_or_else(|| {
        ui.new_object(Kind::Window, "Janela Principal", None, (0.0, 0.0, 1.0, 1.0))
    });
    let cam_id = existing_cam.unwrap_or_else(|| {
        ui.new_object(Kind::Camera, "Webcam Principal", None, cam_rect)
    });
    {
        let mut st = ui.state.borrow_mut();
        for o in st.objects.iter_mut() {
            if o.id == win_id {
                o.x = 0.0;
                o.y = 0.0;
                o.w = 1.0;
                o.h = 1.0;
            } else if o.id == cam_id {
                o.x = cam_rect.0;
                o.y = cam_rect.1;
                o.w = cam_rect.2;
                o.h = cam_rect.3;
            }
        }
        // Janela no fundo, webcam por cima; restantes camadas preservadas no meio.
        let win_obj = st.objects.iter().find(|o| o.id == win_id).cloned();
        let cam_obj = st.objects.iter().find(|o| o.id == cam_id).cloned();
        let middle: Vec<SceneObject> = st
            .objects
            .iter()
            .filter(|o| o.id != win_id && o.id != cam_id)
            .cloned()
            .collect();
        let mut ordered = Vec::with_capacity(st.objects.len());
        if let Some(w) = win_obj { ordered.push(w); }
        ordered.extend(middle);
        if let Some(c) = cam_obj { ordered.push(c); }
        st.objects = ordered;
        st.selected.clear();
        st.selected.insert(cam_id);
        st.hovered = None;
        st.layer_dragging = None;
        st.dragging_objects = false;
    }
    ui.rebuild_layers();
    let ids: Vec<u64> = ui.state.borrow().objects.iter().map(|o| o.id).collect();
    for id in ids {
        ui.publish_layer_fx(id);
    }
    ui.refresh();
}

fn open_new_session_window(ui: &Ui, force: bool) {
    if !force && !ui.settings.borrow().welcome_tpl {
        return;
    }
    if let Some(w) = ui.welcome_dialog.borrow().as_ref() {
        w.present();
        return;
    }
    let (pt, current_canvas, current_bitrate, current_preview, dont_show, accent) = {
        let s = ui.settings.borrow();
        (
            s.language_pt,
            s.live.canvas.clone(),
            s.live.bitrate_kbps,
            s.capture.resolution.clone(),
            !s.welcome_tpl,
            s.accent_rgb(),
        )
    };
    let initial_vertical = canvas_aspect(&current_canvas) < 1.0;
    let initial_res = normalize_res(&current_canvas).unwrap_or_else(|| {
        if initial_vertical { "1080x1920".into() } else { "1920x1080".into() }
    });

    let win = gtk::Window::builder()
        .title(if pt { "Nova Sessão" } else { "New Session" })
        .modal(true)
        .default_width(680)
        .default_height(660)
        .build();
    let root = boxed(V, 12, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(16);
    root.set_margin_bottom(16);
    root.set_margin_start(16);
    root.set_margin_end(16);
    root.append(&label(
        if pt { "Nova Sessão" } else { "New Session" },
        "title",
    ));
    let sub = label(
        if pt {
            "Escolha um modelo inicial com janela e webcam já posicionados:"
        } else {
            "Choose a starting template with window and webcam already positioned:"
        },
        "dim",
    );
    sub.set_wrap(true);
    root.append(&sub);

    let cards = boxed(H, 12, "tpl-cards");
    cards.set_homogeneous(true);
    let (horiz_btn, _) = template_card(false, accent, pt);
    let (vert_btn, _) = template_card(true, accent, pt);
    cards.append(&horiz_btn);
    cards.append(&vert_btn);
    root.append(&cards);

    let section_title = label(
        if pt { "Configuração básica" } else { "Basic settings" },
        "session-section-title",
    );
    root.append(&section_title);
    let scene_title = label(
        if pt { "Configuração da cena" } else { "Scene configuration" },
        "session-section-title",
    );
    root.append(&scene_title);

    let res_options: Vec<(String, String)> = vec![
        ("1920x1080".into(), if pt { "1920 × 1080 (Horizontal 16:9 Full HD)".into() } else { "1920 × 1080 (Horizontal 16:9 Full HD)".into() }),
        ("2560x1440".into(), "2560 × 1440 (Horizontal 16:9 QHD)".into()),
        ("1280x720".into(), if pt { "1280 × 720 (Horizontal 16:9 HD)".into() } else { "1280 × 720 (Horizontal 16:9 HD)".into() }),
        ("3840x2160".into(), "3840 × 2160 (Horizontal 16:9 4K UHD)".into()),
        ("1080x1920".into(), if pt { "1080 × 1920 (Vertical 9:16 Full HD)".into() } else { "1080 × 1920 (Vertical 9:16 Full HD)".into() }),
        ("720x1280".into(), if pt { "720 × 1280 (Vertical 9:16 HD)".into() } else { "720 × 1280 (Vertical 9:16 HD)".into() }),
    ];
    let res_choice = LiveChoice::new(res_options, &initial_res, if pt { "personalizado" } else { "custom" });
    let bitrate_spin = gtk::SpinButton::with_range(1_000.0, 25_000.0, 500.0);
    bitrate_spin.set_digits(0);
    bitrate_spin.set_numeric(true);
    bitrate_spin.set_hexpand(true);
    bitrate_spin.set_value(current_bitrate.clamp(1_000, 25_000) as f64);
    let preview_options: Vec<(String, String)> = capture::CAPTURE_RESOLUTIONS
        .iter()
        .map(|(v, p, e)| (v.to_string(), if pt { p.to_string() } else { e.to_string() }))
        .collect();
    let preview_choice = LiveChoice::new(
        preview_options,
        &current_preview,
        if pt { "personalizado" } else { "custom" },
    );

    let grid = live_grid();
    grid.attach(
        &live_field_labeled(ui, "Resolução", "Resolution", &res_choice.dd),
        0,
        0,
        1,
        1,
    );
    grid.attach(
        &live_field_labeled(ui, "Bitrate (kbps)", "Bitrate (kbps)", &bitrate_spin),
        1,
        0,
        1,
        1,
    );
    root.append(&grid);
    root.append(&live_field_labeled(
        ui,
        "Prévia de captura",
        "Capture preview",
        &preview_choice.dd,
    ));
    let preview_hint = label(
        if pt {
            "Afeta apenas a prévia exibida no palco; gravação e transmissão seguem a resolução da cena."
        } else {
            "Affects only the preview shown on stage; recording and streaming use the scene resolution."
        },
        "dim",
    );
    preview_hint.set_wrap(true);
    root.append(&preview_hint);

    let chk = live_check(
        if pt {
            "Não exibir novamente na inicialização (reative via menu de opções - Template)"
        } else {
            "Do not show again on startup (re-enable via Options - Templates menu)"
        },
        dont_show,
    );
    root.append(&chk);

    let status = label("", "live-hint");
    status.set_wrap(true);
    root.append(&status);

    let buttons = boxed(H, 8, "");
    buttons.set_halign(gtk::Align::End);
    let cancel = button(if pt { "Cancelar" } else { "Cancel" }, "");
    let confirm = button(if pt { "Confirmar" } else { "Confirm" }, "accent");
    buttons.append(&cancel);
    buttons.append(&confirm);
    root.append(&buttons);

    let selected_vertical = Rc::new(Cell::new(initial_vertical));
    let syncing = Rc::new(Cell::new(false));
    let apply_selected_classes = {
        let h = horiz_btn.clone();
        let v = vert_btn.clone();
        Rc::new(move |vertical: bool| {
            if vertical {
                h.remove_css_class("selected");
                v.add_css_class("selected");
            } else {
                h.add_css_class("selected");
                v.remove_css_class("selected");
            }
        })
    };
    apply_selected_classes(initial_vertical);
    syncing.set(true);
    horiz_btn.set_active(!initial_vertical);
    vert_btn.set_active(initial_vertical);
    syncing.set(false);

    // Seleção do cartão (Horizontal/Vertical) sincronizada com a resolução.
    {
        let h = horiz_btn.clone();
        let v = vert_btn.clone();
        let res = res_choice.clone();
        let sel = selected_vertical.clone();
        let sync = syncing.clone();
        let classes = apply_selected_classes.clone();
        let _ = &res;
        h.connect_toggled(move |btn| {
            if sync.get() {
                return;
            }
            if !btn.is_active() {
                if !sel.get() {
                    sync.set(true);
                    btn.set_active(true);
                    sync.set(false);
                }
                return;
            }
            sync.set(true);
            sel.set(false);
            v.set_active(false);
            classes(false);
            res.set_value("1920x1080");
            sync.set(false);
        });
    }
    {
        let h = horiz_btn.clone();
        let v = vert_btn.clone();
        let res = res_choice.clone();
        let sel = selected_vertical.clone();
        let sync = syncing.clone();
        let classes = apply_selected_classes.clone();
        v.connect_toggled(move |btn| {
            if sync.get() {
                return;
            }
            if !btn.is_active() {
                if sel.get() {
                    sync.set(true);
                    btn.set_active(true);
                    sync.set(false);
                }
                return;
            }
            sync.set(true);
            sel.set(true);
            h.set_active(false);
            classes(true);
            res.set_value("1080x1920");
            sync.set(false);
        });
    }
    {
        let h = horiz_btn.clone();
        let v = vert_btn.clone();
        let res = res_choice.clone();
        let sel = selected_vertical.clone();
        let sync = syncing.clone();
        let classes = apply_selected_classes.clone();
        res.dd.clone().connect_selected_notify(move |_| {
            if sync.get() {
                return;
            }
            let vertical = canvas_aspect(&res.value()) < 1.0;
            sel.set(vertical);
            sync.set(true);
            h.set_active(!vertical);
            v.set_active(vertical);
            classes(vertical);
            sync.set(false);
        });
    }

    {
        let (ui2, w, chk2) = (ui.clone(), win.clone(), chk.clone());
        cancel.connect_clicked(move |_| {
            if chk2.is_active() && ui2.settings.borrow().welcome_tpl {
                ui2.settings.borrow_mut().welcome_tpl = false;
                let _ = persist_current_settings(&ui2);
            }
            clear_welcome_dialog(&ui2, &w);
            w.close();
        });
    }
    {
        let (ui2, w, chk2, res2, bit2, pv2, st2, sel2) = (
            ui.clone(),
            win.clone(),
            chk.clone(),
            res_choice.clone(),
            bitrate_spin.clone(),
            preview_choice.clone(),
            status.clone(),
            selected_vertical.clone(),
        );
        confirm.connect_clicked(move |_| {
            let raw_res = res2.value();
            let chosen = normalize_res(&raw_res).unwrap_or_else(|| {
                if sel2.get() { "1080x1920".into() } else { "1920x1080".into() }
            });
            let vertical = canvas_aspect(&chosen) < 1.0;
            let bitrate_kbps = snap_option(
                &VIDEO_BITRATE_OPTIONS,
                bit2.value().round().clamp(0.0, 25_000.0) as u32,
            );
            let preview_res = {
                let v = pv2.value();
                if capture::CAPTURE_RESOLUTIONS.iter().any(|r| r.0 == v) {
                    v
                } else {
                    ui2.settings.borrow().capture.resolution.clone()
                }
            };
            let show_again = !chk2.is_active();
            let mut next = ui2.settings.borrow().clone();
            next.welcome_tpl = show_again;
            next.live.canvas = chosen.clone();
            next.live.scale = "native".into();
            next.live.bitrate_kbps = bitrate_kbps;
            next.live.normalize();
            next.capture.resolution = preview_res;
            next.capture.profile = "custom".into();
            next.capture.normalize();
            match save_settings(&next) {
                Ok(()) => {
                    apply_settings(&ui2, &next);
                    apply_scene_template(&ui2, vertical);
                    save_scene_now(&ui2, true);
                    ui2.view_fit();
                    clear_welcome_dialog(&ui2, &w);
                    w.close();
                }
                Err(e) => {
                    let pt2 = ui2.settings.borrow().language_pt;
                    st2.set_text(&if pt2 {
                        format!("Não foi possível salvar as configurações: {}", e)
                    } else {
                        format!("Could not save settings: {}", e)
                    });
                }
            }
        });
    }

    win.set_child(Some(&root));
    win.set_default_widget(Some(&confirm));
    keep_window(ui, win.clone());
    esc_closes(&win);
    {
        let (ui3, w3) = (ui.clone(), win.clone());
        win.connect_close_request(move |_| {
            clear_welcome_dialog(&ui3, &w3);
            glib::Propagation::Proceed
        });
    }
    *ui.welcome_dialog.borrow_mut() = Some(win.clone());
    win.present();
    let confirm_focus = confirm.clone();
    glib::idle_add_local_once(move || {
        let _ = confirm_focus.grab_focus();
    });
}

// ---------------------------------------------------------------------------
// Persistência automática da cena (camadas, fontes, câmera e filtros)
// ---------------------------------------------------------------------------

fn scene_path() -> PathBuf {
    settings_path().with_file_name("scene.json")
}

fn kind_key(kind: Kind) -> &'static str {
    match kind {
        Kind::Camera => "camera",
        Kind::Text => "text",
        Kind::Image => "image",
        Kind::Video => "video",
        Kind::Audio => "audio",
        Kind::Window => "window",
        Kind::Slides => "slides",
        Kind::Generic => "generic",
    }
}

fn kind_from_key(s: &str) -> Option<Kind> {
    match s.trim().to_ascii_lowercase().as_str() {
        "camera" | "webcam" => Some(Kind::Camera),
        "text" => Some(Kind::Text),
        "image" => Some(Kind::Image),
        "video" => Some(Kind::Video),
        "audio" => Some(Kind::Audio),
        "window" | "capture" => Some(Kind::Window),
        "slides" => Some(Kind::Slides),
        "generic" => Some(Kind::Generic),
        _ => None,
    }
}

fn finite_f64(v: f64, fallback: f64) -> f64 {
    if v.is_finite() { v } else { fallback }
}

fn finite_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

fn fx_state_to_json(fx: &fx_ui::LayerFxState) -> serde_json::Value {
    let values: Vec<serde_json::Value> = fx
        .values
        .iter()
        .map(|row| serde_json::Value::Array(row.iter().map(|v| serde_json::json!(finite_f32(*v))).collect()))
        .collect();
    let colors: Vec<serde_json::Value> = fx
        .color
        .iter()
        .map(|row| serde_json::Value::Array(row.iter().map(|v| serde_json::json!(finite_f32(*v))).collect()))
        .collect();
    serde_json::json!({"values": values, "color": colors, "lutPath": fx.lut_path})
}

fn fx_state_from_json(v: Option<&serde_json::Value>) -> fx_ui::LayerFxState {
    let mut fx = fx_ui::LayerFxState::default();
    let Some(v) = v else { return fx; };
    if let Some(lut) = v.get("lutPath").and_then(|x| x.as_str()) {
        fx.lut_path = lut.to_string();
    }
    if let Some(rows) = v.get("values").and_then(|x| x.as_array()) {
        for (fi, row) in rows.iter().take(fx_ui::FX_COUNT).enumerate() {
            if let Some(vals) = row.as_array() {
                for (pi, val) in vals.iter().take(fx_ui::MAX_FX_PARAMS).enumerate() {
                    if let Some(n) = val.as_f64() {
                        if n.is_finite() {
                            fx.values[fi][pi] = n as f32;
                        }
                    }
                }
            }
        }
    }
    if let Some(rows) = v.get("color").and_then(|x| x.as_array()) {
        for (fi, row) in rows.iter().take(fx_ui::FX_COUNT).enumerate() {
            if let Some(vals) = row.as_array() {
                for ci in 0..3 {
                    if let Some(n) = vals.get(ci).and_then(|x| x.as_f64()) {
                        if n.is_finite() {
                            fx.color[fi][ci] = n as f32;
                        }
                    }
                }
            }
        }
    }
    fx_ui::sanitize_state(&mut fx);
    fx
}

fn scene_objects_array(objects: &[SceneObject]) -> Vec<serde_json::Value> {
    objects
        .iter()
        .map(|o| {
            serde_json::json!({
                "id": o.id,
                "kind": kind_key(o.kind),
                "name": o.name,
                "source": o.source,
                "x": finite_f64(o.x, 0.0),
                "y": finite_f64(o.y, 0.0),
                "w": finite_f64(o.w, 0.2),
                "h": finite_f64(o.h, 0.2),
                "visible": o.visible,
                "mask": o.mask,
                "frame": o.frame,
                "effects": o.effects,
                "fx": fx_state_to_json(&o.fx),
                "captureDevice": o.capture_device,
                "captureName": o.capture_name,
            })
        })
        .collect()
}

#[cfg(test)]
fn scene_objects_to_json(objects: &[SceneObject]) -> serde_json::Value {
    serde_json::json!({"version": 1, "objects": scene_objects_array(objects)})
}

fn audio_fx_to_json(fx: &AudioFxState) -> serde_json::Value {
    let mut ac = serde_json::Map::new();
    fx.write_json(&mut ac);
    ac.remove("fx").unwrap_or(serde_json::Value::Null)
}

fn audio_fx_from_json(v: Option<&serde_json::Value>, fallback: &AudioFxState) -> AudioFxState {
    let Some(v) = v.filter(|x| x.is_object()) else { return fallback.clone(); };
    let mut ac = serde_json::Map::new();
    ac.insert("fx".into(), v.clone());
    AudioFxState::from_root(&serde_json::Value::Object(ac))
}

fn default_scene_name(index: usize, pt: bool) -> String {
    if pt {
        format!("Cena {}", index + 1)
    } else {
        format!("Scene {}", index + 1)
    }
}

fn scene_store_to_json(store: &SceneStore) -> serde_json::Value {
    let scenes: Vec<serde_json::Value> = store
        .scenes
        .iter()
        .map(|sc| {
            serde_json::json!({
                "id": sc.id,
                "name": sc.name,
                "nextId": sc.next_id,
                "audioFx": audio_fx_to_json(&sc.audio_fx),
                "objects": scene_objects_array(&sc.objects),
            })
        })
        .collect();
    serde_json::json!({
        "version": 2,
        "activeScene": store.active,
        "scenes": scenes,
    })
}

/// Lê o ficheiro de cenas. Aceita o formato v2 (várias cenas independentes)
/// e migra o formato v1 (uma única composição) para a Cena 1, deixando a
/// Cena 2 vazia. Garante ids de camada únicos entre todas as cenas.
fn scene_store_from_json(
    v: &serde_json::Value,
    fallback_fx: &AudioFxState,
    pt: bool,
) -> Option<SceneStore> {
    let mut scenes: Vec<SceneEntry> = Vec::new();
    if let Some(arr) = v.get("scenes").and_then(|x| x.as_array()) {
        for (i, sv) in arr.iter().enumerate() {
            if !sv.is_object() {
                continue;
            }
            let (objects, derived_next) = match sv.get("objects") {
                Some(_) => scene_objects_from_json(sv).unwrap_or_default(),
                None => (Vec::new(), 1),
            };
            let next_id = sv
                .get("nextId")
                .and_then(|x| x.as_u64())
                .unwrap_or(derived_next)
                .max(derived_next)
                .max(1);
            let id = sv.get("id").and_then(|x| x.as_u64()).unwrap_or(i as u64 + 1);
            let name = sv
                .get("name")
                .and_then(|x| x.as_str())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| default_scene_name(i, pt));
            let audio_fx = match sv.get("audioFx") {
                Some(fx) => audio_fx_from_json(Some(fx), fallback_fx),
                None => fallback_fx.clone(),
            };
            scenes.push(SceneEntry {
                id,
                name,
                objects,
                next_id,
                undo: Vec::new(),
                redo: Vec::new(),
                audio_fx,
            });
        }
    }
    if scenes.is_empty() {
        // Formato v1: raiz { version: 1, objects: [...] }.
        let (objects, next_id) = scene_objects_from_json(v)?;
        scenes.push(SceneEntry {
            id: 1,
            name: default_scene_name(0, pt),
            objects,
            next_id,
            undo: Vec::new(),
            redo: Vec::new(),
            audio_fx: fallback_fx.clone(),
        });
    }
    // Mantém sempre pelo menos duas cenas (Cena 1 e Cena 2), como a barra padrão.
    while scenes.len() < 2 {
        let idx = scenes.len();
        let id = scenes.iter().map(|s| s.id).max().unwrap_or(0) + 1;
        let fx = scenes
            .first()
            .map(|s| s.audio_fx.clone())
            .unwrap_or_else(|| fallback_fx.clone());
        scenes.push(SceneEntry::empty(id, default_scene_name(idx, pt), 1, fx));
    }

    // Ids de cena únicos.
    let mut used_scene_ids: HashSet<u64> = HashSet::new();
    let mut next_scene_id = scenes.iter().map(|s| s.id).max().unwrap_or(0) + 1;
    for sc in scenes.iter_mut() {
        if sc.id == 0 || !used_scene_ids.insert(sc.id) {
            sc.id = next_scene_id;
            used_scene_ids.insert(sc.id);
            next_scene_id += 1;
        }
    }

    // Ids de camada globalmente únicos (capturas/filtros indexados por id).
    let max_obj = scenes
        .iter()
        .flat_map(|s| s.objects.iter())
        .map(|o| o.id)
        .max()
        .unwrap_or(0);
    let mut used_obj_ids: HashSet<u64> = HashSet::new();
    let mut next_free = max_obj.saturating_add(1).max(1);
    for sc in scenes.iter_mut() {
        let mut max_in_scene = 0u64;
        for o in sc.objects.iter_mut() {
            let mut id = o.id;
            if id == 0 || !used_obj_ids.insert(id) {
                while used_obj_ids.contains(&next_free) {
                    next_free += 1;
                }
                id = next_free;
                next_free += 1;
                used_obj_ids.insert(id);
                o.id = id;
            }
            max_in_scene = max_in_scene.max(id);
        }
        sc.next_id = sc.next_id.max(max_in_scene.saturating_add(1)).max(1);
    }
    let next_object_id = next_free
        .max(scenes.iter().map(|s| s.next_id).max().unwrap_or(1))
        .max(1);

    let active = v
        .get("activeScene")
        .and_then(|x| x.as_u64())
        .unwrap_or(0) as usize;
    let active = active.min(scenes.len() - 1);
    Some(SceneStore {
        scenes,
        active,
        next_scene_id,
        next_object_id,
    })
}

fn default_scene_store(pt: bool, fx: &AudioFxState) -> SceneStore {
    SceneStore {
        scenes: vec![
            SceneEntry::empty(1, default_scene_name(0, pt), 1, fx.clone()),
            SceneEntry::empty(2, default_scene_name(1, pt), 1, fx.clone()),
        ],
        active: 0,
        next_scene_id: 3,
        next_object_id: 1,
    }
}

fn scene_objects_from_json(v: &serde_json::Value) -> Option<(Vec<SceneObject>, u64)> {
    let arr = v.get("objects")?.as_array()?;
    let mut objects = Vec::with_capacity(arr.len());
    let mut used: HashSet<u64> = HashSet::new();
    let mut next_id = 1u64;
    for item in arr {
        let mut id = item.get("id").and_then(|x| x.as_u64()).unwrap_or(0);
        if id == 0 || used.contains(&id) {
            id = next_id;
        }
        used.insert(id);
        if id >= next_id { next_id = id + 1; }
        let kind = kind_from_key(item.get("kind").and_then(|x| x.as_str()).unwrap_or("generic"))
            .unwrap_or(Kind::Generic);
        let name = item.get("name").and_then(|x| x.as_str()).unwrap_or("Camada").to_string();
        let source = item.get("source").and_then(|x| x.as_str()).map(|s| s.to_string());
        let x = finite_f64(item.get("x").and_then(|v| v.as_f64()).unwrap_or(0.1), 0.1).clamp(0.0, 1.0);
        let y = finite_f64(item.get("y").and_then(|v| v.as_f64()).unwrap_or(0.1), 0.1).clamp(0.0, 1.0);
        let w = finite_f64(item.get("w").and_then(|v| v.as_f64()).unwrap_or(0.2), 0.2).clamp(0.01, 1.0);
        let h = finite_f64(item.get("h").and_then(|v| v.as_f64()).unwrap_or(0.2), 0.2).clamp(0.01, 1.0);
        let visible = item.get("visible").and_then(|v| v.as_bool()).unwrap_or(true);
        let mask = item.get("mask").and_then(|v| v.as_str()).unwrap_or("none").to_string();
        let frame = item.get("frame").and_then(|v| v.as_str()).unwrap_or("none").to_string();
        let effects: Vec<String> = item
            .get("effects")
            .and_then(|v| v.as_array())
            .map(|a| a.iter().filter_map(|x| x.as_str().map(|s| s.to_string())).collect())
            .unwrap_or_default();
        let fx = fx_state_from_json(item.get("fx"));
        let capture_device = item
            .get("captureDevice")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let capture_name = item
            .get("captureName")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        objects.push(SceneObject {
            id,
            kind,
            name,
            source,
            x,
            y,
            w,
            h,
            visible,
            mask,
            frame,
            effects,
            fx,
            capture_device,
            capture_name,
        });
    }
    Some((objects, next_id))
}

fn write_scene_file(txt: &str) -> Result<(), String> {
    let path = scene_path();
    let dir = path.parent().ok_or_else(|| "caminho de cena inválido".to_string())?;
    fs::DirBuilder::new().recursive(true).mode(0o700).create(dir).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    let tmp = path.with_extension("json.tmp");
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
        file.write_all(txt.as_bytes()).map_err(|e| e.to_string())?;
        let _ = file.sync_all();
    }
    fs::rename(&tmp, &path).map_err(|e| e.to_string())?;
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(())
}

fn load_saved_scenes(ui: &Ui) -> bool {
    let path = scene_path();
    let Ok(txt) = fs::read_to_string(&path) else { return false; };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&txt) else {
        eprintln!("[scene] ficheiro de cena inválido em {}", path.display());
        return false;
    };
    let (pt, fallback_fx) = {
        let s = ui.settings.borrow();
        (s.language_pt, s.audio.fx.clone())
    };
    let Some(store) = scene_store_from_json(&v, &fallback_fx, pt) else {
        eprintln!("[scene] estrutura de cena inválida em {}", path.display());
        return false;
    };
    *ui.scenes.borrow_mut() = store;
    ui.apply_store_active_scene();
    true
}

/// Autosave de todas as cenas (cada uma com a sua composição e efeitos de
/// áudio). Só grava quando o JSON mudou (ou quando forçado no fecho),
/// mantendo o ficheiro atómico e com permissões 0600.
fn save_scene_now(ui: &Ui, force: bool) {
    // Garante que a cena ativa (em `Ui::state`/engine de áudio) está refletida
    // no store antes de serializar.
    ui.sync_active_scene(false);
    let value = {
        let store = ui.scenes.borrow();
        scene_store_to_json(&store)
    };
    let Ok(compact) = serde_json::to_string(&value) else { return; };
    if !force && *ui.scene_saved.borrow() == compact {
        return;
    }
    let txt = match serde_json::to_string_pretty(&value) {
        Ok(t) => t,
        Err(e) => {
            eprintln!("[scene] falha ao serializar cena: {}", e);
            return;
        }
    };
    match write_scene_file(&txt) {
        Ok(()) => *ui.scene_saved.borrow_mut() = compact,
        Err(e) => eprintln!("[scene] falha ao salvar cena: {}", e),
    }
}

// ---------------------------------------------------------------------------
// Aviso antes de fechar (câmeras virtuais/Camcore)
// ---------------------------------------------------------------------------

/// True se alguma camada de câmera (de qualquer cena) está a capturar ao vivo.
fn camera_capture_active(ui: &Ui) -> bool {
    let ids: Vec<u64> = ui.capture_bindings.borrow().keys().copied().collect();
    ids.into_iter().any(|id| {
        ui.object_any_scene(id).map(|o| o.kind == Kind::Camera).unwrap_or(false)
    })
}

/// True se algum processo de câmera virtual (ex.: camcore-client) está ativo.
fn virtual_camera_process_running() -> bool {
    let Ok(rd) = std::fs::read_dir("/proc") else { return false; };
    let own = std::process::id();
    for entry in rd.flatten() {
        let name = entry.file_name();
        let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else { continue; };
        if pid == own {
            continue;
        }
        let Ok(cmd) = std::fs::read(entry.path().join("cmdline")) else { continue; };
        if cmd.is_empty() {
            continue;
        }
        let low = String::from_utf8_lossy(&cmd).to_lowercase();
        if low.contains("camcore") {
            return true;
        }
    }
    false
}

fn should_warn_before_close(ui: &Ui) -> bool {
    camera_capture_active(ui) || virtual_camera_process_running()
}

fn show_close_warning(
    ui: &Ui,
    on_confirm: Rc<dyn Fn()>,
    on_dismiss: Rc<dyn Fn()>,
) {
    let pt = ui.settings.borrow().language_pt;
    let title = if pt { "Fechar Livecore Studio?" } else { "Close Livecore Studio?" };
    let body = if pt {
        "Detectamos uma câmera virtual em uso (por exemplo, o Camcore Client).\n\nFeche primeiro o aplicativo da câmera virtual para evitar que ela congele ao encerrar o Livecore Studio.\n\nDeseja fechar o Livecore Studio mesmo assim?"
    } else {
        "A virtual camera is in use (for example, Camcore Client).\n\nClose the virtual camera application first to avoid it freezing when Livecore Studio exits.\n\nClose Livecore Studio anyway?"
    };
    let win = gtk::Window::builder()
        .title(title)
        .modal(true)
        .default_width(460)
        .build();
    let root = boxed(V, 10, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);
    root.append(&label(title, "title"));
    let msg = label(body, "");
    msg.set_wrap(true);
    msg.set_xalign(0.0);
    msg.set_max_width_chars(64);
    root.append(&msg);
    let row = boxed(H, 8, "");
    row.set_halign(gtk::Align::End);
    let cancel = button(if pt { "Cancelar" } else { "Cancel" }, "");
    let confirm = button(if pt { "Fechar mesmo assim" } else { "Close anyway" }, "accent");
    row.append(&cancel);
    row.append(&confirm);
    root.append(&row);
    win.set_child(Some(&root));
    win.set_default_widget(Some(&cancel));

    let confirmed = Rc::new(Cell::new(false));
    {
        let w = win.clone();
        let flag = confirmed.clone();
        let cb = on_confirm.clone();
        confirm.connect_clicked(move |_| {
            flag.set(true);
            cb();
            w.close();
        });
    }
    {
        let w = win.clone();
        cancel.connect_clicked(move |_| {
            w.close();
        });
    }
    {
        let flag = confirmed.clone();
        let dismiss = on_dismiss.clone();
        win.connect_close_request(move |_| {
            if !flag.get() {
                dismiss();
            }
            glib::Propagation::Proceed
        });
    }
    keep_window(ui, win.clone());
    esc_closes(&win);
    win.present();
}

fn kind_label(kind: Kind) -> &'static str {
    match kind {
        Kind::Camera => "Câmera",
        Kind::Text => "Texto",
        Kind::Image => "Imagem",
        Kind::Video => "Vídeo",
        Kind::Audio => "Áudio",
        Kind::Window => "Janela",
        Kind::Slides => "Slides",
        Kind::Generic => "Genérico",
    }
}

fn active_layer(ui: &Ui) -> Option<SceneObject> {
    let st = ui.state.borrow();
    st.objects.iter().rev().find(|o| st.selected.contains(&o.id)).cloned()
        .or_else(|| st.objects.last().cloned())
}

fn source_action(ui: &Ui, obj: &SceneObject) -> Rc<dyn Fn()> {
    let ui2 = ui.clone();
    let id = obj.id;
    let kind = obj.kind;
    let name = obj.name.clone();
    match kind {
        Kind::Text => Rc::new(move || ui2.start_canvas_edit(id)),
        Kind::Camera => {
            let id = obj.id;
            Rc::new(move || choose_camera_source(&ui2, Some(id)))
        }
        Kind::Window => {
            let id = obj.id;
            Rc::new(move || capture::choose_window_source(&ui2, Some(id)))
        }
        Kind::Audio | Kind::Image | Kind::Video | Kind::Slides => Rc::new(move || {
            let title = format!("Selecionar arquivo — {}", name);
            open_file_dialog(&ui2, kind, &title);
        }),
        Kind::Generic => {
            Rc::new(move || info_dialog(&ui2, "Alterar Fonte", "Este tipo de camada não possui seletor de fonte."))
        }
    }
}

fn align_selected(ui: &Ui, mode: &str) {
    let ids: Vec<u64> = {
        let st = ui.state.borrow();
        st.objects.iter().filter(|o| st.selected.contains(&o.id)).map(|o| o.id).collect()
    };
    if ids.len() < 2 { return; }
    ui.push_undo();
    let mut st = ui.state.borrow_mut();
    let min_x = st.objects.iter().filter(|o| ids.contains(&o.id)).map(|o| o.x).fold(f64::INFINITY, f64::min);
    let max_x = st.objects.iter().filter(|o| ids.contains(&o.id)).map(|o| o.x + o.w).fold(f64::NEG_INFINITY, f64::max);
    let min_y = st.objects.iter().filter(|o| ids.contains(&o.id)).map(|o| o.y).fold(f64::INFINITY, f64::min);
    let max_y = st.objects.iter().filter(|o| ids.contains(&o.id)).map(|o| o.y + o.h).fold(f64::NEG_INFINITY, f64::max);
    let cx = (min_x + max_x) / 2.0;
    let cy = (min_y + max_y) / 2.0;
    for o in st.objects.iter_mut().filter(|o| ids.contains(&o.id)) {
        match mode {
            "left" => o.x = min_x,
            "centerX" => o.x = cx - o.w / 2.0,
            "right" => o.x = max_x - o.w,
            "top" => o.y = min_y,
            "centerY" => o.y = cy - o.h / 2.0,
            "bottom" => o.y = max_y - o.h,
            _ => {}
        }
    }
    drop(st);
    ui.refresh();
}

/// Retângulo (x, y, w, h normalizados) onde a camada fica ao ser posicionada
/// em (xk, yk): 0 = início, 1 = centro, 2 = fim; margem de 2% nas bordas.
fn layer_position_rect(obj: &SceneObject, xk: u8, yk: u8) -> (f64, f64, f64, f64) {
    let m = 0.02;
    let x = match xk { 0 => m, 1 => ((1.0 - obj.w) / 2.0).max(0.0), _ => (1.0 - obj.w - m).max(0.0) };
    let y = match yk { 0 => m, 1 => ((1.0 - obj.h) / 2.0).max(0.0), _ => (1.0 - obj.h - m).max(0.0) };
    (x, y, obj.w, obj.h)
}

/// Efeitos de vídeo (filtros) só aparecem no menu de contexto de camadas de
/// imagem ou vídeo, mantendo o menu curto para texto, câmera, áudio, etc.
fn shows_video_effects(kind: Kind) -> bool {
    matches!(kind, Kind::Image | Kind::Video)
}

fn set_layer_position(ui: &Ui, id: u64, xk: u8, yk: u8) {
    if ui.object(id).is_none() { return; }
    ui.push_undo();
    {
        let mut st = ui.state.borrow_mut();
        if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
            let (x, y, _, _) = layer_position_rect(o, xk, yk);
            o.x = x;
            o.y = y;
        }
    }
    ui.state.borrow_mut().preview_rect = None;
    ui.refresh();
}

/// Mostra no palco a prévia do destino de posicionamento da camada `id`.
fn set_layer_position_preview(ui: &Ui, id: u64, xk: u8, yk: u8) {
    let Some(obj) = ui.object(id) else { return; };
    let rect = layer_position_rect(&obj, xk, yk);
    let mut st = ui.state.borrow_mut();
    if st.preview_rect != Some(rect) {
        st.preview_rect = Some(rect);
        drop(st);
        ui.area.queue_draw();
    }
}

fn clear_layer_position_preview(ui: &Ui) {
    let mut st = ui.state.borrow_mut();
    if st.preview_rect.take().is_some() {
        drop(st);
        ui.area.queue_draw();
    }
}

fn cycle_layer_field(ui: &Ui, id: u64, field: &str) {
    const MASKS: [&str; 4] = ["none", "circle", "triangle", "star"];
    const FRAMES: [&str; 5] = ["none", "outline", "gradient", "glow", "shadow"];
    if ui.object(id).is_none() { return; }
    ui.push_undo();
    {
        let mut st = ui.state.borrow_mut();
        if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
            let order: &[&str] = if field == "mask" { &MASKS } else { &FRAMES };
            let cur = if field == "mask" { o.mask.as_str() } else { o.frame.as_str() };
            let idx = order.iter().position(|v| *v == cur).unwrap_or(0);
            let next = order[(idx + 1) % order.len()].to_string();
            if field == "mask" { o.mask = next; } else { o.frame = next; }
        }
    }
    ui.refresh();
}

fn layer_color_action(ui: &Ui) -> Rc<dyn Fn()> {
    let ui2 = ui.clone();
    Rc::new(move || {
        let labels = ["#e05a47 — Coral", "#2563eb — Azul", "#10b981 — Verde", "#8b5cf6 — Violeta", "#f59e0b — Âmbar", "#f472b6 — Rosa", "#38bdf8 — Ciano"];
        let choices: Vec<(String, Rc<dyn Fn()>)> = labels.iter().map(|c| {
            let ui3 = ui2.clone();
            let c = c.to_string();
            (c.clone(), Rc::new(move || info_dialog(&ui3, "Cor da Camada", &format!("Cor selecionada: {}", c))) as Rc<dyn Fn()>)
        }).collect();
        choice_dialog(&ui2, "Cor da Camada", "Paleta & Auto-Degradê", choices);
    })
}

/// Abre/foca a janela única de FX na aba do filtro e garante que o filtro
/// fica ativo (✓) na camada indicada.
fn open_layer_effect(ui: &Ui, id: u64, fid: &str) {
    if ui.object(id).is_none() { return; }
    ui.select_only(id);
    let active = ui.object(id).map(|o| o.effects.iter().any(|f| f == fid)).unwrap_or(false);
    if !active {
        ui.set_layer_filter(id, fid, true);
    }
    ui.open_fx_window_for(fid, Some(id));
}

/// Abre a janela única de FX na primeira aba de filtro ativo da camada
/// (ou em LUT, se ainda não houver filtros aplicados).
fn open_layer_fx_panel(ui: &Ui, id: Option<u64>) {
    let target = id.or_else(|| active_layer(ui).map(|o| o.id));
    let Some(id) = target else {
        info_dialog(ui, "Filtros", "Selecione ou adicione uma camada para aplicar filtros.");
        return;
    };
    let fid = ui.object(id)
        .and_then(|o| o.effects.first().cloned())
        .unwrap_or_else(|| "LUT".to_string());
    ui.select_only(id);
    ui.open_fx_window_for(&fid, Some(id));
}

fn filters_menu_items(ui: &Ui) -> Vec<TopItem> {
    let target = active_layer(ui);
    let mut items = Vec::new();
    match &target {
        Some(t) => {
            let label = format!("Painel Avançado de Filtros ({})...", t.name);
            let ui2 = ui.clone();
            let id = t.id;
            items.push(top_action(label, move || open_layer_fx_panel(&ui2, Some(id))));
        }
        None => {
            items.push(top_action("Painel Avançado de Filtros...", {
                let ui2 = ui.clone();
                move || info_dialog(&ui2, "Filtros", "Selecione ou adicione uma camada para aplicar filtros.")
            }));
        }
    }
    items.push(TopItem::Sep);
    for (fid, _desc) in VIDEO_FILTERS_DEF {
        let checked = target.as_ref().map(|t| t.effects.iter().any(|f| f == fid)).unwrap_or(false);
        let ui2 = ui.clone();
        let id = target.as_ref().map(|t| t.id);
        let ui3 = ui.clone();
        let fid2 = fid;
        items.push(top_action_c(fid, checked, move || {
            if let Some(id) = id {
                open_layer_effect(&ui2, id, fid2);
            } else {
                info_dialog(&ui3, "Filtros", "Selecione ou adicione uma camada para aplicar filtros.");
            }
        }));
    }
    items
}

fn layers_menu_items(ui: &Ui) -> Vec<TopItem> {
    let mut items = Vec::new();
    let (objects, selected, target) = {
        let st = ui.state.borrow();
        let objects: Vec<SceneObject> = st.objects.iter().rev().cloned().collect();
        let selected: HashSet<u64> = st.selected.clone();
        let target = st.objects.iter().rev().find(|o| st.selected.contains(&o.id)).cloned()
            .or_else(|| st.objects.last().cloned());
        (objects, selected, target)
    };
    if objects.is_empty() {
        items.push(top_action("Nenhuma camada na cena ativa", || {}));
        return items;
    }
    let active_id = target.as_ref().map(|t| t.id);
    for obj in &objects {
        let marker = if Some(obj.id) == active_id { "▸ " } else { "" };
        let vis = if obj.visible { "● " } else { "○ " };
        let ui2 = ui.clone();
        let id = obj.id;
        items.push(top_action(format!("{}{}{}", marker, vis, obj.name), move || {
            ui2.select_only(id);
        }));
    }
    items.push(TopItem::Sep);
    let Some(t) = target else { return items; };
    let id = t.id;

    // Importar / Alterar Fonte
    items.push(TopItem::Action {
        label: format!("Importar / Alterar Fonte ({})", kind_label(t.kind)),
        shortcut: None,
        checked: false,
        action: source_action(ui, &t),
    });
    items.push(TopItem::Sep);

    // Alinhamentos múltiplos
    if selected.len() >= 2 {
        let n = selected.len();
        for (label, mode, key) in [
            (format!("Alinhar Múltiplos ({}): Esquerda", n), "left", "left"),
            (format!("Alinhar Múltiplos ({}): Centro Horizontal", n), "centerX", "centerX"),
            (format!("Alinhar Múltiplos ({}): Direita", n), "right", "right"),
            (format!("Alinhar Múltiplos ({}): Superior", n), "top", "top"),
            (format!("Alinhar Múltiplos ({}): Inferior", n), "bottom", "bottom"),
        ] {
            let ui2 = ui.clone();
            items.push(top_action(label, move || align_selected(&ui2, mode)));
            let _ = key;
        }
        items.push(TopItem::Sep);
    }

    if t.kind == Kind::Text {
        let ui2 = ui.clone();
        items.push(top_action_s("Editar texto", "F2 / Duplo clique", move || ui2.start_canvas_edit(id)));
        items.push(TopItem::Sep);
    }

    {
        let ui2 = ui.clone();
        items.push(top_action_s("Renomear Camada", "F2", move || {
            if let Some(f) = ui2.card_starts.borrow().get(&id).cloned() { f(); }
        }));
    }
    {
        let ui2 = ui.clone();
        let name = t.name.clone();
        items.push(top_action("Duplicar", move || {
            ui2.duplicate_object(id);
            let _ = &name;
        }));
    }
    {
        let ui2 = ui.clone();
        let visible = t.visible;
        items.push(top_action(if visible { "Ocultar" } else { "Mostrar" }, move || {
            ui2.push_undo();
            {
                let mut st = ui2.state.borrow_mut();
                if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                    o.visible = !o.visible;
                }
            }
            ui2.refresh();
        }));
    }
    {
        let ui2 = ui.clone();
        items.push(top_action("Ajustar à janela (Tela Cheia)", move || {
            ui2.push_undo();
            {
                let mut st = ui2.state.borrow_mut();
                if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                    o.x = 0.0; o.y = 0.0; o.w = 1.0; o.h = 1.0;
                }
            }
            ui2.refresh();
        }));
    }
    {
        let ui2 = ui.clone();
        let kind = t.kind;
        items.push(top_action("Restaurar Padrão (Desfazer Corte)", move || {
            ui2.push_undo();
            let rect = ui2.default_rect(kind);
            {
                let mut st = ui2.state.borrow_mut();
                if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                    o.x = rect.0; o.y = rect.1; o.w = rect.2; o.h = rect.3;
                }
            }
            ui2.refresh();
        }));
    }
    {
        let ui2 = ui.clone();
        items.push(top_action("Excluir", move || ui2.delete_object(id)));
    }
    items.push(TopItem::Sep);

    for (label, xk, yk) in LAYER_POSITIONS {
        let ui2 = ui.clone();
        items.push(top_action(format!("Posicionar: {}", label), move || set_layer_position(&ui2, id, xk, yk)));
    }
    items.push(TopItem::Sep);

    {
        let ui2 = ui.clone();
        items.push(top_action_s("Mover para o Topo", "Shift + [", move || ui2.bring_to_front(id)));
    }
    {
        let ui2 = ui.clone();
        items.push(top_action_s("Mover para o Final (Base)", "Shift + ]", move || ui2.send_to_back(id)));
    }
    items.push(TopItem::Sep);

    {
        let ui2 = ui.clone();
        let cur = t.mask.clone();
        items.push(top_action(
            format!("Recorte: Redondo / Triangular / Estrela / Nenhum — atual: {}", cur),
            move || cycle_layer_field(&ui2, id, "mask"),
        ));
    }
    {
        let ui2 = ui.clone();
        let cur = t.frame.clone();
        items.push(top_action(
            format!("Moldura: Contorno / Degradê / Brilho / Sombra — atual: {}", cur),
            move || cycle_layer_field(&ui2, id, "frame"),
        ));
    }
    {
        let ui2 = ui.clone();
        items.push(top_action(
            "Configurar Filtros (LUT, Chroma Key, Color Key, SDR→HDR, Correção de Cor, Nitidez, Remoção de Ruído)...",
            move || open_layer_fx_panel(&ui2, Some(id)),
        ));
    }
    for (fid, _desc) in VIDEO_FILTERS_DEF {
        let checked = t.effects.iter().any(|f| f == fid);
        let ui2 = ui.clone();
        items.push(top_action_c(
            format!("Filtro: {}", fid), checked,
            move || open_layer_effect(&ui2, id, fid),
        ));
    }
    items.push(TopItem::Sep);
    {
        let color = layer_color_action(ui);
        items.push(top_action("Cor da Camada (Paleta & Auto-Degradê)", move || color()));
    }
    items
}

fn top_menu_items(
    name: &str, ui: &Ui, tools_w: &gtk::Box, mixer: &gtk::Box, layers_w: &gtk::Box, flags: &MenuFlags,
) -> Vec<TopItem> {
    match name {
        "Arquivo" => vec![
            top_action_s("Gravações", "ALT + G", {
                let ui2 = ui.clone();
                move || open_recordings_folder(&ui2)
            }),
            top_action_s("Converter Gravação (.mp4)", "ALT + C", {
                let ui2 = ui.clone();
                move || info_dialog(&ui2, "Converter Gravação", "Última gravação convertida para .mp4 com FFmpeg!")
            }),
            TopItem::Sep,
            top_action_s("Fechar", "ALT + F4", {
                let ui2 = ui.clone();
                move || {
                    if let Some(w) = ui2.area.root().and_downcast::<gtk::Window>() {
                        w.close();
                    }
                }
            }),
        ],
        "Editar" => vec![
            top_action_s("Desfazer", "CTRL + Z", {
                let ui2 = ui.clone();
                move || info_dialog(&ui2, "Desfazer", "Nada para desfazer.")
            }),
            top_action_s("Refazer", "CTRL + Shift + Z", {
                let ui2 = ui.clone();
                move || info_dialog(&ui2, "Refazer", "Nada para refazer.")
            }),
        ],
        "Painel" => {
            let tools_vis = tools_w.is_visible();
            let mixer_vis = mixer.is_visible();
            let layers_vis = layers_w.is_visible();
            vec![
                TopItem::Action {
                    label: "Painel de Ferramentas".into(), shortcut: Some("ALT + F"), checked: tools_vis,
                    action: { let w = tools_w.clone(); Rc::new(move || { let v = !w.is_visible(); w.set_visible(v); }) },
                },
                TopItem::Action {
                    label: "Mixer de Áudio".into(), shortcut: Some("ALT + M"), checked: mixer_vis,
                    action: { let w = mixer.clone(); Rc::new(move || { let v = !w.is_visible(); w.set_visible(v); }) },
                },
                TopItem::Action {
                    label: "Painel de Camadas".into(), shortcut: Some("ALT + Y"), checked: layers_vis,
                    action: { let w = layers_w.clone(); Rc::new(move || { let v = !w.is_visible(); w.set_visible(v); }) },
                },
            ]
        }
        "Cenas" => {
            let (canvas, active, scenes): (String, usize, Vec<String>) = {
                let s = ui.settings.borrow();
                let st = ui.scenes.borrow();
                (
                    s.live.canvas.clone(),
                    st.active,
                    st.scenes.iter().map(|sc| sc.name.clone()).collect(),
                )
            };
            let mut items: Vec<TopItem> = Vec::with_capacity(scenes.len());
            for (i, name) in scenes.into_iter().enumerate() {
                let label = format!("{} {} ({})", if i == active { "●" } else { "○" }, name, canvas);
                let ui2 = ui.clone();
                items.push(top_action(label, move || { ui2.switch_scene(i); }));
            }
            items
        }
        "Camadas" => layers_menu_items(ui),
        "Live" => {
            let (platform, server_url, resolved, protocol, bitrate, has_key) = {
                let s = ui.settings.borrow();
                (
                    s.live.platform.clone(),
                    s.live.server_url.trim().to_string(),
                    live_effective_server(&s.live),
                    s.live.protocol.clone(),
                    s.live.bitrate_kbps,
                    !s.live.stream_key.trim().is_empty(),
                )
            };
            let shown = if resolved.is_empty() {
                "(não configurado)".to_string()
            } else {
                resolved.clone()
            };
            let label = format!("Servidor: {} — {}", platform_label(&platform), shown);
            let ui_srv = ui.clone();
            vec![
                top_action_s(label, "ALT + S", move || {
                    let body = if protocol == "whip" {
                        format!(
                            "Plataforma: {}\nProtocolo: {}\nURL do Servidor: {}\nChave de transmissão: {}\nBitrate: {} kbps",
                            platform_label(&platform),
                            protocol.to_uppercase(),
                            if server_url.is_empty() { "(padrão da plataforma)" } else { &server_url },
                            if has_key { "configurada (oculta)" } else { "não configurada" },
                            bitrate
                        )
                    } else {
                        format!(
                            "Plataforma: {}\nProtocolo: {}\nURL do Servidor: {}\nDestino: {}\nChave de transmissão: {}\nBitrate: {} kbps",
                            platform_label(&platform),
                            protocol.to_uppercase(),
                            if server_url.is_empty() { "(padrão da plataforma)" } else { &server_url },
                            if resolved.is_empty() { "(não configurado)" } else { &resolved },
                            if has_key { "configurada (oculta)" } else { "não configurada" },
                            bitrate
                        )
                    };
                    info_dialog(&ui_srv, "Servidor", &body)
                }),
                top_action("Ir para servidor", {
                    let ui2 = ui.clone();
                    move || open_live_server(&ui2)
                }),
                top_action_s("Servidor Autodetectar (Latência)", "ALT + A", {
                    let ui2 = ui.clone();
                    move || info_dialog(&ui2, "Servidor Autodetectar", "Varredura de servidores concluída:\n\n• São Paulo (GRU-01) — 11 ms [Conectado]\n• Rio de Janeiro (GIG-02) — 19 ms\n• Miami (MIA-01) — 112 ms")
                }),
                top_action_s("Chave de Transmissão", "ALT + T", {
                    let ui2 = ui.clone();
                    move || open_stream_key_window(&ui2)
                }),
                top_action("Configurações...", {
                    let ui2 = ui.clone();
                    move || open_live_settings_window(&ui2)
                }),
                TopItem::Sep,
                top_action_s("Espiar Live (Prévia do Espectador)", "CTRL + E", {
                    let ui2 = ui.clone();
                    move || info_dialog(&ui2, "Espiar Live", "Prévia do espectador será exibida durante a transmissão.")
                }),
            ]
        }
        "Gravação" => {
            let rec = ui.media.record.get();
            let paused = rec == RecordState::Paused;
            vec![
                top_action("Iniciar", {
                    let ui2 = ui.clone();
                    move || start_recording(&ui2)
                }),
                top_action(if paused { "Retomar" } else { "Pausar" }, {
                    let ui_p = ui.clone();
                    move || toggle_record_pause(&ui_p)
                }),
                top_action("Parar", {
                    let ui2 = ui.clone();
                    move || stop_recording(&ui2)
                }),
                TopItem::Sep,
                top_action("Configurar Captura...", {
                    let ui2 = ui.clone();
                    move || capture::open_capture_config_window(&ui2)
                }),
                top_action("Configurar Gravação...", {
                    let ui2 = ui.clone();
                    move || open_record_settings_window(&ui2)
                }),
                top_action("Abrir local de gravação", {
                    let ui2 = ui.clone();
                    move || open_recordings_folder(&ui2)
                }),
            ]
        }
        "Filtros" => filters_menu_items(ui),
        "Áudio" => vec![
            top_action("Dispositivos", {
                let ui2 = ui.clone();
                move || audio_ui::open_audio_config_window(&ui2, 0)
            }),
            top_action("Midi", {
                let ui2 = ui.clone();
                move || audio_ui::open_audio_config_window(&ui2, 1)
            }),
            top_action("Drivers", {
                let ui2 = ui.clone();
                move || audio_ui::open_audio_config_window(&ui2, 2)
            }),
            TopItem::Sep,
            top_action("Efeitos (DSP)...", {
                let ui2 = ui.clone();
                move || audio_ui::open_audio_config_window(&ui2, 3)
            }),
        ],
        "Plugins" => {
            let mut items = vec![
                top_action_s("Importar Plugins (.vst / .vst3)", "ALT + P", {
                    let ui2 = ui.clone();
                    move || info_dialog(&ui2, "Importar Plugins", "Scanner VST/VST3: 9 plugins nativos ativos e prontos.")
                }),
                TopItem::Sep,
            ];
            for (pname, cat) in BUILTIN_PLUGINS {
                let ui2 = ui.clone();
                let label = format!("[{}] {}", cat, pname);
                items.push(top_action(label, move || info_dialog(&ui2, "Plugin", &format!("Plugin \"{}\" adicionado ao Mic/Aux.", pname))));
            }
            items
        }
        "Templates" => {
            let show_tpl = ui.settings.borrow().welcome_tpl;
            let ui_t = ui.clone();
            let ui_t2 = ui.clone();
            vec![
                top_action_s("Salvar Cena", "ALT + N", {
                    let ui2 = ui.clone();
                    move || info_dialog(&ui2, "Templates", "Cena atual salva na biblioteca local.")
                }),
                top_action_s("Exportar Cena (.json)", "ALT + X", {
                    let ui2 = ui.clone();
                    move || info_dialog(&ui2, "Templates", "Cena exportada em formato JSON.")
                }),
                top_action_s("Importar Cena", "ALT + R", {
                    let ui2 = ui.clone();
                    move || info_dialog(&ui2, "Templates", "Selecione um arquivo .json de cena para importar.")
                }),
                top_action("Modelos Iniciais (Horizontal / Vertical)", {
                    let ui2 = ui.clone();
                    move || open_new_session_window(&ui2, true)
                }),
                top_action_c("Exibir Templates na Inicialização", show_tpl, move || {
                    let now = !ui_t2.settings.borrow().welcome_tpl;
                    ui_t2.settings.borrow_mut().welcome_tpl = now;
                    let _ = persist_current_settings(&ui_t2);
                    info_dialog(&ui_t2, "Templates", if now { "Templates reativados na inicialização." } else { "Templates ocultados na inicialização." });
                }),
                TopItem::Sep,
                top_action_s("Resetar Padrão do Sistema", "ALT + E", move || {
                    reset_layout_defaults(&ui_t, true);
                    info_dialog(&ui_t, "Templates", tr_text(&ui_t, "Layout padrão do sistema restaurado.", "System default layout restored."));
                }),
            ]
        }
        "Contas" => {
            let connected_label = match flags.connected.borrow().clone() {
                Some(n) => format!("Conectado: {}", n),
                None => "Conectar / Vincular Conta".to_string(),
            };
            let connected = flags.connected.clone();
            let ui2 = ui.clone();
            vec![
                top_action(connected_label, move || {
                    let platforms = [
                        ("YouTube / Google", "YouTube (@solmus)"),
                        ("TikTok Live", "TikTok (@solmus)"),
                        ("Meta / Instagram / FB", "Meta Live"),
                        ("Discord", "Discord Stream"),
                    ];
                    let choices: Vec<(String, Rc<dyn Fn()>)> = platforms.iter().map(|(label, account)| {
                        let ui3 = ui2.clone();
                        let conn = connected.clone();
                        let account = account.to_string();
                        (label.to_string(), Rc::new(move || {
                            *conn.borrow_mut() = Some(account.clone());
                            info_dialog(&ui3, "Contas", &format!("Conta vinculada: {}", account));
                        }) as Rc<dyn Fn()>)
                    }).collect();
                    choice_dialog(&ui2, "Vincular Conta de Streaming", "Escolha a plataforma para vincular sua conta e liberar o Chat Flutuante:", choices);
                }),
                top_action("Ir para Painel de Transmissão", {
                    let ui2 = ui.clone();
                    move || info_dialog(&ui2, "Contas", "Abrindo painel da conta vinculada...")
                }),
            ]
        }
        "Configurações" => {
            let s = ui.settings.borrow().clone();
            let lang_pt = s.language_pt;
            let icon_outline = s.icon_outline;
            let lang_label = format!("{}: {}", tr_text(ui, "Idioma", "Language"), if lang_pt { "PT-BR" } else { "EN-US" });
            let icon_state = if icon_outline {
                tr_text(ui, "Vetor Vazado", "Outline Vector")
            } else {
                tr_text(ui, "Vetor Preenchido", "Filled Vector")
            };
            let scale_label = tr_text(ui, "Escala da Interface e Textos", "Interface & Text Scale");
            let accent_label = tr_text(ui, "Cor dos Botões (RGB / Pastéis)", "Button Accent Color (RGB / Pastels)");
            let font_label = tr_text(ui, "Fontes do Sistema", "System Fonts");
            let icon_label = format!("{}: {}", tr_text(ui, "Estilo de Ícones", "Icon Style"), icon_state);
            let reset_label = tr_text(ui, "Resetar Layout Padrão do Sistema", "Reset System Default Layout");
            vec![
                top_action_s(lang_label, "ALT + H", {
                    let ui2 = ui.clone();
                    move || open_settings_window(&ui2, SettingsFocus::Language)
                }),
                top_action_s(scale_label, "ALT + J", {
                    let ui2 = ui.clone();
                    move || open_settings_window(&ui2, SettingsFocus::Scale)
                }),
                top_action_s(accent_label, "ALT + K", {
                    let ui2 = ui.clone();
                    move || open_settings_window(&ui2, SettingsFocus::Accent)
                }),
                top_action_s(font_label, "ALT + L", {
                    let ui2 = ui.clone();
                    move || open_settings_window(&ui2, SettingsFocus::Font)
                }),
                top_action_s(icon_label, "ALT + U", {
                    let ui2 = ui.clone();
                    move || open_settings_window(&ui2, SettingsFocus::Icon)
                }),
                top_action_s(reset_label, "ALT + E", {
                    let ui2 = ui.clone();
                    move || {
                        reset_layout_defaults(&ui2, true);
                        info_dialog(&ui2, tr_text(&ui2, "Configurações", "Settings"), tr_text(&ui2, "Layout padrão do sistema restaurado.", "System default layout restored."));
                    }
                }),
            ]
        }
        "Ajuda" => help_menu_items(ui),
        _ => vec![],
    }
}

fn build_menu_content(pop: &gtk::Popover, items: Vec<TopItem>) {
    let bx = boxed(V, 2, "lcm-menu");
    for item in items {
        match item {
            TopItem::Sep => {
                let sep = gtk::Separator::new(gtk::Orientation::Horizontal);
                sep.set_margin_top(3);
                sep.set_margin_bottom(3);
                bx.append(&sep);
            }
            TopItem::Action { label: text, shortcut, checked, action } => {
                let b = gtk::Button::new();
                b.add_css_class("flat");
                b.add_css_class("lcm-item");
                b.set_halign(gtk::Align::Fill);
                b.set_tooltip_text(Some(&text));
                let row = boxed(H, 8, "");
                row.append(&label(if checked { "✓" } else { "" }, "lcm-check"));
                let lbl = label(&text, "lcm-label");
                lbl.set_hexpand(true);
                lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
                lbl.set_max_width_chars(52);
                row.append(&lbl);
                if let Some(k) = shortcut {
                    row.append(&label(k, "lcm-key"));
                }
                b.set_child(Some(&row));
                let p = pop.clone();
                b.connect_clicked(move |_| {
                    p.popdown();
                    action();
                });
                bx.append(&b);
            }
        }
    }
    let scroll = gtk::ScrolledWindow::builder()
        .child(&bx)
        .propagate_natural_height(true)
        .propagate_natural_width(true)
        .max_content_height(480)
        .max_content_width(600)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    pop.set_child(Some(&scroll));
}

#[derive(Clone)]
struct TopControls {
    view: gtk::DropDown,
    scale: gtk::DropDown,
    mode: gtk::DropDown,
}

fn top_bar(
    ui: &Ui, mixer: &gtk::Box,
    tools_w: &gtk::Box, layers_w: &gtk::Box, flags: &MenuFlags,
) -> (gtk::Box, TopControls) {
    let bar = boxed(H, 6, "bar");
    // Somente o ícone da pasta assets (sem o nome Livecore Studio no menu)
    let logo_bytes = glib::Bytes::from_static(include_bytes!("../assets/logo.png"));
    let logo_img = match gdk::Texture::from_bytes(&logo_bytes) {
        Ok(tex) => gtk::Image::from_paintable(Some(&tex)),
        Err(_) => gtk::Image::from_icon_name("media-record-symbolic"),
    };
    logo_img.set_pixel_size(26);
    let logo_btn = gtk::Button::builder().child(&logo_img).tooltip_text("Livecore Studio").build();
    logo_btn.add_css_class("flat");
    bar.append(&logo_btn);

    let menus = boxed(H, 0, "");
    for name in TOP_MENU_NAMES {
        let pop = gtk::Popover::new();
        pop.set_has_arrow(false);
        pop.add_css_class("lcm-pop");
        let (pt_name, en_name) = menu_name_pair(name);
        let menu = gtk::Button::with_label(tr_text(ui, pt_name, en_name));
        menu.add_css_class("flat");
        menu.add_css_class("top-menu-btn");
        ui.i18n.borrow_mut().push(TrEntry { target: TrTarget::Button(menu.clone()), pt: pt_name, en: en_name });
        pop.set_parent(&menu);
        let (ui_b, tools_b, mixer_b, layers_b, flags_b) = (ui.clone(), tools_w.clone(), mixer.clone(), layers_w.clone(), flags.clone());
        let build: Rc<dyn Fn() -> Vec<TopItem>> = Rc::new(move || {
            top_menu_items(name, &ui_b, &tools_b, &mixer_b, &layers_b, &flags_b)
        });
        build_menu_content(&pop, build());
        let bld = build.clone();
        let p2 = pop.clone();
        menu.connect_clicked(move |_| {
            if p2.is_visible() {
                p2.popdown();
            } else {
                build_menu_content(&p2, bld());
                p2.popup();
            }
        });
        menus.append(&menu);
    }
    let scroll = gtk::ScrolledWindow::builder().child(&menus).hexpand(true)
        .vscrollbar_policy(gtk::PolicyType::Never).hscrollbar_policy(gtk::PolicyType::External).build();
    bar.append(&scroll);

    let current = ui.settings.borrow().clone();
    let lang_pt = current.language_pt;
    let view_items = view_labels(lang_pt);
    let view_refs: Vec<&str> = view_items.iter().map(String::as_str).collect();
    let view = gtk::DropDown::from_strings(&view_refs);
    view.set_selected(current.display_mode.min(2) as u32);
    {
        let ui2 = ui.clone();
        view.connect_selected_notify(move |d| {
            let idx = d.selected().min(2) as u8;
            apply_display_mode(&ui2, idx);
            if ui2.syncing.get() {
                return;
            }
            let changed = ui2.settings.borrow().display_mode != idx;
            if changed {
                ui2.settings.borrow_mut().display_mode = idx;
                if let Err(e) = persist_current_settings(&ui2) {
                    eprintln!("[settings] falha ao salvar: {}", e);
                }
            }
        });
    }
    let scale_items = scale_labels(lang_pt);
    let scale_refs: Vec<&str> = scale_items.iter().map(String::as_str).collect();
    let scale = gtk::DropDown::from_strings(&scale_refs);
    scale.set_selected(current.scale_idx.min(SCALES.len() - 1) as u32);
    let mode_items = theme_labels(lang_pt);
    let mode_refs: Vec<&str> = mode_items.iter().map(String::as_str).collect();
    let mode = gtk::DropDown::from_strings(&mode_refs);
    mode.set_selected(if current.dark { 0 } else { 1 });
    {
        let ui2 = ui.clone();
        scale.connect_selected_notify(move |d| {
            if ui2.syncing.get() { return; }
            let idx = (d.selected() as usize).min(SCALES.len() - 1);
            let mut s = ui2.settings.borrow().clone();
            if s.scale_idx == idx { return; }
            s.scale_idx = idx;
            apply_settings(&ui2, &s);
            if let Err(e) = persist_current_settings(&ui2) {
                eprintln!("[settings] falha ao salvar: {}", e);
            }
        });
    }
    {
        let ui2 = ui.clone();
        mode.connect_selected_notify(move |d| {
            if ui2.syncing.get() { return; }
            let dark = d.selected() == 0;
            let mut s = ui2.settings.borrow().clone();
            if s.dark == dark { return; }
            s.dark = dark;
            apply_settings(&ui2, &s);
            if let Err(e) = persist_current_settings(&ui2) {
                eprintln!("[settings] falha ao salvar: {}", e);
            }
        });
    }
    for d in [&view, &scale, &mode] { bar.append(d); }
    let help_btn = icon(
        "help-about-symbolic",
        tr_text(ui, "Ajuda — Links, Comunidade e Documentação", "Help — Links, Community & Docs"),
    );
    let help_pop = gtk::Popover::new();
    help_pop.set_has_arrow(false);
    help_pop.add_css_class("lcm-pop");
    help_pop.set_parent(&help_btn);
    {
        let ui_h = ui.clone();
        let pop_h = help_pop.clone();
        help_btn.connect_clicked(move |_| {
            if pop_h.is_visible() {
                pop_h.popdown();
            } else {
                build_menu_content(&pop_h, help_menu_items(&ui_h));
                pop_h.popup();
            }
        });
    }
    bar.append(&help_btn);
    let controls = TopControls { view: view.clone(), scale: scale.clone(), mode: mode.clone() };
    (bar, controls)
}

fn next_scene_number(store: &SceneStore) -> usize {
    let mut max = 0usize;
    for sc in &store.scenes {
        let name = sc.name.trim();
        for prefix in ["Cena ", "Scene "] {
            if let Some(rest) = name.strip_prefix(prefix) {
                if let Ok(n) = rest.trim().parse::<usize>() {
                    max = max.max(n);
                }
            }
        }
    }
    max.max(store.scenes.len()).saturating_add(1)
}

fn attach_scene_menu(ui: &Ui, btn: &gtk::ToggleButton, index: usize) {
    let gc = gtk::GestureClick::new();
    gc.set_button(3);
    let (ui, b) = (ui.clone(), btn.clone());
    let scene_id = ui.scenes.borrow().scenes.get(index).map(|s| s.id);
    gc.connect_pressed(move |_, _, x, y| {
        let idx_of = |ui: &Ui, sid: Option<u64>, fallback: usize| -> Option<usize> {
            match sid {
                Some(id) => ui.scenes.borrow().scenes.iter().position(|s| s.id == id),
                None => {
                    if fallback < ui.scenes.borrow().scenes.len() {
                        Some(fallback)
                    } else {
                        None
                    }
                }
            }
        };
        let activate = {
            let ui2 = ui.clone();
            Rc::new(move || {
                if let Some(i) = idx_of(&ui2, scene_id, index) {
                    ui2.switch_scene(i);
                }
            })
        };
        let rename = {
            let ui2 = ui.clone();
            Rc::new(move || {
                let Some(i) = idx_of(&ui2, scene_id, index) else { return; };
                let cur = ui2
                    .scenes
                    .borrow()
                    .scenes
                    .get(i)
                    .map(|s| s.name.clone())
                    .unwrap_or_default();
                let ui3 = ui2.clone();
                prompt_dialog(&ui2, "Renomear cena", &cur, Rc::new(move |name: String| {
                    if let Some(j) = idx_of(&ui3, scene_id, index) {
                        ui3.rename_scene(j, &name);
                    }
                }));
            })
        };
        let delete = {
            let ui2 = ui.clone();
            Rc::new(move || {
                if let Some(i) = idx_of(&ui2, scene_id, index) {
                    ui2.delete_scene(i);
                }
            })
        };
        show_ctx(&b, x, y, vec![
            CtxItem::Action("Ativar cena".to_string(), activate),
            CtxItem::Action("Renomear cena".to_string(), rename),
            CtxItem::Action("Excluir cena".to_string(), delete),
        ]);
    });
    btn.add_controller(gc);
}

fn scene_bar(ui: &Ui) -> gtk::Box {
    let bar = boxed(H, 6, "bar");
    let scenes = boxed(H, 6, "");
    *ui.scene_bar_box.borrow_mut() = Some(scenes.clone());
    ui.rebuild_scene_bar();
    bar.append(&tr_label(ui, "Cenas:", "Scenes:", "dim"));
    bar.append(&scenes);
    bar.append(&spacer());

    let add = tr_button(ui, "+ Nova Cena", "+ New Scene", "accent");
    {
        let ui2 = ui.clone();
        add.connect_clicked(move |_| { ui2.add_scene(); });
    }
    let reset = tr_button(ui, "Resetar Padrão", "Reset Default", "");
    {
        let ui2 = ui.clone();
        reset.connect_clicked(move |_| { ui2.reset_scenes_default(); });
    }
    bar.append(&add);
    bar.append(&reset);
    bar
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PanelKind { Tools, Mixer, Layers }

/// Controlos do cabeçalho dos painéis (esquerda→direita: ocultar / flutuar / fechar).
fn attach_panel_controls(ui: &Ui, panel: &gtk::Box, header: &gtk::Box, kind: PanelKind) {
    let controls = boxed(H, 2, "panel-controls");
    let collapse_btn = gtk::Button::from_icon_name("view-conceal-symbolic");
    let float_btn = gtk::Button::from_icon_name("window-new-symbolic");
    let close_btn = gtk::Button::from_icon_name("window-close-symbolic");
    for b in [&collapse_btn, &float_btn, &close_btn] {
        b.add_css_class("flat");
        b.add_css_class("panel-ctl");
        b.set_size_request(28, 26);
    }
    let tip_collapse = tr_text(ui, "Ocultar/Mostrar conteúdo", "Hide/Show content").to_string();
    let tip_expand = tr_text(ui, "Mostrar conteúdo", "Show content").to_string();
    let tip_float = tr_text(ui, "Flutuar janela", "Float window").to_string();
    let tip_dock = tr_text(ui, "Ancorar janela", "Dock window").to_string();
    collapse_btn.set_tooltip_text(Some(&tip_collapse));
    float_btn.set_tooltip_text(Some(&tip_float));
    close_btn.set_tooltip_text(Some(match kind {
        PanelKind::Tools => tr_text(ui, "Fechar painel de ferramentas", "Close tools panel"),
        PanelKind::Mixer => tr_text(ui, "Fechar mixer", "Close mixer"),
        PanelKind::Layers => tr_text(ui, "Fechar painel de camadas", "Close layers panel"),
    }));
    controls.append(&collapse_btn);
    controls.append(&float_btn);
    controls.append(&close_btn);

    // Guarda os restantes elementos do cabeçalho para os ocultar ao retrair.
    let mut header_others: Vec<gtk::Widget> = Vec::new();
    let mut cur = header.first_child();
    while let Some(w) = cur {
        header_others.push(w.clone());
        cur = w.next_sibling();
    }
    header.append(&controls);

    let collapsed = Rc::new(Cell::new(false));
    let saved_width = Rc::new(Cell::new(panel.width_request()));
    let saved_pos = Rc::new(Cell::new(None::<i32>));
    let float_win: Rc<RefCell<Option<gtk::Window>>> = Rc::new(RefCell::new(None));
    let dock_parent: Rc<RefCell<Option<gtk::Widget>>> = Rc::new(RefCell::new(None));

    // Ocultar/Mostrar conteúdo (retrair painel, mantendo o cabeçalho visível).
    {
        let panel = panel.clone();
        let header = header.clone();
        let collapsed = collapsed.clone();
        let header_others = header_others.clone();
        let saved_width = saved_width.clone();
        let saved_pos = saved_pos.clone();
        let float_win = float_win.clone();
        let btn = collapse_btn.clone();
        let tip_collapse = tip_collapse.clone();
        let tip_expand = tip_expand.clone();
        collapse_btn.connect_clicked(move |_| {
            let next = !collapsed.get();
            collapsed.set(next);
            let mut cur = header.next_sibling();
            while let Some(w) = cur {
                let nextsib = w.next_sibling();
                w.set_visible(!next);
                cur = nextsib;
            }
            for w in &header_others {
                w.set_visible(!next);
            }
            btn.set_icon_name(if next { "view-reveal-symbolic" } else { "view-conceal-symbolic" });
            btn.set_tooltip_text(Some(if next { tip_expand.as_str() } else { tip_collapse.as_str() }));

            if let Some(win) = float_win.borrow().as_ref() {
                if next {
                    win.set_default_size(320, 80);
                } else {
                    let (w, h) = match kind {
                        PanelKind::Mixer => (760, 300),
                        PanelKind::Layers => (300, 520),
                        PanelKind::Tools => (240, 520),
                    };
                    win.set_default_size(w, h);
                }
                return;
            }
            if kind == PanelKind::Mixer {
                if let Some(paned) = panel.parent().and_downcast::<gtk::Paned>() {
                    if next {
                        saved_pos.set(Some(paned.position()));
                        paned.set_position(i32::MAX / 2);
                    } else if let Some(pos) = saved_pos.take() {
                        paned.set_position(pos);
                    }
                }
            } else if panel.parent().and_downcast::<gtk::Box>().is_some() {
                if next {
                    saved_width.set(panel.width_request());
                    panel.set_width_request(96);
                } else {
                    panel.set_width_request(saved_width.get());
                }
            }
        });
    }

    // Flutuar / Ancorar janela.
    {
        let panel = panel.clone();
        let float_win = float_win.clone();
        let dock_parent = dock_parent.clone();
        let collapsed_c = collapsed.clone();
        let float_btn_c = float_btn.clone();
        let tip_float = tip_float.clone();
        let tip_dock = tip_dock.clone();
        let ui_root = ui.area.clone();
        let win_title = match kind {
            PanelKind::Tools => tr_text(ui, "Ferramentas", "Tools"),
            PanelKind::Mixer => tr_text(ui, "Mixer de Áudio", "Audio Mixer"),
            PanelKind::Layers => tr_text(ui, "Camadas", "Layers"),
        };
        float_btn.connect_clicked(move |_| {
            let existing = float_win.borrow().clone();
            if let Some(win) = existing {
                let _ = win.close();
                return;
            }
            let parent = panel.parent();
            if let Some(p) = &parent {
                if let Some(paned) = p.downcast_ref::<gtk::Paned>() {
                    paned.set_end_child(None::<&gtk::Widget>);
                } else if let Some(b) = p.downcast_ref::<gtk::Box>() {
                    b.remove(&panel);
                }
            }
            *dock_parent.borrow_mut() = parent;
            let (w, h) = match kind {
                PanelKind::Tools => (240, 520),
                PanelKind::Mixer => (760, 300),
                PanelKind::Layers => (300, 520),
            };
            let win = gtk::Window::builder().title(win_title).default_width(w).default_height(h).build();
            // A classe .lc-root fica no painel (conteúdo), nunca na janela:
            // aplicada à janela, os seletores `.lc-root button` também atingem
            // os botões da decoração do sistema e escondem a bolinha vermelha
            // de fechar da janela flutuante.
            if let Some(root) = ui_root.root().and_downcast::<gtk::Window>() {
                win.set_transient_for(Some(&root));
            }
            win.set_child(Some(&panel));
            panel.add_css_class("lc-root");
            panel.set_visible(true);
            if collapsed_c.get() {
                win.set_default_size(320, 80);
            }
            let panel_c = panel.clone();
            let float_win_c = float_win.clone();
            let dock_parent_c = dock_parent.clone();
            let float_btn_c2 = float_btn_c.clone();
            let tip_float_c = tip_float.clone();
            win.connect_close_request(move |w| {
                if w.child().is_some() {
                    w.set_child(None::<&gtk::Widget>);
                }
                if let Some(parent) = dock_parent_c.borrow_mut().take() {
                    if let Some(paned) = parent.downcast_ref::<gtk::Paned>() {
                        paned.set_end_child(Some(&panel_c));
                    } else if let Some(b) = parent.downcast_ref::<gtk::Box>() {
                        if kind == PanelKind::Tools {
                            b.prepend(&panel_c);
                        } else {
                            b.append(&panel_c);
                        }
                    }
                }
                panel_c.remove_css_class("lc-root");
                *float_win_c.borrow_mut() = None;
                float_btn_c2.set_icon_name("window-new-symbolic");
                float_btn_c2.set_tooltip_text(Some(&tip_float_c));
                glib::Propagation::Proceed
            });
            *float_win.borrow_mut() = Some(win.clone());
            float_btn_c.set_icon_name("window-restore-symbolic");
            float_btn_c.set_tooltip_text(Some(&tip_dock));
            win.present();
        });
    }

    // Fechar painel/mixer (pode ser reaberto pelo menu Painel ou atalhos ALT+F/M/Y).
    {
        let panel = panel.clone();
        let float_win = float_win.clone();
        close_btn.connect_clicked(move |_| {
            let existing = float_win.borrow().clone();
            if let Some(win) = existing {
                let _ = win.close();
            }
            panel.set_visible(false);
        });
    }
}

fn tools_panel(ui: &Ui) -> gtk::Box {
    let panel = boxed(V, 10, "panel");
    let head = boxed(H, 4, "");
    head.append(&tr_label(ui, "Ferramentas", "Tools", "title"));
    head.append(&spacer());
    attach_panel_controls(ui, &panel, &head, PanelKind::Tools);
    panel.append(&head);

    type ToolSpec = (&'static str, &'static str, Option<Kind>);
    let specs: [ToolSpec; 7] = [
        ("Vídeo", "video-x-generic-symbolic", Some(Kind::Video)),
        ("Áudio", "audio-x-generic-symbolic", Some(Kind::Audio)),
        ("Cam", "camera-web-symbolic", Some(Kind::Camera)),
        ("Imagem", "image-x-generic-symbolic", Some(Kind::Image)),
        ("Janela", "window-new-symbolic", None),
        ("Texto", "insert-text-symbolic", Some(Kind::Text)),
        ("Slides", "x-office-presentation-symbolic", Some(Kind::Slides)),
    ];

    for (name, ic, kind) in specs {
        let row = boxed(H, 8, "");
        let (name_pt, name_en) = match name {
            "Vídeo" => ("Vídeo", "Video"),
            "Áudio" => ("Áudio", "Audio"),
            "Cam" => ("Cam", "Cam"),
            "Imagem" => ("Imagem", "Image"),
            "Janela" => ("Janela", "Window"),
            "Texto" => ("Texto", "Text"),
            _ => ("Slides", "Slides"),
        };
        let (i, t) = (gtk::Image::from_icon_name(ic), tr_label(ui, name_pt, name_en, ""));
        i.set_pixel_size(16);
        register_display_pair(ui, &i, &t);
        row.append(&i);
        row.append(&t);
        let b = gtk::Button::builder().child(&row).tooltip_text(tr_text(ui, name_pt, name_en)).build();
        b.add_css_class("flat");
        b.add_css_class("tool");

        let action: Rc<dyn Fn()> = match name {
            "Janela" => {
                let ui = ui.clone();
                Rc::new(move || open_window_chooser(&ui))
            }
            "Texto" => {
                let ui = ui.clone();
                Rc::new(move || { ui.add_kind(Kind::Text, "Texto", None); })
            }
            "Cam" => {
                let ui = ui.clone();
                Rc::new(move || open_camera_chooser(&ui))
            }
            "Vídeo" => {
                let ui = ui.clone();
                Rc::new(move || open_file_dialog(&ui, Kind::Video, "Escolher vídeo"))
            }
            "Áudio" => {
                let ui = ui.clone();
                Rc::new(move || open_file_dialog(&ui, Kind::Audio, "Escolher áudio"))
            }
            "Imagem" => {
                let ui = ui.clone();
                Rc::new(move || open_file_dialog(&ui, Kind::Image, "Escolher imagem"))
            }
            _ => {
                let ui = ui.clone();
                let k = kind.unwrap_or(Kind::Slides);
                Rc::new(move || open_file_dialog(&ui, k, "Escolher apresentação"))
            }
        };

        // Todos os instrumentos (incluindo Janela, que abre o seletor nativo
        // do GNOME) respondem com 1 clique; o segundo clique de um duplo
        // clique é ignorado para não abrir dois seletores.
        let last: Rc<Cell<Option<Instant>>> = Rc::new(Cell::new(None));
        let act = action.clone();
        b.connect_clicked(move |_| {
            let now = Instant::now();
            let dbl = last.get().map_or(false, |t| now.duration_since(t) < Duration::from_millis(400));
            if dbl {
                last.set(None);
            } else {
                last.set(Some(now));
                act();
            }
        });

        // Botão direito no painel de ferramentas: ignorado (sem menu/ação).
        panel.append(&b);
    }

    panel
}

// ---------------------------------------------------------------------------
// Canvas e palco
// ---------------------------------------------------------------------------

fn build_canvas(ui: &Ui) -> gtk::AspectFrame {
    let state = ui.state.clone();
    let view = ui.view.clone();
    let ui_draw = ui.clone();
    ui.area.set_draw_func(move |_, cr, w, h| {
        let (wf, hf) = (w as f64, h as f64);
        let v = *view.borrow();
        // Fundo da área (margens do palco): cinza claro no tema claro, preto no escuro.
        if state.borrow().dark {
            cr.set_source_rgb(0.0, 0.0, 0.0);
        } else {
            cr.set_source_rgb(238.0 / 255.0, 241.0 / 255.0, 245.0 / 255.0);
        }
        let _ = cr.paint();
        let _ = cr.save();
        let _ = cr.translate(wf / 2.0 + v.pan_x, hf / 2.0 + v.pan_y);
        let _ = cr.scale(v.zoom, v.zoom);
        let _ = cr.translate(-wf / 2.0, -hf / 2.0);
        let st = state.borrow();
        let surfaces = ui_draw.capture_surfaces.borrow();
        draw_scene(cr, &st, wf, hf, v.zoom, &surfaces);
        drop(surfaces);
        let _ = cr.restore();
        drop(st);
        ui_draw.update_stage_scrollbars();
    });

    // Barras de rolagem do palco (direita = vertical, inferior = horizontal),
    // visíveis apenas quando o zoom faz a cena ultrapassar a área visível.
    {
        let hbar = gtk::Scrollbar::new(gtk::Orientation::Horizontal, Some(&ui.stage_scroll_h));
        hbar.add_css_class("stage-hscroll");
        hbar.set_halign(gtk::Align::Fill);
        hbar.set_valign(gtk::Align::End);
        hbar.set_hexpand(true);
        hbar.set_margin_start(6);
        hbar.set_margin_end(6);
        hbar.set_margin_bottom(4);
        hbar.set_tooltip_text(Some("Arraste para mover a cena na horizontal"));
        let vbar = gtk::Scrollbar::new(gtk::Orientation::Vertical, Some(&ui.stage_scroll_v));
        vbar.add_css_class("stage-vscroll");
        vbar.set_halign(gtk::Align::End);
        vbar.set_valign(gtk::Align::Fill);
        vbar.set_vexpand(true);
        vbar.set_margin_top(6);
        vbar.set_margin_bottom(6);
        vbar.set_margin_end(4);
        vbar.set_tooltip_text(Some("Arraste para mover a cena na vertical"));
        hbar.set_visible(false);
        vbar.set_visible(false);
        ui.overlay.add_overlay(&hbar);
        ui.overlay.add_overlay(&vbar);
        *ui.stage_scroll_bars.borrow_mut() = Some((hbar.clone(), vbar.clone()));
        {
            let adj_h = ui.stage_scroll_h.clone();
            let ui_h = ui.clone();
            adj_h.connect_value_changed(move |adj| {
                if ui_h.scroll_syncing.get() {
                    return;
                }
                let v = ui_h.view();
                let (mx, _) = ui_h.pan_limits(v.zoom);
                ui_h.pan_view_to(mx - adj.value(), v.pan_y);
            });
        }
        {
            let adj_v = ui.stage_scroll_v.clone();
            let ui_v = ui.clone();
            adj_v.connect_value_changed(move |adj| {
                if ui_v.scroll_syncing.get() {
                    return;
                }
                let v = ui_v.view();
                let (_, my) = ui_v.pan_limits(v.zoom);
                ui_v.pan_view_to(v.pan_x, my - adj.value());
            });
        }
    }

    // Hover: contorno em volta do objeto sob o mouse
    {
        let ui = ui.clone();
        let motion = gtk::EventControllerMotion::new();
        let ui_motion = ui.clone();
        motion.connect_motion(move |_, x, y| {
            *ui_motion.pointer.borrow_mut() = Some((x, y));
            let id = ui_motion.hit_test(x as i32, y as i32);
            if ui_motion.state.borrow().hovered != id {
                ui_motion.state.borrow_mut().hovered = id;
                ui_motion.refresh();
            }
        });
        let ui_leave = ui.clone();
        motion.connect_leave(move |_| {
            *ui_leave.pointer.borrow_mut() = None;
            if ui_leave.state.borrow().hovered.is_some() {
                ui_leave.state.borrow_mut().hovered = None;
                ui_leave.refresh();
            }
        });
        ui.area.add_controller(motion);
    }

    #[derive(Clone)]
    struct PressInfo {
        hit: Option<u64>,
        mods: gdk::ModifierType,
        allow_drag: bool,
        collapse: Option<u64>,
        origins: Vec<(u64, f64, f64)>,
        base: Option<SceneObject>,
        mode: Option<DragMode>,
        dragging: bool,
    }
    impl PressInfo {
        fn new() -> Self {
            Self {
                hit: None,
                mods: gdk::ModifierType::empty(),
                allow_drag: false,
                collapse: None,
                origins: Vec::new(),
                base: None,
                mode: None,
                dragging: false,
            }
        }
    }
    let press = Rc::new(RefCell::new(PressInfo::new()));
    let last_click: Rc<RefCell<Option<(u64, Instant)>>> = Rc::new(RefCell::new(None));

    // Clique esquerdo / arraste no canvas.
    // O GestureDrag do GTK4 dispara drag-begin já no pressionar do botão, então
    // usamos os mesmos eventos para clique (seleção/edição), arraste (mover) e
    // redimensionamento pelas 8 alças da camada selecionada.
    let drag = gtk::GestureDrag::new();
    drag.set_button(1);
    {
        let (ui, press) = (ui.clone(), press.clone());
        drag.connect_drag_begin(move |g, x, y| {
            let mods = g.current_event_state();
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK) || mods.contains(gdk::ModifierType::META_MASK);
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            let mut info = PressInfo::new();
            info.mods = mods;

            // 1) Alça de redimensionamento da camada selecionada tem prioridade.
            let aw = ui.area.width() as f64;
            let ah = ui.area.height() as f64;
            if !ctrl && !shift && aw > 0.0 && ah > 0.0 {
                if let Some((id, handle)) = ui.handle_at(x, y, aw, ah) {
                    info.hit = Some(id);
                    info.mode = Some(DragMode::Resize(handle));
                    info.base = ui.object(id);
                    info.allow_drag = info.base.is_some();
                    *press.borrow_mut() = info;
                    return;
                }
            }

            // 2) Objeto sob o ponteiro: seleciona (Ctrl alterna, Shift adiciona)
            //    e prepara o arraste de todas as camadas selecionadas.
            let hit = ui.hit_test(x as i32, y as i32);
            info.hit = hit;
            if let Some(id) = hit {
                if ctrl {
                    ui.toggle_select(id);
                    info.allow_drag = ui.is_selected(id);
                } else if shift {
                    ui.add_select(id);
                    info.allow_drag = true;
                } else {
                    if ui.is_selected(id) {
                        // Só colapsa a seleção múltipla no fim do clique; em seleção
                        // simples o clique segue para detectar duplo clique (alterar fonte).
                        if ui.state.borrow().selected.len() > 1 {
                            info.collapse = Some(id);
                        }
                    } else {
                        ui.select_only(id);
                    }
                    info.allow_drag = true;
                }
                info.mode = Some(DragMode::Move);
                info.origins = ui.selected_origins();
            } else if !ctrl && !shift {
                ui.clear_selection();
            }
            *press.borrow_mut() = info;
        });
    }
    {
        let (ui, press) = (ui.clone(), press.clone());
        drag.connect_drag_update(move |_, dx, dy| {
            let (mode, hit, origins, base, already) = {
                let info = press.borrow();
                let Some(mode) = info.mode else { return };
                if info.hit.is_none() || !info.allow_drag {
                    return;
                }
                match mode {
                    DragMode::Move if info.origins.is_empty() => return,
                    DragMode::Resize(_) if info.base.is_none() => return,
                    _ => {}
                }
                (mode, info.hit, info.origins.clone(), info.base.clone(), info.dragging)
            };
            if !already {
                if dx.abs() + dy.abs() < 4.0 { return; }
                ui.push_undo();
                press.borrow_mut().dragging = true;
                if mode == DragMode::Move {
                    ui.set_objects_dragging(true);
                }
            }
            let (aw, ah) = (ui.area.width() as f64, ui.area.height() as f64);
            if aw <= 0.0 || ah <= 0.0 { return; }
            let z = ui.view().zoom.max(0.01);
            match mode {
                DragMode::Move => ui.move_objects(&origins, dx / (aw * z), dy / (ah * z)),
                DragMode::Resize(handle) => {
                    if let (Some(id), Some(base)) = (hit, base) {
                        ui.resize_object(id, &base, handle, dx / (aw * z), dy / (ah * z));
                    }
                }
            }
        });
    }
    {
        let (ui, press, last_click) = (ui.clone(), press.clone(), last_click.clone());
        drag.connect_drag_end(move |_, _dx, _dy| {
            let (info, was_dragging) = {
                let mut p = press.borrow_mut();
                let was = p.dragging;
                let info = std::mem::replace(&mut *p, PressInfo::new());
                (info, was)
            };
            if was_dragging {
                // Soltou: volta à opacidade normal
                *last_click.borrow_mut() = None;
                ui.set_objects_dragging(false);
            } else if info.mode == Some(DragMode::Move) {
                if let Some(id) = info.hit {
                    let ctrl = info.mods.contains(gdk::ModifierType::CONTROL_MASK) || info.mods.contains(gdk::ModifierType::META_MASK);
                    let shift = info.mods.contains(gdk::ModifierType::SHIFT_MASK);
                    if !ctrl && !shift {
                        let collapsed = if info.collapse == Some(id) {
                            ui.select_only(id);
                            true
                        } else { false };
                        if ui.object_kind(id) == Some(Kind::Text) {
                            // Texto: 1 clique na área útil já abre a edição do texto.
                            if !collapsed {
                                ui.start_canvas_edit(id);
                            }
                        } else {
                            // Demais camadas: duplo clique altera a fonte (janela → seletor nativo do GNOME).
                            let now = Instant::now();
                            let dbl = last_click.borrow().map_or(false, |(lid, t)| lid == id && now.duration_since(t) < Duration::from_millis(400));
                            if dbl {
                                *last_click.borrow_mut() = None;
                                if let Some(obj) = ui.object(id) {
                                    let act = source_action(&ui, &obj);
                                    act();
                                }
                            } else {
                                *last_click.borrow_mut() = Some((id, now));
                            }
                        }
                    }
                }
            }
        });
    }
    ui.area.add_controller(drag);

    // Botão do meio (ou Ctrl + arrastar): desloca o palco quando há zoom.
    {
        let start = Rc::new(RefCell::new((0.0_f64, 0.0_f64)));
        let pan = gtk::GestureDrag::new();
        pan.set_button(2);
        {
            let (ui, start) = (ui.clone(), start.clone());
            pan.connect_drag_begin(move |_, _, _| {
                let v = ui.view();
                *start.borrow_mut() = (v.pan_x, v.pan_y);
            });
        }
        {
            let (ui, start) = (ui.clone(), start.clone());
            pan.connect_drag_update(move |_, dx, dy| {
                let (sx, sy) = *start.borrow();
                ui.pan_view_to(sx + dx, sy + dy);
            });
        }
        ui.area.add_controller(pan);
    }

    // Roda do mouse sobre o palco: para a frente (cima) aumenta o zoom, para
    // trás (baixo) diminui, sempre com foco na posição atual do ponteiro.
    {
        let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
        let ui_w = ui.clone();
        wheel.connect_scroll(move |ctl, dx, dy| {
            let delta = if dy.abs() > 1e-4 { dy } else { dx };
            if delta.abs() < 1e-4 {
                return glib::Propagation::Proceed;
            }
            let mods = ctl.current_event_state() | ui_w.mods.get();
            let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK)
                || mods.contains(gdk::ModifierType::META_MASK);
            let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
            // Ctrl+roda = barra de rolagem vertical (direita); Shift+roda =
            // barra horizontal (inferior), em qualquer nível de zoom. Roda
            // para frente (para cima) rola para o início (thumb sobe/esquerda,
            // cena desce/direita).
            if ctrl || shift {
                let forward = delta < 0.0;
                let amount = delta.abs().clamp(0.05, 4.0) * 48.0;
                let d = if forward { amount } else { -amount };
                let v = ui_w.view();
                if ctrl {
                    ui_w.pan_view_to(v.pan_x, v.pan_y + d);
                } else {
                    ui_w.pan_view_to(v.pan_x + d, v.pan_y);
                }
                glib::Propagation::Stop
            } else {
                let (w, h) = ui_w.stage_extent();
                let (sx, sy) = ui_w.pointer.borrow().unwrap_or((w / 2.0, h / 2.0));
                let factor = 1.12_f64.powf(-delta.clamp(-4.0, 4.0));
                ui_w.zoom_at(sx, sy, factor);
                glib::Propagation::Stop
            }
        });
        ui.area.add_controller(wheel);
    }

    // Botão direito no canvas: menu de contexto sobre objetos ou área vazia
    let right = gtk::GestureClick::new();
    right.set_button(3);
    {
        let (ui, area) = (ui.clone(), ui.area.clone());
        right.connect_pressed(move |_, _, x, y| {
            if let Some(id) = ui.hit_test(x as i32, y as i32) {
                if !ui.is_selected(id) { ui.select_only(id); }
                let items = ui.object_menu(id);
                show_ctx(&area, x, y, items);
            } else {
                let mut items: Vec<CtxItem> = Vec::new();
                {
                    let ui2 = ui.clone();
                    items.push(CtxItem::Action("Adicionar texto".to_string(), Rc::new(move || { ui2.add_kind(Kind::Text, "Texto", None); })));
                }
                {
                    let ui2 = ui.clone();
                    items.push(CtxItem::Action("Abrir imagem...".to_string(), Rc::new(move || open_file_dialog(&ui2, Kind::Image, "Escolher imagem"))));
                }
                {
                    let ui2 = ui.clone();
                    items.push(CtxItem::Action("Abrir vídeo...".to_string(), Rc::new(move || open_file_dialog(&ui2, Kind::Video, "Escolher vídeo"))));
                }
                {
                    let ui2 = ui.clone();
                    items.push(CtxItem::Action("Abrir áudio...".to_string(), Rc::new(move || open_file_dialog(&ui2, Kind::Audio, "Escolher áudio"))));
                }
                items.push(CtxItem::Sep);
                {
                    let ui2 = ui.clone();
                    items.push(CtxItem::Action("Selecionar tudo".to_string(), Rc::new(move || ui2.select_all())));
                }
                {
                    let ui2 = ui.clone();
                    items.push(CtxItem::Action("Limpar seleção".to_string(), Rc::new(move || ui2.clear_selection())));
                }
                show_ctx(&area, x, y, items);
            }
        });
    }
    ui.area.add_controller(right);

    let frame = gtk::AspectFrame::new(0.5, 0.5, ui.stage_aspect() as f32, false);
    frame.set_child(Some(&ui.overlay));
    frame.set_vexpand(true);
    *ui.stage_frame.borrow_mut() = Some(frame.clone());
    frame
}

fn stage(ui: &Ui) -> gtk::Box {
    let col = boxed(V, 8, "stage");
    col.set_hexpand(true);
    let top = boxed(H, 6, "");
    top.append(&tr_label(ui, "Pronto - RTMP/RTMPS · kbps 18.350", "Ready - RTMP/RTMPS · kbps 18,350", "pill"));
    top.append(&spacer());
    let zoom_label = label("100%", "dim");
    zoom_label.set_tooltip_text(Some(tr_text(
        ui,
        "Roda: zoom no ponteiro · Ctrl+roda: mover cima/baixo · Shift+roda: mover esquerda/direita · + / − (Ctrl+0 ajusta) · botão do meio ou barras arrastam",
        "Wheel: zoom at pointer · Ctrl+wheel: move up/down · Shift+wheel: move left/right · + / − (Ctrl+0 fits) · middle button or scrollbars drag",
    )));
    top.append(&zoom_label);
    *ui.zoom_label.borrow_mut() = Some(zoom_label);
    col.append(&top);
    col.append(&build_canvas(ui));
    let bottom = boxed(H, 6, "");
    let info = label("1920x1080 · 60 FPS · NVIDIA NVENC H.265 · CBR · CFR", "dim");
    info.set_ellipsize(gtk::pango::EllipsizeMode::End);
    bottom.append(&info);
    bottom.append(&spacer());
    bottom.append(&gtk::ToggleButton::with_label(tr_text(ui, "Espiar", "Peek")));

    let chat_btn = gtk::ToggleButton::new();
    chat_btn.add_css_class("stage-action");
    let chat_img = asset_image(ICON_CHAT, "user-available-symbolic", 16);
    let chat_lbl = label(tr_text(ui, "Mostrar Chat", "Show Chat"), "");
    chat_btn.set_child(Some(&stage_btn_content(&chat_img, &chat_lbl)));
    register_display_pair(ui, &chat_img, &chat_lbl);
    {
        let ui_c = ui.clone();
        chat_btn.connect_toggled(move |b| {
            let active = b.is_active();
            if ui_c.media.chat.get() == active {
                return;
            }
            ui_c.media.chat.set(active);
            update_chat_window(&ui_c);
            sync_stage_controls(&ui_c);
        });
    }
    bottom.append(&chat_btn);

    let record_btn = gtk::Button::new();
    record_btn.add_css_class("rec-btn");
    let record_img = asset_image(ICON_RECORD, "media-record-symbolic", 16);
    let record_lbl = label(tr_text(ui, "Gravar", "Record"), "");
    record_btn.set_child(Some(&stage_btn_content(&record_img, &record_lbl)));
    register_display_pair(ui, &record_img, &record_lbl);
    {
        let ui_r = ui.clone();
        record_btn.connect_clicked(move |_| match ui_r.media.record.get() {
            RecordState::Idle => start_recording(&ui_r),
            _ => toggle_record_pause(&ui_r),
        });
    }
    bottom.append(&record_btn);

    let stop_btn = gtk::Button::new();
    stop_btn.add_css_class("stop-btn");
    stop_btn.set_visible(false);
    let stop_img = asset_image(ICON_STOP, "media-playback-stop-symbolic", 16);
    let stop_lbl = label(tr_text(ui, "Parar", "Stop"), "");
    stop_btn.set_child(Some(&stage_btn_content(&stop_img, &stop_lbl)));
    register_display_pair(ui, &stop_img, &stop_lbl);
    {
        let ui_s = ui.clone();
        stop_btn.connect_clicked(move |_| stop_recording(&ui_s));
    }
    bottom.append(&stop_btn);

    let live_btn = gtk::Button::new();
    live_btn.add_css_class("live");
    let live_img = asset_image(ICON_LIVE, "media-playback-start-symbolic", 16);
    let live_lbl = label(tr_text(ui, "Iniciar Live", "Start Live"), "");
    live_btn.set_child(Some(&stage_btn_content(&live_img, &live_lbl)));
    register_display_pair(ui, &live_img, &live_lbl);
    {
        let ui_l = ui.clone();
        live_btn.connect_clicked(move |_| {
            if ui_l.media.live.get() {
                stop_live(&ui_l);
            } else {
                start_live(&ui_l, false);
            }
        });
    }
    bottom.append(&live_btn);

    // Botão direito: menu de contexto de gravação e de live.
    {
        let ui_m = ui.clone();
        let b = record_btn.clone();
        let rc = gtk::GestureClick::new();
        rc.set_button(3);
        rc.connect_pressed(move |_, _, x, y| {
            show_ctx(&b, x, y, record_context_items(&ui_m));
        });
        record_btn.add_controller(rc);
    }
    {
        let ui_m = ui.clone();
        let b = stop_btn.clone();
        let rc = gtk::GestureClick::new();
        rc.set_button(3);
        rc.connect_pressed(move |_, _, x, y| {
            show_ctx(&b, x, y, record_context_items(&ui_m));
        });
        stop_btn.add_controller(rc);
    }
    {
        let ui_m = ui.clone();
        let b = live_btn.clone();
        let rc = gtk::GestureClick::new();
        rc.set_button(3);
        rc.connect_pressed(move |_, _, x, y| {
            show_ctx(&b, x, y, live_context_items(&ui_m));
        });
        live_btn.add_controller(rc);
    }

    *ui.stage_controls.borrow_mut() = Some(StageControls {
        chat_btn,
        chat_img,
        chat_lbl,
        record_btn,
        record_img,
        record_lbl,
        stop_btn,
        stop_img,
        stop_lbl,
        live_btn,
        live_img,
        live_lbl,
    });
    sync_stage_controls(ui);

    col.append(&bottom);
    col
}

// ---------------------------------------------------------------------------
// Painel de camadas
// ---------------------------------------------------------------------------

fn layers_panel(ui: &Ui) -> gtk::Box {
    let panel = boxed(V, 8, "panel");
    panel.set_width_request(260);
    panel.set_tooltip_text(Some(tr_text(ui, "1 clique seleciona · 2 cliques editam o nome da camada", "1 click selects · 2 clicks edit the layer name")));
    let head = boxed(H, 4, "");
    head.append(&tr_label(ui, "Camadas", "Layers", "title"));
    head.append(&tr_label(ui, "(Ctrl/Shift: múltipla)", "(Ctrl/Shift: multiple)", "dim"));
    head.append(&spacer());
    let add = icon("list-add-symbolic", tr_text(ui, "Nova camada", "New layer"));
    {
        let ui = ui.clone();
        add.connect_clicked(move |_| { ui.add_kind(Kind::Generic, "Nova camada", None); });
    }
    head.append(&add);
    attach_panel_controls(ui, &panel, &head, PanelKind::Layers);
    panel.append(&head);
    let hint = tr_label(ui, "Botão direito: todas as ações da camada", "Right-click: all layer actions", "dim");
    hint.set_tooltip_text(Some(tr_text(ui, "Mover para cima/baixo, alterar fonte, renomear, duplicar, recortar, redimensionar, excluir e mais", "Move up/down, change source, rename, duplicate, crop, resize, delete and more")));
    panel.append(&hint);
    panel.append(&gtk::ScrolledWindow::builder().child(&ui.layers).vexpand(true).build());

    let zone = tr_label(ui, "Arraste uma camada para excluir", "Drag a layer here to delete", "drop");
    zone.set_xalign(0.5);
    let target = gtk::DropTarget::new(glib::Type::U32, gdk::DragAction::COPY);
    {
        let ui = ui.clone();
        target.connect_drop(move |_, value, _, _| {
            let Ok(index) = value.get::<u32>() else { return false };
            let card = std::iter::successors(ui.layers.first_child(), |w| w.next_sibling()).nth(index as usize);
            if let Some(c) = card {
                let id = c.widget_name().to_string().parse::<u64>().ok();
                ui.state.borrow_mut().layer_dragging = None;
                if let Some(id) = id {
                    ui.delete_object(id);
                    return true;
                }
            }
            false
        });
    }
    zone.add_controller(target);
    panel.append(&zone);

    // Menu de contexto no painel de camadas (fundo)
    let rc = gtk::GestureClick::new();
    rc.set_button(3);
    {
        let (ui, panel2) = (ui.clone(), panel.clone());
        rc.connect_pressed(move |_, _, x, y| {
            let ui_add = ui.clone();
            let ui_txt = ui.clone();
            let ui_sel = ui.clone();
            let ui_clr = ui.clone();
            let ui_fx = ui.clone();
            show_ctx(&panel2, x, y, vec![
                CtxItem::Action("Nova camada".to_string(), Rc::new(move || { ui_add.add_kind(Kind::Generic, "Nova camada", None); })),
                CtxItem::Action("Nova camada de texto".to_string(), Rc::new(move || { ui_txt.add_kind(Kind::Text, "Texto", None); })),
                CtxItem::Sep,
                CtxItem::Action("Mostrar/Ocultar Filtros".to_string(), Rc::new(move || {
                    if let Some(id) = active_layer(&ui_fx).map(|o| o.id) {
                        ui_fx.toggle_layer_filters(id);
                    }
                })),
                CtxItem::Sep,
                CtxItem::Action("Selecionar tudo".to_string(), Rc::new(move || ui_sel.select_all())),
                CtxItem::Action("Limpar seleção".to_string(), Rc::new(move || ui_clr.clear_selection())),
            ]);
        });
    }
    panel.add_controller(rc);
    panel
}

// ---------------------------------------------------------------------------
// Mixer de áudio
// ---------------------------------------------------------------------------

/// Converte o pico linear num medidor de 0 a 100% (escala dB -60..0).
fn mixer_meter_percent(peak: f32) -> f64 {
    if !peak.is_finite() || peak <= 1e-4 {
        0.0
    } else {
        (((20.0 * peak.log10()) + 60.0) / 60.0 * 100.0).clamp(0.0, 100.0) as f64
    }
}

/// Medidor vertical em tempo real (0–100%). Lê o snapshot atómico da engine
/// a cada 50 ms; nunca bloqueia a thread de áudio.
fn vu_meter(engine: audio::EngineHandle, ch: Option<usize>) -> gtk::DrawingArea {
    let level = Rc::new(Cell::new(0f64));
    let m = gtk::DrawingArea::builder().content_width(13).content_height(90).vexpand(true).build();
    {
        let level = level.clone();
        m.set_draw_func(move |_, cr, w, h| {
            let (w, h) = (w as f64, h as f64);
            cr.set_source_rgba(0.04, 0.05, 0.07, 0.92);
            cr.rectangle(0.0, 0.0, w, h);
            let _ = cr.fill();
            let pct = (level.get() / 100.0).clamp(0.0, 1.0);
            if pct > 0.0 {
                let g = cairo::LinearGradient::new(0.0, h, 0.0, 0.0);
                g.add_color_stop_rgb(0.0, 0.06, 0.73, 0.51);
                g.add_color_stop_rgb(0.55, 0.06, 0.73, 0.51);
                g.add_color_stop_rgb(0.72, 0.92, 0.70, 0.03);
                g.add_color_stop_rgb(0.88, 0.94, 0.27, 0.27);
                g.add_color_stop_rgb(1.0, 0.94, 0.27, 0.27);
                let _ = cr.set_source(&g);
                cr.rectangle(0.0, h * (1.0 - pct), w, h * pct);
                let _ = cr.fill();
            }
            cr.set_source_rgba(0.55, 0.58, 0.64, 0.75);
            cr.set_line_width(1.0);
            cr.rectangle(0.5, 0.5, (w - 1.0).max(0.0), (h - 1.0).max(0.0));
            let _ = cr.stroke();
        });
    }
    if let Some(idx) = ch {
        m.set_tooltip_text(Some("Intensidade da entrada: 0% (0–100%)"));
        let weak = m.downgrade();
        let mut last_pct = -1i32;
        glib::timeout_add_local(Duration::from_millis(50), move || {
            let Some(w) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if w.root().is_none() {
                return glib::ControlFlow::Break;
            }
            let mr = engine.meters(idx);
            let target = mixer_meter_percent(mr.peak);
            let old = level.get();
            // Ataque imediato e queda suave para o medidor não tremelicar.
            let next = if target >= old { target } else { old * 0.80 + target * 0.20 };
            level.set(next);
            let rounded = next.round() as i32;
            if rounded != last_pct {
                last_pct = rounded;
                w.set_tooltip_text(Some(&format!("Intensidade da entrada: {:.0}% (0–100%)", rounded)));
            }
            w.queue_draw();
            glib::ControlFlow::Continue
        });
    } else {
        m.set_tooltip_text(Some("Intensidade da entrada: 0% (canal sem fonte de áudio)"));
    }
    m
}

/// Fader vertical por toque: clicar e arrastar para cima/baixo ajusta o
/// volume do canal (0–100%) em tempo real na engine.
fn v_fader(engine: audio::EngineHandle, ch: Option<usize>, initial_vol: f64) -> (gtk::DrawingArea, Rc<Cell<f64>>) {
    let initial_pct = initial_vol.clamp(0.0, 100.0);
    if let Some(idx) = ch {
        engine.set_volume(idx, (initial_pct / 100.0) as f32);
    }
    let stored_pct = match ch {
        Some(idx) => (engine.volume(idx) as f64 * 100.0).clamp(0.0, 100.0),
        None => initial_pct,
    };
    let vol = Rc::new(Cell::new(stored_pct));
    let f = gtk::DrawingArea::builder().content_width(18).content_height(90).vexpand(true).build();
    f.set_cursor_from_name(Some("ns-resize"));
    f.set_tooltip_text(Some(&format!("Volume: {:.0}% — clique e arraste para cima/baixo", vol.get())));
    {
        let vol = vol.clone();
        f.set_draw_func(move |_, cr, w, h| {
            let (w, h) = (w as f64, h as f64);
            cr.set_source_rgba(0.17, 0.18, 0.21, 0.98);
            cr.rectangle(0.0, 0.0, w, h);
            let _ = cr.fill();
            let pct = (vol.get() / 100.0).clamp(0.0, 1.0);
            if pct > 0.0 {
                let g = cairo::LinearGradient::new(0.0, h, 0.0, 0.0);
                g.add_color_stop_rgb(0.0, 0.06, 0.73, 0.51);
                g.add_color_stop_rgb(0.55, 0.92, 0.70, 0.03);
                g.add_color_stop_rgb(0.80, 0.96, 0.45, 0.04);
                g.add_color_stop_rgb(1.0, 0.94, 0.27, 0.27);
                let _ = cr.set_source(&g);
                cr.rectangle(0.0, h * (1.0 - pct), w, h * pct);
                let _ = cr.fill();
            }
            cr.set_source_rgba(0.55, 0.58, 0.64, 0.75);
            cr.set_line_width(1.0);
            cr.rectangle(0.5, 0.5, (w - 1.0).max(0.0), (h - 1.0).max(0.0));
            let _ = cr.stroke();
            let ty = (h * (1.0 - pct) - 4.0).clamp(0.0, (h - 8.0).max(0.0));
            cr.set_source_rgb(0.96, 0.96, 0.96);
            cr.rectangle(0.0, ty, w, 8.0);
            let _ = cr.fill();
            cr.set_source_rgb(0.09, 0.11, 0.14);
            cr.set_line_width(1.0);
            cr.rectangle(0.5, ty + 0.5, (w - 1.0).max(0.0), 7.0);
            let _ = cr.stroke();
        });
    }
    let apply = {
        let vol = vol.clone();
        let eng = engine.clone();
        Rc::new(move |y: f64, h: f64, w: &gtk::DrawingArea| {
            if h <= 1.0 {
                return;
            }
            let ratio = (1.0 - y / h).clamp(0.0, 1.0);
            let pct = (ratio * 100.0).round();
            vol.set(pct);
            if let Some(idx) = ch {
                eng.set_volume(idx, (pct / 100.0) as f32);
            }
            w.set_tooltip_text(Some(&format!("Volume: {:.0}% — clique e arraste para cima/baixo", pct)));
            w.queue_draw();
        })
    };
    {
        let apply = apply.clone();
        let w = f.clone();
        let click = gtk::GestureClick::new();
        click.set_button(1);
        click.connect_pressed(move |_, _, _, y| {
            let h = w.height() as f64;
            apply(y, h, &w);
        });
        f.add_controller(click);
    }
    {
        let apply_begin = apply.clone();
        let apply_move = apply;
        let start_y = Rc::new(Cell::new(0.0));
        let w1 = f.clone();
        let sy1 = start_y.clone();
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        drag.connect_drag_begin(move |_, _x, y| {
            sy1.set(y);
            apply_begin(y, w1.height() as f64, &w1);
        });
        let w2 = f.clone();
        drag.connect_drag_update(move |_, _ox, oy| {
            apply_move(start_y.get() + oy, w2.height() as f64, &w2);
        });
        f.add_controller(drag);
    }
    (f, vol)
}

fn meter_fader_pair(ui: &Ui, ch: Option<usize>, initial_vol: f64) -> (gtk::Box, Rc<Cell<f64>>) {
    let pair = boxed(H, 4, "meter-fader-pair");
    pair.set_tooltip_text(Some("Medidor de entrada 0–100% + fader de volume (clique e arraste)"));
    let engine = ui.audio_engine.clone();
    pair.append(&vu_meter(engine.clone(), ch));
    let (fader, vol) = v_fader(engine, ch, initial_vol);
    pair.append(&fader);
    (pair, vol)
}

/// Botão de controlo do canal (ToggleButton) com ícone + texto registados
/// no seletor global de exibição (Ícones + Textos / Só ícones / Só textos).
fn mixer_button(
    ui: &Ui,
    icon_name: &str,
    text: &str,
    tip: &str,
    class: &str,
) -> (gtk::ToggleButton, gtk::Image, gtk::Label) {
    let b = gtk::ToggleButton::new();
    b.add_css_class("ch-ctrl-btn");
    if !class.is_empty() {
        b.add_css_class(class);
    }
    let row = boxed(H, 6, "ch-btn-content");
    let img = gtk::Image::from_icon_name(icon_name);
    img.set_pixel_size(15);
    let lbl = label(text, "btn-text");
    row.append(&img);
    row.append(&lbl);
    b.set_child(Some(&row));
    b.set_tooltip_text(Some(tip));
    register_display_pair(ui, &img, &lbl);
    (b, img, lbl)
}

fn mixer_add_button(ui: &Ui) -> gtk::Button {
    let b = gtk::Button::new();
    b.add_css_class("mixer-add-btn");
    let row = boxed(H, 4, "ch-btn-content");
    let img = gtk::Image::from_icon_name("list-add-symbolic");
    img.set_pixel_size(14);
    let lbl = tr_label(ui, "+ Canal", "+ Channel", "btn-text");
    row.append(&img);
    row.append(&lbl);
    b.set_child(Some(&row));
    b.set_tooltip_text(Some(tr_text(ui, "Adicionar canal ao mixer", "Add channel to mixer")));
    register_display_pair(ui, &img, &lbl);
    b
}

fn channel_audio_fx_indices(ch_idx: Option<usize>) -> Vec<usize> {
    (0..audio::FX_COUNT)
        .filter(|&fx| ch_idx == Some(2) || !audio::EFFECTS[fx].master_only)
        .collect()
}

fn add_channel(
    ui: &Ui,
    cols: &gtk::Box,
    name: &str,
    sub: &str,
    initial_fx: &[usize],
    ch_idx: Option<usize>,
    initial_vol: f64,
) {
    let strip = boxed(V, 6, "strip");
    strip.set_width_request(240);
    let head = boxed(H, 4, "");
    let title = label(name, "title");
    title.set_hexpand(true);
    head.append(&title);
    let copy = icon("edit-copy-symbolic", "Copiar canal");
    // Efeitos disponíveis neste canal: o Limiter é exclusivo do Master.
    let fx_indices: Vec<usize> = channel_audio_fx_indices(ch_idx);
    let initial_active: Vec<usize> = if let Some(ch) = ch_idx {
        fx_indices
            .iter()
            .copied()
            .filter(|&fx| !ui.audio_engine.is_bypassed(ch, fx))
            .collect()
    } else {
        initial_fx
            .iter()
            .copied()
            .filter(|fx| fx_indices.contains(fx))
            .collect()
    };
    let active_fx = Rc::new(RefCell::new(initial_active));
    let (pair, vol) = meter_fader_pair(ui, ch_idx, initial_vol);
    let dup_fn: Rc<dyn Fn()> = {
        let (c, n, s, active_c, u, v) = (
            cols.clone(),
            name.to_string(),
            sub.to_string(),
            active_fx.clone(),
            ui.clone(),
            vol.clone(),
        );
        Rc::new(move || {
            let fx_now: Vec<usize> = active_c.borrow().clone();
            add_channel(&u, &c, &n, &s, &fx_now, None, v.get());
        })
    };
    {
        let f = dup_fn.clone();
        copy.connect_clicked(move |_| f());
    }
    let del = icon("user-trash-symbolic", "Excluir canal");
    let del_fn: Rc<dyn Fn()> = {
        let (c, st) = (cols.clone(), strip.clone());
        Rc::new(move || { c.remove(&st); })
    };
    {
        let f = del_fn.clone();
        del.connect_clicked(move |_| f());
    }
    head.append(&copy);
    head.append(&del);
    strip.append(&head);
    strip.append(&label(sub, "dim"));
    let body = boxed(H, 10, "");
    body.set_vexpand(true);
    body.append(&pair);
    let chips = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .max_children_per_line(2)
        .column_spacing(4)
        .row_spacing(4)
        .hexpand(true)
        .valign(gtk::Align::Start)
        .build();

    // Botão Som / Mudo: silencia o canal em tempo real na engine.
    {
        let eng = ui.audio_engine.clone();
        let initial_muted = ch_idx.map(|i| eng.is_muted(i)).unwrap_or(false);
        let (btn, ic, lbl) = mixer_button(
            ui,
            if initial_muted { "audio-volume-muted-symbolic" } else { "audio-volume-high-symbolic" },
            if initial_muted { "Mudo" } else { "Som" },
            "Ativar/Desativar Som",
            "mute-toggle",
        );
        let eng2 = eng.clone();
        btn.connect_toggled(move |b| {
            let muted = b.is_active();
            ic.set_icon_name(Some(if muted { "audio-volume-muted-symbolic" } else { "audio-volume-high-symbolic" }));
            lbl.set_text(if muted { "Mudo" } else { "Som" });
            b.set_tooltip_text(Some(if muted {
                "Canal silenciado — clique para reativar o som"
            } else {
                "Silenciar canal (Mudo)"
            }));
            if let Some(idx) = ch_idx {
                eng2.set_muted(idx, muted);
            }
        });
        if initial_muted {
            btn.set_active(true);
        }
        chips.insert(&btn, -1);
    }

    // Botão Monitorar (ouve o canal em tempo real / libera o barramento no Master).
    {
        let mon_tip = match ch_idx {
            Some(0) | Some(1) => "Permite ouvir este canal em tempo real na saída de monitoramento (os medidores funcionam sempre, mesmo desligado)",
            Some(2) => "Ativa o barramento de monitoramento; o som só sai pelos canais Mic/Aux ou Desktop com Monitorar ligado",
            _ => "Monitoramento do canal",
        };
        let (b, _ic, _lbl) = mixer_button(ui, "audio-headphones-symbolic", "Monitorar", mon_tip, "");
        if name == "Master" {
            b.add_css_class("monitor");
        }
        if let Some(idx) = ch_idx {
            b.add_css_class("monitor-toggle");
            b.set_active(ui.audio_engine.is_monitor(idx));
            let eng = ui.audio_engine.clone();
            let ui_mon = ui.clone();
            b.connect_toggled(move |btn| {
                let active = btn.is_active();
                // Mic/Aux e Desktop são fontes reais de escuta: ligar o
                // monitoramento inicia a captura/playback se a engine ainda
                // não estiver em modo real (substitui também o tom de teste).
                if active && (idx == 0 || idx == 1) && eng.mode() != audio::EngineMode::Real {
                    let backend = audio_backend_for_settings(&ui_mon.settings.borrow().audio);
                    if let Err(e) = eng.start_real(&backend) {
                        eng.set_monitor(idx, false);
                        btn.set_active(false);
                        info_dialog(
                            &ui_mon,
                            "Monitoramento em tempo real",
                            &format!(
                                "Não foi possível iniciar a captura/saída de áudio.\n\n{}\n\nVerifique se o servidor de áudio (PipeWire/PulseAudio) está ativo e se os utilitários parec e pacat estão instalados.",
                                e
                            ),
                        );
                        return;
                    }
                }
                // O gate de monitoramento decide se o som chega à saída. A
                // captura continua ativa quando Monitorar é desligado para os
                // medidores continuarem a indicar entrada de som.
                eng.set_monitor(idx, active);
            });
        }
        chips.insert(&b, -1);
    }

    // Botão Estéreo / Mono: clicar alterna entre Estéreo e Mono (com fold-down real).
    {
        let eng = ui.audio_engine.clone();
        let initial_mono = ch_idx.map(|i| eng.is_mono(i)).unwrap_or(false);
        let (btn, ic, lbl) = mixer_button(
            ui,
            if initial_mono { "audio-speakers-symbolic" } else { "view-dual-symbolic" },
            if initial_mono { "Mono" } else { "Estéreo" },
            "Alternar Estéreo / Mono",
            "stereo-toggle",
        );
        let eng2 = eng.clone();
        btn.connect_toggled(move |b| {
            let mono = b.is_active();
            ic.set_icon_name(Some(if mono { "audio-speakers-symbolic" } else { "view-dual-symbolic" }));
            lbl.set_text(if mono { "Mono" } else { "Estéreo" });
            b.set_tooltip_text(Some(if mono {
                "Mono ativo — clique para voltar a Estéreo"
            } else {
                "Estéreo — clique para mudar para Mono"
            }));
            if let Some(idx) = ch_idx {
                eng2.set_mono(idx, mono);
            }
        });
        if initial_mono {
            btn.set_active(true);
        }
        chips.insert(&btn, -1);
    }

    {
        let (route_btn, _ic, _lbl) = mixer_button(
            ui,
            "network-transmit-receive-symbolic",
            "Roteadores",
            "Roteadores de Efeitos do canal",
            "",
        );
        chips.insert(&route_btn, -1);
    }
    let (fx_btn, _fx_ic, _fx_lbl) = mixer_button(
        ui,
        "applications-science-symbolic",
        "FX",
        "Mostrar/ocultar efeitos FX do canal",
        "",
    );
    chips.insert(&fx_btn, -1);

    // Coluna direita: botões de controlo (Som / Monitorar / Estéreo /
    // Roteadores / FX) com o painel FX imediatamente abaixo deles — assim o
    // combo box não fica por baixo dos gráficos do medidor/fader.
    let ctrl_col = boxed(V, 4, "mixer-ctrl-col");
    ctrl_col.set_hexpand(true);
    ctrl_col.set_valign(gtk::Align::Start);
    ctrl_col.append(&chips);
    body.append(&ctrl_col);
    strip.append(&body);

    // Painel FX do canal: combo box para aplicar efeitos (Ganho, Redução de
    // Ruído, EQ, Compressor, Chorus, Reverb, Plate, Limiter no Master) e
    // chips dos efeitos ativos (clique para ativar/desativar/Bypass).
    let fx_panel = boxed(V, 4, "fx-panel");
    let fx_row = boxed(H, 4, "fx-combo-row");
    let lang_pt = ui.settings.borrow().language_pt;
    let mut fx_items: Vec<String> = Vec::with_capacity(fx_indices.len() + 1);
    fx_items.push(tr_text(ui, "Adicionar efeito…", "Add effect…").to_string());
    for &fx in &fx_indices {
        let spec = &audio::EFFECTS[fx];
        fx_items.push((if lang_pt { spec.name_pt } else { spec.name_en }).to_string());
    }
    let fx_refs: Vec<&str> = fx_items.iter().map(String::as_str).collect();
    let fx_combo = gtk::DropDown::from_strings(&fx_refs);
    fx_combo.set_hexpand(true);
    fx_combo.add_css_class("fx-combo");
    fx_combo.set_tooltip_text(Some(tr_text(
        ui,
        "Escolha um efeito para aplicar ao canal",
        "Choose an effect to apply to the channel",
    )));
    fx_row.append(&fx_combo);
    let fx_edit = gtk::Button::from_icon_name("document-edit-symbolic");
    fx_edit.add_css_class("flat");
    fx_edit.add_css_class("fx-edit-btn");
    fx_edit.set_tooltip_text(Some(tr_text(
        ui,
        "Abrir editor de efeitos (Configuração de Áudio → Efeitos DSP)",
        "Open effects editor (Audio Configuration → Effects DSP)",
    )));
    fx_row.append(&fx_edit);
    fx_panel.append(&fx_row);

    let fx_chips = gtk::FlowBox::builder()
        .selection_mode(gtk::SelectionMode::None)
        .max_children_per_line(2)
        .column_spacing(4)
        .row_spacing(4)
        .hexpand(true)
        .valign(gtk::Align::Start)
        .build();
    fx_panel.append(&fx_chips);

    let chip_map: Rc<RefCell<HashMap<usize, gtk::ToggleButton>>> = Rc::new(RefCell::new(HashMap::new()));
    let fx_syncing = Rc::new(Cell::new(false));
    for &fx in &fx_indices {
        let spec = &audio::EFFECTS[fx];
        let fx_label = if lang_pt { spec.name_pt } else { spec.name_en };
        let (b, _ic, _lbl) = mixer_button(
            ui,
            "applications-science-symbolic",
            fx_label,
            &format!("{} — clique para ativar/desativar (Bypass)", fx_label),
            "fx-chip-btn",
        );
        let is_on = active_fx.borrow().contains(&fx);
        if is_on {
            b.set_active(true);
        }
        b.set_visible(is_on);
        {
            let active_c = active_fx.clone();
            let ui_c = ui.clone();
            let ch_opt = ch_idx;
            let syncing_c = fx_syncing.clone();
            b.connect_toggled(move |btn| {
                // Atualização programática (troca de cena / aplicar definições):
                // o estado já foi sincronizado pela closure do canal.
                if syncing_c.get() {
                    return;
                }
                let on = btn.is_active();
                btn.set_visible(on);
                {
                    let mut list = active_c.borrow_mut();
                    if on {
                        if !list.contains(&fx) {
                            list.push(fx);
                        }
                    } else {
                        list.retain(|&x| x != fx);
                    }
                }
                if let Some(ch) = ch_opt {
                    set_channel_fx_enabled(&ui_c, ch, fx, on);
                }
            });
        }
        chip_map.borrow_mut().insert(fx, b.clone());
        fx_chips.insert(&b, -1);
    }
    // Regista a sincronização dos chips deste canal com a engine de áudio
    // (cada cena tem os seus próprios efeitos de áudio).
    if let Some(ch) = ch_idx {
        let active_c = active_fx.clone();
        let map = chip_map.clone();
        let eng = ui.audio_engine.clone();
        let indices = fx_indices.clone();
        let syncing_c = fx_syncing.clone();
        ui.audio_fx_sync.borrow_mut().push(Rc::new(move || {
            let active: Vec<usize> = indices
                .iter()
                .copied()
                .filter(|&fx| !eng.is_bypassed(ch, fx))
                .collect();
            *active_c.borrow_mut() = active.clone();
            let buttons: Vec<(usize, gtk::ToggleButton)> = map
                .borrow()
                .iter()
                .map(|(&fx, b)| (fx, b.clone()))
                .collect();
            syncing_c.set(true);
            for (fx, b) in buttons {
                let on = active.contains(&fx);
                b.set_visible(on);
                if b.is_active() != on {
                    b.set_active(on);
                }
            }
            syncing_c.set(false);
        }));
    }
    {
        let chip_map_c = chip_map.clone();
        let indices = fx_indices.clone();
        let resetting = Rc::new(Cell::new(false));
        fx_combo.connect_selected_notify(move |d| {
            if resetting.get() {
                return;
            }
            let sel = d.selected() as usize;
            if sel == 0 || sel > indices.len() {
                return;
            }
            let fx = indices[sel - 1];
            if let Some(btn) = chip_map_c.borrow().get(&fx).cloned() {
                btn.set_visible(true);
                if !btn.is_active() {
                    btn.set_active(true);
                }
            }
            resetting.set(true);
            d.set_selected(0);
            resetting.set(false);
        });
    }
    {
        let active_c = active_fx.clone();
        let indices = fx_indices.clone();
        let ui_c = ui.clone();
        fx_edit.connect_clicked(move |_| {
            if let Some(ch) = ch_idx {
                let fx = active_c
                    .borrow()
                    .first()
                    .copied()
                    .or_else(|| indices.first().copied())
                    .unwrap_or(0);
                audio_ui::open_audio_config_fx(&ui_c, ch, fx);
            } else {
                info_dialog(&ui_c, "Efeitos FX", "Este canal não está ligado à engine de áudio.");
            }
        });
    }
    // Painel FX começa recolhido; clicar em FX expande-o logo abaixo dos
    // botões (Som / Monitorar / Estéreo / Roteadores / FX).
    fx_btn.set_active(false);
    fx_panel.set_visible(false);
    {
        let panel = fx_panel.clone();
        fx_btn.connect_toggled(move |b| panel.set_visible(b.is_active()));
    }
    ctrl_col.append(&fx_panel);

    // Menu de contexto do canal (botão direito): os efeitos de áudio só
    // aparecem nos canais ligados à engine (Mic/Aux, Desktop e Master).
    let rc = gtk::GestureClick::new();
    rc.set_button(3);
    {
        let (st, dup, del) = (strip.clone(), dup_fn.clone(), del_fn.clone());
        let ui_ctx = ui.clone();
        let fx_indices_ctx = fx_indices.clone();
        let active_fx_ctx = active_fx.clone();
        rc.connect_pressed(move |_, _, x, y| {
            let mut items: Vec<CtxItem> = Vec::new();
            if let Some(ch) = ch_idx {
                let pt = ui_ctx.settings.borrow().language_pt;
                for &fx in &fx_indices_ctx {
                    let spec = &audio::EFFECTS[fx];
                    let fx_name = if pt { spec.name_pt } else { spec.name_en };
                    let active = !ui_ctx.audio_engine.is_bypassed(ch, fx);
                    let ui_t = ui_ctx.clone();
                    items.push(CtxItem::Action(
                        format!("{}Efeito: {}", if active { "✓ " } else { "• " }, fx_name),
                        Rc::new(move || {
                            let enable = ui_t.audio_engine.is_bypassed(ch, fx);
                            set_channel_fx_enabled(&ui_t, ch, fx, enable);
                            ui_t.sync_audio_fx_controls();
                        }),
                    ));
                }
                items.push(CtxItem::Sep);
                {
                    let ui_e = ui_ctx.clone();
                    let fx_default = active_fx_ctx
                        .borrow()
                        .first()
                        .copied()
                        .or_else(|| fx_indices_ctx.first().copied())
                        .unwrap_or(0);
                    items.push(CtxItem::Action(
                        tr_text(&ui_ctx, "Abrir editor de efeitos (DSP)...", "Open effects editor (DSP)...").to_string(),
                        Rc::new(move || audio_ui::open_audio_config_fx(&ui_e, ch, fx_default)),
                    ));
                }
                items.push(CtxItem::Sep);
            }
            let (d1, d2) = (dup.clone(), del.clone());
            items.push(CtxItem::Action("Duplicar canal".to_string(), Rc::new(move || d1())));
            items.push(CtxItem::Action("Excluir canal".to_string(), Rc::new(move || d2())));
            show_ctx(&st, x, y, items);
        });
    }
    strip.add_controller(rc);
    cols.append(&strip);
}

fn audio_backend_for_settings(cfg: &AudioSettings) -> audio::BackendConfig {
    audio::BackendConfig {
        input_device: cfg.selected_device_id.clone(),
        desktop_device: "@DEFAULT_MONITOR@".into(),
        output_device: cfg.selected_output_id.clone(),
    }
}

/// Garante a captura ativa (parec/pacat) para os medidores do mixer mesmo sem
/// o botão "Monitorar" ligado. Os gates de monitoramento continuam fechados
/// por defeito, pelo que os medidores sobem mas nada é enviado às saídas.
fn ensure_audio_metering_engine(ui: &Ui) -> Result<(), String> {
    if ui.audio_engine.mode() != audio::EngineMode::Stopped {
        return Ok(());
    }
    let backend = audio_backend_for_settings(&ui.settings.borrow().audio);
    ui.audio_engine.start_real(&backend)
}

fn mixer(ui: &Ui) -> gtk::Box {
    let dock = boxed(V, 6, "panel");
    let head = boxed(H, 6, "");
    head.append(&gtk::Image::from_icon_name("preferences-other-symbolic"));
    head.append(&tr_label(ui, "Mixer de Áudio", "Audio Mixer", "title"));
    let hint = tr_label(
        ui,
        "(Scroll: Altura | Shift+Scroll: Largura | ALT+Scroll: Proporcional)",
        "(Scroll: Height | Shift+Scroll: Width | ALT+Scroll: Proportional)",
        "dim",
    );
    hint.set_ellipsize(gtk::pango::EllipsizeMode::End);
    head.append(&hint);
    head.append(&spacer());
    let cols = boxed(H, 8, "");
    let add = mixer_add_button(ui);
    let add_ui = ui.clone();
    let c = cols.clone();
    add.connect_clicked(move |_| add_channel(&add_ui, &c, "Novo canal", "Sem fonte", &[], None, 100.0));
    head.append(&add);
    attach_panel_controls(ui, &dock, &head, PanelKind::Mixer);
    dock.append(&head);
    // Estado inicial do mixer: Master libera o barramento; Mic e Desktop começam
    // sem monitoramento (evita realimentação do microfone em caixas abertas).
    ui.audio_engine.set_monitor(0, false);
    ui.audio_engine.set_monitor(1, false);
    ui.audio_engine.set_monitor(2, true);
    add_channel(ui, &cols, "Mic/Aux", "Microfone do sistema", &[0, 1, 3], Some(0), 85.0);
    add_channel(ui, &cols, "Desktop", "Audio do sistema (monitor)", &[0, 2], Some(1), 78.0);
    add_channel(ui, &cols, "Master", "Saída Principal (48kHz)", &[0, 7], Some(2), 95.0);
    dock.append(&gtk::ScrolledWindow::builder().child(&cols).vexpand(true).build());

    // Scroll no cabeçalho: altura, largura (Shift) ou ambos (Alt)
    let wheel = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::BOTH_AXES);
    let d = dock.clone();
    let cols_wheel = cols.clone();
    let width = Cell::new(240);
    wheel.connect_scroll(move |ctl, dx, dy| {
        let step = if (if dy != 0.0 { dy } else { dx }) < 0.0 { 20 } else { -20 };
        let mods = ctl.current_event_state();
        let alt = mods.contains(gdk::ModifierType::ALT_MASK);
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        if alt || shift {
            width.set((width.get() + step).clamp(200, 420));
            for s in std::iter::successors(cols_wheel.first_child(), |w| w.next_sibling()) {
                s.set_width_request(width.get());
            }
        }
        if alt || !shift {
            if let Some(p) = d.parent().and_downcast::<gtk::Paned>() {
                p.set_position(p.position() - step);
            }
        }
        glib::Propagation::Stop
    });
    head.add_controller(wheel);
    // Menu de contexto no fundo do mixer
    let rc = gtk::GestureClick::new();
    rc.set_button(3);
    {
        let (d, cols, u) = (dock.clone(), cols.clone(), ui.clone());
        rc.connect_pressed(move |_, _, x, y| {
            let c = cols.clone();
            let d1 = d.clone();
            let d2 = d.clone();
            let u2 = u.clone();
            show_ctx(&d1, x, y, vec![
                CtxItem::Action("Adicionar canal".to_string(), Rc::new(move || add_channel(&u2, &c, "Novo canal", "Sem fonte", &[], None, 100.0))),
                CtxItem::Action("Ocultar mixer".to_string(), Rc::new(move || d2.set_visible(false))),
            ]);
        });
    }
    dock.add_controller(rc);
    dock
}


// ---------------------------------------------------------------------------
// Atalhos de teclado
// ---------------------------------------------------------------------------

// Antes de ocultar ou remover um campo que detém o foco (ou um filho interno,
// como o GtkText de um GtkEntry), limpa o foco da janela enquanto o widget
// ainda existe. Sem isso o GtkWindow mantém um ponteiro pendente para o widget
// destruído e o próximo grab_focus entra em loop de avisos GTK e trava a UI.
fn clear_focus_if_inside(widget: &gtk::Widget) {
    let Some(win) = widget.root().and_downcast::<gtk::Window>() else { return; };
    let Some(focus) = gtk::prelude::GtkWindowExt::focus(&win) else { return; };
    if focus == *widget || focus.is_ancestor(widget) {
        gtk::prelude::GtkWindowExt::set_focus(&win, None::<&gtk::Widget>);
    }
}

// true quando o foco está em um campo de texto (edição inline, prompts etc.):
// nesse caso os atalhos globais não devem interceptar as teclas.
fn focus_is_editable(window: &gtk::ApplicationWindow) -> bool {
    let mut cur = gtk::prelude::GtkWindowExt::focus(window);
    while let Some(w) = cur {
        if w.is::<gtk::Entry>() || w.is::<gtk::TextView>() || w.is::<gtk::SpinButton>() {
            return true;
        }
        cur = w.parent();
    }
    false
}

// Nome canônico da tecla (ex.: "F2", "Delete", "Left", "Ç", "Z", "[").
fn key_token(keyval: gdk::Key) -> String {
    if let Some(c) = keyval.to_unicode() {
        if !c.is_control() {
            let up: String = c.to_uppercase().collect();
            if !up.is_empty() { return up; }
        }
    }
    keyval.name().map(|n| n.to_string()).unwrap_or_default()
}

// Converte o rótulo exibido no menu ("CTRL + Shift + Z") no mesmo formato
// gerado por event_combo ("CTRL+SHIFT+Z").
fn normalize_shortcut(label: &str) -> Option<String> {
    let up = label.trim().to_uppercase();
    if up.contains('/') || up.contains("DUPLO") || up.contains("CLIQUE") { return None; }
    let parts: Vec<&str> = up.split('+').map(|p| p.trim()).filter(|p| !p.is_empty()).collect();
    if parts.is_empty() { return None; }
    let mut mods: Vec<&str> = Vec::new();
    let mut key: Option<String> = None;
    for (i, p) in parts.iter().enumerate() {
        let last = i + 1 == parts.len();
        let m = match *p {
            "CTRL" | "CONTROL" => Some("CTRL"),
            "SHIFT" => Some("SHIFT"),
            "ALT" => Some("ALT"),
            _ => None,
        };
        if let Some(m) = m {
            if last { return None; }
            mods.push(m);
        } else if last {
            key = Some((*p).to_string());
        } else {
            return None;
        }
    }
    let key = key?;
    if mods.is_empty() { Some(key) } else { Some(format!("{}+{}", mods.join("+"), key)) }
}

fn event_combo(keyval: gdk::Key, state: gdk::ModifierType) -> String {
    let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK) || state.contains(gdk::ModifierType::META_MASK);
    let shift = state.contains(gdk::ModifierType::SHIFT_MASK);
    let alt = state.contains(gdk::ModifierType::ALT_MASK);
    let mut mods: Vec<&str> = Vec::new();
    if ctrl { mods.push("CTRL"); }
    if shift { mods.push("SHIFT"); }
    if alt { mods.push("ALT"); }
    let key = key_token(keyval);
    if mods.is_empty() { key } else { format!("{}+{}", mods.join("+"), key) }
}

fn confirm_delete_dialog(ui: &Ui, ids: Vec<u64>, permanent: bool) {
    if ids.is_empty() { return; }
    let names: Vec<String> = {
        let st = ui.state.borrow();
        st.objects.iter().filter(|o| ids.contains(&o.id)).map(|o| o.name.clone()).collect()
    };
    if names.is_empty() { return; }
    let count = names.len();
    let subject = if count > 1 {
        format!("as {} camadas selecionadas", count)
    } else {
        format!("a camada \"{}\"", names[0])
    };
    let title = if permanent { "Exclusão Permanente" } else { "Confirmar Exclusão" };
    let body = if permanent {
        format!("Deseja excluir permanentemente?\n\nItem: {}.\nEsta ação não poderá ser recuperada no Desfazer nem em CTRL + Z / CTRL + SHIFT + Z.", subject)
    } else {
        format!("Deseja excluir {}?", subject)
    };
    let win = gtk::Window::builder().title(title).modal(true).default_width(430).build();
    let root = boxed(V, 10, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(14); root.set_margin_bottom(14); root.set_margin_start(14); root.set_margin_end(14);
    root.append(&label(title, "title"));
    let msg = label(&body, "");
    msg.set_wrap(true);
    msg.set_xalign(0.0);
    msg.set_max_width_chars(58);
    root.append(&msg);
    let row = boxed(H, 8, "");
    row.set_halign(gtk::Align::End);
    let cancel = button("Cancelar", "");
    let ok = button(if permanent { "Sim" } else { "Excluir" }, "accent");
    row.append(&cancel);
    row.append(&ok);
    root.append(&row);
    {
        let w = win.clone();
        cancel.connect_clicked(move |_| w.close());
    }
    {
        let (ui2, w) = (ui.clone(), win.clone());
        ok.connect_clicked(move |_| {
            w.close();
            ui2.delete_ids(&ids, permanent);
        });
    }
    win.set_child(Some(&root));
    win.set_default_widget(Some(&ok));
    keep_window(ui, win.clone());
    esc_closes(&win);
    win.present();
    let ok2 = ok.clone();
    glib::idle_add_local_once(move || { let _ = ok2.grab_focus(); });
}

// ---------------------------------------------------------------------------
// main
// ---------------------------------------------------------------------------

fn main() -> glib::ExitCode {    let app = gtk::Application::builder().application_id("br.livecore.Studio").build();
    app.connect_activate(|app| {
        let css = gtk::CssProvider::new();
        if let Some(display) = gdk::Display::default() {
            gtk::style_context_add_provider_for_display(&display, &css, gtk::STYLE_PROVIDER_PRIORITY_USER);
        }
        let settings = load_settings();
        theme(&css, &settings);

        let area = gtk::DrawingArea::builder().hexpand(true).vexpand(true).build();
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&area));
        let layers = boxed(V, 6, "");
        let state = Rc::new(RefCell::new(AppState::default()));
        {
            let mut st = state.borrow_mut();
            st.dark = settings.dark;
            st.accent = settings.accent_rgb();
        }
        let lang_pt = settings.language_pt;
        let stage_scroll_h = gtk::Adjustment::new(0.0, 0.0, 1.0, 20.0, 100.0, 1.0);
        let stage_scroll_v = gtk::Adjustment::new(0.0, 0.0, 1.0, 20.0, 100.0, 1.0);
        let ui = Ui {
            state,
            area,
            overlay,
            layers,
            cards: Rc::new(RefCell::new(HashMap::new())),
            titles: Rc::new(RefCell::new(HashMap::new())),
            card_starts: Rc::new(RefCell::new(HashMap::new())),
            card_finishes: Rc::new(RefCell::new(HashMap::new())),
            editor: Rc::new(RefCell::new(None)),
            extra_windows: Rc::new(RefCell::new(Vec::new())),
            view: Rc::new(RefCell::new(View::default())),
            zoom_label: Rc::new(RefCell::new(None)),
            css: Rc::new(css),
            settings: Rc::new(RefCell::new(settings)),
            controls: Rc::new(RefCell::new(None)),
            settings_dialog: Rc::new(RefCell::new(None)),
            live_settings_dialog: Rc::new(RefCell::new(None)),
            stream_key_dialog: Rc::new(RefCell::new(None)),
            record_settings_dialog: Rc::new(RefCell::new(None)),
            chat_dialog: Rc::new(RefCell::new(None)),
            media: MediaState::default(),
            engine: engine::EngineState::default(),
            stage_controls: Rc::new(RefCell::new(None)),
            stage_frame: Rc::new(RefCell::new(None)),
            welcome_dialog: Rc::new(RefCell::new(None)),
            audio_config_dialog: Rc::new(RefCell::new(None)),
            audio_engine: audio::EngineHandle::new(),
            panels: Rc::new(RefCell::new(None)),
            i18n: Rc::new(RefCell::new(Vec::new())),
            i18n_lang_pt: Rc::new(Cell::new(lang_pt)),
            syncing: Rc::new(Cell::new(false)),
            display_pairs: Rc::new(RefCell::new(Vec::new())),
            filters_open: Rc::new(RefCell::new(HashSet::new())),
            filter_views: Rc::new(RefCell::new(HashMap::new())),
            fx_window: Rc::new(RefCell::new(None)),
            layer_fx_shared: Rc::new(RefCell::new(HashMap::new())),
            stage_scroll_h,
            stage_scroll_v,
            stage_scroll_bars: Rc::new(RefCell::new(None)),
            scroll_syncing: Rc::new(Cell::new(false)),
            pointer: Rc::new(RefCell::new(None)),
            mods: Rc::new(Cell::new(gdk::ModifierType::empty())),
            capture: capture::CaptureHub::new(),
            capture_dialog: Rc::new(RefCell::new(None)),
            capture_bindings: Rc::new(RefCell::new(HashMap::new())),
            capture_surfaces: Rc::new(RefCell::new(HashMap::new())),
            capture_last_serial: Rc::new(Cell::new(0)),
            capture_sources_busy: Rc::new(Cell::new(false)),
            capture_info: Rc::new(RefCell::new(None)),
            capture_window_active: Rc::new(Cell::new(true)),
            capture_pending: Rc::new(RefCell::new(HashSet::new())),
            camera_retry_after: Rc::new(RefCell::new(HashMap::new())),
            scene_saved: Rc::new(RefCell::new(String::new())),
            scenes: Rc::new(RefCell::new(default_scene_store(lang_pt, &AudioFxState::default()))),
            scene_bar_box: Rc::new(RefCell::new(None)),
            scene_bar_syncing: Rc::new(Cell::new(false)),
            audio_fx_sync: Rc::new(RefCell::new(Vec::new())),
        };
        ui.capture.configure_environment(&ui.settings.borrow().capture);

        // Estado dos efeitos persistido: carrega no motor antes da primeira janela de áudio.
        {
            let fx = ui.settings.borrow().audio.fx.clone();
            apply_audio_fx(&ui.audio_engine, &fx);
        }

        // Restaura todas as cenas independentes (formato v2; migra v1 para a
        // Cena 1). Na primeira execução cria Cena 1 + Cena 2 e a camada inicial.
        if !load_saved_scenes(&ui) {
            let (fx, pt) = {
                let s = ui.settings.borrow();
                (s.audio.fx.clone(), s.language_pt)
            };
            *ui.scenes.borrow_mut() = default_scene_store(pt, &fx);
            ui.new_object(Kind::Camera, "Webcam Principal", None, (0.69, 0.68, 0.28, 0.28));
        }

        let tools_panel_w = tools_panel(&ui);
        let dock = mixer(&ui);
        let layers_panel_w = layers_panel(&ui);
        *ui.panels.borrow_mut() = Some(Panels {
            tools: tools_panel_w.clone(),
            mixer: dock.clone(),
            layers: layers_panel_w.clone(),
        });
        let work = boxed(H, 0, "");
        work.append(&tools_panel_w);
        work.append(&stage(&ui));
        work.append(&layers_panel_w);
        let paned = gtk::Paned::builder().orientation(V).start_child(&work).end_child(&dock)
            .vexpand(true).position(500).shrink_start_child(false).shrink_end_child(false).build();
        let flags = MenuFlags::default();
        let (top_bar_w, top_controls) = top_bar(&ui, &dock, &tools_panel_w, &layers_panel_w, &flags);
        *ui.controls.borrow_mut() = Some(top_controls.clone());
        let scene_bar_w = scene_bar(&ui);
        let root = boxed(V, 0, "");
        root.add_css_class("lc-root");
        root.append(&top_bar_w);
        root.append(&scene_bar_w);
        root.append(&paned);
        let window = gtk::ApplicationWindow::builder().application(app).title("Livecore Studio")
            .default_width(1366).default_height(820).child(&root).build();

        // Atalhos anunciados nos menus (Alt+letra, Ctrl+E etc.), lidos dos
        // próprios itens dos menus para não divergirem dos rótulos exibidos.
        // Painel/Editar/Camadas têm tratamento direto abaixo.
        let mut shortcut_actions: Vec<(String, Rc<dyn Fn()>)> = Vec::new();
        for name in TOP_MENU_NAMES {
            if matches!(name, "Editar" | "Painel" | "Camadas") { continue; }
            for item in top_menu_items(name, &ui, &tools_panel_w, &dock, &layers_panel_w, &flags) {
                if let TopItem::Action { shortcut: Some(sc), action, .. } = item {
                    if let Some(canon) = normalize_shortcut(sc) {
                        if canon == "ALT+F4" || canon == "ALT+E" { continue; }
                        shortcut_actions.push((canon, action));
                    }
                }
            }
        }
        let shortcut_actions = Rc::new(shortcut_actions);

        // Atalhos globais (fase de captura, antes dos widgets focados).
        let key = gtk::EventControllerKey::new();
        key.set_propagation_phase(gtk::PropagationPhase::Capture);
        let ui_k = ui.clone();
        let ui_mods_k = ui.clone();
        let win_k = window.clone();
        let tools_k = tools_panel_w.clone();
        let layers_k = layers_panel_w.clone();
        let mixer_k = dock.clone();
        let ctrls_k = top_controls.clone();
        let shortcuts_k = shortcut_actions.clone();
        let mods_cell = ui_mods_k.mods.clone();
        key.connect_modifiers(move |_, state| {
            mods_cell.set(state);
            glib::Propagation::Proceed
        });
        key.connect_key_pressed(move |_, keyval, _, state| {
            use gdk::ModifierType as M;
            ui_k.mods.set(state);
            // ESC: cancela edições em andamento (inclusive com o foco no
            // campo de edição) e limpa a seleção.
            if keyval == gdk::Key::Escape || keyval.name().as_deref() == Some("Escape") {
                ui_k.cancel_all_edits();
                ui_k.clear_selection();
                return glib::Propagation::Stop;
            }
            if focus_is_editable(&win_k) {
                return glib::Propagation::Proceed;
            }
            let ctrl = state.contains(M::CONTROL_MASK) || state.contains(M::META_MASK);
            let shift = state.contains(M::SHIFT_MASK);
            let alt = state.contains(M::ALT_MASK);
            let tok = key_token(keyval);
            let lower = tok.to_lowercase();

            // Ctrl+Z / Ctrl+Shift+Z / Ctrl+Y / Ctrl+0
            if ctrl && !alt {
                match lower.as_str() {
                    "z" => {
                        if shift { ui_k.redo(); } else { ui_k.undo(); }
                        return glib::Propagation::Stop;
                    }
                    "y" if !shift => { ui_k.redo(); return glib::Propagation::Stop; }
                    "0" | "kp_0" => { ui_k.view_fit(); return glib::Propagation::Stop; }
                    _ => {}
                }
            }

            // Alt+...
            if alt && !ctrl {
                match lower.as_str() {
                    "f" => {
                        tools_k.set_visible(!tools_k.is_visible());
                        return glib::Propagation::Stop;
                    }
                    "y" => {
                        layers_k.set_visible(!layers_k.is_visible());
                        return glib::Propagation::Stop;
                    }
                    "m" => {
                        mixer_k.set_visible(!mixer_k.is_visible());
                        return glib::Propagation::Stop;
                    }
                    "e" => {
                        reset_layout_defaults(&ui_k, true);
                        info_dialog(
                            &ui_k,
                            tr_text(&ui_k, "Layout", "Layout"),
                            tr_text(&ui_k, "Layout padrão do sistema restaurado.", "System default layout restored."),
                        );
                        return glib::Propagation::Stop;
                    }
                    "h" => {
                        open_settings_window(&ui_k, SettingsFocus::Language);
                        return glib::Propagation::Stop;
                    }
                    "i" => {
                        let cur = ctrls_k.view.selected();
                        ctrls_k.view.set_selected((cur + 1) % 3);
                        return glib::Propagation::Stop;
                    }
                    "j" => {
                        open_settings_window(&ui_k, SettingsFocus::Scale);
                        return glib::Propagation::Stop;
                    }
                    "k" => {
                        open_settings_window(&ui_k, SettingsFocus::Accent);
                        return glib::Propagation::Stop;
                    }
                    "l" => {
                        open_settings_window(&ui_k, SettingsFocus::Font);
                        return glib::Propagation::Stop;
                    }
                    "u" => {
                        open_settings_window(&ui_k, SettingsFocus::Icon);
                        return glib::Propagation::Stop;
                    }
                    "ç" | "ccedilla" => {
                        let cur = ctrls_k.mode.selected();
                        ctrls_k.mode.set_selected(if cur == 0 { 1 } else { 0 });
                        return glib::Propagation::Stop;
                    }
                    "1" | "2" | "3" | "4" | "5" => {
                        if let Some(d) = lower.chars().next().and_then(|c| c.to_digit(10)) {
                            if ui_k.switch_scene((d - 1) as usize) {
                                return glib::Propagation::Stop;
                            }
                        }
                    }
                    _ => {}
                }
            }

            // F2: texto abre edição; demais camadas renomeiam inline.
            if lower == "f2" && !ctrl && !alt {
                let target = {
                    let st = ui_k.state.borrow();
                    st.objects.iter().rev().find(|o| st.selected.contains(&o.id)).cloned()
                };
                if let Some(obj) = target {
                    if obj.kind == Kind::Text {
                        ui_k.start_canvas_edit(obj.id);
                    } else {
                        if !layers_k.is_visible() { layers_k.set_visible(true); }
                        let start = ui_k.card_starts.borrow().get(&obj.id).cloned();
                        if let Some(f) = start { f(); }
                    }
                    return glib::Propagation::Stop;
                }
                return glib::Propagation::Proceed;
            }

            // Delete / Shift+Delete: confirma antes de excluir as camadas selecionadas.
            if matches!(lower.as_str(), "delete" | "kp_delete") && !ctrl && !alt {
                let ids: Vec<u64> = {
                    let st = ui_k.state.borrow();
                    st.objects.iter().filter(|o| st.selected.contains(&o.id)).map(|o| o.id).collect()
                };
                if ids.is_empty() { return glib::Propagation::Proceed; }
                confirm_delete_dialog(&ui_k, ids, shift);
                return glib::Propagation::Stop;
            }

            if !ctrl && !alt {
                // Setas: move a camada selecionada (Shift = passo maior).
                let dir = match lower.as_str() {
                    "left" => Some((-1.0_f64, 0.0_f64)),
                    "right" => Some((1.0, 0.0)),
                    "up" => Some((0.0, -1.0)),
                    "down" => Some((0.0, 1.0)),
                    _ => None,
                };
                if let Some((dx, dy)) = dir {
                    let has_sel = !ui_k.state.borrow().selected.is_empty();
                    if has_sel {
                        let aw = if ui_k.area.width() > 0 { ui_k.area.width() as f64 } else { 640.0 };
                        let ah = if ui_k.area.height() > 0 { ui_k.area.height() as f64 } else { 360.0 };
                        let step = if shift { 10.0 } else { 1.0 };
                        let dxn = dx * step / aw;
                        let dyn_ = dy * step / ah;
                        ui_k.push_undo();
                        {
                            let sel = ui_k.state.borrow().selected.clone();
                            let mut st = ui_k.state.borrow_mut();
                            for o in st.objects.iter_mut() {
                                if sel.contains(&o.id) {
                                    o.x = (o.x + dxn).clamp(0.0, (1.0 - o.w).max(0.0));
                                    o.y = (o.y + dyn_).clamp(0.0, (1.0 - o.h).max(0.0));
                                }
                            }
                        }
                        ui_k.refresh();
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }

                // [ / ] : reordena camadas; Shift+[ / Shift+] : topo / base.
                let is_left = matches!(lower.as_str(), "[" | "bracketleft" | "{" | "braceleft");
                let is_right = matches!(lower.as_str(), "]" | "bracketright" | "}" | "braceright");
                if is_left || is_right {
                    let target_id = {
                        let st = ui_k.state.borrow();
                        st.objects.iter().rev().find(|o| st.selected.contains(&o.id)).map(|o| o.id)
                    };
                    if let Some(id) = target_id {
                        let to_top = lower == "{" || lower == "braceleft" || (shift && is_left);
                        let to_bottom = lower == "}" || lower == "braceright" || (shift && is_right);
                        if to_top {
                            ui_k.bring_to_front(id);
                        } else if to_bottom {
                            ui_k.send_to_back(id);
                        } else if is_left {
                            ui_k.move_layer_up(id);
                        } else {
                            ui_k.move_layer_down(id);
                        }
                        return glib::Propagation::Stop;
                    }
                    return glib::Propagation::Proceed;
                }

                // + / − : zoom do palco (Ctrl+0 ajusta).
                if matches!(lower.as_str(), "+" | "=" | "plus" | "equal" | "kp_add") {
                    ui_k.zoom_step(0.1);
                    return glib::Propagation::Stop;
                }
                if matches!(lower.as_str(), "-" | "minus" | "kp_subtract") {
                    ui_k.zoom_step(-0.1);
                    return glib::Propagation::Stop;
                }
            }

            // Demais atalhos declarados nos menus (Alt+S, Alt+H, Ctrl+E etc.).
            if ctrl || alt {
                let combo = event_combo(keyval, state);
                if let Some((_, act)) = shortcuts_k.iter().find(|(k, _)| *k == combo) {
                    act();
                    return glib::Propagation::Stop;
                }
            }
            glib::Propagation::Proceed
        });
        window.add_controller(key);

        // Captura ao vivo: drena eventos/frames do auxiliar no laço GTK
        // (nunca na thread dos workers) e redesenha só quando há frame novo.
        {
            let ui_timer = ui.clone();
            glib::timeout_add_local(Duration::from_millis(16), move || {
                capture::poll(&ui_timer);
                glib::ControlFlow::Continue
            });
        }
        // Motor de gravação/transmissão: verifica fim de processos e reconexões.
        {
            let ui_engine = ui.clone();
            glib::timeout_add_local(Duration::from_millis(250), move || {
                engine::poll(&ui_engine);
                glib::ControlFlow::Continue
            });
        }
        // Compositor da cena: entrega quadros compostos ao motor de
        // gravação/transmissão (janela capturada + câmera sobreposta, etc.)
        // sem abrir Portal ScreenCast da tela inteira.
        {
            let ui_scene_frame = ui.clone();
            glib::timeout_add_local(Duration::from_millis(16), move || {
                engine::tick_scene(&ui_scene_frame);
                glib::ControlFlow::Continue
            });
        }
        // Autosave da cena (camadas/fontes/câmera guardada): grava em
        // segundo plano quando algo muda, e também ao fechar a janela.
        {
            let ui_scene = ui.clone();
            glib::timeout_add_local(Duration::from_millis(700), move || {
                save_scene_now(&ui_scene, false);
                glib::ControlFlow::Continue
            });
        }
        // Watcher de câmeras: reconecta automaticamente a última câmera
        // guardada quando o dispositivo V4L2 volta a existir (ex.: Camcore).
        {
            let ui_cam = ui.clone();
            glib::timeout_add_local(Duration::from_millis(900), move || {
                capture::poll_camera_reconnect(&ui_cam);
                glib::ControlFlow::Continue
            });
        }
        // Foco/minimização controlam a suspensão opcional do pipeline.
        {
            let ui_focus = ui.clone();
            ui.capture_window_active.set(window.is_active());
            window.connect_is_active_notify(move |w| {
                ui_focus.capture_window_active.set(w.is_active());
                capture::apply_capture_demand(&ui_focus);
            });
        }
        {
            let ui_close = ui.clone();
            let close_confirmed = Rc::new(Cell::new(false));
            let close_warn_open = Rc::new(Cell::new(false));
            let flag = close_confirmed.clone();
            let warn_open = close_warn_open.clone();
            window.connect_close_request(move |w| {
                if !flag.get() {
                    if warn_open.get() {
                        return glib::Propagation::Stop;
                    }
                    if should_warn_before_close(&ui_close) {
                        warn_open.set(true);
                        let flag2 = flag.clone();
                        let warn_open2 = warn_open.clone();
                        let w2 = w.clone();
                        let on_confirm: Rc<dyn Fn()> = Rc::new(move || {
                            warn_open2.set(false);
                            flag2.set(true);
                            let _ = w2.close();
                        });
                        let warn_open3 = warn_open.clone();
                        let on_dismiss: Rc<dyn Fn()> = Rc::new(move || {
                            warn_open3.set(false);
                        });
                        show_close_warning(&ui_close, on_confirm, on_dismiss);
                        return glib::Propagation::Stop;
                    }
                }
                save_scene_now(&ui_close, true);
                engine::shutdown(&ui_close);
                ui_close.capture.shutdown();
                sysopt::restore_rygel_on_exit();
                glib::Propagation::Proceed
            });
        }
        window.present();
        // O Rygel (DLNA/UPnP do GNOME) pode indexar discos inteiros e ocupar
        // vários GB; suspendê-lo enquanto o Livecore estiver aberto evita
        // que o OOM killer encerre o jogo durante a live/gravação.
        sysopt::pause_rygel_async();
        {
            let ui_welcome = ui.clone();
            glib::timeout_add_local_once(Duration::from_millis(180), move || {
                open_new_session_window(&ui_welcome, false);
            });
        }
        {
            // Medidores ativos desde o arranque: captura o microfone/Desktop
            // sem abrir os gates de monitoramento (não há som nas saídas).
            let ui_audio = ui.clone();
            glib::timeout_add_local_once(Duration::from_millis(320), move || {
                if let Err(e) = ensure_audio_metering_engine(&ui_audio) {
                    eprintln!("[audio] captura para medidores indisponível: {}", e);
                }
            });
        }
    });
    app.connect_shutdown(|_| sysopt::restore_rygel_on_exit());
    app.run()
}

#[cfg(test)]
mod tests {
    use super::*;

    // Os testes de persistência alteram XDG_CONFIG_HOME e partilham o mesmo caminho.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn scene_roundtrip_preserves_camera_device_geometry_and_fx() {
        let mut fx = fx_ui::LayerFxState::default();
        fx.values[0][0] = 12.5;
        fx.lut_path = "/tmp/look.cube".into();
        let objs = vec![SceneObject {
            id: 7,
            kind: Kind::Camera,
            name: "Camcore".into(),
            source: Some("Câmera ao vivo · 404×720 · 30 fps".into()),
            x: 0.1,
            y: 0.2,
            w: 0.3,
            h: 0.4,
            visible: false,
            mask: "rounded".into(),
            frame: "accent".into(),
            effects: vec!["LUT".into()],
            fx,
            capture_device: Some("/dev/video10".into()),
            capture_name: Some("Camcore Virtual Cam".into()),
        }];
        let value = scene_objects_to_json(&objs);
        let (got, next_id) = scene_objects_from_json(&value).expect("cena válida");
        assert_eq!(next_id, 8);
        assert_eq!(got.len(), 1);
        let o = &got[0];
        assert_eq!(o.id, 7);
        assert_eq!(o.kind, Kind::Camera);
        assert_eq!(o.name, "Camcore");
        assert_eq!(o.source.as_deref(), Some("Câmera ao vivo · 404×720 · 30 fps"));
        assert!((o.x - 0.1).abs() < 1e-9 && (o.y - 0.2).abs() < 1e-9);
        assert!((o.w - 0.3).abs() < 1e-9 && (o.h - 0.4).abs() < 1e-9);
        assert!(!o.visible);
        assert_eq!(o.mask, "rounded");
        assert_eq!(o.frame, "accent");
        assert_eq!(o.effects, vec!["LUT".to_string()]);
        assert_eq!(o.fx.values[0][0], 12.5);
        assert_eq!(o.fx.lut_path, "/tmp/look.cube");
        assert_eq!(o.capture_device.as_deref(), Some("/dev/video10"));
        assert_eq!(o.capture_name.as_deref(), Some("Camcore Virtual Cam"));
    }

    #[test]
    fn render_scene_snapshot_into_reuses_buffer_without_reallocating() {
        let snap = SceneRenderSnapshot {
            objects: Vec::new(),
            dark: true,
            accent: (0.2, 0.6, 1.0),
            captures: HashMap::new(),
        };
        let mut buf = vec![7u32; 32 * 18];
        let cap_before = buf.capacity();
        let ptr_before = buf.as_ptr();
        assert!(render_scene_snapshot_into(&snap, 32, 18, &mut buf));
        assert_eq!(buf.len(), 32 * 18);
        assert_eq!(buf.capacity(), cap_before);
        assert_eq!(buf.as_ptr(), ptr_before);
        assert!(render_scene_snapshot_into(&snap, 32, 18, &mut buf));
        assert_eq!(buf.capacity(), cap_before);
        assert_eq!(buf.as_ptr(), ptr_before);
    }

    #[test]
    fn render_scene_output_composes_window_capture_with_camera_overlay() {
        fn solid_surface(r: f64, g: f64, b: f64) -> capture::CaptureSurface {
            let mut data = vec![0u8; 8 * 8 * 4];
            for px in data.chunks_exact_mut(4) {
                px[0] = (b * 255.0) as u8;
                px[1] = (g * 255.0) as u8;
                px[2] = (r * 255.0) as u8;
                px[3] = 255;
            }
            capture::CaptureSurface {
                width: 8,
                height: 8,
                pixels: Arc::new(data),
                captured_at_ms: 0,
            }
        }
        let obj = |id: u64, kind: Kind, name: &str, x: f64, w: f64| SceneObject {
            id,
            kind,
            name: name.into(),
            source: Some("captura".into()),
            x,
            y: 0.0,
            w,
            h: 1.0,
            visible: true,
            mask: "none".into(),
            frame: "none".into(),
            effects: Vec::new(),
            fx: fx_ui::LayerFxState::default(),
            capture_device: None,
            capture_name: None,
        };
        let mut st = AppState::default();
        st.objects = vec![
            obj(1, Kind::Window, "CS2", 0.0, 1.0),
            obj(2, Kind::Camera, "Camcore", 0.5, 0.5),
        ];
        let mut caps = HashMap::new();
        caps.insert(1, solid_surface(1.0, 0.0, 0.0)); // janela: vermelho
        caps.insert(2, solid_surface(0.0, 0.0, 1.0)); // câmera: azul, por cima
        let (w, h) = (160u32, 90u32);
        let buf = render_scene_output(&st, &caps, w, h).expect("frame composto");
        assert_eq!(buf.len(), (w * h) as usize);
        let px = |x: u32, y: u32| -> (u8, u8, u8) {
            let [b, g, r, _] = buf[(y * w + x) as usize].to_ne_bytes();
            (r, g, b) // R, G, B
        };
        let (r, g, b) = px(40, 45);
        assert!(r > 200 && g < 40 && b < 40, "janela deveria ser vermelha: {:?}", (r, g, b));
        let (r, g, b) = px(120, 45);
        assert!(b > 200 && g < 40 && r < 40, "câmera deveria sobrepor em azul: {:?}", (r, g, b));
    }

    #[test]
    fn scene_json_assigns_unique_ids_and_defaults_unknown_kinds() {
        let v: serde_json::Value = serde_json::from_str(
            r#"{"version":1,"objects":[{"id":4,"kind":"camera","name":"A"},{"id":4,"kind":"mystery","name":"B"}]}"#,
        )
        .unwrap();
        let (got, next_id) = scene_objects_from_json(&v).unwrap();
        assert_eq!(got.len(), 2);
        assert_ne!(got[0].id, got[1].id);
        assert_eq!(got[1].kind, Kind::Generic);
        assert!(next_id > got[1].id);
    }

    fn scene_test_object(id: u64, kind: Kind, name: &str, x: f64) -> SceneObject {
        SceneObject {
            id,
            kind,
            name: name.into(),
            source: Some("fonte de teste".into()),
            x,
            y: 0.25,
            w: 0.3,
            h: 0.2,
            visible: true,
            mask: "none".into(),
            frame: "none".into(),
            effects: vec!["LUT".into()],
            fx: fx_ui::LayerFxState::default(),
            capture_device: None,
            capture_name: None,
        }
    }

    #[test]
    fn scene_store_roundtrip_keeps_independent_compositions_and_audio_fx() {
        let fallback = AudioFxState::default();
        let mut store = default_scene_store(true, &fallback);
        store.scenes[0].name = "Cena Principal".into();
        store.scenes[1].name = "Cena Final".into();
        let mut cam = scene_test_object(5, Kind::Camera, "Cam", 0.1);
        cam.fx.values[0][0] = 9.0;
        store.scenes[0].objects = vec![cam];
        store.scenes[0].next_id = 20;
        store.scenes[0].audio_fx.bypass[0][0] = false;
        store.scenes[0].audio_fx.params[0][2][1] = 3.5;
        store.scenes[1].objects = vec![scene_test_object(6, Kind::Text, "Texto", 0.7)];
        store.scenes[1].next_id = 7;
        store.scenes[1].audio_fx.bypass[1][3] = false;
        store.scenes[1].audio_fx.params[1][4][0] = 2.5;
        store.active = 1;
        store.next_object_id = 7;

        let value = scene_store_to_json(&store);
        assert_eq!(value["version"], 2);
        let got = scene_store_from_json(&value, &fallback, true).expect("store válido");
        assert_eq!(got.active, 1);
        assert_eq!(got.scenes.len(), 2);
        assert_eq!(got.scenes[0].name, "Cena Principal");
        assert_eq!(got.scenes[1].name, "Cena Final");
        assert_eq!(got.scenes[0].objects.len(), 1);
        assert_eq!(got.scenes[0].objects[0].id, 5);
        assert_eq!(got.scenes[0].objects[0].name, "Cam");
        assert!((got.scenes[0].objects[0].x - 0.1).abs() < 1e-9);
        assert_eq!(got.scenes[0].objects[0].fx.values[0][0], 9.0);
        assert_eq!(got.scenes[1].objects.len(), 1);
        assert_eq!(got.scenes[1].objects[0].id, 6);
        assert_eq!(got.scenes[1].objects[0].name, "Texto");
        assert!((got.scenes[1].objects[0].x - 0.7).abs() < 1e-9);
        // Efeitos de áudio independentes por cena.
        assert!(!got.scenes[0].audio_fx.bypass[0][0]);
        assert_eq!(got.scenes[0].audio_fx.params[0][2][1], 3.5);
        assert_eq!(got.scenes[0].audio_fx.params[1][4][0], audio::param_default(4, 0));
        assert!(!got.scenes[1].audio_fx.bypass[1][3]);
        assert_eq!(got.scenes[1].audio_fx.params[1][4][0], 2.5);
        assert_eq!(got.scenes[1].audio_fx.params[0][2][1], audio::param_default(2, 0));
        assert_eq!(got.scenes[0].next_id, 20);
        assert!(got.next_object_id >= 20);
        assert!(got.next_scene_id >= 3);
    }

    #[test]
    fn scene_store_migrates_v1_single_scene_into_first_tab() {
        let mut fallback = AudioFxState::default();
        fallback.params[0][1][0] = 4.25;
        let v: serde_json::Value = serde_json::from_str(
            r#"{"version":1,"objects":[{"id":4,"kind":"camera","name":"A","x":0.2}]}"#,
        )
        .unwrap();
        let got = scene_store_from_json(&v, &fallback, false).expect("migração v1");
        assert_eq!(got.active, 0);
        assert_eq!(got.scenes.len(), 2);
        assert_eq!(got.scenes[0].name, "Scene 1");
        assert_eq!(got.scenes[0].objects.len(), 1);
        assert_eq!(got.scenes[0].objects[0].id, 4);
        assert!(got.scenes[1].objects.is_empty());
        assert_eq!(got.scenes[0].audio_fx.params[0][1][0], 4.25);
        assert_eq!(got.scenes[1].audio_fx.params[0][1][0], 4.25);
        assert!(got.next_object_id > 4);
    }

    #[test]
    fn scene_store_reassigns_colliding_layer_and_scene_ids_across_tabs() {
        let fallback = AudioFxState::default();
        let v: serde_json::Value = serde_json::from_str(
            r#"{"version":2,"activeScene":99,"scenes":[
                {"id":1,"name":"A","objects":[{"id":1,"kind":"camera","name":"Cam1"}]},
                {"id":1,"name":"B","objects":[{"id":1,"kind":"text","name":"Txt1"}]}
            ]}"#,
        )
        .unwrap();
        let got = scene_store_from_json(&v, &fallback, true).expect("store v2");
        assert_eq!(got.active, 1);
        assert_eq!(got.scenes.len(), 2);
        assert_ne!(got.scenes[0].id, got.scenes[1].id);
        let a = got.scenes[0].objects[0].id;
        let b = got.scenes[1].objects[0].id;
        assert_ne!(a, b);
        assert!(got.next_object_id > a.max(b));
        assert!(got.next_scene_id > got.scenes[0].id.max(got.scenes[1].id));
    }

    #[test]
    fn next_scene_number_does_not_reuse_an_existing_tab_name() {
        let fallback = AudioFxState::default();
        let mut store = default_scene_store(true, &fallback);
        store.scenes[1].name = "Cena 3".into();
        assert_eq!(next_scene_number(&store), 4);
        store.scenes[1].name = "Personalizada".into();
        assert_eq!(next_scene_number(&store), 3);
    }

    #[test]
    fn canvas_aspect_and_vertical_template_resolutions_are_preserved() {
        assert!((canvas_aspect("1920x1080") - 16.0 / 9.0).abs() < 1e-9);
        assert!((canvas_aspect("1080x1920") - 9.0 / 16.0).abs() < 1e-9);
        let mut live = LiveSettings::default();
        live.canvas = "1080x1920".into();
        live.scale = "native".into();
        live.normalize();
        assert_eq!(live.canvas, "1080x1920");
        assert_eq!(live.scale, "native");
        live.canvas = "720x1280".into();
        live.normalize();
        assert_eq!(live.canvas, "720x1280");
    }

    #[test]
    fn fit_source_rect_respects_vertical_stage_aspect() {
        let vertical = 9.0 / 16.0;
        // Fonte vertical preenche o palco vertical sem recorte.
        let (x, y, w, h) = fit_source_rect_for_aspect(1080, 1920, vertical);
        assert!(x.abs() < 1e-9 && y.abs() < 1e-9);
        assert!((w - 1.0).abs() < 1e-9 && (h - 1.0).abs() < 1e-9);
        // Fonte horizontal no palco vertical ocupa a largura e mantém proporção.
        let (x, y, w, h) = fit_source_rect_for_aspect(1920, 1080, vertical);
        assert!(x.abs() < 1e-9 && (w - 1.0).abs() < 1e-9);
        assert!((y - (1.0 - h) / 2.0).abs() < 1e-9);
        assert!(((w * vertical) / h - 16.0 / 9.0).abs() < 1e-9);
    }

    #[test]
    fn fit_source_rect_fills_stage_without_cropping_16_9_sources() {
        let (x, y, w, h) = fit_source_rect(1920, 1080);
        assert!(x.abs() < 1e-9 && y.abs() < 1e-9);
        assert!((w - 1.0).abs() < 1e-9 && (h - 1.0).abs() < 1e-9);
        let (x, y, w, h) = fit_source_rect(1280, 720);
        assert!(x.abs() < 1e-9 && y.abs() < 1e-9);
        assert!((w - 1.0).abs() < 1e-9 && (h - 1.0).abs() < 1e-9);
    }

    #[test]
    fn fit_source_rect_preserves_portrait_and_wide_aspects_on_16_9_stage() {
        // Câmera virtual em retrato (ex.: Camcore 720x1280): altura cheia,
        // sem recorte superior/inferior.
        let (x, y, w, h) = fit_source_rect(720, 1280);
        assert!(y.abs() < 1e-9);
        assert!((h - 1.0).abs() < 1e-9);
        assert!((w - (720.0 / 1280.0) / (16.0 / 9.0)).abs() < 1e-9);
        assert!((x - (1.0 - w) / 2.0).abs() < 1e-9);
        // Fonte ultrawide: largura cheia, altura proporcional.
        let (x, y, w, h) = fit_source_rect(2560, 1080);
        assert!(x.abs() < 1e-9);
        assert!((w - 1.0).abs() < 1e-9);
        assert!((h - (16.0 / 9.0) / (2560.0 / 1080.0)).abs() < 1e-9);
        assert!((y - (1.0 - h) / 2.0).abs() < 1e-9);
        // Proporção em píxeis do palco confere com a da fonte.
        let stage_aspect = 16.0 / 9.0;
        assert!(((w * stage_aspect) / h - (2560.0 / 1080.0)).abs() < 1e-9);
    }

    #[test]
    fn settings_roundtrip_preserves_foreign_keys_and_permissions() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("livecore-settings-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", &base);

        let path = settings_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"keepMe":42,"liveSettings":{"foreignNested":7,"streamKey":"old"},"recordSettings":{"fps":60}}"#,
        )
        .unwrap();

        let mut s = Settings::default();
        s.language_pt = false;
        s.accent = "#2563eb".into();
        s.font = "JetBrains Mono".into();
        s.icon_outline = false;
        s.display_mode = 2;
        s.scale_idx = 3;
        s.dark = false;
        s.welcome_tpl = false;
        s.live = LiveSettings {
            platform: "Twitch".into(),
            server_url: "rtmps://ingest.example/live".into(),
            stream_key: "new-key".into(),
            protocol: "rtmps".into(),
            reconnect_delay_seconds: 5,
            reconnect_max_attempts: 5,
            encoder: "x264".into(),
            codec: "hevc".into(),
            x264_preset: "medium".into(),
            rate_control: "vbr".into(),
            bitrate_kbps: 8000,
            gop_seconds: 3,
            tuning: "ull".into(),
            canvas: "2560x1440".into(),
            scale: "1280x720".into(),
            downscale_filter: "lanczos".into(),
            fps: 30,
            color_format: "i420".into(),
            color_range: "full".into(),
            sample_rate: 44100,
            channels: 1,
            audio_codec: "opus".into(),
            audio_bitrate_kbps: 192,
            mic_device_id: "mic-1".into(),
            desktop_device_id: "monitor-1".into(),
            monitor_output_id: "out-1".into(),
            dynamic_bitrate: true,
            network_interface: "ethernet".into(),
            bind_address: "192.168.0.10".into(),
            stream_delay_seconds: 10,
            record_simultaneous: true,
            record_mode: "same_as_record".into(),
            capture_backend: "portal".into(),
            ..LiveSettings::default()
        };
        save_settings(&s).unwrap();

        assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        assert_eq!(fs::metadata(path.parent().unwrap()).unwrap().permissions().mode() & 0o777, 0o700);
        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["keepMe"], 42);
        assert_eq!(v["liveSettings"]["foreignNested"], 7);
        assert_eq!(v["recordSettings"]["fps"], 60);
        assert_eq!(v["language"], "en-US");
        assert_eq!(v["accentColor"], "#2563eb");
        assert_eq!(v["iconStyle"], "filled");
        assert_eq!(v["displayMode"], "text");
        assert_eq!(v["uiScale"], 115);
        assert_eq!(v["theme"], "light");
        assert_eq!(v["platform"], "Twitch");
        assert_eq!(v["rtmpUrl"], "rtmps://ingest.example/live");
        assert_eq!(v["streamKey"], "new-key");
        assert_eq!(v["liveSettings"]["recordMode"], "same_as_record");
        assert_eq!(v["liveSettings"]["captureBackend"], "portal");
        assert_eq!(v["liveSettings"]["bitrateKbps"], 8000);
        assert_eq!(load_settings(), s);

        // defaults de referência e normalização de valores inválidos
        let d = LiveSettings::default();
        assert_eq!(d.platform, "YouTube");
        assert_eq!(d.canvas, "1920x1080");
        assert_eq!(d.fps, 60);
        assert_eq!(d.audio_bitrate_kbps, 160);
        assert_eq!(d.reconnect_delay_seconds, 2);
        assert_eq!(d.reconnect_max_attempts, 3);
        assert_eq!(d.record_mode, "same_as_live");
        assert_eq!(d.capture_backend, "auto");
        let invalid: serde_json::Value = serde_json::from_str(
            r#"{"liveSettings":{"platform":"Desconhecida","protocol":"whip","bitrateKbps":1,"fps":123,"channels":9,"recordMode":"bogus","captureBackend":"weird","canvas":"1x1"}}"#,
        )
        .unwrap();
        let normalized = LiveSettings::from_root(&invalid);
        assert_eq!(normalized.platform, "YouTube");
        assert_eq!(normalized.protocol, "whip");
        assert_eq!(normalized.bitrate_kbps, 1000);
        assert_eq!(normalized.fps, 60);
        assert_eq!(normalized.channels, 2);
        assert_eq!(normalized.record_mode, "same_as_live");
        assert_eq!(normalized.capture_backend, "auto");
        assert_eq!(normalized.canvas, "320x240");

        fs::write(&path, "{bad").unwrap();
        assert_eq!(load_settings(), Settings::default());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn audio_settings_roundtrip_normalizes_and_preserves_unknown_keys() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let base = std::env::temp_dir().join(format!("livecore-audio-settings-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        std::env::set_var("XDG_CONFIG_HOME", &base);
        let path = settings_path();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(
            &path,
            r#"{"keepMe":7,"audioConfig":{"unknownAudioKey":9,"fx":{"custom":true}}}"#,
        )
        .unwrap();

        let mut s = Settings::default();
        s.audio.selected_device_id = "mic-usb".into();
        s.audio.selected_output_id = "out-hdmi".into();
        s.audio.sample_rate = 44_100;
        s.audio.bit_depth = "32-bit float (ponto flutuante)".into();
        s.audio.latency = "10–20 ms".into();
        s.audio.bitrate = 192;
        s.audio.buffer = 512;
        s.audio.channels = 1;
        s.audio.lossy_format = "Opus".into();
        s.audio.lossless_format = "FLAC".into();
        s.audio.mode = "lossless".into();
        s.audio.midi_backend = "ALSA MIDI (Linux)".into();
        s.audio.driver_backend = "JACK (Linux)".into();
        s.audio.av_sync_audio_ms = 120;
        s.audio.av_sync_video_ms = -80;
        s.audio.fx.bypass[0][1] = false;
        s.audio.fx.params[2][5][0] = 4.5;
        save_settings(&s).unwrap();

        let v: serde_json::Value = serde_json::from_str(&fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["keepMe"], 7);
        assert_eq!(v["audioConfig"]["unknownAudioKey"], 9);
        assert_eq!(v["audioConfig"]["fx"]["custom"], true);
        assert_eq!(v["audioConfig"]["sampleRate"], 44_100);
        assert_eq!(v["audioConfig"]["lossyFormat"], "Opus");
        assert_eq!(v["audioConfig"]["avSyncAudioMs"], 120);
        assert_eq!(v["audioConfig"]["avSyncVideoMs"], -80);
        assert_eq!(load_settings(), s);

        let invalid: serde_json::Value = serde_json::from_str(
            r#"{"audioConfig":{"sampleRate":999999,"bitDepth":"bogus","latency":"x","bitrate":9999,"buffer":1,"channels":9,"mode":"x","midiBackend":"x","driverBackend":"x","avSyncAudioMs":99999,"avSyncVideoMs":-99999,"fx":{"bypass":[[1,0]],"params":[[[9999.0]]]}}}"#,
        )
        .unwrap();
        let a = AudioSettings::from_root(&invalid);
        assert_eq!(a.sample_rate, 192_000);
        assert_eq!(a.bit_depth, "24-bit");
        assert_eq!(a.latency, "5–10 ms");
        assert_eq!(a.bitrate, 320);
        assert_eq!(a.buffer, 16);
        assert_eq!(a.channels, 2);
        assert_eq!(a.mode, "lossy");
        assert_eq!(a.midi_backend, AUDIO_MIDI_OPTIONS[1]);
        assert_eq!(a.driver_backend, "PipeWire (Linux)");
        assert_eq!(a.av_sync_audio_ms, 2000);
        assert_eq!(a.av_sync_video_ms, -2000);
        assert!(a.fx.bypass[0][0]);
        assert!(!a.fx.bypass[0][1]);
        assert!(a.fx.params[0][0][0].is_finite());

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn record_settings_normalize_and_roundtrip_preserve_unknown_keys() {
        let invalid: serde_json::Value = serde_json::from_str(
            r#"{"recordingsDir":"~/Gravações","recordSettings":{"fps":999,"encoder":"x264","codec":"hevc","quality":80,"gopSeconds":0,"audioKbps":30,"scale":"4k","nvencPreset":"p9","x264Preset":"turbo","customKey":true}}"#,
        )
        .unwrap();
        let r = RecordSettings::from_root(&invalid);
        assert_eq!(r.fps, 60);
        assert_eq!(r.encoder, "x264");
        assert_eq!(r.codec, "h264");
        assert_eq!(r.quality, 51);
        assert_eq!(r.gop_seconds, 1);
        assert_eq!(r.audio_kbps, 32);
        assert_eq!(r.scale, "native");
        assert_eq!(r.nvenc_preset, "p5");
        assert_eq!(r.x264_preset, "veryfast");
        assert_eq!(r.output_dir, "~/Gravações");

        let mut root: serde_json::Value = serde_json::from_str(r#"{"keepMe":1,"recordSettings":{"customKey":true}}"#).unwrap();
        r.write_json(&mut root);
        assert_eq!(root["keepMe"], 1);
        assert_eq!(root["recordSettings"]["customKey"], true);
        assert_eq!(root["recordSettings"]["fps"], 60);
        assert_eq!(root["recordSettings"]["encoder"], "x264");
        assert_eq!(root["recordSettings"]["codec"], "h264");
        assert_eq!(root["recordingsDir"], "~/Gravações");
        assert_eq!(RecordSettings::from_root(&root), r);
    }

    #[test]
    fn magnetic_guides_snap_to_stage_and_other_objects() {
        // Centro do objeto a 2% do centro do palco cola no centro (0.5).
        let (delta, lines) = align_axis([0.2, 0.48, 0.76], &[0.0, 0.5, 1.0], 0.05);
        assert!((delta - 0.02).abs() < 1e-9);
        assert_eq!(lines, vec![0.5]);
        // Borda direita encosta na borda esquerda de outro objeto (guia entre objetos).
        let (delta, lines) = align_axis([0.1, 0.2, 0.3], &[0.0, 0.5, 1.0, 0.32, 0.32], 0.05);
        assert!((delta - 0.02).abs() < 1e-9);
        assert_eq!(lines, vec![0.32]);
        // Fora do limiar não há snap nem guias.
        let (delta, lines) = align_axis([0.1, 0.2, 0.3], &[0.0, 0.5, 1.0], 0.05);
        assert_eq!(delta, 0.0);
        assert!(lines.is_empty());
        // Duas referências no mesmo alvo geram apenas uma linha de guia.
        let (_, lines) = align_axis([0.4, 0.5, 0.6], &[0.5, 0.5], 0.05);
        assert_eq!(lines, vec![0.5]);
    }

    #[test]
    fn sliders_snap_to_standard_graded_values() {
        // Vídeo: degraus limpos de 1000 kbps (10226 -> 10000, nunca 10226).
        assert_eq!(snap_option(&VIDEO_BITRATE_OPTIONS, 10_226), 10_000);
        assert_eq!(snap_option(&VIDEO_BITRATE_OPTIONS, 2_000), 2_000);
        assert_eq!(snap_option(&VIDEO_BITRATE_OPTIONS, 25_000), 25_000);
        assert_eq!(snap_option(&VIDEO_BITRATE_OPTIONS, 26_000), 25_000);
        // Áudio: lista padrão da indústria (131 -> 128, 320 teto AAC/MP3).
        assert_eq!(snap_option(&AUDIO_BITRATE_OPTIONS, 131), 128);
        assert_eq!(snap_option(&AUDIO_BITRATE_OPTIONS, 50), 64);
        assert_eq!(snap_option(&AUDIO_BITRATE_OPTIONS, 9_999), 320);
        // Live aceita Opus até 512 kbps.
        assert_eq!(snap_option(&LIVE_AUDIO_BITRATE_OPTIONS, 400), 384);
        assert_eq!(snap_option(&LIVE_AUDIO_BITRATE_OPTIONS, 512), 512);
        // FPS e GOP em valores comerciais.
        assert_eq!(snap_option(&FPS_VALUES, 45), 50);
        assert_eq!(snap_option(&FPS_VALUES, 20), 24);
        assert_eq!(snap_option(&GOP_SECONDS_OPTIONS, 7), 6);
        // Sample rate e buffer em presets exatos.
        assert_eq!(snap_option(&AUDIO_SAMPLE_RATE_OPTIONS, 44_100), 44_100);
        assert_eq!(snap_option(&AUDIO_SAMPLE_RATE_OPTIONS, 48_000), 48_000);
        assert_eq!(snap_option(&AUDIO_SAMPLE_RATE_OPTIONS, 100_000), 96_000);
        // Slider discreto: o índice 2 de vídeo corresponde a 3000 kbps.
        assert_eq!(option_index(&VIDEO_BITRATE_OPTIONS, 2_400.0), 1);
        assert_eq!(option_value(&VIDEO_BITRATE_OPTIONS, 2.4), 3_000);
        assert_eq!(option_index(&AUDIO_BITRATE_OPTIONS, 160.0), 4);
    }

    #[test]
    fn stream_key_protocol_inference_handles_url_and_platform_default() {
        assert_eq!(infer_live_protocol("YouTube", ""), Some("rtmp"));
        assert_eq!(infer_live_protocol("Facebook", ""), Some("rtmps"));
        assert_eq!(infer_live_protocol("YouTube", "srt://host:9000?streamid=x"), Some("srt"));
        assert_eq!(infer_live_protocol("YouTube", "rtmps://host/app"), Some("rtmps"));
        assert_eq!(infer_live_protocol("YouTube", "rtmp://host/live"), Some("rtmp"));
        assert_eq!(infer_live_protocol("YouTube", "https://invalid"), None);
        assert_eq!(infer_live_protocol("RTMP/SRT Personalizado", ""), None);
    }

    #[test]
    fn live_platform_mappings_include_restream_shows_and_x() {
        assert_eq!(platform_label("Restream"), "Restream.io");
        assert_eq!(platform_label("YouTube"), "YouTube");
        assert_eq!(live_studio_url("Restream"), "https://app.restream.io/shows/");
        assert_eq!(live_studio_url("X"), "https://studio.x.com/");
        assert_eq!(live_studio_url("Facebook"), "https://www.facebook.com/live/producer");
        assert!(live_studio_url("Instagram").starts_with("https://www.instagram.com/"));
        assert_eq!(live_studio_url("YouTube"), "https://studio.youtube.com/");
        assert_eq!(live_studio_url("Twitch"), "https://dashboard.twitch.tv/");
        assert!(LIVE_PLATFORMS.contains(&"X"));
        assert!(!live_default_ingest("X").is_empty());
        for p in LIVE_PLATFORMS {
            if p != "RTMP/SRT Personalizado" && p != "RTMP Personalizado" {
                assert!(!live_studio_url(p).is_empty(), "sem página de serviço para {}", p);
            }
        }
        let x = LiveSettings::from_root(&serde_json::from_str(r#"{"liveSettings":{"platform":"X"}}"#).unwrap());
        assert_eq!(x.platform, "X");
        assert!(live_effective_server(&x).starts_with("rtmps://"));
    }

    #[test]
    fn video_effects_only_apply_to_image_and_video_menus() {
        assert!(shows_video_effects(Kind::Image));
        assert!(shows_video_effects(Kind::Video));
        for kind in [Kind::Camera, Kind::Text, Kind::Audio, Kind::Window, Kind::Slides, Kind::Generic] {
            assert!(!shows_video_effects(kind), "sem filtros de vídeo no menu de {:?}", kind);
        }
    }

    #[test]
    fn audio_effect_context_lists_are_scoped_per_channel_type() {
        let mic = channel_audio_fx_indices(Some(0));
        let desktop = channel_audio_fx_indices(Some(1));
        let master = channel_audio_fx_indices(Some(2));
        assert!(!mic.is_empty() && mic == desktop);
        assert!(master.len() > mic.len());
        assert!(mic.iter().all(|&fx| !audio::EFFECTS[fx].master_only));
        assert!(master.iter().any(|&fx| audio::EFFECTS[fx].master_only));
        let custom = channel_audio_fx_indices(None);
        assert!(custom.iter().all(|&fx| !audio::EFFECTS[fx].master_only));
    }

    #[test]
    fn layer_position_preview_rect_matches_applied_position() {
        let mut obj = scene_test_object(1, Kind::Image, "Img", 0.3);
        obj.w = 0.4;
        obj.h = 0.3;
        for (_, xk, yk) in LAYER_POSITIONS {
            let (x, y, w, h) = layer_position_rect(&obj, xk, yk);
            assert!((w - obj.w).abs() < 1e-9 && (h - obj.h).abs() < 1e-9);
            assert!(x >= 0.0 && x + w <= 1.0 + 1e-9);
            assert!(y >= 0.0 && y + h <= 1.0 + 1e-9);
        }
        let tl = layer_position_rect(&obj, 0, 0);
        assert!((tl.0 - 0.02).abs() < 1e-9 && (tl.1 - 0.02).abs() < 1e-9);
        let br = layer_position_rect(&obj, 2, 2);
        assert!((br.0 - (1.0 - obj.w - 0.02)).abs() < 1e-9);
        assert!((br.1 - (1.0 - obj.h - 0.02)).abs() < 1e-9);
        let c = layer_position_rect(&obj, 1, 1);
        assert!((c.0 - (1.0 - obj.w) / 2.0).abs() < 1e-9);
        assert!((c.1 - (1.0 - obj.h) / 2.0).abs() < 1e-9);
    }

    #[test]
    fn help_menu_links_match_documented_targets() {
        assert_eq!(help_url("help-discord"), Some("https://discord.gg/yp6xeVXNv"));
        assert_eq!(
            help_url("help-youtube"),
            Some("https://www.youtube.com/@unityimport?sub_confirmation=1")
        );
        assert_eq!(
            help_url("help-contribute"),
            Some("https://nubank.com.br/cobrar/d3f480/6afa139c-effe-4354-b8ea-a24f342aba33")
        );
        assert_eq!(help_url("help-report"), Some("https://www.github.com/solmus"));
        assert_eq!(help_url("help-update"), Some("https://www.github.com/solmus"));
        assert_eq!(help_url("help-about"), None);
        assert!(!readme_text().trim().is_empty());
        assert!(readme_text().contains("Livecore Studio"));
    }
}
