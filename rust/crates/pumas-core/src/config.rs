//! Centralized configuration for Pumas Library.
//!
//! This module provides configuration constants for installation, network operations,
//! UI dimensions, and other system parameters.

use std::time::Duration;

/// Application-level configuration.
pub struct AppConfig;

impl AppConfig {
    pub const APP_NAME: &'static str = "Pumas Library";
    pub const LOG_FILE_MAX_BYTES: u64 = 10_485_760; // 10MB
    pub const LOG_FILE_BACKUP_COUNT: u32 = 5;
}

/// Configuration for installation process.
pub struct InstallationConfig;

impl InstallationConfig {
    // Package manager timeouts
    pub const UV_INSTALL_TIMEOUT: Duration = Duration::from_secs(600);
    pub const PIP_FALLBACK_TIMEOUT: Duration = Duration::from_secs(900);
    pub const VENV_CREATION_TIMEOUT: Duration = Duration::from_secs(120);

    // Subprocess timeouts
    pub const SUBPROCESS_QUICK_TIMEOUT: Duration = Duration::from_secs(5);
    pub const SUBPROCESS_STANDARD_TIMEOUT: Duration = Duration::from_secs(30);
    pub const SUBPROCESS_LONG_TIMEOUT: Duration = Duration::from_secs(60);
    pub const SUBPROCESS_STOP_TIMEOUT: Duration = Duration::from_secs(2);
    pub const SUBPROCESS_KILL_TIMEOUT: Duration = Duration::from_secs(1);

    // Download and network
    pub const DOWNLOAD_RETRY_ATTEMPTS: u32 = 3;
    pub const URL_FETCH_TIMEOUT: Duration = Duration::from_secs(15);
    pub const URL_QUICK_CHECK_TIMEOUT: Duration = Duration::from_secs(3);

    // Server startup
    pub const SERVER_START_DELAY: Duration = Duration::from_secs(8);
}

/// UI dimensions and timing.
pub struct UiConfig;

impl UiConfig {
    pub const WINDOW_WIDTH: u32 = 400;
    pub const WINDOW_HEIGHT: u32 = 520;
    pub const LOADING_MIN_DURATION: Duration = Duration::from_millis(800);
    pub const STATUS_POLL_INTERVAL: Duration = Duration::from_millis(4000);
    pub const PROGRESS_POLL_INTERVAL: Duration = Duration::from_millis(1000);
}

/// Network-related configuration.
pub struct NetworkConfig;

