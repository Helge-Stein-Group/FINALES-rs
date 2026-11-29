//! Forms made from a tenant's spec.
//!
//! A tenant's spec says what it offers: a list of `{quantity, method,
//! limitations}`. Each capability named there has a schema for the request
//! parameters and one for the result. From these this module makes two
//! forms per capability, in the format of [`crate::forms`]:
//!
//! * the **request** form: what to enter to ask this tenant, narrowed to
//!   what its limitations permit (ranges become bounds, lists of allowed
//!   values become choices);
//! * the **result** form: what the tenant's people enter to answer.
//!
//! What a generated form collects has the structure of the schema it was
//! made from, so a submission can be posted as the parameters or the
//! result unchanged. The capability's schema stays the authority: the
//! broker checks against it whatever the form let through.
//!
//! Every schema gets a form. Objects become groups, lists of objects
//! repeating rows, lists of numbers or texts and tuples a `valuelist`.
//! Whatever has no control of its own (maps, unions, mixed tuples) becomes
//! a `json` field that carries its schema, and is named in the notes.
//!
//! Limitations are read as `finales-tenant` checks them. Where they cannot
//! be expressed by one control (several ranges, alternatives that depend
//! on each other) the form is wider than the limitations and says in the
//! help text what is accepted.

use finales_core::{obj, schema, Json, Map};

/// Which of the two forms of a capability.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Request,
    Result,
}

impl Purpose {
    pub const BOTH: [Purpose; 2] = [Purpose::Request, Purpose::Result];

    pub fn as_str(self) -> &'static str {
        match self {
            Purpose::Request => "request",
            Purpose::Result => "result",
        }
    }

    pub fn parse(text: &str) -> Option<Purpose> {
        Purpose::BOTH.into_iter().find(|p| p.as_str() == text)
    }
}

/// A generated form.
#[derive(Clone, Debug)]
pub struct Generated {
    pub quantity: String,
    pub method: String,
    pub purpose: Purpose,
    /// A suggestion for the id to store the form under.
    pub id: String,
    pub name: String,
    /// The form document.
    pub form: Json,
    /// What a person should know about how the form came out.
    pub notes: Vec<String>,
}

impl Generated {
    pub fn to_json(&self) -> Json {
        obj! {
            "quantity" => self.quantity,
            "method" => self.method,
            "purpose" => self.purpose.as_str(),
            "id" => self.id,
            "name" => self.name,
            "fields" => count_fields(&self.form),
            "notes" => self.notes,
            "schema" => self.form,
        }
    }
}

fn count_fields(node: &Json) -> usize {
    node.get("components").and_then(Json::as_array).into_iter().flatten().fold(0, |n, c| {
        n + match c.str_at("type") {
            Some("group" | "dynamiclist") => count_fields(c),
            _ => usize::from(c.get("key").is_some()),
        }
    })
}

// ------------------------------------------------------------ limitations

/// What a tenant's limitations say about one place in the parameters:
/// nothing, or alternative descriptions of which one must hold.
type Limits<'a> = Option<Vec<&'a Json>>;

/// `null`, `{}` and `[]` restrict nothing.
fn restricts(limit: &Json) -> bool {
    match limit {
        Json::Null => false,
        Json::Arr(items) => !items.is_empty(),
        Json::Obj(map) => !map.is_empty(),
        _ => true,
    }
}

fn spread<'a>(limit: &'a Json, into: &mut Vec<&'a Json>) -> bool {
    match limit {
        Json::Arr(items) if !items.is_empty() => items.iter().all(|item| spread(item, into)),
        other if restricts(other) => {
            into.push(other);
            true
        }
        _ => false,
    }
}

/// The single descriptions behind lists of alternatives, at any depth. One
/// alternative that restricts nothing makes the whole unrestricted.
fn flat<'a>(limits: &Limits<'a>) -> Limits<'a> {
    let mut out = Vec::new();
    for option in limits.as_ref()? {
        if !spread(option, &mut out) {
            return None;
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The limits of the property `key` of an object.
fn member<'a>(limits: &Limits<'a>, key: &str) -> Limits<'a> {
    let mut out = Vec::new();
    for option in flat(limits)? {
        match option.get(key) {
            Some(limit) if restricts(limit) => out.push(limit),
            // An alternative that leaves the property open.
            _ => return None,
        }
    }
    Some(out)
}

fn is_range(limit: &Json) -> bool {
    limit.as_object().is_some_and(|m| !m.is_empty() && m.keys().all(|k| matches!(k, "min" | "max" | "step")))
}

/// What is accepted for a number or a text.
#[derive(Default)]
struct Accepted<'a> {
    values: Vec<&'a Json>,
    ranges: Vec<&'a Json>,
}

