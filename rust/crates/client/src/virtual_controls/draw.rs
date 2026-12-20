//! Gameplay controls use local panel coordinates even on a rotated stream.
//! Paint once per activation. The rest of the frame stays fully transparent.
use artemis_display::{Frame, Mode};
use artemis_input::{Binding, TouchControl, TouchProfile};

pub(super) fn render(profile: &TouchProfile) -> Frame {
    let mut frame = Frame::new(Mode::Handheld);
    frame.rgba_mut().fill(0);
    let mut controls: Vec<_> = profile.landscape.iter().collect();
    // Preserve order for ties, as in TouchProfile::hit.
    controls.sort_by_key(|c| c.z);
    for control in controls {
        paint(&mut frame, control);
    }
    frame
}

fn paint(frame: &mut Frame, control: &TouchControl) {
    use Binding::*;
    let (width, height) = frame.mode().dimensions();
    let [x, y, w, h] = control.rect;
    let left = (x * width as f32).ceil() as usize;
    let top = (y * height as f32).ceil() as usize;
    let right = ((x + w) * width as f32).ceil() as usize;
    let bottom = ((y + h) * height as f32).ceil() as usize;
    let (w, h) = (right - left, bottom - top);
    let alpha = (control.opacity * 255.).round() as u8;
    let accent = match control.binding {
        A => [116, 246, 179, alpha],
        B => [255, 139, 135, alpha],
        X => [124, 192, 255, alpha],
        Y => [255, 216, 103, alpha],
        _ => [230, 249, 255, alpha],
    };
    let fill = [9, 21, 36, alpha];
    let stick = matches!(control.binding, LeftStick | RightStick);
    let radius = match control.binding {
        A | B | X | Y | LeftStick | RightStick => w.min(h) / 2,
        _ => 14.min(w.min(h) / 2),
    };
    let pixels = frame.rgba_mut();
    for row in 0..h {
        for col in 0..w {
            let dx = col.abs_diff(w / 2);
            let dy = row.abs_diff(h / 2);
            let dist = |x: usize, y: usize| x * x + y * y;
            let corner = dist(
                dx.saturating_sub(w / 2 - radius),
                dy.saturating_sub(h / 2 - radius),
            );
            if corner > radius * radius {
                continue;
            }
            let mut color = if corner >= (radius - 2).pow(2) {
                accent
            } else {
                fill
            };
            if stick {
                let inner = radius / 2;
                if (inner.pow(2)..=(inner + 2).pow(2)).contains(&dist(dx, dy)) {
                    color = accent;
                }
            } else if control.binding == Dpad {
                // Cross with a neutral center and four outward-facing arrows.
                let (long, short) = (dx.max(dy), dx.min(dy));
                let tip = w.min(h) * 2 / 5;
                if short > w.min(h) / 6 {
                    color = [9, 21, 36, alpha / 2];
                } else if long + short <= tip && long + 19 >= tip {
                    color = accent;
                }
            }
            let index = ((top + row) * width + left + col) * 4;
            pixels[index..index + 4].copy_from_slice(&color);
        }
    }
    if control.binding == Dpad || control.label.is_empty() {
        return;
    }
    let text = control.label.as_bytes();
    let scale = (w / (6 * text.len() + 2)).min(h / 13).min(5);
    let x = left + (w - (6 * text.len() - 1) * scale) / 2;
    let y = top + (h - 7 * scale) / 2;
    for (i, ch) in text.iter().enumerate() {
        for (row, bits) in glyph(ch.to_ascii_uppercase()).iter().enumerate() {
            for col in 0..5 {
                if bits & (16 >> col) == 0 {
                    continue;
                }
                let x = x + (i * 6 + col) * scale;
                let y = y + row * scale;
                for line in y..y + scale {
                    let idx = (line * width + x) * 4;
                    for px in pixels[idx..idx + scale * 4].as_chunks_mut::<4>().0 {
                        px.copy_from_slice(&accent);
                    }
                }
            }
        }
    }
}

// The built-in layout's short keycaps use a fixed 5x7 alphabet.
fn glyph(ch: u8) -> [u8; 7] {
    match ch {
        b'A' => [14, 17, 17, 31, 17, 17, 17],
        b'B' => [30, 17, 17, 30, 17, 17, 30],
        b'C' => [14, 17, 16, 16, 16, 17, 14],
        b'D' => [30, 17, 17, 17, 17, 17, 30],
        b'E' => [31, 16, 16, 30, 16, 16, 31],
        b'G' => [14, 17, 16, 23, 17, 17, 14],
        b'I' => [14, 4, 4, 4, 4, 4, 14],
        b'K' => [17, 18, 20, 24, 20, 18, 17],
        b'L' => [16, 16, 16, 16, 16, 16, 31],
        b'R' => [30, 17, 17, 30, 20, 18, 17],
        b'S' => [15, 16, 16, 14, 1, 1, 30],
        b'T' => [31, 4, 4, 4, 4, 4, 4],
        b'U' => [17, 17, 17, 17, 17, 17, 14],
        b'X' => [17, 17, 10, 4, 10, 17, 17],
        b'Y' => [17, 17, 10, 4, 4, 4, 4],
        b'3' => [30, 1, 1, 14, 1, 1, 30],
        _ => [0; 7],
    }
}
