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
//!
//! Every open session counts against whoever began it: their number is
//! limited, and the room each takes (what was announced, or what has
//! arrived if that is more) is part of the user's quota. Sessions nobody
//! came back for are removed after a week, at start and then every hour.

use crate::store::{create_private_dir, private_file};
use finales_core::crypto::{hex_encode, Sha256};
use finales_core::{Json, Map};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime};

/// Sessions nobody finished are removed after this long.
pub const KEEP_UNFINISHED: Duration = Duration::from_secs(7 * 24 * 3600);
/// How often [`Uploads::sweep_if_due`] looks for them.
const SWEEP_EVERY: Duration = Duration::from_secs(3600);

struct Session {
    meta: Map,
    offset: u64,
    hasher: Sha256,
}

/// What an open session takes: whose it is and how many bytes.
struct Claim {
    owner: String,
    bytes: u64,
}

#[derive(Debug, PartialEq)]
pub enum UploadError {
    NotFound,
    /// The chunk does not start where the file ends; the file ends here.
    Offset(u64),
    /// Another request is writing to this upload.
    Busy,
    TooLarge(u64),
    /// Whoever begins it has this many uploads open already.
    TooMany(usize),
    /// There is no room left on the disk.
    Full,
    Io(String),
}

fn failed(what: &str, error: std::io::Error) -> UploadError {
    if error.kind() == std::io::ErrorKind::StorageFull {
        UploadError::Full
    } else {
        UploadError::Io(format!("{what}: {error}"))
    }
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
    /// Every session there is, in memory or only on disk yet.
    claims: Mutex<HashMap<String, Claim>>,
    swept: Mutex<Instant>,
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-')
}

fn owner_of(meta: &Map) -> String {
    meta.get("created_by").and_then(Json::as_str).unwrap_or_default().to_string()
}

fn announced(meta: &Map) -> u64 {
    meta.get("size").and_then(Json::as_i64).map_or(0, |size| size.max(0) as u64)
}

fn read_sidecar(path: &Path) -> Option<Map> {
    let text = std::fs::read_to_string(path).ok()?;
    Json::parse(&text).ok()?.as_object().cloned()
}

impl Uploads {
    pub fn open(dir: PathBuf, max_bytes: u64) -> Uploads {
        let uploads = Uploads {
            dir,
            max_bytes,
            open: Mutex::new(HashMap::new()),
            claims: Mutex::new(HashMap::new()),
            swept: Mutex::new(Instant::now()),
        };
        // Forget what nobody came back for.
        uploads.sweep(KEEP_UNFINISHED);
        // What was begun before a restart still counts for its owner.
        let mut claims = HashMap::new();
        for entry in std::fs::read_dir(&uploads.dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default();
            if path.extension().is_none_or(|e| e != "json") || !valid_id(id) {
                continue;
            }
            let (Some(meta), Ok(part)) = (read_sidecar(&path), std::fs::metadata(uploads.part(id))) else { continue };
            claims.insert(id.to_string(), Claim { owner: owner_of(&meta), bytes: announced(&meta).max(part.len()) });
        }
        *uploads.claims.lock().unwrap_or_else(|e| e.into_inner()) = claims;
        uploads
    }

    fn part(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.part"))
    }

