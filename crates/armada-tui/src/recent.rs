//! Directories agents were lately started in, most recent first.

use std::path::{Path, PathBuf};

const KEPT: usize = 20;

fn file() -> Option<PathBuf> {
    Some(PathBuf::from(std::env::var_os("HOME")?).join(".armada/recent"))
}

pub fn read() -> Vec<PathBuf> {
    let text = file().and_then(|f| std::fs::read_to_string(f).ok());
    text.unwrap_or_default()
        .lines()
        .map(PathBuf::from)
        .filter(|dir| dir.is_dir())
        .collect()
}

/// Put a directory at the front. Failing to is not worth mentioning: all it
/// costs is finding the directory by name next time.
pub fn remember(dir: &Path) {
    let Some(file) = file() else { return };
    let mut dirs = read();
    dirs.retain(|d| d != dir);
    dirs.insert(0, dir.to_path_buf());
    dirs.truncate(KEPT);
    let text: String = dirs.iter().map(|d| format!("{}\n", d.display())).collect();
    if let Some(parent) = file.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    let _ = std::fs::write(file, text);
}
