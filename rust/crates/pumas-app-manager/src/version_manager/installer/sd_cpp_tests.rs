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

/// A zip of `entries`, each holding a few bytes, laid out as upstream packs
/// them (its CI zips the build's `bin` directory flat).
fn upstream_zip(dir: &Path, name: &str, entries: &[&str]) -> File {
    use zip::{write::SimpleFileOptions, ZipWriter};
    let path = dir.join(name);
    let mut writer = ZipWriter::new(File::create(&path).unwrap());
    for entry in entries {
        writer
            .start_file(*entry, SimpleFileOptions::default().unix_permissions(0o644))
            .unwrap();
        writer.write_all(b"MZ fixture").unwrap();
    }
    writer.finish().unwrap();
    File::open(path).unwrap()
}

/// This host's upstream build: its zips, in the order Pumas extracts them,
/// and the build they are. Windows installs the CUDA 12 zip and upstream's
/// separate CUDA runtime zip; macOS the Metal zip; Linux the CPU zip. The
/// archives hold upstream's file names, not its binaries.
fn this_hosts_build(dir: &Path) -> (Vec<File>, distribution::SdBuild) {
    if cfg!(windows) {
        let build = upstream_zip(
            dir,
            "sd-master-9c4cbc6-bin-win-cuda12-x64.zip",
            &[
                "sd-cli.exe",
                "sd-server.exe",
                "stable-diffusion.dll",
                "ggml.dll",
                "ggml-base.dll",
                "ggml-cpu.dll",
                "ggml-cuda.dll",
                "ggml.txt",
                "stable-diffusion.cpp.txt",
                "cutlass.txt",
                "start-server.bat",
                "start-server.sh",
            ],
        );
        let runtime = upstream_zip(
            dir,
            distribution::WINDOWS_CUDA_RUNTIME_ASSET,
            &["cudart64_12.dll", "cublas64_12.dll", "cublasLt64_12.dll"],
        );
        (vec![build, runtime], distribution::SdBuild::Cuda12)
    } else if cfg!(target_os = "macos") {
        let build = upstream_zip(
            dir,
            "sd-master-9c4cbc6-bin-Darwin-macOS-26.7.3-arm64.zip",
            &[
                "sd-cli",
                "sd-server",
                "ggml.txt",
                "stable-diffusion.cpp.txt",
                "start-server.sh",
                "start-server.bat",
            ],
        );
        (vec![build], distribution::SdBuild::Metal)
    } else {
        let build = upstream_zip(
            dir,
            "sd-master-9c4cbc6-bin-Linux-Ubuntu-24.04-x86_64.zip",
            &[
                "sd-cli",
                "sd-server",
                "ggml.txt",
                "start-server.sh",
                "start-server.bat",
            ],
        );
        (vec![build], distribution::SdBuild::Cpu)
    }
}

/// Upstream's zips for this host extract with the server at the version
/// root under the name Pumas launches (`sd-server.exe` on Windows), runnable,
/// beside its libraries; the Windows CUDA 12 build carries the CUDA runtime
/// its driver check reads.
#[test]
fn this_hosts_upstream_zips_install_the_server_where_pumas_launches_it() {
    let dir = tempfile::tempdir().unwrap();
    let stage = dir.path().join("stage");
    std::fs::create_dir(&stage).unwrap();
    let (files, build) = this_hosts_build(dir.path());
    extract(SdCppSet::Archives, build, None, files, &stage).unwrap();
    let server = stage.join(distribution::entry_relative_path());
    assert_eq!(
        distribution::entry_relative_path(),
        if cfg!(windows) {
            "sd-server.exe"
        } else {
            "sd-server"
        }
    );
    assert!(server.is_file(), "{}", server.display());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&server).unwrap().permissions().mode();
        assert_eq!(mode & 0o111, 0o111, "{mode:o}");
    }
    if cfg!(windows) {
        for beside in ["stable-diffusion.dll", "ggml-cuda.dll", "cudart64_12.dll"] {
            assert!(stage.join(beside).is_file(), "{beside}");
        }
        assert_eq!(distribution::installed_cuda_major(&stage), Some(12));
    } else {
        assert_eq!(distribution::installed_cuda_major(&stage), None);
    }
}

/// A build without the server (an archive of only the CLI, as releases
/// before `sd-server` shipped) is refused with the reason, naming the file
/// Pumas looked for.
#[test]
fn a_zip_without_the_server_is_refused_with_the_name_it_lacks() {
    let dir = tempfile::tempdir().unwrap();
    let stage = dir.path().join("stage");
    std::fs::create_dir(&stage).unwrap();
    let cli = if cfg!(windows) { "sd.exe" } else { "sd" };
    let zip = upstream_zip(
        dir.path(),
        "sd-master-1a2b3c4-bin-cli.zip",
        &[cli, "ggml.txt"],
    );
    let refusal = extract(
        SdCppSet::Archives,
        distribution::SdBuild::Cpu,
        None,
        vec![zip],
        &stage,
    )
    .unwrap_err()
    .to_string();
    assert!(
        refusal.contains(&format!(
            "has no {}; it is not a server build",
            distribution::entry_relative_path()
        )),
        "{refusal}"
    );
}

/// A tag that names no build, or names a build its release does not publish
/// for this host, is refused with the reason before anything downloads.
#[test]
fn a_tag_without_a_build_or_this_hosts_archive_is_refused_with_the_reason() {
    if distribution::host_unavailable_reason().is_none() {
        let refusal = build_of("master-1283-9c4cbc6").unwrap_err().to_string();
        assert!(refusal.contains("does not name a build"), "{refusal}");
    }
    let assets: Vec<pumas_library::network::GitHubAsset> = [
        "sd-master-9c4cbc6-bin-win-cuda12-x64.zip",
        "sd-master-9c4cbc6-bin-Darwin-macOS-26.7.3-arm64.zip",
        "sd-master-9c4cbc6-bin-Linux-Ubuntu-24.04-x86_64.zip",
    ]
    .into_iter()
    .map(|name| pumas_library::network::GitHubAsset {
        name: name.into(),
        size: 1,
        download_url: format!("https://example.invalid/{name}"),
        content_type: None,
    })
    .collect();
    let refusal = archive_names(
        "master-1283-9c4cbc6+vulkan",
        distribution::SdBuild::Vulkan,
        &assets,
    )
    .unwrap_err()
    .to_string();
    assert!(
        refusal.contains("publishes no Vulkan archive for"),
        "{refusal}"
    );
    if cfg!(windows) {
        // The CUDA 12 build is its zip and upstream's CUDA runtime zip.
        assert_eq!(
            archive_names(
                "master-1283-9c4cbc6+cuda12",
                distribution::SdBuild::Cuda12,
                &assets
            )
            .unwrap(),
            [
                "sd-master-9c4cbc6-bin-win-cuda12-x64.zip",
                distribution::WINDOWS_CUDA_RUNTIME_ASSET
            ]
        );
    }
}
