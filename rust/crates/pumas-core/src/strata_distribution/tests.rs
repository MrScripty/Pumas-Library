use super::*;
use std::path::{Path, PathBuf};

fn engine(
    version: &str,
    variant: &str,
    archs: &[&str],
    driver: &str,
    shape: Option<&str>,
) -> serde_json::Value {
    let name = match shape {
        Some(shape) => format!("strata-{}", shape.replace('_', "-")),
        None => "strata-engine".into(),
    };
    let mut package = serde_json::json!({
        "version": version, "platform": "linux-x86_64", "backend": "cuda", "variant": variant,
        "archs": archs, "min_driver": {"nvidia": driver}, "min_runtime": null,
        "build_id": "x", "format": "tar.gz",
        "url": format!("https://github.com/Niko1221/Strata/releases/download/v0.2.25/{name}-{version}-linux-x86_64-cuda-{variant}.tar.gz"),
        "size": 10, "sha256": "a".repeat(64), "manifest_sha256": "b".repeat(64),
        "installed_bytes": 20, "notes": ""
    });
    if let Some(shape) = shape {
        package["shape"] = shape.into();
    }
    package
}

/// A feed of the shape v0.2.31 publishes, trimmed.
fn feed() -> Feed {
    let blackwell = ["sm_75", "sm_86", "sm_89", "sm_120", "compute_120"];
    let older = [
        "sm_60",
        "sm_61",
        "sm_70",
        "sm_75",
        "sm_80",
        "sm_86",
        "sm_89",
        "compute_89",
    ];
    Feed::parse(
        serde_json::json!({
            "schema_version": 1, "feed": "strata", "channel": "stable", "sequence": 156,
            "generated_at": "2026-12-14T00:00:00Z", "expires_at": null, "app": {},
            "control": {"version": "0.1.80", "packages": [
                {"platform": "linux-x86_64", "format": "tar.gz", "url": "strata-control-0.1.80-linux-x86_64.tar.gz",
                 "size": 96744110, "sha256": "c".repeat(64), "installed_bytes": 340847507, "entry": "strata.py"},
                {"platform": "windows-x86_64", "format": "zip", "url": "strata-control-0.1.80-windows-x86_64.zip",
                 "size": 1, "sha256": "d".repeat(64), "installed_bytes": 1, "entry": "strata.py"}
            ]},
            "engine": {"packages": [
                engine("0.1.73", "cuda12", &older, "575.51", None),
                engine("0.1.73", "cuda13", &blackwell, "580.65", None),
                engine("0.1.72", "cuda13", &blackwell, "580.65", None),
                {"version": "0.1.73", "platform": "linux-x86_64", "backend": "hip", "variant": "",
                 "archs": ["gfx1100"], "format": "tar.gz", "url": "strata-engine-hip.tar.gz",
                 "size": 1, "sha256": "e".repeat(64)}
            ]},
            "shape_engines": {"packages": [
                engine("0.1.79", "cuda13", &blackwell, "580.65", Some("q4_lite")),
                engine("0.1.79", "cuda12", &blackwell, "575.51", Some("q4_lite")),
                engine("0.1.67", "cuda13", &["sm_90"], "580.65", Some("hy4"))
            ]},
            "drafters": {}, "dsv41": {}
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap()
}

fn rtx_5090() -> HostFacts {
    HostFacts {
        platform: Some("linux-x86_64"),
        cuda_archs: vec!["sm_120".into()],
        nvidia_driver: Some("595.84".into()),
        amd_gfx: Vec::new(),
    }
}

#[test]
fn the_newest_fitting_package_of_each_component_is_chosen() {
    let selection = select(&feed(), &rtx_5090()).unwrap();
    assert_eq!(selection.control_version, "0.1.80");
    assert_eq!(selection.control.platform, "linux-x86_64");
    let chosen: Vec<_> = selection
        .engines
        .iter()
        .map(|package| {
            (
                package.component(),
                package.version.as_str(),
                package.variant.as_str(),
            )
        })
        .collect();
    // CUDA 13 beside CUDA 12 at one version; the older engine 0.1.72 loses.
    assert_eq!(
        chosen,
        [
            ("Strata engine".to_string(), "0.1.73", "cuda13"),
            ("q4_lite engine".to_string(), "0.1.79", "cuda13"),
        ]
    );
    // The hy4 engine has code for sm_90 only: skipped, with its reason.
    assert_eq!(selection.skipped.len(), 1);
    assert_eq!(selection.skipped[0].0, "hy4 engine");
    assert!(
        selection.skipped[0].1[0].contains("has code for sm_90"),
        "{:?}",
        selection.skipped
    );
}

#[test]
fn an_older_driver_takes_the_build_it_can_run_or_says_why_not() {
    let mut host = rtx_5090();
    host.nvidia_driver = Some("576.10".into());
    let selection = select(&feed(), &host).unwrap();
    assert!(selection
        .engines
        .iter()
        .all(|package| package.variant == "cuda12"));
    host.nvidia_driver = Some("560.00".into());
    let refusal = select(&feed(), &host).unwrap_err();
    assert!(
        refusal.contains("needs NVIDIA driver 575.51 or newer; this host has 560.00")
            && refusal.contains("Pumas does not install it"),
        "{refusal}"
    );
    // A driver that does not say its version is not a refusal; it takes the
    // build that needs the oldest driver, and Strata's own install checks it
    // again.
    host.nvidia_driver = None;
    assert!(select(&feed(), &host)
        .unwrap()
        .engines
        .iter()
        .all(|package| package.variant == "cuda12"));
}

#[test]
fn a_package_whose_version_cannot_be_compared_is_skipped_with_the_reason() {
    let mut feed = feed();
    for package in &mut feed.shape_engines.packages {
        package.version = "0.1.80-rc1".into();
    }
    let selection = select(&feed, &rtx_5090()).unwrap();
    let q4 = selection
        .skipped
        .iter()
        .find(|(component, _)| component == "q4_lite engine")
        .expect("q4_lite skipped");
    assert!(
        q4.1.iter()
            .any(|reason| reason.contains("0.1.80-rc1, which Pumas cannot compare")),
        "{q4:?}"
    );
}

#[test]
fn versions_are_compared_as_strata_compares_them() {
    use super::version_at_least;
    assert_eq!(version_at_least("0.1.75.1", "0.1.75"), Some(true));
    assert_eq!(version_at_least("0.1.73", "0.1.75"), Some(false));
    // Split at `-` and `+` too, and a part that is not a number counts as 0.
    assert_eq!(version_at_least("580.65-beta", "580.65.0"), Some(true));
    assert_eq!(version_at_least("0.1.80-rc1", "0.1.80.1"), Some(false));
    assert_eq!(version_at_least("1.2+local", "1.2"), Some(true));
    assert_eq!(version_at_least("", "1.0"), None);
    // A package's own version is strict, as in Strata's feed.
    use super::package_version_key;
    assert_eq!(package_version_key("0.1.75"), Some([0, 1, 75, 0]));
    assert_eq!(package_version_key("0.1.75.1"), Some([0, 1, 75, 1]));
    for refused in ["0.1.80-rc1", "0.1", "1.2.3.4.5", "0.1.x", ""] {
        assert_eq!(package_version_key(refused), None, "{refused}");
    }
}

#[test]
fn hosts_strata_cannot_run_here_are_refused_with_the_reason() {
    let mut host = rtx_5090();
    host.cuda_archs.clear();
    let refusal = select(&feed(), &host).unwrap_err();
    assert!(
        refusal.contains("NVIDIA driver reports no device, and no AMD GPU is listed"),
        "{refusal}"
    );
    // Windows and macOS are refused only for what their host lacks.
    for platform in ["windows-x86_64", "linux-aarch64"] {
        let host = HostFacts {
            platform: Some(platform),
            ..rtx_5090()
        };
        assert_eq!(host_refusal(&host), None, "{platform}");
    }
    let mac = HostFacts {
        platform: Some("macos-arm64"),
        cuda_archs: Vec::new(),
        nvidia_driver: None,
        amd_gfx: Vec::new(),
    };
    assert_eq!(host_refusal(&mac), None);
    // An AMD GPU is chosen for, but not offered yet.
    let amd = HostFacts {
        cuda_archs: Vec::new(),
        nvidia_driver: None,
        amd_gfx: vec!["gfx1100".into()],
        ..rtx_5090()
    };
    assert_eq!(
        host_refusal(&amd).unwrap(),
        format!(
            "Strata's AMD (HIP) engines are not offered for this host's AMD GPU (gfx1100). \
             {HIP_PLANNED}"
        )
    );
    let host = HostFacts {
        platform: None,
        ..rtx_5090()
    };
    assert!(host_refusal(&host)
        .unwrap()
        .contains("publishes packages for"));
    let mut feed = feed();
    feed.control
        .packages
        .retain(|package| package.platform != "linux-x86_64");
    let refusal = select(&feed, &rtx_5090()).unwrap_err();
    assert!(
        refusal.contains("no Control package for linux-x86_64 (it has windows-x86_64)"),
        "{refusal}"
    );
}

#[test]
fn a_card_no_engine_has_code_for_is_refused_with_every_reason() {
    let host = HostFacts {
        cuda_archs: vec!["sm_50".into()],
        ..rtx_5090()
    };
    let refusal = select(&feed(), &host).unwrap_err();
    assert!(refusal.starts_with("this Strata release has no engine for this host"));
    assert!(refusal.contains("this host's GPU is sm_50"), "{refusal}");
}

#[test]
fn a_package_for_a_newer_control_than_the_release_is_skipped() {
    let mut feed = feed();
    for package in &mut feed.shape_engines.packages {
        package.min_runtime = Some("0.1.81".into());
    }
    let selection = select(&feed, &rtx_5090()).unwrap();
    assert_eq!(selection.engines.len(), 1);
    assert!(selection.skipped.iter().any(|(component, reasons)| {
        component == "q4_lite engine" && reasons[0].contains("needs Strata Control 0.1.81")
    }));
}

#[test]
fn cuda_code_runs_on_its_major_version_and_ptx_on_newer_cards() {
    let archs = |list: &[&str]| {
        list.iter()
            .map(|arch| (*arch).to_string())
            .collect::<Vec<_>>()
    };
    assert!(arch_covers(&archs(&["sm_86"]), &archs(&["sm_89"])));
    assert!(!arch_covers(&archs(&["sm_86"]), &archs(&["sm_80"])));
    assert!(!arch_covers(&archs(&["sm_86"]), &archs(&["sm_90"])));
    assert!(arch_covers(&archs(&["sm_120"]), &archs(&["sm_121"])));
    assert!(arch_covers(&archs(&["compute_89"]), &archs(&["sm_120"])));
    assert!(!arch_covers(&archs(&["compute_120"]), &archs(&["sm_89"])));
    assert!(arch_covers(&archs(&["sm_86"]), &[]));
}

#[test]
fn feed_addresses_must_name_this_projects_release_assets() {
    assert_eq!(
        release_asset("strata-control-0.1.80-linux-x86_64.tar.gz", "v0.2.31"),
        Some((
            "v0.2.31".into(),
            "strata-control-0.1.80-linux-x86_64.tar.gz".into()
        ))
    );
    assert_eq!(
        release_asset(
            "https://github.com/Niko1221/Strata/releases/download/v0.2.25/strata-engine-0.1.73.tar.gz",
            "v0.2.31"
        ),
        Some(("v0.2.25".into(), "strata-engine-0.1.73.tar.gz".into()))
    );
    for refused in [
        "https://github.com/someone/Strata/releases/download/v1/x.tar.gz",
        "https://example.com/x.tar.gz",
        "../x.tar.gz",
        "https://github.com/Niko1221/Strata/releases/download/v1/a/b.tar.gz",
        "https://github.com/Niko1221/Strata/releases/download/../x.tar.gz",
    ] {
        assert_eq!(release_asset(refused, "v0.2.31"), None, "{refused}");
    }
}

#[test]
fn a_feed_of_another_schema_is_refused() {
    let refusal = Feed::parse(br#"{"schema_version": 2, "sequence": 1, "control": {"version": "1", "packages": []}, "engine": {"packages": []}}"#)
        .unwrap_err();
    assert!(refusal.contains("schema version 2"), "{refusal}");
    assert!(Feed::parse(b"not json").is_err());
}

#[test]
fn setup_output_names_the_run_config_or_why_it_stopped() {
    let done = br#"{"schema_version": 1, "event": "step", "n": 1, "title": "checking your PC"}
{"schema_version": 1, "event": "done", "exit_code": 0, "run_config": "/d/configs/qwen.json"}
"#;
    assert_eq!(
        setup_outcome(&done[..]),
        Ok(PathBuf::from("/d/configs/qwen.json"))
    );
    let failed = br#"{"schema_version": 1, "event": "error", "message": "the engine could not be installed", "hint": "Run strata update", "exit_code": 1}
{"schema_version": 1, "event": "done", "exit_code": 1, "run_config": null}
"#;
    assert_eq!(
        setup_outcome(&failed[..]),
        Err("the engine could not be installed. Run strata update".into())
    );
    // An error setup recovered from (a missing optional file) is not why it
    // stopped.
    let recovered = br#"{"event": "error", "message": "no vision projector", "exit_code": 1}
{"event": "step", "n": 7}
{"event": "done", "exit_code": 0, "run_config": "/d/configs/qwen.json"}
"#;
    assert_eq!(
        setup_outcome(&recovered[..]),
        Ok(PathBuf::from("/d/configs/qwen.json"))
    );
    assert!(setup_outcome(&b"Traceback"[..])
        .unwrap_err()
        .contains("without reporting"));
}

#[test]
fn the_served_config_names_the_model_and_never_blocks_sleep() {
    let written = serde_json::json!({
        "exe": "component:strata-q4-lite", "args": ["--max-context", "32768", "--native", "/m/a.gguf"],
        "model_name": "qwen4-35b-a3b", "prevent_sleep": true, "log": "/strata/engine.log"
    });
    let served = serving_config(
        written.clone(),
        "llm/qwen/qwen4",
        Path::new("/run/strata-engine.log"),
    )
    .unwrap();
    // Strata reads its own name to tell the build; the library's id is an
    // alias it answers to.
    assert_eq!(served["model_name"], "qwen4-35b-a3b");
    assert_eq!(served["aliases"], serde_json::json!(["llm/qwen/qwen4"]));
    assert_eq!(served["prevent_sleep"], false);
    assert_eq!(served["log"], "/run/strata-engine.log");
    assert_eq!(served["exe"], "component:strata-q4-lite");
    // The engine's arguments are setup's, context included.
    assert_eq!(served["args"], written["args"]);
    assert!(serving_config(serde_json::json!([]), "m", Path::new("/l")).is_err());
}

#[test]
fn declared_files_take_their_roles_over_the_scans_choice() {
    let scanned = BTreeMap::from([
        ("shard1".to_string(), PathBuf::from("/m/a-1.gguf")),
        ("shard2".to_string(), PathBuf::from("/m/a-2.gguf")),
    ]);
    let declared = [crate::model_library::components::ResolvedComponent {
        slot: "mmproj".into(),
        path: "/p/mmproj.gguf".into(),
        bytes: 1,
    }];
    let files = model_files(&scanned, &declared);
    assert_eq!(files.len(), 3);
    let chosen = ScanUse {
        family: "qwen4-35b-a3b".into(),
        model: "UD-Q4_K_M".into(),
        gguf_dir: "/m".into(),
        files: scanned,
    };
    let cards = gpu_args(Some("1")).unwrap();
    let args = setup_args(
        &chosen,
        &files,
        Path::new("/data"),
        Some(65536),
        &cards,
        None,
    );
    assert_eq!(&args[..2], ["--family", "qwen4-35b-a3b"]);
    assert!(args.windows(2).any(|pair| pair == ["--gpu", "1"]));
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--gguf-file", "mmproj=/p/mmproj.gguf"]));
    assert!(args.windows(2).any(|pair| pair == ["--vision", "yes"]));
    assert!(args.windows(2).any(|pair| pair == ["--context", "65536"]));
    // Setup would fetch the draft layer's tensors itself.
    assert!(args.windows(2).any(|pair| pair == ["--mtp", "off"]));
    assert!(args.windows(2).any(|pair| pair == ["--data-dir", "/data"]));
    assert!(args.contains(&"--no-start".to_string()));
}

#[test]
fn every_build_the_scan_names_has_a_first_model_file_and_setup_gets_its_own_roles() {
    // A split build of another family: every shard has the role `model`,
    // so `use.files` keeps only the last; the build's list and the files'
    // headers say which comes first.
    let report: ScanReport = serde_json::from_value(serde_json::json!({
        "use": {"family": "hy4", "model": "Q4_K_M_MTP_Q8_0", "gguf_dir": "/m",
                "files": {"model": "/m/hy4-00002-of-00002.gguf", "vision": "/m/vision.gguf",
                          "mmproj": "/m/mmproj.gguf", "mtp": "/m/mtp.gguf"}},
        "builds": [
            {"family": "hy4", "model": "Q8_0", "can_start": false,
             "files": [{"role": "model", "path": "/m/other.gguf"}]},
            {"family": "hy4", "model": "Q4_K_M_MTP_Q8_0", "can_start": true, "custom": true,
             "files": [{"role": "model", "path": "/m/hy4-00002-of-00002.gguf"},
                       {"role": "model", "path": "/m/hy4-00001-of-00002.gguf"},
                       {"role": "vision", "path": "/m/vision.gguf"}]}
        ],
        "files": [
            {"path": "/m/hy4-00001-of-00002.gguf", "split": {"no": 0, "count": 2}},
            {"path": "/m/hy4-00002-of-00002.gguf", "split": {"no": 1, "count": 2}}
        ]
    }))
    .unwrap();
    assert_eq!(
        report.first_shard(),
        Some(PathBuf::from("/m/hy4-00001-of-00002.gguf"))
    );
    assert!(report.chosen_build().unwrap().custom);
    let chosen = report.chosen.clone().unwrap();
    assert!(!takes_files_by_role(&chosen));
    let files = model_files(&chosen.files, &[]);
    // The vision projector and the draft layer only when declared.
    assert!(!files.contains_key("mmproj") && !files.contains_key("mtp"));
    let first = report.first_shard().unwrap();
    let custom = CustomBuild {
        label: "llm/hy4",
        first_shard: &first,
    };
    let args = setup_args(&chosen, &files, Path::new("/data"), None, &[], Some(custom));
    // Setup finds these in the folder; it takes files by role only for
    // Qwen4's GGUF builds.
    assert!(!args.contains(&"--gguf-file".to_string()), "{args:?}");
    // A custom build is named by its first shard, as Strata's runner does.
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--gguf-dir", "/m/hy4-00001-of-00002.gguf"]));
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--custom-label", "llm/hy4"]));
    assert!(args.windows(2).any(|pair| pair == ["--vision", "no"]));
    assert!(args.windows(2).any(|pair| pair == ["--mtp", "off"]));
    assert!(!args.iter().any(|arg| arg.starts_with("--gpu")));
    // A declared file such a build would not use is refused with the reason.
    let mmproj = crate::model_library::components::ResolvedComponent {
        slot: "mmproj".into(),
        path: "/p/mmproj.gguf".into(),
        bytes: 1,
    };
    let reader = report.chosen_reader();
    assert_eq!(reader, Some(Path::new("/m/vision.gguf")));
    let refusal = check_declared_build(&chosen, Some(&first), reader, &[mmproj]).unwrap_err();
    assert!(refusal.contains("would not be used"), "{refusal}");
    // Its own projector in its folder turns its pictures on.
    let own = crate::model_library::components::ResolvedComponent {
        slot: "mmproj".into(),
        path: "/m/vision.gguf".into(),
        bytes: 1,
    };
    assert!(
        check_declared_build(&chosen, Some(&first), reader, std::slice::from_ref(&own)).is_ok()
    );
    let with_reader = model_files(&chosen.files, &[own]);
    let args = setup_args(&chosen, &with_reader, Path::new("/data"), None, &[], None);
    assert!(args.windows(2).any(|pair| pair == ["--vision", "yes"]));
    assert!(!args.contains(&"--gguf-file".to_string()));

    // Without the build's list (an older report), `use.files` is read.
    let bare: ScanReport = serde_json::from_value(serde_json::json!({
        "use": {"family": "f", "model": "Q4", "gguf_dir": "/m",
                "files": {"shard1": "/m/a-1.gguf", "shard2": "/m/a-2.gguf"}}
    }))
    .unwrap();
    assert_eq!(bare.first_shard(), Some(PathBuf::from("/m/a-1.gguf")));
    assert!(bare.chosen_build().is_none());
}

#[test]
fn setup_is_told_the_gpu_by_number_and_its_plan_must_name_it() {
    assert_eq!(gpu_args(None).unwrap(), Vec::<String>::new());
    assert_eq!(gpu_args(Some("1")).unwrap(), ["--gpu", "1"]);
    assert_eq!(gpu_args(Some("0, 2")).unwrap(), ["--gpus", "0,2"]);
    let refusal = gpu_args(Some("GPU-8a1f")).unwrap_err();
    assert!(refusal.contains("nvidia-smi's number"), "{refusal}");
    assert!(gpu_args(Some("")).is_err());
    let twice = gpu_args(Some("0,1,0")).unwrap_err();
    assert!(twice.contains("names GPU 0 more than once"), "{twice}");

    let config = |gpu: serde_json::Value| serde_json::json!({ "gpu": gpu });
    assert!(planned_gpu(&config(1.into()), Some("1")).is_ok());
    assert!(planned_gpu(&config(serde_json::json!([2, 0])), Some("0,2")).is_ok());
    assert!(planned_gpu(&config("2, 0".into()), Some("0,2")).is_ok());
    let refusal = planned_gpu(&config(0.into()), Some("1")).unwrap_err();
    assert!(refusal.contains("planned for GPU 0"), "{refusal}");
    assert!(planned_gpu(&serde_json::json!({}), Some("1")).is_err());
    assert!(planned_gpu(&serde_json::json!({}), None).is_ok());
}

#[test]
fn a_scan_that_finds_nothing_says_what_strata_reported() {
    let report: ScanReport = serde_json::from_value(serde_json::json!({
        "schema_version": 1, "ok": true, "builds": [
            {"title": "Qwen4-35B-A3B UD-Q4_K_M", "can_start": false,
             "missing": [{"name": "Qwen4-35B-A3B-UD-Q4_K_M-00002-of-00002.gguf", "role": "shard2"}]}
        ],
        "problems": ["two first shards of different builds"], "use": null
    }))
    .unwrap();
    assert_eq!(report.chosen, None);
    let refusal = report.refusal(Path::new("/m"));
    assert!(refusal.contains("two first shards"), "{refusal}");
    assert!(
        refusal.contains("UD-Q4_K_M is missing Qwen4-35B-A3B-UD-Q4_K_M-00002-of-00002.gguf"),
        "{refusal}"
    );
}

#[test]
fn each_model_prepares_in_its_own_folder_with_strata_kept_private() {
    let root = Path::new("/cache/strata");
    let version = Path::new("/versions/v0.2.31");
    let home = StrataHome::new(root);
    let a = home.model_data_dir(Path::new("/lib/llm/a"), None);
    assert_ne!(a, home.model_data_dir(Path::new("/lib/llm/b"), None));
    assert_ne!(
        a,
        home.model_data_dir(Path::new("/lib/llm/a"), Some("1")),
        "each GPU has its own plan"
    );
    assert!(a.starts_with(root.join("models")));
    let environment: BTreeMap<_, _> = home.environment(version).into_iter().collect();
    // Paths as this platform joins them.
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    assert_eq!(environment["STRATA_NO_ACQUIRE"], "1");
    assert_eq!(
        environment["STRATA_COMPONENTS_DIR"],
        text(version.join("components"))
    );
    assert_eq!(
        environment["STRATA_SETTINGS_FILE"],
        text(root.join("settings.json"))
    );
    assert!(Path::new(&environment["XDG_CONFIG_HOME"]).starts_with(root));
    // Strata's Windows folders and UTF-8 mode, as its launcher sets it,
    // there only.
    for name in ["APPDATA", "LOCALAPPDATA"] {
        assert_eq!(
            environment
                .get(name)
                .is_some_and(|folder| Path::new(folder).starts_with(root)),
            cfg!(windows),
            "{name}"
        );
    }
    assert_eq!(
        environment.get("PYTHONUTF8").map(String::as_str),
        cfg!(windows).then_some("1")
    );
    let preparing: BTreeMap<_, _> = home
        .preparation_environment(Path::new("/versions/v0.2.31"))
        .into_iter()
        .collect();
    assert!(!preparing.contains_key("STRATA_NO_ACQUIRE"));
    for name in ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "ALL_PROXY"] {
        assert_eq!(preparing[name], OFFLINE_PROXY);
    }
    assert_eq!(preparing["NO_PROXY"], "");
    assert_eq!(
        preparing["STRATA_SETTINGS_FILE"],
        environment["STRATA_SETTINGS_FILE"]
    );
}

#[test]
fn strata_declares_its_setup_roles_as_slots() {
    let slots: Vec<_> = COMPONENT_SLOTS.iter().map(|slot| slot.id).collect();
    assert_eq!(slots, ["shard1", "shard2", "mmproj"]);
    assert!(COMPONENT_SLOTS.iter().all(|slot| slot.option.is_none()));
}

#[test]
fn prepared_folders_of_models_that_are_gone_are_removed() {
    let root = tempfile::tempdir().unwrap();
    let home = StrataHome::new(root.path().join("strata"));
    let library = root.path().join("lib");
    let kept_package = root.path().join("lib/llm/kept");
    std::fs::create_dir_all(&kept_package).unwrap();
    let kept = home.model_data_dir(&kept_package, None);
    record_model_source(
        &kept,
        &kept_package,
        Some(&model("llm/kept")),
        None,
        None,
        None,
    )
    .unwrap();
    let kept_on_gpu1 = home.model_data_dir(&kept_package, Some("1"));
    record_model_source(&kept_on_gpu1, &kept_package, None, Some("1"), None, None).unwrap();
    let gone_package = root.path().join("lib/llm/gone");
    let gone = home.model_data_dir(&gone_package, None);
    record_model_source(
        &gone,
        &gone_package,
        Some(&model("llm/gone")),
        None,
        None,
        None,
    )
    .unwrap();
    let unrecorded = home.root().join("models/unrecorded");
    std::fs::create_dir_all(&unrecorded).unwrap();
    let busy_package = root.path().join("lib/llm/busy");
    let busy = home.model_data_dir(&busy_package, None);
    std::fs::create_dir_all(&busy).unwrap();
    let lock = prepare_lock(&busy);
    let _held = lock.try_lock().unwrap();
    // A model of another library is not this library's to judge.
    let elsewhere_package = root.path().join("other-lib/llm/m");
    let elsewhere = home.model_data_dir(&elsewhere_package, None);
    record_model_source(
        &elsewhere,
        &elsewhere_package,
        Some(&model("llm/m")),
        None,
        None,
        None,
    )
    .unwrap();

    // While the library is not there (an unmounted drive), nothing goes.
    assert_eq!(
        prune_model_data(&home, &library).unwrap(),
        Vec::<PathBuf>::new()
    );
    assert!(gone.is_dir());

    std::fs::write(library.join("models.db"), b"").unwrap();
    let mut removed = prune_model_data(&home, &library).unwrap();
    removed.sort();
    let mut expected = vec![gone.clone(), unrecorded.clone()];
    expected.sort();
    assert_eq!(removed, expected);
    assert!(kept.is_dir() && kept_on_gpu1.is_dir() && busy.is_dir() && elsewhere.is_dir());
    // A library the model was moved from, mounted at its old place, says
    // its model is gone there.
    std::fs::create_dir_all(root.path().join("other-lib")).unwrap();
    std::fs::write(root.path().join("other-lib/models.db"), b"").unwrap();
    assert_eq!(
        prune_model_data(&home, &library).unwrap(),
        vec![elsewhere.clone()]
    );
}

/// A library model of the library whose id is `LIBRARY_ID`.
fn model(model_id: &str) -> LibraryModel {
    LibraryModel {
        model_id: model_id.into(),
        library_id: Some(LIBRARY_ID.into()),
    }
}

const LIBRARY_ID: &str = "6f1c2a4e-8d3b-4f7a-9c2e-1b5d7e9f0a13";

#[test]
fn prepared_folders_of_a_moved_library_are_removed_once_it_holds_the_model() {
    let root = tempfile::tempdir().unwrap();
    let home = StrataHome::new(root.path().join("strata"));
    let library = root.path().join("new-lib");
    std::fs::create_dir_all(&library).unwrap();
    std::fs::write(library.join("models.db"), b"").unwrap();
    // The old place is gone, so no library there says the model is gone.
    let old_package = root.path().join("old-lib/llm/m");
    let old = home.model_data_dir(&old_package, None);
    record_model_source(&old, &old_package, Some(&model("llm/m")), None, None, None).unwrap();
    let other_package = root.path().join("old-lib/llm/other");
    let other = home.model_data_dir(&other_package, None);
    record_model_source(
        &other,
        &other_package,
        Some(&model("llm/other")),
        None,
        None,
        None,
    )
    .unwrap();
    // A model of the same id in another library, whose drive is away.
    let away_package = root.path().join("away-lib/llm/m");
    let away = home.model_data_dir(&away_package, None);
    let away_model = LibraryModel {
        model_id: "llm/m".into(),
        library_id: Some("0b7e5d3c-2a1f-4e6d-8c9b-7a5f3e1d2c40".into()),
    };
    record_model_source(&away, &away_package, Some(&away_model), None, None, None).unwrap();
    std::fs::create_dir_all(library.join("llm/m")).unwrap();
    // A library without an id cannot tell it was moved: nothing goes.
    assert_eq!(
        prune_model_data(&home, &library).unwrap(),
        Vec::<PathBuf>::new()
    );

    std::fs::write(
        library.join(".pumas-library-id.json"),
        format!(r#"{{"schema_version":1,"library_id":"{LIBRARY_ID}"}}"#),
    )
    .unwrap();
    assert_eq!(
        prune_model_data(&home, &library).unwrap(),
        vec![old.clone()]
    );
    // A model this library does not hold, or a model of another library,
    // may be on a drive that is away.
    assert!(other.is_dir() && away.is_dir());
}

#[test]
fn pruning_leaves_the_lock_of_a_model_that_is_there_alone() {
    let root = tempfile::tempdir().unwrap();
    let home = StrataHome::new(root.path().join("strata"));
    let library = root.path().join("lib");
    let package = library.join("llm/m");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(library.join("models.db"), b"").unwrap();
    let data_dir = home.model_data_dir(&package, None);
    record_model_source(&data_dir, &package, Some(&model("llm/m")), None, None, None).unwrap();
    let lock = prepare_lock(&data_dir);
    let pruning = std::thread::scope(|scope| {
        let pruning = scope.spawn(|| prune_model_data(&home, &library).unwrap());
        // A serve that starts meanwhile is never refused by the prune.
        while !pruning.is_finished() {
            assert!(lock.try_lock().is_ok());
        }
        pruning.join().unwrap()
    });
    assert!(pruning.is_empty() && data_dir.is_dir());
}

#[test]
fn a_declared_first_shard_that_is_not_gguf_is_read_in_its_folder() {
    let root = tempfile::tempdir().unwrap();
    let file = root.path().join("model.strata");
    std::fs::write(&file, b"build").unwrap();
    assert_eq!(scan_folder(&file), root.path());
}

#[test]
fn the_scan_reads_the_folder_of_the_models_first_shard() {
    let package = Path::new("/lib/llm/q");
    let primary = Path::new("/lib/llm/q/UD-Q4_K_M/q-00001-of-00002.gguf");
    assert_eq!(scan_folder(primary), Path::new("/lib/llm/q/UD-Q4_K_M"));
    assert_eq!(scan_folder(package), package);
    let declared = [crate::model_library::components::ResolvedComponent {
        slot: "shard1".into(),
        path: "/lib/llm/q/other/a.gguf".into(),
        bytes: 1,
    }];
    // The scan is given the file, so it keeps only the builds that file
    // belongs to; a primary file that is not GGUF leaves the package.
    assert_eq!(
        scan_target(&declared, Some(primary), package),
        declared[0].path
    );
    assert_eq!(scan_target(&[], Some(primary), package), primary);
    assert_eq!(
        scan_target(
            &[],
            Some(Path::new("/lib/llm/q/model.safetensors")),
            package
        ),
        package
    );
}

#[test]
fn a_preparation_is_reused_only_while_its_inputs_are_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("UD-Q4_K_M");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("q-00001-of-00002.gguf"), b"one").unwrap();
    let version = Path::new("/versions/v0.2.31");
    let inputs = || source_inputs(&folder, &[]).unwrap();
    let first = inputs();
    assert_eq!(first, inputs());
    std::fs::write(folder.join("metadata.json"), b"{}").unwrap();
    assert_eq!(first, inputs(), "the library's own files do not count");
    // A copy, or another modification time, is the same file.
    let shard = folder.join("q-00001-of-00002.gguf");
    std::fs::File::options()
        .write(true)
        .open(&shard)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1))
        .unwrap();
    assert_eq!(first, inputs(), "only the modification time changed");
    std::fs::write(&shard, b"two").unwrap();
    assert_ne!(first, inputs(), "rewritten content of the same size");
    std::fs::write(&shard, b"one").unwrap();
    // A declared vision projector names a file the server reads as it is:
    // setup's arguments name it, the model files do not change.
    let projector = crate::model_library::components::ResolvedComponent {
        slot: "mmproj".into(),
        path: root.path().join("other-model.gguf"),
        bytes: 1,
    };
    std::fs::write(&projector.path, b"pictures").unwrap();
    assert_eq!(first, source_inputs(&folder, &[projector]).unwrap());
    std::fs::write(folder.join("mmproj-BF16.gguf"), b"pictures").unwrap();
    assert_ne!(first, inputs(), "a model file added to the folder");
    let second = inputs();
    std::fs::create_dir_all(folder.join("Q8_0")).unwrap();
    std::fs::write(folder.join("Q8_0/q.strata"), b"build").unwrap();
    assert_eq!(
        second,
        inputs(),
        "a subfolder the scan does not read while the folder has model files"
    );
    let outer = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(outer.path().join("Q8_0")).unwrap();
    std::fs::write(outer.path().join("Q8_0/q.gguf"), b"build").unwrap();
    let parent = || source_inputs(outer.path(), &[]).unwrap();
    let before = parent();
    std::fs::write(outer.path().join("Q8_0/q.gguf"), b"other").unwrap();
    assert_ne!(
        before,
        parent(),
        "below a folder with no model files of its own, the scan reads its subfolders"
    );
    // The plan: the version, its install record and the context asked for.
    let installed = br#"{"engines": ["q4_lite 0.1.79"]}"#;
    let plan = plan_inputs(version, installed, None);
    assert_eq!(plan, plan_inputs(version, installed, None));
    assert_ne!(
        plan,
        plan_inputs(Path::new("/versions/v0.2.32"), installed, None)
    );
    assert_ne!(
        plan,
        plan_inputs(version, br#"{"engines": ["q4_lite 0.1.80"]}"#, None),
        "the same tag installed with other engines"
    );
    assert_ne!(plan, plan_inputs(version, installed, Some(32768)));
}

#[cfg(unix)]
#[test]
fn a_file_name_that_is_not_utf8_does_not_stop_the_input_check() {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("q.gguf"), b"one").unwrap();
    let stray = root
        .path()
        .join(std::ffi::OsStr::from_bytes(b"stray-\xff.gguf"));
    match std::fs::write(&stray, b"two") {
        Ok(()) => {}
        // A filesystem that requires UTF-8 names (APFS on macOS) refuses
        // this one with EILSEQ, so no such entry can reach the check there.
        Err(error) if error.raw_os_error() == Some(libc::EILSEQ) => return,
        Err(error) => panic!("creating {}: {error}", stray.display()),
    }
    assert!(source_inputs(root.path(), &[]).is_ok());
}

