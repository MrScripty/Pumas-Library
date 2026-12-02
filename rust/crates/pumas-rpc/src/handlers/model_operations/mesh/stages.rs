//! Progress from trellis.cpp's own stage lines.
//!
//! `trellis-server` has no progress endpoint. It prints each pipeline stage to
//! its standard output as `[N/M] <stage>` and each flow-sampler step as
//! `[flow] [####....] k/n ...`. Pumas reads that output (its runtime log) while
//! a generation runs and turns the lines into `progress` events:
//!
//! - a stage line gives `phase` = the stage name, `step` = N, `total_steps` =
//!   the largest stage count seen so far (the runtime revises M as the cascade
//!   adds stages, for example from 6 to 7);
//! - a sampler line gives `phase` = `"<stage> sampling"`, `step` = k and
//!   `total_steps` = n.
//!
//! The output is untrusted text: a line longer than [`MAX_LINE_BYTES`] is
//! skipped, a stage name stops before any path or parenthesized detail, and an
//! event repeats only when its values change.

/// The longest output line that is parsed; longer lines are skipped whole.
pub(crate) const MAX_LINE_BYTES: usize = 4096;
/// The longest stage name reported.
const MAX_PHASE_CHARS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Progress {
    pub phase: String,
    pub step: u32,
    pub total_steps: u32,
}

#[derive(Debug, Default)]
pub(crate) struct StageParser {
    partial: Vec<u8>,
    skipping: bool,
    stage: Option<String>,
    stage_count: u32,
    last: Option<Progress>,
}

impl StageParser {
    /// Feed newly written output; returns the progress it reports, in order.
    pub(crate) fn push(&mut self, bytes: &[u8]) -> Vec<Progress> {
        let mut events = Vec::new();
        for &byte in bytes {
            if byte == b'\n' || byte == b'\r' {
                if !self.skipping {
                    let line = std::mem::take(&mut self.partial);
                    if let Some(progress) = self.line(&String::from_utf8_lossy(&line)) {
                        if self.last.as_ref() != Some(&progress) {
                            self.last = Some(progress.clone());
                            events.push(progress);
                        }
                    }
                }
                self.partial.clear();
                self.skipping = false;
            } else if !self.skipping {
                if self.partial.len() == MAX_LINE_BYTES {
                    self.partial.clear();
                    self.skipping = true;
                } else {
                    self.partial.push(byte);
                }
            }
        }
        events
    }

    fn line(&mut self, line: &str) -> Option<Progress> {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("[flow] [") {
            let (_, after_bar) = rest.split_once(']')?;
            let (step, total) = fraction(after_bar.split_whitespace().next()?)?;
            let stage = self.stage.as_deref()?;
            return Some(Progress {
                phase: format!("{stage} sampling"),
                step,
                total_steps: total,
            });
        }
        let rest = line.strip_prefix('[')?;
        let (counter, name) = rest.split_once(']')?;
        let (step, total) = fraction(counter)?;
        let phase = phase_name(name);
        if phase.is_empty() || step == 0 {
            return None;
        }
        self.stage_count = self.stage_count.max(total).max(step);
        self.stage = Some(phase.clone());
        Some(Progress {
            phase,
            step,
            total_steps: self.stage_count,
        })
    }
}

/// `N/M` with both parts whole numbers.
fn fraction(text: &str) -> Option<(u32, u32)> {
    let (step, total) = text.trim().split_once('/')?;
    let all_digits = |part: &str| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit());
    if !all_digits(step) || !all_digits(total) {
        return None;
    }
    let (step, total) = (step.parse().ok()?, total.parse().ok()?);
    (total > 0 && step <= total).then_some((step, total))
}

/// A stage's name: its words up to the first path, parenthesized detail or
/// arrow, printable ASCII only, bounded.
fn phase_name(text: &str) -> String {
    let words: Vec<&str> = text
        .split_whitespace()
        .take_while(|word| {
            !(word.contains('/') || word.contains('\\') || word.starts_with('(') || *word == "->")
        })
        .collect();
    words
        .join(" ")
        .chars()
        .filter(|c| c.is_ascii_graphic() || *c == ' ')
        .take(MAX_PHASE_CHARS)
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Lines as the proof's `trellis-server` printed them at resolution 1024.
    const SERVER_OUTPUT: &str = "\
[1/6] preprocess /scratch/work/trellis-req-0.png (BiRefNet bg removal, 1024 cascade)
[2/6] DINOv3 conditioning
      cond tokens=1029 / 1024-cond tokens=4101
[3/6] sparse-structure flow + decode
      [flow] [....................]  0/12    0.0s  starting
      [flow] [#...................]  1/12    1.0s  ~11s left
      [flow] [#...................]  1/12    1.0s  ~11s left
      [flow] [####################] 12/12   10.6s  ~0s left
      [flow] 12 steps, 22 forwards, 10.6s
[4/7] shape SLAT flow (LR 512 -> upsample -> HR 1024 cascade, max_tok=49152)
[5/7] FlexiDualGrid shape decode -> mesh @res1024
[6/7] texture SLAT flow + PBR decode
[7/7] write /scratch/work/trellis-req-0.glb
done in 341.8s -> /scratch/work/trellis-req-0.glb
";

    fn names(events: &[Progress]) -> Vec<(String, u32, u32)> {
        events
            .iter()
            .map(|p| (p.phase.clone(), p.step, p.total_steps))
            .collect()
    }

    #[test]
    fn stage_and_sampler_lines_become_monotonic_progress_without_paths() {
        let mut parser = StageParser::default();
        let events = parser.push(SERVER_OUTPUT.as_bytes());
        let expected = [
            ("preprocess", 1, 6),
            ("DINOv3 conditioning", 2, 6),
            ("sparse-structure flow + decode", 3, 6),
            ("sparse-structure flow + decode sampling", 0, 12),
            ("sparse-structure flow + decode sampling", 1, 12),
            ("sparse-structure flow + decode sampling", 12, 12),
            ("shape SLAT flow", 4, 7),
            ("FlexiDualGrid shape decode", 5, 7),
            ("texture SLAT flow + PBR decode", 6, 7),
            ("write", 7, 7),
        ];
        assert_eq!(
            names(&events),
            expected
                .iter()
                .map(|(phase, step, total)| (phase.to_string(), *step, *total))
                .collect::<Vec<_>>()
        );
        assert!(events.iter().all(|event| !event.phase.contains('/')));
    }

    #[test]
    fn lines_split_across_reads_are_joined_and_overlong_lines_skipped() {
        let mut parser = StageParser::default();
        assert!(parser.push(b"[1/6] prepro").is_empty());
        assert_eq!(
            names(&parser.push(b"cess /tmp/x.png\n")),
            [("preprocess".into(), 1, 6)]
        );
        let mut long = vec![b'['; MAX_LINE_BYTES + 10];
        long.extend_from_slice(b"2/6] hidden\n[2/6] DINOv3 conditioning\n");
        assert_eq!(
            names(&parser.push(&long)),
            [("DINOv3 conditioning".into(), 2, 6)]
        );
        // Malformed counters and sampler lines before any stage report nothing.
        let mut fresh = StageParser::default();
        for line in [
            "[flow] [##] 1/12",
            "[0/6] x",
            "[7/6] x",
            "[a/6] x",
            "[1/0] x",
            "[1/6]",
        ] {
            assert!(
                fresh.push(format!("{line}\n").as_bytes()).is_empty(),
                "{line}"
            );
        }
    }
}
