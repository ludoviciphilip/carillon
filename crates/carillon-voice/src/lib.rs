//! Motor de voz do Carillon: microfone e alto-falante (cpal), Opus (opus1,
//! 100% Rust), supressão de ruído (nnnoiseless), buffer de jitter e mixagem.
//!
//! Não sabe nada de rede: entrega pacotes por um callback e recebe com
//! [`Engine::push`]. O núcleo decide para quem mandar.

pub mod dsp;

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use cpal::{
    FromSample, SizedSample,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};
use parking_lot::Mutex;
use ringbuf::{
    HeapRb,
    traits::{Consumer, Observer, Producer, Split},
};

pub use dsp::{CaptureOpts, FRAME, PeerKey, RATE};
pub mod virt;
use dsp::{Aec, Capture, Mixer, Resampler};

/// De onde vem o som.
#[derive(Debug, Clone)]
pub enum Input {
    /// Microfone (None = padrão do sistema).
    Device(Option<String>),
    /// Amostras 48 kHz mono tocadas em loop (testes, robôs).
    Samples(Arc<Vec<f32>>),
    Silence,
}

/// Para onde vai o som.
#[derive(Debug, Clone)]
pub enum Output {
    Device(Option<String>),
    /// Joga fora (robôs). Guarda os últimos 30 s em [`Engine::recorded`] se `record`.
    Null { record: bool },
}

#[derive(Debug, Clone)]
pub struct Config {
    pub input: Input,
    pub output: Output,
    pub capture: CaptureOpts,
    /// Volume geral de saída.
    pub volume: f32,
}

impl Default for Config {
    fn default() -> Self {
        Config { input: Input::Device(None), output: Output::Device(None), capture: CaptureOpts::default(), volume: 1.0 }
    }
}

/// O que a interface mostra.
#[derive(Debug, Clone, Default)]
pub struct Levels {
    /// Nível do microfone (0..1, já com ganho).
    pub mic: f32,
    /// Estou transmitindo (falando e sem mudo).
    pub me_speaking: bool,
    pub speaking: Vec<PeerKey>,
    /// Erro de dispositivo (microfone sumiu etc.).
    pub error: Option<String>,
}

struct Shared {
    mixer: Mutex<Mixer>,
    muted: AtomicBool,
    deafened: AtomicBool,
    stop: AtomicBool,
    levels: Mutex<Levels>,
    volume: Mutex<f32>,
    opts: Mutex<CaptureOpts>,
    recorded: Mutex<Vec<f32>>,
    /// Troca de dispositivos: a thread antiga sai quando isto muda.
    generation: std::sync::atomic::AtomicU64,
    send: Mutex<Option<Sender>>,
    thread: Mutex<Option<thread::JoinHandle<()>>>,
}

/// Motor rodando. Clonável; para com [`Engine::stop`].
#[derive(Clone)]
pub struct Engine {
    sh: Arc<Shared>,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Engine")
    }
}

type Sender = Box<dyn FnMut(Vec<u8>) + Send>;

impl Engine {
    /// Liga microfone e saída. `send` recebe cada pacote para transmitir.
    pub fn start(cfg: Config, send: impl FnMut(Vec<u8>) + Send + 'static) -> Result<Engine> {
        let sh = Arc::new(Shared {
            mixer: Mutex::new(Mixer::new()),
            muted: AtomicBool::new(false),
            deafened: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            levels: Mutex::new(Levels::default()),
            volume: Mutex::new(cfg.volume),
            opts: Mutex::new(cfg.capture),
            recorded: Mutex::new(Vec::new()),
            generation: Default::default(),
            send: Mutex::new(Some(Box::new(send))),
            thread: Mutex::new(None),
        });
        spawn_run(&sh, cfg)?;
        Ok(Engine { sh })
    }

    /// Troca microfone e saída sem desmontar nada (mixer, volumes e o resto ficam).
    pub fn set_devices(&self, input: Input, output: Output) -> Result<()> {
        self.sh.generation.fetch_add(1, Ordering::SeqCst);
        if let Some(t) = self.sh.thread.lock().take() {
            let _ = t.join();
        }
        let cfg = Config { input, output, capture: *self.sh.opts.lock(), volume: *self.sh.volume.lock() };
        spawn_run(&self.sh, cfg)
    }

