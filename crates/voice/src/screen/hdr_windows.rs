//! A screen in HDR turned into the 8-bit BGRA a share sends, on the graphics card.
//!
//! With HDR on (Windows' "Use HDR", or a game in full screen showing HDR), Desktop
//! Duplication hands over the screen as linear scRGB in half floats
//! (`R16G16B16A16_FLOAT`, 1.0 = 80 nits), whatever format it's asked for. A small shader
//! draws it into a BGRA picture: the screen's SDR content brightness (Settings, Display, HDR)
//! becomes white, as SDR apps look on that screen, brighter highlights stay white, and
//! the sRGB curve is applied. OBS turns an HDR screen into an SDR recording the same way.
#![allow(unsafe_code)]

use std::sync::OnceLock;
use windows::Win32::{
    Devices::Display::{
        DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL, DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
        DISPLAYCONFIG_DEVICE_INFO_HEADER, DISPLAYCONFIG_MODE_INFO, DISPLAYCONFIG_PATH_INFO,
        DISPLAYCONFIG_SDR_WHITE_LEVEL, DISPLAYCONFIG_SOURCE_DEVICE_NAME, DisplayConfigGetDeviceInfo,
        GetDisplayConfigBufferSizes, QDC_ONLY_ACTIVE_PATHS, QueryDisplayConfig,
    },
    Foundation::ERROR_SUCCESS,
    Graphics::{
        Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, Fxc::D3DCompile, ID3DBlob, ID3DInclude},
        Direct3D11::{
            D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
            D3D11_BUFFER_DESC, D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
            D3D11_USAGE_IMMUTABLE, D3D11_VIEWPORT, ID3D11Buffer, ID3D11DepthStencilView, ID3D11Device,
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
cbuffer Scale : register(b0) { float scale; };
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 at = float2((id << 1) & 2, id & 2);
    return float4(at * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}
float4 ps(float4 position : SV_Position) : SV_Target {
    float3 light = saturate(picture.Load(int3(position.xy, 0)).rgb * scale);
    float3 curved = lerp(1.055 * pow(light, 1.0 / 2.4) - 0.055, light * 12.92, step(light, 0.0031308));
    return float4(curved, 1.0);
}
";

/// SDR white where Windows doesn't say: 240 nits, its default for most HDR screens.
const DEFAULT_WHITE: f32 = 3.0;

/// The shaders, compiled once (d3dcompiler_47.dll comes with Windows 10 and later).
fn bytecode() -> Option<&'static (Vec<u8>, Vec<u8>)> {
    static CODE: OnceLock<Option<(Vec<u8>, Vec<u8>)>> = OnceLock::new();
    CODE.get_or_init(|| Some((compile(s!("vs"), s!("vs_4_0"))?, compile(s!("ps"), s!("ps_4_0"))?)))
        .as_ref()
}

fn compile(entry: PCSTR, target: PCSTR) -> Option<Vec<u8>> {
    let mut code: Option<ID3DBlob> = None;
    let mut errors: Option<ID3DBlob> = None;
    // SAFETY: the source is a live string of the length given; the out pointers are locals.
    let compiled = unsafe {
        D3DCompile(
            SHADER.as_ptr().cast(),
            SHADER.len(),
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
        log::warn!("Go Live: the HDR shader didn't compile ({error}) {detail}");
        return None;
    }
    code.map(|blob| blob_bytes(&blob).to_vec())
}

fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: a blob holds `GetBufferSize` bytes at `GetBufferPointer` while it lives.
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }
}

