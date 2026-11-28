//! Fill-in templates for requests and results.
//!
//! `GET /capabilities/templates/` answers with, per capability, a skeleton
//! of the parameters and of the result data in which every leaf says
//! whether it is required and what type it takes (`"required, float"`).
//! Upstream tenants use it to assemble requests, so the output format is
//! reproduced exactly — including the places where FINALES2 renders a
//! nested structure as the *text* of a Python dict. This is a port of
//! `parse_schema_for_template` in FINALES2's `server_manager.py`.

use finales_core::{Json, Map};

fn type_name(schema_type: &str) -> Option<&'static str> {
    match schema_type {
        "number" => Some("float"),
        "integer" => Some("int"),
        "string" => Some("str"),
        "boolean" => Some("bool"),
        _ => None,
    }
}

/// Python's `repr()` of a string.
fn py_str(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') { '"' } else { '\'' };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// Python's `str()` of a template value (dict, list or string).
fn py_repr(value: &Json) -> String {
    match value {
        Json::Str(s) => py_str(s),
        Json::Arr(items) => format!("[{}]", items.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
        Json::Obj(map) => {
            let entries: Vec<String> = map.iter().map(|(k, v)| format!("{}: {}", py_str(k), py_repr(v))).collect();
            format!("{{{}}}", entries.join(", "))
        }
        other => other.to_compact(),
    }
}

fn py_tuple(items: &[Json]) -> String {
    match items {
        [only] => format!("({},)", py_repr(only)),
        _ => format!("({})", items.iter().map(py_repr).collect::<Vec<_>>().join(", ")),
    }
}

fn definition<'a>(definitions: &'a Map, reference: &str) -> Option<&'a Json> {
    definitions.get(reference.rsplit('/').next().unwrap_or_default())
}

fn list_template(list_schema: &Json, requirement: &str, definitions: &Map) -> Vec<Json> {
    let items = &list_schema["items"];
    if let Some(kind) = items.str_at("type") {
        if kind == "array" {
            return vec![Json::Arr(list_template(items, requirement, definitions))];
        }
        if let Some(name) = type_name(kind) {
            return vec![Json::Str(format!("{requirement}, {name}"))];
        }
        // Inline objects make FINALES2 fail; describing them is the
        // evident intent.
        return vec![Json::Obj(template(items, definitions))];
    }
    match items.str_at("$ref").and_then(|r| definition(definitions, r)) {
        Some(target) => vec![Json::Obj(template(target, definitions))],
        None => Vec::new(),
    }
}

/// Builds the template for an object schema. `definitions` supplies the
/// models that `$ref`s point to when the schema has none of its own.
pub fn template(schema: &Json, definitions: &Map) -> Map {
    let mut out = Map::new();
    let definitions =
        schema.get("definitions").or_else(|| schema.get("$defs")).and_then(Json::as_object).unwrap_or(definitions);
    if schema.str_at("type") != Some("object") {
        return out;
    }
    let Some(properties) = schema.get("properties").and_then(Json::as_object) else { return out };
    let required: Vec<&str> = schema["required"].as_array().into_iter().flatten().filter_map(Json::as_str).collect();

    for (name, property) in properties.iter() {
        let requirement = if required.contains(&name) { "required" } else { "optional" };
        if let Some(kind) = property.str_at("type") {
            if let Some(type_text) = type_name(kind) {
                out.insert(name, Json::Str(format!("{requirement}, {type_text}")));
            } else if kind == "array" {
                out.insert(name, Json::Arr(list_template(property, requirement, definitions)));
            } else if kind == "object" {
                out.insert(name, Json::Obj(template(property, definitions)));
            }
        } else if let Some(all) = property.get("allOf").and_then(Json::as_array) {
            for part in all {
                if let Some(target) = part.str_at("$ref").and_then(|r| definition(definitions, r)) {
                    out.insert(name, Json::Obj(template(target, definitions)));
                }
            }
        } else if let Some(any) = property.get("anyOf").and_then(Json::as_array) {
            out.insert(name, Json::Str(alternatives(any, requirement, definitions)));
        } else if let Some(target) = property.str_at("$ref").and_then(|r| definition(definitions, r)) {
            // A bare reference, as newer pydantic versions emit.
            out.insert(name, Json::Obj(template(target, definitions)));
        }
    }
    out
}

