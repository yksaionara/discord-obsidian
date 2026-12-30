//! A share's pictures on the graphics card, from capture to the encoder.
//!
//! What Windows gives (BGRA, at the source's size) is drawn as NV12 at the share's size,
//! letterboxed, with the mouse pointer in it, by small shaders on the device that captured it.
//! NVIDIA's encoder on the same card takes that texture as it is, so no picture passes
//! through the processor's memory; any other encoder gets it read back ([`Picture::read`]),
//! which is already the size and format it wants.
//!
//! There is one Direct3D device per graphics adapter ([`Device::on`]), shared by every capture
//! and encoder using it: a share that moves between ways of capturing keeps its encoder. The
//! device is used from several threads, so a sequence of draws holds its lock
//! ([`Device::lock`]).
//!
//! The colours are `convert.rs`'s (BT.601, limited range, the same rounding), so a share looks
//! the same whichever way its pictures went.
#![allow(unsafe_code)]

use super::cursor;
use std::sync::{Arc, Mutex, OnceLock, PoisonError, Weak};
use windows::Win32::{
    Foundation::HMODULE,
    Graphics::{
        Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST},
        Direct3D11::*,
        Dxgi::{
            Common::{
                DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_R8_UNORM,
                DXGI_FORMAT_R8G8_UNORM, DXGI_SAMPLE_DESC,
            },
            IDXGIAdapter1, IDXGIDevice,
        },
    },
};
use windows::core::{Interface, s};

/// The highest GPU priority Direct3D lets a process ask for: a game keeps the GPU busy, and
/// the share's copies go first, as OBS asks for its own.
const GPU_PRIORITY: i32 = 7;
/// Pictures a share keeps: one being drawn, one on its way to the encoder, the latest one kept
/// for a viewer's keyframe, and two in the encoder; one more covers a change of hands.
const POOL: usize = 6;
const FAILED: &str = "the graphics card could not prepare the picture";

/// A triangle over the whole target, `at` running over the picture (turned by the matrix in
/// `b0`); then the picture as it is, its luma, and its chroma (the average of the four pixels
/// each chroma sample covers).
const SHADER: &str = r"
Texture2D<float4> picture : register(t0);
SamplerState tap : register(s0);
cbuffer Turn : register(b0) { float4 across; float4 down; };
struct At { float4 position : SV_Position; float2 at : TEXCOORD0; };
At vs(uint id : SV_VertexID) {
    float2 at = float2((id << 1) & 2, id & 2);
    At o;
    o.position = float4(at * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
    o.at = float2(dot(across.xy, at) + across.z, dot(down.xy, at) + down.z);
    return o;
}
float3 pixel(float2 at) { return floor(picture.Sample(tap, at).rgb * 255.0 + 0.5); }
float4 plain(At i) : SV_Target { return picture.Sample(tap, i.at); }
float4 luma(At i) : SV_Target {
    float y = floor((dot(pixel(i.at), float3(66.0, 129.0, 25.0)) + 128.0) / 256.0) + 16.0;
    return float4(y / 255.0, 0.0, 0.0, 1.0);
}
float4 chroma(At i) : SV_Target {
    float2 x = ddx(i.at) * 0.25;
    float2 y = ddy(i.at) * 0.25;
    float3 sum = pixel(i.at - x - y) + pixel(i.at + x - y) + pixel(i.at - x + y) + pixel(i.at + x + y);
    float3 rgb = floor((sum + 2.0) / 4.0);
    float u = floor((dot(rgb, float3(-38.0, -74.0, 112.0)) + 128.0) / 256.0) + 128.0;
    float v = floor((dot(rgb, float3(112.0, -94.0, -18.0)) + 128.0) / 256.0) + 128.0;
    return float4(u / 255.0, v / 255.0, 0.0, 1.0);
}
";

struct Bytecode {
    vertex: Vec<u8>,
    plain: Vec<u8>,
    luma: Vec<u8>,
    chroma: Vec<u8>,
}

/// The shaders, compiled once.
fn bytecode() -> Option<&'static Bytecode> {
    static CODE: OnceLock<Option<Bytecode>> = OnceLock::new();
    CODE.get_or_init(|| {
        let compile = |entry, target| super::hdr::compile(SHADER, entry, target);
        Some(Bytecode {
            vertex: compile(s!("vs"), s!("vs_4_0"))?,
            plain: compile(s!("plain"), s!("ps_4_0"))?,
            luma: compile(s!("luma"), s!("ps_4_0"))?,
            chroma: compile(s!("chroma"), s!("ps_4_0"))?,
        })
    })
    .as_ref()
}

struct Shaders {
    vertex: ID3D11VertexShader,
    plain: ID3D11PixelShader,
    luma: ID3D11PixelShader,
    chroma: ID3D11PixelShader,
    turn: ID3D11Buffer,
    /// Between the picture's pixels, and exactly on them (a picture sent at its own size).
    smooth: ID3D11SamplerState,
    exact: ID3D11SamplerState,
    /// The pointer over the picture, and the parts of it that invert what's under them.
    over: ID3D11BlendState,
    invert: ID3D11BlendState,
}

/// One graphics adapter's Direct3D device.
pub(crate) struct Device {
    pub(crate) device: ID3D11Device,
    pub(super) context: ID3D11DeviceContext,
    multithread: ID3D11Multithread,
    adapter: i64,
    /// The adapter's maker (PCI vendor).
    pub(crate) vendor: u32,
    shaders: OnceLock<Option<Shaders>>,
    /// The processor-readable copy [`Picture::read`] goes through, and its size.
    readback: Mutex<Option<(ID3D11Texture2D, u32, u32)>>,
}

