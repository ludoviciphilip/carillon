//! Liga o servidor do celular com um motor de voz e a câmera usando o celular, e mostra
//! o que chega a cada segundo. `cargo run -p carillon-phone --example serve -- [segundos]`
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn main() -> anyhow::Result<()> {
    let secs: u64 = std::env::args().nth(1).and_then(|s| s.parse().ok()).unwrap_or(30);
    let dir = std::env::temp_dir().join("carillon-celular-teste");
    let srv = carillon_phone::PhoneServer::start(&dir, || {})?;
    println!("URL {}", srv.url().unwrap_or_else(|| format!("https://127.0.0.1:{}/#{}", srv.port(), srv.token())));
    println!("LOCAL https://127.0.0.1:{}/#{}", srv.port(), srv.token());
    let sent = Arc::new(AtomicUsize::new(0));
    let s2 = sent.clone();
    let engine = carillon_voice::Engine::start(
        carillon_voice::Config {
            input: carillon_voice::Input::Device(Some(carillon_phone::MIC.into())),
            output: carillon_voice::Output::Device(Some(carillon_phone::SPEAKER.into())),
            capture: carillon_voice::CaptureOpts { noise_suppression: false, gate_db: -70.0, ..Default::default() },
            volume: 1.0,
        },
        move |_| {
            s2.fetch_add(1, Ordering::Relaxed);
        },
    )?;
    let frames = Arc::new(AtomicUsize::new(0));
    let dims = Arc::new(parking_lot::Mutex::new((0, 0)));
    let (f2, d2) = (frames.clone(), dims.clone());
    let cam = carillon_screen::capture(
        carillon_screen::Source::Camera(Some(carillon_phone::CAMERA.into())),
        30,
        Box::new(move |f| {
            f2.fetch_add(1, Ordering::Relaxed);
            *d2.lock() = (f.width, f.height);
        }),
    )?;
    for i in 0..secs {
        std::thread::sleep(Duration::from_secs(1));
        if i % 3 == 0 {
            carillon_voice::chime::play(carillon_voice::chime::Kind::Join, Some(carillon_phone::SPEAKER.into()), 0.4);
        }
        let l = engine.levels();
        println!(
            "{i:>3}s celular {:?} | voz: {} pacotes, mic {:>3}% | câmera: {} quadros {:?}",
            srv.status(),
            sent.load(Ordering::Relaxed),
            (l.mic * 100.0) as u32,
            frames.load(Ordering::Relaxed),
            *dims.lock()
        );
    }
    cam.stop();
    engine.stop();
    Ok(())
}
