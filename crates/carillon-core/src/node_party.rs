//! "Assistir junto": a sala combina qual vídeo está tocando e em que ponto.
//!
//! Ninguém é dono: qualquer pessoa da sala pode trocar o vídeo, pausar ou pular. Cada
//! mudança leva um número de revisão (e quem fez, para desempatar); vale a maior. O
//! vídeo em si cada um baixa e toca no próprio PC (crate `carillon-watch`).

use serde::{Deserialize, Serialize};

use super::*;
use crate::guild::perm;

/// O que está passando.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyVideo {
    /// ID do vídeo no YouTube.
    pub id: String,
    pub title: String,
    pub duration_ms: u64,
    pub playing: bool,
    /// Posição no momento do envio.
    pub pos_ms: u64,
}

/// Estado combinado da sala.
#[derive(Debug, Clone)]
pub struct Party {
    pub video: Option<PartyVideo>,
    pub rev: u64,
    /// Quem fez a última mudança.
    pub by: UserId,
    /// Quando chegou (para calcular a posição agora).
    pub at: Instant,
}

impl Party {
    /// Posição agora (andando, se estiver tocando).
    pub fn position(&self) -> u64 {
        match &self.video {
            Some(v) if v.playing => (v.pos_ms + self.at.elapsed().as_millis() as u64).min(v.duration_ms),
            Some(v) => v.pos_ms,
            None => 0,
        }
    }
}

#[derive(Default)]
pub(super) struct PartyStore {
    room: Option<Room>,
    party: Option<Party>,
}

impl Node {
    /// O que está passando na minha sala (None = nada).
    pub fn party(&self) -> Option<Party> {
        let room = self.voice_state().room?;
        let st = self.inner.party.lock().unwrap();
        if st.room != Some(room) {
            return None;
        }
        st.party.clone().filter(|p| p.video.is_some())
    }

    /// Troca o vídeo, pausa, pula ou encerra (None) para a sala toda.
    pub fn party_set(&self, video: Option<PartyVideo>) -> Result<()> {
        let me = self.user_id().context("crie sua conta antes")?;
        let room = self.voice_state().room.context("entre numa chamada ou canal de voz antes")?;
        if let Room::Channel(g, _) = room {
            let s = self.guild(&g).context("guilda desconhecida")?;
            ensure!(s.can(&me, perm::SPEAK), "você não tem permissão para falar nem transmitir neste canal");
        }
        let party = {
            let mut st = self.inner.party.lock().unwrap();
            if st.room != Some(room) {
                *st = PartyStore { room: Some(room), party: None };
            }
            let rev = st.party.as_ref().map_or(0, |p| p.rev) + 1;
            let p = Party { video, rev, by: me, at: Instant::now() };
            st.party = Some(p.clone());
            p
        };
        self.party_send(room, &party, None);
        self.emit(Event::Party);
        Ok(())
    }

    /// Manda o estado (com a posição de agora) para a sala, ou só para uma sessão.
    fn party_send(&self, room: Room, p: &Party, only: Option<&Session>) {
        let mut video = p.video.clone();
        if let Some(v) = &mut video {
            v.pos_ms = p.position();
        }
        let w = Wire::Party { room, rev: p.rev, by: *p.by.as_bytes(), video };
        let sessions: Vec<Session> = match only {
            Some(s) => vec![s.clone()],
            None => self.inner.sessions.lock().unwrap().values().filter(|s| s.alive()).cloned().collect(),
        };
        let peers = self.inner.voice_peers.lock().unwrap().clone();
        for s in sessions {
            let in_room = peers.get(&s.device).is_some_and(|(_, st)| st.room == Some(room));
            if in_room && self.voice_audience(&room, &s) {
                let _ = s.tx.send(w.clone());
            }
        }
    }

    /// Alguém entrou na minha sala: conta o que está passando.
    pub(super) fn party_greet(&self, s: &Session) {
        let Some(room) = self.voice_state().room else { return };
        let p = {
            let st = self.inner.party.lock().unwrap();
            if st.room != Some(room) {
                return;
            }
            st.party.clone()
        };
        if let Some(p) = p {
            self.party_send(room, &p, Some(s));
        }
    }

    /// Saí da sala (ou mudei): esquece o estado.
    pub(super) fn party_prune(&self) {
        let room = self.voice_state().room;
        let changed = {
            let mut st = self.inner.party.lock().unwrap();
            if st.room.is_some() && st.room != room {
                let had = st.party.as_ref().is_some_and(|p| p.video.is_some());
                *st = PartyStore::default();
                had
            } else {
                false
            }
        };
        if changed {
            self.emit(Event::Party);
        }
    }

    pub(super) fn handle_party(&self, w: Wire, s: &Session) {
        let Wire::Party { room, rev, by, video } = w else { return };
        if self.voice_state().room != Some(room) {
            return;
        }
        let in_room = self.inner.voice_peers.lock().unwrap().get(&s.device).is_some_and(|(_, st)| st.room == Some(room));
        let allowed = match room {
            Room::Channel(g, _) => self.guild(&g).is_some_and(|x| x.can(&s.user, perm::SPEAK)),
            Room::Dm(..) => true,
        };
        if !in_room || !allowed || video.as_ref().is_some_and(|v| v.id.len() > 32 || v.title.len() > 300) {
            return;
        }
        // metade da ida e volta: o estado chegou "atrasado"
        let latency = s.conn.paths().iter().find(|p| p.is_selected()).map(|p| p.rtt() / 2).unwrap_or_default();
        let by = UserId::from_bytes(&by).unwrap_or(s.user);
        let adopted = {
            let mut st = self.inner.party.lock().unwrap();
            if st.room != Some(room) {
                *st = PartyStore { room: Some(room), party: None };
            }
            let newer = st.party.as_ref().is_none_or(|p| (rev, *by.as_bytes()) > (p.rev, *p.by.as_bytes()));
            if newer {
                let at = Instant::now().checked_sub(latency).unwrap_or_else(Instant::now);
                st.party = Some(Party { video, rev, by, at });
            }
            newer
        };
        if adopted {
            self.emit(Event::Party);
        }
    }
}