// SAFETY: a Direct3D 11 device is free-threaded; its immediate context, and everything made
// from the two, is used under the multithread protection turned on when it's made.
unsafe impl Send for Device {}
// SAFETY: as above.
unsafe impl Sync for Device {}

/// Holds a device's lock, so another thread's work on it doesn't come between a sequence of
/// draws.
pub(super) struct Guard<'a>(&'a ID3D11Multithread);

impl Drop for Guard<'_> {
    fn drop(&mut self) {
        // SAFETY: entered by `Device::lock` on this thread.
        unsafe { self.0.Leave() };
    }
}

/// Asks Windows to run this process' work on the graphics card ahead of other programs', as OBS
/// does, while a share uses it: the device's priority above only orders work inside a process'
/// class, and a game that keeps the card full can make each picture's conversion wait. (Where
/// Windows leaves the order to the card itself, "hardware-accelerated GPU scheduling", it made
/// no difference: `a_share_beside_a_game`.) The highest class it may have can need an
/// administrator's rights; the next one doesn't.
fn ahead_of_games(ahead: bool) {
    use windows::Win32::{Foundation::HANDLE, System::Threading::GetCurrentProcess};
    #[link(name = "gdi32")]
    unsafe extern "system" {
        fn D3DKMTSetProcessSchedulingPriorityClass(process: HANDLE, class: i32) -> i32;
    }
    const NORMAL: i32 = 2;
    const ABOVE_NORMAL: i32 = 3;
    const HIGH: i32 = 4;
    let classes: &[i32] = if ahead { &[HIGH, ABOVE_NORMAL] } else { &[NORMAL] };
    // SAFETY: takes this process' own handle and a number; a class it may not have is refused.
    let set = classes.iter().find(|class| unsafe { D3DKMTSetProcessSchedulingPriorityClass(GetCurrentProcess(), **class) } >= 0);
    if ahead {
        log::info!(
            "Go Live: priority on the graphics card: {}",
            match set {
                Some(&HIGH) => "high",
                Some(_) => "above normal",
                None => "normal (Windows refused more)",
            }
        );
    }
}

impl Drop for Device {
    fn drop(&mut self) {
        ahead_of_games(false);
    }
}

impl Device {
    /// The device of `adapter`: the one in use, or a new one.
    pub(super) fn on(adapter: &IDXGIAdapter1) -> Result<Arc<Self>, &'static str> {
        const NO_DEVICE: &str = "no Direct3D 11 device";
        static OPEN: Mutex<Vec<Weak<Device>>> = Mutex::new(Vec::new());
        // SAFETY: plain calls on the adapter given; the out pointers are locals of the types
        // the calls write.
        unsafe {
            let desc = adapter.GetDesc1().map_err(|_| NO_DEVICE)?;
            let id = i64::from(desc.AdapterLuid.HighPart) << 32 | i64::from(desc.AdapterLuid.LowPart);
            let mut open = OPEN.lock().unwrap_or_else(PoisonError::into_inner);
            open.retain(|device| device.strong_count() > 0);
            // (One the driver reset is gone for good.)
            if let Some(device) = open
                .iter()
                .filter_map(Weak::upgrade)
                .find(|device| device.adapter == id && device.device.GetDeviceRemovedReason().is_ok())
            {
                return Ok(device);
            }
            let (mut device, mut context) = (None, None);
            D3D11CreateDevice(
                adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
            .map_err(|_| NO_DEVICE)?;
            let device = Arc::new(Self::wrap(
                device.ok_or(NO_DEVICE)?,
                context.ok_or(NO_DEVICE)?,
                id,
                desc.VendorId,
            )?);
            open.push(Arc::downgrade(&device));
            Ok(device)
        }
    }

    fn wrap(
        device: ID3D11Device,
        context: ID3D11DeviceContext,
        adapter: i64,
        vendor: u32,
    ) -> Result<Self, &'static str> {
        let multithread: ID3D11Multithread = device.cast().map_err(|_| "no Direct3D 11 device")?;
        // SAFETY: plain calls on the device.
        unsafe {
            let _ = multithread.SetMultithreadProtected(true);
            if let Ok(dxgi) = device.cast::<IDXGIDevice>() {
                let _ = dxgi.SetGPUThreadPriority(GPU_PRIORITY);
            }
            ahead_of_games(true);
        }
        Ok(Self {
            device,
            context,
            multithread,
            adapter,
            vendor,
            shaders: OnceLock::new(),
            readback: Mutex::new(None),
        })
    }

    pub(super) fn lock(&self) -> Guard<'_> {
        // SAFETY: left when the guard drops, on this thread (it isn't sendable).
        unsafe { self.multithread.Enter() };
        Guard(&self.multithread)
    }

    fn shaders(&self) -> Option<&Shaders> {
        self.shaders
            .get_or_init(|| {
                let shaders = Shaders::new(&self.device);
                if shaders.is_none() {
                    log::warn!("Go Live: the picture shaders are unavailable; converting pictures on the processor");
                }
                shaders
            })
            .as_ref()
    }

    fn texture(&self, (width, height): (u32, u32), format: DXGI_FORMAT, bind: i32) -> Option<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind as u32,
            ..Default::default()
        };
        let mut texture = None;
        // SAFETY: a valid description and a local for the new texture.
        unsafe { self.device.CreateTexture2D(&desc, None, Some(&mut texture)) }.ok()?;
        texture
    }

    fn view(&self, texture: &ID3D11Texture2D) -> Option<ID3D11ShaderResourceView> {
        let mut view = None;
        // SAFETY: a texture of this device's made to be read by shaders.
        unsafe { self.device.CreateShaderResourceView(texture, None, Some(&mut view)) }.ok()?;
        view
    }
}

