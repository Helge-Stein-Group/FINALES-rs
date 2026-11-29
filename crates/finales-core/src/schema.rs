//! JSON Schema validation.
//!
//! Implements the validation vocabulary that capability schemas and forms
//! use in practice: the draft 2020-12 keywords plus the draft-07 spellings
//! (`definitions`, array-form `items`, `additionalItems`). References are
//! resolved within the document (`#`, `#/$defs/Name`, any JSON pointer).
//! `format` is treated as an annotation, as the specification allows, and
//! unknown keywords such as the FINALES `unit` are ignored.
//!
//! Schemas come from users as well as from administrators, so the work of
//! one validation is bounded: a budget of sub-schema checks that grows with
//! the size of the instance (see [`validate`]), one shared step budget for
//! all patterns, a nesting limit, and a reference that leads back to itself
//! at the same place in the instance is reported instead of followed.

use crate::json::{Json, Map};
use crate::regex::{self, Regex};
use std::collections::HashMap;
use std::fmt;

/// One reason an instance does not satisfy a schema.
#[derive(Clone, Debug, PartialEq)]
pub struct Violation {
    /// JSON pointer to the offending value; empty for the root.
    pub path: String,
    /// The schema keyword that failed.
    pub keyword: &'static str,
    pub message: String,
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.path.is_empty() {
            f.write_str(&self.message)
        } else {
            write!(f, "{}: {}", self.path, self.message)
        }
    }
}

/// Sub-schema checks every validation may make ...
const BASE_WORK: usize = 250_000;
/// ... plus this many per value in the instance ...
const WORK_PER_VALUE: usize = 8;
/// ... up to this many in total.
const MAX_WORK: usize = 20_000_000;
/// Pattern steps every validation may take, plus [`PATTERN_STEPS_PER_BYTE`]
/// per byte of text in the instance.
const BASE_PATTERN_STEPS: usize = 2_000_000;
const PATTERN_STEPS_PER_BYTE: usize = 32;
/// Violations kept per list; a value that is wrong in more places than this
/// is no better described by naming them all.
const MAX_VIOLATIONS: usize = 1000;

/// The number of values in `v` and the bytes of text (strings and keys).
fn measure(v: &Json) -> (usize, usize) {
    match v {
        Json::Str(s) => (1, s.len()),
        Json::Arr(items) => items.iter().map(measure).fold((1, 0), |a, b| (a.0 + b.0, a.1 + b.1)),
        Json::Obj(map) => {
            map.iter().map(|(k, v)| (k.len(), measure(v))).fold((1, 0), |a, (k, b)| (a.0 + b.0, a.1 + b.1 + k))
        }
        _ => (1, 0),
    }
}

/// Validates `instance` against `schema`, returning every violation found
/// (at most 1000 of them).
///
/// The work is bounded. A schema can ask for far more checks than it has
/// keywords, for instance by referring to itself twice from an `allOf`.
/// Every check of a value against a sub-schema is counted; the allowance is
/// 250,000 plus 8 per value in the instance, at most 20 million. When it is
/// used up the result is a single violation with the keyword `budget`.
pub fn validate(schema: &Json, instance: &Json) -> Result<(), Vec<Violation>> {
    let (values, bytes) = measure(instance);
    let mut ctx = Ctx {
        root: schema,
        out: Vec::new(),
        depth: 0,
        work: BASE_WORK.saturating_add(values.saturating_mul(WORK_PER_VALUE)).min(MAX_WORK),
        pattern_steps: BASE_PATTERN_STEPS.saturating_add(bytes.saturating_mul(PATTERN_STEPS_PER_BYTE)),
        exhausted: false,
        active: Vec::new(),
        patterns: HashMap::new(),
    };
    ctx.check(schema, instance, "");
    if ctx.exhausted {
        return Err(vec![Violation {
            path: String::new(),
            keyword: "budget",
            message: "the schema asks for more checks than are allowed for a value of this size".into(),
        }]);
    }
    if ctx.out.is_empty() {
        Ok(())
    } else {
        Err(ctx.out)
    }
}

pub fn is_valid(schema: &Json, instance: &Json) -> bool {
    validate(schema, instance).is_ok()
}

/// Joins violations into one sentence-like string for error responses.
pub fn describe(violations: &[Violation]) -> String {
    violations.iter().map(Violation::to_string).collect::<Vec<_>>().join("; ")
}

/// Resolves a local reference (`#`, `#/a/b`) against `root`.
pub fn resolve_ref<'a>(root: &'a Json, reference: &str) -> Option<&'a Json> {
    let pointer = reference.strip_prefix('#')?;
    root.pointer(&percent_decode(pointer))
}

fn percent_decode(s: &str) -> String {
    if !s.contains('%') {
        return s.to_string();
    }
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            if let Some(b) = s.get(i + 1..i + 3).and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(b);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

const MAX_DEPTH: usize = 200;

struct Ctx<'a> {
    root: &'a Json,
    out: Vec<Violation>,
    depth: usize,
    /// Checks that may still be made.
    work: usize,
    /// Steps that patterns may still take, all of them together.
    pattern_steps: usize,
    /// Set when either allowance is used up; everything unwinds from there.
    exhausted: bool,
    /// The (schema, instance) pairs being checked right now, by address.
    active: Vec<(usize, usize)>,
    /// Compiled patterns by the address of their text in the schema.
    patterns: HashMap<usize, Option<Regex>>,
}

