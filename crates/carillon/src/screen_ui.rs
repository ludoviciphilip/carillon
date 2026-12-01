//! Compartilhamento de tela na interface: escolher qualidade, transmitir (com prévia),
//! assistir alguém (palco no lugar da conversa, tela cheia).

use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use std::collections::HashMap;

use carillon_core::{EndpointId, Event, Live, MediaKind, Room, ScreenInfo};
use carillon_screen::{Feedback, Quality, Sharer, Source, Viewer, audio::AudioCapture};
use parking_lot::Mutex;
use iced::{
    Alignment, ContentFit, Element, Length, Task,
    widget::{button, column, container, image, row, space, text, tooltip},
    window,
};

use crate::{
    App, Msg,
    style::*,
    ui::{ICONS, MEDIUM, SEMIBOLD, avatar, icon},
};

/// `Arc<Sharer>` que pode andar numa mensagem.
#[derive(Clone)]
pub struct SharerBox(pub Arc<Sharer>);

impl fmt::Debug for SharerBox {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Sharer")
    }
}

#[derive(Debug, Clone)]
pub enum SMsg {
    /// Abre o cartão de qualidade.
    Open,
    Close,
    Pick(usize),
    /// Chama o seletor do sistema.
    Start,
    Started(Result<SharerBox, String>),
    Stop,
    Watch(EndpointId),
    StopWatch,
    Fullscreen,
    Tick,
    /// A imagem nova já está na placa de vídeo: pode trocar sem piscar.
    Allocated(u64, Result<image::Allocation, image::Error>, u32, u32),
    ThumbAllocated(Result<image::Allocation, image::Error>),
    /// Liga/desliga a minha câmera.
    Camera,
    CameraStarted(Result<SharerBox, String>),
    CamThumbAllocated(Result<image::Allocation, image::Error>),
    /// Imagem nova da câmera de alguém pronta na GPU.
    TileAllocated(EndpointId, u64, Result<image::Allocation, image::Error>, u32, u32),
    /// Cartão de compartilhar: levar o som junto.
    ShareAudio(bool),
    /// Volume do som da transmissão que estou assistindo (0..200).
    StreamVolume(f32),
}

/// Câmera de alguém que estou vendo.
pub struct Tile {
    viewer: Arc<Viewer>,
    pub pic: Option<(image::Allocation, u32, u32)>,
    pending: bool,
    next: Option<carillon_screen::Picture>,
    generation: u64,
    last_frame: Instant,
}

/// Chave do som da tela de alguém no mixer de voz (separada da voz dele).
pub fn screen_audio_key(u: &EndpointId) -> [u8; 32] {
    *blake3::hash(&[u.as_bytes().as_slice(), b"carillon/som-da-tela"].concat()).as_bytes()
}

#[derive(Default)]
pub struct ScreenUi {
    pub sharer: Option<Arc<Sharer>>,
    /// Transmissão atual ainda valendo? O codificador roda em outra thread e pode estar no
    /// meio de um quadro quando a pessoa clica em parar: sem esta trava ele anunciava
    /// "ao vivo" de novo logo depois do `screen_stop` (o selo ficava preso).
    pub share_live: Arc<parking_lot::Mutex<bool>>,
    pub picking: bool,
    pub choosing: bool,
    pub quality: usize,
    viewer: Option<Arc<Viewer>>,
    /// Imagem na tela. Segurar a `Allocation` garante que ela é desenhada na hora;
    /// a próxima só entra quando estiver carregada (o iced carrega imagens novas em
    /// segundo plano e, sem isso, mostra um quadro vazio a cada troca: a tela pisca).
    pub picture: Option<(image::Allocation, u32, u32)>,
    pending: bool,
    next: Option<carillon_screen::Picture>,
    /// Sessão de visualização (ignora carregamentos de uma transmissão anterior).
    generation: u64,
    pub thumb: Option<image::Allocation>,
    thumb_pending: bool,
    pub fullscreen: bool,
    last_frame: Option<Instant>,
    started: Option<Instant>,
    // ---- câmera
    pub camera: Option<Arc<Sharer>>,
    pub cam_starting: bool,
    pub cam_thumb: Option<image::Allocation>,
    cam_thumb_pending: bool,
    pub tiles: HashMap<EndpointId, Tile>,
    cam_map: Arc<Mutex<HashMap<EndpointId, Arc<Viewer>>>>,
    tile_gen: u64,
    // ---- som da tela
    audio: Option<AudioCapture>,
    pub share_audio: bool,
    pub show_room: bool,
}

impl ScreenUi {
    pub fn active(&self) -> bool {
        self.sharer.is_some() || self.viewer.is_some() || self.camera.is_some() || !self.tiles.is_empty()
    }

    /// Precisa de quadros frequentes (vídeo na tela).
    pub fn watching(&self) -> bool {
        self.viewer.is_some() || self.camera.is_some() || !self.tiles.is_empty()
    }
}

