//! Emojis, GIFs e imagens animadas no chat.
//!
//! - Seletor de emojis (categorias, busca, recentes) e `:atalhos:` no texto.
//! - GIFs: busca na KLIPY (precisa de uma chave), favoritos locais e GIFs do PC. O GIF
//!   escolhido vai como **arquivo** pela conexão direta (quem recebe não fala com a KLIPY).
//! - GIFs no chat animam: os quadros são decodificados uma vez e reservados na placa de
//!   vídeo (`image::allocate`), porque trocar de imagem nova a cada quadro pisca no iced.

use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use iced::{
    Alignment, ContentFit, Element, Length, Task,
    widget::{button, column, container, image, operation, row, scrollable, space, text, text_editor, text_input, tooltip},
};

use crate::{App, COMPOSER, Msg, View, style::*, ui::*};

// ------------------------------------------------------------------ emojis

pub struct Group {
    pub label: &'static str,
    pub icon: &'static str,
    pub emojis: Vec<&'static emojis::Emoji>,
}

/// Até qual versão do Unicode mostramos (o Windows 10 não desenha os mais novos).
const MAX_UNICODE: (u32, u32) = (14, 0);

pub static GROUPS: LazyLock<Vec<Group>> = LazyLock::new(|| {
    use emojis::Group as G;
    let labels = [
        (G::SmileysAndEmotion, "Carinhas", "😀"),
        (G::PeopleAndBody, "Pessoas", "👋"),
        (G::AnimalsAndNature, "Natureza", "🐶"),
        (G::FoodAndDrink, "Comida", "🍔"),
        (G::Activities, "Atividades", "⚽"),
        (G::TravelAndPlaces, "Viagens", "✈️"),
        (G::Objects, "Objetos", "💡"),
        (G::Symbols, "Símbolos", "❤️"),
        (G::Flags, "Bandeiras", "🏁"),
    ];
    labels
        .into_iter()
        .map(|(g, label, icon)| Group {
            label,
            icon,
            emojis: g
                .emojis()
                .filter(|e| {
                    let v = e.unicode_version();
                    (v.major(), v.minor()) <= MAX_UNICODE
                })
                .collect(),
        })
        .collect()
});

/// Palavras em português → atalhos (a base de nomes do Unicode é em inglês).
const PT: &[(&str, &[&str])] = &[
    ("risada", &["joy", "rofl", "laughing", "smile"]),
    ("rindo", &["joy", "rofl", "laughing"]),
    ("kkk", &["joy", "rofl"]),
    ("feliz", &["smile", "grinning", "blush"]),
    ("sorriso", &["smile", "grinning", "slightly_smiling_face"]),
    ("triste", &["cry", "sob", "disappointed", "pensive"]),
    ("chorando", &["sob", "cry"]),
    ("choro", &["sob", "cry"]),
    ("raiva", &["rage", "angry", "triumph"]),
    ("bravo", &["rage", "angry"]),
    ("amor", &["heart", "heart_eyes", "kissing_heart", "two_hearts"]),
    ("coração", &["heart", "orange_heart", "yellow_heart", "green_heart", "blue_heart", "purple_heart", "broken_heart"]),
    ("coracao", &["heart", "broken_heart"]),
    ("beijo", &["kissing_heart", "kiss"]),
    ("pensando", &["thinking"]),
    ("dúvida", &["thinking", "question"]),
    ("duvida", &["thinking", "question"]),
    ("olhos", &["eyes", "heart_eyes"]),
    ("joinha", &["+1", "ok_hand"]),
    ("legal", &["+1", "sunglasses", "ok_hand"]),
    ("ok", &["ok_hand", "+1", "white_check_mark"]),
    ("não", &["-1", "x", "no_entry"]),
    ("palmas", &["clap"]),
    ("festa", &["tada", "partying_face", "confetti_ball", "balloon"]),
    ("parabéns", &["tada", "birthday", "clap"]),
    ("parabens", &["tada", "birthday", "clap"]),
    ("fogo", &["fire"]),
    ("sono", &["sleeping", "zzz", "yawning_face"]),
    ("dormindo", &["sleeping", "zzz"]),
    ("susto", &["scream", "astonished", "open_mouth"]),
    ("vergonha", &["flushed", "see_no_evil"]),
    ("caveira", &["skull"]),
    ("morto", &["skull", "dizzy_face"]),
    ("dinheiro", &["moneybag", "money_with_wings", "dollar"]),
    ("cerveja", &["beer", "beers"]),
    ("café", &["coffee"]),
    ("cafe", &["coffee"]),
    ("bolo", &["cake", "birthday"]),
    ("pizza", &["pizza"]),
    ("sol", &["sunny", "sun_with_face"]),
    ("lua", &["crescent_moon", "full_moon"]),
    ("estrela", &["star", "star2", "sparkles"]),
    ("brilho", &["sparkles"]),
    ("cachorro", &["dog", "dog2"]),
    ("gato", &["cat", "cat2", "smile_cat"]),
    ("jogo", &["video_game", "joystick", "game_die"]),
    ("música", &["musical_note", "notes", "headphones"]),
    ("musica", &["musical_note", "notes", "headphones"]),
    ("brasil", &["brazil"]),
    ("foguete", &["rocket"]),
    ("ideia", &["bulb"]),
    ("certo", &["white_check_mark", "heavy_check_mark"]),
    ("errado", &["x"]),
    ("tchau", &["wave"]),
    ("oi", &["wave"]),
    ("força", &["muscle"]),
    ("forca", &["muscle"]),
    ("rezar", &["pray"]),
    ("obrigado", &["pray", "heart"]),
    ("sino", &["bell"]),
];

pub fn search_emojis(q: &str) -> Vec<&'static emojis::Emoji> {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return vec![];
    }
    let mut out: Vec<&'static emojis::Emoji> = Vec::new();
    let push = |e: &'static emojis::Emoji, out: &mut Vec<_>| {
        if !out.iter().any(|x: &&emojis::Emoji| x.as_str() == e.as_str()) {
            out.push(e);
        }
    };
    for (w, codes) in PT {
        if w.starts_with(&q) {
            for c in *codes {
                if let Some(e) = emojis::get_by_shortcode(c) {
                    push(e, &mut out);
                }
            }
        }
    }
    for g in GROUPS.iter() {
        for e in &g.emojis {
            if e.name().to_lowercase().contains(&q) || e.shortcodes().any(|s| s.contains(&q)) {
                push(e, &mut out);
            }
        }
    }
    out.truncate(120);
    out
}

