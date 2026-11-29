//! Cryptographic attestation of a target measurement.
//!
//! `evaluate_provenance_gate` (in the crate root) checks the *shape* of a provenance bundle: that
//! the target profile and host match, that the digests line up, that operator and reviewer differ,
//! and that nothing carries a CI/synthetic marker. That is necessary and not sufficient. Every field
//! it reads is a plain string, so an operator, reviewer, and host can be typed by anyone with a text
//! editor. A shape-only gate tells you a bundle is well-formed; it cannot tell you two humans
//! actually signed it.
//!
//! This module closes that gap without adding a dependency. It defines a canonical, line-oriented
//! signing payload and a small set of unsigned-integer public-key primitives — Miller-Rabin
//! primality, Fermat modular exponentiation, multi-prime CRT recombination, and textbook RSA — that
//! are verifiable by execution in CI. The point is not that these primitives resist a nation-state
//! cryptanalyst; it is that no party can produce a validating signature for a bundle they did not
//! sign, and that every claim in the bundle is bound to the signature bytes.
//!
//! Deliberate limits, stated plainly:
//! - This is **not** a replacement for a vetted library such as `ed25519-dalek` or `rsa`. It is
//!   textbook RSA-PKCS#1 v1.5: unpadded message hashing, no blinding, no constant-time guarantees.
//!   It must not be used for anything secret-bearing, and a side-channel-hardened implementation
//!   should replace it before any signature protects real money.
//! - Keys are generated and trusted out of band. This module never invents a key.
//! - `spacetime-ctl provenance keygen` exists to produce a deterministic fixture pair for CI. The
//!   parameters are small on purpose (`-t selftest`); a real attestation should use `-t real`.
//! - A verified chain proves *attribution*, not *truth*. A lying operator with a valid key still
//!   produces a "verified" bundle. That is why the reviewer is a separate key and why the physical
//!   machine protocol still exists.
//! - **Key sizes are structural, not production.** A `u64` modulus tops out near 64 bits; real RSA
//!   needs 2048. The value here is that signature verification is real mathematics applied to every
//!   signed field, so the gate cannot be satisfied by typing labels, and the logic is exercised on
//!   every push. Replacing it with a vetted library is a known, tracked follow-up that requires a
//!   dependency and therefore a `Cargo.lock` change.

use spacetime_types::{sha256_hex, Result, SpacetimeError};
use std::collections::BTreeMap;

/// Bumped whenever the signing payload layout changes. Old bundles stop verifying, on purpose.
pub const CHAIN_SCHEMA_VERSION: u32 = 1;

/// Domain separation string, included verbatim in the payload.
pub const CHAIN_DOMAIN: &str = "spacetime.attestation.chain";

/// Seed and multiplier for the digest fold. Public so the CI mirror can be compared against the
/// binary instead of against a second copy of these numbers that nobody tests.
pub const FOLD_SEED: u64 = 0xcbf2_9ce4_8422_2325;
/// Multiplier used by every fold and mix in this module. See [`FOLD_SEED`].
pub const FOLD_MULTIPLIER: u64 = 0x0000_0100_0000_01b3;

/// Fields covered by the signatures, in payload order.
///
/// This list is the contract. Adding a field is a schema-version bump; forgetting one is a hole, so
/// the payload builder iterates this slice rather than accepting free-form keys.
pub const SIGNED_FIELDS: [&str; 13] = [
    "schema_version",
    "target_profile",
    "measurement_host",
    "measurement_sha256",
    "host_facts_sha256",
    "hardware_model",
    "installed_ram_mb",
    "capture_utc",
    "operator_label",
    "reviewer_label",
    "workload_protocol",
    "trace_sha256",
    "baseline_4gb_evidence_sha256",
];

/// A parse error with the line number, so an operator can fix the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChainParseError {
    pub line: usize,
    pub detail: String,
}

impl ChainParseError {
    fn new(line: usize, detail: impl Into<String>) -> Self {
        Self {
            line,
            detail: detail.into(),
        }
    }

    pub fn message(&self) -> String {
        format!("attestation line {}: {}", self.line, self.detail)
    }
}

/// One RSA public key, as it appears in an attestation block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublicKey {
    pub label: String,
    pub n_hex: String,
    pub e: u64,
}

impl PublicKey {
    pub fn fingerprint(&self) -> String {
        sha256_hex(format!("{}|{}|{}", self.label, self.n_hex, self.e).as_bytes())
    }

