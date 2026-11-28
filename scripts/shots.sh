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
  data="$D/luis"
  if [ "$v" = onboarding ]; then data="$D/novo"; rm -rf "$data"; fi
  CARILLON_NO_RELAY=1 CARILLON_DATA_DIR="$data" CARILLON_DOWNLOADS="$D/luis-dl" \
  CARILLON_START_VIEW="$v" CARILLON_SCREENSHOT="$D/shot-$v.png" CARILLON_SCREENSHOT_DELAY=${DELAY:-6} \
  CARILLON_EXIT_AFTER_SHOT=1 timeout 60 "$BIN" >/dev/null 2>&1 || echo "falhou: $v"
  echo "$D/shot-$v.png"
done
