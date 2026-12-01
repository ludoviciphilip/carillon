//! Extras das mensagens: responder, selecionar trechos e cartão de convite de guilda.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use carillon_core::code::GuildInvite;
use carillon_core::guild::GuildId;
use carillon_core::proto::GuildPreview;
use carillon_core::MsgId;
use iced::widget::{button, column, container, image, row, space, text, text_editor, tooltip};
use iced::{Alignment, Color, Element, Length, Point, Size, Task};

use crate::style::*;
use crate::ui::{self, ICONS, icon};
use crate::{App, Msg, View};

static CURSOR: AtomicU64 = AtomicU64::new(0);
static WIN: AtomicU64 = AtomicU64::new(0);

fn pack(a: f32, b: f32) -> u64 {
    ((a.to_bits() as u64) << 32) | b.to_bits() as u64
}

fn unpack(v: u64) -> (f32, f32) {
    (f32::from_bits((v >> 32) as u32), f32::from_bits(v as u32))
}

/// Chamado pelo ouvinte de eventos (sem gerar mensagem).
pub fn set_cursor(p: Point) {
    CURSOR.store(pack(p.x, p.y), Ordering::Relaxed);
}

pub fn set_window_size(s: Size) {
    WIN.store(pack(s.width, s.height), Ordering::Relaxed);
}

/// Estado dos extras (fica no `App`).
#[derive(Default)]
pub struct MsgExtras {
    /// Respondendo a esta mensagem (barra acima da caixa de texto).
    pub replying: Option<MsgId>,
    /// Mensagem com o texto em modo de seleção (iced não seleciona texto comum).
    pub selecting: Option<(MsgId, text_editor::Content)>,
    /// Prévias de convites vistos nas mensagens abertas.
    pub invites: HashMap<GuildId, (GuildPreview, Option<image::Handle>)>,
    /// Menu do botão direito aberto: mensagem e onde.
    pub menu: Option<(MsgId, Point)>,
    /// Foto aberta em tamanho grande: caminho, imagem inteira, largura, altura.
    pub viewer: Option<(String, image::Handle, f32, f32)>,
}

#[derive(Debug, Clone)]
pub enum XMsg {
    Reply(Option<MsgId>),
    Select(Option<MsgId>),
    SelectAction(text_editor::Action),
    Join(String),
    OpenGuild(GuildId),
    Test(String),
    /// Abre (Some) ou fecha o menu do botão direito.
    Menu(Option<MsgId>),
    /// O mouse entrou numa mensagem (deixa o texto dela selecionável).
    Hovered(Option<MsgId>),
    /// Abre (Some) ou fecha a foto em tamanho grande.
    ViewImage(Option<String>),
    /// Item do menu: fecha e executa.
    Do(Box<Msg>),
}

/// Códigos `SRV…` válidos no texto (na ordem, sem repetir guilda).
pub fn invite_codes(body: &str) -> Vec<(String, GuildInvite)> {
    let mut out: Vec<(String, GuildInvite)> = Vec::new();
    for tok in body.split(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '(' | ')' | '"' | '\'' | ',')) {
        let tok = tok.trim_matches(|c: char| !c.is_ascii_alphanumeric());
        if tok.len() < 20 || !tok.get(..3).is_some_and(|p| p.eq_ignore_ascii_case("SRV")) {
            continue;
        }
        if let Ok(inv) = GuildInvite::decode(tok)
            && !out.iter().any(|(_, i)| i.guild == inv.guild)
        {
            out.push((tok.to_string(), inv));
        }
    }
    out
}

/// Texto sem os códigos de convite que viram cartão (o código inteiro tem 10+ linhas).
pub fn without_invites(body: &str) -> Option<String> {
    let codes = invite_codes(body);
    if codes.is_empty() {
        return None;
    }
    let mut s = body.to_string();
    for (c, _) in codes {
        s = s.replace(&c, "");
    }
    // tira o espaço/pontuação que sobrou no fim ("…pra gente: ")
    let s = s.lines().map(|l| l.trim_end()).collect::<Vec<_>>().join("\n");
    Some(s.trim().trim_end_matches([':', '-', '—']).trim_end().to_string())
}

/// Trecho de uma linha para citações.
pub fn snippet(body: &str, max: usize) -> String {
    let one: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    if one.chars().count() > max { format!("{}…", one.chars().take(max).collect::<String>()) } else { one }
}

