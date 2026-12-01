//! Compartilhamento de tela do Carillon.
//!
//! - Captura: seletor do sistema (portal xdg + PipeWire no Linux, Windows.Graphics.Capture
//!   no Windows) ou um padrão de teste sintético (robôs, testes).
//! - Codificação: H.264 (OpenH264, compilado junto) em modo de conteúdo de tela.
//! - [`Sharer`] = captura → reduz → H.264 → callback com quadros codificados;
//!   [`Viewer`] = quadros recebidos → decodifica → imagem RGBA mais recente.
//!
//! Não sabe nada de rede: o núcleo do Carillon transporta os quadros.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::Result;
use openh264::{
    OpenH264API,
    decoder::Decoder,
    encoder::{BitRate, Complexity, Encoder, EncoderConfig, FrameRate, FrameType, RateControlMode, UsageType},
    formats::{RgbSliceU8, YUVBuffer, YUVSource},
};
use parking_lot::{Condvar, Mutex};

pub mod audio;
pub mod camera;
pub mod convert;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
#[doc(hidden)]
pub use linux::{on_portal, portal_probe};
#[cfg(windows)]
mod win;

/// Ordem dos bytes de cada pixel (4 bytes por pixel; o 4º é ignorado).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Order {
    Bgra,
    Rgba,
}

/// Um quadro capturado (emprestado do capturador).
pub struct RawFrame<'a> {
    pub width: usize,
    pub height: usize,
    /// Bytes por linha.
    pub stride: usize,
    pub order: Order,
    pub data: &'a [u8],
}

pub type FrameFn = Box<dyn FnMut(RawFrame<'_>) + Send>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Pergunta ao sistema (tela ou janela).
    System,
    /// Webcam (None = a primeira).
    Camera(Option<String>),
    /// Padrão de teste animado.
    TestPattern { width: u32, height: u32 },
    /// "Câmera" de teste: rosto sintético que se mexe.
    TestCamera,
    /// Tela de teste PARADA: entrega uma imagem e depois nada (como o Windows faz quando
    /// nada muda na tela).
    TestStatic { width: u32, height: u32 },
    /// "Jogo" de teste: cena com textura inteira andando rápido (câmera girando com o
    /// mouse): o pior caso para o codificador.
    TestGame { width: u32, height: u32 },
}

impl Source {
    pub fn is_camera(&self) -> bool {
        matches!(self, Source::Camera(_) | Source::TestCamera)
    }
}

/// Captura em andamento.
pub struct Capture {
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
}

impl Capture {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }

    /// A captura acabou sozinha (janela fechada, parou pelo sistema...).
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }
}

