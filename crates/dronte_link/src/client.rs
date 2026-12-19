//! On-demand client for Dronte's server pipe (`\\.\pipe\dronte-bridge-<user>`).
//!
//! Every call opens its own connection, performs the `hello` / `hello_ack` handshake, sends one
//! request and waits for its reply with a deadline. No polling: when the pipe does not exist the
//! call fails immediately with [`LinkError::DronteAbsent`].

use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_NOT_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE,
    WAIT_FAILED, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_OVERLAPPED, OPEN_EXISTING,
};
use windows_sys::Win32::System::Threading::{CreateEventW, ResetEvent, WaitForSingleObject};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};

use crate::codec::{decode_line, encode_line, CodecError};
use crate::message::{Envelope, Message, MAX_MESSAGE_BYTES};
use crate::LinkError;

/// Line-oriented client pipe opened with `FILE_FLAG_OVERLAPPED` so every read and write can be
/// bounded by a deadline.
pub(crate) struct ClientPipe {
    handle: HANDLE,
    io_event: HANDLE,
    buffer: Vec<u8>,
}

impl ClientPipe {
    pub(crate) fn connect(path: &str) -> Result<Self, LinkError> {
        let wide: Vec<u16> = path.encode_utf16().chain(std::iter::once(0)).collect();
        // SAFETY: `wide` is NUL-terminated; the returned handle is owned by `ClientPipe`.
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                std::ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED,
                std::ptr::null_mut(),
            )
        };
        if handle == INVALID_HANDLE_VALUE {
            let error = std::io::Error::last_os_error();
            return match error.raw_os_error() {
                // ERROR_FILE_NOT_FOUND / ERROR_PATH_NOT_FOUND: nobody is listening.
                Some(2) | Some(3) => Err(LinkError::DronteAbsent),
                _ => Err(LinkError::Io(error)),
            };
        }
        // SAFETY: unnamed auto-reset event; closed in Drop after the pipe handle.
        let io_event = unsafe { CreateEventW(std::ptr::null(), 0, 0, std::ptr::null()) };
        if io_event.is_null() {
            let error = std::io::Error::last_os_error();
            // SAFETY: `handle` is ours and not wrapped yet.
            unsafe { CloseHandle(handle) };
            return Err(LinkError::Io(error));
        }
        Ok(Self {
            handle,
            io_event,
            buffer: Vec::new(),
        })
    }

    pub(crate) fn send(&mut self, message: &Envelope, deadline: Instant) -> Result<(), LinkError> {
        let line = encode_line(message)?;
        self.write_all(line.as_bytes(), deadline)
    }

    pub(crate) fn receive(&mut self, deadline: Instant) -> Result<Option<Envelope>, LinkError> {
        loop {
            if let Some(position) = self.buffer.iter().position(|&byte| byte == b'\n') {
                let line: Vec<u8> = self.buffer.drain(..=position).collect();
                let text = String::from_utf8(line).map_err(CodecError::from)?;
                return decode_line(&text).map(Some).map_err(LinkError::Codec);
            }
            if self.buffer.len() > MAX_MESSAGE_BYTES + 1 {
                return Err(LinkError::Codec(CodecError::TooLarge {
                    limit: MAX_MESSAGE_BYTES,
                    actual: self.buffer.len(),
                }));
            }
            let mut chunk = [0u8; 4096];
            let read = self.read_chunk(&mut chunk, deadline)?;
            if read == 0 {
                if self.buffer.is_empty() {
                    return Ok(None);
                }
                return Err(LinkError::Codec(CodecError::IncompleteLine));
            }
            self.buffer.extend_from_slice(&chunk[..read]);
        }
    }

    fn read_chunk(&mut self, out: &mut [u8], deadline: Instant) -> Result<usize, LinkError> {
        let mut overlapped = blank_overlapped(self.io_event);
        let mut read: u32 = 0;
        // SAFETY: live handle/event; `overlapped` outlives the pending operation below.
        unsafe {
            ResetEvent(self.io_event);
        }
        // SAFETY: `out` is valid for `out.len()` bytes and `overlapped` lives on this frame.
        let ok = unsafe {
            ReadFile(
                self.handle,
                out.as_mut_ptr(),
                out.len() as u32,
                &mut read,
                &mut overlapped,
            )
        };
        if ok != 0 {
            return Ok(read as usize);
        }
        let error = last_error();
        if error != ERROR_IO_PENDING {
            if is_eof_error(error) {
                return Ok(0);
            }
            return Err(LinkError::Io(std::io::Error::from_raw_os_error(
                error as i32,
            )));
        }
        match wait_io(self.io_event, deadline)? {
            WaitOutcome::Ready => {
                let mut done: u32 = 0;
                // SAFETY: the pending operation just completed on `overlapped`.
                let ok = unsafe { GetOverlappedResult(self.handle, &overlapped, &mut done, 0) };
                if ok != 0 {
                    return Ok(done as usize);
                }
                let error = last_error();
                if is_eof_error(error) {
                    return Ok(0);
                }
                if error == ERROR_OPERATION_ABORTED {
                    return Err(LinkError::Timeout);
                }
                Err(LinkError::Io(std::io::Error::from_raw_os_error(
                    error as i32,
                )))
            }
            WaitOutcome::Timeout => {
                self.cancel(&overlapped);
                Err(LinkError::Timeout)
            }
        }
    }

    fn write_all(&mut self, mut bytes: &[u8], deadline: Instant) -> Result<(), LinkError> {
        while !bytes.is_empty() {
            let mut overlapped = blank_overlapped(self.io_event);
            let mut written: u32 = 0;
            // SAFETY: live handle/event; `overlapped` outlives the pending operation below.
            unsafe {
                ResetEvent(self.io_event);
            }
            // SAFETY: `bytes` is valid for `bytes.len()` bytes and `overlapped` is on this frame.
            let ok = unsafe {
                WriteFile(
                    self.handle,
                    bytes.as_ptr(),
                    bytes.len() as u32,
                    &mut written,
                    &mut overlapped,
                )
            };
            let count = if ok != 0 {
                written
            } else {
                let error = last_error();
                if error != ERROR_IO_PENDING {
                    return Err(LinkError::Io(std::io::Error::from_raw_os_error(
                        error as i32,
                    )));
                }
                match wait_io(self.io_event, deadline)? {
                    WaitOutcome::Ready => {
                        let mut done: u32 = 0;
                        // SAFETY: the pending write completed on `overlapped`.
                        let ok =
                            unsafe { GetOverlappedResult(self.handle, &overlapped, &mut done, 0) };
                        if ok == 0 {
                            let error = last_error();
                            if error == ERROR_OPERATION_ABORTED {
                                return Err(LinkError::Timeout);
                            }
                            return Err(LinkError::Io(std::io::Error::from_raw_os_error(
                                error as i32,
                            )));
                        }
                        done
                    }
                    WaitOutcome::Timeout => {
                        self.cancel(&overlapped);
                        return Err(LinkError::Timeout);
                    }
                }
            };
            if count == 0 {
                return Err(LinkError::Closed);
            }
            bytes = &bytes[count as usize..];
        }
        Ok(())
    }

    fn cancel(&self, overlapped: &OVERLAPPED) {
        // SAFETY: `overlapped` identifies the pending operation on our live handle.
        unsafe {
            CancelIoEx(self.handle, overlapped);
            let mut done: u32 = 0;
            GetOverlappedResult(self.handle, overlapped, &mut done, 1);
        }
    }
}

