//! What the small web servers of tests share. Compiled for tests only.

use crate::discovery::HTTP_DISCOVERY_PATH;
use std::future::Future;
use std::io::Result;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

/// Accept the next connection that is meant for the test, with all its bytes
/// still to read. Use it where the client sends a request at once.
///
/// Other programs look for running Pumas instances with a request to every local
/// port that listens, so also to a test server. They get a 404, and the test
/// does not see them. Only that one path is left out: a request that Pumas
/// sends to a wrong path reaches the test. Tests of the discovery itself accept
/// without this.
pub async fn accept(listener: &TcpListener) -> Result<(TcpStream, SocketAddr)> {
    loop {
        let (mut socket, peer) = listener.accept().await?;
        if !is_foreign(&mut socket).await {
            return Ok((socket, peer));
        }
    }
}

/// Whether no connection waits. A program that looks for Pumas does not count;
/// a connection without any request does.
///
/// The system may report a connection a little after it was made. So this makes
/// one itself: all that were made before it are accepted before it.
pub async fn nobody_connected(listener: &TcpListener) -> bool {
    let last = TcpStream::connect(listener.local_addr().unwrap())
        .await
        .unwrap();
    let last_address = last.local_addr().unwrap();
    let mut nobody = true;
    loop {
        // Up to its own, or that would count for whoever accepts next.
        match listener.accept().await {
            Ok((_, peer)) if peer == last_address => return nobody,
            Err(_) => return false,
            Ok((mut socket, _)) => nobody &= is_foreign(&mut socket).await,
        }
    }
}

/// Run `work`, which must end without connecting to `listener`.
pub async fn without_connecting<T>(listener: &TcpListener, work: impl Future<Output = T>) -> T {
    // Work that waits for an answer to its request never ends by itself.
    let done = tokio::time::timeout(Duration::from_secs(10), work).await;
    assert!(nobody_connected(listener).await, "a request was sent");
    done.expect("the work ends in time")
}

/// Answer the request with a 404 if its sender looks for Pumas.
async fn is_foreign(socket: &mut TcpStream) -> bool {
    // A connection that sends nothing, or stops in between, is for the test.
    let limit = Duration::from_secs(1);
    if !matches!(
        tokio::time::timeout(limit, looks_for_pumas(socket)).await,
        Ok(true)
    ) {
        return false;
    }
    eprintln!("test server: ignored a request of another program that looks for Pumas");
    let _ = tokio::time::timeout(Duration::from_secs(1), refuse(socket)).await;
    true
}

async fn looks_for_pumas(socket: &TcpStream) -> bool {
    let looked_for = format!("GET {HTTP_DISCOVERY_PATH} ").into_bytes();
    let mut start = vec![0; looked_for.len()];
    loop {
        match socket.peek(&mut start).await {
            // An error or an early end is for the test to see.
            Err(_) | Ok(0) => return false,
            Ok(count) if start[..count] != looked_for[..count] => return false,
            Ok(count) if count == start.len() => return true,
            // The rest is still on its way.
            Ok(_) => tokio::time::sleep(Duration::from_millis(1)).await,
        }
    }
}

async fn refuse(socket: &mut TcpStream) -> Result<()> {
    let mut request = Vec::new();
    while !request.ends_with(b"\r\n\r\n") {
        request.push(socket.read_u8().await?);
    }
    socket
        .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
        .await?;
    socket.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn send(address: SocketAddr, parts: &[&str]) -> TcpStream {
        let mut socket = TcpStream::connect(address).await.unwrap();
        socket.set_nodelay(true).unwrap();
        for part in parts {
            socket.write_all(part.as_bytes()).await.unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        socket
    }

    #[tokio::test]
    async fn a_program_that_looks_for_pumas_gets_a_404_and_the_test_does_not_see_it() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let own_request = "GET /own HTTP/1.1\r\n\r\n";
        let clients = tokio::spawn(async move {
            let mut answers = Vec::new();
            for parts in [
                &["GET /.well-known/pumas HTTP/1.1\r\nHost: x\r\n\r\n"][..],
                &["GET /.well-", "known/pumas HTTP/1.1\r\n", "\r\n"],
            ] {
                let mut answer = String::new();
                let mut socket = send(address, parts).await;
                socket.read_to_string(&mut answer).await.unwrap();
                answers.push(answer);
            }
            let own = send(address, &[own_request]).await;
            (answers, own)
        });
        let (mut socket, _) = accept(&listener).await.unwrap();
        let mut request = vec![0; own_request.len()];
        socket.read_exact(&mut request).await.unwrap();
        assert_eq!(request, own_request.as_bytes());
        let (answers, _own) = clients.await.unwrap();
        for answer in answers {
            assert!(answer.starts_with("HTTP/1.1 404 "), "{answer}");
        }
    }

    #[tokio::test]
    async fn only_a_program_that_looks_for_pumas_does_not_count_as_connected() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        assert!(nobody_connected(&listener).await);
        let foreign = "GET /.well-known/pumas HTTP/1.1\r\n\r\n";
        for (parts, nobody) in [
            (&[foreign][..], true),
            (&["GET /own HTTP/1.1\r\n\r\n"], false),
            (&[], false),
        ] {
            let _first = send(address, &[foreign]).await;
            let _second = send(address, parts).await;
            assert_eq!(nobody_connected(&listener).await, nobody, "{parts:?}");
        }
    }

    #[tokio::test]
    async fn a_connection_that_was_not_reported_yet_is_noticed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        // Without an await, the runtime has not heard of it.
        let _socket = std::net::TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        assert!(!nobody_connected(&listener).await);
        assert!(nobody_connected(&listener).await);
    }

    #[tokio::test]
    #[should_panic(expected = "a request was sent")]
    async fn a_connection_is_noticed_also_when_the_work_ends_well() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        without_connecting(&listener, async { drop(send(address, &[]).await) }).await;
    }

    #[tokio::test]
    async fn a_connection_without_a_request_does_not_hold_up_the_next_one() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let _empty = send(address, &[]).await;
        let _own = send(address, &["GET /own HTTP/1.1\r\n\r\n"]).await;
        let both = async {
            accept(&listener).await.unwrap();
            accept(&listener).await.unwrap();
        };
        tokio::time::timeout(Duration::from_secs(10), both)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn any_other_request_reaches_the_test() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        for start in [
            "GET / HTTP/1.1",
            "GET /.well-known/pumas/retention HTTP/1.1",
            "GET /.well-known/pumas2 HTTP/1.1",
            "POST /.well-known/pumas HTTP/1.1",
            "GET",
        ] {
            let client = async {
                let socket = send(address, &[start]).await;
                drop(socket);
            };
            let ((), accepted) = tokio::join!(client, accept(&listener));
            let mut request = String::new();
            let (mut socket, _) = accepted.unwrap();
            socket.read_to_string(&mut request).await.unwrap();
            assert_eq!(request, start);
        }
    }
}
