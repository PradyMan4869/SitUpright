//! Single-instance guard.
//!
//! - Windows: named Win32 mutex (`Local\SitUprightSingleInstance-<name>`).
//! - Linux: POSIX `flock(LOCK_EX | LOCK_NB)` on
//!   `$XDG_RUNTIME_DIR/situpright.lock` (fallback `/tmp/situpright-$UID.lock`).
//!   The lockfile is **never** unlinked on exit to avoid classic inode races.

use std::path::PathBuf;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum SingleInstanceError {
    #[error("another SitUpright instance is already running")]
    AlreadyRunning,
    #[error("failed to acquire single-instance lock: {0}")]
    Os(String),
}

/// Guard holding the OS single-instance lock for the lifetime of the process.
pub struct SingleInstanceGuard {
    #[cfg(target_os = "windows")]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(target_os = "linux")]
    file: std::fs::File,
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    _marker: (),
    name: String,
    lock_path: Option<PathBuf>,
}

// On Windows HANDLE is an opaque kernel object handle safe to send across threads.
#[cfg(target_os = "windows")]
unsafe impl Send for SingleInstanceGuard {}

impl SingleInstanceGuard {
    /// Acquire the default SitUpright single-instance lock.
    pub fn acquire_default() -> Result<Self, SingleInstanceError> {
        Self::acquire("situpright")
    }

    /// Acquire a named single-instance lock (useful for isolated tests).
    pub fn acquire(name: &str) -> Result<Self, SingleInstanceError> {
        #[cfg(target_os = "windows")]
        {
            acquire_windows(name)
        }
        #[cfg(target_os = "linux")]
        {
            acquire_linux(name)
        }
        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            Ok(Self {
                _marker: (),
                name: name.to_string(),
                lock_path: None,
            })
        }
    }

    /// Logical lock name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Path to the lockfile on Linux, or `None` on Windows (named mutex).
    pub fn lock_path(&self) -> Option<&PathBuf> {
        self.lock_path.as_ref()
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        #[cfg(target_os = "windows")]
        unsafe {
            if !self.handle.is_null() {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
                self.handle = std::ptr::null_mut();
            }
        }
        // Linux: dropping `self.file` closes the fd and releases `flock`.
        // Intentionally DO NOT unlink `self.lock_path` to avoid race conditions!
    }
}

#[cfg(target_os = "windows")]
fn acquire_windows(name: &str) -> Result<SingleInstanceGuard, SingleInstanceError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
    use windows_sys::Win32::System::Threading::CreateMutexW;

    let mutex_name = format!("Local\\SitUpright-{name}");
    let wide: Vec<u16> = OsStr::new(&mutex_name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let handle = CreateMutexW(std::ptr::null(), 1, wide.as_ptr());
        if handle.is_null() {
            return Err(SingleInstanceError::Os(format!(
                "CreateMutexW failed with code {}",
                GetLastError()
            )));
        }
        if GetLastError() == ERROR_ALREADY_EXISTS {
            CloseHandle(handle);
            return Err(SingleInstanceError::AlreadyRunning);
        }
        Ok(SingleInstanceGuard {
            handle,
            name: name.to_string(),
            lock_path: None,
        })
    }
}

/// Resolve the Linux lockfile path:
/// `$XDG_RUNTIME_DIR/<name>.lock`, falling back to `/tmp/<name>-$UID.lock`.
#[cfg(target_os = "linux")]
pub fn linux_lock_path(name: &str) -> PathBuf {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        let dir = PathBuf::from(runtime_dir);
        if !dir.as_os_str().is_empty() {
            return dir.join(format!("{name}.lock"));
        }
    }
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/{name}-{uid}.lock"))
}

#[cfg(target_os = "linux")]
fn acquire_linux(name: &str) -> Result<SingleInstanceGuard, SingleInstanceError> {
    use std::fs::OpenOptions;
    use std::os::unix::io::AsRawFd;

    let path = linux_lock_path(name);
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| SingleInstanceError::Os(format!("open {}: {e}", path.display())))?;

    let rc = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if rc != 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EWOULDBLOCK)
            || err.raw_os_error() == Some(libc::EAGAIN)
        {
            return Err(SingleInstanceError::AlreadyRunning);
        }
        return Err(SingleInstanceError::Os(format!(
            "flock {}: {err}",
            path.display()
        )));
    }

    Ok(SingleInstanceGuard {
        file,
        name: name.to_string(),
        lock_path: Some(path),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn second_lock_with_same_name_is_rejected_until_dropped() {
        let unique = format!(
            "test-lock-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        );

        let guard1 = SingleInstanceGuard::acquire(&unique).expect("first lock should succeed");
        let second = SingleInstanceGuard::acquire(&unique);
        assert!(
            matches!(second, Err(SingleInstanceError::AlreadyRunning)),
            "second lock while first is held must fail with AlreadyRunning"
        );

        drop(guard1);

        let guard2 =
            SingleInstanceGuard::acquire(&unique).expect("lock after drop should succeed again");
        drop(guard2);
    }
}
