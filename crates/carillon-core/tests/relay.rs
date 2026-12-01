//! Modo relay da guilda: membros comuns não conectam direto; tudo passa pelo relay
//! (túnel autenticado de ponta a ponta), inclusive voz, tela e arquivos.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use carillon_core::{Config, Event, Node, Room, ScreenInfo, new_phrase};
use tokio::sync::mpsc::UnboundedReceiver;

fn cfg(dir: &tempfile::TempDir, name: &str) -> Config {
    Config { data_dir: dir.path().join(name), downloads_dir: dir.path().join(format!("{name}-dl")), no_relay: Some(true) }
}

async fn node(dir: &tempfile::TempDir, name: &str) -> (Node, UnboundedReceiver<Event>) {
    let (n, rx) = Node::start(cfg(dir, name)).await.unwrap();
    n.create_account(&new_phrase(), false).unwrap();
    n.set_profile(name, None).unwrap();
    (n, rx)
}

async fn until<F: FnMut() -> bool>(what: &str, mut f: F) {
    for _ in 0..600 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("tempo esgotado: {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn guilda_pelo_relay_do_dono() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, _brx) = node(&dir, "Bruno").await;
    let (c, _crx) = node(&dir, "Carla").await;
    let (d, _drx) = node(&dir, "Davi").await;
    let (ua, ub, uc) = (a.user_id().unwrap(), b.user_id().unwrap(), c.user_id().unwrap());
    let ud = d.user_id().unwrap();

    let g = a.create_guild("Clube do Sino").unwrap();
    let geral = a.guild(&g).unwrap().text_channels().find(|c| c.name == "geral").unwrap().id;
    let voz = a.guild(&g).unwrap().channels.iter().find(|c| c.voice).unwrap().id;
    // o dono liga o modo relay antes de chamar o pessoal
    a.set_guild_network(&g, &[ua], false).unwrap();
    a.set_guild_about(&g, "Sinos e afins").unwrap();
    assert!(a.guild(&g).unwrap().relay_mode());
    for n in [&b, &c, &d] {
        let code = a.create_invite(&g, None).unwrap();
        n.join_guild(&code).unwrap();
    }
    until("os três entraram", || {
        let s = a.guild(&g).unwrap();
        s.is_member(&ub) && s.is_member(&uc) && s.is_member(&ud)
    })
    .await;
    until("Bruno e Carla sabem do modo relay", || {
        b.guild(&g).is_some_and(|s| s.relay_mode() && s.is_member(&uc)) && c.guild(&g).is_some_and(|s| s.relay_mode() && s.is_member(&ub))
    })
    .await;
    assert_eq!(b.guild(&g).unwrap().description(), "Sinos e afins");

    // Bruno e Carla se falam só por túnel pelo relay
    until("túneis entre os três", || b.via_relay(&uc) && c.via_relay(&ub) && d.via_relay(&uc) && d.via_relay(&ub)).await;
    assert!(b.remote_ips(&uc).is_empty() && c.remote_ips(&ub).is_empty(), "ninguém sabe o IP do outro");
    assert_eq!(b.path_info(&uc).map(|p| p.0), Some(false), "caminho não é IP direto");
    assert!(!b.via_relay(&ua), "com o relay a conexão é direta");

    // mensagens
    let m = b.guild_send(&g, &geral, "oi, Carla, pelo relay", None).unwrap();
    until("Carla recebe", || c.guild_message(&m).is_some()).await;

    // voz: datagrama da Carla chega no Bruno atribuído a ela
    let heard: Arc<Mutex<Vec<(carillon_core::UserId, Vec<u8>)>>> = Default::default();
    let h = heard.clone();
    b.set_voice_sink(Some(Arc::new(move |u, p: &[u8]| h.lock().unwrap().push((u, p.to_vec())))));
    let room = Room::Channel(g, voz);
    b.voice_join(room).unwrap();
    c.voice_join(room).unwrap();
    until("os dois na sala", || b.voice_participants(&room).len() == 2 && c.voice_participants(&room).len() == 2).await;
    for i in 0..20u8 {
        c.voice_send(&[1, 0, i, b'v', b'o', b'z']);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    until("Bruno ouve a Carla", || heard.lock().unwrap().iter().any(|(u, p)| *u == uc && p.ends_with(b"voz"))).await;

    // tela: Carla transmite, Bruno assiste, quadro passa pelo relay
    // (Bruno e Davi assistem: um stream só até o relay, que copia para os dois)
    let frames: Arc<Mutex<Vec<Vec<u8>>>> = Default::default();
    let f = frames.clone();
    b.set_screen_sink(Some(Arc::new(move |_, x: Vec<u8>| f.lock().unwrap().push(x))));
    let frames_d: Arc<Mutex<Vec<Vec<u8>>>> = Default::default();
    let f = frames_d.clone();
    d.set_screen_sink(Some(Arc::new(move |_, x: Vec<u8>| f.lock().unwrap().push(x))));
    d.voice_join(room).unwrap();
    c.screen_start(ScreenInfo { width: 1280, height: 720, fps: 30 }).unwrap();
    until("Bruno e Davi veem a Carla ao vivo", || !b.screen_live(&room).is_empty() && !d.screen_live(&room).is_empty()).await;
    b.screen_watch(Some(uc)).unwrap();
    d.screen_watch(Some(uc)).unwrap();
    until("Carla vê os espectadores", || c.screen_watchers().len() == 2).await;
    let frame = vec![7u8; 300_000];
    let mut seq = 0;
    for _ in 0..60 {
        seq += 1;
        c.screen_send(seq, seq == 1, frame.clone());
        tokio::time::sleep(Duration::from_millis(30)).await;
        if !frames.lock().unwrap().is_empty() && !frames_d.lock().unwrap().is_empty() {
            break;
        }
    }
    until("Bruno e Davi recebem o quadro", || {
        frames.lock().unwrap().iter().any(|x| x.len() == 300_000) && frames_d.lock().unwrap().iter().any(|x| x.len() == 300_000)
    })
    .await;

    // arquivo: a imagem da Carla chega no Bruno (pelo túnel ou pelo relay, que baixa)
    let img = dir.path().join("sino.png");
    image::RgbImage::from_pixel(20, 20, image::Rgb([180, 120, 40])).save(&img).unwrap();
    let fid = c.guild_send_file(&g, &geral, img, "foto").await.unwrap();
    until("Bruno baixa a imagem", || {
        b.guild_message(&fid).and_then(|m| m.file_path).is_some_and(|p| std::path::Path::new(&p).exists())
    })
    .await;

    // nada de conexão direta entre Bruno e Carla durante tudo isso
    assert!(b.via_relay(&uc) && b.remote_ips(&uc).is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn convite_no_modo_relay_nao_leva_ip() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, _brx) = node(&dir, "Bruno").await;
    let ua = a.user_id().unwrap();
    let g = a.create_guild("Sala").unwrap();
    a.set_guild_network(&g, &[ua], true).unwrap();
    b.join_guild(&a.create_invite(&g, None).unwrap()).unwrap();
    until("Bruno entrou", || b.guild(&g).is_some_and(|s| s.is_member(&b.user_id().unwrap()))).await;
    // o convite que o Bruno (membro comum) gera aponta para o relay, sem o IP do Bruno
    let code = b.create_invite(&g, None).unwrap();
    let inv = carillon_core::code::GuildInvite::decode(&code).unwrap();
    assert_eq!(inv.peer.user, Some(ua), "quem atende é o relay");
    // e o código do Bruno guardado na guilda não tem IP
    let s = a.guild(&g).unwrap();
    let dev_b = s.devices.iter().find(|(_, u)| **u == b.user_id().unwrap()).map(|(d, _)| *d).unwrap();
    let code_b = carillon_core::code::Invite::decode(s.codes.get(&dev_b).unwrap()).unwrap();
    assert_eq!(code_b.addr.ip_addrs().count(), 0, "código do Bruno sem IP");
    assert!(s.relay_fallback);
}

/// Relay offline e o dono liberou: depois do prazo os membros conectam direto.
#[tokio::test(flavor = "multi_thread")]
async fn sem_relay_online_volta_ao_p2p_se_liberado() {
    // SAFETY: lido só pelo nó; o prazo curto vale para os nós deste teste
    unsafe { std::env::set_var("CARILLON_RELAY_FALLBACK_SECS", "6") };
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, _brx) = node(&dir, "Bruno").await;
    let (c, _crx) = node(&dir, "Carla").await;
    let (ua, ub, uc) = (a.user_id().unwrap(), b.user_id().unwrap(), c.user_id().unwrap());
    let g = a.create_guild("Sala").unwrap();
    a.set_guild_network(&g, &[ua], true).unwrap();
    for n in [&b, &c] {
        n.join_guild(&a.create_invite(&g, None).unwrap()).unwrap();
    }
    until("túnel", || b.via_relay(&uc) && c.via_relay(&ub)).await;
    // (os códigos guardados não têm IP; fora dos testes eles se acham pela n0)
    a.shutdown().await;
    drop(a);
    until("Bruno e Carla liberam o P2P direto", || {
        b.guild(&g).is_some_and(|s| b.guild_direct(&s)) && c.guild(&g).is_some_and(|s| c.guild_direct(&s))
    })
    .await;
}
