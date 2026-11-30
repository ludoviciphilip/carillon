//! "Esconder meu IP" com os relays de verdade (precisa de internet):
//! `cargo test -p carillon-core --test hide_ip -- --ignored --nocapture`

use std::time::Duration;

use carillon_core::{Config, FriendState, Node, new_phrase};

fn cfg(dir: &tempfile::TempDir, name: &str) -> Config {
    Config { data_dir: dir.path().join(name), downloads_dir: dir.path().join(format!("{name}-dl")), no_relay: Some(false) }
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
#[ignore]
async fn ninguem_ve_o_ip_de_quem_esconde() {
    let dir = tempfile::tempdir().unwrap();
    // SAFETY: teste sozinho no binário; a variável só é lida no start
    unsafe { std::env::set_var("CARILLON_HIDE_IP", "1") };
    let (a, _arx) = Node::start(cfg(&dir, "ana")).await.unwrap();
    unsafe { std::env::set_var("CARILLON_HIDE_IP", "0") };
    let (b, _brx) = Node::start(cfg(&dir, "bruno")).await.unwrap();
    for (n, nick) in [(&a, "Ana"), (&b, "Bruno")] {
        n.create_account(&new_phrase(), false).unwrap();
        n.set_profile(nick, None).unwrap();
    }
    // o código da Ana não tem IP nenhum (só o relay)
    let code = a.my_code();
    println!("código da Ana: {} caracteres; do Bruno: {}", code.len(), b.my_code().len());
    let (ida, idb) = (a.user_id().unwrap(), b.user_id().unwrap());
    // espera os dois acharem um relay
    tokio::time::sleep(Duration::from_secs(4)).await;
    b.add_friend(&a.my_code()).unwrap();
    a.add_friend(&b.my_code()).unwrap();
    until("amigos e online", || {
        a.friend(&idb).is_some_and(|f| f.state == FriendState::Friend) && b.is_online(&ida) && a.is_online(&idb)
    })
    .await;
    b.send_text(&ida, "oi pelo relay").unwrap();
    until("mensagem chegar", || a.messages(&idb, 10).iter().any(|m| m.body == "oi pelo relay")).await;
    // dá tempo para tentar o furo de NAT (que não pode acontecer)
    tokio::time::sleep(Duration::from_secs(8)).await;
    let (direct_b, rtt_b) = b.path_info(&ida).unwrap();
    let (direct_a, rtt_a) = a.path_info(&idb).unwrap();
    println!("Bruno → Ana: direto={direct_b} rtt={rtt_b:?}; Ana → Bruno: direto={direct_a} rtt={rtt_a:?}");
    let ips = b.remote_ips(&ida);
    println!("endereços da Ana que o Bruno conhece: {ips:?}");
    assert!(!direct_b && !direct_a, "a conexão com quem esconde o IP tem que ir pelo relay");
    assert!(ips.is_empty(), "o Bruno não pode saber nenhum IP da Ana: {ips:?}");
}
