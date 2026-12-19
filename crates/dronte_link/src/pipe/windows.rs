//! Windows implementation of the named-pipe server and client.
//!
//! The server accept loop blocks in `ConnectNamedPipe` and only wakes on a real connection or
//! when [`ServerHandle::stop`] connects to its own pipe. Each accepted connection runs on its
//! own thread, up to [`MAX_CONNECTIONS`] at once, with a protected DACL: owner and SYSTEM only.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Write as _};
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Arc;
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, LocalFree, ERROR_PIPE_CONNECTED, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_FIRST_PIPE_INSTANCE, PIPE_ACCESS_DUPLEX};
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows_sys::Win32::System::IO::CancelIoEx;

use super::MAX_CONNECTIONS;
use crate::codec::{encode_line, read_message, write_message, CodecError};
use crate::message::{error_codes, Envelope, Message};

/// Owner (the current user) and SYSTEM only, protected, no inherited ACEs.
const DACL_SDDL: &str = "D:P(A;;GA;;;OW)(A;;GA;;;SY)";

/// A connected pipe endpoint with buffered reading and line writing.
pub struct Connection {
    reader: BufReader<File>,
    writer: File,
}

impl Connection {
    fn from_file(file: File) -> std::io::Result<Self> {
        let writer = file.try_clone()?;
        Ok(Connection {
            reader: BufReader::new(file),
            writer,
        })
    }

    /// Reads the peer's next message (`Ok(None)` when it closed cleanly).
    pub fn receive(&mut self) -> Result<Option<Envelope>, CodecError> {
        read_message(&mut self.reader)
    }

    /// Sends one message line. `sync_all` is `FlushFileBuffers`: it returns once the peer
    /// has read the line, so closing the pipe right after does not discard it.
    pub fn send(&mut self, message: &Envelope) -> Result<(), CodecError> {
        write_message(&mut self.writer, message)?;
        self.writer.sync_all()?;
        Ok(())
    }

    /// Sends a protocol error line.
    pub fn send_error(&mut self, id: &str, code: &str, text: &str) -> Result<(), CodecError> {
        let message = Envelope::new(
            id,
            Message::Error {
                code: code.to_string(),
                message: text.to_string(),
            },
        );
        self.send(&message)
    }

    /// Returns a handle that can cancel pending I/O on this connection from another thread.
    /// The canceller is only valid while this connection is alive.
    pub fn canceller(&self) -> ConnectionCanceller {
        ConnectionCanceller {
            handle: self.reader.get_ref().as_raw_handle() as usize,
        }
    }
}

/// Cancels pending blocking reads or writes of a [`Connection`] from another thread.
#[derive(Clone, Copy, Debug)]
pub struct ConnectionCanceller {
    handle: usize,
}

impl ConnectionCanceller {
    /// Requests cancellation of any I/O pending on the connection. It does not close the handle.
    pub fn cancel(&self) {
        // SAFETY: callers keep the originating `Connection` alive while cancelling (see the
        // contract on `Connection::canceller`); `CancelIoEx` only posts a cancellation.
        unsafe {
            CancelIoEx(self.handle as HANDLE, std::ptr::null());
        }
    }
}

/// Runs server for a named pipe until [`ServerHandle::stop`] or drop.
pub struct ServerHandle {
    path: String,
    stopping: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl ServerHandle {
    /// Path this server is listening on.
    pub fn path(&self) -> &str {
        &self.path
    }

    /// Stops the accept loop: sets the stop flag, wakes the blocked `ConnectNamedPipe` by
    /// connecting to the server's own pipe and waits for the accept thread to finish.
    pub fn stop(mut self) {
        self.stop_inner();
    }

    fn stop_inner(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };
        self.stopping.store(true, Ordering::SeqCst);
        if !thread.is_finished() {
            // Wakes a pending ConnectNamedPipe. Failure is fine: the loop may be between
            // instances and will observe the stop flag on its next iteration.
            let _ = connect(&self.path);
        }
        let _ = thread.join();
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.stop_inner();
    }
}

/// Connects to a bridge pipe as a client.
pub fn connect(path: &str) -> std::io::Result<Connection> {
    let file = OpenOptions::new().read(true).write(true).open(path)?;
    Connection::from_file(file)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn create_instance(path: &[u16], first: bool) -> std::io::Result<HANDLE> {
    let sddl = wide(DACL_SDDL);
    let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
    // SAFETY: `sddl` is NUL-terminated; on success `sd` is freed with `LocalFree` below.
    let ok = unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorW(
            sddl.as_ptr(),
            SDDL_REVISION_1,
            &mut sd,
            std::ptr::null_mut(),
        )
    };
    if ok == 0 {
        // Fail closed: without this DACL the default descriptor lets every local user in.
        return Err(std::io::Error::last_os_error());
    }
    let attrs = SECURITY_ATTRIBUTES {
        nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: sd,
        bInheritHandle: 0,
    };
    let open_mode = PIPE_ACCESS_DUPLEX
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    // SAFETY: `path` is NUL-terminated and `attrs` outlives the call.
    let handle = unsafe {
        CreateNamedPipeW(
            path.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            64 * 1024,
            64 * 1024,
            0,
            &attrs,
        )
    };
    let err = std::io::Error::last_os_error();
    // SAFETY: `sd` came from the call above and is not used afterwards.
    unsafe {
        LocalFree(sd.cast());
    }
    if handle == INVALID_HANDLE_VALUE {
        return Err(err);
    }
    Ok(handle)
}