#[test]
fn the_launch_runs_on_the_profiles_own_gpu() {
    use crate::models::{RuntimeDeviceMode, RuntimeDeviceSettings};
    let profile = |mode, device_id: Option<&str>| RuntimeDeviceSettings {
        mode,
        device_id: device_id.map(str::to_owned),
        gpu_layers: None,
        tensor_split: None,
        cpu_moe_layers: None,
        fit_target_mib: None,
        fit_min_context: None,
        ubatch_size: None,
    };
    let pinned = profile(RuntimeDeviceMode::SpecificDevice, Some("1"));
    assert_eq!(launch_device(&pinned), Some("1".into()));
    // Auto leaves the GPU to the runtime, as the profile's environment does.
    let auto = profile(RuntimeDeviceMode::Auto, Some("1"));
    assert_eq!(launch_device(&auto), None);
    assert!(device_environment(None).is_empty());
    let shown: BTreeMap<_, _> = device_environment(Some("1")).into_iter().collect();
    assert_eq!(shown["CUDA_VISIBLE_DEVICES"], "1");
    assert_eq!(shown["CUDA_DEVICE_ORDER"], "PCI_BUS_ID");
}

#[test]
fn a_preparation_is_reused_only_while_its_prepared_files_are_there() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path();
    std::fs::create_dir_all(data.join("packs/q")).unwrap();
    std::fs::create_dir_all(data.join("conversation-spill")).unwrap();
    std::fs::write(data.join("packs/q/dense.bin"), b"dense").unwrap();
    std::fs::write(data.join("conversation-spill/1.bin"), b"spill").unwrap();
    std::fs::write(data.join(PREPARE_LOG_FILE), b"log").unwrap();
    let files = prepared_files(data).unwrap();
    assert_eq!(files, [(Path::new("packs").join("q").join("dense.bin"), 5)]);
    assert!(prepared_files_intact(data, &files));
    std::fs::write(data.join("conversation-spill/2.bin"), b"more").unwrap();
    assert!(
        prepared_files_intact(data, &files),
        "the server's own files"
    );
    std::fs::write(data.join("packs/q/dense.bin"), b"cut").unwrap();
    assert!(!prepared_files_intact(data, &files), "a damaged file");
    std::fs::remove_file(data.join("packs/q/dense.bin")).unwrap();
    assert!(!prepared_files_intact(data, &files), "a missing file");
    assert!(
        prepared_files_intact(data, &[]),
        "a build whose setup prepares no files"
    );
}

