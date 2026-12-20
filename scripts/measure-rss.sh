#!/usr/bin/env bash
# Livecore Studio V1.2 — medição de RSS da árvore de processos do aplicativo.
#
# Uso:
#   scripts/measure-rss.sh [opções]
#     --binary PATH       binário Tauri (padrão: target/release se existir, senão target/debug)
#     --seconds N         duração da medição em repouso (padrão: 12)
#     --record-ms MS      ativa o piloto E2E de gravação (LIVECORE_E2E_RECORD_MS)
#     --live-url URL      ativa o piloto E2E de transmissão (LIVECORE_E2E_LIVE_URL)
#     --capture           inclui captura de tela real do monitor no piloto E2E
#     --width / --height  resolução da cena do piloto E2E (padrão 1280x720)
#     --pause-ms MS       pausa no meio da sessão (LIVECORE_E2E_PAUSE_MS)
#     --out DIR           diretório de artefatos (padrão: /tmp/livecore-rss)
#     --interval SEG      intervalo de amostragem em segundos (padrão: 0.5)
#     --no-synthetic      usa fontes de áudio reais em vez da senoide sintética
#
# Saída: tabela por amostra, resumo (pico/média) e CSV em <out>/rss.csv.
# Também verifica que NENHUM descendente do app é processo Chromium/Electron
# (`--type=renderer`, `--type=gpu-process`, `--type=utility`, comm `electron`/`chrome`).
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
APP_DIR="$(cd "$HERE/.." && pwd)"
BIN=""
SECS=12
REC_MS=""
LIVE_URL=""
CAPTURE=0
W=1280
H=720
PAUSE_MS=""
OUT=/tmp/livecore-rss
INTERVAL=0.5
SYNTH=1
while [ $# -gt 0 ]; do
  case "$1" in
    --binary) BIN="$2"; shift 2;;
    --seconds) SECS="$2"; shift 2;;
    --record-ms) REC_MS="$2"; shift 2;;
    --live-url) LIVE_URL="$2"; shift 2;;
    --capture) CAPTURE=1; shift;;
    --width) W="$2"; shift 2;;
    --height) H="$2"; shift 2;;
    --pause-ms) PAUSE_MS="$2"; shift 2;;
    --out) OUT="$2"; shift 2;;
    --interval) INTERVAL="$2"; shift 2;;
    --no-synthetic) SYNTH=0; shift;;
    -h|--help) sed -n '2,22p' "$0"; exit 0;;
    *) echo "opção desconhecida: $1" >&2; exit 2;;
  esac
done
if [ -z "$BIN" ]; then
  if [ -x "$APP_DIR/src-tauri/target/release/livecore-studio" ]; then BIN="$APP_DIR/src-tauri/target/release/livecore-studio"
  else BIN="$APP_DIR/src-tauri/target/debug/livecore-studio"; fi
fi
[ -x "$BIN" ] || { echo "binário não encontrado: $BIN" >&2; exit 1; }
mkdir -p "$OUT"

export LIVECORE_LOG="$OUT/app.log"; : > "$LIVECORE_LOG"
[ "$SYNTH" = 1 ] && export LIVECORE_E2E_AUDIO=synthetic
EXTRA_SECS=0
if [ -n "$REC_MS" ] || [ -n "$LIVE_URL" ]; then
  export LIVECORE_E2E_QUIT=1 LIVECORE_E2E_WIDTH="$W" LIVECORE_E2E_HEIGHT="$H" LIVECORE_E2E_OUT_DIR="$OUT"
  [ "$CAPTURE" = 1 ] && export LIVECORE_E2E_CAPTURE=1
[ "$CAPTURE" = 1 ] && export LIVECORE_CAPTURE_PORTAL=0
  [ -n "$PAUSE_MS" ] && export LIVECORE_E2E_PAUSE_MS="$PAUSE_MS"
  [ -n "$REC_MS" ] && { export LIVECORE_E2E_RECORD_MS="$REC_MS"; EXTRA_SECS=$((REC_MS/1000 + 8)); }
  if [ -n "$LIVE_URL" ]; then
    export LIVECORE_E2E_LIVE_URL="$LIVE_URL"
    export LIVECORE_E2E_LIVE_MS="${LIVECORE_E2E_LIVE_MS:-6000}"
    EXTRA_SECS=$((LIVECORE_E2E_LIVE_MS/1000 + 4))
  fi
fi
TOTAL_SECS=$((SECS + EXTRA_SECS))

