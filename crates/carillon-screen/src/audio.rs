//! Som do computador para acompanhar a tela compartilhada, SEM o som do próprio
//! Carillon (senão quem fala ouviria a própria voz de volta).
//!
//! - Windows: captura de "loopback de processo" excluindo a árvore do Carillon
//!   (Windows 10 2004+).
//! - Linux (PipeWire): captura cada aplicativo que está tocando som, menos o
//!   Carillon, e mistura; apps que começam a tocar depois entram sozinhos.
//!
//! Entrega 48 kHz mono em pedaços (o chamador junta em quadros de 20 ms).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use anyhow::Result;

pub type AudioFn = Box<dyn FnMut(&[f32]) + Send>;

/// Captura de som em andamento (para ao ser derrubada).
pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
}

impl AudioCapture {
    pub fn stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
    }
    pub fn ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop();
    }
}

/// O sistema permite capturar o som (sem o do Carillon)?
pub fn supported() -> bool {
    cfg!(any(target_os = "linux", windows))
}

pub fn capture_system_audio(f: AudioFn) -> Result<AudioCapture> {
    let stop = Arc::new(AtomicBool::new(false));
    let ended = Arc::new(AtomicBool::new(false));
    imp::start(f, stop.clone(), ended.clone())?;
    Ok(AudioCapture { stop, ended })
}

// ---------------------------------------------------------------- Linux

#[cfg(target_os = "linux")]
mod imp {
    use std::{
        cell::RefCell,
        collections::{HashMap, VecDeque},
        rc::Rc,
        sync::Mutex,
        thread,
        time::{Duration, Instant},
    };

    use anyhow::{Result, anyhow};
    use pipewire as pw;
    use pw::{properties::properties, spa};

    use super::*;

    type Rings = Arc<Mutex<HashMap<u32, VecDeque<f32>>>>;
    const MAX_RING: usize = 48_000 / 4; // 250 ms

    pub fn start(mut f: AudioFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) -> Result<()> {
        let rings: Rings = Default::default();
        let (tx, rx) = std::sync::mpsc::channel::<Result<()>>();
        let (r2, s2, e2) = (rings.clone(), stop.clone(), ended.clone());
        thread::Builder::new().name("carillon-som-pw".into()).spawn(move || {
            if let Err(e) = run(r2, s2, &tx) {
                let _ = tx.send(Err(e));
            }
            e2.store(true, Ordering::Relaxed);
        })?;
        rx.recv().map_err(|_| anyhow!("PipeWire não respondeu"))??;
        // mistura a cada 20 ms
        thread::Builder::new().name("carillon-som-mix".into()).spawn(move || {
            let start = Instant::now();
            let mut n = 0u64;
            let mut mix = vec![0f32; 960];
            while !stop.load(Ordering::Relaxed) && !ended.load(Ordering::Relaxed) {
                n += 1;
                let due = start + Duration::from_millis(20 * n);
                if let Some(d) = due.checked_duration_since(Instant::now()) {
                    thread::sleep(d);
                }
                mix.iter_mut().for_each(|s| *s = 0.0);
                {
                    let mut r = rings.lock().unwrap();
                    for ring in r.values_mut() {
                        // deixa 20 ms de folga para o relógio do PipeWire não engasgar
                        if ring.len() < 960 {
                            continue;
                        }
                        for s in mix.iter_mut() {
                            *s += ring.pop_front().unwrap_or(0.0);
                        }
                    }
                }
                mix.iter_mut().for_each(|s| *s = s.clamp(-1.0, 1.0));
                f(&mix);
            }
        })?;
        Ok(())
    }

    struct App {
        _stream: pw::stream::StreamRc,
        _listener: pw::stream::StreamListener<()>,
    }

