# Relatório final — migração Livecore Studio V1.1 → V1.2

Data das execuções: 2026-12-19 (máquina Linux, 24 CPUs, 15 GB RAM, X11, PipeWire/PulseAudio, NVIDIA).
Todo o trabalho ocorreu em `livecore_studio_V1.2/`; `livecore_studio_V1.1/` não foi alterado
(`find livecore_studio_V1.1 -newermt "2026-12-19 10:00" -type f` retornou vazio).

Este relatório separa **o que foi efetivamente compilado e verificado** (com saídas reais de
`ps`/RSS/`ffprobe`/logs preservadas em `docs/evidencias/`) do **que ficou planejado/pendente**.

---

## 1. O que foi construído

| Subsistema | Arquivos | Estado |
|---|---|---|
| Casca Tauri 2 + UI atual | `src-tauri/src/lib.rs`, `cmd.rs`, `src-tauri/tauri.conf.json`, `capabilities/default.json`; `ui/index.html` (patch mínimo), `ui/livecore-tauri-shim.js`, `ui/livecore-tauri-engine.js` | Compilado e verificado |
| Compositor nativo | `src-tauri/src/compose/mod.rs` (tiny-skia + fontdue: fundo/gradiente, texto, imagem, waveform, placeholder, captura) | Compilado e verificado |
| Captura de tela/janela | `src-tauri/src/capture/mod.rs` + `sidecar/capture-helper.py` (Mutter ScreenCast/Portal), slots *latest-frame-wins*, preview JPEG por pull | Compilado e verificado com monitor real |
| Webcam V4L2 | `src-tauri/src/capture/v4l2.rs` (`v4l`) | Compilado; **não validado com câmera real** (ver §4) |
| Áudio nativo | `src-tauri/src/audio/mod.rs` (`parec` mic/desktop, anéis de 1 s, mix 20 ms, VU, modo sintético E2E) | Compilado e verificado (sintético e `parec` real) |
| Motor 60 fps CFR + FFmpeg | `src-tauri/src/engine/mod.rs` (sessões `record`/`live`, relógio absoluto 60 Hz, pausa, reconexão até 3 tentativas, logs `stats-*`) | Compilado e verificado |
| Utilidades | `src-tauri/src/util.rs`, `settings.rs` | Compilado |
| Scripts de auditoria/medição/verificação | `scripts/audit-electron-deps.sh`, `setup-local-build-env.sh`, `measure-rss.sh`, `verify-migration.sh` | Executados |
| Documentação | `README.md`, `docs/MIGRACAO-TAURI-RUST.md`, `docs/INVENTARIO-DEPENDENCIAS-ELECTRON.md`, este relatório | Escritos |
| Melhorias de UI pós-migração | `ui/index.html` (mixer, camadas, atalhos/modais, tema claro, editor de texto), `ui/livecore-tauri-engine.js` (`textStyle` na cena), `src-tauri/src/compose/mod.rs` (texto estilizado) | Compilado e verificado (harness WebKitGTK + testes Rust + E2E) |

O inventário do V1.1 (`docs/INVENTARIO-DEPENDENCIAS-ELECTRON.md`) foi gerado pelo script e mostra,
entre outros números reais: `ipcMain.handle`=25, `ipcRenderer`=42, `AudioContext`=2, `AudioWorklet`=2,
`MediaRecorder`=5, `createMediaStreamDestination`=1, `captureStream`=12, `getUserMedia`=13,
`getDisplayMedia`=12 (`electron/main.js`=2, `index.html`=7, `livecore-engine.js`=3);
cópias de frame em `index.html` (miniaturas/preview) e `livecore-engine.js` (composição e preview).
No V1.2, o caminho de saída não usa `AudioContext`, `AudioWorklet`, `MediaRecorder`, `captureStream`
nem Canvas no renderer; os pixels de saída são compostos em Rust.

---

## 2. O que foi compilado e verificado de fato

### 2.1 Build e testes

- `source ~/.local/bin/livecore-build-env && cargo build --release` → `Finished release profile
  [optimized] target(s)`, **0 warnings**; binário `src-tauri/target/release/livecore-studio` com
  **10.171.688 bytes** (`panic=abort`, `lto=thin`, `strip=true`). Debug: 381.385.200 bytes.
  (Última compilação após o lote final de melhorias de UI/texto descrito em §2.6; tamanhos anteriores:
  10.149.544 bytes após webcam/combos e 10.059.432 bytes na primeira validação.)
