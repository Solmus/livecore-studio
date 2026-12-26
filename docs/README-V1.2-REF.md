# Livecore Studio V1.2 — Tauri + motor nativo Rust/FFmpeg

Migração do Livecore Studio V1.1 (Electron/Chromium, ≈ 2 GB de RAM) para uma arquitetura em duas
camadas:

- **Frontend leve**: a UI atual (`ui/index.html`, praticamente idêntica à do V1.1) roda em
  **Tauri 2 / WebKitGTK**, com `window.livecoreAPI` implementado pelo shim `ui/livecore-tauri-shim.js`.
- **Backend nativo (Rust)**: captura (tela/janela via XDG Desktop Portal ScreenCast + PipeWire +
  GStreamer no auxiliar Python; webcam via V4L2), composição (`tiny-skia` + `fontdue`), áudio
  (`parec` + mixagem 20 ms) e saída **60 fps CFR** (H.264/HEVC + AAC 48 kHz estéreo) com aceleração
  por hardware (NVENC / VA-API, detecção e teste automáticos com fallback para `libx264`) entregando
  vídeo RGBA em `stdin` e PCM s16le em `fd 3` para um processo filho `ffmpeg` → MP4 (gravação) ou
  FLV/RTMP, MPEG-TS/SRT (ao vivo), com reconexão automática.

O V1.1 em `../livecore_studio_V1.1` não foi modificado.

## Resultado verificado (binário release, 2026-12-19)

