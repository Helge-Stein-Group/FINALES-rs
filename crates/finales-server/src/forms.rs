//! Web forms.
//!
//! Forms are stored in the form-js JSON format that Camunda Modeler and
//! Camunda Tasklist use (`{"type": "default", "components": [...]}`), so
//! forms can be exchanged with those tools. What the browser submits is
//! never trusted: this module derives a JSON Schema from the form and
//! validates the submission with the same validator that checks requests
//! and results. A form is thus one more schema-backed contract, like a
//! capability.
//!
//! Supported components: `textfield`, `textarea`, `number`, `checkbox`,
//! `radio`, `select`, `checklist`, `taglist`, `datetime`, `filepicker`, `group`,
//! `dynamiclist`, the two kinds described below, and the display-only `text`, `html`, `image`, `spacer`,
//! `separator` and `button`. `conditional.hide` expressions are FEEL and
//! are evaluated here, on the server, for both rendering and validation.
//!
//! Two kinds are not in form-js. They exist so that every capability schema
//! has a form (see [`crate::formgen`]); Camunda's tools show them as unknown
//! fields.
//!
//! * `valuelist`: a list of numbers or texts (`itemType`: `number`,
//!   `integer` or `text`), with `validate.minItems`, `maxItems`, `min` and
//!   `max`, optionally limited to `values`. With `minItems` equal to
//!   `maxItems` it has that many entries, named by `itemLabels`.
//! * `json`: any JSON value, checked against the component's `schema`.

use finales_core::feel::{self, Scope};
use finales_core::schema::{self, Violation};
use finales_core::{obj, Json, Map};

/// Components that carry no data.
const DISPLAY_ONLY: [&str; 9] =
    ["text", "html", "image", "spacer", "separator", "button", "iframe", "table", "expression"];
const CONTAINERS: [&str; 2] = ["group", "dynamiclist"];
const MAX_DEPTH: usize = 16;
/// The most parts a dotted key may have, counted from the top of the form
/// (the paths of the groups and lists around a field included).
pub const MAX_KEY_PARTS: usize = 16;
/// The most components a form may hold, at all levels together.
pub const MAX_COMPONENTS: usize = 2_000;
const MAX_PART_CHARS: usize = 100;
/// Names a browser gives a meaning of its own on every object.
const RESERVED_PARTS: [&str; 3] = ["__proto__", "constructor", "prototype"];

/// Whether `part` can be one part of a key or path: a letter or `_`, then
/// letters, digits, `_` and `-`.
pub fn usable_part(part: &str) -> bool {
    let mut bytes = part.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_')
        && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
        && part.len() <= MAX_PART_CHARS
        && !RESERVED_PARTS.contains(&part)
}

/// The number of parts of the dotted `path`, those `above` it included, if
/// a form may use it there. Stored forms were checked more strictly (see
/// [`check_form`]); this is what evaluation insists on for any form.
fn parts_of(path: &str, above: usize) -> Option<usize> {
    let mut count = above;
    for part in path.split('.') {
        count += 1;
        if count > MAX_KEY_PARTS || part.is_empty() || RESERVED_PARTS.contains(&part) {
            return None;
        }
    }
    Some(count)
}

/// Checks a key or path of the component called `label` and returns the
/// number of its parts, those above it included.
fn check_path(label: &str, what: &str, path: &str, above: usize) -> Result<usize, String> {
    if path.split('.').count() > MAX_KEY_PARTS {
        return Err(format!("\"{label}\": the {what} has more than {MAX_KEY_PARTS} parts"));
    }
    if let Some(part) = path.split('.').find(|part| !usable_part(part)) {
        return Err(if RESERVED_PARTS.contains(&part) {
            format!("\"{label}\": the {what} must not contain {part}")
        } else {
            format!(
                "\"{label}\": the {what} is not usable; each part between dots starts with a letter or _ and holds letters, digits, _ and - only"
            )
        });
    }
    parts_of(path, above).ok_or_else(|| format!("\"{label}\": the {what} has more than {MAX_KEY_PARTS} parts"))
}

