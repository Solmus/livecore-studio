//! Motor real de gravação e transmissão.
//!
//! - Em Wayland (Automático/Portal) usa o XDG Desktop Portal ScreenCast +
//!   PipeWire através do auxiliar de captura (GStreamer), evitando a imagem
//!   preta do x11grab em sessões Wayland.
//! - Em X11 (Automático/X11) usa FFmpeg com `x11grab` + áudio do sistema.
//! - Cada trabalho é independente; a UI nunca bloqueia no seu loop (exceto
//!   parar, que aguarda o fecho limpo do MP4 por alguns ms).
//! - `auto` usa NVENC quando disponível com fallback automático para
//!   x264/x265 (FFmpeg) ou x264enc/x265enc (GStreamer); a reconexão
//!   automática da live é gerida por `poll`.

use super::*;
use std::io::{Read, Seek, SeekFrom, Write};
use std::process::{Child, Command as ProcCommand, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};
use std::sync::mpsc::{sync_channel, Receiver, SendError, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

const PORTAL_RECORD_JOB: &str = "record";
const PORTAL_LIVE_JOB: &str = "live";

pub struct FfmpegJob {
    pub child: Child,
    pub log_path: PathBuf,
    pub output_path: Option<PathBuf>,
    fallback_args: Option<Vec<String>>,
    started: Instant,
    paused: bool,
}

pub struct PortalJob {
    job_id: String,
    output_path: Option<PathBuf>,
    paused: bool,
}

/// Trabalho de gravação/transmissão que codifica a CENA COMPOSTA do Livecore
/// (renderizada em Rust para frames BGRX e entregue por pipe ao FFmpeg), em
/// vez de capturar a tela inteira pelo Portal ScreenCast.
///
/// O renderizador é partilhado por tamanho/FPS entre os trabalhos ativos
/// (ex.: gravar e transmitir ao mesmo tempo): a cena é composta UMA vez por
/// quadro e o mesmo `Arc<Vec<u32>>` é entregue aos escritores de cada job.
struct SceneRenderCtl {
    snapshot: Mutex<Option<SceneRenderSnapshot>>,
    stop: AtomicBool,
}

type SceneFrame = Arc<Vec<u32>>;

struct SceneSubscriber {
    id: u64,
    tx: SyncSender<SceneFrame>,
    paused: Arc<AtomicBool>,
}

struct SceneRenderHub {
    key: (u32, u32, u32),
    ctl: Arc<SceneRenderCtl>,
    subs: Mutex<Vec<SceneSubscriber>>,
    /// Buffers devolvidos pelos escritores depois de enviados ao FFmpeg;
    /// voltam ao pool do renderizador (alocações limitadas mesmo sob carga).
    recycle_tx: SyncSender<Vec<u32>>,
    recycle_rx: Mutex<Receiver<Vec<u32>>>,
    renderer: Mutex<Option<thread::JoinHandle<()>>>,
}

static SCENE_HUBS: OnceLock<Mutex<HashMap<(u32, u32, u32), Arc<SceneRenderHub>>>> = OnceLock::new();
static SCENE_SUB_SEQ: AtomicU64 = AtomicU64::new(1);

pub struct SceneJob {
    pub child: Child,
    pub log_path: PathBuf,
    pub output_path: Option<PathBuf>,
    fallback_args: Option<Vec<String>>,
    started: Instant,
    paused: bool,
    size: (u32, u32),
    fps: u32,
    hub: Arc<SceneRenderHub>,
    sub_id: u64,
    render_paused: Arc<AtomicBool>,
    writer: Option<thread::JoinHandle<()>>,
}

impl SceneJob {
    fn update_snapshot(&self, snap: SceneRenderSnapshot) {
        if let Ok(mut g) = self.hub.ctl.snapshot.lock() {
            *g = Some(snap);
        }
    }

    /// Cancela a subscrição deste trabalho ao renderizador. Se foi o último
    /// trabalho com este tamanho/FPS, o renderizador é parado e removido.
    fn unsubscribe(&mut self) {
        if self.sub_id != 0 {
            unsubscribe_scene_frames(&self.hub, self.sub_id);
            self.sub_id = 0;
        }
    }

    fn finish_threads(&mut self) {
        self.render_paused.store(true, AtomicOrdering::SeqCst);
        self.unsubscribe();
        if let Some(h) = self.writer.take() {
            let _ = h.join();
        }
    }
}

pub enum EngineJob {
    Ffmpeg(FfmpegJob),
    Portal(PortalJob),
    Scene(SceneJob),
}

impl EngineJob {
    fn output_path(&self) -> Option<PathBuf> {
        match self {
            EngineJob::Ffmpeg(j) => j.output_path.clone(),
            EngineJob::Portal(j) => j.output_path.clone(),
            EngineJob::Scene(j) => j.output_path.clone(),
        }
    }
}

struct PendingStreamStart {
    rx: Receiver<Result<SceneJob, String>>,
    cancel: Arc<AtomicBool>,
}

#[derive(Clone, Default)]
pub struct EngineState {
    pub recorder: Rc<RefCell<Option<EngineJob>>>,
    pub streamer: Rc<RefCell<Option<EngineJob>>>,
    pub rec_path: Rc<RefCell<Option<PathBuf>>>,
    pub live_attempts: Rc<Cell<u32>>,
    pub live_retry_at: Rc<RefCell<Option<Instant>>>,
    /// Arranque assíncrono da live (probe NVENC/Pulse + spawn do FFmpeg fora
    /// da thread GTK para o botão responder imediatamente).
    pending_stream_start: Rc<RefCell<Option<PendingStreamStart>>>,
    /// Latência medida (ms) entre a captura do quadro e o render da cena;
    /// usada para atrasar o áudio e compensar o desalinhamento A/V.
    scene_capture_latency_ms: Rc<Cell<u32>>,
    /// Paragem assíncrona do gravador: a thread de fundo devolve o caminho
    /// finalizado para a UI mostrar o diálogo sem congelar.
    pending_record_stop: Rc<RefCell<Option<(Receiver<Option<PathBuf>>, bool)>>>,
    /// Eventos do auxiliar guardados durante uma paragem síncrona para serem
    /// processados no ciclo seguinte de `poll`.
    deferred_portal_events: Rc<RefCell<Vec<serde_json::Value>>>,
}

// ---------------------------------------------------------------------------
// Seleção automática do backend de captura de tela
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureBackend {
    Portal,
    X11,
}

/// Indica se a sessão atual é Wayland (XDG_SESSION_TYPE ou WAYLAND_DISPLAY).
pub fn wayland_session() -> bool {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let wl = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    session.trim().eq_ignore_ascii_case("wayland") || !wl.trim().is_empty()
}

/// Resolve o backend efetivo a partir da preferência guardada (`auto`,
/// `portal` ou `x11`) e do ambiente da sessão.
pub fn resolve_capture_backend(
    choice: &str,
    session_type: &str,
    wayland_display: &str,
) -> Result<CaptureBackend, String> {
    let c = choice.trim().to_lowercase();
    match c.as_str() {
        "" | "auto" | "automatic" | "automatico" | "automático" => {
            if session_type.trim().eq_ignore_ascii_case("wayland")
                || !wayland_display.trim().is_empty()
            {
                Ok(CaptureBackend::Portal)
            } else {
                Ok(CaptureBackend::X11)
            }
        }
        "portal" | "pipewire" | "screencast" => Ok(CaptureBackend::Portal),
        "x11" | "x11grab" => Ok(CaptureBackend::X11),
        other => Err(format!(
            "Backend de captura inválido: '{}'. Use Automático, Portal (PipeWire) ou X11.",
            other
        )),
    }
}

fn current_capture_backend(choice: &str) -> Result<CaptureBackend, String> {
    let session = std::env::var("XDG_SESSION_TYPE").unwrap_or_default();
    let wl = std::env::var("WAYLAND_DISPLAY").unwrap_or_default();
    resolve_capture_backend(choice, &session, &wl)
}

fn test_source_requested() -> bool {
    std::env::var("LIVECORE_TEST_SOURCE")
        .map(|v| matches!(v.trim().to_lowercase().as_str(), "1" | "true" | "yes" | "on"))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Deteção de ambiente (display, dimensões, áudio, NVENC)
// ---------------------------------------------------------------------------

fn screen_display() -> String {
    match std::env::var("DISPLAY") {
        Ok(v) if !v.trim().is_empty() => v,
        _ => ":0".to_string(),
    }
}

fn parse_wxh(tok: &str) -> Option<(u32, u32)> {
    let mut it = tok.split(['x', 'X']);
    let w: u32 = it.next()?.trim().parse().ok()?;
    let h: u32 = it.next()?.trim().parse().ok()?;
    if it.next().is_some() || w < 160 || h < 120 {
        return None;
    }
    Some(((w & !1).max(160), (h & !1).max(120)))
}

fn screen_size() -> (u32, u32) {
    if let Ok(out) = ProcCommand::new("xdpyinfo").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            if let Some(pos) = s.find("dimensions:") {
                let rest = s[pos + "dimensions:".len()..].trim_start();
                if let Some(tok) = rest.split_whitespace().next() {
                    if let Some(sz) = parse_wxh(tok) {
                        return sz;
                    }
                }
            }
        }
    }
    if let Ok(out) = ProcCommand::new("xrandr").arg("--current").output() {
        if out.status.success() {
            let s = String::from_utf8_lossy(&out.stdout);
            for line in s.lines() {
                let t = line.trim();
                if t.contains('*') {
                    if let Some(tok) = t.split_whitespace().next() {
                        if let Some(sz) = parse_wxh(tok) {
                            return sz;
                        }
                    }
                }
            }
        }
    }
    (1920, 1080)
}