| Verificação | Resultado real |
|---|---|
| Build release | `cargo build --release` sem warnings, binário de ~10,3 MB (debug: 381 MB); `cargo test --lib --release`: **16 testes ok + 4 ignorados** (inclui recorte nativo de captura no compositor, blit fixo e benchmark 1080×1920; ao vivo com hardware real: V4L2, monitoramento e `encoder_hw_smoke`) |
| Processos Chromium/Electron | **0** na árvore do app (sem `--type=renderer/gpu-process/utility/zygote`, sem `electron/chrome/chromium`) |
| RSS em repouso (janela aberta, 12 s) | pico **459 MB**, média 439 MB (livecore-studio 189 MB + WebKitNetworkProcess 51 MB + WebKitWebProcess 218 MB) |
| RSS gravando 1920×1080@60 (8 s) | pico **686 MB**, média 597 MB (inclui ffmpeg ≈ 170 MB) |
| Gravação 1920×1080@60 | **480 quadros** em 8,06 s, `lateTicks=0`, `writeAvgMs=2,72`, `writeMaxMs=32,13`; MP4 416.947 bytes, 8,00 s de vídeo / 8,04 s de áudio (drift 0,040 s); pts 16,666–16,667 ms, **0 buracos**; H.264 60/1 + AAC 48 kHz estéreo; decodifica sem erros |
| Pausa/retomada (6 s com 1,5 s de pausa) | 360 quadros CFR, quadro congelado + silêncio detectado no áudio (`paused=true`) |
| Live RTMP local (6 s, 1280×720) | FLV 822.078 bytes, 6,06 s, 60/1, H.264+AAC, 359 quadros, `reconnects=0` |
| Reconexão automática | receptor derrubado em 2,5 s; log `reconectado (tentativa 1)`, `reconnects=1`; 2º receptor recebeu 943.941 bytes (FLV 7,32 s, 60/1, H.264+AAC) |
| Captura real de tela (Mutter ScreenCast, monitor DP-2 2560×1440 → cena 1280×720) | 299 quadros em 5,05 s, `lateTicks=0`; preview por pull 48/48 |
| Áudio real (`parec`, sem modo sintético) | 299 quadros em 5,03 s, AAC 48 kHz estéreo; microfone ambiente com pico −41,5 dB / RMS −58,8 dB (execução com áudio inalterada) |
| `scripts/verify-migration.sh` (2026-12-19) | **PASS=60 FAIL=0** |
| `scripts/verify-migration.sh --no-build` (2026-12-20, pós-portal/HW) | **PASS=58 FAIL=0** em 14:33; gravação 1080p60 com `hevc_nvenc` (480 quadros, `lateTicks=0`), live/reconexão H.264+NVENC, captura real Mutter (`LIVECORE_CAPTURE_PORTAL=0`) com 299 quadros; RSS em repouso pico 458 MB e gravando pico 1032 MB (limite 2 GB) |
| UI (correções pós-teste) | maximizar/redimensionar sem tela preta (`WEBKIT_DISABLE_DMABUF_RENDERER=1` definido no arranque); miniaturas ao vivo do diálogo Captura e preview de janelas funcionando (`docs/evidencias/ui-*.png`) |
| Webcam virtual Camcore (`/dev/video10`) | captura V4L2 real em `YU12/I420` 720×1280 (também suporta MJPG/YUYV/UYVY/YV12/NV12/NV21/RGB24/BGR24); preview real no diálogo via `createWebcamStream` + `webcam_preview_frame` (JPEGs do backend V4L2 em canvas/`CanvasCaptureMediaStreamTrack`), sem depender do `getUserMedia` nativo do WebKitGTK; E2E: cartão `live:true`, vídeo 360×640, stream promovido à cena e gravação 1920×1080 H.264+AAC (178 quadros, `lateTicks=0`) |
| Combo boxes (`select`) | fundo das listas segue o tema (`data-theme`): `color-scheme: dark/light` + cores explícitas de `option`; no WebKitGTK real, tema escuro computa `rgb(30, 34, 41)` com texto `rgb(241, 243, 245)` e tema claro `rgb(246, 248, 250)` com texto `rgb(24, 28, 34)` |
| Monitoramento local de áudio (botão "Monitorar") | misturador nativo a 50 Hz + `pacat --playback` para a saída escolhida (padrão do sistema ou sink real do PulseAudio/PipeWire listado via `pactl`); Master libera o som, proteção contra realimentação no Desktop; VU meters funcionam mesmo sem gravação/transmissão; E2E com senoide sintética confirmou o tom de 440 Hz na saída padrão (RMS ≈ 0,076 em 3 s) |
| Mixer: menus de contexto e zoom | clique direito em `Som`, `Monitorar`, `Estéreo`, `Roteadores`, `FX` e chips de FX/roteamento abre o menu correspondente (7 tipos verificados em harness WebKitGTK 2.52.6 com backend Tauri simulado, sem erros de JS); ao encolher pelo scroll, os efeitos/roteadores abertos são recolhidos nas combobox primeiro e a altura para no mínimo dos controles visíveis (420 px → recolhe no 5º passo → estável em 227 px, sem overflow, botões/cards visíveis e sem esconder FX; cresce novamente ao rolar para cima). `Shift + scroll` para frente comprime a largura dos canais (172 → 160 → … → mínimo 78 px) e para trás descomprime (até 280 px), inclusive quando o WebKit/GTK entrega o giro em `deltaX` com `deltaY=0` (13 verificações no harness, 0 erros de JS) |
| Camadas: soltar acima/abaixo | arrastar uma camada para a área livre abaixo da última ou acima da primeira posiciona no topo/base (ordem `ABC` → `CAB` → `ABC`, com a ordem visual invertida correta) e a zona inferior de 32% de outro card continua criando pasta com os dois itens |
| Atalhos `F2` / `DEL` / `SHIFT+DEL` | `F2` renomeia camada, pasta, canal da mixer e cena sob o ponteiro na aba CENA; `DEL` abre confirmação com `Excluir` focado e `ENTER` aplica (com `Cancelar` focado, `ENTER` cancela); `SHIFT+DEL` abre `Deseja excluir permanentemente?` com `Cancelar`/`Sim` (`Sim` focado); exclusão normal é restaurada por `CTRL+Z`, a permanente limpa `undoStack`/`redoStack` e não volta por `CTRL+Z` nem `CTRL+SHIFT+Z`; atalhos globais ficam bloqueados com modal aberto (só `Esc` fecha) |
| Tema claro: semáforo de qualidade/bitrate | no tema claro, verde usa `#1f8b4c` (`rgb(31, 139, 76)`) igual ao botão iniciar; as quatro classes (`kbps-green/yellow/orange/red`) computam `text-shadow: none`, `box-shadow: none` e `filter: none` (sem brilho no texto/borda/ponto) |
| Camada de texto estilizada | duplo clique no texto da cena, `F2` ou menu `Editar texto` abre o editor; painel âncora na metade inferior do painel de Camadas com divisor de 1 px e todos os controles (conteúdo, fonte, tamanho, negrito, itálico, cor, contorno, sombra X/Y/desfoque, brilho, alinhamento, maiúsculas/minúsculas); `textStyle` segue no payload da cena e o compositor Rust renderiza preenchimento, contorno, sombra e brilho (testes unitários cobrem 6 famílias de fontes × 4 estilos); editor flutua/arrasta/redimensiona e a camada continua arrastável/redimensionável pelas 8 alças |
| Bordas, corte, máscaras e zoom | `ALT + arrastar` qualquer borda/canto (ou `ALT+CTRL` simétrico) aplica o recorte como janela não destrutiva: o contorno, as 8 alças e o `crop` acompanham a área visível; arrastar para fora reduz/zera o crop e reexpõe o conteúdo; máscaras (círculo, triângulo, estrela) e molduras usam o mesmo contorno; zoom normal pelos cantos escala proporcionalmente e preserva a proporção do crop sem aplicar novo corte. Harness WebKitGTK: 33 verificações ok, 0 erros de JS; compositor Rust `crop_is_visible_window_over_full_content` ok; E2E 1080p60 ok (`frames=150`, `durationMs=2557`, `lateTicks=0`) |
| Regressão E2E pós-lote final | binário release recompilado: gravação 1920×1080@60 + AAC, `frames=150`, `durationMs=2559`, `lateTicks=0`, `composeAvgMs=4,22`, `ok=true`; `ffprobe` confirma H.264 60/1 (2,500 s) + AAC 48 kHz estéreo (2,540 s) |
| Portal XDG ScreenCast + PipeWire (2026-12-20) | `capture-helper.py` reporta `backend=portal-pipewire`, portal v5 com `sourceTypes=7`, `supportsRestoreToken=true`, `persist_mode=2`; `sources` devolve 1 monitor + 3 cartões do seletor (`unified`/`monitor`/`window`); `restore_token` persistido em `~/.config/livecore-studio/portal-screencast.json` (modo 0600); `acquire` abre o seletor nativo do GNOME na frente do Livecore (que permanece sempre visível, sem se minimizar sozinho; ao fechar o seletor o foco volta à janela principal) e `release` cancela o diálogo; a própria janela do Livecore é filtrada das fontes (`is_own_window`/`own_process_ids`) |
| Modo ocioso / desempenho em jogo (2026-12-20) | App ocioso com uma captura 1080p no palco consumia ~2,4 núcleos (LiveCore 80% + WebKit 89% + auxiliar 77%). Causas corrigidas: pipeline do auxiliar em 60 fps com `always-copy=True` (agora `FpsThrottle` antes de converter/encodar, `videorate` antes do `videoconvert` e `always-copy=false`), decodificação JPEG→RGBA no Rust sem sessão, canvas 1080p e `transition: height 0.09s` no `.vu-fill` que mantinha o WebKit repintando a 60 fps. Medição integrada (E2E ocioso em foco, captura ativa 1280×720, áudio sintético): app 5,7% + auxiliar 9,7% + WebKit 10,5% = **0,26 núcleo**; com perfil 1080p (auxiliar a 10 fps) ~0,3–0,35 em foco. Diagnóstico em jogo mostrou que excluir a captura devolvia os ~300 fps: o custo restante era o Mutter ainda produzindo/compondo quadros PipeWire mesmo com o auxiliar descartando-os. Agora, ocioso sem foco ou minimizado, o pipeline do portal é **suspenso** mantendo a sessão/restore token (sem consumidor PipeWire o Mutter para de compor/copiar quadros) e retomado ao voltar o foco ou iniciar sessão, sem reabrir o seletor; auxiliar roda com `nice 10`. Com a captura suspensa o consumo cai ao patamar sem captura: app ~3–5% + WebKit ~8–11% (**~0,11 núcleo**) e o jogo não disputa mais GPU com o ScreenCast. `scripts/verify-migration.sh --no-build` em 16:07: **PASS=58 FAIL=0** (captura real 298 quadros, `lateTicks=0`) |
| Aceleração por hardware (2026-12-20) | `encoder_hw_smoke`: padrão escolhe `h264_nvenc [HW]`; `LIVECORE_HW_ENCODER=off` → `libx264`; `LIVECORE_HW_ENCODER=vaapi` (sem driver VA-API no NVIDIA) falha no probe e cai para `libx264`; E2E de gravação 1280×720 com captura real (Mutter legado, `LIVECORE_CAPTURE_PORTAL=0`): 299 quadros em 5,2 s, `lateTicks=0`, `writeAvgMs=1,37`, `hevc_nvenc [HW]`, `fallback=null`, MP4 HEVC `hvc1` 60/1 + AAC 48 kHz |
| Configuração de gravação + composição em resolução de saída (2026-12-20) | Modal “Configurar Gravação” (menu Gravação + botão direito em Gravar), perfis Desempenho/Equilibrado/Qualidade, FPS 10–60, resolução de saída, encoder/codec/preset, CRF/CQ, GOP, áudio e pasta com `dialog_pick_dir`; persistido em `settings.json`; teste `encoder_custom_record_params_smoke` (320×180→160×90, 30 fps, x264 ultrafast, GOP 1 s, áudio 96 kbps, verificado por `ffprobe`). Gravação em 720p compõe direto em 1280×720 (`composeAvgMs` 12,1→5,9 ms, `writeAvgMs` 4,1→1,25 ms no E2E com captura 1080p) e reduz a taxa de captura para o FPS da sessão |
| Verificação final pós-configuração de gravação (2026-12-20) | `cargo test --lib --release`: **16 ok + 4 ignorados**; `OUT=/tmp/opencode/verify_final scripts/verify-migration.sh --no-build`: **PASS=58 FAIL=0** — gravação 1080p60 `hevc_nvenc` com 480 quadros, `lateTicks=0`, `writeAvgMs=2,86`, pausa/retomada 361 quadros, live/reconexão 357 quadros, captura real 298 quadros; RSS em repouso pico 449 MB e gravando pico 1011 MB (limite 2 GB) |
| Zoom/pan da área live (2026-12-20) | Palco em wrapper com tamanho escalado (`#canvasStageWrap`) e rolagem correta; scroll sem modificador faz zoom mantendo sob o ponteiro o mesmo ponto da live (ancoragem verificada em WebKitGTK: erro < 1 px), `+`/`-` usam o ponteiro quando sobre a área; `Shift+scroll` e `Ctrl+Shift+scroll` deslizam horizontalmente alcançando os cantos; `Ctrl+0`/indicador fazem Auto-Fit sem cap de 1,5×, ocupando a área útil entre painéis e mixer e centralizando sem barras (harness: 90% em viewport 900×533 → palco 864×486, `scrollWidth=clientWidth`, `scrollLeft=0`) |

