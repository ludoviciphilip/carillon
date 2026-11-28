//! O servidor do celular de ponta a ponta, com um "celular" de mentira: código errado é
//! recusado; microfone do celular vira pacotes de voz; o som do Carillon chega no
//! alto-falante do celular; quadros JPEG viram câmera.

use std::{
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

#[derive(Debug)]
struct NoVerify;

impl rustls::client::danger::ServerCertVerifier for NoVerify {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _: &[u8],
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider().signature_verification_algorithms.supported_schemes()
    }
}

fn connector() -> tokio_tungstenite::Connector {
    let cfg = rustls::ClientConfig::builder().dangerous().with_custom_certificate_verifier(Arc::new(NoVerify)).with_no_client_auth();
    tokio_tungstenite::Connector::Rustls(Arc::new(cfg))
}

fn jpeg(w: u32, h: u32) -> Vec<u8> {
    let mut img = image::RgbImage::new(w, h);
    for (x, _, p) in img.enumerate_pixels_mut() {
        *p = image::Rgb([(x * 255 / w) as u8, 100, 50]);
    }
    let mut out = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80).encode_image(&img).unwrap();
    out
}

#[test]
fn celular_de_ponta_a_ponta() {
    let dir = tempfile::tempdir().unwrap();
    let changes = Arc::new(AtomicUsize::new(0));
    let c2 = changes.clone();
    let srv = carillon_phone::PhoneServer::start(dir.path(), move || {
        c2.fetch_add(1, Ordering::Relaxed);
    })
    .unwrap();
    let port = srv.port();
    let token = srv.token();
    assert!(carillon_voice::input_devices().contains(&carillon_phone::MIC.to_string()));
    assert!(carillon_voice::output_devices().contains(&carillon_phone::SPEAKER.to_string()));
    assert!(carillon_screen::camera::cameras().contains(&carillon_phone::CAMERA.to_string()));

    // motor de voz usando o celular como microfone e alto-falante
    let sent = Arc::new(AtomicUsize::new(0));
    let s2 = sent.clone();
    let engine = carillon_voice::Engine::start(
        carillon_voice::Config {
            input: carillon_voice::Input::Device(Some(carillon_phone::MIC.into())),
            output: carillon_voice::Output::Device(Some(carillon_phone::SPEAKER.into())),
            capture: carillon_voice::CaptureOpts { noise_suppression: false, ..Default::default() },
            volume: 1.0,
        },
        move |_| {
            s2.fetch_add(1, Ordering::Relaxed);
        },
    )
    .unwrap();

    // câmera do celular em uso
    let frames = Arc::new(parking_lot::Mutex::new(Vec::<(usize, usize)>::new()));
    let f2 = frames.clone();
    let cam = carillon_screen::capture(
        carillon_screen::Source::Camera(Some(carillon_phone::CAMERA.into())),
        30,
        Box::new(move |f| f2.lock().push((f.width, f.height))),
    )
    .unwrap();

    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        // página
        let url = format!("wss://127.0.0.1:{port}/ws?t=errado");
        let bad = tokio_tungstenite::connect_async_tls_with_config(url, None, false, Some(connector())).await;
        assert!(bad.is_err(), "código errado não conecta");

        let url = format!("wss://127.0.0.1:{port}/ws?t={token}");
        let (mut ws, _) = tokio_tungstenite::connect_async_tls_with_config(url, None, false, Some(connector())).await.unwrap();
        ws.send(Message::Text(r#"{"name":"Pixel 9 (Chrome)","mic":true,"speaker":true,"camera":true}"#.into())).await.unwrap();

        // microfone: 2 s de "voz" em blocos de 20 ms
        let mut speaker_bytes = 0usize;
        let mut wants_camera = false;
        let tone: Vec<u8> = (0..960)
            .flat_map(|i| (((std::f32::consts::TAU * 220.0 * i as f32 / 48000.0).sin() * 9000.0) as i16).to_le_bytes())
            .collect();
        let pic = jpeg(640, 360);
        for k in 0..100 {
            let mut m = vec![1u8];
            m.extend_from_slice(&tone);
            ws.send(Message::Binary(m.into())).await.unwrap();
            if k == 20 {
                carillon_voice::chime::play(carillon_voice::chime::Kind::Join, Some(carillon_phone::SPEAKER.into()), 0.5);
            }
            if wants_camera && k % 4 == 0 {
                let mut m = vec![2u8];
                m.extend_from_slice(&pic);
                ws.send(Message::Binary(m.into())).await.unwrap();
            }
            // o que o Carillon manda
            while let Ok(Some(Ok(m))) = tokio::time::timeout(Duration::from_millis(1), ws.next()).await {
                match m {
                    Message::Binary(b) if b[0] == 1 => speaker_bytes += b.len() - 1,
                    Message::Text(t) => {
                        let v: serde_json::Value = serde_json::from_str(&t).unwrap();
                        wants_camera = v["camera"].as_bool().unwrap_or(false);
                        assert!(v["mic"].as_bool().unwrap() && v["speaker"].as_bool().unwrap(), "o motor está usando: {t}");
                    }
                    _ => {}
                }
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let st = srv.status();
        assert_eq!(st.device.as_deref(), Some("Pixel 9 (Chrome)"));
        assert!(st.mic && st.speaker && st.camera);
        assert!(sent.load(Ordering::Relaxed) > 50, "o microfone do celular virou voz: {} pacotes", sent.load(Ordering::Relaxed));
        assert!(speaker_bytes > 48_000 * 2 / 2, "o alto-falante do celular recebeu {speaker_bytes} bytes");
        assert!(wants_camera, "o Carillon pediu a câmera");
        assert!(frames.lock().iter().any(|f| *f == (640, 360)), "quadros da câmera chegaram: {:?}", frames.lock().len());
        ws.close(None).await.ok();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    assert!(srv.status().device.is_none(), "desconectou");
    assert!(changes.load(Ordering::Relaxed) >= 2);
    cam.stop();
    engine.stop();
    srv.stop();
    assert!(!carillon_voice::input_devices().contains(&carillon_phone::MIC.to_string()), "desligar tira o dispositivo da lista");
}
