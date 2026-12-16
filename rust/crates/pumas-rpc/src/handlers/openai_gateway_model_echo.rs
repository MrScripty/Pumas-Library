//! Echo the model ID the client requested in provider answers.
//!
//! A request names a model by the ID `/v1/models` lists (usually its gateway
//! alias); the gateway sends the provider its own ID for that model. The
//! provider answers with its ID in `model`, so without this an OpenAI client
//! would see a different model than it asked for. OpenAI-compatible servers
//! echo the requested ID; this rewrites the top-level `model` of a JSON object
//! answer, and of each `data:` event of a streamed answer, to that ID.
//!
//! Only the `model` value changes: every other member keeps its order and its
//! exact bytes. Anything that is not a JSON object with a string `model` (an
//! SSE comment, `data: [DONE]`, a non-JSON body) passes through unchanged.

use serde::de::{Deserializer, MapAccess, Visitor};
use serde_json::value::RawValue;
use std::fmt;

/// A JSON object's members in order, each value as its original bytes.
struct OrderedMembers<'a>(Vec<(std::borrow::Cow<'a, str>, &'a RawValue)>);

impl<'de> serde::Deserialize<'de> for OrderedMembers<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Members;
        impl<'de> Visitor<'de> for Members {
            type Value = OrderedMembers<'de>;
            fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
                formatter.write_str("a JSON object")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut members = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    members.push(entry);
                }
                Ok(OrderedMembers(members))
            }
        }
        deserializer.deserialize_map(Members)
    }
}

/// `json` with its top-level string `model` replaced by `model`, or `None`
/// when it is not a JSON object with a string `model` (it is then sent as is).
pub(super) fn echo_in_json(json: &[u8], model: &str) -> Option<Vec<u8>> {
    let OrderedMembers(members) = serde_json::from_slice(json).ok()?;
    let mut found = false;
    let mut out = Vec::with_capacity(json.len() + model.len());
    out.push(b'{');
    for (index, (key, value)) in members.iter().enumerate() {
        if index > 0 {
            out.push(b',');
        }
        serde_json::to_writer(&mut out, key).ok()?;
        out.push(b':');
        if key == "model" {
            if !value.get().starts_with('"') {
                return None;
            }
            found = true;
            serde_json::to_writer(&mut out, model).ok()?;
        } else {
            out.extend_from_slice(value.get().as_bytes());
        }
    }
    out.push(b'}');
    found.then_some(out)
}

/// Rewrites the `data:` events of a server-sent event stream as they arrive.
/// A line split across chunks is held until its end arrives; every complete
/// line is passed on at once, so streaming is not delayed.
pub(super) struct SseModelEcho {
    model: String,
    partial: Vec<u8>,
}

impl SseModelEcho {
    pub(super) fn new(model: String) -> Self {
        Self {
            model,
            partial: Vec::new(),
        }
    }

    /// The complete lines of `chunk` (with any held start), rewritten.
    pub(super) fn push(&mut self, chunk: &[u8]) -> Vec<u8> {
        let Some(last_newline) = chunk.iter().rposition(|byte| *byte == b'\n') else {
            self.partial.extend_from_slice(chunk);
            return Vec::new();
        };
        let mut complete = std::mem::take(&mut self.partial);
        complete.extend_from_slice(&chunk[..=last_newline]);
        self.partial.extend_from_slice(&chunk[last_newline + 1..]);
        let mut out = Vec::with_capacity(complete.len() + self.model.len());
        for line in complete.split_inclusive(|byte| *byte == b'\n') {
            self.rewrite_line(line, &mut out);
        }
        out
    }

    /// Whatever is held when the stream ends (a last line with no newline).
    pub(super) fn finish(&mut self) -> Vec<u8> {
        let partial = std::mem::take(&mut self.partial);
        let mut out = Vec::with_capacity(partial.len());
        if !partial.is_empty() {
            self.rewrite_line(&partial, &mut out);
        }
        out
    }

    fn rewrite_line(&self, line: &[u8], out: &mut Vec<u8>) {
        let content_end = line
            .iter()
            .rposition(|byte| *byte != b'\n' && *byte != b'\r')
            .map_or(0, |index| index + 1);
        let (content, ending) = line.split_at(content_end);
        if let Some(payload) = content.strip_prefix(b"data:") {
            let payload = payload.strip_prefix(b" ").unwrap_or(payload);
            if let Some(echoed) = echo_in_json(payload, &self.model) {
                out.extend_from_slice(b"data: ");
                out.extend_from_slice(&echoed);
                out.extend_from_slice(ending);
                return;
            }
        }
        out.extend_from_slice(line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_top_level_model_changes_and_every_other_byte_is_kept() {
        let body = br#"{"id":"c1","object":"chat.completion","created":7,"model":"models/llama/llama-q4.gguf","choices":[{"index":0,"message":{"role":"assistant","content":"hi","model":"inner"}}],"usage":{"prompt_tokens":1.50e1}}"#;
        let echoed = echo_in_json(body, "llama").unwrap();
        assert_eq!(
            std::str::from_utf8(&echoed).unwrap(),
            r#"{"id":"c1","object":"chat.completion","created":7,"model":"llama","choices":[{"index":0,"message":{"role":"assistant","content":"hi","model":"inner"}}],"usage":{"prompt_tokens":1.50e1}}"#
        );
    }

    #[test]
    fn answers_without_a_string_model_pass_through() {
        for body in [
            &br#"{"id":"c1"}"#[..],
            br#"{"model":7}"#,
            br#"[{"model":"x"}]"#,
            b"[DONE]",
            b"not json",
        ] {
            assert_eq!(echo_in_json(body, "llama"), None);
        }
    }

    #[test]
    fn streamed_events_are_rewritten_across_chunk_splits() {
        let stream = b": keep-alive\r\n\r\ndata: {\"model\":\"provider-id\",\"choices\":[]}\r\n\r\ndata: {\"model\":\"provider-id\"}\n\ndata: [DONE]\n\n";
        let expected = b": keep-alive\r\n\r\ndata: {\"model\":\"llama\",\"choices\":[]}\r\n\r\ndata: {\"model\":\"llama\"}\n\ndata: [DONE]\n\n";
        for split in 0..stream.len() {
            let mut echo = SseModelEcho::new("llama".into());
            let mut out = echo.push(&stream[..split]);
            out.extend(echo.push(&stream[split..]));
            out.extend(echo.finish());
            assert_eq!(
                String::from_utf8_lossy(&out),
                String::from_utf8_lossy(expected),
                "split at {split}"
            );
        }
    }

    #[test]
    fn a_last_line_without_a_newline_is_flushed_at_the_end() {
        let mut echo = SseModelEcho::new("llama".into());
        assert!(echo.push(b"data: {\"model\":\"p\"}").is_empty());
        assert_eq!(echo.finish(), b"data: {\"model\":\"llama\"}");
    }
}
