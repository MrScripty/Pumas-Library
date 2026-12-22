//! Facts read from the ELF64 little-endian shared objects of a downloaded
//! native runtime: the libraries it needs (`DT_NEEDED`), the symbol versions
//! it needs from each (`SHT_GNU_verneed`) and those it defines
//! (`SHT_GNU_verdef`). Installers use them to refuse, with a reason, a build
//! the host's loader would refuse, and to prove which libraries a build can
//! load. Every offset and size comes from the file and is checked against
//! the file's own length before it is read.

use std::collections::{BTreeMap, BTreeSet};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

const SHT_DYNAMIC: u32 = 6;
const SHT_GNU_VERDEF: u32 = 0x6fff_fffd;
const SHT_GNU_VERNEED: u32 = 0x6fff_fffe;
const DT_NEEDED: u64 = 1;

/// What one shared object declares about its linking.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ElfFacts {
    /// Library names it needs, in order.
    pub needed: Vec<String>,
    /// Symbol versions it needs, by the library that must define them.
    pub version_needs: BTreeMap<String, BTreeSet<String>>,
    /// Symbol versions it defines.
    pub version_defs: BTreeSet<String>,
}

fn le<const N: usize>(bytes: &[u8], at: usize) -> Option<[u8; N]> {
    bytes.get(at..at.checked_add(N)?)?.try_into().ok()
}
fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    Some(u16::from_le_bytes(le(b, o)?))
}
fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(le(b, o)?))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(le(b, o)?))
}

fn read_at(file: &mut (impl Read + Seek), len: u64, offset: u64, size: u64) -> Option<Vec<u8>> {
    if offset.checked_add(size)? > len {
        return None;
    }
    let mut bytes = vec![0u8; usize::try_from(size).ok()?];
    file.seek(SeekFrom::Start(offset)).ok()?;
    file.read_exact(&mut bytes).ok()?;
    Some(bytes)
}

fn name_at(strings: &[u8], offset: u64) -> Option<String> {
    let tail = strings.get(usize::try_from(offset).ok()?..)?;
    let end = tail.iter().position(|b| *b == 0)?;
    String::from_utf8(tail[..end].to_vec()).ok()
}