    fn sidecar(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn release(&self, id: &str) {
        self.claims.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
    }

    /// How many uploads `owner` has open, and how many bytes they take:
    /// for each what was announced, or what has arrived if that is more.
    pub fn usage(&self, owner: &str) -> (usize, u64) {
        let claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
        claims.values().filter(|c| c.owner == owner).fold((0, 0), |(n, bytes), c| (n + 1, bytes + c.bytes))
    }

    /// Begins an upload described by `meta` (whatever the caller wants to
    /// know again when it is finished; `created_by` is who it counts for
    /// and `size` what it announces). With `most_open` above zero it is
    /// refused when its owner has that many uploads open already.
    pub fn begin(&self, id: &str, meta: Map, most_open: usize) -> Result<(), UploadError> {
        let owner = owner_of(&meta);
        {
            // Counted and entered in one step: requests in parallel cannot
            // each find room for one more.
            let mut claims = self.claims.lock().unwrap_or_else(|e| e.into_inner());
            if most_open > 0 && claims.values().filter(|c| c.owner == owner).count() >= most_open {
                return Err(UploadError::TooMany(most_open));
            }
            claims.insert(id.to_string(), Claim { owner, bytes: announced(&meta) });
        }
        let created = create_private_dir(&self.dir)
            .and_then(|()| {
                let mut sidecar = private_file().write(true).create(true).truncate(true).open(self.sidecar(id))?;
                sidecar.write_all(Json::Obj(meta.clone()).to_compact().as_bytes())
            })
            .and_then(|()| private_file().write(true).create(true).truncate(true).open(self.part(id)).map(|_| ()));
        if let Err(error) = created {
            let _ = std::fs::remove_file(self.sidecar(id));
            let _ = std::fs::remove_file(self.part(id));
            self.release(id);
            return Err(failed("cannot begin the upload", error));
        }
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
                let meta = read_sidecar(&self.sidecar(id)).ok_or(UploadError::NotFound)?;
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
                // Cut off a torn chunk, so that the offset stays true. A
                // full disk ends here too: nothing of the chunk is kept,
                // and the client can go on once there is room.
                let _ = std::fs::OpenOptions::new().write(true).open(&path).and_then(|f| f.set_len(session.offset));
                return Err(failed("cannot write the chunk", e));
            }
            session.hasher.update(bytes);
            session.offset += bytes.len() as u64;
            Ok(session.offset)
        })();
        if let Ok(length) = outcome {
            if let Some(claim) = self.claims.lock().unwrap_or_else(|e| e.into_inner()).get_mut(id) {
                claim.bytes = claim.bytes.max(length);
            }
        }
        self.give_back(id, session);
        outcome
    }

    /// Ends the upload and hands over the assembled file. The caller moves
    /// it away; the session is gone.
    pub fn finish(&self, id: &str) -> Result<Finished, UploadError> {
        let session = self.take(id)?;
        self.open.lock().unwrap_or_else(|e| e.into_inner()).remove(id);
        self.release(id);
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
        self.release(id);
        let _ = std::fs::remove_file(self.sidecar(id));
        let _ = std::fs::remove_file(self.part(id));
        Ok(())
    }

    /// Removes the sessions nothing was sent to for longer than `idle`,
    /// and any other file that old in the directory. Returns how many
    /// files were removed.
    pub fn sweep(&self, idle: Duration) -> usize {
        let age = |path: &Path| {
            std::fs::metadata(path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
        };
        let mut removed = 0;
        for entry in std::fs::read_dir(&self.dir).into_iter().flatten().flatten() {
            let path = entry.path();
            let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
            let of_session = valid_id(&id) && path.extension().is_some_and(|e| e == "part" || e == "json");
            if !of_session {
                if age(&path).is_some_and(|age| age > idle) && std::fs::remove_file(&path).is_ok() {
                    removed += 1;
                }
                continue;
            }
            // A session is as old as the last chunk it was sent: its
            // description alone dates from the beginning.
            let (part, sidecar) = (self.part(&id), self.sidecar(&id));
            let youngest = [age(&part), age(&sidecar)].into_iter().flatten().min();
            if youngest.is_none_or(|age| age <= idle) {
                continue;
            }
            // With the sessions locked: no request picks it up meanwhile.
            let mut open = self.open.lock().unwrap_or_else(|e| e.into_inner());
            if matches!(open.get(&id), Some(None)) {
                continue; // a request is working on it right now
            }
            open.remove(&id);
            self.release(&id);
            removed += [part, sidecar].iter().filter(|file| std::fs::remove_file(file).is_ok()).count();
        }
        removed
    }

    /// Runs [`Uploads::sweep`] if the last time is an hour ago. Called
    /// from the timer thread.
    pub fn sweep_if_due(&self) {
        self.sweep_after(SWEEP_EVERY);
    }

    fn sweep_after(&self, pause: Duration) {
        {
            let mut swept = self.swept.lock().unwrap_or_else(|e| e.into_inner());
            if swept.elapsed() < pause {
                return;
            }
            *swept = Instant::now();
        }
        self.sweep(KEEP_UNFINISHED);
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

    fn temp() -> PathBuf {
        std::env::temp_dir().join(format!("finales-uploads-{}", finales_core::crypto::uuid4()))
    }

    fn by(owner: &str, size: Option<i64>) -> Map {
        let mut meta = Map::new();
        meta.insert("created_by", Json::from(owner));
        if let Some(size) = size {
            meta.insert("size", Json::Int(size));
        }
        meta
    }

    #[test]
    fn chunks_are_assembled_in_order_and_survive_a_restart() {
        let dir = temp();
        let uploads = Uploads::open(dir.clone(), 20);
        let mut meta = Map::new();
        meta.insert("filename", Json::from("scan.h5"));
        uploads.begin("0a-1", meta, 0).unwrap();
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

        uploads.begin("0b", Map::new(), 0).unwrap();
        uploads.cancel("0b").unwrap();
        assert_eq!(uploads.append("0b", 0, b"x"), Err(UploadError::NotFound));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn open_uploads_count_for_whoever_began_them() {
        let dir = temp();
        let uploads = Uploads::open(dir.clone(), 1000);
        uploads.begin("01", by("lena", Some(100)), 2).unwrap();
        uploads.begin("02", by("lena", None), 2).unwrap();
        assert_eq!(uploads.begin("03", by("lena", Some(1)), 2), Err(UploadError::TooMany(2)));
        assert!(!dir.join("03.part").exists(), "nothing is left of what was refused");
        uploads.begin("04", by("ada", Some(7)), 2).unwrap();
        assert_eq!((uploads.usage("lena"), uploads.usage("ada"), uploads.usage("omar")), ((2, 100), (1, 7), (0, 0)));
        // What arrives beyond the announcement counts as it arrives.
        uploads.append("02", 0, &[0u8; 30]).unwrap();
        uploads.append("04", 0, &[0u8; 5]).unwrap();
        uploads.append("04", 5, &[0u8; 5]).unwrap();
        assert_eq!((uploads.usage("lena"), uploads.usage("ada")), ((2, 130), (1, 10)));

        // A restart forgets none of it.
        let uploads = Uploads::open(dir.clone(), 1000);
        assert_eq!((uploads.usage("lena"), uploads.usage("ada")), ((2, 130), (1, 10)));
        assert_eq!(uploads.begin("05", by("lena", None), 2), Err(UploadError::TooMany(2)));
        // Finishing and giving up make room.
        uploads.cancel("01").unwrap();
        uploads.finish("02").unwrap();
        assert_eq!(uploads.usage("lena"), (0, 0));
        uploads.begin("05", by("lena", None), 2).unwrap();
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn what_nobody_came_back_for_is_swept() {
        let dir = temp();
        let uploads = Uploads::open(dir.clone(), 1000);
        uploads.begin("01", by("lena", Some(100)), 0).unwrap();
        uploads.begin("02", by("lena", Some(100)), 0).unwrap();
        uploads.append("01", 0, b"abandoned").unwrap();
        std::fs::write(dir.join("stray.tmp"), b"x").unwrap();
        let long_ago = SystemTime::now() - Duration::from_secs(8 * 24 * 3600);
        let age = |name: &str| {
            std::fs::File::options().write(true).open(dir.join(name)).unwrap().set_modified(long_ago).unwrap()
        };
        // 01 was last written to eight days ago. 02 was begun then, but a
        // chunk arrived just now: its description is old, its data is not.
        for name in ["01.part", "01.json", "02.json", "stray.tmp"] {
            age(name);
        }
        assert_eq!(uploads.sweep(KEEP_UNFINISHED), 3);
        assert_eq!(uploads.status("01").err(), Some(UploadError::NotFound));
        assert_eq!(uploads.usage("lena"), (1, 100));
        assert_eq!(uploads.status("02").map(|(offset, _)| offset), Ok(0));
        assert!(dir.join("02.json").exists() && dir.join("02.part").exists() && !dir.join("stray.tmp").exists());
        // The timer asks often; the directory is read once an hour.
        age("02.part");
        uploads.sweep_if_due();
        assert!(dir.join("02.part").exists(), "not due yet");
        uploads.sweep_after(Duration::ZERO);
        assert!(!dir.join("02.part").exists() && !dir.join("02.json").exists());
        assert_eq!(uploads.usage("lena"), (0, 0));
        // And on the next start.
        uploads.begin("03", by("ada", None), 0).unwrap();
        age("03.part");
        age("03.json");
        let uploads = Uploads::open(dir.clone(), 1000);
        assert_eq!((uploads.usage("ada"), dir.join("03.part").exists()), ((0, 0), false));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn the_files_of_an_upload_are_for_this_account_alone() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: PathBuf| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let dir = temp();
        let uploads = Uploads::open(dir.clone(), 1000);
        uploads.begin("01", by("lena", None), 0).unwrap();
        uploads.append("01", 0, b"secret spectrum").unwrap();
        assert_eq!((mode(dir.clone()), mode(dir.join("01.part")), mode(dir.join("01.json"))), (0o700, 0o600, 0o600));
        let _ = std::fs::remove_dir_all(dir);
    }
}
