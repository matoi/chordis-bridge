use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

#[cfg(unix)]
use std::os::fd::AsRawFd;

#[cfg(unix)]
const LOCK_EX: i32 = 2;
#[cfg(unix)]
const LOCK_NB: i32 = 4;

#[cfg(unix)]
extern "C" {
    fn flock(fd: i32, operation: i32) -> i32;
}

/// Process-lifetime single-instance advisory lock backed by `flock(2)`.
/// Automatically released by the OS kernel even on crashes or `SIGKILL`.
pub struct InstanceLock {
    _file: File,
    #[allow(dead_code)]
    path: PathBuf,
}

impl InstanceLock {
    pub fn default_path() -> PathBuf {
        if let Ok(state) = std::env::var("XDG_STATE_HOME") {
            if !state.is_empty() {
                return PathBuf::from(state)
                    .join("chordis-bridge")
                    .join("chordis-bridge.lock");
            }
        }
        #[cfg(target_os = "macos")]
        if let Some(home) = std::env::var_os("HOME") {
            return PathBuf::from(home)
                .join("Library")
                .join("Caches")
                .join("chordis-bridge")
                .join("chordis-bridge.lock");
        }
        std::env::temp_dir().join("chordis-bridge.lock")
    }

    pub fn acquire_default() -> Result<Self, String> {
        Self::acquire_at(Self::default_path())
    }

    pub fn acquire_at(path: PathBuf) -> Result<Self, String> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
        }

        let mut file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&path)
            .map_err(|err| format!("failed to open lock file {}: {err}", path.display()))?;

        #[cfg(unix)]
        {
            let rc = unsafe { flock(file.as_raw_fd(), LOCK_EX | LOCK_NB) };
            if rc != 0 {
                let mut pid_str = String::new();
                let _ = file.seek(SeekFrom::Start(0));
                let _ = file.read_to_string(&mut pid_str);
                let pid_info = pid_str.trim();
                if pid_info.is_empty() {
                    return Err(format!(
                        "another chordis-bridge instance is already running (lock: {})",
                        path.display()
                    ));
                } else {
                    return Err(format!(
                        "another chordis-bridge instance is already running (pid {pid_info}); quit it first"
                    ));
                }
            }
        }

        let _ = file.set_len(0);
        let _ = file.seek(SeekFrom::Start(0));
        let _ = writeln!(file, "{}", std::process::id());
        let _ = file.flush();

        Ok(Self { _file: file, path })
    }

    #[allow(dead_code)]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flock_blocks_second_instance_and_releases_on_drop() {
        let path = std::env::temp_dir().join(format!(
            "chordis-bridge-lock-test-{}.lock",
            std::process::id()
        ));
        let _ = fs::remove_file(&path);

        let first = InstanceLock::acquire_at(path.clone()).expect("first lock succeeds");
        let second = InstanceLock::acquire_at(path.clone());
        assert!(second.is_err(), "second lock must fail while first is held");

        drop(first);

        let third = InstanceLock::acquire_at(path.clone()).expect("lock succeeds after drop");
        drop(third);
        let _ = fs::remove_file(&path);
    }
}
