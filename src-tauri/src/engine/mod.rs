// Livecore Studio V1.2 — motor de saída (gravação local / transmissão ao vivo).
//
// Cada sessão (`record` ou `live`) tem:
//  - thread de vídeo: relógio absoluto de 60 Hz (CFR). Compõe a cena com o compositor nativo e
//    escreve RGBA cru no stdin do FFmpeg. Ticks atrasados reenviam o último quadro compilado
//    (nunca há rajada nem fila de quadros).
//  - thread de áudio: consome blocos de 20 ms do AudioHub, mixa e escreve s16le 48 kHz estéreo
//    no fd 3 do FFmpeg (pipe dedicado, criado antes do exec).
//  - FFmpeg filho: H.264 veryfast/zerolatency + AAC; MP4 (faststart) para gravação ou
//    FLV/RTMP(S)/MPEG-TS/SRT para transmissão.
//
// `live` tem reconexão automática limitada (até 3 tentativas com espera de 2 s).

use crate::audio::{AudioHub, MixParams};
use crate::capture::CaptureHub;
use crate::compose::Composer;
use crate::util;
use parking_lot::{Mutex, RwLock};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::io::{FromRawFd, RawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};
use std::sync::{Arc, LazyLock, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter};

pub const OUTPUT_FPS: f64 = 60.0;
const AUDIO_BLOCK: Duration = Duration::from_millis(20);
const MAX_RECONNECT: u32 = 3;

fn frame_period(fps: u32) -> Duration {
    Duration::from_nanos(1_000_000_000u64 / fps.max(1) as u64)
}

/// Parâmetros de codificação de uma sessão (configuráveis para gravação).
#[derive(Clone, Debug)]
struct EncodeParams {
    width: u32,
    height: u32,
    bitrate_kbps: u32,
    crf: u32,
    fps: u32,
    gop_seconds: u32,
    audio_kbps: u32,
    nvenc_preset: Option<String>,
    x264_preset: Option<String>,
    scale: Option<(u32, u32)>,
}

impl EncodeParams {
    fn gop(&self) -> u32 {
        (self.fps.max(1) * self.gop_seconds.max(1)).max(2)
    }
    fn probe() -> Self {
        EncodeParams {
            width: 320,
            height: 240,
            bitrate_kbps: 2000,
            crf: 20,
            fps: 30,
            gop_seconds: 2,
            audio_kbps: 160,
            nvenc_preset: None,
            x264_preset: None,
            scale: None,
        }
    }
}

/* ========================================================================== */
/* Guarda de memória do gnome-shell (proteção contra OOM durante captura)     */
/* ========================================================================== */

/// Lê um campo (em kB) de /proc/meminfo.
fn meminfo_kb(key: &str) -> Option<u64> {
    let s = std::fs::read_to_string("/proc/meminfo").ok()?;
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix(key) {
            let v = rest.trim_start_matches(':').split_whitespace().next()?.parse().ok()?;
            return Some(v);
        }
    }
    None
}

fn find_gnome_shell_pid() -> Option<i32> {
    let rd = std::fs::read_dir("/proc").ok()?;
    for e in rd.flatten() {
        let name = e.file_name();
        let s = name.to_string_lossy();
        if s.is_empty() || !s.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Ok(comm) = std::fs::read_to_string(e.path().join("comm")) {
            if comm.trim() == "gnome-shell" {
                if let Ok(pid) = s.parse::<i32>() {
                    return Some(pid);
                }
            }
        }
    }
    None
}

fn proc_rss_kb(pid: i32) -> Option<u64> {
    let s = std::fs::read_to_string(format!("/proc/{}/status", pid)).ok()?;
    for line in s.lines() {
        if let Some(rest) = line.strip_prefix("VmRSS:") {
            return rest.split_whitespace().next()?.parse::<u64>().ok();
        }
    }
    None
}

/// Extensão Blur my Shell ativa? (v80 vaza memória/VRAM do gnome-shell durante
/// screencast no NVIDIA e pode derrubar a sessão inteira por OOM.)
fn blur_my_shell_enabled() -> bool {
    Command::new("gsettings")
        .args(["get", "org.gnome.shell", "enabled-extensions"])
        .stdin(Stdio::null())
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).contains("blur-my-shell"))
        .unwrap_or(false)
}

struct MemoryGuard {
    gs_pid: Option<i32>,
    last_pid_check: Instant,
    last_warn: Instant,
    blur_flag: Arc<AtomicBool>,
}

impl MemoryGuard {
    fn new(blur_flag: Arc<AtomicBool>) -> Self {
        MemoryGuard {
            gs_pid: None,
            last_pid_check: Instant::now() - Duration::from_secs(30),
            last_warn: Instant::now() - Duration::from_secs(120),
            blur_flag,
        }
    }

    /// Retorna Some(mensagem) quando a memória está em nível crítico e a sessão
    /// deve ser encerrada de forma limpa antes que o OOM killer derrube o desktop.
    fn check(&mut self, app: &AppHandle, kind: &str) -> Option<String> {
        if self.gs_pid.is_none() || self.last_pid_check.elapsed() >= Duration::from_secs(10) {
            self.gs_pid = find_gnome_shell_pid();
            self.last_pid_check = Instant::now();
        }
        let Some(rss_kb) = self.gs_pid.and_then(proc_rss_kb) else {
            return None;
        };
        let total_kb = meminfo_kb("MemTotal").unwrap_or(0);
        let avail_kb = meminfo_kb("MemAvailable").unwrap_or(0);
        if total_kb == 0 {
            return None;
        }
        let rss_gb = rss_kb as f64 / 1_048_576.0;
        let avail_gb = avail_kb as f64 / 1_048_576.0;
        // Crítico: gnome-shell com >=35% da RAM total ou RAM livre <=3% com
        // gnome-shell já acima de 1,5 GB (prestes a acionar o OOM killer).
        let critical = rss_kb >= total_kb * 35 / 100
            || (avail_kb <= total_kb * 3 / 100 && rss_kb >= 1_572_864);
        if critical {
            return Some(format!(
                "Memória do gnome-shell em {:.1} GB (RAM livre {:.1} GB). Sessão encerrada para evitar a queda da área de trabalho (OOM). Atualize ou desative a extensão Blur my Shell e tente novamente.",
                rss_gb, avail_gb
            ));
        }
        let blur_on = self.blur_flag.load(Ordering::Relaxed);
        let warn_threshold = if blur_on {
            1_572_864 // 1,5 GB
        } else {
            (total_kb * 18 / 100).max(1_572_864)
        };
        if rss_kb >= warn_threshold && self.last_warn.elapsed() >= Duration::from_secs(60) {
            self.last_warn = Instant::now();
            let hint = if blur_on {
                "Desative ou atualize a extensão Blur my Shell imediatamente"
            } else {
                "Feche aplicativos pesados (navegador, jogo) para liberar memória"
            };
            let msg = format!(
                "Memória do gnome-shell em {:.1} GB durante a captura (risco de tela preta/OOM). {}.",
                rss_gb, hint
            );
            util::log_line("memory-guard", &format!("[{}] {}", kind, msg));
            let _ = app.emit("engine-event", json!({"kind": kind, "type": "warning", "message": msg}));
        }
        None
    }
}

/* ========================================================================== */
/* Mixer a partir da cena serializada                                         */
/* ========================================================================== */

