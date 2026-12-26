//! Janela única de controlo dos efeitos (Filtros) de vídeo do Livecore Studio.
//!
//! - Uma única janela não-modal com abas (GtkNotebook), uma por efeito, na
//!   mesma ordem da lista/menu: LUT, Chroma Key, Color Key, SDR→HDR,
//!   Correção de Cor, Nitidez e Remoção de Ruído.
//! - `open_for_effect(effect_kind, layer_id)` foca a janela existente e muda
//!   para a aba pedida, ou cria-a se ainda não existir.
//! - O estado ativo (✓ na lista) é espelhado no toggle Ativado/Bypass e o
//!   estado dos parâmetros vive em `SceneObject.fx` (undo/redo incluídos).
//! - Cada alteração é publicada num `LayerFxShared` com átomos (snapshot
//!   tipado `Copy`, sem locks nem alocações para a thread de renderização).

use super::*;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering as AtomicOrd};

pub const FX_COUNT: usize = 7;
pub const MAX_FX_PARAMS: usize = 8;

#[derive(Clone, Copy)]
pub enum FxParamKind {
    Number,
    Percent,
    Choice(&'static [&'static str]),
    Color,
    File,
}

#[derive(Clone, Copy)]
pub struct FxParamDef {
    pub key: &'static str,
    pub label_pt: &'static str,
    pub label_en: &'static str,
    pub unit: &'static str,
    pub min: f32,
    pub max: f32,
    pub step: f32,
    pub digits: u32,
    pub default: f32,
    pub color_default: [f32; 3],
    pub kind: FxParamKind,
}

const fn num(
    key: &'static str, label_pt: &'static str, label_en: &'static str, unit: &'static str,
    min: f32, max: f32, step: f32, digits: u32, default: f32,
) -> FxParamDef {
    FxParamDef {
        key, label_pt, label_en, unit, min, max, step, digits, default,
        color_default: [0.0, 0.0, 0.0], kind: FxParamKind::Number,
    }
}

const fn pct(key: &'static str, label_pt: &'static str, label_en: &'static str, default: f32) -> FxParamDef {
    FxParamDef {
        key, label_pt, label_en, unit: "%", min: 0.0, max: 100.0, step: 1.0, digits: 0, default,
        color_default: [0.0, 0.0, 0.0], kind: FxParamKind::Percent,
    }
}

const fn choice(
    key: &'static str, label_pt: &'static str, label_en: &'static str, opts: &'static [&'static str],
) -> FxParamDef {
    FxParamDef {
        key, label_pt, label_en, unit: "", min: 0.0, max: (opts.len().saturating_sub(1)) as f32,
        step: 1.0, digits: 0, default: 0.0, color_default: [0.0, 0.0, 0.0],
        kind: FxParamKind::Choice(opts),
    }
}

const fn color(
    key: &'static str, label_pt: &'static str, label_en: &'static str, rgb: [f32; 3],
) -> FxParamDef {
    FxParamDef {
        key, label_pt, label_en, unit: "", min: 0.0, max: 1.0, step: 0.01, digits: 0, default: 0.0,
        color_default: rgb, kind: FxParamKind::Color,
    }
}

const fn file(key: &'static str, label_pt: &'static str, label_en: &'static str) -> FxParamDef {
    FxParamDef {
        key, label_pt, label_en, unit: "", min: 0.0, max: 0.0, step: 0.0, digits: 0, default: 0.0,
        color_default: [0.0, 0.0, 0.0], kind: FxParamKind::File,
    }
}

const LUT_SPACES: &[&str] = &["Rec.709", "sRGB", "DCI-P3", "Rec.2020"];
const COLOR_KEY_MODES: &[&str] = &["Remover cor", "Manter cor", "Substituir por transparência"];

pub struct FxDef {
    pub id: &'static str,
    pub icon: &'static str,
    pub desc_pt: &'static str,
    pub desc_en: &'static str,
    pub params: &'static [FxParamDef],
}

pub static FX_DEFS: [FxDef; FX_COUNT] = [
    FxDef {
        id: "LUT",
        icon: "image-adjust-color-symbolic",
        desc_pt: "Aplica uma tabela de cor 3D (.cube) à imagem da camada, com intensidade ajustável.",
        desc_en: "Applies a 3D color lookup table (.cube) to the layer image with adjustable intensity.",
        params: &[
            file("file", "Ficheiro LUT (.cube)", "LUT file (.cube)"),
            pct("intensity", "Intensidade", "Intensity", 100.0),
            choice("space", "Espaço de Cor", "Color Space", LUT_SPACES),
        ],
    },
    FxDef {
        id: "Chroma Key",
        icon: "color-select-symbolic",
        desc_pt: "Remove o fundo pela cor-chave (verde/azul) com similaridade, suavidade e supressão de spill.",
        desc_en: "Removes the background by key color (green/blue) with similarity, feather and spill suppression.",
        params: &[
            color("key_color", "Cor-chave", "Key color", [0.0, 1.0, 0.0]),
            pct("similarity", "Similaridade", "Similarity", 38.0),
            pct("feather", "Suavidade (Feather)", "Feather", 12.0),
            pct("spill", "Spill Suppression", "Spill Suppression", 45.0),
            pct("opacity", "Opacidade", "Opacity", 100.0),
        ],
    },
    FxDef {
        id: "Color Key",
        icon: "filter-raw-symbolic",
        desc_pt: "Remove ou preserva uma cor específica com tolerância, borda suave e modo de operação.",
        desc_en: "Removes or preserves a specific color with tolerance, soft edge and operation mode.",
        params: &[
            color("target_color", "Cor alvo", "Target color", [0.0, 0.5, 1.0]),
            pct("tolerance", "Tolerância", "Tolerance", 25.0),
            pct("soft_edge", "Borda suave", "Soft edge", 10.0),
            choice("mode", "Modo", "Mode", COLOR_KEY_MODES),
        ],
    },
    FxDef {
        id: "SDR→HDR",
        icon: "video-display-symbolic",
        desc_pt: "Expande a luminância para HDR com ganho de pico em nits, knee de highlights e saturação HDR.",
        desc_en: "Expands luminance to HDR with peak gain in nits, highlight knee and HDR saturation.",
        params: &[
            num("peak_nits", "Ganho de pico", "Peak gain", "nits", 80.0, 1000.0, 1.0, 0, 203.0),
            pct("knee", "Knee / Compressão de highlights", "Knee / Highlight compression", 35.0),
            num("hdr_saturation", "Saturação HDR", "HDR saturation", "%", 0.0, 200.0, 1.0, 0, 115.0),
        ],
    },
    FxDef {
        id: "Correção de Cor",
        icon: "image-adjust-color-symbolic",
        desc_pt: "Corrige exposição/brilho, contraste, saturação, temperatura e tint da camada.",
        desc_en: "Corrects exposure/brightness, contrast, saturation, temperature and tint for the layer.",
        params: &[
            num("exposure", "Exposição / Brilho", "Exposure / Brightness", "%", -100.0, 100.0, 1.0, 0, 0.0),
            num("contrast", "Contraste", "Contrast", "%", -100.0, 100.0, 1.0, 0, 0.0),
            num("saturation", "Saturação", "Saturation", "%", 0.0, 200.0, 1.0, 0, 100.0),
            num("temperature", "Temperatura", "Temperature", "", -100.0, 100.0, 1.0, 0, 0.0),
            num("tint", "Tint", "Tint", "", -100.0, 100.0, 1.0, 0, 0.0),
        ],
    },
    FxDef {
        id: "Nitidez",
        icon: "filter-photos-symbolic",
        desc_pt: "Realça microdetalhes e bordas com quantidade, raio, limiar e limite de halo.",
        desc_en: "Enhances micro-details and edges with amount, radius, threshold and halo limit.",
        params: &[
            num("amount", "Quantidade", "Amount", "%", 0.0, 200.0, 1.0, 0, 100.0),
            num("radius", "Raio", "Radius", "px", 0.1, 5.0, 0.1, 1, 1.2),
            pct("threshold", "Limiar", "Threshold", 5.0),
            pct("halo_limit", "Limite de halo", "Halo limit", 30.0),
        ],
    },
    FxDef {
        id: "Remoção de Ruído",
        icon: "applications-science-symbolic",
        desc_pt: "Reduz granulação ISO com força temporal e espacial, preservando o limiar de detalhe.",
        desc_en: "Reduces ISO grain with temporal and spatial strength while preserving detail threshold.",
        params: &[
            pct("temporal", "Força temporal", "Temporal strength", 40.0),
            pct("spatial", "Força espacial", "Spatial strength", 30.0),
            pct("detail", "Limiar de detalhe", "Detail threshold", 50.0),
        ],
    },
];

/// Estado tipado dos efeitos de vídeo de uma camada. Vive em `SceneObject.fx`.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerFxState {
    pub values: [[f32; MAX_FX_PARAMS]; FX_COUNT],
    pub color: [[f32; 3]; FX_COUNT],
    pub lut_path: String,
}

