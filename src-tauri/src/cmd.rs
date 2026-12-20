// Livecore Studio V1.2 — comandos Tauri (espelham o contrato `window.livecoreAPI` do V1.1).

use crate::audio::{self, AudioHub};
use crate::capture::{v4l2, CaptureHub};
use crate::engine::EngineManager;
use crate::settings;
use crate::util;
use serde_json::{json, Value};
use std::fs;
use std::process::Command;
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;

pub struct AppState {
    pub hub: Arc<CaptureHub>,
    pub audio: Arc<AudioHub>,
    pub engine: Arc<EngineManager>,
}

/* ----------------------------- app / settings ----------------------------- */

#[tauri::command]
pub fn app_info() -> Value {
    json!({
        "name": "Livecore Studio",
        "version": env!("CARGO_PKG_VERSION"),
        "engine": "nativo (Rust + FFmpeg)",
        "platform": "linux",
        "arch": std::env::consts::ARCH,
        "ffmpeg": util::find_ffmpeg(),
        "python": util::find_program("python3").unwrap_or_else(|| "python3".into()),
        "userData": util::config_dir().to_string_lossy(),
        "home": util::home_dir().to_string_lossy(),
        "syntheticAudio": std::env::var("LIVECORE_E2E_AUDIO").map(|v| v.eq_ignore_ascii_case("synthetic")).unwrap_or(false),
        "captureDebug": std::env::var("LIVECORE_CAPTURE_DEBUG").ok().as_deref() == Some("1"),
        "uiPreviewFps": std::env::var("LIVECORE_UI_PREVIEW_FPS").ok().and_then(|v| v.parse::<u32>().ok()).unwrap_or(12),
        "e2e": e2e_config(),
    })
}

/// Configuração do piloto automático de testes E2E (inerte sem variáveis de ambiente).
fn e2e_config() -> Value {
    let envs = |k: &str| std::env::var(k).ok().filter(|v| !v.trim().is_empty());
    let num = |k: &str| envs(k).and_then(|v| v.parse::<u64>().ok());
    let enabled = envs("LIVECORE_E2E_RECORD_MS").is_some()
        || envs("LIVECORE_E2E_LIVE_URL").is_some()
        || envs("LIVECORE_E2E_CAPTURE").is_some()
        || envs("LIVECORE_E2E_MONITOR").is_some()
        || envs("LIVECORE_E2E_CAM").is_some();
    json!({
        "enabled": enabled,
        "recordMs": num("LIVECORE_E2E_RECORD_MS"),
        "liveUrl": envs("LIVECORE_E2E_LIVE_URL"),
        "liveMs": num("LIVECORE_E2E_LIVE_MS"),
        "live2Url": envs("LIVECORE_E2E_LIVE2_URL"),
        "live2Ms": num("LIVECORE_E2E_LIVE2_MS"),
        "pauseMs": num("LIVECORE_E2E_PAUSE_MS"),
        "capture": envs("LIVECORE_E2E_CAPTURE").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false),
        "captureFull": envs("LIVECORE_E2E_CAPTURE_FULL").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false),
        "outDir": envs("LIVECORE_E2E_OUT_DIR"),
        "width": num("LIVECORE_E2E_WIDTH").unwrap_or(1280),
        "height": num("LIVECORE_E2E_HEIGHT").unwrap_or(720),
        "monitor": envs("LIVECORE_E2E_MONITOR"),
        "monitorMs": num("LIVECORE_E2E_MONITOR_MS"),
        "monitorOutput": envs("LIVECORE_E2E_MONITOR_OUTPUT"),
        "cam": envs("LIVECORE_E2E_CAM").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false),
        "camMs": num("LIVECORE_E2E_CAM_MS"),
        "camConfirm": envs("LIVECORE_E2E_CAM_CONFIRM").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false),
        "quit": envs("LIVECORE_E2E_QUIT").map(|v| v == "1" || v.eq_ignore_ascii_case("true")).unwrap_or(false),
        "recordSettings": envs("LIVECORE_E2E_RECORD_SETTINGS"),
    })
}

#[tauri::command]
pub fn settings_load() -> Value {
    settings::load_settings()
}

#[tauri::command]
pub fn settings_save(patch: Value) -> Value {
    settings::save_settings(&patch)
}

