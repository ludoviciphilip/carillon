//! Identidade: chave-mestra (da frase de recuperação) + chaves de aparelho.
//!
//! - A **conta** é a chave pública da chave-mestra (`UserId`). A chave-mestra
//!   sai de 24 palavras (BIP39) e **nunca fica gravada no disco**: só existe
//!   na frase anotada pela pessoa.
//! - Cada **aparelho** tem a própria chave (a do iroh, `DeviceId`), gerada ao
//!   acaso na instalação. A mestra assina um `DeviceCert` dizendo "este
//!   aparelho é desta conta".
//! - Para expulsar aparelhos perdidos/roubados/clonados, a mestra assina uma
//!   `Revocation` com `not_before`: certificados emitidos antes disso deixam
//!   de valer. Quem restaura com a frase emite um certificado novo, depois
//!   dessa data, e segue normalmente.

use anyhow::{Context, Result, anyhow, bail, ensure};
use bip39::{Language, Mnemonic};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

pub type UserId = PublicKey;
pub type DeviceId = PublicKey;

const CERT_CTX: &[u8] = b"carillon/device-cert/v1";
const REVOKE_CTX: &[u8] = b"carillon/revocation/v1";

/// Gera uma frase nova de 24 palavras (em português).
pub fn new_phrase() -> String {
    let mut entropy: [u8; 32] = rand::random();
    let m = Mnemonic::from_entropy_in(Language::Portuguese, &entropy).expect("32 bytes");
    entropy.zeroize();
    m.words().collect::<Vec<_>>().join(" ")
}

