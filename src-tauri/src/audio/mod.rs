// Livecore Studio V1.2 — hub de áudio nativo (fora da WebView).
//
// Fontes:
//  - microfone: `parec --device=<mic> --format=s16le --rate=48000 --channels=2 --latency-msec=20`
//  - desktop:   `parec --device=@DEFAULT_MONITOR@ ...`
//  - modo sintético de teste (LIVECORE_E2E_AUDIO=synthetic): senoide de 440 Hz gerada
//    internamente no anel do microfone; nenhum dispositivo real é aberto.
//
// Cada fonte escreve em um anel circular de 1 s (48 kHz/estéreo/s16le) com descarte do
// quadro mais antigo quando cheio (latest wins). Um misturador interno roda a 50 Hz
// (blocos de 20 ms): atualiza os VU meters, alimenta o anel de mixagem (consumido pelo
// motor de saída quando há gravação/transmissão) e envia o monitoramento local
// (`pacat --playback`) para a saída escolhida quando o botão "Monitorar" está ativo.
// O WebView nunca toca PCM.

use parking_lot::Mutex;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{Read, Write};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: usize = 2;
/// 20 ms = 960 amostras por canal = 1920 amostras intercaladas.
pub const BLOCK_SAMPLES: usize = 960 * CHANNELS;
pub const RING_CAP: usize = SAMPLE_RATE as usize * CHANNELS; // 1 segundo
const AUDIO_TICK: Duration = Duration::from_millis(20);
const MONITOR_RETRY: Duration = Duration::from_millis(2000);

pub struct Ring {
    inner: Mutex<RingInner>,
    pub overruns: AtomicU32,
}

struct RingInner {
    buf: Vec<i16>,
    head: usize, // índice do elemento mais antigo
    len: usize,
}

impl Ring {
    pub fn new(cap: usize) -> Arc<Self> {
        Arc::new(Ring {
            inner: Mutex::new(RingInner { buf: vec![0i16; cap], head: 0, len: 0 }),
            overruns: AtomicU32::new(0),
        })
    }

    pub fn push(&self, data: &[i16]) {
        let mut g = self.inner.lock();
        let cap = g.buf.len().max(1);
        if data.is_empty() {
            return;
        }
        if data.len() >= cap {
            let start = data.len() - cap;
            let n = cap;
            let h = g.head;
            for i in 0..n {
                g.buf[(h + i) % cap] = data[start + i];
            }
            g.head = h;
            if g.len > 0 {
                self.overruns.fetch_add(1, Ordering::Relaxed);
            }
            g.len = cap;
            return;
        }
        let overflow = (g.len + data.len()).saturating_sub(cap);
        if overflow > 0 {
            g.head = (g.head + overflow) % cap;
            g.len -= overflow;
            self.overruns.fetch_add(1, Ordering::Relaxed);
        }
        let tail = (g.head + g.len) % cap;
        for (i, s) in data.iter().enumerate() {
            g.buf[(tail + i) % cap] = *s;
        }
        g.len += data.len();
    }

    /// Consome até `out.len()` amostras; se faltar áudio, completa com silêncio.
    /// Retorna quantas amostras reais foram lidas.
    pub fn pop(&self, out: &mut [i16]) -> usize {
        let mut g = self.inner.lock();
        let cap = g.buf.len();
        let n = out.len().min(g.len);
        for i in 0..n {
            out[i] = g.buf[(g.head + i) % cap];
        }
        for v in out.iter_mut().skip(n) {
            *v = 0;
        }
        g.head = (g.head + n) % cap;
        g.len -= n;
        n
    }

    pub fn len(&self) -> usize {
        self.inner.lock().len
    }

    pub fn clear(&self) {
        let mut g = self.inner.lock();
        g.head = 0;
        g.len = 0;
    }

    /// Mantém apenas as `keep` amostras mais recentes (descarta o áudio antigo).
    pub fn trim_newest(&self, keep: usize) {
        let mut g = self.inner.lock();
        let cap = g.buf.len();
        if g.len > keep {
            g.head = (g.head + g.len - keep) % cap;
            g.len = keep;
        }
    }
}

