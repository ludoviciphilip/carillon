//! Nós na mesma máquina, sem relay: amizade, mensagens, offline, arquivos,
//! apagar, perfil, conta (frase), aparelho novo, revogação e backup.

use std::time::Duration;

use carillon_core::{Config, Event, FriendState, MsgStatus, Node, new_phrase};
use tokio::sync::mpsc::UnboundedReceiver;

fn cfg(dir: &tempfile::TempDir, name: &str) -> Config {
    Config {
        data_dir: dir.path().join(name),
        downloads_dir: dir.path().join(format!("{name}-dl")),
        no_relay: Some(true),
    }
}

/// Nó com conta nova; devolve também a frase.
async fn node_with(dir: &tempfile::TempDir, name: &str, phrase: &str) -> (Node, UnboundedReceiver<Event>) {
    let (n, rx) = Node::start(cfg(dir, name)).await.unwrap();
    n.create_account(phrase, false).unwrap();
    n.set_profile(name.trim_end_matches(char::is_numeric), None).unwrap();
    (n, rx)
}

async fn node(dir: &tempfile::TempDir, name: &str) -> (Node, UnboundedReceiver<Event>) {
    node_with(dir, name, &new_phrase()).await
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

async fn befriend(a: &Node, b: &Node) {
    let (ida, idb) = (a.user_id().unwrap(), b.user_id().unwrap());
    b.add_friend(&a.my_code()).unwrap();
    a.add_friend(&b.my_code()).unwrap(); // os dois se adicionam = amizade direta
    until("amigos", || {
        a.friend(&idb).is_some_and(|f| f.state == FriendState::Friend)
            && b.friend(&ida).is_some_and(|f| f.state == FriendState::Friend)
            && a.is_online(&idb)
            && b.is_online(&ida)
    })
    .await;
}

#[tokio::test(flavor = "multi_thread")]
async fn fluxo_completo() {
    let dir = tempfile::tempdir().unwrap();
    let (a, mut arx) = node(&dir, "Ana").await;
    let (b, mut brx) = node(&dir, "Bruno").await;
    let (ida, idb) = (a.user_id().unwrap(), b.user_id().unwrap());
    assert_ne!(ida, a.id(), "conta e aparelho são chaves diferentes");

    // Ana adiciona Bruno pelo código
    let code_b = b.my_code();
    assert!(code_b.starts_with("CAR"));
    assert!(a.add_friend(&code_b).unwrap().contains("Pedido enviado para Bruno"));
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
    assert_eq!(a.friend_devices(&idb).len(), 1);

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
    let (ida, idb) = (a.user_id().unwrap(), b.user_id().unwrap());
    befriend(&a, &b).await;
    let dev_b = b.id();
    b.shutdown().await;
    drop(b);
    drop(brx);
    until("Ana vê Bruno offline", || !a.is_online(&idb)).await;

    let id = a.send_text(&idb, "deixei recado").unwrap();
    assert_eq!(a.message(&id).unwrap().status, MsgStatus::Pending);

    // Bruno volta (mesmo aparelho, mesma conta, mesmos dados)
    let (b2, mut b2rx) = Node::start(cfg(&dir, "Bruno")).await.unwrap();
    assert_eq!(b2.id(), dev_b, "aparelho persistido");
    assert_eq!(b2.user_id(), Some(idb), "conta persistida");
    wait(&mut b2rx, "recado chegar", |e| matches!(e, Event::Message { new: true, .. })).await;
    assert_eq!(b2.messages(&ida, 10).last().unwrap().body, "deixei recado");
    until("recado entregue", || a.message(&id).unwrap().status == MsgStatus::Delivered).await;
}

/// Bruno "formata o PC": só tem a frase. Entra num aparelho novo, adiciona a
/// Ana de novo (ela já o conhece, então não precisa aceitar) e o histórico
/// volta da Ana. Depois revoga o aparelho antigo, que passa a ser recusado.
#[tokio::test(flavor = "multi_thread")]
async fn aparelho_novo_e_revogacao() {
    let dir = tempfile::tempdir().unwrap();
    let phrase_b = new_phrase();
    let (a, mut arx) = node(&dir, "Ana").await;
    let (b, _brx) = node_with(&dir, "Bruno", &phrase_b).await;
    let (ida, idb) = (a.user_id().unwrap(), b.user_id().unwrap());
    befriend(&a, &b).await;
    let m1 = a.send_text(&idb, "mensagem antiga da Ana").unwrap();
    let m2 = b.send_text(&ida, "resposta antiga do Bruno").unwrap();
    until("entregues", || {
        a.message(&m1).unwrap().status == MsgStatus::Delivered && b.message(&m2).unwrap().status == MsgStatus::Delivered
    })
    .await;

    // aparelho novo com a mesma frase
    let (b2, mut b2rx) = Node::start(cfg(&dir, "Bruno2")).await.unwrap();
    assert!(b2.create_account("frase errada", false).is_err());
    b2.create_account(&phrase_b, false).unwrap();
    assert_eq!(b2.user_id(), Some(idb), "mesma conta");
    assert_ne!(b2.id(), b.id(), "aparelho diferente");
    b2.set_profile("Bruno", None).unwrap();
    let msg = b2.add_friend(&a.my_code()).unwrap();
    assert!(msg.contains("Pedido enviado"), "{msg}");
    // a Ana reconhece a conta: vira amizade sem ninguém aceitar nada
    until("b2 amigo da Ana", || b2.friend(&ida).is_some_and(|f| f.state == FriendState::Friend)).await;
    wait(&mut b2rx, "histórico", |e| matches!(e, Event::History { .. })).await;
    let hist = b2.messages(&ida, 50);
    assert!(hist.iter().any(|m| m.body == "mensagem antiga da Ana" && !m.outgoing));
    assert!(hist.iter().any(|m| m.body == "resposta antiga do Bruno" && m.outgoing));
    until("Ana vê dois aparelhos do Bruno", || a.friend_devices(&idb).len() == 2).await;

    // mensagem nova chega nos dois aparelhos
    let m3 = a.send_text(&idb, "oi para os dois").unwrap();
    until("chegou nos dois", || b.message(&m3).is_some() && b2.message(&m3).is_some()).await;

    // Bruno revoga os outros aparelhos (o antigo "foi roubado")
    assert!(b2.revoke_other_devices(&new_phrase()).is_err(), "frase de outra conta");
    b2.revoke_other_devices(&phrase_b).unwrap();
    until("Ana derruba o aparelho antigo", || a.friend_devices(&idb).len() == 1).await;
    until("aparelho antigo offline para a Ana", || {
        !b.is_online(&ida) && a.is_online(&idb) // b2 continua
    })
    .await;
    // e o antigo não consegue voltar
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(!b.is_online(&ida), "aparelho revogado não reconecta");
    let m4 = a.send_text(&idb, "só para o novo").unwrap();
    until("chegou no novo", || b2.message(&m4).is_some()).await;
    assert!(b.message(&m4).is_none(), "o revogado não recebe");
    let _ = arx.try_recv();
}

#[tokio::test(flavor = "multi_thread")]
async fn backup_exporta_e_importa() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, _brx) = node(&dir, "Bruno").await;
    let (ida, idb) = (a.user_id().unwrap(), b.user_id().unwrap());
    befriend(&a, &b).await;
    let mid = a.send_text(&idb, "guarda isso").unwrap();
    until("entregue", || a.message(&mid).unwrap().status == MsgStatus::Delivered).await;

    let file = dir.path().join("ana.carillon");
    assert!(a.export_backup(&file, "curta").await.is_err(), "senha curta");
    a.export_backup(&file, "senha forte 123").await.unwrap();
    let dev_a = a.id();
    a.shutdown().await;
    drop(a);

    // PC novo: senha errada falha, certa restaura
    let novo = dir.path().join("Ana-novo");
    std::fs::create_dir_all(&novo).unwrap();
    assert!(carillon_core::backup::import(&file, "errada!!", &novo).is_err());
    carillon_core::backup::import(&file, "senha forte 123", &novo).unwrap();
    let (a2, _a2rx) = Node::start(cfg(&dir, "Ana-novo")).await.unwrap();
    assert_eq!(a2.user_id(), Some(ida));
    assert_eq!(a2.id(), dev_a, "o aparelho se mudou junto");
    assert_eq!(a2.messages(&idb, 10).last().unwrap().body, "guarda isso");
    until("reconecta com o Bruno", || a2.is_online(&idb) && b.is_online(&ida)).await;
}

