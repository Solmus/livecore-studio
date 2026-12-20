#!/usr/bin/env bash
# Livecore Studio V1.2 — verificação ponta a ponta da migração para Tauri + motor nativo.
#
# Executa, em sequência, com o binário release (ou o caminho em $BIN):
#   1. RSS em repouso com a janela aberta (12 s) + ausência de processos Chromium/Electron
#   2. RSS durante gravação 1920x1080@60 (8 s) + validação do MP4 (ffprobe: 60 fps CFR,
#      H.264/AAC 48 kHz estéreo, duração A/V, buracos de pts, decodificação completa)
#   3. Pausa/retomada da gravação (6 s com 1,5 s de pausa)
#   4. Transmissão RTMP para um receptor local (ffmpeg -listen 1) + validação do FLV
#   5. Reconexão automática: receptor cai no meio da transmissão e volta
#   6. Captura real de tela (helper Python / Mutter ScreenCast) com gravação
#
# Uso: scripts/verify-migration.sh [--no-build]
# Saída: resumo [OK]/[FALHA] e artefatos em /tmp/livecore-verify (ou $OUT).
set -u
HERE="$(cd "$(dirname "$0")" && pwd)"
APP_DIR="$(cd "$HERE/.." && pwd)"
OUT="${OUT:-/tmp/livecore-verify}"
BUILD=1
[ "${1:-}" = "--no-build" ] && BUILD=0
PORT_LIVE="${PORT_LIVE:-1935}"
PORT_RECONN="${PORT_RECONN:-1936}"
mkdir -p "$OUT"
rm -rf "$OUT/record" "$OUT/rss-rest" "$OUT/rss-record" "$OUT/pause" "$OUT/capture"
for f in "$OUT"/live-recv.flv "$OUT"/recv-a.flv "$OUT"/recv-b.flv; do rm -f "$f"; done

PASS=0; FAIL=0
ok()  { PASS=$((PASS+1)); echo "  [OK]    $*"; }
bad() { FAIL=$((FAIL+1)); echo "  [FALHA] $*"; }
has() { # has <arquivo> <texto> <descrição>
  if grep -q -- "$2" "$1" 2>/dev/null; then ok "$3"; else bad "$3 (não achei '$2' em $(basename "$1"))"; fi
}
jget() { # jget <arquivo> <tag> <chave jq>
  grep -h "\[$2\] " "$1" 2>/dev/null | tail -1 | sed 's/^[^{]*//' | jq -r "$3" 2>/dev/null
}
num_ge() { awk -v a="$1" -v b="$2" 'BEGIN{exit !(a+0 >= b+0)}'; }
num_le() { awk -v a="$1" -v b="$2" 'BEGIN{exit !(a+0 <= b+0)}'; }
check_ffprobe_streams() { # check_ffprobe_streams <arquivo> <rótulo> <min_duração> [codec_regex]
  local f="$1" lab="$2" mind="$3" want="${4:-h264}" v a vc
  v=$(ffprobe -v error -select_streams v:0 -show_entries stream=codec_name,avg_frame_rate,r_frame_rate,width,height -of json "$f" 2>/dev/null)
  a=$(ffprobe -v error -select_streams a:0 -show_entries stream=codec_name,sample_rate,channels -of json "$f" 2>/dev/null)
  vc=$(jq -r '.streams[0].codec_name // empty' <<<"$v")
  if [[ "$vc" =~ ^($want)$ ]]; then ok "$lab: vídeo ${vc^^}"; else bad "$lab: vídeo esperado ($want), obtido '$vc'"; fi
  [ "$(jq -r '.streams[0].avg_frame_rate // empty' <<<"$v")" = "60/1" ] && ok "$lab: avg_frame_rate=60/1" || bad "$lab: avg_frame_rate != 60/1 ($(jq -r '.streams[0].avg_frame_rate' <<<"$v"))"
  [ "$(jq -r '.streams[0].codec_name // empty' <<<"$a")" = "aac" ] && ok "$lab: áudio AAC" || bad "$lab: áudio AAC ausente"
  [ "$(jq -r '.streams[0].sample_rate // empty' <<<"$a")" = "48000" ] && ok "$lab: áudio 48 kHz" || bad "$lab: áudio não está em 48 kHz"
  [ "$(jq -r '.streams[0].channels // empty' <<<"$a")" = "2" ] && ok "$lab: áudio estéreo" || bad "$lab: áudio não é estéreo"
  local dur
  dur=$(ffprobe -v error -show_entries format=duration -of csv=p=0 "$f" 2>/dev/null | head -1)
  if num_ge "$dur" "$mind"; then ok "$lab: duração ${dur}s >= ${mind}s"; else bad "$lab: duração ${dur}s < ${mind}s"; fi
  if ffmpeg -v error -i "$f" -f null - >/dev/null 2>"$OUT/.dec.err" && [ ! -s "$OUT/.dec.err" ]; then
    ok "$lab: decodificação completa sem erros"
  else
    bad "$lab: erros ao decodificar ($(head -1 "$OUT/.dec.err"))"
  fi
}

