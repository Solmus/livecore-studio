//! Janela "Configuração de Áudio": Dispositivos, MIDI, Drivers e Efeitos (DSP).
//!
//! A detecção usa ferramentas reais do sistema (pactl/PipeWire/ALSA e o
//! sequenciador MIDI do kernel) com fallbacks locais. A aba Efeitos conversa
//! com a engine DSP em tempo real (`audio.rs`) por átomos lock-free; nenhum
//! callback de áudio toca na UI e a UI apenas lê snapshots de medidores.

use super::*;

const ACTIVO_LABEL: &str = "Ativo";
const DISPONIVEL_LABEL: &str = "Disponível";

#[derive(Clone, Debug)]
struct AudioDevice {
    id: String,
    label: String,
}

#[derive(Clone, Debug)]
struct MidiDevice {
    name: String,
    manufacturer: String,
    status: String,
    sync: bool,
    automate: String,
    kind: String,
    last_mapping: String,
}

#[derive(Clone, Debug)]
struct DriverInfo {
    name: String,
    version: String,
    status: String,
    kind: String,
}

#[derive(Clone)]
struct AbSlot {
    ch: usize,
    fx: usize,
    params: Vec<f32>,
    bypass: bool,
}

struct AudioDraft {
    cfg: AudioSettings,
    devices: Vec<AudioDevice>,
    output_devices: Vec<AudioDevice>,
    midi_devices: Vec<MidiDevice>,
    drivers: Vec<DriverInfo>,
    midi_status: String,
    driver_query: String,
}

#[derive(Clone)]
struct AudioDialogState {
    ui: Ui,
    window: gtk::Window,
    draft: Rc<RefCell<AudioDraft>>,
    updating: Rc<Cell<bool>>,
    alive: Rc<Cell<bool>>,
    lang_pt: bool,
    engine: audio::EngineHandle,
    status: gtk::Label,

    input_dd: gtk::DropDown,
    output_dd: gtk::DropDown,
    device_note: gtk::Label,
    output_note: gtk::Label,
    mode_dd: gtk::DropDown,
    lossy_dd: gtk::DropDown,
    lossless_dd: gtk::DropDown,
    channels_dd: gtk::DropDown,
    sr_adj: gtk::Adjustment,
    sr_scale: gtk::Scale,
    sr_spin: gtk::SpinButton,
    bit_depth_dd: gtk::DropDown,
    latency_dd: gtk::DropDown,
    bitrate_dd: gtk::DropDown,
    buffer_dd: gtk::DropDown,
    av_audio_adj: gtk::Adjustment,
    av_audio_spin: gtk::SpinButton,
    av_video_adj: gtk::Adjustment,
    av_video_spin: gtk::SpinButton,
    sum_device: gtk::Label,
    sum_output: gtk::Label,
    sum_format: gtk::Label,
    sum_quality: gtk::Label,
    sum_latency: gtk::Label,
    sum_sync: gtk::Label,
    sum_backend: gtk::Label,

    midi_backend_dd: gtk::DropDown,
    midi_status_lbl: gtk::Label,
    midi_list: gtk::Box,

    driver_backend_dd: gtk::DropDown,
    driver_search: gtk::Entry,
    driver_status_lbl: gtk::Label,
    driver_list: gtk::Box,

    fx_channel_dd: gtk::DropDown,
    fx_channel: Rc<Cell<usize>>,
    selected_fx: Rc<Cell<usize>>,
    fx_list: gtk::Box,
    fx_editor: gtk::Box,
    fx_meters: gtk::DrawingArea,
    meter_peak_lbl: gtk::Label,
    meter_rms_lbl: gtk::Label,
    meter_gr_lbl: gtk::Label,
    engine_status_lbl: gtk::Label,
    fx_message: gtk::Label,
    ab_a: Rc<RefCell<Option<AbSlot>>>,
    ab_b: Rc<RefCell<Option<AbSlot>>>,
}

// ---------------------------------------------------------------------------
// Detecção real de dispositivos / MIDI / drivers (com timeouts curtos)
// ---------------------------------------------------------------------------

fn run_audio_cmd(program: &str, args: &[&str]) -> Option<String> {
    let out = std::process::Command::new("timeout")
        .arg("2s")
        .arg(program)
        .args(args)
        .env("LC_ALL", "C")
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(String::from_utf8_lossy(&out.stdout).to_string())
}

fn first_version(text: &str) -> Option<String> {
    for tok in text.split(|c: char| !(c.is_ascii_digit() || c == '.')) {
        let t = tok.trim_matches('.');
        if t.contains('.') && t.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false) {
            return Some(t.to_string());
        }
    }
    None
}

fn parse_pactl_list(text: &str, sources: bool) -> Vec<AudioDevice> {
    let mut devices: Vec<AudioDevice> = Vec::new();
    let mut name = String::new();
    let mut desc = String::new();
    let mut is_monitor = false;

    let flush = |name: &mut String, desc: &mut String, is_monitor: &mut bool, devices: &mut Vec<AudioDevice>| {
        if !name.is_empty() && !(sources && (*is_monitor || name.ends_with(".monitor"))) {
            let clean_name = name.clone();
            let label = if desc.trim().is_empty() { pretty_pactl_name(&clean_name) } else { desc.trim().to_string() };
            let label = if sources && !label.starts_with("Entrada:") {
                format!("Entrada: {}", label)
            } else {
                label
            };
            if clean_name != "default" && !devices.iter().any(|d| d.id == clean_name) {
                devices.push(AudioDevice { id: clean_name, label });
            }
        }
        name.clear();
        desc.clear();
        *is_monitor = false;
    };

    for line in text.lines() {
        let t = line.trim();
        if t.is_empty() || t.starts_with("Source #") || t.starts_with("Sink #") {
            flush(&mut name, &mut desc, &mut is_monitor, &mut devices);
            continue;
        }
        if let Some((k, v)) = t.split_once(':') {
            match k.trim() {
                "Name" => name = v.trim().to_string(),
                "Description" => desc = v.trim().to_string(),
                "Monitor of Sink" => is_monitor = v.trim() != "n/a",
                _ => {}
            }
        }
    }
    flush(&mut name, &mut desc, &mut is_monitor, &mut devices);
    devices
}

fn pretty_pactl_name(name: &str) -> String {
    let s = name
        .trim_start_matches("alsa_input.")
        .trim_start_matches("alsa_output.");
    let first = s.split('.').next().unwrap_or(s);
    first.replace('_', " ")
}

fn parse_pactl_short(text: &str, sources: bool) -> Vec<AudioDevice> {
    let mut devices = Vec::new();
    for line in text.lines() {
        let mut parts = line.split('\t');
        let _idx = parts.next();
        let Some(name) = parts.next().map(str::trim).filter(|s| !s.is_empty()) else { continue; };
        if name == "default" || (sources && name.ends_with(".monitor")) {
            continue;
        }
        if devices.iter().any(|d: &AudioDevice| d.id == name) {
            continue;
        }
        let label = pretty_pactl_name(name);
        let label = if sources { format!("Entrada: {}", label) } else { label };
        devices.push(AudioDevice { id: name.to_string(), label });
    }
    devices
}

fn parse_alsa_cards(text: &str, sources: bool) -> Vec<AudioDevice> {
    let mut devices = Vec::new();
    for line in text.lines() {
        let toks: Vec<&str> = line.split_whitespace().collect();
        let mut card: Option<u32> = None;
        let mut dev: Option<u32> = None;
        for i in 0..toks.len() {
            if toks[i] == "card" {
                card = toks.get(i + 1).and_then(|x| x.trim_end_matches(':').parse().ok());
            } else if toks[i] == "device" {
                dev = toks.get(i + 1).and_then(|x| x.trim_end_matches(':').parse().ok());
            }
        }
        if let (Some(c), Some(d)) = (card, dev) {
            let desc = line
                .split('[')
                .nth(1)
                .and_then(|x| x.split(']').next())
                .unwrap_or("Dispositivo ALSA")
                .trim()
                .to_string();
            let id = format!("plughw:{},{}", c, d);
            let label = if sources { format!("Entrada: {} (ALSA)", desc) } else { format!("{} (ALSA)", desc) };
            if !devices.iter().any(|x: &AudioDevice| x.id == id) {
                devices.push(AudioDevice { id, label });
            }
        }
    }
    devices
}

fn detect_audio_devices() -> (Vec<AudioDevice>, Vec<AudioDevice>) {
    let mut inputs = vec![AudioDevice { id: "default".into(), label: "Microfone Padrão do Sistema".into() }];
    let mut outputs = vec![AudioDevice { id: "default".into(), label: "Padrão do sistema".into() }];

    if let Some(txt) = run_audio_cmd("pactl", &["list", "sources"]) {
        for d in parse_pactl_list(&txt, true) {
            if !inputs.iter().any(|x| x.id == d.id) {
                inputs.push(d);
            }
        }
    }
    if inputs.len() == 1 {
        if let Some(txt) = run_audio_cmd("pactl", &["list", "short", "sources"]) {
            for d in parse_pactl_short(&txt, true) {
                if !inputs.iter().any(|x| x.id == d.id) {
                    inputs.push(d);
                }
            }
        }
    }
    if inputs.len() == 1 {
        if let Some(txt) = run_audio_cmd("arecord", &["-l"]) {
            for d in parse_alsa_cards(&txt, true) {
                if !inputs.iter().any(|x| x.id == d.id) {
                    inputs.push(d);
                }
            }
        }
    }

    if let Some(txt) = run_audio_cmd("pactl", &["list", "sinks"]) {
        for d in parse_pactl_list(&txt, false) {
            if !outputs.iter().any(|x| x.id == d.id) {
                outputs.push(d);
            }
        }
    }
    if outputs.len() == 1 {
        if let Some(txt) = run_audio_cmd("pactl", &["list", "short", "sinks"]) {
            for d in parse_pactl_short(&txt, false) {
                if !outputs.iter().any(|x| x.id == d.id) {
                    outputs.push(d);
                }
            }
        }
    }
    if outputs.len() == 1 {
        if let Some(txt) = run_audio_cmd("aplay", &["-l"]) {
            for d in parse_alsa_cards(&txt, false) {
                if !outputs.iter().any(|x| x.id == d.id) {
                    outputs.push(d);
                }
            }
        }
    }
    (inputs, outputs)
}

fn between_quotes(s: &str) -> Option<String> {
    let start = s.find('"')?;
    let rest = &s[start + 1..];
    let end = rest.find('"')?;
    Some(rest[..end].trim().to_string())
}

fn midi_fallback(lang_pt: bool) -> (Vec<MidiDevice>, String) {
    let devices = vec![
        MidiDevice {
            name: if lang_pt { "Entrada: Teclado MIDI USB (Genérico)".into() } else { "Input: USB MIDI Keyboard (Generic)".into() },
            manufacturer: if lang_pt { "Genérico".into() } else { "Generic".into() },
            status: if lang_pt { "Conectado".into() } else { "Connected".into() },
            sync: true,
            automate: "auto".into(),
            kind: "input".into(),
            last_mapping: String::new(),
        },
        MidiDevice {
            name: if lang_pt { "Entrada: Controlador Pad 8x8".into() } else { "Input: Pad Controller 8x8".into() },
            manufacturer: if lang_pt { "Genérico".into() } else { "Generic".into() },
            status: if lang_pt { "Detectado".into() } else { "Detected".into() },
            sync: false,
            automate: "off".into(),
            kind: "input".into(),
            last_mapping: String::new(),
        },
    ];
    let status = if lang_pt {
        "Nenhum dispositivo MIDI real detectado — exibindo exemplos locais".to_string()
    } else {
        "No real MIDI device detected — showing local examples".to_string()
    };
    (devices, status)
}