- `cargo test --lib --release` → **12 passed; 0 failed; 2 ignored** (testes ao vivo de V4L2 e
  monitoramento de áudio): inclui o teste de fumaça do Encoder (30 quadros 320×180 + 0,5 s de áudio
  → MP4 > 4 KB, FFmpeg com saída 0), os testes de mixagem/plano de monitoramento, os testes de
  captura V4L2 e os novos testes de composição de texto estilizado (preenchimento, contorno, sombra
  e brilho) e resolução de 6 famílias de fontes × 4 estilos (normal/negrito/itálico/negrito-itálico).
- O binário não usa Electron/Chromium: a árvore de processos do app contém apenas
  `livecore-studio`, `WebKitNetworkProcess`, `WebKitWebProcess`, `ffmpeg` (durante sessão) e
  `capture-helper.py`/`python3`/`parec` quando aplicável.

### 2.2 Verificação ponta a ponta (`scripts/verify-migration.sh`)

Saída real da última execução (build+testes inclusos): **`PASS=60 FAIL=0`**
(log completo em `docs/evidencias/verify-migration.log`).
Resumo por seção:

1. **RSS em repouso (janela aberta, 12 s, 23 amostras a cada 0,5 s)** — `docs/evidencias/rss-repouso.*`
   - pico **459 MB**, média **439 MB**;
   - composição no pico: `livecore-studio=189MB WebKitNetworkPr=51MB WebKitWebProces=218MB`;
   - `processos Chromium/Electron na árvore do app: 0`.
2. **Gravação 1920×1080@60 (8 s) + RSS** — `docs/evidencias/rss-gravacao.*`
   - pico **686 MB**, média **597 MB** (ex.: `livecore-studio=233MB WebKitNetworkPr=51MB
     WebKitWebProces=223MB ffmpeg=169MB`);
   - `e2e-record-done`: `frames=480 durationMs=8056 lateTicks=0 writeAvgMs=2.72 writeMaxMs=32.13 ok=true`;
   - MP4 (`Livecore_2026-12-19_13-04-48.mp4`, 416.947 bytes): vídeo `h264` `avg_frame_rate=60/1`
     `nb_frames=480` duração 8,000 s; áudio `aac` 48 kHz estéreo 160 kbps, 378 quadros, duração 8,040 s;
   - drift de duração A/V = **0,0400 s**; pts de vídeo: 480 pacotes, gaps entre 0,016666 s e
     0,016667 s, **0 gaps fora de 16,667 ms**;
   - `ffmpeg -v error -i MP4 -f null -` sem nenhuma saída (decodificação completa).
   - Observação: com o renderer SHM forçado (`WEBKIT_DISABLE_DMABUF_RENDERER=1`, ver §2.5) o RSS caiu
     em relação à execução anterior (repouso 561→459 MB de pico; gravação 778→686 MB).
3. **Pausa/retomada (6 s com 1,5 s de pausa)** — `docs/evidencias/pausa-retomada.log`
   - `frames=360 ok=true` (saída CFR de 6 s com o quadro congelado durante a pausa, sem cortar o arquivo);
   - `paused=true` registrado nos `stats-record`; MP4 6,04 s, 60/1, H.264+AAC, decodifica sem erros;
   - `silencedetect` encontrou silêncio no áudio durante a pausa.
4. **Live RTMP local (6 s, 1280×720)** — `docs/evidencias/live-rtmp.log`
   - receptor `ffmpeg -listen 1 -f flv` gravou 822.078 bytes;
   - `frames=359 ok=true reconnects=0`; FLV 6,058 s, H.264 1280×720 `avg_frame_rate=60/1` + AAC 48 kHz
     estéreo, decodifica sem erros.
5. **Reconexão automática** — `docs/evidencias/reconexao.log`, `reconexao-timeline.txt`
   - 1º receptor encerrou após 2,5 s (`recv-a.flv` 598.983 bytes); log do app:
     `[live] reconectado (tentativa 1)` e `stats-live ... reconnects=1`;
   - 2º receptor (`recv-b.flv`) recebeu 943.941 bytes: FLV 7,317 s, H.264 60/1 + AAC 48 kHz estéreo,
     decodifica sem erros.
