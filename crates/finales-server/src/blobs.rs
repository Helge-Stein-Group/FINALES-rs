//! Where the bytes of attachments are kept: in files named by their
//! SHA-256 under `<data dir>/blobs`, or in memory when the server runs
//! without a data directory.
//!
//! Files that arrive in parts (see [`crate::uploads`]) are never held in
//! memory: they are moved into place with [`Blobs::adopt`] and read back
//! in ranges through [`Blobs::locate`]. A server without a data directory
//! keeps them in a temporary directory for as long as it runs.

use finales_core::crypto::{hex_encode, sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// How much an in-memory server keeps before it refuses more files.
const MEMORY_LIMIT: usize = 256 * 1024 * 1024;

pub struct Blobs {
    dir: Option<PathBuf>,
    /// Where files on disk go when there is no data directory.
    spill: PathBuf,
    memory: Mutex<(usize, HashMap<String, Vec<u8>>)>,
}

/// Where the bytes of a stored file are.
pub enum Stored {
    Memory(Vec<u8>),
    /// A file and its length.
    File(PathBuf, u64),
}

impl Stored {
    pub fn len(&self) -> u64 {
        match self {
            Stored::Memory(bytes) => bytes.len() as u64,
            Stored::File(_, length) => *length,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

impl Drop for Blobs {
    fn drop(&mut self) {
        if self.dir.is_none() {
            let _ = std::fs::remove_dir_all(&self.spill);
        }
    }
}

impl Blobs {
    pub fn open(data_dir: Option<&Path>) -> Blobs {
        let spill = std::env::temp_dir().join(format!("finales-files-{}", finales_core::crypto::uuid4()));
        Blobs { dir: data_dir.map(|dir| dir.join("blobs")), spill, memory: Mutex::new((0, HashMap::new())) }
    }

    /// The directory files on disk are kept in.
    fn files(&self) -> &Path {
        self.dir.as_deref().unwrap_or(&self.spill)
    }

    /// Where uploads are assembled: on the same file system as the files,
    /// so that a finished upload is moved into place, not copied.
    pub fn uploads_dir(&self) -> PathBuf {
        match &self.dir {
            Some(dir) => dir.parent().unwrap_or(dir).join("uploads"),
            None => self.spill.join("uploads"),
        }
    }

    /// Takes over the file at `file`, whose content has the SHA-256
    /// `digest`. The file is moved; if the content is known already, it is
    /// removed.
    pub fn adopt(&self, file: &Path, digest: &str) -> Result<(), String> {
        let path = Blobs::path(self.files(), digest);
        if path.exists() {
            let _ = std::fs::remove_file(file);
            return Ok(());
        }
        let folder = path.parent().unwrap_or(self.files());
        std::fs::create_dir_all(folder)
            .and_then(|()| std::fs::rename(file, &path))
            .map_err(|e| format!("cannot store the file: {e}"))
    }

    /// Finds a stored file without reading it.
    pub fn locate(&self, digest: &str) -> Option<Stored> {
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        if let Some(bytes) = self.memory.lock().unwrap_or_else(|e| e.into_inner()).1.get(digest) {
            return Some(Stored::Memory(bytes.clone()));
        }
        let path = Blobs::path(self.files(), digest);
        let length = std::fs::metadata(&path).ok().filter(|m| m.is_file())?.len();
        Some(Stored::File(path, length))
    }

    fn path(dir: &Path, digest: &str) -> PathBuf {
        dir.join(&digest[..2]).join(digest)
    }

    /// Stores `bytes` and returns their SHA-256 in hex. Storing the same
    /// content twice keeps one copy.
    pub fn put(&self, bytes: &[u8]) -> Result<String, String> {
        let digest = hex_encode(&sha256(bytes));
        match &self.dir {
            Some(dir) => {
                let path = Blobs::path(dir, &digest);
                if !path.exists() {
                    let folder = path.parent().unwrap_or(dir);
                    std::fs::create_dir_all(folder).map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
                    // Write beside the target and rename, so that a crash
                    // never leaves half a file under a valid name.
                    let partial = path.with_extension("part");
                    std::fs::write(&partial, bytes)
                        .and_then(|()| std::fs::rename(&partial, &path))
                        .map_err(|e| format!("cannot store the file: {e}"))?;
                }
            }
            None => {
                let mut memory = self.memory.lock().unwrap_or_else(|e| e.into_inner());
                if !memory.1.contains_key(&digest) {
                    if memory.0 + bytes.len() > MEMORY_LIMIT {
                        return Err("this server keeps files in memory and is full; start it with a data directory to keep more".into());
                    }
                    memory.0 += bytes.len();
                    memory.1.insert(digest.clone(), bytes.to_vec());
                }
            }
        }
        Ok(digest)
    }

    pub fn get(&self, digest: &str) -> Option<Vec<u8>> {
        if digest.len() != 64 || !digest.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        match self.locate(digest)? {
            Stored::Memory(bytes) => Some(bytes),
            Stored::File(path, _) => std::fs::read(path).ok(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn content_is_kept_once_and_found_again() {
        let dir = std::env::temp_dir().join(format!("finales-blobs-{}", finales_core::crypto::uuid4()));
        for blobs in [Blobs::open(None), Blobs::open(Some(&dir))] {
            let first = blobs.put(b"a photo").unwrap();
            assert_eq!(blobs.put(b"a photo").unwrap(), first);
            assert_eq!(first.len(), 64);
            assert_eq!(blobs.get(&first).as_deref(), Some(&b"a photo"[..]));
            assert_eq!(blobs.get(&"0".repeat(64)), None);
            assert_eq!(blobs.get("../../etc/passwd"), None, "only digests are looked up");

            // A file that arrived in parts is moved into place.
            let uploads = blobs.uploads_dir();
            std::fs::create_dir_all(&uploads).unwrap();
            let part = uploads.join("x.part");
            std::fs::write(&part, b"a large file").unwrap();
            let digest = hex_encode(&sha256(b"a large file"));
            blobs.adopt(&part, &digest).unwrap();
            assert!(!part.exists());
            assert!(matches!(blobs.locate(&digest), Some(Stored::File(_, 12))));
            assert_eq!(blobs.get(&digest).as_deref(), Some(&b"a large file"[..]));
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
