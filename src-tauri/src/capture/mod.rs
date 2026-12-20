// Livecore Studio V1.2 — captura livre e buffers "latest frame wins".
//
// Fontes:
//  - Auxiliar de captura (sidecar/capture-helper.py): telas/janelas via Mutter ScreenCast +
//    GStreamer (frames JPEG). O auxiliar roda livre; aqui mantemos 1 slot por stream e um
//    decodificador que sempre pega o frame MAIS RECENTE (frames antigos são descartados).
//  - Webcam V4L2 nativa em Rust (v4l2.rs): thread própria gravando no slot `webcam:<device>`.
//
// Este módulo não conhece a WebView: a UI só recebe metadados leves (capture-frame-meta) e
// puxa o JPEG de pré-visualização sob demanda via `capture_frame` (throttle de UI configurável).

use crate::util;
use parking_lot::{Condvar, Mutex};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, Cursor, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use tauri::{AppHandle, Emitter, Manager};

pub mod v4l2;

const HELPER_SOURCE: &str = include_str!("../../../sidecar/capture-helper.py");

/// Taxa de captura pedida ao auxiliar conforme a demanda da UI:
///  - sessão de gravação/transmissão ativa: taxa cheia (60 fps) e JPEG decodificado para RGBA;
///  - app aberto e em foco, sem sessão: pré-visualização leve (~10 fps), sem decodificar RGBA;
///  - app sem foco (ex.: jogo em primeiro plano), mas visível: prévia mínima (~3 fps);
///  - app minimizado/oculto, sem sessão: ~1 fps.
const DEMAND_FULL_FPS: u32 = 60;
const DEMAND_IDLE_FOCUSED_FPS: u32 = 10;
const DEMAND_IDLE_UNFOCUSED_FPS: u32 = 3;
const DEMAND_IDLE_HIDDEN_FPS: u32 = 1;

/* ========================================================================== */
/* Frame / FrameSlot (latest frame wins)                                      */
/* ========================================================================== */

#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    /// RGBA8888 straight (alpha 255 para capturas opacas).
    pub rgba: Vec<u8>,
    /// Sequência interna do slot (incrementa a cada frame publicado).
    pub seq: u64,
    /// Geração/epoch da fonte: frames de geração antiga são descartados.
    pub generation: u64,
    pub at: Instant,
}

struct SlotInner {
    latest: Option<Arc<Frame>>,
    seq: u64,
    received: u64,
    consumed: u64,
}

pub struct FrameSlot {
    pub key: String,
    inner: Mutex<SlotInner>,
    generation: AtomicU64,
    width: AtomicU32,
    height: AtomicU32,
}

impl FrameSlot {
    pub fn new(key: &str) -> Arc<Self> {
        Arc::new(FrameSlot {
            key: key.to_string(),
            inner: Mutex::new(SlotInner { latest: None, seq: 0, received: 0, consumed: 0 }),
            generation: AtomicU64::new(0),
            width: AtomicU32::new(0),
            height: AtomicU32::new(0),
        })
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Troca a geração (epoch). Se mudar, o último frame é limpo para nunca reutilizar
    /// buffer/handle de uma sessão de captura antiga.
    pub fn set_generation(&self, gen: u64) -> bool {
        let prev = self.generation.swap(gen, Ordering::AcqRel);
        if prev != gen {
            let mut g = self.inner.lock();
            g.latest = None;
            true
        } else {
            false
        }
    }

    /// Publica um frame novo. Se o anterior ainda não foi consumido, ele é descartado
    /// silenciosamente (latest frame wins) — nunca há fila crescendo.
    pub fn publish(&self, width: u32, height: u32, rgba: Vec<u8>, generation: u64) -> bool {
        if generation != self.generation.load(Ordering::Acquire) {
            return false; // frame órfão de geração antiga
        }
        if rgba.len() != (width as usize) * (height as usize) * 4 {
            return false;
        }
        let mut g = self.inner.lock();
        g.seq += 1;
        g.received += 1;
        let seq = g.seq;
        g.latest = Some(Arc::new(Frame { width, height, rgba, seq, generation, at: Instant::now() }));
        self.width.store(width, Ordering::Relaxed);
        self.height.store(height, Ordering::Relaxed);
        true
    }

    pub fn latest(&self) -> Option<Arc<Frame>> {
        let mut g = self.inner.lock();
        let f = g.latest.clone()?;
        g.consumed = f.seq;
        Some(f)
    }

    pub fn stats(&self) -> Value {
        let g = self.inner.lock();
        json!({
            "key": self.key,
            "generation": self.generation.load(Ordering::Relaxed),
            "received": g.received,
            "consumed": g.consumed,
            "dropped": g.received.saturating_sub(g.consumed),
            "width": self.width.load(Ordering::Relaxed),
            "height": self.height.load(Ordering::Relaxed),
            "hasFrame": g.latest.is_some()
        })
    }
}

/// Converte um frame RGBA para JPEG leve para a pré-visualização na UI.
/// Limita o lado maior a 640 px para manter o WebView fluido.
fn encode_preview_jpeg(frame: &Frame) -> Vec<u8> {
    let Some(img) = image::RgbaImage::from_raw(frame.width, frame.height, frame.rgba.clone()) else {
        return Vec::new();
    };
    let rgb = image::DynamicImage::ImageRgba8(img).to_rgb8();
    let (w, h) = rgb.dimensions();
    let max_side = w.max(h);
    let rgb = if max_side > 640 {
        let scale = 640.0 / max_side as f64;
        let tw = ((w as f64 * scale).round() as u32).max(1);
        let th = ((h as f64 * scale).round() as u32).max(1);
        image::imageops::thumbnail(&rgb, tw, th)
    } else {
        rgb
    };
    let mut out = Vec::new();
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 75);
    if enc.encode(rgb.as_raw(), rgb.width(), rgb.height(), image::ExtendedColorType::Rgb8).is_err() {
        return Vec::new();
    }
    out
}

/* ========================================================================== */
/* Decodificação JPEG                                                         */
/* ========================================================================== */

pub fn decode_jpeg(data: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let img = image::ImageReader::with_format(Cursor::new(data), image::ImageFormat::Jpeg)
        .decode()
        .map_err(|e| e.to_string())?;
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    Ok((w, h, rgba.into_raw()))
}

/* ========================================================================== */
/* Preview para a UI (pull)                                                   */
/* ========================================================================== */

