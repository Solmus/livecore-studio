# Livecore Studio V1.2.0 — Notas da Versão

**Motor nativo em Rust + FFmpeg, interface Tauri 2 / WebKitGTK, aceleração por hardware e
captura GNOME/Wayland via XDG Desktop Portal + PipeWire.**

Esta é a versão V1.2.0 do Livecore Studio: o aplicativo foi migrado do runtime Electron/Chromium
(≈ 2 GB de RAM) para uma arquitetura nativa em duas camadas — UI leve em Tauri 2/WebKitGTK e motor
Rust + FFmpeg executando composição, áudio e codificação fora da WebView.

## 📦 Instalação rápida (Linux)

Baixe os arquivos desta release e instale o pacote `.deb`:

```bash
sudo apt install ./livecore-studio_1.2.0_amd64.deb
sha256sum -c livecore-studio_1.2.0_amd64.deb.sha256   # opcional
```

Abra **Livecore Studio** pelo menu de aplicativos ou rode `livecore-studio`.

## ✅ Validado nesta versão

- Gravação de vídeo + áudio em 1920×1080@60 (MP4 H.264/HEVC + AAC 48 kHz) sem *late ticks*.
- Gravação em 1280×720@30 (e demais resoluções menores) com composição direta na resolução final.
- Pausa/retomada mantendo arquivo CFR válido (quadro congelado + silêncio).
- Live RTMP local + reconexão automática.
- Captura real de tela via Mutter ScreenCast e via XDG Portal + PipeWire (GNOME/Wayland).
- Codificação por hardware NVENC (HEVC/H.264) com probe automático e fallback `libx264`; caminho
  VA-API com detecção/fallback automático.
- Pico de memória: **449 MB em repouso** e **1.011 MB gravando 1080p60**.
- `cargo test --lib --release`: **16 testes ok** (+ 4 testes ao vivo ignorados por padrão).
- `scripts/verify-migration.sh --no-build`: **PASS=58 FAIL=0**.

## 🚀 Destaques

### Arquitetura Tauri 2 + Rust/FFmpeg
- Sem Electron/Chromium: processos do app = binário Rust + WebKitGTK + auxiliar de captura + FFmpeg.
- Binário único (~10 MB) com UI e auxiliar de captura embutidos.
- Contrato `window.livecoreAPI` e configurações em `~/.config/livecore-studio/` preservados.

### Captura GNOME/Wayland (Portal ScreenCast + PipeWire)
- Seletor nativo do GNOME capturando direto a tela ou a janela escolhida, sem recorte do monitor.
- Composição janela-alvo + webcam sobreposta mesmo com o Livecore em tela cheia.
- A própria janela do Livecore é excluída das fontes e do stream.
- **O Livecore não se minimiza mais sozinho** ao abrir o seletor: permanece visível, o seletor abre
  na frente e o foco volta para a janela principal ao fechar. Os diálogos nativos do app (pastas e
  presets) abrem anexados à janela principal.
- `restore_token` persistido em `~/.config/livecore-studio/portal-screencast.json` (modo `0600`).
- Fallback legado para Mutter/X11 com `LIVECORE_CAPTURE_PORTAL=0`.

### Aceleração por Hardware (NVENC / VA-API)
- Listagem, teste e cache automáticos do encoder; cadeia `NVENC → VA-API → libx264`.
- Fallback em tempo real para `libx264` se o encoder de hardware falhar no início da sessão.
- Gravação em HEVC (`hevc_nvenc`, tag `hvc1`) ou H.264 conforme o codec escolhido; transmissão em
  H.264 para compatibilidade.
- Variáveis: `LIVECORE_HW_ENCODER`, `LIVECORE_VAAPI_DEVICE`, `LIVECORE_PRESET`,
  `LIVECORE_RECORD_PRESET`.

### Modo Ocioso e Desempenho em Jogos
- Sem foco/minimizado e sem sessão, o pipeline do portal é **suspenso de verdade** (destruído,
  mantendo a sessão/restore token), liberando GPU do Mutter para o jogo. Ao voltar o foco ou iniciar
  sessão, o pipeline é recriado no mesmo node/sessão, sem reabrir o seletor.
- A captura segue o FPS da sessão (30/60); ocioso em foco = 10 fps sem decodificar RGBA; auxiliar
  com `nice 10`.
- Correções no WebKit ocioso (transição do VU removida, atualizações escalonadas por foco) e
  renderer SHM por padrão (`WEBKIT_DISABLE_DMABUF_RENDERER=1`) contra janela preta em NVIDIA.

