//! A catalyst campaign beyond the battery demonstrator: the capabilities
//! of a thin-film materials workflow, simulated tenants for the steps that
//! can run unattended, and a calendar that hands out instrument time.
//!
//! The workflow is the usual one of combinatorial catalyst discovery:
//! theory proposes compositions, a thin-film library is sputtered around
//! the best one, its composition is measured by EDX and its activity by a
//! scanning droplet cell, the best spot is made as a powder, analysed, and
//! scaled up. EDX and the droplet cell are left to people: in the demo
//! those requests start the internal workflow of a lab.
//!
//! None of this is in FINALES2_schemas; an installation registers
//! capabilities of its own the same way ([`capabilities`]).
//! As everywhere in [`crate::sim`], the numbers come from simple made-up
//! models. They are not measurements.

use crate::sim::{Factory, SimOptions};
use crate::tenant::{PendingRequest, Quote, Tenant};
use crate::Client;
use finales_core::crypto::{hex_encode, sha256};
use finales_core::{obj, Json, Map, Timestamp};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

fn text(description: &str) -> Json {
    obj! { "type" => "string", "description" => description }
}

fn number(description: &str, unit: Option<&str>) -> Json {
    let mut schema = obj! { "type" => "number", "description" => description };
    if let (Some(unit), Some(map)) = (unit, schema.as_object_mut()) {
        map.insert("unit", Json::from(unit));
    }
    schema
}

fn whole(description: &str, minimum: i64) -> Json {
    obj! { "type" => "integer", "minimum" => minimum, "description" => description }
}

fn texts(description: &str) -> Json {
    obj! { "type" => "array", "items" => obj! { "type" => "string" }, "description" => description }
}

fn fractions(description: &str) -> Json {
    obj! {
        "type" => "object", "description" => description,
        "additionalProperties" => obj! { "type" => "number", "minimum" => 0, "maximum" => 1 },
    }
}

fn object(title: &str, description: &str, properties: Json, required: &[&str]) -> Json {
    obj! {
        "title" => title, "type" => "object", "description" => description,
        "properties" => properties, "required" => required.to_vec(),
    }
}

fn capability(quantity: &str, method: &str, input: Json, output: Json) -> Json {
    obj! {
        "quantity" => quantity, "method" => method,
        "json_schema_specifications" => input, "json_schema_result_output" => output,
    }
}

const REACTIONS: [&str; 3] = ["OER", "HER", "ORR"];