| Caminho padrão CPU + NVENC (2026-12-21) | `LIVECORE_GPU` passou a ser **opt-in**: sem a variável, o motor usa composição em CPU + `hevc_nvenc`/`h264_nvenc` (foi o caminho que deixou o CS2 fluido no teste real, ~180 fps gravando). E2E padrão 1280×720@60: 207 quadros HEVC, `lateTicks=0`, `composeAvgMs≈7,8`, `writeAvgMs≈2,3`, MP4 60/1 + AAC 48 kHz decodificando sem erros. O pipeline GPU zero-copy continua disponível apenas com `LIVECORE_GPU=1` |
| Caminho GPU zero-copy opt-in (2026-12-20/21) | Com `LIVECORE_GPU=1`: gravação HEVC 1920×1080@60 com captura real (304 quadros, drift A/V 0,073 s, decodificação limpa, `lateTicks=0`), pausa GPU (1,5 s de silêncio + vídeo CFR), live RTMP H.264 1280×720@60 (311 quadros) e atualização de cena ao vivo sem reiniciar o encoder (teste 7 do `verify-migration.sh`, PASS=82 FAIL=0) |
| Resolução da prévia do palco (2026-12-21) | Seletor na interface com opções **640×360 (360p)**, **854×480 (480p)**, **1280×720 (720p, padrão)**, **1920×1080 (1080p)** e **2560×1440 (2K QHD)**, disponível na janela **“Nova Sessão — Escolha um Template Inicial”** (logo abaixo de Resolução) e no **menu de contexto das abas de cena** (“Resolução da Prévia do Palco (W×H)…”). Persistido em `settings.json` como `previewResolution`. Afeta apenas o canvas/stream da prévia no palco: composição, gravação e transmissão seguem na resolução da cena/saída. O auxiliar de captura permanece no perfil 1920×1080 para 360p–1080p e sobe para 2560×1440 somente em 2K (com troca a quente via `set_profile` sem derrubar a sessão de gravação). Validado em harness WebKitGTK (0 erros: modal de template, menu de contexto, persistência/restauração, redimensionamento imediato do canvas 1280×720→1920×1080→2560×1440→640×360 e chamadas `setCaptureProfile`) e em E2E real (a seguir) |
| Verificação final pós-seletor (2026-12-21) | `cargo build --release` sem warnings; `cargo test --lib --release`: **16 ok + 4 ignorados**; `OUT=/tmp/opencode/verify-clean scripts/verify-migration.sh --no-build`: **PASS=82 FAIL=0** (testes 1–5 no CPU padrão; 6–7 com `LIVECORE_GPU=1`); E2E real de captura + gravação com prévia em **2K** (auxiliar 2560×1440 → MP4 HEVC 1280×720@60, 299 quadros, `lateTicks=0`, `composeAvgMs=6,43`, `writeAvgMs=1,5`, AAC 48 kHz estéreo, decodificação limpa) e em **360p** (auxiliar 1920×1080 → mesmo MP4 1280×720@60, 299 quadros, `lateTicks=0`, `composeAvgMs=6,19`, `writeAvgMs=1,21`); nenhum `capture-helper.py` órfão |

