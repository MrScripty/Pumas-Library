//! Reading NVIDIA's `nvidia-smi`: the only place Pumas runs it to learn
//! about the GPUs.

use crate::platform::child_environment;
use crate::platform::time_limit::{
    output_within, Attempt, ProbeFailure, ProbeGate, PAUSE_AFTER_TIMEOUT, PROBE_TIME_LIMIT,
};
use std::process::Command;

pub(crate) const PROGRAM: &str = "nvidia-smi";

/// What it prints when its driver runs and has no GPU.
const NO_DEVICES: &str = "No devices were found";

/// The fields of one reading, in the order [`parse`] takes them. The name
/// comes last, so that a name with commas stays whole.
const FIELDS: &str = "index,uuid,pci.bus_id,driver_version,utilization.gpu,temperature.gpu,\
                      memory.used,memory.free,memory.total,name";

/// One GPU, as `nvidia-smi` reports it at this moment.
#[derive(Debug, Clone, PartialEq)]
#[allow(dead_code)] // The GPU monitor reads the rest once it moves here.
pub(crate) struct NvidiaGpu {
    /// Its number in PCI bus order.
    pub index: u32,
    /// `GPU-...`. It names one card for good, so it stays inside Pumas.
    pub uuid: String,
    /// `00000000:02:00.0`.
    pub pci_bus_id: String,
    pub driver_version: String,
    pub utilization_percent: Option<f32>,
    pub temperature_celsius: Option<f32>,
    pub memory: NvidiaMemory,
    pub name: String,
}

/// A GPU's memory figures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NvidiaMemory {
    Bytes {
        used: u64,
        /// Less than the rest of the total: the driver keeps some memory for
        /// itself and counts it as neither.
        free: u64,
        total: u64,
    },
    /// The driver says the GPU has no memory of its own to report, as on
    /// computers whose CPU and GPU share one memory.
    NotSupported,
    /// The figures were missing or not numbers.
    Unreadable,
}

/// Every GPU in one reading.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct NvidiaReading {
    /// In PCI bus order. Empty when the driver runs and has no GPU.
    pub gpus: Vec<NvidiaGpu>,
    /// The numbers of the lines that describe no GPU Pumas can read, as for a
    /// card that fell off the bus. The other cards still count, unless the
    /// tool ends with a failure: then there is no reading at all.
    pub unread_lines: Vec<usize>,
}

/// Every GPU now.
pub(crate) fn read() -> Result<NvidiaReading, ProbeFailure> {
    static GATE: ProbeGate = ProbeGate::new(PROBE_TIME_LIMIT, PAUSE_AFTER_TIMEOUT);
    if !cfg!(feature = "gpu-monitor") {
        return Err(ProbeFailure::Failed(
            "this build of Pumas leaves GPU tools out (no gpu-monitor feature)".into(),
        ));
    }
    GATE.run(|attempt| {
        let query = format!("--query-gpu={FIELDS}");
        run(&[&query, "--format=csv,noheader,nounits"], attempt).map(|output| parse(&output))
    })
}

/// The output of `nvidia-smi` with `arguments`.
fn run(arguments: &[&str], attempt: &Attempt) -> Result<String, ProbeFailure> {
    let mut command = Command::new(PROGRAM);
    child_environment::apply_owned_child_environment(&mut command);
    // Owned children do not inherit this, but on a host that finds the
    // driver's own libraries through it, nvidia-smi does not start without.
    if let Some(path) = std::env::var_os("LD_LIBRARY_PATH") {
        command.env("LD_LIBRARY_PATH", path);
    }
    let output = output_within(command.args(arguments), attempt)?;
    let text = String::from_utf8_lossy(&output.stdout).into_owned();
    // It calls this a failure (exit status 6), but it is an answer.
    if !output.status.success() && !text.contains(NO_DEVICES) {
        let said = |bytes: &[u8]| {
            String::from_utf8_lossy(bytes)
                .lines()
                .map(str::trim)
                .find(|line| !line.is_empty())
                .map(str::to_owned)
        };
        // It explains most failures on its standard output.
        let reason = said(&output.stderr)
            .or_else(|| said(&output.stdout))
            .unwrap_or_else(|| output.status.to_string());
        return Err(ProbeFailure::Failed(reason));
    }
    Ok(text)
}

/// The GPUs of a reading of [`FIELDS`] in `csv,noheader,nounits`.
pub(crate) fn parse(output: &str) -> NvidiaReading {
    let mut reading = NvidiaReading::default();
    for (number, line) in output.lines().enumerate() {
        match parse_line(line) {
            Some(gpu) => reading.gpus.push(gpu),
            None if line.trim().is_empty() || line.contains(NO_DEVICES) => {}
            None => reading.unread_lines.push(number + 1),
        }
    }
    reading
}

fn parse_line(line: &str) -> Option<NvidiaGpu> {
    const MIB: u64 = 1024 * 1024;
    let mut fields = line.splitn(10, ',').map(str::trim);
    let index = fields.next()?.parse().ok()?;
    let uuid = fields.next()?.to_owned();
    let pci_bus_id = fields.next()?.to_owned();
    let driver_version = fields.next()?.to_owned();
    let utilization_percent = fields.next()?.parse().ok();
    let temperature_celsius = fields.next()?.parse().ok();
    let (used, free, total) = (fields.next()?, fields.next()?, fields.next()?);
    let memory = match (used.parse::<u64>(), total.parse::<u64>()) {
        (Ok(used), Ok(total)) => NvidiaMemory::Bytes {
            used: used.saturating_mul(MIB),
            free: free
                .parse()
                .unwrap_or_else(|_| total.saturating_sub(used))
                .saturating_mul(MIB),
            total: total.saturating_mul(MIB),
        },
        _ if matches!(total, "[N/A]" | "[Not Supported]") => NvidiaMemory::NotSupported,
        _ => NvidiaMemory::Unreadable,
    };
    Some(NvidiaGpu {
        index,
        uuid,
        pci_bus_id,
        driver_version,
        utilization_percent,
        temperature_celsius,
        memory,
        name: fields.next()?.to_owned(),
    })
}
