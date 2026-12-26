# Tutorial de Implementação — Livecore Studio (GTK4 + Rust)

> **Para uma IA que for continuar este projeto (ou reproduzi-lo noutro projeto):**
> leia este documento inteiro antes de alterar código. Ele descreve cada etapa já
> implementada, as decisões de arquitetura, as fórmulas, os padrões GTK4 usados e
> as armadilhas já resolvidas.
>
> **Regra de manutenção:** a cada novo passo dado no projeto, acrescente uma
> entrada na secção **“Registo de Passos”** no fim deste ficheiro (data, objetivo,
> ficheiros alterados, decisões, como testar) e atualize as secções afetadas.
> Assim este guia permanece a fonte de verdade para o próximo projeto.

---

## 1. Regras de ouro (não violar)

1. **Nunca alterar `index.html`** — é apenas referência visual. Toda a aplicação
   real vive em `src/` (Rust + GTK4) e `src/style.css`.
2. **Compilar offline**: `cargo build --release --offline` e
   `cargo test --release --offline` (apenas dependências já em cache:
   `gtk4` 0.9 com feature `v4_10` e `serde_json` 1).
3. **Zero warnings** no build final.
4. **Engine de áudio RT-safe**: no callback de processamento não usar `Mutex`,
   `RefCell`, alocações, I/O nem locks. Comunicação por átomos e ring SPSC.
   Suavizar parâmetros (~15 ms) para evitar cliques.
5. **UI não bloqueia** o áudio: a UI publica parâmetros em atómicos e lê
   medições por snapshot; nunca bloqueia a thread de DSP.
6. **Persistência segura** em `~/.config/livecore-studio/settings.json`
   (ou `$XDG_CONFIG_HOME/livecore-studio/settings.json`), diretório `0700`,
   ficheiro `0600`, preservando `liveSettings` (inclui `audio`), `recordSettings`
   e **quaisquer chaves desconhecidas** (round-trip via `serde_json::Value`).
7. **Tema**: nunca hardcodar cores de UI nos widgets; usar as variáveis CSS
   `@bg`, `@panel`, `@alt`, `@elev`, `@hover`, `@line`, `@stage`, `@fg`, `@dim`,
   `@accent` definidas em `DARK`/`LIGHT` (`src/main.rs`) e substituídas pela cor
   de destaque escolhida pelo usuário em `theme()`.
8. **`.lc-root`**: aplicar apenas ao conteúdo/painéis da aplicação, nunca à
   decoração da `gtk::Window` (senão os botões nativos da titlebar são afetados).
9. **i18n**: textos de UI em PT/EN via helpers `tr_text`/`tr_label` e
   `settings.language_pt`; novos controlos devem registar tradução ou construir
   com base no idioma atual.
10. **Sem ciclos de `Rc` em closures GTK**: uma closure não deve capturar o
    próprio widget que a possui; usar o parâmetro do sinal ou structs leves
    (`TabRef`, `FxCtx`).
11. **Evitar loops de sinais**: ao carregar estado em widgets, usar flag
    `updating`/`syncing` (`Rc<Cell<bool>>`) e só alterar se o valor mudou.
12. **Validação mínima antes de entregar**: build release + testes + smoke
    headless sem bytes no stderr. Avisar sempre o usuário para fechar/reabrir a
    aplicação (o binário em execução não é substituído a quente).

---

## 2. Mapa do projeto

```
Cargo.toml                 gtk4 0.9 (v4_10), serde_json 1; release com LTO/strip
src/main.rs                app GTK4, estado, canvas, camadas, menus, mixer, zoom, testes
src/audio.rs               engine DSP modular em tempo real (só std)
src/audio_ui.rs            janela “Configuração de Áudio” (Dispositivos/MIDI/Drivers/FX)
src/fx_ui.rs               janela única de FX de vídeo (Filtros das camadas)
src/capture.rs             captura ao vivo (hub do auxiliar, decoder JPEG, diálogo Captura)
src/engine.rs              motor de gravação/live (composição da cena, FFmpeg, encoders, reconexão)
src/sysopt.rs              otimização de RAM: pausa/restauro temporário do Rygel (systemd --user)
sidecar/capture-helper.py  auxiliar Python (Portal ScreenCast + PipeWire + GStreamer), embutido
src/style.css              tema escuro/claro e componentes (.lc-root ...)
index.html                 referência visual (NÃO ALTERAR)
```

Módulos filhos (`audio_ui`, `fx_ui`, `capture`) usam `use super::*;` e podem aceder a
campos/métodos privados de `Ui`, `SceneObject` e helpers do módulo raiz.

---

## 3. Validação padrão

```bash
cargo build --release --offline 2>&1 | tail -20      # 0 warnings
cargo test --release --offline 2>&1 | tail -8        # todos os testes ok (74 até agora)
d=$(mktemp -d /tmp/lc-smoke.XXXXXX)
timeout 4s env -u DBUS_SESSION_BUS_ADDRESS XDG_CONFIG_HOME="$d" \
  GSK_RENDERER=cairo GSETTINGS_BACKEND=memory \
  ./target/release/livecore-studio > /tmp/lc.out 2> /tmp/lc.err
echo "exit=$? stderr=$(wc -c < /tmp/lc.err)"         # exit 124 esperado; stderr 0 bytes
rm -rf "$d"
```

- O app tem `application_id("br.livecore.Studio")`: se já existir uma instância
  aberta, uma segunda execução termina com “Failed to acquire bus name”. Para o
  smoke isolado, remover `DBUS_SESSION_BUS_ADDRESS` (ou usar sessão DBus própria).
- Testes que alteram `XDG_CONFIG_HOME` devem usar um `Mutex` estático
  (`ENV_LOCK`) para serializar.

---

## 4. Base da aplicação (`src/main.rs`)

### 4.1 Estado e UI

- `AppState { objects: Vec<SceneObject>, selected: HashSet<u64>, hovered, dark,
  accent: (f64,f64,f64), next_id, undo, redo, ... }` dentro de
  `Rc<RefCell<AppState>>`.
- `SceneObject { id, kind, name, source, x,y,w,h, visible, mask, frame,
  effects: Vec<String>, fx: fx_ui::LayerFxState, ... }` — coordenadas
  normalizadas 0..1 relativas ao palco.
- `Ui` é `Clone` (campos `Rc`/widgets GTK clonáveis): `state`, `area`
  (`gtk::DrawingArea`), `overlay` (`gtk::Overlay`), `layers` (painel de camadas),
  `cards`, `titles`, `view`, `zoom_label`, `css`, `settings`, `audio_engine`,
  `panels`, `i18n`, `syncing`, `display_pairs`, `filters_open`, `filter_views`,
  `fx_window`, `layer_fx_shared`, `stage_scroll_h/v`, `stage_scroll_bars`,
  `scroll_syncing`, `pointer`, `mods`.
- Helpers de layout: `boxed(orientação, gap, classe)`, `label(texto, classe)`,
  `button(texto, classe)`, `spacer()`.
- `refresh()` reconstrói cartões de camadas (`rebuild_layers`/`sync_layer_filters`),
  atualiza menus e chama `sync_fx_window()` no fim (fora de borrows de estado).
- Undo/redo: `push_undo()`, `restore_snapshot()` (republica FX de todas as
  camadas após restaurar).

### 4.2 Persistência (`Settings`)

- `load_settings()` lê o JSON como `serde_json::Value` e preenche os campos
  conhecidos; `save_settings()` reescreve o objeto preservando chaves
  desconhecidas e as secções `liveSettings`/`recordSettings`.
- `AudioSettings` vive dentro de `liveSettings.audio` (ver `audio_ui.rs`).
- Campos relevantes: `language_pt`, `accent` (`accentColor`), `font`,
  `icon_outline`, `display_mode` (`displayMode`: `"both"`/`"icons"`/`"text"`),
  `scale_idx`, `dark`, `welcome_tpl`, `live`, `audio`.
- `persist_current_settings(ui)` guarda o snapshot atual.

### 4.3 Tema e CSS

- `DARK` e `LIGHT` definem `@define-color` (o accent padrão `#e05a47` é
  substituído por `s.accent` em `theme()`), depois carregam `include_str!("style.css")`.
- `style.css` usa `.lc-root` como âmbito dos botões/controles da app; `.flat`
  remove caixa; `button.accent` usa borda/texto `@accent`.

---

## 5. Etapa A — Engine de áudio em tempo real (`src/audio.rs`)

### 5.1 Constantes e modelo

- `SR = 48_000`, `BLOCK = 256`, `CHANNELS = 3` (0=Mic/Aux, 1=Desktop, 2=Master),
  `FX_COUNT = 8`, `MAX_PARAMS = 8`.
- `EffectSpec`/`ParamSpec` descrevem os 8 efeitos por canal (Ganho, Redução de
  Ruído, EQ 8 bandas, Compressor, Chorus Estéreo, Reverb, Plate, Limiter) com
  nomes PT/EN, parâmetros, mín/máx, defaults e bypass por canal.
- Nome do efeito de ruído: **`Redução de Ruído`** (`name_en: "Noise Reduction"`).

### 5.2 Cadeia DSP por canal (`ChannelDsp`)

`Ganho → Redução de Ruído (HPF/LPF + gate) → EQ 8-bandas → Compressor →
Chorus → Reverb/Plate → Medição → Limiter (apenas no Master) → Saída`.

- `AtomicF32(AtomicU32)` com `f32::to_bits/from_bits`, `Ordering::Relaxed` nos
  parâmetros contínuos; `AtomicBool` para bypass/mute.
- `Smoothed` (one-pole ~15 ms) para volume, monitor, mute, mono e parâmetros
  contínuos.
- `SpscRing`: ring single-producer/single-consumer em `Vec<AtomicU32>` (ou
  equivalente lock-free) para amostras entre captura e processador.
- Medições: `MeterReading` (pico L/R por canal e redução de ganho, etc.)
  publicadas em atómicos para a UI.

### 5.3 Backend real e fallback

- `EngineMode` (`Real`/`Tone`) e `BackendConfig` (fonte/saída/device).
- Backend real: processos externos `parec --latency-msec=5` (captura) e
  `pacat --latency-msec=8` (reprodução); `spawn_reader` lê blocos para o ring,
  `spawn_writer` consome blocos com poll 250 µs e descarta backlog > 4 blocos;
  `pop_timed_block` no Desktop faz jitter reserve.
- Se `parec`/`pacat` falham, arranca `spawn_processor_tone` (tom de teste) para
  a UI nunca ficar sem engine.
- `Runtime`/`Drop` mata os processos filhos (`kill_all`).
- `EngineHandle` (clone) expõe à UI: `set_volume`, `set_monitor`, `set_mute`,
  `set_mono`, `set_param`, `set_bypass`, `reset_effect`, `set_fx`, leitura de
  medidores e estado/erro do backend.

### 5.4 Regras de processamento

- Volume/monitor/mute/mono suavizados; mute silencia a saída.
- Mono: `0.5*(L+R)` em ambos os canais (fold-down real).
- Monitor só liberta o barramento quando ativo (Master começa em monitor ON;
  Mic/Desktop OFF para evitar realimentação).
- Limiter apenas no canal Master, depois da medição.
- Bypass e Reset por efeito/canal; A/B guarda parâmetros (ver UI).

---

## 6. Etapa B — Janela “Configuração de Áudio” (`src/audio_ui.rs`)

- Aberta por `open_audio_config_window(ui, initial_tab)` ou
  `open_audio_config_fx(ui, ch, fx)` (foca/muda de aba se já existir; guardar a
  janela em `ui.audio_config_dialog` e limpar no `close-request`).
- `AudioDraft` (rascunho editável) + `AudioDialogState` (`AudioDialogState`
  construído com `ui`, widgets, `Rc<Cell<bool>>` de sincronização, A/B slots).
