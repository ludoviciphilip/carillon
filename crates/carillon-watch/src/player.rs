//! Player sincronizável: baixa o vídeo do YouTube por segmentos (DASH), decodifica H.264
//! e Opus e entrega imagem + som no ritmo de um relógio que a sala controla.

use std::{
    collections::{BinaryHeap, VecDeque},
    ops::RangeInclusive,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, anyhow};
use openh264::formats::YUVSource;
use parking_lot::Mutex;

use crate::{fmp4, webm};

/// Runtime e cliente que vivem enquanto o app viver (conexões HTTP reaproveitadas).
fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("carillon-assistir").enable_all().build().expect("runtime")
    })
}

static STORAGE: OnceLock<PathBuf> = OnceLock::new();

/// Pasta para o cache do cliente do YouTube (chamar uma vez, cedo).
pub fn init(dir: PathBuf) {
    let _ = STORAGE.set(dir);
}

pub(crate) fn storage() -> Option<PathBuf> {
    STORAGE.get().cloned()
}

/// HTTP compartilhado. O User-Agent é o do cliente que gerou as URLs (o YouTube confere).
pub(crate) fn http() -> &'static reqwest::Client {
    static C: OnceLock<reqwest::Client> = OnceLock::new();
    C.get_or_init(|| {
        reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(10))
            .user_agent(crate::innertube::PLAY_UA)
            .build()
            .expect("http")
    })
}

/// Roda no runtime fixo e espera (de qualquer thread fora do tokio).
pub fn block<F: std::future::Future + Send + 'static>(f: F) -> F::Output
where
    F::Output: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    rt().spawn(async move {
        let _ = tx.send(f.await);
    });
    rx.recv().expect("runtime do player parou")
}

/// Extrai o ID de um link do YouTube (ou aceita o próprio ID).
pub fn parse_id(s: &str) -> Option<String> {
    let s = s.trim();
    let ok = |id: &str| id.len() == 11 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok(s) {
        return Some(s.to_string());
    }
    let rest = s.split_once("://").map(|x| x.1).unwrap_or(s);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.trim_start_matches("www.").trim_start_matches("m.").trim_start_matches("music.");
    let cand = match host {
        "youtu.be" => path.split(['?', '&', '#', '/']).next().map(str::to_string),
        "youtube.com" | "youtube-nocookie.com" => {
            if let Some(q) = path.strip_prefix("watch").and_then(|p| p.split_once('?')).map(|x| x.1) {
                q.split('&').find_map(|kv| kv.strip_prefix("v=")).map(|v| v.split('#').next().unwrap_or(v).to_string())
            } else {
                ["shorts/", "embed/", "live/", "v/"]
                    .iter()
                    .find_map(|p| path.strip_prefix(p))
                    .and_then(|p| p.split(['?', '&', '#', '/']).next())
                    .map(str::to_string)
            }
        }
        _ => None,
    }?;
    ok(&cand).then_some(cand)
}

#[derive(Debug, Clone)]
pub struct Track {
    pub url: String,
    pub init: RangeInclusive<u64>,
    pub index: RangeInclusive<u64>,
    pub size: u64,
}

/// Vídeo pronto para tocar.
#[derive(Debug, Clone)]
pub struct Resolved {
    pub id: String,
    pub title: String,
    pub channel: String,
    pub duration_ms: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u8,
    /// None = só áudio (música).
    pub video: Option<Track>,
    pub audio: Track,
}

