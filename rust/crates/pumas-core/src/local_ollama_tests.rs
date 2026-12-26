use super::*;

fn version_folder(root: &Path, version: &str) -> PathBuf {
    let dir = root.join(VERSIONS_DIR).join(version);
    std::fs::create_dir_all(dir.join("lib")).unwrap();
    std::fs::write(dir.join("ollama"), [1u8; 100]).unwrap();
    std::fs::write(dir.join("lib/runner.so"), [2u8; 20]).unwrap();
    dir
}

fn seeded_profile() -> RuntimeProfileConfig {
    serde_json::from_value(serde_json::json!({
        "profile_id": "ollama-default",
        "provider": "ollama",
        "provider_mode": "ollama_serve",
        "management_mode": "managed",
        "name": "Ollama Default",
        "enabled": true,
        "endpoint_url": "http://127.0.0.1:11434/",
        "port": 11434,
        "device": {"mode": "auto"},
        "scheduler": {"auto_load": true}
    }))
    .unwrap()
}

#[test]
fn only_the_profile_every_install_was_given_counts_as_untouched() {
    let seed = seeded_profile();
    assert!(is_untouched_seed(&seed));
    let mut renamed = seed.clone();
    renamed.name = "Mine".into();
    assert!(!is_untouched_seed(&renamed));
    let mut on_gpu = seed;
    on_gpu.device.mode = crate::models::RuntimeDeviceMode::Gpu;
    assert!(!is_untouched_seed(&on_gpu));
}

#[test]
fn the_model_store_follows_ollamas_own_rule() {
    let home = Some(PathBuf::from("/home/someone"));
    assert_eq!(
        model_store_path(None, home.clone()),
        Some(
            PathBuf::from("/home/someone")
                .join(".ollama")
                .join("models")
        )
    );
    assert_eq!(
        model_store_path(Some("".into()), home.clone()),
        model_store_path(None, home.clone())
    );
    assert_eq!(
        model_store_path(Some("/big/ollama".into()), home),
        Some(PathBuf::from("/big/ollama"))
    );
    assert_eq!(model_store_path(None, None), None);
}

#[test]
fn files_are_reported_with_their_size_and_only_when_there() {
    let root = tempfile::tempdir().unwrap();
    assert_eq!(installed_versions(root.path()), None);
    std::fs::create_dir_all(root.path().join(VERSIONS_DIR)).unwrap();
    assert_eq!(installed_versions(root.path()), None);
    version_folder(root.path(), "v0.6.0");
    version_folder(root.path(), "v0.5.0");
    let files = installed_versions(root.path()).unwrap();
    assert_eq!(files.versions, ["v0.5.0", "v0.6.0"]);
    assert_eq!(files.bytes, 240);

    let store = root.path().join("store");
    assert_eq!(model_store(Some(store.clone())), None);
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("sha256-1"), [0u8; 7]).unwrap();
    assert_eq!(model_store(Some(store)).unwrap().bytes, 7);
}

#[test]
fn removing_the_versions_frees_them_and_nothing_else() {
    let root = tempfile::tempdir().unwrap();
    version_folder(root.path(), "v0.6.0");
    std::fs::create_dir_all(root.path().join("llama-cpp-versions/b1")).unwrap();
    let store = root.path().join("store");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("sha256-1"), b"model").unwrap();

    assert_eq!(
        remove_installed_versions(root.path(), Some(&store)).unwrap(),
        120
    );
    assert!(!root.path().join(VERSIONS_DIR).exists());
    assert!(root.path().join("llama-cpp-versions/b1").exists());
    assert_eq!(std::fs::read(store.join("sha256-1")).unwrap(), b"model");
    // Asked again, there is nothing to remove.
    assert_eq!(remove_installed_versions(root.path(), None).unwrap(), 0);
}

#[test]
fn versions_that_hold_ollamas_models_are_not_removed() {
    let root = tempfile::tempdir().unwrap();
    let store = version_folder(root.path(), "v0.6.0").join("models");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("sha256-1"), b"model").unwrap();

    let error = remove_installed_versions(root.path(), Some(&store)).unwrap_err();

    assert!(error.to_string().contains("keeps its models inside"));
    assert!(store.join("sha256-1").exists());
}