pub fn mix_from_scene(scene: &Value) -> (MixParams, Value) {
    let audio = scene.get("audio");
    let chan = |id: &str| audio.and_then(|a| a.get("channels")).and_then(|c| c.get(id));
    let vol = |id: &str, def: i64| -> f32 {
        chan(id)
            .and_then(|c| c.get("volume"))
            .and_then(|v| v.as_f64())
            .map(|v| (v as f32 / 100.0).clamp(0.0, 2.0))
            .unwrap_or(def as f32 / 100.0)
    };
    let muted = |id: &str| chan(id).and_then(|c| c.get("muted")).and_then(|v| v.as_bool()).unwrap_or(false);
    let mono = |id: &str| chan(id).and_then(|c| c.get("mono")).and_then(|v| v.as_bool()).unwrap_or(false);

    let mix = MixParams {
        mic_gain: vol("ch-mic", 85),
        desk_gain: vol("ch-desk", 78),
        master_gain: vol("ch-master", 95),
        mic_mute: muted("ch-mic"),
        desk_mute: muted("ch-desk"),
        master_mute: muted("ch-master"),
        mic_mono: mono("ch-mic"),
        desk_mono: mono("ch-desk"),
    };
    let mic_enabled = audio.and_then(|a| a.pointer("/mic/enabled")).and_then(|v| v.as_bool()).unwrap_or(chan("ch-mic").is_some());
    let desk_enabled = audio.and_then(|a| a.pointer("/desktop/enabled")).and_then(|v| v.as_bool()).unwrap_or(chan("ch-desk").is_some());
    let mic_dev = audio.and_then(|a| a.pointer("/mic/device")).and_then(|v| v.as_str()).unwrap_or("");
    let desk_dev = audio
        .and_then(|a| a.pointer("/desktop/device"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("@DEFAULT_MONITOR@");
    // Monitoramento local: cada canal tem seu botão "Monitorar"; o Master libera o som.
    let mon_flag = |id: &str| chan(id).and_then(|c| c.get("monitor")).and_then(|v| v.as_bool()).unwrap_or(false);
    let monitor_output = audio
        .and_then(|a| a.pointer("/monitor/output"))
        .and_then(|v| v.as_str())
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("default");
    let cfg = json!({
        "mic": { "enabled": mic_enabled, "device": mic_dev },
        "desktop": { "enabled": desk_enabled, "device": desk_dev },
        "mix": {
            "mic_gain": mix.mic_gain,
            "desk_gain": mix.desk_gain,
            "master_gain": mix.master_gain,
            "mic_mute": mix.mic_mute,
            "desk_mute": mix.desk_mute,
            "master_mute": mix.master_mute,
            "mic_mono": mix.mic_mono,
            "desk_mono": mix.desk_mono,
        },
        "monitor": {
            "master": mon_flag("ch-master"),
            "mic": mon_flag("ch-mic"),
            "desk": mon_flag("ch-desk"),
            "output": monitor_output,
        }
    });
    (mix, cfg)
}

fn scene_dims(scene: &Value) -> (u32, u32) {
    let w = scene.pointer("/resolution/w").and_then(|v| v.as_i64()).unwrap_or(1920).clamp(160, 3840) as u32;
    let h = scene.pointer("/resolution/h").and_then(|v| v.as_i64()).unwrap_or(1080).clamp(120, 2160) as u32;
    (w, h)
}

/* ========================================================================== */
/* Encoder FFmpeg (filho)                                                     */
/* ========================================================================== */

/* ========================================================================== */
/* Aceleração por hardware (NVENC / VA-API) com detecção, teste e fallback    */
/* ========================================================================== */

#[derive(Clone, Debug)]
struct VideoEncoder {
    family: &'static str,
    codec: &'static str,
    name: String,
    hwaccel: bool,
    device: Option<String>,
}

static FFMPEG_ENCODERS: OnceLock<HashSet<String>> = OnceLock::new();
static HW_PROBE_CACHE: LazyLock<Mutex<HashMap<String, (bool, String)>>> = LazyLock::new(|| Mutex::new(HashMap::new()));

fn ffmpeg_encoder_list(ffmpeg: &str) -> &'static HashSet<String> {
    FFMPEG_ENCODERS.get_or_init(|| {
        let mut set = HashSet::new();
        if let Ok(out) = Command::new(ffmpeg)
            .args(["-hide_banner", "-encoders"])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output()
        {
            let txt = String::from_utf8_lossy(&out.stdout);
            for line in txt.lines() {
                let mut parts = line.split_whitespace();
                let flags = parts.next().unwrap_or("");
                let name = parts.next().unwrap_or("");
                if flags.len() >= 5 && flags.chars().take(5).all(|c| matches!(c, 'V' | 'A' | 'S' | '.')) && !name.is_empty() {
                    set.insert(name.to_string());
                }
            }
        }
        if set.is_empty() {
            // Se a listagem falhar, ainda tenta os encoders conhecidos no probe.
            for n in ["libx264", "h264_nvenc", "hevc_nvenc", "h264_vaapi", "hevc_vaapi"] {
                set.insert(n.to_string());
            }
        }
        set
    })
}

fn find_vaapi_device() -> Option<String> {
    if let Ok(dev) = std::env::var("LIVECORE_VAAPI_DEVICE") {
        let d = dev.trim();
        if !d.is_empty() && std::path::Path::new(d).exists() {
            return Some(d.to_string());
        }
    }
    let mut names: Vec<String> = std::fs::read_dir("/dev/dri")
        .ok()?
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with("renderD") && n[7..].chars().all(|c| c.is_ascii_digit()) {
                Some(n)
            } else {
                None
            }
        })
        .collect();
    names.sort();
    names.into_iter().map(|n| format!("/dev/dri/{}", n)).find(|p| std::path::Path::new(p).exists())
}

fn hw_encoder_info(name: &str, device: Option<&str>) -> Option<VideoEncoder> {
    if name.is_empty() || name == "libx264" {
        return Some(VideoEncoder {
            family: "x264",
            codec: "h264",
            name: "libx264".into(),
            hwaccel: false,
            device: None,
        });
    }
    if name.ends_with("_nvenc") {
        return Some(VideoEncoder {
            family: "nvenc",
            codec: if name.starts_with("hevc") { "hevc" } else { "h264" },
            name: name.to_string(),
            hwaccel: true,
            device: None,
        });
    }
    if name.ends_with("_vaapi") {
        return Some(VideoEncoder {
            family: "vaapi",
            codec: if name.starts_with("hevc") { "hevc" } else { "h264" },
            name: name.to_string(),
            hwaccel: true,
            device: device.map(|d| d.to_string()).or_else(find_vaapi_device),
        });
    }
    None
}

fn env_preset(name: &str) -> String {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => v.trim().to_string(),
        _ => "veryfast".to_string(),
    }
}

fn sanitize_nvenc_preset(v: Option<&str>) -> String {
    match v.map(|s| s.trim().to_ascii_lowercase()) {
        Some(p) if matches!(p.as_str(), "p1" | "p2" | "p3" | "p4" | "p5" | "p6" | "p7") => p,
        _ => "p5".to_string(),
    }
}

fn sanitize_x264_preset(v: Option<&str>, fallback: String) -> String {
    match v.map(|s| s.trim().to_ascii_lowercase()) {
        Some(p)
            if matches!(
                p.as_str(),
                "ultrafast" | "superfast" | "veryfast" | "faster" | "fast" | "medium" | "slow" | "slower" | "veryslow"
            ) =>
        {
            p
        }
        _ => fallback,
    }
}

fn scale_vf(scale: Option<(u32, u32)>) -> Option<String> {
    scale
        .filter(|(w, h)| *w >= 16 && *h >= 16)
        .map(|(w, h)| format!("scale={}:{}:flags=bilinear", (w & !1).max(16), (h & !1).max(16)))
}

/// Argumentos de vídeo por família (mesma política do V1.1: NVENC/VA-API com
/// presets de baixa latência ao vivo e qualidade em gravação; x264 como fallback).
/// Em gravação, preset/qualidade/GOP/escala vêm das configurações da UI.
fn build_video_spec(
    enc: &VideoEncoder,
    kind: &str,
    p: &EncodeParams,
    probe: bool,
) -> (Vec<String>, Vec<String>) {
    let s = |v: &str| v.to_string();
    let mut pre: Vec<String> = Vec::new();
    let mut v: Vec<String> = Vec::new();
    let kbps = p.bitrate_kbps.clamp(800, 40000);
    let crf = p.crf.clamp(0, 51);
    let fps = p.fps.max(1);
    let gop = p.gop();
    let rec_scale = if kind == "record" && !probe { scale_vf(p.scale) } else { None };
    match enc.family {
        "nvenc" => {
            let codec_name = if enc.codec == "hevc" { "hevc_nvenc" } else { "h264_nvenc" };
            let profile = if enc.codec == "hevc" { "main" } else { "high" };
            if kind == "live" {
                v.extend([
                    s("-c:v"), s(codec_name), s("-preset"), s("p4"), s("-tune"), s("ll"), s("-rc"), s("cbr"),
                    s("-b:v"), format!("{}k", kbps), s("-maxrate"), format!("{}k", kbps),
                    s("-bufsize"), format!("{}k", (kbps as f64 * 1.5).round() as u32),
                    s("-pix_fmt"), s("yuv420p"), s("-profile:v"), s(profile),
                    s("-g"), gop.to_string(), s("-keyint_min"), fps.to_string(), s("-sc_threshold"), s("0"),
                ]);
            } else {
                let preset = if probe { "p5".to_string() } else { sanitize_nvenc_preset(p.nvenc_preset.as_deref()) };
                if let Some(vf) = rec_scale.as_ref() {
                    v.extend([s("-vf"), vf.clone()]);
                }
                v.extend([
                    s("-c:v"), s(codec_name), s("-preset"), preset, s("-tune"), s("hq"), s("-rc"), s("vbr"),
                    s("-cq"), crf.to_string(), s("-b:v"), s("0"),
                    s("-pix_fmt"), s("yuv420p"), s("-profile:v"), s(profile),
                    s("-g"), gop.to_string(),
                ]);
                if enc.codec == "hevc" && !probe {
                    v.extend([s("-tag:v"), s("hvc1")]);
                }
            }
        }
        "vaapi" => {
            let codec_name = if enc.codec == "hevc" { "hevc_vaapi" } else { "h264_vaapi" };
            let profile = if enc.codec == "hevc" { "main" } else { "high" };
            let device = enc.device.clone().unwrap_or_else(|| "/dev/dri/renderD128".to_string());
            pre.extend([s("-vaapi_device"), device]);
            let vf = match rec_scale.as_ref() {
                Some(sc) => format!("{},format=nv12,hwupload", sc),
                None => "format=nv12,hwupload".to_string(),
            };
            v.extend([s("-vf"), vf, s("-c:v"), s(codec_name)]);
            if kind == "live" {
                v.extend([
                    s("-b:v"), format!("{}k", kbps), s("-maxrate"), format!("{}k", kbps),
                    s("-bufsize"), format!("{}k", (kbps as f64 * 1.5).round() as u32),
                    s("-profile:v"), s(profile), s("-g"), gop.to_string(),
                ]);
            } else {
                v.extend([
                    s("-rc_mode"), s("CQP"), s("-qp"), crf.to_string(),
                    s("-profile:v"), s(profile), s("-g"), gop.to_string(),
                ]);
                if enc.codec == "hevc" && !probe {
                    v.extend([s("-tag:v"), s("hvc1")]);
                }
            }
        }
        _ => {
            if kind == "live" {
                let preset = env_preset("LIVECORE_PRESET");
                v.extend([
                    s("-c:v"), s("libx264"), s("-preset"), preset, s("-tune"), s("zerolatency"),
                    s("-pix_fmt"), s("yuv420p"), s("-profile:v"), s("high"),
                    s("-b:v"), format!("{}k", kbps), s("-maxrate"), format!("{}k", kbps),
                    s("-bufsize"), format!("{}k", (kbps as f64 * 1.5).round() as u32),
                    s("-g"), gop.to_string(), s("-keyint_min"), fps.to_string(), s("-sc_threshold"), s("0"),
                ]);
            } else {
                let preset = if probe {
                    env_preset("LIVECORE_RECORD_PRESET")
                } else {
                    sanitize_x264_preset(p.x264_preset.as_deref(), env_preset("LIVECORE_RECORD_PRESET"))
                };
                if let Some(vf) = rec_scale.as_ref() {
                    v.extend([s("-vf"), vf.clone()]);
                }
                v.extend([
                    s("-c:v"), s("libx264"), s("-preset"), preset, s("-crf"), crf.to_string(),
                    s("-pix_fmt"), s("yuv420p"), s("-profile:v"), s("high"), s("-g"), gop.to_string(),
                ]);
            }
        }
    }
    (pre, v)
}

