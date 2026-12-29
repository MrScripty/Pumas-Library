//! Installs on this host's file system, with a stand-in program that starts
//! on every platform: a shell script, or a copy of the system's `cmd.exe`.

use super::*;

/// A cancel flag nobody sets.
static GO_ON: AtomicBool = AtomicBool::new(false);

/// A program that prints a version, and the arguments that make it.
pub(crate) fn stand_in(to: &Path, version: &str) -> Vec<String> {
    #[cfg(unix)]
    {
        std::fs::write(
            to,
            format!("#!/bin/sh\n[ \"$1\" = version ] || exit 2\necho '{version}'\necho more\n"),
        )
        .unwrap();
        vec!["version".into()]
    }
    #[cfg(windows)]
    {
        let system = std::env::var_os("SystemRoot").expect("SystemRoot");
        std::fs::copy(Path::new(&system).join(r"System32\cmd.exe"), to).unwrap();
        // The bytes after a Windows program's image are ignored, so each
        // version is a file of its own.
        use std::io::Write;
        std::fs::OpenOptions::new()
            .append(true)
            .open(to)
            .unwrap()
            .write_all(version.as_bytes())
            .unwrap();
        // `echo` prints the quotes that one argument with spaces gets.
        let command = ["/d", "/c", "echo"].into_iter();
        command.chain(version.split(' ')).map(Into::into).collect()
    }
}

struct Installs {
    dir: tempfile::TempDir,
}

impl Installs {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
        }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("installs")
    }

    fn install(&self, id: char, version: &str) -> Result<SourceBuildReceipt, String> {
        let from = self.dir.path().join("built.exe");
        let version_args = stand_in(&from, version);
        self.publish(id, from, version_args)
    }

    fn publish(
        &self,
        id: char,
        from: PathBuf,
        version_args: Vec<String>,
    ) -> Result<SourceBuildReceipt, String> {
        let notice = self.dir.path().join("notice");
        std::fs::write(&notice, "the license").unwrap();
        publish(
            &NewInstall {
                install_root: self.root(),
                id: String::from(id).repeat(64),
                entry: "agent.exe".into(),
                from,
                expected: None,
                version_args,
                notices: vec![("LICENSE".into(), notice)],
            },
            &GO_ON,
            |staged| SourceBuildReceipt {
                source: "download".into(),
                repo: String::new(),
                git_ref: String::new(),
                commit: String::new(),
                go_version: String::new(),
                go_mod_go: None,
                asset: None,
                url: None,
                version: staged.version,
                sha256: staged.sha256,
                built_at: "2026-12-28T00:00:00Z".into(),
                executable: staged.executable,
            },
        )
    }

    fn directories(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.root())
            .unwrap()
            .flatten()
            .filter(|entry| entry.path().is_dir())
            .map(|entry| entry.file_name().to_string_lossy()[..1].to_owned())
            .collect();
        names.sort();
        names
    }
}

#[test]
fn an_install_records_the_version_its_program_answers_and_keeps_its_notices() {
    let installs = Installs::new();
    let receipt = installs.install('a', "agent 1.0 (abc)").unwrap();
    assert_eq!(receipt.version.as_deref(), Some("agent 1.0 (abc)"));
    let beside = receipt.executable.with_file_name("LICENSE");
    assert_eq!(std::fs::read_to_string(beside).unwrap(), "the license");
    assert_eq!(installed(&installs.root()).unwrap(), Some(receipt));
    assert_eq!(previous(&installs.root()), None);
}

#[test]
fn going_back_swaps_the_installs_and_older_ones_are_removed() {
    let installs = Installs::new();
    let root = installs.root();
    installs.install('a', "agent 1.0").unwrap();
    let second = installs.install('b', "agent 2.0").unwrap();
    let third = installs.install('c', "agent 3.0").unwrap();
    assert_eq!(installs.directories(), ["b", "c"]);
    assert_eq!(previous(&root), Some(second.clone()));

    // The stand-in ignores all but its own arguments.
    let args: Vec<String> = if cfg!(windows) {
        vec!["/d".into(), "/c".into(), "echo".into(), "x".into()]
    } else {
        vec!["version".into()]
    };
    assert_eq!(restore_previous(&root, &args, &GO_ON).unwrap(), second);
    assert_eq!(installed(&root).unwrap(), Some(second.clone()));
    assert_eq!(previous(&root), Some(third.clone()));
    // And forward again.
    assert_eq!(restore_previous(&root, &args, &GO_ON).unwrap(), third);
    assert_eq!(previous(&root), Some(second));
}

