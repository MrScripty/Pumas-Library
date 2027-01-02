//! The report from recorded and documented readings.
//!
//! `fixtures/recorded-*.json` are recordings of real computers. Every other
//! reading here is written by hand from the vendors' and the kernel's
//! documentation and has never been seen on real hardware by these tests.

use super::*;

const GIB: u64 = 1 << 30;
const MEMORY: HostMemory = HostMemory {
    used: 24 * GIB,
    total: 64 * GIB,
};

/// Written from the field list of `nvidia-smi --help-query-gpu`.
fn smi_line(index: u32, address: &str, [used, free, total]: [&str; 3]) -> String {
    format!(
        "{index}, GPU-0{index}, {address}, 595.84, 3, 41, {used}, {free}, {total}, \
         NVIDIA Test {index}\n"
    )
}

fn cuda(devices: &[(&str, bool)]) -> CudaReading {
    CudaReading::Driver {
        version: Some("13.2".into()),
        devices: Ok(devices
            .iter()
            .map(|(address, integrated)| CudaDevice {
                pci_bus_id: Some((*address).into()),
                compute_capability: (12, 0),
                integrated: Some(*integrated),
            })
            .collect()),
    }
}

fn no_cuda() -> CudaReading {
    CudaReading::Missing(AccessReason::new(
        AccessReasonCode::UserSpaceDriverMissing,
        "NVIDIA's CUDA driver (libcuda.so.1) is not installed",
    ))
}

fn readings(
    system: SystemReading,
    nvidia: Result<&str, ProbeFailure>,
    cuda: CudaReading,
) -> Readings {
    Readings {
        observed_at: "2027-01-02T10:00:00Z".into(),
        memory: MEMORY,
        system,
        nvidia: nvidia.map(nvidia_smi::parse),
        cuda,
    }
}

fn windows() -> SystemReading {
    SystemReading::NotRead { system: "windows" }
}

/// What holds for every report: each pool a device names exists, no device's
/// bytes are in two pools, and a device that cannot be used says why.
fn check(report: &AcceleratorReport) {
    let mut ids: Vec<_> = report.pools.iter().map(|pool| &pool.id).collect();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), report.pools.len(), "one entry per pool");
    assert_eq!(report.pools[0].id, HOST_POOL_ID);
    for device in &report.devices {
        for memory in &device.memory {
            assert!(report.pool(&memory.pool).is_some(), "{}", device.id);
            assert_eq!(
                memory.role == MemoryRole::Shared,
                memory.pool == HOST_POOL_ID,
                "{}: only the system memory is shared",
                device.id
            );
        }
        assert_eq!(device.memory.is_empty(), device.memory_note.is_some());
        let access = device.backends.iter().map(|backend| &backend.access);
        for access in access.chain([&device.access]) {
            assert_eq!(
                access.state == AccessState::Accessible,
                access.reasons.is_empty(),
                "{}: {access:?}",
                device.id
            );
        }
    }
    for probe in &report.probes {
        assert!(
            probe.state != ProbeState::Unavailable || probe.reason.is_some(),
            "{probe:?}"
        );
    }
}

#[test]
fn pci_addresses_are_equal_however_a_tool_prints_them() {
    let address = PciAddress::parse("0000:02:00.0").unwrap();
    assert_eq!(PciAddress::parse("00000000:02:00.0"), Some(address));
    assert_eq!(address.to_string(), "0000:02:00.0");
    let vmd = PciAddress::parse("10000:E1:00.0").unwrap();
    assert_eq!(vmd.to_string(), "10000:e1:00.0");
    for text in [
        "",
        "02:00.0",
        "0000:02:00",
        "0000:02:00.0:1.0",
        "0000:zz:00.0",
    ] {
        assert_eq!(PciAddress::parse(text), None, "{text:?}");
    }
}

#[test]
fn a_reading_keeps_the_gpus_it_can_read() {
    let reading = nvidia_smi::parse(
        "0, GPU-00, 00000000:02:00.0, 595.84, 82, 55, 3350, 20609, 24463, NVIDIA Card, With Commas\n\
         Unable to determine the device handle for GPU1: 0000:03:00.0: Unknown Error\n\
         2, GPU-02, 00000000:04:00.0, 595.84, [N/A], [N/A], [N/A], [N/A], [N/A], NVIDIA GB10\n\
         3, GPU-03, 00000000:05:00.0, 595.84, 0, 30, [Unknown Error], [Unknown Error], [Unknown Error], \
         NVIDIA X\n",
    );
    assert_eq!(reading.unread_lines, [2]);
    let [card, shared, broken] = reading.gpus.as_slice() else {
        panic!("{reading:?}");
    };
    assert_eq!(card.name, "NVIDIA Card, With Commas");
    assert_eq!(card.utilization_percent, Some(82.0));
    assert_eq!(card.temperature_celsius, Some(55.0));
    assert_eq!(
        card.memory,
        NvidiaMemory::Bytes {
            used: 3350 << 20,
            free: 20609 << 20,
            total: 24463 << 20
        }
    );
    assert_eq!(shared.memory, NvidiaMemory::NotSupported);
    assert_eq!(shared.utilization_percent, None);
    assert_eq!(broken.memory, NvidiaMemory::Unreadable);

    for nothing in ["", "\n", "No devices were found\n"] {
        assert_eq!(nvidia_smi::parse(nothing), NvidiaReading::default());
    }
}

