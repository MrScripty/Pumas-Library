//! One report of every accelerator of this computer and its memory (ADR
//! 0015). Each probe gives facts or the reason it has none, and the report
//! joins them by PCI address.
//!
//! Probes only read. They never install or download anything, and each has a
//! time limit, so a driver that hangs costs Pumas one reading.
//!
//! Identifiers that name one card or computer for good (GPU UUIDs, serial
//! numbers, host names) stay out of the report.

mod cuda;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod linux_devices;
pub(crate) mod nvidia_smi;

#[cfg(test)]
mod tests;

use crate::models::{
    AcceleratorBackend, AcceleratorDevice, AcceleratorKind, AcceleratorProbeResult,
    AcceleratorReport, AcceleratorTopology, AccessReason, AccessReasonCode, AccessState,
    DeviceAccess, DeviceBackend, DeviceMemory, MemoryPool, MemoryPoolKind, MemoryRole, ProbeState,
    HOST_POOL_ID,
};
use crate::platform::cuda_device::CudaDevice;
use crate::platform::time_limit::ProbeFailure;
use cuda::CudaReading;
use nvidia_smi::{NvidiaGpu, NvidiaMemory, NvidiaReading};
use std::collections::BTreeMap;

/// A PCI address. Tools print the domain with four or eight digits; here the
/// same address is always equal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub(crate) struct PciAddress {
    domain: u32,
    bus: u8,
    device: u8,
    function: u8,
}

impl PciAddress {
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let (rest, function) = text.trim().rsplit_once('.')?;
        let mut parts = rest.split(':');
        let address = Self {
            domain: u32::from_str_radix(parts.next()?, 16).ok()?,
            bus: u8::from_str_radix(parts.next()?, 16).ok()?,
            device: u8::from_str_radix(parts.next()?, 16).ok()?,
            function: u8::from_str_radix(function, 16).ok()?,
        };
        parts.next().is_none().then_some(address)
    }
}

impl std::fmt::Display for PciAddress {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let Self {
            domain,
            bus,
            device,
            function,
        } = self;
        write!(f, "{domain:04x}:{bus:02x}:{device:02x}.{function:x}")
    }
}

/// The system memory in use and in all, in bytes.
#[derive(Debug, Clone, Copy)]
pub(crate) struct HostMemory {
    pub used: u64,
    pub total: u64,
}

/// What the operating system itself says about the devices.
enum SystemReading {
    #[cfg(target_os = "linux")]
    Linux {
        scan: Result<linux::PciScan, ProbeFailure>,
        host: Box<dyn linux::LinuxHost>,
    },
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    /// An Apple Silicon Mac: always one GPU and one Neural Engine, which both
    /// use the system's memory.
    AppleSilicon,
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    /// Pumas does not ask this system yet.
    NotRead { system: &'static str },
}

/// Everything the probes read at one moment.
struct Readings {
    observed_at: String,
    memory: HostMemory,
    system: SystemReading,
    nvidia: Result<NvidiaReading, ProbeFailure>,
    cuda: CudaReading,
}

/// Run every probe now and report what they found. Blocks for as long as the
/// slowest probe takes.
pub(crate) fn read_report(memory: HostMemory) -> AcceleratorReport {
    let (nvidia, cuda) = if cfg!(target_os = "macos") {
        // No NVIDIA driver exists for the Macs Pumas supports.
        (Err(ProbeFailure::Missing), None)
    } else {
        std::thread::scope(|scope| {
            let cuda = scope.spawn(cuda::read);
            (nvidia_smi::read(), cuda.join().ok())
        })
    };
    report(Readings {
        observed_at: chrono::Utc::now().to_rfc3339(),
        memory,
        system: read_system(),
        nvidia,
        cuda: cuda.unwrap_or_else(|| {
            CudaReading::Unknown(AccessReason::new(
                AccessReasonCode::NotChecked,
                "NVIDIA's CUDA driver was not read",
            ))
        }),
    })
}

fn read_system() -> SystemReading {
    #[cfg(target_os = "linux")]
    {
        SystemReading::Linux {
            scan: linux::scan_pci(std::path::Path::new(linux::PCI_DEVICES)),
            host: Box::new(linux::ThisHost),
        }
    }
    #[cfg(not(target_os = "linux"))]
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        SystemReading::AppleSilicon
    } else {
        SystemReading::NotRead {
            system: crate::platform::current_platform(),
        }
    }
}