#[test]
fn a_declared_first_shard_must_be_the_one_the_scan_chose() {
    let chosen = ScanUse {
        family: "qwen4-35b-a3b".into(),
        model: "Q8_0".into(),
        gguf_dir: "/m".into(),
        files: BTreeMap::from([("shard1".to_string(), PathBuf::from("/m/Q8_0.gguf"))]),
    };
    let component = |slot: &str, path: &str| crate::model_library::components::ResolvedComponent {
        slot: slot.into(),
        path: path.into(),
        bytes: 1,
    };
    let first = Some(Path::new("/m/Q8_0.gguf"));
    // A single-file build of another quantization in the same folder.
    let refusal = check_declared_build(
        &chosen,
        first,
        None,
        &[component("shard1", "/m/Q4_K_M.gguf")],
    )
    .unwrap_err();
    assert!(
        refusal.contains("declare /m/Q8_0.gguf as shard1"),
        "{refusal}"
    );
    // Declaring its second shard too does not change the build setup names.
    assert!(check_declared_build(
        &chosen,
        first,
        None,
        &[
            component("shard1", "/m/Q4_K_M.gguf"),
            component("shard2", "/m/Q4_K_M-2.gguf")
        ]
    )
    .is_err());
    assert!(
        check_declared_build(&chosen, first, None, &[component("shard1", "/m/Q8_0.gguf")]).is_ok()
    );
    assert!(check_declared_build(
        &chosen,
        first,
        None,
        &[component("mmproj", "/p/mmproj.gguf")]
    )
    .is_ok());
    assert!(check_declared_build(&chosen, first, None, &[]).is_ok());
}

