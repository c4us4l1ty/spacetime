//! `spacetime-ctl provenance` — attestation tooling for the measured-baseline gate.
//!
//! Subcommands:
//! - `keygen`  derive a deterministic fixture RSA key pair and prove it by signing a probe;
//! - `verify`  verify an attestation chain and report the signing digest;
//! - `show`    print the signing payload a chain covers, so two parties can compare digests.
//!
//! None of these changes a release gate. `machine gate` and `machine provenance` own that decision,
//! and a verified chain is only one of the inputs they need.

use crate::spacetime_bench::attest::{
    is_probable_prime, mod_pow, parse_attestation, render_attestation, rsa_verify, signing_digest,
    signing_payload, AttestationChain, ChainFailure, PublicKey, CHAIN_DOMAIN, CHAIN_SCHEMA_VERSION,
    FOLD_MULTIPLIER, FOLD_SEED, MESSAGE_DOMAIN_BITS, SIGNED_FIELDS,
};
use spacetime_types::{Result, SpacetimeError};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

/// Deterministic fixture primes. Small on purpose; see `attest`'s module docs.
const FIXTURE_P: u64 = 3_000_000_019;
const FIXTURE_Q: u64 = 3_000_000_037;
const FIXTURE_P2: u64 = 3_000_000_077;
const FIXTURE_Q2: u64 = 3_000_000_109;
const FIXTURE_E: u64 = 65_537;

pub fn cmd_provenance(args: &[String]) -> Result<()> {
    match args.first().map(String::as_str) {
        Some("keygen") => cmd_keygen(&args[1..]),
        Some("verify") => cmd_verify(&args[1..]),
        Some("show") => cmd_show(&args[1..]),
        Some(other) => Err(SpacetimeError::new(format!(
            "unknown provenance subcommand: {other} (expected keygen, verify, or show)"
        ))),
        None => Err(SpacetimeError::new(
            "usage: provenance <keygen|verify|show>",
        )),
    }
}

fn single_flag(args: &[String], name: &str) -> Result<Option<String>> {
    if args.is_empty() {
        return Ok(None);
    }
    if args.len() != 2 || args[0] != name {
        return Err(SpacetimeError::new(format!(
            "expected either no flags or exactly {name} <value>"
        )));
    }
    let value = args[1].clone();
    if value.is_empty() || value.starts_with('-') || value.chars().any(char::is_control) {
        return Err(SpacetimeError::new(format!("invalid value for {name}")));
    }
    Ok(Some(value))
}

/// Extended Euclid; `a * inverse ≡ 1 (mod m)`.
fn mod_inverse(a: u64, m: u64) -> Option<u64> {
    let (mut old_r, mut r) = (a as i128, m as i128);
    let (mut old_s, mut s) = (1i128, 0i128);
    while r != 0 {
        let quotient = old_r / r;
        (old_r, r) = (r, old_r - quotient * r);
        (old_s, s) = (s, old_s - quotient * s);
    }
    if old_r != 1 {
        return None;
    }
    Some(old_s.rem_euclid(m as i128) as u64)
}

/// A fixed probe below the modulus, used only to prove a derived key pair round-trips.
fn probe_message() -> u64 {
    1_000_003
}

struct KeyPair {
    n: u64,
    e: u64,
    d: u64,
}

fn keypair(p: u64, q: u64) -> Result<KeyPair> {
    if !is_probable_prime(p) || !is_probable_prime(q) || p == q {
        return Err(SpacetimeError::new(
            "fixture primes are not distinct primes",
        ));
    }
    let n = p
        .checked_mul(q)
        .ok_or_else(|| SpacetimeError::new("fixture modulus overflows u64"))?;
    let phi = (p - 1) * (q - 1);
    let d = mod_inverse(FIXTURE_E, phi)
        .ok_or_else(|| SpacetimeError::new("fixture exponent has no inverse"))?;
    Ok(KeyPair { n, e: FIXTURE_E, d })
}