- 4 abas:
  1. **Dispositivos**: deteta fontes/saídas via `pactl`/`arecord`/ALSA
     (`parse_pactl_list`, `parse_pactl_short`, `parse_alsa_cards`,
     `detect_audio_devices`), combos com atualização e nota de dispositivo.
  2. **MIDI**: deteção (`detect_midi_devices` com fallback), lista reconstruída
     em `rebuild_midi_list`.
  3. **Drivers**: deteção (`detect_drivers`) e lista (`rebuild_driver_list`).
  4. **Efeitos (FX)**: por canal, lista de efeitos (`rebuild_fx_list`), editor
     de parâmetros (`rebuild_fx_editor`) com sliders+spins, bypass, reset, A/B
     (`AbSlot`, `ab_save`, `ab_apply`, `ab_copy_a_to_b`), medidor desenhado em
     Cairo (`draw_meter_bars`) e estado do motor (`update_engine_status`).
- Botão “Aplicar” valida o rascunho, publica no `EngineHandle` e persiste em
  `settings.audio`; “Cancelar” descarta. Alterações de FX aplicam-se em tempo
  real (o áudio não deve esperar pelo botão Aplicar).
- `double_click_reset` com `GtkGestureClick` (button 1, `n_press >= 2`).

---

## 7. Etapa C — Mixer

- `mixer(ui)` monta o dock; `add_channel(...)` cria cada strip com:
  - **medidor vertical 0–100%** em `GtkDrawingArea` atualizado por
    `glib::timeout_add_local` (~30–60 Hz) lendo `MeterReading`;
  - **fader vertical** desenhado/arrastado (GtkGestureDrag) que chama
    `engine.set_volume(idx, pct/100)`;
  - botões **Som/Mudo**, **Monitorar**, **Estéreo/Mono** e **Roteadores**
    (estados reais no engine, com classes CSS `checked`);
  - botão **FX** que abre `audio_ui::open_audio_config_fx(&ui, ch, fx)` com o
    índice do efeito escolhido.
- **Layout importante**: os botões (Som / Monitorar / Estéreo / Roteadores / FX)
  ficam numa coluna à direita (`ctrl_col`) e o painel FX expandido fica
  **imediatamente abaixo desses botões**, com combo box “Adicionar efeito…” e
  chips de efeitos ativos.
  - NÃO colocar esses botões dentro de `GtkScrolledWindow` (não devem ter barra
    de rolagem própria).
  - O painel FX começa **recolhido** (`fx_btn.set_active(false)`,
    `fx_panel.set_visible(false)`); clicar em FX só mostra/oculta o painel.
  - O medidor/fader ficam à esquerda, para o FX não ficar por baixo dos
    gráficos/volume.
  - A coluna de canais pode estar dentro de um `ScrolledWindow` horizontal.
- Modos de exibição dos botões: ver Etapa D.

---

## 8. Etapa D — Modo de exibição global dos botões (ícones/textos)

- `DisplayPair { icon: gtk::Image, label: gtk::Label }`.
- `Ui.display_pairs: Rc<RefCell<Vec<DisplayPair>>>`; `register_display_pair(ui,
  &img, &lbl)` regista cada par ao criar botões com ícone+texto.
- `apply_display_mode(ui, mode)`:
  - `0` = Ícones + Textos (ambos visíveis);
  - `1` = Somente ícones (labels ocultos);
  - `2` = Somente textos (ícones ocultos).
- Persistido em `settings.display_mode` → JSON `"displayMode": "both" |
  "icons" | "text"`; carregado em `load_settings()` (aceita também número).
- Aplicado no arranque, ao mudar no diálogo de configurações e ao restaurar
  layout (`reset_layout_defaults` volta a `both`).

---

## 9. Etapa E — Janela flutuante e âmbito de `.lc-root`

- A janela flutuante (painéis destacados/“undock”) é uma `gtk::Window` própria:
  **não** aplicar `.lc-root` à `gtk::Window`. Aplicar `.lc-root` ao painel
  interno quando estiver flutuando e removê-la no `close_request` (quando o
  painel regressa ao dock), para não estilizar a decoração nativa.
- O mesmo princípio para qualquer janela nova: `.lc-root` no contentor raiz do
  conteúdo, não na janela.

---

## 10. Etapa F — Painel Camadas e filtros de vídeo (lista/menu)

### 10.1 Modelo

- `VIDEO_FILTERS_DEF: [(&str, &str); 7]` define os 7 filtros pela ordem:
  `LUT`, `Chroma Key`, `Color Key`, `SDR→HDR`, `Correção de Cor`, `Nitidez`,
  `Remoção de Ruído`.
- Os filtros **ativos** de uma camada vivem em `SceneObject.effects: Vec<String>`
  (ids do `VIDEO_FILTERS_DEF`/`FX_DEFS`).
- `Ui::set_layer_filter(id, fid, enabled)`: altera `effects` (com `push_undo` se
  mudou), publica FX (`publish_layer_fx(id)`), abre a secção se ativado e chama
  `refresh()`. É a única via para ligar/desligar filtros (não usar
  `toggle_effect`; foi removido para evitar duplicação).

### 10.2 Secção “Filtros” no cartão da camada (`sync_layer_filters`)

- `FilterView { arrow, count, list, last_effects, last_open }` guardado em
  `Ui.filter_views: Rc<RefCell<HashMap<u64, FilterView>>>`; expansão por camada
  em `Ui.filters_open: Rc<RefCell<HashSet<u64>>>`.
- Cabeçalho: ícone `image-adjust-color-symbolic`, seta
  `pan-end-symbolic`/`pan-down-symbolic`, título, contador e combo
  (`gtk::DropDown`, classe `layer-fx-combo`) com “Filtros” + os 7 filtros.
  Escolher um filtro no combo chama `set_layer_filter(id, fid, true)`.
- Lista vertical de filtros ativos quando expandida: por cada filtro uma linha
  `HBox.layer-fx-row`:
  - botão principal `.flat.layer-fx-item` (ícone + nome) — clique **ou duplo
    clique** seleciona a camada e chama `open_fx_window_for(fid, Some(id))`;
  - botão separado `.flat.layer-fx-remove` com `window-close-symbolic` — remove
    o filtro via `set_layer_filter(id, fid, false)`.
- `sync_layer_filters(id)` é chamado dentro de `refresh()`; só reconstrói a
  lista quando `effects` ou estado expandido mudam (`last_effects`, `last_open`).
- Menus: `filters_menu_items`, `layers_menu_items`, `object_menu` e menu de
  fundo do painel incluem “Mostrar/Ocultar Filtros”. Os itens de filtro usam
  `open_layer_effect(ui, id, fid)` (garante filtro ativo + abre/foca janela) e
  “Painel Avançado de Filtros...” / “Configurar Filtros...” usam
  `open_layer_fx_panel(ui, Some(id))` (abre na primeira aba ativa, ou LUT).
  O `✓`/`•` do menu reflete `obj.effects.contains(fid)`.

---

## 11. Etapa G — Janela única de FX de vídeo (`src/fx_ui.rs`)

### 11.1 Dados dos filtros

- `FX_COUNT = 7`, `MAX_FX_PARAMS = 8`.
- `FxParamKind { Number, Percent, Choice(&'static [&'static str]), Color, File }`.
- `FxParamDef { key, label_pt, label_en, unit, min, max, step, digits, default,
  color_default, kind }`; construtores `num`, `pct`, `choice`, `color`, `file`.
- `FxDef { id, icon, desc_pt, desc_en, params }`;
  `FX_DEFS: [FxDef; 7]` **na mesma ordem** de `VIDEO_FILTERS_DEF`:
  1. **LUT** (`LUT`): ficheiro `.cube`, intensidade 0–100% (default 100),
     espaço de cor (Rec.709, sRGB, DCI-P3, Rec.2020).
  2. **Chroma Key**: cor-chave (verde), similaridade 38%, feather 12%,
     spill 45%, opacidade 100%.
  3. **Color Key**: cor alvo, tolerância 25%, borda suave 10%, modo (Remover
     cor / Manter cor / Substituir por transparência).
  4. **SDR→HDR** (`SDR→HDR`): ganho de pico em nits 80–1000 (default 203),
     knee/compressão de highlights 35%, saturação HDR 0–200% (115).
  5. **Correção de Cor**: exposição/brilho ±100%, contraste ±100%, saturação
     0–200% (100), temperatura ±100, tint ±100.
  6. **Nitidez**: quantidade 0–200% (100), raio 0.1–5.0 px (1.2), limiar 5%,
     limite de halo 30%.
  7. **Remoção de Ruído**: força temporal 40%, força espacial 30%, limiar de
     detalhe 50%.

### 11.2 Estado por camada e publicação atómica

- `LayerFxState { values: [[f32; 8]; 7], color: [[f32; 3]; 7], lut_path: String }`
  com `Default` gerado de `FX_DEFS` e `reset_filter(fi)` (repõe só o filtro;
  LUT limpa `lut_path`). Vive em `SceneObject.fx` (clonado em duplicação;
  incluído no undo/redo por snapshot).
- `LayerFxShared` (por camada, em `Ui.layer_fx_shared: HashMap<u64, Arc<...>>`):
  `enabled: [AtomicBool; 7]`, `values: [[AtomicU32; 8]; 7]`,
  `colors: [[AtomicU32; 3]; 7]` (bits de `f32`).
  - `store(&LayerFxState, &[bool; 7])` publica com `Release`.
  - `snapshot() -> LayerFxSnapshot` (`Copy`: enabled, values, color_rgb) lê com
    `Acquire` — **sem locks nem alocações** para a thread de render de vídeo.
- `Ui::publish_layer_fx(id)` calcula `enabled` a partir de `obj.effects` e
  chama `shared.store(...)`. Chamado em `set_layer_filter`, alterações da janela
  FX, duplicação, criação de camada, `restore_snapshot` e remoção/mudança de
  parâmetros.
- `Ui::layer_fx_shared(id)` cria/obtém o `Arc`; `delete_object_raw` remove a
  entrada do mapa.

### 11.3 Controlador e abertura

- `Ui.fx_window: Rc<RefCell<Option<FxWindowController>>>`; `FxWindowController`
  é `Clone` com `inner: Rc<FxInner>` (`window`, `notebook`, `layer_name`,
  `layer_meta`, `tabs: Vec<TabRef>`, `ctx`).
- `open_for_effect(ui, effect_kind, layer_id)`:
  1. encontra índice em `FX_DEFS` (fallback 0);
  2. se `layer_id` válido, `ui.select_only(id)`;
  3. se janela existe: `sync_active(ui)`, `select_tab(idx)`, `present()`;
  4. senão `build_window(ui, idx)`, guarda em `ui.fx_window`, `sync_active`,
     `select_tab`, `present()`.
- Janela `gtk::Window` **não-modal**, `transient_for` a partir de
  `ui.area.root()`, `destroy_with_parent(true)`, título PT/EN.
- `close-request`: se a janela fechada é a atual, `*ui.fx_window.borrow_mut() =
  None`; devolve `glib::Propagation::Proceed`.
- `Ui::refresh()` chama `sync_fx_window()` (no fim, após libertar borrows de
  `state`) → `ctrl.sync_active(self)`.
- `Ui::open_fx_window_for(effect_kind, layer_id)` delega em `open_for_effect`.

### 11.4 Estrutura da janela e abas

- Root `.fx-window-root.lc-root` (NÃO na `gtk::Window`): cabeçalho
  (`.fx-win-header`, ícone, título, subtítulo, badge `.fx-layer-badge` com
  “CAMADA ATIVA”, nome e metadados), `gtk::Notebook` (`.fx-notebook`,
  `scrollable`), rodapé com `.fx-status` e botão Fechar.
- Uma aba por efeito (`FX_DEFS`), cada página dentro de `ScrolledWindow`:
  1. descrição (`.fx-tab-desc`);
  2. cabeçalho (`.fx-tab-head`): ícone, título, **toggle Ativado/Bypass**
     (`.fx-power-toggle`; classes `fx-enabled` verde / `bypass-on` âmbar,
     texto “Ativado”/“Bypass”), botão **Reset** (`view-refresh-symbolic`);
  3. linha **A/B** (`.fx-ab-row`): “Salvar A”, “Aplicar A”, “Salvar B”,
     “Aplicar B”, botão “A/B”;
  4. painel de parâmetros (`.fx-param-panel`) com linhas `.fx-param`.
- Aba do notebook: `HBox.fx-tab-label` com ícone 14px + `FX_DEFS[fi].id`.

