//! NVIDIA's encoder (NVENC), called directly the way Discord's client calls it for Go Live:
//! H.264 at preset P4 with low-latency tuning, a constant bitrate, and a rate-control buffer
//! of a quarter second of the bitrate, renewed with each bitrate change (Discord's log: "NVENC
//! config, codec: H264, latency: Medium, preset: P4, rc_mode: 2, tuning: Some(2), multi_pass:
//! 0, vbv buffer size: 2250000" at 9 Mbit/s). The buffer is what keeps motion sharp: a busy
//! picture takes the bits it needs. Through Media Foundation the same encoder ignores a buffer
//! that size and sends up to two and a half times its bitrate (`gpu_encoder_buffers`); called
//! directly it keeps to it.
//!
//! AV1, when Discord's server picks it for the share (an RTX 40 or later), the way the same
//! log shows: "NVENC config, codec: AV1, latency: Medium, preset: P6, rc_mode: 2, tuning:
//! Some(1), multi_pass: 2", high-quality tuning with a full-resolution second pass, the same
//! quarter-second buffer. Discord's client streams at up to 60 fps; above that the share
//! keeps H.264's single-pass low-latency P4, so 240 fps still keeps up (`nvenc_av1_speed`).
//!
//! Pictures captured on the same graphics card come in as the textures they are (`submit_picture`):
//! the encoder's session is on the capture's device. Others come as NV12 from the processor,
//! like the Media Foundation encoder's, into one of two input buffers: one encodes while the
//! next is converted. Asynchronous mode: each
//! output buffer has an event the GPU sets when its picture is done, so an output is read
//! without waiting when it's ready and left for later when it isn't.
#![allow(unsafe_code)]

#[path = "nvenc_sys.rs"]
mod sys;

use super::{
    capture::gpu::{Device, Picture},
    hardware::{self, CLOSE_WITHIN, Config, Output, PATIENCE, Silence},
};
use std::{
    ffi::c_void,
    mem::ManuallyDrop,
    ops::{Deref, DerefMut},
    sync::Arc,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{CloseHandle, FreeLibrary, HANDLE, HMODULE, WAIT_OBJECT_0, WAIT_TIMEOUT},
    Graphics::{
        Direct3D::D3D_DRIVER_TYPE_UNKNOWN,
        Direct3D11::{D3D11_CREATE_DEVICE_FLAG, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device, ID3D11Texture2D},
        Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1},
    },
    System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    System::Threading::{CreateEventW, WaitForSingleObject},
};
use windows::core::{Interface, s, w};

const UNAVAILABLE: &str = "NVIDIA's encoder is unavailable";
const FAILED: &str = "NVIDIA's encoder failed";
const NVIDIA: u32 = 0x10de;

/// SDK 12.0, which drivers from 522 (October 2022) take.
const API_VERSION: u32 = 12;
const fn struct_version(version: u32) -> u32 {
    API_VERSION | (version << 16) | (0x7 << 28)
}
const FUNCTION_LIST_VER: u32 = struct_version(2);
const OPEN_SESSION_VER: u32 = struct_version(1);
const CONFIG_VER: u32 = struct_version(8) | (1 << 31);
const INITIALIZE_VER: u32 = struct_version(5) | (1 << 31);
const RECONFIGURE_VER: u32 = struct_version(1) | (1 << 31);
const PRESET_CONFIG_VER: u32 = struct_version(4) | (1 << 31);
const PIC_PARAMS_VER: u32 = struct_version(6) | (1 << 31);
const LOCK_BITSTREAM_VER: u32 = struct_version(2);
const LOCK_INPUT_VER: u32 = struct_version(1);
const CREATE_INPUT_VER: u32 = struct_version(1);
const CREATE_BITSTREAM_VER: u32 = struct_version(1);
const EVENT_PARAMS_VER: u32 = struct_version(1);
const REGISTER_RESOURCE_VER: u32 = struct_version(4);
const MAP_INPUT_VER: u32 = struct_version(4);

const fn guid(data1: u32, data2: u16, data3: u16, data4: [u8; 8]) -> sys::GUID {
    sys::GUID { Data1: data1, Data2: data2, Data3: data3, Data4: data4 }
}
const H264: sys::GUID = guid(0x6bc8_2762, 0x4e63, 0x4ca4, [0xaa, 0x85, 0x1e, 0x50, 0xf3, 0x21, 0xf6, 0xbf]);
const AV1: sys::GUID = guid(0x0a35_2289, 0x0aa7, 0x4759, [0x86, 0x2d, 0x5d, 0x15, 0xcd, 0x16, 0xd2, 0x54]);
const PRESET_P4: sys::GUID = guid(0x90a7_b826, 0xdf06, 0x4862, [0xb9, 0xd2, 0xcd, 0x6d, 0x73, 0xa0, 0x86, 0x81]);
/// Discord's AV1 preset ("guid: 0x8e75c279-6299-4ab6-8302-0b215a335cf5").
const PRESET_P6: sys::GUID = guid(0x8e75_c279, 0x6299, 0x4ab6, [0x83, 0x02, 0x0b, 0x21, 0x5a, 0x33, 0x5c, 0xf5]);
const AV1_PROFILE_MAIN: sys::GUID = guid(0x5f2a_39f5, 0xf14e, 0x4f95, [0x9a, 0x9e, 0xb7, 0x6d, 0x56, 0x8f, 0xcf, 0x97]);
/// H.265 is only made here to test watching it.
#[cfg(test)]
const H265: sys::GUID = guid(0x790c_dc88, 0x4522, 0x4d7b, [0x94, 0x25, 0xbd, 0xa9, 0x97, 0x5f, 0x76, 0x03]);
#[cfg(test)]
const H265_PROFILE_MAIN: sys::GUID = guid(0xb514_c39a, 0xb55b, 0x40fa, [0x87, 0x8f, 0xf1, 0x25, 0x3b, 0x4d, 0xfd, 0xec]);
#[cfg(test)]
thread_local! {
    /// Encoders opened on this thread as H.264 make H.265 instead.
    pub(crate) static MAKE_H265: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// The highest frame rate AV1 gets Discord's two-pass high-quality setup at.
const AV1_HIGH_QUALITY_FPS: u32 = 60;
/// Main, as the Media Foundation encoder sends.
const PROFILE_MAIN: sys::GUID = guid(0x60b5_c1d4, 0x67fe, 0x4790, [0x94, 0xd5, 0xc4, 0x72, 0x6d, 0x7b, 0x6e, 0x6d]);

/// Input and output buffers: one picture encodes while the next is converted.
const RING: usize = 2;
/// Textures kept registered: every one a capture's pool goes through, and a few of the pool
/// before it.
const REGISTERED: usize = 10;

type GetMaxVersion = unsafe extern "C" fn(*mut u32) -> sys::NVENCSTATUS;
type CreateInstance = unsafe extern "C" fn(*mut sys::NV_ENCODE_API_FUNCTION_LIST) -> sys::NVENCSTATUS;

fn check(status: sys::NVENCSTATUS) -> Result<(), &'static str> {
    if status == sys::NV_ENC_SUCCESS { Ok(()) } else { Err(FAILED) }
}

