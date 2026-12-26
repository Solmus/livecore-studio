//! Engine DSP modular em tempo real para o Livecore Studio.
//!
//! Grafo por canal (`Mic/Aux`, `Desktop`, `Master`) com parâmetros e medidores
//! publicados por átomos (lock-free) entre a thread de áudio e a UI GTK4.
//! O callback de processamento não usa `Mutex` nem aloca memória: todos os
//! buffers são pré-alocados em `new()` e a troca de parâmetros é feita por
//! `AtomicF32` + smoothing exponencial (~15 ms) por amostra/bloco.
//!
//! Cadeia (ordem fixa):
//! `Ganho de Entrada -> Remoção de Ruídos (HPF + LPF + Gate) -> EQ 8-bandas
//!  -> Compressor -> Chorus (LFO) -> Reverb (FDN) -> Plate (FDN)
//!  -> [Master] Limiter de Segurança -> Medição`.
//!
//! Reverb e Plate usam uma Feedback Delay Network de 8 linhas com matriz de
//! Hadamard (geração procedural do comportamento de impulso): o Plate tem
//! atrasos mais curtos/densos e menos damping (mais brilhante); o Reverb tem
//! atrasos mais longos (mais espacial) e damping maior. `Decay` controla o RT60
//! pelos ganhos de realimentação de cada linha, sem bloquear a thread de áudio.

