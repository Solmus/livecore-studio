Implementa em **Rust + GTK4** (`gtk4-rs`) o modal/diálogo **Configurar Gravação** para o **Livecore Studio**, reproduzindo fielmente o layout, os controlos e o estilo visual escuro da imagem anexada, com estado reativo e persistência de configuração.

1. **Inspeção e arquitetura:**
   - Localiza os módulos de configuração/gravação e o `CssProvider` atual do projeto.
   - Cria um struct serializável `RecordingConfig` (`serde` / JSON ou TOML) como fonte única de verdade, ligado a `GtkAdjustment` partilhados entre `GtkScale` e `GtkSpinButton`.
   - Garante que as alterações se aplicam apenas na próxima gravação (e mostram o aviso correspondente no topo).

2. **Estrutura visual e componentes (GTK4):**
   - **Cabeçalho:** título `Configurar Gravação` e botão de fechar (`×`).
   - **Perfis rápidos:** botões `Desempenho (jogo)`, `Equilibrado` e `Qualidade` com *tooltip* contextual (ex.: `30 fps + 720p + p1: menor impacto no FPS do jogo`).
   - **Secção VÍDEO:**
     - `Resolução de saída` (`GtkDropDown` com `1280 × 720 (HD — mais leve)`, `1920 × 1080`, etc.) + ícone `?` com `tooltip-text`.
     - `Codificador` (`Automático (NVENC → VA-API → x264)` e opções disponíveis).
     - `Taxa de quadros (FPS)`: `GtkScale` + `GtkSpinButton` sincronizados (`fps`).
     - `Codec de vídeo` (`H.265 / HEVC (arquivos menores)`, `H.264`, etc.).
     - `Preset do encoder` (`p1 — Mais rápido (menor uso de GPU)`, etc.).
     - `Qualidade (CQ / CRF)`: `GtkScale` + `GtkSpinButton` (`CQ/CRF`).
     - `Intervalo de keyframe`: `GtkScale` + `GtkSpinButton` (`s`).
     - `Áudio AAC`: `GtkScale` + `GtkSpinButton` (`kbps`).
   - **Secção ARQUIVO:**
     - `Pasta de gravação` (`GtkEntry` com `~/Vídeos/Livecore` por defeito) + botão `Escolher...` que abre `GtkFileDialog` (seleção de pasta).
   - **Rodapé:** botões `Cancelar` e `Salvar` (com destaque vermelho/coral no botão principal).

3. **Interações e validação:**
   - Sincroniza sliders e campos numéricos com clamp de mínimos/máximos e validação no Enter/blur.
   - Ao clicar num perfil rápido, atualiza os campos de vídeo e o *tooltip* descritivo.
   - `Cancelar` descarta alterações não guardadas e fecha o diálogo; `Salvar` persiste `RecordingConfig` em disco e devolve a configuração ao pipeline de gravação.

4. **Estilo CSS:**
   - Mantém o tema escuro, bordas subtis, acentos vermelhos/corais nos sliders ativos e no `Salvar`, e o contorno de destaque nos tooltips sem quebrar o CSS global do Livecore Studio.

Ao finalizar, resume os ficheiros Rust/CSS criados ou alterados, como o estado liga ao encoder/gravação e como testar perfis rápidos, seleção de pasta e persistência.