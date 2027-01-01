//! Draws egui's windows with Direct3D 11, Windows' own graphics interface.
//!
//! The picture is the one `egui_glow` (crates/vendor/egui_glow) draws with
//! OpenGL: the same shaders, blending and rounding. What differs is the
//! driver behind it. NVIDIA's OpenGL driver takes 50 to 100 MB more of
//! RustCord's memory than its Direct3D driver, and more than twice the CPU
//! time for the same frame (measured 2026-12-25 on a GTX 1060).
//!
//! One [`Painter`] holds the textures and draws every window, each through a
//! [`Surface`] of its own. Nothing here is for more than one thread.
#![cfg(windows)]

use std::collections::HashMap;
use std::sync::atomic::Ordering::Relaxed;

use egui::epaint::{GpuShape, ImageDelta, Primitive, TextureAtlas, Vertex, VideoColors, VideoFormat, VideoImage};
use egui::{ClippedPrimitive, ImageData, TextureFilter, TextureId, TextureOptions, TextureWrapMode};
use egui_glow::painter::{TextGray, CPU_SHAPES, PAINTED, TEXT_LCD};
use windows::core::{s, Interface, PCSTR};
use windows::Win32::Foundation::{HMODULE, HWND, RECT};
use windows::Win32::Graphics::Direct3D::{D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL, D3D_FEATURE_LEVEL_10_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

pub use windows::core::{Error, Result};

#[cfg(target_arch = "x86_64")]
mod capture;
#[cfg(test)]
mod tests;

/// shader.hlsl, compiled.
const VERTEX_SHADER: &[u8] = include_bytes!("vertex.cso");
const PIXEL_SHADER: &[u8] = include_bytes!("pixel.cso");

/// Has NVIDIA's clip recorder not take this program for a game (see
/// capture.rs). [`Device::new`] does it itself; a program that draws with
/// OpenGL instead calls it first.
pub fn refuse_capture() {
    #[cfg(target_arch = "x86_64")]
    capture::refuse();
}

/// A [`Device`] that is being made on a thread of its own: that takes the
/// driver a good 200 ms, in which there is a window to make.
pub struct Coming(std::thread::JoinHandle<Result<Handed>>);

/// A [`Device`] nobody has used yet.
struct Handed(Device);

// SAFETY: a device isn't tied to the thread that made it. It is only not to be
// used by two at once, and the one that made it is done.
unsafe impl Send for Handed {}

impl Coming {
    /// Starts making one.
    ///
    /// # Errors
    /// When there can be no more threads.
    pub fn start() -> std::io::Result<Self> {
        std::thread::Builder::new().name("graphics-start".into()).spawn(|| Device::new().map(Handed)).map(Self)
    }

    /// Waits for it, and gives the errors [`Device::new`] gives.
    pub fn get(self) -> Result<Device> {
        match self.0.join() {
            Ok(made) => made.map(|Handed(device)| device),
            Err(_) => Device::new(),
        }
    }
}

/// The graphics card, and what gives it work.
#[derive(Clone)]
pub struct Device {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    factory: IDXGIFactory,
    level: D3D_FEATURE_LEVEL,
    name: String,
}

impl Device {
    /// The card Windows gives RustCord. An error where there is none with
    /// Direct3D 10's features or later.
    pub fn new() -> Result<Self> {
        refuse_capture();
        // The driver's own helper threads take more than they give here: a
        // frame's few hundred calls cost a third of the CPU time without
        // them, and wake no other core.
        let flags = D3D11_CREATE_DEVICE_SINGLETHREADED | D3D11_CREATE_DEVICE_PREVENT_INTERNAL_THREADING_OPTIMIZATIONS;
        let levels = [D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0];
        let (mut device, mut context, mut level) = (None, None, D3D_FEATURE_LEVEL::default());
        // SAFETY: every pointer is to a local that outlives the call.
        unsafe { D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, Some(&levels), D3D11_SDK_VERSION, Some(&mut device), Some(&mut level), Some(&mut context))? };
        let (device, context) = (made(device)?, made(context)?);
        // SAFETY: plain calls on live interfaces.
        let (factory, name) = unsafe {
            let dxgi: IDXGIDevice1 = device.cast()?;
            // At most one frame waits to be shown: more would only add delay.
            dxgi.SetMaximumFrameLatency(1)?;
            let adapter = dxgi.GetAdapter()?;
            let name = adapter.GetDesc()?.Description;
            let end = name.iter().position(|&c| c == 0).unwrap_or(name.len());
            (adapter.GetParent()?, String::from_utf16_lossy(&name[..end]))
        };
        Ok(Self { device, context, factory, level, name })
    }

    /// The card's name and what it was asked for, for the log.
    pub fn describe(&self) -> String {
        let (major, minor) = (self.level.0 >> 12, (self.level.0 >> 8) & 0xF);
        format!("{}, Direct3D {major}.{minor}", self.name)
    }

    /// The largest width and height a texture can have.
    pub fn max_texture_side(&self) -> usize {
        if self.level == D3D_FEATURE_LEVEL_11_0 {
            D3D11_REQ_TEXTURE2D_U_OR_V_DIMENSION as usize
        } else {
            8192
        }
    }

    /// What a window of this size (in pixels) is drawn on.
    ///
    /// # Errors
    /// When Windows or the driver refuses, for a window that can't have one.
    pub fn surface(&self, window: isize, size: [u32; 2]) -> Result<Surface> {
        let window = HWND(window as *mut _);
        let size = size.map(|side| side.max(1));
        let desc = DXGI_SWAP_CHAIN_DESC {
            BufferDesc: DXGI_MODE_DESC { Width: size[0], Height: size[1], Format: DXGI_FORMAT_B8G8R8A8_UNORM, ..Default::default() },
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 1,
            OutputWindow: window,
            Windowed: true.into(),
            // Copied into the window, not flipped onto the screen: only then
            // does Windows heed the picture's alpha, which see-through windows
            // need (see backdrop.rs).
            SwapEffect: DXGI_SWAP_EFFECT_DISCARD,
            Flags: 0,
        };
        let mut swap_chain = None;
        // SAFETY: `desc` and `swap_chain` outlive the call, which refuses a
        // window that is gone.
        unsafe {
            self.factory.CreateSwapChain(&self.device, &desc, &mut swap_chain).ok()?;
            // Alt+Enter and full screen are RustCord's own.
            self.factory.MakeWindowAssociation(window, DXGI_MWA_NO_ALT_ENTER | DXGI_MWA_NO_WINDOW_CHANGES)?;
        }
        Ok(Surface { device: self.clone(), swap_chain: made(swap_chain)?, target: [None], size })
    }
}