fn components(node: &Json) -> &[Json] {
    node.get("components").and_then(Json::as_array).map_or(&[], Vec::as_slice)
}

fn key_of(component: &Json) -> Option<&str> {
    component.str_at("key").map(str::trim).filter(|k| !k.is_empty())
}

fn path_of(component: &Json) -> Option<&str> {
    component.str_at("path").map(str::trim).filter(|k| !k.is_empty())
}

/// Checks that `form` is a well-formed form document.
pub fn check_form(form: &Json) -> Result<(), String> {
    if form.as_object().is_none() {
        return Err("a form must be a JSON object".into());
    }
    if form.get("components").and_then(Json::as_array).is_none() {
        return Err("a form needs a \"components\" list".into());
    }
    let mut seen = Seen { keys: std::collections::BTreeSet::new(), components: 0 };
    check_components(components(form), "", &mut seen, 0)
}

/// What [`check_form`] has come across so far.
struct Seen {
    keys: std::collections::BTreeSet<String>,
    components: usize,
}

fn check_components(list: &[Json], prefix: &str, seen: &mut Seen, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("the form is nested too deeply".into());
    }
    // The parts of the paths around these components.
    let above = prefix.split('.').count() - 1;
    for (index, component) in list.iter().enumerate() {
        seen.components += 1;
        if seen.components > MAX_COMPONENTS {
            return Err(format!("a form holds at most {MAX_COMPONENTS} components"));
        }
        let kind = component.str_at("type").ok_or_else(|| format!("component {} has no \"type\"", index + 1))?;
        let label = component.str_at("label").filter(|l| !l.is_empty()).unwrap_or(kind);
        if let Some(condition) = component.pointer("/conditional/hide").and_then(Json::as_str) {
            let source = feel::expression_of(condition).unwrap_or(condition);
            feel::parse(source).map_err(|e| format!("\"{label}\": the hide condition is not valid: {e}"))?;
        }
        if let Some(pattern) = component.pointer("/validate/pattern").and_then(Json::as_str) {
            finales_core::regex::Regex::new(pattern).map_err(|e| format!("\"{label}\": {e}"))?;
        }
        if let (true, Some(given)) = (kind == "json", component.get("schema")) {
            schema::check_schema(given).map_err(|e| format!("\"{label}\": its schema is not valid: {e}"))?;
        }
        if CONTAINERS.contains(&kind) {
            let nested = match path_of(component) {
                Some(path) => {
                    check_path(label, "path", path, above)?;
                    format!("{prefix}{path}.")
                }
                None if kind == "dynamiclist" => return Err(format!("\"{label}\": a list needs a path")),
                None => prefix.to_string(),
            };
            check_components(components(component), &nested, seen, depth + 1)?;
        } else if !DISPLAY_ONLY.contains(&kind) {
            let key = key_of(component).ok_or_else(|| format!("\"{label}\" ({kind}) needs a key"))?;
            check_path(label, "key", key, above)?;
            let full = format!("{prefix}{key}");
            if !seen.keys.insert(full.clone()) {
                return Err(format!("the key {full} is used by more than one field"));
            }
        }
    }
    Ok(())
}

/// A JSON object schema under construction.
#[derive(Default)]
struct Shape {
    properties: Vec<(String, Property)>,
    required: Vec<String>,
}

enum Property {
    Leaf(Json),
    Nested(Shape),
}

impl Shape {
    fn nested(&mut self, name: &str) -> &mut Shape {
        let index = match self.properties.iter().position(|(n, p)| n == name && matches!(p, Property::Nested(_))) {
            Some(i) => i,
            None => {
                self.properties.push((name.to_string(), Property::Nested(Shape::default())));
                self.properties.len() - 1
            }
        };
        match &mut self.properties[index].1 {
            Property::Nested(shape) => shape,
            Property::Leaf(_) => unreachable!("index points at a nested shape"),
        }
    }

