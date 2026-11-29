//! Native mixed-workspace workload driver (`--bench-workload`).
//!
//! The 4 GB release gate needs numbers from the **product workload**, not from a headless CLI
//! command. This driver executes the portable protocol in
//! `spacetime_bench::workload::WORKLOAD_TEXT` against the real workspace app state — the same
//! `SurfaceBroker`, `ResourceGovernor`, Ring -3 policy, vault, and blocker queue the window uses —
//! while an external sampler watches the process.
//!
//! What this measures:
//! - `boot_ms`: process start -> first painted workspace tile (the window supplies this; headless
//!   runs have no tile, so they report the workload start instead and label the mode),
//! - `tab_switch_ms`: wall time for a hidden tab to be reattached and produce a fresh still,
//! - peak RSS of the running process, read from `/proc/self/status` by the sampler,
//! - optionally sustained CPU percent from sampler deltas.
//!
//! What this does **not** do: claim a gate. It prints the protocol on stdout for a sampler, and the
//! decision about whether the numbers count is made by `spacetime-ctl` after host provenance is
//! checked. A simulated surface is never substituted here; step 3 paints the same RAM-only stills
//! the window paints.

use crate::{WorkspaceApp, AI_TAB, HUMAN_TAB};
use spacetime_ctl::spacetime_bench::simulate;
use spacetime_ctl::spacetime_bench::workload::{
    step_marker, workload_steps, MARK_BEGIN, MARK_END, MARK_UNSUPPORTED, PROTOCOL_VERSION,
    STEP_COUNT,
};
use std::io::Write;
use std::time::Instant;

/// Artificial per-step dwell so a 1 Hz sampler observes every phase.
///
/// Without it, the whole protocol finishes in a few milliseconds and `peak_rss_kb` would miss the
/// phase that actually allocates. 120 ms is far below any realistic sample interval and adds under a
/// second to the run, so it does not bias the numbers toward a favourable result.
const STEP_DWELL_MS: u64 = 120;

#[derive(Default)]
pub struct WorkloadOptions {
    /// Emit the shared synthetic fixture instead of running the workload. Never set by the operator
    /// path; exists so the refusal path is reachable in a real binary.
    pub simulated_surface: bool,
}

fn emit(line: &str) {
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{line}");
}

fn dwell() {
    std::thread::sleep(std::time::Duration::from_millis(STEP_DWELL_MS));
}

fn sample(at_ms: u64, surface: &str) {
    let rss = crate::rss_kb().unwrap_or(0);
    emit(&format!(
        "SPACETIME-WORKLOAD-SAMPLE at_ms={at_ms} rss_kb={rss} surface={surface}"
    ));
}

/// Run the protocol and print it in the shared grammar. Returns the process exit code.
pub fn run(options: &WorkloadOptions) -> i32 {
    let started = Instant::now();
    emit(&format!(
        "# Spacetime native workload protocol v{PROTOCOL_VERSION}"
    ));
    emit(&format!("# steps={STEP_COUNT}"));
    for line in spacetime_ctl::spacetime_bench::workload::WORKLOAD_TEXT.lines() {
        emit(&format!("# {line}"));
    }
    if options.simulated_surface {
        // The operator path never sets this. It exists so the refusal path is reachable in a real
        // binary, and it reuses the shared synthetic fixture rather than inventing pixels.
        for line in simulate::synthetic_trace_lines(true) {
            emit(&line);
        }
        return 0;
    }
    emit(MARK_BEGIN);

    let mut app = WorkspaceApp::default();
    let surface = "real";

    // s1/boot: the app state is constructed by now. A real window records first paint into the
    // app; headless runs have no tile, so the workload start stands in and the mode is labelled.
    emit(&step_marker(&workload_steps()[0]));
    match app.first_paint_ms() {
        Some(ms) => emit(&format!(
            "SPACETIME-WORKLOAD-SAMPLE at_ms={} rss_kb={} surface={surface} boot_ms={ms} mode=window",
            started.elapsed().as_millis(),
            crate::rss_kb().unwrap_or(0)
        )),
        None => emit(&format!(
            "SPACETIME-WORKLOAD-SAMPLE at_ms={} rss_kb={} surface={surface} boot_ms={} mode=headless",
            started.elapsed().as_millis(),
            crate::rss_kb().unwrap_or(0),
            started.elapsed().as_millis()
        )),
    }
    dwell();

    // s2/terminal-attach: the human tab is the default active tile.
    emit(&step_marker(&workload_steps()[1]));
    if app.active_tab_id() != HUMAN_TAB {
        emit(MARK_UNSUPPORTED);
        emit(MARK_END);
        return 2;
    }
    sample(started.elapsed().as_millis() as u64, surface);
    dwell();

    // s3/ai-action: fill title, description, thumbnail through the supervisor channel.
    emit(&step_marker(&workload_steps()[2]));
    for _ in 0..3 {
        app.bench_advance_ai_step();
    }
    sample(started.elapsed().as_millis() as u64, surface);
    dwell();

    // s4/hidden-continue: the AI tab must stay Running without Rendering while hidden.
    emit(&step_marker(&workload_steps()[3]));
    let hidden_ok = app.bench_hidden_ai_keeps_running();
    if !hidden_ok {
        emit("# invariant_failed: hidden AI tab is not Running");
        emit(MARK_END);
        return 3;
    }
    sample(started.elapsed().as_millis() as u64, surface);
    dwell();

    // s5/reattach: switch back and time a fresh still.
    emit(&step_marker(&workload_steps()[4]));
    let switch_start = Instant::now();
    app.bench_switch_tab(AI_TAB);
    let fresh = app.bench_ai_snapshot_present();
    let switch_ms = switch_start.elapsed().as_millis().min(u64::MAX as u128) as u64;
    if !fresh {
        emit("# invariant_failed: no fresh still after reattach");
        emit(MARK_END);
        return 4;
    }
    emit(&format!(
        "SPACETIME-WORKLOAD-SAMPLE at_ms={} rss_kb={} surface={surface} tab_switch_ms={switch_ms}",
        started.elapsed().as_millis(),
        crate::rss_kb().unwrap_or(0)
    ));
    dwell();

    // s6/ring3-blocker: queue an irreversible publish, then resolve it once.
    emit(&step_marker(&workload_steps()[5]));
    app.bench_queue_publish_blocker();
    let resolved = app.bench_resolve_first_blocker(true);
    if !resolved {
        emit("# invariant_failed: publish blocker did not resolve through Ring -3");
        emit(MARK_END);
        return 5;
    }
    sample(started.elapsed().as_millis() as u64, surface);
    dwell();

    // s7/steady: hold both tabs live for a short fixed window.
    emit(&step_marker(&workload_steps()[6]));
    for _ in 0..4 {
        sample(started.elapsed().as_millis() as u64, surface);
        dwell();
    }
    sample(started.elapsed().as_millis() as u64, surface);

    emit(MARK_END);
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    use spacetime_ctl::spacetime_bench::workload::{parse_trace_stream, STEP_COUNT};

    #[test]
    fn protocol_is_well_formed_and_covers_every_step() {
        let run = parse_trace_stream(&simulate::synthetic_trace_lines(false).join("\n"));
        assert!(run.begin_seen && run.end_seen);
        assert_eq!(run.steps_seen.len(), STEP_COUNT);
        assert!(!run.synthetic_surface_detected);
    }

    #[test]
    fn a_simulated_surface_is_visible_to_the_parser() {
        let run = parse_trace_stream(&simulate::synthetic_trace_lines(true).join("\n"));
        assert!(run.synthetic_surface_detected);
    }
}