#[derive(Default)]
struct PreviewInner {
    jpeg: Vec<u8>,
    meta: Value,
}

#[derive(Default)]
pub struct PreviewBuf {
    inner: Mutex<PreviewInner>,
}

impl PreviewBuf {
    fn set(&self, jpeg: Vec<u8>, meta: Value) {
        let mut g = self.inner.lock();
        g.jpeg = jpeg;
        g.meta = meta;
    }
    fn jpeg(&self) -> Vec<u8> {
        self.inner.lock().jpeg.clone()
    }
    fn meta(&self) -> Value {
        self.inner.lock().meta.clone()
    }
}

/* ========================================================================== */
/* Estado do portal (restore_token persistido como no OBS/V1.1)               */
/* ========================================================================== */

static PORTAL_STATE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn portal_state_path() -> PathBuf {
    util::config_dir().join("portal-screencast.json")
}

fn sanitize_token_entry(entry: &Value) -> Option<Value> {
    let token = entry.get("token").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
    if token.is_empty() {
        return None;
    }
    Some(json!({
        "token": token,
        "updatedAt": entry.get("updatedAt").and_then(|v| v.as_str()).unwrap_or(""),
        "types": entry.get("types").and_then(|v| v.as_u64()).unwrap_or(0),
        "sessionHandle": entry.get("sessionHandle").and_then(|v| v.as_str()).unwrap_or(""),
        "nodeId": entry.get("nodeId").and_then(|v| v.as_u64()).unwrap_or(0),
    }))
}

fn load_portal_tokens() -> serde_json::Map<String, Value> {
    let mut out = serde_json::Map::new();
    let Ok(txt) = fs::read_to_string(portal_state_path()) else {
        return out;
    };
    let Ok(parsed) = serde_json::from_str::<Value>(&txt) else {
        return out;
    };
    if let Some(tokens) = parsed.get("tokens").and_then(|v| v.as_object()) {
        for (k, v) in tokens {
            if let Some(clean) = sanitize_token_entry(v) {
                out.insert(k.clone(), clean);
            }
        }
    }
    out
}

fn persist_portal_tokens(tokens: &serde_json::Map<String, Value>) -> bool {
    let file = portal_state_path();
    if let Some(parent) = file.parent() {
        if fs::create_dir_all(parent).is_err() {
            return false;
        }
    }
    let body = json!({"version": 1, "tokens": Value::Object(tokens.clone())});
    let tmp = file.with_extension("json.tmp");
    let Ok(mut data) = serde_json::to_string_pretty(&body) else {
        return false;
    };
    data.push('\n');
    let ok = fs::write(&tmp, data.as_bytes()).is_ok()
        && fs::set_permissions(&tmp, fs::Permissions::from_mode(0o600)).is_ok()
        && fs::rename(&tmp, &file).is_ok();
    if !ok {
        let _ = fs::remove_file(&tmp);
    }
    ok
}

fn get_restore_token(token_key: &str) -> String {
    let _g = PORTAL_STATE_LOCK.lock();
    load_portal_tokens()
        .get(token_key)
        .and_then(|v| v.get("token"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_string()
}

fn remember_restore_token(token_key: &str, token: &str, meta: &Value) -> bool {
    let key = token_key.trim();
    let value = token.trim();
    if key.is_empty() || value.is_empty() {
        return false;
    }
    let _g = PORTAL_STATE_LOCK.lock();
    let mut tokens = load_portal_tokens();
    let prev_same = tokens
        .get(key)
        .and_then(|v| v.get("token"))
        .and_then(|v| v.as_str())
        .map(|t| t == value)
        .unwrap_or(false);
    if prev_same {
        if let Some(entry) = tokens.get_mut(key).and_then(|v| v.as_object_mut()) {
            if let Some(sess) = meta.get("session").or_else(|| meta.get("sessionHandle")).and_then(|v| v.as_str()) {
                if !sess.is_empty() {
                    entry.insert("sessionHandle".into(), json!(sess));
                }
            }
            if let Some(node) = meta.get("nodeId").or_else(|| meta.get("node")).and_then(|v| v.as_u64()) {
                entry.insert("nodeId".into(), json!(node));
            }
        }
        return false;
    }
    tokens.insert(
        key.to_string(),
        json!({
            "token": value,
            "updatedAt": util::timestamp(),
            "types": meta.get("types").and_then(|v| v.as_u64()).unwrap_or(0),
            "sessionHandle": meta.get("session").or_else(|| meta.get("sessionHandle")).and_then(|v| v.as_str()).unwrap_or(""),
            "nodeId": meta.get("nodeId").or_else(|| meta.get("node")).and_then(|v| v.as_u64()).unwrap_or(0),
        }),
    );
    let saved = persist_portal_tokens(&tokens);
    if saved {
        util::log_line("portal-state", &format!("restore_token salvo para {} ({} bytes)", key, value.len()));
    }
    saved
}

fn public_portal_tokens() -> Value {
    let _g = PORTAL_STATE_LOCK.lock();
    let tokens = load_portal_tokens();
    let mut out = serde_json::Map::new();
    for (k, entry) in tokens {
        out.insert(
            k,
            json!({
                "saved": true,
                "updatedAt": entry.get("updatedAt").cloned().unwrap_or(Value::Null),
                "types": entry.get("types").and_then(|v| v.as_u64()).unwrap_or(0),
                "nodeId": entry.get("nodeId").and_then(|v| v.as_u64()).unwrap_or(0),
            }),
        );
    }
    Value::Object(out)
}

fn resolve_portal_types(target: &Value) -> u32 {
    for key in ["portalTypes", "portalType", "types"] {
        if let Some(v) = target.get(key) {
            let val = v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok())).unwrap_or(0);
            if val > 0 {
                return (val as u32) & 0x7;
            }
        }
    }
    let ctype = target.get("captureType").and_then(|v| v.as_str()).unwrap_or("").trim().to_ascii_lowercase();
    match ctype.as_str() {
        "crop" | "monitor" | "screen" | "desktop" | "display" => 1,
        "window" | "app" | "portal-window" => 2,
        _ => 3,
    }
}

/* ========================================================================== */
/* Auxiliar de captura (sidecar Python — mesmo protocolo do V1.1)             */
/* ========================================================================== */

struct HelperProc {
    child: Child,
    stdin: Arc<Mutex<ChildStdin>>,
    gen: u64,
    dead: bool,
}

