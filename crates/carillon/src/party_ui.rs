//! Atividades da sala na interface: assistir junto (vídeo) e ouvir junto (música).
//! Busca no YouTube / YouTube Music, fila que todos mexem, player sincronizado.

use std::{collections::HashMap, sync::Arc, time::Instant};

use carillon_core::{Event, PartyItem, PartyKind, PartyState};
use carillon_watch::{Player, Resolved, Status, search::Hit};
use iced::{
    Alignment, ContentFit, Element, Length, Task,
    widget::{button, column, container, image, row, scrollable, space, text, text_input, tooltip},
};

use crate::{App, Msg, style::*, ui::*};

/// Chave do som do vídeo/música no mixer da voz.
pub const PARTY_KEY: [u8; 32] = *b"carillon/assistir-junto/som\0\0\0\0\0";

#[derive(Debug, Clone)]
pub enum PMsg {
    /// Cartão de busca (vídeo ou música).
    Open(PartyKind),
    Close,
    Tab(PartyKind),
    Query(String),
    Search,
    Searched(u64, Result<Vec<Hit>, String>),
    Thumb(String, Option<Vec<u8>>),
    /// Tocar agora (troca o que está passando).
    Play(Hit),
    /// Pôr no fim da fila.
    Enqueue(Hit),
    Remove(usize),
    MoveUp(usize),
    Skip,
    /// Entrar no que a sala está vendo/ouvindo.
    Join,
    /// Parar de ver/ouvir (só eu).
    Leave,
    /// Encerrar para todos.
    End,
    Toggle,
    SeekDrag(f32),
    SeekRelease,
    Back10,
    Fwd10,
    Volume(f32),
    /// Tela da música (fila, capa) no centro.
    ShowMusic(bool),
    /// Atividade ocupando a área toda (true) ou no topo, com o chat embaixo (false).
    Expand(bool),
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
    pub tab: PartyKind,
    pub query: String,
    searching: bool,
    search_gen: u64,
    pub results: Vec<Hit>,
    pub error: Option<String>,
    /// Capas já baixadas (URL → imagem; None = falhou).
    thumbs: HashMap<String, Option<image::Handle>>,
    /// Quero ver o vídeo da sala (vale até sair da sala).
    pub joined: bool,
    /// Saí da música (por padrão todo mundo ouve).
    pub music_left: bool,
    pub show_music: bool,
    pub expanded: bool,
    pub player: Option<Arc<Player>>,
    /// Item sendo aberto (ID, geração).
    opening: Option<(String, u64)>,
    generation: u64,
    pub picture: Option<(image::Allocation, u32, u32)>,
    pending: bool,
    next: Option<carillon_watch::Frame>,
    seek_drag: Option<f32>,
    cache: HashMap<String, Resolved>,
    announced: Option<String>,
    log_at: Option<Instant>,
    /// Última revisão em que eu avancei a fila (não avança duas vezes).
    advanced_rev: u64,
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

fn thumb_of(id: &str) -> String {
    carillon_watch::search::thumb_url(id)
}

impl App {
    fn party_volume(&self) -> f32 {
        self.node.as_ref().and_then(|n| n.setting("party.vol")).and_then(|s| s.parse().ok()).unwrap_or(1.0)
    }

    fn party_state(&self) -> Option<PartyState> {
        self.node.as_ref()?.party()?.now()
    }

    /// Estou dentro da atividade da sala?
    pub(crate) fn party_in(&self) -> bool {
        match self.party_state().map(|s| s.kind) {
            Some(PartyKind::Video) => self.pt.joined,
            Some(PartyKind::Music) => !self.pt.music_left,
            None => false,
        }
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
        self.pt.music_left = false;
        self.pt.choosing = false;
        self.pt.show_music = false;
    }

    /// Mudou o estado da sala: abre, troca, sincroniza ou fecha o player.
    pub(crate) fn party_sync(&mut self) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        let party = n.party();
        let Some(st) = party.as_ref().and_then(|p| p.now()) else {
            self.stop_party_player();
            self.pt.show_music = false;
            return Task::none();
        };
        let mut tasks = vec![self.want_thumbs(std::iter::once(&st.current).chain(&st.queue).map(|i| thumb_of(&i.id)).collect())];
        if !self.party_in() {
            self.stop_party_player();
            return Task::batch(tasks);
        }
        let audio_only = st.kind == PartyKind::Music;
        if let Some(p) = &self.pt.player
            && p.media.id == st.current.id
            && p.media.video.is_none() == audio_only
        {
            p.set(st.playing, st.pos_ms);
            tracing::info!("assistir: sala diz {} em {} ms; player em {} ms", if st.playing { "tocando" } else { "pausado" }, st.pos_ms, p.position());
            return Task::batch(tasks);
        }
        if self.pt.opening.as_ref().is_some_and(|(id, _)| *id == st.current.id) {
            return Task::batch(tasks);
        }
        // outro item: abre
        self.stop_party_player();
        let generation = self.pt.generation;
        self.pt.opening = Some((st.current.id.clone(), generation));
        let key = format!("{}{}", st.current.id, if audio_only { "/a" } else { "/v" });
        if let Some(r) = self.pt.cache.get(&key).cloned() {
            tasks.push(Task::done(Msg::P(PMsg::Opened(generation, Ok(ResolvedBox(Box::new(r)))))));
            return Task::batch(tasks);
        }
        let id = st.current.id.clone();
        tasks.push(Task::future(async move {
            let r = tokio::task::spawn_blocking(move || carillon_watch::resolve(&id, if audio_only { 0 } else { 1080 })).await;
            let r = match r {
                Ok(Ok(r)) => Ok(ResolvedBox(Box::new(r))),
                Ok(Err(e)) => Err(format!("{e:#}")),
                Err(e) => Err(e.to_string()),
            };
            Msg::P(PMsg::Opened(generation, r))
        }));
        Task::batch(tasks)
    }

