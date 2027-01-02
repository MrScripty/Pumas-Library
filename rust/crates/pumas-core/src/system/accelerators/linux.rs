//! What the Linux kernel and the installed libraries say about accelerators.
//! Nothing here starts a program, and only the i915 query opens a device.

use super::PciAddress;
use crate::platform::time_limit::{call_within, ProbeFailure, ProbeGate, PAUSE_AFTER_TIMEOUT};
use std::path::{Path, PathBuf};
use std::time::Duration;

/// A function on the PCI bus that may be an accelerator.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PciFunction {
    pub address: PciAddress,
    /// The PCI class, `0xCCSSPP`.
    pub class: u32,
    pub vendor: u16,
    pub device: u16,
    /// The bound kernel driver.
    pub driver: Option<String>,
    /// `renderD128`, for a device with a DRM render node.
    pub render_node: Option<String>,
    /// `accel0`, for a device of the kernel's accel subsystem.
    pub accel_node: Option<String>,
    /// How the kernel finds a driver for it (`pci:v00008086d0000AD1D...`).
    pub modalias: Option<String>,
}

impl PciFunction {
    pub(crate) fn is_display(&self) -> bool {
        self.class >> 16 == 0x03
    }

    pub(crate) fn is_processing_accelerator(&self) -> bool {
        self.class >> 16 == 0x12
    }

    /// Signal processors: AMD's NPUs, and much that is no accelerator.
    pub(crate) fn is_signal_processor(&self) -> bool {
        self.class >> 16 == 0x11
    }
}

/// The PCI functions of a host.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PciScan {
    /// Every function, in address order.
    pub functions: Vec<PciFunction>,
    /// Why some functions are missing, when any is.
    pub incomplete: Option<String>,
}

pub(crate) const PCI_DEVICES: &str = "/sys/bus/pci/devices";

/// Read every PCI function under `root` (`/sys/bus/pci/devices`).
pub(crate) fn scan_pci(root: &Path) -> Result<PciScan, ProbeFailure> {
    let entries = std::fs::read_dir(root).map_err(|error| {
        ProbeFailure::Failed(format!("cannot read {}: {error}", root.display()))
    })?;
    let mut scan = PciScan::default();
    for entry in entries {
        match entry
            .map_err(|error| error.to_string())
            .and_then(|entry| read_function(&entry.path()))
        {
            Ok(function) => scan.functions.push(function),
            Err(reason) => scan.incomplete = Some(reason),
        }
    }
    scan.functions.sort_by_key(|function| function.address);
    Ok(scan)
}

fn read_function(path: &Path) -> Result<PciFunction, String> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    let address = PciAddress::parse(name).ok_or_else(|| format!("{name:?} is no PCI address"))?;
    let number = |attribute: &str| {
        let file = path.join(attribute);
        let text = std::fs::read_to_string(&file)
            .map_err(|error| format!("cannot read {}: {error}", file.display()))?;
        u32::from_str_radix(text.trim().trim_start_matches("0x"), 16)
            .map_err(|_| format!("{} holds {:?}", file.display(), text.trim()))
    };
    let identifier = |attribute: &str| {
        number(attribute).and_then(|id| {
            u16::try_from(id).map_err(|_| format!("{name}: {attribute} {id:#x} is out of range"))
        })
    };
    Ok(PciFunction {
        address,
        class: number("class")?,
        vendor: identifier("vendor")?,
        device: identifier("device")?,
        driver: std::fs::read_link(path.join("driver"))
            .ok()
            .and_then(|target| Some(target.file_name()?.to_str()?.to_owned())),
        render_node: child_named(&path.join("drm"), "renderD"),
        accel_node: child_named(&path.join("accel"), "accel"),
        modalias: std::fs::read_to_string(path.join("modalias"))
            .ok()
            .map(|text| text.trim().to_owned()),
    })
}

/// The first entry of `directory` named `prefix` and a number.
fn child_named(directory: &Path, prefix: &str) -> Option<String> {
    let mut names: Vec<String> = std::fs::read_dir(directory)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| {
            name.strip_prefix(prefix).is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
        .collect();
    names.sort();
    names.into_iter().next()
}

/// Whether this process may use a device node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum NodeAccess {
    Usable,
    Missing,
    /// Refused, with who may use it: `root:render 0660`.
    Denied {
        owner: String,
        /// The node's group, when that group may use it and this process is
        /// not in it.
        group: Option<NodeGroup>,
    },
    Unknown(String),
}