use std::{
    cell::UnsafeCell,
    io::{Read, Write},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub const SR: f32 = 48_000.0;
pub const SR_U32: u32 = 48_000;
pub const BLOCK: usize = 256;
pub const CHANNELS: usize = 3;
pub const FX_COUNT: usize = 8;
pub const MAX_PARAMS: usize = 8;

const PI32: f32 = std::f32::consts::PI;
const PI64: f64 = std::f64::consts::PI;
const SR64: f64 = 48_000.0;
const SMOOTH_MS: f32 = 15.0;
const LOOKAHEAD: usize = 64;
const EQ_FREQS: [f32; 8] = [60.0, 150.0, 400.0, 1_000.0, 2_500.0, 6_000.0, 10_000.0, 16_000.0];
const EQ_QS: [f32; 8] = [0.707, 1.0, 1.0, 1.1, 1.2, 1.2, 1.2, 0.707];
const FDN_LINES: usize = 8;
const FDN_DELAY_MS_REVERB: [f32; FDN_LINES] = [31.7, 37.1, 41.3, 43.9, 47.3, 53.9, 59.3, 67.1];
const FDN_DELAY_MS_PLATE: [f32; FDN_LINES] = [19.7, 22.3, 24.7, 27.1, 29.3, 31.9, 34.3, 37.1];
const PRE_MAX: usize = 4_801; // 100 ms a 48 kHz + 1

#[derive(Clone, Copy)]
pub struct ParamSpec {
    pub key: &'static str,
    pub label_pt: &'static str,
    pub label_en: &'static str,
    pub unit: &'static str,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub default: f32,
    pub digits: u8,
}

#[derive(Clone, Copy)]
pub struct EffectSpec {
    pub key: &'static str,
    pub name_pt: &'static str,
    pub name_en: &'static str,
    pub params: &'static [ParamSpec],
    pub master_only: bool,
}

const fn db_param(
    key: &'static str,
    label_pt: &'static str,
    label_en: &'static str,
    min: f32,
    max: f32,
    step: f32,
    default: f32,
) -> ParamSpec {
    ParamSpec {
        key,
        label_pt,
        label_en,
        unit: "dB",
        min,
        max,
        step,
        default,
        digits: 1,
    }
}

const fn hz_param(
    key: &'static str,
    label_pt: &'static str,
    label_en: &'static str,
    min: f32,
    max: f32,
    step: f32,
    default: f32,
    digits: u8,
) -> ParamSpec {
    ParamSpec {
        key,
        label_pt,
        label_en,
        unit: "Hz",
        min,
        max,
        step,
        default,
        digits,
    }
}

pub static EFFECTS: [EffectSpec; FX_COUNT] = [
    EffectSpec {
        key: "gain",
        name_pt: "Ganho de Entrada",
        name_en: "Input Gain",
        master_only: false,
        params: &[db_param("gain_db", "Ganho", "Gain", -24.0, 24.0, 0.5, 0.0)],
    },
    EffectSpec {
        key: "noise",
        name_pt: "Redução de Ruído",
        name_en: "Noise Reduction",
        master_only: false,
        params: &[
            hz_param(
                "hpf_hz",
                "HPF (corte de graves)",
                "HPF (low cut)",
                20.0,
                300.0,
                1.0,
                80.0,
                0,
            ),
            hz_param(
                "lpf_hz",
                "LPF (corte de agudos)",
                "LPF (high cut)",
                2_000.0,
                20_000.0,
                100.0,
                12_000.0,
                0,
            ),
            db_param("gate_db", "Gate (limiar)", "Gate (threshold)", -80.0, 0.0, 1.0, -50.0),
        ],
    },
    EffectSpec {
        key: "eq",
        name_pt: "Equalizador Paramétrico 8-Band",
        name_en: "8-Band Parametric EQ",
        master_only: false,
        params: &[
            db_param("band0", "60 Hz (Shelf grave)", "60 Hz (Low shelf)", -15.0, 15.0, 0.5, 0.0),
            db_param("band1", "150 Hz", "150 Hz", -15.0, 15.0, 0.5, 0.0),
            db_param("band2", "400 Hz", "400 Hz", -15.0, 15.0, 0.5, 0.0),
            db_param("band3", "1 kHz", "1 kHz", -15.0, 15.0, 0.5, 0.0),
            db_param("band4", "2.5 kHz", "2.5 kHz", -15.0, 15.0, 0.5, 0.0),
            db_param("band5", "6 kHz", "6 kHz", -15.0, 15.0, 0.5, 0.0),
            db_param("band6", "10 kHz", "10 kHz", -15.0, 15.0, 0.5, 0.0),
            db_param("band7", "16 kHz (Shelf agudo)", "16 kHz (High shelf)", -15.0, 15.0, 0.5, 0.0),
        ],
    },
    EffectSpec {
        key: "comp",
        name_pt: "Compressor Dinâmico",
        name_en: "Dynamic Compressor",
        master_only: false,
        params: &[
            db_param("threshold_db", "Limiar", "Threshold", -60.0, 0.0, 0.5, -18.0),
            ParamSpec {
                key: "ratio",
                label_pt: "Taxa",
                label_en: "Ratio",
                unit: ":1",
                min: 1.0,
                max: 20.0,
                step: 0.1,
                default: 4.0,
                digits: 1,
            },
            ParamSpec {
                key: "attack_ms",
                label_pt: "Attack",
                label_en: "Attack",
                unit: "ms",
                min: 1.0,
                max: 100.0,
                step: 1.0,
                default: 10.0,
                digits: 0,
            },
            ParamSpec {
                key: "release_ms",
                label_pt: "Release",
                label_en: "Release",
                unit: "ms",
                min: 20.0,
                max: 1_000.0,
                step: 5.0,
                default: 150.0,
                digits: 0,
            },
            db_param("makeup_db", "Makeup", "Makeup", 0.0, 24.0, 0.5, 0.0),
        ],
    },
    EffectSpec {
        key: "chorus",
        name_pt: "Chorus Estéreo",
        name_en: "Stereo Chorus",
        master_only: false,
        params: &[
            ParamSpec {
                key: "rate_hz",
                label_pt: "Taxa (LFO)",
                label_en: "Rate (LFO)",
                unit: "Hz",
                min: 0.05,
                max: 5.0,
                step: 0.01,
                default: 0.8,
                digits: 2,
            },
            ParamSpec {
                key: "depth_ms",
                label_pt: "Profundidade",
                label_en: "Depth",
                unit: "ms",
                min: 0.5,
                max: 8.0,
                step: 0.1,
                default: 2.5,
                digits: 1,
            },
            ParamSpec {
                key: "mix_pct",
                label_pt: "Mix (Dry/Wet)",
                label_en: "Mix (Dry/Wet)",
                unit: "%",
                min: 0.0,
                max: 100.0,
                step: 1.0,
                default: 35.0,
                digits: 0,
            },
        ],
    },
    EffectSpec {
        key: "reverb",
        name_pt: "Reverb Studio",
        name_en: "Studio Reverb",
        master_only: false,
        params: &[
            ParamSpec {
                key: "decay_s",
                label_pt: "Decay (RT60)",
                label_en: "Decay (RT60)",
                unit: "s",
                min: 0.3,
                max: 10.0,
                step: 0.1,
                default: 2.0,
                digits: 1,
            },
            ParamSpec {
                key: "mix_pct",
                label_pt: "Mix (Dry/Wet)",
                label_en: "Mix (Dry/Wet)",
                unit: "%",
                min: 0.0,
                max: 100.0,
                step: 1.0,
                default: 25.0,
                digits: 0,
            },
            ParamSpec {
                key: "predelay_ms",
                label_pt: "Pre-delay",
                label_en: "Pre-delay",
                unit: "ms",
                min: 0.0,
                max: 100.0,
                step: 1.0,
                default: 20.0,
                digits: 0,
            },
            ParamSpec {
                key: "damping_pct",
                label_pt: "Damping",
                label_en: "Damping",
                unit: "%",
                min: 0.0,
                max: 100.0,
                step: 1.0,
                default: 40.0,
                digits: 0,
            },
        ],
    },
    EffectSpec {
        key: "plate",
        name_pt: "Reverb Plate",
        name_en: "Plate Reverb",
        master_only: false,
        params: &[
            ParamSpec {
                key: "decay_s",
                label_pt: "Decay (RT60)",
                label_en: "Decay (RT60)",
                unit: "s",
                min: 0.2,
                max: 8.0,
                step: 0.1,
                default: 1.5,
                digits: 1,
            },
            ParamSpec {
                key: "mix_pct",
                label_pt: "Mix (Dry/Wet)",
                label_en: "Mix (Dry/Wet)",
                unit: "%",
                min: 0.0,
                max: 100.0,
                step: 1.0,
                default: 25.0,
                digits: 0,
            },
            ParamSpec {
                key: "damping_pct",
                label_pt: "Damping",
                label_en: "Damping",
                unit: "%",
                min: 0.0,
                max: 100.0,
                step: 1.0,
                default: 15.0,
                digits: 0,
            },
        ],
    },
    EffectSpec {
        key: "limiter",
        name_pt: "Limiter de Segurança (Master)",
        name_en: "Safety Limiter (Master)",
        master_only: true,
        params: &[
            db_param("ceiling_db", "Ceiling", "Ceiling", -12.0, 0.0, 0.1, -1.0),
            ParamSpec {
                key: "release_ms",
                label_pt: "Release",
                label_en: "Release",
                unit: "ms",
                min: 10.0,
                max: 1_000.0,
                step: 5.0,
                default: 120.0,
                digits: 0,
            },
        ],
    },
];

/// Estado inicial de bypass por canal, espelhando os chips do mixer:
/// Mic/Aux = Noise + Compressor; Desktop = EQ; Master = Ganho + Limiter.
pub fn default_bypass(ch: usize, fx: usize) -> bool {
    match ch {
        0 => !matches!(fx, 0 | 1 | 3),
        1 => !matches!(fx, 0 | 2),
        2 => !matches!(fx, 0 | 7),
        _ => true,
    }
}

pub fn param_default(fx: usize, p: usize) -> f32 {
    EFFECTS
        .get(fx)
        .and_then(|e| e.params.get(p))
        .map(|s| s.default)
        .unwrap_or(0.0)
}

/// Normaliza um parâmetro para o intervalo e para a grelha de passos do
/// `ParamSpec` (ex.: Ganho em passos de 0,5 dB), evitando valores quebrados
/// provenientes de definições antigas ou de texto livre.
pub fn sanitize_param(spec: &ParamSpec, value: f32) -> f32 {
    if !value.is_finite() {
        return spec.default;
    }
    let min = spec.min as f64;
    let max = spec.max as f64;
    let c = (value as f64).clamp(min, max);
    let step = spec.step as f64;
    if step <= 0.0 || !step.is_finite() {
        return c as f32;
    }
    let snapped = (min + ((c - min) / step).round() * step).clamp(min, max);
    let factor = 10f64.powi(spec.digits as i32);
    let rounded = (snapped * factor).round() / factor;
    (rounded as f32).clamp(spec.min, spec.max)
}

fn db_to_lin(db: f32) -> f32 {
    10f32.powf(db / 20.0)
}

fn lin_to_db(x: f32) -> f32 {
    20.0 * x.max(1e-9).log10()
}

// ---------------------------------------------------------------------------
// Parâmetros e medidores lock-free (UI <-> thread de áudio)
// ---------------------------------------------------------------------------

struct AtomicF32(AtomicU32);

impl AtomicF32 {
    fn new(v: f32) -> Self {
        Self(AtomicU32::new(v.to_bits()))
    }
    fn load(&self) -> f32 {
        f32::from_bits(self.0.load(Ordering::Relaxed))
    }
    fn store(&self, v: f32) {
        self.0.store(v.to_bits(), Ordering::Relaxed);
    }
}

struct EffectShared {
    bypass: AtomicBool,
    params: [AtomicF32; MAX_PARAMS],
}

struct ChannelShared {
    effects: [EffectShared; FX_COUNT],
    /// Fader do mixer (0.0..=1.0), aplicado após a cadeia de FX do canal.
    volume: AtomicF32,
    /// Botão "Som/Mudo": silencia o canal (com suavização) sem alterar o fader.
    muted: AtomicBool,
    /// Botão "Estéreo/Mono": soma L+R em mono (0.5*(L+R)) nos dois canais.
    mono: AtomicBool,
    /// Roteamento de monitoramento: Mic/Desktop só saem se ativos; o Master
    /// libera o barramento de monitoramento mas não gera som por si só.
    monitor: AtomicBool,
    meter_peak: AtomicF32,
    meter_rms: AtomicF32,
    meter_gr: AtomicF32,
}

impl ChannelShared {
    fn new(ch: usize) -> Self {
        let effects = std::array::from_fn(|fx| EffectShared {
            bypass: AtomicBool::new(default_bypass(ch, fx)),
            params: std::array::from_fn(|p| AtomicF32::new(param_default(fx, p))),
        });
        Self {
            effects,
            volume: AtomicF32::new(1.0),
            muted: AtomicBool::new(false),
            mono: AtomicBool::new(false),
            monitor: AtomicBool::new(true),
            meter_peak: AtomicF32::new(0.0),
            meter_rms: AtomicF32::new(0.0),
            meter_gr: AtomicF32::new(0.0),
        }
    }
}

struct EngineShared {
    channels: [ChannelShared; CHANNELS],
    mode: AtomicU32,
    blocks_processed: AtomicU64,
}

impl EngineShared {
    fn new() -> Self {
        Self {
            channels: std::array::from_fn(ChannelShared::new),
            mode: AtomicU32::new(EngineMode::Stopped.to_u32()),
            blocks_processed: AtomicU64::new(0),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum EngineMode {
    Stopped,
    Real,
    Tone,
}

impl EngineMode {
    fn to_u32(self) -> u32 {
        match self {
            EngineMode::Stopped => 0,
            EngineMode::Real => 1,
            EngineMode::Tone => 2,
        }
    }
    fn from_u32(v: u32) -> Self {
        match v {
            1 => EngineMode::Real,
            2 => EngineMode::Tone,
            _ => EngineMode::Stopped,
        }
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub struct MeterReading {
    pub peak: f32,
    pub rms: f32,
    pub gr: f32,
}

/// Configuração de I/O para o backend PipeWire/PulseAudio (`parec`/`pacat`).
#[derive(Clone, Debug, Default)]
pub struct BackendConfig {
    pub input_device: String,
    pub desktop_device: String,
    pub output_device: String,
}

// ---------------------------------------------------------------------------
// Ring buffer SPSC lock-free (produtor: captura; consumidor: thread de áudio)
// ---------------------------------------------------------------------------

struct SpscRing {
    buf: Box<[UnsafeCell<f32>]>,
    cap: usize,
    head: AtomicU32,
    tail: AtomicU32,
}

// Seguro: um único produtor escreve em `head` e um único consumidor lê em
// `tail`; as posições são publicadas com Release/Acquire.
unsafe impl Sync for SpscRing {}

impl SpscRing {
    fn new(cap_pow2: usize) -> Self {
        let cap = cap_pow2.next_power_of_two();
        let buf = (0..cap).map(|_| UnsafeCell::new(0.0f32)).collect::<Vec<_>>().into_boxed_slice();
        Self {
            buf,
            cap,
            head: AtomicU32::new(0),
            tail: AtomicU32::new(0),
        }
    }

    fn len(&self) -> usize {
        let h = self.head.load(Ordering::Acquire);
        let t = self.tail.load(Ordering::Acquire);
        h.wrapping_sub(t) as usize
    }

    /// Espaço livre aproximado (conservador), seguro para o produtor consultar
    /// antes de publicar um bloco inteiro.
    fn free(&self) -> usize {
        let t = self.tail.load(Ordering::Acquire);
        let h = self.head.load(Ordering::Relaxed);
        self.cap - h.wrapping_sub(t) as usize
    }

    /// Consumidor: descarta as `n` amostras mais antigas (usado para manter a
    /// latência limitada quando há acumulação por jitter/drift).
    fn discard(&self, n: usize) -> usize {
        let h = self.head.load(Ordering::Acquire);
        let t = self.tail.load(Ordering::Relaxed);
        let avail = h.wrapping_sub(t) as usize;
        let k = n.min(avail);
        self.tail.store(t.wrapping_add(k as u32), Ordering::Release);
        k
    }

    /// Produtor: tenta escrever `data`; retorna quantas amostras couberam.
    fn push(&self, data: &[f32]) -> usize {
        let t = self.tail.load(Ordering::Acquire);
        let h = self.head.load(Ordering::Relaxed);
        let free = self.cap - h.wrapping_sub(t) as usize;
        let n = data.len().min(free);
        let mask = (self.cap - 1) as u32;
        let mut idx = h;
        for &v in &data[..n] {
            unsafe {
                *self.buf[(idx & mask) as usize].get() = v;
            }
            idx = idx.wrapping_add(1);
        }
        self.head.store(h.wrapping_add(n as u32), Ordering::Release);
        n
    }

    /// Consumidor: lê até `out.len()` amostras; retorna quantas leu.
    fn pop(&self, out: &mut [f32]) -> usize {
        let h = self.head.load(Ordering::Acquire);
        let t = self.tail.load(Ordering::Relaxed);
        let avail = h.wrapping_sub(t) as usize;
        let n = out.len().min(avail);
        let mask = (self.cap - 1) as u32;
        let mut idx = t;
        for slot in out.iter_mut().take(n) {
            *slot = unsafe { *self.buf[(idx & mask) as usize].get() };
            idx = idx.wrapping_add(1);
        }
        self.tail.store(t.wrapping_add(n as u32), Ordering::Release);
        n
    }
}

// ---------------------------------------------------------------------------
// Blocos de DSP
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct Smoothed {
    cur: f32,
    target: f32,
    coeff: f32,
}

impl Smoothed {
    fn new(v: f32, ms: f32) -> Self {
        let coeff = 1.0 - (-1.0 / (ms.max(0.05) * 0.001 * SR)).exp();
        Self {
            cur: v,
            target: v,
            coeff,
        }
    }
    fn set(&mut self, target: f32) {
        self.target = target;
    }
    fn next(&mut self) -> f32 {
        self.cur += (self.target - self.cur) * self.coeff;
        self.cur
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn new() -> Self {
        Self {
            b0: 1.0,
            b1: 0.0,
            b2: 0.0,
            a1: 0.0,
            a2: 0.0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    #[inline]
    fn process(&mut self, x: f32) -> f32 {
        let x = x as f64;
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y as f32
    }

    fn assign(&mut self, b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) {
        let inv = 1.0 / a0;
        self.b0 = b0 * inv;
        self.b1 = b1 * inv;
        self.b2 = b2 * inv;
        self.a1 = a1 * inv;
        self.a2 = a2 * inv;
    }

    fn set_identity(&mut self) {
        self.b0 = 1.0;
        self.b1 = 0.0;
        self.b2 = 0.0;
        self.a1 = 0.0;
        self.a2 = 0.0;
    }

    fn clamp_fc(fc: f32) -> f64 {
        (fc as f64).clamp(10.0, 0.45 * SR64)
    }

    fn set_peaking(&mut self, fc: f32, q: f32, db: f32) {
        if db.abs() < 1e-4 {
            self.set_identity();
            return;
        }
        let a = 10f64.powf(db as f64 / 40.0);
        let w0 = 2.0 * PI64 * Self::clamp_fc(fc) / SR64;
        let alpha = w0.sin() / (2.0 * q.max(0.1) as f64);
        let c = w0.cos();
        self.assign(
            1.0 + alpha * a,
            -2.0 * c,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * c,
            1.0 - alpha / a,
        );
    }

    fn set_low_shelf(&mut self, fc: f32, q: f32, db: f32) {
        if db.abs() < 1e-4 {
            self.set_identity();
            return;
        }
        let a = 10f64.powf(db as f64 / 40.0);
        let w0 = 2.0 * PI64 * Self::clamp_fc(fc) / SR64;
        let alpha = w0.sin() / (2.0 * q.max(0.1) as f64);
        let c = w0.cos();
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        self.assign(
            a * ((a + 1.0) - (a - 1.0) * c + two_sqrt_a_alpha),
            2.0 * a * ((a - 1.0) - (a + 1.0) * c),
            a * ((a + 1.0) - (a - 1.0) * c - two_sqrt_a_alpha),
            (a + 1.0) + (a - 1.0) * c + two_sqrt_a_alpha,
            -2.0 * ((a - 1.0) + (a + 1.0) * c),
            (a + 1.0) + (a - 1.0) * c - two_sqrt_a_alpha,
        );
    }

    fn set_high_shelf(&mut self, fc: f32, q: f32, db: f32) {
        if db.abs() < 1e-4 {
            self.set_identity();
            return;
        }
        let a = 10f64.powf(db as f64 / 40.0);
        let w0 = 2.0 * PI64 * Self::clamp_fc(fc) / SR64;
        let alpha = w0.sin() / (2.0 * q.max(0.1) as f64);
        let c = w0.cos();
        let two_sqrt_a_alpha = 2.0 * a.sqrt() * alpha;
        self.assign(
            a * ((a + 1.0) + (a - 1.0) * c + two_sqrt_a_alpha),
            -2.0 * a * ((a - 1.0) + (a + 1.0) * c),
            a * ((a + 1.0) + (a - 1.0) * c - two_sqrt_a_alpha),
            (a + 1.0) - (a - 1.0) * c + two_sqrt_a_alpha,
            2.0 * ((a - 1.0) - (a + 1.0) * c),
            (a + 1.0) - (a - 1.0) * c - two_sqrt_a_alpha,
        );
    }

    fn set_hpf(&mut self, fc: f32, q: f32) {
        let w0 = 2.0 * PI64 * Self::clamp_fc(fc) / SR64;
        let alpha = w0.sin() / (2.0 * q.max(0.1) as f64);
        let c = w0.cos();
        self.assign(
            (1.0 + c) / 2.0,
            -(1.0 + c),
            (1.0 + c) / 2.0,
            1.0 + alpha,
            -2.0 * c,
            1.0 - alpha,
        );
    }

    fn set_lpf(&mut self, fc: f32, q: f32) {
        let w0 = 2.0 * PI64 * Self::clamp_fc(fc) / SR64;
        let alpha = w0.sin() / (2.0 * q.max(0.1) as f64);
        let c = w0.cos();
        self.assign(
            (1.0 - c) / 2.0,
            1.0 - c,
            (1.0 - c) / 2.0,
            1.0 + alpha,
            -2.0 * c,
            1.0 - alpha,
        );
    }
}

// ----- 0: Ganho de Entrada -----

struct GainFx {
    gain: Smoothed,
}

impl GainFx {
    fn new() -> Self {
        Self {
            gain: Smoothed::new(1.0, SMOOTH_MS),
        }
    }
    fn set_targets(&mut self, raw: &[f32; MAX_PARAMS]) {
        self.gain.set(db_to_lin(raw[0].clamp(-60.0, 24.0)));
    }
    fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let g = self.gain.next();
        (l * g, r * g)
    }
}

// ----- 1: Remoção de Ruídos (HPF + LPF + Gate por RMS/nível) -----

struct NoiseFx {
    hpf: [Biquad; 2],
    lpf: [Biquad; 2],
    hpf_hz: Smoothed,
    lpf_hz: Smoothed,
    gate_db: Smoothed,
    env: f32,
    gate_gain: f32,
    open: bool,
    tick: u32,
    open_coeff: f32,
    close_coeff: f32,
}

impl NoiseFx {
    fn new() -> Self {
        Self {
            hpf: [Biquad::new(), Biquad::new()],
            lpf: [Biquad::new(), Biquad::new()],
            hpf_hz: Smoothed::new(80.0, SMOOTH_MS),
            lpf_hz: Smoothed::new(12_000.0, SMOOTH_MS),
            gate_db: Smoothed::new(-50.0, SMOOTH_MS),
            env: 0.0,
            gate_gain: 0.0,
            open: false,
            tick: 0,
            open_coeff: 1.0 - (-1.0 / (0.003 * SR)).exp(),
            close_coeff: 1.0 - (-1.0 / (0.120 * SR)).exp(),
        }
    }
    fn set_targets(&mut self, raw: &[f32; MAX_PARAMS]) {
        self.hpf_hz.set(raw[0].clamp(20.0, 400.0));
        self.lpf_hz.set(raw[1].clamp(1_000.0, 20_000.0));
        self.gate_db.set(raw[2].clamp(-90.0, 0.0));
        self.tick = 0;
    }
    fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let hpf_hz = self.hpf_hz.next();
        let lpf_hz = self.lpf_hz.next();
        let gate_db = self.gate_db.next();
        if self.tick == 0 {
            self.hpf[0].set_hpf(hpf_hz, 0.707);
            self.hpf[1].set_hpf(hpf_hz, 0.707);
            self.lpf[0].set_lpf(lpf_hz, 0.707);
            self.lpf[1].set_lpf(lpf_hz, 0.707);
        }
        self.tick = (self.tick + 1) % 16;

        // Gate com deteção de nível (peak) + histerese e envoltória ataque/liberação.
        let peak = l.abs().max(r.abs());
        let env_coeff = if peak > self.env { 0.0206 } else { 0.00052 };
        self.env += (peak - self.env) * env_coeff;
        let threshold = db_to_lin(gate_db).max(1e-5);
        if self.env > threshold {
            self.open = true;
        } else if self.env < threshold * 0.55 {
            self.open = false;
        }
        let target = if self.open { 1.0 } else { 0.0 };
        let c = if target > self.gate_gain { self.open_coeff } else { self.close_coeff };
        self.gate_gain += (target - self.gate_gain) * c;

        let fl = self.lpf[0].process(self.hpf[0].process(l));
        let fr = self.lpf[1].process(self.hpf[1].process(r));
        (fl * self.gate_gain, fr * self.gate_gain)
    }
}

// ----- 2: Equalizador Paramétrico 8-Band (RBJ biquads) -----

struct EqFx {
    bands: [[Biquad; 2]; 8],
    gains: [Smoothed; 8],
    applied: [f32; 8],
    tick: u32,
}

impl EqFx {
    fn new() -> Self {
        Self {
            bands: [[Biquad::new(), Biquad::new()]; 8],
            gains: std::array::from_fn(|_| Smoothed::new(0.0, SMOOTH_MS)),
            applied: [0.0; 8],
            tick: 0,
        }
    }
    fn set_targets(&mut self, raw: &[f32; MAX_PARAMS]) {
        for i in 0..8 {
            self.gains[i].set(raw[i].clamp(-24.0, 24.0));
        }
        self.tick = 0;
    }
    fn set_band(&mut self, i: usize, gain_db: f32) {
        for ch in 0..2 {
            let bq = &mut self.bands[i][ch];
            if i == 0 {
                bq.set_low_shelf(EQ_FREQS[0], EQ_QS[0], gain_db);
            } else if i == 7 {
                bq.set_high_shelf(EQ_FREQS[7], EQ_QS[7], gain_db);
            } else {
                bq.set_peaking(EQ_FREQS[i], EQ_QS[i], gain_db);
            }
        }
    }
    fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let mut db = [0f32; 8];
        for i in 0..8 {
            db[i] = self.gains[i].next();
        }
        if self.tick == 0 {
            for i in 0..8 {
                if (db[i] - self.applied[i]).abs() > 0.004 {
                    self.set_band(i, db[i]);
                    self.applied[i] = db[i];
                }
            }
        }
        self.tick = (self.tick + 1) % 16;
        let mut gl = l;
        let mut gr = r;
        for i in 0..8 {
            gl = self.bands[i][0].process(gl);
            gr = self.bands[i][1].process(gr);
        }
        (gl, gr)
    }
}

// ----- 3: Compressor Dinâmico (stereo-linked, com Gain Reduction) -----

struct CompFx {
    threshold: Smoothed,
    ratio: Smoothed,
    makeup: Smoothed,
    env: f32,
    attack: f32,
    release: f32,
    block_gr: f32,
}

impl CompFx {
    fn new() -> Self {
        Self {
            threshold: Smoothed::new(-18.0, SMOOTH_MS),
            ratio: Smoothed::new(4.0, SMOOTH_MS),
            makeup: Smoothed::new(0.0, SMOOTH_MS),
            env: 0.0,
            attack: 1.0 - (-1.0 / (0.010 * SR)).exp(),
            release: 1.0 - (-1.0 / (0.150 * SR)).exp(),
            block_gr: 0.0,
        }
    }
    fn set_targets(&mut self, raw: &[f32; MAX_PARAMS]) {
        self.threshold.set(raw[0].clamp(-60.0, 0.0));
        self.ratio.set(raw[1].clamp(1.0, 40.0));
        self.makeup.set(raw[4].clamp(0.0, 36.0));
        let att = raw[2].clamp(0.1, 500.0);
        let rel = raw[3].clamp(1.0, 5_000.0);
        self.attack = (1.0 - (-1.0 / (att * 0.001 * SR)).exp()).clamp(0.0, 1.0);
        self.release = (1.0 - (-1.0 / (rel * 0.001 * SR)).exp()).clamp(0.0, 1.0);
    }
    fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let thr = self.threshold.next();
        let ratio = self.ratio.next().max(1.0);
        let makeup = self.makeup.next();
        let peak = l.abs().max(r.abs());
        let c = if peak > self.env { self.attack } else { self.release };
        self.env += (peak - self.env) * c;
        let env_db = lin_to_db(self.env);
        let over = (env_db - thr).max(0.0);
        let gr_db = over * (1.0 - 1.0 / ratio);
        if gr_db > self.block_gr {
            self.block_gr = gr_db;
        }
        let gain = db_to_lin(makeup - gr_db);
        (l * gain, r * gain)
    }
}

// ----- 4: Chorus Estéreo (delay modulado por LFO) -----

struct ChorusFx {
    buf: [Vec<f32>; 2],
    idx: usize,
    phase: f32,
    rate: Smoothed,
    depth_ms: Smoothed,
    mix: Smoothed,
}

impl ChorusFx {
    fn new() -> Self {
        let len = (0.030 * SR) as usize;
        Self {
            buf: [vec![0.0; len], vec![0.0; len]],
            idx: 0,
            phase: 0.0,
            rate: Smoothed::new(0.8, SMOOTH_MS),
            depth_ms: Smoothed::new(2.5, SMOOTH_MS),
            mix: Smoothed::new(0.35, SMOOTH_MS),
        }
    }
    fn set_targets(&mut self, raw: &[f32; MAX_PARAMS]) {
        self.rate.set(raw[0].clamp(0.01, 10.0));
        self.depth_ms.set(raw[1].clamp(0.0, 10.0));
        self.mix.set(raw[2].clamp(0.0, 100.0) / 100.0);
    }
    #[inline]
    fn read_delay(buf: &[f32], idx: usize, delay: f32) -> f32 {
        let len = buf.len() as f32;
        let pos = (idx as f32 - delay).rem_euclid(len);
        let i0 = (pos.floor() as usize) % buf.len();
        let i1 = (i0 + 1) % buf.len();
        let frac = pos - pos.floor();
        buf[i0] * (1.0 - frac) + buf[i1] * frac
    }
    fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let rate = self.rate.next();
        let depth_ms = self.depth_ms.next();
        let mix = self.mix.next().clamp(0.0, 1.0);
        let base = 0.012 * SR; // 12 ms
        let depth = depth_ms * 0.001 * SR;
        let phase = self.phase * 2.0 * PI32;
        let d_l = (base + depth * phase.sin()).clamp(1.0, (self.buf[0].len() - 2) as f32);
        let d_r = (base + depth * (phase + std::f32::consts::FRAC_PI_2).sin())
            .clamp(1.0, (self.buf[0].len() - 2) as f32);
        self.buf[0][self.idx] = l;
        self.buf[1][self.idx] = r;
        let wet_l = Self::read_delay(&self.buf[0], self.idx, d_l);
        let wet_r = Self::read_delay(&self.buf[1], self.idx, d_r);
        self.idx = (self.idx + 1) % self.buf[0].len();
        self.phase += rate / SR;
        if self.phase >= 1.0 {
            self.phase -= self.phase.floor();
        }
        (l + (wet_l - l) * mix, r + (wet_r - r) * mix)
    }
}

// ----- 5/6: Reverb & Plate (FDN 8 linhas, Hadamard) -----

#[inline]
fn fwht8(a: &mut [f32; FDN_LINES]) {
    let mut h = 1;
    while h < FDN_LINES {
        let mut i = 0;
        while i < FDN_LINES {
            for j in i..i + h {
                let x = a[j];
                let y = a[j + h];
                a[j] = x + y;
                a[j + h] = x - y;
            }
            i += h * 2;
        }
        h *= 2;
    }
    let norm = 1.0 / (FDN_LINES as f32).sqrt();
    for v in a.iter_mut() {
        *v *= norm;
    }
}

struct FdnFx {
    plate: bool,
    lines: [Vec<f32>; FDN_LINES],
    idx: [usize; FDN_LINES],
    lp: [f32; FDN_LINES],
    pre: Vec<f32>,
    pre_idx: usize,
    decay: Smoothed,
    mix: Smoothed,
    predelay: Smoothed,
    damping: Smoothed,
    block_g: [f32; FDN_LINES],
    block_damp: f32,
    tick: u32,
}

impl FdnFx {
    fn new(plate: bool) -> Self {
        let table = if plate { &FDN_DELAY_MS_PLATE } else { &FDN_DELAY_MS_REVERB };
        let lines = std::array::from_fn(|i| {
            let len = ((table[i] * SR) / 1_000.0).round().max(8.0) as usize;
            vec![0.0f32; len]
        });
        let (decay, damp, mix, predic) = if plate {
            (1.5, 15.0, 25.0, 0.0)
        } else {
            (2.0, 40.0, 25.0, 20.0)
        };
        Self {
            plate,
            lines,
            idx: [0; FDN_LINES],
            lp: [0.0; FDN_LINES],
            pre: vec![0.0; PRE_MAX * 2],
            pre_idx: 0,
            decay: Smoothed::new(decay, 20.0),
            mix: Smoothed::new(mix / 100.0, SMOOTH_MS),
            predelay: Smoothed::new(predic, 20.0),
            damping: Smoothed::new(damp / 100.0, 20.0),
            block_g: [0.0; FDN_LINES],
            block_damp: 0.015,
            tick: 0,
        }
    }
    fn set_targets(&mut self, raw: &[f32; MAX_PARAMS]) {
        self.decay.set(raw[0].clamp(0.05, 20.0));
        self.mix.set(raw[1].clamp(0.0, 100.0) / 100.0);
        if self.plate {
            self.predelay.set(0.0);
            self.damping.set(raw[2].clamp(0.0, 100.0) / 100.0);
        } else {
            self.predelay.set(raw[2].clamp(0.0, 100.0));
            self.damping.set(raw[3].clamp(0.0, 100.0) / 100.0);
        }
        self.tick = 0;
    }
    fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let decay = self.decay.next();
        let mix = self.mix.next().clamp(0.0, 1.0);
        let predelay_ms = self.predelay.next();
        let damp = self.damping.next();

        if self.tick == 0 {
            // Ganhos de realimentação para RT60 = decay (60 dB de queda).
            for i in 0..FDN_LINES {
                let delay_s = self.lines[i].len() as f32 / SR;
                self.block_g[i] = 10f32
                    .powf(-3.0 * delay_s / decay.max(0.05))
                    .clamp(0.0, 0.995);
            }
            // Damping: um-polo com corte entre brilhante e escuro.
            let (f_lo, f_hi) = if self.plate { (2_000.0f32, 14_000.0) } else { (600.0, 9_000.0) };
            let fc = f_lo * (f_hi / f_lo).powf(damp.clamp(0.0, 1.0));
            self.block_damp = (1.0 - (-2.0 * PI32 * fc / SR).exp()).clamp(0.001, 0.995);
        }
        self.tick = (self.tick + 1) % 16;

        // Pre-delay estéreo (com smoothing no parâmetro acima).
        let d = ((predelay_ms * 0.001 * SR).round() as usize).min(PRE_MAX - 1);
        self.pre[self.pre_idx * 2] = l;
        self.pre[self.pre_idx * 2 + 1] = r;
        let read = (self.pre_idx + PRE_MAX - d) % PRE_MAX;
        let pl = self.pre[read * 2];
        let pr = self.pre[read * 2 + 1];
        self.pre_idx = (self.pre_idx + 1) % PRE_MAX;

        let mut dvals = [0f32; FDN_LINES];
        let mut fb = [0f32; FDN_LINES];
        for i in 0..FDN_LINES {
            let v = self.lines[i][self.idx[i]];
            dvals[i] = v;
            self.lp[i] += self.block_damp * (v - self.lp[i]);
            fb[i] = self.lp[i] * self.block_g[i];
        }
        fwht8(&mut fb);
        for i in 0..FDN_LINES {
            let inp = if i % 2 == 0 { pl } else { pr };
            self.lines[i][self.idx[i]] = inp + fb[i];
            let next = self.idx[i] + 1;
            self.idx[i] = if next >= self.lines[i].len() { 0 } else { next };
        }
        let wet_l = 0.28
            * (dvals[0] - dvals[1] + dvals[2] - dvals[3] + dvals[4] - dvals[5] + dvals[6]
                - dvals[7]);
        let wet_r = 0.28
            * (dvals[0] + dvals[1] - dvals[2] - dvals[3] + dvals[4] + dvals[5] - dvals[6]
                - dvals[7]);
        (l + (wet_l - l) * mix, r + (wet_r - r) * mix)
    }
}

// ----- 7: Limiter de Segurança (Master, look-ahead + release suave) -----

struct LimiterFx {
    delay: Vec<f32>,
    d_idx: usize,
    gain: f32,
    ceiling: Smoothed,
    release_coeff: f32,
    block_gr: f32,
}

impl LimiterFx {
    fn new() -> Self {
        Self {
            delay: vec![0.0; LOOKAHEAD * 2],
            d_idx: 0,
            gain: 1.0,
            ceiling: Smoothed::new(-1.0, SMOOTH_MS),
            release_coeff: 1.0 - (-1.0 / (0.120 * SR)).exp(),
            block_gr: 0.0,
        }
    }
    fn set_targets(&mut self, raw: &[f32; MAX_PARAMS]) {
        self.ceiling.set(raw[0].clamp(-24.0, 0.0));
        let rel = raw[1].clamp(1.0, 5_000.0);
        self.release_coeff = (1.0 - (-1.0 / (rel * 0.001 * SR)).exp()).clamp(0.0, 1.0);
    }
    fn process_frame(&mut self, l: f32, r: f32) -> (f32, f32) {
        let ceil_lin = db_to_lin(self.ceiling.next()).clamp(1e-4, 0.9999);
        let peak = l.abs().max(r.abs());
        let req = if peak > ceil_lin { ceil_lin / peak } else { 1.0 };
        if req < self.gain {
            self.gain = req; // ataque imediato (auxiliado pelo look-ahead)
        } else {
            self.gain += (req - self.gain) * self.release_coeff;
        }
        self.gain = self.gain.clamp(0.0, 1.0);
        if self.gain < 0.9999 {
            let gr = -lin_to_db(self.gain);
            if gr > self.block_gr {
                self.block_gr = gr;
            }
        }
        let dl = self.delay[self.d_idx * 2];
        let dr = self.delay[self.d_idx * 2 + 1];
        self.delay[self.d_idx * 2] = l;
        self.delay[self.d_idx * 2 + 1] = r;
        self.d_idx = (self.d_idx + 1) % LOOKAHEAD;
        let ol = (dl * self.gain).clamp(-ceil_lin, ceil_lin);
        let or = (dr * self.gain).clamp(-ceil_lin, ceil_lin);
        (ol, or)
    }
}

// ---------------------------------------------------------------------------
// Canal e motor de processamento
// ---------------------------------------------------------------------------

struct ChannelDsp {
    gain: GainFx,
    noise: NoiseFx,
    eq: EqFx,
    comp: CompFx,
    chorus: ChorusFx,
    reverb: FdnFx,
    plate: FdnFx,
    limiter: LimiterFx,
    bypass: [Smoothed; FX_COUNT],
    /// Mistura suave para o modo Mono (evita clique ao alternar Estéreo/Mono).
    mono: Smoothed,
}

impl ChannelDsp {
    fn new(_ch: usize, shared: &ChannelShared) -> Self {
        let bypass = std::array::from_fn(|fx| {
            let active = !shared.effects[fx].bypass.load(Ordering::Acquire);
            Smoothed::new(if active { 1.0 } else { 0.0 }, SMOOTH_MS)
        });
        let mono = Smoothed::new(if shared.mono.load(Ordering::Relaxed) { 1.0 } else { 0.0 }, SMOOTH_MS);
        Self {
            gain: GainFx::new(),
            noise: NoiseFx::new(),
            eq: EqFx::new(),
            comp: CompFx::new(),
            chorus: ChorusFx::new(),
            reverb: FdnFx::new(false),
            plate: FdnFx::new(true),
            limiter: LimiterFx::new(),
            bypass,
            mono,
        }
    }

    fn process_block(&mut self, ch: usize, shared: &ChannelShared, buf: &mut [f32]) {
        let frames = buf.len() / 2;
        self.comp.block_gr = 0.0;
        self.limiter.block_gr = 0.0;
        let count = if ch == 2 { FX_COUNT } else { FX_COUNT - 1 };

        for fx in 0..count {
            let eff = &shared.effects[fx];
            let active = !eff.bypass.load(Ordering::Acquire);
            self.bypass[fx].set(if active { 1.0 } else { 0.0 });
            let mut raw = [0f32; MAX_PARAMS];
            let np = EFFECTS[fx].params.len().min(MAX_PARAMS);
            for (p, slot) in raw.iter_mut().enumerate().take(np) {
                *slot = eff.params[p].load();
            }
            match fx {
                0 => self.gain.set_targets(&raw),
                1 => self.noise.set_targets(&raw),
                2 => self.eq.set_targets(&raw),
                3 => self.comp.set_targets(&raw),
                4 => self.chorus.set_targets(&raw),
                5 => self.reverb.set_targets(&raw),
                6 => self.plate.set_targets(&raw),
                7 => self.limiter.set_targets(&raw),
                _ => {}
            }

            for f in 0..frames {
                let i = f * 2;
                let (dl, dr) = (buf[i], buf[i + 1]);
                let (wl, wr) = match fx {
                    0 => self.gain.process_frame(dl, dr),
                    1 => self.noise.process_frame(dl, dr),
                    2 => self.eq.process_frame(dl, dr),
                    3 => self.comp.process_frame(dl, dr),
                    4 => self.chorus.process_frame(dl, dr),
                    5 => self.reverb.process_frame(dl, dr),
                    6 => self.plate.process_frame(dl, dr),
                    7 => self.limiter.process_frame(dl, dr),
                    _ => (dl, dr),
                };
                // Crossfade dry/wet curto no bypass (evita estalos).
                let a = self.bypass[fx].next();
                buf[i] = dl + (wl - dl) * a;
                buf[i + 1] = dr + (wr - dr) * a;
            }
        }

        // Modo Mono: soma L+R em 0.5*(L+R) nos dois canais, com crossfade
        // suave para não estalar ao alternar Estéreo/Mono.
        self.mono.set(if shared.mono.load(Ordering::Relaxed) { 1.0 } else { 0.0 });
        for f in 0..frames {
            let i = f * 2;
            let a = self.mono.next();
            let mid = 0.5 * (buf[i] + buf[i + 1]);
            buf[i] += (mid - buf[i]) * a;
            buf[i + 1] += (mid - buf[i + 1]) * a;
        }

        // Medição Peak / RMS / Gain Reduction publicada por átomos.
        let mut peak = 0f32;
        let mut sum = 0f64;
        for f in 0..frames {
            let l = buf[f * 2];
            let r = buf[f * 2 + 1];
            let a = l.abs().max(r.abs());
            if a > peak {
                peak = a;
            }
            sum += (l as f64 * l as f64) + (r as f64 * r as f64);
        }
        let rms = if frames > 0 {
            (sum / (frames as f64 * 2.0)).sqrt() as f32
        } else {
            0.0
        };
        // Só reporta Gain Reduction dos efeitos que estão de facto ativos.
        let comp_active = !shared.effects[3].bypass.load(Ordering::Acquire);
        let lim_active = ch == 2 && !shared.effects[7].bypass.load(Ordering::Acquire);
        let gr = if comp_active { self.comp.block_gr } else { 0.0 }
            .max(if lim_active { self.limiter.block_gr } else { 0.0 });
        shared.meter_peak.store(peak);
        shared.meter_rms.store(rms);
        shared.meter_gr.store(gr);
    }
}

struct EngineState {
    ch: [ChannelDsp; CHANNELS],
    /// Gating de monitoramento suavizado (~15 ms) para evitar estalos ao ligar/desligar.
    gate: [Smoothed; CHANNELS],
    /// Faders do mixer suavizados (~15 ms) para evitar zipper noise ao arrastar.
    vol: [Smoothed; CHANNELS],
    /// Botões Som/Mudo suavizados (~15 ms) para evitar estalos ao silenciar.
    mute: [Smoothed; CHANNELS],
}

impl EngineState {
    fn new(shared: &EngineShared) -> Self {
        let gates = std::array::from_fn(|i| {
            let on = shared.channels[i].monitor.load(Ordering::Relaxed);
            Smoothed::new(if on { 1.0 } else { 0.0 }, SMOOTH_MS)
        });
        let vols = std::array::from_fn(|i| {
            Smoothed::new(shared.channels[i].volume.load(), SMOOTH_MS)
        });
        let mutes = std::array::from_fn(|i| {
            let muted = shared.channels[i].muted.load(Ordering::Relaxed);
            Smoothed::new(if muted { 0.0 } else { 1.0 }, SMOOTH_MS)
        });
        Self {
            ch: std::array::from_fn(|i| ChannelDsp::new(i, &shared.channels[i])),
            gate: gates,
            vol: vols,
            mute: mutes,
        }
    }

    /// Processa um bloco de cada canal. `mic`/`desktop` entram com o sinal
    /// capturado e saem processados; `master` recebe a soma e sai com o
    /// limiter aplicado. Sem alocações.
    fn process_block(
        &mut self,
        shared: &EngineShared,
        mic: &mut [f32],
        desktop: &mut [f32],
        master: &mut [f32],
        force_monitor: bool,
    ) {
        let frames = mic.len() / 2;
        // Os medidores de Mic/Desktop são publicados aqui, antes do fader e do
        // roteamento de monitoramento: mostram a intensidade de entrada mesmo
        // com o fader em 0% ou com o canal fora do barramento de escuta.
        self.ch[0].process_block(0, &shared.channels[0], mic);
        self.ch[1].process_block(1, &shared.channels[1], desktop);

        let mon_mic = force_monitor || shared.channels[0].monitor.load(Ordering::Relaxed);
        let mon_desk = force_monitor || shared.channels[1].monitor.load(Ordering::Relaxed);
        let mon_master = force_monitor || shared.channels[2].monitor.load(Ordering::Relaxed);
        self.gate[0].set(if mon_mic { 1.0 } else { 0.0 });
        self.gate[1].set(if mon_desk { 1.0 } else { 0.0 });
        self.gate[2].set(if mon_master { 1.0 } else { 0.0 });
        self.vol[0].set(shared.channels[0].volume.load());
        self.vol[1].set(shared.channels[1].volume.load());
        self.vol[2].set(shared.channels[2].volume.load());
        for i in 0..CHANNELS {
            let muted = shared.channels[i].muted.load(Ordering::Relaxed);
            self.mute[i].set(if muted { 0.0 } else { 1.0 });
        }

        // Suavização por amostra: o gating de monitoramento, os faders e o
        // botão Som/Mudo nunca mudam de forma abrupta (elimina estalos ao
        // alternar Monitorar/Som/Mudo ou arrastar o fader durante a reprodução).
        for f in 0..frames {
            let i = f * 2;
            let gm = self.gate[0].next() * self.vol[0].next() * self.mute[0].next();
            let gd = self.gate[1].next() * self.vol[1].next() * self.mute[1].next();
            // Master desligado fecha o barramento de monitoramento; o próprio
            // botão do Master não injeta áudio algum.
            let gmaster = self.gate[2].next();
            master[i] = (mic[i] * gm + desktop[i] * gd) * gmaster;
            master[i + 1] = (mic[i + 1] * gm + desktop[i + 1] * gd) * gmaster;
        }
        self.ch[2].process_block(2, &shared.channels[2], master);
        for f in 0..frames {
            let vm = self.vol[2].next() * self.mute[2].next();
            master[f * 2] *= vm;
            master[f * 2 + 1] *= vm;
        }
    }
}

// ---------------------------------------------------------------------------
// Backend real: captura/playback via PipeWire/PulseAudio (parec/pacat)
// ---------------------------------------------------------------------------

struct Runtime {
    stop: Arc<AtomicBool>,
    children: Vec<Child>,
    threads: Vec<JoinHandle<()>>,
}

impl Runtime {
    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Release);
        for c in self.children.iter_mut() {
            let _ = c.kill();
        }
        for c in self.children.iter_mut() {
            let _ = c.wait();
        }
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn kill_all(children: &mut [Child]) {
    for c in children.iter_mut() {
        let _ = c.kill();
        let _ = c.wait();
    }
}

fn spawn_capture(device: &str) -> std::io::Result<Child> {
    let mut cmd = Command::new("parec");
    cmd.args([
        "--format=float32le",
        "--rate=48000",
        "--channels=2",
        "--client-name=LivecoreStudio",
        "--latency-msec=5",
    ]);
    let dev = device.trim();
    if !dev.is_empty() && dev != "default" {
        cmd.arg(format!("--device={}", dev));
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
}

fn spawn_playback(device: &str) -> std::io::Result<Child> {
    let mut cmd = Command::new("pacat");
    cmd.args([
        "--playback",
        "--format=float32le",
        "--rate=48000",
        "--channels=2",
        "--client-name=LivecoreStudio",
        "--latency-msec=8",
    ]);
    let dev = device.trim();
    if !dev.is_empty() && dev != "default" {
        cmd.arg(format!("--device={}", dev));
    }
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn spawn_reader(mut out: ChildStdout, ring: Arc<SpscRing>, stop: Arc<AtomicBool>) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut bytes = [0u8; BLOCK * 2 * 4];
        let mut block = [0f32; BLOCK * 2];
        let need = BLOCK * 2;
        while !stop.load(Ordering::Relaxed) {
            if out.read_exact(&mut bytes).is_err() {
                break;
            }
            for (i, sample) in block.iter_mut().enumerate() {
                let o = i * 4;
                *sample =
                    f32::from_le_bytes([bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]]);
            }
            // Publica apenas blocos inteiros (nunca deixa amostras parciais no
            // anel). Se não houver espaço, descarta o bloco novo em vez de
            // bloquear a leitura do pipe e acumular latência.
            if ring.free() >= need {
                let _ = ring.push(&block);
            }
        }
    })
}

fn spawn_writer(
    mut inp: ChildStdin,
    ring: Arc<SpscRing>,
    stop: Arc<AtomicBool>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut block = [0f32; BLOCK * 2];
        let mut bytes = [0u8; BLOCK * 2 * 4];
        let need = BLOCK * 2;
        while !stop.load(Ordering::Relaxed) {
            // Mantém no máximo ~4 blocos (~21 ms) na fila de saída: se o
            // dispositivo atrasar, descarta o áudio mais antigo.
            let len = ring.len();
            if len > need * 4 {
                let drop = (len - need * 2) & !1;
                ring.discard(drop);
            }
            if ring.len() >= need && ring.pop(&mut block) == need {
                for (i, sample) in block.iter().enumerate() {
                    bytes[i * 4..i * 4 + 4].copy_from_slice(&sample.to_le_bytes());
                }
                if inp.write_all(&bytes).is_err() {
                    break;
                }
            } else {
                // Poll curto para não adicionar jitter de envio ao pacat.
                thread::sleep(Duration::from_micros(250));
            }
        }
    })
}

