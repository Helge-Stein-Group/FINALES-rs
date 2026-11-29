//! The self-contained demo: people, capabilities, simulated tenants, the
//! example forms and processes, and some work in progress.
//!
//! Apart from the accounts and the capabilities, everything is set up over
//! HTTP, the way an administrator would do it by hand.

use crate::simulate::{self, Simulators};
use finales_core::{obj, Json, Timestamp};
use finales_server::{broker, ApiError, App};
use finales_tenant::sim::{self, SimOptions};
use finales_tenant::{Client, ClientError};
use std::time::Duration;

/// The example forms, by id.
pub const FORMS: [(&str, &str); 12] = [
    ("transport-confirmation", include_str!("../../../examples/forms/transport-confirmation.form")),
    ("electrolyte-order", include_str!("../../../examples/forms/electrolyte-order.form")),
    ("order-approval", include_str!("../../../examples/forms/order-approval.form")),
    ("receipt-confirmation", include_str!("../../../examples/forms/receipt-confirmation.form")),
    ("screening-setup", include_str!("../../../examples/forms/screening-setup.form")),
    ("screening-review", include_str!("../../../examples/forms/screening-review.form")),
    ("catalyst-campaign", include_str!("../../../examples/forms/catalyst-campaign.form")),
    ("scale-up-decision", include_str!("../../../examples/forms/scale-up-decision.form")),
    ("edx-booking", include_str!("../../../examples/forms/edx-booking.form")),
    ("edx-result", include_str!("../../../examples/forms/edx-result.form")),
    ("sdc-result", include_str!("../../../examples/forms/sdc-result.form")),
    ("visual-inspection", include_str!("../../../examples/forms/visual-inspection.form")),
];

/// The example processes, in an order in which each finds what it calls.
pub const PROCESSES: [(&str, &str); 8] = [
    ("sample-transport", include_str!("../../../examples/sample-transport.bpmn")),
    ("cycle-and-predict-cell", include_str!("../../../examples/cycle-and-predict-cell.bpmn")),
    ("cell-degradation-workflow", include_str!("../../../examples/cell-degradation-workflow.bpmn")),
    ("electrolyte-order", include_str!("../../../examples/electrolyte-order.bpmn")),
    ("conductivity-screening", include_str!("../../../examples/conductivity-screening.bpmn")),
    ("edx-measurement", include_str!("../../../examples/edx-measurement.bpmn")),
    ("sdc-measurement", include_str!("../../../examples/sdc-measurement.bpmn")),
    ("catalyst-optimisation", include_str!("../../../examples/catalyst-optimisation.bpmn")),
];

/// The tenants whose requests people answer: name, members, what each
/// offers, and how: with a form, or with a process of its own.
struct Lab {
    name: &'static str,
    quantity: &'static str,
    method: &'static str,
    instructions: &'static str,
    form: Option<&'static str>,
    workflow: Option<&'static str>,
}

const LABS: [Lab; 3] = [
    Lab {
        name: "Lab hands",
        quantity: "inspection",
        method: "visual",
        instructions: "Look at every item under the lamp at bench 3. Photograph anything that is not as it should be.",
        form: Some("visual-inspection"),
        workflow: None,
    },
    Lab {
        name: "Analytics lab",
        quantity: "composition",
        method: "edx",
        instructions: "Map the whole library at 20 kV. Upload the spectra and the composition map.",
        form: None,
        workflow: Some("edx-measurement"),
    },
    Lab {
        name: "Electrochemistry lab",
        quantity: "activity",
        method: "scanning_droplet_cell",
        instructions: "Scan every area in fresh electrolyte. Upload the voltammograms.",
        form: None,
        workflow: Some("sdc-measurement"),
    },
];

/// The people of the demo and the groups they are in. Ada models and
/// deploys processes, which takes the group `modeler`.
pub const PEOPLE: [(&str, &[&str]); 4] =
    [("admin", &["admin"]), ("ada", &["research", "modeler"]), ("lena", &["lab"]), ("omar", &["purchasing"])];

pub struct DemoOptions {
    /// The password of all four demo accounts.
    pub password: String,
    /// How long a simulated measurement takes.
    pub delay: Duration,
    /// Let a simulated courier do the transports instead of people (the
    /// `sample-transport` process is then not deployed).
    pub with_courier: bool,
    pub quiet: bool,
}

fn api(error: ApiError) -> String {
    error.message()
}

fn http(what: &str) -> impl Fn(ClientError) -> String + '_ {
    move |error| format!("{what}: {error}")
}

/// Registers the capabilities published in FINALES2_schemas that are not
/// active yet. Returns how many were added.
pub fn add_builtin_capabilities(app: &App) -> Result<usize, String> {
    app.transact(|db| {
        let mut added = 0;
        for capability in finales_schemas::capabilities() {
            if broker::find_capability(db, capability.quantity, capability.method).is_none() {
                broker::add_capability(db, &capability.to_json(), Timestamp::now())?;
                added += 1;
            }
        }
        Ok(added)
    })
    .map_err(api)
}