### Caminho GPU zero-copy (2026-12-20)

O caminho GPU zero-copy é **opt-in** (`LIVECORE_GPU=1`), porque em teste real com CS2 o compositor
CPU + NVENC deixou o jogo mais fluido. Quando habilitado, e a cena tem exatamente uma captura de
tela/janela (sem webcam), o motor usa o caminho estilo OBS: `pipewiresrc` importa o DMA-BUF direto na GPU (`glupload`), o
`glvideomixer` compõe a captura + camadas RGBA da cena (fundo, textos, imagens, molduras, recortes),
o NVENC gera H.264/H.265 Annex B e o Rust usa o FFmpeg apenas como muxer/áudio (`-c:v copy` + AAC no
fd 3). Nenhum quadro capturado passa pela CPU; o preview JPEG em resolução cheia continua no ramo
separado (~12 fps). Edições de cena/geometria são re-renderizadas em RGBA e aplicadas via `appsrc ->
imagefreeze` sem reiniciar o NVENC/muxer; a pausa congela o último quadro no próprio mixer e silencia
o áudio. Falhas de negociação/GL/NVENC ou cenas sem captura única voltam automaticamente ao compositor
CPU (que permanece intacto). O padrão sem variável é CPU; `LIVECORE_GPU=1/on/true/gpu/nvenc` habilita
o caminho GPU experimental para validação.

Validado em 2026-12-20: gravação HEVC 1920×1080@60 + AAC com captura real (5,08 s de vídeo / 5,14 s
de áudio, drift 0,057 s, 305 quadros, `lateTicks=0`, decodificação limpa), pausa GPU (1,5 s de silêncio
e vídeo CFR contínuo), live RTMP H.264 1280×720@60 (311 quadros, 12,3 MB recebidos), atualização de
cena durante gravação GPU (fundo azul→verde e geometria da captura mudaram sem reiniciar o encoder) e
`scripts/verify-migration.sh` com o teste 7 dedicado. Observação: a seleção interativa do seletor XDG
Portal para o caminho GPU ainda depende de teste manual na UI (o pipeline é o mesmo `GpuRuntime` do
monitor legado já validado); trocar ao vivo para uma cena com outra fonte de captura não é suportado
no pipeline GPU (mantém a composição anterior até a sessão terminar).

Evidências (logs e CSV reais): [`docs/evidencias/`](docs/evidencias). Relatório completo com a
separação entre verificado e pendente: [`docs/RELATORIO-FINAL.md`](docs/RELATORIO-FINAL.md).

## Estrutura

```
livecore_studio_V1.2/
├── ui/                  index.html (patch mínimo), livecore-tauri-shim.js, livecore-tauri-engine.js, preview.html
├── src-tauri/           crate Rust (lib.rs, cmd.rs, capture/, audio/, compose/, engine/) + tauri.conf.json
├── sidecar/             capture-helper.py (Mutter ScreenCast/Portal, reutilizado do V1.1)
├── scripts/             audit-electron-deps.sh, setup-local-build-env.sh, measure-rss.sh, verify-migration.sh
└── docs/                MIGRACAO-TAURI-RUST.md, INVENTARIO-DEPENDENCIAS-ELECTRON.md, RELATORIO-FINAL.md, evidencias/
```

Detalhes de arquitetura e decisões técnicas: [`docs/MIGRACAO-TAURI-RUST.md`](docs/MIGRACAO-TAURI-RUST.md).

## Requisitos (Linux)

- `ffmpeg`/`ffprobe` no PATH (codificação H.264/AAC e RTMP/TS).
- WebKitGTK 4.1 + GTK3 (dev para compilar; runtime para executar), Rust stable (edition 2021).
- Em tempo de execução: `parec` e `pacat` (PulseAudio/PipeWire, pacote `pulseaudio-utils`) para captura e monitoramento de áudio, `python3` + `capture-helper.py`
  para captura de tela/janela e `/dev/video*` (V4L2) para webcam.
