//! Amigo de teste sem interface: aceita pedidos e responde mensagens.
//!
//! ```sh
//! CARILLON_DATA_DIR=/tmp/bot cargo run -p carillon-core --example bot -- "Sininho"
//! ```
//! Imprime o código de amizade; cole no Carillon para adicionar.
//! `BOT_ADD=<código>` faz o bot mandar o pedido em vez de esperar.
//! `BOT_IMAGE=<arquivo>` envia esse arquivo quando a amizade começa.

use std::time::Duration;

use carillon_core::{Config, Event, FriendState, Node};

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
            Event::Presence { peer, online } => {
                eprintln!("{} {}", peer.fmt_short(), if online { "online" } else { "offline" });
            }
            _ => {}
        }
    }
    Ok(())
}