/// Preenche `buf` com um bloco do anel de entrada. Mantém ~1 bloco de reserva
/// (jitter buffer) por fonte para absorver a diferença de fase entre as duas
/// capturas (microfone e monitor do desktop) sem zeros no meio do áudio.
/// Quando o anel fica vazio, volta a aguardar 2 blocos antes de retomar.
fn pop_timed_block(ring: &SpscRing, buf: &mut [f32], primed: &mut bool) {
    let need = buf.len();
    let len = ring.len();
    if len == 0 {
        *primed = false;
    }
    if !*primed {
        if len >= need * 2 {
            *primed = true;
        } else {
            buf.fill(0.0);
            return;
        }
    }
    // Limita o backlog a ~4 blocos (21 ms), voltando para 2 blocos.
    let len = ring.len();
    if len > need * 4 {
        let drop = (len - need * 2) & !1;
        ring.discard(drop);
    }
    let avail = ring.len().min(need) & !1;
    let got = if avail > 0 { ring.pop(&mut buf[..avail]) } else { 0 } & !1;
    if got < need {
        buf[got..].fill(0.0);
    }
}

fn spawn_processor_real(
    shared: Arc<EngineShared>,
    stop: Arc<AtomicBool>,
    mic_ring: Arc<SpscRing>,
    desk_ring: Arc<SpscRing>,
    play_ring: Arc<SpscRing>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut state = EngineState::new(&shared);
        let mut mic_buf = [0f32; BLOCK * 2];
        let mut desk_buf = [0f32; BLOCK * 2];
        let mut master_buf = [0f32; BLOCK * 2];
        let need = BLOCK * 2;

        // O ritmo de processamento é comandado pelos blocos que chegam do
        // microfone (mesmo relógio do PipeWire/PulseAudio), evitando drift
        // entre o temporizador da CPU e a captura. O Desktop mantém 1 bloco
        // de reserva para absorver a diferença de fase entre as capturas.
        let mut desk_primed = false;
        let mut last_block = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            if mic_ring.len() >= need {
                if mic_ring.pop(&mut mic_buf) < need {
                    mic_buf.fill(0.0);
                }
            } else {
                // Fallback: se a captura do microfone parar de entregar blocos,
                // continua a cadência em tempo real (silêncio + Desktop).
                if last_block.elapsed() < Duration::from_millis(15) {
                    thread::sleep(Duration::from_micros(250));
                    continue;
                }
                mic_buf.fill(0.0);
            }
            pop_timed_block(&desk_ring, &mut desk_buf, &mut desk_primed);
            state.process_block(&shared, &mut mic_buf, &mut desk_buf, &mut master_buf, false);
            shared.blocks_processed.fetch_add(1, Ordering::Relaxed);
            if play_ring.free() >= need {
                let _ = play_ring.push(&master_buf);
            }
            last_block = Instant::now();
        }
    })
}

