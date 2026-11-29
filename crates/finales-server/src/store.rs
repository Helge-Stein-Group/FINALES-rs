//! The embedded store: typed tables in memory, a journal on disk.
//!
//! All data lives in memory as typed rows. Every committed change is
//! appended to `journal.jsonl` as one line and synced to disk before the
//! request that caused it is answered, so an acknowledged write survives a
//! crash. On start the store loads `snapshot.json` and replays the journal;
//! when the journal has grown large it is folded into a new snapshot.
//!
//! Changes made while handling a request are applied to memory at once and
//! tracked per table. [`Db::commit`] writes them out together;
//! [`Db::rollback`] undoes them. This gives each request all-or-nothing
//! behaviour without copying the database.
//!
//! This module takes the place SQLite has in FINALES2. It is deliberately
//! small: the server holds one lock around the store, which is plenty for
//! the request rates of a lab, and keeps the code free of dependencies.

use crate::entities::*;
use finales_bpmn::engine::{Instance, InstanceState, TokenState};
use finales_core::{obj, FromJson, Json, Map, Timestamp, ToJson};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub trait Entity: ToJson + FromJson + Clone {
    const TABLE: &'static str;
    fn key(&self) -> String;
}

#[derive(Debug)]
pub struct StoreError(pub String);

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StoreError {}

fn io_error(context: &str, path: &Path, e: io::Error) -> StoreError {
    StoreError(format!("{context} {}: {e}", path.display()))
}

// What the server keeps on disk (the journal with every password hash, the
// snapshot, the attachments) is for the account it runs as and nobody
// else. On Unix directories are created with mode 0700 and files with
// 0600, at creation and not by a change afterwards. On Windows there is
// nothing to do here: a new directory or file takes the access list of the
// folder it is made in, which is for the administrator to set.

/// Creates `dir`, and what is missing above it, for this account alone.
pub fn create_private_dir(dir: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(dir)
}

/// Options that create a file for this account alone.
pub fn private_file() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    options
}

/// Closes a data directory that others can get into. Whatever modes the
/// files inside have, nobody else reaches them then. Returns whether a
/// change was needed.
#[cfg(unix)]
pub fn close_to_others(dir: &Path) -> io::Result<bool> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(dir)?.permissions().mode();
    if mode & 0o077 == 0 {
        return Ok(false);
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    Ok(true)
}

#[cfg(not(unix))]
pub fn close_to_others(_dir: &Path) -> io::Result<bool> {
    Ok(false)
}

/// A table of rows keyed by string.
pub struct Table<T: Entity> {
    rows: BTreeMap<String, T>,
    /// For every key touched since the last commit: its value before.
    undo: BTreeMap<String, Option<T>>,
}

impl<T: Entity> Default for Table<T> {
    fn default() -> Self {
        Table { rows: BTreeMap::new(), undo: BTreeMap::new() }
    }
}

impl<T: Entity> Table<T> {
    pub fn get(&self, key: &str) -> Option<&T> {
        self.rows.get(key)
    }

    pub fn contains(&self, key: &str) -> bool {
        self.rows.contains_key(key)
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn iter(&self) -> impl DoubleEndedIterator<Item = &T> {
        self.rows.values()
    }

    /// Rows whose key starts with `prefix`, in key order.
    pub fn prefix(&self, prefix: &str) -> impl Iterator<Item = &T> + use<'_, T> {
        let prefix = prefix.to_string();
        self.rows.range(prefix.clone()..).take_while(move |(k, _)| k.starts_with(&prefix)).map(|(_, v)| v)
    }

    /// The last row whose key starts with `prefix`.
    pub fn last_with_prefix(&self, prefix: &str) -> Option<&T> {
        // '\u{10FFFF}' sorts after every character that can follow the prefix.
        let upper = format!("{prefix}\u{10FFFF}");
        self.rows.range(prefix.to_string()..upper).next_back().map(|(_, v)| v)
    }

    fn remember(&mut self, key: &str) {
        if !self.undo.contains_key(key) {
            self.undo.insert(key.to_string(), self.rows.get(key).cloned());
        }
    }

