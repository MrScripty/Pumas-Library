//! The accelerators of this computer and the memory each one uses
//! (`docs/adr/0015-accelerators-and-memory-topology.md`).
//!
//! Sets that grow (device kinds, backends, reason codes, topologies) are
//! strings on the wire, so a later Pumas can add one without breaking a
//! client. The enums here are the values this Pumas writes. A client shows a
//! value it does not know as it is, and never reads it as "absent".

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Declares an enum whose values are written as fixed strings.
macro_rules! wire_names {
    ($(#[$meta:meta])* $name:ident { $($(#[$variant_meta:meta])* $variant:ident => $text:literal,)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        #[non_exhaustive]
        pub enum $name {
            $($(#[$variant_meta])* $variant,)+
        }

        impl $name {
            /// The value's name in a report.
            pub const fn as_str(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)+
                }
            }
        }

        impl From<$name> for String {
            fn from(value: $name) -> Self {
                value.as_str().to_owned()
            }
        }

        impl PartialEq<$name> for String {
            fn eq(&self, other: &$name) -> bool {
                self == other.as_str()
            }
        }
    };
}

wire_names! {
    /// What a device is.
    AcceleratorKind {
        /// A graphics card or built-in graphics.
        Gpu => "gpu",
        /// A neural processing unit.
        Npu => "npu",
        /// Any other device built for computing.
        Accelerator => "accelerator",
    }
}

wire_names! {
    /// The programming interfaces a runtime build can use a device through.
    AcceleratorBackend {
        Cuda => "cuda",
        Rocm => "rocm",
        Metal => "metal",
        Vulkan => "vulkan",
        Sycl => "sycl",
        Musa => "musa",
        Openvino => "openvino",
        CoreMl => "coreml",
        Xdna => "xdna",
        Cann => "cann",
        Bang => "bang",
    }
}

wire_names! {
    /// How the GPUs of a host hold their memory.
    AcceleratorTopology {
        /// Every GPU has its own memory.
        Discrete => "discrete",
        /// Every GPU uses the system's memory.
        Unified => "unified",
        /// Some GPUs have their own memory and some use the system's.
        Mixed => "mixed",
        /// The probes ran and found no GPU.
        None => "none",
        /// A GPU's memory cannot be told, or GPUs could not be looked for.
        Unknown => "unknown",
    }
}

wire_names! {
    /// Why a device cannot be used, or why Pumas cannot tell.
    AccessReasonCode {
        /// Pumas may not open the device's node, or does not see it, as in
        /// a container that was not given the device.
        Permission => "permission",
        /// The kernel has no driver bound that can compute on the device.
        KernelDriverMissing => "kernel_driver_missing",
        /// The vendor's driver library for programs is not installed.
        UserSpaceDriverMissing => "user_space_driver_missing",
        /// Pumas has no runtime backend for the device.
        UnsupportedDevice => "unsupported_device",
        /// Nothing stands in the way that Pumas can see, but no probe has
        /// used the device through this backend.
        NotChecked => "not_checked",
        /// The probe that would know did not give an answer.
        ProbeFailed => "probe_failed",
    }
}

wire_names! {
    /// What a memory pool is.
    MemoryPoolKind {
        /// The system's memory, which the CPU and integrated devices share.
        Host => "host",
        /// Memory on one device.
        DeviceLocal => "device_local",
    }
}

wire_names! {
    /// How a device uses a pool.
    MemoryRole {
        /// The pool is the device's own memory.
        Local => "local",
        /// The device allocates from a pool that others use too. Its bytes
        /// are part of that pool and are never counted a second time.
        Shared => "shared",
    }
}

/// The id of the system memory's pool.
pub const HOST_POOL_ID: &str = "host";

/// Every accelerator Pumas found on this computer and every pool of memory,
/// as read at one moment.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct AcceleratorReport {
    /// When the devices and the free memory were read (RFC 3339).
    pub observed_at: String,
    /// See [`AcceleratorTopology`].
    pub topology: String,
    /// The pools of memory. Each byte of the computer is in one pool only.
    pub pools: Vec<MemoryPool>,
    pub devices: Vec<AcceleratorDevice>,
    /// What each probe did, so that "nothing found" is never confused with
    /// "could not look".
    pub probes: Vec<AcceleratorProbeResult>,
}

/// One pool of memory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct MemoryPool {
    /// `host`, or `local:` and the device's id.
    pub id: String,
    /// See [`MemoryPoolKind`].
    pub kind: String,
    /// Absent when it could not be read, which is not zero.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<u64>,
    /// Absent when it could not be read, which is not "none free".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_bytes: Option<u64>,
}