6. **Captura real de tela + gravação (5 s)** — `docs/evidencias/captura-real.log`
   - `capture-helper.py` listou 1 monitor e 6 janelas; captura adquirida `monitor:DP-2`
     (fonte 2560×1440, recorte para cena 1280×720);
   - preview por pull: `meta=48 pulled=48` (throttle de 12 fps);
   - gravação: `frames=299 durationMs=5055 lateTicks=0 ok=true` (≈60 fps com captura real).

### 2.3 Áudio real (`parec`, sem `LIVECORE_E2E_AUDIO=synthetic`)

Execução adicional de gravação 1280×720 (5 s) com fontes reais — `docs/evidencias/audio-real-app.log`,
`audio-real-rss.csv`:

- `frames=299 durationMs=5032 lateTicks=0 ok=true`, `fps=60.0` nos `stats-record`;
- `e2e-vu` com `synthetic:false`, `ch-mic=0.062`, `ch-desk=0`;
- AAC 48 kHz estéreo, 237 quadros, 5,02 s; microfone ambiente (FIFINE via PipeWire) com pico
  −41,49 dB e RMS −58,82 dB (sinal real de sala, baixo por natureza);
- RSS pico 790 MB / média 645 MB, 0 processos Chromium/Electron.

### 2.4 Problemas reais encontrados e corrigidos durante a verificação

- **Pipe de áudio invertido** no `Encoder::spawn`: o filho recebia a ponta de escrita; o FFmpeg falhava
  com `Bad file descriptor` e o AAC não era gerado. Corrigido: filho recebe a leitura em `dup2(read_fd, 3)`.
- **Stall de 4–8,5 s no probe do FFmpeg**: com a sondagem padrão, o FFmpeg esperava dados de áudio em
  tempo real no `pipe:3` durante `avformat_find_stream_info`, bloqueando o `write_all` do vídeo
  (≈28 fps, `lateTicks=250`, `writeMaxMs≈4210`). Corrigido com `-probesize 32 -analyzeduration 0` nos
  dois pipes de entrada; resultado na última execução: 480 quadros em 8,06 s, `lateTicks=0`,
  `writeMaxMs=32,13 ms`.
- **Bug de locale no `scripts/measure-rss.sh`**: o `mawk` com locale `pt_BR.UTF-8` tratava
  `"2,1" > "12"` como verdadeiro e o script encerrava o app após ~2 s. Corrigido usando tempo em
  milissegundos inteiros (`date +%s%N`).

### 2.5 Correções após o teste manual da UI (tela preta ao maximizar e preview de captura)

Dois problemas relatados no uso real foram reproduzidos e corrigidos:

1. **Janela inteira preta ao maximizar/redimensionar** (e às vezes após fechar um diálogo): o
   WebKitGTK 4.1 com o driver NVIDIA proprietário (`libnvidia-eglcore.so`) falhava no renderer
   DMA-BUF/EGL; o kernel registrava `gstglcontext ... trap divide error in libnvidia-eglcore.so`.
   Correção: `src-tauri/src/lib.rs` define `WEBKIT_DISABLE_DMABUF_RENDERER=1` no arranque quando a
   variável não existe no ambiente (pode ser sobrescrita). Verificado com capturas reais da janela
   X11 (`docs/evidencias/ui-maximizada.png` = 2560×1380 maximizada renderizada;
   `ui-maximizada-captura.png` = maximizada com captura ao vivo ativa).
2. **Miniaturas “AO VIVO” pretas no diálogo Captura** (monitores/janelas): o helper Python enviava
   os quadros de preview, mas `CaptureHub::on_helper_frame` só atualizava `previews` para streams
   com captura adquirida (`helper_acquire`); streams só de preview não tinham `PreviewBuf` nem
   emitiam `capture-frame-meta`, então a UI nunca puxava o JPEG. Correção em
   `src-tauri/src/capture/mod.rs`: cria o `PreviewBuf` sob demanda para streams sem slot de decoder,
   emite `capture-frame-meta` com o throttle de `LIVECORE_UI_PREVIEW_FPS` e limpa previews sem
   captura ativa em `helper_preview_stop`. Verificado no app real: as 4 miniaturas do diálogo
   exibem a tela/janelas ao vivo (`ui-captura-previews.png`), continuam atualizando após o
   auto-refresh, o preview volta ao reabrir o diálogo e a janela adicionada aparece ao vivo na cena
   (`ui-captura-aplicada.png`).

