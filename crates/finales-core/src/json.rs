//! JSON value, parser and writer.
//!
//! Objects keep insertion order. Order matters here: JSON Schema property
//! order drives the order of generated form fields, and the schema crate
//! reproduces the key order of the upstream pydantic output.

use std::collections::{BTreeMap, HashMap};
use std::fmt;

/// An insertion-ordered string-keyed map.
///
/// Small maps are a plain list of entries. Once a map passes
/// [`INDEX_THRESHOLD`] entries it also keeps a hash index from key to
/// position, so that lookups and inserts stay constant-time however many
/// keys a client sends. `remove` keeps the order of the remaining entries
/// and is linear in the size of the map.
#[derive(Clone, Default)]
pub struct Map {
    entries: Vec<(String, Json)>,
    /// Key to position in `entries`; present only for large maps. Boxed so
    /// that the many small maps, and with them every `Json`, stay small.
    #[allow(clippy::box_collection)]
    index: Option<Box<HashMap<String, usize>>>,
}

/// Maps with more entries than this carry a hash index.
const INDEX_THRESHOLD: usize = 24;

impl fmt::Debug for Map {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_map().entries(self.entries.iter().map(|(k, v)| (k, v))).finish()
    }
}

impl Map {
    pub fn new() -> Self {
        Map { entries: Vec::new(), index: None }
    }

    pub fn with_capacity(n: usize) -> Self {
        Map { entries: Vec::with_capacity(n), index: None }
    }

    /// Builds a map from entries whose keys are known to be distinct.
    fn from_distinct(entries: Vec<(String, Json)>) -> Self {
        let mut map = Map { entries, index: None };
        map.reindex();
        map
    }

    /// Rebuilds the index after the positions of entries have changed.
    fn reindex(&mut self) {
        self.index = (self.entries.len() > INDEX_THRESHOLD)
            .then(|| Box::new(self.entries.iter().enumerate().map(|(i, (k, _))| (k.clone(), i)).collect()));
    }

    fn position(&self, key: &str) -> Option<usize> {
        match &self.index {
            Some(index) => index.get(key).copied(),
            None => self.entries.iter().position(|(k, _)| k == key),
        }
    }

    /// Appends an entry whose key is known to be absent.
    fn push(&mut self, key: String, value: Json) -> usize {
        let at = self.entries.len();
        match &mut self.index {
            Some(index) => {
                index.insert(key.clone(), at);
                self.entries.push((key, value));
            }
            None => {
                self.entries.push((key, value));
                if self.entries.len() > INDEX_THRESHOLD {
                    self.reindex();
                }
            }
        }
        at
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn get(&self, key: &str) -> Option<&Json> {
        self.position(key).map(|i| &self.entries[i].1)
    }

    pub fn get_mut(&mut self, key: &str) -> Option<&mut Json> {
        self.position(key).map(|i| &mut self.entries[i].1)
    }

    pub fn contains_key(&self, key: &str) -> bool {
        self.position(key).is_some()
    }

    /// Inserts or replaces. A replaced key keeps its original position.
    pub fn insert(&mut self, key: impl Into<String>, value: Json) -> Option<Json> {
        let key = key.into();
        if let Some(i) = self.position(&key) {
            return Some(std::mem::replace(&mut self.entries[i].1, value));
        }
        self.push(key, value);
        None
    }

    pub fn remove(&mut self, key: &str) -> Option<Json> {
        let idx = self.position(key)?;
        let removed = self.entries.remove(idx).1;
        if let Some(index) = &mut self.index {
            index.remove(key);
            for at in index.values_mut() {
                if *at > idx {
                    *at -= 1;
                }
            }
        }
        Some(removed)
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &Json)> {
        self.entries.iter().map(|(k, v)| (k.as_str(), v))
    }

    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&str, &mut Json)> {
        self.entries.iter_mut().map(|(k, v)| (k.as_str(), v))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.entries.iter().map(|(k, _)| k.as_str())
    }

    pub fn values(&self) -> impl Iterator<Item = &Json> {
        self.entries.iter().map(|(_, v)| v)
    }

    /// Returns the value for `key`, inserting `make()` first if it is absent.
    pub fn get_or_insert_with(&mut self, key: &str, make: impl FnOnce() -> Json) -> &mut Json {
        let idx = match self.position(key) {
            Some(i) => i,
            None => self.push(key.to_string(), make()),
        };
        &mut self.entries[idx].1
    }

    pub fn sort_keys(&mut self) {
        self.entries.sort_by(|a, b| a.0.cmp(&b.0));
        self.reindex();
    }

    /// Copies every entry of `other` into `self`, replacing existing keys.
    pub fn merge(&mut self, other: &Map) {
        for (k, v) in other.iter() {
            self.insert(k, v.clone());
        }
    }
}

impl std::ops::Index<&str> for Map {
    type Output = Json;
    /// Missing keys read as `null`.
    fn index(&self, key: &str) -> &Json {
        self.get(key).unwrap_or(&NULL)
    }
}