/// Read a file's linking facts; `None` when it is not an ELF64 little-endian
/// file, has no section headers (its needs are then unknown) or its tables are
/// malformed.
pub fn read(file: &mut (impl Read + Seek)) -> Option<ElfFacts> {
    let len = file.seek(SeekFrom::End(0)).ok()?;
    let header = read_at(file, len, 0, 64)?;
    if &header[..4] != b"\x7fELF" || header[4] != 2 || header[5] != 1 {
        return None;
    }
    let shoff = u64_at(&header, 0x28)?;
    let entry = u64::from(u16_at(&header, 0x3a)?);
    let count = u64::from(u16_at(&header, 0x3c)?);
    if entry < 64 || count == 0 {
        return None;
    }
    let table = read_at(file, len, shoff, entry.checked_mul(count)?)?;
    let entry = usize::try_from(entry).ok()?;
    let section = |index: usize| -> Option<(u32, u64, u64, u32, u32)> {
        let base = index.checked_mul(entry)?;
        Some((
            u32_at(&table, base.checked_add(4)?)?,
            u64_at(&table, base.checked_add(0x18)?)?,
            u64_at(&table, base.checked_add(0x20)?)?,
            u32_at(&table, base.checked_add(0x28)?)?,
            u32_at(&table, base.checked_add(0x2c)?)?,
        ))
    };
    let mut facts = ElfFacts::default();
    for index in 0..usize::try_from(count).ok()? {
        let (kind, offset, size, link, info) = section(index)?;
        if !matches!(kind, SHT_DYNAMIC | SHT_GNU_VERNEED | SHT_GNU_VERDEF) {
            continue;
        }
        let (_, str_offset, str_size, _, _) = section(usize::try_from(link).ok()?)?;
        let strings = read_at(file, len, str_offset, str_size)?;
        let data = read_at(file, len, offset, size)?;
        match kind {
            SHT_DYNAMIC => {
                for at in (0..data.len()).step_by(16) {
                    let (Some(tag), Some(value)) = (u64_at(&data, at), u64_at(&data, at + 8))
                    else {
                        break;
                    };
                    if tag == 0 {
                        break;
                    }
                    if tag == DT_NEEDED {
                        facts.needed.push(name_at(&strings, value)?);
                    }
                }
            }
            SHT_GNU_VERNEED => {
                let mut cursor = 0usize;
                for _ in 0..info {
                    let library = name_at(&strings, u64::from(u32_at(&data, cursor + 4)?))?;
                    let needs = facts.version_needs.entry(library).or_default();
                    let mut aux =
                        cursor.checked_add(usize::try_from(u32_at(&data, cursor + 8)?).ok()?)?;
                    for _ in 0..u16_at(&data, cursor + 2)? {
                        needs.insert(name_at(&strings, u64::from(u32_at(&data, aux + 8)?))?);
                        let next = u32_at(&data, aux + 12)?;
                        if next == 0 {
                            break;
                        }
                        aux = aux.checked_add(usize::try_from(next).ok()?)?;
                    }
                    let next = u32_at(&data, cursor + 12)?;
                    if next == 0 {
                        break;
                    }
                    cursor = cursor.checked_add(usize::try_from(next).ok()?)?;
                }
            }
            _ => {
                let mut cursor = 0usize;
                for _ in 0..info {
                    let aux =
                        cursor.checked_add(usize::try_from(u32_at(&data, cursor + 12)?).ok()?)?;
                    facts
                        .version_defs
                        .insert(name_at(&strings, u64::from(u32_at(&data, aux)?))?);
                    let next = u32_at(&data, cursor + 16)?;
                    if next == 0 {
                        break;
                    }
                    cursor = cursor.checked_add(usize::try_from(next).ok()?)?;
                }
            }
        }
    }
    Some(facts)
}

/// The objects a build loads and what it needs from outside itself.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LoadClosure {
    /// Every object loaded, by the name it is loaded under.
    pub objects: Vec<(String, ElfFacts)>,
    /// The needed names found in the build's own directories.
    pub bundled: BTreeSet<String>,
    /// Needed names no build directory holds, with the objects needing each.
    pub external: BTreeMap<String, BTreeSet<String>>,
}

/// Follow `DT_NEEDED` from every ELF file directly in `dirs[0]` (a build's
/// own directory: its executables, its libraries and the backends it loads at
/// run time) through the files in `dirs`, searched in order as the loader
/// searches the build's run path and library path. A needed name that a build
/// directory holds but that is not an ELF file is an error.
pub fn load_closure(dirs: &[PathBuf]) -> std::io::Result<LoadClosure> {
    let mut closure = LoadClosure::default();
    let Some(root) = dirs.first() else {
        return Ok(closure);
    };
    let mut pending: Vec<(String, PathBuf)> = Vec::new();
    let mut roots = std::fs::read_dir(root)?.collect::<std::io::Result<Vec<_>>>()?;
    roots.sort_by_key(std::fs::DirEntry::file_name);
    for entry in roots.into_iter().rev() {
        if entry.file_type()?.is_file() {
            let name = entry.file_name().to_string_lossy().into_owned();
            pending.push((name, entry.path()));
        }
    }
    let mut visited = BTreeSet::new();
    let mut not_objects = BTreeMap::new();
    while let Some((name, path)) = pending.pop() {
        if !visited.insert(name.clone()) {
            continue;
        }
        let mut file = std::fs::File::open(&path)?;
        let Some(facts) = read(&mut file) else {
            // An ELF file whose tables cannot be read (another class or byte
            // order, or no section headers) may still be loaded: its needs
            // are unknown, so the build cannot be checked.
            if has_elf_magic(&mut file) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidData,
                    format!(
                        "{} is an ELF file whose library needs cannot be read (not a \
                         64-bit little-endian object with section headers), so the \
                         build's libraries cannot be checked",
                        path.display()
                    ),
                ));
            }
            // Files of the build that are not ELF (scripts, licenses) are not
            // loaded; a needed name must be a loadable object (checked below).
            not_objects.insert(name, path);
            continue;
        };
        for library in &facts.needed {
            // A name with a path in it is loaded from that path, not searched
            // for: it is outside the build however it resolves.
            let searched = !library.contains('/');
            match dirs
                .iter()
                .filter(|_| searched)
                .map(|dir| dir.join(library))
                .find(|path| path.is_file())
            {
                Some(found) => {
                    closure.bundled.insert(library.clone());
                    pending.push((library.clone(), found));
                }
                None => {
                    closure
                        .external
                        .entry(library.clone())
                        .or_default()
                        .insert(name.clone());
                }
            }
        }
        closure.objects.push((name, facts));
    }
    if let Some(path) = closure
        .bundled
        .iter()
        .find_map(|name| not_objects.get(name))
    {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "{} is needed but is not an ELF shared object",
                path.display()
            ),
        ));
    }
    closure.objects.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(closure)
}

