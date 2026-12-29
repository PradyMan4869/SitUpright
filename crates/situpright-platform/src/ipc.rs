//! Length-prefixed JSON-line IPC transport between the background daemon and
//! the ephemeral `--ui` subprocess.
//!
//! - Windows: named pipe `\\.\pipe\situpright-<user>`.
//! - Linux: Unix domain socket `$XDG_RUNTIME_DIR/situpright.sock`
//!   (fallback `/tmp/situpright-$UID.sock`).
//!
//! All framing reuses `situpright_core::ipc` (`DaemonToUi` / `UiToDaemon`).
//! Zero raw image or video frames ever cross IPC.

use std::io::{Read, Write};
#[cfg(target_os = "linux")]
use std::path::PathBuf;
use thiserror::Error;

pub use situpright_core::ipc::{
    decode_frame, encode_frame, read_frame, write_frame, DaemonToUi, IpcCodecError,
    MAX_IPC_FRAME_BYTES, UiToDaemon,
};

#[derive(Debug, Error)]
pub enum IpcError {
    #[error("IPC codec error: {0}")]
    Codec(#[from] IpcCodecError),
    #[error("IPC I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("IPC endpoint error: {0}")]
    Os(String),
}

/// Resolve the default per-user IPC endpoint path.
pub fn default_endpoint() -> String {
    #[cfg(target_os = "windows")]
    {
        let user = std::env::var("USERNAME")
            .unwrap_or_else(|_| "default".into())
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect::<String>();
        format!(r"\\.\pipe\situpright-{user}")
    }

    #[cfg(target_os = "linux")]
    {
        linux_socket_path("situpright")
            .to_string_lossy()
            .into_owned()
    }

    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    {
        "/tmp/situpright.sock".into()
    }
}

/// Resolve the Linux Unix domain socket path:
/// `$XDG_RUNTIME_DIR/<name>.sock`, falling back to `/tmp/<name>-$UID.sock`.
#[cfg(target_os = "linux")]
pub fn linux_socket_path(name: &str) -> PathBuf {
    if let Some(runtime_dir) = std::env::var_os("XDG_RUNTIME_DIR") {
        let dir = PathBuf::from(runtime_dir);
        if !dir.as_os_str().is_empty() {
            return dir.join(format!("{name}.sock"));
        }
    }
    let uid = unsafe { libc::geteuid() };
    PathBuf::from(format!("/tmp/{name}-{uid}.sock"))
}

/// Bidirectional length-prefixed JSON-line IPC stream.
pub struct IpcStream {
    #[cfg(target_os = "windows")]
    inner: WindowsPipeStream,
    #[cfg(target_os = "linux")]
    inner: std::os::unix::net::UnixStream,
    #[cfg(not(any(target_os = "windows", target_os = "linux")))]
    inner: std::io::Cursor<Vec<u8>>,
}

impl IpcStream {
    pub fn send_daemon_msg(&mut self, msg: &DaemonToUi) -> Result<(), IpcError> {
        write_frame(self, msg)?;
        Ok(())
    }

    pub fn recv_daemon_msg(&mut self) -> Result<DaemonToUi, IpcError> {
        Ok(read_frame(self)?)
    }

    pub fn send_ui_msg(&mut self, msg: &UiToDaemon) -> Result<(), IpcError> {
        write_frame(self, msg)?;
        Ok(())
    }

    pub fn recv_ui_msg(&mut self) -> Result<UiToDaemon, IpcError> {
        Ok(read_frame(self)?)
    }
}

impl Read for IpcStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.inner.read(buf)
    }
}

impl Write for IpcStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.inner.write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.inner.flush()
    }
}

/// Client used by the ephemeral `--ui` subprocess to connect to the daemon.
pub struct IpcClient;

impl IpcClient {
    pub fn connect_default() -> Result<IpcStream, IpcError> {
        Self::connect(&default_endpoint())
    }

    pub fn connect(endpoint: &str) -> Result<IpcStream, IpcError> {
        #[cfg(target_os = "windows")]
        {
            let inner = connect_windows_pipe(endpoint)?;
            Ok(IpcStream { inner })
        }

        #[cfg(target_os = "linux")]
        {
            let inner = std::os::unix::net::UnixStream::connect(endpoint)?;
            Ok(IpcStream { inner })
        }

        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            let _ = endpoint;
            Err(IpcError::Os("IPC client unsupported on this OS".into()))
        }
    }
}

/// Server used by the background daemon to accept UI subprocess connections.
pub struct IpcServer {
    endpoint: String,
    #[cfg(target_os = "linux")]
    listener: std::os::unix::net::UnixListener,
}

impl IpcServer {
    pub fn bind_default() -> Result<Self, IpcError> {
        Self::bind(&default_endpoint())
    }

