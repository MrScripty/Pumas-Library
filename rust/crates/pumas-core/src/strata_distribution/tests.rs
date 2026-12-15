use super::serving::*;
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
fn hosts_strata_cannot_run_here_are_refused_with_the_reason() {
    let mut host = rtx_5090();
    host.cuda_archs.clear();
    let refusal = select(&feed(), &host).unwrap_err();
    assert!(
        refusal.contains("NVIDIA driver reports no device"),
        "{refusal}"
    );
    let host = HostFacts {
        platform: Some("windows-x86_64"),
        ..rtx_5090()
    };
    assert!(host_refusal(&host)
        .unwrap()
        .contains("launches Strata only on Linux"));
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
        Some(16384),
    )
    .unwrap();
    assert_eq!(served["model_name"], "llm/qwen/qwen4");
    assert_eq!(served["prevent_sleep"], false);
    assert_eq!(served["log"], "/run/strata-engine.log");
    assert_eq!(served["exe"], "component:strata-q4-lite");
    assert_eq!(
        served["args"],
        serde_json::json!(["--max-context", "16384", "--native", "/m/a.gguf"])
    );
    let unchanged = serving_config(written, "m", Path::new("/l"), None).unwrap();
    assert_eq!(unchanged["args"][1], "32768");
    let mut args = vec![serde_json::Value::from("--native")];
    set_engine_option(&mut args, "--max-context", "8192");
    assert_eq!(args, ["--native", "--max-context", "8192"]);
    assert!(serving_config(serde_json::json!([]), "m", Path::new("/l"), None).is_err());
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
    let args = setup_args(&chosen, &files, Path::new("/data"));
    assert_eq!(&args[..2], ["--family", "qwen4-35b-a3b"]);
    assert!(args
        .windows(2)
        .any(|pair| pair == ["--gguf-file", "mmproj=/p/mmproj.gguf"]));
    assert!(args.windows(2).any(|pair| pair == ["--vision", "yes"]));
    assert!(args.windows(2).any(|pair| pair == ["--mtp", "off"]));
    assert!(args.windows(2).any(|pair| pair == ["--data-dir", "/data"]));
    assert!(args.contains(&"--no-start".to_string()));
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
    assert_eq!(slots, ["shard1", "shard2", "mmproj", "mtp"]);
    assert!(COMPONENT_SLOTS.iter().all(|slot| slot.option.is_none()));
}

#[test]
fn prepared_folders_of_models_that_are_gone_are_removed() {
    let root = tempfile::tempdir().unwrap();
    let home = StrataHome::new(root.path().join("strata"));
    let kept_package = root.path().join("lib/llm/kept");
    std::fs::create_dir_all(&kept_package).unwrap();
    let kept = home.model_data_dir(&kept_package, None);
    record_model_source(&kept, &kept_package, None, None).unwrap();
    let kept_on_gpu1 = home.model_data_dir(&kept_package, Some("1"));
    record_model_source(&kept_on_gpu1, &kept_package, Some("1"), None).unwrap();
    let gone_package = root.path().join("lib/llm/gone");
    let gone = home.model_data_dir(&gone_package, None);
    record_model_source(&gone, &gone_package, None, None).unwrap();
    let unrecorded = home.root().join("models/unrecorded");
    std::fs::create_dir_all(&unrecorded).unwrap();
    let busy_package = root.path().join("lib/llm/busy");
    let busy = home.model_data_dir(&busy_package, None);
    std::fs::create_dir_all(&busy).unwrap();
    let lock = prepare_lock(&busy);
    let _held = lock.try_lock().unwrap();
    let mut removed = prune_model_data(&home).unwrap();
    removed.sort();
    let mut expected = vec![gone.clone(), unrecorded.clone()];
    expected.sort();
    assert_eq!(removed, expected);
    assert!(kept.is_dir() && kept_on_gpu1.is_dir() && busy.is_dir());
}