    /// Adds a field at a dotted path such as `sample.id`. A loop, not a
    /// recursion: the path comes from whoever wrote the form.
    fn add(&mut self, path: &str, schema: Json, required: bool) {
        let mut shape = self;
        let mut parts = path.split('.').peekable();
        while let Some(part) = parts.next() {
            if parts.peek().is_none() {
                if required {
                    shape.required.push(part.to_string());
                }
                shape.properties.push((part.to_string(), Property::Leaf(schema)));
                return;
            }
            if required && !shape.required.iter().any(|r| r == part) {
                shape.required.push(part.to_string());
            }
            shape = shape.nested(part);
        }
    }

    fn at(&mut self, path: Option<&str>) -> &mut Shape {
        match path {
            None => self,
            Some(path) => path.split('.').fold(self, |shape, part| shape.nested(part)),
        }
    }

    fn to_schema(&self) -> Json {
        let mut properties = Map::new();
        for (name, property) in &self.properties {
            properties.insert(
                name.as_str(),
                match property {
                    Property::Leaf(schema) => schema.clone(),
                    Property::Nested(shape) => shape.to_schema(),
                },
            );
        }
        let mut out = Map::new();
        out.insert("type", Json::from("object"));
        out.insert("properties", Json::Obj(properties));
        if !self.required.is_empty() {
            out.insert("required", Json::Arr(self.required.iter().map(|r| Json::from(r.as_str())).collect()));
        }
        Json::Obj(out)
    }

    /// Keeps only what the form asks for.
    fn project(&self, data: &Map) -> Map {
        let mut out = Map::new();
        for (name, property) in &self.properties {
            match (property, data.get(name)) {
                (Property::Leaf(schema), Some(value)) => {
                    out.insert(name.as_str(), project_leaf(schema, value));
                }
                (Property::Nested(shape), Some(Json::Obj(inner))) => {
                    let projected = shape.project(inner);
                    if !projected.is_empty() {
                        out.insert(name.as_str(), Json::Obj(projected));
                    }
                }
                _ => {}
            }
        }
        out
    }
}

/// For lists of objects, drops item keys the form does not define.
fn project_leaf(schema: &Json, value: &Json) -> Json {
    let item_properties = schema.pointer("/items/properties").and_then(Json::as_object);
    match (item_properties, value) {
        (Some(properties), Json::Arr(items)) => Json::Arr(
            items
                .iter()
                .map(|item| match item {
                    Json::Obj(map) => Json::Obj(
                        map.iter()
                            .filter(|(k, _)| properties.contains_key(k))
                            .map(|(k, v)| (k.to_string(), v.clone()))
                            .collect(),
                    ),
                    other => other.clone(),
                })
                .collect(),
        ),
        _ => value.clone(),
    }
}

fn number_of(value: Option<&Json>) -> Option<Json> {
    match value? {
        n if n.is_number() => Some(n.clone()),
        Json::Str(s) => s.trim().parse::<f64>().ok().map(Json::Float),
        _ => None,
    }
}

fn allowed_values(component: &Json) -> Option<Vec<Json>> {
    let values = component.get("values")?.as_array()?;
    Some(values.iter().filter_map(|v| v.get("value").cloned()).collect())
}

const EMAIL: &str = r"^[^@\s]+@[^@\s]+\.[^@\s]+$";
const PHONE: &str = r"^[+]?[\d\s().-]{5,}$";