/// Sets up everything on a fresh server that is already listening at
/// `url`, and starts the simulated tenants.
pub fn set_up(app: &App, url: &str, options: &DemoOptions) -> Result<Simulators, String> {
    for (name, groups) in PEOPLE {
        app.create_user(name, &options.password, groups.iter().map(|g| g.to_string()).collect()).map_err(api)?;
    }
    add_builtin_capabilities(app)?;

    let admin = Client::new(url, "admin", &options.password).map_err(|e| e.to_string())?;
    // Tenants that ask but offer nothing: the people, and an optimiser as
    // in the BIG-MAP demonstrator.
    for (name, contact, members) in
        [("Research group", "ada", vec!["ada", "lena", "omar"]), ("Optimizer", "ada", vec!["ada"])]
    {
        let spec = obj! { "name" => name, "contact_person" => contact, "limitations" => Json::Arr(Vec::new()), "members" => members };
        admin.post("/api/v1/tenants", &spec).map_err(http(name))?;
    }
    // Not everything is automated: a capability of the lab's own. The
    // simulated tenants bring those of the catalyst campaign.
    admin.post("/api/v1/capabilities", &inspection_capability()).map_err(http("inspection capability"))?;
    let running =
        simulate::start(url, &admin, options.with_courier, SimOptions { delay: options.delay }, options.quiet)?;

    for (id, text) in FORMS {
        let schema = Json::parse(text).map_err(|e| format!("{id}: {e}"))?;
        let name = schema.str_at("name").unwrap_or(id).to_string();
        admin.put(&format!("/api/v1/forms/{id}"), &obj! { "name" => name, "schema" => schema }).map_err(http(id))?;
    }
    for (id, xml) in PROCESSES {
        if id == "sample-transport" && options.with_courier {
            continue;
        }
        admin.post("/api/v1/definitions", &obj! { "xml" => xml }).map_err(http(id))?;
    }
    // The tenants whose requests people answer. They come last because
    // they name the forms and processes they answer with.
    for lab in LABS {
        let capability = format!("{}/{}", lab.quantity, lab.method);
        let spec = obj! {
            "name" => lab.name, "kind" => "human", "contact_person" => "lena", "members" => vec!["lena"],
            "limitations" => vec![obj! { "quantity" => lab.quantity, "method" => lab.method, "limitations" => Json::Arr(Vec::new()) }],
            "instructions" => Json::Obj([(capability.clone(), Json::from(lab.instructions))].into_iter().collect()),
            "forms" => Json::Obj(lab.form.map(|id| (capability.clone(), Json::from(id))).into_iter().collect()),
            "workflows" => Json::Obj(lab.workflow.map(|id| (capability.clone(), Json::from(id))).into_iter().collect()),
        };
        admin.post("/api/v1/tenants", &spec).map_err(http(lab.name))?;
    }
    Ok(running)
}

/// A capability that is not in FINALES2_schemas: looking at something.
/// It shows that an installation registers its own, and gives the human
/// tenant of the demo something only people can do.
pub fn inspection_capability() -> Json {
    obj! {
        "quantity" => "inspection",
        "method" => "visual",
        "json_schema_specifications" => obj! {
            "title" => "VisualInspectionInput", "type" => "object",
            "description" => "What to look at and what to look for.",
            "properties" => obj! {
                "items" => obj! { "type" => "string", "title" => "Items", "description" => "What is to be inspected, and where it is." },
                "look_for" => obj! { "type" => "string", "title" => "Look For", "description" => "The defects or features to check." },
            },
            "required" => vec!["items"],
        },
        "json_schema_result_output" => obj! {
            "title" => "VisualInspectionOutput", "type" => "object",
            "description" => "What was seen.",
            "properties" => obj! {
                "passed" => obj! { "type" => "boolean", "title" => "Passed", "description" => "Whether everything is as it should be." },
                "observations" => obj! { "type" => "string", "title" => "Observations", "description" => "What was noticed." },
                "inspected_by" => obj! { "type" => "string", "title" => "Inspected By", "description" => "Who looked." },
                "photos" => obj! { "type" => "array", "items" => obj! { "type" => "string" }, "title" => "Photos", "description" => "Ids of the attached photos." },
            },
            "required" => vec!["passed", "inspected_by"],
        },
    }
}

/// A LiPF6 / EC / EMC electrolyte as a list of formulation components.
pub fn electrolyte(salt: f64, ec: f64) -> Json {
    let parts = [("LiPF6", salt), ("EC", ec), ("EMC", 1.0 - salt - ec)];
    Json::Arr(
        parts
            .iter()
            .filter_map(|(name, fraction)| sim::component(name, (fraction * 1e4).round() / 1e4))
            .map(|c| finales_core::ToJson::to_json(&c))
            .collect(),
    )
}