    /// Inserts or replaces a row.
    pub fn put(&mut self, row: T) {
        let key = row.key();
        self.remember(&key);
        self.rows.insert(key, row);
    }

    pub fn remove(&mut self, key: &str) -> Option<T> {
        self.remember(key);
        self.rows.remove(key)
    }

    /// Modifies a row in place. Returns false if there is no such row.
    pub fn update(&mut self, key: &str, change: impl FnOnce(&mut T)) -> bool {
        self.remember(key);
        match self.rows.get_mut(key) {
            Some(row) => {
                change(row);
                true
            }
            None => false,
        }
    }

    fn is_dirty(&self) -> bool {
        !self.undo.is_empty()
    }

    fn rollback(&mut self) {
        for (key, before) in std::mem::take(&mut self.undo) {
            match before {
                Some(row) => self.rows.insert(key, row),
                None => self.rows.remove(&key),
            };
        }
    }

    /// The pending changes as journal entries.
    fn changes(&self, out: &mut Vec<Json>) {
        for key in self.undo.keys() {
            let value = self.rows.get(key).map_or(Json::Null, ToJson::to_json);
            out.push(Json::Arr(vec![Json::from(T::TABLE), Json::Str(key.clone()), value]));
        }
    }

    /// Accepts the pending changes as the new committed state.
    fn forget(&mut self) {
        self.undo.clear();
    }

    fn apply(&mut self, key: &str, value: &Json) -> Result<(), StoreError> {
        if value.is_null() {
            self.rows.remove(key);
        } else {
            let row = T::from_json(value)
                .map_err(|e| StoreError(format!("stored row {}/{key} cannot be read: {e}", T::TABLE)))?;
            self.rows.insert(key.to_string(), row);
        }
        Ok(())
    }

    fn snapshot(&self) -> Json {
        Json::Obj(self.rows.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
    }
}

/// A due timer: (due time, instance, token, boundary event or "").
pub type TimerKey = (String, String, u64, String);

/// Declares the tables once and derives everything that must touch all of
/// them.
macro_rules! tables {
    ($( $field:ident : $ty:ty ),* $(,)?) => {
        #[derive(Default)]
        pub struct Tables {
            $( pub $field: Table<$ty>, )*
        }

        impl Tables {
            fn is_dirty(&self) -> bool {
                $( self.$field.is_dirty() )||*
            }

            fn rollback(&mut self) {
                $( self.$field.rollback(); )*
            }

            fn forget(&mut self) {
                $( self.$field.forget(); )*
            }

            fn changes(&self) -> (Vec<Json>, Vec<&'static str>) {
                let mut out = Vec::new();
                let mut topics = Vec::new();
                $(
                    let before = out.len();
                    self.$field.changes(&mut out);
                    if out.len() > before {
                        topics.push(<$ty as Entity>::TABLE);
                    }
                )*
                (out, topics)
            }

            fn apply(&mut self, table: &str, key: &str, value: &Json) -> Result<(), StoreError> {
                match table {
                    $( <$ty as Entity>::TABLE => self.$field.apply(key, value), )*
                    // A table written by a newer version: keep going.
                    _ => Ok(()),
                }
            }

            fn snapshot(&self) -> Map {
                let mut out = Map::new();
                $( out.insert(<$ty as Entity>::TABLE, self.$field.snapshot()); )*
                out
            }
        }
    };
}

tables! {
    users: User,
    tenants: Tenant,
    capabilities: Capability,
    requests: Request,
    results: ResultRecord,
    forms: Form,
    models: ModelDraft,
    definitions: Definition,
    instances: Instance,
    tasks: UserTask,
    incidents: Incident,
    audit: AuditRecord,
    meta: MetaEntry,
    attachments: Attachment,
    notes: Note,
    replays: Replay,
    offers: Offer,
}

struct Journal {
    dir: PathBuf,
    file: File,
    /// Held for the lifetime of the store; its OS lock keeps a second
    /// process from opening the same directory.
    _lock: File,
    entries: usize,
    /// Length of the journal up to the last complete commit.
    good_length: u64,
    fsync: bool,
}

const SNAPSHOT: &str = "snapshot.json";
const JOURNAL: &str = "journal.jsonl";
/// Fold the journal into a snapshot once it holds this many commits.
const COMPACT_AFTER: usize = 20_000;

pub struct Db {
    tables: Tables,
    journal: Option<Journal>,
    commit_number: u64,
    /// The commit under way need not wait for the disk.
    relaxed: bool,
    /// Commits were written without waiting for the disk.
    unsynced: bool,
    /// Due times of waiting tokens, maintained by [`Db::save_instance`].
    pub timers: BTreeSet<TimerKey>,
    /// Parsed process models by definition key; a cache, never stored.
    pub parsed: BTreeMap<String, std::sync::Arc<finales_bpmn::ProcessModel>>,
}

impl std::ops::Deref for Db {
    type Target = Tables;
    fn deref(&self) -> &Tables {
        &self.tables
    }
}

impl std::ops::DerefMut for Db {
    fn deref_mut(&mut self) -> &mut Tables {
        &mut self.tables
    }
}

impl Db {
    /// A store that lives only in memory, for tests and trials.
    pub fn in_memory() -> Db {
        Db {
            tables: Tables::default(),
            journal: None,
            commit_number: 0,
            relaxed: false,
            unsynced: false,
            timers: BTreeSet::new(),
            parsed: BTreeMap::new(),
        }
    }

