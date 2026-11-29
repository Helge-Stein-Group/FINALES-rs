//! Sign-in and tokens.
//!
//! As in FINALES2, a client posts a username and password to
//! `/user_management/authenticate` and receives a bearer token (a JWT signed
//! with HS256). Passwords are stored as salted PBKDF2-HMAC-SHA256 hashes.
//!
//! Additions that keep that scheme workable and safe:
//!
//! * The upstream reference tenant signs in again before *every* call. To
//!   keep that from costing a full password hash each time, a successful
//!   sign-in is remembered for a few minutes as a keyed digest (in memory
//!   only, per username and client address), and repeated sign-ins with
//!   the same credentials from the same address are answered from it.
//! * Failed attempts are counted per username and client address and
//!   answered with a growing delay requirement, which blunts online
//!   guessing without letting one address lock an account for everyone.
//!   A much looser limit per username slows guessing from many addresses;
//!   it does not apply to a client whose sign-in is remembered.
//! * An attempt is counted before the password is hashed, so that guesses
//!   sent in parallel are limited like guesses sent one after another, and
//!   only a few hashes run at once.
//! * A token carries the generation of the account it was issued under;
//!   changing the password, disabling the account or signing out
//!   everywhere moves the account on and so withdraws its tokens.

use finales_core::crypto::{self, constant_time_eq, hmac_sha256};
use finales_core::{obj, Timestamp};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

const REMEMBER_FOR: Duration = Duration::from_secs(600);
const FREE_ATTEMPTS: u32 = 5;
const MAX_LOCKOUT: Duration = Duration::from_secs(300);
/// Failures per username, from all addresses together, before the account
/// is closed for a moment to clients that have not signed in recently.
const USER_FAILURES: u32 = 50;
const USER_WINDOW: Duration = Duration::from_secs(600);
const USER_LOCKOUT: Duration = Duration::from_secs(60);
/// What a sign-in may carry; longer input is refused before any hashing.
pub const MAX_USERNAME_CHARS: usize = 64;
pub const MAX_PASSWORD_BYTES: usize = 1024;
/// How long a sign-in waits for a free hashing slot.
const HASH_WAIT: Duration = Duration::from_secs(10);
const TABLE_LIMIT: usize = 10_000;

/// A username and the address its client connects from.
type Pair = (String, String);

/// Failures of one username from one address.
struct Failures {
    count: u32,
    last: Instant,
}

/// Failures of one username from everywhere.
struct UserFailures {
    count: u32,
    window_start: Instant,
    locked_until: Option<Instant>,
}

#[derive(Default)]
struct Throttle {
    pairs: HashMap<Pair, Failures>,
    users: HashMap<String, UserFailures>,
}

pub struct Auth {
    secret: Vec<u8>,
    pub token_minutes: i64,
    pub iterations: u32,
    remembered: Mutex<HashMap<Pair, ([u8; 32], Instant)>>,
    throttle: Mutex<Throttle>,
    /// How many password hashes are being computed, and the most that may
    /// run at once.
    hashing: Mutex<usize>,
    hashing_done: Condvar,
    hash_slots: usize,
    verifications: AtomicU64,
    /// Verified against when the user does not exist, so that the response
    /// time does not reveal which usernames are taken.
    decoy_hash: String,
}

#[derive(Debug, PartialEq)]
pub enum SignIn {
    Ok,
    Wrong,
    /// Too many failures; try again after this many seconds.
    LockedOut(u64),
    /// Too many sign-ins are being checked at this moment.
    Busy,
}

/// What a valid token says.
#[derive(Debug, PartialEq)]
pub struct Claims {
    pub username: String,
    /// When the token was issued, in seconds.
    pub issued_at: i64,
    /// The account's token generation at that time.
    pub generation: u64,
}

/// Frees a hashing slot when the verification ends, however it ends.
struct Slot<'a>(&'a Auth);

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut running = self.0.hashing.lock().unwrap_or_else(|e| e.into_inner());
        *running = running.saturating_sub(1);
        self.0.hashing_done.notify_one();
    }
}