struct RawFrame {
    stream: String,
    meta: Value,
    data: Vec<u8>,
}

struct WebcamHandle {
    stop: Arc<AtomicBool>,
    thread: Mutex<Option<JoinHandle<()>>>,
    slot: Arc<FrameSlot>,
    started_at: Instant,
    last_used: Instant,
}

pub struct CaptureHub {
    app: AppHandle,
    slots: Mutex<HashMap<String, Arc<FrameSlot>>>,
    previews: Mutex<HashMap<String, Arc<PreviewBuf>>>,
    helper: Mutex<Option<HelperProc>>,
    helper_start: Mutex<()>,
    helper_gen: AtomicU64,
    next_id: AtomicU64,
    pending: Mutex<HashMap<u64, std::sync::mpsc::Sender<Value>>>,
    helper_stderr: Mutex<String>,
    raw_slot: Arc<(Mutex<Option<RawFrame>>, Condvar)>,
    ui_preview_fps: AtomicU32,
    last_meta: Mutex<HashMap<String, Instant>>,
    webcams: Mutex<HashMap<String, WebcamHandle>>,
    webcam_previews: Mutex<HashMap<String, WebcamHandle>>,
    /// Sessões ativas de gravação/transmissão (cada `run_session` incrementa/decrementa).
    session_count: AtomicUsize,
    /// Taxa de captura pedida pela sessão ativa (FPS da gravação; 60 no live).
    session_fps: AtomicU32,
    /// Janela principal em foco (events Focused da janela Tauri).
    window_focused: AtomicBool,
    /// Janela principal visível (não minimizada).
    window_visible: AtomicBool,
    /// Decodificação JPEG→RGBA habilitada (só com sessão ativa).
    decode_enabled: AtomicBool,
    /// Última taxa aplicada no auxiliar.
    demand_fps: AtomicU32,
}

impl CaptureHub {
    pub fn new(app: AppHandle) -> Arc<Self> {
        let fps = std::env::var("LIVECORE_UI_PREVIEW_FPS")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            .unwrap_or(12)
            .clamp(1, 60);
        let raw_slot = Arc::new((Mutex::new(None::<RawFrame>), Condvar::new()));
        let hub = Arc::new(CaptureHub {
            app,
            slots: Mutex::new(HashMap::new()),
            previews: Mutex::new(HashMap::new()),
            helper: Mutex::new(None),
            helper_start: Mutex::new(()),
            helper_gen: AtomicU64::new(0),
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            helper_stderr: Mutex::new(String::new()),
            raw_slot: raw_slot.clone(),
            ui_preview_fps: AtomicU32::new(fps),
            last_meta: Mutex::new(HashMap::new()),
            webcams: Mutex::new(HashMap::new()),
            webcam_previews: Mutex::new(HashMap::new()),
            session_count: AtomicUsize::new(0),
            session_fps: AtomicU32::new(DEMAND_FULL_FPS),
            window_focused: AtomicBool::new(true),
            window_visible: AtomicBool::new(true),
            decode_enabled: AtomicBool::new(false),
            demand_fps: AtomicU32::new(0),
        });
        // Worker de decodificação: sempre pega o último frame bruto disponível.
        let weak: Weak<CaptureHub> = Arc::downgrade(&hub);
        let _ = thread::Builder::new().name("lc-capture-decode".into()).spawn(move || decoder_loop(weak, raw_slot));
        hub
    }

    /// Marca o início de uma sessão (gravação/transmissão): captura na taxa da
    /// sessão (60 fps ao vivo; FPS configurado na gravação) e decodificação RGBA
    /// ligadas. Gravar em 30 fps também reduz o custo do auxiliar/portal pela metade.
    pub fn session_begin(self: &Arc<Self>, fps: u32) {
        self.session_fps.store(fps.clamp(1, DEMAND_FULL_FPS), Ordering::SeqCst);
        self.session_count.fetch_add(1, Ordering::SeqCst);
        self.apply_demand(false);
    }

