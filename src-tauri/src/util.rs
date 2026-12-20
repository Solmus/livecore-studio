// Livecore Studio V1.2 — utilidades comuns (sem dependências de UI).

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

pub fn home_dir() -> PathBuf {
    std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/tmp"))
}

pub fn expand_home(p: &str) -> PathBuf {
    let s = p.trim();
    if s == "~" {
        return home_dir();
    }
    if let Some(rest) = s.strip_prefix("~/") {
        return home_dir().join(rest);
    }
    PathBuf::from(s)
}

fn xdg_dir(var: &str, fallback: &str) -> PathBuf {
    match std::env::var(var) {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
        _ => home_dir().join(fallback),
    }
}

/// Mesmo diretório usado pelo Electron (`app.getPath('userData')` em Linux = ~/.config/livecore-studio).
pub fn config_dir() -> PathBuf {
    xdg_dir("XDG_CONFIG_HOME", ".config").join("livecore-studio")
}

pub fn cache_dir() -> PathBuf {
    xdg_dir("XDG_CACHE_HOME", ".cache").join("livecore-studio")
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// (ano, mês 1-12, dia, hora, minuto, segundo) no fuso local.
pub fn local_time_parts() -> (i32, i32, i32, i32, i32, i32) {
    unsafe {
        let t = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        (
            tm.tm_year + 1900,
            tm.tm_mon + 1,
            tm.tm_mday,
            tm.tm_hour,
            tm.tm_min,
            tm.tm_sec,
        )
    }
}

pub fn timestamp() -> String {
    let (y, mo, d, h, mi, s) = local_time_parts();
    format!("{:04}-{:02}-{:02}_{:02}-{:02}-{:02}", y, mo, d, h, mi, s)
}

pub fn find_ffmpeg() -> String {
    if let Ok(v) = std::env::var("LIVECORE_FFMPEG") {
        if !v.trim().is_empty() && Path::new(v.trim()).exists() {
            return v.trim().to_string();
        }
    }
    for c in ["/usr/bin/ffmpeg", "/usr/local/bin/ffmpeg", "/snap/bin/ffmpeg"] {
        if Path::new(c).exists() {
            return c.to_string();
        }
    }
    "ffmpeg".to_string()
}

/// Procura um executável no PATH. Retorna o caminho absoluto quando encontrado.
pub fn find_program(name: &str) -> Option<String> {
    if name.contains('/') {
        return if Path::new(name).exists() { Some(name.to_string()) } else { None };
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let cand = dir.join(name);
        if cand.is_file() {
            return Some(cand.to_string_lossy().to_string());
        }
    }
    None
}

fn parse_xdg_user_dir(content: &str, key: &str) -> Option<PathBuf> {
    for line in content.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix(key) {
            if let Some(rest) = rest.strip_prefix('=') {
                let v = rest.trim().trim_matches('"');
                if let Some(p) = v.strip_prefix("$HOME/") {
                    return Some(home_dir().join(p));
                }
                if v == "$HOME" {
                    return Some(home_dir());
                }
                if v.starts_with('/') {
                    return Some(PathBuf::from(v));
                }
            }
        }
    }
    None
}

pub fn xdg_videos_dir() -> PathBuf {
    let cfg = config_home_raw().join("user-dirs.dirs");
    if let Ok(content) = fs::read_to_string(&cfg) {
        if let Some(p) = parse_xdg_user_dir(&content, "XDG_VIDEOS_DIR") {
            return p;
        }
    }
    let pt = home_dir().join("Vídeos");
    if pt.is_dir() {
        return pt;
    }
    let en = home_dir().join("Videos");
    if en.is_dir() {
        return en;
    }
    home_dir().join("Vídeos")
}

fn config_home_raw() -> PathBuf {
    match std::env::var("XDG_CONFIG_HOME") {
        Ok(v) if !v.trim().is_empty() => PathBuf::from(v),
        _ => home_dir().join(".config"),
    }
}

pub fn default_recording_dir() -> PathBuf {
    xdg_videos_dir().join("Livecore")
}

pub fn resolve_record_dir(dir: Option<&str>) -> PathBuf {
    if let Some(d) = dir {
        let d = d.trim();
        if !d.is_empty() {
            let expanded = expand_home(d);
            if fs::create_dir_all(&expanded).is_ok() {
                return expanded;
            }
        }
    }
    let fallback = default_recording_dir();
    if fs::create_dir_all(&fallback).is_ok() {
        return fallback;
    }
    cache_dir()
}

pub fn clamp_u32(v: i64, min: i64, max: i64) -> u32 {
    v.clamp(min, max) as u32
}

pub fn fnv1a(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub fn sanitize_filename(name: &str) -> String {
    let base = name.rsplit('/').next().unwrap_or(name);
    base.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_' { c } else { '_' })
        .collect::<String>()
        .trim_matches('.')
        .chars()
        .take(80)
        .collect()
}

static LOG_LOCK: Mutex<()> = Mutex::new(());

pub fn log_path() -> PathBuf {
    if let Ok(p) = std::env::var("LIVECORE_LOG") {
        if !p.trim().is_empty() {
            return PathBuf::from(p.trim());
        }
    }
    cache_dir().join("livecore-v1.2.log")
}

/// Log de diagnóstico em arquivo + stderr (não usar em caminho de frame; só eventos).
pub fn log_line(tag: &str, msg: &str) {
    let line = format!("[{}] [{}] {}\n", timestamp(), tag, msg);
    let _g = LOG_LOCK.lock();
    let path = log_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(&path) {
        let _ = f.write_all(line.as_bytes());
    }
    eprint!("{}", line);
}
