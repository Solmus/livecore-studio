//! Captura de janelas/telas ao vivo (adaptado do auxiliar da V1.2).
//!
//! - `sidecar/capture-helper.py` (Python 3 + GStreamer + XDG Portal ScreenCast)
//!   é embutido no binário e materializado em `$XDG_CONFIG_HOME/livecore-studio/`
//!   (0600). O processo é iniciado sob `nice 10` (configurável) e fala o
//!   protocolo binário `[u32 BE len][JSON][payload JPEG]` em stdin/stdout.
//! - Workers nunca tocam widgets GTK: os frames JPEG são decodificados para
//!   BGRX (formato Cairo `Rgb24`) e publicados no "último frame ganha"; a thread
//!   principal drena eventos/pedidos por timer (`poll`) e cria os
//!   `cairo::ImageSurface` que o canvas desenha dentro do retângulo da camada.
//! - Toda a UI (escolha de fontes, Configuração de Captura, avisos) corre no
//!   laço principal do GTK; `acquire` pode esperar o seletor do sistema por até
//!   180 s sem bloquear a interface.

use super::*;
use std::io::{BufReader, Read};
use std::os::unix::fs::OpenOptionsExt;
use std::process::{Child, ChildStdin, ChildStdout, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64};
use std::sync::{Condvar, Mutex};
use std::thread;

const HELPER_SOURCE: &str = include_str!("../sidecar/capture-helper.py");

// ---------------------------------------------------------------------------
// Preferências de captura (persistidas em captureSettings)
// ---------------------------------------------------------------------------

pub const CAPTURE_PROFILES: [(&str, &str, &str, &str, u32, u32); 3] = [
    ("economic", "Econômico", "Economy", "640x360", 15, 65),
    ("balanced", "Equilibrado", "Balanced", "1280x720", 30, 80),
    ("quality", "Qualidade", "Quality", "1920x1080", 60, 90),
];

pub const CAPTURE_RESOLUTIONS: [(&str, &str, &str); 5] = [
    ("640x360", "640 × 360 (360p — econômica)", "640 × 360 (360p — economy)"),
    ("854x480", "854 × 480 (480p — leve)", "854 × 480 (480p — light)"),
    ("1280x720", "1280 × 720 (720p HD — padrão)", "1280 × 720 (720p HD — default)"),
    ("1920x1080", "1920 × 1080 (1080p Full HD)", "1920 × 1080 (1080p Full HD)"),
    ("2560x1440", "2560 × 1440 (2K QHD — máxima)", "2560 × 1440 (2K QHD — maximum)"),
];

const CAPTURE_ENCODERS: [(&str, &str, &str); 4] = [
    ("auto", "Automático (NVENC → VA-API → x264)", "Automatic (NVENC → VA-API → x264)"),
    ("nvenc", "NVIDIA NVENC (GPU)", "NVIDIA NVENC (GPU)"),
    ("vaapi", "VA-API (AMD/Intel)", "VA-API (AMD/Intel)"),
    ("x264", "CPU libx264 (usa mais CPU)", "CPU libx264 (uses more CPU)"),
];

const CAPTURE_CODECS: [(&str, &str, &str); 2] = [
    ("hevc", "H.265 / HEVC (arquivos menores)", "H.265 / HEVC (smaller files)"),
    ("h264", "H.264 / AVC (compatível com tudo)", "H.264 / AVC (plays everywhere)"),
];

const NVENC_PRESETS: [(&str, &str, &str); 7] = [
    ("p1", "p1 — Mais rápido (menor uso de GPU)", "p1 — Fastest (least GPU)"),
    ("p2", "p2 — Rápido", "p2 — Fast"),
    ("p3", "p3 — Rápido / Equilibrado", "p3 — Fast / Balanced"),
    ("p4", "p4 — Equilibrado", "p4 — Balanced"),
    ("p5", "p5 — Qualidade (padrão)", "p5 — Quality (default)"),
    ("p6", "p6 — Qualidade alta", "p6 — High quality"),
    ("p7", "p7 — Máxima qualidade", "p7 — Maximum quality"),
];

const X264_PRESETS: [(&str, &str, &str); 7] = [
    ("ultrafast", "ultrafast — Mais rápido", "ultrafast — Fastest"),
    ("superfast", "superfast — Muito rápido", "superfast — Very fast"),
    ("veryfast", "veryfast — Recomendado", "veryfast — Recommended"),
    ("faster", "faster", "faster"),
    ("fast", "fast", "fast"),
    ("medium", "medium", "medium"),
    ("slow", "slow — Melhor compressão", "slow — Best compression"),
];

const RECORD_SCALES: [(&str, &str, &str); 5] = [
    ("native", "Nativa da cena (sem redimensionar)", "Scene native (no resizing)"),
    ("1920x1080", "1920 × 1080 (Full HD)", "1920 × 1080 (Full HD)"),
    ("1280x720", "1280 × 720 (HD — mais leve)", "1280 × 720 (HD — lighter)"),
    ("854x480", "854 × 480 (SD — muito leve)", "854 × 480 (SD — very light)"),
    ("640x360", "640 × 360 (baixa resolução)", "640 × 360 (low resolution)"),
];

#[derive(Clone, Debug, PartialEq)]
pub struct CaptureSettings {
    /// Último perfil rápido escolhido ("economic"/"balanced"/"quality"/"custom").
    pub profile: String,
    /// Resolução máxima entregue pelo auxiliar (mantém a proporção da fonte).
    pub resolution: String,
    /// Taxa de quadros efetiva do preview/captura (10–60).
    pub fps: u32,
    /// Qualidade JPEG do preview (40–95).
    pub quality: u32,
    /// Suspender o pipeline do portal quando o Livecore perde o foco (mantém sessão/token).
    pub suspend_unfocused: bool,
    /// Codificador do motor de gravação/transmissão (auto/nvenc/vaapi/x264).
    pub encoder: String,
    /// Codec do motor de gravação/transmissão (h264/hevc).
    pub codec: String,
    pub nvenc_preset: String,
    pub x264_preset: String,
    /// CQ (NVENC) / CRF (x264): 0 = máxima qualidade, 51 = menor arquivo.
    pub quality_cq: u32,
    pub gop_seconds: u32,
    pub audio_kbps: u32,
    /// Pipeline GPU zero-copy opt-in (requer NVENC + elementos GL do GStreamer).
    pub zero_copy_gpu: bool,
    /// Resolução de saída da gravação/transmissão.
    pub record_scale: String,
}

impl Default for CaptureSettings {
    fn default() -> Self {
        Self {
            profile: "balanced".into(),
            resolution: "1280x720".into(),
            fps: 30,
            quality: 80,
            suspend_unfocused: false,
            encoder: "auto".into(),
            codec: "hevc".into(),
            nvenc_preset: "p5".into(),
            x264_preset: "veryfast".into(),
            quality_cq: 20,
            gop_seconds: 2,
            audio_kbps: 160,
            zero_copy_gpu: false,
            record_scale: "native".into(),
        }
    }
}

impl CaptureSettings {
    fn pick(raw: &str, options: &[&str], default: &str) -> String {
        let t = raw.trim();
        if options.iter().any(|o| *o == t) {
            t.to_string()
        } else {
            default.to_string()
        }
    }

    pub fn normalize(&mut self) {
        let profile_ids: Vec<&str> = CAPTURE_PROFILES
            .iter()
            .map(|p| p.0)
            .chain(std::iter::once("custom"))
            .collect();
        let v = Self::pick(&self.profile, &profile_ids, "balanced");
        self.profile = v;
        let res: Vec<&str> = CAPTURE_RESOLUTIONS.iter().map(|r| r.0).collect();
        let v = Self::pick(&self.resolution, &res, "1280x720");
        self.resolution = v;
        self.fps = snap_option(&FPS_VALUES, self.fps);
        self.quality = snap_option(&JPEG_QUALITY_OPTIONS, self.quality);
        let enc: Vec<&str> = CAPTURE_ENCODERS.iter().map(|e| e.0).collect();
        let v = Self::pick(&self.encoder, &enc, "auto");
        self.encoder = v;
        let cod: Vec<&str> = CAPTURE_CODECS.iter().map(|c| c.0).collect();
        let v = Self::pick(&self.codec, &cod, "hevc");
        self.codec = v;
        let nv: Vec<&str> = NVENC_PRESETS.iter().map(|p| p.0).collect();
        let v = Self::pick(&self.nvenc_preset, &nv, "p5");
        self.nvenc_preset = v;
        let x2: Vec<&str> = X264_PRESETS.iter().map(|p| p.0).collect();
        let v = Self::pick(&self.x264_preset, &x2, "veryfast");
        self.x264_preset = v;
        self.quality_cq = snap_option(&CQ_CRF_OPTIONS, self.quality_cq);
        self.gop_seconds = snap_option(&GOP_SECONDS_OPTIONS, self.gop_seconds);
        self.audio_kbps = snap_option(&AUDIO_BITRATE_OPTIONS, self.audio_kbps);
        let sc: Vec<&str> = RECORD_SCALES.iter().map(|s| s.0).collect();
        let v = Self::pick(&self.record_scale, &sc, "native");
        self.record_scale = v;
    }

    pub fn resolution_wh(&self) -> (u32, u32) {
        let mut parts = self.resolution.split('x');
        let w = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(1280);
        let h = parts.next().and_then(|s| s.parse::<u32>().ok()).unwrap_or(720);
        (w.max(160), h.max(120))
    }

    /// Perfil no formato esperado pelo auxiliar (`{width,height,fps,quality}`).
    pub fn portal_profile(&self) -> serde_json::Value {
        let (w, h) = self.resolution_wh();
        serde_json::json!({
            "width": w,
            "height": h,
            "fps": snap_option(&FPS_VALUES, self.fps),
            "quality": snap_option(&JPEG_QUALITY_OPTIONS, self.quality),
        })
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

    fn json_bool(v: &serde_json::Value, key: &str) -> Option<bool> {
        v.get(key).and_then(|x| x.as_bool())
    }

    pub fn from_root(root: &serde_json::Value) -> Self {
        let mut c = Self::default();
        let Some(cs) = root.get("captureSettings").filter(|v| v.is_object()) else {
            // Compatibilidade com a chave `previewResolution` da V1.2.
            if let Some(pr) = root.get("previewResolution").and_then(|v| v.as_str()) {
                let pr = pr.trim();
                if CAPTURE_RESOLUTIONS.iter().any(|r| r.0 == pr) {
                    c.resolution = pr.to_string();
                    c.profile = "custom".into();
                }
            }
            return c;
        };
        if let Some(x) = cs.get("profile").and_then(|v| v.as_str()) {
            c.profile = x.to_string();
        }
        if let Some(x) = cs.get("resolution").and_then(|v| v.as_str()) {
            c.resolution = x.to_string();
        } else if let Some(pr) = root.get("previewResolution").and_then(|v| v.as_str()) {
            c.resolution = pr.to_string();
        }
        if let Some(n) = Self::json_u32(cs, "fps") {
            c.fps = n;
        }
        if let Some(n) = Self::json_u32(cs, "quality") {
            c.quality = n;
        }
        if let Some(b) = Self::json_bool(cs, "suspendUnfocused") {
            c.suspend_unfocused = b;
        }
        if let Some(x) = cs.get("encoder").and_then(|v| v.as_str()) {
            c.encoder = x.to_string();
        }
        if let Some(x) = cs.get("codec").and_then(|v| v.as_str()) {
            c.codec = x.to_string();
        }
        if let Some(x) = cs.get("nvencPreset").and_then(|v| v.as_str()) {
            c.nvenc_preset = x.to_string();
        }
        if let Some(x) = cs.get("x264Preset").and_then(|v| v.as_str()) {
            c.x264_preset = x.to_string();
        }
        if let Some(n) = Self::json_u32(cs, "qualityCq") {
            c.quality_cq = n;
        }
        if let Some(n) = Self::json_u32(cs, "gopSeconds") {
            c.gop_seconds = n;
        }
        if let Some(n) = Self::json_u32(cs, "audioKbps") {
            c.audio_kbps = n;
        }
        if let Some(b) = Self::json_bool(cs, "zeroCopyGpu") {
            c.zero_copy_gpu = b;
        }
        if let Some(x) = cs.get("recordScale").and_then(|v| v.as_str()) {
            c.record_scale = x.to_string();
        }
        c.normalize();
        c
    }

    pub fn write_json(&self, root: &mut serde_json::Value) {
        let Some(obj) = root.as_object_mut() else { return };
        let mut cs = match obj.get("captureSettings") {
            Some(serde_json::Value::Object(m)) => m.clone(),
            _ => serde_json::Map::new(),
        };
        cs.insert("profile".into(), serde_json::json!(self.profile));
        cs.insert("resolution".into(), serde_json::json!(self.resolution));
        cs.insert("fps".into(), serde_json::json!(self.fps));
        cs.insert("quality".into(), serde_json::json!(self.quality));
        cs.insert("suspendUnfocused".into(), serde_json::json!(self.suspend_unfocused));
        cs.insert("encoder".into(), serde_json::json!(self.encoder));
        cs.insert("codec".into(), serde_json::json!(self.codec));
        cs.insert("nvencPreset".into(), serde_json::json!(self.nvenc_preset));
        cs.insert("x264Preset".into(), serde_json::json!(self.x264_preset));
        cs.insert("qualityCq".into(), serde_json::json!(self.quality_cq));
        cs.insert("gopSeconds".into(), serde_json::json!(self.gop_seconds));
        cs.insert("audioKbps".into(), serde_json::json!(self.audio_kbps));
        cs.insert("zeroCopyGpu".into(), serde_json::json!(self.zero_copy_gpu));
        cs.insert("recordScale".into(), serde_json::json!(self.record_scale));
        obj.insert("captureSettings".into(), serde_json::Value::Object(cs));
    }
}

// ---------------------------------------------------------------------------
// Protocolo com o auxiliar / decodificação JPEG -> BGRX
// ---------------------------------------------------------------------------

pub struct DecodedFrame {
    pub width: u32,
    pub height: u32,
    /// Pixels no layout Cairo `Format::Rgb24` (BGRX em little-endian), stride = width * 4.
    pub pixels: Vec<u8>,
    /// Instante (epoch ms) em que o quadro saiu da fonte, para medir a
    /// latência de captura e compensar o sincronismo áudio/vídeo na live.
    pub captured_at_ms: u64,
}

struct RawFrame {
    payload: Vec<u8>,
    captured_at_ms: u64,
}

fn now_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

struct HelperProc {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    gen: u64,
}

enum Pending {
    Acquire {
        target_object: Option<u64>,
        client_id: String,
        target_name: String,
        /// Reconexão automática da câmera guardada na cena: não mostrar
        /// diálogos de erro, não alterar posição/tamanho/nome da camada.
        auto_reconnect: bool,
    },
    Sources {
        target: Option<u64>,
    },
    Info,
    /// Respostas sem consumidor na UI (já esquecemos o stream ao pedir).
    Release,
    SetProfile,
    Tune,
    /// Comando do motor (gravação/transmissão): a resposta é encaminhada
    /// para `engine_events` em vez da UI de captura.
    Engine {
        job_id: String,
        cmd: String,
    },
}

pub enum HubEvent {
    AcquireDone {
        target_object: Option<u64>,
        client_id: String,
        target_name: String,
        auto_reconnect: bool,
        resp: serde_json::Value,
    },
    SourcesDone {
        target: Option<u64>,
        resp: serde_json::Value,
    },
    InfoDone {
        resp: serde_json::Value,
    },
    HelperEvent {
        value: serde_json::Value,
    },
    HelperError {
        message: String,
    },
}

struct HubInner {
    helper: Mutex<Option<HelperProc>>,
    helper_start: Mutex<()>,
    helper_gen: AtomicU64,
    next_req: AtomicU64,
    next_client: AtomicU64,
    pending: Mutex<HashMap<u64, Pending>>,
    events: Mutex<Vec<HubEvent>>,
    engine_events: Mutex<Vec<serde_json::Value>>,
    raw: Mutex<HashMap<String, RawFrame>>,
    raw_cv: Condvar,
    decoded: Mutex<HashMap<String, DecodedFrame>>,
    /// Streams de pré-visualização do diálogo de fontes: os frames destes
    /// streams não podem ser descartados por `retain_streams`.
    preview_streams: Mutex<HashSet<String>>,
    frame_serial: AtomicU64,
    helper_stderr: Mutex<String>,
    shutting_down: AtomicBool,
    /// (encoder, zero_copy_gpu) aplicados ao ambiente do auxiliar no próximo spawn.
    env_options: Mutex<(String, bool)>,
}

#[derive(Clone)]
pub struct CaptureHub {
    inner: Arc<HubInner>,
}

impl CaptureHub {
    pub fn new() -> Self {
        let inner = Arc::new(HubInner {
            helper: Mutex::new(None),
            helper_start: Mutex::new(()),
            helper_gen: AtomicU64::new(0),
            next_req: AtomicU64::new(1),
            next_client: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            events: Mutex::new(Vec::new()),
            engine_events: Mutex::new(Vec::new()),
            raw: Mutex::new(HashMap::new()),
            raw_cv: Condvar::new(),
            decoded: Mutex::new(HashMap::new()),
            preview_streams: Mutex::new(HashSet::new()),
            frame_serial: AtomicU64::new(0),
            helper_stderr: Mutex::new(String::new()),
            shutting_down: AtomicBool::new(false),
            env_options: Mutex::new(("auto".into(), false)),
        });
        let dec = inner.clone();
        let _ = thread::Builder::new()
            .name("lc-capture-decode".into())
            .spawn(move || decoder_loop(dec));
        Self { inner }
    }