/// `check` for setting the encoder up: a refusal is logged with NVIDIA's reason.
fn refused(api: &sys::NV_ENCODE_API_FUNCTION_LIST, session: *mut c_void, what: &str, status: sys::NVENCSTATUS) -> Result<(), &'static str> {
    if status == sys::NV_ENC_SUCCESS {
        return Ok(());
    }
    // SAFETY: the session is open; the driver's text lives as long as it.
    let reason = unsafe {
        api.nvEncGetLastErrorString
            .map(|text| text(session))
            .filter(|text| !text.is_null())
            .map(|text| std::ffi::CStr::from_ptr(text).to_string_lossy().into_owned())
            .unwrap_or_default()
    };
    log::info!("Go Live: NVIDIA's encoder refused {what} (status {status}: {reason})");
    #[cfg(test)]
    eprintln!("NVIDIA's encoder refused {what} (status {status}: {reason})");
    Err(FAILED)
}

/// NVIDIA's encoder; dropping it closes it once the pictures inside are out.
pub(crate) struct Encoder(ManuallyDrop<Open>);

impl Deref for Encoder {
    type Target = Open;
    fn deref(&self) -> &Open {
        &self.0
    }
}

impl DerefMut for Encoder {
    fn deref_mut(&mut self) -> &mut Open {
        &mut self.0
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: Taken only here, and not used any more.
        let mut open = unsafe { ManuallyDrop::take(&mut self.0) };
        if !open.finish(Duration::ZERO) {
            hardware::close_later(open, |open| open.finish(CLOSE_WITHIN));
        }
    }
}

/// An open encoder.
pub(crate) struct Open {
    api: Box<sys::NV_ENCODE_API_FUNCTION_LIST>,
    session: *mut c_void,
    inputs: Vec<sys::NV_ENC_INPUT_PTR>,
    outputs: Vec<sys::NV_ENC_OUTPUT_PTR>,
    /// Set by the GPU when the output buffer of the same index holds its picture.
    done: Vec<HANDLE>,
    /// What the encoder was opened with; `init.encodeConfig` points at `config`.
    init: Box<sys::NV_ENC_INITIALIZE_PARAMS>,
    config: Box<sys::NV_ENC_CONFIG>,
    width: u32,
    height: u32,
    max_bytes: usize,
    /// AV1 rather than H.264.
    pub(crate) av1: bool,
    submitted: usize,
    taken: usize,
    /// The packed NV12 picture, when the driver's rows are wider than the picture's.
    packed: Vec<u8>,
    /// The capture's textures the session knows, the longest unused first.
    registered: Vec<(ID3D11Texture2D, sys::NV_ENC_REGISTERED_PTR)>,
    /// The picture each slot encodes from, kept from being drawn over, and its mapping.
    mapped: [Option<(Arc<Picture>, sys::NV_ENC_INPUT_PTR)>; RING],
    /// The capture's device, when the session is on it.
    shared: Option<Arc<Device>>,
    _device: ID3D11Device,
    library: HMODULE,
    silence: Silence,
}

// SAFETY: what it points at is its own, and NVIDIA's encoder may be called from any thread, one
// at a time.
unsafe impl Send for Open {}

impl Encoder {
    /// NVIDIA's encoder for `config`, H.264 or `av1`, on the first NVIDIA graphics card.
    /// Unavailable without one, or with a driver older than SDK 12.0's (or for AV1, a card
    /// before the RTX 40). On `device`, the capture's, when that's an NVIDIA card's.
    pub(crate) fn new(config: Config, av1: bool, device: Option<&Arc<Device>>) -> Result<Self, &'static str> {
        if !hardware::may_open() {
            return Err(UNAVAILABLE);
        }
        // SAFETY: the library is NVIDIA's encoder API (from System32 only); its two exports
        // have the types the SDK declares, and every structure handed to it has the version
        // the SDK asks for and lives until the call returns.
        unsafe {
            let library = LoadLibraryExW(w!("nvEncodeAPI64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32)
                .map_err(|_| UNAVAILABLE)?;
            let shared = device.filter(|device| device.vendor == NVIDIA).cloned();
            let opened = Open::open(library, config, av1, shared);
            if opened.is_err() {
                let _ = FreeLibrary(library);
            }
            opened.map(|open| Self(ManuallyDrop::new(open)))
        }
    }
}

impl Open {

