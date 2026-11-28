//! Testa os demuxers e o decodificador com pedaços de arquivos DASH baixados.
//! `cargo run -p carillon-watch --example demux -- video.mp4 audio.webm`
use carillon_watch::{fmp4, webm};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let v = std::fs::read(&a[1])?;
    let init = fmp4::parse_init(&v)?;
    println!("vídeo: {}x{} timescale {} nal {} sps {} pps {}", init.width, init.height, init.timescale, init.nal_len, init.sps.len(), init.pps.len());
    let moov_end = fmp4::boxes(&v).iter().find(|b| &b.0 == b"moov").map(|b| b.2 + 8 + b.1.len()).unwrap();
    let sidx = fmp4::boxes(&v[moov_end..]).iter().find(|b| &b.0 == b"sidx").map(|b| (b.2, b.1.len())).unwrap();
    let sidx_end = (moov_end + sidx.0 + 8 + sidx.1) as u64;
    let segs = fmp4::parse_sidx(&v[moov_end..], sidx_end)?;
    println!("{} segmentos; primeiros: {:?}", segs.len(), &segs[..3.min(segs.len())]);
    let s0 = segs[0];
    let seg = &v[s0.offset as usize..(s0.offset + s0.size as u64) as usize];
    let samples = fmp4::parse_segment(seg, &init)?;
    println!("segmento 0: {} amostras, chaves {}, pts {}..{} ms", samples.len(), samples.iter().filter(|s| s.key).count(), samples.first().unwrap().pts_ms, samples.last().unwrap().pts_ms);
    let mut dec = openh264::decoder::Decoder::with_api_config(openh264::OpenH264API::from_source(), openh264::decoder::DecoderConfig::new().flush_after_decode(openh264::decoder::Flush::NoFlush))?;
    let (mut ok, mut none, mut err) = (0, 0, 0);
    let t = std::time::Instant::now();
    let mut last = None;
    for s in &samples {
        match dec.decode(&s.data) {
            Ok(Some(y)) => {
                ok += 1;
                use openh264::formats::YUVSource;
                last = Some(y.dimensions());
            }
            Ok(None) => none += 1,
            Err(e) => {
                err += 1;
                if err < 3 { println!("erro: {e}"); }
            }
        }
    }
    // o que ficou preso no decodificador (B-frames)
    let flushed = dec.flush_remaining().map(|v| v.len()).unwrap_or(0);
    println!("decodificados {ok}, sem saída {none}, erros {err}, no fim {flushed}, último {:?}, {:.1} ms/quadro", last, t.elapsed().as_secs_f64() * 1000.0 / samples.len() as f64);

    let w = std::fs::read(&a[2])?;
    let wi = webm::parse_init(&w)?;
    println!("áudio: escala {} ns, segment_data {}", wi.scale_ns, wi.segment_data);
    let cues_at: usize = a.get(3).and_then(|s| s.parse().ok()).unwrap_or(259);
    let cues = webm::parse_cues(&w[cues_at..], &wi, w.len() as u64)?;
    println!("{} clusters; primeiros {:?}", cues.len(), &cues[..3.min(cues.len())]);
    let c0 = cues[0];
    let pk = webm::parse_clusters(&w[c0.offset as usize..(c0.offset + c0.size as u64) as usize], &wi)?;
    let mut od = opus1::OpusDecoder::new(opus1::SampleRate::Hz48000, opus1::Channels::Mono)?;
    let mut pcm = vec![0f32; 5760];
    let mut total = 0;
    for p in &pk {
        let n = od.decode(&p.data, 5760, &mut pcm).unwrap_or(0);
        total += n;
    }
    println!("cluster 0: {} pacotes, {} amostras ({:.2} s), pts {}..{}", pk.len(), total, total as f32 / 48000.0, pk.first().unwrap().pts_ms, pk.last().unwrap().pts_ms);
    Ok(())
}