fn detect_midi_devices(lang_pt: bool) -> (Vec<MidiDevice>, String) {
    struct RawClient {
        name: String,
        port: Option<String>,
        connected: bool,
    }
    let mut raw: Vec<RawClient> = Vec::new();
    if let Ok(text) = fs::read_to_string("/proc/asound/seq/clients") {
        let mut cur: Option<RawClient> = None;
        for line in text.lines() {
            let t = line.trim_start();
            if t.starts_with("Client") {
                if let Some(c) = cur.take() {
                    raw.push(c);
                }
                let name = between_quotes(t).unwrap_or_default();
                cur = Some(RawClient { name, port: None, connected: false });
            } else if let Some(c) = cur.as_mut() {
                if t.starts_with("Port") && c.port.is_none() {
                    let pname = between_quotes(t).unwrap_or_else(|| "Porta".into());
                    c.port = Some(pname.trim().to_string());
                } else if t.starts_with("Connecting To:") || t.starts_with("Connected From:") {
                    let v = t.split_once(':').map(|x| x.1.trim()).unwrap_or("");
                    if !v.is_empty() && v != "n/a" && v != "none" {
                        c.connected = true;
                    }
                }
            }
        }
        if let Some(c) = cur.take() {
            raw.push(c);
        }
    }

    let mut devices: Vec<MidiDevice> = Vec::new();
    for c in raw {
        if c.name.is_empty() || c.name == "System" || c.name.starts_with("PipeWire-") {
            continue;
        }
        let Some(port) = c.port else { continue; };
        let label = if lang_pt {
            format!("Entrada: {} ({})", c.name, port)
        } else {
            format!("Input: {} ({})", c.name, port)
        };
        devices.push(MidiDevice {
            name: label,
            manufacturer: "ALSA Sequencer".into(),
            status: if c.connected {
                if lang_pt { "Conectado".into() } else { "Connected".into() }
            } else {
                if lang_pt { "Detectado".into() } else { "Detected".into() }
            },
            sync: false,
            automate: "off".into(),
            kind: "input".into(),
            last_mapping: String::new(),
        });
    }

    if devices.is_empty() {
        midi_fallback(lang_pt)
    } else {
        let status = if lang_pt {
            format!("{} dispositivo(s) MIDI encontrado(s)", devices.len())
        } else {
            format!("{} MIDI device(s) found", devices.len())
        };
        (devices, status)
    }
}

fn detect_drivers() -> Vec<DriverInfo> {
    let mut drivers: Vec<DriverInfo> = Vec::new();

    let mut server_name = String::new();
    let mut server_version = String::new();
    if let Some(info) = run_audio_cmd("pactl", &["info"]) {
        for line in info.lines() {
            if let Some((k, v)) = line.split_once(':') {
                match k.trim() {
                    "Server Name" => server_name = v.trim().to_string(),
                    "Server Version" => server_version = v.trim().to_string(),
                    _ => {}
                }
            }
        }
    }
    let server_low = server_name.to_lowercase();

    let pw_bin = run_audio_cmd("pipewire", &["--version"]);
    let pw_ver = pw_bin.as_deref().and_then(first_version);
    if pw_ver.is_some() || server_low.contains("pipewire") {
        drivers.push(DriverInfo {
            name: "PipeWire".into(),
            version: pw_ver
                .or_else(|| if server_version.is_empty() { None } else { Some(server_version.clone()) })
                .unwrap_or_else(|| "n/d".into()),
            status: if server_low.contains("pipewire") { ACTIVO_LABEL.into() } else { DISPONIVEL_LABEL.into() },
            kind: "Sistema".into(),
        });
    }

    let pa_bin = run_audio_cmd("sh", &["-c", "command -v pulseaudio"]);
    if pa_bin.map(|s| !s.trim().is_empty()).unwrap_or(false) || server_low.contains("pulseaudio") {
        let pa_ver = run_audio_cmd("pulseaudio", &["--version"]).as_deref().and_then(first_version);
        drivers.push(DriverInfo {
            name: "PulseAudio".into(),
            version: pa_ver
                .or_else(|| if server_low.contains("pulseaudio") && !server_version.is_empty() { Some(server_version.clone()) } else { None })
                .unwrap_or_else(|| "n/d".into()),
            status: if server_low.contains("pulseaudio") && !server_low.contains("pipewire") {
                ACTIVO_LABEL.into()
            } else {
                DISPONIVEL_LABEL.into()
            },
            kind: "Compatibilidade".into(),
        });
    }

    if let Ok(alsa) = fs::read_to_string("/proc/asound/version") {
        drivers.push(DriverInfo {
            name: "ALSA".into(),
            version: first_version(&alsa).unwrap_or_else(|| "n/d".into()),
            status: DISPONIVEL_LABEL.into(),
            kind: "Kernel".into(),
        });
    } else if std::path::Path::new("/proc/asound").exists() {
        drivers.push(DriverInfo {
            name: "ALSA".into(),
            version: "n/d".into(),
            status: DISPONIVEL_LABEL.into(),
            kind: "Kernel".into(),
        });
    }

    let jack = run_audio_cmd("sh", &["-c", "command -v jackd || command -v jack_lsp"]);
    if jack.map(|s| !s.trim().is_empty()).unwrap_or(false) {
        let ver = run_audio_cmd("sh", &["-c", "jackd --version 2>&1 || jack_lsp --version 2>&1"])
            .as_deref()
            .and_then(first_version)
            .unwrap_or_else(|| "n/d".into());
        drivers.push(DriverInfo {
            name: "JACK".into(),
            version: ver,
            status: DISPONIVEL_LABEL.into(),
            kind: "Profissional".into(),
        });
    }

    if drivers.is_empty() {
        drivers.push(DriverInfo {
            name: "ALSA".into(),
            version: "n/d".into(),
            status: DISPONIVEL_LABEL.into(),
            kind: "Kernel".into(),
        });
    }
    drivers
}

// ---------------------------------------------------------------------------
// Helpers de UI
// ---------------------------------------------------------------------------

fn clear_box(b: &gtk::Box) {
    while let Some(c) = b.first_child() {
        b.remove(&c);
    }
}

fn t(st: &AudioDialogState, pt: &'static str, en: &'static str) -> &'static str {
    if st.lang_pt { pt } else { en }
}

fn selected_idx(dd: &gtk::DropDown, len: usize) -> usize {
    if len == 0 { 0 } else { (dd.selected() as usize).min(len - 1) }
}

fn double_click_reset<W: IsA<gtk::Widget>>(w: &W, adj: &gtk::Adjustment, default: f64) {
    let adj = adj.clone();
    let g = gtk::GestureClick::new();
    g.set_button(1);
    g.connect_pressed(move |_, n_press, _, _| {
        if n_press == 2 {
            adj.set_value(default);
        }
    });
    w.add_controller(g);
}

fn field_box(label_w: gtk::Label, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let f = boxed(V, 3, "audio-field");
    label_w.set_xalign(0.0);
    if !label_w.has_css_class("live-field-label") {
        label_w.add_css_class("live-field-label");
    }
    f.append(&label_w);
    f.append(control);
    f
}

fn kv_row(key_w: gtk::Label, value: &gtk::Label) -> gtk::Box {
    let row = boxed(H, 8, "audio-kv");
    key_w.set_xalign(0.0);
    key_w.set_size_request(170, -1);
    key_w.add_css_class("audio-kv-key");
    value.set_xalign(0.0);
    value.set_hexpand(true);
    value.set_wrap(true);
    row.append(&key_w);
    row.append(value);
    row
}

// ---------------------------------------------------------------------------
// Aba Dispositivos
// ---------------------------------------------------------------------------

fn update_summary(st: &AudioDialogState) {
    let d = st.draft.borrow();
    let cfg = &d.cfg;
    let dev = d.devices.iter().find(|x| x.id == cfg.selected_device_id).or_else(|| d.devices.first());
    let out = d.output_devices.iter().find(|x| x.id == cfg.selected_output_id).or_else(|| d.output_devices.first());
    let fmt = if cfg.mode == "lossless" { &cfg.lossless_format } else { &cfg.lossy_format };
    let mode = if cfg.mode == "lossless" {
        if st.lang_pt { "Lossless" } else { "Lossless" }
    } else {
        "Lossy"
    };
    let channel_txt = if cfg.channels == 1 {
        if st.lang_pt { "Mono" } else { "Mono" }
    } else if st.lang_pt {
        "Estéreo"
    } else {
        "Stereo"
    };
    st.sum_device.set_text(dev.map(|x| x.label.as_str()).unwrap_or(if st.lang_pt { "Padrão do sistema" } else { "System default" }));
    st.sum_output.set_text(out.map(|x| x.label.as_str()).unwrap_or(if st.lang_pt { "Padrão do sistema" } else { "System default" }));
    st.sum_format.set_text(&format!("{} • {}", mode, fmt));
    st.sum_quality.set_text(&format!("{} Hz • {} • {} kbps • {}", cfg.sample_rate, cfg.bit_depth, cfg.bitrate, channel_txt));
    st.sum_latency.set_text(&format!("{} • {} samples", cfg.latency, cfg.buffer));
    st.sum_sync.set_text(&format!(
        "Áudio {:+.0} ms • Vídeo {:+.0} ms",
        cfg.av_sync_audio_ms, cfg.av_sync_video_ms
    ));
    st.sum_backend.set_text(&format!("{} • {}", cfg.midi_backend, cfg.driver_backend));
}

fn update_device_notes(st: &AudioDialogState) {
    let d = st.draft.borrow();
    let extra_in = d.devices.iter().filter(|x| x.id != "default").count();
    let extra_out = d.output_devices.iter().filter(|x| x.id != "default").count();
    if extra_in > 0 {
        st.device_note.set_text(&if st.lang_pt {
            format!("{} entrada(s) de áudio real(is) detectada(s) pelo sistema (PulseAudio/PipeWire/ALSA).", extra_in)
        } else {
            format!("{} real audio input(s) detected by the system (PulseAudio/PipeWire/ALSA).", extra_in)
        });
    } else {
        st.device_note.set_text(if st.lang_pt {
            "Nenhuma entrada adicional detectada — usando o microfone padrão do sistema."
        } else {
            "No extra input detected — using the system default microphone."
        });
    }
    if extra_out > 0 {
        st.output_note.set_text(&if st.lang_pt {
            format!(
                "{} saída(s) detectada(s) + padrão do sistema. Usada pelo monitoramento e pelo botão Monitorar; \"Padrão do sistema\" acompanha a saída padrão do Linux.",
                extra_out
            )
        } else {
            format!(
                "{} output(s) detected + system default. Used by monitoring and the Monitor button; \"System default\" follows the Linux default sink.",
                extra_out
            )
        });
    } else {
        st.output_note.set_text(if st.lang_pt {
            "Nenhuma saída adicional detectada — usando o padrão do sistema."
        } else {
            "No extra output detected — using the system default."
        });
    }
}