### 11.5 Sincronização com o modelo (sem loops)

- `FxCtx { ui, updating: Rc<Cell<bool>>, layer: Rc<Cell<u64>>, status,
  ab_slots: Rc<RefCell<HashMap<(u64, usize), [Option<AbFx>; 2]>>>, ab_view:
  Rc<Cell<u8>> }` (`Clone`).
- `sync_active(ui)`:
  - lê `active_layer(ui)`; se mudou, atualiza `ctx.layer` e repõe `ab_view=0`;
  - atualiza nome/metadados/badge;
  - para cada `TabRef` chama `load_tab(&ctx, tref)`.
- `load_tab`:
  - `ctx.updating.set(true)` durante toda a carga; no fim `false`;
  - sem camada: toggle inativo/insensível, parâmetros insensíveis;
  - com camada: `enabled = obj.effects.contains(id)` → `enabled_btn.set_active`
    (só se diferente) + `set_enabled_visual`; copia `obj.fx.values[fi][pi]`
    para os adjustments (só se diferente, `spin.update()`), seleção dos
    `DropDown`, cor (`btn.set_rgba` só se diferente) + hex `#rrggbb`, path LUT
    (placeholder PT/EN) e sensibilidade do botão limpar.
- `update_state(ctx, layer, f)` faz `ctx.ui.state.borrow_mut()`, procura o objeto
  por id, aplica `f(&mut o.fx)` e no fim `ctx.ui.publish_layer_fx(layer)`.
- Toggle Ativado/Bypass: se `updating` ignora; caso contrário chama
  `ui.set_layer_filter(layer, id, active)` (remove/readiciona em `effects`,
  sincroniza ✓/lista/menu) e atualiza visual.
- `Ui.refresh()` → `sync_fx_window()` mantém tudo sincronizado quando a camada
  ativa muda no painel Camadas ou noutro sítio.

### 11.6 Controlos (`ParamCtl`) e comportamentos

- `ParamCtl::Num { pi, adj, spin, scale }`:
  - `gtk::Adjustment` **partilhado** entre `gtk::Scale` (horizontal, sem valor
    desenhado, `digits`) e `gtk::SpinButton` (`numeric`, largura 8–10,
    `SpinButtonUpdatePolicy::IfValid`);
  - `adj.connect_value_changed`: se não `updating`, faz
    `clamp_param(fi, pi, a.value() as f32)` e grava em `st.values[fi][pi]`
    (o clamp limita Number/Percent a `[min,max]`, arredonda Choice, rejeita
    NaN→default);
  - **Enter**: `EventControllerKey` no spin; em Return/KP_Enter/ISO_Enter
    normaliza/clampa o valor do adjustment;
  - **blur**: `EventControllerFocus::connect_leave` no spin normaliza/clampa;
  - **duplo clique**: `GestureClick` button 1, `n_press >= 2` →
    `adj.set_value(default)` (aplicado ao scale e ao spin);
  - linha: label + “padrão N” + spin à direita, scale em baixo; tooltips com
    unidade, default e dicas.
- `ParamCtl::Choice { pi, dd, options }`: `gtk::DropDown::from_strings(opts)`;
  `connect_selected_notify` grava `d.selected() as f32` em `st.values[fi][pi]`.
- `ParamCtl::Color { btn, hex }`:
  - `gtk::ColorDialog::new()`, `set_with_alpha(false)`, `set_modal(true)`,
    `set_title(...)` (recebe `&str`, não `Option<&str>`);
  - `gtk::ColorDialogButton::new(Some(dialog))`; `set_rgba(&gdk::RGBA::new(r,g,b,1.0))`;
  - `connect_rgba_notify` grava `st.color[fi]=[r,g,b]` e atualiza label hex
    `#rrggbb` (`hex_of`).
- `ParamCtl::File` (LUT):
  - botão “Escolher .cube...” com `document-open-symbolic`, label do caminho
    com ellipsize no meio, botão limpar `edit-clear-symbolic`;
  - `gtk::FileDialog::builder().title(...).modal(true).build()`,
    `gtk::FileFilter::new()`, `set_name(Some("LUT 3D (*.cube)"))`,
    `add_pattern("*.cube")`, `dialog.set_default_filter(Some(&filter))`,
    `dialog.open(Some(&win), None::<&gio::Cancellable>, callback)`;
  - captura `layer` no clique; no callback guarda `st.lut_path`, atualiza
    label/clear/status; o botão limpar faz `st.lut_path.clear()`.

### 11.7 Reset, A/B e status

- `AbFx { values, color, lut_path, enabled }`; chave `(layer_id, filter_idx)` em
  `ctx.ab_slots`.
- `ab_save(ctx, tref, slot)`: copia valores/cor/lut/enabled do objeto para o
  slot 0/1 e mostra status.
- `ab_apply`: se slot vazio, status a avisar; senão grava snapshot em
  `st.values/color/lut_path`, chama `ui.set_layer_filter(layer, id,
  snap.enabled)`, `ab_view = slot+1`, `load_tab` e status.
- `ab_toggle`: se `ab_view == 1` (A em vista) aplica B; caso contrário aplica A.
- `reset_filter(ctx, tref)`: `update_state(... |st| st.reset_filter(fi))`,
  `load_tab`, status PT/EN.
- `set_status(ctx, pt, en)` escreve `.fx-status` conforme idioma.

### 11.8 Evitar ciclos de `Rc` e borrows

- `TabRef { filter_idx, enabled_btn, enabled_lbl, params: Rc<Vec<ParamCtl>> }` é
  o que as closures de Reset/A-B capturam — não o próprio botão nem a janela.
- Callbacks de toggle/cor/dropdown usam o parâmetro do sinal, nunca capturam o
  widget que os dispara.
- `FxTab` foi removido; `tabs: Vec<TabRef>`.
- Nunca chamar `refresh()` dentro de um `borrow()` de `state`/`ui` que ele
  volte a pedir (usar blocos `{ ... }` para libertar borrows antes).
- `load_tab` usa `updating` para não re-disparar callbacks de widgets.

### 11.9 Integração com menus e cartões

- `open_layer_effect(ui, id, fid)`: se objeto existe → `select_only(id)`, se o
  filtro não está ativo `set_layer_filter(id, fid, true)`, depois
  `open_fx_window_for(fid, Some(id))`.
- `open_layer_fx_panel(ui, id)`: escolhe camada alvo (`id` ou `active_layer`);
  se não houver mostra `info_dialog`; abre na primeira aba de `effects` ou em
  `"LUT"` se vazio.
- Usados em `filters_menu_items`, `layers_menu_items`, `object_menu`.

---

## 12. Etapa H — Zoom, deslocamento e barras de rolagem do palco

### 12.1 Modelo (`View`)

```rust
struct View { zoom: f64, pan_x: f64, pan_y: f64 } // zoom 1.0 = ajustado
const VIEW_ZOOM_MIN: f64 = 0.4;
const VIEW_ZOOM_MAX: f64 = 4.0;
```

- O canvas desenha com:
  `translate(w/2 + pan_x, h/2 + pan_y) → scale(zoom) → translate(-w/2, -h/2)`.
- `view_to_logical(v, sx, sy, w, h) = ((sx - w/2 - pan_x)/zoom + w/2, ...)`.
- `view_to_screen(v, lx, ly, w, h) = ((lx - w/2)*zoom + w/2 + pan_x, ...)`.
  Usar sempre estas funções em hit-test, alças, edição inline e desenho.

### 12.2 Limites de pan (independentes do zoom)

```rust
fn pan_limits(&self, zoom: f64) -> (f64, f64) {
    let (w, h) = self.stage_extent(); // área do canvas (fallback 640x360)
    let mx = (w * (zoom - 1.0) / 2.0).max(w * 0.5);
    let my = (h * (zoom - 1.0) / 2.0).max(h * 0.5);
    (mx, my)
}
```

- `clamp_view` limita `zoom` a `[0.4, 4.0]` e `pan_x/pan_y` a `±mx/±my`.
- Em qualquer zoom (inclusive 100% ou menor) a cena pode ser movida; fica sempre
  pelo menos metade visível. Com zoom alto o limite acompanha o tamanho ampliado.
- `set_view(zoom, pan_x, pan_y)` atualiza `zoom_label` (`{:.0}%`), chama
  `update_stage_scrollbars()` e `area.queue_draw()`.

### 12.3 Zoom focado no ponteiro

- `zoom_at(sx, sy, factor)` (`sx,sy` em px da área):
  ```
  z2 = clamp(v.zoom * factor, MIN, MAX)
  lx = (sx - w/2 - v.pan_x) / v.zoom
  ly = (sy - h/2 - v.pan_y) / v.zoom
  pan_x2 = sx - w/2 - lx * z2
  pan_y2 = sy - h/2 - ly * z2
  set_view(z2, pan_x2, pan_y2)
  ```
  O ponto lógico sob o cursor mantém-se no mesmo pixel de tela.
- `zoom_step(delta)` usa a última posição do ponteiro (`ui.pointer`) ou o centro;
  factor `1.12` (inverso para `delta < 0`). Atalhos `+`/`=`/`kp_add` e
  `-`/`kp_subtract`; `Ctrl+0` faz `view_fit()` (`1.0, 0, 0`).
- `ui.pointer: Rc<RefCell<Option<(f64,f64)>>>` é atualizado em
  `EventControllerMotion::connect_motion` sobre `area` e limpo em
  `connect_leave`.

### 12.4 Roda do mouse

- `EventControllerScroll::new(EventControllerScrollFlags::BOTH_AXES)` em
  `ui.area`; `delta = if |dy|>1e-4 { dy } else { dx }`.
- Modificadores: `mods = ctl.current_event_state() | ui.mods.get()` onde
  `ui.mods` é `Rc<Cell<gdk::ModifierType>>` atualizado por
  `key.connect_modifiers` (no controlador global de teclado) e no início de
  `connect_key_pressed`. Isto garante deteção mesmo se o evento de scroll vier
  sem estado.
- **Sem modificadores**: zoom no ponteiro:
  `factor = 1.12_f64.powf(-delta.clamp(-4.0, 4.0))` → `zoom_at(sx, sy, factor)`.
- **Ctrl/Meta + roda** (vertical) e **Shift + roda** (horizontal): comportam-se
  como as barras de rolagem, em qualquer zoom:
  ```
  forward = delta < 0.0            // roda para frente/cima
  amount = |delta|.clamp(0.05,4.0) * 48.0
  d = if forward { amount } else { -amount }
  Ctrl  => pan_view_to(v.pan_x, v.pan_y + d)   // rola para o topo (cena desce)
  Shift => pan_view_to(v.pan_x + d, v.pan_y)   // rola para a esquerda (cena direita)
  ```
  `forward` aumenta `pan` em ambos: o thumb sobe/desce conforme a barra e a cena
  desloca-se no sentido oposto ao scroll, como num scroll container.
- Devolver `glib::Propagation::Stop` quando tratado; `Proceed` se delta ~0.
- **Botão do meio** (GestureDrag button 2): guarda `(pan_x, pan_y)` no
  `drag_begin` e em `drag_update` faz `pan_view_to(sx + dx, sy + dy)` — sem
  condição de zoom (funciona em qualquer zoom).

### 12.5 Barras de rolagem do palco

- Criar em `main()`:
  `stage_scroll_h/v: gtk::Adjustment::new(0.0, 0.0, 1.0, 20.0, 100.0, 1.0)`.
- Em `build_canvas`:
  - `hbar = gtk::Scrollbar::new(Horizontal, Some(&ui.stage_scroll_h))`, classe
    `stage-hscroll`, `halign Fill`, `valign End`, `hexpand(true)`, margens 6/4,
    tooltip, inicialmente invisível.
  - `vbar = gtk::Scrollbar::new(Vertical, Some(&ui.stage_scroll_v))`, classe
    `stage-vscroll`, `halign End`, `valign Fill`, `vexpand(true)`, margens 4/6,
    tooltip, invisível.
  - `ui.overlay.add_overlay(&hbar); ui.overlay.add_overlay(&vbar);` e guardar em
    `ui.stage_scroll_bars = Some((hbar, vbar))`.
