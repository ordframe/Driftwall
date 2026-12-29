//! What Driftwall remembers between runs, in `%LOCALAPPDATA%\Driftwall`.

use std::io::Write;
use std::path::{Path, PathBuf};

/// The wallpaper that `run` loads.
const CURRENT: &str = "wallpaper.txt";
/// Exists while a wallpaper has not proven itself yet, and after it hung the GPU.
/// If the program or the PC goes down, the file stays.
const SUSPECT: &str = "suspect.txt";
const LOG: &str = "log.txt";

fn file(name: &str) -> Option<PathBuf> {
    let folder = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("Driftwall");
    std::fs::create_dir_all(&folder).ok()?;
    Some(folder.join(name))
}

fn read(name: &str) -> Option<PathBuf> {
    let text = std::fs::read_to_string(file(name)?).ok()?;
    (!text.trim().is_empty()).then(|| PathBuf::from(text.trim()))
}

fn write(name: &str, folder: &Path) {
    if let Some(file) = file(name) {
        let _ = std::fs::File::create(file).and_then(|mut f| {
            f.write_all(folder.to_string_lossy().as_bytes())?;
            // It must be on the disk before the wallpaper can take the PC down.
            f.sync_all()
        });
    }
}

pub fn current() -> Option<PathBuf> {
    read(CURRENT)
}

pub fn set_current(folder: &Path) {
    write(CURRENT, folder);
}

pub fn suspect() -> Option<PathBuf> {
    read(SUSPECT)
}

pub fn set_suspect(folder: &Path) {
    write(SUSPECT, folder);
}

pub fn clear_suspect() {
    if let Some(file) = file(SUSPECT) {
        let _ = std::fs::remove_file(file);
    }
}

/// A fresh log for every start, so it never grows for long.
pub fn log() -> Option<std::fs::File> {
    std::fs::File::create(file(LOG)?).ok()
}

pub fn log_tail() -> String {
    let text = file(LOG).and_then(|f| std::fs::read_to_string(f).ok());
    text.unwrap_or_default().trim().to_string()
}

/// Watches over a wallpaper until it has run long enough.
pub struct Trial {
    folder: Option<PathBuf>,
    frames_left: u32,
    marked: bool,
}

impl Trial {
    /// Visible seconds until a wallpaper counts as harmless.
    const SECONDS: u32 = 10;

    pub fn new(folder: Option<PathBuf>, fps: u32) -> Self {
        Self {
            // The built-in scene needs no trial.
            frames_left: if folder.is_some() {
                fps * Self::SECONDS
            } else {
                0
            },
            folder,
            marked: false,
        }
    }

    pub fn before_frame(&mut self) {
        if let (true, Some(folder)) = (self.frames_left > 0 && !self.marked, &self.folder) {
            set_suspect(folder);
            self.marked = true;
        }
    }

    pub fn after_frame(&mut self) {
        self.frames_left = self.frames_left.saturating_sub(1);
        if self.frames_left == 0 {
            self.pause();
        }
    }

    /// Nothing is drawn now, so a crash or shutdown is not the wallpaper's fault.
    pub fn pause(&mut self) {
        if std::mem::take(&mut self.marked) {
            clear_suspect();
        }
    }

    pub fn failed(&mut self) {
        if let Some(folder) = &self.folder {
            set_suspect(folder);
        }
        self.marked = false;
    }
}