    /// Marca o fim de uma sessão: volta ao modo ocioso (pré-visualização leve).
    pub fn session_end(self: &Arc<Self>) {
        let _ = self.session_count.try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1));
        self.apply_demand(false);
    }

    /// Informa se a janela principal está em foco (eventos da janela).
    pub fn set_window_focused(self: &Arc<Self>, focused: bool) {
        if self.window_focused.swap(focused, Ordering::SeqCst) == focused {
            return;
        }
        self.apply_demand(false);
    }

    /// Informa se a janela principal está visível (não minimizada).
    pub fn set_window_visible(self: &Arc<Self>, visible: bool) {
        if self.window_visible.swap(visible, Ordering::SeqCst) == visible {
            return;
        }
        self.apply_demand(false);
    }

    /// Recalcula a demanda e avisa o auxiliar (ajuste de taxa sem reabrir a captura).
    fn apply_demand(self: &Arc<Self>, force: bool) {
        let active = self.session_count.load(Ordering::SeqCst) > 0;
        let focused = self.window_focused.load(Ordering::SeqCst);
        let visible = self.window_visible.load(Ordering::SeqCst);
        self.decode_enabled.store(active, Ordering::SeqCst);
        // Ocioso sem foco (jogo em primeiro plano) ou minimizado: o pipeline do
        // portal é suspenso mantendo a sessão viva. Sem consumidor PipeWire o
        // Mutter para de compor/copiar quadros da tela, que era o custo que
        // ainda derrubava os fps do jogo mesmo com o auxiliar a 1–3 fps.
        let suspend = !active && (!focused || !visible);
        let target = if active {
            self.session_fps.load(Ordering::SeqCst).clamp(1, DEMAND_FULL_FPS)
        } else if !visible {
            DEMAND_IDLE_HIDDEN_FPS
        } else if focused {
            DEMAND_IDLE_FOCUSED_FPS
        } else {
            DEMAND_IDLE_UNFOCUSED_FPS
        };
        let target = target.clamp(1, 60);
        let prev = if force { 0 } else { self.demand_fps.swap(target, Ordering::SeqCst) };
        if prev == target {
            return;
        }
        let has_helper = { self.helper.lock().is_some() };
        if !has_helper {
            return;
        }
        match self.helper_request("tune", json!({"fps": target, "suspend": suspend}), 4000) {
            Ok(res) => {
                let applied = res.get("applied").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
                let suspended = res.get("suspended").and_then(|v| v.as_array()).map(|a| a.len()).unwrap_or(0);
                if suspended > 0 {
                    util::log_line("capture", &format!("captura: {} stream(s) suspensos (ocioso sem foco, sessão=false)", suspended));
                } else if applied > 0 {
                    util::log_line("capture", &format!("captura: {} stream(s) em {} fps (sessão={})", applied, target, active));
                }
            }
            Err(e) => {
                util::log_line("capture", &format!("captura: falha ao ajustar taxa para {} fps: {}", target, e));
            }
        }
    }

    pub fn slot(&self, key: &str) -> Option<Arc<FrameSlot>> {
        self.slots.lock().get(key).cloned()
    }

    pub fn slots_snapshot(&self) -> Value {
        let list: Vec<Value> = self.slots.lock().values().map(|s| s.stats()).collect();
        json!(list)
    }

    fn materialize_script() -> Result<PathBuf, String> {
        if let Ok(p) = std::env::var("LIVECORE_CAPTURE_HELPER") {
            let p = p.trim();
            if !p.is_empty() && std::path::Path::new(p).is_file() {
                return Ok(PathBuf::from(p));
            }
        }
        let dir = util::cache_dir();
        fs::create_dir_all(&dir).map_err(|e| format!("cache dir: {}", e))?;
        let path = dir.join("capture-helper.py");
        let need = match fs::read_to_string(&path) {
            Ok(cur) => cur != HELPER_SOURCE,
            Err(_) => true,
        };
        if need {
            fs::write(&path, HELPER_SOURCE).map_err(|e| format!("gravar auxiliar: {}", e))?;
        }
        Ok(path)
    }

    fn set_helper_error(&self, msg: &str) {
        *self.helper_stderr.lock() = msg.to_string();
        util::log_line("capture-helper", msg);
    }

    fn on_helper_response(&self, hdr: Value) {
        let id = hdr.get("id").and_then(|v| v.as_u64()).unwrap_or(0);
        if let Some(tx) = self.pending.lock().remove(&id) {
            let _ = tx.send(hdr);
        }
    }

    fn on_helper_event(&self, hdr: Value) {
        let ev = hdr.get("event").and_then(|v| v.as_str()).unwrap_or("");
        if ev == "portal-restore-token" {
            let key = hdr.get("tokenKey").and_then(|v| v.as_str()).unwrap_or("");
            let token = hdr.get("restoreToken").and_then(|v| v.as_str()).unwrap_or("");
            if !key.is_empty() && !token.is_empty() {
                remember_restore_token(key, token, &hdr);
            }
        } else if ev == "portal-selector" {
            // O Livecore permanece sempre visível durante o seletor nativo do
            // GNOME (nunca se minimiza sozinho; a própria janela já é filtrada
            // das fontes). Ao fechar o seletor, devolve o foco à janela principal
            // para ela voltar à frente — sem restaurar se o usuário a minimizou.
            let open = hdr.get("open").and_then(|v| v.as_bool()).unwrap_or(false);
            if !open {
                if let Some(win) = self.app.get_webview_window("main") {
                    if !win.is_minimized().unwrap_or(false) {
                        let _ = win.set_focus();
                    }
                }
            }
        }
        let _ = self.app.emit("capture-helper-event", hdr);
    }

    fn on_helper_frame(&self, hdr: Value, payload: Vec<u8>) {
        let stream = hdr.get("stream").and_then(|v| v.as_str()).unwrap_or("").to_string();
        if stream.is_empty() {
            return;
        }
        let generation = hdr.get("generation").and_then(|v| v.as_u64()).unwrap_or(0);
        let seq = hdr.get("seq").and_then(|v| v.as_u64()).unwrap_or(0);
        let meta = json!({
            "stream": stream,
            "sourceId": hdr.get("source_id").and_then(|v| v.as_str()).unwrap_or(&stream),
            "generation": generation,
            "seq": seq,
            "width": hdr.get("width").and_then(|v| v.as_u64()).unwrap_or(0),
            "height": hdr.get("height").and_then(|v| v.as_u64()).unwrap_or(0),
            "format": hdr.get("format").and_then(|v| v.as_str()).unwrap_or("image/jpeg"),
            "handle": hdr.get("handle").and_then(|v| v.as_str()).unwrap_or(""),
            "ts": hdr.get("ts").and_then(|v| v.as_u64()).unwrap_or(0),
            "size": payload.len(),
        });
        // Streams só de pré-visualização (diálogo de fontes: monitores/janelas sem
        // captura adquirida) não têm slot no decoder; cria o buffer de preview sob
        // demanda e emite o meta com throttle para a UI puxar o JPEG.
        let has_slot = self.slots.lock().contains_key(&stream);
        let pb = {
            let mut previews = self.previews.lock();
            match previews.get(&stream).cloned() {
                Some(pb) => Some(pb),
                None if !has_slot => {
                    let pb = Arc::new(PreviewBuf::default());
                    previews.insert(stream.clone(), pb.clone());
                    Some(pb)
                }
                None => None,
            }
        };
        if let Some(pb) = pb {
            pb.set(payload.clone(), meta.clone());
            // Metadados leves para a UI (throttle em LIVECORE_UI_PREVIEW_FPS) mesmo
            // sem sessão/decodificação: o preview do palco puxa o JPEG sob demanda.
            self.maybe_emit_frame_meta(&stream, &pb);
        }
        {
            let mut g = self.raw_slot.0.lock();
            *g = Some(RawFrame { stream, meta, data: payload });
        }
        self.raw_slot.1.notify_one();
    }

    fn fail_pending(&self, msg: &str) {
        let pend: Vec<(u64, std::sync::mpsc::Sender<Value>)> = self.pending.lock().drain().collect();
        for (_id, tx) in pend {
            let _ = tx.send(json!({"type": "response", "ok": false, "error": msg}));
        }
    }

    fn on_helper_eof(&self, proc_gen: u64) {
        let mut exit_info: Option<(Option<i32>, Option<i32>)> = None;
        {
            let mut h = self.helper.lock();
            let is_current = h.as_ref().map(|p| p.gen == proc_gen).unwrap_or(false);
            if !is_current {
                return;
            }
            if let Some(mut p) = h.take() {
                match p.child.try_wait() {
                    Ok(Some(st)) => {
                        use std::os::unix::process::ExitStatusExt;
                        exit_info = Some((st.code(), st.signal()));
                    }
                    _ => {
                        let _ = p.child.kill();
                        let _ = p.child.wait();
                        exit_info = Some((None, None));
                    }
                }
            }
        }
        let (code, signal) = exit_info.unwrap_or((None, None));
        let err = format!(
            "Auxiliar de captura encerrado ({}).",
            match (code, signal) {
                (Some(c), _) => format!("código {}", c),
                (_, Some(s)) => format!("sinal {}", s),
                _ => "inesperado".to_string(),
            }
        );
        self.fail_pending(&err);
        // Remove slots/previews do auxiliar (mantém webcams nativas).
        self.slots.lock().retain(|k, _| k.starts_with("webcam:"));
        self.previews.lock().clear();
        self.last_meta.lock().clear();
        let _ = self.app.emit("capture-helper-exit", json!({"code": code, "signal": signal, "error": err}));
        util::log_line("capture-helper", &err);
    }

    fn helper_stderr_loop(&self, mut stderr: std::process::ChildStderr) {
        let mut buf = [0u8; 2048];
        loop {
            match stderr.read(&mut buf) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let txt = String::from_utf8_lossy(&buf[..n]).to_string();
                    {
                        let mut s = self.helper_stderr.lock();
                        s.push_str(&txt);
                        if s.len() > 8000 {
                            let cut = s.len() - 8000;
                            let _ = s.drain(..cut);
                        }
                    }
                    if std::env::var("LIVECORE_CAPTURE_DEBUG").ok().as_deref() == Some("1") {
                        for line in txt.lines() {
                            if !line.trim().is_empty() {
                                util::log_line("capture-helper", line.trim());
                            }
                        }
                    }
                }
            }
        }
    }

    /// Garante o auxiliar em execução (chamador deve segurar `helper_start`).
    fn ensure_helper_locked(self: &Arc<Self>) -> Result<(), String> {
        {
            let mut h = self.helper.lock();
            if let Some(p) = h.as_mut() {
                if !p.dead {
                    match p.child.try_wait() {
                        Ok(None) => return Ok(()),
                        _ => {
                            p.dead = true;
                            h.take();
                        }
                    }
                }
            }
        }
        let script = Self::materialize_script()?;
        let python = std::env::var("LIVECORE_PYTHON").ok().filter(|s| !s.trim().is_empty()).unwrap_or_else(|| "python3".to_string());
        let mut cmd = Command::new(&python);
        cmd.arg("-u").arg(&script)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .env("PYTHONUNBUFFERED", "1");
        // Prioridade menor que o jogo/encoder por padrão (ajustável por LIVECORE_HELPER_NICE).
        let nice = std::env::var("LIVECORE_HELPER_NICE")
            .ok()
            .and_then(|v| v.trim().parse::<i32>().ok())
            .unwrap_or(10)
            .clamp(-20, 19);
        if nice != 0 {
            unsafe {
                cmd.pre_exec(move || {
                    let _ = libc::setpriority(libc::PRIO_PROCESS, 0, nice);
                    Ok(())
                });
            }
        }
        let mut child = cmd.spawn().map_err(|e| format!("Falha ao iniciar o auxiliar de captura ({}): {}", python, e))?;
        let stdin = child.stdin.take().ok_or_else(|| "auxiliar sem stdin".to_string())?;
        let stdout = child.stdout.take().ok_or_else(|| "auxiliar sem stdout".to_string())?;
        let stderr = child.stderr.take().ok_or_else(|| "auxiliar sem stderr".to_string())?;
        let gen = self.helper_gen.fetch_add(1, Ordering::SeqCst) + 1;
        self.helper_stderr.lock().clear();
        *self.helper.lock() = Some(HelperProc { child, stdin: Arc::new(Mutex::new(stdin)), gen, dead: false });

        let hub = Arc::clone(self);
        let _ = thread::Builder::new().name("lc-helper-stdout".into()).spawn(move || helper_stdout_loop(hub, gen, stdout));
        let hub = Arc::clone(self);
        let _ = thread::Builder::new().name("lc-helper-stderr".into()).spawn(move || hub.helper_stderr_loop(stderr));
        util::log_line("capture-helper", &format!("auxiliar iniciado (geração {}, script {})", gen, script.display()));
        Ok(())
    }

    fn helper_request_raw(self: &Arc<Self>, cmd: &str, mut payload: Value, timeout_ms: u64) -> Result<Value, String> {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        if !payload.is_object() {
            payload = json!({});
        }
        payload["id"] = json!(id);
        payload["cmd"] = json!(cmd);
        let (tx, rx) = std::sync::mpsc::channel::<Value>();
        self.pending.lock().insert(id, tx);
        let line = format!("{}\n", payload);
        let write_res = {
            let h = self.helper.lock();
            match h.as_ref() {
                Some(p) => {
                    let mut stdin = p.stdin.lock();
                    stdin.write_all(line.as_bytes()).and_then(|_| stdin.flush())
                }
                None => Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "auxiliar não está em execução")),
            }
        };
        if let Err(e) = write_res {
            self.pending.lock().remove(&id);
            return Err(format!("Falha ao enviar comando ao auxiliar: {}", e));
        }
        match rx.recv_timeout(Duration::from_millis(timeout_ms)) {
            Ok(resp) => {
                if resp.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                    Ok(resp)
                } else {
                    Err(resp.get("error").and_then(|v| v.as_str()).unwrap_or("Falha no auxiliar de captura.").to_string())
                }
            }
            Err(_) => {
                self.pending.lock().remove(&id);
                Err("Tempo limite do auxiliar de captura.".to_string())
            }
        }
    }

    pub fn helper_request(self: &Arc<Self>, cmd: &str, payload: Value, timeout_ms: u64) -> Result<Value, String> {
        // Segura o lock apenas para garantir o processo; comandos longos (acquire
        // com seletor do portal aberto) não podem bloquear release/status.
        {
            let _start_guard = self.helper_start.lock();
            self.ensure_helper_locked()?;
        }
        self.helper_request_raw(cmd, payload, timeout_ms)
    }

    fn helper_start(self: &Arc<Self>) -> Result<(), String> {
        let _start_guard = self.helper_start.lock();
        self.ensure_helper_locked()?;
        self.helper_request_raw("ping", json!({}), 6000).map(|_| ())
    }

    pub fn helper_sources(self: &Arc<Self>, opts: &Value) -> Value {
        let preview = opts.get("preview").and_then(|v| v.as_bool()).unwrap_or(true);
        if let Err(e) = self.helper_start() {
            return json!({"ok": false, "error": e});
        }
        let restore_keys: Vec<String> = {
            let _g = PORTAL_STATE_LOCK.lock();
            load_portal_tokens().keys().cloned().collect()
        };
        match self.helper_request("sources", json!({"preview": preview, "restoreKeys": restore_keys}), 25000) {
            Ok(res) => json!({
                "ok": true,
                "monitors": res.get("monitors").cloned().unwrap_or_else(|| json!([])),
                "windows": res.get("windows").cloned().unwrap_or_else(|| json!([])),
                "cameras": res.get("cameras").cloned().unwrap_or_else(|| json!([])),
                "preview": res.get("preview").and_then(|v| v.as_bool()).unwrap_or(false),
                "portal": res.get("portal").cloned().unwrap_or_else(|| json!({})),
                "restoreTokens": public_portal_tokens(),
                "selectorMode": res.get("selectorMode").cloned().unwrap_or_else(|| json!("")),
                "backend": res.get("backend").cloned().unwrap_or_else(|| json!("")),
                "note": res.get("note").cloned().unwrap_or_else(|| json!("")),
            }),
            Err(e) => json!({"ok": false, "error": e}),
        }
    }

    pub fn helper_acquire(self: &Arc<Self>, payload: &Value) -> Value {
        let client_id = payload.get("clientId").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let target = payload.get("target").cloned().unwrap_or_else(|| json!({}));
        let profile = payload
            .get("profile")
            .cloned()
            .filter(|p| !p.is_null())
            .unwrap_or_else(|| json!({"width": 1920, "height": 1080, "fps": 0, "quality": 80}));
        if let Err(e) = self.helper_start() {
            return json!({"ok": false, "error": e});
        }
        let ctype = target.get("captureType").and_then(|v| v.as_str()).unwrap_or("").trim().to_ascii_lowercase();
        let is_camera = matches!(ctype.as_str(), "camera" | "webcam" | "v4l2" | "capture-card");
        let mut req = json!({"clientId": client_id, "target": target, "profile": profile});
        let mut token_key = String::new();
        if !is_camera {
            let types = resolve_portal_types(&target);
            token_key = format!("portal:{}", types);
            req["tokenKey"] = json!(token_key);
            if target.get("useRestoreToken").and_then(|v| v.as_bool()) == Some(true) {
                let tok = get_restore_token(&token_key);
                if !tok.is_empty() {
                    req["restoreToken"] = json!(tok);
                }
            }
        }
        // O seletor nativo do portal espera a escolha do usuário; até 3 min.
        let timeout_ms = if is_camera { 30000 } else { 180000 };
        match self.helper_request("acquire", req, timeout_ms) {
            Ok(res) => {
                let stream_id = res.get("streamId").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if stream_id.is_empty() {
                    return json!({"ok": false, "error": "Auxiliar não retornou streamId."});
                }
                let generation = res.get("generation").and_then(|v| v.as_u64()).unwrap_or(0);
                let slot = FrameSlot::new(&stream_id);
                slot.set_generation(generation);
                self.slots.lock().insert(stream_id.clone(), slot);
                self.previews.lock().insert(stream_id.clone(), Arc::new(PreviewBuf::default()));
                let ge = |k: &str| res.get(k).cloned().unwrap_or(Value::Null);
                let restore_token = res.get("restoreToken").and_then(|v| v.as_str()).unwrap_or("").to_string();
                if !token_key.is_empty() && !restore_token.is_empty() {
                    remember_restore_token(&token_key, &restore_token, &res);
                }
                let restore_available = res.get("restoreAvailable").and_then(|v| v.as_bool()).unwrap_or(false)
                    || (!token_key.is_empty() && !get_restore_token(&token_key).is_empty());
                // Novo stream já nasce na taxa da demanda vigente (ocioso x sessão).
                self.apply_demand(true);
                json!({
                    "ok": true,
                    "streamId": stream_id,
                    "sourceId": ge("sourceId").as_str().map(|s| s.to_string()).unwrap_or_else(|| stream_id.clone()),
                    "generation": generation,
                    "format": res.get("format").and_then(|v| v.as_str()).unwrap_or("image/jpeg"),
                    "handle": res.get("handle").and_then(|v| v.as_str()).unwrap_or(""),
                    "width": ge("width"),
                    "height": ge("height"),
                    "fps": ge("fps"),
                    "captureType": ge("captureType"),
                    "sourceWidth": ge("sourceWidth"),
                    "sourceHeight": ge("sourceHeight"),
                    "monitor": ge("monitor"),
                    "portalType": ge("portalType"),
                    "nodeId": ge("nodeId"),
                    "node": ge("node"),
                    "pwSerial": ge("pwSerial"),
                    "sessionHandle": ge("sessionHandle"),
                    "session": ge("session"),
                    "tokenKey": res.get("tokenKey").cloned().unwrap_or_else(|| json!(token_key)),
                    "restoreAvailable": restore_available,
                    "backend": res.get("backend").cloned().unwrap_or(Value::Null),
                })
            }
            Err(e) => json!({"ok": false, "error": e}),
        }
    }

    pub fn helper_release(self: &Arc<Self>, payload: &Value) -> Value {
        let client_id = payload.get("clientId").and_then(|v| v.as_str()).unwrap_or("").to_string();
        let stream_id = payload.get("streamId").and_then(|v| v.as_str()).unwrap_or("").to_string();
        // Libera os buffers imediatamente, mesmo que o auxiliar demore para responder.
        if !stream_id.is_empty() {
            self.slots.lock().remove(&stream_id);
            self.previews.lock().remove(&stream_id);
            self.last_meta.lock().remove(&stream_id);
        }
        let ok = self.helper.lock().is_some();
        if !ok {
            return json!({"ok": true, "removed": !stream_id.is_empty()});
        }
        match self.helper_request("release", json!({"clientId": client_id, "streamId": stream_id}), 8000) {
            Ok(res) => json!({"ok": true, "removed": res.get("removed").and_then(|v| v.as_bool()).unwrap_or(false)}),
            Err(e) => json!({"ok": false, "error": e}),
        }
    }

    pub fn helper_preview_stop(self: &Arc<Self>) -> Value {
        if self.helper.lock().is_none() {
            return json!({"ok": true});
        }
        match self.helper_request("preview_stop", json!({}), 8000) {
            Ok(_) => {
                // Descarta previews que não pertencem a capturas ativas (diálogo fechado).
                let active: std::collections::HashSet<String> = self.slots.lock().keys().cloned().collect();
                self.previews.lock().retain(|k, _| active.contains(k));
                self.last_meta.lock().retain(|k, _| active.contains(k));
                json!({"ok": true})
            }
            Err(e) => json!({"ok": false, "error": e}),
        }
    }

    pub fn helper_status(self: &Arc<Self>) -> Value {
        let stderr = self.helper_stderr.lock().clone();
        match self.helper_request("status", json!({}), 5000) {
            Ok(res) => json!({
                "ok": true,
                "monitors": res.get("monitors").cloned().unwrap_or_else(|| json!([])),
                "x11": res.get("x11").cloned().unwrap_or_else(|| json!([])),
                "portals": res.get("portals").cloned().unwrap_or_else(|| json!([])),
                "info": res.get("info").cloned().unwrap_or(Value::Null),
                "portal": res.pointer("/info/portal").cloned().unwrap_or(Value::Null),
                "portalTokens": public_portal_tokens(),
                "preview": res.get("preview").and_then(|v| v.as_bool()).unwrap_or(false),
                "stderr": stderr,
            }),
            Err(e) => json!({"ok": false, "error": e, "stderr": stderr}),
        }
    }

    fn maybe_emit_frame_meta(&self, stream: &str, pb: &PreviewBuf) {
        let now = Instant::now();
        let min_gap = Duration::from_micros(1_000_000 / self.ui_preview_fps.load(Ordering::Relaxed).max(1) as u64);
        {
            let mut last = self.last_meta.lock();
            if let Some(t) = last.get(stream) {
                if now.duration_since(*t) < min_gap {
                    return;
                }
            }
            last.insert(stream.to_string(), now);
        }
        let _ = self.app.emit("capture-frame-meta", pb.meta());
    }

    /// Bytes JPEG do frame de pré-visualização mais recente do stream (para a UI).
    pub fn preview_jpeg(&self, stream: &str) -> Vec<u8> {
        match self.previews.lock().get(stream) {
            Some(pb) => pb.jpeg(),
            None => Vec::new(),
        }
    }

    /* ---------------------------- Webcam V4L2 ---------------------------- */

    pub fn ensure_webcam(&self, device: &str) -> Arc<FrameSlot> {
        let key = format!("webcam:{}", device);
        if device.trim().is_empty() || !device.starts_with("/dev/") {
            // Sem dispositivo escolhido (ou ID do WebRTC em vez de nó V4L2): não abre nada.
            return FrameSlot::new(&key);
        }
        {
            let mut cams = self.webcams.lock();
            if let Some(h) = cams.get(&key) {
                let finished = h.thread.lock().as_ref().map(|t| t.is_finished()).unwrap_or(true);
                if !finished {
                    return h.slot.clone();
                }
                // A thread falhou (ex.: dispositivo ainda sem formato/produtor ativo).
                // Tenta de novo após um intervalo curto; o cliente Camcore pode
                // conectar o celular depois que a cena foi montada.
                if h.started_at.elapsed() < Duration::from_millis(2000) {
                    return h.slot.clone();
                }
                if let Some(h) = cams.remove(&key) {
                    if let Some(t) = h.thread.lock().take() {
                        let _ = t.join();
                    }
                }
            }
            // Reaproveita a captura temporária do diálogo de prévia: o v4l2loopback
            // aceita um único leitor por vez, então abrir um segundo stream daria EBUSY.
            if let Some(h) = self.webcam_previews.lock().remove(device) {
                let alive = h.thread.lock().as_ref().map(|t| !t.is_finished()).unwrap_or(false);
                if alive {
                    let slot = h.slot.clone();
                    self.slots.lock().insert(key.clone(), slot.clone());
                    cams.insert(
                        key.clone(),
                        WebcamHandle {
                            stop: h.stop,
                            thread: Mutex::new(h.thread.into_inner()),
                            slot: slot.clone(),
                            started_at: h.started_at,
                            last_used: Instant::now(),
                        },
                    );
                    util::log_line("webcam", &format!("captura de prévia promovida para a cena: {}", device));
                    return slot;
                }
                Self::stop_handle(h);
            }
        }
        let slot = FrameSlot::new(&key);
        slot.set_generation(1);
        self.slots.lock().insert(key.clone(), slot.clone());
        let stop = Arc::new(AtomicBool::new(false));
        let thread = v4l2::spawn(device.to_string(), slot.clone(), stop.clone(), self.app.clone(), key.clone()).ok();
        self.webcams.lock().insert(key.clone(), WebcamHandle { stop, thread: Mutex::new(thread), slot: slot.clone(), started_at: Instant::now(), last_used: Instant::now() });
        util::log_line("webcam", &format!("captura V4L2 iniciada para {}", device));
        slot
    }

    fn stop_handle(h: WebcamHandle) {
        h.stop.store(true, Ordering::SeqCst);
        if let Some(t) = h.thread.lock().take() {
            let _ = t.join();
        }
    }

    /// Pré-visualização da webcam para a UI: usa a captura da cena quando já existe,
    /// ou abre uma captura temporária (encerrada após 12 s sem consultas) e devolve
    /// o último quadro como JPEG. Assim o diálogo de captura mostra a imagem real.
    pub fn webcam_preview_jpeg(&self, device: &str) -> Vec<u8> {
        let device = device.trim();
        if !device.starts_with("/dev/video") {
            return Vec::new();
        }
        let scene_slot = {
            let cams = self.webcams.lock();
            // O mapa `webcams` usa a chave "webcam:/dev/videoN".
            cams.get(&format!("webcam:{}", device)).and_then(|h| {
                let dead = h.thread.lock().as_ref().map(|t| t.is_finished()).unwrap_or(true);
                if dead { None } else { Some(h.slot.clone()) }
            })
        };
        let mut stale: Vec<WebcamHandle> = Vec::new();
        let slot = if let Some(s) = scene_slot {
            s
        } else {
            let mut map = self.webcam_previews.lock();
            let now = Instant::now();
            let expired: Vec<String> = map
                .iter()
                .filter(|(_, h)| now.duration_since(h.last_used) > Duration::from_secs(12))
                .map(|(k, _)| k.clone())
                .collect();
            for k in expired {
                if let Some(h) = map.remove(&k) {
                    stale.push(h);
                }
            }
            let need_respawn = match map.get(device) {
                Some(h) => {
                    let dead = h.thread.lock().as_ref().map(|t| t.is_finished()).unwrap_or(true);
                    dead && now.duration_since(h.started_at) >= Duration::from_millis(2000)
                }
                None => true,
            };
            if need_respawn {
                if let Some(old) = map.remove(device) {
                    stale.push(old);
                }
                let key = format!("webcam:{}", device);
                let slot = FrameSlot::new(&key);
                slot.set_generation(1);
                let stop = Arc::new(AtomicBool::new(false));
                let thread = v4l2::spawn(device.to_string(), slot.clone(), stop.clone(), self.app.clone(), key).ok();
                map.insert(
                    device.to_string(),
                    WebcamHandle { stop, thread: Mutex::new(thread), slot: slot.clone(), started_at: now, last_used: now },
                );
                slot
            } else {
                let h = map.get_mut(device).expect("preview webcam presente");
                h.last_used = now;
                h.slot.clone()
            }
        };
        for h in stale {
            Self::stop_handle(h);
        }
        let Some(frame) = slot.latest() else {
            return Vec::new();
        };
        encode_preview_jpeg(&frame)
    }

    fn stop_all_webcam_previews(&self) {
        let handles: Vec<WebcamHandle> = self.webcam_previews.lock().drain().map(|(_, h)| h).collect();
        for h in handles {
            Self::stop_handle(h);
        }
    }

    pub fn stop_webcam(&self, device: &str) {
        let key = format!("webcam:{}", device);
        let removed = self.webcams.lock().remove(&key);
        if let Some(h) = removed {
            h.stop.store(true, Ordering::SeqCst);
            if let Some(t) = h.thread.lock().take() {
                let _ = t.join();
            }
            self.slots.lock().remove(&key);
        }
    }

    pub fn stop_all_webcams(&self) {
        let keys: Vec<String> = self.webcams.lock().keys().cloned().collect();
        for k in keys {
            if let Some(dev) = k.strip_prefix("webcam:") {
                self.stop_webcam(dev);
            }
        }
    }

    pub fn webcam_keys(&self) -> Vec<String> {
        self.webcams.lock().keys().cloned().collect()
    }

    pub fn shutdown(&self) {
        self.stop_all_webcams();
        self.stop_all_webcam_previews();
        let proc = self.helper.lock().take();
        if let Some(mut p) = proc {
            p.dead = true;
            {
                let mut stdin = p.stdin.lock();
                let _ = stdin.write_all(format!("{}\n", json!({"id": 0, "cmd": "shutdown"})).as_bytes());
                let _ = stdin.flush();
            }
            // Fechar o stdin já pede ao auxiliar que encerre as sessões e saia.
            thread::sleep(Duration::from_millis(120));
            let _ = p.child.kill();
            let _ = p.child.wait();
        }
        self.fail_pending("Aplicativo encerrando.");
    }
}

