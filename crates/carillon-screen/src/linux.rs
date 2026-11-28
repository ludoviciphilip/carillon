//! Linux: portal xdg ScreenCast (o sistema mostra o seletor de tela/janela) + PipeWire.

use std::{
    os::fd::OwnedFd,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use anyhow::{Context, Result, anyhow};
use ashpd::desktop::{
    PersistMode,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use pipewire as pw;
use pw::{properties::properties, spa};

use crate::{FrameFn, Order, RawFrame};

/// O ashpd guarda UMA conexão D-Bus global, cujas tarefas rodam no runtime tokio em que
/// ela nasceu. Se esse runtime morre (era um por captura), toda chamada seguinte ao portal
/// fica esperando para sempre: a segunda vez que se compartilha a tela "não abre nada".
/// Por isso o portal sempre roda neste runtime, que vive enquanto o app viver.
fn portal_rt() -> &'static tokio::runtime::Runtime {
    static RT: std::sync::OnceLock<tokio::runtime::Runtime> = std::sync::OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .thread_name("carillon-portal")
            .enable_all()
            .build()
            .expect("runtime do portal")
    })
}

/// Roda algo do portal no runtime fixo (de qualquer thread, com ou sem tokio).
pub fn on_portal<F: std::future::Future + Send + 'static>(f: F) -> F::Output
where
    F::Output: Send + 'static,
{
    let (tx, rx) = std::sync::mpsc::channel();
    portal_rt().spawn(async move {
        let _ = tx.send(f.await);
    });
    rx.recv().expect("runtime do portal parou")
}

async fn portal() -> Result<(OwnedFd, u32, ashpd::desktop::Session<Screencast>)> {
    let proxy = Screencast::new().await.context("o portal de captura de tela não respondeu (xdg-desktop-portal)")?;
    let session = proxy.create_session(Default::default()).await?;
    proxy
        .select_sources(
            &session,
            SelectSourcesOptions::default()
                .set_cursor_mode(CursorMode::EMBEDDED)
                .set_sources(SourceType::MONITOR | SourceType::WINDOW)
                .set_multiple(false)
                .set_persist_mode(PersistMode::DoNot),
        )
        .await?;
    let streams = match proxy.start(&session, None, Default::default()).await?.response() {
        Ok(s) => s,
        Err(ashpd::Error::Response(ashpd::desktop::ResponseError::Cancelled)) => return Err(anyhow!("cancelado")),
        Err(e) => return Err(e.into()),
    };
    let node = streams.streams().first().context("nenhuma tela escolhida")?.pipe_wire_node_id();
    let fd = proxy.open_pipe_wire_remote(&session, Default::default()).await?;
    Ok((fd, node, session))
}

/// Só abre e fecha uma sessão do portal (sem seletor): teste de regressão.
pub async fn portal_probe() -> Result<()> {
    let proxy = Screencast::new().await.context("portal")?;
    let session = proxy.create_session(Default::default()).await?;
    session.close().await?;
    Ok(())
}

pub fn capture(fps: u32, on_frame: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) -> Result<()> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<()>>();
    thread::Builder::new().name("carillon-captura".into()).spawn(move || {
        let (fd, node, session) = match on_portal(portal()) {
            Ok(x) => x,
            Err(e) => {
                let _ = tx.send(Err(e));
                return;
            }
        };
        let _ = tx.send(Ok(()));
        if let Err(e) = run_pipewire(fd, node, fps, on_frame, stop, ended.clone()) {
            tracing::warn!("captura PipeWire: {e:#}");
        }
        ended.store(true, Ordering::Relaxed);
        let _ = on_portal(async move { session.close().await });
    })?;
    rx.recv().map_err(|_| anyhow!("a captura parou antes de começar"))?
}

struct Ud {
    info: spa::param::video::VideoInfoRaw,
    on_frame: FrameFn,
    ended: Arc<AtomicBool>,
}

