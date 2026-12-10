//! Keys that may sign launcher releases (`SHA256SUMS.sig`, an ed25519 signature over the exact `SHA256SUMS`
//! bytes, as hex). Generate a key pair with `cargo run -p ferro-sign -- keygen`, add the public half here and
//! store the secret half as the `UPDATE_SIGNING_KEY` Actions secret.

/// Public keys (hex) that installed launchers trust. While this is empty, no release can be installed in-app:
/// every update is only linked, and the release workflows refuse to sign.
pub const RELEASE_KEYS: &[&str] = &["dfce262fddf4e176bd33b2c332c4b14a071ef6b3749e46ced0ebcfdb5dd7ac5f"];

/// A published test key. It is trusted only by demo installs and by builds compiled with `FERRO_UPDATE_TEST`
/// set (local end-to-end tests), never by release builds.
pub const TEST_SECRET_SEED: &str = "b2045ab6e3326df501a13e48d7c482594b9ae0087e3c71d4a5fa6a39bf5330c5";

fn test_signing_key() -> ed25519_dalek::SigningKey {
    let seed: [u8; 32] = hex::decode(TEST_SECRET_SEED).expect("hex").try_into().expect("32 bytes");
    ed25519_dalek::SigningKey::from_bytes(&seed)
}

/// Public half of `TEST_SECRET_SEED` (hex).
pub fn test_public_key() -> String {
    hex::encode(test_signing_key().verifying_key().to_bytes())
}

/// Signs with the test key (demo generator and tests).
pub fn test_sign(bytes: &[u8]) -> String {
    use ed25519_dalek::Signer;
    hex::encode(test_signing_key().sign(bytes).to_bytes())
}

/// Keys this build accepts. `demo` = the fake install of a demo data root.
pub fn trusted_keys(demo: bool) -> Vec<String> {
    let mut keys: Vec<String> = RELEASE_KEYS.iter().map(|k| k.to_string()).collect();
    if demo || crate::self_update::TEST_BUILD {
        keys.push(test_public_key());
    }
    keys
}
