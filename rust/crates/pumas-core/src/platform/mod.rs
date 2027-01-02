//! Platform abstraction layer for cross-platform compatibility.
//!
//! This module centralizes all platform-specific code to make it easy to find,
//! maintain, and extend. All `#[cfg]` blocks for OS-specific behavior should
//! live in this module rather than scattered throughout the codebase.
//!
//! # Architecture
//!
//! Each submodule handles a specific cross-platform concern:
//! - `paths` - Platform-specific directory and file paths
//! - `permissions` - File permission handling (executable bits, etc.)
//! - `process` - Process management (signals, termination)
//! - `process_identity` - Recorded start identity that proves custody of a PID
//!
//! # Supported Platforms
//!
//! - **Linux**: Full support
//! - **Windows**: Native filesystem authority, durable publication, and desktop support
//! - **macOS**: Native filesystem authority, durable publication, and desktop support

pub mod amd_gpu;
pub(crate) mod capability_fs;
pub mod child_environment;
pub mod cuda_device;
pub mod filesystem;
pub mod host_program;
#[cfg(target_os = "linux")]
pub mod linux_group;
pub mod managed_child;
#[cfg(feature = "nvidia-driver")]
pub mod nvidia_driver;
pub mod paths;
pub mod permissions;
pub mod process;
pub mod process_identity;
#[cfg(target_os = "linux")]
pub(crate) mod runtime_listener;
// Internal lifetime composition; crash recovery still requires complete effect custody.
#[allow(dead_code)]
pub(crate) mod store_lifetime;
pub(crate) mod time_limit;
#[cfg(windows)]
pub mod windows_adapters;

// Re-export commonly used items
pub use paths::{
    apps_dir, child_process_path, desktop_dir, platform_display_path, pumas_config_dir,
    registry_db_path, venv_python,
};
pub use permissions::set_executable;
pub use process::{
    configure_detached_command, is_process_alive, terminate_recorded_process, RecordedStop,
};

/// Returns the current platform name.
pub fn current_platform() -> &'static str {
    #[cfg(target_os = "linux")]
    {
        "linux"
    }
    #[cfg(target_os = "windows")]
    {
        "windows"
    }
    #[cfg(target_os = "macos")]
    {
        "macos"
    }
    #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
    {
        "unknown"
    }
}

/// Returns true if the current platform is supported.
pub fn is_supported_platform() -> bool {
    cfg!(any(
        target_os = "linux",
        target_os = "windows",
        target_os = "macos"
    ))
}

/// Why Pumas refuses an Intel Mac for every managed runtime.
pub const INTEL_MAC_RUNTIME_REFUSAL: &str =
    "Intel Macs are not supported: on macOS, Pumas runtimes run on Apple Silicon only";

/// Why no Pumas-managed runtime can be listed or installed on an `os`/`arch`
/// host (`std::env::consts` spelling), or `None` when the host is not refused
/// as a whole. Each runtime's own builds still decide what fits a host that
/// passes.
///
/// macOS means Apple Silicon only, for every runtime (ADR 0014): Intel Macs
/// are refused before any listing, variant fit or download.
pub fn runtime_host_refusal_for(os: &str, arch: &str) -> Option<&'static str> {
    (os == "macos" && arch != "aarch64").then_some(INTEL_MAC_RUNTIME_REFUSAL)
}

/// [`runtime_host_refusal_for`] for the running host.
pub fn runtime_host_refusal() -> Option<&'static str> {
    runtime_host_refusal_for(std::env::consts::OS, std::env::consts::ARCH)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intel_macs_are_refused_for_runtimes_with_the_reason() {
        assert_eq!(
            runtime_host_refusal_for("macos", "x86_64"),
            Some(INTEL_MAC_RUNTIME_REFUSAL)
        );
        assert!(INTEL_MAC_RUNTIME_REFUSAL.contains("Intel Macs are not supported"));
        assert!(INTEL_MAC_RUNTIME_REFUSAL.contains("Apple Silicon only"));
        for (os, arch) in [
            ("macos", "aarch64"),
            ("linux", "x86_64"),
            ("linux", "aarch64"),
            ("windows", "x86_64"),
            ("windows", "aarch64"),
        ] {
            assert_eq!(runtime_host_refusal_for(os, arch), None, "{os}-{arch}");
        }
    }

    #[test]
    fn test_current_platform() {
        let platform = current_platform();
        assert!(["linux", "windows", "macos", "unknown"].contains(&platform));
    }

    #[test]
    fn test_is_supported_platform() {
        // Should be true on Linux, Windows, or macOS
        #[cfg(any(target_os = "linux", target_os = "windows", target_os = "macos"))]
        assert!(is_supported_platform());
    }
}
