//! A screen in HDR turned into the 8-bit BGRA a share sends, on the graphics card.
//!
//! With HDR on (Windows' "Use HDR", or a game in full screen showing HDR), Desktop
//! Duplication hands over some pictures as linear scRGB in half floats
//! (`R16G16B16A16_FLOAT`, 1.0 = 80 nits) and the rest in BGRA, whatever format it's asked
//! for: on a desktop, each picture where only the pointer moved comes in half floats. A small
//! shader draws them into BGRA exactly as Windows makes its own BGRA pictures of the screen
//! (each channel clipped at 1.0, then the sRGB curve), so the two kinds match and a share
//! doesn't flicker between them.
#![allow(unsafe_code)]

use std::sync::OnceLock;
use windows::Win32::{
    Graphics::{
        Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Fxc::D3DCompile, ID3DBlob, ID3DInclude},
        Direct3D11::{
            D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC,
            D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11DepthStencilView, ID3D11Device,
            ID3D11DeviceContext, ID3D11InputLayout, ID3D11PixelShader, ID3D11RenderTargetView,
            ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
        },
        Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_SAMPLE_DESC},
    },
};
use windows::core::{PCSTR, s};

/// A full-screen triangle, and each of its pixels from the scRGB picture.
const SHADER: &str = r"
Texture2D<float4> picture : register(t0);
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 at = float2((id << 1) & 2, id & 2);
    return float4(at * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}
float4 ps(float4 position : SV_Position) : SV_Target {
    float3 light = saturate(picture.Load(int3(position.xy, 0)).rgb);
    float3 curved = lerp(1.055 * pow(light, 1.0 / 2.4) - 0.055, light * 12.92, step(light, 0.0031308));
    return float4(curved, 1.0);
}
";

/// The shaders, compiled once (d3dcompiler_47.dll comes with Windows 10 and later).
fn bytecode() -> Option<&'static (Vec<u8>, Vec<u8>)> {
    static CODE: OnceLock<Option<(Vec<u8>, Vec<u8>)>> = OnceLock::new();
    CODE.get_or_init(|| Some((compile(SHADER, s!("vs"), s!("vs_4_0"))?, compile(SHADER, s!("ps"), s!("ps_4_0"))?)))
        .as_ref()
}

/// `source`'s function `entry` compiled for `target`.
pub(super) fn compile(source: &str, entry: PCSTR, target: PCSTR) -> Option<Vec<u8>> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source is a live string of the length given; the out pointers are locals.
    let compiled = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            PCSTR::null(),
            None,
            None::<&ID3DInclude>,
            entry,
            target,
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(error) = compiled {
        let detail = errors.map(|blob| String::from_utf8_lossy(blob_bytes(&blob)).into_owned()).unwrap_or_default();
        log::warn!("Go Live: a shader didn't compile ({error}) {detail}");
        return None;
    }
    code.map(|blob| blob_bytes(&blob).to_vec())
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: a blob holds `GetBufferSize` bytes at `GetBufferPointer` while it lives.
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }
}

/// The shader set up on one screen's Direct3D device.
pub(super) struct Hdr {
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    surfaces: Option<Surfaces>,
}

/// For one size: the picture copied where the shader can read it, and the BGRA picture drawn.
struct Surfaces {
    size: (u32, u32),
    source: ID3D11Texture2D,
    source_view: ID3D11ShaderResourceView,
    target: ID3D11Texture2D,
    target_view: ID3D11RenderTargetView,
}

impl Hdr {
    pub(super) fn new(device: &ID3D11Device) -> Option<Self> {
        let (vertex_code, pixel_code) = bytecode()?;
        let (mut vertex, mut pixel) = (None, None);
        // SAFETY: compiled bytecode, and locals for the shaders.
        unsafe {
            device.CreateVertexShader(vertex_code, None, Some(&mut vertex)).ok()?;
            device.CreatePixelShader(pixel_code, None, Some(&mut pixel)).ok()?;
        }
        log::info!("Go Live: the screen is in HDR; its half-float pictures are turned into BGRA as Windows does");
        Some(Self { vertex: vertex?, pixel: pixel?, surfaces: None })
    }

