//! Simulated lab tenants.
//!
//! The tenants of the BIG-MAP demonstrators drive real hardware and
//! licensed codes (the ASAB formulation robot, AutoBASS cell assembly, an
//! Arbin cycler, AiiDA molecular dynamics, a degradation model). These
//! stand-ins speak the same contracts — the typed requests and results of
//! `finales-schemas` — and answer with numbers from simple closed-form
//! models, so that a whole campaign can run on a laptop.
//!
//! The numbers are plausible in magnitude and trend (conductivity peaks
//! near 1 mol/l of salt and rises with temperature; cells fade with the
//! square root of the cycle count) but they are **not measurements and not
//! validated models**. Every simulated tenant carries "simulator" in its
//! name so that its results cannot be mistaken for data.

use crate::client::Client;
use crate::tenant::{PendingRequest, Tenant};
use finales_core::crypto::{sha256, uuid4};
use finales_core::{obj, FromJson, Json, Timestamp, ToJson};
use finales_schemas::common::{CellInfo, FormulationComponent, Location, MethodMeta, RunInfo};
use finales_schemas::{input, output};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Clone, Copy, Debug)]
pub struct SimOptions {
    /// How long a simulated measurement takes.
    pub delay: Duration,
}

impl Default for SimOptions {
    fn default() -> Self {
        SimOptions { delay: Duration::from_millis(1500) }
    }
}

/// A chemical the simulators know how to handle.
pub struct Chemical {
    pub name: &'static str,
    pub smiles: &'static str,
    pub inchi_key: &'static str,
    /// g/mol
    molar_mass: f64,
    /// g/cm³ at 25 °C; for the salt, the apparent density in solution.
    density: f64,
    kind: Kind,
    /// Largest mole fraction the formulation robot can dose.
    max_fraction: f64,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Salt,
    CyclicCarbonate,
    LinearCarbonate,
}

pub const CHEMICALS: [Chemical; 5] = [
    Chemical {
        name: "LiPF6",
        smiles: "[Li+].F[P-](F)(F)(F)(F)F",
        inchi_key: "AXPLOJNSKRXQPA-UHFFFAOYSA-N",
        molar_mass: 151.91,
        density: 2.0,
        kind: Kind::Salt,
        max_fraction: 0.16,
    },
    Chemical {
        name: "EC",
        smiles: "C1COC(=O)O1",
        inchi_key: "KMTRUDSVKNLOMY-UHFFFAOYSA-N",
        molar_mass: 88.06,
        density: 1.32,
        kind: Kind::CyclicCarbonate,
        max_fraction: 0.6,
    },
    Chemical {
        name: "PC",
        smiles: "CC1COC(=O)O1",
        inchi_key: "RUOJZAUFBMNUDX-UHFFFAOYSA-N",
        molar_mass: 102.09,
        density: 1.20,
        kind: Kind::CyclicCarbonate,
        max_fraction: 0.6,
    },
    Chemical {
        name: "EMC",
        smiles: "CCOC(=O)OC",
        inchi_key: "JBTWLSYIZRCDFO-UHFFFAOYSA-N",
        molar_mass: 104.10,
        density: 1.01,
        kind: Kind::LinearCarbonate,
        max_fraction: 1.0,
    },
    Chemical {
        name: "DMC",
        smiles: "COC(=O)OC",
        inchi_key: "IEJIGPNLZYLLBP-UHFFFAOYSA-N",
        molar_mass: 90.08,
        density: 1.07,
        kind: Kind::LinearCarbonate,
        max_fraction: 1.0,
    },
];

/// A formulation component of a known chemical, by its short name.
pub fn component(name: &str, fraction: f64) -> Option<FormulationComponent> {
    let chemical = CHEMICALS.iter().find(|c| c.name == name)?;
    Some(FormulationComponent {
        chemical: finales_schemas::common::Chemical {
            smiles: chemical.smiles.to_string(),
            inchi_key: chemical.inchi_key.to_string(),
        },
        fraction,
        fraction_type: "molPerMol".to_string(),
    })
}

const ROOM_TEMPERATURE: f64 = 298.15;

/// What the models need to know about a formulation.
#[derive(Debug)]
struct Mixture {
    /// Mole fraction of salt.
    salt: f64,
    /// Share of cyclic carbonates among the solvents.
    cyclic: f64,
    /// g/cm³ at 25 °C, by ideal mixing of volumes.
    density: f64,
}

fn mixture(formulation: &[FormulationComponent]) -> Result<Mixture, String> {
    let total: f64 = formulation.iter().map(|c| c.fraction).sum();
    if formulation.is_empty() || total <= 0.0 || formulation.iter().any(|c| c.fraction < 0.0) {
        return Err("the formulation needs components with positive fractions".into());
    }
    let (mut salt, mut cyclic, mut mass, mut volume) = (0.0, 0.0, 0.0, 0.0);
    for part in formulation {
        let chemical = CHEMICALS.iter().find(|c| c.inchi_key == part.chemical.inchi_key).ok_or_else(|| {
            format!("the chemical {} ({}) is not stocked", part.chemical.smiles, part.chemical.inchi_key)
        })?;
        if part.fraction_type != "molPerMol" {
            return Err(format!("fractions must be given as molPerMol, not {}", part.fraction_type));
        }
        let x = part.fraction / total;
        match chemical.kind {
            Kind::Salt => salt += x,
            Kind::CyclicCarbonate => cyclic += x,
            Kind::LinearCarbonate => {}
        }
        mass += x * chemical.molar_mass;
        volume += x * chemical.molar_mass / chemical.density;
    }
    let solvent = 1.0 - salt;
    Ok(Mixture { salt, cyclic: if solvent > 0.0 { cyclic / solvent } else { 0.0 }, density: mass / volume })
}