    unsafe fn open(
        library: HMODULE,
        config: Config,
        av1: bool,
        shared: Option<Arc<Device>>,
    ) -> Result<Self, &'static str> {
        // SAFETY: as `new` says.
        unsafe {
            let max_version: GetMaxVersion =
                std::mem::transmute(GetProcAddress(library, s!("NvEncodeAPIGetMaxSupportedVersion")).ok_or(UNAVAILABLE)?);
            let create: CreateInstance =
                std::mem::transmute(GetProcAddress(library, s!("NvEncodeAPICreateInstance")).ok_or(UNAVAILABLE)?);
            let mut supported = 0;
            check(max_version(&mut supported)).map_err(|_| UNAVAILABLE)?;
            if supported < API_VERSION << 4 {
                log::info!("Go Live: NVIDIA's driver is too old for its encoder to be called directly");
                return Err(UNAVAILABLE);
            }
            let mut api: Box<sys::NV_ENCODE_API_FUNCTION_LIST> = Box::new(std::mem::zeroed());
            api.version = FUNCTION_LIST_VER;
            check(create(&mut *api)).map_err(|_| UNAVAILABLE)?;
            let device = match &shared {
                Some(shared) => shared.device.clone(),
                None => nvidia_device().ok_or(UNAVAILABLE)?,
            };
            let mut open = sys::NV_ENC_OPEN_ENCODE_SESSION_EX_PARAMS {
                version: OPEN_SESSION_VER,
                deviceType: sys::NV_ENC_DEVICE_TYPE_DIRECTX,
                device: device.as_raw(),
                apiVersion: API_VERSION,
                ..std::mem::zeroed()
            };
            let mut session = std::ptr::null_mut();
            check(api.nvEncOpenEncodeSessionEx.ok_or(UNAVAILABLE)?(&mut open, &mut session)).map_err(|_| UNAVAILABLE)?;
            // From here the encoder's Drop closes what was opened.
            let mut encoder = Self {
                api,
                session,
                inputs: Vec::with_capacity(RING),
                outputs: Vec::with_capacity(RING),
                done: Vec::with_capacity(RING),
                init: Box::new(std::mem::zeroed()),
                config: Box::new(std::mem::zeroed()),
                width: config.width,
                height: config.height,
                max_bytes: config.max_bytes,
                av1,
                submitted: 0,
                taken: 0,
                packed: Vec::new(),
                registered: Vec::new(),
                mapped: [None, None],
                shared,
                _device: device,
                library,
                silence: Silence::default(),
            };
            encoder.initialize(config)?;
            Ok(encoder)
        }
    }

