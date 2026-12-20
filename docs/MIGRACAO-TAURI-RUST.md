# Migração Livecore Studio V1.1 → V1.2 (Tauri + Rust/FFmpeg)

Documento de arquitetura e execução da migração. O V1.1 (`../livecore_studio_V1.1`, Electron/Chromium)
foi mantido intacto como referência; todo o trabalho novo está em `livecore_studio_V1.2/`.

## 1. Objetivo

Sair do runtime Electron/Chromium (≈ 2 GB de RAM em uso) para:

- **Casca leve**: Tauri 2 + WebKitGTK exibindo a UI atual (`ui/index.html`, praticamente a mesma do V1.1).
- **Motor nativo em Rust + FFmpeg**: captura, composição do quadro, mixagem de áudio, relógio de
  saída 60 fps CFR e codificação H.264/AAC → MP4/FLV/TS, tudo fora do WebView.
- **Meta prática de memória**: RSS total da árvore do app bem abaixo de 2 GB e estável com a janela aberta.

O que **não** mudou: o contrato `window.livecoreAPI` usado pela UI e os caminhos de configuração
(`~/.config/livecore-studio/settings.json`, `audio-presets.json`).

## 2. Antes × depois

| Camada | V1.1 (Electron) | V1.2 (Tauri + Rust) |
|---|---|---|
| Janela | `BrowserWindow` / `electron/main.js` (1.107 linhas) | Tauri 2 (`src-tauri/src/lib.rs`, `cmd.rs`) |
| Ponte UI ↔ backend | 25 `ipcMain.handle` + 4 `ipcMain.on` + `preload.js` (39 `ipcRenderer`) | `ui/livecore-tauri-shim.js` sobre `invoke`/`listen` (`withGlobalTauri: true`) |
| UI | `index.html` (10.656 linhas) | `ui/index.html` (mesmo arquivo; diff mínimo: 2 `<script>` e 2 pontos de captura) |
| Motor de saída | Canvas 2D + `requestAnimationFrame` + `captureStream` + `MediaRecorder` (WebM) + `AudioContext`/`AudioWorklet` no renderer | `src-tauri/src/compose` (tiny-skia + fontdue) + `src-tauri/src/engine` (relógio absoluto de 60 Hz, FFmpeg filho) |
| Áudio | Web Audio no renderer | `src-tauri/src/audio` (`parec` → anéis de 1 s → mix/ganho/DSP a cada 20 ms → PCM s16le 48 kHz estéreo) |
| Captura de tela/janela | `getDisplayMedia` + `sidecar/capture-helper.py` via `child_process` | `src-tauri/src/capture` gerencia `sidecar/capture-helper.py` (XDG Desktop Portal ScreenCast + PipeWire/GStreamer, com fallback Mutter/X11), slots *latest-frame-wins*; preview JPEG por pull; `restore_token` persistido em `portal-screencast.json` |
| Webcam | `getUserMedia` | V4L2 nativo (`v4l`, `capture/v4l2.rs`); no WebView a UI recebe um placeholder em canvas (`getUserMedia` compat) |
| Codificação/saída | `MediaRecorder` (WebM VP8/VP9/Opus) | FFmpeg do sistema como processo filho: `rawvideo rgba` em `stdin` + `s16le` 48 kHz estéreo em `pipe:3` → probe automático NVENC/VA-API com fallback `libx264` + `aac` → MP4 (record) / FLV-RTMP / MPEG-TS-SRT (live) |
| Preview da captura | canvas no renderer | evento `capture-frame-meta` + `invoke('capture_frame', {stream})` (pull com coalescência, throttle `LIVECORE_UI_PREVIEW_FPS`, padrão 12) |

O inventário completo de APIs Electron/Chromium do V1.1 está em
[`INVENTARIO-DEPENDENCIAS-ELECTRON.md`](INVENTARIO-DEPENDENCIAS-ELECTRON.md) (gerado por
`scripts/audit-electron-deps.sh`).

## 3. Estrutura de pastas (V1.2)

```
livecore_studio_V1.2/
├── README.md
├── LICENSE
├── docs/
│   ├── MIGRACAO-TAURI-RUST.md          # este documento
│   ├── INVENTARIO-DEPENDENCIAS-ELECTRON.md
│   └── RELATORIO-FINAL.md              # o que foi compilado/verificado × pendente
├── scripts/
│   ├── audit-electron-deps.sh          # inventário somente-leitura do V1.1
│   ├── setup-local-build-env.sh        # Rust + sysroot WebKitGTK sem sudo (reproduz o ambiente)
│   ├── measure-rss.sh                  # RSS da árvore + checagem de Chromium/Electron
│   └── verify-migration.sh             # verificação E2E completa (seções 1–6)
├── sidecar/
│   └── capture-helper.py               # auxiliar Python (Mutter ScreenCast/Portal) — reutilizado do V1.1
├── ui/                                 # frontend leve embutido no binário Tauri (frontendDist)
│   ├── index.html                      # UI do V1.1 com patch mínimo
│   ├── livecore-tauri-shim.js          # window.livecoreAPI sobre Tauri (invoke/listen, pull de preview)
│   ├── livecore-tauri-engine.js        # controle do motor (substitui livecore-engine.js) + piloto E2E
│   ├── preview.html                    # janela de prévia Tauri (fase 2)
│   ├── logo.svg / logo.png / assets/
└── src-tauri/
    ├── Cargo.toml / Cargo.lock
    ├── tauri.conf.json                 # productName, janela main, frontendDist="../ui", bundle deb
    ├── capabilities/default.json       # core:default, dialog:default, opener:default
    ├── build.rs / icons/ / gen/
    └── src/
        ├── main.rs                     # chama livecore_studio_lib::run()
        ├── lib.rs                      # plugins, AppState, 28 comandos, shutdown em Destroyed/Exit
        ├── cmd.rs                      # comandos Tauri (espelham window.livecoreAPI) + e2e_config()
        ├── util.rs                     # caminhos XDG, relógio local, log de diagnóstico
        ├── settings.rs                 # settings.json / audio-presets.json
        ├── capture/
        │   ├── mod.rs                  # CaptureHub: helper Python, slots latest-frame-wins, preview pull
        │   └── v4l2.rs                 # câmeras V4L2 nativas (captura + enumeração)
        ├── audio/mod.rs                # AudioHub: parec (mic/desktop), anéis 1 s, mix 20 ms, VU, sintético
        ├── compose/mod.rs              # compositor tiny-skia + fontdue (bg, texto, imagem, placeholder, captura)
        └── engine/mod.rs               # EngineManager, sessões record/live, relógio 60 Hz CFR, Encoder FFmpeg
```

