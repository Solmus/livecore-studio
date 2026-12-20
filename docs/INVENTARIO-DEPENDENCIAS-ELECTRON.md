# Inventário de dependências do Electron/Chromium — Livecore Studio V1.1

Gerado por `scripts/audit-electron-deps.sh` (somente leitura sobre `livecore_studio_V1.1/`).
O objetivo é dimensionar o que precisava ser substituído para tirar o aplicativo do runtime
Electron/Chromium (≈ 2 GB de RAM em uso) e levá-lo para Tauri + WebKitGTK + motor nativo em
Rust/FFmpeg (V1.2).

## Resumo executivo

| Camada do V1.1 | Tecnologia | Situação no V1.2 |
|---|---|---|
| Janela / ciclo de vida (`BrowserWindow`, `app`, `screen`, `dialog`, `shell`) | Electron (`electron/main.js`, 1.107 linhas) | Substituído por Tauri 2 (`src-tauri/src/cmd.rs`, `lib.rs`, plugins `dialog` e `opener`) |
| Ponte de IPC (`ipcMain.handle`/`on`, `ipcRenderer.invoke`/`on`/`sendSync`) | Electron IPC (25 canais `handle`, 4 `on`) | `ui/livecore-tauri-shim.js` mantém o mesmo contrato `window.livecoreAPI` sobre `invoke`/`listen` do Tauri |
| Motor de composição e saída (`livecore-engine.js`, 1.732 linhas) | Canvas 2D + `requestAnimationFrame` + `captureStream` + `MediaRecorder` (WebM) + `AudioContext`/`AudioWorklet` no renderer | `src-tauri/src/compose` (tiny-skia + fontdue) + `src-tauri/src/engine` (relógio 60 Hz CFR + FFmpeg filho H.264/AAC) |
| Áudio | `AudioContext`/`AudioWorklet` + `createMediaStreamDestination` + `MediaRecorder` no renderer | `src-tauri/src/audio` (hub nativo: `parec` do PulseAudio/PipeWire, anéis de 1 s, mixer 20 ms; modo sintético para testes) |
| Captura de tela/janela | `getDisplayMedia`/`getUserMedia` no renderer + `capture-helper.py` (Mutter ScreenCast) via `child_process.spawn` | `src-tauri/src/capture` reutiliza `sidecar/capture-helper.py` (fase 2: PipeWire nativo), com buffer *latest frame wins* e preview por pull |
| Webcam | `getUserMedia` no renderer | V4L2 nativo em Rust (`v4l`, `src-tauri/src/capture/v4l2.rs`); o WebView recebe apenas um stream placeholder para a UI |
| Detecção de hardware | `enumerateDevices` + IPC `hardware:detect` | `v4l2::list_cameras()` + `pactl -f json` no backend Rust |

## Contagem de referências (resultado real do script)

### Arquivos analisados (V1.1)

- `electron/main.js` (1107 linhas)
- `electron/preload.js` (144 linhas)
- `index.html` (10656 linhas)
- `livecore-engine.js` (1732 linhas)
- `package.json` (18 linhas)
- `preview.html` (70 linhas)

### Contagem de referências

| Recurso / API | Ocorrências | Arquivos |
|---|---:|---|
| `require("electron")` / `electron` | 3 | `electron/main.js`=1 `electron/preload.js`=1 `preview.html`=1 |
| `ipcRenderer` | 42 | `electron/preload.js`=39 `preview.html`=3 |
| `ipcMain.handle` | 25 | `electron/main.js`=25 |
| `ipcMain.on` | 4 | `electron/main.js`=4 |
| `webContents` | 5 | `electron/main.js`=5 |
| `BrowserWindow` | 4 | `electron/main.js`=4 |
| `screen` (display API) | 6 | `electron/main.js`=6 |
| `dialog` | 2 | `electron/main.js`=2 |
| `shell.openExternal` | 3 | `electron/main.js`=3 |
| `app.getPath` | 5 | `electron/main.js`=5 |
| `AudioContext` | 2 | `index.html`=1 `livecore-engine.js`=1 |
| `AudioWorklet` | 2 | `livecore-engine.js`=2 |
| `MediaRecorder` | 5 | `livecore-engine.js`=5 |
| `createMediaStreamDestination` | 1 | `livecore-engine.js`=1 |
| `captureStream` | 12 | `index.html`=9 `livecore-engine.js`=3 |
| `getUserMedia` | 13 | `index.html`=9 `livecore-engine.js`=4 |
| `getDisplayMedia` | 12 | `electron/main.js`=2 `index.html`=7 `livecore-engine.js`=3 |
| `requestAnimationFrame` | 3 | `index.html`=3 |
| `canvas` / `getContext` | 8 | `index.html`=5 `livecore-engine.js`=2 `preview.html`=1 |
| `drawImage` | 6 | `index.html`=4 `livecore-engine.js`=2 |
| `getImageData` / `putImageData` | 0 |  |
| `toDataURL` / `toBlob` | 6 | `electron/main.js`=1 `index.html`=3 `livecore-engine.js`=1 `preview.html`=1 |
| `electronAPI`/`livecoreAPI` | 45 | `electron/main.js`=1 `electron/preload.js`=4 `index.html`=38 `livecore-engine.js`=2 |
| `ipcRenderer.invoke` | 25 | `electron/preload.js`=25 |
| `ipcRenderer.sendSync` | 1 | `electron/preload.js`=1 |
| `ipcRenderer.on`/`send` | 9 | `electron/preload.js`=7 `preview.html`=2 |
| `child_process` (spawn/exec) | 6 | `electron/main.js`=6 |
| `ffmpeg` | 7 | `electron/main.js`=6 `livecore-engine.js`=1 |
| `parec` / PulseAudio | 9 | `electron/main.js`=7 `livecore-engine.js`=2 |
| `capture-helper.py` | 1 | `electron/main.js`=1 |

