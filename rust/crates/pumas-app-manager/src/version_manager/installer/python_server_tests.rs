//! The Tier 1 Python server install plan and lock, asserted without running
//! them: no interpreter, index or download is touched.

use super::*;
use pumas_library::plugins::PluginManifest;
use serde_json::json;

fn manifest_spec(plugin: &str) -> OpenAiServerSpec {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../../launcher-data/plugins")
        .join(format!("{plugin}.json"));
    let json = std::fs::read_to_string(&path).unwrap();
    PluginManifest::decode(&format!("{plugin}.json"), &json)
        .unwrap()
        .as_inference_backend()
        .unwrap()
        .openai_server_spec()
        .unwrap()
}

fn build<'a>(spec: &'a OpenAiServerSpec, id: &str) -> &'a PythonServerBuild {
    spec.builds.iter().find(|build| build.id == id).unwrap()
}

fn paths() -> InstallPaths {
    InstallPaths {
        interpreter: PathBuf::from("/managed-python/cpython-3.13/bin/python3.13"),
        runtime: PathBuf::from("/versions/.torch-install-x/runtime"),
        pip_cache: PathBuf::from("/launcher-data/cache/pip"),
    }
}

/// Arguments as text, with `/` between path parts on every system: Windows
/// joins them with `\`, and pip and venv accept either.
fn strings(args: &[OsString]) -> Vec<String> {
    args.iter()
        .map(|arg| {
            let text = arg.to_string_lossy().into_owned();
            if cfg!(windows) {
                text.replace('\\', "/")
            } else {
                text
            }
        })
        .collect()
}

const CPU_WHEEL: &str = "https://github.com/vllm-project/vllm/releases/download/v0.35.0/vllm-0.35.0+cpu-cp38-abi3-manylinux_2_35_x86_64.whl";
const CPU_SHA: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

fn cpu_wheel() -> VerifiedWheel {
    VerifiedWheel {
        url: CPU_WHEEL.into(),
        sha256: CPU_SHA.into(),
        local: None,
    }
}

#[test]
fn the_cuda_build_resolves_the_exact_release_from_pypi_and_installs_only_the_lock() {
    let spec = manifest_spec("vllm");
    let plan = InstallPlan::new(build(&spec, "cuda"), "0.35.0", None, &paths()).unwrap();
    assert_eq!(plan.root, "vllm==0.35.0");
    assert_eq!(
        plan.venv.program,
        PathBuf::from("/managed-python/cpython-3.13/bin/python3.13")
    );
    assert_eq!(
        strings(&plan.venv.args),
        [
            "-I",
            "-B",
            "-m",
            "venv",
            "/versions/.torch-install-x/runtime/venv"
        ]
    );
    let venv_python = pumas_library::platform::paths::venv_python(Path::new(
        "/versions/.torch-install-x/runtime",
    ));
    assert_eq!(plan.resolve.program, venv_python);
    assert_eq!(
        strings(&plan.resolve.args),
        [
            "-I",
            "-B",
            "-m",
            "pip",
            "--isolated",
            "--no-input",
            "--disable-pip-version-check",
            "install",
            "--cache-dir",
            "/launcher-data/cache/pip",
            "--dry-run",
            "--ignore-installed",
            "--only-binary=:all:",
            "--index-url",
            "https://pypi.org/simple",
            "--report",
            "/versions/.torch-install-x/runtime/install-records/pip-resolution.json",
            "vllm==0.35.0",
        ]
    );
    // No version of anything but the release is written: Torch and every
    // other dependency come from vLLM's own metadata.
    assert!(!strings(&plan.resolve.args)
        .iter()
        .any(|arg| arg.starts_with("torch") || arg.contains("==") && arg != "vllm==0.35.0"));
    assert_eq!(plan.install.program, venv_python);
    assert_eq!(
        strings(&plan.install.args),
        [
            "-I",
            "-B",
            "-m",
            "pip",
            "--isolated",
            "--no-input",
            "--disable-pip-version-check",
            "install",
            "--cache-dir",
            "/launcher-data/cache/pip",
            "--no-deps",
            "--no-index",
            "--require-hashes",
            "--ignore-installed",
            "--only-binary=:all:",
            "--report",
            "/versions/.torch-install-x/runtime/install-records/pip-install.json",
            "--requirement",
            "/versions/.torch-install-x/runtime/requirements.txt",
        ]
    );
}

