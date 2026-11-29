//! The running server: configuration, shared state, transactions.

use crate::auth::Auth;
use crate::broker::ResultValidation;
use crate::entities::User;
use crate::error::ApiError;
use crate::http;
use crate::process::{self, Settings};
use crate::store::Db;
use finales_core::crypto::{self, hex_encode, uuid4};
use finales_core::Timestamp;
use std::collections::{HashMap, VecDeque};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

#[derive(Clone, Debug)]
pub struct Config {
    /// Where the store lives; `None` keeps everything in memory.
    pub data_dir: Option<PathBuf>,
    pub result_validation: ResultValidation,
    pub password_iterations: u32,
    /// Lifetime of a sign-in token. FINALES2 uses 1440.
    pub token_minutes: i64,
    /// Sync every commit to disk before answering.
    pub fsync: bool,
    /// Serve the web UI from this directory instead of the built-in copy.
    pub ui_dir: Option<PathBuf>,
    /// The key for `/database_dump/<key>`; the endpoint is closed without
    /// one. Read from `KEY_DATABASE_DUMP_ENDPOINT_ACCESS`, as in FINALES2.
    pub dump_key: Option<String>,
    pub access_log: bool,
    /// The largest file an upload in parts may grow to.
    pub max_file_bytes: u64,
    // ---- storage, export and long-poll limits
    /// How much one user may keep: the attachments they added plus the
    /// uploads they have open. 0 is no limit. Administrators are exempt.
    pub user_quota_bytes: u64,
    /// How many uploads in parts one user may have open at a time.
    /// 0 is no limit.
    pub max_open_uploads_per_user: usize,
    /// Attachments above this size are left out of a NOMAD export (and
    /// listed there as left out).
    pub export_max_file_bytes: u64,
    /// A NOMAD export takes attachments until it holds this much.
    pub export_max_total_bytes: u64,
    /// How many requests of one user may wait in `GET /api/v1/changes` at
    /// a time; further ones are answered without waiting.
    pub max_long_polls_per_user: usize,
    /// The same for all users together. Keep it below the number of
    /// connections the server takes.
    pub max_long_polls: usize,
    // ---- end of storage, export and long-poll limits
    /// The server sits behind a reverse proxy that sets `X-Forwarded-For`;
    /// sign-in failures are then counted per address named there instead
    /// of per connecting address (which would be the proxy for everyone).
    pub trusted_proxy: bool,
}

impl Default for Config {
    fn default() -> Self {
        Config {
            data_dir: None,
            result_validation: ResultValidation::Strict,
            password_iterations: crypto::DEFAULT_PASSWORD_ITERATIONS,
            token_minutes: 1440,
            fsync: true,
            ui_dir: None,
            dump_key: None,
            access_log: false,
            max_file_bytes: 16 * 1024 * 1024 * 1024,
            // ---- storage, export and long-poll limits
            user_quota_bytes: 50 * 1024 * 1024 * 1024,
            max_open_uploads_per_user: 8,
            export_max_file_bytes: 256 * 1024 * 1024,
            export_max_total_bytes: 1024 * 1024 * 1024,
            max_long_polls_per_user: 6,
            max_long_polls: 256,
            // ---- end of storage, export and long-poll limits
            trusted_proxy: false,
        }
    }
}

