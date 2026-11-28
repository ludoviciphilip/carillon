//! Atualizações assinadas.
//!
//! Cada versão publica um `latest.json` (manifesto) e `latest.json.sig`
//! (assinatura ed25519 da chave de release do projeto). O app só aceita o
//! manifesto se a assinatura bater com a chave pública embutida nele, e só
//! instala o binário se o SHA-256 bater com o do manifesto. Assim, nem o
//! GitHub, nem quem estiver no meio do caminho, nem (no futuro) um amigo que
//! repasse a atualização P2P consegue empurrar um executável adulterado.

use std::collections::BTreeMap;

use anyhow::{Context, Result, anyhow, ensure};
use iroh::{PublicKey, SecretKey, Signature};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// Chave pública de release do Carillon (a privada fica fora do repositório).
pub const RELEASE_KEY: &str = "85081e788aff4528f7cc9f2501687c3901b1044767bfda16a71b2b66efa7e3dc";

const CONTEXT: &[u8] = b"carillon/release/v1\n";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Asset {
    pub url: String,
    pub sha256: String,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Manifest {
    pub version: String,
    /// Data de publicação (ms desde 1970).
    pub date: i64,
    pub notes: String,
    /// Chave: `windows-x86_64`, `linux-x86_64`...
    pub assets: BTreeMap<String, Asset>,
}

/// Plataforma deste binário, no formato das chaves de `assets`.
pub fn platform() -> String {
    format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH)
}

fn payload(json: &[u8]) -> Vec<u8> {
    [CONTEXT, json].concat()
}

pub fn sign(key: &SecretKey, json: &[u8]) -> String {
    hex::encode(key.sign(&payload(json)).to_bytes())
}

/// Confere a assinatura e devolve o manifesto.
pub fn verify_with(key: &PublicKey, json: &[u8], sig_hex: &str) -> Result<Manifest> {
    let sig: [u8; 64] = hex::decode(sig_hex.trim())
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| anyhow!("assinatura ilegível"))?;
    key.verify(&payload(json), &Signature::from_bytes(&sig))
        .map_err(|_| anyhow!("assinatura da atualização não confere"))?;
    serde_json::from_slice(json).context("manifesto ilegível")
}

pub fn release_key() -> Result<PublicKey> {
    let b: [u8; 32] = hex::decode(RELEASE_KEY)
        .ok()
        .and_then(|b| b.try_into().ok())
        .ok_or_else(|| anyhow!("chave de release inválida"))?;
    Ok(PublicKey::from_bytes(&b)?)
}

pub fn verify(json: &[u8], sig_hex: &str) -> Result<Manifest> {
    verify_with(&release_key()?, json, sig_hex)
}

/// `a` é mais nova que `b`? (semver simples: 1.2.3 e 1.2.3-beta.1)
pub fn newer(a: &str, b: &str) -> bool {
    match (semver::Version::parse(a.trim_start_matches('v')), semver::Version::parse(b.trim_start_matches('v'))) {
        (Ok(a), Ok(b)) => a > b,
        _ => false,
    }
}

pub fn sha256_hex(data: &[u8]) -> String {
    hex::encode(Sha256::digest(data))
}

/// Confere o binário baixado contra o manifesto.
pub fn check_asset(asset: &Asset, data: &[u8]) -> Result<()> {
    ensure!(data.len() as u64 == asset.size, "tamanho diferente do anunciado");
    ensure!(sha256_hex(data) == asset.sha256.to_ascii_lowercase(), "arquivo adulterado ou corrompido");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        let mut assets = BTreeMap::new();
        assets.insert(
            "linux-x86_64".into(),
            Asset { url: "https://x/carillon".into(), sha256: sha256_hex(b"binario"), size: 7 },
        );
        Manifest { version: "0.3.0".into(), date: 1, notes: "novidades".into(), assets }
    }

    #[test]
    fn assina_e_confere() {
        let key = SecretKey::generate();
        let json = serde_json::to_vec_pretty(&manifest()).unwrap();
        let sig = sign(&key, &json);
        assert_eq!(verify_with(&key.public(), &json, &sig).unwrap(), manifest());

        // manifesto alterado
        let mut bad = json.clone();
        let i = bad.iter().position(|&c| c == b'3').unwrap();
        bad[i] = b'9';
        assert!(verify_with(&key.public(), &bad, &sig).is_err());
        // outra chave
        assert!(verify_with(&SecretKey::generate().public(), &json, &sig).is_err());
        // lixo
        assert!(verify_with(&key.public(), &json, "zz").is_err());
    }

    #[test]
    fn binario() {
        let m = manifest();
        let a = &m.assets["linux-x86_64"];
        assert!(check_asset(a, b"binario").is_ok());
        assert!(check_asset(a, b"binari0").is_err());
        assert!(check_asset(a, b"bin").is_err());
    }

    #[test]
    fn versoes() {
        assert!(newer("0.2.1", "0.2.0"));
        assert!(newer("v0.10.0", "0.9.9"));
        assert!(!newer("0.2.0", "0.2.0"));
        assert!(!newer("0.1.9", "0.2.0"));
        assert!(newer("0.3.0", "0.3.0-beta.1"));
        assert!(!newer("lixo", "0.1.0"));
    }

    #[test]
    fn chave_embutida_valida() {
        release_key().unwrap();
    }
}
