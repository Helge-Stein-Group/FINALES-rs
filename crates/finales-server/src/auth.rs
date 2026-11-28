//! Sign-in and tokens.
//!
//! As in FINALES2, a client posts a username and password to
//! `/user_management/authenticate` and receives a bearer token (a JWT signed
//! with HS256). Passwords are stored as salted PBKDF2-HMAC-SHA256 hashes.
//!
//! Two additions keep that scheme workable and safe:
//!
//! * The upstream reference tenant signs in again before *every* call. To
//!   keep that from costing a full password hash each time, a successful
//!   sign-in is remembered for a few minutes as a keyed digest (in memory
//!   only), and repeated sign-ins with the same credentials are answered
//!   from it.
//! * Failed attempts are counted per username and answered with a growing
//!   delay requirement, which blunts online guessing.

use finales_core::crypto::{self, constant_time_eq, hmac_sha256};
use finales_core::{obj, Timestamp};
use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

const REMEMBER_FOR: Duration = Duration::from_secs(600);
const FREE_ATTEMPTS: u32 = 5;
const MAX_LOCKOUT: Duration = Duration::from_secs(300);

pub struct Auth {
    secret: Vec<u8>,
    pub token_minutes: i64,
    pub iterations: u32,
    remembered: Mutex<HashMap<String, ([u8; 32], Instant)>>,
    failures: Mutex<HashMap<String, (u32, Instant)>>,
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
}

impl Auth {
    pub fn new(secret: Vec<u8>, token_minutes: i64, iterations: u32) -> Auth {
        Auth {
            decoy_hash: crypto::hash_password("decoy", iterations),
            secret,
            token_minutes,
            iterations,
            remembered: Mutex::new(HashMap::new()),
            failures: Mutex::new(HashMap::new()),
        }
    }

    pub fn hash_password(&self, password: &str) -> String {
        crypto::hash_password(password, self.iterations)
    }

    fn digest(&self, username: &str, password: &str) -> [u8; 32] {
        let mut message = Vec::with_capacity(username.len() + password.len() + 1);
        message.extend_from_slice(username.as_bytes());
        message.push(0);
        message.extend_from_slice(password.as_bytes());
        hmac_sha256(&self.secret, &message)
    }

    /// Checks a password against the stored hash of `username`
    /// (`None` when there is no such active user).
    pub fn sign_in(&self, username: &str, password: &str, stored_hash: Option<&str>) -> SignIn {
        let now = Instant::now();
        {
            let failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
            if let Some((count, last)) = failures.get(username) {
                if *count >= FREE_ATTEMPTS {
                    let wait = Duration::from_secs(1 << (count - FREE_ATTEMPTS).min(8)).min(MAX_LOCKOUT);
                    let elapsed = now.duration_since(*last);
                    if elapsed < wait {
                        return SignIn::LockedOut((wait - elapsed).as_secs().max(1));
                    }
                }
            }
        }

        let digest = self.digest(username, password);
        let remembered = {
            let cache = self.remembered.lock().unwrap_or_else(|e| e.into_inner());
            cache
                .get(username)
                .is_some_and(|(known, at)| now.duration_since(*at) < REMEMBER_FOR && constant_time_eq(known, &digest))
        };
        let ok = match stored_hash {
            Some(_) if remembered => true,
            Some(hash) => crypto::verify_password(password, hash),
            None => {
                crypto::verify_password(password, &self.decoy_hash);
                false
            }
        };

        let mut failures = self.failures.lock().unwrap_or_else(|e| e.into_inner());
        if ok {
            failures.remove(username);
            let mut cache = self.remembered.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|_, (_, at)| now.duration_since(*at) < REMEMBER_FOR);
            cache.insert(username.to_string(), (digest, now));
            SignIn::Ok
        } else {
            // Bound the table so that guessing random usernames cannot grow
            // it without limit.
            if failures.len() > 10_000 {
                failures.retain(|_, (_, last)| now.duration_since(*last) < MAX_LOCKOUT);
            }
            let entry = failures.entry(username.to_string()).or_insert((0, now));
            entry.0 = entry.0.saturating_add(1);
            entry.1 = now;
            SignIn::Wrong
        }
    }

    /// Forgets a remembered sign-in, e.g. after a password change.
    pub fn forget(&self, username: &str) {
        self.remembered.lock().unwrap_or_else(|e| e.into_inner()).remove(username);
    }

    pub fn issue_token(&self, username: &str, now: Timestamp) -> String {
        let claims = obj! { "sub" => username, "iat" => now.secs(), "exp" => now.secs() + self.token_minutes * 60 };
        crypto::jwt_sign(&claims, &self.secret)
    }

    /// Returns the username a valid, unexpired token was issued to.
    pub fn verify_token(&self, token: &str, now: Timestamp) -> Option<String> {
        let claims = crypto::jwt_verify(token, &self.secret).ok()?;
        if claims["exp"].as_i64()? <= now.secs() {
            return None;
        }
        claims["sub"].as_str().map(str::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn auth() -> Auth {
        Auth::new(b"test-secret".to_vec(), 60, 1_000)
    }

    #[test]
    fn sign_in_and_tokens() {
        let auth = auth();
        let hash = auth.hash_password("s3cret");
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash)), SignIn::Ok);
        assert_eq!(auth.sign_in("ada", "wrong", Some(&hash)), SignIn::Wrong);
        assert_eq!(auth.sign_in("nobody", "s3cret", None), SignIn::Wrong);

        let now = Timestamp::from_secs(1_000_000);
        let token = auth.issue_token("ada", now);
        assert_eq!(auth.verify_token(&token, now.plus_secs(3599)).as_deref(), Some("ada"));
        assert_eq!(auth.verify_token(&token, now.plus_secs(3600)), None, "expired");
        assert_eq!(Auth::new(b"other".to_vec(), 60, 1_000).verify_token(&token, now), None);
        assert_eq!(auth.verify_token("garbage", now), None);
    }

    #[test]
    fn remembered_sign_ins_skip_the_hash_but_not_the_check() {
        let auth = auth();
        let hash = auth.hash_password("s3cret");
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash)), SignIn::Ok);
        // Even with a hash that no longer matches, the remembered digest
        // answers; a different password does not get through.
        assert_eq!(auth.sign_in("ada", "s3cret", Some("pbkdf2-sha256$1$AA==$AA==")), SignIn::Ok);
        assert_eq!(auth.sign_in("ada", "other", Some("pbkdf2-sha256$1$AA==$AA==")), SignIn::Wrong);
        auth.forget("ada");
        assert_eq!(auth.sign_in("ada", "s3cret", Some("pbkdf2-sha256$1$AA==$AA==")), SignIn::Wrong);
        // A remembered user that has since been removed is refused.
        assert_eq!(auth.sign_in("ada", "s3cret", Some(&hash)), SignIn::Ok);
        assert_eq!(auth.sign_in("ada", "s3cret", None), SignIn::Wrong);
    }

    #[test]
    fn repeated_failures_lock_the_account_briefly() {
        let auth = auth();
        let hash = auth.hash_password("s3cret");
        for _ in 0..FREE_ATTEMPTS {
            assert_eq!(auth.sign_in("ada", "guess", Some(&hash)), SignIn::Wrong);
        }
        assert!(matches!(auth.sign_in("ada", "guess", Some(&hash)), SignIn::LockedOut(_)));
        assert!(matches!(auth.sign_in("ada", "s3cret", Some(&hash)), SignIn::LockedOut(_)));
        // Other accounts are unaffected.
        assert_eq!(auth.sign_in("bob", "s3cret", Some(&hash)), SignIn::Ok);
    }
}
