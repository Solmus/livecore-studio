#!/usr/bin/env bash
# Livecore Studio V1.2 — inventário curto das dependências do Electron/Chromium no V1.1.
#
# Uso: scripts/audit-electron-deps.sh [diretório-do-V1.1]
# Saída: tabela Markdown em stdout (docs/INVENTARIO-DEPENDENCIAS-ELECTRON.md foi gerado a partir daqui).
#
# O script é somente leitura: não altera nada no V1.1.
set -u
ROOT="${1:-$(cd "$(dirname "$0")/../../livecore_studio_V1.1" && pwd)}"
if [ ! -d "$ROOT" ]; then
  echo "Diretório do V1.1 não encontrado: $ROOT" >&2
  exit 1
fi

count() { # count <rótulo> <regex> <arquivos...>
  local label="$1" rx="$2"; shift 2
  local total=0 detail=""
  local f n
  for f in "$@"; do
    [ -f "$f" ] || continue
    n=$(grep -E -c -- "$rx" "$f" 2>/dev/null || true)
    n=${n:-0}
    if [ "$n" -gt 0 ]; then
      total=$((total + n))
      detail="$detail \`${f#$ROOT/}\`=$n"
    fi
  done
  printf '| %s | %d | %s |\n' "$label" "$total" "${detail# }"
}

FILES=()
while IFS= read -r -d '' f; do FILES+=("$f"); done < <(
  find "$ROOT" -maxdepth 2 -type f \( -name '*.js' -o -name '*.html' -o -name '*.json' \) \
    -not -path '*/node_modules/*' -not -name 'package-lock.json' -print0 | sort -z
)

echo "### Arquivos analisados (V1.1)"
echo
for f in "${FILES[@]}"; do printf -- '- `%s` (%s linhas)\n' "${f#$ROOT/}" "$(wc -l < "$f")"; done
echo
echo "### Contagem de referências"
echo
echo '| Recurso / API | Ocorrências | Arquivos |'
echo '|---|---:|---|'
count '`require("electron")` / `electron`' 'require\(.electron.\)|from .electron.' "${FILES[@]}"
count '`ipcRenderer`' '\bipcRenderer\b' "${FILES[@]}"
count '`ipcMain.handle`' 'ipcMain\.handle' "${FILES[@]}"
count '`ipcMain.on`' 'ipcMain\.on\(' "${FILES[@]}"
count '`webContents`' '\bwebContents\b' "${FILES[@]}"
count '`BrowserWindow`' '\bBrowserWindow\b' "${FILES[@]}"
count '`screen` (display API)' '\bscreen\.(getAllDisplays|getPrimaryDisplay)' "${FILES[@]}"
count '`dialog`' '\bdialog\.(show|showSaveDialog|showOpenDialog)' "${FILES[@]}"
count '`shell.openExternal`' 'shell\.openExternal' "${FILES[@]}"
count '`app.getPath`' 'app\.getPath' "${FILES[@]}"
count '`AudioContext`' '\bAudioContext\b' "${FILES[@]}"
count '`AudioWorklet`' '\bAudioWorklet\b' "${FILES[@]}"
count '`MediaRecorder`' '\bMediaRecorder\b' "${FILES[@]}"
count '`createMediaStreamDestination`' 'createMediaStreamDestination' "${FILES[@]}"
count '`captureStream`' '\bcaptureStream\b' "${FILES[@]}"
count '`getUserMedia`' '\bgetUserMedia\b' "${FILES[@]}"
count '`getDisplayMedia`' '\bgetDisplayMedia\b' "${FILES[@]}"
count '`requestAnimationFrame`' '\brequestAnimationFrame\b' "${FILES[@]}"
count '`canvas` / `getContext`' 'getContext\(' "${FILES[@]}"
count '`drawImage`' '\bdrawImage\b' "${FILES[@]}"
count '`getImageData` / `putImageData`' '\b(get|put)ImageData\b' "${FILES[@]}"
count '`toDataURL` / `toBlob`' '\bto(DataURL|Blob)\b' "${FILES[@]}"
count '`electronAPI`/`livecoreAPI`' 'livecoreAPI' "${FILES[@]}"
count '`ipcRenderer.invoke`' 'ipcRenderer\.invoke' "${FILES[@]}"
count '`ipcRenderer.sendSync`' 'ipcRenderer\.sendSync' "${FILES[@]}"
count '`ipcRenderer.on`/`send`' 'ipcRenderer\.(on|send)\(' "${FILES[@]}"
count '`child_process` (spawn/exec)' 'child_process|spawn\(|execFile' "${FILES[@]}"
count '`ffmpeg`' '\bffmpeg\b' "${FILES[@]}"
count '`parec` / PulseAudio' '\bparec\b|pactl' "${FILES[@]}"
count '`capture-helper.py`' 'capture-helper' "${FILES[@]}"
echo
echo "### Onde estão as cópias de frame (pixels) no V1.1"
echo
for f in "${FILES[@]}"; do
  grep -n -E 'drawImage\(|getImageData\(|putImageData\(|createImageBitmap\(|toDataURL\(|toBlob\(|new ImageData' "$f" 2>/dev/null \
    | sed "s|^|${f#$ROOT/}:|" | head -40
done
echo
echo "### Processos/arquivos do Electron"
echo
find "$ROOT" -maxdepth 2 -type f \( -name 'main.js' -o -name 'preload.js' -o -name 'package.json' -o -name '*.html' \) -not -path '*/node_modules/*' | sort | while read -r f; do
  printf -- '- `%s` (%s bytes)\n' "${f#$ROOT/}" "$(stat -c%s "$f")"
done