/// `:atalho` sendo digitado no fim do texto (sem o `:`).
pub fn shortcode_tail(s: &str) -> Option<&str> {
    let i = s.rfind(':')?;
    let tail = &s[i + 1..];
    let before_ok = s[..i].chars().next_back().is_none_or(|c| c.is_whitespace());
    (before_ok && tail.len() >= 2 && tail.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '+' || c == '-')).then_some(tail)
}

pub fn shortcode_suggestions(s: &str) -> Vec<&'static emojis::Emoji> {
    let Some(q) = shortcode_tail(s) else { return vec![] };
    let q = q.to_lowercase();
    let mut v: Vec<&'static emojis::Emoji> = GROUPS.iter().flat_map(|g| g.emojis.iter().copied()).filter(|e| e.shortcodes().any(|c| c.starts_with(&q))).collect();
    // depois os que só contêm
    for e in GROUPS.iter().flat_map(|g| g.emojis.iter().copied()) {
        if v.len() >= 8 {
            break;
        }
        if !v.iter().any(|x| x.as_str() == e.as_str()) && e.shortcodes().any(|c| c.contains(&q)) {
            v.push(e);
        }
    }
    v.truncate(8);
    v
}

/// Troca `:atalho:` completos pelo emoji (ao enviar).
pub fn expand_shortcodes(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find(':') {
        out.push_str(&rest[..i]);
        let after = &rest[i + 1..];
        if let Some(j) = after.find(':') {
            let code = &after[..j];
            if !code.is_empty()
                && code.len() <= 40
                && code.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '+' || c == '-')
                && let Some(e) = emojis::get_by_shortcode(code)
            {
                out.push_str(e.as_str());
                rest = &after[j + 1..];
                continue;
            }
        }
        out.push(':');
        rest = after;
    }
    out.push_str(rest);
    out
}

// ------------------------------------------------------------------ GIFs colados

/// `src` da primeira `<img>` de um HTML copiado de uma página.
pub fn img_src(html: &str) -> Option<String> {
    let i = html.find("<img")?;
    let tag = &html[i..html[i..].find('>').map_or(html.len(), |j| i + j)];
    let k = tag.find("src=")? + 4;
    let q = tag[k..].chars().next()?;
    let v = if q == '"' || q == '\'' { tag[k + 1..].split(q).next()? } else { tag[k..].split([' ', '>']).next()? };
    let v = v.replace("&amp;", "&");
    v.starts_with("http").then_some(v)
}

/// Um link (sozinho) que provavelmente leva a um GIF.
pub fn gif_link(s: &str) -> bool {
    if !(s.starts_with("https://") || s.starts_with("http://")) || s.contains(char::is_whitespace) || s.len() > 2000 {
        return false;
    }
    let rest = s.split_once("://").map(|x| x.1).unwrap_or("");
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let path = path.split(['?', '#']).next().unwrap_or("").to_lowercase();
    let host = host.to_lowercase();
    path.ends_with(".gif")
        || ["tenor.com", "giphy.com", "gph.is", "klipy.com", "gfycat.com"].iter().any(|h| host == *h || host.ends_with(&format!(".{h}")))
}

/// Nome estável pelo conteúdo (o mesmo GIF colado duas vezes não duplica).
fn gif_name(b: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    format!("gif-{:016x}.gif", h.finish())
}

/// Baixa o GIF de um link (direto, ou de uma página do Tenor/Giphy pelo `og:image`) e
/// guarda na sua coleção. `Ok(None)`: o link não tem GIF.
pub async fn fetch_gif(url: String, lib: Option<PathBuf>) -> Result<Option<PathBuf>, String> {
    let c = crate::update::client().map_err(|e| format!("{e:#}"))?;
    let get = |u: String| {
        let c = c.clone();
        async move {
            let r = c.get(&u).header("User-Agent", "Mozilla/5.0 (Carillon)").timeout(Duration::from_secs(20)).send().await.map_err(|e| format!("{e}"))?;
            let r = r.error_for_status().map_err(|e| format!("{e}"))?;
            if r.content_length().unwrap_or(0) > 20 << 20 {
                return Err("arquivo grande demais".to_string());
            }
            r.bytes().await.map(|b| b.to_vec()).map_err(|e| format!("{e}"))
        }
    };
    let mut body = get(url).await?;
    if !body.starts_with(b"GIF8") {
        // página: procura a imagem principal
        let html = String::from_utf8_lossy(&body).into_owned();
        let mut cands = Vec::new();
        for key in ["og:image:secure_url", "og:image", "twitter:image", "og:url"] {
            let mut rest = html.as_str();
            while let Some(i) = rest.find(&format!("\"{key}\"")) {
                let tag_start = rest[..i].rfind('<').unwrap_or(0);
                let tag_end = rest[i..].find('>').map_or(rest.len(), |j| i + j);
                let tag = &rest[tag_start..tag_end];
                if let Some(k) = tag.find("content=\"") {
                    let v = tag[k + 9..].split('"').next().unwrap_or("").replace("&amp;", "&");
                    if v.starts_with("http") && !cands.contains(&v) {
                        cands.push(v);
                    }
                }
                rest = &rest[tag_end..];
            }
        }
        cands.sort_by_key(|u| !u.split('?').next().unwrap_or("").ends_with(".gif"));
        let mut found = None;
        for u in cands.into_iter().take(3) {
            if let Ok(b) = get(u).await
                && b.starts_with(b"GIF8")
            {
                found = Some(b);
                break;
            }
        }
        match found {
            Some(b) => body = b,
            None => return Ok(None),
        }
    }
    let dir = lib.unwrap_or_else(std::env::temp_dir);
    std::fs::create_dir_all(&dir).map_err(|e| format!("{e}"))?;
    let path = dir.join(gif_name(&body));
    if !path.exists() {
        std::fs::write(&path, &body).map_err(|e| format!("{e}"))?;
    }
    Ok(Some(path))
}

// ------------------------------------------------------------------ GIFs (KLIPY, opcional)

#[derive(Debug, Clone, PartialEq)]
pub struct GifHit {
    pub id: String,
    pub title: String,
    pub preview: String,
    pub pw: u32,
    pub ph: u32,
    pub full: String,
}

/// Chave embutida na compilação (releases) ou nas Configurações / variável de ambiente.
pub fn klipy_key(app: &App) -> Option<String> {
    std::env::var("CARILLON_KLIPY_KEY")
        .ok()
        .or_else(|| app.node.as_ref().and_then(|n| n.setting("gif.key")))
        .or_else(|| option_env!("CARILLON_KLIPY_KEY").map(str::to_string))
        .filter(|k| !k.trim().is_empty())
}

