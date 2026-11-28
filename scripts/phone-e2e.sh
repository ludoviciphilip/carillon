#!/usr/bin/env bash
# Celular "de verdade" (Chrome sem tela, câmera e microfone falsos do próprio Chrome)
# contra o servidor real: abre a página do QR, liga microfone, alto-falante e câmera.
# Uso: bash scripts/phone-e2e.sh
set -uo pipefail
T=${TMPDIR:-/tmp}
# SERVE="wine target/x86_64-pc-windows-msvc/release/examples/serve.exe" testa o servidor do Windows
if [ -z "${SERVE:-}" ]; then cargo build -q -p carillon-phone --example serve || exit 1; SERVE=target/debug/examples/serve; fi
$SERVE 25 > "$T/phone-serve.log" 2>&1 &
SRV=$!
for i in $(seq 1 30); do grep -q '^LOCAL' "$T/phone-serve.log" && break; sleep 0.3; done
URL=$(grep '^LOCAL' "$T/phone-serve.log" | cut -d' ' -f2)
# MODO=script testa o caminho sem AudioWorklet
[ -n "${MODO:-}${SR:-}" ] && URL=$(echo "$URL" | sed "s|/#|/?modo=${MODO:-}\&sr=${SR:-}#|")
rm -rf "$T/phone-chrome"
google-chrome-stable --headless=new --remote-debugging-port=9444 --user-data-dir="$T/phone-chrome" \
  --use-fake-ui-for-media-stream --use-fake-device-for-media-stream --ignore-certificate-errors \
--no-first-run about:blank >/dev/null 2>&1 &
CH=$!
sleep 2
node - "$URL" <<'EOF'
const url = process.argv[2];
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
(async () => {
  const tabs = await (await fetch('http://127.0.0.1:9444/json')).json();
  const tab = tabs.find((t) => t.type === 'page');
  const ws = new WebSocket(tab.webSocketDebuggerUrl);
  let id = 0; const pend = {};
  ws.onmessage = (m) => { const d = JSON.parse(m.data); if (d.id && pend[d.id]) { pend[d.id](d); delete pend[d.id]; } };
  await new Promise((r) => (ws.onopen = r));
  const call = (method, params = {}) => new Promise((r) => { const i = ++id; pend[i] = r; ws.send(JSON.stringify({ id: i, method, params })); });
  const ev = async (expr) => (await call('Runtime.evaluate', { expression: expr, awaitPromise: true, userGesture: true, returnByValue: true })).result?.result?.value;
  await call('Page.navigate', { url });
  await sleep(2500);
  console.log('status da página:', await ev("document.getElementById('st').textContent"));
  // botões como um toque (gesto do usuário)
  for (const b of ['mic', 'spk', 'cam']) { await ev(`document.getElementById('${b}').click()`); await sleep(800); }
  for (let i = 0; i < 6; i++) {
    await sleep(2000);
    console.log('página:', JSON.stringify(await ev('JSON.stringify({...window.__stats, modo: audioMode, mic: document.getElementById("mic-s").textContent, spk: document.getElementById("spk-s").textContent, cam: document.getElementById("cam-s").textContent, sr: ctx && ctx.sampleRate})')));
  }
  ws.close();
  process.exit(0);
})().catch((e) => { console.error(e); process.exit(1); });
EOF
kill $CH 2>/dev/null
sleep 1; pkill -P $CH 2>/dev/null
wait $SRV
echo "--- servidor"; grep -E "s celular" "$T/phone-serve.log" | tail -6
