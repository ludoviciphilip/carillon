//! Guildas (os "servidores" do Discord; aqui não existe servidor nenhum).
//!
//! Não existe servidor central: um servidor é um **registro de eventos
//! assinados** que cada membro guarda inteiro e replica para os outros.
//!
//! - Cada evento é assinado pela chave do aparelho e leva o certificado
//!   (aparelho → conta). Quem age é sempre uma *conta*.
//! - O ID do servidor é o hash do evento de criação (`Genesis`), então ninguém
//!   consegue forjar outro servidor com o mesmo ID nem trocar o dono.
//! - O estado (canais, cargos, membros, banimentos, convites) é calculado
//!   aplicando os eventos de controle em ordem determinística
//!   `(ts, aparelho, seq)`; cada evento só vale se o autor tinha permissão
//!   naquele ponto. Todo mundo com o mesmo conjunto de eventos chega no mesmo
//!   estado, sem precisar de ninguém "mandando".
//! - Cada aparelho numera seus eventos (seq 1, 2, 3…) por servidor. A
//!   sincronização troca "até onde tenho de cada aparelho" e manda o resto.
//!
//! Limite honesto: apagar/banir obriga clientes honestos. Uma cópia
//! modificada pode guardar o que quiser; só não consegue forjar eventos.

use std::collections::{BTreeMap, HashMap, HashSet};

use anyhow::{Context, Result, anyhow, ensure};
use iroh::{PublicKey, SecretKey, Signature};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};

use crate::{
    identity::{DeviceCert, DeviceId, UserId},
    proto::{FileMeta, MsgId},
    store::Store,
};

pub type GuildId = [u8; 32];
pub type ChannelId = [u8; 16];
pub type RoleId = [u8; 16];
pub type InviteId = [u8; 16];

/// O cargo "@todos" (todo membro tem).
pub const EVERYONE: RoleId = [0; 16];
const EVENT_CTX: &[u8] = b"carillon/guild-event/v1\n";
pub const MAX_ICON: usize = 256 * 1024;

pub mod perm {
    pub const ADMIN: u64 = 1 << 0;
    pub const MANAGE_SERVER: u64 = 1 << 1;
    pub const MANAGE_CHANNELS: u64 = 1 << 2;
    pub const MANAGE_ROLES: u64 = 1 << 3;
    pub const KICK: u64 = 1 << 4;
    pub const BAN: u64 = 1 << 5;
    pub const MANAGE_MESSAGES: u64 = 1 << 6;
    pub const CREATE_INVITE: u64 = 1 << 7;
    pub const SEND: u64 = 1 << 8;
    pub const ATTACH: u64 = 1 << 9;
    pub const CONNECT: u64 = 1 << 10;
    pub const SPEAK: u64 = 1 << 11;
    pub const ALL: u64 = (1 << 12) - 1;
    pub const EVERYONE_DEFAULT: u64 = SEND | ATTACH | CREATE_INVITE | CONNECT | SPEAK;

    /// (bit, nome, explicação) para a tela de cargos.
    pub const LIST: &[(u64, &str, &str)] = &[
        (ADMIN, "Administrador", "Todas as permissões. Só não mexe no dono nem em cargos acima."),
        (MANAGE_SERVER, "Gerenciar guilda", "Mudar nome e ícone, revogar convites."),
        (MANAGE_CHANNELS, "Gerenciar canais", "Criar, renomear e apagar canais."),
        (MANAGE_ROLES, "Gerenciar cargos", "Criar cargos abaixo do seu e dar/tirar cargos."),
        (KICK, "Expulsar membros", "Tirar alguém da guilda (pode voltar com convite)."),
        (BAN, "Banir membros", "Tirar e impedir de voltar."),
        (MANAGE_MESSAGES, "Gerenciar mensagens", "Apagar mensagens de qualquer pessoa."),
        (CREATE_INVITE, "Criar convites", "Gerar códigos para outras pessoas entrarem."),
        (SEND, "Enviar mensagens", "Escrever nos canais de texto."),
        (ATTACH, "Enviar arquivos", "Anexar imagens e arquivos."),
        (CONNECT, "Entrar em canais de voz", "Entrar nas salas e ouvir."),
        (SPEAK, "Falar e transmitir", "Falar nas salas de voz e compartilhar a tela."),
    ];
}

/// Tipos de evento. **Só acrescentar no fim** (a ordem vai para o fio).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum Kind {
    Genesis { name: String, nick: String, code: String },
    Meta { name: String, icon: Vec<u8> },
    Channel { id: ChannelId, name: String, topic: String, voice: bool, position: i32, deleted: bool },
    Role { id: RoleId, name: String, color: u32, perms: u64, position: i32, deleted: bool },
    SetRoles { user: [u8; 32], roles: Vec<RoleId> },
    Invite { id: InviteId, expires: i64, revoked: bool },
    Join { invite: InviteId, nick: String, code: String },
    Profile { nick: String, avatar: Vec<u8>, code: String },
    Leave,
    Kick { user: [u8; 32], reason: String },
    Ban { user: [u8; 32], reason: String, purge: bool },
    Unban { user: [u8; 32] },
    Dissolve,
    Msg { channel: ChannelId, body: String, file: Option<FileMeta>, reply: Option<MsgId> },
    Edit { msg: MsgId, body: String },
    Delete { msg: MsgId },
    /// Descrição da guilda (aparece no cartão de convite). v0.15.
    About { text: String },
    /// Modo relay (só o dono): todo o tráfego entre membros passa pelos `relays`
    /// (contas); ninguém conecta direto em ninguém. `fallback`: sem nenhum relay online,
    /// volta ao P2P direto. Lista vazia = guilda comum. Público para todos. v0.15.
    Network { relays: Vec<[u8; 32]>, fallback: bool },
}

impl Kind {
    /// Mensagens (e edições/remoções) não mudam o estado do servidor.
    pub fn is_control(&self) -> bool {
        !matches!(self, Kind::Msg { .. } | Kind::Edit { .. } | Kind::Delete { .. })
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    /// Zeros no `Genesis` (o ID do servidor é o hash dele).
    pub guild: GuildId,
    pub seq: u64,
    pub ts: i64,
    pub cert: DeviceCert,
    pub kind: Kind,
}

/// Evento como vai no fio e no disco: bytes exatos + assinatura do aparelho.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Signed {
    pub body: Vec<u8>,
    pub sig: Vec<u8>,
}

#[derive(Debug, Clone)]
pub struct Verified {
    pub ev: Event,
    pub id: MsgId,
    pub guild: GuildId,
    pub user: UserId,
    pub device: DeviceId,
    pub signed: Signed,
}

pub fn event_id(body: &[u8]) -> MsgId {
    blake3::hash(body).as_bytes()[..16].try_into().unwrap()
}

impl Signed {
    pub fn create(key: &SecretKey, cert: &DeviceCert, guild: GuildId, seq: u64, ts: i64, kind: Kind) -> Result<Signed> {
        ensure!(key.public().as_bytes() == &cert.device, "certificado de outro aparelho");
        let ev = Event { guild, seq, ts, cert: cert.clone(), kind };
        let body = postcard::to_stdvec(&ev)?;
        let sig = key.sign(&[EVENT_CTX, &body].concat()).to_bytes().to_vec();
        Ok(Signed { body, sig })
    }