/// A fixed field set used for the golden digest in `keygen` and in the CI mirror. It is not a
/// claim about any machine; it exists so two independent implementations can be compared byte for
/// byte without either of them owning the fixture.
const GOLDEN_FIELDS_FIXTURE: &str = concat!(
    "schema_version=1\n",
    "target_profile=4gb_potato\n",
    "measurement_host=golden-fixture\n",
    "measurement_sha256=4e07408562bedb8b60ce05c1decfe3ad16b72230967de01f640b7e4729b49fce\n",
    "host_facts_sha256=5feceb66ffc86f38d952786c6d696c79c2dbc239dd4e91b46729d73a27fb57e9\n",
    "hardware_model=fixture\n",
    "installed_ram_mb=4096\n",
    "capture_utc=2026-11-29T00:00:00Z\n",
    "operator_label=operator-fixture\n",
    "reviewer_label=reviewer-fixture\n",
    "workload_protocol=mixed-workspace-v1\n",
    "trace_sha256=6b86b273ff34fce19d6b804eff5a3f5747ada4eaa22f1d49c01e52ddb7875b4b\n",
    "baseline_4gb_evidence_sha256=d4735a06a6e2b4e8d0b6d0b2e0e5c2f5e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0e0\n",
);

fn hex_encode(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

/// SHA-256 of the golden payload, published so both implementations can be compared by hand.
#[cfg(test)]
const GOLDEN_SIGNING_DIGEST: &str =
    "a4065adcca3903db38160c4ef24d23a57fb1dc2e59c5f6076b33ab2e49a828ea";

fn golden_signing_digest() -> Result<String> {
    let map: std::collections::BTreeMap<String, String> = GOLDEN_FIELDS_FIXTURE
        .lines()
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    Ok(signing_digest(&map))
}

fn cmd_keygen(args: &[String]) -> Result<()> {
    let out = single_flag(args, "--out")?;
    let operator = keypair(FIXTURE_P, FIXTURE_Q)?;
    let reviewer = keypair(FIXTURE_P2, FIXTURE_Q2)?;

    // Prove the pair by signing and verifying a probe before printing anything.
    let probe = probe_message();
    let operator_signature = mod_pow(probe, operator.d, operator.n);
    let reviewer_signature = mod_pow(probe, reviewer.d, reviewer.n);
    let operator_ok = rsa_verify(
        &format!("{:x}", operator.n),
        operator.e,
        operator_signature,
        probe,
    )
    .map_err(|error| SpacetimeError::new(error.reason()))?;
    let reviewer_ok = rsa_verify(
        &format!("{:x}", reviewer.n),
        reviewer.e,
        reviewer_signature,
        probe,
    )
    .map_err(|error| SpacetimeError::new(error.reason()))?;
    if !operator_ok || !reviewer_ok {
        return Err(SpacetimeError::new(
            "derived fixture keys do not round-trip; refusing to emit them",
        ));
    }

    println!("attestation_schema={CHAIN_SCHEMA_VERSION}");
    println!("signed_field_count={}", SIGNED_FIELDS.len());
    println!("key_source=fixture_primes");
    println!("operator_key_label=operator-fixture");
    println!("operator_key_n={:x}", operator.n);
    println!("operator_key_e={}", operator.e);
    println!("reviewer_key_label=reviewer-fixture");
    println!("reviewer_key_n={:x}", reviewer.n);
    println!("reviewer_key_e={}", reviewer.e);
    println!("probe_roundtrip=true");
    // The complete catalog, so the CI mirror can be checked against the binary instead of against
    // its own copy of these numbers. A mirrored constant that is not on this list is a constant
    // nobody would notice going stale.
    println!("catalog_domain={CHAIN_DOMAIN}");
    println!("catalog_message_bits={MESSAGE_DOMAIN_BITS}");
    println!("catalog_fold_seed={FOLD_SEED:#018x}");
    println!("catalog_fold_multiplier={FOLD_MULTIPLIER:#018x}");
    println!("catalog_operator_p={FIXTURE_P}");
    println!("catalog_operator_q={FIXTURE_Q}");
    println!("catalog_operator_n={}", operator.n);
    println!("catalog_reviewer_p={FIXTURE_P2}");
    println!("catalog_reviewer_q={FIXTURE_Q2}");
    println!("catalog_reviewer_n={}", reviewer.n);
    println!(
        "golden_fields_hex={}",
        hex_encode(GOLDEN_FIELDS_FIXTURE.as_bytes())
    );
    println!("golden_signing_digest={}", golden_signing_digest()?);
    println!("warning=these are structural fixture keys, not production cryptography");
    println!("warning=a real attestation needs a vetted key pair generated out of band");

    if let Some(path) = out {
        // Emit a template with the two public keys filled and the signed fields left blank, so the
        // operator cannot accidentally ship a "complete" attestation they never signed.
        let mut template = String::new();
        template.push_str("# Spacetime attestation template\n");
        template.push_str("# Fill every signed field, then sign out of band.\n");
        template.push_str("# A blank field is rejected by `provenance verify`.\n");
        template.push_str(&format!("schema_version={CHAIN_SCHEMA_VERSION}\n"));
        for field in SIGNED_FIELDS {
            if field == "schema_version" {
                continue;
            }
            template.push_str(&format!("{field}=\n"));
        }
        template.push_str(&format!(
            "operator_key_label=operator-fixture\noperator_key_n={:x}\noperator_key_e={}\n",
            operator.n, operator.e
        ));
        template.push_str(&format!(
            "reviewer_key_label=reviewer-fixture\nreviewer_key_n={:x}\nreviewer_key_e={}\n",
            reviewer.n, reviewer.e
        ));
        template.push_str("operator_signature=\nreviewer_signature=\n");
        fs::write(Path::new(&path), template).map_err(|error| {
            SpacetimeError::new(format!(
                "could not write attestation template {path}: {error}"
            ))
        })?;
        println!("template_written={path}");
    }
    Ok(())
}

fn cmd_verify(args: &[String]) -> Result<()> {
    let Some(path) = single_flag(args, "--attestation")? else {
        return Err(SpacetimeError::new("missing flag --attestation"));
    };
    let text = fs::read_to_string(Path::new(&path))
        .map_err(|error| SpacetimeError::new(format!("could not read {path}: {error}")))?;
    let chain = parse_attestation(&text).map_err(|error| SpacetimeError::new(error.message()))?;
    let failure = crate::spacetime_bench::attest::verify_attestation(&chain);
    println!("attestation={path}");
    println!("signed_fields={}", chain.fields.len());
    println!("signing_digest={}", signing_digest(&chain.fields));
    println!("operator_key={}", chain.operator_key.label);
    println!("reviewer_key={}", chain.reviewer_key.label);
    match failure {
        Ok(()) => {
            println!("attestation_status=verified");
            println!("gate=unmeasured");
            println!("note=attribution only; truth needs the physical protocol and a reviewer");
            Ok(())
        }
        Err(error) => {
            println!("attestation_status=rejected");
            println!("rejection={}", describe(&error));
            println!("reason={}", error.reason());
            println!("gate=unmeasured");
            Err(SpacetimeError::new("attestation chain did not verify"))
        }
    }
}

fn cmd_show(args: &[String]) -> Result<()> {
    let Some(path) = single_flag(args, "--attestation")? else {
        return Err(SpacetimeError::new("missing flag --attestation"));
    };
    let text = fs::read_to_string(Path::new(&path))
        .map_err(|error| SpacetimeError::new(format!("could not read {path}: {error}")))?;
    let chain = parse_attestation(&text).map_err(|error| SpacetimeError::new(error.message()))?;
    println!("signing_digest={}", signing_digest(&chain.fields));
    for line in String::from_utf8_lossy(&signing_payload(&chain.fields)).lines() {
        println!("payload={line}");
    }
    Ok(())
}

fn describe(failure: &ChainFailure) -> &'static str {
    match failure {
        ChainFailure::Parse(_) => "parse",
        ChainFailure::MissingField(_) => "missing_field",
        ChainFailure::UnsupportedSchema(_) => "unsupported_schema",
        ChainFailure::InvalidKey(_) => "invalid_key",
        ChainFailure::OperatorEqualsReviewer => "operator_equals_reviewer",
        ChainFailure::OperatorSignatureInvalid => "operator_signature_invalid",
        ChainFailure::ReviewerSignatureInvalid => "reviewer_signature_invalid",
        ChainFailure::FieldMismatch(_) => "field_mismatch",
    }
}

