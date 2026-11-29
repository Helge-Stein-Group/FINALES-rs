//! SHA-256, HMAC, PBKDF2, random bytes, base64, UUIDs and HS256 tokens.
//!
//! These are plain implementations of published standards (FIPS 180-4,
//! RFC 2104, RFC 8018, RFC 4648, RFC 7519), checked against the standard
//! test vectors below. They exist because this workspace builds without any
//! external crates. They have not been audited or hardened against side
//! channels beyond constant-time comparison; if you can depend on crates,
//! replace this module with `sha2`, `hmac`, `argon2` and `getrandom`.
//! Random bytes always come from the operating system's generator.

use crate::json::Json;

// ---------------------------------------------------------------- SHA-256

const K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5, 0xd807aa98,
    0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786,
    0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8,
    0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13,
    0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819,
    0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a,
    0x5b9cca4f, 0x682e6ff3, 0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
    0xc67178f2,
];

#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buffer: [u8; 64],
    buffered: usize,
    length: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Sha256::new()
    }
}

impl Sha256 {
    pub fn new() -> Sha256 {
        Sha256 {
            state: [0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19],
            buffer: [0; 64],
            buffered: 0,
            length: 0,
        }
    }

    fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, chunk) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(*chunk);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = h.wrapping_add(s1).wrapping_add(ch).wrapping_add(K[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in state.iter_mut().zip([a, b, c, d, e, f, g, h]) {
            *slot = slot.wrapping_add(value);
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.length = self.length.wrapping_add(data.len() as u64);
        if self.buffered > 0 {
            let take = (64 - self.buffered).min(data.len());
            self.buffer[self.buffered..self.buffered + take].copy_from_slice(&data[..take]);
            self.buffered += take;
            data = &data[take..];
            if self.buffered < 64 {
                return;
            }
            let block = self.buffer;
            Self::compress(&mut self.state, &block);
            self.buffered = 0;
        }
        let (blocks, rest) = data.as_chunks::<64>();
        for block in blocks {
            Self::compress(&mut self.state, block);
        }
        self.buffer[..rest.len()].copy_from_slice(rest);
        self.buffered = rest.len();
    }

    pub fn finish(mut self) -> [u8; 32] {
        let bit_length = self.length.wrapping_mul(8);
        let mut block = self.buffer;
        block[self.buffered] = 0x80;
        block[self.buffered + 1..].fill(0);
        if self.buffered >= 56 {
            Self::compress(&mut self.state, &block);
            block = [0u8; 64];
        }
        block[56..].copy_from_slice(&bit_length.to_be_bytes());
        Self::compress(&mut self.state, &block);
        let mut out = [0u8; 32];
        for (chunk, word) in out.as_chunks_mut::<4>().0.iter_mut().zip(self.state) {
            *chunk = word.to_be_bytes();
        }
        out
    }
}

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finish()
}

// ------------------------------------------------------------------- HMAC

#[derive(Clone)]
pub struct HmacSha256 {
    inner: Sha256,
    outer: Sha256,
}

impl HmacSha256 {
    pub fn new(key: &[u8]) -> HmacSha256 {
        let mut block = [0u8; 64];
        if key.len() > 64 {
            block[..32].copy_from_slice(&sha256(key));
        } else {
            block[..key.len()].copy_from_slice(key);
        }
        let mut inner = Sha256::new();
        let mut outer = Sha256::new();
        inner.update(&block.map(|b| b ^ 0x36));
        outer.update(&block.map(|b| b ^ 0x5c));
        HmacSha256 { inner, outer }
    }

    pub fn update(&mut self, data: &[u8]) {
        self.inner.update(data);
    }

    pub fn finish(mut self) -> [u8; 32] {
        self.outer.update(&self.inner.finish());
        self.outer.finish()
    }
}

pub fn hmac_sha256(key: &[u8], data: &[u8]) -> [u8; 32] {
    let mut mac = HmacSha256::new(key);
    mac.update(data);
    mac.finish()
}

