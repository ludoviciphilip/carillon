//! Modo relay das guildas: túneis entre membros passando pelos relays (dono e quem ele
//! escolher). Veja `link.rs` para o formato no fio.
//!
//! Regras:
//! - numa guilda no modo relay, membros comuns **não conectam direto** entre si (o IP de
//!   cada um só é visto pelos relays); conectam ao relay e abrem túneis por ele;
//! - quem é relay conecta direto com todos;
//! - sem nenhum relay online há 30 s, se o dono liberou, volta ao P2P direto;
//! - amigos e outras guildas em comum (sem relay) continuam conectando direto.

use std::sync::Arc;

use bytes::Bytes;

use super::*;
use crate::guild::{GuildId, GuildState};
use crate::link::{self, Link, Tunnel};

/// Sem ver nenhum relay por este tempo, o P2P direto (se liberado) entra.
fn fallback_after() -> Duration {
    // testes encurtam com CARILLON_RELAY_FALLBACK_SECS
    Duration::from_secs(std::env::var("CARILLON_RELAY_FALLBACK_SECS").ok().and_then(|v| v.parse().ok()).unwrap_or(30))
}

#[derive(Default)]
pub(super) struct RelayState {
    /// Lado do relay: pares (origem, destino) que podem trocar dados por mim.
    pairs: HashSet<(DeviceId, DeviceId)>,
    /// Lado do membro: túneis abertos (por aparelho do outro lado).
    tunnels: HashMap<DeviceId, Arc<Tunnel>>,
    /// Última vez que vi um relay de cada guilda online.
    seen: HashMap<GuildId, Instant>,
    /// Quando o nó começou (sem relay visto ainda: conta daqui).
    since: Option<Instant>,
    /// Próxima tentativa de túnel por aparelho.
    retry: HashMap<DeviceId, Instant>,
}

