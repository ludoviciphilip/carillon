#!/usr/bin/env bash
# Capturas da tela compartilhada (depois do seed-demo): escolher qualidade, assistir
# a Sininho (padrão de teste) e a prévia de quem transmite.
# Uso: bash scripts/screen-shots.sh <demo-dir>
set -uo pipefail
D=${1:?dir}
A=${ASSETS:-$HOME/.hermes/cache/scratch/c}
BOT=${BOT:-target/debug/examples/bot}
export CARILLON_NO_RELAY=1 CARILLON_VOICE_INPUT=silence CARILLON_VOICE_OUTPUT=null CARILLON_SCREEN_SOURCE=test
kill $(cat "$D/pids" 2>/dev/null) 2>/dev/null; sleep 1
env CARILLON_DATA_DIR="$D/sininho" CARILLON_DOWNLOADS="$D/sininho-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_SCREEN=1 BOT_AVATAR="$A/sininho.png" \
  "$BOT" Sininho >/dev/null 2>"$D/sininho-tela.log" &
S=$!
env CARILLON_DATA_DIR="$D/marina" CARILLON_DOWNLOADS="$D/marina-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_VOICE_MUTED=1 BOT_WATCH=1 BOT_AVATAR="$A/marina.png" \
  "$BOT" Marina >/dev/null 2>"$D/marina-tela.log" &
M=$!
echo "$S $M" > "$D/pids"
sleep 2
DELAY=${DELAY:-14} bash scripts/shots.sh "$D" screen-watch screen-pick screen-share
grep -hE "ao vivo|assistindo|^tela:" "$D/sininho-tela.log" "$D/marina-tela.log" | tail -4