fn camera_source(n: &carillon_core::Node) -> Source {
    match std::env::var("CARILLON_CAMERA_SOURCE").as_deref() {
        Ok("test") => Source::TestCamera,
        _ => Source::Camera(n.setting("camera.dev").filter(|s| !s.is_empty())),
    }
}

fn source() -> Source {
    match std::env::var("CARILLON_SCREEN_SOURCE").as_deref() {
        Ok("test") => Source::TestPattern { width: 1920, height: 1080 },
        _ => Source::System,
    }
}

impl App {
    pub(crate) fn live_in_room(&self) -> Vec<Live> {
        let Some(n) = &self.node else { return vec![] };
        let Some(room) = n.voice_state().room else { return vec![] };
        n.screen_live(&room)
    }

    pub(crate) fn is_live(&self, u: &EndpointId) -> bool {
        self.live_in_room().iter().any(|l| l.user == *u)
    }

    fn stop_viewer(&mut self) {
        if let Some(n) = &self.node {
            n.set_screen_sink(None);
            n.set_screen_audio_sink(None);
        }
        if let (Some(e), Some(u)) = (&self.vc.engine, self.node.as_ref().and_then(|n| n.screen_watching())) {
            e.remove_peer(&screen_audio_key(&u));
        }
        self.sc.viewer = None;
        self.sc.picture = None;
        self.sc.next = None;
        self.sc.pending = false;
        self.sc.generation += 1;
        self.sc.last_frame = None;
    }

    fn allocate_picture(&mut self, p: carillon_screen::Picture) -> Task<Msg> {
        self.sc.pending = true;
        let (w, h, g) = (p.width, p.height, self.sc.generation);
        image::allocate(image::Handle::from_rgba(w, h, p.rgba)).map(move |r| Msg::S(SMsg::Allocated(g, r, w, h)))
    }

    pub(crate) fn stop_sharing(&mut self) {
        *self.sc.share_live.lock() = false;
        if let Some(s) = self.sc.sharer.take() {
            s.stop();
        }
        if let Some(a) = self.sc.audio.take() {
            a.stop();
        }
        if let Some(n) = &self.node {
            n.screen_stop();
        }
        self.sc.thumb = None;
        self.sc.thumb_pending = false;
    }

    /// Desliga a minha câmera e para de ver as dos outros (saí da sala).
    pub(crate) fn stop_cameras(&mut self) {
        if let Some(c) = self.sc.camera.take() {
            c.stop();
        }
        self.sc.cam_thumb = None;
        self.sc.cam_thumb_pending = false;
        if let Some(n) = &self.node {
            n.media_stop(MediaKind::Camera);
            for u in self.sc.tiles.keys() {
                let _ = n.media_watch(MediaKind::Camera, *u, false);
            }
            n.set_media_sink(MediaKind::Camera, None);
        }
        self.sc.tiles.clear();
        self.sc.cam_map.lock().clear();
    }

    /// Vê automaticamente todas as câmeras ligadas da minha sala (são leves).
    pub(crate) fn sync_cameras(&mut self) {
        let Some(n) = self.node.clone() else { return };
        let live: Vec<EndpointId> = n
            .voice_state()
            .room
            .map(|r| n.media_live(MediaKind::Camera, &r).into_iter().filter(|l| !l.me).map(|l| l.user).collect())
            .unwrap_or_default();
        let gone: Vec<EndpointId> = self.sc.tiles.keys().filter(|u| !live.contains(u)).copied().collect();
        for u in gone {
            let _ = n.media_watch(MediaKind::Camera, u, false);
            self.sc.tiles.remove(&u);
            self.sc.cam_map.lock().remove(&u);
        }
        for u in live {
            if self.sc.tiles.contains_key(&u) || n.media_watch(MediaKind::Camera, u, true).is_err() {
                continue;
            }
            if self.sc.cam_map.lock().is_empty() {
                let map = self.sc.cam_map.clone();
                n.set_media_sink(
                    MediaKind::Camera,
                    Some(Arc::new(move |u, d: Vec<u8>| {
                        if let Some(v) = map.lock().get(&u) {
                            v.push(d);
                        }
                    })),
                );
            }
            let v = Arc::new(Viewer::new());
            self.sc.cam_map.lock().insert(u, v.clone());
            self.sc.tile_gen += 1;
            self.sc.tiles.insert(u, Tile { viewer: v, pic: None, pending: false, next: None, generation: self.sc.tile_gen, last_frame: Instant::now() });
        }
    }

    fn allocate_tile(&mut self, u: EndpointId, p: carillon_screen::Picture) -> Task<Msg> {
        let Some(t) = self.sc.tiles.get_mut(&u) else { return Task::none() };
        t.pending = true;
        let (w, h, g) = (p.width, p.height, t.generation);
        image::allocate(image::Handle::from_rgba(w, h, p.rgba)).map(move |r| Msg::S(SMsg::TileAllocated(u, g, r, w, h)))
    }

