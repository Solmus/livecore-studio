<div align="center">
  <img src="assets/logo.svg" alt="Livecore Studio Logo" width="96" height="96" />
  <h1>Livecore Studio V1.5</h1>
  <p><strong>Estúdio de gravação e transmissão ao vivo nativo em Rust + GTK4</strong></p>
  <p>
    Interface GTK4 nativa &bull; palco Cairo &bull; motor de áudio DSP em tempo real &bull;
    captura XDG Portal/PipeWire ou X11/V4L2 &bull; gravação/live com FFmpeg, NVENC/VA-API e fallback x264
  </p>
  <p>
    <a href="https://github.com/Solmus/livecore-studio/releases/tag/v1.2.0">Versão anterior (V1.2.0 — Tauri)</a>
  </p>
</div>

---

## 📋 Sobre o Projeto

O **Livecore Studio** é um estúdio de produção audiovisual para criadores de conteúdo, aulas online e
transmissões ao vivo. A **V1.5** é uma reescrita completa da interface e do runtime em **Rust + GTK4
nativo**: não há Electron, Chromium, Tauri nem WebView para desenhar a interface. O palco é desenhado
com Cairo, os painéis/menus são widgets GTK4, o áudio roda numa engine DSP dedicada em tempo real e o
motor de gravação/transmissão usa o **FFmpeg** instalado no sistema.

Recursos principais:

- **Cenas e camadas**: múltiplas cenas em abas, modelos Horizontal (16:9) e Vertical (9:16), camadas
  de Câmera, Texto, Imagem, Vídeo, Áudio, Janela, Slides e genéricas; arrastar, redimensionar,
  seleção múltipla, *snap* magnético, recorte não destrutivo (`Alt` + arrastar), máscaras, molduras,
  zoom/pan no palco, desfazer/refazer e autosave da cena.
- **Captura ao vivo**: XDG Desktop Portal ScreenCast + PipeWire + GStreamer (auxiliar Python
  embutido no binário) com fallback para o ScreenCast do Mutter/X11; câmeras V4L2 (inclusive câmeras
  virtuais como o **Camcore Virtual Cam**), com reconexão automática quando o dispositivo reaparece;
  miniaturas ao vivo dos monitores/janelas no seletor quando o portal não está ativo.
- **Motor de áudio real**: canais `Mic/Aux`, `Desktop` e `Master`; efeitos **Ganho de Entrada**,
  **Redução de Ruído** (HPF + LPF + gate), **Equalizador de 8 bandas**, **Compressor**, **Chorus**,
  **Reverb** e **Plate** (rede FDN procedural) e **Limiter de Segurança** no Master; parâmetros por
  átomos sem *locks*/alocações no callback, suavização de ~15 ms, bypass com crossfade, A/B, reset,
  medidores VU e *gain reduction*.
- **Mixer**: faders e Mudo/Monitorar por canal, mono/estéreo, roteamento de efeitos, saída de
  monitoramento local; os faders/mudo do Mixer controlam em tempo real o volume enviado à gravação e
  à live via streams Pulse/PipeWire nomeados.
- **Filtros de vídeo**: janela única de FX com abas para LUT, Chroma Key, Color Key, SDR→HDR,
  Correção de Cor, Nitidez e Remoção de Ruído, com A/B, Reset, Ativar/Bypass e parâmetros persistidos
  por camada.
- **Gravação e transmissão**: compostas a partir da **cena renderizada pelo Livecore** (janela
  capturada + câmera + textos + camadas), com áudio do sistema + microfone misturados e alinhados;
  MP4 fragmentado (HEVC/H.264 + AAC 48 kHz), RTMP/RTMPS (FLV) e SRT (MPEG-TS), reconexão automática,
  pausa/retomada, fallback de encoder (NVENC → VA-API → libx264), perfis rápidos e modais de
  configuração de captura, áudio, live e gravação.
