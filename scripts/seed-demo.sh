#!/usr/bin/env bash
# Monta um cenário de teste: amigos-robô + dados do "Luis" para abrir na GUI.
# Uso: bash scripts/seed-demo.sh <dir>   (depois: CARILLON_DATA_DIR=<dir>/luis carillon)
set -euo pipefail
D=${1:?dir}
A=${ASSETS:-$HOME/.hermes/cache/scratch/c}
BOT=${BOT:-target/debug/examples/bot}
export CARILLON_NO_RELAY=${CARILLON_NO_RELAY:-1}
rm -rf "$D"; mkdir -p "$D"
pids=()
cleanup() { for p in "${pids[@]}"; do kill "$p" 2>/dev/null || true; done; }

bot() { # dir nick log [env...]
  local dir=$1 nick=$2 log=$3; shift 3
  env CARILLON_DATA_DIR="$D/$dir" CARILLON_DOWNLOADS="$D/$dir-dl" "$@" "$BOT" "$nick" >"$D/$dir.code" 2>"$D/$log" &
  pids+=($!)
  for _ in $(seq 50); do [ -s "$D/$dir.code" ] && break; sleep 0.2; done
}

bot sininho "Sininho" sininho.log BOT_AVATAR="$A/sininho.png" BOT_IMAGE="$A/por-do-sol.jpg"
SIN_PID=${pids[-1]}
bot luis "Luis" luis.log BOT_SILENT=1 BOT_AVATAR="$A/luis.png" BOT_ADD="$(cat "$D/sininho.code")" \
  BOT_SAY="Boa noite, Sininho!|Testando o Carillon aqui 😄|Tá chegando rápido?"
LUIS_PID=${pids[-1]}
sleep 3
bot cabral "Cabral" cabral.log BOT_SILENT=1 BOT_AVATAR="$A/cabral.png" BOT_ADD="$(cat "$D/luis.code")"
CAB_PID=${pids[-1]}
sleep 24
kill "$CAB_PID" "$LUIS_PID"
sleep 1
bot marina "Marina" marina.log BOT_SILENT=1 BOT_AVATAR="$A/marina.png" BOT_ADD="$(cat "$D/luis.code")"
echo "bots: sininho=$SIN_PID marina=${pids[-1]}"
echo "${pids[@]}" > "$D/pids"
