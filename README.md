<div align="center">
  <img src="logo.svg" alt="Livecore Studio Logo" width="96" height="96" />
  <h1>Livecore Studio v1.0.0</h1>
  <p><strong>Estúdio Minimalista, Moderno e Edge-to-Edge de Transmissão e Produção ao Vivo</strong></p>
  <p>
    Compatível com <strong>Linux (Wayland & X11: .deb, .AppImage, .sh)</strong>, <strong>Android (12 a 17: .apk)</strong> e <strong>Navegadores Modernos</strong> (Preview Standalone).
  </p>
</div>

---

## 📋 Sobre o Projeto

O **Livecore Studio** é um software completo de produção audiovisual e streaming ao vivo projetado com interface limpa, modular e responsiva (*edge-to-edge*). O foco do aplicativo é oferecer controle total sobre cenas, camadas, filtros em tempo real e mixagem de áudio com roteamento de efeitos, mantendo baixo consumo de recursos e alta fluidez em resoluções que vão do **SD (480p)** ao **4K UHD (3840×2160)** e formato **Vertical (1080×1920)** para TikTok, Reels e Shorts.

---

## ✨ Principais Funcionalidades

### 🎬 Gerenciamento de Cenas & Palco Interativo
* **Múltiplas Cenas em Abas:** Crie, duplique, reordene por arrastar e soltar (*drag-and-drop*) e configure resoluções, FPS (30/60), encoders e bitrates individuais por cena.
* **Resoluções Suportadas:**
  * `3840×2160` (4K UHD 16:9)
  * `2560×1440` (2K QHD 16:9)
  * `2048×1080` (2K Cinema)
  * `1920×1080` (Full HD 1080p)
  * `1080×1920` (Vertical — TikTok, Instagram Reels, YouTube Shorts)
  * `1280×720` (HD 720p) e `720×480` (SD 480p)
* **Encoders de Hardware e Software:** Suporte a `NVIDIA NVENC H.265`, `H.264 (x264)` e `VA-API Hardware Linux (AMD/Intel)` com controle de taxa `CBR` e `VBR`.
* **Guias Magnéticas (Snap) e Prévia de Posicionamento:** Alinhamento automático ao centro e às bordas de outras camadas, além de visualização fantasma (*ghost preview*) antes de aplicar posições rápidas.
* **Modo de Corte Direto no Palco:** Segure `ALT` (ou `ALT + CTRL` para corte espelhado) enquanto arrasta as alças de qualquer camada para recortar sem distorcer.
* **Espiar Live (`Ctrl + E`):** Janela de prévia limpa do espectador (`1920×1080p`) sem bordas ou controles, disponível nos modos **Flutuante**, **Tela Cheia** ou **Janela Externa (Outro Monitor)**.