fn pulse_available() -> bool {
    static PULSE: OnceLock<bool> = OnceLock::new();
    *PULSE.get_or_init(|| {
        ProcCommand::new("pactl")
            .arg("info")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

fn nvenc_available() -> bool {
    static NVENC: OnceLock<bool> = OnceLock::new();
    *NVENC.get_or_init(|| {
        ProcCommand::new("timeout")
            .args([
                "6s",
                "ffmpeg",
                "-hide_banner",
                "-loglevel",
                "error",
                "-f",
                "lavfi",
                "-i",
                "color=c=black:s=256x144:r=30:d=0.2",
                "-c:v",
                "h264_nvenc",
                "-f",
                "null",
                "-",
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map(|s| s.success())
            .unwrap_or(false)
    })
}

/// Fontes de áudio usadas na gravação/transmissão: áudio do sistema
/// (Desktop/monitor) e microfone, ambos misturados no mesmo fluxo de saída.
#[derive(Clone, Debug, PartialEq)]
struct AudioRoute {
    desktop_device: String,
    mic_device: String,
}

impl Default for AudioRoute {
    fn default() -> Self {
        Self {
            desktop_device: "@DEFAULT_MONITOR@".into(),
            mic_device: "default".into(),
        }
    }
}

impl AudioRoute {
    fn from_settings(audio: &AudioSettings, live: &LiveSettings) -> Self {
        let desktop = live.desktop_device_id.trim();
        let desktop_device = if desktop.is_empty() {
            "@DEFAULT_MONITOR@".to_string()
        } else {
            desktop.to_string()
        };
        let mic = live.mic_device_id.trim();
        let mic_device = if mic.is_empty() {
            audio.selected_device_id.trim().to_string()
        } else {
            mic.to_string()
        };
        Self {
            desktop_device,
            mic_device: if mic_device.is_empty() { "default".into() } else { mic_device },
        }
    }
}

fn pulse_source_names() -> Vec<String> {
    match ProcCommand::new("pactl").args(["list", "short", "sources"]).output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|line| line.split('\t').nth(1).map(|x| x.trim().to_string()))
            .filter(|x| !x.is_empty())
            .collect(),
        _ => Vec::new(),
    }
}

/// Resolve a entrada do microfone para um par (formato FFmpeg, dispositivo).
/// `default`/vazio seguem o microfone padrão do sistema; ids ALSA explícitos
/// usam o backend ALSA. Se um id Pulse guardado já não existir, volta ao
/// microfone padrão em vez de impedir a transmissão.
fn resolve_mic_input(pref: &str, pulse: bool) -> Option<(&'static str, String)> {
    let pref = pref.trim();
    let is_alsa = ["plughw:", "hw:", "front:", "sysdefault:", "surround", "center", "iec958"]
        .iter()
        .any(|p| pref.starts_with(p));
    if is_alsa {
        return Some(("alsa", pref.to_string()));
    }
    let wants_default = pref.is_empty()
        || pref == "default"
        || pref == "@DEFAULT_SOURCE@"
        || pref == "@DEFAULT_MONITOR@";
    if pulse {
        if wants_default {
            return Some(("pulse", "default".into()));
        }
        let sources = pulse_source_names();
        if sources.iter().any(|s| s == pref) {
            return Some(("pulse", pref.to_string()));
        }
        return Some(("pulse", "default".into()));
    }
    if wants_default {
        Some(("alsa", "default".into()))
    } else {
        None
    }
}

/// Constrói as entradas de áudio (Desktop + Microfone) e os argumentos de
/// mapeamento/filtro. Com microfone disponível, mistura os dois sinais em
/// estéreo 48 kHz com `amix` e `alimiter` para evitar clipping; sem
/// microfone mantém apenas o áudio do sistema (ou silêncio).
fn audio_plan(route: &AudioRoute) -> (Vec<String>, Vec<String>) {
    audio_plan_with_delay(route, 0)
}

/// Limite máximo de compensação/ajuste manual A/V (ms).
const MAX_AV_SYNC_DELAY_MS: u32 = 5000;

/// Deslocamento efetivo aplicado ao áudio e ao vídeo da cena (ms).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct AvSync {
    /// Atraso aplicado ao áudio (`adelay`).
    audio_delay_ms: u32,
    /// Atraso aplicado ao vídeo (`setpts`), usado quando o áudio deve ficar
    /// adiantado em relação ao vídeo.
    video_delay_ms: u32,
}

/// Combina a latência automática medida na captura com os ajustes manuais do
/// painel de Áudio. Positivo em `audio_offset_ms` atrasa o áudio; positivo em
/// `video_offset_ms` atrasa o vídeo (equivalente a adiantar o áudio).
fn compute_av_sync(auto_latency_ms: u32, audio_offset_ms: i32, video_offset_ms: i32) -> AvSync {
    let auto = auto_latency_ms.min(1500) as i32;
    let audio_off = audio_offset_ms.clamp(-2000, 2000);
    let video_off = video_offset_ms.clamp(-2000, 2000);
    let net = auto.saturating_add(audio_off).saturating_sub(video_off);
    if net >= 0 {
        AvSync {
            audio_delay_ms: (net as u32).min(MAX_AV_SYNC_DELAY_MS),
            video_delay_ms: 0,
        }
    } else {
        AvSync {
            audio_delay_ms: 0,
            video_delay_ms: ((-net) as u32).min(MAX_AV_SYNC_DELAY_MS),
        }
    }
}

/// Lê a latência medida da cena ativa e os ajustes manuais guardados.
fn scene_av_sync(ui: &Ui) -> AvSync {
    let auto_ms = current_scene_latency_ms(ui);
    let s = ui.settings.borrow();
    compute_av_sync(auto_ms, s.audio.av_sync_audio_ms, s.audio.av_sync_video_ms)
}

/// Como `audio_plan`, mas atrasa o áudio `delay_ms` milissegundos para
/// compensar a latência da captura/renderização do vídeo da cena.
fn audio_plan_with_delay(route: &AudioRoute, delay_ms: u32) -> (Vec<String>, Vec<String>) {
    let delay_ms = delay_ms.min(MAX_AV_SYNC_DELAY_MS);
    let adelay = if delay_ms > 0 {
        format!("adelay={}:all=1", delay_ms)
    } else {
        String::new()
    };
    let pulse = pulse_available();
    let desktop = route.desktop_device.trim();
    let desktop = if desktop.is_empty() { "@DEFAULT_MONITOR@" } else { desktop };
    let mut inputs: Vec<String> = Vec::new();
    if pulse {
        inputs.extend([
            "-f".into(),
            "pulse".into(),
            "-name".into(),
            "LivecoreStudio".into(),
            "-stream_name".into(),
            "LivecoreDesktop".into(),
            "-i".into(),
            desktop.to_string(),
        ]);
    } else {
        inputs.extend([
            "-f".into(),
            "lavfi".into(),
            "-i".into(),
            "anullsrc=channel_layout=stereo:sample_rate=48000".into(),
        ]);
    }
    let mic = resolve_mic_input(&route.mic_device, pulse);
    if let Some((format, device)) = &mic {
        if *format == "pulse" {
            inputs.extend([
                "-f".into(),
                "pulse".into(),
                "-name".into(),
                "LivecoreStudio".into(),
                "-stream_name".into(),
                "LivecoreMic".into(),
                "-i".into(),
                device.clone(),
            ]);
        } else {
            inputs.extend(["-f".into(), (*format).to_string(), "-i".into(), device.clone()]);
        }
    }
    let map_filter = if mic.is_some() {
        let delay_filter = if delay_ms > 0 {
            format!(",{}", adelay)
        } else {
            String::new()
        };
        vec![
            "-filter_complex".into(),
            format!(
                "[1:a:0]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[adesk];\
                 [2:a:0]aresample=48000,aformat=sample_fmts=fltp:channel_layouts=stereo[amic];\
                 [adesk][amic]amix=inputs=2:duration=longest:dropout_transition=0:normalize=0,alimiter=limit=0.95:level=disabled{}[aout]",
                delay_filter
            )
            .replace(['\n', ' '], "")
            .trim()
            .to_string(),
            "-map".into(),
            "0:v:0".into(),
            "-map".into(),
            "[aout]".into(),
        ]
    } else {
        let mut m = vec!["-map".into(), "0:v:0".into(), "-map".into(), "1:a:0".into()];
        if delay_ms > 0 {
            m.extend(["-af".into(), adelay]);
        }
        m
    };
    (inputs, map_filter)
}

// ---------------------------------------------------------------------------
// Controlo de volume por canal do mixer (Mic/Aux e Desktop) no envio
// ---------------------------------------------------------------------------

/// Cada novo trabalho de cena (incluindo fallback) incrementa a geração para
/// forçar a redescoberta dos streams Pulse do FFmpeg e reaplicar os faders.
static SCENE_JOB_GEN: AtomicU64 = AtomicU64::new(0);

#[derive(Default)]
struct FaderSyncState {
    generation: u64,
    active: bool,
    streams_ready: bool,
    last_scan: Option<Instant>,
    last_apply: Option<Instant>,
    applied_mic: Option<u32>,
    applied_desktop: Option<u32>,
    mic_streams: Vec<String>,
    desktop_streams: Vec<String>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
struct FaderDesired {
    generation: u64,
    active: bool,
    mic_pct: u32,
    desktop_pct: u32,
}

static FADER_DESIRED: OnceLock<Mutex<FaderDesired>> = OnceLock::new();
static FADER_WAKE: OnceLock<SyncSender<()>> = OnceLock::new();

fn fader_desired_slot() -> &'static Mutex<FaderDesired> {
    FADER_DESIRED.get_or_init(|| Mutex::new(FaderDesired::default()))
}

/// Worker dedicado (fora da thread GTK) que consulta/aplica os volumes dos
/// streams Pulse do FFmpeg. As chamadas a `pactl` são síncronas e podem levar
/// dezenas de ms; nunca devem correr no laço da interface.
fn spawn_fader_worker() -> &'static SyncSender<()> {
    FADER_WAKE.get_or_init(|| {
        let (tx, rx) = sync_channel::<()>(1);
        let _ = thread::Builder::new()
            .name("lc-fader-sync".into())
            .spawn(move || {
                let mut st = FaderSyncState::default();
                loop {
                    // Adormecido sem trabalho; acorda com o pedido da UI.
                    if !st.active {
                        if rx.recv().is_err() {
                            break;
                        }
                    } else {
                        // Enquanto há trabalho, acorda para redescobrir streams
                        // (a cada 150 ms) e reaplicar faders (a cada 60 ms).
                        let _ = rx.recv_timeout(Duration::from_millis(60));
                    }
                    while rx.try_recv().is_ok() {}
                    let desired = match fader_desired_slot().lock() {
                        Ok(g) => *g,
                        Err(_) => continue,
                    };
                    if !desired.active {
                        if st.active {
                            st = FaderSyncState::default();
                        }
                        continue;
                    }
                    if !st.active || st.generation != desired.generation {
                        st = FaderSyncState {
                            generation: desired.generation,
                            active: true,
                            ..FaderSyncState::default()
                        };
                    }
                    let now = Instant::now();
                    if !st.streams_ready
                        && st
                            .last_scan
                            .map_or(true, |t| now.duration_since(t) >= Duration::from_millis(150))
                    {
                        st.last_scan = Some(now);
                        let (mic, desk) = scan_fader_streams();
                        st.mic_streams = mic;
                        st.desktop_streams = desk;
                        st.streams_ready =
                            !st.mic_streams.is_empty() && !st.desktop_streams.is_empty();
                    }
                    let changed = st.applied_mic != Some(desired.mic_pct)
                        || st.applied_desktop != Some(desired.desktop_pct);
                    if !st.streams_ready || !changed {
                        continue;
                    }
                    if st
                        .last_apply
                        .map_or(false, |t| now.duration_since(t) < Duration::from_millis(60))
                    {
                        continue;
                    }
                    for idx in &st.mic_streams {
                        set_pulse_stream_volume(idx, desired.mic_pct);
                    }
                    for idx in &st.desktop_streams {
                        set_pulse_stream_volume(idx, desired.desktop_pct);
                    }
                    st.applied_mic = Some(desired.mic_pct);
                    st.applied_desktop = Some(desired.desktop_pct);
                    st.last_apply = Some(now);
                }
            });
        tx
    })
}

/// Extrai (application.name, media.name, índice) dos blocos de
/// `pactl list source-outputs`.
fn parse_pulse_source_outputs(text: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let mut idx: Option<String> = None;
    let mut app = String::new();
    let mut media = String::new();
    let flush = |idx: &mut Option<String>,
                 app: &mut String,
                 media: &mut String,
                 out: &mut Vec<(String, String, String)>| {
        if let Some(i) = idx.take() {
            out.push((std::mem::take(app), std::mem::take(media), i));
        } else {
            app.clear();
            media.clear();
        }
    };
    for line in text.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("Source Output #") {
            flush(&mut idx, &mut app, &mut media, &mut out);
            let id: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
            idx = Some(id);
        } else if let Some(v) = t.strip_prefix("application.name = ") {
            app = v.trim().trim_matches('"').to_string();
        } else if let Some(v) = t.strip_prefix("media.name = ") {
            media = v.trim().trim_matches('"').to_string();
        }
    }
    flush(&mut idx, &mut app, &mut media, &mut out);
    out
}

