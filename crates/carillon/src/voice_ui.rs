//! Voz na interface: entrar/sair de salas, chamada direta (tocando, atender,
//! recusar), mudo/surdo, quem está falando, painel de conexão.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use carillon_core::{EndpointId, Event, Participant, Room};
use carillon_voice::{CaptureOpts, Engine, Input, Levels, Output, chime};
use iced::{
    Alignment, Element, Length, Task,
    widget::{button, column, container, row, slider, space, text, tooltip},
};

use crate::{
    App, Msg,
    style::*,
    ui::{ICONS, MEDIUM, SEMIBOLD, avatar, icon},
};

#[derive(Debug, Clone)]
pub enum VMsg {
    Join(Room),
    /// Ligar para um amigo.
    Call(EndpointId),
    Accept(Room),
    Decline(Room),
    Leave,
    Mute,
    Deaf,
    Tick,
    /// Abre/fecha o cartão de volume de alguém.
    OpenVol(Option<EndpointId>),
    SetVol(EndpointId, f32),
}

/// Estado do mudo/surdo (como no Discord): ensurdecer também silencia o microfone e,
/// ao voltar a ouvir, o microfone volta ao que era antes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MuteState {
    pub muted: bool,
    pub deaf: bool,
    /// Estava mudo antes de ensurdecer?
    pub muted_before_deaf: bool,
}

impl MuteState {
    pub fn toggle_mute(self) -> Self {
        if self.deaf {
            // clicar no microfone ensurdecido = volta a ouvir e a falar
            MuteState { muted: false, deaf: false, muted_before_deaf: false }
        } else {
            MuteState { muted: !self.muted, ..self }
        }
    }

    pub fn toggle_deaf(self) -> Self {
        if self.deaf {
            MuteState { muted: self.muted_before_deaf, deaf: false, muted_before_deaf: false }
        } else {
            MuteState { muted: true, deaf: true, muted_before_deaf: self.muted }
        }
    }

    /// O motor não deve transmitir.
    pub fn silent(&self) -> bool {
        self.muted || self.deaf
    }
}

#[derive(Default)]
pub struct VoiceUi {
    pub engine: Option<Engine>,
    pub levels: Levels,
    /// Minha chamada direta tocando do outro lado desde...
    ring_out: Option<Instant>,
    last_chime: Option<Instant>,
    pub since: Option<Instant>,
    /// A chamada direta chegou a ter os dois (para saber quando o outro desligou).
    dm_connected: bool,
    pub ringing: Vec<(EndpointId, Room)>,
    pub mute: MuteState,
    pub vol_open: Option<EndpointId>,
    shot_vol: bool,
    shot_screen: bool,
}

impl VoiceUi {
    pub fn active(&self) -> bool {
        self.engine.is_some() || !self.ringing.is_empty() || self.ring_out.is_some()
    }
}

/// "Fala" sintética para testes/robôs: sílabas com pausas.
pub fn test_voice() -> Vec<f32> {
    let r = carillon_voice::RATE as usize;
    (0..r * 3)
        .map(|i| {
            let t = i as f32 / r as f32;
            let syl = (t * 3.3).fract();
            let env = if syl < 0.55 { (syl / 0.55 * std::f32::consts::PI).sin() } else { 0.0 };
            let f0 = 130.0 + 25.0 * (t * 1.7).sin();
            env * (1..7).map(|h| (0.32 / h as f32) * (std::f32::consts::TAU * f0 * h as f32 * t).sin()).sum::<f32>()
        })
        .collect()
}

impl App {
    fn me_id(&self) -> Option<EndpointId> {
        self.node.as_ref().and_then(|n| n.user_id())
    }

    pub(crate) fn speaking(&self, u: &EndpointId) -> bool {
        if Some(*u) == self.me_id() {
            return self.vc.levels.me_speaking;
        }
        self.vc.levels.speaking.iter().any(|k| k == u.as_bytes())
    }

