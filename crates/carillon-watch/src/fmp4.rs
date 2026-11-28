//! MP4 fragmentado (DASH do YouTube): só o necessário para tocar H.264.
//!
//! - `init`: `moov` → timescale e o `avcC` (SPS/PPS, tamanho do prefixo das NALs).
//! - `sidx`: onde começa cada segmento (bytes) e quando (tempo) — para pular.
//! - segmento (`moof` + `mdat`): amostras com tempo de decodificação/apresentação.

use anyhow::{Context, Result, bail};

fn be32(b: &[u8], i: usize) -> u32 {
    u32::from_be_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]])
}
fn be64(b: &[u8], i: usize) -> u64 {
    u64::from_be_bytes(b[i..i + 8].try_into().unwrap())
}

/// Caixas (tipo, conteúdo) de um trecho.
pub fn boxes(b: &[u8]) -> Vec<([u8; 4], &[u8], usize)> {
    let mut v = Vec::new();
    let mut i = 0;
    while i + 8 <= b.len() {
        let mut size = be32(b, i) as usize;
        let ty: [u8; 4] = b[i + 4..i + 8].try_into().unwrap();
        let mut hdr = 8;
        if size == 1 && i + 16 <= b.len() {
            size = be64(b, i + 8) as usize;
            hdr = 16;
        } else if size == 0 {
            size = b.len() - i;
        }
        if size < hdr || i + size > b.len() {
            break;
        }
        v.push((ty, &b[i + hdr..i + size], i));
        i += size;
    }
    v
}

fn find<'a>(b: &'a [u8], path: &[&[u8; 4]]) -> Option<&'a [u8]> {
    let (first, rest) = path.split_first()?;
    let (_, body, _) = boxes(b).into_iter().find(|(t, _, _)| t == *first)?;
    if rest.is_empty() { Some(body) } else { find(body, rest) }
}

#[derive(Debug, Clone)]
pub struct Init {
    pub timescale: u32,
    /// Tamanho do prefixo de comprimento das NALs (normalmente 4).
    pub nal_len: usize,
    pub sps: Vec<Vec<u8>>,
    pub pps: Vec<Vec<u8>>,
    pub width: u16,
    pub height: u16,
}

pub fn parse_init(b: &[u8]) -> Result<Init> {
    let mdia = find(b, &[b"moov", b"trak", b"mdia"]).context("init sem mdia")?;
    let mdhd = find(mdia, &[b"mdhd"]).context("sem mdhd")?;
    let timescale = if mdhd[0] == 1 { be32(mdhd, 20) } else { be32(mdhd, 12) };
    let stsd = find(mdia, &[b"minf", b"stbl", b"stsd"]).context("sem stsd")?;
    // stsd: versão/flags(4) + quantidade(4) + entradas
    let entries = &stsd[8..];
    let (ty, avc1, _) = boxes(entries).into_iter().next().context("stsd vazio")?;
    if &ty != b"avc1" && &ty != b"avc3" {
        bail!("vídeo não é H.264 ({})", String::from_utf8_lossy(&ty));
    }
    // VisualSampleEntry: 78 bytes fixos antes das caixas filhas
    let width = u16::from_be_bytes([avc1[24], avc1[25]]);
    let height = u16::from_be_bytes([avc1[26], avc1[27]]);
    let avcc = find(&avc1[78..], &[b"avcC"]).context("sem avcC")?;
    let nal_len = (avcc[4] & 3) as usize + 1;
    let mut i = 5;
    let nsps = (avcc[i] & 0x1f) as usize;
    i += 1;
    let mut sps = Vec::new();
    for _ in 0..nsps {
        let l = u16::from_be_bytes([avcc[i], avcc[i + 1]]) as usize;
        sps.push(avcc[i + 2..i + 2 + l].to_vec());
        i += 2 + l;
    }
    let npps = avcc[i] as usize;
    i += 1;
    let mut pps = Vec::new();
    for _ in 0..npps {
        let l = u16::from_be_bytes([avcc[i], avcc[i + 1]]) as usize;
        pps.push(avcc[i + 2..i + 2 + l].to_vec());
        i += 2 + l;
    }
    Ok(Init { timescale, nal_len, sps, pps, width, height })
}

/// Um segmento no arquivo.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Seg {
    pub offset: u64,
    pub size: u32,
    /// Início e duração (ms).
    pub start_ms: u64,
    pub dur_ms: u64,
}

/// `sidx` → segmentos. `sidx_end` = posição do byte logo após a caixa `sidx` no arquivo.
pub fn parse_sidx(b: &[u8], sidx_end_in_file: u64) -> Result<Vec<Seg>> {
    let (ty, s, _) = boxes(b).into_iter().find(|(t, _, _)| t == b"sidx").context("sem sidx")?;
    let _ = ty;
    let ver = s[0];
    let timescale = be32(s, 8) as u64;
    let (mut t, first_off, mut i) =
        if ver == 0 { (be32(s, 12) as u64, be32(s, 16) as u64, 20) } else { (be64(s, 12), be64(s, 20), 28) };
    i += 2; // reservado
    let n = u16::from_be_bytes([s[i], s[i + 1]]) as usize;
    i += 2;
    let mut off = sidx_end_in_file + first_off;
    let mut v = Vec::with_capacity(n);
    for _ in 0..n {
        let size = be32(s, i) & 0x7fff_ffff;
        let dur = be32(s, i + 4) as u64;
        v.push(Seg { offset: off, size, start_ms: t * 1000 / timescale, dur_ms: dur * 1000 / timescale });
        off += size as u64;
        t += dur;
        i += 12;
    }
    Ok(v)
}

