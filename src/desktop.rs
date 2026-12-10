//! Handing things to the desktop: showing a folder in the system's file manager.

use std::path::Path;

/// The program that opens a folder: Explorer, the Finder (`open`), or whatever the Linux
/// desktop opens folders with (`xdg-open`).
pub const FOLDER_OPENER: &str = if cfg!(windows) {
    "explorer"
} else if cfg!(target_os = "macos") {
    "open"
} else {
    "xdg-open"
};

/// Show `dir` in the file manager. The opener runs on its own; a thread collects it when
/// it exits, so no finished process is left behind.
pub fn open_folder(dir: &Path) -> std::io::Result<()> {
    let mut child = std::process::Command::new(FOLDER_OPENER).arg(dir).spawn()?;
    std::thread::spawn(move || child.wait());
    Ok(())
}