    pub fn configure_environment(&self, cfg: &CaptureSettings) {
        if let Ok(mut e) = self.inner.env_options.lock() {
            *e = (cfg.encoder.clone(), cfg.zero_copy_gpu);
        }
    }

    pub fn new_client_id(&self) -> String {
        let n = self.inner.next_client.fetch_add(1, Ordering::Relaxed);
        format!("lc-capture-{}", n)
    }

    pub fn frame_serial(&self) -> u64 {
        self.inner.frame_serial.load(Ordering::SeqCst)
    }

    pub fn take_decoded(&self, stream: &str) -> Option<DecodedFrame> {
        self.inner.decoded.lock().ok()?.remove(stream)
    }

    pub fn forget_stream(&self, stream: &str) {
        if stream.is_empty() {
            return;
        }
        if let Ok(mut d) = self.inner.decoded.lock() {
            d.remove(stream);
        }
        if let Ok(mut r) = self.inner.raw.lock() {
            r.remove(stream);
        }
    }

    /// Descarta frames decodificados/pendentes de streams que já não pertencem
    /// a nenhuma camada (ex.: frame em voo que terminou de decodificar após a
    /// libertação da captura).
    pub fn retain_streams(&self, active: &HashSet<String>) {
        let preview = self.inner.preview_streams.lock().ok();
        let keep = |k: &String| active.contains(k) || preview.as_ref().map_or(false, |p| p.contains(k));
        if let Ok(mut d) = self.inner.decoded.lock() {
            d.retain(|k, _| keep(k));
        }
        if let Ok(mut r) = self.inner.raw.lock() {
            r.retain(|k, _| keep(k));
        }
    }

    /// Registra os streams cujo preview aparece no diálogo de fontes; eles
    /// ficam protegidos do `retain_streams` enquanto o diálogo estiver aberto.
    pub fn set_preview_streams(&self, streams: &[String]) {
        if let Ok(mut p) = self.inner.preview_streams.lock() {
            p.clear();
            p.extend(streams.iter().cloned());
        }
    }

    /// Termina os previews iniciados por `sources` (preview=true) no auxiliar.
    pub fn stop_preview(&self) {
        let _ = self.send_if_running(Pending::Release, "preview_stop", serde_json::json!({}));
        if let Ok(mut p) = self.inner.preview_streams.lock() {
            p.clear();
        }
    }

    pub fn poll_events(&self) -> Vec<HubEvent> {
        match self.inner.events.lock() {
            Ok(mut q) => std::mem::take(&mut *q),
            Err(_) => Vec::new(),
        }
    }

    /// Drena eventos/respostas do motor (gravação/transmissão) produzidos
    /// pelo auxiliar (Portal ScreenCast + GStreamer).
    pub fn take_engine_events(&self) -> Vec<serde_json::Value> {
        match self.inner.engine_events.lock() {
            Ok(mut q) => std::mem::take(&mut *q),
            Err(_) => Vec::new(),
        }
    }

    /// Envia um trabalho de gravação/transmissão pelo auxiliar (Portal/PipeWire).
    pub fn engine_start(&self, job_id: &str, cfg: serde_json::Value) -> Result<(), String> {
        let payload = serde_json::json!({"jobId": job_id, "cfg": cfg});
        self.send_request(
            Pending::Engine {
                job_id: job_id.to_string(),
                cmd: "engine_start".into(),
            },
            "engine_start",
            payload,
        )
    }

    pub fn engine_stop(&self, job_id: &str) -> Result<(), String> {
        let payload = serde_json::json!({"jobId": job_id});
        self.send_if_running(
            Pending::Engine {
                job_id: job_id.to_string(),
                cmd: "engine_stop".into(),
            },
            "engine_stop",
            payload,
        )
    }

    pub fn engine_pause(&self, job_id: &str, paused: bool) -> Result<(), String> {
        let payload = serde_json::json!({"jobId": job_id, "paused": paused});
        self.send_if_running(
            Pending::Engine {
                job_id: job_id.to_string(),
                cmd: "engine_pause".into(),
            },
            "engine_pause",
            payload,
        )
    }

    pub fn helper_stderr(&self) -> String {
        self.inner.helper_stderr.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn shutting_down(&self) -> bool {
        self.inner.shutting_down.load(Ordering::SeqCst)
    }

    fn ensure_helper(&self) -> Result<(), String> {
        let _start = self
            .inner
            .helper_start
            .lock()
            .map_err(|_| "estado do auxiliar indisponível".to_string())?;
        {
            let mut h = self
                .inner
                .helper
                .lock()
                .map_err(|_| "estado do auxiliar indisponível".to_string())?;
            if let Some(p) = h.as_mut() {
                match p.child.try_wait() {
                    Ok(None) => return Ok(()),
                    _ => {
                        if let Some(mut old) = h.take() {
                            let _ = old.child.kill();
                            let _ = old.child.wait();
                        }
                    }
                }
            }
        }
        spawn_helper(&self.inner)
    }

    fn send_request(&self, pending: Pending, cmd: &str, payload: serde_json::Value) -> Result<(), String> {
        self.ensure_helper()?;
        write_request(&self.inner, pending, cmd, payload, true)
    }

    fn send_if_running(&self, pending: Pending, cmd: &str, payload: serde_json::Value) -> Result<(), String> {
        let running = self
            .inner
            .helper
            .lock()
            .map(|mut h| {
                h.as_mut()
                    .map(|p| matches!(p.child.try_wait(), Ok(None)))
                    .unwrap_or(false)
            })
            .unwrap_or(false);
        if !running {
            return Ok(());
        }
        write_request(&self.inner, pending, cmd, payload, false)
    }

    pub fn request_sources(&self, target: Option<u64>) -> Result<(), String> {
        self.send_request(
            Pending::Sources { target },
            "sources",
            serde_json::json!({"preview": true, "restoreKeys": []}),
        )
    }

    pub fn request_info(&self) -> Result<(), String> {
        self.send_request(Pending::Info, "info", serde_json::json!({}))
    }

    pub fn acquire(
        &self,
        target_object: Option<u64>,
        client_id: String,
        card_target: &serde_json::Value,
        profile: serde_json::Value,
        target_name: String,
    ) -> Result<(), String> {
        self.acquire_with_mode(target_object, client_id, card_target, profile, target_name, false)
    }

    pub fn acquire_with_mode(
        &self,
        target_object: Option<u64>,
        client_id: String,
        card_target: &serde_json::Value,
        profile: serde_json::Value,
        target_name: String,
        auto_reconnect: bool,
    ) -> Result<(), String> {
        let payload = serde_json::json!({
            "clientId": client_id,
            "target": card_target,
            "profile": profile,
        });
        self.send_request(
            Pending::Acquire {
                target_object,
                client_id,
                target_name,
                auto_reconnect,
            },
            "acquire",
            payload,
        )
    }

    pub fn release(&self, client_id: &str, stream_id: &str) -> Result<(), String> {
        self.forget_stream(stream_id);
        let payload = serde_json::json!({"clientId": client_id, "streamId": stream_id});
        self.send_if_running(Pending::Release, "release", payload)
    }

    pub fn set_profile(
        &self,
        client_id: &str,
        stream_id: &str,
        profile: serde_json::Value,
    ) -> Result<(), String> {
        let payload = serde_json::json!({"clientId": client_id, "streamId": stream_id, "profile": profile});
        self.send_if_running(Pending::SetProfile, "set_profile", payload)
    }

    pub fn tune(&self, stream_id: &str, fps: u32, suspend: bool) -> Result<(), String> {
        let payload = serde_json::json!({
            "streamId": stream_id,
            "fps": fps.clamp(1, 60),
            "suspend": suspend,
        });
        self.send_if_running(Pending::Tune, "tune", payload)
    }

    pub fn shutdown(&self) {
        self.inner.shutting_down.store(true, Ordering::SeqCst);
        let proc = self.inner.helper.lock().ok().and_then(|mut h| h.take());
        if let Some(p) = proc {
            if let Ok(stdin) = p.stdin.lock() {
                let _ = (&*stdin).write_all(b"{\"id\":0,\"cmd\":\"shutdown\"}\n");
                let _ = (&*stdin).flush();
            }
            drop(p.stdin);
            let mut child = p.child;
            // Libertação ordenada: o auxiliar para pipelines de câmera
            // (v4l2src -> /dev/video10) e fecha o dispositivo antes de sair.
            // Aguarda até ~900 ms; só mata se o auxiliar não terminar sozinho.
            let deadline = Instant::now() + Duration::from_millis(900);
            loop {
                match child.try_wait() {
                    Ok(Some(_)) => break,
                    _ => {}
                }
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                thread::sleep(Duration::from_millis(15));
            }
        }
    }
}

fn write_request(
    inner: &Arc<HubInner>,
    pending: Pending,
    cmd: &str,
    payload: serde_json::Value,
    report_error: bool,
) -> Result<(), String> {
    let id = inner.next_req.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut map) = inner.pending.lock() {
        map.insert(id, pending);
    }
    let mut obj = match payload {
        serde_json::Value::Object(_) => payload,
        _ => serde_json::json!({}),
    };
    if let Some(m) = obj.as_object_mut() {
        m.insert("id".into(), serde_json::json!(id));
        m.insert("cmd".into(), serde_json::json!(cmd));
    }
    let line = format!("{}\n", obj);
    let write_res = {
        let guard = inner
            .helper
            .lock()
            .map_err(|_| "estado do auxiliar indisponível".to_string())?;
        match guard.as_ref() {
            Some(p) => match p.stdin.lock() {
                Ok(mut stdin) => stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush()),
                Err(_) => Err(std::io::Error::new(std::io::ErrorKind::Other, "stdin ocupado")),
            },
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotConnected,
                "auxiliar não está em execução",
            )),
        }
    };
    if let Err(e) = write_res {
        if let Ok(mut map) = inner.pending.lock() {
            map.remove(&id);
        }
        if report_error {
            return Err(format!("Falha ao enviar comando ao auxiliar de captura: {}", e));
        }
    }
    Ok(())
}

fn push_event(inner: &Arc<HubInner>, ev: HubEvent) {
    if let Ok(mut q) = inner.events.lock() {
        if q.len() < 4096 {
            q.push(ev);
        }
    }
}

fn push_engine_event(inner: &Arc<HubInner>, value: serde_json::Value) {
    if let Ok(mut q) = inner.engine_events.lock() {
        if q.len() < 4096 {
            q.push(value);
        }
    }
}

fn response_event(pending: Option<Pending>, resp: serde_json::Value) -> Option<HubEvent> {
    match pending {
        Some(Pending::Acquire {
            target_object,
            client_id,
            target_name,
            auto_reconnect,
        }) => Some(HubEvent::AcquireDone {
            target_object,
            client_id,
            target_name,
            auto_reconnect,
            resp,
        }),
        Some(Pending::Sources { target }) => Some(HubEvent::SourcesDone { target, resp }),
        Some(Pending::Info) => Some(HubEvent::InfoDone { resp }),
        Some(Pending::Release)
        | Some(Pending::SetProfile)
        | Some(Pending::Tune)
        | Some(Pending::Engine { .. })
        | None => None,
    }
}

fn handle_response(inner: &Arc<HubInner>, hdr: serde_json::Value) {
    let id = hdr.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
    let pending = inner.pending.lock().ok().and_then(|mut m| m.remove(&id));
    if let Some(Pending::Engine { job_id, cmd }) = pending {
        let mut msg = hdr;
        if let Some(o) = msg.as_object_mut() {
            o.insert("jobId".into(), serde_json::json!(job_id));
            o.insert("engineCmd".into(), serde_json::json!(cmd));
        }
        push_engine_event(inner, msg);
        return;
    }
    if let Some(ev) = response_event(pending, hdr) {
        push_event(inner, ev);
    }
}

fn fail_pending(inner: &Arc<HubInner>, msg: &str) {
    let items: Vec<Pending> = inner
        .pending
        .lock()
        .map(|mut m| m.drain().map(|(_, p)| p).collect())
        .unwrap_or_default();
    for pending in items {
        let resp = serde_json::json!({"type": "response", "ok": false, "error": msg});
        match pending {
            Pending::Engine { job_id, cmd } => {
                let mut msgv = resp;
                if let Some(o) = msgv.as_object_mut() {
                    o.insert("jobId".into(), serde_json::json!(job_id));
                    o.insert("engineCmd".into(), serde_json::json!(cmd));
                }
                push_engine_event(inner, msgv);
            }
            other => {
                if let Some(ev) = response_event(Some(other), resp) {
                    push_event(inner, ev);
                }
            }
        }
    }
}

fn helper_stderr_loop(inner: Arc<HubInner>, mut stderr: std::process::ChildStderr) {
    let mut buf = [0u8; 2048];
    let debug = std::env::var("LIVECORE_CAPTURE_DEBUG").ok().as_deref() == Some("1");
    loop {
        match stderr.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                let txt = String::from_utf8_lossy(&buf[..n]).to_string();
                if let Ok(mut s) = inner.helper_stderr.lock() {
                    s.push_str(&txt);
                    if s.len() > 8000 {
                        let cut = s.len() - 8000;
                        let _ = s.drain(..cut);
                    }
                }
                if debug {
                    for line in txt.lines() {
                        if !line.trim().is_empty() {
                            eprintln!("[capture-helper] {}", line.trim());
                        }
                    }
                }
            }
        }
    }
}

fn helper_stdout_loop(inner: Arc<HubInner>, proc_gen: u64, stdout: ChildStdout) {
    let mut rd = BufReader::new(stdout);
    let mut len_buf = [0u8; 4];
    let mut malformed = false;
    loop {
        if rd.read_exact(&mut len_buf).is_err() {
            break;
        }
        let hdr_len = u32::from_be_bytes(len_buf) as usize;
        if hdr_len == 0 || hdr_len > 4 * 1024 * 1024 {
            malformed = true;
            break;
        }
        let mut hdr_bytes = vec![0u8; hdr_len];
        if rd.read_exact(&mut hdr_bytes).is_err() {
            break;
        }
        let hdr: serde_json::Value = match serde_json::from_slice(&hdr_bytes) {
            Ok(v) => v,
            Err(_) => {
                malformed = true;
                break;
            }
        };
        let typ = hdr.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload_len = if typ == "frame" || typ == "gpu_frame" {
            hdr.get("size").and_then(|v| v.as_u64()).unwrap_or(0) as usize
        } else {
            0
        };
        if payload_len > 64 * 1024 * 1024 {
            malformed = true;
            break;
        }
        let payload = if payload_len > 0 {
            let mut p = vec![0u8; payload_len];
            if rd.read_exact(&mut p).is_err() {
                break;
            }
            p
        } else {
            Vec::new()
        };
        match typ {
            "response" => handle_response(&inner, hdr),
            "event" => {
                let name = hdr.get("event").and_then(|v| v.as_str()).unwrap_or("");
                if name.starts_with("engine-") || name == "portal-restore-token" {
                    push_engine_event(&inner, hdr);
                } else {
                    push_event(&inner, HubEvent::HelperEvent { value: hdr });
                }
            }
            "frame" => {
                let stream = hdr.get("stream").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if stream.is_empty() || payload.is_empty() {
                    continue;
                }
                let captured_at_ms = hdr
                    .get("ts")
                    .and_then(|v| v.as_u64())
                    .unwrap_or_else(now_epoch_ms);
                if let Ok(mut map) = inner.raw.lock() {
                    map.insert(stream, RawFrame { payload, captured_at_ms });
                    inner.raw_cv.notify_one();
                }
            }
            _ => {}
        }
    }

    let current_exited = {
        let mut guard = match inner.helper.lock() {
            Ok(g) => g,
            Err(_) => return,
        };
        let is_current = guard.as_ref().map(|p| p.gen == proc_gen).unwrap_or(false);
        if is_current {
            if let Some(mut p) = guard.take() {
                let _ = p.child.kill();
                let _ = p.child.wait();
            }
            true
        } else {
            false
        }
    };
    if !current_exited || inner.shutting_down.load(Ordering::SeqCst) {
        return;
    }
    let tail = inner
        .helper_stderr
        .lock()
        .map(|s| s.trim().lines().rev().take(3).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join(" | "))
        .unwrap_or_default();
    let msg = if malformed {
        "Protocolo inválido do auxiliar de captura.".to_string()
    } else if tail.is_empty() {
        "O auxiliar de captura encerrou inesperadamente.".to_string()
    } else {
        format!("O auxiliar de captura encerrou inesperadamente: {}", tail)
    };
    fail_pending(&inner, &msg);
    push_engine_event(
        &inner,
        serde_json::json!({"type": "event", "event": "engine-helper-dead", "error": msg}),
    );
    push_event(&inner, HubEvent::HelperError { message: msg });
}

