//! Which accelerator a Linux PCI device is, which backends its driver
//! supports, and what stands in the way of each.

use super::linux::{LibraryPresence, LinuxHost, NodeAccess, PciFunction};
use super::{backend, not_tried, Found};
use crate::models::{
    AcceleratorBackend, AcceleratorKind, AccessReason, AccessReasonCode, DeviceAccess,
    DeviceBackend,
};

const NVIDIA: u16 = 0x10de;
const AMD: u16 = 0x1002;
/// The vendor id of AMD's processors, whose NPUs carry it.
const AMD_PROCESSOR: u16 = 0x1022;
const INTEL: u16 = 0x8086;
const MOORE_THREADS: u16 = 0x1ed5;

const INTEL_GPU_DRIVER_URL: &str = "https://github.com/intel/compute-runtime";
const INTEL_NPU_DRIVER_URL: &str = "https://github.com/intel/linux-npu-driver";
const AMD_NPU_DRIVER_URL: &str = "https://github.com/amd/xdna-driver";
const ROCM_ACCESS_URL: &str =
    "https://rocm.docs.amd.com/projects/install-on-linux/en/latest/install/prerequisites.html";

/// The accelerator `function` is, or `None` when it is something else. An
/// error says why that cannot be told.
///
/// Graphics count only from vendors with a backend: a server's management
/// controller and a virtual machine's screen are display devices too.
pub(super) fn found(function: &PciFunction, host: &dyn LinuxHost) -> Result<Option<Found>, String> {
    let computes = function.is_processing_accelerator();
    if function.is_display() {
        return Ok(match function.vendor {
            NVIDIA => Some(nvidia(function, host)),
            AMD => Some(amd(function, host)),
            INTEL => Some(intel(function, host)),
            MOORE_THREADS => Some(moore_threads(function, host)),
            _ => None,
        });
    }
    // What a device is shows in its driver. Without one, or held for a virtual
    // machine, it shows in the driver the kernel has for it.
    let drivers = match function.driver.as_deref() {
        Some(driver) if driver != "vfio-pci" => Ok(vec![driver.to_owned()]),
        _ if computes || function.is_signal_processor() => function
            .modalias
            .as_deref()
            .map_or(Ok(Vec::new()), |modalias| host.drivers_for(modalias)),
        _ => Ok(Vec::new()),
    };
    let drivers = match drivers {
        Ok(drivers) => drivers,
        // A processing accelerator is listed whatever its driver is.
        Err(_) if computes => Vec::new(),
        Err(reason) => {
            return Err(format!(
                "cannot tell whether {} is an NPU: {reason}",
                function.address
            ))
        }
    };
    let driven_by = |name: &str| drivers.iter().any(|driver| driver == name);
    Ok(match function.vendor {
        // Instinct cards are processing accelerators to the PCI bus.
        AMD if computes && driven_by("amdgpu") => Some(amd(function, host)),
        INTEL if driven_by("intel_vpu") => Some(intel_npu(function, host)),
        AMD_PROCESSOR if driven_by("amdxdna") => Some(amd_npu(function, host)),
        _ if computes || function.accel_node.is_some() => Some(other(function)),
        _ => None,
    })
}

fn device(function: &PciFunction, kind: AcceleratorKind, vendor: &str, label: &str) -> Found {
    Found {
        kind,
        vendor: vendor.into(),
        name: format!("{label} ({:04x}:{:04x})", function.vendor, function.device),
        integrated: None,
        driver: function.driver.clone(),
        local: None,
        memory_note: None,
        backends: Vec::new(),
        refused: Vec::new(),
        sources: vec!["sysfs-pci"],
    }
}

/// The device without a driver that can compute on it.
fn without_driver(mut found: Found, wanted: &str) -> Found {
    found.refused.push(no_compute_driver(&found.driver, wanted));
    found.memory_note = Some("no driver reports this device's memory".into());
    found
}