impl PartialEq for Map {
    fn eq(&self, other: &Map) -> bool {
        self.len() == other.len() && self.iter().all(|(k, v)| other.get(k) == Some(v))
    }
}

impl FromIterator<(String, Json)> for Map {
    fn from_iter<I: IntoIterator<Item = (String, Json)>>(iter: I) -> Self {
        let mut m = Map::new();
        for (k, v) in iter {
            m.insert(k, v);
        }
        m
    }
}

impl IntoIterator for Map {
    type Item = (String, Json);
    type IntoIter = std::vec::IntoIter<(String, Json)>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

/// A JSON value. Integers and floats are kept apart so that identifiers and
/// counters survive a round trip unchanged; they compare equal when they
/// denote the same number, as JSON Schema requires.
#[derive(Clone, Debug, Default)]
pub enum Json {
    #[default]
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Str(String),
    Arr(Vec<Json>),
    Obj(Map),
}

static NULL: Json = Json::Null;

impl PartialEq for Json {
    fn eq(&self, other: &Json) -> bool {
        match (self, other) {
            (Json::Null, Json::Null) => true,
            (Json::Bool(a), Json::Bool(b)) => a == b,
            (Json::Int(a), Json::Int(b)) => a == b,
            (Json::Float(a), Json::Float(b)) => a == b,
            (Json::Int(a), Json::Float(b)) | (Json::Float(b), Json::Int(a)) => (*a as f64) == *b,
            (Json::Str(a), Json::Str(b)) => a == b,
            (Json::Arr(a), Json::Arr(b)) => a == b,
            (Json::Obj(a), Json::Obj(b)) => a == b,
            _ => false,
        }
    }
}

impl Json {
    pub fn object() -> Json {
        Json::Obj(Map::new())
    }

    pub fn parse(text: &str) -> Result<Json, ParseError> {
        let mut p = Parser { src: text.as_bytes(), pos: 0, depth: 0 };
        p.skip_ws();
        let v = p.value()?;
        p.skip_ws();
        if p.pos != p.src.len() {
            return Err(p.err("unexpected trailing characters"));
        }
        Ok(v)
    }

    pub fn parse_bytes(bytes: &[u8]) -> Result<Json, ParseError> {
        let text = std::str::from_utf8(bytes).map_err(|e| ParseError {
            line: 0,
            column: 0,
            message: format!("invalid UTF-8 at byte {}", e.valid_up_to()),
        })?;
        Json::parse(text.strip_prefix('\u{feff}').unwrap_or(text))
    }

    /// The JSON Schema type name of this value.
    /// A hash that is the same for values that compare equal (so `1` and
    /// `1.0` agree, and objects regardless of key order). It lets callers
    /// find duplicates in a list without comparing every pair.
    pub fn fingerprint(&self, state: &std::collections::hash_map::RandomState) -> u64 {
        use std::hash::{BuildHasher, Hash, Hasher};
        let mut h = state.build_hasher();
        match self {
            Json::Null => h.write_u8(0),
            Json::Bool(b) => {
                h.write_u8(1);
                h.write_u8(*b as u8);
            }
            Json::Int(_) | Json::Float(_) => {
                h.write_u8(2);
                // Integers and floats that denote the same number are equal.
                let x = self.as_f64().unwrap_or(0.0);
                h.write_u64(if x == 0.0 { 0 } else { x.to_bits() });
            }
            Json::Str(s) => {
                h.write_u8(3);
                s.hash(&mut h);
            }
            Json::Arr(items) => {
                h.write_u8(4);
                h.write_usize(items.len());
                for item in items {
                    h.write_u64(item.fingerprint(state));
                }
            }
            Json::Obj(map) => {
                h.write_u8(5);
                h.write_usize(map.len());
                let mut sum = 0u64;
                for (k, v) in map.iter() {
                    let mut entry = state.build_hasher();
                    k.hash(&mut entry);
                    entry.write_u64(v.fingerprint(state));
                    sum = sum.wrapping_add(entry.finish());
                }
                h.write_u64(sum);
            }
        }
        h.finish()
    }

    pub fn type_name(&self) -> &'static str {
        match self {
            Json::Null => "null",
            Json::Bool(_) => "boolean",
            Json::Int(_) => "integer",
            Json::Float(_) => "number",
            Json::Str(_) => "string",
            Json::Arr(_) => "array",
            Json::Obj(_) => "object",
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Json::Null)
    }

