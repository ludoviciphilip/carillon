//! Vídeo no nó: tela compartilhada e câmera. Quem está transmitindo em cada sala,
//! quem assiste quem e o transporte dos quadros H.264 (e do som da tela).
//!
//! Cada quadro vai num stream QUIC unidirecional próprio (perder um não trava os
//! outros), só para quem pediu para assistir. Cada quadro diz de qual depende
//! (`prev`); quem recebe entrega na ordem certa e, se faltar um, pede um quadro-chave.
//! O som da tela vai em datagramas (como a voz), também só para quem assiste.
//! O nó não codifica nada: o app passa quadros prontos (`carillon-screen`).
//!
//! Compatibilidade: a tela usa os mesmos quadros de antes (`ScreenLive`...); a câmera
//! tem os seus (`CameraLive`...), que versões antigas simplesmente ignoram.

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;

use super::*;
use crate::guild::perm;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenInfo {
    pub width: u16,
    pub height: u16,
    pub fps: u8,
}

/// O que se transmite.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum MediaKind {
    Screen,
    Camera,
}

impl MediaKind {
    fn tag(self) -> u8 {
        match self {
            MediaKind::Screen => STREAM_SCREEN,
            MediaKind::Camera => STREAM_CAMERA,
        }
    }

    fn live(self, room: Room, info: Option<ScreenInfo>) -> Wire {
        match self {
            MediaKind::Screen => Wire::ScreenLive { room, info },
            MediaKind::Camera => Wire::CameraLive { room, info },
        }
    }

    fn watch(self, room: Room, on: bool) -> Wire {
        match self {
            MediaKind::Screen => Wire::ScreenWatch { room, on },
            MediaKind::Camera => Wire::CameraWatch { room, on },
        }
    }

    fn key(self) -> Wire {
        match self {
            MediaKind::Screen => Wire::ScreenKey,
            MediaKind::Camera => Wire::CameraKey,
        }
    }
}

/// Quem está transmitindo numa sala.
#[derive(Debug, Clone)]
pub struct Live {
    pub user: UserId,
    pub info: ScreenInfo,
    pub me: bool,
}

pub type ScreenSink = Arc<dyn Fn(UserId, Vec<u8>) + Send + Sync>;

/// O que a rede diz a quem transmite, a cada quadro.
#[derive(Debug, Clone, Copy, Default)]
pub struct SendReport {
    pub want_key: bool,
    pub congested: bool,
    pub watchers: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
struct FrameHdr {
    seq: u32,
    /// Quadro de que este depende (None = quadro-chave).
    prev: Option<u32>,
}

pub(super) struct Watcher {
    user: UserId,
    inflight: Arc<AtomicUsize>,
    last: Option<u32>,
    need_key: bool,
}

/// Reordenação do lado de quem assiste (uma por transmissão assistida).
pub(super) struct Watching {
    user: UserId,
    last: Option<u32>,
    buf: BTreeMap<u32, (Option<u32>, Vec<u8>)>,
    gap_since: Option<Instant>,
    last_key_req: Option<Instant>,
}

impl Watching {
    fn new(user: UserId) -> Self {
        Watching { user, last: None, buf: BTreeMap::new(), gap_since: None, last_key_req: None }
    }
}

/// Estado de vídeo do nó.
#[derive(Default)]
pub(super) struct Media {
    me: HashMap<MediaKind, (Room, ScreenInfo)>,
    peers: HashMap<(DeviceId, MediaKind), (UserId, Room, ScreenInfo)>,
    watchers: HashMap<(DeviceId, MediaKind), Watcher>,
    watching: HashMap<(DeviceId, MediaKind), Watching>,
    sinks: HashMap<MediaKind, ScreenSink>,
    audio_sink: Option<ScreenSink>,
}

/// Quadros na rua por espectador antes de considerar a conexão dele entupida.
const MAX_INFLIGHT: usize = 4;
const MAX_FRAME: usize = 16 << 20;
pub(super) const STREAM_SCREEN: u8 = b'S';
pub(super) const STREAM_CAMERA: u8 = b'C';
pub(super) const DGRAM_SCREEN_AUDIO: u8 = b'A';

impl Node {
    fn media(&self) -> std::sync::MutexGuard<'_, Media> {
        self.inner.media.lock().unwrap()
    }

