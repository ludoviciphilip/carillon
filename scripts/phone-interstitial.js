// Abre a página do celular num Chrome SEM ignorar o certificado: passa pelo aviso
// como um usuário (digita "thisisunsafe" = Avançado → Continuar) e liga mic/câmera.
// uso: node phone-interstitial.js <porta-cdp> <url>
const [port, url] = process.argv.slice(2);
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
(async () => {
  const tab = (await (await fetch(`http://127.0.0.1:${port}/json`)).json()).find((t) => t.type === 'page');
  const ws = new WebSocket(tab.webSocketDebuggerUrl);
  let id = 0;
  const pend = {};
  const logs = [];
  ws.onmessage = (m) => {
    const d = JSON.parse(m.data);
    if (d.id && pend[d.id]) { pend[d.id](d); delete pend[d.id]; }
    if (d.method === 'Runtime.consoleAPICalled') logs.push('console: ' + d.params.args.map((a) => a.value ?? a.description).join(' '));
    if (d.method === 'Runtime.exceptionThrown') logs.push('exceção: ' + (d.params.exceptionDetails.exception?.description || d.params.exceptionDetails.text));
    if (d.method === 'Log.entryAdded') logs.push('log: ' + d.params.entry.text);
  };
  await new Promise((r) => (ws.onopen = r));
  const call = (method, params = {}) => new Promise((r) => { const i = ++id; pend[i] = r; ws.send(JSON.stringify({ id: i, method, params })); });
  const ev = async (e) => (await call('Runtime.evaluate', { expression: e, awaitPromise: true, userGesture: true, returnByValue: true })).result?.result?.value;
  await call('Runtime.enable');
  await call('Log.enable');
  await call('Page.navigate', { url });
  await sleep(2000);
  console.log('título:', await ev('document.title'));
  for (const ch of 'thisisunsafe') {
    await call('Input.dispatchKeyEvent', { type: 'keyDown', key: ch, text: ch });
    await call('Input.dispatchKeyEvent', { type: 'keyUp', key: ch });
  }
  await sleep(3500);
  console.log('título depois:', await ev('document.title'), '|', await ev("document.getElementById('st') && document.getElementById('st').textContent"));
  await call('Runtime.enable');
  await ev(`document.getElementById('mic').click()`);
  await sleep(1500);
  await ev(`document.getElementById('spk').click()`);
  await sleep(1000);
  await ev(`document.getElementById('cam').click()`);
  await sleep(3000);
  console.log('estado:', await ev('JSON.stringify({...window.__stats, ctx: typeof ctx !== "undefined" && ctx ? ctx.state : null, mic: document.getElementById("mic-s").textContent, spk: document.getElementById("spk-s").textContent, cam: document.getElementById("cam-s").textContent})'));
  console.log(logs.join('\n'));
  process.exit(0);
})();