/// Procura o vídeo e escolhe as faixas (H.264 até `max_h`, Opus de melhor qualidade).
/// `max_h == 0` = só o áudio (música).
pub fn resolve(id: &str, max_h: u32) -> Result<Resolved> {
    let id = id.to_string();
    block(async move {
        let p = crate::innertube::player(&id).await?;
        let mut vids: Vec<_> = p.formats.iter().filter(|v| v.is_h264() && v.height <= max_h && v.init.is_some() && v.index.is_some()).collect();
        // maior resolução; na mesma resolução prefere até 30 fps (60 fps em 1080p pesa)
        vids.sort_by_key(|v| (v.height, v.fps <= 30, v.bitrate));
        let v = if max_h == 0 { None } else { Some(*vids.last().context("este vídeo não tem uma versão em H.264 que o Carillon consiga tocar")?) };
        let mut auds: Vec<_> = p.formats.iter().filter(|a| a.is_opus() && a.init.is_some() && a.index.is_some()).collect();
        auds.sort_by_key(|a| a.bitrate);
        let a = auds.last().context("este vídeo não tem áudio Opus")?;
        let r = |x: &Option<(u64, u64)>| {
            let (s, e) = x.unwrap();
            s..=e
        };
        Ok(Resolved {
            id: id.clone(),
            title: p.title.clone(),
            channel: p.author.clone(),
            duration_ms: p.duration_ms,
            width: v.map_or(0, |v| v.width),
            height: v.map_or(0, |v| v.height),
            fps: v.map_or(0, |v| v.fps),
            video: v.map(|v| Track { url: v.url.clone(), init: r(&v.init), index: r(&v.index), size: v.size }),
            audio: Track { url: a.url.clone(), init: r(&a.init), index: r(&a.index), size: a.size },
        })
    })
}

async fn fetch(url: &str, r: RangeInclusive<u64>) -> Result<Vec<u8>> {
    let mut last = None;
    for attempt in 0..3 {
        let res = http().get(url).header("Range", format!("bytes={}-{}", r.start(), r.end())).send().await;
        match res {
            Ok(resp) if resp.status().is_success() => match resp.bytes().await {
                Ok(b) => return Ok(b.to_vec()),
                Err(e) => last = Some(anyhow!("{e}")),
            },
            Ok(resp) => {
                let client = url.split(['?', '&']).find(|p| p.starts_with("c=")).unwrap_or("c=?");
                let itag = url.split(['?', '&']).find(|p| p.starts_with("itag=")).unwrap_or("itag=?");
                tracing::debug!("assistir: HTTP {} em {client} {itag} bytes={}-{}", resp.status(), r.start(), r.end());
                last = Some(anyhow!("HTTP {}", resp.status()))
            }
            Err(e) => last = Some(anyhow!("{e}")),
        }
        tokio::time::sleep(Duration::from_millis(300 * (attempt + 1))).await;
    }
    Err(last.unwrap_or_else(|| anyhow!("falha ao baixar")))
}

/// Imagem pronta (RGBA).
#[derive(Clone)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    pub pts_ms: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Loading,
    Playing,
    Paused,
    Buffering,
    Ended,
}

#[derive(Clone, Copy)]
struct Clock {
    playing: bool,
    pos: i64,
    at: Instant,
}

impl Clock {
    fn now(&self) -> i64 {
        if self.playing { self.pos + self.at.elapsed().as_millis() as i64 } else { self.pos }
    }
}

/// Som do vídeo: recebe PCM 48 kHz mono; `true` no segundo argumento = descarte o que
/// estava na fila (pulo/pausa).
pub type AudioOut = Box<dyn FnMut(&[f32], bool) + Send>;

/// Quanto do som fica adiantado na fila do mixer.
const AUDIO_LEAD_MS: i64 = 120;
/// O som sai ~60 ms depois de entrar no mixer (buffer da placa): a imagem espera.
const AV_DELAY_MS: i64 = 60;
const AHEAD_MS: u64 = 25_000;

struct Shared {
    clock: Mutex<Clock>,
    /// Muda a cada pulo: tudo que estava na fila é jogado fora.
    generation: AtomicU64,
    video: Mutex<VecDeque<(u64, fmp4::Sample)>>,
    audio: Mutex<VecDeque<(u64, i64, Vec<f32>)>>,
    frames: Mutex<VecDeque<(u64, Frame)>>,
    latest: Mutex<Option<Frame>>,
    stop: AtomicBool,
    status: Mutex<Status>,
    error: Mutex<Option<String>>,
    video_done: AtomicBool,
    duration: i64,
    audio_only: bool,
}

pub struct Player {
    sh: Arc<Shared>,
    pub media: Resolved,
}

