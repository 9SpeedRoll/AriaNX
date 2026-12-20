use crate::{
    sources::{Prepared, Sources},
    DisplayTransform, Image, ScaleMode, Size,
};
use artemis_decoder::PixelFormat;
use artemis_video::{
    presentation::PresentationPlan,
    stats::{RenderStats, RendererStats},
};
use std::{marker::PhantomData, rc::Rc, time::Instant};
use windows::{
    core::{s, Interface, Result, PCSTR},
    Win32::{
        Foundation::{E_FAIL, E_INVALIDARG, HWND},
        Graphics::{
            Direct3D::{Fxc::D3DCompile, *},
            Direct3D11::*,
            Dxgi::{Common::*, *},
        },
    },
};

/// The path actually used for a draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Path {
    Upload,
    Direct,
    GpuCopy,
    Download,
}

/// Create a standalone device, using WARP only when explicitly selected.
pub fn create_device(warp: bool) -> Result<ID3D11Device> {
    let mut device = None;
    let driver = if warp {
        D3D_DRIVER_TYPE_WARP
    } else {
        D3D_DRIVER_TYPE_HARDWARE
    };
    // SAFETY: use the default adapter and a single owned COM out-parameter.
    unsafe {
        D3D11CreateDevice(
            None,
            driver,
            Default::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            None,
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?
    };
    required(device)
}

#[cfg(feature = "ffmpeg")]
/// Select the decoder's device before constructing the swapchain. Returns
/// None for a software frame or a different hardware backend.
pub fn decoder_device(frame: &artemis_decoder::ffmpeg::Frame) -> Option<ID3D11Device> {
    let surface = crate::sources::Surface::lock(frame)?;
    // SAFETY: borrowed from a validated and locked D3D11 AVFrame.
    unsafe { surface.texture.GetDevice().ok() }
}

pub(crate) fn checked(size: Size) -> Result<Size> {
    if size.valid() && size.width <= 16384 && size.height <= 16384 {
        Ok(size)
    } else {
        Err(E_INVALIDARG.into())
    }
}
pub(crate) fn required<T>(value: Option<T>) -> Result<T> {
    value.ok_or_else(|| E_FAIL.into())
}
pub(crate) fn make_texture(
    device: &ID3D11Device,
    desc: &D3D11_TEXTURE2D_DESC,
) -> Result<ID3D11Texture2D> {
    let mut texture = None;
    // SAFETY: D3D validates descriptor fields. There is no initial data.
    unsafe { device.CreateTexture2D(desc, None, Some(&mut texture))? };
    required(texture)
}

fn compile(entry: PCSTR, profile: PCSTR) -> Result<ID3DBlob> {
    let source = include_bytes!("video.hlsl");
    let mut code = None;
    let mut log = None;
    // SAFETY: source length is explicit. Both names are nul-terminated
    // literals. No include callback or preprocessor inputs are installed.
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            None,
            None,
            None,
            entry,
            profile,
            0,
            0,
            &mut code,
            Some(&mut log),
        )
    };
    if let (Err(error), Some(log)) = (&result, log) {
        return Err(windows::core::Error::new(
            error.code(),
            String::from_utf8_lossy(blob(&log)),
        ));
    }
    result?;
    required(code)
}
fn blob(code: &ID3DBlob) -> &[u8] {
    // SAFETY: the compiler owns the blob's initialized bytes for this borrow.
    unsafe { std::slice::from_raw_parts(code.GetBufferPointer().cast(), code.GetBufferSize()) }
}

type Uniforms = [[f32; 4]; 8];
fn uniforms(image: &Prepared, plan: PresentationPlan) -> Uniforms {
    let color = image.color.transform();
    let [a, b, c] = color.matrix;
    let vec4 = |[x, y, z]: [f32; 3]| [x, y, z, 0.];
    let planar = matches!(
        image.format,
        PixelFormat::Yuv420p | PixelFormat::Yuvj420p | PixelFormat::Yuv420p10le
    );
    // R16_UNORM exposes all 16 bits. Planar 10-bit uses the low bits,
    // whereas P010 stores the code in bits 15..6.
    let mut offset = color.offset;
    let gain = match image.format {
        PixelFormat::P010le | PixelFormat::Yuv420p10le => {
            let shift = if image.format == PixelFormat::P010le {
                64.
            } else {
                1.
            };
            let range = if image.color.full_range { 1023. } else { 1020. };
            offset[1] = 512. / range;
            offset[2] = offset[1];
            65535. / (range * shift)
        }
        _ => 1.,
    };
    let dimensions = |s: Size| {
        [
            s.width as f32,
            s.height as f32,
            ((s.width + 1) / 2) as f32,
            ((s.height + 1) / 2) as f32,
        ]
    };
    let visible = dimensions(image.size);
    let stored = dimensions(image.storage);
    [
        vec4(a),
        vec4(b),
        vec4(c),
        vec4(offset),
        plan.uv_data(),
        [plan.rotation as i32 as f32, planar as u8 as f32, gain, 0.],
        std::array::from_fn(|i| visible[i] / stored[i]),
        stored.map(|n| 0.5 / n),
    ]
}