    /// Confere assinatura e certificado.
    pub fn verify(&self) -> Result<Verified> {
        let v = self.decode()?;
        let sig: [u8; 64] = self.sig.as_slice().try_into().context("assinatura com tamanho errado")?;
        v.device
            .verify(&[EVENT_CTX, &self.body].concat(), &Signature::from_bytes(&sig))
            .map_err(|_| anyhow!("assinatura do evento não confere"))?;
        let (user, device) = v.ev.cert.verify()?;
        ensure!(user == v.user && device == v.device, "certificado inconsistente");
        Ok(v)
    }

    /// Só decodifica (para eventos já conferidos que estão no disco).
    pub fn decode(&self) -> Result<Verified> {
        let ev: Event = postcard::from_bytes(&self.body).context("evento ilegível")?;
        let user = PublicKey::from_bytes(&ev.cert.user)?;
        let device = PublicKey::from_bytes(&ev.cert.device)?;
        let guild = if matches!(ev.kind, Kind::Genesis { .. }) {
            ensure!(ev.guild == [0; 32], "genesis com servidor");
            *blake3::hash(&self.body).as_bytes()
        } else {
            ev.guild
        };
        Ok(Verified { id: event_id(&self.body), guild, user, device, ev, signed: self.clone() })
    }
}

// ------------------------------------------------------------------ estado

#[derive(Debug, Clone)]
pub struct Channel {
    pub id: ChannelId,
    pub name: String,
    pub topic: String,
    pub voice: bool,
    pub position: i32,
}

#[derive(Debug, Clone)]
pub struct Role {
    pub id: RoleId,
    pub name: String,
    pub color: u32,
    pub perms: u64,
    pub position: i32,
}

#[derive(Debug, Clone)]
pub struct Member {
    pub user: UserId,
    pub nick: String,
    pub avatar: Vec<u8>,
    pub roles: Vec<RoleId>,
    pub joined: i64,
}

#[derive(Debug, Clone)]
pub struct Ban {
    pub by: UserId,
    pub ts: i64,
    pub reason: String,
    pub purge: bool,
    pub nick: String,
}

#[derive(Debug, Clone)]
pub struct InviteInfo {
    pub id: InviteId,
    pub by: UserId,
    pub created: i64,
    pub expires: i64,
    pub revoked: bool,
}

#[derive(Debug, Clone)]
pub struct AuditEntry {
    pub ts: i64,
    pub actor: UserId,
    pub text: String,
}

#[derive(Debug, Clone)]
pub struct GuildState {
    pub id: GuildId,
    pub name: String,
    pub icon: Vec<u8>,
    pub owner: Option<UserId>,
    pub created: i64,
    /// Ordenados por posição.
    pub channels: Vec<Channel>,
    pub deleted_channels: HashSet<ChannelId>,
    /// Do mais alto para o mais baixo; o último é sempre @todos.
    pub roles: Vec<Role>,
    pub members: HashMap<UserId, Member>,
    pub bans: HashMap<UserId, Ban>,
    pub invites: HashMap<InviteId, InviteInfo>,
    /// Períodos de participação [entrada, saída) de cada conta.
    pub history: HashMap<UserId, Vec<(i64, i64)>>,
    /// Nomes conhecidos (inclusive de quem saiu), para mostrar mensagens antigas.
    pub names: HashMap<UserId, String>,
    pub devices: HashMap<DeviceId, UserId>,
    pub codes: HashMap<DeviceId, String>,
    pub dissolved: Option<i64>,
    pub audit: Vec<AuditEntry>,
    /// Nome de usuário na guilda (`@luisteste`): único, sem espaços nem acentos,
    /// fixo desde a primeira entrada. Calculado aqui, igual em todo PC.
    pub handles: HashMap<UserId, String>,
    /// Descrição (vazia = usa o tópico do primeiro canal).
    pub about: String,
    /// Relays da guilda (vazio = P2P direto entre membros).
    pub relays: Vec<UserId>,
    /// Sem relay online, libera o P2P direto?
    pub relay_fallback: bool,
}

pub enum MsgCheck {
    Ok,
    /// Ainda falta algum evento (entrada do autor, criação do canal).
    Pending,
    Reject,
}

impl GuildState {
    fn new(id: GuildId) -> Self {
        GuildState {
            id,
            name: String::new(),
            icon: Vec::new(),
            owner: None,
            created: 0,
            channels: Vec::new(),
            deleted_channels: HashSet::new(),
            roles: vec![Role {
                id: EVERYONE,
                name: "@todos".into(),
                color: 0,
                perms: perm::EVERYONE_DEFAULT,
                position: 0,
            }],
            members: HashMap::new(),
            bans: HashMap::new(),
            invites: HashMap::new(),
            history: HashMap::new(),
            names: HashMap::new(),
            devices: HashMap::new(),
            codes: HashMap::new(),
            dissolved: None,
            audit: Vec::new(),
            handles: HashMap::new(),
            about: String::new(),
            relays: Vec::new(),
            relay_fallback: false,
        }
    }

    /// A guilda está no modo relay?
    pub fn relay_mode(&self) -> bool {
        !self.relays.is_empty()
    }

    /// Esta conta é relay (e ainda membro)?
    pub fn is_relay(&self, u: &UserId) -> bool {
        self.relays.contains(u) && self.is_member(u)
    }

    /// Descrição para mostrar: a própria ou o tópico do primeiro canal de texto.
    pub fn description(&self) -> String {
        if !self.about.trim().is_empty() {
            return self.about.clone();
        }
        self.channels.iter().find(|c| !c.voice).map(|c| c.topic.clone()).unwrap_or_default()
    }

    fn assign_handle(&mut self, u: UserId, nick: &str) {
        if self.handles.contains_key(&u) {
            return;
        }
        let base = slug(nick);
        let taken: HashSet<&str> = self.handles.values().map(String::as_str).collect();
        let mut h = base.clone();
        let mut i = 2;
        while taken.contains(h.as_str()) || h == "todos" {
            h = format!("{base}{i}");
            i += 1;
        }
        self.handles.insert(u, h);
    }

    pub fn handle_of(&self, u: &UserId) -> Option<&str> {
        self.handles.get(u).map(String::as_str)
    }

    pub fn user_by_handle(&self, h: &str) -> Option<UserId> {
        let h = h.to_lowercase();
        self.handles.iter().find(|(_, v)| **v == h).map(|(u, _)| *u)
    }

    /// Menções `@usuario` no texto: (início, fim, conta) em bytes.
    pub fn mentions(&self, body: &str) -> Vec<(usize, usize, UserId)> {
        let mut out = Vec::new();
        for (i, _) in body.match_indices('@') {
            // não pega e-mails (letra antes do @)
            if body[..i].chars().next_back().is_some_and(|c| c.is_alphanumeric()) {
                continue;
            }
            let rest = &body[i + 1..];
            let end = rest.find(|c: char| !(c.is_ascii_alphanumeric())).unwrap_or(rest.len());
            if end == 0 {
                continue;
            }
            if let Some(u) = self.user_by_handle(&rest[..end]) {
                out.push((i, i + 1 + end, u));
            }
        }
        out
    }

    pub fn mentions_user(&self, body: &str, u: &UserId) -> bool {
        self.mentions(body).iter().any(|(_, _, x)| x == u)
    }