struct ProcHandle {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

enum SrcState {
    Off,
    Proc(ProcHandle),
    Synth(ProcHandle),
}

#[derive(Clone, Default)]
pub struct MixParams {
    pub mic_gain: f32,
    pub desk_gain: f32,
    pub master_gain: f32,
    pub mic_mute: bool,
    pub desk_mute: bool,
    pub master_mute: bool,
    pub mic_mono: bool,
    pub desk_mono: bool,
}

impl MixParams {
    pub fn sanitize(mut self) -> Self {
        self.mic_gain = self.mic_gain.clamp(0.0, 4.0);
        self.desk_gain = self.desk_gain.clamp(0.0, 4.0);
        self.master_gain = self.master_gain.clamp(0.0, 4.0);
        self
    }
}

/// Configuração do monitoramento local (botão "Monitorar" do mixer).
#[derive(Clone, Debug, PartialEq, Eq)]
struct MonitorCfg {
    /// "Monitorar" do Master libera o som no monitor (trava de segurança da UI).
    master: bool,
    mic: bool,
    desk: bool,
    /// Saída escolhida: "default" (segue a saída padrão) ou nome de um sink do PulseAudio/PipeWire.
    output: String,
    /// Fonte usada pelo canal Desktop (para não gerar realimentação quando a saída do
    /// monitoramento é o mesmo sink que está sendo capturado).
    desk_device: String,
}

impl Default for MonitorCfg {
    fn default() -> Self {
        MonitorCfg {
            master: false,
            mic: false,
            desk: false,
            output: "default".to_string(),
            desk_device: "@DEFAULT_MONITOR@".to_string(),
        }
    }
}

#[derive(Clone, Debug)]
struct MonitorPlan {
    active: bool,
    key: String,
    /// Valor de `--device=` do pacat ("@DEFAULT_SINK@" ou o nome do sink).
    sink_arg: String,
    include_mic: bool,
    include_desk: bool,
    note: String,
}

fn resolve_monitor_plan(cfg: &MonitorCfg) -> MonitorPlan {
    let out_raw = cfg.output.trim();
    let sink_arg = if out_raw.is_empty() || out_raw == "default" || out_raw == "@DEFAULT_SINK@" {
        "@DEFAULT_SINK@".to_string()
    } else {
        out_raw.to_string()
    };
    let active = cfg.master && (cfg.mic || cfg.desk);
    if !active {
        return MonitorPlan {
            active: false,
            key: String::new(),
            sink_arg,
            include_mic: false,
            include_desk: false,
            note: String::new(),
        };
    }
    let dd = cfg.desk_device.trim();
    let need_default = sink_arg == "@DEFAULT_SINK@" || dd.is_empty() || dd == "@DEFAULT_MONITOR@";
    let default_sink = if need_default { run_short("pactl", &["get-default-sink"]) } else { String::new() };
    let effective_sink = if sink_arg == "@DEFAULT_SINK@" {
        if default_sink.is_empty() { sink_arg.clone() } else { default_sink.clone() }
    } else {
        sink_arg.clone()
    };
    let desk_sink = if dd.is_empty() || dd == "@DEFAULT_MONITOR@" {
        default_sink.clone()
    } else if let Some(s) = dd.strip_suffix(".monitor") {
        s.to_string()
    } else {
        String::new()
    };
    let loop_risk = cfg.desk && !desk_sink.is_empty() && effective_sink == desk_sink;
    let include_desk = cfg.desk && !loop_risk;
    let include_mic = cfg.mic;
    let key = format!("{}|mic={}|desk={}", sink_arg, include_mic, include_desk);
    let note = if loop_risk {
        "canal Desktop omitido do monitoramento (saída = fonte capturada; evita realimentação)".to_string()
    } else {
        String::new()
    };
    MonitorPlan { active, key, sink_arg, include_mic, include_desk, note }
}

struct MonitorOut {
    key: String,
    child: Child,
    stdin: Option<ChildStdin>,
}

impl MonitorOut {
    fn spawn(key: &str, sink_arg: &str) -> Result<Self, String> {
        let pacat = crate::util::find_program("pacat").unwrap_or_else(|| "pacat".to_string());
        let mut child = Command::new(&pacat)
            .args([
                "--playback",
                "--raw",
                "--format=s16le",
                "--rate=48000",
                "--channels=2",
                "--latency-msec=30",
                &format!("--device={}", sink_arg),
                "--client-name=Livecore Studio Monitor",
                "--stream-name=Monitoramento",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("falha ao iniciar pacat ({}): {}", pacat, e))?;
        let stdin = child.stdin.take();
        Ok(MonitorOut { key: key.to_string(), child, stdin })
    }

    fn write(&mut self, pcm: &[u8]) -> std::io::Result<()> {
        match self.stdin.as_mut() {
            Some(s) => {
                s.write_all(pcm)?;
                s.flush()
            }
            None => Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "stdin do pacat indisponível")),
        }
    }

