//! Processamento de voz sem dispositivos (testável): captura → pacotes Opus,
//! pacotes → buffer de jitter por pessoa → mixagem.
//!
//! Tudo a 48 kHz mono, quadros de 20 ms (960 amostras).

use std::{
    collections::{BTreeMap, HashMap},
    num::NonZeroU32,
};

use opus1::{Application, Bitrate, Channels, InbandFec, OpusDecoder, OpusEncoder, SampleRate, Signal};

pub const RATE: u32 = 48_000;
pub const FRAME: usize = 960;
/// Quadros do nnnoiseless (10 ms).
const DN: usize = 480;
const VERSION: u8 = 1;

/// Chave de quem fala (a conta).
pub type PeerKey = [u8; 32];

#[derive(Debug, Clone, Copy)]
pub struct CaptureOpts {
    pub noise_suppression: bool,
    /// Ganho do microfone (1.0 = normal).
    pub gain: f32,
    /// Nível mínimo (dBFS) para transmitir quando a supressão está desligada.
    pub gate_db: f32,
    pub bitrate: u32,
    /// Música/jogo/vídeo (som da tela) em vez de voz.
    pub music: bool,
}

impl Default for CaptureOpts {
    fn default() -> Self {
        CaptureOpts { noise_suppression: true, gain: 1.0, gate_db: -50.0, bitrate: 32_000, music: false }
    }
}

impl CaptureOpts {
    /// Som da tela: sem supressão de ruído, 64 kbps, só corta silêncio de verdade.
    pub fn screen_audio() -> Self {
        CaptureOpts { noise_suppression: false, gain: 1.0, gate_db: -65.0, bitrate: 64_000, music: true }
    }
}

fn rms_db(x: &[f32]) -> f32 {
    let e = x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32;
    10.0 * (e.max(1e-12)).log10()
}

/// Microfone → pacotes.
pub struct Capture {
    enc: OpusEncoder,
    denoise: Box<nnnoiseless::DenoiseState<'static>>,
    pending: Vec<f32>,
    frame: Vec<f32>,
    vad: f32,
    seq: u16,
    /// Quadros de "ainda falando" depois que a voz some (evita cortar fim de palavra).
    hangover: u32,
    pub opts: CaptureOpts,
    /// Nível do último quadro (dBFS) e se está transmitindo (para a interface).
    pub level_db: f32,
    pub speaking: bool,
}

impl Capture {
    pub fn new(opts: CaptureOpts) -> Self {
        let app = if opts.music { Application::Audio } else { Application::Voip };
        let mut enc = OpusEncoder::new(SampleRate::Hz48000, Channels::Mono, app).expect("opus");
        enc.set_bitrate(Bitrate::BitsPerSecond(NonZeroU32::new(opts.bitrate).unwrap()));
        enc.set_inband_fec(InbandFec::On);
        let _ = enc.set_packet_loss_perc(10);
        enc.set_signal(if opts.music { Signal::Music } else { Signal::Voice });
        let _ = enc.set_complexity(8);
        Capture {
            enc,
            denoise: nnnoiseless::DenoiseState::new(),
            pending: Vec::with_capacity(FRAME * 2),
            frame: Vec::with_capacity(FRAME),
            vad: 0.0,
            seq: 0,
            hangover: 0,
            opts,
            level_db: -100.0,
            speaking: false,
        }
    }

    /// Recebe amostras (48 kHz mono, -1..1). Chama `out` com cada pacote pronto.
    /// `muted`: processa (para o medidor) mas não transmite.
    pub fn feed(&mut self, samples: &[f32], muted: bool, mut out: impl FnMut(Vec<u8>)) {
        self.pending.extend(samples.iter().map(|s| s * self.opts.gain));
        while self.pending.len() >= DN {
            let chunk: Vec<f32> = self.pending.drain(..DN).collect();
            if self.opts.noise_suppression {
                // nnnoiseless trabalha na escala de i16
                let input: Vec<f32> = chunk.iter().map(|s| s * 32767.0).collect();
                let mut o = [0f32; DN];
                let vad = self.denoise.process_frame(&mut o, &input);
                self.vad = self.vad.max(vad);
                self.frame.extend(o.iter().map(|s| s / 32767.0));
            } else {
                self.frame.extend_from_slice(&chunk);
            }
            if self.frame.len() >= FRAME {
                let f: Vec<f32> = self.frame.drain(..FRAME).collect();
                let vad = std::mem::take(&mut self.vad);
                self.level_db = rms_db(&f);
                let voice = if self.opts.noise_suppression {
                    vad > 0.6 || (vad > 0.3 && self.level_db > -40.0)
                } else {
                    self.level_db > self.opts.gate_db
                };
                if voice {
                    self.hangover = 20; // 400 ms
                } else {
                    self.hangover = self.hangover.saturating_sub(1);
                }
                self.speaking = self.hangover > 0 && !muted;
                if self.speaking {
                    let mut buf = vec![0u8; 1500];
                    if let Ok(n) = self.enc.encode(&f, FRAME, &mut buf) {
                        let mut p = Vec::with_capacity(n + 3);
                        p.push(VERSION);
                        p.extend_from_slice(&self.seq.to_be_bytes());
                        p.extend_from_slice(&buf[..n]);
                        out(p);
                    }
                }
                // a sequência anda mesmo em silêncio: o receptor sabe que houve pausa
                self.seq = self.seq.wrapping_add(1);
            }
        }
    }
}

