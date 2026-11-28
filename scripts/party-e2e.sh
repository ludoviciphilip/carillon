#!/usr/bin/env bash
# Assistir junto de ponta a ponta: a Sininho (robô) coloca um vídeo, pausa em 40 s e
# retoma em 100 s; a minha GUI tem que acompanhar. Precisa de internet (YouTube).
# Uso: bash scripts/party-e2e.sh <demo-dir>
set -uo pipefail
D=${1:?dir}
T=${TMPDIR:-/tmp}
BOT=${BOT:-target/debug/examples/bot}
export CARILLON_NO_RELAY=1 CARILLON_VOICE_INPUT=silence CARILLON_VOICE_OUTPUT=null
export WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-wayland-1} DISPLAY=${DISPLAY:-:0}
kill $(cat "$D/pids" 2>/dev/null) 2>/dev/null; sleep 1
env CARILLON_DATA_DIR="$D/sininho" CARILLON_DOWNLOADS="$D/sininho-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_PARTY=dQw4w9WgXcQ BOT_PARTY_SCRIPT=1 \
  "$BOT" Sininho >/dev/null 2>"$T/sininho-party.log" &
S=$!
echo "$S" > "$D/pids"
CARILLON_DATA_DIR="$D/luis" CARILLON_DOWNLOADS="$D/luis-dl" CARILLON_START_VIEW=party RUST_LOG=carillon=info \
  timeout 40 target/debug/carillon >"$T/luis-party.log" 2>&1
kill $S 2>/dev/null
echo "--- robô"; grep -h "assistir junto" "$T/sininho-party.log"
echo "--- GUI"; grep -hE "assistir" "$T/luis-party.log" | sed 's/^.*INFO carillon::party_ui: //'