    pub fn is_number(&self) -> bool {
        matches!(self, Json::Int(_) | Json::Float(_))
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(b) => Some(*b),
            _ => None,
        }
    }

    /// The value as an integer. Floats with no fractional part qualify.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Json::Int(i) => Some(*i),
            Json::Float(f) if f.fract() == 0.0 && f.abs() < 9.0e18 => Some(*f as i64),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Json::Int(i) => Some(*i as f64),
            Json::Float(f) => Some(*f),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&Vec<Json>> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_array_mut(&mut self) -> Option<&mut Vec<Json>> {
        match self {
            Json::Arr(a) => Some(a),
            _ => None,
        }
    }

    pub fn as_object(&self) -> Option<&Map> {
        match self {
            Json::Obj(m) => Some(m),
            _ => None,
        }
    }

    pub fn as_object_mut(&mut self) -> Option<&mut Map> {
        match self {
            Json::Obj(m) => Some(m),
            _ => None,
        }
    }

    /// Object member lookup. `None` for non-objects and missing keys.
    pub fn get(&self, key: &str) -> Option<&Json> {
        self.as_object().and_then(|m| m.get(key))
    }

    pub fn str_at(&self, key: &str) -> Option<&str> {
        self.get(key).and_then(Json::as_str)
    }

    /// Resolves an RFC 6901 JSON pointer such as `/a/0/b`.
    pub fn pointer(&self, pointer: &str) -> Option<&Json> {
        if pointer.is_empty() {
            return Some(self);
        }
        let mut cur = self;
        for raw in pointer.strip_prefix('/')?.split('/') {
            let token = raw.replace("~1", "/").replace("~0", "~");
            cur = match cur {
                Json::Obj(m) => m.get(&token)?,
                Json::Arr(a) => a.get(token.parse::<usize>().ok()?)?,
                _ => return None,
            };
        }
        Some(cur)
    }

    /// Decodes the member `key`. A missing key is treated as `null`, which
    /// lets `Option<T>` fields be absent.
    pub fn field<T: FromJson>(&self, key: &str) -> Result<T, JsonError> {
        match self {
            Json::Obj(m) => match m.get(key) {
                Some(v) => T::from_json(v).map_err(|e| e.at(key)),
                None => T::from_json(&Json::Null).map_err(|_| JsonError::new("missing required field").at(key)),
            },
            other => Err(JsonError::new(format!("expected object, got {}", other.type_name()))),
        }
    }

    pub fn to_compact(&self) -> String {
        let mut out = String::new();
        write_value(&mut out, self, None, 0);
        out
    }

    pub fn to_pretty(&self) -> String {
        let mut out = String::new();
        write_value(&mut out, self, Some(2), 0);
        out
    }
}

impl fmt::Display for Json {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_compact())
    }
}

impl std::ops::Index<&str> for Json {
    type Output = Json;
    fn index(&self, key: &str) -> &Json {
        self.get(key).unwrap_or(&NULL)
    }
}

impl std::ops::Index<usize> for Json {
    type Output = Json;
    fn index(&self, idx: usize) -> &Json {
        self.as_array().and_then(|a| a.get(idx)).unwrap_or(&NULL)
    }
}

// ---------------------------------------------------------------- writing

fn write_value(out: &mut String, v: &Json, indent: Option<usize>, level: usize) {
    match v {
        Json::Null => out.push_str("null"),
        Json::Bool(true) => out.push_str("true"),
        Json::Bool(false) => out.push_str("false"),
        Json::Int(i) => out.push_str(&i.to_string()),
        Json::Float(f) => {
            if f.is_finite() {
                // `{:?}` gives the shortest text that round-trips and always
                // contains '.' or 'e', so the value reads back as a float.
                out.push_str(&format!("{f:?}"));
            } else {
                out.push_str("null");
            }
        }
        Json::Str(s) => write_string(out, s),
        Json::Arr(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, indent, level + 1);
                write_value(out, item, indent, level + 1);
            }
            newline(out, indent, level);
            out.push(']');
        }
        Json::Obj(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, val)) in map.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                newline(out, indent, level + 1);
                write_string(out, k);
                out.push(':');
                if indent.is_some() {
                    out.push(' ');
                }
                write_value(out, val, indent, level + 1);
            }
            newline(out, indent, level);
            out.push('}');
        }
    }
}

fn newline(out: &mut String, indent: Option<usize>, level: usize) {
    if let Some(width) = indent {
        out.push('\n');
        for _ in 0..width * level {
            out.push(' ');
        }
    }
}

pub(crate) fn write_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
}

// ---------------------------------------------------------------- parsing

#[derive(Clone, Debug, PartialEq)]
pub struct ParseError {
    pub line: usize,
    pub column: usize,
    pub message: String,
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.line == 0 {
            write!(f, "invalid JSON: {}", self.message)
        } else {
            write!(f, "invalid JSON at line {}, column {}: {}", self.line, self.column, self.message)
        }
    }
}

impl std::error::Error for ParseError {}

const MAX_DEPTH: usize = 256;

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
    depth: usize,
}

