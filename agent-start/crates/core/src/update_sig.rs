//! Release signatures for the in-app updater (port of `update_sig.py`): who published an installer, not only whether
//! it arrived intact. No file, network or process access here.
//!
//! Policy (unchanged from Python):
//!   * The owner signs every release offline with `ssh-keygen -Y sign` (OpenSSH SSHSIG, Ed25519, namespace
//!     [`NAMESPACE`]). The private keys never touch GitHub or this repository; only the PUBLIC keys are embedded.
//!   * What is signed is [`manifest`]: one fixed ASCII block binding repo, version, asset name, size and sha256. The
//!     app never reads a manifest from the network; it rebuilds these bytes from values it already validated, so a
//!     signature for one version, file or size cannot be replayed for another (no downgrades).
//!   * The public key embedded in a signature is compared byte for byte against the trusted list; it is never
//!     trusted on its own.
//!   * The `.sig` text is bounded ([`MAX_SIG_BYTES`]) and parsed strictly: one canonical base64 spelling, every
//!     length field bounds-checked, no trailing bytes, reserved field empty, ssh-ed25519 key and signature only.
//!   * Ed25519 is RFC 8032 5.1.7, cofactorless: S >= L and encodings that are not a canonical curve point are
//!     refused before `ed25519-dalek`'s `verify_strict` (which also refuses small-order keys and R; see the notes on
//!     [`verify_ed25519`] for the one place that is stricter than the Python verifier).

use base64::Engine;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD};
use base64::engine::DecodePaddingMode;
use ed25519_dalek::{Signature, VerifyingKey};
use sha2::{Digest, Sha256, Sha512};

/// Trusted Ed25519 release keys (32 raw bytes each): the primary key first, then the offline backup. PUBLIC keys,
/// copied from `update_sig.PUBLIC_KEYS`; a golden check fails if the two lists ever differ.
pub const PUBLIC_KEYS: [[u8; 32]; 2] = [
    // primary - SHA256:arDzY/jLSjal3Rrmn6wnZqTJQKPMpDKxpJxkN3uNvaY
    [
        0x78, 0xee, 0x51, 0x90, 0xa9, 0x8a, 0x30, 0x3b, 0x26, 0xa5, 0xad, 0x7e, 0x98, 0x45, 0x3e, 0xa8, 0x3c, 0x0d,
        0x2a, 0xc1, 0x77, 0x88, 0x65, 0xea, 0xe9, 0xcd, 0x37, 0x7d, 0x77, 0xf7, 0xc6, 0xd2,
    ],
    // backup - SHA256:WwJ+SKbTBfL2mqtfK56E5rg2nICBmXBHaJyxQ45+11g
    [
        0x9b, 0x9a, 0x55, 0x27, 0xe4, 0x1f, 0xfc, 0x32, 0x42, 0x56, 0xb8, 0xef, 0x02, 0x33, 0x90, 0xc3, 0x47, 0x73,
        0x96, 0x62, 0x2b, 0xa6, 0xd4, 0xee, 0x13, 0x31, 0xb9, 0x02, 0x3f, 0xe3, 0x77, 0xe9,
    ],
];

pub const NAMESPACE: &str = "agent-start-release";
pub const MAX_SIG_BYTES: usize = 4096;
pub const SIG_SUFFIX: &str = ".sig";
pub const MANIFEST_TAG: &str = "agent-start-release v1";
/// ssh-keygen signs with sha512 by default; sha256 on request.
pub const HASH_ALGS: [&str; 2] = ["sha512", "sha256"];

const ARMOR_BEGIN: &str = "-----BEGIN SSH SIGNATURE-----";
const ARMOR_END: &str = "-----END SSH SIGNATURE-----";
const SSHSIG_MAGIC: &[u8] = b"SSHSIG";
const KEY_TYPE: &[u8] = b"ssh-ed25519";

/// L, the order of the Ed25519 base point, little-endian.
const L_LE: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
];

/// A refusal, with the reason Python's SigError carried.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SigError(pub String);

impl std::fmt::Display for SigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SigError {}

fn err<T>(msg: &str) -> Result<T, SigError> {
    Err(SigError(msg.to_string()))
}

/// A parsed SSHSIG signature. `public_key` is the key EMBEDDED in the signature: never trusted by itself.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshSig {
    pub public_key: [u8; 32],
    pub namespace: String,
    pub hash_alg: String,
    pub signature: [u8; 64],
}

// ------------------------------------------------------------------------------------------------ field rules

/// `[A-Za-z0-9](?:[A-Za-z0-9-]{0,38})/[A-Za-z0-9._-]{1,100}`, and the name is not `.` or `..`.
fn repo_ok(repo: &str) -> bool {
    let Some((owner, name)) = repo.split_once('/') else { return false };
    let owner_ok = !owner.is_empty()
        && owner.len() <= 39
        && owner.as_bytes()[0].is_ascii_alphanumeric()
        && owner.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    let name_ok = !name.is_empty()
        && name.len() <= 100
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'));
    owner_ok && name_ok && name != "." && name != ".."
}

