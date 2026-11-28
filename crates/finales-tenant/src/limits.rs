//! Checking request parameters against a tenant's limitations.
//!
//! FINALES2 defines the *format* of limitations (see
//! `finales_server::limitations`) but leaves checking a request against
//! them as a to-do in the reference tenant (`_checkParameters` always
//! returns `True`). This module implements the reading that the format and
//! the upstream examples suggest:
//!
//! * A limitation for a number is a value, a range `{min, max, step}`, or a
//!   list of those; the parameter must match one.
//! * A limitation for text or a boolean is a value or a list of values.
//! * A limitation for an object constrains the keys it mentions; other keys
//!   and absent optional parameters are unrestricted.
//! * A limitation for a list is a list of permitted item descriptions, or a
//!   list of alternatives, each itself a list of item descriptions; every
//!   item of the parameter must match a description of one alternative.
//!   (The ASAB example limits a formulation to components drawn from a
//!   fixed set of chemicals, each with a fraction range, this way.)
//! * `null`, `{}` and `[]` restrict nothing.

use finales_core::Json;

fn in_range(range: &Json, value: f64) -> bool {
    let bound = |key: &str| range.get(key).and_then(Json::as_f64);
    let tolerance = 1e-9 * value.abs().max(1.0);
    if bound("min").is_some_and(|min| value < min - tolerance)
        || bound("max").is_some_and(|max| value > max + tolerance)
    {
        return false;
    }
    match (bound("step"), bound("min")) {
        (Some(step), Some(min)) if step > 0.0 => {
            let steps = (value - min) / step;
            (steps - steps.round()).abs() < 1e-6
        }
        _ => true,
    }
}

fn is_range(limit: &Json) -> bool {
    limit.as_object().is_some_and(|m| !m.is_empty() && m.keys().all(|k| matches!(k, "min" | "max" | "step")))
}

/// Whether `limit` permits `value`.
pub fn accepts(limit: &Json, value: &Json) -> bool {
    match (limit, value) {
        (Json::Null, _) => true,
        (Json::Arr(options), _) if options.is_empty() => true,
        (Json::Obj(limits), _) if limits.is_empty() => true,
        (Json::Arr(options), Json::Arr(items)) => {
            if options.iter().all(|o| matches!(o, Json::Arr(_))) {
                // A list of alternatives.
                options.iter().any(|alternative| accepts(alternative, value))
            } else {
                items.iter().all(|item| options.iter().any(|option| accepts(option, item)))
            }
        }
        (Json::Arr(options), _) => options.iter().any(|option| accepts(option, value)),
        (_, Json::Null) => true,
        (range, number) if number.is_number() && is_range(range) => in_range(range, number.as_f64().unwrap_or(0.0)),
        (Json::Obj(limits), Json::Obj(values)) => {
            limits.iter().all(|(key, limit)| values.get(key).is_none_or(|value| accepts(limit, value)))
        }
        // One description applied to every item of a list.
        (Json::Obj(_), Json::Arr(items)) => items.iter().all(|item| accepts(limit, item)),
        (expected, actual) => expected == actual,
    }
}