fn spawn_processor_tone(
    shared: Arc<EngineShared>,
    stop: Arc<AtomicBool>,
    play_ring: Option<Arc<SpscRing>>,
) -> JoinHandle<()> {
    thread::spawn(move || {
        let mut state = EngineState::new(&shared);
        let mut mic_buf = [0f32; BLOCK * 2];
        let mut desk_buf = [0f32; BLOCK * 2];
        let mut master_buf = [0f32; BLOCK * 2];
        let period = Duration::from_secs_f64(BLOCK as f64 / SR_U32 as f64);
        let mut next = Instant::now();
        let mut phase = 0f32;
        let step = 2.0 * PI32 * 440.0 / SR;
        while !stop.load(Ordering::Relaxed) {
            desk_buf.fill(0.0);
            for f in 0..BLOCK {
                let s = (phase + f as f32 * step).sin() * 0.25;
                mic_buf[f * 2] = s;
                mic_buf[f * 2 + 1] = s;
            }
            phase += BLOCK as f32 * step;
            if phase > 2.0 * PI32 {
                phase -= 2.0 * PI32 * (phase / (2.0 * PI32)).floor();
            }
            state.process_block(&shared, &mut mic_buf, &mut desk_buf, &mut master_buf, true);
            shared.blocks_processed.fetch_add(1, Ordering::Relaxed);
            if let Some(ring) = &play_ring {
                let _ = ring.push(&master_buf);
            }
            next += period;
            let now = Instant::now();
            if next > now {
                thread::sleep(next - now);
            } else if now.duration_since(next) > Duration::from_millis(100) {
                next = now + period;
            }
        }
    })
}