    /// Calcula o estado a partir dos eventos de controle (em qualquer ordem).
    pub fn build(id: GuildId, mut events: Vec<Verified>) -> GuildState {
        events.sort_by(|a, b| {
            (a.ev.ts, a.device.as_bytes(), a.ev.seq).cmp(&(b.ev.ts, b.device.as_bytes(), b.ev.seq))
        });
        let mut s = GuildState::new(id);
        for e in &events {
            if e.guild == id {
                s.apply(e);
            }
        }
        s
    }

    pub fn is_owner(&self, u: &UserId) -> bool {
        self.owner.as_ref() == Some(u)
    }

    pub fn is_member(&self, u: &UserId) -> bool {
        self.members.contains_key(u)
    }

    pub fn role(&self, id: &RoleId) -> Option<&Role> {
        self.roles.iter().find(|r| r.id == *id)
    }

    pub fn perms(&self, u: &UserId) -> u64 {
        if self.is_owner(u) {
            return perm::ALL;
        }
        let Some(m) = self.members.get(u) else { return 0 };
        let mut p = self.role(&EVERYONE).map_or(0, |r| r.perms);
        for r in &m.roles {
            if let Some(r) = self.role(r) {
                p |= r.perms;
            }
        }
        if p & perm::ADMIN != 0 { perm::ALL } else { p }
    }

    pub fn can(&self, u: &UserId, p: u64) -> bool {
        self.perms(u) & p == p
    }

    /// Posição do cargo mais alto (dono = infinito).
    pub fn top(&self, u: &UserId) -> i32 {
        if self.is_owner(u) {
            return i32::MAX;
        }
        self.members
            .get(u)
            .map(|m| m.roles.iter().filter_map(|r| self.role(r)).map(|r| r.position).max().unwrap_or(0))
            .unwrap_or(-1)
    }

    /// `a` pode agir sobre `b` (expulsar, banir, mexer nos cargos)?
    pub fn outranks(&self, a: &UserId, b: &UserId) -> bool {
        if self.is_owner(b) {
            return false;
        }
        self.is_owner(a) || self.top(a) > self.top(b)
    }

    /// Cor do nome (cargo colorido mais alto).
    pub fn color(&self, u: &UserId) -> Option<u32> {
        let m = self.members.get(u)?;
        self.roles.iter().find(|r| r.color != 0 && m.roles.contains(&r.id)).map(|r| r.color)
    }

    pub fn name_of(&self, u: &UserId) -> String {
        self.members
            .get(u)
            .map(|m| m.nick.clone())
            .or_else(|| self.names.get(u).cloned())
            .unwrap_or_else(|| u.fmt_short().to_string())
    }

    pub fn invite_valid(&self, id: &InviteId, at: i64) -> bool {
        self.dissolved.is_none()
            && self.invites.get(id).is_some_and(|i| !i.revoked && (i.expires == 0 || at < i.expires))
    }

    pub fn text_channels(&self) -> impl Iterator<Item = &Channel> {
        self.channels.iter().filter(|c| !c.voice)
    }

    fn sort(&mut self) {
        self.channels.sort_by(|a, b| (a.voice, a.position, &a.name).cmp(&(b.voice, b.position, &b.name)));
        // do mais alto para o mais baixo; @todos sempre no fim
        self.roles.sort_by_key(|r| (r.id == EVERYONE, -(r.position as i64), r.name.clone()));
    }

    fn close_history(&mut self, u: &UserId, ts: i64) {
        if let Some(v) = self.history.get_mut(u)
            && let Some(last) = v.last_mut()
            && last.1 == i64::MAX
        {
            last.1 = ts;
        }
    }

    fn log(&mut self, ts: i64, actor: UserId, text: String) {
        self.audit.push(AuditEntry { ts, actor, text });
    }

    /// Aplica um evento de controle; `false` se não valia.
    pub fn apply(&mut self, e: &Verified) -> bool {
        let u = e.user;
        let ts = e.ev.ts;
        if !e.ev.kind.is_control() {
            return false;
        }
        if let Kind::Genesis { name, nick, code } = &e.ev.kind {
            if self.owner.is_some() {
                return false;
            }
            self.owner = Some(u);
            self.name = clip(name, 64);
            self.created = ts;
            self.members.insert(u, Member { user: u, nick: clip(nick, 32), avatar: vec![], roles: vec![], joined: ts });
            self.names.insert(u, clip(nick, 32));
            self.assign_handle(u, nick);
            self.history.insert(u, vec![(ts, i64::MAX)]);
            self.devices.insert(e.device, u);
            self.codes.insert(e.device, code.clone());
            self.log(ts, u, format!("fundou a guilda {}", self.name));
            return true;
        }
        if self.owner.is_none() || ts < self.created || self.dissolved.is_some() {
            return false;
        }
        let ok = self.apply_inner(e);
        if ok {
            self.devices.insert(e.device, u);
            self.sort();
        }
        ok
    }