    /// Baixa as capas que faltam.
    fn want_thumbs(&mut self, urls: Vec<String>) -> Task<Msg> {
        let mut t = Vec::new();
        for u in urls {
            if self.pt.thumbs.contains_key(&u) {
                continue;
            }
            self.pt.thumbs.insert(u.clone(), None);
            t.push(Task::future(async move {
                let u2 = u.clone();
                let r = tokio::task::spawn_blocking(move || carillon_watch::search::image(&u2).ok()).await.ok().flatten();
                Msg::P(PMsg::Thumb(u, r))
            }));
        }
        Task::batch(t)
    }

    fn thumb(&self, url: &str) -> Option<image::Handle> {
        self.pt.thumbs.get(url).cloned().flatten()
    }

    fn allocate_party(&mut self, f: carillon_watch::Frame) -> Task<Msg> {
        self.pt.pending = true;
        let (w, h, g) = (f.width, f.height, self.pt.generation);
        image::allocate(image::Handle::from_rgba(w, h, f.rgba)).map(move |r| Msg::P(PMsg::Allocated(g, r, w, h)))
    }

    /// Manda um estado novo para a sala.
    fn party_put(&mut self, st: Option<PartyState>) {
        let Some(n) = self.node.clone() else { return };
        if let (Some(s), Some(p)) = (&st, &self.pt.player)
            && p.media.id == s.current.id
        {
            p.set(s.playing, s.pos_ms);
        }
        if let Err(e) = n.party_set(st) {
            self.toast(format!("{e:#}"));
        }
    }

    /// Pausar/pular dentro do item atual.
    fn party_push(&mut self, playing: bool, pos: u64) {
        let Some(mut s) = self.party_state() else { return };
        s.playing = playing;
        s.pos_ms = pos.min(s.current.duration_ms);
        self.party_put(Some(s));
    }

    fn item_of(&self, h: &Hit) -> PartyItem {
        PartyItem {
            id: h.id.clone(),
            title: h.title.clone(),
            artist: h.artist.clone(),
            duration_ms: h.duration_ms,
            added_by: self.node.as_ref().and_then(|n| n.user_id()).map(|u| *u.as_bytes()).unwrap_or([0; 32]),
        }
    }