    fn is_dead(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(Some(_)) | Err(_))
    }
}

impl Drop for MonitorOut {
    fn drop(&mut self) {
        // Fecha o stdin (EOF): o pacat encerra sozinho; se demorar, mata o processo.
        self.stdin.take();
        let deadline = Instant::now() + Duration::from_millis(80);
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) | Err(_) => return,
                Ok(None) => {
                    if Instant::now() >= deadline {
                        break;
                    }
                    thread::sleep(Duration::from_millis(5));
                }
            }
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub struct AudioHub {
    rings: [Arc<Ring>; 2], // 0 = mic, 1 = desktop
    /// PCM já mixado (s16le intercalado) produzido pelo misturador a 50 Hz e consumido
    /// pela thread de áudio da sessão ativa.
    mix_ring: Arc<Ring>,
    mix_params: Mutex<MixParams>,
    sources: Mutex<[SrcState; 2]>,
    keys: Mutex<[Option<String>; 2]>,
    monitor_cfg: Mutex<MonitorCfg>,
    levels_cb: Mutex<Option<Arc<dyn Fn(Value) + Send + Sync>>>,
    synthetic: bool,
    pub mic_rms: AtomicU32,
    pub desk_rms: AtomicU32,
    pub mix_rms: AtomicU32,
    pub mon_rms: AtomicU32,
}

impl AudioHub {
    pub fn new() -> Arc<Self> {
        let synthetic = std::env::var("LIVECORE_E2E_AUDIO").map(|v| v.eq_ignore_ascii_case("synthetic")).unwrap_or(false);
        let hub = Arc::new(AudioHub {
            rings: [Ring::new(RING_CAP), Ring::new(RING_CAP)],
            mix_ring: Ring::new(RING_CAP),
            mix_params: Mutex::new(MixParams::default()),
            sources: Mutex::new([SrcState::Off, SrcState::Off]),
            keys: Mutex::new([None, None]),
            monitor_cfg: Mutex::new(MonitorCfg::default()),
            levels_cb: Mutex::new(None),
            synthetic,
            mic_rms: AtomicU32::new(0),
            desk_rms: AtomicU32::new(0),
            mix_rms: AtomicU32::new(0),
            mon_rms: AtomicU32::new(0),
        });
        spawn_mixer(&hub);
        hub
    }

    /// Registra o callback que recebe os níveis (VU) a cada ~60 ms.
    pub fn set_levels_callback(&self, cb: Arc<dyn Fn(Value) + Send + Sync>) {
        *self.levels_cb.lock() = Some(cb);
    }

    pub fn is_synthetic(&self) -> bool {
        self.synthetic
    }

    fn rms_f32(v: f32) -> u32 {
        v.clamp(0.0, 10.0).to_bits()
    }

    fn f32_of(bits: u32) -> f32 {
        f32::from_bits(bits)
    }

    pub fn levels(&self) -> Value {
        json!({
            "mic": Self::f32_of(self.mic_rms.load(Ordering::Relaxed)),
            "desk": Self::f32_of(self.desk_rms.load(Ordering::Relaxed)),
            "master": Self::f32_of(self.mix_rms.load(Ordering::Relaxed)),
            "synthetic": self.synthetic,
        })
    }

    /// (Re)configura as fontes e o monitoramento conforme o mixer/UI.
    pub fn apply(&self, cfg: &Value) {
        let mic = cfg.get("mic").cloned().unwrap_or(Value::Null);
        let desktop = cfg.get("desktop").cloned().unwrap_or(Value::Null);
        self.apply_one(0, &mic, "@DEFAULT_SOURCE@");
        self.apply_one(1, &desktop, "@DEFAULT_MONITOR@");
        // Ganhos/mute/mono do mixer: usados pelo misturador interno (VU + monitoramento)
        // mesmo quando nenhuma sessão de gravação/transmissão está ativa.
        if let Some(m) = cfg.get("mix") {
            let f = |k: &str, def: f32| m.get(k).and_then(|v| v.as_f64()).map(|v| v as f32).unwrap_or(def);
            let b = |k: &str| m.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
            let next = MixParams {
                mic_gain: f("mic_gain", 0.85),
                desk_gain: f("desk_gain", 0.78),
                master_gain: f("master_gain", 0.95),
                mic_mute: b("mic_mute"),
                desk_mute: b("desk_mute"),
                master_mute: b("master_mute"),
                mic_mono: b("mic_mono"),
                desk_mono: b("desk_mono"),
            }
            .sanitize();
            *self.mix_params.lock() = next;
        }
        // `audio_update` (reload de dispositivo) pode vir sem o bloco "monitor": nesse
        // caso preservamos a configuração vigente para não desligar o monitoramento.
        if let Some(mon) = cfg.get("monitor") {
            let b = |k: &str| mon.get(k).and_then(|v| v.as_bool()).unwrap_or(false);
            let s = |k: &str, def: &str| {
                mon.get(k)
                    .and_then(|v| v.as_str())
                    .map(|v| v.trim())
                    .filter(|v| !v.is_empty())
                    .unwrap_or(def)
                    .to_string()
            };
            let desk_dev = desktop
                .get("device")
                .and_then(|v| v.as_str())
                .map(|v| v.trim())
                .filter(|v| !v.is_empty())
                .unwrap_or("@DEFAULT_MONITOR@")
                .to_string();
            let next = MonitorCfg {
                master: b("master"),
                mic: b("mic"),
                desk: b("desk"),
                output: s("output", "default"),
                desk_device: desk_dev,
            };
            let mut cur = self.monitor_cfg.lock();
            if *cur != next {
                *cur = next;
            }
        }
    }