/// What an interface that was made without an error holds.
fn made<T>(it: Option<T>) -> Result<T> {
    it.ok_or_else(|| Error::from(windows::Win32::Foundation::E_POINTER))
}

/// One window's picture.
pub struct Surface {
    device: Device,
    swap_chain: IDXGISwapChain,
    /// Its picture as something to draw on, once drawn at its present size.
    target: [Option<ID3D11RenderTargetView>; 1],
    size: [u32; 2],
}

/// What became of a frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Presented {
    Shown,
    /// The graphics card is gone (its driver was updated or restarted, or the
    /// card itself was taken away), and every texture with it.
    CardLost,
}

impl Surface {
    /// Follows the window to a new size in pixels.
    ///
    /// # Errors
    /// When the driver is out of memory or the card is gone.
    pub fn resize(&mut self, size: [u32; 2]) -> Result<()> {
        let size = size.map(|side| side.max(1));
        if size == self.size {
            return Ok(());
        }
        self.let_go();
        // SAFETY: nothing refers to the old picture any more.
        unsafe { self.swap_chain.ResizeBuffers(1, size[0], size[1], DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))? };
        self.size = size;
        Ok(())
    }

    /// A number no other surface has.
    fn id(&self) -> usize {
        self.swap_chain.as_raw() as usize
    }

    /// Makes the window's picture the one that is drawn on.
    fn begin(&mut self) -> Result<&ID3D11RenderTargetView> {
        if self.target[0].is_none() {
            // SAFETY: the swap chain is alive, and `target` outlives the call.
            unsafe {
                let picture: ID3D11Texture2D = self.swap_chain.GetBuffer(0)?;
                self.device.device.CreateRenderTargetView(&picture, None, Some(&mut self.target[0]))?;
            }
        }
        // SAFETY: a plain call on live interfaces.
        unsafe { self.device.context.OMSetRenderTargets(Some(&self.target), None) };
        self.target[0].as_ref().ok_or_else(|| Error::from(windows::Win32::Foundation::E_POINTER))
    }

    /// Shows what was drawn, once the screen is ready for it.
    pub fn present(&self) -> Presented {
        // SAFETY: a plain call on a live interface.
        let result = unsafe { self.swap_chain.Present(1, DXGI_PRESENT(0)) };
        match result {
            DXGI_ERROR_DEVICE_REMOVED | DXGI_ERROR_DEVICE_RESET | DXGI_ERROR_DEVICE_HUNG | DXGI_ERROR_DRIVER_INTERNAL_ERROR => {
                // SAFETY: as above.
                let why = unsafe { self.device.device.GetDeviceRemovedReason() };
                log::error!("the graphics card is gone: {result:?}, {why:?}");
                Presented::CardLost
            }
            _ => {
                if result.is_err() {
                    log::warn!("couldn't show a frame: {result:?}");
                }
                Presented::Shown
            }
        }
    }

    /// Lets go of the window's picture, which can't be replaced or freed while
    /// it is drawn on.
    fn let_go(&mut self) {
        // SAFETY: a plain call on a live interface.
        unsafe { self.device.context.OMSetRenderTargets(None, None) };
        self.target = [None];
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        self.let_go();
        // The driver frees what is let go of when it next works.
        // SAFETY: a plain call on a live interface.
        unsafe { self.device.context.Flush() };
    }
}