#[test]
fn a_build_missing_a_declared_file_is_completed_by_the_declaration() {
    // Strata's report for a Qwen4 GGUF build whose second shard is kept in
    // another package: the build cannot start from the folder alone.
    let report: ScanReport = serde_json::from_value(serde_json::json!({
        "use": null,
        "builds": [{
            "family": "qwen4-35b-a3b", "model": "UD-Q4_K_M", "title": "Qwen4-35B-A3B UD-Q4_K_M",
            "can_start": false,
            "files": [{"role": "shard1", "path": "/m/q-00001-of-00002.gguf"}],
            "missing": [
                {"name": "q-00002-of-00002.gguf", "role": "shard2", "optional": false},
                {"name": "mmproj.gguf", "role": "mmproj", "optional": true}
            ]
        }]
    }))
    .unwrap();
    let refusal = report
        .clone()
        .completed_by(&[], Path::new("/m"))
        .refusal(Path::new("/m"));
    assert!(
        refusal.contains("is missing q-00002-of-00002.gguf"),
        "{refusal}"
    );
    let completed = report.completed_by(&["shard2"], Path::new("/m"));
    let chosen = completed.chosen.clone().unwrap();
    assert_eq!(chosen.model, "UD-Q4_K_M");
    assert_eq!(chosen.gguf_dir, Path::new("/m"));
    assert_eq!(
        completed.first_shard(),
        Some(PathBuf::from("/m/q-00001-of-00002.gguf"))
    );
    let declared = [crate::model_library::components::ResolvedComponent {
        slot: "shard2".into(),
        path: "/shared/q-00002-of-00002.gguf".into(),
        bytes: 1,
    }];
    let files = model_files(&chosen.files, &declared);
    let args = setup_args(&chosen, &files, Path::new("/data"), None, &[], None);
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--gguf-file", "shard2=/shared/q-00002-of-00002.gguf"]));
}

