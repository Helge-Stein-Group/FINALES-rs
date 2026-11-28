//! Tenant limitations.
//!
//! A tenant states, per capability, which parameter values it can serve.
//! The format is derived from the capability's parameter schema: wherever
//! the schema has a value, the limitations may give a single allowed value
//! or a list of them, and for numbers also ranges (`{min, max, step}`).
//! [`schema_for`] performs that derivation; it is a port of
//! `limitations_schema_translation` in FINALES2's `server_manager.py`.

use finales_core::{obj, Json, Map};

/// Derives the schema that limitations for `parameters_schema` must satisfy.
/// References must already be resolved (see
/// [`finales_core::schema::dereference`]).
pub fn schema_for(parameters_schema: &Json) -> Result<Json, String> {
    let schema = match parameters_schema {
        // No parameters, no limitations.
        Json::Obj(map) if map.is_empty() => return Ok(obj! { "additionalProperties" => false }),
        Json::Obj(map) => map,
        // Boolean schemas (`additionalProperties: true`) pass through.
        other => return Ok(other.clone()),
    };
    let mut out = Map::new();
    if let Some(title) = schema.get("title") {
        out.insert("title", title.clone());
    }

    // pydantic wraps a described model reference in a one-element allOf.
    if let Some(all) = schema.get("allOf").and_then(Json::as_array) {
        let [only] = all.as_slice() else {
            return Err("schema contains an instance of `allOf` with more than 1 element".into());
        };
        out.insert("allOf", Json::Arr(vec![schema_for(only)?]));
        return Ok(Json::Obj(out));
    }
    // Alternatives may each have their own limitations.
    if let Some(any) = schema.get("anyOf").and_then(Json::as_array) {
        out.insert("anyOf", Json::Arr(any.iter().map(schema_for).collect::<Result<_, _>>()?));
        return Ok(Json::Obj(out));
    }

    // FINALES2 fails on a schema without a type; accepting anything there is
    // the lenient reading of the same situation.
    let Some(kind) = schema.get("type").and_then(Json::as_str) else { return Ok(Json::Obj(out)) };

    // A value can be limited to one instance of what the schema describes,
    // or to a list of possible instances.
    let mut single = Map::new();
    single.insert("type", Json::from(kind));
    let listed = match kind {
        "array" => {
            let items = match schema.get("items") {
                Some(items) => schema_for(items)?,
                None => Json::object(),
            };
            single.insert("items", items.clone());
            items
        }
        "number" | "integer" => {
            let number = obj! { "type" => kind };
            let range = obj! {
                "type" => "object",
                "properties" => obj! { "min" => number, "max" => number, "step" => number },
                "additionalProperties" => false,
            };
            obj! { "anyOf" => vec![range, number] }
        }
        _ => {
            let mut item = Map::new();
            item.insert("type", Json::from(kind));
            if let Some(properties) = schema.get("properties").and_then(Json::as_object) {
                let mut translated = Map::new();
                for (name, property) in properties.iter() {
                    translated.insert(name, schema_for(property)?);
                }
                item.insert("properties", Json::Obj(translated.clone()));
                single.insert("properties", Json::Obj(translated));
            }
            if let Some(additional) = schema.get("additionalProperties") {
                let translated = schema_for(additional)?;
                item.insert("additionalProperties", translated.clone());
                single.insert("additionalProperties", translated);
            }
            Json::Obj(item)
        }
    };
    out.insert("anyOf", Json::Arr(vec![Json::Obj(single), obj! { "type" => "array", "items" => listed }]));
    Ok(Json::Obj(out))
}

#[cfg(test)]
mod tests {
    //! The cases of FINALES2's `server_manager_test.py`.
    use super::*;
    use finales_core::schema::{dereference, is_valid};

