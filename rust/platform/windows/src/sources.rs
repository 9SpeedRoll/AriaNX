use crate::{renderer::*, Size};
use artemis_decoder::{Color, Nv12Frame, PixelFormat, SoftwareFrame};
use windows::{
    core::Result,
    Win32::{
        Foundation::E_INVALIDARG,
        Graphics::{Direct3D::D3D_SRV_DIMENSION_TEXTURE2DARRAY, Direct3D11::*, Dxgi::Common::*},
    },
};

/// The input is borrowed only while recording an immediate-context draw.
pub enum Image<'a> {
    Nv12(&'a Nv12Frame),
    Software(&'a SoftwareFrame<'a>),
    /// NV12 or P010, mip 0. The texture must belong to this device.
    Texture {
        texture: &'a ID3D11Texture2D,
        slice: u32,
        visible: Size,
        color: Color,
    },
    #[cfg(feature = "ffmpeg")]
    Decoded(&'a artemis_decoder::ffmpeg::Frame, bool),
}

type Views = [Option<ID3D11ShaderResourceView>; 3];
pub(crate) struct Prepared {
    pub views: Views,
    pub size: Size,
    pub storage: Size,
    pub format: PixelFormat,
    pub color: Color,
    pub path: Path,
}

fn size(w: usize, h: usize) -> Result<Size> {
    checked(Size::new(
        w.try_into().map_err(|_| E_INVALIDARG)?,
        h.try_into().map_err(|_| E_INVALIDARG)?,
    ))
}

fn formats(pixel: PixelFormat) -> &'static [(DXGI_FORMAT, usize)] {
    use PixelFormat::*;
    const R: (DXGI_FORMAT, usize) = (DXGI_FORMAT_R8_UNORM, 1);
    const W: (DXGI_FORMAT, usize) = (DXGI_FORMAT_R16_UNORM, 2);
    match pixel {
        Nv12 => &[R, (DXGI_FORMAT_R8G8_UNORM, 2)],
        P010le => &[W, (DXGI_FORMAT_R16G16_UNORM, 4)],
        Yuv420p | Yuvj420p => &[R, R, R],
        Yuv420p10le => &[W, W, W],
    }
}

fn view(
    device: &ID3D11Device,
    texture: &ID3D11Texture2D,
    slice: u32,
    format: DXGI_FORMAT,
) -> Result<ID3D11ShaderResourceView> {
    let desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D_SRV_DIMENSION_TEXTURE2DARRAY,
        Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2DArray: D3D11_TEX2D_ARRAY_SRV {
                MostDetailedMip: 0,
                MipLevels: 1,
                FirstArraySlice: slice,
                ArraySize: 1,
            },
        },
    };
    let mut result = None;
    // SAFETY: descriptor selects one checked slice. D3D validates the view format.
    unsafe { device.CreateShaderResourceView(texture, Some(&desc), Some(&mut result))? };
    required(result)
}

#[derive(Default)]
pub(crate) struct Sources {
    software_adapter: bool,
    upload: Option<Upload>,
    copy: Option<(Size, PixelFormat, ID3D11Texture2D)>,
}

struct Upload {
    size: Size,
    format: PixelFormat,
    planes: Vec<ID3D11Texture2D>,
    views: Views,
}

impl Upload {
    fn new(device: &ID3D11Device, size: Size, format: PixelFormat) -> Result<Self> {
        let mut views = Views::default();
        let mut planes = Vec::new();
        for (index, &(dxgi, _)) in formats(format).iter().enumerate() {
            let (width, height) = dimensions(index, size);
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width as u32,
                Height: height as u32,
                Format: dxgi,
                MipLevels: 1,
                ArraySize: 1,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            let texture = make_texture(device, &desc)?;
            views[index] = Some(view(device, &texture, 0, dxgi)?);
            planes.push(texture);
        }
        Ok(Self {
            size,
            format,
            planes,
            views,
        })
    }
}

fn dimensions(index: usize, size: Size) -> (usize, usize) {
    let (w, h) = (size.width as usize, size.height as usize);
    if index == 0 {
        (w, h)
    } else {
        (w.div_ceil(2), h.div_ceil(2))
    }
}