#[test]
fn windows_shows_nvidia_gpus_and_says_that_others_are_not_looked_for() {
    let line = smi_line(0, "00000000:01:00.0", ["1024", "15000", "16384"]);
    let report = report(readings(
        windows(),
        Ok(&line),
        cuda(&[("0000:01:00.0", false)]),
    ));
    check(&report);
    let gpu = report.device("pci:0000:01:00.0").unwrap();
    assert_eq!(gpu.name, "NVIDIA Test 0");
    assert_eq!(gpu.access.state, AccessState::Accessible);
    let pool = report.pool("local:pci:0000:01:00.0").unwrap();
    assert_eq!(
        (pool.total_bytes, pool.free_bytes),
        (Some(16 * GIB), Some(15000 << 20)),
        "what the driver keeps for itself is not free"
    );
    // Built-in graphics may be there too.
    assert_eq!(report.topology, AcceleratorTopology::Unknown);
    assert!(report.probes[0]
        .reason
        .as_ref()
        .unwrap()
        .contains("windows"));
}

#[test]
fn a_failed_probe_is_never_read_as_no_device() {
    for failure in [
        ProbeFailure::Missing,
        ProbeFailure::TimedOut,
        ProbeFailure::Failed("couldn't communicate with the NVIDIA driver".into()),
    ] {
        let report = report(readings(windows(), Err(failure), no_cuda()));
        check(&report);
        assert!(report.devices.is_empty());
        assert_eq!(report.topology, AcceleratorTopology::Unknown);
        assert!(report
            .probes
            .iter()
            .all(|probe| probe.state == ProbeState::Unavailable));
    }
    let none = report(readings(
        windows(),
        Ok("No devices were found\n"),
        cuda(&[]),
    ));
    assert_eq!(none.probes[1].state, ProbeState::NoneFound);
    let unread = report(readings(windows(), Ok("something else\n"), cuda(&[])));
    assert_eq!(unread.probes[1].state, ProbeState::Unavailable);
}

#[test]
fn a_gpu_that_the_cuda_driver_gives_no_address_for_is_mentioned() {
    let mut reading = cuda(&[("0000:01:00.0", false), ("none", false)]);
    let mixed = report(readings(windows(), Err(ProbeFailure::Missing), reading));
    check(&mixed);
    assert_eq!(mixed.devices.len(), 1);
    assert_eq!(mixed.probes[2].state, ProbeState::Found);
    assert!(mixed.probes[2].reason.is_some());

    reading = cuda(&[("none", true)]);
    let unplaced = report(readings(windows(), Err(ProbeFailure::Missing), reading));
    check(&unplaced);
    assert_eq!(unplaced.probes[2].state, ProbeState::Unavailable);
}

#[test]
fn memory_that_could_not_be_read_is_absent_and_not_zero() {
    let report = report(Readings {
        memory: HostMemory { used: 0, total: 0 },
        ..readings(windows(), Ok(""), cuda(&[]))
    });
    assert_eq!(report.pools[0].total_bytes, None);
    assert_eq!(report.pools[0].free_bytes, None);
    let json = serde_json::to_value(&report).unwrap();
    assert_eq!(
        json["pools"][0],
        serde_json::json!({"id": "host", "kind": "host"})
    );
}

/// The shape the Apple Silicon step fills in: one pool, and a limit that only
/// has to be added to the device's use of it.
#[test]
fn apple_silicon_has_one_pool_that_both_devices_share() {
    let mut report = report(readings(
        SystemReading::AppleSilicon,
        Err(ProbeFailure::Missing),
        no_cuda(),
    ));
    check(&report);
    assert_eq!(report.topology, AcceleratorTopology::Unified);
    assert_eq!(report.pools.len(), 1);
    assert_eq!(report.probes.len(), 1, "no NVIDIA tool is asked on a Mac");
    let ids: Vec<_> = report.devices.iter().map(|device| &device.id).collect();
    assert_eq!(ids, ["apple:gpu", "apple:ane"]);

    report.devices[0].memory[0].limit_bytes = Some(48 * GIB);
    let json = serde_json::to_string(&report).unwrap();
    assert_eq!(
        serde_json::from_str::<AcceleratorReport>(&json).unwrap(),
        report
    );
}