    fn run(rings: Rings, stop: Arc<AtomicBool>, ready: &std::sync::mpsc::Sender<Result<()>>) -> Result<()> {
        pw::init();
        let mainloop = pw::main_loop::MainLoopRc::new(None)?;
        let context = pw::context::ContextRc::new(&mainloop, None)?;
        let core = context.connect_rc(None)?;
        let registry = core.get_registry_rc()?;
        let apps: Rc<RefCell<HashMap<u32, App>>> = Default::default();
        let me = std::process::id().to_string();

        // O registro global não traz o PID do app: liga num "proxy" do nó e decide
        // quando chegam as propriedades completas.
        type Probe = (pw::node::Node, pw::node::NodeListener);
        let probes: Rc<RefCell<HashMap<u32, Probe>>> = Default::default();
        let reg_weak = registry.downgrade();
        let (core2, apps2, rings2, probes2) = (core.clone(), apps.clone(), rings.clone(), probes.clone());
        let (apps3, rings3, probes3) = (apps.clone(), rings.clone(), probes.clone());
        let _reg = registry
            .add_listener_local()
            .global(move |obj| {
                if obj.type_ != pw::types::ObjectType::Node {
                    return;
                }
                let Some(p) = obj.props else { return };
                if p.get("media.class") != Some("Stream/Output/Audio") {
                    return;
                }
                let Some(reg) = reg_weak.upgrade() else { return };
                let Ok(node) = reg.bind::<pw::node::Node, _>(obj) else { return };
                let id = obj.id;
                let target = p.get("object.serial").map(str::to_string).unwrap_or_else(|| id.to_string());
                let (core, apps, rings, me) = (core2.clone(), apps2.clone(), rings2.clone(), me.clone());
                let listener = node
                    .add_listener_local()
                    .info(move |info| {
                        if apps.borrow().contains_key(&id) {
                            return;
                        }
                        let Some(props) = info.props() else { return };
                        let pid = props.get("application.process.id");
                        let name = props.get("application.name").unwrap_or("?").to_string();
                        if pid == Some(me.as_str()) || pid.is_none() && name.ends_with(&format!("-{me}")) {
                            return; // o próprio Carillon
                        }
                        match capture_app(&core, id, &target, rings.clone()) {
                            Ok(app) => {
                                tracing::info!("som da tela: + {name} ({id})");
                                apps.borrow_mut().insert(id, app);
                            }
                            Err(e) => tracing::debug!("som de {name}: {e:#}"),
                        }
                    })
                    .register();
                probes2.borrow_mut().insert(id, (node, listener));
            })
            .global_remove(move |id| {
                probes3.borrow_mut().remove(&id);
                if apps3.borrow_mut().remove(&id).is_some() {
                    rings3.lock().unwrap().remove(&id);
                }
            })
            .register();
        let _ = ready.send(Ok(()));
        let ml = mainloop.clone();
        let timer = mainloop.loop_().add_timer(move |_| {
            if stop.load(Ordering::Relaxed) {
                ml.quit();
            }
        });
        timer.update_timer(Some(Duration::from_millis(100)), Some(Duration::from_millis(100))).into_result()?;
        mainloop.run();
        apps.borrow_mut().clear();
        probes.borrow_mut().clear();
        Ok(())
    }

    /// Um fluxo de captura ligado à saída de um aplicativo.
    fn capture_app(core: &pw::core::CoreRc, id: u32, target: &str, rings: Rings) -> Result<App> {
        let mut props = properties! {
            *pw::keys::MEDIA_TYPE => "Audio",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Music",
            *pw::keys::NODE_NAME => "carillon-som-da-tela",
            *pw::keys::APP_NAME => "Carillon (som da tela)",
        };
        props.insert("target.object", target);
        props.insert("node.dont-reconnect", "true");
        props.insert("node.passive", "true");
        let stream = pw::stream::StreamRc::new(core.clone(), "carillon-som-da-tela", props)?;
        rings.lock().unwrap().insert(id, VecDeque::new());
        let listener = stream
            .add_local_listener_with_user_data(())
            .process(move |stream, _| {
                let Some(mut buffer) = stream.dequeue_buffer() else { return };
                let datas = buffer.datas_mut();
                let Some(d) = datas.first_mut() else { return };
                let n = d.chunk().size() as usize / 4;
                let Some(bytes) = d.data() else { return };
                let mut r = rings.lock().unwrap();
                let Some(ring) = r.get_mut(&id) else { return };
                // estéreo → mono
                for fr in bytes[..n * 4].chunks_exact(8) {
                    let l = f32::from_le_bytes(fr[0..4].try_into().unwrap());
                    let rr = f32::from_le_bytes(fr[4..8].try_into().unwrap());
                    ring.push_back((l + rr) * 0.5);
                }
                let excess = ring.len().saturating_sub(MAX_RING);
                ring.drain(..excess);
            })
            .register()?;
        let mut info = spa::param::audio::AudioInfoRaw::new();
        info.set_format(spa::param::audio::AudioFormat::F32LE);
        info.set_rate(48_000);
        info.set_channels(2);
        let obj = pw::spa::pod::Object {
            type_: pw::spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
            id: pw::spa::param::ParamType::EnumFormat.as_raw(),
            properties: info.into(),
        };
        let values: Vec<u8> =
            pw::spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &pw::spa::pod::Value::Object(obj))
                .map_err(|e| anyhow!("{e:?}"))?
                .0
                .into_inner();
        let mut params = [spa::pod::Pod::from_bytes(&values).ok_or_else(|| anyhow!("pod"))?];
        stream.connect(
            spa::utils::Direction::Input,
            None,
            pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS | pw::stream::StreamFlags::RT_PROCESS,
            &mut params,
        )?;
        Ok(App { _stream: stream, _listener: listener })
    }
}