impl<'a> Accepted<'a> {
    fn of(limits: &Limits<'a>) -> Option<Accepted<'a>> {
        let mut out = Accepted::default();
        for atom in flat(limits)? {
            match atom {
                range if is_range(range) => {
                    if !out.ranges.contains(&range) {
                        out.ranges.push(range);
                    }
                }
                // A description of something else; not a limit on a value.
                Json::Obj(_) => return None,
                value => {
                    if !out.values.contains(&value) {
                        out.values.push(value);
                    }
                }
            }
        }
        Some(out)
    }

    /// The smallest (`min`) or largest (`max`) value accepted, if every
    /// alternative has such a bound.
    fn bound(&self, key: &str) -> Option<Json> {
        let mut found: Option<&Json> = None;
        let candidates = self
            .ranges
            .iter()
            .map(|r| r.get(key).filter(|b| b.is_number()))
            .chain(self.values.iter().map(|v| Some(*v)));
        for candidate in candidates {
            let candidate = candidate?;
            let value = candidate.as_f64()?;
            let better =
                found.and_then(Json::as_f64).is_none_or(|best| if key == "min" { value < best } else { value > best });
            if better {
                found = Some(candidate);
            }
        }
        found.cloned()
    }

    /// In words, for the help text.
    fn described(&self) -> String {
        // 0.0 reads better as 0.
        let text = |v: &Json| match v {
            Json::Str(s) => s.clone(),
            Json::Float(f) if f.fract() == 0.0 && f.abs() < 1e15 => format!("{}", *f as i64),
            other => other.to_compact(),
        };
        let mut parts: Vec<String> = self.values.iter().map(|v| text(v)).collect();
        for range in &self.ranges {
            let part = |key: &str| range.get(key).filter(|b| b.is_number()).map(text);
            let mut said = match (part("min"), part("max")) {
                (Some(min), Some(max)) => format!("{min} to {max}"),
                (Some(min), None) => format!("{min} or more"),
                (None, Some(max)) => format!("up to {max}"),
                (None, None) => "any".to_string(),
            };
            if let Some(step) = part("step") {
                said.push_str(&format!(" in steps of {step}"));
            }
            parts.push(said);
        }
        parts.join("; ")
    }
}

// ---------------------------------------------------------------- schemas

/// Unwraps what pydantic wraps: a one-element `allOf`, and `anyOf [T,
/// null]` for an optional value. Returns the schema and whether `null` is
/// allowed. The wrapper's description, title and unit win.
fn plain(schema: &Json) -> (Json, bool) {
    let mut current = schema.clone();
    let mut nullable = false;
    for _ in 0..8 {
        let Json::Obj(map) = &current else { break };
        let (inner, wrapper) = if let Some([only]) = map.get("allOf").and_then(Json::as_array).map(Vec::as_slice) {
            (only.clone(), "allOf")
        } else if let Some(options) = map.get("anyOf").and_then(Json::as_array) {
            let real: Vec<&Json> = options.iter().filter(|o| o.str_at("type") != Some("null")).collect();
            if real.len() == options.len() || real.len() != 1 {
                nullable |= real.len() < options.len();
                break;
            }
            nullable = true;
            (real[0].clone(), "anyOf")
        } else {
            break;
        };
        let mut merged = inner.as_object().cloned().unwrap_or_default();
        for (key, value) in map.iter() {
            if key != wrapper && !(key == "default" && value.is_null()) {
                merged.insert(key, value.clone());
            }
        }
        current = Json::Obj(merged);
    }
    (current, nullable)
}

fn scalar_kind(schema: &Json) -> Option<&'static str> {
    match schema.str_at("type") {
        Some("number") => Some("number"),
        Some("integer") => Some("integer"),
        Some("string") => Some("text"),
        _ => None,
    }
}

fn has_reference(schema: &Json) -> bool {
    match schema {
        Json::Obj(map) => map.contains_key("$ref") || map.values().any(has_reference),
        Json::Arr(items) => items.iter().any(has_reference),
        _ => false,
    }
}

/// `number_cycles` reads better as "Number cycles".
fn label_of(key: &str) -> String {
    let spaced = key.replace('_', " ");
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => spaced,
    }
}

fn option(value: &Json) -> Json {
    obj! { "label" => value.as_str().map_or_else(|| value.to_compact(), str::to_string), "value" => value }
}

const LONG_TEXT: [&str; 8] =
    ["comment", "comments", "note", "notes", "remark", "remarks", "description", "observations"];

/// How many groups and lists a generated form nests; what lies deeper is
/// entered as JSON. Well inside what [`crate::forms::check_form`] accepts.
const MAX_NESTING: usize = 12;

struct Builder {
    notes: Vec<String>,
    /// How many groups and lists surround the fields being made.
    depth: usize,
}