    /// Pacote recebido de alguém.
    pub fn push(&self, peer: PeerKey, packet: &[u8]) {
        if !self.sh.deafened.load(Ordering::Relaxed) {
            self.sh.mixer.lock().push(peer, packet);
        }
    }

    /// Som pronto (PCM 48 kHz mono) de uma fonte contínua, como o vídeo do "assistir junto".
    pub fn push_pcm(&self, key: PeerKey, samples: &[f32]) {
        if !self.sh.deafened.load(Ordering::Relaxed) {
            self.sh.mixer.lock().push_pcm(key, samples);
        }
    }

    pub fn clear_pcm(&self, key: &PeerKey) {
        self.sh.mixer.lock().clear_pcm(key);
    }

    pub fn remove_peer(&self, peer: &PeerKey) {
        self.sh.mixer.lock().remove(peer);
    }

    pub fn set_peer_volume(&self, peer: PeerKey, v: f32) {
        self.sh.mixer.lock().set_volume(peer, v);
    }

    pub fn set_muted(&self, v: bool) {
        self.sh.muted.store(v, Ordering::Relaxed);
    }

    pub fn set_deafened(&self, v: bool) {
        self.sh.deafened.store(v, Ordering::Relaxed);
    }

    pub fn set_volume(&self, v: f32) {
        *self.sh.volume.lock() = v.clamp(0.0, 2.0);
    }

    pub fn set_capture(&self, o: CaptureOpts) {
        *self.sh.opts.lock() = o;
    }

    pub fn levels(&self) -> Levels {
        self.sh.levels.lock().clone()
    }

    /// Tudo que saiu (só com `Output::Null { record: true }`).
    pub fn recorded(&self) -> Vec<f32> {
        self.sh.recorded.lock().clone()
    }

    pub fn stop(&self) {
        self.sh.stop.store(true, Ordering::Relaxed);
    }
}

fn find_device(host: &cpal::Host, name: &Option<String>, input: bool) -> Result<cpal::Device> {
    if let Some(n) = name {
        let found = if input {
            host.input_devices()?.find(|d| device_name(d).as_deref() == Some(n.as_str()))
        } else {
            host.output_devices()?.find(|d| device_name(d).as_deref() == Some(n.as_str()))
        };
        if let Some(d) = found {
            return Ok(d);
        }
        tracing::warn!("dispositivo {n} não encontrado; usando o padrão");
    }
    let d = if input { host.default_input_device() } else { host.default_output_device() };
    d.context(if input { "nenhum microfone encontrado" } else { "nenhuma saída de áudio encontrada" })
}

fn device_name(d: &cpal::Device) -> Option<String> {
    d.description().ok().map(|x| x.name().to_string())
}

/// Lista dispositivos numa thread própria (no Windows, o COM da thread da janela é
/// STA e o WASAPI quer MTA).
fn list_devices(input: bool) -> Vec<String> {
    thread::spawn(move || {
        let host = cpal::default_host();
        let l = if input { host.input_devices() } else { host.output_devices() };
        let mut v: Vec<String> = l.map(|l| l.filter_map(|d| device_name(&d)).collect()).unwrap_or_default();
        let mut seen = std::collections::HashSet::new();
        v.retain(|n| seen.insert(n.clone()));
        v
    })
    .join()
    .unwrap_or_default()
}

/// Nomes dos microfones disponíveis (os virtuais, como o celular, no fim).
pub fn input_devices() -> Vec<String> {
    let mut v = list_devices(true);
    v.extend(virt::input_names());
    v
}

pub fn output_devices() -> Vec<String> {
    let mut v = list_devices(false);
    v.extend(virt::output_names());
    v
}

/// Configuração com buffer fixo de `frames`, se o dispositivo aceitar.
fn low_latency(sup: &cpal::SupportedStreamConfig, frames: u32) -> cpal::StreamConfig {
    let mut c = sup.config();
    if let cpal::SupportedBufferSize::Range { min, max } = sup.buffer_size() {
        c.buffer_size = cpal::BufferSize::Fixed(frames.clamp(*min, *max));
    }
    c
}

type Prod = ringbuf::HeapProd<f32>;
type Cons = ringbuf::HeapCons<f32>;

