//! Compartilhar, parar e compartilhar de novo no mesmo processo (seletor do sistema
//! nas duas vezes). `cargo run -p carillon-screen --example reshare`
use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

fn main() -> anyhow::Result<()> {
    for i in 1..=2 {
        let n = Arc::new(AtomicUsize::new(0));
        let n2 = n.clone();
        let t = std::time::Instant::now();
        println!("rodada {i}: abrindo o seletor");
        let cap = carillon_screen::capture(carillon_screen::Source::System, 30, Box::new(move |_| {
            n2.fetch_add(1, Ordering::Relaxed);
        }))?;
        println!("rodada {i}: escolhida em {:.1} s", t.elapsed().as_secs_f32());
        std::thread::sleep(Duration::from_secs(3));
        cap.stop();
        println!("rodada {i}: {} quadros", n.load(Ordering::Relaxed));
        drop(cap);
        std::thread::sleep(Duration::from_secs(1));
    }
    println!("OK");
    Ok(())
}