    // ------------------------------------------------------------ consultas

    /// Quem está transmitindo `kind` na sala (eu incluso).
    pub fn media_live(&self, kind: MediaKind, room: &Room) -> Vec<Live> {
        let me = self.user_id();
        let m = self.media();
        let mut v = Vec::new();
        if let Some((r, info)) = m.me.get(&kind)
            && r == room
            && let Some(me) = me
        {
            v.push(Live { user: me, info: *info, me: true });
        }
        for ((_, k), (u, r, info)) in &m.peers {
            if *k == kind && r == room && !v.iter().any(|l: &Live| l.user == *u) {
                v.push(Live { user: *u, info: *info, me: false });
            }
        }
        v.sort_by_key(|l| (!l.me, *l.user.as_bytes()));
        v
    }

    pub fn media_sharing(&self, kind: MediaKind) -> Option<ScreenInfo> {
        self.media().me.get(&kind).map(|x| x.1)
    }

    /// Quem está me assistindo.
    pub fn media_watchers(&self, kind: MediaKind) -> Vec<UserId> {
        let mut v: Vec<UserId> = self.media().watchers.iter().filter(|((_, k), _)| *k == kind).map(|(_, w)| w.user).collect();
        v.sort();
        v.dedup();
        v
    }

    /// Quem estou assistindo.
    pub fn media_watching(&self, kind: MediaKind) -> Vec<UserId> {
        let mut v: Vec<UserId> = self.media().watching.iter().filter(|((_, k), _)| *k == kind).map(|(_, w)| w.user).collect();
        v.sort();
        v.dedup();
        v
    }

    // atalhos da tela (uma transmissão assistida por vez)
    pub fn screen_live(&self, room: &Room) -> Vec<Live> {
        self.media_live(MediaKind::Screen, room)
    }
    pub fn screen_sharing(&self) -> Option<ScreenInfo> {
        self.media_sharing(MediaKind::Screen)
    }
    pub fn screen_watchers(&self) -> Vec<UserId> {
        self.media_watchers(MediaKind::Screen)
    }
    pub fn screen_watching(&self) -> Option<UserId> {
        self.media_watching(MediaKind::Screen).first().copied()
    }
    pub fn screen_start(&self, info: ScreenInfo) -> Result<()> {
        self.media_start(MediaKind::Screen, info)
    }
    pub fn screen_stop(&self) {
        self.media_stop(MediaKind::Screen)
    }
    pub fn screen_send(&self, seq: u32, key: bool, data: Vec<u8>) -> SendReport {
        self.media_send(MediaKind::Screen, seq, key, data)
    }
    pub fn set_screen_sink(&self, sink: Option<ScreenSink>) {
        self.set_media_sink(MediaKind::Screen, sink)
    }
    /// Assiste a tela de alguém (ou para, com None): uma por vez.
    pub fn screen_watch(&self, user: Option<UserId>) -> Result<()> {
        for u in self.media_watching(MediaKind::Screen) {
            if Some(u) != user {
                let _ = self.media_watch(MediaKind::Screen, u, false);
            }
        }
        match user {
            Some(u) => self.media_watch(MediaKind::Screen, u, true),
            None => {
                self.emit(Event::Screen);
                Ok(())
            }
        }
    }
    pub fn screen_request_key(&self) {
        for u in self.media_watching(MediaKind::Screen) {
            self.media_request_key(MediaKind::Screen, u);
        }
    }

    // ------------------------------------------------------------ transmitir

    /// Começa a transmitir na sala de voz em que estou.
    pub fn media_start(&self, kind: MediaKind, info: ScreenInfo) -> Result<()> {
        let me = self.user_id().context("crie sua conta antes")?;
        let room = self.voice_state().room.context("entre numa chamada ou canal de voz antes")?;
        if let Room::Channel(g, _) = room {
            let s = self.guild(&g).context("guilda desconhecida")?;
            ensure!(s.can(&me, perm::SPEAK), "você não tem permissão para falar nem transmitir neste canal");
        }
        self.media().me.insert(kind, (room, info));
        self.media_announce(kind, room, Some(info));
        self.emit(Event::Screen);
        Ok(())
    }