fn build_input<T>(dev: &cpal::Device, cfg: cpal::StreamConfig, mut prod: Prod) -> Result<cpal::Stream>
where
    T: SizedSample + Send + 'static,
    f32: FromSample<T>,
{
    let ch = cfg.channels as usize;
    let s = dev.build_input_stream::<T, _, _>(
        cfg,
        move |data: &[T], _| {
            for frame in data.chunks(ch) {
                let v = frame.iter().map(|x| f32::from_sample_(*x)).sum::<f32>() / ch as f32;
                let _ = prod.try_push(v);
            }
        },
        |e| tracing::warn!("microfone: {e}"),
        None,
    )?;
    Ok(s)
}

fn build_output<T>(dev: &cpal::Device, cfg: cpal::StreamConfig, mut cons: Cons) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32> + Send + 'static,
{
    let ch = cfg.channels as usize;
    let s = dev.build_output_stream::<T, _, _>(
        cfg,
        move |data: &mut [T], _| {
            for frame in data.chunks_mut(ch) {
                let v = cons.try_pop().unwrap_or(0.0);
                let t = T::from_sample_(v);
                frame.iter_mut().for_each(|x| *x = t);
            }
        },
        |e| tracing::warn!("saída de áudio: {e}"),
        None,
    )?;
    Ok(s)
}

macro_rules! by_format {
    ($fmt:expr, $f:ident, $($a:expr),*) => {
        match $fmt {
            cpal::SampleFormat::F32 => $f::<f32>($($a),*),
            cpal::SampleFormat::I16 => $f::<i16>($($a),*),
            cpal::SampleFormat::U16 => $f::<u16>($($a),*),
            cpal::SampleFormat::I32 => $f::<i32>($($a),*),
            cpal::SampleFormat::F64 => $f::<f64>($($a),*),
            cpal::SampleFormat::I8 => $f::<i8>($($a),*),
            cpal::SampleFormat::U8 => $f::<u8>($($a),*),
            // placas USB/profissionais no Windows costumam vir em 24 bits
            cpal::SampleFormat::I24 => $f::<cpal::I24>($($a),*),
            cpal::SampleFormat::U24 => $f::<cpal::U24>($($a),*),
            cpal::SampleFormat::U32 => $f::<u32>($($a),*),
            cpal::SampleFormat::I64 => $f::<i64>($($a),*),
            cpal::SampleFormat::U64 => $f::<u64>($($a),*),
            f => Err(anyhow!("formato de áudio {f} não suportado")),
        }
    };
}

/// Laço principal (na thread de voz; os streams do cpal ficam aqui).
fn spawn_run(sh: &Arc<Shared>, cfg: Config) -> Result<()> {
    let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<()>>();
    let sh2 = sh.clone();
    let generation = sh.generation.load(Ordering::SeqCst);
    let t = thread::Builder::new().name("carillon-voz".into()).spawn(move || {
        let Some(mut send) = sh2.send.lock().take() else { return };
        sh2.levels.lock().error = None;
        if let Err(e) = run(sh2.clone(), cfg, &mut send, &ready_tx, generation) {
            sh2.levels.lock().error = Some(format!("{e:#}"));
            let _ = ready_tx.send(Err(e));
        }
        *sh2.send.lock() = Some(send);
    })?;
    *sh.thread.lock() = Some(t);
    ready_rx.recv_timeout(Duration::from_secs(8)).map_err(|_| anyhow!("o áudio não respondeu"))?
}