    fn ensure_engine(&mut self) -> Result<(), String> {
        if self.vc.engine.is_some() {
            return Ok(());
        }
        let Some(n) = self.node.clone() else { return Err("sem nó".into()) };
        let (input, output) = self.voice_devices();
        let noise = n.flag("voice.noise", true);
        let echo = n.flag("voice.echo", true);
        let synthetic = matches!(input, Input::Samples(_));
        let cfg = carillon_voice::Config {
            input,
            output,
            capture: CaptureOpts { noise_suppression: noise && !synthetic, echo_cancel: echo, ..Default::default() },
            volume: 1.0,
        };
        let n2 = n.clone();
        let engine = Engine::start(cfg, move |p| n2.voice_send(&p)).map_err(|e| format!("{e:#}"))?;
        let e2 = engine.clone();
        n.set_voice_sink(Some(Arc::new(move |u: EndpointId, p: &[u8]| e2.push(*u.as_bytes(), p))));
        engine.set_muted(self.vc.mute.silent());
        engine.set_deafened(self.vc.mute.deaf);
        self.vc.engine = Some(engine);
        self.apply_volumes();
        Ok(())
    }

    /// Microfone e saída escolhidos (ou os de teste).
    fn voice_devices(&self) -> (Input, Output) {
        let n = self.node.as_ref();
        let input = match std::env::var("CARILLON_VOICE_INPUT").as_deref() {
            Ok("silence") => Input::Silence,
            Ok("tone") => Input::Samples(Arc::new(test_voice())),
            _ => Input::Device(n.and_then(|n| n.setting("voice.in")).filter(|s| !s.is_empty())),
        };
        let output = match std::env::var("CARILLON_VOICE_OUTPUT").as_deref() {
            Ok("null") => Output::Null { record: false },
            _ => Output::Device(n.and_then(|n| n.setting("voice.out")).filter(|s| !s.is_empty())),
        };
        (input, output)
    }

    /// Microfone/saída mudaram: troca na hora, sem sair da chamada.
    pub(crate) fn apply_voice_devices(&mut self) {
        let (input, output) = self.voice_devices();
        if let Some(e) = self.vc.engine.clone()
            && let Err(e) = e.set_devices(input, output)
        {
            self.toast(format!("Não consegui trocar o áudio: {e:#}"));
        }
    }

    fn stop_engine(&mut self) {
        if let Some(e) = self.vc.engine.take() {
            e.stop();
        }
        if let Some(n) = &self.node {
            n.set_voice_sink(None);
        }
        self.vc.levels = Levels::default();
    }

    fn chime(&self, k: chime::Kind, vol: f32) {
        if std::env::var("CARILLON_VOICE_OUTPUT").as_deref() == Ok("null") {
            return;
        }
        let dev = self.node.as_ref().and_then(|n| n.setting("voice.out")).filter(|s| !s.is_empty());
        chime::play(k, dev, vol);
    }

    /// Sai da sala (se estiver) sem tocar som.
    pub(crate) fn voice_hangup(&mut self) {
        self.stop_sharing();
        self.stop_cameras();
        self.party_hangup();
        self.sc.show_room = false;
        if let Some(n) = &self.node {
            let _ = n.screen_watch(None);
            n.voice_leave();
        }
        self.stop_engine();
        self.vc.ring_out = None;
        self.vc.since = None;
        self.vc.dm_connected = false;
    }

