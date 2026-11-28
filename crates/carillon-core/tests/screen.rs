//! Tela no núcleo (sem codec): ao vivo, assistir, ordem dos quadros, quadro-chave
//! para quem chega, parar, sair da sala.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use carillon_core::{Config, Event, FriendState, Node, Room, ScreenInfo, new_phrase};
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

type Inbox = Arc<Mutex<Vec<Vec<u8>>>>;

fn sink(n: &Node) -> Inbox {
    let inbox: Inbox = Default::default();
    let i = inbox.clone();
    n.set_screen_sink(Some(Arc::new(move |_, d: Vec<u8>| i.lock().unwrap().push(d))));
    inbox
}

async fn befriend(a: &Node, b: &Node) {
    let (ida, idb) = (a.user_id().unwrap(), b.user_id().unwrap());
    b.add_friend(&a.my_code()).unwrap();
    a.add_friend(&b.my_code()).unwrap();
    until("amigos", || {
        a.friend(&idb).is_some_and(|f| f.state == FriendState::Friend)
            && b.friend(&ida).is_some_and(|f| f.state == FriendState::Friend)
            && a.is_online(&idb)
            && b.is_online(&ida)
    })
    .await;
}

const INFO: ScreenInfo = ScreenInfo { width: 1920, height: 1080, fps: 30 };

#[tokio::test(flavor = "multi_thread")]
async fn transmitir_e_assistir() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, _brx) = node(&dir, "Bruno").await;
    let (ua, ub) = (a.user_id().unwrap(), b.user_id().unwrap());
    let ib = sink(&b);
    befriend(&a, &b).await;
    let room = Room::dm(&ua, &ub);
    assert!(a.screen_start(INFO).is_err(), "só dentro de uma chamada");
    a.voice_join(room).unwrap();
    b.voice_join(room).unwrap();
    until("na chamada", || a.voice_participants(&room).len() == 2 && b.voice_participants(&room).len() == 2).await;

    a.screen_start(INFO).unwrap();
    until("Bruno vê Ana ao vivo", || b.screen_live(&room).iter().any(|l| l.user == ua && l.info == INFO)).await;
    // ninguém assistindo: nada sai
    let r = a.screen_send(1, true, b"k1".to_vec());
    assert_eq!(r.watchers, 0);

    b.screen_watch(Some(ua)).unwrap();
    until("Ana vê o espectador", || a.screen_watchers() == vec![ub]).await;
    // quem chega precisa de quadro-chave: os P antes dele não vão
    let r = a.screen_send(2, false, b"p2".to_vec());
    assert!(r.want_key, "pede quadro-chave para o novo espectador");
    a.screen_send(3, true, b"k3".to_vec());
    for s in 4..=40u32 {
        a.screen_send(s, false, format!("p{s}").into_bytes());
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    until("39 quadros chegaram", || ib.lock().unwrap().len() >= 38).await;
    let got = ib.lock().unwrap().clone();
    assert_eq!(got[0], b"k3".to_vec(), "começa no quadro-chave");
    let want: Vec<Vec<u8>> = std::iter::once(b"k3".to_vec()).chain((4..=40).map(|s| format!("p{s}").into_bytes())).collect();
    assert_eq!(got, want, "na ordem certa, sem buracos");

    // para de assistir: não recebe mais
    b.screen_watch(None).unwrap();
    until("Ana sem plateia", || a.screen_watchers().is_empty()).await;
    let n = ib.lock().unwrap().len();
    a.screen_send(41, true, b"k41".to_vec());
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(ib.lock().unwrap().len(), n);

    // Ana para de transmitir
    b.screen_watch(Some(ua)).unwrap();
    until("assistindo de novo", || a.screen_watchers().len() == 1).await;
    a.screen_stop();
    until("Bruno vê que parou", || b.screen_live(&room).is_empty() && b.screen_watching().is_none()).await;

    // sair da chamada encerra a transmissão
    a.screen_start(INFO).unwrap();
    until("ao vivo de novo", || !b.screen_live(&room).is_empty()).await;
    a.voice_leave();
    assert!(a.screen_sharing().is_none());
    until("Bruno vê que acabou", || b.screen_live(&room).is_empty()).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn canal_de_guilda_respeita_quem_esta_na_sala() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, mut brx) = node(&dir, "Bruno").await;
    let (c, mut crx) = node(&dir, "Carla").await;
    let ua = a.user_id().unwrap();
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
    until("conectados", || a.is_online(&b.user_id().unwrap()) && a.is_online(&c.user_id().unwrap())).await;
    let vc = a.guild(&g).unwrap().channels.iter().find(|c| c.voice).unwrap().id;
    let room = Room::Channel(g, vc);
    a.voice_join(room).unwrap();
    b.voice_join(room).unwrap();
    until("Ana vê Bruno", || a.voice_participants(&room).len() == 2).await;
    a.screen_start(INFO).unwrap();
    until("Bruno vê ao vivo", || !b.screen_live(&room).is_empty()).await;
    // Carla não está na sala: não consegue assistir
    assert!(c.screen_watch(Some(ua)).is_err());
    let ib = sink(&b);
    b.screen_watch(Some(ua)).unwrap();
    until("plateia", || a.screen_watchers().len() == 1).await;
    a.screen_send(1, true, b"k".to_vec());
    until("chegou", || ib.lock().unwrap().len() == 1).await;
    // Bruno sai da sala: deixa de ser plateia
    b.voice_leave();
    until("plateia vazia", || a.screen_watchers().is_empty()).await;
}