## 4. Percorrendo o fluxo de um quadro de saída

1. **Cena** (`engineUpdateScene`): a UI envia a cena serializada (`livecore-tauri-engine.js`:
   `captureKey`, `mediaDataUrl` de blobs, `audio` config, `waveformPeaks`). O backend guarda em
   `Arc<RwLock<Value>>`; mudanças valem no próximo quadro.
2. **Vídeo**: thread da sessão com **relógio absoluto de 60 Hz** (`frame_period()` = 16,667 ms).
   A cada tick compõe a cena RGBA em memória (tiny-skia/fontdue). Tick atrasado reenvia o último
   quadro (limite de catch-up 6) — mantém CFR sem acumular atraso. Pausa = quadro congelado + silêncio.
3. **Saída de áudio (monitoramento local)**: um misturador interno roda sempre a 50 Hz (blocos de
   20 ms): lê os anéis de mic/desktop (`parec @DEFAULT_SOURCE@` / `@DEFAULT_MONITOR@`), aplica
   ganhos/mute/mono, atualiza os VU meters, publica o mix no anel consumido pela thread de áudio da
   sessão e, com "Monitorar" ativo, envia o mix dos canais marcados (o Master precisa estar em
   "Monitorar") para `pacat --playback --device=<saída>` — saída padrão ou um sink real do
   PulseAudio/PipeWire (lista via `pactl`). No modo E2E `LIVECORE_E2E_AUDIO=synthetic` gera senoide 440 Hz + harmônico.
4. **FFmpeg filho**:
   ```
   ffmpeg -hide_banner -nostats -y
     -probesize 32 -analyzeduration 0 -f rawvideo -pix_fmt rgba -s WxH -r 60 -i pipe:0
     -probesize 32 -analyzeduration 0 -f s16le -ar 48000 -ac 2 -i pipe:3
     -map 0:v:0 -map 1:a:0 -c:v libx264 -preset veryfast -tune zerolatency -pix_fmt yuv420p -profile:v high
     -b:v Kk -minrate Kk -maxrate Kk -bufsize 2Kk -g 120 -keyint_min 60 -sc_threshold 0 -r 60 -fps_mode cfr
     -c:a aac -b:a 160k -ar 48000 -ac 2
     [record] -movflags +faststart -f mp4 ARQUIVO
     [live]   -f flv -flvflags no_duration_filesize -rtmp_live live URL   (ou -f mpegts para SRT)
   ```
   O pipe de áudio é um `pipe(2)` em que o pai mantém a ponta de escrita (`write_fd`) e o filho
   recebe a ponta de leitura em **fd 3** via `pre_exec(dup2(read_fd, 3))`. `FD_CLOEXEC` nos demais fds
   garante que os threads do app não vazem descritores para o FFmpeg.
5. **Live/reconexão**: o processo de leitura de stderr do FFmpeg detecta a saída do filho; em `live`
   o motor tenta reconectar até 3 vezes com espera de 2 s (abre novo FFmpeg para a mesma URL),
   incrementa `reconnects`, emite `engine-event` e registra `reconectado (tentativa N)`.
6. **Observabilidade**: a cada 1 s o motor emite `engine-event` `stats` com `fps`, `frames`,
   `lateTicks`, `composeAvgMs`, `writeAvgMs`, `writeMaxMs`, `kbps`, `reconnects`, `paused` e grava a
   linha `stats-<kind>` no log de diagnóstico (`LIVECORE_LOG`, padrão `~/.local/state/livecore-studio/livecore.log`).

### Decisões técnicas que resolveram problemas reais

- **Stall de ~4–8 s na abertura do FFmpeg**: com a sondagem padrão (`probesize` 5 MB / 5 s), o
  `avformat_find_stream_info` esperava segundos de áudio em tempo real no `pipe:3` antes de abrir a
  saída, e o `write_all` do vídeo bloqueava (resultado: ~28 fps e `lateTicks` alto). A correção foi
  `-probesize 32 -analyzeduration 0` nos dois pipes (o formato de entrada é conhecido: `rawvideo` e
  `s16le`), levando a gravação a ~60 fps com `lateTicks=0`.
- **Pipe de áudio invertido**: o filho precisa da ponta de leitura em fd 3 (o erro original era
  `Error during demuxing: Bad file descriptor` / ausência de trilha AAC).
- **`-thread_queue_size` não foi necessário** ao contrário do que se pensava; removido para manter o
  comando mínimo (o demux lê o áudio em blocos de 4096 bytes sem bloquear o vídeo).