impl Builder {
    /// The components for the properties of an object schema. `enforce` is
    /// false inside something optional: its fields cannot be required
    /// without making the whole required.
    fn fields(&mut self, object: &Json, limits: &Limits, enforce: bool, path: &str) -> Vec<Json> {
        let required: Vec<&str> =
            object.get("required").and_then(Json::as_array).into_iter().flatten().filter_map(Json::as_str).collect();
        let Some(properties) = object.get("properties").and_then(Json::as_object) else { return Vec::new() };
        self.depth += 1;
        let made = properties
            .iter()
            .filter_map(|(key, raw)| {
                // The name becomes the key of the field, and a key is a
                // plain name (see `forms::check_form`).
                if !crate::forms::usable_part(key) {
                    self.notes.push(format!(
                        "{path}{key} has no field: its name cannot be the key of a form field. Post it through the API instead."
                    ));
                    return None;
                }
                let (schema, nullable) = plain(raw);
                let needed = enforce && !nullable && required.contains(&key);
                Some(self.field(key, &schema, needed, &member(limits, key), &format!("{path}{key}")))
            })
            .collect();
        self.depth -= 1;
        made
    }

    fn field(&mut self, key: &str, schema: &Json, required: bool, limits: &Limits, path: &str) -> Json {
        let mut c = Map::new();
        let mut hints: Vec<String> = Vec::new();
        if let Some(text) = schema.str_at("description") {
            let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
            if !text.is_empty() {
                hints.push(text);
            }
        }
        let mut validate = Map::new();
        let unit = schema.str_at("unit").or_else(|| schema.str_at("units")).filter(|u| !u.is_empty());
        let default =
            schema.get("default").filter(|d| matches!(d, Json::Bool(_) | Json::Int(_) | Json::Float(_) | Json::Str(_)));
        let accepted = Accepted::of(limits);
        let choices: Option<Vec<Json>> = match (schema.get("enum").and_then(Json::as_array), schema.get("const")) {
            (Some(values), _) => Some(values.clone()),
            (None, Some(only)) => Some(vec![only.clone()]),
            _ => None,
        };
        let kind = schema.str_at("type");
        let mut nested: Option<(&str, Vec<Json>)> = None;

        let component = match (kind, &choices) {
            (_, Some(values)) => {
                // What the schema allows, less what the tenant does not accept.
                let kept: Vec<&Json> = match &accepted {
                    Some(a) if a.ranges.is_empty() => values.iter().filter(|v| a.values.contains(v)).collect(),
                    _ => values.iter().collect(),
                };
                c.insert("values", Json::Arr(kept.iter().map(|v| option(v)).collect()));
                if let [only] = kept.as_slice() {
                    c.insert("defaultValue", (*only).clone());
                }
                "select"
            }
            (Some("boolean"), _) => {
                let fixed = accepted.as_ref().and_then(|a| match a.values.as_slice() {
                    [Json::Bool(only)] => Some(*only),
                    _ => None,
                });
                if let Some(only) = fixed {
                    hints.push(format!("Accepted: {}.", if only { "yes" } else { "no" }));
                }
                // An unticked box is "no", not "not said".
                let start = fixed.or(default.and_then(Json::as_bool)).or(required.then_some(false));
                if let Some(start) = start {
                    c.insert("defaultValue", Json::Bool(start));
                }
                "checkbox"
            }
            (Some(number @ ("number" | "integer")), _) => match &accepted {
                Some(a) if a.ranges.is_empty() => {
                    c.insert("values", Json::Arr(a.values.iter().map(|v| option(v)).collect()));
                    if let [only] = a.values.as_slice() {
                        c.insert("defaultValue", (*only).clone());
                    }
                    if let Some(unit) = unit {
                        hints.push(format!("In {unit}."));
                    }
                    "select"
                }
                _ => {
                    if number == "integer" {
                        c.insert("decimalDigits", Json::Int(0));
                    }
                    let bound = |key: &str, in_schema: &str| {
                        accepted
                            .as_ref()
                            .and_then(|a| a.bound(key))
                            .or_else(|| schema.get(in_schema).filter(|b| b.is_number()).cloned())
                    };
                    if let Some(min) = bound("min", "minimum") {
                        validate.insert("min", min);
                    }
                    if let Some(max) = bound("max", "maximum") {
                        validate.insert("max", max);
                    }
                    if let Some(a) = &accepted {
                        hints.push(format!("Accepted: {}.", a.described()));
                    }
                    if let Some(unit) = unit {
                        c.insert("appearance", obj! { "suffixAdorner" => unit });
                    }
                    "number"
                }
            },
            (Some("string"), _) => match &accepted {
                Some(a) if a.ranges.is_empty() => {
                    c.insert("values", Json::Arr(a.values.iter().map(|v| option(v)).collect()));
                    if let [only] = a.values.as_slice() {
                        c.insert("defaultValue", (*only).clone());
                    }
                    "select"
                }
                _ => {
                    for (from, to) in [("minLength", "minLength"), ("maxLength", "maxLength"), ("pattern", "pattern")] {
                        if let Some(value) = schema.get(from) {
                            validate.insert(to, value.clone());
                        }
                    }
                    match schema.str_at("format") {
                        Some(format @ ("date" | "time" | "date-time")) => {
                            c.insert("subtype", Json::from(if format == "date-time" { "datetime" } else { format }));
                            validate = Map::new();
                            "datetime"
                        }
                        _ if LONG_TEXT.contains(&key) => "textarea",
                        _ => "textfield",
                    }
                }
            },
            (Some("object" | "array"), _) if self.depth >= MAX_NESTING => {
                self.as_json(&mut c, schema, path, "it lies deeper than a form nests")
            }
            (Some("object"), _)
                if schema.get("properties").and_then(Json::as_object).is_some_and(|p| !p.is_empty()) =>
            {
                nested = Some(("group", self.fields(schema, limits, required, &format!("{path}."))));
                "group"
            }
            (Some("array"), _) => {
                let fixed = schema.get("prefixItems").and_then(Json::as_array);
                let (item, _) = plain(schema.get("items").unwrap_or(&Json::Null));
                let of_tuple = fixed.and_then(|items| {
                    let first = scalar_kind(&plain(items.first()?).0)?;
                    items.iter().all(|i| scalar_kind(&plain(i).0) == Some(first)).then_some((first, items.len()))
                });
                if let Some((of, length)) = of_tuple {
                    c.insert("itemType", Json::from(of));
                    validate.insert("minItems", Json::Int(length as i64));
                    validate.insert("maxItems", Json::Int(length as i64));
                    let pair =
                        length == 2 && of != "text" && hints.iter().any(|h| h.to_lowercase().contains("uncertainty"));
                    if pair {
                        c.insert("itemLabels", Json::Arr(vec![Json::from("Value"), Json::from("Uncertainty")]));
                    }
                    if let Some(unit) = unit {
                        c.insert("appearance", obj! { "suffixAdorner" => unit });
                    }
                    "valuelist"
                } else if fixed.is_some() {
                    self.as_json(&mut c, schema, path, "its entries are of different kinds")
                } else if item.get("properties").and_then(Json::as_object).is_some_and(|p| !p.is_empty()) {
                    // Rows are added by whoever fills it in, so their
                    // fields can be required.
                    nested = Some(("dynamiclist", self.fields(&item, limits, true, &format!("{path}[]."))));
                    c.insert("defaultRepetitions", Json::Int(i64::from(required)));
                    "dynamiclist"
                } else if let (Some(of), None) = (scalar_kind(&item), item.get("enum")) {
                    // Lists of the ids of attached files: by name, or
                    // because the description says so.
                    let named = ["files", "attachments", "photos", "images", "pictures"]
                        .iter()
                        .any(|name| key == *name || key.ends_with(&format!("_{name}")));
                    let said = hints
                        .first()
                        .map(|h| h.to_lowercase())
                        .is_some_and(|h| h.contains("attached") || h.contains("attachment"));
                    let files = of == "text" && (named || said);
                    if files {
                        c.insert("multiple", Json::Bool(true));
                        "filepicker"
                    } else {
                        c.insert("itemType", Json::from(of));
                        for bound in ["minItems", "maxItems"] {
                            if let Some(value) = schema.get(bound) {
                                validate.insert(bound, value.clone());
                            }
                        }
                        let item_bound = |key: &str, in_schema: &str| {
                            accepted
                                .as_ref()
                                .and_then(|a| a.bound(key))
                                .or_else(|| item.get(in_schema).filter(|b| b.is_number()).cloned())
                        };
                        match &accepted {
                            Some(a) if a.ranges.is_empty() => {
                                c.insert("values", Json::Arr(a.values.iter().map(|v| option(v)).collect()));
                            }
                            _ if of != "text" => {
                                if let Some(min) = item_bound("min", "minimum") {
                                    validate.insert("min", min);
                                }
                                if let Some(max) = item_bound("max", "maximum") {
                                    validate.insert("max", max);
                                }
                                if let Some(a) = &accepted {
                                    hints.push(format!("Accepted: {}.", a.described()));
                                }
                            }
                            _ => {}
                        }
                        if let Some(unit) = unit {
                            c.insert("appearance", obj! { "suffixAdorner" => unit });
                        }
                        "valuelist"
                    }
                } else if let Some(values) = item.get("enum").and_then(Json::as_array) {
                    c.insert("values", Json::Arr(values.iter().map(option).collect()));
                    "checklist"
                } else {
                    self.as_json(&mut c, schema, path, "it is a list of something a form has no rows for")
                }
            }
            (Some("object"), _) => self.as_json(&mut c, schema, path, "its keys are not fixed"),
            (None, _) if schema.get("anyOf").is_some() || schema.get("oneOf").is_some() => {
                self.as_json(&mut c, schema, path, "it can be one of several kinds of value")
            }
            _ => self.as_json(&mut c, schema, path, "the schema does not say what kind of value it is"),
        };

        c.insert("type", Json::from(component));
        c.insert("label", Json::from(label_of(key)));
        match nested {
            Some((_, components)) => {
                c.insert("path", Json::from(key));
                c.insert("components", Json::Arr(components));
            }
            None => {
                c.insert("key", Json::from(key));
                if !matches!(component, "select" | "datetime" | "json") {
                    if let (Some(value), false) = (default, c.contains_key("defaultValue")) {
                        c.insert("defaultValue", value.clone());
                    }
                }
                // A required checkbox would have to be ticked.
                if required && component != "checkbox" {
                    validate.insert("required", Json::Bool(true));
                }
            }
        }
        if !hints.is_empty() {
            c.insert("description", Json::from(hints.join(" ")));
        }
        if !validate.is_empty() {
            c.insert("validate", Json::Obj(validate));
        }
        Json::Obj(c)
    }