fn type_matches(name: &str, v: &Json) -> bool {
    match name {
        "null" => v.is_null(),
        "boolean" => matches!(v, Json::Bool(_)),
        "integer" => v.as_i64().is_some() && v.is_number(),
        "number" => v.is_number(),
        "string" => matches!(v, Json::Str(_)),
        "array" => matches!(v, Json::Arr(_)),
        "object" => matches!(v, Json::Obj(_)),
        _ => false,
    }
}

fn child(path: &str, segment: &str) -> String {
    format!("{path}/{}", segment.replace('~', "~0").replace('/', "~1"))
}

/// Enough of the compact form of `v` to show 60 characters of it. The
/// value may be large; it is not serialised in full.
fn sketch(v: &Json, out: &mut String) {
    const ENOUGH: usize = 60 * 4;
    let clipped = |s: &str| Json::Str(s.chars().take(61).collect()).to_compact();
    match v {
        Json::Arr(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if out.len() > ENOUGH {
                    return;
                }
                if i > 0 {
                    out.push(',');
                }
                sketch(item, out);
            }
            out.push(']');
        }
        Json::Obj(map) => {
            out.push('{');
            for (i, (key, value)) in map.iter().enumerate() {
                if out.len() > ENOUGH {
                    return;
                }
                if i > 0 {
                    out.push(',');
                }
                out.push_str(&clipped(key));
                out.push(':');
                sketch(value, out);
            }
            out.push('}');
        }
        Json::Str(s) if s.len() > ENOUGH => out.push_str(&clipped(s)),
        scalar => out.push_str(&scalar.to_compact()),
    }
}

fn brief(v: &Json) -> String {
    let mut text = String::new();
    sketch(v, &mut text);
    if text.chars().count() > 60 {
        format!("{}…", text.chars().take(60).collect::<String>())
    } else {
        text
    }
}

impl<'a> Ctx<'a> {
    fn fail(&mut self, path: &str, keyword: &'static str, message: impl Into<String>) {
        if self.out.len() < MAX_VIOLATIONS {
            self.out.push(Violation { path: path.to_string(), keyword, message: message.into() });
        }
    }

    /// Takes `cost` from the allowance; false once it is used up.
    fn spend(&mut self, cost: usize) -> bool {
        match self.work.checked_sub(cost) {
            Some(left) if !self.exhausted => {
                self.work = left;
                true
            }
            _ => {
                self.exhausted = true;
                false
            }
        }
    }

    /// The compiled form of a pattern in the schema; `None` if it is not a
    /// valid pattern. Each pattern is compiled once per validation.
    fn pattern(&mut self, text: &'a str) -> Option<&Regex> {
        let key = text.as_ptr() as usize;
        if !self.patterns.contains_key(&key) {
            self.spend(1 + text.len() / 16);
            self.patterns.insert(key, Regex::new(text).ok());
        }
        self.patterns.get(&key).and_then(Option::as_ref)
    }

    /// Matches `text` against a pattern of the schema, drawing on the
    /// shared step allowance. `None` if the pattern cannot be evaluated.
    fn pattern_matches(&mut self, pattern: &'a str, text: &str) -> Option<bool> {
        let mut steps = self.pattern_steps.min(regex::default_steps(text));
        let granted = steps;
        let outcome = self.pattern(pattern)?.is_match_within(text, &mut steps);
        self.pattern_steps -= granted - steps;
        if outcome.is_err() && granted < regex::default_steps(text) {
            // It was the shared allowance that ran out, not this pattern's.
            self.exhausted = true;
        }
        outcome.ok()
    }

    /// Runs `check` without recording, returning the violations it produced.
    fn probe(&mut self, schema: &'a Json, inst: &Json, path: &str) -> Vec<Violation> {
        let saved = std::mem::take(&mut self.out);
        self.check(schema, inst, path);
        std::mem::replace(&mut self.out, saved)
    }