    fn apply_one(&self, idx: usize, spec: &Value, default_dev: &str) {
        let enabled = spec.get("enabled").and_then(|v| v.as_bool()).unwrap_or(false);
        let dev = spec
            .get("device")
            .and_then(|v| v.as_str())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| default_dev.to_string());
        let desired = if self.synthetic {
            // Modo de teste: nunca abre dispositivos reais.
            if idx == 0 && enabled { Some("synthetic".to_string()) } else { None }
        } else if enabled {
            Some(format!("parec:{}", dev))
        } else {
            None
        };
        // Segura o lock de `keys` durante a reconciliação para evitar corrida entre threads.
        let cur = self.keys.lock()[idx].clone();
        if cur == desired {
            return;
        }
        self.reconcile(idx, desired);
    }

    fn reconcile(&self, idx: usize, desired: Option<String>) {
        let mut keys = self.keys.lock();
        if keys[idx] == desired {
            return;
        }
        // Para a fonte atual
        let prev = {
            let mut sources = self.sources.lock();
            std::mem::replace(&mut sources[idx], SrcState::Off)
        };
        match prev {
            SrcState::Proc(h) | SrcState::Synth(h) => stop_handle(h),
            SrcState::Off => {}
        }
        keys[idx] = desired.clone();
        let Some(key) = desired else { return };
        let ring = self.rings[idx].clone();
        let handle = if key == "synthetic" {
            spawn_synth(ring)
        } else {
            let dev = key.strip_prefix("parec:").unwrap_or("@DEFAULT_SOURCE@").to_string();
            spawn_parec(ring, &dev)
        };
        let mut sources = self.sources.lock();
        sources[idx] = handle;
    }

}

fn stop_handle(h: ProcHandle) {
    h.stop.store(true, Ordering::Relaxed);
    if let Some(t) = h.thread {
        let _ = t.join();
    }
}

fn spawn_synth(ring: Arc<Ring>) -> SrcState {
    let stop = Arc::new(AtomicBool::new(false));
    let st = stop.clone();
    let t = thread::Builder::new().name("lc-audio-synth".into()).spawn(move || {
        let mut phase: f32 = 0.0;
        let step = 2.0 * std::f32::consts::PI * 440.0 / SAMPLE_RATE as f32;
        let mut n: u64 = 0;
        while !st.load(Ordering::Relaxed) {
            let mut block = vec![0i16; BLOCK_SAMPLES];
            for i in 0..960 {
                let s = (phase.sin() * 0.18 * 32767.0) as i16;
                let s2 = ((phase * 1.5).sin() * 0.06 * 32767.0) as i16;
                let v = s.saturating_add(s2);
                block[i * 2] = v;
                block[i * 2 + 1] = v;
                phase += step;
                if phase > std::f32::consts::TAU {
                    phase -= std::f32::consts::TAU;
                }
            }
            ring.push(&block);
            n += 1;
            let _ = n;
            thread::sleep(Duration::from_millis(20));
        }
    });
    SrcState::Synth(ProcHandle { stop, thread: t.ok() })
}