impl Default for LayerFxState {
    fn default() -> Self {
        let mut values = [[0.0f32; MAX_FX_PARAMS]; FX_COUNT];
        let mut color = [[0.0f32; 3]; FX_COUNT];
        for (fi, def) in FX_DEFS.iter().enumerate() {
            for (pi, p) in def.params.iter().enumerate() {
                match p.kind {
                    FxParamKind::Color => color[fi] = p.color_default,
                    _ => values[fi][pi] = p.default,
                }
            }
        }
        Self { values, color, lut_path: String::new() }
    }
}

impl LayerFxState {
    pub fn reset_filter(&mut self, fi: usize) {
        if fi >= FX_COUNT { return; }
        let d = LayerFxState::default();
        self.values[fi] = d.values[fi];
        self.color[fi] = d.color[fi];
        if fi == 0 {
            self.lut_path.clear();
        }
    }
}

fn clamp_param(fi: usize, pi: usize, v: f32) -> f32 {
    let Some(def) = FX_DEFS.get(fi) else { return v; };
    let Some(p) = def.params.get(pi) else { return v; };
    if !v.is_finite() {
        return p.default;
    }
    match p.kind {
        FxParamKind::Choice(opts) => {
            (v.round() as i32).clamp(0, opts.len().saturating_sub(1) as i32) as f32
        }
        FxParamKind::Number | FxParamKind::Percent => {
            let min = p.min as f64;
            let max = p.max as f64;
            let c = (v as f64).clamp(min, max);
            let step = p.step as f64;
            if step <= 0.0 || !step.is_finite() {
                return c as f32;
            }
            let snapped = (min + ((c - min) / step).round() * step).clamp(min, max);
            let factor = 10f64.powi(p.digits as i32);
            let rounded = (snapped * factor).round() / factor;
            (rounded as f32).clamp(p.min, p.max)
        }
        FxParamKind::Color | FxParamKind::File => p.default,
    }
}

/// Normaliza todos os parâmetros numéricos/percentuais/lista de um estado de
/// efeitos para a grelha de passos de cada `FxParamDef` (útil ao carregar
/// cenas antigas com valores quebrados). Cores e o campo LUT são preservados.
pub fn sanitize_state(state: &mut LayerFxState) {
    for (fi, def) in FX_DEFS.iter().enumerate() {
        for (pi, p) in def.params.iter().enumerate() {
            match p.kind {
                FxParamKind::Number | FxParamKind::Percent | FxParamKind::Choice(_) => {
                    state.values[fi][pi] = clamp_param(fi, pi, state.values[fi][pi]);
                }
                FxParamKind::Color => {
                    for c in 0..3 {
                        let v = state.color[fi][c];
                        state.color[fi][c] = if v.is_finite() { v.clamp(0.0, 1.0) } else { p.color_default[c] };
                    }
                }
                FxParamKind::File => {}
            }
        }
    }
}

/// Snapshot tipado `Copy` lido pelo pipeline de vídeo sem locks nem alocações.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LayerFxSnapshot {
    pub enabled: [bool; FX_COUNT],
    pub values: [[f32; MAX_FX_PARAMS]; FX_COUNT],
    pub color_rgb: [[f32; 3]; FX_COUNT],
}

/// Estado partilhado com o pipeline de vídeo (átomos, leitura lock-free).
pub struct LayerFxShared {
    enabled: [AtomicBool; FX_COUNT],
    values: [[AtomicU32; MAX_FX_PARAMS]; FX_COUNT],
    colors: [[AtomicU32; 3]; FX_COUNT],
}

