<div align="center">
  <img src="logo.svg" alt="Livecore Studio Logo" width="96" height="96" />
  <h1>Livecore Studio V1.2.0</h1>
  <p><strong>Estúdio Minimalista, Moderno e Edge-to-Edge de Transmissão e Produção ao Vivo</strong></p>
  <p>
    Motor nativo em <strong>Rust + FFmpeg</strong> &bull; interface <strong>Tauri 2 / WebKitGTK</strong> &bull;
    Linux (<strong>.deb</strong>, Wayland GNOME via Portal + PipeWire e X11/XWayland)
  </p>
  <p>
    <a href="https://github.com/Solmus/livecore-studio/releases/tag/v1.2.0">Baixar o pacote .deb da versão 1.2.0</a>
  </p>
</div>

---

## 📋 Sobre o Projeto

O **Livecore Studio** é um software completo de produção audiovisual e streaming ao vivo projetado
com interface limpa, modular e responsiva (*edge-to-edge*). O foco do aplicativo é oferecer controle
total sobre cenas, camadas, filtros em tempo real e mixagem de áudio com roteamento de efeitos,
mantendo baixo consumo de recursos e alta fluidez em transmissões e gravações.

A versão **V1.2.0** é a migração completa do runtime Electron/Chromium (≈ 2 GB de RAM) para uma
arquitetura em duas camadas:

- **Interface leve**: a UI do Livecore roda em **Tauri 2 / WebKitGTK** (`ui/index.html` +
  `ui/livecore-tauri-shim.js` + `ui/livecore-tauri-engine.js`).
- **Motor nativo em Rust + FFmpeg**: captura (XDG Desktop Portal ScreenCast + PipeWire + GStreamer
  para telas/janelas e V4L2 nativo para webcams), composição do quadro (`tiny-skia` + `fontdue`),
  mixagem/DSP de áudio fora da WebView e saída **60 fps CFR** (H.264/HEVC + AAC 48 kHz estéreo) para
  MP4 ou RTMP/RTMPS/SRT.

O contrato `window.livecoreAPI` e os caminhos de configuração
(`~/.config/livecore-studio/settings.json`) foram preservados.

---

## ✨ Principais Novidades da V1.2.0

### ⚙️ Arquitetura Tauri 2 + Rust/FFmpeg
- **Sem Electron/Chromium**: a árvore de processos do app contém apenas o binário Rust, os processos
  WebKitGTK, o auxiliar de captura quando aplicável e o `ffmpeg` durante gravação/transmissão.
- **Memória**: pico medido de **449 MB em repouso** (janela aberta) e **1.011 MB gravando
  1920×1080@60**, contra ≈ 2 GB do V1.1.
- **Composição nativa** em Rust e codificação via FFmpeg do sistema, com relógio absoluto de 60 Hz
  (sem *stutter* por acúmulo de atraso), pausa/retomada CFR e reconexão automática em lives.
- **Binário único** com UI e auxiliar de captura embutidos (~10 MB), distribuído em `.deb`.

### 🖥️ Captura GNOME/Wayland via XDG Desktop Portal + PipeWire
- **Seletor nativo do GNOME** (`org.freedesktop.portal.ScreenCast`): captura direta da tela ou de
  uma janela específica via PipeWire, sem recorte do monitor e sem miniaturas/prévias paralelas.
- **Composição janela-alvo + webcam sobreposta** funciona mesmo com o Livecore em tela cheia; a
  própria janela do Livecore é excluída das fontes e do stream.
- **Livecore sempre visível**: a janela não se minimiza sozinha ao abrir o seletor nativo do GNOME;
  o seletor abre na frente e, ao fechar, o foco volta para a janela principal. Os diálogos nativos
  do app (pastas e presets) abrem anexados à janela principal.
- **Sessão persistente**: o `restore_token` é salvo em
  `~/.config/livecore-studio/portal-screencast.json` (modo `0600`) e reutilizado quando disponível.
- **Fallback legado** para Mutter ScreenCast/X11 com `LIVECORE_CAPTURE_PORTAL=0`.
- **Captura com baixo custo**: `FpsThrottle` antes da conversão, `videorate` antes do
  `videoconvert`/`videoscale` e `pipewiresrc always-copy=false`.

### ⚡ Codificação com Aceleração por Hardware (NVENC / VA-API)
- **Detecção e teste automáticos**: o motor lista os encoders do FFmpeg e testa o candidato de
  hardware (NVENC ou VA-API) com um clipe curto antes de usar, com cache do resultado.
- **Cadeia de fallback**: `NVENC → VA-API → libx264` (ou conforme a preferência), incluindo fallback
  em tempo real para `libx264` se o encoder de hardware falhar no início da sessão.