    pub fn media_stop(&self, kind: MediaKind) {
        let old = {
            let mut m = self.media();
            m.watchers.retain(|(_, k), _| *k != kind);
            m.me.remove(&kind)
        };
        if let Some((room, _)) = old {
            self.media_announce(kind, room, None);
            self.emit(Event::Screen);
        }
    }

    fn media_announce(&self, kind: MediaKind, room: Room, info: Option<ScreenInfo>) {
        let sessions: Vec<Session> = self.inner.sessions.lock().unwrap().values().filter(|s| s.alive()).cloned().collect();
        for s in sessions {
            if self.voice_audience(&room, &s) {
                let _ = s.tx.send(kind.live(room, info));
            }
        }
    }

    /// Alguém assistindo está esperando um quadro-chave? (Com a tela parada nenhum quadro
    /// sai, então o pedido não volta pelo `SendReport`: quem compartilha consulta aqui.)
    pub fn media_needs_key(&self, kind: MediaKind) -> bool {
        self.media().watchers.iter().any(|((_, k), w)| *k == kind && w.need_key)
    }

    /// Manda um quadro codificado para quem está assistindo. Espectadores por túnel do
    /// mesmo relay com o mesmo cabeçalho recebem por UM stream (o relay copia): é isso
    /// que deixa a tela caber em salas grandes.
    pub fn media_send(&self, kind: MediaKind, seq: u32, key: bool, data: Vec<u8>) -> SendReport {
        let sessions = self.inner.sessions.lock().unwrap().clone();
        let mut m = self.media();
        let Some((room, _)) = m.me.get(&kind).copied() else { return SendReport::default() };
        let data = bytes::Bytes::from(data);
        let mut rep = SendReport::default();
        m.watchers.retain(|(d, _), _| sessions.get(d).is_some_and(|s| s.alive()));
        // (relay ou o próprio aparelho, cabeçalho) → destinos
        let mut groups: Vec<(Option<DeviceId>, FrameHdr, Vec<(Session, Arc<AtomicUsize>)>)> = Vec::new();
        for ((dev, k), w) in m.watchers.iter_mut() {
            if *k != kind {
                continue;
            }
            rep.watchers += 1;
            if w.need_key && !key {
                rep.want_key = true;
                continue;
            }
            if w.inflight.load(Ordering::Relaxed) >= MAX_INFLIGHT {
                // não está dando conta: pula e recomeça do próximo quadro-chave
                w.need_key = true;
                rep.want_key = true;
                rep.congested = true;
                continue;
            }
            let hdr = FrameHdr { seq, prev: if key { None } else { w.last } };
            w.last = Some(seq);
            if key {
                w.need_key = false;
            }
            let Some(s) = sessions.get(dev).cloned() else { continue };
            let relay = match &s.conn {
                crate::link::Link::Tunnel(t) => Some(t.relay_device),
                crate::link::Link::Direct(_) => None,
            };
            match groups.iter_mut().find(|(r, h, _)| relay.is_some() && *r == relay && *h == hdr) {
                Some(g) => g.2.push((s, w.inflight.clone())),
                None => groups.push((relay, hdr, vec![(s, w.inflight.clone())])),
            }
        }
        for (relay, hdr, targets) in groups {
            for (_, inflight) in &targets {
                inflight.fetch_add(1, Ordering::Relaxed);
            }
            let data = data.clone();
            let (rid, tag) = (room.id(), kind.tag());
            self.inner.rt.spawn(async move {
                let r = async {
                    let mut st = if relay.is_some() && targets.len() > 1 {
                        let crate::link::Link::Tunnel(t) = &targets[0].0.conn else { unreachable!() };
                        let mut st = t.relay.open_uni().await?;
                        let mut h = vec![crate::link::MULTI_STREAM, targets.len().min(255) as u8];
                        for (s, _) in targets.iter().take(255) {
                            h.extend_from_slice(s.device.as_bytes());
                        }
                        st.write_all(&h).await?;
                        st
                    } else {
                        targets[0].0.conn.open_uni().await?
                    };
                    let h = postcard::to_stdvec(&hdr)?;
                    let mut head = Vec::with_capacity(16 + h.len());
                    head.push(tag);
                    head.extend_from_slice(&rid);
                    head.extend_from_slice(&(h.len() as u32).to_be_bytes());
                    head.extend_from_slice(&h);
                    st.write_all(&head).await?;
                    st.write_all(&data).await?;
                    st.finish()?;
                    st.stopped().await.ok();
                    anyhow::Ok(())
                }
                .await;
                if let Err(e) = r {
                    debug!("quadro de vídeo: {e:#}");
                }
                for (_, inflight) in &targets {
                    inflight.fetch_sub(1, Ordering::Relaxed);
                }
            });
        }
        rep
    }