- Captura de tela no GNOME/Wayland: `xdg-desktop-portal` + `xdg-desktop-portal-gnome`
  (`org.freedesktop.portal.ScreenCast`), Python `gi` (Gio/GLib) e GStreamer 1.x com os elementos
  `pipewiresrc`, `videoconvert`, `videoscale`, `videorate`, `capsfilter`, `jpegenc` e `appsink`.
  Sem o portal, o auxiliar cai para o ScreenCast privado do Mutter / X11.
- Aceleração de vídeo (opcional): FFmpeg com `h264_nvenc`/`hevc_nvenc` (NVIDIA) ou
  `h264_vaapi`/`hevc_vaapi` + `/dev/dri/renderD*` (VA-API). O motor testa o encoder antes de usar e
  cai automaticamente para `libx264`.
- Sem `sudo`: `scripts/setup-local-build-env.sh` instala o Rust em `~/.cargo` e baixa/extrai um
  sysroot de desenvolvimento em `~/.local/share/livecore-build/sysroot`.

## Instalar o pacote `.deb` (uso diário)

O pacote `.deb` fica na raiz do projeto. Feche o Livecore Studio antes de instalar/atualizar:

```bash
cd "/home/unity/Downloads/LIVECORE STUDIO/livecore_studio_V1.2"
sudo apt install ./livecore-studio_1.2.1_amd64.deb
dpkg -l livecore-studio          # deve mostrar "ii  livecore-studio  1.2.1  amd64"
livecore-studio                  # ou abra "Livecore Studio" no menu do sistema
```

- O `./` antes do nome do arquivo é obrigatório: sem ele o `apt` procura um pacote nos
  repositórios em vez de instalar o arquivo local.
- Execute o comando de dentro da pasta que contém o `.deb` (ou use o caminho completo do arquivo).
- Para regenerar o pacote depois de recompilar (`cargo build --release` em `src-tauri/`):

  ```bash
  scripts/package-deb.sh
  ```

  O script lê a versão de `src-tauri/tauri.conf.json`, embute o binário release atual,
  ícones, atalho `.desktop`, `LICENSE` e este `README.md` em `livecore-studio_<versão>_amd64.deb`.

## Compilar e executar

```bash
source ~/.local/bin/livecore-build-env     # criado por scripts/setup-local-build-env.sh
cd src-tauri
cargo build --release                      # target/release/livecore-studio (~10 MB)
cargo test --lib --release

GDK_BACKEND=x11 ./target/release/livecore-studio
```

O binário define `WEBKIT_DISABLE_DMABUF_RENDERER=1` por padrão quando a variável não está no
ambiente — evita a janela inteira ficar preta no WebKitGTK com drivers NVIDIA (inclusive ao
maximizar). Se quiser controlar o renderer manualmente, exporte `WEBKIT_DISABLE_DMABUF_RENDERER`
antes de abrir (o binário só define o padrão quando a variável não existe no ambiente).
Da mesma forma, o binário define `GDK_BACKEND=x11` (X11/XWayland) por padrão — é o backend
validado para captura, foco e seletor do portal; exporte `GDK_BACKEND=wayland` antes de abrir se
quiser testar o backend nativo Wayland.

Também funciona com os pacotes `-dev` instalados no sistema, sem o sysroot local.

Variáveis: `LIVECORE_LOG=<arquivo>` (log), `LIVECORE_UI_PREVIEW_FPS` (padrão 12),
`LIVECORE_E2E_AUDIO=synthetic` e demais `LIVECORE_E2E_*` para o piloto automático de testes
(lista completa em `docs/MIGRACAO-TAURI-RUST.md`).

Codificação e captura:

| Variável | Efeito |
|---|---|
| `LIVECORE_HW_ENCODER` | `0/off/x264` força `libx264`; `nvenc` tenta só NVENC; `vaapi` tenta só VA-API; vazio = NVENC → VA-API → `libx264` |
| `LIVECORE_VAAPI_DEVICE` | dispositivo VA-API (padrão: primeiro `/dev/dri/renderD*`) |
| `LIVECORE_PRESET` | preset x264 ao vivo (padrão `veryfast`) |
| `LIVECORE_RECORD_PRESET` | preset x264 em gravação (padrão `veryfast`) |
| `LIVECORE_CAPTURE_PORTAL` | `0/off/legacy` desliga o XDG Portal e usa o ScreenCast do Mutter (útil em testes E2E automáticos, pois o portal exige interação no seletor) |
| `LIVECORE_HELPER_NICE` | prioridade (`nice`) do auxiliar de captura (padrão `10`, menor que o jogo/encoder; `0` desliga o ajuste) |
| `LIVECORE_GPU` | `1/on/true/gpu/nvenc` habilita o caminho GPU zero-copy experimental; sem a variável (ou `0/off/false/no/cpu/x264`) usa o compositor CPU + NVENC, que foi mais fluido no CS2 |

## Verificação

```bash
scripts/audit-electron-deps.sh             # inventário somente-leitura do V1.1
scripts/measure-rss.sh --seconds 12        # RSS em repouso + checagem de Chromium/Electron
scripts/measure-rss.sh --seconds 6 --record-ms 8000 --width 1920 --height 1080 --out /tmp/rss-rec
scripts/verify-migration.sh --no-build     # verificação completa (seções 1–7), gera /tmp/livecore-verify
```