#[test]
fn a_report_of_a_later_pumas_still_reads() {
    let report: AcceleratorReport = serde_json::from_value(serde_json::json!({
        "observed_at": "2028-01-01T00:00:00Z",
        "topology": "clustered",
        "pools": [{"id": "host", "kind": "host", "speed": 7}],
        "devices": [{
            "id": "pci:0000:01:00.0", "kind": "tpu", "vendor": "0x1e52", "name": "New",
            "memory": [], "sources": [],
            "backends": [{"api": "new-api", "access": {"state": "unknown", "reasons": [
                {"code": "new_code", "detail": "words"}]}}],
            "access": {"state": "unknown"}
        }],
        "probes": []
    }))
    .unwrap();
    assert_eq!(report.devices[0].backends[0].api, "new-api");
}

/// Reads the computer the tests run on, whatever it has.
#[test]
fn this_computer_gives_a_consistent_report() {
    let report = read_report(MEMORY);
    // Shown with `--nocapture`, as the record of a real reading.
    println!("{}", serde_json::to_string_pretty(&report).unwrap());
    check(&report);
}

#[cfg(target_os = "linux")]
mod linux_hosts {
    use super::*;
    use crate::system::accelerators::linux::{
        drivers_for, scan_pci, LibraryPresence, LinuxHost, NodeAccess, NodeGroup, PciScan,
    };
    use serde::Deserialize;
    use std::collections::HashMap;
    use std::path::Path;

    fn codes(access: &DeviceAccess) -> Vec<&str> {
        access
            .reasons
            .iter()
            .map(|reason| reason.code.as_str())
            .collect()
    }

    /// One computer, as the probes would read it.
    #[derive(Deserialize)]
    struct Computer {
        provenance: String,
        pci: Vec<Pci>,
        nodes: HashMap<String, Node>,
        libraries: Vec<String>,
        i915_device_memory: bool,
        nvidia_smi: String,
        cuda: Cuda,
        host_memory_total: u64,
    }

    #[derive(Clone, Deserialize)]
    struct Pci {
        address: String,
        class: String,
        vendor: String,
        device: String,
        driver: Option<String>,
        #[serde(default)]
        drm: Vec<String>,
        #[serde(default)]
        accel: Vec<String>,
        #[serde(default)]
        modalias: Option<String>,
    }

    #[derive(Clone, Deserialize)]
    #[serde(untagged)]
    enum Node {
        Usable(#[allow(dead_code)] String),
        Denied { owner: String, group: String },
    }

    #[derive(Deserialize)]
    struct Cuda {
        version: String,
        devices: Vec<CudaFixture>,
    }

    #[derive(Deserialize)]
    struct CudaFixture {
        pci_bus_id: String,
        compute_capability: (i32, i32),
        integrated: bool,
    }

    /// The facts behind the access checks. A node that is not listed is not
    /// there, and neither is a library.
    #[derive(Clone, Default)]
    struct Facts {
        nodes: HashMap<String, Node>,
        libraries: Vec<String>,
        files: Vec<String>,
        i915_device_memory: Option<bool>,
        /// The kernel's `modules.alias`, when it can be read.
        aliases: Option<String>,
        beside_pci: Option<String>,
    }

    impl LinuxHost for Facts {
        fn node_access(&self, node: &str) -> NodeAccess {
            match self.nodes.get(node) {
                None => NodeAccess::Missing,
                Some(Node::Usable(_)) => NodeAccess::Usable,
                Some(Node::Denied { owner, group }) => NodeAccess::Denied {
                    owner: owner.clone(),
                    group: Some(NodeGroup {
                        name: group.clone(),
                        user_is_listed: false,
                    }),
                },
            }
        }

        fn has_file(&self, path: &str) -> bool {
            self.files.iter().any(|file| file == path)
        }

        fn library(&self, names: &[&str]) -> LibraryPresence {
            if self
                .libraries
                .iter()
                .any(|name| names.contains(&name.as_str()))
            {
                LibraryPresence::Installed
            } else {
                LibraryPresence::Missing
            }
        }

        fn i915_has_device_memory(&self, _render_node: &str) -> Result<bool, String> {
            self.i915_device_memory
                .ok_or_else(|| "the i915 driver does not answer its memory query".into())
        }

        fn drivers_for(&self, modalias: &str) -> Result<Vec<String>, String> {
            let aliases = self.aliases.as_ref().ok_or("cannot read modules.alias")?;
            Ok(drivers_for(aliases, modalias))
        }

        fn gpu_beside_pci(&self) -> Option<String> {
            self.beside_pci.clone()
        }
    }