/// The group a user has to be in to use a device node.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct NodeGroup {
    pub name: String,
    /// The user was added to the group after this session began.
    pub user_is_listed: bool,
}

/// Whether a library is where programs of this host load libraries from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum LibraryPresence {
    Installed,
    Missing,
    Unknown(String),
}

/// The questions the access checks ask the host. Tests answer them from
/// recorded facts.
pub(crate) trait LinuxHost {
    fn node_access(&self, node: &str) -> NodeAccess;
    /// Whether the host has the file `path`.
    fn has_file(&self, path: &str) -> bool;
    /// Whether any library of `names` is installed.
    fn library(&self, names: &[&str]) -> LibraryPresence;
    /// Whether Intel's i915 driver reports memory on the device itself.
    fn i915_has_device_memory(&self, render_node: &str) -> Result<bool, String>;
    /// The drivers this kernel has for a device with this `modalias`.
    fn drivers_for(&self, modalias: &str) -> Result<Vec<String>, String>;
    /// How this computer reaches a GPU that the PCI list does not show.
    fn gpu_beside_pci(&self) -> Option<String>;
}

/// The host Pumas runs on.
pub(crate) struct ThisHost;

impl LinuxHost for ThisHost {
    fn node_access(&self, node: &str) -> NodeAccess {
        node_access(Path::new(node))
    }

    fn has_file(&self, path: &str) -> bool {
        Path::new(path).exists()
    }

    fn library(&self, names: &[&str]) -> LibraryPresence {
        let cache = match std::fs::read(LOADER_CACHE) {
            Ok(cache) => cache,
            Err(error) => {
                return LibraryPresence::Unknown(format!("cannot read {LOADER_CACHE}: {error}"))
            }
        };
        let directories = LOADER_DIRECTORIES.iter().map(PathBuf::from);
        let found = find_library(&cache, directories, names);
        // Pumas's own search path may lead to a library that the engines it
        // starts, which do not get that path, cannot load.
        let own = std::env::var_os("LD_LIBRARY_PATH").unwrap_or_default();
        if matches!(found, LibraryPresence::Missing)
            && matches!(
                find_library(&[], std::env::split_paths(&own), names),
                LibraryPresence::Installed
            )
        {
            return LibraryPresence::Unknown("it is found through LD_LIBRARY_PATH only".into());
        }
        found
    }

    fn i915_has_device_memory(&self, render_node: &str) -> Result<bool, String> {
        static GATE: ProbeGate = ProbeGate::new(Duration::from_secs(5), PAUSE_AFTER_TIMEOUT);
        let node = format!("/dev/dri/{render_node}");
        GATE.run(|attempt| call_within(attempt, move || i915::has_device_memory(Path::new(&node))))
            .map_err(|failure| failure.describe("the i915 driver's memory query"))?
    }

    fn drivers_for(&self, modalias: &str) -> Result<Vec<String>, String> {
        let read = |path: &Path| {
            std::fs::read_to_string(path)
                .map_err(|error| format!("cannot read {}: {error}", path.display()))
        };
        let release = read(Path::new("/proc/sys/kernel/osrelease"))?;
        let modules = Path::new("/lib/modules").join(release.trim());
        Ok(drivers_for(
            &read(&modules.join("modules.alias"))?,
            modalias,
        ))
    }

    fn gpu_beside_pci(&self) -> Option<String> {
        gpu_beside_pci(Path::new("/dev/dxg"), Path::new("/sys/class/drm"))
    }
}

/// The drivers that `aliases`, the kernel's `modules.alias`, names for
/// `modalias`. Its PCI patterns use no wildcard but `*`.
pub(super) fn drivers_for(aliases: &str, modalias: &str) -> Vec<String> {
    aliases
        .lines()
        .filter_map(|line| {
            let (pattern, driver) = line.strip_prefix("alias ")?.rsplit_once(' ')?;
            (pattern.starts_with("pci:") && matches(pattern, modalias)).then(|| driver.to_owned())
        })
        .collect()
}