### Configuração de Gravação
- Menu superior **Gravação** e menu de contexto (botão direito) no botão **Gravar**: Iniciar,
  Pausar/Retomar, Parar, Configurar… e Abrir local de gravação.
- Modal **Configurar Gravação** com o tema da UI e tooltips imediatos:
  - Perfis Desempenho / Equilibrado / Qualidade.
  - FPS 10–60; resolução de saída `Nativa` (1080p), 1920×1080, 1280×720, 854×480 e 640×360
    (2K/4K ficam para uma próxima etapa).
  - Codificador (auto/NVENC/VA-API/x264), codec (HEVC/H.264), preset NVENC `p1`–`p7` ou x264
    `ultrafast`–`veryslow`, qualidade CRF/CQ 0–51, GOP 1–10 s, áudio AAC 64–320 kbps e pasta de
    saída com seletor nativo.
- Preferências persistidas em `settings.json` (`recordSettings`, `recordingsDir`).
- Resoluções menores compõem direto na resolução final (sem compor em 1080p e escalar no FFmpeg),
  reduzindo o custo por quadro (720p: `composeAvgMs` 12,1 → 5,9 ms; `writeAvgMs` 4,1 → 1,25 ms).

### Zoom e Navegação da Área Live
- Roda do mouse: zoom **ancorado no ponteiro** (o ponto apontado fica sob o cursor).
- `+` / `-`: zoom usando o ponteiro ou o centro da área visível.
- `Shift + scroll` e `Ctrl + Shift + scroll`: deslocamento horizontal da área live com ferramentas,
  alcançando objetos nos cantos.
- `Ctrl + scroll`: rolagem vertical.
- `Ctrl + 0` / indicador de zoom: **Auto-Fit** da área útil entre painéis e mixer, centralizado e
  sem barras de rolagem.

### Melhorias de Interface
- Mixer: menus de contexto, zoom que recolhe FX antes de retrair, canais redimensionáveis.
- Camadas: soltar acima/abaixo, pastas por proximidade, `F2` para renomear, `DEL`/`Shift+DEL` com
  confirmação e exclusão permanente sem desfazer.
- Texto: editor estilizado (fonte, negrito/itálico, cor, contorno, sombra, brilho, alinhamento,
  caixa alta/baixa) com painel flutuante e renderização no compositor Rust.
- Tema claro: semáforo de qualidade/bitrate com contraste corrigido.
- Corte não destrutivo com `ALT`/`ALT+CTRL`, máscaras e molduras acompanhando a área visível.

## 🛠️ Correções

- Livecore deixou de se minimizar durante o seletor nativo do portal; seletor e diálogos nativos
  abrem à frente da janela principal.
- `GDK_BACKEND=x11` e `WEBKIT_DISABLE_DMABUF_RENDERER=1` definidos por padrão pelo binário (podem
  ser sobrescritos pelo ambiente).
- Fim da janela preta ao maximizar/redimensionar no WebKitGTK com drivers NVIDIA.
- Correção da direção do `Shift + scroll` no mixer quando o WebKit/GTK entrega o giro em `deltaX`.
- A captura em modo ocioso não mantém mais o Mutter compondo quadros para o ScreenCast.

## ⚠️ Limitações Conhecidas

- Captura limitada a 1920×1080; saída 2K/4K ainda não disponível.
- Processamento dos módulos de efeitos/plugins de áudio ainda não implementado (interface presente).
- Captura de tela usa auxiliar Python embutido; reimplementação nativa em Rust é fase 2.
- Decodificação nativa de vídeo para itens de mídia e janela externa de prévia/projeção pendentes.
- Webcam V4L2 validada com câmera virtual Camcore; webcam física depende de dispositivo/driver.
- VA-API depende de GPU/driver compatíveis (fallback automático para NVENC/`libx264`).

## 📚 Documentação e Suporte

- Manual completo, atalhos e solução de problemas: `README.md` do repositório.
- Arquitetura e decisões técnicas: `docs/MIGRACAO-TAURI-RUST.md`.
- Relatório de verificação e evidências: `docs/RELATORIO-FINAL.md` e `docs/evidencias/`.
- Problemas e sugestões: [github.com/Solmus/livecore-studio/issues](https://github.com/Solmus/livecore-studio/issues).

---

**Licença:** MIT — Desenvolvido por **Solmus**.
