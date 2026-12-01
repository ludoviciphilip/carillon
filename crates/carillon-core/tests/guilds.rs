//! Guildas com três nós na mesma máquina (sem relay): criar, convidar, entrar
//! por convite de outro membro, mensagens, sincronização offline, cargos,
//! moderação (apagar, expulsar, banir com limpeza) e ataques sem permissão.

use std::time::Duration;

use carillon_core::{
    Config, Event, Node,
    guild::{Kind, perm},
    new_phrase,
};
use tokio::sync::mpsc::UnboundedReceiver;

fn cfg(dir: &tempfile::TempDir, name: &str) -> Config {
    Config {
        data_dir: dir.path().join(name),
        downloads_dir: dir.path().join(format!("{name}-dl")),
        no_relay: Some(true),
    }
}

async fn node(dir: &tempfile::TempDir, name: &str) -> (Node, UnboundedReceiver<Event>) {
    let (n, rx) = Node::start(cfg(dir, name)).await.unwrap();
    if !n.has_account() {
        n.create_account(&new_phrase(), false).unwrap();
        n.set_profile(name, None).unwrap();
    }
    (n, rx)
}

async fn until<F: FnMut() -> bool>(what: &str, mut f: F) {
    for _ in 0..250 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("tempo esgotado: {what}");
}

async fn wait<F: FnMut(&Event) -> bool>(rx: &mut UnboundedReceiver<Event>, what: &str, mut f: F) -> Event {
    let r = tokio::time::timeout(Duration::from_secs(25), async {
        loop {
            let e = rx.recv().await.expect("canal fechou");
            if f(&e) {
                return e;
            }
        }
    })
    .await;
    r.unwrap_or_else(|_| panic!("tempo esgotado esperando: {what}"))
}