/// One canonical version part: `0|[1-9][0-9]{0,5}`.
fn canonical_part(p: &str) -> bool {
    let b = p.as_bytes();
    !b.is_empty() && b.len() <= 6 && b.iter().all(u8::is_ascii_digit) && (b[0] != b'0' || b.len() == 1)
}

/// A canonical version: 1-4 canonical parts, dot-separated (`update_sig._VER_RE`).
pub fn version_ok(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() <= 4 && parts.iter().all(|p| canonical_part(p))
}

/// 64 lower-case hex digits.
pub fn sha_ok(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// ------------------------------------------------------------------------------------------------ manifest

/// The exact bytes that are signed for one release asset (ASCII, LF line ends, fixed order, final LF):
///
/// ```text
/// agent-start-release v1
/// repo: owner/name
/// version: 1.4.0
/// asset: AgentStart-Setup-1.4.0.exe
/// size: 12345678
/// sha256: <64 lower-case hex>
/// ```
///
/// Every field is checked before it is written: a field that does not fit is a refusal, never escaped.
pub fn manifest(repo: &str, version: &str, asset_name: &str, size: i64, sha256: &str) -> Result<Vec<u8>, SigError> {
    for (label, v) in [("repo", repo), ("version", version), ("asset", asset_name), ("sha256", sha256)] {
        if v.contains(['\r', '\n', '\0']) {
            return Err(SigError(format!("{label} contains CR, LF or NUL")));
        }
    }
    if !repo_ok(repo) {
        return err("bad repo");
    }
    if !version_ok(version) {
        return err("bad version");
    }
    if asset_name != format!("AgentStart-Setup-{version}.exe") {
        return err("asset name does not match the version");
    }
    if size <= 0 {
        return err("bad size");
    }
    if !sha_ok(sha256) {
        return err("bad sha256");
    }
    let text = format!(
        "{MANIFEST_TAG}\nrepo: {repo}\nversion: {version}\nasset: {asset_name}\nsize: {size}\nsha256: {sha256}\n"
    );
    Ok(text.into_bytes())
}

// ------------------------------------------------------------------------------------------------ Ed25519

/// S < L (RFC 8032 5.1.7: a non-canonical S is a malleated signature).
pub fn scalar_is_canonical(s: &[u8; 32]) -> bool {
    for i in (0..32).rev() {
        if s[i] != L_LE[i] {
            return s[i] < L_LE[i];
        }
    }
    false // S == L
}

/// The 32 bytes are the canonical encoding of a curve point: they decode, and encoding the point again gives the same
/// bytes (refuses y >= p, and x = 0 with the sign bit set), as Python's `_decompress`.
pub fn point_is_canonical(b: &[u8; 32]) -> bool {
    match VerifyingKey::from_bytes(b) {
        Ok(vk) => vk.to_edwards().compress().to_bytes() == *b,
        Err(_) => false,
    }
}

/// RFC 8032 Ed25519 verification. False for wrong lengths, a public key or R that is not a canonical point, S >= L,
/// or a signature that does not match. Never panics.
///
/// Stricter than `update_sig.verify_ed25519` in one place: `verify_strict` also refuses a public key or R of small
/// order (the 8 torsion points). Python accepts those when the cofactorless equation holds, which lets anyone "sign"
/// any message for the identity key; no trusted key is of small order, so a genuine release is never affected.
pub fn verify_ed25519(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    let (Ok(pk), Ok(sig)) = (<&[u8; 32]>::try_from(public_key), <&[u8; 64]>::try_from(signature)) else {
        return false;
    };
    if !encodings_ok(pk, sig) {
        return false;
    }
    let Ok(vk) = VerifyingKey::from_bytes(pk) else { return false };
    vk.verify_strict(message, &Signature::from_bytes(sig)).is_ok()
}

/// RFC 8032 5.1.7's decoding rules, checked here before ed25519-dalek sees the bytes (it checks them too; this keeps
/// the rule visible and tested in this file): the key and R are canonical curve points, S < L.
fn encodings_ok(pk: &[u8; 32], sig: &[u8; 64]) -> bool {
    let r: &[u8; 32] = sig[..32].try_into().expect("32 bytes");
    let s: &[u8; 32] = sig[32..].try_into().expect("32 bytes");
    if !point_is_canonical(pk) || !point_is_canonical(r) {
        return false;
    }
    scalar_is_canonical(s)
}

// ------------------------------------------------------------------------------------------------ SSHSIG

fn ssh_string(b: &[u8]) -> Vec<u8> {
    let mut out = (b.len() as u32).to_be_bytes().to_vec();
    out.extend_from_slice(b);
    out
}

/// One length-prefixed field at `i`: (field, index after it). Every length is checked against what is left.
fn take<'a>(buf: &'a [u8], i: usize, what: &str) -> Result<(&'a [u8], usize), SigError> {
    if i.checked_add(4).is_none_or(|e| e > buf.len()) {
        return Err(SigError(format!("truncated {what} length")));
    }
    let n = u32::from_be_bytes(buf[i..i + 4].try_into().expect("4 bytes")) as usize;
    if n > buf.len() - i - 4 {
        return Err(SigError(format!("{what} length out of bounds")));
    }
    Ok((&buf[i + 4..i + 4 + n], i + 4 + n))
}