impl Shaders {
    fn new(device: &ID3D11Device) -> Option<Self> {
        let code = bytecode()?;
        let sampler = |filter| {
            let desc = D3D11_SAMPLER_DESC {
                Filter: filter,
                AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
                AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
                MaxLOD: f32::MAX,
                ComparisonFunc: D3D11_COMPARISON_NEVER,
                ..Default::default()
            };
            let mut sampler = None;
            // SAFETY: a valid description and a local for the new object.
            unsafe { device.CreateSamplerState(&desc, Some(&mut sampler)) }.ok()?;
            sampler
        };
        let blend = |source, destination| {
            let mut desc = D3D11_BLEND_DESC::default();
            desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
                BlendEnable: true.into(),
                SrcBlend: source,
                DestBlend: destination,
                BlendOp: D3D11_BLEND_OP_ADD,
                SrcBlendAlpha: D3D11_BLEND_ZERO,
                DestBlendAlpha: D3D11_BLEND_ONE,
                BlendOpAlpha: D3D11_BLEND_OP_ADD,
                RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
            };
            let mut state = None;
            // SAFETY: a valid description and a local for the new object.
            unsafe { device.CreateBlendState(&desc, Some(&mut state)) }.ok()?;
            state
        };
        let pixel = |code: &[u8]| {
            let mut shader = None;
            // SAFETY: compiled bytecode and a local for the new shader.
            unsafe { device.CreatePixelShader(code, None, Some(&mut shader)) }.ok()?;
            shader
        };
        let turn = D3D11_BUFFER_DESC {
            ByteWidth: 32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        let (mut vertex, mut buffer) = (None, None);
        // SAFETY: compiled bytecode, a valid description, and locals for the new objects.
        unsafe {
            device.CreateVertexShader(&code.vertex, None, Some(&mut vertex)).ok()?;
            device.CreateBuffer(&turn, None, Some(&mut buffer)).ok()?;
        }
        Some(Self {
            vertex: vertex?,
            plain: pixel(&code.plain)?,
            luma: pixel(&code.luma)?,
            chroma: pixel(&code.chroma)?,
            turn: buffer?,
            smooth: sampler(D3D11_FILTER_MIN_MAG_MIP_LINEAR)?,
            exact: sampler(D3D11_FILTER_MIN_MAG_MIP_POINT)?,
            over: blend(D3D11_BLEND_ONE, D3D11_BLEND_INV_SRC_ALPHA)?,
            invert: blend(D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_SRC_COLOR)?,
        })
    }
}

/// A BGRA picture as captured, that shaders read and the pointer is drawn into.
pub(super) struct Surface {
    pub(super) texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    target: ID3D11RenderTargetView,
    pub(super) size: (u32, u32),
}

/// One NV12 picture, at the share's size.
pub(crate) struct Picture {
    pub(crate) device: Arc<Device>,
    pub(crate) texture: ID3D11Texture2D,
    luma: ID3D11RenderTargetView,
    chroma: ID3D11RenderTargetView,
    width: u32,
    height: u32,
}

// SAFETY: textures and views of a device that is itself used from any thread (see `Device`).
unsafe impl Send for Picture {}
// SAFETY: as above.
unsafe impl Sync for Picture {}

impl Picture {
    fn new(device: &Arc<Device>, size: (u32, u32)) -> Option<Self> {
        let texture = device.texture(size, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET.0)?;
        // The view's format says which of the two planes it is.
        let plane = |format| {
            let desc = D3D11_RENDER_TARGET_VIEW_DESC {
                Format: format,
                ViewDimension: D3D11_RTV_DIMENSION_TEXTURE2D,
                ..Default::default()
            };
            let mut view = None;
            // SAFETY: a texture made above to be drawn into, and a local for its view.
            unsafe { device.device.CreateRenderTargetView(&texture, Some(&desc), Some(&mut view)) }.ok()?;
            view
        };
        let (luma, chroma) = (plane(DXGI_FORMAT_R8_UNORM)?, plane(DXGI_FORMAT_R8G8_UNORM)?);
        Some(Self { device: device.clone(), texture, luma, chroma, width: size.0, height: size.1 })
    }

    pub(crate) fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    /// The picture's bytes: NV12 without gaps (`width * height * 3 / 2`). Waits for the
    /// graphics card to finish it.
    pub(crate) fn read(&self, out: &mut [u8]) -> Result<(), &'static str> {
        let (width, height) = (self.width as usize, self.height as usize);
        if out.len() != width * height * 3 / 2 {
            return Err(FAILED);
        }
        let device = &self.device;
        let mut readback = device.readback.lock().unwrap_or_else(PoisonError::into_inner);
        // SAFETY: Direct3D calls on textures of one device; the mapped NV12 layout (luma rows,
        // then chroma rows, `RowPitch` apart) is what Direct3D 11 gives planar textures, and is
        // read before the Unmap.
        unsafe {
            if readback.as_ref().is_none_or(|(_, w, h)| (*w, *h) != (self.width, self.height)) {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                self.texture.GetDesc(&mut desc);
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut texture = None;
                device.device.CreateTexture2D(&desc, None, Some(&mut texture)).map_err(|_| FAILED)?;
                *readback = Some((texture.ok_or(FAILED)?, self.width, self.height));
            }
            let staging = &readback.as_ref().ok_or(FAILED)?.0;
            device.context.CopyResource(staging, &self.texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            device.context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).map_err(|_| FAILED)?;
            let pitch = mapped.RowPitch as usize;
            let read = if mapped.pData.is_null() || pitch < width {
                Err(FAILED)
            } else {
                let source = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * height * 3 / 2);
                for (row, line) in out.chunks_exact_mut(width).zip(source.chunks(pitch)) {
                    row.copy_from_slice(&line[..width]);
                }
                Ok(())
            };
            device.context.Unmap(staging, 0);
            read
        }
    }
}

