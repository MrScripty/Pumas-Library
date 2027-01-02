//! What the NVIDIA driver says of its GPUs through CUDA.

use crate::models::{AccessReason, AccessReasonCode};
use crate::platform::cuda_device::CudaDevice;

/// The CUDA driver's answer.
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "nvidia-driver"), allow(dead_code))]
pub(crate) enum CudaReading {
    Driver {
        /// The newest CUDA version it supports (`13.2`).
        version: Option<String>,
        /// The GPUs it offers this process, or why it names none.
        devices: Result<Vec<CudaDevice>, String>,
    },
    /// The driver's library is not installed.
    Missing(AccessReason),
    /// There is no answer, for this reason.
    Unknown(AccessReason),
}

#[cfg(feature = "nvidia-driver")]
pub(crate) fn read() -> CudaReading {
    use crate::platform::nvidia_driver::{self, NvidiaDriverStatus};
    use crate::platform::time_limit::{
        call_within, ProbeGate, PAUSE_AFTER_TIMEOUT, PROBE_TIME_LIMIT,
    };
    static GATE: ProbeGate = ProbeGate::new(PROBE_TIME_LIMIT, PAUSE_AFTER_TIMEOUT);
    let answer = GATE.run(|attempt| {
        call_within(attempt, || {
            let status = nvidia_driver::probe();
            (status != NvidiaDriverStatus::Missing).then(|| CudaReading::Driver {
                version: status
                    .supported_cuda()
                    .map(|(major, minor)| format!("{major}.{minor}")),
                devices: nvidia_driver::probe_devices(),
            })
        })
    });
    match answer {
        Ok(Some(driver)) => driver,
        Ok(None) => CudaReading::Missing(
            AccessReason::new(
                AccessReasonCode::UserSpaceDriverMissing,
                format!(
                    "NVIDIA's CUDA driver ({}) is not installed",
                    nvidia_driver::DRIVER_LIBRARY
                ),
            )
            .with_guidance(nvidia_driver::NVIDIA_DRIVER_DOWNLOAD_URL),
        ),
        Err(failure) => CudaReading::Unknown(AccessReason::new(
            AccessReasonCode::ProbeFailed,
            failure.describe("NVIDIA's CUDA driver"),
        )),
    }
}

#[cfg(not(feature = "nvidia-driver"))]
pub(crate) fn read() -> CudaReading {
    CudaReading::Unknown(AccessReason::new(
        AccessReasonCode::NotChecked,
        "this build of Pumas does not read NVIDIA's CUDA driver (no nvidia-driver feature)",
    ))
}
