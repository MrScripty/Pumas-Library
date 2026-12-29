//! Decoding a connector's JSON lines at the process boundary (ADR 0017
//! section 5).
//!
//! Each line is bounded in length, its protocol version must be one the
//! manifest supports, fields the manifest does not name are ignored, and
//! connector event types are mapped onto Pumas's closed event set. A line
//! that is not a JSON object is malformed; a type the manifest does not map
//! is reported as unknown. The strings carried in `error` and `message` are
//! returned as the connector wrote them: the caller redacts them before
//! they reach status or logs.

use crate::plugins::connector::{
    Connector, ConnectorEndpoint, ConnectorEvent, EventMapping, Events,
};
use serde_json::Value;
use std::io::BufRead;

/// The longest line read from a connector. A connector line carries counts,
/// codes and short messages, never prompt or answer text, so this bounds
/// the memory a misbehaving connector can make Pumas hold, not the
/// protocol.
pub const MAX_LINE_BYTES: usize = 64 * 1024;

/// One line read with [`read_bounded_line`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BoundedLine {
    Line(Vec<u8>),
    /// The line was longer than the bound; its bytes were discarded.
    TooLong {
        bytes: usize,
    },
}

/// Read up to the next `\n`, holding at most `max` bytes. `None` at end of
/// stream. A longer line is consumed and reported as [`BoundedLine::TooLong`].
pub fn read_bounded_line<R: BufRead>(
    reader: &mut R,
    max: usize,
) -> std::io::Result<Option<BoundedLine>> {
    let mut line = Vec::new();
    let mut total = 0usize;
    let mut saw_any = false;
    loop {
        let buffer = reader.fill_buf()?;
        if buffer.is_empty() {
            return Ok(if !saw_any {
                None
            } else if total > max {
                Some(BoundedLine::TooLong { bytes: total })
            } else {
                Some(BoundedLine::Line(line))
            });
        }
        saw_any = true;
        let (chunk, done) = match buffer.iter().position(|byte| *byte == b'\n') {
            Some(at) => (&buffer[..at], Some(at + 1)),
            None => (buffer, None),
        };
        total = total.saturating_add(chunk.len());
        if total <= max {
            line.extend_from_slice(chunk);
        } else {
            line = Vec::new();
        }
        let consumed = done.unwrap_or(buffer.len());
        reader.consume(consumed);
        if done.is_some() {
            return Ok(Some(if total > max {
                BoundedLine::TooLong { bytes: total }
            } else {
                BoundedLine::Line(line)
            }));
        }
    }
}

/// A connector event mapped onto Pumas's closed set.
#[derive(Debug, Clone, PartialEq)]
pub struct EventRecord {
    pub event: ConnectorEvent,
    /// The connector's own type name.
    pub source_type: String,
    pub engine: Option<Value>,
    pub capabilities: Vec<String>,
    pub retry_in_ms: Option<u64>,
    /// Whether the network refused the box token (`reconnecting`).
    pub token_refused: bool,
    pub outcome: Option<String>,
    /// The endpoint a `call` names, translated from its path.
    pub endpoint: Option<ConnectorEndpoint>,
    /// The path a `call` named when the manifest maps none.
    pub unmapped_endpoint: Option<String>,
    pub reason: Option<String>,
    /// Whether `reason` is one the manifest lists as terminal.
    pub terminal_reason: bool,
    pub code: Option<String>,
    pub message: Option<String>,
    /// Whether a `notice` is about an update of the connector.
    pub about_update: bool,
}

/// What one line decoded to.
#[derive(Debug, Clone, PartialEq)]
pub enum DecodedLine {
    Event(Box<EventRecord>),
    /// A line of a one-shot command's result protocol (`confirm`,
    /// `enrolled`, `configured`): its type and the whole object. Never
    /// logged, because it may carry a secret.
    Result {
        result_type: String,
        line: Value,
    },
    /// A type the manifest does not map.
    Unknown {
        source_type: String,
    },
    /// The line's version is not one the manifest supports.
    UnsupportedVersion {
        found: String,
        supported: Vec<u32>,
    },
    Malformed {
        reason: String,
    },
}

/// Decodes lines for one connector.
#[derive(Debug, Clone, Copy)]
pub struct LineDecoder<'a> {
    connector: &'a Connector,
}

impl<'a> LineDecoder<'a> {
    pub fn new(connector: &'a Connector) -> Self {
        Self { connector }
    }