# Árvore de descendentes (PID raiz + filhos recursivos) via /proc.
descendants() {
  local p="$1" c
  echo "$p"
  for c in $(cat /proc/"$p"/task/*/children 2>/dev/null); do descendants "$c"; done
}
rss_kb() { awk '/^VmRSS:/{print $2}' "/proc/$1/status" 2>/dev/null || echo 0; }
comm_of() { tr -d '\0' < "/proc/$1/comm" 2>/dev/null || echo '?'; }
cmdline_of() { tr '\0' ' ' < "/proc/$1/cmdline" 2>/dev/null || true; }

CSV="$OUT/rss.csv"
echo "t_s,total_mb,detail" > "$CSV"
CHROMIUM_HITS="$OUT/chromium-descendants.txt"; : > "$CHROMIUM_HITS"
declare -A PEAK_BY_COMM=()
PEAK_TOTAL=0; SUM_TOTAL=0; N_SAMPLES=0; PEAK_FFMPEG=0; PEAK_WEBKIT=0; PEAK_APP=0

GDK_BACKEND="${GDK_BACKEND:-x11}" "$BIN" > "$OUT/app.stdout" 2>&1 &
APP_PID=$!
# Tempo em milissegundos inteiros (evita locale decimal vírgula em awk).
T0_NS=$(date +%s%N)
printf '%6s %10s  %s\n' "t(s)" "total(MB)" "detalhamento por processo"
while kill -0 "$APP_PID" 2>/dev/null; do
  EL_MS=$(( ($(date +%s%N) - T0_NS) / 1000000 ))
  EL=$(printf '%d.%d' $((EL_MS / 1000)) $(((EL_MS % 1000) / 100)))
  if [ "$EL_MS" -gt "$((TOTAL_SECS * 1000))" ]; then
    kill "$APP_PID" 2>/dev/null; break
  fi
  TOT=0; DETAIL=""
  for p in $(descendants "$APP_PID"); do
    r=$(rss_kb "$p"); [ -z "$r" ] && r=0
    c=$(comm_of "$p"); cmd=$(cmdline_of "$p")
    TOT=$((TOT + r))
    mb=$((r / 1024))
    DETAIL="$DETAIL ${c}=${mb}MB"
    # RSS do processo do app (exclui WebKit/ffmpeg/python) para o resumo
    case "$c" in
      ffmpeg*) [ "$r" -gt "$PEAK_FFMPEG" ] && PEAK_FFMPEG=$r;;
      WebKitWebProcess*) [ "$r" -gt "$PEAK_WEBKIT" ] && PEAK_WEBKIT=$r;;
      livecore-studio*) [ "$r" -gt "$PEAK_APP" ] && PEAK_APP=$r;;
    esac
    if echo "$cmd" | grep -qE -- '--type=(renderer|gpu-process|utility|zygote)'; then
      echo "$EL $c $cmd" >> "$CHROMIUM_HITS"
    fi
    case "$c" in electron|chrome|chromium*) echo "$EL $c $cmd" >> "$CHROMIUM_HITS";; esac
  done
  TOT_MB=$((TOT / 1024))
  printf '%6s %10s  %s\n' "$EL" "$TOT_MB" "$DETAIL"
  echo "$EL,$TOT_MB,\"${DETAIL# }\"" >> "$CSV"
  [ "$TOT_MB" -gt "$PEAK_TOTAL" ] && PEAK_TOTAL=$TOT_MB
  SUM_TOTAL=$((SUM_TOTAL + TOT_MB)); N_SAMPLES=$((N_SAMPLES + 1))
  sleep "$INTERVAL"
done
# Espera o encerramento limpo (máx. 15 s) e força se necessário.
for _ in $(seq 1 30); do kill -0 "$APP_PID" 2>/dev/null || break; sleep 0.5; done
if kill -0 "$APP_PID" 2>/dev/null; then kill -9 "$APP_PID" 2>/dev/null; fi
wait "$APP_PID" 2>/dev/null; APP_RC=$?

AVG=$(( N_SAMPLES > 0 ? SUM_TOTAL / N_SAMPLES : 0 ))
CHROMIUM_COUNT=$(wc -l < "$CHROMIUM_HITS")
echo
echo "=== Resumo ($(basename "$BIN")) ==="
echo "amostras=$N_SAMPLES intervalo=${INTERVAL}s  pico_total=${PEAK_TOTAL}MB  media_total=${AVG}MB  saida_app=$APP_RC"
echo "pico_app=$((PEAK_APP/1024))MB  pico_WebKitWebProcess=$((PEAK_WEBKIT/1024))MB  pico_ffmpeg=$((PEAK_FFMPEG/1024))MB"
echo "processos Chromium/Electron na árvore do app: $CHROMIUM_COUNT"
if [ "$PEAK_TOTAL" -lt 2048 ] && [ "$CHROMIUM_COUNT" -eq 0 ]; then echo "RESULTADO: OK (abaixo de 2 GB e sem Chromium/Electron)"; else echo "RESULTADO: FALHOU"; exit 1; fi
echo "CSV: $CSV  log: $OUT/app.log"