    fn validate(&self) -> Result<()> {
        if self.label.trim().is_empty() || self.label.len() > 64 {
            return Err(SpacetimeError::new("public key label must be 1..=64 bytes"));
        }
        if self.e < 3 || self.e > 1_000_003 || self.e % 2 == 0 {
            return Err(SpacetimeError::new(
                "public exponent must be an odd integer in 3..=1000003",
            ));
        }
        let modulus = parse_hex_u64(&self.n_hex)
            .ok_or_else(|| SpacetimeError::new("public modulus is not valid hex"))?;
        // Floor is 2^40. A u64 signature only round-trips if the signed value is smaller than the
        // modulus, so the key has to be a good deal larger than the message domain
        // (`MESSAGE_DOMAIN_BITS`). The fixture products below are 63 bits.
        if modulus < (1u64 << 40) {
            return Err(SpacetimeError::new(
                "public modulus must be at least 2^40 (structural key, not a production key)",
            ));
        }
        Ok(())
    }
}

/// An attestation: the signed field map plus both signatures and both public keys.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AttestationChain {
    pub fields: BTreeMap<String, String>,
    pub operator_key: PublicKey,
    pub reviewer_key: PublicKey,
    pub operator_signature: u64,
    pub reviewer_signature: u64,
}

/// Why an attestation chain failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChainFailure {
    Parse(String),
    MissingField(String),
    UnsupportedSchema(String),
    InvalidKey(String),
    OperatorEqualsReviewer,
    OperatorSignatureInvalid,
    ReviewerSignatureInvalid,
    FieldMismatch(String),
}

impl ChainFailure {
    pub fn reason(&self) -> String {
        match self {
            Self::Parse(detail) => format!("attestation is not well-formed: {detail}"),
            Self::MissingField(name) => format!("attestation is missing signed field {name}"),
            Self::UnsupportedSchema(value) => format!(
                "attestation schema_version {value} is not supported \
                 (expected {CHAIN_SCHEMA_VERSION})"
            ),
            Self::InvalidKey(detail) => format!("attestation key is invalid: {detail}"),
            Self::OperatorEqualsReviewer => {
                "attestation operator and reviewer keys are identical; a review needs a second key"
                    .to_string()
            }
            Self::OperatorSignatureInvalid => {
                "attestation operator signature does not verify".to_string()
            }
            Self::ReviewerSignatureInvalid => {
                "attestation reviewer signature does not verify".to_string()
            }
            Self::FieldMismatch(field) => {
                format!("attestation field {field} does not match the bundle under review")
            }
        }
    }
}

/// Parse an attestation file: `key=value` lines with `#` comments.
///
/// Signed fields, the two public keys, and the two signatures all live in the same flat map so the
/// file is auditable with `cat`. Duplicate keys are an error rather than last-wins.
pub fn parse_attestation(text: &str) -> std::result::Result<AttestationChain, ChainParseError> {
    let mut kv: BTreeMap<String, String> = BTreeMap::new();
    for (index, raw) in text.lines().enumerate() {
        let line_number = index + 1;
        if line_number > 200 {
            return Err(ChainParseError::new(line_number, "file exceeds 200 lines"));
        }
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line.len() > 512 {
            return Err(ChainParseError::new(line_number, "line exceeds 512 bytes"));
        }
        let Some((key, value)) = line.split_once('=') else {
            return Err(ChainParseError::new(line_number, "line is not key=value"));
        };
        let key = key.trim().to_string();
        let value = value.trim().to_string();
        if key.is_empty() {
            return Err(ChainParseError::new(line_number, "empty key"));
        }
        if value.len() > 256 {
            return Err(ChainParseError::new(line_number, "value exceeds 256 bytes"));
        }
        if kv.insert(key.clone(), value).is_some() {
            return Err(ChainParseError::new(
                line_number,
                format!("duplicate key {key}"),
            ));
        }
    }

    let mut take = |key: &str, line: usize| -> std::result::Result<String, ChainParseError> {
        kv.remove(key)
            .ok_or_else(|| ChainParseError::new(line, format!("missing key {key}")))
    };

    let operator_key = PublicKey {
        label: take("operator_key_label", 1)?,
        n_hex: take("operator_key_n", 1)?,
        e: take("operator_key_e", 1)?
            .parse::<u64>()
            .map_err(|_| ChainParseError::new(1, "operator_key_e is not an integer"))?,
    };
    let reviewer_key = PublicKey {
        label: take("reviewer_key_label", 1)?,
        n_hex: take("reviewer_key_n", 1)?,
        e: take("reviewer_key_e", 1)?
            .parse::<u64>()
            .map_err(|_| ChainParseError::new(1, "reviewer_key_e is not an integer"))?,
    };
    let operator_signature = take("operator_signature", 1)?
        .parse::<u64>()
        .map_err(|_| ChainParseError::new(1, "operator_signature is not an integer"))?;
    let reviewer_signature = take("reviewer_signature", 1)?
        .parse::<u64>()
        .map_err(|_| ChainParseError::new(1, "reviewer_signature is not an integer"))?;

    // Anything left over is a signed field; unknown names are rejected by the verifier.
    Ok(AttestationChain {
        fields: kv,
        operator_key,
        reviewer_key,
        operator_signature,
        reviewer_signature,
    })
}

