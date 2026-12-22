//! The `source_build` installer against fake `git` and `go` programs that
//! record their argv and environment. No network, no real toolchain.

use super::*;
use std::os::unix::fs::PermissionsExt;

const COMMIT: &str = "5fac9d5e1e7634965a0c94bc5128f2ec8a0e24a9";

fn spec() -> GoSourceSpec {
    GoSourceSpec {
        repo: "economyofwisdom/communitytokens.org".into(),
        git_ref: "main".into(),
        package: "./cmd/ct-agent".into(),
        module_proxy: "https://proxy.golang.org".into(),
        entry: "ct-agent".into(),
    }
}

struct Fakes {
    _dir: tempfile::TempDir,
    root: PathBuf,
    tools: HostTools,
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}")).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// `go_line` is the fetched go.mod's go line; `go_version` what `go env`
/// reports.
fn fakes(go_line: &str, go_version: &str) -> Fakes {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().to_owned();
    let log = root.join("log");
    std::fs::create_dir_all(root.join("bin")).unwrap();
    let git = root.join("bin/git");
    script(
        &git,
        &format!(
            r#"echo "git $*" >> {log}
env | sort | sed 's/^/  git-env /' >> {log}
case " $* " in
  *" ls-remote "*) printf '{COMMIT}\trefs/heads/main\n' ;;
  *" init "*) for last; do :; done; mkdir -p "$last" ;;
  *" fetch "*) : ;;
  *" checkout "*) dir=$(echo "$*" | sed 's/.* -C \([^ ]*\) .*/\1/'); printf 'module x\n\ngo {go_line}\n\ntoolchain go9.9.9\n' > "$dir/go.mod" ;;
  *" rev-parse "*) echo {COMMIT} ;;
esac
"#,
            log = log.display()
        ),
    );
    let go = root.join("bin/go");
    script(
        &go,
        &format!(
            r#"echo "go $*" >> {log}
env | sort | sed 's/^/  go-env /' >> {log}
case "$1" in
  env) echo {go_version} ;;
  build) printf 'ELF-ct-agent' > "$4" ;;
esac
"#,
            log = log.display()
        ),
    );
    Fakes {
        tools: HostTools {
            git: Some(git),
            go: Some(go),
            path: "/usr/bin:/bin".into(),
        },
        root,
        _dir: dir,
    }
}

fn build(fakes: &Fakes) -> Result<SourceBuildReceipt, SourceBuildError> {
    build_and_install(
        &spec(),
        &fakes.tools,
        &fakes.root.join("installs"),
        &fakes.root.join("scratch"),
        &AtomicBool::new(false),
        |_| {},
    )
}

fn log(fakes: &Fakes) -> String {
    std::fs::read_to_string(fakes.root.join("log")).unwrap()
}

#[test]
fn a_head_is_resolved_fetched_by_commit_built_and_recorded_as_development() {
    let fakes = fakes("1.27.0", "go1.27.5");
    let receipt = build(&fakes).unwrap();
    assert_eq!(receipt.source, "development");
    assert_eq!(receipt.commit, COMMIT);
    assert_eq!(receipt.go_version, "go1.27.5");
    assert_eq!(receipt.go_mod_go.as_deref(), Some("1.27.0"));
    assert_eq!(receipt.sha256, hex_lower(&Sha256::digest(b"ELF-ct-agent")));
    assert_eq!(
        installed(&fakes.root.join("installs")).unwrap(),
        Some(receipt)
    );
    assert!(!fakes.root.join("scratch").exists(), "scratch is removed");

    let log = log(&fakes);
    assert!(log.contains(&format!(
        "fetch -q --depth=1 --no-tags --no-recurse-submodules -- https://github.com/economyofwisdom/communitytokens.org {COMMIT}"
    )));
    assert!(log.contains("protocol.allow=never"));
    for setting in [
        "go-env GOTOOLCHAIN=local",
        "go-env GOFLAGS=-mod=readonly",
        "go-env CGO_ENABLED=0",
        "go-env GOPROXY=https://proxy.golang.org\n",
        "go-env GOSUMDB=off",
        "go-env GONOPROXY=\n",
        "go-env GOPRIVATE=\n",
        "go-env GONOSUMDB=\n",
        "go-env GOINSECURE=\n",
        "git-env GIT_CONFIG_GLOBAL=/dev/null",
    ] {
        assert!(log.contains(setting), "{setting} missing from\n{log}");
    }
    for scratch in ["GOMODCACHE=", "GOCACHE=", "GOPATH=", "GOENV="] {
        let line = log
            .lines()
            .find(|line| line.contains(&format!("go-env {scratch}")))
            .unwrap();
        assert!(line.contains("/scratch/"), "{line}");
    }
    assert!(
        !log.contains("toolchain go9"),
        "the toolchain line is never read as required"
    );
}

#[test]
fn a_fresh_build_reports_every_stage_in_order_with_its_step() {
    let fakes = fakes("1.27.0", "go1.27.5");
    let mut heard = Vec::new();
    build_and_install(
        &spec(),
        &fakes.tools,
        &fakes.root.join("installs"),
        &fakes.root.join("scratch"),
        &AtomicBool::new(false),
        |stage| heard.push(stage),
    )
    .unwrap();
    assert_eq!(heard, BuildStage::ALL);
    let steps: Vec<u32> = heard.iter().map(|stage| stage.step()).collect();
    assert_eq!(steps, (1..=6).collect::<Vec<u32>>());
}