impl LayerFxShared {
    pub fn new() -> Self {
        Self {
            enabled: std::array::from_fn(|_| AtomicBool::new(false)),
            values: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU32::new(0))),
            colors: std::array::from_fn(|_| std::array::from_fn(|_| AtomicU32::new(0))),
        }
    }

    pub fn store(&self, state: &LayerFxState, enabled: &[bool; FX_COUNT]) {
        for fi in 0..FX_COUNT {
            self.enabled[fi].store(enabled[fi], AtomicOrd::Release);
            for pi in 0..MAX_FX_PARAMS {
                let v = state.values[fi][pi];
                let v = if v.is_finite() { v } else { 0.0 };
                self.values[fi][pi].store(v.to_bits(), AtomicOrd::Release);
            }
            for c in 0..3 {
                let v = state.color[fi][c];
                let v = if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
                self.colors[fi][c].store(v.to_bits(), AtomicOrd::Release);
            }
        }
    }

    /// API lock-free para a thread de renderização de vídeo.
    #[allow(dead_code)]
    pub fn snapshot(&self) -> LayerFxSnapshot {
        LayerFxSnapshot {
            enabled: std::array::from_fn(|fi| self.enabled[fi].load(AtomicOrd::Acquire)),
            values: std::array::from_fn(|fi| {
                std::array::from_fn(|pi| {
                    f32::from_bits(self.values[fi][pi].load(AtomicOrd::Acquire))
                })
            }),
            color_rgb: std::array::from_fn(|fi| {
                std::array::from_fn(|c| {
                    f32::from_bits(self.colors[fi][c].load(AtomicOrd::Acquire))
                })
            }),
        }
    }
}

impl Default for LayerFxShared {
    fn default() -> Self {
        Self::new()
    }
}

// ---------------------------------------------------------------------------
// Estado da janela única (controlador)
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct AbFx {
    values: [f32; MAX_FX_PARAMS],
    color: [f32; 3],
    lut_path: String,
    enabled: bool,
}

#[derive(Clone)]
struct FxCtx {
    ui: Ui,
    updating: Rc<Cell<bool>>,
    layer: Rc<Cell<u64>>,
    status: gtk::Label,
    ab_slots: Rc<RefCell<HashMap<(u64, usize), [Option<AbFx>; 2]>>>,
    ab_view: Rc<Cell<u8>>,
}

#[derive(Clone)]
enum ParamCtl {
    Num {
        pi: usize,
        adj: gtk::Adjustment,
        spin: gtk::SpinButton,
        scale: gtk::Scale,
    },
    Choice {
        pi: usize,
        dd: gtk::DropDown,
        options: &'static [&'static str],
    },
    Color {
        btn: gtk::ColorDialogButton,
        hex: gtk::Label,
    },
    File {
        pick: gtk::Button,
        clear: gtk::Button,
        label: gtk::Label,
    },
}

/// Referência leve à aba (sem botões que possuam callbacks) para evitar
/// ciclos de referência entre widgets e closures.
#[derive(Clone)]
struct TabRef {
    filter_idx: usize,
    enabled_btn: gtk::ToggleButton,
    enabled_lbl: gtk::Label,
    params: Rc<Vec<ParamCtl>>,
}

struct FxInner {
    ctx: FxCtx,
    window: gtk::Window,
    notebook: gtk::Notebook,
    layer_name: gtk::Label,
    layer_meta: gtk::Label,
    tabs: Vec<TabRef>,
}

#[derive(Clone)]
pub struct FxWindowController {
    inner: Rc<FxInner>,
}

impl FxWindowController {
    /// Reconcilia a janela com a camada ativa e com o modelo (`SceneObject.fx`
    /// e lista `effects`), sem disparar loops de sinais.
    pub fn sync_active(&self, ui: &Ui) {
        let active = active_layer(ui).map(|o| o.id).unwrap_or(0);
        let prev = self.inner.ctx.layer.get();
        if prev != active {
            self.inner.ctx.layer.set(active);
            self.inner.ctx.ab_view.set(0);
        }
        let pt = ui.settings.borrow().language_pt;
        if active != 0 {
            self.inner.ctx.layer.set(active);
            if let Some(o) = ui.object(active) {
                self.inner.layer_name.set_text(&o.name);
                let meta = if pt {
                    format!(
                        "Camada ativa · {} filtro(s) ativo(s) de {} disponíveis",
                        o.effects.len(),
                        FX_COUNT
                    )
                } else {
                    format!(
                        "Active layer · {} active filter(s) of {} available",
                        o.effects.len(),
                        FX_COUNT
                    )
                };
                self.inner.layer_meta.set_text(&meta);
            }
        } else {
            self.inner.ctx.layer.set(0);
            self.inner.layer_name.set_text(if pt { "Nenhuma camada" } else { "No layer" });
            self.inner.layer_meta.set_text(if pt {
                "Crie ou selecione uma camada para configurar filtros."
            } else {
                "Create or select a layer to configure filters."
            });
        }
        for tab in &self.inner.tabs {
            load_tab(&self.inner.ctx, tab);
        }
    }

    pub fn select_tab(&self, idx: usize) {
        self.inner.notebook.set_current_page(Some(idx.min(FX_COUNT - 1) as u32));
    }
}

/// Abre/foca a janela única de FX e seleciona a aba de `effect_kind`.
/// Se `layer_id` for indicado, essa camada passa a ser a camada ativa.
pub fn open_for_effect(ui: &Ui, effect_kind: &str, layer_id: Option<u64>) {
    let idx = FX_DEFS.iter().position(|d| d.id == effect_kind).unwrap_or(0);
    if let Some(id) = layer_id {
        if ui.object(id).is_some() {
            ui.select_only(id);
        }
    }
    let existing = ui.fx_window.borrow().as_ref().cloned();
    if let Some(ctrl) = existing {
        ctrl.sync_active(ui);
        ctrl.select_tab(idx);
        ctrl.inner.window.present();
        return;
    }
    let ctrl = build_window(ui, idx);
    *ui.fx_window.borrow_mut() = Some(ctrl.clone());
    ctrl.sync_active(ui);
    ctrl.select_tab(idx);
    ctrl.inner.window.present();
}

// ---------------------------------------------------------------------------
// Helpers de modelo / UI
// ---------------------------------------------------------------------------

fn lang_pt(ctx: &FxCtx) -> bool {
    ctx.ui.settings.borrow().language_pt
}

fn set_status(ctx: &FxCtx, pt: &str, en: &str) {
    if lang_pt(ctx) { ctx.status.set_text(pt); } else { ctx.status.set_text(en); }
}

fn hex_of(c: [f32; 3]) -> String {
    let b = |v: f32| ((v.clamp(0.0, 1.0) * 255.0).round() as u32).min(255);
    format!("#{:02x}{:02x}{:02x}", b(c[0]), b(c[1]), b(c[2]))
}

fn fmt_num(v: f32, digits: u32) -> String {
    if digits == 0 {
        format!("{}", v.round() as i64)
    } else {
        format!("{:.*}", digits as usize, v)
    }
}

fn update_state<F: FnOnce(&mut LayerFxState)>(ctx: &FxCtx, layer: u64, f: F) -> bool {
    if layer == 0 { return false; }
    let ok = {
        let mut st = ctx.ui.state.borrow_mut();
        if let Some(o) = st.objects.iter_mut().find(|o| o.id == layer) {
            f(&mut o.fx);
            true
        } else {
            false
        }
    };
    if ok {
        ctx.ui.publish_layer_fx(layer);
    }
    ok
}