    pub fn bind(endpoint: &str) -> Result<Self, IpcError> {
        #[cfg(target_os = "windows")]
        {
            Ok(Self {
                endpoint: endpoint.to_string(),
            })
        }

        #[cfg(target_os = "linux")]
        {
            // Remove stale socket file before binding (safe for Unix sockets).
            let _ = std::fs::remove_file(endpoint);
            let listener = std::os::unix::net::UnixListener::bind(endpoint)?;
            Ok(Self {
                endpoint: endpoint.to_string(),
                listener,
            })
        }

        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            let _ = endpoint;
            Err(IpcError::Os("IPC server unsupported on this OS".into()))
        }
    }

    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Block until a single `--ui` client connects and return the stream.
    pub fn accept(&self) -> Result<IpcStream, IpcError> {
        #[cfg(target_os = "windows")]
        {
            let inner = accept_windows_pipe(&self.endpoint)?;
            Ok(IpcStream { inner })
        }

        #[cfg(target_os = "linux")]
        {
            let (inner, _) = self.listener.accept()?;
            Ok(IpcStream { inner })
        }

        #[cfg(not(any(target_os = "windows", target_os = "linux")))]
        {
            Err(IpcError::Os("IPC server unsupported on this OS".into()))
        }
    }
}

#[cfg(target_os = "linux")]
impl Drop for IpcServer {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.endpoint);
    }
}

#[cfg(target_os = "windows")]
struct WindowsPipeStream {
    handle: windows_sys::Win32::Foundation::HANDLE,
}

#[cfg(target_os = "windows")]
unsafe impl Send for WindowsPipeStream {}

#[cfg(target_os = "windows")]
impl Drop for WindowsPipeStream {
    fn drop(&mut self) {
        unsafe {
            if !self.handle.is_null()
                && self.handle != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE
            {
                windows_sys::Win32::Foundation::CloseHandle(self.handle);
            }
        }
    }
}

#[cfg(target_os = "windows")]
impl Read for WindowsPipeStream {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let mut read_bytes: u32 = 0;
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::ReadFile(
                self.handle,
                buf.as_mut_ptr(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut read_bytes,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            let err = std::io::Error::last_os_error();
            // ERROR_BROKEN_PIPE (109) means EOF on named pipe.
            if err.raw_os_error() == Some(109) {
                return Ok(0);
            }
            return Err(err);
        }
        Ok(read_bytes as usize)
    }
}

#[cfg(target_os = "windows")]
impl Write for WindowsPipeStream {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let mut written: u32 = 0;
        let ok = unsafe {
            windows_sys::Win32::Storage::FileSystem::WriteFile(
                self.handle,
                buf.as_ptr(),
                buf.len().min(u32::MAX as usize) as u32,
                &mut written,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(written as usize)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        let ok = unsafe { windows_sys::Win32::Storage::FileSystem::FlushFileBuffers(self.handle) };
        if ok == 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(target_os = "windows")]
fn connect_windows_pipe(endpoint: &str) -> Result<WindowsPipeStream, IpcError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};

    let wide: Vec<u16> = OsStr::new(endpoint)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let handle = unsafe {
        CreateFileW(
            wide.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            std::ptr::null(),
            OPEN_EXISTING,
            0,
            std::ptr::null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(IpcError::Io(std::io::Error::last_os_error()));
    }
    Ok(WindowsPipeStream { handle })
}

#[cfg(target_os = "windows")]
fn accept_windows_pipe(endpoint: &str) -> Result<WindowsPipeStream, IpcError> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
    use windows_sys::Win32::System::Pipes::{
        ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_TYPE_BYTE, PIPE_WAIT,
    };

    let wide: Vec<u16> = OsStr::new(endpoint)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let handle = unsafe {
        CreateNamedPipeW(
            wide.as_ptr(),
            PIPE_ACCESS_DUPLEX,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT,
            8,
            64 * 1024,
            64 * 1024,
            0,
            std::ptr::null(),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_null() {
        return Err(IpcError::Io(std::io::Error::last_os_error()));
    }

    let ok = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) };
    if ok == 0 {
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() != Some(ERROR_PIPE_CONNECTED as i32) {
            unsafe {
                windows_sys::Win32::Foundation::CloseHandle(handle);
            }
            return Err(IpcError::Io(err));
        }
    }
    Ok(WindowsPipeStream { handle })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn ipc_framing_round_trip_ui_and_daemon_messages() {
        let ui_msg = UiToDaemon::StartCalibration {
            name: "Desk Upright".into(),
        };
        let mut buf = Vec::new();
        write_frame(&mut buf, &ui_msg).expect("write UiToDaemon");

        let mut reader = Cursor::new(&buf);
        let decoded_ui: UiToDaemon = read_frame(&mut reader).expect("read UiToDaemon");
        assert_eq!(decoded_ui, ui_msg);

        let daemon_msg = DaemonToUi::CalibrationProgress {
            name: "Desk Upright".into(),
            collected: 6,
            required: 10,
            elapsed_secs: 3.1,
        };
        let encoded = encode_frame(&daemon_msg).expect("encode DaemonToUi");
        let len = u32::from_be_bytes([encoded[0], encoded[1], encoded[2], encoded[3]]) as usize;
        assert_eq!(len, encoded.len() - 4);
        assert_eq!(encoded.last(), Some(&b'\n'));

        let decoded_daemon: DaemonToUi =
            decode_frame(&encoded[4..]).expect("decode DaemonToUi");
        assert_eq!(decoded_daemon, daemon_msg);
    }

    #[test]
    fn ipc_framing_rejects_oversized_length_prefix() {
        let bad_len = ((MAX_IPC_FRAME_BYTES as u32) + 1).to_be_bytes();
        let mut reader = Cursor::new(bad_len);
        let res: Result<UiToDaemon, _> = read_frame(&mut reader);
        assert!(matches!(res, Err(IpcCodecError::FrameTooLarge { .. })));
    }
}