/// Aviso da captura para mostrar ao usuário (ex.: o Windows não manda imagem).
pub fn take_capture_note() -> Option<String> {
    #[cfg(windows)]
    {
        win::take_note()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// Começa a capturar. Com [`Source::System`] mostra o seletor do sistema e bloqueia
/// até a pessoa escolher (chame fora da thread da interface). Cancelar = erro "cancelado".
/// `max_fps`: o capturador nem copia quadros além disso (no Windows, cada cópia da
/// placa de vídeo para a memória custa caro, e o monitor pode estar a 144 Hz).
pub fn capture(source: Source, max_fps: u32, on_frame: FrameFn) -> Result<Capture> {
    let stop = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    match source {
        Source::TestPattern { width, height } => test_pattern(width as usize, height as usize, false, on_frame, stop.clone(), ended.clone()),
        Source::TestCamera => test_pattern(1280, 720, true, on_frame, stop.clone(), ended.clone()),
        Source::TestStatic { width, height } => test_static(width as usize, height as usize, on_frame, stop.clone(), ended.clone()),
        Source::TestGame { width, height } => test_game(width as usize, height as usize, on_frame, stop.clone(), ended.clone()),
        Source::System => system(max_fps.max(1), on_frame, stop.clone(), ended.clone())?,
        Source::Camera(name) => camera::capture(name, 1280, 720, max_fps.max(1), on_frame, stop.clone(), ended.clone())?,
    }
    Ok(Capture { stop, ended })
}

#[cfg(target_os = "linux")]
fn system(fps: u32, f: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) -> Result<()> {
    linux::capture(fps, f, stop, ended)
}

#[cfg(windows)]
fn system(fps: u32, f: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) -> Result<()> {
    win::capture(fps, f, stop, ended)
}

#[cfg(not(any(target_os = "linux", windows)))]
fn system(_: u32, _: FrameFn, _: Arc<AtomicBool>, _: Arc<AtomicBool>) -> Result<()> {
    Err(anyhow::anyhow!("compartilhar a tela ainda não funciona neste sistema"))
}

/// Tela parada: uma imagem só e depois silêncio até parar.
/// Quadros que o "jogo" de teste já gerou (o teste compara com os codificados).
static GAME_FRAMES: AtomicU64 = AtomicU64::new(0);

fn test_game(w: usize, h: usize, mut f: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) {
    thread::spawn(move || {
        // textura "de mundo" com detalhe fino (grama, pedras) que gira 25 px por quadro
        let tw = w * 3;
        let mut seed = 0x9E3779B9u32;
        let mut tex = vec![0u8; tw * h * 3];
        for y in 0..h {
            for x in 0..tw {
                seed ^= seed << 13;
                seed ^= seed >> 17;
                seed ^= seed << 5;
                let n = (seed & 63) as i32;
                let sky = y < h / 3;
                let base = if sky { (90, 140, 200) } else if ((x / 97) + (y / 61)) % 3 == 0 { (110, 100, 80) } else { (60, 120, 50) };
                let i = (y * tw + x) * 3;
                tex[i] = (base.0 + n - 32).clamp(0, 255) as u8;
                tex[i + 1] = (base.1 + n - 32).clamp(0, 255) as u8;
                tex[i + 2] = (base.2 + n - 32).clamp(0, 255) as u8;
            }
        }
        let mut buf = vec![0u8; w * h * 4];
        let start = Instant::now();
        let mut n = 0usize;
        while !stop.load(Ordering::Relaxed) {
            let off = n * 25;
            for y in 0..h {
                for x in 0..w {
                    let i = (y * tw + (x + off) % tw) * 3;
                    let p = &mut buf[(y * w + x) * 4..(y * w + x) * 4 + 4];
                    p[0] = tex[i + 2];
                    p[1] = tex[i + 1];
                    p[2] = tex[i];
                    p[3] = 255;
                }
            }
            f(RawFrame { width: w, height: h, stride: w * 4, order: Order::Bgra, data: &buf });
            GAME_FRAMES.fetch_add(1, Ordering::Relaxed);
            n += 1;
            let next = start + Duration::from_micros(n as u64 * 1_000_000 / 60);
            if let Some(d) = next.checked_duration_since(Instant::now()) {
                thread::sleep(d);
            }
        }
        ended.store(true, Ordering::Relaxed);
    });
}

fn test_static(w: usize, h: usize, mut f: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) {
    thread::spawn(move || {
        let buf: Vec<u8> = (0..w * h).flat_map(|i| [(i % 200) as u8, 60, 120, 255]).collect();
        f(RawFrame { width: w, height: h, stride: w * 4, order: Order::Bgra, data: &buf });
        while !stop.load(Ordering::Relaxed) {
            thread::sleep(Duration::from_millis(50));
        }
        ended.store(true, Ordering::Relaxed);
    });
}

/// Tela de teste: degradê que anda, blocos de "texto" e um quadrado que quica, a 30 fps.
fn test_pattern(w: usize, h: usize, face: bool, mut f: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) {
    if face {
        return test_face(w, h, f, stop, ended);
    }
    thread::spawn(move || {
        let mut buf = vec![0u8; w * h * 4];
        let start = Instant::now();
        let mut n = 0u64;
        while !stop.load(Ordering::Relaxed) {
            let t = n as f32 / 30.0;
            for y in 0..h {
                let row = &mut buf[y * w * 4..(y + 1) * w * 4];
                for x in 0..w {
                    let p = &mut row[x * 4..x * 4 + 4];
                    let g = ((x + n as usize * 4) % w) as f32 / w as f32;
                    // janela de "editor": fundo escuro com linhas de texto
                    let in_win = x > w / 10 && x < w * 9 / 10 && y > h / 8 && y < h * 7 / 8;
                    let (r, gg, b) = if in_win {
                        let line = (y - h / 8) / 22;
                        let col = (x - w / 10) / 9;
                        let len = 20 + (line * 37 % 60);
                        let txt = (y - h / 8) % 22 > 6 && (y - h / 8) % 22 < 16 && col < len && (col * 7 + line) % 6 != 0;
                        if txt { (220, 200, 170) } else { (30, 26, 36) }
                    } else {
                        ((60.0 + 120.0 * g) as u8, 40, (120.0 - 60.0 * g) as u8)
                    };
                    p[0] = b;
                    p[1] = gg;
                    p[2] = r;
                    p[3] = 255;
                }
            }
            // quadrado laranja quicando
            let s = h / 8;
            let bx = ((t * 0.37).sin() * 0.5 + 0.5) * (w - s) as f32;
            let by = ((t * 0.61).cos() * 0.5 + 0.5) * (h - s) as f32;
            for y in by as usize..by as usize + s {
                for x in bx as usize..bx as usize + s {
                    let p = &mut buf[(y * w + x) * 4..(y * w + x) * 4 + 4];
                    p[0] = 74;
                    p[1] = 168;
                    p[2] = 240;
                }
            }
            f(RawFrame { width: w, height: h, stride: w * 4, order: Order::Bgra, data: &buf });
            n += 1;
            let due = start + Duration::from_secs_f64(n as f64 / 30.0);
            if let Some(d) = due.checked_duration_since(Instant::now()) {
                thread::sleep(d);
            }
        }
        ended.store(true, Ordering::Relaxed);
    });
}

/// Câmera de teste: fundo de "quarto" e um rosto que balança e "fala".
fn test_face(w: usize, h: usize, mut f: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) {
    thread::spawn(move || {
        let mut buf = vec![0u8; w * h * 4];
        let start = Instant::now();
        let mut n = 0u64;
        while !stop.load(Ordering::Relaxed) {
            let t = n as f32 / 30.0;
            let (cx, cy) = (w as f32 / 2.0 + (t * 0.8).sin() * w as f32 * 0.04, h as f32 * 0.52 + (t * 1.3).sin() * h as f32 * 0.02);
            let r = h as f32 * 0.26;
            let mouth = 0.15 + 0.35 * ((t * 7.0).sin() * 0.5 + 0.5);
            for y in 0..h {
                for x in 0..w {
                    let (fx, fy) = (x as f32, y as f32);
                    let (dx, dy) = ((fx - cx) / r, (fy - cy) / (r * 1.2));
                    let d2 = dx * dx + dy * dy;
                    // parede degradê + "prateleira"
                    let (mut rr, mut gg, mut bb) = (70.0 + 40.0 * (fy / h as f32), 60.0 + 20.0 * (fx / w as f32), 85.0);
                    if fy > h as f32 * 0.3 && fy < h as f32 * 0.33 && fx < w as f32 * 0.3 {
                        (rr, gg, bb) = (120.0, 80.0, 50.0);
                    }
                    // ombros
                    let sh = ((fx - cx) / (r * 2.2)).powi(2) + ((fy - (cy + r * 2.0)) / (r * 1.1)).powi(2);
                    if sh < 1.0 {
                        (rr, gg, bb) = (60.0, 90.0, 150.0);
                    }
                    if d2 < 1.0 {
                        (rr, gg, bb) = (225.0, 180.0, 150.0);
                        // olhos
                        for ex in [-0.35f32, 0.35] {
                            if (dx - ex).powi(2) + (dy + 0.2).powi(2) < 0.012 {
                                (rr, gg, bb) = (40.0, 30.0, 30.0);
                            }
                        }
                        // boca
                        if (dx / 0.35).powi(2) + ((dy - 0.45) / (0.12 * mouth * 2.0)).powi(2) < 1.0 {
                            (rr, gg, bb) = (120.0, 40.0, 50.0);
                        }
                    }
                    let p = &mut buf[(y * w + x) * 4..(y * w + x) * 4 + 4];
                    p.copy_from_slice(&[bb as u8, gg as u8, rr as u8, 255]);
                }
            }
            f(RawFrame { width: w, height: h, stride: w * 4, order: Order::Bgra, data: &buf });
            n += 1;
            let due = start + Duration::from_secs_f64(n as f64 / 30.0);
            if let Some(d) = due.checked_duration_since(Instant::now()) {
                thread::sleep(d);
            }
        }
        ended.store(true, Ordering::Relaxed);
    });
}

/// Qualidade pedida.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quality {
    /// Altura máxima (a largura segue a proporção).
    pub height: u32,
    pub fps: u32,
}

impl Quality {
    pub const PRESETS: [Quality; 4] =
        [Quality { height: 720, fps: 30 }, Quality { height: 1080, fps: 30 }, Quality { height: 1080, fps: 60 }, Quality { height: 1440, fps: 30 }];

    /// Câmera: 720p30 (ou 360p para internet fraca).
    pub const CAMERA: Quality = Quality { height: 720, fps: 30 };

    pub fn label(&self) -> String {
        format!("{}p · {} fps", self.height, self.fps)
    }

    /// Taxa de bits alvo para a câmera (rosto mexe pouco: bem menos que tela).
    pub fn camera_bitrate(&self) -> u32 {
        match self.height {
            0..=400 => 500_000,
            401..=720 => 1_200_000,
            _ => 2_000_000,
        }
    }

    /// Taxa de bits alvo.
    pub fn bitrate(&self) -> u32 {
        let base = match self.height {
            0..=720 => 2_500_000,
            721..=1080 => 4_500_000,
            _ => 7_000_000,
        };
        if self.fps > 30 { base * 3 / 2 } else { base }
    }
}

impl Default for Quality {
    fn default() -> Self {
        Quality { height: 1080, fps: 30 }
    }
}

/// Quadro codificado.
#[derive(Debug, Clone)]
pub struct Encoded {
    pub seq: u32,
    pub key: bool,
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
}

/// O que a rede responde a cada quadro enviado.
#[derive(Debug, Clone, Copy, Default)]
pub struct Feedback {
    /// Alguém precisa de um quadro-chave (entrou agora, perdeu quadros).
    pub want_key: bool,
    /// Algum espectador não está dando conta (fila cheia).
    pub congested: bool,
}

/// Miniatura RGBA (prévia do que estou compartilhando).
#[derive(Debug, Clone)]
pub struct Thumb {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct Stats {
    pub width: u32,
    pub height: u32,
    pub fps: f32,
    pub kbps: u32,
}

struct Shared {
    slot: Mutex<Option<YUVBuffer>>,
    cv: Condvar,
    stop: AtomicBool,
    key: AtomicBool,
    /// Intervalo mínimo entre quadros capturados (µs), ajustado pelo controle de congestão.
    interval_us: AtomicU64,
    thumb: Mutex<Option<Thumb>>,
    stats: Mutex<Stats>,
    size: AtomicU32,
}

/// Captura + codificação.
pub struct Sharer {
    cap: Capture,
    sh: Arc<Shared>,
}

impl Sharer {
    /// `out` recebe cada quadro codificado e devolve o retorno da rede.
    pub fn start(source: Source, q: Quality, out: impl FnMut(Encoded) -> Feedback + Send + 'static) -> Result<Sharer> {
        let cam = source.is_camera();
        // câmera: prévia fluida (a pessoa se vê), pequena
        let (thumb_every, thumb_w) = if cam { (Duration::from_millis(66), 320) } else { (Duration::from_millis(500), 360) };
        let sh = Arc::new(Shared {
            slot: Mutex::new(None),
            cv: Condvar::new(),
            stop: AtomicBool::new(false),
            key: AtomicBool::new(true),
            interval_us: AtomicU64::new(1_000_000 / q.fps as u64),
            thumb: Mutex::new(None),
            stats: Mutex::new(Stats::default()),
            size: AtomicU32::new(0),
        });
        let sh2 = sh.clone();
        let mut last = Instant::now() - Duration::from_secs(1);
        let mut last_thumb = Instant::now() - Duration::from_secs(1);
        let mut rgb = Vec::new();
        let on_frame: FrameFn = Box::new(move |f: RawFrame<'_>| {
            let iv = Duration::from_micros(sh2.interval_us.load(Ordering::Relaxed));
            // 2 ms de folga: a fonte a 60 Hz não pode virar 30 → 20 fps
            if last.elapsed() + Duration::from_millis(2) < iv {
                return;
            }
            last = Instant::now();
            let (dw, dh) = convert::fit(f.width, f.height, q.height as usize);
            convert::downscale_rgb(&f, dw, dh, &mut rgb);
            let yuv = YUVBuffer::from_rgb8_source(RgbSliceU8::new(&rgb, (dw, dh)));
            if last_thumb.elapsed() > thumb_every {
                last_thumb = Instant::now();
                *sh2.thumb.lock() = Some(convert::thumb(&rgb, dw, dh, thumb_w));
            }
            sh2.size.store(((dw as u32) << 16) | dh as u32, Ordering::Relaxed);
            *sh2.slot.lock() = Some(yuv);
            sh2.cv.notify_one();
        });
        let cap = capture(source, q.fps, on_frame)?;
        let sh3 = sh.clone();
        thread::Builder::new().name("carillon-tela".into()).spawn(move || encode_loop(sh3, q, cam, out))?;
        Ok(Sharer { cap, sh })
    }

    pub fn request_key(&self) {
        self.sh.key.store(true, Ordering::Relaxed);
    }

    /// `request_key` que pode ir para outra thread.
    pub fn key_requester(&self) -> impl Fn() + Send + Sync + 'static {
        let sh = self.sh.clone();
        move || sh.key.store(true, Ordering::Relaxed)
    }

    pub fn stop(&self) {
        self.cap.stop();
        self.sh.stop.store(true, Ordering::Relaxed);
        self.sh.cv.notify_one();
    }

    pub fn ended(&self) -> bool {
        self.cap.ended()
    }

    pub fn thumbnail(&self) -> Option<Thumb> {
        self.sh.thumb.lock().take()
    }

    pub fn stats(&self) -> Stats {
        *self.sh.stats.lock()
    }
}