fn field_schema(component: &Json, kind: &str, required: bool) -> Json {
    let validate = &component["validate"];
    let mut schema = Map::new();
    match kind {
        "textfield" | "textarea" => {
            schema.insert("type", Json::from("string"));
            if let Some(min) = validate.get("minLength").and_then(Json::as_i64) {
                schema.insert("minLength", Json::Int(min));
            } else if required {
                schema.insert("minLength", Json::Int(1));
            }
            if let Some(max) = validate.get("maxLength").and_then(Json::as_i64) {
                schema.insert("maxLength", Json::Int(max));
            }
            match (validate.str_at("pattern"), validate.str_at("validationType")) {
                (Some(pattern), _) if !pattern.is_empty() => schema.insert("pattern", Json::from(pattern)),
                (_, Some("email")) => schema.insert("pattern", Json::from(EMAIL)),
                (_, Some("phone")) => schema.insert("pattern", Json::from(PHONE)),
                _ => None,
            };
        }
        "number" => {
            let whole = component.get("decimalDigits").and_then(Json::as_i64) == Some(0);
            schema.insert("type", Json::from(if whole { "integer" } else { "number" }));
            if let Some(min) = number_of(validate.get("min")) {
                schema.insert("minimum", min);
            }
            if let Some(max) = number_of(validate.get("max")) {
                schema.insert("maximum", max);
            }
        }
        "checkbox" => {
            schema.insert("type", Json::from("boolean"));
            if required {
                // A required checkbox must be ticked, as in form-js.
                schema.insert("const", Json::Bool(true));
            }
        }
        "radio" | "select" => {
            if let Some(values) = allowed_values(component) {
                schema.insert("enum", Json::Arr(values));
            }
        }
        "checklist" | "taglist" => {
            schema.insert("type", Json::from("array"));
            if let Some(values) = allowed_values(component) {
                schema.insert("items", obj! { "enum" => Json::Arr(values) });
            }
            if required {
                schema.insert("minItems", Json::Int(1));
            }
        }
        "filepicker" => {
            // The ids of the attachments that were uploaded for the field.
            schema.insert("type", Json::from("array"));
            schema.insert("items", obj! { "type" => "string" });
            if required {
                schema.insert("minItems", Json::Int(1));
            }
        }
        "datetime" => {
            schema.insert("type", Json::from("string"));
            if required {
                schema.insert("minLength", Json::Int(1));
            }
        }
        "valuelist" => {
            let of = match component.str_at("itemType") {
                Some("integer") => "integer",
                Some("text" | "string") => "string",
                _ => "number",
            };
            let mut items = Map::new();
            items.insert("type", Json::from(of));
            if let Some(values) = allowed_values(component).filter(|v| !v.is_empty()) {
                items.insert("enum", Json::Arr(values));
            }
            if of != "string" {
                if let Some(min) = number_of(validate.get("min")) {
                    items.insert("minimum", min);
                }
                if let Some(max) = number_of(validate.get("max")) {
                    items.insert("maximum", max);
                }
            }
            schema.insert("type", Json::from("array"));
            schema.insert("items", Json::Obj(items));
            match validate.get("minItems").and_then(Json::as_i64) {
                Some(min) => schema.insert("minItems", Json::Int(min)),
                None if required => schema.insert("minItems", Json::Int(1)),
                None => None,
            };
            if let Some(max) = validate.get("maxItems").and_then(Json::as_i64) {
                schema.insert("maxItems", Json::Int(max));
            }
        }
        "json" => {
            if let Some(Json::Obj(given)) = component.get("schema") {
                schema = given.clone();
            }
        }
        _ => {}
    }
    if let Some(label) = component.str_at("label").or_else(|| component.str_at("dateLabel")) {
        schema.insert("title", Json::from(label));
    }
    Json::Obj(schema)
}

struct Walker<'a> {
    scope: Scope<'a>,
    hidden: Vec<String>,
    /// How many more components are looked at (see [`MAX_COMPONENTS`]).
    left: usize,
}