/// Whether the limitations declared for a method permit `parameters`.
/// `limitations` is the `limitations` member of a tenant's entry for that
/// method: one set of limits, or a list of alternative sets.
pub fn permits(limitations: &Json, parameters: &Json) -> bool {
    match limitations {
        Json::Arr(sets) if sets.is_empty() => true,
        Json::Arr(sets) => sets.iter().any(|set| accepts(set, parameters)),
        single => accepts(single, parameters),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn j(text: &str) -> Json {
        Json::parse(text).unwrap()
    }

    #[test]
    fn numbers_text_and_ranges() {
        let limits = j(r#"[{"quality": ["low", "medium", "high"],
                            "temperature": [{"min": 200, "max": 300, "step": 0.5}, {"min": 500, "max": 800, "step": 10}]}]"#);
        assert!(permits(&limits, &j(r#"{"temperature": 298.5}"#)));
        assert!(permits(&limits, &j(r#"{"temperature": 510, "quality": "low"}"#)));
        assert!(!permits(&limits, &j(r#"{"temperature": 298.3}"#)), "off the step grid");
        assert!(!permits(&limits, &j(r#"{"temperature": 400}"#)), "between the ranges");
        assert!(!permits(&limits, &j(r#"{"temperature": 250, "quality": "best"}"#)));
        assert!(permits(&limits, &j(r#"{"quality": "high"}"#)), "absent parameters are not limited");
        assert!(permits(&j("[{}]"), &j(r#"{"anything": 1}"#)));
        assert!(permits(&j(r#"[{"temperature": {}}]"#), &j(r#"{"temperature": 1}"#)));
        assert!(
            permits(&j(r#"{"temperature": 300}"#), &j(r#"{"temperature": 300.0}"#)),
            "a single set, a single value"
        );
        assert!(!permits(&j(r#"{"temperature": 300}"#), &j(r#"{"temperature": 301}"#)));
        assert!(permits(&j("[]"), &j(r#"{"anything": 1}"#)));
    }

    /// The limitations of the ASAB tenant in FINALES2_schemas.
    const ASAB: &str = r#"{
        "formulation": [[
            {"chemical": {"SMILES": "C1COC(=O)O1", "InChIKey": "KMTRUDSVKNLOMY-UHFFFAOYSA-N"},
             "fraction": [{"min": 0.0, "max": 0.542}], "fraction_type": ["molPerMol"]},
            {"chemical": {"SMILES": "[Li+].F[P-](F)(F)(F)(F)F", "InChIKey": "AXPLOJNSKRXQPA-UHFFFAOYSA-N"},
             "fraction": [{"min": 0.0, "max": 0.153}], "fraction_type": ["molPerMol"]},
            {"chemical": {"SMILES": "CCOC(=O)OC", "InChIKey": "JBTWLSYIZRCDFO-UHFFFAOYSA-N"},
             "fraction": [{"min": 0.35, "max": 1.0}], "fraction_type": ["molPerMol"]}
        ]],
        "temperature": [{"min": 301.15, "max": 301.15}]
    }"#;

    fn component(key: &str, smiles: &str, fraction: f64) -> String {
        format!(
            r#"{{"chemical": {{"SMILES": "{smiles}", "InChIKey": "{key}"}}, "fraction": {fraction}, "fraction_type": "molPerMol"}}"#
        )
    }

    #[test]
    fn formulations_as_in_the_asab_example() {
        let limits = j(ASAB);
        let ec = component("KMTRUDSVKNLOMY-UHFFFAOYSA-N", "C1COC(=O)O1", 0.4);
        let salt = component("AXPLOJNSKRXQPA-UHFFFAOYSA-N", "[Li+].F[P-](F)(F)(F)(F)F", 0.1);
        let emc = component("JBTWLSYIZRCDFO-UHFFFAOYSA-N", "CCOC(=O)OC", 0.5);
        let good = j(&format!(r#"{{"formulation": [{ec}, {salt}, {emc}], "temperature": 301.15}}"#));
        assert!(permits(&limits, &good));

        let too_salty = component("AXPLOJNSKRXQPA-UHFFFAOYSA-N", "[Li+].F[P-](F)(F)(F)(F)F", 0.3);
        assert!(!permits(
            &limits,
            &j(&format!(r#"{{"formulation": [{ec}, {too_salty}, {emc}], "temperature": 301.15}}"#))
        ));

        let unknown = component("IEJIGPNLZYLLBP-UHFFFAOYSA-N", "COC(=O)OC", 0.5);
        assert!(!permits(&limits, &j(&format!(r#"{{"formulation": [{ec}, {unknown}]}}"#))), "DMC is not on the list");

        assert!(!permits(&limits, &j(&format!(r#"{{"formulation": [{ec}, {emc}], "temperature": 298.15}}"#))));
    }
}