impl NetworkConfig {
    /// Hugging Face metadata requests (revision and tree reads) that one bulk
    /// library operation keeps in flight. The HF client has no shared
    /// request governor; this is the owner for bulk reads, kept small so a
    /// library-wide scan stays within the Hub's per-client rate limits while
    /// still overlapping round-trips. File transfers are not covered and stay
    /// serialized.
    pub const HF_METADATA_REQUEST_CONCURRENCY: usize = 4;
    /// Requests that looking for one model's weights in its repository's
    /// history may send. One is enough for every commit that left the weights
    /// alone, so this is some fifty versions of the weights. It is a tenth of
    /// what the Hub allows an address without a token in five minutes, which
    /// leaves room for other models and for the user's own searches.
    pub const HF_HISTORY_REQUESTS_PER_MODEL: usize = 50;
    pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
    pub const QUICK_REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
    pub const MAX_RETRIES: u32 = 3;
    pub const DOWNLOAD_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
    pub const DOWNLOAD_CHUNK_SIZE: usize = 8192;
    pub const DOWNLOAD_PROGRESS_INTERVAL: Duration = Duration::from_millis(500);
    pub const DOWNLOAD_TEMP_SUFFIX: &'static str = ".part";
    pub const GITHUB_API_BASE: &'static str = "https://api.github.com";
    /// How long connecting to the GitHub API may take.
    pub const GITHUB_API_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
    /// How long a GitHub API response may go without sending a byte before
    /// the request counts as stalled. It is not a deadline on the response:
    /// a release listing that keeps arriving on a slow connection finishes.
    pub const GITHUB_API_STALL_TIMEOUT: Duration = Duration::from_secs(30);
    pub const GITHUB_RELEASES_PER_PAGE: u32 = 100;
    /// Maximum GitHub release pages fetched for interactive version selection.
    ///
    /// Large runtime repos such as llama.cpp publish enough releases that
    /// walking every page can leave the install page spinner-bound. The first
    /// page provides the current install choices while keeping UI fetches
    /// bounded. llama.cpp's page spans about a week of daily pre-release
    /// builds, so its older stable releases are found by tag instead (see
    /// `network::github` tags); Torch walks its whole listing.
    pub const GITHUB_RELEASES_MAX_PAGES: u32 = 1;
    pub const GITHUB_RELEASES_TTL: Duration = Duration::from_secs(3600);
    /// GitHub API requests one listing keeps in flight when it looks up
    /// releases one by one (llama.cpp's stable releases by tag). Small, far
    /// below GitHub's limit of 100 concurrent requests, to overlap
    /// round-trips without tripping its secondary rate limits.
    pub const GITHUB_API_REQUEST_CONCURRENCY: usize = 4;
    /// How long a llama.cpp stable release looked up by its tag, the finding
    /// that a tag has no release, or the build release a tag leads to, is
    /// reused before it is looked up again: GitHub can publish a release for
    /// a tag later, or change or delete one. Each tag comes due between this
    /// and twice this, so the rechecks spread over refreshes. The commit a
    /// tag points at is reused for as long as the tag points at it.
    pub const GITHUB_TAG_RELEASE_RECHECK: Duration = Duration::from_secs(24 * 3600);
    /// Maximum retry attempts for HuggingFace model downloads.
    ///
    /// `0` means unlimited attempts (bounded by `HF_DOWNLOAD_MAX_RETRY_ELAPSED`).
    /// Unlimited attempts with a disabled elapsed budget is refused.
    pub const HF_DOWNLOAD_MAX_RETRIES: u32 = 0;
    /// Base delay between download retries (longer to let network recover).
    pub const HF_DOWNLOAD_RETRY_BASE_DELAY: Duration = Duration::from_secs(5);
    /// Maximum elapsed retry budget for a single file download.
    ///
    /// `0` disables elapsed-time capping, which requires a finite attempt limit.
    pub const HF_DOWNLOAD_MAX_RETRY_ELAPSED: Duration = Duration::from_secs(12 * 60 * 60);
    /// Timeout for HuggingFace API metadata requests.
    pub const HF_API_TIMEOUT: Duration = Duration::from_secs(30);
    /// Connect timeout for HuggingFace download client.
    pub const HF_CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
    /// How long the circuit breaker stays open before attempting recovery.
    pub const CIRCUIT_BREAKER_RECOVERY_TIMEOUT: Duration = Duration::from_secs(30);
    /// Timeout for individual connectivity probe requests.
    pub const CONNECTIVITY_PROBE_TIMEOUT: Duration = Duration::from_secs(5);
    /// Timeout for launcher update check HTTP requests.
    pub const LAUNCHER_UPDATE_TIMEOUT: Duration = Duration::from_secs(10);
    /// Debounce interval for model library file watcher events.
    pub const FILE_WATCHER_DEBOUNCE: Duration = Duration::from_millis(100);

    /// Resolve HF download max retries from environment, falling back to defaults.
    ///
    /// Environment override:
    /// - `PUMAS_HF_DOWNLOAD_MAX_RETRIES` (`0` = unlimited)
    pub fn hf_download_max_retries() -> u32 {
        std::env::var("PUMAS_HF_DOWNLOAD_MAX_RETRIES")
            .ok()
            .and_then(|value| value.parse::<u32>().ok())
            .unwrap_or(Self::HF_DOWNLOAD_MAX_RETRIES)
    }