fn spawn_parec(ring: Arc<Ring>, device: &str) -> SrcState {
    let stop = Arc::new(AtomicBool::new(false));
    let st = stop.clone();
    let dev = device.to_string();
    let t = thread::Builder::new().name("lc-audio-parec".into()).spawn(move || {
        let parec = crate::util::find_program("parec").unwrap_or_else(|| "parec".to_string());
        let mut child: Child = match Command::new(&parec)
            .arg(format!("--device={}", dev))
            .args(["--format=s16le", "--rate=48000", "--channels=2", "--latency-msec=20"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(c) => c,
            Err(e) => {
                crate::util::log_line("audio", &format!("falha ao iniciar parec ({}): {}", dev, e));
                return;
            }
        };
        let Some(raw_out) = child.stdout.take() else {
            let _ = child.kill();
            let _ = child.wait();
            return;
        };
        // ManuallyDrop evita fechar o fd enquanto o File cuida da leitura.
        let raw_out = std::mem::ManuallyDrop::new(raw_out);
        let mut stdout = unsafe { File::from_raw_fd(raw_out.as_raw_fd()) };
        let mut raw = vec![0u8; 8192];
        while !st.load(Ordering::Relaxed) {
            match stdout.read(&mut raw) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let n = n - (n % 4);
                    let mut samples = Vec::with_capacity(n / 2);
                    for ch in raw[..n].chunks_exact(2) {
                        samples.push(i16::from_le_bytes([ch[0], ch[1]]));
                    }
                    ring.push(&samples);
                }
            }
        }
        // Encerra o parec (SIGTERM e, se preciso, kill).
        let _ = Command::new("kill").arg("-TERM").arg(child.id().to_string()).status();
        thread::sleep(Duration::from_millis(60));
        let _ = child.kill();
        let _ = child.wait();
        crate::util::log_line("audio", &format!("parec encerrado ({})", dev));
    });
    SrcState::Proc(ProcHandle { stop, thread: t.ok() })
}

impl AudioHub {
    /// Libera a sessão de saída: mantém só o bloco mais recente no anel de mixagem,
    /// para o encoder começar com latência mínima e sem áudio antigo acumulado.
    pub fn begin_session(&self) {
        self.mix_ring.trim_newest(BLOCK_SAMPLES);
    }

    /// Descarta o áudio mixado pendente (usado durante a pausa da sessão).
    pub fn flush_mix(&self) {
        self.mix_ring.clear();
    }

    /// Consome um bloco de 20 ms já mixado pelo misturador interno e devolve PCM
    /// s16le intercalado pronto para o pipe de áudio do FFmpeg. Também mantém os
    /// parâmetros do mixer atualizados para o misturador/monitoramento.
    pub fn next_mix_block(&self, p: &MixParams) -> Vec<u8> {
        *self.mix_params.lock() = p.clone().sanitize();
        let mut out = vec![0i16; BLOCK_SAMPLES];
        self.mix_ring.pop(&mut out);
        pcm_bytes(&out)
    }

    pub fn shutdown(&self) {
        *self.monitor_cfg.lock() = MonitorCfg::default();
        self.reconcile(0, None);
        self.reconcile(1, None);
    }
}

/// Mixa um bloco de 20 ms (mic/desktop) com os ganhos do mixer.
/// `use_mic`/`use_desk` permitem gerar o mix do monitoramento só com os canais
/// marcados em "Monitorar". Devolve as amostras e o RMS do bloco.
fn mix_pcm(mic: &[i16], desk: &[i16], p: &MixParams, use_mic: bool, use_desk: bool) -> (Vec<i16>, f32) {
    let mg = if p.mic_mute || !use_mic { 0.0 } else { p.mic_gain * 0.70 };
    let dg = if p.desk_mute || !use_desk { 0.0 } else { p.desk_gain * 0.70 };
    let master = if p.master_mute { 0.0 } else { p.master_gain };
    let frames = (BLOCK_SAMPLES / CHANNELS)
        .min(mic.len() / CHANNELS)
        .min(desk.len() / CHANNELS);
    let mut out = vec![0i16; frames * CHANNELS];
    let mut rms_acc: f64 = 0.0;
    for i in 0..frames {
        let (mut l, mut r) = (0f32, 0f32);
        if use_mic {
            let ml = mic[i * 2] as f32 / 32768.0;
            let mr = mic[i * 2 + 1] as f32 / 32768.0;
            if p.mic_mono {
                let m = (ml + mr) * 0.5;
                l += m * mg;
                r += m * mg;
            } else {
                l += ml * mg;
                r += mr * mg;
            }
        }
        if use_desk {
            let dl = desk[i * 2] as f32 / 32768.0;
            let dr = desk[i * 2 + 1] as f32 / 32768.0;
            if p.desk_mono {
                let m = (dl + dr) * 0.5;
                l += m * dg;
                r += m * dg;
            } else {
                l += dl * dg;
                r += dr * dg;
            }
        }
        l = (l * master).clamp(-1.0, 1.0);
        r = (r * master).clamp(-1.0, 1.0);
        rms_acc += (l as f64) * (l as f64) + (r as f64) * (r as f64);
        out[i * 2] = (l * 32767.0) as i16;
        out[i * 2 + 1] = (r * 32767.0) as i16;
    }
    let rms = if frames > 0 {
        ((rms_acc / (frames as f64 * 2.0)).sqrt()) as f32
    } else {
        0.0
    };
    (out, rms)
}