/// The pointer's picture on the graphics card, kept while the cursor stays the same.
struct Pointer {
    cursor: usize,
    size: (u32, u32),
    colour: ID3D11ShaderResourceView,
    /// White where the pointer inverts what's under it; none when it never does.
    invert: Option<ID3D11ShaderResourceView>,
}

impl Pointer {
    fn new(device: &Device, image: &cursor::Image<'_>) -> Option<Self> {
        let picture = |pixels: &[u8]| {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: image.size.0,
                Height: image.size.1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let data = D3D11_SUBRESOURCE_DATA {
                pSysMem: pixels.as_ptr().cast(),
                SysMemPitch: image.size.0 * 4,
                SysMemSlicePitch: 0,
            };
            let mut texture = None;
            // SAFETY: `pixels` holds four bytes for each of the texture's pixels and outlives
            // the call.
            unsafe { device.device.CreateTexture2D(&desc, Some(&data), Some(&mut texture)) }.ok()?;
            device.view(&texture?)
        };
        let count = image.size.0 as usize * image.size.1 as usize;
        if image.pixels.len() != count * 4 || image.invert.len() != count {
            return None;
        }
        let invert = if image.invert.contains(&true) {
            let mask: Vec<u8> = image.invert.iter().flat_map(|&on| [if on { 255 } else { 0 }; 4]).collect();
            Some(picture(&mask)?)
        } else {
            None
        };
        Some(Self { cursor: image.cursor, size: image.size, colour: picture(image.pixels)?, invert })
    }
}

/// Turns captured pictures into the share's, on one device.
pub(super) struct Converter {
    pub(super) device: Arc<Device>,
    size: (u32, u32),
    pool: Vec<Arc<Picture>>,
    pointer: Option<Pointer>,
    /// What the pointer covers, put back once the picture is converted: a still screen's goes
    /// out again as the pointer moves.
    under: Option<(ID3D11Texture2D, (u32, u32))>,
    /// A turned screen's picture upright, for the pointer to be drawn into.
    upright: Option<Surface>,
}

impl Converter {
    /// For pictures of `size`; None where the graphics card can't.
    pub(super) fn new(device: &Arc<Device>, size: (u32, u32)) -> Option<Self> {
        device.shaders()?;
        // (Its first picture, so a card that can't draw NV12 is found out here.)
        let first = Arc::new(Picture::new(device, size)?);
        Some(Self { device: device.clone(), size, pool: vec![first], pointer: None, under: None, upright: None })
    }

    /// A surface for captured pictures of `size`.
    pub(super) fn surface(&self, size: (u32, u32)) -> Option<Surface> {
        let device = &self.device;
        let texture = device.texture(
            size,
            DXGI_FORMAT_B8G8R8A8_UNORM,
            D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0,
        )?;
        let view = device.view(&texture)?;
        let mut target = None;
        // SAFETY: a texture made above to be drawn into, and a local for its view.
        unsafe { device.device.CreateRenderTargetView(&texture, None, Some(&mut target)) }.ok()?;
        Some(Surface { texture, view, target: target?, size })
    }