fn bodies(n: &Node, g: &[u8; 32], ch: &[u8; 16]) -> Vec<String> {
    n.guild_messages(g, ch, 100).into_iter().filter(|m| !m.deleted).map(|m| m.body).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn guilda_completa() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, mut brx) = node(&dir, "Bruno").await;
    let (c, mut crx) = node(&dir, "Carla").await;
    let (ua, ub, uc) = (a.user_id().unwrap(), b.user_id().unwrap(), c.user_id().unwrap());

    // Ana funda a guilda
    let g = a.create_guild("Clube do Sino").unwrap();
    let s = a.guild(&g).unwrap();
    assert_eq!(s.name, "Clube do Sino");
    assert_eq!(s.text_channels().count(), 2);
    let geral = s.text_channels().find(|c| c.name == "geral").unwrap().id;

    // Bruno entra com convite da Ana (eles nem são amigos)
    let code = a.create_invite(&g, None).unwrap();
    assert!(code.starts_with("SRV"));
    assert!(b.add_friend(&code).is_err(), "convite de guilda no campo de amizade");
    assert_eq!(b.join_guild(&code).unwrap(), "Clube do Sino");
    let ev = wait(&mut brx, "Bruno entrar", |e| matches!(e, Event::Joined(_))).await;
    assert!(matches!(ev, Event::Joined(Ok(_))), "{ev:?}");
    until("Ana vê Bruno", || a.guild(&g).unwrap().is_member(&ub)).await;
    assert!(b.friend(&ua).is_none(), "entrar na guilda não cria amizade");

    // mensagens
    let m1 = a.guild_send(&g, &geral, "bem-vindos!", None).unwrap();
    until("Bruno recebe", || b.guild_message(&m1).is_some()).await;
    b.guild_send(&g, &geral, "valeu, Ana", None).unwrap();
    until("Ana recebe", || bodies(&a, &g, &geral).contains(&"valeu, Ana".to_string())).await;
    assert_eq!(b.guild_unread(&g).get(&geral), Some(&1));
    b.mark_channel_read(&g, &geral);
    assert!(b.guild_unread(&g).get(&geral).is_none());

    // Carla entra pelo convite do Bruno; recebe o histórico e conecta na Ana
    let code_b = b.create_invite(&g, Some(Duration::from_secs(3600))).unwrap();
    c.join_guild(&code_b).unwrap();
    let ev = wait(&mut crx, "Carla entrar", |e| matches!(e, Event::Joined(_))).await;
    assert!(matches!(ev, Event::Joined(Ok(_))), "{ev:?}");
    assert_eq!(bodies(&c, &g, &geral), vec!["bem-vindos!", "valeu, Ana"]);
    until("Ana vê Carla", || a.guild(&g).unwrap().is_member(&uc)).await;
    until("Carla conectada na Ana", || c.is_online(&ua) && a.is_online(&uc)).await;
    let m3 = c.guild_send(&g, &geral, "oi gente", None).unwrap();
    until("todos veem a Carla", || a.guild_message(&m3).is_some() && b.guild_message(&m3).is_some()).await;

    // imagem: baixa sozinha (de quem estiver online)
    let img = dir.path().join("sino.png");
    image::RgbImage::from_pixel(20, 20, image::Rgb([180, 120, 40])).save(&img).unwrap();
    let fid = a.guild_send_file(&g, &geral, img.clone(), "nosso sino").await.unwrap();
    until("Carla baixa a imagem", || {
        c.guild_message(&fid).and_then(|m| m.file_path).is_some_and(|p| std::path::Path::new(&p).exists())
    })
    .await;

    // cargos: Ana cria Moderação e dá ao Bruno
    let modr = a.upsert_role(&g, None, "Moderação", 0x3ba55d, perm::MANAGE_MESSAGES | perm::KICK).unwrap();
    a.set_member_roles(&g, &ub, vec![modr]).unwrap();
    until("Bruno vira moderador", || b.guild(&g).unwrap().can(&ub, perm::KICK)).await;
    assert!(c.upsert_role(&g, None, "Rei", 0, perm::ALL).is_err(), "Carla não gerencia cargos");

    // ataques sem permissão (assinados, mas os outros recusam)
    c.guild_raw(&g, Kind::Delete { msg: m1 }).unwrap();
    c.guild_raw(&g, Kind::Kick { user: *ua.as_bytes(), reason: "golpe".into() }).unwrap();
    c.guild_raw(&g, Kind::Meta { name: "Hackeado".into(), icon: vec![] }).unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    for n in [&a, &b, &c] {
        let s = n.guild(&g).unwrap();
        assert_eq!(s.name, "Clube do Sino");
        assert!(s.is_member(&ua));
        assert!(!n.guild_message(&m1).unwrap().deleted, "Carla não apaga mensagem alheia");
    }

    // moderador apaga mensagem da Carla
    b.guild_delete(&g, &m3).unwrap();
    until("apagada para todos", || {
        a.guild_message(&m3).unwrap().deleted && c.guild_message(&m3).unwrap().deleted
    })
    .await;

    // Carla offline; mensagens chegam quando volta
    c.shutdown().await;
    drop(c);
    drop(crx);
    until("Ana vê Carla offline", || !a.is_online(&uc)).await;
    let m4 = a.guild_send(&g, &geral, "enquanto a Carla estava fora", None).unwrap();
    let (c, mut crx) = node(&dir, "Carla").await;
    until("Carla sincroniza", || c.guild_message(&m4).is_some()).await;

    // Bruno expulsa a Carla
    b.kick(&g, &uc, "teste").unwrap();
    let ev = wait(&mut crx, "Carla sai", |e| matches!(e, Event::GuildGone { .. })).await;
    let Event::GuildGone { reason, .. } = ev else { unreachable!() };
    assert!(reason.contains("expulso"), "{reason}");
    assert!(c.guilds().is_empty());
    assert!(c.guild_send(&g, &geral, "ainda estou aqui?", None).is_err());
    until("Ana vê a expulsão", || !a.guild(&g).unwrap().is_member(&uc)).await;

    // volta com convite (expulsão não é banimento)...
    c.join_guild(&code).unwrap();
    let ev = wait(&mut crx, "Carla volta", |e| matches!(e, Event::Joined(_))).await;
    assert!(matches!(ev, Event::Joined(Ok(_))), "{ev:?}");
    let m5 = c.guild_send(&g, &geral, "voltei", None).unwrap();
    until("Ana recebe", || a.guild_message(&m5).is_some()).await;

    // ...e é banida com limpeza de mensagens
    assert!(b.ban(&g, &uc, "", false).is_err(), "Bruno não tem BAN");
    a.ban(&g, &uc, "spam", true).unwrap();
    let ev = wait(&mut crx, "Carla banida", |e| matches!(e, Event::GuildGone { .. })).await;
    let Event::GuildGone { reason, .. } = ev else { unreachable!() };
    assert!(reason.contains("banido") && reason.contains("spam"), "{reason}");
    until("mensagens da Carla somem", || {
        a.guild_message(&m5).unwrap().deleted && b.guild_message(&m5).unwrap().deleted
    })
    .await;
    c.join_guild(&code).unwrap();
    let ev = wait(&mut crx, "Carla tenta voltar", |e| matches!(e, Event::Joined(_))).await;
    assert!(matches!(&ev, Event::Joined(Err(e)) if e.contains("banido")), "{ev:?}");

    // registro de auditoria
    let s = a.guild(&g).unwrap();
    let log: Vec<&str> = s.audit.iter().map(|e| e.text.as_str()).collect();
    assert!(log.iter().any(|t| t.contains("expulsou Carla")), "{log:?}");
    assert!(log.iter().any(|t| t.contains("baniu Carla")), "{log:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn convite_revogado_e_dissolver() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, mut brx) = node(&dir, "Bruno").await;
    let g = a.create_guild("Temporária").unwrap();
    let code = a.create_invite(&g, None).unwrap();
    let inv = *a.guild(&g).unwrap().invites.keys().next().unwrap();
    a.revoke_invite(&g, &inv).unwrap();
    b.join_guild(&code).unwrap();
    let ev = wait(&mut brx, "recusa", |e| matches!(e, Event::Joined(_))).await;
    assert!(matches!(&ev, Event::Joined(Err(e)) if e.contains("revogado")), "{ev:?}");

    let code = a.create_invite(&g, None).unwrap();
    b.join_guild(&code).unwrap();
    wait(&mut brx, "entra", |e| matches!(e, Event::Joined(Ok(_)))).await;
    assert!(b.leave_guild(&g).is_ok());
    until("Ana vê saída", || !a.guild(&g).unwrap().is_member(&b.user_id().unwrap())).await;
    b.join_guild(&code).unwrap();
    wait(&mut brx, "entra de novo", |e| matches!(e, Event::Joined(Ok(_)))).await;
    assert!(a.leave_guild(&g).is_err(), "dono não sai");
    a.dissolve_guild(&g).unwrap();
    let ev = wait(&mut brx, "dissolvida", |e| matches!(e, Event::GuildGone { .. })).await;
    assert!(matches!(&ev, Event::GuildGone { reason, .. } if reason.contains("dissolvida")), "{ev:?}");
    assert!(b.guilds().is_empty());
}

