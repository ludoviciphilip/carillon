#!/usr/bin/env bash
# Monta um cenário de teste: amigos-robô + dados do "Luis" para abrir na GUI.
# Uso: bash scripts/seed-demo.sh <dir>   (depois: CARILLON_DATA_DIR=<dir>/luis carillon)
# Também funda a guilda "Taverna do Sino" (Luis dono; Sininho, Cabral e Marina membros).
set -euo pipefail
D=${1:?dir}
A=${ASSETS:-$HOME/.hermes/cache/scratch/c}
BOT=${BOT:-target/debug/examples/bot}
export CARILLON_NO_RELAY=${CARILLON_NO_RELAY:-1}
rm -rf "$D"; mkdir -p "$D"
pids=()

bot() { # dir nick log [env...]
  local dir=$1 nick=$2 log=$3; shift 3
  env CARILLON_DATA_DIR="$D/$dir" CARILLON_DOWNLOADS="$D/$dir-dl" "$@" "$BOT" "$nick" >"$D/$dir.code" 2>"$D/$log" &
  pids+=($!)
  for _ in $(seq 50); do [ -s "$D/$dir.code" ] && break; sleep 0.2; done
}

bot sininho "Sininho" sininho.log BOT_AVATAR="$A/sininho.png" BOT_IMAGE="$A/por-do-sol.jpg"
SIN_PID=${pids[-1]}
bot luis "Luis" luis.log BOT_SILENT=1 BOT_AVATAR="$A/luis.png" BOT_ADD="$(cat "$D/sininho.code")" \
  BOT_SAY="Boa noite, Sininho!|Testando o Carillon aqui 😄|Tá chegando rápido?" \
  BOT_GUILD_CREATE="Taverna do Sino" BOT_INVITE_OUT="$D/guild.code" BOT_GUILD_MOD="Cabral" \
  BOT_GUILD_SAY="Bem-vindos à Taverna do Sino! 🍺|Aqui ninguém é dono do servidor, porque não tem servidor 😄"
LUIS_PID=${pids[-1]}
for _ in $(seq 50); do [ -s "$D/guild.code" ] && break; sleep 0.2; done
GUILD=$(cat "$D/guild.code")
sleep 6
# Sininho entra na guilda pelo convite (reinicia com a mesma conta)
kill "$SIN_PID"; sleep 1
bot sininho "Sininho" sininho.log BOT_AVATAR="$A/sininho.png" BOT_IMAGE="$A/por-do-sol.jpg" \
  BOT_GUILD_JOIN="$GUILD" BOT_GUILD_SAY="Oi pessoal! Cheguei tocando o sino 🔔"
SIN_PID=${pids[-1]}
sleep 10
bot cabral "Cabral" cabral.log BOT_SILENT=1 BOT_AVATAR="$A/cabral.png" BOT_ADD="$(cat "$D/luis.code")" \
  BOT_GUILD_JOIN="$GUILD" BOT_GUILD_SAY="Salve, galera!|@luis bora jogar hoje à noite?"
CAB_PID=${pids[-1]}
sleep 14
bot marina "Marina" marina.log BOT_SILENT=1 BOT_AVATAR="$A/marina.png" BOT_ADD="$(cat "$D/luis.code")" \
  BOT_GUILD_JOIN="$GUILD" BOT_GUILD_SAY="cheguei 👋"
MAR_PID=${pids[-1]}
sleep 14
kill "$CAB_PID" "$LUIS_PID"
sleep 1
echo "bots: sininho=$SIN_PID marina=$MAR_PID"
echo "$SIN_PID $MAR_PID" > "$D/pids"
