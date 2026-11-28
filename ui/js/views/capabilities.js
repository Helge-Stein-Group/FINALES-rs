// Capabilities: the contracts. Each is a quantity, a method, a schema for
// the parameters of a request and one for the data of a result.

import { h, mount, icon } from "../lib/dom.js";
import { get, post } from "../lib/api.js";
import { pageHead, table, mark, tree, toast, formDialog, field, confirmDialog } from "../lib/widgets.js";
import { fields, resolve } from "../forms/schema.js";
import { PRIORITISATION_LABEL } from "../lib/terms.js";
import { cleanDoc } from "../lib/format.js";

function providers(c) {
  const active = c.providers.filter((p) => p.is_active);
  if (!active.length) return h("span.muted", c.providers.length ? "only inactive tenants" : "none");
  return active.map((p, i) => [i ? ", " : "", p.kind === "engine" ? h("a", { href: "#/processes" }, "a process") : p.name]);
}

async function register() {
  const area = h("textarea.code", { rows: 14, required: true, placeholder: '{\n  "quantity": "viscosity",\n  "method": "rolling_ball",\n  "json_schema_specifications": { "type": "object", "properties": { … } },\n  "json_schema_result_output": { "type": "object", "properties": { … } }\n}' });
  return formDialog({
    title: "Register capability", large: true, submitLabel: "Register",
    body: field("Definition", area, { hint: "JSON with quantity, method and both schemas, as in FINALES2_schemas." }),
    submit: async () => {
      let spec;
      try {
        spec = JSON.parse(area.value);
      } catch {
        throw new Error("Invalid JSON.");
      }
      return post("/api/v1/capabilities", spec);
    },
  });
}

export async function capabilityList(ctx) {
  ctx.title("Capabilities");
  const host = h("div");
  const load = async () => {
    const rows = await get("/api/v1/capabilities");
    let last = null;
    mount(host,
      pageHead("Capabilities", "Quantities and the methods that determine them.",
        ctx.user.is_admin ? [h("button", { type: "button", onclick: async () => { if (await register()) toast("Capability registered."); } }, icon("plus"), "Register capability")] : []),
      table([
        { label: "Quantity", cell: (c) => { const repeat = c.quantity === last; last = c.quantity; return repeat ? h("span.muted", { "aria-hidden": "true" }, "″") : h("strong", c.quantity); } },
        { label: "Method", cell: (c) => h("a", { href: `#/capabilities/${encodeURIComponent(c.quantity)}/${encodeURIComponent(c.method)}` }, c.method) },
        { label: "State", cell: (c) => (!c.is_active ? mark("retracted", "deactivated") : c.available ? mark("resolved", "available") : mark("idle", "not offered")) },
        { label: "Offered by", cell: providers },
      ], rows, { emptyText: "No capabilities registered." }));
  };
  await load();
  ctx.onChanges((topics) => {
    if (!topics || topics.some((t) => ["capabilities", "tenants", "definitions"].includes(t))) load().catch(() => {});
  });
  return host;
}

/** A schema as a table of its fields, as on a datasheet. */
function fieldTable(schema, root) {
  const list = fields(schema, root);
  if (!list.length) return h("p.muted", "No fields.");
  return h("div.tablewrap", h("table.datasheet",
    h("thead", h("tr", h("th", "Field"), h("th", "Type"), h("th", "Unit"), h("th", "Description"))),
    h("tbody", list.map((f) => h("tr",
      h("td", h("code", f.name), f.required ? h("span.sub", "required") : h("span.sub", "optional")),
      h("td", typeCell(f.type, root)),
      h("td", f.unit || h("span.muted", "")),
      h("td.prose", f.description))))));
}