impl Walker<'_> {
    fn is_hidden(&mut self, component: &Json) -> bool {
        let Some(condition) = component.pointer("/conditional/hide").and_then(Json::as_str) else { return false };
        // A condition that cannot be evaluated leaves the field visible:
        // showing too much is the safe failure for a form.
        let hidden = feel::evaluate_condition(condition, &self.scope).ok() == Some(Json::Bool(true));
        if hidden {
            let name = component.str_at("id").or_else(|| key_of(component)).or_else(|| path_of(component));
            self.hidden.extend(name.map(str::to_string));
        }
        hidden
    }

    /// `above` counts the parts of the paths around `list`. A form that
    /// was not checked (one sent along for a preview) may break the rules
    /// of [`check_form`]: what is too deep, too much or not a usable key
    /// is left out instead of being followed.
    fn walk(&mut self, list: &[Json], shape: &mut Shape, depth: usize, above: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for component in list {
            if self.left == 0 {
                return;
            }
            self.left -= 1;
            let Some(kind) = component.str_at("type") else { continue };
            if self.is_hidden(component) {
                continue;
            }
            match kind {
                "group" => {
                    let path = path_of(component);
                    let Some(parts) = path.map_or(Some(above), |path| parts_of(path, above)) else { continue };
                    self.walk(components(component), shape.at(path), depth + 1, parts);
                }
                "dynamiclist" => {
                    let Some(path) = path_of(component) else { continue };
                    let Some(parts) = parts_of(path, above) else { continue };
                    let mut item = Shape::default();
                    self.walk(components(component), &mut item, depth + 1, parts);
                    shape.add(path, obj! { "type" => "array", "items" => item.to_schema() }, false);
                }
                kind if DISPLAY_ONLY.contains(&kind) => {}
                kind => {
                    let Some(key) = key_of(component).filter(|key| parts_of(key, above).is_some()) else { continue };
                    let required = component.pointer("/validate/required").and_then(Json::as_bool) == Some(true)
                        && component.get("readonly").and_then(Json::as_bool) != Some(true)
                        && component.get("disabled").and_then(Json::as_bool) != Some(true);
                    shape.add(key, field_schema(component, kind, required), required);
                }
            }
        }
    }
}

/// Removes what an empty form control submits (`null`, `""`), so that
/// "left empty" and "absent" mean the same.
fn without_blanks(data: &Map) -> Map {
    let mut out = Map::new();
    for (key, value) in data.iter() {
        match value {
            Json::Null => {}
            Json::Str(s) if s.is_empty() => {}
            Json::Obj(inner) => {
                let cleaned = without_blanks(inner);
                if !cleaned.is_empty() {
                    out.insert(key, Json::Obj(cleaned));
                }
            }
            Json::Arr(items) => {
                let cleaned = items
                    .iter()
                    .map(|i| match i {
                        Json::Obj(inner) => Json::Obj(without_blanks(inner)),
                        other => other.clone(),
                    })
                    .collect();
                out.insert(key, Json::Arr(cleaned));
            }
            other => {
                out.insert(key, other.clone());
            }
        }
    }
    out
}

/// The outcome of looking at a form together with what was entered so far.
pub struct Evaluation {
    /// JSON Schema the submission must satisfy, given the visible fields.
    pub schema: Json,
    /// Ids (or keys) of the components that are currently hidden.
    pub hidden: Vec<String>,
    /// The entered data reduced to the visible fields of the form.
    pub data: Map,
    pub violations: Vec<Violation>,
}

/// Evaluates `form` against the entered `data`. `context` holds the
/// variables the form was opened with (process variables for a task),
/// which conditions may refer to.
pub fn evaluate(form: &Json, data: &Map, context: &Map) -> Evaluation {
    let cleaned = without_blanks(data);
    let mut walker =
        Walker { scope: Scope::new().layer(context).layer(&cleaned), hidden: Vec::new(), left: MAX_COMPONENTS };
    let mut shape = Shape::default();
    walker.walk(components(form), &mut shape, 0, 0);
    let hidden = walker.hidden;
    let schema = shape.to_schema();
    let projected = shape.project(&cleaned);
    let violations = schema::validate(&schema, &Json::Obj(projected.clone())).err().unwrap_or_default();
    Evaluation { schema, hidden, data: projected, violations }
}