    /// Resolve max retry elapsed budget for a single file download.
    ///
    /// Environment override:
    /// - `PUMAS_HF_DOWNLOAD_MAX_RETRY_ELAPSED_SECS` (`0` = disabled)
    pub fn hf_download_max_retry_elapsed() -> Duration {
        std::env::var("PUMAS_HF_DOWNLOAD_MAX_RETRY_ELAPSED_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .map(Duration::from_secs)
            .unwrap_or(Self::HF_DOWNLOAD_MAX_RETRY_ELAPSED)
    }

    /// Resolve the HF download retry bounds as `(max_attempts, max_elapsed)`.
    ///
    /// At least one bound must be finite: unlimited attempts (`0`) with a
    /// disabled elapsed budget (`0`) would retry a failing file forever, so
    /// that combination is refused with a reason naming both settings.
    pub fn hf_download_retry_bounds() -> crate::Result<(u32, Duration)> {
        Self::checked_hf_download_retry_bounds(
            Self::hf_download_max_retries(),
            Self::hf_download_max_retry_elapsed(),
        )
    }

    fn checked_hf_download_retry_bounds(
        max_attempts: u32,
        max_elapsed: Duration,
    ) -> crate::Result<(u32, Duration)> {
        if max_attempts == 0 && max_elapsed.is_zero() {
            return Err(crate::PumasError::Config {
                message: "HuggingFace download retries are unbounded: \
                          PUMAS_HF_DOWNLOAD_MAX_RETRIES=0 (unlimited attempts) requires a \
                          nonzero PUMAS_HF_DOWNLOAD_MAX_RETRY_ELAPSED_SECS; set either one \
                          to a positive value"
                    .to_string(),
            });
        }
        Ok((max_attempts, max_elapsed))
    }
}

/// Shared directory and path configurations.
pub struct PathsConfig;

impl PathsConfig {
    pub const CACHE_DIR_NAME: &'static str = "cache";
    pub const PIP_CACHE_DIR_NAME: &'static str = "pip";
    pub const SHARED_RESOURCES_DIR_NAME: &'static str = "shared-resources";
    pub const VERSIONS_DIR_NAME: &'static str = "versions";
    pub const ICONS_DIR_NAME: &'static str = "icons";
    pub const CONSTRAINTS_DIR_NAME: &'static str = "constraints";
    pub const CONSTRAINTS_CACHE_FILENAME: &'static str = "constraints-cache.json";
    pub const METADATA_DIR_NAME: &'static str = "metadata";
    pub const LOGS_DIR_NAME: &'static str = "logs";
}

/// Configuration for the global library registry and IPC.
pub struct RegistryConfig;

impl RegistryConfig {
    /// Name of the Pumas config directory under the platform config root.
    pub const APP_CONFIG_DIR_NAME: &'static str = "pumas";
    /// Filename for the SQLite registry database.
    pub const DB_FILENAME: &'static str = "registry.db";
    /// SQLite busy timeout for cross-process contention (milliseconds).
    pub const BUSY_TIMEOUT_MS: u32 = 5000;
    /// Timeout for IPC client connection attempts.
    pub const IPC_CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
    /// Poll interval while waiting for a claimed primary to finish startup.
    pub const PRIMARY_READY_POLL_INTERVAL: Duration = Duration::from_millis(100);
    /// Maximum time a client waits for a claiming primary to become ready.
    pub const PRIMARY_READY_TIMEOUT: Duration = Duration::from_secs(10);
    /// Maximum concurrent IPC connections the server will accept.
    pub const MAX_IPC_CONNECTIONS: usize = 64;
    /// Maximum size of a single IPC message frame (16 MiB).
    pub const MAX_IPC_MESSAGE_SIZE: usize = 16 * 1024 * 1024;
}

/// Identifiers for supported inference runtimes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AppId {
    #[default]
    LlamaCpp,
    Torch,
    OnnxRuntime,
    Basalt,
    /// trellis.cpp (`trellis-server`), the managed native runtime that serves
    /// image-to-3D generation (ADR 0010).
    TrellisCpp,
    /// stable-diffusion.cpp (`sd-server`), the managed native runtime that
    /// serves multi-component image and video models (ADR 0011).
    SdCpp,
    /// Strata, installed from its official releases: the headless Control
    /// package and the engines that fit this host (ADR 0012).
    Strata,
    /// vLLM's OpenAI-compatible server in a Pumas-managed Python environment
    /// (ADR 0014, Tier 1).
    Vllm,
    /// SGLang's OpenAI-compatible server in a Pumas-managed Python
    /// environment (ADR 0014, Tier 1).
    Sglang,
}

impl AppId {
    /// Every app.
    pub const ALL: [AppId; 9] = [
        AppId::LlamaCpp,
        AppId::Torch,
        AppId::OnnxRuntime,
        AppId::Basalt,
        AppId::TrellisCpp,
        AppId::Strata,
        AppId::SdCpp,
        AppId::Vllm,
        AppId::Sglang,
    ];

