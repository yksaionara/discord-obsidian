//! CompressToFit's videos: Windows' own transcoder (Media Foundation, through
//! WinRT's MediaTranscoder) reads the file, encodes H.264 video and AAC
//! sound, on the graphics card when it can, and writes an MP4. Nothing is
//! bundled: the codecs are Windows'.

use super::*;
use discord::model::TempFile;
use std::{
    path::{Path, PathBuf},
    sync::{atomic::AtomicU64, Once},
};
use windows::{
    core::{Result, HSTRING},
    Foundation::AsyncActionProgressHandler,
    Media::{
        MediaProperties::{AudioEncodingProperties, MediaEncodingProfile, VideoEncodingQuality},
        Transcoding::MediaTranscoder,
    },
    Storage::StorageFile,
    Win32::System::WinRT::{RoInitialize, RoUninitialize, RO_INIT_MULTITHREADED},
};

/// The sound's bitrate, taken from the budget first.
const AUDIO_BITRATE: u32 = 96_000;

/// Below this, a video would be mush: CompressToFit gives up.
const LOWEST_VIDEO_BITRATE: u32 = 64_000;

/// WinRT on this thread until dropped.
struct Apartment;

impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

fn open(path: &Path) -> Result<StorageFile> {
    StorageFile::GetFileFromPathAsync(&HSTRING::from(path))?.get()
}