### 2.6 Lote final de melhorias da UI (mixer, camadas, atalhos, tema claro e texto)

Validado em 2026-12-19 no binário release recompilado (`10.171.688 bytes`), com:
- harness standalone **WebKitGTK 2.52.6** carregando o `ui/index.html` real com
  `window.__TAURI__` simulado (verifica DOM, eventos, estilos computados, ponteiro/arrastar/soltar,
  foco e atalhos, sem erros de JS);
- `cargo test --lib --release` para a renderização nativa do texto estilizado;
- regressão E2E de gravação no binário recompilado (`frames=150`, `durationMs=2559`,
  `lateTicks=0`, `ok=true`; MP4 H.264 1920×1080@60 2,500 s + AAC 48 kHz 2,540 s).

| Item | Implementação e resultado verificado |
|---|---|
| Menus de contexto do mixer | clique direito em `Som`, `Monitorar`, `Estéreo`, `Roteadores`, `FX` e chips de FX/roteamento abre o menu específico (7 tipos testados; nenhum abre o menu de renomear canal por engano). |
| Zoom/retração do mixer | `setupMixerScrollZoom` encolhe primeiro os boxes de FX/roteadores abertos (`collapseMixerBoxesForZoom`) e limita a altura pelo mínimo medido dos controles visíveis (`measureMixerMinHeight`), nunca escondendo os FX. Teste: 420 px → primeiro colapso no 5º passo (360 px) → estável em 227 px sem overflow e com cards/botões FX/roteadores visíveis → cresce para 347 px ao rolar para cima. |
| Soltar camadas na área livre | `setupLayersListDropZone` aceita drop acima da primeira e abaixo da última camada: ordem interna `ABC` → `CAB` (arrastando C para baixo) → `ABC` (arrastando C para cima); a zona de 32% inferiores de outro card continua criando pasta (`Pasta 1` com A+B agrupados). |
| Renomear com `F2` | camada selecionada, pasta selecionada, canal da mixer selecionado e cena sob o ponteiro na aba CENA (mesmo sem estar ativa) abrem o modal de renomear com input focado; `Enter` no input aplica e `Esc` cancela; camada de texto selecionada abre o editor de texto em vez do modal de renomear. |
| Excluir com `DEL` / `SHIFT+DEL` | `DEL` abre `Confirmar Exclusão` com `Excluir` focado; `SHIFT+DEL` abre `Exclusão Permanente` com `Deseja excluir permanentemente?` e botões `Cancelar`/`Sim` (`Sim` focado). `Enter` no botão focado aplica (e em `Cancelar` cancela); com modal aberto os demais atalhos globais ficam bloqueados. Exclusão normal restaura por `CTRL+Z`; a permanente limpa `undoStack`/`redoStack` e não é recuperada por `CTRL+Z` nem `CTRL+SHIFT+Z` (testado em camada e canal da mixer). |
| Tema claro no semáforo | as quatro classes `kbps-green/yellow/orange/red` computam `text-shadow: none`, `box-shadow: none` e `filter: none`; o verde usa `#1f8b4c` (`rgb(31, 139, 76)`), igual ao botão iniciar. |
| Editor de texto | duplo clique no texto da cena, `F2` ou menu `Editar texto` abre o painel; âncora na metade inferior do painel de Camadas (topo 568 px, base 868 px, divisor `1px solid`) com todos os controles (conteúdo, fonte, tamanho, negrito, itálico, cor, alinhamento esquerda/centro/direita, maiúsculas/minúsculas, contorno, sombra X/Y/desfoque, brilho). Alterações refletem em tempo real, entram em um snapshot de undo por sessão e são enviadas em `textStyle` no payload da cena. O painel flutua (`340×480`, arrasta pelo cabeçalho, redimensiona pela borda superior, ancora de volta); a camada de texto continua selecionável, arrastável e redimensionável pelas 8 alças. |
| Texto estilizado no Rust | `compose/mod.rs` resolve fonte por família/peso/estilo, desenha preenchimento, contorno, sombra e brilho (múltiplas camadas), alinhamento e transformação de caixa; testes unitários confirmam pixels de preenchimento, contorno, sombra e brilho e a existência dos TTF para as 6 famílias. |