/// A sequence number and the tables that changed with it.
type Change = (u64, Vec<&'static str>);

/// Tells long-polling clients that something changed.
#[derive(Default)]
pub struct Changes {
    /// The latest sequence number and the recent changes leading up to it.
    state: Mutex<(u64, VecDeque<Change>)>,
    signal: Condvar,
}

impl Changes {
    fn publish(&self, topics: Vec<&'static str>) {
        if topics.is_empty() {
            return;
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.0 += 1;
        let sequence = state.0;
        state.1.push_back((sequence, topics));
        if state.1.len() > 256 {
            state.1.pop_front();
        }
        self.signal.notify_all();
    }

    /// Waits until something changed after `since`, or for `timeout`.
    /// Returns the current sequence number and the tables that changed;
    /// `None` for the tables means "too long ago to say, reload".
    pub fn wait(&self, since: u64, timeout: Duration) -> (u64, Option<Vec<&'static str>>) {
        self.wait_for(since, timeout, &[])
    }

    /// As [`Changes::wait`], but only a change to one of the tables in
    /// `wanted` ends the wait (any change, if `wanted` is empty). This is
    /// what lets a tenant sleep until there is a request for it instead
    /// of asking every second.
    pub fn wait_for(&self, since: u64, timeout: Duration, wanted: &[String]) -> (u64, Option<Vec<&'static str>>) {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let quiet = |state: &mut (u64, VecDeque<Change>)| {
            if state.0 <= since {
                return true;
            }
            // What is too long ago to tell apart counts as a change.
            let known_from = state.1.front().map_or(state.0 + 1, |(sequence, _)| *sequence);
            !wanted.is_empty()
                && since + 1 >= known_from
                && !state
                    .1
                    .iter()
                    .any(|(sequence, topics)| *sequence > since && topics.iter().any(|t| wanted.iter().any(|w| w == t)))
        };
        let (state, _) = self.signal.wait_timeout_while(guard, timeout, quiet).unwrap_or_else(|e| e.into_inner());
        let current = state.0;
        if since > current {
            // The server restarted since the client last asked.
            return (current, None);
        }
        let oldest_known = state.1.front().map_or(current + 1, |(sequence, _)| *sequence);
        if since + 1 < oldest_known && since < current {
            return (current, None);
        }
        let mut topics: Vec<&'static str> = Vec::new();
        for (_, changed) in state.1.iter().filter(|(sequence, _)| *sequence > since) {
            for topic in changed {
                if !topics.contains(topic) {
                    topics.push(topic);
                }
            }
        }
        (current, Some(topics))
    }
}

/// Counts the requests that wait in `GET /api/v1/changes`. Each holds a
/// thread and a connection, so there is a limit per user and one for all.
#[derive(Default)]
pub struct LongPolls {
    /// All that wait, and how many of them for each user.
    waiting: Mutex<(usize, HashMap<String, usize>)>,
}

/// One waiting request; dropping it gives the place back.
pub struct LongPoll<'a> {
    polls: &'a LongPolls,
    user: String,
}

impl LongPolls {
    /// A place to wait for `user`, unless `per_user` of theirs or `total`
    /// of anybody's are taken.
    pub fn enter(&self, user: &str, per_user: usize, total: usize) -> Option<LongPoll<'_>> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        if waiting.0 >= total || waiting.1.get(user).is_some_and(|n| *n >= per_user) || per_user == 0 {
            return None;
        }
        waiting.0 += 1;
        *waiting.1.entry(user.to_string()).or_default() += 1;
        Some(LongPoll { polls: self, user: user.to_string() })
    }

    /// How many requests wait: all, and those of `user`.
    pub fn waiting(&self, user: &str) -> (usize, usize) {
        let waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        (waiting.0, waiting.1.get(user).copied().unwrap_or(0))
    }
}

impl Drop for LongPoll<'_> {
    fn drop(&mut self) {
        let mut waiting = self.polls.waiting.lock().unwrap_or_else(|e| e.into_inner());
        waiting.0 = waiting.0.saturating_sub(1);
        if let Some(count) = waiting.1.get_mut(&self.user) {
            *count -= 1;
            if *count == 0 {
                waiting.1.remove(&self.user);
            }
        }
    }
}

pub struct App {
    pub config: Config,
    /// The bytes of attachments.
    pub blobs: crate::blobs::Blobs,
    /// Files that are arriving in parts.
    pub uploads: crate::uploads::Uploads,
    db: Mutex<Db>,
    pub auth: Auth,
    pub changes: Changes,
    pub long_polls: LongPolls,
    pub started: Timestamp,
}

impl App {
    pub fn open(config: Config) -> Result<Arc<App>, String> {
        let (db, secret) = match &config.data_dir {
            Some(dir) => {
                let db = Db::open(dir, config.fsync).map_err(|e| e.to_string())?;
                let secret = load_or_create_secret(&dir.join("secret.key"))?;
                (db, secret)
            }
            None => (Db::in_memory(), crypto::random_bytes(32)),
        };
        let auth = Auth::new(secret, config.token_minutes, config.password_iterations);
        let blobs = crate::blobs::Blobs::open(config.data_dir.as_deref());
        let uploads = crate::uploads::Uploads::open(blobs.uploads_dir(), config.max_file_bytes);
        Ok(Arc::new(App {
            config,
            blobs,
            uploads,
            db: Mutex::new(db),
            auth,
            changes: Changes::default(),
            long_polls: LongPolls::default(),
            started: Timestamp::now(),
        }))
    }

    pub fn settings(&self) -> Settings {
        Settings { now: Timestamp::now(), validation: self.config.result_validation }
    }