impl Drop for Sharer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn new_encoder(q: Quality, cam: bool, bitrate: u32, motion: bool) -> Result<Encoder> {
    let cfg = EncoderConfig::new()
        .bitrate(BitRate::from_bps(bitrate))
        .max_frame_rate(FrameRate::from_hz(q.fps as f32))
        // tela parada/texto: modo de tela (nítido). Jogo/vídeo (tudo mudando): modo de câmera
        // sem detector de cena — o de tela vira quase tudo quadro inteiro e, para caber na
        // taxa de bits, pula quase todos (jogo caía para 2–3 fps)
        .usage_type(if cam || motion { UsageType::CameraVideoRealTime } else { UsageType::ScreenContentRealTime })
        .rate_control_mode(RateControlMode::Bitrate)
        .complexity(Complexity::Low)
        .num_threads(2)
        .scene_change_detect(!motion)
        .skip_frames(true)
        .adaptive_quantization(false)
        .background_detection(false);
    Ok(Encoder::with_api_config(OpenH264API::from_source(), cfg)?)
}

fn encode_loop(sh: Arc<Shared>, q: Quality, cam: bool, mut out: impl FnMut(Encoded) -> Feedback) {
    let target_iv = 1_000_000 / q.fps as u64;
    let max_bitrate = if cam { q.camera_bitrate() } else { q.bitrate() };
    let mut bitrate = max_bitrate;
    // modo "movimento" (jogo, vídeo): decidido pela proporção de quadros que o codificador pula
    let mut motion = false;
    let mut motion_since = Instant::now();
    let (mut mwin, mut fed, mut made, mut made_bytes) = (Instant::now(), 0u32, 0u32, 0usize);
    let mut enc = match new_encoder(q, cam, bitrate, motion) {
        Ok(e) => e,
        Err(e) => {
            tracing::warn!("codificador H.264: {e:#}");
            return;
        }
    };
    let mut seq = 0u32;
    let mut last_key = Instant::now() - Duration::from_secs(60);
    let mut last_congest = Instant::now() - Duration::from_secs(60);
    let mut last_change = Instant::now();
    let mut congest_count = 0u32;
    let (mut win_start, mut win_frames, mut win_bytes) = (Instant::now(), 0u32, 0usize);
    let start = Instant::now();
    // última imagem: com a tela parada (o Windows não manda nada novo) ela é recodificada
    // quando alguém pede um quadro-chave, senão quem entra fica sem imagem para sempre
    let mut last_yuv: Option<YUVBuffer> = None;
    while !sh.stop.load(Ordering::Relaxed) {
        let fresh = {
            let mut slot = sh.slot.lock();
            if slot.is_none() {
                sh.cv.wait_for(&mut slot, Duration::from_millis(200));
            }
            slot.take()
        };
        let stale_key = fresh.is_none() && last_yuv.is_some() && sh.key.load(Ordering::Relaxed) && last_key.elapsed() > Duration::from_millis(500);
        if let Some(y) = fresh {
            last_yuv = Some(y);
        } else if !stale_key {
            continue;
        }
        let Some(yuv) = last_yuv.as_ref() else { continue };
        // quadro-chave pedido (no máximo 2 por segundo) ou a cada 10 s
        let want = sh.key.load(Ordering::Relaxed);
        if (want && last_key.elapsed() > Duration::from_millis(500)) || last_key.elapsed() > Duration::from_secs(10) {
            sh.key.store(false, Ordering::Relaxed);
            enc.force_intra_frame();
        }
        let ts = openh264::Timestamp::from_millis(start.elapsed().as_millis() as u64);
        let (w, h) = yuv.dimensions();
        let res = enc
            .encode_at(yuv, ts)
            .map(|bs| (bs.to_vec(), matches!(bs.frame_type(), FrameType::IDR | FrameType::I)));
        if !cam {
            fed += 1;
            if let Ok((d, _)) = &res
                && !d.is_empty()
            {
                made += 1;
                made_bytes += d.len();
            }
            if mwin.elapsed() > Duration::from_secs(if motion { 2 } else { 1 }) {
                let skip = fed >= 6 && (made as f32) < fed as f32 * 0.6;
                // calmo: quadros bem menores que o orçamento por quadro
                let budget = (bitrate / 8 / q.fps.max(1)) as usize;
                let calm = made > 0 && made_bytes / (made as usize) < budget / 5;
                let flip = if !motion { skip } else { calm && motion_since.elapsed() > Duration::from_secs(8) };
                if flip {
                    motion = !motion;
                    motion_since = Instant::now();
                    tracing::info!(motion, fed, made, "tela: modo do codificador");
                    if let Ok(e) = new_encoder(q, cam, bitrate, motion) {
                        enc = e;
                    }
                }
                (mwin, fed, made, made_bytes) = (Instant::now(), 0, 0, 0);
                if flip {
                    continue;
                }
            }
        }
        let (data, key) = match res {
            Ok(x) => x,
            Err(e) => {
                tracing::warn!("codificar quadro: {e:#}");
                continue;
            }
        };
        if data.is_empty() {
            continue;
        }
        if key {
            last_key = Instant::now();
        }
        seq = seq.wrapping_add(1);
        win_frames += 1;
        win_bytes += data.len();
        let fb = out(Encoded { seq, key, width: w as u16, height: h as u16, data });
        if fb.want_key {
            sh.key.store(true, Ordering::Relaxed);
        }
        // ---- controle de congestão: primeiro menos quadros, depois menos bits
        let iv = sh.interval_us.load(Ordering::Relaxed);
        if fb.congested {
            last_congest = Instant::now();
            congest_count += 1;
            sh.interval_us.store((iv * 13 / 10).min(200_000), Ordering::Relaxed); // até 5 fps
            if congest_count >= 4 && last_change.elapsed() > Duration::from_secs(2) && bitrate > 600_000 {
                bitrate = (bitrate * 7 / 10).max(600_000);
                last_change = Instant::now();
                congest_count = 0;
                if let Ok(e) = new_encoder(q, cam, bitrate, motion) {
                    enc = e;
                }
            }
        } else if last_congest.elapsed() > Duration::from_secs(2) {
            congest_count = 0;
            if iv > target_iv {
                sh.interval_us.store((iv * 9 / 10).max(target_iv), Ordering::Relaxed);
            } else if bitrate < max_bitrate && last_change.elapsed() > Duration::from_secs(6) {
                bitrate = (bitrate * 5 / 4).min(max_bitrate);
                last_change = Instant::now();
                if let Ok(e) = new_encoder(q, cam, bitrate, motion) {
                    enc = e;
                }
            }
        }
        let el = win_start.elapsed();
        if el > Duration::from_secs(1) {
            *sh.stats.lock() = Stats {
                width: w as u32,
                height: h as u32,
                fps: win_frames as f32 / el.as_secs_f32(),
                kbps: (win_bytes as f32 * 8.0 / el.as_secs_f32() / 1000.0) as u32,
            };
            (win_start, win_frames, win_bytes) = (Instant::now(), 0, 0);
        }
    }
}