### Onde estão as cópias de frame (pixels) no V1.1

electron/main.js:889:          thumbnail: s.thumbnail.isEmpty() ? '' : s.thumbnail.toDataURL(),
index.html:4895:      return c.toDataURL('image/png');
index.html:4930:          ctx.drawImage(video, 0, 0, cw, ch);
index.html:4931:          resolve({ thumb: c.toDataURL('image/jpeg', 0.78), width: sw, height: sh });
index.html:5164:      ctx.drawImage(bmp, crop.sx, crop.sy, crop.sw, crop.sh, (cw - dw) / 2, (ch - dh) / 2, dw, dh);
index.html:5177:        ctx.drawImage(bmp, 0, 0, bmp.width, bmp.height, 0, 0, cw, ch);
index.html:5180:        ctx.drawImage(bmp, crop.sx, crop.sy, crop.sw, crop.sh, 0, 0, cw, ch);
index.html:5326:          const bmp = await createImageBitmap(blob);
index.html:5577:      return c.toDataURL('image/jpeg', 0.75);
livecore-engine.js:225:    ctx.drawImage(src, x + (w - dw) / 2, y + (h - dh) / 2, dw, dh);
livecore-engine.js:1215:      pctx.drawImage(E.canvas, 0, 0, pw, ph);
livecore-engine.js:1216:      api.sendPreviewFrame(pc.toDataURL('image/jpeg', 0.72));
preview.html:65:        img.src = c.toDataURL('image/png');

### Processos/arquivos do Electron

- `electron/main.js` (41664 bytes)
- `electron/preload.js` (6357 bytes)
- `index.html` (402305 bytes)
- `package.json` (483 bytes)
- `preview.html` (2716 bytes)

## Observações sobre cópias de frame (pixels)

No V1.1 os pixels da cena passam por vários pontos no processo renderer do Chromium:

1. `index.html` — miniaturas e previews: `ctx.drawImage(video|bmp, …)` (linhas 4930, 5164, 5177,
   5180) e `canvas.toDataURL('image/jpeg'|'image/png')` (linhas 4895, 4931, 5577).
   Isso continua existindo no V1.2 **apenas para a UI** (miniaturas e preview do editor);
   não alimenta a saída.
2. `livecore-engine.js` — composição do quadro de saída: `ctx.drawImage(src, …)` (linha 225) e
   cópia para o canvas de preview (`pctx.drawImage(E.canvas, …)` + `toDataURL`, linhas 1215-1216).
   **Removido no V1.2**: a composição e o envio acontecem em `src-tauri/src/compose` +
   `src-tauri/src/engine`, sem Canvas/`MediaRecorder` no renderer.
3. `preview.html` — janela de projeção usava `require('electron')`/`ipcRenderer` e `toDataURL`.
   No V1.2 existe `ui/preview.html` sem Electron (eventos Tauri), porém a abertura automática
   da janela de projeção ficou pendente para a fase 2 (`peek_open` responde `ok:false`).

`getImageData`/`putImageData` não são usados no V1.1.

## O que foi eliminado do caminho de saída

- `AudioContext`, `AudioWorklet`, `createMediaStreamDestination` e `MediaRecorder` no renderer
  (contagem acima: 2, 2, 1 e 5 ocorrências) → nenhuma delas existe em
  `ui/livecore-tauri-engine.js`; a saída de áudio é PCM s16le gerada em Rust e entregue ao
  FFmpeg pelo fd 3.
- `canvas.captureStream` e `requestAnimationFrame` para compor a saída → substituídos pelo
  relógio absoluto de 60 Hz em `src-tauri/src/engine/mod.rs`.
- `getDisplayMedia` no renderer → captura real pelo auxiliar (`sidecar/capture-helper.py`)
  orquestrado por `src-tauri/src/capture/mod.rs`; o renderer só recebe JPEGs de preview
  limitados a ~12 fps (`LIVECORE_UI_PREVIEW_FPS`).
