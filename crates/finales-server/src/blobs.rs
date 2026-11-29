//! Where the bytes of attachments are kept: in files named by their
//! SHA-256 under `<data dir>/blobs`, or in memory when the server runs
//! without a data directory.
//!
//! Files that arrive in parts (see [`crate::uploads`]) are never held in
//! memory: they are moved into place with [`Blobs::adopt`] and read back
//! in ranges through [`Blobs::locate`]. A server without a data directory
//! keeps them in a temporary directory for as long as it runs.
//!
//! Content is kept once per digest, however many attachments name it, and
//! is removed with [`Blobs::remove`] when the last of them is gone. Between
//! storing a file and committing the attachment that names it, the caller
//! keeps a [`Hold`] on the digest, so that the removal of another
//! attachment with the same content cannot take the file away in between.
//!
//! A file is synced to disk, and so is the directory entry that names it,
//! before the caller commits the attachment: an attachment the store knows
//! always has its bytes. Directories are created with mode 0700 and files
//! with 0600 (see [`crate::store::private_file`]).

use crate::store::{create_private_dir, private_file};
use finales_core::crypto::{hex_encode, sha256, uuid4};
use std::collections::HashMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

/// How much an in-memory server keeps before it refuses more files.
const MEMORY_LIMIT: usize = 256 * 1024 * 1024;

/// What a write says when there is no room left. There is no way to ask
/// for the free space beforehand with the standard library alone, so a
/// full disk shows when writing: the half-written file is removed and the
/// request fails with this.
pub const DISK_FULL: &str = "the disk of the server is full";

pub(crate) fn describe(error: std::io::Error) -> String {
    if error.kind() == std::io::ErrorKind::StorageFull {
        DISK_FULL.to_string()
    } else {
        format!("cannot store the file: {error}")
    }
}

pub struct Blobs {
    dir: Option<PathBuf>,
    /// Where files on disk go when there is no data directory.
    spill: PathBuf,
    memory: Mutex<(usize, HashMap<String, Vec<u8>>)>,
    /// Digests that are being stored, and by how many requests.
    held: Mutex<HashMap<String, usize>>,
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

/// Keeps the content with one digest from being removed. Taken before the
/// content is stored and dropped after the attachment that names it is
/// committed (or was not).
pub struct Hold<'a> {
    blobs: &'a Blobs,
    digest: String,
}

impl Hold<'_> {
    pub fn digest(&self) -> &str {
        &self.digest
    }
}

impl Drop for Hold<'_> {
    fn drop(&mut self) {
        let mut held = self.blobs.held.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(count) = held.get_mut(&self.digest) {
            *count -= 1;
            if *count == 0 {
                held.remove(&self.digest);
            }
        }
    }
}

impl Drop for Blobs {
    fn drop(&mut self) {
        if self.dir.is_none() {
            let _ = std::fs::remove_dir_all(&self.spill);
        }
    }
}