fn set_enabled_visual(btn: &gtk::ToggleButton, lbl: &gtk::Label, enabled: bool) {
    lbl.set_text(if enabled { "Ativado" } else { "Bypass" });
    if enabled {
        btn.remove_css_class("bypass-on");
        btn.add_css_class("fx-enabled");
    } else {
        btn.remove_css_class("fx-enabled");
        btn.add_css_class("bypass-on");
    }
}

fn double_click_reset<W: IsA<gtk::Widget>>(w: &W, adj: &gtk::Adjustment, default: f64) {
    let adj = adj.clone();
    let g = gtk::GestureClick::new();
    g.set_button(1);
    g.connect_pressed(move |_, n_press, _, _| {
        if n_press >= 2 {
            adj.set_value(default);
        }
    });
    w.add_controller(g);
}

fn set_param_sensitive(ctl: &ParamCtl, on: bool) {
    match ctl {
        ParamCtl::Num { spin, scale, .. } => {
            spin.set_sensitive(on);
            scale.set_sensitive(on);
        }
        ParamCtl::Choice { dd, .. } => dd.set_sensitive(on),
        ParamCtl::Color { btn, .. } => btn.set_sensitive(on),
        ParamCtl::File { pick, clear, .. } => {
            pick.set_sensitive(on);
            if !on { clear.set_sensitive(false); }
        }
    }
}

/// Carrega os widgets da aba a partir do modelo da camada atual.
fn load_tab(ctx: &FxCtx, tref: &TabRef) {
    let layer = ctx.layer.get();
    let obj = if layer != 0 { ctx.ui.object(layer) } else { None };
    let pt = lang_pt(ctx);
    ctx.updating.set(true);
    let Some(obj) = obj else {
        if tref.enabled_btn.is_active() {
            tref.enabled_btn.set_active(false);
        }
        tref.enabled_btn.set_sensitive(false);
        set_enabled_visual(&tref.enabled_btn, &tref.enabled_lbl, false);
        for ctl in tref.params.iter() {
            set_param_sensitive(ctl, false);
        }
        ctx.updating.set(false);
        return;
    };

    let fi = tref.filter_idx;
    let def = &FX_DEFS[fi];
    let enabled = obj.effects.iter().any(|f| f == def.id);
    tref.enabled_btn.set_sensitive(true);
    if tref.enabled_btn.is_active() != enabled {
        tref.enabled_btn.set_active(enabled);
    }
    set_enabled_visual(&tref.enabled_btn, &tref.enabled_lbl, enabled);

    for ctl in tref.params.iter() {
        set_param_sensitive(ctl, true);
        match ctl {
            ParamCtl::Num { pi, adj, spin, .. } => {
                let v = obj.fx.values[fi][*pi] as f64;
                if (adj.value() - v).abs() > 1e-9 {
                    adj.set_value(v);
                }
                spin.update();
            }
            ParamCtl::Choice { pi, dd, options } => {
                let sel = (obj.fx.values[fi][*pi].round() as usize)
                    .min(options.len().saturating_sub(1));
                if dd.selected() != sel as u32 {
                    dd.set_selected(sel as u32);
                }
            }
            ParamCtl::Color { btn, hex } => {
                let c = obj.fx.color[fi];
                let cur = btn.rgba();
                if (cur.red() as f32 - c[0]).abs() > 1e-4
                    || (cur.green() as f32 - c[1]).abs() > 1e-4
                    || (cur.blue() as f32 - c[2]).abs() > 1e-4
                {
                    btn.set_rgba(&gdk::RGBA::new(c[0], c[1], c[2], 1.0));
                }
                hex.set_text(&hex_of(c));
            }
            ParamCtl::File { label, clear, .. } => {
                let path = if fi == 0 { obj.fx.lut_path.clone() } else { String::new() };
                let shown = if path.is_empty() {
                    if pt { "(nenhum ficheiro .cube selecionado)".to_string() }
                    else { "(no .cube file selected)".to_string() }
                } else {
                    path.clone()
                };
                if label.text().as_str() != shown {
                    label.set_text(&shown);
                }
                label.set_tooltip_text(if path.is_empty() { None } else { Some(path.as_str()) });
                clear.set_sensitive(fi == 0 && !obj.fx.lut_path.is_empty());
            }
        }
    }
    ctx.updating.set(false);
}

fn reset_filter(ctx: &FxCtx, tref: &TabRef) {
    let fi = tref.filter_idx;
    let layer = ctx.layer.get();
    if !update_state(ctx, layer, |st| st.reset_filter(fi)) {
        return;
    }
    load_tab(ctx, tref);
    set_status(
        ctx,
        &format!("Parâmetros de {} restaurados ao padrão.", FX_DEFS[fi].id),
        &format!("{} parameters restored to defaults.", FX_DEFS[fi].id),
    );
}

fn ab_key(ctx: &FxCtx, tref: &TabRef) -> (u64, usize) {
    (ctx.layer.get(), tref.filter_idx)
}

fn ab_save(ctx: &FxCtx, tref: &TabRef, slot: usize) {
    let layer = ctx.layer.get();
    let Some(obj) = ctx.ui.object(layer) else {
        set_status(ctx, "Selecione uma camada primeiro.", "Select a layer first.");
        return;
    };
    let fi = tref.filter_idx;
    let snap = AbFx {
        values: obj.fx.values[fi],
        color: obj.fx.color[fi],
        lut_path: if fi == 0 { obj.fx.lut_path.clone() } else { String::new() },
        enabled: obj.effects.iter().any(|f| f == FX_DEFS[fi].id),
    };
    let key = ab_key(ctx, tref);
    ctx.ab_slots.borrow_mut().entry(key).or_insert([None, None])[slot] = Some(snap);
    let letter = if slot == 0 { "A" } else { "B" };
    set_status(
        ctx,
        &format!("Snapshot {} salvo para {} em {}.", letter, FX_DEFS[fi].id, obj.name),
        &format!("Snapshot {} saved for {} on {}.", letter, FX_DEFS[fi].id, obj.name),
    );
}

