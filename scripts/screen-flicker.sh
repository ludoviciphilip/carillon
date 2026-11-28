#!/usr/bin/env bash
# Mede se a tela assistida pisca: Sininho transmite o padrão de teste (que se mexe o
# tempo todo), o app do Luis assiste, e tiramos N capturas da janela (grim) contando
# quantas mostram o palco vazio (preto).
# Uso: bash scripts/screen-flicker.sh <demo-dir> [binário do app] [capturas]
set -uo pipefail
D=${1:?dir}
BIN=${2:-target/debug/carillon}
N=${3:-40}
A=${ASSETS:-$HOME/.hermes/cache/scratch/c}
BOT=${BOT:-target/release/examples/bot}
export WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-wayland-1} DISPLAY=${DISPLAY:-:0}
export CARILLON_NO_RELAY=1 CARILLON_VOICE_INPUT=silence CARILLON_VOICE_OUTPUT=null
OUT=$(mktemp -d)
CARILLON_DATA_DIR="$D/sininho" CARILLON_DOWNLOADS="$D/sininho-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_SCREEN=1 BOT_VOICE_MUTED=1 \
  BOT_AVATAR="$A/sininho.png" timeout 60 "$BOT" Sininho >/dev/null 2>"$OUT/bot.log" &
sleep 2
CARILLON_DATA_DIR="$D/luis" CARILLON_DOWNLOADS="$D/luis-dl" CARILLON_START_VIEW=screen-watch timeout 45 "$BIN" >/dev/null 2>&1 &
APP=$!
sleep 14
read -r x y w h < <(hyprctl clients -j | /usr/bin/python3 -c "
import json,sys
cs=[c for c in json.load(sys.stdin) if c['class']=='carillon' and c['pid']>=$APP]
c=min(cs,key=lambda c:c['pid'])
print(c['at'][0],c['at'][1],c['size'][0],c['size'][1])")
# palco: área à direita da barra lateral, abaixo do cabeçalho
sx=$((x + 420)); sy=$((y + 120)); sw=$((w - 460)); sh=$((h - 160))
for i in $(seq -w 1 "$N"); do grim -g "$sx,$sy ${sw}x$sh" "$OUT/s$i.png"; sleep 0.05; done
kill "$APP" 2>/dev/null
/usr/bin/python3 - "$OUT" <<'EOF'
import sys, glob
from PIL import Image
files = sorted(glob.glob(sys.argv[1] + "/s*.png"))
dark = 0
for f in files:
    im = Image.open(f).convert("L").resize((64, 36))
    m = sum(im.tobytes()) / (64 * 36)
    dark += m < 12
print(f"{dark}/{len(files)} capturas com o palco vazio (preto)")
EOF