- **Interface**: temas Claro/Escuro (`Alt+Ç`), 7 cores de destaque, 3 fontes, escala da interface,
  modos de exibição (ícones + textos / somente ícones / somente textos), layout de painéis
  retráteis/flutuantes, janela inicial “Nova Sessão”, chat da live, janela “Sobre” lendo este README,
  menu Ajuda com Discord/YouTube/Contribuir/Reportar/Atualizar e atalhos de teclado.

---

## 🧠 Economia de RAM — pausa temporária do Rygel (DLNA/UPnP do GNOME)

> **Esta é uma otimização de MEMÓRIA (RAM), não de energia.** Ela existe para impedir que o servidor
> de mídia **Rygel** consuma vários GB enquanto o Livecore está aberto e o *OOM killer* do Linux
> encerre o jogo ou a própria sessão durante uma gravação/transmissão.

### Por que o Rygel é afetado

O **Rygel** é o servidor DLNA/UPnP do GNOME. Ele é ativado sob demanda via D-Bus e, em máquinas com
muitos arquivos/discos montados, pode indexar bibliotecas inteiras, abrir dezenas de processos
`mx-extract` e ocupar **vários GB de RAM**. Como o Livecore também precisa de memória para o palco,
a captura, o `ffmpeg` e os buffers de vídeo/áudio, em um jogo pesado essa soma pode levar o sistema
ao **OOM killer** — que mata o jogo em primeiro plano.

### O que o Livecore faz (implementado em `src/sysopt.rs`)

Enquanto o Livecore está aberto, e novamente antes de iniciar uma gravação ou live:

1. Aplica uma **máscara temporária de runtime** no serviço de usuário:
   `systemctl --user mask --runtime rygel.service` (fica em `/run/user/<uid>/...`). Isso impede que
   o D-Bus ou o `Restart=` do systemd reativem o Rygel durante a sessão.
2. Pede a paragem limpa com `systemctl --user stop --no-block rygel.service`.
3. Aguarda até **2 s** para o Rygel sair sozinho. Se continuar ativo (por exemplo, preso a indexar),
   envia **SIGKILL ao cgroup do serviço** (`systemctl --user kill --signal=SIGKILL --kill-whom=all`),
   espera o cgroup esvaziar (até 1,5 s) e conclui a paragem — sem aguardar os 90 s padrão do
   `TimeoutStopUSec`.
4. Ao **fechar o Livecore** (fechar a janela ou `connect_shutdown`), remove a máscara de runtime e
   reinicia o serviço **somente se ele estava ativo antes**. A operação é assíncrona e não bloqueia
   o fecho da interface.

### Garantias e reversibilidade

- **Sem `sudo` e sem alterações permanentes**: a máscara é `--runtime`; mesmo que o Livecore seja
  encerrado abruptamente (crash/`SIGKILL`), ela desaparece no logout/reboot e o Rygel volta ao
  estado normal.
- **Opt-out**: defina `LIVECORE_KEEP_RYGEL=1` no ambiente para desativar completamente essa pausa
  automática (o Livecore não toca no Rygel).
- **Escopo mínimo**: afeta apenas a unidade de usuário `rygel.service`. Não altera o Livecore, o
  GNOME Shell, o systemd do sistema nem outros aplicativos; se você não compartilha mídia por
  DLNA/UPnP para TV/console, nada depende do Rygel.
- **Diagnóstico**: falhas ao consultar o `systemctl --user` são silenciosas (em ambientes sem systemd
  de usuário a otimização simplesmente não se aplica).

### Proteção adicional contra falta de memória (`src/engine.rs`)

Antes de iniciar gravação ou transmissão, o motor lê `MemAvailable` de `/proc/meminfo` e recusa o
arranque se houver **menos de 2048 MB disponíveis**, exibindo um aviso em PT/EN que orienta fechar
aplicativos pesados (navegador, servidor de mídia/DLNA como o Rygel, vídeo em segundo plano). Isso
evita iniciar uma sessão que provavelmente terminaria com o jogo encerrado pelo OOM killer.

### Outras economias de recursos já presentes na V1.5

