//! Compartilhamento de tela na interface: escolher qualidade, transmitir (com prévia),
//! assistir alguém (palco no lugar da conversa, tela cheia).

use std::{
    fmt,
    sync::Arc,
    time::{Duration, Instant},
};

use carillon_core::{EndpointId, Event, Live, Room, ScreenInfo};
use carillon_screen::{Feedback, Quality, Sharer, Source, Viewer};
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
}

#[derive(Default)]
pub struct ScreenUi {
    pub sharer: Option<Arc<Sharer>>,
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
}

impl ScreenUi {
    pub fn active(&self) -> bool {
        self.sharer.is_some() || self.viewer.is_some()
    }

    pub fn watching(&self) -> bool {
        self.viewer.is_some()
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
        if let Some(s) = self.sc.sharer.take() {
            s.stop();
        }
        if let Some(n) = &self.node {
            n.screen_stop();
        }
        self.sc.thumb = None;
        self.sc.thumb_pending = false;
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
                self.sc.choosing = true;
            }
            SMsg::Close => self.sc.choosing = false,
            SMsg::Pick(i) => self.sc.quality = i,
            SMsg::Start => {
                self.sc.choosing = false;
                if self.sc.picking {
                    return Task::none();
                }
                self.sc.picking = true;
                let _ = n.set_setting("screen.quality", Some(&self.sc.quality.to_string()));
                let q = Quality::PRESETS[self.sc.quality];
                let n2 = n.clone();
                return Task::future(async move {
                    let r = tokio::task::spawn_blocking(move || {
                        Sharer::start(source(), q, move |e| {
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
    pub(crate) fn share_button(&self) -> Element<'_, Msg> {
        let sharing = self.sc.sharer.is_some();
        tooltip(
            button(icon(if sharing { &ICONS.screen_off } else { &ICONS.screen_share }, 17.0, if sharing { BAD } else { MUTED }))
                .padding(7)
                .style(btn_ghost)
                .on_press(Msg::S(if sharing { SMsg::Stop } else { SMsg::Open })),
            container(text(if sharing { "Parar de compartilhar" } else { "Compartilhar tela" }).size(12)).padding([5, 9]).style(toast),
            tooltip::Position::Top,
        )
        .into()
    }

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
        let header = container(
            row![
                avatar(av, &nick, &u, 28.0),
                text(format!("Tela de {nick}")).size(15).font(SEMIBOLD),
                live_badge(),
                text(size).size(12).color(FAINT),
                space::horizontal(),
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