fn sync_devices_widgets(st: &AudioDialogState) {
    let (devs, outs, cfg) = {
        let d = st.draft.borrow();
        (d.devices.clone(), d.output_devices.clone(), d.cfg.clone())
    };
    st.updating.set(true);
    let in_labels: Vec<String> = devs.iter().map(|x| x.label.clone()).collect();
    let in_sel = devs.iter().position(|x| x.id == cfg.selected_device_id).unwrap_or(0) as u32;
    set_dropdown_items(&st.input_dd, &in_labels, in_sel);

    let out_labels: Vec<String> = outs.iter().map(|x| x.label.clone()).collect();
    let out_sel = outs.iter().position(|x| x.id == cfg.selected_output_id).unwrap_or(0) as u32;
    set_dropdown_items(&st.output_dd, &out_labels, out_sel);

    set_dropdown_items(
        &st.mode_dd,
        &[
            if st.lang_pt { "Comprimido com perdas (Lossy)".to_string() } else { "Lossy compressed".to_string() },
            if st.lang_pt { "Comprimido sem perdas (Lossless)".to_string() } else { "Lossless compressed".to_string() },
        ],
        if cfg.mode == "lossless" { 1 } else { 0 },
    );
    let lossy_items: Vec<String> = AUDIO_LOSSY_FORMATS.iter().map(|s| s.to_string()).collect();
    let lossy_sel = AUDIO_LOSSY_FORMATS.iter().position(|s| *s == cfg.lossy_format).unwrap_or(0) as u32;
    set_dropdown_items(&st.lossy_dd, &lossy_items, lossy_sel);
    let lossless_items: Vec<String> = AUDIO_LOSSLESS_FORMATS.iter().map(|s| s.to_string()).collect();
    let lossless_sel = AUDIO_LOSSLESS_FORMATS.iter().position(|s| *s == cfg.lossless_format).unwrap_or(0) as u32;
    set_dropdown_items(&st.lossless_dd, &lossless_items, lossless_sel);
    set_dropdown_items(
        &st.channels_dd,
        &[
            if st.lang_pt { "Mono (1.0)".to_string() } else { "Mono (1.0)".to_string() },
            if st.lang_pt { "Estéreo (2.0)".to_string() } else { "Stereo (2.0)".to_string() },
        ],
        if cfg.channels == 1 { 0 } else { 1 },
    );
    let depth_items: Vec<String> = AUDIO_BIT_DEPTH_OPTIONS.iter().map(|s| s.to_string()).collect();
    let depth_sel = AUDIO_BIT_DEPTH_OPTIONS.iter().position(|s| *s == cfg.bit_depth).unwrap_or(2) as u32;
    set_dropdown_items(&st.bit_depth_dd, &depth_items, depth_sel);
    let lat_items: Vec<String> = AUDIO_LATENCY_OPTIONS.iter().map(|s| s.to_string()).collect();
    let lat_sel = AUDIO_LATENCY_OPTIONS.iter().position(|s| *s == cfg.latency).unwrap_or(2) as u32;
    set_dropdown_items(&st.latency_dd, &lat_items, lat_sel);
    let br_items: Vec<String> = AUDIO_BITRATE_OPTIONS.iter().map(|b| format!("{} kbps", b)).collect();
    let br_sel = AUDIO_BITRATE_OPTIONS.iter().position(|b| *b == cfg.bitrate).unwrap_or(6) as u32;
    set_dropdown_items(&st.bitrate_dd, &br_items, br_sel);
    let buf_items: Vec<String> = AUDIO_BUFFER_OPTIONS.iter().map(|b| format!("{} samples", b)).collect();
    let buf_sel = AUDIO_BUFFER_OPTIONS.iter().position(|b| *b == cfg.buffer).unwrap_or(4) as u32;
    set_dropdown_items(&st.buffer_dd, &buf_items, buf_sel);

    let sr_idx = option_index(&AUDIO_SAMPLE_RATE_OPTIONS, cfg.sample_rate as f64) as f64;
    if (st.sr_adj.value() - sr_idx).abs() > 0.5 {
        st.sr_adj.set_value(sr_idx);
    }
    if (st.av_audio_adj.value() - cfg.av_sync_audio_ms as f64).abs() > 0.5 {
        st.av_audio_adj.set_value(cfg.av_sync_audio_ms as f64);
    }
    if (st.av_video_adj.value() - cfg.av_sync_video_ms as f64).abs() > 0.5 {
        st.av_video_adj.set_value(cfg.av_sync_video_ms as f64);
    }
    st.updating.set(false);
    update_device_notes(st);
    update_summary(st);
}

fn scan_devices_now(st: &AudioDialogState) {
    let (inputs, outputs) = detect_audio_devices();
    {
        let mut d = st.draft.borrow_mut();
        d.devices = inputs;
        d.output_devices = outputs;
        if !d.devices.iter().any(|x| x.id == d.cfg.selected_device_id) {
            d.cfg.selected_device_id = d.devices.first().map(|x| x.id.clone()).unwrap_or_else(|| "default".into());
        }
        if !d.output_devices.iter().any(|x| x.id == d.cfg.selected_output_id) {
            d.cfg.selected_output_id = d.output_devices.first().map(|x| x.id.clone()).unwrap_or_else(|| "default".into());
        }
        let n_in = d.devices.len();
        let n_out = d.output_devices.len();
        st.status.set_text(&if st.lang_pt {
            format!("Dispositivos atualizados: {} entrada(s) e {} saída(s).", n_in, n_out)
        } else {
            format!("Devices updated: {} input(s) and {} output(s).", n_in, n_out)
        });
    }
    sync_devices_widgets(st);
}

