//! Compartilhamento de tela no nó: quem está ao vivo em cada sala, quem assiste quem
//! e o transporte dos quadros H.264.
//!
//! Cada quadro vai num stream QUIC unidirecional próprio (perder um não trava os
//! outros), só para quem pediu para assistir. Cada quadro diz de qual depende
//! (`prev`); quem recebe entrega na ordem certa e, se faltar um, pede um quadro-chave.
//! O nó não codifica nada: o app passa quadros prontos (`carillon-screen`).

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

/// Quem está ao vivo numa sala.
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

#[derive(Debug, Serialize, Deserialize)]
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

/// Reordenação do lado de quem assiste.
#[derive(Default)]
pub(super) struct Watching {
    device: Option<DeviceId>,
    user: Option<UserId>,
    last: Option<u32>,
    buf: BTreeMap<u32, (Option<u32>, Vec<u8>)>,
    gap_since: Option<Instant>,
    last_key_req: Option<Instant>,
}

/// Quadros na rua por espectador antes de considerar a conexão dele entupida.
const MAX_INFLIGHT: usize = 4;
const MAX_FRAME: usize = 16 << 20;
pub(super) const STREAM_SCREEN: u8 = b'S';

impl Node {
    // ------------------------------------------------------------ consultas

    /// Quem está transmitindo na sala (eu incluso).
    pub fn screen_live(&self, room: &Room) -> Vec<Live> {
        let mut v = Vec::new();
        if let Some((r, info)) = *self.inner.screen_me.lock().unwrap()
            && r == *room
            && let Some(me) = self.user_id()
        {
            v.push(Live { user: me, info, me: true });
        }
        for (u, r, info) in self.inner.screen_peers.lock().unwrap().values() {
            if r == room && !v.iter().any(|l: &Live| l.user == *u) {
                v.push(Live { user: *u, info: *info, me: false });
            }
        }
        v
    }

    /// Estou transmitindo?
    pub fn screen_sharing(&self) -> Option<ScreenInfo> {
        self.inner.screen_me.lock().unwrap().map(|x| x.1)
    }

    /// Quantos estão me assistindo.
    pub fn screen_watchers(&self) -> Vec<UserId> {
        let mut v: Vec<UserId> = self.inner.screen_watchers.lock().unwrap().values().map(|w| w.user).collect();
        v.sort();
        v.dedup();
        v
    }

    /// Quem estou assistindo.
    pub fn screen_watching(&self) -> Option<UserId> {
        self.inner.screen_watching.lock().unwrap().user
    }

    // ------------------------------------------------------------ transmitir

    /// Começa a transmitir na sala de voz em que estou.
    pub fn screen_start(&self, info: ScreenInfo) -> Result<()> {
        let me = self.user_id().context("crie sua conta antes")?;
        let room = self.voice_state().room.context("entre numa chamada ou canal de voz antes")?;
        if let Room::Channel(g, _) = room {
            let s = self.guild(&g).context("guilda desconhecida")?;
            ensure!(s.can(&me, perm::SPEAK), "você não tem permissão para falar nem transmitir neste canal");
        }
        *self.inner.screen_me.lock().unwrap() = Some((room, info));
        self.screen_announce(room, Some(info));
        self.emit(Event::Screen);
        Ok(())
    }

    pub fn screen_stop(&self) {
        let old = self.inner.screen_me.lock().unwrap().take();
        self.inner.screen_watchers.lock().unwrap().clear();
        if let Some((room, _)) = old {
            self.screen_announce(room, None);
            self.emit(Event::Screen);
        }
    }

    fn screen_announce(&self, room: Room, info: Option<ScreenInfo>) {
        let sessions: Vec<Session> = self.inner.sessions.lock().unwrap().values().filter(|s| s.alive()).cloned().collect();
        for s in sessions {
            if self.voice_audience(&room, &s) {
                let _ = s.tx.send(Wire::ScreenLive { room, info });
            }
        }
    }

