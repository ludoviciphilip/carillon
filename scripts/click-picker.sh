#!/usr/bin/env bash
# Clica no hyprland-share-picker N vezes (primeiro monitor → Share), relativo à janela.
export YDOTOOL_SOCKET=/run/user/1000/.ydotool_socket WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-wayland-1}
N=${1:-1}
for r in $(seq 1 "$N"); do
  pos=""
  for i in $(seq 1 40); do
    pos=$(hyprctl clients -j | /usr/bin/python3 -c "import json,sys;[print(c['at'][0],c['at'][1]) for c in json.load(sys.stdin) if c['class']=='hyprland-share-picker']" | head -1)
    [ -n "$pos" ] && break; sleep 0.5
  done
  [ -z "$pos" ] && { echo "seletor $r: não apareceu"; continue; }
  sleep 1
  read X Y <<<"$pos"
  echo "seletor $r em $X,$Y"
  hyprctl dispatch "hl.dsp.cursor.move({ x = $((X+250)), y = $((Y+150)) })" >/dev/null; ydotool click 0xC0 >/dev/null; sleep 0.5
  hyprctl dispatch "hl.dsp.cursor.move({ x = $((X+1192)), y = $((Y+768)) })" >/dev/null; ydotool click 0xC0 >/dev/null
  for i in $(seq 1 20); do hyprctl clients -j | grep -q hyprland-share-picker || break; sleep 0.3; done
done
