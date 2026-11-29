//! Portable workload protocol shared by the native shell, the CLI launcher, and the CI simulator.
//!
//! The 4 GB release gate needs measurements of the **native mixed workspace**, not of a headless
//! CLI command. This module is the contract that makes that workload reproducible:
//!
//! - [`PROTOCOL_VERSION`] and [`WORKLOAD_TEXT`] define the exact steps, with explicit start/stop
//!   markers on stdout, so a stopwatch and an RSS sampler can be written independently of the
//!   implementation that runs them.
//! - [`parse_trace_stream`] reads that trace stream and derives the three bounded-gate numbers plus
//!   derived metrics, or reports exactly why a stream is not evidence.
//! - [`evaluate_workload_evidence`] applies the provenance firewall. A trace may only be produced
//!   by a real, non-virtual target host. A trace produced next to a simulated surface or on a
//!   CI/virtual machine is *always* refused, and every refusal carries the reason.
//!
//! The simulator in [`crate::simulate`] uses this same protocol to prove the parser and the
//! provenance firewall work. Simulation is explicitly **not** measurement: nothing here can produce
//! `resource_gate = "measured_target_4gb"` from a synthetic or non-target host.

use crate::NON_TARGET_HOST_MARKERS;

/// Bumped whenever the step text or marker grammar changes.
pub const PROTOCOL_VERSION: u32 = 1;

/// Every run prints exactly this mark once, before the first step.
pub const MARK_BEGIN: &str = "SPACETIME-WORKLOAD-BEGIN";
/// Printed by every step, on its own line, as: `SPACETIME-WORKLOAD-STEP n/7 <slug>`.
pub const MARK_STEP: &str = "SPACETIME-WORKLOAD-STEP";
/// Printed exactly once after the last step.
pub const MARK_END: &str = "SPACETIME-WORKLOAD-END";
/// Printed when the implementation cannot execute the protocol at all.
pub const MARK_UNSUPPORTED: &str = "SPACETIME-WORKLOAD-UNSUPPORTED";

/// Number of protocol steps. Changing this is a protocol version bump.
pub const STEP_COUNT: usize = 7;

/// Human-readable protocol, quoted verbatim in the README and the provenance template.
///
/// The steps deliberately mirror the product requirement: a human terminal tab and an AI tab that
/// shows real changes, a hidden tab that keeps working, Ring -3 blockers, and a snapshot reattach.
pub const WORKLOAD_TEXT: &str = "\
Steady state (after launch and window first paint):
  s1/boot:           cold process start -> first usable workspace tile is the boot_ms boundary.
  s2/terminal-attach: human terminal tab attaches; a command line is accepted and echoed.
  s3/ai-action:      the AI tab fills title, description, and thumbnail through the supervisor
                     action channel; this paints one SnapshotOnAction still per action.
  s4/hidden-continue:switch to the human tab; issue N AI actions while the AI tab is hidden and
                     must stay RUNNING without RENDERING.
  s5/reattach:       switch back; a fresh snapshot must appear (tab_switch_ms boundary).
  s6/ring3-blocker:  an irreversible publish queues in the Ring -3 blocker queue; resolve it once.
  s7/steady:         sample RSS/CPU for a fixed window while both tabs stay live.
At the end: peak RSS of the whole process tree is read from the sampler; CPU percent is
(sampler ticks) / (sample window), on the same box, in the same run.";

/// A step in the protocol.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WorkloadStep {
    pub index: usize,
    pub slug: &'static str,
    pub detail: &'static str,
}

const STEPS: [WorkloadStep; STEP_COUNT] = [
    WorkloadStep {
        index: 1,
        slug: "boot",
        detail: "cold start to first usable workspace tile",
    },
    WorkloadStep {
        index: 2,
        slug: "terminal-attach",
        detail: "human terminal tab accepts an echoed command line",
    },
    WorkloadStep {
        index: 3,
        slug: "ai-action",
        detail: "AI tab fills title/description/thumbnail and paints stills",
    },
    WorkloadStep {
        index: 4,
        slug: "hidden-continue",
        detail: "AI keeps RUNNING while hidden; no RENDERING",
    },
    WorkloadStep {
        index: 5,
        slug: "reattach",
        detail: "switch back; fresh snapshot appears",
    },
    WorkloadStep {
        index: 6,
        slug: "ring3-blocker",
        detail: "irreversible publish queues and resolves through Ring -3",
    },
    WorkloadStep {
        index: 7,
        slug: "steady",
        detail: "fixed sampling window with both tabs live",
    },
];