    /// Opens (or creates) the store in `dir`.
    pub fn open(dir: &Path, fsync: bool) -> Result<Db, StoreError> {
        create_private_dir(dir).map_err(|e| io_error("cannot create", dir, e))?;
        match close_to_others(dir) {
            Ok(true) => eprintln!(
                "finales: the data directory {} was open to other users; it is now for this account alone (mode 0700)",
                dir.display()
            ),
            Ok(false) => {}
            Err(e) => eprintln!(
                "finales: the data directory {} is open to other users and cannot be closed: {e}",
                dir.display()
            ),
        }
        let lock_path = dir.join("LOCK");
        let lock = private_file()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&lock_path)
            .map_err(|e| io_error("cannot open", &lock_path, e))?;
        if lock.try_lock().is_err() {
            return Err(StoreError(format!(
                "the data directory {} is in use by another finales process",
                dir.display()
            )));
        }

        let mut tables = Tables::default();
        let mut commit_number = 0;
        let snapshot_path = dir.join(SNAPSHOT);
        if snapshot_path.exists() {
            let text = fs::read_to_string(&snapshot_path).map_err(|e| io_error("cannot read", &snapshot_path, e))?;
            let snapshot =
                Json::parse(&text).map_err(|e| StoreError(format!("{} is damaged: {e}", snapshot_path.display())))?;
            commit_number = snapshot["commit"].as_i64().unwrap_or(0) as u64;
            for (table, rows) in snapshot["tables"].as_object().into_iter().flat_map(Map::iter) {
                for (key, value) in rows.as_object().into_iter().flat_map(Map::iter) {
                    tables.apply(table, key, value)?;
                }
            }
        }

        let journal_path = dir.join(JOURNAL);
        let mut entries = 0;
        if journal_path.exists() {
            let bytes = fs::read(&journal_path).map_err(|e| io_error("cannot read", &journal_path, e))?;
            let mut good = 0;
            for line in bytes.split_inclusive(|b| *b == b'\n') {
                // A final line without a newline, or one that does not
                // parse, is a write the crash interrupted: it was never
                // acknowledged, so it is dropped.
                let Some(body) = line.strip_suffix(b"\n") else { break };
                let Ok(entry) = Json::parse_bytes(body) else { break };
                good += line.len();
                let number = entry["n"].as_i64().unwrap_or(0) as u64;
                if number <= commit_number {
                    continue; // already contained in the snapshot
                }
                for write in entry["w"].as_array().into_iter().flatten() {
                    if let (Some(table), Some(key)) = (write[0].as_str(), write[1].as_str()) {
                        tables.apply(table, key, &write[2])?;
                    }
                }
                commit_number = number;
                entries += 1;
            }
            if good < bytes.len() {
                let file = OpenOptions::new()
                    .write(true)
                    .open(&journal_path)
                    .map_err(|e| io_error("cannot open", &journal_path, e))?;
                file.set_len(good as u64).map_err(|e| io_error("cannot repair", &journal_path, e))?;
            }
        }
        let file = private_file()
            .create(true)
            .append(true)
            .open(&journal_path)
            .map_err(|e| io_error("cannot open", &journal_path, e))?;
        let good_length = file.metadata().map_err(|e| io_error("cannot inspect", &journal_path, e))?.len();

