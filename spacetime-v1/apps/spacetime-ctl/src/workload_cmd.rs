//! `spacetime-ctl workload` — the operator-facing end of the native workload protocol.
//!
//! Subcommands:
//! - `plan`       print the protocol, the exact commands, and every refusal rule;
//! - `interpret`  read a captured trace, derive metrics, and decide whether they may be evidence;
//! - `selftest`   run the synthetic protocol matrix that proves the parser and firewall.
//!
//! The decision made here is deliberately conservative. `interpret` can accept *well-formed* trace
//! files, but it will not call them evidence unless a host label is supplied that is neither a
//! CI/virtual marker nor contradicted by this process's own host class, and unless the trace carries
//! no simulated-surface marker. Even then it prints `gate=unmeasured` and explains that provenance is
//! out of band, because a file written by the same person who runs the workload is not provenance.

use crate::spacetime_bench::hostclass::detect_host_class;
use crate::spacetime_bench::simulate::{accept_host_label, firewall_selftest};
use crate::spacetime_bench::workload::{
    interpret_run, measurement_file_body, parse_trace_stream, workload_steps, Sample,
    WorkloadRejection, PROTOCOL_VERSION, STEP_COUNT, WORKLOAD_TEXT,
};
use spacetime_types::{Result, SpacetimeError};
use std::fs;
use std::path::Path;

/// Parsed sampler output. One `sample` line per observation, `key=value` pairs.
fn parse_samples(text: &str) -> Result<Vec<Sample>> {
    let mut samples = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if !line.starts_with("SPACETIME-WORKLOAD-SAMPLE") {
            continue;
        }
        let mut at_ms = None;
        let mut rss_kb = None;
        let mut boot_ms = None;
        let mut tab_switch_ms = None;
        let mut cpu_percent = None;
        for token in line.split_whitespace().skip(1) {
            let Some((key, value)) = token.split_once('=') else {
                continue;
            };
            let parsed = value.parse::<u64>().ok();
            match key {
                "at_ms" => at_ms = parsed,
                "rss_kb" => rss_kb = parsed,
                "boot_ms" => boot_ms = parsed,
                "tab_switch_ms" => tab_switch_ms = parsed,
                "cpu_percent" => cpu_percent = parsed,
                _ => {}
            }
        }
        let (Some(at_ms), Some(rss_kb)) = (at_ms, rss_kb) else {
            continue;
        };
        samples.push(Sample {
            at_ms,
            rss_kb,
            boot_ms,
            tab_switch_ms,
            cpu_percent,
        });
    }
    Ok(samples)
}

pub fn cmd_workload(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("plan") => cmd_plan(&args[1..]),
        Some("interpret") => cmd_interpret(&args[1..]),
        Some("selftest") => cmd_selftest(&args[1..]),
        Some(other) => Err(SpacetimeError::new(format!(
            "unknown workload subcommand: {other} (expected plan, interpret, or selftest)"
        ))),
        None => cmd_plan(&[]),
    }
}

