//! Guildas na interface: barra de guildas, canais, conversa do canal, lista de
//! membros, convites, configurações (cargos, membros, banimentos, registro).

use std::{path::PathBuf, sync::Arc, time::Instant};

use carillon_core::{
    EndpointId, MsgId,
    guild::{self, ChannelId, GuildId, GuildMsg, GuildState, InviteId, RoleId, perm},
    is_image,
};
use iced::{
    Alignment, Color, Element, Length, Task, alignment,
    widget::{
        Column, button, column, container, image, mouse_area, operation, rich_text, row, scrollable, space, span,
        stack, text, text_input, toggler, tooltip,
    },
};

use crate::{
    App, COMPOSER, MSG_LOG, Modal, Msg, View,
    style::*,
    to_bottom,
    ui::{self, BOLD, ICONS, MEDIUM, SEMIBOLD, avatar, avatar_presence, icon},
};

const GUILD_INPUT: &str = "guild-input";

// ------------------------------------------------------------------ tipos

pub struct GuildAdd {
    pub name: String,
    pub code: String,
    pub error: Option<String>,
    pub joining: bool,
}

pub struct ChannelForm {
    pub guild: GuildId,
    pub id: Option<ChannelId>,
    pub name: String,
    pub topic: String,
    pub voice: bool,
    pub error: Option<String>,
}

#[derive(Clone)]
pub struct RoleForm {
    pub id: Option<RoleId>,
    pub name: String,
    pub color: u32,
    pub perms: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum STab {
    Overview,
    Roles,
    Members,
    Invites,
    Bans,
    Audit,
    Network,
}

pub struct Settings {
    pub guild: GuildId,
    pub tab: STab,
    pub name: String,
    /// Descrição (cartão de convite).
    pub about: String,
    /// Rascunho do modo relay.
    pub relays: Vec<EndpointId>,
    pub fallback: bool,
    pub icon: Option<Vec<u8>>,
    pub icon_handle: Option<image::Handle>,
    pub role: Option<RoleForm>,
    pub msg: Option<Result<String, String>>,
}

pub struct MemberForm {
    pub guild: GuildId,
    pub user: EndpointId,
    pub reason: String,
    pub purge: bool,
    /// Some(false) = confirmando expulsão, Some(true) = banimento.
    pub confirm: Option<bool>,
    pub error: Option<String>,
}

pub enum GModal {
    Add(GuildAdd),
    Invite { guild: GuildId, code: Option<String>, secs: Option<u64>, error: Option<String> },
    Channel(ChannelForm),
    Settings(Box<Settings>),
    Member(MemberForm),
    Confirm { guild: GuildId, dissolve: bool },
}

#[derive(Debug, Clone)]
pub enum GMsg {
    OpenAdd,
    AddName(String),
    AddCode(String),
    PasteInvite,
    PastedInvite(Option<String>),
    Create,
    Join,
    Select(GuildId),
    Menu,
    Invite(GuildId),
    InviteFor(Option<u64>),
    Copy(String),
    NewChannel(GuildId, bool),
    EditChannel(GuildId, ChannelId),
    ChName(String),
    ChTopic(String),
    ChSave,
    ChDelete,
    Settings(GuildId, STab),
    Tab(STab),
    GName(String),
    GIconPick,
    GIconPicked(Option<PathBuf>),
    GSaveMeta,
    GAbout(String),
    NetMode(bool),
    NetRelay(EndpointId, bool),
    NetFallback(bool),
    NetSave,
    RoleSel(Option<RoleId>),
    RoleNew,
    RoleName(String),
    RoleColor(u32),
    RolePerm(u64, bool),
    RoleSave,
    RoleDelete(RoleId),
    RoleMove(RoleId, bool),
    Member(GuildId, EndpointId),
    MemberRole(RoleId, bool),
    Reason(String),
    Purge(bool),
    Ask(Option<bool>),
    Confirm,
    Unban(GuildId, EndpointId),
    RevokeInvite(GuildId, InviteId),
    Leave(GuildId, bool),
    ConfirmLeave,
    ToggleMembers,
    Edit(MsgId),
    /// Insere `@usuario ` no compositor.
    Mention(String),
    GIconMade(Result<Vec<u8>, String>),
}

/// Paleta de cores de cargos (estilo Discord, ajustada ao tema).
const COLORS: &[u32] = &[
    0, 0x5fd39a, 0x4fb6e8, 0x8b7cf6, 0xe879c6, 0xf0a84a, 0xff6f6f, 0xe8c15a, 0x2ec4b6, 0x9b91a6,
];

fn rgb(c: u32) -> Color {
    Color::from_rgb8((c >> 16) as u8, (c >> 8) as u8, c as u8)
}

fn hash_key(b: &[u8]) -> usize {
    b.len() ^ b.iter().take(64).fold(0usize, |a, x| a.wrapping_mul(31) + *x as usize)
}

fn err(e: anyhow::Error) -> String {
    format!("{e:#}")
}

// ------------------------------------------------------------------ estado

impl App {
    pub(crate) fn state(&self, g: &GuildId) -> Option<&Arc<GuildState>> {
        self.guilds.iter().find(|s| s.id == *g)
    }

    fn me(&self) -> Option<EndpointId> {
        self.node.as_ref().and_then(|n| n.user_id())
    }

    pub(crate) fn reload_guilds(&mut self) {
        let Some(n) = &self.node else { return };
        self.guilds = n.guilds();
        self.gunread.clear();
        for s in &self.guilds {
            self.gunread.insert(s.id, n.guild_unread(&s.id));
            if s.icon.is_empty() {
                self.icons.remove(&s.id);
            } else if self.icons.get(&s.id).is_none_or(|(k, _)| *k != hash_key(&s.icon)) {
                self.icons.insert(s.id, (hash_key(&s.icon), image::Handle::from_bytes(s.icon.clone())));
            }
            for m in s.members.values() {
                if !m.avatar.is_empty() && self.mavatars.get(&m.user).is_none_or(|(k, _)| *k != hash_key(&m.avatar)) {
                    self.mavatars.insert(m.user, (hash_key(&m.avatar), image::Handle::from_bytes(m.avatar.clone())));
                }
            }
        }
        // a guilda/canal aberto sumiu?
        if let Some(View::Channel(g, ch)) = self.view {
            let fix = match self.state(&g) {
                None => Some(None),
                Some(s) if !s.channels.iter().any(|c| c.id == ch && !c.voice) => Some(s.text_channels().next().map(|c| c.id)),
                _ => None,
            };
            match fix {
                Some(None) => {
                    self.view = Some(View::Friends(crate::Tab::Online));
                    self.guild_menu = false;
                }
                Some(Some(c)) => {
                    self.view = Some(View::Channel(g, c));
                    self.reload_gmessages();
                }
                None => {}
            }
        }
    }

    pub(crate) fn reload_gmessages(&mut self) {
        let (Some(n), Some(View::Channel(g, ch))) = (&self.node, self.view) else { return };
        let limit = self.msg_limit.max(crate::MSG_PAGE);
        let all = n.guild_messages(&g, &ch, limit);
        self.msg_more = all.len() >= limit;
        self.gmessages = all.into_iter().filter(|m| !m.deleted).collect();
        self.messages.clear();
        self.refresh_invites();
        let paths: Vec<String> = self
            .gmessages
            .iter()
            .filter(|m| m.file.as_ref().is_some_and(|f| is_image(&f.name)))
            .filter_map(|m| m.file_path.clone())
            .collect();
        self.media.retain(|k, _| paths.contains(k));
        for p in paths {
            if !self.media.contains_key(&p)
                && let Ok((w, h)) = ::image::image_dimensions(&p)
            {
                let s = (420.0 / w as f32).min(320.0 / h as f32).min(1.0);
                let h0 = self.media_handle(&p, w, h);
                self.media.insert(p.clone(), (h0, w as f32 * s, h as f32 * s));
            }
        }
    }

    /// Ao abrir um canal.
    pub(crate) fn opened_channel(&mut self, g: GuildId, ch: ChannelId) -> Task<Msg> {
        if let Some(n) = &self.node {
            n.mark_channel_read(&g, &ch);
            self.gunread.insert(g, n.guild_unread(&g));
        }
        self.last_channel.insert(g, ch);
        self.guild_menu = false;
        self.editing = None;
        self.composer.clear();
        self.reload_gmessages();
        Task::batch([operation::focus(COMPOSER), to_bottom()])
    }

    pub(crate) fn first_channel(&self, g: &GuildId) -> Option<ChannelId> {
        let s = self.state(g)?;
        self.last_channel
            .get(g)
            .filter(|c| s.channels.iter().any(|x| x.id == **c))
            .copied()
            .or_else(|| s.text_channels().next().map(|c| c.id))
    }

    /// Visões de teste (`CARILLON_START_VIEW=guild…`).
    pub(crate) fn guild_start_view(&mut self, v: &str) -> Option<Task<Msg>> {
        let g = self.guilds.first()?.id;
        let ch = self.first_channel(&g)?;
        let open = self.open_view(View::Channel(g, ch));
        match v {
            "guild" => {}
            "guild-mention" => {
                return Some(open.chain(Task::done(Msg::Composer("oi @".into()))));
            }
            "guild-menu" => self.guild_menu = true,
            // rola até o topo algumas vezes (teste de carregar mais mensagens)
            "guild-top" => {
                let mut t = open;
                for _ in 0..4 {
                    t = t
                        .chain(Task::future(tokio::time::sleep(std::time::Duration::from_millis(1500))).discard())
                        .chain(operation::snap_to(MSG_LOG, iced::widget::scrollable::RelativeOffset::END));
                }
                return Some(t);
            }
            "guild-emoji" => return Some(open.chain(Task::done(Msg::Composer("Bom dia :sun".into()))).chain(Task::done(Msg::Fun(crate::fun_ui::FMsg::Toggle(crate::fun_ui::Tab::Emoji))))),
            "guild-gif" => return Some(open.chain(Task::done(Msg::Fun(crate::fun_ui::FMsg::Toggle(crate::fun_ui::Tab::Gif))))),
            // manda CARILLON_TEST_SAY (\n = nova linha) e, se houver, CARILLON_TEST_GIF
            "guild-say" => {
                let say = std::env::var("CARILLON_TEST_SAY").unwrap_or_default().replace("\\n", "\n");
                let mut t = open.chain(Task::done(Msg::Composer(say))).chain(Task::done(Msg::Send));
                if let Ok(gif) = std::env::var("CARILLON_TEST_GIF") {
                    t = t.chain(Task::done(Msg::Fun(crate::fun_ui::FMsg::SendFile(gif.into()))));
                }
                return Some(t);
            }
            "guild-add" => self.modal = Some(Modal::Guild(GModal::Add(GuildAdd { name: String::new(), code: String::new(), error: None, joining: false }))),
            "guild-invite" => return Some(Task::batch([open, self.update_guild(GMsg::Invite(g))])),
            "guild-roles" => {
                let t = self.update_guild(GMsg::Settings(g, STab::Roles));
                let r = self.state(&g).and_then(|s| s.roles.first().map(|r| r.id));
                let t2 = self.update_guild(GMsg::RoleSel(r));
                return Some(Task::batch([open, t, t2]));
            }
            "guild-members" => return Some(Task::batch([open, self.update_guild(GMsg::Settings(g, STab::Members))])),
            "guild-network" => return Some(Task::batch([open, self.update_guild(GMsg::Settings(g, STab::Network))])),
            "guild-relay" => {
                // demo: liga o modo relay (dono = eu) e mostra o selo
                if let Some(n) = &self.node
                    && let Some(me) = n.user_id()
                {
                    let _ = n.set_guild_network(&g, &[me], true);
                    let _ = n.set_guild_about(&g, "Guilda de testes do Carillon: sinos, Rust e café.");
                }
            }
            "guild-audit" => return Some(Task::batch([open, self.update_guild(GMsg::Settings(g, STab::Audit))])),
            "guild-member" => {
                let me = self.me();
                let u = self.state(&g).and_then(|s| guild::sorted_members(s).into_iter().map(|m| m.user).find(|u| Some(*u) != me))?;
                return Some(Task::batch([open, self.update_guild(GMsg::Member(g, u))]));
            }
            _ if v.ends_with("-reply") || v.ends_with("-select") || v.ends_with("-menu") => {}
            _ => return None,
        }
        Some(open)
    }