- `update_stage_scrollbars()` (chamado em `set_view` e no fim do
  `set_draw_func` para acompanhar redimensionamentos):
  ```
  (mx, my) = pan_limits(zoom)
  overflow_h = (w/2 + pan_x - w*zoom/2 < -0.5) || (w/2 + pan_x + w*zoom/2 > w + 0.5)
  overflow_v = idem vertical
  sync(adj, value, upper, page):
      upper = (upper).max(page).max(1.0)
      value = value.clamp(0, (upper - page).max(0))
      só set_upper/set_page_size/set_value se diferença > 0.01
  h: value = mx - pan_x, upper = 2*mx + w, page = w
  v: value = my - pan_y, upper = 2*my + h, page = h
  hbar.set_visible(overflow_h); vbar.set_visible(overflow_v)
  ```
  Envolver tudo em `ui.scroll_syncing.set(true/false)`.
- `connect_value_changed` das adjustments: se `ui.scroll_syncing` retorna; lê
  `v = ui.view()`, `(mx,_) = pan_limits(v.zoom)`, chama
  `pan_view_to(mx - adj.value(), v.pan_y)` (h) ou
  `pan_view_to(v.pan_x, my - adj.value())` (v). O `set_view` resultante volta a
  sincronizar as adjustments com o guard ativo (sem loop).
- CSS (`.stage-hscroll` / `.stage-vscroll` em `src/style.css`): fundo
  transparente, trough `alpha(@elev, 0.88)` com borda `@line`, slider `@accent`
  (hover/active `shade(@accent, 1.25)`), `border-radius: 99px`, mínimo 12px —
  usa automaticamente a cor de destaque do tema do usuário.

### 12.6 Interação com o overlay

- `ui.overlay` tem como filho principal `ui.area`; por cima ficam as barras de
  rolagem e a entry de edição inline de texto (`start_canvas_edit`). As barras
  só aparecem quando há overflow, ficando invisíveis (e sem input) caso
  contrário.
- O `DrawingArea` continua a receber motion/scroll/gestos na área livre.

---

## 13. Etapa I — Fundo da cena vs. fundo do tema

- O canvas (`set_draw_func`) pinta primeiro todo o viewport com o **fundo do
  tema da interface**: `#000000` no tema escuro, `#eef1f5` no tema claro (igual
  a `@bg`/`@stage` de `DARK`/`LIGHT`).
- `draw_scene` pinta o **fundo da cena** (cinza dos botões do tema: escuro
  `rgb(43,46,52)`, claro `rgb(248,249,251)`) **apenas no retângulo da resolução
  do palco**:
  ```rust
  cr.rectangle(0.0, 0.0, w, h);
  let _ = cr.fill();
  ```
  **Nunca usar `cr.paint()` aqui**: `paint()` ignora a transformação/retângulo e
  preenche todo o clip, cobrindo a região fora da resolução.
- Assim, ao afastar o zoom ou mover a cena, a área da resolução (16:9) mantém o
  fundo da cena e a zona circundante mostra o fundo do tema da UI.

---

## 14. Etapa J — Captura de janelas ao vivo (`src/capture.rs` + `sidecar/capture-helper.py`)

Adaptação para GTK4/Rust da captura da V1.2 (Tauri): as janelas escolhidas pelo
usuário aparecem **ao vivo dentro da área da resolução no palco**, sobre a
camada `Kind::Window`, com controlos de CPU/GPU, encoder e detalhes técnicos.

### 14.1 Auxiliar Python embutido

- `sidecar/capture-helper.py` (≈ 4200 linhas, copiado da V1.2) é incluído no
  binário com `include_str!("../sidecar/capture-helper.py")` e materializado em
  `$XDG_CONFIG_HOME/livecore-studio/capture-helper.py` (pasta `0700`, ficheiro
  `0600`) apenas quando falta ou difere. `LIVECORE_CAPTURE_HELPER` aponta para
  um script alternativo; `LIVECORE_PYTHON` escolhe o interpretador (padrão
  `python3`); `LIVECORE_HELPER_NICE` define o `nice` (padrão 10; se `nice`
  falhar, executa sem ele). `LIVECORE_CAPTURE_DEBUG=1` ecoa o stderr do auxiliar
  com prefixo `[capture-helper]`.
- Protocolo por stdin (linhas JSON): `ping`, `info`, `sources`, `preview_stop`,
  `acquire`, `tune`, `release`, `set_profile`, `status`, `gpu_*`, `shutdown`.
  Respostas são `{id, ok, ...}`; `sources` devolve cartões
  `helper:portal:unified|monitor|window`; `acquire` abre o seletor nativo do
  sistema (XDG Portal ScreenCast, até 180 s; cancelamento devolve
  `canceled:true`); sucesso devolve `clientId`, `streamId`, `width`, `height`,
  `fps`, `sourceWidth`, `sourceHeight`, `restoreToken`, etc.
- Stdout binário: `[u32 BE len][JSON header][payload]`. `type:"frame"` traz um
  JPEG no payload (`stream`, `size`); `type:"event"` traz
  `portal-selector`, `capture-source-lost`, `gpu-error`, `capture-lifecycle`;
  `type:"response"` responde a pedidos por `id`. Limites defensivos: header
  ≤ 4 MB, payload ≤ 64 MB.
- Ambiente do auxiliar: `LIVECORE_HW_ENCODER` (quando encoder ≠ `auto`) e
  `LIVECORE_GPU=1` (quando zero-copy GPU está ligado).

### 14.2 `CaptureSettings` (`captureSettings` em `settings.json`)

Campos e normalização (`CaptureSettings::normalize`):

| Campo | Valores | Normalização |
|---|---|---|
| `profile` | `economic`, `balanced`, `quality`, `custom` | inválido → `balanced` |
| `resolution` | `640x360` … `2560x1440` | inválido → `1280x720` |
| `fps` | 10–60 | clamp |
| `quality` | 40–95 (JPEG do preview) | clamp |
| `suspendUnfocused` | bool | — |
| `encoder` | `auto`, `nvenc`, `vaapi`, `x264` | inválido → `auto` |
| `codec` | `hevc`, `h264` | inválido → `hevc` |
| `nvencPreset` | `p1`…`p7` | inválido → `p5` |
| `x264Preset` | `ultrafast`…`slow` | inválido → `veryfast` |
| `qualityCq` | 0–51 | clamp |
| `gopSeconds` | 1–10 | clamp |
| `audioKbps` | 64–320 | clamp |
| `zeroCopyGpu` | bool (opt-in) | — |
| `recordScale` | `native`, `1920x1080`, `1280x720`, `854x480`, `640x360` | inválido → `native` |

- `from_root` lê `captureSettings`; sem essa chave (ou sem `resolution`), faz
  fallback à chave `previewResolution` da V1.2 (e marca `profile: "custom"`).
- `write_json` preserva **chaves desconhecidas** dentro e fora do objeto.
- `portal_profile()` devolve `{width, height, fps, quality}` para `acquire`,
  `set_profile` e `tune`.

### 14.3 `CaptureHub` (threads de fundo, sem tocar widgets)

- `Arc<HubInner>` com `Mutex`/`Condvar`/atômicos: `helper` (processo + `stdin`),
  `pending` (pedidos por `id`), `events` (fila drenada na thread GTK), `raw`
  (último JPEG por stream), `decoded` (último BGRX decodificado), `frame_serial`
  atômico, `helper_stderr`, `env_options`.
- Threads: `lc-capture-stdout` (lê o protocolo binário; frames vão para `raw` e
  acordam o decoder), `lc-capture-stderr` (guarda as últimas linhas para
  mensagens de erro), `lc-capture-decode` (descodifica JPEG → `DecodedFrame
  {width, height, pixels}` em BGRX/`Format::Rgb24`, stride `width*4`; o mais
  recente ganha) e `lc-capture-exit` (mata o auxiliar ~280 ms após `shutdown`).
- `decode_jpeg_to_bgrx` usa `gdk_pixbuf::Pixbuf::from_stream` sobre
  `gio::MemoryInputStream::from_bytes(&glib::Bytes::from_owned(...))`; aceita
  1/3/4 canais e converte para BGRX opaco.
- `ensure_helper()` reinicia o processo se este morreu; `send_if_running` não
  arranca o auxiliar para `release`/`tune`/`set_profile` se ele não estiver
  ativo. Processo terminado inesperadamente → `fail_pending` + `HelperError`.
- `retain_streams(&HashSet<String>)` descarta frames de streams já libertados
  (inclui frames em voo depois do `release`).

### 14.4 UI: escolha, aquisição e desenho

- `choose_window_source(ui, target)` → `request_sources` (guard
  `ui.capture_sources_busy: Rc<Cell<bool>>` com `replace(true)`); resposta
  `sources` → `show_sources_chooser` com `choice_dialog`; falha do auxiliar ou
  lista vazia → fallback `open_window_chooser_legacy` (xprop/“Tela inteira”).
- `start_acquire` gera `client_id` novo (`new_client_id`) e chama `acquire`.
  Em sucesso (`on_acquire_done`): calcula `fit_source_rect(sw, sh)`, cria ou
  atualiza a camada `Kind::Window` (com `push_undo`/`rebuild_layers`/`select_only`
  quando substitui), guarda `CaptureBinding { client_id, stream_id, source_label }`
  em `ui.capture_bindings`, chama `tune` e `refresh()`. Cancelamento é silencioso;
  erros aparecem em `info_dialog`.
- `sync_capture_frames` (timer GTK de 16 ms → `capture::poll`) compara
  `frame_serial`, retira frames decodificados por `stream_id`, cria
  `cairo::ImageSurface::create_for_data` e guarda em `ui.capture_surfaces`
  (`HashMap<u64, CaptureSurface>`); só chama `area.queue_draw()` se houve frame
  novo. `poll` também drena `HubEvent` (respostas, `capture-source-lost`,
  `HelperError`).
- `draw_scene(..., &captures)`/`draw_object(..., captures)` desenham
  `Kind::Window` com `capture::draw_surface` (clip ao retângulo da camada,
  escala “cover” centrada, moldura discreta); sem frame mostra o placeholder.
- `release_object_binding` (chamado em `delete_object_raw`) e
  `prune_capture_bindings` (chamado em `restore_snapshot`) libertam streams e
  removem bindings/surfaces; `capture-source-lost` repõe o placeholder e avisa.
- Foco da janela: `capture_window_active` (via `connect_is_active_notify`) e
  `apply_capture_demand` suspendem/retomam streams conforme
  `suspendUnfocused`. `window.connect_close_request` chama `capture.shutdown()`.

### 14.5 Janela “Configuração de Captura”

- `capture::open_capture_config_window(ui)` (instância única em
  `ui.capture_dialog`; menu Gravação → “Configurar Captura...” / “Configurar
  Gravação...”; menu de contexto de camada `Kind::Window` → “Configurar
  Captura...”): perfis rápidos (Econômico/Equilibrado/Qualidade), resolução,
  FPS, qualidade JPEG, suspender sem foco, encoder (auto/NVENC/VA-API/x264),
  codec, presets NVENC/x264, CQ/CRF, GOP, áudio AAC kbps, resolução de saída,
  zero-copy GPU, resumo, painel de hardware (`request_info` → `format_hardware_info`:
  backend, GStreamer, portal, restore token, GPU/NVENC, elementos em falta,
  `outputFps`, `activeStreams`) e rodapé Cancelar/Confirmar.
- `CaptureDialogWidgets`/`CaptureSignalState` (structs leves clonadas para as
  closures) usam `updating: Rc<Cell<bool>>` para evitar loops; encoder `x264`
  força `codec = h264`; Confirmar normaliza, grava `settings.json`, chama
  `apply_settings` (que aplica `apply_capture_settings`: ambiente, `set_profile`
  e `tune` nos streams ativos) e fecha; erros vão para o label de estado.
- Estilo: classes `capture-page`, `capture-profile-row`, `capture-hw` em
  `src/style.css`.

### 14.6 Como testar