    /// Começa a mandar o som do computador junto com a tela.
    fn start_screen_audio(&mut self) {
        let Some(n) = self.node.clone() else { return };
        let mut enc = carillon_voice::dsp::Capture::new(carillon_voice::CaptureOpts::screen_audio());
        match carillon_screen::audio::capture_system_audio(Box::new(move |s| enc.feed(s, false, |p| n.screen_audio_send(&p)))) {
            Ok(a) => {
                tracing::info!("som da tela: capturando");
                self.sc.audio = Some(a)
            }
            Err(e) => {
                tracing::warn!("som da tela: {e:#}");
                self.toast(format!("A tela vai sem som: {e:#}"))
            }
        }
    }

    fn stream_volume(&self, u: &EndpointId) -> f32 {
        self.node.as_ref().and_then(|n| n.setting(&format!("screen.vol.{u}"))).and_then(|s| s.parse().ok()).unwrap_or(1.0)
    }

    fn set_fullscreen(&mut self, on: bool) -> Task<Msg> {
        if self.sc.fullscreen == on {
            return Task::none();
        }
        self.sc.fullscreen = on;
        let mode = if on { window::Mode::Fullscreen } else { window::Mode::Windowed };
        window::latest().and_then(move |id| window::set_mode(id, mode))
    }

    /// Esc sai da tela cheia.
    pub(crate) fn screen_escape(&mut self) -> Option<Task<Msg>> {
        self.sc.fullscreen.then(|| self.set_fullscreen(false))
    }