impl App {
    pub(crate) fn update_extras(&mut self, m: XMsg) -> Task<Msg> {
        match m {
            XMsg::Reply(id) => {
                self.x.replying = id;
                self.x.selecting = None;
                if id.is_some() {
                    self.editing = None;
                    return iced::widget::operation::focus(crate::COMPOSER);
                }
            }
            XMsg::Select(id) => {
                self.x.selecting = id.and_then(|id| {
                    let body = self.message_body(&id)?;
                    Some((id, text_editor::Content::with_text(&body)))
                });
            }
            XMsg::Hovered(id) => {
                // o texto fica selecionável quando o mouse passa por cima; uma seleção feita
                // (com texto marcado) fica até a próxima
                let keep = self.x.selecting.as_ref().is_some_and(|(sid, c)| Some(*sid) == id || c.selection().is_some());
                if !keep && let Some(id) = id {
                    self.x.selecting = self.message_body(&id).filter(|b| !b.is_empty()).map(|b| (id, text_editor::Content::with_text(&b)));
                }
            }
            XMsg::ViewImage(p) => {
                self.x.menu = None;
                self.x.viewer = p.map(|p| {
                    let (w, h) = ::image::image_dimensions(&p).map(|(w, h)| (w as f32, h as f32)).unwrap_or((800.0, 600.0));
                    let h0 = image::Handle::from_path(&p);
                    (p, h0, w, h)
                });
            }
            XMsg::SelectAction(a) => {
                // a roda do mouse em cima do texto rola a conversa, não o texto
                if let text_editor::Action::Scroll { lines } = a {
                    return iced::widget::operation::scroll_by(crate::MSG_LOG, iced::widget::scrollable::AbsoluteOffset { x: 0.0, y: lines as f32 * 15.0 });
                }
                // só seleção/navegação: o texto não pode ser editado
                if let Some((_, c)) = &mut self.x.selecting
                    && !a.is_edit()
                {
                    c.perform(a);
                }
            }
            XMsg::Join(code) => {
                let Some(n) = &self.node else { return Task::none() };
                match n.join_guild(&code) {
                    Ok(name) => {
                        tracing::info!(%name, "entrando na guilda pelo cartão do convite");
                        self.toast(format!("Entrando em {name}…"));
                    }
                    Err(e) => {
                        tracing::info!("cartão do convite: {e:#}");
                        self.toast(format!("{e:#}"));
                    }
                }
            }
            XMsg::Test(v) => return self.extras_test(&v),
            XMsg::Menu(id) => {
                let (cx, cy) = unpack(CURSOR.load(Ordering::Relaxed));
                self.x.menu = id.map(|id| (id, Point::new(cx, cy)));
            }
            XMsg::Do(m) => {
                self.x.menu = None;
                return self.update(*m);
            }
            XMsg::OpenGuild(g) => {
                if let Some(ch) = self.first_channel(&g) {
                    return self.open_view(View::Channel(g, ch));
                }
            }
        }
        Task::none()
    }

    /// Visões de teste `…-reply` (responde à última mensagem de outra pessoa com
    /// `CARILLON_TEST_SAY`) e `…-select` (abre a seleção nela).
    pub(crate) fn extras_test(&mut self, v: &str) -> Task<Msg> {
        let me = self.node.as_ref().and_then(|n| n.user_id());
        let last = self
            .messages
            .iter()
            .rev()
            .find(|m| !m.outgoing && if std::env::var("CARILLON_TEST_REPLY_FILE").is_ok() { m.file.is_some() } else { !m.body.is_empty() })
            .map(|m| m.id)
            .or_else(|| self.gmessages.iter().rev().find(|m| Some(m.author) != me && !m.body.is_empty()).map(|m| m.id));
        if v.ends_with("-join") {
            let code = self.messages.iter().find_map(|m| invite_codes(&m.body).into_iter().next().map(|c| c.0));
            return code.map(|c| Task::done(Msg::X(XMsg::Join(c)))).unwrap_or_else(Task::none);
        }
        let Some(id) = last else { return Task::none() };
        if v.ends_with("-reply") {
            let say = std::env::var("CARILLON_TEST_SAY").unwrap_or_else(|_| "Bora!".into());
            let t = self.update_extras(XMsg::Reply(Some(id)));
            self.composer = say;
            if v.ends_with("send-reply") {
                return Task::batch([t, self.update(Msg::Send)]);
            }
            return t;
        }
        // aplicados na hora (antes do 1º quadro): a janela de teste fica num espaço de
        // trabalho escondido e o Wayland não redesenha depois, então a foto não mudaria
        if v.ends_with("-image") {
            let p = self.messages.iter().rev().chain(std::iter::empty()).find_map(|m| m.file_path.clone().filter(|p| self.media.contains_key(p)))
                .or_else(|| self.gmessages.iter().rev().find_map(|m| m.file_path.clone().filter(|p| self.media.contains_key(p))));
            return self.update_extras(XMsg::ViewImage(p));
        }
        if v.ends_with("-menu") {
            let (_, h) = unpack(WIN.load(Ordering::Relaxed));
            set_cursor(Point::new(420.0, if h > 0.0 { h - 120.0 } else { 600.0 }));
            return self.update_extras(XMsg::Menu(Some(id)));
        }
        if v.ends_with("-scroll") {
            let t = self.update_extras(XMsg::Select(Some(id)));
            return Task::batch([t, self.update_extras(XMsg::SelectAction(text_editor::Action::Scroll { lines: -20 }))]);
        }
        if v.ends_with("-select") {
            let any = self.messages.iter().rev().find(|m| !m.body.is_empty()).map(|m| m.id).or_else(|| self.gmessages.iter().rev().find(|m| !m.body.is_empty()).map(|m| m.id));
            return self.update_extras(XMsg::Select(any.or(Some(id))));
        }
        Task::none()
    }

