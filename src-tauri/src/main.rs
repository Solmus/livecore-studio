// Livecore Studio V1.2 — ponto de entrada do binário Tauri (Rust + FFmpeg).
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

fn main() {
    livecore_studio_lib::run();
}