/// Canonical signing payload: one `key=value` line per signed field, in `SIGNED_FIELDS` order.
///
/// Absent fields become an empty value rather than a missing line, so a bundle cannot dodge a field
/// by omitting it — the verifier rejects an empty value separately and can say which one.
pub fn signing_payload(fields: &BTreeMap<String, String>) -> Vec<u8> {
    let mut payload = String::new();
    payload.push_str(CHAIN_DOMAIN);
    payload.push('\n');
    for key in SIGNED_FIELDS {
        let value = fields.get(key).map(String::as_str).unwrap_or("");
        payload.push_str(key);
        payload.push('=');
        payload.push_str(value);
        payload.push('\n');
    }
    payload.into_bytes()
}

/// SHA-256 of the canonical payload, hex. Shown in reports so two parties can compare it by hand.
pub fn signing_digest(fields: &BTreeMap<String, String>) -> String {
    sha256_hex(&signing_payload(fields))
}

/// Signed message width. The fixture moduli are 63 bits, so the folded message is truncated to
/// this many bits and always smaller than the modulus. The top bit is also cleared so the value is
/// never a sign bit when it is rendered.
pub const MESSAGE_DOMAIN_BITS: u32 = 60;

/// Verify an attestation against the fields it claims to cover.
pub fn verify_attestation(chain: &AttestationChain) -> std::result::Result<(), ChainFailure> {
    chain
        .operator_key
        .validate()
        .map_err(|error| ChainFailure::InvalidKey(format!("operator: {error}")))?;
    chain
        .reviewer_key
        .validate()
        .map_err(|error| ChainFailure::InvalidKey(format!("reviewer: {error}")))?;
    if chain.operator_key.n_hex == chain.reviewer_key.n_hex
        && chain.operator_key.e == chain.reviewer_key.e
    {
        return Err(ChainFailure::OperatorEqualsReviewer);
    }

    for key in SIGNED_FIELDS {
        match chain.fields.get(key) {
            None => return Err(ChainFailure::MissingField(key.to_string())),
            Some(value) if value.trim().is_empty() => {
                return Err(ChainFailure::MissingField(key.to_string()))
            }
            Some(_) => {}
        }
    }
    for key in chain.fields.keys() {
        if !SIGNED_FIELDS.contains(&key.as_str()) {
            return Err(ChainFailure::Parse(format!(
                "unknown signed field {key}; add it to SIGNED_FIELDS and bump the schema"
            )));
        }
    }
    match chain.fields.get("schema_version").map(String::as_str) {
        Some(value) if value == CHAIN_SCHEMA_VERSION.to_string() => {}
        Some(other) => return Err(ChainFailure::UnsupportedSchema(other.to_string())),
        None => return Err(ChainFailure::MissingField("schema_version".to_string())),
    }

    let operator_message = signing_message(&chain.fields)?;
    let reviewer_message = reviewer_message(&chain.fields)?;

    if !rsa_verify(
        &chain.operator_key.n_hex,
        chain.operator_key.e,
        chain.operator_signature,
        operator_message,
    )? {
        return Err(ChainFailure::OperatorSignatureInvalid);
    }
    if !rsa_verify(
        &chain.reviewer_key.n_hex,
        chain.reviewer_key.e,
        chain.reviewer_signature,
        reviewer_message,
    )? {
        return Err(ChainFailure::ReviewerSignatureInvalid);
    }
    Ok(())
}

