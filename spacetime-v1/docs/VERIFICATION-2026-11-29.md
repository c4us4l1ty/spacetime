# Verification — native workload protocol and provenance firewall — 2026-11-29

## Authoritative result

- Branch: `arena/feb004bd-spacetime`, branched from `04e8cf292ce9fbaf9f04879555e5c57421e77c52`
  of `main`.
- Scope: the workload protocol (`crates/spacetime-bench/src/{workload,simulate,hostclass}.rs`), the
  `spacetime-gui --bench-workload` driver and first-paint clock, `workload plan|interpret|selftest`,
  `bench/workload/{sample.py,test_sample.py}`, verify gate 41, and one CI step.
- Governing documents: `docs/WORKLOAD-MEASUREMENT-RUNBOOK.md`, `docs/TARGET-MEASUREMENT-READINESS.md`.

**Status: green end to end.** Workflow run
`46240041828` on `arena/feb004bd-spacetime` passes all three jobs, including the new
**Native workload protocol and sampler** step, `Tests`, `Clippy`, `Release build`, the 41-gate
end-to-end report, and the Rust 1.88 compatibility job.

## What this adds, and what it deliberately does not

The measured 4 GB baseline had no executable definition: no code said what to run on the target,
and no code could tell a real measurement from a synthetic one. This increment supplies the
instrument and the refusal rule, and leaves the physical run untouched.

Added:

1. A seven-step protocol (`workload.rs`) with `BEGIN`/`STEP n/7`/`END` markers and a documented
   grammar, plus `interpret_run` which derives `peak_rss_kb`, `boot_ms`, `tab_switch_ms`, and
   `cpu_percent` or rejects the trace with a typed reason.
2. `hostclass::detect_host_class`, which reads DMI, `/proc/cpuinfo`, `/sys/hypervisor`,
   `/run/systemd/container`, and `/.dockerenv`.
3. `simulate::firewall_selftest`, a seven-case matrix: one well-formed trace accepted, six refused,
   every refusal carrying a reason.
4. `spacetime-gui --bench-workload`, which drives the real `SurfaceBroker`, governor, vault, and
   Ring -3 blocker queue, and `WorkspaceApp::first_paint_ms` for the window path.
5. `spacetime-ctl workload plan|interpret|selftest`. `interpret` ends every run with
   `gate=unmeasured`.
6. `bench/workload/sample.py`, whole-process-tree RSS sampling with six unit tests, and one CI step
   that runs the workload under the sampler and requires the interpreter to **refuse** it.

Not added: any measurement, any change to `resource_gate`, `performance_claims`, or `block3_done`.

## What was exercised, and how

| Check | Where |
| --- | --- |
| rustfmt clean on the CI toolchain | `Format check`, after one automated formatting pass |
| Clippy `-D warnings` clean | `Clippy` |
| `cargo test --workspace --all-targets` | `Tests`, including 4 new Rust tests across 3 crates |
| 41 end-to-end gates, 0 failed | `End-to-end verification` |
| Protocol, refusal matrix, refusal on a CI host | `Native workload protocol and sampler` |
| Sampler semantics | `python3 bench/workload/test_sample.py`, 6 tests |
| Rust 1.88 compatibility for the UI crate | `Native UI Rust 1.88 compatibility` |

The CI step is deliberately a **negative** test: it runs the actual protocol on the CI machine and
requires `interpret` to refuse the trace, because the runner is a virtualized host and its label
carries a CI marker. If the firewall ever starts accepting CI, CI fails.

## The formatting detour, recorded honestly

The first three CI attempts failed, all on process rather than logic:

1. **Format check** (`46239028564`) — 14 files were not rustfmt-clean. The sandbox has no Rust
   toolchain and cannot reach `static.rust-lang.org`, so formatting could not be applied locally.
2. **Format helper YAML** (`46239397168`) — a multi-line `git commit -m` string broke block-scalar
   parsing. The workflow failed in 0 s.
3. **Helper toolchain** (`46239462835`) — `taiki-e/install-action` provides a bare `rustfmt` binary
   with no `cargo` on `PATH`. The helper was switched to `dtolnay/rust-toolchain@stable`.
4. Formatting was then applied by the helper on the real CI toolchain and committed back
   (`20aca2f`), followed by the Clippy fix (`c1f822b`) and green run `46240041828`.