    /// Texto de uma mensagem da conversa aberta.
    fn message_body(&self, id: &MsgId) -> Option<String> {
        if let Some(m) = self.messages.iter().find(|m| m.id == *id) {
            return Some(without_invites(&m.body).unwrap_or_else(|| m.body.clone()));
        }
        let m = self.gmessages.iter().find(|m| m.id == *id)?;
        let body = without_invites(&m.body).unwrap_or_else(|| m.body.clone());
        // menções aparecem como @apelido, igual ao texto normal
        let Some(View::Channel(g, _)) = self.view else { return Some(body) };
        let Some(s) = self.node.as_ref().and_then(|n| n.guild(&g)) else { return Some(body) };
        let mut out = String::new();
        let mut last = 0;
        for (a, b, u) in s.mentions(&body) {
            out.push_str(&body[last..a]);
            out.push_str(&format!("@{}", s.name_of(&u)));
            last = b;
        }
        out.push_str(&body[last..]);
        Some(out)
    }

    /// Foto em tamanho grande, por cima de tudo (clique fora ou Esc fecha).
    pub(crate) fn image_viewer(&self) -> Option<Element<'_, Msg>> {
        let (p, h, iw, ih) = self.x.viewer.as_ref()?;
        let (ww, wh) = unpack(WIN.load(Ordering::Relaxed));
        let (ww, wh) = if ww > 0.0 { (ww, wh) } else { (1180.0, 760.0) };
        let s = (ww * 0.85 / iw).min((wh * 0.78) / ih).min(2.0);
        let (w, hh) = (iw * s, ih * s);
        let still = self.media.get(p).map(|x| x.0.clone()).unwrap_or_else(|| h.clone());
        let pic: Element<_> = if crate::fun_ui::is_gif(p) {
            self.chat_image(p, &still).width(w).height(hh).into()
        } else {
            image(h.clone()).width(w).height(hh).filter_method(image::FilterMethod::Linear).into()
        };
        let name = std::path::Path::new(p).file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let bar = row![
            text(name).size(13).color(MUTED).wrapping(text::Wrapping::None),
            text(format!("{}×{}", *iw as u32, *ih as u32)).size(12).color(FAINT),
            space().width(Length::Fill),
            button(row![icon(&ICONS.maximize, 14.0, TEXT), text("Abrir no visualizador").size(13).color(TEXT)].spacing(6).align_y(Alignment::Center))
                .padding([6, 10])
                .style(btn_secondary)
                .on_press(Msg::OpenPath(std::path::PathBuf::from(p))),
            button(icon(&ICONS.x, 18.0, TEXT)).padding(6).style(btn_ghost).on_press(Msg::X(XMsg::ViewImage(None))),
        ]
        .spacing(10)
        .align_y(Alignment::Center)
        .width(w.max(360.0));
        let card = column![bar, iced::widget::opaque(container(pic).style(panel(iced::Color::BLACK, 8.0)).clip(true))].spacing(8).align_x(Alignment::Center);
        Some(
            iced::widget::mouse_area(container(iced::widget::opaque(card)).center(Length::Fill).style(crate::style::backdrop))
                .on_press(Msg::X(XMsg::ViewImage(None)))
                .into(),
        )
    }

    /// Quem escreveu e o trecho da mensagem `id` da conversa aberta.
    pub(crate) fn quote_of(&self, id: &MsgId) -> Option<(String, String)> {
        if let Some(m) = self.messages.iter().find(|m| m.id == *id) {
            let nick = if m.outgoing {
                self.me_nick.clone()
            } else {
                self.friend(&m.peer).map(|f| f.nick.clone()).unwrap_or_default()
            };
            let body = if m.deleted {
                "mensagem apagada".into()
            } else if m.body.is_empty() {
                m.file.as_ref().map(|f| format!("📎 {}", f.name)).unwrap_or_default()
            } else {
                snippet(&m.body, 90)
            };
            return Some((nick, body));
        }
        let m = self.gmessages.iter().find(|m| m.id == *id)?;
        let View::Channel(g, _) = self.view? else { return None };
        let s = self.node.as_ref()?.guild(&g)?;
        let body = if m.body.is_empty() {
            m.file.as_ref().map(|f| format!("📎 {}", f.name)).unwrap_or_default()
        } else {
            snippet(&m.body, 90)
        };
        Some((s.name_of(&m.author), body))
    }

    /// Citação no estilo do WhatsApp acima de uma resposta: barra colorida, nome, trecho
    /// e miniatura se a original for uma imagem.
    pub(crate) fn reply_quote(&self, reply: &MsgId, color: Color) -> Element<'_, Msg> {
        let (nick, body) = self.quote_of(reply).unwrap_or_else(|| (String::new(), "Mensagem anterior (fora do histórico carregado)".into()));
        let thumb = self.quote_thumb(reply);
        let mut inner = row![
            container(space().width(4).height(40)).style(move |_| container::Style {
                background: Some(color.into()),
                border: iced::Border { radius: 2.0.into(), ..Default::default() },
                ..Default::default()
            }),
            column![
                text(nick).size(13).font(ui::SEMIBOLD).color(color).wrapping(text::Wrapping::None),
                text(body).size(13).color(MUTED).wrapping(text::Wrapping::WordOrGlyph),
            ]
            .spacing(2)
            .padding([6, 0])
            .width(Length::Fill),
        ]
        .spacing(10)
        .height(Length::Shrink);
        if let Some(h) = thumb {
            inner = inner.push(image(h).width(48).height(48).content_fit(iced::ContentFit::Cover).border_radius(6.0));
        }
        container(inner.align_y(Alignment::Center))
            .padding(iced::Padding { top: 0.0, bottom: 0.0, left: 0.0, right: 6.0 })
            .max_width(460)
            .height(Length::Shrink)
            .style(|_| container::Style {
                background: Some(Color { a: 0.05, ..Color::WHITE }.into()),
                border: iced::Border { radius: 6.0.into(), ..Default::default() },
                ..Default::default()
            })
            .clip(true)
            .into()
    }

    /// Miniatura da mensagem citada, se for imagem já carregada.
    fn quote_thumb(&self, id: &MsgId) -> Option<image::Handle> {
        let path = self
            .messages
            .iter()
            .find(|m| m.id == *id)
            .and_then(|m| m.file_path.clone())
            .or_else(|| self.gmessages.iter().find(|m| m.id == *id).and_then(|m| m.file_path.clone()))?;
        self.media.get(&path).map(|(h, _, _)| h.clone())
    }

    /// Menu do botão direito numa mensagem.
    pub(crate) fn context_menu(&self) -> Option<Element<'_, Msg>> {
        let (id, at) = self.x.menu?;
        let me = self.node.as_ref().and_then(|n| n.user_id());
        let (body, can_edit, can_delete) = if let Some(m) = self.messages.iter().find(|m| m.id == id) {
            (m.body.clone(), false, m.outgoing && !m.deleted)
        } else {
            let m = self.gmessages.iter().find(|m| m.id == id)?;
            let mine = Some(m.author) == me;
            let moderator = match (self.view, me) {
                (Some(View::Channel(g, _)), Some(me)) => self
                    .node
                    .as_ref()
                    .and_then(|n| n.guild(&g))
                    .is_some_and(|s| s.perms(&me) & carillon_core::guild::perm::MANAGE_MESSAGES != 0),
                _ => false,
            };
            (m.body.clone(), mine && !m.body.is_empty(), mine || moderator)
        };
        let item = |ic: &iced::widget::svg::Handle, label: &'static str, color: Color, m: Msg| -> Element<'static, Msg> {
            button(row![icon(ic, 16.0, color), text(label).size(14).color(color)].spacing(10).align_y(Alignment::Center))
                .width(Length::Fill)
                .padding([7, 10])
                .style(btn_ghost)
                .on_press(Msg::X(XMsg::Do(Box::new(m))))
                .into()
        };
        let mut col = column![item(&ICONS.reply, "Responder", TEXT, Msg::X(XMsg::Reply(Some(id))))].spacing(2);
        if !body.is_empty() {
            col = col.push(item(&ICONS.copy, "Copiar texto", TEXT, Msg::CopyText(body.clone())));
        }
        if can_edit {
            col = col.push(item(&ICONS.pencil, "Editar", TEXT, Msg::G(crate::guild_ui::GMsg::Edit(id))));
        }
        if can_delete {
            col = col.push(item(&ICONS.trash, "Apagar", BAD, Msg::Delete(id)));
        }
        // abre no cursor (canto de cima à esquerda); só sobe o necessário para caber
        let items = 1 + if body.is_empty() { 0 } else { 1 } + can_edit as usize + can_delete as usize;
        let (w, h) = unpack(WIN.load(Ordering::Relaxed));
        let (mw, mh) = (210.0, items as f32 * 34.0 + 16.0);
        let x = if w > 0.0 { at.x.min(w - mw - 8.0).max(0.0) } else { at.x };
        let y = if h > 0.0 { at.y.min(h - mh - 8.0).max(0.0) } else { at.y };
        let menu = container(col).width(mw).padding(6).style(crate::style::modal_card);

        Some(
            iced::widget::mouse_area(
                container(iced::widget::opaque(menu))
                    .padding(iced::Padding { top: y, left: x, right: 0.0, bottom: 0.0 })
                    .width(Length::Fill)
                    .height(Length::Fill),
            )
            .on_press(Msg::X(XMsg::Menu(None)))
            .on_right_press(Msg::X(XMsg::Menu(None)))
            .into(),
        )
    }

    /// Barra "Respondendo a fulano" em cima da caixa de texto.
    pub(crate) fn reply_bar(&self) -> Option<Element<'_, Msg>> {
        let id = self.x.replying?;
        let (nick, body) = self.quote_of(&id)?;
        Some(
            container(
                row![
                    icon(&ICONS.reply, 14.0, MUTED),
                    text("Respondendo a").size(13).color(MUTED),
                    text(nick).size(13).font(ui::SEMIBOLD).color(TEXT),
                    container(text(body).size(13).color(FAINT).wrapping(text::Wrapping::None)).width(Length::Fill).clip(true),
                    button(icon(&ICONS.x, 14.0, MUTED)).padding(4).style(btn_ghost).on_press(Msg::X(XMsg::Reply(None))),
                ]
                .spacing(6)
                .align_y(Alignment::Center),
            )
            .padding([4, 10])
            .into(),
        )
    }

    /// Corpo em modo de seleção (no lugar do texto da mensagem `id`), se for o caso.
    pub(crate) fn selectable_body(&self, id: &MsgId) -> Option<Element<'_, Msg>> {
        let (sid, content) = self.x.selecting.as_ref()?;
        if sid != id {
            return None;
        }
        // parece o texto normal. Sem altura máxima: dentro da rolagem ela fica infinita e
        // aí o editor não segura a roda do mouse (a conversa continua rolando por cima dele)
        let ed = text_editor(content)
            .on_action(|a| Msg::X(XMsg::SelectAction(a)))
            .size(15)
            .line_height(1.4)
            .padding(0)
            .height(Length::Shrink)
            .wrapping(text::Wrapping::WordOrGlyph)
            .style(crate::style::editor_select);
        Some(ed.into())
    }

    /// Botões de responder e selecionar para a barra de ações da mensagem.
    pub(crate) fn extra_actions(&self, id: MsgId, has_text: bool) -> Vec<Element<'_, Msg>> {
        let tip = |e: iced::widget::Button<'static, Msg>, t: &'static str| -> Element<'static, Msg> {
            tooltip(e, container(text(t).size(12)).padding([4, 8]).style(toast), tooltip::Position::Top).into()
        };
        let _ = has_text;
        vec![tip(button(icon(&ICONS.reply, 15.0, MUTED)).padding(6).style(btn_ghost).on_press(Msg::X(XMsg::Reply(Some(id)))), "Responder")]
    }

    /// Pede/atualiza as prévias dos convites que aparecem nas mensagens abertas.
    pub(crate) fn refresh_invites(&mut self) {
        let Some(n) = &self.node else { return };
        let bodies: Vec<String> = self
            .messages
            .iter()
            .filter(|m| !m.deleted)
            .map(|m| m.body.clone())
            .chain(self.gmessages.iter().map(|m| m.body.clone()))
            .filter(|b| b.contains("SRV") || b.contains("srv"))
            .collect();
        let mut seen = Vec::new();
        for b in bodies {
            for (code, inv) in invite_codes(&b) {
                seen.push(inv.guild);
                if let Some(p) = n.guild_preview(&code) {
                    let same = self.x.invites.get(&inv.guild).is_some_and(|(old, _)| *old == p);
                    if !same {
                        let h = (!p.icon.is_empty()).then(|| image::Handle::from_bytes(p.icon.clone()));
                        self.x.invites.insert(inv.guild, (p, h));
                    }
                }
            }
        }
        self.x.invites.retain(|g, _| seen.contains(g));
    }

    /// Cartões dos convites citados no texto.
    pub(crate) fn invite_cards(&self, body: &str) -> Option<Element<'_, Msg>> {
        if !(body.contains("SRV") || body.contains("srv")) {
            return None;
        }
        let codes = invite_codes(body);
        if codes.is_empty() {
            return None;
        }
        let mut col = column![].spacing(8);
        for (code, inv) in codes {
            col = col.push(self.invite_card(code, &inv));
        }
        Some(col.into())
    }

    fn invite_card(&self, code: String, inv: &GuildInvite) -> Element<'_, Msg> {
        let n = self.node.as_ref();
        let joined = self.guilds.iter().any(|g| g.id == inv.guild);
        let mine = n.is_some_and(|n| inv.peer.addr.id == n.id());
        let pv = self.x.invites.get(&inv.guild);
        let name = pv.map(|(p, _)| p.name.clone()).unwrap_or_else(|| inv.name.clone());
        let icon_el: Element<_> = match pv.and_then(|(_, h)| h.clone()) {
            Some(h) => image(h).width(56).height(56).border_radius(14.0).into(),
            None => container(text(name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default()).size(24).font(ui::BOLD).color(TEXT))
                .center_x(56)
                .center_y(56)
                .style(panel(CARD2, 14.0))
                .into(),
        };
        let mut info = column![
            text("CONVITE PARA UMA GUILDA").size(11).font(ui::SEMIBOLD).color(FAINT),
            text(name.clone()).size(17).font(ui::BOLD).color(TEXT).wrapping(text::Wrapping::WordOrGlyph),
        ]
        .spacing(3);
        match pv {
            Some((p, _)) => {
                if !p.about.trim().is_empty() {
                    info = info.push(text(p.about.clone()).size(13).color(MUTED).wrapping(text::Wrapping::WordOrGlyph));
                }
                info = info.push(
                    row![
                        container(space().width(8).height(8)).style(panel(GOOD, 4.0)),
                        text(format!("{} online", p.online)).size(12).color(MUTED),
                        container(space().width(8).height(8)).style(panel(FAINT, 4.0)),
                        text(format!("{} {}", p.members, if p.members == 1 { "membro" } else { "membros" })).size(12).color(MUTED),
                    ]
                    .spacing(6)
                    .align_y(Alignment::Center),
                );
            }
            None => info = info.push(text("Buscando informações com quem convidou…").size(12).color(FAINT)),
        }
        let valid = pv.is_none_or(|(p, _)| p.valid);
        let btn: Element<_> = if joined {
            button(text("Abrir").size(13).font(ui::SEMIBOLD)).padding([8, 16]).style(btn_secondary).on_press(Msg::X(XMsg::OpenGuild(inv.guild))).into()
        } else if !valid {
            container(text("Convite expirado").size(12).color(FAINT)).padding([8, 4]).into()
        } else if mine {
            space().into()
        } else {
            button(text("Entrar").size(13).font(ui::SEMIBOLD).color(ACCENT_INK)).padding([8, 18]).style(btn_primary).on_press(Msg::X(XMsg::Join(code))).into()
        };
        container(row![icon_el, info.width(Length::Fill), btn].spacing(14).align_y(Alignment::Center))
            .padding(14)
            .max_width(460)
            .style(card)
            .into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn acha_convites_no_texto() {
        assert!(invite_codes("oi, tudo bem? SRVxyz não é código").is_empty());
        assert!(without_invites("sem convite").is_none());
        assert_eq!(snippet("linha 1\n  linha 2", 100), "linha 1 linha 2");
        assert_eq!(snippet("abcdef", 3), "abc…");
    }
}
