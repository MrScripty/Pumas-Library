//! How a managed engine ended by itself, and what a request that was talking
//! to it may be told.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::ExitStatus;

/// How much of the end of an engine's output is searched for its last words.
const LAST_WORDS: u64 = 16 * 1024;

/// An engine's end that nobody asked for. Holds conclusions only, never the
/// engine's output, so it can be passed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineExit {
    /// The process' exit status, e.g. `signal: 6 (SIGABRT)`.
    pub status: String,
    /// The engine's own output says that it ran out of GPU memory.
    pub out_of_gpu_memory: bool,
}

impl EngineExit {
    pub(crate) fn observe(status: ExitStatus, log_file: Option<&Path>) -> Self {
        Self {
            out_of_gpu_memory: ended_by_itself(status)
                && log_file.is_some_and(|path| match last_words(path) {
                    Ok(output) => says_out_of_gpu_memory(&output),
                    Err(error) => {
                        tracing::warn!(%error, "Output of the ended runtime is unreadable");
                        false
                    }
                }),
            status: status.to_string(),
        }
    }
}

impl std::fmt::Display for EngineExit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Managed runtime exited: {}", self.status)?;
        if self.out_of_gpu_memory {
            formatter.write_str("; it ran out of GPU memory")?;
        }
        Ok(())
    }
}

/// What became of a profile's process, for a request that lost its connection
/// to it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OwnedRuntimeFate {
    /// Pumas runs no process for the profile.
    NotOwned,
    /// The process runs and still listens on its endpoint.
    Running,
    /// The process no longer listens, but its end is not seen yet.
    Ending,
    /// Pumas stopped the process, or it never started.
    Stopped,
    /// The process ended by itself.
    Exited(EngineExit),
}

/// An engine that finished normally, or that somebody ended from outside, did
/// not end because of an earlier allocation failure still in its output.
fn ended_by_itself(status: ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if matches!(
            status.signal(),
            Some(libc::SIGHUP | libc::SIGINT | libc::SIGKILL | libc::SIGTERM)
        ) {
            return false;
        }
    }
    !status.success()
}

fn last_words(path: &Path) -> std::io::Result<String> {
    let mut file = std::fs::File::open(path)?;
    let length = file.metadata()?.len();
    file.seek(SeekFrom::Start(length.saturating_sub(LAST_WORDS)))?;
    let mut bytes = Vec::new();
    file.take(LAST_WORDS).read_to_end(&mut bytes)?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

/// Whether a line reports a failed GPU allocation. The words are those of the
/// GPU interfaces (`cudaMalloc failed: out of memory`, `CUDA out of memory`,
/// `ErrorOutOfDeviceMemory`), so no engine needs its own entry. A bare "out of
/// memory" may be about main memory and does not count.
fn says_out_of_gpu_memory(output: &str) -> bool {
    const GPU_WORDS: [&str; 11] = [
        "cuda", "hip", "rocm", "xpu", "mps", "gpu", "vulkan", "vk", "metal", "sycl", "musa",
    ];
    output.lines().any(|line| {
        let line = line.to_ascii_lowercase();
        let letters: String = line.chars().filter(char::is_ascii_alphanumeric).collect();
        letters.contains("outofdevicememory")
            || letters.contains("commandbuffercallbackerroroutofmemory")
            || (letters.contains("outofmemory")
                && line
                    .split(|c: char| !c.is_ascii_alphanumeric())
                    .any(|word| GPU_WORDS.iter().any(|gpu| word.starts_with(gpu))))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_allocation_failures_are_recognised_whichever_engine_reports_them() {
        for output in [
            "ggml_backend_cuda_buffer_type_alloc_buffer: allocating 9216.00 MiB on device 0: \
             cudaMalloc failed: out of memory\nGGML_ASSERT(buffer) failed",
            "ggml-cuda.cu:128: CUDA error: out of memory",
            "torch.OutOfMemoryError: CUDA out of memory. Tried to allocate 2.00 GiB.",
            "torch.OutOfMemoryError: HIP out of memory. Tried to allocate 2.00 GiB.",
            "hipMalloc failed: out of memory",
            "vk::Device::allocateMemory: ErrorOutOfDeviceMemory",
            "UR_RESULT_ERROR_OUT_OF_DEVICE_MEMORY",
            "error: Insufficient Memory (kIOGPUCommandBufferCallbackErrorOutOfMemory)",
            "RuntimeError: MPS backend out of memory",
        ] {
            assert!(says_out_of_gpu_memory(output), "{output}");
        }
    }

    #[test]
    fn other_output_is_not_a_gpu_allocation_failure() {
        for output in [
            "",
            "error:0A000041:SSL routines::out of memory",
            "std::bad_alloc: out of memory",
            "cuda device 0 ready\nmain: out of memory",
            "CUDA error: invalid device ordinal",
            "the ship ran out of memory cards",
        ] {
            assert!(!says_out_of_gpu_memory(output), "{output}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn only_an_end_of_its_own_is_blamed_on_gpu_memory() {
        use std::os::unix::process::ExitStatusExt;
        let root = tempfile::tempdir().unwrap();
        let log = root.path().join("engine.log");
        let mut output = vec![b'x'; 40 * 1024];
        output.extend_from_slice(b"\n\xffCUDA error: out of memory\n");
        std::fs::write(&log, output).unwrap();
        let blamed = |raw| EngineExit::observe(ExitStatus::from_raw(raw), Some(&log));
        assert!(blamed(libc::SIGABRT).out_of_gpu_memory);
        assert!(blamed(1 << 8).out_of_gpu_memory);
        assert!(!blamed(0).out_of_gpu_memory);
        assert!(!blamed(libc::SIGTERM).out_of_gpu_memory);
        assert!(!blamed(libc::SIGKILL).out_of_gpu_memory);
        assert!(!EngineExit::observe(ExitStatus::from_raw(1 << 8), None).out_of_gpu_memory);
        // The conclusion only, not the output.
        assert_eq!(
            blamed(1 << 8).to_string(),
            "Managed runtime exited: exit status: 1; it ran out of GPU memory"
        );
    }
}