fn run(sh: Arc<Shared>, cfg: Config, send: &mut Sender, ready: &std::sync::mpsc::Sender<Result<()>>, generation: u64) -> Result<()> {
    let host = cpal::default_host();
    let mut streams: Vec<cpal::Stream> = Vec::new();

    // ---- entrada
    let mut mic: Option<(Cons, Resampler)> = None;
    let mut mic_cons_override: Option<Cons> = None;
    let mut synthetic: Option<(Arc<Vec<f32>>, usize)> = None;
    let mut vmic: Option<Arc<virt::VirtualInput>> = None;
    match &cfg.input {
        Input::Device(Some(name)) if virt::input(name).is_some() => vmic = virt::input(name),
        Input::Device(name) => {
            let dev = find_device(&host, name, true)?;
            let sup = dev.default_input_config()?;
            let rate = sup.sample_rate();
            let rb = HeapRb::<f32>::new(rate as usize); // 1 s
            let (prod, cons) = rb.split();
            // pede blocos de 10 ms (o padrão do PulseAudio entrega ~300 ms de uma vez)
            let sc = low_latency(&sup, rate / 100);
            let s = match by_format!(sup.sample_format(), build_input, &dev, sc, prod) {
                Ok(s) => s,
                Err(e) => {
                    tracing::debug!("microfone sem buffer fixo: {e:#}");
                    let (prod, cons2) = HeapRb::<f32>::new(rate as usize).split();
                    mic_cons_override = Some(cons2);
                    by_format!(sup.sample_format(), build_input, &dev, sup.config(), prod)?
                }
            };
            s.play()?;
            streams.push(s);
            mic = Some((mic_cons_override.take().unwrap_or(cons), Resampler::new(rate, RATE)));
        }
        Input::Samples(v) => synthetic = Some((v.clone(), 0)),
        Input::Silence => synthetic = Some((Arc::new(vec![0.0; FRAME]), 0)),
    }

    // ---- saída
    let mut spk: Option<(Prod, Resampler, usize)> = None;
    let mut vspk: Option<Arc<virt::VirtualOutput>> = None;
    let mut record = false;
    match &cfg.output {
        Output::Device(Some(name)) if virt::output(name).is_some() => vspk = virt::output(name),
        Output::Device(name) => {
            let dev = find_device(&host, name, false)?;
            let sup = dev.default_output_config()?;
            let rate = sup.sample_rate();
            // folga de 60 ms para não engasgar (o laço completa a cada 5 ms)
            let target = rate as usize * 60 / 1000;
            let fresh = || {
                let (mut prod, cons) = HeapRb::<f32>::new(rate as usize / 2).split();
                for _ in 0..target {
                    let _ = prod.try_push(0.0);
                }
                (prod, cons)
            };
            let (mut prod, cons) = fresh();
            let s = match by_format!(sup.sample_format(), build_output, &dev, low_latency(&sup, rate / 50), cons) {
                Ok(s) => s,
                Err(e) => {
                    tracing::debug!("saída sem buffer fixo: {e:#}");
                    let (p2, c2) = fresh();
                    prod = p2;
                    by_format!(sup.sample_format(), build_output, &dev, sup.config(), c2)?
                }
            };
            s.play()?;
            streams.push(s);
            spk = Some((prod, Resampler::new(RATE, rate), target));
        }
        Output::Null { record: r } => record = *r,
    }
    let _ = ready.send(Ok(()));

    let mut cap = Capture::new(*sh.opts.lock());
    // eco só existe com microfone e caixa de verdade
    let mut aec = ((mic.is_some() || vmic.is_some()) && (spk.is_some() || vspk.is_some())).then(Aec::new);
    // a página do celular mostra "em uso"
    struct InUse(Option<Arc<virt::VirtualInput>>, Option<Arc<virt::VirtualOutput>>);
    impl Drop for InUse {
        fn drop(&mut self) {
            if let Some(v) = &self.0 {
                v.in_use.store(false, Ordering::Relaxed);
            }
            if let Some(v) = &self.1 {
                v.in_use.store(false, Ordering::Relaxed);
            }
        }
    }
    if let Some(v) = &vmic {
        v.in_use.store(true, Ordering::Relaxed);
    }
    if let Some(v) = &vspk {
        v.in_use.store(true, Ordering::Relaxed);
    }
    let _in_use = InUse(vmic.clone(), vspk.clone());
    let mut buf48 = Vec::with_capacity(FRAME * 4);
    let mut raw = Vec::with_capacity(FRAME * 4);
    let mut mixbuf = vec![0f32; FRAME];
    let mut outbuf = Vec::with_capacity(FRAME * 2);
    let start = Instant::now();
    let mut ticks_done: u64 = 0;
    while !sh.stop.load(Ordering::Relaxed) && sh.generation.load(Ordering::Relaxed) == generation {
        let muted = sh.muted.load(Ordering::Relaxed);
        let deaf = sh.deafened.load(Ordering::Relaxed);
        cap.opts = *sh.opts.lock();
        // relógio próprio para o que não é dispositivo: um quadro a cada 20 ms
        let due = start.elapsed().as_millis() as u64 / 20;
        let ticks = due.saturating_sub(ticks_done);
        ticks_done = due;

        // ---- captura
        buf48.clear();
        if let Some((cons, rs)) = &mut mic {
            raw.clear();
            while let Some(v) = cons.try_pop() {
                raw.push(v);
            }
            rs.process(&raw, &mut buf48);
        }
        if let Some(v) = &vmic {
            v.drain_into(&mut buf48);
        }
        if let Some((v, pos)) = &mut synthetic {
            for _ in 0..ticks * FRAME as u64 {
                buf48.push(v[*pos]);
                *pos = (*pos + 1) % v.len();
            }
        }
        if !buf48.is_empty() {
            match &mut aec {
                Some(a) if cap.opts.echo_cancel => {
                    let clean = a.capture(&buf48);
                    cap.feed(clean, muted || deaf, &mut *send);
                }
                Some(a) => {
                    // desligado: mantém o AEC alimentado para religar sem reaprender
                    let _ = a.capture(&buf48);
                    cap.feed(&buf48, muted || deaf, &mut *send);
                }
                None => cap.feed(&buf48, muted || deaf, &mut *send),
            }
            let mut l = sh.levels.lock();
            l.mic = ((cap.level_db + 60.0) / 60.0).clamp(0.0, 1.0);
            l.me_speaking = cap.speaking;
        }

        // ---- reprodução
        let vol = *sh.volume.lock();
        match &mut spk {
            Some((prod, rs, target)) => {
                while prod.occupied_len() < *target {
                    sh.mixer.lock().mix(&mut mixbuf);
                    if let Some(a) = &mut aec {
                        if deaf {
                            a.render(&[0.0; FRAME]);
                        } else {
                            let v: Vec<f32> = mixbuf.iter().map(|s| s * vol).collect();
                            a.render(&v);
                        }
                    }
                    outbuf.clear();
                    rs.process(&mixbuf, &mut outbuf);
                    for s in &outbuf {
                        let _ = prod.try_push(if deaf { 0.0 } else { s * vol });
                    }
                }
            }
            None => {
                for _ in 0..ticks {
                    sh.mixer.lock().mix(&mut mixbuf);
                    if let Some(v) = &vspk {
                        let out: Vec<f32> = mixbuf.iter().map(|s| if deaf { 0.0 } else { s * vol }).collect();
                        if let Some(a) = &mut aec {
                            a.render(&out);
                        }
                        v.push(&out);
                    }
                    if record {
                        let mut r = sh.recorded.lock();
                        r.extend(mixbuf.iter().map(|s| if deaf { 0.0 } else { s * vol }));
                        let excess = r.len().saturating_sub(RATE as usize * 30);
                        r.drain(..excess);
                    }
                }
            }
        }
        sh.levels.lock().speaking = sh.mixer.lock().speaking();
        thread::sleep(Duration::from_millis(5));
    }
    drop(streams);
    Ok(())
}