- **Janela preta no WebKitGTK com NVIDIA** (inclusive ao maximizar): o renderer DMA-BUF/EGL falha no
  `libnvidia-eglcore.so`; `lib.rs` define `WEBKIT_DISABLE_DMABUF_RENDERER=1` no arranque (quando a
  variável não existe no ambiente), usando o caminho SHM estável para a UI. O pipeline de
  captura/gravação não passa pelo WebView e não é afetado.
- **Miniaturas ao vivo do diálogo Captura**: streams só de preview (monitores/janelas sem captura
  adquirida) não tinham `PreviewBuf`; `CaptureHub::on_helper_frame` agora cria o buffer sob demanda,
  emite `capture-frame-meta` (throttle de 12 fps) e `helper_preview_stop` descarta previews sem
  captura ativa.

## 5. Contrato com a UI (`window.livecoreAPI`)

`ui/livecore-tauri-shim.js` define a mesma superfície do `electron/preload.js`:

- `invoke(...)` equivalente: todos os métodos retornam Promises sobre `window.__TAURI__.core.invoke`.
- Eventos: `engine-event`, `audio-levels`, `preview-frame`, `capture-frame-meta`, `backend-ready`
  via `window.__TAURI__.event.listen`.
- `navigator.mediaDevices.getUserMedia` é substituído por um placeholder em canvas para compatibilidade,
  mas a UI de câmera usa `livecoreAPI.createWebcamStream` (canvas alimentado pelos JPEGs V4L2 de
  `webcam_preview_frame`), pois o WebKitGTK restaura o `getUserMedia` nativo; `getCamInfo(devId)` resolve
  `captureKey` `webcam:/dev/videoN`.
- Preview de captura por **pull**: o backend avisa `capture-frame-meta`; o shim puxa
  `invoke('capture_frame', {stream})` com coalescência e limite de `LIVECORE_UI_PREVIEW_FPS` (12).
  A saída nunca depende desse caminho — se o WebKitGTK engasgar em QHD/60, só o preview é afetado.

`ui/livecore-tauri-engine.js` substitui `livecore-engine.js` no papel de **controle** (iniciar/parar/
pausar, serializar cena, VU, UI), sem Canvas de saída, sem `captureStream` e sem `MediaRecorder`.

`ui/index.html` difere do V1.1 em:
1. `<script src="livecore-tauri-shim.js"></script>` antes dos demais scripts;
2. troca de `livecore-engine.js` por `livecore-tauri-engine.js`;
3. `captureStreamId`/`captureDeviceId` em `existingItem`/`newItem`;
4. `getLiveStreamBinding(itemId)` exposto em `window.__livecore`;
5. remoção de uma duplicata da chave `deviceId` em `selObj`.

O lote final pós-migração ampliou `index.html` (menus de contexto do mixer, limite de zoom com
recolhimento de FX/roteadores, drop livre no painel de camadas, atalhos `F2`/`DEL`/`SHIFT+DEL`,
semáforo do tema claro e editor/estilo de texto), `livecore-tauri-engine.js` (`textStyle` no payload
da cena) e `src-tauri/src/compose/mod.rs` (renderização nativa de texto estilizado) — ver §8.

## 6. Build

### Ambiente local sem sudo

`cargo`/`rustc` não estavam no PATH e os pacotes `-dev` do WebKitGTK não estavam instalados.
`scripts/setup-local-build-env.sh` reproduz o que foi feito à mão:

- rustup em `~/.cargo`/`~/.rustup` (stable, perfil mínimo);
- `apt-get download` das dependências recursivas de `libwebkit2gtk-4.1-dev`, `libgtk-3-dev`,
  `libxdo-dev`, `librsvg2-dev`, `libssl-dev`, `libsoup-3.0-dev` etc. e extração com `dpkg-deb -x`
  em `~/.local/share/livecore-build/sysroot`;
- `~/.local/bin/livecore-build-env` exporta `PKG_CONFIG_SYSROOT_DIR`, `PKG_CONFIG_PATH` e o PATH do Rust.

```bash
source ~/.local/bin/livecore-build-env
cd src-tauri
cargo build --release        # ~10 MB, sem warnings (opt-level 3, lto thin, strip, panic=abort)
cargo test --lib --release   # 15 testes ok + 4 ignorados (V4L2/monitoramento/encoder HW ao vivo); inclui Encoder, V4L2, áudio e texto estilizado
```

Em uma máquina com os `-dev` instalados no sistema, o sysroot local é dispensável.

### Executar

```bash
GDK_BACKEND=x11 ./src-tauri/target/release/livecore-studio
```

O binário define `WEBKIT_DISABLE_DMABUF_RENDERER=1` automaticamente se a variável não estiver no
ambiente (evita tela preta no WebKitGTK/NVIDIA; pode ser sobrescrita exportando-a antes de abrir).

Variáveis úteis: `LIVECORE_LOG=<arquivo>` (log de diagnóstico), `LIVECORE_UI_PREVIEW_FPS` (padrão 12),
`LIVECORE_E2E_AUDIO=synthetic` (áudio senoidal para testes sem microfone),
`LIVECORE_HW_ENCODER` (`off`/`x264`/`nvenc`/`vaapi`; vazio = NVENC → VA-API → `libx264`),
`LIVECORE_VAAPI_DEVICE`, `LIVECORE_PRESET`, `LIVECORE_RECORD_PRESET` e `LIVECORE_CAPTURE_PORTAL=0`
(força o ScreenCast do Mutter em vez do portal — usado pelos testes E2E automáticos).

### Piloto E2E embutido (inerte sem variáveis)

