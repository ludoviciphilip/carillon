//! Cliente mínimo da API interna do YouTube ("innertube"): player, busca de vídeos e de
//! músicas. Sem conta, sem JavaScript e sem PO token.
//!
//! Para tocar usamos o cliente `VISIONOS` (o mesmo que o yt-dlp usa quando não há
//! runtime de JS): ele entrega URLs diretas, sem cifra nem anúncio, e que deixam baixar o
//! arquivo inteiro. Ele só exige um `visitorData`, que vem da página do YouTube e é
//! guardado por algumas horas. Quando o YouTube mudar, normalmente basta atualizar as
//! constantes abaixo (acompanhar `yt_dlp/extractor/youtube/_base.py`).

use std::{
    sync::OnceLock,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
use serde_json::{Value, json};

use crate::player::http;

/// Cliente que entrega as URLs (sem JS / PO token).
const PLAY_NAME: &str = "VISIONOS";
const PLAY_VERSION: &str = "1.02";
const PLAY_NUM: &str = "101";
pub(crate) const PLAY_UA: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 15_7_3) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/26.0 Safari/605.1.15";

/// Busca (site normal e YouTube Music).
const WEB_VERSION: &str = "2.20260708.00.00";
const MUSIC_VERSION: &str = "1.20260708.01.00";
const WEB_UA: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/140.0.0.0 Safari/537.36";

/// Filtros de busca: só vídeos / só músicas.
const ONLY_VIDEOS: &str = "EgIQAQ%3D%3D";
const ONLY_SONGS: &str = "EgWKAQIIAWoMEA4QChADEAQQCRAF";

/// Quanto tempo um visitorData vale (o YouTube aceita bem mais; renovamos cedo).
const VISITOR_TTL: Duration = Duration::from_secs(6 * 3600);

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

fn visitor_cache() -> &'static Mutex<Option<(String, u64)>> {
    static V: OnceLock<Mutex<Option<(String, u64)>>> = OnceLock::new();
    V.get_or_init(|| {
        // do disco (sobrevive a reiniciar o app)
        let disk = crate::player::storage().and_then(|d| std::fs::read_to_string(d.join("visitor")).ok()).and_then(|s| {
            let (t, v) = s.trim().split_once(' ')?;
            Some((v.to_string(), t.parse().ok()?))
        });
        Mutex::new(disk)
    })
}

/// visitorData (do cache ou de uma página do YouTube).
async fn visitor(fresh: bool) -> Result<String> {
    if !fresh
        && let Some((v, at)) = visitor_cache().lock().clone()
        && now().saturating_sub(at) < VISITOR_TTL.as_secs()
    {
        return Ok(v);
    }
    let page = http()
        .get("https://www.youtube.com/?hl=en")
        .header("User-Agent", WEB_UA)
        .header("Cookie", "SOCS=CAI")
        .send()
        .await?
        .error_for_status()?
        .text()
        .await?;
    let v = find_str(&page, "\"VISITOR_DATA\":\"").or_else(|| find_str(&page, "\"visitorData\":\"")).context("o YouTube não mandou um visitorData")?;
    *visitor_cache().lock() = Some((v.clone(), now()));
    if let Some(d) = crate::player::storage() {
        let _ = std::fs::create_dir_all(&d);
        let _ = std::fs::write(d.join("visitor"), format!("{} {v}", now()));
    }
    Ok(v)
}

fn find_str(s: &str, prefix: &str) -> Option<String> {
    let i = s.find(prefix)? + prefix.len();
    let rest = &s[i..];
    let end = rest.find('"')?;
    Some(rest[..end].to_string()).filter(|v| !v.is_empty())
}

async fn post(url: &str, body: Value, ua: &str, name_num: &str, version: &str, visitor: Option<&str>) -> Result<Value> {
    let mut r = http()
        .post(url)
        .header("Content-Type", "application/json")
        .header("User-Agent", ua)
        .header("X-YouTube-Client-Name", name_num)
        .header("X-YouTube-Client-Version", version)
        .header("Origin", if url.contains("music.") { "https://music.youtube.com" } else { "https://www.youtube.com" });
    if let Some(v) = visitor {
        r = r.header("X-Goog-Visitor-Id", v);
    }
    let resp = r.body(body.to_string()).send().await?;
    let status = resp.status();
    let text = resp.text().await?;
    if !status.is_success() {
        bail!("YouTube respondeu {status}");
    }
    Ok(serde_json::from_str(&text)?)
}