fn decoder_loop(inner: Arc<HubInner>) {
    loop {
        let raw = {
            let mut map = match inner.raw.lock() {
                Ok(g) => g,
                Err(_) => break,
            };
            while map.is_empty() {
                if inner.shutting_down.load(Ordering::SeqCst) {
                    return;
                }
                map = match inner.raw_cv.wait(map) {
                    Ok(g) => g,
                    Err(_) => return,
                };
            }
            let key = match map.keys().next().cloned() {
                Some(k) => k,
                None => continue,
            };
            match map.remove(&key) {
                Some(r) => (key, r),
                None => continue,
            }
        };
        let (stream, raw) = raw;
        if inner.shutting_down.load(Ordering::SeqCst) {
            break;
        }
        match decode_jpeg_to_bgrx(&raw.payload) {
            Ok((w, h, pixels)) => {
                inner.frame_serial.fetch_add(1, Ordering::SeqCst);
                if let Ok(mut dec) = inner.decoded.lock() {
                    // Mantém no máximo um frame pendente por stream; o mais recente ganha.
                    dec.insert(
                        stream,
                        DecodedFrame {
                            width: w,
                            height: h,
                            pixels,
                            captured_at_ms: raw.captured_at_ms,
                        },
                    );
                }
            }
            Err(_) => {
                // Frame JPEG inválido: ignora e mantém o último frame válido.
            }
        }
    }
}

pub fn decode_jpeg_to_bgrx(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let bytes = glib::Bytes::from_owned(data.to_vec());
    let stream = gio::MemoryInputStream::from_bytes(&bytes);
    let pix = gtk::gdk_pixbuf::Pixbuf::from_stream(&stream, None::<&gio::Cancellable>)
        .map_err(|e| e.to_string())?;
    if pix.bits_per_sample() != 8 {
        return Err(format!("bits por amostra não suportados: {}", pix.bits_per_sample()));
    }
    let (wi, hi) = (pix.width(), pix.height());
    if wi <= 0 || hi <= 0 {
        return Err("imagem vazia".into());
    }
    let (w, h) = (wi as usize, hi as usize);
    let n = pix.n_channels() as usize;
    if !matches!(n, 1 | 3 | 4) {
        return Err(format!("canais não suportados: {}", n));
    }
    let stride = pix.rowstride() as usize;
    let pb = pix.pixel_bytes().ok_or_else(|| "pixbuf sem pixels".to_string())?;
    let src: &[u8] = pb.as_ref();
    if stride < w * n || src.len() < h * stride {
        return Err("buffer de pixels inconsistente".into());
    }
    let mut out = vec![0u8; w * h * 4];
    for y in 0..h {
        let row = &src[y * stride..y * stride + w * n];
        let dst = &mut out[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let (r, g, b) = if n == 1 {
                let v = row[x];
                (v, v, v)
            } else {
                let p = &row[x * n..x * n + 3];
                (p[0], p[1], p[2])
            };
            dst[x * 4] = b;
            dst[x * 4 + 1] = g;
            dst[x * 4 + 2] = r;
            dst[x * 4 + 3] = 255;
        }
    }
    Ok((w as u32, h as u32, out))
}

fn materialize_script() -> Result<PathBuf, String> {
    if let Ok(p) = std::env::var("LIVECORE_CAPTURE_HELPER") {
        let p = p.trim();
        if !p.is_empty() && std::path::Path::new(p).is_file() {
            return Ok(PathBuf::from(p));
        }
    }
    let dir = settings_path()
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| glib::home_dir().join(".config").join("livecore-studio"));
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&dir)
        .map_err(|e| format!("criar pasta de configuração: {}", e))?;
    let _ = fs::set_permissions(&dir, fs::Permissions::from_mode(0o700));
    let path = dir.join("capture-helper.py");
    let need = match fs::read_to_string(&path) {
        Ok(cur) => cur != HELPER_SOURCE,
        Err(_) => true,
    };
    if need {
        let mut f = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("gravar auxiliar de captura: {}", e))?;
        f.write_all(HELPER_SOURCE.as_bytes())
            .map_err(|e| format!("gravar auxiliar de captura: {}", e))?;
        let _ = f.sync_all();
        drop(f);
    }
    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
    Ok(path)
}

fn spawn_helper(inner: &Arc<HubInner>) -> Result<(), String> {
    let script = materialize_script()?;
    let python = std::env::var("LIVECORE_PYTHON")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| "python3".to_string());
    let nice = std::env::var("LIVECORE_HELPER_NICE")
        .ok()
        .and_then(|v| v.trim().parse::<i32>().ok())
        .unwrap_or(10)
        .clamp(-20, 19);
    let (encoder, zero_copy) = inner
        .env_options
        .lock()
        .map(|e| e.clone())
        .unwrap_or_else(|_| ("auto".to_string(), false));

    let configure = |cmd: &mut Command| {
        cmd.arg("-u")
            .arg(&script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("PYTHONUNBUFFERED", "1");
        if encoder.eq_ignore_ascii_case("auto") || encoder.is_empty() {
            cmd.env_remove("LIVECORE_HW_ENCODER");
        } else {
            cmd.env("LIVECORE_HW_ENCODER", &encoder);
        }
        if zero_copy {
            cmd.env("LIVECORE_GPU", "1");
        } else {
            cmd.env_remove("LIVECORE_GPU");
        }
    };

    let spawn_err = |e: std::io::Error| {
        format!(
            "Falha ao iniciar o auxiliar de captura ({}): {}. Verifique se python3 e GStreamer estão instalados.",
            python, e
        )
    };

    let mut child = if nice != 0 {
        let mut cmd = Command::new("nice");
        cmd.arg("-n").arg(nice.to_string()).arg(&python);
        configure(&mut cmd);
        match cmd.spawn() {
            Ok(c) => c,
            Err(_) => {
                let mut cmd = Command::new(&python);
                configure(&mut cmd);
                cmd.spawn().map_err(spawn_err)?
            }
        }
    } else {
        let mut cmd = Command::new(&python);
        configure(&mut cmd);
        cmd.spawn().map_err(spawn_err)?
    };

    let stdin = child.stdin.take().ok_or_else(|| "auxiliar de captura sem stdin".to_string())?;
    let stdout = child.stdout.take().ok_or_else(|| "auxiliar de captura sem stdout".to_string())?;
    let stderr = child.stderr.take().ok_or_else(|| "auxiliar de captura sem stderr".to_string())?;
    let gen = inner.helper_gen.fetch_add(1, Ordering::SeqCst) + 1;
    if let Ok(mut s) = inner.helper_stderr.lock() {
        s.clear();
    }
    if let Ok(mut h) = inner.helper.lock() {
        *h = Some(HelperProc {
            child,
            stdin: Arc::new(Mutex::new(stdin)),
            gen,
        });
    } else {
        let _ = child.kill();
        return Err("estado do auxiliar indisponível".to_string());
    }
    let inner_out = inner.clone();
    if let Err(e) = thread::Builder::new()
        .name("lc-capture-stdout".into())
        .spawn(move || helper_stdout_loop(inner_out, gen, stdout))
    {
        if let Ok(mut h) = inner.helper.lock() {
            if let Some(mut p) = h.take() {
                let _ = p.child.kill();
                let _ = p.child.wait();
            }
        }
        return Err(format!("Falha ao iniciar leitor do auxiliar: {}", e));
    }
    let inner_err = inner.clone();
    let _ = thread::Builder::new()
        .name("lc-capture-stderr".into())
        .spawn(move || helper_stderr_loop(inner_err, stderr));
    Ok(())
}

// ---------------------------------------------------------------------------
// Estado no lado da UI (thread principal GTK)
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
pub struct CaptureBinding {
    pub client_id: String,
    pub stream_id: String,
    /// Texto guardado em `SceneObject.source`; usado para validar undo/redo.
    pub source_label: String,
}

#[derive(Clone)]
pub struct CaptureSurface {
    pub width: u32,
    pub height: u32,
    /// Pixels BGRX (`Rgb24`) partilhados entre a pré-visualização e o
    /// renderizador da live/gravação (thread dedicada).
    pub pixels: Arc<Vec<u8>>,
    /// Instante (epoch ms) em que o quadro saiu da fonte.
    pub captured_at_ms: u64,
}

pub fn draw_surface(
    cr: &cairo::Context,
    x: f64,
    y: f64,
    bw: f64,
    bh: f64,
    surf: &CaptureSurface,
    alpha: f64,
) {
    let fw = surf.width as f64;
    let fh = surf.height as f64;
    if fw <= 0.0 || fh <= 0.0 || bw <= 0.0 || bh <= 0.0 {
        return;
    }
    let stride = (surf.width as i32) * 4;
    if surf.pixels.len() < (surf.width as usize) * (surf.height as usize) * 4 {
        return;
    }
    // Wrapper Cairo temporário sobre os pixels imutáveis partilhados; não
    // transfere posse nem liberta o buffer no drop.
    let surface = unsafe {
        cairo::ImageSurface::create_for_data_unsafe(
            surf.pixels.as_ptr() as *mut u8,
            cairo::Format::Rgb24,
            surf.width as i32,
            surf.height as i32,
            stride,
        )
    };
    let Ok(surface) = surface else { return; };
    let _ = cr.save();
    cr.rectangle(x, y, bw, bh);
    cr.clip();
    let scale = (bw / fw).max(bh / fh);
    let dw = fw * scale;
    let dh = fh * scale;
    let ox = x + (bw - dw) / 2.0;
    let oy = y + (bh - dh) / 2.0;
    cr.translate(ox, oy);
    cr.scale(scale, scale);
    let _ = cr.set_source_surface(&surface, 0.0, 0.0);
    let _ = cr.paint_with_alpha(alpha);
    let _ = cr.restore();

    // Moldura discreta para separar a captura do fundo da cena.
    let _ = cr.save();
    cr.rectangle(x + 0.5, y + 0.5, (bw - 1.0).max(0.0), (bh - 1.0).max(0.0));
    cr.set_source_rgba(0.88, 0.90, 0.94, 0.40 * alpha);
    cr.set_line_width(1.0);
    let _ = cr.stroke();
    let _ = cr.restore();
}

fn sync_capture_frames(ui: &Ui) -> bool {
    let serial = ui.capture.frame_serial();
    if serial == ui.capture_last_serial.get() {
        return false;
    }
    ui.capture_last_serial.set(serial);
    let bindings: Vec<(u64, String)> = ui
        .capture_bindings
        .borrow()
        .iter()
        .map(|(id, b)| (*id, b.stream_id.clone()))
        .collect();
    let updated = if bindings.is_empty() {
        ui.capture_surfaces.borrow_mut().clear();
        false
    } else {
        let mut updated = false;
        let mut active_ids = HashSet::new();
        let mut surfaces = ui.capture_surfaces.borrow_mut();
        for (id, stream_id) in bindings {
            active_ids.insert(id);
            if let Some(frame) = ui.capture.take_decoded(&stream_id) {
                if frame.width == 0 || frame.height == 0 {
                    continue;
                }
                surfaces.insert(
                    id,
                    CaptureSurface {
                        width: frame.width,
                        height: frame.height,
                        pixels: Arc::new(frame.pixels),
                        captured_at_ms: frame.captured_at_ms,
                    },
                );
                updated = true;
            }
        }
        surfaces.retain(|id, _| active_ids.contains(id));
        updated
    };
    let active_streams: HashSet<String> = ui
        .capture_bindings
        .borrow()
        .values()
        .map(|b| b.stream_id.clone())
        .collect();
    ui.capture.retain_streams(&active_streams);
    updated
}

/// Drena eventos do auxiliar e frames decodificados; chamado por timer no laço GTK.
pub fn poll(ui: &Ui) {
    let events = ui.capture.poll_events();
    for ev in events {
        handle_hub_event(ui, ev);
    }
    if sync_capture_frames(ui) {
        ui.area.queue_draw();
    }
}

fn capture_title(ui: &Ui) -> &'static str {
    tr_text(ui, "Captura de Janela", "Window Capture")
}

fn handle_hub_event(ui: &Ui, ev: HubEvent) {
    match ev {
        HubEvent::AcquireDone {
            target_object,
            client_id,
            target_name,
            auto_reconnect,
            resp,
        } => {
            if let Some(id) = target_object {
                ui.capture_pending.borrow_mut().remove(&id);
            }
            on_acquire_done(ui, target_object, client_id, target_name, auto_reconnect, resp);
        }
        HubEvent::SourcesDone { target, resp } => {
            ui.capture_sources_busy.set(false);
            show_sources_chooser(ui, target, resp);
        }
        HubEvent::InfoDone { resp } => {
            *ui.capture_info.borrow_mut() = Some(resp);
        }
        HubEvent::HelperEvent { value } => {
            let name = value.get("event").and_then(|v| v.as_str()).unwrap_or("");
            if name == "capture-source-lost" {
                let stream = value.get("stream").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if stream.is_empty() {
                    return;
                }
                let lost_id = ui
                    .capture_bindings
                    .borrow()
                    .iter()
                    .find(|(_, b)| b.stream_id == stream)
                    .map(|(id, _)| *id);
                if let Some(id) = lost_id {
                    let kind = ui.object_any_scene(id).map(|o| o.kind).unwrap_or(Kind::Window);
                    if kind == Kind::Camera {
                        if let Some(b) = ui.capture_bindings.borrow_mut().remove(&id) {
                            ui.capture_surfaces.borrow_mut().remove(&id);
                            ui.capture.forget_stream(&b.stream_id);
                            let (cname, dev) = ui.object_any_scene(id).map(|o| {
                                (o.capture_name.clone().unwrap_or_default(),
                                 o.capture_device.clone().unwrap_or_default())
                            }).unwrap_or_default();
                            let wait = camera_waiting_source(ui, &cname, &dev);
                            let was_active = ui.update_object_any_scene(id, |o| {
                                o.source = Some(wait);
                            }) == Some(true);
                            ui.camera_retry_after.borrow_mut().insert(
                                id,
                                Instant::now() + Duration::from_millis(1600),
                            );
                            if was_active {
                                ui.refresh();
                            }
                        }
                        // A camada permanece na cena; o watcher de câmera
                        // volta a ligar automaticamente quando o dispositivo
                        // reaparecer.
                        return;
                    }
                    if let Some(b) = ui.capture_bindings.borrow_mut().remove(&id) {
                        ui.capture_surfaces.borrow_mut().remove(&id);
                        ui.capture.forget_stream(&b.stream_id);
                        let was_active = ui.update_object_any_scene(id, |o| {
                            o.source = Some("Fonte de captura encerrada".into());
                        }) == Some(true);
                        if was_active {
                            ui.refresh();
                        }
                        let title = capture_title(ui);
                        let msg = tr_text(
                            ui,
                            "A janela ou tela capturada foi fechada; a camada voltou ao marcador. Use “Importar / Alterar Fonte” para escolher outra.",
                            "The captured window or screen was closed; the layer returned to its placeholder. Use “Import / Change Source” to pick another one.",
                        );
                        info_dialog(ui, title, msg);
                    }
                }
            }
        }
        HubEvent::HelperError { message } => {
            *ui.capture_info.borrow_mut() = Some(serde_json::json!({"ok": false, "error": message}));
            let ids: Vec<u64> = ui.capture_bindings.borrow().keys().cloned().collect();
            if ids.is_empty() {
                return;
            }
            for id in ids {
                let cam_fields = ui.object_any_scene(id).and_then(|o| {
                    if o.kind == Kind::Camera {
                        Some((o.capture_name.clone().unwrap_or_default(),
                              o.capture_device.clone().unwrap_or_default()))
                    } else { None }
                });
                if let Some(b) = ui.capture_bindings.borrow_mut().remove(&id) {
                    ui.capture_surfaces.borrow_mut().remove(&id);
                    ui.capture.forget_stream(&b.stream_id);
                    let src = match cam_fields {
                        Some((cname, dev)) => camera_waiting_source(ui, &cname, &dev),
                        None => "Captura indisponível".to_string(),
                    };
                    ui.update_object_any_scene(id, |o| {
                        o.source = Some(src);
                    });
                }
            }
            let msg = ui.capture.helper_stderr();
            let detail = if msg.trim().is_empty() {
                message
            } else {
                let tail: Vec<&str> = msg.trim().lines().rev().take(3).collect();
                format!("{}\n\n{}", message, tail.into_iter().rev().collect::<Vec<_>>().join("\n"))
            };
            ui.refresh();
            info_dialog(ui, capture_title(ui), &detail);
        }
    }
}