struct Texture {
    texture: ID3D11Texture2D,
    /// Of `texture`, and of a video's `chroma`.
    view: [Option<ID3D11ShaderResourceView>; 2],
    filtering: [Option<ID3D11SamplerState>; 1],
    size: [usize; 2],
    format: DXGI_FORMAT,
    mipmaps: bool,
    video: Option<Video>,
}

/// The rest of a texture that is a frame of a video: `Texture::texture` is
/// just its brightness.
struct Video {
    /// The blueness and redness of each two by two pixels.
    chroma: ID3D11Texture2D,
    colors: VideoColors,
    /// shader.hlsl's `Mesh` with those.
    kind: [Option<ID3D11Buffer>; 1],
}

/// How egui's pictures are stored, its font texture, which holds nothing but
/// opacities, and the two parts of a video's frame: [`Texture::format`].
const PICTURE: DXGI_FORMAT = DXGI_FORMAT_R8G8B8A8_UNORM_SRGB;
const FONT: DXGI_FORMAT = DXGI_FORMAT_A8_UNORM;
const BRIGHTNESS: DXGI_FORMAT = DXGI_FORMAT_R8_UNORM;
const CHROMA: DXGI_FORMAT = DXGI_FORMAT_R8G8_UNORM;

/// The bytes one texel takes.
fn texel(format: DXGI_FORMAT) -> usize {
    match format {
        FONT | BRIGHTNESS => 1,
        CHROMA => 2,
        _ => 4,
    }
}

/// One mesh of a frame.
struct Draw {
    texture: TextureId,
    clip: RECT,
    /// [`Painter::fonts`]' entry for it, if its texture is the font's.
    glyphs: usize,
    indices: u32,
    first_index: u32,
    first_vertex: i32,
}

/// What [`Painter::draws`] was drawn on.
#[derive(PartialEq)]
struct Drawn {
    window: usize,
    size: [u32; 2],
    pixels_per_point: f32,
}

/// A buffer written anew for every frame.
struct Written {
    buffer: [Option<ID3D11Buffer>; 1],
    room: usize,
    kind: D3D11_BIND_FLAG,
}

impl Written {
    /// The room it starts with. Most frames fit.
    const START: usize = 1 << 17;

    fn new(kind: D3D11_BIND_FLAG) -> Self {
        Self { buffer: [None], room: 0, kind }
    }

    /// Has `fill` write `len` bytes. The memory is slow to read: it is only
    /// for writing, from its start to its end.
    fn write(&mut self, device: &Device, len: usize, fill: impl FnOnce(&mut [u8])) -> Result<()> {
        // A frame far bigger than the usual doesn't keep its memory.
        if len > self.room || self.room > (8 * len).max(Self::START) {
            let room = len.next_power_of_two().max(Self::START);
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: room as u32,
                Usage: D3D11_USAGE_DYNAMIC,
                BindFlags: self.kind.0 as u32,
                CPUAccessFlags: D3D11_CPU_ACCESS_WRITE.0 as u32,
                ..Default::default()
            };
            (self.buffer, self.room) = ([None], 0);
            // SAFETY: `desc` and `buffer` outlive the call.
            unsafe { device.device.CreateBuffer(&desc, None, Some(&mut self.buffer[0]))? };
            self.room = room;
        }
        let Some(buffer) = &self.buffer[0] else { return Ok(()) };
        let mut to = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: what is mapped is at least `room` bytes, `len` of which are
        // written before it is unmapped; any bytes will do for a slice of u8.
        unsafe {
            device.context.Map(buffer, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut to))?;
            fill(std::slice::from_raw_parts_mut(to.pData.cast(), len));
            device.context.Unmap(buffer, 0);
        }
        Ok(())
    }
}

/// shader.hlsl's `Frame`. (Direct3D wants whole sixteens of bytes.)
#[repr(C)]
#[derive(Clone, Copy, PartialEq, bytemuck::Pod, bytemuck::Zeroable)]
struct Frame {
    screen_size: [f32; 2],
    pixels_per_point: f32,
    height: f32,
    glyph_rows: f32,
    unused: [f32; 3],
}

/// shader.hlsl's `Mesh`.
#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct MeshKind {
    font: f32,
    black: f32,
    light: f32,
    unused: f32,
    from_chroma: [f32; 4],
}

impl MeshKind {
    fn font(font: f32) -> Self {
        Self { font, ..bytemuck::Zeroable::zeroed() }
    }

    fn video(colors: &VideoColors) -> Self {
        let VideoColors { black, light, red, green: [blueness, redness], blue } = *colors;
        Self { font: -1.0, black, light, unused: 0.0, from_chroma: [red, blueness, redness, blue] }
    }
}

