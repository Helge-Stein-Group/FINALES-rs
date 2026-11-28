//! Files that arrive in parts.
//!
//! A file of many gigabytes cannot travel as one request body: the body
//! would have to fit in memory, and a broken connection would mean
//! starting over. An upload is therefore a session: say what is coming,
//! send the bytes in chunks at increasing offsets, finish. The chunks are
//! appended to a file on disk; the server never holds more than one chunk
//! in memory. After a broken connection the client asks how far the
//! server got and goes on from there.
//!
//! The SHA-256 is computed as the chunks arrive. A session that was begun
//! before a restart is picked up again from its files (its hash is then
//! computed once from what is on disk).

use finales_core::crypto::{hex_encode, Sha256};
use finales_core::{Json, Map};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime};

/// Sessions nobody finished are removed after this long.
const KEEP_UNFINISHED: Duration = Duration::from_secs(7 * 24 * 3600);

struct Session {
    meta: Map,
    offset: u64,
    hasher: Sha256,
}

#[derive(Debug, PartialEq)]
pub enum UploadError {
    NotFound,
    /// The chunk does not start where the file ends; the file ends here.
    Offset(u64),
    /// Another request is writing to this upload.
    Busy,
    TooLarge(u64),
    Io(String),
}

/// A finished upload: the assembled file, yet to be moved into the store.
pub struct Finished {
    pub path: PathBuf,
    pub size: u64,
    pub sha256: String,
    pub meta: Map,
}

pub struct Uploads {
    dir: PathBuf,
    pub max_bytes: u64,
    /// `None` while a request works on the session.
    open: Mutex<HashMap<String, Option<Session>>>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

impl Uploads {
    pub fn open(dir: PathBuf, max_bytes: u64) -> Uploads {
        // Forget what nobody came back for.
        for entry in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let old = entry
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .is_some_and(|age| age > KEEP_UNFINISHED);
            if old {
                let _ = std::fs::remove_file(entry.path());
            }
        }
        Uploads { dir, max_bytes, open: Mutex::new(HashMap::new()) }
    }

    fn part(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.part"))
    }

    fn sidecar(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    /// Begins an upload described by `meta` (whatever the caller wants to
    /// know again when it is finished).
    pub fn begin(&self, id: &str, meta: Map) -> Result<(), UploadError> {
        let io = |e: std::io::Error| UploadError::Io(format!("cannot begin the upload: {e}"));
        std::fs::create_dir_all(&self.dir).map_err(io)?;
        std::fs::write(self.sidecar(id), Json::Obj(meta.clone()).to_compact()).map_err(io)?;
        std::fs::File::create(self.part(id)).map_err(io)?;
        let session = Session { meta, offset: 0, hasher: Sha256::new() };
        self.open.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), Some(session));
        Ok(())
    }

    /// Takes the session out for one request to work on.
    fn take(&self, id: &str) -> Result<Session, UploadError> {
        if !valid_id(id) {
            return Err(UploadError::NotFound);
        }
        let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
        match open.get_mut(id) {
            Some(slot) => slot.take().ok_or(UploadError::Busy),
            None => {
                // Begun before a restart: pick it up from its files.
                let meta = std::fs::read_to_string(self.sidecar(id))
                    .ok()
                    .and_then(|text| Json::parse(&text).ok())
                    .and_then(|json| json.as_object().cloned())
                    .ok_or(UploadError::NotFound)?;
                open.insert(id.to_string(), None);
                drop(open);
                let hashed = hash_file(&self.part(id));
                match hashed {
                    Ok((offset, hasher)) => Ok(Session { meta, offset, hasher }),
                    Err(e) => {
                        self.open.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
                        Err(UploadError::Io(format!("cannot read the upload: {e}")))
                    }
                }
            }
        }
    }

    fn give_back(&self, id: &str, session: Session) {
        self.open.lock().unwrap_or_else(|e| e.into_inner()).insert(id.to_string(), Some(session));
    }

    /// How many bytes have arrived, and what the upload was begun with.
    pub fn status(&self, id: &str) -> Result<(u64, Map), UploadError> {
        let session = self.take(id)?;
        let answer = (session.offset, session.meta.clone());
        self.give_back(id, session);
        Ok(answer)
    }

    /// Appends `bytes`, which must start at `offset`. Returns the new
    /// length. Sending a chunk again that has arrived already is not an
    /// error as long as the client then goes on from the returned length.
    pub fn append(&self, id: &str, offset: u64, bytes: &[u8]) -> Result<u64, UploadError> {
        let mut session = self.take(id)?;
        let outcome = (|| {
            if offset != session.offset {
                return Err(UploadError::Offset(session.offset));
            }
            if session.offset + bytes.len() as u64 > self.max_bytes {
                return Err(UploadError::TooLarge(self.max_bytes));
            }
            let path = self.part(id);
            let written = std::fs::OpenOptions::new().append(true).open(&path).and_then(|mut file| {
                file.write_all(bytes)?;
                file.sync_data()
            });
            if let Err(e) = written {
                // Cut off a torn chunk, so that the offset stays true.
                let _ = std::fs::OpenOptions::new().write(true).open(&path).and_then(|f| f.set_len(session.offset));
                return Err(UploadError::Io(format!("cannot write the chunk: {e}")));
            }
            session.hasher.update(bytes);
            session.offset += bytes.len() as u64;
            Ok(session.offset)
        })();
        self.give_back(id, session);
        outcome
    }

    /// Ends the upload and hands over the assembled file. The caller moves
    /// it away; the session is gone.
    pub fn finish(&self, id: &str) -> Result<Finished, UploadError> {
        let session = self.take(id)?;
        self.open.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        let _ = std::fs::remove_file(self.sidecar(id));
        Ok(Finished {
            path: self.part(id),
            size: session.offset,
            sha256: hex_encode(&session.hasher.finish()),
            meta: session.meta,
        })
    }

    /// Puts a session back that could not be finished after all (what was
    /// sent does not match what was announced), so that it can be looked
    /// at or cancelled.
    pub fn cancel(&self, id: &str) -> Result<(), UploadError> {
        self.take(id)?;
        self.open.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        let _ = std::fs::remove_file(self.sidecar(id));
        let _ = std::fs::remove_file(self.part(id));
        Ok(())
    }
}

