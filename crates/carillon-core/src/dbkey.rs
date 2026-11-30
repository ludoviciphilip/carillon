//! Chave do banco local (SQLCipher). 32 bytes aleatórios, guardados conforme o sistema:
//!
//! - **Windows**: protegida pelo DPAPI (só o seu usuário do Windows, neste PC, abre).
//! - **Linux/macOS**, instalação normal: no chaveiro do sistema (Secret Service:
//!   GNOME Keyring, KWallet…), destravado no login.
//! - Sem chaveiro (ou em pastas de teste): num arquivo só seu (0600) ao lado do banco.
//!
//! O arquivo `db.key` diz onde a chave está: `CDK1` + tipo + conteúdo.

use std::path::Path;
#[cfg(not(windows))]
use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"CDK1";
const RAW: u8 = 1;
const DPAPI: u8 = 2;
const KEYRING: u8 = 3;

pub type Key = Zeroizing<[u8; 32]>;

/// Onde a chave do banco está guardada (para mostrar nas Configurações).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyStore {
    File,
    Dpapi,
    Keyring,
}

impl KeyStore {
    pub fn label(self) -> &'static str {
        match self {
            KeyStore::File => "num arquivo protegido ao lado do banco",
            KeyStore::Dpapi => "protegida pelo Windows (DPAPI)",
            KeyStore::Keyring => "no chaveiro do sistema",
        }
    }
}

/// Lê a chave ou cria uma. `os_keyring`: pode usar o chaveiro do sistema (só na
/// instalação normal; testes e pastas customizadas usam arquivo).
pub async fn load_or_create(data_dir: &Path, os_keyring: bool) -> Result<(Key, KeyStore)> {
    let path = data_dir.join("db.key");
    if let Ok(raw) = std::fs::read(&path) {
        return load(data_dir, &raw).await.with_context(|| format!("lendo a chave do banco ({})", path.display()));
    }
    let mut key: Key = Zeroizing::new(rand::random());
    // vazio na criação: nunca deve acontecer, mas não pode virar chave zero
    if key.iter().all(|b| *b == 0) {
        key = Zeroizing::new(rand::random());
    }
    let (tag, payload, store): (u8, Vec<u8>, KeyStore) = {
        #[cfg(windows)]
        {
            let _ = os_keyring;
            (DPAPI, dpapi::protect(&key[..])?, KeyStore::Dpapi)
        }
        #[cfg(not(windows))]
        {
            if os_keyring && keyring::store(data_dir, &key).await.is_ok() {
                (KEYRING, Vec::new(), KeyStore::Keyring)
            } else {
                (RAW, key.to_vec(), KeyStore::File)
            }
        }
    };
    let mut out = MAGIC.to_vec();
    out.push(tag);
    out.extend_from_slice(&payload);
    write_private(&path, &out)?;
    tracing::info!(store = ?store, "chave do banco criada");
    Ok((key, store))
}

async fn load(data_dir: &Path, raw: &[u8]) -> Result<(Key, KeyStore)> {
    if raw.len() < 5 || &raw[..4] != MAGIC {
        bail!("arquivo de chave inválido");
    }
    let body = &raw[5..];
    match raw[4] {
        RAW => {
            let arr: [u8; 32] = body.try_into().map_err(|_| anyhow!("chave com tamanho errado"))?;
            Ok((Zeroizing::new(arr), KeyStore::File))
        }
        DPAPI => {
            #[cfg(windows)]
            {
                let v = Zeroizing::new(dpapi::unprotect(body)?);
                let arr: [u8; 32] = v.as_slice().try_into().map_err(|_| anyhow!("chave com tamanho errado"))?;
                Ok((Zeroizing::new(arr), KeyStore::Dpapi))
            }
            #[cfg(not(windows))]
            {
                let _ = (data_dir, body);
                bail!("esta chave é do Windows (DPAPI)")
            }
        }
        KEYRING => {
            #[cfg(not(windows))]
            {
                let k = keyring::load(data_dir).await?;
                Ok((k, KeyStore::Keyring))
            }
            #[cfg(windows)]
            {
                let _ = data_dir;
                bail!("esta chave está num chaveiro do Linux")
            }
        }
        t => bail!("tipo de chave desconhecido ({t})"),
    }
}