/// The report of what the probes read.
fn report(readings: Readings) -> AcceleratorReport {
    let HostMemory { used, total } = readings.memory;
    let mut pools = vec![MemoryPool {
        id: HOST_POOL_ID.into(),
        kind: MemoryPoolKind::Host.into(),
        total_bytes: (total > 0).then_some(total),
        free_bytes: (total > 0).then(|| total.saturating_sub(used)),
    }];
    let mut probes = Vec::new();
    let mut found: BTreeMap<PciAddress, Found> = BTreeMap::new();
    let mut devices = Vec::new();
    // Whether the system itself was asked for every GPU there is.
    let mut looked_everywhere = true;

    match &readings.system {
        #[cfg(target_os = "linux")]
        SystemReading::Linux { scan, host } => match scan {
            Ok(scan) => {
                looked_everywhere = scan.incomplete.is_none();
                let mut reason = scan.incomplete.clone();
                for function in &scan.functions {
                    match linux_devices::found(function, host.as_ref()) {
                        Ok(Some(device)) => {
                            found.insert(function.address, device);
                        }
                        Ok(None) => {}
                        Err(doubt) => reason = reason.or(Some(doubt)),
                    }
                }
                probes.push(AcceleratorProbeResult {
                    probe: "sysfs-pci".into(),
                    state: found_or_none(found.is_empty()),
                    reason,
                });
                if let Some(reason) = host.gpu_beside_pci() {
                    looked_everywhere = false;
                    probes.push(unavailable("other-gpus", reason));
                }
            }
            Err(failure) => {
                looked_everywhere = false;
                probes.push(unavailable("sysfs-pci", failure.describe("the PCI list")));
            }
        },
        SystemReading::AppleSilicon => {
            devices.extend(apple_silicon());
            probes.push(AcceleratorProbeResult {
                probe: "apple-silicon".into(),
                state: ProbeState::Found,
                reason: None,
            });
        }
        SystemReading::NotRead { system } => {
            looked_everywhere = false;
            probes.push(unavailable(
                "system-adapters",
                format!(
                    "Pumas does not ask {system} for its graphics cards and NPUs yet, so it \
                     finds NVIDIA GPUs only"
                ),
            ));
        }
    }

    if !matches!(readings.system, SystemReading::AppleSilicon) {
        probes.push(add_nvidia(&mut found, &readings.nvidia));
        // A GPU that CUDA offers and nobody can place is on no list here.
        looked_everywhere &= !matches!(&readings.cuda, CudaReading::Driver { devices: Ok(gpus), .. }
            if gpus.iter().any(|gpu| cuda_address(gpu).is_none()));
        probes.push(add_cuda(&mut found, &readings.cuda));
    }
    for (address, device) in found {
        let (device, pool) = device.finish(address);
        devices.push(device);
        pools.extend(pool);
    }
    AcceleratorReport {
        observed_at: readings.observed_at,
        topology: topology(&devices, looked_everywhere).into(),
        pools,
        devices,
        probes,
    }
}

fn found_or_none(none: bool) -> ProbeState {
    if none {
        ProbeState::NoneFound
    } else {
        ProbeState::Found
    }
}

fn unavailable(probe: &str, reason: String) -> AcceleratorProbeResult {
    AcceleratorProbeResult {
        probe: probe.into(),
        state: ProbeState::Unavailable,
        reason: Some(reason),
    }
}

