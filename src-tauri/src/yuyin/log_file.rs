//! The log file, written so that it survives being deleted.
//!
//! tauri-plugin-log opens the file once and keeps it open. A cleaning app
//! (Tencent Lemon, CleanMyMac) that empties ~/Library/Logs leaves it writing
//! to a file that no longer has a name: the log looked empty for weeks, until
//! the next restart, just when it was needed (2026-12). This looks for the
//! file before each write, and makes it again when it is gone. Names, size
//! and the number of files kept are the plugin's.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use once_cell::sync::OnceCell;

const NAME: &str = "handy";
const MAX_SIZE: u64 = 500_000;
/// Older files kept beside the current one. 500 KB is about two hours of
/// dictation, so one file had lost the morning by the time it was reported.
const KEEP: usize = 5;
/// What is held while the folder isn't known yet (it needs the running app).
const MAX_PENDING: usize = 200_000;

static DIR: OnceCell<PathBuf> = OnceCell::new();

/// Where the log goes; what was logged before this is written then.
pub fn set_dir(dir: PathBuf) {
    let _ = DIR.set(dir);
}

/// The log target for tauri-plugin-log.
pub fn target() -> tauri_plugin_log::fern::Dispatch {
    let writer: Box<dyn Write + Send> = Box::new(LogFile::new(None));
    tauri_plugin_log::fern::Dispatch::new()
        .chain(tauri_plugin_log::fern::Output::writer(writer, "\n"))
}

struct LogFile {
    /// None: the app's log folder, once [`set_dir`] knows it.
    dir: Option<PathBuf>,
    file: Option<File>,
    size: u64,
    pending: Vec<u8>,
}

impl LogFile {
    fn new(dir: Option<PathBuf>) -> Self {
        Self {
            dir,
            file: None,
            size: 0,
            pending: Vec::new(),
        }
    }

    fn write_pending(&mut self, dir: &Path) -> io::Result<()> {
        let path = dir.join(format!("{NAME}.log"));
        if !path.exists() {
            self.file = None;
        }
        if self.file.is_none() {
            self.open(dir, &path)?;
        }
        if self.size > 0 && self.size + self.pending.len() as u64 > MAX_SIZE {
            self.file = None; // Windows can't rename an open file
            archive(dir, &path)?;
            self.open(dir, &path)?;
        }
        if let Some(file) = self.file.as_mut() {
            file.write_all(&self.pending)?;
            self.size += self.pending.len() as u64;
        }
        Ok(())
    }

    fn open(&mut self, dir: &Path, path: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let file = OpenOptions::new().create(true).append(true).open(path)?;
        self.size = file.metadata()?.len();
        self.file = Some(file);
        Ok(())
    }
}

/// Put the full file aside under its date, keeping the newest [`KEEP`].
fn archive(dir: &Path, path: &Path) -> io::Result<()> {
    let stamp = chrono::Local::now().format("%Y-%m-%d_%H-%M-%S");
    fs::rename(path, dir.join(format!("{NAME}_{stamp}.log")))?;
    let mut old: Vec<PathBuf> = fs::read_dir(dir)?
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&format!("{NAME}_")) && n.ends_with(".log"))
        })
        .collect();
    old.sort();
    let extra = old.len().saturating_sub(KEEP);
    for path in &old[..extra] {
        fs::remove_file(path)?;
    }
    Ok(())
}

impl Write for LogFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if self.pending.len() + buf.len() <= MAX_PENDING {
            self.pending.extend_from_slice(buf);
        }
        Ok(buf.len())
    }

    /// Called after every line.
    fn flush(&mut self) -> io::Result<()> {
        let Some(dir) = self.dir.clone().or_else(|| DIR.get().cloned()) else {
            return Ok(());
        };
        if self.pending.is_empty() {
            return Ok(());
        }
        let result = self.write_pending(&dir);
        // A full disk must not make the unwritten lines pile up.
        self.pending.clear();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(log: &mut LogFile, text: &str) {
        log.write_all(text.as_bytes()).unwrap();
        log.write_all(b"\n").unwrap();
        log.flush().unwrap();
    }

    #[test]
    fn a_deleted_log_folder_comes_back() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("logs");
        let mut log = LogFile::new(Some(dir.clone()));
        line(&mut log, "before");
        fs::remove_dir_all(&dir).unwrap();
        line(&mut log, "after");
        assert_eq!(
            fs::read_to_string(dir.join("handy.log")).unwrap(),
            "after\n"
        );
        // Only the file deleted.
        fs::remove_file(dir.join("handy.log")).unwrap();
        line(&mut log, "again");
        assert_eq!(
            fs::read_to_string(dir.join("handy.log")).unwrap(),
            "again\n"
        );
    }

    #[test]
    fn an_existing_log_is_continued() {
        let root = tempfile::tempdir().unwrap();
        fs::write(root.path().join("handy.log"), "old\n").unwrap();
        let mut log = LogFile::new(Some(root.path().to_path_buf()));
        line(&mut log, "new");
        let text = fs::read_to_string(root.path().join("handy.log")).unwrap();
        assert_eq!(text, "old\nnew\n");
    }

    #[test]
    fn full_files_are_set_aside_and_the_oldest_dropped() {
        let root = tempfile::tempdir().unwrap();
        for day in 1..=KEEP {
            fs::write(
                root.path()
                    .join(format!("handy_2026-01-0{day}_00-00-00.log")),
                "x",
            )
            .unwrap();
        }
        fs::write(root.path().join("notes.log"), "not ours").unwrap();
        let mut log = LogFile::new(Some(root.path().to_path_buf()));
        line(&mut log, &"a".repeat(MAX_SIZE as usize / 4 * 3 / 4));
        for _ in 0..8 {
            line(&mut log, &"a".repeat(MAX_PENDING / 2));
        }
        assert!(fs::metadata(root.path().join("handy.log")).unwrap().len() <= MAX_SIZE);
        let names: Vec<String> = fs::read_dir(root.path())
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        let old = names.iter().filter(|n| n.starts_with("handy_")).count();
        assert!(old <= KEEP, "{names:?}");
        assert!(!names.contains(&"handy_2026-01-01_00-00-00.log".to_string()));
        assert!(names.contains(&"notes.log".to_string()));
    }
}