    fn events(&self) -> &'a Events {
        &self.connector.events
    }

    /// Decode one line. Types the event map names become events; any other
    /// type becomes a [`DecodedLine::Result`] when `results` is true (a
    /// one-shot command) and [`DecodedLine::Unknown`] otherwise.
    pub fn decode(&self, line: &[u8], results: bool) -> DecodedLine {
        let value: Value = match serde_json::from_slice(line) {
            Ok(value @ Value::Object(_)) => value,
            Ok(_) => {
                return DecodedLine::Malformed {
                    reason: "the line is not a JSON object".into(),
                }
            }
            Err(error) => {
                return DecodedLine::Malformed {
                    reason: format!("the line is not JSON: {error}"),
                }
            }
        };
        let version = &self.events().version;
        let supported = match value.pointer(&version.field) {
            Some(Value::Number(number)) => number
                .as_u64()
                .and_then(|found| u32::try_from(found).ok())
                .filter(|found| version.supported.contains(found))
                .map(|_| ())
                .ok_or_else(|| number.to_string()),
            Some(other) => Err(other.to_string()),
            None => Err("none".to_owned()),
        };
        if let Err(found) = supported {
            return DecodedLine::UnsupportedVersion {
                found,
                supported: version.supported.clone(),
            };
        }
        let type_field = if results {
            &self.connector.results.type_field
        } else {
            &self.events().type_field
        };
        let Some(source_type) = value.pointer(type_field).and_then(Value::as_str) else {
            return DecodedLine::Malformed {
                reason: format!("the line has no string at {type_field}"),
            };
        };
        let source_type = source_type.to_owned();
        match self.events().map.get(&source_type) {
            Some(mapping) => DecodedLine::Event(Box::new(map_event(mapping, source_type, &value))),
            None if results => DecodedLine::Result {
                result_type: source_type,
                line: value,
            },
            None => DecodedLine::Unknown { source_type },
        }
    }
}

fn string_at(value: &Value, pointer: Option<&str>) -> Option<String> {
    pointer
        .and_then(|pointer| value.pointer(pointer))
        .and_then(Value::as_str)
        .map(str::to_owned)
}

