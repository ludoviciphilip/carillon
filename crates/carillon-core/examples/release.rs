//! Ferramenta de release (só para quem publica o Carillon).
//!
//!   cargo run -p carillon-core --example release -- keygen
//!       cria ~/.config/carillon/release.key e imprime a chave pública
//!   cargo run -p carillon-core --example release -- sign <versão> <notas.txt> <pasta>
//!       a pasta tem os binários: carillon-windows-x86_64.exe, carillon-linux-x86_64
//!       gera <pasta>/latest.json e latest.json.sig
//!
//! `CARILLON_RELEASE_KEY` troca o caminho da chave; `CARILLON_RELEASE_BASE` troca
//! a URL base (padrão: download da tag no GitHub).

use std::{collections::BTreeMap, path::PathBuf};

use anyhow::{Context, Result, bail};
use carillon_core::release::{Asset, Manifest, sha256_hex, sign};
use iroh::SecretKey;

const ASSETS: &[(&str, &str)] = &[
    ("windows-x86_64", "carillon-windows-x86_64.exe"),
    ("linux-x86_64", "carillon-linux-x86_64"),
    ("linux-x86_64-appimage", "Carillon-x86_64.AppImage"),
];

fn key_path() -> PathBuf {
    std::env::var_os("CARILLON_RELEASE_KEY").map(PathBuf::from).unwrap_or_else(|| {
        dirs::config_dir().unwrap().join("carillon").join("release.key")
    })
}

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        Some("keygen") => {
            let p = key_path();
            if p.exists() {
                bail!("{} já existe (não sobrescrevo: perder a chave impede novas atualizações)", p.display());
            }
            std::fs::create_dir_all(p.parent().unwrap())?;
            let key = SecretKey::generate();
            std::fs::write(&p, hex::encode(key.to_bytes()))?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600))?;
            }
            println!("chave salva em {}", p.display());
            println!("pública: {}", hex::encode(key.public().as_bytes()));
        }
        Some("pub") => {
            let key = load()?;
            println!("{}", hex::encode(key.public().as_bytes()));
        }
        Some("sign") => {
            let [_, version, notes, dir] = &args[..] else {
                bail!("uso: sign <versão> <notas.txt> <pasta>");
            };
            let key = load()?;
            let dir = PathBuf::from(dir);
            let version = version.trim_start_matches('v').to_string();
            let base = std::env::var("CARILLON_RELEASE_BASE").unwrap_or_else(|_| {
                format!("https://github.com/ludoviciphilip/carillon/releases/download/v{version}")
            });
            let mut assets = BTreeMap::new();
            for (plat, name) in ASSETS {
                let p = dir.join(name);
                let data = std::fs::read(&p).with_context(|| format!("faltou {}", p.display()))?;
                assets.insert(
                    plat.to_string(),
                    Asset { url: format!("{base}/{name}"), sha256: sha256_hex(&data), size: data.len() as u64 },
                );
            }
            let m = Manifest {
                version,
                date: carillon_core::store::now_ms(),
                notes: std::fs::read_to_string(notes)?.trim().to_string(),
                assets,
            };
            let json = serde_json::to_vec_pretty(&m)?;
            let sig = sign(&key, &json);
            std::fs::write(dir.join("latest.json"), &json)?;
            std::fs::write(dir.join("latest.json.sig"), &sig)?;
            println!("{}", String::from_utf8_lossy(&json));
            println!("assinado: {}", dir.join("latest.json.sig").display());
        }
        _ => bail!("uso: keygen | pub | sign <versão> <notas.txt> <pasta>"),
    }
    Ok(())
}

fn load() -> Result<SecretKey> {
    let p = key_path();
    let s = std::fs::read_to_string(&p).with_context(|| format!("lendo {}", p.display()))?;
    let b: [u8; 32] = hex::decode(s.trim())?.try_into().map_err(|_| anyhow::anyhow!("chave inválida"))?;
    Ok(SecretKey::from_bytes(&b))
}
