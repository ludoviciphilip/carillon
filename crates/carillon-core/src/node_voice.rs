//! Voz no nó: quem está em qual sala, chamadas diretas e o transporte dos
//! pacotes (datagramas QUIC, sem retransmissão: voz atrasada não serve).
//!
//! O nó não toca nem grava som: o app liga o motor (`carillon-voice`), passa
//! os pacotes para [`Node::voice_send`] e recebe pelo sink.

use std::sync::Arc;

use iroh::PublicKey;
use serde::{Deserialize, Serialize};

use super::*;
use crate::guild::{ChannelId, GuildId, perm};

/// Onde se fala: chamada direta entre duas contas ou canal de voz de guilda.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Room {
    /// As duas contas em ordem (a mesma sala para os dois lados).
    Dm([u8; 32], [u8; 32]),
    Channel(GuildId, ChannelId),
}

impl Room {
    pub fn dm(a: &UserId, b: &UserId) -> Room {
        let (x, y) = (*a.as_bytes(), *b.as_bytes());
        if x < y { Room::Dm(x, y) } else { Room::Dm(y, x) }
    }

    /// 8 bytes que vão em cada datagrama (descarta pacote de sala antiga).
    pub fn id(&self) -> [u8; 8] {
        blake3::hash(&postcard::to_stdvec(self).unwrap_or_default()).as_bytes()[..8].try_into().unwrap()
    }

    /// Numa chamada direta, a outra pessoa.
    pub fn other(&self, me: &UserId) -> Option<UserId> {
        match self {
            Room::Dm(a, b) => {
                let o = if a == me.as_bytes() { b } else { a };
                PublicKey::from_bytes(o).ok()
            }
            Room::Channel(..) => None,
        }
    }