    /// Draws `picture` (scRGB) as BGRA, into a texture of this converter's that holds it until
    /// the next call.
    pub(super) fn convert(
        &mut self,
        device: &ID3D11Device,
        context: &ID3D11DeviceContext,
        picture: &ID3D11Texture2D,
        size: (u32, u32),
    ) -> Option<ID3D11Texture2D> {
        if self.surfaces.as_ref().is_none_or(|surfaces| surfaces.size != size) {
            self.surfaces = None;
            self.surfaces = Some(Surfaces::new(device, size)?);
        }
        let surfaces = self.surfaces.as_ref()?;
        let viewport = D3D11_VIEWPORT {
            Width: size.0 as f32,
            Height: size.1 as f32,
            MaxDepth: 1.0,
            ..Default::default()
        };
        // SAFETY: resources of this device, of the same size and format for the copy; the
        // views bound for the draw are unbound after it.
        unsafe {
            context.CopyResource(&surfaces.source, picture);
            context.OMSetRenderTargets(Some(&[Some(surfaces.target_view.clone())]), None::<&ID3D11DepthStencilView>);
            context.RSSetViewports(Some(&[viewport]));
            context.IASetInputLayout(None::<&ID3D11InputLayout>);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.pixel, None);
            context.PSSetShaderResources(0, Some(&[Some(surfaces.source_view.clone())]));
            context.Draw(3, 0);
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
        }
        Some(surfaces.target.clone())
    }
}

impl Surfaces {
    fn new(device: &ID3D11Device, (width, height): (u32, u32)) -> Option<Self> {
        let texture = |format, bind: i32| {
            let desc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: format,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: bind as u32,
                CPUAccessFlags: 0,
                MiscFlags: 0,
            };
            let mut texture = None;
            // SAFETY: a valid description and a local for the new texture.
            unsafe { device.CreateTexture2D(&desc, None, Some(&mut texture)) }.ok()?;
            texture
        };
        let source = texture(DXGI_FORMAT_R16G16B16A16_FLOAT, D3D11_BIND_SHADER_RESOURCE.0)?;
        let target = texture(DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET.0)?;
        let (mut source_view, mut target_view) = (None, None);
        // SAFETY: views of textures made above with the matching bind flags.
        unsafe {
            device.CreateShaderResourceView(&source, None, Some(&mut source_view)).ok()?;
            device.CreateRenderTargetView(&target, None, Some(&mut target_view)).ok()?;
        }
        Some(Self { size: (width, height), source, source_view: source_view?, target, target_view: target_view? })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::{
        Foundation::HMODULE,
        Graphics::{
            Direct3D::D3D_DRIVER_TYPE_WARP,
            Direct3D11::{
                D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
                D3D11_SDK_VERSION, D3D11_SUBRESOURCE_DATA, D3D11_USAGE_STAGING, D3D11CreateDevice,
            },
            Dxgi::IDXGIAdapter,
        },
    };

    /// A half float, for the plain values below.
    fn half(value: f32) -> u16 {
        if value == 0.0 {
            return 0;
        }
        let bits = value.to_bits();
        let exponent = ((bits >> 23) & 0xff) as i32 - 127 + 15;
        ((exponent as u32) << 10 | (bits >> 13) & 0x3ff) as u16
    }

    /// Black, half of 80 nits, 80 nits and twice it come out as Windows' own BGRA pictures of
    /// an HDR screen have them (on this PC's: 0.969 as 252, 2.04 as 255); on Windows' software
    /// renderer, so no graphics card is needed.
    #[test]
    fn an_hdr_screen_comes_out_as_windows_shows_it_in_bgra() {
        let levels = [0.0, 0.5, 1.0, 2.0];
        let pixels: Vec<u16> = levels.iter().flat_map(|&level| [half(level), half(level), half(level), half(1.0)]).collect();
        // SAFETY: a software device, textures made from valid descriptions and data that
        // outlives the calls, and a mapping read within its size and unmapped.
        unsafe {
            let (mut device, mut context) = (None, None);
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
            .unwrap();
            let (device, context) = (device.unwrap(), context.unwrap());
            let desc = D3D11_TEXTURE2D_DESC {
                Width: 4,
                Height: 1,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_R16G16B16A16_FLOAT,
                SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                Usage: D3D11_USAGE_DEFAULT,
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
                ..Default::default()
            };
            let data = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr().cast(), SysMemPitch: 32, SysMemSlicePitch: 0 };
            let mut picture = None;
            device.CreateTexture2D(&desc, Some(&data), Some(&mut picture)).unwrap();
            let mut hdr = Hdr::new(&device).expect("the shader compiles");
            let converted = hdr.convert(&device, &context, &picture.unwrap(), (4, 1)).unwrap();
            let read = D3D11_TEXTURE2D_DESC {
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..desc
            };
            let mut staging = None;
            device.CreateTexture2D(&read, None, Some(&mut staging)).unwrap();
            let staging = staging.unwrap();
            context.CopyResource(&staging, &converted);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).unwrap();
            let out = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), 16).to_vec();
            context.Unmap(&staging, 0);
            // BGRA: black, sRGB's 0.5 (188), white, and a highlight held at white.
            assert_eq!(&out[0..4], &[0, 0, 0, 255]);
            assert!(out[4..7].iter().all(|&c| c.abs_diff(188) <= 1), "{out:?}");
            assert_eq!(&out[8..16], &[255; 8]);
        }
    }
}
