//! Amigo de teste sem interface: aceita pedidos e responde mensagens.
//!
//! ```sh
//! CARILLON_DATA_DIR=/tmp/bot cargo run -p carillon-core --example bot -- "Sininho"
//! ```
//! Imprime o código de amizade; cole no Carillon para adicionar.
//! `BOT_ADD=<código>` faz o bot mandar o pedido em vez de esperar.
//! `BOT_IMAGE=<arquivo>` envia esse arquivo quando a amizade começa.
//! Guildas: `BOT_GUILD_CREATE=<nome>` funda (e grava o convite em `BOT_INVITE_OUT`),
//! `BOT_GUILD_JOIN=<SRV…>` entra, `BOT_GUILD_SAY=a|b|c` fala no primeiro canal,
//! `BOT_GUILD_MOD=<apelido>` (no dono) dá o cargo Moderação a essa pessoa.

use std::time::Duration;

use carillon_core::{
    Config, Event, FriendState, Node,
    guild::{GuildId, perm},
};

fn guild_say(n: &Node, g: GuildId, lines: String, image: Option<String>) {
    let n = n.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let Some(ch) = n.guild(&g).and_then(|s| s.text_channels().next().map(|c| c.id)) else { return };
        for line in lines.split('|').filter(|l| !l.is_empty()) {
            n.guild_typing(&g, &ch);
            tokio::time::sleep(Duration::from_millis(1800)).await;
            let _ = n.guild_send(&g, &ch, line, None);
        }
        if let Some(p) = image {
            let _ = n.guild_send_file(&g, &ch, p.into(), "a vista da janela da taverna").await;
        }
    });
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let nick = std::env::args().nth(1).unwrap_or_else(|| "Sininho".into());
    let (node, mut rx) = Node::start(Config::from_env()).await?;
    if !node.has_account() {
        let phrase = std::env::var("BOT_PHRASE").unwrap_or_else(|_| carillon_core::new_phrase());
        node.create_account(&phrase, false)?;
    }
    node.set_profile(&nick, None)?;
    if let Ok(p) = std::env::var("BOT_AVATAR") {
        node.set_profile(&nick, Some(carillon_core::make_avatar(p.as_ref())?))?;
    }
    node.set_onboarded()?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    println!("{}", node.my_code());
    if let Ok(code) = std::env::var("BOT_ADD") {
        match node.add_friend(&code) {
            Ok(msg) => eprintln!("{msg}"),
            Err(e) => eprintln!("add: {e:#}"),
        }
    }
    let image = std::env::var("BOT_IMAGE").ok();
    let silent = std::env::var("BOT_SILENT").is_ok();
    let say = std::env::var("BOT_GUILD_SAY").unwrap_or_default();
    let modr = std::env::var("BOT_GUILD_MOD").ok();
    if let Ok(name) = std::env::var("BOT_GUILD_CREATE") {
        let g = node.create_guild(&name)?;
        let s = node.guild(&g).unwrap();
        if let Some(c) = s.text_channels().find(|c| c.name == "geral") {
            node.upsert_channel(&g, Some(c.id), "geral", "Conversa livre. Sejam gentis 🔔", false)?;
        }
        node.upsert_channel(&g, None, "memes", "", false)?;
        node.upsert_channel(&g, None, "Taverna (voz)", "", true)?;
        node.upsert_role(&g, None, "Moderação", 0x5fd39a, perm::KICK | perm::MANAGE_MESSAGES | perm::EVERYONE_DEFAULT)?;
        node.upsert_role(&g, None, "Bardos", 0x8b7cf6, perm::EVERYONE_DEFAULT)?;
        let code = node.create_invite(&g, None)?;
        if let Ok(out) = std::env::var("BOT_INVITE_OUT") {
            std::fs::write(out, &code)?;
        }
        guild_say(&node, g, say.clone(), None);
    }
    if let Ok(code) = std::env::var("BOT_GUILD_JOIN") {
        match node.join_guild(&code) {
            Ok(name) => eprintln!("entrando em {name}"),
            Err(e) => eprintln!("join: {e:#}"),
        }
    }
    while let Some(e) = rx.recv().await {
        match e {
            Event::FriendsChanged => {
                for f in node.friends() {
                    if f.state == FriendState::Incoming {
                        eprintln!("aceitando {}", f.nick);
                        node.accept_friend(&f.id)?;
                        if !silent {
                            let (n, nick, image) = (node.clone(), nick.clone(), image.clone());
                            tokio::spawn(async move {
                                tokio::time::sleep(Duration::from_millis(1500)).await;
                                let _ = n.send_text(&f.id, &format!("Oi, {}! Eu sou o {nick}, um amigo de teste. Me manda qualquer coisa que eu respondo 🔔", f.nick));
                                if let Some(p) = image {
                                    tokio::time::sleep(Duration::from_millis(800)).await;
                                    let _ = n.send_file(&f.id, p.into(), "olha que bonito esse pôr do sol").await;
                                }
                            });
                        }
                    }
                }
            }
            Event::Notice(s) if s.starts_with("Agora você e") => {
                if let (Ok(say), Some(f)) = (
                    std::env::var("BOT_SAY"),
                    node.friends().into_iter().find(|f| f.state == FriendState::Friend),
                ) {
                    let n = node.clone();
                    tokio::spawn(async move {
                        tokio::time::sleep(Duration::from_millis(5000)).await;
                        for line in say.split('|') {
                            let _ = n.send_text(&f.id, line);
                            tokio::time::sleep(Duration::from_millis(3500)).await;
                        }
                    });
                }
            }
            Event::Message { peer, id, new: true } => {
                let Some(m) = node.message(&id) else { continue };
                if m.outgoing || silent || m.body.starts_with("Você disse") {
                    continue;
                }
                eprintln!("<- {}", m.body);
                let n = node.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(600)).await;
                    n.typing(&peer);
                    tokio::time::sleep(Duration::from_millis(1400)).await;
                    let reply = if let Some(f) = &m.file {
                        format!("Recebi o arquivo \"{}\" ({} bytes) 📎", f.name, f.size)
                    } else {
                        format!("Você disse: \"{}\"", m.body)
                    };
                    let _ = n.send_text(&peer, &reply);
                });
            }
            Event::Joined(r) => {
                eprintln!("guilda: {r:?}");
                if let Ok((g, _)) = r {
                    guild_say(&node, g, say.clone(), if silent { None } else { image.clone() });
                }
            }
            Event::Guild { id } => {
                if let (Some(want), Some(s)) = (&modr, node.guild(&id))
                    && let Some(r) = s.roles.iter().find(|r| r.name == "Moderação")
                {
                    for m in s.members.values() {
                        if &m.nick == want && !m.roles.contains(&r.id) {
                            eprintln!("moderação para {want}");
                            let _ = node.set_member_roles(&id, &m.user, vec![r.id]);
                        }
                    }
                    let bardos = s.roles.iter().find(|r| r.name == "Bardos").map(|r| r.id);
                    for m in s.members.values() {
                        if m.nick == "Sininho" && let Some(b) = bardos && !m.roles.contains(&b) {
                            let _ = node.set_member_roles(&id, &m.user, vec![b]);
                        }
                    }
                }
            }
            Event::GuildMessage { guild, channel, id, new: true } if !silent => {
                let Some(m) = node.guild_message(&id) else { continue };
                if Some(m.author) == node.user_id() || !m.body.contains('?') {
                    continue;
                }
                let n = node.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(1200)).await;
                    let who = n.guild(&guild).and_then(|s| s.handle_of(&m.author).map(str::to_string)).unwrap_or_default();
                    let _ = n.guild_send(&guild, &channel, &format!("Boa pergunta, @{who}! 🔔"), None);
                });
            }
            Event::Presence { peer, online } => {
                eprintln!("{} {}", peer.fmt_short(), if online { "online" } else { "offline" });
            }
            _ => {}
        }
    }
    Ok(())
}