/// The capabilities of the catalyst campaign and the calendar, as the
/// documents `POST /api/v1/capabilities` and `finales db add capability`
/// take.
pub fn capabilities() -> Vec<Json> {
    let reaction =
        obj! { "type" => "string", "enum" => REACTIONS.to_vec(), "description" => "The reaction the catalyst is for." };
    let files = texts("Ids of the attached data files.");
    vec![
        capability(
            "catalyst_candidates",
            "dft_screening",
            object(
                "CandidateScreeningInput",
                "A composition space to search for promising catalysts.",
                obj! {
                    "elements" => obj! { "type" => "array", "items" => obj! { "type" => "string" }, "minItems" => 2, "maxItems" => 6, "description" => "The elements to combine." },
                    "reaction" => reaction.clone(),
                    "count" => obj! { "type" => "integer", "minimum" => 1, "maximum" => 10, "description" => "How many candidates to return." },
                },
                &["elements", "reaction"],
            ),
            object(
                "CandidateScreeningOutput",
                "Compositions ranked by predicted activity, the best first.",
                obj! {
                    "candidates" => obj! { "type" => "array", "description" => "The ranked candidates.", "items" => object(
                        "Candidate", "One composition and what is predicted for it.",
                        obj! {
                            "composition" => fractions("Atomic fraction of each element."),
                            "formula" => text("The composition in at.%, e.g. Pt42Pd31Ru27."),
                            "descriptor_eV" => number("The adsorption energy descriptor.", Some("eV")),
                            "predicted_overpotential_mV" => number("The predicted overpotential.", Some("mV")),
                        },
                        &["composition", "formula", "predicted_overpotential_mV"],
                    ) },
                    "functional" => text("The level of theory."),
                },
                &["candidates"],
            ),
        ),
        capability(
            "thin_film_library",
            "cosputtering",
            object(
                "ThinFilmLibraryInput",
                "A composition-spread library to deposit on a wafer.",
                obj! {
                    "elements" => texts("The elements to sputter."),
                    "centre" => fractions("The composition at the centre of the wafer."),
                    "spread" => obj! { "type" => "number", "minimum" => 0, "maximum" => 0.5, "description" => "How far the composition varies across the wafer, as an atomic fraction." },
                    "substrate" => text("The wafer to deposit on."),
                },
                &["elements", "centre"],
            ),
            object(
                "ThinFilmLibraryOutput",
                "The deposited library.",
                obj! {
                    "library_id" => text("The label of the wafer."),
                    "substrate" => text("The wafer that was used."),
                    "measurement_areas" => whole("How many measurement areas the library has.", 1),
                    "thickness_nm" => number("The mean film thickness.", Some("nm")),
                    "composition_range" => obj! { "type" => "object", "description" => "Lowest and highest atomic fraction of each element across the wafer.", "additionalProperties" => obj! { "type" => "array", "items" => obj! { "type" => "number" }, "minItems" => 2, "maxItems" => 2 } },
                    "sputtered_by" => text("The system that made it."),
                },
                &["library_id", "measurement_areas"],
            ),
        ),
        capability(
            "composition",
            "edx",
            object(
                "EdxMappingInput",
                "A library whose composition is to be mapped by EDX.",
                obj! { "library_id" => text("The label of the wafer."), "areas" => whole("How many measurement areas to map.", 1) },
                &["library_id"],
            ),
            object(
                "EdxMappingOutput",
                "The composition map of a library. The spectra and the map are in the attached files.",
                obj! {
                    "library_id" => text("The label of the wafer."),
                    "areas_measured" => whole("How many areas were mapped.", 1),
                    "instrument" => text("The microscope that was used."),
                    "measured_by" => text("Who measured."),
                    "data_files" => files.clone(),
                    "comment" => text("Anything worth knowing about the measurement."),
                },
                &["library_id", "areas_measured", "measured_by"],
            ),
        ),
        capability(
            "activity",
            "scanning_droplet_cell",
            object(
                "DropletCellScanInput",
                "A library whose electrochemical activity is to be scanned.",
                obj! { "library_id" => text("The label of the wafer."), "reaction" => reaction, "areas" => whole("How many measurement areas to scan.", 1) },
                &["library_id", "reaction"],
            ),
            object(
                "DropletCellScanOutput",
                "The activity scan of a library. The voltammograms are in the attached files.",
                obj! {
                    "library_id" => text("The label of the wafer."),
                    "best_area" => whole("The most active measurement area.", 1),
                    "best_composition" => text("Its composition in at.%, e.g. Pt42Pd31Ru27."),
                    "best_overpotential_mV" => number("Its overpotential at the reference current density.", Some("mV")),
                    "measured_by" => text("Who measured."),
                    "data_files" => files,
                    "comment" => text("Anything worth knowing about the measurement."),
                },
                &["library_id", "best_area", "best_composition", "best_overpotential_mV", "measured_by"],
            ),
        ),
        capability(
            "powder_sample",
            "coprecipitation",
            object(
                "PowderSynthesisInput",
                "A composition to make as a powder.",
                obj! { "composition" => text("The composition in at.%, e.g. Pt42Pd31Ru27."), "mass_g" => obj! { "type" => "number", "exclusiveMinimum" => 0, "maximum" => 20, "unit" => "g", "description" => "How much to make." } },
                &["composition", "mass_g"],
            ),
            object(
                "PowderSynthesisOutput",
                "The powder that was made.",
                obj! { "batch_id" => text("The label of the batch."), "mass_g" => number("How much was obtained.", Some("g")), "yield_percent" => number("The yield, in percent.", None) },
                &["batch_id", "mass_g"],
            ),
        ),
        capability(
            "phase_analysis",
            "xrd",
            object(
                "XrdInput",
                "A powder to analyse by X-ray diffraction.",
                obj! { "batch_id" => text("The label of the batch.") },
                &["batch_id"],
            ),
            object(
                "XrdOutput",
                "The phases found in a powder.",
                obj! {
                    "phases" => texts("The phases that were identified."),
                    "phase_pure" => obj! { "type" => "boolean", "description" => "Whether only the wanted phase was found." },
                    "crystallite_size_nm" => number("The crystallite size from the peak widths.", Some("nm")),
                },
                &["phases", "phase_pure"],
            ),
        ),
        capability(
            "scale_up",
            "batch_synthesis",
            object(
                "ScaleUpInput",
                "A composition to make at scale.",
                obj! { "composition" => text("The composition in at.%."), "mass_g" => obj! { "type" => "number", "exclusiveMinimum" => 0, "maximum" => 5000, "unit" => "g", "description" => "How much to make." } },
                &["composition", "mass_g"],
            ),
            object(
                "ScaleUpOutput",
                "The batch that was made.",
                obj! { "batch_id" => text("The label of the batch."), "mass_g" => number("How much was obtained.", Some("g")), "yield_percent" => number("The yield, in percent.", None) },
                &["batch_id", "mass_g"],
            ),
        ),
        capability(
            "booking",
            "calendar",
            object(
                "BookingInput",
                "Time to reserve on an instrument, a room or anything else that is booked.",
                obj! {
                    "resource" => text("What to book, by the name the booking system knows."),
                    "duration_minutes" => obj! { "type" => "integer", "minimum" => 15, "maximum" => 1440, "unit" => "min", "description" => "How long it is needed." },
                    "earliest" => obj! { "type" => "string", "format" => "date-time", "description" => "Not before this time." },
                    "purpose" => text("What it is booked for; shown in the calendar."),
                    "booked_for" => text("Whose booking it is."),
                },
                &["resource", "duration_minutes"],
            ),
            object(
                "BookingOutput",
                "The slot that was reserved.",
                obj! {
                    "resource" => text("What was booked."),
                    "booked_from" => obj! { "type" => "string", "format" => "date-time", "description" => "The start of the slot." },
                    "booked_until" => obj! { "type" => "string", "format" => "date-time", "description" => "The end of the slot." },
                    "reference" => text("The booking system's id of the reservation."),
                    "calendar" => text("The booking system that holds it."),
                },
                &["resource", "booked_from", "booked_until", "reference"],
            ),
        ),
    ]
}