fn response_error(resp: &serde_json::Value) -> String {
    resp.get("error")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or("Não foi possível concluir a captura.")
        .to_string()
}

fn response_canceled(resp: &serde_json::Value) -> bool {
    if resp.get("canceled").and_then(|v| v.as_bool()).unwrap_or(false)
        || resp.get("cancelled").and_then(|v| v.as_bool()).unwrap_or(false)
    {
        return true;
    }
    let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
    err.contains("cancel")
}

fn on_acquire_done(
    ui: &Ui,
    target_object: Option<u64>,
    client_id: String,
    target_name: String,
    auto_reconnect: bool,
    resp: serde_json::Value,
) {
    let ok = resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if !ok {
        if auto_reconnect {
            // Falha silenciosa na reconexão automática: mantém o placeholder
            // "Aguardando câmera" e o watcher volta a tentar mais tarde.
            if let Some(id) = target_object {
                let fields = ui.object_any_scene(id).and_then(|o| {
                    if o.kind == Kind::Camera {
                        Some((o.capture_name.clone().unwrap_or_default(),
                              o.capture_device.clone().unwrap_or_default()))
                    } else { None }
                });
                if let Some((cname, dev)) = fields {
                    let wait = camera_waiting_source(ui, &cname, &dev);
                    let was_active = ui.update_object_any_scene(id, |o| {
                        o.source = Some(wait);
                    }) == Some(true);
                    if was_active {
                        ui.refresh();
                    }
                }
                ui.camera_retry_after.borrow_mut().insert(
                    id,
                    Instant::now() + Duration::from_millis(1600),
                );
            }
            return;
        }
        if !response_canceled(&resp) {
            let msg = response_error(&resp);
            info_dialog(ui, capture_title(ui), &msg);
        }
        return;
    }
    let stream_id = resp.get("streamId").and_then(|v| v.as_str()).unwrap_or("").to_string();
    if stream_id.is_empty() {
        let _ = ui.capture.release(&client_id, "");
        let msg = tr_text(
            ui,
            "O auxiliar de captura não retornou um stream de vídeo.",
            "The capture helper did not return a video stream.",
        );
        info_dialog(ui, capture_title(ui), msg);
        return;
    }
    let w = resp.get("width").and_then(|v| v.as_u64()).unwrap_or(0).max(1) as u32;
    let h = resp.get("height").and_then(|v| v.as_u64()).unwrap_or(0).max(1) as u32;
    let sw = resp.get("sourceWidth").and_then(|v| v.as_u64()).unwrap_or(w as u64).max(1) as u32;
    let sh = resp.get("sourceHeight").and_then(|v| v.as_u64()).unwrap_or(h as u64).max(1) as u32;
    let fps = resp.get("fps").and_then(|v| v.as_u64()).unwrap_or(0);
    let resp_camera = resp
        .get("captureType")
        .and_then(|v| v.as_str())
        .map(|s| matches!(s.to_ascii_lowercase().as_str(), "camera" | "v4l2" | "webcam"))
        .unwrap_or(false);
    let existing_kind = target_object.and_then(|id| ui.object_any_scene(id).map(|o| o.kind));
    let source_kind = if resp_camera || existing_kind == Some(Kind::Camera) {
        Kind::Camera
    } else {
        Kind::Window
    };
    let name = if target_name.trim().is_empty() {
        if source_kind == Kind::Camera {
            tr_text(ui, "Câmera capturada", "Captured camera").to_string()
        } else {
            tr_text(ui, "Janela capturada", "Captured window").to_string()
        }
    } else {
        target_name.trim().to_string()
    };
    let label_prefix = if source_kind == Kind::Camera {
        "Câmera ao vivo"
    } else {
        "Captura ao vivo"
    };
    let source_label = if fps > 0 {
        format!("{} · {}×{} · {} fps", label_prefix, w, h, fps)
    } else {
        format!("{} · {}×{}", label_prefix, w, h)
    };

    // Objeto removido enquanto o seletor estava aberto: liberta o stream.
    if let Some(id) = target_object {
        if ui.object_any_scene(id).is_none() {
            let _ = ui.capture.release(&client_id, &stream_id);
            ui.capture.forget_stream(&stream_id);
            return;
        }
    }

    let rect = fit_source_rect_for_aspect(sw, sh, ui.stage_aspect());
    let obj_id = if let Some(id) = target_object {
        release_binding_for(ui, id);
        let belongs_active = ui.state.borrow().objects.iter().any(|o| o.id == id);
        if auto_reconnect {
            // Reconexão de uma camada guardada: preserva nome, posição,
            // tamanho, seleção e histórico de undo (mesmo que a cena tenha
            // ficado inativa entretanto).
            ui.update_object_any_scene(id, |o| {
                o.kind = Kind::Camera;
                o.source = Some(source_label.clone());
            });
            if belongs_active {
                ui.refresh();
            }
            id
        } else if belongs_active {
            ui.push_undo();
            {
                let mut st = ui.state.borrow_mut();
                if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                    o.kind = source_kind;
                    o.name = name.clone();
                    o.source = Some(source_label.clone());
                    o.x = rect.0;
                    o.y = rect.1;
                    o.w = rect.2;
                    o.h = rect.3;
                }
            }
            ui.rebuild_layers();
            ui.select_only(id);
            id
        } else {
            // Alvo numa cena inativa: atualiza a composição guardada sem
            // mexer na cena ativa nem na seleção atual.
            ui.update_object_any_scene(id, |o| {
                o.kind = source_kind;
                o.name = name.clone();
                o.source = Some(source_label.clone());
                o.x = rect.0;
                o.y = rect.1;
                o.w = rect.2;
                o.h = rect.3;
            });
            id
        }
    } else {
        ui.add_object(source_kind, &name, Some(source_label.clone()), rect)
    };

    if source_kind == Kind::Camera {
        let dev = resp.get("device").and_then(|v| v.as_str()).map(|s| s.to_string())
            .filter(|s| !s.trim().is_empty());
        let cname = resp.get("name").and_then(|v| v.as_str()).map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| if target_name.trim().is_empty() { None } else { Some(target_name.trim().to_string()) });
        ui.update_object_any_scene(obj_id, move |o| {
            if let Some(d) = dev {
                o.capture_device = Some(d);
            }
            if let Some(n) = cname {
                o.capture_name = Some(n);
            }
            if o.capture_device.is_some() && o.capture_name.is_none() {
                o.capture_name = Some(o.name.clone());
            }
        });
    }
    ui.camera_retry_after.borrow_mut().remove(&obj_id);

    ui.capture_bindings.borrow_mut().insert(
        obj_id,
        CaptureBinding {
            client_id,
            stream_id: stream_id.clone(),
            source_label,
        },
    );
    ui.capture_surfaces.borrow_mut().remove(&obj_id);
    apply_binding_demand(ui, &stream_id);
    ui.refresh();
}

fn binding_demand(ui: &Ui) -> (u32, bool) {
    let cfg = ui.settings.borrow().capture.clone();
    // Com gravação ou live em curso a captura não pode ser suspensa ao perder
    // o foco: o motor de cena compõe o vídeo a partir destes quadros (janela
    // do jogo + câmera). A suspensão só se aplica quando o Livecore está
    // ocioso e fora de foco.
    let engine_active = ui.media.live.get() || ui.media.record.get() != RecordState::Idle;
    let suspend = cfg.suspend_unfocused && !ui.capture_window_active.get() && !engine_active;
    (cfg.fps, suspend)
}

fn apply_binding_demand(ui: &Ui, stream_id: &str) {
    let (fps, suspend) = binding_demand(ui);
    let _ = ui.capture.tune(stream_id, fps, suspend);
}

fn release_binding_for(ui: &Ui, id: u64) {
    let binding = ui.capture_bindings.borrow_mut().remove(&id);
    ui.capture_surfaces.borrow_mut().remove(&id);
    if let Some(b) = binding {
        ui.capture.forget_stream(&b.stream_id);
        let _ = ui.capture.release(&b.client_id, &b.stream_id);
    }
}

/// Chamado por `delete_object_raw`: liberta o stream e os buffers da camada.
pub fn release_object_binding(ui: &Ui, id: u64) {
    release_binding_for(ui, id);
}

/// Chamado por `restore_snapshot`: liberta streams cujo objeto deixou de
/// corresponder à captura (undo/redo, exclusão em lote, etc.). Considera
/// todas as cenas: as capturas das cenas inativas continuam vivas para que
/// trocar de aba não interrompa nem perca a fonte de uma cena.
pub fn prune_capture_bindings(ui: &Ui) {
    let stale: Vec<u64> = {
        let bindings = ui.capture_bindings.borrow();
        let mut stale = Vec::new();
        for (id, b) in bindings.iter() {
            let keep = match ui.object_any_scene(*id) {
                Some(o) => {
                    matches!(o.kind, Kind::Window | Kind::Camera)
                        && o.source.as_deref() == Some(b.source_label.as_str())
                }
                None => false,
            };
            if !keep {
                stale.push(*id);
            }
        }
        stale
    };
    for id in stale {
        release_binding_for(ui, id);
    }
}

/// Aplica as preferências de captura aos streams ativos (perfil/taxa/suspensão).
pub fn apply_capture_settings(ui: &Ui, cfg: &CaptureSettings) {
    ui.capture.configure_environment(cfg);
    let bindings: Vec<CaptureBinding> = ui.capture_bindings.borrow().values().cloned().collect();
    let profile = cfg.portal_profile();
    for b in bindings {
        let _ = ui.capture.set_profile(&b.client_id, &b.stream_id, profile.clone());
    }
    apply_capture_demand(ui);
}

/// Reaplica taxa/suspensão conforme foco da janela e preferência do usuário.
pub fn apply_capture_demand(ui: &Ui) {
    let (fps, suspend) = binding_demand(ui);
    let bindings: Vec<CaptureBinding> = ui.capture_bindings.borrow().values().cloned().collect();
    for b in bindings {
        let _ = ui.capture.tune(&b.stream_id, fps, suspend);
    }
}

// ---------------------------------------------------------------------------
// Escolha de fontes e aquisição
// ---------------------------------------------------------------------------

fn source_card_label(ui: &Ui, card: &serde_json::Value) -> String {
    let pt = ui.settings.borrow().language_pt;
    if let Some(id) = card.get("id").and_then(|v| v.as_str()) {
        match id {
            "helper:portal:unified" => {
                return if pt {
                    "Tela ou janela (seletor do sistema)".to_string()
                } else {
                    "Screen or window (system picker)".to_string()
                };
            }
            "helper:portal:monitor" => {
                return if pt {
                    "Monitor / tela inteira (seletor do sistema)".to_string()
                } else {
                    "Monitor / full screen (system picker)".to_string()
                };
            }
            "helper:portal:window" => {
                return if pt {
                    "Janela / Aplicativo (seletor do sistema)".to_string()
                } else {
                    "Window / Application (system picker)".to_string()
                };
            }
            _ => {}
        }
    }
    let name = card.get("name").and_then(|v| v.as_str()).unwrap_or("").trim();
    let title = card.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
    if !title.is_empty() && !name.contains(title) {
        if name.is_empty() {
            title.to_string()
        } else {
            format!("{} — {}", name, title)
        }
    } else if !name.is_empty() {
        name.to_string()
    } else if !title.is_empty() {
        title.to_string()
    } else {
        tr_text(ui, "Janela", "Window").to_string()
    }
}

// Converte a lista `monitors` devolvida pelo auxiliar (modo sem portal) em
// cartões selecionáveis de "Tela inteira / Monitor N". O alvo usa
// captureType "crop" + monitorId para o auxiliar abrir o MonitorStream certo.
fn non_portal_monitor_choices(resp: &serde_json::Value, pt: bool) -> Vec<(String, serde_json::Value)> {
    let mut out = Vec::new();
    let Some(mons) = resp.get("monitors").and_then(|v| v.as_array()) else { return out; };
    for mon in mons {
        let connector = mon.get("connector").and_then(|v| v.as_str()).unwrap_or("").trim();
        if connector.is_empty() { continue; }
        let x = mon.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
        let y = mon.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
        let w = mon.get("width").and_then(|v| v.as_u64()).unwrap_or(1920).max(1);
        let h = mon.get("height").and_then(|v| v.as_u64()).unwrap_or(1080).max(1);
        let index = mon.get("index").and_then(|v| v.as_u64()).unwrap_or(1);
        let primary = mon.get("primary").and_then(|v| v.as_bool()).unwrap_or(false);
        let label = match (pt, primary) {
            (true, true) => format!("Tela inteira — Monitor {} {} ({}×{}, principal)", index, connector, w, h),
            (true, false) => format!("Tela inteira — Monitor {} {} ({}×{})", index, connector, w, h),
            (false, true) => format!("Full screen — Monitor {} {} ({}×{}, primary)", index, connector, w, h),
            (false, false) => format!("Full screen — Monitor {} {} ({}×{})", index, connector, w, h),
        };
        let card = serde_json::json!({
            "id": format!("monitor:{}", connector),
            "name": label,
            "title": "",
            "appName": "",
            "pid": null,
            "kind": "screen",
            "captureType": "crop",
            "monitorId": connector,
            "monitorX": x,
            "monitorY": y,
            "monitorW": w,
            "monitorH": h,
            "x": x,
            "y": y,
            "width": w,
            "height": h,
            "resolution": format!("{}x{}", w, h),
            "previewStreamId": format!("monitor:{}", connector),
        });
        out.push((label, card));
    }
    out
}

#[derive(Clone)]
struct SourceChoice {
    label: String,
    action: Rc<dyn Fn()>,
    preview: Option<PreviewSpec>,
}

/// Stream de pré-visualização de um cartão do seletor e, para janelas
/// capturadas por recorte do monitor, a fração (x, y, w, h) do quadro que
/// corresponde à janela.
#[derive(Clone, Debug, PartialEq)]
struct PreviewSpec {
    stream: String,
    crop: Option<[f64; 4]>,
}

fn card_f64(v: &serde_json::Value, key: &str) -> f64 {
    v.get(key).and_then(|x| x.as_f64()).unwrap_or(0.0)
}