fn no_compute_driver(bound: &Option<String>, wanted: &str) -> AccessReason {
    AccessReason::new(
        AccessReasonCode::KernelDriverMissing,
        match bound {
            Some(driver) => format!("the kernel driver {driver} holds it, and it needs {wanted}"),
            None => format!("no kernel driver is loaded for it; it needs {wanted}"),
        },
    )
}

fn nvidia(function: &PciFunction, host: &dyn LinuxHost) -> Found {
    let found = device(function, AcceleratorKind::Gpu, "nvidia", "NVIDIA GPU");
    const WANTED: &str = "NVIDIA's driver";
    match found.driver.as_deref() {
        Some("nvidia") => {
            // The CUDA driver probe says whether CUDA works; until it does,
            // this node can only say why not. NVIDIA's tools make it on first
            // use, so a missing one says nothing.
            const NODE: &str = "/dev/nvidiactl";
            let refused: Vec<_> = match host.node_access(NODE) {
                NodeAccess::Missing => None,
                _ => denied(host, NODE, None),
            }
            .into_iter()
            .collect();
            Found {
                backends: vec![
                    backend(
                        AcceleratorBackend::Cuda,
                        DeviceAccess::refused_or_unknown(refused, not_tried("CUDA")),
                    ),
                    vulkan(host),
                ],
                ..found
            }
        }
        // The open nouveau driver runs Vulkan, never CUDA.
        Some("nouveau") => Found {
            backends: vec![
                backend(
                    AcceleratorBackend::Cuda,
                    DeviceAccess::refused_or_unknown(
                        vec![no_compute_driver(&found.driver, WANTED)],
                        not_tried("CUDA"),
                    ),
                ),
                vulkan(host),
            ],
            memory_note: Some("the nouveau driver does not report this GPU's memory".into()),
            ..found
        },
        _ => without_driver(found, WANTED),
    }
}

fn amd(function: &PciFunction, host: &dyn LinuxHost) -> Found {
    let found = device(function, AcceleratorKind::Gpu, "amd", "AMD GPU");
    if found.driver.as_deref() != Some("amdgpu") {
        return without_driver(found, "the amdgpu driver");
    }
    // ROCm computes through one node for every GPU and the GPU's own one.
    const COMPUTE: &str = "/dev/kfd";
    let compute = match host.node_access(COMPUTE) {
        NodeAccess::Missing if !host.has_file("/sys/class/kfd") => Some(AccessReason::new(
            AccessReasonCode::KernelDriverMissing,
            format!("the amdgpu driver of this kernel computes nothing (it made no {COMPUTE})"),
        )),
        _ => denied(host, COMPUTE, Some(ROCM_ACCESS_URL)),
    };
    let render = match &function.render_node {
        Some(node) => denied(host, &format!("/dev/dri/{node}"), Some(ROCM_ACCESS_URL)),
        None => Some(AccessReason::new(
            AccessReasonCode::KernelDriverMissing,
            "the amdgpu driver made no render node for it",
        )),
    };
    let reasons: Vec<_> = compute.into_iter().chain(render).collect();
    let rocm = if reasons.is_empty() {
        DeviceAccess::accessible()
    } else {
        DeviceAccess::refused_or_unknown(reasons, not_tried("ROCm"))
    };
    Found {
        backends: vec![backend(AcceleratorBackend::Rocm, rocm), vulkan(host)],
        memory_note: Some("Pumas does not read the memory of AMD GPUs yet".into()),
        ..found
    }
}

