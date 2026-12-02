//! SHA-256 of a file, computed by the Windows CNG (BCrypt) API.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::Path;

use anyhow::{Context, Result};
use windows::core::PCWSTR;
use windows::Win32::Security::Cryptography::{
    BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
    BCryptOpenAlgorithmProvider, BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS,
    BCRYPT_SHA256_ALGORITHM,
};

/// The file is read in blocks of this size.
const BLOCK: usize = 64 * 1024;

const HASHING: &str = "computing the SHA-256";

/// An open algorithm provider, closed on drop.
struct Provider(BCRYPT_ALG_HANDLE);

impl Provider {
    fn sha256() -> Result<Provider> {
        let mut handle = BCRYPT_ALG_HANDLE::default();
        // SAFETY: `handle` outlives the call; no implementation name, no flags.
        unsafe {
            BCryptOpenAlgorithmProvider(
                &mut handle,
                BCRYPT_SHA256_ALGORITHM,
                PCWSTR::null(),
                BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
            )
        }
        .ok()
        .context(HASHING)?;
        Ok(Provider(handle))
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        // SAFETY: closed once, here.
        let _ = unsafe { BCryptCloseAlgorithmProvider(self.0, 0) };
    }
}

/// A hash in progress, destroyed on drop. Declare it after its `Provider`, so it
/// is destroyed first.
struct Hash(BCRYPT_HASH_HANDLE);

impl Hash {
    fn new(provider: &Provider) -> Result<Hash> {
        let mut handle = BCRYPT_HASH_HANDLE::default();
        // SAFETY: the provider is open and `handle` outlives the call; CNG allocates
        // the hash object itself and there is no secret (no HMAC).
        unsafe { BCryptCreateHash(provider.0, &mut handle, None, None, 0) }.ok().context(HASHING)?;
        Ok(Hash(handle))
    }

    fn update(&self, data: &[u8]) -> Result<()> {
        // SAFETY: the hash is open while `self` lives and `data` outlives the call.
        unsafe { BCryptHashData(self.0, data, 0) }.ok().context(HASHING)
    }

    fn finish(&self) -> Result<[u8; 32]> {
        let mut digest = [0u8; 32];
        // SAFETY: the hash is open while `self` lives and SHA-256 writes exactly the
        // 32 bytes of `digest`.
        unsafe { BCryptFinishHash(self.0, &mut digest, 0) }.ok().context(HASHING)?;
        Ok(digest)
    }
}

impl Drop for Hash {
    fn drop(&mut self) {
        // SAFETY: destroyed once, here.
        let _ = unsafe { BCryptDestroyHash(self.0) };
    }
}

pub fn sha256_file(path: &Path) -> Result<[u8; 32]> {
    let reading = || format!("reading {}", path.display());
    let mut file = File::open(path).with_context(reading)?;
    let provider = Provider::sha256()?;
    let hash = Hash::new(&provider)?;
    let mut block = vec![0u8; BLOCK];
    loop {
        match file.read(&mut block) {
            Ok(0) => break,
            Ok(n) => hash.update(&block[..n])?,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) => return Err(e).with_context(reading),
        }
    }
    hash.finish()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::testutil::TempDir;

    fn hex(bytes: [u8; 32]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    fn hash_of(tmp: &TempDir, content: &[u8]) -> String {
        let path = tmp.0.join("file.bin");
        std::fs::write(&path, content).unwrap();
        hex(sha256_file(&path).unwrap())
    }

    #[test]
    fn known_vectors() {
        let tmp = TempDir::new("hash-vectors");
        assert_eq!(hash_of(&tmp, b"abc"), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(hash_of(&tmp, b""), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        // Several 64 KiB blocks and a partial last one.
        assert_eq!(
            hash_of(&tmp, &vec![b'a'; 1_000_000]),
            "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0"
        );
    }

    #[test]
    fn a_missing_file_is_an_error() {
        let tmp = TempDir::new("hash-missing");
        assert!(sha256_file(&tmp.0.join("nope.bin")).is_err());
    }
}
