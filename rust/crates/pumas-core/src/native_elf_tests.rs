use super::fixture::elf;
use super::*;
use std::io::Cursor;

#[test]
fn needs_and_definitions_are_read_from_the_dynamic_and_version_sections() {
    let file = elf(
        &["libstable-diffusion.so", "libstdc++.so.6", "libc.so.6"],
        &[
            ("libstdc++.so.6", &["GLIBCXX_3.4.30", "CXXABI_1.3.13"]),
            ("libc.so.6", &["GLIBC_2.34", "GLIBC_2.2.5"]),
        ],
        &["libggml.so.1"],
    );
    let facts = read(&mut Cursor::new(file)).unwrap();
    assert_eq!(
        facts.needed,
        ["libstable-diffusion.so", "libstdc++.so.6", "libc.so.6"]
    );
    assert_eq!(
        facts.version_needs["libstdc++.so.6"],
        BTreeSet::from(["CXXABI_1.3.13".to_string(), "GLIBCXX_3.4.30".to_string()])
    );
    assert_eq!(facts.version_needs["libc.so.6"].len(), 2);
    assert!(facts.version_defs.contains("libggml.so.1"));
    assert_eq!(read(&mut Cursor::new(b"not an object".to_vec())), None);
}

#[test]
fn sizes_past_the_end_of_the_file_are_refused_rather_than_allocated() {
    let mut file = elf(&["libc.so.6"], &[], &[]);
    let headers_at = u64::from_le_bytes(file[0x28..0x30].try_into().unwrap()) as usize;
    let size_at = headers_at + 2 * 64 + 0x20;
    file[size_at..size_at + 8].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(read(&mut Cursor::new(file.clone())), None);
    let past_end = file.len() as u64;
    file[size_at..size_at + 8].copy_from_slice(&past_end.to_le_bytes());
    assert_eq!(read(&mut Cursor::new(file)), None);
}

fn write(dir: &Path, name: &str, bytes: Vec<u8>) {
    std::fs::write(dir.join(name), bytes).unwrap();
}

#[test]
fn the_closure_follows_needs_through_the_build_directories() {
    let root = tempfile::tempdir().unwrap();
    let cuda = root.path().join("cuda/lib");
    std::fs::create_dir_all(&cuda).unwrap();
    write(
        root.path(),
        "sd-server",
        elf(&["libstable-diffusion.so", "libc.so.6"], &[], &[]),
    );
    write(
        root.path(),
        "libstable-diffusion.so",
        elf(&["libcudart.so.12", "libstdc++.so.6"], &[], &[]),
    );
    // A backend the server loads at run time, not by name.
    write(
        root.path(),
        "libggml-cuda.so",
        elf(&["libcublas.so.12", "libcuda.so.1"], &[], &[]),
    );
    write(
        root.path(),
        "start-server.sh",
        b"exec ./sd-server\n".to_vec(),
    );
    write(&cuda, "libcudart.so.12", elf(&["libc.so.6"], &[], &[]));
    write(
        &cuda,
        "libcublas.so.12",
        elf(&["libcublasLt.so.12"], &[], &[]),
    );
    // Libraries nothing needs are not loaded.
    write(&cuda, "libnvblas.so.12", elf(&["libmissing.so"], &[], &[]));
    let closure = load_closure(&[root.path().to_path_buf(), cuda.clone()]).unwrap();
    let names: Vec<&str> = closure
        .objects
        .iter()
        .map(|(name, _)| name.as_str())
        .collect();
    assert_eq!(
        names,
        [
            "libcublas.so.12",
            "libcudart.so.12",
            "libggml-cuda.so",
            "libstable-diffusion.so",
            "sd-server"
        ]
    );
    assert_eq!(
        closure
            .external
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        [
            "libc.so.6",
            "libcublasLt.so.12",
            "libcuda.so.1",
            "libstdc++.so.6"
        ]
    );
    assert_eq!(
        closure.external["libcublasLt.so.12"],
        BTreeSet::from(["libcublas.so.12".to_string()])
    );
    // A needed name that is not an ELF object cannot load.
    write(&cuda, "libcublasLt.so.12", b"not a library".to_vec());
    let error = load_closure(&[root.path().to_path_buf(), cuda]).unwrap_err();
    assert!(error.to_string().contains("libcublasLt.so.12"), "{error}");
}

