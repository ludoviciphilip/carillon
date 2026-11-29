//! Atualização automática: baixa o manifesto assinado, confere, baixa o
//! binário novo, confere o SHA-256 e troca o executável no lugar. A versão
//! nova entra quando o app reabre.

use std::{path::PathBuf, sync::OnceLock, time::Duration};

use anyhow::{Context, Result, anyhow, bail};
use carillon_core::release::{self, Manifest};
use iced::futures::{SinkExt, Stream};

pub const CURRENT: &str = env!("CARGO_PKG_VERSION");
const DEFAULT_URL: &str = "https://github.com/ludoviciphilip/carillon/releases/latest/download/latest.json";
/// De quanto em quanto tempo procurar (além de ao abrir).
pub const EVERY: Duration = Duration::from_secs(6 * 3600);

static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();

/// Guarda o caminho do executável ao iniciar (depois da troca, no Linux,
/// `/proc/self/exe` passa a apontar para "… (deleted)").
pub fn remember_exe() {
    EXE.get_or_init(|| {
        std::env::var_os("APPIMAGE").map(PathBuf::from).or_else(|| std::env::current_exe().ok())
    });
}

pub fn exe() -> Option<PathBuf> {
    EXE.get().cloned().flatten()
}

/// URL do manifesto. Builds de desenvolvimento não se atualizam (a não ser
/// que `CARILLON_UPDATE_URL` aponte para algum lugar, para testes).
pub fn url() -> Option<String> {
    match std::env::var("CARILLON_UPDATE_URL") {
        Ok(u) if u.is_empty() || u == "0" => None,
        Ok(u) => Some(u),
        Err(_) if cfg!(debug_assertions) => None,
        Err(_) => Some(DEFAULT_URL.into()),
    }
}

pub fn enabled() -> bool {
    url().is_some()
}

/// Qual arquivo do manifesto serve para esta instalação. O AppImage se troca
/// inteiro (`linux-x86_64-appimage`); o resto, só o executável.
pub fn asset_key() -> String {
    if std::env::var_os("APPIMAGE").is_some() {
        format!("{}-appimage", release::platform())
    } else {
        release::platform()
    }
}

/// Instalado pelo gerenciador de pacotes (.deb, Arch...): não se troca sozinho,
/// só avisa (o sistema atualiza).
pub fn packaged() -> bool {
    cfg!(target_os = "linux")
        && std::env::var_os("APPIMAGE").is_none()
        && exe().is_some_and(|p| p.starts_with("/usr/") || p.starts_with("/opt/"))
}

/// Página das versões (para quem instalou por pacote).
pub const RELEASES_PAGE: &str = "https://github.com/ludoviciphilip/carillon/releases/latest";

#[derive(Debug, Clone)]
pub enum State {
    Checking,
    UpToDate,
    /// Há versão nova (auto-atualização desligada).
    Available(Manifest),
    Downloading { version: String, done: u64, total: u64 },
    /// Já instalada: falta reabrir.
    Ready(String),
    Failed(String),
}

#[derive(Debug, Clone)]
pub enum Progress {
    Bytes(u64, u64),
    Done(Result<String, String>),
}

pub(crate) fn client() -> Result<reqwest::Client> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    Ok(reqwest::Client::builder()
        .user_agent(concat!("Carillon/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(Duration::from_secs(15))
        .build()?)
}

async fn get(c: &reqwest::Client, url: &str) -> Result<Vec<u8>> {
    if let Some(path) = url.strip_prefix("file://") {
        return Ok(tokio::fs::read(path).await?);
    }
    let r = c.get(url).timeout(Duration::from_secs(30)).send().await?;
    if !r.status().is_success() {
        bail!("{} ao baixar {url}", r.status());
    }
    Ok(r.bytes().await?.to_vec())
}

/// `Some(manifesto)` se houver versão nova para esta plataforma.
pub async fn check() -> Result<Option<Manifest>> {
    let url = url().context("atualizações desligadas nesta versão")?;
    let c = client()?;
    let json = get(&c, &url).await.context("não consegui falar com o servidor de atualizações")?;
    let sig = get(&c, &format!("{url}.sig")).await?;
    let m = release::verify(&json, &String::from_utf8_lossy(&sig))?;
    if !release::newer(&m.version, CURRENT) || (!packaged() && !m.assets.contains_key(&asset_key())) {
        return Ok(None);
    }
    Ok(Some(m))
}

/// Baixa, confere e instala. Emite progresso e, no fim, a versão instalada.
pub fn install(m: Manifest, work_dir: PathBuf) -> impl Stream<Item = Progress> {
    iced::stream::channel(32, async move |mut out| {
        let res = install_inner(&m, &work_dir, &mut out).await.map(|_| m.version.clone());
        let _ = out.send(Progress::Done(res.map_err(|e| format!("{e:#}")))).await;
    })
}

async fn install_inner(
    m: &Manifest,
    work_dir: &std::path::Path,
    out: &mut iced::futures::channel::mpsc::Sender<Progress>,
) -> Result<()> {
    if packaged() {
        bail!("instalado pelo gerenciador de pacotes: atualize por ele");
    }
    let asset = m.assets.get(&asset_key()).context("sem binário para este sistema")?.clone();
    let data = if let Some(path) = asset.url.strip_prefix("file://") {
        tokio::fs::read(path).await?
    } else {
        let c = client()?;
        let mut r = c.get(&asset.url).timeout(Duration::from_secs(900)).send().await?;
        if !r.status().is_success() {
            bail!("{} ao baixar a atualização", r.status());
        }
        let mut data = Vec::with_capacity(asset.size as usize);
        while let Some(chunk) = r.chunk().await? {
            data.extend_from_slice(&chunk);
            if data.len() as u64 > asset.size {
                bail!("arquivo maior que o anunciado");
            }
            let _ = out.try_send(Progress::Bytes(data.len() as u64, asset.size));
        }
        data
    };
    release::check_asset(&asset, &data)?;

    let exe = exe().context("não sei onde o Carillon está instalado")?;
    let dir = work_dir.join("update");
    tokio::fs::create_dir_all(&dir).await?;
    let new = dir.join(if cfg!(windows) { "carillon-new.exe" } else { "carillon-new" });
    tokio::fs::write(&new, &data).await?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o755))?;
    }
    let res = tokio::task::spawn_blocking(move || replace(&exe, &new)).await?;
    let _ = tokio::fs::remove_dir_all(&dir).await;
    res
}

/// Troca o executável `exe` (que pode ser este processo) pelo arquivo `new`.
fn replace(exe: &std::path::Path, new: &std::path::Path) -> Result<()> {
    let current = std::env::current_exe().ok();
    let same = current
        .as_ref()
        .and_then(|c| c.canonicalize().ok())
        .zip(exe.canonicalize().ok())
        .is_some_and(|(a, b)| a == b);
    let r = if same {
        self_replace::self_replace(new)
    } else {
        // AppImage etc.: o executável não é o processo atual
        let tmp = exe.with_extension("new");
        std::fs::copy(new, &tmp).and_then(|_| std::fs::rename(&tmp, exe))
    };
    r.map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied {
            anyhow!("sem permissão para trocar {} (baixe a versão nova pelo site)", exe.display())
        } else {
            anyhow!("não consegui trocar o executável: {e}")
        }
    })
}
