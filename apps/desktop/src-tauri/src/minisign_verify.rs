use std::path::Path;

/// Minisign Ed25519 public key for verifying PAW release signatures.
///
/// Key id `AC7B75EDC3AA18AA`. The matching secret key lives only in the CircleCI context
/// `jjp-release-signing` (`MINISIGN_SECRET_KEY_B64`, attached to `release-sign` alone) and in the
/// maintainer's offline backup; the public half is also committed as `minisign.pub`, quoted in
/// both READMEs, and — base64 of the whole `minisign.pub` — set as the updater `pubkey` in
/// `tauri.conf.json`. `check:release-key` keeps all of them in step: a mismatch makes every
/// valid signature look forged.
///
/// ⚠ **Replaced again 2026-10-13.** The 2026-07-30 key (`95CE8928AA552FE4`) lost its secret
/// half, so nothing could be signed for it any more.
///
/// ⚠ **Replaced 2026-07-30.** Until then this constant held **upstream Zephyr's** key
/// (`RWRkVQqG…`), introduced by upstream in `f254c3c` and carried through the 2026-07-05 rebrand,
/// which renamed the symbol `ZEPHYR_PUBLIC_KEY` → `JIOJIOPAW_PUBLIC_KEY` and left the value
/// untouched. That was a trust anchor we did not hold the secret half of: we could not sign
/// anything this key accepts, while upstream could. It stayed harmless only because nothing calls
/// the function below. **A rename sweep has to cover trust roots, not just symbols.**
const JIOJIOPAW_PUBLIC_KEY: &str = "RWSqGKrD7XV7rNL+zlQiOFa5fLfJxUAlYeOSFQ6Q8+9Rv7Y1f3vPspZ8";

/// Verify a Minisign Ed25519 signature against a file.
///
/// ⚠ **Currently has no callers.** ⭐ 2026-10-13: the in-app updater
/// is the official `tauri-plugin-updater`, which verifies the same `.minisig` signatures itself
/// (`minisign_verify` crate) against the `pubkey` in `tauri.conf.json` — the same key as above,
/// kept in step by `check:release-key`. This function stays for verifying a file by hand-written
/// code paths; nothing in the app calls it today.
///
/// # Arguments
/// * `file_path` - Path to the file whose signature is being verified.
/// * `signature_content` - The full content of the `.minisig` signature file.
///
/// # Errors
/// Returns an error string if the public key cannot be parsed, the signature
/// cannot be decoded, the file cannot be read, or the signature verification fails.
pub fn verify_minisign_signature(file_path: &Path, signature_content: &str) -> Result<(), String> {
    let public_key = minisign::PublicKey::from_base64(JIOJIOPAW_PUBLIC_KEY)
        .map_err(|e| format!("Failed to parse Minisign public key: {e}"))?;

    let signature_box = minisign::SignatureBox::from_string(signature_content)
        .map_err(|e| format!("Failed to decode Minisign signature: {e}"))?;

    let mut file = std::fs::File::open(file_path)
        .map_err(|e| format!("Failed to open file for signature verification: {e}"))?;

    // We need to read the file content and provide it to verify.
    // minisign::verify requires Read + Seek, and File implements both.
    minisign::verify(&public_key, &signature_box, &mut file, true, false, false)
        .map_err(|e| format!("Minisign signature verification failed: {e}"))?;

    Ok(())
}