fn run_with_timeout(mut child: Child, timeout: Duration) -> Option<std::process::Output> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return child.wait_with_output().ok(),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

fn probe_hardware_encoder(ffmpeg: &str, name: &str, device: Option<&str>, kind: &str) -> (bool, String) {
    let key = format!("{}|{}|{}|{}", ffmpeg, name, device.unwrap_or(""), kind);
    if let Some(hit) = HW_PROBE_CACHE.lock().get(&key).cloned() {
        return hit;
    }
    let info = hw_encoder_info(name, device);
    let result: (bool, String) = if let Some(info) = info.as_ref().filter(|i| i.hwaccel) {
        if !ffmpeg_encoder_list(ffmpeg).contains(name) {
            (false, "encoder não listado pelo FFmpeg".into())
        } else {
            let (pre, vargs) = build_video_spec(info, kind, &EncodeParams::probe(), true);
            let mut args: Vec<String> = vec![
                "-hide_banner".into(), "-loglevel".into(), "error".into(), "-nostats".into(),
            ];
            args.extend(pre);
            args.extend([
                "-f".into(), "lavfi".into(), "-i".into(), "color=c=black:s=320x240:r=30:d=0.2".into(),
            ]);
            args.extend(vargs);
            args.extend(["-an".into(), "-f".into(), "null".into(), "-".into()]);
            let child = Command::new(ffmpeg)
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .env("AV_LOG_FORCE_NOCOLOR", "1")
                .spawn();
            match child {
                Ok(c) => match run_with_timeout(c, Duration::from_secs(8)) {
                    Some(out) if out.status.success() => (true, String::new()),
                    Some(out) => {
                        let raw = String::from_utf8_lossy(&out.stderr);
                        let msg = raw.lines().map(|l| l.trim()).filter(|l| !l.is_empty()).rev().take(2).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ");
                        (false, if msg.is_empty() { "falha no teste do encoder".into() } else { msg.chars().take(240).collect() })
                    }
                    None => (false, "tempo limite no teste do encoder".into()),
                },
                Err(e) => (false, format!("falha ao executar FFmpeg: {}", e)),
            }
        }
    } else {
        (false, "encoder de hardware desconhecido".into())
    };
    if !result.0 {
        util::log_line("engine", &format!("[ffmpeg] {} ({}) indisponível: {}", name, kind, result.1));
    }
    let cache_key = if info.as_ref().map(|i| i.family == "vaapi").unwrap_or(false) {
        format!("{}|{}|{}|{}", ffmpeg, name, info.as_ref().and_then(|i| i.device.clone()).unwrap_or_default(), kind)
    } else {
        key
    };
    HW_PROBE_CACHE.lock().insert(cache_key, result.clone());
    result
}

fn resolve_video_encoder(kind: &str, requested: &str, codec_pref: &str, ffmpeg: &str) -> VideoEncoder {
    let req = requested.trim();
    let env_pref = std::env::var("LIVECORE_HW_ENCODER").unwrap_or_default().trim().to_ascii_lowercase();
    let prefs: Vec<&str> = if !env_pref.is_empty()
        && matches!(env_pref.as_str(), "0" | "off" | "none" | "no" | "false" | "x264" | "libx264" | "software" | "cpu")
    {
        vec!["x264"]
    } else if env_pref.contains("vaapi") || env_pref.contains("va-api") {
        vec!["vaapi", "x264"]
    } else if env_pref.contains("nvenc") || env_pref.contains("nvidia") {
        vec!["nvenc", "x264"]
    } else if req.to_ascii_lowercase().contains("x264")
        || req.to_ascii_lowercase().contains("software")
        || req.to_ascii_lowercase().contains("cpu")
    {
        vec!["x264"]
    } else if req.to_ascii_lowercase().contains("nvenc") || req.to_ascii_lowercase().contains("nvidia") {
        vec!["nvenc", "vaapi", "x264"]
    } else if req.to_ascii_lowercase().contains("vaapi")
        || req.to_ascii_lowercase().contains("hardware")
        || req.to_ascii_lowercase().contains("amd")
        || req.to_ascii_lowercase().contains("intel")
    {
        vec!["vaapi", "nvenc", "x264"]
    } else {
        vec!["nvenc", "vaapi", "x264"]
    };
    let lower = req.to_ascii_lowercase();
    let cp = codec_pref.trim().to_ascii_lowercase();
    let want_hevc = kind == "record"
        && if matches!(cp.as_str(), "hevc" | "h265" | "h.265") {
            true
        } else if matches!(cp.as_str(), "h264" | "avc" | "h.264") {
            false
        } else {
            lower.contains("h.265") || lower.contains("h265") || lower.contains("hevc")
        };

    for pref in prefs {
        if pref == "x264" {
            return hw_encoder_info("libx264", None).expect("libx264");
        }
        if pref == "nvenc" {
            let names: &[&str] = if want_hevc { &["hevc_nvenc", "h264_nvenc"] } else { &["h264_nvenc"] };
            for name in names {
                if probe_hardware_encoder(ffmpeg, name, None, kind).0 {
                    if let Some(info) = hw_encoder_info(name, None) {
                        return info;
                    }
                }
            }
        } else if pref == "vaapi" {
            let Some(device) = find_vaapi_device() else { continue };
            let names: &[&str] = if want_hevc { &["hevc_vaapi", "h264_vaapi"] } else { &["h264_vaapi"] };
            for name in names {
                if probe_hardware_encoder(ffmpeg, name, Some(&device), kind).0 {
                    if let Some(info) = hw_encoder_info(name, Some(&device)) {
                        return info;
                    }
                }
            }
        }
    }
    hw_encoder_info("libx264", None).expect("libx264")
}

struct Encoder {
    child: Child,
    vstdin: Option<ChildStdin>,
    awrite: Option<File>,
    stderr_tail: Arc<Mutex<VecDeque<String>>>,
    pid: i32,
}

fn dup_high(fd: RawFd) -> RawFd {
    unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) }
}

impl Encoder {
    fn spawn(
        kind: &str,
        target: &str,
        enc: &VideoEncoder,
        p: &EncodeParams,
    ) -> Result<Encoder, String> {
        let ffmpeg = util::find_ffmpeg();
        let mut fds = [0 as RawFd; 2];
        if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
            return Err("falha ao criar pipe de áudio".to_string());
        }
        // fds[0] = ponta de leitura (vai para o fd 3 do FFmpeg); fds[1] = escrita (fica no pai).
        let read_fd = dup_high(fds[0]);
        let write_fd = dup_high(fds[1]);
        unsafe {
            libc::close(fds[0]);
            libc::close(fds[1]);
        }
        if read_fd < 0 || write_fd < 0 {
            return Err("falha ao duplicar descritores do pipe de áudio".to_string());
        }