/// Sinos curtos sintetizados (chamada chegando, alguém entrou/saiu).
pub mod chime {
    use super::*;

    #[derive(Debug, Clone, Copy)]
    pub enum Kind {
        /// Toque de chamada (três sinos descendo, como um carrilhão).
        Ring,
        Join,
        Leave,
    }

    fn bell(f: f32, len: f32, amp: f32, out: &mut Vec<f32>, at: usize) {
        let n = (len * RATE as f32) as usize;
        if out.len() < at + n {
            out.resize(at + n, 0.0);
        }
        // parciais inarmônicas de sino
        let partials = [(0.5, 0.35), (1.0, 1.0), (1.19, 0.5), (1.5, 0.35), (2.0, 0.25), (2.74, 0.15)];
        for i in 0..n {
            let t = i as f32 / RATE as f32;
            let mut v = 0.0;
            for (k, (m, a)) in partials.iter().enumerate() {
                let decay = (-t * (2.5 + k as f32 * 1.2)).exp();
                v += a * decay * (std::f32::consts::TAU * f * m * t).sin();
            }
            let attack = (t / 0.004).min(1.0);
            out[at + i] += v * amp * attack * 0.18;
        }
    }

    pub fn samples(kind: Kind) -> Vec<f32> {
        let mut v = Vec::new();
        let r = RATE as usize;
        match kind {
            Kind::Ring => {
                bell(880.0, 1.4, 1.0, &mut v, 0);
                bell(739.99, 1.4, 0.9, &mut v, r * 22 / 100);
                bell(587.33, 1.8, 1.0, &mut v, r * 44 / 100);
            }
            Kind::Join => {
                bell(587.33, 0.8, 0.7, &mut v, 0);
                bell(880.0, 1.0, 0.7, &mut v, r * 12 / 100);
            }
            Kind::Leave => {
                bell(880.0, 0.8, 0.6, &mut v, 0);
                bell(587.33, 1.0, 0.6, &mut v, r * 12 / 100);
            }
        }
        v
    }