/// Holds the textures and draws every window.
pub struct Painter {
    device: Device,
    vertex_shader: ID3D11VertexShader,
    pixel_shader: ID3D11PixelShader,
    layout: ID3D11InputLayout,
    blending: ID3D11BlendState,
    rasterizer: ID3D11RasterizerState,
    /// shader.hlsl's `Frame`, and what it holds.
    frame: [Option<ID3D11Buffer>; 1],
    frame_now: Option<Frame>,
    /// shader.hlsl's `Mesh` for each way to draw glyphs.
    fonts: [[Option<ID3D11Buffer>; 1]; 4],
    /// The corners of the frame drawn last, and its triangles.
    vertices: Written,
    indices: Written,
    draws: Vec<Draw>,
    drawn: Option<Drawn>,
    filterings: HashMap<TextureOptions, ID3D11SamplerState>,
    textures: HashMap<TextureId, Texture>,
    font_height: usize,
}

impl Painter {
    /// # Errors
    /// When the driver refuses something every driver should accept.
    pub fn new(device: Device) -> Result<Self> {
        let d = &device.device;
        let (mut vertex_shader, mut pixel_shader, mut layout, mut blending, mut rasterizer) = (None, None, None, None, None);
        let element = |name: PCSTR, format, offset: usize| D3D11_INPUT_ELEMENT_DESC {
            SemanticName: name,
            SemanticIndex: 0,
            Format: format,
            InputSlot: 0,
            AlignedByteOffset: offset as u32,
            InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
            InstanceDataStepRate: 0,
        };
        let shape = std::mem::offset_of!(Vertex, shape);
        let elements = [
            element(s!("POSITION"), DXGI_FORMAT_R32G32_FLOAT, std::mem::offset_of!(Vertex, pos)),
            element(s!("TEXCOORD"), DXGI_FORMAT_R32G32_FLOAT, std::mem::offset_of!(Vertex, uv)),
            element(s!("COLOR"), DXGI_FORMAT_R8G8B8A8_UNORM, std::mem::offset_of!(Vertex, color)),
            element(s!("EXTENT"), DXGI_FORMAT_R32G32_FLOAT, shape + std::mem::offset_of!(GpuShape, extent)),
            element(s!("SHAPE"), DXGI_FORMAT_R16G16_UINT, shape + std::mem::offset_of!(GpuShape, radius)),
        ];
        let blend = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            // egui's colours are premultiplied. Each colour channel of the
            // background goes by the shader's second output (its alpha, for
            // everything but LCD text).
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC1_COLOR,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_INV_DEST_ALPHA,
            DestBlendAlpha: D3D11_BLEND_ONE,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let blend = D3D11_BLEND_DESC { RenderTarget: [blend; 8], ..Default::default() };
        // egui's triangles turn either way.
        let raster = D3D11_RASTERIZER_DESC { FillMode: D3D11_FILL_SOLID, CullMode: D3D11_CULL_NONE, DepthClipEnable: true.into(), ScissorEnable: true.into(), ..Default::default() };
        // SAFETY: the descriptions and what is made outlive the calls.
        unsafe {
            d.CreateVertexShader(VERTEX_SHADER, None, Some(&mut vertex_shader))?;
            d.CreatePixelShader(PIXEL_SHADER, None, Some(&mut pixel_shader))?;
            d.CreateInputLayout(&elements, VERTEX_SHADER, Some(&mut layout))?;
            d.CreateBlendState(&blend, Some(&mut blending))?;
            d.CreateRasterizerState(&raster, Some(&mut rasterizer))?;
        }
        let font = |mode: f32| device.constants(D3D11_USAGE_IMMUTABLE, bytemuck::bytes_of(&MeshKind::font(mode)));
        let painter = Self {
            vertex_shader: made(vertex_shader)?,
            pixel_shader: made(pixel_shader)?,
            layout: made(layout)?,
            blending: made(blending)?,
            rasterizer: made(rasterizer)?,
            frame: device.constants(D3D11_USAGE_DEFAULT, &[0; size_of::<Frame>()])?,
            frame_now: None,
            fonts: [font(0.0)?, font(1.0)?, font(2.0)?, font(3.0)?],
            vertices: Written::new(D3D11_BIND_VERTEX_BUFFER),
            indices: Written::new(D3D11_BIND_INDEX_BUFFER),
            draws: Vec::new(),
            drawn: None,
            filterings: HashMap::new(),
            textures: HashMap::new(),
            font_height: 1,
            device,
        };
        // The tessellator hands rounded rectangles and shadows to the shader.
        egui::epaint::tessellator::GPU_SHAPES.store(!CPU_SHAPES.load(Relaxed), Relaxed);
        Ok(painter)
    }

    pub fn device(&self) -> &Device {
        &self.device
    }