#[test]
fn an_older_go_is_refused_with_the_floor_and_never_installed() {
    let fakes = fakes("1.27.0", "go1.26.9");
    let error = build(&fakes).unwrap_err();
    assert_eq!(error.stage, BuildStage::CheckGo);
    assert!(error.reason.contains("needs Go 1.27.0"), "{}", error.reason);
    assert!(
        error.reason.contains("never installs Go"),
        "{}",
        error.reason
    );
    assert!(!log(&fakes).contains("go build"));
}

#[test]
fn a_missing_go_is_refused_before_anything_is_fetched() {
    let mut fakes = fakes("1.27.0", "go1.27.5");
    fakes.tools.go = None;
    let error = build(&fakes).unwrap_err();
    assert_eq!(error.stage, BuildStage::DetectTools);
    assert!(error.reason.contains("Go is not installed"));
    assert!(!fakes.root.join("log").exists());
}

#[test]
fn a_rebuild_of_the_same_head_reuses_the_install() {
    let fakes = fakes("1.27.0", "go1.27.5");
    let first = build(&fakes).unwrap();
    std::fs::remove_file(fakes.root.join("log")).unwrap();
    assert_eq!(build(&fakes).unwrap(), first);
    assert!(!log(&fakes).contains("git -c protocol.allow=never -c protocol.https.allow=always -c http.followRedirects=false -c transfer.fsckObjects=true -c core.hooksPath=/dev/null -C"));
}

#[test]
fn a_tampered_install_is_reported() {
    let fakes = fakes("1.27.0", "go1.27.5");
    let receipt = build(&fakes).unwrap();
    std::fs::write(&receipt.executable, b"other").unwrap();
    let error = installed(&fakes.root.join("installs")).unwrap_err();
    assert!(error.contains("not the"), "{error}");
}

#[test]
fn unsafe_manifest_values_are_refused() {
    for (field, value) in [
        ("repo", "a/b/c"),
        ("ref", "--upload-pack=x"),
        ("package", "./../x"),
        ("proxy", "https://proxy.golang.org,direct"),
        ("proxy", "http://proxy.golang.org"),
    ] {
        let mut spec = spec();
        match field {
            "repo" => spec.repo = value.into(),
            "ref" => spec.git_ref = value.into(),
            "package" => spec.package = value.into(),
            _ => spec.module_proxy = value.into(),
        }
        assert!(spec.validate().is_err(), "{field} {value} was accepted");
    }
}

#[test]
fn go_versions_compare_numerically() {
    use std::cmp::Ordering::*;
    assert_eq!(compare_versions("1.27.5", "1.27.0"), Greater);
    assert_eq!(compare_versions("1.27", "1.27.0"), Equal);
    assert_eq!(compare_versions("1.9", "1.27"), Less);
}

/// The real build of the shipped Community Tokens source. Opt-in: it needs
/// git, the host's Go on PATH and the network, so it runs only when
/// `PUMAS_REAL_SOURCE_BUILD_ROOT` names a scratch directory. It prints the
/// receipt for the evidence record.
#[test]
#[ignore = "network and host Go; set PUMAS_REAL_SOURCE_BUILD_ROOT"]
fn real_build_of_the_shipped_connector_source() {
    let Some(root) =
        std::env::var_os("PUMAS_REAL_SOURCE_BUILD_ROOT").filter(|root| !root.is_empty())
    else {
        return;
    };
    let root = std::path::PathBuf::from(root);
    let manifest: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../launcher-data/plugins/community-tokens.json"
    ))
    .unwrap();
    let source: pumas_library::plugins::manifest::ReleaseSource =
        serde_json::from_value(manifest["release"]["sources"][0].clone()).unwrap();
    let entry = manifest["release"]["entry"]["linux"].as_str().unwrap();
    let spec = GoSourceSpec::from_source(&source, entry).unwrap();
    let receipt = build_and_install(
        &spec,
        &HostTools::detect(),
        &root.join("installs"),
        &root.join("scratch"),
        &AtomicBool::new(false),
        |stage| eprintln!("stage {stage:?}"),
    )
    .unwrap_or_else(|error| panic!("{:?}: {}", error.stage, error.reason));
    println!("{}", serde_json::to_string_pretty(&receipt).unwrap());
    assert_eq!(
        installed(&root.join("installs")).unwrap().unwrap().commit,
        receipt.commit
    );
}

#[test]
fn a_read_only_module_cache_in_the_scratch_is_removed() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let scratch = dir.path().join("scratch");
    let module = scratch.join("gomodcache/example.com/m@v1");
    std::fs::create_dir_all(&module).unwrap();
    std::fs::write(module.join("go.mod"), "module m").unwrap();
    std::fs::set_permissions(&module, std::fs::Permissions::from_mode(0o555)).unwrap();
    remove_scratch(&scratch);
    assert!(!scratch.exists());
}