- **Gravação**: com NVENC grava em **HEVC/H.265** (`hevc_nvenc`, tag `hvc1`) ou H.264 conforme o
  codec escolhido; com VA-API usa `h264_vaapi`/`hevc_vaapi`; em CPU, `libx264`.
- **Transmissão**: H.264 para compatibilidade com servidores RTMP/RTMPS/SRT.
- **Variáveis de ambiente**: `LIVECORE_HW_ENCODER` (`0`/`x264` força CPU, `nvenc`/`vaapi` força
  preferência), `LIVECORE_VAAPI_DEVICE`, `LIVECORE_PRESET`, `LIVECORE_RECORD_PRESET`.
- NVENC validado em NVIDIA RTX 5060; o caminho VA-API depende de GPU/driver compatíveis e cai para
  `libx264` automaticamente quando indisponível.

### 🎛️ Modo Ocioso e Desempenho em Jogos
- **Sem foco/minimizado e sem sessão**, o pipeline do portal é **suspenso de verdade** (destruído,
  mantendo a sessão/restore token): o Mutter para de compor/copiar quadros e o jogo não disputa mais
  GPU com o ScreenCast. Ao voltar o foco ou iniciar gravação/transmissão, o pipeline é recriado no
  mesmo node/sessão, sem reabrir o seletor.
- **A captura segue a demanda**: FPS da sessão (30/60) comando a taxa do auxiliar/portal; ocioso em
  foco = 10 fps sem decodificar RGBA; sem foco/minimizado = suspenso (ou 1–3 fps no caminho legado).
- **Auxiliar com `nice 10`** por padrão, prioridade menor que jogo/encoder.
- **Medições no CS2 (RTX 5060, captura 1080p)**: baseline ~297 fps; gravando em 30 fps/720p/NVENC p1
  ~242 fps de mediana (~289 fps depois). Com composição direta em 1280×720: `composeAvgMs` caiu de
  12,1 para 5,9 ms e `writeAvgMs` de 4,1 para 1,25 ms.
- **WebKit ocioso**: remoção de transições contínuas no VU, atualização escalonada por foco e
  renderer SHM por padrão (`WEBKIT_DISABLE_DMABUF_RENDERER=1`) para evitar janela preta em drivers
  NVIDIA.

### 🎬 Configuração de Gravação
- **Acesso**: menu superior **Gravação** (Iniciar / Pausar ou Retomar / Parar / Configurar… / Abrir
  local de gravação) ou clique direito no botão **Gravar** / **Parar**.
- **Modal “Configurar Gravação”** com o tema da UI, tooltips imediatos e campos `slider` +
  numérico sincronizados:
  - **Perfis rápidos**: Desempenho (30 fps / 720p / NVENC p1 / qualidade 23), Equilibrado
    (60 fps / nativo / p4 / q22) e Qualidade (60 fps / nativo / p6 / q18).
  - **FPS**: 10–60.
  - **Resolução de saída**: `Nativa` (1080p, resolução da cena), `1920×1080`, `1280×720`,
    `854×480` e `640×360`. Opções menores **compõem direto na resolução final**, sem compor em
    1080p e escalar no FFmpeg. *(2K/4K ficam para uma próxima etapa.)*
  - **Codificador**: automático, NVENC, VA-API ou x264; **codec**: HEVC ou H.264;
    **preset**: NVENC `p1`–`p7` ou x264 `ultrafast`–`veryslow`.
  - **Qualidade (CRF/CQ)**: 0–51; **GOP**: 1–10 s; **áudio AAC**: 64–320 kbps.
  - **Pasta de saída** com o botão **Escolher…** (diálogo nativo do Tauri).
- **Persistência**: preferências salvas em `settings.json` (`recordSettings`, `recordingsDir`).
- **Pausa/retomada**: mantém o arquivo CFR com quadro congelado e silêncio; o MP4 continua válido.

### 🔍 Zoom e Navegação da Área Live
- **Roda do mouse** sobre a área live: zoom **ancorado no ponteiro** (o ponto apontado permanece sob
  o cursor).
- **`+` / `-`**: aumentam/diminuem o zoom usando a posição do ponteiro (ou o centro da área visível).
- **`Shift + scroll` / `Ctrl + Shift + scroll`**: deslocam horizontalmente a área live com as
  ferramentas, alcançando objetos nos cantos mesmo com a cena ampliada.
- **`Ctrl + scroll`**: rolagem vertical.
- **`Ctrl + 0`** (ou clicar no indicador de zoom): **Auto-Fit** enquadrando a área útil entre painéis
  e mixer, centralizada e sem barras de rolagem.

