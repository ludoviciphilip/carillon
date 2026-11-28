//! Windows: Windows.Graphics.Capture com o seletor do próprio sistema.

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use anyhow::{Result, anyhow};
use windows_capture::{
    capture::{Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    graphics_capture_picker::{self, GraphicsCapturePicker},
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings, MinimumUpdateIntervalSettings,
        SecondaryWindowSettings, Settings,
    },
};

use crate::{FrameFn, Order, RawFrame};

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

type Flags = (Arc<parking_lot::Mutex<FrameFn>>, Arc<AtomicBool>, Arc<AtomicBool>, u32);

struct Handler {
    on_frame: Arc<parking_lot::Mutex<FrameFn>>,
    stop: Arc<AtomicBool>,
    ended: Arc<AtomicBool>,
    packed: Vec<u8>,
    interval: std::time::Duration,
    last: Option<std::time::Instant>,
}

impl GraphicsCaptureApiHandler for Handler {
    type Flags = Flags;
    type Error = anyhow::Error;

    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        let (on_frame, stop, ended, fps) = ctx.flags;
        let interval = std::time::Duration::from_micros(1_000_000 / fps.max(1) as u64);
        Ok(Handler { on_frame, stop, ended, packed: Vec::new(), interval, last: None })
    }

    fn on_frame_arrived(&mut self, frame: &mut Frame, control: InternalCaptureControl) -> Result<(), Self::Error> {
        if self.stop.load(Ordering::Relaxed) {
            control.stop();
            return Ok(());
        }
        // o Windows entrega quadros na taxa do monitor (144 Hz...): copiar cada um da
        // placa de vídeo trava o PC. Só copia no ritmo que vamos transmitir.
        if self.last.is_some_and(|t| t.elapsed() + std::time::Duration::from_millis(2) < self.interval) {
            return Ok(());
        }
        self.last = Some(std::time::Instant::now());
        let mut buf = frame.buffer().map_err(|e| anyhow!("{e:?}"))?;
        let (w, h) = (buf.width() as usize, buf.height() as usize);
        let stride = buf.row_pitch() as usize;
        let data = buf.as_raw_buffer();
        let data: &[u8] = if data.len() >= stride * (h - 1) + w * 4 {
            data
        } else {
            self.packed = buf.as_nopadding_buffer(&mut Vec::new()).to_vec();
            &self.packed
        };
        let stride = if data.len() == w * h * 4 { w * 4 } else { stride };
        (self.on_frame.lock())(RawFrame { width: w, height: h, stride, order: Order::Bgra, data });
        Ok(())
    }

    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.ended.store(true, Ordering::Relaxed);
        Ok(())
    }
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
                let _ = tx.send(Err(anyhow!("seletor de tela: {e:?}")));
                return;
            }
        };
        let flags: Flags = (Arc::new(parking_lot::Mutex::new(on_frame)), stop.clone(), ended.clone(), fps);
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
        match Handler::start_free_threaded(settings) {
            Ok(control) => {
                let _ = tx.send(Ok(()));
                // tela parada não gera quadros: o pedido de parar não pode depender deles
                while !stop.load(Ordering::Relaxed) && !control.is_finished() {
                    thread::sleep(std::time::Duration::from_millis(100));
                }
                if let Err(e) = control.stop() {
                    tracing::debug!("parar captura: {e:?}");
                }
            }
            Err(e) => {
                let _ = tx.send(Err(anyhow!("captura de tela: {e:?}")));
            }
        }
        ended.store(true, Ordering::Relaxed);
    })?;
    rx.recv().map_err(|_| anyhow!("a captura parou antes de começar"))?
}