#[test]
fn the_cpu_build_resolves_its_verified_release_wheel_with_the_cpu_torch_index() {
    let spec = manifest_spec("vllm");
    let cpu = build(&spec, "cpu");
    let plan = InstallPlan::new(cpu, "0.35.0", Some(&cpu_wheel()), &paths()).unwrap();
    assert_eq!(plan.root, format!("vllm @ {CPU_WHEEL}#sha256={CPU_SHA}"));
    let args = strings(&plan.resolve.args);
    let at = |flag: &str| args.iter().position(|arg| arg == flag).unwrap();
    assert_eq!(args[at("--index-url") + 1], "https://pypi.org/simple");
    assert_eq!(
        args[at("--extra-index-url") + 1],
        "https://download.pytorch.org/whl/cpu"
    );
    assert_eq!(args.last().unwrap(), &plan.root);
    // A release-asset build needs its verified wheel, and an index build
    // takes none.
    assert!(InstallPlan::new(cpu, "0.35.0", None, &paths()).is_err());
    assert!(
        InstallPlan::new(build(&spec, "cuda"), "0.35.0", Some(&cpu_wheel()), &paths()).is_err()
    );
}

#[test]
fn sglang_allows_prerelease_dependencies_as_upstream_installs_it() {
    let spec = manifest_spec("sglang");
    let plan = InstallPlan::new(build(&spec, "cuda"), "0.6.1", None, &paths()).unwrap();
    assert_eq!(plan.root, "sglang==0.6.1");
    let args = strings(&plan.resolve.args);
    assert!(args.contains(&"--pre".to_string()), "{args:?}");
    assert!(!strings(&plan.install.args).contains(&"--pre".to_string()));
}

fn entry(name: &str, version: &str, url: &str, sha256: Option<&str>) -> serde_json::Value {
    let mut archive = json!({});
    if let Some(sha256) = sha256 {
        archive = json!({"hashes": {"sha256": sha256}});
    }
    json!({
        "metadata": {"name": name, "version": version},
        "download_info": {"url": url, "archive_info": archive}
    })
}

const SHA: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

fn pypi(file: &str) -> String {
    format!("https://files.pythonhosted.org/packages/ab/cd/{file}")
}

#[test]
fn a_resolution_becomes_a_hash_lock_of_binary_wheels_from_declared_origins() {
    let spec = manifest_spec("vllm");
    let cuda = build(&spec, "cuda");
    let plan = InstallPlan::new(cuda, "0.35.0", None, &paths()).unwrap();
    let report = json!({"install": [
        entry("vllm", "0.35.0", &pypi("vllm-0.35.0-cp38-abi3-manylinux_2_31_x86_64.whl"), Some(SHA)),
        entry("Torch", "2.13.0", &pypi("torch-2.13.0-cp313-cp313-manylinux_2_28_x86_64.whl"), Some(SHA)),
    ]});
    let lock = lock_from_report(&report, &plan, cuda, None).unwrap();
    assert_eq!(lock.len(), 2);
    assert_eq!(lock[1].name, "torch");
    assert_eq!(lock[1].version, "2.13.0");
    assert_eq!(
        lock_text(&lock).lines().nth(1).unwrap(),
        format!(
            "torch @ {} --hash=sha256:{SHA}",
            pypi("torch-2.13.0-cp313-cp313-manylinux_2_28_x86_64.whl")
        )
    );
    verify_install_report("vLLM", &report, &lock, &Default::default()).unwrap();
}