// ---------------------------------------------------------------------------
// Handle público usado pela UI
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct EngineHandle {
    shared: Arc<EngineShared>,
    runtime: Arc<Mutex<Option<Runtime>>>,
}

impl EngineHandle {
    pub fn new() -> Self {
        Self {
            shared: Arc::new(EngineShared::new()),
            runtime: Arc::new(Mutex::new(None)),
        }
    }

    fn idx(ch: usize, fx: usize, p: usize) -> Option<usize> {
        if ch >= CHANNELS || fx >= FX_COUNT || p >= EFFECTS[fx].params.len() {
            None
        } else {
            Some(p)
        }
    }

    pub fn set_param(&self, ch: usize, fx: usize, p: usize, value: f32) {
        if let Some(p) = Self::idx(ch, fx, p) {
            let spec = &EFFECTS[fx].params[p];
            let v = sanitize_param(spec, value);
            self.shared.channels[ch].effects[fx].params[p].store(v);
        }
    }

    pub fn param(&self, ch: usize, fx: usize, p: usize) -> f32 {
        if let Some(p) = Self::idx(ch, fx, p) {
            self.shared.channels[ch].effects[fx].params[p].load()
        } else {
            0.0
        }
    }

    pub fn set_bypass(&self, ch: usize, fx: usize, bypass: bool) {
        if ch < CHANNELS && fx < FX_COUNT {
            self.shared.channels[ch].effects[fx]
                .bypass
                .store(bypass, Ordering::Release);
        }
    }