    /// Lay `functions` out as the kernel does and scan them.
    fn scan(functions: &[Pci]) -> PciScan {
        let root = tempfile::tempdir().unwrap();
        let (devices, drivers) = (root.path().join("devices"), root.path().join("drivers"));
        for function in functions {
            let path = devices.join(&function.address);
            std::fs::create_dir_all(&path).unwrap();
            for (name, value) in [
                ("class", &function.class),
                ("vendor", &function.vendor),
                ("device", &function.device),
            ] {
                std::fs::write(path.join(name), format!("{value}\n")).unwrap();
            }
            if let Some(modalias) = &function.modalias {
                std::fs::write(path.join("modalias"), modalias).unwrap();
            }
            if let Some(driver) = &function.driver {
                let target = drivers.join(driver);
                std::fs::create_dir_all(&target).unwrap();
                std::os::unix::fs::symlink(target, path.join("driver")).unwrap();
            }
            for (subsystem, nodes) in [("drm", &function.drm), ("accel", &function.accel)] {
                for node in nodes {
                    std::fs::create_dir_all(path.join(subsystem).join(node)).unwrap();
                }
            }
        }
        std::fs::create_dir_all(&devices).unwrap();
        scan_pci(&devices).unwrap()
    }

    fn pci(address: &str, class: &str, id: (&str, &str), driver: Option<&str>) -> Pci {
        Pci {
            address: address.into(),
            class: class.into(),
            vendor: id.0.into(),
            device: id.1.into(),
            driver: driver.map(Into::into),
            drm: vec!["card0".into(), "renderD128".into()],
            accel: Vec::new(),
            modalias: None,
        }
    }

    fn linux(functions: &[Pci], facts: &Facts) -> SystemReading {
        SystemReading::Linux {
            scan: Ok(scan(functions)),
            host: Box::new(facts.clone()),
        }
    }

    fn without_nvidia(functions: &[Pci], facts: &Facts) -> AcceleratorReport {
        let report = report(readings(
            linux(functions, facts),
            Err(ProbeFailure::Missing),
            no_cuda(),
        ));
        check(&report);
        report
    }

    fn usable(nodes: &[&str]) -> HashMap<String, Node> {
        nodes
            .iter()
            .map(|node| ((*node).into(), Node::Usable(String::new())))
            .collect()
    }

    fn recorded() -> (Computer, AcceleratorReport) {
        let computer: Computer =
            serde_json::from_str(include_str!("fixtures/recorded-arrow-lake-rtx-5090.json"))
                .unwrap();
        assert!(computer.provenance.starts_with("Recorded "));
        let facts = Facts {
            nodes: computer.nodes.clone(),
            libraries: computer.libraries.clone(),
            i915_device_memory: Some(computer.i915_device_memory),
            ..Facts::default()
        };
        let cuda = CudaReading::Driver {
            version: Some(computer.cuda.version.clone()),
            devices: Ok(computer
                .cuda
                .devices
                .iter()
                .map(|gpu| CudaDevice {
                    pci_bus_id: Some(gpu.pci_bus_id.clone()),
                    compute_capability: gpu.compute_capability,
                    integrated: Some(gpu.integrated),
                })
                .collect()),
        };
        let report = report(Readings {
            memory: HostMemory {
                used: 20 * GIB,
                total: computer.host_memory_total,
            },
            ..readings(linux(&computer.pci, &facts), Ok(&computer.nvidia_smi), cuda)
        });
        check(&report);
        (computer, report)
    }

    #[test]
    fn the_recorded_laptop_shows_its_gpu_graphics_and_npu() {
        let (computer, report) = recorded();
        let ids: Vec<_> = report
            .devices
            .iter()
            .map(|device| (device.id.as_str(), device.kind.as_str()))
            .collect();
        // Neither the bridges nor Intel's two signal processors, which share
        // a PCI class with AMD's NPUs, are devices.
        assert_eq!(
            ids,
            [
                ("pci:0000:00:02.0", "gpu"),
                ("pci:0000:00:0b.0", "npu"),
                ("pci:0000:02:00.0", "gpu"),
            ]
        );
        assert_eq!(report.topology, AcceleratorTopology::Mixed);

        let nvidia = report.device("pci:0000:02:00.0").unwrap();
        assert_eq!(nvidia.name, "NVIDIA GeForce RTX 5090 Laptop GPU");
        assert_eq!(nvidia.integrated, Some(false));
        assert_eq!(nvidia.access, DeviceAccess::accessible());
        let cuda = nvidia.backend(AcceleratorBackend::Cuda).unwrap();
        assert_eq!(cuda.ordinal, Some(0));
        assert_eq!(cuda.facts["compute_capability"], "12.0");
        assert_eq!(cuda.facts["cuda_version"], "13.2");
        assert_eq!(nvidia.sources, ["sysfs-pci", "nvidia-smi", "cuda-driver"]);

        let graphics = report.device("pci:0000:00:02.0").unwrap();
        assert_eq!(graphics.integrated, Some(true));
        assert_eq!(graphics.access.state, AccessState::Unknown);
        let sycl = graphics.backend(AcceleratorBackend::Sycl).unwrap();
        assert_eq!(codes(&sycl.access), ["user_space_driver_missing"]);

        assert_eq!(report.pools[1].free_bytes, Some(12412 << 20));

        // No byte is counted twice: the two Intel devices use the system's
        // pool and add none.
        assert_eq!(report.pools.len(), 2);
        assert_eq!(
            report.pools[0].total_bytes,
            Some(computer.host_memory_total)
        );
        for id in ["pci:0000:00:02.0", "pci:0000:00:0b.0"] {
            assert_eq!(report.device(id).unwrap().memory, [shared_host_memory()]);
        }
    }