/// Owns the immediate context's graphics state on the window thread.
/// Rebind application graphics state after drawing a video frame.
pub struct Renderer {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    constants: ID3D11Buffer,
    sources: Sources,
    epoch: Instant,
    stats: RendererStats,
    last: RenderStats,
    _thread: PhantomData<Rc<()>>,
}

impl Renderer {
    pub fn new(device: &ID3D11Device) -> Result<Self> {
        let vertex_code = compile(s!("vertex"), s!("vs_4_0"))?;
        let pixel_code = compile(s!("pixel"), s!("ps_4_0"))?;
        let (mut vertex, mut pixel, mut sampler, mut constants) = (None, None, None, None);
        let desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_LINEAR_MIP_POINT,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxAnisotropy: 1,
            ..Default::default()
        };
        let buffer = D3D11_BUFFER_DESC {
            ByteWidth: std::mem::size_of::<Uniforms>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        // SAFETY: all bytecode, descriptors and out-parameters live through the calls.
        let ctx = unsafe {
            device.CreateVertexShader(blob(&vertex_code), None, Some(&mut vertex))?;
            device.CreatePixelShader(blob(&pixel_code), None, Some(&mut pixel))?;
            device.CreateSamplerState(&desc, Some(&mut sampler))?;
            device.CreateBuffer(&buffer, None, Some(&mut constants))?;
            device.GetImmediateContext()?
        };
        // SAFETY: inspect the creating adapter once for planar array support.
        let adapter = unsafe {
            device
                .cast::<IDXGIDevice>()?
                .GetAdapter()?
                .cast::<IDXGIAdapter1>()?
                .GetDesc1()?
        };
        Ok(Self {
            device: device.clone(),
            ctx,
            vertex: required(vertex)?,
            pixel: required(pixel)?,
            sampler: required(sampler)?,
            constants: required(constants)?,
            sources: Sources::new(adapter.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0),
            epoch: Instant::now(),
            stats: RendererStats::default(),
            last: RenderStats::default(),
            _thread: PhantomData,
        })
    }

    pub fn stats(&self) -> RenderStats {
        self.last
    }

    /// Submit to a caller-supplied target on the same D3D11 device.
    /// Clears letterbox bars and unbinds input/output views before returning.
    pub fn draw(
        &mut self,
        target: &ID3D11RenderTargetView,
        output: Size,
        image: Image<'_>,
        mode: ScaleMode,
        transform: DisplayTransform,
    ) -> Result<Path> {
        checked(output)?;
        // SAFETY: the view is live for the complete draw.
        if unsafe { target.GetDevice()? } != self.device {
            return Err(E_INVALIDARG.into());
        }
        let start = self.epoch.elapsed();
        #[cfg(feature = "ffmpeg")]
        let image = match image {
            Image::Decoded(frame, full) if frame.hardware() => {
                let surface = crate::sources::Surface::lock(frame);
                let visible = checked(Size::new(frame.width() as i32, frame.height() as i32))?;
                let direct = surface.as_ref().and_then(|s| {
                    self.sources
                        .prepare(
                            &self.device,
                            &self.ctx,
                            Image::Texture {
                                texture: &s.texture,
                                slice: s.slice,
                                visible,
                                color: frame.color(full),
                            },
                        )
                        .ok()
                });
                if let Some(frame) = direct {
                    // Immediate-context commands read this slice before any subsequent
                    // decoder reuse. The frame and FFmpeg lock stay live through Draw.
                    return self.submit(target, output, frame, mode, transform, start);
                }
                drop(surface);
                let downloaded = frame.to_nv12(full).map_err(|_| E_FAIL)?;
                let mut prepared =
                    self.sources
                        .prepare(&self.device, &self.ctx, Image::Nv12(&downloaded))?;
                prepared.path = Path::Download;
                return self.submit(target, output, prepared, mode, transform, start);
            }
            image => image,
        };
        let frame = self.sources.prepare(&self.device, &self.ctx, image)?;
        self.submit(target, output, frame, mode, transform, start)
    }