Ativado quando a UI detecta `app_info.e2e` (qualquer `LIVECORE_E2E_*` definido). Injeta uma cena de
teste (fundo em gradiente, título, waveform e, se `capture=1`, um item de captura de tela) e registra
resultados em linhas `e2e-*` do log: `e2e-start`, `e2e-acquire`, `e2e-scene`, `e2e-record-begin`,
`e2e-record-done`, `e2e-live-begin`, `e2e-live-done`, `e2e-status`, `e2e-framestats`, `e2e-vu`, `e2e-end`.

| Variável | Efeito |
|---|---|
| `LIVECORE_E2E_RECORD_MS` | grava N ms em MP4 (`LIVECORE_E2E_OUT_DIR`, padrão `~/Vídeos`) |
| `LIVECORE_E2E_PAUSE_MS` | pausa a gravação/live no meio por N ms (quadro congelado + silêncio) |
| `LIVECORE_E2E_LIVE_URL` / `LIVECORE_E2E_LIVE_MS` | transmite para a URL por N ms |
| `LIVECORE_E2E_LIVE2_URL` / `LIVECORE_E2E_LIVE2_MS` | segunda transmissão após a primeira |
| `LIVECORE_E2E_CAPTURE=1` | usa captura real de tela (monitor primário) na cena (os scripts E2E definem `LIVECORE_CAPTURE_PORTAL=0` para capturar sem o diálogo do portal) |
| `LIVECORE_E2E_CAPTURE_FULL=1` | usa captura 640×360 no palco atrás dos overlays (leitura de HUD do jogo nos quadros gravados) |
| `LIVECORE_E2E_RECORD_SETTINGS` | JSON aplicado a `H.state.recordSettings` no piloto (log `e2e-record-settings`), ex.: `{"fps":30,"scale":"1280x720","nvencPreset":"p1","quality":23}` |
| `LIVECORE_E2E_HIDE_WINDOW=1` | inicia com a janela oculta (não rouba o foco do jogo/automação; a janela é exibida no arranque normal) |
| `LIVECORE_E2E_WIDTH` / `LIVECORE_E2E_HEIGHT` | resolução da cena (padrão 1280×720) |
| `LIVECORE_E2E_QUIT=1` | fecha o app ao final do piloto |
| `LIVECORE_E2E_AUDIO=synthetic` | senoide 440 Hz + harmônico em vez de `parec` |

## 7. Verificação

- `scripts/audit-electron-deps.sh` → inventário (somente leitura) do V1.1.
- `scripts/measure-rss.sh [--seconds N] [--record-ms MS --width W --height H] [--capture] [--out DIR]`
  → amostra o RSS de toda a árvore de descendentes a cada 0,5 s (lê `/proc/<pid>/status`), salva CSV,
  calcula pico/média e falha se o pico ≥ 2 GB ou se aparecer qualquer descendente com
  `--type=renderer|gpu-process|utility|zygote` ou comm `electron|chrome|chromium*`.
- `scripts/verify-migration.sh [--no-build]` → roda as seções 1–6 (RSS em repouso, gravação 1080p60 +
  RSS + validação `ffprobe`/`ffmpeg`, pausa/retomada, live RTMP local, reconexão automática, captura
  real) e imprime `PASS=n FAIL=n` (última execução em 2026-12-20, pós-configuração de gravação/composição direta: `PASS=58 FAIL=0`; 480 quadros 1080p60, `lateTicks=0`, `writeAvgMs=2,86`, RSS pico 1011 MB gravando / 449 MB em repouso, captura real 298 quadros).
- Verificação manual da UI (capturas em `docs/evidencias/ui-*.png`): janela maximizada renderizando,
  diálogo Captura com miniaturas ao vivo, fonte de janela adicionada e preview ao vivo na cena.
- Lote final de UI (2026-12-19): harness standalone WebKitGTK 2.52.6 com `window.__TAURI__` simulado
  cobrindo menus do mixer, zoom/colapso de FX, drop de camadas, atalhos/modais e `Enter`, tema claro
  e editor de texto (âncora/flutuação/arraste/redimensionamento); `cargo test --lib --release` com
  12 testes ok + 2 ignorados; E2E de gravação no binário recompilado (150 quadros, 2,559 s,
  `lateTicks=0`, H.264 1920×1080@60 + AAC). Detalhes no §8.

Os resultados reais da última execução estão em [`RELATORIO-FINAL.md`](RELATORIO-FINAL.md).

## 8. Lote final de melhorias da UI (pós-migração)

Implementado e validado após a migração base, sem alterar a arquitetura de captura/composição:

- **Mixer**: clique direito em `Som`, `Monitorar`, `Estéreo`, `Roteadores`, `FX` e chips de
  FX/roteamento abre o menu de contexto do elemento; canal selecionável recebe `F2`, `DEL` e
  `SHIFT+DEL`. O scroll de retração recolhe primeiro FX/roteadores abertos nas combobox
  (`collapseMixerBoxesForZoom`) e limita a altura pelo mínimo dos controles visíveis
  (`measureMixerMinHeight`), sem esconder FX; rolar para cima volta a crescer. No `Shift + scroll`,
  o sentido usa o eixo dominante (`deltaY` ou `deltaX`, pois o WebKit/GTK pode mandar `deltaX` com
  `deltaY=0`): para frente comprime os canais até 78 px, para trás descomprime até 280 px.
- **Painel de Camadas**: `setupLayersListDropZone` permite soltar uma camada na área livre acima da
  primeira ou abaixo da última, mantendo a criação de pasta pela zona inferior de 32% de outro card.