fn is_digest(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Makes the name of a new file in `folder` last through a power cut.
fn sync_folder(folder: &Path) -> std::io::Result<()> {
    // A directory cannot be opened for this on Windows, where the file
    // system journals the rename itself.
    #[cfg(unix)]
    std::fs::File::open(folder)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = folder;
    Ok(())
}

impl Blobs {
    pub fn open(data_dir: Option<&Path>) -> Blobs {
        let spill = std::env::temp_dir().join(format!("finales-files-{}", uuid4()));
        let blobs = Blobs {
            dir: data_dir.map(|dir| dir.join("blobs")),
            spill,
            memory: Mutex::new((0, HashMap::new())),
            held: Mutex::new(HashMap::new()),
        };
        blobs.remove_partial_files();
        blobs
    }

    /// Removes what a crash left half-written. Nothing else writes here:
    /// the store's lock file admits one process per data directory.
    fn remove_partial_files(&self) {
        let Some(dir) = &self.dir else { return };
        for folder in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            for entry in std::fs::read_dir(folder.path()).into_iter().flatten().flatten() {
                if entry.path().extension().is_some_and(|e| e == "part") {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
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

    /// Keeps the content with `digest` from being removed for as long as
    /// the returned value lives.
    pub fn hold(&self, digest: &str) -> Hold<'_> {
        *self.held.lock().unwrap_or_else(|e| e.into_inner()).entry(digest.to_string()).or_default() += 1;
        Hold { blobs: self, digest: digest.to_string() }
    }

    /// Takes over the file at `file`, whose content has the SHA-256
    /// `digest`. The file is moved; if the content is known already, it is
    /// removed. Hold the digest (see [`Blobs::hold`]) from before this call
    /// until the attachment is committed.
    pub fn adopt(&self, file: &Path, digest: &str) -> Result<(), String> {
        if !is_digest(digest) {
            return Err("cannot store the file: its digest is not a SHA-256".into());
        }
        let path = Blobs::path(self.files(), digest);
        if path.exists() {
            let _ = std::fs::remove_file(file);
            return Ok(());
        }
        let folder = path.parent().unwrap_or(self.files());
        let durable = self.dir.is_some();
        create_private_dir(folder)
            .and_then(|()| {
                if durable {
                    std::fs::OpenOptions::new().append(true).open(file)?.sync_all()?;
                }
                std::fs::rename(file, &path)?;
                if durable {
                    sync_folder(folder)?;
                }
                Ok(())
            })
            .map_err(describe)
    }

    /// Finds a stored file without reading it.
    pub fn locate(&self, digest: &str) -> Option<Stored> {
        if !is_digest(digest) {
            return None;
        }
        if let Some(bytes) = self.memory.lock().unwrap_or_else(|e| e.into_inner()).1.get(digest) {
            return Some(Stored::Memory(bytes.clone()));
        }
        let path = Blobs::path(self.files(), digest);
        let length = std::fs::metadata(&path).ok().filter(|m| m.is_file())?.len();
        Some(Stored::File(path, length))
    }

    /// The length of a stored file, without reading or copying it.
    pub fn size(&self, digest: &str) -> Option<u64> {
        if !is_digest(digest) {
            return None;
        }
        if let Some(bytes) = self.memory.lock().unwrap_or_else(|e| e.into_inner()).1.get(digest) {
            return Some(bytes.len() as u64);
        }
        std::fs::metadata(Blobs::path(self.files(), digest)).ok().filter(|m| m.is_file()).map(|m| m.len())
    }

    fn path(dir: &Path, digest: &str) -> PathBuf {
        dir.join(&digest[..2]).join(digest)
    }

    /// Stores `bytes` and returns their SHA-256 in hex. Storing the same
    /// content twice keeps one copy.
    pub fn put(&self, bytes: &[u8]) -> Result<String, String> {
        self.put_held(bytes).map(|hold| hold.digest.clone())
    }

    /// As [`Blobs::put`], and keeps the content from being removed until
    /// the returned hold is dropped: after the attachment is committed.
    pub fn put_held(&self, bytes: &[u8]) -> Result<Hold<'_>, String> {
        let hold = self.hold(&hex_encode(&sha256(bytes)));
        let digest = hold.digest();
        match &self.dir {
            Some(dir) => {
                let path = Blobs::path(dir, digest);
                if !path.exists() {
                    let folder = path.parent().unwrap_or(dir);
                    create_private_dir(folder).map_err(|e| format!("cannot create {}: {e}", folder.display()))?;
                    // Write beside the target and rename, so that a crash
                    // never leaves half a file under a valid name. The
                    // name is this write's own: two requests storing the
                    // same content do not write into each other's file.
                    let partial = folder.join(format!("{digest}.{}.part", uuid4()));
                    let written = private_file()
                        .write(true)
                        .create_new(true)
                        .open(&partial)
                        .and_then(|mut file| {
                            file.write_all(bytes)?;
                            file.sync_all()
                        })
                        .and_then(|()| std::fs::rename(&partial, &path))
                        .and_then(|()| sync_folder(folder));
                    if let Err(error) = written {
                        let _ = std::fs::remove_file(&partial);
                        return Err(describe(error));
                    }
                }
            }
            None => {
                let mut memory = self.memory.lock().unwrap_or_else(|e| e.into_inner());
                if !memory.1.contains_key(digest) {
                    if memory.0 + bytes.len() > MEMORY_LIMIT {
                        return Err("this server keeps files in memory and is full; start it with a data directory to keep more".into());
                    }
                    memory.0 += bytes.len();
                    memory.1.insert(digest.to_string(), bytes.to_vec());
                }
            }
        }
        Ok(hold)
    }

    /// Removes the content with `digest`. The caller has made sure, with
    /// the store locked, that no attachment names it any more. Content a
    /// request is storing at this moment (see [`Blobs::hold`]) stays.
    /// Returns whether something was removed.
    pub fn remove(&self, digest: &str) -> bool {
        if !is_digest(digest) {
            return false;
        }
        // Kept locked to the end: nobody takes a hold halfway through.
        let held = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if held.contains_key(digest) {
            return false;
        }
        let mut memory = self.memory.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(bytes) = memory.1.remove(digest) {
            memory.0 -= bytes.len();
            return true;
        }
        drop(memory);
        std::fs::remove_file(Blobs::path(self.files(), digest)).is_ok()
    }

    pub fn get(&self, digest: &str) -> Option<Vec<u8>> {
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
            assert_eq!(blobs.size(&first), Some(7));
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

            // Removed when asked, unless a request is just storing it.
            let hold = blobs.put_held(b"a photo").unwrap();
            assert!(!blobs.remove(&first), "it is held");
            assert!(blobs.get(&first).is_some());
            drop(hold);
            assert!(blobs.remove(&first));
            assert_eq!(blobs.get(&first), None);
            assert!(!blobs.remove(&first), "it is gone");
            assert!(!blobs.remove("../../etc/passwd"));
            assert!(blobs.remove(&digest));
            assert_eq!(blobs.size(&digest), None);
            // And it can be stored again.
            assert_eq!(blobs.put(b"a photo").unwrap(), first);
            assert_eq!(blobs.get(&first).as_deref(), Some(&b"a photo"[..]));
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn many_writers_of_the_same_content_do_not_collide() {
        let dir = std::env::temp_dir().join(format!("finales-blobs-{}", finales_core::crypto::uuid4()));
        let blobs = Blobs::open(Some(&dir));
        let content = vec![7u8; 300_000];
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| blobs.put(&content).unwrap());
            }
        });
        let digest = hex_encode(&sha256(&content));
        assert_eq!(blobs.get(&digest).map(|b| b.len()), Some(content.len()));
        let folder = dir.join("blobs").join(&digest[..2]);
        let names: Vec<String> = std::fs::read_dir(&folder)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, std::slice::from_ref(&digest), "no partial file is left");

        // What a crash left behind is removed on the next start.
        std::fs::write(folder.join(format!("{digest}.left.part")), b"half").unwrap();
        drop(blobs);
        let blobs = Blobs::open(Some(&dir));
        assert_eq!(std::fs::read_dir(&folder).unwrap().count(), 1);
        assert!(blobs.get(&digest).is_some());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn files_and_folders_are_for_this_account_alone() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let dir = std::env::temp_dir().join(format!("finales-blobs-{}", finales_core::crypto::uuid4()));
        let blobs = Blobs::open(Some(&dir));
        let digest = blobs.put(b"a photo").unwrap();
        let file = dir.join("blobs").join(&digest[..2]).join(&digest);
        assert_eq!(mode(&file), 0o600);
        for folder in [file.parent().unwrap(), &dir.join("blobs"), &dir] {
            assert_eq!(mode(folder), 0o700, "{}", folder.display());
        }
        let _ = std::fs::remove_dir_all(dir);
    }
}
