use super::*;
use std::io::Write;

fn step(created_by: &str, empty_layer: bool) -> HistoryEntry {
    HistoryEntry {
        created_by: Some(created_by.into()),
        empty_layer,
    }
}

#[test]
fn only_the_layer_that_copies_the_server_is_selected() {
    // The upstream image's history: base system, NVIDIA CUDA packages, an
    // empty ENV step, OpenMP, then the server.
    let mut history = vec![
        step("ADD file:... in /", false),
        step("apt-get install cuda-libraries-12-6 libnccl2", false),
        step("ENV NVIDIA_PRODUCT_NAME=CUDA", true),
        step("apt-get install libgomp1", false),
        step("COPY /sd.cpp/build/bin /sd.cpp/bin # buildkit", false),
    ];
    assert_eq!(bin_layer_index(&history, 4).unwrap(), 3);
    assert!(bin_layer_index(&history, 5)
        .unwrap_err()
        .to_string()
        .contains("names 4 layers and its manifest 5"));
    // The license copy into /sd.cpp/bin is a different step.
    history.push(step(
        "COPY /sd.cpp/thirdparty/cutlass/LICENSE.txt /sd.cpp/bin/cutlass.txt",
        false,
    ));
    assert_eq!(bin_layer_index(&history, 5).unwrap(), 3);
    // Two steps copying the server would be ambiguous.
    history.push(step("COPY /sd.cpp/build/bin /sd.cpp/bin", false));
    assert!(bin_layer_index(&history, 6)
        .unwrap_err()
        .to_string()
        .contains("more than one step"));
}

enum Entry<'a> {
    File(&'a str, &'a [u8], u32),
    Link(&'a str, &'a str),
    /// A regular file whose name is written as given, unchecked.
    RawFile(&'a str, &'a [u8]),
    Hard(&'a str, &'a str),
}