    /// Som da tela (pacote Opus) para quem assiste a minha tela.
    pub fn screen_audio_send(&self, packet: &[u8]) {
        let sessions = self.inner.sessions.lock().unwrap().clone();
        let m = self.media();
        let Some((room, _)) = m.me.get(&MediaKind::Screen).copied() else { return };
        let mut d = Vec::with_capacity(packet.len() + 9);
        d.push(DGRAM_SCREEN_AUDIO);
        d.extend_from_slice(&room.id());
        d.extend_from_slice(packet);
        let d = bytes::Bytes::from(d);
        let live: Vec<Session> = m
            .watchers
            .keys()
            .filter(|(_, k)| *k == MediaKind::Screen)
            .filter_map(|(dev, _)| sessions.get(dev).filter(|s| s.alive()).cloned())
            .collect();
        drop(m);
        self.send_datagram_many(&live, d);
    }

    // ------------------------------------------------------------ assistir

    pub fn set_media_sink(&self, kind: MediaKind, sink: Option<ScreenSink>) {
        let mut m = self.media();
        match sink {
            Some(s) => m.sinks.insert(kind, s),
            None => m.sinks.remove(&kind),
        };
    }

    /// Recebe o som da tela de quem estou assistindo.
    pub fn set_screen_audio_sink(&self, sink: Option<ScreenSink>) {
        self.media().audio_sink = sink;
    }

    /// Começa/para de assistir a transmissão `kind` de alguém da minha sala.
    pub fn media_watch(&self, kind: MediaKind, user: UserId, on: bool) -> Result<()> {
        let room = self.voice_state().room;
        let devs: Vec<DeviceId> = {
            let m = self.media();
            if on {
                let room = room.context("entre na chamada para assistir")?;
                m.peers.iter().filter(|((_, k), (u, r, _))| *k == kind && *u == user && *r == room).map(|((d, _), _)| *d).collect()
            } else {
                m.watching.iter().filter(|((_, k), w)| *k == kind && w.user == user).map(|((d, _), _)| *d).collect()
            }
        };
        ensure!(!on || !devs.is_empty(), "essa pessoa não está transmitindo");
        let sessions = self.inner.sessions.lock().unwrap().clone();
        for d in devs {
            {
                let mut m = self.media();
                if on {
                    m.watching.entry((d, kind)).or_insert_with(|| Watching::new(user));
                } else {
                    m.watching.remove(&(d, kind));
                }
            }
            if let (Some(room), Some(s)) = (room, sessions.get(&d)) {
                let _ = s.tx.send(kind.watch(room, on));
            }
        }
        self.emit(Event::Screen);
        Ok(())
    }