/// Extrai o stream de preview do cartão devolvido pelo auxiliar. Monitores
/// usam o quadro inteiro de `monitor:<conector>`; janelas em modo `crop`
/// usam o mesmo stream do monitor recortado pela geometria da janela.
fn preview_spec_for_card(card: &serde_json::Value) -> Option<PreviewSpec> {
    let stream = card
        .get("previewStreamId")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_string();
    if stream.is_empty() {
        return None;
    }
    let is_screen = card.get("kind").and_then(|v| v.as_str()) == Some("screen")
        || card
            .get("id")
            .and_then(|v| v.as_str())
            .map_or(false, |id| id.starts_with("monitor:"));
    let mut crop = None;
    if !is_screen && stream.starts_with("monitor:") {
        let rect = card.get("rect").filter(|v| v.is_object());
        let (rx, ry, rw, rh) = if let Some(r) = rect {
            (card_f64(r, "x"), card_f64(r, "y"), card_f64(r, "w"), card_f64(r, "h"))
        } else {
            (
                card_f64(card, "x"),
                card_f64(card, "y"),
                card_f64(card, "width"),
                card_f64(card, "height"),
            )
        };
        let mx = card_f64(card, "monitorX");
        let my = card_f64(card, "monitorY");
        let mw = card_f64(card, "monitorW");
        let mh = card_f64(card, "monitorH");
        if mw > 0.0 && mh > 0.0 && rw > 0.0 && rh > 0.0 {
            let fx = ((rx - mx) / mw).clamp(0.0, 1.0);
            let fy = ((ry - my) / mh).clamp(0.0, 1.0);
            let fw = (rw / mw).clamp(0.0, 1.0 - fx);
            let fh = (rh / mh).clamp(0.0, 1.0 - fy);
            if fw > 0.001 && fh > 0.001 {
                crop = Some([fx, fy, fw, fh]);
            }
        }
    }
    Some(PreviewSpec { stream, crop })
}

fn draw_preview_frame(
    cr: &cairo::Context,
    bw: f64,
    bh: f64,
    src: &cairo::ImageSurface,
    sw: f64,
    sh: f64,
    crop: Option<[f64; 4]>,
) {
    if bw <= 1.0 || bh <= 1.0 || sw <= 1.0 || sh <= 1.0 {
        return;
    }
    let (cx, cy, cw, ch) = match crop {
        Some([x, y, w, h]) => (
            (x * sw).clamp(0.0, (sw - 1.0).max(0.0)),
            (y * sh).clamp(0.0, (sh - 1.0).max(0.0)),
            ((w * sw).max(1.0)).min(sw - (x * sw).max(0.0)),
            ((h * sh).max(1.0)).min(sh - (y * sh).max(0.0)),
        ),
        None => (0.0, 0.0, sw, sh),
    };
    if cw <= 0.0 || ch <= 0.0 {
        return;
    }
    let scale = (bw / cw).min(bh / ch);
    let dw = cw * scale;
    let dh = ch * scale;
    let ox = (bw - dw) / 2.0;
    let oy = (bh - dh) / 2.0;
    let _ = cr.save();
    cr.rectangle(ox, oy, dw, dh);
    cr.clip();
    cr.translate(ox, oy);
    cr.scale(scale, scale);
    let _ = cr.set_source_surface(src, -cx, -cy);
    let _ = cr.paint();
    let _ = cr.restore();
}