        let k = p.bitrate_kbps.clamp(800, 40000);
        let fps = p.fps.clamp(1, 120);
        let audio_kbps = p.audio_kbps.clamp(64, 320);
        let (pre_args, video_args) = build_video_spec(enc, kind, p, false);
        let mut args: Vec<String> = vec![
            "-hide_banner".into(), "-loglevel".into(), "warning".into(), "-nostats".into(), "-y".into(),
        ];
        args.extend(pre_args);
        args.extend([
            // `-probesize 32 -analyzeduration 0`: o formato de entrada é conhecido (rawvideo /
            // s16le) e o pipe de áudio recebe dados em tempo real; com a sondagem padrão
            // (5 MB / 5 s) o FFmpeg ficava segundos no probe antes de abrir a saída, e o
            // `write` do vídeo bloqueava (gravação caía para ~28 fps).
            "-probesize".into(), "32".into(), "-analyzeduration".into(), "0".into(),
            "-f".into(), "rawvideo".into(), "-pix_fmt".into(), "rgba".into(),
            "-s".into(), format!("{}x{}", p.width, p.height), "-r".into(), fps.to_string(), "-i".into(), "pipe:0".into(),
            "-probesize".into(), "32".into(), "-analyzeduration".into(), "0".into(),
            "-f".into(), "s16le".into(), "-ar".into(), "48000".into(), "-ac".into(), "2".into(), "-i".into(), "pipe:3".into(),
            "-map".into(), "0:v:0".into(), "-map".into(), "1:a:0".into(),
        ]);
        args.extend(video_args);
        args.extend([
            "-r".into(), fps.to_string(), "-fps_mode".into(), "cfr".into(),
            "-c:a".into(), "aac".into(), "-b:a".into(), format!("{}k", audio_kbps), "-ar".into(), "48000".into(), "-ac".into(), "2".into(),
        ]);
        let lower = target.to_ascii_lowercase();
        if kind == "record" {
            args.extend(["-movflags".into(), "+faststart".into(), "-f".into(), "mp4".into(), target.to_string()]);
        } else if lower.starts_with("srt://") {
            args.extend(["-f".into(), "mpegts".into(), target.to_string()]);
        } else {
            args.extend(["-f".into(), "flv".into(), "-flvflags".into(), "no_duration_filesize".into()]);
            if lower.starts_with("rtmp") {
                args.extend(["-rtmp_live".into(), "live".into()]);
            }
            args.push(target.to_string());
        }