fn pcm_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

/// Misturador/monitor interno: roda continuamente a 50 Hz (20 ms).
/// - drena os anéis das fontes (mantém os VU meters vivos mesmo sem sessão);
/// - publica o mix no `mix_ring` para a sessão de gravação/transmissão;
/// - quando o monitoramento está ativo, envia o mix dos canais marcados para o
///   `pacat` ligado à saída escolhida (fones/caixas/Bluetooth).
fn spawn_mixer(hub: &Arc<AudioHub>) {
    let weak = Arc::downgrade(hub);
    let _ = thread::Builder::new().name("lc-audio-mixer".into()).spawn(move || {
        let mut next = Instant::now();
        let mut blocks: u64 = 0;
        let mut monitor: Option<MonitorOut> = None;
        let mut last_cfg: Option<MonitorCfg> = None;
        let mut last_plan: Option<MonitorPlan> = None;
        let mut last_fail_at: Option<Instant> = None;
        let mut last_fail_key = String::new();
        loop {
            let Some(h) = weak.upgrade() else { break };
            next += AUDIO_TICK;
            let mut mic = vec![0i16; BLOCK_SAMPLES];
            let mut desk = vec![0i16; BLOCK_SAMPLES];
            h.rings[0].pop(&mut mic);
            h.rings[1].pop(&mut desk);
            let p = h.mix_params.lock().clone().sanitize();
            h.mic_rms.store(AudioHub::rms_f32(rms_i16(&mic)), Ordering::Relaxed);
            h.desk_rms.store(AudioHub::rms_f32(rms_i16(&desk)), Ordering::Relaxed);
            let (full, mix_rms) = mix_pcm(&mic, &desk, &p, true, true);
            h.mix_rms.store(AudioHub::rms_f32(mix_rms), Ordering::Relaxed);
            h.mix_ring.push(&full);

            // ---- monitoramento local ----
            let cfg = h.monitor_cfg.lock().clone();
            if last_cfg.as_ref() != Some(&cfg) {
                last_plan = Some(resolve_monitor_plan(&cfg));
                last_cfg = Some(cfg);
                last_fail_at = None;
                last_fail_key.clear();
            }
            if let Some(plan) = last_plan.clone() {
                if plan.active {
                    let now = Instant::now();
                    let dead = match monitor.as_mut() {
                        Some(m) => m.key != plan.key || m.is_dead(),
                        None => true,
                    };
                    let backoff = monitor.is_none()
                        && last_fail_key == plan.key
                        && last_fail_at
                            .map(|t| now.duration_since(t) < MONITOR_RETRY)
                            .unwrap_or(false);
                    if dead && !backoff {
                        drop(monitor.take());
                        match MonitorOut::spawn(&plan.key, &plan.sink_arg) {
                            Ok(m) => {
                                let extra = if plan.note.is_empty() {
                                    String::new()
                                } else {
                                    format!(" — {}", plan.note)
                                };
                                crate::util::log_line(
                                    "audio",
                                    &format!(
                                        "monitor: ativo (saída={} mic={} desktop={}){}",
                                        plan.sink_arg, plan.include_mic, plan.include_desk, extra
                                    ),
                                );
                                monitor = Some(m);
                                last_fail_at = None;
                                last_fail_key.clear();
                            }
                            Err(e) => {
                                let should_log = last_fail_key != plan.key
                                    || last_fail_at
                                        .map(|t| now.duration_since(t) >= MONITOR_RETRY)
                                        .unwrap_or(true);
                                if should_log {
                                    crate::util::log_line("audio", &format!("monitor: {}", e));
                                }
                                last_fail_at = Some(now);
                                last_fail_key = plan.key.clone();
                            }
                        }
                    }
                    if let Some(m) = monitor.as_mut() {
                        let (mon_samples, mon_rms) = mix_pcm(&mic, &desk, &p, plan.include_mic, plan.include_desk);
                        h.mon_rms.store(AudioHub::rms_f32(mon_rms), Ordering::Relaxed);
                        let bytes = pcm_bytes(&mon_samples);
                        if let Err(e) = m.write(&bytes) {
                            crate::util::log_line("audio", &format!("monitor: falha ao escrever no pacat: {}", e));
                            drop(monitor.take());
                            last_fail_at = Some(Instant::now());
                            last_fail_key = plan.key.clone();
                        }
                    }
                } else if monitor.is_some() {
                    drop(monitor.take());
                    crate::util::log_line("audio", "monitor: desligado");
                }
            }

            blocks += 1;
            if blocks % 3 == 0 {
                if let Some(cb) = h.levels_cb.lock().clone() {
                    let mut lv = h.levels();
                    lv["ts"] = json!(crate::util::now_ms());
                    lv["monitor"] = json!(monitor.is_some());
                    cb(lv);
                }
            }
            let now = Instant::now();
            if next > now {
                thread::sleep(next - now);
            } else if now.duration_since(next) > Duration::from_millis(200) {
                next = now;
            }
        }
        drop(monitor.take());
    });
}

