//! Host and process memory, as the operating system reports it.
//!
//! One reader for every platform: Linux reports a process's resident set
//! (`VmRSS`), Windows its working set, macOS its resident size. The host's
//! physical memory is the installed total (`MemTotal` on Linux,
//! `ullTotalPhys` on Windows).

use sysinfo::{MemoryRefreshKind, Pid, ProcessRefreshKind, ProcessesToUpdate, System};

/// The resident memory of one process, in bytes; `None` when the process is
/// gone or the platform does not report it.
pub fn process_resident_bytes(pid: u32) -> Option<u64> {
    let mut system = System::new();
    let target = Pid::from_u32(pid);
    system.refresh_processes_specifics(
        ProcessesToUpdate::Some(&[target]),
        true,
        ProcessRefreshKind::new().with_memory(),
    );
    system.process(target).map(sysinfo::Process::memory)
}

/// The host's physical memory, in bytes; `None` when it is not reported.
pub fn physical_memory_bytes() -> Option<u64> {
    let mut system = System::new();
    system.refresh_memory_specifics(MemoryRefreshKind::new().with_ram());
    Some(system.total_memory()).filter(|total| *total > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_and_host_report_their_memory() {
        let resident = process_resident_bytes(std::process::id()).expect("own resident memory");
        let total = physical_memory_bytes().expect("physical memory");
        // A running test binary holds at least a page and less than the host.
        assert!(resident >= 4096, "{resident}");
        assert!(resident < total, "{resident} of {total}");
    }
}