#[test]
fn a_resolution_outside_the_declared_artifacts_is_refused_with_the_artifact() {
    let spec = manifest_spec("vllm");
    let cuda = build(&spec, "cuda");
    let plan = InstallPlan::new(cuda, "0.35.0", None, &paths()).unwrap();
    let vllm = || {
        entry(
            "vllm",
            "0.35.0",
            &pypi("vllm-0.35.0-cp38-abi3-manylinux_2_31_x86_64.whl"),
            Some(SHA),
        )
    };
    let refused = |extra: serde_json::Value| {
        let report = json!({"install": [vllm(), extra]});
        lock_from_report(&report, &plan, cuda, None).unwrap_err()
    };
    let reason = refused(entry(
        "evil",
        "1.0",
        "https://example.com/evil-1.0-py3-none-any.whl",
        Some(SHA),
    ));
    assert!(
        reason.contains("none of the build's declared origins"),
        "{reason}"
    );
    for lookalike in [
        "https://files.pythonhosted.org.evil.net/packages/x-1.0-py3-none-any.whl",
        "https://files.pythonhosted.org/other/x-1.0-py3-none-any.whl",
        "https://files.pythonhosted.org/packages/../other/x-1.0-py3-none-any.whl",
        "https://files.pythonhosted.org/packages/%2e%2e/other/x-1.0-py3-none-any.whl",
        "https://files.pythonhosted.org:8443/packages/x-1.0-py3-none-any.whl",
        "https://user@files.pythonhosted.org/packages/x-1.0-py3-none-any.whl",
        "https://files.pythonhosted.org/packages/x-1.0-py3-none-any.whl?x=.whl",
        "http://files.pythonhosted.org/packages/x-1.0-py3-none-any.whl",
    ] {
        let reason = refused(entry("x", "1.0", lookalike, Some(SHA)));
        assert!(
            reason.contains("none of the build's declared origins"),
            "{lookalike}: {reason}"
        );
    }
    let reason = refused(entry("sdist", "1.0", &pypi("sdist-1.0.tar.gz"), Some(SHA)));
    assert!(reason.contains("not a binary wheel"), "{reason}");
    let reason = refused(entry(
        "nohash",
        "1.0",
        &pypi("nohash-1.0-py3-none-any.whl"),
        None,
    ));
    assert!(reason.contains("no SHA-256"), "{reason}");
    let reason = refused(vllm());
    assert!(reason.contains("resolved twice"), "{reason}");
    // The project is exactly the release chosen.
    let report = json!({"install": [entry("vllm", "0.36.0", &pypi("vllm-0.36.0-cp38-abi3-manylinux_2_31_x86_64.whl"), Some(SHA))]});
    let reason = lock_from_report(&report, &plan, cuda, None).unwrap_err();
    assert!(reason.contains("not the release chosen"), "{reason}");
    let report = json!({"install": [entry("torch", "2.13.0", &pypi("torch-2.13.0-py3-none-any.whl"), Some(SHA))]});
    let reason = lock_from_report(&report, &plan, cuda, None).unwrap_err();
    assert!(reason.contains("does not install vllm"), "{reason}");
    assert!(lock_from_report(&json!({"install": []}), &plan, cuda, None).is_err());
}