impl Auth {
    pub fn new(secret: Vec<u8>, token_minutes: i64, iterations: u32) -> Auth {
        let cpus = std::thread::available_parallelism().map_or(2, usize::from);
        Auth {
            decoy_hash: crypto::hash_password("decoy", iterations),
            secret,
            token_minutes,
            iterations,
            remembered: Mutex::new(HashMap::new()),
            throttle: Mutex::new(Throttle::default()),
            hashing: Mutex::new(0),
            hashing_done: Condvar::new(),
            hash_slots: cpus.max(2),
            verifications: AtomicU64::new(0),
        }
    }

    pub fn hash_password(&self, password: &str) -> String {
        crypto::hash_password(password, self.iterations)
    }

    /// How many sign-in passwords went through the hash since the start.
    pub fn verifications(&self) -> u64 {
        self.verifications.load(Ordering::Relaxed)
    }

    fn digest(&self, username: &str, password: &str) -> [u8; 32] {
        let mut message = Vec::with_capacity(username.len() + password.len() + 1);
        message.extend_from_slice(username.as_bytes());
        message.push(0);
        message.extend_from_slice(password.as_bytes());
        hmac_sha256(&self.secret, &message)
    }

    /// Waits for a free hashing slot; `None` if none came free in time.
    fn hash_slot(&self) -> Option<Slot<'_>> {
        let running = self.hashing.lock().unwrap_or_else(|e| e.into_inner());
        let (mut running, _) = self
            .hashing_done
            .wait_timeout_while(running, HASH_WAIT, |running| *running >= self.hash_slots)
            .unwrap_or_else(|e| e.into_inner());
        if *running >= self.hash_slots {
            return None;
        }
        *running += 1;
        Some(Slot(self))
    }

    /// Checks a password against the stored hash of `username` (`None`
    /// when there is no such active user). `client` is the address the
    /// request came from; failures are counted per username and address.
    pub fn sign_in(&self, username: &str, password: &str, stored_hash: Option<&str>, client: &str) -> SignIn {
        // Nothing this long is an account or a password here; refusing it
        // first keeps it out of the hash and out of the tables.
        if username.chars().count() > MAX_USERNAME_CHARS || password.len() > MAX_PASSWORD_BYTES {
            return SignIn::Wrong;
        }
        let now = Instant::now();
        let pair: Pair = (username.to_string(), client.to_string());
        let digest = self.digest(username, password);
        let remembered = stored_hash.is_some() && {
            let cache = self.remembered.lock().unwrap_or_else(|e| e.into_inner());
            cache
                .get(&pair)
                .is_some_and(|(known, at)| now.duration_since(*at) < REMEMBER_FOR && constant_time_eq(known, &digest))
        };

        // Decide and count under one lock, before the expensive part, so
        // that attempts arriving together cannot all slip through.
        {
            let mut throttle = self.throttle.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(failures) = throttle.pairs.get(&pair) {
                if failures.count >= FREE_ATTEMPTS {
                    let wait = Duration::from_secs(1 << (failures.count - FREE_ATTEMPTS).min(8)).min(MAX_LOCKOUT);
                    let elapsed = now.duration_since(failures.last);
                    if elapsed < wait {
                        return SignIn::LockedOut((wait - elapsed).as_secs().max(1));
                    }
                }
            }
            if remembered {
                // This address showed the password a moment ago: what
                // other addresses got wrong does not hold it up. Its own
                // count stays as it is, so that someone guessing from the
                // same address gains nothing from these sign-ins.
                return SignIn::Ok;
            }
            if let Some(user) = throttle.users.get_mut(username) {
                match user.locked_until {
                    Some(until) if now < until => return SignIn::LockedOut((until - now).as_secs().max(1)),
                    Some(_) => user.locked_until = None,
                    None => {}
                }
            }
            // Bound the tables so that guessing random usernames cannot
            // grow them without limit.
            if throttle.pairs.len() > TABLE_LIMIT {
                throttle.pairs.retain(|_, f| now.duration_since(f.last) < MAX_LOCKOUT);
                if throttle.pairs.len() > TABLE_LIMIT {
                    throttle.pairs.retain(|_, f| f.count >= FREE_ATTEMPTS);
                }
            }
            if throttle.users.len() > TABLE_LIMIT {
                throttle.users.retain(|_, u| now.duration_since(u.window_start) < USER_WINDOW);
            }
            let failures = throttle.pairs.entry(pair.clone()).or_insert(Failures { count: 0, last: now });
            failures.count = failures.count.saturating_add(1);
            failures.last = now;
            let user = throttle.users.entry(username.to_string()).or_insert(UserFailures {
                count: 0,
                window_start: now,
                locked_until: None,
            });
            if now.duration_since(user.window_start) >= USER_WINDOW {
                user.count = 0;
                user.window_start = now;
            }
            user.count += 1;
            if user.count >= USER_FAILURES {
                user.count = 0;
                user.window_start = now;
                user.locked_until = Some(now + USER_LOCKOUT);
            }
        }

        let Some(slot) = self.hash_slot() else {
            self.uncount(&pair, false);
            return SignIn::Busy;
        };
        self.verifications.fetch_add(1, Ordering::Relaxed);
        let ok = match stored_hash {
            Some(hash) => crypto::verify_password(password, hash),
            None => {
                crypto::verify_password(password, &self.decoy_hash);
                false
            }
        };
        drop(slot);

        if ok {
            self.uncount(&pair, true);
            let mut cache = self.remembered.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|_, (_, at)| now.duration_since(*at) < REMEMBER_FOR);
            cache.insert(pair, (digest, now));
            SignIn::Ok
        } else {
            SignIn::Wrong
        }
    }

    /// Takes back the count of an attempt that turned out not to be a
    /// failure. A correct password also clears the earlier failures of
    /// its address.
    fn uncount(&self, pair: &Pair, clear: bool) {
        let mut throttle = self.throttle.lock().unwrap_or_else(|e| e.into_inner());
        if clear {
            throttle.pairs.remove(pair);
        } else if let Some(failures) = throttle.pairs.get_mut(pair) {
            failures.count = failures.count.saturating_sub(1);
        }
        if let Some(user) = throttle.users.get_mut(&pair.0) {
            user.count = user.count.saturating_sub(1);
        }
    }

    /// Forgets the remembered sign-ins of a user, e.g. after a password
    /// change.
    pub fn forget(&self, username: &str) {
        self.remembered.lock().unwrap_or_else(|e| e.into_inner()).retain(|(name, _), _| name != username);
    }

    /// Clears what was counted against a username, from every address.
    pub fn unlock(&self, username: &str) {
        let mut throttle = self.throttle.lock().unwrap_or_else(|e| e.into_inner());
        throttle.pairs.retain(|(name, _), _| name != username);
        throttle.users.remove(username);
    }

    /// A token for `username`, whose account is at `generation`.
    pub fn issue_token(&self, username: &str, generation: u64, now: Timestamp) -> String {
        let claims = obj! {
            "sub" => username,
            "iat" => now.secs(),
            "exp" => now.secs() + self.token_minutes * 60,
            "gen" => generation as i64,
        };
        crypto::jwt_sign(&claims, &self.secret)
    }

    /// What a valid, unexpired token says. Whether the account still
    /// stands by it is for the caller to check against the store.
    pub fn verify_token(&self, token: &str, now: Timestamp) -> Option<Claims> {
        let claims = crypto::jwt_verify(token, &self.secret).ok()?;
        if claims["exp"].as_i64()? <= now.secs() {
            return None;
        }
        Some(Claims {
            username: claims["sub"].as_str()?.to_string(),
            issued_at: claims["iat"].as_i64().unwrap_or(0),
            // A token from before generations were introduced counts as 0.
            generation: claims["gen"].as_i64().map_or(0, |g| g.max(0) as u64),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;

    const HERE: &str = "192.0.2.1";
    const ELSEWHERE: &str = "192.0.2.2";

    fn auth() -> Auth {
        Auth::new(b"test-secret".to_vec(), 60, 1_000)
    }

    #[test]
    fn sign_in_and_tokens() {
        let auth = auth();
        let hash = auth.hash_password("s3cret");
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash), HERE), SignIn::Ok);
        assert_eq!(auth.sign_in("ada", "wrong", Some(&hash), HERE), SignIn::Wrong);
        assert_eq!(auth.sign_in("nobody", "s3cret", None, HERE), SignIn::Wrong);

        let now = Timestamp::from_secs(1_000_000);
        let token = auth.issue_token("ada", 3, now);
        let claims = auth.verify_token(&token, now.plus_secs(3599)).unwrap();
        assert_eq!(claims, Claims { username: "ada".into(), issued_at: 1_000_000, generation: 3 });
        assert_eq!(auth.verify_token(&token, now.plus_secs(3600)), None, "expired");
        assert_eq!(Auth::new(b"other".to_vec(), 60, 1_000).verify_token(&token, now), None);
        assert_eq!(auth.verify_token("garbage", now), None);
        // A token without a generation, as issued by earlier versions.
        let old = crypto::jwt_sign(&obj! { "sub" => "ada", "iat" => 5, "exp" => 2_000_000 }, b"test-secret");
        assert_eq!(auth.verify_token(&old, now).unwrap().generation, 0);
    }

    #[test]
    fn remembered_sign_ins_skip_the_hash_but_not_the_check() {
        let auth = auth();
        let hash = auth.hash_password("s3cret");
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash), HERE), SignIn::Ok);
        assert_eq!(auth.verifications(), 1);
        // Even with a hash that no longer matches, the remembered digest
        // answers; a different password does not get through.
        assert_eq!(auth.sign_in("ada", "s3cret", Some("pbkdf2-sha256$1$AA==$AA=="), HERE), SignIn::Ok);
        assert_eq!(auth.verifications(), 1, "answered without hashing");
        assert_eq!(auth.sign_in("ada", "other", Some("pbkdf2-sha256$1$AA==$AA=="), HERE), SignIn::Wrong);
        // It is remembered for the address that showed it only.
        assert_eq!(auth.sign_in("ada", "s3cret", Some("pbkdf2-sha256$1$AA==$AA=="), ELSEWHERE), SignIn::Wrong);
        auth.forget("ada");
        assert_eq!(auth.sign_in("ada", "s3cret", Some("pbkdf2-sha256$1$AA==$AA=="), HERE), SignIn::Wrong);
        // A remembered user that has since been removed is refused.
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash), HERE), SignIn::Ok);
        assert_eq!(auth.sign_in("ada", "s3cret", None, HERE), SignIn::Wrong);
    }

    #[test]
    fn repeated_failures_lock_one_address_out_briefly() {
        let auth = auth();
        let hash = auth.hash_password("s3cret");
        for _ in 0..FREE_ATTEMPTS {
            assert_eq!(auth.sign_in("ada", "guess", Some(&hash), HERE), SignIn::Wrong);
        }
        assert!(matches!(auth.sign_in("ada", "guess", Some(&hash), HERE), SignIn::LockedOut(_)));
        assert!(matches!(auth.sign_in("ada", "s3cret", Some(&hash), HERE), SignIn::LockedOut(_)));
        // Other accounts and other addresses are unaffected.
        assert_eq!(auth.sign_in("bob", "s3cret", Some(&hash), HERE), SignIn::Ok);
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash), ELSEWHERE), SignIn::Ok);
        // An administrator can lift it.
        auth.unlock("ada");
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash), HERE), SignIn::Ok);
    }

    #[test]
    fn a_correct_sign_in_does_not_reset_the_count_when_it_is_only_remembered() {
        let auth = auth();
        let hash = auth.hash_password("s3cret");
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash), HERE), SignIn::Ok);
        // Guesses from the same address, with the owner signing in between.
        let mut evaluated = 0;
        for attempt in 0..20 {
            if auth.sign_in("ada", &format!("guess-{attempt}"), Some(&hash), HERE) == SignIn::Wrong {
                evaluated += 1;
            }
            let _ = auth.sign_in("ada", "s3cret", Some(&hash), HERE);
        }
        // (One more is let through each time a short lockout runs out,
        // should this test take seconds.)
        assert!(
            (FREE_ATTEMPTS..=FREE_ATTEMPTS + 2).contains(&evaluated),
            "the owner's sign-ins must not buy the guesser more attempts: {evaluated}"
        );
    }

    #[test]
    fn guessing_from_many_addresses_is_slowed_without_blocking_a_proven_client() {
        let auth = auth();
        let hash = auth.hash_password("s3cret");
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash), HERE), SignIn::Ok);
        let mut wrong = 0;
        for attempt in 0..USER_FAILURES + 10 {
            let address = format!("198.51.100.{attempt}");
            if auth.sign_in("ada", "guess", Some(&hash), &address) == SignIn::Wrong {
                wrong += 1;
            }
        }
        assert_eq!(wrong, USER_FAILURES, "the cap per username holds whatever the address");
        // A new address is held up even with the right password ...
        assert!(matches!(auth.sign_in("ada", "s3cret", Some(&hash), ELSEWHERE), SignIn::LockedOut(_)));
        // ... the client that signed in before is not, and other accounts
        // are not either.
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash), HERE), SignIn::Ok);
        assert_eq!(auth.sign_in("bob", "s3cret", Some(&hash), ELSEWHERE), SignIn::Ok);
        auth.unlock("ada");
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash), ELSEWHERE), SignIn::Ok);
    }

    #[test]
    fn parallel_guesses_are_counted_before_they_are_checked() {
        // Slow enough that all attempts are under way together.
        let auth = Arc::new(Auth::new(b"test-secret".to_vec(), 60, 20_000));
        let hash = auth.hash_password("s3cret");
        let before = auth.verifications();
        let threads: Vec<_> = (0..30)
            .map(|attempt| {
                let (auth, hash) = (auth.clone(), hash.clone());
                std::thread::spawn(move || auth.sign_in("ada", &format!("guess-{attempt}"), Some(&hash), HERE))
            })
            .collect();
        let outcomes: Vec<SignIn> = threads.into_iter().map(|t| t.join().unwrap()).collect();
        let wrong = outcomes.iter().filter(|o| **o == SignIn::Wrong).count();
        let locked = outcomes.iter().filter(|o| matches!(o, SignIn::LockedOut(_))).count();
        assert_eq!((wrong, locked), (FREE_ATTEMPTS as usize, 30 - FREE_ATTEMPTS as usize), "{outcomes:?}");
        assert_eq!(auth.verifications() - before, FREE_ATTEMPTS as u64);
    }

    #[test]
    fn over_long_input_is_refused_without_hashing() {
        let auth = auth();
        let hash = auth.hash_password("s3cret");
        let long_name = "a".repeat(MAX_USERNAME_CHARS + 1);
        let long_password = "p".repeat(MAX_PASSWORD_BYTES + 1);
        assert_eq!(auth.sign_in(&long_name, "s3cret", None, HERE), SignIn::Wrong);
        assert_eq!(auth.sign_in("ada", &long_password, Some(&hash), HERE), SignIn::Wrong);
        assert_eq!(auth.verifications(), 0);
        // Neither is counted against anyone.
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash), HERE), SignIn::Ok);
        assert_eq!(auth.sign_in(&"a".repeat(MAX_USERNAME_CHARS), "s3cret", None, HERE), SignIn::Wrong);
        assert_eq!(auth.verifications(), 2);
    }

    #[test]
    fn only_a_few_hashes_run_at_once() {
        let auth = Arc::new(Auth::new(b"test-secret".to_vec(), 60, 1_000));
        let held: Vec<Slot> = (0..auth.hash_slots).map(|_| auth.hash_slot().expect("a free slot")).collect();
        assert_eq!(*auth.hashing.lock().unwrap(), auth.hash_slots);
        // With every slot taken, the next one waits until one is freed.
        let waiting = {
            let auth = auth.clone();
            std::thread::spawn(move || auth.hash_slot().is_some())
        };
        std::thread::sleep(Duration::from_millis(50));
        assert!(!waiting.is_finished());
        drop(held);
        assert!(waiting.join().unwrap());
        assert_eq!(*auth.hashing.lock().unwrap(), 0);
    }
}