    pub fn is_bypassed(&self, ch: usize, fx: usize) -> bool {
        if ch < CHANNELS && fx < FX_COUNT {
            self.shared.channels[ch].effects[fx]
                .bypass
                .load(Ordering::Acquire)
        } else {
            true
        }
    }

    /// Fader do canal do mixer: volume linear 0.0..=1.0.
    pub fn set_volume(&self, ch: usize, volume: f32) {
        if ch < CHANNELS {
            let v = if volume.is_finite() { volume.clamp(0.0, 1.0) } else { 1.0 };
            self.shared.channels[ch].volume.store(v);
        }
    }

    pub fn volume(&self, ch: usize) -> f32 {
        if ch < CHANNELS {
            self.shared.channels[ch].volume.load()
        } else {
            0.0
        }
    }

    /// Botão Som/Mudo do canal (true = silenciado).
    pub fn set_muted(&self, ch: usize, muted: bool) {
        if ch < CHANNELS {
            self.shared.channels[ch].muted.store(muted, Ordering::Release);
        }
    }

    pub fn is_muted(&self, ch: usize) -> bool {
        if ch < CHANNELS {
            self.shared.channels[ch].muted.load(Ordering::Acquire)
        } else {
            false
        }
    }

    /// Botão Estéreo/Mono do canal (true = soma L+R em mono).
    pub fn set_mono(&self, ch: usize, mono: bool) {
        if ch < CHANNELS {
            self.shared.channels[ch].mono.store(mono, Ordering::Release);
        }
    }

    pub fn is_mono(&self, ch: usize) -> bool {
        if ch < CHANNELS {
            self.shared.channels[ch].mono.load(Ordering::Acquire)
        } else {
            false
        }
    }

    /// Roteamento de monitoramento por canal (Mic/Desktop/barramento Master).
    pub fn set_monitor(&self, ch: usize, enabled: bool) {
        if ch < CHANNELS {
            self.shared.channels[ch].monitor.store(enabled, Ordering::Release);
        }
    }

    pub fn is_monitor(&self, ch: usize) -> bool {
        if ch < CHANNELS {
            self.shared.channels[ch].monitor.load(Ordering::Acquire)
        } else {
            false
        }
    }

    /// Volta o efeito aos padrões de fábrica (parâmetros + bypass inicial).
    pub fn reset_effect(&self, ch: usize, fx: usize) {
        if ch >= CHANNELS || fx >= FX_COUNT {
            return;
        }
        for p in 0..EFFECTS[fx].params.len() {
            self.shared.channels[ch].effects[fx].params[p].store(param_default(fx, p));
        }
        self.set_bypass(ch, fx, default_bypass(ch, fx));
    }

    pub fn snapshot_effect(&self, ch: usize, fx: usize) -> (Vec<f32>, bool) {
        let mut params = Vec::new();
        if ch < CHANNELS && fx < FX_COUNT {
            for p in 0..EFFECTS[fx].params.len() {
                params.push(self.param(ch, fx, p));
            }
        }
        (params, self.is_bypassed(ch, fx))
    }

    pub fn apply_effect(&self, ch: usize, fx: usize, params: &[f32], bypass: bool) {
        if ch >= CHANNELS || fx >= FX_COUNT {
            return;
        }
        for (p, v) in params.iter().enumerate().take(EFFECTS[fx].params.len()) {
            self.set_param(ch, fx, p, *v);
        }
        self.set_bypass(ch, fx, bypass);
    }

    pub fn meters(&self, ch: usize) -> MeterReading {
        if ch >= CHANNELS {
            return MeterReading::default();
        }
        let c = &self.shared.channels[ch];
        MeterReading {
            peak: c.meter_peak.load(),
            rms: c.meter_rms.load(),
            gr: c.meter_gr.load(),
        }
    }

    pub fn mode(&self) -> EngineMode {
        EngineMode::from_u32(self.shared.mode.load(Ordering::Acquire))
    }

    pub fn blocks_processed(&self) -> u64 {
        self.shared.blocks_processed.load(Ordering::Relaxed)
    }

    pub fn stop(&self) {
        let rt = self.runtime.lock().map(|mut g| g.take()).ok().flatten();
        drop(rt);
        self.shared.mode.store(EngineMode::Stopped.to_u32(), Ordering::Release);
    }

    /// Inicia captura real (microfone + Desktop/monitor) e playback no
    /// dispositivo de saída configurado. Retorna erro descritivo se `parec`
    /// ou `pacat` não estiverem disponíveis / o servidor de áudio falhar.
    pub fn start_real(&self, cfg: &BackendConfig) -> Result<(), String> {
        self.stop();
        let mut children: Vec<Child> = Vec::new();

        let mic_out = match spawn_capture(&cfg.input_device) {
            Ok(mut c) => {
                let o = c.stdout.take();
                children.push(c);
                match o {
                    Some(o) => o,
                    None => {
                        kill_all(&mut children);
                        return Err("Não foi possível abrir o pipe de captura (parec).".into());
                    }
                }
            }
            Err(e) => {
                return Err(format!(
                    "Falha ao iniciar captura (parec): {}. Verifique PipeWire/PulseAudio.",
                    e
                ));
            }
        };

        let desk_out = match spawn_capture(&cfg.desktop_device) {
            Ok(mut c) => {
                let o = c.stdout.take();
                children.push(c);
                o
            }
            Err(_) => None,
        };

        let play_in = match spawn_playback(&cfg.output_device) {
            Ok(mut c) => {
                let i = c.stdin.take();
                children.push(c);
                match i {
                    Some(i) => i,
                    None => {
                        kill_all(&mut children);
                        return Err("Não foi possível abrir o pipe de saída (pacat).".into());
                    }
                }
            }
            Err(e) => {
                kill_all(&mut children);
                return Err(format!(
                    "Falha ao iniciar saída (pacat): {}. Verifique PipeWire/PulseAudio.",
                    e
                ));
            }
        };

        let stop = Arc::new(AtomicBool::new(false));
        let mic_ring = Arc::new(SpscRing::new(1 << 15));
        let desk_ring = Arc::new(SpscRing::new(1 << 15));
        let play_ring = Arc::new(SpscRing::new(1 << 15));

        let mut threads = Vec::new();
        threads.push(spawn_reader(mic_out, mic_ring.clone(), stop.clone()));
        if let Some(d) = desk_out {
            threads.push(spawn_reader(d, desk_ring.clone(), stop.clone()));
        }
        threads.push(spawn_writer(play_in, play_ring.clone(), stop.clone()));
        threads.push(spawn_processor_real(
            self.shared.clone(),
            stop.clone(),
            mic_ring,
            desk_ring,
            play_ring,
        ));

        let rt = Runtime {
            stop,
            children,
            threads,
        };
        if let Ok(mut g) = self.runtime.lock() {
            *g = Some(rt);
        }
        self.shared.mode.store(EngineMode::Real.to_u32(), Ordering::Release);
        Ok(())
    }

