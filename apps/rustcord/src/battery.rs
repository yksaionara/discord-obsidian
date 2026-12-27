//! Whether the PC runs on its battery, for Battery Saver (Settings → Process
//! Viewer): asked for only while that is on, once in a while.

use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::time::Duration;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    /// A desktop PC: Battery Saver isn't offered.
    NoBattery,
    PluggedIn,
    OnBattery,
}

/// How often it's asked.
pub const EVERY: Duration = Duration::from_secs(20);

/// Battery Saver is on, and so is the battery.
static SAVING: AtomicBool = AtomicBool::new(false);

pub fn saving() -> bool {
    SAVING.load(Relaxed)
}

/// Whether that changed.
pub fn set_saving(on: bool) -> bool {
    SAVING.swap(on, Relaxed) != on
}

#[cfg(windows)]
pub fn power() -> Power {
    use windows_sys::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
    // SAFETY: Windows fills in the struct it is given.
    let status = unsafe {
        let mut status: SYSTEM_POWER_STATUS = std::mem::zeroed();
        (GetSystemPowerStatus(&mut status) != 0).then_some(status)
    };
    status.map_or(Power::NoBattery, |s| from_windows(s.ACLineStatus, s.BatteryFlag))
}

/// `plug`: 0 unplugged, 1 plugged in, 255 unknown. `battery`: 128 none, 255 unknown.
#[cfg(any(windows, test))]
fn from_windows(plug: u8, battery: u8) -> Power {
    match (plug, battery) {
        (_, 128 | 255) => Power::NoBattery,
        (0, _) => Power::OnBattery,
        _ => Power::PluggedIn,
    }
}

#[cfg(target_os = "linux")]
pub fn power() -> Power {
    from_sysfs(std::path::Path::new("/sys/class/power_supply"))
}

/// The kernel's list of batteries and plugs. (A mouse's or a headset's
/// battery is one too: its scope says "Device".)
#[cfg(any(target_os = "linux", test))]
fn from_sysfs(dir: &std::path::Path) -> Power {
    let mut power = Power::NoBattery;
    for supply in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let read = |name: &str| std::fs::read_to_string(supply.path().join(name)).unwrap_or_default().trim().to_string();
        if read("type") != "Battery" || read("scope") == "Device" {
            continue;
        }
        if read("status") == "Discharging" {
            return Power::OnBattery;
        }
        power = Power::PluggedIn;
    }
    power
}

#[cfg(target_os = "macos")]
pub fn power() -> Power {
    use objc2_core_foundation::{CFArray, CFRetained, CFString, CFType};
    use std::ptr::NonNull;
    #[link(name = "IOKit", kind = "framework")]
    extern "C" {
        fn IOPSCopyPowerSourcesInfo() -> *mut CFType;
        fn IOPSCopyPowerSourcesList(blob: *mut CFType) -> *mut CFArray;
        fn IOPSGetProvidingPowerSourceType(blob: *mut CFType) -> *const CFString;
    }
    // SAFETY: the two "Copy" functions give objects of our own to release,
    // the "Get" one a constant string that isn't.
    unsafe {
        let Some(blob) = NonNull::new(IOPSCopyPowerSourcesInfo()) else { return Power::NoBattery };
        let blob: CFRetained<CFType> = CFRetained::from_raw(blob);
        let blob = CFRetained::as_ptr(&blob).as_ptr();
        let batteries = NonNull::new(IOPSCopyPowerSourcesList(blob)).map_or(0, |list| {
            let list: CFRetained<CFArray> = CFRetained::from_raw(list);
            list.count()
        });
        if batteries == 0 {
            return Power::NoBattery;
        }
        match IOPSGetProvidingPowerSourceType(blob).as_ref().map(|s| s.to_string()).as_deref() {
            Some("Battery Power") => Power::OnBattery,
            _ => Power::PluggedIn,
        }
    }
}

#[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
pub fn power() -> Power {
    Power::NoBattery
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_windows_says() {
        assert_eq!(from_windows(0, 1), Power::OnBattery);
        assert_eq!(from_windows(1, 8), Power::PluggedIn);
        assert_eq!(from_windows(1, 128), Power::NoBattery);
        assert_eq!(from_windows(255, 255), Power::NoBattery);
    }

    #[test]
    fn what_linux_says() {
        let dir = std::env::temp_dir().join(format!("rustcord-power-{}", std::process::id()));
        let supply = |name: &str, files: &[(&str, &str)]| {
            let at = dir.join(name);
            std::fs::create_dir_all(&at).unwrap();
            for (file, text) in files {
                std::fs::write(at.join(file), text).unwrap();
            }
        };
        assert_eq!(from_sysfs(&dir), Power::NoBattery);
        supply("AC", &[("type", "Mains\n"), ("online", "1\n")]);
        supply("mouse", &[("type", "Battery\n"), ("scope", "Device\n"), ("status", "Discharging\n")]);
        assert_eq!(from_sysfs(&dir), Power::NoBattery, "a mouse's battery isn't the PC's");
        supply("BAT0", &[("type", "Battery\n"), ("status", "Full\n")]);
        assert_eq!(from_sysfs(&dir), Power::PluggedIn);
        supply("BAT0", &[("status", "Discharging\n")]);
        assert_eq!(from_sysfs(&dir), Power::OnBattery);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
