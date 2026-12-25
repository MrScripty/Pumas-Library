//! The AMD GPUs of this host, by their LLVM target (`gfx1100`), for any
//! runtime that publishes builds per AMD target (ADR 0015).
//!
//! On Linux the kernel's KFD topology lists each GPU node with its
//! `gfx_target_version` (`/sys/class/kfd/kfd/topology/nodes/*/properties`),
//! the same source ROCm's own tools and Strata's setup read. CPU nodes report
//! 0 and are left out. Other platforms report none yet: Windows needs the
//! HIP SDK or the driver's own interface to name a card's target, and Pumas
//! reads neither.

/// The KFD topology's node folder.
const KFD_NODES: &str = "/sys/class/kfd/kfd/topology/nodes";

/// Whether the host has an AMD GPU compute device (`/dev/kfd`, the ROCm
/// kernel driver's device), whatever its target. Linux only.
pub fn compute_device_present() -> bool {
    cfg!(target_os = "linux") && std::path::Path::new("/dev/kfd").exists()
}

/// The LLVM target of each AMD GPU of this host, in node order, read once per
/// process (a new card needs a restart, as the NVIDIA facts do). Empty with no
/// AMD GPU, or on a platform Pumas cannot read them on.
pub fn gfx_targets() -> &'static [String] {
    static TARGETS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    TARGETS.get_or_init(|| {
        if cfg!(target_os = "linux") {
            read_kfd_nodes(std::path::Path::new(KFD_NODES))
        } else {
            Vec::new()
        }
    })
}

/// The targets of the GPU nodes under `nodes`, in node number order.
pub fn read_kfd_nodes(nodes: &std::path::Path) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(nodes) else {
        return Vec::new();
    };
    let mut found: Vec<(u32, String)> = entries
        .filter_map(|entry| {
            let entry = entry.ok()?;
            let node: u32 = entry.file_name().to_str()?.parse().ok()?;
            let properties = std::fs::read_to_string(entry.path().join("properties")).ok()?;
            Some((node, gfx_target(&properties)?))
        })
        .collect();
    found.sort();
    found.into_iter().map(|(_, target)| target).collect()
}

/// The target a KFD node's `properties` names, `None` for a CPU node (0) or
/// a node without one.
pub fn gfx_target(properties: &str) -> Option<String> {
    let version: u32 = properties.lines().find_map(|line| {
        let (key, value) = line.split_once(char::is_whitespace)?;
        (key == "gfx_target_version")
            .then(|| value.trim().parse().ok())
            .flatten()
    })?;
    gfx_name(version)
}

/// The LLVM name of a `gfx_target_version` (major * 10000 + minor * 100 +
/// stepping): 110000 is `gfx1100`, 90010 `gfx90a`. Minor and stepping are
/// one hexadecimal digit each in the name.
pub fn gfx_name(version: u32) -> Option<String> {
    let (major, minor, stepping) = (version / 10000, version / 100 % 100, version % 100);
    (major > 0 && minor < 16 && stepping < 16).then(|| format!("gfx{major}{minor:x}{stepping:x}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kfd_target_versions_name_their_llvm_targets() {
        assert_eq!(gfx_name(110000).as_deref(), Some("gfx1100"));
        assert_eq!(gfx_name(110501).as_deref(), Some("gfx1151"));
        assert_eq!(gfx_name(120001).as_deref(), Some("gfx1201"));
        assert_eq!(gfx_name(100300).as_deref(), Some("gfx1030"));
        assert_eq!(gfx_name(90010).as_deref(), Some("gfx90a"));
        assert_eq!(gfx_name(90006).as_deref(), Some("gfx906"));
        assert_eq!(gfx_name(0), None);
        assert_eq!(gfx_name(91700), None);
    }

    #[test]
    fn gpu_nodes_are_read_in_order_and_cpu_nodes_left_out() {
        let nodes = tempfile::tempdir().unwrap();
        for (node, version) in [("0", 0), ("2", 120001), ("1", 110000)] {
            let dir = nodes.path().join(node);
            std::fs::create_dir(&dir).unwrap();
            std::fs::write(
                dir.join("properties"),
                format!("cpu_cores_count 0\nsimd_count 192\ngfx_target_version {version}\n"),
            )
            .unwrap();
        }
        std::fs::create_dir(nodes.path().join("not-a-node")).unwrap();
        assert_eq!(read_kfd_nodes(nodes.path()), ["gfx1100", "gfx1201"]);
        assert!(read_kfd_nodes(&nodes.path().join("missing")).is_empty());
    }
}