fn ab_apply(ctx: &FxCtx, tref: &TabRef, slot: usize) -> bool {
    let fi = tref.filter_idx;
    let layer = ctx.layer.get();
    let Some(obj) = ctx.ui.object(layer) else { return false; };
    let letter = if slot == 0 { "A" } else { "B" };
    let snap = ctx.ab_slots.borrow().get(&ab_key(ctx, tref)).and_then(|s| s[slot].clone());
    let Some(snap) = snap else {
        set_status(
            ctx,
            &format!("Snapshot {} está vazio — clique em Salvar {} primeiro.", letter, letter),
            &format!("Snapshot {} is empty — click Save {} first.", letter, letter),
        );
        return false;
    };
    update_state(ctx, layer, |st| {
        st.values[fi] = snap.values;
        st.color[fi] = snap.color;
        if fi == 0 {
            st.lut_path = snap.lut_path.clone();
        }
    });
    ctx.ui.set_layer_filter(layer, FX_DEFS[fi].id, snap.enabled);
    ctx.ab_view.set((slot + 1) as u8);
    load_tab(ctx, tref);
    set_status(
        ctx,
        &format!("Snapshot {} aplicado a {} em {}.", letter, FX_DEFS[fi].id, obj.name),
        &format!("Snapshot {} applied to {} on {}.", letter, FX_DEFS[fi].id, obj.name),
    );
    true
}

fn ab_toggle(ctx: &FxCtx, tref: &TabRef) {
    // Alterna A ↔ B: se a vista atual é A (1), aplica B (2); caso contrário A.
    let next = if ctx.ab_view.get() == 1 { 1 } else { 0 };
    if ab_apply(ctx, tref, next) {
        let fi = tref.filter_idx;
        let view = if next == 0 { "A" } else { "B" };
        set_status(
            ctx,
            &format!("Comparação A/B — {} em exibição ({}).", view, FX_DEFS[fi].id),
            &format!("A/B comparison — {} is showing ({}).", view, FX_DEFS[fi].id),
        );
    }
}

// ---------------------------------------------------------------------------
// Construção da janela e das abas
// ---------------------------------------------------------------------------

fn build_window(ui: &Ui, initial_tab: usize) -> FxWindowController {
    let pt = ui.settings.borrow().language_pt;
    let win = gtk::Window::builder()
        .title(if pt { "Efeitos de Vídeo — Livecore Studio" } else { "Video Effects — Livecore Studio" })
        .modal(false)
        .default_width(940)
        .default_height(700)
        .build();
    if let Some(parent) = ui.area.root().and_downcast::<gtk::Window>() {
        win.set_transient_for(Some(&parent));
    }
    win.set_destroy_with_parent(true);

    let root = boxed(V, 10, "panel fx-window-root");
    root.add_css_class("lc-root");
    root.set_margin_top(12);
    root.set_margin_bottom(12);
    root.set_margin_start(12);
    root.set_margin_end(12);

    // Cabeçalho: título + camada ativa (sincronizada com o painel Camadas).
    let header = boxed(H, 10, "fx-win-header");
    let head_icon = gtk::Image::from_icon_name("image-adjust-color-symbolic");
    head_icon.set_pixel_size(24);
    head_icon.add_css_class("fx-win-icon");
    header.append(&head_icon);
    let head_txt = boxed(V, 0, "");
    head_txt.set_hexpand(true);
    let head_title = label(
        if pt { "Efeitos de Vídeo — Controlo de Parâmetros" } else { "Video Effects — Parameter Control" },
        "fx-win-title",
    );
    let head_sub = label(
        if pt {
            "Uma aba por filtro · parâmetros por camada · duplo clique no controle repõe o padrão"
        } else {
            "One tab per filter · per-layer parameters · double-click a control to reset its default"
        },
        "dim fx-win-sub",
    );
    head_sub.set_wrap(true);
    head_txt.append(&head_title);
    head_txt.append(&head_sub);
    header.append(&head_txt);

    let badge = boxed(V, 0, "fx-layer-badge");
    badge.set_valign(gtk::Align::Center);
    let badge_cap = label(
        if pt { "CAMADA ATIVA" } else { "ACTIVE LAYER" },
        "dim fx-layer-badge-cap",
    );
    let layer_name = label("", "fx-layer-badge-name");
    let layer_meta = label("", "dim fx-layer-badge-meta");
    badge.append(&badge_cap);
    badge.append(&layer_name);
    badge.append(&layer_meta);
    header.append(&badge);
    root.append(&header);

    let status = label("", "fx-status");
    status.set_wrap(true);
    status.set_xalign(0.0);

    let ctx = FxCtx {
        ui: ui.clone(),
        updating: Rc::new(Cell::new(false)),
        layer: Rc::new(Cell::new(active_layer(ui).map(|o| o.id).unwrap_or(0))),
        status: status.clone(),
        ab_slots: Rc::new(RefCell::new(HashMap::new())),
        ab_view: Rc::new(Cell::new(0)),
    };

    let notebook = gtk::Notebook::new();
    notebook.set_hexpand(true);
    notebook.set_vexpand(true);
    notebook.set_scrollable(true);
    notebook.add_css_class("fx-notebook");

    let mut tabs = Vec::with_capacity(FX_COUNT);
    for (fi, def) in FX_DEFS.iter().enumerate() {
        let (page, tab) = build_tab(&ctx, fi, def, &win);
        let scroll = gtk::ScrolledWindow::builder()
            .child(&page)
            .hscrollbar_policy(gtk::PolicyType::Never)
            .vscrollbar_policy(gtk::PolicyType::Automatic)
            .hexpand(true)
            .vexpand(true)
            .build();
        let tab_lbl = boxed(H, 5, "fx-tab-label");
        let ti = gtk::Image::from_icon_name(def.icon);
        ti.set_pixel_size(14);
        let tl = label(def.id, "fx-tab-label-text");
        tab_lbl.append(&ti);
        tab_lbl.append(&tl);
        notebook.append_page(&scroll, Some(&tab_lbl));
        tabs.push(tab);
    }
    root.append(&notebook);

    let footer = boxed(H, 8, "fx-win-footer");
    status.set_hexpand(true);
    footer.append(&status);
    let close_btn = button(if pt { "Fechar" } else { "Close" }, "accent fx-close-btn");
    close_btn.set_tooltip_text(Some(if pt { "Fechar janela de FX (a lista e os parâmetros ficam guardados na camada)" } else { "Close the FX window (list and parameters remain stored on the layer)" }));
    {
        let w = win.clone();
        close_btn.connect_clicked(move |_| w.close());
    }
    footer.append(&close_btn);
    root.append(&footer);

    win.set_child(Some(&root));

    // Sinal close-request: limpa a referência no controlador da aplicação.
    {
        let ui_c = ui.clone();
        let w_check = win.clone();
        win.connect_close_request(move |_| {
            let same = ui_c
                .fx_window
                .borrow()
                .as_ref()
                .map_or(false, |c| c.inner.window == w_check);
            if same {
                *ui_c.fx_window.borrow_mut() = None;
            }
            glib::Propagation::Proceed
        });
    }

    let inner = FxInner {
        ctx,
        window: win,
        notebook,
        layer_name,
        layer_meta,
        tabs,
    };
    let ctrl = FxWindowController { inner: Rc::new(inner) };
    ctrl.select_tab(initial_tab);
    ctrl
}