impl Parser<'_> {
    fn err(&self, message: &str) -> ParseError {
        let upto = &self.src[..self.pos.min(self.src.len())];
        let line = upto.iter().filter(|b| **b == b'\n').count() + 1;
        let column = upto.iter().rev().take_while(|b| **b != b'\n').count() + 1;
        ParseError { line, column, message: message.to_string() }
    }

    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }

    fn skip_ws(&mut self) {
        while let Some(b' ' | b'\t' | b'\n' | b'\r') = self.peek() {
            self.pos += 1;
        }
    }

    fn value(&mut self) -> Result<Json, ParseError> {
        match self.peek() {
            None => Err(self.err("unexpected end of input")),
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => Ok(Json::Str(self.string()?)),
            Some(b't') => self.literal("true", Json::Bool(true)),
            Some(b'f') => self.literal("false", Json::Bool(false)),
            Some(b'n') => self.literal("null", Json::Null),
            Some(b'-' | b'0'..=b'9') => self.number(),
            Some(_) => Err(self.err("unexpected character")),
        }
    }

    fn literal(&mut self, word: &str, value: Json) -> Result<Json, ParseError> {
        if self.src[self.pos..].starts_with(word.as_bytes()) {
            self.pos += word.len();
            Ok(value)
        } else {
            Err(self.err("unexpected character"))
        }
    }

    fn number(&mut self) -> Result<Json, ParseError> {
        let start = self.pos;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        match self.peek() {
            Some(b'0') => self.pos += 1,
            Some(b'1'..=b'9') => {
                while let Some(b'0'..=b'9') = self.peek() {
                    self.pos += 1;
                }
            }
            _ => return Err(self.err("invalid number")),
        }
        let mut integral = true;
        if self.peek() == Some(b'.') {
            integral = false;
            self.pos += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err("invalid number: digits expected after '.'"));
            }
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
        }
        if let Some(b'e' | b'E') = self.peek() {
            integral = false;
            self.pos += 1;
            if let Some(b'+' | b'-') = self.peek() {
                self.pos += 1;
            }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err("invalid number: digits expected in exponent"));
            }
            while let Some(b'0'..=b'9') = self.peek() {
                self.pos += 1;
            }
        }
        // The slice is ASCII by construction.
        let text = std::str::from_utf8(&self.src[start..self.pos]).unwrap_or("0");
        if integral {
            if let Ok(i) = text.parse::<i64>() {
                return Ok(Json::Int(i));
            }
        }
        text.parse::<f64>().map(Json::Float).map_err(|_| self.err("invalid number"))
    }

    fn hex4(&mut self) -> Result<u32, ParseError> {
        if self.pos + 4 > self.src.len() {
            return Err(self.err("truncated \\u escape"));
        }
        let text =
            std::str::from_utf8(&self.src[self.pos..self.pos + 4]).map_err(|_| self.err("invalid \\u escape"))?;
        let code = u32::from_str_radix(text, 16).map_err(|_| self.err("invalid \\u escape"))?;
        self.pos += 4;
        Ok(code)
    }

    fn string(&mut self) -> Result<String, ParseError> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        loop {
            let start = self.pos;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            // Input is a &str, and we only stop at ASCII bytes, so the run
            // between `start` and `pos` is valid UTF-8.
            out.push_str(std::str::from_utf8(&self.src[start..self.pos]).unwrap_or(""));
            match self.peek() {
                None => return Err(self.err("unterminated string")),
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    let esc = self.peek().ok_or_else(|| self.err("unterminated escape"))?;
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{08}'),
                        b'f' => out.push('\u{0c}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hi = self.hex4()?;
                            let code = if (0xD800..0xDC00).contains(&hi) && self.src[self.pos..].starts_with(b"\\u") {
                                let save = self.pos;
                                self.pos += 2;
                                let lo = self.hex4()?;
                                if (0xDC00..0xE000).contains(&lo) {
                                    0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00)
                                } else {
                                    self.pos = save;
                                    hi
                                }
                            } else {
                                hi
                            };
                            out.push(char::from_u32(code).unwrap_or('\u{fffd}'));
                        }
                        _ => return Err(self.err("invalid escape sequence")),
                    }
                }
                Some(_) => return Err(self.err("control character in string")),
            }
        }
    }

    fn enter(&mut self) -> Result<(), ParseError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err("document is nested too deeply"));
        }
        Ok(())
    }

    fn array(&mut self) -> Result<Json, ParseError> {
        self.enter()?;
        self.pos += 1;
        let mut items = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Json::Arr(items));
        }
        loop {
            self.skip_ws();
            items.push(self.value()?);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Json::Arr(items));
                }
                _ => return Err(self.err("expected ',' or ']'")),
            }
        }
    }

    fn object(&mut self) -> Result<Json, ParseError> {
        self.enter()?;
        self.pos += 1;
        let mut entries: Vec<(String, Json)> = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Json::Obj(Map::new()));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(self.err("expected a string key"));
            }
            let key = self.string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(self.err("expected ':'"));
            }
            self.pos += 1;
            self.skip_ws();
            let value = self.value()?;
            entries.push((key, value));
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    self.depth -= 1;
                    return Ok(Json::Obj(dedupe(entries)));
                }
                _ => return Err(self.err("expected ',' or '}'")),
            }
        }
    }
}