fn hash_file(path: &Path) -> std::io::Result<(u64, Sha256)> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buffer = vec![0u8; 1 << 20];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            return Ok((total, hasher));
        }
        hasher.update(&buffer[..n]);
        total += n as u64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use finales_core::crypto::sha256;

    #[test]
    fn chunks_are_assembled_in_order_and_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("finales-uploads-{}", finales_core::crypto::uuid4()));
        let uploads = Uploads::open(dir.clone(), 20);
        let mut meta = Map::new();
        meta.insert("filename", Json::from("scan.h5"));
        uploads.begin("0a-1", meta).unwrap();
        assert_eq!(uploads.append("0a-1", 0, b"hello "), Ok(6));
        assert_eq!(uploads.append("0a-1", 0, b"hello "), Err(UploadError::Offset(6)), "not twice");
        assert_eq!(uploads.append("0a-1", 9, b"x"), Err(UploadError::Offset(6)), "no gaps");
        assert_eq!(uploads.append("../etc", 0, b"x"), Err(UploadError::NotFound));
        assert_eq!(uploads.append("ffff", 0, b"x"), Err(UploadError::NotFound));

        // The server restarts; the client asks where to go on.
        let uploads = Uploads::open(dir.clone(), 20);
        let (offset, meta) = uploads.status("0a-1").unwrap();
        assert_eq!((offset, meta.get("filename")), (6, Some(&Json::from("scan.h5"))));
        assert_eq!(uploads.append("0a-1", 6, b"world"), Ok(11));
        assert_eq!(uploads.append("0a-1", 11, b"0123456789"), Err(UploadError::TooLarge(20)));
        let done = uploads.finish("0a-1").unwrap();
        assert_eq!((done.size, done.sha256), (11, hex_encode(&sha256(b"hello world"))));
        assert_eq!(std::fs::read(&done.path).unwrap(), b"hello world");
        assert_eq!(uploads.status("0a-1").err(), Some(UploadError::NotFound), "it is finished");

        uploads.begin("0b", Map::new()).unwrap();
        uploads.cancel("0b").unwrap();
        assert_eq!(uploads.append("0b", 0, b"x"), Err(UploadError::NotFound));
        let _ = std::fs::remove_dir_all(dir);
    }
}