- **Atalhos e confirmações**: `F2` renomeia camada, pasta, canal da mixer e cena sob o ponteiro na
  aba CENA; `DEL` abre confirmação com `Excluir` focado e `SHIFT+DEL` abre aviso de exclusão
  permanente (`Deseja excluir permanentemente?`, botões `Cancelar`/`Sim`, `Sim` focado). `Enter`
  aplica o botão focado do modal (inclusive `Cancelar`); com modal aberto os atalhos globais ficam
  bloqueados e `Esc` fecha. Exclusão normal entra no undo; a permanente limpa `undoStack` e
  `redoStack` e não é recuperável por `CTRL+Z`/`CTRL+SHIFT+Z`.
- **Tema claro**: semáforo de qualidade/bitrate sem brilho nas quatro cores (`text-shadow`,
  `box-shadow` e `filter` nulos); verde `#1f8b4c`, igual ao botão iniciar.
- **Texto estilizado**: `item.textStyle` guarda fonte, tamanho, negrito, itálico, cor, alinhamento,
  caixa, contorno, sombra e brilho; `renderCanvas`/`renderPeekViewport` aplicam o estilo, o editor
  inline no painel de Camadas abre por duplo clique, `F2` ou menu `Editar texto`, e pode flutuar,
  arrastar e redimensionar. `buildScenePayload()` envia `textStyle`; `compose/mod.rs` resolve a
  fonte por família/estilo e desenha preenchimento, contorno, sombra e brilho. A camada de texto
  continua arrastável/redimensionável pelas 8 alças do palco.
- **Bordas, corte, máscaras e zoom**: `item.x/y/w/h` é a área visível e `crop` guarda as margens
  ocultas fora dela; `ALT + arrastar` bordas/cantos (ou `ALT+CTRL` simétrico) aplica o corte como
  janela não destrutiva e arrastar para fora reexpõe o conteúdo. Máscaras (círculo, triângulo,
  estrela) e molduras seguem o contorno visível tanto no palco/prévia quanto em
  `compose/mod.rs`, que renderiza o conteúdo completo e recorta a janela. O zoom normal pelos
  cantos escala proporcionalmente e multiplica o crop por `sx/sy`, sem aplicar novo corte.
- **Validação**: harness WebKitGTK 2.52.6 com Tauri simulado (10 cenários, incluindo 33
  verificações de borda/corte/máscara/zoom e 13 de `Shift + scroll` no mixer, 0 erros de JS),
  `cargo test --lib --release` (13 ok + 2 ignorados) e E2E de gravação 1080p60 no binário
  recompilado (`10.169.128 bytes`; `frames=150`, `durationMs=2559`, `lateTicks=0`, `ok=true`).

## 9. O que ficou para a fase 2 (não implementado nesta migração)

- **Captura de tela sem Python**: hoje reutiliza `sidecar/capture-helper.py` (Mutter ScreenCast/Portal);
  o plano é PipeWire/Portal nativo em Rust.
- **Janela de prévia/projeção (`preview.html`)**: a página Tauri existe e `peek_open` responde
  `{ok:false, pending:true}`; falta abrir a segunda janela. (O monitoramento local de áudio, que
  antes constava neste item, foi implementado via `pacat` no mixer nativo.)
- **Decodificação nativa de vídeo** para itens de mídia (vídeo/imagem animada) na cena — hoje o
  compositor cobre fundo, texto, imagem, waveform, placeholder e captura de tela.
- **Webcam real dentro do WebView**: a captura é V4L2 no backend e já envia preview JPEG ao `<video>` da UI
  (`webcam_preview_frame` via `createWebcamStream`); validado com a câmera virtual Camcore, falta validar
  com webcam física.
- **Áudio de arquivos** (players de mídia na cena) não foi portado para o mixer nativo.
- **Empacotamento**: `cargo build --release` gera o binário; o bundle `.deb` (ícones/recursos) não foi
  gerado/testado nesta máquina, e o binário ainda depende das bibliotecas WebKitGTK do sistema.
- **Teste com hardware real de webcam**: o `parec` foi exercitado com o microfone físico (FIFINE
  via PipeWire) numa gravação de 5 s sem o modo sintético; já o V4L2 (`capture/v4l2.rs`) compila,
  mas não foi validado com câmera física (a máquina só tem `Camcore Virtual Cam` em `/dev/video10`).


## 10. Portal ScreenCast + aceleração por hardware (2026-12-20)

- **Portal XDG + PipeWire/GStreamer no auxiliar**: `sidecar/capture-helper.py` ganhou `Portal`,
  `PortalStream` e `portal_selector_entries` (CreateSession → SelectSources com `persist_mode=2` e
  `restore_token` → Start → OpenPipeWireRemote → pipeline `pipewiresrc` com `FpsThrottle`/
  `videorate` antes de `videoconvert`/`videoscale`/`jpegenc` e `always-copy=false`; ver §11). Em
  Wayland/GNOME com portal disponível,
  `sources` devolve os monitores e os cartões do seletor (`helper:portal:unified/monitor/window`);
  `acquire` abre o seletor nativo e responde de forma assíncrona (o Rust espera até 180 s sem
  segurar o lock de inicialização, permitindo `release`/cancelamento durante o diálogo).
- **Estado do portal no Rust**: `capture/mod.rs` persiste os `restore_token` em
  `~/.config/livecore-studio/portal-screencast.json` (`version: 1`, `tokens.portal:<types>`, modo
  0600, escrita atômica), envia `restoreKeys` em `sources`, só injeta `restoreToken` no `acquire`
  quando `target.useRestoreToken === true` e registra o token devolvido pelo helper.
