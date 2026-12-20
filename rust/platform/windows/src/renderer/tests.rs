use super::*;
use crate::Rotation;
use artemis_decoder::{Color, ColorSpace, Plane, SoftwareFrame};

struct Warp {
    device: ID3D11Device,
    renderer: Renderer,
    output: ID3D11Texture2D,
    read: ID3D11Texture2D,
    view: ID3D11RenderTargetView,
    size: Size,
}

impl Warp {
    fn new(w: i32, h: i32) -> Result<Self> {
        let device = create_device(true)?;
        let renderer = Renderer::new(&device)?;
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w as u32,
            Height: h as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            ..Default::default()
        };
        let output = make_texture(&device, &desc)?;
        let view = target(&device, &output)?;
        let read = make_texture(
            &device,
            &D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                BindFlags: 0,
                ..desc
            },
        )?;
        Ok(Self {
            device,
            renderer,
            output,
            read,
            view,
            size: Size::new(w, h),
        })
    }

    fn draw(
        &mut self,
        image: Image<'_>,
        mode: ScaleMode,
        rotation: Rotation,
    ) -> Result<(Path, Vec<[u8; 4]>)> {
        let path = self.renderer.draw(
            &self.view,
            self.size,
            image,
            mode,
            DisplayTransform {
                rotation,
                ..Default::default()
            },
        )?;
        let ctx = &self.renderer.ctx;
        let mut map = D3D11_MAPPED_SUBRESOURCE::default();
        let mut pixels = Vec::new();
        // SAFETY: matched render/staging formats, RowPitch-aware readback
        // while the surface is mapped, immediately copied to owned memory.
        unsafe {
            ctx.CopyResource(&self.read, &self.output);
            ctx.Map(&self.read, 0, D3D11_MAP_READ, 0, Some(&mut map))?;
            for y in 0..self.size.height {
                let row = map
                    .pData
                    .cast::<u8>()
                    .add(y as usize * map.RowPitch as usize);
                pixels.extend_from_slice(std::slice::from_raw_parts(
                    row.cast::<[u8; 4]>(),
                    self.size.width as usize,
                ));
            }
            ctx.Unmap(&self.read, 0);
        }
        Ok((path, pixels))
    }
}

const FULL: Color = Color {
    space: ColorSpace::Bt709,
    full_range: true,
};
fn plane(data: &[u8], stride: i32) -> Plane<'_> {
    Plane { data, stride }
}
fn near(actual: [u8; 4], expected: [u8; 4]) {
    assert!(
        actual
            .iter()
            .zip(expected)
            .all(|(&a, b)| a.abs_diff(b) <= 1),
        "{actual:?} expected {expected:?}"
    );
}

#[test]
fn warp_software_layouts_and_color_matrices() -> Result<()> {
    let mut warp = Warp::new(7, 5)?;
    let y10 = [420u16.to_le_bytes(); 6].concat();
    let u10 = [340u16.to_le_bytes(); 2].concat();
    let v10 = [700u16.to_le_bytes(); 2].concat();
    let p010 = [(420u16 << 6).to_le_bytes(); 6].concat();
    let uv010 = [(340u16 << 6).to_le_bytes(), (700u16 << 6).to_le_bytes()]
        .concat()
        .repeat(2);
    for space in [ColorSpace::Bt601, ColorSpace::Bt709, ColorSpace::Bt2020] {
        for full_range in [false, true] {
            let color = Color { space, full_range };
            for (format, planes) in [
                (
                    PixelFormat::Yuv420p,
                    [plane(&[105; 6], 3), plane(&[85; 2], 2), plane(&[175; 2], 2)],
                ),
                (
                    PixelFormat::Nv12,
                    [
                        plane(&[105; 6], 3),
                        plane(&[85, 175, 85, 175], 4),
                        Plane::default(),
                    ],
                ),
                (
                    PixelFormat::P010le,
                    [plane(&p010, 6), plane(&uv010, 8), Plane::default()],
                ),
                (
                    PixelFormat::Yuv420p10le,
                    [plane(&y10, 6), plane(&u10, 4), plane(&v10, 4)],
                ),
            ] {
                let f = SoftwareFrame {
                    width: 3,
                    height: 2,
                    format,
                    color,
                    planes,
                };
                let (path, pixels) =
                    warp.draw(Image::Software(&f), ScaleMode::Stretch, Rotation::Deg0)?;
                assert_eq!(path, Path::Upload);
                for pixel in pixels {
                    near(pixel, color.transform().rgba(105, 85, 175));
                }
            }
        }
    }
    Ok(())
}

#[test]
fn warp_odd_rows_negative_stride_crop_and_rotation() -> Result<()> {
    let mut warp = Warp::new(4, 4)?;
    let mut f = SoftwareFrame {
        width: 4,
        height: 2,
        format: PixelFormat::Nv12,
        color: FULL,
        planes: [
            plane(&[110, 120, 130, 140, 0, 10, 20, 30, 40], -5),
            plane(&[128; 4], 4),
            Plane::default(),
        ],
    };
    let (_, fit) = warp.draw(Image::Software(&f), ScaleMode::Fit, Rotation::Deg0)?;
    assert_eq!(
        fit.iter().map(|p| p[0]).collect::<Vec<_>>(),
        [0, 0, 0, 0, 10, 20, 30, 40, 110, 120, 130, 140, 0, 0, 0, 0]
    );
    let packed = f.to_nv12().unwrap();
    let (_, rotated) = warp.draw(Image::Nv12(&packed), ScaleMode::Fit, Rotation::Deg90)?;
    assert_eq!(
        rotated.iter().map(|p| p[0]).collect::<Vec<_>>(),
        [0, 110, 10, 0, 0, 120, 20, 0, 0, 130, 30, 0, 0, 140, 40, 0]
    );
    let (_, fill) = warp.draw(Image::Nv12(&packed), ScaleMode::Fill, Rotation::Deg0)?;
    assert!((17..=18).contains(&fill[0][0]));
    assert!((132..=133).contains(&fill[15][0]));
    f.planes[0].stride = i32::MIN;
    assert!(warp
        .draw(Image::Software(&f), ScaleMode::Fit, Rotation::Deg0)
        .is_err());
    f.planes[0] = plane(&[0; 7], 4);
    assert!(warp
        .draw(Image::Software(&f), ScaleMode::Fit, Rotation::Deg0)
        .is_err());
    Ok(())
}