// ---------------------------------------------------------------- Windows

#[cfg(windows)]
mod imp {
    use std::{collections::VecDeque, thread};

    use anyhow::{Result, anyhow};
    use wasapi::{AudioClient, Direction, SampleType, StreamMode, WaveFormat, initialize_mta};

    use super::*;

    pub fn start(mut f: AudioFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) -> Result<()> {
        let (tx, rx) = std::sync::mpsc::channel::<Result<()>>();
        thread::Builder::new().name("carillon-som".into()).spawn(move || {
            let r = (|| -> Result<()> {
                let _ = initialize_mta().ok();
                let fmt = WaveFormat::new(32, 32, SampleType::Float, 48_000, 2, None);
                // tudo menos o Carillon (e o que ele abriu)
                let mut client = AudioClient::new_application_loopback_client(std::process::id(), false)
                    .map_err(|e| anyhow!("este Windows não permite capturar o som sem o do Carillon (precisa do Windows 10 2004 ou mais novo): {e}"))?;
                client
                    .initialize_client(&fmt, Direction::Capture, StreamMode::EventsShared { autoconvert: true, buffer_duration_hns: 0 }, None)
                    .map_err(|e| anyhow!("{e}"))?;
                let ev = client.set_get_eventhandle().map_err(|e| anyhow!("{e}"))?;
                let cap = client.get_audiocaptureclient().map_err(|e| anyhow!("{e}"))?;
                client.start_stream().map_err(|e| anyhow!("{e}"))?;
                let _ = tx.send(Ok(()));
                let mut q: VecDeque<u8> = VecDeque::new();
                let mut mono = Vec::with_capacity(4800);
                while !stop.load(Ordering::Relaxed) {
                    // sem som tocando não chegam eventos: só confere o "parar"
                    let _ = ev.wait_for_event(100);
                    while cap.get_next_packet_size().ok().flatten().unwrap_or(0) > 0 {
                        if cap.read_from_device_to_deque(&mut q).is_err() {
                            break;
                        }
                    }
                    mono.clear();
                    while q.len() >= 8 {
                        let b: Vec<u8> = q.drain(..8).collect();
                        let l = f32::from_le_bytes([b[0], b[1], b[2], b[3]]);
                        let r = f32::from_le_bytes([b[4], b[5], b[6], b[7]]);
                        mono.push((l + r) * 0.5);
                    }
                    if !mono.is_empty() {
                        f(&mono);
                    }
                }
                let _ = client.stop_stream();
                Ok(())
            })();
            if let Err(e) = r {
                let _ = tx.send(Err(e));
            }
            ended.store(true, Ordering::Relaxed);
        })?;
        rx.recv().map_err(|_| anyhow!("a captura de som parou antes de começar"))?
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::*;
    pub fn start(_: AudioFn, _: Arc<AtomicBool>, _: Arc<AtomicBool>) -> Result<()> {
        anyhow::bail!("não suportado neste sistema")
    }
}
