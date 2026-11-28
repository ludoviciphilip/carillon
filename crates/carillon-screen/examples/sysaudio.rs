//! Testa a captura do som do sistema (sem o do próprio processo).
//! `cargo run -p carillon-screen --example sysaudio -- [segundos] [saída-para-o-tom-próprio]`
//! Mostra o nível capturado a cada 100 ms. Se a saída for dada, este processo toca
//! um tom de 440 Hz nela: ele NÃO deve aparecer na captura.

use std::{
    sync::{Arc, Mutex},
    time::Duration,
};

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let secs: u64 = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(4);
    let own = args.get(2).cloned();
    let _tone = own.map(play_own_tone);
    let buf: Arc<Mutex<Vec<f32>>> = Default::default();
    let b2 = buf.clone();
    let cap = carillon_screen::audio::capture_system_audio(Box::new(move |s| b2.lock().unwrap().extend_from_slice(s)))?;
    for _ in 0..secs * 10 {
        std::thread::sleep(Duration::from_millis(100));
        let v = std::mem::take(&mut *buf.lock().unwrap());
        let rms = (v.iter().map(|x| x * x).sum::<f32>() / v.len().max(1) as f32).sqrt();
        println!("{} amostras, rms {:.4}", v.len(), rms);
    }
    cap.stop();
    Ok(())
}

fn play_own_tone(dev: String) -> cpal::Stream {
    use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
    let host = cpal::default_host();
    let d = host
        .output_devices()
        .unwrap()
        .find(|d| d.description().map(|x| x.name().contains(&dev)).unwrap_or(false))
        .expect("saída não encontrada");
    let cfg = d.default_output_config().unwrap();
    let (rate, ch) = (cfg.sample_rate() as f32, cfg.channels() as usize);
    let mut t = 0f32;
    let s = d
        .build_output_stream::<f32, _, _>(
            cfg.config(),
            move |out: &mut [f32], _| {
                for fr in out.chunks_mut(ch) {
                    let v = (t * 440.0 * std::f32::consts::TAU).sin() * 0.3;
                    t += 1.0 / rate;
                    fr.iter_mut().for_each(|x| *x = v);
                }
            },
            |e| eprintln!("{e}"),
            None,
        )
        .unwrap();
    s.play().unwrap();
    s
}
