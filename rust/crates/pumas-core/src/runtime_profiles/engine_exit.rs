//! How a managed engine ended by itself, and what a request that was talking
//! to it may be told.

use crate::models::RuntimeProfileId;
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::process::ExitStatus;
use std::sync::{Arc, OnceLock};

/// How much of the end of an engine's output is searched for its last words.
const LAST_WORDS: u64 = 16 * 1024;

/// An engine's end that nobody asked for. Holds conclusions only, never the
/// engine's output, so it can be passed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineExit {
    /// The process' exit status, e.g. `signal: 6 (SIGABRT)`.
    pub status: String,
    /// Where the engine's output last says that it ran out of GPU memory, in
    /// bytes from its start; `None` when its last words do not.
    gpu_memory_at: Option<u64>,
}

impl EngineExit {
    pub(crate) fn observe(status: ExitStatus, log_file: Option<&Path>) -> Self {
        let reported = log_file
            .filter(|_| ended_by_itself(status))
            .and_then(|path| {
                gpu_memory_reported_at(path).unwrap_or_else(|error| {
                    tracing::warn!(%error, "Output of the ended runtime is unreadable");
                    None
                })
            });
        Self {
            status: status.to_string(),
            gpu_memory_at: reported,
        }
    }

    /// Whether the engine said that it ran out of GPU memory after its output
    /// was `output_length` bytes long.
    fn out_of_gpu_memory_since(&self, output_length: u64) -> bool {
        self.gpu_memory_at.is_some_and(|at| at >= output_length)
    }

    /// Whether the engine said that it ran out of GPU memory after the request
    /// that noted `launch` began. An engine can survive such a failure, so
    /// what it said before does not explain that request's end.
    pub fn out_of_gpu_memory_during(&self, launch: &OwnedRuntimeLaunch) -> bool {
        self.out_of_gpu_memory_since(launch.output_length)
    }
}

impl std::fmt::Display for EngineExit {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(formatter, "Managed runtime exited: {}", self.status)?;
        if self.gpu_memory_at.is_some() {
            formatter.write_str("; its last output says that it ran out of GPU memory")?;
        }
        Ok(())
    }
}

/// One launch of a profile's process, noted by a request before it begins.
#[derive(Debug, Clone)]
pub struct OwnedRuntimeLaunch {
    pub(super) profile_id: RuntimeProfileId,
    pub(super) generation: u64,
    /// How much the process had written when the request began.
    pub(super) output_length: u64,
    /// Shared with the launch's session, so it outlasts that session.
    pub(super) exit: Arc<OnceLock<EngineExit>>,
}

/// What became of a launch, for a request that lost its connection to it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum OwnedRuntimeFate {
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
/// Windows does not tell an end from outside from any other failure.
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

fn gpu_memory_reported_at(path: &Path) -> std::io::Result<Option<u64>> {
    let mut file = std::fs::File::open(path)?;
    let mut at = file.metadata()?.len().saturating_sub(LAST_WORDS);
    file.seek(SeekFrom::Start(at))?;
    let mut bytes = Vec::new();
    file.take(LAST_WORDS).read_to_end(&mut bytes)?;
    let mut reported = None;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        if says_out_of_gpu_memory(&String::from_utf8_lossy(line)) {
            reported = Some(at);
        }
        at += line.len() as u64;
    }
    Ok(reported)
}

/// Whether a line reports a failed GPU allocation. The words are those of the
/// GPU interfaces (`cudaMalloc failed: out of memory`, `CUDA out of memory`,
/// `ErrorOutOfDeviceMemory`), so no engine needs its own entry. A bare "out of
/// memory" may be about main memory and does not count.
fn says_out_of_gpu_memory(line: &str) -> bool {
    const GPU_WORDS: [&str; 11] = [
        "cuda", "hip", "rocm", "xpu", "mps", "gpu", "vulkan", "vk", "metal", "sycl", "musa",
    ];
    let line = line.to_ascii_lowercase();
    let letters: String = line.chars().filter(char::is_ascii_alphanumeric).collect();
    letters.contains("outofdevicememory")
        || letters.contains("commandbuffercallbackerroroutofmemory")
        || (letters.contains("outofmemory")
            && line
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|word| GPU_WORDS.iter().any(|gpu| word.starts_with(gpu))))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gpu_allocation_failures_are_recognised_whichever_engine_reports_them() {
        for output in [
            "ggml_backend_cuda_buffer_type_alloc_buffer: allocating 9216.00 MiB on device 0: \
             cudaMalloc failed: out of memory",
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
            "main: out of memory",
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
        let ended = |raw| EngineExit::observe(ExitStatus::from_raw(raw), Some(&log));
        let blamed = |raw| ended(raw).out_of_gpu_memory_since(0);
        assert!(blamed(libc::SIGABRT));
        assert!(blamed(1 << 8));
        assert!(!blamed(0));
        assert!(!blamed(libc::SIGTERM));
        assert!(!blamed(libc::SIGKILL));
        let silent = EngineExit::observe(ExitStatus::from_raw(1 << 8), None);
        assert!(!silent.out_of_gpu_memory_since(0));
        // A failure that the engine survived does not explain a later end.
        let reported_at = 40 * 1024 + 1;
        assert!(ended(1 << 8).out_of_gpu_memory_since(reported_at));
        assert!(!ended(1 << 8).out_of_gpu_memory_since(reported_at + 1));
        // The conclusion only, not the output.
        assert_eq!(
            ended(1 << 8).to_string(),
            "Managed runtime exited: exit status: 1; its last output says that it ran out of GPU \
             memory"
        );
    }
}
