//! Typed data models that can describe themselves as JSON Schema.
//!
//! This plays the role pydantic plays in `FINALES2_schemas`: a model is a
//! Rust struct, and [`Model::json_schema`] emits the schema that the server
//! stores for a capability. The output follows pydantic v2 conventions down
//! to key order — `$defs` for nested models, `anyOf [T, null]` with a
//! `default` for optional fields, `allOf [$ref]` for described model fields,
//! auto-generated titles — so that the schemas generated here are identical
//! to the files published upstream (see `tests/upstream.rs`).

use finales_core::json::{Json, Map};
use finales_core::obj;
use std::collections::BTreeMap;

/// Schemas of nested models collected while describing a model, keyed by
/// model name. Sorted, as pydantic sorts `$defs`.
pub type Defs = BTreeMap<String, Json>;

/// Field-level annotations.
pub struct FieldMeta {
    pub title: String,
    pub description: &'static str,
    /// Extra keywords passed through verbatim, such as `unit`.
    pub extras: &'static [(&'static str, &'static str)],
}

pub struct Property {
    pub name: &'static str,
    pub required: bool,
    pub schema: Json,
}

/// A type that can appear as a model field.
pub trait SchemaType {
    /// Whether a field of this type must be present.
    const REQUIRED: bool = true;
    const IS_MODEL: bool = false;

    /// The schema of the bare type, as used inside `items`, `anyOf` and
    /// `additionalProperties`.
    fn inline(defs: &mut Defs) -> Json;

    /// The schema of a field of this type, including its annotations.
    fn field(defs: &mut Defs, meta: &FieldMeta) -> Json {
        annotate(Self::inline(defs), meta, true)
    }
}

/// A struct with a JSON Schema. Implemented by the [`model!`](crate::model!)
/// macro.
pub trait Model: SchemaType + Sized {
    const NAME: &'static str;
    const DOC: Option<&'static str>;

    fn properties(defs: &mut Defs) -> Vec<Property>;

    /// The complete, self-contained schema of this model.
    fn json_schema() -> Json {
        let mut defs = Defs::new();
        let mut body = body::<Self>(&mut defs);
        // A model that refers to itself would also be listed in `$defs`;
        // none of the FINALES models do.
        defs.remove(Self::NAME);
        if !defs.is_empty() {
            if let Some(map) = body.as_object_mut() {
                map.insert("$defs", Json::Obj(defs.into_iter().collect()));
                map.sort_keys();
            }
        }
        body
    }
}

/// Adds title, description and extras to a type schema and sorts the keys.
pub fn annotate(schema: Json, meta: &FieldMeta, with_title: bool) -> Json {
    let mut map = match schema {
        Json::Obj(map) => map,
        _ => Map::new(),
    };
    map.insert("description", Json::from(meta.description));
    if with_title {
        map.insert("title", Json::from(meta.title.as_str()));
    }
    for (key, value) in meta.extras {
        map.insert(*key, Json::from(*value));
    }
    map.sort_keys();
    Json::Obj(map)
}

fn body<M: Model>(defs: &mut Defs) -> Json {
    let mut properties = Map::new();
    let mut required = Vec::new();
    for property in M::properties(defs) {
        if property.required {
            required.push(Json::from(property.name));
        }
        properties.insert(property.name, property.schema);
    }
    let mut map = Map::new();
    if let Some(doc) = M::DOC {
        map.insert("description", Json::from(doc));
    }
    map.insert("properties", Json::Obj(properties));
    if !required.is_empty() {
        map.insert("required", Json::Arr(required));
    }
    map.insert("title", Json::from(M::NAME));
    map.insert("type", Json::from("object"));
    Json::Obj(map)
}

/// Registers `M` in `defs` (once) and returns a reference to it.
pub fn reference<M: Model>(defs: &mut Defs) -> Json {
    if !defs.contains_key(M::NAME) {
        // Reserve the slot first so that recursive models terminate.
        defs.insert(M::NAME.to_string(), Json::Null);
        let schema = body::<M>(defs);
        defs.insert(M::NAME.to_string(), schema);
    }
    obj! { "$ref" => format!("#/$defs/{}", M::NAME) }
}

/// The schema of a required field holding model `M`.
pub fn model_field<M: Model>(defs: &mut Defs, meta: &FieldMeta) -> Json {
    annotate(obj! { "allOf" => vec![reference::<M>(defs)] }, meta, false)
}

/// The title pydantic derives from a field name: `str.title()` with
/// underscores turned into spaces (`fraction_type` → `Fraction Type`,
/// `InChIKey` → `Inchikey`).
pub fn title_of(field: &str) -> String {
    let mut out = String::with_capacity(field.len());
    let mut in_word = false;
    for c in field.chars() {
        if c.is_alphabetic() {
            if in_word {
                out.extend(c.to_lowercase());
            } else {
                out.extend(c.to_uppercase());
            }
            in_word = true;
        } else {
            out.push(if c == '_' { ' ' } else { c });
            in_word = false;
        }
    }
    out
}

/// Inserts `value` unless it encodes to `null`, so that absent optional
/// fields are simply left out of the output.
pub fn put<T: finales_core::ToJson>(map: &mut Map, key: &'static str, value: &T) {
    let encoded = value.to_json();
    if !encoded.is_null() {
        map.insert(key, encoded);
    }
}

