#!/usr/bin/env bash
# Tira capturas da GUI (a própria app salva o PNG). Uso:
#   bash scripts/shots.sh <demo-dir> <view>...   (views: dm all pending add settings onboarding)
# Precisa de sessão gráfica (Wayland). No Hyprland do Luis, flutuar a janela num tamanho fixo:
#   hyprctl eval 'hl.window_rule({ match = { class = "^carillon$" }, float = true, size = "1180 760" })'
set -euo pipefail
D=${1:?dir}; shift
BIN=${BIN:-target/debug/carillon}
export WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-wayland-1} DISPLAY=${DISPLAY:-:0}
for v in "$@"; do
  data="$D/luis"; view="$v"
  case "$v" in
    onboarding|acct-*) data="$D/novo"; rm -rf "$data" ;;
    migr) data="$D/fase1"; rm -rf "$data"; mkdir -p "$data"
          # banco "da fase 1": já passou pela tela de boas-vindas, sem conta
          sqlite3 "$data/carillon.db" "CREATE TABLE kv (k TEXT PRIMARY KEY, v BLOB); INSERT INTO kv VALUES ('onboarded', x'01'), ('nick', CAST('Luis' AS BLOB));" ;;
  esac
  CARILLON_NO_RELAY=1 CARILLON_DATA_DIR="$data" CARILLON_DOWNLOADS="$D/luis-dl" \
  CARILLON_START_VIEW="$view" CARILLON_SCREENSHOT="$D/shot-$v.png" CARILLON_SCREENSHOT_DELAY=${DELAY:-6} \
  CARILLON_EXIT_AFTER_SHOT=1 timeout 60 "$BIN" >"$D/gui-$v.log" 2>&1 || echo "falhou: $v"
  echo "$D/shot-$v.png"
done
