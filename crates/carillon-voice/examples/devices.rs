//! Lista os dispositivos e mede o microfone padrão por alguns segundos.
//! `cargo run -p carillon-voice --example devices [segundos] [--chime]`

use std::time::Duration;

use carillon_voice::*;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(3);
    println!("microfones: {:?}", input_devices());
    println!("saídas: {:?}", output_devices());
    // CARILLON_MIC="Monitor of ..." mede o que sai no alto-falante (teste sem falar)
    let input = Input::Device(std::env::var("CARILLON_MIC").ok());
    let opts = CaptureOpts { noise_suppression: std::env::var("CARILLON_MIC").is_err(), ..Default::default() };
    let e = Engine::start(Config { input, output: Output::Null { record: false }, capture: opts, volume: 1.0 }, |_| {})?;
    if args.iter().any(|a| a == "--chime") {
        chime::play(chime::Kind::Ring, None, 0.3);
    }
    let mut sent = 0;
    for _ in 0..secs * 10 {
        std::thread::sleep(Duration::from_millis(100));
        let l = e.levels();
        sent += l.me_speaking as u32;
        println!("mic {:>3}% {}", (l.mic * 100.0) as u32, if l.me_speaking { "falando" } else { "" });
        if let Some(err) = l.error {
            println!("erro: {err}");
        }
    }
    println!("{sent} décimos de segundo transmitindo");
    e.stop();
    Ok(())
}
