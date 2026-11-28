//! Assistir junto no núcleo: qualquer um troca/pausa/pula, quem chega recebe o estado,
//! a posição anda sozinha, sair limpa.

use std::time::Duration;

use carillon_core::{Config, Event, Node, PartyItem, PartyKind, PartyState, Room, new_phrase};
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
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("tempo esgotado: {what}");
}

fn item(id: &str, dur: u64) -> PartyItem {
    PartyItem { id: id.into(), title: format!("Faixa {id}"), artist: "Artista".into(), duration_ms: dur, added_by: [0; 32] }
}

fn video(playing: bool, pos_ms: u64) -> PartyState {
    PartyState { kind: PartyKind::Video, current: item("dQw4w9WgXcQ", 213_000), playing, pos_ms, queue: vec![] }
}

#[tokio::test(flavor = "multi_thread")]
async fn assistir_junto() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, mut brx) = node(&dir, "Bruno").await;
    let (c, mut crx) = node(&dir, "Carla").await;
    let (ub, uc) = (b.user_id().unwrap(), c.user_id().unwrap());
    let g = a.create_guild("Taverna").unwrap();
    let code = a.create_invite(&g, None).unwrap();
    for (n, rx) in [(&b, &mut brx), (&c, &mut crx)] {
        n.join_guild(&code).unwrap();
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(Event::Joined(r)) = rx.recv().await {
                    r.unwrap();
                    return;
                }
            }
        })
        .await
        .unwrap();
    }
    until("conectados", || a.is_online(&ub) && a.is_online(&uc) && b.is_online(&uc)).await;
    let vc = a.guild(&g).unwrap().channels.iter().find(|c| c.voice).unwrap().id;
    let room = Room::Channel(g, vc);
    assert!(a.party_set(Some(video(true, 0))).is_err(), "fora da sala não dá");
    a.voice_join(room).unwrap();
    b.voice_join(room).unwrap();
    until("Ana e Bruno na sala", || a.voice_participants(&room).len() == 2 && b.voice_participants(&room).len() == 2).await;

    // Ana começa um vídeo
    a.party_set(Some(video(true, 10_000))).unwrap();
    until("Bruno vê o vídeo", || b.party().is_some()).await;
    let p = b.party().unwrap();
    assert_eq!(p.state.as_ref().unwrap().current.id, "dQw4w9WgXcQ");
    assert_eq!(p.by, a.user_id().unwrap());
    tokio::time::sleep(Duration::from_millis(600)).await;
    let pos = b.party().unwrap().position();
    assert!((10_500..11_500).contains(&pos), "a posição anda sozinha: {pos}");

    // Carla chega depois: recebe o estado já andado
    c.voice_join(room).unwrap();
    until("Carla recebe o estado", || c.party().is_some()).await;
    let pc = c.party().unwrap().position();
    let pa = a.party().unwrap().position();
    assert!(pc.abs_diff(pa) < 300, "Carla em {pc}, Ana em {pa}");

    // Bruno pausa em 42 s: todo mundo para no mesmo ponto
    b.party_set(Some(video(false, 42_000))).unwrap();
    until("pausado para todos", || {
        [&a, &c].iter().all(|n| n.party().is_some_and(|p| !p.state.as_ref().unwrap().playing && p.position() == 42_000))
    })
    .await;
    // duas mudanças ao mesmo tempo: todos acabam no mesmo estado
    a.party_set(Some(video(true, 50_000))).unwrap();
    c.party_set(Some(video(true, 90_000))).unwrap();
    tokio::time::sleep(Duration::from_millis(800)).await;
    let ids: Vec<(u64, u64)> = [&a, &b, &c].iter().map(|n| n.party().map(|p| (p.rev, p.position() / 5000)).unwrap()).collect();
    assert!(ids.windows(2).all(|w| w[0] == w[1]), "convergiu: {ids:?}");

    // música com fila: Bruno põe três faixas; Carla tira a do meio; Ana pula
    let mut m = PartyState { kind: PartyKind::Music, current: item("aaaaaaaaaaa", 180_000), playing: true, pos_ms: 0, queue: vec![item("bbbbbbbbbbb", 200_000), item("ccccccccccc", 150_000)] };
    b.party_set(Some(m.clone())).unwrap();
    until("todos com a fila", || [&a, &c].iter().all(|n| n.party().and_then(|p| p.state).is_some_and(|s| s.kind == PartyKind::Music && s.queue.len() == 2))).await;
    m = c.party().unwrap().now().unwrap();
    m.queue.retain(|i| i.id != "bbbbbbbbbbb");
    c.party_set(Some(m)).unwrap();
    until("fila sem a do meio", || a.party().and_then(|p| p.state).is_some_and(|s| s.queue.len() == 1)).await;
    let next = a.party().unwrap().now().unwrap().advanced().unwrap();
    assert_eq!(next.current.id, "ccccccccccc");
    assert!(next.queue.is_empty() && next.pos_ms == 0);
    a.party_set(Some(next)).unwrap();
    until("todos na próxima", || [&b, &c].iter().all(|n| n.party().and_then(|p| p.state).is_some_and(|s| s.current.id == "ccccccccccc"))).await;
    assert!(b.party().unwrap().now().unwrap().advanced().is_none(), "fim da fila");

    // Carla sai: esquece; Ana encerra para todos
    c.voice_leave();
    assert!(c.party().is_none());
    a.party_set(None).unwrap();
    until("encerrado", || b.party().is_none()).await;
}