    /// Draws a window's whole picture. False if the driver couldn't. (A card
    /// that is gone is noticed when the frame is shown.)
    pub fn paint(&mut self, surface: &mut Surface, size: [u32; 2], pixels_per_point: f32, background: [f32; 4], primitives: &[ClippedPrimitive]) -> bool {
        self.drawn = None;
        let drawn = self.take(size, pixels_per_point, primitives).and_then(|()| self.draw(surface, size, pixels_per_point, background));
        match drawn {
            Ok(()) => self.drawn = Some(Drawn { window: surface.id(), size, pixels_per_point }),
            Err(why) => log::warn!("couldn't draw a frame: {why}"),
        }
        self.drawn.is_some()
    }

    /// Draws what [`Self::paint`] drew last once more, with what its textures
    /// hold now: the card still has the rest. False if that was another
    /// window, or at another size, or the driver couldn't.
    pub fn paint_again(&mut self, surface: &mut Surface, size: [u32; 2], pixels_per_point: f32, background: [f32; 4]) -> bool {
        if self.drawn != Some(Drawn { window: surface.id(), size, pixels_per_point }) {
            return false;
        }
        PAINTED.again.fetch_add(1, Relaxed);
        let drawn = self.draw(surface, size, pixels_per_point, background);
        drawn.inspect_err(|why| log::warn!("couldn't draw a frame again: {why}")).is_ok()
    }

    /// Hands a frame's meshes to the card, and notes how to draw them.
    fn take(&mut self, size: [u32; 2], pixels_per_point: f32, primitives: &[ClippedPrimitive]) -> Result<()> {
        let meshes = || primitives.iter().filter_map(|p| if let Primitive::Mesh(mesh) = &p.primitive { Some(mesh) } else { None });
        let (vertices, indices) = meshes().fold((0, 0), |(v, i), mesh| (v + mesh.vertices.len(), i + mesh.indices.len()));
        PAINTED.frames.fetch_add(1, Relaxed);
        PAINTED.draws.fetch_add(primitives.len() as u64, Relaxed);
        PAINTED.vertices.fetch_add(vertices as u64, Relaxed);
        self.draws.clear();
        if indices == 0 {
            return Ok(());
        }

        self.vertices.write(&self.device, vertices * size_of::<Vertex>(), |mut to| {
            for mesh in meshes() {
                let from: &[u8] = bytemuck::cast_slice(&mesh.vertices);
                let (here, rest) = std::mem::take(&mut to).split_at_mut(from.len());
                here.copy_from_slice(from);
                to = rest;
            }
        })?;
        self.indices.write(&self.device, indices * size_of::<u32>(), |mut to| {
            for mesh in meshes() {
                let from: &[u8] = bytemuck::cast_slice(&mesh.indices);
                let (here, rest) = std::mem::take(&mut to).split_at_mut(from.len());
                here.copy_from_slice(from);
                to = rest;
            }
        })?;

        let lcd = TEXT_LCD.load(Relaxed).min(2) as usize;
        let mut gray = false;
        let (mut next_vertex, mut next_index) = (0, 0);
        for ClippedPrimitive { clip_rect, primitive } in primitives {
            let mesh = match primitive {
                Primitive::Mesh(mesh) => mesh,
                Primitive::Callback(callback) => {
                    match callback.callback.downcast_ref::<TextGray>() {
                        Some(TextGray(on)) => gray = *on,
                        None => log::warn!("a paint callback Direct3D doesn't know"),
                    }
                    continue;
                }
            };
            let (first_vertex, first_index) = (next_vertex, next_index);
            next_vertex += mesh.vertices.len();
            next_index += mesh.indices.len();
            let clip = scissor(size, pixels_per_point, *clip_rect);
            if mesh.indices.is_empty() || clip.left == clip.right || clip.top == clip.bottom {
                continue;
            }
            self.draws.push(Draw {
                texture: mesh.texture_id,
                clip,
                glyphs: 1 + if gray { 0 } else { lcd },
                indices: mesh.indices.len() as u32,
                first_index: first_index as u32,
                first_vertex: first_vertex as i32,
            });
        }
        Ok(())
    }