// ELF needs name paths with `/`; the check runs on Linux hosts only.
#[cfg(unix)]
#[test]
fn a_need_named_by_path_is_outside_the_build() {
    let root = tempfile::tempdir().unwrap();
    let lib = root.path().join("lib");
    std::fs::create_dir_all(&lib).unwrap();
    write(&lib, "libfoo.so", elf(&[], &[], &[]));
    let absolute = lib.join("libfoo.so").to_string_lossy().into_owned();
    write(
        root.path(),
        "sd-server",
        elf(&[absolute.as_str(), "lib/libfoo.so"], &[], &[]),
    );
    let closure = load_closure(&[root.path().to_path_buf()]).unwrap();
    assert!(closure.bundled.is_empty(), "{:?}", closure.bundled);
    assert!(
        closure.external.contains_key(&absolute),
        "{:?}",
        closure.external
    );
    assert!(closure.external.contains_key("lib/libfoo.so"));
}

#[test]
fn an_elf_file_whose_needs_cannot_be_read_is_refused_by_name() {
    // Truncated section tables, and no section headers at all (as `sstrip`
    // leaves a file the loader still runs): the needs are unknown.
    let truncated = elf(&["libc.so.6"], &[], &[])[..64].to_vec();
    let mut stripped = elf(&["libc.so.6"], &[], &[]);
    stripped[0x3c..0x3e].copy_from_slice(&0u16.to_le_bytes());
    for (name, bytes) in [("sd-server", truncated), ("sd-cli", stripped)] {
        let root = tempfile::tempdir().unwrap();
        write(root.path(), name, bytes);
        write(root.path(), "LICENSE", b"not an object".to_vec());
        let error = load_closure(&[root.path().to_path_buf()]).unwrap_err();
        assert!(error.to_string().contains(name), "{error}");
    }
    // Files that are not ELF are not loaded and pass.
    let root = tempfile::tempdir().unwrap();
    write(root.path(), "LICENSE", b"not an object".to_vec());
    assert!(load_closure(&[root.path().to_path_buf()])
        .unwrap()
        .objects
        .is_empty());
}

#[test]
fn missing_versions_name_the_newest_need_and_the_hosts_newest() {
    let server = elf(
        &[],
        &[
            (
                "libstdc++.so.6",
                &["GLIBCXX_3.4.30", "GLIBCXX_3.4.32", "CXXABI_1.3.13"],
            ),
            ("libc.so.6", &["GLIBC_2.34"]),
            ("libggml.so.1", &["GGML_1"]),
        ],
        &[],
    );
    let objects = vec![(
        "sd-server".to_string(),
        read(&mut Cursor::new(server)).unwrap(),
    )];
    let bundled = BTreeSet::from(["libggml.so.1".to_string()]);
    let missing = missing_host_versions(&objects, &bundled, |library| match library {
        "libstdc++.so.6" => Some(BTreeSet::from([
            "GLIBCXX_3.4.29".to_string(),
            "GLIBCXX_3.4.30".to_string(),
            "CXXABI_1.3.13".to_string(),
        ])),
        "libc.so.6" => Some(BTreeSet::from(["GLIBC_2.34".to_string()])),
        _ => panic!("{library} is bundled"),
    });
    assert_eq!(
        missing,
        [MissingVersion {
            library: "libstdc++.so.6".into(),
            needed: SymbolVersion::parse("GLIBCXX_3.4.32").unwrap(),
            host_newest: SymbolVersion::parse("GLIBCXX_3.4.30"),
        }]
    );
    assert!(SymbolVersion::parse("GLIBCXX_3.4.9") < SymbolVersion::parse("GLIBCXX_3.4.10"));
    assert_eq!(
        SymbolVersion::parse("GLIBC_2.2.5").unwrap().to_string(),
        "GLIBC_2.2.5"
    );
}

#[cfg(target_os = "linux")]
#[test]
fn this_process_reads_its_own_c_library() {
    let libc = host_library("libc.so.6").expect("glibc host");
    let defs = version_defs(&libc).unwrap();
    assert!(
        defs.contains("GLIBC_2.2.5") || defs.contains("GLIBC_2.17"),
        "{defs:?}"
    );
    let own = read(&mut std::fs::File::open("/proc/self/exe").unwrap()).unwrap();
    assert!(
        own.needed.iter().any(|name| name == "libc.so.6"),
        "{:?}",
        own.needed
    );
}