fn intel(function: &PciFunction, host: &dyn LinuxHost) -> Found {
    let found = device(function, AcceleratorKind::Gpu, "intel", "Intel graphics");
    let driver = match found.driver.as_deref() {
        Some(driver @ ("i915" | "xe")) => driver,
        _ => return without_driver(found, "the i915 or xe driver"),
    };
    let (integrated, memory_note) = match (driver, &function.render_node) {
        ("i915", Some(node)) => match host.i915_has_device_memory(node) {
            Ok(on_device) => (
                Some(!on_device),
                on_device.then(|| "the i915 driver does not say how much is free".to_owned()),
            ),
            Err(reason) => (None, Some(reason)),
        },
        ("i915", None) => (None, Some("the i915 driver made no render node".into())),
        _ => (
            None,
            Some("Pumas does not read the memory of the xe driver yet".into()),
        ),
    };
    let node = function
        .render_node
        .as_deref()
        .and_then(|node| denied(host, &format!("/dev/dri/{node}"), None));
    let level_zero = missing_library(
        host,
        &["libze_intel_gpu.so.1"],
        "Intel's compute runtime",
        INTEL_GPU_DRIVER_URL,
    );
    // OpenVINO reaches the GPU through OpenCL as well as Level Zero.
    let openvino_library = if host.has_file("/etc/OpenCL/vendors/intel.icd") {
        None
    } else {
        level_zero.clone()
    };
    let with = |library: Option<AccessReason>, name: &str| {
        DeviceAccess::refused_or_unknown(
            node.iter().cloned().chain(library).collect(),
            not_tried(name),
        )
    };
    Found {
        integrated,
        memory_note,
        backends: vec![
            vulkan(host),
            backend(AcceleratorBackend::Sycl, with(level_zero, "SYCL")),
            backend(
                AcceleratorBackend::Openvino,
                with(openvino_library, "OpenVINO"),
            ),
        ],
        ..found
    }
}

fn moore_threads(function: &PciFunction, host: &dyn LinuxHost) -> Found {
    let found = device(
        function,
        AcceleratorKind::Gpu,
        "moore-threads",
        "Moore Threads GPU",
    );
    if found.driver.as_deref() != Some("mtgpu") {
        return without_driver(found, "Moore Threads' driver");
    }
    Found {
        backends: vec![
            backend(
                AcceleratorBackend::Musa,
                DeviceAccess::unknown(not_tried("MUSA")),
            ),
            vulkan(host),
        ],
        memory_note: Some("Pumas does not read the memory of Moore Threads GPUs yet".into()),
        ..found
    }
}

fn intel_npu(function: &PciFunction, host: &dyn LinuxHost) -> Found {
    npu(
        function,
        host,
        &Npu {
            vendor: "intel",
            label: "Intel NPU",
            driver: "intel_vpu",
            api: AcceleratorBackend::Openvino,
            api_name: "OpenVINO",
            // The second name is that of the driver before version 1.16.
            libraries: &["libze_intel_npu.so.1", "libze_intel_vpu.so.1"],
            library_name: "Intel's NPU driver for programs",
            url: INTEL_NPU_DRIVER_URL,
        },
    )
}

fn amd_npu(function: &PciFunction, host: &dyn LinuxHost) -> Found {
    npu(
        function,
        host,
        &Npu {
            vendor: "amd",
            label: "AMD NPU",
            driver: "amdxdna",
            api: AcceleratorBackend::Xdna,
            api_name: "XRT",
            // AMD's packages put it in a folder of their own, which the
            // loader's list does not cover, so its absence there says nothing.
            libraries: &[],
            library_name: "",
            url: AMD_NPU_DRIVER_URL,
        },
    )
}

/// The facts that set one vendor's NPUs apart.
struct Npu {
    vendor: &'static str,
    label: &'static str,
    /// The kernel driver.
    driver: &'static str,
    api: AcceleratorBackend,
    api_name: &'static str,
    /// The names of the driver library for programs; empty when Pumas cannot
    /// look for it.
    libraries: &'static [&'static str],
    library_name: &'static str,
    url: &'static str,
}

