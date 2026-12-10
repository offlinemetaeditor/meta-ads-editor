//! Crash reports. The editor's window has no console, so a panic would vanish without
//! a trace: every panic (in any thread) is appended to `crash.log` in the data folder,
//! and the next start shows it once in the Activity log.

use std::io::Write;
use std::path::{Path, PathBuf};

use crate::model;

/// Where panics are written.
pub fn log_path() -> PathBuf {
    model::data_dir().join("crash.log")
}

/// Write every panic to crash.log, then let the default hook print it as before.
pub fn install() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let report = format!(
            "=== {} · mae {} · thread '{}'\n{info}\n\nBacktrace:\n{}\n",
            model::now_string(),
            env!("CARGO_PKG_VERSION"),
            thread.name().unwrap_or("unnamed"),
            std::backtrace::Backtrace::force_capture()
        );
        // Nothing sensible to do if the disk write fails while panicking.
        let _ = append(&log_path(), &report);
        default_hook(info);
    }));
}

fn append(path: &Path, text: &str) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::OpenOptions::new().create(true).append(true).open(path)?.write_all(text.as_bytes())
}

/// A crash not shown yet: a one-line summary of the newest panic, and the file that
/// keeps the full reports. They move to `crash-last.log`, so each is shown once.
pub fn take_unseen() -> Option<(String, PathBuf)> {
    take_unseen_in(&model::data_dir())
}

fn take_unseen_in(dir: &Path) -> Option<(String, PathBuf)> {
    let log = dir.join("crash.log");
    let text = std::fs::read_to_string(&log).ok()?;
    let kept = dir.join("crash-last.log");
    // If the file cannot be moved it is shown again next time, which beats hiding it.
    let kept = if std::fs::rename(&log, &kept).is_ok() { kept } else { log };
    Some((summary(&text), kept))
}

/// "2026-11-13 14:02:11 · panicked at src/gui.rs:1234:5: index out of bounds …"
fn summary(text: &str) -> String {
    let newest = text.rsplit("=== ").next().unwrap_or(text);
    let mut lines = newest.lines().map(str::trim).filter(|l| !l.is_empty());
    let when = lines.next().and_then(|header| header.split(" · ").next()).unwrap_or_default().to_string();
    let message: Vec<&str> = lines.take_while(|l| *l != "Backtrace:").collect();
    model::truncate(&format!("{when} · {}", message.join(" ")), 300)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_newest_report_is_shown_once() {
        let dir = std::env::temp_dir().join(format!("mae-crash-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let log = dir.join("crash.log");
        append(&log, "=== 2026-11-13 10:00:00 · mae 0.1.0 · thread 'main'\npanicked at src/a.rs:1:2:\nfirst\n\nBacktrace:\n   0: a\n").unwrap();
        append(&log, "=== 2026-11-13 11:00:00 · mae 0.1.0 · thread 'saver'\npanicked at src/b.rs:3:4:\nindex out of bounds\n\nBacktrace:\n   0: b\n")
            .unwrap();

        let (line, kept) = take_unseen_in(&dir).unwrap();
        assert_eq!(line, "2026-11-13 11:00:00 · panicked at src/b.rs:3:4: index out of bounds");
        assert!(kept.ends_with("crash-last.log"));
        assert!(std::fs::read_to_string(&kept).unwrap().contains("first"), "every report is kept");
        assert!(take_unseen_in(&dir).is_none(), "shown once");
        std::fs::remove_dir_all(dir).ok();
    }
}