function typeCell(label, root) {
  // Link names of nested types to their own table further down.
  const defs = root.$defs || root.definitions || {};
  const parts = label.split(/\b/);
  return parts.map((part) => (defs[part] ? h("a", { href: `#type-${part}`, onclick: (e) => { e.preventDefault(); const target = document.getElementById(`type-${part}`); if (target) target.scrollIntoView({ behavior: "smooth", block: "start" }); } }, part) : part));
}

export async function capabilityDetail(ctx, quantity, method) {
  const c = await get(`/api/v1/capabilities/${encodeURIComponent(quantity)}/${encodeURIComponent(method)}`);
  ctx.title(`${quantity} / ${method}`);
  const input = c.json_schema_specifications;
  const output = c.json_schema_result_output;
  const defs = { ...(input.$defs || input.definitions || {}), ...(output.$defs || output.definitions || {}) };
  const actions = [
    c.is_active ? h("a.button.primary", { href: `#/requests/new?quantity=${encodeURIComponent(quantity)}&method=${encodeURIComponent(method)}` }, "New request") : null,
    ctx.user.is_admin && c.is_active ? h("button.danger", { type: "button", onclick: async () => {
      if (await confirmDialog("Deactivate this capability?", "Tenants can no longer register for it and new requests are refused. To restore it, register it again.", "Deactivate")) {
        try {
          await post(`/api/v1/capabilities/${encodeURIComponent(quantity)}/${encodeURIComponent(method)}/deactivate`);
          ctx.go("#/capabilities");
        } catch (error) {
          toast(error.message, true);
        }
      }
    } }, "Deactivate") : null,
  ].filter(Boolean);
  const description = cleanDoc(resolve(input, input).description);
  return h("div",
    pageHead(h("span", quantity, h("span.muted", " / "), method),
      h("span", !c.is_active ? mark("retracted", "Deactivated") : c.available ? mark("resolved", "Available") : mark("idle", "Not offered"), description ? h("span.muted", `. ${description}`) : null),
      actions, [h("a", { href: "#/capabilities" }, "Capabilities")]),
    h("div.split",
      h("div.stack",
        h("section", h("div.sectionhead", h("h2", "Request parameters")), fieldTable(input, input)),
        h("section", h("div.sectionhead", h("h2", "Result data")), fieldTable(output, output)),
        Object.keys(defs).length ? h("section", h("div.sectionhead", h("h2", "Types")),
          Object.entries(defs).map(([name, schema]) => h("div.typedef", { id: `type-${name}` }, h("h3", name),
            cleanDoc(schema.description) ? h("p.muted.prose", cleanDoc(schema.description)) : null,
            fieldTable(schema, { $defs: defs })))) : null,
        h("section", h("details", h("summary", "JSON schemas"), h("h4", "json_schema_specifications"), h("pre.block", JSON.stringify(input, null, 2)), h("h4", "json_schema_result_output"), h("pre.block", JSON.stringify(output, null, 2))))),
      h("aside.stack",
        h("section", h("div.sectionhead", h("h3", "Offered by")),
          c.providers.length ? h("ul.rows", c.providers.map((p) => h("li", h("span.grow", p.kind === "engine" ? h("a", { href: "#/processes" }, "Deployed process") : p.name, p.kind !== "engine" && p.prioritisation ? h("span.sub", (PRIORITISATION_LABEL[p.prioritisation] || p.prioritisation).toLowerCase()) : null), p.is_active ? mark("resolved", "active") : mark("retracted", "inactive")))) : h("p.muted", "Not offered yet.")),
        c.limitations.some((l) => l.limitations && (Array.isArray(l.limitations) ? l.limitations.length : Object.keys(l.limitations).length)) ? h("section", h("div.sectionhead", h("h3", "Limitations")),
          h("p.muted.small", "Accepted parameter values per tenant."),
          c.limitations.map((l) => h("div", h("h4", l.tenant), tree(l.limitations, 2)))) : null,
        h("section", h("div.sectionhead", h("h3", "Request template")), h("p.muted.small", "From GET /capabilities/templates/."), tree(c.input_template, 1)))));
}