fn cmd_plan(args: &[String]) -> Result<()> {
    if let Some(other) = args.first() {
        return Err(SpacetimeError::new(format!(
            "unknown workload plan argument: {other}"
        )));
    }
    println!("workload_protocol_version={PROTOCOL_VERSION}");
    println!("workload_steps={STEP_COUNT}");
    println!("gate=unmeasured");
    println!("performance_claims=unmeasured");
    println!("simulation_is_not_measurement=true");
    println!("provenance=out_of_band");
    println!();
    println!("# steps");
    for step in workload_steps() {
        println!(
            "step={}/{} slug={} detail=\"{}\"",
            step.index, STEP_COUNT, step.slug, step.detail
        );
    }
    println!();
    println!("# protocol");
    for line in WORKLOAD_TEXT.lines() {
        println!("# {line}");
    }
    println!();
    println!("# runbook (execute on the recorded target, never on CI)");
    println!("# 1. identify the host and keep the output out of band:");
    println!(
        "#    bash bench/measurements/capture-host-facts.sh --profile 4gb_potato \
         --host-label <safe-label>"
    );
    println!("# 2. build the release binaries:");
    println!("#    cargo build --release --locked -p spacetime-gui -p spacetime-ctl");
    println!("# 3. run the workload under the sampler:");
    println!("#    python3 bench/workload/sample.py \\");
    println!("#      --out \"$HOME/spacetime-evidence/native-workload.trace\" -- \\");
    println!("#      target/release/spacetime-gui --bench-workload");
    println!("# 4. interpret it next to the host facts:");
    println!("#    target/release/spacetime-ctl workload interpret \\");
    println!("#      --trace \"$HOME/spacetime-evidence/native-workload.trace\" \\");
    println!("#      --host-label <same-safe-label> --profile 4gb_potato");
    println!("# 5. only if accepted, review the bounded file and record provenance out of band.");
    println!();
    println!("# refusal rules (any one rejects the trace)");
    println!("# - missing begin/end marker, any missing or duplicated step");
    println!("# - surface=simulated anywhere in the trace");
    println!("# - no RSS samples, or no boot/tab-switch sample");
    println!(
        "# - host label containing github, actions, runner, azure, synthetic, ci_host, self_test"
    );
    println!("# - this process running on a virtualized or containerized host");
    println!("# - an accepted trace still reports gate=unmeasured; provenance is out of band");
    Ok(())
}

fn cmd_selftest(args: &[String]) -> Result<()> {
    if let Some(other) = args.first() {
        return Err(SpacetimeError::new(format!(
            "unknown workload selftest argument: {other}"
        )));
    }
    let report = firewall_selftest();
    println!("protocol_version={}", report.protocol_version);
    println!("step_count={}", report.step_count);
    println!("cases={}", report.cases.len());
    println!("accepted={}", report.accepted);
    println!("refused={}", report.refused);
    for case in &report.cases {
        println!(
            "case={} result={} reason=\"{}\"",
            case.name,
            if case.accepted { "accept" } else { "refuse" },
            case.reason
        );
    }
    let host = detect_host_class();
    println!("this_host={}", host.summary());
    if !report.ok() {
        return Err(SpacetimeError::new(
            "workload firewall self-test is not self-consistent",
        ));
    }
    Ok(())
}