/// How the GPUs hold their memory. NPUs do not count.
fn topology(devices: &[AcceleratorDevice], looked_everywhere: bool) -> AcceleratorTopology {
    let gpus: Vec<Option<bool>> = devices
        .iter()
        .filter(|device| device.kind == AcceleratorKind::Gpu)
        .map(|device| device.integrated)
        .collect();
    if !looked_everywhere || gpus.contains(&None) {
        return AcceleratorTopology::Unknown;
    }
    match (gpus.contains(&Some(true)), gpus.contains(&Some(false))) {
        (true, true) => AcceleratorTopology::Mixed,
        (true, false) => AcceleratorTopology::Unified,
        (false, true) => AcceleratorTopology::Discrete,
        (false, false) => AcceleratorTopology::None,
    }
}

/// A device while the probes add to it.
struct Found {
    kind: AcceleratorKind,
    vendor: String,
    name: String,
    integrated: Option<bool>,
    driver: Option<String>,
    /// Total and free bytes of the device's own memory.
    local: Option<(u64, u64)>,
    /// Why it is not known where the device's memory is.
    memory_note: Option<String>,
    backends: Vec<DeviceBackend>,
    /// Why the device as a whole cannot be used, when it has no backend.
    refused: Vec<AccessReason>,
    sources: Vec<&'static str>,
}

impl Found {
    fn finish(self, address: PciAddress) -> (AcceleratorDevice, Option<MemoryPool>) {
        let id = format!("pci:{address}");
        let pool = (self.integrated == Some(false))
            .then_some(self.local)
            .flatten()
            .map(|(total, free)| MemoryPool {
                id: format!("local:{id}"),
                kind: MemoryPoolKind::DeviceLocal.into(),
                total_bytes: Some(total),
                free_bytes: Some(free),
            });
        let memory = match (self.integrated, &pool) {
            (Some(true), _) => vec![shared_host_memory()],
            (_, Some(pool)) => vec![DeviceMemory {
                pool: pool.id.clone(),
                role: MemoryRole::Local.into(),
                limit_bytes: None,
            }],
            _ => Vec::new(),
        };
        let memory_note = memory.is_empty().then(|| {
            self.memory_note
                .unwrap_or_else(|| "no probe could read this device's memory".into())
        });
        let access = device_access(&self.backends, self.refused);
        let device = AcceleratorDevice {
            id,
            kind: self.kind.into(),
            vendor: self.vendor,
            name: self.name,
            integrated: self.integrated,
            driver: self.driver,
            memory,
            memory_note,
            backends: self.backends,
            access,
            sources: self.sources.into_iter().map(str::to_owned).collect(),
        };
        (device, pool)
    }

    fn set_backend(&mut self, backend: DeviceBackend) {
        match self
            .backends
            .iter_mut()
            .find(|known| known.api == backend.api)
        {
            Some(known) => *known = backend,
            None => self.backends.push(backend),
        }
    }
}

fn shared_host_memory() -> DeviceMemory {
    DeviceMemory {
        pool: HOST_POOL_ID.into(),
        role: MemoryRole::Shared.into(),
        limit_bytes: None,
    }
}

/// A device's access: the best of its backends. A device that is not known to
/// work carries the reasons of every backend.
fn device_access(backends: &[DeviceBackend], refused: Vec<AccessReason>) -> DeviceAccess {
    let any = |state| backends.iter().any(|backend| backend.access.state == state);
    if any(AccessState::Accessible) {
        return DeviceAccess::accessible();
    }
    let mut reasons = refused;
    for reason in backends.iter().flat_map(|backend| &backend.access.reasons) {
        if !reasons.contains(reason) {
            reasons.push(reason.clone());
        }
    }
    DeviceAccess {
        state: if any(AccessState::Unknown) {
            AccessState::Unknown
        } else {
            AccessState::NotAccessible
        },
        reasons,
    }
}

fn backend(api: AcceleratorBackend, access: DeviceAccess) -> DeviceBackend {
    DeviceBackend {
        api: api.into(),
        ordinal: None,
        access,
        facts: BTreeMap::new(),
    }
}

/// Nothing speaks against `backend`, and nothing has tried it either.
fn not_tried(backend: &str) -> AccessReason {
    AccessReason::new(
        AccessReasonCode::NotChecked,
        format!("Pumas has not tried whether {backend} works on this device"),
    )
}