/// Compares two byte strings in time that depends only on their lengths.
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    std::hint::black_box(diff) == 0
}

// ----------------------------------------------------------------- PBKDF2

/// PBKDF2-HMAC-SHA256 producing a 32-byte key (a single output block).
pub fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let keyed = HmacSha256::new(password);
    let mut first = keyed.clone();
    first.update(salt);
    first.update(&1u32.to_be_bytes());
    let mut u = first.finish();
    let mut out = u;
    for _ in 1..iterations.max(1) {
        let mut mac = keyed.clone();
        mac.update(&u);
        u = mac.finish();
        for (o, x) in out.iter_mut().zip(u) {
            *o ^= x;
        }
    }
    out
}

/// OWASP's 2023 recommendation for PBKDF2-HMAC-SHA256.
pub const DEFAULT_PASSWORD_ITERATIONS: u32 = 600_000;

/// Hashes a password as `pbkdf2-sha256$<iterations>$<salt>$<hash>`.
pub fn hash_password(password: &str, iterations: u32) -> String {
    let salt = random_bytes(16);
    let hash = pbkdf2_sha256(password.as_bytes(), &salt, iterations);
    format!("pbkdf2-sha256${iterations}${}${}", base64_encode(&salt), base64_encode(&hash))
}

/// Verifies a password against a string produced by [`hash_password`].
pub fn verify_password(password: &str, encoded: &str) -> bool {
    let parts: Vec<&str> = encoded.split('$').collect();
    let [scheme, iterations, salt, hash] = parts.as_slice() else { return false };
    if *scheme != "pbkdf2-sha256" {
        return false;
    }
    let (Ok(iterations), Some(salt), Some(expected)) =
        (iterations.parse::<u32>(), base64_decode(salt), base64_decode(hash))
    else {
        return false;
    };
    // Refuse absurd work factors from a tampered store.
    if !(1..=10_000_000).contains(&iterations) {
        return false;
    }
    constant_time_eq(&pbkdf2_sha256(password.as_bytes(), &salt, iterations), &expected)
}

// ----------------------------------------------------------------- random

/// Cryptographically secure random bytes from the operating system.
///
/// Every platform is asked through its own interface: `getrandom` on Linux
/// and Android, `getentropy` on Apple systems, `ProcessPrng` on Windows,
/// and `/dev/urandom` on other Unix systems and wherever the first choice
/// is not available. There is no weaker fallback.
///
/// # Panics
///
/// If the operating system gives no random bytes. Keys, salts and ids made
/// from anything else would only look random, so the caller is stopped
/// instead. Use [`try_random_bytes`] to handle the failure.
pub fn random_bytes(count: usize) -> Vec<u8> {
    match try_random_bytes(count) {
        Ok(bytes) => bytes,
        Err(e) => panic!("the operating system's random generator is not available: {e}"),
    }
}

/// As [`random_bytes`], reporting a failure of the system's generator
/// instead of panicking.
pub fn try_random_bytes(count: usize) -> std::io::Result<Vec<u8>> {
    let mut buffer = vec![0u8; count];
    os_random::fill(&mut buffer)?;
    Ok(buffer)
}

/// The system's random generator, declared by hand because this workspace
/// builds without external crates.
mod os_random {
    use std::io;

    #[cfg(unix)]
    fn from_device(buffer: &mut [u8]) -> io::Result<()> {
        use std::io::Read;
        std::fs::File::open("/dev/urandom")?.read_exact(buffer)
    }