    unsafe fn initialize(&mut self, config: Config) -> Result<(), &'static str> {
        // SAFETY: as `new` says; the session is open.
        unsafe {
            let codec = if self.av1 { AV1 } else { H264 };
            #[cfg(test)]
            let codec = if MAKE_H265.get() { H265 } else { codec };
            let high_quality = self.av1 && config.fps <= AV1_HIGH_QUALITY_FPS;
            let (preset_guid, tuning) = if high_quality {
                (PRESET_P6, sys::NV_ENC_TUNING_INFO_HIGH_QUALITY)
            } else {
                (PRESET_P4, sys::NV_ENC_TUNING_INFO_LOW_LATENCY)
            };
            let mut preset: sys::NV_ENC_PRESET_CONFIG = std::mem::zeroed();
            preset.version = PRESET_CONFIG_VER;
            preset.presetCfg.version = CONFIG_VER;
            let status = self.api.nvEncGetEncodePresetConfigEx.ok_or(FAILED)?(
                self.session,
                codec,
                preset_guid,
                tuning,
                &mut preset,
            );
            refused(&self.api, self.session, if self.av1 { "AV1" } else { "preset P4" }, status)?;
            *self.config = preset.presetCfg;
            let encode = &mut *self.config;
            encode.version = CONFIG_VER;
            encode.profileGUID = if self.av1 { AV1_PROFILE_MAIN } else { PROFILE_MAIN };
            encode.gopLength = config.keyframe_interval.max(1);
            // No B-frames: each picture goes out as soon as it's encoded.
            encode.frameIntervalP = 1;
            let rc = &mut encode.rcParams;
            rc.rateControlMode = sys::NV_ENC_PARAMS_RC_CBR;
            rc.averageBitRate = config.bit_rate;
            rc.maxBitRate = config.bit_rate;
            rc.vbvBufferSize = config.buffer_bits;
            rc.vbvInitialDelay = config.buffer_bits;
            rc.multiPass = if high_quality { sys::NV_ENC_TWO_PASS_FULL_RESOLUTION } else { sys::NV_ENC_MULTI_PASS_DISABLED };
            if self.av1 {
                let av1 = &mut encode.encodeCodecConfig.av1Config;
                av1.idrPeriod = config.keyframe_interval.max(1);
                // Every keyframe carries the sequence header, for viewers who join later;
                // OBUs carry their sizes (not Annex B), as DAVE and the packetizer read them.
                av1.set_repeatSeqHdr(1);
                av1.set_outputAnnexBFormat(0);
            } else {
                let h264 = &mut encode.encodeCodecConfig.h264Config;
                h264.idrPeriod = config.keyframe_interval.max(1);
                // Every keyframe carries the stream's parameters, for viewers who join later.
                h264.set_repeatSPSPPS(1);
            }
            #[cfg(test)]
            if MAKE_H265.get() {
                encode.profileGUID = H265_PROFILE_MAIN;
                encode.encodeCodecConfig = preset.presetCfg.encodeCodecConfig;
                let h265 = &mut encode.encodeCodecConfig.hevcConfig;
                h265.idrPeriod = config.keyframe_interval.max(1);
                h265.set_repeatSPSPPS(1);
            }
            *self.init = sys::NV_ENC_INITIALIZE_PARAMS {
                version: INITIALIZE_VER,
                encodeGUID: codec,
                presetGUID: preset_guid,
                encodeWidth: config.width,
                encodeHeight: config.height,
                darWidth: config.width,
                darHeight: config.height,
                frameRateNum: config.fps.max(1),
                frameRateDen: 1,
                enableEncodeAsync: 1,
                enablePTD: 1,
                encodeConfig: &mut *self.config,
                maxEncodeWidth: config.width,
                maxEncodeHeight: config.height,
                tuningInfo: tuning,
                ..std::mem::zeroed()
            };
            let status = self.api.nvEncInitializeEncoder.ok_or(FAILED)?(self.session, &mut *self.init);
            refused(&self.api, self.session, "the share's settings", status)?;
            for _ in 0..RING {
                let mut input = sys::NV_ENC_CREATE_INPUT_BUFFER {
                    version: CREATE_INPUT_VER,
                    width: config.width,
                    height: config.height,
                    bufferFmt: sys::NV_ENC_BUFFER_FORMAT_NV12,
                    ..std::mem::zeroed()
                };
                let status = self.api.nvEncCreateInputBuffer.ok_or(FAILED)?(self.session, &mut input);
                refused(&self.api, self.session, "an input buffer", status)?;
                self.inputs.push(input.inputBuffer);
                let mut output = sys::NV_ENC_CREATE_BITSTREAM_BUFFER {
                    version: CREATE_BITSTREAM_VER,
                    ..std::mem::zeroed()
                };
                let status = self.api.nvEncCreateBitstreamBuffer.ok_or(FAILED)?(self.session, &mut output);
                refused(&self.api, self.session, "an output buffer", status)?;
                self.outputs.push(output.bitstreamBuffer);
                let event = CreateEventW(None, false, false, None).map_err(|_| FAILED)?;
                let mut register = sys::NV_ENC_EVENT_PARAMS {
                    version: EVENT_PARAMS_VER,
                    completionEvent: event.0,
                    ..std::mem::zeroed()
                };
                let status = self.api.nvEncRegisterAsyncEvent.ok_or(FAILED)?(self.session, &mut register);
                if status != sys::NV_ENC_SUCCESS {
                    let _ = CloseHandle(event);
                }
                refused(&self.api, self.session, "a completion event", status)?;
                self.done.push(event);
            }
            log::info!(
                "Go Live: encoding on NVIDIA's encoder directly: {} {}x{}@{}, {}, constant bitrate {} kbit/s, buffer {} kbit",
                if self.av1 { "AV1" } else { "H.264" },
                config.width,
                config.height,
                config.fps,
                if high_quality { "preset P6, high-quality tuning, two passes" } else { "preset P4, low-latency tuning" },
                config.bit_rate / 1000,
                config.buffer_bits / 1000,
            );
            Ok(())
        }
    }

    /// The bitrate and rate-control buffer from the next picture on, without a keyframe.
    pub(crate) fn set_rate(&mut self, bitrate: u32, buffer_bits: u32) -> Result<(), &'static str> {
        let rc = &mut self.config.rcParams;
        if (rc.averageBitRate, rc.vbvBufferSize) == (bitrate, buffer_bits) {
            return Ok(());
        }
        rc.averageBitRate = bitrate;
        rc.maxBitRate = bitrate;
        rc.vbvBufferSize = buffer_bits;
        rc.vbvInitialDelay = buffer_bits;
        // SAFETY: the parameters the encoder was opened with, their configuration changed;
        // `init.encodeConfig` still points at `config`.
        unsafe {
            let mut reconfigure: sys::NV_ENC_RECONFIGURE_PARAMS = std::mem::zeroed();
            reconfigure.version = RECONFIGURE_VER;
            // (A plain copy: the structure is bytes and pointers, none of them owned.)
            reconfigure.reInitEncodeParams = std::ptr::read(&*self.init);
            check(self.api.nvEncReconfigureEncoder.ok_or(FAILED)?(self.session, &mut reconfigure))
        }
    }

    /// Hands in one `length`-byte NV12 picture that `fill` writes. Its output comes from
    /// `take`: the GPU encodes it while the next picture is prepared.
    pub(crate) fn submit(
        &mut self,
        length: usize,
        force_keyframe: bool,
        fill: impl FnOnce(&mut [u8]) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        let (width, height) = (self.width as usize, self.height as usize);
        if self.in_flight() >= RING || length != width * height * 3 / 2 {
            return Err(FAILED);
        }
        let slot = self.submitted % RING;
        // SAFETY: the input buffer is this session's; the driver's pointer holds `pitch`
        // bytes for each of the picture's rows and half as many chroma rows after them, until
        // the unlock below.
        unsafe {
            let mut lock: sys::NV_ENC_LOCK_INPUT_BUFFER = std::mem::zeroed();
            lock.version = LOCK_INPUT_VER;
            lock.inputBuffer = self.inputs[slot];
            check(self.api.nvEncLockInputBuffer.ok_or(FAILED)?(self.session, &mut lock))?;
            let pitch = lock.pitch as usize;
            let filled = if pitch == width {
                fill(std::slice::from_raw_parts_mut(lock.bufferDataPtr.cast::<u8>(), length))
            } else if pitch > width {
                self.packed.resize(length, 0);
                fill(&mut self.packed).map(|()| {
                    let destination = std::slice::from_raw_parts_mut(lock.bufferDataPtr.cast::<u8>(), pitch * height * 3 / 2);
                    for (row, source) in self.packed.chunks_exact(width).enumerate() {
                        destination[row * pitch..row * pitch + width].copy_from_slice(source);
                    }
                })
            } else {
                Err(FAILED)
            };
            let unlocked = check(self.api.nvEncUnlockInputBuffer.ok_or(FAILED)?(self.session, self.inputs[slot]));
            filled.map_err(|_| FAILED)?;
            unlocked?;
            self.encode(self.inputs[slot], pitch as u32, force_keyframe)
        }
    }

    /// Whether pictures on `device` can be handed in as they are.
    pub(crate) fn on(&self, device: &Arc<Device>) -> bool {
        self.shared.as_ref().is_some_and(|shared| Arc::ptr_eq(shared, device))
    }

    /// `submit` for a picture on the session's device ([`Encoder::on`]), encoded from where
    /// it is.
    pub(crate) fn submit_picture(&mut self, picture: &Arc<Picture>, force_keyframe: bool) -> Result<(), &'static str> {
        if self.in_flight() >= RING || picture.size() != (self.width, self.height) || !self.on(&picture.device) {
            return Err(FAILED);
        }
        let slot = self.submitted % RING;
        // SAFETY: an NV12 texture of the session's device, at the size given, kept alive by
        // `registered` until it's unregistered and undisturbed by `mapped` until its output is
        // taken.
        unsafe {
            let resource = match self.registered.iter().position(|(texture, _)| *texture == picture.texture) {
                // (To the back: the ones used stay.)
                Some(at) => {
                    let kept = self.registered.remove(at);
                    let resource = kept.1;
                    self.registered.push(kept);
                    resource
                }
                None => {
                    if self.registered.len() >= REGISTERED {
                        let (_, resource) = self.registered.remove(0);
                        check(self.api.nvEncUnregisterResource.ok_or(FAILED)?(self.session, resource))?;
                    }
                    let mut register: sys::NV_ENC_REGISTER_RESOURCE = std::mem::zeroed();
                    register.version = REGISTER_RESOURCE_VER;
                    register.resourceType = sys::NV_ENC_INPUT_RESOURCE_TYPE_DIRECTX;
                    register.width = self.width;
                    register.height = self.height;
                    register.resourceToRegister = picture.texture.as_raw();
                    register.bufferFormat = sys::NV_ENC_BUFFER_FORMAT_NV12;
                    register.bufferUsage = sys::NV_ENC_INPUT_IMAGE;
                    let status = self.api.nvEncRegisterResource.ok_or(FAILED)?(self.session, &mut register);
                    refused(&self.api, self.session, "a captured picture", status)?;
                    self.registered.push((picture.texture.clone(), register.registeredResource));
                    register.registeredResource
                }
            };
            let mut map: sys::NV_ENC_MAP_INPUT_RESOURCE = std::mem::zeroed();
            map.version = MAP_INPUT_VER;
            map.registeredResource = resource;
            check(self.api.nvEncMapInputResource.ok_or(FAILED)?(self.session, &mut map))?;
            self.mapped[slot] = Some((picture.clone(), map.mappedResource));
            self.encode(map.mappedResource, self.width, force_keyframe)
        }
    }

    /// Lets the picture slot `slot` encoded from go.
    fn unmap(&mut self, slot: usize) {
        if let Some((_, mapping)) = self.mapped[slot].take()
            && let Some(unmap) = self.api.nvEncUnmapInputResource
        {
            // SAFETY: mapped by `submit_picture`, unmapped once.
            unsafe { unmap(self.session, mapping) };
        }
    }

    /// Encodes `input` into the next slot's output buffer.
    ///
    /// # Safety
    /// `input` is a filled NV12 input of this session's, of its size.
    unsafe fn encode(&mut self, input: sys::NV_ENC_INPUT_PTR, pitch: u32, force_keyframe: bool) -> Result<(), &'static str> {
        let slot = self.submitted % RING;
        // SAFETY: as above; the output buffer and event are this session's.
        unsafe {
            let flags = if force_keyframe {
                (sys::NV_ENC_PIC_FLAG_FORCEIDR | sys::NV_ENC_PIC_FLAG_OUTPUT_SPSPPS) as u32
            } else {
                0
            };
            let mut picture = sys::NV_ENC_PIC_PARAMS {
                version: PIC_PARAMS_VER,
                inputWidth: self.width,
                inputHeight: self.height,
                inputPitch: pitch,
                encodePicFlags: flags,
                inputTimeStamp: self.submitted as u64,
                inputBuffer: input,
                outputBitstream: self.outputs[slot],
                completionEvent: self.done[slot].0,
                bufferFmt: sys::NV_ENC_BUFFER_FORMAT_NV12,
                pictureStruct: sys::NV_ENC_PIC_STRUCT_FRAME,
                ..std::mem::zeroed()
            };
            check(self.api.nvEncEncodePicture.ok_or(FAILED)?(self.session, &mut picture))?;
        }
        self.submitted += 1;
        Ok(())
    }

    /// The oldest picture's output: None while it's still being encoded, unless `wait`.
    pub(crate) fn take(&mut self, wait: bool) -> Result<Option<Output>, &'static str> {
        if self.in_flight() == 0 {
            return Ok(None);
        }
        let slot = self.taken % RING;
        let output = self.outputs[slot];
        // SAFETY: the event and bitstream buffer are this session's, the buffer holding the
        // oldest picture handed in; its bytes are read before the unlock.
        let taken = unsafe {
            let asked = Instant::now();
            match WaitForSingleObject(self.done[slot], if wait { PATIENCE.as_millis() as u32 } else { 0 }) {
                WAIT_OBJECT_0 => self.silence.over(true),
                WAIT_TIMEOUT if !wait => return Ok(None),
                WAIT_TIMEOUT => return Err(self.silence.verdict(asked, Instant::now(), FAILED)),
                _ => return Err(FAILED),
            }
            let mut lock: sys::NV_ENC_LOCK_BITSTREAM = std::mem::zeroed();
            lock.version = LOCK_BITSTREAM_VER;
            lock.outputBitstream = output;
            check(self.api.nvEncLockBitstream.ok_or(FAILED)?(self.session, &mut lock))?;
            let size = lock.bitstreamSizeInBytes as usize;
            let picture = if size > self.max_bytes {
                Output::Oversized
            } else {
                let data = std::slice::from_raw_parts(lock.bitstreamBufferPtr.cast::<u8>(), size).to_vec();
                let keyframe = matches!(lock.pictureType, sys::NV_ENC_PIC_TYPE_IDR | sys::NV_ENC_PIC_TYPE_I);
                Output::Picture(data, keyframe)
            };
            check(self.api.nvEncUnlockBitstream.ok_or(FAILED)?(self.session, output))?;
            picture
        };
        self.unmap(slot);
        self.taken += 1;
        if let Output::Picture(data, _) = &taken {
            if self.av1 {
                crate::video_av1::validate_source(data).map_err(|_| FAILED)?;
            } else {
                crate::video::validate_source(data).map_err(|_| FAILED)?;
            }
        }
        Ok(Some(taken))
    }

    /// Pictures handed in whose output hasn't been taken yet.
    pub(crate) fn in_flight(&self) -> usize {
        self.submitted - self.taken
    }

    /// Waits for the pictures inside. False if they don't come out.
    fn finish(&mut self, within: Duration) -> bool {
        while self.in_flight() > 0 {
            // SAFETY: the event is this session's.
            if unsafe { WaitForSingleObject(self.done[self.taken % RING], within.as_millis() as u32) } != WAIT_OBJECT_0 {
                return false;
            }
            self.taken += 1;
        }
        true
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        for slot in 0..RING {
            self.unmap(slot);
        }
        // SAFETY: buffers and session are this encoder's, released once; the library stays
        // loaded until they are.
        unsafe {
            if let Some(unregister) = self.api.nvEncUnregisterResource {
                for (_, resource) in &self.registered {
                    unregister(self.session, *resource);
                }
            }
            if let Some(destroy) = self.api.nvEncDestroyInputBuffer {
                for &input in &self.inputs {
                    destroy(self.session, input);
                }
            }
            if let Some(destroy) = self.api.nvEncDestroyBitstreamBuffer {
                for &output in &self.outputs {
                    destroy(self.session, output);
                }
            }
            for &event in &self.done {
                if let Some(unregister) = self.api.nvEncUnregisterAsyncEvent {
                    let mut params = sys::NV_ENC_EVENT_PARAMS {
                        version: EVENT_PARAMS_VER,
                        completionEvent: event.0,
                        ..std::mem::zeroed()
                    };
                    unregister(self.session, &mut params);
                }
                let _ = CloseHandle(event);
            }
            if let Some(destroy) = self.api.nvEncDestroyEncoder {
                destroy(self.session);
            }
            let _ = FreeLibrary(self.library);
        }
    }
}