/// Whether a file starts with the ELF magic.
fn has_elf_magic(file: &mut (impl Read + Seek)) -> bool {
    let mut magic = [0u8; 4];
    file.seek(SeekFrom::Start(0)).is_ok()
        && file.read_exact(&mut magic).is_ok()
        && &magic == b"\x7fELF"
}

/// The directories the host's loader searches for its own system libraries
/// when its cache names no copy.
const HOST_LIBRARY_DIRS: [&str; 6] = [
    if cfg!(target_arch = "aarch64") {
        "/lib/aarch64-linux-gnu"
    } else {
        "/lib/x86_64-linux-gnu"
    },
    if cfg!(target_arch = "aarch64") {
        "/usr/lib/aarch64-linux-gnu"
    } else {
        "/usr/lib/x86_64-linux-gnu"
    },
    "/lib64",
    "/usr/lib64",
    "/lib",
    "/usr/lib",
];

/// The loader cache's entries for this architecture (`ldconfig -p`), by name.
fn loader_cache() -> &'static BTreeMap<String, PathBuf> {
    static CACHE: std::sync::OnceLock<BTreeMap<String, PathBuf>> = std::sync::OnceLock::new();
    CACHE.get_or_init(|| {
        let mut cache = BTreeMap::new();
        let Some(output) = ["/sbin/ldconfig", "/usr/sbin/ldconfig"]
            .iter()
            .find_map(|program| std::process::Command::new(program).arg("-p").output().ok())
            .filter(|output| output.status.success())
        else {
            return cache;
        };
        let architecture = if cfg!(target_arch = "aarch64") {
            "AArch64"
        } else {
            "x86-64"
        };
        for line in String::from_utf8_lossy(&output.stdout).lines().skip(1) {
            let Some((left, path)) = line.trim().split_once(" => ") else {
                continue;
            };
            let Some((name, tags)) = left.split_once(" (") else {
                continue;
            };
            if tags.contains(architecture) {
                cache
                    .entry(name.trim().to_owned())
                    .or_insert_with(|| PathBuf::from(path));
            }
        }
        cache
    })
}

/// The host's copy of a system library, by name, as the loader finds it: the
/// copy this process loaded, the loader cache's entry, otherwise the first in
/// the standard library directories.
pub fn host_library(name: &str) -> Option<PathBuf> {
    if let Ok(maps) = std::fs::read_to_string("/proc/self/maps") {
        let loaded = maps
            .lines()
            .filter_map(|line| line.split_whitespace().nth(5))
            .map(PathBuf::from)
            .find(|path| path.file_name().is_some_and(|file| file == name));
        if loaded.is_some() {
            return loaded;
        }
    }
    if let Some(path) = loader_cache().get(name).filter(|path| path.is_file()) {
        return Some(path.clone());
    }
    HOST_LIBRARY_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
}

