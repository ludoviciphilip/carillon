//! Regressão: duas sessões do portal de captura seguidas (cada uma numa thread/runtime
//! própria, como o app faz). A segunda não pode travar.
#[cfg(target_os = "linux")]
fn main() {
    for i in 1..=3 {
        let r = std::thread::spawn(move || {
            // como o app: cada captura numa thread própria, portal no runtime fixo
            carillon_screen::on_portal(async { tokio::time::timeout(std::time::Duration::from_secs(5), carillon_screen::portal_probe()).await })
        })
        .join()
        .unwrap();
        println!("sessão {i}: {}", match r {
            Ok(Ok(())) => "ok".to_string(),
            Ok(Err(e)) => format!("erro {e:#}"),
            Err(_) => "TRAVOU (5 s)".to_string(),
        });
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {}
