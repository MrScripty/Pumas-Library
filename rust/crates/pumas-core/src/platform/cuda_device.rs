//! One GPU, as the CUDA driver reports it. Apart from the driver probe
//! (`nvidia_driver`), so that builds without that probe can name it.

/// One GPU, as the CUDA driver reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CudaDevice {
    pub compute_capability: (i32, i32),
    /// The PCI address (`0000:02:00.0`), when the driver gives one.
    pub pci_bus_id: Option<String>,
    /// Whether the GPU shares the computer's memory, when the driver says.
    pub integrated: Option<bool>,
}