- **Seletor sempre à frente e própria janela excluída**: o evento `portal-selector` **não**
  minimiza mais a janela `main` (o Livecore permanece visível durante a escolha; ao fechar o
  seletor, apenas devolve o foco se o usuário não a tiver minimizado); os diálogos nativos do app
  (exportar/importar preset e escolher pasta de gravação) recebem `set_parent(&win)` para abrir
  sobre a janela principal. O auxiliar filtra a janela do Livecore por PID (`own_process_ids`) e
  por título/app (`is_own_window`) em `get_app_frames`/`get_x11_windows`. A UI trata fontes `portal`
  sem crop (`captureCrop = null`), aguarda o primeiro quadro para obter as dimensões reais, mostra
  cartões “Seletor nativo do GNOME” e cancela acquires pendentes ao fechar o diálogo.
- **Encoders com probe e fallback**: `engine/mod.rs` lista os encoders do FFmpeg, escolhe dispositivo
  VA-API (`LIVECORE_VAAPI_DEVICE` ou `/dev/dri/renderD*`), testa o candidato de hardware com
  `lavfi color` (`-f null -`, timeout 8 s, cache) e monta os argumentos por família: NVENC
  (`p4/ll/cbr` ao vivo; `p5/hq/vbr -cq 20` em gravação), VA-API (`format=nv12,hwupload`; CBR/CQP) e
  `libx264` (`veryfast`, CBR/CRF; presets por `LIVECORE_PRESET`/`LIVECORE_RECORD_PRESET`). Em
  gravação, o pedido “H.265” usa `hevc_nvenc`/`hevc_vaapi` (tag `hvc1`) com fallback para H.264.
  Se o encoder de hardware falhar antes de estabilizar, o motor reabre o FFmpeg com `libx264`,
  reenvia um buffer curto de quadros RGBA recentes e emite `engine-event` `fallback`.
- **Observabilidade**: `engine_start`, `stats` e o resultado final expõem `encoder`, `hwaccel` e
  `fallback`; o log registra o encoder escolhido. A UI mostra um toast em caso de fallback.
- **Validação**: `encoder_hw_smoke` (ignorado) escolhe `h264_nvenc [HW]` por padrão, `libx264` com
  `LIVECORE_HW_ENCODER=off` e cai para `libx264` com `vaapi` neste host NVIDIA sem driver VA-API;
  E2E de gravação 1280×720 com captura real: 299 quadros, `lateTicks=0`, `writeAvgMs=1,37`,
  `hevc_nvenc`, `fallback=null`. Os scripts `verify-migration.sh`/`measure-rss.sh` usam
  `LIVECORE_CAPTURE_PORTAL=0` na captura automática (o portal exige escolha manual no seletor).


## 11. Modo ocioso e desempenho em jogos (2026-12-20)

Sintoma: com o Livecore apenas aberto (sem gravar/transmitir) e uma captura no palco, um jogo
como o CS2 caía de ~300 para ~150–200 fps. Medição no app ocioso: processo principal 75–87%
(decodificação JPEG 1080p contínua), WebKitWebProcess 50–93% (canvas `<video>` 1080p a 60 fps) e
auxiliar Python 70–90% (`videoconvert` + `jpegenc` na taxa nativa, mesmo com `videorate` depois).

- **Auxiliar (`capture-helper.py`)**:
  - `FpsThrottle`: pad probe na saída do `pipewiresrc` descarta buffers acima da taxa desejada
    antes de qualquer conversão/encode; `videorate` foi movido para antes de
    `videoconvert`/`videoscale`; `pipewiresrc` usa `always-copy=false` (DMA-BUF só é baixado para
    os quadros que passam). Medido (2560×1440 → 1920×1080): 60 fps 85–100%, 15 fps ~25%, 10 fps
    18–20%, 3 fps 6–9%, 2 fps 5%, 1 fps 3–4%; preview 640×360@4 ~4%. (Alterar `max-rate` do
    `videorate` ou os caps em runtime travava o `pipewiresrc`; o probe não renegocia nada.)
  - Comando `tune` (`fps`, opcional `streamId`, opcional `suspend`): ajusta a taxa de streams de
    portal/Mutter vivos sem encerrar a sessão nem reabrir o seletor. Com `suspend=true`,
    `PortalStream.suspend` destrói o pipeline (`pipewiresrc` incluso) mantendo a sessão do portal;
    `resume` chama `OpenPipeWireRemote` de novo e recria o pipeline no mesmo node/sessão. Sem
    consumidor PipeWire o Mutter para de gerar quadros, que era o custo restante que ainda
    derrubava os fps do jogo mesmo com o auxiliar a 1–3 fps.
  - O auxiliar sobe com `nice 10` por padrão (`LIVECORE_HELPER_NICE` sobrescreve), para não
    competir com o jogo/encoder.
- **Rust**:
  - `CaptureHub`: `session_begin`/`session_end` (chamados por `EngineManager::start` e pelo fim de
    `run_session`) e `set_window_focused`/`set_window_visible` (eventos `Focused`/`Resized` da
    janela Tauri) alimentam `apply_demand`: sessão = 60 fps e `decode_enabled=true`; em foco sem
    sessão = 10 fps; sem foco (jogo em primeiro plano) ou minimizado, sem sessão = `tune` com
    `suspend=true` (pipeline do portal suspenso; no caminho legado Mutter/X11 vira 3 fps/1 fps);
    sempre enviando `tune` ao auxiliar. Iniciar sessão com a janela sem foco retoma o pipeline já
    em 60 fps.
  - `decoder_loop` não decodifica JPEG→RGBA quando `decode_enabled=false`; `capture-frame-meta`
    passou a ser emitido em `on_helper_frame` (throttle `LIVECORE_UI_PREVIEW_FPS`), então o palco
    continua atualizando via `capture_frame` sem decodificação no processo principal. O `acquire`
    aplica a demanda vigente ao novo stream.