/// Uma amostra de vídeo pronta para o decodificador (Annex B).
#[derive(Debug, Clone)]
pub struct Sample {
    /// Tempo de apresentação (ms).
    pub pts_ms: i64,
    pub key: bool,
    pub data: Vec<u8>,
}

/// `moof` + `mdat` → amostras (com SPS/PPS na frente dos quadros-chave).
pub fn parse_segment(b: &[u8], init: &Init) -> Result<Vec<Sample>> {
    let mut out = Vec::new();
    let bx = boxes(b);
    let mut k = 0;
    while k < bx.len() {
        let (ty, moof, moof_pos) = bx[k];
        if &ty != b"moof" {
            k += 1;
            continue;
        }
        let traf = find(moof, &[b"traf"]).context("sem traf")?;
        let tfhd = find(traf, &[b"tfhd"]).context("sem tfhd")?;
        let tf_flags = be32(tfhd, 0) & 0xff_ffff;
        let mut p = 8;
        if tf_flags & 0x1 != 0 {
            p += 8;
        }
        if tf_flags & 0x2 != 0 {
            p += 4;
        }
        let def_dur = if tf_flags & 0x8 != 0 {
            let d = be32(tfhd, p);
            p += 4;
            d
        } else {
            0
        };
        let def_size = if tf_flags & 0x10 != 0 {
            let d = be32(tfhd, p);
            p += 4;
            d
        } else {
            0
        };
        let def_flags = if tf_flags & 0x20 != 0 { be32(tfhd, p) } else { 0 };
        let mut dts = match find(traf, &[b"tfdt"]) {
            Some(t) if t[0] == 1 => be64(t, 4) as i64,
            Some(t) => be32(t, 4) as i64,
            None => 0,
        };
        let trun = find(traf, &[b"trun"]).context("sem trun")?;
        let fl = be32(trun, 0) & 0xff_ffff;
        let ver = trun[0];
        let n = be32(trun, 4) as usize;
        let mut i = 8;
        let data_off = if fl & 0x1 != 0 {
            let d = be32(trun, i) as i32;
            i += 4;
            d
        } else {
            0
        };
        let first_flags = if fl & 0x4 != 0 {
            let d = be32(trun, i);
            i += 4;
            Some(d)
        } else {
            None
        };
        // dados começam em moof_pos + data_off (relativo ao início do moof, com cabeçalho)
        let mut pos = (moof_pos as i64 + data_off as i64) as usize;
        if data_off == 0 {
            // sem offset: logo depois do moof, dentro do mdat
            let mdat = bx.get(k + 1).context("sem mdat")?;
            pos = mdat.2 + 8;
        }
        let ts = init.timescale as i64;
        for s in 0..n {
            let dur = if fl & 0x100 != 0 {
                let d = be32(trun, i);
                i += 4;
                d
            } else {
                def_dur
            };
            let size = if fl & 0x200 != 0 {
                let d = be32(trun, i);
                i += 4;
                d
            } else {
                def_size
            } as usize;
            let flags = if fl & 0x400 != 0 {
                let d = be32(trun, i);
                i += 4;
                d
            } else if s == 0 {
                first_flags.unwrap_or(def_flags)
            } else {
                def_flags
            };
            let cto = if fl & 0x800 != 0 {
                let d = be32(trun, i);
                i += 4;
                if ver == 0 { d as i64 } else { d as i32 as i64 }
            } else {
                0
            };
            if pos + size > b.len() {
                bail!("amostra passa do fim do segmento");
            }
            let key = flags & 0x0001_0000 == 0; // sample_is_non_sync_sample
            out.push(Sample { pts_ms: (dts + cto) * 1000 / ts, key, data: to_annexb(&b[pos..pos + size], init, key) });
            pos += size;
            dts += dur as i64;
        }
        k += 1;
    }
    Ok(out)
}

/// Prefixos de comprimento → códigos de início (e SPS/PPS antes de quadros-chave).
fn to_annexb(src: &[u8], init: &Init, key: bool) -> Vec<u8> {
    let mut o = Vec::with_capacity(src.len() + 64);
    if key {
        for p in init.sps.iter().chain(&init.pps) {
            o.extend_from_slice(&[0, 0, 0, 1]);
            o.extend_from_slice(p);
        }
    }
    let mut i = 0;
    while i + init.nal_len <= src.len() {
        let mut l = 0usize;
        for k in 0..init.nal_len {
            l = l << 8 | src[i + k] as usize;
        }
        i += init.nal_len;
        if i + l > src.len() {
            break;
        }
        o.extend_from_slice(&[0, 0, 0, 1]);
        o.extend_from_slice(&src[i..i + l]);
        i += l;
    }
    o
}
