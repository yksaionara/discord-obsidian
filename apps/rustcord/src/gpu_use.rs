//! How much of the graphics card RustCord and its helpers use, for the
//! Process Viewer: how busy each keeps it, and the graphics memory (VRAM)
//! each holds.
//!
//! - **Windows:** the performance counters Task Manager reads, "GPU Engine"
//!   and "GPU Process Memory".
//! - **Linux:** `/proc/<pid>/fdinfo`, where the kernel's graphics drivers
//!   (AMD, Intel and most others) say what each program uses. NVIDIA's own
//!   driver doesn't, and then there are no figures.
//! - **macOS** has no public way to ask, so there are none either.
//!
//! A reading takes some milliseconds, so it's made on a thread of its own,
//! and only when the page asks for one (once a second while it's open). The
//! thread ends by itself when nothing has asked for a while.

use std::collections::HashMap;
use std::sync::mpsc::{Receiver, Sender};
use std::time::Duration;

/// Without a question for this long, the thread ends.
const IDLE: Duration = Duration::from_secs(10);

/// What one process uses.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GpuUse {
    /// Its share of the graphics card's busiest part (3D, video…), 0–100, as
    /// Task Manager counts it.
    pub busy: f32,
    /// Graphics memory in bytes.
    pub memory: u64,
}

/// Each process's use, by its ID; processes that don't use the card are
/// left out.
pub type Reading = HashMap<u32, GpuUse>;

/// The page's end of the reading thread.
pub struct Watch {
    ask: Sender<Vec<u32>>,
    answers: Receiver<Reading>,
}

impl Watch {
    /// None where the system gives no figures.
    fn start() -> Option<Self> {
        if cfg!(target_os = "macos") {
            return None;
        }
        let (ask, questions) = std::sync::mpsc::channel::<Vec<u32>>();
        let (answer, answers) = std::sync::mpsc::channel();
        let read = move || {
            let Some(mut counters) = Counters::open() else { return };
            while let Ok(mut pids) = questions.recv_timeout(IDLE) {
                // (Only the newest question, should some have piled up.)
                while let Ok(newer) = questions.try_recv() {
                    pids = newer;
                }
                if answer.send(counters.read(&pids)).is_err() {
                    return;
                }
            }
        };
        std::thread::Builder::new().name("gpu-use".into()).spawn(read).ok()?;
        Some(Self { ask, answers })
    }
}

/// Asks `watch` (started when needed) about these processes. The newest
/// answer to an earlier question, once there is one.
pub fn ask(watch: &mut Option<Watch>, pids: Vec<u32>) -> Option<Reading> {
    let answer = watch.as_ref().and_then(|w| w.answers.try_iter().last());
    let asked = watch.as_ref().is_some_and(|w| w.ask.send(pids.clone()).is_ok());
    if !asked {
        *watch = Watch::start();
        if let Some(w) = watch {
            let _ = w.ask.send(pids);
        }
    }
    answer
}

/// The process ID in a counter's instance name, such as
/// `pid_1234_luid_0x00000000_0x0000D5C3_phys_0_eng_0_engtype_3D`.
#[cfg_attr(not(windows), allow(dead_code))]
fn pid_of(instance: &str) -> Option<u32> {
    instance.strip_prefix("pid_")?.split('_').next()?.parse().ok()
}

#[cfg(windows)]
struct Counters {
    /// (A handle, as are the three counters in it.)
    query: isize,
    busy: isize,
    /// Memory on the card, and of the PC's that the card uses (all there is
    /// with graphics built into the processor).
    dedicated: isize,
    shared: isize,
    /// Reused for every reading (8-byte aligned, as the entries need).
    buffer: Vec<u64>,
}

#[cfg(windows)]
impl Counters {
    fn open() -> Option<Self> {
        use windows_sys::Win32::System::Performance::{PdhAddEnglishCounterW, PdhCloseQuery, PdhCollectQueryData, PdhOpenQueryW};
        let mut query = 0isize;
        // SAFETY: a null data source is the live system; `query` is written on success.
        if unsafe { PdhOpenQueryW(std::ptr::null(), 0, &mut query) } != 0 {
            return None;
        }
        let add = |path: &str| {
            let path: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
            let mut counter = 0isize;
            // SAFETY: an open query and a NUL-terminated path.
            (unsafe { PdhAddEnglishCounterW(query, path.as_ptr(), 0, &mut counter) } == 0).then_some(counter)
        };
        let counters = (add(r"\GPU Engine(*)\Utilization Percentage"), add(r"\GPU Process Memory(*)\Dedicated Usage"), add(r"\GPU Process Memory(*)\Shared Usage"));
        let (Some(busy), Some(dedicated), Some(shared)) = counters else {
            // SAFETY: opened above; its counters go with it.
            unsafe { PdhCloseQuery(query) };
            return None;
        };
        // (How busy the card is is counted between two collections.)
        // SAFETY: an open query.
        unsafe { PdhCollectQueryData(query) };
        Some(Self { query, busy, dedicated, shared, buffer: Vec::new() })
    }