    fn as_json(&mut self, c: &mut Map, schema: &Json, path: &str, why: &str) -> &'static str {
        // The schema travels with the field, unless it points elsewhere.
        if !has_reference(schema) && schema::check_schema(schema).is_ok() {
            c.insert("schema", schema.clone());
        }
        // Named numbers or texts get a row each in the browser; anything
        // else is typed as JSON, which whoever saves the form should know.
        let named_values = c.contains_key("schema")
            && schema.get("properties").is_none()
            && matches!(
                schema.pointer("/additionalProperties/type").and_then(Json::as_str),
                Some("number" | "integer" | "string")
            );
        if !named_values {
            self.notes.push(format!("{path} is entered as JSON: {why}."));
        }
        "json"
    }
}

// ------------------------------------------------------------------ forms

fn slug(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

/// The components for `schema`, narrowed by `limitations` (the
/// `limitations` member of a tenant's entry for the method: one set of
/// limits or a list of alternative sets; `null` for none).
pub fn components(schema: &Json, limitations: &Json) -> (Vec<Json>, Vec<String>) {
    let mut builder = Builder { notes: Vec::new(), depth: 0 };
    let resolved = schema::dereference(schema).unwrap_or_else(|problem| {
        builder
            .notes
            .push(format!("The schema could not be read in full ({problem}); parts of it are entered as JSON."));
        schema.clone()
    });
    let (root, _) = plain(&resolved);
    let limits: Limits = match limitations {
        Json::Arr(sets) => Some(sets.iter().collect()),
        other => Some(vec![other]),
    };
    let fields = builder.fields(&root, &flat(&limits), true, "");
    if fields.is_empty() && root.as_object().is_some_and(|m| m.keys().any(|k| k != "title" && k != "description")) {
        let open = root.get("properties").is_none() && root.str_at("type").is_none_or(|t| t != "object");
        if open {
            builder.notes.push("The schema does not describe an object with named properties, so there is nothing to make fields from.".into());
        }
    }
    (fields, builder.notes)
}

/// One form for one capability as `tenant` offers it.
pub fn form(
    tenant: &str,
    quantity: &str,
    method: &str,
    schema: &Json,
    limitations: &Json,
    purpose: Purpose,
) -> Generated {
    let no_limits = Json::Null;
    let (mut fields, notes) = components(schema, if purpose == Purpose::Request { limitations } else { &no_limits });
    if fields.is_empty() {
        let text = match purpose {
            Purpose::Request => "There is nothing to enter: this capability takes no parameters.",
            Purpose::Result => "There is nothing to enter: this capability defines no result data.",
        };
        fields.push(obj! { "type" => "text", "text" => text });
    }
    let tail = format!("{}-{}-{}", slug(quantity), slug(method), purpose.as_str());
    let head: String = slug(tenant).chars().take(80usize.saturating_sub(tail.len() + 1).min(32)).collect();
    let id: String = if head.is_empty() { tail } else { format!("{}-{tail}", head.trim_end_matches('-')) };
    let name = match purpose {
        Purpose::Request => format!("Ask {tenant} for {quantity} / {method}"),
        Purpose::Result => format!("{tenant}: result of {quantity} / {method}"),
    };
    let document = obj! {
        "type" => "default",
        "id" => id,
        "name" => name,
        // Where it came from, for whoever opens the file later.
        "generated" => obj! { "tenant" => tenant, "quantity" => quantity, "method" => method, "purpose" => purpose.as_str() },
        "components" => Json::Arr(fields),
    };
    Generated {
        quantity: quantity.into(),
        method: method.into(),
        purpose,
        id: id_of(&document),
        name,
        form: document,
        notes,
    }
}

fn id_of(document: &Json) -> String {
    document.str_at("id").unwrap_or_default().chars().take(80).collect()
}

/// The schemas of a capability: request parameters and result data.
pub struct Schemas<'a> {
    pub parameters: &'a Json,
    pub result: &'a Json,
}

