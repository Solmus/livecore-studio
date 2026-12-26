# Próximos passos — Livecore Studio V1.5 (GTK4)

> **Nota (2026-12-26):** este documento foi escrito no início da V1.5 (2026-12-23). Grande parte
> do roadmap já foi implementada; o estado atual, os recursos entregues e a otimização de RAM
> (pausa temporária do Rygel em `src/sysopt.rs`) estão documentados no `README.md` e no
> `TUTORIAL-IMPLEMENTACAO-IA.md`. Mantém-se aqui o plano original e os critérios de aceite dos
> itens ainda em aberto.

Atualizado em 2026-12-23. Este arquivo registra o que já foi entregue na V1.5 e os próximos
passos combinados com o usuário. O `index.html` continua sendo apenas referência de protótipo e
não deve ser alterado.

## Estado atual (resumo)

- App GTK4/Rust somente de interface (`cargo build --release` sem warnings, binário
  `target/release/livecore-studio`). Captura, gravação, live e VUs ainda não têm motor.
- **Atalhos de teclado — fase 1 implementados** em `src/main.rs`:
  - `ESC`: cancela edições inline/edição de texto e limpa a seleção.
  - `F2`: edita o texto no palco (camada Texto) ou renomeia a camada inline (demais camadas).
  - `Delete` / `Shift+Delete`: abre o diálogo de confirmação de exclusão (“Confirmar Exclusão” /
    “Exclusão Permanente”; o permanente não entra no histórico de Desfazer).
  - Setas: movem a camada selecionada (1 px; `Shift` = passo maior). `Ctrl+Z` desfaz,
    `Ctrl+Shift+Z` / `Ctrl+Y` refazem.
  - `[` / `]`: sobem/descem uma camada na ordem; `Shift+[` / `Shift+]`: movem para o topo/base.
  - `+` / `=`, `-`, `Ctrl+0`: zoom do palco (100% → até 400%, mínimo 40%) com pan pelo botão do
    meio quando ampliado.
  - `Alt+F`, `Alt+Y`, `Alt+M`: exibem/ocultam Ferramentas, Camadas e Mixer de Áudio.
  - `Alt+E`: restaura os painéis + layout padrão (100%) e confirma.
  - `Alt+I`: alterna “Ícones + Textos” → “Somente ícones” → “Somente textos”.
  - `Alt+J`: alterna a “Escala” da barra superior.
  - `Alt+Ç`: alterna tema Claro/Escuro.
  - `Alt+1`..`Alt+5`: ativa as cenas correspondentes na barra de cenas.
  - Atalhos anunciados nos menus (`Alt+G`, `Alt+C`, `Alt+S`, `Alt+A`, `Alt+T`, `Alt+P`, `Alt+N`,
    `Alt+X`, `Alt+R`, `Alt+H`, `Alt+K`, `Alt+L`, `Alt+U`, `Ctrl+E` etc.) são lidos dos próprios
    itens dos menus para não divergirem dos rótulos exibidos.
  - Com o foco em campo de texto (`Entry`/`TextView`/`SpinButton`), os atalhos globais ficam
    bloqueados (exceto `ESC`, que cancela a edição).
- Diálogos modais fecham com `ESC`; diálogos informativos e de confirmação aceitam `Enter` no
  botão padrão.
- Já existiam: menu de contexto unificado, seleção múltipla, arrastar/redimensionar com prévia,
  renomear/duplicar/ocultar/excluir camadas, reordenar, alinhar, posicionar, filtros, undo/redo
  com histórico de 60 passos, painel de cenas e portal GNOME.

## 1. Janela Configurações

Hoje o menu **Configurações** (`Alt+H`, `Alt+K`, `Alt+L`, `Alt+U`, escala e reset) abre apenas
diálogos informativos/`choice_dialog` e alterna flags em memória. Próximo passo: transformar em
uma janela/modal real de configurações, com valores aplicados ao vivo, persistidos e restaurados
no próximo arranque.

Itens mínimos:

