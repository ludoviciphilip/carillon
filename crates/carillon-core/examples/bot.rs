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
//! Voz: `BOT_VOICE=1` entra no primeiro canal de voz falando sílabas sintéticas
//! (`BOT_VOICE_MUTED=1` entra mudo), `BOT_CALL=1` liga para o primeiro amigo,
//! `BOT_ANSWER=1` atende chamadas, `BOT_RECORD=<arquivo.raw>` grava o que ouviu
//! (f32 48 kHz mono) ao sair com Ctrl+C/kill.
//! Tela: `BOT_SCREEN=1` transmite um padrão de teste 1080p depois de entrar na sala;
//! `BOT_WATCH=1` assiste a primeira transmissão que aparecer e conta os quadros.
//! Câmera: `BOT_CAMERA=1` liga uma câmera de teste (rosto sintético) ao entrar na sala.
//! Assistir junto: `BOT_PARTY=<id do YouTube>` coloca o vídeo para a sala ao entrar
//! (`BOT_PARTY_TITLE`, `BOT_PARTY_MS` = duração).

use std::time::Duration;

use carillon_core::{
    Config, Event, FriendState, Node,
    guild::{GuildId, perm},
};

fn fake_speech() -> Vec<f32> {
    let r = 48_000usize;
    (0..r * 3)
        .map(|i| {
            let t = i as f32 / r as f32;
            let syl = (t * 3.3).fract();
            let env = if syl < 0.55 { (syl / 0.55 * std::f32::consts::PI).sin() } else { 0.0 };
            let f0 = 170.0 + 30.0 * (t * 1.7).sin();
            env * (1..7).map(|h| (0.32 / h as f32) * (std::f32::consts::TAU * f0 * h as f32 * t).sin()).sum::<f32>()
        })
        .collect()
}

/// Motor de voz do robô (sem dispositivos).
fn voice_engine(n: &Node) -> carillon_voice::Engine {
    use carillon_voice::*;
    let input = if std::env::var("BOT_VOICE_MUTED").is_ok() { Input::Silence } else { Input::Samples(std::sync::Arc::new(fake_speech())) };
    let n2 = n.clone();
    let e = Engine::start(
        Config {
            input,
            output: Output::Null { record: std::env::var("BOT_RECORD").is_ok() },
            capture: CaptureOpts { noise_suppression: false, ..Default::default() },
            volume: 1.0,
        },
        move |p| n2.voice_send(&p),
    )
    .expect("motor de voz");
    let e2 = e.clone();
    n.set_voice_sink(Some(std::sync::Arc::new(move |u: carillon_core::EndpointId, p: &[u8]| e2.push(*u.as_bytes(), p))));
    if std::env::var("BOT_VOICE_MUTED").is_ok() {
        n.voice_set_flags(true, false);
    }
    e
}

/// Transmite o padrão de teste.
fn screen_share(n: &Node) -> carillon_screen::Sharer {
    use carillon_screen::*;
    let n2 = n.clone();
    // BOT_SCREEN=static: tela parada (uma imagem só, como o Windows sem nada mudando)
    let src = if std::env::var("BOT_SCREEN").as_deref() == Ok("static") {
        Source::TestStatic { width: 1920, height: 1080 }
    } else {
        Source::TestPattern { width: 1920, height: 1080 }
    };
    let s = Sharer::start(src, Quality::default(), move |e| {
        if n2.screen_sharing().is_none() {
            let r = n2.screen_start(carillon_core::ScreenInfo { width: e.width, height: e.height, fps: 30 });
            eprintln!("tela ao vivo: {r:?}");
        }
        let r = n2.screen_send(e.seq, e.key, e.data);
        Feedback { want_key: r.want_key, congested: r.congested }
    })
    .expect("transmitir");
    // como a interface faz no Tick: quem entrou pede quadro-chave mesmo sem imagem nova
    let (n3, key) = (n.clone(), s.key_requester());
    std::thread::spawn(move || loop {
        std::thread::sleep(Duration::from_millis(500));
        if n3.media_needs_key(carillon_core::MediaKind::Screen) {
            key();
        }
    });
    s
}