- **UI**: canvas de pré-visualização limitado a 1280×720 (`betaPreviewCanvasSize`; o motor usa os
  quadros originais), desenho ignorado com `document.hidden`. Diagnóstico com `gdb`/amostragem e
  testes A/B: `WebKitWebProcess` ficava em 78–89% de CPU ocioso mesmo sem captura — a causa era
  `transition: height 0.09s linear` no `.vu-fill`: com o VU atualizado a ~9 Hz a transição ficava
  quase contínua e repintava a página inteira. Removida a transição, o WebKit caiu para ~19%; com
  o escalonamento abaixo foi a ~10,5% no E2E ocioso focado.
  - `updateVuMeters`: 60 ms em live/gravação; 240 ms (~4 Hz) em foco ocioso; 900 ms (~1 Hz) sem
    foco; ignorado com `document.hidden`.
  - `engineTick`: timer de 120 ms, mas só executa a cada 250 ms (foco ocioso), 500 ms (sem foco) ou
    1 s (oculto); sessões ativas mantêm o tick cheio. Listeners `focus`/`blur` atualizam
    `E.windowFocused` e disparam refresh imediato ao voltar.
  - `makeWebcamStream` (shim): 400 ms (~2 fps) com a janela oculta.
- **Suspensão do portal (diagnóstico em jogo)**: após os cortes acima, o usuário relatou ~240 fps
  parado e ~227 fps em movimento (contra ~300 fps com o OBS), e que **excluir a captura devolvia
  ~300 fps**. O custo restante não era CPU do auxiliar, e sim o Mutter ainda compondo/copiando
  quadros PipeWire a 60 fps para o consumidor ativo (o `FpsThrottle` só descartava depois de o
  buffer chegar). Agora `apply_demand` manda `tune` com `suspend=true` quando não há sessão e a
  janela está sem foco ou minimizada: `PortalStream.suspend` destrói o pipeline mantendo a sessão
  do portal/restore token; sem consumidor PipeWire o Mutter para de gerar quadros. Ao voltar o foco
  (ou iniciar sessão), `PortalStream.resume` reabre `OpenPipeWireRemote` e recria o pipeline no
  mesmo node/sessão, sem seletor. O auxiliar também sobe com `nice 10` (`LIVECORE_HELPER_NICE`).
- **Medição integrada (E2E ocioso em foco, captura ativa 1280×720, áudio sintético)**: app 5,7% +
  auxiliar 9,7% + WebKit 10,5% = **0,26 núcleo** (contra ~2,4 núcleos do app antigo). Perfil real
  1920×1080: auxiliar ~18–20% a 10 fps → total estimado ~0,3–0,35 núcleo em foco. Sem foco (jogo
  em primeiro plano) ou minimizado, com o pipeline suspenso, o total cai ao patamar sem captura
  medido no E2E (app ~3–5% + WebKit ~8–11% ≈ **0,11 núcleo**) e o Mutter não compõe mais quadros
  para o ScreenCast. Teste real do auxiliar via portal (restore token, janela): 0 quadros enquanto
  suspenso, `status.suspended=true`, retomada no mesmo node/sessão com JPEGs válidos (18,5 fps numa
  janela estática) e sem seletor.
- **Validação**: E2E de captura 1280×720@60 com o novo auxiliar: 298–300 quadros, `lateTicks=0`,
  `hevc_nvenc`, 60/1 CFR + AAC; logs `captura: 1 stream(s) em 60 fps (sessão=true)` e
  `... em 10 fps (sessão=false)`; `cargo test --lib --release` 15 ok (4 ignorados);
  `scripts/verify-migration.sh --no-build` em 16:07: PASS=58 FAIL=0 (captura real 298 quadros,
  `lateTicks=0`). Nota: o `set_rate` do auxiliar agora retorna `True` mesmo quando o pipeline
  ainda vai subir (`tuned_fps` guardado é usado em `start_pipeline`), então o log de demanda
  registra o `tune` já no `acquire`.


## 12. Configuração de gravação e custo em jogos (2026-12-20)

- **UI**: nova entrada **Gravação** em `TOP_MENUS` (Iniciar / Pausar ou Retomar / Parar /
  Configurar… / Abrir local de gravação) e menu de contexto (clique direito) nos botões **Gravar** e
  **Parar**; modal “Configurar Gravação” com o tema da UI, tooltips imediatos (`.rec-info[data-help]`,
  sem o atraso do tooltip global), perfis rápidos Desempenho/Equilibrado/Qualidade, selects de
  resolução/encoder/codec/preset (o preset muda entre NVENC `p1`–`p7` e x264
  `ultrafast`–`veryslow`; VA-API desabilita preset), sliders + campos numéricos sincronizados (FPS
  10–60, qualidade 0–51, GOP 1–10 s, áudio 64–320 kbps) e pasta com “Escolher…” via
  `livecoreAPI.pickDir` → comando Tauri `dialog_pick_dir` (`tauri-plugin-dialog`
  `blocking_pick_folder`). Preferências persistidas em `settings.json` (`recordSettings`,
  `recordingsDir`).
- **Motor**: `EncodeParams` ganhou `fps`, `gop_seconds`, `audio_kbps`, `nvenc_preset`,
  `x264_preset` e `scale`; a gravação usa `-r`/`-g`/`-b:a` e presets da UI (sanitizados), o FPS da
  sessão é enviado ao `CaptureHub` (`session_begin(fps)`) para a captura pedir a mesma taxa ao
  auxiliar/portal, e `resolve_video_encoder` respeita codec pedido (`hevc`/`h264`) mantendo
  probe/fallback para `libx264`. Resposta `start` inclui `outWidth/outHeight/fps/codec/crf/
  gopSeconds/audioKbps`; `stats` expõe `targetFps` e `speed = fps/targetFps`.