### 🛠️ Ferramentas de Captura e Mídia
No painel esquerdo (**Ferramentas**), você pode adicionar e configurar:
1. **Vídeo:** Importação de arquivos de vídeo locais (`.mp4`, `.mkv`, `.webm`).
2. **Áudio:** Auto-detecção real de microfones, mesas de som e áudio interno (PipeWire/PulseAudio) ou importação de arquivos `.mp3` e `.wav` com geração automática de **forma de onda (waveform) transparente** diretamente na cena.
3. **Cam:** Detecção automática de webcams físicas (`/dev/video*` V4L2), clientes virtuais (Iriun, Camcorder) e **IP Cam (`HTTP` / `RTSP`)**, com integração recomendada ao [Camcore Suite](https://github.com/Solmus/Camcore-Suite).
4. **Imagem:** Sobreposições, logos, overlays e artes (`.png`, `.jpg`, `.webp`, `.svg`).
5. **Janela:** Captura de monitores primário/secundário ou janelas específicas de aplicativos e jogos.
6. **Texto:** Títulos e letreiros dinâmicos personalizáveis diretamente no palco.
7. **Slides:** Apresentações sequenciais com suporte a `PDF`, `PNG`, `JPG`, `GIF` e `SVG` com transições automáticas ou manuais.
8. **Fundo:** Planos de fundo sólidos, degradês de estúdio e fundos para Chroma Key.

### 🎨 Filtros, Máscaras e Molduras de Camada
Acessíveis pelo menu superior **Filtros** ou com **duplo clique / clique direito** sobre qualquer camada:
* **Filtros de Imagem e Vídeo:** `LUT`, `Chroma KEY`, `Color Key`, `SDR em HDR`, `Correção de cor`, `Nitidez` e `Remover ruído`.
* **Recortes Geométricos (Máscaras):** Retangular, Redondo (Elipse), Triangular e Estrela.
* **Molduras:** Contorno, Degradê, Desfoque (*Blur*), Brilho (*Glow*) e Sombra Projetada.
* **Organização de Camadas:** Agrupamento em pastas arrastando uma camada para a base de outra, coloração por paleta/degradê automático e lixeira por arraste.

### 🎚️ Mixer de Áudio Modular e Roteamento FX
* **Canais Independentes:** Controle individual de volume com fader vertical dinâmico, medidor VU em tempo real, *Mudo*, *Monitoramento (retorno)* e alternância *Estéreo / Mono*.
* **Roteadores de Efeitos:** Arraste um efeito/plugin de um canal e solte sobre outro canal para roteá-lo instantaneamente.
* **Plugins Nativos & VST:** Suporte a pastas `.vst` / `.vst3` e efeitos integrados (*Redutor de Ruído IA, Compressor Dinâmico, Equalizador Paramétrico 8-Band, Reverb Studio Plate, Chorus Estéreo, Pitch Shifter, Ganho & Limiter, Synth Pad e Piano Rhodes VST*).
* **Redimensionamento Inteligente:** Ajuste altura (`Scroll`), largura (`Shift + Scroll`) ou ambos (`ALT + Scroll`) diretamente sobre o mixer.
* **Dispositivos de áudio/Midi/Drivers:** Escaneamento, pesquisa, listagem, acesso, controles, sincronização, filtro em tempo real, drivers comuns por plataforma (ex.: PipeWire/Pulse/ALSA/JACK no Linux), com fallback.

### 📡 Protocolos de Transmissão e Chat Flutuante
* **Protocolos Suportados:** `RTMP / RTMPS`, `SRT` (baixa latência < 1s), `WebRTC` (ultrabaixa latência < 0,5s) e `HLS`.
* **Semáforo de Bitrate:** Indicador visual em tempo real (`kbps`) da saúde da conexão durante a live.
* **Chat da Live:** Janela flutuante semitransparente com controle de opacidade ao vincular contas (**YouTube, TikTok, Meta/Instagram/Facebook ou Discord**).

### 🖥️ Interface Customizável
* **Temas:** Alternância instantânea entre **Tema Escuro** e **Tema Claro** (`ALT + Ç`).
* **Escala da Interface e Textos:** Ajuste fino de `100%` a `200%` (`ALT + J`).
* **Modos de Exibição:** *Ícones + Textos*, *Apenas Ícones* (`ALT + I`) ou *Textos Apenas*, além de ícones vazados ou preenchidos (`ALT + U`).
* **Painéis Flutuantes:** Ao clicar no ícone dedicado, o painel se desprende a flutuar. Retorne aproximando de forma magnética. Retorne pelo botão, ou resetar padrão em menu.

---

## ⌨️ Atalhos de Teclado Principais

| Atalho | Ação |
| :--- | :--- |
| `Ctrl + Z` | Desfazer última alteração na cena/camadas |
| `Ctrl + E` | Abrir / Fechar janela **Espiar Live** (`1920×1080p`) |
| `Ctrl + 0` | Enquadrar palco automaticamente (*Auto-Fit*) |
| `+` / `-` | Aumentar / Diminuir zoom do palco |
| `DEL` | Excluir camada(s) selecionada(s) (com confirmação) |
| `ESC` | Fechar janela Espiar ou cancelar modal ativo |
| `Setas` / `Shift + Setas` | Mover camada selecionada pixel a pixel (ou passo acelerado) |
| `[` / `]` | Subir ou descer camada na ordem de exibição |
| `Shift + [` / `Shift + ]` | Mover camada para o topo ou para o final |
| `ALT + F` | Retrair / Expandir painel de **Ferramentas** |
| `ALT + Y` | Retrair / Expandir painel de **Camadas** |
| `ALT + M` | Ocultar / Mostrar **Mixer de Áudio** |
| `ALT + E` | Resetar layout padrão dos painéis |
| `ALT + Ç` | Alternar Tema Claro / Escuro |
| `ALT + I` | Alternar modo de exibição (Ícones + Textos / Apenas Ícones / Textos) |
| `ALT + 1..5` | Alternar rapidamente entre as Cenas 1 a 5 |

---

## 🚀 Como Usar e Compilar

### 1. Teste Imediato no Navegador (Sem Instalação)
Basta abrir o arquivo `index.html` (estúdio completo) ou `preview.html` (visualizador standalone) diretamente em qualquer navegador moderno (Chrome, Chromium, Firefox, Brave ou Edge).

### 2. Compilação Nativa (Linux & Android)
Certifique-se de ter **Node.js (v18+)** e **npm** instalados no sistema:

```bash
# 1. Clone o repositório ou extraia o pacote
git clone https://github.com/solmus/livecore-studio.git
cd livecore_studio_v1_0

# 2. Instale as dependências
npm install

# 3. Compile os pacotes desejados (gerados na pasta dist/)
npm run build:deb       # Pacote Debian/Ubuntu/Linux Mint (dist/livecore_studio_v1_0.deb)
npm run build:appimage  # Executável universal Linux (dist/livecore_studio_v1_0.AppImage)
npm run build:sh        # Instalador portátil auto-executável (dist/livecore_studio_v1_0.sh)
npm run build:apk       # Aplicativo Android 12–17 (dist/livecore_studio_v1_0.apk - requer Android SDK)
```

Ou execute o script automatizado para compilar todas as plataformas de uma vez:
```bash
bash build_all.sh
```

---

## 🔗 Links e Comunidade
* **Prévia do projeto** https://sites.google.com/view/livecore-studio/home
* **Repositório Oficial & Atualizações:** [github.com/solmus](https://www.github.com/solmus)
* **Camcore Suite (Suporte avançado a IP Cam e Câmeras Virtuais):** [github.com/Solmus/Camcore-Suite](https://github.com/Solmus/Camcore-Suite)
* **Comunidade no Discord:** [Entrar no Discord](https://discord.gg/yp6xeVXNv)
* **Canal no YouTube:** [@unityimport](https://www.youtube.com/@unityimport?sub_confirmation=1)
* **Apoiar o Projeto:** [Contribuir via Nubank](https://nubank.com.br/cobrar/d3f480/6afa139c-effe-4354-b8ea-a24f342aba33)

---

## 📄 Licença

Distribuído sob a licença **MIT**. Desenvolvido por **Solmus**.