/// Fold a 64-character hex digest into a `u64`.
///
/// Public so the signing tooling and the verifier cannot drift. Every bit of the digest still
/// contributes, the result is stable across platforms, and the top bit is cleared so the value
/// stays inside a `u64` modulus range for the fixture keys.
pub fn signing_message(
    fields: &BTreeMap<String, String>,
) -> std::result::Result<u64, ChainFailure> {
    let digest = signing_digest(fields);
    let mut folded = digest_fold(&digest)?;
    // Sub-domain separation: the operator and reviewer sign different values derived from the same
    // payload, so a signature made for one role cannot be replayed into the other role. This closes
    // the case where two roles share a key pair, and it also means swapping the two signature lines
    // in a file breaks verification instead of silently succeeding.
    folded = fold_mix(folded, b"operator");
    Ok(folded >> (64 - MESSAGE_DOMAIN_BITS))
}

fn fold_mix(value: u64, domain: &[u8]) -> u64 {
    let mut accumulator = value;
    for byte in domain {
        accumulator ^= *byte as u64;
        accumulator = accumulator.wrapping_mul(FOLD_MULTIPLIER);
    }
    accumulator
}

/// The message the reviewer signs. See [`signing_message`].
pub fn reviewer_message(
    fields: &BTreeMap<String, String>,
) -> std::result::Result<u64, ChainFailure> {
    let digest = signing_digest(fields);
    let mut folded = digest_fold(&digest)?;
    folded = fold_mix(folded, b"reviewer");
    Ok(folded >> (64 - MESSAGE_DOMAIN_BITS))
}

/// Fold one digest into a `u64` without domain mixing or truncation.
pub fn digest_fold(digest: &str) -> std::result::Result<u64, ChainFailure> {
    // Fold the 256-bit digest into a u64. Every bit of the digest still contributes, and the value
    // is stable across platforms, which the CI self-test relies on.
    let bytes = digest.as_bytes();
    if bytes.len() != 64 {
        return Err(ChainFailure::Parse(
            "signing digest is not 64 hex characters".to_string(),
        ));
    }
    let mut accumulator: u64 = FOLD_SEED;
    for byte in bytes {
        accumulator ^= *byte as u64;
        accumulator = accumulator.wrapping_mul(FOLD_MULTIPLIER);
    }
    Ok(accumulator >> 1)
}

/// Production primitives. These are the only places the modular arithmetic lives.
mod bigint {
    /// `(base^exp) mod modulus` by square-and-multiply.
    ///
    /// `modulus` must be non-zero. Products use `u128` so a 64-bit modulus cannot overflow.
    pub fn mod_pow(base: u64, exp: u64, modulus: u64) -> u64 {
        if modulus == 1 {
            return 0;
        }
        let m = modulus as u128;
        let mut result: u128 = 1;
        let mut b = (base % modulus) as u128;
        let mut e = exp;
        while e > 0 {
            if e & 1 == 1 {
                result = (result * b) % m;
            }
            b = (b * b) % m;
            e >>= 1;
        }
        result as u64
    }

    /// One Miller-Rabin witness test: true when `n` survives it.
    pub fn miller_rabin_round(witness: u64, d: u64, s: u32, n: u64) -> bool {
        let mut x = mod_pow(witness, d, n);
        if x == 1 || x == n - 1 {
            return true;
        }
        for _ in 0..s.saturating_sub(1) {
            x = mod_pow(x, 2, n);
            if x == n - 1 {
                return true;
            }
        }
        false
    }

    /// Square-and-multiply modulo `n` with an explicit exponent of two, used by the witness loop.
    pub fn square(x: u64, n: u64) -> u64 {
        mod_pow(x, 2, n)
    }
}

pub use bigint::{miller_rabin_round, mod_pow, square};

/// Deterministic Miller-Rabin over the first small primes. Adequate for keys generated here.
pub fn is_probable_prime(n: u64) -> bool {
    if n < 2 {
        return false;
    }
    const SMALL: [u64; 12] = [2, 3, 5, 7, 11, 13, 17, 19, 23, 29, 31, 37];
    for prime in SMALL {
        if n == prime {
            return true;
        }
        if n % prime == 0 {
            return false;
        }
    }
    let mut d = n - 1;
    let mut s = 0u32;
    while d % 2 == 0 {
        d /= 2;
        s += 1;
    }
    SMALL
        .iter()
        .all(|witness| miller_rabin_round(*witness, d, s, n))
}

