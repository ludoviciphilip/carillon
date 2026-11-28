#!/usr/bin/env bash
# O fluxo completo com a GUI: eu (GUI) na sala da guilda usando o celular como
# microfone e alto-falante; um Chrome sem tela faz o papel do celular; a Sininho fala
# (o "alto-falante" do celular tem que tocar) e a Marina grava (tem que ouvir o
# microfone do celular). Uso: bash scripts/phone-gui-e2e.sh <demo-dir>
set -uo pipefail
D=${1:?dir}
T=${TMPDIR:-/tmp}
BOT=${BOT:-target/debug/examples/bot}
G="$T/phgui"
export CARILLON_NO_RELAY=1 WAYLAND_DISPLAY=${WAYLAND_DISPLAY:-wayland-1} DISPLAY=${DISPLAY:-:0}
kill $(cat "$D/pids" 2>/dev/null) 2>/dev/null; sleep 1
rm -rf "$G" "$T/marina-phone.f32"; cp -r "$D/luis" "$G"
# começa com os dispositivos "normais" (o sink mudo de teste) e troca para o celular aos 14 s
sqlite3 "$G/carillon.db" "INSERT OR REPLACE INTO kv VALUES ('flag.phone.enabled', x'01'), ('flag.voice.noise', x'00'),
  ('set.voice.in', CAST('${MIC0:-Monitor of CarillonTeste}' AS BLOB)), ('set.voice.out', CAST('${OUT0:-CarillonTeste}' AS BLOB));"
env CARILLON_DATA_DIR="$D/sininho" CARILLON_DOWNLOADS="$D/sininho-dl" BOT_SILENT=1 BOT_VOICE=1 ${SININHO_MUDA:+BOT_VOICE_MUTED=1} "$BOT" Sininho >/dev/null 2>"$T/sininho-ph.log" &
S=$!
env CARILLON_DATA_DIR="$D/marina" CARILLON_DOWNLOADS="$D/marina-dl" BOT_SILENT=1 BOT_VOICE=1 BOT_VOICE_MUTED=1 BOT_RECORD="$T/marina-phone.f32" \
  CARILLON_VOICE_OUTPUT=null "$BOT" Marina >/dev/null 2>"$T/marina-ph.log" &
M=$!
echo "$S $M" > "$D/pids"
CARILLON_DATA_DIR="$G" CARILLON_DOWNLOADS="$D/luis-dl" CARILLON_START_VIEW=voice CARILLON_TEST_SWITCH_PHONE=14 RUST_LOG=carillon=info,carillon_phone=info,carillon_voice=debug \
  timeout 60 target/debug/carillon >"$T/luis-ph.log" 2>&1 &
GUI=$!
for i in $(seq 1 40); do [ -f "$G/celular/celular.json" ] && break; sleep 0.5; done
sleep 1
PORT=$(/usr/bin/python3 -c "import json;print(json.load(open('$G/celular/celular.json'))['port'])")
TOK=$(/usr/bin/python3 -c "import json;print(json.load(open('$G/celular/celular.json'))['token'])")
URL="https://127.0.0.1:$PORT/#$TOK"
rm -rf "$T/phone-chrome"
google-chrome-stable --headless=new --remote-debugging-port=9444 --user-data-dir="$T/phone-chrome" \
  --use-fake-ui-for-media-stream --use-fake-device-for-media-stream --ignore-certificate-errors --no-first-run about:blank >/dev/null 2>&1 &
CH=$!
sleep 2
node - "$URL" <<'EOF'
const url = process.argv[2];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
(async () => {
  const tab = (await (await fetch('http://127.0.0.1:9444/json')).json()).find((t) => t.type === 'page');
  const ws = new WebSocket(tab.webSocketDebuggerUrl); let id = 0; const pend = {};
  ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && pend[d.id]) { pend[d.id](d); delete pend[d.id]; } };
  await new Promise((r) => (ws.onopen = r));
  const call = (method, params = {}) => new Promise((r) => { const i = ++id; pend[i] = r; ws.send(JSON.stringify({ id: i, method, params })); });
  const ev = async (e) => (await call('Runtime.evaluate', { expression: e, awaitPromise: true, userGesture: true, returnByValue: true })).result?.result?.value;
  await call('Page.navigate', { url }); await sleep(2500);
  for (const b of ['mic', 'spk']) { await ev(`document.getElementById('${b}').click()`); await sleep(800); }
  for (let i = 0; i < 10; i++) { await sleep(2500); console.log('página:', await ev('JSON.stringify({...window.__stats, t: Math.round(performance.now()/1000), mic: document.getElementById("mic-s").textContent, spk: document.getElementById("spk-s").textContent})')); }
  process.exit(0);
})();
EOF
# encerra tudo junto: a gravação da Marina (últimos 30 s) fica alinhada com a página
sleep 1.2; kill $S $M 2>/dev/null; kill $CH 2>/dev/null; kill $GUI 2>/dev/null; sleep 1
echo "--- GUI"; grep -hE "celular|voz|microfone|dispositivo|virtual" "$T/luis-ph.log" | sed 's/^.*Z //' | tail -8
/usr/bin/python3 - "$T/marina-phone.f32" <<'EOF'
import sys, struct, math
b = open(sys.argv[1], 'rb').read() if __import__('os').path.exists(sys.argv[1]) else b''
x = struct.unpack('<%df' % (len(b) // 4), b)
loud = sum(1 for v in x if abs(v) > 0.02)
rms = math.sqrt(sum(v * v for v in x) / max(1, len(x)))
print(f'Marina gravou {len(x)/48000:.1f} s, rms {rms:.4f}, {loud} amostras audíveis')
for i in range(0, len(x) - 48000 * 2, 48000 * 2):
    seg = x[i:i + 96000]
    print(f'  {i // 48000:2d}-{i // 48000 + 2:2d} s: rms {math.sqrt(sum(v * v for v in seg) / len(seg)):.4f}')
EOF