    fn check(&mut self, schema: &'a Json, inst: &Json, path: &str) {
        let s = match schema {
            Json::Bool(false) => return self.fail(path, "false", "no value is allowed here"),
            Json::Obj(s) => s,
            _ => return, // `true` and anything malformed accept every value
        };
        if !self.spend(1) {
            return;
        }
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return self.fail(path, "$ref", "schema is nested or recursive beyond the supported depth");
        }
        self.active.push((schema as *const Json as usize, inst as *const Json as usize));
        self.check_object_schema(s, inst, path);
        self.active.pop();
        self.depth -= 1;
    }

    fn check_object_schema(&mut self, s: &'a Map, inst: &Json, path: &str) {
        if let Some(Json::Str(reference)) = s.get("$ref") {
            self.spend(1 + reference.len() / 16);
            match resolve_ref(self.root, reference) {
                // Checking a value against a schema that is already being
                // checked against that same value can add nothing; it is
                // how a schema that refers to itself loops for ever.
                Some(target)
                    if self.active.contains(&(target as *const Json as usize, inst as *const Json as usize)) =>
                {
                    self.fail(path, "$ref", format!("schema reference {reference} leads back to itself"));
                }
                Some(target) => self.check(target, inst, path),
                None => self.fail(path, "$ref", format!("schema reference {reference} cannot be resolved")),
            }
        }

        match s.get("type") {
            Some(Json::Str(t)) if !type_matches(t, inst) => {
                self.fail(path, "type", format!("expected {t}, got {}", inst.type_name()));
            }
            Some(Json::Arr(ts)) => {
                let names: Vec<&str> = ts.iter().filter_map(Json::as_str).collect();
                if !names.iter().any(|t| type_matches(t, inst)) {
                    self.fail(path, "type", format!("expected {}, got {}", names.join(" or "), inst.type_name()));
                }
            }
            _ => {}
        }

        if let Some(Json::Arr(options)) = s.get("enum") {
            if self.spend(options.len()) && !options.contains(inst) {
                let shown: Vec<String> = options.iter().take(12).map(brief).collect();
                let more = if options.len() > 12 { ", …" } else { "" };
                self.fail(path, "enum", format!("must be one of: {}{more}", shown.join(", ")));
            }
        }
        if let Some(expected) = s.get("const") {
            if expected != inst {
                self.fail(path, "const", format!("must equal {}", brief(expected)));
            }
        }

        match inst {
            Json::Int(_) | Json::Float(_) => self.check_number(s, inst, path),
            Json::Str(text) => self.check_string(s, text, path),
            Json::Arr(items) => self.check_array(s, items, path),
            Json::Obj(map) => self.check_object(s, map, path),
            _ => {}
        }

        if let Some(Json::Arr(all)) = s.get("allOf") {
            for sub in all {
                self.check(sub, inst, path);
            }
        }
        if let Some(Json::Arr(any)) = s.get("anyOf") {
            self.check_alternatives(any, inst, path, "anyOf", false);
        }
        if let Some(Json::Arr(one)) = s.get("oneOf") {
            self.check_alternatives(one, inst, path, "oneOf", true);
        }
        if let Some(not) = s.get("not") {
            if self.probe(not, inst, path).is_empty() {
                self.fail(path, "not", "must not match the excluded schema");
            }
        }
        if let Some(cond) = s.get("if") {
            let branch = if self.probe(cond, inst, path).is_empty() { "then" } else { "else" };
            if let Some(sub) = s.get(branch) {
                self.check(sub, inst, path);
            }
        }
    }

    fn check_alternatives(
        &mut self,
        options: &'a [Json],
        inst: &Json,
        path: &str,
        keyword: &'static str,
        exactly_one: bool,
    ) {
        let results: Vec<Vec<Violation>> = options.iter().map(|o| self.probe(o, inst, path)).collect();
        let passing = results.iter().filter(|r| r.is_empty()).count();
        if passing == 1 || (passing > 1 && !exactly_one) {
            return;
        }
        if passing > 1 {
            return self.fail(path, keyword, "matches more than one of the allowed alternatives");
        }
        // Nothing matched. Report the alternative that came closest, which
        // for the common `anyOf [X, null]` shape is simply the errors of X.
        let wrong_type = |r: &Vec<Violation>| r.iter().any(|v| v.keyword == "type" && v.path == path);
        let candidates: Vec<&Vec<Violation>> = results.iter().filter(|r| !wrong_type(r)).collect();
        match candidates.as_slice() {
            [] => {
                // Every alternative wants a different type: name them.
                let mut types: Vec<&str> = Vec::new();
                for option in options {
                    match self.declared_type(option) {
                        Some(t) if !types.contains(&t) => types.push(t),
                        Some(_) => {}
                        None => {
                            types.clear();
                            break;
                        }
                    }
                }
                if types.is_empty() {
                    self.fail(path, keyword, "does not match any of the allowed alternatives");
                } else {
                    self.fail(path, keyword, format!("expected {}, got {}", types.join(" or "), inst.type_name()));
                }
            }
            [only] => self.adopt(only),
            several => {
                self.fail(path, keyword, "does not match any of the allowed alternatives");
                if let Some(closest) = several.iter().min_by_key(|r| r.len()) {
                    self.adopt(closest);
                }
            }
        }
    }

    /// Records the violations a probe found as violations of the value.
    fn adopt(&mut self, found: &[Violation]) {
        let room = MAX_VIOLATIONS.saturating_sub(self.out.len());
        if self.spend(found.len().min(room)) {
            self.out.extend(found.iter().take(room).cloned());
        }
    }

    /// The single `type` a schema declares, following references.
    fn declared_type(&self, schema: &'a Json) -> Option<&'a str> {
        let mut current = schema;
        for _ in 0..16 {
            if let Some(t) = current.get("type").and_then(Json::as_str) {
                return Some(t);
            }
            current = resolve_ref(self.root, current.get("$ref")?.as_str()?)?;
        }
        None
    }

    fn check_number(&mut self, s: &Map, inst: &Json, path: &str) {
        let value = inst.as_f64().unwrap_or(0.0);
        let num = |key: &str| s.get(key).and_then(Json::as_f64);
        let flag = |key: &str| s.get(key).and_then(Json::as_bool).unwrap_or(false);
        let show = |key: &str| s.get(key).map(brief).unwrap_or_default();
        if let Some(min) = num("minimum") {
            // Draft-04 wrote exclusivity as a boolean next to `minimum`.
            if value < min || (flag("exclusiveMinimum") && value == min) {
                self.fail(path, "minimum", format!("must be at least {}", show("minimum")));
            }
        }
        if let Some(max) = num("maximum") {
            if value > max || (flag("exclusiveMaximum") && value == max) {
                self.fail(path, "maximum", format!("must be at most {}", show("maximum")));
            }
        }
        if let Some(min) = num("exclusiveMinimum") {
            if value <= min {
                self.fail(path, "exclusiveMinimum", format!("must be greater than {}", show("exclusiveMinimum")));
            }
        }
        if let Some(max) = num("exclusiveMaximum") {
            if value >= max {
                self.fail(path, "exclusiveMaximum", format!("must be less than {}", show("exclusiveMaximum")));
            }
        }
        if let Some(step) = num("multipleOf") {
            if step > 0.0 {
                let ratio = value / step;
                if (ratio - ratio.round()).abs() > 1e-9 * ratio.abs().max(1.0) {
                    self.fail(path, "multipleOf", format!("must be a multiple of {}", show("multipleOf")));
                }
            }
        }
    }

    fn check_string(&mut self, s: &'a Map, text: &str, path: &str) {
        let length = text.chars().count() as i64;
        if let Some(min) = s.get("minLength").and_then(Json::as_i64) {
            if length < min {
                let unit = if min == 1 { "character" } else { "characters" };
                self.fail(path, "minLength", format!("must be at least {min} {unit} long"));
            }
        }
        if let Some(max) = s.get("maxLength").and_then(Json::as_i64) {
            if length > max {
                let unit = if max == 1 { "character" } else { "characters" };
                self.fail(path, "maxLength", format!("must be at most {max} {unit} long"));
            }
        }
        if let Some(Json::Str(pattern)) = s.get("pattern") {
            match self.pattern_matches(pattern, text) {
                Some(true) => {}
                Some(false) => self.fail(path, "pattern", format!("does not match the pattern {pattern}")),
                None => {
                    let reason = match Regex::new(pattern) {
                        Err(e) => e.0,
                        Ok(_) => "pattern is too expensive to evaluate on this input".to_string(),
                    };
                    self.fail(path, "pattern", format!("pattern {pattern} cannot be evaluated: {reason}"));
                }
            }
        }
    }

    fn check_array(&mut self, s: &'a Map, items: &[Json], path: &str) {
        let count = items.len() as i64;
        if let Some(min) = s.get("minItems").and_then(Json::as_i64) {
            if count < min {
                let unit = if min == 1 { "item" } else { "items" };
                self.fail(path, "minItems", format!("must have at least {min} {unit}"));
            }
        }
        if let Some(max) = s.get("maxItems").and_then(Json::as_i64) {
            if count > max {
                let unit = if max == 1 { "item" } else { "items" };
                self.fail(path, "maxItems", format!("must have at most {max} {unit}"));
            }
        }
        if s.get("uniqueItems").and_then(Json::as_bool) == Some(true) && self.spend(items.len()) {
            // Equal items have equal fingerprints, so only items that share
            // one need comparing.
            let state = std::collections::hash_map::RandomState::new();
            let mut seen: HashMap<u64, Vec<&Json>> = HashMap::new();
            let duplicate = items.iter().any(|item| {
                let alike = seen.entry(item.fingerprint(&state)).or_default();
                let known = alike.contains(&item);
                alike.push(item);
                known
            });
            if duplicate {
                self.fail(path, "uniqueItems", "items must be unique");
            }
        }

        // Positional schemas: `prefixItems` (2020-12) or array-form `items`
        // (draft-07). The schema for the remaining items follows suit.
        let (prefix, rest): (&[Json], Option<&'a Json>) = match (s.get("prefixItems"), s.get("items")) {
            (Some(Json::Arr(p)), rest) => (p.as_slice(), rest),
            (None, Some(Json::Arr(p))) => (p.as_slice(), s.get("additionalItems")),
            (_, rest) => (&[], rest),
        };
        for (i, item) in items.iter().enumerate() {
            if self.exhausted {
                return;
            }
            if prefix.get(i).is_none() && rest.is_none() {
                break;
            }
            let item_path = format!("{path}/{i}");
            if let Some(sub) = prefix.get(i) {
                self.check(sub, item, &item_path);
            } else if let Some(sub) = rest {
                self.check(sub, item, &item_path);
            }
        }

        if let Some(contains) = s.get("contains") {
            let hits =
                items.iter().filter(|item| !self.exhausted && self.probe(contains, item, path).is_empty()).count()
                    as i64;
            let min = s.get("minContains").and_then(Json::as_i64).unwrap_or(1);
            if hits < min {
                self.fail(path, "contains", "does not contain a required kind of item");
            }
            if let Some(max) = s.get("maxContains").and_then(Json::as_i64) {
                if hits > max {
                    self.fail(path, "maxContains", "contains too many items of a restricted kind");
                }
            }
        }
    }

    fn check_object(&mut self, s: &'a Map, map: &Map, path: &str) {
        let count = map.len() as i64;
        if let Some(min) = s.get("minProperties").and_then(Json::as_i64) {
            if count < min {
                self.fail(path, "minProperties", format!("must have at least {min} properties"));
            }
        }
        if let Some(max) = s.get("maxProperties").and_then(Json::as_i64) {
            if count > max {
                self.fail(path, "maxProperties", format!("must have at most {max} properties"));
            }
        }
        if let Some(Json::Arr(required)) = s.get("required") {
            self.spend(required.len());
            for name in required.iter().filter_map(Json::as_str) {
                if !map.contains_key(name) {
                    self.fail(&child(path, name), "required", "is required");
                }
            }
        }
        if let Some(Json::Obj(deps)) = s.get("dependentRequired") {
            for (trigger, needed) in deps.iter() {
                if !map.contains_key(trigger) {
                    continue;
                }
                for name in needed.as_array().into_iter().flatten().filter_map(Json::as_str) {
                    if !map.contains_key(name) {
                        self.fail(
                            &child(path, name),
                            "dependentRequired",
                            format!("is required when {trigger} is given"),
                        );
                    }
                }
            }
        }

        let properties = s.get("properties").and_then(Json::as_object);
        let patterns: Vec<(&'a str, &'a Json)> = match s.get("patternProperties") {
            Some(Json::Obj(pp)) => pp.iter().collect(),
            _ => Vec::new(),
        };
        let additional = s.get("additionalProperties");
        let names = s.get("propertyNames");

        for (key, value) in map.iter() {
            if self.exhausted || !self.spend(patterns.len()) {
                return;
            }
            let value_path = child(path, key);
            let mut matched = false;
            if let Some(sub) = properties.and_then(|p| p.get(key)) {
                matched = true;
                self.check(sub, value, &value_path);
            }
            for (pattern, sub) in &patterns {
                if self.pattern_matches(pattern, key) == Some(true) {
                    matched = true;
                    self.check(sub, value, &value_path);
                }
            }
            if !matched {
                match additional {
                    Some(Json::Bool(false)) => self.fail(&value_path, "additionalProperties", "unexpected property"),
                    Some(sub) => self.check(sub, value, &value_path),
                    None => {}
                }
            }
            if let Some(sub) = names {
                let as_instance = Json::Str(key.to_string());
                if !self.probe(sub, &as_instance, &value_path).is_empty() {
                    self.fail(&value_path, "propertyNames", "property name is not allowed");
                }
            }
        }
    }
}