#[test]
fn warp_padded_texture_array_selects_slice_and_clamps_edges() -> Result<()> {
    let mut warp = Warp::new(32, 24)?;
    for (format, bytes) in [(DXGI_FORMAT_NV12, 1), (DXGI_FORMAT_P010, 2)] {
        let mut data = vec![0u8; 16 * 24 * bytes];
        for row in 0..16 {
            for col in 0..16 {
                data[(row * 16 + col + 1) * bytes - 1] =
                    if row < 12 && col < 12 { 96 } else { 235 };
            }
        }
        for i in 16 * 16..16 * 24 {
            data[(i + 1) * bytes - 1] = 128;
        }
        let empty = vec![0u8; data.len()];
        let initial = [empty.as_ptr(), data.as_ptr()].map(|src| D3D11_SUBRESOURCE_DATA {
            pSysMem: src.cast(),
            SysMemPitch: (16 * bytes) as u32,
            SysMemSlicePitch: 0,
        });
        for (bind, count, expected) in [
            (D3D11_BIND_SHADER_RESOURCE.0 as u32, 1, Path::Direct),
            (D3D11_BIND_SHADER_RESOURCE.0 as u32, 2, Path::GpuCopy),
            (0, 2, Path::GpuCopy),
        ] {
            let mut texture = None;
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 16,
                Height: 16,
                MipLevels: 1,
                ArraySize: count,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BindFlags: bind,
                ..Default::default()
            };
            // SAFETY: each contiguous Y + UV image has a shared row pitch.
            // Put data in the last slice of either one or two images.
            unsafe {
                warp.device.CreateTexture2D(
                    &desc,
                    Some(initial[2 - count as usize..].as_ptr()),
                    Some(&mut texture),
                )?;
            }
            let texture = required(texture)?;
            let frame = |slice| Image::Texture {
                texture: &texture,
                slice,
                visible: Size::new(12, 12),
                color: FULL,
            };
            let (path, pixels) = warp.draw(frame(count - 1), ScaleMode::Stretch, Rotation::Deg0)?;
            assert_eq!(path, expected);
            for pixel in pixels {
                near(pixel, [96, 96, 96, 255]);
            }
            assert!(warp
                .draw(frame(count), ScaleMode::Fit, Rotation::Deg0)
                .is_err());
        }
    }
    Ok(())
}

#[cfg(feature = "ffmpeg")]
#[test]
fn warp_draws_decoded_h264() -> Result<()> {
    use artemis_decoder::{ffmpeg::Decoder, Config, Format};
    let mut decoder = Decoder::open(Config::new(Format::H264, 32, 24)).unwrap();
    let stream = include_bytes!("../../../../crates/decoder/tests/data/test.h264");
    // The first 486 bytes contain one complete IDR packet.
    let mut frames = decoder.submit(&stream[..486], Some(0)).unwrap();
    frames.extend(decoder.finish().unwrap());
    let frame = &frames[0];
    let mut warp = Warp::new(32, 24)?;
    let (path, pixels) = warp.draw(Image::Decoded(frame, false), ScaleMode::Fit, Rotation::Deg0)?;
    let packed = frame.to_nv12(false).unwrap();
    let (_, reference) = warp.draw(Image::Nv12(&packed), ScaleMode::Fit, Rotation::Deg0)?;
    assert_eq!(path, Path::Upload);
    assert_eq!(pixels, reference);
    assert!(pixels.iter().any(|p| p != &pixels[0]));
    Ok(())
}

#[test]
fn warp_hidden_swapchain_resize_and_present() -> Result<()> {
    use windows::{core::w, Win32::UI::WindowsAndMessaging::*};
    struct Hidden(HWND);
    impl Drop for Hidden {
        fn drop(&mut self) {
            // SAFETY: the swapchain has dropped before its owner HWND.
            unsafe {
                let _ = DestroyWindow(self.0);
            }
        }
    }
    // SAFETY: create a local, non-visible window with the system STATIC class.
    let hidden = Hidden(unsafe {
        CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            w!(""),
            WS_POPUP,
            0,
            0,
            64,
            48,
            None,
            None,
            None,
            None,
        )?
    });
    let device = create_device(true)?;
    // SAFETY: hidden remains live until after presentation and Window::drop.
    let mut window = unsafe { Window::new(hidden.0, &device, Size::new(64, 48))? };
    let f = SoftwareFrame {
        width: 2,
        height: 2,
        format: PixelFormat::Nv12,
        color: FULL,
        planes: [plane(&[96; 4], 2), plane(&[128; 2], 2), Plane::default()],
    };
    for size in [Size::new(64, 48), Size::new(72, 40), Size::new(64, 48)] {
        assert!(window.resize(Size::new(0, 0)).is_err());
        window.resize(size)?;
        assert_eq!(
            window.present(
                Image::Software(&f),
                ScaleMode::Fit,
                Default::default(),
                false
            )?,
            Path::Upload
        );
    }
    Ok(())
}
