//! Celular como microfone, alto-falante e câmera, pela rede local.
//!
//! O Carillon abre um servidor HTTPS só na rede local (o navegador do celular só libera
//! microfone e câmera em página segura). O certificado é gerado aqui e guardado: o
//! celular avisa "conexão não é particular" uma vez e depois lembra. O endereço vai num
//! QR com um código secreto (sem ele, nada feito).
//!
//! A página (embutida no programa) manda microfone em PCM e câmera em JPEG por um
//! WebSocket e toca o que o Carillon manda para o "alto-falante". Do lado de cá, tudo
//! vira dispositivo virtual: aparece nas listas de microfones, saídas e câmeras.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket},
    path::{Path, PathBuf},
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

use anyhow::{Context, Result};
use axum::{
    Router,
    extract::{
        Query, State,
        ws::{Message, WebSocket, WebSocketUpgrade},
    },
    http::header,
    response::{Html, IntoResponse, Response},
    routing::get,
};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

pub const MIC: &str = "Celular (microfone)";
pub const SPEAKER: &str = "Celular (alto-falante)";
pub const CAMERA: &str = "Celular (câmera)";

const PAGE: &str = include_str!("page.html");
const WORKLET: &str = include_str!("worklet.js");

fn rt() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread().worker_threads(2).thread_name("carillon-celular").enable_all().build().expect("runtime")
    })
}

/// O que o celular conectado está oferecendo.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Status {
    /// Nome do aparelho (do navegador), se houver um conectado.
    pub device: Option<String>,
    pub mic: bool,
    pub speaker: bool,
    pub camera: bool,
}

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    port: u16,
    token: String,
    /// IPs que o certificado cobre.
    ips: Vec<String>,
}

struct Inner {
    token: Mutex<String>,
    status: Mutex<Status>,
    /// Conexão atual (uma por vez: a nova derruba a antiga).
    conn: Mutex<u64>,
    mic: Arc<carillon_voice::virt::VirtualInput>,
    speaker: Arc<carillon_voice::virt::VirtualOutput>,
    camera: Arc<carillon_screen::camera::VirtualCamera>,
    changed: Box<dyn Fn() + Send + Sync>,
}

pub struct PhoneServer {
    inner: Arc<Inner>,
    handle: axum_server::Handle<SocketAddr>,
    port: u16,
    dir: PathBuf,
    stopped: AtomicBool,
}

/// IP desta máquina na rede local (a interface da rota padrão).
pub fn lan_ip() -> Option<Ipv4Addr> {
    let s = UdpSocket::bind(("0.0.0.0", 0)).ok()?;
    s.connect(("192.0.2.1", 9)).ok()?; // não manda nada: só escolhe a rota
    match s.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_loopback() && !ip.is_unspecified() => Some(ip),
        _ => None,
    }
}

fn new_token() -> String {
    use rand::Rng;
    let mut r = rand::rng();
    let alphabet = b"abcdefghijkmnopqrstuvwxyzABCDEFGHJKLMNPQRSTUVWXYZ23456789";
    (0..22).map(|_| alphabet[r.random_range(0..alphabet.len())] as char).collect()
}