    /// Inicia o processamento com um tom senoidal de 440 Hz como fonte
    /// (teste rápido de FX/medidores). Tenta tocar no dispositivo de saída,
    /// mas funciona mesmo sem saída disponível.
    pub fn start_tone(&self, output_device: &str) -> Result<(), String> {
        self.stop();
        let stop = Arc::new(AtomicBool::new(false));
        let mut children: Vec<Child> = Vec::new();
        let mut threads: Vec<JoinHandle<()>> = Vec::new();
        let mut play_ring: Option<Arc<SpscRing>> = None;

        if let Ok(mut c) = spawn_playback(output_device) {
            if let Some(inp) = c.stdin.take() {
                let ring = Arc::new(SpscRing::new(1 << 15));
                threads.push(spawn_writer(inp, ring.clone(), stop.clone()));
                play_ring = Some(ring);
                children.push(c);
            } else {
                let _ = c.kill();
                let _ = c.wait();
            }
        }

        threads.push(spawn_processor_tone(
            self.shared.clone(),
            stop.clone(),
            play_ring,
        ));
        let rt = Runtime {
            stop,
            children,
            threads,
        };
        if let Ok(mut g) = self.runtime.lock() {
            *g = Some(rt);
        }
        self.shared.mode.store(EngineMode::Tone.to_u32(), Ordering::Release);
        Ok(())
    }
}

impl Default for EngineHandle {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Testes da engine (processamento real em buffers f32 48 kHz)
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    struct Rig {
        shared: EngineShared,
        state: EngineState,
    }

    impl Rig {
        fn new(shared: EngineShared) -> Self {
            let state = EngineState::new(&shared);
            Self { shared, state }
        }

        /// Processa um bloco estéreo em `mic` (canal 0), `desktop` (canal 1) ou
        /// ambos, e devolve a saída do Master (canal 2).
        fn block(
            &mut self,
            mut mic_in: impl FnMut(usize) -> (f32, f32),
            mut desk_in: impl FnMut(usize) -> (f32, f32),
        ) -> [f32; BLOCK * 2] {
            let mut mic = [0f32; BLOCK * 2];
            let mut desk = [0f32; BLOCK * 2];
            let mut master = [0f32; BLOCK * 2];
            for f in 0..BLOCK {
                let (l, r) = mic_in(f);
                mic[f * 2] = l;
                mic[f * 2 + 1] = r;
                let (l, r) = desk_in(f);
                desk[f * 2] = l;
                desk[f * 2 + 1] = r;
            }
            self.state.process_block(&self.shared, &mut mic, &mut desk, &mut master, false);
            master
        }

        fn block_mic(&mut self, f: impl FnMut(usize) -> (f32, f32)) -> [f32; BLOCK * 2] {
            self.block(f, |_| (0.0, 0.0))
        }

        fn block_desk(&mut self, f: impl FnMut(usize) -> (f32, f32)) -> [f32; BLOCK * 2] {
            self.block(|_| (0.0, 0.0), f)
        }
    }

    fn shared_with(ch: usize, fx: usize, params: &[(usize, f32)], bypass: Option<bool>) -> EngineShared {
        let shared = EngineShared::new();
        for &(p, v) in params {
            shared.channels[ch].effects[fx].params[p].store(v);
        }
        if let Some(b) = bypass {
            shared.channels[ch].effects[fx].bypass.store(b, Ordering::Release);
        }
        shared
    }

    fn sine_closure(freq: f32, amp: f32) -> impl FnMut(usize) -> (f32, f32) {
        let mut phase = 0f32;
        let step = 2.0 * PI32 * freq / SR;
        move |_| {
            let s = phase.sin() * amp;
            phase += step;
            if phase > 2.0 * PI32 {
                phase -= 2.0 * PI32;
            }
            (s, s)
        }
    }

    #[test]
    fn ring_buffer_is_fifo_and_bounded() {
        let ring = SpscRing::new(8);
        assert_eq!(ring.push(&[1.0, 2.0, 3.0]), 3);
        assert_eq!(ring.len(), 3);
        assert_eq!(ring.push(&[4.0, 5.0, 6.0, 7.0, 8.0, 9.0, 10.0]), 5);
        assert_eq!(ring.len(), 8);
        assert_eq!(ring.push(&[11.0]), 0);
        let mut out = [0f32; 10];
        assert_eq!(ring.pop(&mut out), 8);
        assert_eq!(out[..8], [1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0, 8.0]);
        assert_eq!(ring.len(), 0);
    }

    #[test]
    fn master_limiter_guarantees_ceiling_and_reports_gr() {
        let shared = EngineShared::new();
        for fx in 0..8 {
            shared.channels[0].effects[fx].bypass.store(true, Ordering::Release);
        }
        shared.channels[2].effects[0].params[0].store(12.0); // +12 dB de ganho no Master
        let mut rig = Rig::new(shared);
        let mut input = sine_closure(1000.0, 0.8);
        let mut max_abs = 0f32;
        for _ in 0..40 {
            let out = rig.block_mic(|f| input(f));
            for &v in &out {
                max_abs = max_abs.max(v.abs());
            }
        }
        let ceiling = db_to_lin(-1.0);
        assert!(max_abs <= ceiling + 1e-4, "max_abs={} ceiling={}", max_abs, ceiling);
        assert!(rig.shared.channels[2].meter_gr.load() > 1.0);
        assert!(rig.shared.channels[2].meter_peak.load() > 0.1);
    }

    #[test]
    fn compressor_reduces_gain_and_bypass_is_transparent() {
        // Mic/Aux: compressor ativo (threshold -18, ratio 4). Sinal -6 dBFS.
        let shared = EngineShared::new();
        shared.channels[0].effects[1].bypass.store(true, Ordering::Release); // sem gate
        let mut rig = Rig::new(shared);
        let mut input = sine_closure(1000.0, 0.5);
        let mut steady_peak = 0f32;
        for b in 0..30 {
            let out = rig.block_mic(|f| input(f));
            if b >= 15 {
                for &v in &out {
                    steady_peak = steady_peak.max(v.abs());
                }
            }
        }
        // -6 dB menos ~9 dB de GR => ~0.18; aceita margem de ataque/release.
        assert!(steady_peak < 0.3, "steady_peak={}", steady_peak);
        assert!(rig.shared.channels[0].meter_gr.load() > 4.0);

        // Bypass total no Mic/Aux: sinal passa praticamente inalterado.
        let shared = EngineShared::new();
        for fx in 1..8 {
            shared.channels[0].effects[fx].bypass.store(true, Ordering::Release);
        }
        let mut rig = Rig::new(shared);
        let mut input = sine_closure(1000.0, 0.5);
        let mut steady_peak = 0f32;
        for b in 0..30 {
            let out = rig.block_mic(|f| input(f));
            if b >= 15 {
                for &v in &out {
                    steady_peak = steady_peak.max(v.abs());
                }
            }
        }
        assert!((steady_peak - 0.5).abs() < 0.01, "steady_peak={}", steady_peak);
        assert!(rig.shared.channels[0].meter_gr.load() < 0.01);
    }

    #[test]
    fn eq_boosts_selected_frequency() {
        // Desktop (canal 1): EQ ativo, banda de 1 kHz com +12 dB.
        let shared = shared_with(1, 2, &[(3, 12.0)], Some(false));
        let mut rig = Rig::new(shared);
        let mut input = sine_closure(1000.0, 0.1);
        for _ in 0..80 {
            let _ = rig.block_desk(|f| input(f));
        }
        let rms = rig.shared.channels[1].meter_rms.load();
        // Entrada 0.1 seno => RMS ~0.0707; +12 dB => ~0.28.
        assert!(rms > 0.2, "rms={}", rms);
    }

    #[test]
    fn noise_gate_attenuates_quiet_signal_and_passes_loud() {
        let shared = EngineShared::new();
        shared.channels[0].effects[1].bypass.store(false, Ordering::Release);
        shared.channels[0].effects[3].bypass.store(true, Ordering::Release); // isola o gate
        let mut rig = Rig::new(shared);
        let mut quiet = sine_closure(500.0, 0.0001);
        for _ in 0..60 {
            let _ = rig.block_mic(|f| quiet(f));
        }
        let quiet_rms = rig.shared.channels[0].meter_rms.load();
        assert!(quiet_rms < 0.00005, "quiet_rms={}", quiet_rms);

        let mut loud = sine_closure(500.0, 0.5);
        for _ in 0..40 {
            let _ = rig.block_mic(|f| loud(f));
        }
        assert!(rig.shared.channels[0].meter_rms.load() > 0.2);
    }

    #[test]
    fn sanitize_param_snaps_to_spec_step_and_range() {
        let gain = &EFFECTS[0].params[0]; // -24..24, passo 0.5 dB, 1 dígito
        assert_eq!(sanitize_param(gain, 3.27), 3.5);
        assert_eq!(sanitize_param(gain, 3.24), 3.0);
        assert_eq!(sanitize_param(gain, 99.0), 24.0);
        assert_eq!(sanitize_param(gain, f32::NAN), gain.default);
        let ratio = &EFFECTS[3].params[1]; // 1..20, passo 0.1, 1 dígito
        assert_eq!(sanitize_param(ratio, 4.26), 4.3);
        assert_eq!(sanitize_param(ratio, 0.0), 1.0);
    }

    #[test]
    fn reverb_and_plate_generate_distinct_tails() {
        let mut tails = Vec::new();
        for fx in [5usize, 6usize] {
            // Desktop com Reverb/Plate ativo, mix 50%, decay 2 s.
            let shared = shared_with(1, fx, &[(0, 2.0), (1, 50.0)], Some(false));
            let mut rig = Rig::new(shared);
            let mut tail_energy = 0f64;
            for b in 0..40 {
                let out = rig.block_desk(|f| {
                    if b == 0 && f == 0 {
                        (0.8, 0.8)
                    } else {
                        (0.0, 0.0)
                    }
                });
                if b >= 10 {
                    for &v in &out {
                        tail_energy += (v as f64) * (v as f64);
                    }
                }
            }
            assert!(tail_energy > 1e-4, "sem cauda: fx={}", fx);
            tails.push(tail_energy);
        }
        assert!(tails[0] != tails[1], "Reverb e Plate devem diferir: {:?}", tails);
    }