#[test]
fn the_cpu_build_locks_only_its_publisher_verified_wheel() {
    let spec = manifest_spec("vllm");
    let cpu = build(&spec, "cpu");
    let wheel = cpu_wheel();
    let plan = InstallPlan::new(cpu, "0.35.0", Some(&wheel), &paths()).unwrap();
    let torch = entry(
        "torch",
        "2.13.0+cpu",
        "https://download.pytorch.org/whl/cpu/torch-2.13.0%2Bcpu-cp313-cp313-manylinux_2_28_x86_64.whl",
        Some(SHA),
    );
    // pip reports the URL with its hash fragment; the lock keeps the URL.
    // The CPU wheel's own metadata carries vLLM's local version.
    let ours = entry(
        "vllm",
        "0.35.0+cpu",
        &format!("{CPU_WHEEL}#sha256={CPU_SHA}"),
        Some(CPU_SHA),
    );
    let lock = lock_from_report(
        &json!({"install": [ours, torch.clone()]}),
        &plan,
        cpu,
        Some(&wheel),
    )
    .unwrap();
    assert_eq!(lock[0].url, CPU_WHEEL);
    assert_eq!(lock[0].version, "0.35.0+cpu");
    let newer = entry("vllm", "0.36.0+cpu", CPU_WHEEL, Some(CPU_SHA));
    let reason = lock_from_report(
        &json!({"install": [newer, torch.clone()]}),
        &plan,
        cpu,
        Some(&wheel),
    )
    .unwrap_err();
    assert!(reason.contains("not the release chosen"), "{reason}");
    let other = entry("vllm", "0.35.0+cpu", CPU_WHEEL, Some(SHA));
    let reason = lock_from_report(
        &json!({"install": [other, torch]}),
        &plan,
        cpu,
        Some(&wheel),
    )
    .unwrap_err();
    assert!(reason.contains("publisher-verified"), "{reason}");
}

#[cfg(unix)]
#[test]
fn a_held_release_wheel_resolves_from_its_copy_and_locks_by_its_publisher_url() {
    let spec = manifest_spec("vllm");
    let cpu = build(&spec, "cpu");
    let file = "/launcher-data/cache/vllm-wheels/set-1/vllm-0.35.0+cpu-cp38-abi3-manylinux_2_35_x86_64.whl";
    let wheel = VerifiedWheel {
        local: Some(PathBuf::from(file)),
        ..cpu_wheel()
    };
    let plan = InstallPlan::new(cpu, "0.35.0", Some(&wheel), &paths()).unwrap();
    // The dry run reads the held copy: nothing fetches the wheel again.
    let local = reqwest::Url::from_file_path(file).unwrap();
    assert_eq!(plan.root, format!("vllm @ {local}#sha256={CPU_SHA}"));
    assert!(!plan.root.contains("github.com"), "{}", plan.root);
    let torch = entry(
        "torch",
        "2.13.0+cpu",
        "https://download.pytorch.org/whl/cpu/torch-2.13.0%2Bcpu-cp313-cp313-manylinux_2_28_x86_64.whl",
        Some(SHA),
    );
    // pip may report the copy's URL percent-encoded; it is the same file.
    let reported = format!("file://{}", file.replace('+', "%2B"));
    let ours = entry(
        "vllm",
        "0.35.0+cpu",
        &format!("{reported}#sha256={CPU_SHA}"),
        Some(CPU_SHA),
    );
    let lock = lock_from_report(
        &json!({"install": [ours, torch.clone()]}),
        &plan,
        cpu,
        Some(&wheel),
    )
    .unwrap();
    assert_eq!(lock[0].url, CPU_WHEEL);
    // Any other local file is not from a declared origin.
    let elsewhere = entry(
        "vllm",
        "0.35.0+cpu",
        "file:///tmp/vllm-0.35.0+cpu-cp38-abi3-manylinux_2_35_x86_64.whl",
        Some(CPU_SHA),
    );
    let reason = lock_from_report(
        &json!({"install": [elsewhere, torch.clone()]}),
        &plan,
        cpu,
        Some(&wheel),
    )
    .unwrap_err();
    assert!(reason.contains("declared origins"), "{reason}");
    // A dependency at the copy's path is not the release wheel.
    let impostor = entry("torch", "2.13.0+cpu", &reported, Some(SHA));
    let reason = lock_from_report(
        &json!({"install": [entry("vllm", "0.35.0+cpu", &reported, Some(CPU_SHA)), impostor]}),
        &plan,
        cpu,
        Some(&wheel),
    )
    .unwrap_err();
    assert!(reason.contains("declared origins"), "{reason}");
}

