use super::*;
use std::collections::HashMap;
use std::sync::Mutex;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// One canned answer of a [`FixtureServer`].
#[derive(Clone, Default)]
pub(crate) struct Answer {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// Leave out `Content-Length`: the size is known only at the end.
    unsized_body: bool,
}

/// A request as it arrived.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Received {
    pub path: String,
    pub authorization: Option<String>,
}

/// A loopback web server with canned answers that records its requests.
pub(crate) struct FixtureServer {
    pub address: SocketAddr,
    answers: Arc<Mutex<HashMap<String, Answer>>>,
    requests: Arc<Mutex<Vec<Received>>>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl FixtureServer {
    pub(crate) async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let answers: Arc<Mutex<HashMap<String, Answer>>> = Arc::default();
        let requests: Arc<Mutex<Vec<Received>>> = Arc::default();
        let (served, received) = (answers.clone(), requests.clone());
        let task = tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let (served, received) = (served.clone(), received.clone());
                tokio::spawn(async move {
                    let mut head = Vec::new();
                    while !head.ends_with(b"\r\n\r\n") {
                        match socket.read_u8().await {
                            Ok(byte) => head.push(byte),
                            Err(_) => return,
                        }
                    }
                    let head = String::from_utf8_lossy(&head).into_owned();
                    let path = head.split_whitespace().nth(1).unwrap_or_default();
                    received.lock().unwrap().push(Received {
                        path: path.to_owned(),
                        authorization: head.lines().find_map(|line| {
                            let (name, value) = line.split_once(':')?;
                            name.eq_ignore_ascii_case("authorization")
                                .then(|| value.trim().to_owned())
                        }),
                    });
                    let answer = served.lock().unwrap().get(path).cloned().unwrap_or(Answer {
                        status: 404,
                        ..Answer::default()
                    });
                    let mut head = format!("HTTP/1.1 {} Fixture\r\n", answer.status);
                    for (name, value) in &answer.headers {
                        head.push_str(&format!("{name}: {value}\r\n"));
                    }
                    if !answer.unsized_body {
                        head.push_str(&format!("content-length: {}\r\n", answer.body.len()));
                    }
                    head.push_str("connection: close\r\n\r\n");
                    let _ = socket.write_all(head.as_bytes()).await;
                    let _ = socket.write_all(&answer.body).await;
                });
            }
        });
        Self {
            address,
            answers,
            requests,
            task,
        }
    }

    pub(crate) fn url(&self, path: &str) -> Url {
        Url::parse(&format!("http://{}{path}", self.address)).unwrap()
    }

    fn answer(&self, path: &str, answer: Answer) {
        self.answers.lock().unwrap().insert(path.into(), answer);
    }

    pub(crate) fn serve(&self, path: &str, body: &[u8]) {
        self.answer(
            path,
            Answer {
                status: 200,
                body: body.to_vec(),
                ..Answer::default()
            },
        );
    }

    /// Serve `body` without saying how large it is.
    pub(crate) fn serve_unsized(&self, path: &str, body: &[u8]) {
        self.answer(
            path,
            Answer {
                status: 200,
                body: body.to_vec(),
                unsized_body: true,
                ..Answer::default()
            },
        );
    }

    pub(crate) fn status(&self, path: &str, status: u16) {
        self.answer(
            path,
            Answer {
                status,
                ..Answer::default()
            },
        );
    }

    pub(crate) fn redirect(&self, path: &str, to: &str) {
        self.answer(
            path,
            Answer {
                status: 302,
                headers: vec![("location".into(), to.into())],
                ..Answer::default()
            },
        );
    }

    pub(crate) fn requests(&self) -> Vec<Received> {
        self.requests.lock().unwrap().clone()
    }
}

fn hub(base: Url) -> HubAccess {
    HubAccess {
        base,
        authorization: Some(HeaderValue::from_static("Bearer hf_secret")),
    }
}

fn real_hub() -> HubAccess {
    hub(Url::parse("https://huggingface.co").unwrap())
}