#[tauri::command]
pub fn presets_save(store: Value) -> Value {
    match settings::save_presets(&store) {
        Ok(path) => json!({"ok": true, "path": path}),
        Err(e) => json!({"ok": false, "error": e}),
    }
}

#[tauri::command]
pub async fn dialog_export_preset(app: AppHandle, opts: Value) -> Value {
    let res = tauri::async_runtime::spawn_blocking(move || {
        let def_dir = opts.get("defaultDir").and_then(|v| v.as_str()).unwrap_or("~");
        let dir = util::expand_home(def_dir);
        let file_name = opts.get("fileName").and_then(|v| v.as_str()).unwrap_or("preset.json");
        let data = opts.get("data").cloned().unwrap_or_else(|| json!({}));
        let mut dlg = app
            .dialog()
            .file()
            .set_title("Exportar Preset do Livecore Studio")
            .set_directory(&dir)
            .set_file_name(file_name)
            .add_filter("Preset Livecore (*.json)", &["json"]);
        if let Some(win) = app.get_webview_window("main") {
            dlg = dlg.set_parent(&win);
        }
        let picked = dlg.blocking_save_file();
        let Some(fp) = picked else {
            return json!({"canceled": true});
        };
        let path = match fp.into_path() {
            Ok(p) => p,
            Err(e) => return json!({"canceled": true, "error": e.to_string()}),
        };
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let txt = match serde_json::to_string_pretty(&data) {
            Ok(t) => t,
            Err(e) => return json!({"canceled": true, "error": e.to_string()}),
        };
        match fs::write(&path, txt) {
            Ok(_) => json!({"savedPath": path.to_string_lossy()}),
            Err(e) => json!({"canceled": true, "error": e.to_string()}),
        }
    })
    .await;
    res.unwrap_or_else(|e| json!({"canceled": true, "error": e.to_string()}))
}

#[tauri::command]
pub async fn dialog_import_preset(app: AppHandle, opts: Value) -> Value {
    let res = tauri::async_runtime::spawn_blocking(move || {
        let def_dir = opts.get("defaultDir").and_then(|v| v.as_str()).unwrap_or("~");
        let dir = util::expand_home(def_dir);
        let mut dlg = app
            .dialog()
            .file()
            .set_title("Importar Preset do Livecore Studio")
            .set_directory(&dir)
            .add_filter("Preset Livecore (*.json)", &["json"]);
        if let Some(win) = app.get_webview_window("main") {
            dlg = dlg.set_parent(&win);
        }
        let picked = dlg.blocking_pick_file();
        let Some(fp) = picked else { return json!({}) };
        let path = match fp.into_path() {
            Ok(p) => p,
            Err(_) => return json!({}),
        };
        match fs::read_to_string(&path).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()) {
            Some(v) if v.is_object() => v,
            _ => json!({}),
        }
    })
    .await;
    res.unwrap_or_else(|_| json!({}))
}

#[tauri::command]
pub fn shell_open_external(app: AppHandle, url: String) -> Value {
    let u = url.trim().to_string();
    let lower = u.to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("mailto:")) {
        return json!({"ok": false, "error": "URL não permitida."});
    }
    match app.opener().open_url(u, None::<&str>) {
        Ok(_) => json!({"ok": true}),
        Err(e) => json!({"ok": false, "error": e.to_string()}),
    }
}

#[tauri::command]
pub async fn dialog_pick_dir(app: AppHandle, opts: Value) -> Value {
    let res = tauri::async_runtime::spawn_blocking(move || {
        let def_dir = opts.get("defaultDir").and_then(|v| v.as_str()).unwrap_or("~");
        let dir = util::expand_home(def_dir);
        let mut dlg = app
            .dialog()
            .file()
            .set_title("Escolher pasta de gravação")
            .set_directory(&dir);
        if let Some(win) = app.get_webview_window("main") {
            dlg = dlg.set_parent(&win);
        }
        let picked = dlg.blocking_pick_folder();
        let Some(fp) = picked else { return json!({"canceled": true}) };
        match fp.into_path() {
            Ok(p) => json!({"ok": true, "path": p.to_string_lossy()}),
            Err(e) => json!({"canceled": true, "error": e.to_string()}),
        }
    })
    .await;
    res.unwrap_or_else(|e| json!({"canceled": true, "error": e.to_string()}))
}