// --------------------------------------------------------- schema hygiene

const SUBSCHEMA_KEYS: [&str; 10] = [
    "items",
    "additionalItems",
    "additionalProperties",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "unevaluatedProperties",
];
const SUBSCHEMA_MAP_KEYS: [&str; 5] = ["properties", "patternProperties", "$defs", "definitions", "dependentSchemas"];
const SUBSCHEMA_LIST_KEYS: [&str; 4] = ["allOf", "anyOf", "oneOf", "prefixItems"];
const TYPE_NAMES: [&str; 7] = ["null", "boolean", "integer", "number", "string", "array", "object"];

/// Checks that `schema` is itself usable: keyword values have the right
/// shape, patterns compile and every reference resolves. Catching this when
/// a capability is registered beats failing on the first request.
pub fn check_schema(schema: &Json) -> Result<(), String> {
    walk_schema(schema, schema, "#", 0)
}

fn walk_schema(root: &Json, schema: &Json, at: &str, depth: usize) -> Result<(), String> {
    let s = match schema {
        Json::Bool(_) => return Ok(()),
        Json::Obj(s) => s,
        other => return Err(format!("{at}: a schema must be an object or boolean, got {}", other.type_name())),
    };
    if depth > MAX_DEPTH {
        return Err(format!("{at}: schema is nested too deeply"));
    }
    if let Some(reference) = s.get("$ref") {
        let text = reference.as_str().ok_or_else(|| format!("{at}/$ref: must be a string"))?;
        if !text.starts_with('#') {
            return Err(format!("{at}/$ref: only references within the document are supported, got {text}"));
        }
        if resolve_ref(root, text).is_none() {
            return Err(format!("{at}/$ref: {text} does not resolve"));
        }
    }
    match s.get("type") {
        None => {}
        Some(Json::Str(t)) if TYPE_NAMES.contains(&t.as_str()) => {}
        Some(Json::Arr(ts)) if ts.iter().all(|t| t.as_str().is_some_and(|t| TYPE_NAMES.contains(&t))) => {}
        Some(other) => return Err(format!("{at}/type: {} is not a valid type", brief(other))),
    }
    if let Some(required) = s.get("required") {
        let ok = required.as_array().is_some_and(|r| r.iter().all(|x| x.as_str().is_some()));
        if !ok {
            return Err(format!("{at}/required: must be a list of property names"));
        }
    }
    if let Some(options) = s.get("enum") {
        if options.as_array().is_none() {
            return Err(format!("{at}/enum: must be a list"));
        }
    }
    if let Some(pattern) = s.get("pattern") {
        let text = pattern.as_str().ok_or_else(|| format!("{at}/pattern: must be a string"))?;
        Regex::new(text).map_err(|e| format!("{at}/pattern: {}", e.0))?;
    }
    for key in ["minimum", "maximum", "multipleOf", "minLength", "maxLength", "minItems", "maxItems"] {
        if let Some(v) = s.get(key) {
            if !v.is_number() {
                return Err(format!("{at}/{key}: must be a number"));
            }
        }
    }
    for key in SUBSCHEMA_KEYS {
        match s.get(key) {
            // Draft-07 allows `items` to be a list of positional schemas.
            Some(Json::Arr(list)) if key == "items" => {
                for (i, sub) in list.iter().enumerate() {
                    walk_schema(root, sub, &format!("{at}/{key}/{i}"), depth + 1)?;
                }
            }
            Some(sub) => walk_schema(root, sub, &format!("{at}/{key}"), depth + 1)?,
            None => {}
        }
    }
    for key in SUBSCHEMA_MAP_KEYS {
        match s.get(key) {
            Some(Json::Obj(subs)) => {
                for (name, sub) in subs.iter() {
                    if key == "patternProperties" {
                        Regex::new(name).map_err(|e| format!("{at}/{key}/{name}: {}", e.0))?;
                    }
                    walk_schema(root, sub, &format!("{at}/{key}/{name}"), depth + 1)?;
                }
            }
            Some(_) => return Err(format!("{at}/{key}: must be an object")),
            None => {}
        }
    }
    for key in SUBSCHEMA_LIST_KEYS {
        match s.get(key) {
            Some(Json::Arr(subs)) => {
                for (i, sub) in subs.iter().enumerate() {
                    walk_schema(root, sub, &format!("{at}/{key}/{i}"), depth + 1)?;
                }
            }
            Some(_) => return Err(format!("{at}/{key}: must be a list")),
            None => {}
        }
    }
    Ok(())
}