/// A zeroed `OVERLAPPED` bound to `event` (windows-sys 0.59 does not derive `Default`).
fn blank_overlapped(event: HANDLE) -> OVERLAPPED {
    // SAFETY: `OVERLAPPED` is a plain C struct; all-zero is its documented empty state and
    // `hEvent` is then set to our live event handle.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    overlapped.hEvent = event;
    overlapped
}

impl Drop for ClientPipe {
    fn drop(&mut self) {
        // SAFETY: both handles belong to this value; the pipe is closed before its event.
        unsafe {
            CloseHandle(self.handle);
            CloseHandle(self.io_event);
        }
    }
}

enum WaitOutcome {
    Ready,
    Timeout,
}

fn wait_io(io_event: HANDLE, deadline: Instant) -> Result<WaitOutcome, LinkError> {
    let now = Instant::now();
    if now >= deadline {
        return Err(LinkError::Timeout);
    }
    let millis = deadline
        .saturating_duration_since(now)
        .as_millis()
        .min(u32::MAX as u128 - 1)
        .max(1) as u32;
    // SAFETY: `io_event` is a valid event handle owned by the caller.
    let result = unsafe { WaitForSingleObject(io_event, millis) };
    if result == WAIT_OBJECT_0 {
        Ok(WaitOutcome::Ready)
    } else if result == WAIT_TIMEOUT {
        Ok(WaitOutcome::Timeout)
    } else if result == WAIT_FAILED {
        Err(LinkError::Io(std::io::Error::last_os_error()))
    } else {
        Err(LinkError::Io(std::io::Error::other(
            "espera de E/S inesperada",
        )))
    }
}