#[tauri::command]
pub fn shell_open_dir(app: AppHandle, opts: Value) -> Value {
    let dir = util::resolve_record_dir(opts.get("dir").and_then(|v| v.as_str()));
    let path = dir.to_string_lossy().to_string();
    match app.opener().open_path(path.clone(), None::<&str>) {
        Ok(_) => json!({"ok": true, "path": path}),
        Err(e) => json!({"ok": false, "path": path, "error": e.to_string()}),
    }
}

#[tauri::command]
pub fn app_quit(app: AppHandle, state: State<'_, AppState>) -> Value {
    let engine = state.engine.clone();
    let hub = state.hub.clone();
    let audio = state.audio.clone();
    std::thread::spawn(move || {
        engine.shutdown();
        hub.shutdown();
        audio.shutdown();
        app.exit(0);
    });
    json!({"ok": true})
}

#[tauri::command]
pub fn diag_log(tag: String, msg: String) -> Value {
    util::log_line(&tag, &msg);
    json!({"ok": true})
}

/* ------------------------------- hardware --------------------------------- */

#[tauri::command]
pub fn hardware_detect(kind: String) -> Value {
    if kind != "cam" && kind != "audio" {
        return json!([]);
    }
    if kind == "cam" {
        return json!(v4l2::list_cameras());
    }
    let devs = audio::list_devices();
    json!(devs.get("inputs").cloned().unwrap_or_else(|| json!([])))
}

#[tauri::command]
pub fn capture_displays() -> Value {
    json!(displays_list())
}

pub fn displays_list() -> Vec<Value> {
    let mut out = Vec::new();
    if let Ok(o) = Command::new("xrandr").arg("--query").stderr(std::process::Stdio::null()).output() {
        if o.status.success() {
            let txt = String::from_utf8_lossy(&o.stdout);
            for line in txt.lines() {
                // Ex.: "DP-2 connected primary 2560x1440+0+0 (normal ...) 597mm x 336mm"
                let parts: Vec<&str> = line.split_whitespace().collect();
                if parts.len() < 3 || parts[1] != "connected" {
                    continue;
                }
                let geom = parts.iter().skip(2).find(|p| p.contains('x') && p.contains('+'));
                let Some(geom) = geom else { continue };
                let (size, ox, oy) = parse_x_geometry(geom);
                let Some((w, h)) = size else { continue };
                let id = out.len() as i64 + 1;
                out.push(json!({
                    "id": id,
                    "label": format!("{} ({}x{})", parts[0], w, h),
                    "bounds": {"x": ox, "y": oy, "width": w, "height": h},
                    "size": {"width": w, "height": h},
                    "workArea": {"x": ox, "y": oy, "width": w, "height": h},
                    "scaleFactor": 1
                }));
            }
        }
    }
    if out.is_empty() {
        out.push(json!({
            "id": 1,
            "label": "Monitor 1",
            "bounds": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "size": {"width": 1920, "height": 1080},
            "workArea": {"x": 0, "y": 0, "width": 1920, "height": 1080},
            "scaleFactor": 1
        }));
    }
    out
}

fn parse_x_geometry(s: &str) -> (Option<(i64, i64)>, i64, i64) {
    // 1920x1080+0+0
    let Some(xpos) = s.find('x') else { return (None, 0, 0) };
    let w = s[..xpos].parse::<i64>().ok();
    let rest = &s[xpos + 1..];
    let Some(plus) = rest.find('+') else { return (None, 0, 0) };
    let h = rest[..plus].parse::<i64>().ok();
    let coords = &rest[plus + 1..];
    let mut it = coords.split(|c| c == '+' || c == '-');
    let ox = it.next().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    let oy = it.next().and_then(|v| v.parse::<i64>().ok()).unwrap_or(0);
    match (w, h) {
        (Some(w), Some(h)) => (Some((w, h)), ox, oy),
        _ => (None, 0, 0),
    }
}

/* -------------------------------- captura --------------------------------- */