#[test]
fn the_scan_reads_the_folder_of_the_models_first_shard() {
    let package = Path::new("/lib/llm/q");
    let primary = Path::new("/lib/llm/q/UD-Q4_K_M/q-00001-of-00002.gguf");
    assert_eq!(
        scan_folder(&[], Some(primary), package),
        Path::new("/lib/llm/q/UD-Q4_K_M")
    );
    assert_eq!(scan_folder(&[], None, package), package);
    let declared = [crate::model_library::components::ResolvedComponent {
        slot: "shard1".into(),
        path: "/lib/llm/q/other/a.gguf".into(),
        bytes: 1,
    }];
    assert_eq!(
        scan_folder(&declared, Some(primary), package),
        Path::new("/lib/llm/q/other")
    );
}

#[test]
fn a_preparation_is_reused_only_while_its_inputs_are_unchanged() {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("UD-Q4_K_M");
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::write(folder.join("q-00001-of-00002.gguf"), b"one").unwrap();
    let version = Path::new("/versions/v0.2.31");
    let inputs = |device| preparation_inputs(version, device, &folder, &[]).unwrap();
    let first = inputs(None);
    assert_eq!(first, inputs(None));
    assert_ne!(first, inputs(Some("1")), "another GPU is another plan");
    assert_ne!(
        first,
        preparation_inputs(Path::new("/versions/v0.2.32"), None, &folder, &[]).unwrap()
    );
    std::fs::write(folder.join("metadata.json"), b"{}").unwrap();
    assert_eq!(first, inputs(None), "the library's own files do not count");
    std::fs::write(folder.join("mmproj-BF16.gguf"), b"pictures").unwrap();
    assert_ne!(first, inputs(None), "a model file added to the folder");
}

#[cfg(unix)]
#[test]
fn a_file_name_that_is_not_utf8_does_not_stop_the_input_check() {
    use std::os::unix::ffi::OsStrExt;
    let root = tempfile::tempdir().unwrap();
    std::fs::write(root.path().join("q.gguf"), b"one").unwrap();
    std::fs::write(
        root.path()
            .join(std::ffi::OsStr::from_bytes(b"stray-\xff.gguf")),
        b"two",
    )
    .unwrap();
    assert!(preparation_inputs(Path::new("/v"), None, root.path(), &[]).is_ok());
}

#[test]
fn the_launch_runs_on_the_requested_gpu_else_the_profiles_own() {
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
    assert_eq!(launch_device(&pinned, None), Some("1".into()));
    assert_eq!(launch_device(&pinned, Some("0")), Some("0".into()));
    // Auto leaves the GPU to the runtime, as the profile's environment does.
    let auto = profile(RuntimeDeviceMode::Auto, Some("1"));
    assert_eq!(launch_device(&auto, None), None);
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
    // A single-file build of another quantization in the same folder.
    let refusal =
        check_declared_build(&chosen, &[component("shard1", "/m/Q4_K_M.gguf")]).unwrap_err();
    assert!(
        refusal.contains("prepares the build its scan chooses"),
        "{refusal}"
    );
    // Declaring its second shard too does not change the build setup names.
    assert!(check_declared_build(
        &chosen,
        &[
            component("shard1", "/m/Q4_K_M.gguf"),
            component("shard2", "/m/Q4_K_M-2.gguf")
        ]
    )
    .is_err());
    assert!(check_declared_build(&chosen, &[component("shard1", "/m/Q8_0.gguf")]).is_ok());
    assert!(check_declared_build(&chosen, &[component("mmproj", "/p/mmproj.gguf")]).is_ok());
    assert!(check_declared_build(&chosen, &[]).is_ok());
}

/// A stand-in for an installed Strata: its launcher's `scan` reports the
/// folder's `m.gguf`, and its Python running `setup.py --setup` prepares one
/// file and writes the run configuration where Strata would, in
/// `STRATA_INSTALL_DIR`. Each step is counted in `calls`.
#[cfg(unix)]
fn fake_strata(version: &Path) {
    use std::os::unix::fs::PermissionsExt;
    let script = r#"#!/bin/sh
case "$0" in
  */bin/strata) here="${0%/bin/strata}" ;;
  *) here="${0%/python/bin/python3}" ;;
