#!/usr/bin/env bash
# Depois do seed-demo: Sininho fala e Marina entra muda no canal de voz da Taverna.
# Uso: bash scripts/voice-demo.sh <demo-dir>
set -euo pipefail
D=${1:?dir}
A=${ASSETS:-$HOME/.hermes/cache/scratch/c}
BOT=${BOT:-target/debug/examples/bot}
export CARILLON_NO_RELAY=${CARILLON_NO_RELAY:-1}
kill $(cat "$D/pids") 2>/dev/null || true
sleep 1
env CARILLON_DATA_DIR="$D/sininho" CARILLON_DOWNLOADS="$D/sininho-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_AVATAR="$A/sininho.png" \
  "$BOT" Sininho >/dev/null 2>"$D/sininho-voz.log" &
S=$!
env CARILLON_DATA_DIR="$D/marina" CARILLON_DOWNLOADS="$D/marina-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_VOICE_MUTED=1 BOT_AVATAR="$A/marina.png" \
  "$BOT" Marina >/dev/null 2>"$D/marina-voz.log" &
M=$!
echo "$S $M" > "$D/pids"
echo "bots de voz: sininho=$S marina=$M"
