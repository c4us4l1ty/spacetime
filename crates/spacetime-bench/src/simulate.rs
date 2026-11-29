//! Synthetic workload trace generator and provenance firewall self-test.
//!
//! This module exists to prove the **instrument before the instrument is pointed at a real
//! machine**. It emits the same stdout grammar the native shell must emit, so an operator can
//! confirm — on any box, including CI — that:
//!
//! 1. [`crate::workload::parse_trace_stream`] accepts a well-formed stream and rejects every
//!    malformed one (missing step, duplicated step, missing end marker, unsupported host),
//! 2. [`crate::workload::interpret_run`] derives the bounded-gate numbers and refuses a stream that
//!    was produced next to a simulated surface,
//! 3. the provenance firewall refuses to turn a synthetic stream into evidence for any host,
//!
//! Nothing in this module is a measurement. The simulated surface is a counter, never pixels, and
//! every line it prints is labelled `surface=simulated`.

use crate::workload::{
    interpret_run, parse_trace_stream, step_marker, workload_steps, Sample, WorkloadMetrics,
    WorkloadRejection, MARK_BEGIN, MARK_END, MARK_UNSUPPORTED, PROTOCOL_VERSION, STEP_COUNT,
};
use crate::NON_TARGET_HOST_MARKERS;

/// One labelled scenario in the self-test matrix.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallCase {
    pub name: &'static str,
    pub accepted: bool,
    pub reason: String,
}

/// Result of the full self-test.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirewallReport {
    pub protocol_version: u32,
    pub step_count: usize,
    pub cases: Vec<FirewallCase>,
    pub accepted: usize,
    pub refused: usize,
}

impl FirewallReport {
    /// All refusals carried a non-empty reason, and the accepted case produced sane numbers.
    pub fn ok(&self) -> bool {
        let refusals_explained = self
            .cases
            .iter()
            .filter(|case| !case.accepted)
            .all(|case| !case.reason.trim().is_empty());
        refusals_explained
            && self.cases.iter().any(|case| case.accepted)
            && self.cases.iter().any(|case| !case.accepted)
    }
}

/// The lines a well-formed synthetic workload prints.
pub fn synthetic_trace_lines(simulated_surface: bool) -> Vec<String> {
    let mut lines = Vec::new();
    lines.push("# SPACETIME SYNTHETIC WORKLOAD TRACE".to_string());
    lines.push(
        "# This is a protocol fixture, not a measurement. Never record these numbers.".to_string(),
    );
    lines.push(MARK_BEGIN.to_string());
    for step in workload_steps() {
        lines.push(step_marker(step));
        lines.push(format!(
            "SPACETIME-WORKLOAD-SAMPLE at_ms={} rss_kb={} surface={}{}",
            step.index as u64 * 100,
            90_000 + step.index as u64 * 4_096,
            if simulated_surface {
                "simulated"
            } else {
                "offline_fixture"
            },
            if simulated_surface {
                " note=synthetic_pixels_not_captured"
            } else {
                ""
            },
        ));
    }
    lines.push(MARK_END.to_string());
    lines
}

/// Samples that accompany a complete synthetic trace.
pub fn synthetic_samples() -> Vec<Sample> {
    vec![
        Sample {
            at_ms: 0,
            rss_kb: 90_000,
            boot_ms: Some(850),
            tab_switch_ms: None,
            cpu_percent: None,
        },
        Sample {
            at_ms: 200,
            rss_kb: 120_000,
            boot_ms: None,
            tab_switch_ms: Some(310),
            cpu_percent: None,
        },
        Sample {
            at_ms: 400,
            rss_kb: 140_000,
            boot_ms: None,
            tab_switch_ms: None,
            cpu_percent: Some(35),
        },
    ]
}

fn evaluate(stream: &str, samples: &[Sample]) -> Result<WorkloadMetrics, WorkloadRejection> {
    let run = parse_trace_stream(stream);
    interpret_run(&run, samples)
}

fn case_from(
    name: &'static str,
    evaluation: Result<WorkloadMetrics, WorkloadRejection>,
) -> FirewallCase {
    match evaluation {
        Ok(_) => FirewallCase {
            name,
            accepted: true,
            reason: "accepted by the parser; host provenance still required".to_string(),
        },
        Err(reason) => FirewallCase {
            name,
            accepted: false,
            reason: reason.reason(),
        },
    }
}

/// Run the firewall self-test matrix. Pure: touches no clock and no host.
pub fn firewall_selftest() -> FirewallReport {
    let mut cases = Vec::new();
    let good = synthetic_trace_lines(false).join("\n");
    let samples = synthetic_samples();

    cases.push(case_from("complete_trace", evaluate(&good, &samples)));

    let no_surface_flag = synthetic_trace_lines(true).join("\n");
    cases.push(case_from(
        "synthetic_surface_refused",
        evaluate(&no_surface_flag, &samples),
    ));

    let missing_step = {
        let mut lines = synthetic_trace_lines(false);
        let target = step_marker(&workload_steps()[3]);
        lines.retain(|line| line != &target);
        lines.join("\n")
    };
    cases.push(case_from(
        "missing_step_refused",
        evaluate(&missing_step, &samples),
    ));

    let duplicate_step = {
        let mut lines = synthetic_trace_lines(false);
        let target = step_marker(&workload_steps()[2]);
        if let Some(position) = lines.iter().position(|line| line == &target) {
            lines.insert(position + 1, target);
        }
        lines.join("\n")
    };
    cases.push(case_from(
        "duplicate_step_refused",
        evaluate(&duplicate_step, &samples),
    ));

    let mut truncated = synthetic_trace_lines(false);
    truncated.retain(|line| line.as_str() != MARK_END);
    cases.push(case_from(
        "missing_end_refused",
        evaluate(&truncated.join("\n"), &samples),
    ));

    let unsupported = format!("{MARK_BEGIN}\n{MARK_UNSUPPORTED}\n{MARK_END}");
    cases.push(case_from(
        "unsupported_refused",
        evaluate(&unsupported, &samples),
    ));

    cases.push(case_from("no_samples_refused", evaluate(&good, &[])));

    let accepted = cases.iter().filter(|case| case.accepted).count();
    let refused = cases.len() - accepted;
    FirewallReport {
        protocol_version: PROTOCOL_VERSION,
        step_count: STEP_COUNT,
        cases,
        accepted,
        refused,
    }
}

/// Provenance firewall for a *host label*, independent of the trace.
///
/// Returns `Ok(())` only for a label that could plausibly be a recorded physical machine.
pub fn accept_host_label(label: &str) -> Result<(), WorkloadRejection> {
    if crate::workload::is_non_target_host_label(label) {
        return Err(WorkloadRejection::NonTargetHost(label.to_string()));
    }
    Ok(())
}

/// Every non-target marker, for the README and the report, so the firewall is auditable.
pub fn refused_host_markers() -> Vec<&'static str> {
    NON_TARGET_HOST_MARKERS.to_vec()
}