#[test]
fn a_program_that_does_not_answer_replaces_nothing() {
    let installs = Installs::new();
    let first = installs.install('a', "agent 1.0").unwrap();
    let broken = installs.dir.path().join("broken.exe");
    std::fs::write(&broken, b"\x00not a program").unwrap();
    let error = installs
        .publish('b', broken, vec!["version".into()])
        .unwrap_err();
    // macOS gives a file it does not know to `sh`, which fails instead.
    assert!(
        error.starts_with("the new agent.exe was not installed: "),
        "{error}"
    );
    assert_eq!(installed(&installs.root()).unwrap(), Some(first));
    assert_eq!(previous(&installs.root()), None);
    assert_eq!(installs.directories(), ["a"]);
}

/// Quitting must not leave a program that hangs on its version behind.
#[test]
fn cancelling_ends_a_program_that_does_not_answer() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("agent.exe");
    let args: Vec<String> = if cfg!(windows) {
        stand_in(&program, "");
        // A loop without an end.
        let command = "/d /c for /l %i in (0,0,1) do @rem";
        command.split(' ').map(Into::into).collect()
    } else {
        std::fs::write(&program, "#!/bin/sh\nexec sleep 60\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        vec!["version".into()]
    };
    let cancel = AtomicBool::new(false);
    let started = Instant::now();
    let error = std::thread::scope(|scope| {
        scope.spawn(|| {
            std::thread::sleep(Duration::from_millis(500));
            cancel.store(true, Ordering::SeqCst);
        });
        ask_version(&program, &args, &cancel).unwrap_err()
    });
    assert_eq!(error, "the install was cancelled");
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[test]
fn a_changed_previous_install_is_not_gone_back_to() {
    let installs = Installs::new();
    let root = installs.root();
    let first = installs.install('a', "agent 1.0").unwrap();
    let second = installs.install('b', "agent 2.0").unwrap();
    std::fs::write(&first.executable, b"other").unwrap();
    assert_eq!(previous(&root), None);
    let error = restore_previous(&root, &[], &GO_ON).unwrap_err();
    assert!(error.contains("its receipt records"), "{error}");
    assert_eq!(installed(&root).unwrap(), Some(second));
}

#[test]
fn nothing_to_go_back_to_is_said() {
    let installs = Installs::new();
    installs.install('a', "agent 1.0").unwrap();
    assert_eq!(
        restore_previous(&installs.root(), &[], &GO_ON).unwrap_err(),
        "there is no earlier install to go back to"
    );
}

/// Pumas 0.9 wrote receipts without `url` and `version`, and no `previous`.
#[test]
fn an_install_of_an_earlier_pumas_is_read_and_kept_when_replaced() {
    let installs = Installs::new();
    let root = installs.root();
    let commit = "5fac9d5e1e7634965a0c94bc5128f2ec8a0e24a9";
    let dir = root.join(commit);
    std::fs::create_dir_all(&dir).unwrap();
    let executable = dir.join("agent.exe");
    let args = stand_in(&executable, "agent 0.9");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let receipt = serde_json::json!({
        "source": "development",
        "repo": "economyofwisdom/communitytokens.org",
        "ref": "main",
        "commit": commit,
        "go_version": "go1.27.5",
        "go_mod_go": "1.27.0",
        "sha256": sha256_file(&executable).unwrap(),
        "built_at": "2026-12-24T00:00:00Z",
        "executable": executable,
    });
    std::fs::write(dir.join(RECEIPT), receipt.to_string()).unwrap();
    std::fs::write(root.join(CURRENT), commit).unwrap();
    let old = installed(&root).unwrap().expect("the 0.9 install");
    assert_eq!(old.version, None);

    installs.install('a', "agent 1.0").unwrap();
    assert_eq!(previous(&root), Some(old.clone()));
    assert_eq!(restore_previous(&root, &args, &GO_ON).unwrap(), old);
}

#[test]
fn versions_are_one_plain_short_line() {
    assert_eq!(
        clean_version(" ct-agent 0.1.30 (b786887)\u{202e}\u{7} ").as_deref(),
        Some("ct-agent 0.1.30 (b786887)")
    );
    assert_eq!(clean_version("\u{7}\t"), None);
    assert_eq!(clean_version(&"x".repeat(500)).unwrap().len(), 128);
}