/// How much brighter than 80 nits the screen named `name` (`\\.\DISPLAY1`) shows SDR white.
pub(super) fn sdr_white(name: &[u16; 32]) -> f32 {
    let trimmed = |name: &[u16; 32]| name.split(|&c| c == 0).next().unwrap_or(&[]).to_vec();
    let wanted = trimmed(name);
    // SAFETY: buffers of the sizes Windows asked for, and request packets whose headers give
    // their own size.
    unsafe {
        let (mut paths, mut modes) = (0u32, 0u32);
        if GetDisplayConfigBufferSizes(QDC_ONLY_ACTIVE_PATHS, &mut paths, &mut modes) != ERROR_SUCCESS {
            return DEFAULT_WHITE;
        }
        let mut path_info = vec![DISPLAYCONFIG_PATH_INFO::default(); paths as usize];
        let mut mode_info = vec![DISPLAYCONFIG_MODE_INFO::default(); modes as usize];
        if QueryDisplayConfig(
            QDC_ONLY_ACTIVE_PATHS,
            &mut paths,
            path_info.as_mut_ptr(),
            &mut modes,
            mode_info.as_mut_ptr(),
            None,
        ) != ERROR_SUCCESS
        {
            return DEFAULT_WHITE;
        }
        for path in &path_info[..paths as usize] {
            let mut source = DISPLAYCONFIG_SOURCE_DEVICE_NAME {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SOURCE_NAME,
                    size: size_of::<DISPLAYCONFIG_SOURCE_DEVICE_NAME>() as u32,
                    adapterId: path.sourceInfo.adapterId,
                    id: path.sourceInfo.id,
                },
                viewGdiDeviceName: [0; 32],
            };
            if DisplayConfigGetDeviceInfo(&mut source.header) != 0 || trimmed(&source.viewGdiDeviceName) != wanted {
                continue;
            }
            let mut white = DISPLAYCONFIG_SDR_WHITE_LEVEL {
                header: DISPLAYCONFIG_DEVICE_INFO_HEADER {
                    r#type: DISPLAYCONFIG_DEVICE_INFO_GET_SDR_WHITE_LEVEL,
                    size: size_of::<DISPLAYCONFIG_SDR_WHITE_LEVEL>() as u32,
                    adapterId: path.targetInfo.adapterId,
                    id: path.targetInfo.id,
                },
                SDRWhiteLevel: 0,
            };
            // In thousandths of 80 nits.
            if DisplayConfigGetDeviceInfo(&mut white.header) == 0 && white.SDRWhiteLevel > 0 {
                return white.SDRWhiteLevel as f32 / 1000.0;
            }
        }
    }
    DEFAULT_WHITE
}

/// The shader set up on one screen's Direct3D device.
pub(super) struct Hdr {
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    /// `1 / SDR white`, for the shader.
    scale: ID3D11Buffer,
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
    /// `white`: SDR white, in 80 nits (`sdr_white`).
    pub(super) fn new(device: &ID3D11Device, white: f32) -> Option<Self> {
        let (vertex_code, pixel_code) = bytecode()?;
        let scale = [1.0 / white.max(0.1), 0.0, 0.0, 0.0];
        // SAFETY: compiled bytecode, and a 16-byte constant buffer filled from `scale`.
        unsafe {
            let mut vertex = None;
            device.CreateVertexShader(vertex_code, None, Some(&mut vertex)).ok()?;
            let mut pixel = None;
            device.CreatePixelShader(pixel_code, None, Some(&mut pixel)).ok()?;
            let desc = D3D11_BUFFER_DESC {
                ByteWidth: size_of_val(&scale) as u32,
                Usage: D3D11_USAGE_IMMUTABLE,
                BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                ..Default::default()
            };
            let data = D3D11_SUBRESOURCE_DATA { pSysMem: scale.as_ptr().cast(), ..Default::default() };
            let mut buffer = None;
            device.CreateBuffer(&desc, Some(&data), Some(&mut buffer)).ok()?;
            log::info!("Go Live: the screen is in HDR; turning it into SDR with white at {:.0} nits", white * 80.0);
            Some(Self { vertex: vertex?, pixel: pixel?, scale: buffer?, surfaces: None })
        }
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
            context.PSSetConstantBuffers(0, Some(&[Some(self.scale.clone())]));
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
                D3D11_SDK_VERSION, D3D11_USAGE_STAGING, D3D11CreateDevice,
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

    /// Black, half of SDR white, SDR white and twice it, on a screen showing SDR at 200 nits,
    /// come out as an SDR screen shows them; on Windows' software renderer, so no graphics
    /// card is needed.
    #[test]
    fn an_hdr_screen_comes_out_as_sdr_apps_look_on_it() {
        let white = 2.5;
        let levels = [0.0, 0.5 * white, white, 2.0 * white];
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
            let mut hdr = Hdr::new(&device, white).expect("the shader compiles");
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
