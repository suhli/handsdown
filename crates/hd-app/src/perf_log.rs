use parking_lot::Mutex;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Instant;
use tracing_subscriber::fmt::MakeWriter;

const MAX_LOG_FILE_BYTES: u64 = 5 * 1024 * 1024; // 5 MiB bounded log rotation
const SLOW_UI_THRESHOLD_MS: f64 = 16.0;
const SLOW_BG_THRESHOLD_MS: f64 = 400.0;

static LOG_FILE_PATH: OnceLock<PathBuf> = OnceLock::new();

pub fn log_file_path() -> PathBuf {
    LOG_FILE_PATH
        .get_or_init(|| hd_core::AppConfig::data_dir().join("logs").join("handsdown.log"))
        .clone()
}

struct SharedFileWriter {
    file: Arc<Mutex<Option<File>>>,
    echo_stderr: bool,
}

impl Clone for SharedFileWriter {
    fn clone(&self) -> Self {
        Self {
            file: Arc::clone(&self.file),
            echo_stderr: self.echo_stderr,
        }
    }
}

impl Write for SharedFileWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if let Some(ref mut f) = *self.file.lock() {
            let _ = f.write_all(buf);
        }
        if self.echo_stderr {
            let _ = io::stderr().write_all(buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(ref mut f) = *self.file.lock() {
            let _ = f.flush();
        }
        if self.echo_stderr {
            let _ = io::stderr().flush();
        }
        Ok(())
    }
}

struct TeeMakeWriter {
    file: Arc<Mutex<Option<File>>>,
    echo_stderr: bool,
}

impl<'a> MakeWriter<'a> for TeeMakeWriter {
    type Writer = SharedFileWriter;

    fn make_writer(&'a self) -> Self::Writer {
        SharedFileWriter {
            file: Arc::clone(&self.file),
            echo_stderr: self.echo_stderr,
        }
    }
}

/// Initializes structured logging to `%LOCALAPPDATA%\handsdown\logs\handsdown.log`
/// (with 5 MiB rotation on startup and optional stderr echo in debug builds).
pub fn init_logging() -> PathBuf {
    let path = log_file_path();
    if let Some(parent) = path.parent() {
        let _ = fs::create_dir_all(parent);
    }

    // Rotate if existing log exceeds budget
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > MAX_LOG_FILE_BYTES {
            let backup = path.with_extension("log.prev");
            let _ = fs::remove_file(&backup);
            let _ = fs::rename(&path, &backup);
        }
    }

    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .ok();

    let writer = TeeMakeWriter {
        file: Arc::new(Mutex::new(file)),
        echo_stderr: cfg!(debug_assertions),
    };

    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));

    let _ = tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_ansi(false)
        .with_thread_ids(true)
        .with_thread_names(true)
        .with_target(true)
        .with_writer(writer)
        .try_init();

    tracing::info!(
        target: "perf",
        log_path = %path.display(),
        "HandsDown performance logger initialized"
    );
    path
}

/// RAII latency tracer that records UI-thread or background-thread durations
/// and automatically emits WARN on UI-thread frame-budget overruns (> 16ms).
pub struct PerfSpan {
    op: &'static str,
    detail: String,
    is_ui: bool,
    started: Instant,
}

impl PerfSpan {
    pub fn ui(op: &'static str) -> Self {
        Self {
            op,
            detail: String::new(),
            is_ui: true,
            started: Instant::now(),
        }
    }

    pub fn ui_with(op: &'static str, detail: impl Into<String>) -> Self {
        Self {
            op,
            detail: detail.into(),
            is_ui: true,
            started: Instant::now(),
        }
    }

    pub fn bg(op: &'static str, detail: impl Into<String>) -> Self {
        Self {
            op,
            detail: detail.into(),
            is_ui: false,
            started: Instant::now(),
        }
    }
}

impl Drop for PerfSpan {
    fn drop(&mut self) {
        let elapsed_ms = self.started.elapsed().as_secs_f64() * 1000.0;
        if self.is_ui {
            if elapsed_ms >= SLOW_UI_THRESHOLD_MS {
                tracing::warn!(
                    target: "perf.ui",
                    op = self.op,
                    elapsed_ms = format!("{elapsed_ms:.2}"),
                    detail = %self.detail,
                    "SLOW UI-THREAD OP (>16ms)"
                );
            } else {
                tracing::info!(
                    target: "perf.ui",
                    op = self.op,
                    elapsed_ms = format!("{elapsed_ms:.2}"),
                    detail = %self.detail,
                    "ui op"
                );
            }
        } else if elapsed_ms >= SLOW_BG_THRESHOLD_MS {
            tracing::warn!(
                target: "perf.bg",
                op = self.op,
                elapsed_ms = format!("{elapsed_ms:.2}"),
                detail = %self.detail,
                "slow background op (>400ms)"
            );
        } else {
            tracing::info!(
                target: "perf.bg",
                op = self.op,
                elapsed_ms = format!("{elapsed_ms:.2}"),
                detail = %self.detail,
                "bg op"
            );
        }
    }
}