/// The versions a library file defines.
pub fn version_defs(path: &Path) -> Option<BTreeSet<String>> {
    let mut file = std::fs::File::open(path).ok()?;
    Some(read(&mut file)?.version_defs)
}

/// A symbol version such as `GLIBC_2.38`, `GLIBCXX_3.4.32` or `CXXABI_1.3.15`:
/// its family and numbers, ordered within the family.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct SymbolVersion {
    pub family: String,
    pub numbers: Vec<u32>,
}

impl SymbolVersion {
    pub fn parse(name: &str) -> Option<Self> {
        let (family, numbers) = name.rsplit_once('_')?;
        let numbers = numbers
            .split('.')
            .map(|part| part.parse().ok())
            .collect::<Option<Vec<u32>>>()?;
        Some(Self {
            family: family.to_owned(),
            numbers,
        })
    }
}

impl std::fmt::Display for SymbolVersion {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let numbers: Vec<String> = self.numbers.iter().map(u32::to_string).collect();
        write!(f, "{}_{}", self.family, numbers.join("."))
    }
}

/// The newest version of one family a build needs from a host library that
/// the host's copy does not define.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MissingVersion {
    pub library: String,
    pub needed: SymbolVersion,
    /// The newest version of the same family the host's copy defines.
    pub host_newest: Option<SymbolVersion>,
}

/// The versions the objects need from libraries outside the build (not in
/// `bundled`) that the host's copy does not define: what the loader would
/// refuse. `host_defs` returns the versions a host library defines; libraries
/// it returns `None` for (absent from the host) are left to the caller.
pub fn missing_host_versions(
    objects: &[(String, ElfFacts)],
    bundled: &BTreeSet<String>,
    mut host_defs: impl FnMut(&str) -> Option<BTreeSet<String>>,
) -> Vec<MissingVersion> {
    let mut needs: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (_, facts) in objects {
        for (library, versions) in &facts.version_needs {
            if !bundled.contains(library) {
                needs
                    .entry(library)
                    .or_default()
                    .extend(versions.iter().map(String::as_str));
            }
        }
    }
    let mut missing = Vec::new();
    for (library, versions) in needs {
        let Some(defined) = host_defs(library) else {
            continue;
        };
        let defined_versions: Vec<SymbolVersion> = defined
            .iter()
            .filter_map(|name| SymbolVersion::parse(name))
            .collect();
        let mut newest_missing: BTreeMap<String, SymbolVersion> = BTreeMap::new();
        for version in versions {
            if defined.contains(version) {
                continue;
            }
            let Some(parsed) = SymbolVersion::parse(version) else {
                continue;
            };
            let newest = newest_missing
                .entry(parsed.family.clone())
                .or_insert_with(|| parsed.clone());
            if parsed > *newest {
                *newest = parsed;
            }
        }
        for (family, needed) in newest_missing {
            missing.push(MissingVersion {
                library: library.to_owned(),
                host_newest: defined_versions
                    .iter()
                    .filter(|version| version.family == family)
                    .max()
                    .cloned(),
                needed,
            });
        }
    }
    missing
}

/// Minimal ELF64 files for tests: dynamic, version-need and version-definition
/// sections over one string table.
#[cfg(any(test, feature = "test-support"))]
pub mod fixture {
    fn string(strings: &mut Vec<u8>, value: &str) -> u32 {
        let offset = strings.len() as u32;
        strings.extend_from_slice(value.as_bytes());
        strings.push(0);
        offset
    }