/// Whether `text` fits `pattern`, in which `*` stands for any text.
fn matches(pattern: &str, text: &str) -> bool {
    let Some((first, rest)) = pattern.split_once('*') else {
        return pattern == text;
    };
    let Some(mut text) = text.strip_prefix(first) else {
        return false;
    };
    let (middle, last) = rest.rsplit_once('*').unwrap_or(("", rest));
    for part in middle.split('*') {
        match text.find(part) {
            Some(at) => text = &text[at + part.len()..],
            None => return false,
        }
    }
    text.ends_with(last)
}

/// WSL has one gate to every GPU of the Windows computer, and the boards of
/// ARM computers have GPUs that are on no PCI bus.
fn gpu_beside_pci(wsl_gate: &Path, drm: &Path) -> Option<String> {
    if wsl_gate.exists() {
        return Some(
            "WSL does not say which GPUs the Windows computer has; only NVIDIA's own tools do"
                .into(),
        );
    }
    let mut nodes: Vec<String> = std::fs::read_dir(drm)
        .ok()?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.starts_with("renderD"))
        .filter(|name| {
            let named = |link: &str| {
                let target = std::fs::canonicalize(drm.join(name).join(link)).ok()?;
                Some(target.file_name()?.to_string_lossy().into_owned())
            };
            // Two kinds of node are no GPU beside PCI all the same: the
            // partitions of a large AMD card, and a virtual machine's screen.
            named("device/subsystem").is_some_and(|bus| bus != "pci" && bus != "virtio")
                && !named("device").is_some_and(|device| device.starts_with("amdgpu_xcp"))
        })
        .collect();
    nodes.sort();
    (!nodes.is_empty()).then(|| {
        format!(
            "Pumas does not read GPUs that are not on the PCI bus yet ({})",
            nodes.join(", ")
        )
    })
}

fn node_access(node: &Path) -> NodeAccess {
    use rustix::fs::Access;
    use std::os::unix::fs::MetadataExt;
    match rustix::fs::access(node, Access::READ_OK | Access::WRITE_OK) {
        Ok(()) => NodeAccess::Usable,
        Err(rustix::io::Errno::NOENT) => NodeAccess::Missing,
        Err(rustix::io::Errno::ACCESS | rustix::io::Errno::PERM) => {
            let metadata = match std::fs::metadata(node) {
                Ok(metadata) => metadata,
                Err(error) => return NodeAccess::Unknown(error.to_string()),
            };
            denied(
                &DeniedNode {
                    uid: metadata.uid(),
                    gid: metadata.gid(),
                    mode: metadata.mode() & 0o7777,
                },
                rustix::process::getuid().as_raw(),
                // NSS may know more users and groups than these files; then
                // the numbers stand in for the names.
                &std::fs::read_to_string("/etc/passwd").unwrap_or_default(),
                &std::fs::read_to_string("/etc/group").unwrap_or_default(),
            )
        }
        Err(error) => NodeAccess::Unknown(error.to_string()),
    }
}

struct DeniedNode {
    uid: u32,
    gid: u32,
    mode: u32,
}

fn denied(node: &DeniedNode, user: u32, passwd: &str, group: &str) -> NodeAccess {
    fn name_of(database: &str, id: u32) -> Option<(&str, &str)> {
        database.lines().find_map(|line| {
            let mut fields = line.splitn(4, ':');
            let (name, _, number) = (fields.next()?, fields.next()?, fields.next()?);
            (number.parse() == Ok(id)).then(|| (name, fields.next().unwrap_or_default()))
        })
    }
    let named = |found: Option<(&str, &str)>, id: u32| {
        found.map_or_else(|| id.to_string(), |(name, _)| name.to_owned())
    };
    let group_entry = name_of(group, node.gid);
    let group_name = named(group_entry, node.gid);
    let user_name = name_of(passwd, user).map(|(name, _)| name);
    NodeAccess::Denied {
        owner: format!(
            "{}:{group_name} {:04o}",
            named(name_of(passwd, node.uid), node.uid),
            node.mode
        ),
        group: (node.mode & 0o060 == 0o060).then(|| NodeGroup {
            user_is_listed: user_name.is_some_and(|user| {
                group_entry.is_some_and(|(_, members)| {
                    members.split(',').any(|member| member.trim() == user)
                })
            }),
            name: group_name,
        }),
    }
}