esac
if [ "$1" = "scan" ]; then
  echo "scan ${CUDA_VISIBLE_DEVICES:-none}" >> "$here/calls"
  printf '{"use": {"family": "f", "model": "Q4", "gguf_dir": "%s", "files": {"shard1": "%s/m.gguf"}}}' "$2" "$2"
  exit 0
fi
echo "install ${CUDA_VISIBLE_DEVICES:-none}" >> "$here/calls"
if [ "$1" != "$here/setup.py" ] || [ "$2" != "--setup" ] || [ "$STRATA_CONTROL_INSTALL" != "1" ]; then
  echo "not run as Control's installer: $*" >&2; exit 2
fi
if [ -f "$here/fail" ]; then echo "starting setup" >&2; echo "boom: no engine for this model" >&2; exit 3; fi
while [ "$#" -gt 0 ]; do
  if [ "$1" = "--data-dir" ]; then data="$2"; fi
  shift
done
mkdir -p "$data/packs/f"
printf 'dense' > "$data/packs/f/dense.bin"
printf '{"args": ["--model", "%s/packs/f"]}' "$data" > "$STRATA_INSTALL_DIR/strata-f-q4.json"
printf '{"event": "step", "n": 1}\n{"event": "done", "exit_code": 0, "run_config": "%s/strata-f-q4.json"}\n' "$STRATA_INSTALL_DIR"
"#;
    for program in [LAUNCHER, PYTHON] {
        let path = version.join(program);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(version.join(SETUP_ENTRY), b"").unwrap();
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
    let calls = || {
        std::fs::read_to_string(version.join("calls"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect::<Vec<_>>()
    };

    let prepared = prepare_model(&version, source(), &home, Some("1"))
        .await
        .unwrap();
    assert_eq!(prepared.shard1, package.join("m.gguf"));
    let data = home.model_data_dir(&package, Some("1"));
    assert_eq!(
        prepared.run_config["args"][1],
        data.join("packs/f").to_string_lossy().as_ref()
    );
    assert_eq!(
        calls(),
        ["scan 1", "install 1"],
        "every step on the chosen GPU"
    );
    // Nothing of the preparation is written into the version's folder.
    let mut written: Vec<_> = std::fs::read_dir(&version)
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    written.sort();
    assert_eq!(written, ["bin", "calls", "python", "setup.py"]);
    assert!(data.join(INSTALL_DIR).join("strata-f-q4.json").is_file());

    // Unchanged: reused, without running Strata.
    prepare_model(&version, source(), &home, Some("1"))
        .await
        .unwrap();
    assert_eq!(calls().len(), 2);
    // A file of the library's own does not count.
    std::fs::write(package.join("metadata.json"), b"{}").unwrap();
    prepare_model(&version, source(), &home, Some("1"))
        .await
        .unwrap();
    assert_eq!(calls().len(), 2);
    // A prepared file gone: prepared again.
    std::fs::remove_file(data.join("packs/f/dense.bin")).unwrap();
    prepare_model(&version, source(), &home, Some("1"))
        .await
        .unwrap();
    assert_eq!(calls().len(), 4);
    // Another GPU has a folder and a plan of its own.
    prepare_model(&version, source(), &home, None)
        .await
        .unwrap();
    assert_eq!(calls()[4..], ["scan none", "install none"]);

    // A failed setup is refused with the last line Strata logged, and its
    // folder is not reused afterwards.
    std::fs::write(package.join("m-extra.gguf"), b"more").unwrap();
    std::fs::write(version.join("fail"), b"").unwrap();
    let refusal = prepare_model(&version, source(), &home, Some("1"))
        .await
        .unwrap_err()
        .to_string();
    assert!(
        refusal.contains("boom: no engine for this model"),
        "{refusal}"
    );
    std::fs::remove_file(version.join("fail")).unwrap();
    prepare_model(&version, source(), &home, Some("1"))
        .await
        .unwrap();
    assert_eq!(calls().len(), 10);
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