    /// Linux and Android: the `getrandom` system call through the C
    /// library. It needs no file descriptor and no `/dev`, and it waits
    /// until the kernel's generator has been seeded. The function is looked
    /// up at run time, so the program still starts where the C library is
    /// older than the call (glibc before 2.25); there, and on kernels
    /// before 3.17, `/dev/urandom` is read instead.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    pub fn fill(buffer: &mut [u8]) -> io::Result<()> {
        use std::ffi::{c_char, c_uint, c_void};
        extern "C" {
            fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        }
        type GetRandom = unsafe extern "C" fn(*mut c_void, usize, c_uint) -> isize;
        // The default handle: search the libraries the program is linked to.
        let handle: *mut c_void = std::ptr::null_mut();
        // SAFETY: `dlsym` is given a valid handle and a NUL-terminated name.
        let symbol = unsafe { dlsym(handle, c"getrandom".as_ptr()) };
        if !symbol.is_null() {
            // SAFETY: the C library's `getrandom` has this signature.
            let getrandom: GetRandom = unsafe { std::mem::transmute::<*mut c_void, GetRandom>(symbol) };
            let mut filled = 0;
            while filled < buffer.len() {
                let rest = &mut buffer[filled..];
                // SAFETY: the pointer and the length describe `rest`.
                let got = unsafe { getrandom(rest.as_mut_ptr().cast(), rest.len(), 0) };
                if got <= 0 {
                    // Not supported by the kernel, or interrupted.
                    break;
                }
                filled += got as usize;
            }
            if filled == buffer.len() {
                return Ok(());
            }
        }
        from_device(buffer)
    }

    /// macOS and its siblings: `getentropy`, at most 256 bytes per call.
    #[cfg(target_vendor = "apple")]
    pub fn fill(buffer: &mut [u8]) -> io::Result<()> {
        use std::ffi::{c_int, c_void};
        extern "C" {
            fn getentropy(buffer: *mut c_void, length: usize) -> c_int;
        }
        for chunk in buffer.chunks_mut(256) {
            // SAFETY: the pointer and the length describe `chunk`.
            if unsafe { getentropy(chunk.as_mut_ptr().cast(), chunk.len()) } != 0 {
                return from_device(buffer);
            }
        }
        Ok(())
    }

    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android", target_vendor = "apple"))))]
    pub fn fill(buffer: &mut [u8]) -> io::Result<()> {
        from_device(buffer)
    }

    /// Windows: `ProcessPrng`, the generator behind `BCryptGenRandom` and
    /// the one the Rust standard library seeds its hash maps from. It is
    /// part of Windows 10 and later and cannot fail there.
    #[cfg(windows)]
    pub fn fill(buffer: &mut [u8]) -> io::Result<()> {
        // BOOL ProcessPrng(PBYTE pbData, SIZE_T cbData);
        #[link(name = "bcryptprimitives", kind = "raw-dylib")]
        extern "system" {
            fn ProcessPrng(pbdata: *mut u8, cbdata: usize) -> i32;
        }
        // SAFETY: the pointer and the length describe `buffer`.
        if unsafe { ProcessPrng(buffer.as_mut_ptr(), buffer.len()) } != 0 {
            Ok(())
        } else {
            Err(io::Error::other("ProcessPrng failed"))
        }
    }

    #[cfg(not(any(unix, windows)))]
    pub fn fill(_buffer: &mut [u8]) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::Unsupported, "no random generator is known for this platform"))
    }
}

