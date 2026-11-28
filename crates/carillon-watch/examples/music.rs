//! Busca uma música no YouTube Music e toca só o áudio (sem interface).
//! `cargo run --release -p carillon-watch --example music -- "busca" [segundos]`
use std::{sync::{Arc, Mutex}, time::Duration};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let q = a.get(1).cloned().unwrap_or("bohemian rhapsody".into());
    let secs: u64 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(6);
    carillon_watch::init(std::env::var("YT_DIR").map(Into::into).unwrap_or_else(|_| std::env::temp_dir().join("carillon-yt")));
    let t = std::time::Instant::now();
    let hits = carillon_watch::search::tracks(&q)?;
    println!("{} músicas em {:.1} s", hits.len(), t.elapsed().as_secs_f32());
    for h in hits.iter().take(5) { println!("  {}|{}|{}|{}", h.id, h.title, h.artist, h.duration_ms); }
    let v = carillon_watch::search::videos(&q)?;
    println!("{} vídeos; 1º: {} — {}", v.len(), v.first().map(|h| h.title.as_str()).unwrap_or(""), v.first().map(|h| h.artist.as_str()).unwrap_or(""));
    let h = hits.first().expect("sem resultados");
    if let Some(u) = &h.thumb { println!("capa: {} bytes", carillon_watch::search::image(u)?.len()); }
    let m = carillon_watch::resolve(&h.id, 0)?;
    println!("áudio: {} ({} s), vídeo? {} {}", m.title, m.duration_ms / 1000, m.video.is_some(), m.audio.url.split(['?', '&']).find(|p| p.starts_with("c=")).unwrap_or(""));
    let got = Arc::new(Mutex::new(0usize));
    let g2 = got.clone();
    let start: u64 = std::env::var("START_MS").ok().and_then(|s| s.parse().ok()).unwrap_or(0);
    let p = carillon_watch::Player::open(m, start, true, Box::new(move |pcm, _| *g2.lock().unwrap() += pcm.len()));
    let t = std::time::Instant::now();
    while t.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_secs(1));
        println!("{:4.1} s: relógio {} ms, som {:.2} s, {:?}", t.elapsed().as_secs_f32(), p.position(), *got.lock().unwrap() as f32 / 48000.0, p.status());
    }
    Ok(())
}