    /// Draws [`Self::draws`].
    fn draw(&mut self, surface: &mut Surface, size: [u32; 2], pixels_per_point: f32, background: [f32; 4]) -> Result<()> {
        surface.resize(size)?;
        let target = surface.begin()?;
        // SAFETY: a plain call on live interfaces.
        unsafe { self.device.context.ClearRenderTargetView(target, &background) };
        if self.draws.is_empty() {
            return Ok(());
        }
        self.set_up(size, pixels_per_point);

        let context = &self.device.context;
        // What the last draw left set, so it isn't set again.
        let (mut clip_now, mut texture_now) = (None, None);
        let mut kind_now: Option<&[Option<ID3D11Buffer>; 1]> = None;
        let mut filtering_now: Option<&ID3D11SamplerState> = None;
        for draw in &self.draws {
            let Some(texture) = self.textures.get(&draw.texture) else {
                log::warn!("no texture {:?}", draw.texture);
                continue;
            };
            let kind = match &texture.video {
                Some(video) => &video.kind,
                None => &self.fonts[if texture.format == FONT { draw.glyphs } else { 0 }],
            };
            // SAFETY: plain calls on live interfaces; the ranges are those
            // `take` has written.
            unsafe {
                if clip_now != Some(draw.clip) {
                    context.RSSetScissorRects(Some(&[draw.clip]));
                    clip_now = Some(draw.clip);
                }
                if texture_now != Some(draw.texture) {
                    context.PSSetShaderResources(0, Some(&texture.view));
                    texture_now = Some(draw.texture);
                }
                if filtering_now != texture.filtering[0].as_ref() {
                    context.PSSetSamplers(0, Some(&texture.filtering));
                    filtering_now = texture.filtering[0].as_ref();
                }
                if !kind_now.is_some_and(|now| std::ptr::eq(now, kind)) {
                    context.PSSetConstantBuffers(1, Some(kind));
                    kind_now = Some(kind);
                }
                context.DrawIndexed(draw.indices, draw.first_index, draw.first_vertex);
            }
        }
        Ok(())
    }

    /// Everything about a frame that is the same for all its meshes.
    fn set_up(&mut self, size: [u32; 2], pixels_per_point: f32) {
        let [width, height] = size.map(|side| side as f32);
        let frame = Frame {
            screen_size: [width / pixels_per_point, height / pixels_per_point],
            pixels_per_point,
            height,
            glyph_rows: TextureAtlas::GLYPH_START_Y as f32 / self.font_height as f32,
            unused: [0.0; 3],
        };
        let context = &self.device.context;
        // SAFETY: plain calls on live interfaces; `frame` is as big as its
        // buffer, and the pointers are to locals that outlive the calls.
        unsafe {
            if self.frame_now != Some(frame) {
                if let Some(buffer) = &self.frame[0] {
                    context.UpdateSubresource(buffer, 0, None, bytemuck::bytes_of(&frame).as_ptr().cast(), 0, 0);
                }
                self.frame_now = Some(frame);
            }
            let (stride, offset) = (size_of::<Vertex>() as u32, 0);
            context.IASetVertexBuffers(0, 1, Some(self.vertices.buffer.as_ptr()), Some(&stride), Some(&offset));
            context.IASetIndexBuffer(self.indices.buffer[0].as_ref(), DXGI_FORMAT_R32_UINT, 0);
            context.IASetInputLayout(&self.layout);
            context.IASetPrimitiveTopology(D3D11_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex_shader, None);
            context.VSSetConstantBuffers(0, Some(&self.frame));
            context.PSSetShader(&self.pixel_shader, None);
            context.PSSetConstantBuffers(0, Some(&self.frame));
            context.RSSetState(&self.rasterizer);
            context.RSSetViewports(Some(&[D3D11_VIEWPORT { TopLeftX: 0.0, TopLeftY: 0.0, Width: width, Height: height, MinDepth: 0.0, MaxDepth: 1.0 }]));
            context.OMSetBlendState(&self.blending, None, u32::MAX);
        }
    }

    // ------------------------------------------------------------------------

    /// Makes or changes a texture.
    pub fn set_texture(&mut self, id: TextureId, delta: &ImageDelta) {
        let [w, h] = delta.image.size();
        let side = self.device.max_texture_side();
        if w == 0 || h == 0 || w > side || h > side {
            log::error!("a texture of {w}x{h}, where up to {side}x{side} are possible");
            return;
        }
        let (format, pixels): (_, &[u8]) = match &delta.image {
            ImageData::Color(image) => (PICTURE, bytemuck::cast_slice(&image.pixels)),
            ImageData::Font(image) => (FONT, &image.pixels),
            ImageData::Video(image) => match &image.format {
                VideoFormat::Rgba => (PICTURE, &image.bytes),
                VideoFormat::Nv12(colors) => {
                    if delta.pos.is_some() {
                        log::error!("a part of a video's frame");
                    } else if let Err(why) = self.set_video(id, image, colors, delta.options) {
                        log::error!("couldn't show a video's frame of {w}x{h}: {why}");
                    }
                    return;
                }
            },
        };
        assert_eq!(pixels.len(), w * h * texel(format), "a texture of {w}x{h} with other than that many pixels");
        if format == FONT && delta.pos.is_none() {
            self.font_height = h;
        }
        if let Err(why) = self.try_set_texture(id, delta, [w, h], format, pixels) {
            log::error!("couldn't make a texture of {w}x{h}: {why}");
        }
    }