fn build_tab(
    ctx: &FxCtx, fi: usize, def: &'static FxDef, win: &gtk::Window,
) -> (gtk::Box, TabRef) {
    let pt = lang_pt(ctx);
    let page = boxed(V, 10, "fx-tab-page");
    page.set_margin_top(10);
    page.set_margin_bottom(10);
    page.set_margin_start(10);
    page.set_margin_end(10);
    page.set_hexpand(true);

    let desc = label(if pt { def.desc_pt } else { def.desc_en }, "fx-tab-desc");
    desc.set_wrap(true);
    desc.set_xalign(0.0);
    page.append(&desc);

    // Cabeçalho da aba: título, toggle Ativado/Bypass e Reset.
    let head = boxed(H, 8, "fx-tab-head");
    let h_icon = gtk::Image::from_icon_name(def.icon);
    h_icon.set_pixel_size(18);
    h_icon.add_css_class("fx-tab-icon");
    let h_title = label(def.id, "fx-tab-title");
    h_title.set_hexpand(true);
    head.append(&h_icon);
    head.append(&h_title);

    let enabled_btn = gtk::ToggleButton::new();
    enabled_btn.add_css_class("fx-power-toggle");
    let eb_content = boxed(H, 5, "fx-power-content");
    let eb_icon = gtk::Image::from_icon_name("emblem-ok-symbolic");
    eb_icon.set_pixel_size(13);
    let enabled_lbl = label("Ativado", "fx-power-label");
    eb_content.append(&eb_icon);
    eb_content.append(&enabled_lbl);
    enabled_btn.set_child(Some(&eb_content));
    enabled_btn.set_tooltip_text(Some(if pt {
        "Ativado/Bypass: espelha o ✓ da lista e do menu de Filtros desta camada"
    } else {
        "Enabled/Bypass: mirrors the ✓ in the layer's Filters list and menu"
    }));
    {
        let ctx2 = ctx.clone();
        let lbl2 = enabled_lbl.clone();
        let fid = def.id;
        enabled_btn.connect_toggled(move |btn| {
            if ctx2.updating.get() {
                return;
            }
            let layer = ctx2.layer.get();
            let active = btn.is_active();
            if layer == 0 {
                ctx2.updating.set(true);
                btn.set_active(!active);
                ctx2.updating.set(false);
                return;
            }
            ctx2.ui.set_layer_filter(layer, fid, active);
            set_enabled_visual(btn, &lbl2, active);
        });
    }
    head.append(&enabled_btn);

    let reset_btn = gtk::Button::new();
    reset_btn.add_css_class("fx-action-btn");
    let reset_row = boxed(H, 5, "fx-btn-row");
    let ri = gtk::Image::from_icon_name("view-refresh-symbolic");
    ri.set_pixel_size(13);
    reset_row.append(&ri);
    reset_row.append(&label(if pt { "Reset" } else { "Reset" }, "fx-btn-label"));
    reset_btn.set_child(Some(&reset_row));
    reset_btn.set_tooltip_text(Some(if pt {
        "Restaurar os parâmetros padrão deste filtro na camada atual"
    } else {
        "Restore this filter's default parameters on the current layer"
    }));
    head.append(&reset_btn);
    page.append(&head);

    // Comparação A/B.
    let ab_row = boxed(H, 6, "fx-ab-row");
    ab_row.append(&label(
        if pt { "Comparação A/B:" } else { "A/B comparison:" },
        "dim fx-ab-caption",
    ));
    let ab_spacer = boxed(H, 0, "");
    ab_spacer.set_hexpand(true);
    ab_row.append(&ab_spacer);
    let save_a = ab_button(pt, "Salvar A", "Save A", "fx-action-btn");
    let apply_a = ab_button(pt, "Aplicar A", "Apply A", "fx-action-btn");
    let save_b = ab_button(pt, "Salvar B", "Save B", "fx-action-btn");
    let apply_b = ab_button(pt, "Aplicar B", "Apply B", "fx-action-btn");
    let ab_toggle_btn = ab_button(pt, "A/B", "A/B", "fx-action-btn accent");
    ab_toggle_btn.set_tooltip_text(Some(if pt {
        "Alternar entre os snapshots A e B para comparar o efeito"
    } else {
        "Switch between snapshots A and B to compare the effect"
    }));
    ab_row.append(&save_a);
    ab_row.append(&apply_a);
    ab_row.append(&save_b);
    ab_row.append(&apply_b);
    ab_row.append(&ab_toggle_btn);
    page.append(&ab_row);

    // Painel de parâmetros.
    let panel = boxed(V, 4, "fx-param-panel");
    panel.set_hexpand(true);
    let mut params: Vec<ParamCtl> = Vec::with_capacity(def.params.len());

    for (pi, p) in def.params.iter().enumerate() {
        let label_text = if p.unit.is_empty() {
            if pt { p.label_pt.to_string() } else { p.label_en.to_string() }
        } else {
            format!("{} ({})", if pt { p.label_pt } else { p.label_en }, p.unit)
        };
        match p.kind {
            FxParamKind::Number | FxParamKind::Percent => {
                let adj = gtk::Adjustment::new(
                    p.default as f64, p.min as f64, p.max as f64,
                    p.step as f64, (p.step as f64 * 10.0).max(p.step as f64), 0.0,
                );
                let scale = gtk::Scale::new(H, Some(&adj));
                scale.set_draw_value(false);
                scale.set_hexpand(true);
                scale.set_digits(p.digits as i32);
                scale.add_css_class("fx-scale");
                let spin = gtk::SpinButton::new(Some(&adj), p.step as f64, p.digits);
                spin.set_numeric(true);
                spin.set_width_chars(8);
                spin.set_max_width_chars(10);
                spin.set_halign(gtk::Align::End);
                spin.set_update_policy(gtk::SpinButtonUpdatePolicy::IfValid);
                spin.add_css_class("fx-spin");
                let tip = if pt {
                    format!(
                        "{} [{}] • Padrão: {} {} • Enter/blur validam • duplo clique repõe o padrão",
                        if p.label_pt.is_empty() { p.label_en } else { p.label_pt },
                        p.key,
                        fmt_num(p.default, p.digits),
                        p.unit
                    )
                } else {
                    format!(
                        "{} [{}] • Default: {} {} • Enter/blur validate • double-click resets default",
                        p.label_en, p.key, fmt_num(p.default, p.digits), p.unit
                    )
                };
                scale.set_tooltip_text(Some(&tip));
                spin.set_tooltip_text(Some(&tip));

                // Valor: adjustment partilhado entre GtkScale e GtkSpinButton.
                {
                    let ctx2 = ctx.clone();
                    let pi2 = pi;
                    let adj_snap = adj.clone();
                    adj.connect_value_changed(move |a| {
                        if ctx2.updating.get() {
                            return;
                        }
                        let layer = ctx2.layer.get();
                        let v = clamp_param(fi, pi2, a.value() as f32);
                        if (v as f64 - a.value()).abs() > 1e-4 {
                            adj_snap.set_value(v as f64);
                        }
                        update_state(&ctx2, layer, |st| st.values[fi][pi2] = v);
                    });
                }
                // Enter: normaliza e valida (o GtkSpinButton confirma o texto
                // e o ajuste partilhado fica limitado a [min, max]).
                {
                    let adj_e = adj.clone();
                    let min = p.min as f64;
                    let max = p.max as f64;
                    let defv = p.default as f64;
                    let keys = gtk::EventControllerKey::new();
                    keys.connect_key_pressed(move |_, keyval, _, _| {
                        let enter = keyval == gdk::Key::Return
                            || keyval == gdk::Key::KP_Enter
                            || keyval == gdk::Key::ISO_Enter;
                        if enter {
                            let v = adj_e.value();
                            let c = if v.is_finite() { v.clamp(min, max) } else { defv };
                            if (c - v).abs() > f64::EPSILON {
                                adj_e.set_value(c);
                            }
                        }
                        glib::Propagation::Proceed
                    });
                    spin.add_controller(keys);
                }
                // Blur: valida o texto introduzido.
                {
                    let adj_f = adj.clone();
                    let min = p.min as f64;
                    let max = p.max as f64;
                    let defv = p.default as f64;
                    let focus = gtk::EventControllerFocus::new();
                    focus.connect_leave(move |_| {
                        let v = adj_f.value();
                        let c = if v.is_finite() { v.clamp(min, max) } else { defv };
                        if (c - v).abs() > f64::EPSILON {
                            adj_f.set_value(c);
                        }
                    });
                    spin.add_controller(focus);
                }
                // Duplo clique na bolinha/seta (scale ou spin) repõe o padrão.
                double_click_reset(&scale, &adj, p.default as f64);
                double_click_reset(&spin, &adj, p.default as f64);

                let row = boxed(V, 3, "fx-param");
                let top = boxed(H, 8, "fx-param-top");
                let pl = label(&label_text, "fx-param-label");
                pl.set_hexpand(true);
                pl.set_xalign(0.0);
                let def_lbl = label(
                    &format!(
                        "{} {}",
                        if pt { "padrão" } else { "default" },
                        fmt_num(p.default, p.digits)
                    ),
                    "fx-param-default",
                );
                top.append(&pl);
                top.append(&def_lbl);
                top.append(&spin);
                row.append(&top);
                row.append(&scale);
                panel.append(&row);
                params.push(ParamCtl::Num { pi, adj, spin, scale });
            }
            FxParamKind::Choice(opts) => {
                let dd = gtk::DropDown::from_strings(opts);
                dd.set_selected(0);
                dd.set_hexpand(true);
                dd.add_css_class("fx-choice");
                let tip = if pt {
                    format!("{} [{}] • padrão: {}", if p.label_pt.is_empty() { p.label_en } else { p.label_pt }, p.key, opts.first().copied().unwrap_or(""))
                } else {
                    format!("{} [{}] • default: {}", p.label_en, p.key, opts.first().copied().unwrap_or(""))
                };
                dd.set_tooltip_text(Some(&tip));
                {
                    let ctx2 = ctx.clone();
                    let pi2 = pi;
                    dd.connect_selected_notify(move |d| {
                        if ctx2.updating.get() {
                            return;
                        }
                        let layer = ctx2.layer.get();
                        let v = d.selected() as f32;
                        update_state(&ctx2, layer, |st| st.values[fi][pi2] = v);
                    });
                }
                let row = boxed(V, 3, "fx-param");
                row.append(&label(&label_text, "fx-param-label"));
                row.append(&dd);
                panel.append(&row);
                params.push(ParamCtl::Choice { pi, dd, options: opts });
            }
            FxParamKind::Color => {
                let dialog = gtk::ColorDialog::new();
                dialog.set_with_alpha(false);
                dialog.set_modal(true);
                dialog.set_title(if pt { "Escolher cor" } else { "Choose color" });
                let btn = gtk::ColorDialogButton::new(Some(dialog));
                btn.set_rgba(&gdk::RGBA::new(
                    p.color_default[0], p.color_default[1], p.color_default[2], 1.0,
                ));
                btn.set_tooltip_text(Some(if pt {
                    "Clique para escolher a cor num seletor com roda de cores e campos numéricos"
                } else {
                    "Click to pick the color with a color wheel and numeric fields"
                }));
                let hex = label(&hex_of(p.color_default), "fx-color-hex");
                {
                    let ctx2 = ctx.clone();
                    let hex2 = hex.clone();
                    btn.connect_rgba_notify(move |b| {
                        if ctx2.updating.get() {
                            return;
                        }
                        let c = b.rgba();
                        let rgb = [c.red() as f32, c.green() as f32, c.blue() as f32];
                        let layer = ctx2.layer.get();
                        update_state(&ctx2, layer, |st| st.color[fi] = rgb);
                        hex2.set_text(&hex_of(rgb));
                    });
                }
                let row = boxed(V, 3, "fx-param");
                let top = boxed(H, 8, "fx-param-top");
                let pl = label(&label_text, "fx-param-label");
                pl.set_hexpand(true);
                top.append(&pl);
                top.append(&hex);
                top.append(&btn);
                row.append(&top);
                panel.append(&row);
                params.push(ParamCtl::Color { btn, hex });
            }
            FxParamKind::File => {
                let row = boxed(V, 4, "fx-param");
                row.append(&label(&label_text, "fx-param-label"));
                let file_row = boxed(H, 6, "fx-file-row");
                let path_lbl = label("", "fx-file-label");
                path_lbl.set_hexpand(true);
                path_lbl.set_ellipsize(gtk::pango::EllipsizeMode::Middle);
                let pick = gtk::Button::new();
                pick.add_css_class("fx-action-btn");
                let pick_row = boxed(H, 5, "fx-btn-row");
                let pi_icon = gtk::Image::from_icon_name("document-open-symbolic");
                pi_icon.set_pixel_size(13);
                pick_row.append(&pi_icon);
                pick_row.append(&label(
                    if pt { "Escolher .cube..." } else { "Choose .cube..." },
                    "fx-btn-label",
                ));
                pick.set_child(Some(&pick_row));
                pick.set_tooltip_text(Some(if pt {
                    "Selecionar um ficheiro de tabela de cor 3D (.cube)"
                } else {
                    "Select a 3D color lookup table file (.cube)"
                }));
                let clear = gtk::Button::from_icon_name("edit-clear-symbolic");
                clear.add_css_class("fx-action-btn");
                clear.set_tooltip_text(Some(if pt { "Remover o ficheiro LUT" } else { "Clear the LUT file" }));
                file_row.append(&path_lbl);
                file_row.append(&pick);
                file_row.append(&clear);
                row.append(&file_row);
                panel.append(&row);

                {
                    let ctx2 = ctx.clone();
                    let w2 = win.clone();
                    let path2 = path_lbl.clone();
                    let clear2 = clear.clone();
                    pick.connect_clicked(move |_| {
                        let layer = ctx2.layer.get();
                        if layer == 0 { return; }
                        let dialog = gtk::FileDialog::builder()
                            .title(if lang_pt(&ctx2) { "Selecionar LUT (.cube)" } else { "Select LUT (.cube)" })
                            .modal(true)
                            .build();
                        let filter = gtk::FileFilter::new();
                        filter.set_name(Some("LUT 3D (*.cube)"));
                        filter.add_pattern("*.cube");
                        dialog.set_default_filter(Some(&filter));
                        let ctx3 = ctx2.clone();
                        let path3 = path2.clone();
                        let clear3 = clear2.clone();
                        dialog.open(Some(&w2), None::<&gio::Cancellable>, move |res| {
                            let Ok(file) = res else { return; };
                            let Some(path) = file.path() else { return; };
                            let text = path.to_string_lossy().to_string();
                            if !update_state(&ctx3, layer, |st| st.lut_path = text.clone()) {
                                return;
                            }
                            path3.set_text(&text);
                            path3.set_tooltip_text(Some(&text));
                            clear3.set_sensitive(true);
                            set_status(
                                &ctx3,
                                &format!("LUT carregada: {}", text),
                                &format!("LUT loaded: {}", text),
                            );
                        });
                    });
                }
                {
                    let ctx2 = ctx.clone();
                    let path2 = path_lbl.clone();
                    clear.connect_clicked(move |btn| {
                        let layer = ctx2.layer.get();
                        if update_state(&ctx2, layer, |st| st.lut_path.clear()) {
                            let ph = if lang_pt(&ctx2) {
                                "(nenhum ficheiro .cube selecionado)"
                            } else {
                                "(no .cube file selected)"
                            };
                            path2.set_text(ph);
                            path2.set_tooltip_text(None);
                            btn.set_sensitive(false);
                            set_status(&ctx2, "Ficheiro LUT removido.", "LUT file cleared.");
                        }
                    });
                }
                params.push(ParamCtl::File { pick, clear, label: path_lbl });
            }
        }
    }
    page.append(&panel);

    let tref = TabRef {
        filter_idx: fi,
        enabled_btn,
        enabled_lbl,
        params: Rc::new(params),
    };

    // Reset (captura apenas TabRef + ctx, sem ciclo com o próprio botão).
    {
        let ctx2 = ctx.clone();
        let tref2 = tref.clone();
        reset_btn.connect_clicked(move |_| reset_filter(&ctx2, &tref2));
    }
    // A/B.
    {
        let ctx2 = ctx.clone();
        let tref2 = tref.clone();
        save_a.connect_clicked(move |_| ab_save(&ctx2, &tref2, 0));
    }
    {
        let ctx2 = ctx.clone();
        let tref2 = tref.clone();
        apply_a.connect_clicked(move |_| { ab_apply(&ctx2, &tref2, 0); });
    }
    {
        let ctx2 = ctx.clone();
        let tref2 = tref.clone();
        save_b.connect_clicked(move |_| ab_save(&ctx2, &tref2, 1));
    }
    {
        let ctx2 = ctx.clone();
        let tref2 = tref.clone();
        apply_b.connect_clicked(move |_| { ab_apply(&ctx2, &tref2, 1); });
    }
    {
        let ctx2 = ctx.clone();
        let tref2 = tref.clone();
        ab_toggle_btn.connect_clicked(move |_| ab_toggle(&ctx2, &tref2));
    }

    (page, tref)
}