/// Python's `str.strip()` / `str.split()` whitespace, for ASCII text.
fn py_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c' | '\x1c' | '\x1d' | '\x1e' | '\x1f')
}

fn b64_line_ok(line: &str) -> bool {
    !line.is_empty() && line.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// Strict parser for an `ssh-keygen -Y sign` signature (ssh-ed25519 only). Takes the raw bytes of the `.sig` file.
pub fn parse_sshsig(armored: &[u8]) -> Result<SshSig, SigError> {
    if armored.len() > MAX_SIG_BYTES {
        return err("signature too large");
    }
    if !armored.is_ascii() {
        return err("signature is not ASCII");
    }
    let text = std::str::from_utf8(armored).expect("ASCII").trim_matches(py_space);
    let lines: Vec<&str> = text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)).collect();
    if lines.len() < 3 || lines[0] != ARMOR_BEGIN || lines[lines.len() - 1] != ARMOR_END {
        return err("bad armor");
    }
    let body = &lines[1..lines.len() - 1];
    if !body.iter().all(|l| b64_line_ok(l)) {
        return err("bad base64 line");
    }
    let joined = body.concat();
    // decoded leniently (any padding, stray bits), then held to the one canonical spelling of what was decoded
    const ANY: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::Indifferent),
    );
    let Ok(blob) = ANY.decode(&joined) else { return err("bad base64") };
    if STANDARD.encode(&blob) != joined {
        // one spelling only: no excess padding, no stray bits in the last character
        return err("bad base64");
    }
    if !blob.starts_with(SSHSIG_MAGIC) {
        return err("bad magic");
    }
    if blob.len() < 10 || u32::from_be_bytes(blob[6..10].try_into().expect("4 bytes")) != 1 {
        return err("unsupported version");
    }
    let (pk_blob, i) = take(&blob, 10, "public key")?;
    let (ns, i) = take(&blob, i, "namespace")?;
    let (reserved, i) = take(&blob, i, "reserved")?;
    let (hash_alg, i) = take(&blob, i, "hash algorithm")?;
    let (sig_blob, i) = take(&blob, i, "signature")?;
    if i != blob.len() {
        return err("trailing bytes");
    }
    if !reserved.is_empty() {
        return err("reserved field not empty");
    }
    let (key_type, j) = take(pk_blob, 0, "key type")?;
    let (key, j) = take(pk_blob, j, "key")?;
    if key_type != KEY_TYPE {
        return err("key type is not ssh-ed25519");
    }
    let Ok(key) = <[u8; 32]>::try_from(key) else { return err("bad ssh-ed25519 key") };
    if j != pk_blob.len() {
        return err("bad ssh-ed25519 key");
    }
    let (sig_type, j) = take(sig_blob, 0, "signature type")?;
    let (raw, j) = take(sig_blob, j, "signature bytes")?;
    if sig_type != KEY_TYPE {
        return err("signature type is not ssh-ed25519");
    }
    let Ok(raw) = <[u8; 64]>::try_from(raw) else { return err("bad ssh-ed25519 signature") };
    if j != sig_blob.len() {
        return err("bad ssh-ed25519 signature");
    }
    if !ns.is_ascii() || !hash_alg.is_ascii() {
        return err("namespace or hash algorithm is not ASCII");
    }
    Ok(SshSig {
        public_key: key,
        namespace: String::from_utf8(ns.to_vec()).expect("ASCII"),
        hash_alg: String::from_utf8(hash_alg.to_vec()).expect("ASCII"),
        signature: raw,
    })
}

/// The SSHSIG to-be-signed structure (OpenSSH PROTOCOL.sshsig):
/// "SSHSIG" | string(namespace) | string(reserved = "") | string(hash_alg) | string(H(message)).
pub fn signed_blob(namespace: &str, hash_alg: &str, message: &[u8]) -> Result<Vec<u8>, SigError> {
    let digest: Vec<u8> = match hash_alg {
        "sha512" => Sha512::digest(message).to_vec(),
        "sha256" => Sha256::digest(message).to_vec(),
        _ => return err("unsupported hash algorithm"),
    };
    if namespace.is_empty() || !namespace.is_ascii() {
        return err("bad namespace");
    }
    let mut out = SSHSIG_MAGIC.to_vec();
    out.extend(ssh_string(namespace.as_bytes()));
    out.extend(ssh_string(b""));
    out.extend(ssh_string(hash_alg.as_bytes()));
    out.extend(ssh_string(&digest));
    Ok(out)
}

// ------------------------------------------------------------------------------------------------ keys

fn valid_key(k: &[u8]) -> bool {
    <&[u8; 32]>::try_from(k).is_ok_and(point_is_canonical)
}