fn rms_i16(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let acc: f64 = samples.iter().map(|s| {
        let v = *s as f64 / 32768.0;
        v * v
    }).sum();
    (acc / samples.len() as f64).sqrt() as f32
}

/// Lista dispositivos de áudio via `pactl -f json list sources/sinks`.
pub fn list_devices() -> Value {
    let inputs = pactl_list("sources");
    let outputs = pactl_list("sinks");
    let default_source = run_short("pactl", &["get-default-source"]);
    let default_sink = run_short("pactl", &["get-default-sink"]);
    json!({
        "ok": true,
        "inputs": inputs,
        "outputs": outputs,
        "defaultSource": default_source,
        "defaultSink": default_sink,
        "defaultMonitor": "@DEFAULT_MONITOR@",
        "synthetic": std::env::var("LIVECORE_E2E_AUDIO").map(|v| v.eq_ignore_ascii_case("synthetic")).unwrap_or(false),
    })
}

fn run_short(prog: &str, args: &[&str]) -> String {
    match Command::new(prog).args(args).stderr(Stdio::null()).output() {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).trim().to_string(),
        _ => String::new(),
    }
}

fn pactl_list(kind: &str) -> Vec<Value> {
    let mut out = Vec::new();
    let Ok(o) = Command::new("pactl").args(["-f", "json", "list", kind]).stderr(Stdio::null()).output() else {
        return out;
    };
    if !o.status.success() {
        return out;
    }
    let Ok(v) = serde_json::from_slice::<Value>(&o.stdout) else { return out };
    if let Some(arr) = v.as_array() {
        for d in arr {
            let name = d.get("name").and_then(|x| x.as_str()).unwrap_or("");
            if name.is_empty() {
                continue;
            }
            let desc = d.get("description").and_then(|x| x.as_str()).unwrap_or(name);
            let is_default = d.get("properties").and_then(|p| p.get("device.class")).is_none() && false;
            out.push(json!({
                "id": name,
                "name": name,
                "label": desc,
                "kind": if kind == "sources" { "input" } else { "output" },
                "isDefault": is_default,
                "isMonitor": name.ends_with(".monitor"),
            }));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn block(v: i16) -> Vec<i16> {
        vec![v; BLOCK_SAMPLES]
    }

    #[test]
    fn monitor_mix_includes_only_marked_channels() {
        let mic = block(1000);
        let desk = block(2000);
        let mut p = MixParams { mic_gain: 1.0, desk_gain: 1.0, master_gain: 1.0, ..Default::default() };
        let (out, rms) = mix_pcm(&mic, &desk, &p, true, false);
        assert!(rms > 0.0);
        // mic: 1000/32768 * 0.70 * 1.0 * 32767 ≈ 700
        assert!((out[0] as i32 - 700).abs() <= 2, "out={}", out[0]);
        // apenas desktop: 2000 -> ~1400
        let (out_d, _) = mix_pcm(&mic, &desk, &p, false, true);
        assert!((out_d[1] as i32 - 1400).abs() <= 2, "out={}", out_d[1]);
        // nenhum canal marcado => silêncio
        let (out_n, rms_n) = mix_pcm(&mic, &desk, &p, false, false);
        assert!(out_n.iter().all(|s| *s == 0));
        assert_eq!(rms_n, 0.0);
        // master mudo => silêncio
        p.master_mute = true;
        let (out_m, _) = mix_pcm(&mic, &desk, &p, true, true);
        assert!(out_m.iter().all(|s| *s == 0));
    }

    #[test]
    fn monitor_plan_requires_master_and_channel() {
        let cfg = MonitorCfg { master: false, mic: true, desk: false, output: "alsa_output.fone".into(), desk_device: "alsa_output.caixas.monitor".into() };
        assert!(!resolve_monitor_plan(&cfg).active);
        let cfg = MonitorCfg { master: true, mic: false, desk: false, output: "alsa_output.fone".into(), desk_device: "alsa_output.caixas.monitor".into() };
        assert!(!resolve_monitor_plan(&cfg).active);
        let cfg = MonitorCfg { master: true, mic: true, desk: false, output: "alsa_output.fone".into(), desk_device: "alsa_output.caixas.monitor".into() };
        let plan = resolve_monitor_plan(&cfg);
        assert!(plan.active && plan.include_mic && !plan.include_desk);
        assert_eq!(plan.sink_arg, "alsa_output.fone");
        let cfg = MonitorCfg { master: true, mic: false, desk: true, output: "alsa_output.fone".into(), desk_device: "alsa_output.caixas.monitor".into() };
        let plan = resolve_monitor_plan(&cfg);
        assert!(plan.active && plan.include_desk && !plan.include_mic);
    }

    #[test]
    fn monitor_plan_avoids_feedback_on_captured_sink() {
        let cfg = MonitorCfg { master: true, mic: false, desk: true, output: "alsa_output.caixas".into(), desk_device: "alsa_output.caixas.monitor".into() };
        let plan = resolve_monitor_plan(&cfg);
        assert!(plan.active);
        assert!(!plan.include_desk, "desktop não pode ser monitorado para a mesma fonte capturada");
        assert!(!plan.note.is_empty());
        let cfg = MonitorCfg { master: true, mic: true, desk: true, output: "alsa_output.caixas".into(), desk_device: "alsa_output.caixas.monitor".into() };
        let plan = resolve_monitor_plan(&cfg);
        assert!(plan.include_mic && !plan.include_desk);
    }

    /// Teste com hardware/PipeWire real (ignorado por padrão):
    /// gera a senoide sintética, ativa "Monitorar" no Mic com o Master ligado e
    /// confirma que o som chega à saída padrão (capturando o monitor do sink).
    /// Rodar com: cargo test --lib --release live_monitor_output -- --ignored --nocapture
    #[test]
    #[ignore]
    fn live_monitor_output() {
        std::env::set_var("LIVECORE_E2E_AUDIO", "synthetic");
        let hub = AudioHub::new();
        std::env::remove_var("LIVECORE_E2E_AUDIO");
        hub.apply(&json!({
            "mic": { "enabled": true },
            "desktop": { "enabled": false, "device": "livecore-disabled" },
            "mix": { "mic_gain": 0.85, "desk_gain": 0.78, "master_gain": 0.95 },
            "monitor": { "master": true, "mic": true, "desk": false, "output": "default" }
        }));
        thread::sleep(Duration::from_millis(600));
        let lv = hub.levels();
        let mon_rms = f32::from_bits(hub.mon_rms.load(Ordering::Relaxed));
        println!("levels={} mon_rms={:.4}", lv, mon_rms);
        assert!(lv["mic"].as_f64().unwrap_or(0.0) > 0.01, "senoide sintética deveria estar no anel do mic");
        assert!(mon_rms > 0.005, "monitoramento deveria estar mixando o mic");

        // Captura o monitor da saída padrão por ~1 s para confirmar que o pacat está tocando.
        let parec = crate::util::find_program("parec").unwrap_or_else(|| "parec".to_string());
        let mut child = Command::new(&parec)
            .args(["--device=@DEFAULT_MONITOR@", "--format=s16le", "--rate=48000", "--channels=2", "--latency-msec=20"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("iniciar parec para capturar o monitor da saída");
        let mut buf = vec![0u8; 48000 * 4];
        let mut out = child.stdout.take().unwrap();
        out.read_exact(&mut buf).expect("ler 1 s do monitor da saída");
        let _ = child.kill();
        let _ = child.wait();
        let samples: Vec<i16> = buf.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        let rms = rms_i16(&samples);
        println!("rms da saída monitorada em 1 s = {:.4}", rms);
        assert!(rms > 0.01, "a saída padrão deveria estar recebendo o áudio monitorado (rms={})", rms);
        hub.shutdown();
    }
}