fn last_error() -> u32 {
    // SAFETY: reads the calling thread's last error.
    unsafe { GetLastError() }
}

fn is_eof_error(error: u32) -> bool {
    error == ERROR_BROKEN_PIPE || error == ERROR_PIPE_NOT_CONNECTED
}

/// Performs the handshake and one request/response exchange against Dronte's pipe.
/// `timeout` bounds the whole exchange.
pub(crate) fn exchange(
    pipe_path: &str,
    app: &str,
    app_version: &str,
    hello_id: &str,
    request_id: &str,
    kind: Message,
    timeout: Duration,
) -> Result<Message, LinkError> {
    let deadline = Instant::now() + timeout;
    let mut pipe = ClientPipe::connect(pipe_path)?;
    let hello = Envelope::new(
        hello_id,
        Message::Hello {
            app: app.to_string(),
            version: app_version.to_string(),
            pid: std::process::id(),
        },
    );
    pipe.send(&hello, deadline)?;
    loop {
        let envelope = pipe.receive(deadline)?.ok_or(LinkError::Closed)?;
        let Envelope { id, kind, .. } = envelope;
        match kind {
            Message::HelloAck { app, .. } => {
                if id != hello_id {
                    return Err(LinkError::UnexpectedReply(format!(
                        "hello_ack con id inesperado {id:?}"
                    )));
                }
                if app != "dronte" {
                    return Err(LinkError::UnexpectedReply(format!(
                        "la tubería de Dronte respondió como app {app:?}"
                    )));
                }
                break;
            }
            Message::Ping => pipe.send(&Envelope::new(id, Message::Pong), deadline)?,
            Message::Error { code, message } => return Err(LinkError::Remote { code, message }),
            _ => {
                return Err(LinkError::UnexpectedReply(
                    "se esperaba hello_ack de Dronte".into(),
                ));
            }
        }
    }
    pipe.send(&Envelope::new(request_id, kind), deadline)?;
    loop {
        let envelope = pipe.receive(deadline)?.ok_or(LinkError::Closed)?;
        let Envelope { id, kind, .. } = envelope;
        match kind {
            Message::Ping => pipe.send(&Envelope::new(id, Message::Pong), deadline)?,
            Message::Error { code, message } if id == request_id => {
                return Err(LinkError::Remote { code, message });
            }
            other if id == request_id => return Ok(other),
            _ => {
                return Err(LinkError::UnexpectedReply(format!(
                    "respuesta inesperada de Dronte con id {id:?}"
                )));
            }
        }
    }
}