    pub fn lock(&self) -> MutexGuard<'_, Db> {
        self.db.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Runs `action` against the store as one unit: on success its changes
    /// are committed and announced, on error (or panic) they are undone.
    pub fn transact<T>(&self, action: impl FnOnce(&mut Db) -> Result<T, ApiError>) -> Result<T, ApiError> {
        let mut db = self.lock();
        let outcome = catch_unwind(AssertUnwindSafe(|| action(&mut db)));
        let value = match outcome {
            Ok(Ok(value)) => value,
            Ok(Err(error)) => {
                db.rollback();
                return Err(error);
            }
            Err(_) => {
                db.rollback();
                return Err(ApiError::internal("the server failed to handle this request"));
            }
        };
        match db.commit() {
            Ok(topics) => {
                drop(db);
                self.changes.publish(topics);
                Ok(value)
            }
            Err(error) => {
                db.rollback();
                eprintln!("finales: {error}");
                Err(error.into())
            }
        }
    }

    /// Fires due timers. Called periodically by the timer thread.
    pub fn tick(&self) -> usize {
        let settings = self.settings();
        // What was written without waiting for the disk is confirmed here,
        // at most one tick later.
        self.lock().sync();
        // Uploads nobody came back for; looks at the disk once an hour.
        self.uploads.sweep_if_due();
        self.transact(|db| Ok(process::fire_due_timers(db, settings) + process::close_bidding(db, settings)))
            .unwrap_or(0)
    }

    /// Starts the background thread that fires process timers.
    pub fn spawn_timer_thread(self: &Arc<Self>) {
        let app = Arc::clone(self);
        let _ = std::thread::Builder::new().name("finales-timers".into()).spawn(move || loop {
            std::thread::sleep(Duration::from_millis(500));
            app.tick();
        });
    }

    /// Creates a user. The password is hashed before the store is locked.
    pub fn create_user(&self, username: &str, password: &str, usergroups: Vec<String>) -> Result<User, ApiError> {
        let username = username.trim();
        let valid = !username.is_empty()
            && username.len() <= 64
            && username.chars().all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '@'));
        if !valid {
            return Err(ApiError::invalid(
                &["body", "username"],
                "use 1 to 64 letters, digits, dots, dashes, underscores or @",
            ));
        }
        let admin = usergroups.iter().any(|g| g == "admin");
        check_password(username, password, admin).map_err(|m| ApiError::invalid(&["body", "password"], m))?;
        let password_hash = self.auth.hash_password(password);
        let now = Timestamp::now().to_rfc3339();
        self.transact(|db| {
            if db.users.contains(username) {
                // FINALES2's wording.
                return Err(ApiError::bad_request(
                    "This username cannot be added to the database. Please choose a different one and try again.",
                ));
            }
            let user = User {
                username: username.to_string(),
                uuid: uuid4(),
                password_hash,
                usergroups,
                active: true,
                created_at: now.clone(),
                updated_at: now,
                tokens_valid_from: 0,
                token_generation: 0,
            };
            db.users.put(user.clone());
            Ok(user)
        })
    }
}

/// The key that signs tokens: read from `path`, or made up and written
/// there on the first start. The file is created readable by its owner
/// only; one found readable by others is tightened. A file that cannot be
/// read or is too short stops the start instead of being replaced: a new
/// key would silently sign everyone out and may hide a damaged disk.
pub fn load_or_create_secret(path: &Path) -> Result<Vec<u8>, String> {
    use std::io::{ErrorKind, Write};
    let from_file = |text: String| -> Result<Vec<u8>, String> {
        let key = text.trim();
        if key.len() < 32 {
            return Err(format!(
                "{} holds fewer than 32 characters; write a long random line into it, or delete it to have a new key made (which signs everyone out)",
                path.display()
            ));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(metadata) = std::fs::metadata(path) {
                if metadata.permissions().mode() & 0o077 != 0 {
                    match std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)) {
                        Ok(()) => eprintln!(
                            "finales: warning: {} was readable by other accounts and is now restricted to its owner; replace it if others may have read it.",
                            path.display()
                        ),
                        Err(e) => eprintln!(
                            "finales: warning: {} is readable by other accounts and cannot be restricted: {e}",
                            path.display()
                        ),
                    }
                }
            }
        }
        Ok(key.as_bytes().to_vec())
    };
    match std::fs::read_to_string(path) {
        Ok(text) => return from_file(text),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(format!("cannot read {}: {e}", path.display())),
    }
    let secret = hex_encode(&crypto::random_bytes(32));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    match options.open(path) {
        Ok(mut file) => {
            file.write_all(secret.as_bytes())
                .and_then(|()| file.sync_all())
                .map_err(|e| format!("cannot write {}: {e}", path.display()))?;
            Ok(secret.into_bytes())
        }
        // Another process made it in the meantime: use that one.
        Err(e) if e.kind() == ErrorKind::AlreadyExists => {
            from_file(std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?)
        }
        Err(e) => Err(format!("cannot create {}: {e}", path.display())),
    }
}