/// Dados da fase 1 (amizade guardada pela chave do aparelho, sem conta):
/// ao conectar com o amigo atualizado, tudo passa para a conta dele.
#[tokio::test(flavor = "multi_thread")]
async fn migra_amizade_da_fase_1() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, _brx) = node(&dir, "Bruno").await;
    let (ida, idb) = (a.user_id().unwrap(), b.user_id().unwrap());
    befriend(&a, &b).await;
    let mid = a.send_text(&idb, "conversa da fase 1").unwrap();
    until("entregue", || a.message(&mid).unwrap().status == MsgStatus::Delivered).await;
    let dev_b = b.id();
    a.shutdown().await;
    drop(a);
    // "volta no tempo": no banco da Ana, o Bruno vira só um aparelho
    {
        // o banco é cifrado: sem a chave nem abre
        let path = dir.path().join("Ana/carillon.db");
        let raw = std::fs::read(&path).unwrap();
        assert!(!raw.starts_with(b"SQLite format 3"), "o banco tem que estar cifrado");
        let db = rusqlite::Connection::open(&path).unwrap();
        assert!(db.query_row("SELECT count(*) FROM friends", [], |r| r.get::<_, i64>(0)).is_err(), "sem chave não lê");
        let db = rusqlite::Connection::open(&path).unwrap();
        let (k, _) = carillon_core::dbkey::load_or_create(&dir.path().join("Ana"), false).await.unwrap();
        db.pragma_update(None, "key", carillon_core::dbkey::pragma(&k).as_str()).unwrap();
        let (d, u) = (dev_b.as_bytes().to_vec(), idb.as_bytes().to_vec());
        db.execute("UPDATE friends SET id = ?1 WHERE id = ?2", (&d, &u)).unwrap();
        db.execute("UPDATE messages SET peer = ?1 WHERE peer = ?2", (&d, &u)).unwrap();
        db.execute("DELETE FROM devices", ()).unwrap();
        db.execute("DELETE FROM delivery", ()).unwrap();
    }
    let (a2, _a2rx) = Node::start(cfg(&dir, "Ana")).await.unwrap();
    assert!(a2.friend(&dev_b).is_some(), "antes: amizade pela chave do aparelho");
    until("migrou para a conta", || a2.friend(&idb).is_some() && a2.friend(&dev_b).is_none()).await;
    assert_eq!(a2.messages(&idb, 10).last().unwrap().body, "conversa da fase 1");
    until("online pela conta", || a2.is_online(&idb) && b.is_online(&ida)).await;
}