    /// Toca no alto-falante (sem bloquear).
    pub fn play(kind: Kind, device: Option<String>, volume: f32) {
        if let Some(v) = device.as_deref().and_then(crate::virt::output) {
            let mut s = samples(kind);
            s.iter_mut().for_each(|x| *x *= volume);
            v.push_extra(&s);
            return;
        }
        thread::spawn(move || {
            let res = (|| -> Result<()> {
                let host = cpal::default_host();
                let dev = find_device(&host, &device, false)?;
                let sup = dev.default_output_config()?;
                let rate = sup.sample_rate();
                let mut s48 = samples(kind);
                s48.iter_mut().for_each(|x| *x *= volume);
                let mut out = Vec::new();
                Resampler::new(RATE, rate).process(&s48, &mut out);
                let secs = out.len() as f32 / rate as f32;
                let rb = HeapRb::<f32>::new(out.len() + 16);
                let (mut prod, cons) = rb.split();
                prod.push_slice(&out);
                let s = by_format!(sup.sample_format(), build_output, &dev, sup.config(), cons)?;
                s.play()?;
                thread::sleep(Duration::from_secs_f32(secs + 0.2));
                Ok(())
            })();
            if let Err(e) = res {
                tracing::debug!("som: {e:#}");
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dois_motores_sem_dispositivo() {
        // A fala (tom de voz sintético), B escuta e grava
        let tone: Vec<f32> = (0..RATE as usize)
            .map(|i| {
                let t = i as f32 / RATE as f32;
                (1..6).map(|h| (0.3 / h as f32) * (std::f32::consts::TAU * 150.0 * h as f32 * t).sin()).sum()
            })
            .collect();
        let b = Engine::start(Config { input: Input::Silence, output: Output::Null { record: true }, ..Default::default() }, |_| {})
            .unwrap();
        let b2 = b.clone();
        let a = Engine::start(
            Config {
                input: Input::Samples(Arc::new(tone)),
                output: Output::Null { record: false },
                capture: CaptureOpts { noise_suppression: false, ..Default::default() },
                ..Default::default()
            },
            move |p| b2.push([9; 32], &p),
        )
        .unwrap();
        thread::sleep(Duration::from_millis(1200));
        assert_eq!(b.levels().speaking, vec![[9u8; 32]]);
        assert!(a.levels().me_speaking);
        let rec = b.recorded();
        let tail = &rec[rec.len().saturating_sub(RATE as usize / 2)..];
        let rms = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
        assert!(rms > 0.05, "B ouviu A (rms {rms})");
        a.set_muted(true);
        thread::sleep(Duration::from_millis(900));
        let rec = b.recorded();
        let tail = &rec[rec.len() - RATE as usize / 5..];
        let rms = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
        assert!(rms < 0.01, "mudo silencia (rms {rms})");
        // ensurdecer e voltar (o bug da 0.4.0): volta a transmitir
        a.set_deafened(true);
        thread::sleep(Duration::from_millis(200));
        a.set_deafened(false);
        a.set_muted(false);
        thread::sleep(Duration::from_millis(900));
        let rec = b.recorded();
        let tail = &rec[rec.len() - RATE as usize / 2..];
        let rms = (tail.iter().map(|s| s * s).sum::<f32>() / tail.len() as f32).sqrt();
        assert!(rms > 0.05, "voltou a transmitir (rms {rms})");
        a.stop();
        b.stop();
    }

    #[test]
    fn sinos() {
        for k in [chime::Kind::Ring, chime::Kind::Join, chime::Kind::Leave] {
            let s = chime::samples(k);
            assert!(s.len() > RATE as usize / 2);
            assert!(s.iter().all(|x| x.abs() < 1.0));
        }
    }

    #[test]
    fn dispositivos_virtuais() {
        // A fala por um "microfone" virtual; B toca numa "caixa" virtual
        let vin = virt::register_input("Celular (teste)");
        let vout = virt::register_output("Celular (teste saída)");
        vout.listening.store(true, Ordering::Relaxed);
        assert!(input_devices().contains(&"Celular (teste)".to_string()));
        assert!(output_devices().contains(&"Celular (teste saída)".to_string()));
        let b = Engine::start(Config { input: Input::Silence, output: Output::Device(Some("Celular (teste saída)".into())), ..Default::default() }, |_| {}).unwrap();
        let b2 = b.clone();
        let a = Engine::start(
            Config {
                input: Input::Device(Some("Celular (teste)".into())),
                output: Output::Null { record: false },
                capture: CaptureOpts { noise_suppression: false, ..Default::default() },
                ..Default::default()
            },
            move |p| b2.push([3; 32], &p),
        )
        .unwrap();
        let tone: Vec<f32> = (0..960).map(|i| 0.3 * (std::f32::consts::TAU * 300.0 * i as f32 / RATE as f32).sin()).collect();
        let mut got = Vec::new();
        for _ in 0..75 {
            vin.push(&tone);
            thread::sleep(Duration::from_millis(20));
            got.extend(vout.take());
        }
        a.stop();
        b.stop();
        virt::unregister("Celular (teste)");
        virt::unregister("Celular (teste saída)");
        let rms = (got.iter().map(|v| v * v).sum::<f32>() / got.len().max(1) as f32).sqrt();
        assert!(got.len() > RATE as usize, "a caixa virtual recebeu {} amostras", got.len());
        assert!(rms > 0.05, "som chegou na caixa virtual: rms {rms}");
    }

    #[test]
    fn troca_de_dispositivo_sem_desmontar() {
        let got = Arc::new(Mutex::new(0usize));
        let g2 = got.clone();
        let tone: Vec<f32> = (0..RATE as usize).map(|i| 0.3 * (std::f32::consts::TAU * 200.0 * i as f32 / RATE as f32).sin()).collect();
        let e = Engine::start(
            Config { input: Input::Silence, output: Output::Null { record: true }, capture: CaptureOpts { noise_suppression: false, ..Default::default() }, ..Default::default() },
            move |_| *g2.lock() += 1,
        )
        .unwrap();
        e.set_peer_volume([5; 32], 0.5);
        thread::sleep(Duration::from_millis(300));
        assert_eq!(*got.lock(), 0, "silêncio não transmite");
        e.set_devices(Input::Samples(Arc::new(tone)), Output::Null { record: true }).unwrap();
        thread::sleep(Duration::from_millis(600));
        let n = *got.lock();
        assert!(n > 15, "depois da troca, o novo microfone transmite: {n}");
        assert_eq!(e.sh.mixer.lock().volume_of(&[5; 32]), 0.5, "o mixer (e os volumes) ficaram");
        e.stop();
    }

    #[test]
    fn troca_para_microfone_virtual() {
        let got = Arc::new(Mutex::new(0usize));
        let g2 = got.clone();
        let vin = virt::register_input("Celular (troca)");
        let e = Engine::start(
            Config { input: Input::Silence, output: Output::Null { record: false }, capture: CaptureOpts { noise_suppression: false, ..Default::default() }, ..Default::default() },
            move |_| *g2.lock() += 1,
        )
        .unwrap();
        thread::sleep(Duration::from_millis(200));
        let vout = virt::register_output("Celular (troca saída)");
        vout.listening.store(true, Ordering::Relaxed);
        e.set_devices(Input::Device(Some("Celular (troca)".into())), Output::Device(Some("Celular (troca saída)".into()))).unwrap();
        let tone: Vec<f32> = (0..960).map(|i| 0.3 * (std::f32::consts::TAU * 300.0 * i as f32 / RATE as f32).sin()).collect();
        for _ in 0..40 {
            vin.push(&tone);
            thread::sleep(Duration::from_millis(20));
            let _ = vout.take();
        }
        let n = *got.lock();
        e.stop();
        virt::unregister("Celular (troca)");
        assert!(n > 20, "o microfone virtual transmite depois da troca: {n}");
    }
}