    fn try_set_texture(&mut self, id: TextureId, delta: &ImageDelta, size: [usize; 2], format: DXGI_FORMAT, pixels: &[u8]) -> Result<()> {
        let filtering = [Some(self.filtering(delta.options)?)];
        let mipmaps = delta.options.mipmap_mode.is_some();
        let row = (size[0] * texel(format)) as u32;
        let texture = match self.textures.get_mut(&id) {
            Some(texture) if delta.pos.is_some() || texture.size == size && texture.format == format && texture.mipmaps == mipmaps => {
                let [x, y] = delta.pos.unwrap_or_default();
                if x + size[0] > texture.size[0] || y + size[1] > texture.size[1] || format != texture.format {
                    log::error!("a change to a texture that is outside of it, or of another kind");
                    return Ok(());
                }
                let part = D3D11_BOX { left: x as u32, top: y as u32, front: 0, right: (x + size[0]) as u32, bottom: (y + size[1]) as u32, back: 1 };
                // SAFETY: the part is inside the texture, and `pixels` has
                // `row` bytes for each of its rows.
                unsafe { self.device.context.UpdateSubresource(&texture.texture, 0, Some(&part), pixels.as_ptr().cast(), row, 0) };
                texture.filtering = filtering;
                texture
            }
            Some(_) | None if delta.pos.is_none() => {
                let made = self.device.texture(size, format, mipmaps, pixels, filtering)?;
                self.textures.insert(id, made);
                &self.textures[&id]
            }
            _ => {
                log::error!("a change to a texture that isn't there");
                return Ok(());
            }
        };
        if texture.mipmaps {
            // SAFETY: a plain call; the view is of a texture made for it.
            unsafe { self.device.context.GenerateMips(texture.view[0].as_ref()) };
        }
        Ok(())
    }

    /// Makes or changes a texture that is a frame of a video, which the
    /// shader turns into colours.
    fn set_video(&mut self, id: TextureId, image: &VideoImage, colors: &VideoColors, options: TextureOptions) -> Result<()> {
        assert!(image.is_whole(), "a video's frame of {:?} with other than that many pixels", image.size);
        let filtering = [Some(self.filtering(options)?)];
        let (brightness, chroma) = image.bytes.split_at(image.size[0] * image.size[1]);
        let parts = [(image.size, BRIGHTNESS, brightness), (image.size.map(|side| side / 2), CHROMA, chroma)];
        if let Some(Texture { texture, filtering: old, size, video: Some(video), .. }) = self.textures.get_mut(&id) {
            if *size == image.size && video.colors == *colors {
                *old = filtering;
                for (texture, (size, format, bytes)) in [&*texture, &video.chroma].into_iter().zip(parts) {
                    // SAFETY: `bytes` are all of the texture's rows, one after
                    // the other.
                    unsafe { self.device.context.UpdateSubresource(texture, 0, None, bytes.as_ptr().cast(), (size[0] * texel(format)) as u32, 0) };
                }
                return Ok(());
            }
        }
        let [brightness, chroma] = parts.map(|(size, format, bytes)| self.device.texture(size, format, false, bytes, filtering.clone()));
        let (mut texture, mut chroma) = (brightness?, chroma?);
        texture.view[1] = chroma.view[0].take();
        let kind = self.device.constants(D3D11_USAGE_IMMUTABLE, bytemuck::bytes_of(&MeshKind::video(colors)))?;
        texture.video = Some(Video { chroma: chroma.texture, colors: *colors, kind });
        self.textures.insert(id, texture);
        Ok(())
    }

    /// How a texture's texels become pixels.
    fn filtering(&mut self, options: TextureOptions) -> Result<ID3D11SamplerState> {
        if let Some(there) = self.filterings.get(&options) {
            return Ok(there.clone());
        }
        let linear = |filter: TextureFilter, bit: i32| if filter == TextureFilter::Linear { bit } else { 0 };
        let filter = linear(options.minification, D3D11_FILTER_MIN_LINEAR_MAG_MIP_POINT.0)
            | linear(options.magnification, D3D11_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT.0)
            | options.mipmap_mode.map_or(0, |mipmap| linear(mipmap, D3D11_FILTER_MIN_MAG_POINT_MIP_LINEAR.0));
        let wrap = match options.wrap_mode {
            TextureWrapMode::ClampToEdge => D3D11_TEXTURE_ADDRESS_CLAMP,
            TextureWrapMode::Repeat => D3D11_TEXTURE_ADDRESS_WRAP,
            TextureWrapMode::MirroredRepeat => D3D11_TEXTURE_ADDRESS_MIRROR,
        };
        let desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER(filter),
            AddressU: wrap,
            AddressV: wrap,
            AddressW: wrap,
            // Half a level towards the larger mipmap, as in egui_glow: exactly
            // between two, a picture looks soft next to a browser's.
            MipLODBias: if options.mipmap_mode.is_some() { -0.5 } else { 0.0 },
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        let mut sampler = None;
        // SAFETY: `desc` and `sampler` outlive the call.
        unsafe { self.device.device.CreateSamplerState(&desc, Some(&mut sampler))? };
        let sampler = made(sampler)?;
        self.filterings.insert(options, sampler.clone());
        Ok(sampler)
    }

