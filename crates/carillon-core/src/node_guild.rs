//! Guildas no nó: criar, entrar por convite, sincronizar, moderar.

use std::sync::Arc;

use super::*;
use crate::{
    code::GuildInvite,
    guild::{
        self, ChannelId, GuildId, GuildMsg, GuildState, Ingested, InviteId, Kind, RoleId, Signed, perm,
    },
};

pub(super) struct PendingJoin {
    pub invite: InviteId,
    pub name: String,
    pub devices: Vec<DeviceId>,
    pub started: Instant,
    pub asked: HashSet<DeviceId>,
}

/// Pedido de prévia de um convite (ver `Node::guild_preview`).
pub(super) struct PreviewJob {
    pub invite: InviteId,
    pub devices: Vec<DeviceId>,
    pub asked: HashSet<DeviceId>,
    pub started: Instant,
    pub info: Option<crate::proto::GuildPreview>,
}

/// Quadros de eventos: no máximo isto de bytes cada.
const CHUNK_BYTES: usize = 1_200_000;

impl Node {
    // ------------------------------------------------------------ consultas

    /// Guildas em que estou, na ordem em que entrei.
    pub fn guilds(&self) -> Vec<Arc<GuildState>> {
        let ids = self.inner.store.guild_ids(false).unwrap_or_default();
        ids.into_iter().filter_map(|(g, _, _)| self.guild(&g)).collect()
    }

    pub fn guild(&self, g: &GuildId) -> Option<Arc<GuildState>> {
        if let Some(s) = self.inner.guilds.lock().unwrap().get(g) {
            return Some(s.clone());
        }
        let s = guild::load_state(&self.inner.store, g).ok()?;
        s.owner?;
        let s = Arc::new(s);
        self.inner.guilds.lock().unwrap().insert(*g, s.clone());
        Some(s)
    }

    pub fn guild_messages(&self, g: &GuildId, ch: &ChannelId, limit: usize) -> Vec<GuildMsg> {
        self.inner.store.gmsgs(g, ch, limit).unwrap_or_default()
    }

    pub fn guild_message(&self, id: &MsgId) -> Option<GuildMsg> {
        self.inner.store.gmsg(id).ok().flatten()
    }

    /// Não lidas por canal.
    pub fn guild_unread(&self, g: &GuildId) -> HashMap<ChannelId, u32> {
        let Some(me) = self.user_id() else { return HashMap::new() };
        self.inner.store.guild_unread(g, &me).unwrap_or_default()
    }

    pub fn mark_channel_read(&self, g: &GuildId, ch: &ChannelId) {
        let _ = self.inner.store.guild_mark_read(g, ch);
    }

    /// Minhas permissões na guilda.
    pub fn my_perms(&self, g: &GuildId) -> u64 {
        match (self.guild(g), self.user_id()) {
            (Some(s), Some(me)) => s.perms(&me),
            _ => 0,
        }
    }

    pub(super) fn joined_states(&self) -> Vec<Arc<GuildState>> {
        self.guilds()
    }

    /// Divide alguma guilda comigo?
    pub(super) fn shares_guild(&self, u: &UserId) -> bool {
        self.joined_states().iter().any(|s| s.is_member(u))
    }

    pub(super) fn join_target(&self, d: &DeviceId) -> bool {
        self.inner.joins.lock().unwrap().values().any(|j| j.devices.contains(d))
    }

    /// Aparelho a quem pedi a prévia de um convite.
    pub(super) fn preview_target(&self, d: &DeviceId) -> bool {
        self.inner.previews.lock().unwrap().values().any(|j| j.devices.contains(d))
    }

    pub(super) fn is_guest(&self, d: &DeviceId) -> bool {
        self.inner.guests.lock().unwrap().contains_key(d)
    }

    // ------------------------------------------------------------ ações

    fn me_member(&self, g: &GuildId) -> Result<(Arc<GuildState>, UserId)> {
        let me = self.user_id().context("crie sua conta antes")?;
        let s = self.guild(g).context("guilda desconhecida")?;
        ensure!(s.dissolved.is_none(), "esta guilda foi dissolvida");
        ensure!(s.is_member(&me), "você não está nesta guilda");
        Ok((s, me))
    }

    fn require(&self, g: &GuildId, p: u64) -> Result<(Arc<GuildState>, UserId)> {
        let (s, me) = self.me_member(g)?;
        ensure!(s.can(&me, p), "você não tem permissão para isso");
        Ok((s, me))
    }

    /// Assina, aplica aqui e espalha. Sem conferir permissão (os outros conferem).
    #[doc(hidden)]
    pub fn guild_raw(&self, g: &GuildId, kind: Kind) -> Result<MsgId> {
        let acc = self.inner.account.lock().unwrap().clone().context("sem conta")?;
        let genesis = matches!(kind, Kind::Genesis { .. });
        let (gid, seq) = if genesis { ([0; 32], 1) } else { (*g, self.inner.store.guild_next_seq(g, &self.id())?) };
        let signed = Signed::create(&self.inner.key, &acc.cert, gid, seq, now_ms(), kind)?;
        let v = signed.verify()?;
        if genesis {
            self.inner.store.guild_set_joined(&v.guild)?;
        }
        self.ingest(&v.guild, vec![signed], None)?;
        Ok(v.id)
    }

