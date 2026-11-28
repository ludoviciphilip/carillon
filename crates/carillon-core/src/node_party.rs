//! Atividades da sala: "assistir junto" (vídeo) e "ouvir junto" (música), com fila.
//!
//! Ninguém é dono: qualquer pessoa da sala pode trocar, pausar, pular, pôr e tirar da
//! fila. Cada mudança leva um número de revisão (e quem fez, para desempatar); vale a
//! maior. O conteúdo em si cada um baixa e toca no próprio PC (crate `carillon-watch`).
//!
//! Compatibilidade: o estado completo vai em `Wire::Party2`; para vídeos também vai o
//! `Wire::Party` antigo (sem fila), que as versões 0.8/0.9 entendem.

use serde::{Deserialize, Serialize};

use super::*;
use crate::guild::perm;

/// Formato antigo (0.8/0.9): só o vídeo atual.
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum PartyKind {
    #[default]
    Video,
    Music,
}

/// Um vídeo ou música (na fila ou tocando).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyItem {
    pub id: String,
    pub title: String,
    /// Canal ou artista.
    pub artist: String,
    pub duration_ms: u64,
    /// Quem pôs.
    pub added_by: [u8; 32],
}

/// O que a sala está vendo/ouvindo.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartyState {
    pub kind: PartyKind,
    pub current: PartyItem,
    pub playing: bool,
    /// Posição no momento do envio.
    pub pos_ms: u64,
    pub queue: Vec<PartyItem>,
}

/// Tamanho máximo da fila.
pub const PARTY_QUEUE_MAX: usize = 100;

impl PartyState {
    /// Próximo da fila (ou fim: None).
    pub fn advanced(&self) -> Option<PartyState> {
        let mut s = self.clone();
        if s.queue.is_empty() {
            return None;
        }
        s.current = s.queue.remove(0);
        s.pos_ms = 0;
        s.playing = true;
        Some(s)
    }

    fn sane(&self) -> bool {
        let ok = |i: &PartyItem| i.id.len() <= 32 && i.title.len() <= 300 && i.artist.len() <= 200;
        ok(&self.current) && self.queue.len() <= PARTY_QUEUE_MAX && self.queue.iter().all(ok)
    }
}

/// Estado combinado da sala.
#[derive(Debug, Clone)]
pub struct Party {
    pub state: Option<PartyState>,
    pub rev: u64,
    /// Quem fez a última mudança.
    pub by: UserId,
    /// Quando chegou (para calcular a posição agora).
    pub at: Instant,
}

impl Party {
    /// Posição agora (andando, se estiver tocando).
    pub fn position(&self) -> u64 {
        match &self.state {
            Some(v) if v.playing => (v.pos_ms + self.at.elapsed().as_millis() as u64).min(v.current.duration_ms),
            Some(v) => v.pos_ms,
            None => 0,
        }
    }

    /// O estado com a posição de agora.
    pub fn now(&self) -> Option<PartyState> {
        let mut s = self.state.clone()?;
        s.pos_ms = self.position();
        Some(s)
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
        st.party.clone().filter(|p| p.state.is_some())
    }

    /// Troca, pausa, pula, mexe na fila ou encerra (None) para a sala toda.
    pub fn party_set(&self, state: Option<PartyState>) -> Result<()> {
        let me = self.user_id().context("crie sua conta antes")?;
        let room = self.voice_state().room.context("entre numa chamada ou canal de voz antes")?;
        if let Room::Channel(g, _) = room {
            let s = self.guild(&g).context("guilda desconhecida")?;
            ensure!(s.can(&me, perm::SPEAK), "você não tem permissão para falar nem transmitir neste canal");
        }
        let mut state = state;
        if let Some(s) = &mut state {
            s.queue.truncate(PARTY_QUEUE_MAX);
        }
        let party = {
            let mut st = self.inner.party.lock().unwrap();
            if st.room != Some(room) {
                *st = PartyStore { room: Some(room), party: None };
            }
            let rev = st.party.as_ref().map_or(0, |p| p.rev) + 1;
            let p = Party { state, rev, by: me, at: Instant::now() };
            st.party = Some(p.clone());
            p
        };
        self.party_send(room, &party, None);
        self.emit(Event::Party);
        Ok(())
    }

    /// Manda o estado (com a posição de agora) para a sala, ou só para uma sessão.
    fn party_send(&self, room: Room, p: &Party, only: Option<&Session>) {
        let state = p.now();
        let by = *p.by.as_bytes();
        let full = Wire::Party2 { room, rev: p.rev, by, state: state.clone() };
        // versões antigas: só vídeo, sem fila (música não existe para elas)
        let legacy = match &state {
            Some(s) if s.kind == PartyKind::Video => Some(Wire::Party {
                room,
                rev: p.rev,
                by,
                video: Some(PartyVideo {
                    id: s.current.id.clone(),
                    title: s.current.title.clone(),
                    duration_ms: s.current.duration_ms,
                    playing: s.playing,
                    pos_ms: s.pos_ms,
                }),
            }),
            Some(_) => None,
            None => Some(Wire::Party { room, rev: p.rev, by, video: None }),
        };
        let sessions: Vec<Session> = match only {
            Some(s) => vec![s.clone()],
            None => self.inner.sessions.lock().unwrap().values().filter(|s| s.alive()).cloned().collect(),
        };
        let peers = self.inner.voice_peers.lock().unwrap().clone();
        for s in sessions {
            let in_room = peers.get(&s.device).is_some_and(|(_, st)| st.room == Some(room));
            if in_room && self.voice_audience(&room, &s) {
                // o antigo primeiro: quem entende os dois fica com o completo (mesma revisão)
                if let Some(l) = &legacy {
                    let _ = s.tx.send(l.clone());
                }
                let _ = s.tx.send(full.clone());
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
                let had = st.party.as_ref().is_some_and(|p| p.state.is_some());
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
        // (sala, revisão, autor, estado, veio no formato completo?)
        let (room, rev, by, state, full) = match w {
            Wire::Party2 { room, rev, by, state } => (room, rev, by, state, true),
            Wire::Party { room, rev, by, video } => {
                let state = video.map(|v| PartyState {
                    kind: PartyKind::Video,
                    current: PartyItem { id: v.id, title: v.title, artist: String::new(), duration_ms: v.duration_ms, added_by: by },
                    playing: v.playing,
                    pos_ms: v.pos_ms,
                    queue: Vec::new(),
                });
                (room, rev, by, state, false)
            }
            _ => return,
        };
        if self.voice_state().room != Some(room) {
            return;
        }
        let in_room = self.inner.voice_peers.lock().unwrap().get(&s.device).is_some_and(|(_, st)| st.room == Some(room));
        let allowed = match room {
            Room::Channel(g, _) => self.guild(&g).is_some_and(|x| x.can(&s.user, perm::SPEAK)),
            Room::Dm(..) => true,
        };
        if !in_room || !allowed || state.as_ref().is_some_and(|v| !v.sane()) {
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
            let key = (rev, *by.as_bytes());
            let cur = st.party.as_ref().map(|p| (p.rev, *p.by.as_bytes()));
            // mesma revisão em formato completo: substitui o antigo (traz a fila)
            let newer = cur.is_none_or(|c| key > c) || (full && cur == Some(key));
            if newer {
                let at = Instant::now().checked_sub(latency).unwrap_or_else(Instant::now);
                st.party = Some(Party { state, rev, by, at });
            }
            newer
        };
        if adopted {
            self.emit(Event::Party);
        }
    }
}
