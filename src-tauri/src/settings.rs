// Livecore Studio V1.2 — persistência (mesmos caminhos do V1.1 para transição sem perda).

use crate::util;
use serde_json::{json, Value};
use std::fs;
use std::path::PathBuf;

pub fn settings_file() -> PathBuf {
    util::config_dir().join("settings.json")
}

pub fn presets_file() -> PathBuf {
    util::config_dir().join("audio-presets.json")
}

pub fn load_settings() -> Value {
    match fs::read_to_string(settings_file()) {
        Ok(txt) => serde_json::from_str::<Value>(&txt).unwrap_or_else(|_| json!({})),
        Err(_) => json!({}),
    }
}

/// Mescla rasa (equivalente ao `{...loadSettings(), ...patch}` do V1.1).
pub fn save_settings(patch: &Value) -> Value {
    let mut next = load_settings();
    if let (Some(dst), Some(src)) = (next.as_object_mut(), patch.as_object()) {
        for (k, v) in src {
            dst.insert(k.clone(), v.clone());
        }
    }
    let path = settings_file();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(txt) = serde_json::to_string_pretty(&next) {
        if let Err(e) = fs::write(&path, txt) {
            eprintln!("[settings] falha ao salvar: {}", e);
        }
    }
    next
}

pub fn save_presets(store: &Value) -> Result<String, String> {
    let path = presets_file();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let txt = serde_json::to_string_pretty(store).map_err(|e| e.to_string())?;
    fs::write(&path, txt).map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().to_string())
}