/// The two accelerators every Apple Silicon Mac has. Their limits come with
/// the Metal probe (ADR 0015, phase 1).
fn apple_silicon() -> [AcceleratorDevice; 2] {
    let device = |id: &str, kind: AcceleratorKind, name: &str, api| AcceleratorDevice {
        id: id.into(),
        kind: kind.into(),
        vendor: "apple".into(),
        name: name.into(),
        integrated: Some(true),
        driver: None,
        memory: vec![shared_host_memory()],
        memory_note: None,
        backends: vec![backend(api, DeviceAccess::accessible())],
        access: DeviceAccess::accessible(),
        sources: vec!["apple-silicon".into()],
    };
    [
        device(
            "apple:gpu",
            AcceleratorKind::Gpu,
            "Apple GPU",
            AcceleratorBackend::Metal,
        ),
        device(
            "apple:ane",
            AcceleratorKind::Npu,
            "Apple Neural Engine",
            AcceleratorBackend::CoreMl,
        ),
    ]
}

/// An NVIDIA GPU that only NVIDIA's own tools show, as on Windows and WSL2.
fn nvidia_gpu(name: String) -> Found {
    Found {
        kind: AcceleratorKind::Gpu,
        vendor: "nvidia".into(),
        name,
        integrated: None,
        driver: None,
        local: None,
        memory_note: None,
        backends: vec![backend(
            AcceleratorBackend::Vulkan,
            DeviceAccess::unknown(not_tried("Vulkan")),
        )],
        refused: Vec::new(),
        sources: Vec::new(),
    }
}

/// Add what `nvidia-smi` says: names and memory.
fn add_nvidia(
    found: &mut BTreeMap<PciAddress, Found>,
    reading: &Result<NvidiaReading, ProbeFailure>,
) -> AcceleratorProbeResult {
    const PROBE: &str = nvidia_smi::PROGRAM;
    let reading = match reading {
        Ok(reading) => reading,
        Err(failure) => {
            let reason = failure.describe(PROBE);
            for device in found
                .values_mut()
                .filter(|device| device.vendor == "nvidia")
            {
                device.memory_note.get_or_insert_with(|| reason.clone());
            }
            return unavailable(PROBE, reason);
        }
    };
    let mut unread = reading.unread_lines.len();
    for gpu in &reading.gpus {
        let Some(address) = PciAddress::parse(&gpu.pci_bus_id) else {
            unread += 1;
            continue;
        };
        let device = found
            .entry(address)
            .or_insert_with(|| nvidia_gpu(gpu.name.clone()));
        device.add_nvidia_gpu(gpu);
        device.sources.push(PROBE);
    }
    AcceleratorProbeResult {
        probe: PROBE.into(),
        state: if unread > 0 && reading.gpus.is_empty() {
            ProbeState::Unavailable
        } else {
            found_or_none(reading.gpus.is_empty())
        },
        reason: (unread > 0)
            .then(|| format!("{unread} of its lines describe a GPU that Pumas cannot read")),
    }
}

impl Found {
    fn add_nvidia_gpu(&mut self, gpu: &NvidiaGpu) {
        self.name.clone_from(&gpu.name);
        // Its index counts in PCI bus order, as the launches that number
        // GPUs do (`CUDA_DEVICE_ORDER=PCI_BUS_ID`).
        self.set_backend(DeviceBackend {
            ordinal: Some(gpu.index),
            ..backend(
                AcceleratorBackend::Cuda,
                DeviceAccess::unknown(not_tried("CUDA")),
            )
        });
        match gpu.memory {
            NvidiaMemory::Bytes { free, total, .. } => {
                self.integrated = Some(false);
                self.local = Some((total, free));
            }
            // NVIDIA's documented sign of a GPU that shares the system's
            // memory (DGX Spark).
            NvidiaMemory::NotSupported => self.integrated = Some(true),
            NvidiaMemory::Unreadable => {
                self.memory_note = Some("nvidia-smi gives no memory figures for this GPU".into());
            }
        }
    }
}

/// Where the CUDA driver says a GPU is, when it does.
fn cuda_address(gpu: &CudaDevice) -> Option<PciAddress> {
    PciAddress::parse(gpu.pci_bus_id.as_deref()?)
}

