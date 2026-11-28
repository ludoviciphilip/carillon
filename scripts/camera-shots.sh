#!/usr/bin/env bash
# Capturas da câmera (depois do seed-demo): sala de voz da guilda com a Sininho
# (câmera de teste + tela) e a Marina (só avatar), e eu com a câmera ligada.
# Uso: bash scripts/camera-shots.sh <demo-dir>
set -uo pipefail
D=${1:?dir}
A=${ASSETS:-$HOME/.hermes/cache/scratch/c}
BOT=${BOT:-target/debug/examples/bot}
export CARILLON_NO_RELAY=1 CARILLON_VOICE_INPUT=silence CARILLON_VOICE_OUTPUT=null CARILLON_SCREEN_SOURCE=test CARILLON_CAMERA_SOURCE=test
kill $(cat "$D/pids" 2>/dev/null) 2>/dev/null; sleep 1
env CARILLON_DATA_DIR="$D/sininho" CARILLON_DOWNLOADS="$D/sininho-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_CAMERA=1 BOT_SCREEN=1 BOT_AVATAR="$A/sininho.png" \
  "$BOT" Sininho >/dev/null 2>"$D/sininho-cam.log" &
S=$!
env CARILLON_DATA_DIR="$D/marina" CARILLON_DOWNLOADS="$D/marina-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_VOICE_MUTED=1 BOT_AVATAR="$A/marina.png" \
  "$BOT" Marina >/dev/null 2>"$D/marina-cam.log" &
M=$!
echo "$S $M" > "$D/pids"
sleep 2
DELAY=${DELAY:-14} bash scripts/shots.sh "$D" camera camera-room
grep -hE "câmera|ao vivo" "$D/sininho-cam.log" | tail -3
