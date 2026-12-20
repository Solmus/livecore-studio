// Livecore Studio V1.2 — biblioteca do aplicativo Tauri (casca leve + motor nativo).
//
// Camadas:
//   util      — caminhos XDG, relógio local, log de diagnóstico
//   settings  — settings.json / audio-presets.json (mesmos caminhos do V1.1)
//   capture   — captura livre (auxiliar Python p/ telas/janelas + V4L2 nativo p/ webcam),
//               buffers "latest frame wins" e preview sob demanda
//   audio     — hub nativo (parec mic/desktop, anéis circulares, mixer, modo sintético)
//   compose   — compositor tiny-skia + fontdue (texto, imagem, gradiente, placeholder, captura)
//   engine    — sessões record/live: relógio 60 Hz CFR, encoder FFmpeg (vídeo pipe:0, áudio fd 3)
//   cmd       — comandos Tauri que espelham `window.livecoreAPI`

pub mod audio;
pub mod capture;
pub mod cmd;
pub mod compose;
pub mod engine;
pub mod settings;
pub mod util;

use cmd::AppState;
use tauri::{Emitter, Manager};

pub fn run() {
    // WebKitGTK 4.1 com os drivers NVIDIA proprietários pode pintar a janela inteira
    // de preto — inclusive ao maximizar/redimensionar — quando usa o renderer DMA-BUF/EGL.
    // O caminho SHM é estável para a UI (o vídeo de saída não passa pelo WebView).
    // Pode ser sobrescrito pelo usuário definindo a variável antes de iniciar.
    if std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none() {
        std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
    }
    // O backend X11/XWayland é o caminho validado (captura, foco, seletor do portal e
    // janela sempre visível). Pode ser sobrescrito definindo GDK_BACKEND antes de abrir.
    if std::env::var_os("GDK_BACKEND").is_none() {
        std::env::set_var("GDK_BACKEND", "x11");
    }
    let builder = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .setup(|app| {
            // Janela nasce oculta no config para permitir testes E2E sem roubar o foco
            // do jogo; no uso normal ela é exibida aqui, antes do loop de eventos.
            let hide_window = std::env::var("LIVECORE_E2E_HIDE_WINDOW")
                .map(|v| v == "1" || v.eq_ignore_ascii_case("true"))
                .unwrap_or(false);
            if !hide_window {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.show();
                }
            }
            let handle = app.handle().clone();
            let hub = capture::CaptureHub::new(handle.clone());
            let audio = audio::AudioHub::new();
            let engine = engine::EngineManager::new(handle.clone(), hub.clone(), audio.clone());
            app.manage(AppState { hub, audio, engine });
            util::log_line("app", &format!("Livecore Studio V{} iniciado (Tauri/WebKitGTK + motor nativo)", env!("CARGO_PKG_VERSION")));
            // Avisa a UI (que pode ainda estar carregando) que o backend nativo está pronto.
            let _ = handle.emit("backend-ready", serde_json::json!({"version": env!("CARGO_PKG_VERSION")}));
            Ok(())
        })
        .on_window_event(|window, event| {
            if window.label() != "main" {
                return;
            }
            match event {
                // Sem foco (ex.: jogo em primeiro plano): captura em ~1 fps sem decodificar
                // RGBA; sessões ativas ignoram isso (o motor pede taxa cheia).
                tauri::WindowEvent::Focused(focused) => {
                    if let Some(st) = window.try_state::<AppState>() {
                        st.hub.set_window_focused(*focused);
                        if !window.is_minimized().unwrap_or(false) {
                            st.hub.set_window_visible(true);
                        }
                    }
                }
                tauri::WindowEvent::Resized(_) => {
                    if let Some(st) = window.try_state::<AppState>() {
                        let visible = !window.is_minimized().unwrap_or(false);
                        st.hub.set_window_visible(visible);
                    }
                }
                tauri::WindowEvent::Destroyed => {
                    if let Some(st) = window.try_state::<AppState>() {
                        st.engine.shutdown();
                        st.hub.shutdown();
                        st.audio.shutdown();
                    }
                }
                _ => {}
            }
        })
        .invoke_handler(tauri::generate_handler![
            cmd::app_info,
            cmd::settings_load,
            cmd::settings_save,
            cmd::presets_save,
            cmd::dialog_export_preset,
            cmd::dialog_import_preset,
            cmd::dialog_pick_dir,
            cmd::shell_open_external,
            cmd::shell_open_dir,
            cmd::app_quit,
            cmd::diag_log,
            cmd::hardware_detect,
            cmd::capture_displays,
            cmd::capture_helper_sources,
            cmd::capture_helper_acquire,
            cmd::capture_helper_release,
            cmd::capture_helper_preview_stop,
            cmd::capture_helper_status,
            cmd::capture_frame,
            cmd::webcam_preview_frame,
            cmd::engine_start,
            cmd::engine_stop,
            cmd::engine_pause,
            cmd::engine_update_scene,
            cmd::engine_status,
            cmd::audio_update,
            cmd::audio_devices,
            cmd::peek_open,
            cmd::peek_close,
            cmd::debug_emit,
        ]);

    let app = match builder.build(tauri::generate_context!()) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("erro ao construir o aplicativo Tauri: {}", e);
            std::process::exit(1);
        }
    };
    app.run(|app_handle, event| {
        if let tauri::RunEvent::Exit = event {
            if let Some(st) = app_handle.try_state::<AppState>() {
                st.engine.shutdown();
                st.hub.shutdown();
                st.audio.shutdown();
            }
        }
    });
}