/// All forms of a tenant spec (`name` and the `limitations` list of
/// `{quantity, method, limitations}`). `lookup` finds a capability's
/// schemas. Returns the forms and the capabilities that are not known.
pub fn for_tenant<'a>(
    name: &str,
    offers: &Json,
    lookup: impl Fn(&str, &str) -> Option<Schemas<'a>>,
) -> (Vec<Generated>, Vec<String>) {
    let mut forms = Vec::new();
    let mut unknown = Vec::new();
    for entry in offers.as_array().into_iter().flatten() {
        let (Some(quantity), Some(method)) = (entry.str_at("quantity"), entry.str_at("method")) else { continue };
        let Some(schemas) = lookup(quantity, method) else {
            unknown.push(format!("{quantity}/{method}"));
            continue;
        };
        let limitations = entry.get("limitations").unwrap_or(&Json::Null);
        forms.push(form(name, quantity, method, schemas.parameters, limitations, Purpose::Request));
        forms.push(form(name, quantity, method, schemas.result, limitations, Purpose::Result));
    }
    (forms, unknown)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::forms;

    fn j(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    fn find<'a>(components: &'a [Json], name: &str) -> &'a Json {
        components
            .iter()
            .find(|c| c.str_at("key") == Some(name) || c.str_at("path") == Some(name))
            .unwrap_or_else(|| panic!("no field {name}"))
    }

    fn submit(form: &Json, data: &str) -> Result<Json, String> {
        forms::check_form(form)?;
        let data = j(data);
        forms::validate_submission(form, data.as_object().unwrap(), &Map::new()).map(Json::Obj).map_err(|violations| {
            violations.iter().map(|v| format!("{}: {}", v.path, v.message)).collect::<Vec<_>>().join("; ")
        })
    }

    /// What pydantic emits: references, optional values, a tuple, a map.
    fn schema() -> Json {
        j(r##"{
            "$defs": {
                "Chemical": {"type": "object", "required": ["SMILES"],
                             "properties": {"SMILES": {"type": "string"}, "name": {"anyOf": [{"type": "string"}, {"type": "null"}], "default": null}}},
                "Component": {"type": "object", "required": ["chemical", "fraction", "fraction_type"],
                              "properties": {"chemical": {"allOf": [{"$ref": "#/$defs/Chemical"}], "description": "The chemical."},
                                             "fraction": {"type": "number"}, "fraction_type": {"type": "string"}}},
                "Meta": {"type": "object", "required": ["success"],
                         "properties": {"success": {"type": "boolean"}, "rating": {"anyOf": [{"type": "integer", "minimum": 0, "maximum": 5}, {"type": "null"}], "default": null}}}
            },
            "type": "object", "required": ["formulation", "meta", "values"],
            "properties": {
                "formulation": {"type": "array", "items": {"$ref": "#/$defs/Component"}},
                "temperature": {"anyOf": [{"type": "number"}, {"type": "null"}], "default": null, "unit": "kelvin",
                                "description": "The temperature\n    of the cell."},
                "quality": {"enum": ["low", "medium", "high"]},
                "values": {"type": "array", "items": {"type": "number"}, "unit": "siemens / meter"},
                "density": {"anyOf": [{"type": "array", "prefixItems": [{"type": "number"}, {"type": "number"}], "minItems": 2, "maxItems": 2}, {"type": "null"}],
                            "description": "The density and its uncertainty."},
                "meta": {"$ref": "#/$defs/Meta"},
                "extra": {"anyOf": [{"$ref": "#/$defs/Meta"}, {"type": "null"}], "default": null},
                "options": {"type": "object", "additionalProperties": {"anyOf": [{"type": "boolean"}, {"type": "integer"}]}},
                "data_files": {"type": "array", "items": {"type": "string"}},
                "comment": {"type": "string"}
            }
        }"##)
    }

    #[test]
    fn the_forms_of_the_published_capabilities_keep_to_the_rules_for_keys() {
        let mut made = 0;
        for capability in finales_schemas::capabilities() {
            let spec = capability.to_json();
            for (schema, purpose) in [
                (&spec["json_schema_specifications"], Purpose::Request),
                (&spec["json_schema_result_output"], Purpose::Result),
            ] {
                let form = form("Lab", capability.quantity, capability.method, schema, &Json::Null, purpose);
                forms::check_form(&form.form).unwrap_or_else(|e| panic!("{}: {e}", form.id));
                assert!(!form.notes.iter().any(|n| n.contains("has no field")), "{}: {:?}", form.id, form.notes);
                made += 1;
            }
        }
        assert!(made >= 4, "{made} forms");
    }

    #[test]
    fn names_that_cannot_be_keys_and_bottomless_nesting_are_left_to_the_api() {
        let odd = j(r#"{"type": "object", "properties": {
            "InChIKey": {"type": "string"}, "SMILES": {"type": "string"}, "C-rate": {"type": "number"},
            "__proto__": {"type": "string"}, "a.b": {"type": "string"}, "T (K)": {"type": "number"}
        }}"#);
        let (fields, notes) = components(&odd, &Json::Null);
        let keys: Vec<&str> = fields.iter().filter_map(|c| c.str_at("key")).collect();
        assert_eq!(keys, ["InChIKey", "SMILES", "C-rate"]);
        assert_eq!(notes.iter().filter(|n| n.contains("has no field")).count(), 3, "{notes:?}");

        // 40 objects inside each other: a form of bounded depth that passes.
        let mut deep = j(r#"{"type": "object", "properties": {"leaf": {"type": "number"}}}"#);
        for _ in 0..40 {
            deep = obj! { "type" => "object", "properties" => obj! { "inner" => deep } };
        }
        let made = form("Lab", "depth", "test", &deep, &Json::Null, Purpose::Result);
        forms::check_form(&made.form).unwrap();
        assert!(made.notes.iter().any(|n| n.contains("deeper than a form nests")), "{:?}", made.notes);
    }

    #[test]
    fn every_kind_of_property_gets_a_control() {
        let (fields, notes) = components(&schema(), &Json::Null);
        let kinds: Vec<(&str, &str)> =
            fields.iter().map(|c| (c.str_at("key").or(c.str_at("path")).unwrap(), c.str_at("type").unwrap())).collect();
        assert_eq!(
            kinds,
            [
                ("formulation", "dynamiclist"),
                ("temperature", "number"),
                ("quality", "select"),
                ("values", "valuelist"),
                ("density", "valuelist"),
                ("meta", "group"),
                ("extra", "group"),
                ("options", "json"),
                ("data_files", "filepicker"),
                ("comment", "textarea"),
            ]
        );
        let temperature = find(&fields, "temperature");
        assert_eq!(temperature.pointer("/appearance/suffixAdorner"), Some(&Json::from("kelvin")));
        assert_eq!(temperature.str_at("description"), Some("The temperature of the cell."));
        assert_eq!(temperature.pointer("/validate/required"), None, "it may be null");
        assert_eq!(find(&fields, "density")["itemLabels"], j(r#"["Value", "Uncertainty"]"#));
        assert_eq!(find(&fields, "density")["validate"], j(r#"{"minItems": 2, "maxItems": 2}"#));
        // Required fields of something optional are not required.
        let rows = find(&fields, "formulation")["components"].as_array().unwrap();
        assert_eq!(find(rows, "fraction").pointer("/validate/required"), Some(&Json::Bool(true)));
        let chemical = find(rows, "chemical")["components"].as_array().unwrap();
        assert_eq!(find(chemical, "SMILES").pointer("/validate/required"), Some(&Json::Bool(true)));
        let meta = find(&fields, "meta")["components"].as_array().unwrap();
        assert_eq!(find(meta, "success")["defaultValue"], Json::Bool(false), "unticked is no");
        assert_eq!(find(meta, "rating")["validate"], j(r#"{"min": 0, "max": 5}"#));
        let extra = find(&fields, "extra")["components"].as_array().unwrap();
        assert_eq!(find(extra, "success").get("defaultValue"), None);
        assert_eq!(notes, ["options is entered as JSON: its keys are not fixed."]);
    }

    #[test]
    fn what_a_generated_form_collects_fits_the_schema_it_was_made_from() {
        let made = form("Lab", "conductivity", "two_electrode", &schema(), &Json::Null, Purpose::Result);
        assert_eq!(made.id, "lab-conductivity-two_electrode-result");
        let entered = r#"{
            "formulation": [{"chemical": {"SMILES": "CCO", "name": ""}, "fraction": 1, "fraction_type": "molPerMol"}],
            "temperature": 298.15, "quality": "low", "values": [1.5, 1.6], "density": [0.79, 0.01],
            "meta": {"success": false, "rating": 4}, "options": {"stir": true, "rounds": 3},
            "data_files": ["a1"], "comment": "", "not_in_the_form": 1
        }"#;
        let stored = submit(&made.form, entered).unwrap();
        assert_eq!(stored.get("not_in_the_form"), None);
        assert_eq!(stored.get("comment"), None, "left empty is absent");
        schema::validate(&schema(), &stored).expect("the capability accepts it");

        let refused = |data: &str| submit(&made.form, data).unwrap_err();
        let base = r#""formulation": [], "meta": {"success": true}"#;
        assert!(refused(&format!("{{{base}}}")).contains("values"), "a required list");
        assert!(refused(&format!(r#"{{{base}, "values": [1], "density": [1]}}"#)).contains("density"));
        assert!(refused(&format!(r#"{{{base}, "values": ["x"]}}"#)).contains("values"));
        assert!(refused(&format!(r#"{{{base}, "values": [1], "options": {{"stir": "hard"}}}}"#)).contains("options"));
        assert!(refused(&format!(r#"{{{base}, "values": [1], "quality": "best"}}"#)).contains("quality"));
        assert!(refused(r#"{"formulation": [{"fraction": 1}], "values": [1], "meta": {"success": true}}"#)
            .contains("formulation"));
    }

    #[test]
    fn limitations_narrow_the_request_form() {
        let limitations = j(r#"[{
            "formulation": [[
                {"chemical": {"SMILES": "CCO"}, "fraction": [{"min": 0, "max": 0.6}], "fraction_type": ["molPerMol"]},
                {"chemical": {"SMILES": "CO"}, "fraction": [{"min": 0.1, "max": 0.2}], "fraction_type": ["molPerMol"]}
            ]],
            "temperature": [{"min": 243, "max": 333, "step": 0.5}, {"min": 400, "max": 500}],
            "quality": ["low", "high", "best"],
            "values": [{"min": 0, "max": 10}]
        }]"#);
        let made = form("ASAB", "conductivity", "two_electrode", &schema(), &limitations, Purpose::Request);
        let fields = made.form["components"].as_array().unwrap();
        let temperature = find(fields, "temperature");
        assert_eq!(temperature["validate"], j(r#"{"min": 243, "max": 500}"#));
        assert!(temperature
            .str_at("description")
            .unwrap()
            .ends_with("Accepted: 243 to 333 in steps of 0.5; 400 to 500."));
        assert_eq!(
            find(fields, "quality")["values"],
            j(r#"[{"label": "low", "value": "low"}, {"label": "high", "value": "high"}]"#)
        );
        assert_eq!(find(fields, "values")["validate"], j(r#"{"min": 0, "max": 10, "required": true}"#));
        let rows = find(fields, "formulation")["components"].as_array().unwrap();
        assert_eq!(find(rows, "fraction")["validate"], j(r#"{"min": 0, "max": 0.6, "required": true}"#));
        let kind = find(rows, "fraction_type");
        assert_eq!((kind.str_at("type"), kind.str_at("defaultValue")), (Some("select"), Some("molPerMol")));
        let chemical = find(rows, "chemical")["components"].as_array().unwrap();
        assert_eq!(find(chemical, "SMILES")["values"].as_array().unwrap().len(), 2);
        assert_eq!(find(chemical, "name").str_at("type"), Some("textfield"), "not limited");

        let ask = |data: &str| submit(&made.form, data);
        let rest = r#""values": [1], "meta": {"success": true}"#;
        let row = |smiles: &str, fraction: f64| {
            format!(
                r#"{{"formulation": [{{"chemical": {{"SMILES": "{smiles}"}}, "fraction": {fraction}, "fraction_type": "molPerMol"}}], {rest}}}"#
            )
        };
        ask(&row("CCO", 0.5)).unwrap();
        assert!(ask(&row("CCC", 0.5)).unwrap_err().contains("SMILES"));
        assert!(ask(&row("CCO", 0.7)).unwrap_err().contains("fraction"));
        assert!(ask(&format!(r#"{{"formulation": [], "temperature": 200, {rest}}}"#))
            .unwrap_err()
            .contains("temperature"));

        // The result form is not narrowed, and an alternative that leaves
        // a parameter open lifts its limit.
        let result = form("ASAB", "conductivity", "two_electrode", &schema(), &limitations, Purpose::Result);
        assert_eq!(find(result.form["components"].as_array().unwrap(), "temperature").get("validate"), None);
        let open = j(r#"[{"temperature": [{"min": 1, "max": 2}]}, {"quality": ["low"]}]"#);
        let (fields, _) = components(&schema(), &open);
        assert_eq!(find(&fields, "temperature").get("validate"), None);
        assert_eq!(find(&fields, "quality")["values"].as_array().unwrap().len(), 3);
        // A single allowed number becomes a choice of one.
        let (fields, _) = components(&schema(), &j(r#"{"temperature": 298.15}"#));
        assert_eq!(
            (find(&fields, "temperature").str_at("type"), &find(&fields, "temperature")["defaultValue"]),
            (Some("select"), &j("298.15"))
        );
    }

    #[test]
    fn a_tenant_spec_gives_two_forms_per_capability() {
        let (input, output) = (schema(), j(r#"{"type": "object", "properties": {}}"#));
        let offers = j(r#"[{"quantity": "conductivity", "method": "two_electrode", "limitations": []},
                           {"quantity": "density", "method": "unheard_of", "limitations": []}]"#);
        let (forms, unknown) = for_tenant("Sputter lab A (new)", &offers, |quantity, _| {
            (quantity == "conductivity").then_some(Schemas { parameters: &input, result: &output })
        });
        assert_eq!(unknown, ["density/unheard_of"]);
        let ids: Vec<&str> = forms.iter().map(|f| f.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "sputter-lab-a-new-conductivity-two_electrode-request",
                "sputter-lab-a-new-conductivity-two_electrode-result"
            ]
        );
        assert_eq!(forms[0].name, "Ask Sputter lab A (new) for conductivity / two_electrode");
        // No result data still makes a form that can be stored and shown.
        assert_eq!(forms[1].form["components"][0].str_at("type"), Some("text"));
        for made in &forms {
            forms::check_form(&made.form).unwrap();
        }
        assert_eq!(forms[0].to_json()["fields"], Json::Int(15));
    }
}
