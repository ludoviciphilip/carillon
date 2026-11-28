// Processadores de áudio da página do celular (rodam na thread de áudio do navegador).

// Microfone → blocos de 20 ms a 48 kHz (reamostra se o navegador não usar 48 kHz).
class Cap extends AudioWorkletProcessor {
  constructor() {
    super();
    this.ratio = sampleRate / 48000;
    this.pos = 0;
    this.buf = new Float32Array(960);
    this.n = 0;
    this.prev = 0;
  }
  process(inputs) {
    const ch = inputs[0] && inputs[0][0];
    if (!ch) return true;
    // reamostragem linear simples para 48 kHz
    for (let i = 0; i < ch.length; i++) {
      const s = ch[i];
      while (this.pos <= 1) {
        this.buf[this.n++] = this.prev + (s - this.prev) * this.pos;
        if (this.n === 960) {
          this.port.postMessage(this.buf.slice(0));
          this.n = 0;
        }
        this.pos += this.ratio;
      }
      this.pos -= 1;
      this.prev = s;
    }
    return true;
  }
}

// Alto-falante: fila com folga de ~100 ms; corta atraso se acumular.
class Play extends AudioWorkletProcessor {
  constructor() {
    super();
    this.q = [];
    this.off = 0;
    this.len = 0;
    this.started = false;
    this.ratio = 48000 / sampleRate;
    this.pos = 0;
    this.port.onmessage = (e) => {
      if (e.data === 'flush') { this.q = []; this.len = 0; this.off = 0; this.started = false; return; }
      this.q.push(e.data);
      this.len += e.data.length;
      // mais de 300 ms na fila: joga fora o mais velho
      while (this.len > 14400 && this.q.length > 1) {
        const d = this.q.shift();
        this.len -= d.length - this.off;
        this.off = 0;
      }
    };
  }
  next() {
    while (this.q.length && this.off >= this.q[0].length) { this.q.shift(); this.off = 0; }
    if (!this.q.length) return 0;
    this.len--;
    return this.q[0][this.off++];
  }
  process(_inputs, outputs) {
    const out = outputs[0];
    const l = out[0];
    if (!this.started && this.len >= 4800) this.started = true;
    if (this.started && this.len <= 0) this.started = false;
    for (let i = 0; i < l.length; i++) {
      let v = 0;
      if (this.started) {
        // 48 kHz → taxa do navegador (vizinho mais próximo basta para voz)
        this.pos += this.ratio;
        while (this.pos >= 1) { this.cur = this.next(); this.pos -= 1; }
        v = this.cur || 0;
      }
      for (let c = 0; c < out.length; c++) out[c][i] = v;
    }
    return true;
  }
}

registerProcessor('carillon-cap', Cap);
registerProcessor('carillon-play', Play);
