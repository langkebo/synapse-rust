//! Chunked file hashing, split out of `crypto` to keep that file inside its size
//! ratchet. The digest is the same SHA-256 / base64url-no-pad as
//! [`crate::content_hash`] — only the I/O shape differs.

use base64::engine::general_purpose::STANDARD_NO_PAD;
use base64::Engine as _;
use sha2::{Digest, Sha256};

/// [`crate::content_hash`] for a file, hashed in fixed-size chunks.
///
/// Byte-for-byte equivalent to `content_hash(&fs::read(path)?)`, but peak memory
/// stays at one chunk. The streaming upload path spools a request body to disk
/// *before* it knows the hash, so it must not read the file back into one buffer
/// (that would reintroduce the `max_upload_size`-sized allocation it avoids).
pub fn content_hash_file(path: &std::path::Path) -> std::io::Result<String> {
    use std::io::Read as _;

    const CHUNK_BYTES: usize = 64 * 1024;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; CHUNK_BYTES];
    loop {
        let read = file.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(STANDARD_NO_PAD.encode(hasher.finalize()))
}
