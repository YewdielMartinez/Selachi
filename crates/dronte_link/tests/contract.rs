#![allow(clippy::unwrap_used, clippy::expect_used)]

//! Contract tests: every JSON example of `docs/puente.md` decodes and re-encodes to the very same
//! line; the revision 1.2 types round-trip; unknown fields are ignored; a different major version
//! is a clear error; no message carries host, user or password keys.

use serde_json::Value;

use dronte_link::{
    decode_line, encode_line, CodecError, ContextEnvironment, Envelope, FocusContext, Mention,
    MentionCandidate, Message, SqlStatus, Target, PROTOCOL_VERSION,
};

#[path = "contract/sample.rs"]
mod sample;
use sample::{revision_1_2_samples, DOC_EXAMPLES};

#[test]
fn every_documented_example_decodes_and_reencodes_identically() {
    assert_eq!(DOC_EXAMPLES.len(), 22);
    for example in DOC_EXAMPLES {
        let envelope = decode_line(example).unwrap_or_else(|e| panic!("{example}: {e}"));
        assert_eq!(envelope.v, PROTOCOL_VERSION);
        let line = encode_line(&envelope).unwrap();
        assert_eq!(line, format!("{example}\n"), "re-encode changed {example}");
        assert_eq!(decode_line(line.trim_end_matches('\n')).unwrap(), envelope);
        assert_eq!(decode_line(&format!("{example}\r\n")).unwrap(), envelope);
    }
}