### 🎨 Melhorias de Interface
- **Mixer**: menus de contexto (botão direito) em `Som`, `Monitorar`, `Estéreo`, `Roteadores`, `FX` e
  chips; zoom por scroll que recolhe FX/roteadores antes de limitar a retração; canais com largura
  ajustável (`Shift + scroll`).
- **Camadas**: soltar acima da primeira ou abaixo da última posição; criação de pastas por
  proximidade; renomear com `F2` (camadas, pastas, canais e cenas); excluir com `DEL` e exclusão
  permanente com `Shift + DEL` (sem desfazer).
- **Texto**: editor completo (fonte, tamanho, negrito/itálico, cor, alinhamento, caixa
  alta/baixa, contorno, sombra e brilho) com painel flutuante/redimensionável e renderização
  estilizada no compositor Rust.
- **Tema claro**: semáforo de qualidade/bitrate com contraste corrigido, sem brilhos no texto.
- **Bordas/corte/máscaras**: recorte não destrutivo com `ALT` (ou `ALT + Ctrl` simétrico), máscaras
  (círculo, triângulo, estrela), molduras e zoom proporcional preservando a proporção do corte.

---

## 🛠️ Ferramentas e Recursos

No painel esquerdo (**Ferramentas**) você pode adicionar e configurar camadas de **Vídeo**, **Áudio**
(inclui geração de forma de onda para `.mp3`/`.wav`), **Cam** (webcams V4L2, câmeras virtuais como
o **Camcore Client**, IP Cam HTTP/RTSP), **Imagem**, **Janela**, **Texto** e **Slides** (PDF, PNG,
JPG, GIF, SVG) e **Fundo** (sólido, degradê, chroma key).

- **Cenas e Templates**: múltiplas cenas em abas com reordenação por arrastar e soltar, cores
  identificadoras, duplicação e configurações por cena; templates Horizontal (1920×1080) e Vertical
  (1080×1920).
- **Palco interativo**: seleção múltipla em caixa (*marquee*), guias magnéticas (*snap*), máscara de
  área excedente, ajuste fino por setas e desfazer/refazer (`Ctrl+Z` / `Ctrl+Shift+Z`).
- **Filtros**: LUT, Chroma Key, Color Key, SDR→HDR, correção de cor, nitidez e remoção de ruído
  (acessíveis pelo menu **Filtros** ou duplo clique/clique direito na camada).
- **Mixer de áudio**: canais independentes com faders coloridos, medidores VU, Mudo,
  Monitoramento local (saída padrão ou sink PulseAudio/PipeWire), Mono/Estéreo, dispositivos de
  entrada/saída e roteamento de efeitos na interface.
- **Transmissão**: RTMP/RTMPS, SRT, WebRTC e HLS com perfis para YouTube, TikTok, Restream,
  Meta/Instagram, Facebook, Discord e RTMP personalizado; semáforo de bitrate; chat flutuante;
  reconexão automática.
- **Interface customizável**: temas Claro/Escuro (`Alt+Ç`), escala de 100% a 200% (`Alt+J`), modos
  Ícones+Textos / Apenas Ícones (`Alt+I`) / Textos, painéis retráteis, ocultáveis ou flutuantes e
  layout padrão (`Alt+E`).
- **Espiar Live (`Ctrl+E`)**: janela limpa de prévia sem bordas/controles.

---

## ⌨️ Atalhos de Teclado Principais

| Atalho | Ação |
| :--- | :--- |
| `Ctrl + Z` / `Ctrl + Shift + Z` | Desfazer / Refazer |
| `Ctrl + E` | Abrir / Fechar janela **Espiar Live** |
| `Ctrl + 0` | Enquadrar a área live automaticamente (*Auto-Fit*) |
| Roda do mouse sobre a área live | Zoom ancorado no ponteiro |
| `+` / `-` | Aumentar / Diminuir zoom (no ponteiro ou centro) |
| `Shift + scroll` / `Ctrl + Shift + scroll` | Deslocar horizontalmente a área live |
| `Ctrl + scroll` | Rolar verticalmente a área live |
| `F2` | Renomear camada, pasta, canal da mixer ou cena sob o ponteiro |
| `DEL` / `Shift + DEL` | Excluir (com confirmação) / Excluir permanentemente |
| `ESC` | Fechar janela Espiar ou cancelar modal ativo |
| `Setas` / `Shift + Setas` | Mover camada selecionada pixel a pixel (ou passo acelerado) |
| `[` / `]` (`Shift +` topo/base) | Reordenar camada selecionada |
| `ALT` + arrastar bordas | Modo corte não destrutivo (`ALT + CTRL` espelhado) |
| `ALT + F` / `ALT + Y` / `ALT + M` | Retrair / Expandir Ferramentas, Camadas ou Mixer |
| `ALT + E` | Resetar layout padrão dos painéis |
| `ALT + Ç` | Alternar Tema Claro / Escuro |
| `ALT + J` | Ajuste de escala da interface e textos |
| `ALT + I` / `ALT + U` | Modo de exibição / ícones vazados ou preenchidos |
| `ALT + 1..5` | Alternar rapidamente entre as Cenas 1 a 5 |