fn run_pipewire(fd: OwnedFd, node: u32, fps: u32, on_frame: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) -> Result<()> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_fd_rc(fd, None)?;
    let stream = pw::stream::StreamBox::new(
        &core,
        "carillon-tela",
        properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;
    let ud = Ud { info: Default::default(), on_frame, ended: ended.clone() };
    let _listener = stream
        .add_local_listener_with_user_data(ud)
        .state_changed(|_, ud, _, new| {
            tracing::debug!("PipeWire: {new:?}");
            if matches!(new, pw::stream::StreamState::Error(_) | pw::stream::StreamState::Unconnected) {
                ud.ended.store(true, Ordering::Relaxed);
            }
        })
        .param_changed(|_, ud, id, param| {
            let Some(param) = param else { return };
            if id != pw::spa::param::ParamType::Format.as_raw() {
                return;
            }
            if ud.info.parse(param).is_ok() {
                tracing::info!("tela: {:?} {}x{}", ud.info.format(), ud.info.size().width, ud.info.size().height);
            }
        })
        .process(|stream, ud| {
            let Some(mut buffer) = stream.dequeue_buffer() else { return };
            let datas = buffer.datas_mut();
            let Some(d) = datas.first_mut() else { return };
            let (w, h) = (ud.info.size().width as usize, ud.info.size().height as usize);
            let order = match ud.info.format() {
                spa::param::video::VideoFormat::RGBx | spa::param::video::VideoFormat::RGBA => Order::Rgba,
                _ => Order::Bgra,
            };
            let chunk = d.chunk();
            let (off, size, stride) = (chunk.offset() as usize, chunk.size() as usize, chunk.stride());
            let stride = if stride > 0 { stride as usize } else { w * 4 };
            if w == 0 || h == 0 || size < stride * (h - 1) + w * 4 {
                return; // quadro vazio (só cursor) ou incompleto
            }
            let Some(bytes) = d.data() else { return };
            if bytes.len() < off + size {
                return;
            }
            (ud.on_frame)(RawFrame { width: w, height: h, stride, order, data: &bytes[off..off + size] });
        })
        .register()?;

    use pw::spa::param::video::VideoFormat as F;
    let obj = pw::spa::pod::object!(
        pw::spa::utils::SpaTypes::ObjectParamFormat,
        pw::spa::param::ParamType::EnumFormat,
        pw::spa::pod::property!(pw::spa::param::format::FormatProperties::MediaType, Id, pw::spa::param::format::MediaType::Video),
        pw::spa::pod::property!(pw::spa::param::format::FormatProperties::MediaSubtype, Id, pw::spa::param::format::MediaSubtype::Raw),
        pw::spa::pod::property!(pw::spa::param::format::FormatProperties::VideoFormat, Choice, Enum, Id, F::BGRx, F::BGRx, F::BGRA, F::RGBx, F::RGBA),
        pw::spa::pod::property!(
            pw::spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            pw::spa::utils::Rectangle { width: 1920, height: 1080 },
            pw::spa::utils::Rectangle { width: 1, height: 1 },
            pw::spa::utils::Rectangle { width: 8192, height: 8192 }
        ),
        pw::spa::pod::property!(
            pw::spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            pw::spa::utils::Fraction { num: fps, denom: 1 },
            pw::spa::utils::Fraction { num: 0, denom: 1 },
            pw::spa::utils::Fraction { num: fps.max(1), denom: 1 }
        ),
    );
    let values: Vec<u8> =
        pw::spa::pod::serialize::PodSerializer::serialize(std::io::Cursor::new(Vec::new()), &pw::spa::pod::Value::Object(obj))
            .map_err(|e| anyhow!("{e:?}"))?
            .0
            .into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&values).context("pod")?];
    stream.connect(
        spa::utils::Direction::Input,
        Some(node),
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;

    let ml = mainloop.clone();
    let timer = mainloop.loop_().add_timer(move |_| {
        if stop.load(Ordering::Relaxed) || ended.load(Ordering::Relaxed) {
            ml.quit();
        }
    });
    timer.update_timer(Some(Duration::from_millis(100)), Some(Duration::from_millis(100))).into_result()?;
    mainloop.run();
    let _ = stream.disconnect();
    Ok(())
}