async fn read(
    fetcher: &PublicFetcher,
    url: &Url,
    own_repository: bool,
) -> Result<Vec<u8>, ModelCardAssetMissingCode> {
    let mut opened = fetcher
        .open(url, own_repository)
        .await
        .map_err(|refusal| refusal.code)?;
    let mut body = Vec::new();
    while let Some(chunk) = opened.next().await.map_err(|refusal| refusal.code)? {
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

#[test]
fn only_public_internet_addresses_pass() {
    for blocked in [
        "0.0.0.0",
        "10.1.2.3",
        "100.64.0.1",
        "127.0.0.1",
        "127.9.9.9",
        "169.254.169.254",
        "172.16.0.1",
        "172.31.255.255",
        "192.0.0.1",
        "192.0.2.1",
        "192.88.99.1",
        "192.168.1.1",
        "198.18.0.1",
        "198.51.100.1",
        "203.0.113.1",
        "224.0.0.1",
        "255.255.255.255",
        "::",
        "::1",
        "::7f00:1",
        "::ffff:127.0.0.1",
        "::ffff:10.0.0.1",
        "64:ff9b::7f00:1",
        "64:ff9b::a9fe:a9fe",
        "64:ff9b:1::1",
        "100::1",
        "2001::1",
        "2001:db8::1",
        "2002:7f00:1::",
        "3fff::1",
        "fc00::1",
        "fd12:3456::1",
        "fe80::1",
        "fec0::1",
        "ff02::1",
    ] {
        assert!(!is_public(blocked.parse().unwrap()), "{blocked}");
    }
    for public in [
        "1.1.1.1",
        "18.164.174.23",
        "100.63.255.255",
        "172.32.0.1",
        "192.0.1.1",
        "198.17.0.1",
        "::ffff:1.1.1.1",
        "64:ff9b::101:101",
        "2001:4860:4860::8888",
        "2600:9000:2000::1",
    ] {
        assert!(is_public(public.parse().unwrap()), "{public}");
    }
}

#[tokio::test]
async fn local_addresses_are_refused_however_they_are_written() {
    let server = FixtureServer::start().await;
    server.serve("/x.png", b"secret");
    let fetcher = PublicFetcher::new(real_hub()).unwrap();
    let port = server.address.port();
    for address in [
        format!("http://127.0.0.1:{port}/x.png"),
        format!("http://localhost:{port}/x.png"),
        format!("http://LOCALHOST.:{port}/x.png"),
        format!("http://2130706433:{port}/x.png"),
        format!("http://0x7f.1:{port}/x.png"),
        format!("http://0:{port}/x.png"),
        format!("http://[::1]:{port}/x.png"),
        format!("http://[::ffff:127.0.0.1]:{port}/x.png"),
    ] {
        assert_eq!(
            read(&fetcher, &Url::parse(&address).unwrap(), false).await,
            Err(ModelCardAssetMissingCode::BlockedAddress),
            "{address}"
        );
    }
    assert_eq!(server.requests(), [], "nothing was contacted");
}

#[tokio::test]
async fn every_redirect_is_checked_like_the_first_address() {
    let outside = FixtureServer::start().await;
    let inside = FixtureServer::start().await;
    inside.serve("/admin", b"secret");
    let port = inside.address.port();
    let fetcher = PublicFetcher::with_fixtures(real_hub(), [outside.address]);
    for (path, to) in [
        ("/literal", format!("http://127.0.0.1:{port}/admin")),
        ("/name", format!("http://localhost:{port}/admin")),
        ("/v6", format!("http://[::1]:{port}/admin")),
    ] {
        outside.redirect(path, &to);
        assert_eq!(
            read(&fetcher, &outside.url(path), false).await,
            Err(ModelCardAssetMissingCode::BlockedAddress),
            "{to}"
        );
    }
    outside.redirect("/file", "file:///etc/passwd");
    assert_eq!(
        read(&fetcher, &outside.url("/file"), false).await,
        Err(ModelCardAssetMissingCode::UnsupportedAddress)
    );
    assert_eq!(inside.requests(), []);

    outside.serve("/end.png", b"image");
    outside.redirect("/hop", "/end.png");
    assert_eq!(
        read(&fetcher, &outside.url("/hop"), false).await,
        Ok(b"image".to_vec())
    );
    outside.redirect("/loop", "/loop");
    assert_eq!(
        read(&fetcher, &outside.url("/loop"), false).await,
        Err(ModelCardAssetMissingCode::Unreachable)
    );
}

#[tokio::test]
async fn the_token_goes_only_to_hugging_face_for_the_models_own_files() {
    let hugging_face = FixtureServer::start().await;
    let storage = FixtureServer::start().await;
    storage.serve("/blob", b"image");
    hugging_face.redirect("/own.png", storage.url("/blob").as_str());
    hugging_face.serve("/other.png", b"image");
    storage.redirect("/back", hugging_face.url("/other.png").as_str());
    let fetcher = PublicFetcher::with_fixtures(
        hub(hugging_face.url("")),
        [hugging_face.address, storage.address],
    );

    read(&fetcher, &hugging_face.url("/own.png"), true)
        .await
        .unwrap();
    read(&fetcher, &hugging_face.url("/other.png"), false)
        .await
        .unwrap();
    read(&fetcher, &storage.url("/back"), false).await.unwrap();
    let mut with_login = storage.url("/blob");
    with_login.set_username("user").unwrap();
    with_login.set_password(Some("password")).unwrap();
    read(&fetcher, &with_login, true).await.unwrap();

    let sent = |server: &FixtureServer| {
        server
            .requests()
            .into_iter()
            .map(|request| (request.path, request.authorization))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        sent(&hugging_face),
        [
            ("/own.png".into(), Some("Bearer hf_secret".into())),
            ("/other.png".into(), None),
            ("/other.png".into(), None),
        ]
    );
    assert!(sent(&storage).iter().all(|(_, token)| token.is_none()));
}

#[tokio::test]
async fn refusals_say_what_the_server_answered() {
    let server = FixtureServer::start().await;
    server.status("/gone", 410);
    server.status("/gated", 403);
    server.status("/broken", 500);
    let fetcher = PublicFetcher::with_fixtures(real_hub(), [server.address]);
    for (path, expected) in [
        ("/missing", ModelCardAssetMissingCode::NotFound),
        ("/gone", ModelCardAssetMissingCode::NotFound),
        ("/gated", ModelCardAssetMissingCode::AccessRefused),
        ("/broken", ModelCardAssetMissingCode::Unreachable),
    ] {
        assert_eq!(
            read(&fetcher, &server.url(path), false).await,
            Err(expected),
            "{path}"
        );
    }
    let closed = server.url("/x");
    drop(server);
    tokio::task::yield_now().await;
    let refused = fetcher.open(&closed, false).await.err().unwrap();
    assert_eq!(refused.code, ModelCardAssetMissingCode::Unreachable);
    assert!(
        !refused.message.contains("127.0.0.1"),
        "{}",
        refused.message
    );
}