fn camera_share(n: &Node) -> carillon_screen::Sharer {
    use carillon_screen::*;
    let n2 = n.clone();
    Sharer::start(Source::TestCamera, Quality::CAMERA, move |e| {
        if n2.media_sharing(carillon_core::MediaKind::Camera).is_none() {
            let r = n2.media_start(carillon_core::MediaKind::Camera, carillon_core::ScreenInfo { width: e.width, height: e.height, fps: 30 });
            eprintln!("câmera ligada: {r:?}");
        }
        let r = n2.media_send(carillon_core::MediaKind::Camera, e.seq, e.key, e.data);
        Feedback { want_key: r.want_key, congested: r.congested }
    })
    .expect("câmera")
}

fn guild_say(n: &Node, g: GuildId, lines: String, image: Option<String>) {
    let n = n.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(2500)).await;
        let Some(ch) = n.guild(&g).and_then(|s| s.text_channels().next().map(|c| c.id)) else { return };
        for line in lines.split('|').filter(|l| !l.is_empty()) {
            n.guild_typing(&g, &ch);
            tokio::time::sleep(Duration::from_millis(1800)).await;
            let _ = n.guild_send(&g, &ch, &line.replace("\\n", "\n"), None);
        }
        if let Some(p) = image {
            let _ = n.guild_send_file(&g, &ch, p.into(), "a vista da janela da taverna").await;
        }
    });
}

static RECORDER: std::sync::OnceLock<std::sync::Arc<std::sync::Mutex<Option<carillon_voice::Engine>>>> =
    std::sync::OnceLock::new();

fn set_recorder(e: &Option<carillon_voice::Engine>) {
    if let (Some(slot), Some(e)) = (RECORDER.get(), e) {
        *slot.lock().unwrap() = Some(e.clone());
    }
}