/// The dynamic loader's list of installed libraries.
const LOADER_CACHE: &str = "/etc/ld.so.cache";

/// Where the loader looks for a library that its cache does not list.
const LOADER_DIRECTORIES: [&str; 4] = ["/lib64", "/usr/lib64", "/lib", "/usr/lib"];

/// Look for any of `names` in the loader's `cache` and in `directories`. Only
/// a library this process could load counts: a 32-bit copy does not.
///
/// The library is not loaded: a vendor's driver may start threads or hang.
fn find_library(
    cache: &[u8],
    directories: impl Iterator<Item = PathBuf>,
    names: &[&str],
) -> LibraryPresence {
    // The cache holds each library's full path as a NUL-terminated string.
    let listed = cache
        .split(|byte| *byte == 0)
        .filter(|text| text.first() == Some(&b'/'))
        .filter_map(|text| std::str::from_utf8(text).ok())
        .map(PathBuf::from)
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| names.contains(&name))
        });
    let default = directories.flat_map(|directory| {
        names
            .iter()
            .map(move |name| directory.join(name))
            .collect::<Vec<_>>()
    });
    if listed.chain(default).any(|path| is_native_library(&path)) {
        LibraryPresence::Installed
    } else {
        LibraryPresence::Missing
    }
}

/// Whether `path` is an ELF file of this process's word size.
fn is_native_library(path: &Path) -> bool {
    use std::io::Read;
    const ELF_CLASS: u8 = if cfg!(target_pointer_width = "64") {
        2
    } else {
        1
    };
    let mut header = [0; 5];
    std::fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut header))
        .is_ok_and(|()| header == [0x7f, b'E', b'L', b'F', ELF_CLASS])
}

/// The i915 kernel driver's memory query (`include/uapi/drm/i915_drm.h`).
#[allow(unsafe_code)]
mod i915 {
    use std::os::fd::AsRawFd;
    use std::path::Path;

    /// `DRM_IOWR(DRM_COMMAND_BASE + DRM_I915_QUERY, struct drm_i915_query)`:
    /// read and write, 16 bytes, type `d`, number 0x40 + 0x39.
    const DRM_IOCTL_I915_QUERY: u32 = (3 << 30) | (16 << 16) | ((b'd' as u32) << 8) | 0x79;
    const DRM_I915_QUERY_MEMORY_REGIONS: u64 = 4;
    /// `struct drm_i915_query_memory_regions` before its regions.
    const HEADER: usize = 16;
    /// `struct drm_i915_memory_region_info`.
    const REGION: usize = 88;
    /// `I915_MEMORY_CLASS_DEVICE`.
    const CLASS_DEVICE: u16 = 1;

    /// `struct drm_i915_query_item`
    #[repr(C)]
    struct QueryItem {
        query_id: u64,
        length: i32,
        flags: u32,
        data_ptr: u64,
    }

    /// `struct drm_i915_query`
    #[repr(C)]
    struct Query {
        num_items: u32,
        flags: u32,
        items_ptr: u64,
    }

    pub(super) fn has_device_memory(render_node: &Path) -> Result<bool, String> {
        let device = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(render_node)
            .map_err(|error| format!("cannot open {}: {error}", render_node.display()))?;
        // With no buffer the driver answers how long its answer is.
        let length = query(&device, &mut [])?;
        let mut answer = vec![0_u64; length.div_ceil(8)];
        query(&device, &mut answer)?;
        let bytes: Vec<u8> = answer.into_iter().flat_map(u64::to_ne_bytes).collect();
        regions_include_device_memory(&bytes)
            .ok_or_else(|| "the i915 driver's memory answer has another form".to_owned())
    }

