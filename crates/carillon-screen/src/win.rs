//! Windows: Windows.Graphics.Capture com o seletor do próprio sistema.
//!
//! Se o Windows não entregar NENHUMA imagem pelo Graphics Capture (já aconteceu em PCs
//! específicos), e o item escolhido for uma tela inteira, cai para a Duplicação de Área de
//! Trabalho (DXGI), que é o método antigo e independente.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Result, anyhow};
use parking_lot::Mutex;
use windows_capture::{
    capture::{Context, GraphicsCaptureApiHandler},
    dxgi_duplication_api::{DxgiDuplicationApi, DxgiDuplicationFormat, Error as DxgiError},
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    graphics_capture_picker::{self, GraphicsCapturePicker},
    monitor::Monitor,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings,
        SecondaryWindowSettings, Settings,
    },
};

use crate::{FrameFn, Order, RawFrame};

/// Aviso para a interface (lido com `take_note`).
static NOTE: Mutex<Option<String>> = Mutex::new(None);

pub fn take_note() -> Option<String> {
    NOTE.lock().take()
}

/// O item escolhido vai para a thread da captura. O `GraphicsCaptureItem` é ágil (pode
/// trocar de thread); a janela oculta do seletor que vem junto só é destruída no fim.
struct SendItem(graphics_capture_picker::PickedGraphicsCaptureItem);

// SAFETY: o item WinRT é ágil; o HWND auxiliar não é usado fora do Drop.
unsafe impl Send for SendItem {}

impl TryInto<windows_capture::settings::GraphicsCaptureItemType> for SendItem {
    type Error = windows::core::Error;

    fn try_into(self) -> Result<windows_capture::settings::GraphicsCaptureItemType, Self::Error> {
        self.0.try_into()
    }
}

type Shared = Arc<Mutex<FrameFn>>;
type Flags = (Shared, Arc<AtomicBool>, Arc<AtomicBool>, u32, Arc<AtomicU64>);

/// Entrega um quadro BGRA (com ou sem preenchimento no fim das linhas).
fn deliver(on_frame: &Shared, w: usize, h: usize, stride: usize, data: &[u8], packed: &mut Vec<u8>) {
    if w == 0 || h == 0 {
        return;
    }
    let (data, stride): (&[u8], usize) = if data.len() >= stride * (h - 1) + w * 4 {
        (data, stride)
    } else if data.len() >= w * h * 4 {
        (data, w * 4)
    } else {
        tracing::warn!("tela: quadro curto ({} bytes para {w}x{h})", data.len());
        let _ = packed;
        return;
    };
    (on_frame.lock())(RawFrame { width: w, height: h, stride, order: Order::Bgra, data });
}

struct Handler {
    on_frame: Shared,
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    arrived: Arc<AtomicU64>,
    packed: Vec<u8>,
    interval: Duration,
    last: Option<Instant>,
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Flags;
    type Error = anyhow::Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let (on_frame, stop, ended, fps, arrived) = ctx.flags;
        let interval = Duration::from_micros(1_000_000 / fps.max(1) as u64);
        Ok(Handler { on_frame, stop, ended, arrived, packed: Vec::new(), interval, last: None })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, control: InternalCaptureControl) -> Result<(), Self::Error> {
        if self.stop.load(Ordering::Relaxed) {
            control.stop();
            return Ok(());
        }
        let n = self.arrived.fetch_add(1, Ordering::Relaxed);
        // o Windows entrega quadros na taxa do monitor (144 Hz...): copiar cada um da
        // placa de vídeo trava o PC. Só copia no ritmo que vamos transmitir.
        if self.last.is_some_and(|t| t.elapsed() + Duration::from_millis(2) < self.interval) {
            return Ok(());
        }
        self.last = Some(Instant::now());
        let fmt = frame.color_format();
        let mut buf = match frame.buffer() {
            Ok(b) => b,
            Err(e) => {
                tracing::warn!("tela: não deu para ler o quadro {n} da placa de vídeo: {e:?}");
                return Err(anyhow!("ler o quadro: {e:?}"));
            }
        };
        let (w, h) = (buf.width() as usize, buf.height() as usize);
        let stride = buf.row_pitch() as usize;
        if n == 0 {
            tracing::info!("tela: primeiro quadro {w}x{h}, linha {stride} bytes, formato {:?}", fmt);
        }
        let data = buf.as_raw_buffer();
        if data.len() >= stride * (h.max(1) - 1) + w * 4 {
            deliver(&self.on_frame, w, h, stride, data, &mut self.packed);
        } else {
            let packed = buf.as_nopadding_buffer(&mut Vec::new()).to_vec();
            deliver(&self.on_frame, w, h, w * 4, &packed, &mut self.packed);
        }
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        tracing::info!("tela: o item capturado foi fechado");
        self.ended.store(true, Ordering::Relaxed);
        Ok(())
    }
}

/// Tela inteira com o mesmo tamanho do item escolhido (para o plano B).
fn monitor_like(size: (i32, i32)) -> Option<Monitor> {
    let mons = Monitor::enumerate().ok()?;
    for m in &mons {
        tracing::info!(
            "tela: monitor {} {:?} {}x{}",
            m.index().unwrap_or(0),
            m.name().unwrap_or_default(),
            m.width().unwrap_or(0),
            m.height().unwrap_or(0)
        );
    }
    mons.into_iter().find(|m| (m.width().unwrap_or(0) as i32, m.height().unwrap_or(0) as i32) == size)
}