#[test]
fn a_set_strata_recognizes_but_cannot_start_is_named_in_the_refusal() {
    let report: ScanReport = serde_json::from_value(serde_json::json!({
        "use": null,
        "builds": [{"family": "", "model": "q", "title": "q-00001-of-00002", "can_start": false,
                    "custom": true, "files": [], "missing": []}]
    }))
    .unwrap();
    let refusal = report.refusal(Path::new("/m"));
    assert!(
        refusal.contains("q-00001-of-00002 is a set of files"),
        "{refusal}"
    );
}

#[test]
fn builds_setup_cannot_prepare_are_refused_with_the_reason() {
    let report = |family: &str, shard: &str| -> ScanReport {
        serde_json::from_value(serde_json::json!({
            "use": {"family": family, "model": "Q4", "gguf_dir": "/m",
                    "files": {"shard1": shard}},
            "builds": [{"family": family, "model": "Q4", "can_start": true,
                        "files": [{"role": "shard1", "path": shard}]}]
        }))
        .unwrap()
    };
    let plan = |report| {
        setup_plan(
            report,
            &[],
            Path::new("/m"),
            Path::new("/m"),
            Path::new("/d"),
            None,
            &[],
            "m",
        )
    };
    // A generic split set is named by its repository: setup has no family.
    let refusal = plan(report("org/flash-next", "/m/a-1.gguf")).err().unwrap();
    assert!(refusal.contains("has no model family"), "{refusal}");
    // Strata's own format is not a library artifact format.
    let refusal = plan(report("qwen4-35b-a3b", "/m/Q4/model.strata"))
        .err()
        .unwrap();
    assert!(refusal.contains("`.strata` format"), "{refusal}");
    let planned = plan(report("qwen4-35b-a3b", "/m/a-1.gguf")).unwrap();
    assert_eq!(planned.shard1, PathBuf::from("/m/a-1.gguf"));
    assert!(planned
        .args
        .windows(2)
        .any(|pair| pair == ["--gguf-file", "shard1=/m/a-1.gguf"]));
}

#[test]
fn a_picked_file_serves_the_build_that_holds_it() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    for name in [
        "ft-Q4.gguf",
        "ft-Q8-00001-of-00002.gguf",
        "ft-Q8-00002-of-00002.gguf",
    ] {
        std::fs::write(dir.join(name), b"x").unwrap();
    }
    let path = |name: &str| dir.join(name).to_string_lossy().into_owned();
    // An unpinned fine-tune in two quantizations: Strata plans its custom
    // build from the folder's first file and lists every model file, and
    // its `use` is that first build.
    let report = || -> ScanReport {
        serde_json::from_value(serde_json::json!({
            "folder": dir,
            "use": {"family": "qwen4-35b-a3b", "model": "Q4_K_M", "gguf_dir": dir,
                    "files": {"model": path("ft-Q4.gguf")}},
            "builds": [{"family": "qwen4-35b-a3b", "model": "Q4_K_M", "can_start": true,
                        "custom": true,
                        "files": [{"role": "model", "path": path("ft-Q4.gguf")},
                                  {"role": "model", "path": path("ft-Q8-00001-of-00002.gguf")},
                                  {"role": "model", "path": path("ft-Q8-00002-of-00002.gguf")}]}],
            "files": [{"path": path("ft-Q8-00001-of-00002.gguf"), "split": {"no": null, "count": 2}}]
        }))
        .unwrap()
    };
    let target = dir.join("ft-Q8-00002-of-00002.gguf");
    let planned = setup_plan(
        report(),
        &[],
        &target,
        dir,
        Path::new("/d"),
        None,
        &[],
        "llm/ft",
    )
    .unwrap();
    // The picked file's own set, named by its first shard, as setup takes it.
    assert_eq!(planned.shard1, dir.join("ft-Q8-00001-of-00002.gguf"));
    assert!(planned
        .args
        .windows(2)
        .any(|pair| pair == ["--gguf-dir".to_string(), path("ft-Q8-00001-of-00002.gguf")]));
    assert_eq!(
        own_first_shard(&dir.join("ft-Q4.gguf")),
        dir.join("ft-Q4.gguf")
    );
    // A name with characters of several bytes is read as it is.
    let wide = dir.join("a-1234\u{e9}12345678.gguf");
    assert_eq!(own_first_shard(&wide), wide);
    // A file no build holds is refused with the reason.
    let refusal = setup_plan(
        report(),
        &[],
        &dir.join("other.gguf"),
        dir,
        Path::new("/d"),
        None,
        &[],
        "llm/ft",
    )
    .err()
    .unwrap();
    assert!(
        refusal.contains("no build it can start that holds"),
        "{refusal}"
    );
}