    #[test]
    fn the_recorded_npu_says_why_it_cannot_be_used() {
        let (_, report) = recorded();
        let npu = report.device("pci:0000:00:0b.0").unwrap();
        assert_eq!(npu.name, "Intel NPU (8086:ad1d)");
        assert_eq!(npu.driver.as_deref(), Some("intel_vpu"));
        assert_eq!(npu.access.state, AccessState::NotAccessible);
        assert_eq!(
            codes(&npu.access),
            ["permission", "user_space_driver_missing"]
        );
        let details: Vec<_> = npu.access.reasons.iter().map(|r| &r.detail).collect();
        assert!(details[0].contains("/dev/accel/accel0 is root:render 0660"));
        assert!(details[0].contains("you are not in the group render"));
        assert!(details[1].contains("libze_intel_npu.so.1"));
        assert!(npu
            .access
            .reasons
            .iter()
            .all(|reason| reason.guidance.as_deref()
                == Some("https://github.com/intel/linux-npu-driver")));
    }

    /// Serials, UUIDs and host names would follow a report into a bug report.
    #[test]
    fn the_report_holds_nothing_that_names_this_one_computer() {
        let (computer, report) = recorded();
        assert!(computer.nvidia_smi.contains("GPU-00000000-"));
        let json = serde_json::to_string(&report).unwrap();
        assert!(!json.contains("GPU-"), "{json}");
    }

    /// Written from Intel's NPU driver guide: what remains once both reasons
    /// are gone is "not tried", not "works".
    #[test]
    fn an_npu_with_its_driver_installed_is_not_yet_proven() {
        let mut npu = pci(
            "0000:00:0b.0",
            "0x120000",
            ("0x8086", "0xad1d"),
            Some("intel_vpu"),
        );
        npu.drm.clear();
        npu.accel = vec!["accel0".into()];
        let mut facts = Facts {
            nodes: usable(&["/dev/accel/accel0"]),
            libraries: vec!["libze_intel_vpu.so.1".into()],
            ..Facts::default()
        };
        let report = without_nvidia(std::slice::from_ref(&npu), &facts);
        assert_eq!(report.devices[0].access.state, AccessState::Unknown);
        assert_eq!(codes(&report.devices[0].access), ["not_checked"]);
        assert_eq!(report.topology, AcceleratorTopology::None);

        // Its driver is there, but the device did not start.
        npu.accel.clear();
        facts.nodes.clear();
        let report = without_nvidia(&[npu], &facts);
        assert_eq!(codes(&report.devices[0].access), ["kernel_driver_missing"]);
    }

    /// Written from the PCI ids of an ASPEED management controller and of two
    /// NVIDIA cards.
    #[test]
    fn a_server_shows_both_cards_and_not_its_management_screen() {
        let card = |address| pci(address, "0x030200", ("0x10de", "0x2330"), Some("nvidia"));
        let functions = [
            pci(
                "0000:03:00.0",
                "0x030000",
                ("0x1a03", "0x2000"),
                Some("ast"),
            ),
            card("0000:17:00.0"),
            card("10000:e1:00.0"),
        ];
        let facts = Facts {
            nodes: usable(&["/dev/nvidiactl"]),
            ..Facts::default()
        };
        let output = smi_line(0, "00000000:17:00.0", ["1000", "80000", "81559"])
            + &smi_line(1, "00010000:E1:00.0", ["2000", "79000", "81559"]);
        // CUDA lists them in its own order, and hides the first.
        let report = report(readings(
            linux(&functions, &facts),
            Ok(&output),
            cuda(&[("10000:E1:00.0", false)]),
        ));
        check(&report);
        assert_eq!(report.topology, AcceleratorTopology::Discrete);
        let [hidden, offered] = report.devices.as_slice() else {
            panic!("{report:#?}");
        };
        let backend = |device: &AcceleratorDevice| {
            let cuda = device.backend(AcceleratorBackend::Cuda).unwrap();
            (cuda.ordinal, cuda.access.state)
        };
        assert_eq!(backend(hidden), (Some(0), AccessState::Unknown));
        assert!(hidden.access.reasons[0]
            .detail
            .contains("CUDA_VISIBLE_DEVICES"));
        assert_eq!(backend(offered), (Some(1), AccessState::Accessible));
        assert_eq!(offered.id, "pci:10000:e1:00.0");
        assert_eq!(report.pools.len(), 3);
    }

