//! The host's NVIDIA driver, as the driver itself reports it.
//!
//! The NVIDIA driver belongs to the operating system, not to a Pumas runtime:
//! Pumas only detects it here and points at the official download. It never
//! installs, tracks, updates or removes it. Runtimes that need CUDA (ONNX
//! Runtime CUDA builds, Torch CUDA wheels) read this one probe, so their
//! refusals agree on what the driver offers.
#![allow(unsafe_code)]

/// The driver's user-mode library, which every CUDA program loads.
#[cfg(windows)]
pub const DRIVER_LIBRARY: &str = "nvcuda.dll";
/// The driver's user-mode library, which every CUDA program loads.
#[cfg(not(windows))]
pub const DRIVER_LIBRARY: &str = "libcuda.so.1";

/// NVIDIA's official driver download page.
pub const NVIDIA_DRIVER_DOWNLOAD_URL: &str = "https://www.nvidia.com/en-us/drivers/";

/// What the host system's NVIDIA driver offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NvidiaDriverStatus {
    /// The driver library cannot be loaded: no NVIDIA driver is installed.
    Missing,
    /// The driver loaded but did not report the CUDA version it supports.
    Unreported,
    /// The newest CUDA version the driver supports, encoded as CUDA does
    /// (`major * 1000 + minor * 10`, so 12.8 is 12080).
    Supports(i32),
}

impl NvidiaDriverStatus {
    /// The newest CUDA `(major, minor)` the driver supports, when it said so.
    pub fn supported_cuda(self) -> Option<(u32, u32)> {
        match self {
            Self::Supports(version) if version > 0 => {
                let version = version.unsigned_abs();
                Some((version / 1000, (version % 1000) / 10))
            }
            _ => None,
        }
    }
}

/// Ask the installed NVIDIA driver which CUDA version it supports.
///
/// This loads the driver library and calls `cuDriverGetVersion`, which needs
/// no `cuInit` and creates no context. It blocks briefly while the library
/// loads; async callers run it on a blocking thread.
pub fn probe() -> NvidiaDriverStatus {
    // SAFETY: This loads the system's NVIDIA driver by its fixed name, the
    // same library every CUDA program loads; it is never a model or
    // request-supplied path.
    let Ok(library) = (unsafe { libloading::Library::new(DRIVER_LIBRARY) }) else {
        return NvidiaDriverStatus::Missing;
    };
    // SAFETY: The CUDA driver API exports `CUresult cuDriverGetVersion(int*)`
    // with the C ABI. The symbol borrows `library`, which outlives the call.
    let Ok(get_version) =
        (unsafe { library.get::<unsafe extern "C" fn(*mut i32) -> i32>(b"cuDriverGetVersion\0") })
    else {
        return NvidiaDriverStatus::Unreported;
    };
    let mut version = 0;
    // SAFETY: cuDriverGetVersion may be called before cuInit and only writes
    // one int through the valid pointer it is given.
    let result = unsafe { get_version(&mut version) };
    if result != 0 || version <= 0 {
        NvidiaDriverStatus::Unreported
    } else {
        NvidiaDriverStatus::Supports(version)
    }
}