fn npu(function: &PciFunction, host: &dyn LinuxHost, facts: &Npu) -> Found {
    if function.driver.as_deref() != Some(facts.driver) {
        let mut reason =
            no_compute_driver(&function.driver, &format!("the {} driver", facts.driver));
        reason.guidance = Some(facts.url.into());
        return Found {
            integrated: Some(true),
            refused: vec![reason],
            ..device(function, AcceleratorKind::Npu, facts.vendor, facts.label)
        };
    }
    let node = match &function.accel_node {
        Some(node) => denied(host, &format!("/dev/accel/{node}"), Some(facts.url)),
        None => Some(AccessReason::new(
            AccessReasonCode::KernelDriverMissing,
            "its kernel driver made no device node, so it did not start the device",
        )),
    };
    let library = missing_library(host, facts.libraries, facts.library_name, facts.url);
    Found {
        // Both kinds are part of the processor and use the system's memory.
        integrated: Some(true),
        backends: vec![backend(
            facts.api,
            DeviceAccess::refused_or_unknown(
                node.into_iter().chain(library).collect(),
                not_tried(facts.api_name),
            ),
        )],
        ..device(function, AcceleratorKind::Npu, facts.vendor, facts.label)
    }
}

/// A device built for computing that no backend of Pumas covers. It is shown
/// with that reason rather than left out.
fn other(function: &PciFunction) -> Found {
    let (vendor, label) = match function.vendor {
        NVIDIA => ("nvidia".to_owned(), "NVIDIA accelerator"),
        AMD | AMD_PROCESSOR => ("amd".to_owned(), "AMD accelerator"),
        INTEL => ("intel".to_owned(), "Intel accelerator"),
        unnamed => (format!("{unnamed:#06x}"), "Accelerator"),
    };
    let mut found = device(function, AcceleratorKind::Accelerator, &vendor, label);
    if found.driver.is_none() {
        return without_driver(found, "its vendor's driver");
    }
    found.refused.push(AccessReason::new(
        AccessReasonCode::UnsupportedDevice,
        "Pumas has no engine that can use this kind of device",
    ));
    found.memory_note = Some("Pumas does not read the memory of this kind of device".into());
    found
}

/// Vulkan's own answer needs every installed driver to be loaded, which no
/// probe does yet (ADR 0015). Only a missing loader is certain.
fn vulkan(host: &dyn LinuxHost) -> DeviceBackend {
    let refused = match host.library(&["libvulkan.so.1"]) {
        LibraryPresence::Missing => vec![AccessReason::new(
            AccessReasonCode::UserSpaceDriverMissing,
            "the Vulkan loader (libvulkan.so.1) is not installed",
        )],
        LibraryPresence::Installed | LibraryPresence::Unknown(_) => Vec::new(),
    };
    backend(
        AcceleratorBackend::Vulkan,
        DeviceAccess::refused_or_unknown(refused, not_tried("Vulkan")),
    )
}

/// Why this process cannot use the device node `node`, if it cannot.
fn denied(host: &dyn LinuxHost, node: &str, guidance: Option<&str>) -> Option<AccessReason> {
    let reason = match host.node_access(node) {
        NodeAccess::Usable | NodeAccess::Unknown(_) => return None,
        NodeAccess::Missing => AccessReason::new(
            AccessReasonCode::Permission,
            format!(
                "its kernel driver is loaded, but Pumas sees no {node}. A container has to be \
                 given the device"
            ),
        ),
        NodeAccess::Denied { owner, group } => AccessReason::new(
            AccessReasonCode::Permission,
            match group {
                Some(group) if group.user_is_listed => format!(
                    "{node} is {owner}. You are in the group {} since you last logged in; log \
                     out and in again, then start Pumas again",
                    group.name
                ),
                Some(group) => format!(
                    "{node} is {owner}, and you are not in the group {}. Joining it takes effect \
                     after you log in again and restart Pumas",
                    group.name
                ),
                None => format!("{node} is {owner}, which does not let you use it"),
            },
        ),
    };
    Some(match guidance {
        Some(url) => reason.with_guidance(url),
        None => reason,
    })
}

/// Why programs cannot load the vendor's driver, if none of `names` is there.
fn missing_library(
    host: &dyn LinuxHost,
    names: &[&str],
    title: &str,
    guidance: &str,
) -> Option<AccessReason> {
    let name = names.first()?;
    matches!(host.library(names), LibraryPresence::Missing).then(|| {
        AccessReason::new(
            AccessReasonCode::UserSpaceDriverMissing,
            format!("{title} ({name}) is not installed"),
        )
        .with_guidance(guidance)
    })
}