    fn query(device: &std::fs::File, buffer: &mut [u64]) -> Result<usize, String> {
        let mut item = QueryItem {
            query_id: DRM_I915_QUERY_MEMORY_REGIONS,
            length: i32::try_from(buffer.len() * 8).map_err(|error| error.to_string())?,
            flags: 0,
            data_ptr: if buffer.is_empty() {
                0
            } else {
                buffer.as_mut_ptr() as u64
            },
        };
        let mut request = Query {
            num_items: 1,
            flags: 0,
            items_ptr: std::ptr::from_mut(&mut item) as u64,
        };
        // SAFETY: The request names one item, which lives through the call, and
        // the item names a writable buffer of exactly `length` bytes, or none.
        // The driver writes no more than that. Both structs have the C layout
        // of the kernel's interface.
        let result = unsafe {
            libc::ioctl(
                device.as_raw_fd(),
                DRM_IOCTL_I915_QUERY as _,
                std::ptr::from_mut(&mut request),
            )
        };
        if result != 0 {
            return Err(format!(
                "the i915 driver does not answer its memory query: {}",
                std::io::Error::last_os_error()
            ));
        }
        // A negative length is the error of this one item.
        usize::try_from(item.length).map_err(|_| {
            format!(
                "the i915 driver does not answer its memory query: {}",
                std::io::Error::from_raw_os_error(-item.length)
            )
        })
    }