/// Build the fixture chain used by the verify gate, so the gate and the tooling cannot drift.
///
/// `fields` is supplied by the caller because the gate binds the chain to a real measurement file's
/// digest. The two keys are the same fixture pairs `keygen` prints.
pub fn fixture_chain(fields: &BTreeMap<String, String>) -> Result<AttestationChain> {
    let operator = keypair(FIXTURE_P, FIXTURE_Q)?;
    let reviewer = keypair(FIXTURE_P2, FIXTURE_Q2)?;
    let operator_message = crate::spacetime_bench::attest::signing_message(fields)
        .map_err(|failure| SpacetimeError::new(failure.reason()))?;
    let reviewer_message = crate::spacetime_bench::attest::reviewer_message(fields)
        .map_err(|failure| SpacetimeError::new(failure.reason()))?;
    Ok(AttestationChain {
        fields: fields.clone(),
        operator_key: PublicKey {
            label: "operator-fixture".to_string(),
            n_hex: format!("{:x}", operator.n),
            e: operator.e,
        },
        reviewer_key: PublicKey {
            label: "reviewer-fixture".to_string(),
            n_hex: format!("{:x}", reviewer.n),
            e: reviewer.e,
        },
        operator_signature: mod_pow(operator_message, operator.d, operator.n),
        reviewer_signature: mod_pow(reviewer_message, reviewer.d, reviewer.n),
    })
}