```bash
# Testes unitários (inclui CaptureSettings, portal_profile, cancelamento, hardware, JPEG)
cargo test --release --offline

# Auxiliar isolado (sem UI): ping/info/sources/shutdown via stdin JSON
python3 -u sidecar/capture-helper.py

# Smoke headless
env -u DBUS_SESSION_BUS_ADDRESS XDG_CONFIG_HOME=$(mktemp -d) GSK_RENDERER=cairo   GSETTINGS_BACKEND=memory timeout 6 ./target/release/livecore-studio
```

- Manual (sessão gráfica com portal ScreenCast): Camadas → adicionar Janela →
  escolher cartão → confirmar no seletor do sistema → a janela aparece ao vivo
  dentro da área da resolução no palco; redimensionar/mover a camada recorta o
  frame; alterar perfil/FPS em “Configurar Captura...” atualiza o stream; fechar
  a janela capturada ou terminar o auxiliar repõe o placeholder com aviso;
  excluir a camada liberta o stream; `captureSettings` persiste em
  `settings.json` (`0600`) preservando chaves desconhecidas.

---

## 15. Armadilhas e soluções já encontradas

| Problema | Solução |
|---|---|
| `cr.paint()` no fundo da cena cobria a área fora da resolução | usar `rectangle(0,0,w,h); fill()` |
| Cliques/arrastes desalinhados com zoom | usar sempre `view_to_logical`/`view_to_screen` |
| Ctrl+roda não detetado / invertido | combinar `current_event_state()` com `ui.mods`; mapear como scrollbar (`forward` aumenta pan; vertical `pan_y += d`, horizontal `pan_x += d`) |
| Barras de rolagem presas/looping | guard `scroll_syncing` + só atualizar adjustments quando muda >0.01 |
| Scrollbar sem cor do tema | estilizar `.stage-hscroll/.stage-vscroll` com `@accent`, `@elev`, `@line` |
| Botões do mixer com barra de rolagem indesejada | não envolver `chips` em `ScrolledWindow`; coluna `ctrl_col` com botões + `fx_panel` abaixo |
| Painel FX do mixer por baixo do medidor | layout em duas colunas: medidor/fader à esquerda, botões+FX à direita |
| Janela flutuante estilizava titlebar | `.lc-root` só no painel, removida no `close_request` |
| Loops de sinais ao sincronizar FX | flag `ctx.updating` + só `set_active/set_value/set_rgba` quando diferente |
| Ciclos de `Rc` nas abas FX | `TabRef` leve capturado em closures; não capturar o próprio botão |
| `Notebook::set_current_page` espera `Option<u32>` | `set_current_page(Some(idx as u32))` |
| `ColorDialog::set_title` espera `&str` | passar `&str`, não `Option<&str>` |
| `SpinButton::connect_activate` não disponível via trait | usar `EventControllerKey` para Enter/KP_Enter/ISO_Enter |
| `connect_resize` inexistente no Widget GTK4 | sincronizar no fim do `set_draw_func` |
| Duplicar camada não copiava FX | copiar `n.fx = o.fx.clone()` e chamar `publish_layer_fx(new_id)` |
| Remover filtro deixava snapshot órfão | `delete_object_raw` remove de `layer_fx_shared` |
| Smoke falha com “Unable to acquire bus name” | já existe instância do app; correr com `env -u DBUS_SESSION_BUS_ADDRESS` e XDG temporário |
| Captura: workers GTK fora da thread principal | threads só mexem em `Mutex`/atômicos; `poll` drena eventos e cria `ImageSurface` na thread GTK |
| Frames em voo após fechar/remover camada | `forget_stream` + `retain_streams(&active_streams)` a cada sync |
| `capture_sources_busy` é `Rc<Cell<bool>>` | usar `.replace(true)` / `.set(false)`, não `swap`/`Ordering` |
| Auxiliar morre/reinicia | `ensure_helper` reinicia em `send_request`; `send_if_running` ignora comandos de limpeza; `fail_pending` notifica a UI |
| `cr.paint()` do frame de captura cobria a cena | `draw_surface` faz clip ao retângulo da camada e `set_source_surface` + `paint_with_alpha` |

---

## 16. Checklist manual de aceitação (UI)

- **Mixer**: medidor 0–100% mexe; fader altera volume; Mudo silencia; Monitorar
  ouve/libera barramento; Estéreo/Mono faz fold-down; FX expande/recolhe painel
  logo abaixo dos botões, sem barra de rolagem nos botões; combo adiciona efeito
  e chips mostram ativos; “Redução de Ruído” com esse nome.
- **Modo de exibição**: alternar entre Ícones+Textos / Somente ícones /
  Somente textos em todos os botões registados; persistir e reabrir.
- **Configuração de Áudio**: 4 abas, deteção de dispositivos/MIDI/drivers,
  edição FX em tempo real, A/B, reset, medidor; aplicar persiste em
  `settings.json` mantendo chaves desconhecidas e permissões 0600/0700.
- **Camadas/Filtros**: combo “Filtros” aplica; seta expande lista vertical;
  contador correto; botão principal abre janela FX na aba certa; `×` remove;
  menus mostram ✓/• corretos; “Mostrar/Ocultar Filtros” funciona.
- **Janela FX**: única e não-modal; abrir outro filtro foca e muda de aba; fechar
  e reabrir recria; badge segue a camada ativa; toggle Ativado/Bypass sincroniza
  ✓/lista/cartão; slider e spin sincronizados; Enter/blur clampam; duplo clique
  na bolinha/seta repõe default; cor/hex sincronizados; LUT seleciona/limpa
  `.cube`; Reset repõe só o filtro; A/B salva/aplica/alterna; trocar de camada
  atualiza todos os controlos sem loops.
- **Palco**: roda faz zoom no cursor; `+/-` fazem zoom; `Ctrl+0` ajusta; Ctrl+roda
  rola vertical como a barra direita; Shift+roda rola horizontal como a barra
  inferior; funciona em qualquer zoom; barras aparecem por eixo só quando a cena
  ultrapassa a área; arrastar barras e botão do meio move a cena; cor das barras
  segue o accent do tema; fundo da cena só dentro da resolução 16:9 e fora dela
  o fundo do tema.
- **Captura ao vivo**: adicionar/alterar fonte de camada Janela abre os cartões
  do portal e o seletor nativo; confirmar mostra a janela ao vivo dentro da área
  da resolução e do retângulo da camada (cover centrado); Cancelar no seletor é
  silencioso; erro do auxiliar mostra aviso e cai no seletor legado; fechar a
  janela capturada mostra o placeholder e avisa; excluir/undo liberta o stream;
  “Configurar Captura...” aplica perfil/resolução/FPS/JPEG/suspensão aos streams
  ativos e persiste encoder/codec/presets/CQ/GOP/áudio/zero-copy em
  `captureSettings`; painel de hardware mostra portal, GStreamer, GPU e streams.
  No diálogo de fontes (modo sem portal), cada cartão de monitor/janela mostra o
  nome e, por baixo, uma miniatura ao vivo espelhada; clicar no nome ou na
  miniatura escolhe a fonte e inicia a captura; cancelar/fechar para os previews.
  Com o portal disponível, clicar em “Janela” (ou “Alterar Fonte” numa camada de
  janela) abre diretamente o seletor nativo do GNOME, sem diálogo intermédio do
  Livecore.

---

## 17. Registo de Passos (atualizar a cada etapa)