/// The compute capability (`major`, `minor`) of every CUDA device the driver
/// reports, or `None` when the driver cannot be loaded or initialized.
pub fn probe_compute_capabilities() -> Option<Vec<(i32, i32)>> {
    // `CU_DEVICE_ATTRIBUTE_COMPUTE_CAPABILITY_MAJOR` and `_MINOR` from the
    // CUDA driver API's `CUdevice_attribute` enumeration (cuda.h).
    const MAJOR: i32 = 75;
    const MINOR: i32 = 76;
    // SAFETY: As in `probe`, this loads the system's NVIDIA driver by
    // its fixed name.
    let library = unsafe { libloading::Library::new(DRIVER_LIBRARY) }.ok()?;
    type Init = unsafe extern "C" fn(u32) -> i32;
    type Count = unsafe extern "C" fn(*mut i32) -> i32;
    type Device = unsafe extern "C" fn(*mut i32, i32) -> i32;
    type Attribute = unsafe extern "C" fn(*mut i32, i32, i32) -> i32;
    // SAFETY: These are the CUDA driver API's C ABI entry points
    // `cuInit(unsigned)`, `cuDeviceGetCount(int*)`, `cuDeviceGet(CUdevice*, int)`
    // and `cuDeviceGetAttribute(int*, CUdevice_attribute, CUdevice)`; each
    // symbol borrows `library`, which outlives every call below.
    let (init, count, device, attribute) = unsafe {
        (
            library.get::<Init>(b"cuInit\0").ok()?,
            library.get::<Count>(b"cuDeviceGetCount\0").ok()?,
            library.get::<Device>(b"cuDeviceGet\0").ok()?,
            library.get::<Attribute>(b"cuDeviceGetAttribute\0").ok()?,
        )
    };
    // SAFETY: Each call writes only through the valid pointers it is given.
    unsafe {
        if init(0) != 0 {
            return None;
        }
        let mut devices = 0;
        if count(&mut devices) != 0 {
            return None;
        }
        let mut capabilities = Vec::new();
        for ordinal in 0..devices {
            let (mut handle, mut major, mut minor) = (0, 0, 0);
            if device(&mut handle, ordinal) != 0
                || attribute(&mut major, MAJOR, handle) != 0
                || attribute(&mut minor, MINOR, handle) != 0
            {
                return None;
            }
            capabilities.push((major, minor));
        }
        Some(capabilities)
    }
}

/// The NVIDIA Management Library, which reports the driver's own version.
#[cfg(windows)]
const MANAGEMENT_LIBRARY: &str = "nvml.dll";
/// The NVIDIA Management Library, which reports the driver's own version.
#[cfg(not(windows))]
const MANAGEMENT_LIBRARY: &str = "libnvidia-ml.so.1";

/// The installed driver's version as it names itself (`595.84`), or `None`
/// when the management library cannot be loaded or does not say.
///
/// Runtimes whose packages name a minimum driver release, rather than a CUDA
/// version, compare against this.
pub fn probe_driver_version() -> Option<String> {
    // `NVML_SYSTEM_DRIVER_VERSION_V2_BUFFER_SIZE` from nvml.h.
    const BUFFER: usize = 80;
    // SAFETY: This loads the system's NVIDIA management library by its fixed
    // name, installed with the driver; it is never a request-supplied path.
    let library = unsafe { libloading::Library::new(MANAGEMENT_LIBRARY) }.ok()?;
    type Init = unsafe extern "C" fn() -> i32;
    type Version = unsafe extern "C" fn(*mut std::ffi::c_char, u32) -> i32;
    type Shutdown = unsafe extern "C" fn() -> i32;
    // SAFETY: These are NVML's C ABI entry points `nvmlInit_v2(void)`,
    // `nvmlSystemGetDriverVersion(char*, unsigned)` and `nvmlShutdown(void)`;
    // each symbol borrows `library`, which outlives every call below.
    let (init, version, shutdown) = unsafe {
        (
            library.get::<Init>(b"nvmlInit_v2\0").ok()?,
            library
                .get::<Version>(b"nvmlSystemGetDriverVersion\0")
                .ok()?,
            library.get::<Shutdown>(b"nvmlShutdown\0").ok()?,
        )
    };
    let mut buffer = [0 as std::ffi::c_char; BUFFER];
    // SAFETY: NVML writes at most `BUFFER` bytes, NUL-terminated, into the
    // buffer it is given; init and shutdown are paired.
    let named = unsafe {
        if init() != 0 {
            return None;
        }
        let result = version(buffer.as_mut_ptr(), BUFFER as u32);
        shutdown();
        result == 0
    };
    if !named {
        return None;
    }
    let bytes: Vec<u8> = buffer.iter().map(|byte| *byte as u8).collect();
    let text = std::ffi::CStr::from_bytes_until_nul(&bytes)
        .ok()?
        .to_string_lossy()
        .trim()
        .to_owned();
    (!text.is_empty()).then_some(text)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_supported_cuda_version_decodes_as_cuda_encodes_it() {
        assert_eq!(
            NvidiaDriverStatus::Supports(12080).supported_cuda(),
            Some((12, 8))
        );
        assert_eq!(
            NvidiaDriverStatus::Supports(13000).supported_cuda(),
            Some((13, 0))
        );
        assert_eq!(NvidiaDriverStatus::Missing.supported_cuda(), None);
        assert_eq!(NvidiaDriverStatus::Unreported.supported_cuda(), None);
    }
}