    pub(crate) fn update_party(&mut self, m: PMsg) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        match m {
            PMsg::Open(kind) => {
                if n.voice_state().room.is_none() {
                    self.toast("Entre numa chamada ou canal de voz para assistir ou ouvir junto.");
                    return Task::none();
                }
                self.pt.choosing = true;
                self.pt.tab = kind;
                self.pt.error = None;
                return iced::widget::operation::focus(iced::widget::Id::new("party-search"));
            }
            PMsg::Close => self.pt.choosing = false,
            PMsg::Tab(k) => {
                if self.pt.tab != k {
                    self.pt.tab = k;
                    self.pt.results.clear();
                    if !self.pt.query.trim().is_empty() {
                        return self.update_party(PMsg::Search);
                    }
                }
            }
            PMsg::Query(s) => {
                self.pt.query = s;
                self.pt.error = None;
            }
            PMsg::Search => {
                let q = self.pt.query.trim().to_string();
                if q.is_empty() {
                    return Task::none();
                }
                self.pt.searching = true;
                self.pt.error = None;
                self.pt.search_gen += 1;
                let (g, kind) = (self.pt.search_gen, self.pt.tab);
                return Task::future(async move {
                    let r = tokio::task::spawn_blocking(move || -> anyhow::Result<Vec<Hit>> {
                        // link colado: um resultado só
                        if let Some(id) = carillon_watch::parse_id(&q) {
                            let r = carillon_watch::resolve(&id, 0)?;
                            return Ok(vec![Hit { id: r.id.clone(), title: r.title, artist: r.channel, duration_ms: r.duration_ms, thumb: Some(thumb_of(&r.id)) }]);
                        }
                        match kind {
                            PartyKind::Video => carillon_watch::search::videos(&q),
                            PartyKind::Music => carillon_watch::search::tracks(&q),
                        }
                    })
                    .await;
                    Msg::P(PMsg::Searched(
                        g,
                        match r {
                            Ok(Ok(v)) => Ok(v),
                            Ok(Err(e)) => Err(format!("{e:#}")),
                            Err(e) => Err(e.to_string()),
                        },
                    ))
                });
            }
            PMsg::Searched(g, r) => {
                if g != self.pt.search_gen {
                    return Task::none();
                }
                self.pt.searching = false;
                match r {
                    Ok(v) => {
                        if v.is_empty() {
                            self.pt.error = Some("Nada encontrado.".into());
                        }
                        let urls = v.iter().filter_map(|h| h.thumb.clone()).collect();
                        self.pt.results = v;
                        return self.want_thumbs(urls);
                    }
                    Err(e) => self.pt.error = Some(format!("A busca falhou: {e}")),
                }
            }
            PMsg::Thumb(u, b) => {
                self.pt.thumbs.insert(u, b.map(image::Handle::from_bytes));
            }
            PMsg::Play(h) => {
                let kind = self.pt.tab;
                let queue = self.party_state().filter(|s| s.kind == kind).map(|s| s.queue).unwrap_or_default();
                let st = PartyState { kind, current: self.item_of(&h), playing: true, pos_ms: 0, queue };
                match kind {
                    PartyKind::Video => self.pt.joined = true,
                    PartyKind::Music => {
                        self.pt.music_left = false;
                        self.pt.show_music = true;
                    }
                }
                self.pt.choosing = false;
                self.party_put(Some(st));
                return self.party_sync();
            }
            PMsg::Enqueue(h) => {
                let item = self.item_of(&h);
                match self.party_state() {
                    Some(mut s) if s.kind == self.pt.tab => {
                        if s.queue.len() >= carillon_core::PARTY_QUEUE_MAX {
                            self.toast("A fila está cheia.");
                            return Task::none();
                        }
                        s.queue.push(item);
                        self.toast(format!("Na fila: {}", h.title));
                        self.party_put(Some(s));
                    }
                    // nada tocando (ou outra atividade): toca já
                    _ => return self.update_party(PMsg::Play(h)),
                }
            }
            PMsg::Remove(i) => {
                if let Some(mut s) = self.party_state()
                    && i < s.queue.len()
                {
                    s.queue.remove(i);
                    self.party_put(Some(s));
                }
            }
            PMsg::MoveUp(i) => {
                if let Some(mut s) = self.party_state()
                    && i > 0
                    && i < s.queue.len()
                {
                    s.queue.swap(i, i - 1);
                    self.party_put(Some(s));
                }
            }
            PMsg::Skip => {
                if let Some(s) = self.party_state() {
                    self.party_put(s.advanced());
                    return self.party_sync();
                }
            }
            PMsg::Join => {
                match self.party_state().map(|s| s.kind) {
                    Some(PartyKind::Video) => {
                        self.pt.joined = true;
                        // assistindo uma tela? o vídeo toma o palco
                        if self.sc.watching() {
                            let _ = n.screen_watch(None);
                        }
                    }
                    Some(PartyKind::Music) => {
                        self.pt.music_left = false;
                    }
                    None => {}
                }
                return self.party_sync();
            }
            PMsg::Leave => {
                match self.party_state().map(|s| s.kind) {
                    Some(PartyKind::Music) => {
                        self.pt.music_left = true;
                        self.pt.show_music = false;
                    }
                    _ => self.pt.joined = false,
                }
                self.stop_party_player();
            }
            PMsg::End => {
                self.party_put(None);
                self.stop_party_player();
                self.pt.show_music = false;
            }
            PMsg::Toggle => {
                if let Some(s) = self.party_state() {
                    let pos = self.pt.player.as_ref().map(|p| p.position()).unwrap_or(s.pos_ms);
                    self.party_push(!s.playing, pos);
                }
            }
            PMsg::SeekDrag(v) => self.pt.seek_drag = Some(v),
            PMsg::SeekRelease => {
                if let (Some(v), Some(s)) = (self.pt.seek_drag.take(), self.party_state()) {
                    self.party_push(s.playing, v as u64);
                }
            }
            PMsg::Back10 | PMsg::Fwd10 => {
                if let Some(s) = self.party_state() {
                    let pos = s.pos_ms as i64 + if matches!(m, PMsg::Back10) { -10_000 } else { 10_000 };
                    self.party_push(s.playing, pos.max(0) as u64);
                }
            }
            PMsg::Volume(v) => {
                let v = (v / 5.0).round() * 5.0 / 100.0;
                let _ = n.set_setting("party.vol", Some(&v.to_string()));
                if let Some(e) = &self.vc.engine {
                    e.set_peer_volume(PARTY_KEY, v);
                }
            }
            PMsg::ShowMusic(v) => {
                self.pt.show_music = v;
                if !v {
                    self.pt.expanded = false;
                }
            }
            PMsg::Expand(v) => self.pt.expanded = v,
            PMsg::Opened(g, r) => {
                if self.pt.opening.as_ref().is_none_or(|(_, og)| *og != g) {
                    return Task::none();
                }
                self.pt.opening = None;
                match r {
                    Ok(r) => {
                        let r = *r.0;
                        let Some(st) = self.party_state() else { return Task::none() };
                        if st.current.id != r.id {
                            return self.party_sync();
                        }
                        let key = format!("{}{}", r.id, if r.video.is_none() { "/a" } else { "/v" });
                        self.pt.cache.insert(key, r.clone());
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
                        let p = Player::open(r, st.pos_ms, st.playing, audio);
                        self.pt.player = Some(Arc::new(p));
                    }
                    Err(e) => {
                        self.toast(format!("Não deu para abrir: {e}"));
                        match self.party_state().map(|s| s.kind) {
                            Some(PartyKind::Music) => self.pt.music_left = true,
                            _ => self.pt.joined = false,
                        }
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
                        self.toast(format!("Parou: {e}"));
                        self.stop_party_player();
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

    /// A cada segundo: acabou o item? passa para o próximo da fila (qualquer um da sala
    /// faz; todos chegam no mesmo estado e a revisão maior vale).
    pub(crate) fn party_tick(&mut self) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        let Some(p) = n.party() else { return Task::none() };
        let Some(st) = p.now() else { return Task::none() };
        let ended_here = self.pt.player.as_ref().is_some_and(|pl| pl.media.id == st.current.id && pl.status() == Status::Ended);
        let ended = st.playing && st.current.duration_ms > 0 && (st.pos_ms + 300 >= st.current.duration_ms || ended_here);
        if ended && self.pt.advanced_rev != p.rev {
            self.pt.advanced_rev = p.rev;
            tracing::info!("assistir: acabou {}; próximo da fila", st.current.title);
            self.party_put(st.advanced());
            return self.party_sync();
        }
        Task::none()
    }

    pub(crate) fn on_party_event(&mut self, e: Event) -> Task<Msg> {
        if !matches!(e, Event::Party) {
            return Task::none();
        }
        // capturas de tela: entra sozinho
        if std::env::var("CARILLON_START_VIEW").is_ok_and(|v| v.starts_with("party") || v.starts_with("music")) && !self.pt.joined {
            self.pt.joined = true;
            if std::env::var("CARILLON_START_VIEW").is_ok_and(|v| v.starts_with("music")) {
                self.pt.show_music = true;
            }
            // "...-chat": abre o canal de texto (a atividade fica no topo)
            if std::env::var("CARILLON_START_VIEW").is_ok_and(|v| v.ends_with("-chat"))
                && let Some(g) = self.guilds.first().map(|g| g.id)
                && let Some(ch) = self.state(&g).and_then(|s| s.text_channels().next().map(|c| c.id))
            {
                return self.open_view(crate::View::Channel(g, ch)).chain(self.party_sync());
            }
        }
        // alguém começou algo novo: avisa
        if let Some(n) = &self.node
            && let Some(p) = n.party()
            && let Some(s) = &p.state
            && self.pt.announced.as_deref() != Some(s.current.id.as_str())
        {
            let first = self.pt.announced.is_none();
            self.pt.announced = Some(s.current.id.clone());
            if Some(p.by) != n.user_id() {
                let who = self.nick_of(&p.by);
                match s.kind {
                    PartyKind::Video if !self.pt.joined && first => {
                        self.toast(format!("{who} colocou um vídeo para a sala: {}. Clique em \"Entrar\" no painel de voz para assistir junto.", s.current.title))
                    }
                    PartyKind::Music if first => self.toast(format!("🎵 {who} colocou música: {} — {}", s.current.title, s.current.artist)),
                    _ => {}
                }
            }
        }
        self.party_sync()
    }

    // ------------------------------------------------------------ telas

    fn cover<'a>(&self, url: &str, w: f32, h: f32) -> Element<'a, Msg> {
        match self.thumb(url) {
            Some(i) => container(image(i).width(w).height(h).content_fit(ContentFit::Cover)).width(w).height(h).clip(true).style(panel(CARD2, 6.0)).into(),
            None => container(icon(&ICONS.music, (h * 0.4).min(28.0), FAINT)).center_x(w).center_y(h).style(panel(CARD2, 6.0)).into(),
        }
    }

    /// Cartão de busca.
    pub(crate) fn party_card(&self) -> Option<Element<'_, Msg>> {
        if !self.pt.choosing {
            return None;
        }
        let tab = |k: PartyKind, ic: &'static iced::widget::svg::Handle, label: &'static str| {
            let on = self.pt.tab == k;
            button(row![icon(ic, 15.0, if on { ACCENT_INK } else { TEXT }), text(label).size(13).font(SEMIBOLD).color(if on { ACCENT_INK } else { TEXT })].spacing(7).align_y(Alignment::Center))
                .padding([7, 14])
                .style(if on { btn_primary } else { btn_secondary })
                .on_press(Msg::P(PMsg::Tab(k)))
        };
        let music = self.pt.tab == PartyKind::Music;
        let current = self.party_state();
        let same = current.as_ref().is_some_and(|s| s.kind == self.pt.tab);
        let mut list = column![].spacing(6);
        for h in &self.pt.results {
            let (tw, th) = if music { (44.0, 44.0) } else { (78.0, 44.0) };
            let thumb = h.thumb.as_deref().map(|u| self.cover(u, tw, th)).unwrap_or_else(|| self.cover("", tw, th));
            list = list.push(
                container(
                    row![
                        thumb,
                        column![
                            text(h.title.clone()).size(13).font(MEDIUM).wrapping(text::Wrapping::None),
                            text(format!("{} · {}", h.artist, fmt_time(h.duration_ms))).size(12).color(MUTED).wrapping(text::Wrapping::None),
                        ]
                        .spacing(2)
                        .width(Length::Fill)
                        .clip(true),
                        tooltip(
                            button(icon(&ICONS.play, 15.0, ACCENT_INK)).padding(8).style(btn_primary).on_press(Msg::P(PMsg::Play(h.clone()))),
                            container(text("Tocar agora").size(12)).padding([5, 9]).style(toast),
                            tooltip::Position::Top,
                        ),
                        tooltip(
                            button(icon(&ICONS.plus, 15.0, TEXT)).padding(8).style(btn_secondary).on_press(Msg::P(PMsg::Enqueue(h.clone()))),
                            container(text(if same { "Pôr na fila" } else { "Tocar (nada na fila ainda)" }).size(12)).padding([5, 9]).style(toast),
                            tooltip::Position::Top,
                        ),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                )
                .padding(6)
                .style(panel(CARD, 8.0)),
            );
        }
        let body: Element<_> = if self.pt.searching {
            container(text("Buscando…").size(13).color(MUTED)).padding(18).center_x(Length::Fill).into()
        } else if self.pt.results.is_empty() {
            container(
                text(if music {
                    "Busque uma música ou artista (YouTube Music), ou cole um link. Todo mundo na sala ouve junto, cada um no próprio PC."
                } else {
                    "Busque um vídeo ou cole um link do YouTube. Cada um assiste no próprio computador, em sincronia: quem pausar ou pular, pausa e pula para todos."
                })
                .size(13)
                .color(MUTED),
            )
            .padding([10, 2])
            .into()
        } else {
            scrollable(list).spacing(6).height(Length::Fixed(380.0)).style(scroll).into()
        };
        let card = container(
            column![
                row![
                    icon(&ICONS.sparkles, 22.0, ACCENT),
                    text("Atividades").size(18).font(SEMIBOLD),
                    space::horizontal(),
                    button(icon(&ICONS.x, 16.0, MUTED)).padding(6).style(btn_ghost).on_press(Msg::P(PMsg::Close)),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                row![tab(PartyKind::Music, &ICONS.music, "Ouvir música"), tab(PartyKind::Video, &ICONS.clapperboard, "Assistir vídeo")].spacing(8),
                row![
                    text_input(if music { "Música, artista ou link…" } else { "Vídeo ou link do YouTube…" }, &self.pt.query)
                        .id(iced::widget::Id::new("party-search"))
                        .on_input(|s| Msg::P(PMsg::Query(s)))
                        .on_submit(Msg::P(PMsg::Search))
                        .padding(10)
                        .size(14),
                    button(icon(&ICONS.search, 16.0, ACCENT_INK)).padding(11).style(btn_primary).on_press(Msg::P(PMsg::Search)),
                ]
                .spacing(8),
                match &self.pt.error {
                    Some(e) => Element::from(text(e.clone()).size(12).color(BAD)),
                    None => space().into(),
                },
                body,
            ]
            .spacing(12),
        )
        .padding(22)
        .width(600)
        .style(modal_card);
        Some(iced::widget::mouse_area(container(iced::widget::opaque(card)).center(Length::Fill)).on_press(Msg::P(PMsg::Close)).into())
    }

    /// Faixa "Fulano colocou X — Entrar" para quem ainda não está dentro.
    pub(crate) fn party_banner(&self) -> Option<Element<'_, Msg>> {
        let n = self.node.as_ref()?;
        let p = n.party()?;
        let s = p.state.as_ref()?;
        if self.party_in() || s.kind == PartyKind::Music {
            return None;
        }
        let who = if Some(p.by) == n.user_id() { "Você".to_string() } else { self.nick_of(&p.by) };
        Some(
            container(
                row![
                    icon(&ICONS.clapperboard, 18.0, ACCENT),
                    column![text(format!("{who} colocou um vídeo para a sala")).size(12).color(MUTED), text(s.current.title.clone()).size(14).font(SEMIBOLD).wrapping(text::Wrapping::None),]
                        .spacing(2)
                        .width(Length::Fill),
                    button(row![icon(&ICONS.play, 15.0, ACCENT_INK), text("Assistir junto").size(13).font(SEMIBOLD).color(ACCENT_INK)].spacing(6).align_y(Alignment::Center))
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

    /// Mini player da música (painel de voz).
    pub(crate) fn music_mini(&self) -> Option<Element<'_, Msg>> {
        let s = self.party_state().filter(|s| s.kind == PartyKind::Music)?;
        let inside = self.party_in();
        let small = |ic: &'static iced::widget::svg::Handle, m: Msg| button(icon(ic, 15.0, TEXT)).padding(6).style(btn_ghost).on_press(m);
        let status = match self.pt.player.as_ref().map(|p| p.status()) {
            _ if !inside => "você saiu da música".to_string(),
            Some(Status::Loading) | None => "carregando…".to_string(),
            Some(Status::Buffering) => "carregando…".to_string(),
            _ => format!("{} / {}", fmt_time(s.pos_ms), fmt_time(s.current.duration_ms)),
        };
        let info = button(
            row![
                self.cover(&thumb_of(&s.current.id), 34.0, 34.0),
                column![
                    text(s.current.title.clone()).size(12).font(SEMIBOLD).wrapping(text::Wrapping::None),
                    text(format!("{} · {status}", s.current.artist)).size(11).color(MUTED).wrapping(text::Wrapping::None),
                ]
                .spacing(1)
                .width(Length::Fill)
                .clip(true),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        )
        .padding(2)
        .width(Length::Fill)
        .style(btn_ghost)
        .on_press(Msg::P(PMsg::ShowMusic(!self.pt.show_music)));
        let controls: Element<_> = if inside {
            row![
                small(if s.playing { &ICONS.pause } else { &ICONS.play }, Msg::P(PMsg::Toggle)),
                small(&ICONS.skip_forward, Msg::P(PMsg::Skip)),
            ]
            .into()
        } else {
            small(&ICONS.play, Msg::P(PMsg::Join)).into()
        };
        Some(container(row![info, controls].spacing(4).align_y(Alignment::Center)).padding([4, 6]).style(panel(CARD, 8.0)).into())
    }

    /// Lista da fila (música e vídeo).
    fn queue_list(&self, s: &PartyState, compact: bool) -> Element<'_, Msg> {
        let mut col = column![].spacing(6);
        if s.queue.is_empty() {
            col = col.push(text("A fila está vazia. Use \"Adicionar\" para pôr mais.").size(12).color(FAINT));
        }
        for (i, it) in s.queue.iter().enumerate() {
            let by = carillon_core::UserId::from_bytes(&it.added_by).ok().map(|u| self.nick_of(&u)).unwrap_or_default();
            let cov = if compact { self.cover(&thumb_of(&it.id), 40.0, 40.0) } else { self.cover(&thumb_of(&it.id), 44.0, 44.0) };
            col = col.push(
                container(
                    row![
                        text(format!("{}", i + 1)).size(12).color(FAINT).width(18),
                        cov,
                        column![
                            text(it.title.clone()).size(13).font(MEDIUM).wrapping(text::Wrapping::None),
                            text(format!("{} · {} · por {by}", it.artist, fmt_time(it.duration_ms))).size(11).color(MUTED).wrapping(text::Wrapping::None),
                        ]
                        .spacing(1)
                        .width(Length::Fill)
                        .clip(true),
                        button(icon(&ICONS.arrow_up, 13.0, if i > 0 { MUTED } else { FAINT })).padding(5).style(btn_ghost).on_press_maybe((i > 0).then_some(Msg::P(PMsg::MoveUp(i)))),
                        button(icon(&ICONS.x, 13.0, MUTED)).padding(5).style(btn_ghost).on_press(Msg::P(PMsg::Remove(i))),
                    ]
                    .spacing(8)
                    .align_y(Alignment::Center),
                )
                .padding(5)
                .style(panel(CARD, 8.0)),
            );
        }
        scrollable(col).spacing(6).height(Length::Fill).style(scroll).into()
    }

    fn party_controls(&self, s: &PartyState, stacked: bool) -> Element<'_, Msg> {
        let pos = self.pt.seek_drag.map(|x| x as u64).or_else(|| self.pt.player.as_ref().map(|p| p.position())).unwrap_or(s.pos_ms);
        let dur = s.current.duration_ms.max(1);
        let vol = self.party_volume();
        let buttons = row![
            button(icon(&ICONS.rotate_ccw, 16.0, TEXT)).padding(8).style(btn_ghost).on_press(Msg::P(PMsg::Back10)),
            button(container(icon(if s.playing { &ICONS.pause } else { &ICONS.play }, 18.0, ACCENT_INK)).center(36))
                .padding(0)
                .style(btn_primary)
                .on_press(Msg::P(PMsg::Toggle)),
            button(icon(&ICONS.rotate_cw, 16.0, TEXT)).padding(8).style(btn_ghost).on_press(Msg::P(PMsg::Fwd10)),
            tooltip(
                button(icon(&ICONS.skip_forward, 16.0, TEXT)).padding(8).style(btn_ghost).on_press(Msg::P(PMsg::Skip)),
                container(text(if s.queue.is_empty() { "Encerrar (fila vazia)" } else { "Próximo da fila" }).size(12)).padding([5, 9]).style(toast),
                tooltip::Position::Top,
            ),
        ]
        .spacing(12)
        .align_y(Alignment::Center);
        let time = text(format!("{} / {}", fmt_time(pos), fmt_time(dur))).size(13).font(MEDIUM).wrapping(text::Wrapping::None);
        let seek = iced::widget::slider(0.0f32..=dur as f32, pos.min(dur) as f32, |x| Msg::P(PMsg::SeekDrag(x)))
            .on_release(Msg::P(PMsg::SeekRelease))
            .step(1000.0f32)
            .width(Length::Fill);
        let volume = row![
            icon(if vol == 0.0 { &ICONS.volume_x } else { &ICONS.volume }, 16.0, MUTED),
            iced::widget::slider(0.0f32..=200.0, vol * 100.0, |x| Msg::P(PMsg::Volume(x))).step(5.0f32).width(90),
        ]
        .spacing(8)
        .align_y(Alignment::Center);
        if stacked {
            column![row![time, seek].spacing(12).align_y(Alignment::Center), row![buttons, space::horizontal(), volume].align_y(Alignment::Center)].spacing(8).into()
        } else {
            row![buttons, time, seek, volume].spacing(12).align_y(Alignment::Center).into()
        }
    }

    /// Palco do vídeo (com a fila ao lado).
    pub(crate) fn party_stage(&self) -> Option<Element<'_, Msg>> {
        let n = self.node.as_ref()?;
        let party = n.party()?;
        let s = party.now()?;
        if s.kind != PartyKind::Video || !self.pt.joined {
            return None;
        }
        let player = self.pt.player.as_ref();
        let status = player.map(|p| p.status()).unwrap_or(Status::Loading);
        let pic: Element<_> = match &self.pt.picture {
            Some((a, _, _)) => image(a.handle().clone()).width(Length::Fill).height(Length::Fill).content_fit(ContentFit::Contain).into(),
            None => container(column![icon(&ICONS.clapperboard, 40.0, FAINT), text("Carregando o vídeo…").size(14).color(MUTED)].spacing(10).align_x(Alignment::Center))
                .center(Length::Fill)
                .into(),
        };
        let overlay: Element<_> = match status {
            Status::Buffering if self.pt.picture.is_some() => container(container(text("Carregando…").size(13)).padding([6, 12]).style(toast)).center(Length::Fill).into(),
            _ => space().into(),
        };
        let who = if Some(party.by) == n.user_id() { "você".to_string() } else { self.nick_of(&party.by) };
        let quality = player.map(|p| format!("{}p", p.media.height)).unwrap_or_default();
        let header = container(
            row![
                icon(&ICONS.clapperboard, 20.0, ACCENT),
                container(
                    column![
                        text(s.current.title.clone()).size(15).font(SEMIBOLD).wrapping(text::Wrapping::None),
                        text(format!("{} · assistindo junto · última ação: {who}", player.map(|p| p.media.channel.clone()).unwrap_or_else(|| s.current.artist.clone())))
                            .size(12)
                            .color(MUTED)
                            .wrapping(text::Wrapping::None),
                    ]
                    .spacing(2)
                )
                .width(Length::Fill)
                .clip(true),
                text(quality).size(12).color(FAINT),
                {
                    // no topo (compacto): só ícones, para o título caber
                    let compact = !self.pt.expanded && !self.sc.fullscreen;
                    let ib = |ic: &'static iced::widget::svg::Handle, label: &'static str, tip: &'static str, m: Msg, danger: bool| -> Element<'_, Msg> {
                        let inner: Element<_> = if compact {
                            icon(ic, 16.0, if danger { BAD } else { TEXT }).into()
                        } else {
                            row![icon(ic, 14.0, if danger { BAD } else { TEXT }), text(label).size(13).font(MEDIUM)].spacing(6).align_y(Alignment::Center).into()
                        };
                        tooltip(
                            button(inner).padding(if compact { [8, 8] } else { [7, 12] }).style(if danger { btn_danger } else { btn_secondary }).on_press(m),
                            container(text(tip).size(12)).padding([5, 9]).style(toast),
                            tooltip::Position::Bottom,
                        )
                        .into()
                    };
                    let ex = self.pt.expanded;
                    row![
                        ib(&ICONS.plus, "Adicionar", "Adicionar vídeo (agora ou na fila)", Msg::P(PMsg::Open(PartyKind::Video)), false),
                        ib(
                            if ex { &ICONS.minimize } else { &ICONS.maximize },
                            if ex { "Recolher" } else { "Expandir" },
                            if ex { "Voltar a mostrar o chat embaixo" } else { "Ocupar a área toda (o chat fica escondido)" },
                            Msg::P(PMsg::Expand(!ex)),
                            false
                        ),
                        ib(
                            &ICONS.monitor,
                            if self.sc.fullscreen { "Sair da tela cheia" } else { "Tela cheia" },
                            if self.sc.fullscreen { "Sair da tela cheia (Esc)" } else { "Tela cheia" },
                            Msg::S(crate::screen_ui::SMsg::Fullscreen),
                            false
                        ),
                        ib(&ICONS.x, "Sair do vídeo", "Parar de assistir (só você)", Msg::P(PMsg::Leave), false),
                        ib(&ICONS.phone_off, "Encerrar", "Encerrar o vídeo para todos", Msg::P(PMsg::End), true),
                    ]
                    .spacing(8)
                },
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([10, 16])
        .style(bg(MAIN));
        let video = iced::widget::stack![container(pic).width(Length::Fill).height(Length::Fill).style(bg(iced::Color::BLACK)), overlay];
        let middle: Element<_> = if s.queue.is_empty() || self.sc.fullscreen || !self.pt.expanded {
            video.into()
        } else {
            row![
                video,
                container(column![text(format!("A SEGUIR · {}", s.queue.len())).size(11).font(SEMIBOLD).color(FAINT), self.queue_list(&s, true)].spacing(10))
                    .padding(12)
                    .width(300)
                    .height(Length::Fill)
                    .style(bg(RAIL)),
            ]
            .into()
        };
        let controls = container(self.party_controls(&s, false)).padding([10, 16]).style(bg(MAIN));
        Some(column![header, middle, controls].into())
    }

    /// Tela da música: capa, controles e a fila.
    pub(crate) fn music_view(&self) -> Option<Element<'_, Msg>> {
        if !self.pt.show_music {
            return None;
        }
        let n = self.node.as_ref()?;
        let party = n.party()?;
        let s = party.now()?;
        if s.kind != PartyKind::Music {
            return None;
        }
        let inside = self.party_in();
        let who = if Some(party.by) == n.user_id() { "você".to_string() } else { self.nick_of(&party.by) };
        let added = carillon_core::UserId::from_bytes(&s.current.added_by).ok().map(|u| self.nick_of(&u)).unwrap_or_default();
        let status = match self.pt.player.as_ref().map(|p| p.status()) {
            _ if !inside => "Você saiu da música (os outros continuam ouvindo).",
            Some(Status::Loading) | Some(Status::Buffering) | None => "Carregando…",
            Some(Status::Paused) => "Pausado",
            _ => "Tocando para a sala",
        };
        let header = container(
            row![
                icon(&ICONS.music, 20.0, ACCENT),
                text("Ouvindo junto").size(16).font(SEMIBOLD).wrapping(text::Wrapping::None),
                container(text(format!("última ação: {who}")).size(12).color(MUTED).wrapping(text::Wrapping::None)).width(Length::Fill).clip(true),
                button(row![icon(&ICONS.plus, 14.0, TEXT), text("Adicionar").size(13).font(MEDIUM)].spacing(6).align_y(Alignment::Center))
                    .padding([7, 12])
                    .style(btn_secondary)
                    .on_press(Msg::P(PMsg::Open(PartyKind::Music))),
                if inside {
                    tooltip(
                        button(text("Sair").size(13).font(MEDIUM)).padding([7, 12]).style(btn_secondary).on_press(Msg::P(PMsg::Leave)),
                        container(text("Parar de ouvir (só você)").size(12)).padding([5, 9]).style(toast),
                        tooltip::Position::Bottom,
                    )
                    .into()
                } else {
                    Element::from(button(text("Ouvir").size(13).font(SEMIBOLD).color(ACCENT_INK)).padding([7, 12]).style(btn_primary).on_press(Msg::P(PMsg::Join)))
                },
                tooltip(
                    button(text("Encerrar").size(13).font(MEDIUM)).padding([7, 12]).style(btn_danger).on_press(Msg::P(PMsg::End)),
                    container(text("Parar a música e limpar a fila para todos").size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Bottom,
                ),
                self.expand_button(),
                tooltip(
                    button(icon(&ICONS.x, 16.0, MUTED)).padding(7).style(btn_ghost).on_press(Msg::P(PMsg::ShowMusic(false))),
                    container(text("Esconder (a música continua; o mini player fica no painel de voz)").size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Bottom,
                ),
            ]
            .spacing(10)
            .align_y(Alignment::Center),
        )
        .padding([12, 18])
        .width(Length::Fill)
        .style(header_bar);
        let side = if self.pt.expanded { 168.0 } else { 96.0 };
        let now = row![
            self.cover(&thumb_of(&s.current.id), side, side),
            column![
                text(s.current.title.clone()).size(22).font(SEMIBOLD),
                text(s.current.artist.clone()).size(15).color(MUTED),
                text(format!("{status} · posta por {added}")).size(12).color(FAINT),
                space().height(6),
                container(self.party_controls(&s, true)).width(Length::Fill),
            ]
            .spacing(6)
            .width(Length::Fill),
        ]
        .spacing(20)
        .align_y(Alignment::Center);
        if !self.pt.expanded {
            // no topo, compacta: o chat continua embaixo
            let next: Element<_> = match s.queue.first() {
                Some(nx) => text(format!("A seguir: {} — {}{}", nx.title, nx.artist, if s.queue.len() > 1 { format!(" (+{} na fila)", s.queue.len() - 1) } else { String::new() }))
                    .size(12)
                    .color(FAINT)
                    .wrapping(text::Wrapping::None)
                    .into(),
                None => text("Fila vazia: use \"Adicionar\" para pôr mais.").size(12).color(FAINT).into(),
            };
            return Some(column![header, container(column![now, next].spacing(8)).padding([12, 18])].into());
        }
        let queue = column![text(format!("A SEGUIR · {}", s.queue.len())).size(11).font(SEMIBOLD).color(FAINT), self.queue_list(&s, false)].spacing(10).width(Length::Fill);
        Some(column![header, container(column![now, queue].spacing(22)).padding(22).height(Length::Fill)].into())
    }

    fn expand_button(&self) -> Element<'_, Msg> {
        let ex = self.pt.expanded;
        tooltip(
            button(row![icon(if ex { &ICONS.minimize } else { &ICONS.maximize }, 15.0, TEXT), text(if ex { "Recolher" } else { "Expandir" }).size(13).font(MEDIUM)].spacing(6).align_y(Alignment::Center))
                .padding([7, 12])
                .style(btn_secondary)
                .on_press(Msg::P(PMsg::Expand(!ex))),
            container(text(if ex { "Voltar a mostrar o chat embaixo" } else { "Ocupar a área toda (o chat fica escondido)" }).size(12)).padding([5, 9]).style(toast),
            tooltip::Position::Bottom,
        )
        .into()
    }
}