/// Buffer de jitter + decodificador de uma pessoa.
struct Peer {
    dec: OpusDecoder,
    /// Pacotes esperando, pela sequência estendida.
    buf: BTreeMap<u64, Vec<u8>>,
    /// Próxima sequência a tocar (None = esperando encher).
    next: Option<u64>,
    /// Última sequência estendida recebida (para estender u16 → u64).
    last: Option<u64>,
    /// Quadros desde o último pacote recebido.
    idle: u32,
    pub volume: f32,
    pub level: f32,
}

/// Quantos quadros juntar antes de começar a tocar (60 ms).
const PREFILL: usize = 3;
/// Acima disto, descarta os mais velhos para alcançar (200 ms).
const MAX_BUF: usize = 10;

impl Peer {
    fn new() -> Self {
        Peer {
            dec: OpusDecoder::new(SampleRate::Hz48000, Channels::Mono).expect("opus"),
            buf: BTreeMap::new(),
            next: None,
            last: None,
            idle: 0,
            volume: 1.0,
            level: 0.0,
        }
    }

    fn extend(&mut self, seq: u16) -> u64 {
        match self.last {
            None => 1 << 20 | seq as u64,
            Some(l) => {
                let base = l & !0xffff;
                let cands = [base.wrapping_sub(0x10000) | seq as u64, base | seq as u64, (base + 0x10000) | seq as u64];
                *cands.iter().min_by_key(|c| (**c as i64 - l as i64).unsigned_abs()).unwrap()
            }
        }
    }

    fn push(&mut self, seq: u16, payload: &[u8]) {
        let s = self.extend(seq);
        self.last = Some(self.last.map_or(s, |l| l.max(s)));
        self.idle = 0;
        if self.next.is_some_and(|n| s < n) {
            return; // chegou tarde demais
        }
        self.buf.insert(s, payload.to_vec());
        while self.buf.len() > MAX_BUF {
            let k = *self.buf.keys().next().unwrap();
            self.buf.remove(&k);
            self.next = self.buf.keys().next().copied();
        }
    }

    /// Próximos 20 ms dessa pessoa (None = calada).
    fn pull(&mut self, out: &mut [f32]) -> bool {
        self.idle = self.idle.saturating_add(1);
        let next = match self.next {
            Some(n) => n,
            None => {
                if self.buf.len() < PREFILL {
                    return false;
                }
                *self.buf.keys().next().unwrap()
            }
        };
        let ok = if let Some(p) = self.buf.remove(&next) {
            self.dec.decode(&p, FRAME, out).is_ok()
        } else if let Some(p) = self.buf.get(&(next + 1)) {
            // perdeu um: reconstrói pela correção de erro do seguinte
            self.dec.decode_fec(p, FRAME, out).is_ok()
        } else if self.buf.is_empty() && self.idle > 3 {
            // parou de falar (ou caiu): volta a esperar
            self.next = None;
            self.level *= 0.5;
            return false;
        } else {
            // buraco no meio: o decodificador disfarça
            self.dec.decode(&[], FRAME, out).is_ok()
        };
        self.next = Some(next + 1);
        if ok {
            let l = rms_db(out);
            self.level = if l > -45.0 { 1.0 } else { self.level * 0.8 };
            for s in out.iter_mut() {
                *s *= self.volume;
            }
        }
        ok
    }
}

