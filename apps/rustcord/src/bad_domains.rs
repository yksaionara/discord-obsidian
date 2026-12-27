//! Discord's list of harmful websites: scams, false gift and login pages. The
//! "Leaving RustCord" dialog looks a link's site up in it before the link
//! opens, and warns about one that's there.
//!
//! The list is one file for everybody, so asking for it tells Discord nothing
//! about the link. It holds the SHA-256 of each site's name. RustCord asks for
//! it when such a dialog opens, at most once a day and with the ETag of the
//! copy it has, and keeps the first 8 bytes of each hash in its cache folder
//! (350 KB instead of 3 MB).

use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Where Discord's apps download it from.
pub const LIST_URL: &str = "https://cdn.discordapp.com/bad-domains/updated_hashes.json";
/// The most of it that is read (it is 3 MB).
pub const LIST_MAX_BYTES: usize = 32 << 20;
/// How long a saved list is used before it's asked for again.
const FRESH: Duration = Duration::from_secs(24 * 60 * 60);
/// What the saved list starts with; then its ETag on a line, then the hashes'
/// first 8 bytes, in order.
const HEADER: &[u8] = b"RustCord harmful sites\n";

fn file() -> Option<PathBuf> {
    Some(crate::paths::cache_dir()?.join("harmful-sites.bin"))
}

/// The saved list's ETag and its sites, from its file's bytes.
fn read(saved: &[u8]) -> Option<(&str, &[u8])> {
    let rest = saved.strip_prefix(HEADER)?;
    let end = rest.iter().position(|&b| b == b'\n')?;
    Some((std::str::from_utf8(&rest[..end]).ok()?, &rest[end + 1..]))
}

/// The ETag to ask for the list with, and whether it's time to ask.
pub fn saved() -> (Option<String>, bool) {
    let Some(path) = file() else { return (None, true) };
    let Ok(bytes) = std::fs::read(&path) else { return (None, true) };
    let Some((etag, _)) = read(&bytes) else { return (None, true) };
    let fresh = std::fs::metadata(&path).and_then(|m| m.modified()).is_ok_and(|at| at.elapsed().is_ok_and(|age| age < FRESH));
    (Some(etag.to_owned()).filter(|e| !e.is_empty()), !fresh)
}

/// Discord's list as it's saved: the hashes shortened and sorted.
fn shorten(list: &[u8], etag: &str) -> Result<Vec<u8>, String> {
    let hashes: Vec<&str> = serde_json::from_slice(list).map_err(|e| e.to_string())?;
    let mut sites: Vec<u64> = hashes.iter().filter_map(|h| u64::from_str_radix(h.get(..16)?, 16).ok()).collect();
    if sites.is_empty() {
        return Err("the list is empty".into());
    }
    sites.sort_unstable();
    sites.dedup();
    let etag = if etag.contains('\n') { "" } else { etag };
    let mut out = Vec::with_capacity(HEADER.len() + etag.len() + 1 + sites.len() * 8);
    out.extend_from_slice(HEADER);
    out.extend_from_slice(etag.as_bytes());
    out.push(b'\n');
    out.extend(sites.iter().flat_map(|s| s.to_be_bytes()));
    Ok(out)
}

/// Keeps what Discord answered: the list and its ETag, or None when the saved
/// one is still the newest.
pub fn save(list: Option<(&[u8], Option<&str>)>) -> Result<(), String> {
    let path = file().ok_or("there is no cache folder")?;
    let Some((list, etag)) = list else {
        // (Asked for again a day from now.)
        return std::fs::File::options().append(true).open(&path).and_then(|f| f.set_modified(std::time::SystemTime::now())).map_err(|e| e.to_string());
    };
    let bytes = shorten(list, etag.unwrap_or_default())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let partial = path.with_extension("partial");
    std::fs::write(&partial, bytes).and_then(|()| std::fs::rename(&partial, &path)).map_err(|e| e.to_string())
}

/// `host` and the sites it belongs to: a.b.example.com, b.example.com, example.com.
fn sites_of(host: &str) -> impl Iterator<Item = &str> {
    let mut rest = Some(host);
    std::iter::from_fn(move || {
        let now = rest?;
        rest = now.split_once('.').map(|(_, parent)| parent).filter(|p| p.contains('.'));
        Some(now)
    })
}

/// Whether a list as [`shorten`] made it names `host` or a site it belongs to.
fn names(sites: &[u8], host: &str) -> bool {
    let (count, at) = (sites.len() / 8, |i: usize| &sites[i * 8..i * 8 + 8]);
    sites_of(host).any(|site| {
        let hash = Sha256::digest(site.as_bytes());
        let (mut low, mut high) = (0, count);
        while low < high {
            let middle = (low + high) / 2;
            match at(middle).cmp(&hash[..8]) {
                std::cmp::Ordering::Equal => return true,
                std::cmp::Ordering::Less => low = middle + 1,
                std::cmp::Ordering::Greater => high = middle,
            }
        }
        false
    })
}

fn listed_in(file: &Path, host: &str) -> bool {
    std::fs::read(file).is_ok_and(|bytes| read(&bytes).is_some_and(|(_, sites)| names(sites, host)))
}

/// Whether the saved list names `host`, or a site it belongs to.
pub fn lists(host: &str) -> bool {
    file().is_some_and(|f| listed_in(&f, host))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_listed_site_and_what_belongs_to_it_are_found() {
        let list: Vec<String> = ["bad.example", "worse.example", "third.example"].iter().map(|d| format!("{:x}", Sha256::digest(d.as_bytes()))).collect();
        let saved = shorten(&serde_json::to_vec(&list).unwrap(), "\"tag\"").unwrap();
        let (etag, sites) = read(&saved).unwrap();
        assert_eq!((etag, sites.len()), ("\"tag\"", 24));
        for bad in ["bad.example", "login.bad.example", "a.b.worse.example", "third.example"] {
            assert!(names(sites, bad), "{bad}");
        }
        for fine in ["example", "good.example", "notbad.example", "bad.example.org", ""] {
            assert!(!names(sites, fine), "{fine}");
        }
        assert!(!names(&[], "bad.example"));
        assert!(shorten(b"[]", "").is_err() && shorten(b"{", "").is_err());
        assert!(read(b"something else").is_none());
    }
}