echo "================ 0. Binário ================"
if [ "$BUILD" = 1 ]; then
  bash -c 'source "$HOME/.local/bin/livecore-build-env" 2>/dev/null; cd "$1/src-tauri" && cargo build --release' _ "$APP_DIR" > "$OUT/build.log" 2>&1 \
    && ok "cargo build --release" || bad "cargo build --release (ver $OUT/build.log)"
  W=$(grep -c '^warning' "$OUT/build.log" || true)
  [ "$W" = 0 ] && ok "build sem warnings" || bad "build com $W warnings"
fi
BIN="${BIN:-$APP_DIR/src-tauri/target/release/livecore-studio}"
[ -x "$BIN" ] || { echo "binário não encontrado: $BIN"; exit 1; }
echo "  binário: $BIN ($(stat -c%s "$BIN") bytes)"

run_app() { # run_app <segundos-timeout> <log> <env...>
  local to="$1" log="$2"; shift 2
  env LIVECORE_LOG="$log" GDK_BACKEND="${GDK_BACKEND:-x11}" "$@" timeout "$to" "$BIN" > "$log.stdout" 2>&1
}

echo "================ 1. RSS em repouso (janela aberta) ================"
if "$HERE/measure-rss.sh" --binary "$BIN" --seconds 12 --interval 0.5 --out "$OUT/rss-rest" > "$OUT/rss-rest.txt" 2>&1; then
  ok "RSS em repouso: $(grep -E 'pico_total=' "$OUT/rss-rest.txt" | head -1)"
  ok "sem Chromium/Electron na árvore ($(grep 'Chromium/Electron' "$OUT/rss-rest.txt" | head -1))"
else
  bad "RSS em repouso / checagem de Chromium (ver $OUT/rss-rest.txt)"
fi
grep -E "^ +[0-9]" "$OUT/rss-rest.txt" | sed -n '1p;$p' | sed 's/^/    /'

echo "================ 2. Gravação 1920x1080@60 + RSS ================"
# O measure-rss também roda o piloto E2E de gravação e grava o MP4 em $OUT/rss-record.
if LIVECORE_E2E_LIVE_MS=0 "$HERE/measure-rss.sh" --binary "$BIN" --seconds 6 --record-ms 8000 --width 1920 --height 1080 \
      --interval 0.5 --out "$OUT/rss-record" > "$OUT/rss-record.txt" 2>&1; then
  ok "RSS durante gravação 1080p60: $(grep -E 'pico_total=' "$OUT/rss-record.txt" | head -1)"
else
  bad "RSS durante gravação / checagem de Chromium (ver $OUT/rss-record.txt)"