fn map_event(mapping: &EventMapping, source_type: String, value: &Value) -> EventRecord {
    let mut record = EventRecord {
        event: mapping.event(),
        source_type,
        engine: None,
        capabilities: Vec::new(),
        retry_in_ms: None,
        token_refused: false,
        outcome: None,
        endpoint: None,
        unmapped_endpoint: None,
        reason: None,
        terminal_reason: false,
        code: None,
        message: None,
        about_update: false,
    };
    let EventMapping::Detailed(detailed) = mapping else {
        return record;
    };
    record.engine = detailed
        .engine
        .as_deref()
        .and_then(|pointer| value.pointer(pointer))
        .cloned();
    record.capabilities = detailed
        .capabilities
        .as_deref()
        .and_then(|pointer| value.pointer(pointer))
        .and_then(Value::as_array)
        .map(|names| {
            names
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    record.retry_in_ms = detailed
        .retry_in_ms
        .as_deref()
        .and_then(|pointer| value.pointer(pointer))
        .and_then(Value::as_u64);
    record.token_refused = detailed
        .token_refused
        .as_deref()
        .and_then(|pointer| value.pointer(pointer))
        .and_then(Value::as_bool)
        .unwrap_or(false);
    record.outcome = string_at(value, detailed.outcome.as_deref());
    if let Some(endpoint) = &detailed.endpoint {
        if let Some(path) = string_at(value, Some(&endpoint.field)) {
            match endpoint.paths.get(&path) {
                Some(name) => record.endpoint = Some(*name),
                None => record.unmapped_endpoint = Some(path),
            }
        }
    }
    record.reason = string_at(value, detailed.reason.as_deref());
    record.terminal_reason = record
        .reason
        .as_ref()
        .is_some_and(|reason| detailed.terminal_reasons.contains(reason));
    record.code = string_at(value, detailed.code.as_deref());
    record.message = string_at(value, detailed.message.as_deref());
    record.about_update = record
        .code
        .as_ref()
        .is_some_and(|code| detailed.update_codes.contains(code));
    record
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn connector() -> Connector {
        let source = include_str!("../../../../../launcher-data/plugins/community-tokens.json");
        let manifest: crate::plugins::connector::ConnectorManifest =
            serde_json::from_str(source).expect("the shipped connector manifest decodes");
        manifest.connector
    }

    #[test]
    fn lines_are_bounded_and_a_long_line_is_discarded_whole() {
        let mut input = Cursor::new(b"short\n0123456789ABC\nlast".to_vec());
        assert_eq!(
            read_bounded_line(&mut input, 8).unwrap(),
            Some(BoundedLine::Line(b"short".to_vec()))
        );
        assert_eq!(
            read_bounded_line(&mut input, 8).unwrap(),
            Some(BoundedLine::TooLong { bytes: 13 })
        );
        assert_eq!(
            read_bounded_line(&mut input, 8).unwrap(),
            Some(BoundedLine::Line(b"last".to_vec()))
        );
        assert_eq!(read_bounded_line(&mut input, 8).unwrap(), None);
    }

    #[test]
    fn events_map_onto_the_closed_set_and_ignore_unknown_fields() {
        let connector = connector();
        let decoder = LineDecoder::new(&connector);
        let DecodedLine::Event(call) = decoder.decode(
            br#"{"v":1,"type":"call","time":"t","endpoint":"/v1/chat/completions","outcome":"refused","later_field":{"x":1}}"#,
            false,
        ) else {
            panic!("a call event");
        };
        assert_eq!(call.event, ConnectorEvent::Call);
        assert_eq!(call.endpoint, Some(ConnectorEndpoint::Chat));
        assert_eq!(call.outcome.as_deref(), Some("refused"));

        // The gateway puts its update command on every notice it sends to a
        // running box, so only the code says what one is about.
        for (code, about_update) in [
            (r#""code":"update_available","#, true),
            (r#""code":"unsupported_version","#, true),
            (r#""code":"maintenance","#, false),
            ("", false),
        ] {
            let line = format!(
                r#"{{"v":1,"type":"update_notice","level":"info",{code}"message":"Hello","update_command":"ct-agent update"}}"#
            );
            let DecodedLine::Event(notice) = decoder.decode(line.as_bytes(), false) else {
                panic!("a notice event");
            };
            assert_eq!(notice.event, ConnectorEvent::Notice);
            assert_eq!(notice.message.as_deref(), Some("Hello"));
            assert_eq!(notice.about_update, about_update, "{line}");
        }

        let DecodedLine::Event(stopped) = decoder.decode(
            br#"{"v":1,"type":"stopped","reason":"already_serving"}"#,
            false,
        ) else {
            panic!("a stopped event");
        };
        assert!(stopped.terminal_reason);

        let DecodedLine::Event(retry) = decoder.decode(
            br#"{"v":1,"type":"disconnected","retry_in_ms":1500}"#,
            false,
        ) else {
            panic!("a disconnected event");
        };
        assert_eq!(retry.event, ConnectorEvent::Reconnecting);
        assert_eq!(retry.retry_in_ms, Some(1500));
        assert_eq!(retry.reason, None);
        assert!(!retry.token_refused);

        // ct-agent's `disconnected` (internal/agent/event): why the
        // connection ended, and whether the gateway refused the box token.
        let DecodedLine::Event(off) = decoder.decode(
            br#"{"v":1,"type":"disconnected","time":"t","reason":"box switched off by the gateway steward","was_connected":true,"token_refused":false,"retry_in_ms":1000}"#,
            false,
        ) else {
            panic!("a disconnected event");
        };
        assert_eq!(
            off.reason.as_deref(),
            Some("box switched off by the gateway steward")
        );
        assert!(!off.token_refused);
        assert!(!off.terminal_reason);
        let DecodedLine::Event(refused) = decoder.decode(
            br#"{"v":1,"type":"disconnected","reason":"the gateway refused the box token","was_connected":false,"token_refused":true,"retry_in_ms":2000}"#,
            false,
        ) else {
            panic!("a disconnected event");
        };
        assert!(refused.token_refused);
        assert_eq!(refused.retry_in_ms, Some(2000));
    }

    #[test]
    fn versions_types_and_malformed_lines_are_told_apart() {
        let connector = connector();
        let decoder = LineDecoder::new(&connector);
        assert_eq!(
            decoder.decode(br#"{"v":2,"type":"starting"}"#, false),
            DecodedLine::UnsupportedVersion {
                found: "2".into(),
                supported: vec![1]
            }
        );
        assert_eq!(
            decoder.decode(br#"{"v":1,"type":"surprise"}"#, false),
            DecodedLine::Unknown {
                source_type: "surprise".into()
            }
        );
        assert!(matches!(
            decoder.decode(b"not json", false),
            DecodedLine::Malformed { .. }
        ));
        assert!(matches!(
            decoder.decode(br#"{"v":1,"type":"enrolled","box_token":"x"}"#, true),
            DecodedLine::Result { ref result_type, .. } if result_type == "enrolled"
        ));
    }
}