    fn read(&mut self, pids: &[u32]) -> Reading {
        use windows_sys::Win32::System::Performance::{PdhCollectQueryData, PDH_FMT_DOUBLE, PDH_FMT_LARGE};
        let mut reading = Reading::new();
        // SAFETY: an open query.
        if unsafe { PdhCollectQueryData(self.query) } != 0 {
            return reading;
        }
        // SAFETY (all three): the format asked for says which field is filled in.
        self.each(self.busy, PDH_FMT_DOUBLE, pids, |pid, value| {
            let used = reading.entry(pid).or_default();
            used.busy = used.busy.max(unsafe { value.doubleValue }.clamp(0.0, 100.0) as f32);
        });
        self.each(self.dedicated, PDH_FMT_LARGE, pids, |pid, value| reading.entry(pid).or_default().memory += unsafe { value.largeValue }.max(0) as u64);
        if reading.values().all(|used| used.memory == 0) {
            self.each(self.shared, PDH_FMT_LARGE, pids, |pid, value| reading.entry(pid).or_default().memory += unsafe { value.largeValue }.max(0) as u64);
        }
        reading.retain(|_, used| *used != GpuUse::default());
        reading
    }

    /// Runs `found` with every value `counter` has for one of `pids`.
    fn each(&mut self, counter: isize, format: u32, pids: &[u32], mut found: impl FnMut(u32, windows_sys::Win32::System::Performance::PDH_FMT_COUNTERVALUE_0)) {
        use windows_sys::Win32::System::Performance::{PdhGetFormattedCounterArrayW, PDH_FMT_COUNTERVALUE_ITEM_W, PDH_MORE_DATA};
        // (Asked again with room for what it says it needs.)
        for _ in 0..3 {
            let mut bytes = (self.buffer.len() * 8) as u32;
            let mut count = 0u32;
            let items = self.buffer.as_mut_ptr().cast::<PDH_FMT_COUNTERVALUE_ITEM_W>();
            // SAFETY: `bytes` is the buffer's size (0: it only answers how much it needs).
            let result = unsafe { PdhGetFormattedCounterArrayW(counter, format, &mut bytes, &mut count, if bytes == 0 { std::ptr::null_mut() } else { items }) };
            if result == PDH_MORE_DATA {
                self.buffer.resize(bytes as usize / 8 + 512, 0);
                continue;
            }
            if result != 0 || self.buffer.is_empty() {
                return;
            }
            // SAFETY: that many entries were written at the buffer's start,
            // their names behind them, and nothing writes to it meanwhile.
            for item in unsafe { std::slice::from_raw_parts(items, count as usize) } {
                // (0 and 1: a valid value, an old and a new one.)
                if item.FmtValue.CStatus > 1 || item.szName.is_null() {
                    continue;
                }
                // SAFETY: a NUL-terminated name in the buffer.
                let name = unsafe {
                    let length = (0..).take_while(|&i| *item.szName.add(i) != 0).count();
                    String::from_utf16_lossy(std::slice::from_raw_parts(item.szName, length))
                };
                if let Some(pid) = pid_of(&name).filter(|pid| pids.contains(pid)) {
                    found(pid, item.FmtValue.Anonymous);
                }
            }
            return;
        }
    }
}

#[cfg(windows)]
impl Drop for Counters {
    fn drop(&mut self) {
        // SAFETY: opened by `open`, closed once.
        unsafe { windows_sys::Win32::System::Performance::PdhCloseQuery(self.query) };
    }
}

/// One of a program's connections to a graphics card, from its `fdinfo`.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
#[derive(Debug, Default, PartialEq)]
struct Client {
    /// The card and the connection's number there: the same one can be open
    /// under several file numbers.
    id: (String, u64),
    /// Nanoseconds each part of the card has worked for it so far.
    engines: Vec<(String, u64)>,
    memory: u64,
}

/// Reads one file of `/proc/<pid>/fdinfo`; None when it isn't a graphics card's.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn client(info: &str) -> Option<Client> {
    let mut client = Client::default();
    let mut known = false;
    // (`drm-total-vram0` on newer kernels, `drm-memory-vram` on older ones;
    // where both are there they say the same.)
    let (mut total, mut older) = (0, 0);
    for line in info.lines() {
        let Some((key, value)) = line.split_once(':') else { continue };
        let value = value.trim();
        let mut words = value.split_whitespace();
        let number = words.next().and_then(|n| n.parse::<u64>().ok());
        let unit = words.next().unwrap_or("");
        let bytes = |n: u64| match unit {
            "KiB" => n * 1024,
            "MiB" => n * 1024 * 1024,
            _ => n,
        };
        if key == "drm-client-id" {
            client.id.1 = number?;
            known = true;
        } else if key == "drm-pdev" {
            client.id.0 = value.to_string();
        } else if let (Some(engine), Some(n), "ns") = (key.strip_prefix("drm-engine-"), number, unit) {
            client.engines.push((engine.to_string(), n));
        } else if let (true, Some(n)) = (key.starts_with("drm-total-vram"), number) {
            total += bytes(n);
        } else if let ("drm-memory-vram", Some(n)) = (key, number) {
            older = bytes(n);
        }
    }
    client.memory = total.max(older);
    known.then_some(client)
}