fn scan_fader_streams() -> (Vec<String>, Vec<String>) {
    let Ok(out) = ProcCommand::new("pactl")
        .args(["list", "source-outputs"])
        .env("LC_ALL", "C")
        .env("LANGUAGE", "C")
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .output()
    else {
        return (Vec::new(), Vec::new());
    };
    if !out.status.success() {
        return (Vec::new(), Vec::new());
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let mut mic = Vec::new();
    let mut desk = Vec::new();
    for (app, media, idx) in parse_pulse_source_outputs(&text) {
        if app != "LivecoreStudio" {
            continue;
        }
        if media == "LivecoreMic" {
            mic.push(idx);
        } else if media == "LivecoreDesktop" {
            desk.push(idx);
        }
    }
    (mic, desk)
}

/// O PulseAudio/PipeWire aplica uma curva cúbica no volume dos streams
/// (25% corresponde a ~1,6% de amplitude). Para que o fader 0–100% do mixer
/// signifique a mesma amplitude linear usada na engine de áudio, convertemos
/// o ganho linear `g` para o volume nativo do servidor (`g^(1/3)`).
fn pulse_percent_for_linear(linear_percent: u32) -> u32 {
    let g = linear_percent.clamp(0, 100) as f64 / 100.0;
    (g.cbrt() * 100.0).round().clamp(0.0, 100.0) as u32
}

fn set_pulse_stream_volume(idx: &str, linear_percent: u32) {
    let native = pulse_percent_for_linear(linear_percent);
    let _ = ProcCommand::new("pactl")
        .args(["set-source-output-volume", idx, &format!("{}%", native)])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Lê os faders/botões Som-Mudo dos canais Mic/Aux (0) e Desktop (1) do
/// mixer e publica o valor desejado para o worker de fundo aplicar aos
/// streams Pulse do FFmpeg. Chamado pelo timer de cena na thread GTK: aqui
/// só se lêem valores em memória, sem invocar `pactl` nem bloquear a UI.
fn sync_output_faders(ui: &Ui, has_scene_job: bool) {
    let desired = if has_scene_job {
        // Master funciona como saída geral do envio (fader + Som/Mudo); o
        // botão "Monitorar" não afeta o envio, só a escuta local.
        let master_gain = if ui.audio_engine.is_muted(2) {
            0.0
        } else {
            ui.audio_engine.volume(2).clamp(0.0, 1.0)
        };
        let mic_gain = if ui.audio_engine.is_muted(0) {
            0.0
        } else {
            ui.audio_engine.volume(0).clamp(0.0, 1.0) * master_gain
        };
        let desktop_gain = if ui.audio_engine.is_muted(1) {
            0.0
        } else {
            ui.audio_engine.volume(1).clamp(0.0, 1.0) * master_gain
        };
        FaderDesired {
            generation: SCENE_JOB_GEN.load(AtomicOrdering::Acquire),
            active: true,
            mic_pct: (mic_gain * 100.0).round() as u32,
            desktop_pct: (desktop_gain * 100.0).round() as u32,
        }
    } else {
        FaderDesired::default()
    };
    let changed = match fader_desired_slot().lock() {
        Ok(mut g) => {
            if *g == desired {
                false
            } else {
                *g = desired;
                true
            }
        }
        Err(_) => return,
    };
    let wake = spawn_fader_worker();
    if changed {
        let _ = wake.try_send(());
    }
}

fn video_input(fps: u32) -> Vec<String> {
    let (w, h) = screen_size();
    vec![
        "-f".into(),
        "x11grab".into(),
        "-framerate".into(),
        fps.to_string(),
        "-video_size".into(),
        format!("{}x{}", w, h),
        "-i".into(),
        screen_display(),
    ]
}

fn target_filter(target: Option<(u32, u32)>) -> String {
    match target {
        Some((w, h)) => format!(
            "scale={}:{}:force_original_aspect_ratio=decrease,pad={}:{}:(ow-iw)/2:(oh-ih)/2:color=black,format=yuv420p",
            w, h, w, h
        ),
        None => "format=yuv420p".to_string(),
    }
}

fn parse_scale(raw: &str) -> Option<(u32, u32)> {
    if raw.trim().eq_ignore_ascii_case("native") {
        return None;
    }
    parse_wxh(raw.trim())
}

fn record_target(record: &RecordSettings) -> (u32, u32) {
    if record.scale == "native" {
        screen_size()
    } else {
        parse_wxh(&record.scale).unwrap_or_else(screen_size)
    }
}

fn live_target(live: &LiveSettings) -> (u32, u32) {
    parse_scale(&live.scale)
        .or_else(|| parse_wxh(&live.canvas))
        .unwrap_or_else(screen_size)
}

// ---------------------------------------------------------------------------
// Construção dos argumentos FFmpeg (backend X11)
// ---------------------------------------------------------------------------

/// Resolve o URL final da live: URL configurada (ou ingest padrão da
/// plataforma) + chave de transmissão, sem duplicar a chave.
pub fn resolve_live_output_url(live: &LiveSettings) -> Result<String, String> {
    let base = if live.server_url.trim().is_empty() {
        live_default_ingest(&live.platform).to_string()
    } else {
        live.server_url.trim().to_string()
    };
    if base.is_empty() {
        return Err("Informe a URL do servidor (rtmp://, rtmps:// ou srt://).".into());
    }
    let low = base.to_lowercase();
    if !(low.starts_with("rtmp://") || low.starts_with("rtmps://") || low.starts_with("srt://")) {
        return Err("URL do servidor inválida. Use rtmp://, rtmps:// ou srt://.".into());
    }
    let key = live.stream_key.trim();
    let out = if key.is_empty() {
        base.clone()
    } else if base.contains("{key}") {
        base.replace("{key}", key)
    } else {
        let trimmed = base.trim_end_matches('/');
        if trimmed.ends_with(&format!("/{}", key)) || trimmed.ends_with(key) && trimmed.len() > key.len() && {
            // Só considera a chave já presente se estiver separada por "/".
            let prefix_len = trimmed.len() - key.len();
            prefix_len > 0 && trimmed.as_bytes()[prefix_len - 1] == b'/'
        } {
            trimmed.to_string()
        } else {
            format!("{}/{}", trimmed, key.trim_start_matches('/'))
        }
    };
    Ok(out)
}

fn record_encoder_args(record: &RecordSettings, software_only: bool) -> (Vec<String>, Vec<String>) {
    let fps = snap_option(&FPS_VALUES, record.fps);
    let gop = (fps * snap_option(&GOP_SECONDS_OPTIONS, record.gop_seconds)).max(1).to_string();
    let quality = snap_option(&CQ_CRF_OPTIONS, record.quality).to_string();
    let want_nv = !software_only
        && matches!(record.encoder.as_str(), "auto" | "nvenc")
        && nvenc_available();
    let codec = if record.codec == "hevc" { "hevc" } else { "h264" };
    if want_nv {
        let enc = format!("{}_nvenc", codec);
        let hw = vec![
            "-c:v".into(),
            enc,
            "-preset".into(),
            record.nvenc_preset.clone(),
            "-tune".into(),
            "hq".into(),
            "-rc".into(),
            "vbr".into(),
            "-cq".into(),
            quality.clone(),
            "-b:v".into(),
            "0".into(),
            "-g".into(),
            gop.clone(),
            "-pix_fmt".into(),
            "yuv420p".into(),
        ];
        let sw = record_software_args(record, codec, fps, gop, quality);
        (hw, sw)
    } else {
        let sw = record_software_args(record, codec, fps, gop, quality);
        (sw.clone(), Vec::new())
    }
}

fn record_software_args(
    record: &RecordSettings,
    codec: &str,
    _fps: u32,
    gop: String,
    quality: String,
) -> Vec<String> {
    if codec == "hevc" {
        vec![
            "-c:v".into(), "libx265".into(),
            "-preset".into(), record.x264_preset.clone(),
            "-crf".into(), quality,
            "-g".into(), gop,
            "-pix_fmt".into(), "yuv420p".into(),
            "-tag:v".into(), "hvc1".into(),
            "-x265-params".into(), "log-level=error".into(),
        ]
    } else {
        vec![
            "-c:v".into(), "libx264".into(),
            "-preset".into(), record.x264_preset.clone(),
            "-crf".into(), quality,
            "-g".into(), gop,
            "-pix_fmt".into(), "yuv420p".into(),
        ]
    }
}

fn build_record_args(
    record: &RecordSettings,
    output: &PathBuf,
    audio: &AudioRoute,
) -> Result<(Vec<String>, Option<Vec<String>>), String> {
    if std::env::var("DISPLAY").map(|v| v.trim().is_empty()).unwrap_or(true) {
        return Err("Nenhum display X11 disponível (DISPLAY). A gravação X11 precisa de sessão X11/XWayland.".into());
    }
    let fps = snap_option(&FPS_VALUES, record.fps);
    let target = if record.scale == "native" {
        None
    } else {
        Some(parse_wxh(&record.scale).unwrap_or(screen_size()))
    };
    let (enc_args, sw_enc_args) = record_encoder_args(record, false);
    let extra_fallback = if sw_enc_args.is_empty() { None } else { Some(sw_enc_args) };
    let (audio_in, audio_map) = audio_plan(audio);

    let assemble = |video_enc: &[String]| -> Vec<String> {
        let mut a: Vec<String> = Vec::new();
        a.extend(video_input(fps));
        a.extend(audio_in.iter().cloned());
        a.extend(audio_map.iter().cloned());
        a.extend(["-vf".into(), target_filter(target)]);
        a.extend(video_enc.iter().cloned());
        a.extend([
            "-c:a".into(), "aac".into(),
            "-b:a".into(), format!("{}k", snap_option(&AUDIO_BITRATE_OPTIONS, record.audio_kbps)),
            "-ar".into(), "48000".into(),
            "-ac".into(), "2".into(),
            "-movflags".into(), "+frag_keyframe+empty_moov+default_base_moof".into(),
            "-y".into(),
            output.to_string_lossy().to_string(),
        ]);
        a
    };
    let args = assemble(&enc_args);
    let fallback = extra_fallback.map(|sw| assemble(&sw));
    Ok((args, fallback))
}

fn live_encoder_args(live: &LiveSettings) -> (Vec<String>, Vec<String>) {
    let fps = snap_option(&FPS_VALUES, live.fps);
    let gop = (fps * snap_option(&GOP_SECONDS_OPTIONS, live.gop_seconds)).max(1).to_string();
    let bitrate = snap_option(&VIDEO_BITRATE_OPTIONS, live.bitrate_kbps);
    let rate = format!("{}k", bitrate);
    let maxrate = rate.clone();
    let bufsize = format!("{}k", bitrate * 2);
    let want_nv = matches!(live.encoder.as_str(), "auto" | "nvenc") && nvenc_available();
    let nvenc_codec = match live.codec.as_str() {
        "hevc" => Some("hevc_nvenc"),
        "av1" => Some("av1_nvenc"),
        _ => Some("h264_nvenc"),
    };
    let software = || -> Vec<String> {
        let mut a: Vec<String> = Vec::new();
        if live.codec == "hevc" {
            a.extend([
                "-c:v".into(), "libx265".into(),
                "-preset".into(), live.x264_preset.clone(),
                "-b:v".into(), rate.clone(),
                "-maxrate".into(), maxrate.clone(),
                "-bufsize".into(), bufsize.clone(),
                "-g".into(), gop.clone(),
                "-pix_fmt".into(), "yuv420p".into(),
                "-tag:v".into(), "hvc1".into(),
                "-x265-params".into(), "log-level=error".into(),
            ]);
        } else {
            a.extend([
                "-c:v".into(), "libx264".into(),
                "-preset".into(), live.x264_preset.clone(),
            ]);
            if matches!(live.tuning.as_str(), "ll" | "ull") {
                a.extend(["-tune".into(), "zerolatency".into()]);
            }
            if matches!(live.profile.as_str(), "baseline" | "main" | "high") {
                a.extend(["-profile:v".into(), live.profile.clone()]);
            }
            a.extend([
                "-b:v".into(), rate.clone(),
                "-maxrate".into(), maxrate.clone(),
                "-bufsize".into(), bufsize.clone(),
                "-g".into(), gop.clone(),
                "-pix_fmt".into(), "yuv420p".into(),
            ]);
        }
        a
    };
    if want_nv {
        let enc = nvenc_codec.unwrap_or("h264_nvenc");
        let tune = match live.tuning.as_str() {
            "ull" => "ull",
            "ll" => "ll",
            _ => "hq",
        };
        let mut hw: Vec<String> = vec![
            "-c:v".into(), enc.into(),
            "-preset".into(), live.nvenc_preset.clone(),
            "-tune".into(), tune.into(),
            "-rc".into(), if live.rate_control == "vbr" { "vbr".into() } else { "cbr".into() },
            "-b:v".into(), rate.clone(),
            "-maxrate".into(), maxrate.clone(),
            "-bufsize".into(), bufsize.clone(),
            "-g".into(), gop.clone(),
            "-pix_fmt".into(), "yuv420p".into(),
        ];
        if live.codec == "h264" && matches!(live.profile.as_str(), "baseline" | "main" | "high") {
            hw.extend(["-profile:v".into(), live.profile.clone()]);
        }
        (hw, software())
    } else {
        (software(), Vec::new())
    }
}

fn build_live_args(
    live: &LiveSettings,
    audio: &AudioRoute,
) -> Result<(Vec<String>, Option<Vec<String>>, String), String> {
    if std::env::var("DISPLAY").map(|v| v.trim().is_empty()).unwrap_or(true) {
        return Err("Nenhum display X11 disponível (DISPLAY). A transmissão X11 precisa de sessão X11/XWayland.".into());
    }
    if live.protocol == "whip" {
        return Err("WebRTC/WHIP não é suportado por este motor. Escolha RTMP, RTMPS ou SRT.".into());
    }
    let url = resolve_live_output_url(live)?;
    let low = url.to_lowercase();
    let is_srt = low.starts_with("srt://");
    let fps = snap_option(&FPS_VALUES, live.fps);
    let target = parse_scale(&live.scale).or_else(|| parse_wxh(&live.canvas)).or_else(|| Some(screen_size()));
    let (enc_args, sw_enc_args) = live_encoder_args(live);
    let extra_fallback = if sw_enc_args.is_empty() { None } else { Some(sw_enc_args) };
    let (audio_in, audio_map) = audio_plan(audio);

    let assemble = |video_enc: &[String]| -> Vec<String> {
        let mut a: Vec<String> = Vec::new();
        a.extend(video_input(fps));
        a.extend(audio_in.iter().cloned());
        a.extend(audio_map.iter().cloned());
        a.extend(["-vf".into(), target_filter(target)]);
        a.extend(video_enc.iter().cloned());
        a.extend([
            "-c:a".into(), "aac".into(),
            "-b:a".into(), format!("{}k", snap_option(&LIVE_AUDIO_BITRATE_OPTIONS, live.audio_bitrate_kbps)),
            "-ar".into(), "48000".into(),
            "-ac".into(), "2".into(),
        ]);
        if is_srt {
            a.extend(["-f".into(), "mpegts".into()]);
        } else {
            a.extend(["-f".into(), "flv".into(), "-flvflags".into(), "no_duration_filesize".into()]);
        }
        a.push(url.clone());
        a
    };
    let args = assemble(&enc_args);
    let fallback = extra_fallback.map(|sw| assemble(&sw));
    Ok((args, fallback, url))
}

// ---------------------------------------------------------------------------
// Motor de cena composta (frames BGRX renderizados pelo Livecore → FFmpeg)
// ---------------------------------------------------------------------------

fn even_size(w: u32, h: u32) -> (u32, u32) {
    (w.max(2) & !1, h.max(2) & !1)
}

fn rawvideo_input(size: (u32, u32), fps: u32, wallclock: bool) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "-f".into(),
        "rawvideo".into(),
        "-pix_fmt".into(),
        "bgr0".into(),
        "-video_size".into(),
        format!("{}x{}", size.0, size.1),
        "-framerate".into(),
        fps.to_string(),
    ];
    // O vídeo é produzido em tempo real e alguns frames podem ser
    // descartados quando a UI/pipe/encoder não acompanha. Sem âncora de
    // relógio o FFmpeg carimba cada frame recebido como `n / fps`, pelo que
    // os frames em falta encurtam a linha temporal do vídeo em relação ao
    // áudio (capturado com relógio real pelo `pulse`), acumulando
    // dessincronização áudio/vídeo (o som fica progressivamente atrasado na
    // gravação). `use_wallclock_as_timestamps` carimba o vídeo com o instante
    // real de chegada e, em conjunto com CFR (`-fps_mode cfr` / filtro
    // `fps`), os intervalos em falta são preenchidos repetindo o último
    // frame sem alterar a duração real da linha temporal.
    if wallclock {
        a.extend(["-use_wallclock_as_timestamps".into(), "1".into()]);
    }
    a.extend(["-i".into(), "pipe:0".into()]);
    a
}

/// Argumentos para gravar a cena composta (sem `x11grab` nem Portal): a
/// entrada de vídeo é o pipe de frames BGRX do compositor da UI; o áudio
/// continua a ser o monitor do sistema (ou silêncio).
/// Filtro de vídeo da cena. Sem atraso manual mantém o caminho simples
/// (`format=yuv420p`, com `-fps_mode cfr` na live). Com atraso de vídeo o
/// `fps` interno garante CFR antes do `setpts` deslocar os timestamps: o
/// `-fps_mode cfr` de saída normalizaria o início do vídeo e anularia o
/// deslocamento em FLV/RTMP.
fn scene_video_filter(video_delay_ms: u32, fps: u32) -> String {
    if video_delay_ms == 0 {
        "format=yuv420p".to_string()
    } else {
        format!(
            "format=yuv420p,fps={},setpts=PTS+{}/1000/TB",
            fps.max(1),
            video_delay_ms.min(MAX_AV_SYNC_DELAY_MS)
        )
    }
}

fn scene_record_spec(
    record: &RecordSettings,
    output: &PathBuf,
    audio: &AudioRoute,
    sync: AvSync,
    canvas: &str,
) -> (Vec<String>, Option<Vec<String>>, (u32, u32), u32) {
    // Na gravação da cena composta, "native" segue o canvas da cena (que pode
    // ser vertical 9:16), em vez da resolução física do monitor.
    let (w, h) = if record.scale == "native" {
        parse_wxh(canvas).unwrap_or_else(|| record_target(record))
    } else {
        record_target(record)
    };
    let size = even_size(w, h);
    let fps = snap_option(&FPS_VALUES, record.fps);
    let (enc_args, sw_enc_args) = record_encoder_args(record, false);
    let extra_fallback = if sw_enc_args.is_empty() { None } else { Some(sw_enc_args) };
    let (audio_in, audio_map) = audio_plan_with_delay(audio, sync.audio_delay_ms);
    let vf = scene_video_filter(sync.video_delay_ms, fps);

    let assemble = |video_enc: &[String]| -> Vec<String> {
        let mut a = rawvideo_input(size, fps, true);
        a.extend(audio_in.iter().cloned());
        a.extend(audio_map.iter().cloned());
        a.extend(["-vf".into(), vf.clone()]);
        if sync.video_delay_ms == 0 {
            a.extend(["-fps_mode".into(), "cfr".into()]);
        }
        a.extend(video_enc.iter().cloned());
        a.extend([
            "-c:a".into(), "aac".into(),
            "-b:a".into(), format!("{}k", snap_option(&AUDIO_BITRATE_OPTIONS, record.audio_kbps)),
            "-ar".into(), "48000".into(),
            "-ac".into(), "2".into(),
            "-movflags".into(), "+frag_keyframe+empty_moov+default_base_moof".into(),
            "-y".into(),
            output.to_string_lossy().to_string(),
        ]);
        a
    };
    let args = assemble(&enc_args);
    let fallback = extra_fallback.map(|sw| assemble(&sw));
    (args, fallback, size, fps)
}

/// Argumentos para transmitir a cena composta (RTMP/RTMPS→FLV, SRT→MPEG-TS).
fn scene_live_spec(
    live: &LiveSettings,
    audio: &AudioRoute,
    sync: AvSync,
) -> Result<(Vec<String>, Option<Vec<String>>, (u32, u32), u32), String> {
    if live.protocol == "whip" {
        return Err("WebRTC/WHIP não é suportado por este motor. Escolha RTMP, RTMPS ou SRT.".into());
    }
    let url = resolve_live_output_url(live)?;
    let is_srt = url.to_lowercase().starts_with("srt://");
    let (w, h) = live_target(live);
    let size = even_size(w, h);
    let fps = snap_option(&FPS_VALUES, live.fps);
    let (enc_args, sw_enc_args) = live_encoder_args(live);
    let extra_fallback = if sw_enc_args.is_empty() { None } else { Some(sw_enc_args) };
    let (audio_in, audio_map) = audio_plan_with_delay(audio, sync.audio_delay_ms);
    let vf = scene_video_filter(sync.video_delay_ms, fps);

    let assemble = |video_enc: &[String]| -> Vec<String> {
        let mut a = rawvideo_input(size, fps, true);
        a.extend(audio_in.iter().cloned());
        a.extend(audio_map.iter().cloned());
        // Timestamps de vídeo ancorados no relógio real + saída CFR: se a UI
        // não conseguir entregar 60 fps, o FFmpeg repete o último frame até
        // ao instante correto em vez de "esticar" a timeline do vídeo.
        a.extend(["-vf".into(), vf.clone()]);
        if sync.video_delay_ms == 0 {
            a.extend(["-fps_mode".into(), "cfr".into()]);
        }
        a.extend(video_enc.iter().cloned());
        a.extend([
            "-c:a".into(), "aac".into(),
            "-b:a".into(), format!("{}k", snap_option(&LIVE_AUDIO_BITRATE_OPTIONS, live.audio_bitrate_kbps)),
            "-ar".into(), "48000".into(),
            "-ac".into(), "2".into(),
        ]);
        if is_srt {
            a.extend(["-f".into(), "mpegts".into()]);
        } else {
            a.extend(["-f".into(), "flv".into(), "-flvflags".into(), "no_duration_filesize".into()]);
        }
        a.push(url.clone());
        a
    };
    let args = assemble(&enc_args);
    let fallback = extra_fallback.map(|sw| assemble(&sw));
    Ok((args, fallback, size, fps))
}

