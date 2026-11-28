//! Voz no núcleo (sem som): chamada direta tocando/atendendo/recusando,
//! canal de voz de guilda, pacotes só para quem está na sala, mudo.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use carillon_core::{Config, Event, FriendState, Node, Room, new_phrase};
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

type Inbox = Arc<Mutex<Vec<(carillon_core::EndpointId, Vec<u8>)>>>;

fn sink(n: &Node) -> Inbox {
    let inbox: Inbox = Default::default();
    let i = inbox.clone();
    n.set_voice_sink(Some(Arc::new(move |u, p: &[u8]| i.lock().unwrap().push((u, p.to_vec())))));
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

#[tokio::test(flavor = "multi_thread")]
async fn chamada_direta() {
    let dir = tempfile::tempdir().unwrap();
    let (a, mut arx) = node(&dir, "Ana").await;
    let (b, _brx) = node(&dir, "Bruno").await;
    let (c, _crx) = node(&dir, "Carla").await;
    let (ua, ub) = (a.user_id().unwrap(), b.user_id().unwrap());
    let (ia, ib) = (sink(&a), sink(&b));
    befriend(&a, &b).await;
    let room = Room::dm(&ua, &ub);
    assert!(a.voice_join(Room::dm(&ua, &c.user_id().unwrap())).is_err(), "só com amigos");

    // Ana liga: toca no Bruno
    a.voice_join(room).unwrap();
    until("tocando no Bruno", || b.voice_ringing().iter().any(|(u, r)| *u == ua && *r == room)).await;
    a.voice_send(b"\x01\x00\x01antes-de-atender");
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(ib.lock().unwrap().is_empty(), "sem atender não recebe voz");

    // Bruno atende
    b.voice_join(room).unwrap();
    until("Ana vê o Bruno na chamada", || a.voice_participants(&room).len() == 2).await;
    until("parou de tocar", || !a.voice_state().ring).await;
    assert!(b.voice_ringing().is_empty());
    a.voice_send(b"\x01\x00\x02oi bruno");
    b.voice_send(b"\x01\x00\x03oi ana");
    until("pacotes chegaram", || !ib.lock().unwrap().is_empty() && !ia.lock().unwrap().is_empty()).await;
    assert_eq!(ib.lock().unwrap()[0], (ua, b"\x01\x00\x02oi bruno".to_vec()));
    assert_eq!(ia.lock().unwrap()[0].0, ub);

    // mudo aparece do outro lado
    b.voice_set_flags(true, false);
    until("Ana vê mudo", || a.voice_participants(&room).iter().any(|p| p.user == ub && p.muted)).await;

    // Bruno desliga
    b.voice_leave();
    until("Ana sozinha", || a.voice_participants(&room).len() == 1).await;
    a.voice_leave();

    // nova chamada, Bruno recusa
    a.voice_join(room).unwrap();
    until("tocando de novo", || !b.voice_ringing().is_empty()).await;
    b.voice_decline(&room);
    let r = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(Event::CallDeclined { user }) = arx.recv().await {
                return user;
            }
        }
    })
    .await
    .expect("recusa chegou");
    assert_eq!(r, ub);
}

#[tokio::test(flavor = "multi_thread")]
async fn canal_de_voz_da_guilda() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, mut brx) = node(&dir, "Bruno").await;
    let (c, mut crx) = node(&dir, "Carla").await;
    let (ua, ub, uc) = (a.user_id().unwrap(), b.user_id().unwrap(), c.user_id().unwrap());
    let (ib, ic) = (sink(&b), sink(&c));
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
    until("todos conectados", || a.is_online(&ub) && a.is_online(&uc) && b.is_online(&uc)).await;
    let s = a.guild(&g).unwrap();
    let vc = s.channels.iter().find(|c| c.voice).unwrap().id;
    let text = s.text_channels().next().unwrap().id;
    assert!(a.voice_join(Room::Channel(g, text)).is_err(), "canal de texto não é de voz");

    let room = Room::Channel(g, vc);
    a.voice_join(room).unwrap();
    b.voice_join(room).unwrap();
    // Carla não entrou, mas vê quem está na sala
    until("Carla vê dois na sala", || c.voice_channels(&g).get(&vc).is_some_and(|v| v.len() == 2)).await;
    assert!(c.voice_ringing().is_empty(), "canal de guilda não toca");
    until("Ana vê Bruno", || a.voice_participants(&room).len() == 2).await;
    a.voice_send(b"\x01\x00\x01pacote");
    until("Bruno recebe", || !ib.lock().unwrap().is_empty()).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(ic.lock().unwrap().is_empty(), "quem não está na sala não recebe");

    // Carla entra: passa a receber
    c.voice_join(room).unwrap();
    until("Ana vê três", || a.voice_participants(&room).len() == 3).await;
    a.voice_send(b"\x01\x00\x02pacote");
    until("Carla recebe", || !ic.lock().unwrap().is_empty()).await;

    // expulsa da guilda: some da sala
    a.kick(&g, &uc, "").unwrap();
    until("Carla fora da sala", || a.voice_participants(&room).len() == 2).await;
}
