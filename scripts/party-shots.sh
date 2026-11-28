#!/usr/bin/env bash
# Capturas do "assistir junto" (depois do seed-demo): a Sininho coloca um vídeo do
# YouTube na sala da guilda; eu entro e assisto. Precisa de internet (YouTube).
# Uso: bash scripts/party-shots.sh <demo-dir>
set -uo pipefail
D=${1:?dir}
A=${ASSETS:-$HOME/.hermes/cache/scratch/c}
BOT=${BOT:-target/debug/examples/bot}
export CARILLON_NO_RELAY=1 CARILLON_VOICE_INPUT=silence CARILLON_VOICE_OUTPUT=null
kill $(cat "$D/pids" 2>/dev/null) 2>/dev/null; sleep 1
env CARILLON_DATA_DIR="$D/sininho" CARILLON_DOWNLOADS="$D/sininho-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_AVATAR="$A/sininho.png" \
  BOT_PARTY=${VIDEO:-dQw4w9WgXcQ} BOT_PARTY_TITLE="${TITLE:-Rick Astley - Never Gonna Give You Up (Official Video) (4K Remaster)}" \
  "$BOT" Sininho >/dev/null 2>"$D/sininho-party.log" &
S=$!
env CARILLON_DATA_DIR="$D/marina" CARILLON_DOWNLOADS="$D/marina-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_VOICE_MUTED=1 BOT_AVATAR="$A/marina.png" \
  "$BOT" Marina >/dev/null 2>"$D/marina-party.log" &
M=$!
echo "$S $M" > "$D/pids"
sleep 2
DELAY=${DELAY:-16} bash scripts/shots.sh "$D" party party-pick
grep -h "assistir junto" "$D/sininho-party.log" | tail -2