fi
grep -E "^ +[0-9]" "$OUT/rss-record.txt" | sed -n '1p;4p;$p' | sed 's/^/    /'
RLOG="$OUT/rss-record/app.log"
MP4=$(ls -t "$OUT/rss-record"/*.mp4 2>/dev/null | head -1)
has "$RLOG" "\[e2e-record-done\]" "piloto E2E de gravação concluiu"
if [ -n "$MP4" ] && [ -s "$MP4" ]; then
  ok "MP4 gerado: $(basename "$MP4") ($(stat -c%s "$MP4") bytes)"
  FR=$(jget "$RLOG" "e2e-record-done" '.frames'); LT=$(jget "$RLOG" "e2e-record-done" '.lateTicks')
  WA=$(jget "$RLOG" "e2e-record-done" '.writeAvgMs'); WM=$(jget "$RLOG" "e2e-record-done" '.writeMaxMs')
  DR=$(jget "$RLOG" "e2e-record-done" '.durationMs'); OKR=$(jget "$RLOG" "e2e-record-done" '.ok')
  echo "    frames=$FR durationMs=$DR lateTicks=$LT writeAvgMs=$WA writeMaxMs=$WM ok=$OKR"
  [ "$OKR" = "true" ] && ok "sessão de gravação ok=true" || bad "sessão de gravação ok!=$OKR"
  if num_ge "$FR" 470; then ok "frames >= 470 em ~8 s (≈60 fps: $FR)"; else bad "somente $FR frames em ~8 s"; fi
  [ "$LT" = "0" ] && ok "lateTicks=0 (relógio 60 Hz sem atraso)" || bad "lateTicks=$LT"
  if num_le "$WM" 120; then ok "writeMaxMs=${WM}ms (sem bloqueio do FFmpeg)"; else bad "writeMaxMs=${WM}ms"; fi
  check_ffprobe_streams "$MP4" "MP4" 7.8 "h264|hevc"
  read -r VF VD AF AD <<<"$(ffprobe -v error -show_entries stream=codec_type,nb_frames,duration -of json "$MP4" \
      | python3 -c 'import json,sys; d=json.load(sys.stdin)["streams"]; v=[s for s in d if s["codec_type"]=="video"][0]; a=[s for s in d if s["codec_type"]=="audio"][0]; print(v.get("nb_frames","0"), v.get("duration","0"), a.get("nb_frames","0"), a.get("duration","0"))')"
  echo "    vídeo: nb_frames=$VF duração=${VD}s | áudio: nb_frames=$AF duração=${AD}s"
  if num_ge "$VF" 470; then ok "MP4 contém >= 470 quadros de vídeo ($VF)"; else bad "MP4 contém apenas $VF quadros"; fi
  DRIFT=$(python3 -c "print(f'{abs(float(\"$VD\")-float(\"$AD\")):.4f}')")
  if num_le "$DRIFT" 0.12; then ok "drift A/V de duração = ${DRIFT}s (<= 0,12 s)"; else bad "drift A/V de duração = ${DRIFT}s"; fi
  GAPS=$(ffprobe -v error -select_streams v:0 -show_entries packet=pts_time -of csv=p=0 "$MP4" | python3 -c '
import sys
pts=[float(l.split(",")[0]) for l in sys.stdin if l.strip() and l.split(",")[0]!=""]
g=[round(b-a,6) for a,b in zip(pts,pts[1:])]
bad=[x for x in g if x < 0.0157 or x > 0.0177]
print(f"pkts={len(pts)} min_gap={min(g):.6f} max_gap={max(g):.6f} gaps_fora_de_16.667ms={len(bad)}")')
  echo "    vídeo pts: $GAPS"
  has "$RLOG" "\[stats-record\]" "log stats-record presente"
else
  bad "MP4 não foi gerado em $OUT/rss-record"
fi

echo "================ 3. Pausa/retomada da gravação ================"
mkdir -p "$OUT/pause"
run_app 35 "$OUT/pause.log" LIVECORE_E2E_AUDIO=synthetic LIVECORE_E2E_RECORD_MS=6000 LIVECORE_E2E_PAUSE_MS=1500 \
    LIVECORE_E2E_OUT_DIR="$OUT/pause" LIVECORE_E2E_QUIT=1 LIVECORE_E2E_WIDTH=1280 LIVECORE_E2E_HEIGHT=720 >/dev/null 2>&1
PLOG="$OUT/pause.log"
PF=$(jget "$PLOG" "e2e-record-done" '.frames'); POK=$(jget "$PLOG" "e2e-record-done" '.ok')
PMP4=$(ls -t "$OUT/pause"/*.mp4 2>/dev/null | head -1)
echo "    frames=$PF ok=$POK"
[ "$POK" = "true" ] && ok "gravação com pausa ok=true" || bad "gravação com pausa ok=$POK"
# Durante a pausa o motor continua escrevendo o quadro congelado a 60 Hz (gravação não corta):
# o MP4 tem a duração cheia (~6 s ≈ 360 quadros) com ~1,5 s de vídeo congelado e áudio silenciado.
if num_ge "$PF" 350 && num_le "$PF" 375; then ok "frames=$PF coerente com 6 s de saída CFR (quadro congelado durante a pausa)"; else bad "frames=$PF fora do esperado (~360)"; fi
has "$PLOG" "paused=true" "estado paused=true registrado nos stats"
if [ -n "$PMP4" ]; then
  check_ffprobe_streams "$PMP4" "MP4(pausa)" 5.8 "h264|hevc"
  SIL=$(ffmpeg -hide_banner -nostats -i "$PMP4" -af silencedetect=noise=-50dB:d=0.8 -f null - 2>&1 | grep -c "silence_start" || true)
  [ "$SIL" -ge 1 ] && ok "silêncio detectado no áudio durante a pausa (silence_start=$SIL)" || bad "nenhum trecho de silêncio >= 0,8 s durante a pausa"
else
  bad "MP4 da pausa não gerado"
fi

echo "================ 4. Transmissão RTMP local (6 s) ================"
( ffmpeg -hide_banner -loglevel warning -listen 1 -f flv -i "rtmp://127.0.0.1:$PORT_LIVE/live/test" -c copy -y "$OUT/live-recv.flv" > "$OUT/live-recv.log" 2>&1 ) &
RPID=$!
sleep 0.8
run_app 40 "$OUT/live.log" LIVECORE_E2E_AUDIO=synthetic LIVECORE_E2E_LIVE_URL="rtmp://127.0.0.1:$PORT_LIVE/live/test" LIVECORE_E2E_LIVE_MS=6000 \
    LIVECORE_E2E_QUIT=1 LIVECORE_E2E_WIDTH=1280 LIVECORE_E2E_HEIGHT=720 >/dev/null 2>&1
wait "$RPID" 2>/dev/null
has "$OUT/live.log" "\[e2e-live-done\]" "piloto E2E de live concluiu"
LF=$(jget "$OUT/live.log" "e2e-live-done" '.frames'); LOK=$(jget "$OUT/live.log" "e2e-live-done" '.ok'); LRC=$(jget "$OUT/live.log" "e2e-live-done" '.reconnects')
echo "    frames=$LF ok=$LOK reconnects=$LRC"
[ "$LOK" = "true" ] && ok "live ok=true" || bad "live ok=$LOK"
[ "$LRC" = "0" ] && ok "live sem quedas (reconnects=0)" || bad "live teve reconnects=$LRC"
if [ -s "$OUT/live-recv.flv" ]; then
  ok "FLV recebido: $(stat -c%s "$OUT/live-recv.flv") bytes"
  check_ffprobe_streams "$OUT/live-recv.flv" "FLV" 5.0
  LVD=$(ffprobe -v error -select_streams v:0 -show_entries stream=width,height -of csv=p=0 "$OUT/live-recv.flv" | head -1)
  [ "$LVD" = "1280,720" ] && ok "FLV 1280x720" || bad "FLV resolução inesperada: $LVD"
else
  bad "FLV não chegou ao receptor local"
fi

echo "================ 5. Reconexão automática (receptor cai e volta) ================"
rm -f "$OUT/recv-a.flv" "$OUT/recv-b.flv" "$OUT/reconnect.timeline"
( ffmpeg -hide_banner -loglevel warning -listen 1 -f flv -i "rtmp://127.0.0.1:$PORT_RECONN/live/test" -c copy -t 2.5 -y "$OUT/recv-a.flv" > "$OUT/recv-a.log" 2>&1
  echo "[recv-a saiu $(date +%T.%3N)]" >> "$OUT/reconnect.timeline" ) &
sleep 0.8
run_app 45 "$OUT/reconnect.log" LIVECORE_E2E_AUDIO=synthetic LIVECORE_E2E_LIVE_URL="rtmp://127.0.0.1:$PORT_RECONN/live/test" LIVECORE_E2E_LIVE_MS=12000 \
    LIVECORE_E2E_QUIT=1 LIVECORE_E2E_WIDTH=1280 LIVECORE_E2E_HEIGHT=720 >/dev/null 2>&1 &
APID=$!
# 2º receptor: espera o 1º sair e sobe tentando até aceitar
( for try in 1 2 3 4 5 6 7 8 9 10 11 12; do
    sz=0; [ -f "$OUT/recv-b.flv" ] && sz=$(stat -c%s "$OUT/recv-b.flv" 2>/dev/null || echo 0)
    [ "$sz" -gt 20000 ] && break
    rm -f "$OUT/recv-b.flv"
    ffmpeg -hide_banner -loglevel warning -listen 1 -f flv -i "rtmp://127.0.0.1:$PORT_RECONN/live/test" -c copy -t 8 -y "$OUT/recv-b.flv" > "$OUT/recv-b.log" 2>&1
    sz=$(stat -c%s "$OUT/recv-b.flv" 2>/dev/null || echo 0)
    echo "[recv-b tentativa $try size=$sz $(date +%T.%3N)]" >> "$OUT/reconnect.timeline"
    [ "$sz" -gt 20000 ] && break
    sleep 0.3
  done ) &
BPID=$!
wait "$APID" 2>/dev/null
sleep 1.5
kill "$BPID" 2>/dev/null; wait 2>/dev/null
cat "$OUT/reconnect.timeline" | sed 's/^/    /'
has "$OUT/reconnect.log" "reconectado (tentativa 1)" "log registra 'reconectado (tentativa 1)'"
has "$OUT/reconnect.log" "reconnects=1" "stats registram reconnects=1"
if [ -s "$OUT/recv-a.flv" ] && [ -s "$OUT/recv-b.flv" ]; then
  ok "receptor A recebeu $(stat -c%s "$OUT/recv-a.flv") bytes antes da queda"
  ok "receptor B recebeu $(stat -c%s "$OUT/recv-b.flv") bytes depois da reconexão"
  check_ffprobe_streams "$OUT/recv-b.flv" "FLV(reconectado)" 3.0
else
  bad "reconexão não produziu os dois arquivos (A=$(stat -c%s "$OUT/recv-a.flv" 2>/dev/null || echo 0) B=$(stat -c%s "$OUT/recv-b.flv" 2>/dev/null || echo 0))"
fi

echo "================ 6. Captura real de tela + gravação (5 s) ================"
mkdir -p "$OUT/capture"
run_app 40 "$OUT/capture.log" LIVECORE_E2E_AUDIO=synthetic LIVECORE_E2E_RECORD_MS=5000 LIVECORE_E2E_CAPTURE=1 LIVECORE_CAPTURE_PORTAL=0 \
    LIVECORE_E2E_OUT_DIR="$OUT/capture" LIVECORE_E2E_QUIT=1 LIVECORE_E2E_WIDTH=1280 LIVECORE_E2E_HEIGHT=720 >/dev/null 2>&1
CLOG="$OUT/capture.log"
has "$CLOG" "\[e2e-helper-sources\]" "helper de captura listou fontes (monitores/janelas)"
[ "$(jget "$CLOG" "e2e-acquire" '.ok')" = "true" ] && ok "captura real adquirida ($(jget "$CLOG" "e2e-acquire" '.sourceId'))" || bad "captura real falhou"
CMETA=$(jget "$CLOG" "e2e-framestats" '.meta'); CPULLED=$(jget "$CLOG" "e2e-framestats" '.pulled')
echo "    preview pull: meta=$CMETA pulled=$CPULLED"
if num_ge "$CPULLED" 5; then ok "quadros de captura entregues à UI ($CPULLED)"; else bad "poucos quadros de captura entregues ($CPULLED)"; fi
[ "$(jget "$CLOG" "e2e-record-done" '.ok')" = "true" ] && ok "gravação com captura real ok=true" || bad "gravação com captura real falhou"
CF=$(jget "$CLOG" "e2e-record-done" '.frames'); CLT=$(jget "$CLOG" "e2e-record-done" '.lateTicks')
if num_ge "$CF" 290 && [ "$CLT" = "0" ]; then ok "frames=$CF lateTicks=$CLT com captura real"; else bad "frames=$CF lateTicks=$CLT com captura real"; fi

echo
echo "================ RESUMO ================"
echo "PASS=$PASS FAIL=$FAIL  (artefatos em $OUT)"
[ "$FAIL" -eq 0 ]