    fn apply_inner(&mut self, e: &Verified) -> bool {
        let u = e.user;
        let ts = e.ev.ts;
        let member = self.is_member(&u);
        if !member && !matches!(e.ev.kind, Kind::Join { .. }) {
            return false;
        }
        match &e.ev.kind {
            Kind::Genesis { .. } | Kind::Msg { .. } | Kind::Edit { .. } | Kind::Delete { .. } => false,
            Kind::Meta { name, icon } => {
                if !self.can(&u, perm::MANAGE_SERVER) || icon.len() > MAX_ICON || name.trim().is_empty() {
                    return false;
                }
                let name = clip(name, 64);
                if name != self.name {
                    self.log(ts, u, format!("renomeou a guilda para {name}"));
                }
                self.name = name;
                self.icon = icon.clone();
                true
            }
            Kind::Channel { id, name, topic, voice, position, deleted } => {
                if !self.can(&u, perm::MANAGE_CHANNELS) || self.deleted_channels.contains(id) {
                    return false;
                }
                let old = self.channels.iter().position(|c| c.id == *id);
                if *deleted {
                    if let Some(i) = old {
                        let c = self.channels.remove(i);
                        self.deleted_channels.insert(*id);
                        self.log(ts, u, format!("apagou o canal #{}", c.name));
                        return true;
                    }
                    return false;
                }
                let c = Channel { id: *id, name: channel_name(name, *voice), topic: clip(topic, 256), voice: *voice, position: *position };
                match old {
                    Some(i) => {
                        if self.channels[i].voice != *voice {
                            return false;
                        }
                        self.channels[i] = c;
                    }
                    None => {
                        self.log(ts, u, format!("criou o canal {}{}", if *voice { "🔊 " } else { "#" }, c.name));
                        self.channels.push(c);
                    }
                }
                true
            }
            Kind::Role { id, name, color, perms, position, deleted } => {
                if !self.can(&u, perm::MANAGE_ROLES) {
                    return false;
                }
                let owner = self.is_owner(&u);
                let my_top = self.top(&u);
                let my_perms = self.perms(&u);
                if *id == EVERYONE {
                    if *deleted || (!owner && my_perms & perm::ADMIN == 0 && perms & !my_perms != 0) {
                        return false;
                    }
                    if let Some(r) = self.roles.iter_mut().find(|r| r.id == EVERYONE) {
                        r.perms = perms & perm::ALL;
                    }
                    self.log(ts, u, "mudou as permissões de @todos".into());
                    return true;
                }
                let existing = self.roles.iter().position(|r| r.id == *id);
                if let Some(i) = existing
                    && !owner
                    && self.roles[i].position >= my_top
                {
                    return false;
                }
                if *deleted {
                    let Some(i) = existing else { return false };
                    let r = self.roles.remove(i);
                    for m in self.members.values_mut() {
                        m.roles.retain(|x| x != id);
                    }
                    self.log(ts, u, format!("apagou o cargo {}", r.name));
                    return true;
                }
                if *position < 1 || (!owner && *position >= my_top) {
                    return false;
                }
                if !owner && my_perms & perm::ADMIN == 0 && perms & !my_perms != 0 {
                    return false;
                }
                let r = Role { id: *id, name: clip(name, 32), color: *color & 0xffffff, perms: perms & perm::ALL, position: *position };
                match existing {
                    Some(i) => self.roles[i] = r,
                    None => {
                        self.log(ts, u, format!("criou o cargo {}", r.name));
                        self.roles.push(r);
                    }
                }
                true
            }
            Kind::SetRoles { user, roles } => {
                let Ok(target) = PublicKey::from_bytes(user) else { return false };
                if !self.can(&u, perm::MANAGE_ROLES) || !self.is_member(&target) {
                    return false;
                }
                if target != u && !self.outranks(&u, &target) {
                    return false;
                }
                let owner = self.is_owner(&u);
                let my_top = self.top(&u);
                let mut new: Vec<RoleId> = roles.iter().copied().filter(|r| *r != EVERYONE && self.role(r).is_some()).collect();
                new.sort();
                new.dedup();
                let old = self.members[&target].roles.clone();
                let changed: Vec<&RoleId> = old.iter().filter(|r| !new.contains(r)).chain(new.iter().filter(|r| !old.contains(r))).collect();
                if !owner && changed.iter().any(|r| self.role(r).is_none_or(|r| r.position >= my_top)) {
                    return false;
                }
                let names: Vec<String> = new.iter().filter_map(|r| self.role(r)).map(|r| r.name.clone()).collect();
                let tn = self.name_of(&target);
                self.members.get_mut(&target).unwrap().roles = new;
                self.log(
                    e.ev.ts,
                    u,
                    if names.is_empty() { format!("tirou os cargos de {tn}") } else { format!("deu a {tn}: {}", names.join(", ")) },
                );
                true
            }
            Kind::Invite { id, expires, revoked } => {
                let manage = self.perms(&u) & perm::MANAGE_SERVER != 0;
                let can_create = self.can(&u, perm::CREATE_INVITE);
                match self.invites.get_mut(id) {
                None if !revoked => {
                    if !can_create {
                        return false;
                    }
                    self.invites.insert(*id, InviteInfo { id: *id, by: u, created: ts, expires: *expires, revoked: false });
                    true
                }
                Some(i) if *revoked => {
                    if i.by != u && !manage {
                        return false;
                    }
                    i.revoked = true;
                    true
                }
                _ => false,
                }
            }
            Kind::Join { invite, nick, code } => {
                let nick = clip(nick, 32);
                self.codes.insert(e.device, code.clone());
                if let Some(m) = self.members.get_mut(&u) {
                    m.nick = nick.clone();
                    self.names.insert(u, nick);
                    return true;
                }
                if self.bans.contains_key(&u) || !self.invite_valid(invite, ts) {
                    return false;
                }
                self.members.insert(u, Member { user: u, nick: nick.clone(), avatar: vec![], roles: vec![], joined: ts });
                self.names.insert(u, nick.clone());
                self.assign_handle(u, &nick);
                self.history.entry(u).or_default().push((ts, i64::MAX));
                self.log(ts, u, format!("{nick} entrou"));
                true
            }
            Kind::Profile { nick, avatar, code } => {
                if avatar.len() > MAX_ICON {
                    return false;
                }
                let m = self.members.get_mut(&u).unwrap();
                m.nick = clip(nick, 32);
                m.avatar = avatar.clone();
                self.names.insert(u, clip(nick, 32));
                self.codes.insert(e.device, code.clone());
                true
            }
            Kind::Leave => {
                if self.is_owner(&u) {
                    return false;
                }
                let n = self.name_of(&u);
                self.members.remove(&u);
                self.close_history(&u, ts);
                self.log(ts, u, format!("{n} saiu"));
                true
            }
            Kind::Kick { user, reason } => {
                let Ok(t) = PublicKey::from_bytes(user) else { return false };
                if !self.can(&u, perm::KICK) || !self.is_member(&t) || !self.outranks(&u, &t) {
                    return false;
                }
                let n = self.name_of(&t);
                self.members.remove(&t);
                self.close_history(&t, ts);
                self.log(ts, u, format!("expulsou {n}{}", reason_suffix(reason)));
                true
            }
            Kind::Ban { user, reason, purge } => {
                let Ok(t) = PublicKey::from_bytes(user) else { return false };
                if !self.can(&u, perm::BAN) || t == u || !self.outranks(&u, &t) {
                    return false;
                }
                let n = self.name_of(&t);
                self.members.remove(&t);
                self.close_history(&t, ts);
                self.bans.insert(t, Ban { by: u, ts, reason: clip(reason, 200), purge: *purge, nick: n.clone() });
                self.log(ts, u, format!("baniu {n}{}{}", reason_suffix(reason), if *purge { " e apagou as mensagens" } else { "" }));
                true
            }
            Kind::Unban { user } => {
                let Ok(t) = PublicKey::from_bytes(user) else { return false };
                if !self.can(&u, perm::BAN) {
                    return false;
                }
                match self.bans.remove(&t) {
                    Some(b) => {
                        self.log(ts, u, format!("desbaniu {}", b.nick));
                        true
                    }
                    None => false,
                }
            }
            Kind::Dissolve => {
                if !self.is_owner(&u) {
                    return false;
                }
                self.dissolved = Some(ts);
                self.log(ts, u, "dissolveu a guilda".into());
                true
            }
            Kind::About { text } => {
                if !self.can(&u, perm::MANAGE_SERVER) {
                    return false;
                }
                self.about = clip(text, 300);
                self.log(ts, u, "mudou a descrição da guilda".into());
                true
            }
            Kind::Network { relays, fallback } => {
                if !self.is_owner(&u) || relays.len() > 8 {
                    return false;
                }
                let mut v: Vec<UserId> = relays.iter().filter_map(|b| PublicKey::from_bytes(b).ok()).collect();
                v.dedup();
                let was = self.relay_mode();
                self.relays = v;
                self.relay_fallback = *fallback;
                let text = match (was, self.relay_mode()) {
                    (_, true) => {
                        let names: Vec<String> = self.relays.iter().map(|r| self.name_of(r)).collect();
                        format!(
                            "pôs a guilda no modo relay (passa por: {}; P2P direto {})",
                            names.join(", "),
                            if *fallback { "liberado se nenhum estiver online" } else { "nunca" }
                        )
                    }
                    (true, false) => "voltou a guilda para o P2P direto".into(),
                    (false, false) => return true,
                };
                self.log(ts, u, text);
                true
            }
        }
    }

