# ADR-0011: Signed attestation chains for measured provenance

Date: 2026-11-29
Status: Implemented offline; no dependency added; still no measured target.

## Context

`evaluate_provenance_gate` was documented as a "provenance-consuming gate", but it consumed only
text. Every field it checked — `measurement_host`, `operator`, `reviewer`, `hardware_model`,
`installed_ram_mb`, the digests — was a plain string. Two consequences followed:

1. **The gate could be satisfied by typing.** An operator and reviewer who never examined anything
   could be written into the file, and the gate would report `verified_target_4gb`.
2. **The stronger gate existed but nothing used it.** The crate already exposed
   `ProvenanceGateStatus::VerifiedTarget4Gb`, yet `machine gate` printed `release_gate=unmeasured`
   unconditionally and never consulted provenance at all.

A gate whose strongest rule is "the labels look right" is not a gate. It is a form.

## Decision

Add a signed attestation chain, and make the release gate require it.

- **`spacetime-bench::attest`** defines a canonical signing payload over thirteen named fields
  (`SIGNED_FIELDS`), a domain separator, two public keys, and two signatures. The payload is
  line-oriented so it can be printed and compared by hand (`provenance show`).
- Verification is real arithmetic, not a label comparison: **Miller-Rabin primality, Fermat modular
  exponentiation, and textbook RSA** over `u128` intermediates. Every signed field is covered; a
  single flipped byte breaks both signatures.
- **Two independent keys.** `operator` and `reviewer` must be distinct keys, not distinct strings.
  A bundle signed twice by the same key is refused with `OperatorEqualsReviewer`.
- **Bundles are bound together.** A validly signed chain that describes a *different* measurement
  (`measurement_sha256` mismatch) or a different host is refused, so a signature cannot be reused
  across bundles.
- **`spacetime-ctl provenance keygen|verify|show`** provides the tooling. `keygen` derives a
  deterministic fixture pair, proves it by signing and verifying a probe *before* printing anything,
  and refuses to emit keys that do not round-trip.
- **The release gate now moves.** `machine gate --measurement --provenance --attestation` reports
  `release_gate=measured_target_4gb` only when the measurement shape passes *and* the chain
  verifies *and* the fields agree; a rejected bundle exits non-zero. Without `--attestation` the
  behaviour is unchanged and a reason line says the labels are unchecked.

## Why not a dependency

`ed25519-dalek` or `rsa` would be the right long-term choice, and both are unavailable here: the
development sandbox cannot reach `index.crates.io`, and every change to `Cargo.lock` has to be
justified in a repository whose stated discipline is a dependency-light workspace
(`serde`, `serde_json`, `sha2` in the core, `eframe`/`vt100` in the UI). A dependency also cannot be
added by a reviewer who is not on the target machine.

Building the primitives in-tree keeps CI honest: the arithmetic is executed on every push, the
failure modes are typed, and no new supply-chain surface appears. When a toolchain and a reviewed
`Cargo.lock` change are available, swapping `attest::rsa_verify` for a vetted library is a local
change; the payload, the field list, and the CLI stay the same.

## Limits, stated in the code and the docs

- **Key sizes are structural, not production.** A `u64` modulus tops out near 64 bits; real RSA
  needs 2048. A `u64` implementation cannot provide that, and pretending otherwise would be the
  exact species of overclaim this repository exists to avoid. The module says so at the top, the
  CLI prints a warning on every keygen, and the verify report says
  `provenance_attestation = "structural_rsa_u64_not_production_crypto"`.
- **Textbook RSA-PKCS#1 v1.5**, no padding beyond the digest fold, no blinding, no constant-time
  guarantees. Not for secrets.
- **Attribution, not truth.** A lying operator with a valid key still produces a verified bundle.
  That is why the reviewer is a separate key, why the physical workload protocol exists, and why
  the gate still refuses a virtualized or CI host *before* any signature is considered.
- **Keys are generated out of band.** The fixtures are deterministic so CI can test the code path;
  they must never sign a real claim.

## What the gate now proves

| Supplied | Status | What it means |
| --- | --- | --- |
| nothing | `unmeasured_target_4gb` | No claim at all |
| measurement only | `unmeasured_target_4gb` | Shape checked, nothing attested |
| measurement + unsigned provenance | `verified_target_4gb` | Shape and labels agree; **labels unchecked**, and the report says so |
| + valid attestation | `measured_target_4gb` | Two distinct keys signed all thirteen fields, and the bundle matches |
| + forged or mismatched attestation | `rejected` | Non-zero exit |

## Where the release gate is decided

A verified chain answers "are these signatures real, and do they cover *this* bundle?". It does not
answer "was the decision made on the recorded physical machine?". Those are different questions and
they have different guards, in `release_label_for_attesting_host`:

| Signal | Label when a chain verifies | Why |
| --- | --- | --- |
| virtualized or containerized host | `unmeasured_virtual_host` | The 4 GB baseline is a physical box; a VM can look identical from inside `/proc` |
| `CI` marker in the environment | `unmeasured_ci_host` | Detection can miss a bare-metal runner; CI identity catches the accident |
| neither | `measured_target_4gb` | Only here may the release gate be claimed |

Only the verified state is downgraded. Unsigned, pending and rejected bundles keep their own labels
regardless of host class, so the reason a human reads is always the reason that actually applied.

This is an accident guard, not a boundary. An operator can sign on the potato and copy the files, and
that is by design: the trust comes from the out-of-band record and a reviewer, never from the box
that happens to be running the check. What the guard prevents is the specific failure this project
has to avoid — a CI run or a developer VM quietly minting `measured_target_4gb`.

Because the verifier stays pure, every remaining branch is exercised on CI through
`release_label_for_attesting_host`: physical, virtual, CI, both, and each non-verified status. Probing
the real host inside that test would have reported "virtual" on the runner and left the physical
branch untested — the same class of gap the signed chain was built to close.

## Verification

- `cargo test`: 6 unit tests in `attest`, 4 in `provenance_cmd`, covering modular exponentiation
  against known values, primality near the fixture primes, a full sign/verify round trip, rejection
  of the same-key case, rejection of a missing field, rejection of every individually tampered
  field, forged signatures, and payload stability.
- `provenance_gate_contract` (verify gate 38) now asserts: shape-only with no attestation, a signed
  chain that verifies, a forged signature that is rejected, a validly signed chain for a *different*
  measurement that is rejected, and the four host-class release outcomes above.
- CI additionally builds a fully signed chain from a Python mirror of the fold, verifies it, flips
  one signed field and requires rejection, then runs the gate and requires that a signed chain on a
  CI host is withheld from release with the reason printed.
- CI runs `provenance keygen`, checks the probe round-trip, and confirms a blank template cannot
  verify — the failure mode that matters if signature checking ever regresses.

No measured claim is made. `resource_gate` stays `unmeasured_target_4gb` because no target has been
measured; the gate that would consume it is now real.