pub fn workload_steps() -> &'static [WorkloadStep] {
    &STEPS
}

/// Marker line for a step, without a trailing newline.
pub fn step_marker(step: &WorkloadStep) -> String {
    format!("{MARK_STEP} {}/{STEP_COUNT} {}", step.index, step.slug)
}

/// A host label that cannot be mistaken for a recorded target machine.
pub fn is_non_target_host_label(label: &str) -> bool {
    let lower = label.to_ascii_lowercase();
    lower.trim().is_empty()
        || NON_TARGET_HOST_MARKERS
            .iter()
            .any(|marker| lower.contains(marker))
}

/// Evidence from a single interpreted run, before provenance is considered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadRun {
    pub steps_seen: Vec<String>,
    pub begin_seen: bool,
    pub end_seen: bool,
    pub unsupported: bool,
    pub traces_read: usize,
    pub synthetic_surface_detected: bool,
}

impl WorkloadRun {
    pub fn complete(&self) -> bool {
        self.begin_seen && self.end_seen && self.steps_seen.len() == STEP_COUNT
    }
}

/// Derived resource figures for one run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkloadMetrics {
    /// Highest sampled RSS of the whole process tree, in KiB.
    pub peak_rss_kb: u64,
    /// Cold start from process launch to the first usable workspace tile.
    pub boot_ms: u64,
    /// Worst-case tab-switch/reattach latency across the run.
    pub tab_switch_ms: u64,
    /// Optional sustained CPU percent over the sampling window.
    pub cpu_percent: Option<u64>,
}

/// Why a trace stream is not acceptable as evidence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorkloadRejection {
    Unsupported,
    MissingBegin,
    MissingEnd,
    MissingStep(String),
    DuplicateStep(String),
    NoTraceSamples,
    SyntheticSurface,
    NonTargetHost(String),
    Inconsistent(String),
}

impl WorkloadRejection {
    pub fn reason(&self) -> String {
        match self {
            Self::Unsupported => {
                "implementation reported the workload as unsupported on this host".to_string()
            }
            Self::MissingBegin => format!("trace is missing the {MARK_BEGIN} marker"),
            Self::MissingEnd => format!("trace is missing the {MARK_END} marker"),
            Self::MissingStep(step) => format!("trace is missing a completed step: {step}"),
            Self::DuplicateStep(step) => format!("trace repeats a step marker: {step}"),
            Self::NoTraceSamples => "sampler recorded no RSS/timing samples".to_string(),
            Self::SyntheticSurface => {
                "trace was produced next to a simulated surface; synthetic pixels are not evidence"
                    .to_string()
            }
            Self::NonTargetHost(label) => format!(
                "host label '{label}' is a CI, virtual, or synthetic host, not a recorded target"
            ),
            Self::Inconsistent(detail) => detail.clone(),
        }
    }
}

/// Parse the workload's stdout.
pub fn parse_trace_stream(stdout: &str) -> WorkloadRun {
    let mut run = WorkloadRun {
        steps_seen: Vec::new(),
        begin_seen: false,
        end_seen: false,
        unsupported: false,
        traces_read: 0,
        synthetic_surface_detected: false,
    };
    for raw in stdout.lines() {
        let line = raw.trim();
        if line == MARK_BEGIN {
            run.begin_seen = true;
        } else if line == MARK_END {
            run.end_seen = true;
        } else if line == MARK_UNSUPPORTED {
            run.unsupported = true;
        } else if let Some(rest) = line.strip_prefix(MARK_STEP) {
            let mut parts = rest.trim().splitn(2, ' ');
            let position = parts.next().unwrap_or_default();
            let slug = parts.next().unwrap_or_default().trim();
            if !slug.is_empty() {
                run.steps_seen.push(format!("{position} {slug}"));
            }
        } else if line.starts_with("SPACETIME-WORKLOAD-SAMPLE") {
            run.traces_read += 1;
            if line.contains("surface=simulated") {
                run.synthetic_surface_detected = true;
            }
        }
    }
    run
}