/// The trusted keys that are valid (32 bytes, a canonical curve point); invalid entries are dropped.
fn trusted<'a>(keys: &[&'a [u8]]) -> Vec<&'a [u8]> {
    keys.iter().copied().filter(|k| valid_key(k)).collect()
}

/// [`PUBLIC_KEYS`] as the slice list the functions below take.
pub fn shipped_keys() -> Vec<&'static [u8]> {
    PUBLIC_KEYS.iter().map(|k| k.as_slice()).collect()
}

/// True when at least one valid Ed25519 public key is in `keys`.
pub fn enabled(keys: &[&[u8]]) -> bool {
    !trusted(keys).is_empty()
}

/// `ssh-ed25519 AAAA... [comment]` -> the 32 raw key bytes. Strict.
pub fn public_key_from_openssh(line: &str) -> Result<[u8; 32], SigError> {
    let line = line.trim_matches(|c: char| c.is_ascii() && py_space(c));
    if line.is_empty() || line.chars().count() > 4096 || line.contains(['\r', '\n', '\0']) {
        return err("expected exactly one public key line");
    }
    let mut parts = line.split(|c: char| c.is_ascii() && py_space(c)).filter(|p| !p.is_empty());
    let (Some(kind), Some(b64)) = (parts.next(), parts.next()) else {
        return err("not an ssh-ed25519 public key line");
    };
    if kind != "ssh-ed25519" {
        return err("not an ssh-ed25519 public key line");
    }
    // Python's b64decode(validate=True): padding required, stray bits in the last character ignored
    const LENIENT: GeneralPurpose = GeneralPurpose::new(
        &base64::alphabet::STANDARD,
        GeneralPurposeConfig::new()
            .with_decode_allow_trailing_bits(true)
            .with_decode_padding_mode(DecodePaddingMode::RequireCanonical),
    );
    let Ok(blob) = LENIENT.decode(b64) else { return err("bad base64 in public key") };
    let (key_type, j) = take(&blob, 0, "key type")?;
    let (key, j) = take(&blob, j, "key")?;
    if key_type != KEY_TYPE || key.len() != 32 || j != blob.len() {
        return err("not an ssh-ed25519 public key");
    }
    let key: [u8; 32] = key.try_into().expect("32 bytes");
    if !point_is_canonical(&key) {
        return err("public key is not a valid Ed25519 point");
    }
    Ok(key)
}

// ------------------------------------------------------------------------------------------------ release check

/// The release fields a signature must bind (the values the download and the installer start will use).
#[derive(Debug, Clone, Copy)]
pub struct Release<'a> {
    pub repo: &'a str,
    pub version: &'a str,
    pub asset_name: &'a str,
    pub size: i64,
    pub sha256: &'a str,
}

/// Ok when `sig_text` is a valid SSHSIG signature, namespace [`NAMESPACE`], hash sha512/sha256, made by one of `keys`
/// over [`manifest`] of `rel`; otherwise the reason (never the signature itself), for the log.
pub fn check_release(sig_text: &[u8], rel: &Release, keys: &[&[u8]]) -> Result<(), String> {
    let trusted = trusted(keys);
    if trusted.is_empty() {
        return Err("no trusted release keys configured".into());
    }
    let msg = manifest(rel.repo, rel.version, rel.asset_name, rel.size, rel.sha256)
        .map_err(|e| format!("release data not signable ({e})"))?;
    let sig = parse_sshsig(sig_text).map_err(|e| format!("malformed signature ({e})"))?;
    if sig.namespace != NAMESPACE {
        return Err("wrong signature namespace".into());
    }
    if !HASH_ALGS.contains(&sig.hash_alg.as_str()) {
        return Err("unsupported signature hash algorithm".into());
    }
    let mut matched: Option<&[u8]> = None;
    for k in &trusted {
        // no early exit: every trusted key is compared
        if *k == sig.public_key.as_slice() && matched.is_none() {
            matched = Some(k);
        }
    }
    let Some(key) = matched else { return Err("signed by a key that is not trusted".into()) };
    let blob = signed_blob(&sig.namespace, &sig.hash_alg, &msg).map_err(|e| e.0)?;
    if !verify_ed25519(key, &blob, &sig.signature) {
        return Err("signature does not match this release (version, file, size or sha256)".into());
    }
    Ok(())
}

