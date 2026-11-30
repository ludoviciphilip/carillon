//! Testa a chave do banco no chaveiro do sistema (Secret Service) e apaga no fim.
#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let d = std::env::temp_dir().join("carillon-dbkey-keyring");
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d)?;
    let (k1, s1) = carillon_core::dbkey::load_or_create(&d, true).await?;
    let (k2, s2) = carillon_core::dbkey::load_or_create(&d, true).await?;
    let file = std::fs::read(d.join("db.key"))?;
    println!("onde: {s1:?}/{s2:?}; mesma chave: {}; db.key tem {} bytes (a chave não está nele: {})",
        k1[..] == k2[..], file.len(), !file.windows(32).any(|w| w == &k1[..]));
    #[cfg(not(windows))]
    carillon_core::dbkey::forget_keyring(&d).await?;
    let _ = std::fs::remove_dir_all(&d);
    Ok(())
}