/// The video at `path` as an MP4 under `cap` bytes, or None.
pub(super) fn transcode(path: &Path, cap: u64, progress: Arc<AtomicU8>, options: Options) -> Option<Output> {
    unsafe { RoInitialize(RO_INIT_MULTITHREADED).ok()? }
    let _apartment = Apartment;
    let source = open(path).ok()?;
    let props = source
        .Properties()
        .ok()?
        .GetVideoPropertiesAsync()
        .ok()?
        .get()
        .ok()?;
    let seconds = props.Duration().ok()?.Duration as f64 / 10_000_000.0;
    if seconds <= 0.0 {
        return None;
    }
    let input = MediaEncodingProfile::CreateFromFileAsync(&source)
        .ok()?
        .get()
        .ok()?;
    let video = input.Video().ok()?;
    let (w, h) = (video.Width().ok()?, video.Height().ok()?);
    if w == 0 || h == 0 {
        return None;
    }
    let fps = video
        .FrameRate()
        .ok()
        .and_then(|r| Some((r.Numerator().ok()?, r.Denominator().ok()?)))
        .filter(|&(n, d)| n > 0 && d > 0);
    // (No sound track: Audio() has nothing to give.)
    let audio = input.Audio().is_ok();
    // Bits per second for the whole file, with 7 % left for the MP4's own
    // bookkeeping.
    let share = match options.quality { Quality::Best => 0.98, Quality::Balanced => 0.93, Quality::Small => 0.55 };
    let available = cap as f64 * 8.0 / seconds;
    let minimum = LOWEST_VIDEO_BITRATE + if audio { AUDIO_BITRATE } else { 0 };
    let mut budget = ((available * share) as u32).max(minimum.min((available * 0.98) as u32));
    // On the graphics card first; some of those overshoot the bitrate asked
    // for, so the second try (in software) asks for less.
    for hardware in [true, false] {
        if progress.load(Relaxed) == CANCELLED {
            return None;
        }
        let rate = budget.checked_sub(if audio { AUDIO_BITRATE } else { 0 })?;
        if rate < LOWEST_VIDEO_BITRATE {
            return None;
        }
        let out = temp_file()?;
        let dest = open(out.path()).ok()?;
        let result = encode(
            &source,
            &dest,
            (w, h),
            fps,
            options,
            rate,
            audio,
            hardware,
            progress.clone(),
        );
        drop(dest);
        if progress.load(Relaxed) == CANCELLED {
            return None;
        }
        if let Err(e) = result {
            log::info!(
                "CompressToFit: the video didn't convert ({}): {e}",
                if hardware {
                    "graphics card"
                } else {
                    "software"
                }
            );
            continue;
        }
        let size = out.path().metadata().ok()?.len();
        if size > 0 && size < cap {
            return Some(Output {
                data: UploadData::Temporary(Arc::new(out)),
                size,
                extension: "mp4",
            });
        }
        if size >= cap {
            budget = (budget as f64 * 0.9 * cap as f64 / size as f64) as u32;
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn encode(
    source: &StorageFile,
    dest: &StorageFile,
    (w, h): (u32, u32),
    fps: Option<(u32, u32)>,
    options: Options,
    rate: u32,
    audio: bool,
    hardware: bool,
    progress: Arc<AtomicU8>,
) -> Result<()> {
    let profile = MediaEncodingProfile::CreateMp4(VideoEncodingQuality::HD720p)?;
    let video = profile.Video()?;
    // The longer side, for the bitrate there is: more pixels than it can
    // carry only blur.
    let edge = match rate {
        0..=499_999 => 480,
        500_000..=1_499_999 => 854,
        1_500_000..=3_999_999 => 1280,
        _ => 1920,
    };
    let scale = (edge as f64 / w.max(h) as f64).min(options.height as f64 / h as f64).min(1.0);
    // (H.264 wants even sizes.)
    let side = |n: u32| ((n as f64 * scale) as u32 & !1).max(2);
    video.SetWidth(side(w))?;
    video.SetHeight(side(h))?;
    let ceiling = match options.quality { Quality::Best => 20_000_000, Quality::Balanced => 12_000_000, Quality::Small => 2_000_000 };
    video.SetBitrate(rate.min(ceiling))?;
    let most = if rate < 500_000 { options.fps.min(20) } else { options.fps };
    let (n, d) = fps
        .filter(|&(n, d)| u64::from(n) <= u64::from(most) * u64::from(d))
        .unwrap_or((most, 1));
    video.FrameRate()?.SetNumerator(n)?;
    video.FrameRate()?.SetDenominator(d)?;
    if audio {
        profile.SetAudio(&AudioEncodingProperties::CreateAac(
            48_000,
            2,
            AUDIO_BITRATE,
        )?)?;
    } else {
        profile.SetAudio(None::<&AudioEncodingProperties>)?;
    }
    let transcoder = MediaTranscoder::new()?;
    transcoder.SetAlwaysReencode(true)?;
    transcoder.SetHardwareAccelerationEnabled(hardware)?;
    let prepared = transcoder
        .PrepareFileTranscodeAsync(source, dest, &profile)?
        .get()?;
    if !prepared.CanTranscode()? {
        return Err(windows::core::Error::from_hresult(
            windows::Win32::Foundation::E_FAIL,
        ));
    }
    let action = prepared.TranscodeAsync()?;
    action.SetProgress(&AsyncActionProgressHandler::<f64>::new(
        move |op, percent| {
            if progress.load(Relaxed) == CANCELLED {
                if let Some(op) = op {
                    let _ = op.Cancel();
                }
            } else {
                // (CANCELLED is the largest value, so this never undoes a
                // cancel.)
                progress.fetch_max((*percent as u8).min(99), Relaxed);
            }
            Ok(())
        },
    ))?;
    action.get()
}

/// The folder of RustCord's converted videos, in the system's temporary
/// folder.
fn temp_dir() -> PathBuf {
    std::env::temp_dir().join("RustCord-compress")
}

/// A new empty file for a converted video. It is deleted once the upload
/// lets go of it; the first time, copies a crash left there more than a day
/// ago go too.
fn temp_file() -> Option<TempFile> {
    static SWEPT: Once = Once::new();
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let dir = temp_dir();
    std::fs::create_dir_all(&dir).ok()?;
    SWEPT.call_once(|| sweep(&dir, Duration::from_secs(24 * 60 * 60)));
    for _ in 0..16 {
        let path = dir.join(format!(
            "{}-{}.mp4",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(_) => return Some(TempFile::new(path)),
            // (A crashed RustCord had the same process id.)
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                log::warn!("CompressToFit: couldn't make a file for the video: {e}");
                return None;
            }
        }
    }
    None
}

/// Delete the files in `dir` older than `age`.
fn sweep(dir: &Path, age: Duration) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let old = entry
            .metadata()
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .is_some_and(|a| a > age);
        if old {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn temp_files_are_new_and_go_away() {
        let (a, b) = (temp_file().unwrap(), temp_file().unwrap());
        assert_ne!(a.path(), b.path());
        let path = a.path().to_path_buf();
        assert!(path.exists());
        drop(a);
        assert!(!path.exists());
    }

    /// Set RUSTCORD_TEST_CLIP to a video bigger than 1 MiB.
    #[test]
    #[ignore = "needs a video file and Windows' codecs"]
    fn local_clip() {
        let clip = std::env::var_os("RUSTCORD_TEST_CLIP").unwrap();
        let out = transcode(Path::new(&clip), MB, Arc::new(AtomicU8::new(0)), Options::from_settings(&Default::default())).unwrap();
        assert!(out.size < MB);
        let UploadData::Temporary(file) = out.data else {
            panic!("a video goes to a file")
        };
        let path = file.path().to_path_buf();
        assert_eq!(path.metadata().unwrap().len(), out.size);
        drop(file);
        assert!(!path.exists());
    }
}