/// Add what the CUDA driver says: whether CUDA works, and the facts that
/// decide which builds run.
fn add_cuda(
    found: &mut BTreeMap<PciAddress, Found>,
    reading: &CudaReading,
) -> AcceleratorProbeResult {
    const PROBE: &str = "cuda-driver";
    let (version, gpus) = match reading {
        CudaReading::Driver {
            version,
            devices: Ok(devices),
        } => (version, devices),
        CudaReading::Driver {
            devices: Err(reason),
            ..
        } => {
            set_cuda_access(found, |_| {
                DeviceAccess::unknown(AccessReason::new(
                    AccessReasonCode::ProbeFailed,
                    reason.clone(),
                ))
            });
            return unavailable(PROBE, reason.clone());
        }
        CudaReading::Missing(reason) => {
            set_cuda_access(found, |_| {
                DeviceAccess::refused_or_unknown(vec![reason.clone()], not_tried("CUDA"))
            });
            return unavailable(PROBE, reason.detail.clone());
        }
        CudaReading::Unknown(reason) => {
            set_cuda_access(found, |_| DeviceAccess::unknown(reason.clone()));
            return unavailable(PROBE, reason.detail.clone());
        }
    };
    let mut offered = BTreeMap::new();
    let mut unplaced = 0;
    for gpu in gpus {
        if let Some(address) = cuda_address(gpu) {
            offered.insert(address, gpu);
            let device = found
                .entry(address)
                .or_insert_with(|| nvidia_gpu("NVIDIA GPU".into()));
            device.sources.push(PROBE);
            if let Some(integrated) = gpu.integrated {
                device.integrated = Some(integrated);
            }
            if device.backend_index(AcceleratorBackend::Cuda).is_none() {
                device.set_backend(backend(
                    AcceleratorBackend::Cuda,
                    DeviceAccess::unknown(not_tried("CUDA")),
                ));
            }
        } else {
            unplaced += 1;
        }
    }
    set_cuda_access(found, |address| {
        if offered.contains_key(address) {
            DeviceAccess::accessible()
        } else {
            DeviceAccess::unknown(AccessReason::new(
                AccessReasonCode::NotChecked,
                "the CUDA driver does not offer this GPU to Pumas; CUDA_VISIBLE_DEVICES may hide it",
            ))
        }
    });
    for (address, gpu) in offered {
        let Some(device) = found.get_mut(&address) else {
            continue;
        };
        if let Some(index) = device.backend_index(AcceleratorBackend::Cuda) {
            let (major, minor) = gpu.compute_capability;
            let facts = &mut device.backends[index].facts;
            facts.insert("compute_capability".into(), format!("{major}.{minor}"));
            if let Some(version) = version {
                facts.insert("cuda_version".into(), version.clone());
            }
        }
    }
    AcceleratorProbeResult {
        probe: PROBE.into(),
        state: if unplaced > 0 && unplaced == gpus.len() {
            ProbeState::Unavailable
        } else {
            found_or_none(gpus.is_empty())
        },
        reason: (unplaced > 0)
            .then(|| format!("it offers {unplaced} GPU(s) without an address that Pumas can read")),
    }
}

impl Found {
    fn backend_index(&self, api: AcceleratorBackend) -> Option<usize> {
        self.backends.iter().position(|backend| backend.api == api)
    }
}

/// Set the access of every `cuda` backend that no check of the system has
/// refused already.
fn set_cuda_access(
    found: &mut BTreeMap<PciAddress, Found>,
    access: impl Fn(&PciAddress) -> DeviceAccess,
) {
    for (address, device) in found {
        if let Some(index) = device.backend_index(AcceleratorBackend::Cuda) {
            let known = &mut device.backends[index].access;
            let answer = access(address);
            if answer.state == AccessState::Accessible || known.state != AccessState::NotAccessible
            {
                *known = answer;
            } else if answer.state == AccessState::NotAccessible {
                known.reasons.extend(answer.reasons);
            }
        }
    }
}
