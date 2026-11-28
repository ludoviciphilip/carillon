//! Conversões de pixels: reduzir a captura (média de caixa, boa para texto) e miniaturas.

use crate::{Order, RawFrame, Thumb};

/// Tamanho de saída: cabe em `max_h` de altura (e no limite do H.264, 3840x2160),
/// mantendo a proporção, sempre par.
pub fn fit(w: usize, h: usize, max_h: usize) -> (usize, usize) {
    let mut scale = 1.0f64;
    if h > max_h {
        scale = max_h as f64 / h as f64;
    }
    let max_w = max_h * 16 / 9 * 4 / 3; // telas ultralargas: limita a largura também
    if (w as f64 * scale) as usize > max_w {
        scale = max_w as f64 / w as f64;
    }
    if w as f64 * scale > 3840.0 {
        scale = 3840.0 / w as f64;
    }
    if h as f64 * scale > 2160.0 {
        scale = scale.min(2160.0 / h as f64);
    }
    let even = |x: f64| ((x as usize).max(2)) & !1;
    (even(w as f64 * scale), even(h as f64 * scale))
}

/// Reduz (ou copia) para RGB 8 bits `dw x dh`, em paralelo por faixas de linhas.
pub fn downscale_rgb(f: &RawFrame<'_>, dw: usize, dh: usize, out: &mut Vec<u8>) {
    out.resize(dw * dh * 3, 0);
    let (ri, bi) = match f.order {
        Order::Bgra => (2, 0),
        Order::Rgba => (0, 2),
    };
    // metade dos núcleos (até 4): sobra CPU para a interface, o jogo e a voz
    let threads = (std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2) / 2).clamp(1, 4);
    let rows_per = dh.div_ceil(threads);
    std::thread::scope(|s| {
        for (ci, chunk) in out.chunks_mut(rows_per * dw * 3).enumerate() {
            s.spawn(move || {
                let y0 = ci * rows_per;
                for (ry, row) in chunk.chunks_mut(dw * 3).enumerate() {
                    let dy = y0 + ry;
                    let sy0 = dy * f.height / dh;
                    let sy1 = ((dy + 1) * f.height / dh).max(sy0 + 1).min(f.height);
                    for dx in 0..dw {
                        let sx0 = dx * f.width / dw;
                        let sx1 = ((dx + 1) * f.width / dw).max(sx0 + 1).min(f.width);
                        let (mut r, mut g, mut b, mut n) = (0u32, 0u32, 0u32, 0u32);
                        for sy in sy0..sy1 {
                            let line = &f.data[sy * f.stride..];
                            for sx in sx0..sx1 {
                                let p = &line[sx * 4..sx * 4 + 4];
                                r += p[ri] as u32;
                                g += p[1] as u32;
                                b += p[bi] as u32;
                                n += 1;
                            }
                        }
                        let o = &mut row[dx * 3..dx * 3 + 3];
                        o[0] = (r / n) as u8;
                        o[1] = (g / n) as u8;
                        o[2] = (b / n) as u8;
                    }
                }
            });
        }
    });
}

/// Miniatura RGBA com `tw` de largura (vizinho mais próximo).
pub fn thumb(rgb: &[u8], w: usize, h: usize, tw: usize) -> Thumb {
    let tw = tw.min(w).max(1);
    let th = (h * tw / w).max(1);
    let mut rgba = vec![255u8; tw * th * 4];
    for y in 0..th {
        let sy = y * h / th;
        for x in 0..tw {
            let sx = x * w / tw;
            let s = &rgb[(sy * w + sx) * 3..(sy * w + sx) * 3 + 3];
            rgba[(y * tw + x) * 4..(y * tw + x) * 4 + 3].copy_from_slice(s);
        }
    }
    Thumb { width: tw as u32, height: th as u32, rgba }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tamanhos() {
        assert_eq!(fit(3840, 2160, 1080), (1920, 1080));
        assert_eq!(fit(1920, 1080, 1080), (1920, 1080));
        assert_eq!(fit(1280, 720, 1080), (1280, 720));
        assert_eq!(fit(2560, 1440, 720), (1280, 720));
        assert_eq!(fit(1001, 601, 1080), (1000, 600));
        let (w, h) = fit(5120, 1440, 1080); // ultralarga
        assert!(w <= 2560 && h % 2 == 0 && w % 2 == 0, "{w}x{h}");
    }

    #[test]
    fn media_de_caixa() {
        // 4x2 BGRA → 2x1: média de cada bloco 2x2
        let mut d = vec![0u8; 4 * 2 * 4];
        for (i, p) in d.chunks_mut(4).enumerate() {
            let v = if i % 4 < 2 { 100 } else { 200 };
            p.copy_from_slice(&[v, 0, 50, 255]); // B G R A
        }
        let f = RawFrame { width: 4, height: 2, stride: 16, order: Order::Bgra, data: &d };
        let mut out = Vec::new();
        downscale_rgb(&f, 2, 1, &mut out);
        assert_eq!(out, vec![50, 0, 100, 50, 0, 200]);
    }
}
