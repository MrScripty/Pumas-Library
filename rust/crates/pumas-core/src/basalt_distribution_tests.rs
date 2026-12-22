//! Basalt release selection, declared requirements and launch refusals, on
//! fixture listings, archives and help text shaped like upstream's.

use super::*;

fn release(tag: &str, assets: &[&str]) -> GitHubRelease {
    serde_json::from_value(serde_json::json!({
        "tag_name": tag,
        "name": tag,
        "published_at": "2026-12-03T10:00:00Z",
        "html_url": "",
        "assets": assets
            .iter()
            .map(|name| serde_json::json!({
                "name": name,
                "size": 7,
                "browser_download_url": format!("https://example.invalid/{name}"),
            }))
            .collect::<Vec<_>>(),
    }))
    .unwrap()
}

/// What upstream publishes: no archives up to v0.3.1, Linux and Windows x64
/// from v0.3.2, Linux Arm64 from v0.6.0, Windows Arm64 from v0.7.2, and the
/// signed `release.json` from v0.8.0.
fn listing() -> Vec<GitHubRelease> {
    vec![
        release("v0.3.1", &[]),
        release(
            "v0.5.7",
            &[
                "basalt-v0.5.7-linux-x64.tar.gz",
                "basalt-v0.5.7-windows-x64.zip",
            ],
        ),
        release(
            "v0.6.0",
            &[
                "basalt-v0.6.0-linux-x64.tar.gz",
                "basalt-v0.6.0-linux-arm64.tar.gz",
                "basalt-v0.6.0-windows-x64.zip",
            ],
        ),
        release(
            "v0.10.0",
            &[
                "basalt-v0.10.0-linux-x64.tar.gz",
                "basalt-v0.10.0-linux-arm64.tar.gz",
                "basalt-v0.10.0-windows-x64.zip",
                "basalt-v0.10.0-windows-arm64.zip",
                "release.json",
                "release.json.minisig",
            ],
        ),
    ]
}

#[test]
fn every_platform_basalt_publishes_maps_to_its_archive() {
    for (os, arch, archive) in [
        ("linux", "x86_64", "basalt-v0.10.0-linux-x64.tar.gz"),
        ("linux", "aarch64", "basalt-v0.10.0-linux-arm64.tar.gz"),
        ("windows", "x86_64", "basalt-v0.10.0-windows-x64.zip"),
        ("windows", "aarch64", "basalt-v0.10.0-windows-arm64.zip"),
    ] {
        let platform = ArchivePlatform::for_host(os, arch).unwrap();
        assert_eq!(platform.archive_name("v0.10.0"), archive);
    }
    let mac = ArchivePlatform::for_host("macos", "aarch64").unwrap_err();
    assert!(mac.contains("no macOS build"), "{mac}");
    let other = ArchivePlatform::for_host("linux", "riscv64").unwrap_err();
    assert!(other.contains("riscv64"), "{other}");
}

#[test]
fn every_release_is_listed_and_one_without_an_archive_here_says_why() {
    let listed = |os, arch| -> Vec<(String, Option<String>)> {
        installable_releases(listing(), os, arch)
            .into_iter()
            .map(|release| (release.tag_name, release.unavailable_reason))
            .collect()
    };

    let linux = listed("linux", "x86_64");
    assert_eq!(linux.len(), 4, "no release is dropped");
    assert!(linux[0]
        .1
        .as_deref()
        .unwrap()
        .contains("publishes no release archives"));
    assert!(
        linux[1..].iter().all(|(_, reason)| reason.is_none()),
        "{linux:?}"
    );

    let arm = listed("linux", "aarch64");
    assert!(
        arm[1]
            .1
            .as_deref()
            .unwrap()
            .contains("no linux-arm64 archive"),
        "{arm:?}"
    );
    assert!(arm[2].1.is_none() && arm[3].1.is_none(), "{arm:?}");

    let windows_arm = listed("windows", "aarch64");
    assert!(windows_arm[2]
        .1
        .as_deref()
        .unwrap()
        .contains("no windows-arm64 archive"));
    assert!(windows_arm[3].1.is_none(), "{windows_arm:?}");

    let mac = installable_releases(listing(), "macos", "aarch64");
    assert_eq!(mac.len(), 4);
    for release in &mac {
        assert_eq!(
            release.install_availability,
            Some(InstallAvailability::Unavailable)
        );
        assert!(release
            .unavailable_reason
            .as_deref()
            .unwrap()
            .contains("macOS"));
        assert_eq!(release.total_size, None);
    }

    let sized = installable_releases(listing(), "windows", "x86_64");
    assert_eq!(sized[1].archive_size, Some(7));
    assert_eq!(sized[1].install_availability, None);
}