impl Node {
    fn relay_state(&self) -> std::sync::MutexGuard<'_, RelayState> {
        self.inner.relay.lock().unwrap()
    }

    /// Meu código sem nenhum IP (só a chave e o relay da n0): vai para guildas no modo
    /// relay e por túneis.
    pub fn my_private_code(&self) -> String {
        let addr = self.inner.ep.addr();
        let keep: Vec<TransportAddr> = addr.addrs.iter().filter(|a| !matches!(a, TransportAddr::Ip(_))).cloned().collect();
        Invite { addr: EndpointAddr::from_parts(addr.id, keep), user: self.user_id(), nick: self.me().0 }.encode()
    }

    /// Código que vai nos eventos da guilda (entrada, perfil).
    pub(super) fn guild_code(&self, g: &GuildId) -> String {
        // relays são públicos (todo mundo conecta neles); só os membros comuns se escondem
        let me = self.user_id();
        if self.guild(g).is_some_and(|s| s.relay_mode() && !me.is_some_and(|m| s.is_relay(&m))) {
            self.my_private_code()
        } else {
            self.my_code()
        }
    }

    /// Algum relay desta guilda está (ou esteve há pouco) online para mim?
    fn relay_reachable(&self, s: &GuildState) -> bool {
        let rs = self.relay_state();
        let since = rs.since.unwrap_or_else(Instant::now);
        match rs.seen.get(&s.id) {
            Some(t) => t.elapsed() < fallback_after(),
            None => since.elapsed() < fallback_after(),
        }
    }

    /// Nesta guilda, o P2P direto entre membros comuns está valendo agora?
    pub fn guild_direct(&self, s: &GuildState) -> bool {
        !s.relay_mode() || (s.relay_fallback && !self.relay_reachable(s))
    }

    /// Posso conectar direto (com IP) com esta conta?
    pub(super) fn direct_allowed(&self, user: &UserId, device: &DeviceId) -> bool {
        if self.friend(user).is_some() || self.join_target(device) || self.is_guest(device) || self.preview_target(device) {
            return true;
        }
        let me = self.user_id();
        let mut shared = false;
        for s in self.joined_states() {
            if !s.is_member(user) {
                continue;
            }
            shared = true;
            if self.guild_direct(&s) || s.is_relay(user) || me.is_some_and(|m| s.is_relay(&m)) {
                return true;
            }
        }
        // ninguém conhecido: segue a regra de sempre (pedido de amizade, convite...)
        !shared
    }

    /// Sessões diretas com relays de uma guilda.
    fn relay_sessions(&self, s: &GuildState) -> Vec<Session> {
        let mut v: Vec<Session> = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|x| x.alive() && !x.conn.is_tunnel() && s.is_relay(&x.user))
            .cloned()
            .collect();
        v.sort_by_key(|x| (!s.is_owner(&x.user), x.since));
        v
    }

    /// Relays online por guilda (para a interface).
    pub fn guild_relays_online(&self, g: &GuildId) -> Vec<UserId> {
        let Some(s) = self.guild(g) else { return vec![] };
        let mut v: Vec<UserId> = self.relay_sessions(&s).into_iter().map(|x| x.user).collect();
        if let Some(me) = self.user_id()
            && s.is_relay(&me)
        {
            v.push(me);
        }
        v.sort();
        v.dedup();
        v
    }

    /// Comigo, `user` está ligado por túnel? (para a interface)
    pub fn via_relay(&self, user: &UserId) -> bool {
        let ss = self.sessions_of(user);
        !ss.is_empty() && ss.iter().all(|s| s.conn.is_tunnel())
    }

    /// A cada 5 s: marca relays vistos, abre túneis que faltam e derruba conexões diretas
    /// que não valem mais (o relay voltou).
    pub(super) fn relay_tick(&self) {
        let Some(me) = self.user_id() else { return };
        {
            let mut rs = self.relay_state();
            rs.since.get_or_insert_with(Instant::now);
            rs.tunnels.retain(|_, t| !t.is_closed());
        }
        let sessions: Vec<Session> = self.inner.sessions.lock().unwrap().values().filter(|s| s.alive()).cloned().collect();
        for s in self.joined_states() {
            if !s.relay_mode() || s.dissolved.is_some() {
                continue;
            }
            let relays = self.relay_sessions(&s);
            if !relays.is_empty() || s.is_relay(&me) {
                self.relay_state().seen.insert(s.id, Instant::now());
            }
            if s.is_relay(&me) || self.guild_direct(&s) {
                continue;
            }
            let Some(relay) = relays.first().cloned() else { continue };
            // túneis com os membros comuns (quem tem a menor chave abre)
            for (d, u) in &s.devices {
                if *u == me || *d == self.id() || !s.is_member(u) || s.is_relay(u) {
                    continue;
                }
                if sessions.iter().any(|x| x.device == *d) {
                    continue;
                }
                if self.id().as_bytes() > d.as_bytes() {
                    continue;
                }
                let due = {
                    let mut rs = self.relay_state();
                    if rs.tunnels.get(d).is_some_and(|t| !t.is_closed()) {
                        false
                    } else if rs.retry.get(d).is_some_and(|t| *t > Instant::now()) {
                        false
                    } else {
                        rs.retry.insert(*d, Instant::now() + Duration::from_secs(20));
                        true
                    }
                };
                if due {
                    self.open_tunnel(&relay, s.id, *d);
                }
            }
        }
        // conexões diretas que deixaram de valer (só guildas com relay em comum)
        for x in sessions {
            if !x.conn.is_tunnel() && !self.direct_allowed(&x.user, &x.device) {
                info!(device = %x.device.fmt_short(), "conexão direta encerrada: a guilda voltou a passar pelo relay");
                x.conn.close(7, b"use o relay");
            }
        }
    }

    /// Membro: abre um túnel com `peer` pelo relay da sessão `relay`.
    fn open_tunnel(&self, relay: &Session, g: GuildId, peer: DeviceId) {
        let _ = relay.tx.send(Wire::TunnelOpen { guild: g, to: *peer.as_bytes() });
        self.start_tunnel(relay, peer, self.id());
    }

    fn start_tunnel(&self, relay: &Session, peer: DeviceId, initiator: EndpointId) {
        let crate::link::Link::Direct(rconn) = &relay.conn else { return };
        let (t, ours, mut out_rx) = Tunnel::new(rconn.clone(), relay.device, relay.tx.clone(), peer);
        if let Some(old) = self.relay_state().tunnels.insert(peer, t.clone()) {
            old.mark_closed();
        }
        // controle: bytes da sessão → relay
        let rtx = relay.tx.clone();
        let to = *peer.as_bytes();
        tokio::spawn(async move {
            while let Some(data) = out_rx.recv().await {
                if rtx.send(Wire::TunnelSend { to, data }).is_err() {
                    break;
                }
            }
        });
        let n = self.clone();
        tokio::spawn(async move {
            let (rd, wr) = tokio::io::split(ours);
            let link = Link::Tunnel(t.clone());
            if let Err(e) = n.run_session(link, wr, rd, initiator).await {
                debug!(device = %peer.fmt_short(), "túnel terminou: {e:#}");
            }
            t.close();
        });
    }

    fn tunnel_from(&self, relay: &DeviceId, from: &DeviceId) -> Option<Arc<Tunnel>> {
        self.relay_state().tunnels.get(from).filter(|t| t.relay_device == *relay && !t.is_closed()).cloned()
    }

    /// Relay: `a` e `b` podem conversar por mim (membros de uma guilda em que sou relay)?
    fn relay_may(&self, g: &GuildId, a: &UserId, b_device: &DeviceId) -> Option<UserId> {
        let me = self.user_id()?;
        let s = self.guild(g)?;
        let b = *s.devices.get(b_device)?;
        (s.relay_mode() && s.is_relay(&me) && s.is_member(a) && s.is_member(&b) && *a != b).then_some(b)
    }

    fn relay_target(&self, from: &DeviceId, to: &DeviceId) -> Option<Session> {
        if !self.relay_state().pairs.contains(&(*from, *to)) {
            return None;
        }
        self.inner.sessions.lock().unwrap().get(to).filter(|s| s.alive() && !s.conn.is_tunnel()).cloned()
    }

    pub(super) fn handle_relay(&self, w: Wire, s: &Session) {
        if s.conn.is_tunnel() {
            return; // túnel dentro de túnel, não
        }
        match w {
            // ---- sou o relay
            Wire::TunnelOpen { guild, to } => {
                let Ok(to) = DeviceId::from_bytes(&to) else { return };
                let target = self.inner.sessions.lock().unwrap().get(&to).filter(|x| x.alive() && !x.conn.is_tunnel()).cloned();
                match (self.relay_may(&guild, &s.user, &to), target) {
                    (Some(_), Some(t)) => {
                        {
                            let mut rs = self.relay_state();
                            rs.pairs.insert((s.device, to));
                            rs.pairs.insert((to, s.device));
                        }
                        let _ = t.tx.send(Wire::TunnelIncoming { guild, from: *s.device.as_bytes() });
                    }
                    _ => {
                        let _ = s.tx.send(Wire::TunnelClosed { from: *to.as_bytes() });
                    }
                }
            }
            Wire::TunnelSend { to, data } => {
                let Ok(to) = DeviceId::from_bytes(&to) else { return };
                match self.relay_target(&s.device, &to) {
                    Some(t) => {
                        let _ = t.tx.send(Wire::TunnelRecv { from: *s.device.as_bytes(), data });
                    }
                    None => {
                        let _ = s.tx.send(Wire::TunnelClosed { from: *to.as_bytes() });
                    }
                }
            }
            Wire::TunnelClose { to } => {
                let Ok(to) = DeviceId::from_bytes(&to) else { return };
                if let Some(t) = self.relay_target(&s.device, &to) {
                    let _ = t.tx.send(Wire::TunnelClosed { from: *s.device.as_bytes() });
                }
                let mut rs = self.relay_state();
                rs.pairs.remove(&(s.device, to));
                rs.pairs.remove(&(to, s.device));
            }
            // ---- sou membro, falando por um relay
            Wire::TunnelIncoming { guild, from } => {
                let Ok(from) = DeviceId::from_bytes(&from) else { return };
                let ok = self.guild(&guild).is_some_and(|g| {
                    g.relay_mode() && g.is_relay(&s.user) && g.devices.get(&from).is_some_and(|u| g.is_member(u))
                });
                let live = self.inner.sessions.lock().unwrap().get(&from).is_some_and(|x| x.alive());
                if ok && !live {
                    self.start_tunnel(s, from, from);
                } else if !ok {
                    let _ = s.tx.send(Wire::TunnelClose { to: *from.as_bytes() });
                }
            }
            Wire::TunnelRecv { from, data } => {
                let Ok(from) = DeviceId::from_bytes(&from) else { return };
                if let Some(t) = self.tunnel_from(&s.device, &from) {
                    let _ = t.ctrl_in.send(data);
                }
            }
            Wire::TunnelClosed { from } => {
                let Ok(from) = DeviceId::from_bytes(&from) else { return };
                if let Some(t) = self.tunnel_from(&s.device, &from) {
                    t.mark_closed();
                }
            }
            _ => {}
        }
    }

    /// Uma sessão direta caiu: túneis que dependiam dela também.
    pub(super) fn relay_session_end(&self, device: &DeviceId) {
        let (notify, dead): (Vec<DeviceId>, Vec<Arc<Tunnel>>) = {
            let mut rs = self.relay_state();
            let notify: Vec<DeviceId> = rs.pairs.iter().filter(|(a, _)| a == device).map(|(_, b)| *b).collect();
            rs.pairs.retain(|(a, b)| a != device && b != device);
            let dead: Vec<Arc<Tunnel>> = rs.tunnels.values().filter(|t| t.relay_device == *device).cloned().collect();
            (notify, dead)
        };
        for b in notify {
            if let Some(t) = self.inner.sessions.lock().unwrap().get(&b).filter(|x| !x.conn.is_tunnel()) {
                let _ = t.tx.send(Wire::TunnelClosed { from: *device.as_bytes() });
            }
        }
        for t in dead {
            t.mark_closed();
        }
    }

    // ------------------------------------------------------------ streams e datagramas

    /// Relay: stream bi `T` + destino → repassa ao destino como `t` + origem.
    pub(super) fn relay_bi(&self, from: DeviceId, mut send: SendStream, mut recv: RecvStream) {
        let n = self.clone();
        tokio::spawn(async move {
            let r = async {
                let mut to = [0u8; 32];
                recv.read_exact(&mut to).await?;
                let to = DeviceId::from_bytes(&to)?;
                let t = n.relay_target(&from, &to).context("par não autorizado")?;
                let (mut ts, mut tr) = t.conn.open_bi().await?;
                ts.write_u8(link::FROM).await?;
                ts.write_all(from.as_bytes()).await?;
                let up = async {
                    tokio::io::copy(&mut recv, &mut ts).await?;
                    ts.finish()?;
                    anyhow::Ok(())
                };
                let down = async {
                    tokio::io::copy(&mut tr, &mut send).await?;
                    send.finish()?;
                    anyhow::Ok(())
                };
                let (a, b) = tokio::join!(up, down);
                a.and(b)
            }
            .await;
            if let Err(e) = r {
                debug!("relay (stream bi): {e:#}");
            }
        });
    }

    /// Membro: stream bi `t` + origem vindo do relay → entrega ao túnel.
    pub(super) fn tunnel_bi(&self, relay: DeviceId, send: SendStream, mut recv: RecvStream) {
        let n = self.clone();
        tokio::spawn(async move {
            let mut from = [0u8; 32];
            if recv.read_exact(&mut from).await.is_err() {
                return;
            }
            let Ok(from) = DeviceId::from_bytes(&from) else { return };
            if let Some(t) = n.tunnel_from(&relay, &from) {
                let _ = t.bi_tx.send((send, recv));
            }
        });
    }

    /// Relay: stream uni `T` (um destino) ou `U` (vários).
    pub(super) fn relay_uni(&self, from: DeviceId, multi: bool, mut recv: RecvStream) {
        let n = self.clone();
        tokio::spawn(async move {
            let r = async {
                let targets: Vec<DeviceId> = if multi {
                    let k = recv.read_u8().await? as usize;
                    let mut v = Vec::with_capacity(k);
                    for _ in 0..k {
                        let mut b = [0u8; 32];
                        recv.read_exact(&mut b).await?;
                        v.push(DeviceId::from_bytes(&b)?);
                    }
                    v
                } else {
                    let mut b = [0u8; 32];
                    recv.read_exact(&mut b).await?;
                    vec![DeviceId::from_bytes(&b)?]
                };
                let sessions: Vec<Session> = targets.iter().filter_map(|t| n.relay_target(&from, t)).collect();
                if sessions.len() == 1 && !multi {
                    // um só: repassa enquanto chega
                    let mut st = sessions[0].conn.open_uni().await?;
                    st.write_u8(link::FROM).await?;
                    st.write_all(from.as_bytes()).await?;
                    tokio::io::copy(&mut recv, &mut st).await?;
                    st.finish()?;
                    return anyhow::Ok(());
                }
                let data = recv.read_to_end(32 << 20).await?;
                let data = Bytes::from(data);
                for t in sessions {
                    let data = data.clone();
                    tokio::spawn(async move {
                        let r = async {
                            let mut st = t.conn.open_uni().await?;
                            st.write_u8(link::FROM).await?;
                            st.write_all(from.as_bytes()).await?;
                            st.write_all(&data).await?;
                            st.finish()?;
                            anyhow::Ok(())
                        }
                        .await;
                        if let Err(e) = r {
                            debug!("relay (cópia): {e:#}");
                        }
                    });
                }
                Ok(())
            }
            .await;
            if let Err(e) = r {
                debug!("relay (stream uni): {e:#}");
            }
        });
    }

    /// Membro: stream uni `t` + origem vindo do relay → entrega ao túnel.
    pub(super) fn tunnel_uni(&self, relay: DeviceId, mut recv: RecvStream) {
        let n = self.clone();
        tokio::spawn(async move {
            let mut from = [0u8; 32];
            if recv.read_exact(&mut from).await.is_err() {
                return;
            }
            let Ok(from) = DeviceId::from_bytes(&from) else { return };
            if let Some(t) = n.tunnel_from(&relay, &from) {
                let _ = t.uni_tx.send(recv);
            }
        });
    }

    /// Datagramas de túnel (`T`/`M` no relay, `t` no membro). `true` = era de túnel.
    pub(super) fn relay_datagram(&self, s: &Session, d: &[u8]) -> bool {
        match d.first() {
            Some(&link::TO) if d.len() > 33 => {
                if let Ok(to) = DeviceId::from_bytes(d[1..33].try_into().unwrap())
                    && let Some(t) = self.relay_target(&s.device, &to)
                {
                    let mut v = Vec::with_capacity(d.len());
                    v.push(link::FROM);
                    v.extend_from_slice(s.device.as_bytes());
                    v.extend_from_slice(&d[33..]);
                    let _ = t.conn.send_datagram(Bytes::from(v));
                }
                true
            }
            Some(&link::MULTI_DGRAM) if d.len() > 2 => {
                let k = d[1] as usize;
                let start = 2 + k * 32;
                if d.len() <= start {
                    return true;
                }
                let mut v = Vec::with_capacity(d.len() - start + 33);
                v.push(link::FROM);
                v.extend_from_slice(s.device.as_bytes());
                v.extend_from_slice(&d[start..]);
                let v = Bytes::from(v);
                for i in 0..k {
                    let b: &[u8; 32] = d[2 + i * 32..2 + (i + 1) * 32].try_into().unwrap();
                    if let Ok(to) = DeviceId::from_bytes(b)
                        && let Some(t) = self.relay_target(&s.device, &to)
                    {
                        let _ = t.conn.send_datagram(v.clone());
                    }
                }
                true
            }
            Some(&link::FROM) if d.len() > 33 => {
                if let Ok(from) = DeviceId::from_bytes(d[1..33].try_into().unwrap())
                    && let Some(t) = self.tunnel_from(&s.device, &from)
                {
                    let _ = t.dgram_tx.send(Bytes::copy_from_slice(&d[33..]));
                }
                true
            }
            _ => false,
        }
    }

    /// Manda o mesmo datagrama a várias sessões: as diretas uma a uma; as de túnel num
    /// datagrama só por relay (o relay copia — é o que faz salas grandes caberem).
    pub(super) fn send_datagram_many(&self, sessions: &[Session], d: Bytes) {
        let mut by_relay: HashMap<DeviceId, (crate::link::Link, Vec<DeviceId>)> = HashMap::new();
        for s in sessions {
            match &s.conn {
                Link::Tunnel(t) => {
                    let e = by_relay.entry(t.relay_device).or_insert_with(|| (Link::Direct(t.relay.clone()), Vec::new()));
                    e.1.push(t.peer);
                }
                Link::Direct(_) => {
                    let _ = s.conn.send_datagram(d.clone());
                }
            }
        }
        for (_, (relay, peers)) in by_relay {
            // cabe ~30 destinos por datagrama de voz
            for chunk in peers.chunks(30) {
                let _ = relay.send_datagram(link::multi_dgram(chunk, &d));
            }
        }
    }
}