Two lessons are worth keeping. A push made with `GITHUB_TOKEN` does **not** trigger further
workflows, so a formatting-only commit needs a following push to get a real verdict. And the
sandbox cannot reach the Actions log or artifact blob hosts, so CI diagnostics had to come from
check-run annotations, which are truncated to eight lines — which is why the run took six rounds
instead of one.

## What this does **not** claim

- **No measurement.** Nothing here reads a target machine. `resource_gate` remains
  `"unmeasured_target_4gb"`, `performance_claims` remains `"unmeasured"`, and `block3_done`
  remains `false`.
- **No provenance.** An accepted trace still reports `gate=unmeasured`. Physical provenance is
  out of band, per `bench/measurements/PROVENANCE-TEMPLATE.md`. The provenance-consuming gate now
  exists (increment below), but it has nothing to consume until someone measures the potato.
- **No sandbox claim.** `hostclass` is a classifier. Every signal it reads is spoofable by a guest;
  it stops accidents, not adversaries.
- **Not the whole product workload.** `--bench-workload` drives the product state machine without a
  window. It exercises the real surface broker, governor, policy, vault, and blocker queue, but not
  the GPU/window compositor, a guest VM, or a browser tab. Headless traces are labelled
  `mode=headless`.
- **No hardware.** The 4 GB potato machine is still required for the gate, and the run is still one
  evening of operator work described in the runbook.

## Increment: the provenance gate consumes signatures

Run `46250343629` — three jobs green, all 41 gates pass.

The gate previously trusted twelve `key=value` lines in a text file. Anyone who could type could
satisfy it, which is exactly the property a provenance gate must not have. It now also consumes a
signed chain: thirteen fields, two distinct keys, per-role domain separation, and a bundle-binding
check that the signed record covers *this* measurement digest. A forged signature, a dropped field,
a role swap, or a valid chain for a different bundle is rejected with a non-zero exit.

`provenance keygen|verify|show` performs the signing and checking. The keys are 63-bit structural
fixtures — enough to prove the protocol and to make a silent regression impossible, nowhere near
production cryptography, and the tool says so on every run. A blank template cannot verify; `keygen`
proves its own key pair on a probe before printing anything.

### Where release is withheld

Signatures answer "is this record real?". They cannot answer "was this decided on the recorded
machine?". The gate therefore prints `attesting_host=` and `ci_marker=` and withholds release as
`unmeasured_virtual_host` or `unmeasured_ci_host` unless the process asking is the physical box.
Only the verified state is downgraded, so every other label still names the reason that applied.

`provenance_gate=` reports evidence and `release_gate=` reports the decision. They were briefly the
same field, which produced a report that said `provenance_gate=measured_target_4gb` and
`release_gate=` withheld in the same breath. Splitting them is why the CI assertion for a signed
chain reads `provenance_gate=verified_target_4gb` and then separately requires that release is not
claimed.

This is an accident guard, not a boundary: an operator can sign on the potato and copy the files.
Trust still comes from the out-of-band record and a reviewer.

### Defects this increment found

Every one of these was found by CI, because the sandbox still has no Rust compiler:

1. `optional_flag` was called three times in the attestation branch, but it accepts exactly one flag
   name and rejects any other. `machine gate --measurement a --provenance b --attestation c` — the
   only shape a person types — failed with `unknown --measurement flag: --provenance`. The branch
   existed for a full increment without ever being run; the contract test calls the library
   directly, and CI only exercised the blank-template refusal.
2. The missing-field unit test used dummy moduli below the 2^40 key floor, so key validation fired
   first and the test asserted the wrong error.
3. `provenance_gate` printed the release label, so evidence and decision contradicted each other in
   one report.

### Why the CI mirror changed shape

The signing step originally re-typed the fixture primes, fold seed, and domain in Python, which
meant it was mostly checking that Python agrees with Python. `keygen` now prints the catalog and a
golden digest over a fixed field set; the mirror must reproduce that digest before it signs
anything, and a Rust test pins the same digest. Either side drifting now fails with a named reason.

A second process lesson: check-run annotations keep only the first line of an output block. Three
rounds were spent on `Process completed with exit code 1` before the step was changed to emit its
report as one annotation per line. The fix was worth more than the diagnosis.

### Unchanged

`resource_gate` remains `unmeasured_target_4gb`, `performance_claims` remains `unmeasured`, and
`block3_done` remains `false`. The gate that would consume a real measurement is now real; there is
still no real measurement.