    pub fn create_guild(&self, name: &str) -> Result<GuildId> {
        ensure!(self.has_account(), "crie sua conta antes");
        let name = name.trim();
        ensure!(!name.is_empty(), "dê um nome para a guilda");
        let nick = self.me().0;
        let acc = self.inner.account.lock().unwrap().clone().context("sem conta")?;
        let signed = Signed::create(
            &self.inner.key,
            &acc.cert,
            [0; 32],
            1,
            now_ms(),
            Kind::Genesis { name: name.into(), nick, code: self.my_code() },
        )?;
        let g = signed.verify()?.guild;
        self.inner.store.guild_set_joined(&g)?;
        self.ingest(&g, vec![signed], None)?;
        let (_, av) = self.me();
        if !av.is_empty() {
            self.guild_raw(&g, Kind::Profile { nick: self.me().0, avatar: av, code: self.guild_code(&g) })?;
        }
        self.guild_raw(&g, chan("geral", false, 0))?;
        self.guild_raw(&g, chan("avisos", false, 1))?;
        self.guild_raw(&g, chan("Sala de voz", true, 0))?;
        self.emit(Event::Guild { id: g });
        Ok(g)
    }

    pub fn guild_send(&self, g: &GuildId, ch: &ChannelId, body: &str, reply: Option<MsgId>) -> Result<MsgId> {
        let body = body.trim();
        ensure!(!body.is_empty(), "mensagem vazia");
        self.require(g, perm::SEND)?;
        self.guild_raw(g, Kind::Msg { channel: *ch, body: body.into(), file: None, reply })
    }

    pub async fn guild_send_file(&self, g: &GuildId, ch: &ChannelId, path: PathBuf, caption: &str) -> Result<MsgId> {
        self.require(g, perm::SEND | perm::ATTACH)?;
        let meta = file_meta(path.clone()).await?;
        let id = self.guild_raw(g, Kind::Msg { channel: *ch, body: caption.trim().into(), file: Some(meta), reply: None })?;
        self.inner.store.gmsg_set_file_path(&id, &path.to_string_lossy())?;
        Ok(id)
    }

    /// Apaga mensagem (sua, ou de qualquer um com "Gerenciar mensagens").
    pub fn guild_delete(&self, g: &GuildId, id: &MsgId) -> Result<()> {
        let (s, me) = self.me_member(g)?;
        let m = self.guild_message(id).context("mensagem não existe")?;
        ensure!(m.author == me || s.can(&me, perm::MANAGE_MESSAGES), "só dá para apagar mensagens suas");
        self.guild_raw(g, Kind::Delete { msg: *id })?;
        Ok(())
    }

    pub fn guild_edit(&self, g: &GuildId, id: &MsgId, body: &str) -> Result<()> {
        let (_, me) = self.me_member(g)?;
        let m = self.guild_message(id).context("mensagem não existe")?;
        ensure!(m.author == me, "só dá para editar mensagens suas");
        ensure!(!body.trim().is_empty(), "mensagem vazia");
        self.guild_raw(g, Kind::Edit { msg: *id, body: body.trim().into() })?;
        Ok(())
    }

    pub fn guild_typing(&self, g: &GuildId, ch: &ChannelId) {
        {
            let mut t = self.inner.gtyping_sent.lock().unwrap();
            if t.get(&(*g, *ch)).is_some_and(|i| i.elapsed() < Duration::from_secs(3)) {
                return;
            }
            t.insert((*g, *ch), Instant::now());
        }
        self.guild_broadcast(g, Wire::GuildTyping { guild: *g, channel: *ch }, None);
    }

    /// Cria convite e devolve o código `SRV…`. `valid_for`: None = não expira.
    pub fn create_invite(&self, g: &GuildId, valid_for: Option<Duration>) -> Result<String> {
        let (s, _) = self.require(g, perm::CREATE_INVITE)?;
        let id: InviteId = guild::new_id();
        let expires = valid_for.map(|d| now_ms() + d.as_millis() as i64).unwrap_or(0);
        self.guild_raw(g, Kind::Invite { id, expires, revoked: false })?;
        Ok(self.invite_code(&s, id))
    }

    /// Código de um convite existente (para copiar de novo).
    pub fn invite_code_for(&self, g: &GuildId, id: &InviteId) -> Option<String> {
        let s = self.guild(g)?;
        Some(self.invite_code(&s, *id))
    }