    /// `surface`'s picture as the share sends it, turned clockwise by `quarters`, with the
    /// pointer drawn in.
    pub(super) fn convert(
        &mut self,
        surface: &Surface,
        quarters: u8,
        pointer: Option<&mut cursor::Pointer>,
    ) -> Result<Arc<Picture>, &'static str> {
        let picture = self.free()?;
        let device = self.device.clone();
        let _lock = device.lock();
        let shaders = device.shaders().ok_or(FAILED)?;
        let context = &device.context;
        if !quarters.is_multiple_of(4) {
            let (w, h) = surface.size;
            let size = if quarters % 2 == 1 { (h, w) } else { (w, h) };
            if self.upright.as_ref().is_none_or(|upright| upright.size != size) {
                self.upright = Some(self.surface(size).ok_or(FAILED)?);
            }
        } else {
            self.upright = None;
        }
        // SAFETY: draws with this device's objects under its lock; what they read and write is
        // unbound after them.
        unsafe {
            context.IASetInputLayout(None::<&ID3D11InputLayout>);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&shaders.vertex, None);
            context.VSSetConstantBuffers(0, Some(&[Some(shaders.turn.clone())]));
            context.OMSetBlendState(None::<&ID3D11BlendState>, None, u32::MAX);
            let draw = |shader: &ID3D11PixelShader, sampler: &ID3D11SamplerState, from: &ID3D11ShaderResourceView, to: &ID3D11RenderTargetView, at: Rect| {
                // (Unbound first: a texture can't be read while it's still being drawn into.)
                context.PSSetShaderResources(0, Some(&[None]));
                context.OMSetRenderTargets(Some(&[Some(to.clone())]), None::<&ID3D11DepthStencilView>);
                context.RSSetViewports(Some(&[D3D11_VIEWPORT {
                    TopLeftX: at.x,
                    TopLeftY: at.y,
                    Width: at.width,
                    Height: at.height,
                    MinDepth: 0.0,
                    MaxDepth: 1.0,
                }]));
                context.PSSetShader(shader, None);
                context.PSSetSamplers(0, Some(&[Some(sampler.clone())]));
                context.PSSetShaderResources(0, Some(&[Some(from.clone())]));
                context.Draw(3, 0);
            };
            let source = match &self.upright {
                Some(upright) => {
                    set_turn(context, shaders, quarters);
                    draw(&shaders.plain, &shaders.exact, &surface.view, &upright.target, Rect::whole(upright.size));
                    upright
                }
                None => surface,
            };
            set_turn(context, shaders, 0);
            let mut covered = None;
            if let Some(pointer) = pointer
                && let Some((x, y)) = pointer.place(source.size.0, source.size.1)
                && let Some(image) = pointer.image()
            {
                if self.pointer.as_ref().is_none_or(|kept| kept.cursor != image.cursor) {
                    self.pointer = Pointer::new(&device, &image);
                }
                if let Some(kept) = &self.pointer
                    && let Some(area) = overlap((x, y), kept.size, source.size)
                {
                    if self.under.as_ref().is_none_or(|(_, size)| *size != kept.size) {
                        let under = device.texture(kept.size, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_SHADER_RESOURCE.0);
                        self.under = Some((under.ok_or(FAILED)?, kept.size));
                    }
                    if let Some((under, _)) = &self.under {
                        context.CopySubresourceRegion(under, 0, 0, 0, 0, &source.texture, 0, Some(&raw const area));
                        covered = Some((under, area));
                    }
                    let at = Rect { x: x as f32, y: y as f32, width: kept.size.0 as f32, height: kept.size.1 as f32 };
                    context.OMSetBlendState(&shaders.over, None, u32::MAX);
                    draw(&shaders.plain, &shaders.exact, &kept.colour, &source.target, at);
                    if let Some(invert) = &kept.invert {
                        context.OMSetBlendState(&shaders.invert, None, u32::MAX);
                        draw(&shaders.plain, &shaders.exact, invert, &source.target, at);
                    }
                    context.OMSetBlendState(None::<&ID3D11BlendState>, None, u32::MAX);
                }
            }
            let at = Rect::fitted(source.size, self.size);
            if (at.width, at.height) != (self.size.0 as f32, self.size.1 as f32) {
                // Black around it.
                context.ClearRenderTargetView(&picture.luma, &[16.0 / 255.0; 4]);
                context.ClearRenderTargetView(&picture.chroma, &[128.0 / 255.0; 4]);
            }
            let sampler = if source.size == self.size { &shaders.exact } else { &shaders.smooth };
            draw(&shaders.luma, sampler, &source.view, &picture.luma, at);
            draw(&shaders.chroma, sampler, &source.view, &picture.chroma, at.halved());
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
            if let Some((under, area)) = covered {
                let whole = D3D11_BOX { left: 0, top: 0, front: 0, right: area.right - area.left, bottom: area.bottom - area.top, back: 1 };
                context.CopySubresourceRegion(&source.texture, 0, area.left, area.top, 0, under, 0, Some(&raw const whole));
            }
            // Sent on now, not with the next picture's.
            context.Flush();
        }
        Ok(picture)
    }

    /// A picture nobody holds any more, or a new one while there are fewer than [`POOL`].
    fn free(&mut self) -> Result<Arc<Picture>, &'static str> {
        if let Some(free) = self.pool.iter().find(|picture| Arc::strong_count(picture) == 1) {
            return Ok(free.clone());
        }
        let picture = Arc::new(Picture::new(&self.device, self.size).ok_or(FAILED)?);
        if self.pool.len() < POOL {
            self.pool.push(picture.clone());
        }
        Ok(picture)
    }
}

/// A capture's latest picture, held on the graphics card until it's due.
pub(super) struct Held {
    converter: Converter,
    surface: Option<Surface>,
}

impl Held {
    /// Copies the top-left `size` of `picture` into `held` (made when first needed), if the share
    /// takes pictures on the graphics card (`flags.fit`) and the card can: else false, for the
    /// picture to be read back instead.
    pub(super) fn take(
        held: &mut Option<Self>,
        device: &Arc<Device>,
        flags: &mut super::Flags,
        picture: &ID3D11Texture2D,
        size: (u32, u32),
    ) -> bool {
        let Some(fit) = flags.fit else { return false };
        if held.is_none() {
            *held = Converter::new(device, fit).map(|converter| Self { converter, surface: None });
        }
        let taken = held.as_mut().is_some_and(|held| {
            if held.surface.as_ref().is_none_or(|surface| surface.size != size) {
                held.surface = None;
                held.surface = held.converter.surface(size);
            }
            let Some(surface) = &held.surface else { return false };
            let region = D3D11_BOX { left: 0, top: 0, front: 0, right: size.0, bottom: size.1, back: 1 };
            // SAFETY: two BGRA textures of this device, `picture` at least `size`.
            unsafe {
                device.context.CopySubresourceRegion(&surface.texture, 0, 0, 0, 0, picture, 0, Some(&raw const region));
            }
            true
        });
        if !taken {
            Self::give_up(device, flags);
            *held = None;
        }
        taken
    }

    pub(super) fn size(&self) -> (u32, u32) {
        self.surface.as_ref().map_or((0, 0), |surface| surface.size)
    }