/// Builds a map from parsed entries; for duplicate keys the last one wins.
/// Done after the fact so that parsing a large object stays linear.
fn dedupe(entries: Vec<(String, Json)>) -> Map {
    let mut seen: BTreeMap<&str, usize> = BTreeMap::new();
    let mut duplicate = false;
    for (i, (k, _)) in entries.iter().enumerate() {
        if seen.insert(k.as_str(), i).is_some() {
            duplicate = true;
        }
    }
    if !duplicate {
        drop(seen);
        return Map::from_distinct(entries);
    }
    let keep: Vec<bool> = entries.iter().enumerate().map(|(i, (k, _))| seen.get(k.as_str()) == Some(&i)).collect();
    Map::from_distinct(entries.into_iter().zip(keep).filter(|(_, k)| *k).map(|(e, _)| e).collect())
}

// ------------------------------------------------------------ conversions

/// A decoding error with the path to the offending value.
#[derive(Clone, Debug, PartialEq)]
pub struct JsonError {
    pub path: Vec<String>,
    pub message: String,
}

impl JsonError {
    pub fn new(message: impl Into<String>) -> Self {
        JsonError { path: Vec::new(), message: message.into() }
    }

    /// Prefixes the error path with `segment`.
    pub fn at(mut self, segment: impl ToString) -> Self {
        self.path.insert(0, segment.to_string());
        self
    }
}

impl fmt::Display for JsonError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path.join("."), self.message)
        }
    }
}

impl std::error::Error for JsonError {}

pub trait ToJson {
    fn to_json(&self) -> Json;
}

pub trait FromJson: Sized {
    fn from_json(value: &Json) -> Result<Self, JsonError>;
}

fn expected<T>(what: &str, got: &Json) -> Result<T, JsonError> {
    Err(JsonError::new(format!("expected {what}, got {}", got.type_name())))
}

impl ToJson for Json {
    fn to_json(&self) -> Json {
        self.clone()
    }
}

impl FromJson for Json {
    fn from_json(value: &Json) -> Result<Self, JsonError> {
        Ok(value.clone())
    }
}

impl ToJson for Map {
    fn to_json(&self) -> Json {
        Json::Obj(self.clone())
    }
}

impl FromJson for Map {
    fn from_json(value: &Json) -> Result<Self, JsonError> {
        match value {
            Json::Obj(m) => Ok(m.clone()),
            other => expected("object", other),
        }
    }
}

impl ToJson for bool {
    fn to_json(&self) -> Json {
        Json::Bool(*self)
    }
}

impl FromJson for bool {
    fn from_json(value: &Json) -> Result<Self, JsonError> {
        value.as_bool().map_or_else(|| expected("boolean", value), Ok)
    }
}

macro_rules! int_conversions {
    ($($t:ty),*) => {$(
        impl ToJson for $t {
            fn to_json(&self) -> Json {
                match i64::try_from(*self) {
                    Ok(i) => Json::Int(i),
                    Err(_) => Json::Float(*self as f64),
                }
            }
        }
        impl FromJson for $t {
            fn from_json(value: &Json) -> Result<Self, JsonError> {
                match value.as_i64() {
                    Some(i) => <$t>::try_from(i)
                        .map_err(|_| JsonError::new(format!("integer {i} is out of range"))),
                    None => expected("integer", value),
                }
            }
        }
    )*};
}
int_conversions!(i64, i32, u32, u64, usize, u16, u8);

impl ToJson for f64 {
    fn to_json(&self) -> Json {
        Json::Float(*self)
    }
}

impl FromJson for f64 {
    fn from_json(value: &Json) -> Result<Self, JsonError> {
        value.as_f64().map_or_else(|| expected("number", value), Ok)
    }
}

impl ToJson for str {
    fn to_json(&self) -> Json {
        Json::Str(self.to_string())
    }
}

impl ToJson for String {
    fn to_json(&self) -> Json {
        Json::Str(self.clone())
    }
}

impl FromJson for String {
    fn from_json(value: &Json) -> Result<Self, JsonError> {
        value.as_str().map(str::to_string).map_or_else(|| expected("string", value), Ok)
    }
}

impl<T: ToJson + ?Sized> ToJson for &T {
    fn to_json(&self) -> Json {
        (**self).to_json()
    }
}

impl<T: ToJson> ToJson for Box<T> {
    fn to_json(&self) -> Json {
        (**self).to_json()
    }
}

impl<T: FromJson> FromJson for Box<T> {
    fn from_json(value: &Json) -> Result<Self, JsonError> {
        T::from_json(value).map(Box::new)
    }
}

impl<T: ToJson> ToJson for Option<T> {
    fn to_json(&self) -> Json {
        self.as_ref().map_or(Json::Null, ToJson::to_json)
    }
}

impl<T: FromJson> FromJson for Option<T> {
    fn from_json(value: &Json) -> Result<Self, JsonError> {
        if value.is_null() {
            Ok(None)
        } else {
            T::from_json(value).map(Some)
        }
    }
}

impl<T: ToJson> ToJson for Vec<T> {
    fn to_json(&self) -> Json {
        Json::Arr(self.iter().map(ToJson::to_json).collect())
    }
}

impl<T: ToJson> ToJson for [T] {
    fn to_json(&self) -> Json {
        Json::Arr(self.iter().map(ToJson::to_json).collect())
    }
}

