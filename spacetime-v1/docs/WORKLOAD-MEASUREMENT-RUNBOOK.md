# Native workload measurement — runbook

Date: 2026-11-29
Status: **instrument complete, target unmeasured.** `resource_gate` remains `"unmeasured_target_4gb"`.

## Why this exists

The release gate needs measurements of the **native mixed workspace**, not of a headless CLI
command. Before this runbook, `docs/TARGET-MEASUREMENT-READINESS.md` recorded the blocker in
plain terms: the profiler covered three headless CLI commands only, and could not measure cold
startup, tab switching, or snapshot cost. Nothing in the repository defined *what to run* on the
target, so "measure the potato" had no executable meaning.

This runbook supplies that meaning: one protocol, one sampler, one interpreter, one refusal rule.
It can be exercised end to end on any machine today — including CI — and it produces the three
numbers the gate wants without being able to launder a non-target host into a pass.

## The pieces

| Piece | Where | What it does |
| --- | --- | --- |
| Protocol | `crates/spacetime-bench/src/workload.rs` | 7 steps, explicit begin/step/end markers, one text definition shared by every consumer |
| Workload driver | `apps/spacetime-gui/src/workload.rs` (`--bench-workload`) | Runs the steps against the real `SurfaceBroker`, governor, vault, and Ring -3 queue |
| Sampler | `bench/workload/sample.py` | Runs the driver, samples RSS of the whole process tree, writes the trace |
| Interpreter | `spacetime-ctl workload interpret` | Derives `peak_rss_kb`, `boot_ms`, `tab_switch_ms`, `cpu_percent`; decides admissibility |
| Host class | `crates/spacetime-bench/src/hostclass.rs` | Detects hypervisor/container breadcrumbs so a VM cannot pass as the potato |
| Firewall self-test | `spacetime-ctl workload selftest` | Proves the parser accepts a good trace and refuses every malformed or simulated one |

## The protocol

```
s1/boot            process start -> first usable workspace tile          (boot_ms)
s2/terminal-attach human tab accepts an echoed command line
s3/ai-action       AI fills title, description, thumbnail -> stills      (one SnapshotOnAction each)
s4/hidden-continue AI stays RUNNING, not RENDERING, while hidden
s5/reattach        switch back -> fresh still                            (tab_switch_ms)
s6/ring3-blocker   irreversible publish queues and resolves through Ring -3
s7/steady          fixed sampling window with both tabs live             (peak RSS, CPU)
```

Every run prints:

```
SPACETIME-WORKLOAD-BEGIN
SPACETIME-WORKLOAD-STEP 1/7 boot
SPACETIME-WORKLOAD-SAMPLE at_ms=... rss_kb=... surface=real boot_ms=... mode=...
...
SPACETIME-WORKLOAD-END
```

`surface=simulated` in any sample makes the whole trace inadmissible. A run that cannot execute the
protocol prints `SPACETIME-WORKLOAD-UNSUPPORTED` and exits non-zero rather than a partial trace.

## Run it on the target, in four commands

```sh
# 1. identify the machine (output stays out of band)
bash bench/measurements/capture-host-facts.sh --profile 4gb_potato --host-label potato-lab \
  > "$HOME/spacetime-evidence/host-facts.txt"

# 2. build release binaries
cargo build --release --locked -p spacetime-gui -p spacetime-ctl

# 3. measure
python3 bench/workload/sample.py \
  --out "$HOME/spacetime-evidence/native-workload.trace" -- \
  target/release/spacetime-gui --bench-workload

# 4. interpret
target/release/spacetime-ctl workload interpret \
  --trace "$HOME/spacetime-evidence/native-workload.trace" \
  --host-label potato-lab --profile 4gb_potato
```

Step 4 prints `accepted=true`, `gate=unmeasured`, and a **draft** bounded measurement body. The
draft is a shape-only artifact. It becomes evidence only after:

1. the raw trace and its SHA-256 are retained out of band,
2. `bench/measurements/PROVENANCE-TEMPLATE.md` is filled on the machine and signed by an operator,
3. a distinct reviewer checks the evidence out of band,
4. `spacetime-ctl machine provenance --measurement <file> --provenance <file> --attestation
   <chain>` accepts the triple, and `machine gate` with the same three flags reports
   `release_gate=measured_target_4gb`.

Step 4's text fields alone are not enough any more: `--attestation` supplies two independent
signatures over all thirteen signed fields, so an operator and reviewer who never signed cannot be
typed into existence. See `docs/ADR-0011-signed-provenance-attestation.md`.

Until all four happen, every report keeps `resource_gate = "unmeasured_target_4gb"` and
`performance_claims = "unmeasured"`.

## What the firewall refuses, and why it is not paranoia

The gate's whole value is that it cannot be satisfied by accident. `interpret` refuses a trace when:

- the begin/end marker is missing, or any of the seven steps is missing or duplicated,
- any sample carries `surface=simulated` — synthetic pixels are not a captured surface,
- there are no RSS samples, or no boot/tab-switch sample exists,
- the `--host-label` contains `github`, `actions`, `runner`, `azure`, `synthetic`, `ci_host`, or
  `self_test`,
- **the interpreting process itself is running on a virtualized or containerized host** — detected
  from DMI, `/proc/cpuinfo`, `/sys/hypervisor`, `/run/systemd/container`, and `/.dockerenv`.

The last rule is the important one. The coding sandbox and GitHub Actions are containers on
virtual machines. Without that rule, a CI run would produce a perfect-looking trace, and the only
thing standing between it and a false release claim would be somebody remembering not to use it.
Now the tool says no, with a reason, on its own.

The same question comes up one step later, at `machine gate --attestation`: a signed chain can be
genuine and still not be a release. The gate therefore prints `attesting_host=` and `ci_marker=`
alongside the verdict, and withholds the release as `unmeasured_virtual_host` or
`unmeasured_ci_host` when the process that is asking is not the recorded physical machine. A
verified chain on your laptop is real attribution, not a measurement.

## Verify the instrument before trusting it

```sh
spacetime-ctl workload plan        # protocol, runbook, and refusal rules
spacetime-ctl workload selftest    # accept/refuse matrix; prints this host's class
python3 bench/workload/test_sample.py
```

CI runs all three on every push, plus one real `--bench-workload` execution under the sampler with
the result expected to be **refused** because CI is not a recorded target. That refusal is the
regression test: if the firewall ever starts accepting CI, CI fails.

## Honest limits

- RSS is sampled at an interval (default 50 ms), so a spike shorter than the interval can be missed.
  `ru_maxrss` is recorded alongside and the larger of the two is used.
- `--bench-workload` drives the product state machine without a window. It exercises the real
  surface broker, governor, policy, vault, and blockers, but not the GPU/window compositor. The
  window path reports `boot_ms` from first paint when a window is present; headless traces say
  `mode=headless` and are labelled as such in the trace.
- `cpu_percent` is a whole-tree average over the run, not a steady-state reading.
- The host-class detector is a classifier, not a boundary. It stops accidents, not adversaries.
- Nothing here measures the guest VM, a browser tab, or concurrent human workloads. Those remain
  open until they exist as product surfaces.

## Where this sits on the roadmap

This closes the *instrumentation* half of the measured-baseline gate and leaves the *measurement*
half — which requires the physical machine — untouched. It is deliberately sized so the potato run
is now one evening of work, not a design project.
