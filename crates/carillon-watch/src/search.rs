//! Busca no YouTube e no YouTube Music (sem conta) e capas.

use anyhow::Result;

use crate::{
    innertube::{self, RawHit},
    player::{block, http},
};

/// Um resultado de busca.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub id: String,
    pub title: String,
    /// Canal ou artista(s).
    pub artist: String,
    pub duration_ms: u64,
    /// Capa / miniatura (a menor que ainda fica boa numa lista).
    pub thumb: Option<String>,
}

fn hits(raw: Vec<RawHit>, want: u32) -> Vec<Hit> {
    raw.into_iter()
        .take(20)
        .map(|(id, title, artist, duration_ms, t)| {
            let thumb = t.iter().filter(|x| x.0 >= want).min_by_key(|x| x.0).or_else(|| t.iter().max_by_key(|x| x.0)).map(|x| x.1.clone());
            Hit { id, title, artist, duration_ms, thumb }
        })
        .collect()
}

/// Vídeos do YouTube.
pub fn videos(q: &str) -> Result<Vec<Hit>> {
    let q = q.to_string();
    block(async move { Ok(hits(innertube::search_videos(&q).await?, 168)) })
}

/// Músicas do YouTube Music.
pub fn tracks(q: &str) -> Result<Vec<Hit>> {
    let q = q.to_string();
    block(async move { Ok(hits(innertube::search_songs(&q).await?, 120)) })
}

/// Baixa uma imagem (capa).
pub fn image(url: &str) -> Result<Vec<u8>> {
    let url = url.to_string();
    block(async move {
        let r = http().get(&url).send().await?.error_for_status()?;
        anyhow::ensure!(r.content_length().unwrap_or(0) < 4 << 20, "imagem grande demais");
        Ok(r.bytes().await?.to_vec())
    })
}

/// Miniatura padrão de um vídeo pelo ID (para itens que vieram de link colado).
pub fn thumb_url(id: &str) -> String {
    format!("https://i.ytimg.com/vi/{id}/mqdefault.jpg")
}