impl<T: FromJson> FromJson for Vec<T> {
    fn from_json(value: &Json) -> Result<Self, JsonError> {
        match value {
            Json::Arr(items) => {
                items.iter().enumerate().map(|(i, item)| T::from_json(item).map_err(|e| e.at(i))).collect()
            }
            other => expected("array", other),
        }
    }
}

impl<T: ToJson> ToJson for BTreeMap<String, T> {
    fn to_json(&self) -> Json {
        Json::Obj(self.iter().map(|(k, v)| (k.clone(), v.to_json())).collect())
    }
}

impl<T: FromJson> FromJson for BTreeMap<String, T> {
    fn from_json(value: &Json) -> Result<Self, JsonError> {
        match value {
            Json::Obj(m) => m.iter().map(|(k, v)| Ok((k.to_string(), T::from_json(v).map_err(|e| e.at(k))?))).collect(),
            other => expected("object", other),
        }
    }
}

impl<A: ToJson, B: ToJson> ToJson for (A, B) {
    fn to_json(&self) -> Json {
        Json::Arr(vec![self.0.to_json(), self.1.to_json()])
    }
}

impl<A: FromJson, B: FromJson> FromJson for (A, B) {
    fn from_json(value: &Json) -> Result<Self, JsonError> {
        match value.as_array().map(Vec::as_slice) {
            Some([a, b]) => Ok((A::from_json(a).map_err(|e| e.at(0))?, B::from_json(b).map_err(|e| e.at(1))?)),
            _ => Err(JsonError::new("expected an array of two items")),
        }
    }
}

impl From<bool> for Json {
    fn from(v: bool) -> Json {
        Json::Bool(v)
    }
}

impl From<i64> for Json {
    fn from(v: i64) -> Json {
        Json::Int(v)
    }
}

impl From<f64> for Json {
    fn from(v: f64) -> Json {
        Json::Float(v)
    }
}

impl From<&str> for Json {
    fn from(v: &str) -> Json {
        Json::Str(v.to_string())
    }
}

impl From<String> for Json {
    fn from(v: String) -> Json {
        Json::Str(v)
    }
}

impl From<Map> for Json {
    fn from(v: Map) -> Json {
        Json::Obj(v)
    }
}

impl From<Vec<Json>> for Json {
    fn from(v: Vec<Json>) -> Json {
        Json::Arr(v)
    }
}

/// Builds a [`Json::Obj`] from `key => value` pairs. Values may be anything
/// implementing [`ToJson`].
#[macro_export]
macro_rules! obj {
    ($($key:expr => $value:expr),* $(,)?) => {{
        #[allow(unused_mut)]
        let mut map = $crate::json::Map::new();
        $( map.insert($key, $crate::json::ToJson::to_json(&$value)); )*
        $crate::json::Json::Obj(map)
    }};
}

/// Builds a [`Json::Arr`] from values implementing [`ToJson`].
#[macro_export]
macro_rules! arr {
    ($($value:expr),* $(,)?) => {
        $crate::json::Json::Arr(vec![ $( $crate::json::ToJson::to_json(&$value) ),* ])
    };
}