    pub fn has(&self, u: &UserId) -> bool {
        match self {
            Room::Dm(a, b) => a == u.as_bytes() || b == u.as_bytes(),
            Room::Channel(..) => false,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct VoiceState {
    pub room: Option<Room>,
    pub muted: bool,
    pub deaf: bool,
    /// Chamada direta tocando do outro lado.
    pub ring: bool,
}

/// Alguém numa sala.
#[derive(Debug, Clone)]
pub struct Participant {
    pub user: UserId,
    pub muted: bool,
    pub deaf: bool,
    pub me: bool,
}

pub type VoiceSink = Arc<dyn Fn(UserId, &[u8]) + Send + Sync>;

const DGRAM_VOICE: u8 = b'V';

impl Node {
    // ------------------------------------------------------------ consultas

    pub fn voice_state(&self) -> VoiceState {
        self.inner.voice_me.lock().unwrap().clone()
    }

    /// Quem está na sala (eu incluso, se estiver).
    pub fn voice_participants(&self, room: &Room) -> Vec<Participant> {
        let mut out: Vec<Participant> = Vec::new();
        let me = self.voice_state();
        if me.room.as_ref() == Some(room)
            && let Some(u) = self.user_id()
        {
            out.push(Participant { user: u, muted: me.muted, deaf: me.deaf, me: true });
        }
        for (u, st) in self.inner.voice_peers.lock().unwrap().values() {
            if st.room.as_ref() == Some(room) && !out.iter().any(|p| p.user == *u) {
                out.push(Participant { user: *u, muted: st.muted, deaf: st.deaf, me: false });
            }
        }
        out
    }

    /// Chamadas diretas tocando para mim: (quem liga, sala).
    pub fn voice_ringing(&self) -> Vec<(UserId, Room)> {
        let Some(me) = self.user_id() else { return vec![] };
        let mine = self.voice_state().room;
        let mut v: Vec<(UserId, Room)> = self
            .inner
            .voice_peers
            .lock()
            .unwrap()
            .values()
            .filter_map(|(u, st)| {
                let r = st.room?;
                (st.ring && r.has(&me) && Some(r) != mine).then_some((*u, r))
            })
            .collect();
        v.dedup_by_key(|x| x.0);
        v
    }

    /// Salas de voz ocupadas numa guilda: canal → participantes.
    pub fn voice_channels(&self, g: &GuildId) -> HashMap<ChannelId, Vec<Participant>> {
        let mut m: HashMap<ChannelId, Vec<Participant>> = HashMap::new();
        let mut rooms: Vec<Room> = self
            .inner
            .voice_peers
            .lock()
            .unwrap()
            .values()
            .filter_map(|(_, s)| s.room)
            .filter(|r| matches!(r, Room::Channel(gg, _) if gg == g))
            .collect();
        if let Some(r @ Room::Channel(gg, _)) = self.voice_state().room
            && gg == *g
        {
            rooms.push(r);
        }
        rooms.sort_by_key(|r| r.id());
        rooms.dedup();
        for r in rooms {
            if let Room::Channel(_, c) = r {
                m.insert(c, self.voice_participants(&r));
            }
        }
        m
    }

    // ------------------------------------------------------------ ações

    /// O app passa aqui o que fazer com cada pacote recebido.
    pub fn set_voice_sink(&self, sink: Option<VoiceSink>) {
        *self.inner.voice_sink.lock().unwrap() = sink;
    }

    /// Entra numa sala (sai da anterior). Numa chamada direta, `ring` faz tocar do outro lado.
    pub fn voice_join(&self, room: Room) -> Result<()> {
        let me = self.user_id().context("crie sua conta antes")?;
        match room {
            Room::Dm(..) => {
                ensure!(room.has(&me), "chamada de outras pessoas");
                let other = room.other(&me).context("sala inválida")?;
                ensure!(
                    self.friend(&other).is_some_and(|f| f.state == FriendState::Friend),
                    "vocês precisam ser amigos para conversar por voz"
                );
            }
            Room::Channel(g, c) => {
                let s = self.guild(&g).context("guilda desconhecida")?;
                ensure!(s.is_member(&me), "você não está nesta guilda");
                ensure!(s.channels.iter().any(|x| x.id == c && x.voice), "esse canal não é de voz");
                ensure!(s.can(&me, perm::CONNECT), "você não tem permissão para entrar em canais de voz");
            }
        }
        let old = {
            let mut st = self.inner.voice_me.lock().unwrap();
            let old = st.room;
            // quem já está na chamada direta: entrar = atender (não toca)
            let answering = matches!(room, Room::Dm(..))
                && self.inner.voice_peers.lock().unwrap().values().any(|(_, p)| p.room == Some(room));
            st.room = Some(room);
            st.ring = matches!(room, Room::Dm(..)) && !answering;
            old
        };
        self.voice_announce(old);
        self.screen_prune();
        self.party_prune();
        self.emit(Event::Voice);
        Ok(())
    }

    pub fn voice_leave(&self) {
        let old = {
            let mut st = self.inner.voice_me.lock().unwrap();
            let old = st.room.take();
            st.ring = false;
            old
        };
        if old.is_some() {
            self.voice_announce(old);
            self.screen_prune();
            self.party_prune();
            self.emit(Event::Voice);
        }
    }

    /// Parou de tocar do outro lado (alguém atendeu).
    pub fn voice_stop_ringing(&self) {
        let changed = {
            let mut st = self.inner.voice_me.lock().unwrap();
            std::mem::replace(&mut st.ring, false)
        };
        if changed {
            self.voice_announce(None);
        }
    }

    pub fn voice_set_flags(&self, muted: bool, deaf: bool) {
        {
            let mut st = self.inner.voice_me.lock().unwrap();
            st.muted = muted;
            st.deaf = deaf;
        }
        self.voice_announce(None);
        self.emit(Event::Voice);
    }

    /// Recusa uma chamada direta.
    pub fn voice_decline(&self, room: &Room) {
        let Some(me) = self.user_id() else { return };
        if let Some(other) = room.other(&me) {
            for s in self.sessions_of(&other) {
                let _ = s.tx.send(Wire::CallDecline { room: *room });
            }
        }
        // some da lista de chamadas tocando
        self.inner.voice_peers.lock().unwrap().values_mut().for_each(|(_, st)| {
            if st.room.as_ref() == Some(room) {
                st.ring = false;
            }
        });
        self.emit(Event::Voice);
    }

    /// Manda um pacote do motor para todo mundo da minha sala.
    pub fn voice_send(&self, packet: &[u8]) {
        let Some(room) = self.voice_state().room else { return };
        let mut d = Vec::with_capacity(packet.len() + 9);
        d.push(DGRAM_VOICE);
        d.extend_from_slice(&room.id());
        d.extend_from_slice(packet);
        let d = bytes::Bytes::from(d);
        let targets: Vec<DeviceId> = self
            .inner
            .voice_peers
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, (_, st))| st.room == Some(room))
            .map(|(d, _)| *d)
            .collect();
        let live: Vec<Session> = {
            let sessions = self.inner.sessions.lock().unwrap();
            targets.iter().filter_map(|dev| sessions.get(dev).filter(|s| s.alive()).cloned()).collect()
        };
        self.send_datagram_many(&live, d);
    }

    /// Depois de mudança numa guilda: tira das salas quem não pode mais estar lá
    /// (expulso, banido, canal apagado), inclusive eu.
    pub(super) fn voice_prune(&self, g: &GuildId) {
        let Some(s) = self.guild(g) else { return };
        let ok = |u: &UserId, r: &Room| match r {
            Room::Channel(gg, c) if gg == g => {
                s.dissolved.is_none() && s.is_member(u) && s.can(u, perm::CONNECT) && s.channels.iter().any(|x| x.id == *c && x.voice)
            }
            _ => true,
        };
        let mut changed = false;
        self.inner.voice_peers.lock().unwrap().retain(|_, (u, st)| {
            let keep = st.room.is_none_or(|r| ok(u, &r));
            changed |= !keep;
            keep
        });
        if let (Some(me), Some(r)) = (self.user_id(), self.voice_state().room)
            && !ok(&me, &r)
        {
            self.voice_leave();
        }
        if changed {
            self.emit(Event::Voice);
        }
    }

    // ------------------------------------------------------------ rede

    /// Quem precisa saber do meu estado de voz nesta sala.
    pub(super) fn voice_audience(&self, room: &Room, s: &Session) -> bool {
        match room {
            Room::Dm(..) => self.user_id().is_some_and(|me| room.other(&me) == Some(s.user)),
            Room::Channel(g, _) => self.guild(g).is_some_and(|x| x.is_member(&s.user)),
        }
    }

    /// Conta meu estado para quem interessa (sala atual e, se mudou, a antiga).
    fn voice_announce(&self, old: Option<Room>) {
        let st = self.voice_state();
        let sessions: Vec<Session> = self.inner.sessions.lock().unwrap().values().filter(|s| s.alive()).cloned().collect();
        for s in sessions {
            let now = st.room.is_some_and(|r| self.voice_audience(&r, &s));
            let before = old.is_some_and(|r| self.voice_audience(&r, &s));
            if now {
                let _ = s.tx.send(Wire::Voice(st.clone()));
            } else if before {
                let _ = s.tx.send(Wire::Voice(VoiceState::default()));
            }
        }
    }

    /// Começo de sessão: se estou numa sala que interessa a ele, avisa.
    pub(super) fn voice_session_start(&self, s: &Session) {
        let st = self.voice_state();
        if let Some(r) = st.room
            && self.voice_audience(&r, s)
        {
            let _ = s.tx.send(Wire::Voice(st));
        }
        // datagramas dessa conexão
        let n = self.clone();
        let sess = s.clone();
        tokio::spawn(async move {
            while let Ok(d) = sess.conn.read_datagram().await {
                n.voice_datagram(&sess, &d);
            }
        });
    }

    pub(super) fn voice_session_end(&self, device: &DeviceId) {
        if self.inner.voice_peers.lock().unwrap().remove(device).is_some() {
            self.emit(Event::Voice);
        }
    }

    fn voice_datagram(&self, s: &Session, d: &[u8]) {
        if self.relay_datagram(s, d) {
            return;
        }
        if d.first() == Some(&node_screen::DGRAM_SCREEN_AUDIO) {
            return self.screen_audio_datagram(s, d);
        }
        if d.len() < 10 || d[0] != DGRAM_VOICE {
            return;
        }
        let Some(room) = self.voice_state().room else { return };
        if d[1..9] != room.id() {
            return;
        }
        let ok = self.inner.voice_peers.lock().unwrap().get(&s.device).is_some_and(|(_, st)| st.room == Some(room));
        if !ok {
            return;
        }
        // sem permissão de falar no canal: ninguém honesto toca
        if let Room::Channel(g, _) = room
            && !self.guild(&g).is_some_and(|x| x.can(&s.user, perm::SPEAK))
        {
            return;
        }
        let sink = self.inner.voice_sink.lock().unwrap().clone();
        if let Some(f) = sink {
            f(s.user, &d[9..]);
        }
    }

    pub(super) fn handle_voice(&self, w: Wire, s: &Session) {
        match w {
            Wire::Voice(mut st) => {
                // só aceita salas que fazem sentido para esta pessoa
                let valid = match st.room {
                    None => true,
                    Some(r @ Room::Dm(..)) => {
                        r.has(&s.user)
                            && self.user_id().is_some_and(|me| r.has(&me))
                            && self.friend(&s.user).is_some_and(|f| f.state == FriendState::Friend)
                    }
                    Some(Room::Channel(g, c)) => self.guild(&g).is_some_and(|x| {
                        x.is_member(&s.user) && x.can(&s.user, perm::CONNECT) && x.channels.iter().any(|ch| ch.id == c && ch.voice)
                    }),
                };
                if !valid {
                    st = VoiceState::default();
                }
                let mine_room = self.voice_state().room;
                let entered;
                let changed = {
                    let mut m = self.inner.voice_peers.lock().unwrap();
                    let prev = m.get(&s.device).map(|(_, x)| x.clone());
                    entered = st.room.is_some() && st.room == mine_room && prev.as_ref().and_then(|p| p.room) != st.room;
                    if st.room.is_none() {
                        m.remove(&s.device);
                    } else {
                        m.insert(s.device, (s.user, st.clone()));
                    }
                    prev.unwrap_or_default() != st
                };
                // quem eu chamei atendeu: para de tocar
                let mine = self.voice_state();
                if mine.ring && st.room.is_some() && st.room == mine.room {
                    self.voice_stop_ringing();
                }
                if entered {
                    self.party_greet(s);
                }
                if changed {
                    self.screen_prune();
                    self.emit(Event::Voice);
                }
            }
            Wire::CallDecline { room } => {
                if self.voice_state().room == Some(room) {
                    self.emit(Event::CallDeclined { user: s.user });
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sala_direta_igual_dos_dois_lados() {
        let a = SecretKey::generate().public();
        let b = SecretKey::generate().public();
        assert_eq!(Room::dm(&a, &b), Room::dm(&b, &a));
        assert_eq!(Room::dm(&a, &b).other(&a), Some(b));
        assert_ne!(Room::dm(&a, &b).id(), Room::Channel([1; 32], [2; 16]).id());
    }
}