    /// A mensagem de `user` em `channel` no instante `ts` vale?
    pub fn check_msg(&self, user: &UserId, ts: i64, channel: &ChannelId) -> MsgCheck {
        if self.dissolved.is_some_and(|d| ts >= d) {
            return MsgCheck::Reject;
        }
        if self.bans.get(user).is_some_and(|b| b.purge) {
            return MsgCheck::Reject;
        }
        let Some(h) = self.history.get(user) else { return MsgCheck::Pending };
        if !h.iter().any(|(a, b)| ts >= *a && ts < *b) {
            return MsgCheck::Reject;
        }
        if self.deleted_channels.contains(channel) {
            return MsgCheck::Reject;
        }
        match self.channels.iter().find(|c| c.id == *channel) {
            None => MsgCheck::Pending,
            Some(c) if c.voice => MsgCheck::Reject,
            Some(_) if self.is_member(user) && !self.can(user, perm::SEND) => MsgCheck::Reject,
            Some(_) => MsgCheck::Ok,
        }
    }
}

/// Apelido → nome de usuário: minúsculas, sem acentos, sem espaços nem símbolos.
pub fn slug(nick: &str) -> String {
    let mut out = String::new();
    for c in nick.to_lowercase().chars() {
        let c = match c {
            'á' | 'à' | 'â' | 'ã' | 'ä' | 'å' => 'a',
            'é' | 'è' | 'ê' | 'ë' => 'e',
            'í' | 'ì' | 'î' | 'ï' => 'i',
            'ó' | 'ò' | 'ô' | 'õ' | 'ö' => 'o',
            'ú' | 'ù' | 'û' | 'ü' => 'u',
            'ç' => 'c',
            'ñ' => 'n',
            c => c,
        };
        if c.is_ascii_alphanumeric() {
            out.push(c);
        }
    }
    let out: String = out.chars().take(20).collect();
    if out.is_empty() { "membro".into() } else { out }
}

fn clip(s: &str, n: usize) -> String {
    s.trim().chars().take(n).collect()
}

fn reason_suffix(r: &str) -> String {
    if r.trim().is_empty() { String::new() } else { format!(" (motivo: {})", clip(r, 200)) }
}

/// Nome de canal: texto em minúsculas com hífens (como no Discord); voz livre.
pub fn channel_name(s: &str, voice: bool) -> String {
    let s = clip(s, 48);
    if voice {
        return s;
    }
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        if c.is_whitespace() || c == '-' {
            if !out.ends_with('-') && !out.is_empty() {
                out.push('-');
            }
        } else if c.is_alphanumeric() || c == '_' {
            out.push(c);
        }
    }
    let out = out.trim_end_matches('-').to_string();
    if out.is_empty() { "canal".into() } else { out }
}