/// A reproducible stream of numbers in [0, 1) from a seed.
struct Draw(u64);

impl Draw {
    fn seeded(seed: &str) -> Draw {
        let digest = sha256(seed.as_bytes());
        Draw(u64::from_le_bytes(digest[..8].try_into().expect("eight bytes")) | 1)
    }

    fn unit(&mut self) -> f64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    fn between(&mut self, low: f64, high: f64) -> f64 {
        low + (high - low) * self.unit()
    }
}

fn round(value: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    (value * scale).round() / scale
}

fn label(prefix: &str, seed: &str) -> String {
    format!("{prefix}-{}", hex_encode(&sha256(seed.as_bytes())[..3]).to_ascii_uppercase())
}

fn elements_of(parameters: &Json) -> Result<Vec<String>, String> {
    let elements: Vec<String> =
        parameters["elements"].as_array().into_iter().flatten().filter_map(Json::as_str).map(str::to_string).collect();
    if elements.len() < 2 {
        return Err("at least two elements are needed".into());
    }
    Ok(elements)
}

/// `{Pt: 0.42, Pd: 0.31, Ru: 0.27}` as `Pt42Pd31Ru27`.
pub fn formula(composition: &BTreeMap<String, f64>, order: &[String]) -> String {
    order.iter().filter_map(|e| composition.get(e).map(|x| format!("{e}{}", (x * 100.0).round() as i64))).collect()
}

/// Theory: ranks random compositions of the given elements by a made-up
/// volcano around an optimal descriptor.
pub fn theory(client: Client, options: SimOptions) -> Tenant {
    let delay = options.delay;
    Tenant::new("Theory simulator", client).method(
        "catalyst_candidates",
        "dft_screening",
        Json::Arr(Vec::new()),
        move |request| {
            let elements = elements_of(&request.parameters)?;
            let count = request.parameters["count"].as_i64().unwrap_or(3).clamp(1, 10) as usize;
            std::thread::sleep(delay);
            let mut draw = Draw::seeded(&format!("theory:{}:{}", elements.join(","), request.uuid));
            let mut candidates: Vec<(f64, Json)> = (0..count.max(6))
                .map(|_| {
                    let weights: Vec<f64> = elements.iter().map(|_| draw.between(0.15, 1.0)).collect();
                    let total: f64 = weights.iter().sum();
                    let mut shares: Vec<f64> = weights.iter().map(|w| round(w / total, 2)).collect();
                    // Rounding must not leave the fractions short of one.
                    let rest = 1.0 - shares.iter().sum::<f64>();
                    shares[0] = round(shares[0] + rest, 2);
                    let composition: BTreeMap<String, f64> = elements.iter().cloned().zip(shares).collect();
                    // A volcano: the further from the optimum, the higher
                    // the overpotential.
                    let descriptor = round(draw.between(1.25, 1.95), 3);
                    let overpotential = round(270.0 + 620.0 * (descriptor - 1.6).abs() + draw.between(0.0, 25.0), 0);
                    let entry = obj! {
                        "composition" => Json::Obj(composition.iter().map(|(e, x)| (e.clone(), Json::from(*x))).collect::<Map>()),
                        "formula" => formula(&composition, &elements),
                        "descriptor_eV" => descriptor,
                        "predicted_overpotential_mV" => overpotential,
                    };
                    (overpotential, entry)
                })
                .collect();
            candidates.sort_by(|a, b| a.0.total_cmp(&b.0));
            candidates.truncate(count);
            Ok(obj! {
                "candidates" => Json::Arr(candidates.into_iter().map(|(_, entry)| entry).collect()),
                "functional" => "RPBE, simulated",
            })
        },
    )
}

