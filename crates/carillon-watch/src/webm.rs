//! WebM (Matroska) do DASH do YouTube: só o necessário para o áudio Opus.
//!
//! - `init` (EBML + começo do Segment + Info + Tracks): escala de tempo e onde começam
//!   os dados do Segment (as posições das Cues são relativas a ele).
//! - `Cues`: tempo → posição de cada Cluster.
//! - `Cluster`: Timecode + SimpleBlocks (um pacote Opus cada).

use anyhow::{Context, Result, bail};

const SEGMENT: u32 = 0x1853_8067;
const INFO: u32 = 0x1549_A966;
const TIMECODE_SCALE: u32 = 0x2A_D7B1;
const CUES: u32 = 0x1C53_BB6B;
const CUE_POINT: u32 = 0xBB;
const CUE_TIME: u32 = 0xB3;
const CUE_TRACK_POS: u32 = 0xB7;
const CUE_CLUSTER_POS: u32 = 0xF1;
const CLUSTER: u32 = 0x1F43_B675;
const TIMECODE: u32 = 0xE7;
const SIMPLE_BLOCK: u32 = 0xA3;
const BLOCK_GROUP: u32 = 0xA0;
const BLOCK: u32 = 0xA1;

/// Lê um ID (mantém os bits de tamanho, como a especificação define).
fn read_id(b: &[u8], i: usize) -> Option<(u32, usize)> {
    let f = *b.get(i)?;
    let len = f.leading_zeros() as usize + 1;
    if len > 4 || i + len > b.len() {
        return None;
    }
    let mut v = 0u32;
    for k in 0..len {
        v = v << 8 | b[i + k] as u32;
    }
    Some((v, len))
}

/// Lê um tamanho (vint). `None` no valor = tamanho desconhecido.
fn read_size(b: &[u8], i: usize) -> Option<(Option<u64>, usize)> {
    let f = *b.get(i)?;
    let len = f.leading_zeros() as usize + 1;
    if len > 8 || i + len > b.len() {
        return None;
    }
    let mut v = (f as u64) & (0xff >> len);
    let mut all_ones = v == (0xff >> len) as u64;
    for k in 1..len {
        v = v << 8 | b[i + k] as u64;
        all_ones &= b[i + k] == 0xff;
    }
    Some((if all_ones { None } else { Some(v) }, len))
}

fn uint(b: &[u8]) -> u64 {
    b.iter().fold(0, |a, x| a << 8 | *x as u64)
}

/// Elementos filhos (id, conteúdo, posição do conteúdo no trecho).
fn elements(b: &[u8]) -> Vec<(u32, &[u8], usize)> {
    let mut v = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let Some((id, il)) = read_id(b, i) else { break };
        let Some((sz, sl)) = read_size(b, i + il) else { break };
        let start = i + il + sl;
        let end = match sz {
            Some(s) => (start as u64 + s).min(b.len() as u64) as usize,
            None => b.len(),
        };
        v.push((id, &b[start..end], start));
        i = end;
    }
    v
}

#[derive(Debug, Clone)]
pub struct Init {
    /// Nanossegundos por unidade de Timecode.
    pub scale_ns: u64,
    /// Posição (no arquivo) do começo dos dados do Segment.
    pub segment_data: u64,
}

pub fn parse_init(b: &[u8]) -> Result<Init> {
    let mut i = 0;
    // EBML header
    let (id, il) = read_id(b, i).context("webm vazio")?;
    if id != 0x1A45_DFA3 {
        bail!("não é webm");
    }
    let (sz, sl) = read_size(b, i + il).context("webm")?;
    i += il + sl + sz.context("cabeçalho")? as usize;
    let (id, il) = read_id(b, i).context("sem Segment")?;
    if id != SEGMENT {
        bail!("sem Segment");
    }
    let (_, sl) = read_size(b, i + il).context("Segment")?;
    let segment_data = (i + il + sl) as u64;
    let mut scale_ns = 1_000_000;
    for (id, body, _) in elements(&b[segment_data as usize..]) {
        if id == INFO {
            for (id, v, _) in elements(body) {
                if id == TIMECODE_SCALE {
                    scale_ns = uint(v);
                }
            }
        }
    }
    Ok(Init { scale_ns, segment_data })
}

/// Cues → segmentos (posição de cada Cluster no arquivo e seu tempo).
pub fn parse_cues(b: &[u8], init: &Init, file_size: u64) -> Result<Vec<crate::fmp4::Seg>> {
    let (id, body, _) = elements(b).into_iter().next().context("sem Cues")?;
    if id != CUES {
        bail!("índice não é Cues");
    }
    let mut pts: Vec<(u64, u64)> = Vec::new();
    for (id, cp, _) in elements(body) {
        if id != CUE_POINT {
            continue;
        }
        let mut t = None;
        let mut pos = None;
        for (id, v, _) in elements(cp) {
            match id {
                CUE_TIME => t = Some(uint(v)),
                CUE_TRACK_POS => {
                    for (id, v, _) in elements(v) {
                        if id == CUE_CLUSTER_POS {
                            pos = Some(uint(v));
                        }
                    }
                }
                _ => {}
            }
        }
        if let (Some(t), Some(p)) = (t, pos) {
            pts.push((t * init.scale_ns / 1_000_000, init.segment_data + p));
        }
    }
    pts.sort();
    pts.dedup_by_key(|x| x.1);
    let mut v = Vec::new();
    for (k, (t, off)) in pts.iter().enumerate() {
        let (next_t, next_off) = pts.get(k + 1).copied().unwrap_or((t + 5000, file_size));
        v.push(crate::fmp4::Seg { offset: *off, size: (next_off - off) as u32, start_ms: *t, dur_ms: next_t - t });
    }
    Ok(v)
}

/// Pacote de áudio.
#[derive(Debug, Clone)]
pub struct Packet {
    pub pts_ms: i64,
    pub data: Vec<u8>,
}

/// Um ou mais Clusters inteiros → pacotes.
pub fn parse_clusters(b: &[u8], init: &Init) -> Result<Vec<Packet>> {
    let mut out = Vec::new();
    for (id, cl, _) in elements(b) {
        if id != CLUSTER {
            continue;
        }
        let mut base = 0i64;
        for (id, v, _) in elements(cl) {
            match id {
                TIMECODE => base = uint(v) as i64,
                SIMPLE_BLOCK => push_block(v, base, init, &mut out),
                BLOCK_GROUP => {
                    for (id, v, _) in elements(v) {
                        if id == BLOCK {
                            push_block(v, base, init, &mut out);
                        }
                    }
                }
                _ => {}
            }
        }
    }
    Ok(out)
}

fn push_block(v: &[u8], base: i64, init: &Init, out: &mut Vec<Packet>) {
    let Some((_track, tl)) = read_size(v, 0) else { return };
    if v.len() < tl + 3 {
        return;
    }
    let rel = i16::from_be_bytes([v[tl], v[tl + 1]]) as i64;
    let flags = v[tl + 2];
    if flags & 0x06 != 0 {
        return; // com "lacing": o YouTube não usa para Opus
    }
    let t = (base + rel) * init.scale_ns as i64 / 1_000_000;
    out.push(Packet { pts_ms: t, data: v[tl + 3..].to_vec() });
}