// ------------------------------------------------------------------ banco

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS guilds (
    id BLOB PRIMARY KEY,
    joined INTEGER NOT NULL,
    left_at INTEGER NOT NULL DEFAULT 0,
    left_reason TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS gevents (
    guild BLOB NOT NULL,
    device BLOB NOT NULL,
    seq INTEGER NOT NULL,
    id BLOB NOT NULL UNIQUE,
    user BLOB NOT NULL,
    ts INTEGER NOT NULL,
    control INTEGER NOT NULL,
    status INTEGER NOT NULL DEFAULT 0,
    body BLOB NOT NULL,
    sig BLOB NOT NULL,
    PRIMARY KEY (guild, device, seq)
);
CREATE INDEX IF NOT EXISTS gevents_ctl ON gevents (guild, control, status);
CREATE TABLE IF NOT EXISTS gmsgs (
    id BLOB PRIMARY KEY,
    guild BLOB NOT NULL,
    channel BLOB NOT NULL,
    author BLOB NOT NULL,
    ts INTEGER NOT NULL,
    body TEXT NOT NULL,
    file BLOB,
    file_path TEXT,
    reply BLOB,
    edited INTEGER NOT NULL DEFAULT 0,
    deleted INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS gmsgs_chan ON gmsgs (guild, channel, ts);
CREATE INDEX IF NOT EXISTS gmsgs_author ON gmsgs (guild, author);
CREATE TABLE IF NOT EXISTS gdeletes (
    msg BLOB NOT NULL,
    by_user BLOB NOT NULL,
    moderator INTEGER NOT NULL,
    PRIMARY KEY (msg, by_user)
);
CREATE TABLE IF NOT EXISTS gread (
    guild BLOB NOT NULL,
    channel BLOB NOT NULL,
    ts INTEGER NOT NULL,
    PRIMARY KEY (guild, channel)
);
";

/// Status de evento de mensagem no banco.
const PENDING: i64 = 0;
const APPLIED: i64 = 1;
const REJECTED: i64 = 2;

#[derive(Debug, Clone)]
pub struct GuildMsg {
    pub id: MsgId,
    pub guild: GuildId,
    pub channel: ChannelId,
    pub author: UserId,
    pub ts: i64,
    pub body: String,
    pub file: Option<FileMeta>,
    pub file_path: Option<String>,
    pub reply: Option<MsgId>,
    pub edited: i64,
    pub deleted: bool,
}

const GMSG_COLS: &str = "id, guild, channel, author, ts, body, file, file_path, reply, edited, deleted";

fn arr<const N: usize>(v: Vec<u8>) -> rusqlite::Result<[u8; N]> {
    v.try_into().map_err(|_| rusqlite::Error::InvalidColumnType(0, "blob".into(), rusqlite::types::Type::Blob))
}

fn gmsg_from_row(r: &rusqlite::Row) -> rusqlite::Result<GuildMsg> {
    let file: Option<Vec<u8>> = r.get(6)?;
    let reply: Option<Vec<u8>> = r.get(8)?;
    let author: [u8; 32] = arr(r.get(3)?)?;
    Ok(GuildMsg {
        id: arr(r.get(0)?)?,
        guild: arr(r.get(1)?)?,
        channel: arr(r.get(2)?)?,
        author: PublicKey::from_bytes(&author)
            .map_err(|_| rusqlite::Error::InvalidColumnType(3, "author".into(), rusqlite::types::Type::Blob))?,
        ts: r.get(4)?,
        body: r.get(5)?,
        file: file.and_then(|f| postcard::from_bytes(&f).ok()),
        file_path: r.get(7)?,
        reply: reply.and_then(|r| r.try_into().ok()),
        edited: r.get(9)?,
        deleted: r.get::<_, i64>(10)? != 0,
    })
}

/// O que aconteceu ao ingerir eventos.
#[derive(Debug, Default)]
pub struct Ingested {
    pub new: Vec<Verified>,
    pub control_changed: bool,
    /// Mensagens criadas/alteradas: (canal, id, nova?).
    pub messages: Vec<(ChannelId, MsgId, bool)>,
}

impl Store {
    pub fn guild_ids(&self, include_left: bool) -> Result<Vec<(GuildId, i64, String)>> {
        let db = self.db();
        let mut st = db.prepare("SELECT id, left_at, left_reason FROM guilds ORDER BY joined")?;
        let v: Vec<(GuildId, i64, String)> = st
            .query_map([], |r| Ok((arr(r.get(0)?)?, r.get(1)?, r.get(2)?)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v.into_iter().filter(|g| include_left || g.1 == 0).collect())
    }

    pub fn guild_joined(&self, g: &GuildId) -> Result<bool> {
        let db = self.db();
        Ok(db
            .query_row("SELECT left_at FROM guilds WHERE id = ?1", [g.as_slice()], |r| r.get::<_, i64>(0))
            .optional()?
            .is_some_and(|l| l == 0))
    }

    pub fn guild_set_joined(&self, g: &GuildId) -> Result<()> {
        let db = self.db();
        db.execute(
            "INSERT INTO guilds (id, joined) VALUES (?1, ?2)
             ON CONFLICT(id) DO UPDATE SET left_at = 0, left_reason = '', joined = excluded.joined",
            params![g.as_slice(), crate::store::now_ms()],
        )?;
        Ok(())
    }

    pub fn guild_set_left(&self, g: &GuildId, reason: &str) -> Result<()> {
        let db = self.db();
        db.execute(
            "UPDATE guilds SET left_at = ?2, left_reason = ?3 WHERE id = ?1 AND left_at = 0",
            params![g.as_slice(), crate::store::now_ms(), reason],
        )?;
        Ok(())
    }

    /// Insere eventos já conferidos; devolve só os novos.
    pub fn guild_insert(&self, evs: &[Verified]) -> Result<Vec<usize>> {
        let mut db = self.db();
        let tx = db.transaction()?;
        let mut new = Vec::new();
        {
            let mut st = tx.prepare(
                "INSERT OR IGNORE INTO gevents (guild, device, seq, id, user, ts, control, body, sig)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            )?;
            for (i, e) in evs.iter().enumerate() {
                let n = st.execute(params![
                    e.guild.as_slice(),
                    e.device.as_bytes().as_slice(),
                    e.ev.seq as i64,
                    e.id.as_slice(),
                    e.user.as_bytes().as_slice(),
                    e.ev.ts,
                    e.ev.kind.is_control() as i64,
                    e.signed.body,
                    e.signed.sig,
                ])?;
                if n > 0 {
                    new.push(i);
                }
            }
        }
        tx.commit()?;
        Ok(new)
    }

    fn guild_events_where(&self, g: &GuildId, cond: &str) -> Result<Vec<Verified>> {
        let db = self.db();
        let mut st = db.prepare(&format!("SELECT body, sig FROM gevents WHERE guild = ?1 AND {cond} ORDER BY ts, device, seq"))?;
        let rows: Vec<(Vec<u8>, Vec<u8>)> =
            st.query_map([g.as_slice()], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<rusqlite::Result<_>>()?;
        Ok(rows.into_iter().filter_map(|(body, sig)| Signed { body, sig }.decode().ok()).collect())
    }

    pub fn guild_control_events(&self, g: &GuildId) -> Result<Vec<Verified>> {
        self.guild_events_where(g, "control = 1")
    }

    pub fn guild_pending_messages(&self, g: &GuildId) -> Result<Vec<Verified>> {
        self.guild_events_where(g, &format!("control = 0 AND status = {PENDING}"))
    }

    pub fn guild_set_status(&self, id: &MsgId, status: i64) -> Result<()> {
        let db = self.db();
        db.execute("UPDATE gevents SET status = ?2 WHERE id = ?1", params![id.as_slice(), status])?;
        Ok(())
    }

    /// Até que `seq` tenho de cada aparelho (sem buracos).
    pub fn guild_vector(&self, g: &GuildId) -> Result<Vec<([u8; 32], u64)>> {
        let db = self.db();
        let mut st = db.prepare("SELECT device, seq FROM gevents WHERE guild = ?1 ORDER BY device, seq")?;
        let rows: Vec<([u8; 32], u64)> = st
            .query_map([g.as_slice()], |r| Ok((arr(r.get(0)?)?, r.get::<_, i64>(1)? as u64)))?
            .collect::<rusqlite::Result<_>>()?;
        let mut out: Vec<([u8; 32], u64)> = Vec::new();
        for (d, s) in rows {
            match out.last_mut() {
                Some((ld, ls)) if *ld == d => {
                    if s == *ls + 1 {
                        *ls = s;
                    }
                }
                _ => {
                    if s == 1 {
                        out.push((d, 1));
                    } else {
                        out.push((d, 0));
                    }
                }
            }
        }
        Ok(out)
    }

    /// Eventos que quem tem `have` ainda não tem (em ordem de tempo).
    /// `control_only`: só eventos de controle (para ex-membros saberem que saíram).
    pub fn guild_missing(&self, g: &GuildId, have: &[([u8; 32], u64)], control_only: bool) -> Result<Vec<Signed>> {
        let have: HashMap<[u8; 32], u64> = have.iter().copied().collect();
        let db = self.db();
        let cond = if control_only { "AND control = 1" } else { "" };
        let mut st =
            db.prepare(&format!("SELECT device, seq, body, sig FROM gevents WHERE guild = ?1 {cond} ORDER BY ts, device, seq"))?;
        let rows = st.query_map([g.as_slice()], |r| {
            Ok((arr::<32>(r.get(0)?)?, r.get::<_, i64>(1)? as u64, r.get::<_, Vec<u8>>(2)?, r.get::<_, Vec<u8>>(3)?))
        })?;
        let mut out = Vec::new();
        for row in rows {
            let (d, s, body, sig) = row?;
            if have.get(&d).is_none_or(|h| s > *h) {
                out.push(Signed { body, sig });
            }
        }
        Ok(out)
    }

    pub fn guild_next_seq(&self, g: &GuildId, device: &DeviceId) -> Result<u64> {
        let db = self.db();
        let m: Option<i64> = db.query_row(
            "SELECT MAX(seq) FROM gevents WHERE guild = ?1 AND device = ?2",
            params![g.as_slice(), device.as_bytes().as_slice()],
            |r| r.get(0),
        )?;
        Ok(m.unwrap_or(0) as u64 + 1)
    }

    pub fn gmsg(&self, id: &MsgId) -> Result<Option<GuildMsg>> {
        let db = self.db();
        Ok(db
            .query_row(&format!("SELECT {GMSG_COLS} FROM gmsgs WHERE id = ?1"), [id.as_slice()], gmsg_from_row)
            .optional()?)
    }

    /// Últimas `limit` mensagens do canal, da mais antiga para a mais nova.
    pub fn gmsgs(&self, g: &GuildId, ch: &ChannelId, limit: usize) -> Result<Vec<GuildMsg>> {
        let db = self.db();
        let mut st = db.prepare(&format!(
            "SELECT * FROM (SELECT {GMSG_COLS} FROM gmsgs WHERE guild = ?1 AND channel = ?2 ORDER BY ts DESC, id DESC LIMIT ?3)
             ORDER BY ts, id"
        ))?;
        let v = st
            .query_map(params![g.as_slice(), ch.as_slice(), limit as i64], gmsg_from_row)?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn gmsg_set_file_path(&self, id: &MsgId, path: &str) -> Result<()> {
        let db = self.db();
        db.execute("UPDATE gmsgs SET file_path = ?2 WHERE id = ?1", params![id.as_slice(), path])?;
        Ok(())
    }

    /// Mensagens não lidas por canal (sem contar as minhas).
    pub fn guild_unread(&self, g: &GuildId, me: &UserId) -> Result<HashMap<ChannelId, u32>> {
        let db = self.db();
        let mut st = db.prepare(
            "SELECT m.channel, COUNT(*) FROM gmsgs m LEFT JOIN gread r ON r.guild = m.guild AND r.channel = m.channel
             WHERE m.guild = ?1 AND m.deleted = 0 AND m.author != ?2 AND m.ts > COALESCE(r.ts, 0)
             GROUP BY m.channel",
        )?;
        let v = st
            .query_map(params![g.as_slice(), me.as_bytes().as_slice()], |r| Ok((arr(r.get(0)?)?, r.get::<_, i64>(1)? as u32)))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(v)
    }

    pub fn guild_mark_read(&self, g: &GuildId, ch: &ChannelId) -> Result<()> {
        let db = self.db();
        let ts: i64 = db.query_row(
            "SELECT COALESCE(MAX(ts), 0) FROM gmsgs WHERE guild = ?1 AND channel = ?2",
            params![g.as_slice(), ch.as_slice()],
            |r| r.get(0),
        )?;
        db.execute(
            "INSERT INTO gread (guild, channel, ts) VALUES (?1, ?2, ?3)
             ON CONFLICT(guild, channel) DO UPDATE SET ts = MAX(gread.ts, excluded.ts)",
            params![g.as_slice(), ch.as_slice(), ts],
        )?;
        Ok(())
    }

    /// Aplica eventos de mensagem (novos e pendentes) contra o estado.
    pub fn guild_apply_messages(&self, state: &GuildState, evs: Vec<Verified>, out: &mut Ingested) -> Result<()> {
        for e in evs {
            match &e.ev.kind {
                Kind::Msg { channel, body, file, reply } => {
                    match state.check_msg(&e.user, e.ev.ts, channel) {
                        MsgCheck::Pending => continue,
                        MsgCheck::Reject => {
                            self.guild_set_status(&e.id, REJECTED)?;
                            continue;
                        }
                        MsgCheck::Ok => {}
                    }
                    let db = self.db();
                    // já apagada antes de chegar?
                    let deleted: bool = db
                        .query_row(
                            "SELECT 1 FROM gdeletes WHERE msg = ?1 AND (moderator = 1 OR by_user = ?2)",
                            params![e.id.as_slice(), e.user.as_bytes().as_slice()],
                            |_| Ok(()),
                        )
                        .optional()?
                        .is_some();
                    let file_b = file.as_ref().map(|f| postcard::to_stdvec(f)).transpose()?;
                    let n = db.execute(
                        &format!("INSERT OR IGNORE INTO gmsgs ({GMSG_COLS}) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, NULL, ?8, 0, ?9)"),
                        params![
                            e.id.as_slice(),
                            e.guild.as_slice(),
                            channel.as_slice(),
                            e.user.as_bytes().as_slice(),
                            e.ev.ts,
                            clip(body, 8000),
                            file_b,
                            reply.map(|r| r.to_vec()),
                            deleted as i64,
                        ],
                    )?;
                    db.execute("UPDATE gevents SET status = ?2 WHERE id = ?1", params![e.id.as_slice(), APPLIED])?;
                    if n > 0 {
                        out.messages.push((*channel, e.id, true));
                    }
                }
                Kind::Edit { msg, body } => {
                    let db = self.db();
                    let n = db.execute(
                        "UPDATE gmsgs SET body = ?3, edited = ?4 WHERE id = ?1 AND author = ?2 AND edited < ?4 AND deleted = 0",
                        params![msg.as_slice(), e.user.as_bytes().as_slice(), clip(body, 8000), e.ev.ts],
                    )?;
                    db.execute("UPDATE gevents SET status = ?2 WHERE id = ?1", params![e.id.as_slice(), APPLIED])?;
                    drop(db);
                    if n > 0
                        && let Some(m) = self.gmsg(msg)?
                    {
                        out.messages.push((m.channel, m.id, false));
                    }
                }
                Kind::Delete { msg } => {
                    let moderator = state.can(&e.user, perm::MANAGE_MESSAGES);
                    let db = self.db();
                    db.execute(
                        "INSERT OR IGNORE INTO gdeletes (msg, by_user, moderator) VALUES (?1, ?2, ?3)",
                        params![msg.as_slice(), e.user.as_bytes().as_slice(), moderator as i64],
                    )?;
                    let n = db.execute(
                        "UPDATE gmsgs SET deleted = 1 WHERE id = ?1 AND deleted = 0 AND (?3 = 1 OR author = ?2)",
                        params![msg.as_slice(), e.user.as_bytes().as_slice(), moderator as i64],
                    )?;
                    db.execute("UPDATE gevents SET status = ?2 WHERE id = ?1", params![e.id.as_slice(), APPLIED])?;
                    drop(db);
                    if n > 0
                        && let Some(m) = self.gmsg(msg)?
                    {
                        out.messages.push((m.channel, m.id, false));
                    }
                }
                _ => {}
            }
        }
        // banidos com "apagar mensagens"
        for (u, b) in &state.bans {
            if b.purge {
                let db = self.db();
                let mut st = db.prepare("SELECT id, channel FROM gmsgs WHERE guild = ?1 AND author = ?2 AND deleted = 0")?;
                let ids: Vec<(MsgId, ChannelId)> = st
                    .query_map(params![state.id.as_slice(), u.as_bytes().as_slice()], |r| Ok((arr(r.get(0)?)?, arr(r.get(1)?)?)))?
                    .collect::<rusqlite::Result<_>>()?;
                drop(st);
                db.execute(
                    "UPDATE gmsgs SET deleted = 1 WHERE guild = ?1 AND author = ?2",
                    params![state.id.as_slice(), u.as_bytes().as_slice()],
                )?;
                for (id, ch) in ids {
                    out.messages.push((ch, id, false));
                }
            }
        }
        Ok(())
    }
}

/// Estado a partir do banco.
pub fn load_state(store: &Store, g: &GuildId) -> Result<GuildState> {
    Ok(GuildState::build(*g, store.guild_control_events(g)?))
}

pub fn new_id<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    for x in b.iter_mut() {
        *x = rand::random();
    }
    b
}

/// Para a tela: membros ordenados (cargo mais alto, depois nome).
pub fn sorted_members(s: &GuildState) -> Vec<&Member> {
    let mut v: Vec<&Member> = s.members.values().collect();
    v.sort_by(|a, b| {
        s.top(&b.user).cmp(&s.top(&a.user)).then_with(|| a.nick.to_lowercase().cmp(&b.nick.to_lowercase()))
    });
    v
}

/// Grupo de exibição (cargo mais alto com cor ou "Membros").
pub fn hoist(s: &GuildState, u: &UserId) -> Option<RoleId> {
    let m = s.members.get(u)?;
    s.roles.iter().find(|r| r.id != EVERYONE && m.roles.contains(&r.id)).map(|r| r.id)
}

pub type Vector = Vec<([u8; 32], u64)>;

/// Para mapas ordenados por ID.
pub type GuildMap<T> = BTreeMap<GuildId, T>;

#[cfg(test)]
mod tests {
    use super::*;

    struct Who {
        key: SecretKey,
        cert: DeviceCert,
        seq: u64,
    }

    impl Who {
        fn new(name: &str) -> Who {
            let master = SecretKey::generate();
            let key = SecretKey::generate();
            let cert = DeviceCert::issue(&master, &key.public(), name, 1);
            Who { key, cert, seq: 0 }
        }
        fn user(&self) -> UserId {
            PublicKey::from_bytes(&self.cert.user).unwrap()
        }
        fn ev(&mut self, g: GuildId, ts: i64, k: Kind) -> Verified {
            self.seq += 1;
            Signed::create(&self.key, &self.cert, g, self.seq, ts, k).unwrap().verify().unwrap()
        }
    }

    #[test]
    fn permissoes_e_hierarquia() {
        let mut dono = Who::new("dono");
        let mut moder = Who::new("mod");
        let mut zé = Who::new("zé");
        let genesis_ev = dono.ev([0; 32], 10, Kind::Genesis { name: "Sala".into(), nick: "Dono".into(), code: String::new() });
        let g = genesis_ev.guild;
        let ch: ChannelId = new_id();
        let inv: InviteId = new_id();
        let role: RoleId = new_id();
        let mut evs = vec![
            genesis_ev,
            dono.ev(g, 11, Kind::Channel { id: ch, name: "Geral Bate Papo".into(), topic: "".into(), voice: false, position: 0, deleted: false }),
            dono.ev(g, 12, Kind::Invite { id: inv, expires: 0, revoked: false }),
            moder.ev(g, 13, Kind::Join { invite: inv, nick: "Mod".into(), code: String::new() }),
            zé.ev(g, 14, Kind::Join { invite: inv, nick: "Zé".into(), code: String::new() }),
            // zé tenta criar cargo: não pode
            zé.ev(g, 15, Kind::Role { id: new_id(), name: "Rei".into(), color: 0, perms: perm::ALL, position: 5, deleted: false }),
            dono.ev(g, 16, Kind::Role { id: role, name: "Moderação".into(), color: 0x3ba55d, perms: perm::KICK | perm::MANAGE_MESSAGES, position: 1, deleted: false }),
            dono.ev(g, 17, Kind::SetRoles { user: *moder.user().as_bytes(), roles: vec![role] }),
            // mod tenta banir (não tem BAN) e expulsar o dono
            moder.ev(g, 18, Kind::Ban { user: *zé.user().as_bytes(), reason: "".into(), purge: false }),
            moder.ev(g, 19, Kind::Kick { user: *dono.user().as_bytes(), reason: "".into() }),
            // zé tenta expulsar o mod
            zé.ev(g, 20, Kind::Kick { user: *moder.user().as_bytes(), reason: "".into() }),
        ];
        let s = GuildState::build(g, evs.clone());
        assert_eq!(s.name, "Sala");
        assert_eq!(s.channels[0].name, "geral-bate-papo");
        assert_eq!(s.members.len(), 3);
        assert_eq!(s.roles.len(), 2, "Rei não foi criado");
        assert!(s.can(&moder.user(), perm::KICK));
        assert!(!s.can(&zé.user(), perm::KICK));
        assert!(s.bans.is_empty());
        assert!(s.is_member(&dono.user()) && s.is_member(&moder.user()));
        assert!(matches!(s.check_msg(&zé.user(), 30, &ch), MsgCheck::Ok));

        // mod expulsa o zé (pode), ordem de chegada não importa
        evs.push(moder.ev(g, 21, Kind::Kick { user: *zé.user().as_bytes(), reason: "spam".into() }));
        evs.reverse();
        let s = GuildState::build(g, evs.clone());
        assert!(!s.is_member(&zé.user()));
        assert!(matches!(s.check_msg(&zé.user(), 20, &ch), MsgCheck::Ok), "mensagem de antes da expulsão vale");
        assert!(matches!(s.check_msg(&zé.user(), 22, &ch), MsgCheck::Reject));
        assert!(s.audit.iter().any(|a| a.text.contains("expulsou Zé (motivo: spam)")));

        // zé volta com o convite; dono bane com limpeza; convite revogado
        evs.push(zé.ev(g, 30, Kind::Join { invite: inv, nick: "Zé".into(), code: String::new() }));
        evs.push(dono.ev(g, 31, Kind::Ban { user: *zé.user().as_bytes(), reason: "".into(), purge: true }));
        evs.push(zé.ev(g, 32, Kind::Join { invite: inv, nick: "Zé".into(), code: String::new() }));
        let s = GuildState::build(g, evs.clone());
        assert!(!s.is_member(&zé.user()), "banido não volta");
        assert!(matches!(s.check_msg(&zé.user(), 20, &ch), MsgCheck::Reject), "purge apaga as antigas");

        // estranho com genesis falso não vira dono
        let mut intruso = Who::new("x");
        evs.push(intruso.ev(g, 40, Kind::Meta { name: "Hackeado".into(), icon: vec![] }));
        let s = GuildState::build(g, evs);
        assert_eq!(s.name, "Sala");
    }

    #[test]
    fn assinatura_e_id() {
        let mut a = Who::new("a");
        let genesis_ev = a.ev([0; 32], 1, Kind::Genesis { name: "x".into(), nick: "a".into(), code: String::new() });
        let mut bad = genesis_ev.signed.clone();
        bad.body[5] ^= 1;
        assert!(bad.verify().is_err());
        // outro aparelho não assina pelo cert alheio
        let other = SecretKey::generate();
        assert!(Signed::create(&other, &a.cert, genesis_ev.guild, 2, 2, Kind::Leave).is_err());
    }

    #[test]
    fn nomes_de_usuario_e_mencoes() {
        assert_eq!(slug("Luis Teste"), "luisteste");
        assert_eq!(slug("João Ação!"), "joaoacao");
        assert_eq!(slug("🔔🔔"), "membro");
        let mut dono = Who::new("a");
        let mut b = Who::new("b");
        let mut c = Who::new("c");
        let mut d = Who::new("d");
        let genesis_ev = dono.ev([0; 32], 1, Kind::Genesis { name: "x".into(), nick: "Luis".into(), code: String::new() });
        let g = genesis_ev.guild;
        let inv: InviteId = new_id();
        let evs = vec![
            genesis_ev,
            dono.ev(g, 2, Kind::Invite { id: inv, expires: 0, revoked: false }),
            b.ev(g, 3, Kind::Join { invite: inv, nick: "Luis Teste".into(), code: String::new() }),
            c.ev(g, 4, Kind::Join { invite: inv, nick: "luis".into(), code: String::new() }),
            d.ev(g, 5, Kind::Join { invite: inv, nick: "Todos".into(), code: String::new() }),
            // troca de apelido não muda o nome de usuário
            b.ev(g, 6, Kind::Profile { nick: "Outro Nome".into(), avatar: vec![], code: String::new() }),
        ];
        let s = GuildState::build(g, evs);
        assert_eq!(s.handle_of(&dono.user()), Some("luis"));
        assert_eq!(s.handle_of(&b.user()), Some("luisteste"));
        assert_eq!(s.handle_of(&c.user()), Some("luis2"));
        assert_eq!(s.handle_of(&d.user()), Some("todos2"), "@todos é reservado");
        let body = "oi @luisteste, e @luis! email@luis não conta. @LUIS2";
        assert!(s.mentions_user(body, &b.user()));
        assert!(s.mentions_user(body, &dono.user()));
        assert!(s.mentions_user(body, &c.user()));
        assert_eq!(s.mentions(body).len(), 3);
        assert!(!s.mentions_user("só @luisteste", &dono.user()), "@luisteste não marca o @luis");
    }

    #[test]
    fn nomes_de_canal() {
        assert_eq!(channel_name("  Avisos Gerais! ", false), "avisos-gerais");
        assert_eq!(channel_name("Sala de Voz", true), "Sala de Voz");
        assert_eq!(channel_name("---", false), "canal");
    }
}