/// Diálogo de fontes com miniaturas ao vivo (espelho do monitor/janela).
/// O nome e a miniatura fazem parte do mesmo botão: clicar em qualquer um
/// escolhe a fonte. Streams que já estão sendo capturados por uma camada
/// reutilizam a superfície dessa camada (sem decodificação duplicada).
fn source_choice_dialog(ui: &Ui, title: &str, subtitle: &str, choices: Vec<SourceChoice>) {
    let pt = ui.settings.borrow().language_pt;
    let cols = if choices.len() <= 1 { 1 } else { 2 };
    let win = gtk::Window::builder()
        .title(title)
        .modal(true)
        .default_width(if cols == 1 { 420 } else { 680 })
        .default_height(620)
        .build();
    let root = boxed(V, 8, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(14);
    root.set_margin_bottom(14);
    root.set_margin_start(14);
    root.set_margin_end(14);
    root.append(&label(title, "title"));
    let sub = label(subtitle, "dim");
    sub.set_wrap(true);
    root.append(&sub);

    let frames: Rc<RefCell<HashMap<String, Rc<cairo::ImageSurface>>>> =
        Rc::new(RefCell::new(HashMap::new()));
    let mut streams: Vec<String> = Vec::new();
    for c in &choices {
        if let Some(p) = &c.preview {
            if !streams.iter().any(|s| s == &p.stream) {
                streams.push(p.stream.clone());
            }
        }
    }
    ui.capture.set_preview_streams(&streams);

    let grid = gtk::Grid::builder()
        .column_spacing(10)
        .row_spacing(10)
        .column_homogeneous(true)
        .row_homogeneous(true)
        .build();
    grid.set_hexpand(true);
    let mut widgets: Vec<(gtk::DrawingArea, gtk::Label, Option<PreviewSpec>)> = Vec::new();

    for (idx, choice) in choices.into_iter().enumerate() {
        let b = gtk::Button::new();
        b.add_css_class("source-card");
        b.set_halign(gtk::Align::Fill);
        b.set_hexpand(true);
        b.set_tooltip_text(Some(&choice.label));
        let content = boxed(V, 6, "source-card-content");
        content.set_halign(gtk::Align::Fill);
        content.set_hexpand(true);
        let title_lbl = label(&choice.label, "source-card-title");
        title_lbl.set_wrap(true);
        title_lbl.set_wrap_mode(gtk::pango::WrapMode::WordChar);
        title_lbl.set_lines(2);
        title_lbl.set_ellipsize(gtk::pango::EllipsizeMode::End);
        title_lbl.set_can_target(false);
        content.append(&title_lbl);

        let overlay = gtk::Overlay::new();
        overlay.add_css_class("source-thumb");
        overlay.set_size_request(280, 158);
        overlay.set_hexpand(true);
        overlay.set_valign(gtk::Align::Start);
        overlay.set_can_target(false);
        let area = gtk::DrawingArea::builder()
            .content_width(280)
            .content_height(158)
            .hexpand(true)
            .vexpand(true)
            .build();
        area.set_can_target(false);
        let wait_text = if choice.preview.is_some() {
            if pt { "Aguardando pré-visualização…" } else { "Waiting for preview…" }
        } else if pt {
            "Seletor do sistema"
        } else {
            "System picker"
        };
        let placeholder = gtk::Label::new(Some(wait_text));
        placeholder.add_css_class("dim");
        placeholder.set_halign(gtk::Align::Center);
        placeholder.set_valign(gtk::Align::Center);
        placeholder.set_justify(gtk::Justification::Center);
        placeholder.set_can_target(false);
        overlay.set_child(Some(&area));
        overlay.add_overlay(&placeholder);
        content.append(&overlay);
        b.set_child(Some(&content));

        let frames_draw = frames.clone();
        let ui_draw = ui.clone();
        let spec_draw = choice.preview.clone();
        let placeholder_draw = placeholder.clone();
        area.set_draw_func(move |_, cr, w, h| {
            let _ = cr.save();
            cr.set_source_rgb(0.045, 0.055, 0.075);
            let _ = cr.paint();
            let _ = cr.restore();
            let mut drew = false;
            if let Some(spec) = &spec_draw {
                let active_id = ui_draw
                    .capture_bindings
                    .borrow()
                    .iter()
                    .find(|(_, b)| b.stream_id == spec.stream)
                    .map(|(id, _)| *id);
                if let Some(id) = active_id {
                    let surfaces = ui_draw.capture_surfaces.borrow();
                    if let Some(surf) = surfaces.get(&id) {
                        let stride = (surf.width as i32) * 4;
                        if surf.pixels.len() >= (surf.width as usize) * (surf.height as usize) * 4 {
                            let temp = unsafe {
                                cairo::ImageSurface::create_for_data_unsafe(
                                    surf.pixels.as_ptr() as *mut u8,
                                    cairo::Format::Rgb24,
                                    surf.width as i32,
                                    surf.height as i32,
                                    stride,
                                )
                            };
                            if let Ok(temp) = temp {
                                draw_preview_frame(
                                    cr,
                                    w as f64,
                                    h as f64,
                                    &temp,
                                    surf.width as f64,
                                    surf.height as f64,
                                    spec.crop,
                                );
                                drew = true;
                            }
                        }
                    }
                } else {
                    let cached = frames_draw.borrow().get(&spec.stream).cloned();
                    if let Some(surf) = cached {
                        draw_preview_frame(
                            cr,
                            w as f64,
                            h as f64,
                            &surf,
                            surf.width() as f64,
                            surf.height() as f64,
                            spec.crop,
                        );
                        drew = true;
                    }
                }
            }
            placeholder_draw.set_visible(!drew);
        });

        let w = win.clone();
        b.connect_clicked(move |_| {
            (choice.action)();
            w.close();
        });
        grid.attach(&b, (idx as i32) % cols, (idx as i32) / cols, 1, 1);
        widgets.push((area, placeholder, choice.preview.clone()));
    }

    let scroll = gtk::ScrolledWindow::builder()
        .child(&grid)
        .vexpand(true)
        .min_content_height(260)
        .hscrollbar_policy(gtk::PolicyType::Never)
        .build();
    root.append(&scroll);
    let cancel = button(if pt { "Cancelar" } else { "Cancel" }, "");
    let w = win.clone();
    cancel.connect_clicked(move |_| w.close());
    root.append(&cancel);

    let alive = Rc::new(Cell::new(true));
    let alive_timer = alive.clone();
    let alive_close = alive.clone();
    let ui_close = ui.clone();
    win.connect_close_request(move |_| {
        alive_close.set(false);
        ui_close.capture.set_preview_streams(&[]);
        ui_close.capture.stop_preview();
        glib::Propagation::Proceed
    });

    let frames_timer = frames.clone();
    let ui_timer = ui.clone();
    let streams_timer = streams.clone();
    let mut last_serial = 0u64;
    glib::timeout_add_local(Duration::from_millis(66), move || {
        if !alive_timer.get() {
            return glib::ControlFlow::Break;
        }
        let serial = ui_timer.capture.frame_serial();
        if serial == last_serial {
            return glib::ControlFlow::Continue;
        }
        last_serial = serial;
        for stream in &streams_timer {
            let active = ui_timer
                .capture_bindings
                .borrow()
                .values()
                .any(|b| b.stream_id == *stream);
            if active {
                continue;
            }
            if let Some(frame) = ui_timer.capture.take_decoded(stream) {
                if frame.width == 0 || frame.height == 0 {
                    continue;
                }
                let stride = (frame.width * 4) as i32;
                if let Ok(surf) = cairo::ImageSurface::create_for_data(
                    frame.pixels,
                    cairo::Format::Rgb24,
                    frame.width as i32,
                    frame.height as i32,
                    stride,
                ) {
                    frames_timer.borrow_mut().insert(stream.clone(), Rc::new(surf));
                }
            }
        }
        for (area, placeholder, spec) in &widgets {
            let has_frame = spec.as_ref().map_or(false, |p| {
                let active_id = ui_timer
                    .capture_bindings
                    .borrow()
                    .iter()
                    .find(|(_, b)| b.stream_id == p.stream)
                    .map(|(id, _)| *id);
                if let Some(id) = active_id {
                    if ui_timer.capture_surfaces.borrow().contains_key(&id) {
                        return true;
                    }
                }
                frames_timer.borrow().contains_key(&p.stream)
            });
            placeholder.set_visible(!has_frame);
            if has_frame {
                area.queue_draw();
            }
        }
        glib::ControlFlow::Continue
    });

    win.set_child(Some(&root));
    keep_window(ui, win.clone());
    esc_closes(&win);
    win.present();
}

/// No modo xdg-desktop-portal não há lista local de monitores/janelas (quem
/// enumera é o seletor nativo do GNOME). Devolve o cartão do picker do sistema
/// (preferindo o unificado) para abrir o diálogo nativo diretamente, sem um
/// passo intermédio na UI do Livecore.
fn portal_picker_card(resp: &serde_json::Value) -> Option<serde_json::Value> {
    let wins = resp.get("windows")?.as_array()?;
    let find = |id: &str| {
        wins.iter()
            .find(|c| c.get("id").and_then(|v| v.as_str()) == Some(id))
            .cloned()
    };
    find("helper:portal:unified")
        .or_else(|| find("helper:portal:monitor"))
        .or_else(|| find("helper:portal:window"))
        .or_else(|| {
            wins.iter()
                .find(|c| c.get("captureType").and_then(|v| v.as_str()) == Some("portal"))
                .cloned()
        })
}

fn show_sources_chooser(ui: &Ui, target: Option<u64>, resp: serde_json::Value) {
    let ok = resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
    if !ok {
        let reason = response_error(&resp);
        open_window_chooser_legacy(ui, &reason);
        return;
    }
    let pt = ui.settings.borrow().language_pt;
    let portal_mode = resp.get("selectorMode").and_then(|v| v.as_str()) == Some("xdg-desktop-portal");
    if portal_mode {
        if let Some(card) = portal_picker_card(&resp) {
            let label = source_card_label(ui, &card);
            start_acquire(ui, target, card, label);
            return;
        }
    }
    let mut choices: Vec<SourceChoice> = Vec::new();
    // No modo sem portal o auxiliar devolve os monitores em `monitors` e só as
    // janelas em `windows`; sem isto o diálogo listava apenas janelas (ex.:
    // Counter-Strike 2) e escondia "Tela inteira / Monitor N". No modo portal
    // os cartões "Monitor / tela inteira" e "Janela / Aplicativo" já cobrem
    // essas opções.
    if !portal_mode {
        for (label, card) in non_portal_monitor_choices(&resp, pt) {
            let label2 = label.clone();
            let ui2 = ui.clone();
            let preview = preview_spec_for_card(&card);
            choices.push(SourceChoice {
                label,
                action: Rc::new(move || start_acquire(&ui2, target, card.clone(), label2.clone())),
                preview,
            });
        }
    }
    if let Some(wins) = resp.get("windows").and_then(|v| v.as_array()) {
        for card in wins {
            let label = source_card_label(ui, card);
            let card2 = card.clone();
            let label2 = label.clone();
            let ui2 = ui.clone();
            let preview = preview_spec_for_card(card);
            choices.push(SourceChoice {
                label,
                action: Rc::new(move || start_acquire(&ui2, target, card2.clone(), label2.clone())),
                preview,
            });
        }
    }
    if choices.is_empty() {
        let reason = tr_text(ui, "Nenhuma fonte de captura disponível.", "No capture source available.");
        open_window_chooser_legacy(ui, reason);
        return;
    }
    let title = tr_text(ui, "Selecionar Janela ou Tela", "Select Window or Screen");
    let sub = tr_text(
        ui,
        "Clique no nome ou na miniatura para escolher a fonte. As miniaturas mostram ao vivo o monitor/janela.",
        "Click the name or the thumbnail to choose the source. Thumbnails mirror the monitor/window live.",
    );
    source_choice_dialog(ui, title, sub, choices);
}

pub fn start_acquire(ui: &Ui, target: Option<u64>, card_target: serde_json::Value, card_name: String) {
    let client_id = ui.capture.new_client_id();
    let profile = ui.settings.borrow().capture.portal_profile();
    if let Some(id) = target {
        ui.capture_pending.borrow_mut().insert(id);
    }
    // Um alvo já capturado terá o stream antigo substituído no acquire; o
    // auxiliar encerra o cliente anterior com o mesmo clientId apenas se
    // reutilizado, por isso geramos sempre um clientId novo e libertamos o
    // binding antigo quando a nova captura chegar (release_binding_for).
    if let Err(e) = ui
        .capture
        .acquire(target, client_id, &card_target, profile, card_name)
    {
        if let Some(id) = target {
            ui.capture_pending.borrow_mut().remove(&id);
        }
        info_dialog(ui, capture_title(ui), &e);
    }
}


/// Texto do placeholder de uma camada de câmera enquanto o dispositivo
/// não está disponível ou está a ser reconectado.
fn camera_waiting_source(ui: &Ui, cname: &str, device: &str) -> String {
    let label = if cname.trim().is_empty() {
        tr_text(ui, "Câmera", "Camera").to_string()
    } else {
        cname.trim().to_string()
    };
    let prefix = tr_text(ui, "Aguardando câmera", "Waiting for camera");
    if device.trim().is_empty() {
        format!("{} · {}", prefix, label)
    } else {
        format!("{} · {} ({})", prefix, label, device)
    }
}

/// Ao restaurar a cena, as camadas de câmera aparecem primeiro como
/// "Aguardando câmera"; o watcher liga-as assim que o dispositivo existir.
pub fn mark_restored_cameras_waiting(ui: &Ui) {
    let bound: std::collections::HashSet<u64> = ui.capture_bindings.borrow().keys().copied().collect();
    let updates: Vec<(u64, String)> = {
        let st = ui.state.borrow();
        st.objects.iter().filter_map(|o| {
            if o.kind != Kind::Camera || bound.contains(&o.id) { return None; }
            let dev = o.capture_device.as_deref()?;
            if dev.trim().is_empty() { return None; }
            let cname = o.capture_name.as_deref().unwrap_or(&o.name);
            Some((o.id, camera_waiting_source(ui, cname, dev)))
        }).collect()
    };
    if updates.is_empty() { return; }
    {
        let mut st = ui.state.borrow_mut();
        for (id, text) in updates {
            if let Some(o) = st.objects.iter_mut().find(|o| o.id == id) {
                o.source = Some(text);
            }
        }
    }
    ui.refresh();
}

/// O nó /dev/videoN existe e aceita captura? Num v4l2loopback sem produtor
/// (ex.: Camcore Client fechado) o nó pode continuar só como saída; nesse
/// caso aguardamos em vez de tentar abrir o pipeline GStreamer.
fn camera_device_capture_ready(dev: &str) -> bool {
    match Command::new("v4l2-ctl")
        .arg("-d")
        .arg(dev)
        .arg("--get-fmt-video")
        .output()
    {
        Ok(o) => o.status.success(),
        // Sem v4l2-ctl no sistema deixa o auxiliar tentar abrir diretamente.
        Err(_) => true,
    }
}

/// Encontra o dispositivo atual da câmera guardada: usa o caminho salvo se
/// existir e estiver em modo de captura; caso contrário procura pelo
/// nome/cartão (o número /dev/videoN pode mudar entre sessões ou após
/// recarregar o v4l2loopback).
fn resolve_camera_device(saved: &str, name: &str) -> Option<String> {
    let saved = saved.trim();
    if !saved.is_empty()
        && std::path::Path::new(saved).exists()
        && camera_device_capture_ready(saved)
    {
        return Some(saved.to_string());
    }
    let cams = detect_cameras();
    let want = name.trim().to_lowercase();
    if !want.is_empty() {
        if let Some((_, dev, _)) = cams.iter().find(|(n, d, _)| {
            n.trim().to_lowercase() == want && camera_device_capture_ready(d)
        }) {
            return Some(dev.clone());
        }
        if let Some((_, dev, _)) = cams.iter().find(|(n, d, _)| {
            let nl = n.trim().to_lowercase();
            !nl.is_empty()
                && (nl.contains(&want) || want.contains(&nl))
                && camera_device_capture_ready(d)
        }) {
            return Some(dev.clone());
        }
    }
    if !saved.is_empty() {
        if let Some((_, dev, _)) = cams.iter().find(|(_, d, _)| {
            d == saved && camera_device_capture_ready(d)
        }) {
            return Some(dev.clone());
        }
    }
    None
}

/// Watcher de câmeras (chamado por timer na thread GTK):
/// - mantém a camada na cena quando a câmera desaparece;
/// - volta a adquirir automaticamente a última câmera guardada na cena
///   quando o dispositivo (ex.: Camcore Virtual Cam) aparece.
pub fn poll_camera_reconnect(ui: &Ui) {
    if ui.capture.shutting_down() {
        return;
    }
    // Considera as câmeras de todas as cenas: as cenas inativas mantêm as
    // capturas vivas e também devem reconectar quando o dispositivo volta.
    let cams: Vec<(u64, String, String)> = ui
        .all_scene_objects()
        .into_iter()
        .filter_map(|o| {
            if o.kind != Kind::Camera { return None; }
            let dev = o.capture_device.clone()?;
            if dev.trim().is_empty() { return None; }
            let name = o.capture_name.clone().unwrap_or_else(|| o.name.clone());
            Some((o.id, dev, name))
        })
        .collect();
    if cams.is_empty() { return; }
    let now = Instant::now();
    let mut changed = false;

    for (id, saved_dev, cname) in cams {
        if ui.object_any_scene(id).is_none() {
            ui.capture_pending.borrow_mut().remove(&id);
            ui.camera_retry_after.borrow_mut().remove(&id);
            continue;
        }
        let bound = ui.capture_bindings.borrow().get(&id).map(|b| b.stream_id.clone());
        if let Some(_stream) = bound {
            // O dispositivo sumiu enquanto o pipeline ainda estava ligado:
            // liberta o binding e deixa o placeholder de espera.
            if !std::path::Path::new(&saved_dev).exists() {
                release_binding_for(ui, id);
                let wait = camera_waiting_source(ui, &cname, &saved_dev);
                ui.update_object_any_scene(id, |o| {
                    o.source = Some(wait);
                });
                ui.camera_retry_after.borrow_mut().insert(
                    id,
                    now + Duration::from_millis(1200),
                );
                changed = true;
            }
            continue;
        }
        if ui.capture_pending.borrow().contains(&id) {
            continue;
        }
        if let Some(t) = ui.camera_retry_after.borrow().get(&id).copied() {
            if now < t {
                continue;
            }
        }
        let Some(real_dev) = resolve_camera_device(&saved_dev, &cname) else {
            // Ainda não existe: garante o placeholder de espera (sem diálogo).
            let wait = camera_waiting_source(ui, &cname, &saved_dev);
            let need = ui
                .object_any_scene(id)
                .map(|o| o.source.as_deref() != Some(wait.as_str()))
                .unwrap_or(false);
            if need {
                ui.update_object_any_scene(id, |o| {
                    o.source = Some(wait);
                });
                changed = true;
            }
            continue;
        };
        if real_dev != saved_dev {
            ui.update_object_any_scene(id, |o| {
                o.capture_device = Some(real_dev.clone());
            });
            changed = true;
        }
        let wait = camera_waiting_source(ui, &cname, &real_dev);
        let need_wait = ui
            .object_any_scene(id)
            .map(|o| o.source.as_deref() != Some(wait.as_str()))
            .unwrap_or(false);
        if need_wait {
            ui.update_object_any_scene(id, |o| {
                o.source = Some(wait);
            });
            changed = true;
        }
        let client_id = ui.capture.new_client_id();
        let profile = ui.settings.borrow().capture.portal_profile();
        let card = serde_json::json!({
            "id": format!("camera:{}", real_dev),
            "name": cname,
            "title": cname,
            "captureType": "camera",
            "device": real_dev,
        });
        ui.capture_pending.borrow_mut().insert(id);
        ui.camera_retry_after.borrow_mut().insert(
            id,
            now + Duration::from_millis(1800),
        );
        let target_name = if cname.trim().is_empty() {
            tr_text(ui, "Câmera", "Camera").to_string()
        } else {
            cname.clone()
        };
        if ui.capture
            .acquire_with_mode(Some(id), client_id, &card, profile, target_name, true)
            .is_err()
        {
            ui.capture_pending.borrow_mut().remove(&id);
        }
    }
    if changed {
        ui.refresh();
    }
}

/// Ponto de entrada da UI para "Janela"/"Alterar Fonte". Consulta o auxiliar
/// (cartões do seletor do sistema) e só então abre o seletor nativo.
pub fn choose_window_source(ui: &Ui, target: Option<u64>) {
    if ui.capture_sources_busy.replace(true) {
        return;
    }
    if let Err(e) = ui.capture.request_sources(target) {
        ui.capture_sources_busy.set(false);
        open_window_chooser_legacy(ui, &e);
    }
}

// ---------------------------------------------------------------------------
// Janela “Configuração de Captura”
// ---------------------------------------------------------------------------

fn labels_for(pairs: &[(&'static str, &'static str, &'static str)], pt: bool) -> Vec<String> {
    pairs
        .iter()
        .map(|(_, p, e)| if pt { (*p).to_string() } else { (*e).to_string() })
        .collect()
}

fn profile_label(ui: &Ui, id: &str) -> String {
    let pt = ui.settings.borrow().language_pt;
    CAPTURE_PROFILES
        .iter()
        .find(|p| p.0 == id)
        .map(|p| if pt { p.1 } else { p.2 })
        .unwrap_or(if pt { "Personalizado" } else { "Custom" })
        .to_string()
}

fn format_summary(ui: &Ui, c: &CaptureSettings) -> String {
    let pt = ui.settings.borrow().language_pt;
    let (w, h) = c.resolution_wh();
    let suspend = if c.suspend_unfocused {
        if pt {
            "sim (sem foco)"
        } else {
            "yes (unfocused)"
        }
    } else if pt {
        "não"
    } else {
        "no"
    };
    if pt {
        format!(
            "Perfil: {} · {}×{} @ {} fps · JPEG {} · Suspender: {}",
            profile_label(ui, &c.profile),
            w,
            h,
            c.fps,
            c.quality,
            suspend
        )
    } else {
        format!(
            "Profile: {} · {}×{} @ {} fps · JPEG {} · Suspend: {}",
            profile_label(ui, &c.profile),
            w,
            h,
            c.fps,
            c.quality,
            suspend
        )
    }
}

fn format_hardware_info(resp: &serde_json::Value, pt: bool) -> String {
    if resp.get("ok").and_then(|v| v.as_bool()) == Some(false) {
        let err = resp.get("error").and_then(|v| v.as_str()).unwrap_or("erro");
        return if pt {
            format!("Auxiliar de captura indisponível: {}", err)
        } else {
            format!("Capture helper unavailable: {}", err)
        };
    }
    let info = resp.get("info").unwrap_or(resp);
    let backend = info.get("backend").and_then(|v| v.as_str()).unwrap_or("—");
    let gst = info
        .pointer("/gst/version")
        .and_then(|v| v.as_str())
        .unwrap_or("GStreamer —");
    let missing: Vec<&str> = info
        .pointer("/gst/missing")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    let portal = info.get("portal").cloned().unwrap_or(serde_json::Value::Null);
    let portal_avail = portal.get("available").and_then(|v| v.as_bool()).unwrap_or(false);
    let portal_ver = portal.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
    let restore = info
        .get("restoreTokenSupport")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let output_fps = info.get("outputFps").and_then(|v| v.as_u64()).unwrap_or(60);
    let active = info.get("activeStreams").and_then(|v| v.as_u64()).unwrap_or(0);
    let gpu = info.get("gpu").cloned().unwrap_or(serde_json::Value::Null);
    let gpu_ok = gpu.get("supported").and_then(|v| v.as_bool()).unwrap_or(false);
    let codecs: Vec<&str> = gpu
        .get("codecs")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    let gpu_missing: Vec<&str> = gpu
        .get("missing")
        .and_then(|v| v.as_array())
        .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
        .unwrap_or_default();
    let mut lines: Vec<String> = Vec::new();
    if pt {
        lines.push(format!("Auxiliar: {} · {}", backend, gst));
        lines.push(format!(
            "Portal ScreenCast: {} · Restore token: {}",
            if portal_avail {
                format!("disponível (v{})", portal_ver)
            } else {
                "indisponível".to_string()
            },
            if restore { "sim" } else { "não" }
        ));
        lines.push(format!(
            "GPU / NVENC zero-copy: {}",
            if gpu_ok {
                format!(
                    "disponível ({})",
                    if codecs.is_empty() { "—".into() } else { codecs.join(", ") }
                )
            } else {
                "indisponível — será usado CPU/libx264".to_string()
            }
        ));
        if !gpu_ok && !gpu_missing.is_empty() {
            lines.push(format!("Elementos GStreamer em falta: {}", gpu_missing.join(", ")));
        }
        if !missing.is_empty() {
            lines.push(format!("Elementos básicos em falta: {}", missing.join(", ")));
        }
        lines.push(format!(
            "Taxa máxima do auxiliar: {} fps · Streams ativos: {}",
            output_fps, active
        ));
    } else {
        lines.push(format!("Helper: {} · {}", backend, gst));
        lines.push(format!(
            "ScreenCast portal: {} · Restore token: {}",
            if portal_avail {
                format!("available (v{})", portal_ver)
            } else {
                "unavailable".to_string()
            },
            if restore { "yes" } else { "no" }
        ));
        lines.push(format!(
            "GPU / NVENC zero-copy: {}",
            if gpu_ok {
                format!(
                    "available ({})",
                    if codecs.is_empty() { "—".into() } else { codecs.join(", ") }
                )
            } else {
                "unavailable — CPU/libx264 will be used".to_string()
            }
        ));
        if !gpu_ok && !gpu_missing.is_empty() {
            lines.push(format!("Missing GStreamer elements: {}", gpu_missing.join(", ")));
        }
        if !missing.is_empty() {
            lines.push(format!("Missing base elements: {}", missing.join(", ")));
        }
        lines.push(format!(
            "Helper max rate: {} fps · Active streams: {}",
            output_fps, active
        ));
    }
    lines.join("\n")
}

/// Controlo numérico discreto: o `Adjustment` guarda o índice do preset em
/// `options` e o `SpinButton` mostra/aceita o valor real (ex.: 128 kbps).
fn option_control(
    ui: &Ui,
    pt: &'static str,
    en: &'static str,
    options: &'static [u32],
    initial: u32,
    suffix: &'static str,
) -> (gtk::Box, gtk::Adjustment) {
    let idx = option_index(options, initial as f64) as f64;
    let adj = gtk::Adjustment::new(
        idx,
        0.0,
        options.len().saturating_sub(1) as f64,
        1.0,
        1.0,
        0.0,
    );
    let col = boxed(V, 3, "live-field");
    col.append(&tr_label(ui, pt, en, "live-field-label"));
    let row = boxed(H, 8, "live-slider-row");
    let scale = gtk::Scale::new(H, Some(&adj));
    scale.set_hexpand(true);
    scale.set_draw_value(false);
    scale.set_digits(0);
    let spin = option_spin_button(&adj, options);
    spin.set_width_chars(6);
    row.append(&scale);
    row.append(&spin);
    row.append(&label(suffix, "dim"));
    col.append(&row);
    (col, adj)
}

fn capture_combo(
    ui: &Ui,
    pt: &'static str,
    en: &'static str,
    labels: Vec<String>,
) -> (gtk::Box, gtk::DropDown) {
    let refs: Vec<&str> = labels.iter().map(String::as_str).collect();
    let dd = gtk::DropDown::from_strings(&refs);
    dd.set_hexpand(true);
    let col = boxed(V, 3, "live-field");
    col.append(&tr_label(ui, pt, en, "live-field-label"));
    col.append(&dd);
    (col, dd)
}

struct CaptureDialogWidgets {
    ui: Ui,
    updating: Rc<Cell<bool>>,
    draft: Rc<RefCell<CaptureSettings>>,
    resolution: gtk::DropDown,
    fps_adj: gtk::Adjustment,
    quality_adj: gtk::Adjustment,
    suspend: gtk::CheckButton,
    encoder: gtk::DropDown,
    codec: gtk::DropDown,
    nvenc_preset: gtk::DropDown,
    x264_preset: gtk::DropDown,
    cq_adj: gtk::Adjustment,
    gop_adj: gtk::Adjustment,
    audio_adj: gtk::Adjustment,
    scale: gtk::DropDown,
    zero_copy: gtk::CheckButton,
    summary: gtk::Label,
    hw: gtk::Label,
    status: gtk::Label,
}

impl CaptureDialogWidgets {
    fn load(&self, c: &CaptureSettings) {
        self.updating.set(true);
        let res_idx = CAPTURE_RESOLUTIONS
            .iter()
            .position(|r| r.0 == c.resolution)
            .unwrap_or(2) as u32;
        self.resolution.set_selected(res_idx);
        self.fps_adj.set_value(option_index(&FPS_VALUES, c.fps as f64) as f64);
        self.quality_adj.set_value(option_index(&JPEG_QUALITY_OPTIONS, c.quality as f64) as f64);
        self.suspend.set_active(c.suspend_unfocused);
        let enc_idx = CAPTURE_ENCODERS
            .iter()
            .position(|e| e.0 == c.encoder)
            .unwrap_or(0) as u32;
        self.encoder.set_selected(enc_idx);
        let cod_idx = CAPTURE_CODECS.iter().position(|e| e.0 == c.codec).unwrap_or(0) as u32;
        self.codec.set_selected(cod_idx);
        let nv_idx = NVENC_PRESETS
            .iter()
            .position(|p| p.0 == c.nvenc_preset)
            .unwrap_or(4) as u32;
        self.nvenc_preset.set_selected(nv_idx);
        let x264_idx = X264_PRESETS
            .iter()
            .position(|p| p.0 == c.x264_preset)
            .unwrap_or(2) as u32;
        self.x264_preset.set_selected(x264_idx);
        self.cq_adj.set_value(option_index(&CQ_CRF_OPTIONS, c.quality_cq as f64) as f64);
        self.gop_adj.set_value(option_index(&GOP_SECONDS_OPTIONS, c.gop_seconds as f64) as f64);
        self.audio_adj.set_value(option_index(&AUDIO_BITRATE_OPTIONS, c.audio_kbps as f64) as f64);
        let sc_idx = RECORD_SCALES
            .iter()
            .position(|s| s.0 == c.record_scale)
            .unwrap_or(0) as u32;
        self.scale.set_selected(sc_idx);
        self.zero_copy.set_active(c.zero_copy_gpu);
        self.updating.set(false);
        self.sync_derived();
    }

    fn sync_derived(&self) {
        let mut c = self.draft.borrow().clone();
        let enc = c.encoder.clone();
        let force_h264 = enc == "x264" && c.codec != "h264";
        if force_h264 {
            c.codec = "h264".into();
            self.draft.borrow_mut().codec = "h264".into();
            self.updating.set(true);
            self.codec.set_selected(1);
            self.updating.set(false);
        }
        self.nvenc_preset.set_sensitive(enc == "auto" || enc == "nvenc");
        self.x264_preset.set_sensitive(enc == "auto" || enc == "x264");
        self.codec.set_sensitive(enc != "x264");
        self.zero_copy.set_sensitive(enc == "auto" || enc == "nvenc");
        self.summary.set_text(&format_summary(&self.ui, &c));
    }

}

pub fn open_capture_config_window(ui: &Ui) {
    if let Some(w) = ui.capture_dialog.borrow().as_ref() {
        w.present();
        return;
    }
    let pt = ui.settings.borrow().language_pt;
    let mut cfg = ui.settings.borrow().capture.clone();
    cfg.normalize();
    let draft = Rc::new(RefCell::new(cfg.clone()));

    let win = gtk::Window::builder()
        .title(tr_text(ui, "Configuração de Captura", "Capture Configuration"))
        .modal(true)
        .default_width(880)
        .default_height(780)
        .build();
    let outer = boxed(V, 10, "panel");
    outer.add_css_class("lc-root");
    outer.set_margin_top(12);
    outer.set_margin_bottom(12);
    outer.set_margin_start(12);
    outer.set_margin_end(12);

    outer.append(&tr_label(
        ui,
        "Configuração de Captura",
        "Capture Configuration",
        "title",
    ));
    let subtitle = tr_label(
        ui,
        "Captura ao vivo das janelas no palco e parâmetros de CPU/GPU, encoder e detalhes técnicos (adaptado da V1.2). Confirme para salvar em settings.json.",
        "Live window capture on the stage plus CPU/GPU, encoder and technical details (adapted from V1.2). Confirm to save to settings.json.",
        "dim",
    );
    subtitle.set_wrap(true);
    subtitle.set_xalign(0.0);
    outer.append(&subtitle);

    let page = boxed(V, 10, "capture-page audio-page");
    page.set_margin_top(8);
    page.set_margin_bottom(8);
    page.set_margin_start(8);
    page.set_margin_end(8);

    // Resumo no topo (criado antes para poder ser preenchido depois).
    let summary = label("", "audio-summary-value");
    let summary_row = boxed(H, 8, "audio-summary");
    summary_row.append(&tr_label(ui, "Resumo", "Summary", "audio-note"));
    summary_row.append(&summary);
    page.append(&summary_row);

    // --- Perfis rápidos ---
    page.append(&tr_label(ui, "Perfis rápidos", "Quick presets", "audio-section-title"));
    let profile_row = boxed(H, 8, "capture-profile-row");
    let mut profile_buttons: Vec<(&'static str, gtk::Button)> = Vec::new();
    for (id, p_pt, p_en, res, fps, quality) in CAPTURE_PROFILES {
        let tip = if pt {
            format!("Define {} @ {} fps e JPEG {} — menos CPU/GPU nos perfis leves.", res, fps, quality)
        } else {
            format!("Sets {} @ {} fps and JPEG {} — lighter presets use less CPU/GPU.", res, fps, quality)
        };
        let b = tr_button(ui, p_pt, p_en, "");
        b.set_tooltip_text(Some(&tip));
        b.set_hexpand(true);
        profile_buttons.push((id, b.clone()));
        profile_row.append(&b);
    }
    page.append(&profile_row);

    // --- Captura ao vivo ---
    page.append(&tr_label(ui, "Captura ao vivo (palco)", "Live capture (stage)", "audio-section-title"));
    let res_labels: Vec<String> = CAPTURE_RESOLUTIONS
        .iter()
        .map(|(_, p, e)| if pt { (*p).to_string() } else { (*e).to_string() })
        .collect();
    let (res_col, resolution) = capture_combo(ui, "Resolução da captura/prévia", "Capture/preview resolution", res_labels);
    let (fps_col, fps_adj) = option_control(ui, "Taxa de quadros (FPS)", "Frame rate (FPS)", &FPS_VALUES, cfg.fps, "fps");
    let (quality_col, quality_adj) = option_control(
        ui,
        "Qualidade JPEG do preview",
        "Preview JPEG quality",
        &JPEG_QUALITY_OPTIONS,
        cfg.quality,
        "%",
    );
    let suspend = live_check(
        tr_text(
            ui,
            "Suspender captura quando o Livecore perder o foco (economiza CPU/GPU; retoma sem reabrir o seletor)",
            "Suspend capture when Livecore loses focus (saves CPU/GPU; resumes without reopening the picker)",
        ),
        cfg.suspend_unfocused,
    );
    let suspend_col = boxed(V, 3, "live-field");
    suspend_col.append(&tr_label(ui, "Economia em jogos / segundo plano", "Game / background economy", "live-field-label"));
    suspend_col.append(&suspend);
    let cap_grid = live_grid();
    cap_grid.attach(&res_col, 0, 0, 1, 1);
    cap_grid.attach(&fps_col, 1, 0, 1, 1);
    cap_grid.attach(&quality_col, 0, 1, 1, 1);
    cap_grid.attach(&suspend_col, 1, 1, 1, 1);
    page.append(&cap_grid);
    let cap_hint = tr_label(
        ui,
        "A captura ao vivo usa o seletor nativo do sistema (XDG Portal ScreenCast + PipeWire) e envia quadros JPEG ao palco na resolução máxima escolhida, preservando a proporção da janela. Perfis mais leves reduzem o custo de captura/decodificação; a resolução da cena não muda. Pressione Confirmar para aplicar também às capturas já ativas.",
        "Live capture uses the system picker (XDG ScreenCast portal + PipeWire) and sends JPEG frames to the stage at the chosen maximum resolution, preserving the window aspect ratio. Lighter presets reduce capture/decode cost; the scene resolution is unchanged. Press Confirm to also apply to active captures.",
        "live-hint",
    );
    cap_hint.set_wrap(true);
    page.append(&cap_hint);

    // --- Codificação / hardware ---
    page.append(&tr_label(
        ui,
        "Codificação, CPU/GPU e hardware (gravação/transmissão)",
        "Encoding, CPU/GPU and hardware (recording/streaming)",
        "audio-section-title",
    ));
    let (enc_col, encoder) = capture_combo(ui, "Codificador", "Encoder", labels_for(&CAPTURE_ENCODERS, pt));
    let (cod_col, codec) = capture_combo(ui, "Codec de vídeo", "Video codec", labels_for(&CAPTURE_CODECS, pt));
    let (nv_col, nvenc_preset) = capture_combo(ui, "Preset NVENC (GPU)", "NVENC preset (GPU)", labels_for(&NVENC_PRESETS, pt));
    let (x264_col, x264_preset) = capture_combo(ui, "Preset x264 (CPU)", "x264 preset (CPU)", labels_for(&X264_PRESETS, pt));
    let enc_grid = live_grid();
    enc_grid.attach(&enc_col, 0, 0, 1, 1);
    enc_grid.attach(&cod_col, 1, 0, 1, 1);
    enc_grid.attach(&nv_col, 0, 1, 1, 1);
    enc_grid.attach(&x264_col, 1, 1, 1, 1);
    page.append(&enc_grid);

    let (cq_col, cq_adj) = option_control(ui, "Qualidade CQ / CRF (0 = máxima)", "Quality CQ / CRF (0 = max)", &CQ_CRF_OPTIONS, cfg.quality_cq, "CQ/CRF");
    let (gop_col, gop_adj) = option_control(ui, "Intervalo de keyframe (GOP)", "Keyframe interval (GOP)", &GOP_SECONDS_OPTIONS, cfg.gop_seconds, "s");
    let (audio_col, audio_adj) = option_control(ui, "Áudio AAC", "AAC audio", &AUDIO_BITRATE_OPTIONS, cfg.audio_kbps, "kbps");
    let (scale_col, scale) = capture_combo(
        ui,
        "Resolução de saída da gravação/transmissão",
        "Recording/streaming output resolution",
        labels_for(&RECORD_SCALES, pt),
    );
    let enc_grid2 = live_grid();
    enc_grid2.attach(&cq_col, 0, 0, 1, 1);
    enc_grid2.attach(&gop_col, 1, 0, 1, 1);
    enc_grid2.attach(&audio_col, 0, 1, 1, 1);
    enc_grid2.attach(&scale_col, 1, 1, 1, 1);
    page.append(&enc_grid2);

    let zero_copy = live_check(
        tr_text(
            ui,
            "Pipeline GPU zero-copy (opt-in; requer NVENC + elementos GL do GStreamer — menor CPU, mais GPU)",
            "Zero-copy GPU pipeline (opt-in; requires NVENC + GStreamer GL elements — less CPU, more GPU)",
        ),
        cfg.zero_copy_gpu,
    );
    page.append(&zero_copy);

    let enc_hint = tr_label(
        ui,
        "O encoder/codec/preset/CQ/GOP/áudio são aplicados às próximas sessões de gravação/transmissão (motor de vídeo); nesta etapa ficam persistidos em captureSettings e o ambiente do auxiliar é configurado (LIVECORE_HW_ENCODER / LIVECORE_GPU). Reduza o FPS e use preset p1/x264 ultrafast para menos uso de GPU/CPU.",
        "Encoder/codec/preset/CQ/GOP/audio apply to upcoming recording/streaming sessions (video engine); at this stage they are persisted in captureSettings and configure the helper environment (LIVECORE_HW_ENCODER / LIVECORE_GPU). Lower FPS and use preset p1/ultrafast x264 for less GPU/CPU usage.",
        "live-hint",
    );
    enc_hint.set_wrap(true);
    page.append(&enc_hint);

    // --- Hardware detetado pelo auxiliar ---
    page.append(&tr_label(ui, "Hardware e ambiente detetados", "Detected hardware & environment", "audio-section-title"));
    let hw = label(tr_text(ui, "A consultar o auxiliar de captura…", "Querying capture helper…"), "capture-hw");
    hw.set_wrap(true);
    hw.set_xalign(0.0);
    if let Some(resp) = ui.capture_info.borrow().as_ref() {
        hw.set_text(&format_hardware_info(resp, pt));
    }
    page.append(&hw);

    let scroll = gtk::ScrolledWindow::builder()
        .child(&page)
        .vexpand(true)
        .hexpand(true)
        .min_content_height(480)
        .build();
    outer.append(&scroll);

    let status = label("", "audio-note live-hint");
    status.set_wrap(true);
    status.set_xalign(0.0);
    outer.append(&status);

    let buttons = boxed(H, 8, "audio-dialog-buttons");
    let sp = boxed(H, 0, "");
    sp.set_hexpand(true);
    buttons.append(&sp);
    let cancel_btn = tr_button(ui, "Cancelar", "Cancel", "");
    let confirm_btn = tr_button(ui, "Confirmar", "Confirm", "accent");
    buttons.append(&cancel_btn);
    buttons.append(&confirm_btn);
    outer.append(&buttons);

    let widgets = CaptureDialogWidgets {
        ui: ui.clone(),
        updating: Rc::new(Cell::new(false)),
        draft: draft.clone(),
        resolution,
        fps_adj,
        quality_adj,
        suspend,
        encoder,
        codec,
        nvenc_preset,
        x264_preset,
        cq_adj,
        gop_adj,
        audio_adj,
        scale,
        zero_copy,
        summary,
        hw,
        status,
    };
    widgets.load(&cfg);

    // Perfis rápidos (rascunho + controlos + resumo).
    for (id, b) in &profile_buttons {
        let w = widgets.clone_for_signals();
        let id_s = id.to_string();
        b.connect_clicked(move |_| w.apply_profile(&id_s));
    }
    {
        let w = widgets.clone_for_signals();
        widgets.resolution.connect_selected_notify(move |d| w.on_dropdown("resolution", d.selected()));
    }
    {
        let w = widgets.clone_for_signals();
        widgets.encoder.connect_selected_notify(move |d| w.on_dropdown("encoder", d.selected()));
    }
    {
        let w = widgets.clone_for_signals();
        widgets.codec.connect_selected_notify(move |d| w.on_dropdown("codec", d.selected()));
    }
    {
        let w = widgets.clone_for_signals();
        widgets.nvenc_preset.connect_selected_notify(move |d| w.on_dropdown("nvenc", d.selected()));
    }
    {
        let w = widgets.clone_for_signals();
        widgets.x264_preset.connect_selected_notify(move |d| w.on_dropdown("x264", d.selected()));
    }
    {
        let w = widgets.clone_for_signals();
        widgets.scale.connect_selected_notify(move |d| w.on_dropdown("scale", d.selected()));
    }
    {
        let w = widgets.clone_for_signals();
        widgets.fps_adj.connect_value_changed(move |adj| {
            if w.updating.get() {
                return;
            }
            {
                let mut d = w.draft.borrow_mut();
                d.fps = option_value(&FPS_VALUES, adj.value());
                d.profile = "custom".into();
            }
            w.sync_derived();
        });
    }
    {
        let w = widgets.clone_for_signals();
        widgets.quality_adj.connect_value_changed(move |adj| {
            if w.updating.get() {
                return;
            }
            {
                let mut d = w.draft.borrow_mut();
                d.quality = option_value(&JPEG_QUALITY_OPTIONS, adj.value());
                d.profile = "custom".into();
            }
            w.sync_derived();
        });
    }
    {
        let w = widgets.clone_for_signals();
        widgets.suspend.connect_toggled(move |cb| {
            if w.updating.get() {
                return;
            }
            w.draft.borrow_mut().suspend_unfocused = cb.is_active();
            w.sync_derived();
        });
    }
    {
        let w = widgets.clone_for_signals();
        widgets.zero_copy.connect_toggled(move |cb| {
            if w.updating.get() {
                return;
            }
            w.draft.borrow_mut().zero_copy_gpu = cb.is_active();
            w.sync_derived();
        });
    }
    {
        let w = widgets.clone_for_signals();
        widgets.cq_adj.connect_value_changed(move |adj| {
            if w.updating.get() {
                return;
            }
            w.draft.borrow_mut().quality_cq = option_value(&CQ_CRF_OPTIONS, adj.value());
        });
    }
    {
        let w = widgets.clone_for_signals();
        widgets.gop_adj.connect_value_changed(move |adj| {
            if w.updating.get() {
                return;
            }
            w.draft.borrow_mut().gop_seconds = option_value(&GOP_SECONDS_OPTIONS, adj.value());
        });
    }
    {
        let w = widgets.clone_for_signals();
        widgets.audio_adj.connect_value_changed(move |adj| {
            if w.updating.get() {
                return;
            }
            w.draft.borrow_mut().audio_kbps = option_value(&AUDIO_BITRATE_OPTIONS, adj.value());
        });
    }

    {
        let w = win.clone();
        cancel_btn.connect_clicked(move |_| w.close());
    }
    {
        let w_ui = ui.clone();
        let w_win = win.clone();
        let w_draft = draft.clone();
        let w_status = widgets.status.clone();
        let w_pt = pt;
        confirm_btn.connect_clicked(move |_| {
            let mut next_cfg = w_draft.borrow().clone();
            next_cfg.normalize();
            let mut next = w_ui.settings.borrow().clone();
            next.capture = next_cfg;
            match save_settings(&next) {
                Ok(()) => {
                    apply_settings(&w_ui, &next);
                    w_status.set_text(tr_text(&w_ui, "Configurações de captura salvas.", "Capture settings saved."));
                    w_win.close();
                }
                Err(e) => {
                    w_status.set_text(&if w_pt {
                        format!("Não foi possível salvar as configurações: {}", e)
                    } else {
                        format!("Could not save settings: {}", e)
                    });
                }
            }
        });
    }

    let alive = Rc::new(Cell::new(true));
    {
        let ui2 = ui.clone();
        let w2 = win.clone();
        let alive2 = alive.clone();
        win.connect_close_request(move |_| {
            alive2.set(false);
            let mut guard = ui2.capture_dialog.borrow_mut();
            if guard.as_ref().map(|x| x == &w2).unwrap_or(false) {
                *guard = None;
            }
            glib::Propagation::Proceed
        });
    }

    // Consulta assíncrona de hardware/ambiente e atualização do painel técnico.
    *ui.capture_info.borrow_mut() = None;
    if let Err(e) = ui.capture.request_info() {
        widgets.hw.set_text(&if pt {
            format!("Não foi possível iniciar o auxiliar de captura: {}", e)
        } else {
            format!("Could not start the capture helper: {}", e)
        });
    } else {
        let ui_p = ui.clone();
        let hw_label = widgets.hw.clone();
        let alive3 = alive.clone();
        glib::timeout_add_local(Duration::from_millis(250), move || {
            if !alive3.get() {
                return glib::ControlFlow::Break;
            }
            if let Some(resp) = ui_p.capture_info.borrow().as_ref() {
                let txt = format_hardware_info(resp, pt);
                if hw_label.text().as_str() != txt {
                    hw_label.set_text(&txt);
                }
            }
            glib::ControlFlow::Continue
        });
    }

    win.set_child(Some(&outer));
    win.set_default_widget(Some(&confirm_btn));
    keep_window(ui, win.clone());
    esc_closes(&win);
    *ui.capture_dialog.borrow_mut() = Some(win.clone());
    win.present();
}

#[derive(Clone)]
struct CaptureSignalState {
    ui: Ui,
    updating: Rc<Cell<bool>>,
    draft: Rc<RefCell<CaptureSettings>>,
    resolution: gtk::DropDown,
    fps_adj: gtk::Adjustment,
    quality_adj: gtk::Adjustment,
    codec: gtk::DropDown,
    nvenc_preset: gtk::DropDown,
    x264_preset: gtk::DropDown,
    zero_copy: gtk::CheckButton,
    summary: gtk::Label,
}

impl CaptureDialogWidgets {
    fn clone_for_signals(&self) -> CaptureSignalState {
        CaptureSignalState {
            ui: self.ui.clone(),
            updating: self.updating.clone(),
            draft: self.draft.clone(),
            resolution: self.resolution.clone(),
            fps_adj: self.fps_adj.clone(),
            quality_adj: self.quality_adj.clone(),
            codec: self.codec.clone(),
            nvenc_preset: self.nvenc_preset.clone(),
            x264_preset: self.x264_preset.clone(),
            zero_copy: self.zero_copy.clone(),
            summary: self.summary.clone(),
        }
    }
}

impl CaptureSignalState {
    fn sync_derived(&self) {
        let mut c = self.draft.borrow().clone();
        let enc = c.encoder.clone();
        if enc == "x264" && c.codec != "h264" {
            c.codec = "h264".into();
            self.draft.borrow_mut().codec = "h264".into();
            self.updating.set(true);
            self.codec.set_selected(1);
            self.updating.set(false);
        }
        self.nvenc_preset.set_sensitive(enc == "auto" || enc == "nvenc");
        self.x264_preset.set_sensitive(enc == "auto" || enc == "x264");
        self.codec.set_sensitive(enc != "x264");
        self.zero_copy.set_sensitive(enc == "auto" || enc == "nvenc");
        self.summary.set_text(&format_summary(&self.ui, &c));
    }

    fn apply_profile(&self, id: &str) {
        let Some((_, _, _, res, fps, qual)) = CAPTURE_PROFILES.iter().find(|p| p.0 == id) else {
            return;
        };
        let (res, fps, qual) = ((*res).to_string(), *fps, *qual);
        {
            let mut d = self.draft.borrow_mut();
            d.profile = id.to_string();
            d.resolution = res.clone();
            d.fps = fps;
            d.quality = qual;
        }
        self.updating.set(true);
        if let Some(idx) = CAPTURE_RESOLUTIONS.iter().position(|r| r.0 == res) {
            self.resolution.set_selected(idx as u32);
        }
        self.fps_adj.set_value(option_index(&FPS_VALUES, fps as f64) as f64);
        self.quality_adj.set_value(option_index(&JPEG_QUALITY_OPTIONS, qual as f64) as f64);
        self.updating.set(false);
        self.sync_derived();
    }

    fn on_dropdown(&self, key: &str, selected: u32) {
        if self.updating.get() {
            return;
        }
        {
            let mut d = self.draft.borrow_mut();
            match key {
                "resolution" => {
                    d.resolution = CAPTURE_RESOLUTIONS
                        .get(selected as usize)
                        .map(|r| r.0.to_string())
                        .unwrap_or_else(|| "1280x720".into());
                    d.profile = "custom".into();
                }
                "encoder" => {
                    d.encoder = CAPTURE_ENCODERS
                        .get(selected as usize)
                        .map(|e| e.0.to_string())
                        .unwrap_or_else(|| "auto".into());
                }
                "codec" => {
                    d.codec = CAPTURE_CODECS
                        .get(selected as usize)
                        .map(|e| e.0.to_string())
                        .unwrap_or_else(|| "h264".into());
                }
                "nvenc" => {
                    d.nvenc_preset = NVENC_PRESETS
                        .get(selected as usize)
                        .map(|p| p.0.to_string())
                        .unwrap_or_else(|| "p5".into());
                }
                "x264" => {
                    d.x264_preset = X264_PRESETS
                        .get(selected as usize)
                        .map(|p| p.0.to_string())
                        .unwrap_or_else(|| "veryfast".into());
                }
                "scale" => {
                    d.record_scale = RECORD_SCALES
                        .get(selected as usize)
                        .map(|s| s.0.to_string())
                        .unwrap_or_else(|| "native".into());
                }
                _ => {}
            }
        }
        self.sync_derived();
    }
}

// ---------------------------------------------------------------------------
// Testes
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn capture_settings_normalize_and_roundtrip_preserve_unknown() {
        let mut c = CaptureSettings::default();
        assert_eq!(c.profile, "balanced");
        assert_eq!(c.resolution_wh(), (1280, 720));
        c.resolution = "9999x1".into();
        c.fps = 500;
        c.quality = 1;
        c.encoder = "bogus".into();
        c.codec = "vp9".into();
        c.gop_seconds = 99;
        c.audio_kbps = 1;
        c.quality_cq = 99;
        c.normalize();
        assert_eq!(c.resolution, "1280x720");
        assert_eq!(c.fps, 60);
        assert_eq!(c.quality, 40);
        assert_eq!(c.encoder, "auto");
        assert_eq!(c.codec, "hevc");
        assert_eq!(c.gop_seconds, 10);
        assert_eq!(c.audio_kbps, 32);
        assert_eq!(c.quality_cq, 51);

        let mut root = serde_json::json!({
            "captureSettings": {"futureKey": 123, "nested": {"x": true}},
            "previewResolution": "1920x1080"
        });
        let mut s = CaptureSettings::default();
        s.resolution = "2560x1440".into();
        s.fps = 50;
        s.quality = 75;
        s.suspend_unfocused = true;
        s.encoder = "nvenc".into();
        s.codec = "h264".into();
        s.nvenc_preset = "p3".into();
        s.x264_preset = "fast".into();
        s.quality_cq = 18;
        s.gop_seconds = 4;
        s.audio_kbps = 192;
        s.zero_copy_gpu = true;
        s.record_scale = "1280x720".into();
        s.write_json(&mut root);
        assert_eq!(root["captureSettings"]["futureKey"], 123);
        assert_eq!(root["captureSettings"]["nested"]["x"], true);
        let parsed = CaptureSettings::from_root(&root);
        assert_eq!(parsed, s);

        // Sem captureSettings, aproveita previewResolution da V1.2.
        let legacy = serde_json::json!({"previewResolution": "1920x1080", "keep": 1});
        let p = CaptureSettings::from_root(&legacy);
        assert_eq!(p.resolution, "1920x1080");
        assert_eq!(p.profile, "custom");

        // Valores inválidos voltam ao padrão.
        let bad = serde_json::json!({"captureSettings": {"fps": "x", "quality": 1000, "codec": "x"}});
        let b = CaptureSettings::from_root(&bad);
        assert_eq!(b.fps, 30);
        assert_eq!(b.quality, 95);
        assert_eq!(b.codec, "hevc");
    }

    #[test]
    fn capture_portal_profile_matches_resolution_and_settings() {
        let mut c = CaptureSettings::default();
        c.resolution = "1920x1080".into();
        c.fps = 24;
        c.quality = 70;
        let p = c.portal_profile();
        assert_eq!(p["width"], 1920);
        assert_eq!(p["height"], 1080);
        assert_eq!(p["fps"], 24);
        assert_eq!(p["quality"], 70);
    }

    #[test]
    fn capture_protocol_error_and_cancel_detection() {
        let canceled = serde_json::json!({"ok": false, "canceled": true, "error": "Captura cancelada no seletor do sistema."});
        assert!(response_canceled(&canceled));
        let legacy_cancel = serde_json::json!({"ok": false, "error": "Seleção cancelada"});
        assert!(response_canceled(&legacy_cancel));
        let other = serde_json::json!({"ok": false, "error": "Portal indisponível"});
        assert!(!response_canceled(&other));
        assert_eq!(response_error(&other), "Portal indisponível");
        assert_eq!(response_error(&serde_json::json!({})), "Não foi possível concluir a captura.");
    }

    #[test]
    fn capture_hardware_info_formats_capabilities_and_errors() {
        let resp = serde_json::json!({
            "ok": true,
            "info": {
                "backend": "portal-pipewire",
                "portal": {"available": true, "version": 5},
                "gst": {"version": "GStreamer 1.28.2", "missing": []},
                "outputFps": 60,
                "activeStreams": 2,
                "restoreTokenSupport": true,
                "gpu": {"supported": false, "missing": ["nvh264enc"], "codecs": []}
            }
        });
        let pt = format_hardware_info(&resp, true);
        assert!(pt.contains("portal-pipewire"));
        assert!(pt.contains("GStreamer 1.28.2"));
        assert!(pt.contains("v5"));
        assert!(pt.contains("NVENC zero-copy: indisponível"));
        assert!(pt.contains("nvh264enc"));
        assert!(pt.contains("Streams ativos: 2"));
        let en = format_hardware_info(&resp, false);
        assert!(en.contains("Active streams: 2"));
        let err = format_hardware_info(&serde_json::json!({"ok": false, "error": "sem dbus"}), true);
        assert!(err.contains("sem dbus"));
    }

    #[test]
    fn capture_non_portal_lists_monitors_as_full_screen_choices() {
        let resp = serde_json::json!({
            "monitors": [
                {"connector": "HDMI-1", "index": 2, "x": 2560, "y": 0, "width": 1920, "height": 1080, "primary": false},
                {"connector": "DP-2", "index": 1, "x": 0, "y": 0, "width": 2560, "height": 1440, "primary": true}
            ],
            "windows": [{"id": "window:x11:0x1", "name": "Counter-Strike 2"}]
        });
        let cards = non_portal_monitor_choices(&resp, true);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].1["captureType"], "crop");
        assert_eq!(cards[0].1["monitorId"], "HDMI-1");
        assert_eq!(cards[0].1["previewStreamId"], "monitor:HDMI-1");
        assert_eq!(cards[0].1["width"], 1920);
        assert!(cards[1].0.contains("DP-2"));
        assert!(cards[1].0.contains("principal"));
        let en = non_portal_monitor_choices(&resp, false);
        assert!(en[1].0.starts_with("Full screen"));
        assert!(non_portal_monitor_choices(&serde_json::json!({}), true).is_empty());
    }

    #[test]
    fn capture_portal_picker_card_prefers_unified_for_direct_open() {
        let unified = serde_json::json!({
            "windows": [
                {"id": "helper:portal:window", "captureType": "portal"},
                {"id": "helper:portal:unified", "captureType": "portal"},
                {"id": "helper:portal:monitor", "captureType": "portal"}
            ]
        });
        assert_eq!(
            portal_picker_card(&unified).unwrap()["id"],
            "helper:portal:unified"
        );
        let monitor_only = serde_json::json!({
            "windows": [{"id": "helper:portal:monitor", "captureType": "portal"}]
        });
        assert_eq!(
            portal_picker_card(&monitor_only).unwrap()["id"],
            "helper:portal:monitor"
        );
        assert!(portal_picker_card(&serde_json::json!({"windows": []})).is_none());
        assert!(portal_picker_card(&serde_json::json!({})).is_none());
    }

    #[test]
    fn capture_preview_spec_crops_windows_inside_monitor_frames() {
        let mon = serde_json::json!({
            "id": "monitor:DP-2", "kind": "screen", "previewStreamId": "monitor:DP-2"
        });
        assert_eq!(
            preview_spec_for_card(&mon),
            Some(PreviewSpec { stream: "monitor:DP-2".into(), crop: None })
        );

        let win = serde_json::json!({
            "id": "window:x11crop:0x1", "kind": "game",
            "previewStreamId": "monitor:DP-2",
            "monitorX": 0, "monitorY": 0, "monitorW": 2560, "monitorH": 1440,
            "rect": {"x": 640, "y": 180, "w": 1280, "h": 720}
        });
        let spec = preview_spec_for_card(&win).expect("preview da janela");
        assert_eq!(spec.stream, "monitor:DP-2");
        let c = spec.crop.expect("recorte da janela");
        assert!((c[0] - 0.25).abs() < 1e-6);
        assert!((c[1] - 0.125).abs() < 1e-6);
        assert!((c[2] - 0.5).abs() < 1e-6);
        assert!((c[3] - 0.5).abs() < 1e-6);

        let left = serde_json::json!({
            "id": "window:wl:1", "kind": "window",
            "previewStreamId": "monitor:HDMI-1",
            "monitorX": -1920, "monitorY": 0, "monitorW": 1920, "monitorH": 1080,
            "x": -1920, "y": 0, "width": 960, "height": 1080
        });
        let c = preview_spec_for_card(&left).unwrap().crop.unwrap();
        assert!(c[0].abs() < 1e-6);
        assert!((c[2] - 0.5).abs() < 1e-6);
        assert!((c[3] - 1.0).abs() < 1e-6);

        let x11 = serde_json::json!({
            "id": "window:x11:0x1", "kind": "window", "previewStreamId": "x11:0x1"
        });
        assert_eq!(
            preview_spec_for_card(&x11),
            Some(PreviewSpec { stream: "x11:0x1".into(), crop: None })
        );

        let portal = serde_json::json!({
            "id": "helper:portal:monitor", "kind": "screen", "previewStreamId": ""
        });
        assert!(preview_spec_for_card(&portal).is_none());
    }

    #[test]
    fn capture_decode_rejects_invalid_jpeg() {
        assert!(decode_jpeg_to_bgrx(b"not a jpeg").is_err());
    }

    #[test]
    fn capture_decode_jpeg_to_bgrx_converts_rgb_pixels() {
        use gtk::gdk_pixbuf::{Colorspace, Pixbuf};
        // 2x2 totalmente vermelho em RGB, codificado como JPEG pelo gdk-pixbuf.
        let raw = vec![255u8, 0, 0, 255, 0, 0, 255, 0, 0, 255, 0, 0];
        let bytes = glib::Bytes::from_owned(raw);
        let pix = Pixbuf::from_bytes(&bytes, Colorspace::Rgb, false, 8, 2, 2, 6);
        let jpeg = pix.save_to_bufferv("jpeg", &[("quality", "95")]).expect("jpeg");
        let (w, h, pixels) = decode_jpeg_to_bgrx(&jpeg).expect("decode");
        assert_eq!((w, h), (2, 2));
        assert_eq!(pixels.len(), 2 * 2 * 4);
        for px in pixels.chunks_exact(4) {
            assert!(px[2] > 200, "canal R deveria ser alto: {:?}", px);
            assert!(px[1] < 70, "canal G deveria ser baixo: {:?}", px);
            assert!(px[0] < 70, "canal B deveria ser baixo: {:?}", px);
            assert_eq!(px[3], 255);
        }
    }
}