    /// Written from NVIDIA's DGX Spark notes: `nvidia-smi` has no memory
    /// figures for a GPU that uses the system's memory.
    #[test]
    fn a_gpu_without_memory_of_its_own_uses_the_system_pool() {
        let functions = [pci(
            "000f:01:00.0",
            "0x030200",
            ("0x10de", "0x2e12"),
            Some("nvidia"),
        )];
        let output = smi_line(0, "0000000F:01:00.0", ["[N/A]"; 3]);
        let report = report(readings(
            linux(&functions, &Facts::default()),
            Ok(&output),
            cuda(&[("000f:01:00.0", true)]),
        ));
        check(&report);
        assert_eq!(report.topology, AcceleratorTopology::Unified);
        assert_eq!(report.pools.len(), 1);
        assert_eq!(report.devices[0].memory, [shared_host_memory()]);
    }

    /// Written from the kernel's driver names.
    #[test]
    fn a_gpu_without_a_driver_that_computes_is_shown_with_the_reason() {
        for (id, driver) in [
            (("0x10de", "0x2c58"), None),
            (("0x10de", "0x2c58"), Some("vfio-pci")),
            (("0x1002", "0x6819"), Some("radeon")),
            (("0x8086", "0x7d67"), None),
        ] {
            let functions = [pci("0000:01:00.0", "0x030000", id, driver)];
            let report = without_nvidia(&functions, &Facts::default());
            let gpu = &report.devices[0];
            assert_eq!(gpu.access.state, AccessState::NotAccessible);
            assert_eq!(codes(&gpu.access), ["kernel_driver_missing"]);
            assert_eq!(report.topology, AcceleratorTopology::Unknown);
            assert_eq!(
                gpu.access.reasons[0].detail.contains("vfio-pci"),
                driver == Some("vfio-pci")
            );
        }
        // nouveau runs Vulkan, so only CUDA is refused.
        let functions = [pci(
            "0000:01:00.0",
            "0x030000",
            ("0x10de", "0x2684"),
            Some("nouveau"),
        )];
        let facts = Facts {
            libraries: vec!["libvulkan.so.1".into()],
            ..Facts::default()
        };
        let report = without_nvidia(&functions, &facts);
        let gpu = &report.devices[0];
        assert_eq!(gpu.access.state, AccessState::Unknown);
        let cuda = gpu.backend(AcceleratorBackend::Cuda).unwrap();
        assert_eq!(cuda.access.state, AccessState::NotAccessible);
    }

    /// Written from the amdgpu and amdxdna drivers' documentation.
    #[test]
    fn an_amd_computer_shows_its_graphics_and_npu() {
        let mut npu = pci(
            "0000:c6:00.1",
            "0x118000",
            ("0x1022", "0x17f0"),
            Some("amdxdna"),
        );
        npu.drm.clear();
        npu.accel = vec!["accel0".into()];
        let functions = [
            pci(
                "0000:c5:00.0",
                "0x030000",
                ("0x1002", "0x1586"),
                Some("amdgpu"),
            ),
            npu,
        ];
        let mut facts = Facts {
            nodes: usable(&["/dev/kfd", "/dev/dri/renderD128", "/dev/accel/accel0"]),
            ..Facts::default()
        };
        let report = without_nvidia(&functions, &facts);
        let [gpu, npu] = report.devices.as_slice() else {
            panic!("{report:#?}");
        };
        assert_eq!(gpu.access.state, AccessState::Accessible);
        // Until the AMD step reads it, where its memory is stays open.
        assert_eq!(gpu.integrated, None);
        assert_eq!(report.topology, AcceleratorTopology::Unknown);
        assert_eq!((npu.kind.as_str(), npu.vendor.as_str()), ("npu", "amd"));
        assert_eq!(npu.access.state, AccessState::Unknown);

        facts.nodes.insert(
            "/dev/kfd".into(),
            Node::Denied {
                owner: "root:render 0660".into(),
                group: "render".into(),
            },
        );
        let report = without_nvidia(&functions, &facts);
        let rocm = report.devices[0].backend(AcceleratorBackend::Rocm).unwrap();
        assert_eq!(rocm.access.state, AccessState::NotAccessible);
        assert_eq!(codes(&rocm.access), ["permission"]);

        // A container that was given neither node, and a kernel whose amdgpu
        // driver does not compute.
        facts.nodes.clear();
        facts.files = vec!["/sys/class/kfd".into()];
        let rocm_codes = |facts: &Facts| {
            let report = without_nvidia(&functions, facts);
            let rocm = report.devices[0].backend(AcceleratorBackend::Rocm).unwrap();
            codes(&rocm.access).join(" ")
        };
        assert_eq!(rocm_codes(&facts), "permission permission");
        facts.files.clear();
        assert_eq!(rocm_codes(&facts), "kernel_driver_missing permission");
    }

