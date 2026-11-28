//! Backup da conta deste aparelho: arquivo `.carillon` cifrado com senha
//! (Argon2id → XChaCha20-Poly1305).
//!
//! Leva a chave do aparelho, o certificado e o banco (amigos + conversas).
//! Restaurar = este aparelho "se muda" para o PC novo. Por isso a senha é
//! obrigatória e o arquivo deve ser guardado como a frase de recuperação.
//! Mídia em cache não vai junto (as imagens são baixadas de novo dos amigos).

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail, ensure};
use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::{
    XChaCha20Poly1305, XNonce,
    aead::{Aead, KeyInit},
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

const MAGIC: &[u8] = b"CARILLON-BACKUP\x01";
const PENDING: &str = "import-pending";

#[derive(Serialize, Deserialize)]
struct Bundle {
    identity_key: Vec<u8>,
    account: Vec<u8>,
    db: Vec<u8>,
    created: i64,
}

fn derive(password: &str, salt: &[u8]) -> Result<[u8; 32]> {
    let params = Params::new(64 * 1024, 3, 1, Some(32)).map_err(|e| anyhow!("{e}"))?;
    let mut key = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), salt, &mut key)
        .map_err(|e| anyhow!("{e}"))?;
    Ok(key)
}

/// Senha mínima razoável para um arquivo que vale a conta inteira.
pub fn check_password(p: &str) -> Result<()> {
    ensure!(p.chars().count() >= 8, "use pelo menos 8 caracteres");
    Ok(())
}

pub async fn export(data_dir: &Path, db_snapshot: &Path, dest: &Path, password: &str) -> Result<()> {
    check_password(password)?;
    let bundle = Bundle {
        identity_key: std::fs::read(data_dir.join("identity.key"))?,
        account: std::fs::read(data_dir.join("account.bin")).context("crie a conta antes de exportar")?,
        db: std::fs::read(db_snapshot)?,
        created: crate::store::now_ms(),
    };
    let mut plain = postcard::to_stdvec(&bundle)?;
    let password = password.to_string();
    let dest = dest.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let salt: [u8; 16] = rand::random();
        let nonce: [u8; 24] = rand::random();
        let mut key = derive(&password, &salt)?;
        let cipher = XChaCha20Poly1305::new((&key).into());
        key.zeroize();
        let ct = cipher
            .encrypt(XNonce::from_slice(&nonce), plain.as_slice())
            .map_err(|_| anyhow!("falha ao cifrar"))?;
        plain.zeroize();
        let mut out = MAGIC.to_vec();
        out.extend_from_slice(&salt);
        out.extend_from_slice(&nonce);
        out.extend_from_slice(&ct);
        let tmp = dest.with_extension("tmp");
        std::fs::write(&tmp, out)?;
        std::fs::rename(&tmp, &dest)?;
        Ok(())
    })
    .await?
}

/// Confere a senha e deixa os arquivos prontos em `import-pending/`; eles
/// entram no lugar na próxima vez que o nó iniciar (com o banco fechado).
pub fn import(src: &Path, password: &str, data_dir: &Path) -> Result<()> {
    let raw = std::fs::read(src).with_context(|| format!("abrindo {}", src.display()))?;
    ensure!(raw.starts_with(MAGIC), "isto não é um backup do Carillon");
    let rest = &raw[MAGIC.len()..];
    ensure!(rest.len() > 40, "backup truncado");
    let (salt, rest) = rest.split_at(16);
    let (nonce, ct) = rest.split_at(24);
    let mut key = derive(password, salt)?;
    let cipher = XChaCha20Poly1305::new((&key).into());
    key.zeroize();
    let mut plain = cipher
        .decrypt(XNonce::from_slice(nonce), ct)
        .map_err(|_| anyhow!("senha errada (ou arquivo corrompido)"))?;
    let b: Bundle = postcard::from_bytes(&plain).context("backup ilegível")?;
    plain.zeroize();
    ensure!(b.identity_key.len() == 32, "chave inválida no backup");
    let dir = data_dir.join(PENDING);
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("identity.key"), &b.identity_key)?;
    std::fs::write(dir.join("account.bin"), &b.account)?;
    std::fs::write(dir.join("carillon.db"), &b.db)?;
    std::fs::write(dir.join("ok"), b"1")?;
    Ok(())
}

/// Chamado no início do nó, antes de abrir o banco.
pub fn apply_pending_import(data_dir: &Path) -> Result<()> {
    let dir = data_dir.join(PENDING);
    if !dir.join("ok").exists() {
        if dir.exists() {
            let _ = std::fs::remove_dir_all(&dir);
        }
        return Ok(());
    }
    for f in ["carillon.db-wal", "carillon.db-shm"] {
        let _ = std::fs::remove_file(data_dir.join(f));
    }
    for f in ["identity.key", "account.bin", "carillon.db"] {
        let src = dir.join(f);
        if !src.exists() {
            bail!("importação incompleta: falta {f}");
        }
        let dst = data_dir.join(f);
        let _ = std::fs::remove_file(&dst);
        std::fs::rename(&src, &dst).or_else(|_| std::fs::copy(&src, &dst).map(|_| ()))?;
    }
    // O cache de imagens era do aparelho antigo.
    let _ = std::fs::remove_dir_all(data_dir.join("media"));
    std::fs::remove_dir_all(&dir)?;
    tracing::info!("backup importado");
    Ok(())
}