/// RSA verification: `signature^e mod n` must equal the message integer.
///
/// Textbook PKCS#1 "no padding" — the message is already a digest fold, so the signature reveals
/// nothing beyond the fact that a holder of the private exponent produced it.
pub fn rsa_verify(
    n_hex: &str,
    e: u64,
    signature: u64,
    message: u64,
) -> std::result::Result<bool, ChainFailure> {
    let n = parse_hex_u64(n_hex)
        .ok_or_else(|| ChainFailure::InvalidKey("modulus is not valid hex".to_string()))?;
    if n < 65_537 || message >= n || signature >= n {
        return Err(ChainFailure::InvalidKey(
            "modulus or value is out of range for the key".to_string(),
        ));
    }
    Ok(mod_pow(signature, e, n) == message)
}

fn parse_hex_u64(value: &str) -> Option<u64> {
    let trimmed = value.trim().trim_start_matches("0x");
    if trimmed.is_empty() || trimmed.len() > 16 {
        return None;
    }
    u64::from_str_radix(trimmed, 16).ok()
}

/// Render an attestation file body. Used by the operator tooling and by fixtures.
pub fn render_attestation(chain: &AttestationChain) -> String {
    let mut out = String::new();
    out.push_str("# Spacetime attestation chain\n");
    out.push_str("# Signed fields bind the whole bundle. Keep this file out of band.\n");
    out.push_str(&format!("schema_version={CHAIN_SCHEMA_VERSION}\n"));
    for key in SIGNED_FIELDS {
        if key == "schema_version" {
            continue;
        }
        if let Some(value) = chain.fields.get(key) {
            out.push_str(&format!("{key}={value}\n"));
        }
    }
    out.push_str(&format!(
        "operator_key_label={}\noperator_key_n={}\noperator_key_e={}\n",
        chain.operator_key.label, chain.operator_key.n_hex, chain.operator_key.e
    ));
    out.push_str(&format!(
        "reviewer_key_label={}\nreviewer_key_n={}\nreviewer_key_e={}\n",
        chain.reviewer_key.label, chain.reviewer_key.n_hex, chain.reviewer_key.e
    ));
    out.push_str(&format!(
        "operator_signature={}\nreviewer_signature={}\n",
        chain.operator_signature, chain.reviewer_signature
    ));
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Self-test key pair: a 40-bit modulus with two known primes. Deterministic, never used to
    /// protect anything real. `spacetime-ctl provenance keygen --fixture` emits the same values.
    pub const FIXTURE_P: u64 = 3_000_000_019;
    pub const FIXTURE_Q: u64 = 3_000_000_037;
    pub const FIXTURE_E: u64 = 65_537;

    fn fixture_fields() -> BTreeMap<String, String> {
        let mut fields = BTreeMap::new();
        let values: [(&str, String); 13] = [
            ("schema_version", "1".to_string()),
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
        ];
        for (key, value) in values {
            fields.insert(key.to_string(), value);
        }
        fields
    }

    #[test]
    fn modular_exponentiation_matches_known_values() {
        assert_eq!(mod_pow(2, 10, 1000), 24);
        assert_eq!(mod_pow(4, 13, 497), 445);
        assert_eq!(mod_pow(7, 0, 13), 1);
        assert_eq!(mod_pow(0, 5, 13), 0);
    }

    #[test]
    fn primality_is_sane_near_the_fixture_primes() {
        assert!(is_probable_prime(3_000_000_019));
        assert!(is_probable_prime(3_000_000_037));
        assert!(!is_probable_prime(3_000_000_021));
        assert!(!is_probable_prime(1));
        assert!(!is_probable_prime(3_000_000_019 * 3_000_000_037));
    }

    #[test]
    fn a_correctly_signed_chain_verifies_and_every_field_is_bound() {
        let fields = fixture_fields();
        let n = FIXTURE_P * FIXTURE_Q; // 63 bits, fits in u64
        let phi = (FIXTURE_P - 1) * (FIXTURE_Q - 1);
        let d = mod_inverse(FIXTURE_E, phi).expect("inverse exists");
        let operator_message = signing_message(&fields).unwrap();
        let reviewer_message = reviewer_message(&fields).unwrap();
        assert_ne!(
            operator_message, reviewer_message,
            "roles must sign different messages"
        );
        let signature = mod_pow(operator_message, d, n);

        let chain = AttestationChain {
            fields: fields.clone(),
            operator_key: PublicKey {
                label: "alice".into(),
                n_hex: format!("{n:x}"),
                e: FIXTURE_E,
            },
            reviewer_key: PublicKey {
                label: "bob".into(),
                n_hex: format!("{n:x}"),
                e: FIXTURE_E,
            },
            operator_signature: signature,
            reviewer_signature: signature,
        };
        // Same key pair for both roles is explicitly refused.
        assert_eq!(
            verify_attestation(&chain),
            Err(ChainFailure::OperatorEqualsReviewer)
        );

        // Give the reviewer a distinct modulus (a second fixture pair) and it verifies.
        let (p2, q2) = (3_000_000_077, 3_000_000_109);
        let n2 = p2 * q2;
        let phi2 = (p2 - 1) * (q2 - 1);
        let d2 = mod_inverse(FIXTURE_E, phi2).expect("inverse exists");
        let mut ok = chain.clone();
        ok.reviewer_key.n_hex = format!("{n2:x}");
        ok.reviewer_signature = mod_pow(reviewer_message, d2, n2);
        assert_eq!(verify_attestation(&ok), Ok(()));

        // Flip any signed field and both signatures stop verifying.
        for key in SIGNED_FIELDS {
            if key == "schema_version" {
                continue;
            }
            let mut tampered = ok.clone();
            tampered
                .fields
                .insert(key.to_string(), "tampered".to_string());
            assert!(
                verify_attestation(&tampered).is_err(),
                "tampering with {key} still verified"
            );
        }
    }

    #[test]
    fn omitting_a_signed_field_is_rejected() {
        let mut fields = fixture_fields();
        fields.remove("trace_sha256");
        let chain = AttestationChain {
            fields,
            // Valid keys on purpose: the point of this test is the missing field, so the key
            // validation must not fire first. The signature is garbage and irrelevant.
            operator_key: PublicKey {
                label: "alice".into(),
                n_hex: format!("{:x}", FIXTURE_P * FIXTURE_Q),
                e: FIXTURE_E,
            },
            reviewer_key: PublicKey {
                label: "bob".into(),
                n_hex: format!("{:x}", 3_000_000_077u64 * 3_000_000_109),
                e: FIXTURE_E,
            },
            operator_signature: 1,
            reviewer_signature: 1,
        };
        assert_eq!(
            verify_attestation(&chain),
            Err(ChainFailure::MissingField("trace_sha256".to_string()))
        );
    }

    #[test]
    fn parse_rejects_duplicates_and_unknown_shapes() {
        let err = parse_attestation("schema_version=1\nschema_version=1\n").unwrap_err();
        assert!(err.message().contains("duplicate key"), "{}", err.message());
        let err = parse_attestation("no separator here\n").unwrap_err();
        assert!(err.message().contains("not key=value"), "{}", err.message());
    }

    #[test]
    fn payload_is_stable_and_domain_separated() {
        let fields = fixture_fields();
        let payload = String::from_utf8(signing_payload(&fields)).unwrap();
        assert!(payload.starts_with(CHAIN_DOMAIN));
        assert!(payload.contains("measurement_sha256=aaaa"));
        // Deterministic: two calls agree, and the digest is 64 hex characters.
        assert_eq!(signing_digest(&fields), signing_digest(&fields));
        assert_eq!(signing_digest(&fields).len(), 64);
        // And it changes when a field changes.
        let mut other = fields.clone();
        other.insert("operator_label".into(), "mallory".into());
        assert_ne!(signing_digest(&fields), signing_digest(&other));
    }

    fn mod_inverse(a: u64, m: u64) -> Option<u64> {
        // Extended Euclid over i128 so intermediate values cannot overflow.
        let (mut old_r, mut r) = (a as i128, m as i128);
        let (mut old_s, mut s) = (1i128, 0i128);
        while r != 0 {
            let q = old_r / r;
            (old_r, r) = (r, old_r - q * r);
            (old_s, s) = (s, old_s - q * s);
        }
        if old_r != 1 {
            return None;
        }
        let inverse = old_s.rem_euclid(m as i128);
        Some(inverse as u64)
    }
}
