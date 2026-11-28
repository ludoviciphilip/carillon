//! Toca um vídeo sem interface: mostra o que chega (imagens, som, estado).
//! `cargo run --release -p carillon-watch --example play -- <link> [segundos] [pular-para-s]`
use std::{sync::{Arc, Mutex}, time::Duration};

fn main() -> anyhow::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    let id = carillon_watch::parse_id(a.get(1).map(String::as_str).unwrap_or("dQw4w9WgXcQ")).expect("link");
    let secs: u64 = a.get(2).and_then(|s| s.parse().ok()).unwrap_or(8);
    let jump: Option<u64> = a.get(3).and_then(|s| s.parse().ok());
    carillon_watch::init(std::env::temp_dir().join("carillon-yt"));
    let t = std::time::Instant::now();
    let m = carillon_watch::resolve(&id, 1080)?;
    println!("{} — {} ({} s, {}x{}@{}) em {:.1} s", m.title, m.channel, m.duration_ms / 1000, m.width, m.height, m.fps, t.elapsed().as_secs_f32());
    let samples = Arc::new(Mutex::new(0usize));
    let s2 = samples.clone();
    let p = carillon_watch::Player::open(m, 0, true, Box::new(move |pcm, _flush| *s2.lock().unwrap() += pcm.len()));
    let t = std::time::Instant::now();
    let (mut frames, mut first) = (0, None);
    let mut jumped = false;
    while t.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_millis(5));
        if let Some(f) = p.take_frame() {
            frames += 1;
            if first.is_none() {
                first = Some(t.elapsed());
                println!("1ª imagem em {:.2} s ({}x{}, pts {} ms)", t.elapsed().as_secs_f32(), f.width, f.height, f.pts_ms);
            }
            if frames % 60 == 0 {
                println!("{:5.1} s: relógio {} ms, imagem {} ms (dif {} ms), som {:.2} s, {:?}", t.elapsed().as_secs_f32(), p.position(), f.pts_ms, p.position() as i64 - f.pts_ms, *samples.lock().unwrap() as f32 / 48000.0, p.status());
            }
        }
        if let (Some(j), false) = (jump, jumped) && t.elapsed() > Duration::from_secs(secs / 2) {
            jumped = true;
            println!("--- pulando para {j} s");
            p.set(true, j * 1000);
        }
        if let Some(e) = p.error() { println!("erro: {e}"); break; }
    }
    println!("{frames} imagens em {secs} s; som entregue {:.2} s; estado {:?}", *samples.lock().unwrap() as f32 / 48000.0, p.status());
    Ok(())
}