fn helper_stdout_loop(hub: Arc<CaptureHub>, proc_gen: u64, stdout: ChildStdout) {
    let mut rd = BufReader::new(stdout);
    let mut len_buf = [0u8; 4];
    loop {
        if rd.read_exact(&mut len_buf).is_err() {
            break;
        }
        let hdr_len = u32::from_be_bytes(len_buf) as usize;
        if hdr_len == 0 || hdr_len > 4 * 1024 * 1024 {
            hub.set_helper_error("Protocolo inválido do auxiliar de captura.");
            break;
        }
        let mut hdr_bytes = vec![0u8; hdr_len];
        if rd.read_exact(&mut hdr_bytes).is_err() {
            break;
        }
        let hdr: Value = match serde_json::from_slice(&hdr_bytes) {
            Ok(v) => v,
            Err(_) => {
                hub.set_helper_error("Cabeçalho inválido do auxiliar de captura.");
                break;
            }
        };
        let typ = hdr.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let payload_len = if typ == "frame" {
            hdr.get("size").and_then(|v| v.as_u64()).unwrap_or(0) as usize
        } else {
            0
        };
        let payload = if payload_len > 0 {
            if payload_len > 64 * 1024 * 1024 {
                hub.set_helper_error("Frame grande demais no auxiliar de captura.");
                break;
            }
            let mut p = vec![0u8; payload_len];
            if rd.read_exact(&mut p).is_err() {
                break;
            }
            p
        } else {
            Vec::new()
        };
        match typ {
            "response" => hub.on_helper_response(hdr),
            "event" => hub.on_helper_event(hdr),
            "frame" => hub.on_helper_frame(hdr, payload),
            _ => {}
        }
    }
    // Protocolo quebrado: garante que o processo antigo não fique órfão.
    {
        let mut h = hub.helper.lock();
        if let Some(p) = h.as_ref() {
            if p.gen == proc_gen {
                if let Some(mut pp) = h.take() {
                    let _ = pp.child.kill();
                    let _ = pp.child.wait();
                    *h = None;
                }
            }
        }
    }
    hub.on_helper_eof(proc_gen);
}