fn cmd_interpret(args: &[String]) -> Result<()> {
    let mut trace = None;
    let mut host_label = None;
    let mut profile = None;
    let mut out = None;
    let mut index = 0;
    while index < args.len() {
        let name = args[index].as_str();
        let value = args
            .get(index + 1)
            .ok_or_else(|| SpacetimeError::new(format!("missing value for {name}")))?;
        if value.starts_with('-') || value.is_empty() || value.chars().any(char::is_control) {
            return Err(SpacetimeError::new(format!("invalid value for {name}")));
        }
        match name {
            "--trace" => trace = Some(value.clone()),
            "--host-label" => host_label = Some(value.clone()),
            "--profile" => profile = Some(value.clone()),
            "--out" => out = Some(value.clone()),
            _ => {
                return Err(SpacetimeError::new(format!(
                    "unknown workload flag: {name}"
                )))
            }
        }
        index += 2;
    }
    let trace = trace.ok_or_else(|| SpacetimeError::new("missing flag --trace"))?;
    let trace_text = fs::read_to_string(Path::new(&trace))
        .map_err(|error| SpacetimeError::new(format!("could not read trace {trace}: {error}")))?;
    if trace_text.len() > 8 * 1024 * 1024 {
        return Err(SpacetimeError::new("trace file exceeds 8 MiB bound"));
    }
    let samples = parse_samples(&trace_text)?;
    let run = parse_trace_stream(&trace_text);
    let host = detect_host_class();

    println!("trace={trace}");
    println!(
        "trace_digest=sha256:{}",
        spacetime_types::sha256_hex(trace_text.as_bytes())
    );
    println!("steps_seen={}/{}", run.steps_seen.len(), STEP_COUNT);
    println!("samples={}", samples.len());
    println!("this_host={}", host.summary());

    let metrics = match interpret_run(&run, &samples) {
        Ok(metrics) => metrics,
        Err(rejection) => {
            println!("accepted=false");
            println!("rejection={}", describe(&rejection));
            println!("gate=unmeasured");
            return Err(SpacetimeError::new(rejection_message(&rejection)));
        }
    };
    println!(
        "metrics peak_rss_kb={} boot_ms={} tab_switch_ms={} cpu_percent={}",
        metrics.peak_rss_kb,
        metrics.boot_ms,
        metrics.tab_switch_ms,
        metrics
            .cpu_percent
            .map(|value| value.to_string())
            .unwrap_or_else(|| "unavailable".to_string())
    );

    if host.virtualized {
        println!("accepted=false");
        println!(
            "rejection=this process is running on a virtualized or containerized host ({}); \
             the release baseline must be a recorded physical machine",
            host.summary()
        );
        println!("gate=unmeasured");
        return Err(SpacetimeError::new(
            "workload evidence refused: virtualized host",
        ));
    }

    let Some(label) = host_label else {
        println!("accepted=false");
        println!("rejection=no --host-label supplied, so the trace cannot be tied to any machine");
        println!("gate=unmeasured");
        return Err(SpacetimeError::new("workload interpret needs --host-label"));
    };
    if let Err(rejection) = accept_host_label(&label) {
        println!("accepted=false");
        println!("rejection={}", rejection_message(&rejection));
        println!("gate=unmeasured");
        return Err(SpacetimeError::new("host label is a non-target marker"));
    }

    println!("accepted=true");
    println!("gate=unmeasured");
    println!("provenance=out_of_band_review_required");
    if let Some(profile) = profile {
        let body = measurement_file_body(&profile, &label, &metrics);
        println!("bounded_measurement_review:");
        for line in body.lines() {
            println!("  {line}");
        }
        if let Some(out) = out {
            fs::write(Path::new(&out), &body).map_err(|error| {
                SpacetimeError::new(format!("could not write measurement draft {out}: {error}"))
            })?;
            println!("draft_written={out}");
            println!("warning=this draft is a shape-only artifact, not a measured gate");
            println!("warning=review it against out-of-band provenance before it is used");
        }
    }
    Ok(())
}

fn describe(rejection: &WorkloadRejection) -> &'static str {
    match rejection {
        WorkloadRejection::Unsupported => "unsupported",
        WorkloadRejection::MissingBegin => "missing_begin",
        WorkloadRejection::MissingEnd => "missing_end",
        WorkloadRejection::MissingStep(_) => "missing_step",
        WorkloadRejection::DuplicateStep(_) => "duplicate_step",
        WorkloadRejection::NoTraceSamples => "no_samples",
        WorkloadRejection::SyntheticSurface => "synthetic_surface",
        WorkloadRejection::NonTargetHost(_) => "non_target_host",
        WorkloadRejection::Inconsistent(_) => "inconsistent",
    }
}

fn rejection_message(rejection: &WorkloadRejection) -> String {
    rejection.reason()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spacetime_bench::simulate::{synthetic_samples, synthetic_trace_lines};

    #[test]
    fn samples_parse_from_the_shared_grammar() {
        let trace = synthetic_trace_lines(false).join("\n");
        let samples = parse_samples(&trace).unwrap();
        assert_eq!(samples.len(), STEP_COUNT);
        assert!(samples.iter().all(|sample| sample.rss_kb > 0));
    }

    #[test]
    fn simulated_trace_is_refused_before_provenance_is_considered() {
        let trace = synthetic_trace_lines(true).join("\n");
        let run = parse_trace_stream(&trace);
        let err = interpret_run(&run, &synthetic_samples()).unwrap_err();
        assert_eq!(err, WorkloadRejection::SyntheticSurface);
    }

    #[test]
    fn a_complete_trace_with_samples_interprets_to_bounded_numbers() {
        let trace = synthetic_trace_lines(false).join("\n");
        let metrics =
            interpret_run(&parse_trace_stream(&trace), &synthetic_samples()).expect("valid trace");
        assert!(metrics.peak_rss_kb >= 90_000);
        assert!(metrics.boot_ms >= 1);
        assert!(metrics.tab_switch_ms >= 1);
    }
}
