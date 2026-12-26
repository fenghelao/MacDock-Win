//! Structured local logging with bounded, rotating files.

use crate::config::AppPaths;
use crate::error::{AppError, AppResult};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use tracing_subscriber::fmt::MakeWriter;

const MAX_LOG_BYTES: u64 = 5 * 1024 * 1024;
const MAX_LOG_FILES: usize = 3;

#[derive(Clone)]
struct RotatingWriter {
    state: Arc<Mutex<WriterState>>,
}

struct WriterState {
    path: PathBuf,
    file: File,
    bytes: u64,
}

struct WriterGuard {
    state: Arc<Mutex<WriterState>>,
}

impl RotatingWriter {
    fn new(path: PathBuf) -> io::Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new().create(true).append(true).open(&path)?;
        let bytes = file.metadata()?.len();
        Ok(Self {
            state: Arc::new(Mutex::new(WriterState { path, file, bytes })),
        })
    }
}

impl<'a> MakeWriter<'a> for RotatingWriter {
    type Writer = WriterGuard;

    fn make_writer(&'a self) -> Self::Writer {
        WriterGuard {
            state: Arc::clone(&self.state),
        }
    }
}

impl Write for WriterGuard {
    fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("log writer lock poisoned"))?;
        if state.bytes > MAX_LOG_BYTES {
            rotate(&mut state)?;
        }
        let written = state.file.write(buffer)?;
        state.bytes += written as u64;
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| io::Error::other("log writer lock poisoned"))?;
        state.file.flush()
    }
}

fn rotate(state: &mut WriterState) -> io::Result<()> {
    state.file.flush()?;
    for index in (1..MAX_LOG_FILES).rev() {
        let source = rotated_path(&state.path, index - 1);
        let destination = rotated_path(&state.path, index);
        if source.exists() {
            let _ = fs::remove_file(&destination);
            fs::rename(source, destination)?;
        }
    }
    let first = rotated_path(&state.path, 0);
    let _ = fs::remove_file(&first);
    fs::rename(&state.path, first)?;
    state.file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&state.path)?;
    state.bytes = 0;
    Ok(())
}

fn rotated_path(path: &std::path::Path, index: usize) -> PathBuf {
    PathBuf::from(format!("{}.{}", path.display(), index))
}

pub fn redact_path(value: &str) -> String {
    let mut result = value.to_owned();
    if let Some(home) = dirs::home_dir() {
        if let Some(home) = home.to_str() {
            result = result.replace(home, "<home>");
        }
    }
    result
}

pub fn init(paths: &AppPaths, level: &str) -> AppResult<()> {
    paths.ensure_dirs()?;
    let writer = RotatingWriter::new(paths.log_dir.join("listrun.log"))?;
    let filter = tracing_subscriber::EnvFilter::try_new(level)
        .map_err(|error| AppError::InvalidSetting(format!("log filter: {error}")))?;
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .json()
        .with_writer(writer)
        .try_init()
        .map_err(|error| {
            AppError::InvalidSetting(format!("logging already initialized: {error}"))
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redacts_home_directory() {
        if let Some(home) = dirs::home_dir().and_then(|path| path.to_str().map(str::to_owned)) {
            assert_eq!(
                redact_path(&format!(r#"{home}\file.txt"#)),
                r#"<home>\file.txt"#
            );
        }
    }
}