/// Starts serving `path`. Returns once the first pipe instance exists (so an occupied name
/// or an unusable DACL is reported here); the accept loop runs on its own thread and blocks
/// in `ConnectNamedPipe`, with no work while nobody connects.
///
/// `handler` runs once per accepted connection on a dedicated thread. Up to
/// [`MAX_CONNECTIONS`] run at once; extra clients get an `error` message (`busy`).
/// Dropping or stopping the returned [`ServerHandle`] ends the accept loop.
pub fn serve<F>(path: &str, handler: F) -> std::io::Result<ServerHandle>
where
    F: Fn(&mut Connection) -> Result<(), CodecError> + Send + Sync + 'static,
{
    let wpath = wide(path);
    let first = create_instance(&wpath, true)?;
    let handler = Arc::new(handler);
    let active = Arc::new(AtomicUsize::new(0));
    let stopping = Arc::new(AtomicBool::new(false));
    let first_bits = first as usize;
    let stop_thread = Arc::clone(&stopping);
    let spawned = std::thread::Builder::new()
        .name("dronte-link-pipe".into())
        .spawn(move || {
            let mut instance = first_bits as HANDLE;
            loop {
                if stop_thread.load(Ordering::SeqCst) {
                    // SAFETY: `instance` is a listening pipe handle we own.
                    unsafe { CloseHandle(instance) };
                    return;
                }
                // SAFETY: `instance` is a pipe handle we own; blocks until a client connects.
                let connected = unsafe { ConnectNamedPipe(instance, std::ptr::null_mut()) } != 0
                    // SAFETY: reads the calling thread's last error.
                    || unsafe { GetLastError() } == ERROR_PIPE_CONNECTED;
                if stop_thread.load(Ordering::SeqCst) {
                    if connected {
                        // SAFETY: `instance` is a connected handle; disconnect before closing.
                        unsafe { DisconnectNamedPipe(instance) };
                    }
                    // SAFETY: `instance` is ours and no connection thread took it.
                    unsafe { CloseHandle(instance) };
                    return;
                }
                let client = instance;
                // Create the next instance first so a client arriving meanwhile finds the
                // pipe open.
                instance = match create_instance(&wpath, false) {
                    Ok(next) => next,
                    Err(_) => {
                        // SAFETY: handles we own; no further clients can be accepted.
                        unsafe { CloseHandle(client) };
                        return;
                    }
                };
                if !connected {
                    // SAFETY: `client` is ours and not connected.
                    unsafe { CloseHandle(client) };
                    continue;
                }
                if active.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
                    active.fetch_sub(1, Ordering::SeqCst);
                    refuse(client, error_codes::BUSY, "too many bridge connections");
                    continue;
                }
                let (handler, act) = (Arc::clone(&handler), Arc::clone(&active));
                let client_bits = client as usize;
                let spawned = std::thread::Builder::new()
                    .name("dronte-link-conn".into())
                    .spawn(move || {
                        serve_connection(client_bits as HANDLE, handler.as_ref());
                        act.fetch_sub(1, Ordering::SeqCst);
                    });
                if spawned.is_err() {
                    active.fetch_sub(1, Ordering::SeqCst);
                    // SAFETY: `client` is ours and no connection thread took it.
                    unsafe { CloseHandle(client) };
                }
            }
        });
    match spawned {
        Ok(thread) => Ok(ServerHandle {
            path: path.to_string(),
            stopping,
            thread: Some(thread),
        }),
        Err(e) => {
            // SAFETY: the accept thread never started, so `first` is still ours.
            unsafe { CloseHandle(first) };
            Err(e)
        }
    }
}

fn refuse(client: HANDLE, code: &str, text: &str) {
    // SAFETY: `client` is a connected pipe handle owned by this call.
    let mut file = unsafe { File::from_raw_handle(client) };
    let reply = Envelope::new(
        "0",
        Message::Error {
            code: code.to_string(),
            message: text.to_string(),
        },
    );
    if let Ok(line) = encode_line(&reply) {
        let _ = file
            .write_all(line.as_bytes())
            .and_then(|()| file.sync_all());
    }
    // SAFETY: disconnect before dropping the last handle.
    unsafe { DisconnectNamedPipe(client) };
}

fn serve_connection<F>(client: HANDLE, handler: &F)
where
    F: Fn(&mut Connection) -> Result<(), CodecError> + ?Sized,
{
    // SAFETY: `client` is a connected pipe handle owned by this thread.
    let file = unsafe { File::from_raw_handle(client) };
    if let Ok(mut conn) = Connection::from_file(file) {
        let _ = handler(&mut conn);
        // SAFETY: the original handle is still open inside `conn` until it is dropped.
        unsafe { DisconnectNamedPipe(client) };
    }
}