    /// Written from the kernel's `modules.alias` and PCI classes: without its
    /// driver an NPU looks like any other signal processor.
    #[test]
    fn an_npu_without_its_driver_is_still_an_npu() {
        let unbound = |address, class: &str, vendor: &str, device: &str| Pci {
            drm: Vec::new(),
            modalias: Some(format!(
                "pci:v0000{vendor}d0000{device}sv00001043sd00001234bc{}sc{}i00",
                &class[2..4],
                &class[4..6]
            )),
            ..pci(
                address,
                class,
                (&format!("0x{vendor}"), &format!("0x{device}")),
                None,
            )
        };
        let mut functions = [
            unbound("0000:00:0a.0", "0x118000", "8086", "AD0D"),
            unbound("0000:00:0b.0", "0x120000", "8086", "AD1D"),
            unbound("0000:c6:00.1", "0x118000", "1022", "1502"),
        ];
        let mut facts = Facts {
            aliases: Some(
                "alias pci:v00001022d00001502sv*sd*bc*sc*i* amdxdna\n\
                 alias pci:v00008086d0000AD1Dsv*sd*bc*sc*i* intel_vpu\n"
                    .into(),
            ),
            ..Facts::default()
        };
        let report = without_nvidia(&functions, &facts);
        let names: Vec<_> = report.devices.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["Intel NPU (8086:ad1d)", "AMD NPU (1022:1502)"]);
        for npu in &report.devices {
            assert_eq!(npu.kind, AcceleratorKind::Npu);
            assert_eq!(codes(&npu.access), ["kernel_driver_missing"]);
            assert!(npu.access.reasons[0].guidance.is_some());
        }

        // Held for a virtual machine.
        functions[1].driver = Some("vfio-pci".into());
        let report = without_nvidia(&functions, &facts);
        assert_eq!(report.devices[0].kind, AcceleratorKind::Npu);
        assert!(report.devices[0].access.reasons[0]
            .detail
            .contains("vfio-pci"));

        // Without the kernel's list, a doubt is not "no device".
        facts.aliases = None;
        let report = without_nvidia(&functions, &facts);
        assert_eq!(report.devices.len(), 1, "a processing accelerator stays");
        assert!(report.probes[0]
            .reason
            .as_ref()
            .unwrap()
            .contains("is an NPU"));
    }

    #[test]
    fn a_gpu_that_nobody_can_place_is_not_no_gpu() {
        let of = |cuda| {
            report(readings(
                linux(&[], &Facts::default()),
                Err(ProbeFailure::Missing),
                cuda,
            ))
        };
        assert_eq!(of(no_cuda()).topology, AcceleratorTopology::None);
        let unplaced = of(cuda(&[("none", true)]));
        check(&unplaced);
        assert!(unplaced.devices.is_empty());
        assert_eq!(unplaced.topology, AcceleratorTopology::Unknown);
    }

    /// Written from Moore Threads' PCI vendor id and driver name.
    #[test]
    fn a_moore_threads_card_is_listed() {
        for (driver, state) in [
            (Some("mtgpu"), AccessState::Unknown),
            (None, AccessState::NotAccessible),
        ] {
            let functions = [pci(
                "0000:01:00.0",
                "0x030000",
                ("0x1ed5", "0x0327"),
                driver,
            )];
            let report = without_nvidia(&functions, &Facts::default());
            assert_eq!(report.devices[0].vendor, "moore-threads");
            assert_eq!(report.devices[0].access.state, state);
            assert_eq!(report.topology, AcceleratorTopology::Unknown);
        }
    }