## Captura via Portal (GNOME/Wayland) e codificação por hardware

- **Fluxo do seletor nativo**: o diálogo Captura mostra cartões de monitor e de janela/app; ao
  confirmar, o Livecore permanece visível e abre o seletor do GNOME (`ScreenCast.Start`) na frente
  dele (sem se minimizar sozinho; ao fechar o seletor, o foco volta à janela principal) e
  captura direto a fonte escolhida pelo PipeWire (sem recorte do monitor). A composição
  janela-alvo + webcam sobreposta continua valendo mesmo com o Livecore em tela cheia; a própria
  janela do Livecore é excluída da lista de fontes e do stream. O `restore_token` retornado é salvo
  em `~/.config/livecore-studio/portal-screencast.json` (0600) e reutilizado quando disponível.
- **Fallback automático de encoder**: o motor lista os encoders do FFmpeg, testa o candidato de
  hardware (NVENC/VA-API) com um clipe curto e usa o primeiro que passar; se o processo de hardware
  falhar no início da sessão, reabre o FFmpeg com `libx264`, reenvia os últimos quadros RGBA e emite
  `engine-event` `type: "fallback"`. Os campos `encoder`, `hwaccel` e `fallback` aparecem no início
  da sessão, nas estatísticas (`stats`) e no resultado final.
- **Gravação em H.265**: em gravação, a cena com encoder “NVIDIA NVENC H.265” usa
  `hevc_nvenc`/`hevc_vaapi` (tag `hvc1` no MP4) quando o probe passa, caindo para H.264 (`h264_nvenc`
  ou `libx264`) caso contrário. Transmissões RTMP/FLV usam H.264 para compatibilidade.

## Resolução da prévia do palco (captura)

A prévia da captura de tela exibida como miniatura no palco (área útil escalonada) tem resolução
configurável na interface, **sem alterar** a composição, a gravação ou a transmissão — essas
continuam na resolução da cena/saída definida no template/Configurações da Cena:

- **Onde configurar**: na janela **“Nova Sessão — Escolha um Template Inicial”** (campo “Resolução
  da prévia de captura”, logo abaixo de “Resolução”) ou no **menu de contexto das abas de cena**
  (“Resolução da Prévia do Palco (W×H)…”), que abre o modal com o botão **Aplicar**.
- **Opções**: `640×360` (360p — econômica), `854×480` (480p — leve), `1280×720` (720p HD — padrão),
  `1920×1080` (1080p Full HD) e `2560×1440` (2K QHD — máxima).
- **O que muda**: apenas o canvas/stream da UI que alimenta o `<video>` do palco. Reduzir para
  360p/480p/720p diminui decodificação JPEG→`ImageBitmap` e desenho/composição no WebKitGTK; 2K deixa
  a prévia mais nítida, com mais custo de CPU/GPU da interface. O canvas nunca faz upscale além do
  tamanho do quadro recebido (`min(1, pv.w/srcW, pv.h/srcH)`) e arredonda para dimensões pares.
- **Garantia da gravação/transmissão**: o perfil pedido ao auxiliar de captura é
  `{width: max(1920, pv.w), height: max(1080, pv.h), fps: 0, quality: 80}`. Assim, 360p–1080p mantêm
  o auxiliar em 1920×1080 (o mesmo baseline anterior, sem degradar a gravação) e somente o modo 2K
  sobe o auxiliar para 2560×1440. Ao voltar de 2K para ≤1080p o auxiliar retorna a 1920×1080.
- **Troca a quente sem derrubar a sessão**: novo comando `set_profile` do auxiliar (Rust:
  `capture_helper_set_profile`; shim: `setCaptureProfile`). Em monitores legados e X11 o auxiliar
  recria apenas o pipeline JPEG no mesmo cliente/sessão (X11 incrementa a geração e o Rust/UI
  sincronizam `generation_refresh`; `on_helper_frame` atualiza a geração do `FrameSlot` para os
  frames novos não serem descartados). Em sessões XDG Portal, a sessão/seletor é preservada; com o
  pipeline GPU opt-in ativo o novo perfil fica registrado e passa a valer quando o pipeline GPU for
  encerrado/retomado, para não interromper uma gravação em andamento.
- **Persistência**: `previewResolution` em `~/.config/livecore-studio/settings.json` (chave nova na
  mesclagem rasa já existente), carregado em `init()` com `persist:false` e salvo ao confirmar o
  template ou clicar em Aplicar no modal; cancelar não altera a preferência.

Validação funcional (harness WebKitGTK com API Tauri simulada): template com as 5 opções e
preferência restaurada do `settings.json`; Confirmar aplica e salva `previewResolution`; menu de
contexto da aba de cena exibe a resolução atual no rótulo, abre o modal, aplica, persiste e mostra
toast (“Prévia do palco: W×H. Gravação/transmissão mantêm a resolução da cena.”); com feed ativo o
canvas foi de 1280×720 para 1920×1080 ao pedir 2K (sem upscale antes do quadro 2K), para
2560×1440 ao receber o quadro 2K, reduziu imediatamente para 640×360 ao escolher 360p (auxiliar
voltando a 1920×1080) e voltou a 1920×1080 em 1080p sem chamada extra ao auxiliar. Todos os testes
de UI terminaram com 0 erros de JS.

Validação E2E real (binário release, CPU + NVENC padrão, captura real Mutter com
`LIVECORE_CAPTURE_PORTAL=0`, áudio sintético, cena/saída 1280×720@60, 5 s de gravação, com
`XDG_CONFIG_HOME` temporário contendo apenas `previewResolution`):