---

## 💾 Instalação (Linux — pacote .deb)

Baixe o pacote e o checksum na página de releases:
[github.com/Solmus/livecore-studio/releases/tag/v1.2.0](https://github.com/Solmus/livecore-studio/releases/tag/v1.2.0)

```bash
# Ubuntu/Debian/Linux Mint (instala dependências automaticamente)
sudo apt install ./livecore-studio_1.2.0_amd64.deb

# ou
sudo dpkg -i livecore-studio_1.2.0_amd64.deb
sudo apt -f install

# conferir integridade (opcional)
sha256sum -c livecore-studio_1.2.0_amd64.deb.sha256
```

Depois abra **Livecore Studio** pelo menu de aplicativos ou execute `livecore-studio` no terminal.
O binário define `WEBKIT_DISABLE_DMABUF_RENDERER=1` e `GDK_BACKEND=x11` por padrão (backend validado);
ambas as variáveis podem ser sobrescritas antes de abrir.

**Requisitos de runtime** (o `.deb` já declara as dependências): FFmpeg, Python 3 + PyGObject,
GStreamer 1.x (`pipewiresrc`, `videoconvert`, `videoscale`, `videorate`, `capsfilter`, `jpegenc`,
`appsink`), `xdg-desktop-portal` + `xdg-desktop-portal-gnome`, PipeWire/WirePlumber, `parec`/`pacat`
(`pulseaudio-utils`) e WebKitGTK 4.1 + GTK3. A aceleração por hardware é opcional.

---

## 🔧 Compilar do Código-Fonte

Requisitos de compilação: Rust stable (edition 2021), WebKitGTK 4.1 + GTK3 de desenvolvimento e os
pacotes de runtime acima.

```bash
# Dependências de compilação em Ubuntu/Debian
sudo apt install build-essential pkg-config libwebkit2gtk-4.1-dev libgtk-3-dev \
  libsoup-3.0-dev librsvg2-dev ffmpeg

cd src-tauri
cargo build --release          # gera target/release/livecore-studio (~10 MB)
cargo test --lib --release     # testes unitários e de fumaça do encoder
./target/release/livecore-studio
```

Sem `sudo` para instalar o Rust: `scripts/setup-local-build-env.sh` instala o Rust em `~/.cargo` e
um sysroot de desenvolvimento em `~/.local/share/livecore-build/sysroot`; depois use
`source ~/.local/bin/livecore-build-env` antes do `cargo`.

O pacote `.deb` pode ser montado com `dpkg-deb` a partir do binário release (ícones, `.desktop`,
`README` e `LICENSE` em `/usr/share/`).

---

## ⚙️ Variáveis de Ambiente

| Variável | Efeito |
|---|---|
| `LIVECORE_HW_ENCODER` | `0/off/x264/software/cpu` força `libx264`; `nvenc` tenta NVENC; `vaapi` tenta VA-API; vazio = NVENC → VA-API → `libx264` |
| `LIVECORE_VAAPI_DEVICE` | dispositivo VA-API (padrão: primeiro `/dev/dri/renderD*`) |
| `LIVECORE_PRESET` | preset x264 ao vivo (padrão `veryfast`) |
| `LIVECORE_RECORD_PRESET` | preset x264 em gravação (padrão `veryfast`) |
| `LIVECORE_CAPTURE_PORTAL` | `0/off/false/no/legacy` desliga o XDG Portal e usa o ScreenCast do Mutter/X11 |
| `LIVECORE_HELPER_NICE` | prioridade (`nice`) do auxiliar de captura (padrão `10`; `0` desliga) |
| `LIVECORE_LOG` | arquivo de log de diagnóstico (padrão `~/.local/state/livecore-studio/livecore.log`) |
| `LIVECORE_UI_PREVIEW_FPS` | taxa do preview da captura na UI (padrão `12`) |
| `GDK_BACKEND` / `WEBKIT_DISABLE_DMABUF_RENDERER` | sobrescrevem os padrões `x11` e `1` definidos pelo binário |

---

## 🩺 Solução de Problemas

- **Confirmar o encoder em uso**: o log de diagnóstico mostra o comando FFmpeg iniciado
  (`-c:v h264_nvenc`, `hevc_nvenc`, `h264_vaapi` ou `libx264`) e avisos
  `[ffmpeg] <encoder> (<modo>) indisponível: <motivo>` quando um encoder de hardware é descartado
  no teste.
- **Forçar CPU**: `LIVECORE_HW_ENCODER=0 livecore-studio`.
- **Testar encoder específico**: `LIVECORE_HW_ENCODER=nvenc` ou `LIVECORE_HW_ENCODER=vaapi`
  (sempre com fallback para `libx264`).
- **Verificar suporte do FFmpeg**: `ffmpeg -hide_banner -encoders | grep -E "nvenc|vaapi"`;
  **VA-API**: `ls -l /dev/dri/renderD*` e `vainfo`; **NVENC**: driver NVIDIA proprietário atualizado
  (`nvidia-smi`).
- **Janela preta no WebKitGTK com NVIDIA**: o binário já define `WEBKIT_DISABLE_DMABUF_RENDERER=1`
  por padrão; não sobrescreva com `0` se ocorrer tela preta ao maximizar/redimensionar.
- **Jogo congela na captura (webcam continua normal)**: o auxiliar usa `RecordArea` (com fallback
  para `RecordMonitor`) para evitar a perda de quadros do Mutter quando uma janela XWayland em tela
  cheia entra em *direct scanout*. Se o fallback for usado, prefira o jogo em janela sem borda.
- **Sessão encerrada / tela preta no GNOME**: a extensão **Blur my Shell** v80 tem vazamento de
  memória/VRAM do `gnome-shell` durante screencast no GNOME 50 + NVIDIA. O motor monitora o RSS do
  `gnome-shell` e encerra a sessão de forma limpa antes de o sistema derrubar a área de trabalho;
  desative ou atualize a extensão antes de transmitir.
- **H.265 não reproduz em players antigos**: a gravação usa tag `hvc1` para compatibilidade; se
  necessário, selecione codec H.264 no modal **Configurar Gravação**.
- **Seletor do GNOME não aparece**: verifique se `xdg-desktop-portal` e `xdg-desktop-portal-gnome`
  estão instalados e ativos; para testar o caminho legado use `LIVECORE_CAPTURE_PORTAL=0`.

---

## 📌 Limitações Conhecidas (V1.2.0)

- **Resolução de captura limitada a 1920×1080**: as opções de gravação menores compõem direto na
  resolução escolhida; **2K/4K ficam para uma próxima etapa**.
- **Processamento de efeitos/plugins de áudio**: a interface do mixer/editor de FX está presente,
  mas o processamento dos módulos de FX ainda não foi implementado no motor nativo.
- **Captura de tela** usa o auxiliar Python (`sidecar/capture-helper.py`) embutido; a
  reimplementação 100% nativa em Rust (Portal/PipeWire) está prevista para a fase 2.
- **Decodificação nativa de vídeo** para itens de mídia na cena e a janela externa de
  prévia/projeção (`peek_open`) ainda não foram implementadas.
- **Webcam V4L2** foi validada com a câmera virtual Camcore (`YU12`); a validação com webcam física
  depende do dispositivo/driver.
- **VA-API** depende de GPU/driver compatíveis; em máquinas sem suporte o app cai para NVENC ou
  `libx264`.

Documentação técnica completa: [`docs/MIGRACAO-TAURI-RUST.md`](docs/MIGRACAO-TAURI-RUST.md),
[`docs/RELATORIO-FINAL.md`](docs/RELATORIO-FINAL.md) e [`docs/evidencias/`](docs/evidencias).

---

## 🔗 Links e Comunidade

* **Repositório Oficial & Atualizações:** [github.com/Solmus/livecore-studio](https://github.com/Solmus/livecore-studio)
* **Camcore Suite (Suporte avançado a IP Cam e Câmeras Virtuais):** [github.com/Solmus/Camcore-Suite](https://github.com/Solmus/Camcore-Suite)
* **Comunidade no Discord:** [Entrar no Discord](https://discord.gg/yp6xeVXNv)
* **Canal no YouTube:** [@unityimport](https://www.youtube.com/@unityimport?sub_confirmation=1)
* **Apoiar o Projeto:** [Contribuir via Nubank](https://nubank.com.br/cobrar/d3f480/6afa139c-effe-4354-b8ea-a24f342aba33)

---

## 📄 Licença

Distribuído sob a licença **MIT**. Desenvolvido por **Solmus**.