/// Responder mensagens: chega junto e, offline, vai na fila com o vínculo.
#[tokio::test(flavor = "multi_thread")]
async fn responder_mensagem() {
    let dir = tempfile::tempdir().unwrap();
    let (a, _arx) = node(&dir, "Ana").await;
    let (b, _brx) = node(&dir, "Bruno").await;
    let (ida, idb) = (a.user_id().unwrap(), b.user_id().unwrap());
    befriend(&a, &b).await;
    let q = a.send_text(&idb, "vamos jogar hoje?").unwrap();
    until("chegou", || b.messages(&ida, 10).iter().any(|m| m.id == q)).await;
    let r = b.send_reply(&ida, "bora, às 20h", q).unwrap();
    until("resposta com vínculo", || a.messages(&idb, 10).iter().any(|m| m.id == r && m.reply == Some(q))).await;
    assert_eq!(b.message(&r).unwrap().reply, Some(q));
    // offline: a resposta espera e chega com o vínculo
    a.shutdown().await;
    drop(a);
    let r2 = b.send_reply(&ida, "esqueci de dizer: leva o controle", q).unwrap();
    let (a2, _a2rx) = Node::start(cfg(&dir, "Ana")).await.unwrap();
    until("resposta offline com vínculo", || a2.messages(&idb, 10).iter().any(|m| m.id == r2 && m.reply == Some(q))).await;
}