impl Player {
    /// Começa a tocar `media` a partir de `pos_ms` (pausado se `!playing`).
    pub fn open(media: Resolved, pos_ms: u64, playing: bool, audio: AudioOut) -> Player {
        let sh = Arc::new(Shared {
            clock: Mutex::new(Clock { playing, pos: pos_ms as i64, at: Instant::now() }),
            generation: AtomicU64::new(1),
            video: Mutex::new(VecDeque::new()),
            audio: Mutex::new(VecDeque::new()),
            frames: Mutex::new(VecDeque::new()),
            latest: Mutex::new(None),
            stop: AtomicBool::new(false),
            status: Mutex::new(Status::Loading),
            error: Mutex::new(None),
            video_done: AtomicBool::new(false),
            duration: media.duration_ms as i64,
            audio_only: media.video.is_none(),
        });
        let (s1, s2, s3) = (sh.clone(), sh.clone(), sh.clone());
        let m = media.clone();
        rt().spawn(async move {
            if let Err(e) = fetcher(s1.clone(), m).await {
                tracing::warn!("assistir: {e:#}");
                *s1.error.lock() = Some(format!("{e:#}"));
            }
        });
        let _ = thread::Builder::new().name("carillon-assistir-video".into()).spawn(move || decoder(s2));
        let _ = thread::Builder::new().name("carillon-assistir-relogio".into()).spawn(move || playback(s3, audio));
        Player { sh, media }
    }

    /// Estado vindo da sala. Pula se a diferença passar de ~0,7 s.
    pub fn set(&self, playing: bool, pos_ms: u64) {
        let mut c = self.sh.clock.lock();
        let cur = c.now();
        let jump = (cur - pos_ms as i64).abs() > 700;
        *c = Clock { playing, pos: if jump || !playing { pos_ms as i64 } else { cur }, at: Instant::now() };
        drop(c);
        if jump {
            self.sh.generation.fetch_add(1, Ordering::SeqCst);
        }
    }

    pub fn position(&self) -> u64 {
        self.sh.clock.lock().now().clamp(0, self.sh.duration) as u64
    }

    pub fn playing(&self) -> bool {
        self.sh.clock.lock().playing
    }

    pub fn status(&self) -> Status {
        *self.sh.status.lock()
    }

    pub fn error(&self) -> Option<String> {
        self.sh.error.lock().clone()
    }

    /// Imagem nova desde a última chamada.
    pub fn take_frame(&self) -> Option<Frame> {
        self.sh.latest.lock().take()
    }

    pub fn stop(&self) {
        self.sh.stop.store(true, Ordering::Relaxed);
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop();
    }
}

fn seg_at(segs: &[fmp4::Seg], t: u64) -> usize {
    segs.iter().rposition(|s| s.start_ms <= t).unwrap_or(0)
}

