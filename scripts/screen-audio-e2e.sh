#!/usr/bin/env bash
# Som da tela de ponta a ponta: eu (GUI) compartilho a tela com som; outro programa
# toca 660 Hz; a Marina (robô) assiste e grava o que ouve. O tom deve chegar nela.
# Uso: bash scripts/screen-audio-e2e.sh <demo-dir> <sink-do-pipewire>
set -uo pipefail
D=${1:?dir}; SINK=${2:?sink}
T=${TMPDIR:-/tmp}
export CARILLON_NO_RELAY=1 WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-wayland-1} DISPLAY=${DISPLAY:-:0}
rm -f "$T/marina-rec.f32"
/usr/bin/python3 - "$T/tom660.wav" <<'EOF'
import struct, math, sys
r = 48000; n = r * 12
d = b''.join(struct.pack('<h', int(8000 * math.sin(2 * math.pi * 660 * i / r))) for i in range(n))
open(sys.argv[1], 'wb').write(b'RIFF' + struct.pack('<I', 36 + len(d)) + b'WAVEfmt ' + struct.pack('<IHHIIHH', 16, 1, 1, r, r * 2, 2, 16) + b'data' + struct.pack('<I', len(d)) + d)
EOF
env CARILLON_DATA_DIR="$D/marina" CARILLON_DOWNLOADS="$D/marina-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_VOICE_MUTED=1 BOT_WATCH=1 BOT_RECORD="$T/marina-rec.f32" \
  target/debug/examples/bot Marina >/dev/null 2>"$T/marina-som.log" &
M=$!
(for i in 1 2 3; do pw-play --target "$SINK" "$T/tom660.wav"; done) &
P=$!
CARILLON_DATA_DIR="$D/luis" CARILLON_DOWNLOADS="$D/luis-dl" CARILLON_VOICE_INPUT=silence CARILLON_VOICE_OUTPUT=null \
  CARILLON_SCREEN_SOURCE=test CARILLON_START_VIEW=screen-share CARILLON_SHARE_AUDIO=1 RUST_LOG=carillon=info,carillon_screen=info \
  timeout 30 target/debug/carillon >"$T/luis-som.log" 2>&1
kill $M $P 2>/dev/null; pkill -x pw-play; sleep 1
grep -hE "som da tela|sem som|assistindo" "$T/luis-som.log" "$T/marina-som.log" | head
/usr/bin/python3 - "$T/marina-rec.f32" <<'EOF'
import sys, numpy as np
x = np.fromfile(sys.argv[1], dtype='<f4'); print('gravado: %.1f s' % (len(x) / 48000))
hits = 0
for i in range(0, len(x) - 48000, 48000):
    seg = x[i:i + 48000]; f = np.abs(np.fft.rfft(seg)); fr = np.fft.rfftfreq(48000, 1 / 48000)
    pk = fr[np.argmax(f[20:]) + 20]; rms = np.sqrt((seg ** 2).mean())
    hits += abs(pk - 660) < 3 and rms > 0.01
    print(f'{i // 48000:2d}s rms={rms:.4f} pico={pk:.0f} Hz')
print('SEGUNDOS COM O TOM:', hits)
EOF