fn write_private(path: &Path, data: &[u8]) -> Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, data).with_context(|| format!("salvando {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

/// Apaga a chave do chaveiro do sistema (testes / apagar a conta deste aparelho).
#[cfg(not(windows))]
pub async fn forget_keyring(data_dir: &Path) -> Result<()> {
    keyring::forget(data_dir).await
}

/// `PRAGMA key` com a chave crua (sem PBKDF2: ela já é aleatória).
pub fn pragma(key: &Key) -> Zeroizing<String> {
    Zeroizing::new(format!("x'{}'", hex::encode_upper(&key[..])))
}

#[cfg(not(windows))]
mod keyring {
    use super::*;

    fn attrs(data_dir: &Path) -> Vec<(&'static str, String)> {
        vec![("application", "carillon".into()), ("purpose", "db-key".into()), ("dir", data_dir.display().to_string())]
    }

    async fn ring() -> Result<oo7::Keyring> {
        tokio::time::timeout(Duration::from_secs(5), oo7::Keyring::new())
            .await
            .map_err(|_| anyhow!("o chaveiro do sistema não respondeu"))?
            .map_err(|e| anyhow!("chaveiro do sistema indisponível: {e}"))
    }

    pub async fn store(data_dir: &Path, key: &Key) -> Result<()> {
        let r = ring().await?;
        let a = attrs(data_dir);
        let a: Vec<(&str, &str)> = a.iter().map(|(k, v)| (*k, v.as_str())).collect();
        tokio::time::timeout(Duration::from_secs(30), async {
            r.unlock().await.map_err(|e| anyhow!("{e}"))?;
            r.create_item("Carillon — chave do banco de mensagens", &a, &key[..], true).await.map_err(|e| anyhow!("{e}"))
        })
        .await
        .map_err(|_| anyhow!("o chaveiro do sistema não respondeu"))??;
        // confere que dá para ler de volta antes de confiar nele
        let back = load(data_dir).await?;
        if back[..] != key[..] {
            bail!("o chaveiro devolveu outra chave");
        }
        Ok(())
    }

    pub async fn forget(data_dir: &Path) -> Result<()> {
        let r = ring().await?;
        let a = attrs(data_dir);
        let a: Vec<(&str, &str)> = a.iter().map(|(k, v)| (*k, v.as_str())).collect();
        r.delete(&a).await.map_err(|e| anyhow!("{e}"))
    }

    pub async fn load(data_dir: &Path) -> Result<Key> {
        let r = ring().await?;
        let a = attrs(data_dir);
        let a: Vec<(&str, &str)> = a.iter().map(|(k, v)| (*k, v.as_str())).collect();
        tokio::time::timeout(Duration::from_secs(60), async {
            r.unlock().await.map_err(|e| anyhow!("{e}"))?;
            let items = r.search_items(&a).await.map_err(|e| anyhow!("{e}"))?;
            let it = items.first().ok_or_else(|| anyhow!("a chave do banco sumiu do chaveiro do sistema"))?;
            if it.is_locked().await.unwrap_or(false) {
                it.unlock().await.map_err(|e| anyhow!("{e}"))?;
            }
            let s = it.secret().await.map_err(|e| anyhow!("{e}"))?;
            let arr: [u8; 32] = (&s[..]).try_into().map_err(|_| anyhow!("chave com tamanho errado no chaveiro"))?;
            Ok(Zeroizing::new(arr))
        })
        .await
        .map_err(|_| anyhow!("o chaveiro do sistema não respondeu (está travado?)"))?
    }
}

#[cfg(windows)]
mod dpapi {
    use anyhow::{Result, bail};
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };

    const ENTROPY: &[u8] = b"carillon-db-key-v1";

    fn blob(b: &[u8]) -> CRYPT_INTEGER_BLOB {
        CRYPT_INTEGER_BLOB { cbData: b.len() as u32, pbData: b.as_ptr() as *mut u8 }
    }

    pub fn protect(data: &[u8]) -> Result<Vec<u8>> {
        let input = blob(data);
        let ent = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: ponteiros válidos durante a chamada; a saída é liberada com LocalFree
        let ok = unsafe {
            CryptProtectData(&input, std::ptr::null(), &ent, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if ok == 0 {
            bail!("o Windows recusou proteger a chave (DPAPI)");
        }
        // SAFETY: o DPAPI devolveu cbData bytes em pbData
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
        unsafe { LocalFree(out.pbData as _) };
        Ok(v)
    }

    pub fn unprotect(data: &[u8]) -> Result<Vec<u8>> {
        let input = blob(data);
        let ent = blob(ENTROPY);
        let mut out = CRYPT_INTEGER_BLOB::default();
        // SAFETY: idem
        let ok = unsafe {
            CryptUnprotectData(&input, std::ptr::null_mut(), &ent, std::ptr::null(), std::ptr::null(), CRYPTPROTECT_UI_FORBIDDEN, &mut out)
        };
        if ok == 0 {
            bail!("o Windows não abriu a chave do banco (DPAPI): ela é de outro usuário ou outro PC");
        }
        // SAFETY: idem
        let v = unsafe { std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec() };
        unsafe {
            std::ptr::write_bytes(out.pbData, 0, out.cbData as usize);
            LocalFree(out.pbData as _);
        }
        Ok(v)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn arquivo_ida_e_volta() {
        let d = tempfile::tempdir().unwrap();
        let (k1, s1) = load_or_create(d.path(), false).await.unwrap();
        let (k2, s2) = load_or_create(d.path(), false).await.unwrap();
        assert_eq!(k1[..], k2[..]);
        assert_eq!(s1, s2);
        assert!(pragma(&k1).starts_with("x'") && pragma(&k1).len() == 67);
    }
}