/// Declares a struct together with its JSON encoding and decoding.
///
/// ```ignore
/// json_struct! {
///     #[derive(Clone, Debug)]
///     pub struct User {
///         pub name: String,
///         pub kind as "type": String,   // JSON key differs from the field
///         pub active: bool = true,       // default when absent or null
///     }
/// }
/// ```
#[macro_export]
macro_rules! json_struct {
    (
        $(#[$meta:meta])*
        $vis:vis struct $name:ident {
            $(
                $(#[$fmeta:meta])*
                $fvis:vis $field:ident $(as $key:literal)? : $ty:ty $(= $default:expr)?
            ),* $(,)?
        }
    ) => {
        $(#[$meta])*
        $vis struct $name {
            $( $(#[$fmeta])* $fvis $field: $ty, )*
        }

        impl $crate::json::ToJson for $name {
            fn to_json(&self) -> $crate::json::Json {
                let mut map = $crate::json::Map::new();
                $(
                    map.insert(
                        $crate::json_struct!(@key $field $($key)?),
                        $crate::json::ToJson::to_json(&self.$field),
                    );
                )*
                $crate::json::Json::Obj(map)
            }
        }

        impl $crate::json::FromJson for $name {
            fn from_json(value: &$crate::json::Json) -> Result<Self, $crate::json::JsonError> {
                if value.as_object().is_none() {
                    return Err($crate::json::JsonError::new(format!(
                        "expected object, got {}",
                        value.type_name()
                    )));
                }
                Ok($name {
                    $(
                        $field: $crate::json_struct!(
                            @get value, $crate::json_struct!(@key $field $($key)?), $ty $(, $default)?
                        ),
                    )*
                })
            }
        }
    };
    (@key $field:ident) => { stringify!($field) };
    (@key $field:ident $key:literal) => { $key };
    (@get $value:ident, $key:expr, $ty:ty) => { $value.field::<$ty>($key)? };
    (@get $value:ident, $key:expr, $ty:ty, $default:expr) => {
        match $value.get($key) {
            None | Some($crate::json::Json::Null) => $default,
            Some(found) => <$ty as $crate::json::FromJson>::from_json(found)
                .map_err(|e| e.at($key))?,
        }
    };
}

/// Declares a fieldless enum that is encoded as a JSON string.
#[macro_export]
macro_rules! json_enum {
    (
        $(#[$meta:meta])*
        $vis:vis enum $name:ident { $( $variant:ident = $text:literal ),* $(,)? }
    ) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        $vis enum $name { $( $variant ),* }

        impl $name {
            pub const ALL: &'static [$name] = &[ $( $name::$variant ),* ];

            pub fn as_str(&self) -> &'static str {
                match self { $( $name::$variant => $text ),* }
            }

            pub fn parse(text: &str) -> Option<Self> {
                match text { $( $text => Some($name::$variant), )* _ => None }
            }
        }

        impl std::fmt::Display for $name {
            fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str(self.as_str())
            }
        }

        impl $crate::json::ToJson for $name {
            fn to_json(&self) -> $crate::json::Json {
                $crate::json::Json::Str(self.as_str().to_string())
            }
        }

        impl $crate::json::FromJson for $name {
            fn from_json(value: &$crate::json::Json) -> Result<Self, $crate::json::JsonError> {
                value.as_str().and_then($name::parse).ok_or_else(|| {
                    let allowed: Vec<&str> = $name::ALL.iter().map(|v| v.as_str()).collect();
                    $crate::json::JsonError::new(format!("expected one of: {}", allowed.join(", ")))
                })
            }
        }
    };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scalars_and_keeps_integers_apart_from_floats() {
        assert_eq!(Json::parse("null").unwrap(), Json::Null);
        assert!(matches!(Json::parse("42").unwrap(), Json::Int(42)));
        assert!(matches!(Json::parse("-0.5e1").unwrap(), Json::Float(f) if f == -5.0));
        assert!(matches!(Json::parse("12345678901234567890").unwrap(), Json::Float(_)));
        assert_eq!(Json::parse("1").unwrap(), Json::parse("1.0").unwrap());
    }

    #[test]
    fn rejects_malformed_documents() {
        for bad in ["", "{", "[1,]", "{\"a\":}", "01", "1.", "\"\u{1}\"", "tru", "[1] x", "{'a':1}"] {
            assert!(Json::parse(bad).is_err(), "should reject {bad:?}");
        }
        let deep = "[".repeat(300) + &"]".repeat(300);
        assert!(Json::parse(&deep).is_err());
    }

    #[test]
    fn decodes_escapes_and_surrogate_pairs() {
        let v = Json::parse(r#""a\né😀\/""#).unwrap();
        assert_eq!(v.as_str(), Some("a\né😀/"));
    }

    #[test]
    fn objects_keep_insertion_order_and_last_duplicate_wins() {
        let v = Json::parse(r#"{"b":1,"a":2,"b":3}"#).unwrap();
        assert_eq!(v.to_compact(), r#"{"a":2,"b":3}"#);
        let w = Json::parse(r#"{"z":1,"a":{"y":true,"x":[]}}"#).unwrap();
        assert_eq!(w.to_compact(), r#"{"z":1,"a":{"y":true,"x":[]}}"#);
    }

    #[test]
    fn object_equality_ignores_key_order() {
        assert_eq!(Json::parse(r#"{"a":1,"b":2}"#).unwrap(), Json::parse(r#"{"b":2,"a":1}"#).unwrap());
    }

    #[test]
    fn writer_round_trips() {
        let text = r#"{"s":"q\"\\\n","n":[1,2.5,-3e-7,1e300],"o":{},"a":[],"t":true,"z":null}"#;
        let v = Json::parse(text).unwrap();
        assert_eq!(Json::parse(&v.to_compact()).unwrap(), v);
        assert_eq!(Json::parse(&v.to_pretty()).unwrap(), v);
        assert_eq!(Json::Float(298.0).to_compact(), "298.0");
        assert_eq!(Json::Float(f64::NAN).to_compact(), "null");
    }

    #[test]
    fn pointer_and_index() {
        let v = Json::parse(r#"{"a":[{"b/c":7}]}"#).unwrap();
        assert_eq!(v.pointer("/a/0/b~1c"), Some(&Json::Int(7)));
        assert_eq!(v["a"][0]["b/c"], Json::Int(7));
        assert!(v["missing"]["deeper"].is_null());
    }

    json_struct! {
        #[derive(Clone, Debug, PartialEq)]
        struct Sample {
            name: String,
            kind as "type": String,
            count: Option<i64>,
            tags: Vec<String> = Vec::new(),
            active: bool = true,
        }
    }

    json_enum! {
        enum Colour { Red = "red", Blue = "blue" }
    }

    #[test]
    fn struct_macro_encodes_decodes_and_reports_paths() {
        let v = Json::parse(r#"{"name":"a","type":"t"}"#).unwrap();
        let s = Sample::from_json(&v).unwrap();
        assert_eq!(s.kind, "t");
        assert_eq!(s.count, None);
        assert!(s.active);
        assert_eq!(Sample::from_json(&s.to_json()).unwrap(), s);

        let err = Sample::from_json(&Json::parse(r#"{"name":"a"}"#).unwrap()).unwrap_err();
        assert_eq!(err.to_string(), "type: missing required field");
        let err = Sample::from_json(&Json::parse(r#"{"name":"a","type":"t","tags":[1]}"#).unwrap()).unwrap_err();
        assert_eq!(err.to_string(), "tags.0: expected string, got integer");
    }

    #[test]
    fn enum_macro() {
        assert_eq!(Colour::Red.to_json(), Json::from("red"));
        assert_eq!(Colour::from_json(&Json::from("blue")).unwrap(), Colour::Blue);
        assert!(Colour::from_json(&Json::from("green")).unwrap_err().to_string().contains("red, blue"));
    }

    #[test]
    fn large_maps_stay_fast_and_ordered() {
        // 200,000 keys: with a linear scan per insert this takes minutes.
        let n = 200_000;
        let mut map = Map::new();
        for i in 0..n {
            assert!(map.insert(format!("k{i}"), Json::Int(i)).is_none());
        }
        assert_eq!(map.len(), n as usize);
        for i in (0..n).step_by(7) {
            assert_eq!(map.get(&format!("k{i}")), Some(&Json::Int(i)));
        }
        assert!(map.get("absent").is_none());
        // Replacing keeps the position; the order is still that of insertion.
        assert_eq!(map.insert("k5", Json::Int(-5)), Some(Json::Int(5)));
        assert_eq!(map.iter().nth(5), Some(("k5", &Json::Int(-5))));
        assert_eq!(map.clone(), map);
        // Removal keeps the order and the index in step.
        assert_eq!(map.remove("k1"), Some(Json::Int(1)));
        assert!(!map.contains_key("k1"));
        assert_eq!(map.iter().nth(1), Some(("k2", &Json::Int(2))));
        assert_eq!(map.get("k199999"), Some(&Json::Int(199_999)));
        *map.get_or_insert_with("fresh", || Json::Int(0)) = Json::Int(1);
        assert_eq!(map["fresh"], Json::Int(1));
        assert_eq!(map.keys().last(), Some("fresh"));
        map.sort_keys();
        assert_eq!(map.keys().next(), Some("fresh"));
        assert_eq!(map.get("k100"), Some(&Json::Int(100)));
        assert_eq!(map.get_mut("k2").map(std::mem::take), Some(Json::Int(2)));

        // Parsing: duplicates still resolve to the last value, in place.
        let mut text = String::from("{");
        for i in 0..n {
            text.push_str(&format!("\"k{i}\":{i},"));
        }
        text.push_str("\"k3\":true}");
        let parsed = Json::parse(&text).unwrap();
        assert_eq!(parsed.as_object().unwrap().len(), n as usize);
        assert_eq!(parsed["k3"], Json::Bool(true));
        assert_eq!(parsed["k199999"], Json::Int(199_999));
    }

    #[test]
    fn small_maps_behave_the_same_around_the_index_threshold() {
        for size in [0, 1, INDEX_THRESHOLD - 1, INDEX_THRESHOLD, INDEX_THRESHOLD + 1, INDEX_THRESHOLD + 5] {
            let mut map: Map = (0..size).map(|i| (format!("k{i}"), Json::Int(i as i64))).collect();
            assert_eq!(map.len(), size);
            for i in 0..size {
                assert_eq!(map.get(&format!("k{i}")), Some(&Json::Int(i as i64)), "size {size}");
            }
            // Remove from the middle so that later positions shift.
            for i in (0..size).rev().step_by(2).chain((0..size).rev().skip(1).step_by(2)) {
                let key = format!("k{i}");
                assert!(map.remove(&key).is_some());
                assert!(map.get(&key).is_none());
                assert!(map.keys().all(|k| map.get(k).is_some()), "size {size}");
            }
        }
    }

    #[test]
    fn the_index_does_not_make_values_larger() {
        assert!(std::mem::size_of::<Json>() <= 40, "{}", std::mem::size_of::<Json>());
    }

    #[test]
    fn fingerprints_agree_with_equality() {
        let state = std::collections::hash_map::RandomState::new();
        let print = |text: &str| Json::parse(text).unwrap().fingerprint(&state);
        assert_eq!(print("1"), print("1.0"));
        assert_eq!(print(r#"{"a":1,"b":[2,"x"]}"#), print(r#"{"b":[2.0,"x"],"a":1}"#));
        assert_ne!(print("[1,2]"), print("[2,1]"));
        assert_ne!(print(r#""1""#), print("1"));
        assert_ne!(print("null"), print("false"));
    }

    #[test]
    fn obj_and_arr_macros() {
        let v = obj! { "a" => 1, "b" => "x", "c" => arr![true, 2.5], "d" => None::<i64> };
        assert_eq!(v.to_compact(), r#"{"a":1,"b":"x","c":[true,2.5],"d":null}"#);
    }
}