### 2.7 Bordas, corte, máscaras e zoom proporcional (pós-lote 2.6)

Validado em 2026-12-19 no binário release recompilado (`10.169.000 bytes`), com
`cargo test --lib --release` (**13 ok + 2 ignorados**), harness WebKitGTK 2.52.6
(**33 verificações ok, 0 erros de JS**) e E2E de gravação 1920×1080@60
(`frames=150`, `durationMs=2557`, `lateTicks=0`, `composeAvgMs=4,43`, `ok=true`;
H.264 60/1 + AAC 48 kHz estéreo).

Modelo adotado: `item.x/y/w/h` é a **área visível** (contorno selecionado e alças) e
`item.crop.{top,right,bottom,left}` são as margens ocultas **fora** dela. O retângulo de
conteúdo original é `x-left, y-top, w+left+right, h+top+bottom`.

| Item | Implementação e resultado verificado |
|---|---|
| Contorno e alças seguem o corte | `ALT + arrastar` as bordas E/W/N/S (e cantos, ou `ALT+CTRL` simétrico) atualiza `crop` e recalcula `x/y/w/h` visíveis; o DOM do palco e a prévia (`renderPeekViewport`) mantêm a caixa no contorno visível e o conteúdo interno deslocado por `-crop.left/-crop.top`. Testadas as 4 bordas para dentro e para fora, canto SE com ALT, simétrico e movimento da camada recortada. |
| Reexpor conteúdo | Arrastar para fora reduz o crop até zero e restaura o tamanho total do conteúdo sem alterar os dados da mídia; o modelo de janela foi confirmado no compositor nativo (`crop_is_visible_window_over_full_content`): conteúdo renderizado em coordenadas totais e recortado para a área visível. |
| Máscaras e molduras | `getMaskStyle` aplica círculo/triângulo/estrela e `border-radius` sobre a área visível (sem `inset` de crop); a moldura e a máscara nativas em `compose/mod.rs` usam o mesmo retângulo visível. Testados círculo e triângulo com crop para dentro/fora. |
| Zoom pelos cantos | O redimensionamento normal (sem ALT) escala `w/h` proporcionalmente e multiplica as margens do crop por `sx/sy`, preservando a fração visível do conteúdo; não cria novo corte. Testado zoom in/out sem crop e com crop (280×190 → 350×238 → 280×190, crop 30/70/20/50 restaurado). `fitItemToCanvas` e presets de template limpam crop ao redefinir a geometria. |

### 2.8 Mixer: direção do `Shift + scroll` (complemento)

Corrigido em `setupMixerScrollZoom` (`ui/index.html`): quando `Shift` está pressionado, o
WebKit/GTK pode entregar o giro do wheel no eixo X (`deltaX != 0`, `deltaY = 0`). O cálculo antigo
`e.deltaY < 0 ? 12 : -12` tratava os dois sentidos como `deltaY = 0` → `-12`, comprimindo os canais
tanto para frente quanto para trás. Agora um helper `wheelDelta` usa o eixo dominante
(`|deltaX| > |deltaY| ? deltaX : deltaY`) e mantém o sentido:

- **Shift + scroll para frente** (`deltaY > 0` ou `deltaX > 0`): comprime a largura dos cards em
  12 px por passo (172 → 160 → … → mínimo 78 px).
- **Shift + scroll para trás** (`deltaY < 0` ou `deltaX < 0`): descomprime/expande em 12 px por
  passo (até 280 px).
- `delta` zero não altera nada; o wheel sem `Shift` continua controlando a altura do mixer
  (frente reduz 12 px, trás aumenta 12 px).

Validado no binário release recompilado (`10.169.128 bytes`): novo cenário de harness
`test_shift_wheel.js` com **13 verificações ok, 0 erros de JS** (deltaY, deltaX com deltaY=0,
limites 78/280, eixos mistos, delta zero e wheel normal), os 9 cenários anteriores continuam
passando, `cargo test --lib --release` **13 ok + 2 ignorados** e E2E de gravação 1080p60
(`frames=150`, `durationMs=2559`, `lateTicks=0`, `composeAvgMs=4,22`, `ok=true`).