- **Idioma**: PT-BR / EN-US (atualmente `language_pt` só troca o rótulo em memória).
- **Cor de destaque dos botões (RGB / pastéis)**: seletor com prévia (Coral padrão `#e05a47`,
  Azul, Verde, Violeta, Âmbar, Rosa, Ciano) aplicando a classe de destaque via CSS dinâmico.
- **Fontes do sistema**: Inter / Ubuntu / JetBrains Mono, aplicadas à interface.
- **Estilo de ícones**: Vetor Vazado ↔ Vetor Preenchido (reaproveitar `icon_outline`/`Alt+U`).
- **Escala da Interface e Textos**: sincronizada com o seletor “Escala” da barra superior
  (`Alt+J`).
- **Resetar layout padrão do sistema**: mostrar todos os painéis, zoom 100%, escala 100% e
  confirmar (equivalente ao `Alt+E`).
- **Persistência**: gravar em `~/.config/livecore-studio/settings.json` (criar o arquivo/diretório
  com permissão restrita) e carregar no início do app; botões **Aplicar** / **Cancelar** /
  **Restaurar padrões**.

Critérios de aceite: alterar cada opção reflete imediatamente na UI; fechar e reabrir o app mantém
as preferências; `Alt+H`/`Alt+K`/`Alt+L`/`Alt+U`/`Alt+J`/`Alt+E` continuam funcionando e abrem a
mesma janela (ou o campo correspondente).

## 2. Configurações da Live e Configurar Gravação

Hoje os itens “Configurações...” (menu Live), “Configurar...” (Gravação) e “Servidor/Chave”
mostram textos fixos ou diálogos informativos. Próximo passo: criar os dois modais reais abaixo,
com validação, persistência em `settings.json` e integração posterior com o motor.

### 2.1 Configurações da Live

- Servidor de transmissão: YouTube (RTMP/RTMPS), servidor personalizado e autodetecção de
  ingest (latência).
- Chave de transmissão: campo mascarado com botão mostrar/ocultar e copiar; nunca exibir em
  logs.
- Vídeo: cena/canvas (padrão 1920×1080), FPS (padrão 60), encoder (Auto → H.265/NVENC com
  fallback automático H.264/VA-API/libx264), taxa de bits/video bitrate e preset.
- Áudio: codec AAC, taxa 160 kbps, 48 kHz, canais.
- Reconexão automática: ativada, 2 s, 3 tentativas.
- Botão “Testar conexão” (quando o motor existir) e “Salvar”.

Valores atuais de referência no protótipo: Canvas 1920x1080 · 60 FPS · Encoder Auto (H.265 /
NVENC) · Áudio 160 kbps · 48 kHz · Reconexão automática 2 s, 3 tentativas.

### 2.2 Configurar Gravação

- Perfis: Desempenho / Equilibrado / Qualidade.
- FPS de gravação (10–60), resolução de saída e composição já na resolução de saída (ex.: gravar
  em 720p compõe em 1280×720 e reduz a taxa de captura para o FPS da sessão).
- Encoder/codec: `hevc_nvenc` (H.265, tag `hvc1`), `h264_nvenc`, `hevc_vaapi`/`h264_vaapi`,
  fallback `libx264`; preset, CRF/CQ e GOP (intervalo de keyframe em segundos).
- Áudio: bitrate (ex.: 96–320 kbps), 48 kHz, estéreo.
- Pasta de saída com seletor de diretório (`FileDialog`) e padrão de nome do arquivo; botão
  “Abrir local de gravação”.
- Persistência das opções e aplicação ao iniciar uma gravação; botão “Parar” deve encerrar o MP4
  de forma limpa.

Critérios de aceite: abrir ambos os modais pelos menus e atalhos (`Alt+S`, `Alt+T`, `Alt+A`,
`Alt+C` etc.), validar campos, salvar e restaurar preferências; quando o motor de captura/gravação
for integrado, os valores salvos devem ser os usados de fato na sessão.

## 3. Captura econômica na prévia / minimizado (conforme README da V1.2)

Referência: `../livecore_studio_V1.2/README.md` (seções “Caminho GPU zero-copy”, “Captura via
Portal (GNOME/Wayland)” e “Resolução da prévia do palco”, além do registro de “Modo ocioso /
desempenho em jogo”). Meta: a captura e a UI não disputarem CPU/GPU com jogos quando a prévia
está apenas visível/minimizada, mantendo a gravação/live na qualidade configurada.

