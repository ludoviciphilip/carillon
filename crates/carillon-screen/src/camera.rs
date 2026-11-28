//! Câmera (webcam): V4L2 no Linux, Media Foundation no Windows (via nokhwa).
//! Entrega quadros RGBA para o mesmo caminho da tela (reduz → H.264).

use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
};

use anyhow::{Context, Result, anyhow};
use nokhwa::{
    Camera,
    pixel_format::RgbFormat,
    utils::{ApiBackend, CameraFormat, CameraIndex, FrameFormat, RequestedFormat, RequestedFormatType, Resolution},
};

use crate::{FrameFn, Order, RawFrame};

/// Câmera que não é um dispositivo do sistema (o celular pela rede local): recebe
/// quadros JPEG prontos.
#[derive(Default)]
pub struct VirtualCamera {
    frame: parking_lot::Mutex<Option<Vec<u8>>>,
    cv: parking_lot::Condvar,
    /// Alguém está usando (o celular só manda quadros se for verdade).
    pub wanted: AtomicBool,
}

impl VirtualCamera {
    pub fn push_jpeg(&self, jpeg: Vec<u8>) {
        *self.frame.lock() = Some(jpeg);
        self.cv.notify_one();
    }

    fn wait(&self, timeout: std::time::Duration) -> Option<Vec<u8>> {
        let mut f = self.frame.lock();
        if f.is_none() {
            self.cv.wait_for(&mut f, timeout);
        }
        f.take()
    }
}

static VIRTUAL: parking_lot::Mutex<Vec<(String, Arc<VirtualCamera>)>> = parking_lot::Mutex::new(Vec::new());

pub fn register_virtual(name: &str) -> Arc<VirtualCamera> {
    let mut l = VIRTUAL.lock();
    if let Some((_, c)) = l.iter().find(|(n, _)| n == name) {
        return c.clone();
    }
    let c = Arc::new(VirtualCamera::default());
    l.push((name.into(), c.clone()));
    c
}

pub fn unregister_virtual(name: &str) {
    VIRTUAL.lock().retain(|(n, _)| n != name);
}

fn virtual_cam(name: &str) -> Option<Arc<VirtualCamera>> {
    VIRTUAL.lock().iter().find(|(n, _)| n == name).map(|x| x.1.clone())
}

/// Nomes das câmeras ligadas (as virtuais no fim).
pub fn cameras() -> Vec<String> {
    // consultar o Media Foundation numa thread própria (a da interface é STA no Windows)
    let mut v: Vec<String> =
        thread::spawn(|| nokhwa::query(ApiBackend::Auto).map(|v| v.iter().map(|c| c.human_name()).collect()).unwrap_or_default())
            .join()
            .unwrap_or_default();
    v.extend(VIRTUAL.lock().iter().map(|x| x.0.clone()));
    v
}

fn capture_virtual(cam: Arc<VirtualCamera>, mut on_frame: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) -> Result<()> {
    cam.wanted.store(true, Ordering::Relaxed);
    thread::Builder::new().name("carillon-camera-virtual".into()).spawn(move || {
        let mut rgba = Vec::new();
        while !stop.load(Ordering::Relaxed) {
            let Some(jpeg) = cam.wait(std::time::Duration::from_millis(200)) else { continue };
            let mut dec = zune_jpeg::JpegDecoder::new(&jpeg[..]);
            let Ok(()) = dec.decode_headers() else { continue };
            let Some((w, h)) = dec.dimensions() else { continue };
            if to_rgba(FrameFormat::MJPEG, &jpeg, w, h, &mut rgba).is_ok() {
                on_frame(RawFrame { width: w, height: h, stride: w * 4, order: Order::Rgba, data: &rgba });
            }
        }
        cam.wanted.store(false, Ordering::Relaxed);
        ended.store(true, Ordering::Relaxed);
    })?;
    Ok(())
}

/// Abre a câmera `name` (None = a primeira) perto de `w`x`h` a `fps`.
pub fn capture(name: Option<String>, w: u32, h: u32, fps: u32, mut on_frame: FrameFn, stop: Arc<AtomicBool>, ended: Arc<AtomicBool>) -> Result<()> {
    if let Some(cam) = name.as_deref().and_then(virtual_cam) {
        return capture_virtual(cam, on_frame, stop, ended);
    }
    let (tx, rx) = std::sync::mpsc::channel::<Result<()>>();
    thread::Builder::new().name("carillon-camera".into()).spawn(move || {
        let open = || -> Result<Camera> {
            let list = nokhwa::query(ApiBackend::Auto).map_err(|e| anyhow!("{e}"))?;
            let info = match &name {
                Some(n) => list.iter().find(|c| &c.human_name() == n).or(list.first()),
                None => list.first(),
            }
            .context("nenhuma câmera encontrada")?;
            let idx: CameraIndex = info.index().clone();
            // MJPEG primeiro (toda webcam USB faz 720p30 assim); senão o que der
            let want = CameraFormat::new(Resolution::new(w, h), FrameFormat::MJPEG, fps);
            let mut cam = Camera::new(idx.clone(), RequestedFormat::new::<RgbFormat>(RequestedFormatType::Closest(want)))
                .or_else(|_| Camera::new(idx, RequestedFormat::new::<RgbFormat>(RequestedFormatType::AbsoluteHighestFrameRate)))
                .map_err(|e| anyhow!("não consegui abrir a câmera: {e}"))?;
            cam.open_stream().map_err(|e| anyhow!("a câmera não começou: {e}"))?;
            Ok(cam)
        };
        let mut cam = match open() {
            Ok(c) => {
                let _ = tx.send(Ok(()));
                c
            }
            Err(e) => {
                let _ = tx.send(Err(e));
                return;
            }
        };
        tracing::info!("câmera: {}", cam.camera_format());
        let mut rgba = Vec::new();
        let mut fails = 0;
        while !stop.load(Ordering::Relaxed) {
            let frame = match cam.frame() {
                Ok(f) => {
                    fails = 0;
                    f
                }
                Err(e) => {
                    fails += 1;
                    tracing::debug!("câmera: {e}");
                    if fails > 50 {
                        break; // desconectada
                    }
                    thread::sleep(std::time::Duration::from_millis(20));
                    continue;
                }
            };
            let res = frame.resolution();
            let (fw, fh) = (res.width() as usize, res.height() as usize);
            if to_rgba(frame.source_frame_format(), frame.buffer(), fw, fh, &mut rgba).is_ok() {
                on_frame(RawFrame { width: fw, height: fh, stride: fw * 4, order: Order::Rgba, data: &rgba });
            }
        }
        let _ = cam.stop_stream();
        ended.store(true, Ordering::Relaxed);
    })?;
    rx.recv().map_err(|_| anyhow!("a câmera parou antes de começar"))?
}

fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

fn yuv_px(y: i32, u: i32, v: i32, out: &mut [u8]) {
    // BT.601, faixa limitada
    let c = (y - 16) * 298;
    let (d, e) = (u - 128, v - 128);
    out[0] = clamp((c + 409 * e + 128) >> 8);
    out[1] = clamp((c - 100 * d - 208 * e + 128) >> 8);
    out[2] = clamp((c + 516 * d + 128) >> 8);
    out[3] = 255;
}

/// Converte o formato da câmera para RGBA.
pub(crate) fn to_rgba(fmt: FrameFormat, src: &[u8], w: usize, h: usize, out: &mut Vec<u8>) -> Result<()> {
    out.resize(w * h * 4, 0);
    match fmt {
        FrameFormat::MJPEG => {
            let opts = zune_jpeg::zune_core::options::DecoderOptions::default()
                .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGBA);
            let mut dec = zune_jpeg::JpegDecoder::new_with_options(src, opts);
            let px = dec.decode().map_err(|e| anyhow!("jpeg: {e:?}"))?;
            if px.len() != out.len() {
                return Err(anyhow!("jpeg com tamanho inesperado"));
            }
            out.copy_from_slice(&px);
        }
        FrameFormat::YUYV => {
            if src.len() < w * h * 2 {
                return Err(anyhow!("quadro YUYV curto"));
            }
            for (i, q) in src[..w * h * 2].chunks_exact(4).enumerate() {
                let (y0, u, y1, v) = (q[0] as i32, q[1] as i32, q[2] as i32, q[3] as i32);
                yuv_px(y0, u, v, &mut out[i * 8..i * 8 + 4]);
                yuv_px(y1, u, v, &mut out[i * 8 + 4..i * 8 + 8]);
            }
        }
        FrameFormat::NV12 => {
            if src.len() < w * h * 3 / 2 {
                return Err(anyhow!("quadro NV12 curto"));
            }
            let (yp, uv) = src.split_at(w * h);
            for y in 0..h {
                for x in 0..w {
                    let c = (y / 2) * w + (x & !1);
                    yuv_px(yp[y * w + x] as i32, uv[c] as i32, uv[c + 1] as i32, &mut out[(y * w + x) * 4..(y * w + x) * 4 + 4]);
                }
            }
        }
        FrameFormat::RAWRGB | FrameFormat::RAWBGR => {
            if src.len() < w * h * 3 {
                return Err(anyhow!("quadro RGB curto"));
            }
            let bgr = matches!(fmt, FrameFormat::RAWBGR);
            for (i, p) in src[..w * h * 3].chunks_exact(3).enumerate() {
                let o = &mut out[i * 4..i * 4 + 4];
                if bgr {
                    o.copy_from_slice(&[p[2], p[1], p[0], 255]);
                } else {
                    o.copy_from_slice(&[p[0], p[1], p[2], 255]);
                }
            }
        }
        FrameFormat::GRAY => {
            for (i, &g) in src.iter().take(w * h).enumerate() {
                out[i * 4..i * 4 + 4].copy_from_slice(&[g, g, g, 255]);
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yuyv_e_mjpeg() {
        // YUYV: branco e preto
        let src = [235u8, 128, 16, 128];
        let mut out = Vec::new();
        to_rgba(FrameFormat::YUYV, &src, 2, 1, &mut out).unwrap();
        assert!(out[0] > 250 && out[4] < 5, "{out:?}");
        // MJPEG de verdade (gerado pelo crate image)
        let mut img = image::RgbImage::new(64, 48);
        for (x, _, p) in img.enumerate_pixels_mut() {
            *p = image::Rgb([if x < 32 { 250 } else { 10 }, 80, 40]);
        }
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 90).encode_image(&img).unwrap();
        to_rgba(FrameFormat::MJPEG, &jpg, 64, 48, &mut out).unwrap();
        assert!(out[0] > 200 && out[(10 * 64 + 50) * 4] < 60, "esquerda clara, direita escura");
    }
}