fn ab_button(pt: bool, pt_label: &str, en_label: &str, class: &str) -> gtk::Button {
    let b = gtk::Button::with_label(if pt { pt_label } else { en_label });
    b.add_css_class(class);
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fx_defaults_match_definition_and_clamp() {
        let st = LayerFxState::default();
        for (fi, def) in FX_DEFS.iter().enumerate() {
            for (pi, p) in def.params.iter().enumerate() {
                match p.kind {
                    FxParamKind::Color => assert_eq!(st.color[fi], p.color_default),
                    _ => assert_eq!(st.values[fi][pi], p.default),
                }
            }
        }
        assert_eq!(clamp_param(0, 1, 150.0), 100.0);
        assert_eq!(clamp_param(0, 1, -5.0), 0.0);
        assert_eq!(clamp_param(2, 3, 2.6), 2.0);
        assert_eq!(clamp_param(1, 1, f32::NAN), FX_DEFS[1].params[1].default);
        // Passos de 0,1 px em Nitidez: 1,23 arredonda a 1,2.
        assert_eq!(clamp_param(5, 1, 1.23), 1.2);
        assert_eq!(clamp_param(5, 1, 1.27), 1.3);
    }

    #[test]
    fn fx_shared_snapshot_roundtrip_is_lock_free_copy() {
        let mut st = LayerFxState::default();
        st.values[4][1] = 42.5;
        st.color[1] = [0.25, 0.5, 0.75];
        let enabled = [true, false, true, false, true, false, false];
        let shared = LayerFxShared::new();
        shared.store(&st, &enabled);
        let snap = shared.snapshot();
        assert_eq!(snap.enabled, enabled);
        assert_eq!(snap.values[4][1], 42.5);
        assert_eq!(snap.color_rgb[1], [0.25, 0.5, 0.75]);
    }

    #[test]
    fn fx_reset_filter_restores_only_that_filter() {
        let mut st = LayerFxState::default();
        st.values[4][1] = 75.0;
        st.values[5][0] = 180.0;
        st.lut_path = "/tmp/test.cube".into();
        st.reset_filter(4);
        assert_eq!(st.values[4][1], FX_DEFS[4].params[1].default);
        assert_eq!(st.values[5][0], 180.0);
        assert_eq!(st.lut_path, "/tmp/test.cube");
        st.reset_filter(0);
        assert!(st.lut_path.is_empty());
    }
}