| `previewResolution` | Perfil pedido/entregue pelo auxiliar | MP4 gravado | Quadros / `lateTicks` | `composeAvgMs` / `writeAvgMs` |
|---|---|---|---|---|
| `2560x1440` (2K) | 2560×1440 (quadro-fonte 2560×1440) | HEVC 1280×720, 60/1, AAC 48 kHz estéreo, decodificação limpa | 299 / 0 | 6,43 / 1,50 |
| `640x360` (360p) | 1920×1080 (quadro-fonte 2560×1440) | HEVC 1280×720, 60/1, AAC 48 kHz estéreo, decodificação limpa | 299 / 0 | 6,19 / 1,21 |

Ou seja, subir a prévia para 2K não muda a resolução, o codec nem o CFR da gravação: apenas o
auxiliar passa a entregar quadros 2560×1440 e o canvas da UI pode exibi-los em 2K. Em 360p o custo
de captura/decodificação cai para o baseline 1080p e o canvas da UI fica em 640×360. A composição em
CPU para a saída 1280×720 teve diferença de ~0,24 ms entre os dois extremos.

## Modo ocioso (desempenho em jogos)

Antes, deixar o Livecore aberto com uma captura no palco (sem gravar/transmitir) custava
~2,2 núcleos: o auxiliar convertia/codificava a tela a 60 fps, o Rust decodificava todo JPEG para
RGBA sem ninguém consumir e o WebKit redesenhava o canvas 1080p a 60 fps.

- **Demanda de captura** (`CaptureHub::apply_demand`): sessão de gravação/transmissão ativa =
  60 fps + decodificação RGBA; app em foco sem sessão = 10 fps sem decodificar; ocioso sem foco
  (jogo em primeiro plano) ou minimizado = **pipeline do portal suspenso** (mantendo a sessão e o
  restore token); no caminho legado Mutter/X11 o auxiliar fica em 3 fps (sem foco) ou 1 fps
  (minimizado). A troca é feita ao vivo pelo comando `tune` (`fps` + `suspend`), **sem reabrir o
  seletor do portal**.
- **Suspensão real do ScreenCast** (`PortalStream.suspend/resume`): o `FpsThrottle` já cortava a
  CPU do auxiliar, mas o Mutter continuava compondo/copiando quadros a 60 fps porque havia um
  consumidor PipeWire ativo (diagnóstico do usuário: excluir a captura devolvia ~300 fps no jogo).
  Sem foco/minimizado e sem sessão, o pipeline (`pipewiresrc` incluso) é destruído — sem consumidor
  o Mutter para de gerar quadros — enquanto a sessão do portal continua viva. Ao voltar o foco ou
  iniciar gravação/transmissão, `resume` chama `OpenPipeWireRemote` de novo e recria o pipeline no
  mesmo node/sessão (sem seletor). Testado com sessão real do portal: 0 quadros enquanto suspenso,
  retomada no mesmo node/sessão e quadros JPEG válidos de volta. O auxiliar também sobe com
  `nice 10` por padrão (`LIVECORE_HELPER_NICE` sobrescreve).
- **Custo só na taxa efetiva** (`capture-helper.py`): `FpsThrottle` descarta o excedente com um
  pad probe logo na saída do `pipewiresrc` (antes de `videoconvert`/`videoscale`/`jpegenc`), o
  `videorate` vem antes da conversão e o `pipewiresrc` usa `always-copy=false` (DMA-BUF só é
  copiado/convertido nos quadros que passam). Medido no monitor 2560×1440 → saída 1920×1080:
  60 fps ≈ 85–100%, 10 fps ≈ 18–20%, 3 fps ≈ 6–9%, 1 fps ≈ 3–4%.
- **Lado Rust/UI**: `decoder_loop` só decodifica JPEG→RGBA com sessão ativa (o preview do palco
  puxa o JPEG direto pelo `capture_frame`); o canvas de pré-visualização respeita a resolução
  escolhida para a prévia (padrão 1280×720; opções de 360p a 2K — o motor continua usando os
  quadros 1080p/2K originais para gravar/transmitir).
- **Causa oculta no WebKit**: `.vu-fill` tinha `transition: height 0.09s linear` e era atualizado
  a ~9 Hz; a transição ficava praticamente contínua e mantinha o `WebKitWebProcess` em 78–89% de
  CPU mesmo com o app parado. A transição foi removida (o WebKit caiu para ~19% só com isso) e o
  VU passou a ser atualizado em passos: 60 ms durante gravação/transmissão, 240 ms (~4 Hz) com o
  app em foco e ocioso, 900 ms (~1 Hz) sem foco, e ignorado com `document.hidden`. O
  `engineTick` também é por tempo ocioso: 250 ms focado, 500 ms sem foco e 1 s oculto; o palco não
  desenha oculto e o preview de webcam cai para 400 ms.
- **Medição integrada (E2E ocioso em foco, captura 1280×720, áudio sintético)**: app 5,7% +
  auxiliar 9,7% + WebKit 10,5% = **0,26 núcleo** (contra ~2,4 núcleos do app antigo). Com o perfil
  real 1920×1080 o auxiliar fica ~18–20% a 10 fps (total ~0,3–0,35 núcleo em foco). Sem foco (jogo
  em primeiro plano) ou minimizado, o pipeline do portal fica suspenso: o total cai ao patamar sem
  captura medido no E2E (app ~3–5% + WebKit ~8–11% ≈ **0,11 núcleo**) e o Mutter para de compor
  quadros para o ScreenCast.

