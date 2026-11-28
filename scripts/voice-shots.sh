#!/usr/bin/env bash
# Capturas da voz (depois do seed-demo): canal de voz, chamada feita, chamada chegando.
# Uso: bash scripts/voice-shots.sh <demo-dir>
set -uo pipefail
D=${1:?dir}
A=${ASSETS:-$HOME/.hermes/cache/scratch/c}
BOT=${BOT:-target/debug/examples/bot}
export CARILLON_NO_RELAY=1 CARILLON_VOICE_INPUT=tone CARILLON_VOICE_OUTPUT=null
sin() { CARILLON_DATA_DIR=$D/sininho CARILLON_DOWNLOADS=$D/s-dl BOT_SILENT=1 BOT_AVATAR=$A/sininho.png "$@" \
  timeout 45 "$BOT" Sininho >/dev/null 2>>"$D/s-voz.log" & }

bash scripts/voice-demo.sh "$D" >/dev/null
DELAY=12 bash scripts/shots.sh "$D" voice
kill $(cat "$D/pids") 2>/dev/null; sleep 1

sin env BOT_ANSWER=1
sleep 1
DELAY=12 bash scripts/shots.sh "$D" call
pkill -f "examples/bot Sininho"; sleep 1

sin env BOT_CALL=1
DELAY=9 bash scripts/shots.sh "$D" ringing
pkill -f "examples/bot Sininho"
grep -hE "ligando|atendendo|sala" "$D/s-voz.log"