/// Passwords that anyone guessing tries first. Compared in lower case;
/// only those long enough to pass the length rule are listed.
#[rustfmt::skip]
const COMMON_PASSWORDS: &[&str] = &[
    "password", "password1", "password2", "password01", "password12", "password123", "password1234", "password!",
    "password1!", "passw0rd", "p@ssw0rd", "p@ssword", "pa55word", "pa55w0rd", "p4ssw0rd", "p4ssword", "passpass",
    "passwort", "passwort1", "passwort123", "mypassword", "mypassword1", "defaultpassword", "12345678", "123456789",
    "1234567890", "12345678910", "0123456789", "987654321", "9876543210", "11111111", "00000000", "88888888",
    "12341234", "123123123", "1234567a", "123456789a", "aa123456", "1234qwer", "12345qwert", "1q2w3e4r",
    "1q2w3e4r5t", "q1w2e3r4", "q1w2e3r4t5", "1qaz2wsx", "1qaz2wsx3edc", "zaq12wsx", "zaq1zaq1", "qwertyui",
    "qwertyuiop", "qwerty123", "qwerty1234", "qwerty12345", "qwer1234", "qwertz123", "qwertzuiop", "asdfghjk",
    "asdfghjkl", "asdf1234", "asdfasdf", "zxcvbnm1", "zxcvbnm123", "abcd1234", "abc12345", "abcdefgh", "abcdefghij",
    "abcdefg1", "a1b2c3d4", "iloveyou", "iloveyou1", "iloveyou123", "sunshine", "sunshine1", "princess",
    "princess1", "football", "football1", "baseball", "baseball1", "basketball", "superman", "superman1",
    "batman123", "trustno1", "welcome1", "welcome123", "welcome1234", "letmein1", "letmein123", "letmeinnow",
    "changeme", "changeme1", "changeme123", "changeit", "admin123", "admin1234", "admin12345", "administrator",
    "adminadmin", "root1234", "rootroot", "toor1234", "testtest", "test1234", "test12345", "testing123",
    "default1", "secret123", "secret1234", "temp1234", "temppass", "guest123", "guest1234", "user1234", "userpass",
    "monkey123", "dragon123", "master123", "michael1", "jennifer", "computer", "computer1", "internet", "starwars",
    "whatever", "corvette", "mercedes", "samantha", "liverpool", "chocolate", "butterfly", "hello123", "hello1234",
    "helloworld", "hallo123", "geheim123", "finales1", "finales2", "finales123", "laboratory", "labpassword",
];

/// The rule for passwords, wherever one is set: when an account is
/// created, when its owner changes the password and when an administrator
/// resets it. `Err` holds what to tell the person.
pub fn check_password(username: &str, password: &str, admin: bool) -> Result<(), String> {
    if password.chars().count() < if admin { 10 } else { 8 } {
        return Err(if admin {
            "use at least 10 characters for an administrator".to_string()
        } else {
            "use at least 8 characters".to_string()
        });
    }
    // Longer ones are not looked at when signing in.
    if password.len() > crate::auth::MAX_PASSWORD_BYTES {
        return Err(format!("use at most {} bytes", crate::auth::MAX_PASSWORD_BYTES));
    }
    let (lower, name) = (password.to_lowercase(), username.trim().to_lowercase());
    // A name of one or two letters would rule out too much by accident.
    if !name.is_empty() && (lower == name || (name.chars().count() >= 3 && lower.contains(&name))) {
        return Err("the password must not contain the username".to_string());
    }
    if COMMON_PASSWORDS.contains(&lower.as_str()) {
        return Err("this password is too common".to_string());
    }
    Ok(())
}