/// The one-line description FINALES2 gives a field with alternatives,
/// e.g. `optional, float` or `optional, {'name': 'optional, str'}`.
fn alternatives(options: &[Json], requirement: &str, definitions: &Map) -> String {
    let mut types: Vec<String> = Vec::new();
    let mut nullable = false;
    for option in options {
        let Some(option_map) = option.as_object() else { continue };
        // Upstream walks the keys of each alternative in order, and the
        // order of the appended descriptions follows from that.
        for (key, value) in option_map.iter() {
            if key.contains("$ref") {
                if let Some(target) = value.as_str().and_then(|r| definition(definitions, r)) {
                    types.push(py_repr(&Json::Obj(template(target, definitions))));
                }
            } else if key.contains("additionalProperties") {
                if let Some(target) = value.str_at("$ref").and_then(|r| definition(definitions, r)) {
                    let mut wrapper = Map::new();
                    wrapper.insert(format!("{requirement}, str"), Json::Obj(template(target, definitions)));
                    types.push(py_repr(&Json::Obj(wrapper)));
                } else if let Some(name) = value.str_at("type").and_then(type_name) {
                    types.push(name.to_string());
                }
            } else if key == "type" {
                match value.as_str() {
                    Some("null") => nullable = true,
                    Some("array") => {
                        let fixed_length = option.get("maxItems").and_then(Json::as_i64).unwrap_or(1)
                            == option.get("minItems").and_then(Json::as_i64).unwrap_or(0);
                        let items: Vec<Json> = match option.get("prefixItems").and_then(Json::as_array) {
                            Some(prefix) => prefix
                                .iter()
                                .filter_map(|p| p.str_at("type").and_then(type_name))
                                .map(Json::from)
                                .collect(),
                            None => list_template(option, requirement, definitions),
                        };
                        types.push(if fixed_length { py_tuple(&items) } else { py_repr(&Json::Arr(items)) });
                    }
                    Some(kind) => types.extend(type_name(kind).map(str::to_string)),
                    None => {}
                }
            }
        }
    }
    // Upstream only defines the prefix when one alternative is null.
    let prefix = if nullable { "optional" } else { requirement };
    format!("{prefix}, {}", types.join(" or "))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn case(text: &str) -> (Json, Map, Json) {
        let fixture = Json::parse(text).unwrap();
        let definitions = fixture["definitions"].as_object().cloned().unwrap();
        (fixture["schema"].clone(), definitions, fixture["expected"].clone())
    }

    /// The two cases of FINALES2's `parse_schema_for_template_test.py`,
    /// including the text of nested Python dicts and tuples.
    #[test]
    fn matches_the_upstream_expectations() {
        for text in [
            include_str!("../tests/upstream/templates/list_of_lists.json"),
            include_str!("../tests/upstream/templates/prefix_items.json"),
        ] {
            let (schema, definitions, expected) = case(text);
            let ours = Json::Obj(template(&schema, &definitions));
            assert_eq!(ours.to_pretty(), expected.to_pretty());
        }
    }

    #[test]
    fn python_reprs() {
        assert_eq!(py_str("optional, str"), "'optional, str'");
        assert_eq!(py_str("it's"), "\"it's\"");
        assert_eq!(py_str("both ' and \""), "'both \\' and \"'");
        assert_eq!(py_tuple(&[Json::from("float")]), "('float',)");
        assert_eq!(py_tuple(&[Json::from("float"), Json::from("float")]), "('float', 'float')");
        assert_eq!(py_repr(&Json::parse(r#"{"a": ["x"], "b": {"c": "d"}}"#).unwrap()), "{'a': ['x'], 'b': {'c': 'd'}}");
    }

    #[test]
    fn simple_capability() {
        let capability = Json::parse(include_str!("../tests/upstream/example_q1m1.json")).unwrap();
        let input = template(&capability["json_schema_specifications"], &Map::new());
        assert_eq!(
            Json::Obj(input),
            Json::parse(r#"{"quality": "optional, str", "temperature": "required, float"}"#).unwrap()
        );
        // Non-object schemas have no template.
        assert!(template(&Json::parse(r#"{"type": "string"}"#).unwrap(), &Map::new()).is_empty());
    }
}
