use std::{fs::File, path::Path, process::Stdio, sync::OnceLock};

use tracing_subscriber::{filter::LevelFilter, filter::Targets, prelude::*};

pub fn init() {
    // Several tests in one process may call this; the first subscriber stays.
    let _ = tracing_subscriber::registry()
        .with(tracing_subscriber::fmt::layer().with_filter(filter()))
        .try_init();
}

/// Logs to standard error, for a worker whose standard output is for Discord Obsidian.
pub fn init_to_stderr() {
    let _ = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_writer(std::io::stderr)
                .with_filter(filter()),
        )
        .try_init();
}

/// Logs to `path`, for a Discord Obsidian started without a console, as from Windows'
/// Explorer. Each start adds to it; see [`open_log`] for one grown past
/// [`LOG_FILE_SIZE`]. Falls back to standard output when the file won't open.
pub fn init_to_file(path: &Path) {
    let Ok(file) = open_log(path) else {
        return init();
    };
    let writer = file.try_clone().map(std::sync::Mutex::new);
    let _ = LOG_FILE.set(file);
    let Ok(writer) = writer else {
        return init();
    };
    let _ = tracing_subscriber::registry()
        .with(
            tracing_subscriber::fmt::layer()
                .with_ansi(false)
                .with_writer(writer)
                .with_filter(filter()),
        )
        .try_init();
}

/// Where a worker Discord Obsidian starts writes its logs: Discord Obsidian's log file, or Discord Obsidian's
/// own standard error.
pub fn for_worker() -> Stdio {
    LOG_FILE
        .get()
        .and_then(|file| file.try_clone().ok())
        .map_or_else(Stdio::inherit, Stdio::from)
}

/// Opens the log at `path` to add to. One past [`LOG_FILE_SIZE`] moves to
/// `*.old.log` first, replacing the one there, so the session before keeps
/// its log beside the new one; one that won't move starts over.
///
/// The size is checked before opening: a file opened to append can't be cut
/// on Windows, which has no right to write anywhere but its end then, and
/// cutting one so failed every start once the log passed the limit, leaving
/// Discord Obsidian without a log.
fn open_log(path: &Path) -> std::io::Result<File> {
    if let Some(directory) = path.parent() {
        let _ = std::fs::create_dir_all(directory);
    }
    if std::fs::metadata(path).is_ok_and(|metadata| metadata.len() > LOG_FILE_SIZE)
        && std::fs::rename(path, path.with_extension("old.log")).is_err()
    {
        File::create(path)?;
    }
    std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
}

static LOG_FILE: OnceLock<File> = OnceLock::new();

const LOG_FILE_SIZE: u64 = 4 << 20;

// Dependency debug logs can contain tokens or message content. Keep them off.
// `OBSIDIAN_LOG=debug` shows Discord Obsidian's own, such as what Go Live's servers say.
fn filter() -> Targets {
    let level = if std::env::var("OBSIDIAN_LOG").is_ok_and(|level| level == "debug") {
        LevelFilter::DEBUG
    } else {
        LevelFilter::INFO
    };
    Targets::new()
        .with_target("obsidian", level)
        .with_target("obsidian_core", level)
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use super::*;

    #[test]
    fn a_full_log_moves_aside_and_the_next_start_still_logs() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("obsidian.log");
        std::fs::write(&path, vec![b'x'; LOG_FILE_SIZE as usize + 1]).unwrap();
        let mut log = open_log(&path).unwrap();
        log.write_all(b"started\n").unwrap();
        drop(log);
        assert_eq!(std::fs::read(&path).unwrap(), b"started\n");
        let old = std::fs::metadata(directory.path().join("obsidian.old.log")).unwrap();
        assert_eq!(old.len(), LOG_FILE_SIZE + 1);
        // One under the limit is added to.
        let mut log = open_log(&path).unwrap();
        log.write_all(b"again\n").unwrap();
        drop(log);
        assert_eq!(std::fs::read(&path).unwrap(), b"started\nagain\n");
    }
}