| # | Data | Objetivo | Ficheiros | Decisões / Notas |
|---|---|---|---|---|
| 1 | 2026-12-24 | Engine de áudio DSP RT-safe + janela Configuração de Áudio + mixer com FX por canal | `src/audio.rs`, `src/audio_ui.rs`, `src/main.rs`, `src/style.css` | `parec`/`pacat` com fallback tom; átomos+SPSC; 15 ms smoothing; limiter no Master; rename “Redução de Ruído”; persistência `liveSettings.audio` |
| 2 | 2026-12-24 | Modos de exibição (ícones/textos), displayMode persistido, ícones nos botões | `src/main.rs`, `src/style.css` | `DisplayPair`, `register_display_pair`, `apply_display_mode`; JSON `displayMode` |
| 3 | 2026-12-24 | Corrigir `.lc-root` em janela flutuante | `src/main.rs` | `.lc-root` no painel ao flutuar; remover no `close_request`; nunca na `Window` |
| 4 | 2026-12-24 | Filtros nas Camadas: combo, seta, lista vertical, menus ✓ | `src/main.rs`, `src/style.css` | `SceneObject.effects`, `FilterView`, `filters_open`, `set_layer_filter`; “Mostrar/Ocultar Filtros” |
| 5 | 2026-12-24 | Janela única de FX de vídeo com 7 abas tipadas, A/B, Reset, snapshot atómico | `src/fx_ui.rs` (novo), `src/main.rs`, `src/style.css` | `FX_DEFS`, `LayerFxState`, `LayerFxShared` atómico, `FxWindowController`, `open_for_effect`, `TabRef` sem ciclos Rc, `open_layer_effect`/`open_layer_fx_panel`; duplo clique na camada abre aba |
| 6 | 2026-12-24 | Mixer: mover painel FX para baixo dos botões, sem ScrolledWindow nos botões, começar recolhido | `src/main.rs`, `src/style.css` | coluna direita `ctrl_col` com chips + `fx_panel`; medidor/fader à esquerda |
| 7 | 2026-12-24 | Zoom no palco: roda no ponteiro, `+/-`, Ctrl+0, pan além dos limites, scrollbars temáticas | `src/main.rs`, `src/style.css` | `View`, `zoom_at`, `pan_limits`, `EventControllerScroll`, `stage_scroll_h/v` adjustments, barras `stage-hscroll/vscroll` com `@accent` |
| 8 | 2026-12-24 | Pan livre independente do zoom + Ctrl/Shift+roda como scrollbars | `src/main.rs` | `pan_limits` mínimo `w*0.5`/`h*0.5`; Ctrl=vertical, Shift=horizontal; forward aumenta pan (igual scrollbar); `ui.mods` + `connect_modifiers`; botão do meio sem gate de zoom |
| 9 | 2026-12-24 | Fundo da cena restrito à área da resolução; fora = fundo do tema | `src/main.rs` | `draw_scene` usa `rectangle(0,0,w,h); fill()` em vez de `paint()` |
| 10 | 2026-12-24 | Captura de janelas ao vivo no palco + janela “Configuração de Captura” (adaptação da V1.2) | `src/capture.rs` (novo), `sidecar/capture-helper.py` (novo), `src/main.rs`, `src/style.css`, `TUTORIAL-IMPLEMENTACAO-IA.md` | auxiliar Python embutido/materializado (`0600`), protocolo binário stdin/stdout, `CaptureHub` com decoder JPEG→BGRX e timer GTK 16 ms; `captureSettings` normalizado com fallback `previewResolution`; `CaptureBinding`/`CaptureSurface`; `draw_surface` (cover + clip); `apply_capture_settings`/`apply_capture_demand`; fallback legacy mantido; 25 testes ok, 0 warnings |
| 11 | 2026-12-24 | Controlos de transmissão/gravação: botões com ícones e estados ativos, menus de contexto e Configurar Gravação | `src/main.rs`, `src/style.css`, `assets/icons/*` (novo), `TUTORIAL-IMPLEMENTACAO-IA.md` | `MediaState` partilhado (`RecordState` Idle/Recording/Paused, live, chat); Gravar inicia→“Pausar” + botão “Parar”; Live alterna “Iniciar Live”↔“Encerrar Live”; menus de contexto (botão direito) e menu superior sincronizados; `RecordSettings` persistido em `recordSettings`/`recordingsDir`; diálogo com perfis/FPS/qualidade/GOP/áudio/pasta via `FileDialog::select_folder`; “Abrir pasta de destino” com `xdg-open`; janela de Chat; 8 ícones PNG embutidos via `include_bytes!`; 26 testes ok, 0 warnings, smoke headless ok |
| 12 | 2026-12-24 | Motor real de gravação/transmissão (FFmpeg) + “Ir para servidor”/URL do servidor no menu Live + X e Restream.io | `src/engine.rs` (novo), `src/main.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | `EngineState`/`EngineJob` lançam `ffmpeg` (`x11grab` + `pulse @DEFAULT_MONITOR@` ou `anullsrc`); grava MP4 fragmentado com nome temporal em `record.outputDir` (`~/Vídeos/Livecore`); Pausar/Retomar via `kill -STOP/-CONT`; paragem limpa com `q` e espera; fallback automático NVENC→libx264/x265; live resolve URL configurada/padrão + `streamKey` sem duplicar (ou `{key}`), RTMP/RTMPS→FLV, SRT→MPEG-TS, WHIP rejeitado; reconexão automática com `reconnectMaxAttempts`/`reconnectDelaySeconds`; `engine::poll` a cada 250 ms e `shutdown` ao fechar; relaunch do binário em uso requer reiniciar a app; menu Live mostra `Servidor: <plataforma> — <URL>` e diálogo de detalhes; “Ir para servidor” no menu de contexto e na barra superior, botão “Ir para o site do serviço” nas Configurações Live; mapa `live_studio_url` (Restream→`https://app.restream.io/shows/`, X→`https://studio.x.com/`, YouTube/Twitch/Kick/TikTok/Facebook/Instagram/Discord); `X` adicionado a `LIVE_PLATFORMS` e `live_default_ingest`; `Restream` mantém valor persistido com etiqueta “Restream.io”; 32 testes ok, 0 warnings; smoke FFmpeg real (MP4 HEVC+AAC 1920×1080@60 com NVENC) e smoke headless (124) ok |
| 13 | 2026-12-24 | Janela dedicada “Chave de Transmissão” no menu Live (plataforma, servidor RTMP/RTMPS/SRT e chave mascarada) | `src/main.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | `open_stream_key_window` aberta por Live → Chave de Transmissão (ALT+T) e instância única via `Ui.stream_key_dialog`; `LiveChoice` com todas as plataformas; campo servidor aceita `rtmp://`/`rtmps://`/`srt://`, vazio = ingest padrão da plataforma (placeholder e dica dinâmicos); chave com `set_visibility(false)` + `set_invisible_char(Some('*'))` (mostra `*****`, editável para colar); `infer_live_protocol` sincroniza protocolo ao salvar; validação de URL e persistência via `save_settings`/`apply_settings` preservando chaves desconhecidas; 33 testes ok, 0 warnings |
| 14 | 2026-12-24 | Seleção automática do backend de captura de tela (Portal/PipeWire em Wayland; fallback x11grab em X11) | `src/engine.rs`, `src/capture.rs`, `sidecar/capture-helper.py`, `src/main.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | `captureBackend` em `liveSettings` (`auto` padrão, `portal`, `x11`) preservando chaves desconhecidas; `resolve_capture_backend` usa `XDG_SESSION_TYPE`/`WAYLAND_DISPLAY` (auto → Portal em Wayland, X11 em X11); combo em Configurações Live → Resolução → “Captura de Tela (Avançado)” com aviso quando `x11` é forçado em Wayland; auxiliar ganhou `EngineStream` (`engine_start`/`engine_stop`/`engine_pause`) com portal ScreenCast + PipeWire + GStreamer (NVENC com fallback x264/x265, áudio `pulsesrc @DEFAULT_MONITOR@`, MP4/FLV/MPEG-TS e SRT), e o Rust encaminha eventos `engine-*` via `CaptureHub::take_engine_events`; gravação e live usam o mesmo `captureBackend`; falhas do portal têm tratamento próprio (cancelamento sem retry, falha síncrona sem retry, falha assíncrona com reconexão); 37 testes ok, 0 warnings; helper testSource validado (MP4 com pausa/retoma e SRT loopback NVENC+AAC), Portal disponível (v5, monitor/janela) detetado |
| 15 | 2026-12-24 | Fonte de captura ajustada sem recorte ao inserir; captura real de câmeras V4L2 (Camcore Virtual Cam `/dev/video10`); aviso ao fechar com câmera virtual ativa | `sidecar/capture-helper.py`, `src/capture.rs`, `src/main.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | `fit_source_rect` normaliza a proporção pela do palco 16:9 com `fill=1.0`, pelo que a fonte entra já ajustada sem recorte superior/inferior (ex.: retrato 720×1280 fica com altura cheia e barras laterais); `on_acquire_done` preserva `Kind::Camera`, rótulo “Câmera ao vivo” e atualiza o objeto alvo via `start_acquire` público; `draw_object` desenha câmera com `capture::draw_surface` quando há frames; auxiliar ganhou `CameraStream` (`v4l2src` → `videoconvert` → `videoscale add-borders` → `jpegenc` → `appsink`, pump latest-frame, geração/tune/profile/release e `capture-source-lost`), comando `acquire` para `captureType=camera` e lista/estado `cameras`; PortalStream guarda `size` do Start para perfis proporcionais; correção de duplo `fit_profile` na câmera (720 passava a 718); antes de fechar, `should_warn_before_close` deteta processo `camcore` ou captura de câmera ativa e abre diálogo “Fechar Livecore Studio?” pedindo para fechar a câmera virtual primeiro (Cancelar / Fechar mesmo assim); teste real com `camcore-client` ativo capturou 22 frames JPEG 404×720 de `/dev/video10`; 39 testes ok, 0 warnings |
| 16 | 2026-12-24 | Autosave/restauro da cena e reconexão automática da última câmera (Camcore) quando o dispositivo aparece; fecho ordenado do auxiliar | `src/main.rs`, `src/capture.rs`, `sidecar/capture-helper.py`, `TUTORIAL-IMPLEMENTACAO-IA.md` | Cena gravada automaticamente em `~/.config/livecore-studio/scene.json` (`0600`, atómico) 700 ms após mudanças e ao fechar, preservando camadas, geometria, visibilidade, `mask/frame`, filtros ativos, `LayerFxState`, `source` e metadados `captureDevice`/`captureName`; ao abrir, `load_saved_scene` restaura tudo (ou cria “Webcam Principal” se não existir ficheiro) e faz `rebuild_layers`/`publish_layer_fx`; `SceneObject` ganhou `capture_device`/`capture_name`; camadas de câmera guardadas mostram “Aguardando câmera · <nome> (<dev>)”; watcher `poll_camera_reconnect` (900 ms) verifica `v4l2-ctl --get-fmt-video` (deteta v4l2loopback só-saída sem produtor), resolve o dispositivo por caminho ou nome/cartão (suporta mudança de `/dev/videoN`) e chama `acquire_with_mode(..., auto_reconnect=true)`; reconexão preserva nome/posição/tamanho/undo, falhas são silenciosas com retry ~1.6–1.8 s, e `capture-source-lost` de câmera mantém a camada em espera sem diálogo; `Pending::Acquire`/`HubEvent::AcquireDone` transportam `auto_reconnect`; `capture_pending` evita pedidos duplicados; auxiliar limpa cliente/stream órfão quando `reconline` falha e `CameraStream` deteta dispositivo sem transmissão ativa; `CaptureHub::shutdown` espera até 900 ms pelo fim ordenado do auxiliar (paragem dos pipelines de câmera e fecho de `/dev/video10`) antes de o matar; teste real em config isolada: cena restaurada com camada “Cam Teste” e geometria preservada, câmera aberta com Camcore ativo, camcore fechado → placeholder “Aguardando câmera” → Camcore reaberto → captura volta sozinha (fonte muda para “Câmera ao vivo · 404×720 · 30 fps”) sem diálogo e sem prender o Camcore; 41 testes ok, 0 warnings |
| 17 | 2026-12-24 | Motor de live/gravação passa a codificar a CENA COMPOSTA configurada (janela CS2 + webcam virtual Camcore sobreposta), sem abrir Portal ScreenCast da tela inteira ao iniciar a live | `src/main.rs`, `src/engine.rs`, `src/capture.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | Novo caminho `EngineJob::Scene`: `start_record`/`start_stream` (fora do modo legacy `LIVECORE_TEST_SOURCE`) já não chamam `engine_start` do auxiliar nem `x11grab`/Portal; `render_scene_output` renderiza a cena num `cairo::ImageSurface` offscreen (`Format::Rgb24` = BGRX) sem seleção/hover/alças, preservando fundo, ordem das camadas, geometria, `CaptureSurface` de janela/câmera e texto; timer GTK 4 ms `engine::tick_scene` gera frames ao ritmo de `fps` (cache partilhado quando gravação e live têm o mesmo tamanho) e envia por `SyncSender` limitado para thread escritora que alimenta `ffmpeg -f rawvideo -pix_fmt bgr0 -video_size WxH -framerate FPS -i pipe:0` + áudio `pulse @DEFAULT_MONITOR@`/`anullsrc`; `scene_record_spec` reutiliza `record_encoder_args` (NVENC/HEVC/H.264 com fallback software) e MP4 fragmentado; `scene_live_spec` reutiliza `live_encoder_args` e resolve RTMP/RTMPS→FLV e SRT→MPEG-TS; paragem fecha o canal (EOF) e envia `SIGINT` ao FFmpeg porque o áudio do monitor é fonte viva e sozinho manteria o processo aberto (depois espera/join do escritor); pausa/retoma via `SIGSTOP`/`SIGCONT` e tick ignora trabalho pausado; fallback de encoder recria o `SceneJob` com o mesmo tamanho/fps; `CaptureBinding` deixou de guardar `source_w`/`source_h` não usados; 3 testes novos: composição janela vermelha + câmera azul sobreposta por cima, argumentos de gravação com `rawvideo/bgr0/pipe:0` sem `x11grab`/`pipewiresrc`, e live FLV/MPEG-TS/SRT; validação manual com pipe real: MP4 HEVC NVENC+AAC 640×360 com pixéis vermelho/azul corretos e loopback SRT recebendo H.264+AAC; 44 testes ok, 0 warnings; smoke headless ok |
| 18 | 2026-12-24 | Áudio do microfone misturado com o áudio do jogo na gravação e na live | `src/engine.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | O motor só capturava `@DEFAULT_MONITOR@` (áudio do sistema); agora `audio_plan` adiciona a entrada do microfone e mistura os dois sinais em estéreo 48 kHz com `amix=inputs=2:normalize=0` + `alimiter=limit=0.95:level=disabled` (sem normalizar/baixar o jogo); `AudioRoute::from_settings` usa `micDeviceId` quando definido ou, em Automático, o dispositivo escolhido no painel de Áudio (`audioConfig.selectedDeviceId`), além de `desktopDeviceId`; `resolve_mic_input` cai para o microfone padrão do sistema se um id Pulse guardado já não existir e suporta ids ALSA (`plughw:`/`hw:`); roteamento aplicado a `scene_record_spec`/`scene_live_spec`, `build_record_args`/`build_live_args` e ao modo legacy; 3 testes novos (`audio_plan` mistura desktop+mic com `[aout]`, resolução de dispositivo padrão/ALSA/Pulse obsoleto, rota automática segue painel de Áudio); validação real com pipe rawvideo + dois inputs Pulse (`@DEFAULT_MONITOR@` + microfone padrão) produzindo MP4 H.264+AAC estéreo 48 kHz; 47 testes ok, 0 warnings |
| 19 | 2026-12-24 | Faders e Som/Mudo do Mixer (Mic/Aux, Desktop e Master) controlam o volume enviado para live/gravação em tempo real | `src/engine.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | As entradas Pulse do FFmpeg passaram a ser nomeadas (`-name LivecoreStudio -stream_name LivecoreDesktop/LivecoreMic`); `sync_output_faders` (chamado pelo timer de cena 4 ms) lê `audio_engine.volume`/`is_muted` dos canais 0/1/2, calcula ganhos lineares independentes (mic × master, desktop × master) e aplica-os aos source-outputs Pulse via `pactl set-source-output-volume`; `set_pulse_stream_volume` converte o fader linear para a curva cúbica do PipeWire/Pulse (`g^(1/3)`), `SCENE_JOB_GEN` força redescoberta dos streams em cada arranque/fallback e a leitura de `pactl` usa `LC_ALL=C` para funcionar em sistema localizado; throttling de ~60 ms e atualização apenas quando os valores mudam; o botão Monitorar continua a afetar só a escuta local; 2 testes novos (conversão cúbica e nomes dos streams); validação real com sink nulo: 79% nativo ≈ fader 50% (RMS 0,0308 vs 0,0625 em 100%, razão ~0,49); 50 testes ok, 0 warnings |
| 20 | 2026-12-24 | Corrige atraso de ~4–5 s do áudio (mic + desktop) em relação ao vídeo na live, causado por frames descartados no pipe rawvideo | `src/engine.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | O áudio `pulse` é carimbado com relógio real (`wallclock=1`), mas o vídeo `rawvideo` era carimbado por contagem de frames (`n/fps`); quando a UI/pipe descarta frames (carga de CPU, renderização 1080p60, backpressure), a timeline do vídeo abranda e o áudio fica progressivamente atrasado (4–5 s em ~20 s; a gravação mantém-se em sincronia porque o ficheiro não cria backpressure). `scene_live_spec` passa a usar `-use_wallclock_as_timestamps 1` na entrada `rawvideo` (mesmo relógio real do áudio) e `-fps_mode cfr` na saída (repete o último frame nos intervalos em falta, mantendo 60 fps constantes sem alterar a duração real); `scene_record_spec` mantém timestamps por frame para preservar pausa/retoma contínuos; testes de `scene_record_spec`/`scene_live_spec` atualizados; 50 testes ok, 0 warnings; validado com pipe real a 30 fps de entrada com `-framerate 60`: antes vídeo terminava em 3,0 s vs áudio 6,3 s; depois vídeo CFR 360 frames até 6,0 s vs áudio 6,3 s (NVENC baseline/ull) |
| 21 | 2026-12-24 | Todos os sliders de áudio e vídeo passam a ajustar-se a valores padrão da indústria (sem valores quebrados como 131 kbps ou 10226 kbps) | `src/main.rs`, `src/capture.rs`, `src/engine.rs`, `src/audio_ui.rs`, `src/audio.rs`, `src/fx_ui.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | Listas discretas em `main.rs`: `VIDEO_BITRATE_OPTIONS` (1000..25000 em degraus de 1000, inclui 2000/4000/6000/8000/10000), `AUDIO_BITRATE_OPTIONS` (32/64/96/128/160/192/256/320), `LIVE_AUDIO_BITRATE_OPTIONS` (até 512 Opus), `AUDIO_SAMPLE_RATE_OPTIONS` (8000..192000), `FPS_VALUES` (15/24/25/30/50/60), `RECONNECT_DELAY_OPTIONS`, `RECONNECT_ATTEMPTS_OPTIONS`, `GOP_SECONDS_OPTIONS`, `STREAM_DELAY_OPTIONS`, `CQ_CRF_OPTIONS`, `JPEG_QUALITY_OPTIONS`; helpers `option_index`/`option_value`/`snap_option`/`option_spin_button`/`live_option_slider`; GtkScale guarda o índice do preset e mostra o valor real (rótulo no live/gravação, SpinButton no capture/áudio); `LiveSettings`/`RecordSettings`/`CaptureSettings`/`AudioSettings::normalize` e `from_root` aproximam valores antigos ao preset mais próximo (ex.: 10226→10000, 131→128), `engine.rs` usa os mesmos snaps nos argumentos FFmpeg/Portal (áudio passa a aceitar 32 kbps; vídeo 1000..25000); parâmetros de FX de áudio (`audio::sanitize_param` usado por `set_param`/normalize) e de vídeo (`fx_ui::clamp_param`/`sanitize_state`) passam a arredondar à grelha de passos do respectivo `ParamSpec`/`FxParamDef` (ex.: ganho 0,5 dB, raio 0,1 px), preservando cores/LUT; perfil de captura “Qualidade” JPEG 88→90; 52 testes ok (2 novos: snapping de sliders e `sanitize_param`), 0 warnings |
| 22 | 2026-12-24 | Guias magnéticas no canvas (alinhamento vertical/horizontal com a cena e entre objetos) e indicador visual para objetos arrastados fora da resolução | `src/main.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | `align_axis` calcula o snap (limite `GUIDE_SNAP_PX = 7 px` de tela, convertido para fração do palco com o zoom) entre início/centro/fim da caixa da seleção e os alvos: bordas/centro do palco (0, 0.5, 1) mais bordas/centros dos demais objetos visíveis; `move_objects` aplica o snap em X e Y, guarda as guias em `AppState.guide_x`/`guide_y`, que são limpas ao soltar (`set_objects_dragging(false)`); `draw_guides` desenha linhas finas (1 px compensado pelo zoom) na cor de destaque escolhida pelo usuário (`AppState.accent`); o clamp `0..1-MIN_OBJ_SIZE` foi removido de `move_objects`, permitindo arrastar objetos para fora do palco (o render de gravação/live continua a recortar pela resolução); `draw_out_of_stage_tint` cobre a porção de cada objeto fora de `0..w × 0..h` com a cor de destaque a 30% de opacidade; 53 testes ok (1 novo: `magnetic_guides_snap_to_stage_and_other_objects`), 0 warnings |
| 23 | 2026-12-24 | Corrige congelamento (UI “fechar ou esperar”, CPU alta e enxurrada de avisos `GTK_IS_WIDGET`) ao editar texto no canvas/camadas e voltar a focar outro texto ou camada | `src/main.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | Causa: `finish_canvas_edit` chamava `overlay.remove_overlay(&edit.entry)` enquanto o foco estava no `GtkText` interno do `GtkEntry`; o GTK mantinha um ponteiro de foco pendente e o `grab_focus` seguinte (edição no cartão de camada) entrava em ciclo infinito de `gtk_widget_unset_state_flags`/`set_focus_child`/`get_parent`. Novo `clear_focus_if_inside(widget)` verifica o foco da `gtk::Window` (`focus == widget` ou descendente) e chama `set_focus(None::<&gtk::Widget>)`; aplicado antes de `remove_overlay` em `finish_canvas_edit` e antes de `entry.set_visible(false)` no fecho da edição do cartão de camada. Reprodução isolada via XTest (duplo clique no texto → escrever → Return → duplo clique no título da camada) passou de 269k+ avisos GTK/congelamento para 0 criticals e UI responsiva; 53 testes ok, 0 warnings |
| 24 | 2026-12-24 | Seletor de fontes: lista “Tela inteira / Monitor N” no modo sem portal e miniaturas ao vivo espelhadas por baixo de cada opção (clicáveis no nome ou na miniatura) | `src/capture.rs`, `src/style.css`, `sidecar/capture-helper.py`, `TUTORIAL-IMPLEMENTACAO-IA.md` | `non_portal_monitor_choices` converte `monitors` em cartões `captureType=crop` + `monitorId` + `previewStreamId=monitor:<conector>` (modo portal mantém os cartões “seletor do sistema”); `sources` do auxiliar passa a respeitar `LIVECORE_CAPTURE_PORTAL=0` tal como `acquire`; `request_sources` pede `preview:true`, o auxiliar inicia previews `PREVIEW_PROFILE` (640×360@8fps, JPEG 70) e `preview_stop` encerra ao fechar; `CaptureHub.preview_streams` protege esses frames do `retain_streams`; `source_choice_dialog` monta grelha 2 colunas de botões/cartões com título (2 linhas, ellipsis) e `DrawingArea` 16:9 que desenha o frame JPEG decodificado (`ImageSurface`) a cada ~66 ms, reutilizando a `CaptureSurface` da camada quando o stream já está capturado; `preview_spec_for_card` calcula o recorte fracionário da janela dentro do quadro do monitor (incluindo monitores com origem negativa) e usa o quadro inteiro para monitores/streams `x11:`; cartões do portal mostram placeholder “Seletor do sistema”; fechar/cancelar limpa `preview_streams` e envia `preview_stop`; CSS `.source-card`/`.source-thumb`; 55 testes ok (2 novos: `capture_non_portal_lists_monitors_as_full_screen_choices`, `capture_preview_spec_crops_windows_inside_monitor_frames`), 0 warnings; validado em sessão isolada com miniaturas reais de monitor + janelas e clique na miniatura fechando o diálogo e iniciando a captura; smoke headless ok |
| 25 | 2026-12-24 | Abrir diretamente o seletor nativo do GNOME ao clicar em “Janela”/“Alterar Fonte” no modo portal, sem diálogo intermédio de cartões | `src/capture.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | Novo `portal_picker_card` escolhe o cartão do picker do sistema (prefere `helper:portal:unified`, depois monitor/janela ou qualquer cartão `captureType=portal`); em `show_sources_chooser`, quando `selectorMode == "xdg-desktop-portal"`, chama `start_acquire` imediatamente com esse cartão em vez de montar `source_choice_dialog`; o auxiliar abre o ScreenCast do portal com `types=3` (monitor+janela) e aguarda a escolha no diálogo nativo, sem janela do Livecore pelo meio; cancelar no picker é silencioso (sem criar camada); no modo sem portal o diálogo próprio com miniaturas ao vivo continua igual; 56 testes ok (1 novo: `capture_portal_picker_card_prefers_unified_for_direct_open`), 0 warnings; validado em sessão isolada com portal disponível: clique em “Janela” não criou nenhuma janela “Selecionar Janela ou Tela” do app e o auxiliar registou `awaiting-selection` com `types=3`; smoke headless ok |
| 26 | 2026-12-24 | Corrige áudio adiantado ~0,5 s em relação ao vídeo na live/gravação (latência da captura/render da cena) | `sidecar/capture-helper.py`, `src/capture.rs`, `src/engine.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | Cada frame de captura passa a transportar `ts` de origem em epoch ms, calculado em `frame_ts_ms` a partir do `PTS` do buffer GStreamer + `base_time` do pipeline (latência real pipewiresrc→videorate→videoconvert→videoscale→jpegenc→appsink), propagado pelo protocolo do auxiliar → `RawFrame`/`DecodedFrame` → `CaptureSurface.captured_at_ms`; `CaptureSurface` passa a partilhar pixels BGRX imutáveis por `Arc<Vec<u8>>` (sem recriar/copiar o buffer para pré-visualização e render); `estimate_latency_from_parts`/`current_scene_latency_ms` medem a idade média dos quadros das camadas de captura visíveis e `audio_plan_with_delay` insere `adelay=<latência>:all=1` no áudio de `scene_live_spec`/`scene_record_spec` (clamp 1500 ms, filtro `amix`+`alimixer` ou `-af` sem mic), atrasando o áudio para alinhar com o vídeo; teste novo `audio_plan_delays_audio_to_compensate_capture_latency` e validação sintética com flash/beep: `adelay=500` produziu beep ~0,455 s depois do flash (antes ficava ~0,045 s adiantado) |
| 27 | 2026-12-24 | Elimina congelamentos da UI e o botão Live preso/difícil de clicar; garante encerramento da live Restream sem terminal | `src/engine.rs`, `src/main.rs`, `src/capture.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | O render 1080p60 saiu da thread GTK: `SceneJob` passa a ter thread `lc-scene-render` dedicada que compõe `SceneRenderSnapshot` (objetos + `Arc` de pixels, `Send`/`Clone` barato) ao ritmo de `fps` e alimenta a thread escritora do pipe; `tick_scene` (timer 16 ms em vez de 4 ms) apenas publica o instantâneo e mede a latência, sem desenhar no laço GTK; `start_stream` em modo cena valida a URL e arranca o probe NVENC/Pulse + FFmpeg em thread de fundo (`PendingStreamStart` com `cancel`), instalado no ciclo de 16 ms, e `start_live` alterna o botão para “Encerrar Live” imediatamente (proteção contra cliques duplicados); `stop_live` usa `stop_streamer_async` (retira o trabalho e termina o FFmpeg/threads em segundo plano, cancelando arranques pendentes) e o encerramento robusto em `stop_scene_job`/`stop_ffmpeg_job` envia `SIGINT`, espera curta (1,2 s live / 5 s gravação), depois `SIGTERM` e `SIGKILL` + join das threads, evitando ficar preso em RTMP/Restream; scan de faders `pactl` na UI passou de 25 ms para 150 ms; `stop_streamer_raw`/`shutdown` cancelam arranques pendentes; testes atualizados, 57 testes ok, 0 warnings, smoke headless exit 124 com stderr 0 bytes |
| 28 | 2026-12-24 | Janela inicial “Nova Sessão” com modelos Horizontal/Vertical e suporte a cenas/canvas verticais 9:16 | `src/main.rs`, `src/capture.rs`, `src/engine.rs`, `src/style.css`, `TUTORIAL-IMPLEMENTACAO-IA.md` | Novo modal não bloqueante “Nova Sessão” (`open_new_session_window`, `force_open` para o menu) aberto automaticamente no arranque quando `welcome_tpl` (`showWelcomeTemplates`) está ativo e reaberto por `Templates → Modelos Iniciais (Horizontal / Vertical)`; cartões clicáveis Horizontal (16:9) e Vertical (9:16) com miniaturas desenhadas em Cairo (`draw_template_thumb`) sincronizados com o campo de resolução; configuração básica com resolução da cena (`1920x1080`, `2560x1440`, `1280x720`, `3840x2160`, `1080x1920`, `720x1280`), bitrate (snap para `VIDEO_BITRATE_OPTIONS`) e prévia de captura (`CAPTURE_RESOLUTIONS`), checkbox “Não exibir novamente na inicialização (reative via menu de opções - Template)” persistido em `showWelcomeTemplates`, e botões Cancelar/Confirmar; Confirmar guarda `settings.json`, aplica definições, reposiciona/redimensiona as camadas Janela (fundo) e Câmera (topo no vertical / canto inferior no horizontal) via `apply_scene_template`, grava `scene.json` e ajusta a vista; `apply_settings` atualiza a proporção do `AspectFrame` do palco (`stage_frame`, `canvas_aspect`, `update_stage_aspect`) e `fit_source_rect_for_aspect` adapta a inserção de fontes à proporção horizontal/vertical; `scene_record_spec` com `scale=native` passa a usar o canvas da cena (não o tamanho do monitor), permitindo gravação vertical 1080×1920; opções de canvas do painel Live incluem 1080×1920 e 720×1280; 3 testes novos (proporção/canvas vertical, `fit_source_rect` vertical, live/gravação vertical 9:16), 60 testes ok, 0 warnings, smoke headless exit 124 com stderr 0 bytes |
| 29 | 2026-12-25 | Corrige latência automática A/V (PTS absoluto vs relativo) e adiciona ajustes manuais de atraso de áudio/vídeo no painel de Áudio | `sidecar/capture-helper.py`, `src/engine.rs`, `src/main.rs`, `src/audio_ui.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | `frame_ts_ms` passa a aceitar PTS absoluto (`CLOCK_MONOTONIC`, típico de `v4l2src`/`pipewiresrc` sem `do-timestamp`) e PTS relativo (`base_time + PTS`), escolhendo a latência plausível em `[-100 ms, 5 s]` e usando fallback para o instante atual apenas se inválido; `AudioSettings` ganha `av_sync_audio_ms`/`av_sync_video_ms` (JSON `avSyncAudioMs`/`avSyncVideoMs`, clamp ±2000 ms, chaves desconhecidas preservadas); `AvSync`/`compute_av_sync` combinam latência automática (`current_scene_latency_ms`) com os ajustes (`net = auto + áudio − vídeo`): positivo aplica `adelay` ao áudio, negativo atrasa o vídeo via filtro `fps+setpts=PTS+.../TB` (sem o `-fps_mode cfr` de saída que anularia o deslocamento em FLV/RTMP); aba Dispositivos → “Sincronização Áudio/Vídeo” com dois SpinButtons (duplo clique repõe 0 ms) e linha no resumo; ajustes aplicados no próximo arranque de live/gravação; testes de `compute_av_sync`, `scene_record_spec`/`scene_live_spec` com atraso de vídeo e roundtrip/normalização de settings; 66 testes ok, 0 warnings |
| 30 | 2026-12-25 | Corrige atraso progressivo do som na gravação causado por frames descartados (timeline de vídeo encurtada) | `src/engine.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | O renderizador da cena descarta frames quando o ritmo real não é cumprido (`try_send` cheio/ticks falhados), mas a gravação usava `rawvideo` com timestamps por contagem (`n/fps`) e sem CFR: cada frame descartado encurtava a timeline do vídeo enquanto o áudio `pulse` seguia o relógio real, atrasando o som progressivamente; `scene_record_spec` passa a usar `-use_wallclock_as_timestamps 1` + `-fps_mode cfr` (igual à live), repetindo o último frame nos intervalos em falta sem alterar a duração real; com atraso manual de vídeo, o filtro `fps` interno + `setpts` mantém o preenchimento CFR e o deslocamento; teste de `scene_record_spec` atualizado; 66 testes ok, 0 warnings, build release sem avisos; teste sintético com 1/3 dos frames descartados durante 3 s manteve vídeo em 2,93 s vs áudio 3,02 s (com wallclock+CFR) em vez de encurtar para ~2,0 s |
| 31 | 2026-12-25 | Menu Ajuda funcional com Discord, YouTube, Contribuir (Nubank), Reportar, Atualizar e Sobre (README.md) | `src/main.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | O botão/ícone “Ajuda” da barra superior passa a abrir um popover com as seis opções do protótipo HTML; Discord (`discord.gg/yp6xeVXNv`), YouTube (`@unityimport`), Contribuir (Nubank) usam `open_url_external` (`xdg-open`) e mostram diálogo de erro se o navegador não abrir; Reportar e Atualizar apontam para `github.com/solmus`; “Sobre (README.md)” abre janela com o conteúdo do `README.md` (lido junto ao executável/projeto e com cópia embutida via `include_str!` como fallback); helpers `help_url`/`help_menu_items`/`readme_text`/`open_about_window`, rótulos PT/EN e teste `help_menu_links_match_documented_targets`; 67 testes ok, 0 warnings |
| 32 | 2026-12-25 | Medidores de áudio do mixer passam a reagir sempre à entrada de som, mesmo com “Monitorar” desligado; som só sai se o canal estiver monitorado | `src/main.rs`, `src/audio.rs`, `src/audio_ui.rs`, `TUTORIAL-IMPLEMENTACAO-IA.md` | A engine real (`parec`/`pacat`) passa a arrancar automaticamente ~320 ms após o arranque (silenciosa, com gates de monitoramento de Mic/Aux e Desktop fechados e Master aberto), mantendo os VU meters ativos sem enviar áudio às saídas; `ensure_audio_metering_engine`/`audio_backend_for_settings` centralizam o arranque; desligar “Monitorar” já não chama `engine.stop()` (apenas fecha o gate suave, pelo que os medidores continuam a subir); fechar a janela de Configuração de Áudio deixa de parar a engine real (só interrompe tom de teste, retomando a captura) e Confirmar reaplica os dispositivos escolhidos à captura em curso; texto de estado passa a “captura e medidores ativos”; teste de `audio::tests` reforçado para garantir pico/RMS nos canais de entrada com monitoramento desligado e saída Master muda; 67 testes ok, 0 warnings; build release sem avisos |
| 33 | 2026-12-25 | Menu de contexto encurtado: posicionamento em grelha de ícones 4×2 com prévia no palco; filtros de vídeo só em camadas de imagem/vídeo; efeitos de áudio no contexto de Mic/Aux, Desktop e Master | `src/main.rs`, `src/style.css`, `TUTORIAL-IMPLEMENTACAO-IA.md` | As 8 entradas “Posicionar: …” do menu de contexto de camadas passam a uma grelha compacta de 8 ícones minimalistas 4×2 (duas linhas horizontais) com tooltip; ao passar o mouse em cada ícone é desenhado no palco o retângulo de destino da camada com preenchimento de baixa opacidade na cor de destaque do tema e contorno, limpo ao sair/fechar o menu; `CtxItem::PositionGrid`, `layer_position_rect`, `set_layer_position_preview`/`clear_layer_position_preview` e `preview_rect` no `AppState`; os efeitos/filtros de vídeo do menu de contexto só aparecem para `Kind::Image` e `Kind::Video` (`shows_video_effects`), reduzindo a lista nas demais camadas; o botão direito sobre canais ligados à engine (Mic/Aux, Desktop, Master) mostra os efeitos de áudio disponíveis com estado ✓/• (clique ativa/desativa via `set_channel_fx_enabled` e sincroniza chips/medidor com `sync_audio_fx_controls`), ligação ao editor DSP e Duplicar/Excluir; testes novos para filtros por tipo de camada, efeitos por canal e retângulo da prévia de posição; 70 testes ok, 0 warnings, build release sem avisos |
| 34 | 2026-12-26 | **Economia de RAM do sistema**: pausa temporária automática do Rygel (servidor DLNA/UPnP do GNOME) enquanto o Livecore está aberto e proteção contra OOM killer antes de gravar/transmitir | `src/sysopt.rs` (novo), `src/main.rs`, `src/engine.rs`, `README.md`, `TUTORIAL-IMPLEMENTACAO-IA.md` | **Objetivo**: o Rygel é ativado por D-Bus e indexa todos os discos montados; em bibliotecas grandes ocupa vários GB (e spawna dezenas de `mx-extract`), levando o sistema ao OOM killer, que encerra o jogo em execução. Não é uma otimização de energia: é **economia de RAM**. `sysopt::pause_rygel_async()` corre numa thread de fundo (`lc-rygel-pause`) ao arrancar o app e é chamada de novo em `start_record`/`start_stream`; aplica `systemctl --user mask --runtime rygel.service` (máscara temporária em `/run/user/<uid>`, impede reativação por D-Bus/`Restart=`), `stop --no-block`, aguarda até 2 s e, se o processo continuar ativo (preso a indexar), envia `SIGKILL` ao cgroup do serviço (`kill --signal=SIGKILL --kill-whom=all`), aguarda o cgroup esvaziar até 1,5 s e conclui `stop` (evita os 90 s de `TimeoutStopUSec`). `restore_rygel_on_exit()` é chamada ao fechar a janela (`close_request`) e em `connect_shutdown`: remove a máscara `--runtime` e reinicia `rygel.service` apenas se estava ativo antes; em crash a máscara de runtime desaparece no logout/reboot (sem alterações permanentes, sem `sudo`). Opt-out: `LIVECORE_KEEP_RYGEL=1` no ambiente desativa tudo. Escopo mínimo: só a unidade de utilizador `rygel.service`, sem afetar Livecore/GNOME Shell/sistema. **Proteção de memória**: `engine::ensure_enough_memory()` lê `MemAvailable` de `/proc/meminfo` e recusa iniciar gravação/transmissão se `< 2048 MB`, com aviso PT/EN orientando fechar aplicativos pesados (inclui explicitamente servidor DLNA/Rygel). Testes novos: `sysopt::tests::detects_persistent_and_runtime_masks` e `engine::tests::mem_available_parsing_reads_proc_meminfo`; `cargo build --release --offline` sem warnings, `cargo test --release --offline` **74 testes ok**, smoke headless sem stderr |
| — | — | (próximo passo) | — | adicionar aqui |

---

## 18. Prompt-modelo para continuar noutra IA

> “Lê `TUTORIAL-IMPLEMENTACAO-IA.md` e os ficheiros indicados. Mantém as regras
> de ouro (RT-safe, offline, zero warnings, `.lc-root` no conteúdo, tema via
> variáveis CSS, preservar settings desconhecidos, sem ciclos Rc/loops de
> sinais). Implementa a nova tarefa seguindo os padrões das etapas existentes,
> valida com `cargo build --release --offline`, `cargo test --release --offline`
> e smoke headless, e no fim atualiza a secção ‘Registo de Passos’ deste
> tutorial e resume os ficheiros alterados e como testar.”

*Última atualização: 2026-12-26 — 74 testes; build release sem warnings. A V1.5 traz: motor DSP de áudio real; janela de Configuração de Áudio, captura, live e gravação; captura via XDG Portal/PipeWire, X11/V4L2 e câmeras virtuais com reconexão; gravação/live da cena composta com FFmpeg + NVENC/VA-API/x264, áudio microfone+desktop, faders do Mixer em tempo real e sincronização A/V; correções de latência/atraso progressivo, UI, foco e encerramento assíncrono; guias magnéticas, recorte, zoom/pan, textos estilizados, filtros de vídeo e de áudio; e **economia de RAM com pausa temporária automática do Rygel (DLNA/UPnP) e guarda de `MemAvailable` (mínimo 2048 MB) antes de gravar/transmitir**.*