    /// The held picture, turned by `quarters`, converted and handed on; false when the device
    /// is gone.
    pub(super) fn deliver(&mut self, flags: &mut super::Flags, quarters: u8) -> bool {
        let Some(surface) = &self.surface else { return true };
        match self.converter.convert(surface, quarters, flags.pointer.as_mut()) {
            Ok(picture) => {
                flags.send(super::RawFrame {
                    width: picture.width,
                    height: picture.height,
                    stride: 0,
                    data: Vec::new(),
                    gpu: Some(picture),
                });
                true
            }
            Err(_) => {
                Self::give_up(&self.converter.device, flags);
                false
            }
        }
    }

    /// Later pictures are read back, unless it was the device that went (a new one can).
    fn give_up(device: &Device, flags: &mut super::Flags) {
        // SAFETY: a plain call on the device.
        if unsafe { device.device.GetDeviceRemovedReason() }.is_ok() {
            log::warn!("Go Live: the graphics card can't convert the share's pictures; reading them back");
            flags.fit = None;
        }
    }
}

/// How the source is turned on its way to the target: where a point of the target is in it.
unsafe fn set_turn(context: &ID3D11DeviceContext, shaders: &Shaders, quarters: u8) {
    let turn: [[f32; 4]; 2] = match quarters % 4 {
        0 => [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0]],
        1 => [[0.0, 1.0, 0.0, 0.0], [-1.0, 0.0, 1.0, 0.0]],
        2 => [[-1.0, 0.0, 1.0, 0.0], [0.0, -1.0, 1.0, 0.0]],
        _ => [[0.0, -1.0, 1.0, 0.0], [1.0, 0.0, 0.0, 0.0]],
    };
    // SAFETY: the buffer is 32 bytes, as `turn` is.
    unsafe { context.UpdateSubresource(&shaders.turn, 0, None, turn.as_ptr().cast(), 0, 0) };
}