#[cfg(target_os = "linux")]
struct Counters {
    /// Nanoseconds each part of the card had worked for each process at the
    /// last reading, and when that was.
    before: HashMap<(u32, String), u64>,
    read_at: std::time::Instant,
}

#[cfg(target_os = "linux")]
impl Counters {
    fn open() -> Option<Self> {
        std::path::Path::new("/dev/dri").exists().then(|| Self { before: HashMap::new(), read_at: std::time::Instant::now() })
    }

    fn read(&mut self, pids: &[u32]) -> Reading {
        let elapsed = self.read_at.elapsed().as_nanos().max(1) as f64;
        self.read_at = std::time::Instant::now();
        let mut reading = Reading::new();
        let mut worked: HashMap<(u32, String), u64> = HashMap::new();
        for &pid in pids {
            let mut seen = Vec::new();
            for file in std::fs::read_dir(format!("/proc/{pid}/fdinfo")).into_iter().flatten().flatten() {
                let Some(client) = std::fs::read_to_string(file.path()).ok().and_then(|info| client(&info)) else { continue };
                if seen.contains(&client.id) {
                    continue;
                }
                reading.entry(pid).or_default().memory += client.memory;
                for (engine, ns) in client.engines {
                    *worked.entry((pid, engine)).or_default() += ns;
                }
                seen.push(client.id);
            }
        }
        for (key, ns) in &worked {
            // (Nothing to compare with the first time.)
            let Some(before) = self.before.get(key) else { continue };
            let used = reading.entry(key.0).or_default();
            used.busy = used.busy.max((ns.saturating_sub(*before) as f64 / elapsed * 100.0).min(100.0) as f32);
        }
        self.before = worked;
        reading.retain(|_, used| *used != GpuUse::default());
        reading
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
struct Counters;

#[cfg(not(any(windows, target_os = "linux")))]
impl Counters {
    fn open() -> Option<Self> {
        None
    }

    fn read(&mut self, _pids: &[u32]) -> Reading {
        Reading::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_counters_name_says_whose_it_is() {
        assert_eq!(pid_of("pid_1234_luid_0x00000000_0x0000D5C3_phys_0_eng_0_engtype_3D"), Some(1234));
        assert_eq!(pid_of("pid_77"), Some(77));
        assert_eq!(pid_of("luid_0x00000000_0x0000D5C3_phys_0"), None);
        assert_eq!(pid_of("pid__luid"), None);
    }

    #[test]
    fn a_graphics_cards_file_says_what_was_used() {
        let amd = "pos:\t0\nflags:\t02100002\ndrm-driver:\tamdgpu\ndrm-client-id:\t42\ndrm-pdev:\t0000:0a:00.0\ndrm-total-vram:\t20480 KiB\ndrm-memory-vram:\t20480 KiB\ndrm-memory-gtt: \t2048 KiB\ndrm-engine-gfx:\t1500000 ns\ndrm-engine-dec:\t0 ns\n";
        let read = client(amd).unwrap();
        assert_eq!(read.id, ("0000:0a:00.0".into(), 42));
        assert_eq!(read.memory, 20 * 1024 * 1024);
        assert_eq!(read.engines, vec![("gfx".into(), 1_500_000), ("dec".into(), 0)]);
        // Two kinds of memory on the card count together; how many engines
        // there are isn't time.
        let intel = "drm-client-id: 7\ndrm-pdev: 0000:03:00.0\ndrm-total-vram0: 1 MiB\ndrm-total-vram1: 2 MiB\ndrm-engine-capacity-video: 2\n";
        let read = client(intel).unwrap();
        assert_eq!((read.memory, read.engines.len()), (3 * 1024 * 1024, 0));
        // Any other file.
        assert_eq!(client("pos:\t0\nflags:\t0100002\nmnt_id:\t29\n"), None);
        assert_eq!(client(""), None);
    }

    /// Prints what this test itself uses of the card (nothing, usually), and
    /// that the counters open: `cargo test -p rustcord gpu_use -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn the_counters_of_this_pc() {
        let mut counters = Counters::open().expect("no counters here");
        let pids: Vec<u32> = std::env::var("RUSTCORD_PIDS").unwrap_or_default().split(',').filter_map(|p| p.parse().ok()).collect();
        for _ in 0..4 {
            std::thread::sleep(Duration::from_millis(700));
            let at = std::time::Instant::now();
            let reading = counters.read(&pids);
            println!("{reading:?} in {:?}", at.elapsed());
        }
    }
}