/// Values a dereferenced schema may have. References multiply: a schema of
/// a few lines can expand to gigabytes.
const MAX_EXPANDED_VALUES: usize = 200_000;

/// Returns a copy of `schema` with every local `$ref` replaced by its
/// target and the definition tables removed. Fails on recursive schemas,
/// which cannot be expanded, on schemas nested more than 200 deep, and when
/// the result would have more than 200,000 values.
pub fn dereference(schema: &Json) -> Result<Json, String> {
    let mut expander =
        Expander { root: schema, trail: Vec::new(), done: HashMap::new(), room: MAX_EXPANDED_VALUES, depth: 0 };
    expander.expand(schema)
}

struct Expander<'a> {
    root: &'a Json,
    /// The references being expanded right now.
    trail: Vec<&'a str>,
    /// Finished expansions by reference, so that each target is worked out
    /// once however often it is used.
    done: HashMap<&'a str, Json>,
    /// Values the result may still gain.
    room: usize,
    depth: usize,
}

impl<'a> Expander<'a> {
    fn take(&mut self, values: usize) -> Result<(), String> {
        self.room = self.room.checked_sub(values).ok_or_else(|| {
            format!("schema has more than {MAX_EXPANDED_VALUES} values once its references are expanded")
        })?;
        Ok(())
    }

