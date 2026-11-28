//! Captura de verdade pelo seletor do sistema, codifica, decodifica e salva a imagem.
//! `cargo run -p carillon-screen --example capture -- [segundos] [saida.ppm]`

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use carillon_screen::*;

fn main() -> anyhow::Result<()> {
    tracing_subscriber_init();
    let args: Vec<String> = std::env::args().collect();
    let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(4);
    let out = args.get(2).cloned().unwrap_or_else(|| "captura.ppm".into());
    let source = if std::env::var("TEST_PATTERN").is_ok() { Source::TestPattern { width: 1920, height: 1080 } } else { Source::System };
    let viewer = Arc::new(Mutex::new(Viewer::new()));
    let v2 = viewer.clone();
    let bytes = Arc::new(Mutex::new((0usize, 0u32, 0u32)));
    let b2 = bytes.clone();
    println!("escolha uma tela no seletor do sistema...");
    let s = Sharer::start(source, Quality::default(), move |e| {
        let mut b = b2.lock().unwrap();
        b.0 += e.data.len();
        b.1 += 1;
        b.2 += e.key as u32;
        v2.lock().unwrap().push(e.data);
        Feedback::default()
    })?;
    for _ in 0..secs {
        std::thread::sleep(Duration::from_secs(1));
        let st = s.stats();
        println!("{}x{} {:.1} fps {} kbps (decodificados {})", st.width, st.height, st.fps, st.kbps, viewer.lock().unwrap().decoded());
        if s.ended() {
            println!("captura encerrada pelo sistema");
            break;
        }
    }
    s.stop();
    std::thread::sleep(Duration::from_millis(300));
    let (b, n, k) = *bytes.lock().unwrap();
    println!("{n} quadros ({k} chave), {} KB no total", b / 1024);
    if let Some(p) = viewer.lock().unwrap().take() {
        let mut ppm = format!("P6\n{} {}\n255\n", p.width, p.height).into_bytes();
        for px in p.rgba.chunks(4) {
            ppm.extend_from_slice(&px[..3]);
        }
        std::fs::write(&out, ppm)?;
        println!("imagem decodificada: {out} ({}x{})", p.width, p.height);
    }
    Ok(())
}

fn tracing_subscriber_init() {}
