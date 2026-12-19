//! Line codec: one JSON object per line, `\n` terminated, tolerant to `\r\n`.
//!
//! Messages larger than [`MAX_MESSAGE_BYTES`] are refused when encoding and while reading, before
//! an unbounded line can be buffered. Unknown JSON fields are ignored by serde; a different
//! protocol version is reported as [`CodecError::VersionMismatch`] before parsing the payload.

use std::io::{BufRead, Write};

use serde::Deserialize;

use crate::message::{Envelope, MAX_MESSAGE_BYTES, PROTOCOL_VERSION};

/// Errors of the line codec.
#[derive(Debug, thiserror::Error)]
pub enum CodecError {
    #[error("empty message line")]
    EmptyLine,
    #[error("message is {actual} bytes; the limit is {limit} bytes")]
    TooLarge { limit: usize, actual: usize },
    #[error("message line is not valid UTF-8: {0}")]
    InvalidUtf8(#[from] std::string::FromUtf8Error),
    #[error("invalid message JSON: {0}")]
    Json(#[from] serde_json::Error),
    #[error("unsupported protocol version {found}; this build speaks version {expected}")]
    VersionMismatch { expected: u32, found: u64 },
    #[error("stream ended in the middle of a message")]
    IncompleteLine,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

#[derive(Deserialize)]
struct VersionProbe {
    v: u64,
}

/// Serializes `message` as one JSON line, including the trailing `\n`.
pub fn encode_line(message: &Envelope) -> Result<String, CodecError> {
    let mut line = serde_json::to_string(message)?;
    if line.len() > MAX_MESSAGE_BYTES {
        return Err(CodecError::TooLarge {
            limit: MAX_MESSAGE_BYTES,
            actual: line.len(),
        });
    }
    line.push('\n');
    Ok(line)
}

/// Parses one JSON line, with or without its trailing `\n` or `\r\n`.
pub fn decode_line(line: &str) -> Result<Envelope, CodecError> {
    let payload = strip_line_ending(line);
    if payload.len() > MAX_MESSAGE_BYTES {
        return Err(CodecError::TooLarge {
            limit: MAX_MESSAGE_BYTES,
            actual: payload.len(),
        });
    }
    if payload.trim().is_empty() {
        return Err(CodecError::EmptyLine);
    }
    // Check the version first so an incompatible peer gets a clear error even when its payload
    // uses fields or message types this build does not know.
    let probe: VersionProbe = serde_json::from_str(payload)?;
    if probe.v != u64::from(PROTOCOL_VERSION) {
        return Err(CodecError::VersionMismatch {
            expected: PROTOCOL_VERSION,
            found: probe.v,
        });
    }
    let envelope: Envelope = serde_json::from_str(payload)?;
    Ok(envelope)
}

/// Writes one message line and flushes the writer.
pub fn write_message<W: Write>(writer: &mut W, message: &Envelope) -> Result<(), CodecError> {
    let line = encode_line(message)?;
    writer.write_all(line.as_bytes())?;
    writer.flush()?;
    Ok(())
}

/// Reads the next message line. A clean end of stream yields `Ok(None)`; a truncated line,
/// oversized line, empty line, garbage or version mismatch yields an error.
pub fn read_message<R: BufRead>(reader: &mut R) -> Result<Option<Envelope>, CodecError> {
    match read_bounded_line(reader)? {
        None => Ok(None),
        Some(line) => decode_line(&line).map(Some),
    }
}

fn strip_line_ending(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

fn payload_len_without_eol(raw: &[u8]) -> usize {
    let without_nl = raw.strip_suffix(b"\n").unwrap_or(raw);
    without_nl.strip_suffix(b"\r").unwrap_or(without_nl).len()
}

/// Reads one line without ever buffering more than `MAX_MESSAGE_BYTES + 1` payload bytes.
/// Returns the raw line including its terminator.
fn read_bounded_line<R: BufRead>(reader: &mut R) -> Result<Option<String>, CodecError> {
    let mut raw: Vec<u8> = Vec::new();
    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            if raw.is_empty() {
                return Ok(None);
            }
            return Err(CodecError::IncompleteLine);
        }
        if let Some(pos) = available.iter().position(|&b| b == b'\n') {
            let take = pos + 1;
            raw.extend_from_slice(&available[..take]);
            reader.consume(take);
            let payload_len = payload_len_without_eol(&raw);
            if payload_len > MAX_MESSAGE_BYTES {
                return Err(CodecError::TooLarge {
                    limit: MAX_MESSAGE_BYTES,
                    actual: payload_len,
                });
            }
            return Ok(Some(String::from_utf8(raw)?));
        }
        let take = available.len();
        // One extra byte is allowed while waiting for '\n': a trailing '\r' of a CRLF pair.
        if raw.len() + take > MAX_MESSAGE_BYTES + 1 {
            return Err(CodecError::TooLarge {
                limit: MAX_MESSAGE_BYTES,
                actual: raw.len() + take,
            });
        }
        raw.extend_from_slice(available);
        reader.consume(take);
    }
}