#[test]
fn the_archive_is_the_one_for_this_platform_never_a_signature_or_manifest() {
    let releases = listing();
    let assets = &releases[3].assets;
    assert_eq!(
        select_archive("v0.10.0", assets, "windows", "x86_64")
            .unwrap()
            .name,
        "basalt-v0.10.0-windows-x64.zip"
    );
    assert_eq!(
        select_archive("v0.10.0", assets, "linux", "aarch64")
            .unwrap()
            .name,
        "basalt-v0.10.0-linux-arm64.tar.gz"
    );
}

#[test]
fn the_server_requirements_are_what_the_archive_declares() {
    let root = tempfile::tempdir().unwrap();
    let none = declared_python_requirements(root.path()).unwrap_err();
    assert!(
        none.contains("requirements.txt") && none.contains("pyproject.toml"),
        "{none}"
    );
    std::fs::write(root.path().join(PYPROJECT_FILE), "[project]\n").unwrap();
    assert_eq!(
        declared_python_requirements(root.path()).unwrap(),
        PythonRequirements::Project(root.path().join(PYPROJECT_FILE))
    );
    // Up to 0.7 an archive pins its requirements; that file is used.
    std::fs::write(root.path().join(REQUIREMENTS_FILE), "fastapi==1\n").unwrap();
    assert_eq!(
        declared_python_requirements(root.path()).unwrap(),
        PythonRequirements::RequirementsFile(root.path().join(REQUIREMENTS_FILE))
    );
}