/// [`check_release`] as a yes / no. Never panics.
pub fn verify_release(sig_text: &[u8], rel: &Release, keys: &[&[u8]]) -> bool {
    check_release(sig_text, rel, keys).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::golden;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::Value;

    fn hex(s: &str) -> Vec<u8> {
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn to_hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    fn keys_of(v: &Value) -> Vec<Vec<u8>> {
        v.as_array().unwrap().iter().map(|k| hex(k.as_str().unwrap())).collect()
    }

    fn refs(v: &[Vec<u8>]) -> Vec<&[u8]> {
        v.iter().map(|k| k.as_slice()).collect()
    }

    // ---------------------------------------------------------------------------------------- golden parity

    #[test]
    fn golden_keys_match_dalek_signing() {
        // the Python test signer and ed25519-dalek agree on keys and (deterministic) signatures
        let g = golden::load("update_sig");
        for k in g["keys"].as_array().unwrap() {
            let seed: [u8; 32] = hex(k["seed"].as_str().unwrap()).try_into().unwrap();
            let sk = SigningKey::from_bytes(&seed);
            assert_eq!(to_hex(sk.verifying_key().as_bytes()), k["pub"].as_str().unwrap());
            assert_eq!(to_hex(&sk.sign(b"abc").to_bytes()), k["sig_of_abc"].as_str().unwrap());
        }
    }

    #[test]
    fn golden_shipped_keys() {
        let g = golden::load("update_sig");
        let want: Vec<String> = g["shipped_keys"].as_array().unwrap().iter().map(|k| k.as_str().unwrap().into()).collect();
        let have: Vec<String> = PUBLIC_KEYS.iter().map(|k| to_hex(k)).collect();
        assert_eq!(have, want, "PUBLIC_KEYS differs from update_sig.PUBLIC_KEYS");
        assert!(enabled(&shipped_keys()));
        assert_ne!(PUBLIC_KEYS[0], PUBLIC_KEYS[1], "shipped keys are distinct");
    }

    #[test]
    fn golden_verify_ed25519() {
        let g = golden::load("update_sig");
        let cases = g["verify"].as_array().unwrap();
        assert!(cases.len() > 100);
        for c in cases {
            let got = verify_ed25519(&hex(c["pk"].as_str().unwrap()), &hex(c["msg"].as_str().unwrap()),
                                     &hex(c["sig"].as_str().unwrap()));
            assert_eq!(got, c["out"].as_bool().unwrap(), "{}", c["label"]);
        }
    }

    #[test]
    fn golden_manifest() {
        let g = golden::load("update_sig");
        for c in g["manifest"].as_array().unwrap() {
            let s = |k: &str| c[k].as_str().unwrap().to_string();
            let got = manifest(&s("repo"), &s("version"), &s("asset_name"), c["size"].as_i64().unwrap(), &s("sha256"));
            let want = c["out"].as_str().map(hex);
            assert_eq!(got.ok(), want, "{c}");
        }
    }

    #[test]
    fn golden_parse_sshsig() {
        let g = golden::load("update_sig");
        for c in g["parse"].as_array().unwrap() {
            if let Some(h) = c.get("hex") {
                assert_eq!(parse_sshsig(&hex(h.as_str().unwrap())).is_ok(), c["out"].as_bool().unwrap_or(false));
                continue;
            }
            let text = c["text"].as_str().unwrap();
            let got = parse_sshsig(text.as_bytes());
            match c["out"].as_object() {
                None => assert!(got.is_err(), "{}: {got:?}", c["label"]),
                Some(o) => {
                    let p = got.unwrap_or_else(|e| panic!("{}: {e}", c["label"]));
                    assert_eq!(to_hex(&p.public_key), o["key"].as_str().unwrap());
                    assert_eq!(p.namespace, o["ns"].as_str().unwrap());
                    assert_eq!(p.hash_alg, o["alg"].as_str().unwrap());
                    assert_eq!(to_hex(&p.signature), o["sig"].as_str().unwrap());
                }
            }
        }
    }

    #[test]
    fn golden_signed_blob() {
        let g = golden::load("update_sig");
        for c in g["signed_blob"].as_array().unwrap() {
            let got = signed_blob(c["ns"].as_str().unwrap(), c["alg"].as_str().unwrap(), &hex(c["msg"].as_str().unwrap()));
            assert_eq!(got.ok().map(|b| to_hex(&b)), c["out"].as_str().map(String::from), "{c}");
        }
    }

    #[test]
    fn golden_public_key_from_openssh() {
        let g = golden::load("update_sig");
        for c in g["pubkey"].as_array().unwrap() {
            let got = public_key_from_openssh(c["line"].as_str().unwrap());
            assert_eq!(got.ok().map(|k| to_hex(&k)), c["out"].as_str().map(String::from), "{}", c["line"]);
        }
    }

    #[test]
    fn golden_enabled() {
        let g = golden::load("update_sig");
        for c in g["enabled"].as_array().unwrap() {
            let keys = keys_of(&c["keys"]);
            assert_eq!(enabled(&refs(&keys)), c["out"].as_bool().unwrap(), "{c}");
        }
    }

    #[test]
    fn golden_verify_release() {
        let g = golden::load("update_sig");
        let cases = g["release"].as_array().unwrap();
        let mut accepted = 0;
        for c in cases {
            let keys = keys_of(&c["keys"]);
            let rel = Release {
                repo: c["repo"].as_str().unwrap(),
                version: c["version"].as_str().unwrap(),
                asset_name: c["asset_name"].as_str().unwrap(),
                size: c["size"].as_i64().unwrap(),
                sha256: c["sha256"].as_str().unwrap(),
            };
            let got = verify_release(c["text"].as_str().unwrap().as_bytes(), &rel, &refs(&keys));
            assert_eq!(got, c["out"].as_bool().unwrap(), "{}", c["label"]);
            accepted += usize::from(got);
        }
        assert!(accepted >= 6 && accepted < cases.len() / 2, "{accepted} of {}", cases.len());
    }

    // ---------------------------------------------------------------------------------------- keys made here

    const REPO: &str = "warrenjbg/agent-start";

    fn armor(blob: &[u8]) -> String {
        let t = STANDARD.encode(blob);
        let lines: Vec<&str> = t.as_bytes().chunks(70).map(|c| std::str::from_utf8(c).unwrap()).collect();
        format!("{ARMOR_BEGIN}\n{}\n{ARMOR_END}\n", lines.join("\n"))
    }

    /// An SSHSIG made with a throwaway key generated here (ed25519-dalek's signer), field by field.
    fn sshsig(sk: &SigningKey, message: &[u8], ns: &str, alg: &str) -> String {
        let sig = sk.sign(&signed_blob(ns, alg, message).unwrap()).to_bytes();
        sshsig_raw(sk.verifying_key().as_bytes(), &sig, ns.as_bytes(), alg.as_bytes(), b"")
    }

    fn sshsig_raw(key: &[u8], sig: &[u8], ns: &[u8], alg: &[u8], trailing: &[u8]) -> String {
        let mut pk = ssh_string(KEY_TYPE);
        pk.extend(ssh_string(key));
        let mut sg = ssh_string(KEY_TYPE);
        sg.extend(ssh_string(sig));
        let mut b = SSHSIG_MAGIC.to_vec();
        b.extend(1u32.to_be_bytes());
        for f in [&pk[..], ns, b"", alg, &sg[..]] {
            b.extend(ssh_string(f));
        }
        b.extend_from_slice(trailing);
        armor(&b)
    }

    fn rel<'a>(version: &'a str, asset: &'a str, size: i64, sha: &'a str) -> Release<'a> {
        Release { repo: REPO, version, asset_name: asset, size, sha256: sha }
    }

    #[test]
    fn generated_keys_sign_and_refuse() {
        let signer = SigningKey::from_bytes(&[7u8; 32]);
        let backup = SigningKey::from_bytes(&[9u8; 32]);
        let stranger = SigningKey::from_bytes(&[11u8; 32]);
        let sha = "ab".repeat(32);
        let r = rel("9.9.0", "AgentStart-Setup-9.9.0.exe", 60_000, &sha);
        let msg = manifest(r.repo, r.version, r.asset_name, r.size, r.sha256).unwrap();
        let (pa, pb) = (signer.verifying_key().to_bytes(), backup.verifying_key().to_bytes());
        let trust: Vec<&[u8]> = vec![&pb, &pa];
        let good = sshsig(&signer, &msg, NAMESPACE, "sha512");
        assert!(verify_release(good.as_bytes(), &r, &trust), "good sha512");
        assert!(verify_release(sshsig(&signer, &msg, NAMESPACE, "sha256").as_bytes(), &r, &trust), "good sha256");
        assert!(verify_release(good.replace('\n', "\r\n").as_bytes(), &r, &trust), "CRLF");
        assert!(!verify_release(good.as_bytes(), &r, &[]), "no keys");
        assert!(!verify_release(good.as_bytes(), &r, &[&pb]), "not trusted");
        assert!(!verify_release(sshsig(&stranger, &msg, NAMESPACE, "sha512").as_bytes(), &r, &trust), "stranger");
        assert!(!verify_release(sshsig(&signer, &msg, "file", "sha512").as_bytes(), &r, &trust), "namespace");
        // replay / downgrade: one signature binds one release
        for other in [
            rel("9.9.1", "AgentStart-Setup-9.9.1.exe", 60_000, &sha),
            rel("9.8.0", "AgentStart-Setup-9.8.0.exe", 60_000, &sha),
            rel("9.9.0.0", "AgentStart-Setup-9.9.0.0.exe", 60_000, &sha),
            rel("9.9.0", "AgentStart-Setup-9.9.0.exe", 60_001, &sha),
            rel("9.9.0", "AgentStart-Setup-9.9.0.exe", 60_000, &"cd".repeat(32)),
            Release { repo: "someone/else", ..r },
        ] {
            assert!(!verify_release(good.as_bytes(), &other, &trust), "{other:?}");
        }
        // the embedded key is not trusted by itself: swapping it for the other trusted key fails the signature
        let p = parse_sshsig(good.as_bytes()).unwrap();
        assert!(!verify_release(sshsig_raw(&pb, &p.signature, NAMESPACE.as_bytes(), b"sha512", b"").as_bytes(), &r,
                                &trust));
        assert!(!verify_release(sshsig_raw(&pa, &p.signature, NAMESPACE.as_bytes(), b"sha512", b"\0").as_bytes(), &r,
                                &trust), "trailing bytes");
        assert!(verify_release(sshsig_raw(&pa, &p.signature, NAMESPACE.as_bytes(), b"sha512", b"").as_bytes(), &r,
                               &trust), "the builder reproduces a good signature");
        // S + L: the same signature, malleated
        let mut s = p.signature;
        let mut carry = 0u16;
        for i in 0..32 {
            let v = s[32 + i] as u16 + L_LE[i] as u16 + carry;
            s[32 + i] = v as u8;
            carry = v >> 8;
        }
        assert_eq!(carry, 0);
        assert!(!verify_release(sshsig_raw(&pa, &s, NAMESPACE.as_bytes(), b"sha512", b"").as_bytes(), &r, &trust));
        // every single-character change of the armor body is refused
        let lines: Vec<&str> = good.lines().collect();
        for (li, line) in lines.iter().enumerate().take(lines.len() - 1).skip(1) {
            for col in 0..line.len() {
                let c = line.as_bytes()[col];
                let swap = if c == b'A' { 'B' } else { 'A' };
                let mut l2: Vec<String> = lines.iter().map(|s| s.to_string()).collect();
                l2[li].replace_range(col..col + 1, &swap.to_string());
                let t = l2.join("\n") + "\n";
                assert!(!verify_release(t.as_bytes(), &r, &trust), "line {li} col {col}");
            }
        }
    }

    #[test]
    fn small_order_key_forgery_refused() {
        // identity key and identity R (y = 1) with S = 0: the cofactorless equation [0]B == R + [k]A holds for ANY
        // message. Python's verifier accepts this; verify_strict refuses small-order points (documented difference,
        // stricter). No trusted key is of small order.
        let mut identity = [0u8; 32];
        identity[0] = 1;
        assert!(point_is_canonical(&identity));
        let mut sig = [0u8; 64];
        sig[..32].copy_from_slice(&identity);
        assert!(!verify_ed25519(&identity, b"anything", &sig));
        assert!(enabled(&[&identity]), "as in Python, a small-order key still counts as a valid key");
    }

    // ---------------------------------------------------------------------------------------- the safety checks
    // one test per refusal, so breaking that one line fails a test by name

    #[test]
    fn scalar_bound() {
        assert!(!scalar_is_canonical(&L_LE), "S == L");
        let mut l1 = L_LE;
        l1[0] -= 1;
        assert!(scalar_is_canonical(&l1), "L - 1");
        assert!(!scalar_is_canonical(&[0xff; 32]));
        assert!(scalar_is_canonical(&[0; 32]));
        let mut over = L_LE;
        over[0] += 1;
        assert!(!scalar_is_canonical(&over), "L + 1");
    }

    #[test]
    fn encodings_checked_before_dalek() {
        let sk = SigningKey::from_bytes(&[6u8; 32]);
        let pk = sk.verifying_key().to_bytes();
        let sig = sk.sign(b"m").to_bytes();
        assert!(encodings_ok(&pk, &sig));
        let mut s_eq_l = sig;
        s_eq_l[32..].copy_from_slice(&L_LE);
        assert!(!encodings_ok(&pk, &s_eq_l), "S == L");
        let mut r_bad = sig;
        r_bad[..32].fill(0xff);
        assert!(!encodings_ok(&pk, &r_bad), "R y >= p");
        let mut r_sign = sig;
        r_sign[..32].fill(0);
        r_sign[0] = 1;
        r_sign[31] = 0x80;
        assert!(!encodings_ok(&pk, &r_sign), "R x = 0 with the sign bit");
        assert!(!encodings_ok(&[0xff; 32], &sig), "key y >= p");
    }

    #[test]
    fn non_canonical_points() {
        let mut y_eq_p_plus_1 = [0u8; 32];
        y_eq_p_plus_1[0] = 0xee; // 2^255 - 19 + 1 = ...ffee, little-endian
        y_eq_p_plus_1[1..31].fill(0xff);
        y_eq_p_plus_1[31] = 0x7f;
        assert!(!point_is_canonical(&y_eq_p_plus_1), "y = p + 1");
        let mut x0_sign = [0u8; 32];
        x0_sign[0] = 1;
        x0_sign[31] = 0x80;
        assert!(!point_is_canonical(&x0_sign), "x = 0 with the sign bit");
        assert!(!point_is_canonical(&[0xff; 32]));
    }

    #[test]
    fn parse_refusals() {
        let sk = SigningKey::from_bytes(&[3u8; 32]);
        let good = sshsig(&sk, b"m", NAMESPACE, "sha512");
        assert!(parse_sshsig(good.as_bytes()).is_ok());
        let p = parse_sshsig(good.as_bytes()).unwrap();
        let pk = sk.verifying_key().to_bytes();
        let ns = NAMESPACE.as_bytes();
        // trailing bytes
        assert!(parse_sshsig(sshsig_raw(&pk, &p.signature, ns, b"sha512", b"\0").as_bytes()).is_err());
        // key / signature lengths
        assert!(parse_sshsig(sshsig_raw(&pk[..31], &p.signature, ns, b"sha512", b"").as_bytes()).is_err());
        assert!(parse_sshsig(sshsig_raw(&pk, &p.signature[..63], ns, b"sha512", b"").as_bytes()).is_err());
        // non-canonical base64 (excess padding / stray bits): a namespace length that makes the blob need padding
        let padded = ["x", "xx", "xxx"]
            .iter()
            .map(|n| sshsig_raw(&pk, &p.signature, n.as_bytes(), b"sha512", b""))
            .find(|t| t.lines().nth_back(1).is_some_and(|l| l.ends_with('=') && !l.ends_with("==")))
            .unwrap();
        assert!(parse_sshsig(padded.as_bytes()).is_ok());
        let last = padded.lines().nth_back(1).unwrap().to_string();
        assert!(parse_sshsig(padded.replace(&last, &format!("{last}=")).as_bytes()).is_err(), "excess padding");
        // the character before '=' carries 2 unused bits: set one
        const B64: &str = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let c = last.as_bytes()[last.len() - 2] as char;
        let stray = B64.as_bytes()[B64.find(c).unwrap() | 1] as char;
        assert_ne!(stray, c);
        let bad = format!("{}{stray}=", &last[..last.len() - 2]);
        assert!(parse_sshsig(padded.replace(&last, &bad).as_bytes()).is_err(), "stray bits");
        // oversize / non-ASCII
        let big = format!("{good}{}", " ".repeat(MAX_SIG_BYTES));
        assert!(parse_sshsig(big.as_bytes()).is_err());
        assert!(parse_sshsig("\u{e9}".as_bytes()).is_err());
        // reserved field / magic / version
        let blob = |magic: &[u8], ver: u32, reserved: &[u8]| {
            let mut b = magic.to_vec();
            b.extend(ver.to_be_bytes());
            let mut k = ssh_string(KEY_TYPE);
            k.extend(ssh_string(&pk));
            let mut s = ssh_string(KEY_TYPE);
            s.extend(ssh_string(&p.signature));
            for f in [&k[..], ns, reserved, b"sha512", &s[..]] {
                b.extend(ssh_string(f));
            }
            armor(&b)
        };
        assert!(parse_sshsig(blob(b"SSHSIG", 1, b"").as_bytes()).is_ok());
        assert!(parse_sshsig(blob(b"SSHSIG", 1, b"x").as_bytes()).is_err(), "reserved");
        assert!(parse_sshsig(blob(b"SSHSIH", 1, b"").as_bytes()).is_err(), "magic");
        assert!(parse_sshsig(blob(b"SSHSIG", 2, b"").as_bytes()).is_err(), "version");
        // a length field that points past the end
        let mut b = b"SSHSIG".to_vec();
        b.extend(1u32.to_be_bytes());
        b.extend(0xffff_fff0u32.to_be_bytes());
        b.extend([0u8; 40]);
        assert!(parse_sshsig(armor(&b).as_bytes()).is_err());
    }

    #[test]
    fn take_bounds() {
        assert!(take(&[0, 0, 0, 4, 1, 2, 3, 4], 0, "x").is_ok());
        assert!(take(&[0, 0, 0, 5, 1, 2, 3, 4], 0, "x").is_err());
        assert!(take(&[0, 0, 0], 0, "x").is_err());
        assert!(take(&[0, 0, 0, 0], usize::MAX - 1, "x").is_err());
    }

    #[test]
    fn manifest_refusals() {
        let ok = |r: &str, v: &str, a: &str, z: i64, h: &str| manifest(r, v, a, z, h).is_ok();
        let h = "0".repeat(64);
        assert!(ok("a/b", "1.2", "AgentStart-Setup-1.2.exe", 5, &h));
        assert!(!ok("a/..", "1.2", "AgentStart-Setup-1.2.exe", 5, &h), "repo ..");
        assert!(!ok("a/b\n", "1.2", "AgentStart-Setup-1.2.exe", 5, &h), "LF");
        assert!(!ok("a/b", "01.2", "AgentStart-Setup-01.2.exe", 5, &h), "leading zero");
        assert!(!ok("a/b", "1.2.3.4.5", "AgentStart-Setup-1.2.3.4.5.exe", 5, &h), "five parts");
        assert!(!ok("a/b", "1.2", "AgentStart-Setup-1.3.exe", 5, &h), "asset name");
        assert!(!ok("a/b", "1.2", "AgentStart-Setup-1.2.exe", 0, &h), "size 0");
        assert!(!ok("a/b", "1.2", "AgentStart-Setup-1.2.exe", 5, &"A".repeat(64)), "upper-case sha");
    }

    #[test]
    fn namespace_and_hash_checked() {
        let sk = SigningKey::from_bytes(&[4u8; 32]);
        let pk = sk.verifying_key().to_bytes();
        let sha = "ab".repeat(32);
        let r = rel("1.0", "AgentStart-Setup-1.0.exe", 9, &sha);
        let msg = manifest(r.repo, r.version, r.asset_name, r.size, r.sha256).unwrap();
        // a validly signed blob for another namespace: refused by the namespace check alone
        assert_eq!(check_release(sshsig(&sk, &msg, "git", "sha512").as_bytes(), &r, &[&pk]),
                   Err("wrong signature namespace".into()));
        assert!(signed_blob(NAMESPACE, "sha1", &msg).is_err());
        assert!(signed_blob("", "sha512", &msg).is_err());
    }
}
