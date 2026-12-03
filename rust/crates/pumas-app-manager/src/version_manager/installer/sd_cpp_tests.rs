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