/// Um formato (faixa) do DASH.
#[derive(Debug, Clone)]
pub struct Format {
    pub itag: u32,
    pub mime: String,
    pub bitrate: u64,
    pub width: u32,
    pub height: u32,
    pub fps: u8,
    pub url: String,
    pub init: Option<(u64, u64)>,
    pub index: Option<(u64, u64)>,
    pub size: u64,
}

impl Format {
    pub fn is_h264(&self) -> bool {
        self.mime.starts_with("video/mp4") && self.mime.contains("avc1")
    }
    pub fn is_opus(&self) -> bool {
        self.mime.starts_with("audio/webm") && self.mime.contains("opus")
    }
}

#[derive(Debug, Clone)]
pub struct PlayerInfo {
    pub id: String,
    pub title: String,
    pub author: String,
    pub duration_ms: u64,
    pub formats: Vec<Format>,
}

fn range(v: &Value) -> Option<(u64, u64)> {
    let s = v.get("start")?.as_str()?.parse().ok()?;
    let e = v.get("end")?.as_str()?.parse().ok()?;
    Some((s, e))
}

fn num(v: &Value) -> u64 {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
}

/// Dados do vídeo e as URLs das faixas.
pub async fn player(id: &str) -> Result<PlayerInfo> {
    let mut last = anyhow!("falha desconhecida");
    for fresh in [false, true] {
        let vd = visitor(fresh).await?;
        let body = json!({
            "context": {"client": {
                "clientName": PLAY_NAME, "clientVersion": PLAY_VERSION, "deviceMake": "Apple", "deviceModel": "RealityDevice17,1",
                "userAgent": PLAY_UA, "osName": "visionOS", "osVersion": "26.5.23O471", "hl": "en", "gl": "US", "visitorData": vd,
            }},
            "videoId": id,
            "playbackContext": {"contentPlaybackContext": {"html5Preference": "HTML5_PREF_WANTS"}},
            "contentCheckOk": true,
            "racyCheckOk": true,
        });
        let p = post("https://www.youtube.com/youtubei/v1/player?prettyPrint=false", body, PLAY_UA, PLAY_NUM, PLAY_VERSION, Some(&vd)).await?;
        let status = p["playabilityStatus"]["status"].as_str().unwrap_or("");
        if status != "OK" {
            let reason = p["playabilityStatus"]["reason"].as_str().unwrap_or(status).to_string();
            last = anyhow!("o YouTube não liberou este vídeo: {reason}");
            // "confirme que você não é um robô": tenta com um visitorData novo
            if status == "LOGIN_REQUIRED" && !fresh {
                continue;
            }
            return Err(last);
        }
        let d = &p["videoDetails"];
        let formats = p["streamingData"]["adaptiveFormats"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|f| {
                        Some(Format {
                            itag: num(&f["itag"]) as u32,
                            mime: f["mimeType"].as_str()?.to_string(),
                            bitrate: num(&f["bitrate"]),
                            width: num(&f["width"]) as u32,
                            height: num(&f["height"]) as u32,
                            fps: num(&f["fps"]) as u8,
                            url: f["url"].as_str()?.to_string(),
                            init: range(&f["initRange"]),
                            index: range(&f["indexRange"]),
                            size: num(&f["contentLength"]),
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        if formats.is_empty() {
            bail!("o YouTube não mandou as faixas deste vídeo");
        }
        return Ok(PlayerInfo {
            id: id.to_string(),
            title: d["title"].as_str().unwrap_or_default().to_string(),
            author: d["author"].as_str().unwrap_or_default().to_string(),
            duration_ms: num(&d["lengthSeconds"]) * 1000,
            formats,
        });
    }
    Err(last)
}

/// "4:03" / "1:02:03" → ms.
fn parse_len(s: &str) -> Option<u64> {
    let mut t = 0u64;
    for p in s.trim().split(':') {
        t = t * 60 + p.parse::<u64>().ok()?;
    }
    Some(t * 1000)
}

fn walk<'a>(v: &'a Value, key: &str, out: &mut Vec<&'a Value>) {
    match v {
        Value::Object(m) => {
            for (k, x) in m {
                if k == key {
                    out.push(x);
                } else {
                    walk(x, key, out);
                }
            }
        }
        Value::Array(a) => a.iter().for_each(|x| walk(x, key, out)),
        _ => {}
    }
}

fn runs_text(v: &Value) -> String {
    v["runs"].as_array().map(|r| r.iter().filter_map(|x| x["text"].as_str()).collect::<String>()).or_else(|| v["simpleText"].as_str().map(str::to_string)).unwrap_or_default()
}

fn thumbs(v: &Value) -> Vec<(u32, String)> {
    v.as_array().map(|a| a.iter().filter_map(|t| Some((num(&t["width"]) as u32, t["url"].as_str()?.to_string()))).collect()).unwrap_or_default()
}

/// (id, título, canal/artista, duração ms, miniaturas (largura, url))
pub type RawHit = (String, String, String, u64, Vec<(u32, String)>);

pub async fn search_videos(q: &str) -> Result<Vec<RawHit>> {
    let body = json!({"context": {"client": {"clientName": "WEB", "clientVersion": WEB_VERSION, "hl": "pt", "gl": "BR"}}, "query": q, "params": ONLY_VIDEOS.replace("%3D", "=")});
    let r = post("https://www.youtube.com/youtubei/v1/search?prettyPrint=false", body, WEB_UA, "1", WEB_VERSION, None).await?;
    let mut items = Vec::new();
    walk(&r, "videoRenderer", &mut items);
    Ok(items
        .into_iter()
        .filter_map(|v| {
            let len = parse_len(v["lengthText"]["simpleText"].as_str()?)?; // sem duração = ao vivo
            Some((v["videoId"].as_str()?.to_string(), runs_text(&v["title"]), runs_text(&v["ownerText"]), len, thumbs(&v["thumbnail"]["thumbnails"])))
        })
        .collect())
}

pub async fn search_songs(q: &str) -> Result<Vec<RawHit>> {
    let body = json!({"context": {"client": {"clientName": "WEB_REMIX", "clientVersion": MUSIC_VERSION, "hl": "pt", "gl": "BR"}}, "query": q, "params": ONLY_SONGS});
    let r = post("https://music.youtube.com/youtubei/v1/search?prettyPrint=false", body, WEB_UA, "67", MUSIC_VERSION, None).await?;
    let mut items = Vec::new();
    walk(&r, "musicResponsiveListItemRenderer", &mut items);
    Ok(items
        .into_iter()
        .filter_map(|x| {
            let id = x["playlistItemData"]["videoId"].as_str()?.to_string();
            let cols: Vec<&Value> = x["flexColumns"].as_array()?.iter().map(|c| &c["musicResponsiveListItemFlexColumnRenderer"]["text"]).collect();
            let title = runs_text(cols.first()?);
            let runs = cols.get(1).and_then(|c| c["runs"].as_array()).cloned().unwrap_or_default();
            let page = |r: &Value| r["navigationEndpoint"]["browseEndpoint"]["browseEndpointContextSupportedConfigs"]["browseEndpointContextMusicConfig"]["pageType"].as_str().map(str::to_string);
            let artists: Vec<String> = runs.iter().filter(|r| page(r).as_deref() == Some("MUSIC_PAGE_TYPE_ARTIST")).filter_map(|r| r["text"].as_str().map(str::to_string)).collect();
            // sem link de artista (alguns envios): o 1º trecho
            let artist = if artists.is_empty() { runs.first().and_then(|r| r["text"].as_str()).unwrap_or_default().to_string() } else { artists.join(", ") };
            let len = runs.iter().rev().filter_map(|r| r["text"].as_str()).find_map(parse_len).unwrap_or(0);
            Some((id, title, artist, len, thumbs(&x["thumbnail"]["musicThumbnailRenderer"]["thumbnail"]["thumbnails"])))
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duracoes() {
        assert_eq!(parse_len("4:03"), Some(243_000));
        assert_eq!(parse_len("1:02:03"), Some(3_723_000));
        assert_eq!(parse_len(" • "), None);
    }

    #[test]
    fn acha_texto() {
        assert_eq!(find_str(r#"x "VISITOR_DATA":"Cgt%3D" y"#, "\"VISITOR_DATA\":\"").as_deref(), Some("Cgt%3D"));
    }
}
