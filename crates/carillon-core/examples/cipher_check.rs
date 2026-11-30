//! Confere que o SQLCipher está linkado: `cargo run -p carillon-core --example cipher_check`
fn main() {
    let p = std::env::temp_dir().join("carillon-cipher-check.db");
    let _ = std::fs::remove_file(&p);
    let key = "x'2DD29CA851E7B56E4697B0E1F08507293D761A05CE4D1B628663F411A8086D99'";
    let c = rusqlite::Connection::open(&p).unwrap();
    c.pragma_update(None, "key", key).unwrap();
    c.execute_batch("CREATE TABLE t(a TEXT); INSERT INTO t VALUES ('segredo do carillon');").unwrap();
    drop(c);
    let raw = std::fs::read(&p).unwrap();
    let plain = raw.windows(7).any(|w| w == b"segredo");
    let c = rusqlite::Connection::open(&p).unwrap();
    let nokey = c.query_row("SELECT count(*) FROM t", [], |r| r.get::<_, i64>(0)).is_err();
    let c = rusqlite::Connection::open(&p).unwrap();
    c.pragma_update(None, "key", key).unwrap();
    let v: String = c.query_row("SELECT a FROM t", [], |r| r.get(0)).unwrap();
    let ver: String = c.query_row("PRAGMA cipher_version", [], |r| r.get(0)).unwrap();
    let prov: String = c.query_row("PRAGMA cipher_provider", [], |r| r.get(0)).unwrap();
    println!("texto em claro no arquivo: {plain}; sem chave falha: {nokey}; com chave: {v}; sqlcipher {ver} ({prov})");
    assert!(!plain && nokey && v == "segredo do carillon");
    let _ = std::fs::remove_file(&p);
}