/// Ionic conductivity in S/m: a single maximum over the salt content, a
/// mild optimum in the cyclic/linear solvent ratio, Arrhenius in
/// temperature.
fn conductivity(mix: &Mixture, temperature: f64) -> f64 {
    const SALT_AT_PEAK: f64 = 0.09;
    let salt_term = (mix.salt / SALT_AT_PEAK) * (1.0 - mix.salt / SALT_AT_PEAK).exp();
    let solvent_term = 0.70 + mix.cyclic * (1.0 - mix.cyclic);
    let thermal = (1800.0 * (1.0 / ROOM_TEMPERATURE - 1.0 / temperature)).exp();
    salt_term * solvent_term * thermal
}

/// Density in g/cm³ with linear thermal expansion.
fn density(mix: &Mixture, temperature: f64) -> f64 {
    mix.density * (1.0 - 0.0011 * (temperature - ROOM_TEMPERATURE))
}

/// Reproducible scatter: the same request always gets the same "noise".
struct Scatter(u64);

impl Scatter {
    fn seeded(seed: &str) -> Scatter {
        let digest = sha256(seed.as_bytes());
        Scatter(u64::from_le_bytes(digest[..8].try_into().expect("eight bytes")) | 1)
    }

    /// Uniform in [0, 1).
    fn unit(&mut self) -> f64 {
        // xorshift64*
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// A factor within `1 ± relative`.
    fn around_one(&mut self, relative: f64) -> f64 {
        1.0 + relative * (2.0 * self.unit() - 1.0)
    }
}

fn round(value: f64, digits: i32) -> f64 {
    let scale = 10f64.powi(digits);
    (value * scale).round() / scale
}

fn parameters<T: FromJson>(request: &PendingRequest) -> Result<T, String> {
    T::from_json(&request.parameters).map_err(|e| format!("the parameters cannot be read: {e}"))
}

fn run_info(formulation: &[FormulationComponent], rig: &str, request: &PendingRequest) -> RunInfo {
    RunInfo {
        formulation: formulation.to_vec(),
        internal_reference: format!("{rig}-{}", &request.uuid[..request.uuid.len().min(8)]),
        formulation_info: None,
        chemicals_info: None,
    }
}

fn good() -> MethodMeta {
    MethodMeta { success: true, rating: 4 }
}

fn fraction_limit(chemical: &Chemical) -> Json {
    obj! {
        "chemical" => obj! { "SMILES" => chemical.smiles, "InChIKey" => chemical.inchi_key },
        "fraction" => vec![obj! { "min" => 0.0, "max" => chemical.max_fraction }],
        "fraction_type" => vec!["molPerMol"],
    }
}

/// Any mixture of the stocked chemicals, each up to its dosing limit.
fn formulation_limit() -> Json {
    Json::Arr(vec![Json::Arr(CHEMICALS.iter().map(fraction_limit).collect())])
}

fn sample_limits(coldest: f64, warmest: f64) -> Json {
    Json::Arr(vec![obj! {
        "formulation" => formulation_limit(),
        "temperature" => vec![obj! { "min" => coldest, "max" => warmest }],
    }])
}

/// The formulation and characterisation robot: mixes electrolytes and
/// measures their conductivity and density.
pub fn asab(client: Client, options: SimOptions) -> Tenant {
    let delay = options.delay;
    Tenant::new("ASAB simulator", client)
        .method("conductivity", "two_electrode", sample_limits(288.15, 318.15), move |request| {
            let input: input::conductivity::ConductivityInput = parameters(request)?;
            let mix = mixture(&input.formulation)?;
            let temperature = input.temperature.unwrap_or(ROOM_TEMPERATURE);
            let mut scatter = Scatter::seeded(&request.uuid);
            std::thread::sleep(delay);
            // Three fillings of the measuring cell.
            let values =
                (0..3).map(|_| round(conductivity(&mix, temperature) * scatter.around_one(0.012), 4)).collect();
            let result = output::conductivity::TwoElectrodeOutput {
                run_info: run_info(&input.formulation, "ASAB", request),
                conductivity: output::conductivity::ConductivityOutput {
                    values,
                    meta: good(),
                    temperature: Some(temperature),
                },
            };
            Ok(result.to_json())
        })
        .method("density", "vibrating_tube_densimetry", sample_limits(288.15, 318.15), move |request| {
            let input: input::density::DensityInput = parameters(request)?;
            let mix = mixture(&input.formulation)?;
            let temperature = input.temperature.unwrap_or(ROOM_TEMPERATURE);
            let mut scatter = Scatter::seeded(&request.uuid);
            std::thread::sleep(delay);
            let values = (0..3).map(|_| round(density(&mix, temperature) * scatter.around_one(0.0008), 4)).collect();
            let result = output::density::VibratingTubeDensimetryOutput {
                run_info: run_info(&input.formulation, "ASAB", request),
                density: output::density::DensityOutput { values, meta: good(), temperature: Some(temperature) },
                viscosity: None,
            };
            Ok(result.to_json())
        })
        .method(
            "electrolyte",
            "flow",
            Json::Arr(vec![obj! {
                "electrolyte" => obj! { "formulation" => formulation_limit() },
                "volume" => vec![obj! { "min" => 0.5, "max" => 20.0 }],
            }]),
            move |request| {
                let input: input::electrolyte::FlowInput = parameters(request)?;
                mixture(&input.electrolyte.formulation)?;
                let mut scatter = Scatter::seeded(&request.uuid);
                std::thread::sleep(delay);
                // What was actually dosed: each pump is off by a little.
                let mut dosed: Vec<FormulationComponent> = input.electrolyte.formulation.clone();
                for part in &mut dosed {
                    part.fraction *= scatter.around_one(0.004);
                }
                let total: f64 = dosed.iter().map(|c| c.fraction).sum();
                for part in &mut dosed {
                    part.fraction = round(part.fraction / total, 5);
                }
                let vial = 1 + (scatter.unit() * 24.0) as i64;
                let result = output::electrolyte::FlowOutput {
                    run_info: run_info(&dosed, "ASAB", request),
                    electrolyte: output::electrolyte::ElectrolyteOutput {
                        formulation: dosed.clone(),
                        volume: input.volume,
                        location: Location {
                            address: "Formulation lab (simulated)".into(),
                            detail_1: Some("ASAB output rack".into()),
                            detail_2: Some(format!("vial {vial}")),
                        },
                        meta: good(),
                    },
                };
                Ok(result.to_json())
            },
        )
}

/// Molecular dynamics: the same quantities from simulation, slower and
/// with wider scatter, over a wider temperature range.
pub fn molecular_dynamics(client: Client, options: SimOptions) -> Tenant {
    let delay = options.delay * 2;
    fn molecules(formulation: &[FormulationComponent]) -> BTreeMap<String, i64> {
        let total: f64 = formulation.iter().map(|c| c.fraction).sum();
        formulation
            .iter()
            .map(|c| (c.chemical.inchi_key.clone(), (1200.0 * c.fraction / total).round() as i64))
            .collect()
    }
    Tenant::new("Molecular dynamics simulator", client)
        .method("conductivity", "molecular_dynamics", sample_limits(243.15, 353.15), move |request| {
            let input: input::conductivity::ConductivityInput = parameters(request)?;
            let mix = mixture(&input.formulation)?;
            let temperature = input.temperature.unwrap_or(ROOM_TEMPERATURE);
            let mut scatter = Scatter::seeded(&request.uuid);
            std::thread::sleep(delay);
            // Classical force fields tend to underestimate ion mobility.
            let value = conductivity(&mix, temperature) * 0.92 * scatter.around_one(0.06);
            let result = output::conductivity::MolecularDynamicsOutput {
                run_info: run_info(&input.formulation, "MD", request),
                conductivity: output::conductivity::ConductivityOutput {
                    values: vec![round(value, 4)],
                    meta: MethodMeta { success: true, rating: 3 },
                    temperature: Some(temperature),
                },
                density: Some(output::density::DensityOutput {
                    values: vec![round(density(&mix, temperature) * scatter.around_one(0.01), 4)],
                    meta: MethodMeta { success: true, rating: 3 },
                    temperature: Some(temperature),
                }),
                rdf: None,
                number_molecules_per_component: Some(molecules(&input.formulation)),
            };
            Ok(result.to_json())
        })
        .method("density", "molecular_dynamics", sample_limits(243.15, 353.15), move |request| {
            let input: input::density::DensityInput = parameters(request)?;
            let mix = mixture(&input.formulation)?;
            let temperature = input.temperature.unwrap_or(ROOM_TEMPERATURE);
            let mut scatter = Scatter::seeded(&request.uuid);
            std::thread::sleep(delay);
            let result = output::density::MolecularDynamicsOutput {
                run_info: run_info(&input.formulation, "MD", request),
                density: output::density::DensityOutput {
                    values: vec![round(density(&mix, temperature) * scatter.around_one(0.01), 4)],
                    meta: MethodMeta { success: true, rating: 3 },
                    temperature: Some(temperature),
                },
                conductivity: None,
                rdf: None,
                number_molecules_per_component: Some(molecules(&input.formulation)),
            };
            Ok(result.to_json())
        })
}

/// The coin-cell assembly robot.
pub fn autobass(client: Client, options: SimOptions) -> Tenant {
    let delay = options.delay;
    Tenant::new("AutoBASS simulator", client).method(
        "cell_assembly",
        "autobass_assembly",
        Json::Arr(vec![obj! { "batch_volume" => vec![obj! { "min" => 1, "max" => 64, "step" => 1 }] }]),
        move |request| {
            let input: input::cell_assembly::AssemblyInput = parameters(request)?;
            let count = input.batch_volume.unwrap_or(8);
            if !(1..=64).contains(&count) {
                return Err(format!("a batch holds 1 to 64 cells, not {count}"));
            }
            std::thread::sleep(delay);
            let now = Timestamp::now();
            let batch_id = format!("B-{}", &uuid4()[..8]);
            let cells = (1..=count)
                .map(|number| {
                    let mut info = input.cell_info.clone();
                    info.cell_name = Some(format!("{batch_id}-{number:02}"));
                    info.uuid = Some(uuid4());
                    info.assembly_date = Some(now.date_string());
                    info.batch = Some(batch_id.clone());
                    info.cell_location = Some(Location {
                        address: "Assembly lab (simulated)".into(),
                        detail_1: Some("AutoBASS output tray".into()),
                        detail_2: Some(format!("slot {number}")),
                    });
                    output::cell_assembly::AssemblyOutput {
                        cell_info: info,
                        cell: input.cell.clone(),
                        manufacturing_img: format!("sim://autobass/{batch_id}/{number:02}.png"),
                        meta: good(),
                        temperature: Some(294.15),
                        sealing_time: Some(now.to_rfc3339()),
                    }
                })
                .collect();
            Ok(output::cell_assembly::AutoBASSOutput { batch_output: cells, batch_id }.to_json())
        },
    )
}

/// Channels of the simulated cycler and who holds them.
#[derive(Default)]
struct Channels {
    reservations: BTreeMap<String, Vec<i64>>,
}

const CHANNEL_COUNT: i64 = 32;

impl Channels {
    fn free(&self) -> Vec<i64> {
        (1..=CHANNEL_COUNT).filter(|c| !self.reservations.values().any(|held| held.contains(c))).collect()
    }
}

/// The battery cycler: reserves channels, then cycles cells on them.
pub fn cycler(client: Client, options: SimOptions) -> Tenant {
    let delay = options.delay;
    let channels = Arc::new(Mutex::new(Channels::default()));
    let (for_reservation, for_cycling) = (channels.clone(), channels);
    Tenant::new("Cycler simulator", client)
        .method(
            "cycling_channel",
            "service",
            Json::Arr(vec![
                obj! { "number_required_channels" => vec![obj! { "min" => 1, "max" => CHANNEL_COUNT, "step" => 1 }] },
            ]),
            move |request| {
                let input: input::cycling_channel::CyclingChannelInput = parameters(request)?;
                let mut channels = for_reservation.lock().unwrap_or_else(|e| e.into_inner());
                let free = channels.free();
                let wanted = input.number_required_channels.max(0) as usize;
                let result = if wanted == 0 || wanted > free.len() {
                    output::cycling_channel::CyclingChannelOutput { success: false, reservation_id: None }
                } else {
                    let id = format!("R-{}", &uuid4()[..8]);
                    channels.reservations.insert(id.clone(), free[..wanted].to_vec());
                    output::cycling_channel::CyclingChannelOutput { success: true, reservation_id: Some(id) }
                };
                Ok(result.to_json())
            },
        )
        .method(
            "capacity",
            "cycling",
            Json::Arr(vec![obj! {
                "cycling_protocol" => vec!["BIG-MAP-Standard"],
                "number_cycles" => vec![obj! { "min" => 10, "max" => 1000, "step" => 1 }],
            }]),
            move |request| {
                let input: input::capacity::CapacityCyclingInput = parameters(request)?;
                let cycles = input.number_cycles;
                if cycles < 1 {
                    return Err("at least one cycle is needed".into());
                }
                // Take a channel out of the reservation; without a known
                // reservation (after a restart, say) use any free one.
                let channel = {
                    let mut channels = for_cycling.lock().unwrap_or_else(|e| e.into_inner());
                    let reserved = channels.reservations.get_mut(&input.reservation_number).and_then(|held| held.pop());
                    if channels.reservations.get(&input.reservation_number).is_some_and(Vec::is_empty) {
                        channels.reservations.remove(&input.reservation_number);
                    }
                    reserved.or_else(|| channels.free().first().copied()).unwrap_or(1)
                };
                std::thread::sleep(delay);

                // Fade with the square root of the cycle count (interphase
                // growth) plus a small linear term; each cell is a little
                // different.
                let identity = input.cell_info.uuid.clone().or(input.cell_info.cell_name.clone()).unwrap_or_default();
                let mut cell = Scatter::seeded(&format!("cell:{identity}"));
                let initial = input.capacity.unwrap_or(0.0019) * cell.around_one(0.03);
                let root_fade = 0.0055 * cell.around_one(0.35);
                let linear_fade = 0.00028 * cell.around_one(0.5);
                let efficiency = 0.9975 * cell.around_one(0.0008);
                let mut noise = Scatter::seeded(&request.uuid);
                let mut capacities = Vec::with_capacity(2 * cycles as usize);
                let discharge_at = |n: f64| initial * (1.0 - root_fade * n.sqrt() - linear_fade * n).max(0.05);
                for n in 1..=cycles {
                    let discharge = discharge_at(n as f64) * noise.around_one(0.0015);
                    capacities.push(round(discharge / efficiency, 7));
                    capacities.push(round(discharge, 7));
                }
                let late = cycles.min(100) as f64;
                let result = output::capacity::CapacityCyclingOutput {
                    capacity_list: capacities,
                    channel_list: vec![channel],
                    cell_info: input.cell_info.clone(),
                    delta_coulombic_efficiency: Some(round((1.0 - efficiency) * 0.1 * noise.around_one(0.2), 6)),
                    voltage_gap_charge_discharge: Some(round(0.012 + 0.9 * root_fade * late.sqrt() / 10.0, 5)),
                    capacity_vector_variance: Some(round((1.0 - discharge_at(late) / discharge_at(10.0)).powi(2), 7)),
                };
                Ok(result.to_json())
            },
        )
}

/// Least-squares line through `(x, y)`; returns (slope, intercept).
fn fit_line(points: &[(f64, f64)]) -> (f64, f64) {
    let n = points.len() as f64;
    let (mean_x, mean_y) = (points.iter().map(|p| p.0).sum::<f64>() / n, points.iter().map(|p| p.1).sum::<f64>() / n);
    let spread: f64 = points.iter().map(|p| (p.0 - mean_x).powi(2)).sum();
    if spread == 0.0 {
        return (0.0, mean_y);
    }
    let slope = points.iter().map(|p| (p.0 - mean_x) * (p.1 - mean_y)).sum::<f64>() / spread;
    (slope, mean_y - slope * mean_x)
}

/// The end-of-life predictor: extrapolates the measured fade to 80 % of
/// the initial capacity.
pub fn degradation_model(client: Client, options: SimOptions) -> Tenant {
    let delay = options.delay;
    Tenant::new("Degradation model simulator", client).method(
        "degradationEOL",
        "degradation_model",
        Json::Arr(Vec::new()),
        move |request| {
            let input: input::degradation_eol::DegradationEOLInput = parameters(request)?;
            let mix = mixture(&input.battery_chemistry.electrolyte)?;
            std::thread::sleep(delay);
            // The cycler reports charge and discharge alternately; the
            // discharge values are the second of each pair.
            let measured: Vec<f64> = input.input_cycles.clone().unwrap_or_default();
            let discharge: Vec<f64> = if measured.len() >= 4 && measured.len().is_multiple_of(2) {
                measured.chunks(2).map(|pair| pair[1]).collect()
            } else {
                measured
            };
            let mut scatter = Scatter::seeded(&request.uuid);
            let (end_of_life, uncertainty, start, slope, rating) = if discharge.len() >= 10 && discharge[0] > 0.0 {
                // Fit the later 60 % of the data, where the fade is close
                // to linear, and follow the line down to 80 %.
                let from = discharge.len() * 2 / 5;
                let points: Vec<(f64, f64)> =
                    discharge.iter().enumerate().skip(from).map(|(i, q)| ((i + 1) as f64, *q)).collect();
                let (slope, intercept) = fit_line(&points);
                let threshold = 0.8 * discharge[0];
                let seen = discharge.len() as f64;
                let reached = if slope < 0.0 { (threshold - intercept) / slope } else { f64::INFINITY };
                let end = reached.clamp(seen, 5000.0);
                let residual = (points.iter().map(|(x, y)| (y - (slope * x + intercept)).powi(2)).sum::<f64>()
                    / points.len() as f64)
                    .sqrt();
                let relative = (residual / discharge[0]).max(0.002);
                // The further the extrapolation, the wider the band.
                let uncertainty = end * (0.04 + 6.0 * relative) * (end / seen).sqrt().min(4.0) / 2.0;
                (end, uncertainty, (seen, slope * seen + intercept), slope, 4)
            } else {
                // No cycling data: a prior from the electrolyte alone.
                let end = (350.0 + 500.0 * mix.cyclic * (1.0 - mix.cyclic)) * scatter.around_one(0.1);
                let capacity = 0.0019;
                (end, end * 0.4, (0.0, capacity), -0.2 * capacity / end, 2)
            };
            let steps = 40usize;
            let (start_cycle, start_capacity) = start;
            let trajectory: Vec<f64> = (0..=steps)
                .map(|i| {
                    let cycle = start_cycle + (end_of_life - start_cycle) * i as f64 / steps as f64;
                    // Reported in mAh.
                    round((start_capacity + slope * (cycle - start_cycle)) * 1000.0, 5)
                })
                .collect();
            let band: Vec<f64> =
                (0..=steps).map(|i| round(trajectory[i].abs() * (0.01 + 0.05 * i as f64 / steps as f64), 5)).collect();
            let result = output::degradation_eol::DegradationModelOutput {
                run_info: run_info(&input.battery_chemistry.electrolyte, "EOL", request),
                degradation_eol: output::degradation_eol::DegradationEOLOutput {
                    end_of_life: end_of_life.round() as i64,
                    end_of_life_uncertainty: round(uncertainty, 1),
                    capacity_trajectory: trajectory,
                    capacity_trajectory_uncertainty: band,
                    meta: MethodMeta { success: true, rating },
                    cell_info: input.cell_info.clone(),
                },
            };
            Ok(result.to_json())
        },
    )
}

/// A courier that confirms every transport at once. Useful for unattended
/// runs; in an interactive setup a person does this (see the
/// `sample-transport` example process).
pub fn courier(client: Client, options: SimOptions) -> Tenant {
    let delay = options.delay;
    Tenant::new("Courier simulator", client).method(
        "transport",
        "transport_service",
        Json::Arr(Vec::new()),
        move |request| {
            let input: input::transport::TransportInput = parameters(request)?;
            std::thread::sleep(delay);
            let result = output::transport::TransportOutput {
                success: true,
                actual_new_location: input.destination.clone(),
                executant: "Courier simulator".into(),
            };
            Ok(result.to_json())
        },
    )
}

/// The account name the simulated tenant `name` signs in with by default.
pub fn account_of(name: &str) -> String {
    let short: String = name
        .trim_end_matches(" simulator")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect();
    format!("sim-{short}")
}

/// A constructor for one simulated tenant.
pub type Factory = fn(Client, SimOptions) -> Tenant;

/// Every simulated tenant by name. The courier is last; leave it out when
/// people do the transports.
pub fn catalogue() -> Vec<(&'static str, Factory)> {
    vec![
        ("ASAB simulator", asab as Factory),
        ("Molecular dynamics simulator", molecular_dynamics as Factory),
        ("AutoBASS simulator", autobass as Factory),
        ("Cycler simulator", cycler as Factory),
        ("Degradation model simulator", degradation_model as Factory),
    ]
    .into_iter()
    .chain(crate::lab::catalogue())
    .chain([("Courier simulator", courier as Factory)])
    .collect()
}

/// Blank cell metadata, for building requests.
pub fn blank_cell_info() -> CellInfo {
    CellInfo {
        cell_name: None,
        uuid: None,
        assembly_date: None,
        batch: None,
        anode_info: None,
        cathode_info: None,
        electrolyte_info: None,
        cell_location: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use finales_core::schema;

    fn client() -> Client {
        Client::new("http://127.0.0.1:1", "sim", "unused").unwrap()
    }

    fn fast() -> SimOptions {
        SimOptions { delay: Duration::ZERO }
    }

    fn electrolyte(salt: f64, ec: f64) -> Vec<FormulationComponent> {
        vec![
            component("LiPF6", salt).unwrap(),
            component("EC", ec).unwrap(),
            component("EMC", 1.0 - salt - ec).unwrap(),
        ]
    }

    #[test]
    fn the_models_have_the_expected_shape() {
        let at = |salt: f64, temperature: f64| conductivity(&mixture(&electrolyte(salt, 0.3)).unwrap(), temperature);
        // A maximum over the salt content, in the range seen for carbonate
        // electrolytes (about 1 S/m).
        assert!(at(0.09, 298.15) > at(0.03, 298.15) && at(0.09, 298.15) > at(0.15, 298.15));
        assert!((0.6..1.3).contains(&at(0.09, 298.15)), "{}", at(0.09, 298.15));
        assert!(at(0.09, 313.15) > at(0.09, 298.15), "warmer conducts better");
        assert_eq!(at(0.0, 298.15), 0.0, "no salt, no ions");

        let rho = |salt: f64, temperature: f64| density(&mixture(&electrolyte(salt, 0.3)).unwrap(), temperature);
        assert!((1.05..1.35).contains(&rho(0.09, 298.15)), "{}", rho(0.09, 298.15));
        assert!(rho(0.12, 298.15) > rho(0.04, 298.15), "salt makes it denser");
        assert!(rho(0.09, 313.15) < rho(0.09, 298.15), "warmer is lighter");

        assert!(mixture(&[]).is_err());
        let mut unknown = electrolyte(0.1, 0.3);
        unknown[1].chemical.inchi_key = "XXXXXXXXXXXXXX-UHFFFAOYSA-N".into();
        assert!(mixture(&unknown).unwrap_err().contains("not stocked"));
    }

    #[test]
    fn scatter_is_reproducible_and_bounded() {
        let draw = |seed: &str| {
            let mut s = Scatter::seeded(seed);
            (0..200).map(|_| s.around_one(0.05)).collect::<Vec<_>>()
        };
        assert_eq!(draw("a"), draw("a"));
        assert_ne!(draw("a"), draw("b"));
        assert!(draw("a").iter().all(|f| (0.95..=1.05).contains(f)));
        let mean = draw("a").iter().sum::<f64>() / 200.0;
        assert!((mean - 1.0).abs() < 0.01);
    }

    #[test]
    fn a_line_is_recovered() {
        let points: Vec<(f64, f64)> = (0..20).map(|i| (i as f64, 3.0 - 0.25 * i as f64)).collect();
        let (slope, intercept) = fit_line(&points);
        assert!((slope + 0.25).abs() < 1e-12 && (intercept - 3.0).abs() < 1e-12);
    }

    /// Every simulated tenant only claims capabilities that exist, upstream
    /// or among those of the catalyst campaign, with limitations that
    /// restrict real parameters.
    #[test]
    fn registrations_refer_to_known_capabilities() {
        let own = crate::lab::capabilities();
        for (name, make) in catalogue() {
            let tenant = make(client(), fast());
            assert_eq!(tenant.name, name);
            let registration = tenant.registration();
            let entries = registration["limitations"].as_array().unwrap();
            assert!(!entries.is_empty());
            for entry in entries {
                let (quantity, method) = (entry.str_at("quantity").unwrap(), entry.str_at("method").unwrap());
                let input = finales_schemas::capability(quantity, method)
                    .map(|c| c.input_schema.clone())
                    .or_else(|| {
                        own.iter()
                            .find(|c| c.str_at("quantity") == Some(quantity) && c.str_at("method") == Some(method))
                            .map(|c| c["json_schema_specifications"].clone())
                    })
                    .unwrap_or_else(|| panic!("{name} offers {quantity}/{method}, which is not defined anywhere"));
                let properties = input["properties"].as_object().unwrap();
                for set in entry["limitations"].as_array().unwrap() {
                    for key in set.as_object().unwrap().keys() {
                        assert!(properties.contains_key(key), "{name}: {quantity}/{method} has no parameter {key}");
                    }
                }
            }
        }
        assert_eq!(account_of("Molecular dynamics simulator"), "sim-moleculardynamics");
        assert_eq!(account_of("ASAB simulator"), "sim-asab");
    }

    /// Runs each method on a request it accepts and checks the result
    /// against the published output schema.
    #[test]
    fn results_satisfy_the_published_schemas() {
        use finales_schemas::common::{BatteryChemistry, Cell, Electrode};
        let formulation = electrolyte(0.09, 0.3);
        let chemistry = BatteryChemistry { electrolyte: formulation.clone(), anode: None, cathode: None };
        let electrode = |smiles: &str, key: &str| Electrode {
            material: vec![FormulationComponent {
                chemical: finales_schemas::common::Chemical { smiles: smiles.into(), inchi_key: key.into() },
                fraction: 1.0,
                fraction_type: "molPerMol".into(),
            }],
            mass_loading: Some(2.0),
            size: Some(1.54),
        };
        let graphite = electrode("[C]", "OKTJSMMVPCPJKN-UHFFFAOYSA-N");
        let nickelate = electrode("[Li+].[O-][Ni]=O", "VROAXDSNYPAOBJ-UHFFFAOYSA-N");
        let mut cell_info = blank_cell_info();
        cell_info.cell_name = Some("test cell".into());
        let home = Location { address: "Lab".into(), detail_1: None, detail_2: None };

        let cases: Vec<(&str, &str, Json)> = vec![
            (
                "conductivity",
                "two_electrode",
                input::conductivity::ConductivityInput { formulation: formulation.clone(), temperature: Some(303.15) }
                    .to_json(),
            ),
            (
                "conductivity",
                "molecular_dynamics",
                input::conductivity::ConductivityInput { formulation: formulation.clone(), temperature: None }
                    .to_json(),
            ),
            (
                "density",
                "vibrating_tube_densimetry",
                input::density::DensityInput { formulation: formulation.clone(), temperature: Some(298.15) }.to_json(),
            ),
            (
                "density",
                "molecular_dynamics",
                input::density::DensityInput { formulation: formulation.clone(), temperature: Some(333.15) }.to_json(),
            ),
            (
                "electrolyte",
                "flow",
                input::electrolyte::FlowInput {
                    electrolyte: input::electrolyte::ElectrolyteInput { formulation: formulation.clone() },
                    volume: 4.0,
                }
                .to_json(),
            ),
            (
                "cell_assembly",
                "autobass_assembly",
                input::cell_assembly::AssemblyInput {
                    cell: Cell {
                        battery_chemistry: BatteryChemistry {
                            anode: Some(graphite),
                            cathode: Some(nickelate),
                            ..chemistry.clone()
                        },
                        separator: None,
                        electrolyte_volume: Some(35.0),
                    },
                    cell_info: cell_info.clone(),
                    batch_volume: Some(3),
                }
                .to_json(),
            ),
            (
                "cycling_channel",
                "service",
                input::cycling_channel::CyclingChannelInput {
                    number_required_channels: 3,
                    cycling_protocol: None,
                    number_cycles: Some(50),
                }
                .to_json(),
            ),
            (
                "capacity",
                "cycling",
                input::capacity::CapacityCyclingInput {
                    cycling_protocol: "BIG-MAP-Standard".into(),
                    number_cycles: 50,
                    cell_info: cell_info.clone(),
                    location: home.clone(),
                    reservation_number: "R-unknown".into(),
                    i_max: None,
                    v_max: Some(4.2),
                    v_min: Some(2.5),
                    capacity: Some(0.0019),
                    c_rate_charge_formation: None,
                    c_rate_discharge_formation: None,
                    cv_i_cutoff_formation: None,
                    repetions_formation_cycle: None,
                    cycling_v_max: None,
                    cycling_v_min: None,
                    c_rate_charge: None,
                    c_rate_discharge: None,
                    cv_i_cutoff: None,
                }
                .to_json(),
            ),
            (
                "degradationEOL",
                "degradation_model",
                input::degradation_eol::DegradationEOLInput {
                    battery_chemistry: chemistry.clone(),
                    input_cycles: Some((1..=60).flat_map(|n| [0.0019, 0.0019 * (1.0 - 0.002 * n as f64)]).collect()),
                    average_charging_rate: None,
                    maximum_charging_rate: None,
                    minimum_charging_rate: None,
                    delta_coulombic_efficiency: None,
                    voltage_gap_charge_discharge: None,
                    capacity_vector_variance: None,
                    cell_info: cell_info.clone(),
                }
                .to_json(),
            ),
            (
                "transport",
                "transport_service",
                input::transport::TransportInput {
                    origin: home.clone(),
                    destination: Location { address: "Cycler".into(), detail_1: None, detail_2: None },
                }
                .to_json(),
            ),
        ];

        let mut tenants: Vec<Tenant> = catalogue().into_iter().map(|(_, make)| make(client(), fast())).collect();
        for (quantity, method, parameters) in cases {
            let capability = finales_schemas::capability(quantity, method).unwrap();
            schema::validate(&capability.input_schema, &parameters)
                .unwrap_or_else(|v| panic!("{quantity}/{method}: the test input is invalid: {}", schema::describe(&v)));
            let request = PendingRequest {
                uuid: "0193a1b2-0000-7000-8000-000000000001".into(),
                ctime: String::new(),
                quantity: quantity.into(),
                method: method.into(),
                parameters: parameters.clone(),
                requesting_tenant: String::new(),
            };
            let outcome = tenants.iter_mut().find_map(|t| t.try_method(&request));
            let data = outcome
                .unwrap_or_else(|| panic!("no simulated tenant accepts {quantity}/{method}"))
                .unwrap_or_else(|e| panic!("{quantity}/{method} failed: {e}"));
            schema::validate(&capability.output_schema, &data)
                .unwrap_or_else(|v| panic!("{quantity}/{method}: the result is invalid: {}", schema::describe(&v)));
        }
    }

    #[test]
    fn the_degradation_model_follows_the_fade() {
        let mut tenant = degradation_model(client(), fast());
        let chemistry = finales_schemas::common::BatteryChemistry {
            electrolyte: electrolyte(0.09, 0.3),
            anode: None,
            cathode: None,
        };
        let predict = |tenant: &mut Tenant, fade_per_cycle: f64| -> (i64, f64) {
            let parameters = input::degradation_eol::DegradationEOLInput {
                battery_chemistry: chemistry.clone(),
                input_cycles: Some(
                    (1..=100).flat_map(|n| [0.002, 0.002 * (1.0 - fade_per_cycle * n as f64)]).collect(),
                ),
                average_charging_rate: None,
                maximum_charging_rate: None,
                minimum_charging_rate: None,
                delta_coulombic_efficiency: None,
                voltage_gap_charge_discharge: None,
                capacity_vector_variance: None,
                cell_info: blank_cell_info(),
            }
            .to_json();
            let request = PendingRequest {
                uuid: "r".into(),
                ctime: String::new(),
                quantity: "degradationEOL".into(),
                method: "degradation_model".into(),
                parameters,
                requesting_tenant: String::new(),
            };
            let data = tenant.try_method(&request).unwrap().unwrap();
            (
                data["degradationEOL"]["end_of_life"].as_i64().unwrap(),
                data["degradationEOL"]["end_of_life_uncertainty"].as_f64().unwrap(),
            )
        };
        // 0.1 % per cycle reaches 80 % after about 200 cycles; half the
        // fade lasts about twice as long.
        let (fast_fade, _) = predict(&mut tenant, 0.001);
        let (slow_fade, band) = predict(&mut tenant, 0.0005);
        assert!((190..=210).contains(&fast_fade), "{fast_fade}");
        assert!((380..=420).contains(&slow_fade), "{slow_fade}");
        assert!(band > 0.0);
    }

    #[test]
    fn the_cycler_hands_out_each_channel_once() {
        let mut tenant = cycler(client(), fast());
        let mut reserve = |count: i64| {
            let request = PendingRequest {
                uuid: uuid4(),
                ctime: String::new(),
                quantity: "cycling_channel".into(),
                method: "service".into(),
                parameters: obj! { "number_required_channels" => count },
                requesting_tenant: String::new(),
            };
            tenant.try_method(&request).unwrap().unwrap()
        };
        assert_eq!(reserve(20)["success"], Json::Bool(true));
        assert_eq!(reserve(20)["success"], Json::Bool(false), "only 12 are left");
        let third = reserve(12);
        assert_eq!(third["success"], Json::Bool(true));
        assert!(third["reservation_id"].as_str().unwrap().starts_with("R-"));
        assert_eq!(reserve(1)["success"], Json::Bool(false));
    }
}