fn sputter(
    name: &'static str,
    client: Client,
    options: SimOptions,
    price: f64,
    lead_days: u64,
    note: &'static str,
) -> Tenant {
    let delay = options.delay;
    Tenant::new(name, client)
        .method("thin_film_library", "cosputtering", Json::Arr(Vec::new()), move |request| {
            let elements = elements_of(&request.parameters)?;
            let centre = request.parameters["centre"].as_object().ok_or("the centre composition is missing")?;
            let spread = request.parameters["spread"].as_f64().unwrap_or(0.2).clamp(0.0, 0.5);
            std::thread::sleep(delay);
            let mut draw = Draw::seeded(&format!("sputter:{}", request.uuid));
            let range: Map = elements
                .iter()
                .map(|element| {
                    let middle = centre.get(element).and_then(Json::as_f64).unwrap_or(1.0 / elements.len() as f64);
                    let low = round((middle - spread / 2.0).max(0.0), 2);
                    let high = round((middle + spread / 2.0).min(1.0), 2);
                    (element.clone(), Json::Arr(vec![Json::from(low), Json::from(high)]))
                })
                .collect();
            Ok(obj! {
                "library_id" => label("LIB", &request.uuid),
                "substrate" => request.parameters.str_at("substrate").unwrap_or("Si/SiO2 wafer, 100 mm"),
                // The usual grid on a 100 mm wafer.
                "measurement_areas" => 342,
                "thickness_nm" => round(draw.between(140.0, 165.0), 0),
                "composition_range" => Json::Obj(range),
                "sputtered_by" => name,
            })
        })
        .quote("thin_film_library", "cosputtering", move |_: &PendingRequest| {
            Some(Quote {
                price: Some(price),
                currency: None,
                lead_time: Some(Duration::from_secs(lead_days * 86_400)),
                note: Some(note.to_string()),
            })
        })
}

/// A sputter lab that is cheap and booked out for days.
pub fn sputter_lab_a(client: Client, options: SimOptions) -> Tenant {
    sputter("Sputter lab A simulator", client, options, 280.0, 5, "Next free chamber slot")
}

/// A sputter lab that is quick and charges for it.
pub fn sputter_lab_b(client: Client, options: SimOptions) -> Tenant {
    sputter("Sputter lab B simulator", client, options, 520.0, 1, "Express run")
}

fn batch(
    prefix: &'static str,
    lowest_yield: f64,
    highest_yield: f64,
    delay: Duration,
) -> impl FnMut(&PendingRequest) -> Result<Json, String> {
    move |request| {
        let mass = request.parameters["mass_g"].as_f64().filter(|m| *m > 0.0).ok_or("a mass above zero is needed")?;
        if request.parameters.str_at("composition").is_none_or(str::is_empty) {
            return Err("the composition is missing".into());
        }
        std::thread::sleep(delay);
        let share = Draw::seeded(&format!("{prefix}:{}", request.uuid)).between(lowest_yield, highest_yield);
        Ok(
            obj! { "batch_id" => label(prefix, &request.uuid), "mass_g" => round(mass * share, 2), "yield_percent" => round(share * 100.0, 1) },
        )
    }
}

/// Makes powders, a few grams or a batch.
pub fn powder_lab(client: Client, options: SimOptions) -> Tenant {
    Tenant::new("Powder lab simulator", client)
        .method("powder_sample", "coprecipitation", Json::Arr(Vec::new()), batch("PWD", 0.82, 0.95, options.delay))
        .method("scale_up", "batch_synthesis", Json::Arr(Vec::new()), batch("BATCH", 0.75, 0.9, options.delay))
}