/// Baixa segmentos à frente do relógio (vídeo e áudio) e demuxa.
async fn fetcher(sh: Arc<Shared>, m: Resolved) -> Result<()> {
    let (a_init_b, a_idx_b) = tokio::try_join!(fetch(&m.audio.url, m.audio.init.clone()), fetch(&m.audio.url, m.audio.index.clone()))?;
    let ainit = webm::parse_init(&a_init_b)?;
    let asegs = webm::parse_cues(&a_idx_b, &ainit, m.audio.size.max(m.audio.index.end() + 1))?;
    // vídeo (se houver)
    let (vurl, vinit, vsegs) = match &m.video {
        Some(v) => {
            let (i, x) = tokio::try_join!(fetch(&v.url, v.init.clone()), fetch(&v.url, v.index.clone()))?;
            (v.url.clone(), Some(fmp4::parse_init(&i)?), fmp4::parse_sidx(&x, v.index.end() + 1)?)
        }
        None => (String::new(), None, Vec::new()),
    };
    anyhow::ensure!((m.video.is_none() || !vsegs.is_empty()) && !asegs.is_empty(), "índice do vídeo vazio");
    let mut generation = 0;
    let (mut vi, mut ai) = (0usize, 0usize);
    let mut adec = opus1::OpusDecoder::new(opus1::SampleRate::Hz48000, opus1::Channels::Mono)?;
    let mut pcm = vec![0f32; 5760];
    while !sh.stop.load(Ordering::Relaxed) {
        let g = sh.generation.load(Ordering::SeqCst);
        let now = sh.clock.lock().now().max(0) as u64;
        if g != generation {
            generation = g;
            vi = seg_at(&vsegs, now);
            ai = seg_at(&asegs, now);
            sh.video.lock().clear();
            sh.audio.lock().clear();
            sh.video_done.store(false, Ordering::Relaxed);
            adec = opus1::OpusDecoder::new(opus1::SampleRate::Hz48000, opus1::Channels::Mono)?;
        }
        let want = now + AHEAD_MS;
        let vnext = vsegs.get(vi).map(|s| s.start_ms);
        let anext = asegs.get(ai).map(|s| s.start_ms);
        // o que estiver mais atrasado primeiro
        let pick_video = match (vnext, anext) {
            (Some(v), Some(a)) => v <= a,
            (Some(_), None) => true,
            _ => false,
        };
        let next = if pick_video { vnext } else { anext };
        match next {
            Some(t) if t <= want => {}
            _ => {
                if vnext.is_none() {
                    sh.video_done.store(true, Ordering::Relaxed);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
                continue;
            }
        }
        if pick_video {
            let s = vsegs[vi];
            let b = fetch(&vurl, s.offset..=s.offset + s.size as u64 - 1).await?;
            let samples = fmp4::parse_segment(&b, vinit.as_ref().context("sem vídeo")?)?;
            if sh.generation.load(Ordering::SeqCst) == generation {
                sh.video.lock().extend(samples.into_iter().map(|x| (generation, x)));
                vi += 1;
            }
        } else {
            let s = asegs[ai];
            let b = fetch(&m.audio.url, s.offset..=s.offset + s.size as u64 - 1).await?;
            let packets = webm::parse_clusters(&b, &ainit)?;
            let mut out = Vec::with_capacity(packets.len());
            for p in packets {
                let n = adec.decode(&p.data, 5760, &mut pcm).unwrap_or(0);
                out.push((generation, p.pts_ms, pcm[..n].to_vec()));
            }
            if sh.generation.load(Ordering::SeqCst) == generation {
                sh.audio.lock().extend(out);
                ai += 1;
            }
        }
    }
    Ok(())
}

/// Decodifica o vídeo (na ordem de decodificação) e guarda as imagens já na ordem de
/// apresentação (o OpenH264 reordena os B-frames).
fn decoder(sh: Arc<Shared>) {
    let new_dec = || {
        openh264::decoder::Decoder::with_api_config(
            openh264::OpenH264API::from_source(),
            openh264::decoder::DecoderConfig::new().flush_after_decode(openh264::decoder::Flush::NoFlush),
        )
    };
    let Ok(mut dec) = new_dec() else { return };
    let mut generation = 0;
    let mut pending: BinaryHeap<std::cmp::Reverse<i64>> = BinaryHeap::new();
    while !sh.stop.load(Ordering::Relaxed) {
        if sh.frames.lock().len() >= 4 {
            thread::sleep(Duration::from_millis(5));
            continue;
        }
        let Some((g, s)) = sh.video.lock().pop_front() else {
            thread::sleep(Duration::from_millis(5));
            continue;
        };
        if g != generation {
            generation = g;
            pending.clear();
            sh.frames.lock().clear();
            if let Ok(d) = new_dec() {
                dec = d;
            }
        }
        if g != sh.generation.load(Ordering::SeqCst) {
            continue;
        }
        pending.push(std::cmp::Reverse(s.pts_ms));
        let r = dec.decode(&s.data);
        if let Ok(Some(yuv)) = r {
            let pts = pending.pop().map(|x| x.0).unwrap_or(s.pts_ms);
            // já passou (pulo, atraso): nem converte
            let now = sh.clock.lock().now() - AV_DELAY_MS;
            if pts + 40 < now {
                continue;
            }
            let (w, h) = yuv.dimensions();
            let mut rgba = vec![0u8; w * h * 4];
            yuv.write_rgba8(&mut rgba);
            sh.frames.lock().push_back((g, Frame { width: w as u32, height: h as u32, rgba, pts_ms: pts }));
        } else if let Err(e) = r {
            tracing::debug!("assistir: decodificar: {e}");
        }
    }
}

/// Relógio: solta o som um pouco adiantado e a imagem na hora certa.
fn playback(sh: Arc<Shared>, mut audio: AudioOut) {
    let mut generation = 0;
    let mut written: i64 = -1; // até onde o som já foi entregue (ms do vídeo)
    let mut was_playing = false;
    let mut last_frame = Instant::now();
    while !sh.stop.load(Ordering::Relaxed) {
        thread::sleep(Duration::from_millis(10));
        let g = sh.generation.load(Ordering::SeqCst);
        let c = *sh.clock.lock();
        let now = c.now();
        if g != generation || c.playing != was_playing {
            if g != generation {
                generation = g;
                *sh.latest.lock() = None;
            }
            was_playing = c.playing;
            written = now;
            audio(&[], true);
        }
        if now >= sh.duration {
            *sh.status.lock() = Status::Ended;
            continue;
        }
        // ---- som
        if c.playing {
            let until = now + AUDIO_LEAD_MS;
            let mut q = sh.audio.lock();
            loop {
                let Some((pg, pts, len)) = q.front().map(|x| (x.0, x.1, x.2.len())) else { break };
                if pg != g {
                    q.pop_front();
                    continue;
                }
                let dur = len as i64 * 1000 / 48_000;
                if pts + dur <= written {
                    q.pop_front(); // velho
                    continue;
                }
                if pts > until {
                    break;
                }
                let (_, pts, s) = q.pop_front().unwrap();
                // corta o começo se parte já passou
                let skip = ((written - pts).max(0) * 48) as usize;
                if skip < s.len() {
                    audio(&s[skip..], false);
                }
                written = pts + dur;
            }
        }
        // ---- imagem
        let show_at = now - AV_DELAY_MS;
        let mut best = None;
        {
            let mut f = sh.frames.lock();
            f.retain(|(fg, _)| *fg == g);
            while f.front().is_some_and(|(_, fr)| fr.pts_ms <= show_at) {
                best = f.pop_front().map(|x| x.1);
            }
            // pausado depois de um pulo: mostra a primeira imagem disponível
            if best.is_none() && !c.playing && sh.latest.lock().is_none() && last_frame.elapsed() > Duration::from_millis(50) {
                if let Some(x) = f.pop_front() {
                    best = Some(x.1);
                }
            }
        }
        if let Some(fr) = best {
            last_frame = Instant::now();
            *sh.latest.lock() = Some(fr);
        }
        let starving = if sh.audio_only {
            c.playing && written < now - 300
        } else {
            c.playing && last_frame.elapsed() > Duration::from_millis(700) && !sh.video_done.load(Ordering::Relaxed)
        };
        *sh.status.lock() = match (c.playing, starving) {
            (false, _) => Status::Paused,
            (true, true) => {
                if written <= 0 && last_frame.elapsed() < Duration::from_secs(30) { Status::Loading } else { Status::Buffering }
            }
            (true, false) => Status::Playing,
        };
    }
    audio(&[], true);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_do_youtube() {
        for (s, want) in [
            ("https://www.youtube.com/watch?v=dQw4w9WgXcQ", Some("dQw4w9WgXcQ")),
            ("https://youtube.com/watch?feature=share&v=dQw4w9WgXcQ&t=42", Some("dQw4w9WgXcQ")),
            ("https://youtu.be/dQw4w9WgXcQ?si=abc", Some("dQw4w9WgXcQ")),
            ("https://m.youtube.com/shorts/dQw4w9WgXcQ", Some("dQw4w9WgXcQ")),
            ("https://music.youtube.com/watch?v=dQw4w9WgXcQ&list=x", Some("dQw4w9WgXcQ")),
            ("youtube.com/embed/dQw4w9WgXcQ", Some("dQw4w9WgXcQ")),
            ("dQw4w9WgXcQ", Some("dQw4w9WgXcQ")),
            ("https://vimeo.com/123", None),
            ("oi tudo bem", None),
        ] {
            assert_eq!(parse_id(s).as_deref(), want, "{s}");
        }
    }
}