    pub(crate) fn update_voice(&mut self, m: VMsg) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        match m {
            VMsg::Call(friend) => {
                if !n.is_online(&friend) {
                    let nick = self.nick_of(&friend);
                    self.toast(format!("{nick} está offline agora."));
                    return Task::none();
                }
                if let Some(me) = n.user_id() {
                    return self.update_voice(VMsg::Join(Room::dm(&me, &friend)));
                }
            }
            VMsg::Join(room) | VMsg::Accept(room) => {
                if n.voice_state().room == Some(room) {
                    self.sc.show_room = matches!(room, Room::Channel(..));
                    self.pt.show_music = false;
                    return Task::none();
                }
                if n.voice_state().room.is_some() {
                    self.voice_hangup();
                }
                if let Err(e) = self.ensure_engine() {
                    self.toast(format!("Não consegui abrir o áudio: {e}"));
                    return Task::none();
                }
                if let Err(e) = n.voice_join(room) {
                    self.stop_engine();
                    self.toast(format!("{e:#}"));
                    return Task::none();
                }
                self.vc.since = Some(Instant::now());
                self.vc.dm_connected = false;
                self.sc.show_room = matches!(room, Room::Channel(..)) && std::env::var("CARILLON_START_VIEW").is_err();
                let answering = n.voice_participants(&room).len() > 1;
                self.vc.ring_out = (matches!(room, Room::Dm(..)) && !answering).then(Instant::now);
                self.vc.ringing.retain(|(_, r)| *r != room);
                self.vc.last_chime = None;
                if self.vc.ring_out.is_none() {
                    self.chime(chime::Kind::Join, 0.6);
                }
            }
            VMsg::Decline(room) => {
                n.voice_decline(&room);
                self.vc.ringing.retain(|(_, r)| *r != room);
            }
            VMsg::Leave => {
                let was = n.voice_state().room.is_some();
                self.voice_hangup();
                if was {
                    self.chime(chime::Kind::Leave, 0.6);
                }
            }
            VMsg::Mute | VMsg::Deaf => {
                let m = if matches!(m, VMsg::Mute) { self.vc.mute.toggle_mute() } else { self.vc.mute.toggle_deaf() };
                self.vc.mute = m;
                n.voice_set_flags(m.muted, m.deaf);
                if let Some(e) = &self.vc.engine {
                    e.set_muted(m.silent());
                    e.set_deafened(m.deaf);
                }
            }
            VMsg::OpenVol(u) => self.vc.vol_open = u,
            VMsg::SetVol(u, v) => {
                let v = (v / 5.0).round() * 5.0 / 100.0; // passos de 5%
                let _ = n.set_setting(&vol_key(&u), Some(&format!("{v}")));
                if let Some(e) = &self.vc.engine {
                    e.set_peer_volume(*u.as_bytes(), v);
                }
            }
            VMsg::Tick => {
                // capturas de tela da transmissão
                if !self.vc.shot_screen
                    && let Ok(view) = std::env::var("CARILLON_START_VIEW")
                    && view.starts_with("screen")
                    && n.voice_state().room.is_some()
                {
                    match view.as_str() {
                        "screen-watch" | "screen-full" => {
                            if let Some(l) = self.live_in_room().into_iter().find(|l| !l.me) {
                                self.vc.shot_screen = true;
                                let t = self.update_screen(crate::screen_ui::SMsg::Watch(l.user));
                                if view == "screen-full" {
                                    return Task::batch([t, self.update_screen(crate::screen_ui::SMsg::Fullscreen)]);
                                }
                                return t;
                            }
                        }
                        "screen-share" => {
                            self.vc.shot_screen = true;
                            self.sc.quality = 1;
                            self.sc.share_audio = std::env::var("CARILLON_SHARE_AUDIO").is_ok();
                            return self.update_screen(crate::screen_ui::SMsg::Start);
                        }
                        _ => {
                            self.vc.shot_screen = true;
                            return self.update_screen(crate::screen_ui::SMsg::Open);
                        }
                    }
                }
                if !self.vc.shot_screen
                    && std::env::var("CARILLON_START_VIEW").as_deref() == Ok("party-pick")
                    && n.voice_state().room.is_some()
                {
                    self.vc.shot_screen = true;
                    self.pt.query = std::env::var("CARILLON_PARTY_QUERY").unwrap_or_else(|_| "lofi hip hop".into());
                    let _ = self.update_party(crate::party_ui::PMsg::Open(carillon_core::PartyKind::Music));
                    return self.update_party(crate::party_ui::PMsg::Search);
                }
                // capturas da câmera: abre a sala e liga a minha (fonte de teste)
                if !self.vc.shot_screen
                    && let Ok(view) = std::env::var("CARILLON_START_VIEW")
                    && view.starts_with("camera")
                    && matches!(n.voice_state().room, Some(Room::Channel(..)))
                {
                    self.vc.shot_screen = true;
                    self.sc.show_room = true;
                    self.pt.show_music = false;
                    if view == "camera" {
                        return self.update_screen(crate::screen_ui::SMsg::Camera);
                    }
                }
                // captura de tela do cartão de volume
                if !self.vc.shot_vol
                    && std::env::var("CARILLON_START_VIEW").as_deref() == Ok("voice-vol")
                    && let Some(room) = n.voice_state().room
                    && let Some(p) = n.voice_participants(&room).into_iter().find(|p| !p.me && !p.muted)
                {
                    self.vc.shot_vol = true;
                    self.vc.vol_open = Some(p.user);
                    let _ = n.set_setting(&vol_key(&p.user), Some("0.6"));
                    self.apply_volumes();
                }
                if let Some(e) = &self.vc.engine {
                    self.vc.levels = e.levels();
                    if let Some(err) = self.vc.levels.error.take() {
                        self.toast(format!("Problema no áudio: {err}"));
                    }
                }
                let due = self.vc.last_chime.is_none_or(|t| t.elapsed() > Duration::from_millis(3300));
                if !self.vc.ringing.is_empty() && due {
                    self.vc.last_chime = Some(Instant::now());
                    self.chime(chime::Kind::Ring, 0.8);
                } else if let Some(t) = self.vc.ring_out {
                    if t.elapsed() > Duration::from_secs(40) {
                        self.voice_hangup();
                        self.toast("Ninguém atendeu.");
                    } else if due {
                        self.vc.last_chime = Some(Instant::now());
                        self.chime(chime::Kind::Ring, 0.3);
                    }
                }
            }
        }
        Task::none()
    }

    pub(crate) fn on_voice_event(&mut self, e: Event) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        match e {
            Event::Voice => {
                let mut show = false;
                self.apply_volumes();
                let before: Vec<EndpointId> = self.vc.ringing.iter().map(|(u, _)| *u).collect();
                self.vc.ringing = n.voice_ringing();
                for (u, _) in &self.vc.ringing {
                    if !before.contains(u) {
                        let nick = self.friend(u).map(|f| f.nick.clone()).unwrap_or_default();
                        crate::notify("Carillon", &format!("{nick} está te ligando"));
                        show = true;
                        self.vc.last_chime = None;
                    }
                }
                if let Some(room @ Room::Dm(..)) = n.voice_state().room {
                    let count = n.voice_participants(&room).len();
                    if count >= 2 {
                        if !self.vc.dm_connected {
                            self.vc.since = Some(Instant::now());
                            self.chime(chime::Kind::Join, 0.6);
                        }
                        self.vc.dm_connected = true;
                        self.vc.ring_out = None;
                    } else if self.vc.dm_connected {
                        self.voice_hangup();
                        self.chime(chime::Kind::Leave, 0.6);
                        self.toast("Chamada encerrada.");
                    }
                }
                // a sala sumiu (expulso, canal apagado)
                if n.voice_state().room.is_none() && self.vc.engine.is_some() {
                    self.stop_engine();
                }
                // chamada chegando com o app na bandeja: abre a janela
                if show && self.window.is_none() {
                    return self.show_window();
                }
            }
            Event::CallDeclined { user } => {
                let nick = self.friend(&user).map(|f| f.nick.clone()).unwrap_or_default();
                self.voice_hangup();
                self.toast(format!("{nick} recusou a chamada."));
            }
            _ => {}
        }
        Task::none()
    }

    /// Volume que escolhi para a pessoa (1.0 = normal).
    pub(crate) fn peer_volume(&self, u: &EndpointId) -> f32 {
        self.node.as_ref().and_then(|n| n.setting(&vol_key(u))).and_then(|s| s.parse().ok()).unwrap_or(1.0)
    }

    /// Passa os volumes salvos de quem está na minha sala para o motor.
    fn apply_volumes(&self) {
        let (Some(n), Some(e)) = (&self.node, &self.vc.engine) else { return };
        let Some(room) = n.voice_state().room else { return };
        for p in n.voice_participants(&room) {
            if !p.me {
                e.set_peer_volume(*p.user.as_bytes(), self.peer_volume(&p.user));
            }
        }
    }

    /// Cartão "volume de fulano" (abre ao clicar em alguém na chamada).
    pub(crate) fn volume_card(&self) -> Option<Element<'_, Msg>> {
        let u = self.vc.vol_open?;
        let nick = self.nick_of(&u);
        let pct = (self.peer_volume(&u) * 100.0).round();
        let card = container(
            column![
                row![
                    self.talk_avatar(&u, &nick, 44.0),
                    column![text(nick.clone()).size(16).font(SEMIBOLD), text("Volume da voz (só para você)").size(12).color(MUTED)].spacing(2),
                    space::horizontal(),
                    button(icon(&ICONS.x, 16.0, MUTED)).padding(6).style(btn_ghost).on_press(Msg::V(VMsg::OpenVol(None))),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
                row![
                    icon(if pct == 0.0 { &ICONS.volume_x } else { &ICONS.volume }, 18.0, if pct == 0.0 { BAD } else { MUTED }),
                    slider(0.0f32..=200.0, pct, move |v| Msg::V(VMsg::SetVol(u, v))).step(5.0f32).width(Length::Fill),
                    text(format!("{pct:.0}%")).size(14).font(MEDIUM).width(48).align_x(iced::alignment::Horizontal::Right),
                ]
                .spacing(12)
                .align_y(Alignment::Center),
                row![
                    button(text(if pct == 0.0 { "Silenciada para você" } else { "Silenciar para mim" }).size(13).font(MEDIUM))
                        .padding([7, 12])
                        .style(btn_secondary)
                        .on_press(Msg::V(VMsg::SetVol(u, 0.0))),
                    button(text("Normal (100%)").size(13).font(MEDIUM)).padding([7, 12]).style(btn_secondary).on_press(Msg::V(VMsg::SetVol(u, 100.0))),
                ]
                .spacing(8),
            ]
            .spacing(16),
        )
        .padding(18)
        .width(380)
        .style(modal_card);
        Some(
            iced::widget::mouse_area(container(iced::widget::opaque(card)).center(Length::Fill).style(|_| container::Style {
                background: Some(iced::Color::from_rgba(0.0, 0.0, 0.0, 0.45).into()),
                ..Default::default()
            }))
            .on_press(Msg::V(VMsg::OpenVol(None)))
            .into(),
        )
    }

    // ------------------------------------------------------------ view

    /// Avatar com anel verde quando a pessoa fala.
    pub(crate) fn talk_avatar<'a>(&'a self, u: &EndpointId, nick: &str, size: f32) -> Element<'a, Msg> {
        let me = self.me_id();
        let h = if Some(*u) == me {
            self.me_avatar.as_ref()
        } else {
            self.avatars.get(u).map(|a| &a.1).or_else(|| self.mavatars.get(u).map(|a| &a.1))
        };
        let on = self.speaking(u);
        container(avatar(h, nick, u, size))
            .padding(2)
            .style(move |_| container::Style {
                border: iced::Border { radius: (size / 2.0 + 3.0).into(), width: 2.0, color: if on { GOOD } else { iced::Color::TRANSPARENT } },
                ..Default::default()
            })
            .into()
    }

    pub(crate) fn nick_of(&self, u: &EndpointId) -> String {
        if Some(*u) == self.me_id() {
            return self.me_nick.clone();
        }
        if let Some(f) = self.friend(u) {
            return f.nick.clone();
        }
        self.guilds.iter().find_map(|s| s.members.get(u).map(|m| m.nick.clone())).unwrap_or_else(|| u.fmt_short().to_string())
    }

    /// Participantes de um canal de voz (na lista de canais).
    pub(crate) fn voice_people_owned(&self, people: Vec<Participant>) -> Element<'_, Msg> {
        let mut col = column![].spacing(2).padding(iced::Padding { left: 30.0, top: 2.0, bottom: 4.0, right: 4.0 });
        for p in &people {
            let nick = self.nick_of(&p.user);
            let mut r = row![
                self.talk_avatar(&p.user, &nick, 20.0),
                text(nick.clone())
                    .size(13)
                    .font(MEDIUM)
                    .color(if self.speaking(&p.user) { TEXT } else { MUTED })
                    .wrapping(text::Wrapping::None)
                    .width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if self.is_live(&p.user) {
                r = r.push(if p.me { crate::screen_ui::live_badge() } else { self.watch_badge(p.user) });
            }
            if !p.me && self.peer_volume(&p.user) != 1.0 {
                let v = self.peer_volume(&p.user);
                let e: Element<_> = if v == 0.0 { icon(&ICONS.volume_x, 13.0, BAD).into() } else { text(format!("{:.0}%", v * 100.0)).size(11).color(FAINT).into() };
                r = r.push(e);
            }
            if p.deaf {
                r = r.push(icon(&ICONS.headphone_off, 13.0, BAD));
            } else if p.muted {
                r = r.push(icon(&ICONS.mic_off, 13.0, BAD));
            }
            let mut b = button(r).padding([2, 4]).width(Length::Fill).style(btn_ghost);
            if !p.me {
                b = b.on_press(Msg::V(VMsg::OpenVol(Some(p.user))));
            }
            col = col.push(tooltip(b, container(text(if p.me { "Você" } else { "Clique para ajustar o volume" }).size(12)).padding([5, 9]).style(toast), tooltip::Position::Right));
        }
        col.into()
    }

    fn room_label(&self, room: &Room) -> (String, String) {
        match room {
            Room::Channel(g, c) => {
                let s = self.guilds.iter().find(|s| s.id == *g);
                let ch = s.and_then(|s| s.channels.iter().find(|x| x.id == *c)).map(|c| c.name.clone()).unwrap_or_default();
                (ch, s.map(|s| s.name.clone()).unwrap_or_default())
            }
            Room::Dm(..) => {
                let other = self.me_id().and_then(|me| room.other(&me));
                ("Chamada".into(), other.map(|u| self.nick_of(&u)).unwrap_or_default())
            }
        }
    }

    fn elapsed(&self) -> String {
        let s = self.vc.since.map(|t| t.elapsed().as_secs()).unwrap_or(0);
        format!("{:02}:{:02}", s / 60, s % 60)
    }

    /// Cartão "voz conectada" acima do painel do usuário.
    pub(crate) fn voice_panel(&self) -> Option<Element<'_, Msg>> {
        let st = self.node.as_ref()?.voice_state();
        let room = st.room?;
        let (a, b) = self.room_label(&room);
        let (title, color) = if self.vc.ring_out.is_some() { ("Chamando…".to_string(), ACCENT) } else { (format!("Voz conectada · {}", self.elapsed()), GOOD) };
        let mic = (self.vc.levels.mic * 100.0) as u16;
        let cam = self.sc.camera.is_some();
        let sharing = self.sc.sharer.is_some();
        let wide = |ic: &'static iced::widget::svg::Handle, label: &'static str, on: bool, m: Msg| -> Element<'static, Msg> {
            button(
                row![icon(ic, 16.0, if on { GOOD } else { TEXT }), text(label).size(12).font(MEDIUM).color(if on { GOOD } else { TEXT })]
                    .spacing(6)
                    .align_y(Alignment::Center),
            )
            .width(Length::Fill)
            .padding([6, 8])
            .style(btn_secondary)
            .on_press(m)
            .into()
        };
        Some(
            container(
                column![
                    row![
                        icon(&ICONS.signal, 18.0, color),
                        column![
                            text(title).size(13).font(SEMIBOLD).color(color).wrapping(text::Wrapping::None),
                            text(format!("{a} / {b}")).size(12).color(MUTED).wrapping(text::Wrapping::None),
                            meter(mic, self.vc.levels.me_speaking, 3.0)
                        ]
                        .spacing(2)
                        .width(Length::Fill),
                        tooltip(
                            button(icon(&ICONS.phone_off, 17.0, BAD)).padding(7).style(btn_ghost).on_press(Msg::V(VMsg::Leave)),
                            container(text("Desconectar").size(12)).padding([5, 9]).style(toast),
                            tooltip::Position::Top,
                        ),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                    row![
                        {
                            let st = self.node.as_ref().and_then(|n| n.party()).and_then(|p| p.state);
                            let video = st.as_ref().is_some_and(|s| s.kind == carillon_core::PartyKind::Video);
                            if video && !self.pt.joined {
                                wide(&ICONS.play, "Entrar", true, Msg::P(crate::party_ui::PMsg::Join))
                            } else {
                                let kind = st.map(|s| s.kind).unwrap_or(carillon_core::PartyKind::Music);
                                wide(&ICONS.sparkles, "Atividades", self.party_in(), Msg::P(crate::party_ui::PMsg::Open(kind)))
                            }
                        },
                        wide(if cam { &ICONS.video } else { &ICONS.video_off }, "Câmera", cam, Msg::S(crate::screen_ui::SMsg::Camera)),
                        wide(
                            if sharing { &ICONS.screen_off } else { &ICONS.screen_share },
                            if sharing { "Parar" } else { "Tela" },
                            sharing,
                            Msg::S(if sharing { crate::screen_ui::SMsg::Stop } else { crate::screen_ui::SMsg::Open })
                        ),
                    ]
                    .spacing(8),
                    match self.music_mini() {
                        Some(m) => m,
                        None => space().into(),
                    },
                ]
                .spacing(8),
            )
            .padding([8, 12])
            .style(bg(USER_PANEL))
            .into(),
        )
    }

    /// Botões de mudo/surdo do painel do usuário.
    pub(crate) fn mute_buttons(&self) -> Element<'_, Msg> {
        let st = self.vc.mute;
        let muted = st.silent();
        row![
            tooltip(
                button(icon(if muted { &ICONS.mic_off } else { &ICONS.mic }, 17.0, if muted { BAD } else { MUTED }))
                    .padding(7)
                    .style(btn_ghost)
                    .on_press(Msg::V(VMsg::Mute)),
                container(text(if muted { "Tirar mudo" } else { "Mudo" }).size(12)).padding([5, 9]).style(toast),
                tooltip::Position::Top,
            ),
            tooltip(
                button(icon(if st.deaf { &ICONS.headphone_off } else { &ICONS.headphones }, 17.0, if st.deaf { BAD } else { MUTED }))
                    .padding(7)
                    .style(btn_ghost)
                    .on_press(Msg::V(VMsg::Deaf)),
                container(text(if st.deaf { "Voltar a ouvir" } else { "Ensurdecer" }).size(12)).padding([5, 9]).style(toast),
                tooltip::Position::Top,
            ),
        ]
        .spacing(0)
        .into()
    }

    /// Cartão de chamada chegando (canto inferior direito).
    pub(crate) fn incoming_call(&self) -> Option<Element<'_, Msg>> {
        let (u, room) = *self.vc.ringing.first()?;
        let nick = self.nick_of(&u);
        let av = self.avatars.get(&u).map(|a| &a.1);
        let card = container(
            column![
                row![
                    avatar(av, &nick, &u, 52.0),
                    column![
                        text(nick.clone()).size(17).font(SEMIBOLD),
                        row![icon(&ICONS.phone_in, 14.0, GOOD), text("está te ligando…").size(13).color(MUTED)].spacing(6).align_y(Alignment::Center),
                    ]
                    .spacing(3)
                ]
                .spacing(14)
                .align_y(Alignment::Center),
                row![
                    button(row![icon(&ICONS.phone_off, 16.0, TEXT), text("Recusar").size(14).font(SEMIBOLD)].spacing(8).align_y(Alignment::Center))
                        .padding([9, 16])
                        .style(btn_danger)
                        .on_press(Msg::V(VMsg::Decline(room))),
                    button(row![icon(&ICONS.phone, 16.0, ACCENT_INK), text("Atender").size(14).font(SEMIBOLD).color(ACCENT_INK)].spacing(8).align_y(Alignment::Center))
                        .padding([9, 18])
                        .style(btn_good)
                        .on_press(Msg::V(VMsg::Accept(room))),
                ]
                .spacing(10)
            ]
            .spacing(14),
        )
        .padding(18)
        .width(320)
        .style(modal_card);
        Some(
            container(card)
                .width(Length::Fill)
                .height(Length::Fill)
                .align_x(iced::alignment::Horizontal::Right)
                .align_y(iced::alignment::Vertical::Bottom)
                .padding(iced::Padding { right: 24.0, bottom: 90.0, ..Default::default() })
                .into(),
        )
    }

    /// Faixa de chamada no topo da conversa direta.
    pub(crate) fn call_strip(&self, friend: &EndpointId) -> Option<Element<'_, Msg>> {
        let n = self.node.as_ref()?;
        let me = n.user_id()?;
        let room = Room::dm(&me, friend);
        if n.voice_state().room != Some(room) {
            return None;
        }
        let people = n.voice_participants(&room);
        let cams = !n.media_live(carillon_core::MediaKind::Camera, &room).is_empty();
        let mut avs = row![].spacing(18).align_y(Alignment::Center);
        for u in [me, *friend] {
            if cams {
                avs = avs.push(self.person_tile(u, 300.0, 169.0));
                continue;
            }
            let nick = self.nick_of(&u);
            let here = people.iter().any(|p| p.user == u);
            let a = self.talk_avatar(&u, &nick, 64.0);
            let mut label = row![text(nick).size(13).color(if here { TEXT } else { FAINT })].spacing(5).align_y(Alignment::Center);
            if u != me && here {
                let v = self.peer_volume(&u);
                if v != 1.0 {
                    label = label.push(text(format!("{:.0}%", v * 100.0)).size(11).color(FAINT));
                }
            }
            let cell = column![a, label].spacing(6).align_x(Alignment::Center);
            avs = avs.push(if u != me && here {
                let b: Element<_> = tooltip(
                    button(cell).padding(4).style(btn_ghost).on_press(Msg::V(VMsg::OpenVol(Some(u)))),
                    container(text("Ajustar volume").size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Bottom,
                )
                .into();
                b
            } else {
                container(cell).padding(4).into()
            });
        }
        let live = self.dm_live(&room);
        let mut live_row = row![].spacing(10).align_y(Alignment::Center);
        if let Some(l) = live.iter().find(|l| !l.me) {
            live_row = live_row.push(crate::screen_ui::live_badge()).push(text(format!("{} está compartilhando a tela", self.nick_of(&l.user))).size(13).color(MUTED)).push(self.watch_button(l.user));
        } else if live.iter().any(|l| l.me) {
            live_row = live_row.push(crate::screen_ui::live_badge()).push(text("Você está compartilhando a tela").size(13).color(MUTED));
        }
        let sharing = self.sc.sharer.is_some();
        let share_btn = button(container(icon(if sharing { &ICONS.screen_off } else { &ICONS.screen_share }, 20.0, if sharing { BAD } else { TEXT })).center(44))
            .padding(0)
            .style(btn_secondary)
            .on_press(Msg::S(if sharing { crate::screen_ui::SMsg::Stop } else { crate::screen_ui::SMsg::Open }));
        let status = if self.vc.ring_out.is_some() { "Chamando…".to_string() } else { format!("Em chamada · {}", self.elapsed()) };
        let st = self.vc.mute;
        let round = |ic: &iced::widget::svg::Handle, color: iced::Color, m: VMsg, danger: bool| {
            button(container(icon(ic, 20.0, color)).center(44))
                .padding(0)
                .style(if danger { btn_danger } else { btn_secondary })
                .on_press(Msg::V(m))
        };
        Some(
            container(
                column![
                    avs,
                    text(status).size(13).color(if self.vc.ring_out.is_some() { ACCENT } else { GOOD }),
                    live_row,
                    match self.party_banner() {
                        Some(b) => b,
                        None => space().into(),
                    },
                    match self.music_mini() {
                        Some(m) => container(m).max_width(420).into(),
                        None => Element::from(space()),
                    },
                    row![
                        round(if st.muted || st.deaf { &ICONS.mic_off } else { &ICONS.mic }, if st.muted || st.deaf { BAD } else { TEXT }, VMsg::Mute, false),
                        round(if st.deaf { &ICONS.headphone_off } else { &ICONS.headphones }, if st.deaf { BAD } else { TEXT }, VMsg::Deaf, false),
                        {
                            let cam = self.sc.camera.is_some();
                            button(container(icon(if cam { &ICONS.video } else { &ICONS.video_off }, 20.0, if cam { GOOD } else { TEXT })).center(44))
                                .padding(0)
                                .style(btn_secondary)
                                .on_press(Msg::S(crate::screen_ui::SMsg::Camera))
                        },
                        share_btn,
                        button(container(icon(&ICONS.sparkles, 20.0, TEXT)).center(44))
                            .padding(0)
                            .style(btn_secondary)
                            .on_press(Msg::P(crate::party_ui::PMsg::Open(carillon_core::PartyKind::Music))),
                        round(&ICONS.phone_off, TEXT, VMsg::Leave, true),
                    ]
                    .spacing(12)
                ]
                .spacing(12)
                .align_x(Alignment::Center),
            )
            .padding([18, 12])
            .width(Length::Fill)
            .align_x(iced::alignment::Horizontal::Center)
            .style(bg(RAIL))
            .into(),
        )
    }
}

