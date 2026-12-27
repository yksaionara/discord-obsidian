//! Session-scoped external text filters. Discovery never opens a module.
#[cfg(test)]
mod tests;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, Metadata},
    io::Read,
    panic::{catch_unwind, AssertUnwindSafe},
    path::{Path, PathBuf},
};
use wasmi::{
    Config, EnforcedLimits, Engine, Linker, Memory, Module, Store, StoreLimits, StoreLimitsBuilder,
    TypedFunc,
};

const MANIFEST: usize = 64 * 1024;
const MODULE: usize = 1024 * 1024;
const MEMORY: usize = 16 * 1024 * 1024;
const BUDGET: usize = 64 * 1024 * 1024;
const TEXT: usize = 16 * 1024;
const FUEL: u64 = 100_000;

fn plain(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if meta.file_attributes() & 0x400 != 0 {
            return false;
        } // Includes junctions.
    }
    !meta.is_symlink()
}

fn directory(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|m| plain(&m) && m.is_dir())
}

fn read(folder: &Path, name: &str, max: usize) -> Option<Vec<u8>> {
    if !directory(folder.parent()?) || !directory(folder) {
        return None;
    }
    let path = folder.join(name);
    let regular = |m: Metadata| plain(&m) && m.is_file() && m.len() <= max as u64;
    if !regular(path.symlink_metadata().ok()?) {
        return None;
    }
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.custom_flags(0x00200000); // FILE_FLAG_OPEN_REPARSE_POINT
    }
    let file = options.open(path).ok()?;
    if !regular(file.metadata().ok()?) {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(max as u64 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= max).then_some(bytes)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    api_version: u32,
    id: String,
}

