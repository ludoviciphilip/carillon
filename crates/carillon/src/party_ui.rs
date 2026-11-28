//! "Assistir junto" (YouTube) na interface: escolher o vídeo, palco com o player
//! sincronizado e controles que valem para a sala toda.

use std::{sync::Arc, time::Instant};

use carillon_core::{Event, PartyVideo};
use carillon_watch::{Player, Resolved, Status};
use iced::{
    Alignment, ContentFit, Element, Length, Task,
    widget::{button, column, container, image, row, space, text, text_input, tooltip},
};

use crate::{App, Msg, style::*, ui::*};

/// Chave do som do vídeo no mixer da voz.
pub const PARTY_KEY: [u8; 32] = *b"carillon/assistir-junto/som\0\0\0\0\0";

#[derive(Debug, Clone)]
pub enum PMsg {
    /// Cartão "Assistir junto" (colar o link).
    Open,
    Close,
    Link(String),
    Start,
    Started(Result<ResolvedBox, String>),
    /// Entrar no que a sala está vendo.
    Join,
    /// Parar de ver (só eu).
    Leave,
    /// Encerrar para todos.
    End,
    Toggle,
    SeekDrag(f32),
    SeekRelease,
    Back10,
    Fwd10,
    Volume(f32),
    Opened(u64, Result<ResolvedBox, String>),
    Tick,
    Allocated(u64, Result<image::Allocation, image::Error>, u32, u32),
}

#[derive(Clone)]
pub struct ResolvedBox(pub Box<Resolved>);

impl std::fmt::Debug for ResolvedBox {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Resolved({})", self.0.id)
    }
}

#[derive(Default)]
pub struct PartyUi {
    pub choosing: bool,
    pub link: String,
    pub resolving: bool,
    pub error: Option<String>,
    /// Quero ver o que a sala está vendo (vale até sair da sala).
    pub joined: bool,
    pub player: Option<Arc<Player>>,
    /// Vídeo sendo aberto (ID, geração).
    opening: Option<(String, u64)>,
    generation: u64,
    pub picture: Option<(image::Allocation, u32, u32)>,
    pending: bool,
    next: Option<carillon_watch::Frame>,
    seek_drag: Option<f32>,
    /// Último resolvido (quem começou o vídeo não resolve de novo).
    cache: Option<Resolved>,
    last_input: Option<Instant>,
    announced: Option<String>,
    log_at: Option<Instant>,
}

impl PartyUi {
    pub fn active(&self) -> bool {
        self.player.is_some() || self.opening.is_some()
    }
}

fn fmt_time(ms: u64) -> String {
    let s = ms / 1000;
    if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) }
}

impl App {
    fn party_volume(&self) -> f32 {
        self.node.as_ref().and_then(|n| n.setting("party.vol")).and_then(|s| s.parse().ok()).unwrap_or(1.0)
    }

    pub(crate) fn stop_party_player(&mut self) {
        if let Some(p) = self.pt.player.take() {
            p.stop();
        }
        if let Some(e) = &self.vc.engine {
            e.clear_pcm(&PARTY_KEY);
        }
        self.pt.opening = None;
        self.pt.picture = None;
        self.pt.next = None;
        self.pt.pending = false;
        self.pt.generation += 1;
    }

    /// Saí da sala.
    pub(crate) fn party_hangup(&mut self) {
        self.stop_party_player();
        self.pt.joined = false;
        self.pt.choosing = false;
    }

