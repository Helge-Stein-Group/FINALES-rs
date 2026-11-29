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
use std::path::PathBuf;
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
                let path = dir.join("secret.key");
                let secret = match std::fs::read_to_string(&path) {
                    Ok(text) if text.trim().len() >= 32 => text.trim().as_bytes().to_vec(),
                    _ => {
                        let secret = hex_encode(&crypto::random_bytes(32));
                        std::fs::write(&path, &secret).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
                        #[cfg(unix)]
                        {
                            use std::os::unix::fs::PermissionsExt;
                            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
                        }
                        secret.into_bytes()
                    }
                };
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
        if password.chars().count() < 8 {
            return Err(ApiError::invalid(&["body", "password"], "use at least 8 characters"));
        }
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
            };
            db.users.put(user.clone());
            Ok(user)
        })
    }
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
