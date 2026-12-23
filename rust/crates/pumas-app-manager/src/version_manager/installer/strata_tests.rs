//! Strata's install on each platform from a Control package of upstream's
//! layout and asset name, with a stand-in for Control's own launcher. No
//! real Strata package is downloaded or run (GitHub's runners have no GPU).

use super::*;
use std::io::Write;
use std::sync::atomic::AtomicBool;

/// This host's Control package as Strata v0.2.38 publishes it: its asset
/// name, format and the files Pumas needs, with the launcher a stand-in that
/// records each call and checks the package copy it is given is there.
fn control_fixture(dir: &Path, platform: &str) -> (strata::ControlPackage, File) {
    let windows = platform.starts_with("windows-");
    let format = if windows { "zip" } else { "tar.gz" };
    let name = format!("strata-control-0.1.90-{platform}.{format}");
    let launcher = if windows {
        // `%3` is the package copy; Strata's install runs with no acquiring.
        "@echo off\r\nif exist \"%~dp0..\\fail\" exit /b 7\r\nif not exist \"%~3\" exit /b 3\r\nif not \"%STRATA_NO_ACQUIRE%\"==\"1\" exit /b 4\r\necho %*>> \"%~dp0..\\calls.txt\"\r\n"
    } else {
        "#!/bin/sh\n[ -f \"${0%/bin/strata}/fail\" ] && exit 7\n[ -f \"$3\" ] || exit 3\n[ \"$STRATA_NO_ACQUIRE\" = 1 ] || exit 4\nprintf '%s\\n' \"$*\" >> \"${0%/bin/strata}/calls.txt\"\n"
    };
    let entries: Vec<(&str, &[u8], u32)> = if windows {
        vec![
            ("BUNDLE.json", b"{}", 0o644),
            ("strata.py", b"", 0o644),
            ("setup.py", b"", 0o644),
            ("bin/strata.cmd", launcher.as_bytes(), 0o644),
            ("bin/strata-direct.ps1", b"", 0o644),
            ("python/python.exe", b"MZ", 0o644),
        ]
    } else {
        vec![
            ("VERSION", b"0.1.90", 0o644),
            ("strata.py", b"", 0o644),
            ("setup.py", b"", 0o644),
            ("bin/strata", launcher.as_bytes(), 0o755),
            ("python/bin/python3", b"", 0o755),
        ]
    };
    let path = dir.join(&name);
    if windows {
        use zip::{write::SimpleFileOptions, ZipWriter};
        let mut writer = ZipWriter::new(File::create(&path).unwrap());
        for (entry, bytes, _) in &entries {
            writer
                .start_file(*entry, SimpleFileOptions::default())
                .unwrap();
            writer.write_all(bytes).unwrap();
        }
        writer.finish().unwrap();
    } else {
        let encoder = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut builder = tar::Builder::new(encoder);
        for (entry, bytes, mode) in &entries {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(*mode);
            header.set_cksum();
            builder.append_data(&mut header, entry, *bytes).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
    }
    let package = serde_json::from_value(serde_json::json!({
        "platform": platform, "format": format, "url": name,
        "size": std::fs::metadata(&path).unwrap().len(), "sha256": "c".repeat(64),
        "installed_bytes": null, "entry": "strata.py"
    }))
    .unwrap();
    (package, File::open(&path).unwrap())
}

/// The engine package this platform's GPU takes, by its v0.2.38 asset name.
fn engine_fixture(dir: &Path, platform: &str) -> (strata::EnginePackage, File) {
    let (backend, variant) = if platform == "macos-arm64" {
        ("metal", "")
    } else {
        ("cuda", "cuda13")
    };
    let suffix = if variant.is_empty() {
        String::new()
    } else {
        format!("-{variant}")
    };
    let name = format!("strata-engine-0.1.84-{platform}-{backend}{suffix}.tar.gz");
    let path = dir.join(&name);
    std::fs::write(&path, b"engine").unwrap();
    let package = serde_json::from_value(serde_json::json!({
        "version": "0.1.84", "platform": platform, "backend": backend, "variant": variant,
        "format": "tar.gz",
        "url": format!("https://github.com/Niko1221/Strata/releases/download/v0.2.34/{name}"),
        "size": 6, "sha256": "a".repeat(64)
    }))
    .unwrap();
    (package, File::open(&path).unwrap())
}

fn record(
    control: strata::ControlPackage,
    engines: Vec<strata::EnginePackage>,
) -> strata::InstallRecord {
    strata::InstallRecord {
        release: "v0.2.38".into(),
        feed_sequence: 164,
        feed_sha256: "f".repeat(64),
        control_version: "0.1.90".into(),
        control,
        engines,
        skipped: Vec::new(),
    }
}

/// Install as the installer does: on a blocking thread of a runtime, which
/// supervises the launcher's process.
async fn install_fixture(
    stage: &Path,
    log: &Path,
    record: &strata::InstallRecord,
    files: Vec<File>,
) -> Result<()> {
    let (stage, log, record) = (stage.to_path_buf(), log.to_path_buf(), record.clone());
    tokio::task::spawn_blocking(move || {
        let cleanup = Arc::new(TorchCleanupTasks::default());
        let (cancel, shutdown) = (AtomicBool::new(false), AtomicBool::new(false));
        let context = InstallContext {
            progress: &|_, _| {},
            cleanup: &cleanup,
            log_path: &log,
            cancel: &cancel,
            shutdown: &shutdown,
        };
        install(&stage, &record, files, &context)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn this_platforms_control_package_installs_each_engine_through_its_own_launcher() {
    let platform = strata::host_platform().expect("CI hosts are Strata platforms");
    let dir = tempfile::tempdir().unwrap();
    let (control, control_file) = control_fixture(dir.path(), platform);
    let (engine, engine_file) = engine_fixture(dir.path(), platform);
    let engine_name = engine.url.rsplit('/').next().unwrap().to_owned();
    let stage = dir.path().join("v0.2.38");
    std::fs::create_dir(&stage).unwrap();
    let record = record(control, vec![engine]);
    install_fixture(
        &stage,
        &dir.path().join("install.log"),
        &record,
        vec![control_file, engine_file],
    )
    .await
    .unwrap_or_else(|error| {
        panic!(
            "{error}: {}",
            std::fs::read_to_string(dir.path().join("install.log")).unwrap_or_default()
        )
    });
    for required in strata::REQUIRED_FILES {
        assert!(stage.join(required).is_file(), "{platform}: {required}");
    }
    let calls = std::fs::read_to_string(stage.join("calls.txt")).unwrap();
    let call = calls.trim();
    assert!(call.starts_with("components install-file "), "{call}");
    assert!(call.contains(&engine_name), "{call}");
    assert!(call.ends_with("--output json"), "{call}");
    // The package copy is gone; the record names what was installed.
    assert!(!stage.join(INCOMING_DIR).exists());
    let written: serde_json::Value =
        serde_json::from_slice(&std::fs::read(stage.join(strata::RECORD)).unwrap()).unwrap();
    assert_eq!(written["control"]["url"], record.control.url);
    assert_eq!(written["engines"][0]["platform"], platform);
}

#[tokio::test]
async fn a_control_package_missing_its_python_or_a_failed_engine_install_is_refused_with_the_reason(
) {
    let platform = strata::host_platform().expect("CI hosts are Strata platforms");
    let dir = tempfile::tempdir().unwrap();
    // An engine install Control refuses stops the install, naming the step.
    let (control, control_file) = control_fixture(dir.path(), platform);
    let (engine, engine_file) = engine_fixture(dir.path(), platform);
    let stage = dir.path().join("failed");
    std::fs::create_dir(&stage).unwrap();
    std::fs::write(stage.join("fail"), b"").unwrap();
    let refused = install_fixture(
        &stage,
        &dir.path().join("failed.log"),
        &record(control, vec![engine]),
        vec![control_file, engine_file],
    )
    .await
    .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("Installing Strata engine 0.1.84"),
        "{refused}"
    );
    assert!(!stage.join(INCOMING_DIR).exists());
    assert!(!stage.join(strata::RECORD).exists());

    // A Control package without this platform's Python is not installed.
    let (mut control, _) = control_fixture(dir.path(), platform);
    let format = control.format.clone();
    let path = dir.path().join(format!("no-python.{format}"));
    if format == "zip" {
        use zip::{write::SimpleFileOptions, ZipWriter};
        let mut writer = ZipWriter::new(File::create(&path).unwrap());
        for entry in ["strata.py", "setup.py", "bin/strata.cmd"] {
            writer
                .start_file(entry, SimpleFileOptions::default())
                .unwrap();
        }
        writer.finish().unwrap();
    } else {
        let encoder = flate2::write::GzEncoder::new(
            File::create(&path).unwrap(),
            flate2::Compression::fast(),
        );
        let mut builder = tar::Builder::new(encoder);
        for entry in ["strata.py", "setup.py", "bin/strata"] {
            let mut header = tar::Header::new_gnu();
            header.set_size(0);
            header.set_mode(0o755);
            header.set_cksum();
            builder.append_data(&mut header, entry, &[][..]).unwrap();
        }
        builder.into_inner().unwrap().finish().unwrap();
    }
    control.url = path.file_name().unwrap().to_string_lossy().into_owned();
    let stage = dir.path().join("no-python");
    std::fs::create_dir(&stage).unwrap();
    let refused = install_fixture(
        &stage,
        &dir.path().join("no-python.log"),
        &record(control, Vec::new()),
        vec![File::open(&path).unwrap()],
    )
    .await
    .unwrap_err();
    assert!(
        refused
            .to_string()
            .contains(&format!("has no {} as a regular file", strata::PYTHON)),
        "{refused}"
    );
}