## Configuração de gravação e custo em jogos

A gravação é configurável pela UI e persistida em `settings.json` (`recordSettings` e `recordingsDir`):

- **Acesso**: menu superior **Gravação** (Iniciar / Pausar ou Retomar / Parar / Configurar… / Abrir
  local de gravação) ou clique direito no botão **Gravar** (e no botão **Parar**).
- **Modal “Configurar Gravação”** (tema da UI, tooltips imediatos ao passar o mouse, `slider` +
  campo numérico sincronizados): perfis rápidos (**Desempenho** 30 fps/720p/NVENC p1/qualidade 23;
  **Equilibrado** 60 fps/nativo/p4/q22; **Qualidade** 60 fps/nativo/p6/q18), resolução de saída
  (`native`, `1920×1080`, `1280×720`, `854×480`, `640×360`; 2K/4K ficam para uma próxima etapa), codificador (`auto`, `nvenc`,
  `vaapi`, `x264`), codec (`hevc`/`h264`), preset NVENC (`p1`–`p7`) ou x264
  (`ultrafast`–`veryslow`), FPS (10–60), qualidade CRF/CQ (0–51), GOP (1–10 s), áudio AAC
  (64–320 kbps) e pasta de saída (campo + “Escolher…” via `dialog_pick_dir`, o diálogo nativo de
  pastas do Tauri).
- **Motor**: o FPS da sessão (30/60) também comanda a captura (auxiliar/portal pedem a mesma taxa,
  metade do custo de JPEG/PipeWire em 30 fps); a composição é feita **direto na resolução de saída**
  (`Composer::render_into_target`), sem compor em 1080p e escalar no FFmpeg; `-r` de entrada/saída,
  `-g = fps × gopSeconds`, `-b:a audioKbps` e `-vf scale` (quando a resolução nativa é escolhida com
  `scaleW/scaleH` explícitos) seguem os parâmetros da sessão. Transmissão ao vivo continua fixa em
  60 fps CFR.
- **Custo medido no CS2 deathmatch (RTX 5060, captura portal tela cheia 1080p, áudio sintético)**:
  perfil 30 fps/720p/NVENC p1 — baseline ~297 fps; durante a gravação ~242 fps (~289 depois), com
  `composeAvgMs≈12,1` / `writeAvgMs≈4,1`, auxiliar 41% + app 70% + ffmpeg 23% de CPU e NVENC 1–2%
  (ainda compondo em 1080p e escalando no FFmpeg). Com a composição direta em 1280×720 o mesmo
  E2E caiu para `composeAvgMs≈5,97` / `writeAvgMs≈1,27` (359 quadros, `lateTicks=0`, HEVC 1280×720
  30/1 + AAC 160 kbps, 12,02 s); ver `docs/MIGRACAO-TAURI-RUST.md` §12.

## Zoom e navegação da área live

- **Roda do mouse** sobre a área live: zoom mantendo sob o ponteiro o mesmo ponto da cena.
- **`+` / `-`**: aumentam/diminuem o zoom usando a posição do ponteiro (ou o centro da área visível).
- **`Shift + scroll` / `Ctrl + Shift + scroll`**: deslizam horizontalmente a área live com as
  ferramentas, alcançando objetos nos cantos mesmo com a cena ampliada.
- **`Ctrl + 0`** (ou clicar no indicador de zoom): Auto-Fit que enquadra a área útil entre painéis e
  mixer, centralizada e sem barras de rolagem.
- **`Ctrl + scroll`**: rolagem vertical da área live.

## Solução de problemas

- **Janela do jogo congela na transmissão (webcam continua normal):** no Mutter, o stream
  `RecordMonitor` deixa de entregar quadros quando uma janela XWayland em tela cheia entra em
  *direct scanout* (mutter#3074). O auxiliar de captura passou a usar `RecordArea` (com fallback
  para `RecordMonitor`), que continua recebendo quadros nesse estado. A janela capturada é
  recortada nativamente no compositor Rust via `captureCrop` (retângulo normalizado enviado pela
  UI), sem reencodar/recortar na CPU antes do blit; a composição 1080×1920 com captura + webcam
  caiu de ~90 ms para ~9,5 ms por quadro. Se o fallback `RecordMonitor` for usado (Mutter sem
  `RecordArea`), prefira o jogo em modo janela sem borda.
- **Tela preta, sessão encerrada e necessidade de novo login:** não é falha do app; é o
  `gnome-shell` sendo encerrado pelo OOM killer. A extensão **Blur my Shell** v80 tem vazamento
  de memória/VRAM do `gnome-shell` durante screencast no GNOME 50 + NVIDIA
  (aunetx/blur-my-shell#1374). O motor agora monitora o RSS do `gnome-shell`: avisa na interface
  quando a extensão está ativa ou a memória sobe, e encerra a sessão de forma limpa antes de o
  sistema derrubar a área de trabalho. Recomendação: desative ou atualize a extensão Blur my
  Shell em *Extensões do GNOME* antes de transmitir.

## Pendências conhecidas (fase 2)

Captura de tela 100% nativa em Rust (o Portal ScreenCast + PipeWire/GStreamer já funciona via
`sidecar/capture-helper.py`), janela de prévia/projeção (`preview.html` já existe; `peek_open` ainda
responde `pending`), decodificação nativa de vídeo para itens de mídia, áudio de arquivos na cena e
validação da captura V4L2 com webcam física (a câmera virtual Camcore `YU12` já foi validada).