    pub(crate) fn update_screen(&mut self, m: SMsg) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        match m {
            SMsg::Open => {
                if n.voice_state().room.is_none() {
                    self.toast("Entre numa chamada ou canal de voz para compartilhar a tela.");
                    return Task::none();
                }
                self.sc.quality = n.setting("screen.quality").and_then(|s| s.parse().ok()).unwrap_or(1).min(Quality::PRESETS.len() - 1);
                self.sc.share_audio = carillon_screen::audio::supported() && n.flag("screen.audio", true);
                self.sc.choosing = true;
            }
            SMsg::Close => self.sc.choosing = false,
            SMsg::ShareAudio(v) => {
                self.sc.share_audio = v;
                let _ = n.set_flag("screen.audio", v);
            }
            SMsg::StreamVolume(v) => {
                if let Some(u) = n.screen_watching() {
                    let v = (v / 5.0).round() * 5.0 / 100.0;
                    let _ = n.set_setting(&format!("screen.vol.{u}"), Some(&v.to_string()));
                    if let Some(e) = &self.vc.engine {
                        e.set_peer_volume(screen_audio_key(&u), v);
                    }
                }
            }
            SMsg::Camera => {
                if let Some(c) = self.sc.camera.take() {
                    c.stop();
                    n.media_stop(MediaKind::Camera);
                    self.sc.cam_thumb = None;
                    return Task::none();
                }
                if n.voice_state().room.is_none() {
                    self.toast("Entre numa chamada ou canal de voz para ligar a câmera.");
                    return Task::none();
                }
                if self.sc.cam_starting {
                    return Task::none();
                }
                self.sc.cam_starting = true;
                let n2 = n.clone();
                let src = camera_source(&n);
                let q = Quality::CAMERA;
                return Task::future(async move {
                    let r = tokio::task::spawn_blocking(move || {
                        Sharer::start(src, q, move |e| {
                            if n2.media_sharing(MediaKind::Camera).is_none() {
                                let _ = n2.media_start(MediaKind::Camera, ScreenInfo { width: e.width, height: e.height, fps: q.fps as u8 });
                            }
                            let r = n2.media_send(MediaKind::Camera, e.seq, e.key, e.data);
                            Feedback { want_key: r.want_key, congested: r.congested }
                        })
                    })
                    .await;
                    Msg::S(SMsg::CameraStarted(match r {
                        Ok(Ok(s)) => Ok(SharerBox(Arc::new(s))),
                        Ok(Err(e)) => Err(format!("{e:#}")),
                        Err(e) => Err(e.to_string()),
                    }))
                });
            }
            SMsg::CameraStarted(r) => {
                self.sc.cam_starting = false;
                match r {
                    Ok(s) if n.voice_state().room.is_some() => self.sc.camera = Some(s.0),
                    Ok(s) => s.0.stop(),
                    Err(e) => self.toast(format!("Não deu para ligar a câmera: {e}")),
                }
            }
            SMsg::CamThumbAllocated(r) => {
                self.sc.cam_thumb_pending = false;
                if let Ok(a) = r
                    && self.sc.camera.is_some()
                {
                    self.sc.cam_thumb = Some(a);
                }
            }
            SMsg::TileAllocated(u, g, r, w, h) => {
                let Some(t) = self.sc.tiles.get_mut(&u) else { return Task::none() };
                if t.generation != g {
                    return Task::none();
                }
                t.pending = false;
                if let Ok(a) = r {
                    t.pic = Some((a, w, h));
                }
                if let Some(p) = t.next.take() {
                    return self.allocate_tile(u, p);
                }
            }
            SMsg::Pick(i) => self.sc.quality = i,
            SMsg::Start => {
                self.sc.choosing = false;
                if self.sc.picking {
                    self.toast("O seletor de tela do sistema já está aberto (talvez atrás desta janela).");
                    return Task::none();
                }
                self.sc.picking = true;
                let _ = n.set_setting("screen.quality", Some(&self.sc.quality.to_string()));
                let q = Quality::PRESETS[self.sc.quality];
                let n2 = n.clone();
                let live = Arc::new(parking_lot::Mutex::new(true));
                self.sc.share_live = live.clone();
                return Task::future(async move {
                    let r = tokio::task::spawn_blocking(move || {
                        Sharer::start(source(), q, move |e| {
                            let live = live.lock();
                            if !*live {
                                return Feedback::default();
                            }
                            if n2.screen_sharing().is_none() {
                                // primeira imagem: agora sabemos o tamanho de verdade
                                let _ = n2.screen_start(ScreenInfo { width: e.width, height: e.height, fps: q.fps as u8 });
                            }
                            let r = n2.screen_send(e.seq, e.key, e.data);
                            Feedback { want_key: r.want_key, congested: r.congested }
                        })
                    })
                    .await;
                    let r = match r {
                        Ok(Ok(s)) => Ok(SharerBox(Arc::new(s))),
                        Ok(Err(e)) => Err(format!("{e:#}")),
                        Err(e) => Err(e.to_string()),
                    };
                    Msg::S(SMsg::Started(r))
                });
            }
            SMsg::Started(r) => {
                self.sc.picking = false;
                match r {
                    Ok(s) => {
                        if n.voice_state().room.is_none() {
                            s.0.stop(); // saiu da chamada enquanto escolhia
                            return Task::none();
                        }
                        self.sc.sharer = Some(s.0);
                        self.sc.started = Some(Instant::now());
                        if self.sc.share_audio {
                            self.start_screen_audio();
                        }
                    }
                    Err(e) if e == "cancelado" => {}
                    Err(e) => self.toast(format!("Não deu para compartilhar a tela: {e}")),
                }
            }
            SMsg::Stop => self.stop_sharing(),
            SMsg::Watch(u) => {
                self.stop_viewer();
                if let Err(e) = n.screen_watch(Some(u)) {
                    self.toast(format!("{e:#}"));
                    return Task::none();
                }
                let v = Arc::new(Viewer::new());
                let v2 = v.clone();
                n.set_screen_sink(Some(Arc::new(move |_, d: Vec<u8>| v2.push(d))));
                // o som da tela entra no mixer da voz, com volume próprio
                if let Some(e) = self.vc.engine.clone() {
                    e.set_peer_volume(screen_audio_key(&u), self.stream_volume(&u));
                    n.set_screen_audio_sink(Some(Arc::new(move |u, p: Vec<u8>| e.push(screen_audio_key(&u), &p))));
                }
                self.sc.viewer = Some(v);
                self.sc.last_frame = Some(Instant::now());
            }
            SMsg::StopWatch => {
                let _ = n.screen_watch(None);
                self.stop_viewer();
                return self.set_fullscreen(false);
            }
            SMsg::Fullscreen => {
                let on = !self.sc.fullscreen;
                return self.set_fullscreen(on);
            }
            SMsg::Allocated(g, r, w, h) => {
                if g != self.sc.generation {
                    return Task::none();
                }
                self.sc.pending = false;
                match r {
                    Ok(a) => self.sc.picture = Some((a, w, h)),
                    Err(e) => tracing::debug!("imagem da tela: {e}"),
                }
                if let Some(p) = self.sc.next.take() {
                    return self.allocate_picture(p);
                }
            }
            SMsg::ThumbAllocated(r) => {
                self.sc.thumb_pending = false;
                if let Ok(a) = r
                    && self.sc.sharer.is_some()
                {
                    self.sc.thumb = Some(a);
                }
            }
            SMsg::Tick => {
                let mut tasks = Vec::new();
                // tela/câmera parada: quem acabou de entrar precisa de um quadro-chave mesmo assim
                if let Some(s) = &self.sc.sharer
                    && n.media_needs_key(MediaKind::Screen)
                {
                    s.request_key();
                }
                if let Some(s) = &self.sc.camera
                    && n.media_needs_key(MediaKind::Camera)
                {
                    s.request_key();
                }
                if let Some(v) = self.sc.viewer.clone() {
                    if let Some(p) = v.take() {
                        self.sc.last_frame = Some(Instant::now());
                        if self.sc.pending {
                            self.sc.next = Some(p); // fica só a mais nova
                        } else {
                            tasks.push(self.allocate_picture(p));
                        }
                    }
                    let stalled = self.sc.last_frame.is_some_and(|t| t.elapsed() > Duration::from_secs(3));
                    if v.take_need_key() || stalled {
                        n.screen_request_key();
                        if stalled {
                            self.sc.last_frame = Some(Instant::now());
                        }
                    }
                }
                // câmeras dos outros
                let us: Vec<EndpointId> = self.sc.tiles.keys().copied().collect();
                for u in us {
                    let t = self.sc.tiles.get_mut(&u).unwrap();
                    if t.viewer.take_need_key() || t.last_frame.elapsed() > Duration::from_secs(3) {
                        t.last_frame = Instant::now();
                        n.media_request_key(MediaKind::Camera, u);
                    }
                    if let Some(p) = t.viewer.take() {
                        t.last_frame = Instant::now();
                        if t.pending {
                            t.next = Some(p);
                        } else {
                            tasks.push(self.allocate_tile(u, p));
                        }
                    }
                }
                // minha câmera
                if let Some(c) = self.sc.camera.clone() {
                    if !self.sc.cam_thumb_pending
                        && let Some(t) = c.thumbnail()
                    {
                        self.sc.cam_thumb_pending = true;
                        tasks.push(image::allocate(image::Handle::from_rgba(t.width, t.height, t.rgba)).map(|r| Msg::S(SMsg::CamThumbAllocated(r))));
                    }
                    if c.ended() {
                        self.sc.camera = None;
                        self.sc.cam_thumb = None;
                        n.media_stop(MediaKind::Camera);
                        self.toast("A câmera parou (foi desconectada?).");
                    }
                }
                if let Some(note) = carillon_screen::take_capture_note() {
                    self.toast(note);
                }
                if let Some(s) = self.sc.sharer.clone() {
                    if !self.sc.thumb_pending
                        && let Some(t) = s.thumbnail()
                    {
                        self.sc.thumb_pending = true;
                        tasks.push(
                            image::allocate(image::Handle::from_rgba(t.width, t.height, t.rgba)).map(|r| Msg::S(SMsg::ThumbAllocated(r))),
                        );
                    }
                    if s.ended() {
                        self.stop_sharing();
                        self.toast("O compartilhamento de tela terminou.");
                    }
                }
                return Task::batch(tasks);
            }
        }
        Task::none()
    }

    pub(crate) fn on_screen_event(&mut self, e: Event) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        if let Event::Screen = e {
            self.sync_cameras();
            if self.sc.camera.is_some() && n.media_sharing(MediaKind::Camera).is_none() && n.voice_state().room.is_none() {
                self.stop_cameras();
            }
            if self.sc.viewer.is_some() && n.screen_watching().is_none() {
                self.stop_viewer();
                self.toast("A transmissão terminou.");
                return self.set_fullscreen(false);
            }
            if self.sc.sharer.is_some() && n.screen_sharing().is_none() && !self.sc.picking {
                // saiu da sala: o nó já parou
                if self.sc.started.is_some_and(|t| t.elapsed() > Duration::from_secs(2)) {
                    self.stop_sharing();
                }
            }
        }
        Task::none()
    }

    // ------------------------------------------------------------ view

    /// Botão de compartilhar no painel de voz.
    /// Prévia do que estou transmitindo (acima do painel de voz).
    pub(crate) fn share_preview(&self) -> Option<Element<'_, Msg>> {
        let s = self.sc.sharer.as_ref()?;
        let n = self.node.as_ref()?;
        let st = s.stats();
        let watchers = n.screen_watchers().len();
        let img: Element<_> = match &self.sc.thumb {
            Some(a) => image(a.handle().clone()).width(Length::Fill).content_fit(ContentFit::Contain).into(),
            None => container(text("Começando…").size(12).color(MUTED)).center_x(Length::Fill).padding(14).into(),
        };
        Some(
            container(
                column![
                    row![
                        live_badge(),
                        text(match watchers {
                            0 => "ninguém assistindo".to_string(),
                            1 => "1 assistindo".to_string(),
                            k => format!("{k} assistindo"),
                        })
                        .size(12)
                        .color(MUTED),
                        space::horizontal(),
                        text(if st.width > 0 { format!("{:.0} fps", st.fps) } else { String::new() }).size(11).color(FAINT),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                    container(img).style(panel(iced::Color::BLACK, 6.0)).clip(true),
                ]
                .spacing(6),
            )
            .padding([8, 12])
            .style(bg(USER_PANEL))
            .into(),
        )
    }

    /// Cartão de qualidade antes do seletor do sistema.
    pub(crate) fn share_card(&self) -> Option<Element<'_, Msg>> {
        if !self.sc.choosing {
            return None;
        }
        let mut opts = row![].spacing(8);
        for (i, q) in Quality::PRESETS.iter().enumerate() {
            let on = i == self.sc.quality;
            let sub = match i {
                0 => "Leve",
                1 => "Recomendado",
                2 => "Jogos",
                _ => "Texto miúdo",
            };
            opts = opts.push(
                button(
                    column![
                        text(format!("{}p", q.height)).size(16).font(SEMIBOLD).color(if on { ACCENT } else { TEXT }),
                        text(format!("{} fps", q.fps)).size(12).color(MUTED),
                        text(sub).size(11).color(FAINT),
                    ]
                    .spacing(2)
                    .align_x(Alignment::Center),
                )
                .width(Length::Fill)
                .padding([10, 6])
                .style(btn_item(on))
                .on_press(Msg::S(SMsg::Pick(i))),
            );
        }
        let q = Quality::PRESETS[self.sc.quality];
        let card = container(
            column![
                row![
                    icon(&ICONS.screen_share, 22.0, ACCENT),
                    text("Compartilhar tela").size(18).font(SEMIBOLD),
                    space::horizontal(),
                    button(icon(&ICONS.x, 16.0, MUTED)).padding(6).style(btn_ghost).on_press(Msg::S(SMsg::Close)),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                opts,
                text(format!(
                    "Usa até {:.1} Mbps de upload por pessoa assistindo. Se a internet de alguém não aguentar, a qualidade cai sozinha para ele não travar.",
                    q.bitrate() as f32 / 1e6
                ))
                .size(12)
                .color(MUTED),
                if carillon_screen::audio::supported() {
                    Element::from(
                        iced::widget::checkbox(self.sc.share_audio)
                            .label("Compartilhar o som do computador (jogo, vídeo, música). O som do Carillon fica de fora.")
                            .on_toggle(|v| Msg::S(SMsg::ShareAudio(v)))
                            .size(16)
                            .text_size(13),
                    )
                } else {
                    space().into()
                },
                text("Na próxima etapa o sistema pergunta qual tela ou janela mostrar. Só quem clicar em Assistir recebe a imagem.")
                    .size(12)
                    .color(FAINT),
                row![
                    space::horizontal(),
                    button(text("Cancelar").size(14).font(MEDIUM)).padding([9, 16]).style(btn_secondary).on_press(Msg::S(SMsg::Close)),
                    button(row![icon(&ICONS.monitor, 16.0, ACCENT_INK), text("Escolher tela").size(14).font(SEMIBOLD).color(ACCENT_INK)].spacing(8).align_y(Alignment::Center))
                        .padding([9, 16])
                        .style(btn_primary)
                        .on_press(Msg::S(SMsg::Start)),
                ]
                .spacing(10),
            ]
            .spacing(16),
        )
        .padding(20)
        .width(460)
        .style(modal_card);
        Some(
            iced::widget::mouse_area(container(iced::widget::opaque(card)).center(Length::Fill).style(backdrop))
                .on_press(Msg::S(SMsg::Close))
                .into(),
        )
    }

    /// Palco: a tela de quem estou assistindo (ocupa a área da conversa).
    pub(crate) fn stage(&self) -> Option<Element<'_, Msg>> {
        let v = self.sc.viewer.as_ref()?;
        let u = self.node.as_ref()?.screen_watching()?;
        let nick = self.nick_of(&u);
        let info = self.live_in_room().into_iter().find(|l| l.user == u).map(|l| l.info);
        let pic: Element<_> = match &self.sc.picture {
            Some((a, _, _)) => image(a.handle().clone()).width(Length::Fill).height(Length::Fill).content_fit(ContentFit::Contain).into(),
            None => container(column![icon(&ICONS.monitor, 40.0, FAINT), text("Conectando à transmissão…").size(14).color(MUTED)].spacing(10).align_x(Alignment::Center))
                .center(Length::Fill)
                .into(),
        };
        let size = match (&self.sc.picture, info) {
            (Some((_, w, h)), _) => format!("{w}×{h} · {:.0} fps", v.fps()),
            (None, Some(i)) => format!("{}×{}", i.width, i.height),
            _ => String::new(),
        };
        let av = self.avatars.get(&u).map(|a| &a.1).or_else(|| self.mavatars.get(&u).map(|a| &a.1));
        let vol = self.stream_volume(&u);
        let header = container(
            row![
                avatar(av, &nick, &u, 28.0),
                text(format!("Tela de {nick}")).size(15).font(SEMIBOLD),
                live_badge(),
                text(size).size(12).color(FAINT),
                space::horizontal(),
                icon(if vol == 0.0 { &ICONS.volume_x } else { &ICONS.volume }, 16.0, MUTED),
                tooltip(
                    iced::widget::slider(0.0f32..=200.0, vol * 100.0, |v| Msg::S(SMsg::StreamVolume(v))).step(5.0f32).width(110),
                    container(text(format!("Som da transmissão: {:.0}%", vol * 100.0)).size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Bottom,
                ),
                tooltip(
                    button(icon(if self.sc.fullscreen { &ICONS.minimize } else { &ICONS.maximize }, 17.0, TEXT))
                        .padding(8)
                        .style(btn_ghost)
                        .on_press(Msg::S(SMsg::Fullscreen)),
                    container(text(if self.sc.fullscreen { "Sair da tela cheia (Esc)" } else { "Tela cheia" }).size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Bottom,
                ),
                button(row![icon(&ICONS.x, 15.0, TEXT), text("Parar de assistir").size(13).font(MEDIUM)].spacing(6).align_y(Alignment::Center))
                    .padding([7, 12])
                    .style(btn_secondary)
                    .on_press(Msg::S(SMsg::StopWatch)),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([10, 16])
        .style(bg(MAIN));
        Some(column![header, container(pic).width(Length::Fill).height(Length::Fill).style(bg(iced::Color::BLACK))].into())
    }

    /// Selo "AO VIVO" clicável (assistir) para listas de participantes.
    pub(crate) fn watch_badge(&self, u: EndpointId) -> Element<'_, Msg> {
        let watching = self.node.as_ref().and_then(|n| n.screen_watching()) == Some(u);
        tooltip(
            button(live_badge()).padding(0).style(btn_ghost).on_press(Msg::S(if watching { SMsg::StopWatch } else { SMsg::Watch(u) })),
            container(text(if watching { "Parar de assistir" } else { "Assistir a tela" }).size(12)).padding([5, 9]).style(toast),
            tooltip::Position::Right,
        )
        .into()
    }

    /// Botão grande "Assistir tela" (faixa da chamada direta).
    pub(crate) fn watch_button(&self, u: EndpointId) -> Element<'_, Msg> {
        let watching = self.node.as_ref().and_then(|n| n.screen_watching()) == Some(u);
        button(
            row![icon(&ICONS.eye, 16.0, if watching { TEXT } else { ACCENT_INK }), text(if watching { "Parar de assistir" } else { "Assistir tela" }).size(13).font(SEMIBOLD).color(if watching { TEXT } else { ACCENT_INK })]
                .spacing(8)
                .align_y(Alignment::Center),
        )
        .padding([8, 14])
        .style(if watching { btn_secondary } else { btn_primary })
        .on_press(Msg::S(if watching { SMsg::StopWatch } else { SMsg::Watch(u) }))
        .into()
    }

    /// Quem está ao vivo na minha sala de chamada direta (para a faixa).
    pub(crate) fn dm_live(&self, room: &Room) -> Vec<Live> {
        self.node.as_ref().map(|n| n.screen_live(room)).unwrap_or_default()
    }
}

