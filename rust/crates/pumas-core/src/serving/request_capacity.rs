//! Reading how many requests a served model's runtime takes at once.
//!
//! llama.cpp (`llama-server`, b10883 and b12977) and Basalt (0.5.6, 0.5.7)
//! list their slots at `GET /slots`: one row per slot with its context
//! (`n_ctx`) and whether it is serving a request (`is_processing`). Basalt
//! answers without a key when, as Pumas launches it, none is set. A read
//! that fails or takes longer than [`SLOTS_READ_BUDGET`] says nothing about
//! the runtime's health: the caller falls back to what Pumas launched it with.

use std::time::Duration;

use futures::StreamExt;
use serde::Deserialize;

use crate::models::RuntimeEndpointUrl;

/// How long a status read waits for a runtime's slots. llama-server answers
/// `/slots` from its task loop between decode batches, so a long prompt batch
/// can hold the answer past this; the read then reports the launch value
/// instead, without a busy count. The runtimes are read concurrently, so a
/// status read waits at most this long however many models are served.
pub const SLOTS_READ_BUDGET: Duration = Duration::from_millis(500);

/// A `/slots` answer larger than this is not a slot list (a row is about
/// 1 KiB with its sampling parameters; Basalt allows at most 8 slots).
const SLOTS_BODY_LIMIT: usize = 1 << 20;

/// What a runtime reported about its slots.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LiveSlots {
    pub slots: u32,
    pub busy: u32,
    /// The smallest context of any slot, in tokens.
    pub context_per_request: Option<u32>,
}

#[derive(Deserialize)]
struct SlotRow {
    #[serde(default)]
    n_ctx: Option<u64>,
    #[serde(default)]
    is_processing: bool,
}

/// The slots in a `/slots` body, or `None` when it is not a slot list.
pub fn parse_slots(body: &[u8]) -> Option<LiveSlots> {
    let rows: Vec<SlotRow> = serde_json::from_slice(body).ok()?;
    if rows.is_empty() {
        return None;
    }
    Some(LiveSlots {
        slots: u32::try_from(rows.len()).ok()?,
        busy: u32::try_from(rows.iter().filter(|row| row.is_processing).count()).ok()?,
        context_per_request: rows
            .iter()
            .filter_map(|row| row.n_ctx)
            .filter(|tokens| *tokens > 0)
            .min()
            .and_then(|tokens| u32::try_from(tokens).ok()),
    })
}

/// Reads a loopback runtime's `/slots` within [`SLOTS_READ_BUDGET`].
pub async fn read_live_slots(endpoint: &RuntimeEndpointUrl) -> Option<LiveSlots> {
    let url = url::Url::parse(endpoint.as_str()).ok()?;
    // Only runtimes Pumas runs on this machine are asked.
    let loopback = match url.host()? {
        url::Host::Ipv4(address) => address.is_loopback(),
        url::Host::Ipv6(address) => address.is_loopback(),
        url::Host::Domain(name) => name.eq_ignore_ascii_case("localhost"),
    };
    if !loopback {
        return None;
    }
    let slots_url = url::Url::parse(&format!(
        "{}/slots",
        endpoint.as_str().trim_end_matches('/')
    ))
    .ok()?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(SLOTS_READ_BUDGET)
        .build()
        .ok()?;
    tokio::time::timeout(SLOTS_READ_BUDGET, async move {
        let response = client.get(slots_url).send().await.ok()?;
        if !response.status().is_success() {
            return None;
        }
        let mut body = Vec::new();
        let mut stream = response.bytes_stream();
        while let Some(chunk) = stream.next().await {
            let chunk = chunk.ok()?;
            if body.len() + chunk.len() > SLOTS_BODY_LIMIT {
                return None;
            }
            body.extend_from_slice(&chunk);
        }
        parse_slots(&body)
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_llama_cpp_slot_list_gives_slots_busy_and_context() {
        // As llama-server b10883 answered with `-np 4 -no-kvu -c 8192`.
        let body = br#"[
            {"id":0,"n_ctx":2048,"speculative":false,"is_processing":true},
            {"id":1,"n_ctx":2048,"speculative":false,"is_processing":false},
            {"id":2,"n_ctx":2048,"speculative":false,"is_processing":true},
            {"id":3,"n_ctx":2048,"speculative":false,"is_processing":false}
        ]"#;
        assert_eq!(
            parse_slots(body),
            Some(LiveSlots {
                slots: 4,
                busy: 2,
                context_per_request: Some(2048),
            })
        );
    }

    #[test]
    fn a_basalt_slot_list_reads_the_same_way() {
        let body = br#"[{"id":0,"n_ctx":32768,"is_processing":false,"state":"idle"}]"#;
        assert_eq!(
            parse_slots(body).map(|live| (live.slots, live.busy)),
            Some((1, 0))
        );
    }

    #[test]
    fn anything_else_is_not_a_slot_list() {
        assert_eq!(parse_slots(b"[]"), None);
        assert_eq!(parse_slots(br#"{"error":"slots disabled"}"#), None);
        assert_eq!(parse_slots(b"not json"), None);
    }

    #[tokio::test]
    async fn a_runtime_off_this_machine_is_not_asked() {
        let remote = RuntimeEndpointUrl::parse("http://192.0.2.1:8080").unwrap();
        assert_eq!(read_live_slots(&remote).await, None);
    }

    #[tokio::test]
    async fn a_fake_runtime_reports_its_slots() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = vec![0u8; 1024];
            let read = socket.read(&mut request).await.unwrap();
            assert!(String::from_utf8_lossy(&request[..read]).starts_with("GET /slots "));
            let body = r#"[{"id":0,"n_ctx":4096,"is_processing":true},{"id":1,"n_ctx":4096,"is_processing":false}]"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await.unwrap();
        });
        let endpoint = RuntimeEndpointUrl::parse(format!("http://{address}")).unwrap();
        assert_eq!(
            read_live_slots(&endpoint).await,
            Some(LiveSlots {
                slots: 2,
                busy: 1,
                context_per_request: Some(4096),
            })
        );
        server.await.unwrap();
    }
}
