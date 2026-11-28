//! Dois nós na mesma máquina, sem relay: amizade, mensagens, offline,
//! arquivos, apagar e perfil.

use std::time::Duration;

use carillon_core::{Config, Event, FriendState, MsgStatus, Node};
use tokio::sync::mpsc::UnboundedReceiver;

async fn node(dir: &tempfile::TempDir, name: &str) -> (Node, UnboundedReceiver<Event>) {
    let cfg = Config {
        data_dir: dir.path().join(name),
        downloads_dir: dir.path().join(format!("{name}-dl")),
        no_relay: Some(true),
    };
    let (n, rx) = Node::start(cfg).await.unwrap();
    n.set_profile(name, None).unwrap();
    (n, rx)
}

async fn wait<F: FnMut(&Event) -> bool>(rx: &mut UnboundedReceiver<Event>, what: &str, mut f: F) -> Event {
    let r = tokio::time::timeout(Duration::from_secs(20), async {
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

async fn until<F: FnMut() -> bool>(what: &str, mut f: F) {
    for _ in 0..200 {
        if f() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("tempo esgotado: {what}");
}

#[tokio::test(flavor = "multi_thread")]
async fn fluxo_completo() {
    let dir = tempfile::tempdir().unwrap();
    let (a, mut arx) = node(&dir, "Ana").await;
    let (b, mut brx) = node(&dir, "Bruno").await;
    let (ida, idb) = (a.id(), b.id());

    // Ana adiciona Bruno pelo código
    let code_b = b.my_code();
    assert!(code_b.starts_with("CAR"));
    assert_eq!(a.add_friend(&code_b).unwrap(), "Bruno");
    assert!(a.add_friend(&a.my_code()).is_err(), "não pode adicionar a si mesmo");
    wait(&mut brx, "pedido chegar", |e| matches!(e, Event::Notice(s) if s.contains("Ana quer"))).await;
    assert_eq!(b.friend(&ida).unwrap().state, FriendState::Incoming);
    assert!(b.send_text(&ida, "oi").is_err(), "sem amizade não manda");

    // Bruno aceita
    b.accept_friend(&ida).unwrap();
    until("amizade dos dois lados", || {
        a.friend(&idb).is_some_and(|f| f.state == FriendState::Friend)
            && b.friend(&ida).is_some_and(|f| f.state == FriendState::Friend)
    })
    .await;
    until("online", || a.is_online(&idb) && b.is_online(&ida)).await;

    // mensagem + confirmação
    let id = a.send_text(&idb, "olá, Bruno! 🔔").unwrap();
    wait(&mut brx, "mensagem chegar", |e| matches!(e, Event::Message { new: true, .. })).await;
    let got = b.messages(&ida, 50);
    assert_eq!(got.last().unwrap().body, "olá, Bruno! 🔔");
    assert!(!got.last().unwrap().outgoing);
    assert_eq!(b.friend(&ida).unwrap().unread, 1);
    b.mark_read(&ida);
    assert_eq!(b.friend(&ida).unwrap().unread, 0);
    until("entregue", || a.message(&id).unwrap().status == MsgStatus::Delivered).await;

    // digitando
    b.typing(&ida);
    wait(&mut arx, "digitando", |e| matches!(e, Event::Typing { .. })).await;

    // arquivo: imagem baixa sozinha
    let img = dir.path().join("foto.png");
    image::RgbImage::from_pixel(40, 30, image::Rgb([200, 120, 40])).save(&img).unwrap();
    let fid = a.send_file(&idb, img.clone(), "olha isso").await.unwrap();
    until("imagem baixada no cache", || {
        b.message(&fid).and_then(|m| m.file_path).is_some_and(|p| std::path::Path::new(&p).exists())
    })
    .await;
    let m = b.message(&fid).unwrap();
    assert_eq!(std::fs::read(m.file_path.unwrap()).unwrap(), std::fs::read(&img).unwrap());
    assert_eq!(m.body, "olha isso");

    // arquivo comum: salvar em Downloads
    let doc = dir.path().join("notas.txt");
    std::fs::write(&doc, "conteúdo ".repeat(100_000)).unwrap();
    let did = a.send_file(&idb, doc.clone(), "").await.unwrap();
    wait(&mut brx, "oferta chegar", |e| matches!(e, Event::Message { id, new: true, .. } if *id == did)).await;
    b.save_file(&did).unwrap();
    let ev = wait(&mut brx, "arquivo salvo", |e| matches!(e, Event::FileSaved { id, .. } if *id == did)).await;
    let Event::FileSaved { path, .. } = ev else { unreachable!() };
    assert!(path.starts_with(dir.path().join("Bruno-dl")));
    assert_eq!(std::fs::read(&path).unwrap(), std::fs::read(&doc).unwrap());

    // apagar
    a.delete_message(&id).unwrap();
    until("apagada no Bruno", || b.message(&id).unwrap().deleted).await;
    assert!(b.delete_message(&fid).is_err(), "não apaga mensagem alheia");

    // perfil
    a.set_profile("Ana Paula", Some(vec![1, 2, 3])).unwrap();
    until("perfil novo", || b.friend(&ida).is_some_and(|f| f.nick == "Ana Paula" && f.avatar == [1, 2, 3])).await;

    // desfazer amizade
    b.remove_friend(&ida).unwrap();
    until("removido dos dois lados", || a.friend(&idb).is_none() && b.friend(&ida).is_none()).await;
    assert!(a.messages(&idb, 10).len() >= 3, "histórico fica");
}

#[tokio::test(flavor = "multi_thread")]
async fn fila_offline() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, brx) = node(&dir, "Bruno").await;
    let (ida, idb) = (a.id(), b.id());
    b.add_friend(&a.my_code()).unwrap();
    a.add_friend(&b.my_code()).unwrap(); // os dois se adicionam = amizade direta
    until("amigos", || {
        a.friend(&idb).is_some_and(|f| f.state == FriendState::Friend)
            && b.friend(&ida).is_some_and(|f| f.state == FriendState::Friend)
    })
    .await;
    b.shutdown().await;
    drop(b);
    drop(brx);
    until("Ana vê Bruno offline", || !a.is_online(&idb)).await;

    let id = a.send_text(&idb, "deixei recado").unwrap();
    assert_eq!(a.message(&id).unwrap().status, MsgStatus::Pending);

    // Bruno volta (mesma identidade, mesmos dados)
    let cfg = Config {
        data_dir: dir.path().join("Bruno"),
        downloads_dir: dir.path().join("Bruno-dl"),
        no_relay: Some(true),
    };
    let (b2, mut b2rx) = Node::start(cfg).await.unwrap();
    assert_eq!(b2.id(), idb, "identidade persistida");
    // A porta de Bruno mudou; quem disca é ele (tem a Ana como amiga).
    wait(&mut b2rx, "recado chegar", |e| matches!(e, Event::Message { new: true, .. })).await;
    assert_eq!(b2.messages(&ida, 10).last().unwrap().body, "deixei recado");
    until("recado entregue", || a.message(&id).unwrap().status == MsgStatus::Delivered).await;
}