/// The `pyproject.toml` reader, run by the host's Python as the installer
/// runs it. Skipped where the host has no Python 3.11 or newer.
#[test]
fn a_projects_dependencies_are_written_for_pip_and_its_python_range_is_enforced() {
    let Some(python) = host_python(std::env::var_os("PATH").as_deref()) else {
        return;
    };
    let run = |pyproject: &str| -> (bool, String, String) {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join(PYPROJECT_FILE);
        let out = root.path().join(PROJECT_REQUIREMENTS_FILE);
        std::fs::write(&source, pyproject).unwrap();
        let output = std::process::Command::new(&python)
            .args(["-I", "-c", PYPROJECT_REQUIREMENTS_SCRIPT])
            .arg(&source)
            .arg(&out)
            .output()
            .unwrap();
        (
            output.status.success(),
            std::fs::read_to_string(&out).unwrap_or_default(),
            String::from_utf8_lossy(&output.stderr).into_owned(),
        )
    };
    let (ok, _, stderr) = run("[project]\ndependencies = []\n");
    if !ok && stderr.contains("needs Python 3.11") {
        return;
    }
    // Shaped like Basalt v0.10.0's: exact pins and a bounded range.
    let (ok, written, stderr) = run(
        "[project]\nname = \"basalt-serve\"\nrequires-python = \">=3.0,<99\"\n\
         dependencies = [\"fastapi==0.136.1\", \"uvicorn==0.47.0\"]\n\
         [tool.uv]\npackage = false\n",
    );
    assert!(ok, "{stderr}");
    assert_eq!(written, "fastapi==0.136.1\nuvicorn==0.47.0\n");
    let (ok, _, stderr) = run("[project]\nrequires-python = \">=99\"\ndependencies = []\n");
    assert!(!ok);
    assert!(
        stderr.trim_end().ends_with(|c: char| c.is_ascii_digit()),
        "{stderr}"
    );
    assert!(stderr.contains("needs Python >=99"), "{stderr}");
    let (ok, _, stderr) = run("[project]\nrequires-python = \"~=3.12\"\ndependencies = []\n");
    assert!(!ok && stderr.contains("cannot evaluate"), "{stderr}");
    let (ok, _, stderr) = run("[project]\nname = \"x\"\n");
    assert!(
        !ok && stderr.contains("no [project] dependencies"),
        "{stderr}"
    );
    // Clauses compare as release numbers padded with zeros, so a short
    // version means its .0 release.
    let (major, minor) = {
        let output = std::process::Command::new(&python)
            .args(["-I", "-c", "import sys; print(*sys.version_info[:2])"])
            .output()
            .unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let mut parts = text.split_whitespace().map(|p| p.parse::<u32>().unwrap());
        (parts.next().unwrap(), parts.next().unwrap())
    };
    for (spec, holds) in [
        (format!(">{major}.{}", minor - 1), true),
        (format!("<={major}.{minor}.9999"), true),
        (format!("=={major}.{minor}.*"), true),
        (format!("!={major}.{minor}.*"), false),
        (format!("!={major}.{}", minor + 1), true),
        (format!(">{major}.{minor}.9999"), false),
    ] {
        let (ok, _, stderr) = run(&format!(
            "[project]\nrequires-python = \"{spec}\"\ndependencies = []\n"
        ));
        assert_eq!(ok, holds, "{spec}: {stderr}");
    }
    // A dependency pip would read as an option or a second line is refused.
    for bad in [
        "--index-url=https://example.invalid",
        "fastapi==1\\n--extra-index-url x",
    ] {
        let (ok, _, stderr) = run(&format!("[project]\ndependencies = [\"{bad}\"]\n"));
        assert!(
            !ok && stderr.contains("will not pass to pip"),
            "{bad}: {stderr}"
        );
    }
}

/// `serve.server --help` of Basalt 0.5.6 (argparse), abridged.
const HELP_0_5: &str = "usage: server.py [-h] [--model MODEL] [--parallel N] [--slot-full-context]
options:
  --model MODEL         the .basalt model file
  --parallel N          requests served at once, 1..8 (default 1: one at a
                        time); more requests wait their turn. --max-context is
                        shared: each slot holds that divided by N
  --slot-full-context   give every slot the whole --max-context
  --max-context N       the longest conversation, 1..1048576
";

/// `serve.server --help` of Basalt 0.7.3, abridged.
const HELP_0_7: &str = "usage: server.py [-h] [--max-running N] [--kv-pool | --no-kv-pool]
options:
  --max-running N       the most requests that run at once, 1..64 (default 1);
                        the rest queue
  --kv-pool, --no-kv-pool
                        back every slot's KV cells from one pool (needs
                        --max-running 2 or more)
";

#[test]
fn slots_are_passed_in_the_form_and_range_the_release_declares() {
    let mut old = DeclaredFlags::default();
    old.read(HELP_0_5);
    assert_eq!(old.maximum("parallel"), Some(8));
    assert_eq!(old.maximum("max-context"), Some(1048576));
    assert_eq!(
        old.slot_args(3).unwrap(),
        ["--parallel", "3", "--slot-full-context"]
    );
    let refused = old.slot_args(9).unwrap_err();
    assert!(
        refused.contains("at most 8") && refused.contains("--parallel"),
        "{refused}"
    );

    let mut new = DeclaredFlags::default();
    new.read(HELP_0_7);
    assert!(!new.declares("parallel"));
    // `--max-running 2` in the --kv-pool help names the flag, not a range.
    assert_eq!(new.maximum("max-running"), Some(64));
    assert_eq!(new.maximum("kv-pool"), None);
    assert_eq!(new.slot_args(3).unwrap(), ["--max-running", "3"]);
    assert!(new.slot_args(65).unwrap_err().contains("at most 64"));

    // `basalt --list-flags` (0.7 on): bare names, one per line.
    let mut listed = DeclaredFlags::default();
    listed.read("model\nmax-running\nmax-context\n");
    assert_eq!(listed.slot_args(2).unwrap(), ["--max-running", "2"]);

    let none = DeclaredFlags::default().slot_args(2).unwrap_err();
    assert!(
        none.contains("neither --max-running nor --parallel"),
        "{none}"
    );
}