/// A stand-in for an installed Strata. Its launcher's `scan` reports the
/// folder's `m.gguf`. Its Python running `setup.py --setup` prepares a pack
/// from the model file, keeping a pack whose finish marker exists without
/// checking its files, as Strata's setup does, writes the finish mark of the
/// model file in the version's `marks/`, as Strata's setup does for files of
/// the user's own, and writes the run configuration, naming the GPU it was
/// told or else 0, where Strata would, in `STRATA_INSTALL_DIR`. Each step is
/// counted in `calls`, with the GPU it was told and the GPU it could see,
/// and the context; the settings file each setup used is appended to
/// `settings`.
#[cfg(unix)]
fn fake_strata(version: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = r#"#!/bin/sh
case "$0" in
  */bin/strata) here="${0%/bin/strata}" ;;
  *) here="${0%/python/bin/python3}" ;;
esac
if [ "$1" = "scan" ]; then
  echo "scan seen=${CUDA_VISIBLE_DEVICES:-all} given=${2##*/}" >> "$here/calls"
  case "$2" in *.gguf) dir="${2%/*}" ;; *) dir="$2" ;; esac
  if [ ! -f "$dir/m.gguf" ]; then
    printf '{"schema_version": 1, "ok": true, "use": null, "builds": [], "files": [], "problems": ["no model files here"], "choices": []}'
    exit 0
  fi
  printf '{"schema_version": 1, "ok": true, "use": {"family": "f", "model": "Q4", "gguf_dir": "%s", "files": {"shard1": "%s/m.gguf"}}, "builds": [{"family": "f", "model": "Q4", "title": "f Q4", "can_start": true, "files": [{"role": "shard1", "name": "m.gguf", "path": "%s/m.gguf"}], "missing": []}], "files": [{"name": "m.gguf", "path": "%s/m.gguf", "role": "model", "split": null}], "problems": [], "choices": []}' "$dir" "$dir" "$dir" "$dir"
  exit 0
fi
if [ "$1" != "$here/setup.py" ] || [ "$2" != "--setup" ] || [ "$STRATA_CONTROL_INSTALL" != "1" ] \
   || [ "$STRATA_NEED_ENGINE" != "1" ] || [ "$PYTHONPATH" != "$here" ]; then
  echo "not run as Strata's runner runs setup: $*" >&2; exit 2
fi
ctx=none
gpu=none
while [ "$#" -gt 0 ]; do
  case "$1" in
    --data-dir) data="$2" ;;
    --gguf-dir) gguf="$2" ;;
    --context) ctx="$2" ;;
    --gpu) gpu="$2" ;;
  esac
  shift
done
echo "install gpu=$gpu seen=${CUDA_VISIBLE_DEVICES:-all} $ctx" >> "$here/calls"
echo "$STRATA_SETTINGS_FILE" >> "$here/settings"
if [ -f "$here/fail" ]; then
  echo "starting setup" >&2; echo "boom: no engine for this model" >&2
  printf '{"schema_version": 1, "event": "error", "message": "no engine for this model", "hint": null, "exit_code": 1}\n'
  exit 1
fi
if [ -f "$here/slow" ]; then echo $$ > "$here/setup.pid"; sleep 30; fi
mkdir -p "$data/packs/f" "$here/marks"
if [ ! -f "$data/packs/f/native_experts.txt" ]; then
  cp "$gguf/m.gguf" "$data/packs/f/dense.bin"
  echo experts > "$data/packs/f/native_experts.txt"