enum Rows<'a> {
    Software(&'a SoftwareFrame<'a>),
    Packed(&'a Nv12Frame),
    #[cfg(feature = "ffmpeg")]
    Native(&'a artemis_decoder::ffmpeg::Frame),
}

impl Rows<'_> {
    // Return the first visible row and signed stride, retaining the source
    // borrow for the entire upload. Read only visible bytes, never padding.
    fn plane(&self, index: usize, bytes: usize, height: usize) -> Result<(*const u8, isize)> {
        match self {
            Self::Packed(frame) => Ok((
                if index == 0 {
                    frame.luma()
                } else {
                    frame.chroma()
                }
                .as_ptr(),
                bytes as isize,
            )),
            Self::Software(frame) => {
                let plane = frame.planes[index];
                let pitch = plane.stride.unsigned_abs() as usize;
                let offset = (height - 1).checked_mul(pitch).ok_or(E_INVALIDARG)?;
                if pitch < bytes
                    || offset > plane.data.len().saturating_sub(bytes)
                    || bytes > plane.data.len()
                {
                    return Err(E_INVALIDARG.into());
                }
                Ok((
                    plane.data[if plane.stride < 0 { offset } else { 0 }..].as_ptr(),
                    plane.stride as isize,
                ))
            }
            #[cfg(feature = "ffmpeg")]
            Self::Native(frame) => {
                let mut stride = 0;
                // SAFETY: use the decoder shim's bounds check against the
                // owning AVBufferRef before reading any visible rows.
                let ptr = unsafe {
                    art_plane(
                        frame.as_ptr().cast_mut(),
                        index as i32,
                        bytes,
                        height,
                        &mut stride,
                    )
                };
                if ptr.is_null() || (stride.unsigned_abs() as usize) < bytes {
                    return Err(E_INVALIDARG.into());
                }
                Ok((ptr, stride as isize))
            }
        }
    }
}

impl Sources {
    pub fn new(software_adapter: bool) -> Self {
        Self {
            software_adapter,
            ..Default::default()
        }
    }
    pub fn prepare(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        image: Image<'_>,
    ) -> Result<Prepared> {
        let (frame_size, format, color, rows) = match image {
            Image::Texture {
                texture,
                slice,
                visible,
                color,
            } => return self.import(device, ctx, texture, slice, checked(visible)?, color),
            Image::Software(f) => (
                size(f.width, f.height)?,
                f.format,
                f.color,
                Rows::Software(f),
            ),
            Image::Nv12(f) => (
                size(f.layout().width, f.layout().height)?,
                PixelFormat::Nv12,
                f.color,
                Rows::Packed(f),
            ),
            #[cfg(feature = "ffmpeg")]
            Image::Decoded(f, full) => {
                let format = f.pixel_format().map_err(|_| E_INVALIDARG)?;
                (
                    size(f.width(), f.height())?,
                    format,
                    f.color(full),
                    Rows::Native(f),
                )
            }
        };
        if !self
            .upload
            .as_ref()
            .is_some_and(|u| u.size == frame_size && u.format == format)
        {
            self.upload = Some(Upload::new(device, frame_size, format)?);
        }
        let upload = self.upload.as_ref().ok_or(E_INVALIDARG)?;
        for (index, texture) in upload.planes.iter().enumerate() {
            let (width, height) = dimensions(index, frame_size);
            let bytes = width * formats(format)[index].1;
            let (src, stride) = rows.plane(index, bytes, height)?;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            // SAFETY: this is a dynamic upload texture with matching dimensions.
            // Source rows are validated above; RowPitch covers the full row.
            unsafe {
                ctx.Map(texture, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped))?;
                for row in 0..height {
                    std::ptr::copy_nonoverlapping(
                        src.offset(stride * row as isize),
                        mapped
                            .pData
                            .cast::<u8>()
                            .add(row * mapped.RowPitch as usize),
                        bytes,
                    );
                }
                ctx.Unmap(texture, 0);
            }
        }
        Ok(Prepared {
            views: upload.views.clone(),
            size: frame_size,
            storage: frame_size,
            format,
            color,
            path: Path::Upload,
        })
    }

    fn import(
        &mut self,
        device: &ID3D11Device,
        ctx: &ID3D11DeviceContext,
        texture: &ID3D11Texture2D,
        slice: u32,
        visible: Size,
        color: Color,
    ) -> Result<Prepared> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: borrowing a live COM texture and writing its descriptor.
        unsafe {
            if texture.GetDevice()? != *device {
                return Err(E_INVALIDARG.into());
            }
            texture.GetDesc(&mut desc);
        }
        let format = match desc.Format {
            DXGI_FORMAT_NV12 => PixelFormat::Nv12,
            DXGI_FORMAT_P010 => PixelFormat::P010le,
            _ => return Err(E_INVALIDARG.into()),
        };
        let storage = size(desc.Width as usize, desc.Height as usize)?;
        if slice >= desc.ArraySize
            || desc.SampleDesc.Count != 1
            || visible.width > storage.width
            || visible.height > storage.height
        {
            return Err(E_INVALIDARG.into());
        }
        let views = |texture: &ID3D11Texture2D, slice: u32| -> Result<Views> {
            let planes = formats(format);
            Ok([
                Some(view(device, texture, slice, planes[0].0)?),
                Some(view(device, texture, slice, planes[1].0)?),
                None,
            ])
        };
        // WARP accepts planar array SRVs but can return unrelated chroma
        // rows for a nonzero slice. Isolate the slice on software adapters.
        let copy_array = self.software_adapter && desc.ArraySize > 1;
        if !copy_array && desc.BindFlags & D3D11_BIND_SHADER_RESOURCE.0 as u32 != 0 {
            if let Ok(views) = views(texture, slice) {
                return Ok(Prepared {
                    views,
                    size: visible,
                    storage,
                    format,
                    color,
                    path: Path::Direct,
                });
            }
        }
        // A decoder-only texture cannot be bound to the pixel shader.
        // Keep the copy on the GPU and reuse its allocation.
        if !self
            .copy
            .as_ref()
            .is_some_and(|(s, f, _)| *s == storage && *f == format)
        {
            let copy = make_texture(
                device,
                &D3D11_TEXTURE2D_DESC {
                    MipLevels: 1,
                    ArraySize: 1,
                    Usage: D3D11_USAGE_DEFAULT,
                    BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                    CPUAccessFlags: 0,
                    MiscFlags: 0,
                    ..desc
                },
            )?;
            self.copy = Some((storage, format, copy));
        }
        let copy = &self.copy.as_ref().ok_or(E_INVALIDARG)?.2;
        let views = views(copy, 0)?;
        // SAFETY: same device, format, dimensions and validated slice.
        unsafe {
            ctx.CopySubresourceRegion(copy, 0, 0, 0, 0, texture, slice * desc.MipLevels, None)
        };
        Ok(Prepared {
            views,
            size: visible,
            storage,
            format,
            color,
            path: Path::GpuCopy,
        })
    }
}

