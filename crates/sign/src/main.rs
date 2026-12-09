//! Release signing for in-app updates (dev/CI tool, never shipped).
//!
//! ```text
//! ferro-sign keygen              print a new secret seed and its public key (hex)
//! ferro-sign sign <file> [--test] write <file>.sig with the key in UPDATE_SIGNING_KEY (hex seed)
//! ferro-sign verify <file> [--test] check <file>.sig against the keys built into ferro
//! ```
//!
//! `sign` refuses a key whose public half isn't in `ferro_core::update_key::RELEASE_KEYS`, so CI can't publish
//! a signature that installed launchers would reject. `--test` uses the public test key instead (tests and demos only).

use ed25519_dalek::{Signer, SigningKey};
use ferro_core::update_key;

fn main() {
    if let Err(e) = run() {
        eprintln!("ferro-sign: {e}");
        std::process::exit(1);
    }
}

fn keys(test: bool) -> Vec<String> {
    if test { vec![update_key::test_public_key()] } else { update_key::RELEASE_KEYS.iter().map(|k| k.to_string()).collect() }
}

fn run() -> Result<(), String> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let test = args.iter().any(|a| a == "--test");
    let args: Vec<&str> = args.iter().map(String::as_str).filter(|a| *a != "--test").collect();
    match args.as_slice() {
        ["keygen"] => {
            let mut seed = [0u8; 32];
            getrandom::fill(&mut seed).map_err(|e| format!("no system randomness: {e}"))?;
            let key = SigningKey::from_bytes(&seed);
            println!("secret (UPDATE_SIGNING_KEY, keep private): {}", hex::encode(seed));
            println!("public (add to RELEASE_KEYS in crates/core/src/update_key.rs): {}", hex::encode(key.verifying_key().to_bytes()));
            Ok(())
        }
        ["sign", file] => {
            let seed = if test {
                update_key::TEST_SECRET_SEED.to_string()
            } else {
                std::env::var("UPDATE_SIGNING_KEY").map_err(|_| "UPDATE_SIGNING_KEY is not set; refusing to publish an unsigned release".to_string())?
            };
            let seed: [u8; 32] = hex::decode(seed.trim()).ok().and_then(|b| b.try_into().ok()).ok_or("UPDATE_SIGNING_KEY must be 64 hex characters")?;
            let key = SigningKey::from_bytes(&seed);
            let public = hex::encode(key.verifying_key().to_bytes());
            let trusted = if test { public == update_key::test_public_key() } else { update_key::RELEASE_KEYS.contains(&public.as_str()) };
            if !trusted {
                return Err(format!("public key {public} isn't in RELEASE_KEYS; installed launchers would reject this signature"));
            }
            let bytes = std::fs::read(file).map_err(|e| format!("reading {file}: {e}"))?;
            let sig = hex::encode(key.sign(&bytes).to_bytes());
            let out = format!("{file}.sig");
            std::fs::write(&out, format!("{sig}\n")).map_err(|e| format!("writing {out}: {e}"))?;
            ferro_core::self_update::verify_signature(&bytes, &sig, &keys(test)).map_err(|e| format!("{e:#}"))?;
            println!("signed {file} -> {out} (key {public})");
            Ok(())
        }
        ["verify", file] => {
            let bytes = std::fs::read(file).map_err(|e| format!("reading {file}: {e}"))?;
            let sig = std::fs::read_to_string(format!("{file}.sig")).map_err(|e| format!("reading {file}.sig: {e}"))?;
            ferro_core::self_update::verify_signature(&bytes, &sig, &keys(test)).map_err(|e| format!("{e:#}"))?;
            println!("{file}: signature ok");
            Ok(())
        }
        _ => Err("usage: ferro-sign keygen | sign <file> [--test] | verify <file> [--test]".into()),
    }
}