#[test]
fn revision_1_2_types_round_trip_as_lines() {
    let samples = revision_1_2_samples();
    for message in &samples {
        let line = encode_line(message).unwrap();
        assert!(line.ends_with('\n'));
        assert_eq!(line.matches('\n').count(), 1);
        assert_eq!(decode_line(&line).unwrap(), *message);
        assert_eq!(decode_line(line.trim_end_matches('\n')).unwrap(), *message);
        // Optional fields absent from the wire when empty.
        let value: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(value["v"], PROTOCOL_VERSION);
    }

    // `max_rows` defaults to 50 and `hops` to 1 when omitted.
    let rows = decode_line(r#"{"v":1,"id":"a","type":"mention_rows","mention":{"kind":"result"}}"#)
        .unwrap();
    assert_eq!(
        rows.kind,
        Message::MentionRows {
            mention: Mention::Result,
            max_rows: 50,
        }
    );
    let diagram = decode_line(
        r#"{"v":1,"id":"b","type":"mention_cards","cards":[{"mention":{"kind":"diagram","table":"clientes"},"title":"Diagrama"}]}"#,
    )
    .unwrap();
    match diagram.kind {
        Message::MentionCards { cards } => {
            assert_eq!(
                cards[0].mention,
                Mention::Diagram {
                    table: "clientes".into(),
                    hops: 1,
                }
            );
            assert!(cards[0].svg.is_none());
            assert!(cards[0].rows.is_empty());
        }
        other => panic!("unexpected {other:?}"),
    }

    // A `project_link` without label and env_file_detected decodes with defaults.
    let link =
        decode_line(r#"{"v":1,"id":"c","type":"project_link","environment":"testing"}"#).unwrap();
    assert_eq!(
        link.kind,
        Message::ProjectLink {
            connection_label: None,
            environment: ContextEnvironment::Testing,
            env_file_detected: false,
        }
    );
    // Fields with value are omitted when None/empty.
    let line = encode_line(&Envelope::new(
        "d",
        Message::SqlValidation {
            status: SqlStatus::Ok,
            issues: Vec::new(),
        },
    ))
    .unwrap();
    assert_eq!(
        line,
        "{\"v\":1,\"id\":\"d\",\"type\":\"sql_validation\",\"status\":\"ok\"}\n"
    );
}

#[test]
fn envelope_shape_is_flat_with_type_tag() {
    let line = encode_line(&Envelope::new("hello-1", Message::Ping)).unwrap();
    assert_eq!(line, "{\"v\":1,\"id\":\"hello-1\",\"type\":\"ping\"}\n");
    let value: Value = serde_json::from_str(line.trim()).unwrap();
    assert_eq!(value["v"], PROTOCOL_VERSION);
    assert_eq!(value["id"], "hello-1");
    assert_eq!(value["type"], "ping");
}

#[test]
fn unknown_fields_are_ignored() {
    for example in DOC_EXAMPLES {
        let mut value: Value = serde_json::from_str(example).unwrap();
        let object = value.as_object_mut().unwrap();
        object.insert("future_field".into(), Value::Bool(true));
        object.insert("another".into(), Value::String("x".into()));
        let line = format!("{}\n", serde_json::to_string(&value).unwrap());
        assert_eq!(decode_line(&line).unwrap(), decode_line(example).unwrap());
    }
    for message in revision_1_2_samples() {
        let mut value: Value = serde_json::to_value(&message).unwrap();
        value
            .as_object_mut()
            .unwrap()
            .insert("future_field".into(), Value::Number(7.into()));
        let line = format!("{}\n", serde_json::to_string(&value).unwrap());
        assert_eq!(decode_line(&line).unwrap(), message);
    }
}

#[test]
fn no_message_carries_host_user_or_password() {
    fn check_keys(value: &Value) {
        match value {
            Value::Object(map) => {
                for (key, child) in map {
                    let lower = key.to_ascii_lowercase();
                    assert!(
                        lower != "password" && lower != "host" && lower != "user",
                        "forbidden key {key:?} in message"
                    );
                    check_keys(child);
                }
            }
            Value::Array(items) => items.iter().for_each(check_keys),
            _ => {}
        }
    }

    let mut all: Vec<Envelope> = DOC_EXAMPLES
        .iter()
        .map(|example| decode_line(example).unwrap())
        .collect();
    all.extend(revision_1_2_samples());
    for message in &all {
        let line = encode_line(message).unwrap();
        let value: Value = serde_json::from_str(line.trim()).unwrap();
        check_keys(&value);
        for forbidden in ["\"password\"", "\"host\"", "\"user\""] {
            assert!(
                !line.contains(forbidden),
                "forbidden key {forbidden} in {line}"
            );
        }
    }
}

#[test]
fn different_protocol_version_is_a_clear_error() {
    let mut value = serde_json::to_value(Envelope::new("1", Message::Ping)).unwrap();
    value["v"] = Value::from(2);
    let err = decode_line(&serde_json::to_string(&value).unwrap()).unwrap_err();
    assert!(matches!(
        err,
        CodecError::VersionMismatch {
            expected: PROTOCOL_VERSION,
            found: 2
        }
    ));
    let text = err.to_string();
    assert!(text.contains("unsupported protocol version 2"), "{text}");
    assert!(text.contains("version 1"), "{text}");

    // Even an unknown message type from a newer major version gets the version error first.
    let future = r#"{"v":2,"id":"x","type":"from_the_future","payload":{}}"#;
    let err = decode_line(future).unwrap_err();
    assert!(matches!(
        err,
        CodecError::VersionMismatch {
            expected: PROTOCOL_VERSION,
            found: 2
        }
    ));
}

#[test]
fn sample_types_match_the_protocol() {
    // A couple of explicit shapes of revision 1.2 messages so a wire rename is caught.
    let line = encode_line(&Envelope::new(
        "n",
        Message::NewChat {
            title: "t".into(),
            project: None,
            agent: Some("claude".into()),
            prompt: Some("p".into()),
            attachment: None,
        },
    ))
    .unwrap();
    assert_eq!(
        line,
        "{\"v\":1,\"id\":\"n\",\"type\":\"new_chat\",\"title\":\"t\",\"agent\":\"claude\",\"prompt\":\"p\"}\n"
    );
    let line = encode_line(&Envelope::new(
        "p",
        Message::ProjectOpened {
            name: "n".into(),
            path: "C:\\p".into(),
        },
    ))
    .unwrap();
    assert_eq!(
        line,
        "{\"v\":1,\"id\":\"p\",\"type\":\"project_opened\",\"name\":\"n\",\"path\":\"C:\\\\p\"}\n"
    );
    let target = Target {
        id: "chat-1".into(),
        title: "Revisar pedidos".into(),
        project: "facturacion".into(),
        agent: "opencode".into(),
        focused: true,
    };
    let line = encode_line(&Envelope::new(
        "t",
        Message::Targets {
            targets: vec![target],
        },
    ))
    .unwrap();
    assert!(line.contains("\"focused\":true"));
    let focus = FocusContext {
        connection_label: Some("Local".into()),
        sql: Some("SELECT 1".into()),
    };
    let line = encode_line(&Envelope::new(
        "f",
        Message::Focus {
            context: Some(focus),
        },
    ))
    .unwrap();
    assert_eq!(
        line,
        "{\"v\":1,\"id\":\"f\",\"type\":\"focus\",\"context\":{\"connection_label\":\"Local\",\"sql\":\"SELECT 1\"}}\n"
    );
    let candidate = MentionCandidate {
        mention: Mention::Query {
            name: "clientes activos".into(),
        },
        kind: "query".into(),
        label: "query:clientes activos".into(),
        detail: Some("Informes".into()),
    };
    let line = encode_line(&Envelope::new(
        "c",
        Message::MentionCandidates {
            candidates: vec![candidate],
        },
    ))
    .unwrap();
    assert!(line.contains("\"label\":\"query:clientes activos\""));
}
