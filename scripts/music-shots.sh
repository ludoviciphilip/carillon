#!/usr/bin/env bash
# Capturas do "ouvir junto" (depois do seed-demo): a Sininho põe uma música com fila na
# sala da guilda; eu ouço junto. Precisa de internet (YouTube Music).
# Uso: bash scripts/music-shots.sh <demo-dir> [visões...]   (padrão: music party-pick)
set -uo pipefail
D=${1:?dir}; shift
VIEWS=${*:-music party-pick}
A=${ASSETS:-$HOME/.hermes/cache/scratch/c}
BOT=${BOT:-target/debug/examples/bot}
export CARILLON_NO_RELAY=1 CARILLON_VOICE_INPUT=silence CARILLON_VOICE_OUTPUT=null
kill $(cat "$D/pids" 2>/dev/null) 2>/dev/null; sleep 1
env CARILLON_DATA_DIR="$D/sininho" CARILLON_DOWNLOADS="$D/sininho-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_AVATAR="$A/sininho.png" \
  BOT_PARTY=WuenyQ4NCQE BOT_PARTY_MUSIC=1 BOT_PARTY_TITLE="Garota de Ipanema" BOT_PARTY_ARTIST="Tom Jobim" BOT_PARTY_MS=243000 BOT_PARTY_POS=${POS:-41000} \
  BOT_PARTY_QUEUE="ryA6eHZNnXY|Take Five|The Dave Brubeck Quartet|325000;X-Xxqt6Xdio|Clair de Lune|Claude Debussy|312000" \
  "$BOT" Sininho >/dev/null 2>"$D/sininho-party.log" &
S=$!
env CARILLON_DATA_DIR="$D/marina" CARILLON_DOWNLOADS="$D/marina-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_VOICE_MUTED=1 BOT_AVATAR="$A/marina.png" \
  "$BOT" Marina >/dev/null 2>"$D/marina-party.log" &
M=$!
echo "$S $M" > "$D/pids"
sleep 2
DELAY=${DELAY:-16} bash scripts/shots.sh "$D" $VIEWS
grep -h "assistir junto" "$D/sininho-party.log" | tail -2