    fn invite_code(&self, s: &GuildState, invite: InviteId) -> String {
        // modo relay: quem chega fala com um relay, não comigo (meu IP não vai no convite)
        if s.relay_mode()
            && let Some(me) = self.user_id()
            && !s.is_relay(&me)
        {
            let mut relays: Vec<(DeviceId, Invite)> = s
                .devices
                .iter()
                .filter(|(_, u)| s.is_relay(u))
                .filter_map(|(d, _)| s.codes.get(d).and_then(|c| Invite::decode(c).ok()).map(|i| (*d, i)))
                .collect();
            let online = self.guild_relays_online(&s.id);
            relays.sort_by_key(|(_, i)| (!i.user.is_some_and(|u| online.contains(&u)), !i.user.is_some_and(|u| s.is_owner(&u))));
            if let Some((_, first)) = relays.first().cloned() {
                let extra: Vec<DeviceId> = relays.iter().skip(1).map(|(d, _)| *d).take(3).collect();
                return GuildInvite { guild: s.id, invite, name: s.name.clone(), peer: first, extra }.encode();
            }
        }
        let me = self.guild_code(&s.id);
        let peer = Invite::decode(&me).expect("meu código é válido");
        // outros membros online também podem atender quem chega
        let extra: Vec<DeviceId> = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|x| x.alive() && s.is_member(&x.user))
            .map(|x| x.device)
            .take(3)
            .collect();
        GuildInvite { guild: s.id, invite, name: s.name.clone(), peer, extra }.encode()
    }

    /// Descrição da guilda (cartão de convite).
    pub fn set_guild_about(&self, g: &GuildId, text: &str) -> Result<()> {
        self.require(g, perm::MANAGE_SERVER)?;
        self.guild_raw(g, Kind::About { text: text.trim().chars().take(300).collect() })?;
        Ok(())
    }

    /// Modo relay (só o dono). `relays` vazio = volta ao P2P direto.
    pub fn set_guild_network(&self, g: &GuildId, relays: &[UserId], fallback: bool) -> Result<()> {
        let s = self.guild(g).context("guilda desconhecida")?;
        let me = self.user_id().context("sem conta")?;
        ensure!(s.is_owner(&me), "só o dono muda a rede da guilda");
        ensure!(relays.len() <= 8, "no máximo 8 relays");
        for r in relays {
            ensure!(s.is_member(r), "relay precisa ser membro da guilda");
        }
        self.guild_raw(g, Kind::Network { relays: relays.iter().map(|r| *r.as_bytes()).collect(), fallback })?;
        Ok(())
    }

    pub fn revoke_invite(&self, g: &GuildId, id: &InviteId) -> Result<()> {
        let (s, me) = self.me_member(g)?;
        let inv = s.invites.get(id).context("convite não existe")?;
        ensure!(inv.by == me || s.can(&me, perm::MANAGE_SERVER), "você não tem permissão para isso");
        self.guild_raw(g, Kind::Invite { id: *id, expires: inv.expires, revoked: true })?;
        Ok(())
    }

    /// Começa a entrar numa guilda. O resultado chega como `Event::Joined`.
    pub fn join_guild(&self, code: &str) -> Result<String> {
        ensure!(self.has_account(), "crie sua conta antes de entrar em guildas");
        let inv = GuildInvite::decode(code)?;
        if self.inner.store.guild_joined(&inv.guild)? {
            bail!("você já está em {}", inv.name);
        }
        let peer = inv.peer.addr.id;
        ensure!(peer != self.id(), "esse convite é seu");
        self.inner.store.upsert_device(&peer, inv.peer.user.as_ref(), None, Some(&inv.peer.encode()), None)?;
        let mut devices = vec![peer];
        devices.extend(inv.extra.iter().copied().filter(|d| *d != self.id()));
        self.inner.joins.lock().unwrap().insert(
            inv.guild,
            PendingJoin {
                invite: inv.invite,
                name: inv.name.clone(),
                devices: devices.clone(),
                started: Instant::now(),
                asked: HashSet::new(),
            },
        );
        for d in devices {
            let live = self.inner.sessions.lock().unwrap().get(&d).filter(|s| s.alive()).cloned();
            match live {
                Some(s) => self.ask_join(&s),
                None => self.dial_device_soon(d),
            }
        }
        Ok(inv.name)
    }

    /// Prévia da guilda de um convite `SRV…` (nome do código; ícone, descrição e membros
    /// perguntados a quem pode atender). `None` = ainda não chegou: o pedido sai na primeira
    /// chamada e o resultado avisa com `Event::GuildPreview`.
    pub fn guild_preview(&self, code: &str) -> Option<crate::proto::GuildPreview> {
        let inv = GuildInvite::decode(code).ok()?;
        // já sou membro: monto daqui mesmo
        if let Some(s) = self.guild(&inv.guild)
            && self.inner.store.guild_joined(&inv.guild).unwrap_or(false)
        {
            return Some(self.preview_of(&s, &inv.invite));
        }
        let mut jobs = self.inner.previews.lock().unwrap();
        if let Some(j) = jobs.get_mut(&inv.guild) {
            // sem resposta em 20 s: tenta de novo
            if j.info.is_none() && j.started.elapsed() > Duration::from_secs(20) {
                j.asked.clear();
                j.started = Instant::now();
            } else {
                return j.info.clone();
            }
        } else {
            let mut devices = vec![inv.peer.addr.id];
            devices.extend(inv.extra.iter().copied());
            devices.retain(|d| *d != self.id());
            if devices.is_empty() {
                return None;
            }
            let _ = self.inner.store.upsert_device(&inv.peer.addr.id, inv.peer.user.as_ref(), None, Some(&inv.peer.encode()), None);
            jobs.insert(inv.guild, PreviewJob { invite: inv.invite, devices, asked: HashSet::new(), started: Instant::now(), info: None });
        }
        let devices = jobs.get(&inv.guild).map(|j| j.devices.clone()).unwrap_or_default();
        drop(jobs);
        for d in devices {
            let live = self.inner.sessions.lock().unwrap().get(&d).filter(|s| s.alive()).cloned();
            match live {
                Some(s) => self.ask_previews(&s),
                None => self.dial_device_soon(d),
            }
        }
        None
    }

    fn preview_of(&self, s: &GuildState, invite: &InviteId) -> crate::proto::GuildPreview {
        let online = s.members.keys().filter(|u| self.user_id().as_ref() == Some(*u) || self.is_online(u)).count();
        crate::proto::GuildPreview {
            name: s.name.clone(),
            icon: s.icon.clone(),
            about: s.description(),
            members: s.members.len() as u32,
            online: online as u32,
            valid: s.invite_valid(invite, now_ms()),
        }
    }

    fn ask_previews(&self, s: &Session) {
        let mut jobs = self.inner.previews.lock().unwrap();
        for (g, j) in jobs.iter_mut() {
            if j.info.is_none() && j.devices.contains(&s.device) && j.asked.insert(s.device) {
                let _ = s.tx.send(Wire::GuildPreviewReq { guild: *g, invite: j.invite });
            }
        }
    }

    fn ask_join(&self, s: &Session) {
        let mut joins = self.inner.joins.lock().unwrap();
        for (g, j) in joins.iter_mut() {
            if j.devices.contains(&s.device) && j.asked.insert(s.device) {
                let _ = s.tx.send(Wire::JoinRequest { guild: *g, invite: j.invite });
            }
        }
    }

    fn complete_join(&self, g: &GuildId) {
        let Some(j) = self.inner.joins.lock().unwrap().remove(g) else { return };
        let res = (|| -> Result<String> {
            let s = guild::load_state(&self.inner.store, g)?;
            ensure!(s.owner.is_some(), "não recebi a guilda");
            ensure!(s.invite_valid(&j.invite, now_ms()), "o convite expirou ou foi revogado");
            let me = self.user_id().context("sem conta")?;
            ensure!(!s.bans.contains_key(&me), "você está banido desta guilda");
            self.inner.store.guild_set_joined(g)?;
            let (nick, avatar) = self.me();
            self.guild_raw(g, Kind::Join { invite: j.invite, nick: nick.clone(), code: self.guild_code(g) })?;
            if !avatar.is_empty() {
                self.guild_raw(g, Kind::Profile { nick, avatar, code: self.guild_code(g) })?;
            }
            let s = self.guild(g).context("guilda")?;
            ensure!(s.is_member(&me), "a entrada foi recusada");
            Ok(s.name.clone())
        })();
        match res {
            Ok(name) => {
                self.emit(Event::Joined(Ok((*g, name))));
                self.emit(Event::Guild { id: *g });
            }
            Err(e) => {
                let _ = self.inner.store.guild_set_left(g, "entrada falhou");
                self.emit(Event::Joined(Err(format!("{e:#}"))));
            }
        }
    }

    pub fn leave_guild(&self, g: &GuildId) -> Result<()> {
        let (s, me) = self.me_member(g)?;
        ensure!(!s.is_owner(&me), "o dono não sai: dissolva a guilda ou continue nela");
        self.guild_raw(g, Kind::Leave)?;
        Ok(())
    }

    pub fn dissolve_guild(&self, g: &GuildId) -> Result<()> {
        let (s, me) = self.me_member(g)?;
        ensure!(s.is_owner(&me), "só o dono pode dissolver a guilda");
        self.guild_raw(g, Kind::Dissolve)?;
        Ok(())
    }

    pub fn set_guild_meta(&self, g: &GuildId, name: &str, icon: Option<Vec<u8>>) -> Result<()> {
        let (s, _) = self.require(g, perm::MANAGE_SERVER)?;
        ensure!(!name.trim().is_empty(), "dê um nome para a guilda");
        let icon = icon.unwrap_or_else(|| s.icon.clone());
        self.guild_raw(g, Kind::Meta { name: name.into(), icon })?;
        Ok(())
    }

    /// Cria (id = None) ou altera um canal. Devolve o ID.
    pub fn upsert_channel(&self, g: &GuildId, id: Option<ChannelId>, name: &str, topic: &str, voice: bool) -> Result<ChannelId> {
        let (s, _) = self.require(g, perm::MANAGE_CHANNELS)?;
        ensure!(!name.trim().is_empty(), "dê um nome ao canal");
        let (id, position) = match id.and_then(|i| s.channels.iter().find(|c| c.id == i)) {
            Some(c) => (c.id, c.position),
            None => {
                let pos = s.channels.iter().filter(|c| c.voice == voice).map(|c| c.position + 1).max().unwrap_or(0);
                (guild::new_id(), pos)
            }
        };
        self.guild_raw(
            g,
            Kind::Channel { id, name: name.into(), topic: topic.into(), voice, position, deleted: false },
        )?;
        Ok(id)
    }

    pub fn delete_channel(&self, g: &GuildId, id: &ChannelId) -> Result<()> {
        let (s, _) = self.require(g, perm::MANAGE_CHANNELS)?;
        let c = s.channels.iter().find(|c| c.id == *id).context("canal não existe")?;
        ensure!(c.voice || s.text_channels().count() > 1, "a guilda precisa de pelo menos um canal de texto");
        self.guild_raw(
            g,
            Kind::Channel { id: *id, name: c.name.clone(), topic: String::new(), voice: c.voice, position: c.position, deleted: true },
        )?;
        Ok(())
    }

    /// Cria (id = None, logo acima de @todos ou abaixo do seu cargo) ou altera um cargo.
    pub fn upsert_role(&self, g: &GuildId, id: Option<RoleId>, name: &str, color: u32, perms: u64) -> Result<RoleId> {
        let (s, me) = self.require(g, perm::MANAGE_ROLES)?;
        if id == Some(guild::EVERYONE) {
            self.guild_raw(g, Kind::Role { id: guild::EVERYONE, name: String::new(), color: 0, perms, position: 0, deleted: false })?;
            return Ok(guild::EVERYONE);
        }
        ensure!(!name.trim().is_empty(), "dê um nome ao cargo");
        let my_top = s.top(&me);
        let (id, position) = match id.and_then(|i| s.role(&i)) {
            Some(r) => (r.id, r.position),
            None => {
                let max = s.roles.iter().map(|r| r.position).max().unwrap_or(0);
                let pos = if s.is_owner(&me) { max + 1 } else { (my_top - 1).max(1) };
                (guild::new_id(), pos)
            }
        };
        ensure!(s.is_owner(&me) || position < my_top, "só dá para mexer em cargos abaixo do seu");
        self.guild_raw(g, Kind::Role { id, name: name.into(), color, perms, position, deleted: false })?;
        Ok(id)
    }

    /// Sobe (`up = true`) ou desce um cargo, trocando de lugar com o vizinho.
    pub fn move_role(&self, g: &GuildId, id: &RoleId, up: bool) -> Result<()> {
        let (s, me) = self.require(g, perm::MANAGE_ROLES)?;
        let roles: Vec<&guild::Role> = s.roles.iter().filter(|r| r.id != guild::EVERYONE).collect();
        let i = roles.iter().position(|r| r.id == *id).context("cargo não existe")?;
        let j = if up { i.checked_sub(1) } else { (i + 1 < roles.len()).then_some(i + 1) };
        let Some(j) = j else { return Ok(()) };
        let (a, b) = (roles[i], roles[j]);
        let top = s.top(&me);
        ensure!(s.is_owner(&me) || (a.position < top && b.position < top), "só dá para mexer em cargos abaixo do seu");
        let (pa, pb) = if a.position == b.position {
            if up { (a.position + 1, b.position) } else { (a.position, b.position + 1) }
        } else {
            (b.position, a.position)
        };
        let (a, b) = (a.clone(), b.clone());
        self.guild_raw(g, Kind::Role { id: a.id, name: a.name, color: a.color, perms: a.perms, position: pa.max(1), deleted: false })?;
        self.guild_raw(g, Kind::Role { id: b.id, name: b.name, color: b.color, perms: b.perms, position: pb.max(1), deleted: false })?;
        Ok(())
    }

    pub fn delete_role(&self, g: &GuildId, id: &RoleId) -> Result<()> {
        let (s, _) = self.require(g, perm::MANAGE_ROLES)?;
        let r = s.role(id).context("cargo não existe")?;
        ensure!(r.id != guild::EVERYONE, "@todos não pode ser apagado");
        self.guild_raw(g, Kind::Role { id: r.id, name: r.name.clone(), color: r.color, perms: r.perms, position: r.position, deleted: true })?;
        Ok(())
    }

    pub fn set_member_roles(&self, g: &GuildId, user: &UserId, roles: Vec<RoleId>) -> Result<()> {
        let (s, me) = self.require(g, perm::MANAGE_ROLES)?;
        ensure!(*user == me || s.outranks(&me, user), "essa pessoa tem cargo igual ou acima do seu");
        self.guild_raw(g, Kind::SetRoles { user: *user.as_bytes(), roles })?;
        Ok(())
    }

    pub fn kick(&self, g: &GuildId, user: &UserId, reason: &str) -> Result<()> {
        let (s, me) = self.require(g, perm::KICK)?;
        ensure!(s.outranks(&me, user), "essa pessoa tem cargo igual ou acima do seu");
        self.guild_raw(g, Kind::Kick { user: *user.as_bytes(), reason: reason.into() })?;
        Ok(())
    }

    pub fn ban(&self, g: &GuildId, user: &UserId, reason: &str, purge: bool) -> Result<()> {
        let (s, me) = self.require(g, perm::BAN)?;
        ensure!(*user != me, "você não pode se banir");
        ensure!(s.outranks(&me, user), "essa pessoa tem cargo igual ou acima do seu");
        self.guild_raw(g, Kind::Ban { user: *user.as_bytes(), reason: reason.into(), purge })?;
        Ok(())
    }

    pub fn unban(&self, g: &GuildId, user: &UserId) -> Result<()> {
        self.require(g, perm::BAN)?;
        self.guild_raw(g, Kind::Unban { user: *user.as_bytes() })?;
        Ok(())
    }

    /// Perfil novo vai para todas as guildas (nome/foto/endereços).
    pub(super) fn guild_profile_changed(&self) {
        let Some(me) = self.user_id() else { return };
        let (nick, avatar) = self.me();
        for s in self.joined_states() {
            if s.is_member(&me) && s.dissolved.is_none() {
                let _ = self.guild_raw(&s.id, Kind::Profile { nick: nick.clone(), avatar: avatar.clone(), code: self.guild_code(&s.id) });
            }
        }
    }

    // ------------------------------------------------------------ rede

    fn guild_broadcast(&self, g: &GuildId, w: Wire, except: Option<DeviceId>) {
        let Some(s) = self.guild(g) else { return };
        for x in self.inner.sessions.lock().unwrap().values() {
            if x.alive() && Some(x.device) != except && s.is_member(&x.user) {
                let _ = x.tx.send(w.clone());
            }
        }
    }

    fn send_events(&self, s: &Session, g: &GuildId, events: Vec<Signed>) {
        let mut chunk = Vec::new();
        let mut size = 0;
        for e in events {
            size += e.body.len() + e.sig.len() + 8;
            chunk.push(e);
            if size > CHUNK_BYTES || chunk.len() >= 500 {
                let _ = s.tx.send(Wire::GuildEvents { guild: *g, events: std::mem::take(&mut chunk) });
                size = 0;
            }
        }
        if !chunk.is_empty() {
            let _ = s.tx.send(Wire::GuildEvents { guild: *g, events: chunk });
        }
    }

    /// Começo de sessão: sincroniza guildas em comum e pede entradas pendentes.
    pub(super) fn guild_session_start(&self, s: &Session) {
        let mut shared = false;
        for st in self.joined_states() {
            if st.is_member(&s.user) {
                shared = true;
                let have = self.inner.store.guild_vector(&st.id).unwrap_or_default();
                let _ = s.tx.send(Wire::GuildSync { guild: st.id, have });
            }
        }
        if shared && self.friend(&s.user).is_none() {
            self.emit(Event::Presence { peer: s.user, online: true });
        }
        self.ask_join(s);
        self.ask_previews(s);
    }

    pub(super) fn handle_guild(&self, w: Wire, s: &Session) {
        let st = &self.inner.store;
        match w {
            Wire::GuildSync { guild, have } => {
                let Some(state) = self.guild(&guild) else { return };
                let member = state.is_member(&s.user);
                // ex-membro: recebe só os eventos de controle (fica sabendo que saiu,
                // foi expulso ou que a guilda acabou), nada de mensagens
                if !member && !state.history.contains_key(&s.user) {
                    return;
                }
                let missing = st.guild_missing(&guild, &have, !member).unwrap_or_default();
                if !missing.is_empty() {
                    self.send_events(s, &guild, missing);
                }
                // o outro tem algo que eu não tenho? pede de volta
                if member && st.guild_joined(&guild).unwrap_or(false) {
                    let mine: HashMap<[u8; 32], u64> = st.guild_vector(&guild).unwrap_or_default().into_iter().collect();
                    if have.iter().any(|(d, n)| mine.get(d).is_none_or(|m| n > m)) {
                        let _ = s.tx.send(Wire::GuildSync { guild, have: mine.into_iter().collect() });
                    }
                }
            }
            Wire::GuildEvents { guild, events } => {
                let member = st.guild_joined(&guild).unwrap_or(false)
                    && self.guild(&guild).is_some_and(|x| x.is_member(&s.user));
                let joining = self.inner.joins.lock().unwrap().get(&guild).is_some_and(|j| j.devices.contains(&s.device));
                // quem acabou de apresentar convite manda o próprio evento de entrada
                let guest = st.guild_joined(&guild).unwrap_or(false)
                    && self.inner.guests.lock().unwrap().get(&s.device).is_some_and(|g| g.contains(&guild));
                if member || joining || guest {
                    if let Err(e) = self.ingest(&guild, events, Some(s.device)) {
                        debug!("eventos recusados: {e:#}");
                    }
                }
            }
            Wire::JoinRequest { guild, invite } => {
                let now = now_ms();
                let reason = match (st.guild_joined(&guild).unwrap_or(false), self.guild(&guild)) {
                    (true, Some(g)) if g.bans.contains_key(&s.user) => Some("você está banido desta guilda"),
                    (true, Some(g)) if g.invite_valid(&invite, now) => None,
                    (true, Some(_)) => Some("o convite expirou ou foi revogado"),
                    _ => Some("este aparelho não está mais nesta guilda"),
                };
                match reason {
                    None => {
                        self.inner.guests.lock().unwrap().entry(s.device).or_default().insert(guild);
                        let all = st.guild_missing(&guild, &[], false).unwrap_or_default();
                        self.send_events(s, &guild, all);
                        let _ = s.tx.send(Wire::JoinReply { guild, ok: true, reason: String::new() });
                    }
                    Some(r) => {
                        let _ = s.tx.send(Wire::JoinReply { guild, ok: false, reason: r.into() });
                    }
                }
            }
            Wire::GuildPreviewReq { guild, invite } => {
                // só conta de uma guilda em que estou e para quem tem um convite dela
                let info = match (st.guild_joined(&guild).unwrap_or(false), self.guild(&guild)) {
                    (true, Some(g)) if g.invites.contains_key(&invite) && !g.bans.contains_key(&s.user) => {
                        Some(self.preview_of(&g, &invite))
                    }
                    _ => None,
                };
                let _ = s.tx.send(Wire::GuildPreview { guild, info });
            }
            Wire::GuildPreview { guild, info } => {
                let Some(mut info) = info else { return };
                let mut jobs = self.inner.previews.lock().unwrap();
                let Some(j) = jobs.get_mut(&guild) else { return };
                if !j.devices.contains(&s.device) {
                    return;
                }
                info.name = info.name.chars().take(100).collect();
                info.about = info.about.chars().take(300).collect();
                if info.icon.len() > 512 * 1024 {
                    info.icon.clear();
                }
                if j.info.as_ref() != Some(&info) {
                    j.info = Some(info);
                    drop(jobs);
                    self.emit(Event::GuildPreview(guild));
                }
            }
            Wire::JoinReply { guild, ok, reason } => {
                if !self.inner.joins.lock().unwrap().contains_key(&guild) {
                    return;
                }
                if ok {
                    self.complete_join(&guild);
                } else {
                    // outro aparelho do convite pode ainda aceitar; se era o único, falha
                    let fail = {
                        let mut j = self.inner.joins.lock().unwrap();
                        let only = j.get(&guild).is_some_and(|p| p.devices.len() <= 1);
                        if only {
                            j.remove(&guild);
                        }
                        only
                    };
                    if fail {
                        self.emit(Event::Joined(Err(reason)));
                    }
                }
            }
            Wire::GuildTyping { guild, channel } => {
                if self.guild(&guild).is_some_and(|x| x.is_member(&s.user)) {
                    self.emit(Event::GuildTyping { guild, channel, user: s.user });
                }
            }
            _ => {}
        }
    }

    /// Confere, guarda, aplica e repassa eventos de uma guilda.
    pub(super) fn ingest(&self, g: &GuildId, events: Vec<Signed>, from: Option<DeviceId>) -> Result<()> {
        let st = &self.inner.store;
        let mut ok = Vec::new();
        for e in events {
            let Ok(v) = e.verify() else { continue };
            if v.guild != *g || v.ev.cert.issued_at < st.not_before(&v.user).unwrap_or(0) {
                continue;
            }
            ok.push(v);
        }
        let idx = st.guild_insert(&ok)?;
        if idx.is_empty() {
            return Ok(());
        }
        let new: Vec<guild::Verified> = idx.into_iter().map(|i| ok[i].clone()).collect();
        let control = new.iter().any(|e| e.ev.kind.is_control());
        let me = self.user_id();
        let old = self.guild(g);
        let was_member = me.is_some_and(|me| old.as_ref().is_some_and(|s| s.is_member(&me)));

        let state = if control || self.inner.guilds.lock().unwrap().get(g).is_none() {
            let s = Arc::new(guild::load_state(st, g)?);
            self.inner.guilds.lock().unwrap().insert(*g, s.clone());
            s
        } else {
            self.guild(g).context("guilda")?
        };
        let mut out = Ingested::default();
        let msgs = if control {
            st.guild_pending_messages(g)?
        } else {
            new.iter().filter(|e| !e.ev.kind.is_control()).cloned().collect()
        };
        st.guild_apply_messages(&state, msgs, &mut out)?;

        // repassa para os outros membros (inundação com deduplicação), inclusive
        // quem acabou de sair por causa destes eventos (fica sabendo que saiu)
        let w = Wire::GuildEvents { guild: *g, events: new.iter().map(|e| e.signed.clone()).collect() };
        for x in self.inner.sessions.lock().unwrap().values() {
            let member = state.is_member(&x.user) || old.as_ref().is_some_and(|o| o.is_member(&x.user));
            if x.alive() && Some(x.device) != from && member {
                let _ = x.tx.send(w.clone());
            }
        }

        if control {
            // endereços de aparelhos de membros (para conectar sem relay)
            for (dev, code) in &state.codes {
                if Some(*dev) == Some(self.id()) || code.is_empty() {
                    continue;
                }
                let user = state.devices.get(dev).copied();
                if st.device(dev).ok().flatten().is_none_or(|d| d.code.is_none()) {
                    let _ = st.upsert_device(dev, user.as_ref(), None, Some(code), None);
                }
            }
            if let Some(me) = me
                && ((was_member && !state.is_member(&me)) || state.dissolved.is_some())
                && st.guild_joined(g).unwrap_or(false)
            {
                let reason = if let Some(b) = state.bans.get(&me) {
                    let by = state.name_of(&b.by);
                    if b.reason.is_empty() { format!("Você foi banido de {} por {by}.", state.name) } else { format!("Você foi banido de {} por {by}: {}", state.name, b.reason) }
                } else if state.dissolved.is_some() && !state.is_owner(&me) {
                    format!("{} foi dissolvida pelo dono.", state.name)
                } else if state.dissolved.is_some() {
                    String::new()
                } else if new.iter().any(|e| e.user == me && matches!(e.ev.kind, Kind::Leave)) {
                    String::new()
                } else {
                    format!("Você foi expulso de {}.", state.name)
                };
                let _ = st.guild_set_left(g, &reason);
                self.emit(Event::GuildGone { id: *g, name: state.name.clone(), reason });
            }
            self.emit(Event::Guild { id: *g });
            self.voice_prune(g);
        }
        for (channel, id, is_new) in out.messages {
            self.emit(Event::GuildMessage { guild: *g, channel, id, new: is_new });
            if is_new
                && let Some(m) = self.guild_message(&id)
                && let Some(f) = &m.file
                && Some(m.author) != me
                && !m.deleted
            {
                self.maybe_auto_download(id, f);
            }
        }
        Ok(())
    }

    /// Aparelhos de membros das minhas guildas (para manter conectado).
    pub(super) fn guild_dial_targets(&self) -> Vec<DeviceId> {
        let me = self.user_id();
        let mut v = Vec::new();
        for s in self.joined_states() {
            if s.dissolved.is_some() {
                continue;
            }
            for (d, u) in &s.devices {
                // modo relay: membros comuns não discam direto uns nos outros
                if Some(*u) != me && s.is_member(u) && *d != self.id() && self.direct_allowed(u, d) {
                    v.push(*d);
                }
            }
        }
        v.sort();
        v.dedup();
        v
    }

    /// Quem pode ter o arquivo de uma mensagem: o autor primeiro, depois os outros membros.
    pub(super) fn guild_file_sessions(&self, m: &GuildMsg) -> Vec<Session> {
        let Some(s) = self.guild(&m.guild) else { return vec![] };
        let mut v: Vec<Session> = self
            .inner
            .sessions
            .lock()
            .unwrap()
            .values()
            .filter(|x| x.alive() && s.is_member(&x.user))
            .cloned()
            .collect();
        v.sort_by_key(|x| (x.user != m.author, std::cmp::Reverse(x.since)));
        v
    }

    /// Anti-entropia: de tempos em tempos compara com quem está conectado
    /// (cobre eventos perdidos em quedas e corridas de entrada/saída).
    pub(super) fn guild_resync(&self) {
        let sessions: Vec<Session> = self.inner.sessions.lock().unwrap().values().filter(|s| s.alive()).cloned().collect();
        for st in self.joined_states() {
            let peers: Vec<&Session> = sessions.iter().filter(|s| st.is_member(&s.user) || st.history.contains_key(&s.user)).collect();
            if peers.is_empty() {
                continue;
            }
            let have = self.inner.store.guild_vector(&st.id).unwrap_or_default();
            for s in peers {
                let _ = s.tx.send(Wire::GuildSync { guild: st.id, have: have.clone() });
            }
        }
    }

    /// Entradas que ninguém respondeu.
    pub(super) fn expire_joins(&self) {
        let expired: Vec<String> = {
            let mut j = self.inner.joins.lock().unwrap();
            let e: Vec<GuildId> = j.iter().filter(|(_, p)| p.started.elapsed() > Duration::from_secs(45)).map(|(g, _)| *g).collect();
            e.iter().filter_map(|g| j.remove(g)).map(|p| p.name).collect()
        };
        for name in expired {
            self.emit(Event::Joined(Err(format!(
                "Ninguém de {name} respondeu. Quem te convidou precisa estar com o Carillon aberto."
            ))));
        }
    }
}

fn chan(name: &str, voice: bool, position: i32) -> Kind {
    Kind::Channel { id: guild::new_id(), name: name.into(), topic: String::new(), voice, position, deleted: false }
}