#[test]
fn acquired_wheels_install_by_name_version_and_hash_from_their_directory() {
    let spec = manifest_spec("vllm");
    let plan = InstallPlan::new(build(&spec, "cuda"), "0.35.0", None, &paths()).unwrap();
    let args = strings(
        &plan
            .install_from_wheels(&[Path::new("/wheels/release"), Path::new("/wheels/set-1")])
            .args,
    );
    let tail: Vec<_> = args[args.len() - 8..].iter().map(String::as_str).collect();
    assert_eq!(
        tail,
        [
            "--report",
            "/versions/.torch-install-x/runtime/install-records/pip-install.json",
            "--find-links",
            "/wheels/release",
            "--find-links",
            "/wheels/set-1",
            "--requirement",
            "/versions/.torch-install-x/runtime/install-records/requirements-local.txt",
        ]
    );
    for flag in ["--no-index", "--require-hashes", "--no-deps"] {
        assert!(args.contains(&flag.to_string()), "{flag}");
    }
    let lock = [LockedArtifact {
        name: "vllm".into(),
        version: "0.35.0".into(),
        url: pypi("vllm.whl"),
        sha256: SHA.into(),
    }];
    assert_eq!(
        local_lock_text(&lock),
        format!("vllm==0.35.0 --hash=sha256:{SHA}\n")
    );
}

#[test]
fn an_install_must_install_exactly_the_lock() {
    let lock = vec![
        LockedArtifact {
            name: "vllm".into(),
            version: "0.35.0".into(),
            url: pypi("vllm.whl"),
            sha256: SHA.into(),
        },
        LockedArtifact {
            name: "torch".into(),
            version: "2.13.0".into(),
            url: pypi("torch.whl"),
            sha256: SHA.into(),
        },
    ];
    let none = std::collections::HashMap::new();
    let installed = |entries: Vec<serde_json::Value>| {
        verify_install_report("vLLM", &json!({ "install": entries }), &lock, &none)
            .map_err(|error| error.to_string())
    };
    let vllm = entry("vllm", "0.35.0", &pypi("vllm.whl"), Some(SHA));
    let torch = entry("torch", "2.13.0", &pypi("torch.whl"), Some(SHA));
    installed(vec![vllm.clone(), torch.clone()]).unwrap();
    let differ = "vLLM installed artifacts differ from the accepted hash lock";
    assert!(installed(vec![vllm.clone()]).unwrap_err().contains(differ));
    let extra = entry("extra", "1.0", &pypi("extra.whl"), Some(SHA));
    assert!(installed(vec![vllm.clone(), torch.clone(), extra])
        .unwrap_err()
        .contains(differ));
    let changed = entry("torch", "2.14.0", &pypi("torch.whl"), Some(SHA));
    assert!(installed(vec![vllm.clone(), changed])
        .unwrap_err()
        .contains(differ));
    // An acquired wheel must be installed from its acquired file.
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("torch.whl");
    std::fs::write(&file, b"wheel").unwrap();
    let local = std::collections::HashMap::from([("torch".to_string(), file.clone())]);
    let from_file = entry(
        "torch",
        "2.13.0",
        reqwest::Url::from_file_path(&file).unwrap().as_str(),
        Some(SHA),
    );
    let report = json!({"install": [vllm.clone(), from_file]});
    verify_install_report("vLLM", &report, &lock, &local).unwrap();
    let report = json!({"install": [vllm, torch]});
    assert!(verify_install_report("vLLM", &report, &lock, &local).is_err());
}

fn release(tag: &str, prerelease: bool, assets: &[&str]) -> GitHubRelease {
    GitHubRelease {
        tag_name: tag.into(),
        name: tag.into(),
        published_at: String::new(),
        body: None,
        tarball_url: None,
        zipball_url: None,
        prerelease,
        assets: assets
            .iter()
            .map(|name| GitHubAsset {
                name: (*name).into(),
                size: 7,
                download_url: format!("https://github.com/o/r/releases/download/{tag}/{name}"),
                content_type: None,
            })
            .collect(),
        html_url: String::new(),
        total_size: Some(1),
        archive_size: Some(1),
        dependencies_size: None,
        unavailable_reason: None,
        install_availability: None,
        target_commitish: None,
        asset_release_tag: None,
    }
}