/// Imagem decodificada.
#[derive(Debug, Clone)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// Número do quadro decodificado (para saber se mudou).
    pub n: u64,
}

struct ViewShared {
    latest: Mutex<Option<Picture>>,
    need_key: AtomicBool,
    decoded: AtomicU64,
    fps: Mutex<f32>,
}

/// Decodificador de uma transmissão.
pub struct Viewer {
    tx: mpsc::Sender<Vec<u8>>,
    sh: Arc<ViewShared>,
}

impl Default for Viewer {
    fn default() -> Self {
        Self::new()
    }
}

impl Viewer {
    pub fn new() -> Viewer {
        let (tx, rx) = mpsc::channel::<Vec<u8>>();
        let sh = Arc::new(ViewShared { latest: Mutex::new(None), need_key: AtomicBool::new(false), decoded: AtomicU64::new(0), fps: Mutex::new(0.0) });
        let sh2 = sh.clone();
        thread::Builder::new()
            .name("carillon-tela-ver".into())
            .spawn(move || {
                let mut dec = match Decoder::new() {
                    Ok(d) => d,
                    Err(e) => {
                        tracing::warn!("decodificador H.264: {e:#}");
                        return;
                    }
                };
                let mut rgba = Vec::new();
                let (mut win, mut frames) = (Instant::now(), 0u32);
                while let Ok(first) = rx.recv() {
                    let mut pending = vec![first];
                    pending.extend(rx.try_iter());
                    let last = pending.len() - 1;
                    for (i, data) in pending.into_iter().enumerate() {
                        match dec.decode(&data) {
                            Ok(Some(yuv)) => {
                                frames += 1;
                                let n = sh2.decoded.fetch_add(1, Ordering::Relaxed) + 1;
                                // só converte o último da leva (os outros só alimentam o decodificador)
                                if i == last {
                                    let (w, h) = yuv.dimensions();
                                    rgba.resize(w * h * 4, 0);
                                    yuv.write_rgba8(&mut rgba);
                                    *sh2.latest.lock() = Some(Picture { width: w as u32, height: h as u32, rgba: rgba.clone(), n });
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                tracing::debug!("decodificar: {e:#}");
                                sh2.need_key.store(true, Ordering::Relaxed);
                            }
                        }
                    }
                    if win.elapsed() > Duration::from_secs(1) {
                        *sh2.fps.lock() = frames as f32 / win.elapsed().as_secs_f32();
                        (win, frames) = (Instant::now(), 0);
                    }
                }
            })
            .expect("thread");
        Viewer { tx, sh }
    }

    /// Quadro H.264 recebido (em ordem).
    pub fn push(&self, data: Vec<u8>) {
        let _ = self.tx.send(data);
    }

    /// Imagem nova desde a última chamada.
    pub fn take(&self) -> Option<Picture> {
        self.sh.latest.lock().take()
    }

    /// O decodificador se perdeu: peça um quadro-chave.
    pub fn take_need_key(&self) -> bool {
        self.sh.need_key.swap(false, Ordering::Relaxed)
    }

    pub fn decoded(&self) -> u64 {
        self.sh.decoded.load(Ordering::Relaxed)
    }

    pub fn fps(&self) -> f32 {
        *self.sh.fps.lock()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn padrao_de_teste_passa_pelo_h264() {
        let viewer = Arc::new(Mutex::new(Viewer::new()));
        let v2 = viewer.clone();
        let got = Arc::new(Mutex::new(Vec::<(u32, bool, usize)>::new()));
        let g2 = got.clone();
        let s = Sharer::start(Source::TestPattern { width: 1280, height: 720 }, Quality { height: 720, fps: 30 }, move |e| {
            g2.lock().push((e.seq, e.key, e.data.len()));
            v2.lock().push(e.data);
            Feedback::default()
        })
        .unwrap();
        thread::sleep(Duration::from_millis(1500));
        let st = s.stats();
        s.stop();
        thread::sleep(Duration::from_millis(200));
        let got = got.lock().clone();
        assert!(got.len() >= 30, "quadros: {}", got.len());
        assert!(got[0].1, "o primeiro é chave");
        assert!(got.iter().skip(1).filter(|x| x.1).count() <= 1);
        assert_eq!((st.width, st.height), (1280, 720));
        let v = viewer.lock();
        assert!(v.decoded() >= 25, "decodificou {}", v.decoded());
        let p = v.take().unwrap();
        assert_eq!((p.width, p.height), (1280, 720));
        // pixel de fundo (canto): roxo/azulado do degradê, não preto
        let px = &p.rgba[(10 * 1280 + 10) * 4..(10 * 1280 + 10) * 4 + 4];
        assert!(px[0] > 30 && px[2] > 30, "pixel {px:?}");
        assert!(s.thumbnail().is_some());
        assert!(s.thumbnail().is_none(), "só entrega miniatura nova");
    }

    /// Jogo (tela inteira mudando a cada quadro): o fps não pode despencar.
    #[test]
    fn jogo_mantem_o_fps() {
        let got = Arc::new(Mutex::new(Vec::<(Instant, bool, usize)>::new()));
        let g2 = got.clone();
        let s = Sharer::start(Source::TestGame { width: 1920, height: 1080 }, Quality { height: 1080, fps: 30 }, move |e| {
            g2.lock().push((Instant::now(), e.key, e.data.len()));
            Feedback::default()
        })
        .unwrap();
        // depois de detectar o movimento: quantos dos quadros gerados saíram codificados?
        // (proporção, não fps: com a máquina ocupada o "jogo" gera menos quadros)
        thread::sleep(Duration::from_secs(3));
        let (fed0, out0) = (GAME_FRAMES.load(Ordering::Relaxed), got.lock().len());
        thread::sleep(Duration::from_secs(3));
        let (fed1, out1) = (GAME_FRAMES.load(Ordering::Relaxed), got.lock().len());
        s.stop();
        // o codificador pega no máximo 30 dos 60 por segundo
        let wanted = ((fed1 - fed0) as f32).min(90.0);
        let ratio = (out1 - out0) as f32 / wanted.max(1.0);
        eprintln!("gerados {} codificados {} (proporção {ratio:.2})", fed1 - fed0, out1 - out0);
        assert!(ratio > 0.5, "o codificador está pulando quase tudo: {ratio:.2}");
        let got = got.lock().clone();
        let t0 = got.first().unwrap().0;
        let mut per_s = [0u32; 6];
        for (t, _, _) in &got {
            let i = t.duration_since(t0).as_secs() as usize;
            if i < 6 {
                per_s[i] += 1;
            }
        }
        let kb: usize = got.iter().map(|g| g.2).sum::<usize>() / 1024;
        eprintln!("quadros por segundo: {per_s:?}; {} KB no total; chaves {}", kb, got.iter().filter(|g| g.1).count());

    }

    /// Tela parada (o Windows não manda imagem nova): quem entra depois pede um quadro-chave
    /// e tem que recebê-lo mesmo assim.
    #[test]
    fn tela_parada_ainda_manda_quadro_chave() {
        let got = Arc::new(Mutex::new(Vec::<(Instant, bool)>::new()));
        let g2 = got.clone();
        let s = Sharer::start(Source::TestStatic { width: 1280, height: 720 }, Quality { height: 720, fps: 30 }, move |e| {
            g2.lock().push((Instant::now(), e.key));
            Feedback::default()
        })
        .unwrap();
        thread::sleep(Duration::from_millis(1500));
        assert_eq!(got.lock().len(), 1, "só a primeira imagem");
        let asked = Instant::now();
        s.request_key();
        thread::sleep(Duration::from_millis(1000));
        s.stop();
        let got = got.lock().clone();
        assert!(got.iter().any(|(t, k)| *k && *t > asked), "pediu um quadro-chave com a tela parada e não veio ({} quadros)", got.len());
    }

    #[test]
    fn reduz_4k_para_1080p() {
        let got = Arc::new(Mutex::new(None));
        let g2 = got.clone();
        let s = Sharer::start(Source::TestPattern { width: 3840, height: 2160 }, Quality { height: 1080, fps: 30 }, move |e| {
            *g2.lock() = Some((e.width, e.height));
            Feedback::default()
        })
        .unwrap();
        thread::sleep(Duration::from_millis(900));
        s.stop();
        assert_eq!(*got.lock(), Some((1920, 1080)));
    }

    #[test]
    fn congestao_baixa_os_quadros() {
        let n = Arc::new(AtomicU32::new(0));
        let n2 = n.clone();
        let s = Sharer::start(Source::TestPattern { width: 640, height: 360 }, Quality { height: 720, fps: 30 }, move |_| {
            n2.fetch_add(1, Ordering::Relaxed);
            Feedback { want_key: false, congested: true }
        })
        .unwrap();
        thread::sleep(Duration::from_millis(2000));
        s.stop();
        let n = n.load(Ordering::Relaxed);
        assert!(n < 30, "com a rede entupida manda bem menos que 60 quadros em 2 s ({n})");
    }
}
