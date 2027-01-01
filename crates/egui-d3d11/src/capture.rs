//! Keeps NVIDIA's clip recorder (ShadowPlay: Instant Replay, recording) from
//! taking RustCord for a game.
//!
//! NVIDIA's drivers load nvspcap64.dll into every program that draws with the
//! graphics card. Through it the recorder gets each frame the program shows,
//! so beside a real game a clip jumped between the game and RustCord. The
//! driver first asks the DLL whether to record this program at all
//! (`QueryShadowPlayDdiShimStatus`), and takes an error as a no. Nothing in
//! NVIDIA's settings lets a program say that itself, so RustCord has its own
//! copy of the DLL in memory answer with one. The file, other programs and
//! recordings of the whole desktop stay as they are.

use std::sync::Once;

use windows::core::{s, w, Result, PCSTR};
use windows::Win32::Foundation::{HMODULE, E_NOTIMPL};
use windows::Win32::System::LibraryLoader::{GetModuleHandleExW, GetProcAddress, LoadLibraryExW, GET_MODULE_HANDLE_EX_FLAG_PIN, LOAD_LIBRARY_SEARCH_SYSTEM32};
use windows::Win32::System::Memory::{VirtualProtect, PAGE_EXECUTE_READWRITE, PAGE_PROTECTION_FLAGS};

/// What the driver asks the DLL first.
const STATUS: PCSTR = s!("QueryShadowPlayDdiShimStatus");
/// `mov eax, 1; ret`: an error, whatever was asked.
const REFUSE: [u8; 6] = [0xB8, 1, 0, 0, 0, 0xC3];

/// Has the recorder leave this program alone. To be called before anything is
/// made on the graphics card: the driver asks as it makes a device. PCs
/// without NVIDIA's driver don't have the DLL, and nothing happens there.
pub fn refuse() {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: the DLL is NVIDIA's own, from System32 only.
        let Ok(dll) = (unsafe { LoadLibraryExW(w!("nvspcap64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32) }) else { return };
        match refuse_in(dll) {
            Ok(()) => log::info!("NVIDIA's clip recorder leaves this window alone"),
            Err(e) => log::warn!("NVIDIA's clip recorder may take this window for a game: {e}"),
        }
    });
}

fn refuse_in(dll: HMODULE) -> Result<()> {
    // SAFETY: the DLL is loaded, and pinned: the driver, which lets go of it
    // until it is gone, can't have it loaded again without the change. The
    // function starts on a 16-byte boundary of its own, so the six bytes are
    // all its, and nothing calls it before there is a device.
    unsafe {
        let mut pinned = HMODULE::default();
        GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_PIN, w!("nvspcap64.dll"), &mut pinned)?;
        let status = GetProcAddress(dll, STATUS).ok_or(E_NOTIMPL)? as *mut u8;
        let mut before = PAGE_PROTECTION_FLAGS::default();
        VirtualProtect(status.cast(), REFUSE.len(), PAGE_EXECUTE_READWRITE, &mut before)?;
        std::ptr::copy_nonoverlapping(REFUSE.as_ptr(), status, REFUSE.len());
        VirtualProtect(status.cast(), REFUSE.len(), before, &mut before)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;

    /// With a device made, the recorder's DLL still says no, and the driver
    /// hasn't put it away. (Without NVIDIA's driver there is nothing to ask.)
    #[test]
    fn the_recorder_is_refused() {
        let device = crate::Device::new().unwrap();
        drop(device);
        // SAFETY: the function takes two pointers to numbers it fills in.
        unsafe {
            if LoadLibraryExW(w!("nvspcap64.dll"), None, LOAD_LIBRARY_SEARCH_SYSTEM32).is_err() {
                return;
            }
            let dll = GetModuleHandleW(w!("nvspcap64.dll")).unwrap();
            let status = GetProcAddress(dll, STATUS).unwrap();
            let status: unsafe extern "system" fn(*mut i32, *mut i32) -> i32 = std::mem::transmute(status);
            let (mut used, mut allowed) = (0, 0);
            assert_eq!((status(&mut used, &mut allowed), used, allowed), (1, 0, 0));
        }
    }
}