    fn submit(
        &mut self,
        target: &ID3D11RenderTargetView,
        output: Size,
        frame: Prepared,
        mode: ScaleMode,
        transform: DisplayTransform,
        start: std::time::Duration,
    ) -> Result<Path> {
        let plan = PresentationPlan::new(frame.size, output, mode, transform, false);
        let d = plan.destination;
        let data = uniforms(&frame, plan);
        let ctx = &self.ctx;
        // SAFETY: this owner controls immediate graphics state. The uniform
        // buffer has exactly the size of data. All input/output views and
        // shader resources belong to this device and outlive Draw.
        unsafe {
            ctx.UpdateSubresource(&self.constants, 0, None, data.as_ptr().cast(), 0, 0);
            ctx.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            if plan.clear_letterbox_to_black {
                ctx.ClearRenderTargetView(target, &[0., 0., 0., 1.]);
            }
            ctx.RSSetState(None);
            ctx.RSSetViewports(Some(&[D3D11_VIEWPORT {
                TopLeftX: d.x.max(0.),
                TopLeftY: d.y.max(0.),
                Width: d.width.min(output.width as f32),
                Height: d.height.min(output.height as f32),
                MaxDepth: 1.,
                ..Default::default()
            }]));
            ctx.OMSetBlendState(None, None, u32::MAX);
            ctx.OMSetDepthStencilState(None, 0);
            ctx.IASetInputLayout(None);
            ctx.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            ctx.GSSetShader(None, None);
            ctx.HSSetShader(None, None);
            ctx.DSSetShader(None, None);
            ctx.VSSetShader(&self.vertex, None);
            ctx.PSSetShader(&self.pixel, None);
            ctx.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            ctx.PSSetConstantBuffers(0, Some(&[Some(self.constants.clone())]));
            ctx.PSSetShaderResources(0, Some(&frame.views));
            ctx.Draw(3, 0);
            ctx.PSSetShaderResources(0, Some(&[None, None, None]));
            ctx.OMSetRenderTargets(None, None);
            self.device.GetDeviceRemovedReason()?;
        }
        if let Some(stats) =
            self.stats
                .rendered(start, self.epoch.elapsed(), true, Default::default())
        {
            self.last = stats;
        }
        Ok(frame.path)
    }
}

pub(crate) fn target(
    device: &ID3D11Device,
    buffer: &ID3D11Texture2D,
) -> Result<ID3D11RenderTargetView> {
    let mut view = None;
    // SAFETY: construct the default view of this live texture.
    unsafe { device.CreateRenderTargetView(buffer, None, Some(&mut view))? };
    required(view)
}

/// Two-buffer DXGI flip swapchain. Drop before destroying the HWND.
pub struct Window {
    renderer: Renderer,
    chain: IDXGISwapChain1,
    view: Option<ID3D11RenderTargetView>,
    size: Size,
}
impl Window {
    /// # Safety
    /// The HWND must belong to this thread and remain live through Drop.
    /// The window must have no other active presentation backend.
    pub unsafe fn new(hwnd: HWND, device: &ID3D11Device, size: Size) -> Result<Self> {
        checked(size)?;
        let renderer = Renderer::new(device)?;
        let dxgi: IDXGIDevice = device.cast()?;
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: size.width as u32,
            Height: size.height as u32,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        // SAFETY: caller supplies the live, exclusive window. Use the device's
        // adapter and factory to avoid mismatched graphics adapters.
        let chain = unsafe {
            let factory: IDXGIFactory2 = dxgi.GetAdapter()?.GetParent()?;
            let chain = factory.CreateSwapChainForHwnd(device, hwnd, &desc, None, None)?;
            factory.MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER)?;
            chain
        };
        Ok(Self {
            renderer,
            chain,
            view: None,
            size,
        })
    }

    /// Skip resize and presentation while minimized. An error leaves no
    /// stale back-buffer view, and the existing size can be retried.
    pub fn resize(&mut self, size: Size) -> Result<()> {
        checked(size)?;
        if self.size != size {
            self.view = None;
            // SAFETY: Renderer unbound the output and the cached view was released.
            unsafe {
                self.chain.ResizeBuffers(
                    0,
                    size.width as u32,
                    size.height as u32,
                    DXGI_FORMAT_UNKNOWN,
                    DXGI_SWAP_CHAIN_FLAG(0),
                )?
            };
            self.size = size;
        }
        Ok(())
    }
    pub fn present(
        &mut self,
        image: Image<'_>,
        mode: ScaleMode,
        transform: DisplayTransform,
        vsync: bool,
    ) -> Result<Path> {
        if self.view.is_none() {
            // SAFETY: the swapchain has two buffers and is live on this thread.
            let buffer: ID3D11Texture2D = unsafe { self.chain.GetBuffer(0)? };
            self.view = Some(target(&self.renderer.device, &buffer)?);
        }
        let path = self.renderer.draw(
            self.view.as_ref().ok_or(E_FAIL)?,
            self.size,
            image,
            mode,
            transform,
        )?;
        // SAFETY: window and swapchain are live on their owner thread.
        unsafe { self.chain.Present(vsync.into(), DXGI_PRESENT(0)).ok()? };
        Ok(path)
    }
    pub fn stats(&self) -> RenderStats {
        self.renderer.stats()
    }
}
#[cfg(test)]
mod tests;