/// A random (version 4) UUID in canonical hyphenated form.
pub fn uuid4() -> String {
    let mut b = random_bytes(16);
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex_encode(&b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// A time-ordered (version 7) UUID: 48 bits of Unix milliseconds followed
/// by random bits. Ids made this way sort by creation time, which lets the
/// store list recent records without sorting.
pub fn uuid7(now: crate::time::Timestamp) -> String {
    let millis = (now.0.max(0) / 1000) as u64;
    let mut b = random_bytes(16);
    b[..6].copy_from_slice(&millis.to_be_bytes()[2..]);
    b[6] = (b[6] & 0x0f) | 0x70;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex_encode(&b);
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

/// Normalises a UUID to canonical lower-case hyphenated form. Accepts the
/// 32-digit form without hyphens, which some FINALES2 clients send.
pub fn normalize_uuid(text: &str) -> Option<String> {
    let hex: String = text.trim().chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let h = hex.to_ascii_lowercase();
    Some(format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32]))
}

// -------------------------------------------------------------- encodings

pub fn hex_encode(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    for b in data {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

fn b64_encode(data: &[u8], alphabet: &[u8; 64], pad: bool) -> String {
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let n =
            (chunk[0] as u32) << 16 | (*chunk.get(1).unwrap_or(&0) as u32) << 8 | *chunk.get(2).unwrap_or(&0) as u32;
        out.push(alphabet[(n >> 18) as usize & 63] as char);
        out.push(alphabet[(n >> 12) as usize & 63] as char);
        if chunk.len() > 1 {
            out.push(alphabet[(n >> 6) as usize & 63] as char);
        } else if pad {
            out.push('=');
        }
        if chunk.len() > 2 {
            out.push(alphabet[n as usize & 63] as char);
        } else if pad {
            out.push('=');
        }
    }
    out
}

/// Decodes base64. With `strict`, only the one canonical spelling without
/// padding is accepted: no `=`, and no stray bits in the last character.
fn b64_decode(text: &str, alphabet: &[u8; 64], strict: bool) -> Option<Vec<u8>> {
    let trimmed = if strict { text } else { text.trim_end_matches('=') };
    if trimmed.len() % 4 == 1 {
        return None;
    }
    let mut out = Vec::with_capacity(trimmed.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in trimmed.bytes() {
        let value = alphabet.iter().position(|a| *a == c)? as u32;
        acc = (acc << 6) | value;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
            acc &= (1 << bits) - 1;
        }
    }
    if strict && acc != 0 {
        return None;
    }
    Some(out)
}

pub fn base64_encode(data: &[u8]) -> String {
    b64_encode(data, B64_STD, true)
}

pub fn base64_decode(text: &str) -> Option<Vec<u8>> {
    b64_decode(text, B64_STD, false)
}

pub fn base64url_encode(data: &[u8]) -> String {
    b64_encode(data, B64_URL, false)
}

/// Decodes unpadded base64url as [`base64url_encode`] writes it. Padding
/// and non-canonical final characters are refused, so that a token has
/// exactly one spelling.
pub fn base64url_decode(text: &str) -> Option<Vec<u8>> {
    b64_decode(text, B64_URL, true)
}

// -------------------------------------------------------------------- JWT

/// Signs `claims` as a compact HS256 JSON Web Token.
pub fn jwt_sign(claims: &Json, secret: &[u8]) -> String {
    let header = base64url_encode(br#"{"alg":"HS256","typ":"JWT"}"#);
    let payload = base64url_encode(claims.to_compact().as_bytes());
    let signing_input = format!("{header}.{payload}");
    let signature = base64url_encode(&hmac_sha256(secret, signing_input.as_bytes()));
    format!("{signing_input}.{signature}")
}

/// Verifies the signature of an HS256 token and returns its claims. The
/// caller is responsible for checking `exp`.
pub fn jwt_verify(token: &str, secret: &[u8]) -> Result<Json, &'static str> {
    let mut parts = token.split('.');
    let (Some(header), Some(payload), Some(signature), None) = (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err("token is not in three parts");
    };
    let header_json =
        base64url_decode(header).and_then(|bytes| Json::parse_bytes(&bytes).ok()).ok_or("token header is not valid")?;
    // Only HS256 is accepted; this also rejects "alg": "none".
    if header_json.str_at("alg") != Some("HS256") {
        return Err("token algorithm is not HS256");
    }
    let given = base64url_decode(signature).ok_or("token signature is not valid base64url")?;
    let signed_length = header.len() + 1 + payload.len();
    let expected = hmac_sha256(secret, &token.as_bytes()[..signed_length]);
    if !constant_time_eq(&expected, &given) {
        return Err("token signature does not match");
    }
    base64url_decode(payload).and_then(|bytes| Json::parse_bytes(&bytes).ok()).ok_or("token payload is not valid")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(data: &[u8]) -> String {
        hex_encode(data)
    }

    #[test]
    fn sha256_known_answers() {
        assert_eq!(hex(&sha256(b"")), "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855");
        assert_eq!(hex(&sha256(b"abc")), "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad");
        assert_eq!(
            hex(&sha256(b"abcdbcdecdefdefgefghfghighijhijkijkljklmklmnlmnomnopnopq")),
            "248d6a61d20638b8e5c026930c3e6039a33ce45964ff2167f6ecedd419db06c1"
        );
        let million = vec![b'a'; 1_000_000];
        assert_eq!(hex(&sha256(&million)), "cdc76e5c9914fb9281a1c7e284d73e67f1809a48a497200e046d39ccc7112cd0");
        // Incremental updates across block boundaries match one-shot hashing.
        let mut h = Sha256::new();
        for piece in million.chunks(977) {
            h.update(piece);
        }
        assert_eq!(h.finish(), sha256(&million));
    }

    #[test]
    fn hmac_rfc4231_vectors() {
        assert_eq!(
            hex(&hmac_sha256(&[0x0b; 20], b"Hi There")),
            "b0344c61d8db38535ca8afceaf0bf12b881dc200c9833da726e9376c2e32cff7"
        );
        assert_eq!(
            hex(&hmac_sha256(b"Jefe", b"what do ya want for nothing?")),
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
        // Key longer than the block size (test case 6).
        assert_eq!(
            hex(&hmac_sha256(&[0xaa; 131], b"Test Using Larger Than Block-Size Key - Hash Key First")),
            "60e431591ee0b67f0d8a26aacbf5b77f8e0bc6213728c5140546040f0ee37f54"
        );
    }

    #[test]
    fn pbkdf2_known_answers() {
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 1)),
            "120fb6cffcf8b32c43e7225256c4f837a86548c92ccc35480805987cb70be17b"
        );
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 2)),
            "ae4d0c95af6b46d32d0adff928f06dd02a303f8ef3c251dfd6e2d85a95474c43"
        );
        assert_eq!(
            hex(&pbkdf2_sha256(b"password", b"salt", 4096)),
            "c5e478d59288c841aa530db6845c4c8d962893a001ce4e11a4963873aa98134a"
        );
    }

    #[test]
    fn password_hashing_round_trip() {
        let encoded = hash_password("correct horse", 1000);
        assert!(encoded.starts_with("pbkdf2-sha256$1000$"));
        assert!(verify_password("correct horse", &encoded));
        assert!(!verify_password("Correct horse", &encoded));
        assert!(!verify_password("x", "bcrypt$whatever"));
        assert!(!verify_password("x", "pbkdf2-sha256$0$AA==$AA=="));
        assert_ne!(encoded, hash_password("correct horse", 1000), "salts differ");
    }

    #[test]
    fn base64_variants() {
        for (plain, encoded) in [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foobar", "Zm9vYmFy")] {
            assert_eq!(base64_encode(plain.as_bytes()), encoded);
            assert_eq!(base64_decode(encoded).unwrap(), plain.as_bytes());
        }
        assert_eq!(base64url_encode(&[0xfb, 0xff]), "-_8");
        assert_eq!(base64url_decode("-_8").unwrap(), [0xfb, 0xff]);
        assert!(base64_decode("a").is_none());
        assert!(base64_decode("Zm9v!").is_none());
    }

    #[test]
    fn base64url_has_one_spelling() {
        assert_eq!(base64url_decode("Zg").unwrap(), b"f");
        assert_eq!(base64url_decode("Zm8").unwrap(), b"fo");
        assert_eq!(base64url_decode("").unwrap(), b"");
        // Padding, the other alphabet, and spare bits in the last character
        // would all decode to the same bytes.
        for other in ["Zg==", "Zg=", "Zm8=", "Zh", "Zm9", "+_8", "-/8", "Zg ", " Zg", "Z"] {
            assert!(base64url_decode(other).is_none(), "{other:?}");
        }
        for length in 0..40 {
            let bytes = random_bytes(length);
            assert_eq!(base64url_decode(&base64url_encode(&bytes)).unwrap(), bytes);
        }
        // A token with a respelled signature is not the same token.
        let token = jwt_sign(&crate::obj! { "sub" => "ada" }, b"secret");
        assert!(jwt_verify(&token, b"secret").is_ok());
        assert!(jwt_verify(&format!("{token}="), b"secret").is_err());
        let (rest, last) = token.split_at(token.len() - 1);
        let position = B64_URL.iter().position(|c| *c == last.as_bytes()[0]).unwrap();
        // A 32-byte signature ends in a character that carries two bits of
        // padding; setting them changes the spelling but not the bytes.
        assert_eq!(position % 4, 0);
        let respelled = format!("{rest}{}", B64_URL[position + 1] as char);
        assert!(jwt_verify(&respelled, b"secret").is_err());
    }

    #[test]
    fn random_bytes_come_from_the_system() {
        assert_eq!(random_bytes(0).len(), 0);
        // More than one `getentropy` call's worth.
        let large = try_random_bytes(1000).unwrap();
        assert_eq!(large.len(), 1000);
        assert!(large.iter().any(|b| *b != 0) && large[..500] != large[500..]);
        assert_ne!(random_bytes(16), random_bytes(16));
        // Every byte value turns up in 64 KiB of honest output.
        let mut seen = [false; 256];
        for byte in random_bytes(1 << 16) {
            seen[byte as usize] = true;
        }
        assert!(seen.iter().all(|s| *s));
    }

    #[test]
    fn uuids() {
        let id = uuid4();
        assert_eq!(id.len(), 36);
        assert_eq!(id.as_bytes()[14], b'4');
        assert!(matches!(id.as_bytes()[19], b'8' | b'9' | b'a' | b'b'));
        assert_ne!(id, uuid4());
        assert_eq!(
            normalize_uuid("373F228C72F04542A6BCD68E7AA3FEA7").as_deref(),
            Some("373f228c-72f0-4542-a6bc-d68e7aa3fea7")
        );
        assert_eq!(normalize_uuid("not-a-uuid"), None);
        let (early, late) = (uuid7(crate::time::Timestamp(1_000_000)), uuid7(crate::time::Timestamp(2_000_000)));
        assert!(early < late, "version 7 ids sort by time");
        assert_eq!(early.as_bytes()[14], b'7');
        assert_eq!(normalize_uuid(&early).as_deref(), Some(early.as_str()));
    }

    #[test]
    fn jwt_round_trip_and_tampering() {
        let claims = crate::obj! { "sub" => "ada", "exp" => 1_900_000_000i64 };
        let token = jwt_sign(&claims, b"secret");
        assert_eq!(jwt_verify(&token, b"secret").unwrap(), claims);
        assert!(jwt_verify(&token, b"other").is_err());
        let mut forged = token.clone();
        forged.replace_range(forged.len() - 2.., "AA");
        assert!(jwt_verify(&forged, b"secret").is_err());
        // An unsigned token claiming "alg": "none" is refused.
        let none = format!("{}.{}.", base64url_encode(br#"{"alg":"none"}"#), base64url_encode(b"{}"));
        assert!(jwt_verify(&none, b"secret").is_err());
        assert!(jwt_verify("a.b", b"secret").is_err());
        // A token minted by PyJWT for {"sub":"1234567890","name":"John Doe","iat":1516239022}
        // with the key "your-256-bit-secret" (the jwt.io example) verifies.
        let reference = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";
        assert_eq!(jwt_verify(reference, b"your-256-bit-secret").unwrap().str_at("name"), Some("John Doe"));
    }
}