    pub fn free_texture(&mut self, id: TextureId) {
        self.textures.remove(&id);
    }

    /// Hands what was asked of the driver over to the card. Showing a frame
    /// does that too; without one, textures that come and go would pile up.
    pub fn flush(&self) {
        // SAFETY: a plain call on a live interface.
        unsafe { self.device.context.Flush() };
    }

    /// Nothing will be drawn for a while: the driver gives back what it keeps
    /// at hand for the next frames (7 MB with NVIDIA's). Drawing goes on as
    /// before, the first frame a little later.
    pub fn rest(&self) {
        self.flush();
        if let Ok(device) = self.device.device.cast::<IDXGIDevice3>() {
            // SAFETY: a plain call on a live interface.
            unsafe { device.Trim() };
        }
    }

    /// The picture that was drawn last on the surface, before it is shown.
    ///
    /// # Errors
    /// When the driver is out of memory or the card is gone.
    pub fn read(&self, surface: &Surface) -> Result<egui::ColorImage> {
        let context = &self.device.context;
        let [w, h] = surface.size.map(|side| side as usize);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w as u32,
            Height: h as u32,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut copy = None;
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        let mut pixels = Vec::with_capacity(w * h);
        // SAFETY: the copy is as big as the window's picture, and mapped it
        // has `RowPitch` bytes for each of its rows until it is unmapped.
        unsafe {
            self.device.device.CreateTexture2D(&desc, None, Some(&mut copy))?;
            let copy = made(copy)?;
            let picture: ID3D11Texture2D = surface.swap_chain.GetBuffer(0)?;
            context.CopyResource(&copy, &picture);
            context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            for y in 0..h {
                let row: &[[u8; 4]] = std::slice::from_raw_parts(mapped.pData.cast::<u8>().add(y * mapped.RowPitch as usize).cast(), w);
                pixels.extend(row.iter().map(|&[b, g, r, a]| egui::Color32::from_rgba_premultiplied(r, g, b, a)));
            }
            context.Unmap(&copy, 0);
        }
        Ok(egui::ColorImage { size: [w, h], pixels })
    }
}

impl Device {
    fn texture(&self, size: [usize; 2], format: DXGI_FORMAT, mipmaps: bool, pixels: &[u8], filtering: [Option<ID3D11SamplerState>; 1]) -> Result<Texture> {
        // Mipmaps are drawn by the card.
        let (levels, bind, misc) = match mipmaps {
            true => (0, D3D11_BIND_SHADER_RESOURCE | D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_GENERATE_MIPS.0),
            false => (1, D3D11_BIND_SHADER_RESOURCE, 0),
        };
        let desc = D3D11_TEXTURE2D_DESC {
            Width: size[0] as u32,
            Height: size[1] as u32,
            MipLevels: levels,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: misc as u32,
        };
        let row = (size[0] * texel(format)) as u32;
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr().cast(), SysMemPitch: row, SysMemSlicePitch: 0 };
        let (mut texture, mut view) = (None, [None, None]);
        // SAFETY: everything pointed at outlives the calls, and `pixels` has
        // `row` bytes for each of the texture's rows.
        unsafe {
            // (What a texture starts with would have to come for every level.)
            self.device.CreateTexture2D(&desc, (!mipmaps).then_some(&data as *const _), Some(&mut texture))?;
            let texture = made(texture)?;
            if mipmaps {
                self.context.UpdateSubresource(&texture, 0, None, pixels.as_ptr().cast(), row, 0);
            }
            self.device.CreateShaderResourceView(&texture, None, Some(&mut view[0]))?;
            Ok(Texture { texture, view, filtering, size, format, mipmaps, video: None })
        }
    }

    /// Numbers for a shader.
    fn constants(&self, usage: D3D11_USAGE, bytes: &[u8]) -> Result<[Option<ID3D11Buffer>; 1]> {
        let desc = D3D11_BUFFER_DESC { ByteWidth: bytes.len() as u32, Usage: usage, BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32, ..Default::default() };
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: bytes.as_ptr().cast(), ..Default::default() };
        let mut buffer = [None];
        // SAFETY: what is pointed at outlives the call, and `data` points at
        // `ByteWidth` bytes.
        unsafe { self.device.CreateBuffer(&desc, Some(&data), Some(&mut buffer[0]))? };
        Ok(buffer)
    }
}

/// The part of the window's pixels a clip rectangle leaves (as egui_glow's
/// `set_clip_rect` rounds it).
fn scissor([width, height]: [u32; 2], pixels_per_point: f32, clip: egui::Rect) -> RECT {
    let px = |points: f32, from: i32, to: u32| ((pixels_per_point * points).round() as i32).clamp(from, to as i32);
    let (left, top) = (px(clip.min.x, 0, width), px(clip.min.y, 0, height));
    RECT { left, top, right: px(clip.max.x, left, width), bottom: px(clip.max.y, top, height) }
}