- **Captura sob demanda**: com a janela em foco e sem sessão ativa, a captura cai para uma taxa
  reduzida sem decodificar RGBA; sem foco ou minimizada, o pipeline do Portal é **suspenso**
  (mantendo a sessão/restore token) e retomado ao voltar o foco ou iniciar gravação/live.
- **Auxiliar de captura** com `nice 10` por padrão (`LIVECORE_HELPER_NICE` ajusta; `0` desliga) e
  `FpsThrottle` antes da conversão/compressão, com `always-copy=false` no `pipewiresrc`.
- **Prévia do palco** configurável de 360p a 2K (padrão 720p), afetando apenas o canvas da UI e não
  a resolução de composição/gravação.
- **Renderização 1080p60 fora da thread GTK**, com renderizador partilhado por tamanho/FPS e buffers
  reciclados entre gravação e live simultâneas.

---

## 🗂️ Estrutura do repositório

```
.
├── Cargo.toml / Cargo.lock   Dependências Rust (gtk4 0.9, serde_json 1) e build release com LTO/strip
├── src/
│   ├── main.rs               Aplicação GTK4: janela, palco Cairo, cenas, camadas, menus, mixer, atalhos
│   ├── audio.rs              Engine DSP em tempo real (canais, 8 efeitos, FDN, limiter, backend Pulse)
│   ├── audio_ui.rs           Janela “Configuração de Áudio” (Dispositivos/MIDI/Drivers/FX)
│   ├── fx_ui.rs              Janela única de efeitos (filtros) de vídeo
│   ├── capture.rs            Hub de captura, protocolo do auxiliar, decoder JPEG, diálogos de fontes
│   ├── engine.rs             Motor de gravação/live: composição da cena, FFmpeg, encoders e reconexão
│   ├── sysopt.rs             Otimização de RAM: pausa/restauro temporário do Rygel (systemd --user)
│   └── style.css             Tema escuro/claro e componentes da interface
├── sidecar/capture-helper.py Auxiliar Python (XDG Portal ScreenCast + PipeWire + GStreamer/V4L2)
├── assets/                   Logos e ícones PNG/SVG embutidos no binário
├── index.html                Referência visual do protótipo (não é usada em runtime; não alterar)
├── TUTORIAL-IMPLEMENTACAO-IA.md  Guia técnico detalhado e registo de passos
├── PROXIMOS-PASSOS.md        Plano/roadmap (histórico e próximos itens)
└── docs/                     Documentos de referência e especificações de áudio
```

---

## 💻 Requisitos e instalação

### Desenvolvimento (Ubuntu/Debian e derivados)

```bash
sudo apt install build-essential pkg-config libgtk-4-dev
# Rust stable (https://rustup.rs) — edition 2021
cargo build --release --offline    # target/release/livecore-studio
cargo test --release --offline     # suíte de testes (74 testes)
./target/release/livecore-studio
```

### Runtime

- **FFmpeg/ffprobe** no `PATH` (gravação MP4, RTMP/RTMPS/SRT, NVENC/VA-API/x264).
- **GTK4** (já usado pela interface).
- **Python 3 + PyGObject (`gi`)** e **GStreamer 1.x** com os elementos `pipewiresrc`,
  `videoconvert`, `videoscale`, `videorate`, `capsfilter`, `jpegenc`, `appsink` e `v4l2src`.
- **xdg-desktop-portal** + **xdg-desktop-portal-gnome** para captura no GNOME/Wayland via Portal;
  sem o portal, o auxiliar usa o ScreenCast do Mutter/X11.
- **PulseAudio/PipeWire**: `parec`, `pacat` e `pactl` (`pulseaudio-utils` / `pipewire-pulse`).
- **v4l2-ctl** (`v4l-utils`) para câmeras V4L2 e deteção de câmeras virtuais.
- **xdg-open** para links externos (Ajuda, pastas).

### Execução

```bash
cargo run --release
# ou
./target/release/livecore-studio
```

A persistência fica em `~/.config/livecore-studio/` (ou `$XDG_CONFIG_HOME/livecore-studio/`):
`settings.json` (preferências, `0600`, diretório `0700`), `scene.json` (autosave da cena) e
`capture-helper.py` (auxiliar materializado a partir do binário). Chaves desconhecidas no JSON são
preservadas.