static INVITE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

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
    let mut engine: Option<carillon_voice::Engine> = None;
    let want_voice = std::env::var("BOT_VOICE").is_ok();
    let want_call = std::env::var("BOT_CALL").is_ok();
    let answer = std::env::var("BOT_ANSWER").is_ok();
    let want_screen = std::env::var("BOT_SCREEN").is_ok();
    let want_watch = std::env::var("BOT_WATCH").is_ok();
    let mut sharer: Option<carillon_screen::Sharer> = None;
    let want_camera = std::env::var("BOT_CAMERA").is_ok();
    let mut camera: Option<carillon_screen::Sharer> = None;
    let mut viewer: Option<std::sync::Arc<carillon_screen::Viewer>> = None;
    if let Ok(path) = std::env::var("BOT_RECORD") {
        // grava o que ouviu de tempos em tempos
        let slot: std::sync::Arc<std::sync::Mutex<Option<carillon_voice::Engine>>> = Default::default();
        RECORDER.set(slot.clone()).ok();
        std::thread::spawn(move || loop {
            std::thread::sleep(Duration::from_secs(1));
            if let Some(e) = slot.lock().unwrap().as_ref() {
                let v = e.recorded();
                let bytes: Vec<u8> = v.iter().flat_map(|s| s.to_le_bytes()).collect();
                let _ = std::fs::write(&path, bytes);
            }
        });
    }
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
        // BOT_SAY pode citar o convite com {convite}
        let _ = INVITE.set(code.clone());
        guild_say(&node, g, say.clone(), None);
    }
    // BOT_GUILD_BURST=N: manda N mensagens numeradas de uma vez no 1º canal (testes de rolagem)
    if let Ok(k) = std::env::var("BOT_GUILD_BURST").map(|s| s.parse::<usize>().unwrap_or(0)) {
        let n = node.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let Some(g) = n.guilds().first().map(|s| s.id) else { return };
            let Some(ch) = n.guild(&g).and_then(|s| s.text_channels().next().map(|c| c.id)) else { return };
            for i in 1..=k {
                let _ = n.guild_send(&g, &ch, &format!("mensagem de teste nº {i}"), None);
                tokio::time::sleep(Duration::from_millis(15)).await;
            }
            eprintln!("rajada: {k} mensagens");
        });
    }
    // BOT_GUILD_FILES="a.jpg;b.gif": manda esses arquivos no 1º canal da 1ª guilda (testes de memória)
    if let Ok(files) = std::env::var("BOT_GUILD_FILES") {
        let n = node.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            let Some(g) = n.guilds().first().map(|s| s.id) else { return };
            let Some(ch) = n.guild(&g).and_then(|s| s.text_channels().next().map(|c| c.id)) else { return };
            for f in files.split(';').filter(|f| !f.is_empty()) {
                eprintln!("arquivo {f}: {:?}", n.guild_send_file(&g, &ch, f.into(), "").await.map(|_| ()));
            }
        });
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
                            let line = line.replace("{convite}", INVITE.get().map(|s| s.as_str()).unwrap_or(""));
                            let _ = n.send_text(&f.id, &line);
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
                    if want_voice
                        && let Some(c) = node.guild(&g).and_then(|s| s.channels.iter().find(|c| c.voice).map(|c| c.id))
                    {
                        engine.get_or_insert_with(|| voice_engine(&node));
                        set_recorder(&engine);
                        match node.voice_join(carillon_core::Room::Channel(g, c)) {
                            Ok(()) => eprintln!("na sala de voz"),
                            Err(e) => eprintln!("voz: {e:#}"),
                        }
                    }
                }
            }
            Event::Voice => {
                if answer
                    && let Some((u, room)) = node.voice_ringing().first().copied()
                {
                    eprintln!("atendendo {}", u.fmt_short());
                    engine.get_or_insert_with(|| voice_engine(&node));
                    set_recorder(&engine);
                    let _ = node.voice_join(room);
                    if want_screen && sharer.is_none() {
                        sharer = Some(screen_share(&node));
                    }
                    if want_camera && camera.is_none() {
                        camera = Some(camera_share(&node));
                    }
                    if let Ok(id) = std::env::var("BOT_PARTY")
                        && node.party().is_none()
                    {
                        let n = node.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            let music = std::env::var("BOT_PARTY_MUSIC").is_ok();
                            let item = |id: String, title: String, artist: &str, dur: u64| carillon_core::PartyItem {
                                id,
                                title,
                                artist: artist.into(),
                                duration_ms: dur,
                                added_by: *n.user_id().unwrap().as_bytes(),
                            };
                            // BOT_PARTY_QUEUE="id|título|artista|ms;..." põe mais na fila
                            let queue = std::env::var("BOT_PARTY_QUEUE")
                                .unwrap_or_default()
                                .split(';')
                                .filter(|s| !s.is_empty())
                                .filter_map(|s| {
                                    let f: Vec<&str> = s.split('|').collect();
                                    Some(item(f.first()?.to_string(), f.get(1).unwrap_or(&"").to_string(), f.get(2).unwrap_or(&""), f.get(3).and_then(|x| x.parse().ok()).unwrap_or(200_000)))
                                })
                                .collect();
                            let v = carillon_core::PartyState {
                                kind: if music { carillon_core::PartyKind::Music } else { carillon_core::PartyKind::Video },
                                current: item(
                                    id,
                                    std::env::var("BOT_PARTY_TITLE").unwrap_or_else(|_| "Vídeo de teste".into()),
                                    &std::env::var("BOT_PARTY_ARTIST").unwrap_or_default(),
                                    std::env::var("BOT_PARTY_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(213_000),
                                ),
                                playing: true,
                                pos_ms: std::env::var("BOT_PARTY_POS").ok().and_then(|s| s.parse().ok()).unwrap_or(30_000),
                                queue,
                            };
                            eprintln!("assistir junto: {:?}", n.party_set(Some(v.clone())));
                            if std::env::var("BOT_PARTY_SCRIPT").is_ok() {
                                tokio::time::sleep(Duration::from_secs(10)).await;
                                let mut p = v.clone();
                                p.playing = false;
                                p.pos_ms = 40_000;
                                eprintln!("assistir junto: pausa em 40 s {:?}", n.party_set(Some(p.clone())));
                                tokio::time::sleep(Duration::from_secs(5)).await;
                                p.playing = true;
                                p.pos_ms = 100_000;
                                eprintln!("assistir junto: toca de 100 s {:?}", n.party_set(Some(p)));
                            }
                        });
                    }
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
            Event::Presence { online: true, .. } if want_voice && node.voice_state().room.is_none() && !node.guilds().is_empty() => {
                let s = node.guilds().into_iter().next().unwrap();
                if let Some(c) = s.channels.iter().find(|c| c.voice) {
                    engine.get_or_insert_with(|| voice_engine(&node));
                    set_recorder(&engine);
                    match node.voice_join(carillon_core::Room::Channel(s.id, c.id)) {
                        Ok(()) => eprintln!("na sala de voz"),
                        Err(e) => eprintln!("voz: {e:#}"),
                    }
                    if want_screen && sharer.is_none() {
                        sharer = Some(screen_share(&node));
                    }
                    if want_camera && camera.is_none() {
                        camera = Some(camera_share(&node));
                    }
                    if let Ok(id) = std::env::var("BOT_PARTY")
                        && node.party().is_none()
                    {
                        let n = node.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            let music = std::env::var("BOT_PARTY_MUSIC").is_ok();
                            let item = |id: String, title: String, artist: &str, dur: u64| carillon_core::PartyItem {
                                id,
                                title,
                                artist: artist.into(),
                                duration_ms: dur,
                                added_by: *n.user_id().unwrap().as_bytes(),
                            };
                            // BOT_PARTY_QUEUE="id|título|artista|ms;..." põe mais na fila
                            let queue = std::env::var("BOT_PARTY_QUEUE")
                                .unwrap_or_default()
                                .split(';')
                                .filter(|s| !s.is_empty())
                                .filter_map(|s| {
                                    let f: Vec<&str> = s.split('|').collect();
                                    Some(item(f.first()?.to_string(), f.get(1).unwrap_or(&"").to_string(), f.get(2).unwrap_or(&""), f.get(3).and_then(|x| x.parse().ok()).unwrap_or(200_000)))
                                })
                                .collect();
                            let v = carillon_core::PartyState {
                                kind: if music { carillon_core::PartyKind::Music } else { carillon_core::PartyKind::Video },
                                current: item(
                                    id,
                                    std::env::var("BOT_PARTY_TITLE").unwrap_or_else(|_| "Vídeo de teste".into()),
                                    &std::env::var("BOT_PARTY_ARTIST").unwrap_or_default(),
                                    std::env::var("BOT_PARTY_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(213_000),
                                ),
                                playing: true,
                                pos_ms: std::env::var("BOT_PARTY_POS").ok().and_then(|s| s.parse().ok()).unwrap_or(30_000),
                                queue,
                            };
                            eprintln!("assistir junto: {:?}", n.party_set(Some(v.clone())));
                            if std::env::var("BOT_PARTY_SCRIPT").is_ok() {
                                tokio::time::sleep(Duration::from_secs(10)).await;
                                let mut p = v.clone();
                                p.playing = false;
                                p.pos_ms = 40_000;
                                eprintln!("assistir junto: pausa em 40 s {:?}", n.party_set(Some(p.clone())));
                                tokio::time::sleep(Duration::from_secs(5)).await;
                                p.playing = true;
                                p.pos_ms = 100_000;
                                eprintln!("assistir junto: toca de 100 s {:?}", n.party_set(Some(p)));
                            }
                        });
                    }
                }
            }
            Event::Screen if want_watch && viewer.is_none() => {
                if let Some(room) = node.voice_state().room
                    && let Some(l) = node.screen_live(&room).into_iter().find(|l| !l.me)
                {
                    let v = std::sync::Arc::new(carillon_screen::Viewer::new());
                    let v2 = v.clone();
                    node.set_screen_sink(Some(std::sync::Arc::new(move |_, d: Vec<u8>| v2.push(d))));
                    if let Some(e) = engine.clone() {
                        // som da tela entra no mesmo mixer (gravado com BOT_RECORD)
                        node.set_screen_audio_sink(Some(std::sync::Arc::new(move |u: carillon_core::EndpointId, p: Vec<u8>| {
                            let mut k = *u.as_bytes();
                            k[0] ^= 0x5a;
                            e.push(k, &p);
                        })));
                    }
                    eprintln!("assistindo {}: {:?}", l.user.fmt_short(), node.screen_watch(Some(l.user)));
                    let v3 = v.clone();
                    let n3 = node.clone();
                    std::thread::spawn(move || loop {
                        std::thread::sleep(Duration::from_secs(2));
                        if v3.take_need_key() {
                            n3.screen_request_key();
                        }
                        let p = v3.take();
                        eprintln!("tela: {} quadros decodificados, {:.0} fps, {:?}", v3.decoded(), v3.fps(), p.map(|p| (p.width, p.height)));
                    });
                    viewer = Some(v);
                }
            }
            Event::Presence { peer, online: true } if want_call && node.voice_state().room.is_none() => {
                if let Some(me) = node.user_id()
                    && node.friend(&peer).is_some_and(|f| f.state == FriendState::Friend)
                {
                    eprintln!("ligando para {}", peer.fmt_short());
                    engine.get_or_insert_with(|| voice_engine(&node));
                    set_recorder(&engine);
                    let _ = node.voice_join(carillon_core::Room::dm(&me, &peer));
                    if want_screen && sharer.is_none() {
                        sharer = Some(screen_share(&node));
                    }
                    if want_camera && camera.is_none() {
                        camera = Some(camera_share(&node));
                    }
                    if let Ok(id) = std::env::var("BOT_PARTY")
                        && node.party().is_none()
                    {
                        let n = node.clone();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(2)).await;
                            let music = std::env::var("BOT_PARTY_MUSIC").is_ok();
                            let item = |id: String, title: String, artist: &str, dur: u64| carillon_core::PartyItem {
                                id,
                                title,
                                artist: artist.into(),
                                duration_ms: dur,
                                added_by: *n.user_id().unwrap().as_bytes(),
                            };
                            // BOT_PARTY_QUEUE="id|título|artista|ms;..." põe mais na fila
                            let queue = std::env::var("BOT_PARTY_QUEUE")
                                .unwrap_or_default()
                                .split(';')
                                .filter(|s| !s.is_empty())
                                .filter_map(|s| {
                                    let f: Vec<&str> = s.split('|').collect();
                                    Some(item(f.first()?.to_string(), f.get(1).unwrap_or(&"").to_string(), f.get(2).unwrap_or(&""), f.get(3).and_then(|x| x.parse().ok()).unwrap_or(200_000)))
                                })
                                .collect();
                            let v = carillon_core::PartyState {
                                kind: if music { carillon_core::PartyKind::Music } else { carillon_core::PartyKind::Video },
                                current: item(
                                    id,
                                    std::env::var("BOT_PARTY_TITLE").unwrap_or_else(|_| "Vídeo de teste".into()),
                                    &std::env::var("BOT_PARTY_ARTIST").unwrap_or_default(),
                                    std::env::var("BOT_PARTY_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(213_000),
                                ),
                                playing: true,
                                pos_ms: std::env::var("BOT_PARTY_POS").ok().and_then(|s| s.parse().ok()).unwrap_or(30_000),
                                queue,
                            };
                            eprintln!("assistir junto: {:?}", n.party_set(Some(v.clone())));
                            if std::env::var("BOT_PARTY_SCRIPT").is_ok() {
                                tokio::time::sleep(Duration::from_secs(10)).await;
                                let mut p = v.clone();
                                p.playing = false;
                                p.pos_ms = 40_000;
                                eprintln!("assistir junto: pausa em 40 s {:?}", n.party_set(Some(p.clone())));
                                tokio::time::sleep(Duration::from_secs(5)).await;
                                p.playing = true;
                                p.pos_ms = 100_000;
                                eprintln!("assistir junto: toca de 100 s {:?}", n.party_set(Some(p)));
                            }
                        });
                    }
                }
            }
            Event::Presence { peer, online } => {
                eprintln!("{} {}", peer.fmt_short(), if online { "online" } else { "offline" });
            }
            _ => {}
        }
    }
    Ok(())
}