    /// An ELF file needing `needed`, needing `needs` versions from each
    /// library, and defining `defs`.
    pub fn elf(needed: &[&str], needs: &[(&str, &[&str])], defs: &[&str]) -> Vec<u8> {
        let mut strings = vec![0u8];
        let mut dynamic = Vec::new();
        for name in needed {
            dynamic.extend_from_slice(&1u64.to_le_bytes());
            dynamic.extend_from_slice(&u64::from(string(&mut strings, name)).to_le_bytes());
        }
        dynamic.extend_from_slice(&[0u8; 16]);
        let mut verneed = Vec::new();
        for (index, (library, versions)) in needs.iter().enumerate() {
            let file = string(&mut strings, library);
            let size = 16 + 16 * versions.len() as u32;
            verneed.extend_from_slice(&1u16.to_le_bytes());
            verneed.extend_from_slice(&(versions.len() as u16).to_le_bytes());
            verneed.extend_from_slice(&file.to_le_bytes());
            verneed.extend_from_slice(&16u32.to_le_bytes());
            let next = if index + 1 < needs.len() { size } else { 0 };
            verneed.extend_from_slice(&next.to_le_bytes());
            for (position, version) in versions.iter().enumerate() {
                let name = string(&mut strings, version);
                verneed.extend_from_slice(&[0u8; 8]);
                verneed.extend_from_slice(&name.to_le_bytes());
                let next: u32 = if position + 1 < versions.len() { 16 } else { 0 };
                verneed.extend_from_slice(&next.to_le_bytes());
            }
        }
        let mut verdef = Vec::new();
        for (index, version) in defs.iter().enumerate() {
            let name = string(&mut strings, version);
            verdef.extend_from_slice(&1u16.to_le_bytes());
            verdef.extend_from_slice(&[0u8; 4]);
            verdef.extend_from_slice(&1u16.to_le_bytes());
            verdef.extend_from_slice(&0u32.to_le_bytes());
            verdef.extend_from_slice(&20u32.to_le_bytes());
            let next: u32 = if index + 1 < defs.len() { 28 } else { 0 };
            verdef.extend_from_slice(&next.to_le_bytes());
            verdef.extend_from_slice(&name.to_le_bytes());
            verdef.extend_from_slice(&0u32.to_le_bytes());
        }
        let strings_at = 64u64;
        let dynamic_at = strings_at + strings.len() as u64;
        let verneed_at = dynamic_at + dynamic.len() as u64;
        let verdef_at = verneed_at + verneed.len() as u64;
        let headers_at = verdef_at + verdef.len() as u64;
        let mut file = vec![0u8; 64];
        file[..4].copy_from_slice(b"\x7fELF");
        file[4] = 2;
        file[5] = 1;
        file[0x28..0x30].copy_from_slice(&headers_at.to_le_bytes());
        file[0x3a..0x3c].copy_from_slice(&64u16.to_le_bytes());
        file[0x3c..0x3e].copy_from_slice(&5u16.to_le_bytes());
        for part in [&strings, &dynamic, &verneed, &verdef] {
            file.extend_from_slice(part);
        }
        let section = |kind: u32, offset: u64, size: u64, link: u32, info: u32| {
            let mut header = vec![0u8; 64];
            header[4..8].copy_from_slice(&kind.to_le_bytes());
            header[0x18..0x20].copy_from_slice(&offset.to_le_bytes());
            header[0x20..0x28].copy_from_slice(&size.to_le_bytes());
            header[0x28..0x2c].copy_from_slice(&link.to_le_bytes());
            header[0x2c..0x30].copy_from_slice(&info.to_le_bytes());
            header
        };
        file.extend(section(0, 0, 0, 0, 0));
        file.extend(section(3, strings_at, strings.len() as u64, 0, 0));
        file.extend(section(6, dynamic_at, dynamic.len() as u64, 1, 0));
        file.extend(section(
            0x6fff_fffe,
            verneed_at,
            verneed.len() as u64,
            1,
            needs.len() as u32,
        ));
        file.extend(section(
            0x6fff_fffd,
            verdef_at,
            verdef.len() as u64,
            1,
            defs.len() as u32,
        ));
        file
    }
}

#[cfg(test)]
#[path = "native_elf_tests.rs"]
mod tests;