/// Convite colado no chat: quem ainda não é membro vê nome, ícone, descrição e membros.
#[tokio::test(flavor = "multi_thread")]
async fn previa_do_convite() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, mut brx) = node(&dir, "Bruno").await;
    let g = a.create_guild("Clube do Sino").unwrap();
    let geral = a.guild(&g).unwrap().text_channels().find(|c| c.name == "geral").unwrap().id;
    a.upsert_channel(&g, Some(geral), "geral", "Conversa sobre sinos e afins", false).unwrap();
    let code = a.create_invite(&g, None).unwrap();
    // quem é membro monta na hora
    let own = a.guild_preview(&code).unwrap();
    assert_eq!((own.name.as_str(), own.members, own.valid), ("Clube do Sino", 1, true));
    // quem não é: pergunta e avisa quando chega
    assert!(b.guild_preview(&code).is_none());
    wait(&mut brx, "prévia chegar", |e| matches!(e, Event::GuildPreview(x) if *x == g)).await;
    let p = b.guild_preview(&code).unwrap();
    assert_eq!(p.name, "Clube do Sino");
    assert_eq!(p.about, "Conversa sobre sinos e afins");
    assert_eq!((p.members, p.valid), (1, true));
    assert!(b.guild(&g).is_none(), "a prévia não entra na guilda");
    assert!(b.guild_preview("SRVlixo").is_none());
}