/// X-ray diffraction: mostly a single phase, sometimes a minor oxide.
pub fn xrd(client: Client, options: SimOptions) -> Tenant {
    let delay = options.delay;
    Tenant::new("XRD simulator", client).method("phase_analysis", "xrd", Json::Arr(Vec::new()), move |request| {
        let batch = request.parameters.str_at("batch_id").filter(|b| !b.is_empty()).ok_or("the batch is missing")?;
        std::thread::sleep(delay);
        let mut draw = Draw::seeded(&format!("xrd:{batch}"));
        let pure = draw.unit() > 0.25;
        let mut phases = vec!["fcc solid solution"];
        if !pure {
            phases.push("rutile oxide, minor");
        }
        Ok(obj! { "phases" => phases, "phase_pure" => pure, "crystallite_size_nm" => round(draw.between(8.0, 24.0), 1) })
    })
}

/// The booked slots of each resource, as (start, end) in seconds.
type Slots = BTreeMap<String, Vec<(i64, i64)>>;

/// A calendar that hands out the next free slot of a resource. It stands
/// in for a booking system; `examples/tenants/elabftw_booking.py` serves
/// the same capability from the eLabFTW scheduler.
pub fn calendar(client: Client, options: SimOptions) -> Tenant {
    let delay = options.delay;
    let booked: Arc<Mutex<Slots>> = Arc::default();
    Tenant::new("Booking simulator", client).method("booking", "calendar", Json::Arr(Vec::new()), move |request| {
        let resource = request
            .parameters
            .str_at("resource")
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .ok_or("name what to book")?;
        let minutes = request.parameters["duration_minutes"]
            .as_i64()
            .filter(|m| (15..=1440).contains(m))
            .ok_or("the duration must be between 15 minutes and a day")?;
        std::thread::sleep(delay.min(Duration::from_millis(600)));
        // Not before the next full hour, nor before what was asked for.
        let now = Timestamp::now().secs();
        let mut start = (now / 3600 + 2) * 3600;
        if let Some(earliest) = request.parameters.str_at("earliest").and_then(Timestamp::parse) {
            start = start.max((earliest.secs() + 899) / 900 * 900);
        }
        let mut calendar = booked.lock().unwrap_or_else(|e| e.into_inner());
        let slots = calendar.entry(resource.to_string()).or_default();
        slots.sort_unstable();
        for (from, until) in slots.iter() {
            if start < *until && *from < start + minutes * 60 {
                start = *until;
            }
        }
        let end = start + minutes * 60;
        slots.push((start, end));
        Ok(obj! {
            "resource" => resource,
            "booked_from" => Timestamp::from_secs(start).to_rfc3339(),
            "booked_until" => Timestamp::from_secs(end).to_rfc3339(),
            "reference" => label("CAL", &request.uuid),
            "calendar" => "Booking simulator",
        })
    })
}