// ---------------------------------------------------------------------------
// Configuração do motor pelo auxiliar (Portal ScreenCast + PipeWire)
// ---------------------------------------------------------------------------

fn portal_record_cfg(record: &RecordSettings, output: &PathBuf) -> serde_json::Value {
    let (w, h) = record_target(record);
    let fps = snap_option(&FPS_VALUES, record.fps);
    let gop = (fps * snap_option(&GOP_SECONDS_OPTIONS, record.gop_seconds)).max(1);
    serde_json::json!({
        "mode": "record",
        "output": output.to_string_lossy().to_string(),
        "width": w,
        "height": h,
        "fps": fps,
        "encoder": record.encoder.as_str(),
        "codec": record.codec.as_str(),
        "nvencPreset": record.nvenc_preset.as_str(),
        "x264Preset": record.x264_preset.as_str(),
        "quality": snap_option(&CQ_CRF_OPTIONS, record.quality),
        "gop": gop,
        "audioBitrateKbps": snap_option(&AUDIO_BITRATE_OPTIONS, record.audio_kbps),
        "testSource": test_source_requested(),
    })
}

fn portal_live_cfg(live: &LiveSettings, url: &str) -> serde_json::Value {
    let (w, h) = live_target(live);
    let fps = snap_option(&FPS_VALUES, live.fps);
    let gop = (fps * snap_option(&GOP_SECONDS_OPTIONS, live.gop_seconds)).max(1);
    serde_json::json!({
        "mode": "live",
        "url": url,
        "width": w,
        "height": h,
        "fps": fps,
        "encoder": live.encoder.as_str(),
        "codec": live.codec.as_str(),
        "nvencPreset": live.nvenc_preset.as_str(),
        "x264Preset": live.x264_preset.as_str(),
        "tuning": live.tuning.as_str(),
        "rateControl": live.rate_control.as_str(),
        "bitrateKbps": snap_option(&VIDEO_BITRATE_OPTIONS, live.bitrate_kbps),
        "gop": gop,
        "audioBitrateKbps": snap_option(&LIVE_AUDIO_BITRATE_OPTIONS, live.audio_bitrate_kbps),
        "testSource": test_source_requested(),
    })
}

// ---------------------------------------------------------------------------
// Processo FFmpeg / auxiliar do Portal: arranque, paragem, pausa e polling
// ---------------------------------------------------------------------------

fn engine_log_path(kind: &str) -> PathBuf {
    let dir = settings_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::env::temp_dir().join("livecore-studio"));
    let _ = fs::create_dir_all(&dir);
    dir.join(format!("engine-{}.log", kind))
}

fn read_log_tail(path: &PathBuf) -> String {
    let mut s = String::new();
    if let Ok(mut f) = fs::File::open(path) {
        let _ = f.seek(SeekFrom::End(-4096));
        let mut buf = Vec::new();
        let _ = f.read_to_end(&mut buf);
        s = String::from_utf8_lossy(&buf).trim().to_string();
    }
    if s.is_empty() {
        return String::new();
    }
    let max = 1400;
    if s.len() > max {
        let mut start = s.len() - max;
        while start < s.len() && !s.is_char_boundary(start) {
            start += 1;
        }
        s = format!("…{}", &s[start..]);
    }
    s
}

fn spawn_ffmpeg(args: &[String], log_path: &PathBuf) -> Result<Child, String> {
    let log = fs::File::create(log_path)
        .map_err(|e| format!("Não foi possível criar o log do motor ({}): {}", log_path.display(), e))?;
    let log_err = log
        .try_clone()
        .map_err(|e| format!("Não foi possível preparar o log do motor: {}", e))?;
    let mut cmd = ProcCommand::new("ffmpeg");
    cmd.arg("-hide_banner")
        .arg("-loglevel")
        .arg("warning")
        .arg("-nostats")
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::from(log_err));
    cmd.spawn().map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            "FFmpeg não encontrado. Instale o pacote ffmpeg para gravar/transmitir.".to_string()
        } else {
            format!("Falha ao iniciar o FFmpeg: {}", e)
        }
    })
}

fn scene_hub_registry() -> &'static Mutex<HashMap<(u32, u32, u32), Arc<SceneRenderHub>>> {
    SCENE_HUBS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Inscreve um trabalho no renderizador partilhado do seu tamanho/FPS,
/// criando-o (e à respetiva thread `lc-scene-render`) se ainda não existir.
fn subscribe_scene_frames(
    size: (u32, u32),
    fps: u32,
) -> Result<
    (
        Arc<SceneRenderHub>,
        u64,
        Arc<AtomicBool>,
        Receiver<SceneFrame>,
        SyncSender<Vec<u32>>,
    ),
    String,
> {
    let key = (size.0.max(2) & !1, size.1.max(2) & !1, fps.max(1));
    let (tx, rx) = sync_channel::<SceneFrame>(2);
    let paused = Arc::new(AtomicBool::new(false));
    let sub_id = SCENE_SUB_SEQ.fetch_add(1, AtomicOrdering::Relaxed);
    let mut created = false;
    let hub = {
        let mut reg = scene_hub_registry()
            .lock()
            .map_err(|_| "Registo de renderização da cena indisponível.".to_string())?;
        let hub = if let Some(h) = reg.get(&key) {
            h.clone()
        } else {
            let ctl = Arc::new(SceneRenderCtl {
                snapshot: Mutex::new(None),
                stop: AtomicBool::new(false),
            });
            let (recycle_tx, recycle_rx) = sync_channel::<Vec<u32>>(4);
            let h = Arc::new(SceneRenderHub {
                key,
                ctl,
                subs: Mutex::new(Vec::new()),
                recycle_tx,
                recycle_rx: Mutex::new(recycle_rx),
                renderer: Mutex::new(None),
            });
            reg.insert(key, h.clone());
            created = true;
            h
        };
        match hub.subs.lock() {
            Ok(mut subs) => subs.push(SceneSubscriber { id: sub_id, tx, paused: paused.clone() }),
            Err(_) => {
                if created {
                    reg.remove(&key);
                }
                return Err("Falha ao registar o trabalho no renderizador da cena.".to_string());
            }
        }
        hub
    };
    if created {
        let hub_t = hub.clone();
        let ctl_t = hub.ctl.clone();
        match thread::Builder::new()
            .name("lc-scene-render".into())
            .spawn(move || scene_render_loop(hub_t, ctl_t))
        {
            Ok(handle) => {
                if let Ok(mut r) = hub.renderer.lock() {
                    *r = Some(handle);
                }
            }
            Err(e) => {
                unsubscribe_scene_frames(&hub, sub_id);
                return Err(format!("Falha ao iniciar o renderizador da cena: {}", e));
            }
        }
    }
    let recycle_tx = hub.recycle_tx.clone();
    Ok((hub, sub_id, paused, rx, recycle_tx))
}

/// Remove a subscrição de um trabalho. Quando já não há trabalhos para este
/// tamanho/FPS, o hub sai do registo, o renderizador é parado e a thread é
/// aguardada (o que liberta o pool de buffers).
fn unsubscribe_scene_frames(hub: &Arc<SceneRenderHub>, sub_id: u64) {
    let mut remove = false;
    {
        let Ok(mut reg) = scene_hub_registry().lock() else { return; };
        let mut empty = false;
        if let Ok(mut subs) = hub.subs.lock() {
            subs.retain(|s| s.id != sub_id);
            empty = subs.is_empty();
        }
        if empty {
            remove = true;
            if reg.get(&hub.key).map_or(false, |h| Arc::ptr_eq(h, hub)) {
                reg.remove(&hub.key);
            }
        }
    }
    if remove {
        hub.ctl.stop.store(true, AtomicOrdering::SeqCst);
        let handle = hub.renderer.lock().ok().and_then(|mut r| r.take());
        if let Some(h) = handle {
            let _ = h.join();
        }
    }
}

/// Compõe a cena no ritmo pedido e distribui o mesmo quadro (em `Arc`) por
/// todos os trabalhos subscritos. Os buffers são reciclados pelo pool local,
/// pelo que em regime estável não há alocação de `Vec<u32>` por quadro.
fn scene_render_loop(hub: Arc<SceneRenderHub>, ctl: Arc<SceneRenderCtl>) {
    let fps = hub.key.2.max(1);
    let size = (hub.key.0, hub.key.1);
    let interval = Duration::from_secs_f64(1.0 / fps as f64);
    let mut next = Instant::now();
    let mut pool: Vec<Vec<u32>> = Vec::new();
    while !ctl.stop.load(AtomicOrdering::SeqCst) {
        // Recolhe buffers devolvidos pelos escritores para os reutilizar.
        if let Ok(rx) = hub.recycle_rx.lock() {
            while let Ok(v) = rx.try_recv() {
                if pool.len() < 4 {
                    pool.push(v);
                }
            }
        }
        let any_active = hub
            .subs
            .lock()
            .map(|subs| subs.iter().any(|s| !s.paused.load(AtomicOrdering::SeqCst)))
            .unwrap_or(false);
        if !any_active {
            // Nenhum trabalho ativo (ou todos pausados): não gastar CPU.
            thread::sleep(Duration::from_millis(5));
            next = Instant::now();
            continue;
        }
        let now = Instant::now();
        if now < next {
            let wait = (next - now).min(Duration::from_millis(10));
            thread::sleep(wait);
            continue;
        }
        let mut following = next + interval;
        if now.duration_since(following) > interval * 2 {
            following = now + interval;
        }
        next = following;
        let snap = ctl.snapshot.lock().ok().and_then(|g| g.clone());
        let Some(snap) = snap else { continue; };
        let mut frame = pool.pop().unwrap_or_default();
        if !render_scene_snapshot_into(&snap, size.0, size.1, &mut frame) {
            if pool.len() < 4 {
                pool.push(frame);
            }
            continue;
        }
        let frame = Arc::new(frame);
        if let Ok(subs) = hub.subs.lock() {
            for sub in subs.iter() {
                if sub.paused.load(AtomicOrdering::SeqCst) {
                    continue;
                }
                // Canal cheio = codificador atrasado: descarta para este job.
                let _ = sub.tx.try_send(frame.clone());
            }
        }
        if let Ok(v) = Arc::try_unwrap(frame) {
            if pool.len() < 4 {
                pool.push(v);
            }
        }
    }
}

/// Arranca o FFmpeg com a entrada de vídeo em pipe (`rawvideo bgr0`), liga-o
/// ao renderizador partilhado da cena (fora da thread GTK) e inicia a thread
/// escritora que alimenta o stdin do FFmpeg sem bloquear a UI.
fn spawn_scene_process(
    args: &[String],
    log_path: &PathBuf,
    size: (u32, u32),
    fps: u32,
    output_path: Option<PathBuf>,
    fallback_args: Option<Vec<String>>,
) -> Result<SceneJob, String> {
    let mut child = spawn_ffmpeg(args, log_path)?;
    SCENE_JOB_GEN.fetch_add(1, AtomicOrdering::AcqRel);
    let stdin = match child.stdin.take() {
        Some(s) => s,
        None => {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Não foi possível abrir a entrada de vídeo do FFmpeg.".to_string());
        }
    };
    let (hub, sub_id, render_paused, rx, recycle_tx) = match subscribe_scene_frames(size, fps) {
        Ok(v) => v,
        Err(e) => {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
    };
    let writer = match thread::Builder::new()
        .name("lc-scene-writer".into())
        .spawn(move || {
            let mut stdin = stdin;
            while let Ok(frame) = rx.recv() {
                // Os pixels BGRX (4 bytes por pixel) são enviados tal como estão
                // na memória; `bgr0` no FFmpeg lê exatamente esse layout.
                let ok = {
                    let bytes = unsafe {
                        std::slice::from_raw_parts(frame.as_ptr() as *const u8, frame.len() * 4)
                    };
                    stdin.write_all(bytes).is_ok()
                };
                // Devolve o buffer ao pool do renderizador assim que possível.
                if let Ok(v) = Arc::try_unwrap(frame) {
                    let _ = recycle_tx.try_send(v);
                }
                if !ok {
                    break;
                }
            }
            // Fechar o stdin sinaliza EOF ao FFmpeg para finalizar o ficheiro.
        })
    {
        Ok(h) => h,
        Err(e) => {
            unsubscribe_scene_frames(&hub, sub_id);
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("Falha ao iniciar o escritor da cena: {}", e));
        }
    };
    Ok(SceneJob {
        child,
        log_path: log_path.clone(),
        output_path,
        fallback_args,
        started: Instant::now(),
        paused: false,
        size,
        fps,
        hub,
        sub_id,
        render_paused,
        writer: Some(writer),
    })
}

fn unique_output_path(dir: &PathBuf) -> PathBuf {
    let stamp = ProcCommand::new("date")
        .arg("+%Y%m%d_%H%M%S")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| {
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs().to_string())
                .unwrap_or_else(|_| "0".into())
        });
    let mut path = dir.join(format!("Livecore_{}.mp4", stamp));
    let mut n = 1;
    while path.exists() {
        path = dir.join(format!("Livecore_{}_{}.mp4", stamp, n));
        n += 1;
    }
    path
}

fn now_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn estimate_latency_from_parts(
    objects: &[SceneObject],
    captures: &HashMap<u64, capture::CaptureSurface>,
) -> u32 {
    let now = now_epoch_ms();
    let mut sum = 0u64;
    let mut n = 0u64;
    for obj in objects {
        if !obj.visible || !matches!(obj.kind, Kind::Camera | Kind::Window) {
            continue;
        }
        let Some(cap) = captures.get(&obj.id) else { continue; };
        if cap.captured_at_ms == 0 {
            continue;
        }
        let age = now.saturating_sub(cap.captured_at_ms);
        // Quadros antigos (>2,5 s) indicam captura parada; não contaminam a média.
        if age <= 2500 {
            sum += age;
            n += 1;
        }
    }
    if n > 0 {
        ((sum / n).min(1500)) as u32
    } else {
        0
    }
}

/// Latência atual (ms) entre a captura e a composição da cena, medida a partir
/// dos timestamps de origem dos quadros (ver `frame_ts_ms` no auxiliar).
pub fn current_scene_latency_ms(ui: &Ui) -> u32 {
    let st = ui.state.borrow();
    let caps = ui.capture_surfaces.borrow();
    let direct = estimate_latency_from_parts(&st.objects, &caps);
    if direct > 0 {
        ui.engine.scene_capture_latency_ms.set(direct);
        direct
    } else {
        ui.engine.scene_capture_latency_ms.get()
    }
}

fn start_portal_job(
    ui: &Ui,
    job_id: &str,
    cfg: serde_json::Value,
    output_path: Option<PathBuf>,
) -> Result<EngineJob, String> {
    ui.capture.engine_start(job_id, cfg)?;
    Ok(EngineJob::Portal(PortalJob {
        job_id: job_id.to_string(),
        output_path,
        paused: false,
    }))
}