#[cfg(unix)]
#[test]
fn a_linked_versions_folder_is_left_alone() {
    let root = tempfile::tempdir().unwrap();
    let elsewhere = tempfile::tempdir().unwrap();
    let kept = version_folder(elsewhere.path(), "v0.6.0");
    std::os::unix::fs::symlink(
        elsewhere.path().join(VERSIONS_DIR),
        root.path().join(VERSIONS_DIR),
    )
    .unwrap();

    let error = remove_installed_versions(root.path(), None).unwrap_err();

    assert!(error.to_string().contains("is a link"));
    assert!(kept.join("ollama").exists());
}

#[cfg(target_os = "linux")]
mod processes {
    use super::*;
    use crate::platform::process_identity::{capture, write_record};
    use std::process::{Child, Command};

    /// Kills and reaps the fixture process when the test ends.
    struct Running(Child);

    impl Running {
        fn start() -> Self {
            Self(Command::new("sleep").arg("60").spawn().unwrap())
        }

        fn is_running(&mut self) -> bool {
            self.0.try_wait().unwrap().is_none()
        }
    }

    impl Drop for Running {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    #[test]
    fn only_a_recorded_ollama_is_stopped_and_every_file_stays() {
        let root = tempfile::tempdir().unwrap();
        let mut by_version = Running::start();
        let mut by_profile = Running::start();
        let mut the_persons_own = Running::start();
        let mut bare_pid = Running::start();
        let mut reused_pid = Running::start();

        let version_pid = version_folder(root.path(), "v0.6.0").join("ollama.pid");
        write_record(&version_pid, &capture(by_version.0.id()).unwrap()).unwrap();
        let profile_dir = |id: &str| {
            let dir = root
                .path()
                .join("launcher-data/runtime-profiles/ollama")
                .join(id);
            std::fs::create_dir_all(&dir).unwrap();
            dir.join("runtime.pid")
        };
        write_record(
            &profile_dir("ollama-gpu"),
            &capture(by_profile.0.id()).unwrap(),
        )
        .unwrap();
        // A PID with no identity proves nothing.
        std::fs::write(profile_dir("old"), bare_pid.0.id().to_string()).unwrap();
        // The recorded process ended and another took its PID.
        let mut stale = capture(reused_pid.0.id()).unwrap();
        stale.start_time += 1;
        write_record(&profile_dir("reused"), &stale).unwrap();

        // While it runs, its files cannot be removed.
        let error = remove_installed_versions(root.path(), None).unwrap_err();
        assert!(error.to_string().contains("still running"), "{error}");

        let mut stopped: Vec<_> = stop_recorded_processes(root.path())
            .unwrap()
            .into_iter()
            .map(|process| {
                assert!(process.stopped, "{process:?}");
                process.pid.unwrap()
            })
            .collect();
        stopped.sort_unstable();
        let mut expected = [by_version.0.id(), by_profile.0.id()];
        expected.sort_unstable();
        assert_eq!(stopped, expected);

        assert!(!by_version.is_running());
        assert!(!by_profile.is_running());
        assert!(the_persons_own.is_running());
        assert!(bare_pid.is_running());
        assert!(reused_pid.is_running());
        assert!(version_pid.exists());
        assert!(version_pid.with_file_name("ollama").exists());
        assert_eq!(RemovalState::load(root.path()).unwrap().processes.len(), 2);

        // The next start finds nothing to stop and keeps the record.
        assert_eq!(stop_recorded_processes(root.path()).unwrap(), []);
        assert_eq!(RemovalState::load(root.path()).unwrap().processes.len(), 2);
    }
}

#[test]
fn the_notice_stays_read() {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(root.path().join("launcher-data/metadata")).unwrap();
    assert!(!RemovalState::load(root.path()).unwrap().acknowledged);
    acknowledge(root.path()).unwrap();
    acknowledge(root.path()).unwrap();
    assert!(RemovalState::load(root.path()).unwrap().acknowledged);
}
