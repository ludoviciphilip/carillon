//! Miniaturas das imagens do chat.
//!
//! O iced guarda a imagem inteira na memória (e na placa de vídeo) mesmo quando ela aparece
//! pequena: uma foto de celular de 12 MP vira ~48 MB. No chat ela aparece com no máximo
//! 420×320, então geramos uma vez uma cópia de até 840×640 (o dobro, para telas com escala)
//! em `<dados>/miniaturas` e é ela que vai para a tela. Clicar abre o original.

use std::{
    hash::{Hash, Hasher},
    path::{Path, PathBuf},
};

pub const MAX_W: u32 = 840;
pub const MAX_H: u32 = 640;

/// A imagem é grande o bastante para valer uma miniatura?
pub fn needed(w: u32, h: u32) -> bool {
    w > MAX_W || h > MAX_H
}

/// Onde fica a miniatura (muda se o arquivo mudar).
pub fn path_for(data_dir: &Path, src: &Path) -> PathBuf {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    src.hash(&mut h);
    if let Ok(m) = std::fs::metadata(src) {
        m.len().hash(&mut h);
        m.modified().ok().hash(&mut h);
    }
    data_dir.join("miniaturas").join(format!("{:016x}.jpg", h.finish()))
}

/// Gera a miniatura (JPEG; transparência vira o fundo do chat).
pub fn make(src: &Path, dst: &Path) -> anyhow::Result<()> {
    let img = image::open(src)?;
    let t = img.thumbnail(MAX_W, MAX_H);
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = dst.with_extension("tmp");
    let rgba = t.to_rgba8();
    let bg = [0x18u16, 0x15, 0x1c];
    let rgb = image::RgbImage::from_fn(rgba.width(), rgba.height(), |x, y| {
        let p = rgba.get_pixel(x, y).0;
        let a = p[3] as u16;
        image::Rgb(std::array::from_fn(|i| ((p[i] as u16 * a + bg[i] * (255 - a)) / 255) as u8))
    });
    let mut f = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, 85).encode_image(&rgb)?;
    drop(f);
    std::fs::rename(tmp, dst)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn foto_grande_vira_miniatura() {
        let dir = std::env::temp_dir().join(format!("carillon-mini-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let src = dir.join("foto.png");
        // (salva como PNG, a miniatura sai em JPEG)
        image::RgbImage::from_fn(4000, 3000, |x, y| image::Rgb([(x / 16) as u8, (y / 12) as u8, 90])).save(&src).unwrap();
        assert!(needed(4000, 3000) && !needed(800, 600));
        let dst = path_for(&dir, &src);
        make(&src, &dst).unwrap();
        let (w, h) = image::image_dimensions(&dst).unwrap();
        assert!(w <= MAX_W && h <= MAX_H && w == 840, "{w}x{h}");
        let _ = std::fs::remove_dir_all(dir);
    }
}