impl http::Handler for App {
    fn handle(&self, request: http::Request) -> http::Response {
        let started = std::time::Instant::now();
        let line = format!("{} {}", request.method, request.path);
        let response = crate::api::route(self, &request);
        if self.config.access_log {
            eprintln!("{line} -> {} in {:.1} ms", response.status, started.elapsed().as_secs_f64() * 1000.0);
        }
        response
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_policy() {
        assert!(check_password("lena", "long-enough", false).is_ok());
        assert_eq!(check_password("lena", "short12", false).unwrap_err(), "use at least 8 characters");
        // Administrators need more.
        assert!(check_password("root", "ninechars", false).is_ok());
        assert_eq!(
            check_password("root", "ninechars", true).unwrap_err(),
            "use at least 10 characters for an administrator"
        );
        assert!(check_password("root", "ten-chars!", true).is_ok());
        // Characters are counted, not bytes.
        assert!(check_password("lena", "äöüäöüä", false).is_err());
        // The username, in any case, alone or inside.
        for password in ["lena-stein", "LENA-STEIN", "my-Lena-Stein-pw", "x-lena-stein"] {
            assert_eq!(
                check_password("lena-stein", password, false).unwrap_err(),
                "the password must not contain the username",
                "{password}"
            );
        }
        assert!(check_password("al", "a-valid-password", false).is_ok(), "a very short name rules out nothing");
        assert!(check_password("al", "al", false).is_err());
        // The usual first guesses.
        for password in ["password", "Password123", "12345678", "QWERTYUIOP", "changeme", "letmein123"] {
            assert_eq!(
                check_password("lena", password, false).unwrap_err(),
                "this password is too common",
                "{password}"
            );
        }
        assert!(check_password("lena", &"x".repeat(1024), false).is_ok());
        assert!(check_password("lena", &"x".repeat(1025), false).is_err());
        // The list holds nothing the length rule refuses anyway, in lower case.
        assert!(COMMON_PASSWORDS.len() >= 100);
        assert!(COMMON_PASSWORDS.iter().all(|p| p.chars().count() >= 8 && **p == p.to_lowercase()));
    }

    #[test]
    fn every_way_to_set_a_password_applies_the_policy() {
        let app = App::open(Config { password_iterations: 1_000, ..Config::default() }).unwrap();
        let refused = |name: &str, password: &str, groups: &[&str]| {
            app.create_user(name, password, groups.iter().map(|g| g.to_string()).collect()).unwrap_err().message()
        };
        assert_eq!(refused("lena", "password", &[]), "body.password: this password is too common");
        assert_eq!(refused("lena", "lena-2026", &[]), "body.password: the password must not contain the username");
        assert_eq!(
            refused("root", "ninechars", &["lab", "admin"]),
            "body.password: use at least 10 characters for an administrator"
        );
        assert!(app.create_user("lena", "ninechars", vec!["lab".into()]).is_ok());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("finales-app-{tag}-{}", uuid4()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn the_secret_key_is_created_once_and_never_replaced() {
        let dir = temp_dir("secret");
        let path = dir.join("secret.key");
        let first = load_or_create_secret(&path).unwrap();
        assert_eq!(first.len(), 64);
        assert_eq!(load_or_create_secret(&path).unwrap(), first);
        assert_eq!(std::fs::read(&path).unwrap(), first);
        // A key that is too short is reported, not replaced.
        std::fs::write(&path, "too short").unwrap();
        assert!(load_or_create_secret(&path).unwrap_err().contains("fewer than 32 characters"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "too short");
        // Nor is one that cannot be read (here: not text).
        std::fs::write(&path, [0xff_u8; 40]).unwrap();
        assert!(load_or_create_secret(&path).unwrap_err().starts_with("cannot read"));
        assert_eq!(std::fs::read(&path).unwrap(), [0xff_u8; 40]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[cfg(unix)]
    #[test]
    fn the_secret_key_is_private_from_the_start_and_tightened_when_found_open() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("secret-mode");
        let path = dir.join("secret.key");
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let key = load_or_create_secret(&path).unwrap();
        assert_eq!(mode(&path), 0o600);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert_eq!(load_or_create_secret(&path).unwrap(), key, "the key itself is kept");
        assert_eq!(mode(&path), 0o600);
        // The same through App::open.
        let app = App::open(Config { data_dir: Some(dir.join("data")), fsync: false, ..Config::default() }).unwrap();
        drop(app);
        assert_eq!(mode(&dir.join("data").join("secret.key")), 0o600);
        let _ = std::fs::remove_dir_all(dir);
    }
}