fn manifest(folder: &Path) -> Option<String> {
    let m: Manifest = serde_json::from_slice(&read(folder, "manifest.json", MANIFEST)?).ok()?;
    (m.api_version == 1
        && (1..=48).contains(&m.id.len())
        && m.id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_')))
    .then_some(m.id)
}

#[derive(Default)]
pub struct External {
    entries: Vec<Entry>,
    active: usize,
    notice: bool,
    pub scanned: bool,
}

pub struct Entry {
    pub id: String,
    folder: PathBuf,
    pub hash: Option<String>,
    pub pending: bool,
    pub failed: bool,
    pub used: crate::Used,
    guest: Option<Box<Guest>>,
}

impl Entry {
    pub fn enabled(&self) -> bool {
        self.guest.is_some()
    }

    /// The memory the plugin has in its sandbox, in bytes, while it runs.
    pub fn memory(&self) -> Option<usize> {
        self.guest.as_ref().map(|g| g.memory.data_size(&g.store))
    }
}

impl External {
    pub fn take_failure(&mut self) -> bool {
        std::mem::take(&mut self.notice)
    }

    pub fn reload(&mut self, root: &Path) {
        *self = Self {
            scanned: true,
            ..Self::default()
        };
        if !directory(root) {
            return;
        }
        let Ok(files) = fs::read_dir(root) else {
            return;
        };
        for (i, file) in files.take(65).enumerate() {
            // Fail closed if an unseen folder might duplicate an id.
            if i == 64 || file.is_err() {
                self.entries.clear();
                return;
            }
            let Ok(file) = file else { return };
            let folder = file.path();
            if let Some(id) = manifest(&folder) {
                self.entries.push(Entry {
                    id,
                    folder,
                    hash: None,
                    pending: false,
                    failed: false,
                    used: crate::Used::default(),
                    guest: None,
                });
            }
        }
        self.entries.sort_by(|a, b| a.id.cmp(&b.id));
        let mut unique = Vec::new();
        for group in self.entries.chunk_by(|a, b| a.id == b.id) {
            if let [e] = group {
                unique.push(e.folder.clone());
            }
        }
        self.entries.retain(|e| unique.contains(&e.folder));
    }

    pub fn entries(&self) -> &[Entry] {
        &self.entries
    }

    pub fn disable(&mut self, index: usize) {
        if let Some(e) = self.entries.get_mut(index) {
            if e.guest.take().is_some() {
                self.active -= 1;
            }
            e.pending = false;
        }
    }

    /// First click computes a fingerprint. Only a second, explicit confirmation
    /// can instantiate, using the exact buffer checked against that fingerprint.
    pub fn enable(&mut self, index: usize) {
        let Some(e) = self.entries.get_mut(index) else {
            return;
        };
        if e.enabled() {
            return;
        }
        let confirm = std::mem::take(&mut e.pending);
        e.failed = true;
        if self.active >= BUDGET / MEMORY || manifest(&e.folder).as_ref() != Some(&e.id) {
            return;
        }
        let Some(bytes) = read(&e.folder, "plugin.wasm", MODULE) else {
            return;
        };
        let hash = format!("{:x}", Sha256::digest(&bytes));
        let same = e.hash.as_ref() == Some(&hash);
        e.hash = Some(hash);
        if !confirm {
            e.pending = true;
        } else if same {
            let Ok(Some(guest)) = catch_unwind(|| Guest::new(&bytes)) else {
                return;
            };
            e.guest = Some(Box::new(guest));
            self.active += 1;
        } else {
            return;
        }
        e.failed = false;
    }

    pub(super) fn filter(&mut self, edit: bool, text: &mut String) {
        if self.active == 0 || text.is_empty() || text.len() > TEXT {
            return;
        }
        for e in &mut self.entries {
            let Some(g) = &mut e.guest else { continue };
            let Some(hook) = (if edit { g.edit } else { g.send }) else {
                continue;
            };
            let began = std::time::Instant::now();
            let result = catch_unwind(AssertUnwindSafe(|| g.call(hook, text)));
            e.used.since(began);
            match result {
                Ok(Some(())) => continue,
                Ok(None) => g.failures += 1,
                Err(_) => g.failures = 3,
            }
            if g.failures >= 3 {
                e.guest = None;
                self.active -= 1;
                e.failed = true;
                self.notice = true;
            }
        }
    }
}

type Hook = TypedFunc<i32, i64>;
struct Guest {
    store: Store<StoreLimits>,
    memory: Memory,
    send: Option<Hook>,
    edit: Option<Hook>,
    failures: u8,
}

// Store limits apply during instantiation and growth. Check declarations before
// compilation too, including compressed local runs and explicit maxima.
fn preflight(bytes: &[u8]) -> Option<()> {
    use wasmparser::{Parser, Payload::*};
    if bytes.len() > MODULE {
        return None;
    }
    let mut locals = 0u32;
    for payload in Parser::new(0).parse_all(bytes) {
        match payload.ok()? {
            ImportSection(s) if s.count() != 0 => return None,
            StartSection { .. } => return None,
            TypeSection(s) if s.count() > 1024 => return None,
            FunctionSection(s) if s.count() > 2048 => return None,
            GlobalSection(s) if s.count() > 256 => return None,
            ExportSection(s) if s.count() > 64 => return None,
            ElementSection(s) if s.count() > 128 => return None,
            DataSection(s) if s.count() > 128 => return None,
            DataCountSection { count, .. } if count > 128 => return None,
            MemorySection(s) => {
                if s.count() > 1 {
                    return None;
                }
                for memory in s {
                    let m = memory.ok()?;
                    let pages = (MEMORY / 65536) as u64;
                    if m.shared
                        || m.memory64
                        || m.page_size_log2.is_some()
                        || m.initial > pages
                        || m.maximum.is_some_and(|n| n > pages)
                    {
                        return None;
                    }
                }
            }
            TableSection(s) => {
                if s.count() > 1 {
                    return None;
                }
                for table in s {
                    let t = table.ok()?.ty;
                    if t.shared
                        || t.table64
                        || t.initial > 4096
                        || t.maximum.is_some_and(|n| n > 4096)
                    {
                        return None;
                    }
                }
            }
            CodeSectionEntry(body) => {
                if body.range().len() > 65536 {
                    return None;
                }
                for local in body.get_locals_reader().ok()? {
                    locals = locals.checked_add(local.ok()?.0)?;
                    if locals > 16384 {
                        return None;
                    }
                }
            }
            _ => {}
        }
    }
    Some(())
}

impl Guest {
    fn new(bytes: &[u8]) -> Option<Self> {
        preflight(bytes)?;
        let mut config = Config::default();
        config
            .consume_fuel(true)
            .enforced_limits(EnforcedLimits::strict())
            .set_max_recursion_depth(128);
        let engine = Engine::new(&config);
        let module = Module::new(&engine, bytes).ok()?;
        if module.imports().next().is_some() {
            return None;
        }
        let limits = StoreLimitsBuilder::new()
            .instances(1)
            .memories(1)
            .memory_size(MEMORY)
            .tables(1)
            .table_elements(4096)
            .trap_on_grow_failure(true)
            .build();
        let mut store = Store::new(&engine, limits);
        store.limiter(|l| l);
        store.set_fuel(FUEL).ok()?;
        let instance = Linker::new(&engine)
            .instantiate_and_start(&mut store, &module)
            .ok()?;
        let memory = instance.get_memory(&store, "memory")?;
        let send = instance.get_typed_func(&store, "before_send").ok();
        let edit = instance.get_typed_func(&store, "before_edit").ok();
        if send.is_none() && edit.is_none() {
            return None;
        }
        Some(Self {
            store,
            memory,
            send,
            edit,
            failures: 0,
        })
    }

    fn call(&mut self, hook: Hook, text: &mut String) -> Option<()> {
        self.store.set_fuel(FUEL).ok()?;
        self.memory
            .write(&mut self.store, 0, text.as_bytes())
            .ok()?;
        let packed = hook.call(&mut self.store, text.len() as i32).ok()? as u64;
        if packed == 0 {
            return Some(());
        }
        let start = (packed >> 32) as usize;
        let len = packed as u32 as usize;
        if len > TEXT {
            return None;
        }
        let bytes = self
            .memory
            .data(&self.store)
            .get(start..start.checked_add(len)?)?;
        let value = std::str::from_utf8(bytes).ok()?;
        if value.trim().is_empty() || value.encode_utf16().count() > 2000 {
            return None;
        }
        text.clear();
        text.push_str(value);
        Some(())
    }
}