    fn expand(&mut self, node: &'a Json) -> Result<Json, String> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err("schema is nested too deeply".into());
        }
        let expanded = self.expand_node(node);
        self.depth -= 1;
        expanded
    }

    fn expand_node(&mut self, node: &'a Json) -> Result<Json, String> {
        self.take(1)?;
        match node {
            Json::Arr(items) => Ok(Json::Arr(items.iter().map(|i| self.expand(i)).collect::<Result<_, _>>()?)),
            Json::Obj(map) => {
                let mut out = Map::new();
                if let Some(Json::Str(reference)) = map.get("$ref") {
                    let reference = reference.as_str();
                    let expanded = match self.done.get(reference) {
                        Some(known) => {
                            let copy = known.clone();
                            self.take(measure(&copy).0)?;
                            copy
                        }
                        None => {
                            if self.trail.contains(&reference) {
                                return Err(format!("schema reference {reference} is recursive"));
                            }
                            let target = resolve_ref(self.root, reference)
                                .ok_or_else(|| format!("schema reference {reference} cannot be resolved"))?;
                            self.trail.push(reference);
                            let expanded = self.expand(target)?;
                            self.trail.pop();
                            self.done.insert(reference, expanded.clone());
                            expanded
                        }
                    };
                    match expanded {
                        Json::Obj(m) => out = m,
                        other => return Ok(other),
                    }
                }
                for (key, value) in map.iter() {
                    if key == "$ref" || key == "$defs" || key == "definitions" {
                        continue;
                    }
                    out.insert(key, self.expand(value)?);
                }
                Ok(Json::Obj(out))
            }
            other => Ok(other.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    fn errors(schema: &str, instance: &str) -> Vec<String> {
        match validate(&j(schema), &j(instance)) {
            Ok(()) => Vec::new(),
            Err(v) => v.iter().map(Violation::to_string).collect(),
        }
    }

    #[test]
    fn types_including_integral_floats() {
        assert!(errors(r#"{"type":"integer"}"#, "3").is_empty());
        assert!(errors(r#"{"type":"integer"}"#, "3.0").is_empty());
        assert_eq!(errors(r#"{"type":"integer"}"#, "3.5"), ["expected integer, got number"]);
        assert_eq!(errors(r#"{"type":["string","null"]}"#, "1"), ["expected string or null, got integer"]);
        assert!(errors(r#"{"type":"number"}"#, "1").is_empty());
        assert!(errors("true", "[1]").is_empty());
        assert_eq!(errors("false", "1"), ["no value is allowed here"]);
    }

    #[test]
    fn numbers_strings_arrays() {
        assert_eq!(errors(r#"{"minimum":0,"maximum":5}"#, "7"), ["must be at most 5"]);
        assert_eq!(errors(r#"{"exclusiveMinimum":0}"#, "0"), ["must be greater than 0"]);
        assert_eq!(errors(r#"{"multipleOf":0.5}"#, "0.75"), ["must be a multiple of 0.5"]);
        assert!(errors(r#"{"multipleOf":0.1}"#, "0.3").is_empty());
        assert_eq!(errors(r#"{"minLength":2}"#, r#""é""#), ["must be at least 2 characters long"]);
        assert_eq!(errors(r#"{"pattern":"^a+$"}"#, r#""ab""#), ["does not match the pattern ^a+$"]);
        assert_eq!(
            errors(r#"{"items":{"type":"number"},"minItems":1}"#, r#"[1,"x"]"#),
            ["/1: expected number, got string"]
        );
        assert_eq!(errors(r#"{"uniqueItems":true}"#, "[1,2,1.0]"), ["items must be unique"]);
        assert_eq!(
            errors(r#"{"prefixItems":[{"type":"number"},{"type":"number"}],"minItems":2,"maxItems":2}"#, "[1]"),
            ["must have at least 2 items"]
        );
        assert_eq!(
            errors(r#"{"items":[{"type":"number"}],"additionalItems":false}"#, "[1,2]"),
            ["/1: no value is allowed here"]
        );
    }

    #[test]
    fn objects() {
        let schema = r#"{"type":"object","properties":{"a":{"type":"string"}},
                        "required":["a","b"],"additionalProperties":false}"#;
        assert_eq!(
            errors(schema, r#"{"a":1,"c":true}"#),
            ["/b: is required", "/a: expected string, got integer", "/c: unexpected property"]
        );
        assert_eq!(
            errors(
                r#"{"patternProperties":{"^x-":{"type":"number"}},"additionalProperties":{"type":"string"}}"#,
                r#"{"x-a":"no","y":2}"#
            ),
            ["/x-a: expected number, got string", "/y: expected string, got integer"]
        );
        assert_eq!(
            errors(r#"{"dependentRequired":{"card":["cvc"]}}"#, r#"{"card":"1"}"#),
            ["/cvc: is required when card is given"]
        );
    }

    #[test]
    fn combinators() {
        assert!(errors(r#"{"anyOf":[{"type":"number"},{"type":"null"}]}"#, "null").is_empty());
        assert_eq!(
            errors(r#"{"anyOf":[{"type":"number"},{"type":"null"}]}"#, r#""x""#),
            ["expected number or null, got string"]
        );
        // The closest alternative's own errors are surfaced.
        assert_eq!(
            errors(r#"{"anyOf":[{"type":"object","required":["a"]},{"type":"null"}]}"#, "{}"),
            ["/a: is required"]
        );
        assert_eq!(
            errors(r#"{"oneOf":[{"minimum":0},{"maximum":10}]}"#, "5"),
            ["matches more than one of the allowed alternatives"]
        );
        assert_eq!(errors(r#"{"not":{"type":"string"}}"#, r#""x""#), ["must not match the excluded schema"]);
        let cond = r#"{"if":{"properties":{"k":{"const":"a"}}},"then":{"required":["x"]},"else":{"required":["y"]}}"#;
        assert_eq!(errors(cond, r#"{"k":"a"}"#), ["/x: is required"]);
        assert_eq!(errors(cond, r#"{"k":"b"}"#), ["/y: is required"]);
        assert_eq!(errors(r#"{"enum":["a",1]}"#, "2"), [r#"must be one of: "a", 1"#]);
    }

    const PYDANTIC: &str = r##"{
        "$defs": {
            "Chemical": {"properties": {"SMILES": {"type": "string"}, "InChIKey": {"type": "string"}},
                         "required": ["SMILES", "InChIKey"], "type": "object"},
            "Component": {"properties": {
                              "chemical": {"allOf": [{"$ref": "#/$defs/Chemical"}], "description": "d"},
                              "fraction": {"type": "number"}},
                          "required": ["chemical", "fraction"], "type": "object"}
        },
        "properties": {
            "formulation": {"items": {"$ref": "#/$defs/Component"}, "type": "array"},
            "temperature": {"anyOf": [{"type": "number"}, {"type": "null"}], "default": null, "unit": "kelvin"}
        },
        "required": ["formulation"], "type": "object"
    }"##;

    #[test]
    fn pydantic_style_schema_with_refs() {
        let ok = r#"{"formulation":[{"chemical":{"SMILES":"CO","InChIKey":"K"},"fraction":1.0}],"temperature":298.15}"#;
        assert!(errors(PYDANTIC, ok).is_empty());
        let bad = r#"{"formulation":[{"chemical":{"SMILES":"CO"},"fraction":"1"}],"temperature":"hot"}"#;
        assert_eq!(
            errors(PYDANTIC, bad),
            [
                "/formulation/0/chemical/InChIKey: is required",
                "/formulation/0/fraction: expected number, got string",
                "/temperature: expected number or null, got string"
            ]
        );
    }

    #[test]
    fn unresolved_and_recursive_references() {
        assert_eq!(
            errors(r##"{"$ref":"#/$defs/Missing"}"##, "1"),
            ["schema reference #/$defs/Missing cannot be resolved"]
        );
        let tree = r##"{"$defs":{"N":{"type":"object","properties":{"kids":{"type":"array","items":{"$ref":"#/$defs/N"}}}}},"$ref":"#/$defs/N"}"##;
        assert!(errors(tree, r#"{"kids":[{"kids":[]}]}"#).is_empty());
        assert_eq!(errors(tree, r#"{"kids":[{"kids":3}]}"#), ["/kids/0/kids: expected array, got integer"]);
        let cycle = r##"{"$defs":{"A":{"$ref":"#/$defs/A"}},"$ref":"#/$defs/A"}"##;
        assert!(!errors(cycle, "1").is_empty());
    }

    #[test]
    fn self_referring_schemas_are_cut_short() {
        // Each level asks for the level below twice: 2^200 checks if they
        // were all made. The reference is recognised as leading back to
        // the schema that is being checked against the same value.
        let twice = r##"{"allOf":[{"$ref":"#"},{"$ref":"#"}]}"##;
        let found = validate(&j(twice), &j("1")).unwrap_err();
        assert!(found.iter().all(|v| v.keyword == "$ref"), "{found:?}");
        assert!(found[0].message.contains("leads back to itself"));
        // The same through definitions, and with a detour that changes
        // nothing about the value.
        let detour = r##"{"$defs":{"a":{"anyOf":[{"$ref":"#/$defs/b"},{"$ref":"#/$defs/b"}]},
                                 "b":{"not":{"not":{"$ref":"#/$defs/a"}}}},"$ref":"#/$defs/a"}"##;
        assert!(validate(&j(detour), &j(r#"{"x":[1,2]}"#)).is_err());
        // Recursion that moves through the value is fine.
        let list = r##"{"type":"array","items":{"$ref":"#"}}"##;
        assert!(validate(&j(list), &j("[[[],[[]]],[]]")).is_ok());
        assert!(validate(&j(list), &j("[[[],[[1]]],[]]")).is_err());
    }

    #[test]
    fn work_is_bounded_by_a_budget() {
        // No reference leads back to itself here, yet the number of checks
        // doubles with every definition: 2^40 in all.
        let mut defs = Map::new();
        defs.insert("d0", j(r#"{"type":"integer"}"#));
        for i in 1..=40 {
            let below = format!("#/$defs/d{}", i - 1);
            defs.insert(
                format!("d{i}"),
                crate::obj! { "allOf" => crate::arr![
                    crate::obj! { "$ref" => below.as_str() }, crate::obj! { "$ref" => below.as_str() }
                ] },
            );
        }
        let schema = crate::obj! { "$defs" => Json::Obj(defs), "$ref" => "#/$defs/d40" };
        let found = validate(&schema, &j("1")).unwrap_err();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].keyword, "budget");
        // The same schema eighteen levels deep is within the budget.
        let small = crate::obj! { "$defs" => schema["$defs"].clone(), "$ref" => "#/$defs/d15" };
        assert!(validate(&small, &j("1")).is_ok());
        assert_eq!(validate(&small, &j("1.5")).unwrap_err().len(), MAX_VIOLATIONS);

        // An honest schema on a large value stays within it: the budget
        // grows with the value.
        let big = Json::Arr((0..200_000).map(Json::Int).collect());
        let honest = j(r#"{"type":"array","items":{"anyOf":[{"type":"integer","minimum":0},{"type":"null"}]},
                           "uniqueItems":true}"#);
        assert!(validate(&honest, &big).is_ok());
        let mut twice = big.clone();
        twice.as_array_mut().unwrap().push(Json::Float(7.0));
        assert_eq!(describe(&validate(&honest, &twice).unwrap_err()), "items must be unique");

        // Patterns share one allowance of steps.
        let many = Json::Arr((0..3000).map(|_| Json::Str("a".repeat(400))).collect());
        let costly = j(r#"{"items":{"pattern":"^(a|aa|aaa|aaaa|a{5}|a{6}|a{7}|a{8}|a{9}|a{10}|a{11}|a{12})*$"}}"#);
        assert!(validate(&costly, &many).unwrap_err().iter().any(|v| v.keyword == "budget" || v.keyword == "pattern"));
        let cheap = j(r#"{"items":{"pattern":"^a+$"},"patternProperties":{"^x":{"type":"array"}}}"#);
        assert!(validate(&cheap, &many).is_ok());
    }

    #[test]
    fn long_values_are_described_briefly() {
        let long = Json::Arr((0..100_000).map(Json::Int).collect());
        let text = brief(&long);
        assert!(text.starts_with("[0,1,2,3,") && text.ends_with('…') && text.chars().count() == 61, "{text}");
        assert_eq!(brief(&j(r#"{"a":[1,"x",null],"b":2.5}"#)), r#"{"a":[1,"x",null],"b":2.5}"#);
        assert_eq!(brief(&Json::Str("é".repeat(500))).chars().count(), 61);
    }

    #[test]
    fn dereference_is_bounded() {
        // Every definition uses the one below ten times: 10^9 copies.
        let mut defs = Map::new();
        defs.insert("d0", j(r#"{"type":"integer"}"#));
        for i in 1..=9 {
            let below = crate::obj! { "$ref" => format!("#/$defs/d{}", i - 1) };
            defs.insert(format!("d{i}"), crate::obj! { "prefixItems" => Json::Arr(vec![below; 10]) });
        }
        let schema = crate::obj! { "$defs" => Json::Obj(defs), "$ref" => "#/$defs/d9" };
        assert!(dereference(&schema).unwrap_err().contains("more than 200000 values"));
        // Four levels are ten thousand copies, which is allowed.
        let small = crate::obj! { "$defs" => schema["$defs"].clone(), "$ref" => "#/$defs/d4" };
        assert!(dereference(&small).is_ok());
        // Depth has a limit of its own.
        let mut deep = j("{}");
        for _ in 0..300 {
            deep = crate::obj! { "items" => deep };
        }
        assert!(dereference(&deep).unwrap_err().contains("nested too deeply"));
    }

    #[test]
    fn schema_hygiene() {
        assert!(check_schema(&j(PYDANTIC)).is_ok());
        assert!(check_schema(&j(r#"{"type":"strng"}"#)).unwrap_err().contains("#/type"));
        assert!(check_schema(&j(r##"{"properties":{"a":{"$ref":"#/nope"}}}"##))
            .unwrap_err()
            .contains("#/properties/a/$ref"));
        assert!(check_schema(&j(r#"{"pattern":"("}"#)).is_err());
        assert!(check_schema(&j(r#"{"required":"a"}"#)).is_err());
        assert!(check_schema(&j(r#"[1]"#)).is_err());
    }

    #[test]
    fn dereference_inlines_and_merges_siblings() {
        let flat = dereference(&j(PYDANTIC)).unwrap();
        assert!(flat.get("$defs").is_none());
        assert_eq!(
            flat.pointer("/properties/formulation/items/properties/chemical/allOf/0/required"),
            Some(&j(r#"["SMILES","InChIKey"]"#))
        );
        let merged = dereference(&j(r##"{"$defs":{"A":{"type":"string"}},"$ref":"#/$defs/A","title":"t"}"##)).unwrap();
        assert_eq!(merged, j(r#"{"type":"string","title":"t"}"#));
        assert!(dereference(&j(r##"{"$defs":{"A":{"items":{"$ref":"#/$defs/A"}}},"$ref":"#/$defs/A"}"##)).is_err());
    }
}