- **Composição direta na resolução de saída**: `Composer::render_into_target(scene, lookup, out,
  tw, th)` escala geometria, fontes, bordas, sombras e brilho por `sc = 2 × min(tw/sw, th/sh)` e
  renderiza o canvas já em `tw×th`; em gravação com resolução reduzida o `run_session` compõe em
  1280×720 (sem `-vf scale` no FFmpeg) e envia 1280×720 RGBA pelo pipe. E2E com captura 1080p real e
  perfil 30 fps/720p/p1: `composeAvgMs` caiu de 12,1 para 5,9 ms, `writeAvgMs` de 4,1 para 1,25 ms
  e o FFmpeg passou a abrir `1280x720@30` (HEVC `hvc1` 1280×720 30/1 + AAC 160 kbps confirmado por
  `ffprobe`).
- **Teste ao vivo 1 (CS2 deathmatch em foco, janela oculta, portal tela cheia 1920×1080, perfil
  30 fps/720p/NVENC p1, 12 s, antes da composição direta)**: baseline do HUD ~297 fps (GPU ~68–86%,
  CPU do cs2 ~376%); durante a gravação ~228–244 fps lidos no HUD dos quadros do MP4 (mediana
  ~242; CS2 CPU ~421%, GPU ~63% com NVENC 1–2%, auxiliar ~41% + app ~70% + ffmpeg ~23% de CPU);
  depois ~289 fps. MP4 HEVC 1280×720 30/1 + AAC, 359 quadros, `lateTicks=0`, 7,7 MB em 12,02 s.
- **Teste ao vivo 2 (mesmo perfil, pós-composição direta)**: 359 quadros, `lateTicks=0`,
  `composeAvgMs=5,97`, `writeAvgMs=1,27`, `writeMaxMs=3,46`, MP4 HEVC 1280×720 30/1 + AAC 160 kbps
  com 12,02 s / 5,14 MB, FFmpeg abrindo direto em `1280x720@30`. O jogo estava em estado
  ocioso/sem foco durante a captura (HUD em ~37 fps, GPU ~11%, clock ~2,3 GHz), então esse teste
  não serve para comparar fps de jogo — apenas confirma o custo por quadro e a saída correta.
- **Validação final**: `cargo test --lib --release` → **16 passed, 0 failed, 4 ignored** (inclui
  `encoder_custom_record_params_smoke`, que grava 320×180→160×90 a 30 fps em `libx264 ultrafast`
  com GOP 1 s e áudio 96 kbps e confere a saída via `ffprobe`); `OUT=/tmp/opencode/verify_final
  scripts/verify-migration.sh --no-build` → **PASS=58 FAIL=0**: RSS em repouso pico 449 MB,
  gravação 1080p60 `hevc_nvenc` com 480 quadros em 8,13 s (`lateTicks=0`, `writeAvgMs=2,86`,
  `writeMaxMs=35,39`, RSS pico 1011 MB), pausa/retomada 361 quadros, live/reconexão com 357 quadros,
  captura real 298 quadros (`lateTicks=0`).
- Ver §11 para o modo ocioso e os testes de suspensão do portal.

## 13. Zoom e navegação da área live (2026-12-20)

- **Estrutura**: `#canvasStage` passou a ficar dentro de `#canvasStageWrap`, um wrapper com o
  tamanho já escalado (`baseW*zoom × baseH*zoom`); o palco é absoluto em `top:0/left:0` com
  `transform-origin: 0 0`, o viewport tem `overflow:auto` e o wrapper usa `margin:auto` (centraliza
  quando cabe e encosta nas bordas quando o conteúdo é maior). Assim `scrollWidth/scrollHeight`
  refletem o tamanho visual real do palco e as barras de rolagem cobrem a área inteira.
- **Zoom ancorado no ponteiro** (`zoomViewportAt`): calcula a fração `(fx, fy)` do ponteiro dentro do
  palco antes do zoom, aplica o novo `zoom` e corrige `scrollLeft/scrollTop` pela diferença entre a
  nova posição do ponto âncora e o ponteiro. Roda do mouse (sem modificador) e `+`/`-` usam esse
  caminho; `+`/`-` usam a última posição do mouse sobre o viewport (`state.viewportPointer`) ou o
  centro da área visível.
- **Pan horizontal**: `Ctrl+Shift+scroll` e `Shift+scroll` somam o delta dominante
  (`|deltaX| > |deltaY| ? deltaX : deltaY`, pois o WebKit/GTK entrega o giro em `deltaX` quando
  Shift está pressionado) a `viewport.scrollLeft`, alcançando objetos nos cantos. `Ctrl+scroll` faz
  a rolagem vertical.
- **Auto-Fit** (`Ctrl+0`, indicador de zoom): usa `clientWidth/clientHeight` menos o padding real do
  viewport (4 px de folga para arredondamento), sem o limite antigo de 1,5×, e centraliza o scroll.
- **Validação (harness WebKitGTK 2.52.6, viewport 900×533)**: Auto-Fit em 90% → palco 864×486,
  `scrollWidth=clientWidth=900`, `scrollHeight=clientHeight=533`, `scrollLeft=scrollTop=0`; zoom
  90%→100% no ponteiro manteve o ponto âncora com erro de 0,2 px / 0,8 px; `Ctrl+Shift+scroll`
  moveu `scrollLeft` de 65→92; `+` foi a 110%; `Ctrl+0` voltou a 90% centralizado sem barras.