---

## 🧪 Testes e verificação

```bash
cargo build --release --offline
cargo test --release --offline       # 74 testes; 0 warnings no build release
```

Smoke headless (a aplicação GTK inicia e sai pelo timeout sem erros no stderr):

```bash
d=$(mktemp -d /tmp/lc-smoke.XXXXXX)
timeout 4s env -u DBUS_SESSION_BUS_ADDRESS XDG_CONFIG_HOME="$d" \
  GSK_RENDERER=cairo GSETTINGS_BACKEND=memory \
  ./target/release/livecore-studio >/tmp/lc.out 2>/tmp/lc.err
echo "exit=$? stderr=$(wc -c </tmp/lc.err)"
rm -rf "$d"
```

Os testes cobrem, entre outros: persistência com preservação de chaves e permissões; engine DSP
(filtros, bypass, limiter, medidores, ring buffer); normalização de `settings.json`; composição da
cena e argumentos do FFmpeg; áudio microfone + desktop; sincronização A/V; reconexão; snapshot de
camadas/filtros; deteção de máscara runtime do Rygel; leitura de `MemAvailable`; seleção de backend
de captura; perfis de captura; menus e atalhos.

---

## ⚙️ Variáveis de ambiente

| Variável | Efeito |
|---|---|
| `LIVECORE_KEEP_RYGEL` | Se definida (ex.: `1`), **não** pausa o Rygel para economizar RAM |
| `LIVECORE_HELPER_NICE` | Prioridade `nice` do auxiliar de captura (padrão `10`; `0` desliga) |
| `LIVECORE_HW_ENCODER` | `0`/`off`/`x264` força CPU; `nvenc`/`vaapi` preferem hardware; vazio = NVENC → VA-API → x264 |
| `LIVECORE_GPU` | `1`/`on`/`true`/`gpu`/`nvenc` habilita caminho GPU zero-copy opt-in no auxiliar |
| `LIVECORE_CAPTURE_PORTAL` | `0`/`off`/`false`/`no`/`legacy` desliga o XDG Portal e usa o ScreenCast legado |
| `LIVECORE_CAPTURE_HELPER` | Caminho para um `capture-helper.py` externo em vez do embutido |
| `LIVECORE_PYTHON` | Interpretador Python usado pelo auxiliar (padrão `python3`) |
| `LIVECORE_CAPTURE_DEBUG` | `1` ativa logs de diagnóstico do auxiliar de captura |
| `LIVECORE_X11_CAPTURE_FPS` | Taxa de captura no caminho X11/x11grab |
| `LIVECORE_X11_WINDOW_CAPTURE` | Modo de captura de janela no caminho X11 (`auto` etc.) |
| `LIVECORE_TEST_SOURCE` | Ativa o modo de fonte de teste do motor (uso em desenvolvimento/E2E) |
| `GSK_RENDERER` | Renderizador GTK (ex.: `cairo` para smoke/ambiente sem GPU) |
| `XDG_CONFIG_HOME` | Base alternativa para `settings.json`, `scene.json` e auxiliar materializado |

---

## ⌨️ Atalhos principais