    /// What pydantic v1 emits for the test model upstream uses:
    /// temperature: int, unit: str, options: Dict[str, Union[bool, int]],
    /// compounds: List[{formula: str, concentration: float}].
    fn limitations_schema() -> Json {
        let capability = Json::parse(
            r##"{
            "title": "TestModel", "type": "object",
            "properties": {
                "temperature": {"title": "Temperature", "type": "integer"},
                "unit": {"title": "Unit", "type": "string"},
                "options": {"title": "Options", "type": "object",
                            "additionalProperties": {"anyOf": [{"type": "boolean"}, {"type": "integer"}]}},
                "compounds": {"title": "Compounds", "type": "array", "items": {"$ref": "#/definitions/TestSubmodel"}}
            },
            "required": ["temperature", "unit", "options", "compounds"],
            "definitions": {"TestSubmodel": {"title": "TestSubmodel", "type": "object",
                "properties": {"formula": {"title": "Formula", "type": "string"},
                               "concentration": {"title": "Concentration", "type": "number"}},
                "required": ["formula", "concentration"]}}
        }"##,
        )
        .unwrap();
        schema_for(&dereference(&capability).unwrap()).unwrap()
    }

    fn accepts(limitations: &str) -> bool {
        is_valid(&limitations_schema(), &Json::parse(limitations).unwrap())
    }

    #[test]
    fn empty_limitations() {
        assert!(accepts("[{}]"));
    }

    #[test]
    fn numeric_ranges() {
        assert!(accepts(r#"[{"temperature": [{"max": 400, "step": 2}, 0]}]"#));
    }

    #[test]
    fn high_level_conditions() {
        assert!(accepts(
            r#"[{"temperature": [{"min": 200, "max": 400, "step": 2}], "unit": ["Kelvin"]},
                {"temperature": [{"min": -73, "max": 273, "step": 2}], "unit": ["Celcius"]}]"#
        ));
    }

    #[test]
    fn subobject_limitations() {
        assert!(accepts(
            r#"[{"temperature": [{"min": 100, "max": 300, "step": 2}], "unit": ["Kelvin"],
                 "compounds": [
                    [{"formula": ["H2O"], "concentration": [0.8]}, {"formula": ["CH3CH2OH"], "concentration": [0.2]}],
                    [{"formula": ["CH3CH2OH"], "concentration": [0.2]}, {"formula": ["C6H14"], "concentration": [0.4]}]
                 ]}]"#
        ));
    }

    #[test]
    fn incorrect_limitations() {
        // Wrong type in a listed value.
        assert!(!accepts(r#"[{"temperature": ["string", 0]}]"#));
        // Wrong type in a range bound.
        assert!(!accepts(r#"[{"temperature": [{"min": "string"}, 0]}]"#));
        // Wrong key in a range.
        assert!(!accepts(r#"[{"temperature": [{"minimum": "string"}, 0]}]"#));
    }

    #[test]
    fn the_upstream_tenant_examples_are_valid() {
        // The limitations of the published example tenant, against the
        // schema of the published example capability.
        let capability = Json::parse(include_str!("../tests/upstream/example_q1m1.json")).unwrap();
        let tenant = Json::parse(include_str!("../tests/upstream/example_tenant.json")).unwrap();
        let schema = schema_for(&dereference(&capability["json_schema_specifications"]).unwrap()).unwrap();
        assert!(is_valid(&schema, &tenant["limitations"][0]["limitations"]));
        assert!(!is_valid(&schema, &Json::parse(r#"[{"temperature": ["hot"]}]"#).unwrap()));
    }

    #[test]
    fn schemas_without_parameters_or_types() {
        assert_eq!(schema_for(&Json::object()).unwrap(), obj! { "additionalProperties" => false });
        assert_eq!(schema_for(&Json::Bool(true)).unwrap(), Json::Bool(true));
        assert_eq!(schema_for(&obj! { "description" => "anything" }).unwrap(), Json::object());
        assert!(schema_for(&obj! { "allOf" => vec![Json::object(), Json::object()] }).is_err());
    }
}