#[test]
fn each_stable_release_is_listed_once_per_build_this_host_has() {
    let spec = manifest_spec("vllm");
    let releases = vec![
        release(
            "v0.35.0",
            false,
            &["vllm-0.35.0+cpu-cp38-abi3-manylinux_2_35_x86_64.whl"],
        ),
        release("v0.34.1", false, &[]),
        release("v0.36.0rc1", true, &[]),
        release("v0.36.0rc2", false, &[]),
    ];
    let listed = installable_releases(&spec, releases.clone(), "x86_64");
    let tags: Vec<_> = listed.iter().map(|entry| entry.tag_name.as_str()).collect();
    assert_eq!(
        tags,
        ["v0.35.0+cuda", "v0.35.0+cpu", "v0.34.1+cuda", "v0.34.1+cpu"]
    );
    assert_eq!(listed[1].archive_size, Some(7));
    assert!(listed[0].unavailable_reason.is_none() && listed[0].archive_size.is_none());
    let missing = listed[3].unavailable_reason.as_deref().unwrap();
    assert!(missing.contains("no cpu wheel for x86_64"), "{missing}");
    // The CPU build exists for x86_64 only.
    let arm: Vec<_> = installable_releases(&spec, releases, "aarch64")
        .into_iter()
        .map(|entry| entry.tag_name)
        .collect();
    assert_eq!(arm, ["v0.35.0+cuda", "v0.34.1+cuda"]);
    // SGLang's repository also tags its router: only server releases list.
    let sglang = manifest_spec("sglang");
    let listed: Vec<_> = installable_releases(
        &sglang,
        vec![
            release("v0.6.1", false, &[]),
            release("gateway-v0.2.3", false, &[]),
        ],
        "x86_64",
    )
    .into_iter()
    .map(|entry| entry.tag_name)
    .collect();
    assert_eq!(listed, ["v0.6.1+cuda"]);
}

#[test]
fn build_tags_are_a_stable_release_and_a_build_id() {
    assert_eq!(stable_release_version("v0.35.0"), Some("0.35.0"));
    assert_eq!(stable_release_version("v0.4.0.post1"), Some("0.4.0.post1"));
    for tag in [
        "0.35.0",
        "v0.35.0rc1",
        "v1",
        "gateway-v0.2.3",
        "v0.35.0.dev1",
        "v0..1",
    ] {
        assert_eq!(stable_release_version(tag), None, "{tag}");
    }
    assert!(is_build_tag("v0.35.0+cuda"));
    assert!(is_build_tag("v0.35.0+cpu"));
    for tag in [
        "v0.35.0",
        "v0.35.0+",
        "v0.35.0+CUDA",
        "v0.35.0rc1+cuda",
        "v0.35.0+cu-da",
    ] {
        assert!(!is_build_tag(tag), "{tag}");
    }
}

#[test]
fn hosts_are_refused_with_their_variants_reason_and_wsl_is_linux() {
    let spec = manifest_spec("vllm");
    assert_eq!(spec.host_refusal("vLLM", "linux", "x86_64"), None);
    let windows = spec.host_refusal("vLLM", "windows", "x86_64").unwrap();
    assert!(windows.contains("WSL2"), "{windows}");
    let mac = spec.host_refusal("vLLM", "macos", "aarch64").unwrap();
    assert!(mac.contains("only from source"), "{mac}");
    assert!(spec.host_refusal("vLLM", "linux", "aarch64").is_some());
    let sglang = manifest_spec("sglang");
    assert_eq!(sglang.host_refusal("SGLang", "linux", "x86_64"), None);
    assert!(sglang.host_refusal("SGLang", "windows", "x86_64").is_some());
}