/// Abaixo deste valor de `MemAvailable` (MiB) o início de gravação/transmissão
/// é recusado: com pouca RAM o kernel acaba por matar o jogo (OOM killer)
/// enquanto o Livecore, o FFmpeg e os auxiliares de captura alocam memória.
const MIN_AVAILABLE_MEMORY_MB: u64 = 2048;

fn parse_mem_available_mb(meminfo: &str) -> Option<u64> {
    meminfo.lines().find_map(|line| {
        let rest = line.strip_prefix("MemAvailable:")?;
        let kb = rest.split_whitespace().next()?.parse::<u64>().ok()?;
        Some(kb / 1024)
    })
}

fn available_memory_mb() -> Option<u64> {
    let text = fs::read_to_string("/proc/meminfo").ok()?;
    parse_mem_available_mb(&text)
}

fn ensure_enough_memory() -> Result<(), String> {
    let Some(avail) = available_memory_mb() else {
        return Ok(());
    };
    if avail >= MIN_AVAILABLE_MEMORY_MB {
        return Ok(());
    }
    Err(format!(
        "Memória RAM disponível insuficiente ({} MB livres; mínimo {} MB).\n\nFeche aplicativos pesados (navegador, servidor de mídia/DLNA como o Rygel, vídeo em segundo plano) antes de iniciar a gravação ou a live, para evitar que o sistema encerre o jogo por falta de memória.\n\nInsufficient available RAM ({} MB free; minimum {} MB). Close heavy applications before starting recording or going live.",
        avail, MIN_AVAILABLE_MEMORY_MB, avail, MIN_AVAILABLE_MEMORY_MB
    ))
}

pub fn start_record(ui: &Ui, record: &RecordSettings) -> Result<PathBuf, String> {
    sysopt::pause_rygel_async();
    ensure_enough_memory()?;
    let dir = expand_user_path(&record.output_dir);
    fs::create_dir_all(&dir)
        .map_err(|e| format!("Não foi possível criar a pasta de gravação {}: {}", dir.display(), e))?;
    let output = unique_output_path(&dir);
    let audio = {
        let settings = ui.settings.borrow();
        AudioRoute::from_settings(&settings.audio, &settings.live)
    };
    let job = if test_source_requested() {
        let backend_choice = ui.settings.borrow().live.capture_backend.clone();
        let backend = current_capture_backend(&backend_choice)?;
        match backend {
            CaptureBackend::Portal => {
                let cfg = portal_record_cfg(record, &output);
                start_portal_job(ui, PORTAL_RECORD_JOB, cfg, Some(output.clone()))?
            }
            CaptureBackend::X11 => {
                let (args, fallback) = build_record_args(record, &output, &audio)?;
                let log_path = engine_log_path("record");
                let child = spawn_ffmpeg(&args, &log_path)?;
                EngineJob::Ffmpeg(FfmpegJob {
                    child,
                    log_path,
                    output_path: Some(output.clone()),
                    fallback_args: fallback,
                    started: Instant::now(),
                    paused: false,
                })
            }
        }
    } else {
        let canvas = ui.settings.borrow().live.canvas.clone();
        let sync = scene_av_sync(ui);
        let (args, fallback, size, fps) =
            scene_record_spec(record, &output, &audio, sync, &canvas);
        let log_path = engine_log_path("record");
        EngineJob::Scene(spawn_scene_process(
            &args,
            &log_path,
            size,
            fps,
            Some(output.clone()),
            fallback,
        )?)
    };
    *ui.engine.recorder.borrow_mut() = Some(job);
    *ui.engine.rec_path.borrow_mut() = Some(output.clone());
    Ok(output)
}

pub fn start_stream(ui: &Ui, live: &LiveSettings) -> Result<(), String> {
    if live.protocol == "whip" {
        return Err("WebRTC/WHIP não é suportado por este motor. Escolha RTMP, RTMPS ou SRT.".into());
    }
    sysopt::pause_rygel_async();
    ensure_enough_memory()?;
    let audio = {
        let settings = ui.settings.borrow();
        AudioRoute::from_settings(&settings.audio, live)
    };
    if test_source_requested() {
        let backend = current_capture_backend(&live.capture_backend)?;
        let job = match backend {
            CaptureBackend::Portal => {
                let url = resolve_live_output_url(live)?;
                let cfg = portal_live_cfg(live, &url);
                start_portal_job(ui, PORTAL_LIVE_JOB, cfg, None)?
            }
            CaptureBackend::X11 => {
                let (args, fallback, _url) = build_live_args(live, &audio)?;
                let log_path = engine_log_path("stream");
                let child = spawn_ffmpeg(&args, &log_path)?;
                EngineJob::Ffmpeg(FfmpegJob {
                    child,
                    log_path,
                    output_path: None,
                    fallback_args: fallback,
                    started: Instant::now(),
                    paused: false,
                })
            }
        };
        *ui.engine.streamer.borrow_mut() = Some(job);
        return Ok(());
    }
    if ui.engine.streamer.borrow().is_some()
        || ui.engine.pending_stream_start.borrow().is_some()
    {
        return Ok(());
    }
    // Valida a configuração de rede de imediato; o probe de encoders e o
    // arranque do FFmpeg correm numa thread de fundo para a UI não congelar.
    let _ = resolve_live_output_url(live)?;
    if current_capture_backend(&live.capture_backend).is_err() {
        // O backend de captura de tela não afeta o motor de cena; ignora.
    }
    let sync = scene_av_sync(ui);
    let live_owned = live.clone();
    let audio_owned = audio;
    let (tx, rx) = std::sync::mpsc::channel::<Result<SceneJob, String>>();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_w = cancel.clone();
    thread::Builder::new()
        .name("lc-stream-start".into())
        .spawn(move || {
            let res = scene_live_spec(&live_owned, &audio_owned, sync).and_then(
                |(args, fallback, size, fps)| {
                    let log_path = engine_log_path("stream");
                    spawn_scene_process(&args, &log_path, size, fps, None, fallback)
                },
            );
            match res {
                Ok(job) => {
                    if cancel_w.load(AtomicOrdering::SeqCst) {
                        let mut job = job;
                        let _ = stop_scene_job(&mut job);
                        return;
                    }
                    match tx.send(Ok(job)) {
                        Ok(()) => {}
                        Err(SendError(Ok(mut job))) => {
                            let _ = stop_scene_job(&mut job);
                        }
                        Err(SendError(Err(_))) => {}
                    }
                }
                Err(e) => {
                    if !cancel_w.load(AtomicOrdering::SeqCst) {
                        let _ = tx.send(Err(e));
                    }
                }
            }
        })
        .map_err(|e| format!("Falha ao iniciar a tarefa de transmissão: {}", e))?;
    *ui.engine.pending_stream_start.borrow_mut() = Some(PendingStreamStart { rx, cancel });
    Ok(())
}
fn signal_pid(pid: u32, sig: &str) -> Result<(), String> {
    let status = ProcCommand::new("kill")
        .arg(sig)
        .arg(pid.to_string())
        .status()
        .map_err(|e| format!("Falha ao enviar sinal {}: {}", sig, e))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("Falha ao enviar sinal {} ao FFmpeg", sig))
    }
}

pub fn set_record_paused(ui: &Ui, paused: bool) -> Result<(), String> {
    let mut guard = ui.engine.recorder.borrow_mut();
    let Some(job) = guard.as_mut() else { return Ok(()); };
    match job {
        EngineJob::Ffmpeg(j) => {
            if j.paused == paused {
                return Ok(());
            }
            signal_pid(j.child.id(), if paused { "-STOP" } else { "-CONT" })?;
            j.paused = paused;
        }
        EngineJob::Portal(j) => {
            if j.paused == paused {
                return Ok(());
            }
            ui.capture.engine_pause(&j.job_id, paused)?;
            j.paused = paused;
        }
        EngineJob::Scene(j) => {
            if j.paused == paused {
                return Ok(());
            }
            signal_pid(j.child.id(), if paused { "-STOP" } else { "-CONT" })?;
            j.paused = paused;
            // Só este trabalho deixa de receber quadros; se o renderizador
            // for partilhado com outro (ex.: live), ele continua a receber.
            j.render_paused.store(paused, AtomicOrdering::SeqCst);
        }
    }
    Ok(())
}

fn wait_portal_stop(ui: &Ui, job_id: &str, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    loop {
        let evs = ui.capture.take_engine_events();
        let mut done = false;
        let mut leftover = Vec::new();
        for ev in evs {
            let typ = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
            let name = ev.get("event").and_then(|v| v.as_str()).unwrap_or("");
            let jid = ev.get("jobId").and_then(|v| v.as_str()).unwrap_or("");
            if (typ == "event" && name == "engine-stopped" && jid == job_id)
                || (typ == "event" && name == "engine-helper-dead")
            {
                done = true;
            } else {
                leftover.push(ev);
            }
        }
        if !leftover.is_empty() {
            ui.engine.deferred_portal_events.borrow_mut().extend(leftover);
        }
        if done || Instant::now() >= deadline {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_child_timeout(child: &mut Child, timeout: Duration) -> Result<bool, String> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return Ok(true),
            Ok(None) => {
                if Instant::now() >= deadline {
                    return Ok(false);
                }
                thread::sleep(Duration::from_millis(15));
            }
            Err(e) => return Err(format!("Falha ao aguardar o FFmpeg: {}", e)),
        }
    }
}

fn stop_ffmpeg_job(j: &mut FfmpegJob) -> Result<(), String> {
    if j.paused {
        let _ = signal_pid(j.child.id(), "-CONT");
        j.paused = false;
    }
    if let Some(mut stdin) = j.child.stdin.take() {
        let _ = stdin.write_all(b"q\n");
        let _ = stdin.flush();
        drop(stdin);
    }
    let grace = if j.output_path.is_some() {
        Duration::from_secs(5)
    } else {
        Duration::from_millis(1200)
    };
    if wait_child_timeout(&mut j.child, grace)? {
        return Ok(());
    }
    let _ = signal_pid(j.child.id(), "-TERM");
    if wait_child_timeout(&mut j.child, Duration::from_millis(400))? {
        return Ok(());
    }
    let _ = j.child.kill();
    let _ = j.child.wait();
    Ok(())
}

fn stop_scene_job(j: &mut SceneJob) -> Result<(), String> {
    if j.paused {
        let _ = signal_pid(j.child.id(), "-CONT");
        j.paused = false;
    }
    // Cancelar a subscrição fecha o canal para o escritor, que larga o stdin
    // do FFmpeg (EOF). Se outro trabalho partilhar o renderizador, este
    // continua ativo para ele. O sinal INT conclui a transcrição de forma
    // limpa; se o servidor RTMP estiver bloqueado, TERM/KILL garantem o fim.
    j.render_paused.store(true, AtomicOrdering::SeqCst);
    j.unsubscribe();
    let grace = if j.output_path.is_some() {
        Duration::from_secs(5)
    } else {
        Duration::from_millis(1200)
    };
    let _ = signal_pid(j.child.id(), "-INT");
    let mut exited = wait_child_timeout(&mut j.child, grace).unwrap_or(true);
    if !exited {
        let _ = signal_pid(j.child.id(), "-TERM");
        exited = wait_child_timeout(&mut j.child, Duration::from_millis(400)).unwrap_or(true);
    }
    if !exited {
        let _ = j.child.kill();
        let _ = j.child.wait();
    }
    if let Some(writer) = j.writer.take() {
        let _ = writer.join();
    }
    Ok(())
}

pub fn stop_job(ui: &Ui, job: &mut EngineJob) -> Result<(), String> {
    match job {
        EngineJob::Ffmpeg(j) => stop_ffmpeg_job(j),
        EngineJob::Portal(j) => {
            j.paused = false;
            let _ = ui.capture.engine_stop(&j.job_id);
            wait_portal_stop(ui, &j.job_id, Duration::from_secs(3));
            Ok(())
        }
        EngineJob::Scene(j) => stop_scene_job(j),
    }
}

fn cancel_pending_stream_start(ui: &Ui) {
    if let Some(p) = ui.engine.pending_stream_start.borrow_mut().take() {
        p.cancel.store(true, AtomicOrdering::SeqCst);
        // Se o arranque terminou entre o clique em Encerrar e este cancelamento,
        // o trabalho já pode estar no canal; retirá-lo e pará-lo evita deixar
        // um FFmpeg/threads órfãos.
        loop {
            match p.rx.try_recv() {
                Ok(Ok(mut job)) => {
                    let _ = thread::Builder::new()
                        .name("lc-stream-stop".into())
                        .spawn(move || {
                            let _ = stop_scene_job(&mut job);
                        });
                }
                Ok(Err(_)) => {}
                Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
            }
        }
    }
}

/// Para o gravador (se ativo) sem alterar a UI; devolve o caminho do ficheiro.
pub fn stop_recorder_raw(ui: &Ui) -> Option<PathBuf> {
    let mut job = ui.engine.recorder.borrow_mut().take()?;
    let path = job.output_path();
    let _ = stop_job(ui, &mut job);
    path
}

fn show_record_saved_dialog(ui: &Ui, path: Option<PathBuf>) {
    let Some(p) = path else { return; };
    let pt = dialogs_pt(ui);
    if p.exists() {
        let msg = if pt {
            format!("Arquivo salvo em:\n{}", p.display())
        } else {
            format!("File saved at:\n{}", p.display())
        };
        info_dialog(
            ui,
            if pt { "Gravação finalizada" } else { "Recording finished" },
            &msg,
        );
    } else {
        let msg = if pt {
            "Nenhum arquivo foi criado: a captura ainda não tinha começado (por exemplo, o seletor de tela do Portal foi fechado).".to_string()
        } else {
            "No file was created: capture had not started yet (for example, the Portal screen picker was closed).".to_string()
        };
        info_dialog(ui, if pt { "Gravação cancelada" } else { "Recording canceled" }, &msg);
    }
}

/// Para o gravador sem bloquear a thread GTK. `notify` indica se o diálogo de
/// ficheiro salvo deve aparecer quando a finalização terminar (processado em
/// `poll_recorder`).
pub fn stop_recorder_async(ui: &Ui, notify: bool) {
    let Some(job) = ui.engine.recorder.borrow_mut().take() else {
        return;
    };
    let path = job.output_path();
    match job {
        EngineJob::Portal(mut j) => {
            // O Portal precisa da UI para drenar eventos; a paragem é rápida.
            j.paused = false;
            let _ = ui.capture.engine_stop(&j.job_id);
            wait_portal_stop(ui, &j.job_id, Duration::from_secs(3));
            if notify {
                show_record_saved_dialog(ui, path);
            }
        }
        EngineJob::Ffmpeg(j) => {
            let (tx, rx) = std::sync::mpsc::channel();
            *ui.engine.pending_record_stop.borrow_mut() = Some((rx, notify));
            let _ = thread::Builder::new()
                .name("lc-record-stop".into())
                .spawn(move || {
                    let mut j = j;
                    let _ = stop_ffmpeg_job(&mut j);
                    let _ = tx.send(path);
                });
        }
        EngineJob::Scene(mut j) => {
            let (tx, rx) = std::sync::mpsc::channel();
            *ui.engine.pending_record_stop.borrow_mut() = Some((rx, notify));
            let _ = thread::Builder::new()
                .name("lc-record-stop".into())
                .spawn(move || {
                    let _ = stop_scene_job(&mut j);
                    let _ = tx.send(path);
                });
        }
    }
}
fn poll_pending_record_stop(ui: &Ui) {
    let done = {
        let guard = ui.engine.pending_record_stop.borrow();
        match guard.as_ref() {
            Some((rx, notify)) => match rx.try_recv() {
                Ok(path) => Some((*notify, path)),
                Err(TryRecvError::Empty) => None,
                Err(TryRecvError::Disconnected) => Some((*notify, None)),
            },
            None => None,
        }
    };
    if let Some((notify, path)) = done {
        ui.engine.pending_record_stop.borrow_mut().take();
        if notify {
            show_record_saved_dialog(ui, path);
        }
    }
}