        let mut db = Db {
            tables,
            journal: Some(Journal { dir: dir.to_path_buf(), file, _lock: lock, entries, good_length, fsync }),
            commit_number,
            relaxed: false,
            unsynced: false,
            timers: BTreeSet::new(),
            parsed: BTreeMap::new(),
        };
        db.rebuild_indexes();
        if entries >= COMPACT_AFTER {
            db.compact()?;
        }
        Ok(db)
    }

    pub fn data_dir(&self) -> Option<&Path> {
        self.journal.as_ref().map(|j| j.dir.as_path())
    }

    pub fn is_dirty(&self) -> bool {
        self.tables.is_dirty()
    }

    /// Makes the pending changes durable. Returns the names of the tables
    /// that changed. If writing fails, the changes stay pending and the
    /// caller should [`rollback`](Db::rollback).
    pub fn commit(&mut self) -> Result<Vec<&'static str>, StoreError> {
        let (writes, topics) = self.tables.changes();
        if writes.is_empty() {
            self.tables.forget();
            return Ok(topics);
        }
        let number = self.commit_number + 1;
        let mut compact = false;
        if let Some(journal) = &mut self.journal {
            let entry = obj! { "n" => number, "t" => Timestamp::now().to_rfc3339(), "w" => Json::Arr(writes) };
            let mut line = entry.to_compact();
            line.push('\n');
            let path = journal.dir.join(JOURNAL);
            let relaxed = std::mem::take(&mut self.relaxed);
            let written = journal.file.write_all(line.as_bytes()).and_then(|()| {
                if journal.fsync && !relaxed {
                    self.unsynced = false;
                    journal.file.sync_data()
                } else {
                    self.unsynced |= journal.fsync;
                    Ok(())
                }
            });
            if let Err(e) = written {
                // Cut off whatever part of the line made it to disk, so
                // that later commits do not land behind a torn entry.
                let _ = journal.file.set_len(journal.good_length);
                return Err(io_error("cannot write", &path, e));
            }
            journal.good_length += line.len() as u64;
            journal.entries += 1;
            compact = journal.entries >= COMPACT_AFTER;
        }
        self.commit_number = number;
        self.tables.forget();
        if compact {
            self.compact()?;
        }
        Ok(topics)
    }

    /// Lets the commit under way return once it is written, without
    /// waiting for the disk to confirm. [`Db::sync`] catches up. For what
    /// must be fast: a crash in between can lose the last moments.
    pub fn defer_sync(&mut self) {
        self.relaxed = true;
    }

    /// Makes commits durable that did not wait for the disk.
    pub fn sync(&mut self) {
        if let (true, Some(journal)) = (std::mem::take(&mut self.unsynced), &mut self.journal) {
            if let Err(e) = journal.file.sync_data() {
                eprintln!("finales: cannot sync the journal: {e}");
            }
        }
    }

    /// Undoes every change since the last commit.
    pub fn rollback(&mut self) {
        self.relaxed = false;
        if self.tables.is_dirty() {
            self.tables.rollback();
            self.rebuild_indexes();
        }
    }

    /// Writes a snapshot of the whole store and starts a fresh journal.
    pub fn compact(&mut self) -> Result<(), StoreError> {
        let Some(journal) = &mut self.journal else { return Ok(()) };
        let snapshot = obj! { "commit" => self.commit_number, "tables" => Json::Obj(self.tables.snapshot()) };
        let tmp = journal.dir.join("snapshot.tmp");
        let target = journal.dir.join(SNAPSHOT);
        // Removed first: a file left by a crash keeps the mode it has.
        let _ = fs::remove_file(&tmp);
        let mut file =
            private_file().write(true).create_new(true).open(&tmp).map_err(|e| io_error("cannot create", &tmp, e))?;
        file.write_all(snapshot.to_compact().as_bytes()).map_err(|e| io_error("cannot write", &tmp, e))?;
        file.sync_all().map_err(|e| io_error("cannot sync", &tmp, e))?;
        fs::rename(&tmp, &target).map_err(|e| io_error("cannot replace", &target, e))?;
        // From here on the snapshot covers every journal entry, so a crash
        // before the truncation below is harmless: replay skips them.
        let path = journal.dir.join(JOURNAL);
        journal.file = private_file()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .map_err(|e| io_error("cannot reset", &path, e))?;
        journal.entries = 0;
        journal.good_length = 0;
        Ok(())
    }

    /// The whole store as one JSON document, without the user table (the
    /// FINALES2 database dump does not contain users either).
    pub fn dump(&self) -> Json {
        let mut tables = self.tables.snapshot();
        tables.remove(User::TABLE);
        obj! { "format" => "finales-rs/1", "commit" => self.commit_number, "tables" => Json::Obj(tables) }
    }

    fn rebuild_indexes(&mut self) {
        self.timers.clear();
        let keys: Vec<TimerKey> = self.tables.instances.iter().flat_map(timer_keys).collect();
        self.timers.extend(keys);
    }

    /// Stores an instance and keeps the timer index in step with it.
    pub fn save_instance(&mut self, instance: Instance) {
        if let Some(previous) = self.tables.instances.get(&instance.key) {
            for key in timer_keys(previous) {
                self.timers.remove(&key);
            }
        }
        self.timers.extend(timer_keys(&instance));
        self.tables.instances.put(instance);
    }

    /// Timers that are due at `now`, oldest first.
    pub fn due_timers(&self, now: &str) -> Vec<TimerKey> {
        self.timers.iter().take_while(|(due, ..)| due.as_str() <= now).cloned().collect()
    }

    pub fn meta_value(&self, key: &str) -> Option<&Json> {
        self.tables.meta.get(key).map(|m| &m.value)
    }

    pub fn set_meta(&mut self, key: &str, value: Json) {
        self.tables.meta.put(MetaEntry { key: key.to_string(), value });
    }
}