impl PhoneServer {
    /// Liga o servidor. `changed` é chamado quando o celular conecta/desconecta ou muda
    /// o que oferece.
    pub fn start(dir: &Path, changed: impl Fn() + Send + Sync + 'static) -> Result<PhoneServer> {
        let _ = rustls::crypto::ring::default_provider().install_default();
        std::fs::create_dir_all(dir)?;
        let cfg_path = dir.join("celular.json");
        let mut saved: Saved = std::fs::read(&cfg_path).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default();
        if saved.token.is_empty() {
            saved.token = new_token();
        }
        let ip = lan_ip().map(|i| i.to_string());
        let (cert_p, key_p) = (dir.join("celular-cert.pem"), dir.join("celular-key.pem"));
        // certificado novo só se mudou o IP (o celular teria de aceitar de novo)
        let need_cert = !cert_p.exists() || !key_p.exists() || ip.as_ref().is_some_and(|i| !saved.ips.contains(i));
        if need_cert {
            let mut names = vec!["carillon.local".to_string(), "localhost".to_string()];
            if let Some(i) = &ip {
                saved.ips.push(i.clone());
                saved.ips.sort();
                saved.ips.dedup();
            }
            names.extend(saved.ips.iter().cloned());
            let ck = rcgen::generate_simple_self_signed(names)?;
            std::fs::write(&cert_p, ck.cert.pem())?;
            std::fs::write(&key_p, ck.signing_key.serialize_pem())?;
        }
        let (cert, key) = (std::fs::read(&cert_p)?, std::fs::read(&key_p)?);
        let inner = Arc::new(Inner {
            token: Mutex::new(saved.token.clone()),
            status: Mutex::new(Status::default()),
            conn: Mutex::new(0),
            mic: carillon_voice::virt::register_input(MIC),
            speaker: carillon_voice::virt::register_output(SPEAKER),
            camera: carillon_screen::camera::register_virtual(CAMERA),
            changed: Box::new(changed),
        });
        let handle = axum_server::Handle::new();
        let app = Router::new().route("/", get(page)).route("/worklet.js", get(worklet)).route("/ws", get(ws)).with_state(inner.clone());
        let want_port = saved.port;
        let h2 = handle.clone();
        let port = rt().block_on(async move {
            let tls = axum_server::tls_rustls::RustlsConfig::from_pem(cert, key).await?;
            // tenta a porta de antes (o celular guarda o endereço); se ocupada, outra
            let l = match std::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], want_port))) {
                Ok(l) => l,
                Err(e) => {
                    tracing::debug!("porta {want_port}: {e}");
                    std::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], 0))).context("sem porta livre")?
                }
            };
            l.set_nonblocking(true)?;
            let port = l.local_addr()?.port();
            let server = axum_server::from_tcp_rustls(l, tls)?.handle(h2);
            tokio::spawn(async move {
                if let Err(e) = server.serve(app.into_make_service()).await {
                    tracing::warn!("servidor do celular: {e}");
                }
            });
            anyhow::Ok(port)
        })?;
        saved.port = port;
        let _ = std::fs::write(&cfg_path, serde_json::to_vec_pretty(&saved)?);
        tracing::info!("celular: servidor em https://{}:{port}", ip.as_deref().unwrap_or("?"));
        Ok(PhoneServer { inner, handle, port, dir: dir.to_path_buf(), stopped: AtomicBool::new(false) })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn token(&self) -> String {
        self.inner.token.lock().clone()
    }

    /// Endereço para o QR (None = sem rede local).
    pub fn url(&self) -> Option<String> {
        let ip = lan_ip()?;
        Some(format!("https://{ip}:{}/#{}", self.port, self.inner.token.lock()))
    }

    pub fn status(&self) -> Status {
        self.inner.status.lock().clone()
    }

    /// Troca o código (o celular antigo perde o acesso) e derruba a conexão atual.
    pub fn new_code(&self) {
        let t = new_token();
        *self.inner.token.lock() = t.clone();
        *self.inner.conn.lock() += 1;
        let p = self.dir.join("celular.json");
        if let Some(mut s) = std::fs::read(&p).ok().and_then(|b| serde_json::from_slice::<Saved>(&b).ok()) {
            s.token = t;
            let _ = std::fs::write(&p, serde_json::to_vec_pretty(&s).unwrap_or_default());
        }
    }

    /// Derruba o celular conectado (ele reconecta se a página continuar aberta).
    pub fn kick(&self) {
        *self.inner.conn.lock() += 1;
    }

    pub fn stop(&self) {
        if self.stopped.swap(true, Ordering::Relaxed) {
            return;
        }
        *self.inner.conn.lock() += 1;
        self.handle.shutdown();
        carillon_voice::virt::unregister(MIC);
        carillon_voice::virt::unregister(SPEAKER);
        carillon_screen::camera::unregister_virtual(CAMERA);
    }
}

impl Drop for PhoneServer {
    fn drop(&mut self) {
        self.stop();
    }
}

/// QR em RGBA (com margem branca), `scale` pixels por módulo.
pub fn qr_rgba(text: &str, scale: usize) -> Option<(u32, u32, Vec<u8>)> {
    let c = qrcode::QrCode::new(text.as_bytes()).ok()?;
    let w = c.width();
    let m: Vec<bool> = c.to_colors().into_iter().map(|x| x == qrcode::Color::Dark).collect();
    let quiet = 3;
    let side = (w + quiet * 2) * scale;
    let mut px = vec![255u8; side * side * 4];
    for y in 0..w {
        for x in 0..w {
            if m[y * w + x] {
                for dy in 0..scale {
                    for dx in 0..scale {
                        let i = (((y + quiet) * scale + dy) * side + (x + quiet) * scale + dx) * 4;
                        px[i..i + 3].copy_from_slice(&[0, 0, 0]);
                    }
                }
            }
        }
    }
    Some((side as u32, side as u32, px))
}