pub(crate) fn live_badge<'a>() -> Element<'a, Msg> {
    container(text("AO VIVO").size(10).font(SEMIBOLD).color(iced::Color::WHITE)).padding([2, 6]).style(panel(BAD, 4.0)).into()
}

impl App {
    /// Imagem da câmera de alguém (eu: a prévia), se estiver ligada.
    pub(crate) fn camera_image(&self, u: &EndpointId) -> Option<image::Handle> {
        let me = self.node.as_ref().and_then(|n| n.user_id());
        if Some(*u) == me {
            return self.sc.cam_thumb.as_ref().map(|a| a.handle().clone());
        }
        self.sc.tiles.get(u)?.pic.as_ref().map(|(a, _, _)| a.handle().clone())
    }

    /// Quadro de uma pessoa na chamada: câmera (se ligada) ou avatar, nome, mudo,
    /// anel de quem fala, AO VIVO.
    pub(crate) fn person_tile(&self, u: EndpointId, w: f32, h: f32) -> Element<'_, Msg> {
        let nick = self.nick_of(&u);
        let speaking = self.speaking(&u);
        let st = self.node.as_ref().and_then(|n| {
            let room = n.voice_state().room?;
            n.voice_participants(&room).into_iter().find(|p| p.user == u)
        });
        let cam_on = self.node.as_ref().is_some_and(|n| {
            n.voice_state().room.is_some_and(|r| n.media_live(MediaKind::Camera, &r).iter().any(|l| l.user == u))
        });
        let body: Element<_> = match (cam_on, self.camera_image(&u)) {
            (true, Some(h)) => image(h).width(Length::Fill).height(Length::Fill).content_fit(ContentFit::Cover).into(),
            (true, None) => container(text("ligando a câmera…").size(12).color(MUTED)).center(Length::Fill).into(),
            _ => container(self.talk_avatar(&u, &nick, (h * 0.42).min(96.0))).center(Length::Fill).into(),
        };
        let mut tag = row![text(nick).size(13).font(MEDIUM).color(TEXT)].spacing(6).align_y(Alignment::Center);
        if let Some(p) = &st {
            if p.deaf {
                tag = tag.push(icon(&ICONS.headphone_off, 13.0, BAD));
            } else if p.muted {
                tag = tag.push(icon(&ICONS.mic_off, 13.0, BAD));
            }
        }
        let label = container(tag).padding([3, 8]).style(panel(iced::Color::from_rgba(0.0, 0.0, 0.0, 0.55), 6.0));
        let mut over = column![space::vertical()].padding(8);
        let live = self.is_live(&u) && st.as_ref().is_some_and(|p| !p.me);
        let mut bottom = row![label, space::horizontal()].align_y(Alignment::End);
        if live {
            bottom = bottom.push(self.watch_badge(u));
        }
        over = over.push(bottom);
        let tile = iced::widget::stack![container(body).width(Length::Fill).height(Length::Fill).clip(true), over];
        container(tile)
            .width(w)
            .height(h)
            .clip(true)
            .style(move |_| container::Style {
                background: Some(CARD.into()),
                border: iced::Border { radius: 10.0.into(), width: 2.0, color: if speaking { GOOD } else { iced::Color::TRANSPARENT } },
                ..Default::default()
            })
            .into()
    }

    /// Sala de voz da guilda: grade com todo mundo (câmeras), telas ao vivo e controles.
    pub(crate) fn voice_room_view(&self, g: [u8; 32], c: [u8; 16], name: String) -> Element<'_, Msg> {
        let Some(n) = &self.node else { return space().into() };
        let room = Room::Channel(g, c);
        let joined = n.voice_state().room == Some(room);
        let people = n.voice_participants(&room);
        let header = container(
            row![
                icon(&ICONS.volume, 20.0, if joined { GOOD } else { FAINT }),
                text(name).size(16).font(SEMIBOLD),
                text(match people.len() {
                    0 => "ninguém na sala".to_string(),
                    1 => "1 pessoa".to_string(),
                    k => format!("{k} pessoas"),
                })
                .size(13)
                .color(MUTED),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([12, 18])
        .width(Length::Fill)
        .style(header_bar);
        let mut cells: Vec<Element<_>> = Vec::new();
        for p in &people {
            cells.push(self.person_tile(p.user, 300.0, 169.0));
        }
        for l in n.screen_live(&room) {
            if l.me {
                continue;
            }
            let nick = self.nick_of(&l.user);
            cells.push(
                container(
                    column![
                        icon(&ICONS.monitor, 34.0, MUTED),
                        row![live_badge(), text(format!("Tela de {nick}")).size(14).font(SEMIBOLD)].spacing(8).align_y(Alignment::Center),
                        text(format!("{}×{} · {} fps", l.info.width, l.info.height, l.info.fps)).size(12).color(FAINT),
                        self.watch_button(l.user),
                    ]
                    .spacing(8)
                    .align_x(Alignment::Center),
                )
                .width(300)
                .height(169)
                .center_x(300)
                .center_y(169)
                .style(panel(CARD2, 10.0))
                .into(),
            );
        }
        let grid = iced::widget::Row::with_children(cells).spacing(12).wrap().vertical_spacing(12.0);
        let body: Element<_> = if people.is_empty() && !joined {
            container(column![icon(&ICONS.volume, 44.0, FAINT), text("Ninguém por aqui ainda.").size(15).color(MUTED)].spacing(10).align_x(Alignment::Center))
                .center(Length::Fill)
                .into()
        } else {
            iced::widget::scrollable(container(grid).padding(18).width(Length::Fill)).height(Length::Fill).into()
        };
        let controls: Element<_> = if joined {
            let st = self.vc.mute;
            let round = |ic: &'static iced::widget::svg::Handle, color: iced::Color, m: Msg, danger: bool, tip: &'static str| -> Element<'static, Msg> {
                tooltip(
                    button(container(icon(ic, 20.0, color)).center(46)).padding(0).style(if danger { btn_danger } else { btn_secondary }).on_press(m),
                    container(text(tip).size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Top,
                )
                .into()
            };
            let cam = self.sc.camera.is_some();
            let sharing = self.sc.sharer.is_some();
            container(
                row![
                    round(if st.silent() { &ICONS.mic_off } else { &ICONS.mic }, if st.silent() { BAD } else { TEXT }, Msg::V(crate::voice_ui::VMsg::Mute), false, "Mudo"),
                    round(if st.deaf { &ICONS.headphone_off } else { &ICONS.headphones }, if st.deaf { BAD } else { TEXT }, Msg::V(crate::voice_ui::VMsg::Deaf), false, "Ensurdecer"),
                    round(if cam { &ICONS.video } else { &ICONS.video_off }, if cam { GOOD } else { TEXT }, Msg::S(SMsg::Camera), false, "Câmera"),
                    round(if sharing { &ICONS.screen_off } else { &ICONS.screen_share }, if sharing { BAD } else { TEXT }, Msg::S(if sharing { SMsg::Stop } else { SMsg::Open }), false, "Compartilhar tela"),
                    round(&ICONS.sparkles, TEXT, Msg::P(crate::party_ui::PMsg::Open(carillon_core::PartyKind::Music)), false, "Atividades: ouvir música e assistir vídeos juntos"),
                    round(&ICONS.phone_off, TEXT, Msg::V(crate::voice_ui::VMsg::Leave), true, "Sair da sala"),
                ]
                .spacing(12),
            )
            .center_x(Length::Fill)
            .padding([14, 0])
            .into()
        } else {
            container(
                button(row![icon(&ICONS.volume, 16.0, ACCENT_INK), text("Entrar na sala").size(14).font(SEMIBOLD).color(ACCENT_INK)].spacing(8).align_y(Alignment::Center))
                    .padding([10, 20])
                    .style(btn_primary)
                    .on_press(Msg::V(crate::voice_ui::VMsg::Join(room))),
            )
            .center_x(Length::Fill)
            .padding([14, 0])
            .into()
        };
        let banner: Element<_> = match self.party_banner() {
            Some(b) => container(b).padding(iced::Padding { left: 18.0, right: 18.0, top: 12.0, bottom: 0.0 }).into(),
            None => space().into(),
        };
        column![header, banner, body, controls].into()
    }
}