pub fn stop_streamer_raw(ui: &Ui) {
    cancel_pending_stream_start(ui);
    if let Some(mut job) = ui.engine.streamer.borrow_mut().take() {
        let _ = stop_job(ui, &mut job);
    }
    *ui.engine.live_retry_at.borrow_mut() = None;
}

/// Encerra a live sem bloquear a thread GTK: retira o trabalho do estado,
/// cancela um arranque pendente e termina o FFmpeg/threads em segundo plano.
pub fn stop_streamer_async(ui: &Ui) {
    cancel_pending_stream_start(ui);
    *ui.engine.live_retry_at.borrow_mut() = None;
    let Some(job) = ui.engine.streamer.borrow_mut().take() else {
        return;
    };
    match job {
        EngineJob::Portal(j) => {
            let _ = ui.capture.engine_stop(&j.job_id);
        }
        mut job @ (EngineJob::Ffmpeg(_) | EngineJob::Scene(_)) => {
            let _ = thread::Builder::new()
                .name("lc-stream-stop".into())
                .spawn(move || match &mut job {
                    EngineJob::Ffmpeg(j) => {
                        let _ = stop_ffmpeg_job(j);
                    }
                    EngineJob::Scene(j) => {
                        let _ = stop_scene_job(j);
                    }
                    EngineJob::Portal(_) => {}
                });
        }
    }
}

pub fn shutdown(ui: &Ui) {
    *ui.engine.live_retry_at.borrow_mut() = None;
    ui.media.live.set(false);
    cancel_pending_stream_start(ui);
    stop_streamer_raw(ui);
    let _ = stop_recorder_raw(ui);
    *ui.engine.rec_path.borrow_mut() = None;
}
enum ExitedJob {
    Ffmpeg(FfmpegJob, bool),
    Scene(SceneJob, bool),
}

fn take_exited_job(slot: &Rc<RefCell<Option<EngineJob>>>) -> Option<ExitedJob> {
    let mut guard = slot.borrow_mut();
    let done = match guard.as_mut() {
        Some(EngineJob::Ffmpeg(job)) => match job.child.try_wait() {
            Ok(Some(status)) => Some(status.success()),
            Ok(None) => None,
            Err(_) => Some(false),
        },
        Some(EngineJob::Scene(job)) => match job.child.try_wait() {
            Ok(Some(status)) => Some(status.success()),
            Ok(None) => None,
            Err(_) => Some(false),
        },
        _ => None,
    }?;
    match guard.take() {
        Some(EngineJob::Ffmpeg(job)) => Some(ExitedJob::Ffmpeg(job, done)),
        Some(EngineJob::Scene(job)) => Some(ExitedJob::Scene(job, done)),
        _ => None,
    }
}

fn dialogs_pt(ui: &Ui) -> bool {
    ui.settings.borrow().language_pt
}

pub fn poll(ui: &Ui) {
    process_portal_events(ui);
    poll_pending_record_stop(ui);
    poll_recorder(ui);
    poll_streamer(ui);
}