### 3.1 Motor de captura e composição

- **Padrão CPU + NVENC**: sem variável de ambiente, compor em CPU e codificar com
  `hevc_nvenc`/`h264_nvenc` (ou VA-API quando disponível), com fallback automático para
  `libx264`. Foi o caminho que deixou o jogo fluido no teste real (CS2 ~180 fps gravando).
- **GPU zero-copy opt-in**: somente com `LIVECORE_GPU=1/on/true/gpu/nvenc` usar
  `pipewiresrc → glupload → glvideomixer → NVENC` (captura + camadas RGBA compostas na GPU, sem
  passar quadros pela CPU). Falhas de negociação/GL/NVENC ou cenas sem captura única voltam ao
  compositor CPU.
- **Portal XDG ScreenCast + PipeWire**: manter `restore_token` em
  `~/.config/livecore-studio/portal-screencast.json` (0600) e reutilizar a sessão sem reabrir o
  seletor; excluir a própria janela do Livecore das fontes.
- **Suspender captura quando não há consumidor**: sem foco ou minimizado, suspender o pipeline do
  portal (`PortalStream.suspend/resume`) mantendo a sessão/restore token — sem consumidor
  PipeWire o Mutter para de compor/copiar quadros. Retomar ao voltar o foco ou iniciar
  sessão, gravação ou Live, sem reabrir o seletor.
- **Auxiliar econômico**: `nice 10` (`LIVECORE_HELPER_NICE`, 0 desliga); `FpsThrottle` antes de
  converter/codificar; `videorate` antes de `videoconvert`; `always-copy=false`; perfil do
  auxiliar 1920×1080 por padrão (sobe para 2560×1440 apenas quando a prévia estiver em 2K).
- **Prévia 720p/12 fps** somente com sessão ativa (cap ~12 fps configurável por
  `LIVECORE_UI_PREVIEW_FPS`), sem `gldownload`/`jpegenc` no caminho GPU; decodificação
  JPEG→RGBA apenas quando há sessão. Em repouso/sem sessão, não converter nem enviar quadros.
- **Composição na resolução de saída** e redução da taxa de captura para o FPS da sessão (ex.:
  gravação 720p compõe em 1280×720).
- **Troca a quente de perfil** (`set_profile`): preserva a sessão do portal; em monitores
  legados/X11 recria só o pipeline JPEG com `generation_refresh` e `FrameSlot::set_generation`.

### 3.2 Interface GTK4 e prévia do palco

- **Seletor de resolução da prévia** (360p `640×360`, 480p `854×480`, 720p `1280×720` padrão,
  1080p `1920×1080`, 2K `2560×1440`) no menu de contexto das cenas e/ou nas configurações;
  persistir `previewResolution`. A prévia afeta somente o canvas da UI (nunca faz upscale e usa
  dimensões pares) e não altera a resolução de composição/gravação/transmissão.
- **Renderização econômica**: preferir render CPU (`GSK_RENDERER=cairo`) para a UI e evitar
  animações/repinturas contínuas no palco; desenhar o canvas somente quando chegam quadros novos
  ou há interação.
- **Throttle quando sem foco/minimizado**: pausar timers/animações e reduzir a taxa de
  atualização da UI (VUs, barra de status, relógio) quando a janela estiver minimizada ou sem
  foco; retomar ao voltar o foco. Suspender captura/prévia nesse estado (item 3.1).
- **Sem sessão ativa**: não iniciar captura nem decodificação de prévia; VUs/medidores podem
  ficar ociosos.

Critérios de aceite (quando o motor estiver integrado): em jogo real com o Livecore sem foco ou
minimizado, o consumo cair ao patamar de app sem captura (referência V1.2: ~0,11 núcleo total,
com o Mutter sem compor/copiar quadros PipeWire); gravação 1080p60 HEVC com captura real e
`lateTicks=0`; prévia em 360p–2K funcional sem afetar a gravação; retomar a captura ao voltar o
foco sem reabrir o seletor do portal.