    /// Manda um quadro codificado para quem está assistindo.
    pub fn screen_send(&self, seq: u32, key: bool, data: Vec<u8>) -> SendReport {
        let Some((room, _)) = *self.inner.screen_me.lock().unwrap() else { return SendReport::default() };
        let data = bytes::Bytes::from(data);
        let mut rep = SendReport::default();
        let sessions = self.inner.sessions.lock().unwrap().clone();
        let mut watchers = self.inner.screen_watchers.lock().unwrap();
        watchers.retain(|d, _| sessions.get(d).is_some_and(|s| s.alive()));
        rep.watchers = watchers.len();
        for (dev, w) in watchers.iter_mut() {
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
            let inflight = w.inflight.clone();
            inflight.fetch_add(1, Ordering::Relaxed);
            let data = data.clone();
            let rid = room.id();
            self.inner.rt.spawn(async move {
                let r = async {
                    let mut st = s.conn.open_uni().await?;
                    let h = postcard::to_stdvec(&hdr)?;
                    let mut head = Vec::with_capacity(16 + h.len());
                    head.push(STREAM_SCREEN);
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
                    debug!("quadro de tela: {e:#}");
                }
                inflight.fetch_sub(1, Ordering::Relaxed);
            });
        }
        if rep.congested {
            debug!("tela: espectador entupido");
        }
        rep
    }

    // ------------------------------------------------------------ assistir

    pub fn set_screen_sink(&self, sink: Option<ScreenSink>) {
        *self.inner.screen_sink.lock().unwrap() = sink;
    }

    /// Assiste (ou para de assistir, com None) a tela de alguém da minha sala.
    pub fn screen_watch(&self, user: Option<UserId>) -> Result<()> {
        let old = std::mem::take(&mut *self.inner.screen_watching.lock().unwrap());
        let room = self.voice_state().room;
        if let (Some(dev), Some(room)) = (old.device, room)
            && let Some(s) = self.inner.sessions.lock().unwrap().get(&dev)
        {
            let _ = s.tx.send(Wire::ScreenWatch { room, on: false });
        }
        if let Some(u) = user {
            let room = room.context("entre na chamada para assistir")?;
            let dev = self
                .inner
                .screen_peers
                .lock()
                .unwrap()
                .iter()
                .find(|(_, (uu, r, _))| *uu == u && *r == room)
                .map(|(d, _)| *d)
                .context("essa pessoa não está transmitindo")?;
            let s = self.inner.sessions.lock().unwrap().get(&dev).cloned().context("sem conexão com essa pessoa")?;
            *self.inner.screen_watching.lock().unwrap() = Watching { device: Some(dev), user: Some(u), ..Default::default() };
            let _ = s.tx.send(Wire::ScreenWatch { room, on: true });
        }
        self.emit(Event::Screen);
        Ok(())
    }

    /// O decodificador se perdeu: pede um quadro-chave a quem estou assistindo.
    pub fn screen_request_key(&self) {
        let mut w = self.inner.screen_watching.lock().unwrap();
        if w.last_key_req.is_some_and(|t| t.elapsed() < Duration::from_millis(300)) {
            return;
        }
        w.last_key_req = Some(Instant::now());
        w.last = None;
        w.buf.clear();
        if let Some(dev) = w.device
            && let Some(s) = self.inner.sessions.lock().unwrap().get(&dev)
        {
            let _ = s.tx.send(Wire::ScreenKey);
        }
    }

    // ------------------------------------------------------------ rede

