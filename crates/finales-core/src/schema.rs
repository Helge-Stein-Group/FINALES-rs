//! JSON Schema validation.
//!
//! Implements the validation vocabulary that capability schemas and forms
//! use in practice: the draft 2020-12 keywords plus the draft-07 spellings
//! (`definitions`, array-form `items`, `additionalItems`). References are
//! resolved within the document (`#`, `#/$defs/Name`, any JSON pointer).
//! `format` is treated as an annotation, as the specification allows, and
//! unknown keywords such as the FINALES `unit` are ignored.

use crate::json::{Json, Map};
use crate::regex::Regex;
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

/// Validates `instance` against `schema`, returning every violation found.
pub fn validate(schema: &Json, instance: &Json) -> Result<(), Vec<Violation>> {
    let mut ctx = Ctx { root: schema, out: Vec::new(), depth: 0 };
    ctx.check(schema, instance, "");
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

fn brief(v: &Json) -> String {
    let text = v.to_compact();
    if text.chars().count() > 60 {
        format!("{}…", text.chars().take(60).collect::<String>())
    } else {
        text
    }
}

impl<'a> Ctx<'a> {
    fn fail(&mut self, path: &str, keyword: &'static str, message: impl Into<String>) {
        self.out.push(Violation { path: path.to_string(), keyword, message: message.into() });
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
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            self.depth -= 1;
            return self.fail(path, "$ref", "schema is nested or recursive beyond the supported depth");
        }
        self.check_object_schema(s, inst, path);
        self.depth -= 1;
    }

    fn check_object_schema(&mut self, s: &'a Map, inst: &Json, path: &str) {
        if let Some(Json::Str(reference)) = s.get("$ref") {
            match resolve_ref(self.root, reference) {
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
            if !options.contains(inst) {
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
            [only] => self.out.extend(only.iter().cloned()),
            several => {
                self.fail(path, keyword, "does not match any of the allowed alternatives");
                if let Some(closest) = several.iter().min_by_key(|r| r.len()) {
                    self.out.extend(closest.iter().cloned());
                }
            }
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

    fn check_string(&mut self, s: &Map, text: &str, path: &str) {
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
            match Regex::new(pattern).and_then(|re| re.is_match(text)) {
                Ok(true) => {}
                Ok(false) => self.fail(path, "pattern", format!("does not match the pattern {pattern}")),
                Err(e) => self.fail(path, "pattern", format!("pattern {pattern} cannot be evaluated: {}", e.0)),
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
        if s.get("uniqueItems").and_then(Json::as_bool) == Some(true) {
            let duplicate = items.iter().enumerate().any(|(i, a)| items[..i].contains(a));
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
            let item_path = format!("{path}/{i}");
            if let Some(sub) = prefix.get(i) {
                self.check(sub, item, &item_path);
            } else if let Some(sub) = rest {
                self.check(sub, item, &item_path);
            }
        }

        if let Some(contains) = s.get("contains") {
            let hits = items.iter().filter(|item| self.probe(contains, item, path).is_empty()).count() as i64;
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
        let patterns: Vec<(&str, Option<Regex>, &'a Json)> = match s.get("patternProperties") {
            Some(Json::Obj(pp)) => pp.iter().map(|(p, sub)| (p, Regex::new(p).ok(), sub)).collect(),
            _ => Vec::new(),
        };
        let additional = s.get("additionalProperties");
        let names = s.get("propertyNames");

        for (key, value) in map.iter() {
            let value_path = child(path, key);
            let mut matched = false;
            if let Some(sub) = properties.and_then(|p| p.get(key)) {
                matched = true;
                self.check(sub, value, &value_path);
            }
            for (_, re, sub) in &patterns {
                if re.as_ref().is_some_and(|re| re.is_match(key).unwrap_or(false)) {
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

/// Returns a copy of `schema` with every local `$ref` replaced by its
/// target and the definition tables removed. Fails on recursive schemas,
/// which cannot be expanded.
pub fn dereference(schema: &Json) -> Result<Json, String> {
    let mut trail = Vec::new();
    expand(schema, schema, &mut trail)
}

fn expand(root: &Json, node: &Json, trail: &mut Vec<String>) -> Result<Json, String> {
    match node {
        Json::Arr(items) => Ok(Json::Arr(items.iter().map(|i| expand(root, i, trail)).collect::<Result<_, _>>()?)),
        Json::Obj(map) => {
            let mut out = Map::new();
            if let Some(Json::Str(reference)) = map.get("$ref") {
                if trail.contains(reference) {
                    return Err(format!("schema reference {reference} is recursive"));
                }
                let target = resolve_ref(root, reference)
                    .ok_or_else(|| format!("schema reference {reference} cannot be resolved"))?;
                trail.push(reference.clone());
                let expanded = expand(root, target, trail)?;
                trail.pop();
                match expanded {
                    Json::Obj(m) => out = m,
                    other => return Ok(other),
                }
            }
            for (key, value) in map.iter() {
                if key == "$ref" || key == "$defs" || key == "definitions" {
                    continue;
                }
                out.insert(key, expand(root, value, trail)?);
            }
            Ok(Json::Obj(out))
        }
        other => Ok(other.clone()),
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
