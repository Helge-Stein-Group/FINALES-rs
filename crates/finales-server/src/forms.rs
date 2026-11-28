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
    let mut keys = Vec::new();
    check_components(components(form), "", &mut keys, 0)
}

fn check_components(list: &[Json], prefix: &str, keys: &mut Vec<String>, depth: usize) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("the form is nested too deeply".into());
    }
    for (index, component) in list.iter().enumerate() {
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
                Some(path) => format!("{prefix}{path}."),
                None if kind == "dynamiclist" => return Err(format!("\"{label}\": a list needs a path")),
                None => prefix.to_string(),
            };
            check_components(components(component), &nested, keys, depth + 1)?;
        } else if !DISPLAY_ONLY.contains(&kind) {
            let key = key_of(component).ok_or_else(|| format!("\"{label}\" ({kind}) needs a key"))?;
            let full = format!("{prefix}{key}");
            if keys.contains(&full) {
                return Err(format!("the key {full} is used by more than one field"));
            }
            keys.push(full);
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

    /// Adds a field at a dotted path such as `sample.id`.
    fn add(&mut self, path: &str, schema: Json, required: bool) {
        match path.split_once('.') {
            Some((head, rest)) => {
                if required && !self.required.iter().any(|r| r == head) {
                    self.required.push(head.to_string());
                }
                self.nested(head).add(rest, schema, required);
            }
            None => {
                if required {
                    self.required.push(path.to_string());
                }
                self.properties.push((path.to_string(), Property::Leaf(schema)));
            }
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

    fn walk(&mut self, list: &[Json], shape: &mut Shape, depth: usize) {
        if depth > MAX_DEPTH {
            return;
        }
        for component in list {
            let Some(kind) = component.str_at("type") else { continue };
            if self.is_hidden(component) {
                continue;
            }
            match kind {
                "group" => self.walk(components(component), shape.at(path_of(component)), depth + 1),
                "dynamiclist" => {
                    let Some(path) = path_of(component) else { continue };
                    let mut item = Shape::default();
                    self.walk(components(component), &mut item, depth + 1);
                    shape.add(path, obj! { "type" => "array", "items" => item.to_schema() }, false);
                }
                kind if DISPLAY_ONLY.contains(&kind) => {}
                kind => {
                    let Some(key) = key_of(component) else { continue };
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
    let mut walker = Walker { scope: Scope::new().layer(context).layer(&cleaned), hidden: Vec::new() };
    let mut shape = Shape::default();
    walker.walk(components(form), &mut shape, 0);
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
}
