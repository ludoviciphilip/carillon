//! Banco local cifrado (SQLCipher): migração do banco antigo em texto puro e backup.

use carillon_core::dbkey;
use carillon_core::store::Store;

#[tokio::test]
async fn cifra_o_banco_antigo_e_o_backup_sai_legivel() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("carillon.db");
    // banco "da versão antiga", em texto puro
    {
        let c = rusqlite::Connection::open(&path).unwrap();
        c.execute_batch(
            "PRAGMA journal_mode = WAL; CREATE TABLE kv (k TEXT PRIMARY KEY, v BLOB NOT NULL);
             INSERT INTO kv VALUES ('segredo', x'616263'); PRAGMA user_version = 7;",
        )
        .unwrap();
    }
    assert!(std::fs::read(&path).unwrap().starts_with(b"SQLite format 3"));
    let (key, _) = dbkey::load_or_create(dir.path(), false).await.unwrap();
    let s = Store::open(&path, &key).unwrap();
    assert_eq!(s.kv_get("segredo").unwrap().as_deref(), Some(&b"abc"[..]), "os dados sobrevivem");
    s.kv_set("nova", b"segredo-mais-novo").unwrap();
    let raw = std::fs::read(&path).unwrap();
    assert!(!raw.starts_with(b"SQLite format 3"), "o arquivo tem que estar cifrado");
    assert!(!raw.windows(6).any(|w| w == b"segredo"), "nada de texto puro no arquivo");
    for f in std::fs::read_dir(dir.path()).unwrap() {
        let n = f.unwrap().file_name().to_string_lossy().to_string();
        assert!(!n.contains("cifrando"), "sobrou arquivo temporário: {n}");
    }
    // o backup vai em texto puro (é cifrado depois com a senha do backup)
    let snap = dir.path().join("snap.db");
    s.snapshot(&snap).unwrap();
    let c = rusqlite::Connection::open(&snap).unwrap();
    let v: Vec<u8> = c.query_row("SELECT v FROM kv WHERE k = 'nova'", [], |r| r.get(0)).unwrap();
    assert_eq!(v, b"segredo-mais-novo");
    let uv: i64 = c.query_row("PRAGMA user_version", [], |r| r.get(0)).unwrap();
    assert_eq!(uv, 7);
    drop(s);
    // reabre com a mesma chave; com outra chave não abre
    let s = Store::open(&path, &key).unwrap();
    assert!(s.kv_get("nova").unwrap().is_some());
    drop(s);
    let other = zeroize::Zeroizing::new([7u8; 32]);
    assert!(Store::open(&path, &other).is_err(), "outra chave não abre");
}