fn layer(dir: &Path, name: &str, entries: &[Entry<'_>]) -> File {
    let path = dir.join(name);
    let encoder =
        flate2::write::GzEncoder::new(File::create(&path).unwrap(), flate2::Compression::default());
    let mut builder = tar::Builder::new(encoder);
    for entry in entries {
        match entry {
            Entry::File(path, bytes, mode) => {
                let mut header = tar::Header::new_gnu();
                header.set_size(bytes.len() as u64);
                header.set_mode(*mode);
                header.set_entry_type(tar::EntryType::Regular);
                header.set_cksum();
                builder.append_data(&mut header, path, *bytes).unwrap();
            }
            Entry::Link(path, target) => {
                let mut header = tar::Header::new_gnu();
                header.set_size(0);
                header.set_entry_type(tar::EntryType::Symlink);
                header.set_mode(0o777);
                builder.append_link(&mut header, path, target).unwrap();
            }
            Entry::RawFile(path, bytes) => {
                let mut header = tar::Header::new_gnu();
                header.as_gnu_mut().unwrap().name[..path.len()].copy_from_slice(path.as_bytes());
                header.set_size(bytes.len() as u64);
                header.set_mode(0o644);
                header.set_entry_type(tar::EntryType::Regular);
                header.set_cksum();
                builder.append(&header, *bytes).unwrap();
            }
            Entry::Hard(path, target) => {
                let mut header = tar::Header::new_gnu();
                header.set_size(0);
                header.set_entry_type(tar::EntryType::Link);
                header.set_mode(0o755);
                builder.append_link(&mut header, path, target).unwrap();
            }
        }
    }
    builder
        .into_inner()
        .unwrap()
        .finish()
        .unwrap()
        .flush()
        .unwrap();
    File::open(path).unwrap()
}

// The image build exists for Linux only: it keeps the image's library links
// as symbolic links, which this installer creates on unix hosts only.
#[cfg(unix)]
#[test]
fn image_layers_keep_the_server_and_honour_whiteouts() {
    let layers = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    let base = layer(
        layers.path(),
        "0.tar.gz",
        &[
            Entry::File("usr/bin/bash", b"shell", 0o755),
            Entry::File(
                "usr/local/cuda-12.6/targets/x86_64-linux/lib/libcublas.so.12.6.4.1",
                b"cublas",
                0o644,
            ),
            Entry::File("sd.cpp/bin/libggml-base.so.1.0.0", b"base", 0o644),
            Entry::Link("sd.cpp/bin/libggml-base.so.1", "libggml-base.so.1.0.0"),
            Entry::File("sd.cpp/bin/libstale.so", b"stale", 0o644),
        ],
    );
    let app = layer(
        layers.path(),
        "1.tar.gz",
        &[
            Entry::File("sd.cpp/bin/sd-server", b"server", 0o4755),
            Entry::File("sd.cpp/bin/.wh.libstale.so", b"", 0o644),
        ],
    );
    extract_image_layers(vec![base, app], stage.path()).unwrap();
    let mut names: Vec<_> = std::fs::read_dir(stage.path())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    // The image's CUDA libraries and system files stay out.
    assert_eq!(
        names,
        ["libggml-base.so.1", "libggml-base.so.1.0.0", "sd-server"]
    );
    assert_eq!(
        std::fs::read(stage.path().join("libggml-base.so.1")).unwrap(),
        b"base"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(stage.path().join("sd-server"))
            .unwrap()
            .permissions()
            .mode();
        // The setuid bit is never honoured.
        assert_eq!(mode & 0o7777, 0o755);
    }
}

#[cfg(not(unix))]
#[test]
fn image_layers_with_links_are_refused_off_unix() {
    let layers = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    let base = layer(
        layers.path(),
        "0.tar.gz",
        &[
            Entry::File("sd.cpp/bin/libggml-base.so.1.0.0", b"base", 0o644),
            Entry::Link("sd.cpp/bin/libggml-base.so.1", "libggml-base.so.1.0.0"),
        ],
    );
    let error = extract_image_layers(vec![base], stage.path()).unwrap_err();
    assert!(error.to_string().contains("Linux only"), "{error}");
}

#[test]
fn an_image_link_out_of_its_directory_is_refused() {
    let layers = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    let escaping = layer(
        layers.path(),
        "0.tar.gz",
        &[Entry::Link("sd.cpp/bin/libggml.so.1", "/etc/shadow")],
    );
    let error = extract_image_layers(vec![escaping], stage.path()).unwrap_err();
    assert!(error.to_string().contains("points outside"), "{error}");
}

#[test]
fn digests_must_be_sha256() {
    let hex = "a".repeat(64);
    assert_eq!(digest_hex(&format!("sha256:{hex}")).unwrap(), hex);
    assert!(digest_hex("sha512:abc").is_err());
    assert!(digest_hex("sha256:xyz").is_err());
}

#[test]
fn a_release_without_this_platforms_archive_is_refused() {
    let assets = vec![pumas_library::network::GitHubAsset {
        name: "sd-master-95bb623-bin-win-vulkan-x64.zip".into(),
        size: 1,
        download_url: "https://example.invalid/a.zip".into(),
        content_type: None,
    }];
    let refusal = archive_names(
        "master-1173-95bb623+rocm",
        distribution::SdBuild::Rocm,
        &assets,
    )
    .unwrap_err();
    assert!(refusal.to_string().contains("no ROCm archive"), "{refusal}");
}

fn stage_names(stage: &Path) -> Vec<String> {
    let mut names: Vec<_> = std::fs::read_dir(stage)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    names
}

#[test]
fn entries_outside_the_server_directory_or_naming_no_file_are_skipped() {
    let layers = tempfile::tempdir().unwrap();
    let root = tempfile::tempdir().unwrap();
    let stage = root.path().join("stage");
    std::fs::create_dir(&stage).unwrap();
    let hostile = layer(
        layers.path(),
        "0.tar.gz",
        &[
            Entry::RawFile("/sd.cpp/bin/absolute", b"x"),
            Entry::RawFile("sd.cpp/bin/../../escaped", b"x"),
            Entry::RawFile("sd.cpp/bin/.", b"x"),
            Entry::File("sd.cpp/bin/sd-server", b"server", 0o755),
            // Hard links are never created.
            Entry::Hard("sd.cpp/bin/hard", "sd.cpp/bin/sd-server"),
        ],
    );
    extract_image_layers(vec![hostile], &stage).unwrap();
    assert_eq!(stage_names(&stage), ["sd-server"]);
    assert_eq!(stage_names(root.path()), ["stage"]);
}

#[cfg(unix)]
#[test]
fn a_later_entry_for_the_same_name_replaces_an_earlier_link() {
    let layers = tempfile::tempdir().unwrap();
    let stage = tempfile::tempdir().unwrap();
    let base = layer(
        layers.path(),
        "0.tar.gz",
        &[
            Entry::File("sd.cpp/bin/libggml.so.1.0.0", b"new", 0o644),
            Entry::File("sd.cpp/bin/libggml.so.0.9.0", b"old", 0o644),
            Entry::Link("sd.cpp/bin/libggml.so.1", "libggml.so.0.9.0"),
            Entry::Link("sd.cpp/bin/libggml.so.1", "libggml.so.1.0.0"),
            Entry::Link("sd.cpp/bin/libwebp.so", "libggml.so.0.9.0"),
            Entry::File("sd.cpp/bin/libwebp.so", b"webp", 0o644),
        ],
    );
    extract_image_layers(vec![base], stage.path()).unwrap();
    assert_eq!(
        std::fs::read_link(stage.path().join("libggml.so.1")).unwrap(),
        Path::new("libggml.so.1.0.0")
    );
    let webp = stage.path().join("libwebp.so");
    assert!(std::fs::symlink_metadata(&webp).unwrap().is_file());
    assert_eq!(std::fs::read(webp).unwrap(), b"webp");
}

#[test]
fn an_archive_keeping_its_server_under_build_bin_is_hoisted() {
    let stage = tempfile::tempdir().unwrap();
    let bin = stage.path().join("build/bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join(distribution::entry_relative_path()), b"server").unwrap();
    std::fs::write(bin.join("libggml.so"), b"lib").unwrap();
    std::fs::write(stage.path().join("start-server.sh"), b"script").unwrap();
    hoist_server_directory(stage.path()).unwrap();
    assert_eq!(
        stage_names(stage.path()),
        [
            "libggml.so",
            distribution::entry_relative_path(),
            "start-server.sh"
        ]
    );
}

/// A loopback registry that answers every request with `body` and records
/// each request's head.
async fn registry_serving(
    body: Vec<u8>,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v2/doc", listener.local_addr().unwrap());
    let heads = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = heads.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(socket.read_u8().await.unwrap());
            }
            recorded
                .lock()
                .unwrap()
                .push(String::from_utf8_lossy(&head).to_lowercase());
            let reply = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(reply.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
        }
    });
    (url, heads)
}