    /// O decodificador se perdeu: pede um quadro-chave.
    pub fn media_request_key(&self, kind: MediaKind, user: UserId) {
        let devs: Vec<DeviceId> = {
            let mut m = self.media();
            m.watching
                .iter_mut()
                .filter(|((_, k), w)| *k == kind && w.user == user)
                .filter_map(|((d, _), w)| {
                    if w.last_key_req.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
                        return None;
                    }
                    w.last_key_req = Some(Instant::now());
                    w.last = None;
                    w.buf.clear();
                    Some(*d)
                })
                .collect()
        };
        let sessions = self.inner.sessions.lock().unwrap();
        for d in devs {
            if let Some(s) = sessions.get(&d) {
                let _ = s.tx.send(kind.key());
            }
        }
    }

    // ------------------------------------------------------------ rede

    pub(super) fn screen_session_start(&self, s: &Session) {
        let mine: Vec<(MediaKind, Room, ScreenInfo)> = self.media().me.iter().map(|(k, (r, i))| (*k, *r, *i)).collect();
        for (kind, room, info) in mine {
            if self.voice_audience(&room, s) {
                let _ = s.tx.send(kind.live(room, Some(info)));
            }
        }
        let n = self.clone();
        let sess = s.clone();
        tokio::spawn(async move {
            while let Ok(mut recv) = sess.conn.accept_uni().await {
                let n = n.clone();
                let sess = sess.clone();
                tokio::spawn(async move {
                    let r = async {
                        let kind = match recv.read_u8().await? {
                            STREAM_SCREEN => MediaKind::Screen,
                            STREAM_CAMERA => MediaKind::Camera,
                            // túneis do modo relay
                            crate::link::TO => {
                                n.relay_uni(sess.device, false, recv);
                                return anyhow::Ok(());
                            }
                            crate::link::MULTI_STREAM => {
                                n.relay_uni(sess.device, true, recv);
                                return anyhow::Ok(());
                            }
                            crate::link::FROM => {
                                n.tunnel_uni(sess.device, recv);
                                return anyhow::Ok(());
                            }
                            _ => return anyhow::Ok(()),
                        };
                        let mut rid = [0u8; 8];
                        recv.read_exact(&mut rid).await?;
                        let hl = recv.read_u32().await? as usize;
                        ensure!(hl < 1024, "cabeçalho grande demais");
                        let mut h = vec![0u8; hl];
                        recv.read_exact(&mut h).await?;
                        let hdr: FrameHdr = postcard::from_bytes(&h)?;
                        let data = recv.read_to_end(MAX_FRAME).await?;
                        n.media_frame(&sess, kind, rid, hdr, data);
                        Ok(())
                    }
                    .await;
                    if let Err(e) = r {
                        debug!("quadro recebido: {e:#}");
                    }
                });
            }
        });
    }

    pub(super) fn screen_session_end(&self, device: &DeviceId) {
        let changed = {
            let mut m = self.media();
            let before = m.peers.len() + m.watchers.len() + m.watching.len();
            m.peers.retain(|(d, _), _| d != device);
            m.watchers.retain(|(d, _), _| d != device);
            m.watching.retain(|(d, _), _| d != device);
            before != m.peers.len() + m.watchers.len() + m.watching.len()
        };
        if changed {
            self.emit(Event::Screen);
        }
    }

    /// Depois de mudanças de sala (minha ou dos outros): limpa o que não vale mais.
    pub(super) fn screen_prune(&self) {
        let my_room = self.voice_state().room;
        let peers = self.inner.voice_peers.lock().unwrap().clone();
        let in_room = |d: &DeviceId, room: &Room| peers.get(d).is_some_and(|(_, st)| st.room.as_ref() == Some(room));
        // eu saí da sala em que transmitia
        let stale: Vec<MediaKind> = self.media().me.iter().filter(|(_, (r, _))| my_room != Some(*r)).map(|(k, _)| *k).collect();
        for k in stale {
            self.media_stop(k);
        }
        let changed = {
            let mut m = self.media();
            let before = m.peers.len() + m.watchers.len() + m.watching.len();
            m.peers.retain(|(d, _), (_, r, _)| in_room(d, r));
            match my_room {
                Some(room) => m.watchers.retain(|(d, _), _| in_room(d, &room)),
                None => m.watchers.clear(),
            }
            let live = m.peers.clone();
            m.watching.retain(|key, _| my_room.is_some() && live.get(key).is_some_and(|(_, r, _)| Some(*r) == my_room));
            before != m.peers.len() + m.watchers.len() + m.watching.len()
        };
        if changed {
            self.emit(Event::Screen);
        }
    }

    fn media_frame(&self, s: &Session, kind: MediaKind, rid: [u8; 8], hdr: FrameHdr, data: Vec<u8>) {
        let Some(room) = self.voice_state().room else { return };
        if rid != room.id() {
            return;
        }
        let mut out: Vec<Vec<u8>> = Vec::new();
        let mut need_key = false;
        let sink = {
            let mut m = self.media();
            let sink = m.sinks.get(&kind).cloned();
            let Some(w) = m.watching.get_mut(&(s.device, kind)) else { return };
            if hdr.prev.is_none() {
                // quadro-chave: recomeça daqui
                w.buf.retain(|k, _| *k > hdr.seq);
                w.last = Some(hdr.seq);
                w.gap_since = None;
                out.push(data);
            } else if w.last.is_some() && hdr.prev == w.last {
                w.last = Some(hdr.seq);
                out.push(data);
            } else if w.last.is_some_and(|l| hdr.seq <= l) {
                return; // velho
            } else {
                w.buf.insert(hdr.seq, (hdr.prev, data));
                w.gap_since.get_or_insert_with(Instant::now);
            }
            // o que estava esperando e agora encaixa
            loop {
                let Some(l) = w.last else { break };
                let Some(k) = w.buf.iter().find(|(_, (p, _))| *p == Some(l)).map(|(k, _)| *k) else { break };
                let (_, d) = w.buf.remove(&k).unwrap();
                w.last = Some(k);
                out.push(d);
            }
            if w.buf.is_empty() {
                w.gap_since = None;
            } else if w.gap_since.is_some_and(|t| t.elapsed() > Duration::from_millis(700)) || w.buf.len() > 60 {
                w.buf.clear();
                w.gap_since = None;
                need_key = true;
            }
            sink
        };
        if need_key {
            self.media_request_key(kind, s.user);
        }
        if let Some(f) = sink {
            for d in out {
                f(s.user, d);
            }
        }
    }

    /// Datagrama de som da tela (`A` + sala + Opus).
    pub(super) fn screen_audio_datagram(&self, s: &Session, d: &[u8]) {
        if d.len() < 10 {
            return;
        }
        let Some(room) = self.voice_state().room else { return };
        if d[1..9] != room.id() {
            return;
        }
        let sink = {
            let m = self.media();
            if !m.watching.contains_key(&(s.device, MediaKind::Screen)) {
                return;
            }
            m.audio_sink.clone()
        };
        if let Some(f) = sink {
            f(s.user, d[9..].to_vec());
        }
    }

    pub(super) fn handle_screen(&self, w: Wire, s: &Session) {
        let (kind, w) = match w {
            w @ (Wire::ScreenLive { .. } | Wire::ScreenWatch { .. } | Wire::ScreenKey) => (MediaKind::Screen, w),
            w @ (Wire::CameraLive { .. } | Wire::CameraWatch { .. } | Wire::CameraKey) => (MediaKind::Camera, w),
            _ => return,
        };
        match w {
            Wire::ScreenLive { room, info } | Wire::CameraLive { room, info } => {
                let valid = info.is_some()
                    && self.inner.voice_peers.lock().unwrap().get(&s.device).is_some_and(|(_, st)| st.room == Some(room))
                    && match room {
                        Room::Channel(g, _) => self.guild(&g).is_some_and(|x| x.can(&s.user, perm::SPEAK)),
                        Room::Dm(..) => true,
                    };
                {
                    let mut m = self.media();
                    match info {
                        Some(i) if valid => {
                            m.peers.insert((s.device, kind), (s.user, room, i));
                        }
                        _ => {
                            m.peers.remove(&(s.device, kind));
                        }
                    }
                }
                self.screen_prune();
                self.emit(Event::Screen);
            }
            Wire::ScreenWatch { room, on } | Wire::CameraWatch { room, on } => {
                let ok = on
                    && self.media().me.get(&kind).is_some_and(|(r, _)| *r == room)
                    && self.inner.voice_peers.lock().unwrap().get(&s.device).is_some_and(|(_, st)| st.room == Some(room));
                let changed = {
                    let mut m = self.media();
                    if ok {
                        m.watchers
                            .insert((s.device, kind), Watcher { user: s.user, inflight: Default::default(), last: None, need_key: true })
                            .is_none()
                    } else {
                        m.watchers.remove(&(s.device, kind)).is_some()
                    }
                };
                if changed {
                    self.emit(Event::Screen);
                }
            }
            Wire::ScreenKey | Wire::CameraKey => {
                if let Some(w) = self.media().watchers.get_mut(&(s.device, kind)) {
                    w.need_key = true;
                }
            }
            _ => {}
        }
    }
}