    /// Mudou o estado da sala: abre, troca, sincroniza ou fecha o player.
    pub(crate) fn party_sync(&mut self) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        let party = n.party();
        let Some(v) = party.as_ref().and_then(|p| p.video.clone()) else {
            self.stop_party_player();
            return Task::none();
        };
        let pos = party.as_ref().map(|p| p.position()).unwrap_or(0);
        if !self.pt.joined {
            return Task::none();
        }
        if let Some(p) = &self.pt.player
            && p.media.id == v.id
        {
            p.set(v.playing, pos);
            tracing::info!("assistir: sala diz {} em {} ms; player em {} ms", if v.playing { "tocando" } else { "pausado" }, pos, p.position());
            return Task::none();
        }
        if self.pt.opening.as_ref().is_some_and(|(id, _)| *id == v.id) {
            return Task::none();
        }
        // outro vídeo: abre
        self.stop_party_player();
        let generation = self.pt.generation;
        self.pt.opening = Some((v.id.clone(), generation));
        if let Some(r) = self.pt.cache.clone().filter(|r| r.id == v.id) {
            return Task::done(Msg::P(PMsg::Opened(generation, Ok(ResolvedBox(Box::new(r))))));
        }
        let id = v.id.clone();
        Task::future(async move {
            let r = tokio::task::spawn_blocking(move || carillon_watch::resolve(&id, 1080)).await;
            let r = match r {
                Ok(Ok(r)) => Ok(ResolvedBox(Box::new(r))),
                Ok(Err(e)) => Err(format!("{e:#}")),
                Err(e) => Err(e.to_string()),
            };
            Msg::P(PMsg::Opened(generation, r))
        })
    }

    fn allocate_party(&mut self, f: carillon_watch::Frame) -> Task<Msg> {
        self.pt.pending = true;
        let (w, h, g) = (f.width, f.height, self.pt.generation);
        image::allocate(image::Handle::from_rgba(w, h, f.rgba)).map(move |r| Msg::P(PMsg::Allocated(g, r, w, h)))
    }

    /// Manda para a sala o estado do meu player (pausar, pular...).
    fn party_push(&mut self, playing: bool, pos: u64) {
        let Some(n) = self.node.clone() else { return };
        let Some(mut v) = n.party().and_then(|p| p.video) else { return };
        v.playing = playing;
        v.pos_ms = pos.min(v.duration_ms);
        if let Some(p) = &self.pt.player {
            p.set(playing, v.pos_ms);
        }
        self.pt.last_input = Some(Instant::now());
        if let Err(e) = n.party_set(Some(v)) {
            self.toast(format!("{e:#}"));
        }
    }

    pub(crate) fn update_party(&mut self, m: PMsg) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        match m {
            PMsg::Open => {
                if n.voice_state().room.is_none() {
                    self.toast("Entre numa chamada ou canal de voz para assistir junto.");
                    return Task::none();
                }
                self.pt.choosing = true;
                self.pt.error = None;
                return iced::widget::operation::focus(iced::widget::Id::new("party-link"));
            }
            PMsg::Close => self.pt.choosing = false,
            PMsg::Link(s) => {
                self.pt.link = s;
                self.pt.error = None;
            }
            PMsg::Start => {
                let Some(id) = carillon_watch::parse_id(&self.pt.link) else {
                    self.pt.error = Some("Isso não parece um link do YouTube.".into());
                    return Task::none();
                };
                if self.pt.resolving {
                    return Task::none();
                }
                self.pt.resolving = true;
                self.pt.error = None;
                return Task::future(async move {
                    let r = tokio::task::spawn_blocking(move || carillon_watch::resolve(&id, 1080)).await;
                    Msg::P(PMsg::Started(match r {
                        Ok(Ok(r)) => Ok(ResolvedBox(Box::new(r))),
                        Ok(Err(e)) => Err(format!("{e:#}")),
                        Err(e) => Err(e.to_string()),
                    }))
                });
            }
            PMsg::Started(r) => {
                self.pt.resolving = false;
                match r {
                    Ok(r) => {
                        let r = *r.0;
                        let v = PartyVideo { id: r.id.clone(), title: r.title.clone(), duration_ms: r.duration_ms, playing: true, pos_ms: 0 };
                        self.pt.cache = Some(r);
                        if let Err(e) = n.party_set(Some(v)) {
                            self.pt.error = Some(format!("{e:#}"));
                            return Task::none();
                        }
                        self.pt.choosing = false;
                        self.pt.link.clear();
                        self.pt.joined = true;
                        return self.party_sync();
                    }
                    Err(e) => self.pt.error = Some(format!("Não deu para abrir o vídeo: {e}")),
                }
            }
            PMsg::Join => {
                self.pt.joined = true;
                // assistindo uma tela? o vídeo toma o palco
                if self.sc.watching() {
                    let _ = n.screen_watch(None);
                }
                return self.party_sync();
            }
            PMsg::Leave => {
                self.pt.joined = false;
                self.stop_party_player();
            }
            PMsg::End => {
                let _ = n.party_set(None);
                self.stop_party_player();
            }
            PMsg::Toggle => {
                if let Some(p) = self.pt.player.clone() {
                    self.party_push(!p.playing(), p.position());
                }
            }
            PMsg::SeekDrag(v) => self.pt.seek_drag = Some(v),
            PMsg::SeekRelease => {
                if let (Some(v), Some(p)) = (self.pt.seek_drag.take(), self.pt.player.clone()) {
                    self.party_push(p.playing(), v as u64);
                }
            }
            PMsg::Back10 | PMsg::Fwd10 => {
                if let Some(p) = self.pt.player.clone() {
                    let pos = p.position() as i64 + if matches!(m, PMsg::Back10) { -10_000 } else { 10_000 };
                    self.party_push(p.playing(), pos.max(0) as u64);
                }
            }
            PMsg::Volume(v) => {
                let v = (v / 5.0).round() * 5.0 / 100.0;
                let _ = n.set_setting("party.vol", Some(&v.to_string()));
                if let Some(e) = &self.vc.engine {
                    e.set_peer_volume(PARTY_KEY, v);
                }
            }
            PMsg::Opened(g, r) => {
                if self.pt.opening.as_ref().is_none_or(|(_, og)| *og != g) {
                    return Task::none();
                }
                self.pt.opening = None;
                match r {
                    Ok(r) => {
                        let r = *r.0;
                        let Some(party) = n.party() else { return Task::none() };
                        let Some(v) = party.video.clone().filter(|v| v.id == r.id) else { return self.party_sync() };
                        self.pt.cache = Some(r.clone());
                        let engine = self.vc.engine.clone();
                        if let Some(e) = &engine {
                            e.set_peer_volume(PARTY_KEY, self.party_volume());
                        }
                        let audio: carillon_watch::AudioOut = Box::new(move |pcm, flush| {
                            if let Some(e) = &engine {
                                if flush {
                                    e.clear_pcm(&PARTY_KEY);
                                }
                                if !pcm.is_empty() {
                                    e.push_pcm(PARTY_KEY, pcm);
                                }
                            }
                        });
                        let p = Player::open(r, party.position(), v.playing, audio);
                        self.pt.player = Some(Arc::new(p));
                    }
                    Err(e) => {
                        self.toast(format!("Não deu para abrir o vídeo: {e}"));
                        self.pt.joined = false;
                    }
                }
            }
            PMsg::Tick => {
                let mut tasks = Vec::new();
                if let Some(p) = self.pt.player.clone() {
                    if let Some(t) = &mut self.pt.log_at
                        && t.elapsed() > std::time::Duration::from_secs(2)
                    {
                        *t = Instant::now();
                        tracing::info!("assistir: player {} ms, {:?}", p.position(), p.status());
                    } else if self.pt.log_at.is_none() {
                        self.pt.log_at = Some(Instant::now());
                    }
                    if let Some(f) = p.take_frame() {
                        if self.pt.pending {
                            self.pt.next = Some(f);
                        } else {
                            tasks.push(self.allocate_party(f));
                        }
                    }
                    if let Some(e) = p.error() {
                        self.toast(format!("O vídeo parou: {e}"));
                        self.stop_party_player();
                        self.pt.joined = false;
                    }
                }
                return Task::batch(tasks);
            }
            PMsg::Allocated(g, r, w, h) => {
                if g != self.pt.generation {
                    return Task::none();
                }
                self.pt.pending = false;
                if let Ok(a) = r {
                    self.pt.picture = Some((a, w, h));
                }
                if let Some(f) = self.pt.next.take() {
                    return self.allocate_party(f);
                }
            }
        }
        Task::none()
    }

    pub(crate) fn on_party_event(&mut self, e: Event) -> Task<Msg> {
        if !matches!(e, Event::Party) {
            return Task::none();
        }
        // captura de tela: entra sozinho
        if std::env::var("CARILLON_START_VIEW").as_deref() == Ok("party") && !self.pt.joined {
            self.pt.joined = true;
        }
        // alguém colocou um vídeo novo: avisa quem ainda não está vendo
        if let Some(n) = &self.node
            && let Some(p) = n.party()
            && let Some(v) = &p.video
            && self.pt.announced.as_deref() != Some(v.id.as_str())
        {
            self.pt.announced = Some(v.id.clone());
            if !self.pt.joined && Some(p.by) != n.user_id() {
                let who = self.nick_of(&p.by);
                self.toast(format!("{who} colocou um vídeo para a sala: {}. Clique em \"Entrar\" no painel de voz para assistir junto.", v.title));
            }
        }
        self.party_sync()
    }

    // ------------------------------------------------------------ telas

    /// Cartão para colar o link.
    pub(crate) fn party_card(&self) -> Option<Element<'_, Msg>> {
        if !self.pt.choosing {
            return None;
        }
        let card = container(
            column![
                row![
                    icon(&ICONS.clapperboard, 22.0, ACCENT),
                    text("Assistir junto").size(18).font(SEMIBOLD),
                    space::horizontal(),
                    button(icon(&ICONS.x, 16.0, MUTED)).padding(6).style(btn_ghost).on_press(Msg::P(PMsg::Close)),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                text("Cole o link de um vídeo do YouTube. Cada um assiste no próprio computador, em sincronia: quem pausar ou pular, pausa e pula para todos.")
                    .size(13)
                    .color(MUTED),
                text_input("https://www.youtube.com/watch?v=…", &self.pt.link)
                    .id(iced::widget::Id::new("party-link"))
                    .on_input(|s| Msg::P(PMsg::Link(s)))
                    .on_submit(Msg::P(PMsg::Start))
                    .padding(10)
                    .size(14),
                match &self.pt.error {
                    Some(e) => Element::from(text(e.clone()).size(12).color(BAD)),
                    None => space().into(),
                },
                row![
                    space::horizontal(),
                    button(text("Cancelar").size(14)).padding([9, 16]).style(btn_secondary).on_press(Msg::P(PMsg::Close)),
                    button(
                        row![
                            icon(&ICONS.play, 16.0, ACCENT_INK),
                            text(if self.pt.resolving { "Abrindo…" } else { "Assistir" }).size(14).font(SEMIBOLD).color(ACCENT_INK)
                        ]
                        .spacing(8)
                        .align_y(Alignment::Center)
                    )
                    .padding([9, 18])
                    .style(btn_primary)
                    .on_press_maybe((!self.pt.resolving && !self.pt.link.trim().is_empty()).then_some(Msg::P(PMsg::Start))),
                ]
                .spacing(10),
            ]
            .spacing(14),
        )
        .padding(24)
        .width(520)
        .style(modal_card);
        Some(iced::widget::mouse_area(container(iced::widget::opaque(card)).center(Length::Fill)).on_press(Msg::P(PMsg::Close)).into())
    }

    /// Faixa "Fulano está vendo X — Assistir junto" para quem ainda não entrou.
    pub(crate) fn party_banner(&self) -> Option<Element<'_, Msg>> {
        let n = self.node.as_ref()?;
        let p = n.party()?;
        let v = p.video.as_ref()?;
        if self.pt.joined {
            return None;
        }
        let who = if Some(p.by) == n.user_id() { "Você".to_string() } else { self.nick_of(&p.by) };
        Some(
            container(
                row![
                    icon(&ICONS.clapperboard, 18.0, ACCENT),
                    column![
                        text(format!("{who} colocou um vídeo para a sala")).size(12).color(MUTED),
                        text(v.title.clone()).size(14).font(SEMIBOLD).wrapping(text::Wrapping::None),
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    button(
                        row![icon(&ICONS.play, 15.0, ACCENT_INK), text("Assistir junto").size(13).font(SEMIBOLD).color(ACCENT_INK)]
                            .spacing(6)
                            .align_y(Alignment::Center)
                    )
                    .padding([8, 14])
                    .style(btn_primary)
                    .on_press(Msg::P(PMsg::Join)),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
            )
            .padding([10, 14])
            .style(panel(CARD2, 10.0))
            .into(),
        )
    }

    /// Palco do vídeo.
    pub(crate) fn party_stage(&self) -> Option<Element<'_, Msg>> {
        if !self.pt.joined {
            return None;
        }
        let n = self.node.as_ref()?;
        let party = n.party()?;
        let v = party.video.clone()?;
        let player = self.pt.player.as_ref();
        let status = player.map(|p| p.status()).unwrap_or(Status::Loading);
        let pos = self.pt.seek_drag.map(|x| x as u64).or_else(|| player.map(|p| p.position())).unwrap_or_else(|| party.position());
        let playing = player.map(|p| p.playing()).unwrap_or(v.playing);
        let pic: Element<_> = match &self.pt.picture {
            Some((a, _, _)) => image(a.handle().clone()).width(Length::Fill).height(Length::Fill).content_fit(ContentFit::Contain).into(),
            None => container(column![icon(&ICONS.clapperboard, 40.0, FAINT), text("Carregando o vídeo…").size(14).color(MUTED)].spacing(10).align_x(Alignment::Center))
                .center(Length::Fill)
                .into(),
        };
        let overlay: Element<_> = match status {
            Status::Buffering if self.pt.picture.is_some() => {
                container(container(text("Carregando…").size(13)).padding([6, 12]).style(toast)).center(Length::Fill).into()
            }
            _ => space().into(),
        };
        let who = if Some(party.by) == n.user_id() { "você".to_string() } else { self.nick_of(&party.by) };
        let channel = player.map(|p| p.media.channel.clone()).unwrap_or_default();
        let quality = player.map(|p| format!("{}p", p.media.height)).unwrap_or_default();
        let header = container(
            row![
                icon(&ICONS.clapperboard, 20.0, ACCENT),
                container(
                    column![
                        text(v.title.clone()).size(15).font(SEMIBOLD).wrapping(text::Wrapping::None),
                        text(format!("{channel} · assistindo junto · última ação: {who}")).size(12).color(MUTED).wrapping(text::Wrapping::None),
                    ]
                    .spacing(2)
                )
                .width(Length::Fill)
                .clip(true),
                text(quality).size(12).color(FAINT),
                tooltip(
                    button(icon(if self.sc.fullscreen { &ICONS.minimize } else { &ICONS.maximize }, 17.0, TEXT))
                        .padding(8)
                        .style(btn_ghost)
                        .on_press(Msg::S(crate::screen_ui::SMsg::Fullscreen)),
                    container(text(if self.sc.fullscreen { "Sair da tela cheia (Esc)" } else { "Tela cheia" }).size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Bottom,
                ),
                button(row![icon(&ICONS.x, 15.0, TEXT), text("Sair do vídeo").size(13).font(MEDIUM)].spacing(6).align_y(Alignment::Center))
                    .padding([7, 12])
                    .style(btn_secondary)
                    .on_press(Msg::P(PMsg::Leave)),
                tooltip(
                    button(text("Encerrar").size(13).font(MEDIUM)).padding([7, 12]).style(btn_danger).on_press(Msg::P(PMsg::End)),
                    container(text("Encerrar o vídeo para todos").size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Bottom,
                ),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([10, 16])
        .style(bg(MAIN));
        let vol = self.party_volume();
        let dur = v.duration_ms.max(1);
        let controls = container(
            row![
                button(icon(&ICONS.rotate_ccw, 16.0, TEXT)).padding(8).style(btn_ghost).on_press(Msg::P(PMsg::Back10)),
                button(container(icon(if playing { &ICONS.pause } else { &ICONS.play }, 18.0, ACCENT_INK)).center(36))
                    .padding(0)
                    .style(btn_primary)
                    .on_press(Msg::P(PMsg::Toggle)),
                button(icon(&ICONS.rotate_cw, 16.0, TEXT)).padding(8).style(btn_ghost).on_press(Msg::P(PMsg::Fwd10)),
                text(format!("{} / {}", fmt_time(pos), fmt_time(dur))).size(13).font(MEDIUM).width(Length::Shrink),
                iced::widget::slider(0.0f32..=dur as f32, pos.min(dur) as f32, |x| Msg::P(PMsg::SeekDrag(x)))
                    .on_release(Msg::P(PMsg::SeekRelease))
                    .step(1000.0f32)
                    .width(Length::Fill),
                icon(if vol == 0.0 { &ICONS.volume_x } else { &ICONS.volume }, 16.0, MUTED),
                iced::widget::slider(0.0f32..=200.0, vol * 100.0, |x| Msg::P(PMsg::Volume(x))).step(5.0f32).width(100),
            ]
            .spacing(12)
            .align_y(Alignment::Center),
        )
        .padding([10, 16])
        .style(bg(MAIN));
        let video = iced::widget::stack![container(pic).width(Length::Fill).height(Length::Fill).style(bg(iced::Color::BLACK)), overlay];
        Some(column![header, video, controls].into())
    }
}
