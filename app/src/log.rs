use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

/// Default maximum log file size before rotation (1 MiB, keeps 1 backup `.1`).
pub const DEFAULT_MAX_LOG_BYTES: u64 = 1024 * 1024;

#[cfg(unix)]
#[repr(C)]
struct Tm {
    tm_sec: i32,
    tm_min: i32,
    tm_hour: i32,
    tm_mday: i32,
    tm_mon: i32,
    tm_year: i32,
    tm_wday: i32,
    tm_yday: i32,
    tm_isdst: i32,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    tm_gmtoff: isize,
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    tm_zone: *const std::ffi::c_char,
}

#[cfg(unix)]
extern "C" {
    fn localtime_r(timep: *const isize, result: *mut Tm) -> *mut Tm;
}

struct FileSink {
    path: PathBuf,
    max_bytes: u64,
    file: File,
    current_size: u64,
}

impl FileSink {
    fn open(path: PathBuf, max_bytes: u64) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
        }
        let file = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&path)
            .map_err(|err| format!("failed to open log file {}: {err}", path.display()))?;
        let current_size = file.metadata().map(|m| m.len()).unwrap_or(0);
        Ok(Self {
            path,
            max_bytes: max_bytes.max(1024),
            file,
            current_size,
        })
    }

    fn write_line(&mut self, line: &str) {
        let needed = line.len() as u64 + 1;
        if self.current_size.saturating_add(needed) > self.max_bytes {
            self.rotate();
        }
        if writeln!(self.file, "{line}").is_ok() {
            let _ = self.file.flush();
            self.current_size = self.current_size.saturating_add(needed);
        }
    }

    fn rotate(&mut self) {
        let backup = backup_path_for(&self.path);
        let _ = fs::remove_file(&backup);
        let _ = fs::rename(&self.path, &backup);
        if let Ok(new_file) = OpenOptions::new()
            .create(true)
            .append(true)
            .open(&self.path)
        {
            self.file = new_file;
            self.current_size = 0;
        }
    }
}

fn backup_path_for(path: &Path) -> PathBuf {
    let mut os = path.as_os_str().to_os_string();
    os.push(".1");
    PathBuf::from(os)
}

struct Logger {
    debug_enabled: bool,
    sink: Option<FileSink>,
}

static LOGGER: OnceLock<Mutex<Logger>> = OnceLock::new();

fn global_logger() -> &'static Mutex<Logger> {
    LOGGER.get_or_init(|| {
        Mutex::new(Logger {
            debug_enabled: false,
            sink: None,
        })
    })
}

/// Configure the process-wide logger (call once at startup).
pub fn init(debug_enabled: bool, log_file: Option<PathBuf>, max_bytes: u64) -> Result<(), String> {
    let sink = match log_file {
        Some(path) => Some(FileSink::open(path, max_bytes)?),
        None => None,
    };
    let mut guard = global_logger().lock().unwrap();
    guard.debug_enabled = debug_enabled;
    guard.sink = sink;
    Ok(())
}

/// Log an informational or error line with a local wall-clock millisecond timestamp.
pub fn info(msg: &str) {
    emit(msg);
}

/// Log a verbose debug line (only emitted when `--debug` / `--headless` is enabled).
pub fn debug(msg: &str) {
    let enabled = global_logger().lock().unwrap().debug_enabled;
    if enabled {
        emit(msg);
    }
}

fn emit(msg: &str) {
    let ts = format_timestamp_now();
    let formatted = format!("{ts} chordis-bridge: {msg}");
    let mut guard = global_logger().lock().unwrap();
    if let Some(sink) = guard.sink.as_mut() {
        sink.write_line(&formatted);
    } else {
        eprintln!("{formatted}");
    }
}

pub fn format_timestamp_now() -> String {
    format_timestamp(SystemTime::now())
}

fn format_timestamp(now: SystemTime) -> String {
    let dur = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = dur.as_secs() as isize;
    let millis = dur.subsec_millis();

    #[cfg(unix)]
    {
        let mut tm = std::mem::MaybeUninit::<Tm>::zeroed();
        let ptr = unsafe { localtime_r(&secs, tm.as_mut_ptr()) };
        if !ptr.is_null() {
            let tm = unsafe { tm.assume_init() };
            return format!(
                "{:04}-{:02}-{:02} {:02}:{:02}:{:02}.{:03}",
                tm.tm_year + 1900,
                tm.tm_mon + 1,
                tm.tm_mday,
                tm.tm_hour,
                tm.tm_min,
                tm.tm_sec,
                millis
            );
        }
    }

    format!("{secs}.{millis:03}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_format_has_date_time_and_millis() {
        let ts = format_timestamp_now();
        // YYYY-MM-DD HH:MM:SS.mmm -> 23 chars
        assert_eq!(ts.len(), 23, "unexpected timestamp: {ts}");
        assert_eq!(&ts[4..5], "-");
        assert_eq!(&ts[7..8], "-");
        assert_eq!(&ts[10..11], " ");
        assert_eq!(&ts[13..14], ":");
        assert_eq!(&ts[16..17], ":");
        assert_eq!(&ts[19..20], ".");
    }

    #[test]
    fn file_sink_rotates_when_max_bytes_exceeded() {
        let path = std::env::temp_dir().join(format!(
            "chordis-bridge-log-test-{}.log",
            std::process::id()
        ));
        let backup = backup_path_for(&path);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&backup);

        let mut sink = FileSink::open(path.clone(), 1024).expect("open sink");
        let payload = "x".repeat(200);
        for _ in 0..8 {
            sink.write_line(&payload);
        }
        drop(sink);

        assert!(backup.exists(), "backup .1 file should be created on rotation");
        assert!(path.exists(), "active log file should exist after rotation");
        assert!(
            fs::metadata(&path).unwrap().len() <= 1024,
            "active log file stays within max_bytes"
        );

        let _ = fs::remove_file(&path);
        let _ = fs::remove_file(&backup);
    }
}