        let mut cmd = Command::new(&ffmpeg);
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .env("AV_LOG_FORCE_NOCOLOR", "1");
        unsafe {
            cmd.pre_exec(move || {
                // O filho lê o áudio pelo fd 3 (pipe:3): dup2 da ponta de leitura (limpa CLOEXEC).
                if libc::dup2(read_fd, 3) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        let mut child = match cmd.spawn() {
            Ok(c) => c,
            Err(e) => {
                unsafe {
                    libc::close(read_fd);
                    libc::close(write_fd);
                }
                return Err(format!("falha ao iniciar FFmpeg ({}): {}", ffmpeg, e));
            }
        };
        unsafe {
            libc::close(read_fd);
        }
        let awrite = unsafe { File::from_raw_fd(write_fd) };
        let vstdin = child.stdin.take();
        let stderr = child.stderr.take();
        let tail: Arc<Mutex<VecDeque<String>>> = Arc::new(Mutex::new(VecDeque::new()));
        let pid = child.id() as i32;
        if let Some(se) = stderr {
            let tail2 = tail.clone();
            let tag = format!("ffmpeg-{}", kind);
            let _ = thread::Builder::new().name(format!("lc-{}-stderr", kind)).spawn(move || {
                let rd = BufReader::new(se);
                for line in rd.lines().map_while(Result::ok) {
                    let l = line.trim().to_string();
                    if l.is_empty() {
                        continue;
                    }
                    {
                        let mut t = tail2.lock();
                        if t.len() >= 24 {
                            t.pop_front();
                        }
                        t.push_back(l.clone());
                    }
                    util::log_line(&tag, &l);
                }
            });
        }
        util::log_line("engine", &format!(
            "FFmpeg iniciado ({}, {}x{}@{}, {} kbps, encoder {}{}) → {}",
            kind, p.width, p.height, fps, k, enc.name, if enc.hwaccel { " [HW]" } else { "" }, mask_target(target)
        ));
        Ok(Encoder { child, vstdin, awrite: Some(awrite), stderr_tail: tail, pid })
    }

    fn err_tail(&self) -> String {
        let t = self.stderr_tail.lock();
        t.iter().rev().take(4).cloned().collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | ")
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

fn mask_target(target: &str) -> String {
    if let Some(pos) = target.find("://") {
        let scheme = &target[..pos + 3];
        let rest = &target[pos + 3..];
        if let Some(slash) = rest.find('/') {
            return format!("{}{}/••••", scheme, &rest[..slash]);
        }
    }
    target.to_string()
}

/* ========================================================================== */
/* Sessão                                                                     */
/* ========================================================================== */

struct SessionCtl {
    stop: AtomicBool,
    paused: AtomicBool,
    pid: AtomicI32,
    result: Mutex<Option<Value>>,
    out_path: Mutex<Option<String>>,
}

pub struct EngineManager {
    app: AppHandle,
    hub: Arc<CaptureHub>,
    audio: Arc<AudioHub>,
    shared: Arc<RwLock<Value>>,
    sessions: Mutex<HashMap<String, (Arc<SessionCtl>, Option<JoinHandle<()>>)>>,
}

impl EngineManager {
    pub fn new(app: AppHandle, hub: Arc<CaptureHub>, audio: Arc<AudioHub>) -> Arc<Self> {
        // O misturador interno roda sempre: os VU meters recebem níveis mesmo sem sessão.
        let emit_app = app.clone();
        audio.set_levels_callback(Arc::new(move |lv: Value| {
            let _ = emit_app.emit("audio-levels", lv);
        }));
        Arc::new(EngineManager {
            app,
            hub,
            audio,
            shared: Arc::new(RwLock::new(json!({
                "theme": "dark",
                "resolution": {"w": 1920, "h": 1080},
                "items": []
            }))),
            sessions: Mutex::new(HashMap::new()),
        })
    }

    pub fn scene(&self) -> Value {
        self.shared.read().clone()
    }

    /// Atualiza a cena vigente, (re)configura fontes de áudio e webcams referenciadas.
    pub fn update_scene(&self, scene: &Value) -> Value {
        let mut next = scene.clone();
        if !next.is_object() {
            return json!({"ok": false, "error": "cena inválida"});
        }
        // Nunca deixa a resolução sair da faixa segura do compositor.
        let (w, h) = scene_dims(&next);
        next["resolution"] = json!({"w": w, "h": h});
        *(self.shared.write()) = next.clone();
        let (_mix, cfg) = mix_from_scene(&next);
        self.audio.apply(&cfg);
        // Webcams V4L2 referenciadas pela cena (chaves "webcam:<dev>").
        let mut wanted: Vec<String> = Vec::new();
        if let Some(items) = next.get("items").and_then(|v| v.as_array()) {
            for it in items {
                if let Some(key) = it.get("captureKey").and_then(|v| v.as_str()) {
                    if let Some(dev) = key.strip_prefix("webcam:") {
                        if !wanted.iter().any(|d| d == dev) {
                            wanted.push(dev.to_string());
                        }
                    }
                }
            }
        }
        let active = self.any_active();
        for dev in &wanted {
            self.hub.ensure_webcam(dev);
        }
        if !active {
            // Fora de sessões, libera webcams que saíram da cena.
            for key in self.hub.webcam_keys() {
                if let Some(dev) = key.strip_prefix("webcam:") {
                    if !wanted.iter().any(|d| d == dev) {
                        self.hub.stop_webcam(dev);
                    }
                }
            }
        }
        json!({"ok": true, "audio": self.audio.levels(), "synthetic": self.audio.is_synthetic()})
    }

    pub fn any_active(&self) -> bool {
        self.sessions.lock().values().any(|(c, _)| !c.stop.load(Ordering::Relaxed))
    }

    pub fn status(&self) -> Value {
        let mut out = serde_json::Map::new();
        for (k, (c, _)) in self.sessions.lock().iter() {
            out.insert(k.clone(), json!({
                "active": !c.stop.load(Ordering::Relaxed),
                "paused": c.paused.load(Ordering::Relaxed),
                "path": *c.out_path.lock(),
            }));
        }
        json!({ "sessions": out, "slots": self.hub.slots_snapshot(), "audio": self.audio.levels() })
    }

    pub fn start(self: &Arc<Self>, kind: &str, opts: Value) -> Value {
        if kind != "record" && kind != "live" {
            return json!({"ok": false, "error": format!("tipo de sessão inválido: {}", kind)});
        }
        {
            let sessions = self.sessions.lock();
            if let Some((ctl, j)) = sessions.get(kind) {
                let finished = j.as_ref().map(|h| h.is_finished()).unwrap_or(true);
                if !finished && !ctl.stop.load(Ordering::Relaxed) {
                    return json!({"ok": false, "error": format!("sessão '{}' já está em execução", kind)});
                }
            }
        }
        // Limpa entrada antiga, se houver.
        if let Some((_, old)) = self.sessions.lock().remove(kind) {
            if let Some(j) = old {
                let _ = j.join();
            }
        }
        if let Some(scene) = opts.get("scene") {
            self.update_scene(scene);
        }
        // Descarta áudio antigo do anel de mixagem: a sessão começa com o bloco mais recente.
        self.audio.begin_session();
        let scene = self.scene();
        let (w, h) = scene_dims(&scene);
        let bitrate_kbps = opts
            .get("bitrateKbps")
            .and_then(|v| v.as_u64())
            .or_else(|| scene.get("bitrate").and_then(|v| v.as_u64()))
            .unwrap_or(6000) as u32;
        let requested_encoder = opts.get("encoder").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let codec_pref = opts.get("codec").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let crf = opts.get("crf").and_then(|v| v.as_u64()).unwrap_or(20).clamp(0, 51) as u32;
        // Gravação configurável: FPS (10–60), GOP, áudio, preset e resolução de saída.
        // Transmissão ao vivo permanece em 60 fps CFR.
        let session_fps = if kind == "live" {
            OUTPUT_FPS as u32
        } else {
            opts.get("fps").and_then(|v| v.as_u64()).unwrap_or(60).clamp(10, 60) as u32
        };
        let gop_seconds = opts.get("gopSeconds").and_then(|v| v.as_u64()).unwrap_or(2).clamp(1, 10) as u32;
        let audio_kbps = opts.get("audioKbps").and_then(|v| v.as_u64()).unwrap_or(160).clamp(64, 320) as u32;
        let nvenc_preset = opts.get("preset").and_then(|v| v.as_str()).map(|s| s.to_string());
        let x264_preset = opts.get("x264Preset").and_then(|v| v.as_str()).map(|s| s.to_string());
        let scale = match (
            opts.get("scaleW").and_then(|v| v.as_u64()),
            opts.get("scaleH").and_then(|v| v.as_u64()),
        ) {
            (Some(sw), Some(sh)) if sw >= 160 && sh >= 120 && !(sw == w as u64 && sh == h as u64) => {
                Some(((sw as u32 & !1).max(160), (sh as u32 & !1).max(120)))
            }
            _ => None,
        };
        let ffmpeg_bin = util::find_ffmpeg();
        let video_enc = resolve_video_encoder(kind, &requested_encoder, &codec_pref, &ffmpeg_bin);
        let start_enc_name = video_enc.name.clone();
        let start_hwaccel = video_enc.hwaccel;
        let start_codec = video_enc.codec.to_string();
        let params = EncodeParams {
            width: w,
            height: h,
            bitrate_kbps,
            crf,
            fps: session_fps,
            gop_seconds,
            audio_kbps,
            nvenc_preset,
            x264_preset,
            scale,
        };
        let (out_w, out_h) = scale.unwrap_or((w, h));

        let mut out_path: Option<String> = None;
        let target: String;
        if kind == "record" {
            let dir = util::resolve_record_dir(opts.get("dir").and_then(|v| v.as_str()));
            let mut name = format!("Livecore_{}.mp4", util::timestamp());
            let mut path = dir.join(&name);
            let mut n = 1;
            while path.exists() {
                name = format!("Livecore_{}_{}.mp4", util::timestamp(), n);
                path = dir.join(&name);
                n += 1;
            }
            let p = path.to_string_lossy().to_string();
            out_path = Some(p.clone());
            target = p;
        } else {
            let url = opts.get("url").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
            let lower = url.to_ascii_lowercase();
            if !(lower.starts_with("rtmp://") || lower.starts_with("rtmps://") || lower.starts_with("srt://")) {
                return json!({"ok": false, "error": "URL de transmissão inválida (use rtmp://, rtmps:// ou srt://)"});
            }
            target = url;
        }

        let ctl = Arc::new(SessionCtl {
            stop: AtomicBool::new(false),
            paused: AtomicBool::new(false),
            pid: AtomicI32::new(0),
            result: Mutex::new(None),
            out_path: Mutex::new(out_path.clone()),
        });
        let mgr = Arc::clone(self);
        let ctl2 = Arc::clone(&ctl);
        let kind_s = kind.to_string();
        let target_s = target.clone();
        let out_path_s = out_path.clone();
        let join = thread::Builder::new()
            .name(format!("lc-engine-{}", kind))
            .spawn(move || {
                run_session(mgr, ctl2, kind_s, target_s, video_enc, params, out_path_s);
            })
            .ok();
        if join.is_none() {
            return json!({"ok": false, "error": "não foi possível criar a thread do motor"});
        }
        self.sessions.lock().insert(kind.to_string(), (ctl, join));
        // Sessão ativa: captura na taxa da sessão + decodificação RGBA ligadas.
        self.hub.session_begin(session_fps);
        // Para gravação, confirma que o FFmpeg abriu o arquivo (evita reportar sucesso falso).
        if kind == "record" {
            let deadline = Instant::now() + Duration::from_millis(1500);
            loop {
                {
                    let s = self.sessions.lock();
                    if let Some((c, _)) = s.get(kind) {
                        if let Some(res) = c.result.lock().clone() {
                            if res.get("ok").and_then(|v| v.as_bool()) == Some(false) {
                                return res;
                            }
                        }
                        if c.pid.load(Ordering::Relaxed) > 0 {
                            break;
                        }
                    }
                }
                if Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
        }
        let mut resp = json!({
            "ok": true, "kind": kind, "width": w, "height": h, "outWidth": out_w, "outHeight": out_h,
            "fps": session_fps, "bitrateKbps": bitrate_kbps, "encoder": start_enc_name,
            "hwaccel": start_hwaccel, "codec": start_codec, "crf": crf,
            "gopSeconds": gop_seconds, "audioKbps": audio_kbps
        });
        if let Some(p) = out_path {
            resp["path"] = json!(p);
        }
        resp
    }

    pub fn pause(&self, kind: &str, paused: bool) -> Value {
        let sessions = self.sessions.lock();
        if let Some((ctl, _)) = sessions.get(kind) {
            ctl.paused.store(paused, Ordering::SeqCst);
            json!({"ok": true, "kind": kind, "paused": paused})
        } else {
            json!({"ok": false, "error": "sessão não está em execução", "alreadyStopped": true})
        }
    }

    pub fn stop(&self, kind: &str) -> Value {
        let entry = self.sessions.lock().remove(kind);
        let Some((ctl, join)) = entry else {
            return json!({"ok": true, "alreadyStopped": true, "kind": kind});
        };
        if ctl.stop.swap(true, Ordering::SeqCst) {
            // já estava parando
        }
        let mut join = join;
        if let Some(j) = join.take() {
            // Espera o encerramento limpo (FFmpeg finaliza o MP4). Se travar, encerra o filho.
            let deadline = Instant::now() + Duration::from_secs(6);
            while !j.is_finished() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(15));
            }
            if !j.is_finished() {
                let pid = ctl.pid.load(Ordering::Relaxed);
                if pid > 0 {
                    unsafe {
                        libc::kill(pid, libc::SIGTERM);
                    }
                }
            }
            let _ = j.join();
        }
        let res = ctl.result.lock().clone().unwrap_or_else(|| json!({"ok": true, "kind": kind}));
        res
    }

    pub fn shutdown(&self) {
        let kinds: Vec<String> = self.sessions.lock().keys().cloned().collect();
        for k in kinds {
            let _ = self.stop(&k);
        }
    }
}

/* ========================================================================== */
/* Laço da sessão                                                             */
/* ========================================================================== */

fn lookup_frame(hub: &Arc<CaptureHub>, key: &str) -> Option<Arc<crate::capture::Frame>> {
    if let Some(dev) = key.strip_prefix("webcam:") {
        return hub.ensure_webcam(dev).latest();
    }
    hub.slot(key).and_then(|s| s.latest())
}

#[allow(clippy::too_many_arguments)]
fn run_session(
    mgr: Arc<EngineManager>,
    ctl: Arc<SessionCtl>,
    kind: String,
    target: String,
    video_enc: VideoEncoder,
    params: EncodeParams,
    out_path: Option<String>,
) {
    let app = mgr.app.clone();
    let hub = mgr.hub.clone();
    let audio = mgr.audio.clone();
    let shared = mgr.shared.clone();
    let started = Instant::now();
    let (w, h) = (params.width, params.height);
    // Gravação com resolução reduzida: compõe direto na resolução de saída
    // (ex.: 1280x720) em vez de compor em 1920x1080 e escalar no FFmpeg.
    // Corta composição, cópia e tráfego no pipe na proporção da área.
    let (tw, th) = if kind == "record" {
        params.scale.map(|(sw, sh)| (sw & !1, sh & !1)).unwrap_or((w, h))
    } else {
        (w, h)
    };
    let enc_params = EncodeParams {
        width: tw,
        height: th,
        scale: None,
        ..params.clone()
    };
    let session_fps = params.fps.max(1);
    let frame_nanos = 1_000_000_000u64 / session_fps as u64;

    let mut enc_info = video_enc;
    let mut fallback_reason: Option<String> = None;
    let mut enc = match Encoder::spawn(&kind, &target, &enc_info, &enc_params) {
        Ok(e) => e,
        Err(e) if enc_info.hwaccel => {
            let from = enc_info.name.clone();
            let reason = e.clone();
            util::log_line("engine", &format!("[{}] encoder de hardware {} falhou ({}); usando libx264", kind, from, reason));
            let _ = app.emit("engine-event", json!({"kind": kind, "type": "fallback", "from": from, "to": "libx264", "message": reason}));
            let x = hw_encoder_info("libx264", None).expect("libx264");
            match Encoder::spawn(&kind, &target, &x, &enc_params) {
                Ok(e2) => {
                    enc_info = x;
                    fallback_reason = Some(reason);
                    e2
                }
                Err(e3) => {
                    util::log_line("engine", &format!("[{}] {}", kind, e3));
                    let res = json!({"ok": false, "kind": kind, "error": e3, "path": out_path});
                    *ctl.result.lock() = Some(res.clone());
                    let _ = app.emit("engine-event", json!({"kind": kind, "type": "error", "message": e3}));
                    return;
                }
            }
        }
        Err(e) => {
            util::log_line("engine", &format!("[{}] {}", kind, e));
            let res = json!({"ok": false, "kind": kind, "error": e, "path": out_path});
            *ctl.result.lock() = Some(res.clone());
            let _ = app.emit("engine-event", json!({"kind": kind, "type": "error", "message": e}));
            return;
        }
    };
    ctl.pid.store(enc.pid, Ordering::Relaxed);
    // Saúde do encoder de hardware: até 12 quadros (ou 1,5 s) mantém um replay
    // curto em RGBA para refazer o início em libx264 sem buraco perceptível.
    let mut enc_healthy = !enc_info.hwaccel;
    let mut enc_spawn_at = Instant::now();
    let mut enc_spawn_frames: u64 = 0;
    let mut fallback_used = fallback_reason.is_some();
    let frame_bytes = (tw as usize).saturating_mul(th as usize).saturating_mul(4).max(1);
    let replay_cap = (48usize * 1024 * 1024 / frame_bytes).clamp(2, 96);
    let mut replay_frames: VecDeque<Vec<u8>> = VecDeque::new();
    // Aviso (fora do laço de vídeo, sem bloquear o relógio de 60 Hz) quando a
    // extensão Blur my Shell está ativa: durante screencast no GNOME/NVIDIA ela
    // vaza memória do gnome-shell e pode causar OOM/tela preta.
    let blur_flag = Arc::new(AtomicBool::new(false));
    {
        let app_b = app.clone();
        let kind_b = kind.clone();
        let flag = blur_flag.clone();
        let _ = thread::Builder::new().name("lc-blur-check".into()).spawn(move || {
            thread::sleep(Duration::from_millis(1200));
            if blur_my_shell_enabled() {
                flag.store(true, Ordering::Relaxed);
                let msg = "Extensão Blur my Shell ativa: durante a captura de tela ela vaza memória do gnome-shell (risco de tela preta/OOM). Atualize-a ou desative-a em Extensões do GNOME antes de transmitir.";
                util::log_line("memory-guard", &format!("[{}] {}", kind_b, msg));
                let _ = app_b.emit("engine-event", json!({"kind": kind_b, "type": "warning", "message": msg}));
            }
        });
    }
    let audio_pipe: Arc<Mutex<Option<File>>> = Arc::new(Mutex::new(enc.awrite.take()));

    let connected_msg = if kind == "live" {
        Some(json!({"kind": kind, "type": "connected", "target": mask_target(&target)}))
    } else {
        None
    };
    if let Some(c) = connected_msg {
        let _ = app.emit("engine-event", c);
    }

    // ---- thread de áudio (blocos de 20 ms) ----
    let audio_stop = Arc::new(AtomicBool::new(false));
    let audio_join = {
        let stop = audio_stop.clone();
        let pipe = audio_pipe.clone();
        let ctl = ctl.clone();
        let shared = shared.clone();
        let audio = audio.clone();
        thread::Builder::new().name(format!("lc-{}-audio", kind)).spawn(move || {
            let mut next = Instant::now();
            let silence = vec![0u8; crate::audio::BLOCK_SAMPLES * 2];
            while !stop.load(Ordering::Relaxed) {
                next += AUDIO_BLOCK;
                let pcm = if ctl.paused.load(Ordering::Relaxed) {
                    // Em pausa o anel de mixagem é descartado para não acumular áudio antigo.
                    audio.flush_mix();
                    silence.clone()
                } else {
                    let (mix, _cfg) = mix_from_scene(&shared.read());
                    audio.next_mix_block(&mix)
                };
                {
                    let mut g = pipe.lock();
                    let ok = match g.as_mut() {
                        Some(f) => f.write_all(&pcm).is_ok(),
                        None => false,
                    };
                    if !ok {
                        // Pipe fechado (FFmpeg encerrou): a thread de vídeo cuida de erro/reconexão.
                        if stop.load(Ordering::Relaxed) {
                            break;
                        }
                    }
                }
                let now = Instant::now();
                if next > now {
                    thread::sleep(next - now);
                } else if now.duration_since(next) > Duration::from_millis(200) {
                    next = now;
                }
            }
            // Fecha o pipe de áudio para o FFmpeg finalizar o muxer.
            *pipe.lock() = None;
        }).ok()
    };

    // ---- thread de vídeo (relógio absoluto de 60 Hz) ----
    let mut composer = Composer::new();
    let cur_w = w;
    let cur_h = h;
    let mut last_frame: Vec<u8> = vec![0u8; (tw as usize) * (th as usize) * 4];
    // Primeiro quadro: compõe já no início para não enviar quadro preto.
    {
        let scene = shared.read().clone();
        composer.render_into_target(&scene, &|key| lookup_frame(&hub, key), &mut last_frame, tw, th);
    }

    let mut frames_written: u64 = 0;
    let mut late_ticks: u64 = 0;
    let mut reconnects: u32 = 0;
    let mut next_tick = Instant::now();
    let mut last_stats = Instant::now();
    let mut frames_at_stats = 0u64;
    let mut bytes_at_stats = file_size(out_path.as_deref());
    let mut compose_ms: f32 = 0.0;
    let mut write_ms_total: f64 = 0.0;
    let mut write_ms_max: f64 = 0.0;
    let mut ticks_total: u64 = 0;
    let mut fatal: Option<String> = None;
    let mut mem_guard = MemoryGuard::new(blur_flag.clone());
    let expected = frame_period(session_fps);

    'outer: loop {
        if ctl.stop.load(Ordering::Relaxed) {
            break;
        }
        let now = Instant::now();
        if now < next_tick {
            let wait = (next_tick - now).min(Duration::from_millis(3));
            thread::sleep(wait);
            continue;
        }
        // Atraso grande (máquina travada/pausa do sistema): ressincroniza o relógio sem rajada.
        if now.duration_since(next_tick) > Duration::from_millis(1500) {
            let behind = (now.duration_since(next_tick).as_nanos() as f64 / frame_nanos as f64).ceil() as u64;
            late_ticks += behind;
            next_tick = now;
        }

        let paused = ctl.paused.load(Ordering::Relaxed);
        let mut guard = 0;
        let mut composed_this_iter = false;
        while Instant::now() >= next_tick && !ctl.stop.load(Ordering::Relaxed) {
            if guard >= 6 {
                // Não deixa o atraso virar rajada: pula para o relógio atual e conta os ticks perdidos.
                let now2 = Instant::now();
                let behind = (now2.duration_since(next_tick).as_nanos() as f64 / frame_nanos as f64).ceil() as u64;
                late_ticks += behind.max(1);
                next_tick = now2;
                break;
            }
            guard += 1;
            // Compõe uma única vez por iteração; ticks atrasados reenviam o último quadro compilado.
            if !paused && !composed_this_iter {
                composed_this_iter = true;
                let scene = shared.read().clone();
                let (sw, sh) = scene_dims(&scene);
                if (sw, sh) != (cur_w, cur_h) {
                    // Mudança de resolução no meio da sessão: mantém a resolução de saída atual
                    // (o compositor recorta para o quadro atual) para não quebrar o fluxo CFR.
                    let mut fixed = scene.clone();
                    fixed["resolution"] = json!({"w": cur_w, "h": cur_h});
                    composer.render_into_target(&fixed, &|key| lookup_frame(&hub, key), &mut last_frame, tw, th);
                } else {
                    let t0 = Instant::now();
                    composer.render_into_target(&scene, &|key| lookup_frame(&hub, key), &mut last_frame, tw, th);
                    compose_ms = t0.elapsed().as_secs_f32() * 1000.0;
                }
            }

            // Escreve o quadro no FFmpeg; em falha de transmissão ao vivo, tenta reconectar.
            let tw = Instant::now();
            let mut write_ok = match enc.vstdin.as_mut() {
                Some(stdin) => stdin.write_all(&last_frame).and_then(|_| stdin.flush()).is_ok(),
                None => false,
            };
            let wms = tw.elapsed().as_secs_f64() * 1000.0;
            write_ms_total += wms;
            if wms > write_ms_max {
                write_ms_max = wms;
            }
            ticks_total += 1;
            if write_ok && !enc.alive() {
                write_ok = false;
            }
            if write_ok && enc_info.hwaccel && !enc_healthy {
                enc_spawn_frames += 1;
                if replay_frames.len() >= replay_cap {
                    replay_frames.pop_front();
                }
                replay_frames.push_back(last_frame.clone());
                if enc_spawn_frames >= 12 || enc_spawn_at.elapsed() >= Duration::from_millis(1500) {
                    enc_healthy = true;
                    replay_frames.clear();
                }
            }
            if !write_ok {
                if ctl.stop.load(Ordering::Relaxed) {
                    break;
                }
                let tail = enc.err_tail();
                // Encoder de hardware quebrou antes de estabilizar: troca para libx264
                // reenviando os últimos quadros compostos.
                if !enc_healthy && enc_info.hwaccel && !fallback_used {
                    fallback_used = true;
                    let from = enc_info.name.clone();
                    let reason = if tail.is_empty() { "encoder de hardware falhou".to_string() } else { tail.clone() };
                    util::log_line("engine", &format!("[{}] fallback automático {} → libx264: {}", kind, from, reason));
                    let _ = app.emit("engine-event", json!({"kind": kind, "type": "fallback", "from": from, "to": "libx264", "message": reason}));
                    *audio_pipe.lock() = None;
                    enc.vstdin = None;
                    let _ = enc.child.kill();
                    let _ = enc.child.wait();
                    let x = hw_encoder_info("libx264", None).expect("libx264");
                    match Encoder::spawn(&kind, &target, &x, &enc_params) {
                        Ok(mut e2) => {
                            ctl.pid.store(e2.pid, Ordering::Relaxed);
                            *audio_pipe.lock() = e2.awrite.take();
                            if let Some(stdin) = e2.vstdin.as_mut() {
                                for f in replay_frames.drain(..) {
                                    if stdin.write_all(&f).is_err() {
                                        break;
                                    }
                                }
                                let _ = stdin.flush();
                            }
                            replay_frames.clear();
                            enc = e2;
                            enc_info = x;
                            enc_healthy = true;
                            fallback_reason = Some(reason);
                            next_tick = Instant::now();
                            continue;
                        }
                        Err(e) => {
                            fatal = Some(format!("Falha ao iniciar libx264 após fallback: {}", e));
                            break 'outer;
                        }
                    }
                }
                if kind == "live" && reconnects < MAX_RECONNECT {
                    reconnects += 1;
                    util::log_line("engine", &format!("[live] conexão perdida ({}); reconexão {}/{}", tail, reconnects, MAX_RECONNECT));
                    let _ = app.emit("engine-event", json!({
                        "kind": kind, "type": "warning",
                        "message": format!("Conexão perdida. Tentando reconectar ({}/{})...", reconnects, MAX_RECONNECT),
                        "reconnecting": true, "attempt": reconnects
                    }));
                    // Encerra o FFmpeg antigo e fecha os pipes.
                    *audio_pipe.lock() = None;
                    enc.vstdin = None;
                    let _ = enc.child.kill();
                    let _ = enc.child.wait();
                    // Espera 2 s (interrompível pelo stop).
                    let wait_until = Instant::now() + Duration::from_secs(2);
                    while Instant::now() < wait_until && !ctl.stop.load(Ordering::Relaxed) {
                        thread::sleep(Duration::from_millis(50));
                    }
                    if ctl.stop.load(Ordering::Relaxed) {
                        break 'outer;
                    }
                    match Encoder::spawn(&kind, &target, &enc_info, &enc_params) {
                        Ok(mut e2) => {
                            ctl.pid.store(e2.pid, Ordering::Relaxed);
                            *audio_pipe.lock() = e2.awrite.take();
                            enc = e2;
                            enc_healthy = !enc_info.hwaccel;
                            enc_spawn_at = Instant::now();
                            enc_spawn_frames = 0;
                            replay_frames.clear();
                            next_tick = Instant::now();
                            let _ = app.emit("engine-event", json!({"kind": kind, "type": "connected", "target": mask_target(&target), "reconnected": true}));
                            util::log_line("engine", &format!("[live] reconectado (tentativa {})", reconnects));
                            break; // sai do laço interno e volta ao relógio
                        }
                        Err(e) => {
                            util::log_line("engine", &format!("[live] falha na reconexão {}: {}", reconnects, e));
                            if reconnects >= MAX_RECONNECT {
                                fatal = Some(format!("Falha ao reconectar após {} tentativas: {}", reconnects, e));
                                break 'outer;
                            }
                            next_tick = Instant::now();
                            continue;
                        }
                    }
                }
                let msg = if tail.is_empty() {
                    "FFmpeg encerrou inesperadamente.".to_string()
                } else {
                    format!("FFmpeg encerrou: {}", tail)
                };
                fatal = Some(msg);
                break 'outer;
            }

            frames_written += 1;
            next_tick += expected;

            // Estatísticas a cada ~1 s.
            if last_stats.elapsed() >= Duration::from_secs(1) {
                let dt = last_stats.elapsed().as_secs_f64();
                let df = frames_written.saturating_sub(frames_at_stats);
                let fps = if dt > 0.0 { df as f64 / dt } else { 0.0 };
                let size_now = file_size(out_path.as_deref());
                let kbps = if let Some(_) = out_path {
                    let db = size_now.saturating_sub(bytes_at_stats);
                    ((db as f64 * 8.0 / 1000.0) / dt.max(0.001)).round() as u64
                } else {
                    params.bitrate_kbps as u64
                };
                bytes_at_stats = size_now;
                let st = json!({
                    "type": "stats", "kind": kind,
                    "fps": (fps * 10.0).round() / 10.0,
                    "targetFps": session_fps,
                    "kbps": kbps,
                    "speed": (fps / session_fps as f64 * 100.0).round() / 100.0,
                    "frames": frames_written,
                    "lateTicks": late_ticks,
                    "composeMs": (compose_ms * 100.0).round() / 100.0,
                    "composeAvgMs": ((composer.stats.avg_cost_ms) * 100.0).round() / 100.0,
                    "writeAvgMs": ((write_ms_total / ticks_total.max(1) as f64) * 100.0).round() / 100.0,
                    "writeMaxMs": (write_ms_max * 100.0).round() / 100.0,
                    "paused": paused,
                    "reconnects": reconnects,
                    "encoder": enc_info.name,
                    "hwaccel": enc_info.hwaccel,
                    "fallback": fallback_reason,
                    "elapsedMs": started.elapsed().as_millis() as u64,
                    "sizeBytes": size_now,
                    "slotDrops": hub.slots_snapshot(),
                });
                util::log_line(&format!("stats-{}", kind), &format!("fps={} frames={} lateTicks={} composeAvgMs={} writeAvgMs={} writeMaxMs={} kbps={} reconnects={} paused={}",
                    st["fps"], frames_written, late_ticks, st["composeAvgMs"], st["writeAvgMs"], st["writeMaxMs"], kbps, reconnects, paused));
                let _ = app.emit("engine-event", st);
                last_stats = Instant::now();
                frames_at_stats = frames_written;
                if let Some(msg) = mem_guard.check(&app, &kind) {
                    util::log_line("memory-guard", &format!("[{}] encerrando: {}", kind, msg));
                    fatal = Some(msg);
                    break 'outer;
                }
            }
            if guard >= 6 {
                break;
            }
        }
    }

    // ---- encerramento ordenado ----
    audio_stop.store(true, Ordering::Relaxed);
    // Fecha o stdin de vídeo para o FFmpeg drenar e finalizar o arquivo.
    drop(enc.vstdin.take());
    // Aguarda o FFmpeg terminar (até 8 s); se não terminar, SIGTERM.
    let wait_deadline = Instant::now() + Duration::from_secs(8);
    let mut exit_ok = true;
    let mut exit_code: Option<i32> = None;
    loop {
        match enc.child.try_wait() {
            Ok(Some(st)) => {
                exit_ok = st.success();
                exit_code = st.code();
                break;
            }
            Ok(None) => {
                if Instant::now() >= wait_deadline {
                    let _ = enc.child.kill();
                    let _ = enc.child.wait();
                    exit_ok = false;
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(_) => break,
        }
    }
    *audio_pipe.lock() = None;
    if let Some(j) = audio_join {
        let _ = j.join();
    }
    let duration_ms = started.elapsed().as_millis() as u64;
    let size = file_size(out_path.as_deref());

    let (ok, error): (bool, Option<String>) = if let Some(f) = fatal {
        (false, Some(f))
    } else if kind == "record" && !exit_ok {
        let tail = enc.err_tail();
        (false, Some(format!("FFmpeg terminou com erro (código {:?}). {}", exit_code, tail)))
    } else {
        (true, None)
    };

    let res = json!({
        "ok": ok, "kind": kind, "path": out_path, "size": size, "frames": frames_written,
        "durationMs": duration_ms, "lateTicks": late_ticks, "composeAvgMs": (composer.stats.avg_cost_ms * 100.0).round() / 100.0,
        "writeAvgMs": ((write_ms_total / ticks_total.max(1) as f64) * 100.0).round() / 100.0, "writeMaxMs": (write_ms_max * 100.0).round() / 100.0,
        "error": error, "reconnects": reconnects,
        "encoder": enc_info.name, "hwaccel": enc_info.hwaccel, "fallback": fallback_reason,
    });
    *ctl.result.lock() = Some(res.clone());
    // Sessão encerrada: volta ao modo ocioso (preview leve, sem decodificar RGBA).
    hub.session_end();
    util::log_line("engine", &format!("[{}] sessão encerrada: ok={} frames={} duração={}ms tamanho={}B erro={:?}", kind, ok, frames_written, duration_ms, size, error));
    let mut ev = res.clone();
    if let Some(obj) = ev.as_object_mut() {
        obj.insert("type".into(), json!("stopped"));
    }
    let _ = app.emit("engine-event", ev);
    if !ok {
        if let Some(e) = error {
            let _ = app.emit("engine-event", json!({"kind": kind, "type": "error", "message": e}));
        }
    }
}

fn file_size(path: Option<&str>) -> u64 {
    match path {
        Some(p) => std::fs::metadata(p).map(|m| m.len()).unwrap_or(0),
        None => 0,
    }
}

#[cfg(test)]
mod encoder_tests {
    use super::*;

    /// Teste curto e determinístico: 30 quadros 320x180 + 0,5 s de silêncio no pipe de áudio
    /// devem produzir um MP4 válido (H.264 60 fps CFR + AAC 48 kHz estéreo).
    #[test]
    fn encoder_smoke() {
        let path = "/tmp/livecore-encoder-smoke.mp4";
        let _ = std::fs::remove_file(path);
        let (w, h) = (320u32, 180u32);
        let x264 = hw_encoder_info("libx264", None).unwrap();
        let params = EncodeParams {
            width: w, height: h, bitrate_kbps: 2000, crf: 20, fps: 60, gop_seconds: 2,
            audio_kbps: 160, nvenc_preset: None, x264_preset: None, scale: None,
        };
        let mut enc = Encoder::spawn("record", path, &x264, &params).unwrap();
        let frame = vec![0u8; (w * h * 4) as usize];
        let mut aw = enc.awrite.take().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let st2 = stop.clone();
        let audio = thread::spawn(move || {
            let pcm = vec![0u8; 1920];
            for _ in 0..25 {
                if !st2.load(Ordering::Relaxed) && aw.write_all(&pcm).is_err() { break; }
                thread::sleep(Duration::from_millis(20));
            }
        });
        for _ in 0..30 {
            enc.vstdin.as_mut().unwrap().write_all(&frame).unwrap();
            thread::sleep(frame_period(60));
        }
        drop(enc.vstdin.take());
        stop.store(true, Ordering::Relaxed);
        let _ = audio.join();
        let status = enc.child.wait().unwrap();
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(path);
        assert!(status.success(), "FFmpeg saiu com {status}");
        assert!(len > 1024, "MP4 pequeno demais: {len} bytes");
    }

    /// Parâmetros configuráveis de gravação: 30 fps, saída reduzida (320x180 → 160x90),
    /// preset x264, GOP de 1 s e áudio 96 kbps. Verifica o MP4 resultante com ffprobe.
    #[test]
    fn encoder_custom_record_params_smoke() {
        let path = "/tmp/livecore-encoder-custom-smoke.mp4";
        let _ = std::fs::remove_file(path);
        let (w, h) = (320u32, 180u32);
        let x264 = hw_encoder_info("libx264", None).unwrap();
        let params = EncodeParams {
            width: w, height: h, bitrate_kbps: 2000, crf: 24, fps: 30, gop_seconds: 1,
            audio_kbps: 96, nvenc_preset: None,
            x264_preset: Some("ultrafast".into()), scale: Some((160, 90)),
        };
        let mut enc = Encoder::spawn("record", path, &x264, &params).unwrap();
        let frame = vec![0u8; (w * h * 4) as usize];
        let mut aw = enc.awrite.take().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let st2 = stop.clone();
        let audio = thread::spawn(move || {
            let pcm = vec![0u8; 1920];
            for _ in 0..12 {
                if !st2.load(Ordering::Relaxed) && aw.write_all(&pcm).is_err() { break; }
                thread::sleep(Duration::from_millis(20));
            }
        });
        for _ in 0..20 {
            enc.vstdin.as_mut().unwrap().write_all(&frame).unwrap();
            thread::sleep(frame_period(30));
        }
        drop(enc.vstdin.take());
        stop.store(true, Ordering::Relaxed);
        let _ = audio.join();
        let status = enc.child.wait().unwrap();
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        assert!(status.success(), "FFmpeg saiu com {status}");
        assert!(len > 1024, "MP4 pequeno demais: {len} bytes");
        let ffprobe = util::find_program("ffprobe").unwrap_or_else(|| "ffprobe".into());
        if let Ok(out) = Command::new(&ffprobe)
            .args([
                "-v", "error", "-select_streams", "v:0",
                "-show_entries", "stream=width,height,r_frame_rate",
                "-of", "default=noprint_wrappers=1:nokey=0",
                path,
            ])
            .output()
        {
            let txt = String::from_utf8_lossy(&out.stdout);
            assert!(txt.contains("width=160"), "largura esperada 160: {txt}");
            assert!(txt.contains("height=90"), "altura esperada 90: {txt}");
            assert!(txt.contains("r_frame_rate=30/1"), "fps esperado 30/1: {txt}");
        }
        let _ = std::fs::remove_file(path);
    }

    /// Verificação manual em hardware real: resolve o melhor encoder disponível
    /// (NVENC/VA-API/libx264) e grava um MP4 curto com ele.
    #[test]
    #[ignore]
    fn encoder_hw_smoke() {
        let ffmpeg = util::find_ffmpeg();
        let enc = resolve_video_encoder("record", "", "hevc", &ffmpeg);
        eprintln!("encoder escolhido: {} (hwaccel={})", enc.name, enc.hwaccel);
        let path = "/tmp/livecore-encoder-hw-smoke.mp4";
        let _ = std::fs::remove_file(path);
        let (w, h) = (640u32, 360u32);
        let params = EncodeParams {
            width: w, height: h, bitrate_kbps: 2000, crf: 20, fps: 60, gop_seconds: 2,
            audio_kbps: 160, nvenc_preset: None, x264_preset: None, scale: None,
        };
        let mut e = Encoder::spawn("record", path, &enc, &params).unwrap();
        let frame = vec![0u8; (w * h * 4) as usize];
        let mut aw = e.awrite.take().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let st2 = stop.clone();
        let audio = thread::spawn(move || {
            let pcm = vec![0u8; 1920];
            for _ in 0..20 {
                if !st2.load(Ordering::Relaxed) && aw.write_all(&pcm).is_err() { break; }
                thread::sleep(Duration::from_millis(20));
            }
        });
        for _ in 0..30 {
            e.vstdin.as_mut().unwrap().write_all(&frame).unwrap();
            thread::sleep(frame_period(60));
        }
        drop(e.vstdin.take());
        stop.store(true, Ordering::Relaxed);
        let _ = audio.join();
        let status = e.child.wait().unwrap();
        let len = std::fs::metadata(path).map(|m| m.len()).unwrap_or(0);
        let _ = std::fs::remove_file(path);
        assert!(status.success(), "FFmpeg saiu com {status}");
        assert!(len > 1024, "MP4 pequeno demais: {len} bytes");
    }
}