    // ------------------------------------------------------------ eventos

    pub(crate) fn on_guild_event(&mut self, e: carillon_core::Event) -> Task<Msg> {
        use carillon_core::Event;
        match e {
            Event::Guild { id } => {
                self.reload_guilds();
                if matches!(self.view, Some(View::Channel(g, _)) if g == id) {
                    self.reload_gmessages();
                }
            }
            Event::GuildMessage { guild, channel, id, new } => {
                let viewing = self.view == Some(View::Channel(guild, channel));
                let me = self.me();
                if new
                    && let Some(n) = &self.node
                    && let Some(m) = n.guild_message(&id)
                    && Some(m.author) != me
                {
                    self.gtyping.retain(|(g, c, u), _| !(*g == guild && *c == channel && *u == m.author));
                    if viewing && self.focused {
                        n.mark_channel_read(&guild, &channel);
                    }
                    // menção: @usuario
                    if !(viewing && self.focused)
                        && let Some(s) = self.state(&guild)
                        && me.is_some_and(|me| s.mentions_user(&m.body, &me))
                    {
                        let ch = s.channels.iter().find(|c| c.id == channel).map(|c| c.name.clone()).unwrap_or_default();
                        crate::notify(&format!("{} em #{ch} ({})", s.name_of(&m.author), s.name), &m.body);
                    }
                }
                if let Some(n) = &self.node {
                    self.gunread.insert(guild, n.guild_unread(&guild));
                }
                if viewing {
                    self.reload_gmessages();
                    self.progress.remove(&id);
                    if new {
                        return to_bottom();
                    }
                }
            }
            Event::GuildTyping { guild, channel, user } => {
                self.gtyping.insert((guild, channel, user), Instant::now());
            }
            Event::Joined(Ok((g, name))) => {
                if matches!(self.modal, Some(Modal::Guild(GModal::Add(_)))) {
                    self.modal = None;
                }
                self.reload_guilds();
                self.toast(format!("Você entrou em {name}!"));
                if let Some(ch) = self.first_channel(&g) {
                    return self.open_view(View::Channel(g, ch));
                }
            }
            Event::Joined(Err(e)) => match &mut self.modal {
                Some(Modal::Guild(GModal::Add(a))) => {
                    a.joining = false;
                    a.error = Some(e);
                }
                _ => self.toast(format!("Não deu para entrar: {e}")),
            },
            Event::GuildGone { reason, .. } => {
                self.reload_guilds();
                if !reason.is_empty() {
                    self.alert(reason);
                }
            }
            _ => {}
        }
        Task::none()
    }

    // ------------------------------------------------------------ update