| Atalho | Ação |
|---|---|
| `Ctrl+Z` / `Ctrl+Shift+Z` / `Ctrl+Y` | Desfazer / Refazer |
| `F2` | Editar texto no palco ou renomear camada/pasta/canal/cena |
| `Delete` / `Shift+Delete` | Excluir com confirmação / exclusão permanente (sem histórico) |
| `Setas` / `Shift+Setas` | Mover camada selecionada (1 px / passo maior) |
| `[` / `]` (`Shift` = topo/base) | Reordenar camada selecionada |
| `Alt` + arrastar bordas | Recorte não destrutivo (`Alt+Ctrl` espelhado) |
| `+` / `-` / `Ctrl+0` | Zoom no palco / enquadrar (Auto-Fit) |
| Roda / `Ctrl`+roda / `Shift`+roda | Zoom ancorado no ponteiro / rolar vertical / horizontal |
| Botão do meio (ou barras) | Deslocar o palco |
| `Alt+F` / `Alt+Y` / `Alt+M` | Exibir/ocultar Ferramentas / Camadas / Mixer |
| `Alt+E` | Restaurar layout padrão (painéis + zoom 100%) |
| `Alt+Ç` | Alternar tema Claro/Escuro |
| `Alt+J` / `Alt+K` / `Alt+L` / `Alt+H` | Abrir Configurações (escala / cor de destaque / fonte / idioma) |
| `Alt+I` | Alternar modo de exibição (ícones + textos → somente ícones → somente textos) |
| `Alt+U` | Abrir Configurações no estilo de ícones (vazado/preenchido) |
| `Alt+1`..`Alt+5` | Ativar cenas 1 a 5 |
| `ESC` | Cancelar edição/seleção ou fechar diálogo modal ativo |

Os atalhos de menu (Live, Captura, Áudio, Configurações etc.) seguem os rótulos exibidos pela
própria interface e ficam suspensos enquanto o foco está num campo de texto (exceto `ESC`).

---

## 🔧 Limitações conhecidas (V1.5)

- A captura de tela/janela ainda usa o auxiliar Python (`sidecar/capture-helper.py`), embutido no
  binário; uma reimplementação 100% nativa em Rust está prevista para uma fase futura.
- O caminho GPU zero-copy do auxiliar é opt-in (`LIVECORE_GPU=1`) e experimental; o padrão validado
  é composição em CPU + NVENC/VA-API (com fallback para `libx264`).
- As resoluções de saída de gravação disponíveis vão até 1080p; a prévia do palco vai até 2K.
- `WebRTC/WHIP` não é suportado pelo motor atual (use RTMP/RTMPS ou SRT).
- A aceleração VA-API depende de GPU/driver compatíveis; sem suporte o encoder cai para NVENC ou
  `libx264`.
- A janela de projeção externa (`preview.html`) e a decodificação nativa de vídeo para itens de mídia
  continuam como itens de fase 2.

---

## 📚 Documentação

- [`TUTORIAL-IMPLEMENTACAO-IA.md`](TUTORIAL-IMPLEMENTACAO-IA.md) — arquitetura, padrões GTK4,
  decisões técnicas e registo de todas as etapas implementadas.
- [`PROXIMOS-PASSOS.md`](PROXIMOS-PASSOS.md) — roadmap e critérios de aceite de itens futuros.
- [`docs/README-V1.2-REF.md`](docs/README-V1.2-REF.md) — referência técnica da V1.2 (Tauri), mantida
  para consulta de medições e decisões anteriores (a V1.2 está preservada na tag `v1.2.0`).
- [`docs/IMPLEMENTAR-AUDIO.md`](docs/IMPLEMENTAR-AUDIO.md) e
  [`docs/CONFIGURACAO-AUDIO.md`](docs/CONFIGURACAO-AUDIO.md) — especificações da engine de áudio e
  da janela de configuração de áudio.

---

## 🔗 Links e Comunidade

* **Repositório Oficial & Atualizações:** [github.com/Solmus/livecore-studio](https://github.com/Solmus/livecore-studio)
* **Versão anterior (V1.2.0 — Tauri):** [tag v1.2.0](https://github.com/Solmus/livecore-studio/releases/tag/v1.2.0)
* **Camcore Suite (Suporte avançado a IP Cam e Câmeras Virtuais):** [github.com/Solmus/Camcore-Suite](https://github.com/Solmus/Camcore-Suite)
* **Comunidade no Discord:** [Entrar no Discord](https://discord.gg/yp6xeVXNv)
* **Canal no YouTube:** [@unityimport](https://www.youtube.com/@unityimport?sub_confirmation=1)
* **Apoiar o Projeto:** [Contribuir via Nubank](https://nubank.com.br/cobrar/d3f480/6afa139c-effe-4354-b8ea-a24f342aba33)

---

## 📄 Licença

Distribuído sob a licença **MIT**. Desenvolvido por **Solmus**.