    #[test]
    fn bypass_crossfade_has_no_large_step() {
        // Desktop: liga/desliga o Reverb (mix 80%) no meio de um seno de 0.2.
        let shared = shared_with(1, 5, &[(1, 80.0)], Some(true));
        let mut rig = Rig::new(shared);
        let mut input = sine_closure(440.0, 0.2);
        let mut prev = [0f32; 2];
        let mut max_step = 0f32;
        for b in 0..30 {
            if b == 10 {
                rig.shared.channels[1].effects[5].bypass.store(false, Ordering::Release);
            }
            if b == 20 {
                rig.shared.channels[1].effects[5].bypass.store(true, Ordering::Release);
            }
            let out = rig.block_desk(|f| input(f));
            for f in 0..BLOCK {
                for c in 0..2 {
                    let v = out[f * 2 + c];
                    // Ignora o início (delay do look-ahead do limiter a encher).
                    if b > 1 {
                        max_step = max_step.max((v - prev[c]).abs());
                    }
                    prev[c] = v;
                }
            }
        }
        // Passo natural de um seno de 440 Hz/0.2 em 48 kHz ~= 0.0115; o
        // crossfade de bypass não deve gerar degraus audíveis (> 0.05).
        assert!(max_step < 0.06, "max_step={}", max_step);
    }

    #[test]
    fn reset_and_apply_effect_snapshots() {
        let h = EngineHandle::new();
        h.set_param(0, 2, 3, 6.0);
        h.set_bypass(0, 2, false);
        let (snap, byp) = h.snapshot_effect(0, 2);
        assert_eq!(snap[3], 6.0);
        assert!(!byp);
        h.reset_effect(0, 2);
        assert_eq!(h.param(0, 2, 3), 0.0);
        assert!(h.is_bypassed(0, 2));
        h.apply_effect(0, 2, &snap, byp);
        assert_eq!(h.param(0, 2, 3), 6.0);
        assert!(!h.is_bypassed(0, 2));
        h.set_param(0, 2, 3, 999.0);
        assert_eq!(h.param(0, 2, 3), 15.0);
    }

    #[test]
    fn tone_processor_runs_and_updates_meters() {
        let h = EngineHandle::new();
        h.start_tone("").unwrap();
        let deadline = Instant::now() + Duration::from_millis(800);
        while h.blocks_processed() < 8 && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(h.mode(), EngineMode::Tone);
        let blocks = h.blocks_processed();
        assert!(blocks >= 8, "blocks={}", blocks);
        let m0 = h.meters(0);
        let m2 = h.meters(2);
        assert!(m0.rms > 0.05, "mic rms={}", m0.rms);
        assert!(m2.rms > 0.05, "master rms={}", m2.rms);
        h.stop();
        assert_eq!(h.mode(), EngineMode::Stopped);
    }

    fn rms(out: &[f32]) -> f32 {
        (out.iter().map(|v| v * v).sum::<f32>() / out.len().max(1) as f32).sqrt()
    }

    fn bypass_all_fx(shared: &EngineShared) {
        for ch in 0..CHANNELS {
            for fx in 0..FX_COUNT {
                shared.channels[ch].effects[fx].bypass.store(true, Ordering::Release);
            }
        }
    }

    #[test]
    fn monitor_routing_and_fader_control_audible_output() {
        // Só o Mic monitorado e Master ativo: sai o Mic, não o Desktop.
        let shared = EngineShared::new();
        bypass_all_fx(&shared);
        shared.channels[1].monitor.store(false, Ordering::Release);
        let mut rig = Rig::new(shared);
        let out = rig.block(|_| (0.2, 0.2), |_| (0.3, 0.3));
        let r = rms(&out);
        assert!((r - 0.2).abs() < 1e-3, "mic-only rms={}", r);

        // Mic/Desktop desligados: Master ativo sozinho não gera nem deixa ouvir som.
        let shared = EngineShared::new();
        bypass_all_fx(&shared);
        shared.channels[0].monitor.store(false, Ordering::Release);
        shared.channels[1].monitor.store(false, Ordering::Release);
        shared.channels[2].monitor.store(true, Ordering::Release);
        let mut rig = Rig::new(shared);
        let out = rig.block(|_| (0.2, 0.2), |_| (0.3, 0.3));
        assert!(out.iter().all(|v| v.abs() < 1e-6), "master alone should be silent");
        // Mesmo sem monitoramento, os medidores de entrada continuam a reagir
        // ao som capturado (indicador visual de sinal).
        assert!(rig.shared.channels[0].meter_peak.load() > 0.1, "mic meter deve subir sem monitorar");
        assert!(rig.shared.channels[1].meter_peak.load() > 0.1, "desktop meter deve subir sem monitorar");
        assert!(rig.shared.channels[0].meter_rms.load() > 0.1);
        assert!(rig.shared.channels[1].meter_rms.load() > 0.1);

        // Master desligado fecha o barramento de monitoramento mesmo com Mic ligado.
        let shared = EngineShared::new();
        bypass_all_fx(&shared);
        shared.channels[0].monitor.store(true, Ordering::Release);
        shared.channels[1].monitor.store(false, Ordering::Release);
        shared.channels[2].monitor.store(false, Ordering::Release);
        let mut rig = Rig::new(shared);
        let out = rig.block(|_| (0.2, 0.2), |_| (0.0, 0.0));
        assert!(out.iter().all(|v| v.abs() < 1e-6), "master off should mute monitoring bus");

        // Fader do Mic a 50% reduz a saída para metade.
        let shared = EngineShared::new();
        bypass_all_fx(&shared);
        shared.channels[0].volume.store(0.5);
        shared.channels[1].monitor.store(false, Ordering::Release);
        let mut rig = Rig::new(shared);
        let out = rig.block(|_| (0.2, 0.2), |_| (0.0, 0.0));
        let r = rms(&out);
        assert!((r - 0.1).abs() < 1e-3, "mic fader 50% rms={}", r);
    }

    #[test]
    fn engine_handle_volume_and_monitor_accessors_are_safe() {
        let h = EngineHandle::new();
        assert_eq!(h.volume(0), 1.0);
        assert!(h.is_monitor(0));
        h.set_volume(1, 0.42);
        assert!((h.volume(1) - 0.42).abs() < 1e-6);
        h.set_volume(1, 9.0);
        assert_eq!(h.volume(1), 1.0);
        h.set_volume(1, -1.0);
        assert_eq!(h.volume(1), 0.0);
        h.set_volume(1, f32::NAN);
        assert_eq!(h.volume(1), 1.0);
        h.set_monitor(0, false);
        assert!(!h.is_monitor(0));
        h.set_monitor(2, false);
        assert!(!h.is_monitor(2));
        assert_eq!(h.volume(99), 0.0);
        assert!(!h.is_monitor(99));
        h.set_muted(0, true);
        assert!(h.is_muted(0));
        h.set_muted(0, false);
        assert!(!h.is_muted(0));
        h.set_mono(1, true);
        assert!(h.is_mono(1));
        h.set_mono(1, false);
        assert!(!h.is_mono(1));
        assert!(!h.is_mono(99));
        assert!(!h.is_muted(99));
    }

    #[test]
    fn fader_and_monitor_changes_are_smoothed_without_steps() {
        let shared = EngineShared::new();
        bypass_all_fx(&shared);
        shared.channels[0].monitor.store(true, Ordering::Release);
        shared.channels[1].monitor.store(false, Ordering::Release);
        shared.channels[2].monitor.store(true, Ordering::Release);
        let mut rig = Rig::new(shared);
        // Aquece com sinal DC de 0.2.
        let _ = rig.block(|_| (0.2, 0.2), |_| (0.0, 0.0));
        let mut prev = 0.2f32;
        let mut max_step = 0f32;
        for b in 0..12 {
            if b == 2 {
                rig.shared.channels[0].volume.store(0.0);
            }
            if b == 6 {
                rig.shared.channels[2].monitor.store(false, Ordering::Release);
            }
            if b == 9 {
                rig.shared.channels[2].monitor.store(true, Ordering::Release);
                rig.shared.channels[0].volume.store(1.0);
            }
            let out = rig.block(|_| (0.2, 0.2), |_| (0.0, 0.0));
            // Usa a saída real do Master (canal 2) via bloco do Desktop? O
            // helper devolve a saída do Master; amostra central do bloco.
            for &v in &out {
                max_step = max_step.max((v - prev).abs());
                prev = v;
            }
        }
        assert!(max_step < 0.01, "degrau audível no fader/monitor: {}", max_step);
    }

    #[test]
    fn mono_folds_channels_and_mute_silences_output() {
        let shared = EngineShared::new();
        bypass_all_fx(&shared);
        shared.channels[0].monitor.store(true, Ordering::Release);
        shared.channels[1].monitor.store(false, Ordering::Release);
        shared.channels[2].monitor.store(true, Ordering::Release);
        shared.channels[0].mono.store(true, Ordering::Release);
        let mut rig = Rig::new(shared);
        // Estéreo com apenas L preenchido: em Mono fica 0.5*(0.2+0)=0.1 nos dois lados.
        for _ in 0..25 {
            let _ = rig.block_mic(|_| (0.2, 0.0));
        }
        let out = rig.block_mic(|_| (0.2, 0.0));
        assert!((out[0] - out[1]).abs() < 1e-4, "L/R diferentes em mono: {} vs {}", out[0], out[1]);
        let peak = rig.shared.channels[0].meter_peak.load();
        assert!((peak - 0.1).abs() < 0.01, "pico mono inesperado: {}", peak);

        // Mudo suavizado: após ~15 ms (alguns blocos) a saída fica em silêncio.
        rig.shared.channels[0].muted.store(true, Ordering::Release);
        for _ in 0..25 {
            let _ = rig.block_mic(|_| (0.2, 0.0));
        }
        let out = rig.block_mic(|_| (0.2, 0.0));
        let max_abs = out.iter().fold(0f32, |a, &v| a.max(v.abs()));
        assert!(max_abs < 1e-3, "canal mudo ainda audível: {}", max_abs);
    }

    #[test]
    fn pop_timed_block_keeps_jitter_reserve_and_silences_underrun() {
        let ring = SpscRing::new(64);
        let mut buf = [0f32; 8];
        let mut primed = false;
        // Com apenas 1 bloco ainda não inicia (aguarda reserva de 1 bloco).
        ring.push(&[1.0; 8]);
        pop_timed_block(&ring, &mut buf, &mut primed);
        assert!(buf.iter().all(|&v| v == 0.0));
        // Com 2 blocos inicia consumindo o mais antigo e mantém 1 de reserva.
        ring.push(&[2.0; 8]);
        pop_timed_block(&ring, &mut buf, &mut primed);
        assert!(buf.iter().all(|&v| v == 1.0));
        assert_eq!(ring.len(), 8);
        // Sem bloco novo, o próximo tick consome a reserva e depois zera.
        pop_timed_block(&ring, &mut buf, &mut primed);
        assert!(buf.iter().all(|&v| v == 2.0));
        pop_timed_block(&ring, &mut buf, &mut primed);
        assert!(buf.iter().all(|&v| v == 0.0));
        // Backlog excessivo é limitado (mantém 2 blocos).
        for _ in 0..8 {
            ring.push(&[3.0; 8]);
        }
        pop_timed_block(&ring, &mut buf, &mut primed);
        assert!(ring.len() <= 16, "backlog não limitado: {}", ring.len());
    }

}
