#!/usr/bin/env bash
# Teste de voz ponta a ponta pela rede de verdade: Ana liga para Bruno (robôs),
# Bruno atende e grava o que ouviu. Uso: bash scripts/voice-e2e.sh [segundos]
set -euo pipefail
D=${D:-${TMPDIR:-/tmp}/carillon-voice-e2e}
BOT=${BOT:-target/debug/examples/bot}
SECS=${1:-14}
export CARILLON_NO_RELAY=${CARILLON_NO_RELAY:-1}
rm -rf "$D"; mkdir -p "$D"
CARILLON_DATA_DIR=$D/b CARILLON_DOWNLOADS=$D/b-dl BOT_SILENT=1 BOT_ANSWER=1 BOT_RECORD=$D/heard.raw BOT_VOICE_MUTED=1 \
  "$BOT" Bruno >"$D/b.code" 2>"$D/b.log" &
B=$!
for _ in $(seq 50); do [ -s "$D/b.code" ] && break; sleep 0.2; done
CARILLON_DATA_DIR=$D/a CARILLON_DOWNLOADS=$D/a-dl BOT_SILENT=1 BOT_ADD="$(cat "$D/b.code")" BOT_CALL=1 \
  "$BOT" Ana >"$D/a.code" 2>"$D/a.log" &
A=$!
sleep "$SECS"
kill "$A" "$B" 2>/dev/null || true
sleep 0.5
grep -ihE "ligando|atendendo|voz|panic" "$D"/*.log || true
python3 - "$D/heard.raw" <<'EOF'
import sys, struct, math
b = open(sys.argv[1], 'rb').read() if __import__('os').path.exists(sys.argv[1]) else b''
x = struct.unpack(f'<{len(b)//4}f', b)
print(f"Bruno ouviu {len(x)/48000:.1f} s")
w = [x[i:i+4800] for i in range(0, len(x) - 4799, 4800)][-40:]
rms = [math.sqrt(sum(s*s for s in c)/len(c)) for c in w]
print("rms a cada 100 ms:", " ".join(f"{r:.2f}" for r in rms))
voiced = sum(r > 0.03 for r in rms)
print(f"{voiced}/{len(rms)} trechos com voz")
sys.exit(0 if voiced >= len(rms) // 4 and rms else 1)
EOF