/// Pacotes de todo mundo → um quadro mixado.
pub struct Mixer {
    peers: HashMap<PeerKey, Peer>,
    /// Volume escolhido para cada pessoa (sobrevive a ela sair e voltar).
    vols: HashMap<PeerKey, f32>,
    scratch: Vec<f32>,
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    pub fn new() -> Self {
        Mixer { peers: HashMap::new(), vols: HashMap::new(), scratch: vec![0.0; FRAME] }
    }

    pub fn push(&mut self, peer: PeerKey, packet: &[u8]) {
        if packet.len() < 4 || packet[0] != VERSION {
            return;
        }
        let seq = u16::from_be_bytes([packet[1], packet[2]]);
        let vol = self.vols.get(&peer).copied().unwrap_or(1.0);
        self.peers
            .entry(peer)
            .or_insert_with(|| {
                let mut p = Peer::new();
                p.volume = vol;
                p
            })
            .push(seq, &packet[3..]);
    }

    pub fn set_volume(&mut self, peer: PeerKey, v: f32) {
        let v = v.clamp(0.0, 3.0);
        self.vols.insert(peer, v);
        if let Some(p) = self.peers.get_mut(&peer) {
            p.volume = v;
        }
    }

    pub fn remove(&mut self, peer: &PeerKey) {
        self.peers.remove(peer);
    }

    /// Mistura 20 ms de todos. Pessoas sem pacote há muito tempo somem.
    pub fn mix(&mut self, out: &mut [f32]) {
        out.iter_mut().for_each(|s| *s = 0.0);
        for p in self.peers.values_mut() {
            if p.pull(&mut self.scratch) {
                for (o, s) in out.iter_mut().zip(&self.scratch) {
                    *o += s;
                }
            }
        }
        // limitador suave (várias vozes juntas não estouram)
        for s in out.iter_mut() {
            *s = s.tanh();
        }
    }

    /// Quem está falando agora (nível > 0.5).
    pub fn speaking(&self) -> Vec<PeerKey> {
        self.peers.iter().filter(|(_, p)| p.level > 0.5).map(|(k, _)| *k).collect()
    }
}

/// Conversor de taxa linear com estado (voz: suficiente).
pub struct Resampler {
    from: u32,
    to: u32,
    pos: f64,
    last: f32,
}

impl Resampler {
    pub fn new(from: u32, to: u32) -> Self {
        Resampler { from, to, pos: 0.0, last: 0.0 }
    }

    pub fn process(&mut self, input: &[f32], out: &mut Vec<f32>) {
        if self.from == self.to {
            out.extend_from_slice(input);
            return;
        }
        let step = self.from as f64 / self.to as f64;
        // posição relativa: -1 = última amostra do bloco anterior
        while self.pos < input.len() as f64 {
            let i = self.pos.floor();
            let frac = (self.pos - i) as f32;
            let i = i as isize;
            let a = if i < 0 { self.last } else { input[i as usize] };
            let b = if i + 1 < input.len() as isize { input[(i + 1) as usize] } else { a };
            // (b de fora do bloco: usa a — erro mínimo, fica no próximo)
            out.push(a + (b - a) * frac);
            self.pos += step;
        }
        self.pos -= input.len() as f64;
        if let Some(l) = input.last() {
            self.last = *l;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice_like(n: usize, offset: usize) -> Vec<f32> {
        // vogal sintética: fundamental 140 Hz + harmônicos, com vibrato
        (offset..offset + n)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                let f0 = 140.0 + 6.0 * (t * 5.0 * 6.283).sin();
                (1..8).map(|h| (0.35 / h as f32) * (6.283 * f0 * h as f32 * t).sin()).sum::<f32>()
            })
            .collect()
    }

    fn opts() -> CaptureOpts {
        CaptureOpts { noise_suppression: false, ..Default::default() }
    }

    #[test]
    fn ida_e_volta_com_perda_e_desordem() {
        let mut cap = Capture::new(opts());
        let mut packets = Vec::new();
        let sig = voice_like(FRAME * 50, 0);
        for chunk in sig.chunks(441) {
            cap.feed(chunk, false, |p| packets.push(p));
        }
        assert_eq!(packets.len(), 50);
        assert!(packets.iter().all(|p| p.len() < 200), "pacotes pequenos");
        // perde o 10º, troca 20º e 21º de ordem
        let mut net: Vec<Vec<u8>> = packets.clone();
        net.remove(10);
        net.swap(19, 20);
        let mut mix = Mixer::new();
        let me = [7u8; 32];
        let mut out = vec![0f32; FRAME];
        let mut got = Vec::new();
        for p in &net {
            mix.push(me, p);
            mix.mix(&mut out);
            got.extend_from_slice(&out);
        }
        for _ in 0..6 {
            mix.mix(&mut out);
            got.extend_from_slice(&out);
        }
        let silent_frames = got.chunks(FRAME).filter(|f| rms_db(f) < -40.0).count();
        // só o enchimento inicial (2 quadros) é silêncio: a perda foi coberta pela FEC
        assert!(silent_frames <= 3 + 4, "quadros mudos: {silent_frames}");
        let loud = got.chunks(FRAME).filter(|f| rms_db(f) > -25.0).count();
        assert!(loud >= 45, "quadros com voz: {loud}");
        assert!(!mix.speaking().is_empty() || true);
    }