/// Normaliza o que a pessoa digitou: minúsculas, espaços simples, sem números
/// de posição ("1. abacate 2. abalar") e sem pontuação.
pub fn normalize_phrase(s: &str) -> String {
    s.to_lowercase()
        .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
        .map(|w| w.trim_matches(|c: char| !c.is_alphabetic()))
        .filter(|w| !w.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Chave-mestra a partir da frase (português ou inglês).
pub fn master_from_phrase(phrase: &str) -> Result<SecretKey> {
    let norm = normalize_phrase(phrase);
    let n = norm.split(' ').filter(|w| !w.is_empty()).count();
    ensure!(n == 24, "a frase tem 24 palavras (você digitou {n})");
    let m = Mnemonic::parse_in_normalized(Language::Portuguese, &norm)
        .or_else(|_| Mnemonic::parse_in_normalized(Language::English, &norm))
        .map_err(|e| match e {
            bip39::Error::UnknownWord(i) => anyhow!(
                "a palavra nº {} (\"{}\") não existe na lista",
                i + 1,
                norm.split(' ').nth(i).unwrap_or("")
            ),
            bip39::Error::InvalidChecksum => {
                anyhow!("as palavras existem, mas a frase não confere: veja se alguma está trocada ou fora de ordem")
            }
            other => anyhow!("frase inválida: {other}"),
        })?;
    let mut entropy = m.to_entropy();
    let hk = hkdf::Hkdf::<sha2::Sha256>::new(Some(b"carillon/master/v1"), &entropy);
    let mut okm = [0u8; 32];
    hk.expand(b"ed25519", &mut okm).map_err(|_| anyhow!("hkdf"))?;
    entropy.zeroize();
    let key = SecretKey::from_bytes(&okm);
    okm.zeroize();
    Ok(key)
}

/// Algumas posições (1-based) para conferir se a pessoa anotou a frase.
pub fn check_positions() -> [usize; 3] {
    let mut v: Vec<usize> = (1..=24).collect();
    let mut out = [0usize; 3];
    for o in out.iter_mut() {
        let i = rand::random_range(0..v.len());
        *o = v.remove(i);
    }
    out.sort();
    out
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DeviceCert {
    pub user: [u8; 32],
    pub device: [u8; 32],
    pub name: String,
    /// ms desde 1970.
    pub issued_at: i64,
    pub sig: Vec<u8>,
}

impl DeviceCert {
    fn payload(user: &[u8; 32], device: &[u8; 32], name: &str, issued_at: i64) -> Vec<u8> {
        let mut p = CERT_CTX.to_vec();
        p.extend_from_slice(user);
        p.extend_from_slice(device);
        p.extend_from_slice(&issued_at.to_be_bytes());
        p.extend_from_slice(name.as_bytes());
        p
    }

    pub fn issue(master: &SecretKey, device: &DeviceId, name: &str, issued_at: i64) -> Self {
        let user = *master.public().as_bytes();
        let device = *device.as_bytes();
        let name: String = name.chars().take(48).collect();
        let sig = master.sign(&Self::payload(&user, &device, &name, issued_at));
        DeviceCert { user, device, name, issued_at, sig: sig.to_bytes().to_vec() }
    }

    /// Confere a assinatura; devolve (conta, aparelho).
    pub fn verify(&self) -> Result<(UserId, DeviceId)> {
        let user = PublicKey::from_bytes(&self.user).context("conta inválida")?;
        let device = PublicKey::from_bytes(&self.device).context("aparelho inválido")?;
        let sig: [u8; 64] = self.sig.as_slice().try_into().context("assinatura com tamanho errado")?;
        user.verify(
            &Self::payload(&self.user, &self.device, &self.name, self.issued_at),
            &Signature::from_bytes(&sig),
        )
        .map_err(|_| anyhow!("assinatura do aparelho não confere"))?;
        Ok((user, device))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Revocation {
    pub user: [u8; 32],
    /// Certificados com `issued_at` menor que isto não valem mais.
    pub not_before: i64,
    pub sig: Vec<u8>,
}

impl Revocation {
    fn payload(user: &[u8; 32], not_before: i64) -> Vec<u8> {
        let mut p = REVOKE_CTX.to_vec();
        p.extend_from_slice(user);
        p.extend_from_slice(&not_before.to_be_bytes());
        p
    }

    pub fn issue(master: &SecretKey, not_before: i64) -> Self {
        let user = *master.public().as_bytes();
        let sig = master.sign(&Self::payload(&user, not_before));
        Revocation { user, not_before, sig: sig.to_bytes().to_vec() }
    }

    pub fn verify(&self) -> Result<UserId> {
        let user = PublicKey::from_bytes(&self.user).context("conta inválida")?;
        let sig: [u8; 64] = self.sig.as_slice().try_into().context("assinatura com tamanho errado")?;
        user.verify(&Self::payload(&self.user, self.not_before), &Signature::from_bytes(&sig))
            .map_err(|_| anyhow!("assinatura da revogação não confere"))?;
        Ok(user)
    }
}

/// O que fica gravado no aparelho (`account.bin`): o certificado deste
/// aparelho e a revogação mais recente que ele conhece. Nada de chave-mestra.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Account {
    pub cert: DeviceCert,
    pub revocation: Option<Revocation>,
}

impl Account {
    pub fn user(&self) -> UserId {
        PublicKey::from_bytes(&self.cert.user).expect("conta verificada ao carregar")
    }

    pub fn load(path: &std::path::Path, device: &DeviceId) -> Result<Option<Account>> {
        let Ok(b) = std::fs::read(path) else { return Ok(None) };
        let a: Account = postcard::from_bytes(&b).context("account.bin ilegível")?;
        let (_, dev) = a.cert.verify()?;
        if dev != *device {
            bail!("o certificado salvo é de outro aparelho (identity.key foi trocada?)");
        }
        Ok(Some(a))
    }

    pub fn save(&self, path: &std::path::Path) -> Result<()> {
        let tmp = path.with_extension("tmp");
        std::fs::write(&tmp, postcard::to_stdvec(self)?)?;
        std::fs::rename(&tmp, path)?;
        Ok(())
    }
}

/// Nome deste aparelho (aparece para você e seus amigos).
pub fn device_name() -> String {
    let host = std::env::var("COMPUTERNAME")
        .ok()
        .or_else(|| std::fs::read_to_string("/etc/hostname").ok())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "PC".into());
    let os = match std::env::consts::OS {
        "windows" => "Windows",
        "linux" => "Linux",
        "macos" => "macOS",
        o => o,
    };
    format!("{host} ({os})")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frase_gera_sempre_a_mesma_conta() {
        let p = new_phrase();
        assert_eq!(p.split(' ').count(), 24);
        let a = master_from_phrase(&p).unwrap();
        // números, vírgulas e maiúsculas não atrapalham
        let messy: String = p
            .split(' ')
            .enumerate()
            .map(|(i, w)| format!("{}. {}", i + 1, w.to_uppercase()))
            .collect::<Vec<_>>()
            .join(", ");
        let b = master_from_phrase(&messy).unwrap();
        assert_eq!(a.public(), b.public());
        // trocar duas palavras de lugar quebra o checksum (quase sempre)
        let mut w: Vec<&str> = p.split(' ').collect();
        w.swap(0, 23);
        if w[0] != w[23] {
            assert!(master_from_phrase(&w.join(" ")).is_err());
        }
        assert!(master_from_phrase("abacate abalar").is_err());
    }

    #[test]
    fn certificado_e_revogacao() {
        let master = master_from_phrase(&new_phrase()).unwrap();
        let dev = SecretKey::generate().public();
        let c = DeviceCert::issue(&master, &dev, "PC do Luis", 1000);
        assert_eq!(c.verify().unwrap(), (master.public(), dev));
        let mut bad = c.clone();
        bad.issued_at = 999_999;
        assert!(bad.verify().is_err(), "data adulterada");
        let mut bad = c.clone();
        bad.device = *SecretKey::generate().public().as_bytes();
        assert!(bad.verify().is_err(), "aparelho trocado");
        let other = SecretKey::generate();
        let forged = DeviceCert { sig: other.sign(b"x").to_bytes().to_vec(), ..c.clone() };
        assert!(forged.verify().is_err());
        let r = Revocation::issue(&master, 2000);
        assert_eq!(r.verify().unwrap(), master.public());
        let mut r2 = r.clone();
        r2.not_before = 1;
        assert!(r2.verify().is_err());
    }
}