/// The simulated tenants of the catalyst campaign, by name.
pub fn catalogue() -> Vec<(&'static str, Factory)> {
    vec![
        ("Theory simulator", theory as Factory),
        ("Sputter lab A simulator", sputter_lab_a as Factory),
        ("Sputter lab B simulator", sputter_lab_b as Factory),
        ("Powder lab simulator", powder_lab as Factory),
        ("XRD simulator", xrd as Factory),
        ("Booking simulator", calendar as Factory),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use finales_core::schema;

    fn tenant(make: Factory) -> Tenant {
        make(Client::new("http://127.0.0.1:1", "nobody", "nothing").unwrap(), SimOptions { delay: Duration::ZERO })
    }

    fn request(quantity: &str, method: &str, parameters: Json) -> PendingRequest {
        PendingRequest {
            uuid: "0193f6a0-0000-7000-8000-00000000abcd".into(),
            ctime: String::new(),
            quantity: quantity.into(),
            method: method.into(),
            parameters,
            requesting_tenant: String::new(),
        }
    }

    fn contract(quantity: &str, method: &str) -> (Json, Json) {
        let found = capabilities()
            .into_iter()
            .find(|c| c.str_at("quantity") == Some(quantity) && c.str_at("method") == Some(method))
            .unwrap_or_else(|| panic!("{quantity}/{method} is defined"));
        (found["json_schema_specifications"].clone(), found["json_schema_result_output"].clone())
    }

    /// Runs a simulated method on parameters that satisfy its input schema
    /// and checks the result against its output schema.
    fn run(make: Factory, quantity: &str, method: &str, parameters: Json) -> Json {
        let (input, output) = contract(quantity, method);
        schema::validate(&input, &parameters).unwrap_or_else(|v| panic!("{quantity}/{method} input: {v:?}"));
        let result = tenant(make).try_method(&request(quantity, method, parameters)).expect("offered").expect("runs");
        schema::validate(&output, &result).unwrap_or_else(|v| panic!("{quantity}/{method} output: {v:?} in {result}"));
        result
    }

    #[test]
    fn every_capability_has_schemas_a_server_accepts() {
        let all = capabilities();
        assert_eq!(all.len(), 8);
        for capability in &all {
            for key in ["json_schema_specifications", "json_schema_result_output"] {
                schema::check_schema(&capability[key]).unwrap_or_else(|e| panic!("{}: {e}", capability["quantity"]));
            }
        }
    }

    #[test]
    fn the_simulated_campaign_hangs_together() {
        let space = obj! { "elements" => vec!["Pt", "Pd", "Ru"], "reaction" => "OER", "count" => 3 };
        let theory = run(theory, "catalyst_candidates", "dft_screening", space);
        let candidates = theory["candidates"].as_array().unwrap();
        assert_eq!(candidates.len(), 3);
        let best = &candidates[0];
        let total: f64 = best["composition"].as_object().unwrap().values().filter_map(Json::as_f64).sum();
        assert!((total - 1.0).abs() < 1e-9, "the fractions add up: {best}");
        assert!(best["predicted_overpotential_mV"].as_f64() <= candidates[2]["predicted_overpotential_mV"].as_f64());
        assert!(best["formula"].as_str().unwrap().starts_with("Pt"));

        let wafer =
            obj! { "elements" => vec!["Pt", "Pd", "Ru"], "centre" => best["composition"].clone(), "spread" => 0.2 };
        let library = run(sputter_lab_a, "thin_film_library", "cosputtering", wafer);
        assert_eq!(library["measurement_areas"], Json::from(342));
        assert!(library["library_id"].as_str().unwrap().starts_with("LIB-"));

        let powder = run(
            powder_lab,
            "powder_sample",
            "coprecipitation",
            obj! { "composition" => best["formula"].clone(), "mass_g" => 2 },
        );
        assert!(powder["mass_g"].as_f64().unwrap() < 2.0);
        let phases = run(xrd, "phase_analysis", "xrd", obj! { "batch_id" => powder["batch_id"].clone() });
        assert_eq!(phases["phase_pure"].as_bool(), Some(phases["phases"].as_array().unwrap().len() == 1));
        let scaled = run(
            powder_lab,
            "scale_up",
            "batch_synthesis",
            obj! { "composition" => best["formula"].clone(), "mass_g" => 50 },
        );
        assert!(scaled["batch_id"].as_str().unwrap().starts_with("BATCH-"));
    }

    #[test]
    fn the_calendar_never_books_a_resource_twice() {
        let mut calendar = tenant(calendar);
        let mut book = |resource: &str, minutes: i64| {
            let parameters = obj! { "resource" => resource, "duration_minutes" => minutes };
            let slot = calendar.try_method(&request("booking", "calendar", parameters)).unwrap().unwrap();
            let time = |key: &str| Timestamp::parse(slot[key].as_str().unwrap()).unwrap().secs();
            (time("booked_from"), time("booked_until"))
        };
        let first = book("SDC 1", 120);
        let second = book("SDC 1", 60);
        let other = book("SEM 2", 60);
        assert_eq!(first.1 - first.0, 7200);
        assert_eq!(second.0, first.1, "the second booking follows the first");
        assert_eq!(other.0, first.0, "another resource is free at the same time");
        assert!(first.0 > Timestamp::now().secs() + 3000, "not in the past, nor at once");
    }

    #[test]
    fn the_two_sputter_labs_quote_differently() {
        let quote = |make: Factory| {
            let tenant = tenant(make);
            tenant.quote_for(&request("thin_film_library", "cosputtering", Json::object())).expect("it quotes")
        };
        let (a, b) = (quote(sputter_lab_a), quote(sputter_lab_b));
        assert!(a.price < b.price && a.lead_time > b.lead_time);
    }
}
