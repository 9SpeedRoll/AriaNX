//! Regenerate the probe icon. The client uses resources/img/moonlight_icon.jpg directly.
use image::{codecs::jpeg::JpegEncoder, Rgb, RgbImage};
use std::{fs, path::Path};

type Color = [f32; 3];

fn mix(a: Color, b: Color, t: f32) -> Color {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t.clamp(0., 1.))
}

fn line(x: f32, y: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let t = (((x - a.0) * dx + (y - a.1) * dy) / (dx * dx + dy * dy)).clamp(0., 1.);
    (x - a.0 - t * dx).hypot(y - a.1 - t * dy)
}

fn pixel(x: f32, y: f32) -> Color {
    let radius = (x - 124.).hypot(y - 128.);
    let base = mix(
        [12., 14., 36.],
        [49., 55., 113.],
        1. - (x - 75.).hypot(y - 60.) / 210.,
    );
    let ice = mix([233., 255., 255.], [74., 169., 249.], (y - 45.) / 157.);
    let accent = [51., 242., 202.];
    // A crescent, with the opening angled toward the top right.
    if radius < 90. && (x - 155.).hypot(y - 105.) > 82. {
        return ice;
    }
    for (cx, cy, size) in [(177., 56., 17.), (212., 79., 7.), (137., 75., 5.)] {
        if ((x - cx).abs() / size).sqrt() + ((y - cy).abs() / size).sqrt() < 1. {
            return ice;
        }
    }
    let waveform = [
        (96., 136.),
        (121., 136.),
        (137., 100.),
        (159., 166.),
        (177., 123.),
        (185., 136.),
        (210., 136.),
    ];
    if waveform.windows(2).any(|s| line(x, y, s[0], s[1]) < 6.) {
        return accent;
    }
    base
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let out = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../switch/assets");
    fs::create_dir_all(&out)?;
    let image = RgbImage::from_fn(256, 256, |x, y| {
        let mut sum = [0.; 3];
        for i in 0..16 {
            let px = x as f32 + ((i % 4) as f32 + 0.5) / 4.;
            let py = y as f32 + ((i / 4) as f32 + 0.5) / 4.;
            for (s, c) in sum.iter_mut().zip(pixel(px, py)) {
                *s += c;
            }
        }
        Rgb(sum.map(|s| (s / 16.).round() as u8))
    });
    let mut bytes = Vec::new();
    JpegEncoder::new_with_quality(&mut bytes, 96).encode_image(&image)?;
    fs::write(out.join("arianx-rust-probe.jpg"), bytes)?;
    Ok(())
}
