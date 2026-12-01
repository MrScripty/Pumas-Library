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

pub(crate) mod capability_fs;
pub mod child_environment;
pub mod filesystem;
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

#[cfg(test)]
mod tests {
    use super::*;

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