/// One accelerator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct AcceleratorDevice {
    /// Stays the same across restarts while the device stays in its slot:
    /// `pci:` and the PCI address, or `apple:gpu` and `apple:ane`.
    pub id: String,
    /// See [`AcceleratorKind`].
    pub kind: String,
    /// The vendor's short name (`nvidia`), or its PCI id (`0x1e52`) when
    /// Pumas has no name for it.
    pub vendor: String,
    pub name: String,
    /// Whether the device is part of the processor and uses the system's
    /// memory. Absent when no probe could tell; see `memory_note`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integrated: Option<bool>,
    /// The kernel driver bound to the device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub driver: Option<String>,
    /// The pools the device allocates from. Empty when that is not known.
    pub memory: Vec<DeviceMemory>,
    /// Why `memory` is empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub memory_note: Option<String>,
    /// The backends the device's driver supports, each with its own access.
    pub backends: Vec<DeviceBackend>,
    /// Usable through any backend at all. When not, the reasons are those of
    /// every backend, so a device that cannot be used always says why.
    pub access: DeviceAccess,
    /// The probes that saw the device.
    pub sources: Vec<String>,
}

/// A device's use of one pool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct DeviceMemory {
    /// The [`MemoryPool::id`].
    pub pool: String,
    /// See [`MemoryRole`].
    pub role: String,
    /// The most the device may take from a shared pool, when the system
    /// sets such a limit and a probe read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_bytes: Option<u64>,
}

/// One backend of a device.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct DeviceBackend {
    /// See [`AcceleratorBackend`].
    pub api: String,
    /// The device's number in this backend's own count, when a probe read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<u32>,
    pub access: DeviceAccess,
    /// What the backend says of the device (`compute_capability`: `12.0`).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub facts: BTreeMap<String, String>,
}

/// Whether something can be used.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum AccessState {
    /// A probe used it, or every check that the vendor's documentation names
    /// passed. An engine may still not support this model of the device.
    Accessible,
    /// Pumas cannot tell. This is never "no".
    Unknown,
    /// A check failed; the reasons say which.
    NotAccessible,
}

/// Whether a device or backend can be used, and why not.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct DeviceAccess {
    pub state: AccessState,
    /// At least one, unless the state is `accessible`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reasons: Vec<AccessReason>,
}

/// One reason why a device cannot be used, or why that is not known.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct AccessReason {
    /// See [`AccessReasonCode`].
    pub code: String,
    /// The reason in words.
    pub detail: String,
    /// The vendor's own instructions. Pumas never follows them by itself:
    /// drivers and permissions belong to the operating system.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guidance: Option<String>,
}

/// What one probe did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
pub struct AcceleratorProbeResult {
    pub probe: String,
    pub state: ProbeState,
    /// Why the probe gave no answer, or which part of it is missing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

/// How a probe ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "contract-schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum ProbeState {
    Found,
    /// The probe ran and there is no such device.
    NoneFound,
    /// The probe could not run or gave no answer.
    Unavailable,
}

impl DeviceAccess {
    pub fn accessible() -> Self {
        Self {
            state: AccessState::Accessible,
            reasons: Vec::new(),
        }
    }

    pub fn unknown(reason: AccessReason) -> Self {
        Self {
            state: AccessState::Unknown,
            reasons: vec![reason],
        }
    }

    /// Not accessible for `reasons`, or unknown for `otherwise` when no check
    /// failed: a check that passes does not prove that the device works.
    pub fn refused_or_unknown(reasons: Vec<AccessReason>, otherwise: AccessReason) -> Self {
        if reasons.is_empty() {
            Self::unknown(otherwise)
        } else {
            Self {
                state: AccessState::NotAccessible,
                reasons,
            }
        }
    }
}

impl AccessReason {
    pub fn new(code: AccessReasonCode, detail: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            detail: detail.into(),
            guidance: None,
        }
    }

    pub fn with_guidance(mut self, url: &str) -> Self {
        self.guidance = Some(url.to_owned());
        self
    }
}

impl AcceleratorReport {
    pub fn pool(&self, id: &str) -> Option<&MemoryPool> {
        self.pools.iter().find(|pool| pool.id == id)
    }

    pub fn device(&self, id: &str) -> Option<&AcceleratorDevice> {
        self.devices.iter().find(|device| device.id == id)
    }
}

impl AcceleratorDevice {
    pub fn backend(&self, backend: AcceleratorBackend) -> Option<&DeviceBackend> {
        self.backends
            .iter()
            .find(|candidate| candidate.api == backend)
    }
}