async fn page() -> Response {
    // o processador de áudio vai dentro da página (o celular não precisa buscar outro arquivo)
    let html = PAGE.replace("/*__WORKLET__*/", WORKLET);
    ([(header::CACHE_CONTROL, "no-store")], Html(html)).into_response()
}

async fn worklet() -> Response {
    ([(header::CONTENT_TYPE, "text/javascript"), (header::CACHE_CONTROL, "no-store")], WORKLET).into_response()
}

#[derive(Deserialize)]
struct WsQuery {
    t: String,
}

async fn ws(State(inner): State<Arc<Inner>>, Query(q): Query<WsQuery>, up: WebSocketUpgrade) -> Response {
    if q.t != *inner.token.lock() {
        return (axum::http::StatusCode::FORBIDDEN, "código inválido").into_response();
    }
    up.max_message_size(4 << 20).on_upgrade(move |s| session(inner, s))
}

#[derive(Deserialize, Default)]
struct Hello {
    #[serde(default)]
    name: String,
    #[serde(default)]
    mic: bool,
    #[serde(default)]
    speaker: bool,
    #[serde(default)]
    camera: bool,
}

/// O Carillon está usando cada coisa agora (a página mostra).
#[derive(Serialize, PartialEq, Clone, Copy)]
struct Wants {
    mic: bool,
    speaker: bool,
    camera: bool,
}

async fn session(inner: Arc<Inner>, mut s: WebSocket) {
    let me = {
        let mut c = inner.conn.lock();
        *c += 1;
        *c
    };
    tracing::info!("celular: conectado");
    let mut last_wants: Option<Wants> = None;
    let mut tick = tokio::time::interval(Duration::from_millis(20));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if *inner.conn.lock() != me {
            break;
        }
        tokio::select! {
            m = s.recv() => {
                let Some(Ok(m)) = m else { break };
                match m {
                    Message::Binary(b) if b.len() > 1 => match b[0] {
                        1 => {
                            let pcm: Vec<f32> = b[1..].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0).collect();
                            inner.mic.push(&pcm);
                        }
                        2 => inner.camera.push_jpeg(b[1..].to_vec()),
                        _ => {}
                    },
                    Message::Text(t) => {
                        // diagnóstico da página (etapas do microfone, erros) vai para o registro
                        if let Some(d) = t.strip_prefix("diag:") {
                            tracing::info!("celular (página): {}", d.chars().take(400).collect::<String>());
                            continue;
                        }
                        if let Ok(h) = serde_json::from_str::<Hello>(&t) {
                            let name = if h.name.is_empty() { "Celular".to_string() } else { h.name.chars().take(60).collect() };
                            let st = Status { device: Some(name), mic: h.mic, speaker: h.speaker, camera: h.camera };
                            inner.mic.live.store(h.mic, Ordering::Relaxed);
                            inner.speaker.listening.store(h.speaker, Ordering::Relaxed);
                            let changed = {
                                let mut cur = inner.status.lock();
                                let c = *cur != st;
                                *cur = st;
                                c
                            };
                            if changed {
                                (inner.changed)();
                            }
                        }
                    }
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            _ = tick.tick() => {
                // alto-falante: o que o motor de voz soltou
                if inner.speaker.listening.load(Ordering::Relaxed) {
                    let pcm = inner.speaker.take();
                    if !pcm.is_empty() {
                        let mut b = Vec::with_capacity(pcm.len() * 2 + 1);
                        b.push(1u8);
                        for v in pcm {
                            b.extend_from_slice(&((v.clamp(-1.0, 1.0) * 32767.0) as i16).to_le_bytes());
                        }
                        if s.send(Message::Binary(b.into())).await.is_err() {
                            break;
                        }
                    }
                }
                let w = Wants {
                    mic: inner.mic.in_use.load(Ordering::Relaxed),
                    speaker: inner.speaker.in_use.load(Ordering::Relaxed),
                    camera: inner.camera.wanted.load(Ordering::Relaxed),
                };
                if last_wants != Some(w) {
                    last_wants = Some(w);
                    let txt = serde_json::to_string(&w).unwrap_or_default();
                    if s.send(Message::Text(txt.into())).await.is_err() {
                        break;
                    }
                }
            }
        }
    }
    if *inner.conn.lock() == me {
        let was = std::mem::take(&mut *inner.status.lock());
        inner.mic.live.store(false, Ordering::Relaxed);
        inner.speaker.listening.store(false, Ordering::Relaxed);
        if was.device.is_some() {
            (inner.changed)();
        }
    }
    tracing::info!("celular: desconectado");
}