macro_rules! primitive {
    ($ty:ty, $name:literal) => {
        impl SchemaType for $ty {
            fn inline(_: &mut Defs) -> Json {
                obj! { "type" => $name }
            }
        }
    };
}
primitive!(String, "string");
primitive!(f64, "number");
primitive!(i64, "integer");
primitive!(bool, "boolean");

impl<T: SchemaType> SchemaType for Vec<T> {
    fn inline(defs: &mut Defs) -> Json {
        obj! { "items" => T::inline(defs), "type" => "array" }
    }
}

impl<T: SchemaType> SchemaType for BTreeMap<String, T> {
    fn inline(defs: &mut Defs) -> Json {
        obj! { "additionalProperties" => T::inline(defs), "type" => "object" }
    }
}

impl SchemaType for (f64, f64) {
    fn inline(_: &mut Defs) -> Json {
        let number = obj! { "type" => "number" };
        obj! { "maxItems" => 2, "minItems" => 2, "prefixItems" => vec![number.clone(), number], "type" => "array" }
    }
}

impl<T: SchemaType> SchemaType for Option<T> {
    const REQUIRED: bool = false;

    fn inline(defs: &mut Defs) -> Json {
        T::inline(defs)
    }

    fn field(defs: &mut Defs, meta: &FieldMeta) -> Json {
        let alternatives = vec![T::inline(defs), obj! { "type" => "null" }];
        annotate(obj! { "anyOf" => alternatives, "default" => Json::Null }, meta, !T::IS_MODEL)
    }
}

/// Declares a model: the struct, its JSON encoding and its schema.
///
/// ```ignore
/// model! {
///     pub struct Measurement: "Docstring, becomes the schema description." {
///         smiles as "SMILES": String => "Field description.",
///         temperature [unit = "kelvin"]: Option<f64> => "Optional fields default to null.",
///     }
/// }
/// ```
#[macro_export]
macro_rules! model {
    (
        pub struct $name:ident $(: $doc:literal)? {
            $(
                $field:ident $(as $json:literal)? $([ $($extra_key:ident = $extra_value:literal),* ])?
                    : $ty:ty => $description:literal
            ),* $(,)?
        }
    ) => {
        // The upstream docstring is exposed as `Model::DOC` rather than as
        // rustdoc: its indentation would be read as a code block.
        #[doc = concat!("The `", stringify!($name), "` model of FINALES2_schemas.")]
        #[derive(Clone, Debug, PartialEq)]
        pub struct $name {
            $( #[doc = $description] pub $field: $ty, )*
        }

        impl $crate::model::Model for $name {
            const NAME: &'static str = stringify!($name);
            const DOC: Option<&'static str> = $crate::model!(@doc $($doc)?);

            fn properties(defs: &mut $crate::model::Defs) -> Vec<$crate::model::Property> {
                vec![
                    $(
                        $crate::model::Property {
                            name: $crate::model!(@name $field $($json)?),
                            required: <$ty as $crate::model::SchemaType>::REQUIRED,
                            schema: <$ty as $crate::model::SchemaType>::field(
                                defs,
                                &$crate::model::FieldMeta {
                                    title: $crate::model::title_of($crate::model!(@name $field $($json)?)),
                                    description: $description,
                                    extras: &[ $( $( (stringify!($extra_key), $extra_value) ),* )? ],
                                },
                            ),
                        },
                    )*
                ]
            }
        }

        impl $crate::model::SchemaType for $name {
            const IS_MODEL: bool = true;

            fn inline(defs: &mut $crate::model::Defs) -> ::finales_core::Json {
                $crate::model::reference::<$name>(defs)
            }

            fn field(defs: &mut $crate::model::Defs, meta: &$crate::model::FieldMeta) -> ::finales_core::Json {
                $crate::model::model_field::<$name>(defs, meta)
            }
        }

        impl ::finales_core::ToJson for $name {
            fn to_json(&self) -> ::finales_core::Json {
                let mut map = ::finales_core::Map::new();
                $( $crate::model::put(&mut map, $crate::model!(@name $field $($json)?), &self.$field); )*
                ::finales_core::Json::Obj(map)
            }
        }

        impl ::finales_core::FromJson for $name {
            fn from_json(value: &::finales_core::Json) -> Result<Self, ::finales_core::JsonError> {
                if value.as_object().is_none() {
                    return Err(::finales_core::JsonError::new(format!(
                        "expected object, got {}",
                        value.type_name()
                    )));
                }
                Ok($name {
                    $( $field: value.field($crate::model!(@name $field $($json)?))?, )*
                })
            }
        }
    };
    (@doc) => { None };
    (@doc $doc:literal) => { Some($doc) };
    (@name $field:ident) => { stringify!($field) };
    (@name $field:ident $json:literal) => { $json };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_follow_python_str_title() {
        for (name, title) in [
            ("fraction_type", "Fraction Type"),
            ("SMILES", "Smiles"),
            ("InChIKey", "Inchikey"),
            ("I_max", "I Max"),
            ("CV_I_cutoff_formation", "Cv I Cutoff Formation"),
            ("detail_1", "Detail 1"),
            ("degradationEOL", "Degradationeol"),
            ("RDF", "Rdf"),
        ] {
            assert_eq!(title_of(name), title);
        }
    }
}
