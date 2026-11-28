// Writes the example processes and forms under examples/.
//
// The processes are built with the same model code the web modeler uses
// (ui/js/bpmn/model.js), so the files are exactly what the modeler would
// save. Run from the repository root: node scripts/make_examples.mjs

import { writeFileSync, mkdirSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { toXml, newElement, reroute } from "../ui/js/bpmn/model.js";

const root = join(dirname(fileURLToPath(import.meta.url)), "..", "examples");
mkdirSync(join(root, "forms"), { recursive: true });

/** A small builder: elements on a grid of columns and rows. */
function process(id, name, documentation) {
  const model = { id, name, documentation, executable: true, elements: [], flows: [] };
  let flows = 0;
  return {
    add(kind, elementId, label, column, row, properties = {}) {
      const el = newElement(kind, 180 + column * 190, 140 + row * 150);
      Object.assign(el, { id: elementId, name: label }, properties);
      model.elements.push(el);
      return this;
    },
    /** A timeout on the bottom edge of `host`. */
    timeout(elementId, label, host, properties = {}) {
      const at = model.elements.find((e) => e.id === host);
      const el = newElement("boundaryTimer", at.x + at.w - 30, at.y + at.h);
      Object.assign(el, { id: elementId, name: label, attachedTo: host }, properties);
      model.elements.push(el);
      return this;
    },
    flow(source, target, properties = {}) {
      flows += 1;
      model.flows.push({ id: `Flow_${flows}`, name: "", condition: "", source, target, waypoints: [], ...properties });
      return this;
    },
    default(gateway, target) {
      const flow = model.flows.find((f) => f.source === gateway && f.target === target);
      model.elements.find((e) => e.id === gateway).default = flow.id;
      return this;
    },
    write() {
      for (const flow of model.flows) reroute(model, flow);
      writeFileSync(join(root, `${id}.bpmn`), toXml(model));
      console.log(`examples/${id}.bpmn: ${model.elements.length} elements, ${model.flows.length} flows`);
    },
  };
}

const map = (pairs) => Object.entries(pairs).map(([target, source]) => ({ source, target }));

function form(id, name, components) {
  writeFileSync(join(root, "forms", `${id}.form`), JSON.stringify({ type: "default", id, name, components }, null, 2) + "\n");
  console.log(`examples/forms/${id}.form`);
}

const chemical = (smiles, key) => `{SMILES: "${smiles}", InChIKey: "${key}"}`;
const LIPF6 = chemical("[Li+].F[P-](F)(F)(F)(F)F", "AXPLOJNSKRXQPA-UHFFFAOYSA-N");
const EC = chemical("C1COC(=O)O1", "KMTRUDSVKNLOMY-UHFFFAOYSA-N");
const EMC = chemical("CCOC(=O)OC", "JBTWLSYIZRCDFO-UHFFFAOYSA-N");
const formulation = (salt, ec) => `[
  {chemical: ${LIPF6}, fraction: ${salt}, fraction_type: "molPerMol"},
  {chemical: ${EC}, fraction: round half up(${ec} * (1 - ${salt}), 4), fraction_type: "molPerMol"},
  {chemical: ${EMC}, fraction: round half up((1 - ${ec}) * (1 - ${salt}), 4), fraction_type: "molPerMol"}
]`;

// ------------------------------------------------------------------ 1
// A person as a provider: lab staff carry samples, and to every other
// tenant that is simply the capability transport/transport_service.

process("sample-transport", "Sample transport",
  "Lab staff move a sample from one place to another. Deployed, this process provides transport/transport_service: any tenant or process that requests a transport gets a person to do it.")
  .add("capabilityStart", "requested", "Transport requested", 0, 0, { quantity: "transport", method: "transport_service" })
  .add("userTask", "carry", "Carry the sample", 1, 0, { formId: "transport-confirmation", candidateGroups: "lab" })
  .add("reply", "report", "Report where it is", 2, 0, {
    inputs: map({
      success: "= delivered",
      actual_new_location: "= if delivered then parameters.destination else parameters.origin",
      executant: "= carrier",
    }),
  })
  .flow("requested", "carry")
  .flow("carry", "report")
  .write();

form("transport-confirmation", "Transport confirmation", [
  { type: "text", text: "Take the sample\n\n**from** {{parameters.origin.address}} {{parameters.origin.detail_1}} {{parameters.origin.detail_2}}\n\n**to** {{parameters.destination.address}} {{parameters.destination.detail_1}} {{parameters.destination.detail_2}}" },
  { type: "checkbox", key: "delivered", label: "The sample is at its destination", defaultValue: true },
  { type: "textfield", key: "carrier", label: "Carried by", description: "Your name, for the record of the result.", validate: { required: true } },
  { type: "textarea", key: "remarks", label: "Remarks", conditional: { hide: "= delivered" }, description: "What kept the sample from arriving?", validate: { required: true } },
]);

// ------------------------------------------------------------------ 2
// Business and research in one model: an order is approved by a person,
// mixed by an instrument, carried by a person, confirmed by a person.

process("electrolyte-order", "Electrolyte order",
  "A researcher orders an electrolyte. Larger orders need approval; the formulation robot mixes it, lab staff bring it, the requester confirms receipt.")
  .add("start", "ordered", "Order placed", 0, 0, { formId: "electrolyte-order" })
  .add("script", "formulate", "Work out the formulation", 1, 0, { expression: `= ${formulation("salt", "ec")}`, resultVariable: "formulation" })
  .add("exclusive", "large", "More than 10 ml?", 2, 0)
  .add("userTask", "approve", "Approve the order", 3, 1, { formId: "order-approval", candidateGroups: "purchasing" })
  .timeout("remind", "After 2 days", "approve", { timerKind: "duration", timerValue: "P2D", interrupting: false })
  .add("userTask", "nudge", "Remind purchasing", 4, 2, { candidateGroups: "research" })
  .add("end", "reminded", "", 5, 2)
  .add("exclusive", "approved", "Approved?", 4, 1)
  .add("end", "declined", "Order declined", 5, 1)
  .add("request", "mix", "Mix the electrolyte", 4, 0, {
    quantity: "electrolyte", methods: ["flow"], resultVariable: "batch",
    inputs: map({ electrolyte: "= {formulation: formulation}", volume: "= volume" }),
  })
  .add("request", "deliver", "Bring it to the requester", 5, 0, {
    quantity: "transport", methods: ["transport_service"], resultVariable: "delivery",
    inputs: map({ origin: "= batch.electrolyte.location", destination: "= {address: deliver_to}" }),
  })
  .add("userTask", "receive", "Confirm receipt", 6, 0, { formId: "receipt-confirmation", candidateGroups: "research" })
  .add("end", "fulfilled", "Order fulfilled", 7, 0)
  .flow("ordered", "formulate")
  .flow("formulate", "large")
  .flow("large", "approve", { name: "yes", condition: "= volume > 10" })
  .flow("large", "mix", { name: "no" })
  .default("large", "mix")
  .flow("approve", "approved")
  .flow("approved", "mix", { name: "yes" })
  .default("approved", "mix")
  .flow("approved", "declined", { name: "no", condition: '= decision = "reject"' })
  .flow("remind", "nudge")
  .flow("nudge", "reminded")
  .flow("mix", "deliver")
  .flow("deliver", "receive")
  .flow("receive", "fulfilled")
  .write();

form("electrolyte-order", "Electrolyte order", [
  { type: "text", text: "Order LiPF6 in EC/EMC from the formulation robot. Orders above 10 ml go to purchasing for approval." },
  { type: "number", key: "salt", label: "Salt fraction", description: "Mole fraction of LiPF6, between 0.02 and 0.15.", defaultValue: 0.09, validate: { required: true, min: 0.02, max: 0.15 } },
  { type: "number", key: "ec", label: "EC share of the solvent", description: "Mole fraction of EC among the solvents, up to 0.6. The rest is EMC.", defaultValue: 0.3, validate: { required: true, min: 0, max: 0.6 } },
  { type: "number", key: "volume", label: "Volume", appearance: { suffixAdorner: "ml" }, defaultValue: 5, validate: { required: true, min: 0.5, max: 20 } },
  { type: "select", key: "deliver_to", label: "Deliver to", validate: { required: true }, values: [
    { label: "Assembly lab", value: "Assembly lab" }, { label: "Characterisation lab", value: "Characterisation lab" }, { label: "Cycling lab", value: "Cycling lab" }] },
  { type: "textarea", key: "purpose", label: "What is it for?" },
]);

form("order-approval", "Order approval", [
  { type: "text", text: "**{{volume}} ml** of electrolyte with a salt fraction of {{salt}}, to be delivered to the {{deliver_to}}.\n\nPurpose: {{purpose}}" },
  { type: "radio", key: "decision", label: "Decision", validate: { required: true }, values: [{ label: "Approve", value: "approve" }, { label: "Reject", value: "reject" }] },
  { type: "textarea", key: "reason", label: "Reason", description: "The requester will see this.", validate: { required: true }, conditional: { hide: '= decision != "reject"' } },
]);

form("receipt-confirmation", "Receipt confirmation", [
  { type: "text", text: "The electrolyte should now be at the {{deliver_to}}: {{batch.electrolyte.volume}} ml, run {{batch.run_info.internal_reference}}." },
  { type: "checkbox", key: "received", label: "I have received it", validate: { required: true } },
  { type: "textarea", key: "remarks", label: "Remarks" },
]);

// ------------------------------------------------------------------ 3
// A research campaign: measure a series, pick the best, let a person
// decide whether to cross-check by simulation.

process("conductivity-screening", "Conductivity screening",
  "Measures the conductivity of a series of electrolytes that differ in salt content, picks the best and asks a researcher whether to cross-check it by molecular dynamics.")
  .add("start", "planned", "Campaign set up", 0, 0, { formId: "screening-setup" })
  .add("script", "samples", "Plan the samples", 1, 0, { expression: `= for s in salt_levels return ${formulation("s", "ec_share")}`, resultVariable: "samples" })
  .add("request", "measure", "Measure conductivity", 2, 0, {
    quantity: "conductivity", methods: ["two_electrode"],
    inputs: map({ formulation: "= formulation", temperature: "= 273.15 + celsius" }),
    multi: { sequential: false, inputCollection: "= samples", inputElement: "formulation", outputCollection: "measurements", outputElement: "= {salt: formulation[1].fraction, formulation: formulation, kappa: round half up(mean(result.conductivity.values), 4)}", completionCondition: "" },
  })
  .add("script", "best", "Pick the best", 3, 0, { expression: "= measurements[item.kappa = max(measurements.kappa)][1]", resultVariable: "best" })
  .add("userTask", "review", "Review the result", 4, 0, { formId: "screening-review", candidateGroups: "research" })
  .add("exclusive", "check", "Cross-check?", 5, 0)
  .add("request", "simulate", "Simulate the best one", 6, 1, {
    quantity: "conductivity", methods: ["molecular_dynamics"], resultVariable: "simulation",
    inputs: map({ formulation: "= best.formulation", temperature: "= 273.15 + celsius" }),
    outputs: map({ "best.kappa_simulated": "= result.conductivity.values[1]" }),
  })
  .add("end", "done", "Screening complete", 7, 0)
  .flow("planned", "samples")
  .flow("samples", "measure")
  .flow("measure", "best")
  .flow("best", "review")
  .flow("review", "check")
  .flow("check", "done", { name: "no" })
  .default("check", "done")
  .flow("check", "simulate", { name: "yes", condition: "= cross_check" })
  .flow("simulate", "done")
  .write();

form("screening-setup", "Screening setup", [
  { type: "text", text: "One sample is measured for every salt content you tick. The solvent is EC/EMC." },
  { type: "checklist", key: "salt_levels", label: "Salt fractions to measure", validate: { required: true }, defaultValue: [0.06, 0.09, 0.12],
    values: [0.03, 0.06, 0.09, 0.12, 0.15].map((x) => ({ label: `${x} mol/mol`, value: x })) },
  { type: "number", key: "ec_share", label: "EC share of the solvent", defaultValue: 0.3, validate: { required: true, min: 0, max: 0.6 } },
  { type: "number", key: "celsius", label: "Temperature", appearance: { suffixAdorner: "°C" }, defaultValue: 25, validate: { required: true, min: 15, max: 45 } },
]);

form("screening-review", "Screening review", [
  { type: "text", text: "The best of the series has a salt fraction of **{{best.salt}}** and a conductivity of **{{best.kappa}} S/m**.\n\nAll measurements are in the process variable `measurements`." },
  { type: "checkbox", key: "cross_check", label: "Cross-check the best one by molecular dynamics" },
  { type: "textarea", key: "comment", label: "Comment" },
]);

// ------------------------------------------------------------------ 4
// The degradation workflow of the BIG-MAP demonstrator (the "Overlort"
// tenant), as a process: reserve cycler channels, have the electrolyte
// mixed, cells assembled and brought to the cycler, cycle each cell and
// predict its end of life. Deployed, it provides
// degradationEOL/degradation_workflow.

process("cycle-and-predict-cell", "Cycle and predict one cell",
  "Called once for each assembled cell: cycle it, then predict its end of life from the measured capacities.")
  .add("start", "begin", "Cell handed over", 0, 0)
  .add("request", "cycle", "Cycle the cell", 1, 0, {
    quantity: "capacity", methods: ["cycling"], resultVariable: "cycling",
    inputs: map({
      cycling_protocol: '= "BIG-MAP-Standard"', number_cycles: "= cycles", cell_info: "= cell.cell_info",
      location: '= {address: "Cycling lab (simulated)"}', reservation_number: "= reservation",
      V_max: "= 4.2", V_min: "= 2.5",
    }),
  })
  .add("request", "predict", "Predict the end of life", 2, 0, {
    quantity: "degradationEOL", methods: ["degradation_model"],
    inputs: map({ battery_chemistry: "= cell.cell.battery_chemistry", input_cycles: "= cycling.capacity_list", cell_info: "= cell.cell_info" }),
    outputs: map({ prediction: "= result.degradationEOL" }),
  })
  .add("end", "finished", "Prediction ready", 3, 0)
  .flow("begin", "cycle")
  .flow("cycle", "predict")
  .flow("predict", "finished")
  .write();

process("cell-degradation-workflow", "Cell degradation workflow",
  "From a battery chemistry to predicted lifetimes: electrolyte, cells, cycling and a degradation model, each requested from whoever provides it. Deployed, this process provides degradationEOL/degradation_workflow.")
  .add("capabilityStart", "requested", "Lifetime requested", 0, 0, { quantity: "degradationEOL", method: "degradation_workflow" })
  .add("script", "plan", "Plan the batch", 1, 0, { expression: "= {cells: 3, cycles: 80, volume: round half up(2 * (3 / 8) * 1.1, 2) + 2}", resultVariable: "plan" })
  .add("request", "channels", "Reserve cycler channels", 2, 0, {
    quantity: "cycling_channel", methods: ["service"], resultVariable: "channels",
    inputs: map({ number_required_channels: "= plan.cells", number_cycles: "= plan.cycles", cycling_protocol: '= "BIG-MAP-Standard"' }),
  })
  .add("exclusive", "free", "Channels free?", 3, 0)
  .add("timer", "later", "Try again in 10 minutes", 3, 1, { timerKind: "duration", timerValue: "PT10M" })
  .add("request", "mix", "Mix the electrolyte", 4, 0, {
    quantity: "electrolyte", methods: ["flow"], resultVariable: "electrolyte",
    inputs: map({ electrolyte: "= {formulation: parameters.battery_chemistry.electrolyte}", volume: "= plan.volume" }),
  })
  .add("request", "to_assembly", "Bring it to assembly", 5, 0, {
    quantity: "transport", methods: ["transport_service"],
    inputs: map({ origin: "= electrolyte.electrolyte.location", destination: '= {address: "Assembly lab (simulated)", detail_1: "AutoBASS electrolyte inlet"}' }),
  })
  .add("request", "assemble", "Assemble the cells", 6, 0, {
    quantity: "cell_assembly", methods: ["autobass_assembly"], resultVariable: "assembly",
    inputs: map({
      cell: "= {battery_chemistry: context put(parameters.battery_chemistry, \"electrolyte\", electrolyte.electrolyte.formulation), electrolyte_volume: 35}",
      cell_info: "= parameters.cell_info", batch_volume: "= plan.cells",
    }),
  })
  .add("request", "to_cycler", "Bring the cells to the cycler", 7, 0, {
    quantity: "transport", methods: ["transport_service"],
    inputs: map({ origin: '= {address: "Assembly lab (simulated)", detail_1: "AutoBASS output tray"}', destination: '= {address: "Cycling lab (simulated)"}' }),
  })
  .add("call", "cells", "Cycle and predict each cell", 8, 0, {
    processId: "cycle-and-predict-cell", propagateAllChildVariables: false,
    inputs: map({ cell: "= cell", cycles: "= plan.cycles", reservation: "= channels.reservation_id" }),
    outputs: map({ prediction: "= prediction" }),
    multi: { sequential: false, inputCollection: "= assembly.batch_output", inputElement: "cell", outputCollection: "predictions", outputElement: "= prediction", completionCondition: "" },
  })
  .add("reply", "answer", "Post the lifetimes", 9, 0, {
    inputs: map({
      run_info: "= {formulation: electrolyte.electrolyte.formulation, internal_reference: request.uuid}",
      degradationEOL: "= predictions",
    }),
  })
  .flow("requested", "plan")
  .flow("plan", "channels")
  .flow("channels", "free")
  .flow("free", "mix", { name: "yes" })
  .default("free", "mix")
  .flow("free", "later", { name: "no", condition: "= channels.success = false" })
  .flow("later", "channels")
  .flow("mix", "to_assembly")
  .flow("to_assembly", "assemble")
  .flow("assemble", "to_cycler")
  .flow("to_cycler", "cells")
  .flow("cells", "answer")
  .write();

// ------------------------------------------------------------------ 6
// A campaign across labs, and what one request sets off inside a lab.
//
// The campaign is the view from above: theory, a thin-film library, its
// composition and activity, a powder, its phases, scale-up. Two of its
// steps are done by people. To the campaign they are requests like the
// others; in the lab that serves them, each starts that lab's own process.

process("catalyst-optimisation", "Catalyst optimisation campaign",
  "From a composition space to a scaled-up catalyst: theory proposes, a thin-film library is sputtered by whoever makes the best offer, EDX and the droplet cell measure it, the best spot is made as a powder and analysed, and a person decides on the scale-up.")
  .add("start", "begin", "Campaign started", 0, 0, { formId: "catalyst-campaign" })
  .add("request", "theory", "Rank candidates", 1, 0, {
    quantity: "catalyst_candidates", methods: ["dft_screening"], resultVariable: "theory",
    inputs: map({ elements: "= elements", reaction: "= reaction", count: "= 3" }),
    outputs: map({ lead: "= result.candidates[1]" }),
  })
  .add("request", "sputter", "Sputter the library", 2, 0, {
    quantity: "thin_film_library", methods: ["cosputtering"], resultVariable: "library",
    inputs: map({ elements: "= elements", centre: "= lead.composition", spread: "= 0.2" }),
    terms: { budget: "= sputter_budget", award: "cheapest", offersFor: '= get or else(offers_window, "PT8S")' },
  })
  .add("request", "edx", "Map the composition", 3, 0, {
    quantity: "composition", methods: ["edx"], resultVariable: "edx",
    inputs: map({ library_id: "= library.library_id", areas: "= library.measurement_areas" }),
    terms: { priority: "= priority" },
  })
  .add("request", "sdc", "Scan the activity", 4, 0, {
    quantity: "activity", methods: ["scanning_droplet_cell"], resultVariable: "sdc",
    inputs: map({ library_id: "= library.library_id", reaction: "= reaction", areas: "= edx.areas_measured" }),
    terms: { priority: "= priority" },
  })
  .add("request", "powder", "Make the powder", 5, 0, {
    quantity: "powder_sample", methods: ["coprecipitation"], resultVariable: "powder",
    inputs: map({ composition: "= sdc.best_composition", mass_g: "= powder_mass" }),
  })
  .add("request", "xrd", "Check the phases", 6, 0, {
    quantity: "phase_analysis", methods: ["xrd"], resultVariable: "xrd",
    inputs: map({ batch_id: "= powder.batch_id" }),
  })
  .add("userTask", "decide", "Decide on the scale-up", 7, 0, { formId: "scale-up-decision", candidateGroups: "research" })
  .add("exclusive", "go", "Scale up?", 8, 0)
  .add("request", "scale", "Make the batch", 9, 0, {
    quantity: "scale_up", methods: ["batch_synthesis"], resultVariable: "batch",
    inputs: map({ composition: "= sdc.best_composition", mass_g: "= scale_up_mass" }),
  })
  .add("end", "scaled", "Catalyst scaled up", 10, 0)
  .add("end", "closed", "Campaign closed", 9, 1)
  .flow("begin", "theory")
  .flow("theory", "sputter")
  .flow("sputter", "edx")
  .flow("edx", "sdc")
  .flow("sdc", "powder")
  .flow("powder", "xrd")
  .flow("xrd", "decide")
  .flow("decide", "go")
  .flow("go", "scale", { name: "yes", condition: '= decision = "scale_up"' })
  .flow("go", "closed", { name: "no" })
  .default("go", "closed")
  .flow("scale", "scaled")
  .write();

form("catalyst-campaign", "Catalyst campaign", [
  { type: "text", text: "Start a campaign to find an active composition. Theory, sputtering, powder synthesis and XRD run by themselves in this demo; EDX and the droplet cell are done by people in their labs." },
  { type: "checklist", key: "elements", label: "Elements", defaultValue: ["Pt", "Pd", "Ru"], validate: { required: true },
    values: ["Pt", "Pd", "Ru", "Ir", "Rh", "Ni"].map((e) => ({ label: e, value: e })) },
  { type: "select", key: "reaction", label: "Reaction", defaultValue: "OER", validate: { required: true },
    values: [{ label: "Oxygen evolution (OER)", value: "OER" }, { label: "Hydrogen evolution (HER)", value: "HER" }, { label: "Oxygen reduction (ORR)", value: "ORR" }] },
  { type: "number", key: "sputter_budget", label: "Budget for the thin-film library", appearance: { suffixAdorner: "EUR" }, defaultValue: 400, description: "The sputter labs make offers; the cheapest one within this budget gets the job.", validate: { required: true, min: 0 } },
  { type: "select", key: "priority", label: "Priority of the measurements", defaultValue: "normal", validate: { required: true },
    values: [{ label: "Normal", value: "normal" }, { label: "High", value: "high" }, { label: "Urgent", value: "urgent" }] },
  { type: "number", key: "powder_mass", label: "Powder for the analysis", appearance: { suffixAdorner: "g" }, defaultValue: 2, validate: { required: true, min: 0.5, max: 20 } },
]);

form("scale-up-decision", "Scale-up decision", [
  { type: "text", text: "The most active spot of library **{{library.library_id}}** is **{{sdc.best_composition}}** at {{sdc.best_overpotential_mV}} mV (area {{sdc.best_area}}). Theory had predicted {{lead.formula}} at {{lead.predicted_overpotential_mV}} mV.\n\nThe powder {{powder.batch_id}} shows: {{xrd.phases}}." },
  { type: "radio", key: "decision", label: "What now?", validate: { required: true },
    values: [{ label: "Scale it up", value: "scale_up" }, { label: "Close the campaign", value: "stop" }] },
  { type: "number", key: "scale_up_mass", label: "Batch size", appearance: { suffixAdorner: "g" }, defaultValue: 50, conditional: { hide: '= decision != "scale_up"' }, validate: { required: true, min: 5, max: 5000 } },
  { type: "textarea", key: "decision_notes", label: "Why" },
]);

// The Analytics lab's own way of serving composition/edx. The lab books
// its microscope by hand and writes down the slot; whoever asked sees it.

process("edx-measurement", "EDX measurement",
  "How the Analytics lab serves a request for an EDX composition map: book the microscope, tell the requester the slot, measure, upload, answer. Named as the lab's workflow for composition/edx, it starts whenever such a request arrives.")
  .add("capabilityStart", "asked", "EDX map requested", 0, 0, { quantity: "composition", method: "edx" })
  .add("userTask", "book", "Book the microscope", 1, 0, { formId: "edx-booking" })
  .add("schedule", "tell", "Record the slot", 2, 0, {
    schedule: { resource: "= instrument", bookedFrom: "= booked_from", bookedUntil: "= booked_until", expectedAt: "= get or else(expected_at, booked_until)", note: "= get or else(booking_note, null)" },
  })
  .add("userTask", "measure", "Measure and upload", 3, 0, { formId: "edx-result" })
  .add("reply", "answer", "Post the composition map", 4, 0, {
    inputs: map({
      library_id: "= parameters.library_id", areas_measured: "= areas_measured", instrument: "= instrument",
      measured_by: "= measured_by", data_files: "= get or else(data_files, [])", comment: '= get or else(comment, "")',
    }),
  })
  .flow("asked", "book")
  .flow("book", "tell")
  .flow("tell", "measure")
  .flow("measure", "answer")
  .write();

form("edx-booking", "Microscope booking", [
  { type: "text", text: "An EDX map of library **{{parameters.library_id}}** ({{parameters.areas}} areas) is asked for by {{request.asked_by}}. Priority: {{request.priority}}.\n\nBook the microscope in the booking system, then enter the slot here. Whoever asked sees it at once, and it goes on the sheet of the lab." },
  { type: "select", key: "instrument", label: "Microscope", validate: { required: true },
    values: [{ label: "SEM-EDX 1", value: "SEM-EDX 1" }, { label: "SEM-EDX 2", value: "SEM-EDX 2" }] },
  { type: "datetime", subtype: "datetime", key: "booked_from", dateLabel: "Booked from", validate: { required: true } },
  { type: "datetime", subtype: "datetime", key: "booked_until", dateLabel: "Booked until", validate: { required: true } },
  { type: "datetime", subtype: "datetime", key: "expected_at", dateLabel: "Result expected", description: "Leave empty if the result comes with the end of the booking." },
  { type: "textfield", key: "booking_note", label: "Note for the requester" },
]);

form("edx-result", "EDX result", [
  { type: "text", text: "Library **{{parameters.library_id}}** on {{instrument}}. Upload the spectra and the composition map; they are kept with the request and go into the archive with it." },
  { type: "number", key: "areas_measured", label: "Areas measured", decimalDigits: 0, validate: { required: true, min: 1 } },
  { type: "textfield", key: "measured_by", label: "Measured by", validate: { required: true } },
  { type: "filepicker", key: "data_files", label: "Spectra and composition map", multiple: true },
  { type: "textarea", key: "comment", label: "Comment" },
]);

// The Electrochemistry lab books through a booking system: to its process
// that is one more capability request, served by a calendar tenant.

process("sdc-measurement", "Droplet cell measurement",
  "How the Electrochemistry lab serves a request for an activity scan: the scanning droplet cell is booked through the booking tenant, the slot is passed on to the requester, a person runs the scan and uploads it.")
  .add("capabilityStart", "asked", "Activity scan requested", 0, 0, { quantity: "activity", method: "scanning_droplet_cell" })
  .add("request", "book", "Book the droplet cell", 1, 0, {
    quantity: "booking", methods: ["calendar"], resultVariable: "slot",
    inputs: map({ resource: '= "SDC 1"', duration_minutes: "= 180", purpose: '= "Activity scan of " + parameters.library_id', booked_for: "= tenant.name" }),
  })
  .add("schedule", "tell", "Record the slot", 2, 0, {
    schedule: { resource: "= slot.resource", bookedFrom: "= slot.booked_from", bookedUntil: "= slot.booked_until", expectedAt: "= slot.booked_until", bookingRef: "= slot.reference" },
  })
  .add("userTask", "scan", "Run the scan and upload", 3, 0, { formId: "sdc-result" })
  .add("reply", "answer", "Post the activity", 4, 0, {
    inputs: map({
      library_id: "= parameters.library_id", best_area: "= best_area", best_composition: "= best_composition",
      best_overpotential_mV: "= best_overpotential_mV", measured_by: "= measured_by",
      data_files: "= get or else(data_files, [])", comment: '= get or else(comment, "")',
    }),
  })
  .flow("asked", "book")
  .flow("book", "tell")
  .flow("tell", "scan")
  .flow("scan", "answer")
  .write();

form("sdc-result", "Droplet cell result", [
  { type: "text", text: "An activity scan of library **{{parameters.library_id}}** for {{parameters.reaction}} is asked for by {{request.asked_by}}. The droplet cell {{slot.resource}} is booked for you from {{slot.booked_from}} to {{slot.booked_until}} (reference {{slot.reference}})." },
  { type: "number", key: "best_area", label: "Most active area", decimalDigits: 0, validate: { required: true, min: 1 } },
  { type: "textfield", key: "best_composition", label: "Its composition", description: "In at.%, as EDX gave it, e.g. Pt42Pd31Ru27.", validate: { required: true } },
  { type: "number", key: "best_overpotential_mV", label: "Its overpotential", appearance: { suffixAdorner: "mV" }, validate: { required: true } },
  { type: "textfield", key: "measured_by", label: "Measured by", validate: { required: true } },
  { type: "filepicker", key: "data_files", label: "Voltammograms", multiple: true },
  { type: "textarea", key: "comment", label: "Comment" },
]);

// A form a human tenant answers a request with, without any process.

form("visual-inspection", "Visual inspection", [
  { type: "text", text: "**Look at:** {{parameters.items}}\n\n**Look for:** {{parameters.look_for}}" },
  { type: "checkbox", key: "passed", label: "Everything is as it should be", defaultValue: false },
  { type: "textarea", key: "observations", label: "What you saw", conditional: { hide: "= passed" }, validate: { required: true } },
  { type: "textfield", key: "inspected_by", label: "Inspected by", validate: { required: true } },
  { type: "filepicker", key: "photos", label: "Photos", multiple: true, accept: "image/*" },
]);