#[tauri::command]
pub async fn capture_helper_sources(state: State<'_, AppState>, opts: Option<Value>) -> Result<Value, String> {
    let hub = state.hub.clone();
    let opts = opts.unwrap_or_else(|| json!({}));
    tauri::async_runtime::spawn_blocking(move || hub.helper_sources(&opts))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn capture_helper_acquire(state: State<'_, AppState>, payload: Option<Value>) -> Result<Value, String> {
    let hub = state.hub.clone();
    let payload = payload.unwrap_or_else(|| json!({}));
    tauri::async_runtime::spawn_blocking(move || hub.helper_acquire(&payload))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn capture_helper_release(state: State<'_, AppState>, payload: Option<Value>) -> Result<Value, String> {
    let hub = state.hub.clone();
    let payload = payload.unwrap_or_else(|| json!({}));
    tauri::async_runtime::spawn_blocking(move || hub.helper_release(&payload))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn capture_helper_preview_stop(state: State<'_, AppState>) -> Result<Value, String> {
    let hub = state.hub.clone();
    tauri::async_runtime::spawn_blocking(move || hub.helper_preview_stop())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn capture_helper_status(state: State<'_, AppState>) -> Result<Value, String> {
    let hub = state.hub.clone();
    tauri::async_runtime::spawn_blocking(move || hub.helper_status())
        .await
        .map_err(|e| e.to_string())
}

/// Pull binário do JPEG de pré-visualização mais recente (a UI chama após `capture-frame-meta`).
#[tauri::command]
pub fn capture_frame(state: State<'_, AppState>, stream: String) -> tauri::ipc::Response {
    let bytes = state.hub.preview_jpeg(&stream);
    tauri::ipc::Response::new(bytes)
}

/// Pré-visualização real da webcam V4L2 (JPEG do último quadro capturado).
#[tauri::command]
pub async fn webcam_preview_frame(state: State<'_, AppState>, device: String) -> Result<tauri::ipc::Response, String> {
    let hub = state.hub.clone();
    let bytes = tauri::async_runtime::spawn_blocking(move || hub.webcam_preview_jpeg(&device))
        .await
        .unwrap_or_default();
    Ok(tauri::ipc::Response::new(bytes))
}

/* --------------------------------- motor ---------------------------------- */

#[tauri::command]
pub async fn engine_start(state: State<'_, AppState>, kind: String, opts: Option<Value>) -> Result<Value, String> {
    let engine = state.engine.clone();
    let opts = opts.unwrap_or_else(|| json!({}));
    tauri::async_runtime::spawn_blocking(move || engine.start(&kind, opts))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn engine_stop(state: State<'_, AppState>, kind: String) -> Result<Value, String> {
    let engine = state.engine.clone();
    tauri::async_runtime::spawn_blocking(move || engine.stop(&kind))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub fn engine_pause(state: State<'_, AppState>, kind: String, paused: bool) -> Value {
    state.engine.pause(&kind, paused)
}

#[tauri::command]
pub fn engine_update_scene(state: State<'_, AppState>, scene: Value) -> Value {
    state.engine.update_scene(&scene)
}

#[tauri::command]
pub fn engine_status(state: State<'_, AppState>) -> Value {
    state.engine.status()
}

/* --------------------------------- áudio ---------------------------------- */

#[tauri::command]
pub fn audio_update(state: State<'_, AppState>, cfg: Value) -> Value {
    state.audio.apply(&cfg);
    json!({"ok": true, "synthetic": state.audio.is_synthetic(), "levels": state.audio.levels()})
}

#[tauri::command]
pub async fn audio_devices(state: State<'_, AppState>) -> Result<Value, String> {
    let synthetic = state.audio.is_synthetic();
    let mut v = tauri::async_runtime::spawn_blocking(audio::list_devices).await.map_err(|e| e.to_string())?;
    v["synthetic"] = json!(synthetic);
    Ok(v)
}

/* --------------------------- projeção / espiar ---------------------------- */

#[tauri::command]
pub fn peek_open(app: AppHandle, mode: Option<String>) -> Value {
    // Fase 2: janela de projeção dedicada. Por ora informamos a UI (sem bloquear o fluxo).
    let _ = (app, mode);
    json!({"ok": false, "pending": true, "error": "Projeção/Espiar Live estará disponível em uma atualização do motor V1.2."})
}

#[tauri::command]
pub fn peek_close() -> Value {
    json!({"ok": true})
}

/// Usado apenas em diagnóstico: publica um evento para a UI (não usado no fluxo normal).
#[tauri::command]
pub fn debug_emit(app: AppHandle, event: String, payload: Value) -> Value {
    let _ = app.emit(&event, payload);
    json!({"ok": true})
}

#[allow(dead_code)]
pub fn main_window(app: &AppHandle) -> Option<tauri::WebviewWindow> {
    app.get_webview_window("main")
}
