#!/usr/bin/env bash
# Tela ponta a ponta pela rede de verdade: Ana liga para Bruno e transmite um padrão
# de teste 1080p; Bruno atende, assiste e conta os quadros decodificados.
# Uso: bash scripts/screen-e2e.sh [segundos]
set -euo pipefail
D=${D:-${TMPDIR:-/tmp}/carillon-screen-e2e}
BOT=${BOT:-target/debug/examples/bot}
SECS=${1:-15}
export CARILLON_NO_RELAY=${CARILLON_NO_RELAY:-1}
rm -rf "$D"; mkdir -p "$D"
CARILLON_DATA_DIR=$D/b CARILLON_DOWNLOADS=$D/b-dl BOT_SILENT=1 BOT_ANSWER=1 BOT_WATCH=1 BOT_VOICE_MUTED=1 \
  "$BOT" Bruno >"$D/b.code" 2>"$D/b.log" &
B=$!
for _ in $(seq 50); do [ -s "$D/b.code" ] && break; sleep 0.2; done
CARILLON_DATA_DIR=$D/a CARILLON_DOWNLOADS=$D/a-dl BOT_SILENT=1 BOT_ADD="$(cat "$D/b.code")" BOT_CALL=1 BOT_SCREEN=${SCREEN:-1} BOT_VOICE_MUTED=1 \
  "$BOT" Ana >"$D/a.code" 2>"$D/a.log" &
A=$!
sleep "$SECS"
kill "$A" "$B" 2>/dev/null || true
grep -hE "ligando|atendendo|ao vivo|assistindo|panic" "$D"/*.log || true
grep -h "^tela:" "$D/b.log" | tail -4
last=$(grep -h "^tela:" "$D/b.log" | tail -1 | awk '{print $2}')
echo "Bruno decodificou ${last:-0} quadros"
# tela parada: basta chegar imagem (1 quadro-chave); animada: ~20 fps
if [ "${SCREEN:-1}" = static ]; then [ "${last:-0}" -ge 1 ]; else [ "${last:-0}" -ge $(( (SECS - 8) * 20 )) ]; fi