/// Render a chain with the given field overrides replaced, for negative tests.
pub fn render_chain_with(chain: &AttestationChain, overrides: &[(&str, &str)]) -> String {
    let mut body = render_attestation(chain);
    for (key, value) in overrides {
        let prefix = format!("{key}=");
        body = body
            .lines()
            .map(|line| {
                if line.starts_with(&prefix) {
                    format!("{prefix}{value}")
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n");
        body.push('\n');
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields() -> BTreeMap<String, String> {
        let mut map = BTreeMap::new();
        for (key, value) in [
            ("schema_version", CHAIN_SCHEMA_VERSION.to_string()),
            ("target_profile", "4gb_potato".to_string()),
            ("measurement_host", "potato-target-lab".to_string()),
            ("measurement_sha256", "a".repeat(64)),
            ("host_facts_sha256", "b".repeat(64)),
            ("hardware_model", "Celeron-N3060".to_string()),
            ("installed_ram_mb", "4096".to_string()),
            ("capture_utc", "2026-11-29T10:00:00Z".to_string()),
            ("operator_label", "alice".to_string()),
            ("reviewer_label", "bob".to_string()),
            ("workload_protocol", "mixed-workspace-v1".to_string()),
            ("trace_sha256", "c".repeat(64)),
            ("baseline_4gb_evidence_sha256", "d".repeat(64)),
        ] {
            map.insert(key.to_string(), value);
        }
        map
    }

    #[test]
    fn golden_fixture_digest_matches_the_published_constant() {
        // The CI mirror reproduces this digest from the binary's own catalog. If the domain, the
        // signed-field list, or their order changes, this constant must change too, and both
        // implementations fail together instead of quietly comparing different things.
        let digest = golden_signing_digest().expect("golden digest");
        assert_eq!(
            digest, GOLDEN_SIGNING_DIGEST,
            "the golden fixture digest moved; update GOLDEN_SIGNING_DIGEST and the CI mirror"
        );
    }

    #[test]
    fn golden_fields_cover_exactly_the_signed_field_list() {
        let keys: Vec<&str> = GOLDEN_FIELDS_FIXTURE
            .lines()
            .filter_map(|line| line.split_once('='))
            .map(|(key, _)| key)
            .collect();
        assert_eq!(keys, SIGNED_FIELDS.to_vec());
    }

    #[test]
    fn fixture_chain_round_trips_through_render_and_parse() {
        let chain = fixture_chain(&fields()).expect("fixture chain");
        crate::spacetime_bench::attest::verify_attestation(&chain).expect("chain must verify");
        let rendered = render_attestation(&chain);
        let parsed = parse_attestation(&rendered).expect("rendered chain must parse");
        assert_eq!(parsed, chain);
        crate::spacetime_bench::attest::verify_attestation(&parsed).expect("parsed chain verifies");
    }

    #[test]
    fn changing_one_rendered_field_breaks_verification() {
        let chain = fixture_chain(&fields()).expect("fixture chain");
        for field in ["measurement_sha256", "operator_label", "installed_ram_mb"] {
            let tampered = render_chain_with(&chain, &[(field, "tampered")]);
            let parsed = parse_attestation(&tampered).expect("still parses");
            assert!(
                crate::spacetime_bench::attest::verify_attestation(&parsed).is_err(),
                "{field} was not covered by the signature"
            );
        }
    }

    #[test]
    fn a_forged_signature_is_rejected() {
        let chain = fixture_chain(&fields()).expect("fixture chain");
        let mut forged = chain.clone();
        forged.operator_signature = forged.operator_signature.wrapping_add(1);
        assert_eq!(
            crate::spacetime_bench::attest::verify_attestation(&forged),
            Err(ChainFailure::OperatorSignatureInvalid)
        );
    }

    #[test]
    fn rendered_chain_ends_with_exactly_one_newline_per_line() {
        let chain = fixture_chain(&fields()).expect("fixture chain");
        let rendered = render_attestation(&chain);
        assert!(rendered.ends_with('\n'));
        assert!(!rendered.contains("\n\n"));
        assert_eq!(rendered.matches("operator_signature=").count(), 1);
    }
}
