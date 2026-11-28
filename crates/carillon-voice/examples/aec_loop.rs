//! Eco de verdade pelos dispositivos: o motor A toca a voz do "amigo" (motor B) numa
//! saída e escuta um microfone que capta essa saída (ex.: o monitor de um sink nulo).
//! Mede o que A transmitiria de volta, com e sem cancelamento de eco.
//! `cargo run --release -p carillon-voice --example aec_loop -- "<saída>" "<microfone>"`

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

use carillon_voice::*;

fn speech() -> Vec<f32> {
    let r = 48_000usize;
    (0..r * 4)
        .map(|i| {
            let t = i as f32 / r as f32;
            let syl = (t * 3.3).fract();
            let env = if syl < 0.55 { (syl / 0.55 * std::f32::consts::PI).sin() } else { 0.0 };
            let f0 = 170.0 + 30.0 * (t * 1.7).sin();
            env * (1..7).map(|h| (0.32 / h as f32) * (std::f32::consts::TAU * f0 * h as f32 * t).sin()).sum::<f32>()
        })
        .collect()
}

fn run(out: &str, mic: &str, aec: bool, secs: u64) -> anyhow::Result<(usize, f32)> {
    // A: dispositivos reais; o que A manda volta para C (que só grava)
    let back: Arc<Mutex<Vec<Vec<u8>>>> = Default::default();
    let b2 = back.clone();
    let a = Engine::start(
        Config {
            input: Input::Device(Some(mic.into())),
            output: Output::Device(Some(out.into())),
            capture: CaptureOpts { noise_suppression: false, gate_db: -45.0, echo_cancel: aec, ..Default::default() },
            volume: 1.0,
        },
        move |p| b2.lock().unwrap().push(p),
    )?;
    let a2 = a.clone();
    let b = Engine::start(
        Config { input: Input::Samples(Arc::new(speech())), output: Output::Null { record: false }, capture: CaptureOpts { noise_suppression: false, ..Default::default() }, volume: 1.0 },
        move |p| a2.push([7; 32], &p),
    )?;
    let c = Engine::start(Config { input: Input::Silence, output: Output::Null { record: true }, capture: Default::default(), volume: 1.0 }, |_| {})?;
    // 3 s para o AEC aprender, depois mede
    std::thread::sleep(Duration::from_secs(3));
    back.lock().unwrap().clear();
    let t0 = std::time::Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        std::thread::sleep(Duration::from_millis(20));
        for p in back.lock().unwrap().drain(..) {
            c.push([9; 32], &p);
        }
    }
    std::thread::sleep(Duration::from_millis(300));
    let rec = c.recorded();
    let tail = &rec[rec.len().saturating_sub(48_000 * secs as usize)..];
    let rms = (tail.iter().map(|v| v * v).sum::<f32>() / tail.len().max(1) as f32).sqrt();
    let sent = 0;
    a.stop();
    b.stop();
    c.stop();
    let _ = sent;
    Ok((tail.iter().filter(|v| v.abs() > 0.01).count(), rms))
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let out = args.get(1).cloned().unwrap_or("CarillonTeste".into());
    let mic = args.get(2).cloned().unwrap_or("Monitor of CarillonTeste".into());
    for aec in [false, true] {
        let (loud, rms) = run(&out, &mic, aec, 6)?;
        println!("cancelamento de eco {}: o amigo ouviria de volta rms {rms:.4} ({loud} amostras audíveis)", if aec { "LIGADO " } else { "desligado" });
        std::thread::sleep(Duration::from_millis(500));
    }
    Ok(())
}