    pub(crate) fn update_guild(&mut self, m: GMsg) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        match m {
            GMsg::OpenAdd => {
                self.modal = Some(Modal::Guild(GModal::Add(GuildAdd {
                    name: format!("Guilda de {}", self.me_nick),
                    code: String::new(),
                    error: None,
                    joining: false,
                })));
                return operation::focus(GUILD_INPUT);
            }
            GMsg::AddName(s) => {
                if let Some(Modal::Guild(GModal::Add(a))) = &mut self.modal {
                    a.name = s.chars().take(64).collect();
                    a.error = None;
                }
            }
            GMsg::AddCode(s) => {
                if let Some(Modal::Guild(GModal::Add(a))) = &mut self.modal {
                    a.code = s;
                    a.error = None;
                }
            }
            GMsg::PasteInvite => return iced::clipboard::read().map(|s| Msg::G(GMsg::PastedInvite(s))),
            GMsg::PastedInvite(s) => {
                if let (Some(s), Some(Modal::Guild(GModal::Add(a)))) = (s, &mut self.modal) {
                    a.code = s.trim().to_string();
                }
            }
            GMsg::Create => {
                let Some(Modal::Guild(GModal::Add(a))) = &mut self.modal else { return Task::none() };
                match n.create_guild(&a.name) {
                    Ok(g) => {
                        self.modal = None;
                        self.reload_guilds();
                        self.toast("Guilda fundada! Chame o pessoal com \"Convidar pessoas\".");
                        if let Some(ch) = self.first_channel(&g) {
                            return self.open_view(View::Channel(g, ch));
                        }
                    }
                    Err(e) => a.error = Some(err(e)),
                }
            }
            GMsg::Join => {
                let Some(Modal::Guild(GModal::Add(a))) = &mut self.modal else { return Task::none() };
                match n.join_guild(&a.code) {
                    Ok(_) => a.joining = true,
                    Err(e) => a.error = Some(err(e)),
                }
            }
            GMsg::Select(g) => {
                if let Some(ch) = self.first_channel(&g) {
                    return self.open_view(View::Channel(g, ch));
                }
            }
            GMsg::Menu => self.guild_menu = !self.guild_menu,
            GMsg::Invite(g) => {
                self.guild_menu = false;
                let secs = Some(7 * 86400);
                let (code, error) = match n.create_invite(&g, secs.map(std::time::Duration::from_secs)) {
                    Ok(c) => (Some(c), None),
                    Err(e) => (None, Some(err(e))),
                };
                self.modal = Some(Modal::Guild(GModal::Invite { guild: g, code, secs, error }));
            }
            GMsg::InviteFor(new_secs) => {
                if let Some(Modal::Guild(GModal::Invite { guild, code, secs, error })) = &mut self.modal {
                    // o anterior fica valendo até expirar; dá para revogar nas configurações
                    match n.create_invite(guild, new_secs.map(std::time::Duration::from_secs)) {
                        Ok(c) => {
                            *code = Some(c);
                            *secs = new_secs;
                            *error = None;
                        }
                        Err(e) => *error = Some(err(e)),
                    }
                }
            }
            GMsg::Copy(s) => {
                self.toast("Copiado!");
                return iced::clipboard::write(s);
            }
            GMsg::NewChannel(g, voice) => {
                self.guild_menu = false;
                self.modal = Some(Modal::Guild(GModal::Channel(ChannelForm {
                    guild: g,
                    id: None,
                    name: String::new(),
                    topic: String::new(),
                    voice,
                    error: None,
                })));
                return operation::focus(GUILD_INPUT);
            }
            GMsg::EditChannel(g, id) => {
                if let Some(c) = self.state(&g).and_then(|s| s.channels.iter().find(|c| c.id == id)) {
                    self.modal = Some(Modal::Guild(GModal::Channel(ChannelForm {
                        guild: g,
                        id: Some(id),
                        name: c.name.clone(),
                        topic: c.topic.clone(),
                        voice: c.voice,
                        error: None,
                    })));
                }
            }
            GMsg::ChName(s) => {
                if let Some(Modal::Guild(GModal::Channel(f))) = &mut self.modal {
                    f.name = s.chars().take(48).collect();
                }
            }
            GMsg::ChTopic(s) => {
                if let Some(Modal::Guild(GModal::Channel(f))) = &mut self.modal {
                    f.topic = s.chars().take(256).collect();
                }
            }
            GMsg::ChSave => {
                let Some(Modal::Guild(GModal::Channel(f))) = &mut self.modal else { return Task::none() };
                match n.upsert_channel(&f.guild, f.id, &f.name, &f.topic, f.voice) {
                    Ok(id) => {
                        let (g, voice, new) = (f.guild, f.voice, f.id.is_none());
                        self.modal = None;
                        self.reload_guilds();
                        if new && !voice {
                            return self.open_view(View::Channel(g, id));
                        }
                    }
                    Err(e) => f.error = Some(err(e)),
                }
            }
            GMsg::ChDelete => {
                let Some(Modal::Guild(GModal::Channel(f))) = &mut self.modal else { return Task::none() };
                if let Some(id) = f.id {
                    match n.delete_channel(&f.guild, &id) {
                        Ok(()) => {
                            self.modal = None;
                            self.reload_guilds();
                        }
                        Err(e) => f.error = Some(err(e)),
                    }
                }
            }
            GMsg::Settings(g, tab) => {
                self.guild_menu = false;
                if let Some(s) = self.state(&g) {
                    let icon_handle = (!s.icon.is_empty()).then(|| image::Handle::from_bytes(s.icon.clone()));
                    self.modal = Some(Modal::Guild(GModal::Settings(Box::new(Settings {
                        guild: g,
                        tab,
                        name: s.name.clone(),
                        about: s.about.clone(),
                        relays: s.relays.clone(),
                        fallback: s.relay_fallback,
                        icon: None,
                        icon_handle,
                        role: None,
                        msg: None,
                    }))));
                }
            }
            GMsg::Tab(t) => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal {
                    s.tab = t;
                    s.msg = None;
                }
            }
            GMsg::GName(v) => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal {
                    s.name = v.chars().take(64).collect();
                }
            }
            GMsg::GIconPick => {
                return Task::future(async {
                    rfd::AsyncFileDialog::new()
                        .set_title("Ícone da guilda")
                        .add_filter("Imagens", &["png", "jpg", "jpeg", "webp", "gif", "bmp"])
                        .pick_file()
                        .await
                        .map(|f| f.path().to_path_buf())
                })
                .map(|p| Msg::G(GMsg::GIconPicked(p)));
            }
            GMsg::GIconPicked(p) => {
                if let Some(p) = p {
                    return Task::future(async move {
                        let r = tokio::task::spawn_blocking(move || carillon_core::make_avatar(&p).map_err(|e| format!("{e:#}"))).await;
                        Msg::G(GMsg::GIconMade(r.unwrap_or_else(|e| Err(e.to_string()))))
                    });
                }
            }
            GMsg::GIconMade(r) => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal {
                    match r {
                        Ok(b) => {
                            s.icon_handle = Some(image::Handle::from_bytes(b.clone()));
                            s.icon = Some(b);
                        }
                        Err(e) => s.msg = Some(Err(e)),
                    }
                }
            }
            GMsg::GSaveMeta => {
                let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal else { return Task::none() };
                let about_changed = self.guilds.iter().find(|x| x.id == s.guild).is_some_and(|x| x.about != s.about);
                let mut r = n.set_guild_meta(&s.guild, &s.name, s.icon.take());
                if r.is_ok() && about_changed {
                    r = n.set_guild_about(&s.guild, &s.about);
                }
                s.msg = Some(r.map(|_| "Salvo.".into()).map_err(err));
            }
            GMsg::GAbout(v) => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal {
                    s.about = v.chars().take(300).collect();
                }
            }
            GMsg::NetMode(on) => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal {
                    s.relays.clear();
                    if on && let Some(me) = n.user_id() {
                        s.relays.push(me);
                    }
                    s.msg = None;
                }
            }
            GMsg::NetRelay(u, on) => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal {
                    s.relays.retain(|x| *x != u);
                    if on && s.relays.len() < 8 {
                        s.relays.push(u);
                    }
                    s.msg = None;
                }
            }
            GMsg::NetFallback(v) => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal {
                    s.fallback = v;
                    s.msg = None;
                }
            }
            GMsg::NetSave => {
                let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal else { return Task::none() };
                s.msg = Some(
                    n.set_guild_network(&s.guild, &s.relays, s.fallback)
                        .map(|_| if s.relays.is_empty() { "Salvo: a guilda voltou ao P2P direto.".into() } else { "Salvo: agora tudo passa pelos relays. Todos os membros veem essa configuração.".into() })
                        .map_err(err),
                );
            }
            GMsg::RoleSel(id) => {
                let form = id.and_then(|id| {
                    let Some(Modal::Guild(GModal::Settings(s))) = &self.modal else { return None };
                    let st = self.state(&s.guild)?;
                    let r = st.role(&id)?;
                    Some(RoleForm { id: Some(r.id), name: r.name.clone(), color: r.color, perms: r.perms })
                });
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal {
                    s.role = form;
                    s.msg = None;
                }
            }
            GMsg::RoleNew => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal {
                    s.role = Some(RoleForm { id: None, name: "novo cargo".into(), color: 0x4fb6e8, perms: perm::EVERYONE_DEFAULT });
                    s.msg = None;
                }
            }
            GMsg::RoleName(v) => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal
                    && let Some(r) = &mut s.role
                {
                    r.name = v.chars().take(32).collect();
                }
            }
            GMsg::RoleColor(c) => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal
                    && let Some(r) = &mut s.role
                {
                    r.color = c;
                }
            }
            GMsg::RolePerm(bit, on) => {
                if let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal
                    && let Some(r) = &mut s.role
                {
                    if on {
                        r.perms |= bit;
                    } else {
                        r.perms &= !bit;
                    }
                }
            }
            GMsg::RoleSave => {
                let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal else { return Task::none() };
                let Some(r) = s.role.clone() else { return Task::none() };
                match n.upsert_role(&s.guild, r.id, &r.name, r.color, r.perms) {
                    Ok(id) => {
                        s.role = Some(RoleForm { id: Some(id), ..r });
                        s.msg = Some(Ok("Cargo salvo.".into()));
                    }
                    Err(e) => s.msg = Some(Err(err(e))),
                }
            }
            GMsg::RoleDelete(id) => {
                let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal else { return Task::none() };
                match n.delete_role(&s.guild, &id) {
                    Ok(()) => {
                        s.role = None;
                        s.msg = Some(Ok("Cargo apagado.".into()));
                    }
                    Err(e) => s.msg = Some(Err(err(e))),
                }
            }
            GMsg::RoleMove(id, up) => {
                let Some(Modal::Guild(GModal::Settings(s))) = &mut self.modal else { return Task::none() };
                if let Err(e) = n.move_role(&s.guild, &id, up) {
                    s.msg = Some(Err(err(e)));
                }
            }
            GMsg::Member(g, u) => {
                self.modal = Some(Modal::Guild(GModal::Member(MemberForm {
                    guild: g,
                    user: u,
                    reason: String::new(),
                    purge: false,
                    confirm: None,
                    error: None,
                })));
            }
            GMsg::MemberRole(role, on) => {
                let Some(Modal::Guild(GModal::Member(f))) = &mut self.modal else { return Task::none() };
                let Some(s) = n.guild(&f.guild) else { return Task::none() };
                let Some(m) = s.members.get(&f.user) else { return Task::none() };
                let mut roles = m.roles.clone();
                roles.retain(|r| *r != role);
                if on {
                    roles.push(role);
                }
                f.error = n.set_member_roles(&f.guild, &f.user, roles).err().map(err);
            }
            GMsg::Reason(v) => {
                if let Some(Modal::Guild(GModal::Member(f))) = &mut self.modal {
                    f.reason = v.chars().take(200).collect();
                }
            }
            GMsg::Purge(v) => {
                if let Some(Modal::Guild(GModal::Member(f))) = &mut self.modal {
                    f.purge = v;
                }
            }
            GMsg::Ask(c) => {
                if let Some(Modal::Guild(GModal::Member(f))) = &mut self.modal {
                    f.confirm = c;
                    f.error = None;
                }
            }
            GMsg::Confirm => {
                let Some(Modal::Guild(GModal::Member(f))) = &mut self.modal else { return Task::none() };
                let nick = self.guilds.iter().find(|s| s.id == f.guild).map(|s| s.name_of(&f.user)).unwrap_or_default();
                let res = match f.confirm {
                    Some(true) => n.ban(&f.guild, &f.user, &f.reason, f.purge).map(|_| format!("{nick} foi banido.")),
                    Some(false) => n.kick(&f.guild, &f.user, &f.reason).map(|_| format!("{nick} foi expulso.")),
                    None => return Task::none(),
                };
                match res {
                    Ok(t) => {
                        self.modal = None;
                        self.toast(t);
                    }
                    Err(e) => f.error = Some(err(e)),
                }
            }
            GMsg::Unban(g, u) => {
                if let Err(e) = n.unban(&g, &u) {
                    self.toast(err(e));
                }
            }
            GMsg::RevokeInvite(g, id) => {
                if let Err(e) = n.revoke_invite(&g, &id) {
                    self.toast(err(e));
                }
            }
            GMsg::Leave(g, dissolve) => {
                self.guild_menu = false;
                self.modal = Some(Modal::Guild(GModal::Confirm { guild: g, dissolve }));
            }
            GMsg::ConfirmLeave => {
                let Some(Modal::Guild(GModal::Confirm { guild, dissolve })) = &self.modal else { return Task::none() };
                let (g, d) = (*guild, *dissolve);
                let name = self.state(&g).map(|s| s.name.clone()).unwrap_or_default();
                let res = if d { n.dissolve_guild(&g) } else { n.leave_guild(&g) };
                self.modal = None;
                match res {
                    Ok(()) => {
                        self.toast(if d { format!("{name} foi dissolvida.") } else { format!("Você saiu de {name}.") });
                        self.reload_guilds();
                    }
                    Err(e) => self.toast(err(e)),
                }
            }
            GMsg::ToggleMembers => self.hide_members = !self.hide_members,
            GMsg::Mention(h) => {
                if matches!(self.modal, Some(Modal::Guild(GModal::Member(_)))) {
                    self.modal = None;
                }
                // completa o "@pedaço" que estiver no fim, ou acrescenta
                let cut = self.composer.rfind('@').filter(|i| !self.composer[*i..].contains(char::is_whitespace));
                if let Some(i) = cut {
                    self.composer.truncate(i);
                } else if !self.composer.is_empty() && !self.composer.ends_with(' ') {
                    self.composer.push(' ');
                }
                self.composer.push_str(&format!("@{h} "));
                return Task::batch([operation::focus(COMPOSER), operation::move_cursor_to_end(COMPOSER)]);
            }
            GMsg::Edit(id) => {
                if let Some(m) = self.gmessages.iter().find(|m| m.id == id) {
                    self.editing = Some(id);
                    self.composer = m.body.clone();
                    return operation::focus(COMPOSER);
                }
            }
        }
        Task::none()
    }

    // ------------------------------------------------------------ view: barra

    pub(crate) fn rail_guilds(&self) -> Column<'_, Msg> {
        let mut col = Column::new().spacing(10).align_x(Alignment::Center);
        let current = match self.view {
            Some(View::Channel(g, _)) => Some(g),
            _ => None,
        };
        for s in &self.guilds {
            let active = current == Some(s.id);
            let unread: u32 = self.gunread.get(&s.id).map(|m| m.values().sum()).unwrap_or(0);
            let face: Element<_> = match self.icons.get(&s.id) {
                Some((_, h)) => image(h.clone()).width(48).height(48).border_radius(if active { 16.0 } else { 24.0 }).into(),
                None => {
                    let initials: String = s
                        .name
                        .split_whitespace()
                        .filter_map(|w| w.chars().next())
                        .take(3)
                        .collect::<String>()
                        .to_uppercase();
                    center(text(initials).size(16).font(SEMIBOLD).color(if active { ACCENT_INK } else { TEXT })).into()
                }
            };
            let btn = button(container(face).width(48).height(48).center(48))
                .padding(0)
                .style(btn_rail(active))
                .on_press(Msg::G(GMsg::Select(s.id)));
            let dot: Element<_> = if unread > 0 && !active {
                container(container(space()).width(10).height(10).style(dot(TEXT, RAIL)))
                    .width(54)
                    .height(54)
                    .align_x(alignment::Horizontal::Right)
                    .align_y(alignment::Vertical::Bottom)
                    .into()
            } else {
                space().into()
            };
            let tip = container(
                column![
                    text(s.name.clone()).size(13).font(SEMIBOLD),
                    text(format!("{} membros", s.members.len())).size(12).color(MUTED),
                ]
                .spacing(1),
            )
            .padding([6, 10])
            .style(toast);
            col = col.push(tooltip(stack![btn, dot], tip, tooltip::Position::Right));
        }
        col
    }

    // ------------------------------------------------------------ view: lateral

    pub(crate) fn guild_sidebar(&self, g: GuildId, ch: ChannelId) -> (Element<'_, Msg>, Element<'_, Msg>) {
        let Some(s) = self.state(&g) else { return (space().into(), space().into()) };
        let me = self.me();
        let p = me.map(|u| s.perms(&u)).unwrap_or(0);
        let header = button(
            row![
                text(s.name.clone()).size(15).font(SEMIBOLD).wrapping(text::Wrapping::None).width(Length::Fill),
                icon(if self.guild_menu { &ICONS.x } else { &ICONS.chevron_down }, 16.0, MUTED),
            ]
            .align_y(Alignment::Center),
        )
        .width(Length::Fill)
        .padding([14, 16])
        .style(btn_item(self.guild_menu))
        .on_press(Msg::G(GMsg::Menu));
        let header = container(header).padding([8, 8]);

        let mut list = Column::new().spacing(1).padding([4, 8]);
        if self.guild_menu {
            let item = |ic: &iced::widget::svg::Handle, label: &'static str, color: Color, msg: GMsg| {
                button(row![icon(ic, 16.0, color), text(label).size(14).font(MEDIUM).color(color)].spacing(10).align_y(Alignment::Center))
                    .width(Length::Fill)
                    .padding([8, 10])
                    .style(btn_ghost)
                    .on_press(Msg::G(msg))
            };
            let mut menu = Column::new().spacing(1);
            if p & perm::CREATE_INVITE != 0 {
                menu = menu.push(item(&ICONS.user_plus, "Convidar pessoas", ACCENT2, GMsg::Invite(g)));
            }
            if p & (perm::MANAGE_SERVER | perm::MANAGE_ROLES | perm::KICK | perm::BAN) != 0 || p & perm::ADMIN != 0 {
                menu = menu.push(item(&ICONS.settings, "Configurações da guilda", TEXT, GMsg::Settings(g, STab::Overview)));
            } else {
                menu = menu.push(item(&ICONS.users, "Membros e cargos", TEXT, GMsg::Settings(g, STab::Members)));
            }
            if p & perm::MANAGE_CHANNELS != 0 {
                menu = menu.push(item(&ICONS.hash, "Criar canal", TEXT, GMsg::NewChannel(g, false)));
            }
            menu = menu.push(item(&ICONS.scroll, "Registro de auditoria", TEXT, GMsg::Settings(g, STab::Audit)));
            if me.is_some_and(|u| s.is_owner(&u)) {
                menu = menu.push(item(&ICONS.trash, "Dissolver guilda", BAD, GMsg::Leave(g, true)));
            } else {
                menu = menu.push(item(&ICONS.log_out, "Sair da guilda", BAD, GMsg::Leave(g, false)));
            }
            list = list.push(container(menu).padding(6).style(card));
            list = list.push(space().height(8));
        }

        let unread = self.gunread.get(&g);
        let section = |label: &'static str, voice: bool| {
            let mut r = row![text(label).size(11).font(SEMIBOLD).color(FAINT).width(Length::Fill)].align_y(Alignment::Center);
            if p & perm::MANAGE_CHANNELS != 0 {
                r = r.push(
                    tooltip(
                        button(icon(&ICONS.plus, 14.0, MUTED)).padding(3).style(btn_ghost).on_press(Msg::G(GMsg::NewChannel(g, voice))),
                        container(text("Criar canal").size(12)).padding([4, 8]).style(toast),
                        tooltip::Position::Top,
                    ),
                );
            }
            container(r).padding(iced::Padding { top: 14.0, bottom: 4.0, left: 8.0, right: 4.0 })
        };
        list = list.push(section("CANAIS DE TEXTO", false));
        for c in s.text_channels() {
            let active = c.id == ch && matches!(self.view, Some(View::Channel(..)));
            let n = unread.and_then(|u| u.get(&c.id)).copied().unwrap_or(0);
            let mut r = row![
                icon(&ICONS.hash, 17.0, if active || n > 0 { TEXT } else { FAINT }),
                text(c.name.clone())
                    .size(15)
                    .font(if n > 0 { SEMIBOLD } else { MEDIUM })
                    .color(if active || n > 0 { TEXT } else { MUTED })
                    .wrapping(text::Wrapping::None)
                    .width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if n > 0 && !active {
                r = r.push(container(text(n.min(99).to_string()).size(11).font(BOLD)).padding([1, 7]).style(badge(BAD)));
            }
            if active && p & perm::MANAGE_CHANNELS != 0 {
                r = r.push(
                    button(icon(&ICONS.settings, 14.0, MUTED)).padding(2).style(btn_ghost).on_press(Msg::G(GMsg::EditChannel(g, c.id))),
                );
            }
            list = list.push(button(r).width(Length::Fill).padding([7, 8]).style(btn_item(active)).on_press(Msg::Open(View::Channel(g, c.id))));
        }
        list = list.push(section("CANAIS DE VOZ", true));
        let in_voice = self.node.as_ref().map(|n| n.voice_channels(&g)).unwrap_or_default();
        let my_room = self.node.as_ref().and_then(|n| n.voice_state().room);
        for c in s.channels.iter().filter(|c| c.voice) {
            let here = my_room == Some(carillon_core::Room::Channel(g, c.id));
            let mut r = row![
                icon(&ICONS.volume, 17.0, if here { GOOD } else { FAINT }),
                text(c.name.clone())
                    .size(15)
                    .font(MEDIUM)
                    .color(if here { TEXT } else { MUTED })
                    .wrapping(text::Wrapping::None)
                    .width(Length::Fill),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if p & perm::MANAGE_CHANNELS != 0 {
                r = r.push(button(icon(&ICONS.settings, 14.0, FAINT)).padding(2).style(btn_ghost).on_press(Msg::G(GMsg::EditChannel(g, c.id))));
            }
            let can = p & perm::CONNECT != 0;
            list = list.push(
                button(r)
                    .width(Length::Fill)
                    .padding([7, 8])
                    .style(btn_item(here))
                    .on_press_maybe(can.then_some(Msg::V(crate::voice_ui::VMsg::Join(carillon_core::Room::Channel(g, c.id))))),
            );
            if let Some(people) = in_voice.get(&c.id)
                && !people.is_empty()
            {
                list = list.push(self.voice_people_owned(people.clone()));
            }
        }
        (header.into(), scrollable(list).style(scroll).height(Length::Fill).into())
    }

    // ------------------------------------------------------------ view: canal

    pub(crate) fn channel_view(&self, g: GuildId, ch: ChannelId) -> Element<'_, Msg> {
        let Some(s) = self.state(&g) else { return space().into() };
        let Some(c) = s.channels.iter().find(|c| c.id == ch) else { return space().into() };
        let me = self.me();
        let p = me.map(|u| s.perms(&u)).unwrap_or(0);
        let mut head = row![icon(&ICONS.hash, 22.0, FAINT), text(c.name.clone()).size(16).font(SEMIBOLD)]
            .spacing(8)
            .align_y(Alignment::Center);
        if !c.topic.is_empty() {
            head = head
                .push(container(space()).width(1).height(20).style(bg(LINE2)))
                .push(text(c.topic.clone()).size(13).color(MUTED).wrapping(text::Wrapping::None));
        }
        head = head.push(space::horizontal());
        if let Some(b) = self.relay_badge(s) {
            head = head.push(b);
        }
        if p & perm::CREATE_INVITE != 0 {
            head = head.push(tooltip(
                button(icon(&ICONS.user_plus, 19.0, MUTED)).padding(8).style(btn_ghost).on_press(Msg::G(GMsg::Invite(g))),
                container(text("Convidar pessoas").size(12)).padding([5, 9]).style(toast),
                tooltip::Position::Bottom,
            ));
        }
        head = head.push(tooltip(
            button(icon(&ICONS.users, 19.0, if self.hide_members { FAINT } else { TEXT }))
                .padding(8)
                .style(btn_ghost)
                .on_press(Msg::G(GMsg::ToggleMembers)),
            container(text(if self.hide_members { "Mostrar membros" } else { "Esconder membros" }).size(12)).padding([5, 9]).style(toast),
            tooltip::Position::Bottom,
        ));
        let header = container(head.spacing(10)).padding([10, 18]).style(header_bar);

        let mut col = Column::new();
        col = col.push(
            container(
                column![
                    container(icon(&ICONS.hash, 40.0, TEXT)).padding(14).style(panel(CARD2, 40.0)),
                    text(format!("Bem-vindo a #{}!", c.name)).size(26).font(BOLD),
                    text(format!(
                        "Este é o começo do canal #{} de {}. Cada membro guarda uma cópia e repassa para os outros: não existe servidor.",
                        c.name, s.name
                    ))
                    .size(14)
                    .color(MUTED),
                ]
                .spacing(8),
            )
            .padding(iced::Padding { top: 28.0, bottom: 18.0, left: 20.0, right: 20.0 }),
        );
        let mut prev: Option<&GuildMsg> = None;
        for m in &self.gmessages {
            let grouped = prev.is_some_and(|p| p.author == m.author && m.ts - p.ts < 5 * 60 * 1000 && m.reply.is_none());
            col = col.push(self.gmessage_view(s, m, grouped, p));
            prev = Some(m);
        }
        let log = scrollable(container(col).padding(iced::Padding { top: 8.0, bottom: 18.0, left: 0.0, right: 0.0 }))
            .id(MSG_LOG)
            .anchor_bottom()
            .on_scroll(Msg::LogScrolled)
            .style(scroll)
            .height(Length::Fill);

        // digitando
        let typers: Vec<String> = self
            .gtyping
            .keys()
            .filter(|(gg, cc, _)| *gg == g && *cc == ch)
            .map(|(_, _, u)| s.name_of(u))
            .collect();
        let typing: Element<_> = match typers.len() {
            0 => text(" ").size(12).into(),
            1 => text(format!("{} está digitando…", typers[0])).size(12).color(MUTED).into(),
            _ => text(format!("{} estão digitando…", typers.join(", "))).size(12).color(MUTED).into(),
        };
        let can_send = p & perm::SEND != 0;
        let placeholder = if self.editing.is_some() {
            "Editando mensagem (Enter salva, Esc cancela)".to_string()
        } else if can_send {
            format!("Conversar em #{}", c.name)
        } else {
            "Você não tem permissão para escrever aqui".to_string()
        };
        let composer = self.composer_box(placeholder, can_send);
        let sugg = if self.editing.is_none() { self.mention_suggestions(s) } else { vec![] };
        let composer: Element<_> = if sugg.is_empty() {
            composer
        } else {
            let mut list = column![text("MEMBROS").size(11).font(SEMIBOLD).color(FAINT)].spacing(2);
            for (h, nick, u) in sugg {
                let av = if Some(u) == me { self.me_avatar.as_ref() } else { self.mavatars.get(&u).map(|a| &a.1) };
                list = list.push(
                    button(
                        row![
                            avatar(av, nick, &u, 24.0),
                            text(nick.to_string()).size(14).font(MEDIUM).color(s.color(&u).map(rgb).unwrap_or(TEXT)),
                            text(format!("@{h}")).size(13).color(FAINT),
                        ]
                        .spacing(10)
                        .align_y(Alignment::Center),
                    )
                    .width(Length::Fill)
                    .padding([5, 8])
                    .style(btn_item(false))
                    .on_press(Msg::G(GMsg::Mention(h.to_string()))),
                );
            }
            column![container(list).padding(8).width(Length::Fill).style(card), composer].spacing(6).into()
        };

        let chat = column![
            log,
            container(column![composer, container(typing).padding([3, 6])].spacing(2)).padding(iced::Padding {
                top: 0.0,
                bottom: 6.0,
                left: 18.0,
                right: 18.0
            })
        ]
        .width(Length::Fill);
        let body: Element<_> = if self.hide_members { chat.into() } else { row![chat, self.members_panel(s)].into() };
        column![header, body].into()
    }

    fn gmessage_view<'a>(&'a self, s: &'a GuildState, m: &'a GuildMsg, grouped: bool, perms: u64) -> Element<'a, Msg> {
        let me = self.me();
        let mine = Some(m.author) == me;
        let nick = s.name_of(&m.author);
        let color = s.color(&m.author).map(rgb).unwrap_or(if mine { ACCENT2 } else { TEXT });
        let av = if mine { self.me_avatar.as_ref() } else { self.mavatars.get(&m.author).map(|a| &a.1) };
        let hovered = self.hovered == Some(m.id);
        let mention = !mine && me.is_some_and(|me| s.mentions_user(&m.body, &me));

        let mut body = Column::new().spacing(6);
        if let Some(r) = &m.reply {
            let c = self.gmessages.iter().find(|x| x.id == *r).and_then(|o| s.color(&o.author)).map(rgb).unwrap_or(TEXT);
            body = body.push(self.reply_quote(r, c));
        }
        if !m.body.is_empty() {
            let stripped = crate::msg_ui::without_invites(&m.body);
            let shown = match (self.selectable_body(&m.id), &stripped) {
                (Some(sel), _) => Some(sel),
                (None, Some(t)) if t.is_empty() => None,
                (None, Some(t)) => Some(self.body_text(s, t)),
                (None, None) => Some(self.body_text(s, &m.body)),
            };
            let mut line = row![].spacing(6).align_y(Alignment::End);
            if let Some(shown) = shown {
                line = line.push(shown);
            }
            if m.edited > 0 {
                line = line.push(text("(editado)").size(11).color(FAINT));
            }
            body = body.push(line);
            if let Some(cards) = self.invite_cards(&m.body) {
                body = body.push(cards);
            }
        }
        if let Some(file) = &m.file {
            let available = !self.guild_file_peers_offline(s, m);
            body = body.push(self.file_box(m.id, m.file_path.as_ref(), mine, available, file));
        }

        let line: Element<_> = if grouped {
            row![
                container(if hovered { text(ui::fmt_clock(m.ts)).size(11).color(FAINT) } else { text("").size(11) })
                    .width(56)
                    .align_x(alignment::Horizontal::Center)
                    .padding(iced::Padding { top: 4.0, ..Default::default() }),
                container(body).width(Length::Fill),
            ]
            .into()
        } else {
            let mut name = row![
                button(text(nick.clone()).size(15).font(SEMIBOLD).color(color))
                    .padding(0)
                    .style(|_, _| button::Style::default())
                    .on_press(Msg::G(GMsg::Member(s.id, m.author))),
            ]
            .spacing(8)
            .align_y(Alignment::Center);
            if s.is_owner(&m.author) {
                name = name.push(icon(&ICONS.crown, 13.0, ACCENT));
            }
            name = name.push(text(ui::fmt_time(m.ts)).size(12).color(FAINT));
            row![
                container(
                    button(avatar(av, &nick, &m.author, 40.0))
                        .padding(0)
                        .style(|_, _| button::Style::default())
                        .on_press(Msg::G(GMsg::Member(s.id, m.author)))
                )
                .width(56)
                .align_x(alignment::Horizontal::Center),
                column![name, body].spacing(3).width(Length::Fill),
            ]
            .into()
        };

        let mut actions = row![].spacing(2);
        if hovered {
            for a in self.extra_actions(m.id, !m.body.is_empty()) {
                actions = actions.push(a);
            }
            if !m.body.is_empty() {
                actions = actions.push(button(icon(&ICONS.copy, 15.0, MUTED)).padding(6).style(btn_ghost).on_press(Msg::CopyText(m.body.clone())));
            }
            if mine && !m.body.is_empty() {
                actions = actions.push(button(icon(&ICONS.pencil, 15.0, MUTED)).padding(6).style(btn_ghost).on_press(Msg::G(GMsg::Edit(m.id))));
            }
            if mine || perms & perm::MANAGE_MESSAGES != 0 {
                let tip = if mine { "Apagar" } else { "Apagar (moderação)" };
                actions = actions.push(tooltip(
                    button(icon(&ICONS.trash, 15.0, BAD)).padding(6).style(btn_ghost).on_press(Msg::Delete(m.id)),
                    container(text(tip).size(12)).padding([4, 8]).style(toast),
                    tooltip::Position::Top,
                ));
            }
        }
        let actions = container(actions).style(move |_| container::Style {
            background: hovered.then(|| CARD2.into()),
            border: iced::Border { radius: 8.0.into(), width: if hovered { 1.0 } else { 0.0 }, color: LINE2 },
            ..Default::default()
        });
        let content = container(row![line, container(actions).padding([0, 6])].align_y(Alignment::Start))
            .padding(iced::Padding { top: if grouped { 2.0 } else { 12.0 }, bottom: 2.0, left: 6.0, right: 12.0 })
            .width(Length::Fill)
            .style(move |t| {
                if mention {
                    container::Style {
                        background: Some(Color { a: 0.08, ..ACCENT }.into()),
                        border: iced::Border { width: 0.0, ..Default::default() },
                        ..Default::default()
                    }
                } else {
                    msg_hover(hovered)(t)
                }
            });
        mouse_area(content)
            .on_enter(Msg::Hover(Some(m.id)))
            .on_exit(Msg::Unhover(m.id))
            .on_right_press(Msg::X(crate::msg_ui::XMsg::Menu(Some(m.id))))
            .into()
    }

    /// Texto da mensagem com as menções destacadas (mostra o apelido; clicável).
    fn body_text<'a>(&'a self, s: &'a GuildState, body: &str) -> Element<'a, Msg> {
        let ms = s.mentions(body);
        if ms.is_empty() {
            return text(body.to_string()).size(15).color(TEXT).line_height(1.4).wrapping(text::Wrapping::WordOrGlyph).into();
        }
        let me = self.me();
        let mut spans = Vec::new();
        let mut last = 0;
        for (a, b, u) in ms {
            if a > last {
                spans.push(span(body[last..a].to_string()));
            }
            let name = format!("@{}", s.name_of(&u));
            let bg = if Some(u) == me { Color { a: 0.35, ..ACCENT } } else { Color { a: 0.18, ..ACCENT } };
            spans.push(
                span(name)
                    .color(ACCENT2)
                    .font(SEMIBOLD)
                    .background(bg)
                    .border(iced::border::rounded(4))
                    .padding([0, 2])
                    .link(u),
            );
            last = b;
        }
        if last < body.len() {
            spans.push(span(body[last..].to_string()));
        }
        let g = s.id;
        rich_text(spans)
            .size(15)
            .color(TEXT)
            .line_height(1.4)
            .wrapping(text::Wrapping::WordOrGlyph)
            .on_link_click(move |u: EndpointId| Msg::G(GMsg::Member(g, u)))
            .into()
    }

    /// Sugestões ao digitar `@`: (usuário, apelido) que combinam.
    fn mention_suggestions<'a>(&'a self, s: &'a GuildState) -> Vec<(&'a str, &'a str, EndpointId)> {
        let Some(i) = self.composer.rfind('@') else { return vec![] };
        let q = &self.composer[i + 1..];
        if q.contains(char::is_whitespace) || self.composer[..i].chars().next_back().is_some_and(|c| c.is_alphanumeric()) {
            return vec![];
        }
        let q = guild::slug(q);
        let q = if q == "membro" && !self.composer[i + 1..].contains("membro") { String::new() } else { q };
        let mut v: Vec<(&str, &str, EndpointId)> = guild::sorted_members(s)
            .into_iter()
            .filter_map(|m| s.handle_of(&m.user).map(|h| (h, m.nick.as_str(), m.user)))
            .filter(|(h, n, _)| q.is_empty() || h.starts_with(&q) || guild::slug(n).starts_with(&q))
            .collect();
        v.truncate(6);
        v
    }

    /// Ninguém (além de mim) que poderia ter o arquivo está online?
    fn guild_file_peers_offline(&self, s: &GuildState, _m: &GuildMsg) -> bool {
        let me = self.me();
        let Some(n) = &self.node else { return true };
        !s.members.keys().any(|u| Some(*u) != me && n.is_online(u))
    }

    fn members_panel<'a>(&'a self, s: &'a GuildState) -> Element<'a, Msg> {
        let Some(n) = &self.node else { return space().into() };
        let me = self.me();
        let online = |u: &EndpointId| Some(*u) == me || n.is_online(u);
        let mut groups: Vec<(String, Vec<&guild::Member>)> = Vec::new();
        let mut on_rest = Vec::new();
        let mut off = Vec::new();
        for m in guild::sorted_members(s) {
            if !online(&m.user) {
                off.push(m);
                continue;
            }
            match guild::hoist(s, &m.user).and_then(|r| s.role(&r)) {
                Some(r) => match groups.iter_mut().find(|(n, _)| *n == r.name) {
                    Some(g) => g.1.push(m),
                    None => groups.push((r.name.clone(), vec![m])),
                },
                None => on_rest.push(m),
            }
        }
        if !on_rest.is_empty() {
            groups.push(("Online".into(), on_rest));
        }
        if !off.is_empty() {
            groups.push(("Offline".into(), off));
        }
        let mut col = Column::new().spacing(2).padding([12, 8]);
        for (name, ms) in groups {
            col = col.push(
                container(text(format!("{} — {}", name.to_uppercase(), ms.len())).size(11).font(SEMIBOLD).color(FAINT))
                    .padding(iced::Padding { top: 12.0, bottom: 4.0, left: 8.0, right: 0.0 }),
            );
            for m in ms {
                let is_on = online(&m.user);
                let av = if Some(m.user) == me { self.me_avatar.as_ref() } else { self.mavatars.get(&m.user).map(|a| &a.1) };
                let color = s.color(&m.user).map(rgb).unwrap_or(TEXT);
                let mut r = row![
                    avatar_presence(av, &m.nick, &m.user, 32.0, is_on, SIDEBAR),
                    text(m.nick.clone())
                        .size(14)
                        .font(MEDIUM)
                        .color(if is_on { color } else { FAINT })
                        .wrapping(text::Wrapping::None)
                        .width(Length::Fill),
                ]
                .spacing(10)
                .align_y(Alignment::Center);
                if s.is_owner(&m.user) {
                    r = r.push(icon(&ICONS.crown, 14.0, ACCENT));
                }
                if s.is_relay(&m.user) {
                    r = r.push(tooltip(
                        icon(&ICONS.radio_tower, 14.0, ACCENT2),
                        container(text("Relay da guilda: o tráfego dos membros passa por aqui").size(12)).padding([5, 9]).style(toast),
                        tooltip::Position::Left,
                    ));
                }
                col = col.push(
                    button(r).width(Length::Fill).padding([5, 8]).style(btn_item(false)).on_press(Msg::G(GMsg::Member(s.id, m.user))),
                );
            }
        }
        container(scrollable(col).style(scroll).height(Length::Fill)).width(240).height(Length::Fill).style(bg(SIDEBAR)).into()
    }

    // ------------------------------------------------------------ modais

    pub(crate) fn guild_modal_view<'a>(&'a self, m: &'a GModal) -> Element<'a, Msg> {
        match m {
            GModal::Add(a) => self.guild_add_view(a),
            GModal::Invite { guild, code, secs, error } => self.invite_view(guild, code, *secs, error),
            GModal::Channel(f) => self.channel_form(f),
            GModal::Settings(s) => self.settings_view(s),
            GModal::Member(f) => self.member_view(f),
            GModal::Confirm { guild, dissolve } => self.confirm_view(guild, *dissolve),
        }
    }

    fn guild_add_view<'a>(&'a self, a: &'a GuildAdd) -> Element<'a, Msg> {
        let err: Element<_> = match &a.error {
            Some(e) => text(e.clone()).size(13).color(BAD).into(),
            None => space().into(),
        };
        let create = column![
            row![
                container(icon(&ICONS.crown, 22.0, ACCENT_INK)).padding(10).style(panel(ACCENT, 10.0)),
                column![
                    text("Fundar uma guilda").size(17).font(SEMIBOLD),
                    text("Você vira o dono. Ela existe nos PCs dos membros, sem servidor nenhum.").size(12).color(MUTED),
                ]
                .spacing(2)
            ]
            .spacing(12)
            .align_y(Alignment::Center),
            row![
                text_input("Nome da guilda", &a.name)
                    .id(GUILD_INPUT)
                    .on_input(|s| Msg::G(GMsg::AddName(s)))
                    .on_submit(Msg::G(GMsg::Create))
                    .padding([10, 12])
                    .size(15)
                    .style(input),
                button(text("Fundar").size(14).font(SEMIBOLD))
                    .padding([10, 18])
                    .style(btn_primary)
                    .on_press_maybe((!a.name.trim().is_empty()).then_some(Msg::G(GMsg::Create))),
            ]
            .spacing(8),
        ]
        .spacing(12);
        let join = column![
            row![
                container(icon(&ICONS.log_in, 22.0, ACCENT)).padding(10).style(panel(FILE_ICON_BG, 10.0)),
                column![
                    text("Entrar numa guilda").size(17).font(SEMIBOLD),
                    text("Cole o convite (começa com SRV). Quem convidou precisa estar online.").size(12).color(MUTED),
                ]
                .spacing(2)
            ]
            .spacing(12)
            .align_y(Alignment::Center),
            row![
                text_input("SRV…", &a.code)
                    .on_input(|s| Msg::G(GMsg::AddCode(s)))
                    .on_submit(Msg::G(GMsg::Join))
                    .padding([10, 12])
                    .size(14)
                    .style(input),
                button(text("Colar").size(13)).padding([10, 12]).style(btn_secondary).on_press(Msg::G(GMsg::PasteInvite)),
                button(text(if a.joining { "Entrando…" } else { "Entrar" }).size(14).font(SEMIBOLD))
                    .padding([10, 18])
                    .style(btn_primary)
                    .on_press_maybe((!a.code.trim().is_empty() && !a.joining).then_some(Msg::G(GMsg::Join))),
            ]
            .spacing(8),
        ]
        .spacing(12);
        modal_frame(
            "Guildas",
            column![
                create,
                row![
                    container(space().height(1)).width(Length::Fill).style(bg(LINE)),
                    text("ou").size(12).color(FAINT),
                    container(space().height(1)).width(Length::Fill).style(bg(LINE))
                ]
                .spacing(10)
                .align_y(Alignment::Center),
                join,
                err
            ]
            .spacing(18)
            .into(),
            540.0,
        )
    }

    fn invite_view<'a>(&'a self, g: &'a GuildId, code: &'a Option<String>, secs: Option<u64>, error: &'a Option<String>) -> Element<'a, Msg> {
        let name = self.state(g).map(|s| s.name.clone()).unwrap_or_default();
        let mut col = column![
            text(format!("Mande este convite para quem você quer em {name}.")).size(14).color(MUTED),
        ]
        .spacing(14);
        if let Some(c) = code {
            col = col.push(
                row![
                    container(text(c.clone()).size(12).font(iced::Font::MONOSPACE).color(ACCENT2).wrapping(text::Wrapping::Glyph))
                        .padding(12)
                        .width(Length::Fill)
                        .style(panel(CODE_BG, 8.0)),
                    button(row![icon(&ICONS.copy, 15.0, ACCENT_INK), text("Copiar").size(14).font(SEMIBOLD)].spacing(6).align_y(Alignment::Center))
                        .padding([10, 14])
                        .style(btn_primary)
                        .on_press(Msg::G(GMsg::Copy(c.clone()))),
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }
        let opt = |label: &'static str, v: Option<u64>| {
            button(text(label).size(13).font(MEDIUM)).padding([6, 12]).style(btn_tab(secs == v)).on_press(Msg::G(GMsg::InviteFor(v)))
        };
        col = col.push(
            row![
                text("Vale por").size(13).color(MUTED),
                opt("1 hora", Some(3600)),
                opt("1 dia", Some(86400)),
                opt("7 dias", Some(7 * 86400)),
                opt("Sempre", None)
            ]
            .spacing(6)
            .align_y(Alignment::Center),
        );
        col = col.push(
            text("Para entrar, a pessoa precisa achar alguém da guilda online (você ou outro membro). Convites podem ser revogados nas configurações.")
                .size(12)
                .color(FAINT),
        );
        if let Some(e) = error {
            col = col.push(text(e.clone()).size(13).color(BAD));
        }
        modal_frame("Convidar pessoas", col.into(), 560.0)
    }

    fn channel_form<'a>(&'a self, f: &'a ChannelForm) -> Element<'a, Msg> {
        let title = match (f.id.is_some(), f.voice) {
            (false, false) => "Criar canal de texto",
            (false, true) => "Criar canal de voz",
            (true, false) => "Editar canal",
            (true, true) => "Editar canal de voz",
        };
        let preview = guild::channel_name(&f.name, f.voice);
        let mut col = column![
            text("NOME").size(11).font(SEMIBOLD).color(FAINT),
            text_input(if f.voice { "Sala de voz" } else { "novo-canal" }, &f.name)
                .id(GUILD_INPUT)
                .on_input(|s| Msg::G(GMsg::ChName(s)))
                .on_submit(Msg::G(GMsg::ChSave))
                .padding([10, 12])
                .size(15)
                .style(input),
        ]
        .spacing(8);
        if !f.voice && !f.name.is_empty() && preview != f.name {
            col = col.push(text(format!("vai ficar: #{preview}")).size(12).color(FAINT));
        }
        if !f.voice {
            col = col.push(space().height(4)).push(text("TÓPICO (OPCIONAL)").size(11).font(SEMIBOLD).color(FAINT)).push(
                text_input("Do que se fala aqui", &f.topic)
                    .on_input(|s| Msg::G(GMsg::ChTopic(s)))
                    .on_submit(Msg::G(GMsg::ChSave))
                    .padding([10, 12])
                    .size(14)
                    .style(input),
            );
        }
        if let Some(e) = &f.error {
            col = col.push(text(e.clone()).size(13).color(BAD));
        }
        let mut actions = row![].spacing(8);
        if f.id.is_some() {
            actions = actions.push(button(text("Apagar canal").size(13)).padding([9, 14]).style(btn_danger).on_press(Msg::G(GMsg::ChDelete)));
        }
        actions = actions.push(space::horizontal()).push(
            button(text(if f.id.is_some() { "Salvar" } else { "Criar" }).size(14).font(SEMIBOLD))
                .padding([9, 18])
                .style(btn_primary)
                .on_press_maybe((!f.name.trim().is_empty()).then_some(Msg::G(GMsg::ChSave))),
        );
        col = col.push(space().height(6)).push(actions);
        modal_frame(title, col.into(), 480.0)
    }

    fn confirm_view<'a>(&'a self, g: &'a GuildId, dissolve: bool) -> Element<'a, Msg> {
        let name = self.state(g).map(|s| s.name.clone()).unwrap_or_default();
        let (title, body, label) = if dissolve {
            (
                "Dissolver guilda",
                format!("{name} deixa de existir para todos os membros: ninguém mais consegue mandar mensagens nem entrar. O histórico continua no PC de cada um."),
                "Dissolver",
            )
        } else {
            ("Sair da guilda", format!("Você sai de {name}. Para voltar, vai precisar de um convite novo."), "Sair")
        };
        modal_frame(
            title,
            column![
                text(body).size(14).color(MUTED),
                row![
                    space::horizontal(),
                    button(text("Cancelar").size(14)).padding([9, 16]).style(btn_secondary).on_press(Msg::CloseModal),
                    button(text(label).size(14).font(SEMIBOLD)).padding([9, 16]).style(btn_danger).on_press(Msg::G(GMsg::ConfirmLeave)),
                ]
                .spacing(8)
            ]
            .spacing(18)
            .into(),
            460.0,
        )
    }

    fn member_view<'a>(&'a self, f: &'a MemberForm) -> Element<'a, Msg> {
        let Some(s) = self.state(&f.guild) else { return space().into() };
        let me = self.me();
        let Some(m) = s.members.get(&f.user) else {
            return modal_frame("Membro", text("Essa pessoa não está mais na guilda.").size(14).color(MUTED).into(), 420.0);
        };
        let mine = Some(f.user) == me;
        let av = if mine { self.me_avatar.as_ref() } else { self.mavatars.get(&f.user).map(|a| &a.1) };
        let online = mine || self.node.as_ref().is_some_and(|n| n.is_online(&f.user));
        let my = me.map(|u| s.perms(&u)).unwrap_or(0);
        let outranks = me.is_some_and(|u| s.outranks(&u, &f.user));
        let my_top = me.map(|u| s.top(&u)).unwrap_or(-1);
        let owner_me = me.is_some_and(|u| s.is_owner(&u));

        let mut title = row![text(m.nick.clone()).size(22).font(BOLD).color(s.color(&f.user).map(rgb).unwrap_or(TEXT))]
            .spacing(8)
            .align_y(Alignment::Center);
        if s.is_owner(&f.user) {
            title = title.push(tooltip(icon(&ICONS.crown, 18.0, ACCENT), container(text("Dono").size(12)).padding([4, 8]).style(toast), tooltip::Position::Top));
        }
        let friend = self.friend(&f.user).is_some();
        let mut col = column![
            row![
                avatar_presence(av, &m.nick, &f.user, 72.0, online, CARD),
                column![
                    title,
                    text(format!("@{}", s.handle_of(&f.user).unwrap_or("?"))).size(14).color(ACCENT2),
                    text(format!("Na guilda desde {}", ui::fmt_time(m.joined))).size(12).color(MUTED),
                    text(if friend { "Seu amigo".to_string() } else { format!("ID {}", f.user.fmt_short()) }).size(12).color(FAINT),
                ]
                .spacing(4)
            ]
            .spacing(16)
            .align_y(Alignment::Center),
        ]
        .spacing(16);
        if !mine && let Some(h) = s.handle_of(&f.user) {
            col = col.push(
                row![
                    button(row![text("@").size(14).font(BOLD), text("Mencionar").size(13).font(MEDIUM)].spacing(6).align_y(Alignment::Center))
                        .padding([7, 12])
                        .style(btn_secondary)
                        .on_press(Msg::G(GMsg::Mention(h.to_string()))),
                    button(row![icon(&ICONS.copy, 14.0, TEXT), text("Copiar usuário").size(13).font(MEDIUM)].spacing(6).align_y(Alignment::Center))
                        .padding([7, 12])
                        .style(btn_secondary)
                        .on_press(Msg::G(GMsg::Copy(format!("@{h}")))),
                ]
                .spacing(8),
            );
        }

        // cargos
        let can_roles = my & perm::MANAGE_ROLES != 0 && (mine || outranks);
        let mut roles = Column::new().spacing(6);
        roles = roles.push(text("CARGOS").size(11).font(SEMIBOLD).color(FAINT));
        let mut any = false;
        for r in s.roles.iter().filter(|r| r.id != guild::EVERYONE) {
            let has = m.roles.contains(&r.id);
            let editable = can_roles && (owner_me || r.position < my_top);
            if !has && !editable {
                continue;
            }
            any = true;
            let swatch = container(space()).width(12).height(12).style(dot(if r.color == 0 { MUTED } else { rgb(r.color) }, CARD));
            let mut line = row![swatch, text(r.name.clone()).size(14).font(MEDIUM).width(Length::Fill)].spacing(10).align_y(Alignment::Center);
            if editable {
                let id = r.id;
                line = line.push(toggler(has).on_toggle(move |v| Msg::G(GMsg::MemberRole(id, v))).size(18));
            }
            roles = roles.push(container(line).padding([6, 10]).style(panel(CARD2, 8.0)));
        }
        if !any {
            roles = roles.push(text("Nenhum cargo além de @todos.").size(13).color(MUTED));
        }
        col = col.push(roles);

        // moderação
        if !mine && outranks && my & (perm::KICK | perm::BAN) != 0 {
            match f.confirm {
                None => {
                    let mut r = row![].spacing(8);
                    if my & perm::KICK != 0 {
                        r = r.push(
                            button(row![icon(&ICONS.user_minus, 15.0, TEXT), text("Expulsar").size(13).font(MEDIUM)].spacing(6).align_y(Alignment::Center))
                                .padding([8, 12])
                                .style(btn_secondary)
                                .on_press(Msg::G(GMsg::Ask(Some(false)))),
                        );
                    }
                    if my & perm::BAN != 0 {
                        r = r.push(
                            button(row![icon(&ICONS.ban, 15.0, BAD), text("Banir").size(13).font(MEDIUM)].spacing(6).align_y(Alignment::Center))
                                .padding([8, 12])
                                .style(btn_danger)
                                .on_press(Msg::G(GMsg::Ask(Some(true)))),
                        );
                    }
                    col = col.push(column![text("MODERAÇÃO").size(11).font(SEMIBOLD).color(FAINT), r].spacing(8));
                }
                Some(ban) => {
                    let mut c = column![
                        text(if ban {
                            format!("Banir {}? A pessoa sai e não consegue voltar, nem com convite.", m.nick)
                        } else {
                            format!("Expulsar {}? A pessoa sai, mas pode voltar com um convite.", m.nick)
                        })
                        .size(14),
                        text_input("Motivo (aparece no registro de auditoria)", &f.reason)
                            .on_input(|s| Msg::G(GMsg::Reason(s)))
                            .on_submit(Msg::G(GMsg::Confirm))
                            .padding([9, 12])
                            .size(14)
                            .style(input),
                    ]
                    .spacing(10);
                    if ban {
                        c = c.push(
                            row![
                                toggler(f.purge).on_toggle(|v| Msg::G(GMsg::Purge(v))).size(18),
                                text("Apagar também todas as mensagens dela").size(13),
                            ]
                            .spacing(10)
                            .align_y(Alignment::Center),
                        );
                    }
                    c = c.push(
                        row![
                            space::horizontal(),
                            button(text("Cancelar").size(13)).padding([8, 14]).style(btn_secondary).on_press(Msg::G(GMsg::Ask(None))),
                            button(text(if ban { "Banir" } else { "Expulsar" }).size(13).font(SEMIBOLD))
                                .padding([8, 14])
                                .style(btn_danger)
                                .on_press(Msg::G(GMsg::Confirm)),
                        ]
                        .spacing(8),
                    );
                    col = col.push(container(c).padding(14).style(card));
                }
            }
        }
        if let Some(e) = &f.error {
            col = col.push(text(e.clone()).size(13).color(BAD));
        }
        modal_frame("Membro", col.into(), 480.0)
    }

    fn settings_view<'a>(&'a self, st: &'a Settings) -> Element<'a, Msg> {
        let Some(s) = self.state(&st.guild) else { return space().into() };
        let me = self.me();
        let my = me.map(|u| s.perms(&u)).unwrap_or(0);
        let tab = |label: &'static str, ic: &iced::widget::svg::Handle, t: STab| {
            button(row![icon(ic, 16.0, if st.tab == t { TEXT } else { MUTED }), text(label).size(14).font(MEDIUM)].spacing(10).align_y(Alignment::Center))
                .width(Length::Fill)
                .padding([8, 10])
                .style(btn_item(st.tab == t))
                .on_press(Msg::G(GMsg::Tab(t)))
        };
        let nav = column![
            text(s.name.to_uppercase()).size(11).font(SEMIBOLD).color(FAINT).wrapping(text::Wrapping::None),
            space().height(4),
            tab("Visão geral", &ICONS.settings, STab::Overview),
            tab("Cargos", &ICONS.shield, STab::Roles),
            tab("Membros", &ICONS.users, STab::Members),
            tab("Convites", &ICONS.link, STab::Invites),
            tab("Banimentos", &ICONS.ban, STab::Bans),
            tab("Registro", &ICONS.scroll, STab::Audit),
            tab("Rede e privacidade", &ICONS.radio_tower, STab::Network),
        ]
        .spacing(2)
        .width(190);

        let content: Element<_> = match st.tab {
            STab::Overview => self.tab_overview(s, st, my),
            STab::Roles => self.tab_roles(s, st, my),
            STab::Members => self.tab_members(s, my),
            STab::Invites => self.tab_invites(s, my),
            STab::Bans => self.tab_bans(s, my),
            STab::Audit => self.tab_audit(s),
            STab::Network => self.tab_network(s, st),
        };
        let msg: Element<_> = match &st.msg {
            Some(Ok(t)) => text(t.clone()).size(13).color(GOOD).into(),
            Some(Err(t)) => text(t.clone()).size(13).color(BAD).into(),
            None => space().into(),
        };
        let body = row![
            container(nav).padding(iced::Padding { right: 14.0, ..Default::default() }),
            container(space().width(1)).height(Length::Fill).style(bg(LINE)),
            container(column![scrollable(container(content).padding(iced::Padding { right: 12.0, ..Default::default() })).style(scroll).height(Length::Fill), msg].spacing(8))
                .padding(iced::Padding { left: 18.0, ..Default::default() })
                .width(Length::Fill),
        ]
        .height(520);
        modal_frame("Configurações da guilda", body.into(), 900.0)
    }

    /// Selo público no topo do canal: a guilda passa por relays.
    fn relay_badge<'a>(&'a self, s: &'a GuildState) -> Option<Element<'a, Msg>> {
        if !s.relay_mode() {
            return None;
        }
        let n = self.node.as_ref()?;
        let online = n.guild_relays_online(&s.id);
        let direct = n.guild_direct(s);
        let names: Vec<String> = s.relays.iter().map(|r| s.name_of(r)).collect();
        let (color, label) = if direct {
            (WARN, "P2P direto")
        } else if online.is_empty() {
            (FAINT, "Relay offline")
        } else {
            (ACCENT2, "Via relay")
        };
        let tip = format!(
            "Esta guilda passa pelos relays: {}.\nSeu IP só fica visível para eles; os outros membros não conectam direto em você.\nSem nenhum relay online: {}.{}",
            names.join(", "),
            if s.relay_fallback { "volta ao P2P direto (IPs visíveis entre membros)" } else { "a guilda espera um relay voltar" },
            if direct { "\nAgora: nenhum relay online, usando P2P direto." } else { "" }
        );
        Some(
            tooltip(
                button(row![icon(&ICONS.radio_tower, 15.0, color), text(label).size(12).font(MEDIUM).color(color)].spacing(6).align_y(Alignment::Center))
                    .padding([5, 9])
                    .style(btn_ghost)
                    .on_press(Msg::G(GMsg::Settings(s.id, STab::Network))),
                container(text(tip).size(12)).padding([7, 10]).max_width(340).style(toast),
                tooltip::Position::Bottom,
            )
            .into(),
        )
    }

    fn tab_network<'a>(&'a self, s: &'a GuildState, st: &'a Settings) -> Element<'a, Msg> {
        let owner = me_owner(self, s);
        let on = !st.relays.is_empty();
        let mut col = column![
            text("Rede e privacidade").size(18).font(SEMIBOLD),
            text("Normalmente os membros de uma guilda conectam direto entre si, e cada um vê o IP dos outros. No modo relay, todo o tráfego (mensagens, voz, tela, arquivos) passa pelo PC do dono e de quem ele escolher: cada membro só vê o IP dos relays, e quem transmite manda uma cópia só (o relay distribui), o que ajuda em salas grandes.")
                .size(13)
                .color(MUTED),
            text("Essa configuração é pública: todos os membros veem quem são os relays. Os relays enxergam o conteúdo que passa por eles (como membros da guilda, já enxergariam).")
                .size(12)
                .color(FAINT),
            row![
                column![
                    text("Passar tudo pelos relays").size(15).font(SEMIBOLD),
                    text(if owner { "Só o dono muda isso." } else { "Só o dono muda isso; aqui você vê como está." }).size(12).color(MUTED),
                ]
                .spacing(3)
                .width(Length::Fill),
                toggler(on).on_toggle_maybe(owner.then_some(|v| Msg::G(GMsg::NetMode(v)))).size(22),
            ]
            .align_y(Alignment::Center),
        ]
        .spacing(14);
        if on {
            col = col.push(text("RELAYS (ATÉ 8)").size(11).font(SEMIBOLD).color(FAINT));
            let online = self.node.as_ref().map(|n| n.guild_relays_online(&s.id)).unwrap_or_default();
            let mut list = column![].spacing(4);
            for m in guild::sorted_members(s) {
                let is = st.relays.contains(&m.user);
                if !owner && !is {
                    continue;
                }
                let status = if online.contains(&m.user) { ("online", GOOD) } else { ("offline", FAINT) };
                list = list.push(
                    row![
                        toggler(is).on_toggle_maybe(owner.then_some(move |v| Msg::G(GMsg::NetRelay(m.user, v)))).size(18),
                        text(m.nick.clone()).size(14).width(Length::Fill),
                        text(if is { status.0 } else { "" }).size(12).color(status.1),
                    ]
                    .spacing(10)
                    .align_y(Alignment::Center),
                );
            }
            col = col.push(list);
            col = col.push(
                row![
                    column![
                        text("Liberar P2P direto se nenhum relay estiver online").size(14).font(SEMIBOLD),
                        text("Depois de 30 s sem relay, os membros voltam a conectar direto (e a ver o IP uns dos outros) até um relay voltar. Desligado: a guilda espera.").size(12).color(MUTED),
                    ]
                    .spacing(3)
                    .width(Length::Fill),
                    toggler(st.fallback).on_toggle_maybe(owner.then_some(|v| Msg::G(GMsg::NetFallback(v)))).size(22),
                ]
                .align_y(Alignment::Center),
            );
        }
        if owner {
            col = col.push(button(text("Salvar").size(14).font(SEMIBOLD)).padding([8, 18]).style(btn_primary).on_press(Msg::G(GMsg::NetSave)));
        }
        col = col.push(
            text("Proteção extra: um membro mal-intencionado ainda pode tentar descobrir seu IP conectando direto em você. Para isso não acontecer de jeito nenhum, ligue também \"Esconder meu IP\" nas suas Configurações.")
                .size(12)
                .color(FAINT),
        );
        col.into()
    }

    fn tab_overview<'a>(&'a self, s: &'a GuildState, st: &'a Settings, my: u64) -> Element<'a, Msg> {
        let can = my & perm::MANAGE_SERVER != 0;
        let face: Element<_> = match &st.icon_handle {
            Some(h) => image(h.clone()).width(88).height(88).border_radius(24.0).into(),
            None => container(text(s.name.chars().next().unwrap_or('?').to_uppercase().to_string()).size(34).font(BOLD))
                .center(88)
                .style(panel(CARD2, 24.0))
                .into(),
        };
        let mut col = column![
            text("Visão geral").size(18).font(SEMIBOLD),
            row![
                face,
                column![
                    text("NOME DA GUILDA").size(11).font(SEMIBOLD).color(FAINT),
                    text_input("Nome", &st.name)
                        .on_input_maybe(can.then_some(|v| Msg::G(GMsg::GName(v))))
                        .padding([10, 12])
                        .size(15)
                        .style(input),
                    row![
                        button(text("Trocar ícone").size(13).font(MEDIUM))
                            .padding([7, 12])
                            .style(btn_secondary)
                            .on_press_maybe(can.then_some(Msg::G(GMsg::GIconPick))),
                        space::horizontal(),
                        button(text("Salvar").size(14).font(SEMIBOLD))
                            .padding([8, 18])
                            .style(btn_primary)
                            .on_press_maybe(can.then_some(Msg::G(GMsg::GSaveMeta))),
                    ]
                    .spacing(8),
                ]
                .spacing(8)
                .width(Length::Fill)
            ]
            .spacing(20)
            .align_y(Alignment::Center),
            column![
                text("DESCRIÇÃO (APARECE NO CARTÃO DE CONVITE)").size(11).font(SEMIBOLD).color(FAINT),
                text_input("Sobre o que é esta guilda?", &st.about)
                    .on_input_maybe(can.then_some(|v| Msg::G(GMsg::GAbout(v))))
                    .padding([10, 12])
                    .size(14)
                    .style(input),
            ]
            .spacing(6),
            container(space().height(1)).width(Length::Fill).style(bg(LINE)),
            row![
                column![
                    text(format!("Dono: {}", s.owner.map(|o| s.name_of(&o)).unwrap_or_default())).size(14).font(MEDIUM),
                    text(format!("Fundada {} · {} membros · {} canais", ui::fmt_time(s.created), s.members.len(), s.channels.len()))
                        .size(12)
                        .color(MUTED),
                ]
                .spacing(3),
            ],
            text("Como funciona: cada membro guarda a guilda inteira (canais, cargos, mensagens) e repassa para quem estiver online. Toda ação é assinada por quem fez; quem não tem permissão até pode tentar, mas os outros PCs ignoram.")
                .size(12)
                .color(FAINT),
        ]
        .spacing(16);
        if !can {
            col = col.push(text("Só quem tem \"Gerenciar guilda\" muda nome e ícone.").size(12).color(MUTED));
        }
        if me_owner(self, s) {
            col = col.push(container(space().height(1)).width(Length::Fill).style(bg(LINE))).push(
                row![
                    column![
                        text("Dissolver a guilda").size(14).font(SEMIBOLD).color(BAD),
                        text("Acaba com a guilda para todo mundo. Não dá para desfazer.").size(12).color(MUTED)
                    ]
                    .spacing(2)
                    .width(Length::Fill),
                    button(text("Dissolver").size(13)).padding([8, 14]).style(btn_danger).on_press(Msg::G(GMsg::Leave(s.id, true))),
                ]
                .align_y(Alignment::Center),
            );
        }
        col.into()
    }

    fn tab_roles<'a>(&'a self, s: &'a GuildState, st: &'a Settings, my: u64) -> Element<'a, Msg> {
        let can = my & perm::MANAGE_ROLES != 0;
        let me = self.me();
        let owner = me.is_some_and(|u| s.is_owner(&u));
        let my_top = me.map(|u| s.top(&u)).unwrap_or(-1);
        let mut list = Column::new().spacing(4);
        let n = s.roles.len();
        for (i, r) in s.roles.iter().enumerate() {
            let sel = st.role.as_ref().is_some_and(|f| f.id == Some(r.id));
            let count = if r.id == guild::EVERYONE { s.members.len() } else { s.members.values().filter(|m| m.roles.contains(&r.id)).count() };
            let swatch = container(space()).width(12).height(12).style(dot(if r.color == 0 { MUTED } else { rgb(r.color) }, CARD));
            let mut line = row![
                swatch,
                text(r.name.clone()).size(14).font(MEDIUM).width(Length::Fill).wrapping(text::Wrapping::None),
                text(count.to_string()).size(12).color(FAINT),
            ]
            .spacing(10)
            .align_y(Alignment::Center);
            let movable = can && r.id != guild::EVERYONE && (owner || r.position < my_top);
            if movable {
                line = line
                    .push(button(icon(&ICONS.arrow_up, 13.0, if i > 0 { MUTED } else { LINE2 })).padding(3).style(btn_ghost).on_press_maybe((i > 0).then_some(Msg::G(GMsg::RoleMove(r.id, true)))))
                    .push(
                        button(icon(&ICONS.arrow_down, 13.0, if i + 2 < n { MUTED } else { LINE2 }))
                            .padding(3)
                            .style(btn_ghost)
                            .on_press_maybe((i + 2 < n).then_some(Msg::G(GMsg::RoleMove(r.id, false)))),
                    );
            }
            list = list.push(button(line).width(Length::Fill).padding([8, 10]).style(btn_item(sel)).on_press(Msg::G(GMsg::RoleSel(Some(r.id)))));
        }
        let left = column![
            row![
                text("Cargos").size(18).font(SEMIBOLD).width(Length::Fill),
                button(row![icon(&ICONS.plus, 14.0, ACCENT_INK), text("Criar").size(13).font(SEMIBOLD)].spacing(4).align_y(Alignment::Center))
                    .padding([6, 10])
                    .style(btn_primary)
                    .on_press_maybe(can.then_some(Msg::G(GMsg::RoleNew))),
            ]
            .align_y(Alignment::Center),
            text("Quem tem cargo mais alto manda em quem está abaixo.").size(12).color(FAINT),
            list
        ]
        .spacing(10)
        .width(270);

        let right: Element<_> = match &st.role {
            None => container(text("Escolha um cargo para ver e editar as permissões.").size(13).color(MUTED)).padding(20).into(),
            Some(f) => {
                let everyone = f.id == Some(guild::EVERYONE);
                let pos = f.id.and_then(|id| s.role(&id)).map(|r| r.position).unwrap_or(0);
                let editable = can && (owner || everyone || f.id.is_none() || pos < my_top);
                let mut col = Column::new().spacing(10);
                col = col.push(text("NOME").size(11).font(SEMIBOLD).color(FAINT));
                col = col.push(
                    text_input("Nome do cargo", &f.name)
                        .on_input_maybe((editable && !everyone).then_some(|v| Msg::G(GMsg::RoleName(v))))
                        .padding([9, 12])
                        .size(14)
                        .style(input),
                );
                if !everyone {
                    col = col.push(text("COR").size(11).font(SEMIBOLD).color(FAINT));
                    let mut colors = row![].spacing(6);
                    for c in COLORS {
                        let selected = f.color == *c;
                        let sw = container(if *c == 0 { text("–").size(12).color(MUTED) } else { text("") })
                            .center(22)
                            .style(move |_| container::Style {
                                background: Some(if *c == 0 { CARD2 } else { rgb(*c) }.into()),
                                border: iced::Border { radius: 11.0.into(), width: if selected { 2.0 } else { 0.0 }, color: TEXT },
                                ..Default::default()
                            });
                        colors = colors.push(
                            button(sw).padding(0).style(|_, _| button::Style::default()).on_press_maybe(editable.then_some(Msg::G(GMsg::RoleColor(*c)))),
                        );
                    }
                    col = col.push(colors);
                }
                col = col.push(text("PERMISSÕES").size(11).font(SEMIBOLD).color(FAINT));
                for (bit, name, desc) in perm::LIST {
                    let on = f.perms & bit != 0;
                    // só dá para conceder o que se tem (exceto dono/admin)
                    let grantable = editable && (owner || my & perm::ADMIN != 0 || my & bit != 0);
                    let b = *bit;
                    col = col.push(
                        container(
                            row![
                                column![text(*name).size(14).font(MEDIUM), text(*desc).size(11).color(MUTED)].spacing(1).width(Length::Fill),
                                toggler(on).on_toggle_maybe(grantable.then_some(move |v| Msg::G(GMsg::RolePerm(b, v)))).size(18),
                            ]
                            .spacing(10)
                            .align_y(Alignment::Center),
                        )
                        .padding([6, 10])
                        .style(panel(CARD2, 8.0)),
                    );
                }
                let mut actions = row![].spacing(8);
                if let Some(id) = f.id
                    && !everyone
                {
                    actions = actions.push(button(text("Apagar cargo").size(13)).padding([8, 12]).style(btn_danger).on_press_maybe(editable.then_some(Msg::G(GMsg::RoleDelete(id)))));
                }
                actions = actions.push(space::horizontal()).push(
                    button(text("Salvar cargo").size(14).font(SEMIBOLD)).padding([8, 16]).style(btn_primary).on_press_maybe(editable.then_some(Msg::G(GMsg::RoleSave))),
                );
                col = col.push(actions);
                col.into()
            }
        };
        row![left, container(right).width(Length::Fill)].spacing(20).into()
    }

    fn tab_members<'a>(&'a self, s: &'a GuildState, _my: u64) -> Element<'a, Msg> {
        let me = self.me();
        let mut col = column![text(format!("Membros — {}", s.members.len())).size(18).font(SEMIBOLD)].spacing(6);
        for m in guild::sorted_members(s) {
            let av = if Some(m.user) == me { self.me_avatar.as_ref() } else { self.mavatars.get(&m.user).map(|a| &a.1) };
            let online = Some(m.user) == me || self.node.as_ref().is_some_and(|n| n.is_online(&m.user));
            let mut chips = row![].spacing(4);
            for r in s.roles.iter().filter(|r| r.id != guild::EVERYONE && m.roles.contains(&r.id)).take(3) {
                chips = chips.push(container(text(r.name.clone()).size(11)).padding([2, 8]).style(chip(if r.color == 0 { MUTED } else { rgb(r.color) })));
            }
            let mut line = row![
                avatar_presence(av, &m.nick, &m.user, 34.0, online, CARD),
                column![
                    text(m.nick.clone()).size(14).font(MEDIUM).color(s.color(&m.user).map(rgb).unwrap_or(TEXT)),
                    text(format!("@{} · desde {}", s.handle_of(&m.user).unwrap_or("?"), ui::fmt_time(m.joined))).size(11).color(FAINT)
                ]
                .spacing(1)
                .width(Length::Fill),
                chips,
            ]
            .spacing(12)
            .align_y(Alignment::Center);
            if s.is_owner(&m.user) {
                line = line.push(icon(&ICONS.crown, 15.0, ACCENT));
            }
            col = col.push(button(line).width(Length::Fill).padding([8, 10]).style(btn_item(false)).on_press(Msg::G(GMsg::Member(s.id, m.user))));
        }
        col.into()
    }

    fn tab_invites<'a>(&'a self, s: &'a GuildState, my: u64) -> Element<'a, Msg> {
        let me = self.me();
        let now = carillon_core::store::now_ms();
        let mut invites: Vec<&guild::InviteInfo> = s.invites.values().filter(|i| !i.revoked && (i.expires == 0 || i.expires > now)).collect();
        invites.sort_by_key(|i| std::cmp::Reverse(i.created));
        let mut col = column![
            row![
                text("Convites ativos").size(18).font(SEMIBOLD).width(Length::Fill),
                button(row![icon(&ICONS.plus, 14.0, ACCENT_INK), text("Criar convite").size(13).font(SEMIBOLD)].spacing(4).align_y(Alignment::Center))
                    .padding([6, 10])
                    .style(btn_primary)
                    .on_press_maybe((my & perm::CREATE_INVITE != 0).then_some(Msg::G(GMsg::Invite(s.id)))),
            ]
            .align_y(Alignment::Center)
        ]
        .spacing(8);
        if invites.is_empty() {
            col = col.push(text("Nenhum convite ativo.").size(13).color(MUTED));
        }
        for i in invites {
            let exp = if i.expires == 0 { "não expira".to_string() } else { format!("expira {}", ui::fmt_time(i.expires)) };
            let mut line = row![
                icon(&ICONS.link, 16.0, ACCENT),
                column![
                    text(format!("de {}", s.name_of(&i.by))).size(14).font(MEDIUM),
                    text(format!("criado {} · {exp}", ui::fmt_time(i.created))).size(11).color(FAINT)
                ]
                .spacing(1)
                .width(Length::Fill),
            ]
            .spacing(12)
            .align_y(Alignment::Center);
            if Some(i.by) == me
                && let Some(code) = self.node.as_ref().and_then(|n| n.invite_code_for(&s.id, &i.id))
            {
                line = line.push(button(text("Copiar").size(12)).padding([6, 10]).style(btn_secondary).on_press(Msg::G(GMsg::Copy(code))));
            }
            if Some(i.by) == me || my & perm::MANAGE_SERVER != 0 {
                line = line.push(button(text("Revogar").size(12)).padding([6, 10]).style(btn_danger).on_press(Msg::G(GMsg::RevokeInvite(s.id, i.id))));
            }
            col = col.push(container(line).padding([8, 12]).style(panel(CARD2, 8.0)));
        }
        col.into()
    }

    fn tab_bans<'a>(&'a self, s: &'a GuildState, my: u64) -> Element<'a, Msg> {
        let mut col = column![text(format!("Banimentos — {}", s.bans.len())).size(18).font(SEMIBOLD)].spacing(8);
        if s.bans.is_empty() {
            col = col.push(text("Ninguém banido. Que paz.").size(13).color(MUTED));
        }
        let mut bans: Vec<(&EndpointId, &guild::Ban)> = s.bans.iter().collect();
        bans.sort_by_key(|(_, b)| std::cmp::Reverse(b.ts));
        for (u, b) in bans {
            let reason = if b.reason.is_empty() { "sem motivo".to_string() } else { b.reason.clone() };
            col = col.push(
                container(
                    row![
                        icon(&ICONS.ban, 16.0, BAD),
                        column![
                            text(b.nick.clone()).size(14).font(MEDIUM),
                            text(format!("por {} {} · {reason}", s.name_of(&b.by), ui::fmt_time(b.ts))).size(11).color(FAINT)
                        ]
                        .spacing(1)
                        .width(Length::Fill),
                        button(text("Desbanir").size(12))
                            .padding([6, 10])
                            .style(btn_secondary)
                            .on_press_maybe((my & perm::BAN != 0).then_some(Msg::G(GMsg::Unban(s.id, *u)))),
                    ]
                    .spacing(12)
                    .align_y(Alignment::Center),
                )
                .padding([8, 12])
                .style(panel(CARD2, 8.0)),
            );
        }
        col.into()
    }

    fn tab_audit<'a>(&'a self, s: &'a GuildState) -> Element<'a, Msg> {
        let mut col = column![
            text("Registro de auditoria").size(18).font(SEMIBOLD),
            text("Tudo que muda a guilda fica aqui, assinado por quem fez. Ninguém consegue apagar.").size(12).color(FAINT),
        ]
        .spacing(6);
        for e in s.audit.iter().rev().take(200) {
            let actor = s.name_of(&e.actor);
            let av = self.mavatars.get(&e.actor).map(|a| &a.1);
            let line = if e.text.starts_with(&actor) { e.text.clone() } else { format!("{actor} {}", e.text) };
            col = col.push(
                row![
                    avatar(av, &actor, &e.actor, 26.0),
                    text(line).size(13).width(Length::Fill),
                    text(ui::fmt_time(e.ts)).size(11).color(FAINT)
                ]
                .spacing(10)
                .align_y(Alignment::Center),
            );
        }
        col.into()
    }
}

fn me_owner(app: &App, s: &GuildState) -> bool {
    app.node.as_ref().and_then(|n| n.user_id()).is_some_and(|u| s.is_owner(&u))
}

fn center<'a>(e: impl Into<Element<'a, Msg>>) -> iced::widget::Container<'a, Msg> {
    container(e).center(Length::Fill)
}

/// Cartão de modal com título e X.
fn modal_frame<'a>(title: &'a str, body: Element<'a, Msg>, width: f32) -> Element<'a, Msg> {
    container(
        column![
            row![
                text(title).size(20).font(SEMIBOLD).width(Length::Fill),
                button(icon(&ICONS.x, 18.0, MUTED)).padding(6).style(btn_ghost).on_press(Msg::CloseModal),
            ]
            .align_y(Alignment::Center),
            body,
        ]
        .spacing(18),
    )
    .padding(24)
    .width(width)
    .style(modal_card)
    .into()
}