fi
echo done > "$here/marks/m.done"
[ "$gpu" = none ] && planned=0 || planned="$gpu"
printf '{"gpu": %s, "args": ["--model", "%s/packs/f"]}' "$planned" "$data" > "$STRATA_INSTALL_DIR/strata-f-q4.json"
printf '{"event": "step", "n": 1}\n{"event": "done", "exit_code": 0, "run_config": "%s/strata-f-q4.json"}\n' "$STRATA_INSTALL_DIR"
"#;
    for program in [LAUNCHER, PYTHON] {
        let path = version.join(program);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(version.join(SETUP_ENTRY), b"").unwrap();
    std::fs::write(version.join(RECORD), br#"{"engines": []}"#).unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn a_model_is_prepared_once_in_its_own_folder_and_again_when_its_files_change() {
    let root = tempfile::tempdir().unwrap();
    let version = root.path().join("versions/v0.2.31");
    fake_strata(&version);
    let library = root.path().join("lib");
    let package = library.join("llm/m");
    std::fs::create_dir_all(&package).unwrap();
    std::fs::write(package.join("m.gguf"), b"weights").unwrap();
    let home = StrataHome::new(root.path().join("cache/strata"));
    let source = || ModelSource {
        library_root: library.clone(),
        model_id: "llm/m".into(),
        primary_file: Some(package.join("m.gguf")),
        components: None,
        payload_roots: Vec::new(),
    };
    let lines = |name: &str| {
        std::fs::read_to_string(version.join(name))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };
    let calls = || lines("calls");
    let plan = |device, context| Plan { device, context };
    let prepare = |plan, mode| prepare_model(&version, source(), &home, plan, mode);
    let record = std::sync::Arc::new(PreparationRecord::hold(&version).unwrap());
    let preparing = || Preparation::Prepare(record.clone());
    let gpu1 = plan(Some("1"), None);

    // Pumas adds no visibility variable to the scan and setup: they see what
    // the test process has. The scan is given the library's primary file.
    let seen = std::env::var("CUDA_VISIBLE_DEVICES").unwrap_or_else(|_| "all".into());
    let scanned = format!("scan seen={seen} given=m.gguf");
    let prepared = prepare(gpu1, preparing()).await.unwrap();
    assert_eq!(prepared.shard1, package.join("m.gguf"));
    let data = home.model_data_dir(&package, Some("1"));
    assert_eq!(prepared.data_dir, data);
    let pack = data.join("packs/f/dense.bin");
    assert_eq!(
        prepared.run_config["args"][1],
        data.join("packs/f").to_string_lossy().as_ref()
    );
    assert_eq!(
        calls(),
        [scanned.clone(), format!("install gpu=1 seen={seen} none")],
        "setup is told the GPU, as Strata's runner tells it"
    );
    assert_eq!(prepared.run_config["gpu"], 1);
    // Of the preparation, only setup's finish marks and Pumas's record are
    // written into the version's folder, and Strata's settings are the
    // model's own.
    let written = || {
        let mut names: Vec<_> = std::fs::read_dir(&version)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| !name.starts_with("pumas-preparation-"))
            .collect();
        names.sort();
        names
    };
    assert_eq!(
        written(),
        [
            "STRATA.json",
            "bin",
            "calls",
            "marks",
            "python",
            "settings",
            "setup.py"
        ]
    );
    assert!(record.path().is_file());
    // The serve keeps the model's lock for its launch, which reuses the
    // folder without waiting for it.
    assert!(prepared.reservation.is_some());
    let reservation = prepared.reservation.as_ref().unwrap();
    let launch = reservation
        .scope(prepare(gpu1, Preparation::ReuseOnly))
        .await
        .unwrap();
    assert!(launch.reservation.is_none());
    // Any other launch of the folder finds its lock held.
    let refusal = prepare(gpu1, Preparation::ReuseOnly)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("another serve is preparing it now"),
        "{refusal}"
    );
    drop(prepared);
    assert!(data.join(INSTALL_DIR).join("strata-f-q4.json").is_file());
    assert!(Path::new(&lines("settings")[0]).starts_with(&data));

    // Unchanged: reused, without running Strata, also under the lease.
    prepare(gpu1, preparing()).await.unwrap();
    prepare(gpu1, Preparation::ReuseOnly).await.unwrap();
    assert_eq!(calls().len(), 2);
    // A file of the library's own does not count.
    std::fs::write(package.join("metadata.json"), b"{}").unwrap();
    prepare(gpu1, preparing()).await.unwrap();
    assert_eq!(calls().len(), 2);
    // A launch under the lease never waits: while the lock is held by
    // anything but a serve's hold for its launch, it is refused.
    let data_lock = prepare_lock(&data);
    let held = data_lock.clone().lock_owned().await;
    let refusal = prepare(gpu1, Preparation::ReuseOnly)
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("another serve is preparing it now"),
        "{refusal}"
    );
    drop(held);

    // Another context: setup plans again in place, keeping its pack.
    let longer = plan(Some("1"), Some(32768));
    prepare(longer, preparing()).await.unwrap();
    assert_eq!(
        calls()[2..],
        [scanned.clone(), format!("install gpu=1 seen={seen} 32768")]
    );
    assert_eq!(std::fs::read(&pack).unwrap(), b"weights");
    // Under the lease, a plan that was not prepared is refused, not prepared.
    let refusal = prepare(gpu1, Preparation::ReuseOnly)
        .await
        .unwrap_err()
        .to_string();
    assert!(refusal.contains("serve it to prepare it"), "{refusal}");
    assert_eq!(calls().len(), 4);

    // Changed model files: what was derived from the old ones is removed.
    std::fs::write(package.join("m.gguf"), b"new weights").unwrap();
    prepare(longer, preparing()).await.unwrap();
    assert_eq!(calls().len(), 6);
    assert_eq!(std::fs::read(&pack).unwrap(), b"new weights");
    // A damaged prepared file, which setup would keep since its pack's
    // marker is there: refused under the lease, prepared again from an
    // empty folder otherwise.
    std::fs::write(&pack, b"cut").unwrap();
    let refusal = prepare(longer, Preparation::ReuseOnly)
        .await
        .unwrap_err()
        .to_string();
    assert!(refusal.contains("missing or damaged"), "{refusal}");
    prepare(longer, preparing()).await.unwrap();
    assert_eq!(calls().len(), 8);
    assert_eq!(std::fs::read(&pack).unwrap(), b"new weights");
    // Another GPU has a folder, a plan and Strata settings of its own; with
    // none named, setup picks one and the plan says which.
    let other = prepare(plan(None, None), preparing()).await.unwrap();
    assert_eq!(
        calls()[8..],
        [
            scanned.clone(),
            format!("install gpu=none seen={seen} none")
        ]
    );
    assert_ne!(other.data_dir, data);
    assert!(Path::new(&lines("settings")[4]).starts_with(&other.data_dir));

    // A failed setup is refused with the last line Strata logged, and is
    // not reused afterwards, with the model files unchanged.
    std::fs::remove_file(&pack).unwrap();
    std::fs::write(version.join("fail"), b"").unwrap();
    let refusal = prepare(longer, preparing()).await.unwrap_err().to_string();
    assert!(
        refusal.contains("boom: no engine for this model"),
        "{refusal}"
    );
    std::fs::remove_file(version.join("fail")).unwrap();
    assert!(prepare(longer, Preparation::ReuseOnly).await.is_err());
    prepare(longer, preparing()).await.unwrap();
    assert_eq!(calls().len(), 14);

    // Two serves of one model at once: one prepares, the other is refused
    // with the reason rather than left waiting through that load.
    std::fs::write(package.join("m.gguf"), b"newer weights").unwrap();
    let (first, second) = tokio::join!(prepare(longer, preparing()), prepare(longer, preparing()));
    let (served, refused) = match (first, second) {
        (Ok(served), Err(refused)) | (Err(refused), Ok(served)) => (served, refused),
        (first, second) => panic!("one serve prepares: {:?} {:?}", first.err(), second.err()),
    };
    assert!(served.reservation.is_some());
    assert!(
        refused
            .to_string()
            .contains("is preparing or loading it now"),
        "{refused}"
    );
    drop(served);
    assert_eq!(calls().len(), 16, "prepared once");

    // A cancelled preparation stops setup before the model's lock is free.
    std::fs::write(package.join("m.gguf"), b"slow weights").unwrap();
    std::fs::write(version.join("slow"), b"").unwrap();
    let task = tokio::spawn({
        let (version, home, source, record) =
            (version.clone(), home.clone(), source(), record.clone());
        async move {
            prepare_model(
                &version,
                source,
                &home,
                longer,
                Preparation::Prepare(record),
            )
            .await
            .map(|_| ())
        }
    });
    let setup_pid = version.join("setup.pid");
    // The shell makes the file a moment before it writes the number.
    let mut started = None;
    for _ in 0..600 {
        started = std::fs::read_to_string(&setup_pid)
            .ok()
            .and_then(|pid| pid.trim().parse::<u32>().ok());
        if started.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let pid = started.expect("setup started");
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    let lock = prepare_lock(&data);
    let held = tokio::time::timeout(std::time::Duration::from_secs(30), lock.lock_owned())
        .await
        .expect("the lock is released once setup has stopped");
    assert!(
        !crate::platform::is_process_alive(pid),
        "setup outlived its launch"
    );
    drop(held);
    std::fs::remove_file(version.join("slow")).unwrap();

    // A plan for another card than the one asked for is refused.
    std::fs::write(version.join(RECORD), br#"{"engines": ["changed"]}"#).unwrap();
    let script = std::fs::read_to_string(version.join(PYTHON)).unwrap();
    std::fs::write(
        version.join(PYTHON),
        script.replace(r#"planned="$gpu""#, "planned=0"),
    )
    .unwrap();
    let refusal = prepare(gpu1, preparing()).await.unwrap_err().to_string();
    assert!(refusal.contains("planned for GPU 0"), "{refusal}");

    // Model files that are away (a library drive that is not there): the
    // scan finds no build, and the preparation is refused with its prepared
    // files kept.
    assert!(pack.is_file());
    std::fs::rename(package.join("m.gguf"), package.join("m.away")).unwrap();
    let refusal = prepare(gpu1, preparing()).await.unwrap_err().to_string();
    assert!(refusal.contains("no model files here"), "{refusal}");
    assert!(
        pack.is_file(),
        "nothing prepared is removed before the scan"
    );
    let kept: ScanReport =
        serde_json::from_slice(&std::fs::read(data.join(SCAN_OUTPUT_FILE)).unwrap()).unwrap();
    assert!(
        kept.chosen.is_some(),
        "the last good scan is kept for reuse"
    );
    std::fs::rename(package.join("m.away"), package.join("m.gguf")).unwrap();

    // The record keeps the version from being removed until it is dropped.
    let pid_file = record.path().to_path_buf();
    assert!(matches!(
        crate::platform::process_identity::read_record(&pid_file),
        Ok(Some(
            crate::platform::process_identity::PidRecord::Verified(_)
        ))
    ));
    drop(record);
    assert!(!pid_file.exists());
}

#[cfg(unix)]
#[test]
fn a_path_strata_cannot_take_as_text_is_refused() {
    use std::os::unix::ffi::OsStrExt;
    let path = Path::new(std::ffi::OsStr::from_bytes(b"/lib/llm/\xff"));
    let refusal = argument_path(path).unwrap_err().to_string();
    assert!(refusal.contains("not valid UTF-8"), "{refusal}");
    assert_eq!(argument_path(Path::new("/lib/a")).unwrap(), "/lib/a");
}

#[test]
fn the_stop_reason_reads_only_the_end_of_a_long_log() {
    let runtime = tempfile::tempdir().unwrap();
    let mut log = "x".repeat(64 * 1024);
    log.push_str("\nengine: out of memory\n\n");
    std::fs::write(runtime.path().join(SERVER_LOG_FILE), log).unwrap();
    assert_eq!(
        stop_reason(runtime.path()).as_deref(),
        Some("engine: out of memory")
    );
}

// ------------------------------------------------- every platform's packages

/// A package as Strata v0.2.38's feeds publish it, with its exact asset name
/// (`<component>-<version>-<platform>-<backend>[-<variant>].tar.gz`).
fn published(
    platform: &str,
    backend: &str,
    variant: &str,
    shape: Option<&str>,
    version: &str,
    archs: &[&str],
    driver: Option<&str>,
) -> serde_json::Value {
    let name = match shape {
        Some(shape) => format!("strata-{}", shape.replace('_', "-")),
        None => "strata-engine".into(),
    };
    let suffix = if variant.is_empty() {
        String::new()
    } else {
        format!("-{variant}")
    };
    let mut package = serde_json::json!({
        "version": version, "platform": platform, "backend": backend, "variant": variant,
        "archs": archs, "min_driver": driver.map_or_else(
            || serde_json::json!({}), |driver| serde_json::json!({"nvidia": driver})),
        "min_runtime": null, "build_id": "x", "format": "tar.gz",
        "url": format!("https://github.com/Niko1221/Strata/releases/download/v0.2.34/{name}-{version}-{platform}-{backend}{suffix}.tar.gz"),
        "size": 10, "sha256": "a".repeat(64), "manifest_sha256": "b".repeat(64),
        "installed_bytes": 20, "notes": ""
    });
    if let Some(shape) = shape {
        package["shape"] = shape.into();
    }
    package
}

fn control(platform: &str, format: &str) -> serde_json::Value {
    serde_json::json!({
        "platform": platform, "format": format,
        "url": format!("strata-control-0.1.90-{platform}.{format}"),
        "size": 1, "sha256": "c".repeat(64), "installed_bytes": 1, "entry": "strata.py"
    })
}

fn release_feed(
    controls: Vec<serde_json::Value>,
    engines: Vec<serde_json::Value>,
    shapes: Vec<serde_json::Value>,
) -> Feed {
    Feed::parse(
        serde_json::json!({
            "schema_version": 1, "feed": "strata", "channel": "stable", "sequence": 164,
            "generated_at": "2026-12-20T00:00:00Z", "expires_at": null, "app": {},
            "control": {"version": "0.1.90", "packages": controls},
            "engine": {"packages": engines},
            "shape_engines": {"packages": shapes},
            "drafters": {}, "dsv41": {}
        })
        .to_string()
        .as_bytes(),
    )
    .unwrap()
}

/// `strata-feed.json` of v0.2.38, trimmed to Windows, macOS and the Linux
/// HIP builds.
fn v0_2_38_feed() -> Feed {
    let older = [
        "sm_60",
        "sm_61",
        "sm_70",
        "sm_75",
        "sm_80",
        "sm_86",
        "sm_120",
        "sm_89",
        "compute_89",
    ];
    let blackwell = ["sm_75", "sm_86", "sm_89", "sm_120", "compute_120"];
    let rdna3 = ["gfx1100", "gfx1101", "gfx1102", "gfx1151"];
    let every_amd = [
        "gfx1030", "gfx1031", "gfx1032", "gfx1100", "gfx1101", "gfx1102", "gfx1150", "gfx1151",
        "gfx1200", "gfx1201",
    ];
    let win = "windows-x86_64";
    release_feed(
        vec![
            control("linux-x86_64", "tar.gz"),
            control("macos-arm64", "tar.gz"),
            control(win, "zip"),
        ],
        vec![
            published(
                win,
                "cuda",
                "cuda12",
                None,
                "0.1.84",
                &older,
                Some("576.02"),
            ),
            published(
                win,
                "cuda",
                "cuda13",
                None,
                "0.1.84",
                &blackwell,
                Some("580.65"),
            ),
            published(win, "hip", "rdna3", None, "0.1.84", &rdna3, None),
            published(
                win,
                "hip",
                "rx9070",
                None,
                "0.1.84",
                &["gfx1200", "gfx1201"],
                None,
            ),
            published(win, "sycl", "", None, "0.1.84", &["bmg-g31"], None),
            published(
                "linux-x86_64",
                "hip",
                "halo",
                None,
                "0.1.84",
                &["gfx1151"],
                None,
            ),
            published(
                "linux-x86_64",
                "hip",
                "rx7900",
                None,
                "0.1.84",
                &["gfx1100", "gfx1101", "gfx1102"],
                None,
            ),
            published(
                "macos-arm64",
                "metal",
                "",
                None,
                "0.1.90",
                &["apple-gpu"],
                None,
            ),
        ],
        vec![
            published(
                win,
                "cuda",
                "cuda13",
                Some("hy4"),
                "0.1.83",
                &blackwell,
                Some("580.65"),
            ),
            published(
                win,
                "hip",
                "rdna3",
                Some("hy4"),
                "0.1.83",
                &["gfx1100", "gfx1101", "gfx1102", "gfx1103"],
                None,
            ),
            published(
                win,
                "hip",
                "strix",
                Some("hy4"),
                "0.1.83",
                &["gfx1151"],
                None,
            ),
            published(win, "hip", "", Some("glimmer"), "0.1.90", &every_amd, None),
            published(
                "macos-arm64",
                "metal",
                "",
                Some("hy4"),
                "0.1.83",
                &["apple-gpu"],
                None,
            ),
        ],
    )
}

fn names(selection: &Selection) -> Vec<&str> {
    selection
        .engines
        .iter()
        .map(|package| package.url.rsplit('/').next().unwrap())
        .collect()
}

#[test]
fn windows_with_an_nvidia_card_takes_the_windows_cuda_packages() {
    let host = HostFacts {
        platform: Some("windows-x86_64"),
        ..rtx_5090()
    };
    assert_eq!(feed_asset("windows-x86_64"), FEED_ASSET);
    let selection = select(&v0_2_38_feed(), &host).unwrap();
    assert_eq!(
        selection.control.url,
        "strata-control-0.1.90-windows-x86_64.zip"
    );
    assert_eq!(selection.control.format, "zip");
    assert_eq!(
        names(&selection),
        [
            "strata-engine-0.1.84-windows-x86_64-cuda-cuda13.tar.gz",
            "strata-hy4-0.1.83-windows-x86_64-cuda-cuda13.tar.gz",
        ]
    );
    // Windows's HIP glimmer engine is no CUDA engine: skipped, with why.
    assert_eq!(selection.skipped.len(), 1);
    assert!(selection.skipped[0].1[0].contains("is a hip engine; this host runs cuda"));
    // An older driver takes CUDA 12, as on Linux.
    let host = HostFacts {
        nvidia_driver: Some("577.00".into()),
        ..host
    };
    assert_eq!(
        names(&select(&v0_2_38_feed(), &host).unwrap())[0],
        "strata-engine-0.1.84-windows-x86_64-cuda-cuda12.tar.gz"
    );
}

#[test]
fn apple_silicon_takes_the_metal_packages_with_no_gpu_driver() {
    let host = HostFacts {
        platform: Some("macos-arm64"),
        cuda_archs: Vec::new(),
        nvidia_driver: None,
        amd_gfx: Vec::new(),
    };
    let selection = select(&v0_2_38_feed(), &host).unwrap();
    assert_eq!(
        selection.control.url,
        "strata-control-0.1.90-macos-arm64.tar.gz"
    );
    assert_eq!(
        names(&selection),
        [
            "strata-engine-0.1.90-macos-arm64-metal.tar.gz",
            "strata-hy4-0.1.83-macos-arm64-metal.tar.gz",
        ]
    );
}

#[test]
fn linux_arm64_reads_its_own_feed_and_takes_its_newest_packages() {
    assert_eq!(
        feed_asset("linux-aarch64"),
        "strata-feed-linux-aarch64.json"
    );
    let spark = ["sm_121", "compute_121"];
    let arm = "linux-aarch64";
    // `strata-feed-linux-aarch64.json` of v0.2.38, trimmed.
    let feed = release_feed(
        vec![control(arm, "tar.gz")],
        vec![published(
            arm,
            "cuda",
            "cuda13",
            None,
            "0.1.83",
            &spark,
            Some("580.65"),
        )],
        vec![
            published(
                arm,
                "cuda",
                "cuda13",
                Some("q4_lite"),
                "0.1.79",
                &spark,
                Some("580.65"),
            ),
            published(
                arm,
                "cuda",
                "cuda13",
                Some("q4_lite"),
                "0.1.89",
                &spark,
                Some("580.65"),
            ),
        ],
    );
    let host = HostFacts {
        platform: Some(arm),
        cuda_archs: vec!["sm_121".into()],
        nvidia_driver: Some("580.95".into()),
        amd_gfx: Vec::new(),
    };
    let selection = select(&feed, &host).unwrap();
    assert_eq!(
        selection.control.url,
        "strata-control-0.1.90-linux-aarch64.tar.gz"
    );
    assert_eq!(
        names(&selection),
        [
            "strata-engine-0.1.83-linux-aarch64-cuda-cuda13.tar.gz",
            "strata-q4-lite-0.1.89-linux-aarch64-cuda-cuda13.tar.gz",
        ]
    );
}

#[test]
fn amd_cards_are_chosen_the_build_for_their_target_but_not_offered_yet() {
    let linux = HostFacts {
        platform: Some("linux-x86_64"),
        cuda_archs: Vec::new(),
        nvidia_driver: None,
        amd_gfx: vec!["gfx1100".into()],
    };
    let refusal = select(&v0_2_38_feed(), &linux).unwrap_err();
    assert!(refusal.ends_with(HIP_PLANNED), "{refusal}");
    assert_eq!(
        names(&choose(&v0_2_38_feed(), &linux).unwrap()),
        ["strata-engine-0.1.84-linux-x86_64-hip-rx7900.tar.gz"]
    );
    // Strix Halo on Windows: the RDNA3 engine, the Strix hy4 build (the
    // RDNA3 one has no gfx1151 code) and the one HIP glimmer build.
    let halo = HostFacts {
        platform: Some("windows-x86_64"),
        amd_gfx: vec!["gfx1151".into()],
        ..linux.clone()
    };
    assert_eq!(
        names(&choose(&v0_2_38_feed(), &halo).unwrap()),
        [
            "strata-engine-0.1.84-windows-x86_64-hip-rdna3.tar.gz",
            "strata-glimmer-0.1.90-windows-x86_64-hip.tar.gz",
            "strata-hy4-0.1.83-windows-x86_64-hip-strix.tar.gz",
        ]
    );
    // A card no build has code for is refused with every reason.
    let mi50 = HostFacts {
        amd_gfx: vec!["gfx906".into()],
        ..linux
    };
    let refusal = choose(&v0_2_38_feed(), &mi50).unwrap_err();
    assert!(
        refusal.contains("has code for gfx1100, gfx1101, gfx1102; this host's GPU is gfx906"),
        "{refusal}"
    );
}

#[test]
fn each_platform_starts_control_from_its_own_launcher() {
    let parts = |relative| {
        crate::cuda_libraries::join_relative(Path::new("v"), relative)
            .components()
            .map(|part| part.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(parts(WINDOWS_LAUNCHER), ["v", "bin", "strata.cmd"]);
    assert_eq!(parts(WINDOWS_PYTHON), ["v", "python", "python.exe"]);
    assert_eq!(parts(UNIX_LAUNCHER), ["v", "bin", "strata"]);
    assert_eq!(parts(UNIX_PYTHON), ["v", "python", "bin", "python3"]);
    let (launcher, python) = if cfg!(windows) {
        (WINDOWS_LAUNCHER, WINDOWS_PYTHON)
    } else {
        (UNIX_LAUNCHER, UNIX_PYTHON)
    };
    assert_eq!((LAUNCHER, PYTHON), (launcher, python));
    assert!(REQUIRED_FILES.contains(&LAUNCHER) && REQUIRED_FILES.contains(&PYTHON));
}