fn build_devices_page(st: &AudioDialogState) -> gtk::ScrolledWindow {
    let ui = &st.ui;
    let page = gtk::ScrolledWindow::builder().vexpand(true).hexpand(true).build();
    let content = boxed(V, 10, "audio-page");
    content.set_margin_top(8);
    content.set_margin_bottom(8);
    content.set_margin_start(8);
    content.set_margin_end(8);

    content.append(&tr_label(ui, "Dispositivo de Áudio", "Audio Device", "audio-section-title"));
    st.input_dd.set_hexpand(true);
    let scan_in = tr_button(ui, "Escanear", "Scan", "audio-small-btn");
    let in_row = boxed(H, 8, "");
    in_row.append(&st.input_dd);
    in_row.append(&scan_in);
    let in_field = boxed(V, 4, "audio-field");
    in_field.append(&tr_label(ui, "Microfone / Entrada de áudio", "Microphone / Audio input", "live-field-label"));
    in_field.append(&in_row);
    st.device_note.set_wrap(true);
    st.device_note.add_css_class("audio-note");
    in_field.append(&st.device_note);
    content.append(&in_field);

    content.append(&tr_label(ui, "Saída de Áudio (Monitoramento)", "Audio Output (Monitoring)", "audio-section-title"));
    st.output_dd.set_hexpand(true);
    let scan_out = tr_button(ui, "Escanear", "Scan", "audio-small-btn");
    let out_row = boxed(H, 8, "");
    out_row.append(&st.output_dd);
    out_row.append(&scan_out);
    let out_field = boxed(V, 4, "audio-field");
    out_field.append(&tr_label(
        ui,
        "Dispositivo de saída (headset, caixas de som, Bluetooth...)",
        "Output device (headset, speakers, Bluetooth...)",
        "live-field-label",
    ));
    out_field.append(&out_row);
    st.output_note.set_wrap(true);
    st.output_note.add_css_class("audio-note");
    out_field.append(&st.output_note);
    content.append(&out_field);

    content.append(&tr_label(ui, "Modo e Formato", "Mode & Format", "audio-section-title"));
    let grid = gtk::Grid::builder().column_spacing(10).row_spacing(10).build();
    grid.set_hexpand(true);
    grid.set_column_homogeneous(true);
    grid.attach(&field_box(tr_label(ui, "Modo de processamento", "Processing mode", ""), &st.mode_dd), 0, 0, 1, 1);
    grid.attach(&field_box(tr_label(ui, "Comprimido com perdas (Lossy)", "Lossy compressed", ""), &st.lossy_dd), 1, 0, 1, 1);
    grid.attach(&field_box(tr_label(ui, "Comprimido sem perdas (Lossless)", "Lossless compressed", ""), &st.lossless_dd), 2, 0, 1, 1);
    grid.attach(&field_box(tr_label(ui, "Canais", "Channels", ""), &st.channels_dd), 3, 0, 1, 1);

    let sr_lbl = tr_label(ui, "Taxa de Amostragem (Hz)", "Sample Rate (Hz)", "live-field-label");
    let sr_top = boxed(H, 8, "");
    sr_top.append(&sr_lbl);
    let sr_hint = tr_label(ui, "Valores comuns: 44.100 Hz (música) / 48.000 Hz (vídeo e live).", "Common values: 44,100 Hz (music) / 48,000 Hz (video and live).", "audio-note");
    sr_hint.set_hexpand(true);
    sr_hint.set_xalign(1.0);
    sr_top.append(&sr_hint);
    let sr_line = boxed(H, 8, "");
    sr_line.append(&st.sr_scale);
    sr_line.append(&st.sr_spin);
    let sr_field = boxed(V, 3, "audio-field");
    sr_field.append(&sr_top);
    sr_field.append(&sr_line);
    grid.attach(&sr_field, 0, 1, 4, 1);

    grid.attach(&field_box(tr_label(ui, "1. Profundidade", "1. Bit depth", ""), &st.bit_depth_dd), 0, 2, 1, 1);
    grid.attach(&field_box(tr_label(ui, "2. Latência", "2. Latency", ""), &st.latency_dd), 1, 2, 1, 1);
    grid.attach(&field_box(tr_label(ui, "3. Bitrate", "3. Bitrate", ""), &st.bitrate_dd), 2, 2, 1, 1);
    grid.attach(&field_box(tr_label(ui, "4. Buffer", "4. Buffer", ""), &st.buffer_dd), 3, 2, 1, 1);
    content.append(&grid);

    content.append(&tr_label(
        ui,
        "Sincronização Áudio/Vídeo (Ajuste Manual)",
        "Audio/Video Sync (Manual Adjustment)",
        "audio-section-title",
    ));
    let sync_hint = tr_label(
        ui,
        "Positivo atrasa; negativo adianta (duplo clique: 0 ms). O ajuste é relativo: só a diferença entre áudio e vídeo conta. A latência da captura é compensada automaticamente; este valor soma-se a ela e é aplicado ao iniciar a próxima live/gravação.",
        "Positive delays; negative advances (double-click: 0 ms). The adjustment is relative: only the difference between audio and video matters. Capture latency is compensated automatically; this value adds to it and is applied when the next live/recording starts.",
        "audio-note",
    );
    sync_hint.set_wrap(true);
    sync_hint.set_xalign(0.0);
    content.append(&sync_hint);
    let sync_grid = gtk::Grid::builder().column_spacing(10).row_spacing(10).build();
    sync_grid.set_hexpand(true);
    sync_grid.set_column_homogeneous(true);
    sync_grid.attach(
        &field_box(
            tr_label(ui, "Atraso do Áudio (ms)", "Audio Delay (ms)", ""),
            &st.av_audio_spin,
        ),
        0,
        0,
        1,
        1,
    );
    sync_grid.attach(
        &field_box(
            tr_label(ui, "Atraso do Vídeo (ms)", "Video Delay (ms)", ""),
            &st.av_video_spin,
        ),
        1,
        0,
        1,
        1,
    );
    content.append(&sync_grid);

    content.append(&tr_label(ui, "Resumo", "Summary", "audio-section-title"));
    let summary = boxed(V, 4, "live-subpanel audio-summary");
    summary.append(&kv_row(tr_label(ui, "Dispositivo", "Device", ""), &st.sum_device));
    summary.append(&kv_row(tr_label(ui, "Saída (monitor)", "Output (monitor)", ""), &st.sum_output));
    summary.append(&kv_row(tr_label(ui, "Formato", "Format", ""), &st.sum_format));
    summary.append(&kv_row(tr_label(ui, "Qualidade", "Quality", ""), &st.sum_quality));
    summary.append(&kv_row(tr_label(ui, "Latência / Buffer", "Latency / Buffer", ""), &st.sum_latency));
    summary.append(&kv_row(tr_label(ui, "Sincronização A/V", "A/V Sync", ""), &st.sum_sync));
    summary.append(&kv_row(tr_label(ui, "MIDI / Driver", "MIDI / Driver", ""), &st.sum_backend));
    content.append(&summary);
    page.set_child(Some(&content));

    // Dropdowns fixos: seleção atualiza o rascunho e o resumo.
    {
        let st = st.clone();
        let __w = st.input_dd.clone();
        __w.connect_selected_notify(move |dd| {
            if st.updating.get() { return; }
            let idx = dd.selected() as usize;
            let mut d = st.draft.borrow_mut();
            if let Some(dev) = d.devices.get(idx) {
                d.cfg.selected_device_id = dev.id.clone();
            }
            drop(d);
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.output_dd.clone();
        __w.connect_selected_notify(move |dd| {
            if st.updating.get() { return; }
            let idx = dd.selected() as usize;
            let mut d = st.draft.borrow_mut();
            if let Some(dev) = d.output_devices.get(idx) {
                d.cfg.selected_output_id = dev.id.clone();
            }
            drop(d);
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.mode_dd.clone();
        __w.connect_selected_notify(move |dd| {
            if st.updating.get() { return; }
            st.draft.borrow_mut().cfg.mode = if dd.selected() == 1 { "lossless".into() } else { "lossy".into() };
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.lossy_dd.clone();
        __w.connect_selected_notify(move |dd| {
            if st.updating.get() { return; }
            let idx = selected_idx(dd, AUDIO_LOSSY_FORMATS.len());
            st.draft.borrow_mut().cfg.lossy_format = AUDIO_LOSSY_FORMATS[idx].to_string();
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.lossless_dd.clone();
        __w.connect_selected_notify(move |dd| {
            if st.updating.get() { return; }
            let idx = selected_idx(dd, AUDIO_LOSSLESS_FORMATS.len());
            st.draft.borrow_mut().cfg.lossless_format = AUDIO_LOSSLESS_FORMATS[idx].to_string();
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.channels_dd.clone();
        __w.connect_selected_notify(move |dd| {
            if st.updating.get() { return; }
            st.draft.borrow_mut().cfg.channels = if dd.selected() == 0 { 1 } else { 2 };
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.bit_depth_dd.clone();
        __w.connect_selected_notify(move |dd| {
            if st.updating.get() { return; }
            let idx = selected_idx(dd, AUDIO_BIT_DEPTH_OPTIONS.len());
            st.draft.borrow_mut().cfg.bit_depth = AUDIO_BIT_DEPTH_OPTIONS[idx].to_string();
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.latency_dd.clone();
        __w.connect_selected_notify(move |dd| {
            if st.updating.get() { return; }
            let idx = selected_idx(dd, AUDIO_LATENCY_OPTIONS.len());
            st.draft.borrow_mut().cfg.latency = AUDIO_LATENCY_OPTIONS[idx].to_string();
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.bitrate_dd.clone();
        __w.connect_selected_notify(move |dd| {
            if st.updating.get() { return; }
            let idx = selected_idx(dd, AUDIO_BITRATE_OPTIONS.len());
            st.draft.borrow_mut().cfg.bitrate = AUDIO_BITRATE_OPTIONS[idx];
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.buffer_dd.clone();
        __w.connect_selected_notify(move |dd| {
            if st.updating.get() { return; }
            let idx = selected_idx(dd, AUDIO_BUFFER_OPTIONS.len());
            st.draft.borrow_mut().cfg.buffer = AUDIO_BUFFER_OPTIONS[idx];
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.sr_adj.clone();
        __w.connect_value_changed(move |a| {
            if st.updating.get() { return; }
            st.draft.borrow_mut().cfg.sample_rate = option_value(&AUDIO_SAMPLE_RATE_OPTIONS, a.value());
            update_summary(&st);
        });
    }
    let sr_default_idx = option_index(&AUDIO_SAMPLE_RATE_OPTIONS, 48_000.0) as f64;
    double_click_reset(&st.sr_scale, &st.sr_adj, sr_default_idx);
    double_click_reset(&st.sr_spin, &st.sr_adj, sr_default_idx);
    double_click_reset(&st.av_audio_spin, &st.av_audio_adj, 0.0);
    double_click_reset(&st.av_video_spin, &st.av_video_adj, 0.0);
    {
        let st = st.clone();
        let __w = st.av_audio_adj.clone();
        __w.connect_value_changed(move |a| {
            if st.updating.get() { return; }
            st.draft.borrow_mut().cfg.av_sync_audio_ms = a.value().round() as i32;
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.av_video_adj.clone();
        __w.connect_value_changed(move |a| {
            if st.updating.get() { return; }
            st.draft.borrow_mut().cfg.av_sync_video_ms = a.value().round() as i32;
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        scan_in.connect_clicked(move |_| scan_devices_now(&st));
    }
    {
        let st = st.clone();
        scan_out.connect_clicked(move |_| scan_devices_now(&st));
    }

    sync_devices_widgets(st);
    page
}

// ---------------------------------------------------------------------------
// Aba MIDI
// ---------------------------------------------------------------------------

fn rebuild_midi_list(st: &AudioDialogState) {
    clear_box(&st.midi_list);
    let (devices, status) = {
        let d = st.draft.borrow();
        (d.midi_devices.clone(), d.midi_status.clone())
    };
    st.midi_status_lbl.set_text(&status);
    if devices.is_empty() {
        st.midi_list.append(&label(
            t(st, "Nenhum dispositivo MIDI listado. Clique em \"Escanear MIDI\".", "No MIDI device listed. Click \"Scan MIDI\"."),
            "audio-note",
        ));
        return;
    }

    for (idx, dev) in devices.iter().enumerate() {
        let row = boxed(H, 8, "audio-device-item");
        let info = boxed(V, 1, "audio-device-info");
        info.set_hexpand(true);
        let name = label(&dev.name, "audio-device-name");
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        name.set_tooltip_text(Some(&dev.name));
        info.append(&name);
        let kind_txt = if dev.kind == "output" {
            t(st, "Saída", "Output")
        } else {
            t(st, "Entrada", "Input")
        };
        let meta = label(&format!("{} • {}", dev.manufacturer, kind_txt), "audio-note");
        meta.set_ellipsize(gtk::pango::EllipsizeMode::End);
        info.append(&meta);
        row.append(&info);

        let connected = dev.status == "Conectado" || dev.status == "Connected";
        let pill = label(&dev.status, "audio-pill");
        pill.add_css_class(if connected { "ok" } else { "warn" });
        row.append(&pill);

        let sync_btn = button(
            if dev.sync { t(st, "Sincronizado", "Synced") } else { t(st, "Sincronizar", "Sync") },
            "audio-small-btn",
        );
        if dev.sync {
            sync_btn.add_css_class("active");
        }
        {
            let st2 = st.clone();
            sync_btn.connect_clicked(move |_| {
                {
                    let mut d = st2.draft.borrow_mut();
                    if let Some(dv) = d.midi_devices.get_mut(idx) {
                        dv.sync = !dv.sync;
                    }
                }
                rebuild_midi_list(&st2);
            });
        }
        row.append(&sync_btn);

        let auto_opts = [
            t(st, "Automatizar: Desligado", "Automate: Off"),
            t(st, "Automatizar: Auto", "Automate: Auto"),
            t(st, "Automatizar: Personalizado", "Automate: Custom"),
        ];
        let auto_dd = gtk::DropDown::from_strings(&auto_opts);
        auto_dd.set_selected(match dev.automate.as_str() {
            "auto" => 1,
            "custom" => 2,
            _ => 0,
        });
        auto_dd.set_size_request(190, -1);
        auto_dd.set_tooltip_text(Some(t(st, "Automatização MIDI deste dispositivo", "MIDI automation for this device")));
        {
            let st2 = st.clone();
            auto_dd.connect_selected_notify(move |dd| {
                let val = match dd.selected() {
                    1 => "auto",
                    2 => "custom",
                    _ => "off",
                };
                if let Some(dv) = st2.draft.borrow_mut().midi_devices.get_mut(idx) {
                    dv.automate = val.to_string();
                }
            });
        }
        row.append(&auto_dd);

        let map_btn = button(t(st, "Mapear", "Map"), "audio-small-btn");
        {
            let st2 = st.clone();
            let dev_name = dev.name.clone();
            let initial = if dev.last_mapping.is_empty() { "Volume Master".to_string() } else { dev.last_mapping.clone() };
            map_btn.connect_clicked(move |_| {
                let ui = st2.ui.clone();
                let st3 = st2.clone();
                let title = t(&st2, "Mapear MIDI", "Map MIDI").to_string();
                let dev_name = dev_name.clone();
                prompt_dialog(&ui, &title, &initial, Rc::new(move |val| {
                    let val = val.trim().to_string();
                    if val.is_empty() {
                        return;
                    }
                    {
                        let mut d = st3.draft.borrow_mut();
                        if let Some(dv) = d.midi_devices.get_mut(idx) {
                            dv.automate = "custom".into();
                            dv.last_mapping = val.clone();
                        }
                    }
                    st3.status.set_text(&if st3.lang_pt {
                        format!("Mapeamento salvo ({} → {}).", dev_name, val)
                    } else {
                        format!("Mapping saved ({} → {}).", dev_name, val)
                    });
                    rebuild_midi_list(&st3);
                }));
            });
        }
        row.append(&map_btn);
        st.midi_list.append(&row);
    }
}

fn scan_midi_now(st: &AudioDialogState) {
    let (devices, status) = detect_midi_devices(st.lang_pt);
    {
        let mut d = st.draft.borrow_mut();
        d.midi_devices = devices;
        d.midi_status = status;
    }
    rebuild_midi_list(st);
}

fn build_midi_page(st: &AudioDialogState) -> gtk::ScrolledWindow {
    let ui = &st.ui;
    let page = gtk::ScrolledWindow::builder().vexpand(true).hexpand(true).build();
    let content = boxed(V, 10, "audio-page");
    content.set_margin_top(8);
    content.set_margin_bottom(8);
    content.set_margin_start(8);
    content.set_margin_end(8);

    content.append(&tr_label(ui, "MIDI • Protocolo e Interface", "MIDI • Protocol & Interface", "audio-section-title"));
    let backend_items: Vec<String> = AUDIO_MIDI_OPTIONS.iter().map(|s| s.to_string()).collect();
    let backend_sel = AUDIO_MIDI_OPTIONS
        .iter()
        .position(|s| *s == st.draft.borrow().cfg.midi_backend)
        .unwrap_or(1) as u32;
    set_dropdown_items(&st.midi_backend_dd, &backend_items, backend_sel);
    content.append(&field_box(tr_label(ui, "5. MIDI", "5. MIDI", ""), &st.midi_backend_dd));

    content.append(&tr_label(ui, "MIDI • Dispositivos", "MIDI • Devices", "audio-section-title"));
    let status_row = boxed(H, 8, "audio-toolbar");
    st.midi_status_lbl.add_css_class("audio-note");
    st.midi_status_lbl.set_hexpand(true);
    st.midi_status_lbl.set_xalign(0.0);
    st.midi_status_lbl.set_wrap(true);
    status_row.append(&st.midi_status_lbl);
    let scan_btn = tr_button(ui, "Escanear MIDI", "Scan MIDI", "audio-small-btn");
    let sync_all_btn = tr_button(ui, "Sincronizar Todos", "Sync All", "audio-small-btn");
    status_row.append(&scan_btn);
    status_row.append(&sync_all_btn);
    content.append(&status_row);

    content.append(&tr_label(ui, "Dispositivos MIDI (entrada/saída)", "MIDI devices (input/output)", "live-field-label"));
    st.midi_list.add_css_class("audio-list");
    content.append(&st.midi_list);
    page.set_child(Some(&content));

    {
        let st = st.clone();
        let __w = st.midi_backend_dd.clone();
        __w.connect_selected_notify(move |dd| {
            let idx = selected_idx(dd, AUDIO_MIDI_OPTIONS.len());
            st.draft.borrow_mut().cfg.midi_backend = AUDIO_MIDI_OPTIONS[idx].to_string();
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        scan_btn.connect_clicked(move |_| {
            st.midi_status_lbl.set_text(t(&st, "Escaneando...", "Scanning..."));
            scan_midi_now(&st);
        });
    }
    {
        let st = st.clone();
        sync_all_btn.connect_clicked(move |_| {
            {
                let mut d = st.draft.borrow_mut();
                for dv in d.midi_devices.iter_mut() {
                    dv.sync = true;
                }
                d.midi_status = t(&st, "Todos os dispositivos MIDI foram marcados como sincronizados.", "All MIDI devices marked as synced.").to_string();
            }
            rebuild_midi_list(&st);
        });
    }
    rebuild_midi_list(st);
    page
}

// ---------------------------------------------------------------------------
// Aba Drivers
// ---------------------------------------------------------------------------

fn rebuild_driver_list(st: &AudioDialogState) {
    clear_box(&st.driver_list);
    let (drivers, query) = {
        let d = st.draft.borrow();
        (d.drivers.clone(), d.driver_query.clone())
    };
    let q = query.trim().to_lowercase();
    let matches = |drv: &DriverInfo| -> bool {
        if q.is_empty() {
            return true;
        }
        drv.name.to_lowercase().contains(&q)
            || drv.kind.to_lowercase().contains(&q)
            || drv.version.to_lowercase().contains(&q)
            || drv.status.to_lowercase().contains(&q)
    };
    let filtered: Vec<(usize, &DriverInfo)> = drivers.iter().enumerate().filter(|(_, d)| matches(d)).collect();
    let status = if q.is_empty() {
        if st.lang_pt {
            format!("{} driver(s) disponível(is) no sistema", filtered.len())
        } else {
            format!("{} driver(s) available on the system", filtered.len())
        }
    } else if st.lang_pt {
        format!("{} driver(s) encontrado(s) para \"{}\"", filtered.len(), query.trim())
    } else {
        format!("{} driver(s) found for \"{}\"", filtered.len(), query.trim())
    };
    st.driver_status_lbl.set_text(&status);

    if filtered.is_empty() {
        st.driver_list.append(&label(
            t(st, "Nenhum driver encontrado para o filtro atual.", "No driver found for the current filter."),
            "audio-note",
        ));
        return;
    }
    for (idx, drv) in filtered {
        let row = boxed(H, 8, "audio-device-item");
        let info = boxed(V, 1, "audio-device-info");
        info.set_hexpand(true);
        let name = label(&drv.name, "audio-device-name");
        name.set_ellipsize(gtk::pango::EllipsizeMode::End);
        info.append(&name);
        let ver = if drv.version.trim().is_empty() { "n/d" } else { drv.version.as_str() };
        let meta = label(&format!("{} • {}", drv.kind, ver), "audio-note");
        info.append(&meta);
        row.append(&info);

        let active = drv.status == ACTIVO_LABEL || drv.status.eq_ignore_ascii_case("active");
        let pill = label(&drv.status, "audio-pill");
        pill.add_css_class(if active { "ok" } else { "warn" });
        row.append(&pill);

        let toggle = button(
            if active { t(st, "Marcar Disponível", "Mark Available") } else { t(st, "Marcar Ativo", "Mark Active") },
            "audio-small-btn",
        );
        {
            let st2 = st.clone();
            toggle.connect_clicked(move |_| {
                {
                    let mut d = st2.draft.borrow_mut();
                    if let Some(item) = d.drivers.get_mut(idx) {
                        item.status = if item.status == ACTIVO_LABEL {
                            DISPONIVEL_LABEL.to_string()
                        } else {
                            ACTIVO_LABEL.to_string()
                        };
                    }
                }
                rebuild_driver_list(&st2);
            });
        }
        row.append(&toggle);
        st.driver_list.append(&row);
    }
}

fn scan_drivers_now(st: &AudioDialogState) {
    {
        let mut d = st.draft.borrow_mut();
        d.drivers = detect_drivers();
    }
    rebuild_driver_list(st);
}

fn build_drivers_page(st: &AudioDialogState) -> gtk::ScrolledWindow {
    let ui = &st.ui;
    let page = gtk::ScrolledWindow::builder().vexpand(true).hexpand(true).build();
    let content = boxed(V, 10, "audio-page");
    content.set_margin_top(8);
    content.set_margin_bottom(8);
    content.set_margin_start(8);
    content.set_margin_end(8);

    content.append(&tr_label(ui, "Drivers de Áudio", "Audio Drivers", "audio-section-title"));
    let backend_items: Vec<String> = AUDIO_DRIVER_OPTIONS.iter().map(|s| s.to_string()).collect();
    let backend_sel = AUDIO_DRIVER_OPTIONS
        .iter()
        .position(|s| *s == st.draft.borrow().cfg.driver_backend)
        .unwrap_or(5) as u32;
    set_dropdown_items(&st.driver_backend_dd, &backend_items, backend_sel);
    content.append(&field_box(tr_label(ui, "Driver padrão", "Default driver", ""), &st.driver_backend_dd));

    let search_lbl = tr_label(ui, "Pesquisar drivers", "Search drivers", "live-field-label");
    let search_row = boxed(H, 8, "");
    st.driver_search.set_hexpand(true);
    st.driver_search.set_placeholder_text(Some(t(st, "Ex: PipeWire, ASIO, JACK...", "E.g. PipeWire, ASIO, JACK...")));
    let scan_btn = tr_button(ui, "Escanear", "Scan", "audio-small-btn");
    search_row.append(&st.driver_search);
    search_row.append(&scan_btn);
    let search_field = boxed(V, 3, "audio-field");
    search_field.append(&search_lbl);
    search_field.append(&search_row);
    st.driver_status_lbl.add_css_class("audio-note");
    st.driver_status_lbl.set_xalign(0.0);
    st.driver_status_lbl.set_wrap(true);
    search_field.append(&st.driver_status_lbl);
    content.append(&search_field);

    content.append(&tr_label(ui, "Drivers detectados / disponíveis", "Detected / available drivers", "live-field-label"));
    st.driver_list.add_css_class("audio-list");
    content.append(&st.driver_list);
    page.set_child(Some(&content));

    {
        let st = st.clone();
        let __w = st.driver_backend_dd.clone();
        __w.connect_selected_notify(move |dd| {
            let idx = selected_idx(dd, AUDIO_DRIVER_OPTIONS.len());
            st.draft.borrow_mut().cfg.driver_backend = AUDIO_DRIVER_OPTIONS[idx].to_string();
            update_summary(&st);
        });
    }
    {
        let st = st.clone();
        let __w = st.driver_search.clone();
        __w.connect_changed(move |e| {
            st.draft.borrow_mut().driver_query = e.text().to_string();
            rebuild_driver_list(&st);
        });
    }
    {
        let st = st.clone();
        scan_btn.connect_clicked(move |_| scan_drivers_now(&st));
    }
    rebuild_driver_list(st);
    page
}

// ---------------------------------------------------------------------------
// Aba Efeitos (DSP)
// ---------------------------------------------------------------------------

fn fx_count_for_ch(ch: usize) -> usize {
    // O limiter é exclusivo do Master (master_only); os restantes existem em todos os canais.
    audio::EFFECTS
        .iter()
        .filter(|e| !e.master_only || ch == 2)
        .count()
}

fn fx_name(st: &AudioDialogState, fx: usize) -> &'static str {
    let spec = &audio::EFFECTS[fx];
    if st.lang_pt { spec.name_pt } else { spec.name_en }
}

fn rebuild_fx_list(st: &AudioDialogState) {
    clear_box(&st.fx_list);
    let ch = st.fx_channel.get().min(audio::CHANNELS - 1);
    let count = fx_count_for_ch(ch);
    let sel = st.selected_fx.get().min(count.saturating_sub(1));
    st.selected_fx.set(sel);

    for fx in 0..count {
        let bypassed = st.engine.is_bypassed(ch, fx);
        let row = boxed(H, 6, "fx-row");
        if fx == sel {
            row.add_css_class("selected");
        }
        if bypassed {
            row.add_css_class("bypassed");
        }
        let name_btn = button(fx_name(st, fx), "fx-select-btn");
        name_btn.set_hexpand(true);
        name_btn.set_halign(gtk::Align::Fill);
        if let Some(l) = name_btn.child().and_downcast::<gtk::Label>() {
            l.set_xalign(0.0);
            l.set_ellipsize(gtk::pango::EllipsizeMode::End);
        }
        name_btn.set_tooltip_text(Some(fx_name(st, fx)));
        {
            let st2 = st.clone();
            name_btn.connect_clicked(move |_| {
                st2.selected_fx.set(fx);
                rebuild_fx_list(&st2);
                rebuild_fx_editor(&st2);
            });
        }
        row.append(&name_btn);

        let pill = label(if bypassed { "BYPASS" } else { "ATIVO" }, "audio-pill");
        pill.add_css_class(if bypassed { "warn" } else { "ok" });
        row.append(&pill);

        let toggle = button(
            if bypassed { t(st, "Ativar", "Enable") } else { "Bypass" },
            "audio-small-btn",
        );
        if bypassed {
            toggle.add_css_class("bypass-on");
        }
        {
            let st2 = st.clone();
            toggle.connect_clicked(move |_| {
                let now_bypassed = !st2.engine.is_bypassed(ch, fx);
                st2.engine.set_bypass(ch, fx, now_bypassed);
                rebuild_fx_list(&st2);
                rebuild_fx_editor(&st2);
            });
        }
        row.append(&toggle);
        st.fx_list.append(&row);
    }
}

fn rebuild_fx_editor(st: &AudioDialogState) {
    clear_box(&st.fx_editor);
    let ch = st.fx_channel.get().min(audio::CHANNELS - 1);
    let count = fx_count_for_ch(ch);
    let fx = st.selected_fx.get().min(count.saturating_sub(1));
    st.selected_fx.set(fx);
    let spec = &audio::EFFECTS[fx];
    let bypassed = st.engine.is_bypassed(ch, fx);

    let head = boxed(H, 8, "fx-editor-head");
    let title = label(fx_name(st, fx), "fx-editor-title");
    title.set_hexpand(true);
    title.set_xalign(0.0);
    title.set_wrap(true);
    title.set_tooltip_text(Some(&format!("{} [{}]", fx_name(st, fx), spec.key)));
    head.append(&title);
    let bypass_btn = button(
        if bypassed { t(st, "Ativar efeito", "Enable effect") } else { "Bypass" },
        "audio-small-btn",
    );
    if bypassed {
        bypass_btn.add_css_class("bypass-on");
    }
    {
        let st2 = st.clone();
        bypass_btn.connect_clicked(move |_| {
            let now_bypassed = !st2.engine.is_bypassed(ch, fx);
            st2.engine.set_bypass(ch, fx, now_bypassed);
            rebuild_fx_list(&st2);
            rebuild_fx_editor(&st2);
        });
    }
    head.append(&bypass_btn);
    let reset_btn = button("Reset", "audio-small-btn");
    reset_btn.set_tooltip_text(Some(t(st, "Restaurar parâmetros padrão deste efeito", "Restore this effect's default parameters")));
    {
        let st2 = st.clone();
        reset_btn.connect_clicked(move |_| {
            st2.engine.reset_effect(ch, fx);
            st2.fx_message.set_text(t(&st2, "Efeito restaurado aos padrões de fábrica.", "Effect restored to factory defaults."));
            rebuild_fx_list(&st2);
            rebuild_fx_editor(&st2);
        });
    }
    head.append(&reset_btn);
    st.fx_editor.append(&head);

    let chain_hint = label(
        &if st.lang_pt {
            format!(
                "Cadeia em série · canal {} · efeito {} de {}. Duplo clique em um controle restaura o valor padrão.",
                match ch { 0 => "Mic/Aux", 1 => "Desktop", _ => "Master" },
                fx + 1,
                count
            )
        } else {
            format!(
                "Serial chain · {} channel · effect {} of {}. Double-click a control to restore its default.",
                match ch { 0 => "Mic/Aux", 1 => "Desktop", _ => "Master" },
                fx + 1,
                count
            )
        },
        "audio-note",
    );
    chain_hint.set_wrap(true);
    chain_hint.set_xalign(0.0);
    st.fx_editor.append(&chain_hint);

    if bypassed {
        let note = label(
            t(
                st,
                "BYPASS ativo: o sinal passa direto por este efeito com crossfade suave (~15 ms).",
                "BYPASS active: signal passes through dry with a smooth crossfade (~15 ms).",
            ),
            "audio-note",
        );
        note.add_css_class("fx-bypass-note");
        note.set_wrap(true);
        note.set_xalign(0.0);
        st.fx_editor.append(&note);
    }

    for (p, pspec) in spec.params.iter().enumerate() {
        let cur = st.engine.param(ch, fx, p) as f64;
        let adj = gtk::Adjustment::new(
            cur.clamp(pspec.min as f64, pspec.max as f64),
            pspec.min as f64,
            pspec.max as f64,
            pspec.step as f64,
            (pspec.step as f64 * 10.0).max(pspec.step as f64),
            0.0,
        );
        let scale = gtk::Scale::new(H, Some(&adj));
        scale.set_draw_value(false);
        scale.set_hexpand(true);
        scale.set_digits(pspec.digits as i32);
        scale.set_tooltip_text(Some(&if st.lang_pt {
            format!("{} • Padrão: {} {} (duplo clique restaura)", pspec.key, pspec.default, pspec.unit)
        } else {
            format!("{} • Default: {} {} (double-click restores)", pspec.key, pspec.default, pspec.unit)
        }));
        let spin = gtk::SpinButton::new(Some(&adj), pspec.step as f64, pspec.digits as u32);
        spin.set_numeric(true);
        spin.set_width_chars(8);
        spin.set_halign(gtk::Align::End);
        spin.set_tooltip_text(Some(&if st.lang_pt {
            format!("{} • Padrão: {} {} (duplo clique restaura)", pspec.key, pspec.default, pspec.unit)
        } else {
            format!("{} • Default: {} {} (double-click restores)", pspec.key, pspec.default, pspec.unit)
        }));
        {
            let st2 = st.clone();
            let adj_snap = adj.clone();
            adj.connect_value_changed(move |a| {
                if st2.updating.get() {
                    return;
                }
                let snapped = audio::sanitize_param(pspec, a.value() as f32);
                if (snapped as f64 - a.value()).abs() > 1e-4 {
                    adj_snap.set_value(snapped as f64);
                    return;
                }
                st2.engine.set_param(ch, fx, p, snapped);
            });
        }
        double_click_reset(&scale, &adj, pspec.default as f64);
        double_click_reset(&spin, &adj, pspec.default as f64);

        let row = boxed(V, 2, "fx-param");
        let top = boxed(H, 8, "");
        let plabel = label(
            &format!(
                "{} ({})",
                if st.lang_pt { pspec.label_pt } else { pspec.label_en },
                pspec.unit
            ),
            "fx-param-label",
        );
        plabel.set_hexpand(true);
        plabel.set_xalign(0.0);
        top.append(&plabel);
        top.append(&spin);
        row.append(&top);
        row.append(&scale);
        st.fx_editor.append(&row);
    }
}

fn ab_slot(st: &AudioDialogState, slot: usize) -> Rc<RefCell<Option<AbSlot>>> {
    if slot == 0 { st.ab_a.clone() } else { st.ab_b.clone() }
}

fn ab_save(st: &AudioDialogState, slot: usize) {
    let ch = st.fx_channel.get().min(audio::CHANNELS - 1);
    let fx = st.selected_fx.get().min(fx_count_for_ch(ch).saturating_sub(1));
    let (params, bypass) = st.engine.snapshot_effect(ch, fx);
    *ab_slot(st, slot).borrow_mut() = Some(AbSlot { ch, fx, params, bypass });
    let letter = if slot == 0 { "A" } else { "B" };
    st.fx_message.set_text(&if st.lang_pt {
        format!("Snapshot {} salvo para {}.", letter, fx_name(st, fx))
    } else {
        format!("Snapshot {} saved for {}.", letter, fx_name(st, fx))
    });
}

fn ab_apply(st: &AudioDialogState, slot: usize) {
    let ch = st.fx_channel.get().min(audio::CHANNELS - 1);
    let fx = st.selected_fx.get().min(fx_count_for_ch(ch).saturating_sub(1));
    let letter = if slot == 0 { "A" } else { "B" };
    let snap = ab_slot(st, slot).borrow().clone();
    let Some(snap) = snap else {
        st.fx_message.set_text(&if st.lang_pt {
            format!("Snapshot {} está vazio.", letter)
        } else {
            format!("Snapshot {} is empty.", letter)
        });
        return;
    };
    if snap.ch != ch || snap.fx != fx {
        st.fx_message.set_text(&if st.lang_pt {
            format!("O snapshot {} pertence a outro canal/efeito. Salve novamente no efeito atual ou selecione o original.", letter)
        } else {
            format!("Snapshot {} belongs to another channel/effect. Save it again on the current effect or select the original one.", letter)
        });
        return;
    }
    st.engine.apply_effect(ch, fx, &snap.params, snap.bypass);
    st.fx_message.set_text(&if st.lang_pt {
        format!("Snapshot {} aplicado a {}.", letter, fx_name(st, fx))
    } else {
        format!("Snapshot {} applied to {}.", letter, fx_name(st, fx))
    });
    rebuild_fx_list(st);
    rebuild_fx_editor(st);
}

fn ab_copy_a_to_b(st: &AudioDialogState) {
    let a = st.ab_a.borrow().clone();
    if let Some(slot) = a {
        *st.ab_b.borrow_mut() = Some(slot);
        st.fx_message.set_text(t(st, "Snapshot A copiado para B.", "Snapshot A copied to B."));
    } else {
        st.fx_message.set_text(t(st, "Snapshot A está vazio — salve A antes de copiar.", "Snapshot A is empty — save A before copying."));
    }
}

fn fmt_db(v: f32) -> String {
    if v <= 1e-6 {
        "−∞ dB".to_string()
    } else {
        format!("{:.1} dB", 20.0 * v.log10())
    }
}

fn db_norm(v: f32) -> f64 {
    if v <= 1e-6 {
        0.0
    } else {
        (((20.0 * v.log10()) + 60.0) / 60.0).clamp(0.0, 1.0) as f64
    }
}

fn draw_meter_bars(cr: &cairo::Context, w: f64, h: f64, m: audio::MeterReading) {
    if w <= 1.0 || h <= 1.0 {
        return;
    }
    let bars = [
        (db_norm(m.peak), (0.878, 0.353, 0.278)),
        (db_norm(m.rms), (0.22, 0.74, 0.97)),
        ((m.gr / 24.0).clamp(0.0, 1.0) as f64, (0.96, 0.62, 0.04)),
    ];
    let gap = 5.0;
    let bh = (h - gap * 2.0) / 3.0;
    for (i, (frac, color)) in bars.iter().enumerate() {
        let y = i as f64 * (bh + gap);
        cr.set_source_rgb(0.17, 0.19, 0.22);
        cr.rectangle(0.0, y, w, bh);
        let _ = cr.fill();
        let fw = (w * frac).max(if *frac > 0.0001 { 2.0 } else { 0.0 });
        if fw > 0.0 {
            cr.set_source_rgb(color.0, color.1, color.2);
            cr.rectangle(0.0, y, fw, bh);
            let _ = cr.fill();
        }
    }
}

fn update_engine_status(st: &AudioDialogState) {
    let base: &str = match st.engine.mode() {
        audio::EngineMode::Stopped => t(st, "Engine DSP: parada", "DSP engine: stopped"),
        audio::EngineMode::Real => t(st, "Engine DSP: captura e medidores ativos (Parec/Pacat)", "DSP engine: capture and meters active (Parec/Pacat)"),
        audio::EngineMode::Tone => t(st, "Engine DSP: tom de teste 440 Hz", "DSP engine: 440 Hz test tone"),
    };
    let txt = if st.engine.mode() == audio::EngineMode::Stopped {
        base.to_string()
    } else if st.lang_pt {
        format!("{} • {} blocos processados", base, st.engine.blocks_processed())
    } else {
        format!("{} • {} blocks processed", base, st.engine.blocks_processed())
    };
    if st.engine_status_lbl.text().as_str() != txt {
        st.engine_status_lbl.set_text(&txt);
    }
}

fn build_fx_page(st: &AudioDialogState) -> gtk::ScrolledWindow {
    let ui = &st.ui;
    let page = gtk::ScrolledWindow::builder().vexpand(true).hexpand(true).build();
    let content = boxed(V, 10, "audio-page");
    content.set_margin_top(8);
    content.set_margin_bottom(8);
    content.set_margin_start(8);
    content.set_margin_end(8);

    // Cabeçalho: canal + controlos da engine.
    let top = boxed(H, 8, "audio-toolbar");
    top.append(&tr_label(ui, "Canal", "Channel", "live-field-label"));
    top.append(&st.fx_channel_dd);
    let spacer_w = boxed(H, 0, "");
    spacer_w.set_hexpand(true);
    top.append(&spacer_w);
    let start_btn = tr_button(ui, "Iniciar Monitoramento", "Start Monitoring", "audio-small-btn");
    let tone_btn = tr_button(ui, "Testar Tom 440 Hz", "Test 440 Hz Tone", "audio-small-btn");
    let stop_btn = tr_button(ui, "Parar", "Stop", "audio-small-btn");
    top.append(&start_btn);
    top.append(&tone_btn);
    top.append(&stop_btn);
    content.append(&top);

    st.engine_status_lbl.add_css_class("audio-note");
    st.engine_status_lbl.set_xalign(0.0);
    st.engine_status_lbl.set_wrap(true);
    content.append(&st.engine_status_lbl);

    let body = boxed(H, 12, "");
    // Lista de efeitos do canal.
    let left = boxed(V, 6, "audio-fx-side");
    left.set_size_request(330, -1);
    left.append(&tr_label(ui, "Efeitos do canal", "Channel effects", "audio-section-title"));
    let lhint = label(
        t(st, "Ordem fixa em série. Selecione para editar; use Bypass para comparar.", "Fixed serial order. Select to edit; use Bypass to compare."),
        "audio-note",
    );
    lhint.set_wrap(true);
    lhint.set_xalign(0.0);
    left.append(&lhint);
    st.fx_list.add_css_class("fx-list");
    left.append(&st.fx_list);
    body.append(&left);

    let right = boxed(V, 8, "");
    right.set_hexpand(true);
    let editor_panel = boxed(V, 8, "live-subpanel fx-editor-panel");
    editor_panel.set_hexpand(true);
    editor_panel.set_vexpand(true);
    st.fx_editor.add_css_class("fx-editor");
    editor_panel.append(&st.fx_editor);
    right.append(&editor_panel);

    // Snapshots A/B por janela de FX.
    let ab_row = boxed(H, 6, "audio-toolbar");
    ab_row.append(&tr_label(ui, "A/B:", "A/B:", "live-field-label"));
    let save_a = tr_button(ui, "Salvar A", "Save A", "audio-small-btn");
    let save_b = tr_button(ui, "Salvar B", "Save B", "audio-small-btn");
    let apply_a = tr_button(ui, "Aplicar A", "Apply A", "audio-small-btn");
    let apply_b = tr_button(ui, "Aplicar B", "Apply B", "audio-small-btn");
    let copy_ab = tr_button(ui, "A → B", "A → B", "audio-small-btn");
    let ab_spacer = boxed(H, 0, "");
    ab_spacer.set_hexpand(true);
    ab_row.append(&ab_spacer);
    ab_row.append(&save_a);
    ab_row.append(&save_b);
    ab_row.append(&apply_a);
    ab_row.append(&apply_b);
    ab_row.append(&copy_ab);
    right.append(&ab_row);
    {
        let st = st.clone();
        save_a.connect_clicked(move |_| ab_save(&st, 0));
    }
    {
        let st = st.clone();
        save_b.connect_clicked(move |_| ab_save(&st, 1));
    }
    {
        let st = st.clone();
        apply_a.connect_clicked(move |_| ab_apply(&st, 0));
    }
    {
        let st = st.clone();
        apply_b.connect_clicked(move |_| ab_apply(&st, 1));
    }
    {
        let st = st.clone();
        copy_ab.connect_clicked(move |_| ab_copy_a_to_b(&st));
    }

    // Medição em tempo real (Peak / RMS / Gain Reduction).
    let meter_panel = boxed(V, 6, "live-subpanel fx-meter-panel");
    let meter_head = boxed(H, 8, "");
    let mt = tr_label(ui, "Medição em Tempo Real", "Real-Time Metering", "audio-section-title");
    mt.set_hexpand(true);
    meter_head.append(&mt);
    st.meter_peak_lbl.add_css_class("fx-meter-label");
    st.meter_rms_lbl.add_css_class("fx-meter-label");
    st.meter_gr_lbl.add_css_class("fx-meter-label");
    meter_head.append(&st.meter_peak_lbl);
    meter_head.append(&st.meter_rms_lbl);
    meter_head.append(&st.meter_gr_lbl);
    meter_panel.append(&meter_head);
    st.fx_meters.set_content_height(64);
    st.fx_meters.set_hexpand(true);
    meter_panel.append(&st.fx_meters);
    let legend = boxed(H, 12, "");
    let lp = label(t(st, "■ Peak", "■ Peak"), "fx-legend-peak");
    let lr = label(t(st, "■ RMS", "■ RMS"), "fx-legend-rms");
    let lg = label(t(st, "■ Gain Reduction (0–24 dB)", "■ Gain Reduction (0–24 dB)"), "fx-legend-gr");
    legend.append(&lp);
    legend.append(&lr);
    legend.append(&lg);
    meter_panel.append(&legend);
    right.append(&meter_panel);

    st.fx_message.add_css_class("audio-note");
    st.fx_message.set_wrap(true);
    st.fx_message.set_xalign(0.0);
    right.append(&st.fx_message);

    body.append(&right);
    content.append(&body);
    page.set_child(Some(&content));

    // Dropdown de canal.
    {
        let st = st.clone();
        let __w = st.fx_channel_dd.clone();
        __w.connect_selected_notify(move |dd| {
            let ch = (dd.selected() as usize).min(audio::CHANNELS - 1);
            st.fx_channel.set(ch);
            let max_fx = fx_count_for_ch(ch);
            if st.selected_fx.get() >= max_fx {
                st.selected_fx.set(0);
            }
            st.fx_message.set_text("");
            rebuild_fx_list(&st);
            rebuild_fx_editor(&st);
        });
    }

    // Botões da engine.
    {
        let st = st.clone();
        start_btn.connect_clicked(move |_| {
            let cfg = st.draft.borrow().cfg.clone();
            let backend = audio::BackendConfig {
                input_device: cfg.selected_device_id.clone(),
                desktop_device: "@DEFAULT_MONITOR@".into(),
                output_device: cfg.selected_output_id.clone(),
            };
            match st.engine.start_real(&backend) {
                Ok(()) => st.fx_message.set_text(t(
                    &st,
                    "Engine de monitoramento real iniciada. Para ouvir, ative \"Monitorar\" em Mic/Aux ou Desktop no mixer (o Master precisa estar ativo).",
                    "Live monitoring engine started. To listen, enable \"Monitor\" on Mic/Aux or Desktop in the mixer (Master must be active).",
                )),
                Err(e) => st.fx_message.set_text(&if st.lang_pt {
                    format!("Não foi possível iniciar o monitoramento real: {}", e)
                } else {
                    format!("Could not start live monitoring: {}", e)
                }),
            }
            update_engine_status(&st);
        });
    }
    {
        let st = st.clone();
        tone_btn.connect_clicked(move |_| {
            let out = st.draft.borrow().cfg.selected_output_id.clone();
            match st.engine.start_tone(&out) {
                Ok(()) => st.fx_message.set_text(t(
                    &st,
                    "Tom de teste de 440 Hz ativo na cadeia DSP (útil para conferir medidores e efeitos).",
                    "440 Hz test tone running through the DSP chain (useful to check meters and effects).",
                )),
                Err(e) => st.fx_message.set_text(&format!("{}", e)),
            }
            update_engine_status(&st);
        });
    }
    {
        let st = st.clone();
        stop_btn.connect_clicked(move |_| {
            st.engine.stop();
            st.fx_message.set_text(t(&st, "Engine DSP parada.", "DSP engine stopped."));
            update_engine_status(&st);
        });
    }

    // Desenho dos medidores (lê snapshot atómico; nunca bloqueia a UI).
    {
        let st = st.clone();
        st.fx_meters.set_draw_func(move |_, cr, w, h| {
            let ch = st.fx_channel.get().min(audio::CHANNELS - 1);
            let m = st.engine.meters(ch);
            draw_meter_bars(cr, w as f64, h as f64, m);
        });
    }

    rebuild_fx_list(st);
    rebuild_fx_editor(st);
    update_engine_status(st);
    st.meter_peak_lbl.set_text("Peak  −∞ dB");
    st.meter_rms_lbl.set_text("RMS  −∞ dB");
    st.meter_gr_lbl.set_text("GR  0.0 dB");
    page
}

// ---------------------------------------------------------------------------
// Janela "Configuração de Áudio"
// ---------------------------------------------------------------------------

pub fn open_audio_config_window(ui: &Ui, initial_tab: usize) {
    open_audio_config_window_at(ui, initial_tab, None);
}

/// Abre a janela de Configuração de Áudio diretamente em Efeitos (DSP),
/// com o canal e o efeito indicados selecionados.
pub fn open_audio_config_fx(ui: &Ui, ch: usize, fx: usize) {
    let ch = ch.min(audio::CHANNELS - 1);
    let fx = fx.min(audio::FX_COUNT - 1);
    open_audio_config_window_at(ui, 3, Some((ch, fx)));
}

fn open_audio_config_window_at(ui: &Ui, initial_tab: usize, fx_target: Option<(usize, usize)>) {
    if let Some(w) = ui.audio_config_dialog.borrow().as_ref() {
        w.present();
        return;
    }
    let pt = ui.settings.borrow().language_pt;
    let mut cfg = ui.settings.borrow().audio.clone();
    cfg.normalize();

    let (devices, output_devices) = detect_audio_devices();
    if !devices.iter().any(|d| d.id == cfg.selected_device_id) {
        cfg.selected_device_id = devices.first().map(|d| d.id.clone()).unwrap_or_else(|| "default".into());
    }
    if !output_devices.iter().any(|d| d.id == cfg.selected_output_id) {
        cfg.selected_output_id = output_devices.first().map(|d| d.id.clone()).unwrap_or_else(|| "default".into());
    }
    let (midi_devices, midi_status) = detect_midi_devices(pt);
    let drivers = detect_drivers();

    let draft = Rc::new(RefCell::new(AudioDraft {
        cfg,
        devices,
        output_devices,
        midi_devices,
        drivers,
        midi_status,
        driver_query: String::new(),
    }));

    let win = gtk::Window::builder()
        .title(tr_text(ui, "Configuração de Áudio", "Audio Configuration"))
        .modal(true)
        .default_width(960)
        .default_height(820)
        .build();
    let root = boxed(V, 10, "panel");
    root.add_css_class("lc-root");
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_margin_start(12);
    root.set_margin_end(12);

    let title = tr_label(ui, "Configuração de Áudio", "Audio Configuration", "title");
    root.append(&title);
    let subtitle = tr_label(
        ui,
        "Dispositivos, MIDI, drivers e cadeia de efeitos em tempo real. Confirme para salvar em settings.json; Cancelar descarta o rascunho.",
        "Devices, MIDI, drivers and the real-time effects chain. Confirm to save to settings.json; Cancel discards the draft.",
        "dim",
    );
    subtitle.set_wrap(true);
    subtitle.set_xalign(0.0);
    root.append(&subtitle);

    let notebook = gtk::Notebook::new();
    notebook.set_hexpand(true);
    notebook.set_vexpand(true);
    notebook.set_scrollable(true);
    root.append(&notebook);

    let status = label("", "audio-note live-hint");
    status.set_wrap(true);
    status.set_xalign(0.0);
    root.append(&status);

    // Widgets criados antes do estado para que as páginas se liguem a ele.
    let input_dd = gtk::DropDown::from_strings(&["Padrão"]);
    let output_dd = gtk::DropDown::from_strings(&["Padrão"]);
    let mode_dd = gtk::DropDown::from_strings(&["Lossy", "Lossless"]);
    let lossy_dd = gtk::DropDown::from_strings(&["AAC"]);
    let lossless_dd = gtk::DropDown::from_strings(&["WAV"]);
    let channels_dd = gtk::DropDown::from_strings(&["Mono", "Estéreo"]);
    // O ajustamento guarda o índice do preset (0..N-1) e o spin mostra Hz.
    let sr_default_idx = option_index(&AUDIO_SAMPLE_RATE_OPTIONS, 48_000.0) as f64;
    let sr_adj = gtk::Adjustment::new(
        sr_default_idx,
        0.0,
        AUDIO_SAMPLE_RATE_OPTIONS.len().saturating_sub(1) as f64,
        1.0,
        1.0,
        0.0,
    );
    let sr_scale = gtk::Scale::new(H, Some(&sr_adj));
    sr_scale.set_draw_value(false);
    sr_scale.set_hexpand(true);
    sr_scale.set_digits(0);
    sr_scale.set_tooltip_text(Some("Duplo clique: restaurar padrão (48000 Hz)"));
    for (mark_hz, mark_label) in [(44_100u32, "44,1k"), (48_000, "48k"), (96_000, "96k")] {
        let idx = option_index(&AUDIO_SAMPLE_RATE_OPTIONS, mark_hz as f64) as f64;
        sr_scale.add_mark(idx, gtk::PositionType::Bottom, Some(mark_label));
    }
    let sr_spin = option_spin_button(&sr_adj, &AUDIO_SAMPLE_RATE_OPTIONS);
    sr_spin.set_tooltip_text(Some("Duplo clique: restaurar padrão (48000 Hz)"));
    let bit_depth_dd = gtk::DropDown::from_strings(AUDIO_BIT_DEPTH_OPTIONS[..2].as_ref());
    let latency_dd = gtk::DropDown::from_strings(&["5–10 ms"]);
    let bitrate_dd = gtk::DropDown::from_strings(&["320 kbps"]);
    let buffer_dd = gtk::DropDown::from_strings(&["256 samples"]);
    let av_audio_adj = gtk::Adjustment::new(0.0, -2000.0, 2000.0, 10.0, 100.0, 0.0);
    let av_audio_spin = gtk::SpinButton::new(Some(&av_audio_adj), 10.0, 0);
    av_audio_spin.set_numeric(true);
    av_audio_spin.set_width_chars(7);
    av_audio_spin.set_tooltip_text(Some(if pt {
        "Positivo atrasa o áudio; negativo adianta (duplo clique: 0 ms)"
    } else {
        "Positive delays audio; negative advances (double-click: 0 ms)"
    }));
    let av_video_adj = gtk::Adjustment::new(0.0, -2000.0, 2000.0, 10.0, 100.0, 0.0);
    let av_video_spin = gtk::SpinButton::new(Some(&av_video_adj), 10.0, 0);
    av_video_spin.set_numeric(true);
    av_video_spin.set_width_chars(7);
    av_video_spin.set_tooltip_text(Some(if pt {
        "Positivo atrasa o vídeo; negativo adianta (duplo clique: 0 ms)"
    } else {
        "Positive delays video; negative advances (double-click: 0 ms)"
    }));

    let sum_device = label("", "audio-summary-value");
    let sum_output = label("", "audio-summary-value");
    let sum_format = label("", "audio-summary-value");
    let sum_quality = label("", "audio-summary-value");
    let sum_latency = label("", "audio-summary-value");
    let sum_sync = label("", "audio-summary-value");
    let sum_backend = label("", "audio-summary-value");

    let midi_backend_dd = gtk::DropDown::from_strings(&["MIDI"]);
    let midi_status_lbl = label("", "audio-note");
    let midi_list = boxed(V, 6, "");

    let driver_backend_dd = gtk::DropDown::from_strings(&["Driver"]);
    let driver_search = gtk::Entry::new();
    let driver_status_lbl = label("", "audio-note");
    let driver_list = boxed(V, 6, "");

    let init_ch = fx_target.map(|(c, _)| c.min(audio::CHANNELS - 1)).unwrap_or(0);
    let init_fx = fx_target
        .map(|(_, f)| f.min(fx_count_for_ch(init_ch).saturating_sub(1)))
        .unwrap_or(0);
    let fx_channel_dd = gtk::DropDown::from_strings(&["Mic/Aux", "Desktop", "Master"]);
    fx_channel_dd.set_selected(init_ch as u32);
    let fx_list = boxed(V, 4, "");
    let fx_editor = boxed(V, 8, "");
    let fx_meters = gtk::DrawingArea::new();
    let meter_peak_lbl = label("Peak  −∞ dB", "fx-meter-label");
    let meter_rms_lbl = label("RMS  −∞ dB", "fx-meter-label");
    let meter_gr_lbl = label("GR  0.0 dB", "fx-meter-label");
    let engine_status_lbl = label("", "audio-note");
    let fx_message = label("", "audio-note");

    let st = AudioDialogState {
        ui: ui.clone(),
        window: win.clone(),
        draft,
        updating: Rc::new(Cell::new(false)),
        alive: Rc::new(Cell::new(true)),
        lang_pt: pt,
        engine: ui.audio_engine.clone(),
        status: status.clone(),
        input_dd,
        output_dd,
        device_note: label("", "audio-note"),
        output_note: label("", "audio-note"),
        mode_dd,
        lossy_dd,
        lossless_dd,
        channels_dd,
        sr_adj,
        sr_scale,
        sr_spin,
        bit_depth_dd,
        latency_dd,
        bitrate_dd,
        buffer_dd,
        av_audio_adj,
        av_audio_spin,
        av_video_adj,
        av_video_spin,
        sum_device,
        sum_output,
        sum_format,
        sum_quality,
        sum_latency,
        sum_sync,
        sum_backend,
        midi_backend_dd,
        midi_status_lbl,
        midi_list,
        driver_backend_dd,
        driver_search,
        driver_status_lbl,
        driver_list,
        fx_channel_dd,
        fx_channel: Rc::new(Cell::new(init_ch)),
        selected_fx: Rc::new(Cell::new(init_fx)),
        fx_list,
        fx_editor,
        fx_meters,
        meter_peak_lbl,
        meter_rms_lbl,
        meter_gr_lbl,
        engine_status_lbl,
        fx_message,
        ab_a: Rc::new(RefCell::new(None)),
        ab_b: Rc::new(RefCell::new(None)),
    };

    let p_dev = build_devices_page(&st);
    let p_midi = build_midi_page(&st);
    let p_drv = build_drivers_page(&st);
    let p_fx = build_fx_page(&st);
    notebook.append_page(&p_dev, Some(&tr_label(ui, "Dispositivos", "Devices", "audio-tab-label")));
    notebook.append_page(&p_midi, Some(&tr_label(ui, "MIDI", "MIDI", "audio-tab-label")));
    notebook.append_page(&p_drv, Some(&tr_label(ui, "Drivers", "Drivers", "audio-tab-label")));
    notebook.append_page(&p_fx, Some(&tr_label(ui, "Efeitos (DSP)", "Effects (DSP)", "audio-tab-label")));
    notebook.set_current_page(Some(initial_tab.min(3) as u32));

    // Rodapé: Cancelar / Confirmar.
    let buttons = boxed(H, 8, "audio-dialog-buttons");
    let spacer = boxed(H, 0, "");
    spacer.set_hexpand(true);
    buttons.append(&spacer);
    let cancel_btn = tr_button(ui, "Cancelar", "Cancel", "");
    let confirm_btn = tr_button(ui, "Confirmar", "Confirm", "accent");
    buttons.append(&cancel_btn);
    buttons.append(&confirm_btn);
    root.append(&buttons);

    {
        let w = win.clone();
        cancel_btn.connect_clicked(move |_| w.close());
    }
    {
        let st = st.clone();
        confirm_btn.connect_clicked(move |_| {
            // Coleta o estado atual da engine e valida seleções contra a lista detectada.
            let mut cfg = st.draft.borrow().cfg.clone();
            let (devs, outs) = {
                let d = st.draft.borrow();
                (d.devices.clone(), d.output_devices.clone())
            };
            if !devs.iter().any(|d| d.id == cfg.selected_device_id) {
                cfg.selected_device_id = devs.first().map(|d| d.id.clone()).unwrap_or_else(|| "default".into());
            }
            if !outs.iter().any(|d| d.id == cfg.selected_output_id) {
                cfg.selected_output_id = outs.first().map(|d| d.id.clone()).unwrap_or_else(|| "default".into());
            }
            cfg.fx = snapshot_audio_fx(&st.engine);
            cfg.normalize();

            let mut next = st.ui.settings.borrow().clone();
            next.audio = cfg.clone();
            match save_settings(&next) {
                Ok(()) => {
                    // Guarda o cfg final no rascunho: o handler de fecho reaplica o mesmo FX.
                    st.draft.borrow_mut().cfg = cfg.clone();
                    apply_settings(&st.ui, &next);
                    // Aplica os dispositivos escolhidos à captura em curso (ou
                    // inicia a captura para os medidores se estava parada).
                    match st.ui.audio_engine.mode() {
                        audio::EngineMode::Real => {
                            let backend = audio_backend_for_settings(&cfg);
                            let _ = st.ui.audio_engine.start_real(&backend);
                        }
                        audio::EngineMode::Stopped => {
                            let _ = ensure_audio_metering_engine(&st.ui);
                        }
                        audio::EngineMode::Tone => {}
                    }
                    st.status.set_text(tr_text(&st.ui, "Configurações de áudio salvas.", "Audio settings saved."));
                    st.window.close();
                }
                Err(e) => {
                    st.status.set_text(&if st.lang_pt {
                        format!("Não foi possível salvar as configurações: {}", e)
                    } else {
                        format!("Could not save settings: {}", e)
                    });
                }
            }
        });
    }
    {
        let (ui2, w2, st2) = (ui.clone(), win.clone(), st.clone());
        win.connect_close_request(move |_| {
            st2.alive.set(false);
            // Fechar a janela não desliga a captura/medidores nem o
            // monitoramento do mixer; apenas um tom de teste é interrompido.
            if st2.engine.mode() == audio::EngineMode::Tone {
                st2.engine.stop();
                let _ = ensure_audio_metering_engine(&st2.ui);
            }
            // Cancelar/fechar descarta alterações de FX; após Confirmar, o
            // rascunho já contém o snapshot salvo, então reaplicar é inofensivo.
            apply_audio_fx(&st2.engine, &st2.draft.borrow().cfg.fx);
            st2.ui.sync_audio_fx_controls();
            let mut guard = ui2.audio_config_dialog.borrow_mut();
            if guard.as_ref().map(|x| x == &w2).unwrap_or(false) {
                *guard = None;
            }
            glib::Propagation::Proceed
        });
    }

    // Atualização periódica dos medidores e do estado da engine (50 ms).
    {
        let st_m = st.clone();
        glib::timeout_add_local(Duration::from_millis(50), move || {
            if !st_m.alive.get() {
                return glib::ControlFlow::Break;
            }
            let ch = st_m.fx_channel.get().min(audio::CHANNELS - 1);
            let m = st_m.engine.meters(ch);
            st_m.meter_peak_lbl.set_text(&format!("Peak  {}", fmt_db(m.peak)));
            st_m.meter_rms_lbl.set_text(&format!("RMS  {}", fmt_db(m.rms)));
            st_m.meter_gr_lbl.set_text(&format!("GR  {:.1} dB", m.gr.max(0.0)));
            st_m.fx_meters.queue_draw();
            update_engine_status(&st_m);
            glib::ControlFlow::Continue
        });
    }

    win.set_child(Some(&root));
    win.set_default_widget(Some(&confirm_btn));
    keep_window(ui, win.clone());
    esc_closes(&win);
    *ui.audio_config_dialog.borrow_mut() = Some(win.clone());
    win.present();
}
