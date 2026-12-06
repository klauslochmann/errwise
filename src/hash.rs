//! Small hashing helpers shared by the run artifacts and the dedup audit.
//!
//! The digests are the same SHA-256 hex strings that appear in `run.json`, so a
//! recorded value can be recomputed by hand with `sha256sum`.

use sha2::{Digest, Sha256};

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(bytes);
    format!("{:x}", hasher.finalize())
}