/// Emite um frame composto para cada trabalho de cena ativo cujo intervalo
/// de FPS já venceu. Chamado por timer no laço GTK; nunca bloqueia a UI
/// (o canal para o escritor é limitado e descarta se o codificador atrasar).
pub fn tick_scene(ui: &Ui) {
    // Instala imediatamente um arranque de live concluído (timer 16 ms),
    // minimizando o intervalo sem vídeo enquanto o áudio já corre no FFmpeg.
    let _ = poll_pending_stream_start(ui);
    let has_scene_job = matches!(&*ui.engine.recorder.borrow(), Some(EngineJob::Scene(_)))
        || matches!(&*ui.engine.streamer.borrow(), Some(EngineJob::Scene(_)));
    sync_output_faders(ui, has_scene_job);
    if !has_scene_job {
        return;
    }
    // A thread GTK apenas publica um instantâneo leve (objetos + Arc dos
    // pixels); a composição/desenho 1080p corre na thread dedicada do motor.
    let snapshot = build_scene_render_snapshot(ui);
    let latency = estimate_latency_from_parts(&snapshot.objects, &snapshot.captures);
    if latency > 0 {
        ui.engine.scene_capture_latency_ms.set(latency);
    }
    for slot in [&ui.engine.recorder, &ui.engine.streamer] {
        let mut guard = slot.borrow_mut();
        if let Some(EngineJob::Scene(job)) = guard.as_mut() {
            job.update_snapshot(snapshot.clone());
        }
    }
}
fn process_portal_events(ui: &Ui) {
    let mut events = std::mem::take(&mut *ui.engine.deferred_portal_events.borrow_mut());
    events.extend(ui.capture.take_engine_events());
    for ev in events {
        let typ = ev.get("type").and_then(|v| v.as_str()).unwrap_or("");
        if typ == "response" {
            let cmd = ev.get("engineCmd").and_then(|v| v.as_str()).unwrap_or("");
            if cmd == "engine_start" {
                let ok = ev.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                if !ok {
                    let job_id = ev.get("jobId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                    let err = ev
                        .get("error")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or("Não foi possível iniciar a captura pelo Portal.")
                        .to_string();
                    let canceled = ev.get("canceled").and_then(|v| v.as_bool()).unwrap_or(false)
                        || err.to_lowercase().contains("cancel");
                    fail_portal_job(ui, &job_id, err, canceled, true);
                }
            }
            continue;
        }
        let name = ev.get("event").and_then(|v| v.as_str()).unwrap_or("");
        match name {
            "engine-failed" => {
                let job_id = ev.get("jobId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                let err = ev
                    .get("error")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("A captura pelo Portal foi interrompida.")
                    .to_string();
                let canceled = ev.get("canceled").and_then(|v| v.as_bool()).unwrap_or(false)
                    || err.to_lowercase().contains("cancel");
                fail_portal_job(ui, &job_id, err, canceled, false);
            }
            "engine-helper-dead" => {
                let err = ev
                    .get("error")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or("O auxiliar de captura encerrou inesperadamente.")
                    .to_string();
                fail_portal_job(ui, PORTAL_RECORD_JOB, err.clone(), false, false);
                fail_portal_job(ui, PORTAL_LIVE_JOB, err, false, false);
            }
            _ => {}
        }
    }
}

fn fail_portal_job(ui: &Ui, job_id: &str, err: String, canceled: bool, immediate_fail: bool) {
    match job_id {
        PORTAL_RECORD_JOB => {
            let is_portal = matches!(
                ui.engine.recorder.borrow().as_ref(),
                Some(EngineJob::Portal(_))
            );
            if !is_portal {
                return;
            }
            ui.engine.recorder.borrow_mut().take();
            portal_record_failed(ui, &err, canceled);
        }
        PORTAL_LIVE_JOB => {
            let is_portal = matches!(
                ui.engine.streamer.borrow().as_ref(),
                Some(EngineJob::Portal(_))
            );
            if !is_portal {
                return;
            }
            ui.engine.streamer.borrow_mut().take();
            portal_live_failed(ui, &err, canceled, immediate_fail);
        }
        _ => {}
    }
}

fn portal_record_failed(ui: &Ui, err: &str, canceled: bool) {
    ui.media.record.set(RecordState::Idle);
    ui.media.record_with_live.set(false);
    *ui.engine.rec_path.borrow_mut() = None;
    sync_stage_controls(ui);
    let pt = dialogs_pt(ui);
    let title = if canceled {
        if pt { "Gravação cancelada" } else { "Recording canceled" }
    } else if pt {
        "Gravação interrompida"
    } else {
        "Recording stopped unexpectedly"
    };
    let body = if pt {
        format!("A captura de tela pelo Portal não foi concluída.\n\n{}", err)
    } else {
        format!("Portal screen capture did not complete.\n\n{}", err)
    };
    info_dialog(ui, title, &body);
}

fn abort_live_portal(ui: &Ui, title_pt: &str, title_en: &str, body: &str) {
    *ui.engine.live_retry_at.borrow_mut() = None;
    ui.engine.live_attempts.set(0);
    ui.media.live.set(false);
    if ui.media.record_with_live.get() {
        ui.media.record_with_live.set(false);
        stop_recorder_async(ui, false);
        ui.media.record.set(RecordState::Idle);
        *ui.engine.rec_path.borrow_mut() = None;
    }
    sync_stage_controls(ui);
    let pt = dialogs_pt(ui);
    info_dialog(ui, if pt { title_pt } else { title_en }, body);
}

fn portal_live_failed(ui: &Ui, err: &str, canceled: bool, immediate_fail: bool) {
    if !ui.media.live.get() {
        return;
    }
    if canceled {
        let body = if dialogs_pt(ui) {
            format!("A seleção de tela do Portal foi cancelada.\n\n{}", err)
        } else {
            format!("The Portal screen selection was canceled.\n\n{}", err)
        };
        abort_live_portal(ui, "Transmissão cancelada", "Stream canceled", &body);
        return;
    }
    if immediate_fail {
        let body = if dialogs_pt(ui) {
            format!("Não foi possível iniciar a captura de tela pelo Portal.\n\n{}", err)
        } else {
            format!("Could not start Portal screen capture.\n\n{}", err)
        };
        abort_live_portal(ui, "Erro ao iniciar transmissão", "Could not start stream", &body);
        return;
    }
    handle_stream_failure(ui, err);
}

fn finish_recorder_job(ui: &Ui, ok: bool, log_path: &PathBuf, path: Option<PathBuf>) {
    let log = read_log_tail(log_path);
    ui.media.record.set(RecordState::Idle);
    ui.media.record_with_live.set(false);
    *ui.engine.rec_path.borrow_mut() = None;
    sync_stage_controls(ui);
    let pt = dialogs_pt(ui);
    let title = if ok {
        if pt { "Gravação finalizada" } else { "Recording finished" }
    } else if pt {
        "Gravação interrompida"
    } else {
        "Recording stopped unexpectedly"
    };
    let mut body = if ok {
        if pt {
            format!("Arquivo salvo em:\n{}", path.as_ref().map(|p| p.display().to_string()).unwrap_or_default())
        } else {
            format!("File saved at:\n{}", path.as_ref().map(|p| p.display().to_string()).unwrap_or_default())
        }
    } else if pt {
        "O FFmpeg terminou inesperadamente. Verifique a pasta de destino e o log abaixo.".to_string()
    } else {
        "FFmpeg exited unexpectedly. Check the destination folder and the log below.".to_string()
    };
    if !log.is_empty() {
        body.push_str("\n\n");
        body.push_str(&log);
    }
    info_dialog(ui, title, &body);
}

fn poll_recorder(ui: &Ui) {
    let Some(exited) = take_exited_job(&ui.engine.recorder) else { return; };
    match exited {
        ExitedJob::Ffmpeg(job, ok) => {
            if !ok && job.started.elapsed() < Duration::from_secs(8) {
                if let Some(fb) = job.fallback_args.clone() {
                    let log_path = engine_log_path("record");
                    if let Ok(child) = spawn_ffmpeg(&fb, &log_path) {
                        let newjob = EngineJob::Ffmpeg(FfmpegJob {
                            child,
                            log_path,
                            output_path: job.output_path.clone(),
                            fallback_args: None,
                            started: Instant::now(),
                            paused: false,
                        });
                        *ui.engine.recorder.borrow_mut() = Some(newjob);
                        return;
                    }
                }
            }
            finish_recorder_job(ui, ok, &job.log_path, job.output_path.clone());
        }
        ExitedJob::Scene(mut job, ok) => {
            if !ok && job.started.elapsed() < Duration::from_secs(8) {
                if let Some(fb) = job.fallback_args.take() {
                    job.finish_threads();
                    let log_path = engine_log_path("record");
                    if let Ok(newjob) = spawn_scene_process(
                        &fb,
                        &log_path,
                        job.size,
                        job.fps,
                        job.output_path.clone(),
                        None,
                    ) {
                        *ui.engine.recorder.borrow_mut() = Some(EngineJob::Scene(newjob));
                        return;
                    }
                }
            }
            job.finish_threads();
            finish_recorder_job(ui, ok, &job.log_path, job.output_path.clone());
        }
    }
}

fn stream_start_failed(ui: &Ui, err: &str) {
    *ui.engine.live_retry_at.borrow_mut() = None;
    ui.engine.live_attempts.set(0);
    ui.media.live.set(false);
    if ui.media.record_with_live.get() {
        ui.media.record_with_live.set(false);
        stop_recorder_async(ui, false);
        ui.media.record.set(RecordState::Idle);
        *ui.engine.rec_path.borrow_mut() = None;
    }
    sync_stage_controls(ui);
    let pt = dialogs_pt(ui);
    info_dialog(
        ui,
        if pt { "Erro ao iniciar Live" } else { "Could not start Live" },
        err,
    );
}

fn stream_gave_up(ui: &Ui, log: &str) {
    *ui.engine.live_retry_at.borrow_mut() = None;
    ui.engine.live_attempts.set(0);
    ui.media.live.set(false);
    let had_simul = ui.media.record_with_live.get();
    if had_simul {
        ui.media.record_with_live.set(false);
        let _ = stop_recorder_raw(ui);
        ui.media.record.set(RecordState::Idle);
        *ui.engine.rec_path.borrow_mut() = None;
    }
    sync_stage_controls(ui);
    let pt = dialogs_pt(ui);
    let title = if pt { "Live interrompida" } else { "Live stream stopped" };
    let mut body = if pt {
        "A transmissão terminou inesperadamente. Verifique a URL do servidor, a chave e a conexão.".to_string()
    } else {
        "The stream ended unexpectedly. Check the server URL, stream key and connection.".to_string()
    };
    if !log.is_empty() {
        body.push_str("\n\n");
        body.push_str(log);
    }
    info_dialog(ui, title, &body);
}

fn handle_stream_failure(ui: &Ui, log: &str) {
    if !ui.media.live.get() {
        return;
    }
    let (auto, max, delay) = {
        let s = ui.settings.borrow();
        (
            s.live.auto_reconnect,
            s.live.reconnect_max_attempts.max(1),
            s.live.reconnect_delay_seconds.clamp(1, 30) as u64,
        )
    };
    let attempts = ui.engine.live_attempts.get();
    if auto && attempts < max {
        ui.engine.live_attempts.set(attempts + 1);
        *ui.engine.live_retry_at.borrow_mut() = Some(Instant::now() + Duration::from_secs(delay));
        return;
    }
    stream_gave_up(ui, log);
}

fn poll_pending_stream_start(ui: &Ui) -> bool {
    let outcome: Option<Option<Result<SceneJob, String>>> = {
        let guard = ui.engine.pending_stream_start.borrow();
        if let Some(p) = guard.as_ref() {
            match p.rx.try_recv() {
                Ok(res) => Some(Some(res)),
                Err(TryRecvError::Empty) => Some(None),
                Err(TryRecvError::Disconnected) => {
                    Some(Some(Err("A inicialização da live foi interrompida.".into())))
                }
            }
        } else {
            None
        }
    };
    match outcome {
        Some(Some(res)) => {
            ui.engine.pending_stream_start.borrow_mut().take();
            match res {
                Ok(job) => {
                    if !ui.media.live.get() || ui.engine.streamer.borrow().is_some() {
                        let mut job = job;
                        let _ = thread::spawn(move || {
                            let _ = stop_scene_job(&mut job);
                        });
                        return true;
                    }
                    *ui.engine.streamer.borrow_mut() = Some(EngineJob::Scene(job));
                    sync_stage_controls(ui);
                }
                Err(e) => {
                    if ui.media.live.get() {
                        stream_start_failed(ui, &e);
                    }
                }
            }
            true
        }
        Some(None) => true,
        None => false,
    }
}

fn poll_streamer(ui: &Ui) {
    if poll_pending_stream_start(ui) {
        return;
    }
    // Reconexão agendada.
    let retry_due = {
        let mut at = ui.engine.live_retry_at.borrow_mut();
        match *at {
            Some(t) if Instant::now() >= t => {
                *at = None;
                true
            }
            _ => false,
        }
    };
    if retry_due && ui.media.live.get() && ui.engine.streamer.borrow().is_none() {
        let live = ui.settings.borrow().live.clone();
        if let Err(e) = start_stream(ui, &live) {
            handle_stream_failure(ui, &e);
        }
        return;
    }

    let Some(exited) = take_exited_job(&ui.engine.streamer) else { return; };
    match exited {
        ExitedJob::Ffmpeg(job, ok) => {
            if !ok && job.started.elapsed() < Duration::from_secs(8) {
                if let Some(fb) = job.fallback_args.clone() {
                    let log_path = engine_log_path("stream");
                    if let Ok(child) = spawn_ffmpeg(&fb, &log_path) {
                        let newjob = EngineJob::Ffmpeg(FfmpegJob {
                            child,
                            log_path,
                            output_path: None,
                            fallback_args: None,
                            started: Instant::now(),
                            paused: false,
                        });
                        *ui.engine.streamer.borrow_mut() = Some(newjob);
                        return;
                    }
                }
            }
            let log = read_log_tail(&job.log_path);
            handle_stream_failure(ui, &log);
        }
        ExitedJob::Scene(mut job, ok) => {
            if !ok && job.started.elapsed() < Duration::from_secs(8) {
                if let Some(fb) = job.fallback_args.take() {
                    job.finish_threads();
                    let log_path = engine_log_path("stream");
                    if let Ok(newjob) = spawn_scene_process(
                        &fb,
                        &log_path,
                        job.size,
                        job.fps,
                        None,
                        None,
                    ) {
                        *ui.engine.streamer.borrow_mut() = Some(EngineJob::Scene(newjob));
                        return;
                    }
                }
            }
            job.finish_threads();
            let log = read_log_tail(&job.log_path);
            handle_stream_failure(ui, &log);
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn has_seq(args: &[String], seq: &[&str]) -> bool {
        args.windows(seq.len()).any(|w| {
            w.iter().zip(seq.iter()).all(|(a, b)| a == b)
        })
    }

    fn base_live() -> LiveSettings {
        LiveSettings::default()
    }

    fn base_record() -> RecordSettings {
        RecordSettings {
            encoder: "x264".into(),
            codec: "h264".into(),
            scale: "1280x720".into(),
            output_dir: "~/Vídeos/Livecore".into(),
            ..RecordSettings::default()
        }
    }

    #[test]
    fn live_url_resolution_uses_default_ingest_and_appends_key_once() {
        let mut live = base_live();
        live.platform = "YouTube".into();
        live.server_url = String::new();
        live.stream_key = "abc-123".into();
        assert_eq!(
            resolve_live_output_url(&live).unwrap(),
            "rtmp://a.rtmp.youtube.com/live2/abc-123"
        );

        // A chave já presente no URL não é duplicada.
        live.server_url = "rtmp://a.rtmp.youtube.com/live2/abc-123".into();
        assert_eq!(
            resolve_live_output_url(&live).unwrap(),
            "rtmp://a.rtmp.youtube.com/live2/abc-123"
        );

        // Placeholder {key} é substituído (ex.: Restream).
        live.platform = "Restream".into();
        live.server_url = "rtmp://live.restream.io/live/{key}".into();
        live.stream_key = "re_999".into();
        assert_eq!(
            resolve_live_output_url(&live).unwrap(),
            "rtmp://live.restream.io/live/re_999"
        );

        // Sem chave usa o URL tal como configurado.
        live.stream_key = String::new();
        live.server_url = "srt://live.example.com:9999".into();
        assert_eq!(resolve_live_output_url(&live).unwrap(), "srt://live.example.com:9999");
    }

    #[test]
    fn live_url_resolution_rejects_missing_or_invalid_server() {
        let mut live = base_live();
        live.platform = "RTMP/SRT Personalizado".into();
        live.server_url = String::new();
        assert!(resolve_live_output_url(&live).is_err());

        live.server_url = "https://not-a-stream.example".into();
        assert!(resolve_live_output_url(&live).is_err());
    }

    #[test]
    fn record_args_include_capture_audio_and_mp4_output() {
        std::env::set_var("DISPLAY", ":0");
        let rec = base_record();
        let out = std::env::temp_dir().join("livecore-engine-test.mp4");
        let (args, fallback) = build_record_args(&rec, &out, &AudioRoute::default()).unwrap();
        assert!(has_seq(&args, &["-f", "x11grab"]));
        let vs_pos = args.iter().position(|a| a == "-video_size").expect("video_size");
        assert!(args[vs_pos + 1].contains('x'));
        assert!(args.iter().any(|a| a == "@DEFAULT_MONITOR@") || args.iter().any(|a| a.starts_with("anullsrc")));
        assert!(has_seq(&args, &["-movflags", "+frag_keyframe+empty_moov+default_base_moof"]));
        assert!(args.iter().any(|a| a.contains("1280:720:force_original_aspect_ratio=decrease")));
        assert_eq!(args.last().unwrap(), &out.to_string_lossy().to_string());
        // Com encoder forçado a software não há fallback pendente.
        assert!(fallback.is_none());
        // Software args determinísticos para x264.
        assert!(has_seq(&args, &["-c:v", "libx264"]));
        assert!(has_seq(&args, &["-c:a", "aac"]));
    }

    #[test]
    fn live_args_respect_protocol_key_and_reject_whip() {
        std::env::set_var("DISPLAY", ":0");
        let mut live = base_live();
        live.platform = "YouTube".into();
        live.protocol = "rtmp".into();
        live.encoder = "x264".into();
        live.codec = "h264".into();
        live.server_url = String::new();
        live.stream_key = "key-live".into();
        live.scale = "1280x720".into();

        let (args, fallback, url) = build_live_args(&live, &AudioRoute::default()).unwrap();
        assert_eq!(url, "rtmp://a.rtmp.youtube.com/live2/key-live");
        assert!(has_seq(&args, &["-f", "flv", "-flvflags", "no_duration_filesize"]));
        assert!(has_seq(&args, &["-c:v", "libx264"]));
        assert_eq!(args.last().unwrap(), &url);
        assert!(fallback.is_none());

        // SRT usa mpegts e o URL final correspondente.
        live.protocol = "srt".into();
        live.server_url = "srt://srt.example.com:9000?streamid=x".into();
        live.stream_key = String::new();
        let (args, _fb, url) = build_live_args(&live, &AudioRoute::default()).unwrap();
        assert!(has_seq(&args, &["-f", "mpegts"]));
        assert_eq!(url, "srt://srt.example.com:9000?streamid=x");

        // WHIP é rejeitado com mensagem clara antes de arrancar o processo.
        live.protocol = "whip".into();
        let err = build_live_args(&live, &AudioRoute::default()).unwrap_err();
        assert!(err.to_lowercase().contains("whip"));
    }

    #[test]
    fn live_args_fallback_is_forced_to_software_when_nvenc_requested() {
        std::env::set_var("DISPLAY", ":0");
        let mut live = base_live();
        live.platform = "Twitch".into();
        live.protocol = "rtmp".into();
        live.encoder = "nvenc".into();
        live.codec = "h264".into();
        live.scale = "native".into();
        // Mesmo sem GPU, `nvenc` explícito tenta o encoder pedido e prepara
        // o fallback libx264; com GPU, o fallback também deve ser libx264.
        let (args, fallback, _url) = build_live_args(&live, &AudioRoute::default()).unwrap();
        let sw = fallback.expect("fallback software deve estar presente para nvenc");
        assert!(has_seq(&sw, &["-c:v", "libx264"]));
        assert!(!has_seq(&sw, &["-c:v", "h264_nvenc"]));
        if nvenc_available() {
            assert!(has_seq(&args, &["-c:v", "h264_nvenc"]));
        } else {
            assert!(has_seq(&args, &["-c:v", "libx264"]));
        }
    }
    #[test]
    fn capture_backend_auto_selects_portal_on_wayland_and_x11_on_x11() {
        assert_eq!(
            resolve_capture_backend("auto", "wayland", "").unwrap(),
            CaptureBackend::Portal
        );
        assert_eq!(
            resolve_capture_backend("auto", "wayland", "wayland-0").unwrap(),
            CaptureBackend::Portal
        );
        assert_eq!(
            resolve_capture_backend("", "", "wayland-0").unwrap(),
            CaptureBackend::Portal
        );
        assert_eq!(
            resolve_capture_backend("auto", "x11", "").unwrap(),
            CaptureBackend::X11
        );
        assert_eq!(
            resolve_capture_backend("auto", "tty", "").unwrap(),
            CaptureBackend::X11
        );
    }

    #[test]
    fn capture_backend_explicit_override_validates_values() {
        assert_eq!(
            resolve_capture_backend("portal", "x11", "").unwrap(),
            CaptureBackend::Portal
        );
        assert_eq!(
            resolve_capture_backend("PipeWire", "wayland", "wayland-0").unwrap(),
            CaptureBackend::Portal
        );
        // X11 forçado é aceite mesmo em Wayland (a UI avisa).
        assert_eq!(
            resolve_capture_backend("x11", "wayland", "wayland-0").unwrap(),
            CaptureBackend::X11
        );
        assert!(resolve_capture_backend("vulkan", "wayland", "").is_err());
    }

    #[test]
    fn scene_record_spec_encodes_composed_rawvideo_without_screen_grab_or_portal() {
        std::env::set_var("DISPLAY", ":0");
        let rec = base_record();
        let out = PathBuf::from("/tmp/livecore-scene-test.mp4");
        let (args, fallback, size, fps) = scene_record_spec(&rec, &out, &AudioRoute::default(), AvSync::default(), "1920x1080");
        assert_eq!(size, (1280, 720));
        assert_eq!(fps, snap_option(&FPS_VALUES, rec.fps));
        assert!(has_seq(&args, &["-f", "rawvideo"]));
        assert!(has_seq(&args, &["-pix_fmt", "bgr0"]));
        assert!(has_seq(&args, &["-video_size", "1280x720"]));
        assert!(has_seq(&args, &["-i", "pipe:0"]));
        assert!(has_seq(&args, &["-map", "0:v:0"]));
        assert!(has_seq(&args, &["-map", "[aout]"]));
        assert!(args.iter().any(|a| a.contains("amix=inputs=2")));
        assert!(has_seq(&args, &["-vf", "format=yuv420p"]));
        assert!(has_seq(&args, &["-c:v", "libx264"]));
        assert!(has_seq(&args, &["-movflags", "+frag_keyframe+empty_moov+default_base_moof"]));
        assert_eq!(args.last().unwrap(), &out.to_string_lossy().to_string());
        assert!(!args.iter().any(|a| a == "x11grab" || a == "pipewiresrc"));
        // Gravação: timestamps do vídeo ancorados no relógio real + CFR, para
        // que frames descartados (encoder/UI lenta) sejam repetidos em vez de
        // encurtarem a timeline do vídeo e atrasarem progressivamente o áudio.
        assert!(has_seq(&args, &["-use_wallclock_as_timestamps", "1", "-i", "pipe:0"]));
        assert!(has_seq(&args, &["-fps_mode", "cfr"]));
        assert!(fallback.is_none());
    }

    #[test]
    fn scene_live_spec_streams_composed_scene_to_rtmp_and_srt() {
        let mut live = base_live();
        live.platform = "Twitch".into();
        live.protocol = "rtmp".into();
        live.encoder = "x264".into();
        live.codec = "h264".into();
        live.server_url = String::new();
        live.stream_key = "key-scene".into();
        live.scale = "1280x720".into();
        live.fps = 30;
        let (args, fallback, size, fps) = scene_live_spec(&live, &AudioRoute::default(), AvSync::default()).unwrap();
        assert_eq!(size, (1280, 720));
        assert_eq!(fps, 30);
        assert!(has_seq(&args, &["-f", "rawvideo"]));
        assert!(has_seq(&args, &["-pix_fmt", "bgr0"]));
        assert!(has_seq(&args, &["-video_size", "1280x720"]));
        assert!(has_seq(&args, &["-i", "pipe:0"]));
        // Live: timestamps do vídeo ancorados no relógio real (mesmo relógio
        // do áudio `pulse`), com CFR para repetir frames em falta sem atrasar
        // o áudio em relação ao vídeo.
        assert!(has_seq(&args, &["-use_wallclock_as_timestamps", "1", "-i", "pipe:0"]));
        assert!(has_seq(&args, &["-fps_mode", "cfr"]));
        assert!(has_seq(&args, &["-c:v", "libx264"]));
        assert!(has_seq(&args, &["-f", "flv", "-flvflags", "no_duration_filesize"]));
        assert_eq!(args.last().unwrap(), "rtmp://live.twitch.tv/app/key-scene");
        assert!(!args.iter().any(|a| a == "x11grab" || a == "pipewiresrc"));
        assert!(fallback.is_none());

        live.protocol = "srt".into();
        live.server_url = "srt://srt.example.com:9000?streamid=x".into();
        live.stream_key = String::new();
        let (args, _fb, _size, _fps) = scene_live_spec(&live, &AudioRoute::default(), AvSync::default()).unwrap();
        assert!(has_seq(&args, &["-f", "mpegts"]));
        assert_eq!(args.last().unwrap(), "srt://srt.example.com:9000?streamid=x");

        live.protocol = "whip".into();
        assert!(scene_live_spec(&live, &AudioRoute::default(), AvSync::default()).is_err());
    }

    #[test]
    fn scene_vertical_canvas_renders_live_and_native_record_in_9_16() {
        let mut live = base_live();
        live.platform = "Twitch".into();
        live.server_url = String::new();
        live.stream_key = "vertical-key".into();
        live.protocol = "rtmp".into();
        live.encoder = "x264".into();
        live.codec = "h264".into();
        live.canvas = "1080x1920".into();
        live.scale = "native".into();
        live.fps = 60;
        let (args, _fb, size, fps) = scene_live_spec(&live, &AudioRoute::default(), AvSync::default()).unwrap();
        assert_eq!(size, (1080, 1920));
        assert_eq!(fps, 60);
        assert!(has_seq(&args, &["-video_size", "1080x1920"]));

        let mut rec = base_record();
        rec.scale = "native".into();
        rec.fps = 60;
        let out = PathBuf::from("/tmp/livecore-vertical-test.mp4");
        let (rargs, _rfb, rsize, rfps) =
            scene_record_spec(&rec, &out, &AudioRoute::default(), AvSync::default(), "1080x1920");
        assert_eq!(rsize, (1080, 1920));
        assert_eq!(rfps, 60);
        assert!(has_seq(&rargs, &["-video_size", "1080x1920"]));
    }

    #[test]
    fn audio_plan_mixes_desktop_and_microphone_into_stereo_aac_input() {
        let route = AudioRoute { desktop_device: "@DEFAULT_MONITOR@".into(), mic_device: "default".into() };
        let (inputs, map_filter) = audio_plan(&route);
        let input_text = inputs.join(" ");
        assert!(input_text.contains("@DEFAULT_MONITOR@") || input_text.contains("anullsrc"));
        assert!(input_text.contains("default"));
        assert!(map_filter.iter().any(|a| a.contains("amix=inputs=2")));
        assert!(map_filter.iter().any(|a| a.contains("alimiter=limit=0.95:level=disabled")));
        assert!(has_seq(&map_filter, &["-map", "0:v:0"]));
        assert!(has_seq(&map_filter, &["-map", "[aout]"]));
        assert!(!has_seq(&map_filter, &["-map", "1:a:0"]));
    }

    #[test]
    fn audio_plan_delays_audio_to_compensate_capture_latency() {
        let route = AudioRoute { desktop_device: "@DEFAULT_MONITOR@".into(), mic_device: "default".into() };
        let (_inputs, map) = audio_plan_with_delay(&route, 480);
        let joined = map.join(" ");
        assert!(joined.contains("adelay=480:all=1"), "filtro de atraso ausente: {}", joined);
        let (_inputs, map0) = audio_plan_with_delay(&route, 0);
        assert!(!map0.join(" ").contains("adelay="));
    }

    #[test]
    fn av_sync_combines_auto_latency_with_audio_and_video_offsets() {
        assert_eq!(
            compute_av_sync(500, 0, 0),
            AvSync { audio_delay_ms: 500, video_delay_ms: 0 }
        );
        // Atraso positivo do áudio soma-se à compensação automática.
        assert_eq!(
            compute_av_sync(500, 120, 0),
            AvSync { audio_delay_ms: 620, video_delay_ms: 0 }
        );
        // Atrasar o vídeo reduz o atraso do áudio (equivalente a adiantá-lo).
        assert_eq!(
            compute_av_sync(500, 0, 200),
            AvSync { audio_delay_ms: 300, video_delay_ms: 0 }
        );
        // Quando o áudio deve ficar adiantado, o vídeo é atrasado.
        assert_eq!(
            compute_av_sync(500, 0, 800),
            AvSync { audio_delay_ms: 0, video_delay_ms: 300 }
        );
        assert_eq!(
            compute_av_sync(500, -800, 0),
            AvSync { audio_delay_ms: 0, video_delay_ms: 300 }
        );
        // Valores fora do intervalo são limitados.
        assert_eq!(
            compute_av_sync(1500, 2000, -2000),
            AvSync { audio_delay_ms: 5000, video_delay_ms: 0 }
        );
        assert_eq!(
            compute_av_sync(0, -2000, 2000),
            AvSync { audio_delay_ms: 0, video_delay_ms: 4000 }
        );
    }

    #[test]
    fn scene_specs_apply_video_delay_and_manual_audio_delay() {
        std::env::set_var("DISPLAY", ":0");
        let route = AudioRoute::default();
        let rec = base_record();
        let out = PathBuf::from("/tmp/livecore-sync-test.mp4");
        let (args, _fb, _size, _fps) = scene_record_spec(
            &rec,
            &out,
            &route,
            AvSync { audio_delay_ms: 350, video_delay_ms: 0 },
            "1920x1080",
        );
        let joined = args.join(" ");
        assert!(joined.contains("adelay=350:all=1"), "adelay ausente: {}", joined);
        assert!(has_seq(&args, &["-vf", "format=yuv420p"]));

        let (args, _fb, _size, _fps) = scene_record_spec(
            &rec,
            &out,
            &route,
            AvSync { audio_delay_ms: 0, video_delay_ms: 250 },
            "1920x1080",
        );
        let vf_arg = args
            .windows(2)
            .find(|w| w[0] == "-vf")
            .map(|w| w[1].clone())
            .unwrap();
        assert!(vf_arg.starts_with("format=yuv420p,fps="));
        assert!(vf_arg.ends_with(",setpts=PTS+250/1000/TB"));
        assert!(!args.join(" ").contains("adelay="));

        let mut live = base_live();
        live.platform = "Twitch".into();
        live.server_url = String::new();
        live.stream_key = "sync-key".into();
        live.protocol = "rtmp".into();
        live.encoder = "x264".into();
        live.codec = "h264".into();
        let (args, _fb, _size, _fps) = scene_live_spec(
            &live,
            &route,
            AvSync { audio_delay_ms: 0, video_delay_ms: 250 },
        )
        .unwrap();
        let vf_arg = args
            .windows(2)
            .find(|w| w[0] == "-vf")
            .map(|w| w[1].clone())
            .unwrap();
        assert!(vf_arg.starts_with("format=yuv420p,fps="));
        assert!(vf_arg.ends_with(",setpts=PTS+250/1000/TB"));
        assert!(!has_seq(&args, &["-fps_mode", "cfr"]));
        // Sem atraso de vídeo o caminho live mantém o CFR de saída original.
        let (args, _fb, _size, _fps) =
            scene_live_spec(&live, &route, AvSync::default()).unwrap();
        assert!(has_seq(&args, &["-vf", "format=yuv420p"]));
        assert!(has_seq(&args, &["-fps_mode", "cfr"]));
    }

    #[test]
    fn pulse_source_output_parser_matches_individual_mic_and_desktop_streams() {
        let sample = "Source Output #12\n\tapplication.name = \"LivecoreStudio\"\n\tmedia.name = \"LivecoreDesktop\"\nSource Output #13\n\tapplication.name = \"LivecoreStudio\"\n\tmedia.name = \"LivecoreMic\"\nSource Output #14\n\tapplication.name = \"Other\"\n\tmedia.name = \"LivecoreMic\"\n";
        let rows = parse_pulse_source_outputs(sample);
        assert_eq!(
            rows,
            vec![
                ("LivecoreStudio".into(), "LivecoreDesktop".into(), "12".into()),
                ("LivecoreStudio".into(), "LivecoreMic".into(), "13".into()),
                ("Other".into(), "LivecoreMic".into(), "14".into()),
            ]
        );
        let (mic, desk) = {
            let mut mic = Vec::new();
            let mut desk = Vec::new();
            for (app, media, idx) in rows {
                if app == "LivecoreStudio" && media == "LivecoreMic" {
                    mic.push(idx);
                } else if app == "LivecoreStudio" && media == "LivecoreDesktop" {
                    desk.push(idx);
                }
            }
            (mic, desk)
        };
        assert_eq!(mic, vec!["13".to_string()]);
        assert_eq!(desk, vec!["12".to_string()]);
    }

    #[test]
    fn pulse_volume_conversion_matches_pipewire_cubic_curve() {
        assert_eq!(pulse_percent_for_linear(0), 0);
        assert_eq!(pulse_percent_for_linear(100), 100);
        // 50% linear => 79% nativo no Pulse (0.79^3 ~= 0.49).
        assert_eq!(pulse_percent_for_linear(50), 79);
        assert_eq!(pulse_percent_for_linear(78), 92);
        for g in [10u32, 25, 50, 78, 85, 100] {
            let p = pulse_percent_for_linear(g) as f64 / 100.0;
            let amp = p.powi(3) * 100.0;
            assert!((amp - g as f64).abs() <= 1.5, "g={} amp={}", g, amp);
        }
    }

    #[test]
    fn audio_plan_names_pulse_streams_for_per_channel_fader_control() {
        let route = AudioRoute { desktop_device: "@DEFAULT_MONITOR@".into(), mic_device: "default".into() };
        let (inputs, _map) = audio_plan(&route);
        if pulse_available() {
            assert!(has_seq(&inputs, &["-name", "LivecoreStudio", "-stream_name", "LivecoreDesktop", "-i", "@DEFAULT_MONITOR@"]));
            assert!(has_seq(&inputs, &["-name", "LivecoreStudio", "-stream_name", "LivecoreMic", "-i", "default"]));
        }
    }

    #[test]
    fn resolve_mic_input_handles_default_alsa_and_stale_pulse_ids() {
        assert_eq!(resolve_mic_input("", true), Some(("pulse", "default".into())));
        assert_eq!(resolve_mic_input("default", true), Some(("pulse", "default".into())));
        assert_eq!(resolve_mic_input("@DEFAULT_SOURCE@", true), Some(("pulse", "default".into())));
        assert_eq!(resolve_mic_input("plughw:1,0", true), Some(("alsa", "plughw:1,0".into())));
        assert_eq!(resolve_mic_input("", false), Some(("alsa", "default".into())));
        // Um id Pulse inexistente nunca bloqueia a transmissão: cai no padrão.
        let stale = resolve_mic_input("alsa_input.nao_existe_xyz", true);
        assert_eq!(stale, Some(("pulse", "default".into())));
    }

    #[test]
    fn audio_route_follows_audio_panel_when_mic_is_automatic() {
        let mut audio = AudioSettings::default();
        audio.selected_device_id = "alsa_input.usb-FIFINE".into();
        let mut live = LiveSettings::default();
        live.mic_device_id = String::new();
        let route = AudioRoute::from_settings(&audio, &live);
        assert_eq!(route.mic_device, "alsa_input.usb-FIFINE");
        assert_eq!(route.desktop_device, "@DEFAULT_MONITOR@");
        live.mic_device_id = "default".into();
        let route = AudioRoute::from_settings(&audio, &live);
        assert_eq!(route.mic_device, "default");
    }

    #[test]
    fn portal_record_config_has_target_resolution_and_encoder_fields() {
        let rec = base_record();
        let out = PathBuf::from("/tmp/livecore-portal-test.mp4");
        let cfg = portal_record_cfg(&rec, &out);
        assert_eq!(cfg["mode"], "record");
        assert_eq!(cfg["output"], "/tmp/livecore-portal-test.mp4");
        assert_eq!(cfg["width"], 1280);
        assert_eq!(cfg["height"], 720);
        assert_eq!(cfg["fps"], snap_option(&FPS_VALUES, rec.fps));
        assert_eq!(cfg["encoder"], rec.encoder.as_str());
        assert_eq!(cfg["codec"], rec.codec.as_str());
        assert_eq!(cfg["nvencPreset"], rec.nvenc_preset.as_str());
        assert_eq!(cfg["x264Preset"], rec.x264_preset.as_str());
        assert_eq!(cfg["quality"], snap_option(&CQ_CRF_OPTIONS, rec.quality));
        assert_eq!(cfg["audioBitrateKbps"], snap_option(&AUDIO_BITRATE_OPTIONS, rec.audio_kbps));
    }

    #[test]
    fn portal_live_config_has_url_bitrate_gop_and_target_resolution() {
        let mut live = base_live();
        live.platform = "Twitch".into();
        live.protocol = "rtmp".into();
        live.server_url = String::new();
        live.stream_key = "key-portal".into();
        live.scale = "1280x720".into();
        live.fps = 30;
        live.bitrate_kbps = 4000;
        live.gop_seconds = 2;
        live.tuning = "ll".into();
        live.rate_control = "cbr".into();
        let url = resolve_live_output_url(&live).unwrap();
        let cfg = portal_live_cfg(&live, &url);
        assert_eq!(cfg["mode"], "live");
        assert_eq!(cfg["url"], "rtmp://live.twitch.tv/app/key-portal");
        assert_eq!(cfg["width"], 1280);
        assert_eq!(cfg["height"], 720);
        assert_eq!(cfg["fps"], 30);
        assert_eq!(cfg["gop"], 60);
        assert_eq!(cfg["bitrateKbps"], 4000);
        assert_eq!(cfg["rateControl"], "cbr");
        assert_eq!(cfg["tuning"], "ll");
        assert_eq!(cfg["nvencPreset"], live.nvenc_preset.as_str());
        assert_eq!(cfg["x264Preset"], live.x264_preset.as_str());
        assert_eq!(cfg["audioBitrateKbps"], snap_option(&LIVE_AUDIO_BITRATE_OPTIONS, live.audio_bitrate_kbps));
    }

    #[test]
    fn mem_available_parsing_reads_proc_meminfo() {
        let sample = "MemTotal:       16300000 kB\nMemFree:          200000 kB\nMemAvailable:    1234567 kB\nSwapFree:              0 kB\n";
        assert_eq!(parse_mem_available_mb(sample), Some(1205));
        assert_eq!(parse_mem_available_mb("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn scene_render_hub_is_shared_by_size_fps_and_cleans_up() {
        let (hub_a, sub_a, _pa, _rx_a, _rec_a) =
            subscribe_scene_frames((160, 90), 30).unwrap();
        let (hub_b, sub_b, _pb, _rx_b, _rec_b) =
            subscribe_scene_frames((160, 90), 30).unwrap();
        assert!(Arc::ptr_eq(&hub_a, &hub_b), "mesmo tamanho/FPS partilha o renderizador");
        let (hub_other, sub_other, _po, _rx_o, _rec_o) =
            subscribe_scene_frames((160, 90), 60).unwrap();
        assert!(!Arc::ptr_eq(&hub_a, &hub_other));
        unsubscribe_scene_frames(&hub_other, sub_other);
        {
            let reg = scene_hub_registry().lock().unwrap();
            assert!(reg.contains_key(&(160, 90, 30)));
            assert!(!reg.contains_key(&(160, 90, 60)));
        }
        unsubscribe_scene_frames(&hub_a, sub_a);
        {
            let reg = scene_hub_registry().lock().unwrap();
            assert!(
                reg.contains_key(&(160, 90, 30)),
                "o renderizador deve continuar enquanto o segundo trabalho estiver ativo"
            );
        }
        unsubscribe_scene_frames(&hub_b, sub_b);
        assert!(!scene_hub_registry().lock().unwrap().contains_key(&(160, 90, 30)));
    }

}