#[tokio::test]
async fn registry_documents_are_checked_against_their_descriptor() {
    let body = br#"{"schemaVersion":2}"#.to_vec();
    let digest = format!("sha256:{}", Sha256Digest::of(&body));
    let (url, heads) = registry_serving(body.clone()).await;
    let client = reqwest::Client::new();
    let accept = "application/vnd.oci.image.manifest.v1+json";
    let size = body.len() as u64;
    let read = registry_get(
        &client,
        &url,
        Some("token-1"),
        accept,
        Some(Expected {
            digest: &digest,
            size,
        }),
    )
    .await
    .unwrap();
    assert_eq!(read, body);
    let head = heads.lock().unwrap()[0].clone();
    assert!(head.contains("authorization: bearer token-1"), "{head}");
    assert!(head.contains(accept), "{head}");

    // A document larger or smaller than its descriptor declares, or with
    // other bytes, is refused with the reason.
    let other = format!("sha256:{}", "0".repeat(64));
    let refusals = [
        (digest.as_str(), size - 1, "larger than"),
        (digest.as_str(), size + 1, "bytes, not the"),
        (other.as_str(), size, "does not match its digest"),
        ("md5:abc", size, "unsupported digest"),
    ];
    for (digest, size, reason) in refusals {
        let refusal = registry_get(&client, &url, None, accept, Some(Expected { digest, size }))
            .await
            .unwrap_err()
            .to_string();
        assert!(refusal.contains(reason), "{reason}: {refusal}");
    }
    // Without a descriptor the document is read within the undeclared bound.
    assert_eq!(
        registry_get(&client, &url, None, accept, None)
            .await
            .unwrap(),
        body
    );
}
