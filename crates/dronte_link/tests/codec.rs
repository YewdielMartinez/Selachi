#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Line codec tests: the 8 MiB limit both ways, CRLF tolerance, empty/garbage lines, truncated
//! UTF-8 and clean EOF.

use std::io::Cursor;

use dronte_link::{
    decode_line, encode_line, read_message, write_message, Attachment, CodecError, Envelope,
    Environment, Message, MAX_MESSAGE_BYTES,
};

#[path = "contract/sample.rs"]
mod sample;
use sample::{revision_1_2_samples, DOC_EXAMPLES};

#[test]
fn size_limit_is_enforced_both_ways() {
    let huge_note = Attachment {
        query: "SELECT 1".into(),
        engine: "mysql".into(),
        columns: vec!["1".into()],
        rows: vec![vec![Some("1".into())]],
        note: Some("x".repeat(MAX_MESSAGE_BYTES)),
        environment: Environment::Local,
    };
    let message = Envelope::new(
        "big",
        Message::SendAttachment {
            target: "chat-1".into(),
            attachment: huge_note,
        },
    );
    let err = encode_line(&message).unwrap_err();
    assert!(matches!(
        err,
        CodecError::TooLarge {
            limit: MAX_MESSAGE_BYTES,
            ..
        }
    ));
    assert!(err.to_string().contains("limit"));

    let text = format!(
        "{{\"v\":1,\"id\":\"{}\",\"type\":\"ping\"}}",
        "y".repeat(MAX_MESSAGE_BYTES)
    );
    let err = decode_line(&text).unwrap_err();
    assert!(matches!(
        err,
        CodecError::TooLarge {
            limit: MAX_MESSAGE_BYTES,
            ..
        }
    ));

    // A message right under the limit still encodes and decodes.
    let fit = Attachment {
        query: String::new(),
        engine: "sqlite".into(),
        columns: Vec::new(),
        rows: Vec::new(),
        note: Some("x".repeat(MAX_MESSAGE_BYTES - 1024)),
        environment: Environment::Local,
    };
    let message = Envelope::new(
        "ok",
        Message::SendAttachment {
            target: "c".into(),
            attachment: fit,
        },
    );
    let line = encode_line(&message).unwrap();
    assert!(line.len() <= MAX_MESSAGE_BYTES + 1);
    assert!(
        decode_line(&line).is_ok(),
        "payload under 8 MiB must decode"
    );
}

#[test]
fn empty_and_garbage_lines_are_rejected() {
    assert!(matches!(
        decode_line("").unwrap_err(),
        CodecError::EmptyLine
    ));
    assert!(matches!(
        decode_line("\n").unwrap_err(),
        CodecError::EmptyLine
    ));
    assert!(matches!(
        decode_line("\r\n").unwrap_err(),
        CodecError::EmptyLine
    ));
    assert!(matches!(
        decode_line("   \t ").unwrap_err(),
        CodecError::EmptyLine
    ));
    for garbage in [
        "garbage",
        "{}",
        "{not json",
        "[1,2,3]",
        r#"{"v":1,"id":"1","type":"no_such_type"}"#,
        r#"{"v":1,"id":"1"}"#,
        r#"{"v":"one","id":"1","type":"ping"}"#,
        r#"{"v":1,"type":"ping"}"#,
    ] {
        assert!(
            matches!(decode_line(garbage).unwrap_err(), CodecError::Json(_)),
            "expected JSON error for {garbage:?}"
        );
    }
}

#[test]
fn writer_and_reader_round_trip_and_tolerate_crlf() {
    let messages: Vec<Envelope> = DOC_EXAMPLES
        .iter()
        .map(|example| decode_line(example).unwrap())
        .chain(revision_1_2_samples())
        .collect();
    let mut bytes = Vec::new();
    for message in &messages {
        write_message(&mut bytes, message).unwrap();
    }
    let mut reader = Cursor::new(bytes.clone());
    for expected in &messages {
        assert_eq!(read_message(&mut reader).unwrap().as_ref(), Some(expected));
    }
    assert_eq!(read_message(&mut reader).unwrap(), None);

    let crlf = String::from_utf8(bytes)
        .unwrap()
        .replace('\n', "\r\n")
        .into_bytes();
    let mut reader = Cursor::new(crlf);
    for expected in &messages {
        assert_eq!(read_message(&mut reader).unwrap().as_ref(), Some(expected));
    }
    assert_eq!(read_message(&mut reader).unwrap(), None);
}

#[test]
fn reader_reports_empty_garbage_truncated_utf8_and_oversize_lines() {
    let mut empty = Cursor::new(b"\n".to_vec());
    assert!(matches!(
        read_message(&mut empty).unwrap_err(),
        CodecError::EmptyLine
    ));

    let mut garbage = Cursor::new(b"not json\n".to_vec());
    assert!(matches!(
        read_message(&mut garbage).unwrap_err(),
        CodecError::Json(_)
    ));

    let mut truncated = Cursor::new(br#"{"v":1,"id":"1","type":"ping""#.to_vec());
    assert!(matches!(
        read_message(&mut truncated).unwrap_err(),
        CodecError::IncompleteLine
    ));

    let mut invalid_utf8 = Cursor::new(vec![0xff, 0xfe, b'\n']);
    assert!(matches!(
        read_message(&mut invalid_utf8).unwrap_err(),
        CodecError::InvalidUtf8(_)
    ));

    let mut oversized = Cursor::new(vec![b'a'; MAX_MESSAGE_BYTES + 32]);
    assert!(matches!(
        read_message(&mut oversized).unwrap_err(),
        CodecError::TooLarge {
            limit: MAX_MESSAGE_BYTES,
            ..
        }
    ));

    let mut oversized_line = Cursor::new({
        let mut data = vec![b'a'; MAX_MESSAGE_BYTES + 1];
        data.push(b'\n');
        data
    });
    assert!(matches!(
        read_message(&mut oversized_line).unwrap_err(),
        CodecError::TooLarge {
            limit: MAX_MESSAGE_BYTES,
            ..
        }
    ));
}

#[test]
fn reader_accepts_clean_eof_after_last_line() {
    let mut bytes = Vec::new();
    write_message(&mut bytes, &Envelope::new("1", Message::Pong)).unwrap();
    let mut reader = Cursor::new(bytes);
    assert!(read_message(&mut reader).unwrap().is_some());
    assert_eq!(read_message(&mut reader).unwrap(), None);
}