    /// Written from the loader's behaviour in a container without the
    /// vendor's tools: every reason counts, not only the first.
    #[test]
    fn a_refused_node_does_not_hide_a_missing_driver_library() {
        let functions = [pci(
            "0000:01:00.0",
            "0x030000",
            ("0x10de", "0x2684"),
            Some("nvidia"),
        )];
        let mut facts = Facts {
            nodes: HashMap::from([(
                "/dev/nvidiactl".into(),
                Node::Denied {
                    owner: "root:video 0660".into(),
                    group: "video".into(),
                },
            )]),
            ..Facts::default()
        };
        let cuda_codes = |facts: &Facts| {
            let report = without_nvidia(&functions, facts);
            let cuda = report.devices[0].backend(AcceleratorBackend::Cuda).unwrap();
            codes(&cuda.access).join(" ")
        };
        assert_eq!(cuda_codes(&facts), "permission user_space_driver_missing");
        facts.nodes.clear();
        assert_eq!(cuda_codes(&facts), "user_space_driver_missing");
    }

    /// Written from the kernel's `i915_drm.h`.
    #[test]
    fn an_intel_card_is_told_from_built_in_graphics_by_its_memory() {
        let functions = [pci(
            "0000:03:00.0",
            "0x030000",
            ("0x8086", "0x56a0"),
            Some("i915"),
        )];
        let mut facts = Facts {
            nodes: usable(&["/dev/dri/renderD128"]),
            files: vec!["/etc/OpenCL/vendors/intel.icd".into()],
            i915_device_memory: Some(true),
            ..Facts::default()
        };
        let report = without_nvidia(&functions, &facts);
        assert_eq!(report.topology, AcceleratorTopology::Discrete);
        let gpu = &report.devices[0];
        assert_eq!(gpu.integrated, Some(false));
        assert!(gpu.memory.is_empty(), "its free memory is not known");
        // OpenCL is enough for OpenVINO, not for SYCL.
        let state = |api| gpu.backend(api).unwrap().access.state;
        assert_eq!(state(AcceleratorBackend::Openvino), AccessState::Unknown);
        assert_eq!(state(AcceleratorBackend::Sycl), AccessState::NotAccessible);

        facts.i915_device_memory = None;
        let report = without_nvidia(&functions, &facts);
        assert_eq!(report.topology, AcceleratorTopology::Unknown);
        assert_eq!(report.devices[0].integrated, None);
    }

    /// Written from the PCI ids of an Intel Gaudi card.
    #[test]
    fn an_accelerator_no_engine_can_use_is_shown_and_not_left_out() {
        let functions = [pci(
            "0000:19:00.0",
            "0x120000",
            ("0x1da3", "0x1020"),
            Some("habanalabs"),
        )];
        let report = without_nvidia(&functions, &Facts::default());
        let device = &report.devices[0];
        assert_eq!(device.kind, AcceleratorKind::Accelerator);
        assert_eq!(device.vendor, "0x1da3");
        assert_eq!(codes(&device.access), ["unsupported_device"]);
        assert_eq!(report.topology, AcceleratorTopology::None);
    }

    /// Written from Microsoft's WSL documentation: the PCI bus shows only a
    /// virtual screen, and NVIDIA's own tools show the GPU.
    #[test]
    fn wsl_shows_the_gpu_that_nvidia_reports() {
        let mut screen = pci(
            "5582:00:00.0",
            "0x030200",
            ("0x1414", "0x008e"),
            Some("dxgkrnl"),
        );
        screen.drm.clear();
        let facts = Facts {
            beside_pci: Some("WSL does not say which GPUs there are".into()),
            ..Facts::default()
        };
        let none = without_nvidia(std::slice::from_ref(&screen), &facts);
        assert!(none.devices.is_empty());
        assert_eq!(none.topology, AcceleratorTopology::Unknown);
        let report = report(readings(
            linux(&[screen], &facts),
            Ok(&smi_line(0, "00000000:01:00.0", ["500", "23500", "24564"])),
            cuda(&[("0000:01:00.0", false)]),
        ));
        check(&report);
        let ids: Vec<_> = report.devices.iter().map(|device| &device.id).collect();
        assert_eq!(ids, ["pci:0000:01:00.0"]);
        // The Windows computer may have built-in graphics too.
        assert_eq!(report.topology, AcceleratorTopology::Unknown);
    }

    #[test]
    fn a_pci_list_that_cannot_be_read_in_full_says_so() {
        let root = tempfile::tempdir().unwrap();
        std::fs::create_dir(root.path().join("0000:01:00.0")).unwrap();
        let system = |root: &Path| SystemReading::Linux {
            scan: scan_pci(root),
            host: Box::new(Facts::default()),
        };
        for root in [root.path(), &root.path().join("missing")] {
            let report = report(readings(
                system(root),
                Err(ProbeFailure::Missing),
                no_cuda(),
            ));
            check(&report);
            assert_eq!(report.topology, AcceleratorTopology::Unknown);
            assert!(report.probes[0].reason.is_some());
        }
    }
}