    /// Whether a `struct drm_i915_query_memory_regions` lists memory on the
    /// device; `None` when it is cut short or lists nothing.
    pub(super) fn regions_include_device_memory(answer: &[u8]) -> Option<bool> {
        let count = u32::from_ne_bytes(answer.get(..4)?.try_into().ok()?) as usize;
        let (regions, _) = answer
            .get(HEADER..)?
            .get(..count.checked_mul(REGION)?)?
            .as_chunks::<REGION>();
        (count > 0).then(|| {
            regions
                .iter()
                .any(|region| u16::from_ne_bytes([region[0], region[1]]) == CLASS_DEVICE)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_driver_is_found_by_the_pattern_of_its_devices() {
        for (pattern, text, fits) in [
            ("ab", "ab", true),
            ("ab", "abc", false),
            ("a*", "a", true),
            ("a*b", "abxb", true),
            ("a*b", "abx", false),
            ("a*b*c*", "aXbYcZ", true),
            ("a*b*c*", "aXcYbZ", false),
            ("x*", "a", false),
        ] {
            assert_eq!(matches(pattern, text), fits, "{pattern} {text}");
        }
        // Lines of Linux 7.0's modules.alias.
        let aliases = "# Aliases extracted from modules themselves.\n\
            alias pci:v00001022d00001502sv*sd*bc*sc*i* amdxdna\n\
            alias pci:v00008086d0000AD1Dsv*sd*bc*sc*i* intel_vpu\n\
            alias fs-xfs xfs\n";
        let modalias = "pci:v00008086d0000AD1Dsv000017AAsd00003D6Cbc12sc00i00";
        assert_eq!(drivers_for(aliases, modalias), ["intel_vpu"]);
        assert!(drivers_for(aliases, "pci:v000010DEd00002C58sv0sd0bc03sc00i00").is_empty());
    }

    #[test]
    fn a_gpu_that_is_not_on_the_pci_bus_is_noticed() {
        let root = tempfile::tempdir().unwrap();
        let (gate, drm) = (root.path().join("dxg"), root.path().join("drm"));
        assert_eq!(gpu_beside_pci(&gate, &drm), None);
        let node = |name: &str, bus: &str, device: &str| {
            let bus = root.path().join("bus").join(bus);
            let device = root.path().join("devices").join(device);
            std::fs::create_dir_all(&bus).unwrap();
            std::fs::create_dir_all(&device).unwrap();
            std::fs::create_dir_all(drm.join(name)).unwrap();
            std::os::unix::fs::symlink(bus, device.join("subsystem")).unwrap();
            std::os::unix::fs::symlink(device, drm.join(name).join("device")).unwrap();
        };
        node("renderD128", "pci", "0000:01:00.0");
        node("card1", "platform", "simple-framebuffer.0");
        node("renderD130", "platform", "amdgpu_xcp_1");
        node("renderD131", "virtio", "virtio0");
        assert_eq!(gpu_beside_pci(&gate, &drm), None);
        node("renderD129", "platform", "fd940000.gpu");
        assert!(gpu_beside_pci(&gate, &drm)
            .unwrap()
            .contains("(renderD129)"));
        std::fs::write(&gate, "").unwrap();
        assert!(gpu_beside_pci(&gate, &drm).unwrap().contains("WSL"));
    }

    #[test]
    fn a_denied_node_names_its_owner_and_the_group_to_join() {
        let passwd =
            "root:x:0:0:root:/root:/bin/bash\nsomeone:x:1000:1000::/home/someone:/bin/sh\n";
        let node = DeniedNode {
            uid: 0,
            gid: 992,
            mode: 0o660,
        };
        let group = |listed| NodeGroup {
            name: "render".into(),
            user_is_listed: listed,
        };
        assert_eq!(
            denied(&node, 1000, passwd, "root:x:0:\nrender:x:992:\n"),
            NodeAccess::Denied {
                owner: "root:render 0660".into(),
                group: Some(group(false)),
            }
        );
        // Added to the group, but this session began before that.
        assert_eq!(
            denied(&node, 1000, passwd, "render:x:992:other,someone\n"),
            NodeAccess::Denied {
                owner: "root:render 0660".into(),
                group: Some(group(true)),
            }
        );
        // No group may use it, and nobody has a name.
        let private = DeniedNode {
            mode: 0o600,
            ..node
        };
        assert_eq!(
            denied(&private, 1000, "", ""),
            NodeAccess::Denied {
                owner: "0:992 0600".into(),
                group: None,
            }
        );
    }

    #[test]
    fn a_node_is_usable_or_missing() {
        let dir = tempfile::tempdir().unwrap();
        let node = dir.path().join("accel0");
        assert_eq!(node_access(&node), NodeAccess::Missing);
        std::fs::write(&node, "").unwrap();
        assert_eq!(node_access(&node), NodeAccess::Usable);
    }

    #[test]
    fn a_library_counts_only_when_this_process_could_load_it() {
        let dir = tempfile::tempdir().unwrap();
        let (cached, default) = (dir.path().join("cached"), dir.path().join("default"));
        std::fs::create_dir(&cached).unwrap();
        std::fs::create_dir(&default).unwrap();
        let cache = format!(
            "glibc-ld.so.cache1.1\0junk\0{}\0",
            cached.join("libdriver.so.1").display()
        );
        let find = |name: &str| {
            find_library(
                cache.as_bytes(),
                [default.clone()].into_iter(),
                &["libother.so.1", name],
            )
        };
        let native = std::fs::read(std::env::current_exe().unwrap()).unwrap()[..64].to_vec();
        let mut foreign = native.clone();
        foreign[4] = if native[4] == 2 { 1 } else { 2 };

        assert_eq!(find("libdriver.so.1"), LibraryPresence::Missing);
        std::fs::write(cached.join("libdriver.so.1"), foreign).unwrap();
        assert_eq!(find("libdriver.so.1"), LibraryPresence::Missing);
        std::fs::write(cached.join("libdriver.so.1"), &native).unwrap();
        assert_eq!(find("libdriver.so.1"), LibraryPresence::Installed);
        assert_eq!(find("libdriver.so"), LibraryPresence::Missing);
        std::fs::write(default.join("libdriver.so"), &native).unwrap();
        assert_eq!(find("libdriver.so"), LibraryPresence::Installed);
    }

    #[test]
    fn i915_regions_tell_a_card_from_built_in_graphics() {
        let answer = |classes: &[u16]| {
            let mut bytes = (classes.len() as u32).to_ne_bytes().to_vec();
            bytes.resize(16, 0);
            for class in classes {
                let mut region = class.to_ne_bytes().to_vec();
                region.resize(88, 0);
                bytes.extend(region);
            }
            bytes
        };
        let read = i915::regions_include_device_memory;
        assert_eq!(read(&answer(&[0])), Some(false));
        assert_eq!(read(&answer(&[0, 1])), Some(true));
        assert_eq!(read(&answer(&[])), None);
        assert_eq!(read(&answer(&[0, 1])[..100]), None, "cut short");
        assert_eq!(read(&[]), None);
    }
}