    /// Return the lowercase string identifier for this runtime.
    pub fn as_str(&self) -> &'static str {
        match self {
            AppId::LlamaCpp => "llama-cpp",
            AppId::Torch => "torch",
            AppId::OnnxRuntime => "onnx-runtime",
            AppId::Basalt => "basalt",
            AppId::TrellisCpp => "trellis-cpp",
            AppId::SdCpp => "sd-cpp",
            AppId::Strata => "strata",
            AppId::Vllm => "vllm",
            AppId::Sglang => "sglang",
        }
    }

    /// Return whether this app is managed by the GitHub-backed version manager.
    ///
    /// Every supported runtime is an external, downloaded runtime. ONNX Runtime
    /// executes in-process, but its native library is a downloaded version.
    pub fn has_version_manager(&self) -> bool {
        *self != AppId::Basalt || crate::basalt_distribution::available()
    }

    /// Return whether installed versions are publisher-verified native release
    /// archives acquired through the shared acquisition service.
    pub fn uses_native_archive_installer(&self) -> bool {
        matches!(
            self,
            AppId::LlamaCpp
                | AppId::OnnxRuntime
                | AppId::Basalt
                | AppId::TrellisCpp
                | AppId::SdCpp
                | AppId::Strata
        )
    }

    /// Return whether installed versions are Pumas-managed Python environments
    /// of an upstream OpenAI-compatible server, built by the shared Python
    /// server installer from the plugin manifest's release builds.
    pub fn uses_python_server_installer(&self) -> bool {
        matches!(self, AppId::Vllm | AppId::Sglang)
    }

    /// Return the GitHub `owner/repo` path for this app's upstream repository.
    pub fn github_repo(&self) -> &'static str {
        match self {
            AppId::LlamaCpp => "ggml-org/llama.cpp",
            AppId::Torch => "pytorch/pytorch",
            AppId::OnnxRuntime => "microsoft/onnxruntime",
            AppId::Basalt => "jesdga95/basalt",
            AppId::TrellisCpp => "pwilkin/trellis.cpp",
            AppId::SdCpp => "leejet/stable-diffusion.cpp",
            AppId::Strata => crate::strata_distribution::REPO,
            AppId::Vllm => "vllm-project/vllm",
            AppId::Sglang => "sgl-project/sglang",
        }
    }

    /// Return the directory name used to store installed versions of this app.
    pub fn versions_dir_name(&self) -> &'static str {
        match self {
            AppId::LlamaCpp => "llama-cpp-versions",
            AppId::Torch => "torch-versions",
            AppId::OnnxRuntime => "onnx-runtime-versions",
            AppId::Basalt => "basalt-versions",
            AppId::TrellisCpp => "trellis-cpp-versions",
            AppId::SdCpp => "sd-cpp-versions",
            AppId::Strata => "strata-versions",
            AppId::Vllm => "vllm-versions",
            AppId::Sglang => "sglang-versions",
        }
    }

    /// Default network port for this app's local server, or 0 if none.
    pub fn default_port(&self) -> u16 {
        match self {
            AppId::LlamaCpp => 18080,
            AppId::Torch => 8400,
            // Managed profiles allocate their ports; no fixed server port.
            AppId::OnnxRuntime
            | AppId::TrellisCpp
            | AppId::SdCpp
            | AppId::Strata
            | AppId::Vllm
            | AppId::Sglang => 0,
            AppId::Basalt => 18091,
        }
    }

    /// Default base URL for this app's local server API, or empty if none.
    pub fn default_base_url(&self) -> &'static str {
        match self {
            AppId::LlamaCpp => "http://127.0.0.1:18080",
            AppId::Torch => "http://127.0.0.1:8400",
            AppId::OnnxRuntime
            | AppId::TrellisCpp
            | AppId::SdCpp
            | AppId::Strata
            | AppId::Vllm
            | AppId::Sglang => "",
            AppId::Basalt => "http://127.0.0.1:18091",
        }
    }

    /// Parse a case-insensitive string into an `AppId`, returning `None` if unrecognized.
    #[allow(clippy::should_implement_trait)]
    pub fn from_str(s: &str) -> Option<Self> {
        match s.to_lowercase().as_str() {
            "llama-cpp" | "llamacpp" | "llama.cpp" => Some(AppId::LlamaCpp),
            "torch" => Some(AppId::Torch),
            "onnx-runtime" | "onnxruntime" | "onnx_runtime" => Some(AppId::OnnxRuntime),
            "basalt" => Some(AppId::Basalt),
            "trellis-cpp" | "trelliscpp" | "trellis.cpp" | "trellis_cpp" => Some(AppId::TrellisCpp),
            "sd-cpp" | "sdcpp" | "sd.cpp" | "sd_cpp" | "stable-diffusion.cpp" => Some(AppId::SdCpp),
            "strata" => Some(AppId::Strata),
            "vllm" => Some(AppId::Vllm),
            "sglang" => Some(AppId::Sglang),
            _ => None,
        }
    }
}

