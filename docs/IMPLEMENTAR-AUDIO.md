Analise os módulos do projeto Livecore Studio (Rust + GTK4). Atualmente, as janelas/popovers de plugins e FX (Reverb, Chorus, Plate, Remoção de Ruídos, Equalizador, Ganho, Compressor, Limiter, etc.) estão apenas em modo demo/visual.

O teu objetivo é transformar todos esses efeitos em processamento de áudio REAL em tempo real usando uma engine DSP modular em Rust (integrando ao pipeline de áudio já existente no projeto, como PipeWire/GStreamer ou buffers `f32` a 48 kHz), sem quebrar o layout, a hierarquia de painéis nem o estilo CSS GTK4 atual.

Executa as alterações seguindo rigorosamente estes requisitos:

1. **Inspeção inicial e plano rápido:**
   - Localiza onde está o carregamento/captura/reprodução de áudio, a abertura das janelas/popovers de FX e os controlos (`GtkScale`, `GtkSpinButton`, `GtkAdjustment`).
   - Garante um grafo de áudio modular por canal (`Mic/Aux`, `Desktop`, `Master`) com comunicação RT-safe entre a thread de áudio e a UI GTK4 (canais lock-free / ring buffer / atómicos — sem `Mutex` nem alocações dentro do callback de áudio).

2. **Cadeia de DSP em tempo real (ordem recomendada):**
   Liga os efeitos em série por canal (respeitando a estrutura existente):
   `Source -> Ganho de Entrada -> Remoção de Ruídos (Noise Gate / HPF + LPF / denoiser opcional) -> Equalizador (filtros Biquad/RBJ) -> Compressor -> Chorus (delay modulado por LFO) -> Reverb / Plate -> Medição (Peak/RMS/GR) -> Limiter de Segurança (no Master) -> Saída`.
   - Para **Reverb** e **Plate**, implementa geração procedural de Impulse Response (`Vec<f32>` / convolução ou algoritmo FDN/feedback delay network), distinguindo Plate (mais denso e brilhante) de Reverb (mais espacial), com controlo de Decay e Mix (Dry/Wet) sem bloquear a thread de áudio ao recalcular.
   - Para **Remoção de Ruídos**, implementa pelo menos um filtro/gate funcional em tempo real (HPF/LPF + gate/limiar baseado em RMS/nível) e deixa gancho limpo para denoiser nativo se disponível.

3. **Aplicação imediata e sem estalos (Parameter Smoothing):**
   - Usa `GtkAdjustment` como fonte única de verdade partilhada entre `GtkScale` e `GtkSpinButton` (com clamp nos limites e validação no Enter/blur).
   - Aplica smoothing exponencial por amostra/bloco (`coeff` derivado de `sample_rate`, rampa de ~10–20 ms) nos parâmetros para eliminar *zipper noise*.
   - Adiciona duplo clique (`GtkGestureClick` com `n_press == 2`) nos controlos para repor o valor padrão.

4. **Bypass real em cada efeito (sem estalo):**
   - Liga/adiciona o botão de **Bypass** em cada janela/popover de FX e no respetivo slot/chip do canal.
   - Executa o bypass via crossfade curto (10–20 ms) entre dry e wet no buffer de áudio, refletindo o estado ativo/bypassed com classes CSS no GTK4.

5. **Melhorias práticas essenciais:**
   - **Medição em tempo real:** Peak/RMS no Ganho/Saída e Gain Reduction do Compressor publicados via snapshot/atómicos e desenhados em `GtkDrawingArea`/`GtkLevelBar` via `glib::timeout_add_local`.
   - **Reset** por efeito (volta aos padrões).
   - **Comparação A/B** simples por janela/popover de FX.
   - **Limiter de segurança** no final do Master para evitar clipping digital.

6. **Restrições importantes:**
   - NÃO removas funcionalidades existentes nem alteres o layout/tema escuro além do necessário para Bypass, Reset, A/B e medidores.
   - NÃO bloqueies a main loop do GTK4 nem faças I/O/alocações na thread de áudio.
   - Mantém o código modular e comentado apenas nos pontos-chave da engine DSP e da ponte GTK4.

Ao finalizar, resume: ficheiros/módulos Rust e CSS alterados, o que ficou ligado à engine real e como testar rapidamente cada efeito (incluindo bypass/A/B, limiter e ausência de XRUNs/estalos).