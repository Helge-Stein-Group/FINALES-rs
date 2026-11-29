// Deployed processes and their drafts.

import { h, mount, icon } from "../lib/dom.js";
import { get, post } from "../lib/api.js";
import { pageHead, table, tabs, mark, empty, formDialog, field, toast } from "../lib/widgets.js";
import { ago, when, plural } from "../lib/format.js";
import { fromXml } from "../bpmn/model.js";
import { createViewer } from "../bpmn/viewer.js";
import { renderForm } from "../forms/render.js";

async function newProcess(ctx) {
  const name = h("input", { type: "text", name: "name", required: true, value: "", placeholder: "Electrolyte order" });
  const created = await formDialog({
    title: "New process",
    body: field("Name", name, { hint: "The process ID is derived from the name." }),
    submitLabel: "Create",
    submit: async () => post("/api/v1/models", { name: name.value.trim() }),
  });
  if (created) ctx.go(`#/modeler/${created.id}`);
}

function importFile(ctx) {
  const input = h("input", { type: "file", accept: ".bpmn,.xml,application/xml,text/xml" });
  input.addEventListener("change", async () => {
    const file = input.files[0];
    if (!file) return;
    try {
      const created = await post("/api/v1/models", { xml: await file.text() });
      ctx.go(`#/modeler/${created.id}`);
    } catch (error) {
      toast(error.message, true);
    }
  });
  input.click();
}

function role(row) {
  const definition = row.definition;
  if (definition && definition.provides) return h("span", mark("request", "Provides "), h("a", { href: `#/capabilities/${encodeURIComponent(definition.provides.quantity)}/${encodeURIComponent(definition.provides.method)}` }, `${definition.provides.quantity} / ${definition.provides.method}`));
  if (definition && definition.startable) return mark("created", "Started manually");
  if (definition) return h("span.muted", "Started by message or call");
  return h("span.muted", "Not deployed");
}

export async function processList(ctx) {
  ctx.title("Processes");
  const host = h("div");
  const load = async () => {
    const rows = await get("/api/v1/processes");
    mount(host,
      pageHead("Processes", "Deployed processes and drafts.", [
        h("button", { type: "button", onclick: () => importFile(ctx) }, icon("upload"), "Import BPMN"),
        h("button.primary", { type: "button", onclick: () => newProcess(ctx) }, icon("plus"), "New process"),
      ]),
      rows.length ? table([
        { label: "Process", cell: (r) => [h("a", { href: r.definition ? `#/processes/${encodeURIComponent(r.process_id)}` : `#/modeler/${r.draft.id}` }, r.name || r.process_id), h("span.sub.mono", r.process_id)] },
        { label: "Role", cell: role },
        { label: "Deployed", cell: (r) => (r.definition ? [`Version ${r.definition.version}`, h("span.sub", ago(r.definition.deployed_at))] : h("span.muted", "Draft")) },
        { label: "Running", class: "num", cell: (r) => (r.instances.active ? h("a", { href: `#/processes/${encodeURIComponent(r.process_id)}?state=active` }, String(r.instances.active)) : h("span.muted", "0")) },
        { label: "Incidents", class: "num", cell: (r) => (r.instances.incidents ? mark("incident", String(r.instances.incidents)) : h("span.muted", "0")) },
        { label: "Finished", class: "num", cell: (r) => h("span.muted", String(r.instances.completed + r.instances.canceled)) },
        { label: "Model", cell: (r) => (r.draft ? [h("a", { href: `#/modeler/${r.draft.id}` }, "Edit"), r.definition && r.draft.undeployed_changes ? h("span.sub", "undeployed changes") : null] : null) },
      ], rows) : empty("No processes yet", "Create one or import a BPMN file.", h("button.primary", { type: "button", onclick: () => newProcess(ctx) }, "New process")));
  };
  await load();
  ctx.onChanges((topics) => {
    if (!topics || topics.some((t) => ["models", "definitions", "instances"].includes(t))) load().catch(() => {});
  });
  return host;
}

export function instanceTable(items) {
  return table([
    { label: "Instance", cell: (i) => [h("a", { href: `#/instances/${i.key}` }, i.business_key || `Started ${when(i.started_at)}`), h("span.sub", `version ${i.version}${i.started_by ? `, by ${i.started_by}` : ""}`)] },
    { label: "State", cell: (i) => (i.state === "active" && i.incidents ? mark("incident", plural(i.incidents, "incident")) : mark(i.state)) },
    { label: "Current step", cell: (i) => (i.waiting.length ? h("div", i.waiting.slice(0, 3).map((w) => h("div", mark(w.state, w.name))), i.waiting.length > 3 ? h("span.sub", `and ${i.waiting.length - 3} more`) : null) : h("span.muted", i.state === "active" ? "running" : "")) },
    { label: "Started", cell: (i) => h("span.when", ago(i.started_at)) },
    { label: "Ended", cell: (i) => h("span.when", i.ended_at ? ago(i.ended_at) : "") },
  ], items, { emptyText: "No instances." });
}