/// Plano B: Duplicação de Área de Trabalho (DXGI) de um monitor.
fn dxgi_loop(mon: Monitor, on_frame: &Shared, fps: u32, stop: &AtomicBool) -> Result<()> {
    let formats = [DxgiDuplicationFormat::Bgra8];
    let mut d = DxgiDuplicationApi::new_options(mon, &formats).map_err(|e| anyhow!("duplicação da tela: {e:?}"))?;
    let interval = Duration::from_micros(1_000_000 / fps.max(1) as u64);
    let mut last: Option<Instant> = None;
    let mut packed = Vec::new();
    let mut count = 0u64;
    while !stop.load(Ordering::Relaxed) {
        let mut lost = false;
        match d.acquire_next_frame(100) {
            Ok(mut f) => {
                if last.is_some_and(|t| t.elapsed() + Duration::from_millis(2) < interval) {
                    continue;
                }
                last = Some(Instant::now());
                let mut buf = f.buffer().map_err(|e| anyhow!("duplicação: ler quadro: {e:?}"))?;
                let (w, h, stride) = (buf.width() as usize, buf.height() as usize, buf.row_pitch() as usize);
                if count == 0 {
                    tracing::info!("tela (duplicação): primeiro quadro {w}x{h}, linha {stride}, {:?}", buf.format());
                }
                count += 1;
                let data = buf.as_raw_buffer();
                deliver(on_frame, w, h, stride, data, &mut packed);
            }
            Err(DxgiError::Timeout) => {}
            Err(DxgiError::AccessLost) => lost = true,
            Err(e) => return Err(anyhow!("duplicação: {e:?}")),
        }
        if lost {
            // troca de resolução, tela de UAC, jogo em tela cheia...: recria
            tracing::info!("tela (duplicação): acesso perdido, recriando");
            thread::sleep(Duration::from_millis(200));
            d = d.recreate_options(&formats).map_err(|e| anyhow!("duplicação (recriar): {e:?}"))?;
        }
    }
    Ok(())
}

pub fn capture(fps: u32, on_frame: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) -> Result<()> {
    let (tx, rx) = std::sync::mpsc::channel::<Result<()>>();
    thread::Builder::new().name("carillon-captura".into()).spawn(move || {
        let item = match GraphicsCapturePicker::pick_item() {
            Ok(Some(i)) => i,
            Ok(None) | Err(graphics_capture_picker::Error::Canceled) => {
                let _ = tx.send(Err(anyhow!("cancelado")));
                return;
            }
            Err(e) => {
                tracing::warn!("tela: seletor: {e:?}");
                let _ = tx.send(Err(anyhow!("seletor de tela: {e:?}")));
                return;
            }
        };
        let size = item.size().unwrap_or((0, 0));
        tracing::info!("tela: escolhido item de {}x{}", size.0, size.1);
        let on_frame: Shared = Arc::new(Mutex::new(on_frame));
        let arrived = Arc::new(AtomicU64::new(0));
        let flags: Flags = (on_frame.clone(), stop.clone(), ended.clone(), fps, arrived.clone());
        let settings = Settings::new(
            SendItem(item),
            CursorCaptureSettings::Default,
            DrawBorderSettings::Default,
            SecondaryWindowSettings::Default,
            // Custom(..) e WithCursor falham em Windows 10 antigos: o filtro de ritmo é nosso
            MinimumUpdateIntervalSettings::Default,
            DirtyRegionSettings::Default,
            ColorFormat::Bgra8,
            flags,
        );
        let started = Instant::now();
        match Handler::start_free_threaded(settings) {
            Ok(control) => {
                let _ = tx.send(Ok(()));
                let mut fallback = None;
                let mut warned = false;
                // tela parada não gera quadros: o pedido de parar não pode depender deles
                while !stop.load(Ordering::Relaxed) && !control.is_finished() {
                    thread::sleep(Duration::from_millis(100));
                    if !warned && arrived.load(Ordering::Relaxed) == 0 && started.elapsed() > Duration::from_secs(3) {
                        warned = true;
                        tracing::warn!("tela: o Graphics Capture não mandou nenhum quadro em 3 s");
                        match monitor_like(size) {
                            Some(m) => {
                                fallback = Some(m);
                                break;
                            }
                            None => {
                                *NOTE.lock() = Some(
                                    "O Windows ainda não mandou nenhuma imagem do que você escolheu. Se for uma janela minimizada, abra-a; ou pare e escolha a tela inteira.".into(),
                                );
                            }
                        }
                    }
                }
                let finished = control.is_finished();
                match control.stop() {
                    Ok(()) => {}
                    Err(e) => tracing::warn!("tela: a captura terminou com erro: {e:?}"),
                }
                if finished && !stop.load(Ordering::Relaxed) {
                    tracing::warn!("tela: a captura parou sozinha");
                }
                if let Some(m) = fallback
                    && !stop.load(Ordering::Relaxed)
                {
                    tracing::info!("tela: usando a duplicação de área de trabalho (plano B)");
                    *NOTE.lock() = Some("O Windows não mandou imagem pelo método normal; transmitindo pela duplicação de tela (método antigo).".into());
                    if let Err(e) = dxgi_loop(m, &on_frame, fps, &stop) {
                        tracing::warn!("tela: {e:#}");
                        *NOTE.lock() = Some(format!("O Windows não deixou capturar a tela: {e:#}"));
                    }
                }
            }
            Err(e) => {
                tracing::warn!("tela: não deu para começar: {e:?}");
                let _ = tx.send(Err(anyhow!("captura de tela: {e:?}")));
            }
        }
        ended.store(true, Ordering::Relaxed);
    })?;
    rx.recv().map_err(|_| anyhow!("a captura parou antes de começar"))?
}