---

## 3. Meta de memória

| Cenário | Pico RSS da árvore | Média | Referência V1.1 |
|---|---:|---:|---|
| Repouso, janela aberta (release) | **459 MB** | 439 MB | ≈ 2 GB em uso |
| Gravando 1920×1080@60 | **686 MB** | 597 MB | — |
| Gravando 1280×720@60 com áudio real (`parec`, execução anterior às correções de UI) | **790 MB** | 645 MB | — |

Os três cenários ficam bem abaixo de 2 GB; em repouso o RSS é estável após o carregamento inicial
(≈190 MB do processo Rust + ≈270 MB dos processos WebKitGTK com renderer SHM). Na execução anterior,
com renderer DMA-BUF, o pico em repouso foi 561 MB e gravando 1080p60 foi 778 MB; o build de debug
tinha dado 561 MB em repouso e 662–872 MB gravando 1080p60.

---

## 4. O que NÃO foi verificado / ficou pendente

1. **Captura de tela sem Python**: continua usando `sidecar/capture-helper.py` (Mutter ScreenCast/Portal).
   PipeWire/Portal nativo em Rust é fase 2.
2. **Janela de prévia/projeção (`ui/preview.html`)**: página Tauri escrita (sem Electron), mas a
   abertura automática da janela não foi implementada (`peek_open` retorna `{ok:false, pending:true}`).
   O monitoramento local de áudio ("Monitorar") foi implementado no mixer nativo (`pacat`) e validado
   em E2E com a senoide sintética.
3. **Decodificação nativa de vídeo** para itens de mídia (vídeo/imagem animada) na cena: não implementada.
4. **Preview de webcam no WebView**: a captura é V4L2 no backend e a UI recebe preview JPEG real via
   `webcam_preview_frame` (validado com a câmera virtual Camcore `YU12` em `/dev/video10`, inclusive
   preview ao vivo e gravação na cena); falta validar com webcam física.
5. **Áudio de arquivos** (players de mídia) não foi portado para o mixer nativo.
6. **Bundle `.deb` / empacotamento**: não foi gerado nem testado; foi verificado apenas o binário
   release e suas dependências dinâmicas do sistema (WebKitGTK/GTK).
7. **Captura de janela específica**: o E2E automático usa o monitor primário; manualmente foi
   validada a adição de uma janela pelo diálogo (recorte da janela do próprio app via stream do
   monitor, em `ui-captura-aplicada.png`), mas o caminho alternativo `x11`/`ffmpeg x11grab` não foi
   exercitado.
8. **SRT/MPEG-TS, RTMPS e outras plataformas além do RTMP local**: o mapeamento de URL existe no
   código, mas só o RTMP local foi testado.
9. **Hardware de GPU/NVIDIA**: com o renderer DMA-BUF, o `gstglcontext` do WebKitGTK registrava
   `trap divide error` em `libnvidia-eglcore.so` e a janela podia ficar preta (corrigido em §2.5 com
   `WEBKIT_DISABLE_DMABUF_RENDERER=1`; após a correção não houve novo trap nas execuções). O preview
   continua limitado a 12 fps para não depender da GPU. O comportamento com outras GPUs/drivers não
   foi testado.

---

## 5. Como reproduzir

```bash
cd livecore_studio_V1.2
scripts/audit-electron-deps.sh
scripts/setup-local-build-env.sh            # só se ~/.local/bin/livecore-build-env ainda não existir
source ~/.local/bin/livecore-build-env
scripts/verify-migration.sh                 # build release + seções 1–6 (≈ 3 min)
```

Artefatos (vídeos, FLVs, CSV de RSS, logs) são gravados em `/tmp/livecore-verify/`.

Para abrir a UI manualmente (não precisa mais exportar `WEBKIT_DISABLE_DMABUF_RENDERER`; o binário
define o padrão):

```bash
cd livecore_studio_V1.2/src-tauri
source ~/.local/bin/livecore-build-env
GDK_BACKEND=x11 ./target/release/livecore-studio
```