#[test]
fn the_host_libraries_checked_are_cuda_and_the_msvc_runtime() {
    let windows = ArchivePlatform::WindowsX64;
    for linked in [
        "VCRUNTIME140.dll",
        "MSVCP140.dll",
        "cudart64_13.dll",
        "cublas64_13.dll",
    ] {
        assert!(is_checked_host_library(linked, windows), "{linked}");
    }
    for linked in ["KERNEL32.dll", "nvcuda.dll", "ucrtbase.dll"] {
        assert!(!is_checked_host_library(linked, windows), "{linked}");
    }
    let linux = ArchivePlatform::LinuxX64;
    assert!(is_checked_host_library("libcudart.so.12", linux));
    assert!(!is_checked_host_library("libc.so.6", linux));
    assert!(!is_checked_host_library("libcuda.so.1", linux));
}

#[test]
fn a_missing_host_library_is_refused_with_what_to_install() {
    let engine = Path::new("C:/Pumas/basalt-versions/v0.10.0/bin/basalt.exe");
    assert_eq!(
        missing_host_libraries_reason(ArchivePlatform::WindowsX64, engine, &[]),
        None
    );
    let cublas = missing_host_libraries_reason(
        ArchivePlatform::WindowsX64,
        engine,
        &["cublas64_13.dll".into(), "cublasLt64_13.dll".into()],
    )
    .unwrap();
    assert!(cublas.contains("Pumas does not install"), "{cublas}");
    assert!(
        cublas.contains(
            "https://developer.download.nvidia.com/compute/cuda/redist/libcublas/windows-x86_64/"
        ),
        "{cublas}"
    );
    assert!(cublas.contains("basalt.exe"), "{cublas}");
    let arm = missing_host_libraries_reason(
        ArchivePlatform::WindowsArm64,
        engine,
        &["cublas64_13.dll".into()],
    )
    .unwrap();
    assert!(arm.contains("libcublas/windows-arm64/"), "{arm}");

    let msvc = missing_host_libraries_reason(
        ArchivePlatform::WindowsArm64,
        engine,
        &["VCRUNTIME140.dll".into()],
    )
    .unwrap();
    assert!(
        msvc.contains("Visual C++ v14 Redistributable for arm64"),
        "{msvc}"
    );
    assert!(msvc.contains("latest-supported-vc-redist"), "{msvc}");
    assert!(!msvc.contains("cuBLAS"), "{msvc}");

    // The CUDA runtime (releases up to 0.7) is not in the cuBLAS zip.
    let cudart = missing_host_libraries_reason(
        ArchivePlatform::WindowsX64,
        engine,
        &["cudart64_13.dll".into()],
    )
    .unwrap();
    assert!(cudart.contains("cuda_cudart/windows-x86_64/"), "{cudart}");
    assert!(!cudart.contains("libcublas"), "{cudart}");

    let linux = missing_host_libraries_reason(
        ArchivePlatform::LinuxArm64,
        Path::new("/opt/basalt/bin/basalt"),
        &["libcublas.so.13".into()],
    )
    .unwrap();
    assert!(linux.contains("PUMAS_BASALT_CUDA_LIB_DIR"), "{linux}");
}