fn decoder_loop(hub: Weak<CaptureHub>, _raw_slot: Arc<(Mutex<Option<RawFrame>>, Condvar)>) {
    loop {
        let raw = {
            let Some(h) = hub.upgrade() else { break };
            let mut g = h.raw_slot.0.lock();
            while g.is_none() {
                h.raw_slot.1.wait(&mut g);
                if hub.strong_count() == 0 {
                    return;
                }
            }
            match g.take() {
                Some(r) => r,
                None => continue,
            }
        };
        let Some(h) = hub.upgrade() else { break };
        // Ocioso: ninguém consome RGBA (só preview JPEG); decodificar 1080p a 60 fps
        // queimava ~1 núcleo à toa. A sessão liga a decodificação em `apply_demand`.
        if !h.decode_enabled.load(Ordering::Relaxed) {
            continue;
        }
        let stream = raw.stream.clone();
        let Some(slot) = h.slot(&stream) else { continue };
        let generation = raw.meta.get("generation").and_then(|v| v.as_u64()).unwrap_or(0);
        if generation != slot.generation() {
            continue; // frame de geração antiga: descartado antes de decodificar
        }
        match decode_jpeg(&raw.data) {
            Ok((w, hgt, rgba)) => {
                slot.publish(w, hgt, rgba, generation);
            }
            Err(e) => {
                util::log_line("capture", &format!("falha ao decodificar JPEG de {}: {}", stream, e));
            }
        }
    }
}