async fn klipy(key: String, q: String, customer: String) -> Result<Vec<GifHit>, String> {
    let c = crate::update::client().map_err(|e| format!("{e:#}"))?;
    let enc: String = q.bytes().map(|b| if b.is_ascii_alphanumeric() { (b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let url = if q.trim().is_empty() {
        format!("https://api.klipy.com/api/v1/{key}/gifs/trending?per_page=24&customer_id={customer}&locale=br&format_filter=gif")
    } else {
        format!("https://api.klipy.com/api/v1/{key}/gifs/search?q={enc}&per_page=24&customer_id={customer}&locale=br&content_filter=medium&format_filter=gif")
    };
    let r = c.get(&url).send().await.map_err(|e| format!("{e}"))?;
    let status = r.status();
    let body = r.text().await.map_err(|e| format!("{e}"))?;
    if !status.is_success() {
        let msg = serde_json::from_str::<serde_json::Value>(&body).ok().and_then(|v| v["errors"]["message"][0].as_str().map(str::to_string));
        return Err(match msg {
            Some(m) if m.contains("API key") => "a chave da KLIPY foi recusada (confira se copiou inteira)".into(),
            Some(m) => format!("KLIPY: {m}"),
            None => format!("KLIPY respondeu {status}"),
        });
    }
    parse_klipy(&body)
}

fn parse_klipy(body: &str) -> Result<Vec<GifHit>, String> {
    let v: serde_json::Value = serde_json::from_str(body).map_err(|e| format!("{e}"))?;
    let items = v["data"]["data"].as_array().cloned().unwrap_or_default();
    Ok(items
        .iter()
        .filter_map(|it| {
            let f = &it["file"];
            let pick = |size: &str| {
                let g = &f[size]["gif"];
                Some((g["url"].as_str()?.to_string(), g["width"].as_u64().unwrap_or(0) as u32, g["height"].as_u64().unwrap_or(0) as u32))
            };
            let (preview, pw, ph) = pick("sm").or_else(|| pick("xs")).or_else(|| pick("md"))?;
            let (full, _, _) = pick("md").or_else(|| pick("sm"))?;
            let id = it["id"].as_u64().map(|x| x.to_string()).or_else(|| it["slug"].as_str().map(str::to_string))?;
            Some(GifHit { id, title: it["title"].as_str().unwrap_or_default().to_string(), preview, pw, ph, full })
        })
        .collect())
}

async fn download(url: String, to: PathBuf) -> Result<PathBuf, String> {
    if to.exists() {
        return Ok(to);
    }
    let c = crate::update::client().map_err(|e| format!("{e:#}"))?;
    let r = c.get(&url).send().await.map_err(|e| format!("{e}"))?.error_for_status().map_err(|e| format!("{e}"))?;
    let b = r.bytes().await.map_err(|e| format!("{e}"))?;
    if b.len() > 15 << 20 {
        return Err("GIF grande demais".into());
    }
    if let Some(d) = to.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let tmp = to.with_extension("part");
    std::fs::write(&tmp, &b).map_err(|e| format!("{e}"))?;
    std::fs::rename(&tmp, &to).map_err(|e| format!("{e}"))?;
    Ok(to)
}

// ------------------------------------------------------------------ animação

/// Quadros decodificados (RGBA), prontos para subir para a placa de vídeo.
#[derive(Clone)]
pub struct Decoded {
    pub w: u32,
    pub h: u32,
    pub frames: Vec<(Vec<u8>, u32)>,
}

impl std::fmt::Debug for Decoded {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Decoded({}x{}, {} quadros)", self.w, self.h, self.frames.len())
    }
}

/// Quantas animações ficam na memória ao mesmo tempo.
const MAX_ANIMS: usize = 24;
/// Tamanho máximo de cada quadro (os GIFs aparecem pequenos no chat).
const MAX_SIDE: u32 = 320;
const MAX_FRAMES: usize = 150;
/// Memória máxima de uma animação (quadros RGBA).
const MAX_ANIM_BYTES: usize = 24 << 20;

fn decode_gif(path: &Path) -> Option<Decoded> {
    decode_gif_from(std::io::BufReader::new(std::fs::File::open(path).ok()?))
}

fn decode_gif_from<R: std::io::BufRead + std::io::Seek>(f: R) -> Option<Decoded> {
    use ::image::AnimationDecoder;
    let dec = ::image::codecs::gif::GifDecoder::new(f).ok()?;
    let mut out: Vec<(Vec<u8>, u32)> = Vec::new();
    let (mut w, mut h) = (0, 0);
    // de quantos em quantos quadros guardamos (dobra quando passa do orçamento)
    let mut stride = 1usize;
    for (i, fr) in dec.into_frames().take(MAX_FRAMES * 4).enumerate() {
        let fr = fr.ok()?;
        let (n, d) = fr.delay().numer_denom_ms();
        let ms = if d == 0 { 100 } else { (n / d).max(20) };
        if i % stride != 0 {
            // quadro pulado: o tempo dele fica com o anterior
            if let Some(last) = out.last_mut() {
                last.1 += ms;
            }
            continue;
        }
        let mut buf = fr.into_buffer();
        let (bw, bh) = buf.dimensions();
        let s = (MAX_SIDE as f32 / bw as f32).min(MAX_SIDE as f32 / bh as f32).min(1.0);
        if s < 1.0 {
            buf = ::image::imageops::resize(&buf, ((bw as f32 * s) as u32).max(1), ((bh as f32 * s) as u32).max(1), ::image::imageops::FilterType::Triangle);
        }
        (w, h) = buf.dimensions();
        out.push((buf.into_raw(), ms));
        let bytes: usize = out.iter().map(|f| f.0.len()).sum();
        if bytes > MAX_ANIM_BYTES || out.len() > MAX_FRAMES {
            // metade dos quadros, cada um durando o dobro
            out = out.chunks(2).map(|c| (c[0].0.clone(), c.iter().map(|x| x.1).sum())).collect();
            stride *= 2;
        }
    }
    (out.len() > 1).then_some(Decoded { w, h, frames: out })
}

pub enum Slot {
    Loading,
    /// Não é animado (ou falhou): mostra a imagem parada.
    Still,
    Ready(Anim),
}

pub struct Anim {
    frames: Vec<Option<image::Allocation>>,
    delays: Vec<u32>,
    total: u32,
    last_seen: Cell<Instant>,
}

impl Anim {
    fn ready(&self) -> bool {
        self.frames.iter().all(Option::is_some)
    }

    fn frame(&self, t: u32) -> Option<&image::Allocation> {
        let mut t = t % self.total.max(1);
        for (i, d) in self.delays.iter().enumerate() {
            if t < *d {
                return self.frames[i].as_ref();
            }
            t -= d;
        }
        self.frames.last()?.as_ref()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Tab {
    #[default]
    Emoji,
    Gif,
}

#[derive(Debug, Clone)]
pub enum FMsg {
    Toggle(Tab),
    Close,
    Tab(Tab),
    Group(usize),
    Query(String),
    Pick(String),
    Shortcode(String),
    GifQuery(String),
    GifSearch,
    GifResults(u64, Result<Vec<GifHit>, String>),
    Preview(String, Result<PathBuf, String>),
    GifSend(GifHit),
    SendFile(PathBuf),
    /// GIF pronto para ir junto da próxima mensagem (e o link que foi colado, para tirar do texto).
    Attach(PathBuf, Option<String>),
    LinkFailed(String, String),
    Nothing,
    Downloaded(Result<PathBuf, String>),
    Favorite(String),
    Forget(PathBuf),
    Decoded(String, Option<Decoded>),
    Allocated(String, usize, Result<image::Allocation, image::Error>),
    Tick,
}

#[derive(Default)]
pub struct FunUi {
    pub open: Option<Tab>,
    group: usize,
    query: String,
    gif_query: String,
    gif_gen: u64,
    gif_loading: bool,
    gif_err: Option<String>,
    gif_hits: Vec<GifHit>,
    /// Prévia baixada de cada resultado (id → arquivo).
    previews: HashMap<String, PathBuf>,
    pub sending: bool,
    pub anims: HashMap<String, Slot>,
    /// GIFs desenhados neste quadro (a tela pede; o Tick decodifica).
    seen: RefCell<HashSet<String>>,
    clock: Option<Instant>,
    /// Fotos de perfil / ícones em GIF: onde mostrar e qual animação.
    avatar_targets: Vec<(AvatarTarget, String)>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvatarTarget {
    Me,
    Friend(carillon_core::EndpointId),
    Member(carillon_core::EndpointId),
    Icon(carillon_core::guild::GuildId),
}

fn bytes_key(b: &[u8]) -> String {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    b.hash(&mut h);
    format!("avatar:{:016x}", h.finish())
}

impl FunUi {
    /// Tem GIF esperando decodificar (isso roda mesmo com a janela sem foco).
    pub fn decoding(&self) -> bool {
        !self.seen.borrow().is_empty() || self.anims.values().any(|s| matches!(s, Slot::Loading))
    }

    /// Precisa do relógio de animação?
    pub fn ticking(&self) -> bool {
        self.open == Some(Tab::Gif) || !self.avatar_targets.is_empty() || self.anims.values().any(|s| matches!(s, Slot::Ready(_) | Slot::Loading)) || !self.seen.borrow().is_empty()
    }
}

pub fn is_gif(name: &str) -> bool {
    name.to_lowercase().ends_with(".gif")
}

impl App {
    fn fun_dir(&self, sub: &str) -> Option<PathBuf> {
        self.node.as_ref().map(|n| n.data_dir().join(sub))
    }

    /// (A cada segundo) acha fotos/ícones em GIF e pede para decodificar os novos.
    pub(crate) fn scan_gif_avatars(&mut self) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        let mut found: Vec<(AvatarTarget, &[u8])> = Vec::new();
        let me = n.me().1;
        if me.starts_with(b"GIF8") {
            found.push((AvatarTarget::Me, &me));
        }
        for f in &self.friends {
            if f.avatar.starts_with(b"GIF8") {
                found.push((AvatarTarget::Friend(f.id), &f.avatar));
            }
        }
        for g in &self.guilds {
            if g.icon.starts_with(b"GIF8") {
                found.push((AvatarTarget::Icon(g.id), &g.icon));
            }
            for m in g.members.values() {
                if m.avatar.starts_with(b"GIF8") {
                    found.push((AvatarTarget::Member(m.user), &m.avatar));
                }
            }
        }
        let mut tasks = Vec::new();
        let mut targets = Vec::new();
        for (t, b) in found {
            let key = bytes_key(b);
            if !self.fun.anims.contains_key(&key) {
                self.fun.anims.insert(key.clone(), Slot::Loading);
                let (k2, bytes) = (key.clone(), b.to_vec());
                tasks.push(Task::future(async move {
                    let d = tokio::task::spawn_blocking(move || decode_gif_from(std::io::Cursor::new(bytes))).await.ok().flatten();
                    Msg::Fun(FMsg::Decoded(k2, d))
                }));
            }
            targets.push((t, key));
        }
        self.fun.avatar_targets = targets;
        Task::batch(tasks)
    }

    /// Põe o quadro atual das fotos animadas nos lugares onde elas aparecem.
    fn apply_gif_avatars(&mut self) {
        let t = self.fun.clock.map_or(0, |c| c.elapsed().as_millis() as u32);
        for (target, key) in self.fun.avatar_targets.clone() {
            let Some(Slot::Ready(a)) = self.fun.anims.get(&key) else { continue };
            if !a.ready() {
                continue;
            }
            a.last_seen.set(Instant::now());
            let Some(h) = a.frame(t).map(|f| f.handle().clone()) else { continue };
            match target {
                AvatarTarget::Me => self.me_avatar = Some(h),
                AvatarTarget::Friend(id) => {
                    if let Some(e) = self.avatars.get_mut(&id) {
                        e.1 = h;
                    }
                }
                AvatarTarget::Member(id) => {
                    if let Some(e) = self.mavatars.get_mut(&id) {
                        e.1 = h;
                    }
                }
                AvatarTarget::Icon(g) => {
                    if let Some(e) = self.icons.get_mut(&g) {
                        e.1 = h;
                    }
                }
            }
        }
    }

    /// Guarda um GIF na sua coleção (`<dados>/gifs`).
    pub(crate) fn save_gif(&self, path: &Path) {
        let Some(d) = self.fun_dir("gifs") else { return };
        if path.parent() == Some(d.as_path()) {
            return;
        }
        if let Ok(b) = std::fs::read(path)
            && b.starts_with(b"GIF8")
        {
            let _ = std::fs::create_dir_all(&d);
            let to = d.join(gif_name(&b));
            if !to.exists() {
                let _ = std::fs::write(to, b);
            }
        }
    }

    fn favorites(&self) -> Vec<PathBuf> {
        let Some(d) = self.fun_dir("gifs") else { return vec![] };
        let mut v: Vec<(std::time::SystemTime, PathBuf)> = std::fs::read_dir(d)
            .map(|r| {
                r.flatten()
                    .filter(|e| is_gif(&e.file_name().to_string_lossy()))
                    .map(|e| (e.metadata().and_then(|m| m.modified()).unwrap_or(std::time::UNIX_EPOCH), e.path()))
                    .collect()
            })
            .unwrap_or_default();
        v.sort_by(|a, b| b.0.cmp(&a.0));
        v.into_iter().map(|x| x.1).collect()
    }

    fn recent_emojis(&self) -> Vec<String> {
        self.node.as_ref().and_then(|n| n.setting("emoji.recent")).map(|s| s.split(' ').filter(|x| !x.is_empty()).map(str::to_string).collect()).unwrap_or_default()
    }

    /// Imagem (parada ou o quadro atual da animação) de um arquivo do chat.
    pub(crate) fn chat_image<'a>(&'a self, path: &str, still: &image::Handle) -> image::Image<image::Handle> {
        if is_gif(path) {
            if let Some(Slot::Ready(a)) = self.fun.anims.get(path)
                && a.ready()
            {
                a.last_seen.set(Instant::now());
                let t = self.fun.clock.map_or(0, |c| c.elapsed().as_millis() as u32);
                if let Some(f) = a.frame(t) {
                    return image(f.handle().clone());
                }
            } else if !self.fun.anims.contains_key(path) {
                self.fun.seen.borrow_mut().insert(path.to_string());
            }
        }
        image(still.clone())
    }

    fn insert_text(&mut self, s: &str) -> Task<Msg> {
        self.editor.perform(text_editor::Action::Edit(text_editor::Edit::Paste(Arc::new(s.to_string()))));
        let t = self.editor.text();
        self.editor_text = t.clone();
        let task = self.update(Msg::Composer(t));
        Task::batch([task, operation::focus(COMPOSER)])
    }

    fn send_gif_file(&mut self, path: PathBuf) -> Task<Msg> {
        let Some(n) = self.node.clone() else { return Task::none() };
        self.fun.open = None;
        match self.view {
            Some(View::Dm(p)) => Task::future(async move { n.send_file(&p, path, "").await.map(|_| ()).map_err(|e| format!("{e:#}")) }).map(Msg::Sent),
            Some(View::Channel(g, ch)) => Task::future(async move { n.guild_send_file(&g, &ch, path, "").await.map(|_| ()).map_err(|e| format!("{e:#}")) }).map(Msg::Sent),
            _ => Task::none(),
        }
    }

    fn gif_search(&mut self) -> Task<Msg> {
        let Some(key) = klipy_key(self) else { return Task::none() };
        self.fun.gif_gen += 1;
        self.fun.gif_loading = true;
        self.fun.gif_err = None;
        let (g, q) = (self.fun.gif_gen, self.fun.gif_query.clone());
        // identificador estável e anônimo (a KLIPY pede um por usuário)
        let customer = self.node.as_ref().and_then(|n| n.user_id()).map(|u| u.fmt_short().to_string()).unwrap_or_else(|| "carillon".into());
        Task::future(async move { Msg::Fun(FMsg::GifResults(g, klipy(key, q, customer).await)) })
    }

    pub(crate) fn update_fun(&mut self, m: FMsg) -> Task<Msg> {
        match m {
            FMsg::Toggle(t) => {
                if self.fun.open == Some(t) {
                    self.fun.open = None;
                    return operation::focus(COMPOSER);
                }
                self.fun.open = Some(t);
                if t == Tab::Gif {
                    return self.update_fun(FMsg::Tab(Tab::Gif));
                }
                return operation::focus("emoji-search");
            }
            FMsg::Close => {
                self.fun.open = None;
                return operation::focus(COMPOSER);
            }
            FMsg::Tab(t) => {
                self.fun.open = Some(t);
                if t == Tab::Gif {
                    let first = klipy_key(self).is_some() && self.fun.gif_hits.is_empty() && !self.fun.gif_loading;
                    return Task::batch([if first { self.gif_search() } else { Task::none() }, operation::focus("gif-search")]);
                }
                return operation::focus("emoji-search");
            }
            FMsg::Group(i) => {
                self.fun.group = i;
                self.fun.query.clear();
            }
            FMsg::Query(q) => self.fun.query = q,
            FMsg::Pick(e) => {
                let mut rec = self.recent_emojis();
                rec.retain(|x| *x != e);
                rec.insert(0, e.clone());
                rec.truncate(27);
                if let Some(n) = &self.node {
                    let _ = n.set_setting("emoji.recent", Some(&rec.join(" ")));
                }
                self.fun.open = None;
                return self.insert_text(&e);
            }
            FMsg::Shortcode(e) => {
                if let Some(tail) = shortcode_tail(&self.composer) {
                    let cut = self.composer.len() - tail.len() - 1;
                    self.composer.truncate(cut);
                    self.composer.push_str(&e);
                    self.composer.push(' ');
                }
                return operation::focus(COMPOSER);
            }
            FMsg::GifQuery(q) => self.fun.gif_query = q,
            FMsg::GifSearch => return self.gif_search(),
            FMsg::GifResults(g, r) => {
                if g != self.fun.gif_gen {
                    return Task::none();
                }
                self.fun.gif_loading = false;
                match r {
                    Ok(hits) => {
                        let dir = self.fun_dir("gif-cache");
                        let mut tasks = Vec::new();
                        for h in &hits {
                            if self.fun.previews.contains_key(&h.id) {
                                continue;
                            }
                            let Some(d) = &dir else { break };
                            let to = d.join(format!("p-{}.gif", h.id.replace(['/', '\\', '.'], "_")));
                            let (id, url) = (h.id.clone(), h.preview.clone());
                            tasks.push(Task::future(async move { Msg::Fun(FMsg::Preview(id, download(url, to).await)) }));
                        }
                        if hits.is_empty() {
                            self.fun.gif_err = Some("Nada encontrado.".into());
                        }
                        self.fun.gif_hits = hits;
                        return Task::batch(tasks);
                    }
                    Err(e) => self.fun.gif_err = Some(format!("A busca de GIFs falhou: {e}")),
                }
            }
            FMsg::Preview(id, r) => {
                if let Ok(p) = r {
                    self.fun.previews.insert(id, p);
                }
            }
            FMsg::GifSend(h) => {
                let Some(d) = self.fun_dir("enviados") else { return Task::none() };
                let to = d.join(format!("gif-{}.gif", h.id.replace(['/', '\\', '.'], "_")));
                self.fun.sending = true;
                return Task::future(async move { Msg::Fun(FMsg::Downloaded(download(h.full, to).await)) });
            }
            FMsg::Downloaded(r) => {
                self.fun.sending = false;
                match r {
                    Ok(p) => return self.send_gif_file(p),
                    Err(e) => self.toast(format!("Não deu para baixar o GIF: {e}")),
                }
            }
            FMsg::SendFile(p) => return self.send_gif_file(p),
            FMsg::Attach(p, link) => {
                if let Some(l) = link
                    && let Some(i) = self.composer.rfind(&l)
                {
                    self.composer.replace_range(i..i + l.len(), "");
                    self.composer = self.composer.trim_end().to_string();
                }
                self.add_attachments(vec![p]);
                return operation::focus(COMPOSER);
            }
            FMsg::Nothing => {}
            FMsg::LinkFailed(url, e) => {
                // deixa o link como texto, para mandar assim mesmo se quiser
                if !self.composer.contains(&url) {
                    self.composer = if self.composer.is_empty() { url } else { format!("{} {url}", self.composer) };
                }
                self.toast(format!("Não deu para pegar o GIF desse link ({e}). Ficou como texto."));
            }
            FMsg::Favorite(path) => {
                self.save_gif(Path::new(&path));
                self.toast("⭐ GIF salvo nos seus GIFs (botão GIF).");
            }
            FMsg::Forget(path) => {
                if self.fun_dir("gifs").is_some_and(|d| path.parent() == Some(d.as_path())) {
                    let _ = std::fs::remove_file(&path);
                }
            }
            FMsg::Decoded(path, d) => match d {
                Some(d) => {
                    tracing::info!("gif: {path} decodificado: {d:?}");
                    let n = d.frames.len();
                    let delays: Vec<u32> = d.frames.iter().map(|f| f.1).collect();
                    let total = delays.iter().sum();
                    self.fun.anims.insert(
                        path.clone(),
                        Slot::Ready(Anim { frames: vec![None; n], delays, total, last_seen: Cell::new(Instant::now()) }),
                    );
                    let (w, h) = (d.w, d.h);
                    return Task::batch(d.frames.into_iter().enumerate().map(|(i, (rgba, _))| {
                        let p = path.clone();
                        image::allocate(image::Handle::from_rgba(w, h, rgba)).map(move |r| Msg::Fun(FMsg::Allocated(p.clone(), i, r)))
                    }));
                }
                None => {
                    tracing::info!("gif: {path} não animado");
                    self.fun.anims.insert(path, Slot::Still);
                }
            },
            FMsg::Allocated(path, i, r) => {
                if let (Some(Slot::Ready(a)), Ok(al)) = (self.fun.anims.get_mut(&path), r)
                    && i < a.frames.len()
                {
                    a.frames[i] = Some(al);
                    if a.ready() {
                        tracing::info!("gif: {path} pronto para animar");
                    }
                }
            }
            FMsg::Tick => {
                if self.fun.clock.is_none() {
                    self.fun.clock = Some(Instant::now());
                }
                self.apply_gif_avatars();
                // esquece animações que saíram da tela há um tempo
                self.fun.anims.retain(|_, s| match s {
                    Slot::Ready(a) => a.last_seen.get().elapsed() < Duration::from_secs(20),
                    _ => true,
                });
                let live = self.fun.anims.values().filter(|s| matches!(s, Slot::Ready(_) | Slot::Loading)).count();
                let want: Vec<String> = self.fun.seen.borrow_mut().drain().collect();
                let mut tasks = Vec::new();
                for p in want.into_iter().take(MAX_ANIMS.saturating_sub(live)) {
                    if self.fun.anims.contains_key(&p) {
                        continue;
                    }
                    self.fun.anims.insert(p.clone(), Slot::Loading);
                    tasks.push(Task::future(async move {
                        let p2 = PathBuf::from(&p);
                        let d = tokio::task::spawn_blocking(move || decode_gif(&p2)).await.ok().flatten();
                        Msg::Fun(FMsg::Decoded(p, d))
                    }));
                }
                return Task::batch(tasks);
            }
        }
        Task::none()
    }

    // ---------------------------------------------------------- telas

    /// Botões 😊 e GIF da caixa de mensagem.
    pub(crate) fn fun_buttons(&self, enabled: bool) -> Element<'_, Msg> {
        let on = |t: Tab| self.fun.open == Some(t);
        row![
            tooltip(
                button(text("GIF").size(11).font(BOLD).color(if on(Tab::Gif) { ACCENT } else { MUTED }))
                    .padding([6, 6])
                    .style(btn_ghost)
                    .on_press_maybe(enabled.then_some(Msg::Fun(FMsg::Toggle(Tab::Gif)))),
                container(text("GIFs").size(12)).padding([5, 9]).style(toast),
                tooltip::Position::Top,
            ),
            tooltip(
                button(icon(&ICONS.smile, 20.0, if on(Tab::Emoji) { ACCENT } else { MUTED }))
                    .padding(8)
                    .style(btn_ghost)
                    .on_press_maybe(enabled.then_some(Msg::Fun(FMsg::Toggle(Tab::Emoji)))),
                container(text("Emojis (ou digite :nome)").size(12)).padding([5, 9]).style(toast),
                tooltip::Position::Top,
            ),
        ]
        .align_y(Alignment::Center)
        .into()
    }

    /// Faixa de sugestões de `:atalho`.
    pub(crate) fn shortcode_strip(&self) -> Option<Element<'_, Msg>> {
        let sugg = shortcode_suggestions(&self.composer);
        if sugg.is_empty() {
            return None;
        }
        let mut r = row![].spacing(4).align_y(Alignment::Center);
        for e in sugg {
            r = r.push(
                tooltip(
                    button(row![text(e.as_str()).size(18), text(format!(":{}:", e.shortcode().unwrap_or(""))).size(12).color(MUTED)].spacing(4).align_y(Alignment::Center))
                        .padding([3, 7])
                        .style(btn_ghost)
                        .on_press(Msg::Fun(FMsg::Shortcode(e.as_str().to_string()))),
                    container(text(e.name()).size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Top,
                ),
            );
        }
        Some(container(scrollable(r).direction(scrollable::Direction::Horizontal(scrollable::Scrollbar::new().width(3).scroller_width(3)))).padding([2, 6]).into())
    }

    /// Painel (emojis ou GIFs) acima da caixa de mensagem.
    pub(crate) fn fun_panel(&self) -> Option<Element<'_, Msg>> {
        let tab = self.fun.open?;
        let tabs = row![
            button(text("Emojis").size(13).font(SEMIBOLD).color(if tab == Tab::Emoji { ACCENT_INK } else { TEXT }))
                .padding([6, 12])
                .style(if tab == Tab::Emoji { btn_primary } else { btn_secondary })
                .on_press(Msg::Fun(FMsg::Tab(Tab::Emoji))),
            button(text("GIFs").size(13).font(SEMIBOLD).color(if tab == Tab::Gif { ACCENT_INK } else { TEXT }))
                .padding([6, 12])
                .style(if tab == Tab::Gif { btn_primary } else { btn_secondary })
                .on_press(Msg::Fun(FMsg::Tab(Tab::Gif))),
            space::horizontal(),
            button(icon(&ICONS.x, 15.0, MUTED)).padding(6).style(btn_ghost).on_press(Msg::Fun(FMsg::Close)),
        ]
        .spacing(6)
        .align_y(Alignment::Center);
        let body = match tab {
            Tab::Emoji => self.emoji_body(),
            Tab::Gif => self.gif_body(),
        };
        let card = container(column![tabs, body].spacing(10)).padding(12).width(420).height(400).style(modal_card);
        Some(container(iced::widget::opaque(card)).width(Length::Fill).align_x(Alignment::End).into())
    }

    fn emoji_body(&self) -> Element<'_, Msg> {
        let search = text_input("Buscar emoji (em português ou inglês)", &self.fun.query)
            .id("emoji-search")
            .on_input(|s| Msg::Fun(FMsg::Query(s)))
            .on_submit_maybe(search_emojis(&self.fun.query).first().map(|e| Msg::Fun(FMsg::Pick(e.as_str().to_string()))))
            .padding(8)
            .size(13);
        let cell = |e: String, tip: String| -> Element<'_, Msg> {
            tooltip(
                button(container(text(e.clone()).size(22)).center(34)).padding(0).style(btn_ghost).on_press(Msg::Fun(FMsg::Pick(e))),
                container(text(tip).size(12)).padding([5, 9]).style(toast),
                tooltip::Position::Top,
            )
            .into()
        };
        let grid = |items: Vec<(String, String)>| -> Element<'_, Msg> {
            let mut col = column![].spacing(2);
            for chunk in items.chunks(10) {
                let mut r = row![].spacing(2);
                for (e, t) in chunk {
                    r = r.push(cell(e.clone(), t.clone()));
                }
                col = col.push(r);
            }
            col.into()
        };
        let label = |s: String| text(s).size(11).font(SEMIBOLD).color(FAINT);
        let mut content = column![].spacing(8);
        if !self.fun.query.trim().is_empty() {
            let found: Vec<(String, String)> = search_emojis(&self.fun.query).into_iter().map(|e| (e.as_str().to_string(), format!(":{}:", e.shortcode().unwrap_or(e.name())))).collect();
            if found.is_empty() {
                content = content.push(text("Nenhum emoji com esse nome.").size(13).color(MUTED));
            } else {
                content = content.push(grid(found));
            }
        } else {
            let rec = self.recent_emojis();
            if !rec.is_empty() && self.fun.group == 0 {
                content = content.push(label("RECENTES".into()));
                content = content.push(grid(rec.into_iter().map(|e| (e.clone(), e)).collect()));
            }
            let g = &GROUPS[self.fun.group.min(GROUPS.len() - 1)];
            content = content.push(label(g.label.to_uppercase()));
            content = content.push(grid(g.emojis.iter().map(|e| (e.as_str().to_string(), format!(":{}:", e.shortcode().unwrap_or(e.name())))).collect()));
        }
        let mut cats = row![].spacing(0);
        for (i, g) in GROUPS.iter().enumerate() {
            let on = i == self.fun.group && self.fun.query.trim().is_empty();
            cats = cats.push(
                tooltip(
                    button(container(text(g.icon).size(17)).center(30)).padding(0).style(if on { btn_secondary } else { btn_ghost }).on_press(Msg::Fun(FMsg::Group(i))),
                    container(text(g.label).size(12)).padding([5, 9]).style(toast),
                    tooltip::Position::Bottom,
                ),
            );
        }
        column![search, cats, scrollable(content).spacing(6).height(Length::Fill).style(scroll)].spacing(8).into()
    }

    fn gif_tile<'a>(&'a self, path: &Path, w: f32, h: f32, on: Msg) -> Element<'a, Msg> {
        let ps = path.to_string_lossy().into_owned();
        let still = image::Handle::from_path(path);
        let img = self.chat_image(&ps, &still).width(w).height(h).content_fit(ContentFit::Cover).border_radius(6.0);
        button(img).padding(0).style(|_, _| iced::widget::button::Style::default()).on_press(on).into()
    }

    fn gif_body(&self) -> Element<'_, Msg> {
        const W: f32 = 126.0;
        let key = klipy_key(self);
        let mut content = column![].spacing(10);
        if key.is_some() {
            let head = row![
                text_input("Buscar GIFs na KLIPY", &self.fun.gif_query)
                    .id("gif-search")
                    .on_input(|s| Msg::Fun(FMsg::GifQuery(s)))
                    .on_submit(Msg::Fun(FMsg::GifSearch))
                    .padding(8)
                    .size(13),
                button(icon(&ICONS.search, 15.0, ACCENT_INK)).padding(9).style(btn_primary).on_press(Msg::Fun(FMsg::GifSearch)),
            ]
            .spacing(6);
            content = content.push(head);
            if self.fun.sending {
                content = content.push(text("Enviando o GIF…").size(12).color(MUTED));
            }
            if let Some(e) = &self.fun.gif_err {
                content = content.push(text(e.clone()).size(12).color(BAD));
            }
        } else {
            content = content.push(
                text("Copie um GIF em qualquer site (a imagem ou o link) e cole na conversa com Ctrl+V: ele vai animado para a conversa e fica guardado aqui. GIFs que você recebe têm ⭐ Favoritar.")
                    .size(12)
                    .color(MUTED),
            );
        }
        let favs = self.favorites();
        let mut list = column![].spacing(10);
        if !favs.is_empty() {
            list = list.push(text(format!("SEUS GIFS · {}", favs.len())).size(11).font(SEMIBOLD).color(FAINT));
            let mut grid = column![].spacing(6);
            for chunk in favs.chunks(3) {
                let mut r = row![].spacing(6);
                for p in chunk {
                    let tile = self.gif_tile(p, W, 90.0, Msg::Fun(FMsg::SendFile(p.clone())));
                    let del = tooltip(
                        button(icon(&ICONS.x, 11.0, TEXT)).padding(3).style(round_btn).on_press(Msg::Fun(FMsg::Forget(p.clone()))),
                        container(text("Tirar dos seus GIFs").size(12)).padding([5, 9]).style(toast),
                        tooltip::Position::Top,
                    );
                    r = r.push(iced::widget::stack![tile, container(del).width(W).align_x(Alignment::End).padding(3)]);
                }
                grid = grid.push(r);
            }
            list = list.push(grid);
        }
        if key.is_some() {
            list = list.push(text(if self.fun.gif_query.trim().is_empty() { "EM ALTA" } else { "RESULTADOS" }).size(11).font(SEMIBOLD).color(FAINT));
            if self.fun.gif_loading {
                list = list.push(text("Buscando…").size(12).color(MUTED));
            }
            // três colunas, cada uma empilhando (alturas diferentes, estilo mural)
            let mut cols: [iced::widget::Column<'_, Msg>; 3] = [column![].spacing(6), column![].spacing(6), column![].spacing(6)];
            let mut heights = [0.0f32; 3];
            for h in &self.fun.gif_hits {
                let ht = if h.pw > 0 { (W * h.ph as f32 / h.pw as f32).clamp(60.0, 200.0) } else { 90.0 };
                let i = (0..3).min_by(|a, b| heights[*a].total_cmp(&heights[*b])).unwrap_or(0);
                heights[i] += ht + 6.0;
                let tile: Element<_> = match self.fun.previews.get(&h.id) {
                    Some(p) => self.gif_tile(p, W, ht, Msg::Fun(FMsg::GifSend(h.clone()))),
                    None => container(space()).width(W).height(ht).style(panel(CARD2, 6.0)).into(),
                };
                let c = std::mem::replace(&mut cols[i], column![]);
                cols[i] = c.push(tile).spacing(6);
            }
            let [a, b, c] = cols;
            list = list.push(row![a, b, c].spacing(6));
            list = list.push(text("Powered by KLIPY").size(10).color(FAINT));
        }
        content = content.push(scrollable(list).spacing(6).height(Length::Fill).style(scroll));
        content.into()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atalhos() {
        assert_eq!(expand_shortcodes("oi :fire: e :+1: :naoexiste: 10:30"), "oi 🔥 e 👍 :naoexiste: 10:30");
        assert_eq!(shortcode_tail("bom dia :sun"), Some("sun"));
        assert_eq!(shortcode_tail("são 10:30"), None);
        assert_eq!(shortcode_tail("oi :s"), None);
        assert!(shortcode_suggestions("oi :fir").iter().any(|e| e.as_str() == "🔥"));
        assert!(search_emojis("risada").iter().any(|e| e.as_str() == "😂"));
        assert!(search_emojis("heart").len() > 5);
        assert!(GROUPS.iter().all(|g| !g.emojis.is_empty()));
    }

    #[test]
    fn gif_longo_cabe_no_orcamento() {
        use ::image::{Frame, codecs::gif::GifEncoder};
        let mut b = Vec::new();
        {
            let mut enc = GifEncoder::new_with_speed(&mut b, 30);
            for i in 0..400u32 {
                let img = ::image::RgbaImage::from_fn(320, 320, |x, _| ::image::Rgba([(x + i) as u8, 0, 0, 255]));
                enc.encode_frame(Frame::from_parts(img, 0, 0, ::image::Delay::from_numer_denom_ms(50, 1))).unwrap();
            }
        }
        let d = decode_gif_from(std::io::Cursor::new(b)).unwrap();
        let bytes: usize = d.frames.iter().map(|f| f.0.len()).sum();
        let total: u32 = d.frames.iter().map(|f| f.1).sum();
        assert!(bytes <= MAX_ANIM_BYTES && d.frames.len() <= MAX_FRAMES, "{} quadros, {bytes} bytes", d.frames.len());
        // a duração total se mantém (400 × 50 ms)
        assert!((19_000..=21_000).contains(&total), "{total} ms");
    }

    #[test]
    fn links_e_html() {
        assert!(gif_link("https://tenor.com/view/cat-dance-gif-123"));
        assert!(gif_link("https://media.giphy.com/media/abc/giphy.gif?cid=1"));
        assert!(gif_link("https://exemplo.com/a/b.GIF"));
        assert!(!gif_link("https://youtube.com/watch?v=x"));
        assert!(!gif_link("olha https://tenor.com/x"));
        assert_eq!(img_src(r#"<meta charset='utf-8'><img src="https://media.tenor.com/x/a.gif?a=1&amp;b=2" alt="x">"#).as_deref(), Some("https://media.tenor.com/x/a.gif?a=1&b=2"));
        assert_eq!(img_src("<img src='data:image/png;base64,AAA'>"), None);
    }

    /// Rede de verdade: `cargo test -p carillon --bin carillon -- --ignored gifs_da_internet`
    #[test]
    #[ignore]
    fn gifs_da_internet() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let dir = std::env::temp_dir().join("carillon-gif-teste");
        for u in std::env::var("GIF_URLS").unwrap_or_default().split(' ').filter(|s| !s.is_empty()) {
            let r = rt.block_on(fetch_gif(u.to_string(), Some(dir.clone())));
            let ok = matches!(&r, Ok(Some(p)) if std::fs::read(p).unwrap().starts_with(b"GIF8"));
            println!("{u} -> {r:?}");
            assert!(ok, "{u}");
        }
    }

    #[test]
    fn le_resposta_da_klipy() {
        let g = |u: &str, w: u32| format!(r#"{{"gif":{{"url":"https://static.klipy.com/{u}.gif","width":{w},"height":{},"size":1000}},"mp4":{{"url":"x.mp4"}}}}"#, w / 2);
        let body = format!(
            r#"{{"result":true,"data":{{"data":[{{"id":8041071659142944,"slug":"hello-hi-662","title":"Hello","file":{{"hd":{},"md":{},"sm":{},"xs":{}}}}}],"current_page":1}}}}"#,
            g("hd", 498),
            g("md", 320),
            g("sm", 220),
            g("xs", 90)
        );
        let v = parse_klipy(&body).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].id, "8041071659142944");
        assert!(v[0].preview.ends_with("/sm.gif") && v[0].full.ends_with("/md.gif"));
        assert_eq!((v[0].pw, v[0].ph), (220, 110));
    }
}