/// Whether NVIDIA's encoder takes AV1 on this PC (an RTX 40 or later): opened once, small,
/// the first time a share asks, and remembered.
pub(crate) fn av1_available() -> bool {
    static AVAILABLE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        let config = Config {
            width: 1280,
            height: 720,
            fps: 60,
            bit_rate: 2_000_000,
            max_bytes: crate::screen::MAX_ENCODED_BYTES,
            keyframe_interval: 3600,
            buffer_bits: 500_000,
            tuned: true,
        };
        let available = Encoder::new(config, true, None).is_ok();
        log::info!("Go Live: NVIDIA's encoder {} AV1", if available { "takes" } else { "doesn't take" });
        available
    })
}

/// A Direct3D 11 device on the first NVIDIA graphics card, for the encoder's session.
fn nvidia_device() -> Option<ID3D11Device> {
    // SAFETY: DXGI and Direct3D calls with locals for what they return.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().ok()?;
        let mut index = 0;
        while let Ok(adapter) = factory.EnumAdapters1(index) {
            index += 1;
            let adapter: IDXGIAdapter1 = adapter;
            if adapter.GetDesc1().ok()?.VendorId != NVIDIA {
                continue;
            }
            let mut device = None;
            D3D11CreateDevice(
                &adapter.cast::<windows::Win32::Graphics::Dxgi::IDXGIAdapter>().ok()?,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .ok()?;
            return device;
        }
        None
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// How fast NVIDIA's AV1 encoder runs Discord's setup (and above 60 fps the low-latency
    /// one), and that its pictures are OBUs the packetizer reads:
    /// `cargo test -p voice --lib --release -- --ignored --nocapture nvenc_av1_speed`.
    #[test]
    #[ignore = "needs an NVIDIA RTX 40 or later"]
    fn nvenc_av1_speed() {
        assert!(av1_available());
        for (width, height, fps) in [(1920u32, 1080u32, 60u32), (1920, 1080, 144), (1280, 720, 240), (2560, 1440, 60)] {
            let bit_rate = 9_000_000;
            let config = Config {
                width,
                height,
                fps,
                bit_rate,
                max_bytes: crate::screen::MAX_ENCODED_BYTES,
                keyframe_interval: fps * 60,
                buffer_bits: bit_rate / 4,
                tuned: true,
            };
            let mut encoder = Encoder::new(config, true, None).unwrap();
            let length = (width * height * 3 / 2) as usize;
            let frames = fps * 3;
            let mut keyframes = 0;
            let mut bytes = 0;
            let started = std::time::Instant::now();
            let mut count = |output: Option<Output>| {
                if let Some(Output::Picture(data, keyframe)) = output {
                    keyframes += usize::from(keyframe);
                    bytes += data.len();
                    crate::video_av1::validate_source(&data).unwrap();
                }
            };
            for frame in 0..frames {
                encoder
                    .submit(length, frame == 0, |nv12| {
                        let (luma, chroma) = nv12.split_at_mut((width * height) as usize);
                        for (y, row) in luma.chunks_exact_mut(width as usize).enumerate() {
                            for (x, value) in row.iter_mut().enumerate() {
                                *value = ((x as u32 + y as u32 * 3 + frame * 9) % 200) as u8 + 16;
                            }
                        }
                        chroma.fill(128);
                        Ok(())
                    })
                    .unwrap();
                let wait = encoder.in_flight() > 1;
                count(encoder.take(wait).unwrap());
            }
            while encoder.in_flight() > 0 {
                count(encoder.take(true).unwrap());
            }
            let rate = f64::from(frames) / started.elapsed().as_secs_f64();
            eprintln!(
                "AV1 {width}x{height}@{fps}: {rate:.0} pictures a second encoded (with the CPU filling each), {keyframes} keyframe(s), {:.1} Mbit/s",
                bytes as f64 * 8.0 / (f64::from(frames) / f64::from(fps)) / 1e6
            );
        }
    }

    /// What NVIDIA's encoder, called directly, sends with each rate-control buffer, on the
    /// picture `gpu_encoder_buffers` uses (calm for two seconds, then moving) at 9 Mbit/s:
    /// `cargo test -p voice --lib --release -- --ignored --nocapture nvenc_buffers`.
    #[test]
    #[ignore = "needs an NVIDIA graphics card"]
    fn nvenc_buffers() {
        let (width, height, bit_rate) = (1920u32, 1080u32, 9_000_000u32);
        for fps in [60u32, 144, 240] {
            for (label, buffer_bits) in [
                ("four frames", bit_rate * 4 / fps),
                ("an eighth of a second", bit_rate / 8),
                ("a quarter second (Discord's)", bit_rate / 4),
            ] {
                let config = Config {
                    width,
                    height,
                    fps,
                    bit_rate,
                    max_bytes: crate::screen::MAX_ENCODED_BYTES,
                    keyframe_interval: fps * 60,
                    buffer_bits,
                    tuned: true,
                };
                let mut encoder = Encoder::new(config, false, None).unwrap();
                let length = (width * height * 3 / 2) as usize;
                let frames = fps * 6;
                let mut sizes = Vec::with_capacity(frames as usize);
                let mut count = |output: Option<Output>| {
                    if let Some(Output::Picture(data, _)) = output {
                        sizes.push(data.len());
                    }
                };
                for frame in 0..frames {
                    let moving = if frame < fps * 2 { 0 } else { frame };
                    encoder
                        .submit(length, frame == 0, |nv12| {
                            let (luma, chroma) = nv12.split_at_mut((width * height) as usize);
                            for (y, row) in luma.chunks_exact_mut(width as usize).enumerate() {
                                let base = y as u32 / 6 + moving * 6 / 8;
                                for (x, value) in row.iter_mut().enumerate() {
                                    let detail = ((x as u32 * 7 + y as u32 * 13 + moving * 5) % 23) as u8;
                                    *value = ((base + x as u32 / 8) % 180) as u8 + 16 + detail;
                                }
                                if y % 400 < 200 {
                                    let left = (moving * 9 % width) as usize;
                                    let right = (left + 200).min(width as usize);
                                    row[left..right].fill(235);
                                }
                            }
                            chroma.fill(128);
                            Ok(())
                        })
                        .unwrap();
                    let wait = encoder.in_flight() > 1;
                    count(encoder.take(wait).unwrap());
                }
                while encoder.in_flight() > 0 {
                    count(encoder.take(true).unwrap());
                }
                let bits: Vec<f64> = sizes.iter().map(|&size| size as f64 * 8.0).collect();
                let window = |n: usize| bits.windows(n.min(bits.len())).map(|w| w.iter().sum::<f64>()).fold(0.0, f64::max);
                let second = window(fps as usize) / 1e6;
                let tenth = window((fps / 10) as usize) * 10.0 / 1e6;
                let largest = sizes.iter().copied().max().unwrap_or(0);
                let (mut backlog, mut longest) = (0.0f64, 0.0f64);
                let drained = f64::from(bit_rate) * 1.5 / f64::from(fps);
                for &frame in &bits {
                    backlog = (backlog + frame - drained).max(0.0);
                    longest = longest.max(backlog / (f64::from(bit_rate) * 1.5));
                }
                eprintln!(
                    "{fps} fps, {label}: {} pictures, busiest second {second:.1} Mbit/s, busiest 100 ms {tenth:.1} Mbit/s, largest frame {} KB, longest wait {:.0} ms",
                    sizes.len(),
                    largest / 1024,
                    longest * 1000.0,
                );
            }
        }
    }

    /// How sharp small text gets on a screen that stops scrolling, when every later picture is
    /// a keyframe (viewers asking for one) and when only the first is, then refined: its PSNR and size, picture
    /// by picture:
    /// `cargo test -p voice --lib --release -- --ignored --nocapture nvenc_still_text`.
    #[test]
    #[ignore = "needs an NVIDIA RTX 40 or later and Windows' AV1 extension"]
    fn nvenc_still_text() {
        use crate::video_codec::Codec;
        let (width, height, fps, target) = (1920u32, 1080u32, 120u32, 9_000_000u32);
        // Lines of 8x16 letters made of one-pixel strokes, light on dark, a few rows further
        // down with each `scrolled`.
        let text = |x: u32, y: u32| -> u8 {
            let letter = (x / 8).wrapping_mul(2_654_435_761) ^ (y / 20).wrapping_mul(1_597_334_677);
            let (column, row) = (x % 8, y % 20);
            let stroke = (1..7).contains(&column) && (3..15).contains(&row) && letter >> 28 != 0
                && (letter.rotate_left(7) >> (column + row / 4 * 6)) & 3 == 0;
            if stroke { 220 } else { 40 }
        };
        for av1 in [true, false] {
            for (refined, rate) in [(false, target * 2), (true, target * 2), (true, crate::screen::refining_bitrate(target, fps))] {
                let config = Config {
                    width, height, fps,
                    bit_rate: target * 2,
                    max_bytes: crate::screen::MAX_ENCODED_BYTES,
                    keyframe_interval: fps * 60,
                    buffer_bits: target / 4,
                    tuned: true,
                };
                let mut encoder = Encoder::new(config, av1, None).unwrap();
                let codec = if av1 { Codec::Av1 } else { Codec::H264 };
                let mut decoder = crate::video_decode_windows::Decoder::new(codec, false).unwrap();
                let scrolling = 60;
                let mut report = String::new();
                for frame in 0..scrolling + 12 {
                    if frame == scrolling {
                        encoder.set_rate(rate, target / 4).unwrap();
                    }
                    let scrolled = frame.min(scrolling - 1) * 12;
                    encoder
                        .submit((width * height * 3 / 2) as usize, frame == 0 || frame == scrolling || (frame > scrolling && !refined), |nv12| {
                            let (luma, chroma) = nv12.split_at_mut((width * height) as usize);
                            for (at, value) in luma.iter_mut().enumerate() {
                                *value = text(at as u32 % width, at as u32 / width + scrolled);
                            }
                            chroma.fill(128);
                            Ok(())
                        })
                        .unwrap();
                    let Some(Output::Picture(data, keyframe)) = encoder.take(true).unwrap() else { panic!("no picture") };
                    let mut psnr = f64::NAN;
                    decoder
                        .decode(&data, keyframe, &mut |planes| {
                            let mut error = 0f64;
                            for y in 0..height {
                                let row = &planes.y[y as usize * planes.y_stride..][..width as usize];
                                for (x, value) in row.iter().enumerate() {
                                    error += (f64::from(*value) - f64::from(text(x as u32, y + scrolled))).powi(2);
                                }
                            }
                            psnr = 10.0 * (255.0f64.powi(2) / (error / f64::from(width * height))).log10();
                            Ok(())
                        })
                        .unwrap();
                    if frame + 1 >= scrolling {
                        report += &format!(" {psnr:.1} dB/{} KB", data.len() / 1024);
                    }
                }
                eprintln!("{} {}, given {} Mbit/s:{report}", if av1 { "AV1" } else { "H.264" }, if refined { "refined" } else { "keyframes" }, rate / 1_000_000);
            }
        }
    }

    /// `count` pictures of moving detail, as the encoder makes them for a share at `fps` given
    /// `bit_rate`: with their keyframe flags.
    pub(crate) fn moving_pictures(av1: bool, (width, height): (u32, u32), fps: u32, bit_rate: u32, buffer_bits: u32, count: u32) -> Vec<(Vec<u8>, bool)> {
        let config = Config {
            width,
            height,
            fps,
            bit_rate,
            max_bytes: crate::screen::MAX_ENCODED_BYTES,
            keyframe_interval: fps * 60,
            buffer_bits,
            tuned: true,
        };
        let mut encoder = Encoder::new(config, av1, None).unwrap();
        let length = (width * height * 3 / 2) as usize;
        let mut pictures = Vec::with_capacity(count as usize);
        let mut keep = |output: Option<Output>| {
            if let Some(Output::Picture(data, keyframe)) = output {
                pictures.push((data, keyframe));
            }
        };
        for frame in 0..count {
            encoder
                .submit(length, frame == 0, |nv12| {
                    let (luma, chroma) = nv12.split_at_mut((width * height) as usize);
                    for (y, row) in luma.chunks_exact_mut(width as usize).enumerate() {
                        let base = y as u32 / 6 + frame * 6 / 8;
                        for (x, value) in row.iter_mut().enumerate() {
                            let detail = ((x as u32 * 7 + y as u32 * 13 + frame * 5) % 23) as u8;
                            *value = ((base + x as u32 / 8) % 180) as u8 + 16 + detail;
                        }
                    }
                    chroma.fill(128);
                    Ok(())
                })
                .unwrap();
            let wait = encoder.in_flight() > 1;
            keep(encoder.take(wait).unwrap());
        }
        while encoder.in_flight() > 0 {
            keep(encoder.take(true).unwrap());
        }
        pictures
    }

    /// What a 360 fps share sends when the screen delivers fewer pictures, given its target
    /// and several times that:
    /// `cargo test -p voice --lib --release -- --ignored --nocapture nvenc_fewer_pictures`.
    #[test]
    #[ignore = "needs an NVIDIA graphics card"]
    fn nvenc_fewer_pictures() {
        for av1 in [true, false] {
            for target in [4_000_000u32, 9_000_000] {
                for (delivered, times) in [(120u32, 3u32), (60, 3), (60, 6), (30, 3), (30, 12)] {
                    let sizes: Vec<f64> = moving_pictures(av1, (2560, 1440), 360, target * times, target / 4, delivered * 2)
                        .iter()
                        .map(|(data, _)| data.len() as f64 * 8.0)
                        .collect();
                    let settled = &sizes[delivered as usize..];
                    eprintln!(
                        "{} target {:.0} Mbit/s, {delivered} delivered, given x{times}: {:.2} Mbit/s sent, largest {:.0} kbit of {:.0} on average",
                        if av1 { "AV1" } else { "H.264" },
                        f64::from(target) / 1e6,
                        settled.iter().sum::<f64>() / 1e6,
                        settled.iter().copied().fold(0.0, f64::max) / 1e3,
                        settled.iter().sum::<f64>() / settled.len() as f64 / 1e3,
                    );
                }
            }
        }
    }

    /// A 360 fps share whose screen delivers 60 pictures a second, then all of them, its
    /// bitrate following as the share's does: the encoder takes each new one, and how long the
    /// pictures wait for the pacer:
    /// `cargo test -p voice --lib --release -- --ignored --nocapture nvenc_speeding_up`.
    #[test]
    #[ignore = "needs an NVIDIA graphics card"]
    fn nvenc_speeding_up() {
        let (width, height, fps) = (2560u32, 1440u32, 360u32);
        for av1 in [true, false] {
            for target in [4_000_000u32, 9_000_000] {
                for times in [3u32, 6] {
                    let config = Config {
                        width, height, fps,
                        bit_rate: target,
                        max_bytes: crate::screen::MAX_ENCODED_BYTES,
                        keyframe_interval: fps * 60,
                        buffer_bits: target / 4,
                        tuned: true,
                    };
                    let mut encoder = Encoder::new(config, av1, None).unwrap();
                    let (mut backlog, mut longest) = (0.0f64, 0.0f64);
                    for frame in 0..240u32 {
                        // The rate is noticed eight pictures after the screen speeds up.
                        let slow = frame < 60;
                        let given = if (30..68).contains(&frame) { target * times } else { target };
                        encoder.set_rate(given, target / 4).unwrap();
                        encoder
                            .submit((width * height * 3 / 2) as usize, frame == 0, |nv12| {
                                for (at, value) in nv12[..(width * height) as usize].iter_mut().enumerate() {
                                    *value = ((at as u32 / 8 + frame * 6) % 180) as u8 + 16 + ((at as u32 * 7 + frame * 5) % 23) as u8;
                                }
                                nv12[(width * height) as usize..].fill(128);
                                Ok(())
                            })
                            .unwrap();
                        let Some(Output::Picture(data, _)) = encoder.take(true).unwrap() else { continue };
                        let drained = f64::from(target) * 1.5 / if slow { 60.0 } else { f64::from(fps) };
                        backlog = (backlog + data.len() as f64 * 8.0 - drained).max(0.0);
                        if frame >= 60 {
                            longest = longest.max(backlog / (f64::from(target) * 1.5));
                        }
                    }
                    eprintln!("{} {:.0} Mbit/s, x{times}: taken; pictures wait up to {:.0} ms after speeding up", if av1 { "AV1" } else { "H.264" }, f64::from(target) / 1e6, longest * 1000.0);
                }
            }
        }
    }
}