#[cfg(feature = "ffmpeg")]
use std::ffi::c_void;

#[cfg(feature = "ffmpeg")]
unsafe extern "C" {
    fn art_plane(
        frame: *mut c_void,
        index: i32,
        bytes: usize,
        rows: usize,
        stride: *mut i32,
    ) -> *const u8;
    fn ar_win_lock(frame: *const c_void, texture: *mut *mut c_void, slice: *mut u32)
        -> *mut c_void;
    fn ar_win_unlock(device: *mut c_void);
}

#[cfg(feature = "ffmpeg")]
pub(crate) struct Surface<'a> {
    lock: *mut c_void,
    pub texture: ID3D11Texture2D,
    pub slice: u32,
    _frame: &'a artemis_decoder::ffmpeg::Frame,
}
#[cfg(feature = "ffmpeg")]
impl<'a> Surface<'a> {
    pub fn lock(frame: &'a artemis_decoder::ffmpeg::Frame) -> Option<Self> {
        use windows::core::Interface;
        let mut raw = std::ptr::null_mut();
        let mut slice = 0;
        // SAFETY: FFmpeg returns a non-null borrowed ID3D11Texture2D for
        // AV_PIX_FMT_D3D11. Retain it and the frame until after the draw.
        unsafe {
            let lock = ar_win_lock(frame.as_ptr(), &mut raw, &mut slice);
            if lock.is_null() {
                return None;
            }
            let texture = ID3D11Texture2D::from_raw_borrowed(&raw).unwrap().clone();
            Some(Self {
                lock,
                texture,
                slice,
                _frame: frame,
            })
        }
    }
}
#[cfg(feature = "ffmpeg")]
impl Drop for Surface<'_> {
    fn drop(&mut self) {
        // SAFETY: the frame keeps the hardware context alive through unlock.
        unsafe { ar_win_unlock(self.lock) }
    }
}