/// Barra de nível do microfone (0..100).
pub(crate) fn meter<'a>(level: u16, on: bool, h: f32) -> Element<'a, Msg> {
    let level = level.min(100);
    row![
        container(space()).width(Length::FillPortion(level.max(1))).height(h).style(panel(if on { GOOD } else { FAINT }, h / 2.0)),
        container(space()).width(Length::FillPortion((100 - level).max(1))).height(h).style(panel(LINE, h / 2.0)),
    ]
    .width(Length::Fill)
    .into()
}

fn vol_key(u: &EndpointId) -> String {
    format!("voice.vol.{u}")
}

#[cfg(test)]
mod tests {
    use super::MuteState;

    #[test]
    fn ensurdecer_e_voltar_devolve_o_microfone() {
        let m = MuteState::default();
        let d = m.toggle_deaf();
        assert!(d.deaf && d.muted && d.silent());
        let back = d.toggle_deaf();
        assert!(!back.deaf && !back.muted && !back.silent(), "o bug do Luis: voltava mudo");
        // estava mudo antes: continua mudo
        let m = MuteState::default().toggle_mute().toggle_deaf().toggle_deaf();
        assert!(m.muted && !m.deaf);
        // clicar no microfone ensurdecido tira os dois
        let m = MuteState::default().toggle_mute().toggle_deaf().toggle_mute();
        assert!(!m.muted && !m.deaf);
    }
}