    pub(super) fn screen_session_start(&self, s: &Session) {
        if let Some((room, info)) = *self.inner.screen_me.lock().unwrap()
            && self.voice_audience(&room, s)
        {
            let _ = s.tx.send(Wire::ScreenLive { room, info: Some(info) });
        }
        let n = self.clone();
        let sess = s.clone();
        tokio::spawn(async move {
            while let Ok(mut recv) = sess.conn.accept_uni().await {
                let n = n.clone();
                let sess = sess.clone();
                tokio::spawn(async move {
                    let r = async {
                        if recv.read_u8().await? != STREAM_SCREEN {
                            return anyhow::Ok(());
                        }
                        let mut rid = [0u8; 8];
                        recv.read_exact(&mut rid).await?;
                        let hl = recv.read_u32().await? as usize;
                        ensure!(hl < 1024, "cabeçalho grande demais");
                        let mut h = vec![0u8; hl];
                        recv.read_exact(&mut h).await?;
                        let hdr: FrameHdr = postcard::from_bytes(&h)?;
                        let data = recv.read_to_end(MAX_FRAME).await?;
                        n.screen_frame(&sess, rid, hdr, data);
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
        let mut changed = self.inner.screen_peers.lock().unwrap().remove(device).is_some();
        changed |= self.inner.screen_watchers.lock().unwrap().remove(device).is_some();
        {
            let mut w = self.inner.screen_watching.lock().unwrap();
            if w.device == Some(*device) {
                *w = Watching::default();
                changed = true;
            }
        }
        if changed {
            self.emit(Event::Screen);
        }
    }

    /// Depois de mudanças de sala (minha ou dos outros): limpa o que não vale mais.
    pub(super) fn screen_prune(&self) {
        let my_room = self.voice_state().room;
        let mut changed = false;
        // eu saí da sala em que transmitia
        let me_live = *self.inner.screen_me.lock().unwrap();
        if let Some((r, _)) = me_live
            && my_room != Some(r)
        {
            self.screen_stop();
        }
        let peers = self.inner.voice_peers.lock().unwrap().clone();
        let in_room = |d: &DeviceId, room: &Room| peers.get(d).is_some_and(|(_, st)| st.room.as_ref() == Some(room));
        self.inner.screen_peers.lock().unwrap().retain(|d, (_, r, _)| {
            let keep = in_room(d, r);
            changed |= !keep;
            keep
        });
        if let Some(room) = my_room {
            self.inner.screen_watchers.lock().unwrap().retain(|d, _| {
                let keep = in_room(d, &room);
                changed |= !keep;
                keep
            });
        }
        {
            let live = self.inner.screen_peers.lock().unwrap().clone();
            let mut w = self.inner.screen_watching.lock().unwrap();
            if let Some(d) = w.device
                && (my_room.is_none() || !live.get(&d).is_some_and(|(_, r, _)| Some(*r) == my_room))
            {
                *w = Watching::default();
                changed = true;
            }
        }
        if changed {
            self.emit(Event::Screen);
        }
    }

    fn screen_frame(&self, s: &Session, rid: [u8; 8], hdr: FrameHdr, data: Vec<u8>) {
        let Some(room) = self.voice_state().room else { return };
        if rid != room.id() {
            return;
        }
        let mut out: Vec<Vec<u8>> = Vec::new();
        let mut need_key = false;
        {
            let mut w = self.inner.screen_watching.lock().unwrap();
            if w.device != Some(s.device) {
                return;
            }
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
        }
        if need_key {
            self.screen_request_key();
        }
        if out.is_empty() {
            return;
        }
        let sink = self.inner.screen_sink.lock().unwrap().clone();
        if let Some(f) = sink {
            for d in out {
                f(s.user, d);
            }
        }
    }

    pub(super) fn handle_screen(&self, w: Wire, s: &Session) {
        match w {
            Wire::ScreenLive { room, info } => {
                let valid = info.is_some()
                    && self.inner.voice_peers.lock().unwrap().get(&s.device).is_some_and(|(_, st)| st.room == Some(room))
                    && match room {
                        Room::Channel(g, _) => self.guild(&g).is_some_and(|x| x.can(&s.user, perm::SPEAK)),
                        Room::Dm(..) => true,
                    };
                {
                    let mut m = self.inner.screen_peers.lock().unwrap();
                    match info {
                        Some(i) if valid => {
                            m.insert(s.device, (s.user, room, i));
                        }
                        _ => {
                            m.remove(&s.device);
                        }
                    }
                }
                self.screen_prune();
                self.emit(Event::Screen);
            }
            Wire::ScreenWatch { room, on } => {
                let mine = *self.inner.screen_me.lock().unwrap();
                let ok = on
                    && mine.is_some_and(|(r, _)| r == room)
                    && self.inner.voice_peers.lock().unwrap().get(&s.device).is_some_and(|(_, st)| st.room == Some(room));
                let changed = {
                    let mut m = self.inner.screen_watchers.lock().unwrap();
                    if ok {
                        m.insert(s.device, Watcher { user: s.user, inflight: Default::default(), last: None, need_key: true })
                            .is_none()
                    } else {
                        m.remove(&s.device).is_some()
                    }
                };
                if changed {
                    self.emit(Event::Screen);
                }
            }
            Wire::ScreenKey => {
                if let Some(w) = self.inner.screen_watchers.lock().unwrap().get_mut(&s.device) {
                    w.need_key = true;
                }
            }
            _ => {}
        }
    }
}