/// Validates a submission; on success returns the data to store.
pub fn validate_submission(form: &Json, data: &Map, context: &Map) -> Result<Map, Vec<Violation>> {
    let evaluation = evaluate(form, data, context);
    if evaluation.violations.is_empty() {
        Ok(evaluation.data)
    } else {
        Err(evaluation.violations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    fn map(text: &str) -> Map {
        j(text).as_object().cloned().unwrap()
    }

    /// A form as Camunda Modeler exports it.
    const ORDER: &str = r#"{
      "executionPlatform": "Camunda Cloud", "executionPlatformVersion": "8.6.0", "schemaVersion": 16,
      "exporter": {"name": "Camunda Modeler", "version": "5.28.0"},
      "id": "Form_order", "type": "default",
      "components": [
        {"type": "text", "text": "Order a batch of electrolyte", "id": "Field_0"},
        {"type": "textfield", "key": "requester.email", "label": "E-mail", "id": "Field_1",
         "validate": {"required": true, "validationType": "email"}},
        {"type": "number", "key": "volume", "label": "Volume", "id": "Field_2",
         "appearance": {"suffixAdorner": "mL"}, "validate": {"required": true, "min": 1, "max": "500"}},
        {"type": "select", "key": "urgency", "label": "Urgency", "id": "Field_3",
         "values": [{"label": "Normal", "value": "normal"}, {"label": "Urgent", "value": "urgent"}]},
        {"type": "textarea", "key": "justification", "label": "Why is it urgent?", "id": "Field_4",
         "validate": {"required": true, "minLength": 10},
         "conditional": {"hide": "=urgency != \"urgent\""}},
        {"type": "checkbox", "key": "confirmed", "label": "Budget is available", "id": "Field_5",
         "validate": {"required": true}},
        {"type": "group", "label": "Delivery", "path": "delivery", "id": "Field_6", "components": [
          {"type": "textfield", "key": "lab", "label": "Lab", "id": "Field_7"},
          {"type": "datetime", "subtype": "date", "key": "date", "dateLabel": "Date", "id": "Field_8"}
        ]},
        {"type": "dynamiclist", "path": "components", "label": "Components", "id": "Field_9", "components": [
          {"type": "textfield", "key": "smiles", "label": "SMILES", "validate": {"required": true}},
          {"type": "number", "key": "fraction", "label": "Fraction", "validate": {"min": 0, "max": 1}}
        ]},
        {"type": "checklist", "key": "tests", "label": "Tests", "id": "Field_10",
         "values": [{"label": "Conductivity", "value": "conductivity"}, {"label": "Density", "value": "density"}]},
        {"type": "button", "action": "submit", "label": "Submit", "id": "Field_11"}
      ]
    }"#;

    fn errors(data: &str) -> Vec<String> {
        match validate_submission(&j(ORDER), &map(data), &Map::new()) {
            Ok(_) => Vec::new(),
            Err(v) => v.iter().map(Violation::to_string).collect(),
        }
    }

    #[test]
    fn accepts_a_camunda_form_document() {
        assert_eq!(check_form(&j(ORDER)), Ok(()));
    }

    #[test]
    fn a_complete_submission_is_reduced_to_the_form_fields() {
        let data = r#"{
            "requester": {"email": "ada@example.org", "role": "injected"},
            "volume": 250, "urgency": "normal", "confirmed": true, "justification": "",
            "delivery": {"lab": "B2", "date": "2026-12-01"},
            "components": [{"smiles": "CO", "fraction": 0.4, "extra": 1}],
            "tests": ["density"], "admin": true
        }"#;
        let accepted = validate_submission(&j(ORDER), &map(data), &Map::new()).unwrap();
        assert_eq!(
            Json::Obj(accepted),
            j(r#"{"requester": {"email": "ada@example.org"}, "volume": 250, "urgency": "normal",
                  "confirmed": true, "delivery": {"lab": "B2", "date": "2026-12-01"},
                  "components": [{"smiles": "CO", "fraction": 0.4}], "tests": ["density"]}"#)
        );
    }

    #[test]
    fn violations_point_at_the_fields() {
        assert_eq!(
            errors(
                r#"{"volume": 900, "urgency": "whenever", "confirmed": false,
                       "components": [{"fraction": 2}], "tests": ["taste"]}"#
            ),
            [
                "/requester: is required",
                "/volume: must be at most 500.0",
                "/urgency: must be one of: \"normal\", \"urgent\"",
                "/confirmed: must equal true",
                "/components/0/smiles: is required",
                "/components/0/fraction: must be at most 1",
                "/tests/0: must be one of: \"conductivity\", \"density\"",
            ]
        );
        assert_eq!(
            errors(r#"{"requester": {"email": "not-an-address"}, "volume": 5, "confirmed": true}"#),
            [format!("/requester/email: does not match the pattern {EMAIL}")]
        );
    }

    #[test]
    fn hidden_fields_are_neither_required_nor_stored() {
        let base = r#""requester": {"email": "a@b.co"}, "volume": 5, "confirmed": true"#;
        // Not urgent: the justification is hidden and ignored.
        let calm = format!(r#"{{{base}, "urgency": "normal", "justification": "leftover text"}}"#);
        let evaluation = evaluate(&j(ORDER), &map(&calm), &Map::new());
        assert!(evaluation.violations.is_empty());
        assert_eq!(evaluation.hidden, ["Field_4"]);
        assert!(!evaluation.data.contains_key("justification"));
        // Urgent: now it is required.
        let urgent = format!(r#"{{{base}, "urgency": "urgent"}}"#);
        assert_eq!(errors(&urgent), ["/justification: is required"]);
        let short = format!(r#"{{{base}, "urgency": "urgent", "justification": "soon"}}"#);
        assert_eq!(errors(&short), ["/justification: must be at least 10 characters long"]);
    }

    #[test]
    fn conditions_can_use_the_variables_the_form_was_opened_with() {
        let form = j(r#"{"components": [
            {"type": "number", "key": "discount", "conditional": {"hide": "=amount < 1000"}, "validate": {"required": true}}
        ]}"#);
        assert!(validate_submission(&form, &Map::new(), &map(r#"{"amount": 50}"#)).is_ok());
        assert!(validate_submission(&form, &Map::new(), &map(r#"{"amount": 5000}"#)).is_err());
    }

    #[test]
    fn malformed_forms_are_rejected_with_a_reason() {
        for (form, reason) in [
            (r#"[]"#, "must be a JSON object"),
            (r#"{}"#, "needs a \"components\" list"),
            (r#"{"components": [{"label": "x"}]}"#, "has no \"type\""),
            (r#"{"components": [{"type": "textfield", "label": "Name"}]}"#, "\"Name\" (textfield) needs a key"),
            (
                r#"{"components": [{"type": "number", "key": "a"}, {"type": "number", "key": "a"}]}"#,
                "used by more than one field",
            ),
            (r#"{"components": [{"type": "dynamiclist", "label": "Rows"}]}"#, "a list needs a path"),
            (
                r#"{"components": [{"type": "textfield", "key": "a", "conditional": {"hide": "= 1 +"}}]}"#,
                "hide condition is not valid",
            ),
            (
                r#"{"components": [{"type": "textfield", "key": "a", "validate": {"pattern": "("}}]}"#,
                "regular expression",
            ),
        ] {
            let error = check_form(&j(form)).unwrap_err();
            assert!(error.contains(reason), "{form}: {error}");
        }
    }

    fn field(key: &str) -> Json {
        obj! { "components" => vec![obj! { "type" => "textfield", "label" => "Name", "key" => key }] }
    }

    #[test]
    fn keys_are_plain_names_with_a_bounded_number_of_parts() {
        for key in ["InChIKey", "SMILES", "sample.id", "_private", "run-2", "a.b.c.d.e.f.g.h.i.j.k.l.m.n.o.p"] {
            assert_eq!(check_form(&field(key)), Ok(()), "{key}");
        }
        for (key, reason) in [
            ("__proto__.polluted", "must not contain __proto__"),
            ("a.constructor.b", "must not contain constructor"),
            ("prototype", "must not contain prototype"),
            ("a..b", "not usable"),
            (".a", "not usable"),
            ("2nd", "not usable"),
            ("with space", "not usable"),
            ("a[0]", "not usable"),
            ("a.b.c.d.e.f.g.h.i.j.k.l.m.n.o.p.q", "more than 16 parts"),
        ] {
            let error = check_form(&field(key)).unwrap_err();
            assert!(error.contains(reason), "{key}: {error}");
        }
        // The paths of groups and lists follow the same rules and count.
        let nested = |path: &str, key: &str| {
            obj! { "components" => vec![obj! { "type" => "group", "label" => "Group", "path" => path, "components" => vec![obj! { "type" => "number", "key" => key }] }] }
        };
        assert_eq!(check_form(&nested("a.b", "c")), Ok(()));
        assert!(check_form(&nested("__proto__", "c")).unwrap_err().contains("the path must not contain"));
        assert!(check_form(&nested("a.b.c.d.e.f.g.h", "i.j.k.l.m.n.o.p.q")).unwrap_err().contains("more than 16"));
        // And there is an end to how much a form holds.
        let many = |n: usize| {
            let fields: Vec<Json> = (0..n).map(|i| obj! { "type" => "number", "key" => format!("f{i}") }).collect();
            obj! { "components" => fields }
        };
        assert_eq!(check_form(&many(MAX_COMPONENTS)), Ok(()));
        assert!(check_form(&many(MAX_COMPONENTS + 1)).unwrap_err().contains("at most 2000 components"));
    }

    /// A form that was never checked is evaluated all the same (a preview
    /// in the form editor): what breaks the rules is left out.
    #[test]
    fn an_unchecked_form_cannot_overflow_the_stack_or_name_reserved_keys() {
        let deep = vec!["a"; 200_000].join(".");
        let form = obj! { "components" => vec![
            obj! { "type" => "textfield", "key" => deep.as_str(), "validate" => obj! { "required" => true } },
            obj! { "type" => "textfield", "key" => "__proto__.x" },
            obj! { "type" => "group", "path" => deep.as_str(), "components" => vec![obj! { "type" => "number", "key" => "n" }] },
            obj! { "type" => "dynamiclist", "path" => "constructor", "components" => vec![obj! { "type" => "number", "key" => "n" }] },
            obj! { "type" => "number", "key" => "kept" },
        ] };
        let evaluation = evaluate(&form, &map(r#"{"kept": 1, "__proto__": {"x": "y"}}"#), &Map::new());
        assert_eq!(evaluation.schema["properties"].as_object().unwrap().keys().collect::<Vec<_>>(), ["kept"]);
        assert_eq!(Json::Obj(evaluation.data), j(r#"{"kept": 1}"#));
        assert!(evaluation.violations.is_empty());

        // 16 parts are followed, in a loop.
        let sixteen = "a.b.c.d.e.f.g.h.i.j.k.l.m.n.o.p";
        let evaluation = evaluate(&field(sixteen), &Map::new(), &Map::new());
        assert!(evaluation.schema.pointer("/properties/a/properties/b/properties/c").is_some());

        // No more than the first 2,000 components are looked at.
        let fields: Vec<Json> = (0..5000).map(|i| obj! { "type" => "number", "key" => format!("f{i}") }).collect();
        let evaluation = evaluate(&obj! { "components" => fields }, &Map::new(), &Map::new());
        assert_eq!(evaluation.schema["properties"].as_object().unwrap().len(), MAX_COMPONENTS);
    }

    #[test]
    fn the_example_forms_pass() {
        let dir = concat!(env!("CARGO_MANIFEST_DIR"), "/../../examples/forms");
        let mut checked = 0;
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            let form = j(&std::fs::read_to_string(&path).unwrap());
            assert_eq!(check_form(&form), Ok(()), "{}", path.display());
            checked += 1;
        }
        assert!(checked >= 10);
    }
}