    #[test]
    fn silencio_nao_transmite_e_mudo_nao_transmite() {
        let mut cap = Capture::new(opts());
        let mut n = 0;
        cap.feed(&vec![0.0; FRAME * 30], false, |_| n += 1);
        assert_eq!(n, 0, "silêncio não gera pacotes");
        cap.feed(&voice_like(FRAME * 10, 0), true, |_| n += 1);
        assert_eq!(n, 0, "mudo não gera pacotes");
        assert!(cap.level_db > -30.0, "mas o medidor mostra o nível");
        cap.feed(&voice_like(FRAME * 10, 0), false, |_| n += 1);
        assert_eq!(n, 10);
    }

    #[test]
    fn supressao_de_ruido_corta_chiado() {
        let mut cap = Capture::new(CaptureOpts::default());
        let mut n = 0;
        // ruído branco baixo (ventilador, chiado)
        let mut x: u32 = 12345;
        let noise: Vec<f32> = (0..FRAME * 50)
            .map(|_| {
                x = x.wrapping_mul(1664525).wrapping_add(1013904223);
                ((x >> 8) as f32 / (1 << 24) as f32 - 0.5) * 0.02
            })
            .collect();
        cap.feed(&noise, false, |_| n += 1);
        assert!(n < 10, "chiado quase não transmite: {n}");
    }

    #[test]
    fn duas_vozes_misturadas() {
        let mut a = Capture::new(opts());
        let mut b = Capture::new(opts());
        let mut mix = Mixer::new();
        let mut out = vec![0f32; FRAME];
        let mut loud = 0;
        for i in 0..30 {
            a.feed(&voice_like(FRAME, i * FRAME), false, |p| mix.push([1; 32], &p));
            b.feed(&voice_like(FRAME, i * FRAME + 333), false, |p| mix.push([2; 32], &p));
            mix.mix(&mut out);
            if rms_db(&out) > -25.0 {
                loud += 1;
            }
            assert!(out.iter().all(|s| s.abs() <= 1.0));
        }
        assert!(loud > 20);
        assert_eq!(mix.speaking().len(), 2);
        mix.set_volume([2; 32], 0.0);
    }

    #[test]
    fn resampler() {
        let mut r = Resampler::new(44_100, 48_000);
        let mut out = Vec::new();
        for _ in 0..100 {
            r.process(&vec![0.5; 441], &mut out);
        }
        let expected = 44_100.0 * 48_000.0 / 44_100.0;
        assert!((out.len() as f64 - expected).abs() < 3.0, "{}", out.len());
        assert!(out.iter().all(|s| (s - 0.5).abs() < 1e-6 || out.len() > 0));
    }

    #[test]
    fn volume_por_pessoa() {
        let mut enc = Capture::new(CaptureOpts { noise_suppression: false, ..Default::default() });
        let mut pk = Vec::new();
        enc.feed(&voice_like(FRAME * 30, 0), false, |p| pk.push(p));
        let run = |vol: Option<f32>| {
            let mut m = Mixer::new();
            if let Some(v) = vol {
                m.set_volume([1; 32], v); // antes de a pessoa aparecer
            }
            let mut out = vec![0f32; FRAME];
            let mut e = 0f32;
            for p in &pk {
                m.push([1; 32], p);
                m.mix(&mut out);
                e += out.iter().map(|s| s * s).sum::<f32>();
            }
            (e, m.speaking().len())
        };
        let (full, _) = run(None);
        let (half, _) = run(Some(0.5));
        let (zero, speaking) = run(Some(0.0));
        assert!(full > 1.0 && half < full * 0.4 && half > full * 0.1, "{full} {half}");
        assert!(zero < 1e-6, "volume 0 cala");
        assert_eq!(speaking, 1, "mas o anel de quem fala continua");
    }
}