export async function processDetail(ctx, processId) {
  const rows = await get("/api/v1/processes");
  const row = rows.find((r) => r.process_id === processId);
  if (!row || !row.definition) {
    if (row && row.draft) {
      ctx.go(`#/modeler/${row.draft.id}`);
      return h("p", "Opening the draft…");
    }
    throw new Error(`Process ${processId} is not deployed.`);
  }
  const definition = await get(`/api/v1/definitions/${encodeURIComponent(row.definition.key)}`);
  ctx.title(definition.name || processId);
  const model = fromXml(definition.xml);
  const offer = definition.provides;
  const viewer = createViewer(model, {
    title: definition.name || processId,
    facts: [["Process ID", processId], ["Version", String(definition.version)], ["Deployed", when(definition.deployed_at)], ["Deployed by", definition.deployed_by], ["Provides", offer ? `${offer.quantity} / ${offer.method}` : null]],
  });

  // ---- starting an instance
  const start = h("section");
  if (definition.startable) {
    const key = h("input", { type: "text", placeholder: "e.g. an order or sample number" });
    const form = definition.start_form_schema ? renderForm(definition.start_form_schema, { evaluate: { form: definition.start_form_schema } }) : null;
    const json = form ? null : h("textarea.code", { rows: 5, placeholder: "{\n  \"amount\": 20\n}", "aria-label": "Variables as JSON" });
    const problem = h("div.notice.bad", { role: "alert", hidden: true });
    const button = h("button.primary", { type: "submit" }, icon("play"), "Start");
    const body = h("form.stack-s", { novalidate: true },
      form ? form.node : field("Variables", json, { hint: "Optional JSON. This process has no start form." }),
      field("Reference", key, { hint: "Optional. Shown in instance lists." }),
      problem, h("div", button));
    body.addEventListener("submit", async (event) => {
      event.preventDefault();
      problem.hidden = true;
      let variables;
      try {
        variables = form ? form.data() : json.value.trim() ? JSON.parse(json.value) : {};
      } catch {
        problem.textContent = "Invalid JSON.";
        problem.hidden = false;
        return;
      }
      button.disabled = true;
      try {
        const started = await post("/api/v1/instances", { definition_key: definition.key, variables, business_key: key.value.trim() || undefined });
        ctx.go(`#/instances/${started.key}`);
      } catch (error) {
        const loose = form && error.fields.length ? form.setErrors(error.fields) : [error.message];
        problem.textContent = loose.join("; ") || "Check the highlighted fields.";
        problem.hidden = false;
      } finally {
        button.disabled = false;
      }
    });
    mount(start, h("div.sectionhead", h("h2", "Start instance")), body);
  } else if (offer) {
    mount(start, h("div.sectionhead", h("h2", "Started by")),
      h("p", "A request for ", h("a", { href: `#/capabilities/${encodeURIComponent(offer.quantity)}/${encodeURIComponent(offer.method)}` }, `${offer.quantity} / ${offer.method}`), "."),
      h("p", h("a.button", { href: `#/requests/new?quantity=${encodeURIComponent(offer.quantity)}&method=${encodeURIComponent(offer.method)}` }, "New request")));
  } else {
    mount(start, h("div.sectionhead", h("h2", "Started by")), h("p.muted", "A message or a calling process."));
  }

  // ---- instances
  let state = ctx.query.state || "";
  const instances = h("section");
  const loadInstances = async () => {
    const data = await get("/api/v1/instances", { process_id: processId, state, limit: 200 });
    mount(instances,
      h("div.sectionhead", h("h2", "Instances")),
      tabs([["", "All"], ["active", "Running"], ["incident", "Incidents"], ["completed", "Completed"], ["canceled", "Cancelled"]].map(([id, label]) => ({ id, label })), state, (id) => { state = id; loadInstances(); }),
      instanceTable(data.items));
  };
  await loadInstances();
  ctx.onChanges((topics) => {
    if (!topics || topics.includes("instances")) loadInstances().catch(() => {});
  });

  return h("div",
    pageHead(definition.name || processId, model.documentation || null, [
      row.draft ? h("a.button", { href: `#/modeler/${row.draft.id}` }, icon("edit"), "Edit model") : null,
    ].filter(Boolean), [h("a", { href: "#/processes" }, "Processes")]),
    viewer.node,
    h("div.split.below-sheet",
      instances,
      h("aside.stack",
        start,
        definition.warnings.length ? h("section", h("div.sectionhead", h("h3", "Deployment warnings")), h("ul.rows", definition.warnings.map((w) => h("li", h("span.grow.small", w))))) : null,
        h("section", h("div.sectionhead", h("h3", "Versions")),
          h("ul.rows", definition.versions.map((v) => h("li", h("span.grow", `Version ${v.version}`, v.deployed_by ? h("span.muted", ` by ${v.deployed_by}`) : null), h("time", when(v.deployed_at)))))))));
}