/// The part of a picture of `size` that something `shape` large at `at` covers.
fn overlap(at: (i64, i64), shape: (u32, u32), size: (u32, u32)) -> Option<D3D11_BOX> {
    let span = |at: i64, length: u32, limit: u32| {
        let near = at.clamp(0, i64::from(limit)) as u32;
        let far = (at + i64::from(length)).clamp(0, i64::from(limit)) as u32;
        (near < far).then_some((near, far))
    };
    let ((left, right), (top, bottom)) = (span(at.0, shape.0, size.0)?, span(at.1, shape.1, size.1)?);
    Some(D3D11_BOX { left, top, front: 0, right, bottom, back: 1 })
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct Rect {
    x: f32,
    y: f32,
    width: f32,
    height: f32,
}

impl Rect {
    fn whole((width, height): (u32, u32)) -> Self {
        Self { x: 0.0, y: 0.0, width: width as f32, height: height as f32 }
    }

    /// Where a picture of `source` goes in one of `size`, keeping its shape (as `convert.rs`
    /// places it).
    fn fitted(source: (u32, u32), size: (u32, u32)) -> Self {
        let scale = (f64::from(size.0) / f64::from(source.0)).min(f64::from(size.1) / f64::from(source.1));
        let scaled = |from: u32, to: u32| ((f64::from(from) * scale).round() as u32).clamp(1, to);
        let (width, height) = (scaled(source.0, size.0), scaled(source.1, size.1));
        Self {
            x: ((size.0 - width) / 2) as f32,
            y: ((size.1 - height) / 2) as f32,
            width: width as f32,
            height: height as f32,
        }
    }

    fn halved(self) -> Self {
        Self { x: self.x / 2.0, y: self.y / 2.0, width: self.width / 2.0, height: self.height / 2.0 }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::screen::{RawFrame, convert};
    use windows::Win32::Graphics::{Direct3D::D3D_DRIVER_TYPE_WARP, Dxgi::IDXGIAdapter};

    /// Windows' software renderer, so no graphics card is needed.
    fn software() -> Arc<Device> {
        let (mut device, mut context) = (None, None);
        // SAFETY: locals for what the call makes.
        unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                D3D_DRIVER_TYPE_WARP,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )
        }
        .unwrap();
        Arc::new(Device::wrap(device.unwrap(), context.unwrap(), 0, 0).unwrap())
    }

    /// The main graphics card, as a share uses it.
    fn card() -> Arc<Device> {
        use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};
        // SAFETY: plain calls for the first adapter.
        let adapter = unsafe { CreateDXGIFactory1::<IDXGIFactory1>().unwrap().EnumAdapters1(0) }.unwrap();
        Device::on(&adapter).unwrap()
    }

    /// Stands in for a game that keeps the graphics card full, in a process of its own (run
    /// by `a_share_beside_a_game`).
    #[test]
    #[ignore = "keeps the graphics card busy"]
    fn a_game() {
        const HEAVY: &str = r"
float4 vs(uint id : SV_VertexID) : SV_Position { return float4(float2((id << 1) & 2, id & 2) * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0); }
float4 heavy(float4 at : SV_Position) : SV_Target {
    float x = at.x + at.y;
    for (int i = 0; i < 6000; i++) x = sin(x) * 1.7 + at.x * 0.001;
    return x;
}";
        let device = card();
        ahead_of_games(false);
        // SAFETY: plain calls on the device.
        unsafe { device.device.cast::<IDXGIDevice>().unwrap().SetGPUThreadPriority(0) }.unwrap();
        let target = device.texture((1920, 1080), DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET.0).unwrap();
        let staging = device.texture((1920, 1080), DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET.0).unwrap();
        let (mut view, mut vertex, mut pixel, mut query) = (None, None, None, None);
        let until = std::time::Instant::now() + std::time::Duration::from_secs(14);
        // SAFETY: compiled shaders and objects of one device, used on this thread.
        unsafe {
            let (d, c) = (&device.device, &device.context);
            d.CreateRenderTargetView(&target, None, Some(&mut view)).unwrap();
            d.CreateVertexShader(&crate::screen::capture::hdr::compile(HEAVY, s!("vs"), s!("vs_4_0")).unwrap(), None, Some(&mut vertex)).unwrap();
            d.CreatePixelShader(&crate::screen::capture::hdr::compile(HEAVY, s!("heavy"), s!("ps_4_0")).unwrap(), None, Some(&mut pixel)).unwrap();
            d.CreateQuery(&D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 }, Some(&mut query)).unwrap();
            let query = query.unwrap();
            c.OMSetRenderTargets(Some(&[view]), None);
            c.RSSetViewports(Some(&[D3D11_VIEWPORT { Width: 1920.0, Height: 1080.0, MaxDepth: 1.0, ..Default::default() }]));
            c.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            c.VSSetShader(&vertex.unwrap(), None);
            c.PSSetShader(&pixel.unwrap(), None);
            let mut frames = 0;
            while std::time::Instant::now() < until {
                // (Three frames ahead, as games queue them.)
                for _ in 0..3 {
                    c.Draw(3, 0);
                    c.CopyResource(&staging, &target);
                    c.Flush();
                }
                c.End(&query);
                while c.GetData(&query, None, 0, D3D11_ASYNC_GETDATA_DONOTFLUSH.0 as u32).is_ok() && {
                    let mut done = windows::core::BOOL::default();
                    c.GetData(&query, Some((&raw mut done).cast()), 4, 0).is_ok() && !done.as_bool()
                } {
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
                frames += 3;
            }
            println!("the game drew {frames} frames in 14 s");
        }
    }

    /// How long a picture's conversion takes while a game keeps the card full, at the priority
    /// a share asks for and at Windows' normal one:
    /// `cargo test -p voice --lib -- --ignored --nocapture a_share_beside_a_game`.
    #[test]
    #[ignore = "keeps the graphics card busy"]
    fn a_share_beside_a_game() {
        use std::time::{Duration, Instant};
        let device = card();
        let mut converter = Converter::new(&device, (1920, 1080)).unwrap();
        let surface = upload(&converter, &pattern(1920, 1080));
        let mut measure = |what: &str| {
            let mut times = Vec::new();
            let until = Instant::now() + Duration::from_secs(4);
            while Instant::now() < until {
                let from = Instant::now();
                converted(&mut converter, &surface, 0);
                times.push(from.elapsed());
                std::thread::sleep(Duration::from_millis(8));
            }
            times.sort();
            let (middle, worst) = (times[times.len() / 2], times[times.len() * 99 / 100]);
            println!("{what}: {middle:?} in the middle, {worst:?} at worst (99%), {} pictures", times.len());
        };
        measure("alone");
        let mut game = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--ignored", "--nocapture", "--exact", "screen::capture::gpu::tests::a_game"])
            .spawn()
            .unwrap();
        std::thread::sleep(Duration::from_secs(2));
        ahead_of_games(false);
        measure("beside a game, normal priority");
        ahead_of_games(true);
        measure("beside a game, a share's priority");
        assert!(game.wait().unwrap().success());
    }

    /// A BGRA picture with something different in every part of it.
    fn pattern(width: u32, height: u32) -> RawFrame {
        let mut data = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                data.extend_from_slice(&[(x * 255 / width) as u8, (y * 255 / height) as u8, ((x / 8 + y / 8) % 2 * 180) as u8, 255]);
            }
        }
        RawFrame { width, height, stride: width as usize * 4, data, gpu: None }
    }

    fn upload(converter: &Converter, frame: &RawFrame) -> Surface {
        let surface = converter.surface((frame.width, frame.height)).unwrap();
        // SAFETY: the frame holds `stride` bytes for each of the surface's rows.
        unsafe {
            converter.device.context.UpdateSubresource(&surface.texture, 0, None, frame.data.as_ptr().cast(), frame.stride as u32, 0);
        }
        surface
    }

    fn converted(converter: &mut Converter, surface: &Surface, quarters: u8) -> Vec<u8> {
        let picture = converter.convert(surface, quarters, None).unwrap();
        let mut out = vec![0; (converter.size.0 * converter.size.1 * 3 / 2) as usize];
        picture.read(&mut out).unwrap();
        out
    }

    /// The graphics card's pictures are the processor's, at the source's size, scaled, and
    /// letterboxed.
    #[test]
    fn pictures_match_the_processors_conversion() {
        let device = software();
        for (source, size) in [((320, 180), (320, 180)), ((320, 180), (212, 120)), ((160, 120), (320, 180)), ((120, 200), (320, 180))] {
            let frame = pattern(source.0, source.1);
            let mut converter = Converter::new(&device, size).expect("NV12 pictures");
            let surface = upload(&converter, &frame);
            let ours = converted(&mut converter, &surface, 0);
            let (width, height) = (size.0 as usize, size.1 as usize);
            let mut theirs = vec![0; width * height * 3 / 2];
            convert::bgra_to_yuv420(&frame, width, height, convert::Chroma::Interleaved, &mut theirs).unwrap();
            let off = ours.iter().zip(&theirs).filter(|(a, b)| a.abs_diff(**b) > 3).count();
            let most = ours.iter().zip(&theirs).map(|(a, b)| a.abs_diff(*b)).max();
            eprintln!("{source:?} to {size:?}: {off} of {} samples off by more than 3, {most:?} at most", ours.len());
            if source == size {
                assert!(most <= Some(1), "{most:?}");
            }
            // (The letterbox's edges may round to the other side.)
            assert!(off * 50 < ours.len(), "{source:?} to {size:?}: {off} samples");
        }
    }

    /// The fallback encoder and the preview get the same picture off the graphics card as from
    /// the processor.
    #[test]
    fn pictures_read_back_for_the_preview_and_the_processors_encoder() {
        let device = software();
        let frame = pattern(320, 180);
        let mut converter = Converter::new(&device, (320, 180)).unwrap();
        let surface = upload(&converter, &frame);
        let gpu = Some(converter.convert(&surface, 0, None).unwrap());
        let on_card = RawFrame { width: 320, height: 180, stride: 0, data: Vec::new(), gpu };
        let planar = |frame: &RawFrame| {
            let mut out = vec![0; 320 * 180 * 3 / 2];
            crate::screen::yuv420(frame, 320, 180, convert::Chroma::Planar, &mut out).unwrap();
            out
        };
        assert!(planar(&on_card).iter().zip(planar(&frame)).all(|(a, b)| a.abs_diff(b) <= 1));
        let preview = |frame: &RawFrame| {
            let mut out = vec![0; 160 * 90 * 4];
            crate::screen::scaled_preview(frame, 160, 90, &mut out).unwrap();
            out
        };
        let (ours, theirs) = (preview(&on_card), preview(&frame));
        let off = ours.iter().zip(&theirs).filter(|(a, b)| a.abs_diff(**b) > 12).count();
        assert!(off * 10 < ours.len(), "{off} of {}", ours.len());
    }

    /// A turned screen's picture comes out upright: its corners land where they're shown.
    #[test]
    fn turned_pictures_come_out_upright() {
        let device = software();
        let (width, height) = (64u32, 32u32);
        let mut frame = pattern(width, height);
        // White in the picture's top-left eighth, black elsewhere.
        for (i, pixel) in frame.data.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (x, y) = (i as u32 % width, i as u32 / width);
            *pixel = if x < 8 && y < 8 { [255; 4] } else { [0, 0, 0, 255] };
        }
        for (quarters, size, corner) in [
            (0u8, (64, 32), (2, 2)),
            (1, (32, 64), (29, 2)),
            (2, (64, 32), (61, 29)),
            (3, (32, 64), (2, 61)),
        ] {
            let mut converter = Converter::new(&device, size).unwrap();
            let surface = upload(&converter, &frame);
            let out = converted(&mut converter, &surface, quarters);
            assert_eq!(out[corner.1 * size.0 as usize + corner.0], 235, "{quarters} quarter turns");
            assert_eq!(out[..(size.0 * size.1) as usize].iter().filter(|&&y| y == 235).count(), 64);
        }
    }

    /// The pointer's colours lie over the picture, and its inverting parts invert it, as when
    /// the processor draws it.
    #[test]
    fn the_pointer_is_drawn_in() {
        let device = software();
        let pixels = [[0u8, 0, 0, 255], [0; 4], [0; 4], [128, 128, 128, 128]].concat();
        let image = cursor::Image { cursor: 1, size: (2, 2), pixels: &pixels, invert: &[false, false, true, false] };
        let pointer = Pointer::new(&device, &image).unwrap();
        assert!(pointer.invert.is_some());
        let mut converter = Converter::new(&device, (16, 16)).unwrap();
        converter.pointer = Some(pointer);
        let mut frame = pattern(16, 16);
        frame.data.as_chunks_mut::<4>().0.fill([200, 200, 200, 255]);
        let surface = upload(&converter, &frame);
        let mut place = cursor::Pointer::fixed((4, 4), &image);
        let picture = converter.convert(&surface, 0, Some(&mut place)).unwrap();
        let mut out = vec![0; 16 * 16 * 3 / 2];
        picture.read(&mut out).unwrap();
        let grey = |value: u32| (((220 * value + 128) >> 8) + 16) as u8;
        let at = |x: usize, y: usize| out[y * 16 + x];
        assert_eq!((at(3, 3), at(4, 4), at(5, 4)), (grey(200), grey(0), grey(200)));
        assert!(at(4, 5).abs_diff(grey(55)) <= 1, "inverted: {}", at(4, 5));
        assert!(at(5, 5).abs_diff(grey(228)) <= 1, "half over it: {}", at(5, 5));
        // Gone from where it was once it moves, also half off the picture.
        for corner in [(-1, -1), (15, 15), (40, 40)] {
            let mut place = cursor::Pointer::fixed(corner, &image);
            let picture = converter.convert(&surface, 0, Some(&mut place)).unwrap();
            picture.read(&mut out).unwrap();
            let changed = out[..256].iter().filter(|&&y| y != grey(200)).count();
            assert_eq!(changed, usize::from(corner != (40, 40)), "at {corner:?}");
        }
    }

    /// A share holding on to its pictures gets new ones; let go of, they're used again.
    #[test]
    fn pictures_are_reused_once_let_go() {
        let device = software();
        let mut converter = Converter::new(&device, (16, 16)).unwrap();
        let held: Vec<_> = (0..POOL + 2).map(|_| converter.free().unwrap()).collect();
        assert_eq!(converter.pool.len(), POOL);
        let first = Arc::as_ptr(&held[0]);
        drop(held);
        assert_eq!(Arc::as_ptr(&converter.free().unwrap()), first);
    }
}