/// Interpret a trace stream into bounded-gate metrics, or explain the rejection.
pub fn interpret_run(
    run: &WorkloadRun,
    samples: &[Sample],
) -> Result<WorkloadMetrics, WorkloadRejection> {
    if run.unsupported {
        return Err(WorkloadRejection::Unsupported);
    }
    if !run.begin_seen {
        return Err(WorkloadRejection::MissingBegin);
    }
    if !run.end_seen {
        return Err(WorkloadRejection::MissingEnd);
    }
    let expected: Vec<String> = workload_steps()
        .iter()
        .map(|step| format!("{}/{STEP_COUNT} {}", step.index, step.slug))
        .collect();
    for step in &expected {
        if !run.steps_seen.contains(step) {
            return Err(WorkloadRejection::MissingStep(step.clone()));
        }
    }
    if run.steps_seen.len() != expected.len() {
        let duplicated = run
            .steps_seen
            .iter()
            .find(|step| run.steps_seen.iter().filter(|other| other == step).count() > 1);
        if let Some(step) = duplicated {
            return Err(WorkloadRejection::DuplicateStep(step.clone()));
        }
    }
    if run.synthetic_surface_detected {
        return Err(WorkloadRejection::SyntheticSurface);
    }
    if samples.is_empty() {
        return Err(WorkloadRejection::NoTraceSamples);
    }
    let peak_rss_kb = samples
        .iter()
        .map(|sample| sample.rss_kb)
        .max()
        .unwrap_or(0);
    let boot_ms = samples
        .iter()
        .find_map(|sample| sample.boot_ms)
        .ok_or_else(|| WorkloadRejection::Inconsistent("no boot sample recorded".to_string()))?;
    let tab_switch_ms = samples
        .iter()
        .filter_map(|sample| sample.tab_switch_ms)
        .max()
        .ok_or_else(|| {
            WorkloadRejection::Inconsistent("no tab-switch sample recorded".to_string())
        })?;
    let cpu_percent = samples.iter().filter_map(|sample| sample.cpu_percent).max();
    Ok(WorkloadMetrics {
        peak_rss_kb,
        boot_ms,
        tab_switch_ms,
        cpu_percent,
    })
}

/// One sampler observation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sample {
    /// Monotonic milliseconds since the workload process started.
    pub at_ms: u64,
    /// RSS of the whole process tree in KiB.
    pub rss_kb: u64,
    /// Cold start, recorded once.
    pub boot_ms: Option<u64>,
    /// Reattach latency, recorded once per switch.
    pub tab_switch_ms: Option<u64>,
    /// Sustained CPU percent, recorded once at the end.
    pub cpu_percent: Option<u64>,
}

/// Render a bounded measurement file body for a *passing* run, for operator review only.
///
/// This is deliberately gated behind explicit acceptance: callers must pass the host label and the
/// evaluation must have already accepted provenance. Pure function so the CLI and tests share it.
pub fn measurement_file_body(
    target_profile: &str,
    host_label: &str,
    metrics: &WorkloadMetrics,
) -> String {
    let mut out = String::new();
    out.push_str("schema_version=1\n");
    out.push_str(&format!("target_profile={target_profile}\n"));
    out.push_str(&format!("measurement_host={host_label}\n"));
    out.push_str(&format!("peak_rss_kb={}\n", metrics.peak_rss_kb));
    out.push_str(&format!("boot_ms={}\n", metrics.boot_ms));
    out.push_str(&format!("tab_switch_ms={}\n", metrics.tab_switch_ms));
    if let Some(cpu) = metrics.cpu_percent {
        out.push_str(&format!("cpu_percent={cpu}\n"));
    }
    out
}
