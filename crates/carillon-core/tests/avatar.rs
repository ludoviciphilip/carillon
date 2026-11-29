//! Foto de perfil em GIF continua animada e cabe no limite.
use carillon_core::{MAX_AVATAR, make_avatar};
use image::{AnimationDecoder, Frame, codecs::gif::{GifDecoder, GifEncoder}};

#[test]
fn foto_gif_continua_animada() {
    let dir = std::env::temp_dir().join(format!("carillon-av-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let p = dir.join("a.gif");
    {
        let f = std::fs::File::create(&p).unwrap();
        let mut enc = GifEncoder::new(f);
        for i in 0..40u32 {
            // ruído: comprime mal, força o ajuste de tamanho
            let img = image::RgbaImage::from_fn(400, 300, |x, y| {
                let n = (x.wrapping_mul(2654435761) ^ y.wrapping_mul(40503) ^ i.wrapping_mul(97)) as u8;
                image::Rgba([n, (x + i * 10) as u8, y as u8, 255])
            });
            enc.encode_frame(Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(60, 1))).unwrap();
        }
    }
    let b = make_avatar(&p).unwrap();
    assert!(b.starts_with(b"GIF8") && b.len() <= MAX_AVATAR, "{} bytes", b.len());
    let n = GifDecoder::new(std::io::Cursor::new(&b)).unwrap().into_frames().count();
    assert!(n >= 10, "quadros: {n}");
    let img = image::load_from_memory(&b).unwrap();
    assert!(img.width() <= 128 && img.width() == img.height());
    // PNG continua PNG
    let png = dir.join("b.png");
    image::RgbaImage::from_pixel(300, 200, image::Rgba([10, 20, 30, 255])).save(&png).unwrap();
    assert!(make_avatar(&png).unwrap().starts_with(b"\x89PNG"));
    let _ = std::fs::remove_dir_all(dir);
}