/// The parameters of a degradation workflow request for `salt` and `ec`.
pub fn degradation_request(salt: f64, ec: f64) -> Json {
    let electrode = |smiles: &str, key: &str, loading: f64| {
        obj! {
            "material" => vec![obj! { "chemical" => obj! { "SMILES" => smiles, "InChIKey" => key }, "fraction" => 1.0, "fraction_type" => "molPerMol" }],
            "mass_loading" => loading,
            "size" => 1.54,
        }
    };
    obj! {
        "battery_chemistry" => obj! {
            "electrolyte" => electrolyte(salt, ec),
            "anode" => electrode("[C]", "OKTJSMMVPCPJKN-UHFFFAOYSA-N", 1.1),
            "cathode" => electrode("[Li+].[O-][Ni]=O", "VROAXDSNYPAOBJ-UHFFFAOYSA-N", 1.0),
        },
        "cell_info" => obj! { "batch" => "demo" },
    }
}

fn tenant_uuid(client: &Client, name: &str) -> Result<String, String> {
    let tenants = client.get("/tenants/", &[]).map_err(http("tenants"))?;
    tenants
        .as_array()
        .into_iter()
        .flatten()
        .find(|t| t.str_at("name") == Some(name))
        .and_then(|t| t.str_at("tenant_uuid"))
        .map(str::to_string)
        .ok_or_else(|| format!("the tenant {name} is not registered"))
}

/// Puts some work in progress on the demo server, as the researcher Ada.
pub fn start_work(url: &str, password: &str) -> Result<(), String> {
    let ada = Client::new(url, "ada", password).map_err(|e| e.to_string())?;
    let start = |process: &str, reference: &str, variables: Json| {
        let body = obj! { "process_id" => process, "business_key" => reference, "variables" => variables };
        ada.post("/api/v1/instances", &body).map(|_| ()).map_err(http(process))
    };
    start(
        "electrolyte-order",
        "Order 1041",
        obj! { "salt" => 0.09, "ec" => 0.3, "volume" => 4, "deliver_to" => "Assembly lab", "purpose" => "Baseline cells for the nickel-rich series" },
    )?;
    start(
        "electrolyte-order",
        "Order 1042",
        obj! { "salt" => 0.12, "ec" => 0.25, "volume" => 15, "deliver_to" => "Cycling lab", "purpose" => "Refill for the long-term cycling study" },
    )?;
    start(
        "conductivity-screening",
        "Screening A",
        obj! { "salt_levels" => vec![0.06, 0.09, 0.12], "ec_share" => 0.3, "celsius" => 25 },
    )?;

    // An optimiser asks for lifetimes, as F2Opt does in the demonstrator;
    // the cell degradation workflow answers.
    let optimizer = tenant_uuid(&ada, "Optimizer")?;
    let lifetime = finales_tenant::client::request_body(
        "degradationEOL",
        &["degradation_workflow"],
        &degradation_request(0.09, 0.27),
        &optimizer,
    );
    ada.post("/requests/", &lifetime).map_err(http("degradation request"))?;
    // And for something nobody offers yet.
    let parameters = obj! { "formulation" => electrolyte(0.1, 0.3), "temperature" => 298.15 };
    let orphan =
        finales_tenant::client::request_body("conductivity", &["polynomial_interpolation"], &parameters, &optimizer);
    ada.post("/requests/", &orphan).map_err(http("interpolation request"))?;
    // And for something people do.
    let research = tenant_uuid(&ada, "Research group")?;
    let look = obj! { "items" => "The three cells of batch B-17, tray 2 in the assembly lab", "look_for" => "Leaks, discolouration, bent casings" };
    let inspection = finales_tenant::client::request_body("inspection", &["visual"], &look, &research);
    ada.post("/requests/", &inspection).map_err(http("inspection request"))?;
    // The same, but given to whoever makes the best offer: the lab says
    // what it costs and when, and Ada accepts.
    let look = obj! { "items" => "The glovebox gloves in the assembly lab", "look_for" => "Cracks and pinholes" };
    let mut by_offer = finales_tenant::client::request_body("inspection", &["visual"], &look, &research);
    if let Some(map) = by_offer.as_object_mut() {
        map.insert("priority", Json::from("high"));
        map.insert("allocation", Json::from("offers"));
        map.insert("budget", obj! { "amount" => 40, "currency" => "EUR" });
    }
    ada.post("/requests/", &by_offer).map_err(http("inspection by offer"))?;

    // A campaign across labs. It runs by itself up to the EDX map, which
    // the Analytics lab serves with a process of its own.
    start(
        "catalyst-optimisation",
        "Campaign PtPdRu",
        obj! { "elements" => vec!["Pt", "Pd", "Ru"], "reaction" => "OER", "sputter_budget" => 400, "priority" => "high", "powder_mass" => 2 },
    )?;
    Ok(())
}