fn timer_keys(instance: &Instance) -> Vec<TimerKey> {
    let mut keys = Vec::new();
    if instance.state != InstanceState::Active {
        return keys;
    }
    for token in &instance.tokens {
        if let TokenState::Timer { due } = &token.state {
            keys.push((due.clone(), instance.key.clone(), token.id, String::new()));
        }
        for boundary in &token.boundaries {
            keys.push((boundary.due.clone(), instance.key.clone(), token.id, boundary.node.clone()));
        }
    }
    keys
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(name: &str) -> User {
        User {
            username: name.into(),
            uuid: format!("uuid-{name}"),
            password_hash: "x".into(),
            usergroups: vec![],
            active: true,
            created_at: "t".into(),
            updated_at: "t".into(),
            tokens_valid_from: 0,
            token_generation: 0,
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("finales-store-{tag}-{}", finales_core::crypto::uuid4()));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn commit_and_rollback() {
        let mut db = Db::in_memory();
        db.users.put(user("ada"));
        assert_eq!(db.commit().unwrap(), ["users"]);
        assert!(db.commit().unwrap().is_empty());

        db.users.put(user("bob"));
        db.users.update("ada", |u| u.active = false);
        db.users.remove("ada");
        db.set_meta("k", Json::Int(1));
        assert!(db.is_dirty());
        db.rollback();
        assert!(!db.is_dirty());
        assert!(db.users.get("ada").is_some_and(|u| u.active));
        assert!(db.users.get("bob").is_none());
        assert!(db.meta_value("k").is_none());
    }

    #[test]
    fn data_survives_a_restart_and_compaction() {
        let dir = temp_dir("restart");
        {
            let mut db = Db::open(&dir, true).unwrap();
            db.users.put(user("ada"));
            db.commit().unwrap();
            db.users.put(user("bob"));
            db.users.update("ada", |u| u.usergroups.push("admin".into()));
            db.commit().unwrap();
            db.users.put(user("never-committed"));
        }
        {
            let mut db = Db::open(&dir, true).unwrap();
            assert_eq!(db.users.len(), 2);
            assert!(db.users.get("ada").unwrap().is_admin());
            db.compact().unwrap();
            db.users.remove("bob");
            db.commit().unwrap();
        }
        let db = Db::open(&dir, true).unwrap();
        assert_eq!(db.users.iter().map(|u| u.username.as_str()).collect::<Vec<_>>(), ["ada"]);
        assert!(dir.join(SNAPSHOT).exists());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn the_store_is_for_its_account_alone() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |path: &Path| fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let dir = std::env::temp_dir().join(format!("finales-store-private-{}", finales_core::crypto::uuid4()));
        {
            let mut db = Db::open(&dir.join("nested"), false).unwrap();
            db.users.put(user("ada"));
            db.commit().unwrap();
            db.compact().unwrap();
        }
        assert_eq!((mode(&dir), mode(&dir.join("nested"))), (0o700, 0o700));
        for file in ["LOCK", JOURNAL, SNAPSHOT] {
            assert_eq!(mode(&dir.join("nested").join(file)), 0o600, "{file}");
        }

        // A directory from before, open to everybody, is closed on start.
        let old = dir.join("old");
        fs::create_dir(&old).unwrap();
        fs::set_permissions(&old, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(close_to_others(&old).unwrap());
        assert!(!close_to_others(&old).unwrap(), "once");
        fs::set_permissions(&old, fs::Permissions::from_mode(0o750)).unwrap();
        drop(Db::open(&old, false).unwrap());
        assert_eq!(mode(&old), 0o700);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_torn_final_write_is_discarded() {
        let dir = temp_dir("torn");
        {
            let mut db = Db::open(&dir, true).unwrap();
            db.users.put(user("ada"));
            db.commit().unwrap();
        }
        // Simulate a crash in the middle of the next write.
        let mut journal = OpenOptions::new().append(true).open(dir.join(JOURNAL)).unwrap();
        journal.write_all(br#"{"n":2,"t":"x","w":[["users","bob",{"userna"#).unwrap();
        drop(journal);
        {
            let mut db = Db::open(&dir, true).unwrap();
            assert_eq!(db.users.len(), 1);
            db.users.put(user("cy"));
            db.commit().unwrap();
        }
        let db = Db::open(&dir, true).unwrap();
        assert_eq!(db.users.len(), 2, "the journal stayed usable after the repair");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_second_process_cannot_open_the_same_directory() {
        let dir = temp_dir("lock");
        let first = Db::open(&dir, false).unwrap();
        let second = Db::open(&dir, false);
        assert!(second.is_err_and(|e| e.0.contains("in use by another")));
        drop(first);
        assert!(Db::open(&dir, false).is_ok());
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prefix_scans() {
        let mut db = Db::in_memory();
        for (instance, seq) in [("a", 1), ("a", 2), ("ab", 1), ("b", 1)] {
            db.audit.put(AuditRecord {
                id: format!("{instance}:{seq:012}"),
                instance: instance.into(),
                seq,
                at: "t".into(),
                kind: "k".into(),
                element: None,
                token: None,
                detail: Json::Null,
            });
        }
        assert_eq!(db.audit.prefix("a:").count(), 2);
        assert_eq!(db.audit.last_with_prefix("a:").map(|r| r.seq), Some(2));
        assert_eq!(db.audit.last_with_prefix("c:").map(|r| r.seq), None);
        assert!(db.dump()["tables"].get("users").is_none());
    }
}