#[test]
fn a_windows_engines_libraries_are_found_beside_it() {
    let root = tempfile::tempdir().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir(&bin).unwrap();
    let engine = bin.join("basalt.exe");
    let dirs = host_library_dirs(ArchivePlatform::WindowsX64, &engine, None);
    assert_eq!(dirs.first(), Some(&bin));
    // The engine's folder alone: the host's own cuBLAS (a CUDA toolkit) may
    // be in System32 or on PATH.
    let dirs = &dirs[..1];
    assert!(!host_library_found(
        ArchivePlatform::WindowsX64,
        dirs,
        "cublas64_13.dll"
    ));
    std::fs::write(bin.join("cublas64_13.dll"), b"MZ").unwrap();
    assert!(host_library_found(
        ArchivePlatform::WindowsX64,
        dirs,
        "cublas64_13.dll"
    ));
    // A CUDA library directory Pumas was given is searched first.
    let cuda = root.path().join("cuda");
    let dirs = host_library_dirs(ArchivePlatform::LinuxX64, &engine, Some(&cuda));
    assert_eq!(dirs, [cuda]);
}

/// An installed Windows release whose engine links the MSVC runtime and the
/// host provides neither it nor cuBLAS: the launch is refused before Basalt
/// runs, with both reasons. Runs on Windows hosts, against a stub engine.
#[cfg(windows)]
#[tokio::test]
async fn a_windows_launch_without_cublas_or_the_msvc_runtime_is_refused_with_what_to_install() {
    if std::env::var_os("PUMAS_BASALT_CUDA_LIB_DIR").is_some() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let version = root.path().join("v0.7.3");
    std::fs::create_dir_all(version.join("bin")).unwrap();
    std::fs::create_dir_all(version.join(".venv/Scripts")).unwrap();
    std::fs::write(
        version.join(ENTRY),
        crate::native_links::fixtures::pe_importing(
            &["VCRUNTIME140_PUMAS_STUB.dll", "KERNEL32.dll"],
            &[],
        ),
    )
    .unwrap();
    std::fs::write(version.join(SERVER_PYTHON), b"stub").unwrap();
    let mut config = crate::process::BinaryLaunchConfig::basalt("v0.7.3", &version);
    let error = prepare_launch(&mut config, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("VCRUNTIME140_PUMAS_STUB.dll"), "{error}");
    assert!(error.contains("Visual C++ v14 Redistributable"), "{error}");
    // Where the host has cuBLAS (a CUDA toolkit on PATH or in System32) the
    // stub is refused for the Visual C++ runtime alone.
    let search = host_library_dirs(ArchivePlatform::WindowsX64, &version.join(ENTRY), None);
    if !host_library_found(ArchivePlatform::WindowsX64, &search, "cublas64_13.dll") {
        assert!(error.contains("cublas64_13.dll"), "{error}");
        assert!(error.contains("libcublas/windows-"), "{error}");
    }
}

/// The same on Linux: an engine that links a CUDA library the host's loader
/// does not find is refused before it runs, with what to install.
#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_linux_launch_without_its_cuda_libraries_is_refused_with_what_to_install() {
    if std::env::var_os("PUMAS_BASALT_CUDA_LIB_DIR").is_some() {
        return;
    }
    let root = tempfile::tempdir().unwrap();
    let version = root.path().join("v0.5.6");
    std::fs::create_dir_all(version.join("bin")).unwrap();
    std::fs::create_dir_all(version.join(".venv/bin")).unwrap();
    std::fs::write(
        version.join(ENTRY),
        crate::native_links::fixtures::elf_needing(&["libcublas_pumas_stub.so.13", "libc.so.6"]),
    )
    .unwrap();
    std::fs::write(version.join(SERVER_PYTHON), b"stub").unwrap();
    let mut config = crate::process::BinaryLaunchConfig::basalt("v0.5.6", &version);
    let error = prepare_launch(&mut config, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(error.contains("libcublas_pumas_stub.so.13"), "{error}");
    assert!(error.contains("PUMAS_BASALT_CUDA_LIB_DIR"), "{error}");
    assert!(!error.contains("libc.so.6"), "{error}");
}