impl std::fmt::Display for AppId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.as_str())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn all_lists_every_app() {
        // A new app stops this match from compiling: give it the next
        // position, and list it in `ALL` there.
        let position = |app: AppId| match app {
            AppId::LlamaCpp => 0,
            AppId::Torch => 1,
            AppId::OnnxRuntime => 2,
            AppId::Basalt => 3,
            AppId::TrellisCpp => 4,
            AppId::Strata => 5,
            AppId::SdCpp => 6,
            AppId::Vllm => 7,
            AppId::Sglang => 8,
        };
        for (index, app) in AppId::ALL.into_iter().enumerate() {
            assert_eq!(position(app), index, "{app:?}");
        }
    }

    #[test]
    fn test_app_id_roundtrip() {
        for app_id in [
            AppId::LlamaCpp,
            AppId::Torch,
            AppId::OnnxRuntime,
            AppId::TrellisCpp,
            AppId::SdCpp,
            AppId::Strata,
        ] {
            let s = app_id.as_str();
            let parsed = AppId::from_str(s).expect("Should parse");
            assert_eq!(app_id, parsed);
        }
    }

    #[test]
    fn onnx_runtime_is_a_downloaded_in_process_runtime() {
        assert!(AppId::OnnxRuntime.has_version_manager());
        assert!(AppId::OnnxRuntime.uses_native_archive_installer());
        assert!(AppId::LlamaCpp.uses_native_archive_installer());
        assert!(!AppId::Torch.uses_native_archive_installer());
        assert_eq!(AppId::OnnxRuntime.github_repo(), "microsoft/onnxruntime");
        assert_eq!(
            AppId::OnnxRuntime.versions_dir_name(),
            "onnx-runtime-versions"
        );
        assert_eq!(AppId::OnnxRuntime.default_port(), 0);
        assert_eq!(AppId::OnnxRuntime.default_base_url(), "");
    }

    #[test]
    fn trellis_cpp_is_a_downloaded_native_runtime() {
        assert!(AppId::TrellisCpp.has_version_manager());
        assert!(AppId::TrellisCpp.uses_native_archive_installer());
        assert_eq!(AppId::TrellisCpp.github_repo(), "pwilkin/trellis.cpp");
        assert_eq!(
            AppId::TrellisCpp.versions_dir_name(),
            "trellis-cpp-versions"
        );
        assert_eq!(AppId::from_str("trellis.cpp"), Some(AppId::TrellisCpp));
    }

    #[test]
    fn sd_cpp_is_a_downloaded_native_runtime() {
        assert!(AppId::SdCpp.has_version_manager());
        assert!(AppId::SdCpp.uses_native_archive_installer());
        assert_eq!(AppId::SdCpp.github_repo(), "leejet/stable-diffusion.cpp");
        assert_eq!(AppId::SdCpp.versions_dir_name(), "sd-cpp-versions");
        assert_eq!(AppId::from_str("stable-diffusion.cpp"), Some(AppId::SdCpp));
        assert_eq!(AppId::SdCpp.default_port(), 0);
    }

    #[test]
    fn strata_is_a_managed_release_install() {
        assert!(AppId::Strata.has_version_manager());
        assert!(AppId::Strata.uses_native_archive_installer());
        assert_eq!(AppId::Strata.github_repo(), "Niko1221/Strata");
        assert_eq!(AppId::Strata.versions_dir_name(), "strata-versions");
        assert_eq!(AppId::from_str("Strata"), Some(AppId::Strata));
        assert_eq!(AppId::Strata.default_port(), 0);
    }

    #[test]
    fn test_timeouts_are_reasonable() {
        assert!(InstallationConfig::UV_INSTALL_TIMEOUT > Duration::from_secs(60));
        assert!(NetworkConfig::REQUEST_TIMEOUT > Duration::ZERO);
    }

    #[test]
    fn hf_download_retry_bounds_refuse_unbounded_retry() {
        let error = NetworkConfig::checked_hf_download_retry_bounds(0, Duration::ZERO).unwrap_err();
        let message = error.to_string();
        assert!(
            message.contains("PUMAS_HF_DOWNLOAD_MAX_RETRIES"),
            "{message}"
        );
        assert!(
            message.contains("PUMAS_HF_DOWNLOAD_MAX_RETRY_ELAPSED_SECS"),
            "{message}"
        );

        assert_eq!(
            NetworkConfig::checked_hf_download_retry_bounds(0, Duration::from_secs(60)).unwrap(),
            (0, Duration::from_secs(60))
        );
        assert_eq!(
            NetworkConfig::checked_hf_download_retry_bounds(4, Duration::ZERO).unwrap(),
            (4, Duration::ZERO)
        );
        assert!(NetworkConfig::checked_hf_download_retry_bounds(
            NetworkConfig::HF_DOWNLOAD_MAX_RETRIES,
            NetworkConfig::HF_DOWNLOAD_MAX_RETRY_ELAPSED,
        )
        .is_ok());
    }

    #[test]
    fn non_torch_release_selection_is_limited_to_first_page() {
        assert_eq!(NetworkConfig::GITHUB_RELEASES_MAX_PAGES, 1);
    }
}
